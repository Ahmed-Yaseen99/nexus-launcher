//! Explicit imported-parent arm of the existing owned install queue.
use super::*;
use crate::core_import_content::{Reservation,Recovery,Publication};
impl Queue{
 pub(super) fn start_queued_content(profile:&Path,configured:&str, parent:&str,product:&str,id:&str,key:&str, account:&str,content:Option<&str>)->io::Result<Self>{
  let reserved=Reservation::capture_queued(profile,parent,product,configured,key)?;
  Self::spawn_imported(reserved,parent.into(),product.into(),id.into(),false,Some((account.into(),content.map(str::to_owned))))
 }
 pub(super) fn start_queued_content_during_play(
     profile: &Path, configured: &str, parent: &str, product: &str, id: &str, key: &str,
     account: &str, content: Option<&str>, transfer: crate::core_install::PlayTransfer,
 ) -> io::Result<Self> {
     if transfer.account != account {
         return Err(invalid("The active Store account no longer matches this queued add-on"));
     }
     let reserved = Reservation::capture_queued_during_play(profile, parent, product, configured, key, id, transfer)?;
     Self::spawn_imported(reserved, parent.into(), product.into(), id.into(), false, Some((account.into(), content.map(str::to_owned))))
 }
 pub(crate) fn recover_content(profile:&Path,configured:&str,id:&str,account:&str)->io::Result<Self>{let row=crate::core_import_content::record_info(profile,id)?;let parent=row["game"]["id"].as_str().ok_or_else(||invalid("Missing imported content parent"))?;let product=row["productId"].as_str().ok_or_else(||invalid("Missing imported content product"))?;let reserved=Reservation::capture(profile,parent,product,configured)?;Self::spawn_imported(reserved,parent.into(),product.into(),id.into(),true,Some((account.into(),None)))}
 fn spawn_imported(reserved:Reservation,parent:String,product:String,id:String,recover:bool,expected:Option<(String,Option<String>)>)->io::Result<Self>{
   let row=Arc::new(Mutex::new(json!({"id":id,"title":product,"productId":product,"kind":"content","importedContent":true,"gameId":parent,"status":"queued","destination":null})));let(send,rx)=Controls::new();let stopping=rx.stopping.clone();let shared=row.clone();let task=id.clone();let profile=reserved.profile_path().to_owned();let live=Arc::new(Mutex::new(false));let transfer=live.clone();
  let play_loan = Arc::new(Mutex::new(None));
  let loan = play_loan.clone();
  let worker=thread::Builder::new().name("nexus-imported-content".into()).spawn(move||{
   let result=(||->io::Result<()>{if draining_before_spawn(&rx){return Err(invalid("Content install stopped before admission"));}let prepared=reserved.admit(expected.as_ref().map(|(owner,content)|(owner.as_str(),content.as_deref())))?;if draining_before_spawn(&rx){return Err(invalid("Content install stopped before transfer"));}shared.lock().unwrap()["title"]=prepared.metadata["title"].clone();
    let stage=if recover{match prepared.recover(&task)?{Recovery::Partial(stage)=>stage,Recovery::Published(stage)=>{let publication=stage.reconcile()?;published(&shared,publication,0);return Ok(());}}}else{prepared.claim(&task)?};
    if draining_before_spawn(&rx){return Err(invalid("Content stage retained; shutdown did not start another transfer"));}
    shared.lock().unwrap()["destination"] = json!(stage.path());
    let mut command = stage.command()?;
    let scoped_play = stage.lend_play().ok();
    if let Ok(mut slot) = loan.lock() {
        *slot = scoped_play;
    }
    let result = drive_with_limit(&profile, &transfer, &mut command, |c| {
        stage.check_before_spawn(c)?;
        Job::spawn_imported(c, stage)
    }, &shared, &rx);
    if let Ok(mut slot) = loan.lock() {
        *slot = None;
    }
    result.map(|_| ())
   })();
   if let Err(error)=result{let mut row=shared.lock().unwrap();row["status"]="failed".into();row["bytesPerSecond"]=Value::Null;row["error"]=format!("{error}. Existing game, prefix, saves and partial content were kept.").into();for key in ["canPause","canCancel","cancelling","controlPending"]{row[key]=false.into();}}
   })?;Ok(Self{id,row,live,play_loan,stopping,send:Some(send),worker:Some(worker)})
 }
}
pub(super) fn published(row:&Mutex<Value>,publication:Publication,bytes:u64){let mut row=row.lock().unwrap();row["destination"]=json!(publication.path);row["committed"]=json!(publication.committed);row["durability"]=json!(if publication.durable{"confirmed"}else{"unconfirmed"});row["downloadedBytes"]=json!(bytes);row["status"]=json!(if publication.durable{"completed"}else{"failed"});row["error"]=publication.error.map(|e|format!("Content was published but final durability could not be confirmed: {e}. Do not replace it automatically; verify the owned completion.")).into();for key in ["canPause","canCancel","cancelling","controlPending"]{row[key]=false.into();}}

pub(super) fn draining_before_spawn(rx:&Controls)->bool{loop{if rx.stopping(){return true;} match rx.commands.try_recv(){Err(mpsc::TryRecvError::Disconnected)=>return true,Ok(Control::Limit(_,reply))=>{let _=reply.send(true);},Ok(Control::Pause(_,reply))|Ok(Control::Cancel(reply))=>{let _=reply.send(false);},Ok(Control::Park)=>(),Err(mpsc::TryRecvError::Empty)=>return rx.stopping()}}}
