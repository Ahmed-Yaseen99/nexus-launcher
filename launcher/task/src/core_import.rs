//! Register an explicitly chosen existing installation. Never copy or move it.
//! Manifest data describes a game; fresh SDK admission still owns every launch.
use crate::core::{beneath, descend, directory, invalid, profile_directory, read_state};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
const LIMIT: u64 = 1024 * 1024;
fn text(value: Option<&str>, limit: usize) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= limit && !s.chars().any(char::is_control))
        .map(str::to_owned)
}
pub(crate) fn entry(dir: &File, wanted: &str) -> io::Result<Option<String>> {
    let mut found = None;
    let mut count = 0;
    for row in fs::read_dir(beneath(dir))? {
        count += 1;
        if count > 16_384 {
            return Err(invalid("The selected directory has too many entries"));
        }
        let row = row?;
        let name = row.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.eq_ignore_ascii_case(wanted) {
            if found.is_some() {
                return Err(invalid("The game contains ambiguous Windows filenames"));
            }
            found = Some(name.to_owned());
        }
    }
    Ok(found)
}
fn regular(dir: &File, name: &str, limit: u64) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
        .open(beneath(dir).join(name))?;
    let info = file.metadata()?;
    let owner = fs::metadata("/proc/self")?.uid();
    if !info.is_file() || info.uid() != owner || info.mode() & 0o022 != 0 || info.len() > limit {
        return Err(invalid("The game file is unavailable or unsafe"));
    }
    Ok(file)
}
pub(crate) fn xml(dir: &File, wanted: &str) -> io::Result<Option<String>> {
    let Some(name) = entry(dir, wanted)? else {
        return Ok(None);
    };
    let mut raw = String::new();
    regular(dir, &name, LIMIT)?
        .take(LIMIT + 1)
        .read_to_string(&mut raw)?;
    if raw.len() as u64 > LIMIT {
        return Err(invalid("The game manifest is too large"));
    }
    Ok(Some(raw))
}
fn executable(dir: &File, relative: &str) -> io::Result<Option<String>> {
    if relative.len() > 512 || relative.contains(':') || relative.chars().any(char::is_control) {
        return Ok(None);
    }
    let path = relative.replace('\\', "/");
    let parts: Vec<_> = path.split('/').collect();
    if parts.is_empty()
        || parts.len() > 32
        || parts
            .iter()
            .any(|s| s.is_empty() || matches!(*s, "." | ".."))
        || !path.to_ascii_lowercase().ends_with(".exe")
    {
        return Ok(None);
    }
    let owner = fs::metadata("/proc/self")?.uid();
    let mut entries_left = 65_536;
    executable_at(dir, &parts, owner, &mut entries_left)
}

fn executable_at(
    dir: &File,
    parts: &[&str],
    owner: u32,
    entries_left: &mut usize,
) -> io::Result<Option<String>> {
    let (wanted, rest) = parts.split_first().ok_or_else(|| invalid("Invalid executable path"))?;
    let mut exact = None;
    let mut folded = Vec::new();
    for (index, row) in fs::read_dir(beneath(dir))?.enumerate() {
        if index >= 16_384 || *entries_left == 0 {
            return Err(invalid("The selected executable search has too many directory entries"));
        }
        *entries_left -= 1;
        let name = row?.file_name();
        if let Some(name) = name.to_str() {
            if name == *wanted {
                exact = Some(name.to_owned());
            } else if name.eq_ignore_ascii_case(wanted) {
                folded.push(name.to_owned());
            }
        }
    }
    let mut probe = |name: String| -> io::Result<Option<String>> {
        if rest.is_empty() {
            regular(dir, &name, 16 * 1024 * 1024 * 1024)?;
            return Ok(Some(name));
        }
        let child = descend(dir.try_clone()?, Path::new(&name), Some(owner))?;
        Ok(executable_at(&child, rest, owner, entries_left)?.map(|tail| format!("{name}/{tail}")))
    };
    // Extraction can produce two directories differing only by case. Try the
    // exact branch to completion, but don't let an exact directory with no
    // executable hide a case-folded sibling that does contain it. An unsafe
    // or ambiguous branch is an error, not an invitation to select another.
    if let Some(name) = exact {
        if let Some(path) = probe(name)? {
            return Ok(Some(path));
        }
    }
    let mut found = None;
    for name in folded {
        if let Some(path) = probe(name)? {
            if found.is_some() {
                return Err(invalid("The game contains ambiguous Windows filenames"));
            }
            found = Some(path);
        }
    }
    Ok(found)
}
pub(crate) fn inspect(path: &Path) -> io::Result<Value> {
    if !path.is_absolute() {
        return Err(invalid("Choose an absolute game folder"));
    }
    let path = path.canonicalize()?;
    let root = directory(&path)?;
    let info = root.metadata()?;
    let owner = fs::metadata("/proc/self")?.uid();
    if info.uid() != owner || info.mode() & 0o022 != 0 {
        return Err(invalid(
            "The selected game directory is unavailable or unsafe",
        ));
    }
    let game_raw = xml(&root, "MicrosoftGame.config")?;
    let appx_raw = xml(&root, "appxmanifest.xml")?;
    if game_raw.is_none() && appx_raw.is_none() {
        return Err(invalid(
            "Choose a folder containing MicrosoftGame.config or appxmanifest.xml",
        ));
    }
    let game = game_raw
        .as_deref()
        .map(roxmltree::Document::parse)
        .transpose()
        .map_err(|_| invalid("Invalid MicrosoftGame.config"))?;
    let appx = appx_raw
        .as_deref()
        .map(roxmltree::Document::parse)
        .transpose()
        .map_err(|_| invalid("Invalid appxmanifest.xml"))?;
    if game
        .as_ref()
        .is_some_and(|doc| doc.root_element().tag_name().name() != "Game")
        || appx
            .as_ref()
            .is_some_and(|doc| doc.root_element().tag_name().name() != "Package")
    {
        return Err(invalid("Invalid game manifest root"));
    }
    let attribute = |tag: &str, name: &str| {
        game.as_ref()
            .and_then(|doc| {
                doc.descendants()
                    .find(|n| n.is_element() && n.tag_name().name() == tag)
            })
            .and_then(|n| text(n.attribute(name), 512))
    };
    let appx_text = |tag: &str| {
        appx.as_ref()
            .and_then(|doc| {
                doc.descendants()
                    .find(|n| n.is_element() && n.tag_name().name() == tag)
            })
            .and_then(|n| text(n.text(), 512))
    };
    let title = attribute("ShellVisuals", "DefaultDisplayName")
        .or_else(|| appx_text("DisplayName"))
        .unwrap_or_else(|| {
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        });
    let publisher = attribute("ShellVisuals", "PublisherDisplayName")
        .or_else(|| appx_text("PublisherDisplayName"));
    let store = game
        .as_ref()
        .and_then(|doc| {
            doc.root_element()
                .children()
                .find(|node| node.has_tag_name("StoreId"))
        })
        .and_then(|n| text(n.text(), 12))
        .filter(|id| crate::core_entitlements::product_id(id));
    let mut selected = None;
    if let Some(game) = &game {
        for node in game.descendants().filter(|n| {
            n.has_tag_name("Executable")
                && n.attribute("TargetDeviceFamily") == Some("PC")
                && n.attribute("IsDevOnly") != Some("true")
        }) {
            if let Some(name) = node.attribute("Name") {
                if let Some(actual) = executable(&root, name)? {
                    selected = Some(actual);
                    break;
                }
            }
        }
    }
    if selected.is_none() {
        if let Some(appx) = &appx {
            for node in appx.descendants().filter(|n| n.has_tag_name("Application")) {
                if let Some(name) = node.attribute("Executable") {
                    if let Some(actual) = executable(&root, name)? {
                        selected = Some(actual);
                        break;
                    }
                }
            }
        }
    }
    let final_container = regular(&root, ".xodus-streaming.msixvc", u64::MAX).is_ok();
    let temporary = regular(&root, ".xodus-streaming-tmp.msixvc", u64::MAX).is_ok();
    let interrupted = match fs::symlink_metadata(beneath(&root).join(".nexus-update-incomplete-v1"))
    {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    let phase = if interrupted {
        "incomplete"
    } else if final_container && selected.is_some() {
        "ready"
    } else if temporary {
        "incomplete"
    } else {
        "imported"
    };
    let message = if interrupted {
        Some("An update was interrupted. Resume the update before playing.")
    } else if phase == "incomplete" {
        Some("The download was not completed.")
    } else if !final_container {
        Some("The Xodus streaming container is missing. The game cannot be launched yet.")
    } else if selected.is_none() {
        Some("The manifest executable is missing or ambiguous.")
    } else {
        None
    };
    let id = format!("{:x}", Sha256::digest(path.as_os_str().as_encoded_bytes()))[..16].to_owned();
    Ok(
        json!({"id":id,"title":title,"path":path,"storeId":store,"publisher":publisher,"executable":selected,
        "packageName":attribute("Identity","Name"),"installedVersion":attribute("Identity","Version"),"installState":phase,"installMessage":message,
        "origin":"import","importIdentity":{"device":info.dev(),"inode":info.ino()}}),
    )
}
pub(crate) fn save(profile: &File, state: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(state).map_err(|_| invalid("Invalid saved library"))?;
    if bytes.len() > 4 * 1024 * 1024 {
        return Err(invalid("The saved library is too large"));
    }
    let mut temporary = tempfile::NamedTempFile::new_in(beneath(profile))?;
    temporary.write_all(&bytes)?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(beneath(profile).join("launcher-state.json"))
        .map_err(|error| error.error)?;
    profile.sync_all()
}
const PREFERENCES: &[&str] = &[
    "runtime",
    "runtimeBuild",
    "runtimePrefixes",
    "runtimePrefixIdentity",
    "runtimeSeparatePrefix",
    "launchOptions",
    "launchTools",
    "language",
    "locale",
    "shaderCacheLimitGiB",
    "lastPlayed",
    "lastPlayedAt",
    "addedAt",
    "importedRuntimeContext",
];
pub(crate) fn carry_preferences(source: &Value, target: &mut Value) {
    for key in PREFERENCES {
        if let Some(value) = source.get(*key) {
            target[*key] = value.clone();
        }
    }
}
fn previous_preferences(game: &mut Value) -> io::Result<()> {
    // Read compatibility configuration only. Never write the previous launcher's
    // registry, copy a profile, or replace a game/prefix with its old contents.
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| std::path::PathBuf::from(p).join(".config")));
    let Some(config) = config.filter(|p| p.is_absolute()) else {
        return Ok(());
    };
    previous_preferences_at(game,&config,std::env::var_os("HOME").map(std::path::PathBuf::from))
}

pub(crate) fn legacy_profile(config: &Path) -> io::Result<Option<File>> {
    let owner = fs::metadata("/proc/self")?.uid();
    let path = config.join("xodus-nexus");
    let result = crate::core::descend(directory(Path::new("/"))?, path.strip_prefix("/").map_err(|_| invalid("Invalid previous profile location"))?, None);
    match result {
        Ok(dir) if dir.metadata()?.uid() == owner && dir.metadata()?.mode() & 0o022 == 0 => Ok(Some(dir)),
        Ok(_) => Err(invalid("Previous Nexus preferences could not be safely read.")),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

pub(crate) fn legacy_state(profile: &File) -> io::Result<Option<Value>> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
        .open(beneath(profile).join("launcher-state.json"))
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let info = file.metadata()?;
    if !info.is_file()
        || info.uid() != fs::metadata("/proc/self")?.uid()
        || info.mode() & 0o022 != 0
        || info.len() > 16 * 1024 * 1024
    {
        return Err(invalid("Previous Nexus preferences could not be safely read. Existing prefixes and saves were preserved."));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 16 * 1024 * 1024 {
        return Err(invalid("Previous Nexus preferences are too large"));
    }
    serde_json::from_slice(&bytes).map(Some).map_err(|_| {
        invalid("Previous Nexus preferences are unreadable. No game or prefix was changed.")
    })
}

fn previous_preferences_at(game:&mut Value,config:&Path,home:Option<std::path::PathBuf>)->io::Result<()> {
    let Some(profile) = legacy_profile(config)? else { return Ok(()); };
    let Some(state) = legacy_state(&profile)? else { return Ok(()); };
    let Some(games) = state["games"].as_array().filter(|a| a.len() <= 2048) else {
        return Err(invalid("Previous Nexus library is invalid"));
    };
    let mut matches = games
        .iter()
        .filter(|row| row["id"] == game["id"] && row["path"] == game["path"]);
    let Some(previous) = matches.next() else {
        return Ok(());
    };
    if matches.next().is_some() {
        return Err(invalid("Previous Nexus library has ambiguous game records"));
    }
    if previous
        .get("storeId")
        .is_some_and(|v| !v.is_null() && v != &game["storeId"])
        || previous
            .get("packageName")
            .is_some_and(|v| !v.is_null() && v != &game["packageName"])
    {
        return Err(invalid("This directory now describes a different game. Existing prefix preferences were preserved."));
    }
    carry_preferences(previous, game);
    if let Some(root) = state["settings"]["runtimeRoot"].as_str().filter(|s| {
        s.len() <= 4096 && !s.chars().any(char::is_control) && Path::new(s).is_absolute()
    }) {
        if let Some(data_root) = Path::new(root).parent() {
            game["importedRuntimeContext"] = json!({"runtimeRoot":root,"dataRoot":data_root,"winePath":state["settings"]["winePath"],"home":home});
        }
    }
    Ok(())
}
pub(crate) fn preview(path: &Path) -> io::Result<Value> {
    let mut game = inspect(path)?;
    previous_preferences(&mut game)?;
    Ok(game)
}
pub(crate) fn register(profile: &Path, path: &Path, market: Option<&str>) -> io::Result<Value> {
    if let Some(game) = crate::core_game_visibility::restore(profile, path)? { return Ok(game); }
    let mut game = preview(path)?;
    if let (Some(id), Some(market)) = (game["storeId"].as_str().map(str::to_owned), market) {
        if let Ok(rows) = crate::core_library::metadata(&[&id], market) {
            if let Some(metadata) = rows.first() {
                game["coverUrl"] = metadata["posterUrl"].clone();
                game["heroUrl"] = metadata["heroUrl"].clone();
            }
        }
    }
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = profile_directory(profile, owner)?;
    dir.try_lock()
        .map_err(|_| invalid("Finish the current operation before importing a game"))?;
    let mut state = read_state(&dir, owner)?;
    if state.get("games").is_none() {
        state["games"] = json!([]);
    }
    let games = state["games"]
        .as_array_mut()
        .filter(|a| a.len() <= 2048)
        .ok_or_else(|| invalid("Invalid saved library"))?;
    if let Some(old) = games.iter_mut().find(|row| row["id"] == game["id"]) {
        if old["path"] != game["path"] {
            return Err(invalid(
                "The saved game identity belongs to a different directory",
            ));
        }
        // Runtime/prefix identities and user choices are not replaced by a rescan.
        carry_preferences(old, &mut game);
        // An explicit preference in this native profile is not an Electron
        // credential migration. Retain it when reimporting this same game.
        if let Some(account)=crate::core_saved_accounts::license_account(&old["licenseAccount"]) {
            game["licenseAccount"]=account.into();
        }
        *old = game.clone();
    } else {
        if games.len() == 2048 {
            return Err(invalid(
                "The library already contains the maximum number of games",
            ));
        }
        games.push(game.clone());
    }
    save(&dir, &state)?;
    Ok(game)
}
/// An in-place update changes package metadata, not the saved game or preferences.
pub(crate) fn refresh_after_update(dir: &File, owner: u32, captured: &Value, fresh: &Value) -> io::Result<()> {
    let mut state = read_state(dir, owner)?;
    let saved = state["games"].as_array_mut().and_then(|rows| rows.iter_mut().find(|g| g["id"] == captured["id"]))
        .ok_or_else(|| invalid("The updated import is no longer registered"))?;
    if ["id","path","origin","importIdentity","storeId"].iter().any(|key| saved[*key] != fresh[*key]) { return Err(invalid("The updated import identity changed")); }
    for key in ["installedVersion","installState","installMessage","packageName"] { saved[key] = fresh[key].clone(); }
    saved["executable"] = fresh["executable"].clone();
    save(dir, &state)
}
/// An externally completed update may replace the version, but not the
/// registered directory, game identity or executable used for launch.
pub(crate) fn same_launch_identity(saved: &Value, actual: &Value) -> bool {
    if ["id","path","storeId","executable","packageName","importIdentity"].iter().any(|key|actual[*key]!=saved[*key]) {
        return false;
    }
    actual["installedVersion"] == saved["installedVersion"] || (
        saved["packageName"].as_str().is_some_and(|s|!s.is_empty())
        && saved["storeId"].as_str().is_some_and(crate::core_entitlements::product_id)
        && [saved,actual].iter().all(|row|row["installedVersion"].as_str().is_some_and(|s|crate::core_game_updates::version(s).is_some()))
    )
}
pub(crate) fn project(saved: &Value) -> Option<Value> {
    if saved["origin"] != "import" {
        return None;
    }
    let path = Path::new(saved["path"].as_str()?);
    let id = saved["id"].as_str()?;
    if path.as_os_str().len() > 4096
        || !path.is_absolute()
        || format!("{:x}", Sha256::digest(path.as_os_str().as_encoded_bytes()))[..16] != *id
    {
        return None;
    }
    let mut row = saved.clone();
    if crate::core_saved_accounts::license_account(&row["licenseAccount"]).is_none() {
        row.as_object_mut()?.remove("licenseAccount");
    }
    let owner = fs::metadata("/proc/self").ok()?.uid();
    let available = directory(path)
        .and_then(|dir| dir.metadata())
        .is_ok_and(|info| {
            info.uid() == owner
                && info.mode() & 0o022 == 0
                && Some(info.dev()) == saved["importIdentity"]["device"].as_u64()
                && Some(info.ino()) == saved["importIdentity"]["inode"].as_u64()
        });
    if available && fs::symlink_metadata(path.join(".nexus-update-incomplete-v1")).is_ok() {
        row["updateIncomplete"] = true.into();
        row["installState"] = "incomplete".into();
        row["installMessage"] =
            "An update was interrupted. Resume the update before playing.".into();
    }
    if available && saved["installState"]=="ready" && row["installState"]=="ready" {
        if let Ok(actual)=inspect(path) {
            if actual["installState"]=="ready" && same_launch_identity(saved,&actual) {
                row["installedVersion"]=actual["installedVersion"].clone();
            }
        }
    }
    if !available {
        row["installState"] = "missing".into();
        row["installMessage"] =
            "The registered game directory is not available. No files were moved or removed."
                .into();
    }
    Some(row)
}

#[cfg(test)]
mod executable_lookup_tests {
    use super::*;

    fn game_with_case_twins(manifest_executable: &str) -> tempfile::TempDir {
        let game = tempfile::tempdir().unwrap();
        let base = game.path();
        fs::create_dir_all(base.join("bin/Gaming.Desktop.x64/crashreporter")).unwrap();
        fs::create_dir_all(base.join("bin/gaming.desktop.x64")).unwrap();
        fs::write(base.join("bin/gaming.desktop.x64/game.exe"), b"inert game").unwrap();
        fs::write(base.join(".xodus-streaming.msixvc"), b"inert payload").unwrap();
        fs::write(
            base.join("MicrosoftGame.config"),
            format!(r#"<Game><ExecutableList><Executable Name="{manifest_executable}" TargetDeviceFamily="PC"/></ExecutableList></Game>"#),
        ).unwrap();
        game
    }

    #[test]
    fn case_colliding_package_tree_tries_folded_sibling_after_exact_dead_end() {
        let game = game_with_case_twins(r"bin\Gaming.Desktop.x64\game.exe");
        let report = inspect(game.path()).unwrap();
        assert_eq!(report["executable"], "bin/gaming.desktop.x64/game.exe");
        assert_eq!(report["installState"], "ready");
    }

    #[test]
    fn case_colliding_package_tree_prefers_complete_exact_case() {
        let game = game_with_case_twins(r"bin\Gaming.Desktop.x64\game.exe");
        fs::write(game.path().join("bin/Gaming.Desktop.x64/game.exe"), b"inert exact").unwrap();
        assert_eq!(inspect(game.path()).unwrap()["executable"], "bin/Gaming.Desktop.x64/game.exe");
    }

    #[test]
    fn case_colliding_package_tree_refuses_two_complete_fallbacks() {
        let game = game_with_case_twins(r"bin\GaMiNg.Desktop.x64\game.exe");
        fs::write(game.path().join("bin/Gaming.Desktop.x64/game.exe"), b"inert exact").unwrap();
        assert!(inspect(game.path()).is_err());
    }

    #[test]
    fn case_colliding_package_tree_does_not_ignore_unsafe_file_in_exact_branch() {
        let game = game_with_case_twins(r"bin\Gaming.Desktop.x64\game.exe");
        let outside = tempfile::NamedTempFile::new().unwrap();
        std::os::unix::fs::symlink(outside.path(), game.path().join("bin/Gaming.Desktop.x64/game.exe")).unwrap();
        assert!(inspect(game.path()).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_import_update_refreshes_version_but_not_game_or_prefix() {
        let temp=tempfile::tempdir().unwrap();let path=temp.path().canonicalize().unwrap();
        let manifest=|name:&str,version:&str|format!(r#"<Game><Identity Name="{name}" Version="{version}"/><StoreId>9AAAAAAAAAAA</StoreId><ExecutableList><Executable Name="game.exe" TargetDeviceFamily="PC"/></ExecutableList></Game>"#);
        let config=path.join("MicrosoftGame.config");
        fs::write(path.join("game.exe"),b"inert fixture").unwrap();
        fs::write(path.join(".xodus-streaming.msixvc"),b"payload").unwrap();
        fs::write(&config,manifest("Fixture.Game","10.2.200.0")).unwrap();
        let mut saved=inspect(&path).unwrap();assert_eq!(saved["installState"],"ready");
        saved["title"]="My game title".into();saved["runtime"]="CachyOS".into();
        saved["runtimePrefixIdentity"]=json!({"path":"/untouched/prefix"});
        fs::write(&config,manifest("Fixture.Game","10.3.0.0")).unwrap();
        let observed=project(&saved).unwrap();assert_eq!(observed["installedVersion"],"10.3.0.0");
        for k in ["title","runtime","runtimePrefixIdentity","importIdentity"] {assert_eq!(observed[k],saved[k]);}
        assert_eq!(crate::core_play::game_path(&path,&saved).unwrap().1,path);
        fs::write(&config,manifest("Fixture.OtherGame","10.3.0.0")).unwrap();
        assert!(crate::core_play::game_path(&path,&saved).is_err());
        fs::write(&config,manifest("Fixture.Game","10.3.0.0")).unwrap();
        fs::write(path.join(".nexus-update-incomplete-v1"),b"interrupted").unwrap();
        assert!(crate::core_play::game_path(&path,&saved).is_err());
        assert_eq!(project(&saved).unwrap()["installState"],"incomplete");
    }

    #[test]
    fn legacy_import_reuses_bound_storage_without_carrying_the_old_account() {
        let owned=tempfile::tempdir().unwrap();
        let old_data=owned.path().join("legacy-data");
        let old_runtime=old_data.join("runtimes");
        let new_runtime=owned.path().join("current/runtimes");
        let config=owned.path().join("config");
        fs::create_dir_all(config.join("xodus-nexus")).unwrap();
        let save=old_data.join("compatdata/fixture-game/pfx/drive_c/users/steamuser/Saved Games/slot.sav");
        fs::create_dir_all(save.parent().unwrap()).unwrap();
        fs::write(&save,b"save bytes to retain").unwrap();
        let path=owned.path().join("existing-game");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("existing.bin"),b"downloaded bytes").unwrap();
        let mut game=json!({"id":"fixture-game","path":path,"storeId":"9AAAAAAAAAAA","packageName":"Fixture.Publisher"});
        let mut previous=game.clone();
        previous["licenseAccount"]="legacy@example.invalid".into();
        previous["locale"]="cs-CZ".into();
        let state=json!({"settings":{"runtimeRoot":old_runtime},"games":[previous]});
        let previous_file=config.join("xodus-nexus/launcher-state.json");
        let snapshot=serde_json::to_vec(&state).unwrap();
        fs::write(&previous_file,&snapshot).unwrap();
        previous_preferences_at(&mut game,&config,Some(owned.path().into())).unwrap();
        assert!(game["licenseAccount"].is_null());
        assert_eq!(game["locale"],"cs-CZ");
        assert_eq!(crate::core_game_settings::prefix_root(&game,&new_runtime).unwrap(),old_data);
        assert_eq!(fs::read(&save).unwrap(),b"save bytes to retain");
        assert_eq!(fs::read(path.join("existing.bin")).unwrap(),b"downloaded bytes");
        assert_eq!(fs::read(&previous_file).unwrap(),snapshot);
        assert!(!new_runtime.exists());
    }
}
