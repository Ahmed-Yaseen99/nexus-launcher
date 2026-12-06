//! Per-game preferences. Writes only the native profile registry, never game
//! directories, old launcher settings, runtime pointers, prefixes or saves.
use crate::core::{directory, invalid, profile_directory, read_state};
use serde_json::{json, Value};
use std::{
    fs, io,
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
                        "dualSenseCompatibility"
                        | "dualShock4Compatibility"
                        | "mangoHud"
                        | "gamescope"
                            if value.is_boolean() =>
                        {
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
pub(crate) fn prefix_root(game: &Value, runtime_root: &Path) -> io::Result<PathBuf> {
    let path = game["runtimePrefixDataRoot"]
        .as_str()
        .or_else(|| game["importedRuntimeContext"]["dataRoot"].as_str())
        .map(PathBuf::from)
        .or_else(|| runtime_root.parent().map(Path::to_path_buf))
        .ok_or_else(|| invalid("Missing prefix data location"))?;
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
    if info.uid() != fs::metadata("/proc/self")?.uid() || info.mode() & 0o022 != 0 {
        return Err(invalid("The saved prefix data location is not safe"));
    }
    Ok(path)
}
pub(crate) fn update(profile: &Path, id: &str, patch: &Value) -> io::Result<Value> {
    let mut patch = normalize(patch)?;
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err(invalid("Invalid game identity"));
    }
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = profile_directory(profile, owner)?;
    dir.try_lock()
        .map_err(|_| invalid("Finish the current operation before saving game preferences"))?;
    let mut state = read_state(&dir, owner)?;
    let snapshot = crate::core::snapshot(profile)?;
    let mut matches = snapshot["games"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|g| g["id"] == id);
    let current = matches
        .next()
        .ok_or_else(|| invalid("Game not found in this profile"))?;
    if matches.next().is_some() {
        return Err(invalid("Ambiguous saved game identity"));
    }
    if let Some(selection) = patch["runtime"]
        .as_str()
        .filter(|s| crate::core_prefix::selection(current).ok() != Some(*s))
    {
        let root = crate::core_runtime::root_for_game(&snapshot, current)?;
        // Capture the original location BEFORE changing its selected family.
        let data_root = prefix_root(current, &root)?;
        let identity = crate::core_prefix::capture(&data_root, id, current)?;
        let runtime = crate::core_runtime::select_for_game(&root, selection, current)?;
        if crate::core_runtime::requires_managed_import(current) {
            crate::core_prefix::verify_for_preparation(&data_root, id, &identity, runtime.prefix_schema)?;
        } else {
            crate::core_prefix::verify(&data_root, id, &identity, runtime.prefix_schema)?;
        }
        patch["runtimePrefixIdentity"] = identity.value();
        patch["runtimePrefixDataRoot"] = json!(data_root);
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
    crate::core_import::save(&dir, &state)?;
    let mut result = current.clone();
    project(&mut result, &state);
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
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
