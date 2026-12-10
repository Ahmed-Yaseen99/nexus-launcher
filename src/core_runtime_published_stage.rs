//! Downloads and verifies a reviewed published runtime in owned scratch.
//! The explicit installer publishes only after successful owned preparation.
use super::*;
use crate::core_components::{self, ApprovedRelease};

/// Retains ownership of verified bytes and both leases until dropped. The
/// extracted runtime is only under `_stage`, never under the active family.
pub(crate) struct PreparedRelease {
    _stage: Stage,
    pub(crate) selected: release::Release,
    pub(crate) candidate: release::Published,
    pub(crate) payload: crate::core_runtime::Resolved,
    _root_lock: File,
    profile_lease: File,
    root: Dir,
    previous_pointer: Option<Vec<u8>>,
    sdk: String,
    canonical: Value,
    metadata: Value,
    verify_previous_provenance:bool,
}

fn asset_digest<'a>(candidate:&'a Value,asset:&release::Asset)->io::Result<&'a str> {
    candidate["files"].as_array().into_iter().flatten()
        .find(|row|row["name"]==asset.name && row["size"].as_u64()==Some(asset.size))
        .and_then(|row|row["sha256"].as_str()).ok_or_else(||invalid("Missing verified runtime asset digest"))
}

fn copy_archive(mut input:impl Read, mut output:impl Write, size:u64, sha256:&str, sha512:&str, work:&Work)->io::Result<()> {
    let (mut h256,mut h512)=(Sha256::new(),Sha512::new());
    let mut buffer=[0u8;256*1024];
    let mut copied=0u64;
    loop {
        work.check()?;
        let n=input.read(&mut buffer)?;
        work.check()?;
        if n==0 {break;}
        copied+=n as u64;
        if copied>size {return Err(invalid("Runtime archive exceeds the approved size"));}
        output.write_all(&buffer[..n])?;
        h256.update(&buffer[..n]);h512.update(&buffer[..n]);
    }
    if copied!=size || format!("{:x}",h256.finalize())!=sha256 || format!("{:x}",h512.finalize())!=sha512 {
        return Err(invalid("Runtime archive size or checksum mismatch"));
    }
    Ok(())
}

fn current_pointer(root:&Dir,family:&str)->io::Result<Option<Vec<u8>>> {
    root.check()?;
    match crate::core_runtime::update_pointer(&root.path,family) {
        Ok((bytes,_))=>Ok(Some(bytes)),
        Err(error) if error.kind()==io::ErrorKind::NotFound=>Ok(None),
        Err(error)=>Err(error),
    }
}

fn verify_installed_provenance(root:&Dir,family:&str,expected:Option<&[u8]>)->io::Result<()> {
    let (bytes,pointer)=crate::core_runtime::update_pointer(&root.path,family)
        .map_err(|_|core_components::stale("The installed runtime pointer changed. Check again."))?;
    if expected!=Some(&bytes) || crate::core_runtime::published_provenance(&root.path,family,&pointer).is_err() {
        return Err(core_components::stale("The installed runtime channel could not be verified. Check again."));
    }
    Ok(())
}

/// Only the network worker (or a fixture in tests) supplies the transport.
/// The reviewed candidate determines both exact URL names and byte limits.
fn prepare_with<R:Read>(profile:&Path,approval:&ApprovedRelease,work:&Work,
                         mut metadata:impl FnMut(&str,u64)->io::Result<Vec<u8>>,
                         open_archive:impl FnOnce(&str)->io::Result<R>) -> io::Result<PreparedRelease> {
    work.check()?;
    let root=Dir::capture(approval.root())?;
    let lease=crate::core::profile_directory(profile,owner()?)?;
    lease.try_lock().map_err(|_|invalid("The launcher profile is busy"))?;
    let root_lock=lock_runtime_root(&root)?;
    let check_context=||->io::Result<()> {
        work.check()?;
        root.check()?;
        crate::core_entitlements::lease_owner(profile,&lease).map_err(|_|invalid("The launcher profile changed"))?;
        if crate::core_runtime::configured_root(&crate::core::snapshot(profile)?)?!=root.path {
            return Err(core_components::stale("The approved runtime folder changed"));
        }
        Ok(())
    };
    check_context()?;
    let pointer=current_pointer(&root,approval.family())?;
    if !approval.matches_pointer(pointer.as_deref()) {return Err(core_components::stale("The selected runtime changed. Check the release again."));}
    if approval.requires_installed_build() {
        if crate::core_runtime::managed(&root.path,approval.family()).is_err() || verify_installed_provenance(&root,approval.family(),pointer.as_deref()).is_err() {
            return Err(core_components::stale("The installed runtime could not be verified. Check the update again."));
        }
        work.check()?;
    }
    work.phase("Rechecking approved published runtime");
    let sdk=crate::core_account::sdk_version(owner()?)?;
    let (selected,target,raw)=approval.revalidate(env!("CARGO_PKG_VERSION"),&sdk,&mut metadata)?;
    let candidate:Value=serde_json::from_slice(&raw).map_err(io::Error::other)?;
    let (archive,checksum)=(&selected.files[0],&selected.files[1]);
    let archive_hash=asset_digest(&candidate,archive)?;
    let checksum_hash=asset_digest(&candidate,checksum)?;
    let sum=metadata(&checksum.url,checksum.size)?;
    if sum.len() as u64!=checksum.size || format!("{:x}",Sha256::digest(&sum))!=checksum_hash {
        return Err(invalid("Published runtime checksum file differs from the approved candidate"));
    }
    let hash512=checksum_for_archive(&sum,&archive.name)?;
    check_space(&root,archive.size+checksum.size+selected.candidate.size,archive.size)?;
    check_context()?;
    let stage=Stage::with_prefix(&root,".nexus-published-stage-")?;
    let snapshot=stage.dir.child("snapshot")?;
    snapshot.immutable("candidate.json",&raw)?;
    snapshot.immutable(&checksum.name,&sum)?;
    work.phase("Downloading and verifying the published runtime archive");
    let input=open_archive(&archive.url)?;
    let mut output=OpenOptions::new().write(true).create_new(true).mode(0o600)
        .custom_flags(FLAGS).open(snapshot.base().join(&archive.name))?;
    copy_archive(input,&mut output,archive.size,archive_hash,&hash512,work)?;
    output.sync_all()?;
    drop(output);
    let (payload,canonical)=verified_payload(&stage,&snapshot,&selected,&target,&candidate,work)?;
    check_context()?;
    if current_pointer(&root,approval.family())?!=pointer || crate::core_account::sdk_version(owner()?)?!=sdk {
        return Err(core_components::stale("The runtime or SDK changed during preparation"));
    }
    work.phase("Published runtime verified in temporary storage");
    Ok(PreparedRelease{_stage:stage,selected,candidate:target,payload,_root_lock:root_lock,profile_lease:lease,root,
        previous_pointer:pointer,sdk,canonical,metadata:candidate,verify_previous_provenance:approval.requires_installed_build()})
}

struct CleanupTicket {root:PathBuf,family:String,build:String,raw:Vec<u8>}

impl PreparedRelease {
    #[cfg(test)]
    fn publish(self,profile:&Path,work:&Work,state:&mut Publication)->io::Result<()> {
        self.publish_inner(profile,work,state,false).map(drop)
    }

    fn publish_update(self,profile:&Path,work:&Work,state:&mut Publication)->io::Result<()> {
        // Consuming PreparedRelease drops its profile and runtime leases.
        // Cleanup acquires them afresh and is bound to the exact new pointer.
        if let Some(ticket)=self.publish_inner(profile,work,state,true)? {
            let cleanup_work=Work{cancel:work.cancel.clone(),phase:work.phase.clone(),deadline:std::time::Instant::now()+Duration::from_secs(600)};
            let mut report=super::retention::cleanup::Report::default();
            let outcome=super::retention::cleanup::apply(profile,&ticket.root,&ticket.family,&ticket.build,&ticket.raw,&cleanup_work,&mut report);
            state.old_runtime_cleanup=report.update_status(outcome.is_err());
        }
        // The new selection was already committed. A deferred cleanup is not
        // an installation failure and must not stop the rest of Update all.
        Ok(())
    }

    fn publish_inner(self,profile:&Path,work:&Work,state:&mut Publication,automatic:bool)->io::Result<Option<CleanupTicket>> {
        let context=||->io::Result<()> {
            work.check()?;self.root.check()?;
            crate::core_entitlements::lease_owner(profile,&self.profile_lease).map_err(|_|invalid("The launcher profile changed"))?;
            if crate::core_runtime::configured_root(&crate::core::snapshot(profile)?)?!=self.root.path
                || crate::core_account::sdk_version(owner()?)?!=self.sdk
                || current_pointer(&self.root,&self.selected.family)?!=self.previous_pointer {
                return Err(core_components::stale("Runtime folder, selected build or SDK changed before publication"));
            }
            if self.verify_previous_provenance {
                verify_installed_provenance(&self.root,&self.selected.family,self.previous_pointer.as_deref())?;
            }
            Ok(())
        };
        context()?;
        let family=self.root.child("variants")?.child(&self.selected.family)?;
        let reclaim=automatic && self.verify_previous_provenance
            && self.previous_pointer.as_deref().and_then(|bytes|serde_json::from_slice::<Value>(bytes).ok())
                .is_some_and(|previous|previous["buildId"].as_str()!=self.payload.build_id.as_deref());
        let followers=if reclaim {super::retention::preserve_for_published_update(&self.root,&family,&work.cancel)?}
            else {super::retention::validate_followers(&self.root,&family,&self.payload.root,profile,&work.cancel)?};
        let raw=publish_verified(&self.root,&family,PublishInput{checked:&self.payload,canonical:self.canonical.clone(),
            selected:&self.selected,target:&self.candidate,candidate:&self.metadata,old:self.previous_pointer.as_deref(),local:false,followers:&followers},work,state,context)?;
        if reclaim {
            if let Some(build)=state.build.clone() {
                return Ok(Some(CleanupTicket{root:self.root.path.clone(),family:self.selected.family.clone(),build,raw}));
            }
            state.old_runtime_cleanup=Some("incomplete");
            return Ok(None);
        }
        // This publication still owns the shared-runtime lock. Defer cleanup
        // if any prefix or older client cannot be proven safe.
        if let Err(error)=super::retention::after_publication(&self.root,&family,&self.selected.family,self.previous_pointer.as_deref(),&followers,profile,&work.cancel) {
            eprintln!("[nexus] Old runtime cleanup deferred: {error}");
        }
        Ok(None)
    }
}

/// Production transport uses the same fixed HTTPS origins and redirect policy as release discovery.
pub(super) fn install(profile:&Path,approval:&ApprovedRelease,work:&Work,state:&mut Publication)->io::Result<()> {
    let prepared=prepare_with(profile,approval,work,
        |url,max|core_components::fetch(url,max,&work.cancel),
        |url|Ok(core_components::asset_response(url,true,&work.cancel)?.into_body().into_reader()))?;
    prepared.publish_update(profile,work,state)?;
    work.phase("Runtime installed");
    Ok(())
}

pub(super) fn reconcile(profile:&Path,approval:&ApprovedRelease,build:&str,cancel:&AtomicBool)->io::Result<()> {
    let root=Dir::capture(approval.root())?;
    let check=||->io::Result<()> {
        if cancel.load(Ordering::Acquire) {return Err(io::Error::new(io::ErrorKind::Interrupted,"Runtime activation check cancelled"));}
        root.check()?;
        if crate::core_runtime::configured_root(&crate::core::snapshot(profile)?)?!=root.path {
            return Err(core_components::stale("Runtime folder changed after activation"));
        }
        Ok(())
    };
    check()?;
    let before=crate::core_runtime::update_pointer(&root.path,approval.family())?;
    let active=crate::core_runtime::managed(&root.path,approval.family())?;
    check()?;
    if !approval.matches_activation(&before.1) || active.build_id.as_deref()!=Some(build)
        || crate::core_runtime::published_provenance(&root.path,approval.family(),&before.1).is_err()
        || crate::core_runtime::update_pointer(&root.path,approval.family())?.0!=before.0 {
        return Err(core_components::stale("The activated runtime changed. Check again."));
    }
    Ok(())
}

#[cfg(test)]
#[path="core_runtime_published_stage_tests.rs"]
mod tests;
