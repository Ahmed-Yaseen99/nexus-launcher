//! Explicit, verified rollback of one family. The other family is never visited.
use super::*;

pub(crate) const REVIEW:&str="runtime-rollback-preview";
pub(crate) const APPLY:&str="runtime-rollback";
const LIMIT:u64=64*1024;

struct Selection { raw:Vec<u8>, current:Value, previous:Vec<u8>, candidate:Value, stamp:String }
fn previous(root:&Dir,family:&Dir,id:&str)->io::Result<Selection> {
    let no=||invalid("No unambiguous previous build remains for this runtime family");
    let (raw,current)=crate::core_runtime::update_pointer(&root.path,id)?;
    let family_archive=Dir::capture(&family.path.join("preserved"))?;
    let mut candidates=std::collections::BTreeMap::new();
    for (i,entry) in fs::read_dir(family_archive.base())?.enumerate() {
        if i>=256 {return Err(no());}
        let entry=entry?;
        let name=entry.file_name();
        let Some((name,digest))=name.to_str().and_then(|name|Some((name,name.strip_suffix(".json")?))).filter(|(_,s)|crate::core_backend_release::hex(s,64)) else {continue;};
        let Ok(bytes)=family_archive.read(name,LIMIT) else{continue;};
        if format!("{:x}",Sha256::digest(&bytes))!=digest {continue;}
        let Ok(candidate)=serde_json::from_slice::<Value>(&bytes) else{continue;};
        let Some(build)=candidate["buildId"].as_str().filter(|b|crate::core_backend_release::hex(b,64)) else{continue;};
        if candidate["buildId"]==current["buildId"] || crate::core_runtime::verify_managed_build(&root.path,id,&candidate,false).is_err() {continue;}
        if let Some((existing,_))=candidates.insert(build.to_owned(),(bytes.clone(),candidate)) {
            if existing!=bytes {return Err(no());}
        }
    }
    let (previous,candidate)=if let Ok(bytes)=family.read("rollback.json",LIMIT) {
        let v:Value=serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        let active=format!("{:x}",Sha256::digest(&raw));
        if v["active"]==active {
            let digest=v["previous"].as_str().ok_or_else(no)?;
            candidates.into_values().find(|(b,_)|format!("{:x}",Sha256::digest(b))==digest).ok_or_else(no)?
        } else {return Err(no());}
    } else if candidates.len()==1 {candidates.into_values().next().unwrap()} else {return Err(no());};
    let stamp=format!("{:x}",Sha256::digest(serde_json::to_vec(&json!([&root.path,id,&raw,&previous])).map_err(io::Error::other)?));
    Ok(Selection{raw,current,previous,candidate,stamp})
}

fn root_family(profile:&Path,id:&str)->io::Result<(Dir,Dir)> {
    release::repository(id)?;
    let root=Dir::capture(&crate::core_runtime::configured_root(&crate::core::snapshot(profile)?)?)?;
    let family=Dir::capture(&root.path.join("variants").join(id))?;
    Ok((root,family))
}
pub(crate) fn review(profile:&Path,id:&str)->io::Result<Value> {
    let (root,family)=root_family(profile,id)?;
    let selected=previous(&root,&family,id)?;
    Ok(json!({"family":id,"current":selected.current["buildId"],"previous":selected.candidate["buildId"],"review":selected.stamp}))
}
// The archived digest is already immutable; this sidecar makes the immediate
// previous selection unambiguous even when another build is retained for saves.
pub(super) fn record(family:&Dir,current:&[u8],previous:&[u8])->io::Result<()> {
    let archive=family.child("preserved")?;
    let digest=format!("{:x}",Sha256::digest(previous));
    archive.immutable(&format!("{digest}.json"),previous)?;
    let mut tmp=tempfile::NamedTempFile::new_in(family.base())?;
    serde_json::to_writer(tmp.as_file_mut(),&json!({"active":format!("{:x}",Sha256::digest(current)),"previous":digest})).map_err(io::Error::other)?;
    tmp.as_file().sync_all()?;
    tmp.persist(family.base().join("rollback.json")).map_err(|e|e.error)?;
    family.fd.sync_all()
}
fn apply(profile:&Path,id:&str,review:&str,work:&Work,state:&mut Publication)->io::Result<()> {
    let lease=crate::core::profile_directory(profile,owner()?)?;
    lease.try_lock().map_err(|_|invalid("Finish the current launcher operation before rolling back"))?;
    let (root,family)=root_family(profile,id)?;
    let _lock=lock_runtime_root(&root)?;
    let picked=previous(&root,&family,id)?;
    if picked.stamp!=review {return Err(invalid("The selected runtime changed. Review the rollback again."));}
    let current=picked.current["buildId"].as_str().ok_or_else(||invalid("No active managed runtime"))?;
    let build=picked.candidate["buildId"].as_str().ok_or_else(||invalid("No retained runtime"))?;
    work.phase("Verifying the retained runtime");
    let target=crate::core_runtime::verify_managed_build(&root.path,id,&picked.candidate,true)?;
    let followers=retention::validate_followers(&root,&family,&target.root,profile,&work.cancel)?;
    work.check()?;root.check()?;family.check()?;
    if family.pointer()?.as_deref()!=Some(&picked.raw) {return Err(invalid("The current runtime changed before rollback"));}
    let mut tmp=tempfile::NamedTempFile::new_in(family.base())?;
    tmp.write_all(&picked.previous)?;tmp.as_file().sync_all()?;
    followers.preserve(&family)?;
    if followers.may_redirect(){retention::set_link(&family,build)?;}
    if let Err(e)=tmp.persist(family.base().join("current.json")) {
        if followers.may_redirect(){let _=retention::set_link(&family,current);}
        return Err(e.error);
    }
    state.committed=true;state.build=Some(build.to_owned());state.durability="unconfirmed";
    family.fd.sync_all()?;
    record(&family,&picked.previous,&picked.raw)?;
    state.durability="confirmed";
    Ok(())
}
impl Service {
    pub(crate) fn start_rollback(&mut self,profile:&Path,request:&str,id:&str,stamp:&str)->io::Result<()> {
        if self.busy() || !crate::core_backend_release::hex(stamp,64) {return Err(invalid("Review the previous runtime before rolling back"));}
        release::repository(id)?;
        let profile=profile.to_owned();let family=id.to_owned();let id=family.clone();let stamp=stamp.to_owned();
        let cancel=Arc::new(AtomicBool::new(false));let phase=Arc::new(Mutex::new("Preparing runtime rollback".into()));
        let work=Work{cancel:cancel.clone(),phase:phase.clone(),deadline:Instant::now()+Duration::from_secs(180)};
        let worker=std::thread::Builder::new().name("nexus-runtime-rollback".into()).spawn(move||{
            let mut state=Publication::default();let result=apply(&profile,&id,&stamp,&work,&mut state);
            json!({"family":id,"success":result.is_ok(),"committed":state.committed,"buildId":state.build,"durability":state.durability,"error":result.err().map(|e|e.to_string())})
        })?;
        self.job=Some(Job{request:request.into(),family,cancel,phase,worker:Some(worker)});Ok(())
    }
}
