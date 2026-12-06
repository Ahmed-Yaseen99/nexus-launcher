//! Owned full-replacement staging only. No rename, original-file write or registration.
#[path="core_game_update_recovery.rs"]
mod recovery;
#[path="core_game_update_seal.rs"]
mod seal;
pub(crate)use recovery::Recovered;
use super::Target;
use crate::core::{beneath,directory,invalid};
use serde_json::{json,Value};
use std::{fs::{self,File,OpenOptions},io::{self,Write},os::unix::fs::{DirBuilderExt,MetadataExt,OpenOptionsExt},path::{Path,PathBuf}};

struct PinnedDir{path:PathBuf,fd:File}
impl PinnedDir{
 fn open(path:&Path)->io::Result<Self>{let fd=directory(path)?;let m=fd.metadata()?;if m.uid()!=fs::metadata("/proc/self")?.uid()||m.mode()&0o022!=0||path.canonicalize()?!=path{return Err(invalid("Update storage must be canonical, owned and not writable by others"));}let dir=Self{path:path.into(),fd};dir.check()?;Ok(dir)}
 fn check(&self)->io::Result<()>{let a=self.fd.metadata()?;let b=fs::symlink_metadata(&self.path)?;if !b.is_dir()||(a.dev(),a.ino())!=(b.dev(),b.ino())||b.uid()!=a.uid()||b.mode()&0o022!=0||self.path.canonicalize()?!=self.path{return Err(invalid("Update directory identity changed"));}Ok(())}
}
fn write_new(dir:&PinnedDir,name:&str,value:&Value)->io::Result<()>{dir.check()?;let mut file=OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits()).open(beneath(&dir.fd).join(name))?;file.write_all(&serde_json::to_vec(value).map_err(io::Error::other)?)?;file.sync_all()?;dir.fd.sync_all()}

// The factory ties this guard to Prepared: its profile lease and SDK fd cannot
// be dropped while the supervised transfer or verified handle is still in use.
pub(crate)struct Destination<'proof>{_proof:std::marker::PhantomData<&'proof crate::core_install::Prepared>,profile:PathBuf,profile_key:Value,account_key:String,recovered:bool,target:Target,parent:PinnedDir,outer:PinnedDir,payload:PinnedDir,base:String,content:String,market:String,latest:String}
pub(crate)struct VerifiedStage<'proof>{destination:Destination<'proof>,receipt:Value}
impl VerifiedStage<'_>{
 pub fn view(&self)->&Value{&self.receipt}
 pub fn revalidate(&self)->io::Result<()>{self.destination.check_ready(&self.receipt)}
}
impl<'proof> Destination<'proof>{
 pub(crate)fn claim(profile:&Path,game:&Value,base:&str,content:&str,market:&str,latest:&str,account_key:&str)->io::Result<Self>{
  if !crate::core_entitlements::product_id(base)||!crate::core_package_plan::content_id(content)||!crate::core_entitlements::market_code(market)||account_key.len()!=64||!account_key.bytes().all(|c|c.is_ascii_hexdigit()){return Err(invalid("A verified PC package and Store market are required"));}
  let profile_key=recovery::profile_key(profile)?;let target=Target::capture(profile,game)?;let version=crate::core_game_updates::version(latest).ok_or_else(||invalid("Invalid update target version"))?;if Some(version)<=crate::core_game_updates::version(&target.version){return Err(invalid("The update must be newer than the installed version"));}
  let original=Path::new(game["path"].as_str().ok_or_else(||invalid("Missing update target"))?);let parent=PinnedDir::open(original.parent().ok_or_else(||invalid("No safe update parent"))?)?;
  let temp=tempfile::Builder::new().prefix(".nexus-update-").tempdir_in(beneath(&parent.fd))?;let leaf=temp.path().file_name().ok_or_else(||invalid("Missing private stage name"))?;let outer=PinnedDir::open(&parent.path.join(leaf))?;
  fs::DirBuilder::new().recursive(false).mode(0o700).create(beneath(&outer.fd).join("payload"))?;let payload=PinnedDir::open(&outer.path.join("payload"))?;let a=parent.fd.metadata()?;let b=payload.fd.metadata()?;if a.dev()!=b.dev()||payload.path.starts_with(original)||original.starts_with(&outer.path){return Err(invalid("Update staging must be separate on the original filesystem"));}
  let result=Self{_proof:std::marker::PhantomData,profile:profile.into(),profile_key,account_key:account_key.into(),recovered:false,target,parent,outer,payload,base:base.into(),content:content.into(),market:market.into(),latest:latest.into()};result.assert_current()?;
  write_new(&result.outer,"plan.json",&result.plan()?)?;
  // Keep partial payloads for explicit recovery. Never auto-delete an interrupted update.
  let _kept=temp.keep();Ok(result)
 }
 pub(crate)fn assert_current(&self)->io::Result<()>{self.parent.check()?;self.outer.check()?;self.payload.check()?;let original=Path::new(self.target.game["path"].as_str().ok_or_else(||invalid("Missing original update path"))?);let old=directory(original)?.metadata()?;let device=self.parent.fd.metadata()?.dev();if old.dev()!=device||self.payload.fd.metadata()?.dev()!=device||original.starts_with(&self.outer.path)||self.payload.path.starts_with(original){return Err(invalid("Update stage overlaps the original or changed filesystem"));}self.target.assert_current(&self.profile)}
 pub(crate)fn assert_saved(&self,profile:&Path,offer:&str,base:&str,content:&str,market:&str)->io::Result<()>{self.assert_current()?;if profile!=self.profile||self.target.game["storeId"]!=offer||self.base!=base||self.content!=content||self.market!=market{return Err(invalid("Update proof no longer describes this stage"));}let current=crate::core::snapshot(profile)?;if !current["games"].as_array().is_some_and(|rows|rows.iter().any(|row|row==&self.target.game)){return Err(invalid("The saved game changed before update staging"));}Ok(())}
 pub(crate)fn available_bytes(&self)->io::Result<u64>{self.parent.check()?;let stats=nix::sys::statvfs::fstatvfs(&self.parent.fd).map_err(io::Error::from)?;(stats.fragment_size()as u64).checked_mul(stats.blocks_available()as u64).ok_or_else(||invalid("Update storage capacity unavailable"))}
 pub(crate)fn path_for_sdk(&self)->io::Result<&Path>{self.assert_current()?;Ok(&self.payload.path)}
 pub(crate)fn before_spawn(&self)->io::Result<()>{self.assert_current()?;if !self.recovered&&fs::read_dir(beneath(&self.payload.fd))?.next().is_some(){return Err(invalid("A new update must start in its own empty payload directory"));}Ok(())}
 fn verify(&self,bytes:u64)->io::Result<Value>{
  self.assert_current()?;if bytes==0&&!self.recovered{return Err(invalid("No completed update transfer"));}
  let uid=fs::metadata("/proc/self")?.uid();let(name,_)=crate::core_install_state::verified_game(&self.payload.fd,&self.base,uid)?;let inspected=crate::core_import::inspect(&self.payload.path)?;
  if inspected["installState"]!="ready"||inspected["installedVersion"]!=self.latest||name!=self.target.package||inspected["packageName"]!=self.target.package{return Err(invalid("The staged package does not match the verified update identity and version"));}
  Ok(json!({"schema":2,"kind":"game-update-stage","state":"ready","gameId":self.target.game["id"],"originalPath":self.target.game["path"],"stagePath":self.payload.path,"installedVersion":self.target.version,"latestVersion":self.latest,"baseProductId":self.base,"selectedContentId":self.content,"market":self.market,"bytes":bytes,"published":false}))
 }
 fn sealed_receipt(&self, bytes: u64) -> io::Result<Value> {
    let manifest = super::manifest_hash(&self.payload.path, 0o022)?;
   let mut receipt = self.verify(bytes)?;
   let owner = self.payload.fd.metadata()?.uid();
   receipt["payloadSeal"] = seal::capture(&self.payload.fd, owner)?;
   // Verify original and staged manifests again after the potentially long read.
   let checked = self.verify(bytes)?;
    if super::manifest_hash(&self.payload.path, 0o022)? != manifest || !checked.as_object().unwrap().iter().all(|(key,value)|receipt.get(key)==Some(value)) {
     return Err(invalid("Update package metadata changed while verifying its contents"));
   }
   Ok(receipt)
 }
 fn check_ready(&self, row: &Value) -> io::Result<()> {
   let bytes = row["bytes"].as_u64().ok_or_else(||invalid("Missing completed update bytes"))?;
   if row["zeroTransferVerified"].as_bool()!=Some(bytes==0) { return Err(invalid("Invalid completed update transfer record")); }
   if row["payloadSeal"]["algorithm"]!="sha256-tree-v1" {
     return Err(invalid("This older stage has no full content seal. Keep it and prepare a new stage."));
   }
   let mut expected = self.sealed_receipt(bytes)?;
   expected["zeroTransferVerified"] = (bytes==0).into();
   if expected!=*row { return Err(invalid("The staged update or its completion record changed after verification")); }
   Ok(())
 }
 pub(crate)fn finish(self,bytes:u64)->io::Result<VerifiedStage<'proof>>{self.finish_terminal(bytes,None)}
 pub(crate)fn finish_terminal(self,bytes:u64,total:Option<u64>)->io::Result<VerifiedStage<'proof>>{if bytes==0&&(!self.recovered||total!=Some(0)){return Err(invalid("Only a verified resume may finish with zero remaining bytes"));}let mut receipt=self.sealed_receipt(bytes)?;receipt["zeroTransferVerified"]=(bytes==0).into();write_new(&self.outer,"ready.json",&receipt)?;Ok(VerifiedStage{destination:self,receipt})}
}

#[cfg(test)]mod tests{
 use super::*;use std::os::unix::fs::DirBuilderExt;
 pub(super) const BASE:&str="9NJDD0JGPP2Q";pub(super) const CID:&str="74191251-9159-496a-a091-474de4b86c27";
 pub(super) const ACCOUNT:&str="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
 pub(super) fn claim()->(tempfile::TempDir,Destination<'static>){let(root,_path,game)=super::super::tests::fixture();let profile=root.path().join("service");fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();let stage=Destination::claim(&profile,&game,BASE,CID,"US","2.0.0.0",ACCOUNT).unwrap();(root,stage)}
 pub(super) fn materialize(stage:&Destination,version:&str,name:&str){let path=&stage.payload.path;fs::write(path.join("MicrosoftGame.config"),format!("<Game><Identity Name=\"{name}\" Version=\"{version}\"/><StoreId>{BASE}</StoreId><ExecutableList><Executable Name=\"Game.exe\" TargetDeviceFamily=\"PC\"/></ExecutableList></Game>")).unwrap();fs::write(path.join("appxmanifest.xml"),b"<Package/>").unwrap();fs::write(path.join("Game.exe"),b"MZ-inert-not-executable").unwrap();fs::write(path.join(".xodus-streaming.msixvc"),b"inert-container").unwrap();}
 #[test]fn separate_private_stage_keeps_original_and_partial_payload(){let(_root,stage)=claim();let original=PathBuf::from(stage.target.game["path"].as_str().unwrap());let before=fs::read(original.join("MicrosoftGame.config")).unwrap();let path=stage.payload.path.clone();assert!(!path.starts_with(&original));assert_eq!(fs::metadata(&path).unwrap().mode()&0o777,0o700);assert_eq!(fs::metadata(stage.outer.path.join("plan.json")).unwrap().mode()&0o777,0o600);stage.before_spawn().unwrap();drop(stage);assert!(path.is_dir());assert_eq!(fs::read(original.join("MicrosoftGame.config")).unwrap(),before);}
 #[test]fn verified_stage_checks_version_family_and_unchanged_original(){let(_root,stage)=claim();materialize(&stage,"1.0.0.0","Fixture.Package");assert!(stage.verify(10).is_err());materialize(&stage,"2.0.0.0","Wrong.Package");assert!(stage.verify(10).is_err());materialize(&stage,"2.0.0.0","Fixture.Package");assert!(stage.verify(0).is_err());let ready=stage.finish(10).unwrap();assert_eq!(ready.view()["published"],false);assert_eq!(ready.view()["gameId"],"unchanged-game-id");ready.revalidate().unwrap();let original=Path::new(ready.destination.target.game["path"].as_str().unwrap());fs::write(original.join(".nexus-update-incomplete-v1"),b"inert concurrent change").unwrap();assert!(ready.revalidate().is_err());}
 #[test]fn supervisor_requires_complete_frame_and_retains_unpublished_stage(){let(_root,stage)=claim();let path=stage.payload.path.clone();let mut command=std::process::Command::new("/bin/sh");let script=format!("printf '%s\\n' '{}'",r#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","paused":false,"canPause":false,"completedBytes":10,"totalBytes":10,"bytesPerSecond":0}"#);command.args(["-c",&script]);let mut job=crate::core_install_job::Job::spawn_update(&mut command,stage).unwrap();let start=std::time::Instant::now();loop{assert!(start.elapsed()<std::time::Duration::from_secs(10));match job.poll(){Ok(crate::core_install_job::Progress::Idle|crate::core_install_job::Progress::Updated)=>std::thread::yield_now(),Err(_)=>break,other=>panic!("Empty payload must not verify from success text alone: {other:?}")}}assert!(job.take_update_ready().is_none());assert!(path.is_dir());}
 #[test]fn stage_identity_swap_before_spawn_is_denied(){let(_root,stage)=claim();let old=stage.payload.path.with_file_name("payload-original");assert!(stage.payload.path.is_absolute()&&stage.payload.path.starts_with(_root.path())&&old.parent()==stage.payload.path.parent());fs::rename(&stage.payload.path,&old).unwrap();fs::DirBuilder::new().mode(0o700).create(&stage.payload.path).unwrap();assert!(stage.before_spawn().is_err());assert!(old.is_dir());}

 #[test]fn supervisor_yields_one_verified_handle_and_never_registers_game(){
  let(_root,stage)=claim();let source=PathBuf::from(stage.target.game["path"].as_str().unwrap());let before=fs::read(source.join("MicrosoftGame.config")).unwrap();let payload=stage.payload.path.clone();
  let xml=format!("<Game><Identity Name=\"Fixture.Package\" Version=\"2.0.0.0\"/><StoreId>{BASE}</StoreId><ExecutableList><Executable Name=\"Game.exe\" TargetDeviceFamily=\"PC\"/></ExecutableList></Game>");
  let progress=r#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","paused":false,"canPause":false,"completedBytes":10,"totalBytes":10,"bytesPerSecond":0}"#;
  let script=r#"printf '%s' "$FIXTURE_XML" > "$FIXTURE_DEST/MicrosoftGame.config"; printf '%s' '<Package/>' > "$FIXTURE_DEST/appxmanifest.xml"; printf '%s' 'MZ-inert-not-executable' > "$FIXTURE_DEST/Game.exe"; printf '%s' 'inert-container' > "$FIXTURE_DEST/.xodus-streaming.msixvc"; printf '%s\n' "$FIXTURE_PROGRESS""#;
  let mut command=std::process::Command::new("/bin/sh");command.env_clear().env("FIXTURE_XML",xml).env("FIXTURE_DEST",&payload).env("FIXTURE_PROGRESS",progress).args(["-c",script]);let mut job=crate::core_install_job::Job::spawn_update(&mut command,stage).unwrap();let start=std::time::Instant::now();loop{assert!(start.elapsed()<std::time::Duration::from_secs(10));match job.poll().unwrap(){crate::core_install_job::Progress::UpdateReady(bytes)=>{assert_eq!(bytes,10);break;},crate::core_install_job::Progress::Idle|crate::core_install_job::Progress::Updated=>std::thread::yield_now(),other=>panic!("Unexpected staged update result: {other:?}")}}
  let ready=job.take_update_ready().unwrap();ready.revalidate().unwrap();assert!(job.take_update_ready().is_none());assert_eq!(ready.view()["published"],false);assert_eq!(fs::read(source.join("MicrosoftGame.config")).unwrap(),before);assert!(payload.is_dir());
 }

 #[test]fn cancelled_owned_transfer_retains_partial_without_ready_marker(){
  let(_root,stage)=claim();let path=stage.payload.path.clone();let outer=stage.outer.path.clone();
  let progress=r#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"downloading","paused":false,"canPause":true,"completedBytes":1,"totalBytes":10,"bytesPerSecond":1}"#;
  let script=r#"printf '%s' 'inert-checkpoint' > "$FIXTURE_DEST/partial"; printf '%s\n' "$FIXTURE_PROGRESS"; IFS= read -r unused"#;
  let mut command=std::process::Command::new("/bin/sh");command.env_clear().env("FIXTURE_DEST",&path).env("FIXTURE_PROGRESS",progress).args(["-c",script]);let mut job=crate::core_install_job::Job::spawn_update(&mut command,stage).unwrap();let start=std::time::Instant::now();let mut cancelled=false;loop{assert!(start.elapsed()<std::time::Duration::from_secs(10));match job.poll().unwrap(){crate::core_install_job::Progress::Cancelled=>break,crate::core_install_job::Progress::Idle|crate::core_install_job::Progress::Updated=>{if !cancelled&&job.phase()=="downloading"{job.cancel_keep().unwrap();cancelled=true;}std::thread::yield_now();},other=>panic!("Unexpected cancelled transfer result: {other:?}")}}
  assert!(cancelled);assert!(job.take_update_ready().is_none());drop(job);assert_eq!(fs::read(path.join("partial")).unwrap(),b"inert-checkpoint");assert!(outer.join("plan.json").is_file());assert!(!outer.join("ready.json").exists());
 }
}
