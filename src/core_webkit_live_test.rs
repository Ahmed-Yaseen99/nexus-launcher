//! Isolated live first-leg check using the same supervisor as future Core login.
use std::{path::PathBuf,time::{Duration,Instant}};
use crate::{core_auth_attempt::{Attempt,Settlement},core_signer::Signer,core_webkit_view::WebkitView};

#[test]
#[ignore = "requires the separately built helper, isolated display and an empty private profile"]
fn microsoft_webkit_delivers_native_get_context_to_pinned_xodus() {
    let path=|key|PathBuf::from(std::env::var_os(key).expect("missing private test path"));
    let profile=path("NEXUS_SIGNER_LIVE_PROBE_ROOT");
    assert!(profile.read_dir().unwrap().next().is_none());
    let signer=Signer::start(&profile).unwrap();
    let view=WebkitView::new(path("NEXUS_WEBKIT_PROBE"),path("NEXUS_WEBKIT_EXTENSIONS"));
    let mut attempt=Attempt::new(signer,view);
    let deadline=Instant::now()+Duration::from_secs(30);
    let opened=loop {
        if Instant::now()>=deadline || attempt.poll().is_some() {break false;}
        if attempt.view().is_some_and(WebkitView::form_visible) {break true;}
        std::thread::sleep(Duration::from_millis(10));
    };
    if opened {println!("PASS: supervised Rust WebKit opened the actual Microsoft form after the native pinned Xodus Context roundtrip.");}
    attempt.cancel();
    let deadline=Instant::now()+Duration::from_secs(7);
    let settlement=loop {
        if let Some(state)=attempt.poll(){break state;}
        if Instant::now()>=deadline {attempt.reap_disposable_test_signer().unwrap(); panic!("Scoped cancellation did not settle");}
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(opened,"Supervised WebKit did not observe the real account form");
    assert_eq!(settlement,Settlement::Cancelled);
    assert_eq!(crate::core_account::status(&profile).unwrap()["stored"],false);
    println!("PASS: the Rust attempt closed its still-open WebKit helper, reaped native Xodus, and the fresh profile remained signed out.");
}

#[test]
#[ignore = "requires the networkless synthetic build of the native helper"]
fn webkit_supervised_landing_reaches_fixture_signer() {
    let path=|key|PathBuf::from(std::env::var_os(key).expect("missing private test path"));
    let mut command=std::process::Command::new("/bin/sh");
    command.env_clear().args(["-c",r#"
        printf '%s\n' 'NEXUS_AUTH_V1 {"type":"ready","version":1}'
        IFS= read -r hello || exit 1
        printf '%s\n' 'NEXUS_AUTH_V1 {"type":"open","session":1,"url":"https://login.live.com/ppsecure/InlineLogin.srf?transport=1","headers":{"cxh-capabilities":"x","cxh-correlationid":"x","cxh-msabinaryversion":"x","cxh-identityclientbinaryversion":"x","cxh-osversioninfo":"x","cxh-platform":"x","cxh-protocol":"x","cxh-source":"x","hostapp":"x"}}'
        IFS= read -r context || exit 2
        case "$context" in *transport-fixture*) ;; *) exit 3 ;; esac
        printf '%s\n' 'NEXUS_AUTH_V1 {"type":"context","session":1,"context":"transport-fixture"}'
        IFS= read -r landing || exit 4
        case "$landing" in *dummy-transport*fixture@example.invalid*) ;; *) exit 5 ;; esac
        printf '%s\n' 'NEXUS_AUTH_V1 {"type":"close","session":1}'
        printf '%s\n' 'NEXUS_AUTH_V1 {"type":"open","session":2,"url":"https://login.live.com/ppsecure/finalize.srf?transport=2","headers":{"cxh-capabilities":"y","cxh-correlationid":"y","cxh-msabinaryversion":"y","cxh-identityclientbinaryversion":"y","cxh-osversioninfo":"y","cxh-platform":"y","cxh-protocol":"y","cxh-source":"y","hostapp":"y"}}'
        IFS= read -r final || exit 6
        case "$final" in *dummy-key-two*dummy-final*'"session":2'*) ;; *) exit 7 ;; esac
        printf '%s\n' 'NEXUS_AUTH_V1 {"type":"close","session":2}'
    "#]);
    let signer=Signer::test_child(&mut command).unwrap();
    let view=WebkitView::new(path("NEXUS_WEBKIT_PROBE"),path("NEXUS_WEBKIT_EXTENSIONS"));
    let mut attempt=Attempt::new(signer,view);
    let deadline=Instant::now()+Duration::from_secs(15);
    loop {
        if let Some(result)=attempt.poll() { assert_eq!(result,Settlement::TransportComplete); break; }
        if Instant::now()>=deadline {
            attempt.cancel(); attempt.reap_disposable_test_signer().unwrap(); panic!("Synthetic landing did not settle");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    println!("PASS: one supervised WebKit view exchanged Context and returned distinct synthetic data to signer legs 1 and 2 after explicit close/open replacement. Transport only.");
}
