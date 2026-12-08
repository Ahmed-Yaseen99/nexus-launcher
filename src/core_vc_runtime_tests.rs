use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};

#[test]
fn private_prerequisite_cache_accepts_the_contained_group_writable_data_root() {
    let private = tempfile::Builder::new().permissions(fs::Permissions::from_mode(0o700)).tempdir().unwrap();
    let data = private.path().join("data");
    fs::create_dir(&data).unwrap();
    fs::set_permissions(&data, fs::Permissions::from_mode(0o775)).unwrap();
    let cache = cache_directory(&data).unwrap();
    assert_eq!(cache.metadata().unwrap().mode() & 0o777, 0o700);
    fs::set_permissions(data.join("prerequisites"), fs::Permissions::from_mode(0o775)).unwrap();
    assert!(cache_directory(&data).is_err());
}

#[test]
fn cloud_capability_requires_both_runtime_flags_untampered_modules_and_the_pinned_service() {
    let fixture=tempfile::tempdir().unwrap();let root=fixture.path();
    let dlls=["files/lib/wine/x86_64-windows/xgameruntime.dll","files/lib/wine/i386-windows/xgameruntime.dll"];
    let patch="XODUS_NEXUS_PATCH.json";
    let bind=|flags:&[&str]|{
        let mut files=serde_json::Map::new();
        let metadata=serde_json::to_vec(&json!({"features":flags})).unwrap();
        fs::write(root.join(patch),&metadata).unwrap();
        files.insert(patch.into(),json!(format!("{:x}",Sha256::digest(&metadata))));
        for name in dlls {
            let path=root.join(name);fs::create_dir_all(path.parent().unwrap()).unwrap();fs::write(path,b"inert runtime DLL").unwrap();
            files.insert(name.into(),json!(format!("{:x}",Sha256::digest(b"inert runtime DLL"))));
        }
        let manifest=serde_json::to_vec(&json!({"files":files})).unwrap();fs::write(root.join("nexus-family.json"),&manifest).unwrap();
        crate::core_runtime::Resolved{family:"nexus".into(),root:root.into(),wine:root.join("inert"),source_commit:"fixture".into(),build_id:None,
            manifest_sha256:format!("{:x}",Sha256::digest(&manifest)),prefix_schema:None,legacy:false}
    };
    let forbidden=||panic!("A missing or unverified runtime may not probe the service");
    assert_eq!(cloud_status(&bind(&[]),forbidden),"not-declared");
    assert_eq!(cloud_status(&bind(&["cloud-saves-pr28"]),forbidden),"missing-bridge");
    let mut ready=bind(&["cloud-saves-pr28","xodus-tcp-bridge-v1"]);
    assert_eq!(cloud_status(&ready,||false),"service-unverified");
    assert_eq!(cloud_status(&ready,||true),"components-verified");
    ready.legacy=true;assert_eq!(cloud_status(&ready,forbidden),"legacy-runtime");ready.legacy=false;
    fs::write(root.join(dlls[1]),b"tampered DLL").unwrap();
    assert_eq!(cloud_status(&ready,forbidden),"runtime-unverified");
    fs::write(root.join(patch),b"{}\n").unwrap();
    assert_eq!(cloud_status(&ready,forbidden),"runtime-unverified");
}

fn registry(value: &str) -> String {
    format!("WINE REGISTRY Version 2\n\n[{SECTION}] 1730000000\n\"Installed\"=dword:00000001\n\"Version\"=\"v{value}\"\n\n[Other] 1\n\"Version\"=\"99.0\"\n")
}
#[test]
fn registry_and_version_do_not_claim_readiness_from_unrelated_or_invalid_values() {
    assert_eq!(
        registry_version(&registry(VERSION)).unwrap().as_deref(),
        Some(VERSION)
    );
    assert!(at_least(VERSION, VERSION));
    assert!(at_least("14.45.0", VERSION));
    assert!(!at_least("14.42.34433.0", VERSION));
    assert!(at_least("14.44.35211", VERSION));
    for value in [
        "",
        "v14.44.35211.0",
        "14..44",
        "14.44x",
        "14.44.-1",
        "4294967296.0",
        "14.44.35211.0\n",
    ] {
        assert!(!at_least(value, VERSION), "{value:?}");
    }
    let absent = registry(VERSION).replace("dword:00000001", "dword:00000000");
    assert_eq!(registry_version(&absent).unwrap(), None);
    let wrong = registry(VERSION).replace("Runtimes\\\\x64", "Runtimes\\\\x86");
    assert_eq!(registry_version(&wrong).unwrap(), None);
    assert!(registry_version(&format!("{}{}", registry(VERSION), registry(VERSION))).is_err());
    assert!(registry_version(&registry("14..44")).is_err());
    let duplicate = registry(VERSION).replace("\n[Other]", "\n\"Version\"=\"14.99\"\n[Other]");
    assert!(registry_version(&duplicate).is_err());
}
struct Fixture {
    _root: tempfile::TempDir,
    plan: Shared,
    save: PathBuf,
    server: PathBuf,
}
impl Fixture {
    fn new(proton: &str) -> Self {
        let root = tempfile::Builder::new()
            .prefix("vc-owned-check-")
            .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("private"))
            .unwrap();
        let runtime = root.path().join("runtime");
        let compat = root.path().join("saved prefix");
        let home = root.path().join("home");
        for dir in [&runtime, &compat, &home] {
            fs::create_dir_all(dir).unwrap();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::create_dir_all(runtime.join("files/bin")).unwrap();
        fs::create_dir_all(compat.join("pfx/drive_c/users/demo/Saved Games")).unwrap();
        fs::write(runtime.join("proton"), proton).unwrap();
        fs::set_permissions(runtime.join("proton"), fs::Permissions::from_mode(0o755)).unwrap();
        let server = runtime.join("files/bin/wineserver");
        fs::write(&server,"#!/bin/sh\ncase \"$1\" in\n-w) while [ -f \"$WINEPREFIX/active\" ] && [ ! -f \"$WINEPREFIX/stopped\" ]; do /bin/sleep 0.01; done ;;\n-k) : > \"$WINEPREFIX/stopped\" ;;\n*) exit 9 ;;\nesac\nexit 0\n").unwrap();
        fs::set_permissions(&server, fs::Permissions::from_mode(0o755)).unwrap();
        let save = compat.join("pfx/drive_c/users/demo/Saved Games/original.sav");
        fs::write(&save, b"preserve exact save bytes").unwrap();
        fs::write(
            compat.join("original-marker.json"),
            b"original prefix identity",
        )
        .unwrap();
        let plan = Shared::capture(&runtime, &compat, &home, true, "dxgi=n".into()).unwrap();
        Self {
            _root: root,
            plan,
            save,
            server,
        }
    }
    fn preserved(&self) {
        assert_eq!(fs::read(&self.save).unwrap(), b"preserve exact save bytes");
        assert_eq!(
            fs::read(self.plan.compat.join("original-marker.json")).unwrap(),
            b"original prefix identity"
        );
    }
}
#[test]
fn zero_exit_is_not_installation_and_registered_version_is_required() {
    let f=Fixture::new("#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$WINEPREFIX/args\"\n[ \"$SteamAppId\" = 0 ] || exit 21\n[ -z \"${LD_PRELOAD-}${MANGOHUD-}${STEAM_SHADER_CACHE_PATH-}${XODUS_ACCOUNT_HASH-}\" ] || exit 22\nexit 0\n");
    let progress = Arc::new(Mutex::new(String::new()));
    let cancel = AtomicBool::new(false);
    execute(
        &f.plan,
        Path::new("/verified-installer.exe"),
        &[],
        &cancel,
        &progress,
    )
    .unwrap();
    assert!(confirm(&f.plan.compat).is_err());
    assert_eq!(
        fs::read_to_string(f.plan.compat.join("pfx/args")).unwrap(),
        "run\n/verified-installer.exe\n/install\n/quiet\n/norestart\n"
    );
    fs::write(f.plan.compat.join("pfx/system.reg"), registry(VERSION)).unwrap();
    assert_eq!(confirm(&f.plan.compat).unwrap(), VERSION);
    f.preserved();
}
#[test]
fn cancellation_stops_late_process_and_waits_for_only_the_captured_prefix() {
    let f=Fixture::new("#!/bin/sh\n: > \"$WINEPREFIX/active\"\n/bin/sleep 2\n: > \"$WINEPREFIX/late-install\"\nexit 0\n");
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let active = f.plan.compat.join("pfx/active");
    let signal = std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(3);
        while !active.is_file() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(active.is_file());
        flag.store(true, Ordering::Release);
    });
    let error = execute(
        &f.plan,
        Path::new("/verified-installer.exe"),
        &[],
        &cancel,
        &Arc::new(Mutex::new(String::new())),
    )
    .unwrap_err();
    signal.join().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert!(f.plan.compat.join("pfx/stopped").is_file());
    assert!(!f.plan.compat.join("pfx/late-install").exists());
    f.preserved();
}
#[test]
fn captured_server_inode_is_used_after_runtime_path_replacement() {
    let f = Fixture::new("#!/bin/sh\nexit 0\n");
    let mut owner = crate::core_proton::ServerOwner::capture(&f.plan, &[]).unwrap();
    fs::write(f.plan.compat.join("pfx/active"), b"owned").unwrap();
    let old = f.server.with_file_name("original-server");
    assert!(old.starts_with(f._root.path()));
    assert!(f.server.starts_with(f._root.path()));
    fs::rename(&f.server, &old).unwrap();
    fs::write(
        &f.server,
        "#!/bin/sh\n: > \"$WINEPREFIX/foreign-server-called\"\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&f.server, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(owner
        .settle(&AtomicBool::new(true), Instant::now())
        .unwrap());
    assert!(f.plan.compat.join("pfx/stopped").is_file());
    assert!(!f.plan.compat.join("pfx/foreign-server-called").exists());
    f.preserved();
}
#[test]
fn cancelled_before_spawn_and_unsafe_registry_never_modify_save_files() {
    let f = Fixture::new("#!/bin/sh\n: > \"$WINEPREFIX/unwanted\"\n");
    assert!(execute(
        &f.plan,
        Path::new("/verified.exe"),
        &[],
        &AtomicBool::new(true),
        &Arc::new(Mutex::new(String::new()))
    )
    .is_err());
    assert!(!f.plan.compat.join("pfx/unwanted").exists());
    let outside = f._root.path().join("outside.reg");
    fs::write(&outside, registry(VERSION)).unwrap();
    symlink(&outside, f.plan.compat.join("pfx/system.reg")).unwrap();
    assert!(installed(&f.plan.compat).is_err());
    f.preserved();
}
#[test]
fn only_declared_encrypted_package_prerequisites_block_play() {
    let root = tempfile::Builder::new()
        .prefix("vc-package-check-")
        .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("private"))
        .unwrap();
    fs::create_dir_all(root.path().join("engine/Extras/REDIST/en-US")).unwrap();
    let installer = root
        .path()
        .join("engine/Extras/REDIST/en-US/VC_redist.x64.exe");
    fs::write(&installer, b"encrypted").unwrap();
    assert!(!encrypted_prerequisite(root.path()).unwrap());
    fs::write(
        root.path().join("MicrosoftGame.config"),
        "<Game><KnownDependency Name=\"VC14\" /></Game>",
    )
    .unwrap();
    fs::create_dir(root.path().join("Engine")).unwrap(); // Exact spelling alone does not make a complete path.
    assert!(encrypted_prerequisite(root.path()).unwrap());
    fs::write(&installer, b"MZoriginal plaintext package installer").unwrap();
    assert!(!encrypted_prerequisite(root.path()).unwrap());
    fs::write(installer.with_file_name("VC_REDIST.X64.EXE"), b"encrypted").unwrap();
    assert!(encrypted_prerequisite(root.path()).is_err());
}
#[test]
fn automatic_vc_gate_skips_unproven_and_ready_games_and_refuses_borrowed_download() {
    assert!(!automatic_install_needed(false,None,false).unwrap());
    assert!(!automatic_install_needed(false,None,true).unwrap());
    assert!(!automatic_install_needed(true,Some(VERSION),true).unwrap());
    assert!(!automatic_install_needed(true,Some("15.0.0.0"),false).unwrap());
    for version in [None, Some("14.42.34433.0")] {
        assert!(automatic_install_needed(true,version,false).unwrap());
        assert!(automatic_install_needed(true,version,true).is_err());
    }
}

#[test]
fn automatic_vc_continues_only_after_quiet_installer_registers_version_in_captured_prefix() {
    let target=registry(VERSION);
    let f=Fixture::new(&format!("#!/bin/sh\n[ \"$1\" = run ] && [ \"$3 $4 $5\" = '/install /quiet /norestart' ] || exit 11\n[ \"$(/bin/cat \"$2\")\" = fixture-verified ] || exit 12\n/bin/cat > \"$WINEPREFIX/system.reg\" <<'REGISTRY'\n{target}REGISTRY\n"));
    let cache=cache_directory(f._root.path()).unwrap();
    let mut inert=tempfile::NamedTempFile::new_in(beneath(&cache)).unwrap();
    inert.write_all(b"fixture-verified").unwrap();
    let cancel=AtomicBool::new(false);
    let progress=Progress::default();
    assert!(automatic_install_needed(true,installed(&f.plan.compat).unwrap().as_deref(),false).unwrap());
    assert_eq!(install_verified(&f.plan,&cache,inert.as_file(),&[],&cancel,&progress).unwrap(),VERSION);
    assert!(!automatic_install_needed(true,installed(&f.plan.compat).unwrap().as_deref(),false).unwrap());
    f.preserved();
}

#[test]
fn cached_installer_must_match_immutable_pin_and_shared_mutation_guard_stays_scoped() {
    let root = tempfile::Builder::new()
        .prefix("vc-cache-check-")
        .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("private"))
        .unwrap();
    let cache = cache_directory(root.path()).unwrap();
    fs::write(
        beneath(&cache).join(format!("vc_redist.x64-{VERSION}.exe")),
        b"MZuntrusted cached executable",
    )
    .unwrap();
    assert!(verified(&cache).unwrap().is_none());
    for method in [
        "launch-game",
        "update-game",
        "update-settings",
        "runtime-family-install",
        "backend-import",
        "install-game-vc-runtime",
    ] {
        assert!(blocks_mutation(method));
    }
    for method in [
        "get-snapshot",
        "game-launch-options",
        "game-runtime-readiness",
        "cancel-game",
        "shutdown",
        "store-access",
    ] {
        assert!(!blocks_mutation(method));
    }
}
