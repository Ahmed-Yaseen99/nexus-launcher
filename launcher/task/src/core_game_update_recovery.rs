//! Resume only the same owned stage, profile/account, package and original identity.
use super::*;
use std::io::Read;

pub(crate)enum Recovered<'proof>{Transfer(std::process::Command,Destination<'proof>),Verified(VerifiedStage<'proof>)}
pub(super)fn profile_key(profile:&Path)->io::Result<Value>{let uid=fs::metadata("/proc/self")?.uid();let fd=crate::core::profile_directory(profile,uid)?;let m=fd.metadata()?;if m.mode()&0o077!=0{return Err(invalid("Unsafe update profile"));}Ok(json!({"device":m.dev(),"inode":m.ino(),"owner":m.uid()}))}
fn read_private(dir:&PinnedDir,name:&str)->io::Result<Option<Value>>{
 dir.check()?;let file=OpenOptions::new().read(true).custom_flags((nix::fcntl::OFlag::O_NOFOLLOW|nix::fcntl::OFlag::O_NONBLOCK).bits()).open(beneath(&dir.fd).join(name));let file=match file{Ok(f)=>f,Err(e)if e.kind()==io::ErrorKind::NotFound=>return Ok(None),Err(e)=>return Err(e)};
 let m=file.metadata()?;if !m.is_file()||m.uid()!=fs::metadata("/proc/self")?.uid()||m.mode()&0o077!=0||m.nlink()!=1||m.len()>65536{return Err(invalid("Unsafe update recovery record"));}let mut bytes=Vec::new();file.take(65537).read_to_end(&mut bytes)?;if bytes.len()>65536{return Err(invalid("Oversized update recovery record"));}serde_json::from_slice(&bytes).map(Some).map_err(|_|invalid("Invalid update recovery record"))
}
impl<'proof> Destination<'proof>{
 pub(super)fn plan(&self)->io::Result<Value>{let p=self.parent.fd.metadata()?;let o=self.outer.fd.metadata()?;let b=self.payload.fd.metadata()?;Ok(json!({"schema":2,"kind":"game-update-stage","state":"partial","profile":self.profile_key,"accountKey":self.account_key,"gameId":self.target.game["id"],"originalPath":self.target.game["path"],"originalIdentity":self.target.identity,"originalManifest":self.target.manifest,"installedVersion":self.target.version,"packageName":self.target.package,"baseProductId":self.base,"selectedContentId":self.content,"market":self.market,"latestVersion":self.latest,"parentDevice":p.dev(),"parentInode":p.ino(),"outerDevice":o.dev(),"outerInode":o.ino(),"payloadDevice":b.dev(),"payloadInode":b.ino()}))}
 pub(crate)fn recover(profile:&Path,game:&Value,leaf:&str,base:&str,content:&str,market:&str,latest:&str,account_key:&str)->io::Result<Self>{
  if !leaf.strip_prefix(".nexus-update-").is_some_and(|s|(6..=64).contains(&s.len())&&s.bytes().all(|c|c.is_ascii_alphanumeric()))||!crate::core_entitlements::product_id(base)||!crate::core_package_plan::content_id(content)||!crate::core_entitlements::market_code(market)||account_key.len()!=64||!account_key.bytes().all(|b|b.is_ascii_hexdigit()){return Err(invalid("Choose an owned saved update stage"));}
  let target=Target::capture(profile,game)?;let next=crate::core_game_updates::version(latest).ok_or_else(||invalid("Invalid resumed update version"))?;if Some(next)<=crate::core_game_updates::version(&target.version){return Err(invalid("A resumed update must still be newer than the installed package"));}let original=Path::new(game["path"].as_str().ok_or_else(||invalid("Missing update target"))?);let parent=PinnedDir::open(original.parent().ok_or_else(||invalid("No update parent"))?)?;let outer=PinnedDir::open(&parent.path.join(leaf))?;let payload=PinnedDir::open(&outer.path.join("payload"))?;
  let result=Self{_proof:std::marker::PhantomData,profile:profile.into(),profile_key:profile_key(profile)?,account_key:account_key.into(),recovered:true,target,parent,outer,payload,base:base.into(),content:content.into(),market:market.into(),latest:latest.into()};result.assert_current()?;
  let row=read_private(&result.outer,"plan.json")?.ok_or_else(||invalid("No saved update plan"))?;if row!=result.plan()?{return Err(invalid("The saved update belongs to another profile, account, package or original installation"));}Ok(result)
 }
 pub(crate)fn ready_receipt(&self)->io::Result<Option<Value>>{read_private(&self.outer,"ready.json")}
 pub(crate)fn recover_verified(self,row:Value)->io::Result<VerifiedStage<'proof>>{self.check_ready(&row)?;Ok(VerifiedStage{destination:self,receipt:row})}
}

#[cfg(test)]mod tests{
 use super::*;use super::super::tests::{claim,materialize,BASE,CID,ACCOUNT};
 fn scope(stage:&Destination)->(PathBuf,Value,String){(stage.profile.clone(),stage.target.game.clone(),stage.outer.path.file_name().unwrap().to_str().unwrap().to_owned())}
 fn reload(profile:&Path,game:&Value,leaf:&str)->io::Result<Destination<'static>>{Destination::recover(profile,game,leaf,BASE,CID,"US","2.0.0.0",ACCOUNT)}
 #[test]fn partial_resume_preserves_data_and_binds_account_profile_package(){let(_root,stage)=claim();let(profile,game,leaf)=scope(&stage);let path=stage.payload.path.clone();fs::write(path.join("partial"),b"checkpoint-canary").unwrap();drop(stage);let resumed=reload(&profile,&game,&leaf).unwrap();assert!(resumed.recovered);resumed.before_spawn().unwrap();assert_eq!(fs::read(path.join("partial")).unwrap(),b"checkpoint-canary");assert!(Destination::recover(&profile,&game,&leaf,BASE,CID,"GB","2.0.0.0",ACCOUNT).is_err());assert!(Destination::recover(&profile,&game,&leaf,BASE,CID,"US","3.0.0.0",ACCOUNT).is_err());assert!(Destination::recover(&profile,&game,&leaf,BASE,CID,"US","2.0.0.0",&"b".repeat(64)).is_err());let other_root=tempfile::Builder::new().prefix("update-other-").tempdir_in(profile.parent().unwrap().parent().unwrap()).unwrap();let other=other_root.path().join("service");fs::DirBuilder::new().mode(0o700).create(&other).unwrap();assert!(reload(&other,&game,&leaf).is_err());assert!(reload(&profile,&game,"../outside").is_err());}
 #[test]fn complete_stage_recovers_without_sdk_or_rewriting_receipt(){let(_root,stage)=claim();let(profile,game,leaf)=scope(&stage);materialize(&stage,"2.0.0.0","Fixture.Package");let ready_path=stage.outer.path.join("ready.json");let ready=stage.finish(10).unwrap();drop(ready);let before=fs::read(&ready_path).unwrap();let resumed=reload(&profile,&game,&leaf).unwrap();let row=resumed.ready_receipt().unwrap().unwrap();let ready=resumed.recover_verified(row).unwrap();ready.revalidate().unwrap();assert_eq!(ready.view()["published"],false);assert_eq!(fs::read(&ready_path).unwrap(),before);}
 #[test]
 fn recovery_refuses_changed_payload_even_with_unchanged_tail_and_manifests() {
  let (_root, stage) = claim();
  let (profile, game, leaf) = scope(&stage);
  let original = PathBuf::from(game["path"].as_str().unwrap());
  fs::write(original.join("local-save.dat"), b"do-not-touch").unwrap();
  let original_meta = fs::metadata(&original).unwrap();
  let original_manifest = fs::read(original.join("MicrosoftGame.config")).unwrap();
  materialize(&stage, "2.0.0.0", "Fixture.Package");
  let payload = stage.payload.path.join("Data");
  fs::create_dir(&payload).unwrap();
  let data = payload.join("level.bin");
  let mut bytes = vec![b'a'; 128 * 1024];
  fs::write(&data, &bytes).unwrap();
  let ready = stage.finish(10).unwrap();
  assert_eq!(ready.view()["payloadSeal"]["files"], 5);
  assert_eq!(ready.view()["payloadSeal"]["entries"], 6);
  ready.revalidate().unwrap();
  bytes[4096] = b'b';
  fs::write(&data, &bytes).unwrap();
  assert!(ready.revalidate().is_err());
  drop(ready);
  let stage = reload(&profile, &game, &leaf).unwrap();
  let row = stage.ready_receipt().unwrap().unwrap();
  assert!(stage.recover_verified(row).is_err());
  assert_eq!(fs::read(&data).unwrap(), bytes);
  let meta = fs::metadata(&original).unwrap();
  assert_eq!((meta.dev(), meta.ino()), (original_meta.dev(), original_meta.ino()));
  assert_eq!(fs::read(original.join("MicrosoftGame.config")).unwrap(), original_manifest);
  assert_eq!(fs::read(original.join("local-save.dat")).unwrap(), b"do-not-touch");
 }

 #[test]
 fn old_unsealed_ready_record_is_retained_but_never_approved() {
  let (_root, stage) = claim();
  let (profile, game, leaf) = scope(&stage);
  materialize(&stage, "2.0.0.0", "Fixture.Package");
  let mut row = stage.verify(10).unwrap();
  row["zeroTransferVerified"] = false.into();
  let outer = stage.outer.path.clone();
  write_new(&stage.outer, "ready.json", &row).unwrap();
  drop(stage);
  let recovered = reload(&profile, &game, &leaf).unwrap();
  assert_eq!(recovered.ready_receipt().unwrap(), Some(row.clone()));
  assert!(recovered.recover_verified(row).is_err());
  assert!(outer.join("ready.json").is_file());
  assert!(outer.join("payload/Game.exe").is_file());
 }

 #[test]
 fn refused_links_do_not_publish_completion_record() {
  use std::os::unix::fs::symlink;
  for hard in [false, true] {
   let (_root, stage) = claim();
   materialize(&stage, "2.0.0.0", "Fixture.Package");
   let original = PathBuf::from(stage.target.game["path"].as_str().unwrap());
   let canary = original.join("protected-save");
   fs::write(&canary, b"original").unwrap();
   let extra = stage.payload.path.join("unexpected.bin");
   if hard { fs::hard_link(&canary, &extra).unwrap(); } else { symlink(&canary, &extra).unwrap(); }
   let ready_path = stage.outer.path.join("ready.json");
   assert!(stage.finish(10).is_err());
   assert!(!ready_path.exists());
   assert_eq!(fs::read(&canary).unwrap(), b"original");
  }
 }
 #[test]fn resumed_zero_requires_explicit_zero_total_and_verified_package(){let(_root,stage)=claim();let(profile,game,leaf)=scope(&stage);materialize(&stage,"2.0.0.0","Fixture.Package");drop(stage);assert!(reload(&profile,&game,&leaf).unwrap().finish_terminal(0,Some(1)).is_err());let ready=reload(&profile,&game,&leaf).unwrap().finish_terminal(0,Some(0)).unwrap();assert_eq!(ready.view()["bytes"],0);assert_eq!(ready.view()["zeroTransferVerified"],true);ready.revalidate().unwrap();}
 #[test]fn resumed_supervisor_accepts_only_real_terminal_protocol(){let(_root,stage)=claim();let(profile,game,leaf)=scope(&stage);materialize(&stage,"2.0.0.0","Fixture.Package");drop(stage);let stage=reload(&profile,&game,&leaf).unwrap();let progress=r#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","paused":false,"canPause":false,"completedBytes":0,"totalBytes":0,"bytesPerSecond":0}"#;let script=r#"printf '%s\n' "$FIXTURE_PROGRESS""#;let mut command=std::process::Command::new("/bin/sh");command.env_clear().env("FIXTURE_PROGRESS",progress).args(["-c",script]);let mut job=crate::core_install_job::Job::spawn_update(&mut command,stage).unwrap();let start=std::time::Instant::now();loop{assert!(start.elapsed()<std::time::Duration::from_secs(10));match job.poll().unwrap(){crate::core_install_job::Progress::UpdateReady(0)=>break,crate::core_install_job::Progress::Idle|crate::core_install_job::Progress::Updated=>std::thread::yield_now(),other=>panic!("Unexpected resumed update: {other:?}")}}let ready=job.take_update_ready().unwrap();ready.revalidate().unwrap();assert_eq!(ready.view()["published"],false);}
 #[test]fn changed_stage_record_cannot_resume(){let(_root,stage)=claim();let(profile,game,leaf)=scope(&stage);let path=stage.outer.path.join("plan.json");let mut value:Value=serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();let original=value.clone();value["payloadInode"]=0.into();fs::write(&path,serde_json::to_vec(&value).unwrap()).unwrap();drop(stage);assert!(reload(&profile,&game,&leaf).is_err());let mut downgrade=original;downgrade["latestVersion"]="1.0.0.0".into();fs::write(&path,serde_json::to_vec(&downgrade).unwrap()).unwrap();assert!(Destination::recover(&profile,&game,&leaf,BASE,CID,"US","1.0.0.0",ACCOUNT).is_err());}
 #[test]fn recovered_layout_cannot_redirect_sdk_inside_original(){let(_root,mut stage)=claim();let original=PathBuf::from(stage.target.game["path"].as_str().unwrap());fs::DirBuilder::new().mode(0o700).create(original.join("payload")).unwrap();stage.outer=PinnedDir::open(&original).unwrap();stage.payload=PinnedDir::open(&original.join("payload")).unwrap();assert!(stage.assert_current().is_err());}
}
