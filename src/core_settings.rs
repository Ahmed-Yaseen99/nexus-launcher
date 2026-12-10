//! The currently supported ordinary preferences, committed atomically.
//! Unknown settings are refused, never acknowledged without implementation.
use crate::core::{beneath, invalid, profile_directory, read_state};
use crate::game_tools::{DUAL_SENSE, DUAL_SHOCK_4};
use serde_json::Value;
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};
#[path = "core_ui_preferences.rs"]
pub(crate) mod ui;
pub(crate) const AUTO_STEAM: &str = "autoAddGamesToSteam";
/// Opt-in automatic installed-game updates. Default false: without an explicit
/// opt-in nothing is queued and automatic checks stay read-only.
pub(crate) const AUTO_GAME_UPDATES: &str = "autoUpdateGames";
pub(crate) const KEYS: &[&str] = &["interfaceLanguage", ui::SCALE, "closeToTray", "runtimeRoot", "parallelDownloads", "verboseLogs", AUTO_STEAM, AUTO_GAME_UPDATES, DUAL_SENSE, DUAL_SHOCK_4, crate::shader_cache::KEY, crate::core_download_limit::KEY];

/// Only an explicit stored `true` opts in. A missing, null or malformed value
/// means false, so an unreadable preference can never start a download.
pub(crate) fn auto_game_updates(settings: &Value) -> bool {
    settings[AUTO_GAME_UPDATES].as_bool() == Some(true)
}

pub(crate) fn valid_parallel_downloads(value: i64) -> bool { (1..=16).contains(&value) }

pub(crate) fn parallel_downloads(settings: &Value) -> u8 {
    settings["parallelDownloads"].as_i64().filter(|value|valid_parallel_downloads(*value)).unwrap_or(4) as u8
}

/// Capture this preference from the same protected profile as the transfer.
pub(crate) fn capture_parallel_downloads(lease: &fs::File, owner: u32) -> io::Result<u8> {
    Ok(parallel_downloads(&read_state(lease, owner)?["settings"]))
}
pub(crate) fn update(profile: &Path, patch: &Value) -> io::Result<()> {
    let fields = patch
        .as_object()
        .filter(|o| !o.is_empty() && o.len() <= KEYS.len())
        .ok_or_else(|| invalid("Invalid settings request"))?;
    if ui::isolated(patch) { return ui::save(profile, fields); }
    if ui::contains(fields) { return Err(invalid("Save interface preferences separately from game and download settings")); }
    for (key, value) in fields {
        match key.as_str() {
            "verboseLogs" | AUTO_STEAM | AUTO_GAME_UPDATES if value.is_boolean() => (),
            DUAL_SENSE | DUAL_SHOCK_4 => {
                if !value.is_boolean() { return Err(invalid("Invalid controller compatibility setting.")); }
            }
            "parallelDownloads" => {
                if !value.as_i64().is_some_and(valid_parallel_downloads) {
                    return Err(invalid("Choose a whole number from 1 to 16 for parallel streams"));
                }
            }
            "runtimeRoot" => {
                let raw = value
                    .as_str()
                    .filter(|s| {
                        !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control)
                    })
                    .ok_or_else(|| invalid("Choose an existing absolute runtime directory"))?;
                let path = Path::new(raw);
                let info = fs::symlink_metadata(path)?;
                if !path.is_absolute()
                    || path.canonicalize()? != path
                    || !info.is_dir()
                    || info.uid() != fs::metadata("/proc/self")?.uid()
                    || info.mode() & 0o022 != 0
                {
                    return Err(invalid("Choose an owned canonical runtime directory"));
                }
            }
            _ => {
                return Err(invalid(
                    "This preference is not available in this launcher yet",
                ))
            }
        }
    }
    let owner = fs::metadata("/proc/self")?.uid();
    let directory = profile_directory(profile, owner)?;
    directory.try_lock().map_err(|_| {
        invalid("The launcher profile is busy. Retry when the current operation finishes.")
    })?;
    let mut state = read_state(&directory, owner)?;
    if let Some(root) = fields.get("runtimeRoot") {
        let current = crate::core::snapshot(profile)?;
        if current["games"].as_array().is_some_and(|g| !g.is_empty())
            && crate::core_runtime::configured_root(&current)
                .ok()
                .as_deref()
                != root.as_str().map(Path::new)
        {
            return Err(invalid("Runtime folder relocation for an existing library is not enabled. Existing prefix and save locations were preserved."));
        }
    }
    if state.get("settings").is_none_or(Value::is_null) {
        state["settings"] = serde_json::json!({});
    }
    let settings = state["settings"]
        .as_object_mut()
        .ok_or_else(|| invalid("Invalid saved preferences"))?;
    for (key, value) in fields {
        settings.insert(key.clone(), value.clone());
    }
    persist(&directory,&state)
}

// Only the saved-account worker, once the backend confirms opt-in, may
// open the panel. Hiding it may never revoke retention or delete records.
pub(crate) fn account_management_under_lease(profile:&Path,lease:&fs::File,show:bool)->io::Result<()> {
    let uid=crate::core_entitlements::lease_owner(profile,lease).map_err(|_|invalid("The launcher profile changed."))?;
    let mut state=read_state(lease,uid)?;
    if state["settings"].is_null() {state["settings"]=serde_json::json!({});}
    let settings=state["settings"].as_object_mut().ok_or_else(||invalid("Invalid saved preferences"))?;
    let key=crate::core_saved_accounts::KEY;
    if settings.get(key).and_then(Value::as_bool).unwrap_or(false)==show {return Ok(());}
    settings.insert(key.into(),Value::Bool(show));
    persist(lease,&state)
}

fn persist(directory:&fs::File,state:&Value)->io::Result<()> {
    let bytes = serde_json::to_vec(state).map_err(|_| invalid("Invalid preferences"))?;
    if bytes.len() > 4 * 1024 * 1024 {
        return Err(invalid("Saved preferences are too large"));
    }
    let mut temporary = tempfile::NamedTempFile::new_in(beneath(directory))?;
    temporary.write_all(&bytes)?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(beneath(directory).join("launcher-state.json"))
        .map_err(|error| error.error)?;
    directory.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::DirBuilderExt;

    #[test]
    fn controller_defaults_persist_as_independent_booleans() {
        let fixture = tempfile::Builder::new().prefix("controller-defaults-")
            .tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = fixture.path().join("service");
        fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let initial = crate::core::snapshot(&profile).unwrap();
        for key in [DUAL_SENSE, DUAL_SHOCK_4] {
            assert!(KEYS.contains(&key));
            assert_eq!(initial["settings"][key], false);
        }
        update(&profile, &json!({(DUAL_SENSE):true})).unwrap();
        update(&profile, &json!({(DUAL_SHOCK_4):true})).unwrap();
        let state_path = profile.join("launcher-state.json");
        let saved = fs::read(&state_path).unwrap();
        assert!(update(&profile, &json!({(DUAL_SENSE):false,(DUAL_SHOCK_4):"true"})).is_err());
        assert_eq!(fs::read(&state_path).unwrap(), saved);
        update(&profile, &json!({(DUAL_SENSE):false})).unwrap();
        let reopened = crate::core::snapshot(&profile).unwrap();
        assert_eq!(reopened["settings"][DUAL_SENSE], false);
        assert_eq!(reopened["settings"][DUAL_SHOCK_4], true);
        assert_eq!(reopened["games"], initial["games"]);
    }
}
