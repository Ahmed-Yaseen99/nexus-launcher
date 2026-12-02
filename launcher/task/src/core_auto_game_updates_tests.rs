//! Focused safety tests for opt-in automatic installed-game updates. Every
//! fixture game is an inert directory: no Store request, worker or download is
//! started, and the tests only inspect the guarded queue request.
use super::*;
use serde_json::json;
use std::path::PathBuf;

const BASE: &str = "9NJDD0JGPP2Q";
const INSTALLED: &str = "1.0.0.0";
const LATEST: &str = "2.0.0.0";

fn now() -> chrono::DateTime<chrono::Utc> { chrono::Utc::now() }

fn game() -> Value {
    json!({"id":"fixture-game","title":"Fixture","path":"/inert/fixture-game","storeId":BASE,
        "installedVersion":INSTALLED,"installState":"ready"})
}

fn row(checked: chrono::DateTime<chrono::Utc>) -> Value {
    json!({"checking":false,"checkedAt":checked.to_rfc3339(),"latestVersion":LATEST,"available":true,
        "path":"/inert/fixture-game","installedVersion":INSTALLED})
}

fn snapshot(opt_in: Option<bool>) -> Value {
    let mut settings = json!({"firstRunCompleted":true});
    if let Some(value) = opt_in { settings[crate::core_settings::AUTO_GAME_UPDATES] = json!(value); }
    json!({"settings":settings,
        "auth":{"stored":true,"running":false,"username":"fixture-store"},
        "credentialStore":{"provider":"portable"},
        "gameOperation":{"status":"complete"},
        "games":[game()],"downloads":[],
        "gameUpdates":{"fixture-game":row(now())}})
}

#[test]
fn setting_defaults_to_false_and_needs_an_explicit_stored_true() {
    assert_eq!(crate::core_settings::AUTO_GAME_UPDATES, "autoUpdateGames");
    assert!(crate::core_settings::KEYS.contains(&crate::core_settings::AUTO_GAME_UPDATES));
    assert!(!crate::core_settings::auto_game_updates(&json!({})));
    assert!(!crate::core_settings::auto_game_updates(&json!({"autoUpdateGames":null})));
    assert!(!crate::core_settings::auto_game_updates(&json!({"autoUpdateGames":"true"})));
    assert!(!crate::core_settings::auto_game_updates(&json!({"autoUpdateGames":1})));
    assert!(!crate::core_settings::auto_game_updates(&json!({"autoUpdateGames":false})));
    assert!(crate::core_settings::auto_game_updates(&json!({"autoUpdateGames":true})));
    // The persisted snapshot exposes the preference as a plain boolean.
    assert_eq!(crate::core_settings::auto_game_updates(&json!({"autoUpdateGames":true})), true);
}

#[test]
fn expert_evidence_requires_the_exact_verified_scope_and_a_strictly_newer_version() {
    let now = now();
    let game = game();
    assert!(evidence(&game, &row(now), now));
    // Old launcher rows without an explicit path/version binding never qualify.
    let mut unbound = row(now);
    unbound.as_object_mut().unwrap().remove("path");
    assert!(!evidence(&game, &unbound, now));
    let mut unbound = row(now);
    unbound.as_object_mut().unwrap().remove("installedVersion");
    assert!(!evidence(&game, &unbound, now));
    // A reinstall or moved folder invalidates the evidence.
    let mut moved = game.clone();
    moved["path"] = json!("/inert/moved-game");
    assert!(!evidence(&moved, &row(now), now));
    // A newer installed version is a new scope, not a verified update.
    let mut reinstalled = game.clone();
    reinstalled["installedVersion"] = json!("2.0.0.0");
    assert!(!evidence(&reinstalled, &row(now), now));
    // Stale, failed, unavailable, still-checking or non-newer rows never qualify.
    assert!(!evidence(&game, &row(now - chrono::Duration::seconds(1801)), now));
    assert!(!evidence(&game, &row(now + chrono::Duration::seconds(60)), now));
    let mut failed = row(now);
    failed["error"] = json!("Update availability could not be verified");
    assert!(!evidence(&game, &failed, now));
    let mut checking = row(now);
    checking["checking"] = json!(true);
    assert!(!evidence(&game, &checking, now));
    let mut current = row(now);
    current["latestVersion"] = json!(INSTALLED);
    assert!(!evidence(&game, &current, now));
    let mut older = row(now);
    older["latestVersion"] = json!("0.9.0.0");
    assert!(!evidence(&game, &older, now));
    let mut unavailable = row(now);
    unavailable["available"] = json!(false);
    assert!(!evidence(&game, &unavailable, now));
}

#[test]
fn only_ready_eligible_games_are_candidates() {
    let now = now();
    let updates = json!({"fixture-game":row(now)});
    assert_eq!(candidates(&[game()], &updates, now), vec!["fixture-game".to_string()]);
    for (key, value) in [("installState", json!("incomplete")), ("installedVersion", json!("1.0")),
                         ("storeId", json!("not-a-product")), ("path", json!(null))] {
        let mut broken = game();
        broken[key] = value;
        assert!(candidates(&[broken], &updates, now).is_empty(), "{key} must not be an automatic candidate");
    }
    assert!(candidates(&[game()], &json!({}), now).is_empty());
}

#[test]
fn idle_requires_opt_in_idle_online_signed_in_and_a_free_queue() {
    assert!(!idle(&snapshot(None), true, true), "default false must never schedule anything");
    assert!(!idle(&snapshot(Some(false)), true, true));
    assert!(idle(&snapshot(Some(true)), true, true));
    assert!(!idle(&snapshot(Some(true)), false, true), "offline");
    assert!(!idle(&snapshot(Some(true)), true, false), "install queue or transfer busy");
    for blocked in [json!({"stored":true,"running":true,"username":"fixture-store"}),
                    json!({"stored":false,"running":false,"username":null})] {
        let mut view = snapshot(Some(true));
        view["auth"] = blocked;
        assert!(!idle(&view, true, true));
    }
    for status in ["preparing", "running", "stopping", "finalizing"] {
        let mut view = snapshot(Some(true));
        view["gameOperation"]["status"] = json!(status);
        assert!(!idle(&view, true, true), "{status} must never schedule updates");
    }
    let mut view = snapshot(Some(true));
    view["gameUpdates"]["fixture-game"]["checking"] = json!(true);
    assert!(!idle(&view, true, true), "a running verification is not settled evidence");
    let mut view = snapshot(Some(true));
    view["credentialStore"]["provider"] = json!("unavailable");
    assert!(!idle(&view, true, true));
    let mut view = snapshot(Some(true));
    view["settings"]["firstRunCompleted"] = json!(false);
    assert!(!idle(&view, true, true));
}

#[test]
fn failed_attempt_is_not_repeated_for_the_same_game_and_version() {
    let mut attempts = Attempts::default();
    assert!(attempts.admit("fixture-game",INSTALLED,LATEST));
    assert!(!attempts.admit("fixture-game",INSTALLED,LATEST));
    assert!(attempts.admit("fixture-game",INSTALLED,"3.0.0.0"));
    assert!(attempts.admit("other-game",INSTALLED,LATEST));
    for n in 0..600 {attempts.admit(&format!("game-{n}"),INSTALLED,LATEST);}
    assert_eq!(attempts.0.len(),512);
    assert!(!attempts.admit("fixture-game",INSTALLED,LATEST));
}

fn manifest(version: &str) -> String {
    format!(r#"<Game><Identity Name="Fixture.Package" Version="{version}"/><StoreId>{BASE}</StoreId><ExecutableList><Executable Name="Game.exe" TargetDeviceFamily="PC"/></ExecutableList></Game>"#)
}

/// An inert imported game, exactly the shape the queue verifies. Nothing here
/// talks to the Store or starts a worker.
fn installed_fixture() -> (tempfile::TempDir, PathBuf, Value) {
    use std::os::unix::fs::DirBuilderExt;
    let root = tempfile::Builder::new()
        .prefix("auto-game-update-test-")
        .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("private/rust-profiles"))
        .unwrap();
    let profile = root.path().join("service");
    let path = root.path().join("game");
    for directory in [&profile, &path] {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(directory).unwrap();
    }
    std::fs::write(path.join("MicrosoftGame.config"), manifest(INSTALLED)).unwrap();
    std::fs::write(path.join("Game.exe"), b"MZ inert old game").unwrap();
    std::fs::write(path.join("local.sav"), b"save stays").unwrap();
    std::fs::write(path.join(".xodus-streaming.msixvc"), b"owned container").unwrap();
    let owner = std::fs::metadata("/proc/self").unwrap().uid();
    let dir = crate::core::profile_directory(&profile, owner).unwrap();
    let game = crate::core_import::inspect(&path).unwrap();
    let id=game["id"].as_str().unwrap().to_owned();
    crate::core_import::save(&dir, &json!({"games":[game],"settings":{"autoUpdateGames":true,"market":"US","firstRunCompleted":true}})).unwrap();
    let game = crate::core::snapshot(&profile).unwrap()["games"].as_array().unwrap().iter().find(|row|row["id"]==id).unwrap().clone();
    (root, profile, game)
}

fn verified_snapshot(game: &Value) -> Value {
    let mut view = snapshot(Some(true));
    view["games"] = json!([game]);
    let mut evidence = row(now());
    evidence["path"] = game["path"].clone();
    evidence["installedVersion"] = game["installedVersion"].clone();
    view["gameUpdates"] = json!({(game["id"].as_str().unwrap()):evidence});
    view
}

#[test]
fn verified_candidate_is_queued_once_through_the_owned_guarded_queue() {
    let (_root, profile, game) = installed_fixture();
    let view = verified_snapshot(&game);
    let before = std::fs::read(Path::new(game["path"].as_str().unwrap()).join("local.sav")).unwrap();
    let mut attempts = Attempts::default();
    let mut waiting=Waiting::default();
    let rows=[json!({"kind":"update","gameId":"fuzion","status":"paused","recovered":true}),json!({"kind":"install","status":"completed"})];
    let ready = || Ready{configured:"US", account:"fixture-store", rows:&rows};
    assert!(schedule(&profile,&view,ready(),&mut waiting,&mut attempts,now()));
    // The request is the ordinary guarded update request, not a download.
    let mut queued=Vec::new();waiting.project(&mut queued);
    let row = queued.iter().find(|row|row["kind"]=="update").expect("guarded update request").clone();
    assert_eq!(row["gameId"], game["id"]);
    assert_eq!(row["status"], "queued");
    assert_eq!(row["waiting"], true);
    assert_eq!(row["productId"], BASE);
    // The game itself and its saves are untouched; no worker was started.
    assert_eq!(std::fs::read(Path::new(game["path"].as_str().unwrap()).join("local.sav")).unwrap(), before);
    assert_eq!(crate::core::snapshot(&profile).unwrap()["games"][0]["installState"], "ready");
}

#[test]
fn a_queued_request_is_never_duplicated_on_the_next_tick() {
    let (_root, profile, game) = installed_fixture();
    let view = verified_snapshot(&game);
    let mut attempts = Attempts::default();
    let mut waiting=Waiting::default();
    let rows=[json!({"kind":"update","gameId":"fuzion","status":"paused","recovered":true}),json!({"kind":"install","status":"completed"})];
    let ready = || Ready{configured:"US", account:"fixture-store", rows:&rows};
    assert!(schedule(&profile,&view,ready(),&mut waiting,&mut attempts,now()));
    let after_first = crate::core::snapshot(&profile).unwrap()["downloads"].clone();
    // Same verified evidence, still nothing running: the queue refuses a second
    // request for the same product and nothing new appears.
    assert!(!schedule(&profile,&view,ready(),&mut waiting,&mut attempts,now()));
    assert_eq!(crate::core::snapshot(&profile).unwrap()["downloads"], after_first);
}

#[test]
fn pending_or_failed_owned_update_receipt_blocks_a_repeat_attempt() {
    let now=now();
    let game=game();
    let view=snapshot(Some(true));
    assert!(evidence(&game,&view["gameUpdates"]["fixture-game"],now));
    for status in ["paused","failed","cancelled"] {
        let rows=[json!({"kind":"update","gameId":"fixture-game","status":status})];
        assert!(has_existing_update(&rows,"fixture-game"));
        assert!(!has_existing_update(&rows,"another-game"));
    }
}
