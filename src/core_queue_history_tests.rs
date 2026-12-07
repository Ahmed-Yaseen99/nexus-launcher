use super::*;
use std::os::unix::fs::DirBuilderExt;
fn fixture() -> (tempfile::TempDir, std::path::PathBuf) {
    let root = tempfile::Builder::new()
        .prefix("queue-history-check-")
        .tempdir_in(crate::core::profiles_root())
        .unwrap();
    let profile = root.path().join("service");
    fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
    let owner = fs::metadata("/proc/self").unwrap().uid();
    let dir = profile_directory(&profile, owner).unwrap();
    for (id, paused) in [("failed-stage", false), ("paused-stage", true)] {
        let stage = profile.join("Games").join(id);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&stage)
            .unwrap();
        fs::write(stage.join("original.sav"), b"preserve fixture progress").unwrap();
        if paused {
            fs::write(
                stage.join(".nexus-streaming-v1.jsonl"),
                b"inert checkpoint fixture",
            )
            .unwrap();
        }
        crate::core_install_state::Receipt::begin(
            &dir,
            owner,
            id,
            "BASE00000001",
            "BASE00000001",
            "12345678-1234-abcd-9876-123456789abc",
            "CZ",
            "Fixture",
        )
        .unwrap();
    }
    let base = profile.join("original-import");
    fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
    fs::write(base.join("MicrosoftGame.config"),"<Game><Identity Name=\"Fixture.Base\" Publisher=\"Fixture\" Version=\"1.0.0.0\"/><ExecutableList><Executable Name=\"Game.exe\" TargetDeviceFamily=\"PC\"/></ExecutableList></Game>").unwrap();
    fs::write(base.join("Game.exe"), b"MZ inert fixture").unwrap();
    fs::write(
        base.join(".xodus-streaming.msixvc"),
        b"inert fixture container",
    )
    .unwrap();
    let game = crate::core_import::inspect(&base).unwrap();
    fs::write(
        profile.join("launcher-state.json"),
        serde_json::to_vec(&json!({"games":[game]})).unwrap(),
    )
    .unwrap();
    (root, profile)
}
fn ids(view: &Value) -> Vec<&str> {
    view["downloads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect()
}
#[test]
fn queue_history_removes_only_visibility_and_preserves_library_receipt_and_payload() {
    let (_root, profile) = fixture();
    let before = crate::core::snapshot(&profile).unwrap();
    assert!(ids(&before).contains(&"failed-stage"));
    assert!(ids(&before).contains(&"paused-stage"));
    assert_eq!(before["games"].as_array().unwrap().len(), 1);
    let receipt = fs::read(profile.join("rust-install-failed-stage.json")).unwrap();
    let (rows, count) = change(&profile, &[], Some("failed-stage")).unwrap();
    assert_eq!(count, 1);
    assert!(!rows.iter().any(|r| r["id"] == "failed-stage"));
    assert!(rows.iter().any(|r| r["id"] == "paused-stage"));
    let after = crate::core::snapshot(&profile).unwrap();
    assert!(!ids(&after).contains(&"failed-stage"));
    assert_eq!(before["games"], after["games"]);
    assert_eq!(
        fs::read(profile.join("rust-install-failed-stage.json")).unwrap(),
        receipt
    );
    assert_eq!(
        fs::read(profile.join("Games/failed-stage/original.sav")).unwrap(),
        b"preserve fixture progress"
    );
    assert_eq!(
        fs::metadata(profile.join(NAME)).unwrap().mode() & 0o777,
        0o600
    );
}
#[test]
fn queue_history_new_receipt_version_reappears_even_when_stage_id_and_bytes_are_reused() {
    let (_root, profile) = fixture();
    change(&profile, &[], Some("failed-stage")).unwrap();
    let file = profile.join("rust-install-failed-stage.json");
    let bytes = fs::read(&file).unwrap();
    let owner = fs::metadata("/proc/self").unwrap().uid();
    let dir = profile_directory(&profile, owner).unwrap();
    let old = epoch(&dir, owner, "failed-stage").unwrap();
    let mut new = tempfile::NamedTempFile::new_in(&profile).unwrap();
    new.write_all(&bytes).unwrap();
    new.as_file().sync_all().unwrap();
    new.persist(&file).unwrap();
    assert_ne!(epoch(&dir, owner, "failed-stage").unwrap(), old);
    assert!(ids(&crate::core::snapshot(&profile).unwrap()).contains(&"failed-stage"));
    assert_eq!(
        fs::read(profile.join("Games/failed-stage/original.sav")).unwrap(),
        b"preserve fixture progress"
    );
}
#[test]
fn queue_history_clear_preserves_paused_active_and_unrelated_ephemeral_entries() {
    let (_root, profile) = fixture();
    let cached = vec![
        json!({"id":"queued-transient","status":"queued"}),
        json!({"id":"early-failure","status":"failed"}),
        json!({"id":"cancelled-transient","status":"cancelled"}),
    ];
    assert!(change(&profile, &cached, Some("paused-stage")).is_err());
    assert!(change(&profile, &cached, Some("queued-transient")).is_err());
    assert!(change(&profile, &cached, Some("missing")).is_err());
    assert!(!profile.join(NAME).exists());
    let (rows, count) = change(&profile, &cached, Some("early-failure")).unwrap();
    assert_eq!(count, 1);
    assert!(rows.iter().any(|r| r["id"] == "cancelled-transient"));
    assert!(!profile.join(NAME).exists());
    let (rows, count) = change(&profile, &cached, None).unwrap();
    assert_eq!(count, 3);
    assert!(rows.iter().any(|r| r["id"] == "paused-stage"));
    assert!(rows.iter().any(|r| r["id"] == "queued-transient"));
    assert!(!rows.iter().any(|r| r["id"] == "failed-stage"
        || r["id"] == "early-failure"
        || r["id"] == "cancelled-transient"));
}
#[test]
fn dismiss_interrupted_standalone_download_keeps_the_checkpoint_and_protected_payload() {
    let (_root,profile)=fixture();
    let id="paused-stage";
    let stage=profile.join("Games").join(id);
    let path=stage.to_str().unwrap();
    let review=interrupted_review(&profile,id).unwrap();
    let receipt_path=profile.join("rust-install-paused-stage.json");
    let receipt=fs::read(&receipt_path).unwrap();
    let checkpoint=fs::read(stage.join(".nexus-streaming-v1.jsonl")).unwrap();
    let view=crate::core::snapshot(&profile).unwrap();
    let row=view["downloads"].as_array().unwrap().iter().find(|row|row["id"]==id).unwrap();
    assert!(interrupted_base(row));
    let mut queued=row.clone();queued["queuedRecovery"]=true.into();
    assert!(!interrupted_base(&queued));
    assert!(dismiss_interrupted(&profile,id,path,"stale").is_err());
    assert!(dismiss_interrupted(&profile,id,"/different",&review).is_err());
    assert!(dismiss_interrupted(&profile,"failed-stage",path,&interrupted_review(&profile,"failed-stage").unwrap()).is_err());
    assert!(!profile.join(NAME).exists());
    dismiss_interrupted(&profile,id,path,&review).unwrap();
    let reopened=crate::core::snapshot(&profile).unwrap();
    assert!(!ids(&reopened).contains(&id));
    assert!(ids(&crate::core::snapshot_including_hidden(&profile).unwrap()).contains(&id),"The retained checkpoint must still protect overlapping folder operations");
    assert!(ids(&reopened).contains(&"failed-stage"));
    assert_eq!(view["games"],reopened["games"]);
    assert_eq!(fs::read(&receipt_path).unwrap(),receipt);
    assert_eq!(fs::read(stage.join(".nexus-streaming-v1.jsonl")).unwrap(),checkpoint);
    assert_eq!(fs::read(stage.join("original.sav")).unwrap(),b"preserve fixture progress");
    let mut replacement=tempfile::NamedTempFile::new_in(&profile).unwrap();
    replacement.write_all(&receipt).unwrap();replacement.persist(&receipt_path).unwrap();
    assert!(ids(&crate::core::snapshot(&profile).unwrap()).contains(&id));
    assert!(dismiss_interrupted(&profile,id,path,&review).is_err());
}
#[test]
fn queue_history_corrupt_foreign_file_and_busy_profile_are_never_overwritten() {
    let (_root, profile) = fixture();
    let owner = fs::metadata("/proc/self").unwrap().uid();
    let dir = profile_directory(&profile, owner).unwrap();
    dir.try_lock().unwrap();
    assert!(change(&profile, &[], None).is_err());
    drop(dir);
    fs::write(profile.join(NAME), b"unrelated fixture file").unwrap();
    assert!(change(&profile, &[], None).is_err());
    assert_eq!(
        fs::read(profile.join(NAME)).unwrap(),
        b"unrelated fixture file"
    );
    assert!(ids(&crate::core::snapshot(&profile).unwrap()).contains(&"failed-stage"));
}
