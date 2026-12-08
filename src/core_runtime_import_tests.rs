use super::*;
use std::process::{Command, Stdio};

#[test]
fn runtime_staging_is_private_with_a_group_writable_umask() {
    let parent = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir().unwrap();
    let root = Dir::capture(parent.path()).unwrap();
    for prefix in [".nexus-import-", ".nexus-published-stage-"] {
        let stage = Stage::with_prefix(&root, prefix).unwrap();
        assert_eq!(stage.dir.fd.metadata().unwrap().mode() & 0o777, 0o700);
    }
    fs::set_permissions(parent.path(), fs::Permissions::from_mode(0o775)).unwrap();
    assert!(matches!(Dir::capture(parent.path()), Err(e) if e.to_string() == "Runtime directory permissions are unsafe"));
}

fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    fixture_marker("first")
}
pub(super) fn fixture_marker(marker: &str) -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let slot = tempfile::Builder::new()
        .prefix("runtime-import-owner-")
        .tempdir_in(crate::core::profiles_root())
        .unwrap();
    let profile = slot.path().join("service");
    let root = slot.path().join("runtimes");
    let source = slot.path().join("local-output");
    for p in [&profile, &root] {
        fs::DirBuilder::new().mode(0o700).create(p).unwrap();
    }
    fs::write(
        profile.join("launcher-state.json"),
        serde_json::to_vec(&json!({"settings":{"runtimeRoot":root}})).unwrap(),
    )
    .unwrap();
    let result = Command::new("/usr/bin/python3")
        .args([
            "-I",
            "-S",
            "-B",
            "-c",
            include_str!("core_runtime_import_fixture.py"),
        ])
        .arg(&source)
        .arg("nexus")
        .arg(marker)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(result.success());
    (slot, profile, root, source)
}
fn args(root: &Path, source: &Path) -> Vec<Value> {
    vec![
        json!("nexus"),
        json!(source),
        json!({"allowCachyos":false,"allowPrerelease":false}),
        json!(root),
    ]
}
fn finish(service: &mut Service) -> Value {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some((_, value)) = service.poll() {
            return value;
        }
        assert!(Instant::now() < end, "import worker timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}
#[test]
fn runtime_import_verifies_snapshot_shadow_payload_and_reuses_existing_build_without_prefix_writes()
{
    let (slot, profile, root, source) = fixture();
    let save = slot.path().join("original.sav");
    fs::write(&save, b"preserve user progress").unwrap();
    fs::write(
        root.join("current.json"),
        b"preserve original global runtime selection",
    )
    .unwrap();
    let mut service = Service::default();
    service
        .start(&profile, "first", &args(&root, &source))
        .unwrap();
    let result = finish(&mut service);
    assert_eq!(result["success"], true, "{result}");
    assert_eq!(result["committed"], true);
    assert_eq!(result["durability"], "confirmed");
    let current = root.join("variants/nexus/current.json");
    let before = fs::read(&current).unwrap();
    let pointer: Value = serde_json::from_slice(&before).unwrap();
    assert_eq!(pointer["local"], true);
    assert_eq!(pointer["promotable"], false);
    let resolved = crate::core_runtime::managed(&root, "nexus").unwrap();
    let inode = fs::metadata(&resolved.root).unwrap().ino();
    service
        .start(&profile, "repeat", &args(&root, &source))
        .unwrap();
    let repeated = finish(&mut service);
    assert_eq!(repeated["success"], true, "{repeated}");
    assert_eq!(fs::metadata(&resolved.root).unwrap().ino(), inode);
    assert_eq!(fs::read(&current).unwrap(), before);
    assert_eq!(fs::read(&save).unwrap(), b"preserve user progress");
    assert_eq!(
        fs::read(root.join("current.json")).unwrap(),
        b"preserve original global runtime selection"
    );
    assert!(fs::read_dir(root.join("variants/nexus/preserved"))
        .unwrap()
        .next()
        .is_some());

    let private = slot.path().join("private-user-data");
    let data = private.join("data");
    fs::DirBuilder::new().mode(0o700).create(&private).unwrap();
    fs::create_dir(&data).unwrap();
    fs::set_permissions(&data, fs::Permissions::from_mode(0o775)).unwrap();
    let game = json!({"id":"game","runtimePrefixDataRoot":data});
    let context = crate::core_runtime::capture(&root, Some(&data), &game).unwrap();
    assert_eq!(context.runtime.root, resolved.root);
    assert_eq!(context.paths.compatibility, data.join("compatdata/game"));
    assert!(!data.join("compatdata").exists());
    fs::set_permissions(&data, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(crate::core_runtime::capture(&root, Some(&data), &game).is_err());
}
#[test]
fn runtime_import_rejects_published_provenance_and_modified_local_inventory_before_publication() {
    let (_slot, profile, root, source) = fixture();
    let candidate = source.join("candidate.json");
    let original = fs::read(&candidate).unwrap();
    let mut v: Value = serde_json::from_slice(&original).unwrap();
    v["runId"] = json!("123");
    fs::write(&candidate, serde_json::to_vec(&v).unwrap()).unwrap();
    let mut service = Service::default();
    service
        .start(&profile, "not-local", &args(&root, &source))
        .unwrap();
    let result = finish(&mut service);
    assert_eq!(result["success"], false);
    assert_eq!(result["committed"], false);
    assert!(!root.join("variants/nexus/current.json").exists());
    fs::write(&candidate, original).unwrap();
    let binary = source.join("nexus-runtime-11.0-gaaaaaaaa-x86_64.tar.xz");
    fs::write(binary, b"corrupt local build output").unwrap();
    service
        .start(&profile, "corrupt", &args(&root, &source))
        .unwrap();
    let result = finish(&mut service);
    assert_eq!(result["success"], false);
    assert_eq!(result["committed"], false);
    assert!(!root.join("variants/nexus/current.json").exists());
}
#[test]
fn runtime_import_cancel_is_scoped_and_shared_root_reservation_precedes_async_work() {
    let (_slot, profile, root, source) = fixture();
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(root.join(".nexus-runtime.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let mut service = Service::default();
    assert!(service
        .start(&profile, "blocked", &args(&root, &source))
        .is_err());
    drop(lock);
    service
        .start(&profile, "own", &args(&root, &source))
        .unwrap();
    assert!(service.cancel("foreign").is_err());
    assert!(service.cancel("own").is_ok());
    let result = finish(&mut service);
    assert_eq!(result["success"], false);
    assert_eq!(result["committed"], false);
    assert!(!root.join("variants/nexus/current.json").exists());
}

#[test]
fn runtime_import_rejects_unmatched_manifest_identity_and_newer_sdk_requirement() {
    for marker in ["bad-build-id", "new-sdk"] {
        let (_slot, profile, root, source) = fixture_marker(marker);
        let mut service = Service::default();
        service
            .start(&profile, marker, &args(&root, &source))
            .unwrap();
        let result = finish(&mut service);
        assert_eq!(result["success"], false, "{marker}: {result}");
        assert_eq!(result["committed"], false);
        assert!(!root.join("variants/nexus/current.json").exists());
    }
}

#[test]
fn runtime_receipt_publication_is_atomic_no_clobber_and_matches_original_field_order() {
    let root = tempfile::Builder::new()
        .prefix("runtime-receipt-")
        .tempdir_in(crate::core::profiles_root())
        .unwrap();
    let dir = Dir::capture(root.path()).unwrap();
    let canonical = json!({"schema":1,"family":"nexus","sourceRepository":"repository","buildId":"build","manifestSha256":"manifest","sourceCommit":"source"});
    let bytes = receipt_bytes(&canonical, false).unwrap();
    assert_eq!(std::str::from_utf8(&bytes).unwrap(),"{\"schema\":1,\"family\":\"nexus\",\"sourceRepository\":\"repository\",\"buildId\":\"build\",\"manifestSha256\":\"manifest\",\"sourceCommit\":\"source\"}\n");
    dir.immutable("receipt.json", &bytes).unwrap();
    dir.immutable("receipt.json", &bytes).unwrap();
    assert!(dir.immutable("receipt.json", b"different").is_err());
    assert_eq!(dir.read("receipt.json", 4096).unwrap(), bytes);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn runtime_inventory_is_fast_metadata_not_launch_integrity_authority(){
 let(_slot,profile,root,source)=fixture();let mut service=Service::default();service.start(&profile,"inventory",&args(&root,&source)).unwrap();assert_eq!(finish(&mut service)["success"],true);
 let runtime=crate::core_runtime::managed(&root,"nexus").unwrap();let original=fs::read(runtime.root.join("files/bin/wine.nexus-original")).unwrap();fs::write(runtime.root.join("files/bin/wine.nexus-original"),b"inert changed bytes").unwrap();
 let inventory=crate::core_runtime::families(&root);assert_eq!(inventory["payloadVerified"],false);assert_eq!(inventory["variants"][0]["id"],"nexus");assert!(crate::core_runtime::select(&root,"nexus").is_err(),"Inventory never bypasses full launch verification");
 fs::write(runtime.root.join("files/bin/wine.nexus-original"),original).unwrap();assert!(crate::core_runtime::select(&root,"nexus").is_ok());
}

#[test]
fn guarded_runtime_rollback_only_switches_the_verified_family() {
    let (slot,profile,root,source)=fixture();
    let mut service=Service::default();service.start(&profile,"one",&args(&root,&source)).unwrap();
    let one=finish(&mut service);assert_eq!(one["success"],true,"{one}");
    let before=fs::read(root.join("variants/nexus/current.json")).unwrap();
    let other=slot.path().join("other-source");
    assert!(Command::new("/usr/bin/python3").args(["-I","-S","-B","-c",include_str!("core_runtime_import_fixture.py")]).arg(&other).args(["nexus","second"]).status().unwrap().success());
    service.start(&profile,"two",&args(&root,&other)).unwrap();let two=finish(&mut service);assert_eq!(two["success"],true,"{two}");assert_ne!(one["buildId"],two["buildId"]);
    let save=slot.path().join("only-save");fs::write(&save,b"save sentinel").unwrap();
    let current=root.join("variants/nexus/current.json");let after=fs::read(&current).unwrap();
    let view=rollback::review(&profile,"nexus").unwrap();assert_eq!(view["previous"],one["buildId"]);
    assert!(rollback::review(&profile,"nexus-cachyos").is_err());
    service.start_rollback(&profile,"stale","nexus",&"0".repeat(64)).unwrap();assert_eq!(finish(&mut service)["committed"],false);
    assert_eq!(fs::read(&current).unwrap(),after);
    service.start_rollback(&profile,"apply","nexus",view["review"].as_str().unwrap()).unwrap();let result=finish(&mut service);
    assert_eq!(result["success"],true,"{result}");assert_eq!(fs::read(&current).unwrap(),before);
    assert_eq!(fs::read(&save).unwrap(),b"save sentinel");
    assert_eq!(rollback::review(&profile,"nexus").unwrap()["previous"],two["buildId"]);
}
