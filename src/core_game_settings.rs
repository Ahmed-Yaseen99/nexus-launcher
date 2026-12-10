//! Per-game preferences. Writes only the native profile registry, never game
//! directories, old launcher settings, runtime pointers, prefixes or saves.
use crate::core::{directory, invalid, profile_directory, read_state};
use crate::core_install::DownloadPlay;
use crate::game_tools::{ControllerMode, DUAL_SENSE, DUAL_SHOCK_4};
use serde_json::{json, Value};
use std::{
    fs::{self, File}, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
const FIELDS: &[&str] = &[
    "title",
    "locale",
    "runtime",
    "launchTools",
    "runtimePrefixIdentity",
    "runtimePrefixDataRoot",
    "lastPlayed",
    "cloudSavesDisabled",
];
/// Per-game cloud-save opt-out. Absence means enabled: the default must not
/// write anything, and an explicit `false` is stored only when sent.
pub(crate) fn cloud_saves_disabled(game: &Value) -> bool {
    game["cloudSavesDisabled"].as_bool() == Some(true)
}
fn locale(text: &str) -> io::Result<String> {
    let normalized = crate::game_locale::normalize(text)?;
    if !normalized.is_empty() {
        crate::game_locale::windows(&normalized)?;
    }
    Ok(normalized)
}
fn normalize(patch: &Value) -> io::Result<Value> {
    let fields = patch
        .as_object()
        .filter(|o| !o.is_empty() && o.len() <= 5)
        .ok_or_else(|| invalid("Invalid game preferences"))?;
    let mut result = json!({});
    for (key, value) in fields {
        match key.as_str() {
            "title" => {
                let title = value
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
                    .ok_or_else(|| invalid("Enter a game name"))?;
                result[key] = title.into();
            }
            "locale" => {
                result[key] = locale(
                    value
                        .as_str()
                        .ok_or_else(|| invalid("Invalid game language"))?,
                )?
                .into();
            }
            "runtime" => {
                let family = value
                    .as_str()
                    .filter(|s| matches!(*s, "default" | "nexus" | "nexus-cachyos"))
                    .ok_or_else(|| invalid("Choose Standard or CachyOS"))?;
                result[key] = family.into();
            }
            "launchTools" => {
                let tools = value
                    .as_object()
                    .filter(|o| o.len() <= 6)
                    .ok_or_else(|| invalid("Invalid launch tools"))?;
                let mut normalized = json!({});
                for (key, value) in tools {
                    match key.as_str() {
                        DUAL_SENSE | DUAL_SHOCK_4 => {
                            if let Some(saved) = ControllerMode::from_saved(Some(value))?.saved_value() {
                                normalized[key] = saved;
                            }
                        }
                        "mangoHud" | "gamescope" if value.is_boolean() => {
                            normalized[key] = value.clone();
                        }
                        "gamescopeArgs" | "launchOptions" => {
                            let text = value
                                .as_str()
                                .filter(|s| s.len() <= 8192 && !s.contains(['\0', '\r', '\n']))
                                .ok_or_else(|| invalid("Invalid launch options"))?;
                            normalized[key] = text.into();
                        }
                        _ => return Err(invalid("Unknown launch tool preference")),
                    }
                }
                crate::game_tools::Options::parse(&normalized)?;
                result[key] = normalized;
            }
            "cloudSavesDisabled" => {
                let disabled = value
                    .as_bool()
                    .ok_or_else(|| invalid("Invalid cloud save preference"))?;
                result[key] = disabled.into();
            }
            _ => return Err(invalid("This game preference is not supported")),
        }
    }
    Ok(result)
}
/// Called only by a validated, already-owned SDK session. This private history
/// field is deliberately NOT accepted by the public preferences patch.
pub(crate) fn record_played(dir: &std::fs::File, id: &str) -> io::Result<String> {
    if id.is_empty() || id.len() > 128 {
        return Err(invalid("Invalid played game identity"));
    }
    let owner = fs::metadata("/proc/self")?.uid();
    let _state_write = crate::core_import::concurrent_state_write()?;
    let mut state = read_state(dir, owner)?;
    if state.get("gamePreferences").is_none() {
        state["gamePreferences"] = json!({});
    }
    let map = state["gamePreferences"]
        .as_object_mut()
        .filter(|m| m.len() <= 2048)
        .ok_or_else(|| invalid("Invalid saved game preferences"))?;
    if !map.contains_key(id) && map.len() >= 2048 {
        return Err(invalid("Too many saved game preferences"));
    }
    let entry = map
        .entry(id)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| invalid("Invalid saved game preferences"))?;
    let timestamp = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now())
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    entry.insert("lastPlayed".into(), timestamp.clone().into());
    crate::core_import::save(dir, &state)?;
    Ok(timestamp)
}
pub(crate) fn project(game: &mut Value, state: &Value) {
    let Some(id) = game["id"].as_str().map(str::to_owned) else {
        return;
    };
    if let Some(saved) = state["gamePreferences"].get(&id).and_then(Value::as_object) {
        for key in FIELDS {
            if let Some(value) = saved.get(*key) {
                game[*key] = value.clone();
            }
        }
    }
}

/// A prefix may have been reserved by a worker that later failed or was
/// cancelled. Refresh only that game's binding, not the live queue/session.
pub(crate) fn refresh_prefix_binding(profile: &Path, snapshot: &mut Value, id: &str) -> io::Result<()> {
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = crate::core::profile_directory(profile, owner)?;
    let state = crate::core::read_state(&dir, owner)?;
    let Some(game) = snapshot["games"].as_array_mut().and_then(|rows| rows.iter_mut().find(|row| row["id"] == id)) else { return Ok(()); };
    let saved = &state["gamePreferences"][id];
    for key in ["runtimePrefixIdentity", "runtimePrefixDataRoot"] {
        if let Some(value) = saved.get(key) { game[key] = value.clone(); }
    }
    Ok(())
}
pub(crate) fn prefix_root(game: &Value, runtime_root: &Path) -> io::Result<PathBuf> {
    prefix_root_with(game, || Ok(runtime_root.to_path_buf()))
}

pub(crate) fn browse_prefix_root(snapshot: &Value, game: &Value) -> io::Result<PathBuf> {
    prefix_root_with(game, || crate::core_runtime::root_for_game(snapshot, game))
}

fn prefix_root_with(game: &Value, runtime_root: impl FnOnce() -> io::Result<PathBuf>) -> io::Result<PathBuf> {
    let path = game["runtimePrefixDataRoot"]
        .as_str()
        .or_else(|| game["importedRuntimeContext"]["dataRoot"].as_str())
        .map(PathBuf::from);
    let path = match path {
        Some(path) => path,
        None => runtime_root()?.parent().map(Path::to_path_buf)
            .ok_or_else(|| invalid("Missing prefix data location"))?,
    };
    if !path.is_absolute()
        || path.components().any(|c| {
            !matches!(
                c,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            )
        })
    {
        return Err(invalid("Invalid saved prefix location"));
    }
    let info = directory(&path)?.metadata()?;
    crate::core::check_game_data_container(&path, &info, fs::metadata("/proc/self")?.uid())?;
    Ok(path)
}
pub(crate) fn update(profile: &Path, id: &str, patch: &Value) -> io::Result<Value> {
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = profile_directory(profile, owner)?;
    dir.try_lock()
        .map_err(|_| invalid("Finish the current operation before saving game preferences"))?;
    update_locked(profile, &dir, owner, id, patch, None)
}

pub(crate) fn update_during_download(profile: &Path, id: &str, view: &Value, patch: &Value, download: DownloadPlay) -> io::Result<Value> {
    let owner = fs::metadata("/proc/self")?.uid();
    if crate::core_entitlements::lease_owner(profile, &download.lease).ok()!=Some(owner) {
        return Err(invalid("The active download no longer owns this profile"));
    }
    update_locked(profile,&download.lease,owner,id,patch,Some((&download,view)))
}

fn update_locked(profile:&Path,dir:&File,owner:u32,id:&str,patch:&Value,borrow:Option<(&DownloadPlay,&Value)>)->io::Result<Value> {
    let mut patch = normalize(patch)?;
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err(invalid("Invalid game identity"));
    }
    // Install finalization and play history can share the active worker's
    // profile lock. Serialize the registry's whole read-modify-write.
    let _state_write=crate::core_import::concurrent_state_write()?;
    let mut state = read_state(dir, owner)?;
    let idle_snapshot;
    let (mut current,snapshot)=if let Some((_,view))=borrow {
        // The Core supplies its own visible game row, not request payload.
        // Recheck this registration/receipt only, never scan another job's
        // changing journals to save the settings of this installed game.
        let mut visible=view["games"].as_array().into_iter().flatten().filter(|row|row["id"]==id);
        let game=visible.next().ok_or_else(||invalid("Game not found in this profile"))?;
        if visible.next().is_some(){return Err(invalid("Ambiguous saved game identity"));}
        let current=if game["origin"]=="import" {
            let mut matching=state["games"].as_array().into_iter().flatten().filter(|row|row["id"]==id);
            let saved=matching.next().filter(|row|row["origin"]=="import" && row["path"]==game["path"] && row["importIdentity"]==game["importIdentity"])
                .ok_or_else(||invalid("The imported game registration changed"))?;
            if matching.next().is_some(){return Err(invalid("Ambiguous saved game identity"));}
            crate::core_import::project(saved).ok_or_else(||invalid("The imported game is no longer available"))?
        }else{game.clone()};
        if !matches!(current["installState"].as_str(),Some("ready"|"staged")) {
            return Err(invalid("Choose a completed installation to change its settings during a download"));
        }
        // The resolver can also infer the configured runtime from the
        // sole legacy runtime root of the visible library.
        (current,view)
    }else{
        idle_snapshot=crate::core::snapshot(profile)?;
        let mut matching=idle_snapshot["games"].as_array().into_iter().flatten().filter(|row|row["id"]==id);
        let current=matching.next().ok_or_else(||invalid("Game not found in this profile"))?.clone();
        if matching.next().is_some(){return Err(invalid("Ambiguous saved game identity"));}
        (current,&idle_snapshot)
    };
    project(&mut current,&state);
    let download=borrow.map(|(download,_)|download);
    let check_paths=|paths:&[&Path]|download.map_or(Ok(()),|active|active.check_paths(paths)
        .map_err(|_|invalid("Wait for the related download before saving these game preferences")));
    let mut protected=Vec::new();
    let directory_identity=if download.is_some(){
        let identity=crate::core_folders::game(profile,&current)?;
        protected.push(PathBuf::from(identity["folder"].as_str().ok_or_else(||invalid("Missing installed game directory"))?));
        protected.push(profile.join("launcher-state.json"));
        check_paths(&protected.iter().map(PathBuf::as_path).collect::<Vec<_>>())?;
        Some(identity)
    }else{None};
    if let Some(selection) = patch["runtime"]
        .as_str()
        .filter(|s| crate::core_prefix::selection(&current).ok() != Some(*s))
    {
        if download.is_some() && state["settings"]["runtimeRoot"].is_string()
            && state["settings"]["runtimeRoot"]!=snapshot["settings"]["runtimeRoot"] {
            return Err(invalid("The configured runtime changed. Open the game settings again"));
        }
        let root = crate::core_runtime::root_for_game(snapshot, &current)?;
        check_paths(&[&root])?;
        // Capture the original location BEFORE changing its selected family.
        let data_root = prefix_root(&current, &root)?;
        let identity = crate::core_prefix::capture(&data_root, id, &current)?;
        let paths=identity.paths(&data_root,id)?;
        check_paths(&[&paths.compatibility,&paths.legacy_wine])?;
        let runtime = crate::core_runtime::select_for_game(&root, selection, &current)?;
        if crate::core_runtime::requires_managed_import(&current) {
            crate::core_prefix::verify_for_preparation(&data_root, id, &identity, runtime.prefix_schema)?;
        } else {
            crate::core_prefix::verify(&data_root, id, &identity, runtime.prefix_schema)?;
        }
        patch["runtimePrefixIdentity"] = identity.value();
        patch["runtimePrefixDataRoot"] = json!(data_root);
        protected.extend([root,runtime.root,paths.compatibility,paths.legacy_wine]);
    }
    if state.get("gamePreferences").is_none() {
        state["gamePreferences"] = json!({});
    }
    let preferences = state["gamePreferences"]
        .as_object_mut()
        .filter(|o| o.len() <= 2048)
        .ok_or_else(|| invalid("Invalid saved game preferences"))?;
    if !preferences.contains_key(id) && preferences.len() >= 2048 {
        return Err(invalid("Too many saved game preferences"));
    }
    let saved = preferences
        .entry(id)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| invalid("Invalid saved game preferences"))?;
    for (key, value) in patch.as_object().unwrap() {
        saved.insert(key.clone(), value.clone());
    }
    if let Some(identity)=directory_identity {
        if crate::core_folders::game(profile,&current)?!=identity {
            return Err(invalid("The game folder changed before its preferences could be saved"));
        }
        check_paths(&protected.iter().map(PathBuf::as_path).collect::<Vec<_>>())?;
        if crate::core_entitlements::lease_owner(profile,dir).ok()!=Some(owner) {
            return Err(invalid("The active download no longer owns this profile"));
        }
    }
    crate::core_import::save(dir, &state)?;
    project(&mut current, &state);
    Ok(current)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_prefix_container_accepts_group_write_behind_a_private_parent() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let private = tempfile::Builder::new().permissions(fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let data = private.path().join("data");
        let alias = private.path().join("alias");
        fs::create_dir(&data).unwrap();
        fs::set_permissions(&data, fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(prefix_root(&json!({"runtimePrefixDataRoot":data}), Path::new("/unused")).unwrap(), data);
        assert_eq!(prefix_root(&json!({}), &data.join("runtime")).unwrap(), data);
        symlink(&data, &alias).unwrap();
        assert!(prefix_root(&json!({"runtimePrefixDataRoot":alias}), Path::new("/unused")).is_err());
        fs::set_permissions(&data, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(prefix_root(&json!({"runtimePrefixDataRoot":data}), Path::new("/unused")).is_err());
    }

    #[test]
    fn game_preferences_save_under_a_disjoint_owned_download_without_touching_payloads() {
        use std::os::unix::fs::DirBuilderExt;
        let fixture=tempfile::Builder::new().prefix("game-settings-download-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=fixture.path().join("service");
        let game=fixture.path().join("installed");
        let transfer=fixture.path().join("downloading");
        let other_profile=fixture.path().join("foreign");
        for dir in [&profile,&game,&transfer,&other_profile] {
            fs::DirBuilder::new().mode(0o700).create(dir).unwrap();
        }
        for path in [&game,&transfer] {
            fs::write(path.join("MicrosoftGame.config"),br#"<Game><Identity Name="Fixture.Game" Version="1.0.0.0"/><StoreId>AAA000000001</StoreId><ExecutableList><Executable TargetDeviceFamily="PC" Name="Game.exe"/></ExecutableList></Game>"#).unwrap();
            fs::write(path.join("Game.exe"),b"inert game file").unwrap();
            fs::write(path.join(".xodus-streaming.msixvc"),b"inert container").unwrap();
        }
        let owner=fs::metadata("/proc/self").unwrap().uid();
        let lease=profile_directory(&profile,owner).unwrap();
        lease.try_lock().unwrap();
        let lock=DownloadPlay::capture(&lease,"fixture",&transfer).unwrap();
        let installed=crate::core_import::inspect(&game).unwrap();
        let mut downloading=crate::core_import::inspect(&transfer).unwrap();
        downloading["importedRuntimeContext"]=json!({"runtimeRoot":transfer});
        let id=installed["id"].as_str().unwrap();
        let transfer_id=downloading["id"].as_str().unwrap();
        let view=json!({"games":[installed,downloading],"settings":{"market":"CZ"}});
        let mut state=view.clone();
        state["gamePreferences"][id]["lastPlayed"]="previous stamp".into();
        crate::core_import::save(&lease,&state).unwrap();
        let patch=json!({"locale":"cs-CZ","launchTools":{"launchOptions":"TEST=1 %command%"}});
        assert!(update(&profile,id,&patch).is_err(),"The ordinary independent lock must still fail");
        assert_ne!(id,transfer_id);
        assert!(update_during_download(&other_profile,id,&view,&patch,lock.duplicate().unwrap()).is_err());
        assert!(update_during_download(&profile,transfer_id,&view,&patch,lock.duplicate().unwrap()).is_err());
        let runtime=update_during_download(&profile,id,&view,&json!({"runtime":"nexus-cachyos"}),lock.duplicate().unwrap()).unwrap_err();
        assert!(runtime.to_string().contains("related download"));
        assert_eq!(read_state(&lease,owner).unwrap(),state);
        use std::{io::Write,os::unix::fs::OpenOptionsExt};
        let journal=profile.join("rust-install-unrelated.json");
        fs::OpenOptions::new().create_new(true).write(true).mode(0o600).open(&journal).unwrap().write_all(b"unreadable unrelated receipt").unwrap();
        assert!(crate::core::snapshot(&profile).is_err(),"Control: full download projection would block saving");
        let updated=update_during_download(&profile,id,&view,&patch,lock).unwrap();
        assert_eq!(updated["locale"],"cs-CZ");
        assert_eq!(updated["launchTools"]["launchOptions"],"TEST=1 %command%");
        state["gamePreferences"][id]["locale"]="cs-CZ".into();
        state["gamePreferences"][id]["launchTools"]=patch["launchTools"].clone();
        assert_eq!(read_state(&lease,owner).unwrap(),state);
        assert!(profile_directory(&profile,owner).unwrap().try_lock().is_err());
        assert_eq!(fs::read(game.join("Game.exe")).unwrap(),b"inert game file");
        assert_eq!(fs::read(transfer.join(".xodus-streaming.msixvc")).unwrap(),b"inert container");
        assert_eq!(fs::read(journal).unwrap(),b"unreadable unrelated receipt");
    }

    #[test]
    fn play_history_updates_only_internal_metadata_without_replacing_preferences() {
        let slot = tempfile::Builder::new()
            .prefix("history-check-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let dir = std::fs::File::open(slot.path()).unwrap();
        dir.try_lock().unwrap();
        let before = json!({"settings":{"market":"CZ"},"games":[{"id":"one","path":"/original/game"}],"gamePreferences":{"one":{"title":"Owned game","runtime":"nexus-cachyos","runtimePrefixIdentity":{"layout":"game"}}}});
        crate::core_import::save(&dir, &before).unwrap();
        let stamp = record_played(&dir, "one").unwrap();
        assert!(chrono::DateTime::parse_from_rfc3339(&stamp).is_ok());
        let state = read_state(&dir, dir.metadata().unwrap().uid()).unwrap();
        let mut expected = before;
        expected["gamePreferences"]["one"]["lastPlayed"] = stamp.into();
        assert_eq!(state, expected);
        assert!(normalize(&json!({"lastPlayed":"2099-01-01T00:00:00Z"})).is_err());
    }
    #[test]
    fn only_bounded_preferences_and_original_language_shapes_are_accepted() {
        assert_eq!(locale(" ZH-hANT-tw ").unwrap(), "zh-Hant-TW");
        assert_eq!(locale("de").unwrap(), "de");
        assert_eq!(locale("").unwrap(), "");
        for bad in [
            "und",
            "en_US",
            "../../other",
            "en-US-extra",
            "x",
            "en-1234-US-GB",
        ] {
            assert!(locale(bad).is_err());
        }
        assert!(normalize(&json!({"path":"/other/game"})).is_err());
        assert!(normalize(&json!({"runtime":"arbitrary-wine"})).is_err());
        assert!(normalize(&json!({"launchTools":{"unexpected":true}})).is_err());
        let mut game = json!({"id":"one","path":"/original/game","runtime":"nexus-cachyos","runtimePrefixIdentity":{"layout":"game"}});
        project(
            &mut game,
            &json!({"gamePreferences":{"one":{"title":"New display name","path":"/other/game"}}}),
        );
        assert_eq!(game["path"], "/original/game");
        assert_eq!(game["runtime"], "nexus-cachyos");
        assert_eq!(game["runtimePrefixIdentity"]["layout"], "game");
    }
    #[test]
    fn controller_overrides_normalize_legacy_values_and_preserve_explicit_opt_out() {
        let patch = |tools: Value| normalize(&json!({"launchTools":tools}));
        assert_eq!(patch(json!({"dualSenseCompatibility":false,"dualShock4Compatibility":"default","gamescope":false})).unwrap(),
            json!({"launchTools":{"gamescope":false}}));
        assert_eq!(patch(json!({"dualSenseCompatibility":true,"dualShock4Compatibility":"disabled","mangoHud":true})).unwrap(),
            json!({"launchTools":{"dualSenseCompatibility":true,"dualShock4Compatibility":"disabled","mangoHud":true}}));
        assert_eq!(patch(json!({"dualShock4Compatibility":"enabled"})).unwrap(),
            json!({"launchTools":{"dualShock4Compatibility":true}}));
        for invalid in [Value::Null, json!(1), json!("false"), json!("unknown")] {
            for key in [DUAL_SENSE, DUAL_SHOCK_4] {
                assert!(patch(json!({(key):invalid})).is_err());
                assert!(crate::game_tools::Options::parse(&json!({(key):invalid})).is_err());
            }
        }
    }
    #[test]
    fn cloud_saves_are_enabled_by_default_and_only_an_explicit_preference_is_stored() {
        // Default: no key is accepted or projected, so nothing is written.
        assert!(!cloud_saves_disabled(&json!({"id":"one"})));
        assert!(!cloud_saves_disabled(&json!({"cloudSavesDisabled":false})));
        assert!(cloud_saves_disabled(&json!({"cloudSavesDisabled":true})));
        assert!(normalize(&json!({"path":"/other/game"})).is_err());
        assert!(normalize(&json!({"cloudSavesDisabled":"yes"})).is_err());
        assert!(normalize(&json!({"cloudSavesDisabled":1})).is_err());
        assert_eq!(
            normalize(&json!({"cloudSavesDisabled":true})).unwrap(),
            json!({"cloudSavesDisabled":true})
        );
        let mut game = json!({"id":"one","path":"/original/game","executable":"game.exe"});
        project(&mut game, &json!({"gamePreferences":{"one":{"cloudSavesDisabled":true}}}));
        assert!(cloud_saves_disabled(&game));
        // Projection never invents the preference or touches the install.
        assert_eq!(game["path"], "/original/game");
        assert_eq!(game["executable"], "game.exe");
        let mut untouched = json!({"id":"two","path":"/original/game"});
        project(&mut untouched, &json!({"gamePreferences":{"two":{"title":"Renamed"}}}));
        assert!(untouched.get("cloudSavesDisabled").is_none());
    }
}
