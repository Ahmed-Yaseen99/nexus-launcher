use super::*;

const SLOT: &str = "drive_c/users/steamuser/Saved Games/slot.sav";
const OFFLINE: &str = "drive_c/users/steamuser/AppData/Local/Xodus Nexus/offline-identity/key";

struct Fixture {
    temp: tempfile::TempDir,
    locations: Locations,
    old: PathBuf,
    profile: File,
    previous: Value,
}
impl Fixture {
    fn new(titles: &[&str]) -> Self {
        let temp = tempfile::Builder::new().permissions(fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let home = temp.path().to_owned();
        let config = home.join("config");
        fs::create_dir_all(config.join("xodus-nexus")).unwrap();
        let old = home.join("old-data");
        let dest = home.join("new-data/nexus");
        fs::create_dir(home.join("profile")).unwrap();
        let profile = directory(&home.join("profile")).unwrap();
        let mut rows = Vec::new();
        for (i, title) in titles.iter().enumerate() {
            let game = home.join(format!("game-{i}"));
            fs::create_dir(&game).unwrap();
            fs::write(game.join(".xodus-streaming.msixvc"), b"Download sentinel").unwrap();
            fs::write(game.join("Game.exe"), b"Not executable fixture").unwrap();
            fs::write(game.join("MicrosoftGame.config"),r#"<Game><Identity Name="Fixture.Game" Version="1.0.0.0"/><StoreId>9AAAAAAAAAAA</StoreId><ExecutableList><Executable Name="Game.exe" TargetDeviceFamily="PC"/></ExecutableList></Game>"#).unwrap();
            let mut row = inspect(&game).unwrap();
            assert_eq!(row["installState"], "ready");
            row["title"] = (*title).into();
            row["licenseAccount"] = "not-migrated@example.invalid".into();
            let pfx = old
                .join("compatdata")
                .join(row["id"].as_str().unwrap())
                .join("pfx");
            fs::create_dir_all(pfx.join(SLOT).parent().unwrap()).unwrap();
            fs::create_dir_all(pfx.join(OFFLINE).parent().unwrap()).unwrap();
            fs::write(pfx.join(SLOT), format!("Save sentinel {i}")).unwrap();
            fs::write(pfx.join(OFFLINE), b"Legacy offline grant sentinel").unwrap();
            fs::write(pfx.join("user.reg"), b"WINE REGISTRY Version 2\nuser").unwrap();
            fs::write(pfx.join("system.reg"), b"WINE REGISTRY Version 2\nsystem").unwrap();
            fs::create_dir(pfx.join("dosdevices")).unwrap();
            symlink("../drive_c", pfx.join("dosdevices/c:")).unwrap();
            symlink("/", pfx.join("dosdevices/z:")).unwrap();
            symlink(pfx.join(SLOT), pfx.join("slot-link")).unwrap();
            rows.push(row);
        }
        let previous = json!({"games":rows,"settings":{"runtimeRoot":old.join("runtimes")},"auth":{"stored":true}});
        let f = Self {
            temp,
            locations: Locations { home, config, dest },
            old,
            profile,
            previous,
        };
        fs::write(f.previous_file(), serde_json::to_vec(&f.previous).unwrap()).unwrap();
        for path in [f.previous_file(), f.locations.config.join("xodus-nexus")] {
            let mode = if path.is_dir() { 0o700 } else { 0o600 };
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }
        f
    }
    fn previous_file(&self) -> PathBuf {
        self.locations
            .config
            .join("xodus-nexus/launcher-state.json")
    }
    fn old_prefix(&self, i: usize) -> PathBuf {
        self.old
            .join("compatdata")
            .join(self.previous["games"][i]["id"].as_str().unwrap())
            .join("pfx")
    }
    fn plan(&self) -> Plan {
        scan(
            self.locations.clone(),
            &json!({"games":[],"settings":{}}),
            false,
        )
        .unwrap()
    }
    fn store(&self, state: &Value) {
        save(&self.profile, state).unwrap()
    }
    fn read(&self) -> Value {
        read_state(&self.profile, owner().unwrap()).unwrap()
    }
    fn run(&self, plan: &Plan, cancel: &AtomicBool) -> io::Result<Value> {
        apply(plan, &mut self.read(), &self.profile, cancel)
    }
}

#[test]
fn legacy_group_writable_registry_hives_are_copied_privately_without_touching_originals() {
    let fx = Fixture::new(&["Final Fantasy VI"]);
    let original = fx.old_prefix(0);
    let names = ["user.reg", "system.reg"];
    for name in names {
        fs::set_permissions(original.join(name), fs::Permissions::from_mode(0o664)).unwrap();
    }
    for path in [fx.old.clone(), original.parent().unwrap().to_owned(), original.clone(), original.join("drive_c")] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o775)).unwrap();
    }
    fs::set_permissions(original.join(SLOT), fs::Permissions::from_mode(0o664)).unwrap();
    fs::set_permissions(original.join(OFFLINE).parent().unwrap(), fs::Permissions::from_mode(0o775)).unwrap();
    let before = names.map(|name| fs::read(original.join(name)).unwrap());
    let plan = fx.plan();
    assert_eq!(plan.rows.len(), 1);
    assert!(!fx.locations.dest.exists());
    assert_eq!(fx.run(&plan, &AtomicBool::new(false)).unwrap()["imported"], 1);
    let compat = fx.locations.dest.join("compatdata").join(&plan.rows[0].name);
    let draft = compat.join(PENDING);
    for (name, bytes) in names.into_iter().zip(&before) {
        let from = original.join(name);
        let to = draft.join(name);
        assert_eq!(&fs::read(&to).unwrap(), bytes);
        assert_eq!(&fs::read(&from).unwrap(), bytes);
        assert_eq!(fs::metadata(from).unwrap().mode() & 0o777, 0o664);
        assert_eq!(fs::metadata(to).unwrap().mode() & 0o777, 0o600);
    }
    assert_eq!(fs::read(draft.join(SLOT)).unwrap(), fs::read(original.join(SLOT)).unwrap());
    assert_eq!(fs::metadata(draft.join(SLOT)).unwrap().mode() & 0o777, 0o600);
    assert_eq!(fs::metadata(original.join(SLOT)).unwrap().mode() & 0o777, 0o664);
    assert!(!compat.join("pfx").exists());
}

#[test]
fn private_native_data_accepts_existing_0775_compatdata_but_not_0777() {
    let fx = Fixture::new(&["Existing compatdata"]);
    let data = &fx.locations.dest;
    let compatdata = data.join("compatdata");
    fs::create_dir_all(&compatdata).unwrap();
    fs::set_permissions(data, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&compatdata, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(destination_compatdata(&directory(data).unwrap(), data, owner().unwrap(), false).is_err());
    fs::set_permissions(&compatdata, fs::Permissions::from_mode(0o775)).unwrap();
    let plan = fx.plan();
    let id = plan.rows[0].game["id"].as_str().unwrap();
    assert_eq!(fx.run(&plan, &AtomicBool::new(false)).unwrap()["imported"], 1);
    let paths = core_prefix::verify_for_preparation(data, id, &Identity::Named(plan.rows[0].name.clone()), None).unwrap();
    assert_eq!(fs::metadata(&compatdata).unwrap().mode() & 0o777, 0o775);
    assert!(paths.compatibility.join(PENDING).is_dir());
    assert!(!paths.compatibility.join("pfx").exists());
}

#[test]
fn ordinary_group_writable_save_is_rejected_if_hard_linked() {
    let fx = Fixture::new(&["Aliased save"]);
    let src = fx.old_prefix(0).join(SLOT);
    fs::set_permissions(&src, fs::Permissions::from_mode(0o664)).unwrap();
    let alias = fx.temp.path().join("linked.sav");
    fs::hard_link(&src, &alias).unwrap();
    let plan = fx.plan();
    assert_eq!(plan.rows.len(), 1);
    assert!(fx.run(&plan, &AtomicBool::new(false)).is_err());
    assert!(fx.read()["games"].is_null());
    assert_eq!(fs::read(alias).unwrap(), b"Save sentinel 0");
}

#[test]
fn legacy_registry_exception_still_rejects_world_writable_and_aliased_hives() {
    for unsafe_input in ["world-writable", "symlink", "hardlink"] {
        let fx = Fixture::new(&["Unsafe fixture"]);
        let prefix = fx.old_prefix(0);
        let hive = prefix.join("user.reg");
        match unsafe_input {
            "world-writable" => fs::set_permissions(&hive, fs::Permissions::from_mode(0o666)).unwrap(),
            "symlink" => {
                let other = prefix.join("other.reg");
                fs::rename(&hive, &other).unwrap();
                symlink(&other, &hive).unwrap();
            }
            _ => fs::hard_link(&hive, prefix.join("other.reg")).unwrap(),
        }
        assert!(fx.plan().rows.is_empty(), "{unsafe_input}");
        assert!(!fx.locations.dest.exists());
    }
}

#[test]
fn legacy_group_writable_registry_edit_invalidates_review_and_blocks_the_copy() {
    let fx = Fixture::new(&["Changed registry"]);
    let hive = fx.old_prefix(0).join("user.reg");
    fs::set_permissions(&hive, fs::Permissions::from_mode(0o664)).unwrap();
    let plan = fx.plan();
    assert_eq!(plan.rows.len(), 1);
    fs::write(&hive, b"WINE REGISTRY Version 2\nchanged after review").unwrap();
    assert_ne!(fx.plan().review, plan.review);
    assert!(fx.run(&plan, &AtomicBool::new(false)).is_err());
    assert!(!fx.locations.dest.join("compatdata").join(&plan.rows[0].name).exists());
    assert!(fx.read()["games"].is_null());
}

#[test]
fn actual_prefix_tree_copy_keeps_games_and_originals_and_binds_readable_directories() {
    let fx = Fixture::new(&["Forza Horizon 6", "Forza Horizon 6", "Pokémon / 冒険"]);
    let before = fs::read(fx.previous_file()).unwrap();
    let native = json!({"auth":{"fixture":"kept"},"settings":{"firstRunCompleted":true}});
    fx.store(&native);
    let plan = fx.plan();
    assert_eq!(
        plan.rows
            .iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>(),
        ["Forza Horizon 6", "Forza Horizon 6 (2)", "Pokémon 冒険"]
    );
    assert!(!fx.locations.dest.exists(), "discovery is read-only");
    assert_eq!(
        fx.run(&plan, &AtomicBool::new(false)).unwrap()["imported"],
        3
    );
    let stored = fx.read();
    assert_eq!(stored["auth"], native["auth"]);
    assert_eq!(stored["settings"], native["settings"]);
    assert!(stored["saveImportOfferDismissed"].as_bool().unwrap());
    for (i, row) in plan.rows.iter().enumerate() {
        let id = row.game["id"].as_str().unwrap();
        let mut game = stored["games"][i].clone();
        assert!(game["licenseAccount"].is_null());
        crate::core_game_settings::project(&mut game, &stored);
        game["title"] = "Renamed in Store".into();
        let data =
            crate::core_game_settings::prefix_root(&game, &fx.temp.path().join("unused-runtime"))
                .unwrap();
        let identity = core_prefix::capture(&data, id, &game).unwrap();
        assert!(core_prefix::verify(&data, id, &identity, None).is_err());
        let paths = core_prefix::verify_for_preparation(&data, id, &identity, None).unwrap();
        assert!(core_prefix::verify(&data, "wrong-id", &identity, None).is_err());
        assert_eq!(
            paths.compatibility.file_name().unwrap(),
            OsStr::new(&row.name)
        );
        let from = row.compat.join("pfx");
        let to = paths.compatibility.join(PENDING);
        let bytes = fs::read(from.join(SLOT)).unwrap();
        assert_eq!(fs::read(to.join(SLOT)).unwrap(), bytes);
        assert_eq!(fs::read(to.join("slot-link")).unwrap(), bytes);
        assert!(!to.join(OFFLINE).exists());
        assert!(from.join(OFFLINE).exists());
        assert_eq!(
            fs::read(Path::new(row.game["path"].as_str().unwrap()).join(".xodus-streaming.msixvc"))
                .unwrap(),
            b"Download sentinel"
        );
        fs::write(to.join(SLOT), b"New progress").unwrap();
        assert_eq!(fs::read(from.join(SLOT)).unwrap(), bytes);
    }
    assert_eq!(fs::read(fx.previous_file()).unwrap(), before);
    // The IPC worker scans the projected snapshot, not the raw registry.
    let mut snapshot = stored.clone();
    for game in snapshot["games"].as_array_mut().unwrap() {
        crate::core_game_settings::project(game, &stored);
    }
    let next = scan(fx.locations.clone(), &snapshot, false).unwrap();
    assert_eq!(
        next.rows.len(),
        0,
        "discovery does not duplicate a pending prefix"
    );
}

fn managed_fixture(root: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let family = root.join("variants/nexus");
    let build = "a".repeat(64);
    let source = "b".repeat(40);
    let source_lock = "c".repeat(64);
    let build_root = family.join("releases").join(&build);
    fs::create_dir_all(build_root.join("files/share/default_pfx")).unwrap();
    let mut files = serde_json::Map::new();
    let mut paths = [
        "proton",
        "files/bin/wine",
        "files/bin/wineserver",
        "files/bin/wine.nexus-original",
        "files/share/xodus-nexus/compat/PlayFabGameSave.dll",
        "files/share/xodus-nexus/compat/gaming-services-version.exe",
        "files/share/xodus-nexus/compat/package-registration.exe",
        "files/lib/wine/x86_64-windows/demo.dll",
    ]
    .map(str::to_owned)
    .to_vec();
    for arch in ["x86_64", "i386"] {
        for module in ["xgameruntime.dll", "winhttp.dll", "libnghttp2.dll"] {
            paths.push(format!("files/lib/wine/{arch}-windows/{module}"));
        }
    }
    let patch = serde_json::to_vec(
        &json!({"schema": 1, "sourceGraph": {"proton": source}, "sourceLockSha256": source_lock}),
    )
    .unwrap();
    for (name, bytes) in paths
        .iter()
        .map(|name| {
            (
                name.as_str(),
                if name == "files/bin/wineserver" {
                    b"#!/bin/sh\nexit 0\n".as_slice()
                } else {
                    b"inert new runtime bytes".as_slice()
                },
            )
        })
        .chain(std::iter::once((
            "XODUS_NEXUS_PATCH.json",
            patch.as_slice(),
        )))
    {
        let path = build_root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        files.insert(
            name.to_owned(),
            json!(format!("{:x}", Sha256::digest(bytes))),
        );
    }
    let mut receipt = json!({"schema":1, "family":"nexus", "arch":"x64", "prefixSchema":1,
        "sourceRepository":"domsvoboda/nexus-runtime", "sourceCommit":source, "buildId":build,
        "sourceLockSha256":source_lock});
    let mut manifest = receipt.clone();
    manifest["files"] = files.into();
    let manifest = serde_json::to_vec(&manifest).unwrap();
    fs::write(build_root.join("nexus-family.json"), &manifest).unwrap();
    receipt["manifestSha256"] = json!(format!("{:x}", Sha256::digest(manifest)));
    fs::write(
        family.join("current.json"),
        serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();
    build_root.join("files")
}

#[test]
#[cfg(target_arch = "x86_64")]
fn renumbered_v1_pending_copy_keeps_its_receipt_and_requires_the_original_inventory() {
    let fx = Fixture::new(&["Renumbered Game"]);
    let plan = fx.plan();
    let row = &plan.rows[0];
    let id = row.game["id"].as_str().unwrap();
    let cancel = AtomicBool::new(false);
    let uid = owner().unwrap();
    fx.run(&plan, &cancel).unwrap();

    let slot = fx.locations.dest.join("compatdata").join(&row.name);
    let draft = slot.join(PENDING);
    let live = slot.join("pfx");
    let compat = directory(&slot).unwrap();
    compat.try_lock().unwrap();
    let (dir, mut receipt, pin) = read_pending(&compat, id, uid).unwrap().unwrap();
    assert!(receipt.links.is_empty());
    let mut nodes = BTreeMap::new();
    inventory(
        &dir,
        Path::new(""),
        &mut nodes,
        uid,
        pin.device,
        0,
        &cancel,
        InventoryRole::PendingCopy,
    )
    .unwrap();

    // Generate the fixture with the old v1 encoding, as if all its nodes
    // originally returned the previous mount's device from lstat.
    let legacy_v1 = |device| {
        let mut digest = Sha256::new();
        for (path, mut node) in nodes.clone() {
            digest.update(path.as_os_str().as_bytes());
            digest.update([0]);
            match &mut node {
                Node::Dir(Stamp(_, ino, _, mode, ..)) => {
                    digest.update(format!("dir:{device}:{ino}:{mode}"));
                }
                Node::File(stamp) | Node::Link(stamp, _) => {
                    stamp.0 = device;
                    digest.update(format!("{node:?}"));
                }
                Node::Generated(_) => {
                    unreachable!("pending copies never inventory generated source nodes")
                }
            }
            digest.update([0]);
        }
        <[u8; 32]>::from(digest.finalize())
    };
    assert_eq!(receipt.inventory, legacy_v1(pin.device));
    receipt.device = pin.device.wrapping_add(1);
    receipt.inventory = legacy_v1(receipt.device);
    let receipt_path = slot.join(PENDING_RECEIPT);
    let receipt_bytes = serde_json::to_vec(&receipt).unwrap();
    fs::write(&receipt_path, &receipt_bytes).unwrap();

    let verified = pending_prefix(&compat, id, uid).unwrap().unwrap();
    assert_eq!(verified.metadata().unwrap().ino(), pin.inode);
    let stored = fx.read();
    let mut game = stored["games"][0].clone();
    crate::core_game_settings::project(&mut game, &stored);
    let runtime = fx.locations.dest.join("runtimes");
    managed_fixture(&runtime);
    let context = crate::core_runtime::capture(&runtime, Some(&fx.locations.dest), &game).unwrap();

    let held = slot.join("original-pending");
    fs::rename(&draft, &held).unwrap();
    let replacement = child(&compat, OsStr::new(PENDING), uid, true).unwrap();
    assert_ne!(replacement.metadata().unwrap().ino(), pin.inode);
    assert!(pending_prefix(&compat, id, uid).is_err());
    assert!(activate_pending(&compat, &context, &cancel).is_err());
    assert!(!live.exists());
    fs::remove_dir(&draft).unwrap();
    fs::rename(&held, &draft).unwrap();

    // Extra non-deferred nodes are changes, not evidence of renumbering.
    let added = draft.join("unexpected.sav");
    OpenOptions::new().create_new(true).write(true).mode(0o600).open(&added)
        .unwrap().write_all(b"Unexpected copy entry").unwrap();
    let refusal = pending_denied().to_string();
    assert_eq!(pending_prefix(&compat, id, uid).unwrap_err().to_string(), refusal);
    assert_eq!(activate_pending(&compat, &context, &cancel).unwrap_err().to_string(), refusal);
    assert!(!live.exists());
    assert!(!slot.join("tracked_files").exists());
    fs::remove_file(added).unwrap();

    let save = fs::read(fx.old_prefix(0).join(SLOT)).unwrap();
    let copied_save = fs::metadata(draft.join(SLOT)).unwrap();
    activate_pending(&compat, &context, &cancel).unwrap();
    assert!(!draft.exists());
    assert_eq!(fs::metadata(&live).unwrap().ino(), pin.inode);
    assert_eq!(fs::metadata(live.join(SLOT)).unwrap().ino(), copied_save.ino());
    assert_eq!(fs::read(live.join(SLOT)).unwrap(), save);
    assert_eq!(fs::read(fx.old_prefix(0).join(SLOT)).unwrap(), save);
    assert_eq!(fs::read(receipt_path).unwrap(), receipt_bytes);
}

#[test]
#[ignore = "requires an explicitly selected pending prefix on a read-only mount"]
fn pending_prefix_read_only_probe() {
    let compat = std::env::var_os("NEXUS_PENDING_PREFIX_COMPAT")
        .expect("set the exact compatibility slot for this read-only probe");
    let id = std::env::var("NEXUS_PENDING_PREFIX_GAME")
        .expect("set the exact game ID for this read-only probe");
    let uid = owner().expect("could not determine the current owner");
    let dir = open(Path::new(&compat), Some(uid)).expect("could not open the slot read-only");
    let (_, receipt, pin) = read_pending(&dir, &id, uid)
        .expect("could not read the pending receipt")
        .expect("no staged prefix was found");
    assert!(receipt.device != pin.device, "probe requires a renumbered mount");
    assert!(
        pending_prefix(&dir, &id, uid)
            .expect("pending prefix verification did not pass")
            .is_some(),
        "no staged prefix was found"
    );
}

#[test]
#[cfg(target_arch = "x86_64")]
fn appimage_copies_without_any_runtime_and_activates_only_its_verified_pending_prefix() {
    let fx = Fixture::new(&["Existing Game"]);
    let old_runtime = fx.old.join("runtimes");
    let new_root = fx.locations.dest.join("runtimes");
    let original = fx.old_prefix(0);
    let id = fx.previous["games"][0]["id"].as_str().unwrap();
    let schema = json!({"layout":"game","schema":3,"gameId":id,"prefixSchema":1,"arch":"x64"});
    fs::write(
        original.parent().unwrap().join(MARKER),
        serde_json::to_vec(&schema).unwrap(),
    )
    .unwrap();
    let module = "lib/wine/x86_64-windows/demo.dll";
    let old_link = old_runtime
        .join("releases/previous-build/files")
        .join(module);
    let system = "drive_c/windows/system32";
    fs::create_dir_all(original.join(system)).unwrap();
    symlink(&old_link, original.join(system).join("demo.dll")).unwrap();
    let retired = "lib/wine/x86_64-windows/winewayland.drv";
    let former_retired = old_runtime
        .join("releases/previous-build/files")
        .join(retired);
    symlink(
        &former_retired,
        original.join(system).join("winewayland.drv"),
    )
    .unwrap();
    for dll in ["libvkd3d-utils-1.dll", "dxgi.dll", "d3d12.dll"] {
        fs::write(original.join(system).join(dll), b"fixture prefix module").unwrap();
    }
    let vc_version = crate::core_vc_runtime::VERSION;
    fs::write(
        original.join("system.reg"),
        format!(
            r#"WINE REGISTRY Version 2

[Software\\Microsoft\\VisualStudio\\14.0\\VC\\Runtimes\\x64] 1
"Installed"=dword:00000001
"Version"="v{vc_version}"
"#
        ),
    )
    .unwrap();
    let game_folder = Path::new(fx.previous["games"][0]["path"].as_str().unwrap());
    let manifest = game_folder.join("MicrosoftGame.config");
    let xml = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        xml.replace("</Game>", "<KnownDependency Name=\"VC14\"/></Game>"),
    )
    .unwrap();
    let redist = game_folder.join("Engine/Extras/Redist/en-us");
    fs::create_dir_all(&redist).unwrap();
    fs::write(redist.join("vc_redist.x64.exe"), b"encrypted inert fixture").unwrap();
    let mut registered = fx.previous["games"][0].clone();
    registered["title"] = "Original list title".into();
    registered["importedRuntimeContext"] =
        json!({"runtimeRoot":old_runtime,"winePath":old_runtime.join("wine"), "dataRoot":fx.old});
    let view = json!({"games":[registered.clone()], "settings":{"runtimeRoot":new_root,"defaultRuntimeRoot":new_root}});
    let plan = scan(fx.locations.clone(), &view, true).unwrap();
    assert_eq!(plan.rows.len(), 1);
    let before = json!({"games":[registered],"settings":{"firstRunCompleted":true}});
    fx.store(&before);
    let cancel = AtomicBool::new(false);
    let source_before = fs::read(original.join(SLOT)).unwrap();
    let registry_before = fs::read(fx.previous_file()).unwrap();
    assert!(!old_runtime.exists() && !new_root.exists());

    let savelink = original.join(SLOT).with_file_name("demo.dll");
    symlink(&old_link, &savelink).unwrap();
    assert!(fx
        .run(&plan, &cancel)
        .unwrap_err()
        .to_string()
        .contains("nonstandard link"));
    assert_eq!(fx.read(), before);
    assert_eq!(
        fs::read_dir(fx.locations.dest.join("compatdata"))
            .unwrap()
            .count(),
        0
    );
    fs::remove_file(savelink).unwrap();
    let result = fx.run(&plan, &cancel).unwrap();
    assert_eq!(result["imported"], 1);
    assert_eq!(result["activationPending"], true);
    assert!(!old_runtime.exists() && !new_root.exists());
    let stored = fx.read();
    let mut game = stored["games"][0].clone();
    assert_eq!(game["title"], "Original list title");
    assert_eq!(game["importedRuntimeContext"]["dataRoot"], json!(fx.old));
    assert!(game["importedRuntimeContext"]["runtimeRoot"].is_null());
    assert!(game["importedRuntimeContext"]["winePath"].is_null());
    crate::core_game_settings::project(&mut game, &stored);
    let after = json!({"games":[game.clone(), {"importedRuntimeContext":{"runtimeRoot":old_runtime}}], "settings":view["settings"]});
    let root = crate::core_runtime::root_for_game(&after, &game).unwrap();
    assert_eq!(root, new_root);
    assert!(crate::core_runtime::root_for_game(
        &json!({"games":after["games"],"settings":{}}),
        &game
    )
    .is_err());
    let prefix_root = crate::core_game_settings::prefix_root(&game, &root).unwrap();
    let identity = core_prefix::capture(&prefix_root, id, &game).unwrap();
    let named = identity.paths(&prefix_root, id).unwrap().compatibility;
    let pending = named.join(PENDING);
    let live = named.join("pfx");
    let local_link = pending.join(system).join("demo.dll");
    assert_eq!(fs::read(pending.join(SLOT)).unwrap(), source_before);
    assert!(!entry_exists(&live).unwrap() && !entry_exists(&local_link).unwrap());
    assert!(crate::core_runtime::capture(&root, Some(&prefix_root), &game).is_err());

    let active_files = managed_fixture(&new_root);
    let launch = crate::core_runtime::capture(&root, Some(&prefix_root), &game).unwrap();
    assert_eq!(launch.runtime.root.join("files"), active_files);
    assert!(!live.exists(), "capture only verifies; it never activates");
    assert!(crate::core_vc_runtime::encrypted_prerequisite(game_folder).unwrap());
    assert!(crate::core_vc_runtime::installed(&named).unwrap().is_none());
    // A transfer loan cannot install VC++; admitting this exact fixture proves
    // the staged registry already satisfies the prerequisite without activation.
    assert!(crate::core_vc_runtime::automatic_prerequisite(game_folder, &launch, true).unwrap());
    assert!(
        !live.exists(),
        "VC readiness reads only the copied registry"
    );
    let compat = directory(&named).unwrap();
    compat.try_lock().unwrap();
    let mut wrong_runtime = launch.clone();
    wrong_runtime.runtime.prefix_schema = Some(2);
    assert!(activate_pending(&compat, &wrong_runtime, &cancel)
        .unwrap_err()
        .to_string()
        .contains("not compatible"));
    assert!(activate_pending(&compat, &launch, &AtomicBool::new(true)).is_err());
    assert!(!live.exists() && pending.exists());
    fs::create_dir(&live).unwrap();
    fs::write(live.join("unrelated"), b"must not be replaced").unwrap();
    assert!(activate_pending(&compat, &launch, &cancel).is_err());
    assert_eq!(
        fs::read(live.join("unrelated")).unwrap(),
        b"must not be replaced"
    );
    fs::remove_file(live.join("unrelated")).unwrap();
    fs::remove_dir(&live).unwrap();
    let actual_module = active_files.join(module);
    let temporarily_removed = actual_module.with_extension("fixture-unavailable");
    fs::rename(&actual_module, &temporarily_removed).unwrap();
    assert!(activate_pending(&compat, &launch, &cancel)
        .unwrap_err()
        .to_string()
        .contains("missing or unsafe component"));
    assert!(!entry_exists(&local_link).unwrap() && !live.exists() && pending.exists());
    fs::rename(&temporarily_removed, &actual_module).unwrap();
    // Interrupted relink from a previous chosen managed build; neither presence
    // nor absence of that obsolete build may make this copy unusable.
    let stale_files = new_root
        .join("variants/nexus/releases")
        .join("d".repeat(64))
        .join("files");
    symlink(stale_files.join(module), &local_link).unwrap();
    symlink(
        stale_files.join(retired),
        pending.join(system).join("winewayland.drv"),
    )
    .unwrap();
    drop(compat);
    let prepared =
        crate::core_proton::prepare(&launch, &fx.locations.home, &[], &cancel, None).unwrap();
    drop(prepared);
    let compat = directory(&named).unwrap();
    compat.try_lock().unwrap();
    assert!(!pending.exists());
    assert_eq!(fs::read(named.join("tracked_files")).unwrap(), b"");
    assert!(!entry_exists(&live.join(system).join("winewayland.drv")).unwrap());
    assert_eq!(
        fs::read_link(original.join(system).join("winewayland.drv")).unwrap(),
        former_retired
    );
    assert_eq!(fs::read(live.join(SLOT)).unwrap(), source_before);
    assert_eq!(
        live.join(system).join("demo.dll").canonicalize().unwrap(),
        actual_module
    );
    assert_eq!(
        fs::read(live.join(system).join("demo.dll")).unwrap(),
        b"inert new runtime bytes"
    );
    assert!(pending_prefix(&compat, id, owner().unwrap())
        .unwrap()
        .is_none());
    activate_pending(&compat, &launch, &cancel).unwrap();
    assert_eq!(fs::read(original.join(SLOT)).unwrap(), source_before);
    assert_eq!(
        fs::read_link(original.join(system).join("demo.dll")).unwrap(),
        old_link
    );
    assert_eq!(fs::read(fx.previous_file()).unwrap(), registry_before);
    // Simulate switching an already active prefix from CachyOS to Standard.
    // The old optional technical link remains readable before the selection;
    // its removal must not choose a different prefix or alter the save.
    drop(compat);
    let other_payload = new_root
        .join("variants/nexus-cachyos/releases")
        .join("f".repeat(64))
        .join("files")
        .join(retired);
    fs::create_dir_all(other_payload.parent().unwrap()).unwrap();
    fs::write(&other_payload, b"optional module from previous family").unwrap();
    let active_link = live.join(system).join("winewayland.drv");
    symlink(&other_payload, &active_link).unwrap();
    assert_eq!(
        fs::read(&active_link).unwrap(),
        b"optional module from previous family"
    );
    let live_before = live.metadata().unwrap();
    let again =
        crate::core_proton::prepare(&launch, &fx.locations.home, &[], &cancel, None).unwrap();
    drop(again);
    assert!(!entry_exists(&active_link).unwrap());
    assert_eq!(
        fs::read(&other_payload).unwrap(),
        b"optional module from previous family"
    );
    let custom_payload = new_root
        .join("variants/nexus/releases/custom/files")
        .join(retired);
    symlink(&custom_payload, &active_link).unwrap();
    let again =
        crate::core_proton::prepare(&launch, &fx.locations.home, &[], &cancel, None).unwrap();
    drop(again);
    assert_eq!(fs::read_link(&active_link).unwrap(), custom_payload);

    let live_after = live.metadata().unwrap();
    assert_eq!(
        (live_before.dev(), live_before.ino()),
        (live_after.dev(), live_after.ino())
    );
    assert_eq!(fs::read(live.join(SLOT)).unwrap(), source_before);
    assert!(!old_runtime.exists());
}

#[test]
fn real_proton_cache_modes_and_host_mappings_are_not_migrated() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new(&["Legacy Proton fixture"]);
    let source = fx.old_prefix(0);
    let outside = fx.temp.path().join("external-save-canary");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("save.bin"), b"outside bytes").unwrap();
    let output = "drive_c/windows/system32/dxgi.dll";
    let intel = "drive_c/windows/system32/driverstore/filerepository/igd_faux.inf_1/igdext64.dll";
    let nearby = "drive_c/windows/system32/driverstore/filerepository/igd_faux.inf_2/igdext64.dll";
    fs::create_dir_all(source.join(output).parent().unwrap()).unwrap();
    for path in ["drive_c", "drive_c/windows", "drive_c/windows/system32"] {
        fs::set_permissions(source.join(path), fs::Permissions::from_mode(0o775)).unwrap();
    }
    fs::write(
        source.join(output),
        b"old generated bytes must not be ingested",
    )
    .unwrap();
    fs::set_permissions(source.join(output), fs::Permissions::from_mode(0o775)).unwrap();
    for (path, bytes) in [(intel, b"generated Intel bytes".as_slice()), (nearby, b"not an allowlisted cache file".as_slice())] {
        let path = source.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o775)).unwrap();
    }
    for (key, target) in [
        ("d:", outside.as_path()),
        ("d::", Path::new("/dev/sdc1")),
        ("com1", Path::new("/dev/ttyS0")),
        ("com33", Path::new("/dev/ttyACM0")),
    ] {
        symlink(target, source.join("dosdevices").join(key)).unwrap();
    }
    let old_runtime = fx.old.join("runtimes");
    let retired = old_runtime.join("retained-prefix-files");
    let generated_alias = source.join("drive_c/windows/system32/legacy.dll");
    let backing = retired.join(format!("{}-legacy.dll", "a".repeat(64)));
    symlink(&backing, &generated_alias).unwrap();
    fs::write(source.join("creation_sync_guard"), b"").unwrap();
    fs::write(
        source.parent().unwrap().join("tracked_files"),
        b"outside stage must never be trusted",
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    let plan = fx.plan();
    let unsafe_save = source.join(SLOT);
    fs::set_permissions(&unsafe_save, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(
        fx.run(&plan, &cancel).is_err(),
        "do not accept world-writable saves"
    );
    let compat = fx.locations.dest.join("compatdata");
    assert!(!compat.exists() || fs::read_dir(&compat).unwrap().count() == 0);
    fs::set_permissions(&unsafe_save, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(source.join(intel), fs::Permissions::from_mode(0o777)).unwrap();
    assert!(
        fx.run(&plan, &cancel).is_err(),
        "case folding does not allow world-writable cache files"
    );
    fs::set_permissions(source.join(intel), fs::Permissions::from_mode(0o775)).unwrap();
    assert_eq!(fx.run(&plan, &cancel).unwrap()["activationPending"], true);
    let copy = compat.join("Legacy Proton fixture").join(PENDING);
    assert_eq!(fs::metadata(source.join("drive_c/windows")).unwrap().mode() & 0o777, 0o775);
    assert_eq!(fs::metadata(copy.join("drive_c/windows")).unwrap().mode() & 0o777, 0o700);
    assert_eq!(fs::read(copy.join(SLOT)).unwrap(), b"Save sentinel 0");
    assert_eq!(
        fs::read(outside.join("save.bin")).unwrap(),
        b"outside bytes"
    );
    assert_eq!(
        fs::read(source.join(output)).unwrap(),
        b"old generated bytes must not be ingested"
    );
    assert_eq!(
        fs::metadata(source.join(output)).unwrap().mode() & 0o777,
        0o775
    );
    assert!(!entry_exists(&copy.join(output)).unwrap());
    assert!(!entry_exists(&copy.join(intel)).unwrap());
    assert_eq!(fs::read(source.join(intel)).unwrap(), b"generated Intel bytes");
    assert_eq!(fs::metadata(source.join(intel)).unwrap().mode() & 0o777, 0o775);
    assert_eq!(fs::read(copy.join(nearby)).unwrap(), b"not an allowlisted cache file");
    assert!(!entry_exists(&copy.join("drive_c/windows/system32/legacy.dll")).unwrap());
    assert_eq!(fs::read_link(&generated_alias).unwrap(), backing);
    assert!(copy.join("creation_sync_guard").is_file());
    assert!(!copy.parent().unwrap().join("tracked_files").exists());
    for key in ["d:", "d::", "com1", "com33"] {
        assert!(entry_exists(&source.join("dosdevices").join(key)).unwrap());
        assert!(!entry_exists(&copy.join("dosdevices").join(key)).unwrap());
    }
    assert_eq!(fs::read_link(source.join("dosdevices/com33")).unwrap(), Path::new("/dev/ttyACM0"));
    assert_eq!(
        fs::read_link(copy.join("dosdevices/c:")).unwrap(),
        Path::new("../drive_c")
    );
    assert_eq!(
        fs::read_link(copy.join("dosdevices/z:")).unwrap(),
        Path::new("/")
    );
}

#[test]
fn extra_serial_ports_only_skip_literal_dosdevices_mappings_to_acm_devices() {
    assert!(host_dos_mapping(Path::new("dosdevices/com256"), Path::new("/dev/ttyACM255")));
    for (path, target) in [
        ("dosdevices/com33", "/dev/ttyS0"),
        ("dosdevices/com33", "/dev/ttyACM256"),
        ("dosdevices/com33", "/dev/ttyACM00"),
        ("dosdevices/com33", "/dev/./ttyACM0"),
        ("dosdevices/com33", "/dev/subdir/ttyACM0"),
        ("dosdevices/com33", "/home/someone/ttyACM0"),
        ("dosdevices/com033", "/dev/ttyACM0"),
        ("dosdevices/com257", "/dev/ttyACM0"),
        ("drive_c/com33", "/dev/ttyACM0"),
    ] {
        assert!(link_path(Path::new(path), Path::new(target), Path::new("/old/pfx"), Path::new("/old/runtime"), Path::new("/old/home")).is_err(), "{path} -> {target}");
    }
}

#[test]
#[ignore = "opt-in workstation diagnosis in a read-only no-network sandbox; never copies"]
fn reviewed_prefix_metadata_only() {
    assert_eq!(
        std::env::var("NEXUS_TEST_READONLY_IMPORT_METADATA").as_deref(),
        Ok("exact-read-only-audit")
    );
    let plan = scan(
        Locations::current().unwrap(),
        &json!({"games":[],"settings":{}}),
        false,
    )
    .unwrap();
    assert!(
        !plan.rows.is_empty(),
        "read-only comparison must see real eligible inputs"
    );
    let uid = owner().unwrap();
    let cancel = AtomicBool::new(false);
    for (i, row) in plan.rows.iter().enumerate() {
        let original = row.compat.join("pfx");
        let prefix = legacy_container(&original, uid).unwrap();
        let mut tree = BTreeMap::new();
        assert!(
            inventory(
                &prefix,
                Path::new(""),
                &mut tree,
                uid,
                prefix.metadata().unwrap().dev(),
                0,
                &cancel,
                InventoryRole::LegacySource { confined: confined_legacy_source(&prefix, &original, row.runtime_root.parent().unwrap(), uid).unwrap() }
            )
            .is_ok(),
            "source inventory {i}"
        );
        let mut generated = 0;
        let mut omitted = 0;
        let mut deferred = 0;
        for (path, node) in tree {
            match node {
                Node::Generated(_) => generated += 1,
                Node::Link(_, target) => match link_path(
                    &path,
                    &target,
                    &original,
                    &row.runtime_root,
                    &plan.locations.home,
                ) {
                    Ok(CopyLink::HostMapping) => omitted += 1,
                    Ok(CopyLink::GeneratedCache) => generated += 1,
                    Ok(CopyLink::Runtime(_)) => deferred += 1,
                    Ok(CopyLink::Immediate(_)) => (),
                    Err(e) => panic!(
                        "source link validation on eligible row {i}, category {:?}: {e}",
                        path.components().take(2).collect::<PathBuf>()
                    ),
                },
                _ => (),
            }
        }
        println!("eligible row {i}: {generated} known generated files omitted, {omitted} host mappings omitted, {deferred} runtime links deferred");
    }
    println!(
        "PASS metadata only on {} eligible real prefixes, no bytes copied",
        plan.rows.len()
    );
}

#[test]
#[ignore = "requires an isolated synthetic Proton prefix and exact managed runtime"]
fn real_proton_rebuilds_historical_cache_without_changing_imported_save() {
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::env::var("NEXUS_TEST_REAL_PROTON").as_deref(),
        Ok("inert-prefix-only")
    );
    let get = |k| PathBuf::from(std::env::var_os(k).unwrap());
    let inert = get("NEXUS_TEST_REAL_PREFIX");
    let runtime = get("NEXUS_TEST_MANAGED_RUNTIME");
    let fx = Fixture::new(&["Inert actual Proton prefix"]);
    let old = fx.old_prefix(0);
    assert!(old.starts_with(fx.temp.path()));
    assert!(std::process::Command::new("/usr/bin/cp")
        .args(["-a", "--reflink=auto"])
        .arg(inert.join("."))
        .arg(&old)
        .status()
        .unwrap()
        .success());
    assert!(old.join("creation_sync_guard").is_file());
    fs::write(old.join(SLOT), b"real inert import save canary").unwrap();
    let saved_guid = |reg: &Path| {
        fs::read_to_string(reg)
            .unwrap()
            .lines()
            .find(|line| line.starts_with("\"MachineGuid\"="))
            .unwrap()
            .to_owned()
    };
    let guid = saved_guid(&old.join("system.reg"));
    let old_root = fx.old.join("runtimes");
    let mut pending = vec![old.clone()];
    let mut changed = 0;
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
                continue;
            }
            if !kind.is_symlink() {
                continue;
            }
            let target = fs::read_link(&path).unwrap();
            let replacement = if target.starts_with("/runtime/files") {
                let leaf = path.file_name().unwrap().to_str().unwrap();
                let retained = PathBuf::from("retained-prefix-files")
                    .join(format!("{}-{leaf}", "a".repeat(64)));
                assert!(retired_wine_cache(
                    path.strip_prefix(&old).unwrap(),
                    &retained
                ));
                changed += 1;
                old_root.join(retained)
            } else if let Ok(relative) = target.strip_prefix("/work/home") {
                fx.locations.home.join(relative)
            } else {
                continue;
            };
            assert!(path.starts_with(&old) && old.starts_with(fx.temp.path()));
            fs::remove_file(&path).unwrap();
            symlink(replacement, path).unwrap();
        }
    }
    assert!(changed > 1000);
    let dxgi = old.join("drive_c/windows/system32/dxgi.dll");
    assert!(fs::symlink_metadata(&dxgi).unwrap().is_file());
    fs::set_permissions(dxgi, fs::Permissions::from_mode(0o775)).unwrap();
    let plan = fx.plan();
    assert_eq!(plan.rows.len(), 1);
    let cancel = AtomicBool::new(false);
    assert_eq!(fx.run(&plan, &cancel).unwrap()["activationPending"], true);
    let state = fx.read();
    let mut game = state["games"][0].clone();
    crate::core_game_settings::project(&mut game, &state);
    let context = crate::core_runtime::capture(&runtime, Some(&fx.locations.dest), &game).unwrap();
    let copied = context.paths.compatibility.join("pfx");
    assert!(!copied.exists());
    let scratch = get("NEXUS_TEST_REAL_PROTON_LOG");
    let log = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(scratch)
        .unwrap();
    let display = vec![(
        "XDG_RUNTIME_DIR",
        std::env::var_os("XDG_RUNTIME_DIR").unwrap(),
    )];
    let prepared =
        crate::core_proton::prepare(&context, &fx.locations.home, &display, &cancel, Some(log))
            .unwrap();
    drop(prepared);
    assert!(copied.join("drive_c/windows/system32/dxgi.dll").is_file());
    assert!(copied
        .join("drive_c/windows/system32/kernel32.dll")
        .is_file());
    assert_eq!(
        fs::read(copied.join(SLOT)).unwrap(),
        b"real inert import save canary"
    );
    assert_eq!(saved_guid(&copied.join("system.reg")), guid);
    assert_eq!(saved_guid(&old.join("system.reg")), guid);
    assert!(!old_root.exists());
    println!("PASS exact managed Standard rebuilt a real synthetic prefix's retired builtins and preserved save bytes and MachineGuid without legacy runtime");
}

#[test]
fn activation_omits_only_exact_retired_optional_components() {
    let world = Fixture::new(&[]);
    let root = world.temp.path().join("runtime");
    let suffix = Path::new("lib/wine/x86_64-windows/winewayland.drv");
    let old = Path::new("drive_c/windows/system32/winewayland.drv");
    let leaf = root.join("files").join(suffix);
    fs::create_dir_all(leaf.parent().unwrap()).unwrap();
    let empty = json!({"files":{},"symlinks":{}});
    assert_eq!(activation_target(&root, &empty, old, suffix).unwrap(), None);
    let foreign = Path::new("lib/wine/x86_64-windows/random.dll");
    let foreign_path = Path::new("drive_c/windows/system32/random.dll");
    assert!(activation_target(&root, &empty, foreign_path, foreign).is_err());
    assert!(activation_target(
        &root,
        &empty,
        Path::new("drive_c/windows/syswow64/winewayland.drv"),
        suffix
    )
    .is_err());
    let declared = json!({"files":{"files/lib/wine/x86_64-windows/winewayland.drv":"hash"}});
    assert!(activation_target(&root, &declared, old, suffix).is_err());
    symlink("missing", &leaf).unwrap();
    assert!(
        activation_target(&root, &empty, old, suffix).is_err(),
        "dangling installed link is not an omission"
    );
    fs::remove_file(&leaf).unwrap();
    fs::write(&leaf, b"present in another modern family").unwrap();
    assert_eq!(
        activation_target(&root, &declared, old, suffix).unwrap(),
        Some(leaf)
    );
    let actual = root.join("files").join(foreign);
    fs::write(&actual, b"declared payload").unwrap();
    let alias = root.join("files").join(suffix);
    fs::remove_file(&alias).unwrap();
    symlink("random.dll", &alias).unwrap();
    let only_target = json!({"files":{"files/lib/wine/x86_64-windows/random.dll":"hash"}});
    assert!(activation_target(&root, &only_target, old, suffix).is_err());
    let declared_alias = json!({"files":{"files/lib/wine/x86_64-windows/random.dll":"hash"},
        "symlinks":{"files/lib/wine/x86_64-windows/winewayland.drv":"random.dll"}});
    assert_eq!(
        activation_target(&root, &declared_alias, old, suffix).unwrap(),
        Some(alias)
    );
}

#[test]
fn conflicting_destination_and_cancellation_never_switch_the_registered_game() {
    let fx = Fixture::new(&["Game Title"]);
    let plan = fx.plan();
    let before = json!({"games":[],"settings":{"market":"CZ"}});
    fx.store(&before);
    let cancel = AtomicBool::new(true);
    assert!(fx.run(&plan, &cancel).is_err());
    assert_eq!(fx.read(), before);
    assert!(!fx.locations.dest.exists());
    let conflict = fx.locations.dest.join("compatdata/Game Title");
    fs::create_dir_all(&conflict).unwrap();
    fs::write(conflict.join("new.sav"), b"unrelated newer save").unwrap();
    cancel.store(false, Ordering::Release);
    assert!(fx.run(&plan, &cancel).is_err());
    assert_eq!(fx.read(), before);
    assert_eq!(
        fs::read(conflict.join("new.sav")).unwrap(),
        b"unrelated newer save"
    );
    assert_eq!(fx.plan().rows[0].name, "Game Title (2)");
    assert_ne!(fx.plan().review, plan.review);
    assert_eq!(
        fs::read(fx.old_prefix(0).join(SLOT)).unwrap(),
        b"Save sentinel 0"
    );
}

#[test]
fn unsafe_link_busy_source_and_legacy_wine_produce_no_active_copy() {
    let fx = Fixture::new(&["Safe Game", "Unsafe Game"]);
    let before = json!({"games":[],"settings":{}});
    fx.store(&before);
    let plan = fx.plan();
    let singleton = fx.previous_file().parent().unwrap().join("SingletonLock");
    symlink(format!("fixture-{}", std::process::id()), &singleton).unwrap();
    assert!(fx
        .run(&plan, &AtomicBool::new(false))
        .unwrap_err()
        .to_string()
        .contains("Close the previous launcher"));
    fs::remove_file(singleton).unwrap();
    symlink("../../../../tmp/no-copy", fx.old_prefix(1).join("outside")).unwrap();
    assert!(fx.run(&plan, &AtomicBool::new(false)).is_err());
    assert_eq!(fx.read(), before);
    assert_eq!(
        fs::read_dir(fx.locations.dest.join("compatdata"))
            .unwrap()
            .count(),
        0
    );
    let original = fx.old_prefix(1);
    let renamed = original.with_file_name("not-active-test-prefix");
    fs::rename(&original, &renamed).unwrap();
    let wine = fx
        .old
        .join("prefixes")
        .join(fx.previous["games"][1]["id"].as_str().unwrap());
    fs::create_dir_all(&wine).unwrap();
    fs::write(wine.join("local-save"), b"legacy fixture").unwrap();
    let limited = fx.plan();
    assert_eq!(limited.rows.len(), 1);
    assert_eq!(limited.skipped, 1);
    assert_eq!(
        fs::read(wine.join("local-save")).unwrap(),
        b"legacy fixture"
    );
}

#[test]
fn dismiss_marker_and_path_validation_prevent_unexpected_mutation() {
    let fx = Fixture::new(&[" .. / .. "]);
    let dismissed = json!({"settings":{},"games":[],"saveImportOfferDismissed":true});
    assert!(scan(fx.locations.clone(), &dismissed, true)
        .unwrap()
        .rows
        .is_empty());
    assert_eq!(
        scan(fx.locations.clone(), &dismissed, false).unwrap().rows[0].name,
        "Game"
    );
    assert!(Identity::parse(&json!({"layout":"named","name":"../../escape"})).is_err());
    assert!(core_prefix::verify(
        &fx.locations.dest,
        "game",
        &Identity::Named("Not imported".into()),
        None
    )
    .is_err());
    assert!(!fx.locations.dest.exists());
}
