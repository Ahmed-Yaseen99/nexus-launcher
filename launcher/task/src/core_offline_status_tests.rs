use super::*;
use std::{cell::Cell,process::{Command,Stdio},time::Instant};

#[test]
fn offline_status_projects_only_bounded_summary_fields_and_cannot_enable_launch() {
    let now=DateTime::parse_from_rfc3339("2026-11-24T17:00:00Z").unwrap().with_timezone(&Utc);
    let bytes=br#"{"schema":1,"enabled":true,"remainingToggles":0,"maxToggles":3,"periodDays":365,"nextChangeAt":"2027-03-01T10:00:00+01:00","launchSupported":true,"secret":"DO-NOT-PROJECT"}"#;
    let view=parse(bytes,now).unwrap();
    assert_eq!(view,json!({"enabled":true,"requestSuccess":false,"launchSupported":false,"remainingToggles":0,"maxToggles":3,"periodDays":365,
        "nextChangeAt":"2027-03-01T09:00:00.000Z","checkedAt":"2026-11-24T17:00:00.000Z"}));
    let invalid_counts=parse(br#"{"schema":1,"enabled":false,"remainingToggles":-1,"maxToggles":65536,"periodDays":3.5,"nextChangeAt":"1601-01-01T00:00:00Z"}"#,now).unwrap();
    assert_eq!(invalid_counts["enabled"],false);
    for field in ["remainingToggles","maxToggles","periodDays","nextChangeAt"] {assert!(invalid_counts[field].is_null());}
    for bad in [b"{}".as_slice(),br#"{"schema":2,"enabled":false}"#,br#"{"schema":1,"enabled":"yes"}"#,b"\xFF"] {
        assert!(parse(bad,now).is_err());
    }
    assert!(parse(&vec![b' ';LIMIT+1],now).is_err());
}

#[test]
fn offline_status_never_uses_the_player_role_or_a_stale_account_result() {
    let auth=json!({"stored":true,"username":"fixture-license","player":"fixture-player","running":false});
    assert_eq!(owner(&auth),Some("fixture-license"));
    assert_eq!(owner(&json!({"stored":false,"player":"fixture-player"})),None);
    assert_eq!(owner(&json!({"stored":true,"username":"fixture-license","running":true})),None);
    let cancel=AtomicBool::new(false);
    assert!(query(&cancel,||Err(invalid("Wrong captured account")),||panic!("Do not call SDK for wrong account")).is_err());
    let current=Cell::new(true);
    let changed=query(&cancel,||if current.get() {Ok(())} else {Err(invalid("Account switched during read"))},||{
        current.set(false);Ok(br#"{"schema":1,"enabled":true}"#.to_vec())
    });
    assert!(changed.is_err(),"A verified SDK result cannot override account scope");
    let check=Check{request:Some("fixture".into()),account:"other-store".into(),change:None,cancel:Arc::new(AtomicBool::new(false)),
        worker:Some(std::thread::spawn(||Ok(json!({"enabled":true})) ))};
    let (request,result)=check.finish(&auth);
    assert_eq!(request.as_deref(),Some("fixture"));
    assert!(result.is_err());
}

#[test]
fn offline_status_background_worker_does_not_provision_without_an_active_cache() {
    let slot=tempfile::Builder::new().prefix("offline-reconnect-check-").tempdir_in(crate::core::profiles_root()).unwrap();
    let profile=slot.path().join("service");
    let uid=fs::metadata("/proc/self").unwrap().uid();
    drop(crate::core::ensure_profile_directory(&profile,uid).unwrap());
    let auth=json!({"stored":true,"username":"inert store"});
    let check=Check::start(&profile,None,owner(&auth).unwrap()).unwrap();
    assert!(check.background() && check.current(&auth));
    let (request,result)=check.finish(&auth);
    assert!(request.is_none());
    assert_eq!(result.unwrap(),Value::Null);
    assert_eq!(fs::read_dir(&profile).unwrap().count(),0);
}

#[test]
fn offline_status_reads_an_inert_process_and_cancels_an_owned_child() {
    let signal=AtomicBool::new(false);
    let summary=r#"{"schema":1,"enabled":false,"remainingToggles":2,"periodDays":90}"#;
    let checks=Cell::new(0);
    let result=query(&signal,||{checks.set(checks.get()+1);Ok(())},||{
        let mut command=Command::new("/usr/bin/printf");command.args(["%s\n",summary]).env_clear().stdout(Stdio::piped());
        core_account::read_bounded_until_cancelled(&mut command,LIMIT,Duration::from_secs(1),||false)
    }).unwrap();
    assert_eq!(checks.get(),2);assert_eq!(result["enabled"],false);assert_eq!(result["remainingToggles"],2);
    let mut sleep=Command::new("/usr/bin/sleep");sleep.arg("20").env_clear().stdout(Stdio::piped());
    let calls=Cell::new(0);let started=Instant::now();
    let failure=core_account::read_bounded_until_cancelled(&mut sleep,LIMIT,Duration::from_secs(5),||{
        calls.set(calls.get()+1);calls.get()>=2
    }).unwrap_err();
    assert_eq!(failure.kind(),io::ErrorKind::Interrupted);assert!(started.elapsed()<Duration::from_secs(2));
    eprintln!("[offline-status] bounded-helper-projection=true account-checked-before-and-after=true owned-child-stopped=true no-authorization-or-offline-cache=true");
}


#[test]
fn offline_designation_confirmation_is_single_use_account_scoped_and_expires() {
    let mut claims=Confirmation::default();
    let issue=|claims:&mut Confirmation,enabled,compatible,limit| {
        let mut view=json!({"enabled":enabled,"launchSupported":compatible,"remainingToggles":limit});
        claims.issue("store-a",&mut view).unwrap();view["confirmationToken"].as_str().unwrap().to_owned()
    };
    let first=issue(&mut claims,false,true,1);
    assert!(!claims.consume("store-b",&first,true));assert!(!claims.consume("store-a",&first,false));
    assert!(claims.consume("store-a",&first,true));assert!(!claims.consume("store-a",&first,true));
    for (compatible,limit) in [(false,1),(true,0)] {
        let token=issue(&mut claims,false,compatible,limit);
        assert!(!claims.consume("store-a",&token,true));
    }
    let token=issue(&mut claims,true,false,0);
    assert!(claims.consume("store-a",&token,false));
    let token=issue(&mut claims,false,true,2);
    claims.0.as_mut().unwrap().2=Instant::now()-CONFIRMATION_AGE;
    assert!(!claims.consume("store-a",&token,true));
    let fresh=issue(&mut claims,false,true,2);assert_ne!(token,fresh);
    assert!(!claims.consume("store-a",&token,true));
    claims.clear();assert!(!claims.consume("store-a",&fresh,true));
}

#[test]
fn offline_designation_rechecks_status_then_retires_before_the_only_mutation() {
    assert_eq!(sdk_args(None),["offline-pc"]);
    let slot=tempfile::Builder::new().prefix("offline-designation-check-").tempdir_in(crate::core::profiles_root()).unwrap();
    let profile=slot.path().join("service");
    let uid=fs::metadata("/proc/self").unwrap().uid();
    let lease=crate::core::ensure_profile_directory(&profile,uid).unwrap();lease.try_lock().unwrap();
    let cache=crate::core_offline_cache::Cache::under_lease(&profile,&lease).unwrap();
    let cancel=AtomicBool::new(false);
    for desired in [false,true] {
        let previous=cache.prepare_online("store-a").unwrap();
        let retained=previous.licence_folder().join("inert.json");fs::write(&retained,b"placeholder").unwrap();
        let current=||Ok(json!({"enabled":!desired,"remainingToggles":if desired {1} else {0}}));
        let calls=Cell::new(0);
        let result=apply_change(desired,desired,&cancel,||Ok(()),current,||cache.observe_account(None),||{
            assert!(cache.attached("store-a").unwrap().is_none());
            calls.set(calls.get()+1);
            let mut cmd=Command::new("/usr/bin/python3");
            cmd.env_clear().stdout(Stdio::piped()).args(["-I","-B","-c",
                "import json,sys; a=sys.argv[1:]; assert a in [['offline-pc','--set','true','--confirm'],['offline-pc','--set','false','--confirm']]; print(json.dumps({'schema':1,'enabled':a[2]=='true','requestSuccess':True}))"]);
            core_account::read_bounded(&mut cmd.args(sdk_args(Some(desired))),LIMIT,Duration::from_secs(3))
        }).unwrap();
        assert_eq!(result["enabled"],desired);assert_eq!(calls.get(),1);
        assert_eq!(fs::read(retained).unwrap(),b"placeholder");
    }
    cache.prepare_online("store-a").unwrap();
    let never=||panic!("No mutation allowed");
    for (enabled,limit) in [(true,1),(false,0)] {
        assert!(apply_change(true,true,&cancel,||Ok(()),||Ok(json!({"enabled":enabled,"remainingToggles":limit})),
            ||panic!("Do not retire for a rejected preflight"),never).is_err());
    }
    let stable=Cell::new(true);
    assert!(apply_change(true,true,&cancel,||if stable.get(){Ok(())}else{Err(invalid("Store changed"))},
        ||{stable.set(false);Ok(json!({"enabled":false}))},||panic!("Wrong account"),never).is_err());
    assert!(cache.has_generation().unwrap());
    assert!(apply_change(false,false,&cancel,||Ok(()),||Ok(json!({"enabled":true})),||cache.observe_account(None),
        ||Err(invalid("inert reply lost"))).is_err());
    assert!(!cache.has_generation().unwrap(),"Ambiguous results must not restore a cached grant");
    eprintln!("[offline-designation] fresh-status-and-quota-checked=true active-generation-retired-before-sdk=true cancel-or-lost-result-no-retry=true");
}
