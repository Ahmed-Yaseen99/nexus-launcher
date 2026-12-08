//! Own one install worker; selected add-ons run only after its verified base game.
#[path="core_import_content_queue.rs"]
mod imported;
#[path="core_install_waiting.rs"]
pub(crate) mod waiting;
#[path="core_installed_update.rs"]
pub(crate) mod installed_update;
use crate::core::invalid;
use crate::core_content_install::Addon;
use crate::core_entitlements::{effective_market, market_code, product_id};
use crate::core_install::Prepared;
use crate::core_install_job::{Job, Progress};
use crate::core_package_plan::content_id;
use serde_json::{json, Value};
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub(crate) struct Selection<'a> {
    offer: &'a str,
    content: &'a str,
    market: &'a str,
    library: &'a str,
    addons: Vec<Addon>,
    parent: Option<String>,
    parent_key: Option<String>,
}
impl<'a> Selection<'a> {
    pub(crate) fn parse(args: &'a [Value], configured: &str) -> Option<Self> {
        let [value] = args else { return None };
        let object = value.as_object()?;
        if object.keys().any(|s| {
            !matches!(
                s.as_str(),
                "productId"
                    | "selectedContentId"
                    | "selectionMarket"
                    | "libraryId"
                    | "selectedAddons"
            )
        }) {
            return None;
        }
        let library = match value.get("libraryId") {
            Some(v) => v.as_str()?,
            None => "default",
        };
        if library != "default"
            && !(library.len() == 72
                && library.starts_with("library-")
                && library[8..]
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
        {
            return None;
        }
        let offer = value["productId"].as_str().filter(|s| product_id(s))?;
        let content = value["selectedContentId"]
            .as_str()
            .filter(|s| content_id(s))?;
        let market = value["selectionMarket"]
            .as_str()
            .filter(|s| market_code(s))?;
        let addons = Addon::parse(&value["selectedAddons"])?;
        (effective_market(configured).as_deref() == Some(market)).then_some(Self {
            offer,
            content,
            market,
            library,
            addons,
            parent: None,
            parent_key: None,
        })
    }
}
enum Control {
    Pause(bool, mpsc::Sender<bool>),
    Limit(u32, mpsc::Sender<bool>),
    Cancel(mpsc::Sender<bool>),
    Park,
}

struct Controls {
    commands: mpsc::Receiver<Control>,
    stopping: Arc<AtomicBool>,
}
impl Controls {
    fn new() -> (mpsc::SyncSender<Control>, Self) {
        let (send, commands) = mpsc::sync_channel(4);
        (send, Self { commands, stopping: Arc::new(AtomicBool::new(false)) })
    }
    fn stopping(&self) -> bool { self.stopping.load(Ordering::Acquire) }
}

/// A handoff protects the exact prepared receipt and keeps the original
/// transfer resumable. It does not lend a lease to the queued update.
pub(super) struct PausedHandoff {
    pub update: String,
    transfer: String,
    checkpoint: (Value, String, String),
    stage: std::fs::File,
    target: Value,
}

fn distinct_update(checkpoint: &Value, target: &Value) -> bool {
    let update = &target["productId"];
    if !update.as_str().is_some_and(product_id) || update == &checkpoint["productId"]
        || update == &checkpoint["baseProductId"] { return false; }
    let paths = checkpoint["destination"].as_str().zip(target["destination"].as_str());
    let Some((stage, destination)) = paths.map(|(a,b)| (Path::new(a),Path::new(b))) else { return false; };
    // Include inode comparisons to reject aliases through a different mount.
    let inode = |path: &Path| crate::core::directory(path).and_then(|d| d.metadata()).map(|m| (m.dev(),m.ino()));
    let overlaps = |a: &Path,b: &Path| -> io::Result<bool> {
        if !a.is_absolute() || a.canonicalize()? != a || !b.is_absolute() || b.canonicalize()? != b { return Ok(true); }
        let id = inode(a)?;
        for parent in b.ancestors() { if inode(parent)? == id { return Ok(true); } }
        Ok(false)
    };
    overlaps(stage,destination).is_ok_and(|yes| !yes) && overlaps(destination,stage).is_ok_and(|yes| !yes)
}

impl PausedHandoff {
    pub(super) fn kept(&self, profile: &Path, row: &Value) -> bool {
        if row["id"] != self.transfer || row["status"] != "cancelled"
            || !Queue::checkpoint(profile,&self.transfer).is_ok_and(|current| current == self.checkpoint)
            || !distinct_update(&self.checkpoint.0,&self.target) { return false; }
        let same_stage = || -> io::Result<bool> {
            let (_, stage) = crate::core_install_state::folder(profile,&self.transfer)?;
            let (before,after) = (self.stage.metadata()?,stage.metadata()?);
            Ok((before.dev(),before.ino()) == (after.dev(),after.ino()))
        };
        same_stage().unwrap_or(false)
    }
}
pub(crate) struct Queue {
    pub id: String,
    row: Arc<Mutex<Value>>,
    live: Arc<Mutex<bool>>,
    play_loan: Arc<Mutex<Option<crate::core_install::DownloadPlay>>>,
    stopping: Arc<AtomicBool>,
    send: Option<mpsc::SyncSender<Control>>,
    worker: Option<JoinHandle<()>>,
}
impl Queue {
    pub(crate) fn start(
        profile: &Path,
        configured: &str,
        selection: Selection<'_>,
        id: String,
        account: String,
        row: Value,
    ) -> io::Result<Self> {
        Self::spawn(profile, configured, selection, id, false, Some((account,row)), None)
    }
    pub(super) fn start_during_play(profile:&Path,configured:&str,s:Selection<'_>,id:String,account:String,row:Value,transfer:crate::core_install::PlayTransfer)->io::Result<Self> {
        if s.parent.is_some() || account!=transfer.account {
            return Err(invalid("The queued base installation does not match the running session's Store account"));
        }
        Self::spawn(profile,configured,s,id,false,Some((account,row)),Some(transfer))
    }
    pub(super) fn start_bound_content(profile:&Path,configured:&str,parent:&str,product:&str,id:&str,key:&str,account:&str,content:Option<&str>,during_play:Option<crate::core_install::PlayTransfer>)->io::Result<Self> {
        let (actual,imported)=crate::core_game_content::queued_target(profile,parent)?;
        if actual!=key {return Err(invalid("The queued add-on parent changed"));}
        if during_play.as_ref().is_some_and(|transfer|transfer.account!=account) {return Err(invalid("The Store account changed"));}
        if imported {return match during_play {
            Some(transfer)=>Self::start_queued_content_during_play(profile,configured,parent,product,id,key,account,content,transfer),
            None=>Self::start_queued_content(profile,configured,parent,product,id,key,account,content),
        };}
        let cid=content.filter(|s|content_id(s)).ok_or_else(||invalid("Choose a verified add-on package"))?;
        let market=effective_market(configured).ok_or_else(||invalid("Store market changed"))?;
        let s=Selection{offer:product,content:cid,market:&market,library:"default",addons:vec![],parent:Some(parent.into()),parent_key:Some(key.into())};
        let row=json!({"id":id,"title":product,"productId":product,"kind":"content","gameId":parent,"status":"queued","destination":null});
        Self::spawn(profile,configured,s,id.into(),false,Some((account.into(),row)),during_play)
    }
    /// Read only the persisted row. A live worker projection cannot authorize recovery.
    pub(super) fn checkpoint(profile:&Path,id:&str)->io::Result<(Value,String,String)> {
        let paused=crate::core::snapshot(profile)?["downloads"].as_array().into_iter().flatten()
            .find(|row|row["id"]==id && row["status"]=="paused" && row["recovered"]==true && row["canResumeRecovered"]==true)
            .cloned().ok_or_else(||invalid("No matching installation checkpoint is available"))?;
        let owner=std::fs::metadata("/proc/self")?.uid();
        let dir=crate::core::profile_directory(profile,owner)?;
        let (stamp,market)=if installed_update::valid_task(id) {
            installed_update::checkpoint_identity(&dir,owner,id)?
        } else if paused["importedContent"]==true {
            let info=crate::core_import_content::record_info(profile,id)?;
            (crate::core_import_content::record_version(&dir,id)?,info["market"].clone())
        } else {
            let selection=crate::core_install_state::recovery_selection(profile,id)?;
            let receipt=if selection["pendingContent"]==true {
                selection["parentInstall"].as_str().ok_or_else(||invalid("Missing saved parent"))?
            } else {id};
            (crate::core_install_state::receipt_version(&dir,owner,receipt)?,selection["selectionMarket"].clone())
        };
        let market=market.as_str().filter(|market|market_code(market)).ok_or_else(||invalid("Missing saved market"))?;
        Ok((paused,stamp,market.into()))
    }
    pub(super) fn recover(profile: &Path, configured: &str, id: &str, account:&str) -> io::Result<Self> {
        if installed_update::valid_task(id) { return Self::recover_update(profile, configured, id, account); }
        if crate::core_import_content::record_exists(profile,id)?{return Self::recover_content(profile,configured,id,account);}
        let saved = crate::core_install_state::recovery_selection(profile, id)?;
        let mut value = json!({"productId":saved["productId"],"selectedContentId":saved["selectedContentId"],"selectionMarket":saved["selectionMarket"]});
        if !saved["selectedAddons"].is_null() {
            value["selectedAddons"] = saved["selectedAddons"].clone();
        }
        let args = [value];
        let mut selection = Selection::parse(&args, configured)
            .ok_or_else(|| invalid("The saved content selection or market changed"))?;
        if let Some(parent) = saved["parentInstall"].as_str() {
            if parent.is_empty()
                || parent.len() > 64
                || !parent
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return Err(invalid("Invalid content parent"));
            }
            selection.parent = Some(parent.into());
        }
        let row=json!({"id":id,"title":selection.offer,"productId":selection.offer,"status":"queued","destination":null,"libraryId":selection.library,
            "kind":if selection.parent.is_some(){"content"}else{"install"},"gameId":selection.parent});
        Self::spawn(profile,configured,selection,id.into(),saved["pendingContent"]!=true,Some((account.into(),row)),None)
    }
    fn spawn(
        profile: &Path,
        configured: &str,
        s: Selection<'_>,
        id: String,
        recover: bool,
        queued: Option<(String,Value)>,
        during_play: Option<crate::core_install::PlayTransfer>,
    ) -> io::Result<Self> {
        let (account, row) = queued.map_or((None,None),|(account,row)|(Some(account),Some(row)));
        let mut state = row.unwrap_or_else(||json!({"id":id,"title":s.offer,"productId":s.offer,"status":"queued","destination":null,"libraryId":s.library,
            "kind":if s.parent.is_some(){"content"}else{"install"},"gameId":s.parent}));
        state["waiting"]=false.into();state["canCancel"]=false.into();
        state["phase"]="Preparing installation…".into();
        let row = Arc::new(Mutex::new(state));
        let (send, receive) = Controls::new();
        let stopping = receive.stopping.clone();
        let (profile, configured) = (profile.to_owned(), configured.to_owned());
        let (offer, content, market, library) = (
            s.offer.to_owned(),
            s.content.to_owned(),
            s.market.to_owned(),
            s.library.to_owned(),
        );
        let (addons, parent, parent_key) = (s.addons, s.parent, s.parent_key);
        let (job_id, shared) = (id.clone(), row.clone());
        let live=Arc::new(Mutex::new(false));let transfer=live.clone();
        let play_loan=Arc::new(Mutex::new(None));let loan=play_loan.clone();
        let worker=thread::Builder::new().name("rust-install".into()).spawn(move||{
            let s=Selection{offer:&offer,content:&content,market:&market,library:&library,addons,parent,parent_key};
            if let Err(error)=perform(profile,&configured,s,&job_id,recover,account.as_deref(),during_play,&shared,&receive,&transfer,&loan){
                let mut row=shared.lock().unwrap();row["status"]="failed".into();
                row["error"]=install_failure(&row,&error).into();
                row["bytesPerSecond"]=Value::Null;
                for key in ["canPause","canCancel","cancelling","controlPending"]{row[key]=false.into();}
            }
        })?;
        Ok(Self {
            id,
            row,
            live,
            play_loan,
            stopping,
            send: Some(send),
            worker: Some(worker),
        })
    }
    pub(crate) fn row(&self) -> Value {
        self.row.lock().unwrap().clone()
    }
    pub(crate) fn owns(&self, id: &str) -> bool {
        self.row.lock().unwrap()["id"] == id
    }
    pub(crate) fn product_conflicts(&self, product: &str) -> bool {
        self.row.lock().unwrap()["productId"] == product
            || self.id.split_once('-').is_some_and(|(offer,_)|offer==product)
    }
    pub(crate) fn play_lease(&self,auth:&Value,game:&Value)->Option<crate::core_install::DownloadPlay> {
        if !*self.live.lock().ok()? {return None;}
        let row=self.row.lock().ok()?;
        if row["cancelling"]==true || game["id"].as_str().is_none() ||
            !matches!(row["kind"].as_str(),Some("install"|"update"|"content")) || row["gameId"]==game["id"] ||
            !matches!(row["status"].as_str(),Some("running"|"paused")) {return None;}
        let loan=self.play_loan.lock().ok()?;
        let loan=loan.as_ref().filter(|loan|loan.permits_account(auth,game))?;
        loan.duplicate().ok()
    }
    pub(crate) fn local_import_lease(&self)->Option<crate::core_install::DownloadPlay> {
        if !*self.live.lock().ok()? {return None;}
        let row=self.row.lock().ok()?;
        if row["cancelling"]==true || !matches!(row["status"].as_str(),Some("running"|"paused")) {return None;}
        self.play_loan.lock().ok()?.as_ref()?.duplicate().ok()
    }
    pub(crate) fn finished(&self) -> bool {
        self.worker.as_ref().is_some_and(JoinHandle::is_finished)
    }
    pub(crate) fn pause(&self, paused: bool) -> bool {
        let (send, receive) = mpsc::channel();
        self.send
            .as_ref()
            .is_some_and(|c| c.try_send(Control::Pause(paused, send)).is_ok())
            && receive
                .recv_timeout(Duration::from_millis(350))
                .unwrap_or(false)
    }
    pub(crate) fn update_live_limit(&self, kib: u32) -> bool {
        // The same gate covers reading the saved preference and spawning the
        // SDK, so a change either reaches the existing child or its startup argv.
        if !*self.live.lock().unwrap() { return true; }
        let (send, receive) = mpsc::channel();
        let applied=self.send.as_ref().is_some_and(|tx|tx.try_send(Control::Limit(kib,send)).is_ok())
            && receive.recv_timeout(Duration::from_millis(350)).unwrap_or(false);
        applied || !*self.live.lock().unwrap()
    }
    pub(crate) fn cancel_keep(&self) -> Option<mpsc::Receiver<bool>> {
        let (send, receive) = mpsc::channel();
        self.send.as_ref()?.try_send(Control::Cancel(send)).ok()?;
        Some(receive)
    }

    pub(super) fn paused_for_handoff(&self) -> bool {
        let row = self.row.lock().unwrap();
        row["kind"] == "install" && row["gameId"].is_null() && row["status"] == "paused" && row["phase"] == "downloading"
            && row["canCancel"] == true && row["controlPending"] != true && row["cancelling"] != true
    }

    pub(super) fn park_for_update(&self, profile: &Path, update: &str, target: &Value, market: &str) -> Option<PausedHandoff> {
        if !self.paused_for_handoff() { return None; }
        let checkpoint = Self::checkpoint(profile,&self.id).ok()?;
        let selection = crate::core_install_state::recovery_selection(profile,&self.id).ok()?;
        if checkpoint.2 != market || checkpoint.0["kind"] != "install" || !checkpoint.0["gameId"].is_null()
            || !selection["parentInstall"].is_null() || !Addon::parse(&selection["selectedAddons"]).is_some_and(|addons| addons.is_empty())
            || checkpoint.0["destination"] != self.row()["destination"] || !distinct_update(&checkpoint.0,target) { return None; }
        let (_, stage) = crate::core_install_state::folder(profile,&self.id).ok()?;
        self.send.as_ref()?.try_send(Control::Park).ok()?;
        Some(PausedHandoff {update:update.into(),transfer:self.id.clone(),checkpoint,stage,target:target.clone()})
    }
    /// Quit cannot be lost behind queued Pause/Resume/limit controls.
    pub(crate) fn drain(&self) {
        self.stopping.store(true, Ordering::Release);
    }

    /// The window/channel has already gone away. Keep the control sender alive
    /// until the installer has settled, rather than dropping it mid-transfer.
    pub(crate) fn settle_after_host_exit(mut self) {
        self.drain();
        if let Some(worker)=self.worker.take(){let _=worker.join();}
    }
}
impl Drop for Queue {
    fn drop(&mut self) {
        self.drain();
        self.send.take();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

/// A durable pending add-on is recoverable on its own. While the bundle worker
/// owns the chain, only its later unstarted add-ons are waiting automatically.
/// This view never creates a waiting request or changes a checkpoint on disk.
pub(super) fn project_bundle_followups(rows: &mut [Value], current: &Value) -> bool {
    let (Some(parent), Some(step), Some(count)) = (current["gameId"].as_str(), current["contentStep"].as_u64(), current["contentCount"].as_u64()) else { return false; };
    if current["kind"] != "content" || step == 0 || step >= count { return false; }
    let mut changed = false;
    for row in rows {
        if row["kind"] != "content" || row["gameId"] != parent || row["pendingContent"] != true
            || row["status"] != "paused" || row["recovered"] != true
            || row["contentCount"].as_u64() != Some(count)
            || !row["contentStep"].as_u64().is_some_and(|next| step < next && next <= count) { continue; }
        row["status"] = "queued".into();
        row["phase"] = "addon-waiting".into();
        row["error"] = Value::Null;
        row["destination"] = Value::Null;
        row["recovered"] = false.into();
        row["canResumeRecovered"] = false.into();
        changed = true;
    }
    changed
}

fn perform(
    profile: PathBuf,
    configured: &str,
    s: Selection<'_>,
    id: &str,
    recover: bool,
    account: Option<&str>,
    during_play: Option<crate::core_install::PlayTransfer>,
    row: &Mutex<Value>,
    rx: &Controls,
    live: &Mutex<bool>,
    play_loan: &Mutex<Option<crate::core_install::DownloadPlay>>,
) -> io::Result<()> {
    if crate::core::snapshot(&profile)?["settings"]["market"].as_str() != Some(configured) {
        return Err(invalid("The Store market changed"));
    }
    if let Some(parent) = s.parent {
        let addon=Addon{product:s.offer.into(),content:s.content.into()};
        let p=match during_play.as_ref(){
            Some(transfer)=>crate::core_content_install::Prepared::capture_during_play(&profile,configured,s.market,&parent,addon,transfer)?,
            None=>crate::core_content_install::Prepared::capture(&profile,configured,s.market,&parent,addon,None)?,
        };
        if account.is_some_and(|expected|!p.account_matches(expected)) || s.parent_key.as_ref().is_some_and(|key|
            !crate::core_game_content::queued_target(&profile,&parent).is_ok_and(|(actual,imported)|!imported&&actual==*key)) {
            return Err(invalid("The queued add-on account or parent changed"));
        }
        let (mut command, receipt) = if recover {
            p.recover(configured, id)?
        } else {
            p.claim(configured, id)?
        };
        row.lock().unwrap()["title"] = p.title.clone().into();
        set_destination(row, &command);
        *play_loan.lock().unwrap() = p.lend_play(&command).ok();
        let result=drive_with_limit(&profile, live, &mut command, |c|{
            p.check_before_spawn(configured,id,&receipt,c)?;
            Job::spawn(c,receipt)
        },row,rx);
        *play_loan.lock().unwrap() = None;
        result?;
        return Ok(());
    }
    let bundle_play=if s.addons.is_empty(){None}else{during_play.as_ref().map(crate::core_install::PlayTransfer::duplicate).transpose()?};
    let (addons, bundle_lease, bundle_account) = {
        let p = match during_play {
            Some(transfer)=>Prepared::capture_during_play(&profile,configured,s.market,s.offer,s.content,s.library,&s.addons,transfer)?,
            None=>Prepared::capture_bundle(&profile,configured,s.market,s.offer,s.content,s.library,&s.addons)?,
        };
        if account.is_some_and(|account|!p.account_matches(account)) {
            return Err(invalid("The current Store account no longer matches this queued installation"));
        }
        let (mut command, receipt) = if recover {
            p.recover_streaming(configured, id)?
        } else {
            p.claim_streaming(configured, id)?
        };
        row.lock().unwrap()["title"] = p.title.clone().into();
        set_destination(row, &command);
        // All future writes in the bundle must remain outside the game even
        // after Play clones this lease and the current base worker has exited.
        *play_loan.lock().unwrap()=bundle_play_loan(&command, &p, id).ok();
        let transfer=drive_with_limit(&profile, live, &mut command, |c|{
            p.check_play_path(&receipt.streaming_destination()?)?;
            Job::spawn(c,receipt)
        },row,rx);
        *play_loan.lock().unwrap()=None;
        if !transfer? {return Ok(());}
        (p.addons.clone(), (!p.addons.is_empty()).then(||p.lease().try_clone()).transpose()?, p.account().to_owned())
    };
    for (index, addon) in addons.iter().enumerate() {
        // Check before claiming a receipt. Once admitted, the CLI must be
        // allowed to create the resume journal before Quit can interrupt it.
        if imported::draining_before_spawn(rx) { return Ok(()); }
        let child = format!("{id}-{}", addon.product);
        {
            let mut state = row.lock().unwrap();
            *state = json!({"id":child,"title":addon.product,"productId":addon.product,"kind":"content","gameId":id,"status":"queued","phase":"addon-preparing","destination":null,"contentStep":index+1,"contentCount":addons.len()});
        }
        let p=match bundle_play.as_ref(){
            Some(transfer)=>crate::core_content_install::Prepared::capture_during_play(&profile,configured,s.market,id,addon.clone(),transfer)?,
            None=>crate::core_content_install::Prepared::capture(&profile,configured,s.market,id,addon.clone(),bundle_lease.as_ref())?,
        };
        if !p.account_matches(&bundle_account) {
            return Err(invalid("The current Store account no longer matches this queued add-on"));
        }
        let (mut command, receipt) = p.claim(configured, &child)?;
        row.lock().unwrap()["title"] = p.title.clone().into();
        set_destination(row, &command);
        *play_loan.lock().unwrap() = protect_bundle_stages(p.lend_play(&command), &command, id, &addons[index+1..]).ok();
        let result=drive_with_limit(&profile, live, &mut command, |c|{
            p.check_before_spawn(configured,&child,&receipt,c)?;
            Job::spawn(c,receipt)
        },row,rx);
        *play_loan.lock().unwrap() = None;
        if !result? {
            return Ok(());
        }
    }
    Ok(())
}

fn bundle_play_loan(command:&std::process::Command, prepared:&Prepared, id:&str) -> io::Result<crate::core_install::DownloadPlay> {
    protect_bundle_stages(prepared.lend_play(command),command,id,&prepared.addons)
}
fn protect_bundle_stages(loan:io::Result<crate::core_install::DownloadPlay>, command:&std::process::Command, id:&str, addons:&[Addon]) -> io::Result<crate::core_install::DownloadPlay> {
    let mut loan=loan?;
    if !addons.is_empty() {
        let root=command.get_current_dir().and_then(Path::parent).ok_or_else(||invalid("Missing bundle destination"))?;
        for addon in addons {
            loan=loan.protect_path(&root.join(format!("{id}-{}",addon.product)))?;
        }
    }
    Ok(loan)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn play_loan_accepts_disjoint_live_install_update_and_dlc_only() {
        use std::fs::File;
        let slot=tempfile::tempdir().unwrap();
        let path=slot.path().canonicalize().unwrap();
        let download=path.join("download");
        std::fs::create_dir(&download).unwrap();
        let lease=File::open(&path).unwrap();
        lease.try_lock().unwrap();
        let loan=crate::core_install::DownloadPlay::capture(&lease,"fixture",&download).unwrap();
        drop(lease);
        let queue=Queue{id:"bundle-task".into(),row:Arc::new(Mutex::new(Value::Null)),live:Arc::new(Mutex::new(true)),
            play_loan:Arc::new(Mutex::new(Some(loan))),stopping:Arc::new(AtomicBool::new(false)),send:None,worker:None};
        let auth=json!({"stored":true,"username":"fixture"});
        let game=json!({"id":"other-game","licenseAccount":"fixture"});
        for (kind,task,game_id) in [("install","bundle-task",Value::Null),("update","bundle-task",json!("updated-game")),
                                    ("content","bundle-task-child",json!("content-parent"))] {
            for status in ["running","paused"] {
                *queue.row.lock().unwrap()=json!({"id":task,"kind":kind,"gameId":game_id,"status":status});
                assert!(queue.play_lease(&auth,&game).is_some(),"{kind} {status}");
                assert!(queue.play_lease(&auth,&json!({"id":"different","licenseAccount":"other@example.test"})).is_none());
                if game_id.is_string() {assert!(queue.play_lease(&auth,&json!({"id":game_id})).is_none());}
            }
        }
        queue.row.lock().unwrap()["cancelling"]=true.into();
        assert!(queue.play_lease(&auth,&game).is_none());
        queue.row.lock().unwrap()["cancelling"]=false.into();
        *queue.live.lock().unwrap()=false;
        assert!(queue.play_lease(&auth,&game).is_none());
        *queue.live.lock().unwrap()=true;
        let play=queue.play_lease(&auth,&game).unwrap();
        drop(queue);
        let outsider=File::open(&path).unwrap();
        assert!(outsider.try_lock().is_err(),"Play keeps the original descriptor locked after transfer exits");
        drop(play);
        outsider.try_lock().unwrap();
    }

    #[test]
    fn play_loan_protects_future_bundle_stages_during_base_and_early_addon() {
        use std::os::unix::fs::symlink;
        let slot=tempfile::tempdir().unwrap();
        let root=slot.path().canonicalize().unwrap();
        let lease=std::fs::File::open(&root).unwrap();
        lease.try_lock().unwrap();
        let base=root.join("Game Name");
        let early=root.join("task-AAA000000001");
        let later=root.join("task-AAA000000002");
        std::fs::create_dir(&base).unwrap();
        std::fs::create_dir(&early).unwrap();
        symlink(&root,root.join("alias")).unwrap();
        let addon=Addon{product:"AAA000000002".into(),content:"unused".into()};
        for stage in [&base,&early] {
            let mut command=std::process::Command::new("unused");
            command.current_dir(stage);
            let loan=protect_bundle_stages(crate::core_install::DownloadPlay::capture(&lease,"fixture",stage),&command,"task",std::slice::from_ref(&addon)).unwrap();
            assert!(loan.check_paths(&[&later.join("prefix")]).is_err());
            assert!(loan.check_paths(&[&root.join("alias/task-AAA000000002/prefix")]).is_err());
            assert!(loan.check_paths(&[&root]).is_err());
            assert!(loan.check_paths(&[&root.join("another-game")]).is_ok());
        }
    }

    #[test]
    fn content_license_stderr_takes_the_real_install_failure_path() {
        use std::os::unix::fs::{DirBuilderExt,MetadataExt};
        let slot=tempfile::Builder::new().prefix("license-install-terminal-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=slot.path().join("service");
        for path in [&profile,&profile.join("Games"),&profile.join("Games/inert")] {std::fs::DirBuilder::new().mode(0o700).create(path).unwrap();}
        let uid=std::fs::metadata("/proc/self").unwrap().uid();
        let dir=crate::core::profile_directory(&profile,uid).unwrap();dir.try_lock().unwrap();
        let initial=crate::core_install_state::Receipt::begin(&dir,uid,"inert","AAA000000001","AAA000000001","12345678-1234-abcd-9876-123456789abc","CZ","Inert").unwrap();
        let output=|
            receipt:crate::core_install_state::Receipt<'_>,line:&str,status:u8| {
            let mut child=std::process::Command::new("/bin/sh");
            child.env_clear().args(["-c",r#"printf '%s' "$1" >&2; exit "$2""#,"fixture",line,&status.to_string()]);
            let (_tx,rx)=Controls::new();
            let row=Mutex::new(json!({"kind":"install"}));
            let error=drive(Job::spawn(&mut child,receipt).unwrap(),&row,&rx).unwrap_err();
            install_failure(&row.into_inner().unwrap(),&error)
        };
        let quota="NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-device-limit 200\n";
        let message=output(initial,&format!("{quota}private@example.invalid t=DO_NOT_EXPOSE\n"),1);
        assert!(message.contains("https://account.microsoft.com/devices/content"));
        assert!(!message.contains("DO_NOT_EXPOSE"));
        let recover=||crate::core_install_state::Receipt::recover(&dir,uid,"inert","AAA000000001","AAA000000001","12345678-1234-abcd-9876-123456789abc","CZ").unwrap();
        assert!(output(recover(),&format!("{quota}NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-http 501\n"),1).contains("server error (HTTP 501)"));
        assert!(!output(recover(),&format!("{quota}NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-parsed 200\n"),1).contains("device limit"));
        assert!(!output(recover(),quota,0).contains("device limit"));
        assert!(crate::core::snapshot(&profile).unwrap()["games"].as_array().unwrap().is_empty());
    }

    #[test]
    fn quit_does_not_resume_a_paused_download_and_keeps_its_checkpoint() {
        worker_checkpoint(true, false, false);
    }

    #[test]
    fn quit_stops_a_running_download_even_with_a_full_control_queue() {
        worker_checkpoint(false, false, true);
    }

    #[test]
    fn update_handoff_parks_only_a_different_target_and_keeps_checkpoint() {
        worker_checkpoint(true, true, false);
    }

    fn worker_checkpoint(paused: bool, park: bool, saturated: bool) {
        use std::{fs, os::unix::fs::DirBuilderExt, process::Command};
        let slot = tempfile::Builder::new().prefix("quit-paused-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = slot.path().join("service");
        let stage = profile.join("Games/inert");
        for path in [&profile, &profile.join("Games"), &stage] {
            fs::DirBuilder::new().mode(0o700).create(path).unwrap();
        }
        let uid = fs::metadata("/proc/self").unwrap().uid();
        let dir = crate::core::profile_directory(&profile, uid).unwrap();
        dir.try_lock().unwrap();
        let receipt = crate::core_install_state::Receipt::begin(&dir, uid, "inert", "AAA000000001", "AAA000000001",
            "12345678-1234-abcd-9876-123456789abc", "CZ", "Inert").unwrap();
        let stamp = crate::core_install_state::receipt_version(&dir, uid, "inert").unwrap();
        let checkpoint = stage.join(".nexus-streaming-v1.jsonl");
        fs::write(&checkpoint, b"untouched inert checkpoint").unwrap();
        let unexpected_control = slot.path().join("unexpected-control");
        let frame = json!({"schema":1,"event":"progress","sequence":1,"phase":"downloading","completedBytes":7,
            "totalBytes":20,"bytesPerSecond":10,"paused":paused,"canPause":true}).to_string();
        let mut child = Command::new("/bin/bash");
        child.env_clear().arg("-c").arg(r#"
            printf 'NEXUS_PROGRESS %s\n' "$2"
            if IFS= read -rt 3 line; then printf '%s\n' "$line" > "$1"; fi
            exit 42
        "#).arg("inert-downloader").arg(&unexpected_control).arg(frame);
        let (tx, rx) = Controls::new();
        let row = Arc::new(Mutex::new(json!({"id":"inert","kind":"install","status":"running","destination":stage})));
        let mut job = Job::spawn(&mut child, receipt).unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(3);
        while job.phase() != "downloading" {
            assert_ne!(job.poll().unwrap(), Progress::Failed);
            assert!(std::time::Instant::now() < until, "inert download progress missing");
            thread::yield_now();
        }
        assert_eq!(job.paused(), paused);
        job.update_row(&mut row.lock().unwrap());
        let queue = Queue{id:"inert".into(),row:row.clone(),live:Arc::new(Mutex::new(true)),play_loan:Arc::new(Mutex::new(None)),stopping:rx.stopping.clone(),send:Some(tx.clone()),worker:None};
        let handoff = if park {
            let other = slot.path().join("other-installation");
            let child = stage.join("nested");
            fs::create_dir(&other).unwrap();
            fs::create_dir(&child).unwrap();
            assert!(queue.park_for_update(&profile,"update",&json!({"productId":"AAA000000001","destination":other}),"CZ").is_none());
            assert!(queue.park_for_update(&profile,"update",&json!({"productId":"AAA000000002","destination":child}),"CZ").is_none());
            row.lock().unwrap()["controlPending"] = true.into();
            let target = json!({"productId":"AAA000000002","destination":other});
            assert!(queue.park_for_update(&profile,"update",&target,"CZ").is_none());
            row.lock().unwrap()["controlPending"] = false.into();
            Some(queue.park_for_update(&profile,"update",&target,"CZ").unwrap())
        } else {
            if saturated {
                for _ in 0..4 { tx.try_send(Control::Limit(0, mpsc::channel().0)).ok().unwrap(); }
                assert!(matches!(tx.try_send(Control::Park), Err(mpsc::TrySendError::Full(_))));
            }
            queue.drain();
            None
        };
        let started = std::time::Instant::now();
        assert!(!drive(job, &row, &rx).unwrap());
        assert!(started.elapsed() < Duration::from_secs(2), "Quit must not wait for the full download");
        assert!(!unexpected_control.exists(), "Quit must not send a queued stream control");
        let result=queue.row();
        assert_eq!(result["status"], "cancelled");
        if let Some(handoff) = handoff {
            assert_eq!(result["parkedForUpdate"], true);
            assert!(handoff.kept(&profile,&result));
        }
        assert_eq!(crate::core_install_state::receipt_version(&dir, uid, "inert").unwrap(), stamp);
        assert_eq!(fs::read(checkpoint).unwrap(), b"untouched inert checkpoint");
        assert_eq!(Queue::checkpoint(&profile, "inert").unwrap().0["status"], "paused");
    }

    #[test]
    fn quit_does_not_interrupt_finalization_or_admit_a_followup() {
        use std::{fs, os::unix::fs::DirBuilderExt, process::Command};
        let slot = tempfile::Builder::new().prefix("quit-finalizing-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = slot.path().join("service");
        let stage = profile.join("Games/inert");
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&stage).unwrap();
        let uid = fs::metadata("/proc/self").unwrap().uid();
        let dir = crate::core::profile_directory(&profile, uid).unwrap();
        dir.try_lock().unwrap();
        let receipt = crate::core_install_state::Receipt::begin(&dir, uid, "inert", "AAA000000001", "AAA000000001",
            "12345678-1234-abcd-9876-123456789abc", "CZ", "Inert").unwrap();
        let settled = slot.path().join("settled");
        let mut cmd = Command::new("/bin/bash");
        cmd.env_clear().args(["-c", r#"
            printf '%s\n' 'NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"finalizing","completedBytes":20,"totalBytes":20,"bytesPerSecond":0,"paused":false,"canPause":false}'
            IFS= read -rt 0.4 line
            printf '%s' settled > "$1"
            exit 42
        "#, "fixture"]).arg(&settled);
        let (_tx, rx) = Controls::new();
        let job = Job::spawn(&mut cmd, receipt).unwrap();
        rx.stopping.store(true, Ordering::Release);
        let row = Mutex::new(json!({"kind":"install"}));
        assert!(drive(job, &row, &rx).is_err()); // Fixture intentionally does not publish an actual package.
        assert_eq!(fs::read(&settled).unwrap(), b"settled");
        assert!(imported::draining_before_spawn(&rx));
    }

    #[test]
    fn quit_during_first_admission_waits_for_the_resume_journal() {
        use std::{fs, os::unix::fs::DirBuilderExt, process::Command};
        let slot = tempfile::Builder::new().prefix("quit-initial-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = slot.path().join("service");
        let stage = profile.join("Games/inert");
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&stage).unwrap();
        let uid = fs::metadata("/proc/self").unwrap().uid();
        let dir = crate::core::profile_directory(&profile, uid).unwrap();
        dir.try_lock().unwrap();
        let receipt = crate::core_install_state::Receipt::begin(&dir, uid, "inert", "AAA000000001", "AAA000000001",
            "12345678-1234-abcd-9876-123456789abc", "CZ", "Inert").unwrap();
        assert!(Queue::checkpoint(&profile, "inert").is_err());
        let mut cmd = Command::new("/bin/bash");
        cmd.env_clear().args(["-c", r#"
            printf '%s\n' 'NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"metadata","completedBytes":0,"totalBytes":null,"bytesPerSecond":0,"paused":false,"canPause":false}'
            IFS= read -rt 0.1 line
            printf '%s' journal > "$1/.nexus-streaming-v1.jsonl"
            printf '%s\n' 'NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":2,"phase":"downloading","completedBytes":7,"totalBytes":20,"bytesPerSecond":10,"paused":false,"canPause":true}'
            IFS= read -rt 3 line
            exit 42
        "#, "fixture"]).arg(&stage);
        let (_tx, rx) = Controls::new();
        rx.stopping.store(true, Ordering::Release);
        let row = Mutex::new(json!({"kind":"install"}));
        assert!(!drive_with_limit(&profile, &Mutex::new(false), &mut cmd, |c| Job::spawn(c, receipt), &row, &rx).unwrap());
        assert_eq!(row.into_inner().unwrap()["status"], "cancelled");
        assert_eq!(Queue::checkpoint(&profile, "inert").unwrap().0["status"], "paused");
    }

    #[test]
    fn download_telemetry_keeps_last_counters_when_owned_child_exits_in_one_poll() {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        let slot=tempfile::Builder::new().prefix("telemetry-terminal-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=slot.path().join("service");
        for path in [&profile,&profile.join("Games"),&profile.join("Games/inert")] {
            std::fs::DirBuilder::new().mode(0o700).create(path).unwrap();
        }
        let uid=std::fs::metadata("/proc/self").unwrap().uid();
        let dir=crate::core::profile_directory(&profile,uid).unwrap();
        dir.try_lock().unwrap();
        let receipt=crate::core_install_state::Receipt::begin(&dir,uid,"inert","AAA000000001","AAA000000001","12345678-1234-abcd-9876-123456789abc","CZ","Inert").unwrap();
        let record=|sequence, phase, completed, network| format!("NEXUS_PROGRESS {}",json!({"schema":1,"event":"progress","sequence":sequence,"phase":phase,"completedBytes":completed,"totalBytes":20,"bytesPerSecond":10,"networkBytes":network,"reusedBytes":3,"paused":false,"canPause":false}));
        let mut child=std::process::Command::new("/bin/sh");
        child.env_clear().args(["-c",r#"printf '%s\n%s\n' "$1" "$2"; exit 1"#,"fixture",&record(1,"downloading",7,4),&record(2,"failed",8,5)]);
        let (_tx,rx)=Controls::new();
        let row=Mutex::new(json!({"kind":"install"}));
        assert!(drive(Job::spawn(&mut child,receipt).unwrap(),&row,&rx).is_err());
        let row=row.into_inner().unwrap();
        assert_eq!(row["downloadedBytes"],8);
        assert_eq!(row["networkBytes"],5);
        assert_eq!(row["reusedBytes"],3);
        assert!(row["bytesPerSecond"].is_null());
        assert!(crate::core::snapshot(&profile).unwrap()["games"].as_array().unwrap().is_empty());
    }

    #[test]
    fn download_limit_applies_at_spawn_and_dispatches_live_to_the_owned_job() {
        use std::os::unix::fs::{DirBuilderExt,MetadataExt};
        let slot=tempfile::Builder::new().prefix("download-limit-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=slot.path().join("service");
        for path in [profile.clone(),profile.join("Games"),profile.join("Games/inert")] {std::fs::DirBuilder::new().mode(0o700).create(path).unwrap();}
        crate::core_download_limit::save(&profile,&json!(0.5),true).unwrap();
        let output=slot.path().join("observed");let observed=output.clone();
        let (tx,rx)=Controls::new();let stopping=rx.stopping.clone();let (started,started_rx)=mpsc::channel();
        let live=Arc::new(Mutex::new(false));let running=live.clone();let worker_profile=profile.clone();
        let worker=thread::spawn(move||{
            let uid=std::fs::metadata("/proc/self").unwrap().uid();
            let dir=crate::core::profile_directory(&worker_profile,uid).unwrap();dir.try_lock().unwrap();
            let receipt=crate::core_install_state::Receipt::begin(&dir,uid,"inert","AAA000000001","AAA000000001","12345678-1234-abcd-9876-123456789abc","CZ","Inert").unwrap();
            let mut child=std::process::Command::new("/bin/sh");
            child.args(["-c",r#"printf '%s\n' "$@" > "$OUT"; IFS= read -r line; printf '%s\n' "$line" >> "$OUT"; exit 1"#,"fixture"]).env("OUT",observed);
            let row=Mutex::new(json!({"status":"queued"}));
            let result=drive_with_limit(&worker_profile,&running,&mut child,|cmd|{
                let job=Job::spawn(cmd,receipt)?;
                let _=started.send(());
                Ok(job)
            },&row,&rx);
            assert!(result.is_err(),"The inert process intentionally cannot finish an install");
        });
        let mut queue=Queue{id:"fixture".into(),row:Arc::new(Mutex::new(json!({}))),live,play_loan:Arc::new(Mutex::new(None)),stopping,send:Some(tx),worker:Some(worker)};
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        // This write must succeed while the installer owns the profile lease.
        crate::core_download_limit::save(&profile,&json!(2.25),true).unwrap();
        assert!(queue.update_live_limit(2304));
        queue.worker.take().unwrap().join().unwrap();
        drop(queue);
        let text=std::fs::read_to_string(output).unwrap();let lines=text.lines().collect::<Vec<_>>();
        assert_eq!(&lines[..3],["--download-limit-kib","512","--control-stdin"]);
        assert_eq!(serde_json::from_str::<Value>(lines[3]).unwrap(),json!({"schema":1,"command":"set-download-limit","kibPerSecond":2304}));
        assert_eq!(crate::core_download_limit::current(&profile).unwrap(),2304);
        eprintln!("[download-rate] startup-512-kib=true live-frame-2304-kib=true persisted-while-owned=true");
    }

    #[test]
    fn content_feature_rejects_unbound_duplicate_and_extra_selection_fields() {
        let base = json!({"productId":"AAA000000001","selectedContentId":"12345678-1234-abcd-9876-123456789abc","selectionMarket":"CZ","libraryId":"default","selectedAddons":[{"productId":"AAA000000002","contentId":"22345678-1234-abcd-9876-123456789abc"}]});
        assert_eq!(
            Selection::parse(&[base.clone()], "CZ")
                .unwrap()
                .addons
                .len(),
            1
        );
        assert!(Selection::parse(&[base.clone()], "US").is_none());
        let mut duplicate = base.clone();
        let row = duplicate["selectedAddons"][0].clone();
        duplicate["selectedAddons"]
            .as_array_mut()
            .unwrap()
            .push(row);
        assert!(Selection::parse(&[duplicate], "CZ").is_none());
        let mut extra = base.clone();
        extra["parentInstall"] = "arbitrary".into();
        assert!(Selection::parse(&[extra], "CZ").is_none());
        let mut path = base;
        path["libraryId"] = "/outside".into();
        assert!(Selection::parse(&[path], "CZ").is_none());
    }
}

fn set_destination(row: &Mutex<Value>, command: &std::process::Command) {
    if let Some(path) = command.get_current_dir() {
        row.lock().unwrap()["destination"] = json!(path);
    }
}
fn drive_with_limit<'a>(profile: &Path, live: &Mutex<bool>, command: &mut std::process::Command,
                       spawn: impl FnOnce(&mut std::process::Command) -> io::Result<Job<'a>>,
                       row: &Mutex<Value>, rx: &Controls) -> io::Result<bool> {
    struct Active<'a>(&'a Mutex<bool>);
    impl Drop for Active<'_> { fn drop(&mut self) { *self.0.lock().unwrap()=false; } }
    let job = {
        let mut is_live=live.lock().unwrap();
        let kib=crate::core_download_limit::current(profile)?;
        command.arg("--download-limit-kib").arg(kib.to_string());
        let job=spawn(command)?;
        *is_live=true;
        job
    };
    let _active=Active(live);
    drive(job,row,rx)
}

/// true means the completed job may be followed by another explicitly selected item.
fn install_failure(row:&Value,error:&io::Error)->String {
    if let Some(license)=crate::core_content_license::Failure::from_io(error) {return license.to_string();}
    if row["kind"]=="content" {"The add-on could not complete. The installed base game and all partial files were kept."}
    else {"The installation could not complete. Check the account, Store package and available disk space."}.into()
}

fn drive(mut job: Job<'_>, row: &Mutex<Value>, rx: &Controls) -> io::Result<bool> {
    let mut cancel_reply: Option<mpsc::Sender<bool>> = None;
    let mut interrupted_on_close = false;
    let mut parked = false;
    loop {
        let progress = job.poll().inspect_err(|_| job.settle_telemetry(&mut row.lock().unwrap()))?;
        match progress {
            Progress::Idle => (),
            Progress::Updated => job.update_row(&mut row.lock().unwrap()),
            Progress::Published(bytes,publication)=>{
                job.settle_telemetry(&mut row.lock().unwrap());
                imported::published(row,publication,bytes);return Ok(false);
            }
            Progress::Complete(bytes) => {
                let mut state = row.lock().unwrap();
                job.settle_telemetry(&mut state);
                state["status"] = "completed".into();
                state["downloadedBytes"] = bytes.into();
                for key in ["canPause", "canCancel", "cancelling", "controlPending"] { state[key] = false.into(); }
                return Ok(!rx.stopping());
            }
            Progress::Cancelled => {
                let mut state = row.lock().unwrap();
                job.settle_telemetry(&mut state);
                state["status"] = "cancelled".into();
                for key in ["canPause", "canCancel", "cancelling", "controlPending"] {
                    state[key] = false.into();
                }
                if let Some(r) = cancel_reply.take() {
                    let _ = r.send(true);
                }
                return Ok(false);
            }
            Progress::UpdateReady(_)=>return Err(invalid("A staged update requires its owned update controller")),
            Progress::Failed => {
                job.settle_telemetry(&mut row.lock().unwrap());
                let fallback=if row.lock().unwrap()["kind"]=="update"{"The game update could not finish. Resume to try again."}else{"The native installation did not finish"};
                return Err(job.license_failure().map_or_else(||invalid(fallback),io::Error::other));
            }
        }
        // Poll first: cancel_keep only interrupts an observed, interruptible
        // stream. Metadata and final publication still settle normally. An
        // outstanding pause/resume does not have to acknowledge before Quit.
        let draining = rx.stopping();
        if draining && !parked && !interrupted_on_close && cancel_reply.is_none()
            && job.cancel_keep().is_ok() {
            interrupted_on_close = true;
            let mut state = row.lock().unwrap();
            state["bytesPerSecond"] = Value::Null;
            state["cancelling"] = true.into();
            state["canPause"] = false.into();
            state["canCancel"] = false.into();
        }
        match rx.commands.recv_timeout(Duration::from_millis(30)) {
            Ok(Control::Pause(paused, reply)) => {
                let accepted = !rx.stopping() && !parked && job.set_paused(paused).is_ok();
                if accepted {
                    job.update_row(&mut row.lock().unwrap());
                }
                let _ = reply.send(accepted);
            }
            Ok(Control::Cancel(reply)) => {
                if !rx.stopping()
                    && !parked
                    && cancel_reply.is_none()
                    && !job.control_pending()
                    && job.cancel_keep().is_ok()
                {
                    let mut state = row.lock().unwrap();
                    state["cancelling"] = true.into();
                    state["bytesPerSecond"] = Value::Null;
                    state["canCancel"] = false.into();
                    state["canPause"] = false.into();
                    cancel_reply = Some(reply);
                } else {
                    let _ = reply.send(false);
                }
            }
            Ok(Control::Limit(kib,reply)) => {
                let accepted=!rx.stopping() && !parked && cancel_reply.is_none() && job.set_limit(kib).is_ok();
                let _=reply.send(accepted);
            }
            Ok(Control::Park) => {
                if !rx.stopping() && !parked && cancel_reply.is_none() && !job.control_pending() && job.paused()
                    && job.cancel_keep().is_ok() {
                    parked = true;
                    let mut state = row.lock().unwrap();
                    state["parkedForUpdate"] = true.into();
                    state["cancelling"] = true.into();
                    state["canCancel"] = false.into();
                    state["canPause"] = false.into();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) if rx.stopping() => thread::sleep(Duration::from_millis(30)),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(invalid("The installer controller closed"))
            }
        }
    }
}
