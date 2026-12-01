//! Read Microsoft's offline-PC designation; retire incompatible local cache references.
use crate::{core::{invalid,profile_directory},core_account,core_entitlements};
use chrono::{DateTime,SecondsFormat,Utc};
use serde_json::{json,Value};
use std::{fs,io::{self,Read},os::unix::fs::MetadataExt,path::Path,sync::{Arc,atomic::{AtomicBool,Ordering}},thread::JoinHandle,time::{Duration,Instant}};

pub(crate) const READ:&str="offline-permissions";
pub(crate) const SET:&str="set-offline-permissions";
const CONFIRMATION_AGE:Duration=Duration::from_secs(120);
const LIMIT:usize=64*1024;

pub(crate) fn owner(auth:&Value)->Option<&str> {
    if auth["stored"]!=true || auth["running"]==true {return None;}
    auth["username"].as_str().filter(|name|!name.is_empty() && name.len()<=128 && !name.chars().any(char::is_control))
}

fn parse(bytes:&[u8],now:DateTime<Utc>)->io::Result<Value> {
    if bytes.len()>LIMIT {return Err(invalid("The offline-permission response exceeded its limit"));}
    let status:Value=serde_json::from_slice(bytes).map_err(|_|invalid("The backend returned an unreadable offline-permission status"))?;
    let enabled=status["enabled"].as_bool().filter(|_|status["schema"].as_u64()==Some(1))
        .ok_or_else(||invalid("The backend returned an unsupported offline-permission status"))?;
    let count=|key|status[key].as_u64().filter(|n|*n<=10_000);
    let next=status["nextChangeAt"].as_str().filter(|date|date.len()<=40)
        .and_then(|date|DateTime::parse_from_rfc3339(date).ok()).filter(|date|date.timestamp()>0)
        .map(|date|date.with_timezone(&Utc).to_rfc3339_opts(SecondsFormat::Millis,true));
    Ok(json!({"enabled":enabled,"launchSupported":false,"requestSuccess":status["requestSuccess"]==true,
        "remainingToggles":count("remainingToggles"),"maxToggles":count("maxToggles"),"periodDays":count("periodDays"),
        "nextChangeAt":next,"checkedAt":now.to_rfc3339_opts(SecondsFormat::Millis,true)}))
}

fn interrupted()->io::Error {io::Error::new(io::ErrorKind::Interrupted,"The offline-permission check was stopped")}
fn check(cancel:&AtomicBool)->io::Result<()> {
    if cancel.load(Ordering::Acquire) {Err(interrupted())} else {Ok(())}
}
fn query(cancel:&AtomicBool,assert_owner:impl Fn()->io::Result<()>,read:impl FnOnce()->io::Result<Vec<u8>>)->io::Result<Value> {
    check(cancel)?;assert_owner()?;check(cancel)?;
    let bytes=read()?;
    check(cancel)?;assert_owner()?;check(cancel)?;
    parse(&bytes,Utc::now())
}

fn run(profile:&Path,account:&str,cancel:&AtomicBool,background:bool)->io::Result<Value> {
    check(cancel)?;
    let uid=fs::metadata("/proc/self")?.uid();
    let lease=profile_directory(profile,uid).map_err(|_|invalid("Sign in before checking offline permissions"))?;
    lease.try_lock().map_err(|_|io::Error::new(io::ErrorKind::WouldBlock,"Finish the active launcher operation, then refresh offline permissions"))?;
    if background && (!crate::core_offline_cache::Cache::under_lease(profile,&lease)?.has_generation()?
        || core_account::provider_status(profile)["availability"]!="ready") {
        return Ok(Value::Null);
    }
    check(cancel)?;
    let backend=core_account::cli(uid).map_err(|_|invalid("The native backend could not be verified"))?;
    let mut status=read_under_lease(profile,&lease,account,&backend,cancel,
        Duration::from_secs(if background {8} else {45}))?;
    if background {return Ok(status); }
    status["launchSupported"]=compatible_runtime(profile).into();
    Ok(status)
}

pub(crate) fn read_under_lease(profile:&Path,lease:&std::fs::File,account:&str,backend:&std::fs::File,
        cancel:&AtomicBool,timeout:Duration)->io::Result<Value> {
    let scope=scope(profile,lease,account)?;
    let status=query(cancel,&scope,||read_sdk(profile,backend,None,cancel,timeout))?;
    check(cancel)?;
    crate::core_offline_cache::Cache::under_lease(profile,lease)?.observe_designation(account,status["enabled"]==true)?;
    Ok(status)
}

fn compatible_runtime(profile:&Path)->bool {
    crate::core::snapshot(profile).and_then(|snapshot|crate::core_runtime::configured_root(&snapshot))
        .ok().is_some_and(|root|crate::core_runtime::families(&root)["variants"].as_array().is_some_and(|rows|
            rows.iter().any(|row|row["offlineIdentitySupported"]==true)))
}

fn scope<'a>(profile:&'a Path,lease:&'a fs::File,account:&'a str)->io::Result<impl Fn()->io::Result<()>+'a> {
    let uid=core_entitlements::lease_owner(profile,lease).map_err(|_|invalid("The Store account changed. Check offline permissions again."))?;
    let store=core_account::existing_store(profile,uid)?.ok_or_else(||invalid("Sign in before checking offline permissions"))?;
    let identity=store.metadata()?;
    Ok(move ||->io::Result<()> {
        let changed=||invalid("The Store account changed. Check offline permissions again.");
        core_entitlements::lease_owner(profile,lease).map_err(|_|changed())?;
        let current=core_account::existing_store(profile,uid)?.ok_or_else(changed)?.metadata()?;
        if (current.dev(),current.ino())!=(identity.dev(),identity.ino()) || owner(&core_account::status(profile)?)!=Some(account) {
            return Err(changed());
        }
        Ok(())
    })
}

fn sdk_args(enabled:Option<bool>)->Vec<&'static str> {
    let mut args=vec!["offline-pc"];
    if let Some(enabled)=enabled {args.extend(["--set",if enabled {"true"} else {"false"},"--confirm"]);}
    args
}

fn read_sdk(profile:&Path,backend:&fs::File,enabled:Option<bool>,cancel:&AtomicBool,timeout:Duration)->io::Result<Vec<u8>> {
    let mut command=core_account::portable_command(profile,backend);
    let result=core_account::read_bounded_until_cancelled(command.args(sdk_args(enabled)),LIMIT,timeout,||cancel.load(Ordering::Acquire));
    result.map_err(|error|if error.kind()==io::ErrorKind::Interrupted {interrupted()} else if enabled.is_some() {
        invalid("Microsoft did not confirm the change. Refresh offline permissions before trying again.")
    } else {invalid("Offline permissions could not be checked. Check your connection and sign-in, then try again.")})
}

pub(crate) fn may_change(status:&Value,enabled:bool)->bool {
    status["enabled"].as_bool()==Some(!enabled)
        && (!enabled || (status["launchSupported"]==true && status["remainingToggles"].as_u64()!=Some(0)))
}

#[derive(Default)]
pub(crate) struct Confirmation(Option<(String,String,Instant,Value)>);
impl Confirmation {
    pub(crate) fn clear(&mut self) {self.0=None;}
    pub(crate) fn issue(&mut self,account:&str,status:&mut Value)->io::Result<()> {
        self.clear();
        let mut random=[0u8;16];fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
        let token=format!("{:032x}",u128::from_be_bytes(random));
        self.0=Some((account.into(),token.clone(),Instant::now(),status.clone()));
        status["confirmationToken"]=token.into();
        Ok(())
    }
    pub(crate) fn consume(&mut self,account:&str,token:&str,enabled:bool)->bool {
        if !self.0.as_ref().is_some_and(|(captured,id,at,status)|
            captured==account && id==token && at.elapsed()<CONFIRMATION_AGE && may_change(status,enabled)) {return false;}
        self.clear();true
    }
}

fn apply_change(enabled:bool,compatible:bool,cancel:&AtomicBool,assert_owner:impl Fn()->io::Result<()>,
    read:impl FnOnce()->io::Result<Value>,retire:impl FnOnce()->io::Result<()>,mutate:impl FnOnce()->io::Result<Vec<u8>>)->io::Result<Value> {
    check(cancel)?;assert_owner()?;
    let mut fresh=read()?;
    fresh["launchSupported"]=compatible.into();
    if !may_change(&fresh,enabled) {return Err(invalid("Offline permissions, compatibility or the remaining limit changed. Refresh the status before confirming again."));}
    check(cancel)?;assert_owner()?;
    // Retire before sending, including the ambiguous case where Microsoft
    // applies the change but the response is lost. Never retry the POST.
    retire()?;
    let mut result=query(cancel,assert_owner,mutate)?;
    if result["requestSuccess"]!=true || result["enabled"].as_bool()!=Some(enabled) {
        return Err(invalid("Microsoft did not confirm the change. Refresh offline permissions before trying again."));
    }
    result["launchSupported"]=compatible.into();
    Ok(result)
}

fn change(profile:&Path,account:&str,enabled:bool,cancel:&AtomicBool)->io::Result<Value> {
    check(cancel)?;
    let uid=fs::metadata("/proc/self")?.uid();
    let lease=profile_directory(profile,uid)?;
    lease.try_lock().map_err(|_|invalid("Finish the active launcher operation before changing offline permissions"))?;
    let backend=core_account::cli(uid).map_err(|_|invalid("The native backend could not be verified"))?;
    let compatible=compatible_runtime(profile);
    if enabled && !compatible {return Err(invalid("Offline play requires a compatible managed Nexus runtime"));}
    let cache=crate::core_offline_cache::Cache::under_lease(profile,&lease)?;
    let scope=scope(profile,&lease,account)?;
    apply_change(enabled,compatible,cancel,scope,
        ||read_under_lease(profile,&lease,account,&backend,cancel,Duration::from_secs(20)),
        ||cache.observe_account(None),
        ||read_sdk(profile,&backend,Some(enabled),cancel,Duration::from_secs(40)))
}

pub(crate) struct Check {
    request:Option<String>,
    account:String,
    change:Option<bool>,
    cancel:Arc<AtomicBool>,
    worker:Option<JoinHandle<io::Result<Value>>>,
}
impl Check {
    pub(crate) fn start(profile:&Path,request:Option<&str>,account:&str)->io::Result<Self> {
        Self::start_with(profile,request,account,None)
    }
    pub(crate) fn start_change(profile:&Path,request:&str,account:&str,enabled:bool)->io::Result<Self> {
        Self::start_with(profile,Some(request),account,Some(enabled))
    }
    fn start_with(profile:&Path,request:Option<&str>,account:&str,desired:Option<bool>)->io::Result<Self> {
        let profile=profile.to_owned();let expected=account.to_owned();
        let cancel=Arc::new(AtomicBool::new(false));let signal=cancel.clone();
        let background=request.is_none();
        let worker=std::thread::Builder::new().name("nexus-offline-status".into()).spawn(move||match desired {
            Some(enabled)=>change(&profile,&expected,enabled,&signal),
            None=>run(&profile,&expected,&signal,background),
        })?;
        Ok(Self{request:request.map(str::to_owned),account:account.into(),change:desired,cancel,worker:Some(worker)})
    }
    pub(crate) fn ready(&self)->bool {self.worker.as_ref().is_some_and(|work|work.is_finished())}
    pub(crate) fn cancel(&self) {self.cancel.store(true,Ordering::Release);}
    pub(crate) fn current(&self,auth:&Value)->bool {owner(auth)==Some(self.account.as_str())}
    pub(crate) fn changing(&self)->bool {self.change.is_some()}
    pub(crate) fn background(&self)->bool {self.request.is_none()}
    pub(crate) fn finish(mut self,auth:&Value)->(Option<String>,io::Result<Value>) {
        let result=self.worker.take().unwrap().join().unwrap_or_else(|_|Err(invalid("Offline-permission check could not be completed")));
        let result=if self.current(auth) {result} else {Err(invalid("The Store account changed. Check offline permissions again."))};
        (std::mem::take(&mut self.request),result)
    }
}
impl Drop for Check {
    fn drop(&mut self) {
        self.cancel();
        if let Some(worker)=self.worker.take() {let _=worker.join();}
    }
}

#[cfg(test)]
#[path="core_offline_status_tests.rs"]
mod tests;
