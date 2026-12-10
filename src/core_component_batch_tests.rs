use super::*;
use std::time::Instant;

fn fixture()->(Value,Vec<ApprovedRelease>) {
    let target=|family|ApprovedRelease{family,allow_prerelease:false,root:"/fixture/runtimes".into(),
        candidate_sha256:"a".repeat(64),tag:"runtime-fixture".into(),prerelease:false,
        active_pointer:Some("b".repeat(64)),exact_channel:Some(false)};
    let plan=json!({"id":"reviewed-plan","nativeApplySupported":true,"items":[
        {"id":"backend","state":"deferred","reason":"Pinned native SDK"},
        {"id":"runtime-nexus","state":"ready","label":"Standard runtime"},
        {"id":"runtime-nexus-cachyos","state":"ready","label":"CachyOS runtime"},
        {"id":"launcher","state":"deferred","reason":"No native channel"}
    ]});
    (plan,vec![target("nexus"),target("nexus-cachyos")])
}
fn finish(batch:&mut State)->Value {
    let limit=Instant::now()+Duration::from_secs(5);
    loop {
        if let Some((_,report))=batch.poll() {return report.unwrap();}
        assert!(Instant::now()<limit);
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn success()->Attempt {Attempt{result:Ok(()),committed:true,confirmed:true,build:None,reconciling:false,old_runtime_cleanup:None}}

#[test]
fn component_batch_owns_one_plan_and_retries_only_the_failed_item() {
    let (plan,targets)=fixture();let mut batch=State::default();batch.reset(targets);
    let id=json!("reviewed-plan");let standard=json!("runtime-nexus");
    assert!(batch.start_with("foreign",&plan,&[json!("old-plan")],false,|_,_,_|unreachable!()).is_err());
    assert!(batch.start_with("early",&plan,&[id.clone(),standard.clone()],true,|_,_,_|unreachable!()).is_err());
    batch.start_with("first",&plan,&[id.clone()],false, |target,old,_|{
        assert_eq!(target.family(),"nexus");assert!(old.is_none());
        Attempt{result:Err(invalid("Inert transfer failure")),committed:false,confirmed:false,build:None,reconciling:false,old_runtime_cleanup:None}
    }).unwrap();
    assert!(batch.start_with("busy",&plan,&[id.clone()],false,|_,_,_|unreachable!()).is_err());
    let report=finish(&mut batch);
    assert_eq!(report["planId"],id);assert_eq!(report["restartRequired"],false);
    assert_eq!(report["items"][0]["outcome"],"deferred");
    assert_eq!(report["items"][1]["outcome"],"failed-before-commit");assert_eq!(report["items"][1]["retryable"],true);
    assert_eq!(report["items"][2]["outcome"],"not-run");assert_eq!(report["items"][3]["outcome"],"not-run");
    assert!(batch.start_with("replay",&plan,&[id.clone()],false,|_,_,_|unreachable!()).is_err());
    assert!(batch.start_with("unrelated",&plan,&[id.clone(),json!("runtime-nexus-cachyos")],true,|_,_,_|unreachable!()).is_err());
    batch.start_with("retry",&plan,&[id.clone(),standard],true,|target,old,_|{
        assert_eq!(target.family(),"nexus");assert!(old.is_none());success()
    }).unwrap();
    let retried=finish(&mut batch);assert_eq!(retried["items"][1]["outcome"],"updated");
    for i in [0,2,3] {assert_eq!(report["items"][i],retried["items"][i]);}
    eprintln!("[component-batch] one-plan=true first-failure-stops=true unique-retry=true other-results-unchanged=true no-restart=true");
}

#[test]
fn component_batch_preserves_order_and_never_reinstalls_after_commit() {
    let (plan,targets)=fixture();let mut batch=State::default();batch.reset(targets);
    let id=json!("reviewed-plan");let family=json!("runtime-nexus-cachyos");let mut calls=0;
    batch.start_with("run",&plan,&[id.clone()],false,move |target,old,_|{
        assert!(old.is_none());calls+=1;
        if calls==1 {assert_eq!(target.family(),"nexus");return success();}
        assert_eq!(calls,2);assert_eq!(target.family(),"nexus-cachyos");
        Attempt{result:Err(invalid("Activation verification interrupted")),committed:true,confirmed:true,build:Some("exact-build".into()),reconciling:false,old_runtime_cleanup:None}
    }).unwrap();
    let report=finish(&mut batch);
    assert_eq!(report["items"][1]["outcome"],"updated");
    assert_eq!(report["items"][2]["outcome"],"committed-needs-attention");assert_eq!(report["items"][2]["retryable"],true);
    batch.start_with("verify",&plan,&[id,family],true,|target,old,_|{
        assert_eq!(target.family(),"nexus-cachyos");assert_eq!(old,Some("exact-build"));success()
    }).unwrap();
    assert_eq!(finish(&mut batch)["items"][2]["outcome"],"updated");
}

#[test]
fn component_batch_stale_and_unconfirmed_publication_do_not_allow_retry() {
    for committed in [false,true] {
        let (plan,targets)=fixture();let mut batch=State::default();batch.reset(targets);
        let id=json!("reviewed-plan");
        batch.start_with("run",&plan,&[id.clone()],false,move |target,_,_|{
            assert_eq!(target.family(),"nexus");
            let result=Err(if committed {invalid("Unconfirmed publication")} else {stale("The installed build changed")});
            Attempt{result,committed,confirmed:false,build:Some("build".into()),reconciling:false,old_runtime_cleanup:None}
        }).unwrap();
        let report=finish(&mut batch);
        assert_eq!(report["items"][1]["outcome"],if committed {"committed-needs-attention"}else{"stale"});
        assert_eq!(report["items"][1]["retryable"],false);
        assert!(batch.start_with("unsafe",&plan,&[id,json!("runtime-nexus")],true,|_,_,_|unreachable!()).is_err());
    }
}

#[test]
fn update_all_applies_reviewed_backend_and_runtimes_before_offering_restart() {
    let (mut plan,targets)=fixture();
    plan["backendReview"]=json!({"version":"0.2.18","sdk":"0.2.15","token":"b".repeat(64)});
    plan["items"][0]["state"]="ready".into();
    plan["launcherReview"]=json!({"version":"0.5.2","url":"fixture","size":4096,"sha256":"c".repeat(64)});
    plan["items"][3]["state"]="ready".into();
    let order=Arc::new(Mutex::new(Vec::new()));
    let fallback=order.clone();let backend_order=order.clone();let launcher_order=order.clone();
    let mut batch=State::default();batch.reset(targets);
    batch.start_with_backend("verified",&plan,&[json!("reviewed-plan")],false,
        move|target,_,_|{fallback.lock().unwrap().push(target.family().to_owned());let mut result=success();
            if target.family()=="nexus"{result.old_runtime_cleanup=Some("referenced");}result},
        move|target,_|{assert_eq!(target.version,"0.2.18");backend_order.lock().unwrap().push("backend".into());success()},move|target,_|{assert_eq!(target.version,"0.5.2");launcher_order.lock().unwrap().push("launcher".into());Ok(())}).unwrap();
    let report=finish(&mut batch);
    assert_eq!(*order.lock().unwrap(),["backend","nexus","nexus-cachyos","launcher"]);
    assert_eq!(report["restartRequired"],true);
    assert_eq!(report["items"][1]["outcome"],"updated");
    assert_eq!(report["items"][1]["oldRuntimeCleanup"],"referenced");
    assert_eq!(report["items"][2]["outcome"],"updated");
    assert!(report["items"][2].get("oldRuntimeCleanup").is_none());
    assert_eq!(report["items"][3]["outcome"],"updated");
}
