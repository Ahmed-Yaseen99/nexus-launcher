//! Install and update FIFO with explicit resume after restart. Only dequeued requests create a worker
//! or install receipt. Worker admission still verifies the saved account and
//! package under its own profile lease.
use super::{installed_update, Queue, Selection};
use crate::core::{beneath, invalid, profile_directory};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::path::Path;

const MAX_ACTIVE: usize = 100;
const MAX_HISTORY: usize = 30;

const FILE: &str = ".nexus-waiting-installs-v1.json";
const LOCK: &str = ".nexus-install-waiting.lock";
const LIMIT: u64 = 512 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Saved {
    id: String,
    account_key: String,
    configured: String,
    selection: Value,
    started_at: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Disk {
    schema: u32,
    jobs: Vec<Saved>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    terminal: Vec<Terminal>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Finish {
    CancelledBeforeStart,
    ContextChanged,
    SelectionChanged,
    WorkerUnavailable,
    FailedBeforeReceipt,
    CancelledBeforeReceipt,
}

impl Finish {
    fn status(self) -> &'static str {
        match self {
            Self::CancelledBeforeStart | Self::CancelledBeforeReceipt => "cancelled",
            _ => "failed",
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::CancelledBeforeStart => "Cancelled before downloading. No files were changed.",
            Self::ContextChanged => "The Store account or market changed. Choose the installation again.",
            Self::SelectionChanged => "The Store package selection changed. Choose the installation again.",
            Self::WorkerUnavailable => "Could not start the installation worker.",
            Self::FailedBeforeReceipt => "The installation failed before a resumable record was created. Existing files were kept.",
            Self::CancelledBeforeReceipt => "The installation was cancelled. Existing files were kept.",
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Terminal {
    id: String,
    product_id: String,
    title: String,
    kind: String,
    game_id: Option<String>,
    destination: Option<String>,
    started_at: String,
    finished_at: String,
    outcome: Finish,
}

impl Terminal {
    fn new(job:&Saved, outcome:Finish) -> Self {
        let view=row(job,true);
        let string=|key:&str|view[key].as_str().map(str::to_owned);
        Self {id:job.id.clone(),product_id:string("productId").unwrap_or_default(),title:string("title").unwrap_or_default(),
            kind:string("kind").unwrap_or_default(),game_id:string("gameId"),destination:string("destination"),
            started_at:job.started_at.clone(),finished_at:chrono::Utc::now().to_rfc3339(),outcome}
    }

    fn valid(&self) -> bool {
        let text=|value:&str,max|!value.is_empty() && value.len()<=max && !value.chars().any(char::is_control);
        let product_id=||self.id.split_once('-').is_some_and(|(p,nonce)|p==self.product_id && valid_hex(nonce,32));
        super::product_id(&self.product_id) && text(&self.title,512)
            && self.game_id.as_deref().is_none_or(crate::game_shortcuts::valid_id)
            && self.destination.as_ref().is_none_or(|path|text(path,4096) && Path::new(path).is_absolute())
            && [&self.started_at,&self.finished_at].iter().all(|value|value.len()<=48 && chrono::DateTime::parse_from_rfc3339(value).is_ok())
            && match self.kind.as_str() {
                "update" => installed_update::valid_task(&self.id) && self.game_id.is_some() && self.destination.is_some(),
                "content" => product_id() && self.game_id.is_some() && self.destination.is_none(),
                "install" => product_id() && self.game_id.is_none() && self.destination.is_none(),
                _ => false,
            }
    }

    fn view(&self) -> Value {
        let status=self.outcome.status();let message=self.outcome.message();
        json!({"id":self.id,"productId":self.product_id,"title":self.title,"kind":self.kind,"gameId":self.game_id,
            "destination":self.destination,"startedAt":self.started_at,"finishedAt":self.finished_at,"status":status,"phase":message,
            "error":(status=="failed").then_some(message),"preTransferHistory":true})
    }
}

fn durable_receipt(dir:&File,owner:u32,id:&str,kind:&str)->io::Result<bool> {
    let receipt=match kind {
        "update"=>installed_update::version(dir,owner,id),
        "content"=>crate::core_import_content::record_version(dir,id).or_else(|e|if e.kind()==io::ErrorKind::NotFound {
            crate::core_install_state::receipt_version(dir,owner,id)
        }else{Err(e)}),
        _=>crate::core_install_state::receipt_version(dir,owner,id),
    };
    match receipt {Ok(_)=>Ok(true),Err(error) if error.kind()==io::ErrorKind::NotFound=>Ok(false),Err(error)=>Err(error)}
}

fn account_key(account:&str)->String { format!("{:x}",Sha256::digest(account.as_bytes())) }

enum Work<'a> {
    Base(Selection<'a>),
    Update(&'a Value),
    Content { parent:&'a str, product:&'a str, key:&'a str, content:Option<&'a str> },
    Checkpoint(&'a str),
}

impl Saved {
    fn work(&self,configured:&str)->Option<Work<'_>> {
        let selected=self.selection["selectionMarket"].as_str()?;
        if super::effective_market(configured).as_deref()!=Some(selected) {return None;}
        if self.selection["kind"]=="update" {
            let binding=&self.selection["target"];
            (self.selection.as_object()?.len()==4 && binding["productId"]==self.selection["productId"]
                && installed_update::valid_queued_target(binding,&self.id)).then_some(Work::Update(binding))
        } else {
            let (product,nonce)=self.id.split_once('-')?;
            if product!=self.selection["productId"] || !valid_hex(nonce,32) {return None;}
            if self.selection["kind"]=="content" {
                let parent=self.selection["gameId"].as_str().filter(|id|crate::game_shortcuts::valid_id(id))?;
                let key=self.selection["targetKey"].as_str().filter(|key|valid_hex(key,64))?;
                let content=self.selection["contentId"].as_str().filter(|id|super::content_id(id));
                return (self.selection.as_object()?.len()==6 && (self.selection["contentId"].is_null()||content.is_some()))
                    .then_some(Work::Content{parent,product,key,content});
            }
            Selection::parse(std::slice::from_ref(&self.selection),configured).map(Work::Base)
        }
    }
}

fn valid_hex(raw:&str,n:usize)->bool {raw.len()==n && raw.bytes().all(|c|c.is_ascii_digit() || (b'a'..=b'f').contains(&c))}

fn row(job:&Saved, ready:bool)->Value {
    let product=&job.selection["productId"];
    let target=&job.selection["target"];
    json!({"id":job.id,"title":target["title"].as_str().or_else(||product.as_str()),"productId":product,
        "kind":job.selection["kind"].as_str().unwrap_or("install"),"gameId":target["gameId"].as_str().or_else(||job.selection["gameId"].as_str()),
        "status":if ready {"queued"} else {"paused"},"waiting":true,
        "recovered":!ready,"canResumeRecovered":!ready,"canCancel":true,"canPause":false,
        "phase":if ready {"Waiting in install queue"} else {"Paused. Resume to start this waiting installation."},
        "destination":target["destination"],"libraryId":job.selection["libraryId"],"startedAt":job.started_at})
}

struct Checkpoint { row: Value, stamp: String }
struct Request { saved: Saved, ready: bool, checkpoint: Option<Checkpoint> }
impl Request {
    fn persisted(&self)->Option<&Saved> {self.checkpoint.is_none().then_some(&self.saved)}
    fn view(&self)->Value {
        let Some(checkpoint)=&self.checkpoint else {return row(&self.saved,self.ready);};
        let mut row=checkpoint.row.clone();
        row["status"]="queued".into();row["phase"]="Waiting in install queue to resume saved download.".into();
        row["waiting"]=true.into();row["queuedRecovery"]=true.into();row["recovered"]=false.into();
        row["canPause"]=false.into();row["canResumeRecovered"]=false.into();row["canCancel"]=true.into();row["error"]=Value::Null;
        row
    }
}
struct Journal { dir: File, _lock: File, owner: u32 }

impl Journal {
    fn lock(dir:File,owner:u32)->io::Result<Self> {
        let file=OpenOptions::new().read(true).write(true).create(true).mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW|nix::libc::O_NONBLOCK).open(beneath(&dir).join(LOCK))?;
        let meta=file.metadata()?;
        if !meta.is_file() || meta.uid()!=owner || meta.mode()&0o077!=0 || meta.nlink()!=1 || meta.len()!=0 {
            return Err(invalid("Unsafe install queue lock"));
        }
        file.try_lock().map_err(|_|invalid("Another launcher owns the saved install queue"))?;
        Ok(Self{dir,_lock:file,owner})
    }

    fn load(dir:&File,owner:u32)->io::Result<(Vec<Saved>,VecDeque<Terminal>)> {
        let file=match OpenOptions::new().read(true).custom_flags(nix::libc::O_NOFOLLOW|nix::libc::O_NONBLOCK)
            .open(beneath(dir).join(FILE)) {
            Ok(file)=>file,Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok((Vec::new(),VecDeque::new())),Err(e)=>return Err(e),
        };
        let meta=file.metadata()?;
        if !meta.is_file() || meta.uid()!=owner || meta.mode()&0o077!=0 || meta.nlink()!=1 || meta.len()>LIMIT {
            return Err(invalid("Unsafe saved install queue"));
        }
        let mut bytes=Vec::new();file.take(LIMIT+1).read_to_end(&mut bytes)?;
        if bytes.len() as u64>LIMIT {return Err(invalid("Saved install queue is too large"));}
        let Disk{schema,jobs,terminal}=serde_json::from_slice(&bytes).map_err(|_|invalid("Invalid saved install queue"))?;
        if schema!=1 || jobs.len()>MAX_ACTIVE || terminal.len()>MAX_HISTORY {return Err(invalid("Invalid saved install queue"));}
        let mut ids=std::collections::HashSet::new();let mut products=std::collections::HashSet::new();let mut remaining=Vec::new();
        for job in jobs {
            let product=job.selection["productId"].as_str().unwrap_or_default();
            let selected_market=job.selection["selectionMarket"].as_str().unwrap_or_default();
            if !crate::core_entitlements::product_id(product) || !valid_hex(&job.account_key,64)
                || !crate::core_entitlements::market_code(selected_market) || job.work(selected_market).is_none()
                || (job.configured!="neutral" && job.configured!=selected_market)
                || crate::core_market::normalized(&job.configured).as_deref()!=Some(&job.configured)
                || chrono::DateTime::parse_from_rfc3339(&job.started_at).is_err() || job.started_at.len()>48
                || !ids.insert(job.id.clone()) || !products.insert(product.to_owned()) {
                return Err(invalid("Invalid saved queue identity"));
            }
            // A real receipt wins, including one deliberately hidden from history.
            // An unverifiable receipt is never an invitation to start over.
            let kind=job.selection["kind"].as_str().unwrap_or("install");
            if !durable_receipt(dir,owner,&job.id,kind)? {remaining.push(job);}
        }
        let mut history=VecDeque::new();
        for entry in terminal {
            if !entry.valid() || !ids.insert(entry.id.clone()) {return Err(invalid("Invalid saved install history"));}
            if !durable_receipt(dir,owner,&entry.id,&entry.kind)? {history.push_back(entry);}
        }
        Ok((remaining,history))
    }

    fn save(&self,jobs:Vec<Saved>,terminal:&VecDeque<Terminal>)->io::Result<()> {
        let bytes=serde_json::to_vec(&Disk{schema:1,jobs,terminal:terminal.iter().cloned().collect()}).map_err(io::Error::other)?;
        if bytes.len() as u64>LIMIT {return Err(invalid("Saved install queue is too large"));}
        let mut temp=tempfile::NamedTempFile::new_in(beneath(&self.dir))?;
        temp.write_all(&bytes)?;temp.as_file().sync_all()?;
        temp.persist(beneath(&self.dir).join(FILE)).map_err(|e|e.error)?;
        self.dir.sync_all()
    }
}

#[derive(Default)]
pub(crate) struct Waiting {
    jobs: VecDeque<Request>,
    dispatched: Option<Request>,
    checkpoint_refresh: Vec<(String,Option<&'static str>)>,
    terminal: VecDeque<Terminal>,
    journal: Option<Journal>,
    unavailable: bool,
    handoff_needs_action: bool,
}

impl Waiting {
    pub(crate) fn restore(profile:&Path)->Self {
        let restored=(||->io::Result<Self>{
            let owner=fs::metadata("/proc/self")?.uid();
            let dir=match profile_directory(profile,owner){Ok(dir)=>dir,Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(Self::default()),Err(e)=>return Err(e)};
            match fs::symlink_metadata(beneath(&dir).join(FILE)) {
                Ok(_)=>(),Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(Self::default()),Err(e)=>return Err(e),
            }
            let journal=Journal::lock(dir,owner)?;
            let (jobs,terminal)=Journal::load(&journal.dir,owner)?;
            let jobs=jobs.into_iter().map(|saved|Request{saved,ready:false,checkpoint:None}).collect();
            Ok(Self{jobs,terminal,journal:Some(journal),..Self::default()})
        })();
        restored.unwrap_or_else(|error|{
            eprintln!("[nexus-install-queue] {error}");Self{unavailable:true,..Self::default()}
        })
    }

    pub(crate) fn attach(&mut self,profile:&Path)->io::Result<()> {
        if self.unavailable {return Err(invalid("The saved install queue could not be opened"));}
        if self.journal.is_none() {
            let owner=fs::metadata("/proc/self")?.uid();
            let journal=Journal::lock(profile_directory(profile,owner)?,owner)?;
            // A checkpoint can already be queued without a journal. Opening
            // the journal for the first new install must keep that live request.
            let (restored,terminal)=Journal::load(&journal.dir,journal.owner)?;
            self.jobs.extend(restored.into_iter().map(|saved|Request{saved,ready:false,checkpoint:None}));
            self.terminal=terminal;
            self.journal=Some(journal);
        }
        Ok(())
    }

    pub(crate) fn unavailable(&self)->bool {self.unavailable}

    pub(crate) fn has_ready_work(&self)->bool {
        self.unavailable || self.handoff_needs_action || self.dispatched.is_some() || self.jobs.iter().any(|job|job.ready)
    }

    // No queue jump: only the first ready update may take a paused standalone
    // base transfer's slot, and only with the same captured Store context.
    pub(crate) fn paused_update_head(&self, active: &Queue, configured: &str, auth: &Value) -> Option<(&str,&Value)> {
        let owner = account_key(Self::account(auth)?);
        if self.unavailable || !active.paused_for_handoff() { return None; }
        let old = self.dispatched.as_ref()?;
        let next = self.jobs.iter().find(|job| job.ready)?;
        if old.saved.id != active.id || next.checkpoint.is_some()
            || [old,next].iter().any(|job| job.saved.configured != configured || job.saved.account_key != owner) { return None; }
        if let Some(recovered) = &old.checkpoint {
            // The resumed job may have rebound its original receipt. Park
            // must read that current receipt again and rule out bundled DLC.
            if recovered.row["kind"] != "install" || recovered.row["destination"] != active.row()["destination"]
                || super::effective_market(configured).as_deref() != old.saved.selection["selectionMarket"].as_str() { return None; }
        } else {
            let Work::Base(base) = old.saved.work(configured)? else {return None;};
            if base.parent.is_some() || !base.addons.is_empty() || super::effective_market(configured).as_deref() != Some(base.market) {return None;}
        }
        match next.saved.work(configured)? { Work::Update(target) => Some((&next.saved.id,target)), _ => None }
    }

    /// If the promised handoff cannot be verified or admitted, do not release
    /// other queued writers as a side effect. They keep existing manual Resume.
    pub(crate) fn hold_after_failed_handoff(&mut self) {
        self.handoff_needs_action = true;
        self.jobs.retain_mut(|job| {
            if job.checkpoint.is_some() {
                self.checkpoint_refresh.push((job.saved.id.clone(),None));
                false
            } else {
                job.ready = false;
                true
            }
        });
    }

    fn save(&self,exclude:Option<&str>,extra:Option<&Saved>)->io::Result<()> {
        self.save_with_history(exclude,extra,&self.terminal)
    }

    fn save_with_history(&self,exclude:Option<&str>,extra:Option<&Saved>,terminal:&VecDeque<Terminal>)->io::Result<()> {
        if let Some(journal)=&self.journal {
            let jobs=self.dispatched.iter().chain(self.jobs.iter()).filter_map(Request::persisted).chain(extra)
                .filter(|job|exclude!=Some(job.id.as_str())).cloned().collect();
            journal.save(jobs,terminal)?;
        }
        Ok(())
    }

    pub(crate) fn finish_worker(&mut self, result: Option<&Value>) {
        let Some(completed)=self.dispatched.take().filter(|r|r.checkpoint.is_none()) else {return;};
        let finished=(||->io::Result<()> {
            let outcome=match result.and_then(|row|row["status"].as_str()) {
                Some("failed")=>Some(Finish::FailedBeforeReceipt),
                Some("cancelled")=>Some(Finish::CancelledBeforeReceipt),
                _=>None,
            };
            if let Some(outcome)=outcome {
                let entry=Terminal::new(&completed.saved,outcome);
                let exists=match &self.journal {
                    Some(journal)=>durable_receipt(&journal.dir,journal.owner,&entry.id,&entry.kind)?,
                    None=>false,
                };
                if !exists {return self.finish(entry);}
            }
            self.save(Some(&completed.saved.id),None)
        })();
        if let Err(error)=finished {
            eprintln!("[nexus-install-queue] could not finish saved entry: {error}");
            self.unavailable=true;
        }
    }

    pub(crate) fn resume(&mut self,id:&str,configured:&str,auth:&Value)->io::Result<bool> {
        let Some(index)=self.jobs.iter().position(|job|job.saved.id==id) else {return Ok(false);};
        let job=&self.jobs[index];
        if job.checkpoint.is_some() {return Ok(false);}
        if self.unavailable || job.ready {return Err(invalid("This waiting installation cannot be resumed now"));}
        if job.saved.configured!=configured || Self::account(auth).is_none_or(|owner|account_key(owner)!=job.saved.account_key) {
            return Err(invalid("Sign in to the original Store account and select the original market before resuming."));
        }
        if job.saved.work(configured).is_none() {return Err(invalid("The saved package selection is no longer valid"));}
        let mut job=self.jobs.remove(index).unwrap();job.ready=true;self.jobs.push_back(job);self.handoff_needs_action=false;
        Ok(true)
    }

    pub(crate) fn account(auth: &Value) -> Option<&str> {
        if auth["stored"] != true || auth["running"] == true { return None; }
        auth["username"].as_str().filter(|owner|!owner.is_empty() && owner.len()<=512 && !owner.chars().any(char::is_control))
    }

    pub(crate) fn enqueue(&mut self, selection: Selection<'_>, configured: &str, account: &str,
                          active: Option<&Queue>, rows: &[Value]) -> io::Result<Value> {
        let product=selection.offer;
        self.check_slot(product,active,rows)?;
        let id=new_id(product)?;
        let addons=selection.addons.iter().map(|addon|addon.json()).collect::<Vec<_>>();
        let request=json!({"productId":product,"selectedContentId":selection.content,"selectionMarket":selection.market,
            "libraryId":selection.library,"selectedAddons":addons});
        self.append(id,configured,account,request)
    }

    pub(crate) fn enqueue_update(&mut self, profile:&Path, game:&str, configured:&str, account:&str,
                                  active:Option<&Queue>, rows:&[Value])->io::Result<Value> {
        self.enqueue_bound_update(profile,game,configured,account,active,rows,None)
    }

    pub(crate) fn enqueue_bound_update(&mut self,profile:&Path,game:&str,configured:&str,account:&str,
                                       active:Option<&Queue>,rows:&[Value],verified:Option<(&str,&str,&str)>)->io::Result<Value>{
        let market=super::effective_market(configured).ok_or_else(||invalid("Choose a Store market before updating"))?;
        let id=new_id("update")?;
        let binding=installed_update::capture_target(profile,game,&id,verified)?;
        let product=binding["productId"].as_str().ok_or_else(||invalid("No Store product for this update"))?;
        self.check_slot(product,active,rows)?;
        let request=json!({"kind":"update","productId":product,"selectionMarket":market,"target":binding});
        self.append(id,configured,account,request)
    }

    pub(crate) fn enqueue_content(&mut self,profile:&Path,parent:&str,product:&str,configured:&str,account:&str,
                                   verified:Option<(&str,&str)>,active:Option<&Queue>,rows:&[Value])->io::Result<Value> {
        if !super::product_id(product) || !crate::game_shortcuts::valid_id(parent) {return Err(invalid("Choose an installed game and add-on"));}
        self.check_slot(product,active,rows)?;
        let market=super::effective_market(configured).ok_or_else(||invalid("Choose a Store market before installing content"))?;
        let (key,imported)=crate::core_game_content::queued_target(profile,parent)?;
        if (!imported&&verified.is_none()) || verified.is_some_and(|(expected,content)|expected!=key || !super::content_id(content)) {
            return Err(invalid("Open Manage content again to verify this game and add-on package."));
        }
        let request=json!({"kind":"content","productId":product,"selectionMarket":market,"gameId":parent,
            "targetKey":key,"contentId":verified.map(|(_,content)|content)});
        self.append(new_id(product)?,configured,account,request)
    }

    pub(crate) fn enqueue_checkpoint(&mut self,profile:&Path,id:&str,configured:&str,account:&str,
                                     active:Option<&Queue>,rows:&[Value])->io::Result<()> {
        let (row,stamp,market)=Queue::checkpoint(profile,id)?;
        if super::effective_market(configured).as_deref()!=Some(market.as_str()) {
            return Err(invalid("Select the saved download's Store market before resuming"));
        }
        let product=row["productId"].as_str().filter(|id|super::product_id(id)).ok_or_else(||invalid("Invalid Store product"))?;
        self.check_slot_except(product,active,rows,Some(id))?;
        let saved=Saved{id:id.into(),account_key:account_key(account),configured:configured.into(),
            selection:json!({"productId":product,"selectionMarket":market}),started_at:chrono::Utc::now().to_rfc3339()};
        // The receipt itself is durable. This authorization to resume is not.
        self.jobs.push_back(Request{saved,ready:true,checkpoint:Some(Checkpoint{row,stamp})});
        self.handoff_needs_action=false;
        Ok(())
    }

    fn check_slot(&self, product:&str, active:Option<&Queue>, rows:&[Value])->io::Result<()> {
        self.check_slot_except(product,active,rows,None)
    }
    fn check_slot_except(&self,product:&str,active:Option<&Queue>,rows:&[Value],except:Option<&str>)->io::Result<()> {
        if self.unavailable {return Err(invalid("The saved install queue could not be opened"));}
        if (self.jobs.len()+usize::from(self.dispatched.is_some())).max(rows.iter().filter(|row| except!=row["id"].as_str() || except.is_none()).filter(|row|matches!(row["status"].as_str(),Some("queued"|"paused"|"running"))).count()) >= MAX_ACTIVE {
            return Err(io::Error::new(io::ErrorKind::WouldBlock,"The install queue is full"));
        }
        if self.jobs.iter().any(|job|job.saved.selection["productId"]==product)
            || active.is_some_and(|job|job.product_conflicts(product))
            || rows.iter().any(|row| (except.is_none() || except!=row["id"].as_str()) && row["productId"]==product
                && matches!(row["status"].as_str(),Some("queued"|"paused"|"running"))) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists,"This game is already in the install queue"));
        }
        Ok(())
    }

    fn append(&mut self,id:String,configured:&str,account:&str,request:Value)->io::Result<Value> {
        let saved=Saved{id,account_key:account_key(account),configured:configured.into(),selection:request,started_at:chrono::Utc::now().to_rfc3339()};
        self.save(None,Some(&saved))?;
        let row=row(&saved,true);
        self.jobs.push_back(Request{saved,ready:true,checkpoint:None});
        self.handoff_needs_action=false;
        Ok(row)
    }

    pub(crate) fn cancel_queued_checkpoint(&mut self,id:&str)->io::Result<bool> {
        if !self.jobs.iter().any(|request|request.saved.id==id && request.checkpoint.is_some()) {return Ok(false);}
        self.cancel(id)
    }

    pub(crate) fn cancel(&mut self, id: &str) -> io::Result<bool> {
        let Some(index)=self.jobs.iter().position(|job|job.saved.id==id) else {return Ok(false);};
        if self.jobs[index].checkpoint.is_some() {
            self.jobs.remove(index);
            self.checkpoint_refresh.push((id.into(),None));
            return Ok(true);
        }
        if self.unavailable { return Err(invalid("The saved install queue could not be opened")); }
        let entry=Terminal::new(&self.jobs[index].saved,Finish::CancelledBeforeStart);
        self.finish(entry)?;
        self.jobs.remove(index);
        Ok(true)
    }

    fn finish(&mut self, entry: Terminal) -> io::Result<()> {
        if !entry.valid() {return Err(invalid("Invalid queue history result"));}
        let mut next=self.terminal.clone();
        let id=entry.id.clone();
        next.push_back(entry);
        if next.len()>MAX_HISTORY {next.pop_front();}
        self.save_with_history(Some(&id),None,&next)?;
        self.terminal=next;
        Ok(())
    }

    /// Replace a retired overlay with current disk state, never its stale saved copy.
    pub(crate) fn refresh_checkpoints(&mut self, profile:&Path, rows:&mut Vec<Value>)->io::Result<()> {
        if self.checkpoint_refresh.is_empty() {return Ok(());}
        let fresh=crate::core::snapshot(profile)?;
        let persisted=fresh["downloads"].as_array().ok_or_else(||invalid("Invalid install queue"))?;
        for (id,error) in self.checkpoint_refresh.drain(..) {
            rows.retain(|row|row["id"]!=id);
            if let Some(mut row)=persisted.iter().find(|row|row["id"]==id).cloned() {
                if let Some(error)=error.filter(|_|row["status"]=="paused") {row["error"]=error.into();}
                rows.push(row);
            }
        }
        Ok(())
    }

    pub(crate) fn project(&self, rows: &mut Vec<Value>) {
        rows.retain(|row|row["waiting"]!=true && row["preTransferHistory"]!=true);
        // The renderer reverses newest-first queued rows to show FIFO order.
        for request in self.jobs.iter().rev() {
            if request.checkpoint.is_some() {rows.retain(|row|row["id"]!=request.saved.id);}
            rows.push(request.view());
        }
        for entry in self.terminal.iter().rev() {
            if !rows.iter().any(|current|current["id"]==entry.id) {rows.push(entry.view());}
        }
    }

    pub(crate) fn dismiss(&mut self, target: Option<&str>) -> io::Result<usize> {
        let mut next=self.terminal.clone();
        next.retain(|entry|target.is_some_and(|id|entry.id!=id));
        let count=self.terminal.len()-next.len();
        if count>0 {
            if self.unavailable {return Err(invalid("The saved install queue could not be opened"));}
            self.save_with_history(None,None,&next)?;
            self.terminal=next;
        }
        Ok(count)
    }

    pub(crate) fn pump(&mut self, profile: &Path, configured: &str, auth: &Value) -> (Option<Queue>, bool) {
        self.pump_selected(profile,configured,auth,None)
    }

    pub(crate) fn pump_parked(&mut self, profile: &Path, configured: &str, auth: &Value, id: &str) -> (Option<Queue>, bool) {
        let (worker, _) = self.pump_selected(profile,configured,auth,Some(id));
        if worker.is_none() { self.hold_after_failed_handoff(); }
        (worker,true)
    }

    fn pump_selected(&mut self, profile: &Path, configured: &str, auth: &Value, expected: Option<&str>) -> (Option<Queue>, bool) {
        let account=Self::account(auth);
        self.admit_when(configured,account,expected,|_,_|true,|job,work|{
            let owner=account.ok_or_else(||invalid("Sign in before starting the queued installation"))?;
            match work {
                Work::Base(selection)=>Queue::start(profile,configured,selection,job.id.clone(),owner.into(),row(job,true)),
                Work::Update(binding)=>Queue::start_queued_update(profile,configured,binding,owner),
                Work::Content{parent,product,key,content}=>Queue::start_bound_content(profile,configured,parent,product,&job.id,key,owner,content,None),
                Work::Checkpoint(expected)=>{
                    let (_,current,market)=Queue::checkpoint(profile,&job.id)?;
                    if current!=expected || job.selection["selectionMarket"]!=market {
                        return Err(invalid("The saved installation checkpoint changed"));
                    }
                    Queue::recover(profile,configured,&job.id,owner)
                },
            }
        })
    }

    pub(crate) fn pump_during_play(&mut self,profile:&Path,configured:&str,auth:&Value,games:&Value,running:&str,transfer:crate::core_install::PlayTransfer)->(Option<Queue>,bool) {
        if running.is_empty(){return (None,false);}
        self.admit_when(configured,Self::account(auth),None,
            |job,work|play_allows(profile,games,running,job,work,&transfer).unwrap_or(false),
            |job,work|{
                let loan=transfer.duplicate()?;
                match work {
                    Work::Base(selection)=>Queue::start_during_play(profile,configured,selection,job.id.clone(),transfer.account.clone(),row(job,true),loan),
                    Work::Update(binding)=>Queue::start_queued_update_during_play(profile,configured,binding,&transfer.account,loan),
                    Work::Content{parent,product,key,content}=>Queue::start_bound_content(profile,configured,parent,product,&job.id,key,&transfer.account,content,Some(loan)),
                    Work::Checkpoint(_)=>Err(invalid("This saved transfer must wait for the game to exit")),
                }
            })
    }
    #[cfg(test)]
    fn admit<T>(&mut self, configured:&str, account:Option<&str>, start:impl FnMut(&Saved,Work<'_>)->io::Result<T>)->(Option<T>,bool) {
        self.admit_when(configured,account,None,|_,_|true,start)
    }
    fn admit_when<T>(&mut self, configured: &str, account: Option<&str>, expected:Option<&str>, allowed:impl Fn(&Saved,&Work<'_>)->bool, mut start: impl FnMut(&Saved,Work<'_>)->io::Result<T>) -> (Option<T>,bool) {
        if self.unavailable || self.dispatched.is_some() {return (None,false);}
        let key=account.map(account_key);
        let mut changed=false;
        while let Some(index)=self.jobs.iter().position(|job|job.ready) {
            if expected.is_some_and(|id| id != self.jobs[index].saved.id || self.jobs[index].checkpoint.is_some()
                || !matches!(self.jobs[index].saved.work(configured),Some(Work::Update(_)))) { break; }
            // A conflict at the head must wait, not fail or let a later job
            // overtake it. Revalidate exact paths again in the actual worker.
            let request=&self.jobs[index];
            let work=request.checkpoint.as_ref().map(|cp|Work::Checkpoint(cp.stamp.as_str())).or_else(||request.saved.work(configured));
            if request.saved.configured==configured && key.as_ref()==Some(&request.saved.account_key)
                && work.as_ref().is_some_and(|work|!allowed(&request.saved,work)) {
                break;
            }
            changed=true;
            let request=self.jobs.remove(index).unwrap();
            let job=&request.saved;
            let work=request.checkpoint.as_ref().map(|cp|Work::Checkpoint(cp.stamp.as_str())).or_else(||job.work(configured));
            let outcome=if job.configured!=configured || request.checkpoint.is_some() && super::effective_market(configured).as_deref()!=job.selection["selectionMarket"].as_str() || key.as_ref()!=Some(&job.account_key) {
                Finish::ContextChanged
            } else if let Some(work)=work {
                match start(job,work) {
                    Ok(worker)=>{self.dispatched=Some(request);return (Some(worker),true);}
                    Err(_)=>Finish::WorkerUnavailable,
                }
            } else {Finish::SelectionChanged};
            if request.checkpoint.is_some() {
                let message=match outcome {
                    Finish::WorkerUnavailable=>"The saved checkpoint could not be resumed. Existing files were kept.",
                    _=>outcome.message(),
                };
                self.checkpoint_refresh.push((job.id.clone(),Some(message)));
                continue;
            }
            if let Err(error)=self.finish(Terminal::new(job,outcome)) {
                eprintln!("[nexus-install-queue] could not update saved queue: {error}");
                self.jobs.insert(index,Request{ready:false,..request});
                self.unavailable=true;break;
            }
            if expected.is_some() { break; }
        }
        (None,changed)
    }
}

fn play_allows(profile:&Path,games:&Value,running:&str,job:&Saved,work:&Work<'_>,transfer:&crate::core_install::PlayTransfer)->io::Result<bool> {
    let uid=std::fs::metadata("/proc/self")?.uid();
    match work {
        Work::Base(selection) if selection.parent.is_none()=>{
            let library=if selection.library=="default" {profile.join("Games")}else{
                crate::core_game_libraries::selected(profile,&transfer.lease,uid,selection.library,false)?.path
            };
            transfer.protected.check_library_target(&library)?;
            for addon in &selection.addons {transfer.check_path(&library.join(format!("{}-{}",job.id,addon.product)))?;}
        }
        Work::Update(binding)=>{
            if binding["gameId"]==running {return Ok(false);}
            let path=Path::new(binding["destination"].as_str().ok_or_else(||invalid("Missing update folder"))?);
            transfer.check_path(path)?;
            if installed_update::requires_recovery(path)? {return Ok(false);}
        }
        Work::Content{parent,product,..}=>{
            if *parent==running {return Ok(false);}
            let game=games.as_array().into_iter().flatten().find(|row|row["id"]==*parent)
                .ok_or_else(||invalid("Missing add-on parent"))?;
            transfer.check_path(Path::new(game["path"].as_str().ok_or_else(||invalid("Missing add-on parent folder"))?))?;
            if game["origin"]=="import" {
                for path in crate::core_import_content::queued_play_paths(profile,parent,&job.id,product)? {transfer.check_path(&path)?;}
            } else {
                let (saved,_)=crate::core_install_state::parent_game(&transfer.lease,uid,parent)?;
                let library=crate::core_game_libraries::recorded(profile,&transfer.lease,uid,&saved["library"])?;
                transfer.check_path(&library.path.join(&job.id))?;
            }
        }
        _=>return Ok(false),
    }
    Ok(true)
}

fn new_id(prefix:&str)->io::Result<String> {
    let mut nonce=[0;16];File::open("/dev/urandom")?.read_exact(&mut nonce)?;
    Ok(format!("{prefix}-{:032x}",u128::from_be_bytes(nonce)))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn add(queue:&mut Waiting, product:&str, account:&str) -> io::Result<Value> {
        let args=[json!({"productId":product,"selectionMarket":"CZ","selectedContentId":"12345678-1234-abcd-9876-123456789abc"})];
        queue.enqueue(Selection::parse(&args,"CZ").unwrap(),"CZ",account,None,&[])
    }

    #[test]
    fn waiting_installs_are_fifo_cancel_only_exact_id_and_reject_duplicates() {
        let mut queue=Waiting::default();
        let first=add(&mut queue,"AAA000000001","same").unwrap();
        let second=add(&mut queue,"AAA000000002","same").unwrap();
        let third=add(&mut queue,"AAA000000003","same").unwrap();
        assert!(add(&mut queue,"AAA000000001","same").is_err());
        assert!(!queue.cancel("other-id").unwrap());
        assert!(queue.cancel(second["id"].as_str().unwrap()).unwrap());
        let mut rows=Vec::new();queue.project(&mut rows);
        assert_eq!(rows[2]["status"],"cancelled");
        assert_eq!(rows[2]["destination"],Value::Null);
        let mut started=Vec::new();
        let mut start=|job:&Saved,_:Work<'_>|{started.push(job.id.clone());Ok(())};
        assert_eq!(queue.admit("CZ",Some("same"),&mut start),(Some(()),true));
        queue.finish_worker(None);
        assert_eq!(queue.admit("CZ",Some("same"),&mut start),(Some(()),true));
        queue.finish_worker(None);
        assert_eq!(queue.admit("CZ",Some("same"),&mut start),(None,false));
        assert_eq!(started,vec![first["id"].as_str().unwrap(),third["id"].as_str().unwrap()]);
        queue.dismiss(second["id"].as_str()).unwrap();rows.clear();queue.project(&mut rows);assert!(rows.is_empty());
    }

    #[test]
    fn waiting_update_uses_the_same_slot_and_fifo_as_other_installs() {
        let mut queue=Waiting::default();
        let fixture=tempfile::tempdir().unwrap();
        let profile=fixture.path();
        let target_path=profile.join("game");
        std::fs::create_dir(&target_path).unwrap();
        let transfer=|protected|crate::core_install::PlayTransfer{lease:File::open(profile).unwrap(),account:"inert".into(),
            protected:crate::core_install::PlayPaths::capture(vec![protected]).unwrap()};
        let active=transfer(target_path.clone());
        let other=transfer(profile.join("different-game"));
        let bundle=[json!({"productId":"AAA000000001","selectionMarket":"CZ","selectedContentId":"12345678-1234-abcd-9876-123456789abc",
            "selectedAddons":[{"productId":"AAA000000004","contentId":"22345678-1234-abcd-9876-123456789abc"}]})];
        let first=queue.enqueue(Selection::parse(&bundle,"CZ").unwrap(),"CZ","inert",None,&[]).unwrap();
        let id="update-1234567890abcdef1234567890abcdef";
        let target=json!({"schema":1,"id":id,"gameId":"inert","baseProductId":"AAA000000002","productId":"AAA000000002",
            "title":"Inert","destination":target_path,"device":"11","inode":"22","packageName":"Fixture.Package","status":"pending"});
        queue.append(id.into(),"CZ","inert",json!({"kind":"update","productId":"AAA000000002","selectionMarket":"CZ","target":target})).unwrap();
        let third=add(&mut queue,"AAA000000003","inert").unwrap();
        assert!(add(&mut queue,"AAA000000002","inert").is_err());
        let games=json!([]);
        let allowed=|job:&Saved,work:&Work<'_>|play_allows(profile,&games,"inert",job,work,&active).unwrap_or(false);
        assert_eq!(queue.admit_when("CZ",Some("inert"),None,allowed,|job,work|{
            assert_eq!(job.id,first["id"]);assert!(matches!(work,Work::Base(s) if s.addons.len()==1));Ok(())
        }),(Some(()),true));
        assert_eq!(queue.admit::<()>("CZ",Some("inert"),|_,_|panic!("An active worker owns the slot")),(None,false));
        queue.finish_worker(None);
        assert_eq!(queue.admit_when::<()>("CZ",Some("inert"),None,allowed,|_,_|panic!("An overlapping update must not dispatch or be overtaken")),(None,false));
        let marker=target_path.join(".nexus-update-incomplete-v1");
        std::fs::write(&marker,b"{}").unwrap();
        assert_eq!(queue.admit_when::<()>("CZ",Some("inert"),None,
            |job,work|play_allows(profile,&games,"different",job,work,&other).unwrap_or(false),
            |_,_|panic!("Interrupted backend work must wait even with a disjoint game")),(None,false));
        std::fs::remove_file(marker).unwrap();
        assert_eq!(queue.admit_when("CZ",Some("inert"),None,
            |job,work|play_allows(profile,&games,"different",job,work,&other).unwrap_or(false),
            |job,work|{assert_eq!(job.id,id);assert!(matches!(work,Work::Update(_)));Ok(())}),(Some(()),true));
        queue.finish_worker(None);
        assert_eq!(queue.admit("CZ",Some("inert"),|job,_|{assert_eq!(job.id,third["id"]);Ok(())}),(Some(()),true));
    }

    #[test]
    fn paused_handoff_admits_only_the_captured_head() {
        let mut queue=Waiting::default();
        let id="update-1234567890abcdef1234567890abcdef";
        let binding=json!({"schema":1,"id":id,"gameId":"fixture","baseProductId":"AAA000000001","productId":"AAA000000001",
            "title":"Inert","destination":"/fixture/game","device":"11","inode":"22","packageName":"Fixture.Package","status":"pending"});
        queue.append(id.into(),"CZ","inert",json!({"kind":"update","productId":"AAA000000001","selectionMarket":"CZ","target":binding})).unwrap();
        let last=add(&mut queue,"AAA000000002","inert").unwrap();
        assert_eq!(queue.admit_when::<()>("CZ",Some("inert"),Some("changed"),|_,_|true,|_,_|panic!("a different entry may not take the handoff")),(None,false));
        assert_eq!(queue.admit_when::<()>("CZ",Some("inert"),Some(id),|_,_|true,|job,_|{
            assert_eq!(job.id,id);
            Err(invalid("fixture: update target changed"))
        }),(None,true));
        queue.hold_after_failed_handoff();
        assert!(queue.has_ready_work(), "auto-update must not overtake a failed handoff");
        assert_eq!(queue.admit::<()>("CZ",Some("inert"),|_,_|panic!("another install must wait for an explicit action")),(None,false));
        let mut rows=Vec::new();queue.project(&mut rows);
        assert!(rows.iter().any(|row|row["id"]==last["id"] && row["status"]=="paused"));
        assert!(queue.resume(last["id"].as_str().unwrap(),"CZ",&json!({"stored":true,"username":"inert"})).unwrap());
        assert_eq!(queue.admit("CZ",Some("inert"),|job,_|{assert_eq!(job.id,last["id"]);Ok(())}),(Some(()),true));
    }

    #[test]
    fn queued_checkpoint_keeps_the_same_receipt_and_shares_the_worker_slot() {
        use std::os::unix::fs::DirBuilderExt;
        let slot=tempfile::Builder::new().prefix("checkpoint-fifo-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=slot.path().join("service");let id="AAA000000002-checkpoint";
        let stage=profile.join("Games").join(id);
        for path in [&profile,&profile.join("Games"),&stage] {fs::DirBuilder::new().mode(0o700).create(path).unwrap();}
        let uid=fs::metadata("/proc/self").unwrap().uid();let lease=profile_directory(&profile,uid).unwrap();lease.try_lock().unwrap();
        crate::core_install_state::Receipt::begin(&lease,uid,id,"AAA000000002","AAA000000002","12345678-1234-abcd-9876-123456789abc","CZ","Test checkpoint").unwrap();
        let partial=stage.join(".nexus-streaming-v1.jsonl");fs::write(&partial,b"only a readiness marker, never passed to SDK").unwrap();
        let receipt_path=profile.join(format!("rust-install-{id}.json"));let receipt=fs::read(&receipt_path).unwrap();let bytes=fs::read(&partial).unwrap();
        let (paused,_,_)=Queue::checkpoint(&profile,id).unwrap();
        let mut queue=Waiting::restore(&profile);
        queue.enqueue_checkpoint(&profile,id,"CZ","inert",None,std::slice::from_ref(&paused)).unwrap();
        assert!(!profile.join(FILE).exists());
        queue.attach(&profile).unwrap();
        assert!(queue.cancel_queued_checkpoint(id).unwrap(),"Opening the first queue journal must not drop an existing resume");
        queue.refresh_checkpoints(&profile,&mut vec![paused.clone()]).unwrap();
        let first=add(&mut queue,"AAA000000001","inert").unwrap();
        assert_eq!(queue.admit("CZ",Some("inert"),|job,_|{assert_eq!(job.id,first["id"]);Ok(())}),(Some(()),true));
        let journal=fs::read(profile.join(FILE)).unwrap();
        assert!(queue.enqueue_checkpoint(&profile,id,"US","inert",None,std::slice::from_ref(&paused)).is_err());
        queue.enqueue_checkpoint(&profile,id,"CZ","inert",None,std::slice::from_ref(&paused)).unwrap();
        assert_eq!(fs::read(profile.join(FILE)).unwrap(),journal);
        assert!(queue.enqueue_checkpoint(&profile,id,"CZ","inert",None,std::slice::from_ref(&paused)).is_err());
        let mut rows=vec![paused.clone()];queue.project(&mut rows);assert_eq!(rows.iter().filter(|r|r["id"]==id).count(),1);
        assert_eq!(rows[0]["status"],"queued");assert_eq!(rows[0]["queuedRecovery"],true);assert_eq!(rows[0]["destination"],paused["destination"]);
        assert_eq!(queue.admit::<()>("CZ",Some("inert"),|_,_|panic!("The first worker still owns the slot")),(None,false));
        assert!(!queue.cancel_queued_checkpoint("other").unwrap());assert!(queue.cancel_queued_checkpoint(id).unwrap());
        queue.refresh_checkpoints(&profile,&mut rows).unwrap();queue.project(&mut rows);
        assert_eq!(rows[0],paused);assert_eq!(fs::read(&receipt_path).unwrap(),receipt);assert_eq!(fs::read(&partial).unwrap(),bytes);
        queue.enqueue_checkpoint(&profile,id,"CZ","inert",None,std::slice::from_ref(&paused)).unwrap();
        let later=add(&mut queue,"AAA000000003","inert").unwrap();queue.finish_worker(None);
        assert_eq!(queue.admit("CZ",Some("inert"),|job,work|{assert_eq!(job.id,id);assert!(matches!(work,Work::Checkpoint(_)));Ok(())}),(Some(()),true));
        assert!(!queue.cancel_queued_checkpoint(id).unwrap(),"A queued-only cancel must not cancel a running worker");
        queue.finish_worker(None);
        assert_eq!(queue.admit("CZ",Some("inert"),|job,_|{assert_eq!(job.id,later["id"]);Ok(())}),(Some(()),true));queue.finish_worker(None);
        queue.enqueue_checkpoint(&profile,id,"CZ","inert",None,std::slice::from_ref(&paused)).unwrap();
        drop(queue);drop(lease);
        let mut queue=Waiting::restore(&profile);assert_eq!(queue.admit::<()>("CZ",Some("inert"),|_,_|panic!("Restart must not replay a resume")),(None,false));
        queue.enqueue_checkpoint(&profile,id,"CZ","inert",None,std::slice::from_ref(&paused)).unwrap();
        let mut replacement=tempfile::NamedTempFile::new_in(&profile).unwrap();replacement.write_all(&receipt).unwrap();replacement.persist(&receipt_path).unwrap();
        let auth=json!({"stored":true,"username":"inert"});let (worker,changed)=queue.pump(&profile,"CZ",&auth);
        assert!(worker.is_none()&&changed,"A replaced receipt must be refused before starting the SDK");
        queue.refresh_checkpoints(&profile,&mut rows).unwrap();queue.project(&mut rows);
        assert_eq!(rows[0]["status"],"paused");assert!(rows[0]["error"].as_str().unwrap().contains("Existing files were kept"));
        assert_eq!(fs::read(&receipt_path).unwrap(),receipt);assert_eq!(fs::read(&partial).unwrap(),bytes);
        eprintln!("[queued-checkpoint] shared-single-slot=true existing-receipt-kept=true cancel-is-scoped=true restart-no-replay=true replaced-receipt-refused=true");
    }

    #[test]
    fn history_before_transfer_survives_reopen_dismiss_and_clear() {
        use std::os::unix::fs::DirBuilderExt;
        let slot=tempfile::Builder::new().prefix("waiting-history-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=slot.path().join("service");fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let save=slot.path().join("inert.sav");fs::write(&save,b"inert bytes, keep unchanged").unwrap();
        let mut queue=Waiting::restore(&profile);queue.attach(&profile).unwrap();
        let cancelled=add(&mut queue,"AAA000000001","private user").unwrap();
        let cancelled=cancelled["id"].as_str().unwrap();
        assert!(queue.cancel(cancelled).unwrap());
        let failed=add(&mut queue,"AAA000000002","private user").unwrap();
        let failed=failed["id"].as_str().unwrap();
        assert_eq!(queue.admit::<()>("CZ",Some("private user"),|_,_|Err(invalid("Inert pre-spawn failure"))),(None,true));
        let owned=add(&mut queue,"AAA000000003","private user").unwrap();
        let owned=owned["id"].as_str().unwrap();
        assert_eq!(queue.admit("CZ",Some("private user"),|_,_|Ok(())),(Some(()),true));
        queue.finish_worker(Some(&json!({"status":"failed","error":"private worker stderr"})));
        let journal:Value=serde_json::from_slice(&fs::read(profile.join(FILE)).unwrap()).unwrap();
        assert_eq!(journal["jobs"],json!([]));
        assert_eq!(journal["terminal"].as_array().unwrap().len(),3);
        assert!(!journal.to_string().contains("private"));
        let waiting=add(&mut queue,"AAA000000004","private user").unwrap();
        let waiting=waiting["id"].as_str().unwrap();
        drop(queue);
        let mut queue=Waiting::restore(&profile);let mut rows=Vec::new();queue.project(&mut rows);
        let find=|rows:&[Value],id:&str|rows.iter().find(|row|row["id"]==id).unwrap().clone();
        assert_eq!(find(&rows,cancelled)["status"],"cancelled");assert_eq!(find(&rows,failed)["status"],"failed");
        assert_eq!(find(&rows,owned)["status"],"failed");assert_eq!(find(&rows,waiting)["status"],"paused");
        assert_eq!(queue.dismiss(Some(waiting)).unwrap(),0);
        assert_eq!(queue.dismiss(Some(cancelled)).unwrap(),1);
        drop(queue);
        let mut queue=Waiting::restore(&profile);rows.clear();queue.project(&mut rows);
        assert!(rows.iter().all(|row|row["id"]!=cancelled));assert_eq!(find(&rows,owned)["status"],"failed");
        assert_eq!(queue.dismiss(None).unwrap(),2);
        drop(queue);
        let queue=Waiting::restore(&profile);rows.clear();queue.project(&mut rows);
        assert_eq!(rows.len(),1);assert_eq!(find(&rows,waiting)["status"],"paused");
        assert_eq!(fs::read(&save).unwrap(),b"inert bytes, keep unchanged");
        assert!(!profile.join("Games").exists());
        eprintln!("[waiting-history] cancel-and-both-failures-persist=true single-dismiss-and-clear-persist=true paused-kept=true no-game-files-created=true");
    }

    #[test]
    fn waiting_history_keeps_the_latest_thirty_terminal_entries() {
        let mut queue=Waiting::default();
        let mut first=None;
        for _ in 0..31 {
            let row=add(&mut queue,"AAA000000001","inert").unwrap();
            let id=row["id"].as_str().unwrap();
            first.get_or_insert_with(||id.to_owned());
            assert!(queue.cancel(id).unwrap());
        }
        let mut rows=vec![];queue.project(&mut rows);
        assert_eq!(rows.len(),30);
        assert!(rows.iter().all(|row|row["id"]!=first.as_deref().unwrap()));
    }

    #[test]
    fn waiting_install_restart_requires_resume_and_prefers_the_owned_receipt() {
        use std::os::unix::fs::DirBuilderExt;
        let slot=tempfile::Builder::new().prefix("waiting-restart-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=slot.path().join("service");fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let mut queue=Waiting::restore(&profile);
        assert!(!profile.join(FILE).exists() && !profile.join(LOCK).exists(),"Reading an unused queue creates nothing");
        queue.attach(&profile).unwrap();
        let first=add(&mut queue,"AAA000000001","owner-private").unwrap();
        let second=add(&mut queue,"AAA000000002","owner-private").unwrap();
        let first=first["id"].as_str().unwrap();let second=second["id"].as_str().unwrap();
        assert!(!fs::read_to_string(profile.join(FILE)).unwrap().contains("owner-private"));
        assert!(Waiting::restore(&profile).unavailable());
        drop(queue);
        let mut queue=Waiting::restore(&profile);
        let mut rows=vec![];queue.project(&mut rows);
        assert_eq!(rows.len(),2);assert!(rows.iter().all(|r|r["status"]=="paused" && r["canResumeRecovered"]==true && r["destination"].is_null()));
        assert_eq!(queue.admit::<()>("CZ",Some("owner-private"),|_,_|panic!("A restart must not dispatch an installation")),(None,false));
        assert!(queue.resume(first,"United States",&json!({"stored":true,"username":"owner-private"})).is_err());
        assert!(queue.resume(first,"CZ",&json!({"stored":true,"username":"different"})).is_err());
        assert!(queue.resume(first,"CZ",&json!({"stored":true,"username":"owner-private"})).unwrap());
        assert_eq!(queue.admit("CZ",Some("owner-private"),|job,_|{assert_eq!(job.id,first);Ok(())}),(Some(()),true));
        assert!(queue.cancel(second).unwrap());
        assert!(!profile.join("Games").exists());
        // A crash after a receipt has been published must not recreate the same download.
        fs::DirBuilder::new().mode(0o700).create(profile.join("Games")).unwrap();
        fs::DirBuilder::new().mode(0o700).create(profile.join("Games").join(first)).unwrap();
        let uid=fs::metadata("/proc/self").unwrap().uid();let dir=profile_directory(&profile,uid).unwrap();
        crate::core_install_state::Receipt::begin(&dir,uid,first,"AAA000000001","AAA000000001","12345678-1234-abcd-9876-123456789abc","CZ","Inert").unwrap();
        drop(queue);
        let mut queue=Waiting::restore(&profile);
        assert!(!queue.unavailable());rows.clear();queue.project(&mut rows);
        assert_eq!(rows.len(),1);assert_eq!(rows[0]["id"],second);assert_eq!(rows[0]["status"],"cancelled");
        let state=crate::core::snapshot(&profile).unwrap();
        assert_eq!(state["downloads"].as_array().unwrap().iter().filter(|row|row["id"]==first).count(),1);
        assert!(!queue.cancel(first).unwrap());
        assert!(profile.join("Games").join(first).is_dir());
        eprintln!("[waiting-restart] held-after-reopen=true manual-resume=true exact-owner=true cancel-persisted=true no-duplicate-existing-receipt=true");
    }

    #[test]
    fn waiting_installs_never_start_for_a_different_account_or_market() {
        let mut queue=Waiting::default();
        add(&mut queue,"AAA000000001","prior").unwrap();add(&mut queue,"AAA000000002","prior").unwrap();
        let result=queue.admit::<()>("CZ",Some("different"),|_,_|panic!("A changed account must not start a worker"));
        assert_eq!(result,(None,true));
        add(&mut queue,"AAA000000003","different").unwrap();
        assert_eq!(queue.admit::<()>("US",Some("different"),|_,_|panic!("A changed market must not start a worker")),(None,true));
        let mut rows=Vec::new();queue.project(&mut rows);
        assert!(rows.iter().all(|row|row["status"]=="failed" && row["destination"].is_null()));
    }
}
