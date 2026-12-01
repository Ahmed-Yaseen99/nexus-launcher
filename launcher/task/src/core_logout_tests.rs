use super::*;
use std::{
    cell::Cell,
    process::{Command, Stdio},
};

fn auth(store: Option<&str>, player: Option<&str>) -> Value {
    json!({"stored":store.is_some(),"username":store,"player":player,"running":false})
}

#[test]
fn logout_validates_exact_store_and_player_before_any_change() {
    let expected = Roles::request(&[json!("inert store"), json!("inert player")]).unwrap();
    let never = || panic!("No file or SDK action may follow a stale scope");
    for observed in [
        auth(None, Some("inert player")),
        auth(Some("inert store"), Some("other player")),
        auth(Some("different store"), Some("inert player")),
        json!({"stored":null}),
        json!({"stored":true,"username":"inert store","player":"inert player","running":true}),
    ] {
        for mode in [Mode::Device, Mode::Player] {
            assert!(apply(
                mode,
                &expected,
                || Ok(observed.clone()),
                never,
                never,
                never
            )
            .is_err());
        }
    }
    for bad in [
        vec![],
        vec![Value::Null, Value::Null],
        vec![json!(true), Value::Null],
        vec![json!("two\nlines"), Value::Null],
        vec![json!(" with leading space"), Value::Null],
        vec![
            json!("inert store"),
            Value::Null,
            json!("no third argument"),
        ],
    ] {
        assert!(Mode::request(&bad).is_none());
    }
    let player_only = Roles::observed(&auth(None, Some("player-only"))).unwrap();
    assert!(player_only.active());
    assert_eq!(
        Mode::request(&[Value::Null, json!("player-only"), json!(true)]),
        Some((Mode::Player, player_only))
    );
    assert!(Mode::request(&[json!("inert store"), Value::Null, json!(true)]).is_none());
    assert!(Mode::request(&[json!("inert store"), json!("inert player"), json!(false)]).is_none());
}

#[test]
fn logout_retires_an_inert_cache_before_the_exact_sdk_action_and_verifies_both_roles() {
    let slot = tempfile::Builder::new()
        .prefix("logout-fixture-")
        .tempdir_in(crate::core::profiles_root())
        .unwrap();
    let profile = slot.path().join("service");
    let uid = fs::metadata("/proc/self").unwrap().uid();
    let lease = crate::core::ensure_profile_directory(&profile, uid).unwrap();
    lease.try_lock().unwrap();
    let cache = Cache::under_lease(&profile, &lease).unwrap();
    let previous = cache.prepare_online("inert store").unwrap();
    let inert = previous.licence_folder().join("inert.json");
    fs::write(&inert, b"prior fixture").unwrap();
    let save = profile.join("save-marker.txt");
    fs::write(&save, b"keep this save fixture").unwrap();
    let observed = auth(Some("inert store"), Some("inert player"));
    let expected = Roles::observed(&observed).unwrap();
    let calls = Cell::new(0);
    let run = apply(
        Mode::Device,
        &expected,
        || Ok(observed),
        || Ok(()),
        || cache.observe_account(None),
        || {
            assert!(cache.attached("inert store").unwrap().is_none());
            calls.set(calls.get() + 1);
            let mut command = Command::new("/usr/bin/python3");
            command
                .env_clear()
                .args([
                    "-I",
                    "-B",
                    "-c",
                    "import sys; assert sys.argv[1:] == ['logout', '--device']",
                ])
                .args(Mode::Device.sdk_args())
                .stdout(Stdio::piped());
            core_account::read_bounded(&mut command, 1024, Duration::from_secs(3)).map(|_| ())
        },
    );
    assert!(settle(Mode::Device, &expected, run, Ok(auth(None, None)))
        .1
        .is_ok());
    assert_eq!(calls.get(), 1);
    assert!(settle(
        Mode::Device,
        &expected,
        Ok(()),
        Ok(auth(None, Some("remaining player")))
    )
    .1
    .is_err());
    assert!(settle(
        Mode::Device,
        &expected,
        Ok(()),
        Ok(auth(Some("remaining store"), None))
    )
    .1
    .is_err());
    assert!(
        settle(Mode::Device, &expected, Ok(()), Err(invalid("unreadable")))
            .1
            .is_err()
    );
    assert!(settle(
        Mode::Device,
        &expected,
        Err(invalid("partial cleanup")),
        Ok(auth(None, None))
    )
    .1
    .is_err());
    assert_eq!(fs::read(inert).unwrap(), b"prior fixture");
    assert_eq!(fs::read(save).unwrap(), b"keep this save fixture");
    eprintln!("[logout] exact-device-argv=true cache-retired-first=true verifies-both-active-roles=true unrelated-save-unchanged=true");
}

#[test]
fn logout_player_preserves_store_and_licence_generation() {
    let slot = tempfile::Builder::new()
        .prefix("logout-player-fixture-")
        .tempdir_in(crate::core::profiles_root())
        .unwrap();
    let profile = slot.path().join("service");
    let uid = fs::metadata("/proc/self").unwrap().uid();
    let lease = crate::core::ensure_profile_directory(&profile, uid).unwrap();
    lease.try_lock().unwrap();
    let cache = Cache::under_lease(&profile, &lease).unwrap();
    let generation = cache.prepare_online("inert store").unwrap();
    let retained = generation.licence_folder().join("inert.json");
    fs::write(&retained, b"keep lease fixture").unwrap();
    let existing = auth(Some("inert store"), Some("inert player"));
    let expected = Roles::observed(&existing).unwrap();
    let mode = Mode::Player;
    let scoped = Cell::new(false);
    let result = apply(
        mode,
        &expected,
        || Ok(existing),
        || {
            scoped.set(true);
            Ok(())
        },
        || panic!("Player-only logout must not retire the Store cache"),
        || {
            assert!(scoped.get());
            let mut child = Command::new("/usr/bin/python3");
            child.env_clear().stdout(Stdio::piped()).args([
                "-I",
                "-B",
                "-c",
                "import sys; assert sys.argv[1:] == ['logout', '--player']",
            ]);
            core_account::read_bounded(child.args(mode.sdk_args()), 1024, Duration::from_secs(3))
                .map(|_| ())
        },
    );
    let (_, result) = settle(mode, &expected, result, Ok(auth(Some("inert store"), None)));
    assert!(result.is_ok());
    assert_eq!(fs::read(&retained).unwrap(), b"keep lease fixture");
    assert!(generation.same(&cache.attached("inert store").unwrap().unwrap()));
    for after in [
        auth(Some("other store"), None),
        auth(None, None),
        auth(Some("inert store"), Some("remaining player")),
    ] {
        assert!(settle(mode, &expected, Ok(()), Ok(after)).1.is_err());
    }
    let player_only = Roles::observed(&auth(None, Some("inert player"))).unwrap();
    assert!(settle(mode, &player_only, Ok(()), Ok(auth(None, None)))
        .1
        .is_ok());
    eprintln!("[logout-player] exact-player-argv=true Store-role-must-remain=true offline-generation-and-fixture-byte-identical=true");
}
