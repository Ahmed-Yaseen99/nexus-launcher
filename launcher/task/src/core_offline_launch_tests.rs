use super::*;
use serde_json::json;

fn fixture() -> (tempfile::TempDir, std::path::PathBuf, File) {
    let slot = tempfile::Builder::new()
        .prefix("offline-launch-fixture-")
        .tempdir_in(crate::core::profiles_root())
        .unwrap();
    let profile = slot.path().join("service");
    use std::os::unix::fs::MetadataExt;
    let uid = std::fs::metadata("/proc/self").unwrap().uid();
    let lease = crate::core::ensure_profile_directory(&profile, uid).unwrap();
    lease.try_lock().unwrap();
    (slot, profile, lease)
}
fn auth(store: &str, player: &str) -> Value {
    json!({"stored":true,"username":store,"player":player,"running":false})
}
fn process(access: &Access) -> Value {
    let mut inert = Command::new("/usr/bin/python3");
    inert
        .env_clear()
        .env("XODUS_FORCE_OFFLINE", "stale")
        .env("XODUS_OFFLINE_IDENTITY", "force-reuse")
        .env("XODUS_ACCOUNT_HASH", "wrong-account");
    inert.args(["-I","-B","-c",r#"import json, os, sys; print(json.dumps({'args':sys.argv[1:], 'force':os.getenv('XODUS_FORCE_OFFLINE'), 'identity':os.getenv('XODUS_OFFLINE_IDENTITY'), 'account':os.getenv('XODUS_ACCOUNT_HASH')}))"#]);
    inert.args(["run", "/inert-game", "/inert-wine"]);
    access.apply(&mut inert);
    let output = inert.output().unwrap();
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn offline_launch_online_populates_only_confirmed_account_cache_and_forwards_no_identity_assertion()
{
    let (_slot, profile, lease) = fixture();
    let cache = Cache::under_lease(&profile, &lease).unwrap();
    let auth = auth("fixture-store", "fixture-player");
    let online = Access::select(LaunchNetwork::Online, true, &auth, &cache, |store| {
        assert_eq!(store, "fixture-store");
        Ok(true)
    })
    .unwrap();
    assert!(online.online_services());
    let folder = cache.attached("fixture-store").unwrap().unwrap();
    let args = process(&online);
    assert_eq!(
        args["args"],
        json!([
            "run",
            "/inert-game",
            "/inert-wine",
            "--license-cache",
            folder.licence_folder()
        ])
    );
    assert_eq!(
        args["account"],
        folder.identity_key("fixture-player").unwrap()
    );
    assert!(args["force"].is_null() && args["identity"].is_null());

    let offline = Access::select(LaunchNetwork::Offline, true, &auth, &cache, |_| {
        panic!("Offline launch must not request designation")
    })
    .unwrap();
    assert!(!offline.online_services());
    let args = process(&offline);
    assert_eq!(
        args["args"],
        json!([
            "run",
            "/inert-game",
            "/inert-wine",
            "--license-cache",
            folder.licence_folder(),
            "--offline"
        ])
    );
    assert_eq!(args["force"], "1");
    assert!(args["identity"].is_null());
    assert_eq!(
        args["account"],
        folder.identity_key("fixture-player").unwrap()
    );
    offline
        .verify(&cache, &auth, offline.cache.as_ref().unwrap())
        .unwrap();
    cache.observe_designation("fixture-store", false).unwrap();
    assert!(offline
        .verify(&cache, &auth, offline.cache.as_ref().unwrap())
        .is_err());
    eprintln!("[offline-launch] online-and-offline-argv-observed=true no-designation-network-offline=true no-cloud-or-invite-services-offline=true SDK-only-identity-authority=true");
}

#[test]
fn offline_launch_rejects_missing_cache_wrong_store_player_and_incompatible_runtime() {
    let (_slot, profile, lease) = fixture();
    let cache = Cache::under_lease(&profile, &lease).unwrap();
    let first = auth("a", "player-a");
    let other = auth("b", "player-a");
    let never = |_: &str| panic!("Offline admission must not query Microsoft");
    assert!(Access::select(LaunchNetwork::Offline, true, &first, &cache, never).is_err());
    cache.prepare_online("a").unwrap();
    assert!(Access::select(LaunchNetwork::Offline, true, &other, &cache, never).is_err());
    assert!(Access::select(LaunchNetwork::Offline, false, &first, &cache, never).is_err());
    let selected = Access::select(LaunchNetwork::Offline, true, &first, &cache, never).unwrap();
    assert!(selected
        .verify(
            &cache,
            &auth("a", "player-b"),
            selected.cache.as_ref().unwrap()
        )
        .is_err());
    assert!(Access::select(
        LaunchNetwork::Offline,
        true,
        &json!({"stored":false,"player":"player-a"}),
        &cache,
        never
    )
    .is_err());
}

#[test]
fn offline_launch_failed_or_disabled_designation_keeps_normal_online_args_and_never_uses_stale_env()
{
    let (_slot, profile, lease) = fixture();
    let cache = Cache::under_lease(&profile, &lease).unwrap();
    let auth = auth("a", "player-a");
    let unknown = Access::select(LaunchNetwork::Unknown, true, &auth, &cache, |_| {
        panic!("Unknown connectivity must not select cached mode")
    })
    .unwrap();
    let failed = Access::select(LaunchNetwork::Online, true, &auth, &cache, |_| {
        Err(invalid("inert service timeout"))
    })
    .unwrap();
    assert!(!cache.has_generation().unwrap());
    cache.prepare_online("a").unwrap();
    let disabled =
        Access::select(LaunchNetwork::Online, true, &auth, &cache, |_| Ok(false)).unwrap();
    assert!(!cache.has_generation().unwrap());
    for access in [unknown, failed, disabled] {
        let args = process(&access);
        assert!(access.online_services());
        assert_eq!(
            args,
            json!({"args":["run","/inert-game","/inert-wine"],"force":null,"account":null,"identity":null})
        );
    }
    assert!(
        matches!(Access::select(LaunchNetwork::Online,true,&auth,&cache,|_|Err(io::ErrorKind::Interrupted.into())),
        Err(error) if error.kind()==io::ErrorKind::Interrupted)
    );
}
