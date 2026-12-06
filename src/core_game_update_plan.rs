//! Read-only update preparation. Never streams, renames or rewrites an installation.
#[path="core_game_update_stage.rs"]
pub(crate) mod stage;
use crate::core::{directory, invalid, profile_directory, windows_package_entry};
use serde_json::{json, Value};
use sha2::{Digest,Sha256};
use std::{fs::{File,OpenOptions},io::{self,Read},os::unix::fs::{MetadataExt,OpenOptionsExt},path::{Path,PathBuf},sync::{Arc,atomic::{AtomicBool,Ordering}},thread::{self,JoinHandle}};

#[derive(Clone)]
pub(super) struct Target { game:Value, identity:Value, manifest:String, pub(super) version:String, package:String, receipt:Option<String> }
fn manifest_hash(path:&Path,forbidden:u32)->io::Result<String>{
 let dir=directory(path)?;let owner=std::fs::metadata("/proc/self")?.uid();let mut hash=Sha256::new();
 for name in ["MicrosoftGame.config","appxmanifest.xml"]{
  let Some(actual)=windows_package_entry(&dir,name)? else{hash.update([0]);continue;};
  let file=OpenOptions::new().read(true).custom_flags((nix::fcntl::OFlag::O_NOFOLLOW|nix::fcntl::OFlag::O_NONBLOCK).bits()).open(crate::core::beneath(&dir).join(actual));
  let file=match file{Ok(file)=>file,Err(e)if e.kind()==io::ErrorKind::NotFound=>{hash.update([0]);continue;},Err(e)=>return Err(e)};
  let info=file.metadata()?;if !info.is_file()||info.uid()!=owner||info.mode()&forbidden!=0||info.nlink()!=1||info.len()>1024*1024{return Err(invalid("The installed manifest is unavailable or unsafe"));}
  let mut bytes=Vec::new();file.take(1024*1024+1).read_to_end(&mut bytes)?;if bytes.len()>1024*1024{return Err(invalid("Installed manifest exceeds its read limit"));}hash.update(name.as_bytes());hash.update((bytes.len()as u64).to_be_bytes());hash.update(bytes);
 }
 Ok(format!("{:x}",hash.finalize()))
}
impl Target{
  pub(super) fn capture(profile:&Path,game:&Value)->io::Result<Self>{
  let identity=crate::core_folders::game(profile,game)?;let path=Path::new(game["path"].as_str().ok_or_else(||invalid("Missing saved game directory"))?);let fresh=crate::core_import::inspect(path)?;
  if fresh["installState"]!="ready"||fresh["storeId"]!=game["storeId"]||!fresh["storeId"].as_str().is_some_and(crate::core_entitlements::product_id){return Err(invalid("Refresh a complete Store installation before preparing its update"));}
  let version=fresh["installedVersion"].as_str().filter(|s|crate::core_game_updates::version(s).is_some()).ok_or_else(||invalid("The installed package has no verified version"))?.to_owned();
  let package=fresh["packageName"].as_str().filter(|s|!s.is_empty()).ok_or_else(||invalid("The installed package identity is unavailable"))?.to_owned();
  if game["installedVersion"].as_str().is_some_and(|s|s!=version){return Err(invalid("The installed version changed. Refresh the game first"));}
  Ok(Self{game:game.clone(),identity,manifest:manifest_hash(path,crate::core::GAME_DATA_FORBIDDEN)?,version,package,receipt:None})
 }
  pub(super) fn capture_concurrent(profile:&Path,game:&Value)->io::Result<Self>{
   let mut target=Self::capture(profile,game)?;
   if game["origin"]!="import" {
    let uid=std::fs::metadata("/proc/self")?.uid();
    let dir=profile_directory(profile,uid)?;
    let id=game["id"].as_str().ok_or_else(||invalid("Missing saved game id"))?;
    let before=crate::core_install_state::receipt_version(&dir,uid,id)?;
    let (path,base)=crate::core_install_state::complete_folder(profile,id)?;
    let (receipt,parent)=crate::core_install_state::parent_game(&dir,uid,id)?;
    let inode=|f:&File| f.metadata().map(|m|(m.dev(),m.ino()));
    if path.to_str()!=game["path"].as_str() || inode(&base)?!=inode(&parent)? || receipt["base"]!=game["storeId"]
     || before!=crate::core_install_state::receipt_version(&dir,uid,id)? {
     return Err(invalid("The completed installation receipt changed"));
    }
    target.receipt=Some(before);
   }
   Ok(target)
  }
  pub(super) fn assert_current(&self,profile:&Path)->io::Result<()>{
   let next=if self.receipt.is_some(){ Self::capture_concurrent(profile,&self.game)? }else{Self::capture(profile,&self.game)?};
   if next.identity!=self.identity||next.manifest!=self.manifest||next.version!=self.version||next.package!=self.package||next.receipt!=self.receipt{return Err(invalid("The installed game changed while preparing its update"));}Ok(())
  }
}
fn package_choice(plan:&Value)->io::Result<&Value>{let rows=plan["choices"].as_array().ok_or_else(||invalid("The PC update package is unavailable"))?;if rows.len()!=1{return Err(invalid("The update needs an explicit PC package choice"));}let row=&rows[0];if !row["productId"].as_str().is_some_and(crate::core_entitlements::product_id)||!row["contentId"].as_str().is_some_and(crate::core_package_plan::content_id){return Err(invalid("Invalid PC update package identity"));}Ok(row)}
fn payload(target:&Target,evidence:&Value,choice:&Value,expires:i64)->io::Result<Value>{
 let latest=evidence["latestVersion"].as_str().filter(|s|crate::core_game_updates::version(s).is_some()).ok_or_else(||invalid("The account service did not verify an update version"))?;
 if evidence["available"]!=true||evidence.get("error").is_some()||crate::core_game_updates::version(latest)<=crate::core_game_updates::version(&target.version){return Err(invalid("No newer authenticated package version was verified"));}
 Ok(json!({"gameId":target.game["id"],"installedVersion":target.version,"latestVersion":latest,"selectedContentId":choice["contentId"],"productId":choice["productId"],"downloadBytes":choice["downloadBytes"],"installBytes":choice["installBytes"],"expiresAtMs":expires,"retainsOriginal":true,"canApply":false,"reason":"The update package and current account access were verified. Applying game updates is unavailable; the installed game, saves and runtime prefix have not been changed."}))
}
fn stopped(stop:&AtomicBool)->io::Result<()>{if stop.load(Ordering::Acquire){Err(io::Error::new(io::ErrorKind::Interrupted,"Update preparation cancelled"))}else{Ok(())}}
fn prepare(profile:&Path,game:&Value,owner:&str,market:&str,stop:Arc<AtomicBool>)->io::Result<Value>{
 let target=Target::capture(profile,game)?;stopped(&stop)?;
 let evidence=crate::core_game_updates::read_one(profile,game,stop.clone())?;stopped(&stop)?;
 let uid=std::fs::metadata("/proc/self")?.uid();let lease=profile_directory(profile,uid)?;lease.try_lock().map_err(|_|invalid("The launcher profile is busy"))?;
 let binary=crate::core_account::cli(uid)?;let product=game["storeId"].as_str().ok_or_else(||invalid("Missing saved Store id"))?;let plan=crate::core_package_plan::resolve_pinned(product,market,&binary)?;let choice=package_choice(&plan)?;stopped(&stop)?;
 let(account,expires)=crate::core_entitlements::install_proof_locked(profile,market,&binary,product,choice["productId"].as_str().unwrap()).map_err(|_|invalid("Current account access to this update could not be verified"))?;
 if account!=owner||expires<=chrono::Utc::now(){return Err(invalid("The update account or access changed"));}stopped(&stop)?;target.assert_current(profile)?;payload(&target,&evidence,choice,expires.timestamp_millis())
}
struct Active{request:String,owner:String,market:String,game:Value,stop:Arc<AtomicBool>,job:JoinHandle<io::Result<Value>>}
#[derive(Default)]pub(crate)struct Service{active:Option<Active>}
impl Service{
 pub fn busy(&self)->bool{self.active.is_some()}
 pub fn cancel(&self){if let Some(a)=&self.active{a.stop.store(true,Ordering::Release);}}
 pub fn start(&mut self,profile:&Path,request:&str,data:&Value,game_id:&str)->io::Result<()>{
  if self.busy(){return Err(invalid("An update preparation is already active"));}
  let owner=data["auth"]["username"].as_str().filter(|_|data["auth"]["stored"]==true&&data["auth"]["running"]!=true).ok_or_else(||invalid("Sign in before preparing a game update"))?.to_owned();
  let market=crate::core_entitlements::effective_market(data["settings"]["market"].as_str().unwrap_or("neutral")).ok_or_else(||invalid("Select the Store market first"))?;
  let game=data["games"].as_array().and_then(|rows|rows.iter().find(|g|g["id"]==game_id)).filter(|g|g["path"].is_string()).ok_or_else(||invalid("Choose an installed Library game"))?.clone();
  let stop=Arc::new(AtomicBool::new(false));let path=profile.to_owned();let job_game=game.clone();let job_owner=owner.clone();let job_market=market.clone();let flag=stop.clone();let job=thread::Builder::new().name("game-update-preview".into()).spawn(move||prepare(&path,&job_game,&job_owner,&job_market,flag))?;
  self.active=Some(Active{request:request.into(),owner,market,game,stop,job});Ok(())
 }
 pub fn poll(&mut self,data:&Value)->Option<(String,io::Result<Value>)>{
  let a=self.active.as_ref()?;let current=data["auth"]["stored"]==true&&data["auth"]["running"]!=true&&data["auth"]["username"]==a.owner&&crate::core_entitlements::effective_market(data["settings"]["market"].as_str().unwrap_or("neutral")).as_deref()==Some(a.market.as_str())&&data["games"].as_array().is_some_and(|rows|rows.iter().any(|g|g==&a.game));
  if !current{a.stop.store(true,Ordering::Release);}if !a.job.is_finished(){return None;}let a=self.active.take().unwrap();let cancelled=a.stop.load(Ordering::Acquire);let result=a.job.join().unwrap_or_else(|_|Err(invalid("Update preparation failed")));Some((a.request,if cancelled{Err(invalid("The game, account or Store market changed. Prepare the update again"))}else{result}))
 }
}
impl Drop for Service{fn drop(&mut self){self.cancel();if let Some(a)=self.active.take(){let _=a.job.join();}}}

#[cfg(test)]mod tests{
 use super::*;use std::os::unix::fs::DirBuilderExt;
 pub(super) fn fixture()->(tempfile::TempDir,PathBuf,Value){let dir=tempfile::Builder::new().prefix("update-plan-").tempdir_in(crate::core::profiles_root()).unwrap();let path=dir.path().join("game");std::fs::DirBuilder::new().mode(0o700).create(&path).unwrap();std::fs::write(path.join("MicrosoftGame.config"),b"<Game><Identity Name=\"Fixture.Package\" Version=\"1.0.0.0\"/><StoreId>9NJDD0JGPP2Q</StoreId><ExecutableList><Executable Name=\"Game.exe\" TargetDeviceFamily=\"PC\"/></ExecutableList></Game>").unwrap();std::fs::write(path.join("Game.exe"),b"inert-not-an-executable").unwrap();std::fs::write(path.join(".xodus-streaming.msixvc"),b"inert-receipt").unwrap();let mut game=crate::core_import::inspect(&path).unwrap();game["id"]="unchanged-game-id".into();(dir,path,game)}
 #[test]fn read_only_target_and_plan_preserve_saved_identity_and_files(){let(_dir,path,game)=fixture();let before=std::fs::read(path.join("MicrosoftGame.config")).unwrap();let target=Target::capture(Path::new("/unexecuted-profile"),&game).unwrap();let choice=json!({"productId":"9NJDD0JGPP2Q","contentId":"74191251-9159-496a-a091-474de4b86c27"});let value=payload(&target,&json!({"available":true,"latestVersion":"2.0.0.0"}),&choice,chrono::Utc::now().timestamp_millis()+60000).unwrap();assert_eq!(value["gameId"],"unchanged-game-id");assert_eq!(value["canApply"],false);assert!(value.get("token").is_none());target.assert_current(Path::new("/unexecuted-profile")).unwrap();assert_eq!(std::fs::read(path.join("MicrosoftGame.config")).unwrap(),before);}
 #[test]fn stale_version_manifest_or_incomplete_update_cannot_prepare(){let(_other,interrupted,other_game)=fixture();std::fs::write(interrupted.join(".nexus-update-incomplete-v1"),b"owned inert interrupted marker").unwrap();assert!(Target::capture(Path::new("/unexecuted-profile"),&other_game).is_err());let(_dir,path,mut game)=fixture();let target=Target::capture(Path::new("/unexecuted-profile"),&game).unwrap();std::fs::write(path.join("MicrosoftGame.config"),b"<Game><Identity Name=\"Other.Package\" Version=\"2.0.0.0\"/><StoreId>9NJDD0JGPP2Q</StoreId></Game>").unwrap();assert!(target.assert_current(Path::new("/unexecuted-profile")).is_err());game["storeId"]="9UNKNOWN0000".into();assert!(Target::capture(Path::new("/unexecuted-profile"),&game).is_err());}
 #[test]fn no_update_or_ambiguous_pc_package_does_not_invent_permission(){let(_dir,_path,game)=fixture();let target=Target::capture(Path::new("/unexecuted-profile"),&game).unwrap();assert!(payload(&target,&json!({"available":false,"latestVersion":"1.0.0.0"}),&json!({}),0).is_err());assert!(package_choice(&json!({"choices":[]})).is_err());assert!(package_choice(&json!({"choices":[{},{}]})).is_err());}

 #[test]fn uppercase_appx_change_is_part_of_update_freshness(){let(_root,path,game)=fixture();let manifest=path.join("AppxManifest.xml");std::fs::write(&manifest,b"<Package><Properties><DisplayName>Before</DisplayName></Properties></Package>").unwrap();let target=Target::capture(Path::new("/unexecuted-profile"),&game).unwrap();std::fs::write(&manifest,b"<Package><Properties><DisplayName>Changed</DisplayName></Properties></Package>").unwrap();assert!(target.assert_current(Path::new("/unexecuted-profile")).is_err(),"Supported uppercase Appx manifest changes must invalidate update preparation");}
}
