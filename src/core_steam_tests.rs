use super::*;
use std::{fs, os::unix::fs::DirBuilderExt};
fn fixture() -> (tempfile::TempDir, Prepared, String) {
    let root = tempfile::Builder::new()
        .prefix("core-steam-check-")
        .tempdir_in(crate::core::profiles_root())
        .unwrap();
    let profile = root.path().join("service");
    let config = root.path().join("steam-config");
    for path in [&profile, &config] {
        fs::DirBuilder::new().mode(0o700).create(path).unwrap();
    }
    let steam = Profile::capture(config).unwrap();
    let launch = Launch {
        title: "Fixture launcher".into(),
        executable: "\"/bin/sh\"".into(),
        options: "\"/fixture/launch-nexus\"".into(),
        directory: profile.clone(),
        identity: "fixture".into(),
        icon: String::new(),
    };
    let planned = crate::steam_shortcuts::plan(None, &launch).unwrap();
    let expected = crate::steam_shortcuts::uri(planned.appid);
    fs::write(steam.config.join("shortcuts.vdf"), planned.bytes).unwrap();
    let choices = choices(std::slice::from_ref(&steam), &[true], true);
    let prepared = Prepared {
        token: nonce().unwrap(),
        expires: Instant::now() + Duration::from_secs(60),
        profile,
        game: None,
        profiles: vec![steam],
        launch,
        desktop: root.path().join("fixture.desktop"),
        art: Artwork::default(),
        choices,
    };
    (root, prepared, expected)
}
#[test]
fn steam_ticket_choices_are_bound_single_use_and_never_accept_caller_paths() {
    let (_root, mut prepared, expected) = fixture();
    let profile = prepared.profile.clone();
    let ticket = prepared.token.clone();
    let key = prepared.choices[0].key.clone();
    assert_ne!(ticket, nonce().unwrap());
    assert_eq!(ticket.len(), 36);
    let mut service = Service {
        prepared: Some(prepared),
        job: None,
    };
    for args in [
        json!({"ticket":"foreign","choice":key}),
        json!({"ticket":ticket,"choice":"/untrusted/Steam/config"}),
    ] {
        assert!(service.add(&profile, "bad", &[args]).is_err());
        assert!(service.prepared.is_some());
    }
    service.prepared.as_mut().unwrap().expires = Instant::now() - Duration::from_secs(1);
    assert!(service
        .add(
            &profile,
            "expired",
            &[json!({"ticket":ticket,"choice":key})]
        )
        .is_err());
    service.prepared.as_mut().unwrap().expires = Instant::now() + Duration::from_secs(60);
    service
        .add(&profile, "owned", &[json!({"ticket":ticket,"choice":key})])
        .unwrap();
    assert!(service.busy());
    assert!(service.cancel("foreign").is_err());
    let mut job = service.job.take().unwrap();
    let outcome = job.worker.take().unwrap().join().unwrap().unwrap();
    match outcome {
        Outcome::Imported(uri) => assert_eq!(uri, expected),
        _ => panic!("reuse must return an observed URI"),
    };
    assert!(service.prepared.is_none());
    assert!(service
        .add(&profile, "replay", &[json!({"ticket":ticket,"choice":key})])
        .is_err());
}
#[test]
fn steam_transport_choices_do_not_offer_offline_writes_while_client_is_running() {
    let (_root, prepared, _) = fixture();
    let offline = choices(&prepared.profiles, &[false], false);
    assert!(matches!(offline[0].mode, Mode::Offline(0)));
    let live = choices(&prepared.profiles, &[true], true);
    assert_eq!(live.len(), 2);
    assert!(matches!(live[0].mode, Mode::Reuse(0)));
    assert!(matches!(live[1].mode, Mode::Live));
    assert!(live.iter().all(|c| !matches!(c.mode, Mode::Offline(_))));
}
#[test]
fn steam_cancel_is_owned_by_the_exact_request_and_settles_the_worker() {
    let (send, receive) = std::sync::mpsc::channel();
    let mut service = Service::default();
    service
        .start("owned", move |cancel| {
            receive.recv().unwrap();
            cancelled(cancel)?;
            Ok(Outcome::Imported(String::new()))
        })
        .unwrap();
    assert!(service.cancel("foreign").is_err());
    assert!(!service.job.as_ref().unwrap().cancel.load(Ordering::Acquire));
    assert!(service.cancel("owned").is_ok());
    send.send(()).unwrap();
    let mut job = service.job.take().unwrap();
    let error = job.worker.take().unwrap().join().unwrap().err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
}
