//! Original notification-state.ts projection and account-local acknowledgements.
//! No remote message acknowledgement, entitlement or update availability inference.
use crate::domain::{json::{Json,Fields},snapshot::{self,AuthVm}};
use std::{collections::HashSet,path::PathBuf,time::{Duration,Instant},io::Write};
use sha2::{Digest,Sha256};
#[derive(Clone,Debug)]pub struct Item{pub key:String,pub kind:&'static str,pub target:String,pub title:String,pub detail:String,pub unread:bool}
/// Desktop parity: one urgent notice per actual online cloud session, even
/// if the diagnostic text changes. The independent in-app entry is unchanged.
#[derive(Default)]
pub(crate) struct DesktopCloud {
    announced: Option<String>,
}
impl DesktopCloud {
    pub(crate) fn observe(&mut self, snapshot: &Json, lang: &crate::i18n::Lang) -> Option<(String,String)> {
        let op=snapshot.child("gameOperation")?;
        if op.text("kind")!=Some("launch") || op.flag("offline")!=Some(false)
            || op.flag("cloudSession")!=Some(true) || snapshot.flag("cloudSaveWarningAcknowledged")==Some(true) {
            return None;
        }
        let id=op.text("id").filter(|id|!id.is_empty())?;
        let warning=op.text("cloudSaveWarning").filter(|text|!text.trim().is_empty())?;
        if self.announced.as_deref()==Some(id) {return None;}
        self.announced=Some(id.into());
        let heading=lang.text("Cloud saves need attention");
        let warning=lang.text(warning);
        let title=snapshot.items("games").into_iter().find(|game|game.text("id")==op.text("gameId"))
            .and_then(|game|game.text("title")).filter(|s|!s.trim().is_empty()&&s.len()<=1024&&!s.chars().any(char::is_control));
        let body=title.map_or_else(||warning.clone(),|title|format!("{title}: {warning}"));
        Some((heading,body))
    }
}

#[derive(Default)]pub struct State{
 pub scope:Option<String>,pub account:Option<String>,pub inbox:Option<Json>,pub friends:Option<Json>,pub failed:bool,
 pub inbox_failures:u8,pub inbox_request:Option<(String,String)>,pub friends_request:Option<(String,String)>,pub next:Option<Instant>,pub next_updates:Option<Instant>,pub friends_attempted:bool,pub storage:Option<PathBuf>,pub reads:Vec<String>,pub dismissed:Vec<String>,pub loaded:bool,
}
impl State{
 pub fn sync(&mut self,snapshot:&Json){let auth=AuthVm::from_json(snapshot);let account=if auth.running{None}else{auth.player.or_else(||if auth.stored==Some(true){auth.username.clone()}else{None})};let scope=account.as_ref().map(|a|serde_json::json!([a,auth.username,snapshot.child("backend").and_then(|v|v.text("binaryPath"))]).to_string());if self.loaded&&self.scope==scope{return;}let storage=self.storage.clone();*self=Self{scope,account,storage,loaded:true,next:Some(Instant::now()+Duration::from_secs(3)),next_updates:Some(Instant::now()+Duration::from_secs(3)),..Self::default()};self.reads=Self::load(self.file(false));self.dismissed=Self::load(self.file(true));}
 fn file(&self,dismissed:bool)->Option<PathBuf>{let root=self.storage.as_ref().filter(|p|p.is_absolute())?;let account=self.account.as_deref();let leaf=if dismissed{account.map(|a|format!("{:x}.dismissed.json",Sha256::digest(a.as_bytes()))).unwrap_or_else(||"local.dismissed.json".into())}else{format!("{:x}.json",Sha256::digest(account?.as_bytes()))};Some(root.join(leaf))}
 fn load(path:Option<PathBuf>)->Vec<String>{path.and_then(|p|{let meta=std::fs::metadata(&p).ok()?;if !meta.is_file()||meta.len()>300_000{return None;}Some(parse_reads(&std::fs::read_to_string(p).ok()?))}).unwrap_or_default()}
 pub fn accept(&mut self,id:&str,inbox:bool)->bool{let slot=if inbox{&mut self.inbox_request}else{&mut self.friends_request};if !slot.as_ref().is_some_and(|(request,owner)|request==id&&self.scope.as_deref()==Some(owner.as_str())){return false;}slot.take();true}
 pub fn remember(&mut self,keys:impl IntoIterator<Item=String>){let mut unique=self.reads.iter().cloned().collect::<HashSet<_>>();let mut next=self.reads.clone();for key in keys{if !key.is_empty()&&key.len()<=512&&unique.insert(key.clone()){next.push(key);}}if next.len()>500{next.drain(..next.len()-500);}if next==self.reads{return;}self.reads=next;self.persist(false);}
 pub fn dismiss(&mut self,snapshot:&Json,key:&str)->bool{
     if key.len()>512 || !self.items(snapshot).iter().any(|row|row.key==key&&(row.kind!="cloud"||!row.unread)){return false;}
     if self.dismissed.len()>=500{self.dismissed.remove(0);}
     self.dismissed.push(key.into());self.persist(true);true
 }
 fn persist(&self,dismissed:bool){let Some(path)=self.file(dismissed)else{return;};let Some(root)=path.parent()else{return;};let save=||->std::io::Result<()>{use std::os::unix::fs::{DirBuilderExt,OpenOptionsExt};std::fs::DirBuilder::new().recursive(true).mode(0o700).create(root)?;let suffix=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();let tmp=root.join(format!(".reads-{}-{suffix}.tmp",std::process::id()));let mut file=std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;file.write_all(serde_json::to_string(if dismissed{&self.dismissed}else{&self.reads})?.as_bytes())?;file.sync_all()?;drop(file); // Both absolute paths are confined to this profile's dedicated read-state directory.
 std::fs::rename(&tmp,&path)?;Ok(())};if save().is_err(){eprintln!("[nexus-notifications] read-state persistence unavailable; session acknowledgement retained");}}
 pub fn items(&self,snapshot:&Json)->Vec<Item>{let mut rows=Vec::new();if self.scope.is_some(){if let Some(inbox)=&self.inbox{for row in inbox.items(""){let peers=row.items("participants");let Some(peer)=peers.first().and_then(Json::as_str).filter(|p|crate::core_social::xuid(p))else{continue;};let Some(message)=row.child("lastMessage")else{continue;};let Some(id)=message.text("id").filter(|s|!s.is_empty())else{continue;};if row.text("type")!=Some("OneToOne")||peers.len()!=1||row.flag("unread")!=Some(true){continue;}let name=self.friends.as_ref().and_then(|v|v.items("").iter().find(|r|r.text("xuid")==Some(peer))).and_then(|r|r.text("gamertag")).or_else(||row.text("gamertag").filter(|v|*v!="Xbox player")).unwrap_or("");rows.push(Item{key:message_key(peer,id),kind:"message",target:peer.into(),title:name.into(),detail:message.text("timestamp").unwrap_or("").into(),unread:true});}}}
 for game in snapshot::games(snapshot){let Some(update)=snapshot.child("gameUpdates").and_then(|v|v.child(&game.id))else{continue;};let Some(version)=update.text("latestVersion").filter(|v|!v.is_empty())else{continue;};if update.flag("available")!=Some(true)||update.text("error").is_some_and(|e|!e.is_empty())||update.flag("error")==Some(true){continue;}rows.push(Item{key:serde_json::json!(["update",game.id,version]).to_string(),kind:"update",target:game.id,title:game.title,detail:version.into(),unread:true});}
 for row in &mut rows{row.unread=!self.reads.contains(&row.key);}// Local save warnings do not depend on a signed-in Xbox account.
 if let Some(op)=snapshot.child("gameOperation") {
   if let (Some(id),Some(warning))=(op.text("id"),op.text("cloudSaveWarning")) {
    rows.insert(0,Item{key:serde_json::json!(["cloud",id,warning]).to_string(),kind:"cloud",target:id.into(),title:"Cloud saves need attention".into(),detail:warning.into(),unread:snapshot.flag("cloudSaveWarningAcknowledged")!=Some(true)});
   }
 }
 rows.retain(|row|!self.dismissed.contains(&row.key));
 rows.truncate(500);rows
 }
 pub fn viewed(&mut self,peer:&str,messages:&Json){self.remember(messages.items("").iter().filter_map(|m|m.text("id").filter(|v|!v.is_empty()).map(|id|message_key(peer,id))));}
}
pub fn message_key(peer:&str,id:&str)->String{serde_json::json!(["message",peer,id]).to_string()}
pub fn parse_reads(raw:&str)->Vec<String>{if raw.len()>300_000{return Vec::new();}let Ok(keys)=serde_json::from_str::<Vec<String>>(raw)else{return Vec::new();};if keys.len()>500||keys.iter().any(|k|k.len()>512){return Vec::new();}let mut seen=HashSet::new();keys.into_iter().filter(|k|seen.insert(k.clone())).collect()}
/// Same candidate and freshness rule as the Core background check targets
/// (`core_game_updates::candidate_scope`): a ready Store game with a verified
/// four-part installed version whose row has no error, is not checking, and
/// has a check for that same path and installed version newer than 30 minutes.
/// A paused or recovered download is a passive checkpoint, not an active
/// transfer, so it does not make an otherwise eligible game ineligible.
pub(crate) fn stale_updates(snapshot:&Json,now:chrono::DateTime<chrono::Utc>)->Vec<&Json>{
 let updates=snapshot.child("gameUpdates");
 snapshot.items("games").iter().filter(|game|{
  if game.text("installState")!=Some("ready")||game.text("id").is_none()||game.text("path").is_none()
      ||!game.text("storeId").is_some_and(crate::core_entitlements::product_id)
      ||!game.text("installedVersion").is_some_and(|v|crate::core_game_updates::version(v).is_some()){return false;}
  let row=game.text("id").and_then(|id|updates?.child(id));
  let Some(row)=row else {return true;};
  let failed=row.flag("error")==Some(true)||row.text("error").is_some_and(|e|!e.is_empty());
  if failed||row.flag("checking")==Some(true){return true;}
  let matches=|key:&str,current:Option<&str>|row.text(key)==current;
  if !matches("path",game.text("path"))||!matches("installedVersion",game.text("installedVersion")){return true;}
  !row.text("checkedAt").and_then(|stamp|chrono::DateTime::parse_from_rfc3339(stamp).ok())
   .is_some_and(|stamp|(0..1800).contains(&now.signed_duration_since(stamp).num_seconds()))
 }).collect()
}
/// Original notification update admission, independently of inbox support.
/// `stale_updates` is the shared target list; admission below only decides
/// whether the launcher may start that read now.
pub(crate) fn updates_due(snapshot:&Json,now:chrono::DateTime<chrono::Utc>)->bool{
 if snapshot.child("settings").and_then(|v|v.flag("firstRunCompleted"))!=Some(true)||snapshot.child("auth").and_then(|v|v.flag("stored"))!=Some(true)||snapshot.child("auth").and_then(|v|v.flag("running"))==Some(true){return false;}
 // Native Core does not publish the old Electron backend capabilities.
 if snapshot.child("connectivity").and_then(|v|v.text("state"))!=Some("online")
     || snapshot.child("credentialStore").and_then(|v|v.text("provider"))!=Some("portable")
     || snapshot.child("auth").and_then(|v|v.text("username")).is_none(){return false;}
 if snapshot.child("gameOperation").and_then(|v|v.text("status")).is_some_and(|s|matches!(s,"preparing"|"running"|"stopping"|"finalizing"))||[snapshot.child("backend"),snapshot.child("runtime"),snapshot.child("launcherUpdate")].into_iter().flatten().any(|v|v.flag("updating")==Some(true))||snapshot.flag(crate::core_game_content::INSTALL_ACTIVE)==Some(true)||snapshot.items("downloads").iter().any(active_download)||snapshot::any_game_update_checking(snapshot){return false;}
 !stale_updates(snapshot,now).is_empty()
}
/// A transfer the launcher owns still blocks a concurrent Store read. A paused,
/// recovered or queued-recovery checkpoint without a live transfer does not.
pub(crate) fn active_download(download:&Json)->bool{
 let waiting=download.flag("waiting")==Some(true);
 match download.text("status"){
  Some("running")=>true,
  Some("paused")=>!waiting && download.flag("recovered")!=Some(true),
   Some("queued")=>!waiting,
  _=>false,
 }
}
#[cfg(test)]mod tests{use super::*;use serde_json::json;
 #[test]fn passive_recovery_row_no_longer_suppresses_the_whole_update_check(){
  let now=chrono::Utc::now();
  let base=json!({"settings":{"firstRunCompleted":true},"auth":{"stored":true,"username":"fixture-store"},"credentialStore":{"provider":"portable"},"connectivity":{"state":"online"},"games":[{"id":"fuzion","path":"/inert","installState":"ready","storeId":"9NJDD0JGPP2Q","installedVersion":"1.0.0.0"}],"downloads":[]});
  let due=|downloads:serde_json::Value|{let mut snapshot=base.clone();snapshot["downloads"]=downloads;updates_due(&Json::from_value(&snapshot),now)};
  assert!(due(json!([])));
  // A recovered/paused checkpoint the launcher did not start is passive.
  assert!(due(json!([{"status":"paused","recovered":true,"canResumeRecovered":true,"gameId":"fuzion","kind":"install"}])));
  assert!(due(json!([{"status":"paused","waiting":true,"kind":"install"}])));
  assert!(due(json!([{"status":"queued","waiting":true,"kind":"content"}])));
  // Active transfers still block the independent Store read.
  assert!(!due(json!([{"status":"running","kind":"install"}])));
  assert!(!due(json!([{"status":"paused","canPause":true,"kind":"install"}])));
  assert!(!due(json!([{"status":"queued","kind":"install"}])));
 }
 #[test]fn stale_updates_is_the_shared_candidate_scope_and_ignores_passive_rows(){
  let now=chrono::Utc::now();
  let stamp=|secs:i64|(now+chrono::Duration::seconds(secs)).to_rfc3339();
  let game=|id:&str,installed:&str|json!({"id":id,"path":"/inert","installState":"ready","storeId":"9NJDD0JGPP2Q","installedVersion":installed});
  let snapshot=json!({"games":[game("old","2.0.0.0"),game("fresh","1.0.0.0"),game("failed","1.0.0.0"),game("missing","1.0.0.0"),game("nons","1.0"),game("notready","1.0.0.0")],
   "downloads":[{"status":"paused","recovered":true}],
   "gameUpdates":{"old":{"checkedAt":stamp(-4000),"path":"/inert","installedVersion":"1.0.0.0"},
    "fresh":{"checkedAt":stamp(-60),"path":"/inert","installedVersion":"1.0.0.0"},
    "failed":{"checkedAt":stamp(-60),"path":"/inert","installedVersion":"1.0.0.0","error":"Update availability could not be verified by the captured account service."},
    "missing":{"checkedAt":stamp(-60),"path":"/inert","installedVersion":"1.0.0.0","error":true},
    "nons":{"checkedAt":stamp(-60)}}});
  let mut raw=snapshot.clone();raw["games"][5]["installState"]=json!("incomplete");
  let view=Json::from_value(&raw);
   let rows=stale_updates(&view,now);
  let ids=rows.iter().filter_map(|row|row.text("id")).collect::<Vec<_>>();
  assert_eq!(ids,vec!["old","failed","missing"],"a fresh verified row is excluded; errors, stale checks and version changes are not freshness");
  // A changed installed version invalidates an otherwise fresh row.
  let mut reinstalled=raw.clone();reinstalled["games"][1]["installedVersion"]=json!("1.1.0.0");
  assert_eq!(stale_updates(&Json::from_value(&reinstalled),now).iter().filter_map(|row|row.text("id")).collect::<Vec<_>>(),vec!["old","fresh","failed","missing"]);
  // Nothing stale means no request, even with an eligible game present.
  let mut all_fresh=raw.clone();all_fresh["gameUpdates"]["old"]=json!({"checkedAt":stamp(-60),"path":"/inert","installedVersion":"2.0.0.0"});
   for id in ["failed","missing"]{all_fresh["gameUpdates"][id]=json!({"checkedAt":stamp(-60),"path":"/inert","installedVersion":"1.0.0.0"});}
  assert!(stale_updates(&Json::from_value(&all_fresh),now).is_empty());
 }
 #[test]
 fn desktop_cloud_notice_tracks_first_problem_per_online_cloud_session() {
     let mut view=json!({"games":[{"id":"game","title":"Fixture title"}],"gameOperation":{"kind":"launch","cloudSession":true,"offline":false,"gameId":"game","id":"first","status":"running"}});
     let mut desktop=DesktopCloud::default();
     let lang=crate::i18n::Lang::new("en");
     let mut observe=|value:&serde_json::Value|desktop.observe(&Json::from_value(value),&lang);
     let mut diagnostics=crate::core_cloud_diagnostics::Diagnostics::default();
     assert!(observe(&view).is_none());
     assert!(!diagnostics.observe("xodus-savesync: cloud 1 downloaded 1 uploaded 0"));
     assert!(diagnostics.observe("gdkc:initialize_provider cloud sync failed, hr 0x8083000a."));
     view["gameOperation"]["cloudSaveWarning"]=json!(diagnostics.message());
     view["gameOperation"]["offline"]=true.into();assert!(observe(&view).is_none());
     view["gameOperation"]["offline"]=false.into();
     view["gameOperation"]["cloudSession"]=false.into();assert!(observe(&view).is_none());
     view["gameOperation"]["cloudSession"]=true.into();
     view["cloudSaveWarningAcknowledged"]=true.into();assert!(observe(&view).is_none());
     view["cloudSaveWarningAcknowledged"]=false.into();
     let (heading,body)=observe(&view).unwrap();assert_eq!(heading,"Cloud saves need attention");assert!(body.starts_with("Fixture title: Local and cloud saves conflict."));
     assert!(diagnostics.observe("NEXUS-SAVES: conflict-resolution hr=8083000a backups=retained"));
     view["gameOperation"]["cloudSaveWarning"]=json!(diagnostics.message());
     view["gameOperation"]["status"]="complete".into();assert!(observe(&view).is_none());
     view["gameOperation"]["id"]="second".into();assert!(observe(&view).is_some());
     assert_eq!(State::default().items(&Json::from_value(&view)).iter().filter(|item|item.kind=="cloud").count(),1);
 }
 #[test]fn automatic_update_check_waits_for_idle_signed_in_stale_installed_game(){let base=serde_json::json!({"settings":{"firstRunCompleted":true},"auth":{"stored":true,"username":"fixture-store"},"credentialStore":{"provider":"portable"},"connectivity":{"state":"online"},"games":[{"id":"g","path":"/inert","installState":"ready","storeId":"9NJDD0JGPP2Q","installedVersion":"1.0.0.0"}],"downloads":[]});let now=chrono::Utc::now();assert!(updates_due(&Json::from_value(&base),now));let mut busy=base.clone();busy["downloads"]=json!([{"status":"paused"}]);assert!(!updates_due(&Json::from_value(&busy),now));let mut fresh=base.clone();fresh["gameUpdates"]=json!({"g":{"checkedAt":now.to_rfc3339(),"path":"/inert","installedVersion":"1.0.0.0"}});assert!(!updates_due(&Json::from_value(&fresh),now));let mut signed_out=base;signed_out["auth"]["stored"]=false.into();assert!(!updates_due(&Json::from_value(&signed_out),now));}
 #[test]fn exact_message_and_update_keys_no_ownership_or_availability_inference(){let snapshot=Json::from_value(&json!({"auth":{"player":"fixture"},"games":[{"id":"g","title":"Game","path":"/not-executed"}],"gameUpdates":{"g":{"available":true,"latestVersion":"2"}}}));let mut state=State::default();state.sync(&snapshot);state.inbox=Some(Json::from_value(&json!([{"type":"OneToOne","participants":["123"],"unread":true,"lastMessage":{"id":"one"},"gamertag":"Peer"},{"type":"Group","participants":["123"],"unread":true,"lastMessage":{"id":"ignored"}}])));let rows=state.items(&snapshot);assert_eq!(rows.len(),2);state.remember([rows[1].key.clone()]);assert!(!state.items(&snapshot)[1].unread);assert!(state.items(&snapshot)[0].unread);state.viewed("123",&Json::from_value(&json!([{"id":"one"}])));assert!(!state.items(&snapshot)[0].unread);assert_ne!(message_key("123","one"),message_key("123","two"));state.sync(&Json::from_value(&json!({"auth":{"player":"other"}})));assert!(state.inbox.is_none());assert!(state.reads.is_empty());}
 #[test]fn stale_response_never_consumes_a_new_owner_request(){let mut state=State{scope:Some("new".into()),inbox_request:Some(("new-request".into(),"new".into())),..State::default()};assert!(!state.accept("old-request",true));assert!(state.inbox_request.is_some());assert!(state.accept("new-request",true));assert!(state.inbox_request.is_none());}
 #[test]fn account_local_read_state_round_trips_in_private_test_root(){let root=std::env::var_os("NEXUS_NOTIFICATION_TEST_ROOT").map(PathBuf::from).unwrap_or_else(||PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("private/notification-read-proof").join(format!("{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos())));eprintln!("[notification-read-proof] {}",root.display());let snapshot=Json::from_value(&json!({"auth":{"player":"read-proof-a"}}));let mut s=State{storage:Some(std::path::PathBuf::from(&root)),..State::default()};s.sync(&snapshot);s.remember(["read-proof-key".into()]);let mut loaded=State{storage:Some(root.into()),..State::default()};loaded.sync(&snapshot);assert!(loaded.reads.contains(&"read-proof-key".into()));loaded.sync(&Json::from_value(&json!({"auth":{"player":"read-proof-b"}})));assert!(loaded.reads.is_empty());}
 #[test]fn dismissed_notification_survives_reload_but_does_not_hide_new_versions() {
     let dir=tempfile::tempdir().unwrap();
     let mut raw=json!({"auth":{"stored":true,"username":"fixture"},"games":[{"id":"fixture-game","title":"Fixture"}],"gameUpdates":{"fixture-game":{"available":true,"latestVersion":"2.0.0.0"}}});
     let mut state=State{storage:Some(dir.path().into()),..State::default()};
     let snapshot=Json::from_value(&raw);state.sync(&snapshot);
     let key=state.items(&snapshot)[0].key.clone();
     assert!(state.dismiss(&snapshot,&key));assert!(state.items(&snapshot).is_empty());
     let mut reopened=State{storage:Some(dir.path().into()),..State::default()};
     reopened.sync(&snapshot);assert!(reopened.items(&snapshot).is_empty());
     raw["gameUpdates"]["fixture-game"]["latestVersion"]=json!("3.0.0.0");
     assert_eq!(reopened.items(&Json::from_value(&raw)).len(),1);
     raw["auth"]["username"]=json!("different");raw["gameUpdates"]["fixture-game"]["latestVersion"]=json!("2.0.0.0");
     let new_account=Json::from_value(&raw);reopened.sync(&new_account);assert_eq!(reopened.items(&new_account).len(),1);
 }
 #[test]fn read_state_is_bounded_and_rejects_invalid_shapes(){assert!(parse_reads("{}").is_empty());assert!(parse_reads(&serde_json::to_string(&vec!["x";501]).unwrap()).is_empty());assert_eq!(parse_reads("[\"a\",\"a\",\"b\"]"),vec!["a","b"]);let mut s=State::default();s.remember((0..510).map(|i|i.to_string()));assert_eq!(s.reads.len(),500);assert_eq!(s.reads[0],"10");}
}
