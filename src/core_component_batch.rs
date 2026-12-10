//! Session-owned component plan execution, retaining exact prepared targets.
use super::*;
use std::sync::Mutex;
use crate::core_runtime_import::{apply_component_runtime, reconcile_component_runtime};

#[derive(Clone)]
struct Row {
    view: Value,
    activated_build: Option<String>,
}
impl Row {
    fn new(item:&Value,outcome:&str,committed:bool,retryable:bool,message:Value)->Self {
        Self {view:json!({"id":item["id"],"outcome":outcome,"committed":committed,"retryable":retryable,"message":message}),activated_build:None}
    }
}

struct Job {
    request:String,
    cancel:Arc<AtomicBool>,
    phase:Arc<Mutex<String>>,
    worker:Option<JoinHandle<Vec<Row>>>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true,Ordering::Release);
        if let Some(worker)=self.worker.take() {let _=worker.join();}
    }
}

#[derive(Default)]
pub(super) struct State {
    targets:Vec<ApprovedRelease>,
    consumed:bool,
    result:Option<(String,Vec<Row>)>,
    plan_id:String,
    job:Option<Job>,
}
impl State {
    pub(super) fn reset(&mut self,targets:Vec<ApprovedRelease>) {
        debug_assert!(self.job.is_none());
        *self=Self{targets,..Self::default()};
    }
    pub(super) fn running(&self)->bool {self.job.is_some()}
    pub(super) fn cancel(&self) {
        if let Some(job)=&self.job {job.cancel.store(true,Ordering::Release);}
    }
    fn result_view(id:&str,rows:&[Row])->Value {
        json!({"planId":id,"items":rows.iter().map(|r|&r.view).collect::<Vec<_>>(),"restartRequired":rows.iter().any(|r|matches!(r.view["id"].as_str(),Some("backend"|"launcher"))&&r.view["committed"]==true)})
    }
    pub(super) fn project(&self,status:&mut Value) {
        if let Some((id,rows))=&self.result {status["result"]=Self::result_view(id,rows);}
        if let Some(job)=&self.job {
            if let Ok(phase)=job.phase.lock() {status["phase"]=json!(*phase);}
        }
    }
    pub(super) fn start(&mut self,profile:&Path,request:&str,plan:&Value,args:&[Value],retry:bool)->io::Result<()> {
        let profile=profile.to_owned();
        let backend_profile=profile.clone();
        let launcher_profile=profile.clone();
        self.start_with_backend(request,plan,args,retry,move |target,old,signal|{
            if let Some(build)=old {
                let result=reconcile_component_runtime(&profile,target,build,signal);
                Attempt {result,committed:true,confirmed:true,build:Some(build.into()),reconciling:true,old_runtime_cleanup:None}
            } else {
                let (result,committed,confirmed,build,old_runtime_cleanup)=apply_component_runtime(&profile,target,signal.clone());
                Attempt {result,committed,confirmed,build,reconciling:false,old_runtime_cleanup}
            }
        },move |target,signal| {
            let mut committed=false;
            let result=crate::core_managed_backend::install(&backend_profile,target,signal,&mut committed);
            Attempt{result,committed,confirmed:committed,build:None,reconciling:false,old_runtime_cleanup:None}
        },move |target,signal| crate::core_launcher_release::stage(target,&launcher_profile,signal))
    }
    #[cfg(test)]
    fn start_with(&mut self,request:&str,plan:&Value,args:&[Value],retry:bool,
                  install:impl FnMut(&ApprovedRelease,Option<&str>,&Arc<AtomicBool>)->Attempt+Send+'static)->io::Result<()> {
        self.start_with_backend(request,plan,args,retry,install,|_,_|unreachable!("fixture has no backend update"),|_,_|unreachable!("fixture has no launcher update"))
    }
    fn start_with_backend(&mut self,request:&str,plan:&Value,args:&[Value],retry:bool,
                  install:impl FnMut(&ApprovedRelease,Option<&str>,&Arc<AtomicBool>)->Attempt+Send+'static,
                  backend_install:impl FnMut(&crate::core_backend_release::InstallTarget,&AtomicBool)->Attempt+Send+'static,
                  launcher_install:impl FnMut(&crate::core_launcher_release::InstallTarget,&AtomicBool)->io::Result<()>+Send+'static)->io::Result<()> {
        if self.running() {return Err(invalid("A component update is already running"));}
        let (id,item)=match (retry,args) {
            (false,[Value::String(id)])=>(id,None),
            (true,[Value::String(id),Value::String(item)]) if item.len()<=80=>(id,Some(item)),
            _=>return Err(invalid("Choose the reviewed update plan and, for retry, one failed component")),
        };
        if id.is_empty() || id.len()>80 || plan["id"]!=id.as_str() {
            return Err(invalid("The component update plan is stale. Check again."));
        }
        let backend=(||{
            let row=&plan["backendReview"];
            let token=row["token"].as_str().filter(|id|crate::core_backend_release::hex(id,64))?;
            let version=row["version"].as_str()?;
            let sdk=row["sdk"].as_str()?;
            Some(crate::core_backend_release::InstallTarget{version:version.into(),sdk:sdk.into(),token:token.into()})
        })();
        let launcher=crate::core_launcher_release::InstallTarget::from_wire(&plan["launcherReview"]);
        if (self.targets.is_empty() && backend.is_none() && launcher.is_none()) || plan["nativeApplySupported"]!=true {
            return Err(invalid("This plan has no supported updates to apply"));
        }
        let previous=if let Some(item)=item {
            let (_,rows)=self.result.as_ref().filter(|(previous_id,_)|previous_id==id)
                .ok_or_else(||invalid("This component cannot be retried"))?;
            if !rows.iter().any(|r|r.view["id"]==item.as_str() && r.view["retryable"]==true) {
                return Err(invalid("This component cannot be retried"));
            }
            rows.clone()
        } else {
            if self.consumed {return Err(invalid("This plan was already executed. Retry an eligible component or check again."));}
            Vec::new()
        };
        let items=plan["items"].as_array().ok_or_else(||invalid("The update plan has no component list"))?.clone();
        let targets=self.targets.clone();let retry_item=item.cloned();
        let cancel=Arc::new(AtomicBool::new(false));let signal=cancel.clone();
        let phase=Arc::new(Mutex::new("Preparing component updates".into()));let progress=phase.clone();
        let worker=std::thread::Builder::new().name("nexus-components-apply".into()).spawn(move||{
            run(items,targets,previous,retry_item.as_deref(),&signal,&progress,install,backend,backend_install,launcher,launcher_install)
        })?;
        self.consumed=true;self.plan_id=id.clone();self.job=Some(Job{request:request.into(),cancel,phase,worker:Some(worker)});
        Ok(())
    }
    pub(super) fn poll(&mut self)->Option<(String,io::Result<Value>)> {
        if !self.job.as_ref()?.worker.as_ref()?.is_finished() {return None;}
        let mut job=self.job.take().unwrap();
        let result=match job.worker.take().unwrap().join() {
            Ok(rows)=>{
                let report=Self::result_view(&self.plan_id,&rows);
                self.result=Some((self.plan_id.clone(),rows));Ok(report)
            }
            Err(_)=>{self.result=None;Err(invalid("Component update worker stopped unexpectedly. Check the installed versions before retrying."))}
        };
        Some((job.request.clone(),result))
    }
}

struct Attempt {
    result:io::Result<()>,
    committed:bool,
    confirmed:bool,
    build:Option<String>,
    reconciling:bool,
    old_runtime_cleanup:Option<&'static str>,
}

fn run(items:Vec<Value>,targets:Vec<ApprovedRelease>,mut rows:Vec<Row>,retry:Option<&str>,cancel:&Arc<AtomicBool>,phase:&Mutex<String>,
       mut install:impl FnMut(&ApprovedRelease,Option<&str>,&Arc<AtomicBool>)->Attempt,
        backend:Option<crate::core_backend_release::InstallTarget>,
        mut backend_install:impl FnMut(&crate::core_backend_release::InstallTarget,&AtomicBool)->Attempt,
        launcher:Option<crate::core_launcher_release::InstallTarget>,
        mut launcher_install:impl FnMut(&crate::core_launcher_release::InstallTarget,&AtomicBool)->io::Result<()>)->Vec<Row> {
    let mut stopped=false;
    for item in &items {
        let id=item["id"].as_str().unwrap_or_default();
        if retry.is_some_and(|retry|retry!=id || cancel.load(Ordering::Acquire)) {continue;}
        let previous=rows.iter().position(|row|row.view["id"]==id);
        let row=if stopped || cancel.load(Ordering::Acquire) {
            Row::new(item,"not-run",false,false,json!("An earlier component needs attention, or the update was stopped."))
        } else if item["state"]!="ready" {
            Row::new(item,item["state"].as_str().unwrap_or("deferred"),false,false,item["reason"].clone())
        } else if let Some(target)=launcher.as_ref().filter(|_|id=="launcher") {
            if let Ok(mut current)=phase.lock() {*current="Nexus Launcher".into();}
            match launcher_install(target,cancel) {
                Ok(())=>Row::new(item,"updated",true,false,json!("Restart Nexus to finish the launcher update.")),
                Err(error)=>{
                    stopped=true;let stale=is_stale(&error);
                    Row::new(item,if stale{"stale"}else{"failed-before-commit"},false,!stale&&error.kind()!=io::ErrorKind::Interrupted,json!(error.to_string()))
                }
            }
        } else if let Some(target)=backend.as_ref().filter(|_|id=="backend") {
            if let Ok(mut current)=phase.lock() {*current="Nexus Backend".into();}
            let attempt=backend_install(target,cancel);
            match attempt.result {
                Ok(())=>Row::new(item,"updated",attempt.committed,false,json!("Restart Nexus to use the new backend.")),
                Err(error)=>{
                    stopped=true;
                    let stale=is_stale(&error);
                    Row::new(item,if attempt.committed{"committed-needs-attention"}else if stale{"stale"}else{"failed-before-commit"},
                        attempt.committed,!attempt.committed&&!stale&&error.kind()!=io::ErrorKind::Interrupted,json!(error.to_string()))
                }
            }
        } else if let Some(target)=targets.iter().find(|t|id.strip_prefix("runtime-")==Some(t.family())) {
            if let Ok(mut current)=phase.lock() {*current=item["label"].as_str().unwrap_or_default().into();}
            let old_build=previous.and_then(|index|rows[index].activated_build.as_deref());
            let attempt=install(target,old_build,cancel);
            match attempt.result {
                Ok(())=>{
                    let mut row=Row::new(item,"updated",attempt.committed,false,Value::Null);
                    if let Some(status)=attempt.old_runtime_cleanup{row.view["oldRuntimeCleanup"]=json!(status);}
                    row
                }
                Err(error)=>{
                    stopped=true;
                    let stale=is_stale(&error);
                    let retryable=!stale && error.kind()!=io::ErrorKind::Interrupted && if attempt.committed {
                        attempt.confirmed && attempt.build.is_some() && !attempt.reconciling
                    } else {true};
                    let mut row=Row::new(item,if attempt.committed {"committed-needs-attention"} else if stale {"stale"} else {"failed-before-commit"},
                        attempt.committed,retryable,json!(error.to_string()));
                    if retryable && attempt.committed {row.activated_build=attempt.build;}
                    row
                }
            }
        } else {
            stopped=true;Row::new(item,"stale",false,false,json!("Missing approved component target. Check again."))
        };
        if let Some(index)=previous {rows[index]=row;} else {rows.push(row);}
    }
    rows
}

#[cfg(test)]
#[path="core_component_batch_tests.rs"]
mod tests;
