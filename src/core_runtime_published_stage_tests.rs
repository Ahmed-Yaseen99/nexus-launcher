use super::*;
use crate::core_components::Planner;
use std::{cell::RefCell, collections::BTreeMap, io::Cursor};

const REPO: &str = "domsvoboda/nexus-runtime";
const TAG: &str = "runtime-11.0-gaaaaaaaa";
const ARCHIVE: &str = "nexus-runtime-11.0-gaaaaaaaa-x86_64.tar.xz";
const SUM: &str = "nexus-runtime-11.0-gaaaaaaaa-x86_64.sha512sum";

struct ReleaseFixture {
    _slot: tempfile::TempDir,
    profile: PathBuf,
    root: PathBuf,
    state: Value,
    raw: Value,
    metadata: BTreeMap<String,Vec<u8>>,
    requests: RefCell<Vec<String>>,
    archive: Vec<u8>,
}
impl ReleaseFixture {
    fn new(marker:&str)->Self {
        let (slot,profile,root,source)=super::super::tests::fixture_marker(marker);
        let state=crate::core::snapshot(&profile).unwrap();
        let archive=fs::read(source.join(ARCHIVE)).unwrap();
        let sum=fs::read(source.join(SUM)).unwrap();
        let mut raw:Value=serde_json::from_slice(&fs::read(source.join("candidate.json")).unwrap()).unwrap();
        for label in ["localBuild","diagnosticOnly","promotable","localBuildId"] {raw.as_object_mut().unwrap().remove(label);}
        raw["runId"]="123456".into();
        let mut value=Self{_slot:slot,profile,root,state,raw,metadata:BTreeMap::new(),requests:RefCell::new(Vec::new()),archive};
        value.metadata.insert(Self::url(SUM),sum);
        value.rebuild_metadata();
        value
    }
    fn url(name:&str)->String {format!("https://github.com/{REPO}/releases/download/{TAG}/{name}")}
    fn rebuild_metadata(&mut self) {
        let bytes=serde_json::to_vec(&self.raw).unwrap();
        let mut assets=self.raw["files"].as_array().unwrap().iter().map(|v|{
            let name=v["name"].as_str().unwrap();json!({"name":name,"size":v["size"],"browser_download_url":Self::url(name)})
        }).collect::<Vec<_>>();
        assets.push(json!({"name":"candidate.json","size":bytes.len(),"browser_download_url":Self::url("candidate.json")}));
        let row=json!({"draft":false,"prerelease":false,"tag_name":TAG,"target_commitish":"main","published_at":"2026-11-23T01:00:00Z","assets":assets});
        self.metadata.insert(format!("https://api.github.com/repos/{REPO}/releases?per_page=30"),serde_json::to_vec(&[row]).unwrap());
        self.metadata.insert(Self::url("candidate.json"),bytes);
    }
    fn metadata(&self,url:&str,max:u64)->io::Result<Vec<u8>> {
        self.requests.borrow_mut().push(url.into());
        let bytes=self.metadata.get(url).unwrap_or_else(||panic!("Unexpected metadata {url}"));
        assert!(bytes.len() as u64<=max);
        Ok(bytes.clone())
    }
    fn approval(&self)->ApprovedRelease {self.approval_for(&self.state)}
    fn approval_for(&self,state:&Value)->ApprovedRelease {
        let mut service=Planner::default();
        let result=service.review_fixture(state,&[json!("nexus"),json!({"allowCachyos":false,"allowPrerelease":false})],|u,n|self.metadata(u,n)).unwrap();
        assert_eq!(result["installSupported"],true);
        assert!(service.approve_release(&self.state,"nexus",&"f".repeat(64)).is_err());
        assert!(service.approve_release(&json!({"settings":{}}),"nexus",result["available"]["candidateSha256"].as_str().unwrap()).is_err());
        let digest=&result["available"]["candidateSha256"];
        let mut args=vec![json!("nexus"),digest.clone(),json!({"allowCachyos":false,"allowPrerelease":true})];
        if result["planId"].is_string() {
            let mut unscoped=args.clone();unscoped[2]["allowPrerelease"]=false.into();
            assert!(service.approve_install(state,&unscoped).is_err());
            args.push(result["planId"].clone());
        }
        assert!(service.approve_install(state,&args).is_err());
        args[2]["allowPrerelease"]=false.into();
        service.approve_install(state,&args).unwrap()
    }
    fn scratch_count(&self)->usize {
        fs::read_dir(&self.root).unwrap().filter(|row|row.as_ref().unwrap().file_name().to_string_lossy().starts_with(".nexus-published-stage-")).count()
    }
    fn archive(&self,url:&str,bytes:Vec<u8>)->io::Result<Cursor<Vec<u8>>> {
        assert_eq!(url,Self::url(ARCHIVE));self.requests.borrow_mut().push(url.into());Ok(Cursor::new(bytes))
    }
    fn reject_message(result:io::Result<PreparedRelease>)->String {
        match result {Ok(_)=>panic!("Unexpected verified payload"),Err(e)=>e.to_string()}
    }
}

fn work()->Work {Work {cancel:Arc::new(AtomicBool::new(false)),phase:Arc::new(Mutex::new(String::new())),deadline:Instant::now()+Duration::from_secs(60)}}

#[test]
fn published_stage_verifies_inert_archive_and_holds_leases_without_publication() {
    let f=ReleaseFixture::new("first");
    let approval=f.approval();
    let expected_profile=fs::read(f.profile.join("launcher-state.json")).unwrap();
    fs::write(f.root.join("current.json"),b"preserve global pointer").unwrap();
    let prepared=prepare_with(&f.profile,&approval,&work(),|u,n|f.metadata(u,n),|u|f.archive(u,f.archive.clone())).unwrap();
    assert_eq!(prepared.selected.tag,TAG);assert_eq!(prepared.candidate.commit,"a".repeat(40));
    assert!(prepared.payload.root.starts_with(&f.root));assert!(prepared.payload.root.join("nexus-family.json").is_file());
    assert_eq!(f.scratch_count(),1);
    assert!(crate::core::profile_directory(&f.profile,owner().unwrap()).unwrap().try_lock().is_err());
    assert!(lock_runtime_root(&Dir::capture(&f.root).unwrap()).is_err());
    assert!(!f.root.join("variants").exists());
    let stage=prepared.payload.root.clone();drop(prepared);
    assert!(!stage.exists());assert_eq!(f.scratch_count(),0);
    assert!(lock_runtime_root(&Dir::capture(&f.root).unwrap()).is_ok());
    assert_eq!(fs::read(f.root.join("current.json")).unwrap(),b"preserve global pointer");
    assert_eq!(fs::read(f.profile.join("launcher-state.json")).unwrap(),expected_profile);
    assert_eq!(&f.requests.borrow()[2..],[format!("https://api.github.com/repos/{REPO}/releases?per_page=30"),ReleaseFixture::url("candidate.json"),ReleaseFixture::url(SUM),ReleaseFixture::url(ARCHIVE)]);
    eprintln!("[published-stage] reviewed-candidate-revalidated=true checksum-and-payload-verified=true both-leases-retained=true scratch-cleaned=true no-pointer-written=true");
}

#[test]
fn published_stage_refuses_changed_release_and_checksum_before_opening_archive() {
    let mut f=ReleaseFixture::new("first");
    let approval=f.approval();f.raw["runId"]="123457".into();f.rebuild_metadata();
    let reject=|f:&ReleaseFixture,approval:&ApprovedRelease|ReleaseFixture::reject_message(prepare_with(&f.profile,approval,&work(),|u,n|f.metadata(u,n),|_| -> io::Result<Cursor<Vec<u8>>> {panic!("Archive opened before validating review and checksum")}));
    assert!(reject(&f,&approval).contains("published runtime changed"));
    let approval=f.approval();
    f.metadata.get_mut(&ReleaseFixture::url(SUM)).unwrap()[0]=b'g';
    assert!(reject(&f,&approval).contains("checksum file differs"));
    assert_eq!(f.scratch_count(),0);assert!(!f.root.join("variants").exists());
}

#[test]
fn published_stage_rejects_length_sha256_sha512_and_bad_payload_without_leaving_scratch() {
    let f=ReleaseFixture::new("first");let approved=f.approval();
    let reject=|f:&ReleaseFixture,approval:&ApprovedRelease,bytes:Vec<u8>|ReleaseFixture::reject_message(
        prepare_with(&f.profile,approval,&work(),|u,n|f.metadata(u,n),|u|f.archive(u,bytes)));
    let mut extra=f.archive.clone();extra.push(0);assert!(reject(&f,&approved,extra).contains("exceeds the approved size"));
    assert!(reject(&f,&approved,f.archive[..f.archive.len()-1].to_vec()).contains("size or checksum mismatch"));
    let mut changed=f.archive.clone();changed[0]^=1;assert!(reject(&f,&approved,changed).contains("size or checksum mismatch"));
    assert_eq!(f.scratch_count(),0);assert!(!f.root.join("variants").exists());
    let mut wrong_sum=ReleaseFixture::new("first");
    let sum=format!("{}  {ARCHIVE}\n","f".repeat(128)).into_bytes();
    wrong_sum.raw["files"][1]["sha256"]=format!("{:x}",Sha256::digest(&sum)).into();
    wrong_sum.metadata.insert(ReleaseFixture::url(SUM),sum);wrong_sum.rebuild_metadata();
    assert!(reject(&wrong_sum,&wrong_sum.approval(),wrong_sum.archive.clone()).contains("size or checksum mismatch"));
    assert_eq!(wrong_sum.scratch_count(),0);
    let bad=ReleaseFixture::new("bad-build-id");
    assert!(!reject(&bad,&bad.approval(),bad.archive.clone()).contains("size or checksum mismatch"),"Inert manifest must fail after both hashes pass");
    assert_eq!(bad.scratch_count(),0);assert!(!bad.root.join("variants").exists());
}

#[test]
fn published_stage_cancels_during_archive_read_and_cleans_only_its_scratch() {
    struct Cancelling {input: Cursor<Vec<u8>>, cancel:Arc<AtomicBool>}
    impl Read for Cancelling {
        fn read(&mut self,buffer:&mut [u8])->io::Result<usize> {
            let result=self.input.read(buffer);self.cancel.store(true,Ordering::Release);result
        }
    }
    let f=ReleaseFixture::new("first");let approved=f.approval();let work=work();
    let result=prepare_with(&f.profile,&approved,&work,|u,n|f.metadata(u,n),|url|Ok(Cancelling{input:f.archive(url,f.archive.clone())?,cancel:work.cancel.clone()}));
    assert!(matches!(result,Err(ref e) if e.kind()==io::ErrorKind::Interrupted));
    assert_eq!(f.scratch_count(),0);assert!(!f.root.join("variants").exists());
    assert!(lock_runtime_root(&Dir::capture(&f.root).unwrap()).is_ok());
}

#[test]
fn published_install_activates_only_its_family_and_retains_the_previous_build() {
    let f=ReleaseFixture::new("first");let next=ReleaseFixture::new("later-fixture");
    let unrelated=f.root.join("variants/nexus-cachyos");fs::create_dir_all(&unrelated).unwrap();
    let other=unrelated.join("current.json");fs::write(&other,b"preserve other family").unwrap();
    let global=f.root.join("current.json");fs::write(&global,b"preserve global selection").unwrap();
    let save=f._slot.path().join("inert.sav");fs::write(&save,b"preserve fixture save").unwrap();
    let state_path=f.profile.join("launcher-state.json");let state_bytes=fs::read(&state_path).unwrap();
    let current=f.root.join("variants/nexus/current.json");let mut builds=Vec::new();let mut old=None;
    for release in [&f,&next] {
        let approved=release.approval_for(&f.state);let work=work();
        let stage=prepare_with(&f.profile,&approved,&work,|u,n|release.metadata(u,n),|u|release.archive(u,release.archive.clone())).unwrap();
        let digest=stage.candidate.candidate_sha256.clone();let build=stage.payload.build_id.clone().unwrap();
        let mut outcome=Publication::default();stage.publish(&f.profile,&work,&mut outcome).unwrap();
        assert!(outcome.committed);assert_eq!(outcome.durability,"confirmed");assert_eq!(outcome.build.as_deref(),Some(build.as_str()));
        let pointer=fs::read(&current).unwrap();let public:Value=serde_json::from_slice(&pointer).unwrap();
        assert_eq!(public["releaseTag"],TAG);assert_eq!(public["candidateSha256"],digest);assert_eq!(public["prerelease"],false);
        assert!(public.get("local").is_none());assert_eq!(public["buildId"],build);
        let family=f.root.join("variants/nexus");
        let proof:Value=serde_json::from_slice(&fs::read(family.join("provenance").join(format!("{build}.{digest}.json"))).unwrap()).unwrap();
        assert_eq!(proof["files"],release.raw["files"]);assert!(proof.get("local").is_none());
        assert!(family.join("receipts").join(format!("{build}.json")).is_file());
        if let Some(bytes)=old.replace(pointer) {
            let name=format!("{:x}.json",Sha256::digest(&bytes));
            assert_eq!(fs::read(family.join("preserved").join(name)).unwrap(),bytes);
        }
        builds.push(crate::core_runtime::managed(&f.root,"nexus").unwrap().root);
        assert_eq!(f.scratch_count(),0);
    }
    assert_ne!(builds[0],builds[1]);assert!(builds.iter().all(|path|path.join("nexus-family.json").is_file()));
    assert_eq!(fs::read(other).unwrap(),b"preserve other family");assert_eq!(fs::read(global).unwrap(),b"preserve global selection");
    assert_eq!(fs::read(save).unwrap(),b"preserve fixture save");assert_eq!(fs::read(state_path).unwrap(),state_bytes);
    eprintln!("[published-install] first-install-and-update=true old-runtime-preserved=true exact-family-only=true global-settings-and-saves-unchanged=true");
}

#[test]
fn published_install_rejects_changed_pointer_and_cancel_before_commit() {
    let f=ReleaseFixture::new("first");let approved=f.approval();let job=work();
    let staged=prepare_with(&f.profile,&approved,&job,|u,n|f.metadata(u,n),|u|f.archive(u,f.archive.clone())).unwrap();
    job.cancel.store(true,Ordering::Release);
    let mut outcome=Publication::default();assert!(staged.publish(&f.profile,&job,&mut outcome).is_err());
    assert!(!outcome.committed && !f.root.join("variants").exists());assert_eq!(f.scratch_count(),0);
    let job=work();
    let staged=prepare_with(&f.profile,&approved,&job,|u,n|f.metadata(u,n),|u|f.archive(u,f.archive.clone())).unwrap();
    let family=f.root.join("variants/nexus");fs::create_dir_all(&family).unwrap();
    let external=family.join("current.json");let payload=b"{\"newOwner\":true}";
    fs::write(&external,payload).unwrap();
    let mut outcome=Publication::default();let error=staged.publish(&f.profile,&job,&mut outcome).unwrap_err();
    assert!(error.to_string().contains("changed"));assert!(!outcome.committed);
    assert_eq!(fs::read(&external).unwrap(),payload);assert!(!family.join("releases").exists());assert_eq!(f.scratch_count(),0);
    let rejected=prepare_with(&f.profile,&approved,&job,|_,_|panic!("Should refuse the changed pointer before fetching metadata"),
        |_|->io::Result<Cursor<Vec<u8>>>{panic!("Should not open archive")});
    assert!(ReleaseFixture::reject_message(rejected).contains("selected runtime changed"));
}

#[test]
fn published_batch_uses_only_installed_channel_and_reconciles_without_archive() {
    let f=ReleaseFixture::new("first");let mut next=ReleaseFixture::new("next-component");
    let check=|release:&ReleaseFixture,family|core_components::batch_family_fixture(&f.root,family,|u,n|release.metadata(u,n));
    let (row,target)=check(&f,"nexus");assert_eq!(row["state"],"skipped");assert!(target.is_none());
    assert!(f.requests.borrow().is_empty());
    let work=work();let first=f.approval();
    let staged=prepare_with(&f.profile,&first,&work,|u,n|f.metadata(u,n),|u|f.archive(u,f.archive.clone())).unwrap();
    staged.publish(&f.profile,&work,&mut Publication::default()).unwrap();
    let (row,target)=check(&f,"nexus");assert_eq!(row["state"],"unchanged");assert!(target.is_none());
    let (row,target)=check(&next,"nexus-cachyos");assert_eq!(row["state"],"skipped");assert!(target.is_none());
    let list_url=format!("https://api.github.com/repos/{REPO}/releases?per_page=30");
    let mut list:Vec<Value>=serde_json::from_slice(&next.metadata[&list_url]).unwrap();
    let mut prerelease=list[0].clone();prerelease["published_at"]="2026-11-24T00:00:00Z".into();prerelease["prerelease"]=true.into();
    list.insert(0,prerelease);next.metadata.insert(list_url,serde_json::to_vec(&list).unwrap());
    let (row,target)=check(&next,"nexus");assert_eq!(row["state"],"ready");assert_eq!(row["channel"],"stable");
    let target=target.unwrap();
    let active=crate::core_runtime::update_pointer(&f.root,"nexus").unwrap().1;
    let proof=f.root.join("variants/nexus/provenance").join(format!("{}.{}.json",active["buildId"].as_str().unwrap(),active["candidateSha256"].as_str().unwrap()));
    let original=fs::read(&proof).unwrap();let mut forged:Value=serde_json::from_slice(&original).unwrap();
    forged["prerelease"]=true.into();fs::write(&proof,serde_json::to_vec(&forged).unwrap()).unwrap();
    let requests=next.requests.borrow().len();
    let (row,unsupported)=check(&next,"nexus");assert_eq!(row["state"],"deferred");assert!(unsupported.is_none());
    let rejected=prepare_with::<Cursor<Vec<u8>>>(&f.profile,&target,&work,|_,_|panic!("Changed provenance must stop before network"),|_|unreachable!());
    assert!(ReleaseFixture::reject_message(rejected).contains("could not be verified"));
    assert_eq!(next.requests.borrow().len(),requests);
    fs::write(&proof,original).unwrap();
    let prepared=prepare_with(&f.profile,&target,&work,|u,n|next.metadata(u,n),|u|next.archive(u,next.archive.clone())).unwrap();
    assert!(!prepared.selected.prerelease,"Newer prerelease must not replace a stable-channel candidate");
    let build=prepared.payload.build_id.clone().unwrap();let mut result=Publication::default();
    prepared.publish(&f.profile,&work,&mut result).unwrap();assert!(result.committed);
    let requests=next.requests.borrow().len();
    let pointer=f.root.join("variants/nexus/current.json");let before=fs::read(&pointer).unwrap();
    reconcile(&f.profile,&target,&build,&work.cancel).unwrap();
    assert!(reconcile(&f.profile,&target,&"f".repeat(64),&work.cancel).is_err());
    assert_eq!(fs::read(&pointer).unwrap(),before);assert_eq!(next.requests.borrow().len(),requests);
    eprintln!("[component-runtime] absent-family-not-queried=true existing-version-recognized=true exact-installed-channel=true verified-inert-update=true reconcile-does-not-download-or-write=true");
}

#[test]
fn published_retention_retires_only_the_unreferenced_generation_after_three_updates() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let first=ReleaseFixture::new("retention-a");let second=ReleaseFixture::new("retention-b");
    let third=ReleaseFixture::new("retention-c");let fourth=ReleaseFixture::new("retention-d");
    let save=first._slot.path().join("compatdata/game/pfx/sentinel.sav");fs::create_dir_all(save.parent().unwrap()).unwrap();
    fs::write(&save,b"save stays").unwrap();
    let cache=save.with_file_name("Wine Cache");
    fs::create_dir(&cache).unwrap();
    fs::set_permissions(&cache,fs::Permissions::from_mode(0o775)).unwrap();
    let mut retained=Vec::new();
    for release in [&first,&second,&third,&fourth] {
        let approval=release.approval_for(&first.state);let job=work();
        let stage=prepare_with(&first.profile,&approval,&job,|u,n|release.metadata(u,n),|u|release.archive(u,release.archive.clone())).unwrap();
        stage.publish(&first.profile,&job,&mut Publication::default()).unwrap();
        let current=crate::core_runtime::managed(&first.root,"nexus").unwrap().root;
        let lease=crate::core_runtime_import::hold_runtime(&first.root).unwrap().unwrap();
        assert!(lock_runtime_root(&Dir::capture(&first.root).unwrap()).is_err());drop(lease);
        let alias=crate::core_runtime_import::current_files(&current).unwrap().unwrap();
        assert_eq!(alias.canonicalize().unwrap(),current.join("files"));
        if retained.is_empty() {
            symlink(current.join("files/bin/wine"),cache.join("old-build-link")).unwrap();
            symlink(alias.join("bin/wine"),cache.join("follows-current")).unwrap();
        }
        retained.push(current);
    }
    assert!(retained[0].exists(),"absolute link to old generation keeps it");
    assert!(!retained[1].exists(),"old non-referenced generation is reclaimed");
    assert!(retained[2].exists()&&retained[3].exists(),"rollback and active versions remain");
    assert_eq!(fs::read(save).unwrap(),b"save stays");
    assert_eq!(fs::metadata(&cache).unwrap().permissions().mode()&0o777,0o775);
    assert_eq!(cache.join("follows-current").canonicalize().unwrap(),retained[3].join("files/bin/wine"));
}

#[test]
fn published_update_keeps_unscannable_prefixes_and_rebases_only_the_opened_title() {
    use std::os::unix::fs::{PermissionsExt,symlink};
    let first=ReleaseFixture::new("pinned-a");let second=ReleaseFixture::new("pinned-b");let third=ReleaseFixture::new("pinned-c");
    let publish=|release:&ReleaseFixture| {
        let approval=release.approval_for(&first.state);let job=work();
        let stage=prepare_with(&first.profile,&approval,&job,|u,n|release.metadata(u,n),|u|release.archive(u,release.archive.clone())).unwrap();
        let mut state=Publication::default();stage.publish(&first.profile,&job,&mut state).unwrap();assert!(state.committed);
        crate::core_runtime::managed(&first.root,"nexus").unwrap()
    };
    let old=publish(&first);
    let alias=crate::core_runtime_import::current_files(&old.root).unwrap().unwrap();
    let compat=first._slot.path().join("compatdata/game");let prefix=compat.join("pfx");
    let other=first._slot.path().join("compatdata/other/pfx/drive_c/windows/system32");
    let dirty=prefix.join("drive_c/windows/Packer");
    let system=prefix.join("drive_c/windows/system32");
    for path in [&dirty,&other,&system]{fs::create_dir_all(path).unwrap();}
    fs::set_permissions(&dirty,fs::Permissions::from_mode(0o777)).unwrap();
    let save=prefix.join("canary.sav");fs::write(&save,b"unchanged save").unwrap();
    let component="lib/wine/x86_64-windows/xgameruntime.dll";
    for path in [&prefix,&system,&dirty,&other]{symlink(alias.join(component),path.join("xgameruntime.dll")).unwrap();}
    let missing=alias.parent().unwrap().join("releases").join("d".repeat(64)).join("files/lib/wine/x86_64-windows/winhttp.dll");
    symlink(&missing,system.join("winhttp.dll")).unwrap();

    let intermediate=publish(&second);
    let current=publish(&third);
    for previous in [&old,&intermediate]{assert!(previous.root.is_dir());}
    assert_eq!(alias.canonicalize().unwrap(),old.root.join("files"));
    assert_eq!(fs::read_link(&alias).unwrap().components().next(),Some(std::path::Component::CurDir),
        "the previous launcher must not be able to advance the now-frozen alias");
    let family=Dir::capture(alias.parent().unwrap()).unwrap();
    assert!(super::super::retention::set_link(&family,current.build_id.as_deref().unwrap()).is_err());
    assert_eq!(crate::core_runtime_import::current_files(&current.root).unwrap().unwrap(),current.root.join("files"));

    crate::core_proton::rebase_fixture(&compat,&current).unwrap();
    assert_eq!(system.join("xgameruntime.dll").canonicalize().unwrap(),current.root.join("files").join(component));
    for path in [&prefix,&other,&dirty]{assert_eq!(fs::read_link(path.join("xgameruntime.dll")).unwrap(),alias.join(component));}
    assert_eq!(fs::read_link(system.join("winhttp.dll")).unwrap(),missing);
    assert_eq!(fs::read(&save).unwrap(),b"unchanged save");
    assert_eq!(dirty.metadata().unwrap().permissions().mode()&0o777,0o777);
}

#[test]
fn explicit_runtime_cleanup_rebases_only_owned_slots_and_reclaims_the_older_build() {
    use std::os::unix::fs::{DirBuilderExt,PermissionsExt,symlink};
    let first=ReleaseFixture::new("cleanup-old");let next=ReleaseFixture::new("cleanup-new");
    let publish=|release:&ReleaseFixture| {
        let approval=release.approval_for(&first.state);let job=work();
        let stage=prepare_with(&first.profile,&approval,&job,|u,n|release.metadata(u,n),|u|release.archive(u,release.archive.clone())).unwrap();
        let mut state=Publication::default();stage.publish(&first.profile,&job,&mut state).unwrap();assert!(state.committed);
        crate::core_runtime::managed(&first.root,"nexus").unwrap()
    };
    let old=publish(&first);
    let alias=crate::core_runtime_import::current_files(&old.root).unwrap().unwrap();
    let compat=first._slot.path().join("compatdata/game");let pfx=compat.join("pfx");
    let system=pfx.join("drive_c/windows/system32");let wow=pfx.join("drive_c/windows/syswow64");
    let cache=pfx.join("drive_c/windows/Packer");
    for path in [&system,&wow,&cache]{fs::DirBuilder::new().recursive(true).mode(0o700).create(path).unwrap();}
    fs::set_permissions(&cache,fs::Permissions::from_mode(0o777)).unwrap();
    let save=pfx.join("canary.sav");fs::write(&save,b"never change progress").unwrap();
    let x64="lib/wine/x86_64-windows/xgameruntime.dll";let x86="lib/wine/i386-windows/winhttp.dll";
    symlink(alias.join(x64),system.join("xgameruntime.dll")).unwrap();
    symlink(old.root.join("files").join(x86),wow.join("winhttp.dll")).unwrap();
    // Out-of-scope slot that happens to look like a Wine DLL must not move.
    let custom=cache.join("xgameruntime.dll");symlink(alias.join(x64),&custom).unwrap();
    let vendor=system.join("Vendor/xgameruntime.dll");fs::create_dir(vendor.parent().unwrap()).unwrap();
    symlink(alias.join(x64),&vendor).unwrap();
    symlink("../../../../totally missing",pfx.join("irrelevant link")).unwrap();
    let foreign=first.root.join("variants/nexus-cachyos/unrelated");fs::create_dir_all(foreign.parent().unwrap()).unwrap();
    fs::write(&foreign,b"other family").unwrap();
    let active=publish(&next);let active_id=active.build_id.as_deref().unwrap();
    let active_raw=crate::core_runtime::update_pointer(&first.root,"nexus").unwrap().0;
    assert_eq!(alias.canonicalize().unwrap(),old.root.join("files"));
    let cleanup=|| {
        let mut report=super::super::retention::cleanup::Report::default();
        super::super::retention::cleanup::apply(&first.profile,&first.root,"nexus",active_id,&active_raw,&work(),&mut report).unwrap();
        report.view("nexus",None)
    };
    let held=directory(&compat).unwrap();held.try_lock().unwrap();
    let mut report=super::super::retention::cleanup::Report::default();
    assert!(super::super::retention::cleanup::apply(&first.profile,&first.root,"nexus",active_id,&active_raw,&work(),&mut report).is_err());
    assert_eq!(system.join("xgameruntime.dll").canonicalize().unwrap(),old.root.join("files").join(x64));
    drop(held);
    let old_module=old.root.join("files").join(x64);
    let payload=fs::read(&old_module).unwrap();fs::write(&old_module,b"custom component").unwrap();
    let unknown=cleanup();assert_eq!(unknown["removed"],0);assert_eq!(unknown["rebased"],0);
    assert_eq!(fs::read(system.join("xgameruntime.dll")).unwrap(),b"custom component");
    fs::write(&old_module,payload).unwrap();
    let kept=cleanup();assert_eq!(kept["removed"],0);assert_eq!(kept["rebased"],1);assert_eq!(kept["remaining"],1);
    assert_eq!(fs::read_link(&custom).unwrap(),alias.join(x64));
    assert_eq!(fs::read_link(&vendor).unwrap(),alias.join(x64));
    assert!(old.root.is_dir());
    assert_eq!(system.join("xgameruntime.dll").canonicalize().unwrap(),old.root.join("files").join(x64));
    assert_eq!(wow.join("winhttp.dll").canonicalize().unwrap(),active.root.join("files").join(x86));
    // The test owns this one explicitly-created link inside its temp prefix.
    fs::remove_file(&custom).unwrap();
    fs::remove_file(&vendor).unwrap();
    // The final endpoint is current but the intermediate old directory is used.
    let indirect=pfx.join("generation parent");
    symlink(old.root.join("..").join(active_id).join("files").join(x64),&indirect).unwrap();
    assert_eq!(cleanup()["remaining"],1);
    fs::remove_file(indirect).unwrap();
    let extra=old.root.join("unrecognized-user-file");fs::write(&extra,b"must not remove unverified data").unwrap();
    let unverified=cleanup();assert_eq!(unverified["removed"],0);assert_eq!(unverified["remaining"],1);
    assert_eq!(fs::read(&extra).unwrap(),b"must not remove unverified data");
    fs::remove_file(extra).unwrap();
    let cleaned=cleanup();assert_eq!(cleaned["removed"],1);assert_eq!(cleaned["remaining"],0);
    assert!(!old.root.exists());assert_eq!(alias.canonicalize().unwrap(),active.root.join("files"));
    assert_eq!(fs::read_link(&alias).unwrap().components().next(),Some(std::path::Component::CurDir));
    assert_eq!(fs::read(&save).unwrap(),b"never change progress");
    assert_eq!(fs::read(&foreign).unwrap(),b"other family");
    assert_eq!(cache.metadata().unwrap().permissions().mode()&0o777,0o777);
    assert_eq!(cleanup()["removed"],0);
}

#[test]
fn published_update_automatically_reclaims_old_runtime_unless_a_prefix_still_references_it() {
    use std::os::unix::fs::{DirBuilderExt,PermissionsExt,symlink};
    for keep_dependency in [false,true] {
        let first=ReleaseFixture::new("automatic-cache-old");let next=ReleaseFixture::new("automatic-cache-new");
        let publish=|release:&ReleaseFixture| {
            let approval=release.approval_for(&first.state);let job=work();
            let stage=prepare_with(&first.profile,&approval,&job,|u,n|release.metadata(u,n),|u|release.archive(u,release.archive.clone())).unwrap();
            let mut state=Publication::default();stage.publish_update(&first.profile,&job,&mut state).unwrap();
            assert!(state.committed && state.durability=="confirmed");
            (crate::core_runtime::managed(&first.root,"nexus").unwrap(),state.old_runtime_cleanup)
        };
        let (old,notice)=publish(&first);assert_eq!(notice,None);
        let alias=crate::core_runtime_import::current_files(&old.root).unwrap().unwrap();
        let pfx=first._slot.path().join("compatdata/game/pfx");
        let system=pfx.join("drive_c/windows/system32");let cache=pfx.join("drive_c/windows/Installer");
        for dir in [&system,&cache] {fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).unwrap();}
        fs::set_permissions(&cache,fs::Permissions::from_mode(0o777)).unwrap();
        let save=pfx.join("progress.sav");fs::write(&save,b"never move these bytes").unwrap();
        let xgr="lib/wine/x86_64-windows/xgameruntime.dll";
        let relative=Path::new("../../../../../../").join("runtimes/variants/nexus/.nexus-active-files").join(xgr);
        symlink(&relative,system.join("xgameruntime.dll")).unwrap();
        assert_eq!(system.join("xgameruntime.dll").canonicalize().unwrap(),alias.join(xgr).canonicalize().unwrap());
        let pending_compat=first._slot.path().join("compatdata/Pending title");
        fs::DirBuilder::new().mode(0o700).create(&pending_compat).unwrap();
        let pending=crate::core_save_import::cleanup_pending_fixture(&pending_compat,&old.root);
        let pending_receipt=pending_compat.join(".nexus-pending-prefix-v1.json");
        let receipt=fs::read(&pending_receipt).unwrap();
        let relative_cache="share/default_pfx/drive_c/windows/Installer/aec3.msi";
        if keep_dependency {symlink(alias.join(relative_cache),cache.join("aec3.msi")).unwrap();}
        else {fs::write(cache.join("aec3.msi"),b"local copy, not a dependency").unwrap();}

        let (active,notice)=publish(&next);
        assert_ne!(active.root,old.root);
        assert!(active.root.join("files/share/default_pfx/drive_c/windows/Installer/6f0.msi").is_file());
        assert!(!active.root.join("files").join(relative_cache).exists());
        assert_eq!(fs::read_link(system.join("xgameruntime.dll")).unwrap(),relative);
        let correct=if keep_dependency {&old.root}else{&active.root};
        assert_eq!(system.join("xgameruntime.dll").canonicalize().unwrap(),correct.join("files").join(xgr));
        assert_eq!(fs::read(pending_receipt).unwrap(),receipt);
        assert_eq!(fs::read_link(pending.join("dosdevices/c:")).unwrap(),Path::new("../drive_c"));
        assert!(!pending_compat.join("pfx").exists());
        assert_eq!(fs::read(save).unwrap(),b"never move these bytes");
        assert_eq!(cache.metadata().unwrap().permissions().mode()&0o777,0o777);
        if keep_dependency {
            assert_eq!(notice,Some("referenced"));assert!(old.root.is_dir());
            assert_eq!(cache.join("aec3.msi").canonicalize().unwrap(),old.root.join("files").join(relative_cache));
        } else {
            assert_eq!(notice,None);assert!(!old.root.exists());
            assert_eq!(fs::read(cache.join("aec3.msi")).unwrap(),b"local copy, not a dependency");
        }
    }
}
