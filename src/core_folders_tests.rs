use super::*;
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
fn profile() -> (tempfile::TempDir, std::path::PathBuf) {
    let root = tempfile::Builder::new()
        .prefix("folder-check-")
        .tempdir_in(crate::core::profiles_root())
        .unwrap();
    let profile = root.path().join("service");
    fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
    (root, profile)
}
#[test]
fn runtime_folder_uses_only_the_saved_canonical_directory() {
    let (root,profile)=profile();
    let settings=json!({"settings":{"runtimeRoot":profile},"games":[]});
    let opened=runtime(&settings).unwrap();
    assert_eq!(opened["folder"],json!(profile));
    assert_eq!(opened["id"],opened["folder"]);
    assert_eq!(opened["inode"],fs::metadata(&profile).unwrap().ino().to_string());
    let link=root.path().join("symlink");symlink(&profile,&link).unwrap();
    assert!(runtime(&json!({"settings":{"runtimeRoot":link}})).is_err());
    assert!(runtime(&json!({})).is_err());
}

#[test]
fn folder_import_keeps_directory_identity_even_when_payload_is_incomplete() {
    let (_root, profile) = profile();
    let path = profile.join("incomplete-game");
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    fs::write(path.join("original.sav"), b"preserve fixture progress").unwrap();
    let info = fs::metadata(&path).unwrap();
    let game = json!({"id":"0123456789abcdef","origin":"import","path":path,"installState":"incomplete","importIdentity":{"device":info.dev(),"inode":info.ino()}});
    let before = game.clone();
    let result = game_folder(&profile, &game);
    assert_eq!(result["folder"], json!(path));
    assert_eq!(result["device"], info.dev().to_string());
    assert_eq!(result["inode"], info.ino().to_string());
    assert_eq!(game, before);
    assert_eq!(
        fs::read(path.join("original.sav")).unwrap(),
        b"preserve fixture progress"
    );
}
fn game_folder(profile: &Path, value: &Value) -> Value {
    super::game(profile, value).unwrap()
}
#[test]
fn folder_import_rejects_replaced_directory_symlink_and_unknown_identity() {
    let (_root, profile) = profile();
    let path = profile.join("original-game");
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    let info = fs::metadata(&path).unwrap();
    let mut game = json!({"id":"0123456789abcdef","origin":"import","path":path,"importIdentity":{"device":info.dev(),"inode":info.ino()}});
    let backup = profile.join("kept-game");
    fs::rename(&path, &backup).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    assert!(super::game(&profile, &game).is_err());
    let linked = profile.join("linked-game");
    symlink(&backup, &linked).unwrap();
    game["path"] = json!(linked);
    assert!(super::game(&profile, &game).is_err());
    game["path"] = json!(backup);
    game["importIdentity"] = Value::Null;
    assert!(super::game(&profile, &game).is_err());
}
#[test]
fn folder_native_receipt_resolves_partial_stage_and_rejects_foreign_or_replaced_targets() {
    let (_root, profile) = profile();
    let stage = profile.join("Games/partial-game");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&stage)
        .unwrap();
    fs::write(stage.join("original.sav"), b"nonempty fixture save").unwrap();
    let owner = fs::metadata("/proc/self").unwrap().uid();
    let dir = crate::core::profile_directory(&profile, owner).unwrap();
    crate::core_install_state::Receipt::begin(
        &dir,
        owner,
        "partial-game",
        "BASE00000001",
        "BASE00000001",
        "12345678-1234-abcd-9876-123456789abc",
        "CZ",
        "Fixture",
    )
    .unwrap();
    let result = download(&profile, "partial-game").unwrap();
    assert_eq!(result["folder"], json!(stage));
    let info = fs::metadata(&stage).unwrap();
    assert_eq!(result["inode"], info.ino().to_string());
    assert!(download(&profile, "../outside").is_err());
    assert!(download(&profile, "unknown").is_err());
    let native = json!({"id":"partial-game","origin":"native","path":stage});
    assert_eq!(
        super::game(&profile, &native).unwrap()["inode"],
        result["inode"]
    );
    symlink(
        profile.join("rust-install-partial-game.json"),
        profile.join("rust-install-linked.json"),
    )
    .unwrap();
    assert!(download(&profile, "linked").is_err());
    let backup = profile.join("Games/retained-original");
    fs::rename(&stage, &backup).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&stage).unwrap();
    assert!(download(&profile, "partial-game").is_err());
    assert_eq!(
        fs::read(backup.join("original.sav")).unwrap(),
        b"nonempty fixture save"
    );
}

#[test]
fn browse_saves_resolves_the_saved_named_proton_prefix_without_runtime_or_writes() {
    let (_slot, profile) = profile();
    let data = profile.join("user data");
    let compat = data.join("compatdata/Fixture Game");
    let pfx = compat.join("pfx");
    let save = pfx.join("drive_c/users/steamuser/Saved Games/original.sav");
    fs::DirBuilder::new().recursive(true).mode(0o700).create(save.parent().unwrap()).unwrap();
    fs::write(&save, b"fixture save bytes").unwrap();
    let binding = compat.join(".nexus-runtime-family.json");
    fs::write(&binding, br#"{"schema":4,"layout":"named","gameId":"fixture-game","name":"Fixture Game"}"#).unwrap();
    fs::set_permissions(binding, fs::Permissions::from_mode(0o600)).unwrap();
    let mut game = json!({"id":"fixture-game","runtimePrefixDataRoot":data,"runtimePrefixIdentity":{"layout":"named","name":"Fixture Game"}});
    let projected = saves(&json!({"settings":{}}), &game).unwrap();
    assert_eq!(projected["id"], "fixture-game");
    assert_eq!(projected["folder"], json!(pfx));
    assert_eq!(projected["inode"], fs::metadata(&pfx).unwrap().ino().to_string());
    assert_eq!(fs::read(save).unwrap(), b"fixture save bytes");
    fs::set_permissions(&pfx, fs::Permissions::from_mode(0o775)).unwrap();
    assert!(saves(&json!({}), &game).is_err());
    fs::set_permissions(&pfx, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&compat, fs::Permissions::from_mode(0o775)).unwrap();
    assert!(saves(&json!({}), &game).is_err());
    fs::set_permissions(&compat, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(compat.parent().unwrap(), fs::Permissions::from_mode(0o775)).unwrap();
    assert_eq!(saves(&json!({}), &game).unwrap()["folder"], json!(pfx));
    game["id"] = "other-game".into();
    assert!(saves(&json!({}), &game).is_err());
}

#[test]
fn browse_saves_does_not_create_a_prefix_open_a_staged_copy_or_follow_a_link() {
    let (_slot, profile) = profile();
    let runtime = profile.join("runtimes");
    let state = json!({"settings":{"runtimeRoot":runtime}});
    let game = json!({"id":"fixture-game"});
    let compat = profile.join("compatdata/fixture-game");
    let pfx = compat.join("pfx");
    assert!(saves(&state, &game).is_err());
    assert!(!compat.exists());
    let legacy = profile.join("prefixes/fixture-game/drive_c");
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&legacy).unwrap();
    assert!(saves(&state, &game).is_err(), "legacy-only Wine save directories aren't the active Proton prefix");
    assert!(!compat.exists());
    fs::DirBuilder::new().recursive(true).mode(0o700).create(compat.join(".nexus-pending-pfx/drive_c")).unwrap();
    assert!(saves(&state, &game).is_err());
    assert!(!pfx.exists());
    symlink(compat.join(".nexus-pending-pfx"), &pfx).unwrap();
    assert!(saves(&state, &game).is_err());
    assert!(fs::symlink_metadata(&pfx).unwrap().is_symlink());
}
