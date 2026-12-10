//! Rust launcher Core for the isolated local Library and portable account.
//! It never opens the legacy profile or advertises unported methods.
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use nix::fcntl::OFlag;
use serde_json::{json, Value};

use crate::wire::{self, WireError};

const STATE_LIMIT: u64 = 4 * 1024 * 1024;
pub const MODE: &str = "rust-local-readonly";

pub fn profiles_root() -> PathBuf {
    crate::app_paths::profiles_root()
}

pub(crate) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn beneath(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

pub(crate) fn directory(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true)
        .custom_flags((OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(path)
}

pub(crate) fn descend(dir: File, relative: &Path, owner: Option<u32>) -> io::Result<File> {
    descend_with_mask(dir, relative, owner, 0o022)
}

/// A library, an explicitly selected game payload, or data generated inside
/// a verified private prefix may inherit umask 0002. This is not a policy for
/// account/profile data, receipts, trusted tools, or deletion.
pub(crate) const GAME_DATA_FORBIDDEN: u32 = 0o002;

pub(crate) fn owned_game_data(info: &std::fs::Metadata, owner: u32) -> bool {
    info.uid() == owner && info.mode() & GAME_DATA_FORBIDDEN == 0
}

pub(crate) fn descend_game_data(dir: File, relative: &Path, owner: u32) -> io::Result<File> {
    descend_with_mask(dir, relative, Some(owner), GAME_DATA_FORBIDDEN)
}

/// A group-writable game-data container is usable behind a non-searchable
/// user-owned ancestor, not merely because the final child is private. Walk
/// the absolute path without symlinks so a shared parent cannot replace it.
pub(crate) fn private_game_data(path: &Path, owner: u32) -> io::Result<File> {
    let bad = || invalid("The game data folder is outside a private user directory");
    let mut dir = directory(Path::new("/"))?;
    let mut confined = false;
    for (i, part) in path.strip_prefix("/").map_err(|_| bad())?.components().enumerate() {
        let Component::Normal(name) = part else { return Err(bad()); };
        if i >= 128 { return Err(bad()); }
        let next = directory(&beneath(&dir).join(name))?;
        if confined && crate::core_install_state::evidence::mount_id(&next)?
            != crate::core_install_state::evidence::mount_id(&dir)? {
            return Err(bad());
        }
        let info = next.metadata()?;
        let mode = info.mode();
        if info.uid() == owner {
            if mode & if confined { GAME_DATA_FORBIDDEN } else { 0o022 } != 0 {
                return Err(bad());
            }
            confined |= mode & 0o011 == 0;
        } else if info.uid() != 0 || (mode & 0o022 != 0 && mode & 0o1000 == 0) {
            return Err(bad());
        }
        dir = next;
    }
    if !confined || !owned_game_data(&dir.metadata()?, owner) { return Err(bad()); }
    Ok(dir)
}

/// Preserve old protected-container behavior, allowing group-write only
/// when the same opened inode is behind a verified private directory.
pub(crate) fn check_game_data_container(path: &Path, info: &std::fs::Metadata, owner: u32) -> io::Result<()> {
    if !info.is_dir() || !owned_game_data(info, owner) {
        return Err(invalid("The game data directory must belong to this user and must not be writable by everyone"));
    }
    if info.mode() & 0o020 != 0 {
        let anchored = private_game_data(path, owner)?.metadata()?;
        if (anchored.dev(), anchored.ino()) != (info.dev(), info.ino()) {
            return Err(invalid("The game data folder changed during verification"));
        }
    }
    Ok(())
}

fn descend_with_mask(mut dir: File, relative: &Path, owner: Option<u32>, forbidden: u32) -> io::Result<File> {
    for component in relative.components() {
        let Component::Normal(name) = component else { return Err(invalid("Unsafe profile path")); };
        dir = directory(&beneath(&dir).join(name))?;
        if let Some(owner) = owner {
            let info = dir.metadata()?;
            if info.uid() != owner || info.mode() & forbidden != 0 {
                return Err(if forbidden == GAME_DATA_FORBIDDEN {
                    invalid("The game folder must belong to this user and must not be writable by everyone")
                } else {
                    invalid("A protected launcher folder must belong to this user and must not be writable by the group or everyone")
                });
            }
        }
    }
    Ok(dir)
}

/// A bounded, unique case match for one Windows package filename. Do not use
/// for launcher-owned paths or names from an exact extraction checkpoint.
pub(crate) fn windows_package_entry(dir: &File, wanted: &str) -> io::Result<Option<String>> {
    Ok(windows_package_matches(dir, wanted, true, &mut 16_384)?.pop())
}

fn windows_package_matches(dir: &File, wanted: &str, unique: bool, entries_left: &mut usize) -> io::Result<Vec<String>> {
    let mut found = Vec::new();
    for (index, row) in std::fs::read_dir(beneath(dir))?.enumerate() {
        if index >= 16_384 || *entries_left == 0 {
            return Err(invalid("The selected directory has too many entries"));
        }
        *entries_left -= 1;
        let name = row?.file_name();
        if let Some(name) = name.to_str().filter(|name| name.eq_ignore_ascii_case(wanted)) {
            if unique && !found.is_empty() {
                return Err(invalid("The game contains ambiguous Windows filenames"));
            }
            found.push(name.to_owned());
        }
    }
    Ok(found)
}

fn open_folded_package_path<T>(dir: &File, parts: &[&str], owner: u32, unique: bool,
    entries_left: &mut usize, open: &impl Fn(&File, &str) -> io::Result<T>) -> io::Result<Option<(String, T)>> {
    let (wanted, rest) = parts.split_first().ok_or_else(|| invalid("Missing Windows package path"))?;
    let mut found = None;
    for name in windows_package_matches(dir, wanted, unique, entries_left)? {
        let candidate = if rest.is_empty() {
            open(dir, &name).map(|file| Some((name, file)))
        } else {
            descend_game_data(dir.try_clone()?, Path::new(&name), owner).and_then(|child| {
                open_folded_package_path(&child, rest, owner, unique, entries_left, open)
                    .map(|result| result.map(|(tail, file)| (format!("{name}/{tail}"), file)))
            })
        };
        match candidate {
            Ok(Some(_)) if found.is_some() => return Err(invalid("The game contains ambiguous Windows paths")),
            Ok(Some(result)) => found = Some(result),
            Ok(None) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
    }
    Ok(found)
}

/// Prefer the exact full path. Only an absent path can fall back to a unique
/// folded path; an unsafe file or directory is an error. When differently
/// cased declarations must corroborate each other, require a unique match at
/// every component so neither declaration can name a rival file.
pub(crate) fn open_windows_package_path<T>(root: &File, relative: &str, owner: u32,
    require_unique: bool, open: impl Fn(&File, &str) -> io::Result<T>) -> io::Result<(String, T)> {
    let parts: Vec<_> = relative.split(['/', '\\']).collect();
    if parts.len() > 128 || parts.iter().any(|part| part.is_empty() || matches!(*part, "." | "..") || part.bytes().any(|ch| ch < 32 || ch == b':')) {
        return Err(invalid("Unsafe Windows package path"));
    }
    if !require_unique {
        let (leaf, parents) = parts.split_last().ok_or_else(|| invalid("Missing Windows package path"))?;
        let parent: PathBuf = parents.iter().copied().collect();
        let exact = descend_game_data(root.try_clone()?, &parent, owner).and_then(|dir| open(&dir, leaf));
        match exact {
            Ok(file) => return Ok((parts.join("/"), file)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
    }
    open_folded_package_path(root, &parts, owner, require_unique, &mut 65_536, &open)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Windows package file is missing"))
}

pub(crate) fn profile_directory(profile: &Path, owner: u32) -> io::Result<File> {
    if crate::app_paths::APPIMAGE && !cfg!(test) {
        return crate::app_paths::open_profile(profile, owner, false);
    }
    let source = crate::app_paths::source_profile(profile)?;
    let private = crate::app_paths::source_private_root();
    let parent = descend(directory(Path::new("/"))?, private.strip_prefix("/").map_err(|_| invalid("Missing private root"))?, None)?;
    descend(parent, &Path::new(source.directory).join(source.suffix), Some(owner))
}

const SETUP_MARKER: &str = ".nexus-setup-v1";

fn setup_completed(dir: &File, owner: u32) -> io::Result<bool> {
    match descend(dir.try_clone()?, Path::new(SETUP_MARKER), Some(owner)) {
        Ok(marker) if marker.metadata()?.mode() & 0o077 == 0 => Ok(true),
        Ok(_) => Err(invalid("Unsafe setup marker permissions")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

// Only explicit user actions (finish setup or start sign-in) may materialize a
// fresh slot. Passive account and setup queries must keep using profile_directory.
pub(crate) fn ensure_profile_directory(profile: &Path, owner: u32) -> io::Result<File> {
    if crate::app_paths::APPIMAGE && !cfg!(test) {
        return crate::app_paths::open_profile(profile, owner, true);
    }
    use std::os::unix::fs::DirBuilderExt;
    let source = crate::app_paths::source_profile(profile)?;
    let mut parts = source.suffix.components();
    let (Some(Component::Normal(slot)), Some(Component::Normal(service)), None) = (parts.next(), parts.next(), parts.next()) else { return Err(invalid("Invalid setup profile")); };
    if service != "service" { return Err(invalid("Invalid setup profile")); }
    if source.existing_only { return profile_directory(profile, owner); }
    let private = crate::app_paths::source_private_root();
    let mut current = descend(directory(Path::new("/"))?, private.strip_prefix("/").unwrap(), None)?;
    for leaf in [std::ffi::OsStr::new(source.directory), slot, service] {
        let parent = current.metadata()?;
        if parent.uid() != owner || parent.mode() & 0o022 != 0 { return Err(invalid("Unsafe setup directory")); }
        match std::fs::DirBuilder::new().mode(0o700).create(beneath(&current).join(leaf)) {
            Ok(()) => current.sync_all()?, Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (), Err(e) => return Err(e),
        }
        current = descend(current, Path::new(leaf), Some(owner))?;
    }
    Ok(current)
}

// Completing the wizard is not implied by starting sign-in.
fn finish_setup(profile:&Path,choice:Option<&str>)->io::Result<Value> {
    use std::os::unix::fs::DirBuilderExt;
    let owner=std::fs::metadata("/proc/self")?.uid();
    let folder=choice.map(|raw|crate::core_game_libraries::check_setup_folder(profile,raw,owner)).transpose()?;
    let current=ensure_profile_directory(profile,owner)?;
    current.try_lock().map_err(|_|io::Error::new(io::ErrorKind::WouldBlock,"Finish the active launcher operation before saving setup"))?;
    let (_,library_setup)=crate::core_game_libraries::projection_with_setup(profile,Some(&current),owner)?;
    let complete=setup_completed(&current,owner)? || library_setup || read_state(&current,owner)?["settings"]["firstRunCompleted"]==true;
    if let Some(folder)=folder {
        if complete {return Err(invalid("Setup is already complete. Change the default in Settings."));}
        crate::core_game_libraries::finish_setup(profile,&current,owner,folder)?;
    } else if !complete {
        // Preserve the original zero-argument contract for existing clients.
        std::fs::DirBuilder::new().mode(0o700).create(beneath(&current).join(SETUP_MARKER))?;
        current.sync_all()?;
    }
    crate::core_game_libraries::projection(profile,Some(&current),owner)
}

pub(crate) fn read_state(profile_dir: &File, owner: u32) -> io::Result<Value> {
    let path=beneath(profile_dir).join("launcher-state.json");
    read_state_current(owner,||OpenOptions::new().read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(&path))
}

fn read_state_current(owner:u32,mut open:impl FnMut()->io::Result<File>)->io::Result<Value> {
    for attempt in 0..3 {
        let state=match open() {
            Ok(file)=>file,
            Err(error) if attempt==0 && error.kind()==io::ErrorKind::NotFound=>return Ok(json!({})),
            Err(error)=>return Err(error),
        };
        let info=state.metadata()?;
        if !info.is_file() || info.uid()!=owner || info.mode()&0o022!=0 || info.nlink()>1 || info.len()>STATE_LIMIT {
            return Err(invalid("Unsafe Rust Core state file"));
        }
        // A concurrent atomic state publication may unlink the name between
        // open and fstat. Retry only that case, never accept a hardlink.
        if info.nlink()==0 {continue;}
        let mut bytes=Vec::new();
        state.take(STATE_LIMIT+1).read_to_end(&mut bytes)?;
        if bytes.len() as u64>STATE_LIMIT {return Err(invalid("Rust Core state exceeds its limit"));}
        let value:Value=serde_json::from_slice(&bytes).map_err(|_|invalid("Invalid Rust Core state JSON"))?;
        if !value.is_object() {return Err(invalid("Invalid Rust Core state object"));}
        return Ok(value);
    }
    Err(io::Error::new(io::ErrorKind::WouldBlock,"The launcher state changed while it was being read. Try again."))
}

#[test]
fn state_reader_reopens_an_unlinked_atomic_predecessor_but_refuses_hardlinks() {
    let fixture=tempfile::tempdir().unwrap();
    let file=fixture.path().join("launcher-state.json");
    let owner=std::fs::metadata("/proc/self").unwrap().uid();
    std::fs::write(&file,b"{\"old\":true}").unwrap();
    let mut predecessor=Some(File::open(&file).unwrap());
    let replacement=fixture.path().join("next");
    std::fs::write(&replacement,b"{\"new\":true}").unwrap();
    std::fs::rename(replacement,&file).unwrap();
    assert_eq!(read_state_current(owner,||predecessor.take().map(Ok).unwrap_or_else(||File::open(&file))).unwrap(),json!({"new":true}));
    std::fs::hard_link(&file,fixture.path().join("alias")).unwrap();
    assert!(read_state_current(owner,||File::open(&file)).is_err());
}

pub(crate) fn snapshot(profile: &Path) -> io::Result<Value> { snapshot_view(profile, false) }
pub(crate) fn snapshot_including_hidden(profile: &Path) -> io::Result<Value> { snapshot_view(profile, true) }
fn snapshot_view(profile: &Path, include_hidden: bool) -> io::Result<Value> {
    let owner = std::fs::metadata("/proc/self")?.uid();
    let (state, directory) = match profile_directory(profile, owner) {
        Ok(dir) => (read_state(&dir, owner)?, Some(dir)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (json!({}), None),
        Err(e) => return Err(e),
    };
    let mut games = Vec::new();
    let mut ids = HashSet::new();
    if let (Some(rows), Some(dir)) = (state.get("games"), directory.as_ref()) {
        let rows = rows.as_array().filter(|rows| rows.len() <= 2048).ok_or_else(|| invalid("Invalid local Library"))?;
        for row in rows {
            let Some(id) = row.get("id").and_then(Value::as_str).filter(|id| !id.is_empty() && id.len() <= 128
                && !id.starts_with('-') && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')) else { continue };
            if !ids.insert(id.to_owned()) { return Err(invalid("Duplicate saved game ID")); }
            let Some(title) = row.get("title").and_then(Value::as_str).filter(|title| !title.trim().is_empty()
                && title.len() <= 512 && !title.chars().any(char::is_control)) else { continue };
            let Some(path) = row.get("path").and_then(Value::as_str) else { continue };
            if row["origin"]=="import"{if let Some(game)=crate::core_import::project(row){games.push(game);}continue;}
            let Some(relative) = Path::new(path).strip_prefix(profile).ok().filter(|p| p.components().count() >= 2
                && p.starts_with("Games")) else { continue };
            if descend(dir.try_clone()?, relative, Some(owner)).is_err() { continue; }
            let status = match row.get("installState").and_then(Value::as_str) {
                Some("ready") => "ready",
                Some("incomplete") => "incomplete",
                _ => "imported",
            };
            games.push(json!({"id": id, "title": title, "path": path, "installState": status}));
        }
    }
    let mut downloads = Vec::new();
    if let Some(dir) = &directory {
        let (installed, recorded) = crate::core_install_state::projection(profile, dir, owner)?;
        for game in installed {
            if !ids.insert(game["id"].as_str().unwrap_or_default().to_owned()) { return Err(invalid("Duplicate saved game ID")); }
            games.push(game);
        }
        downloads = recorded;
        downloads.extend(crate::core_install_queue::installed_update::projection(dir, owner)?);
        for row in crate::core_import_content::projection(profile,dir,&games)?{if downloads.iter().any(|old|old["id"]==row["id"]){return Err(invalid("Duplicate content task identity"));}downloads.push(row);}
    }
    crate::core_queue_history::filter(directory.as_ref(),owner,&mut downloads,include_hidden);
    for game in &mut games{crate::core_game_settings::project(game,&state);}
    let needs_managed_default=games.is_empty() || games.iter().any(crate::core_runtime::requires_managed_import);
    if !include_hidden { crate::core_game_visibility::filter(directory.as_ref(), owner, &mut games); }
    let settings = state.get("settings").unwrap_or(&Value::Null);
    let configured_runtime=settings["runtimeRoot"].as_str().filter(|p|p.len()<=4096&&Path::new(p).is_absolute()&&!p.chars().any(char::is_control));
    // A clean profile or one with a managed import can install into the default
    // even before it exists. Leave explicit roots and legacy imports alone.
    let default_runtime=if settings["runtimeRoot"].is_null() {
        crate::app_paths::existing_default_runtime(owner).or_else(|| needs_managed_default.then(crate::app_paths::default_runtime_path).flatten())
    } else {None};
    let ui_preferences = crate::core_settings::ui::view(directory.as_ref(), owner);
    let language = ui_preferences.get("interfaceLanguage").or_else(|| settings.get("interfaceLanguage")).and_then(Value::as_str)
        .filter(|value| value.len() <= 32 && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')).unwrap_or("system");
    let market = crate::core_market::configured(directory.as_ref(), owner, settings)?;
    let limit = crate::core_download_limit::configured(directory.as_ref(), owner, settings);
    let (libraries,library_setup)=crate::core_game_libraries::projection_with_setup(profile,directory.as_ref(),owner)?;
    let install_root=crate::core_game_libraries::default_path(&libraries).ok_or_else(||invalid("Default library is unavailable"))?;
    let completed=library_setup || settings["firstRunCompleted"]==true
        || directory.as_ref().map(|d|setup_completed(d,owner)).transpose()?.unwrap_or(false);
    Ok(json!({
        "settings": { "firstRunCompleted":completed, "installRoot":install_root,
             "interfaceLanguage": language, "market": market, "closeToTray":ui_preferences.get("closeToTray").or_else(|| settings.get("closeToTray")).and_then(Value::as_bool).unwrap_or(false),
             (crate::core_settings::ui::SCALE):ui_preferences.get(crate::core_settings::ui::SCALE).and_then(Value::as_i64).and_then(crate::core_settings::ui::scale).unwrap_or_default(),
            (crate::core_settings::AUTO_STEAM):settings[crate::core_settings::AUTO_STEAM].as_bool().unwrap_or(false),
            "parallelDownloads":crate::core_settings::parallel_downloads(settings),
            (crate::core_settings::AUTO_GAME_UPDATES):crate::core_settings::auto_game_updates(settings),
             (crate::game_tools::DUAL_SENSE):settings[crate::game_tools::DUAL_SENSE].as_bool().unwrap_or(false),
             (crate::game_tools::DUAL_SHOCK_4):settings[crate::game_tools::DUAL_SHOCK_4].as_bool().unwrap_or(false),
             "verboseLogs":settings["verboseLogs"].as_bool().unwrap_or(false),
             "shaderCacheLimitGiB":crate::shader_cache::configured(directory.as_ref(),owner,settings).gib(),
            "multiAccountEnabled":settings[crate::core_saved_accounts::KEY].as_bool().unwrap_or(false),
            "downloadLimitMiB":limit.as_ref().ok().copied(),
            "runtimeRoot":configured_runtime.or_else(||default_runtime.as_deref().and_then(Path::to_str)),
             "defaultRuntimeRoot":default_runtime,
            "libraryFilters": library_filters::load(directory.as_ref(), owner) },
        "games": games, "downloads": downloads,
        "saveImportOfferDismissed": state["saveImportOfferDismissed"] == true,
        "editableSettings":crate::core_settings::KEYS,
        "downloadBandwidthRecordInvalid":limit.is_err(),
        "gameLibraries":libraries,
        "credentialStore": {
            "provider":"portable", "signIn":if crate::core_login::available(profile) {"available"} else {"unavailable"},
            "transport":"installed-browser", "browser":crate::core_login_browser::projection(profile),
            "reason":if crate::core_login::available(profile) {Value::Null}
                else if !crate::core_login::backend_available() {Value::from("AUTH_BACKEND_UNAVAILABLE")}
                else if crate::core_login_browser::choice(profile).is_none() {Value::from("AUTH_BROWSER_NOT_SELECTED")}
                else {Value::from("AUTH_BROWSER_UNAVAILABLE")}
        },
        "auth": {"stored":null,"running":false,"note":"Checking the launcher’s local encrypted account profile."},
    }))
}

type RpcError = (&'static str, &'static str, bool);
struct AchievementRead {
    operation:String,
    game:String,
    cancel:std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl AchievementRead {
    fn cancel(&self){self.cancel.store(true,std::sync::atomic::Ordering::Release);}
}
/// An output-pipe failure can unwind before input EOF is dispatched. Cancel
/// that read before any slower owned game/download destructor runs.
#[derive(Default)]
struct AchievementExit(std::sync::Weak<std::sync::atomic::AtomicBool>);
impl Drop for AchievementExit {
    fn drop(&mut self){if let Some(cancel)=self.0.upgrade(){cancel.store(true,std::sync::atomic::Ordering::Release);}}
}
type ReadJob=(String,String,Option<String>,std::thread::JoinHandle<io::Result<Value>>,Option<AchievementRead>);
struct ReadJobs(Vec<ReadJob>);
impl ReadJobs {
    fn cancel_achievements(&self) {
        for (_,_,_,_,scope) in &self.0 {if let Some(scope)=scope {scope.cancel();}}
    }
}
impl std::ops::Deref for ReadJobs{type Target=Vec<ReadJob>;fn deref(&self)->&Self::Target{&self.0}}
impl std::ops::DerefMut for ReadJobs{fn deref_mut(&mut self)->&mut Self::Target{&mut self.0}}
impl Drop for ReadJobs{
    fn drop(&mut self){
        // SDK readers own subprocesses. Settle their existing deadlines before
        // this Core exits; public HTTP-only workers cannot orphan a helper.
        self.cancel_achievements();
        for (_,_,owner,job,_) in self.0.drain(..){if owner.is_some(){let _=job.join();}}
    }
}

#[path = "core_library_filters.rs"]
mod library_filters;

#[path = "core_install_preview.rs"]
mod install_preview;
#[path="core_read_jobs.rs"]
mod read_jobs;
pub(crate) use read_jobs::LIBRARY_PROFILE_BUSY;
pub(crate) use read_jobs::ProfileScope as StoreReadScope;
#[path = "core_game_removal.rs"]
pub(crate) mod game_removal;
#[path="core_game_probe.rs"]
mod game_probe;
pub(crate) use game_removal::{forward_trash_home, PREVIEW as GAME_REMOVAL_PREVIEW, DELETE as GAME_DELETE_FILES};
fn cleanup_game_shortcuts(profile:&Path,game:&str) {
    let dirs=["desktop","applications"].into_iter().filter_map(|kind|crate::game_shortcuts::destination(kind).ok()).collect::<Vec<_>>();
    if let Ok(shortcuts)=crate::game_shortcuts::Shortcuts::installed(profile) {
        if let Err(error)=shortcuts.remove_owned_game(game,&dirs) {eprintln!("[nexus] Could not clean up owned game shortcuts: {error}");}
    }
}

fn access_error(error: crate::core_entitlements::VerifyError) -> RpcError {
    use crate::core_entitlements::VerifyError::*;
    match error {
        NotSignedIn => ("NOT_SIGNED_IN", "Sign in before checking Store access.", false),
        MarketRequired => ("MARKET_REQUIRED", "Select a Store market before checking account licenses.", false),
        ProfileBusy | Unavailable => ("LIBRARY_UNAVAILABLE", "Microsoft account licenses could not be verified.", true),
    }
}

// Private Core stdin permits one bounded reviewed-text request above control size.
// Every other operation retains the original 256 KiB declared-frame limit.
fn read_launcher_request<R:Read>(input:&mut R)->Result<Value,WireError>{
 let(value,declared)=wire::read_frame_sized(input,wire::STREAM_LIMIT)?;
 if declared>wire::CONTROL_LIMIT{
  let report=value.as_object().is_some_and(|o|o.len()==6)&&value["kind"]=="request"&&value["window"]=="main"&&value["method"]=="save-diagnostic-report"&&value["id"].as_str().is_some_and(|s|!s.is_empty()&&s.len()<=80)&&value["args"].as_array().is_some_and(|a|a.len()==3&&a[0].as_str().is_some_and(|s|s.len()==36&&s.bytes().all(|c|c.is_ascii_hexdigit()||c==b'-'))&&a[1].as_str().is_some_and(crate::platform::chooser::valid_path)&&a[2].as_str().is_some_and(crate::core_diagnostics::valid_report_content));
  if !report{return Err(WireError::TooLarge{limit:wire::CONTROL_LIMIT,declared});}
 }
 Ok(value)
}
fn automatic_save_import_preview(args: &[Value], already_checked: bool) -> io::Result<()> {
    if already_checked || !matches!(args, [Value::Bool(true)]) {
        return Err(invalid("Invalid saved-data discovery request."));
    }
    Ok(())
}

fn auto_steam_install<'a>(snapshot:&Value,notice:&'a Value)->Option<(&'a str,&'a str)> {
    if snapshot["settings"][crate::core_settings::AUTO_STEAM]!=true || notice["kind"]!="install" {return None;}
    let id=notice["id"].as_str().filter(|s|crate::game_shortcuts::valid_id(s))?;
    if !snapshot["games"].as_array()?.iter().any(|g|g["id"]==id&&g["installState"]=="ready"&&g["path"].is_string()){return None;}
    Some((id,notice["title"].as_str().filter(|s|!s.trim().is_empty()&&s.len()<=1024&&!s.chars().any(char::is_control))?))
}

fn auto_steam_event(seq:u64,title:&str,confirmed:bool)->Value {
    json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":crate::core_steam::AUTO_EVENT,"data":{"title":title,"confirmed":confirmed}})
}

// Only the matching owned transfer may be interrupted by this Quit. A stale
// confirmation cannot bypass the warning for a different active worker.
fn shutdown_consent<'a>(main:bool,args:Option<&[Value]>,active:Option<&'a str>)->Result<(),Option<&'a str>> {
    let confirmed=match args.filter(|_|main) {
        Some([])=>None,
        Some([Value::String(id)]) if !id.is_empty() && id.len()<=128 && id.bytes().all(|c|c.is_ascii_alphanumeric()||matches!(c,b'-'|b'_'))=>Some(id.as_str()),
        _=>return Err(None),
    };
    if let Some(active)=active.filter(|id|Some(*id)!=confirmed){return Err(Some(active));}
    Ok(())
}

pub fn serve(profile: &Path) -> Result<(), Box<dyn std::error::Error>> {
    crate::app_paths::admit_profile(profile)?;
    crate::core_managed_backend::initialize(profile);
    if crate::core_game_libraries::upgrade_legacy(profile).is_err() {
        eprintln!("[nexus] Legacy game-library markers could not be saved");
    }
    let mut data = snapshot(profile)?;
    if data["settings"]["defaultRuntimeRoot"].is_string() {
        if crate::app_paths::ensure_default_runtime(std::fs::metadata("/proc/self")?.uid()).is_err() {
            eprintln!("[nexus] Default runtime directory could not be opened safely");
        }
    }
    data[crate::core_game_content::INSTALL_ACTIVE] = false.into();
    // The hash-pinned SDK has both the startup option and live control protocol.
    let bandwidth_available = std::fs::metadata("/proc/self").ok().is_some_and(|m| {
        use std::os::unix::fs::MetadataExt;
        crate::core_account::cli(m.uid()).is_ok()
    });
    data["downloadBandwidth"] = json!({"available":bandwidth_available});
    let mut backend_first = None;
    if crate::core_managed_backend::needs_first_install() {
        match crate::core_managed_backend::FirstInstall::start(profile) {
            Ok(task) => {backend_first=Some(task);data["backendBootstrap"]="installing".into();}
            Err(_) => data["backendBootstrap"]="failed".into(),
        }
    }
    match crate::core_managed_backend::versions() {
        Ok(Some((version,_))) => {data["nativeBackendVersion"]=version.into();data["nativeBackendManaged"]=true.into();},
        Ok(None) if !crate::app_paths::APPIMAGE => data["nativeBackendVersion"]=crate::core_account::bundled_version().into(),
        Ok(None) if backend_first.is_some() => (),
        _=>data["nativeBackendUnavailable"]=true.into(),
    }
    let mut library_jobs = read_jobs::LibraryJobs::new(crate::core_library::Library::default());
    let mut install_previews=install_preview::RecentPreviews::default();
    let mut observed_preview:Option<(String,install_preview::ObservedPreview)>=None;
    let mut profiles=crate::core_profile::Profiles::default();
    let mut social=crate::core_social::Social::default();
    let mut party=crate::core_party::Party::default();
    let party_supported=(bandwidth_available || crate::app_paths::APPIMAGE) && crate::core_party_media::built();
    if party_supported {data["partyVoice"]=party.view();}
    let mut game_updates:Option<crate::core_game_updates::Check>=None;
    let mut game_updates_owner:Option<String>=None;
    let mut auto_game_updates=crate::core_auto_game_updates::Attempts::default();
    let mut update_preview=crate::core_game_update_plan::Service::default();
    let mut catalog_jobs=ReadJobs(Vec::new());
    let mut removal_preview: Option<(String, bool, std::thread::JoinHandle<io::Result<Value>>)> = None;
    let mut offline_check:Option<crate::core_offline_status::Check>=None;
    let mut offline_confirmation=crate::core_offline_status::Confirmation::default();
    let mut offline_accounts=crate::core_offline_lifecycle::AccountChanges::default();
    let mut offline_reconnect=crate::core_offline_lifecycle::Reconnect::default();
    let connectivity=std::sync::Arc::new(crate::core_connectivity::Monitor::default());
    data["connectivity"]=json!({"state":"unknown"});
    let mut runtime_probe:Option<(String,bool,std::thread::JoinHandle<Value>)>=None;
    let journal=crate::core_diagnostics::Journal::default();
    let mut reports=crate::core_diagnostics::Reports::default();
    let mut diagnostic_save:Option<(String,crate::core_diagnostics::Saving)>=None;
    let mut steam=crate::core_steam::Service::default();
    let mut auto_steam_queue=std::collections::VecDeque::<(String,String)>::new();
    let mut auto_steam_title=None::<String>;
    let mut components=crate::core_components::Planner::default();
    let mut runtime_import=crate::core_runtime_import::Service::default();
    use crate::core_save_import::{self as save_data, APPLY as SAVE_APPLY, PREVIEW as SAVE_PREVIEW, DISMISS as SAVE_DISMISS, CANCEL as SAVE_CANCEL};
    let mut save_import = save_data::Service::default();
    let mut save_import_checked = false;
    let mut content=crate::core_game_content::Service::default();
    data["componentUpdates"]=json!({"running":false});
    data["componentRestartRequired"]=crate::core_launcher_release::staged(profile).into();
    let mut seq = 0u64;
    let runtime = crate::core_play::Runtime::configured();
    let mut play: Option<crate::core_play::Session> = None;
    let mut pending_game_invite: Option<(String, String)> = None;
    let mut launching:Option<(String,String,crate::core_launch::Preparing)>=None;
    let mut closing_after_launch:Option<String>=None;
    data["portablePlay"] = true.into();
    data["cloudSaveWarningAcknowledged"]=false.into();
    let mut install: Option<crate::core_install_queue::Queue> = None;
    let mut download_notices:Option<crate::download_notices::Owned>=None;
    let mut waiting=crate::core_install_queue::waiting::Waiting::restore(profile);
    waiting.project(data["downloads"].as_array_mut().ok_or_else(||invalid("Invalid install queue"))?);
    data["waitingInstallQueueUnavailable"]=waiting.unavailable().into();
    let mut vc: Option<crate::core_vc_runtime::Operation> = None;
    let mut vc_probe=game_probe::GameProbe::default();
    let mut readiness_probe=game_probe::GameProbe::default();
    let mut published_install_task:Option<String>=None;
    let mut login: Option<crate::core_login::Login> = None;
    let mut cancel_download: Option<(String, std::sync::mpsc::Receiver<bool>, Option<(String,String)>)> = None;
    let mut shutdown_after_install: Option<String> = None;
    let mut paused_handoff: Option<crate::core_install_queue::PausedHandoff> = None;
    let mut attempted_handoff: Option<(String, String)> = None;
    let mut parked_update: Option<String> = None;
    let (tx, rx) = std::sync::mpsc::sync_channel(8);
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let message = read_launcher_request(&mut input);
            let ended = message.is_err();
            if tx.send(message).is_err() || ended { break; }
        }
    });
    let mut achievement_on_exit=AchievementExit::default();
    let records=journal.clone();
    let mut output = io::stdout().lock();
    let mut send = |value: Value| -> Result<(), Box<dyn std::error::Error>> {
        records.observe(&value);
        output.write_all(&wire::encode_frame(&value, wire::STREAM_LIMIT)?)?;
        output.flush()?;
        Ok(())
    };
    let mut methods = vec!["get-snapshot",crate::domain::wire::FINISH_LOCAL_SETUP,crate::domain::wire::SET_STORE_MARKET,crate::domain::wire::SET_LIBRARY_FILTERS,crate::domain::wire::CREDENTIAL_PROVIDER_STATUS,"account-refresh","account-library","store-access","install-plan",
        "start-install","update-installed-game","install-game-content","pause-download","resume-download","cancel-download","remove-download","clear-finished-downloads","shutdown",
        "add-game-library","set-default-game-library","remove-game-library","update-settings","import-game","inspect-game","inspect-runtime-root","preview-game-runtime","runtime-families","update-game","game-locales","game-folder","download-folder","create-game-shortcut",crate::domain::wire::ACKNOWLEDGE_CLOUD_WARNING,"remove-game"];
    methods.extend([GAME_REMOVAL_PREVIEW,GAME_DELETE_FILES,game_removal::DOWNLOAD_OPTIONS]);
    methods.push(crate::core_runtime_import::rollback::REVIEW);
    methods.extend(crate::core_diagnostics::METHODS.iter().copied());
    methods.extend(crate::core_steam::METHODS.iter().copied());
    methods.extend(crate::core_components::METHODS.iter().copied());
    methods.extend(crate::core_runtime_import::METHODS.iter().copied());
    methods.extend([SAVE_PREVIEW, SAVE_APPLY, SAVE_DISMISS, SAVE_CANCEL]);
    methods.extend(crate::core_game_content::METHODS.iter().copied());
    methods.extend(crate::core_catalog::METHODS.iter().copied());
    methods.extend([crate::core_offline_status::READ,crate::core_offline_status::SET]);
    methods.extend(crate::core_xbox::METHODS.iter().copied());
    methods.extend(crate::core_social::METHODS.iter().copied());
    if party_supported {methods.extend(crate::core_party::METHODS.iter().copied());}
    methods.extend([crate::core_game_invite::SEND,crate::core_game_invite::ACCEPT,crate::core_game_invite::CHOOSE,crate::core_game_invite::CANCEL]);
    methods.extend(["check-game-updates","stop-game-update-check","game-update-preview"]);
    methods.extend([crate::domain::wire::SAVE_FOLDER,crate::domain::wire::RUNTIME_FOLDER,crate::domain::wire::BACKEND_FOLDER,crate::domain::wire::SET_SIGNIN_BROWSER,crate::core_logout::METHOD,crate::core_saved_accounts::READ,crate::core_saved_accounts::USE,crate::core_saved_accounts::FORGET]);
    data["savedPlayersSupported"]=crate::core_saved_players::available(profile).into();
    methods.extend(crate::core_saved_players::METHODS.iter().copied());
    if crate::core_login::can_offer() { methods.extend(["login", "cancel-login"]); }
    methods.extend(["game-runtime-readiness","game-launch-options","install-game-vc-runtime","launch-game","cancel-game"]);
    send(json!({"v":wire::VERSION,"kind":"ready","protocol":wire::PROTOCOL,
        "sourceCommit":wire::EXPECTED_SOURCE_COMMIT,"profile":profile,"mode":MODE,
        "implementedMethods":methods,"events":["snapshot",crate::download_notices::EVENT,crate::core_steam::AUTO_EVENT]}))?;
    loop {
        if let Some(result)=backend_first.as_mut().and_then(|task|task.poll()) {
            backend_first=None;
            match result {
                Ok(()) => {
                    data["backendBootstrap"]="ready".into();
                    data["savedPlayersSupported"]=crate::core_saved_players::available(profile).into();
                    data["credentialStore"]=snapshot(profile)?["credentialStore"].clone();
                    data["downloadBandwidth"]=json!({"available":true});
                    components.refresh_review_compatibility();
                    data["runtimeReleaseReviews"]=components.reviews();
                    if let Ok(Some((version,_)))=crate::core_managed_backend::versions() {
                        data["nativeBackendVersion"]=version.into();data["nativeBackendManaged"]=true.into();
                    }
                }
                Err(error) => {
                    let state=if error.kind()==io::ErrorKind::NotFound {"no-release"}else{"failed"};
                    data["backendBootstrap"]=state.into();
                    data["nativeBackendUnavailable"]=true.into();
                    eprintln!("[nexus] Backend first-install did not complete: {state}");
                }
            }
            seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
        }
        if party_supported {
            if shutdown_after_install.is_some() || closing_after_launch.is_some() {party.leave_for_quit();}
            party.poll(&data["auth"]);
            let view=party.view();
            if data["partyVoice"]!=view {
                data["partyVoice"]=view;
                seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
            }
        }
        let reachability=connectivity.tick();
        let changed=data["connectivity"]["state"]!=reachability["state"];
        let online=reachability["state"]=="online";
        offline_reconnect.observe(online);
        data["connectivity"]=reachability;
        if changed {
            seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
        }
        if let Some(job)=&offline_check {
            if !job.current(&data["auth"]) || (job.background() && !online) {job.cancel();}
        }
        if offline_check.as_ref().is_some_and(|job|job.ready()) {
            let check=offline_check.take().unwrap();
            let changing=check.changing();
            let (request,result)=check.finish(&data["auth"]);
            if let Some(request)=request {
                match result {
                    Ok(mut result)=>{
                        if let Some(owner)=crate::core_offline_status::owner(&data["auth"]) {
                            let _=offline_confirmation.issue(owner,&mut result);
                        }
                        send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":true,"result":result}))?;
                    },
                    Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":false,"error":{
                        "code":if changing {"OFFLINE_CHANGE_UNCONFIRMED"} else {"OFFLINE_STATUS_UNAVAILABLE"},"message":error.to_string(),"retryable":!changing}}))?,
                }
            }
        }
        if let Some((request,result))=update_preview.poll(&data){match result{Ok(result)=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":true,"result":result}))?,Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":false,"error":{"code":"UPDATE_PREVIEW_UNAVAILABLE","message":error.to_string(),"retryable":true}}))?,}}
        let account=login.is_none().then(||crate::core_install_queue::waiting::Waiting::account(&data["auth"])).flatten();
        if let Some(result)=observed_preview.as_mut().and_then(|(_,job)|job.poll(profile,data["settings"]["market"].as_str().unwrap_or("neutral"),account,&mut install_previews,play.is_some())) {
            let (request,_)=observed_preview.take().unwrap();
            match result {
                Ok(result)=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":true,"result":result}))?,
                Err((code,message,retryable))=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":false,"error":{"code":code,"message":message,"retryable":retryable}}))?,
            }
        }
        let update_owner=crate::core_install_queue::waiting::Waiting::account(&data["auth"]).map(str::to_owned);
        if data["auth"]["running"]!=true && update_owner!=game_updates_owner {
            game_updates_owner=update_owner.clone();
            if !data["gameUpdates"].is_null() {
                data["gameUpdates"]=Value::Null;
                seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
            }
        }
        if let Some(active)=game_updates.as_ref(){
            if update_owner.as_deref()!=Some(active.owner.as_str())||(active.background&&!online){active.cancel();}
        }
        if game_updates.as_ref().is_some_and(|job|job.finished()){
            let mut job=game_updates.take().unwrap();let cancelled=job.settle(&mut data,update_owner.as_deref());
            seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
            send(json!({"v":wire::VERSION,"kind":"response","id":job.request,"ok":true,"result":{"cancelled":cancelled}}))?;
        }

        if let Some((request,result))=content.poll(){
            let result=result.and_then(|verified|{
                if login.is_some() || crate::core_install_queue::waiting::Waiting::account(&data["auth"])!=Some(verified.owner.as_str()) {
                    return Err(invalid("The account changed during content discovery. Refresh content."));
                }
                let configured = data["settings"]["market"].as_str().unwrap_or("neutral");
                if !verified.visible_in(profile, configured) {
                    return Err(invalid("The Store profile changed during add-on discovery"));
                }
                if let Some(active) = &install {
                    let row = active.row();
                    if data["games"].as_array().into_iter().flatten().any(|game|
                        game["id"] == verified.plan["gameId"] && crate::core_game_content::overlaps_transfer(game, &row)) {
                        return Err(io::Error::new(io::ErrorKind::WouldBlock,"Wait for this game's transfer before checking add-ons."));
                    }
                }
                if !verified.plan["expiresAtMs"].as_i64().is_some_and(|until|until>chrono::Utc::now().timestamp_millis()) {
                    return Err(invalid("Content license information expired. Refresh content."));
                }
                let plan=verified.plan.clone();content.remember(verified);Ok(plan)
            });
            match result{Ok(result)=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":true,"result":result}))?,Err(e)=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":false,"error":{"code":if e.kind()==io::ErrorKind::WouldBlock {crate::core_game_content::TRANSFER_BUSY}else{"GAME_CONTENT_UNAVAILABLE"},"message":e.to_string(),"retryable":true}}))?,}
        }
        if let Some(done)=library_jobs.poll() {
            let read_jobs::LibraryDone{id:request,epoch,market,result,profile:scope,account}=done;
            let invalid_scope = scope.as_ref().is_some_and(|scope| !scope.market_current(profile, &market));
            let outcome=(if epoch!=library_jobs.epoch() || login.is_some() || invalid_scope {
                if epoch == library_jobs.epoch() && invalid_scope { library_jobs.clear(); }
                Err(read_jobs::library_error(crate::core_library::Error::Expired))
            } else {
                result.map_err(read_jobs::library_error)
            }).and_then(|page| {
                if scope.is_some() && account.as_deref().is_some_and(|expected|
                    crate::core_install_queue::waiting::Waiting::account(&data["auth"]) == Some(expected)) {Ok(page)}
                else {library_jobs.clear();Err(read_jobs::library_error(crate::core_library::Error::Expired))}
            });
            match outcome {
                Ok(page)=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":true,"result":page}))?,
                Err((code,message,retryable))=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":false,"error":{"code":code,"message":message,"retryable":retryable}}))?,
            }
        }
        if let Some(read_jobs::LibraryDone { id, epoch, market, result, profile: scope, account }) = library_jobs.poll_access() {
            let invalid_scope = scope.as_ref().is_some_and(|scope| !scope.market_current(profile, &market));
            let outcome = if epoch != library_jobs.epoch() || login.is_some() || invalid_scope {
                Err(read_jobs::library_error(crate::core_library::Error::Expired))
            } else {
                result.map_err(read_jobs::library_error).and_then(|result| {
                    if scope.is_some()
                        && account.as_deref().is_some_and(|expected|
                            crate::core_install_queue::waiting::Waiting::account(&data["auth"]) == Some(expected))
                        && result["expiresAtMs"].as_i64().is_some_and(|until| until > chrono::Utc::now().timestamp_millis())
                    { Ok(result) } else { Err(read_jobs::library_error(crate::core_library::Error::Expired)) }
                })
            };
            match outcome {
                Ok(result)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?,
                Err((code,message,retryable))=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":code,"message":message,"retryable":retryable}}))?,
            }
        }
        if let Some((request,result))=save_import.poll(){
            match result {
                Ok(result)=>{
                    if result["imported"].is_number() {
                        let fresh=snapshot(profile)?;
                        data["games"]=fresh["games"].clone();
                        data["settings"]["runtimeRoot"]=fresh["settings"]["runtimeRoot"].clone();
                        data["settings"]["defaultRuntimeRoot"]=fresh["settings"]["defaultRuntimeRoot"].clone();
                        data["saveImportOfferDismissed"]=true.into();
                        seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                    }
                    send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":true,"result":result}))?;
                }
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":false,"error":{"code":"SAVE_IMPORT_UNAVAILABLE","message":error.to_string(),"retryable":true}}))?,
            }
        }
        if let Some((request,result))=runtime_import.poll(){
            if result["committed"]==true {
                components.clear_reviews();data["runtimeReleaseReviews"]=components.reviews();
                components.clear_batch_plan();data["componentUpdates"]=components.status(&data);
                if let Ok(root)=crate::core_runtime::configured_root(&data) {data["runtime"]=crate::core_runtime::families(&root);}
            }
            data["runtimeImport"]=runtime_import.view();
            seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
            send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":true,"result":result}))?;
        }
        if runtime_import.busy(){let view=runtime_import.view();if data["runtimeImport"]!=view{data["runtimeImport"]=view;seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;}}
        if let Some((request,result))=components.poll_batch() {
            if result.as_ref().is_ok_and(|report|report["restartRequired"]==true) {data["componentRestartRequired"]=true.into();}
            let fresh=snapshot(profile).unwrap_or(Value::Null);
            if let Ok(root)=crate::core_runtime::configured_root(&fresh) {data["runtime"]=crate::core_runtime::families(&root);}
            if result.as_ref().map_or(true,|report|report["items"].as_array().is_some_and(|rows|rows.iter().any(|r|r["committed"]==true))) {
                components.clear_reviews();
            }
            data["componentUpdates"]=components.status(&fresh);data["runtimeReleaseReviews"]=components.reviews();
            seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
            match result {
                Ok(result)=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":true,"result":result}))?,
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":false,"error":{"code":"COMPONENT_UPDATE_FAILED","message":error.to_string(),"retryable":false}}))?,
            }
        }
        if components.applying() {
            // Apply owns the captured Settings; only its phase changes until the worker reports.
            let status=components.status(&data);
            if status!=data["componentUpdates"] {
                data["componentUpdates"]=status;seq+=1;
                send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
            }
        }
        if components.ready(){
            let fresh=snapshot(profile).unwrap_or(Value::Null);
            if let Some((request,result))=components.poll(&fresh){
                data["componentUpdates"]=components.status(&fresh);data["runtimeReleaseReviews"]=components.reviews();seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                match result{Ok(result)=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":true,"result":result}))?,Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":false,"error":{"code":"COMPONENT_CHECK_FAILED","message":error.to_string(),"retryable":false}}))?,}
            }
        }
        if let Some((request,result))=steam.poll(){
            if request==crate::core_steam::AUTO_REQUEST && auto_steam_title.is_some(){
                let title=auto_steam_title.take().unwrap();
                seq+=1;
                send(auto_steam_event(seq,&title,result.is_ok()))?;
            }else{match result{
                Ok(result)=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":true,"result":result}))?,
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":false,"error":{"code":if error.kind()==io::ErrorKind::Interrupted{"STEAM_SHORTCUT_CANCELLED"}else{"STEAM_SHORTCUT_FAILED"},"message":error.to_string(),"retryable":false}}))?,
            }}
        }
        if data["settings"][crate::core_settings::AUTO_STEAM]!=true {auto_steam_queue.clear();}
        if steam.auto_ready() {
            if let Some((game,title))=auto_steam_queue.pop_front(){
                if steam.automatic(profile,&game).is_ok(){auto_steam_title=Some(title);}
                else{seq+=1;send(auto_steam_event(seq,&title,false))?;}
            }
        }
        if let Some(result)=diagnostic_save.as_mut().and_then(|(_,job)|job.poll()){
            let (request,_)=diagnostic_save.take().unwrap();
            match result{
                Ok(result)=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":true,"result":result}))?,
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":false,"error":{"code":"DIAGNOSTIC_SAVE_FAILED","message":error.to_string(),"retryable":false}}))?,
            }
        }
        let prepared_launch=launching.as_mut().and_then(|(_,_,job)|job.poll());
        if let Some((_,_,job))=&launching {
            if prepared_launch.is_none() && !job.cancelled() {
                let phase=job.prerequisite_phase();
                if data["gameOperation"]["phase"].as_str().unwrap_or("")!=phase {
                    data["gameOperation"]["phase"]=if phase.is_empty(){Value::Null}else{phase.into()};
                    seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                }
            }
            // Poll before draining the messages so a completed job cannot
            // hide a committed account change, even on failure or cancellation.
            while let Some(event)=job.account_event() {
                match event {
                    crate::core_launch::AccountEvent::Authorize(reply)=>{
                        let busy=install.is_some()||login.is_some()||vc.is_some()||offline_check.is_some()
                            ||offline_accounts.pending()||components.applying()||runtime_import.busy()||content.busy()
                            ||update_preview.busy()||game_updates.is_some()
                            ||data["downloads"].as_array().into_iter().flatten().any(|row|matches!(row["status"].as_str(),Some("queued"|"running"))
                                ||(row["status"]=="paused"&&row["waiting"]==true));
                        let permit=if job.cancelled(){Err(io::Error::new(io::ErrorKind::Interrupted,"Game launch cancelled"))}
                             else if party.busy(){Err(invalid("Leave Xbox Party before switching the game's Store account."))}
                            else if busy||!social.close_for_account_change(){Err(invalid("Finish the active account operation or installation before switching the game's Store account."))}
                            else {Ok(())};
                        let granted=permit.is_ok();
                        if reply.send(permit).is_ok()&&granted {
                            library_jobs.clear();content.invalidate_store();offline_confirmation.clear();
                            data["auth"]["running"]=true.into();
                            data["auth"]["action"]=crate::core_saved_accounts::READ.into();
                            seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                        }
                    }
                    crate::core_launch::AccountEvent::Observed(update)=>{
                        if let Some(mut auth)=update.auth {
                            offline_accounts.observe(&auth);
                            if let Some(status)=update.status {status.publish(&mut auth);}
                            data["auth"]=auth;
                            seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                        }
                    }
                }
            }
        }
        if let Some(result)=prepared_launch {
            let (request,game_id,job)=launching.take().unwrap();let cancelled=job.cancelled();
            if crate::core_game_settings::refresh_prefix_binding(profile,&mut data,&game_id).is_err(){eprintln!("[nexus] The saved Proton folder could not be refreshed");}
            if data["auth"]["action"]==crate::core_saved_accounts::READ {
                // Permission was granted, but the switch did not produce a
                // readback, e.g. cancellation before the SDK write.
                let auth=crate::core_account::status(profile).unwrap_or_else(|_|json!({"stored":null,"running":false}));
                offline_accounts.observe(&auth);data["auth"]=auth;
            }
            match result{
                Ok(mut session)=>{
                    session.request_id=Some(request.clone());
                    if !cancelled {session.inhibit_display();}
                    if !cancelled{match session.record_played(){Ok(at)=>{if let Some(game)=data["games"].as_array_mut().and_then(|games|games.iter_mut().find(|g|g["id"]==game_id)){game["lastPlayed"]=at.into();}},Err(_)=>eprintln!("[nexus] game started; local play history could not be saved")}}
                    play=Some(session);
                    if cancelled{
                        match play.as_mut().unwrap().stop(){
                            Ok(_)=>{let mut terminal=play.as_ref().unwrap().projection();terminal["status"]="cancelled".into();if data["gameOperation"]["cloudSaveWarning"]!=terminal["cloudSaveWarning"]{data["cloudSaveWarningAcknowledged"]=false.into();}data["gameOperation"]=terminal;play.take();}
                            Err(_)=>{data["gameOperation"]=play.as_ref().unwrap().projection();}
                        }
                        send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":false,"error":{"code":if play.is_some(){"GAME_STOP_FAILED"}else{"GAME_LAUNCH_CANCELLED"},"message":if play.is_some(){"The game has not stopped. Its captured session is still owned by this launcher."}else{"Game launch cancelled."},"retryable":false}}))?;
                    }else{data["gameOperation"]=play.as_ref().unwrap().projection();send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":true,"result":{"started":true,"languageWarning":play.as_ref().unwrap().language_warning()}}))?;}
                }
                Err(error)=>{
                    let consent=!cancelled && crate::core_battleye::needs_consent(&error);
                    let code=if cancelled{"GAME_LAUNCH_CANCELLED"}else if consent{crate::core_battleye::CONSENT_CODE}else{"GAME_LAUNCH_FAILED"};
                    data["gameOperation"]=if consent { Value::Null } else { json!({"requestId":request,"gameId":game_id,"kind":"launch","status":if cancelled{"cancelled"}else{"failed"},"message":error.to_string()}) };
                    send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":false,"error":{"code":code,"message":error.to_string(),"retryable":false}}))?;
                }
            }
            seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
            if let Some(request)=closing_after_launch.take(){
                if play.is_none(){
                    if data["gameOperation"]["cloudSaveWarning"].is_string()&&data["cloudSaveWarningAcknowledged"]!=true{send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":false,"error":{"code":"CLOUD_SAVE_WARNING","message":"Cloud upload completion was not confirmed. Review the warning before closing.","retryable":false}}))?;}
                    else if let Some(active)=install.as_ref(){active.drain();shutdown_after_install=Some(request);}
                    else if party.busy()||steam.busy()||components.busy()||runtime_import.busy()||content.busy()||diagnostic_save.is_some(){shutdown_after_install=Some(request);}
                    else{
                        // This close succeeds immediately. Give any pending
                        // Library page its terminal reply before the early
                        // return below; the normal loop polls are not reached.
                        for response in library_jobs.abandon_replies(){send(response)?;}
                        send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":true,"result":{"stopped":true}}))?;
                        return Ok(());
                    }
                }else{
                    send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":false,"error":{"code":"GAME_STOP_FAILED","message":"The game has not stopped. The launcher must remain open to retain its session.","retryable":true}}))?;
                }
            }
        }
        if let Some(result)=vc.as_mut().and_then(|job|job.poll()){
            let active=vc.take().unwrap();let mut terminal=active.projection();
            if crate::core_game_settings::refresh_prefix_binding(profile,&mut data,&active.game_id).is_err(){eprintln!("[nexus] The saved Proton folder could not be refreshed");}
            terminal["status"]=if result.is_ok(){"complete"}else if active.cancelled(){"cancelled"}else{"failed"}.into();
            terminal["phase"]=match &result{Ok(_)=>"Microsoft VC++ is ready. Press Play.".to_owned(),Err(error)=>error.to_string()}.into();
            if let Err(error)=&result{terminal["error"]=error.to_string().into();}
            data["gameOperation"]=terminal;seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
            match result{
                Ok(result)=>send(json!({"v":wire::VERSION,"kind":"response","id":active.request,"ok":true,"result":result}))?,
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":active.request,"ok":false,"error":{"code":if active.cancelled(){"VC_INSTALL_CANCELLED"}else{"VC_INSTALL_FAILED"},"message":error.to_string(),"retryable":false}}))?,
            }
        }
        if let Some(active)=&vc{let view=active.projection();if data["gameOperation"]!=view{data["gameOperation"]=view;seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;}}
        for probe in [&mut readiness_probe,&mut vc_probe] {
            if let Some((requests,result))=probe.poll() {
                for id in requests {send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?;}
            }
        }
        if runtime_probe.as_ref().is_some_and(|(_,_,job)|job.is_finished()){
            let (id,publish,job)=runtime_probe.take().unwrap();
            match job.join(){
                Ok(result)=>{
                    if publish{data["runtime"]=result.clone();seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;}
                    let reply=if publish{result["managedFamilies"].clone()}else{result};
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":reply}))?;
                },
                Err(_)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"RUNTIME_UNAVAILABLE","message":"The installed runtime could not be checked. No runtime or prefix was changed.","retryable":true}}))?,
            }
        }
        if let Some(event) = login.as_ref().and_then(crate::core_login::Login::poll) {
            match event {
                crate::core_login::Event::Note(note) => { data["auth"]["note"] = note.into(); }
                crate::core_login::Event::Finished { mut account, library:verified, result } => {
                    let active = login.take().unwrap();
                    account["running"] = false.into();
                    if let Some(verified) = verified { library_jobs.replace(verified); content.invalidate_store(); }
                    if let Err(note) = &result { account["note"] = (*note).into(); }
                    offline_accounts.observe(&account);
                    data["auth"] = account;
                    match result {
                        Ok(payload) => send(json!({"v":wire::VERSION,"kind":"response","id":active.id,"ok":true,"result":payload}))?,
                        Err(note) => send(json!({"v":wire::VERSION,"kind":"response","id":active.id,"ok":false,
                            "error":{"code":"SIGN_IN_INCOMPLETE","message":note,"retryable":true}}))?,
                    }
                }
                crate::core_login::Event::SignedOut{mut account,result}=>{
                    let active=login.take().unwrap();
                    account["running"]=false.into();
                    if let Err(error)=&result {account["note"]=error.to_string().into();}
                    offline_accounts.observe(&account);
                    data["auth"]=account;
                    match result {
                        Ok(())=>send(json!({"v":wire::VERSION,"kind":"response","id":active.id,"ok":true,"result":data["auth"]}))?,
                        Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":active.id,"ok":false,"error":{
                            "code":"SIGN_OUT_UNCONFIRMED","message":error.to_string(),"retryable":false}}))?,
                    }
                }
                crate::core_login::Event::SavedAccounts{mode,result}=>{
                    let active=login.take().unwrap();
                    data["auth"]["running"]=false.into();
                    if let Some(auth)=data["auth"].as_object_mut() {auth.remove("action");}
                    match result {
                        Ok(update)=>{
                            if let Some(auth)=update.auth {
                                if auth["username"]!=data["auth"]["username"] || auth["stored"]!=data["auth"]["stored"] {
                                    library_jobs.clear();content.invalidate_store();offline_confirmation.clear();
                                }
                                offline_accounts.observe(&auth);
                                data["auth"]=auth;
                            }
                            if let Some(status)=&update.status {status.publish(&mut data["auth"]);}
                            if let Some(settings)=update.settings {data["settings"]=settings;}
                            if let Some(error)=update.issue {
                                send(json!({"v":wire::VERSION,"kind":"response","id":active.id,"ok":false,"error":{
                                    "code":"SAVED_ACCOUNT_CHANGE_UNCONFIRMED","message":error.to_string(),"retryable":false}}))?;
                            } else {
                                let result=if mode==crate::core_saved_accounts::Mode::Read {update.status.map(|status|status.value()).unwrap_or(Value::Null)}
                                    else if mode.mutation() {data["auth"].clone()} else {data["settings"].clone()};
                                send(json!({"v":wire::VERSION,"kind":"response","id":active.id,"ok":true,"result":result}))?;
                            }
                        }
                        Err(error)=>{
                            data["auth"]["saved"]=json!([]);
                            data["auth"]["savedAccountsEnabled"]=Value::Null;
                            send(json!({"v":wire::VERSION,"kind":"response","id":active.id,"ok":false,"error":{
                                "code":"SAVED_ACCOUNTS_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?;
                        }
                    }
                }
                crate::core_login::Event::SavedPlayers(result)=>{
                    let active=login.take().unwrap();
                    data["auth"]["running"]=false.into();
                    if let Some(auth)=data["auth"].as_object_mut() {auth.remove("action");}
                    // The launcher never sees tokens. Keep Store-derived
                    // data unless a fresh observation actually changed Store.
                    let (status,error) = match result {
                        Ok(update)=>{
                            if let Some(mut auth)=update.auth {
                                if auth["username"]!=data["auth"]["username"] || auth["stored"]!=data["auth"]["stored"] {
                                    library_jobs.clear();content.invalidate_store();offline_confirmation.clear();
                                } else {
                                    for key in ["saved","savedAccountsEnabled"] {
                                        if let Some(value)=data["auth"].get(key) {auth[key]=value.clone();}
                                    }
                                }
                                offline_accounts.observe(&auth);
                                data["auth"]=auth;
                            }
                            (update.status,(!update.verified).then(||"The Xbox player change could not be verified. Refresh the list before trying again.".into()))
                        }
                        Err(error)=>(None,Some(error.to_string())),
                    };
                    data["auth"]["savedPlayers"]=status.clone().unwrap_or(Value::Null);
                    if let Some(message)=error {
                        send(json!({"v":wire::VERSION,"kind":"response","id":active.id,"ok":false,"error":{
                            "code":"SAVED_PLAYERS_UNAVAILABLE","message":message,"retryable":false}}))?;
                    } else {
                        send(json!({"v":wire::VERSION,"kind":"response","id":active.id,"ok":true,"result":status}))?;
                    }
                }
            }
            seq += 1;
            send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
        }
        while let Some(reply)=social.poll(){
            if let Some(operation) = reply.game_operation.as_deref() {
                if let Some(session) = play.as_ref() {
                    if reply.id == crate::core_social::GAME_INBOX {
                        session.apply_invite_inbox(operation, &reply.owner, reply.result.as_ref().ok(), &data["auth"]);
                    } else {
                        let xuid = reply.result.as_ref().ok().and_then(|value| value["xuid"].as_str());
                        session.apply_invite_identity(operation, &reply.owner, xuid, &data["auth"]);
                    }
                }
                continue;
            }
            if crate::core_xbox::account(&data["auth"]).as_deref()!=Some(reply.owner.as_str()){
                send(json!({"v":wire::VERSION,"kind":"response","id":reply.id,"ok":false,"error":{"code":"XBOX_ACCOUNT_CHANGED","message":if reply.sent && reply.relationship {"The Xbox account changed. The player action could not be confirmed."} else if reply.sent{"The Xbox account changed. Message delivery could not be confirmed; do not resend automatically."}else{"The Xbox account changed. Open Social again."},"retryable":false}}))?;
            }else{match reply.result{
                Ok(value)=>send(json!({"v":wire::VERSION,"kind":"response","id":reply.id,"ok":true,"result":value}))?,
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":reply.id,"ok":false,"error":{"code":if reply.sent && reply.relationship {"XBOX_RELATIONSHIP_UNCONFIRMED"} else if reply.sent{"MESSAGE_DELIVERY_UNCONFIRMED"}else{"XBOX_SOCIAL_UNAVAILABLE"},"message":error.to_string(),"retryable":!reply.sent}}))?,
            }}
        }
        if removal_preview.as_ref().is_some_and(|(_,_,job)|job.is_finished()) {
            let (id,download,job)=removal_preview.take().unwrap();
            let outcome=job.join().unwrap_or_else(|_|Err(invalid("The installation review failed")));
            match outcome {
                Ok(mut result) if download && data["downloads"].as_array().into_iter().flatten().any(|row|row["id"]==result["id"] && row["destination"]==result["path"] && row["kind"]=="install" && row["gameId"].is_null()
                    && matches!(row["status"].as_str(),Some("running"|"queued"|"paused")))=>{
                    let blocked=play.is_some()||launching.is_some()||cancel_download.is_some()||login.is_some()||vc.is_some()||components.applying()||runtime_import.busy();
                    if blocked||install.is_some()
                        ||!data["downloads"].as_array().into_iter().flatten().any(|row|row["id"]==result["id"]&&crate::core_queue_history::interrupted_base(row)) {
                        result["dismissReview"]=Value::Null;
                    }
                    if blocked||install.as_ref().is_some_and(|active|result["id"].as_str().is_none_or(|task|!active.owns(task))) {
                        result["review"]=Value::Null;
                        result["deleteBlocked"]="Finish the active operation before deleting this download.".into();
                    }
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?;
                },
                Ok(result) if !download && data["games"].as_array().into_iter().flatten().any(|row|row["id"]==result["id"] && row["path"]==result["path"])=>
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?,
                outcome=>{
                    let message=outcome.err().filter(|e|e.kind()==io::ErrorKind::InvalidData).map(|e|e.to_string())
                        .unwrap_or_else(||"The saved installation could not be reviewed or has changed.".into());
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":if download{"DOWNLOAD_REVIEW_UNAVAILABLE"}else{"GAME_REMOVAL_PREVIEW_UNAVAILABLE"},"message":message,"retryable":true}}))?;
                }
            }
        }
        for index in (0..catalog_jobs.len()).rev(){
            if let Some(scope)=&catalog_jobs[index].4 {
                if !online || shutdown_after_install.is_some() || closing_after_launch.is_some()
                    || !play.as_mut().is_some_and(|session|session.achievement_title(&scope.operation,&scope.game,&data["auth"]).is_some()){
                    scope.cancel();
                }
            }
            if !catalog_jobs[index].3.is_finished(){continue;}
            let (id,market,owner,job,scope)=catalog_jobs.swap_remove(index);
            let outcome=job.join().unwrap_or_else(|_|Err(invalid("Store request failed")));
            if let Some(scope)=scope {
                match outcome {
                    Ok(mut result) if !scope.cancel.load(std::sync::atomic::Ordering::Acquire)=>{
                        result["operationId"]=scope.operation.into();
                        send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?;
                    }
                    _=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"ACHIEVEMENTS_UNAVAILABLE","message":"Could not verify achievements for the active game.","retryable":true}}))?,
                }
                continue;
            }
            let current=crate::core_entitlements::effective_market(data["settings"]["market"].as_str().unwrap_or("neutral"));
            if owner.is_some()&&crate::core_xbox::account(&data["auth"])!=owner{
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"XBOX_ACCOUNT_CHANGED","message":"The Xbox account changed. Open the game again.","retryable":true}}))?;
            }else if current.as_deref()!=Some(market.as_str()){
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"STORE_REGION_CHANGED","message":"The Store region changed. Retry in the current region.","retryable":true}}))?;
            }else{match outcome{
                Ok(value)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":value}))?,
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"CATALOG_UNAVAILABLE","message":error.to_string(),"retryable":error.kind()!=io::ErrorKind::InvalidInput}}))?,
            }}
        }
        if data["auth"]["running"]!=true && profiles.poll(profile,&mut data["auth"]){
            if party_supported {party.poll(&data["auth"]);data["partyVoice"]=party.view();}
            seq+=1;
            send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
        }
        if let Some(active) = install.as_ref() {
            let finished = active.finished();
            let row = active.row();
            let mut completed=Vec::new();
            if !finished && row["kind"]=="content" && published_install_task.as_deref()!=row["id"].as_str() {
                let fresh=snapshot(profile)?;data["games"]=fresh["games"].clone();data["downloads"]=fresh["downloads"].clone();
            }
            published_install_task=row["id"].as_str().map(str::to_owned);
            if finished {
                if row["kind"] == "update" && row["status"] == "completed" {
                    if let (Some(game), Some(updates)) = (row["gameId"].as_str(), data["gameUpdates"].as_object_mut()) { updates.remove(game); }
                }
                drop(install.take());
                data[crate::core_game_content::INSTALL_ACTIVE] = false.into();
                waiting.finish_worker(Some(&row));
                if let Some(handoff) = paused_handoff.take() {
                    if row["parkedForUpdate"] == true {
                        if handoff.kept(profile,&row) { parked_update = Some(handoff.update); }
                        else { waiting.hold_after_failed_handoff(); }
                    }
                }
                attempted_handoff = None;
                data["waitingInstallQueueUnavailable"]=waiting.unavailable().into();
                published_install_task=None;
                let fresh = snapshot(profile)?;
                data["games"] = fresh["games"].clone();
                data["downloads"] = fresh["downloads"].clone();
                if let (Some(owned),Some(rows))=(download_notices.take(),fresh["downloads"].as_array()) {
                    completed=owned.finish(rows,&row);
                }
            }
            let rows = data["downloads"].as_array_mut().ok_or_else(|| invalid("Invalid install queue"))?;
            // Do not publish a terminal queue row before joining its worker
            // and refreshing the persisted game and queue together.
            let terminal = matches!(row["status"].as_str(), Some("completed" | "cancelled" | "failed"));
            waiting.project(rows);
            let followups_changed = !finished && crate::core_install_queue::project_bundle_followups(rows, &row);
            let changed = if !finished && terminal { false }
            else if let Some(existing) = rows.iter_mut().find(|existing| existing["id"] == row["id"]) {
                if finished && existing["preTransferHistory"]==true {
                    if row["error"].is_string() {existing["error"]=row["error"].clone();}
                    true
                } else if finished && (existing["recovered"] == true || existing["status"] == "completed") {
                    if row["status"] == "failed" { existing["error"] = row["error"].clone(); }
                    true
                } else if *existing == row { false } else { *existing = row; true }
            } else { rows.push(row); true };
            if finished || changed || followups_changed {
                seq += 1;
                send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
            }
            for notice in completed {
                if let Some((game,title))=auto_steam_install(&data,&notice){
                    if auto_steam_queue.len()<64 && !auto_steam_queue.iter().any(|(id,_)|id==game){
                        auto_steam_queue.push_back((game.into(),title.into()));
                    }else if auto_steam_queue.len()>=64{seq+=1;send(auto_steam_event(seq,title,false))?;}
                }
                seq+=1;
                send(crate::download_notices::event(seq,notice))?;
            }
        }
        if let Some((id, reply, delete)) = cancel_download.as_ref().filter(|(_,_,delete)|delete.is_none()||install.is_none()) {
            match reply.try_recv() {
                Ok(true) => {
                    let outcome=if let Some((task,stamp))=delete {
                        game_removal::delete_download(profile,task,stamp).map(|()|false)
                    } else {Ok(true)};
                    match outcome {
                        Ok(kept)=>{
                            if let Some((task,_))=delete {
                                if let Some(rows)=data["downloads"].as_array_mut(){rows.retain(|row|row["id"]!=*task);waiting.project(rows);}
                                seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                            }
                            send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":{"cancelled":true,"keptFiles":kept}}))?;
                        }
                        Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"DOWNLOAD_DELETE_FAILED","message":format!("The download stopped, but file deletion did not finish: {error}"),"retryable":false}}))?,
                    }
                    cancel_download.take();
                }
                Ok(false) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"INSTALL_CONTROL_UNAVAILABLE","message":"The transfer could not be cancelled now. No files were deleted.","retryable":true}}))?;
                    cancel_download.take();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => (),
            }
        }
        if play.is_none() && !save_import.mutating() && !party.busy() && !update_preview.busy() && game_updates.is_none() && install.is_none() && login.is_none() && vc.is_none() && diagnostic_save.is_none() && !steam.busy() && !components.busy() && !runtime_import.busy() && !content.busy() && offline_check.is_none() {
            if let Some(id) = shutdown_after_install.take() {
                for response in library_jobs.abandon_replies(){send(response)?;}
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,
                    "result":{"stopping":true,"pending":[],"saved":true}}))?;
                return Ok(());
            }
        }
        if let Some(session) = play.as_mut() {
            session.check_invite_owner(&data["auth"]);
            if let Some((operation, player)) = session.invite_identity_query() {
                if social.resolve_game_invite_identity(profile, operation, player).is_err() {
                    session.apply_invite_identity(operation, player, None, &data["auth"]);
                }
            }
            if let Some((operation, player)) = session.invite_inbox_query() {
                if social.read_game_invite_inbox(profile, operation, player).is_err() {
                    session.apply_invite_inbox(operation, player, None, &data["auth"]);
                }
            }
            if let Some(exit) = session.poll()? {
                social.close_game_invite_inbox();
                let terminal=session.terminal_projection(exit);if data["gameOperation"]["cloudSaveWarning"]!=terminal["cloudSaveWarning"]{data["cloudSaveWarningAcknowledged"]=false.into();}data["gameOperation"]=terminal;
                play.take();
                seq += 1;
                send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
            }
        }
        if let Some((_, operation)) = pending_game_invite.as_ref() {
            use crate::core_play::InviteOutcomeState;
            let outcome = match play.as_ref().filter(|session| session.operation_id() == Some(operation))
                .map_or(InviteOutcomeState::Closed, |session| session.game_invite_outcome()) {
                InviteOutcomeState::Closed => Some(crate::core_game_invite::Outcome::Unconfirmed),
                InviteOutcomeState::Finished(result) => Some(result),
                InviteOutcomeState::Waiting => None,
            };
            if let Some(outcome) = outcome {
                let (request, _) = pending_game_invite.take().unwrap();
                send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":true,"result":{"outcome":outcome.name()}}))?;
            }
        }
        if let Some(session)=play.as_ref(){
            let view=session.projection();if data["gameOperation"]!=view{
                if data["gameOperation"]["cloudSaveWarning"]!=view["cloudSaveWarning"]{data["cloudSaveWarningAcknowledged"]=false.into();}
                data["gameOperation"]=view;seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
            }
        }
        install_previews.retain_scope(crate::core_install_queue::waiting::Waiting::account(&data["auth"]),data["settings"]["market"].as_str().unwrap_or("neutral"));
        let stopping_signal=crate::process_signals::take_close_request();
        let queue_available = !stopping_signal && !save_import.mutating() && shutdown_after_install.is_none() && closing_after_launch.is_none() && cancel_download.is_none()
            && login.is_none() && launching.is_none() && vc.is_none() && !components.applying() && !runtime_import.busy()
            && !content.blocks_transfer_start() && runtime_probe.is_none() && !vc_probe.busy() && offline_check.is_none()
            && !offline_accounts.pending() && !update_preview.busy() && game_updates.is_none();
        if paused_handoff.is_none() && install.as_ref().is_some_and(|active| !active.paused_for_handoff()) {
            attempted_handoff = None;
        }
        if queue_available && play.is_none() && paused_handoff.is_none() {
            if let Some(active) = &install {
                let configured = data["settings"]["market"].as_str().unwrap_or("neutral");
                if let Some((id,target)) = waiting.paused_update_head(active,configured,&data["auth"]) {
                    let pair = (active.id.clone(),id.to_owned());
                    if attempted_handoff.as_ref() != Some(&pair) {
                        attempted_handoff = Some(pair);
                        if let Some(market) = crate::core_entitlements::effective_market(configured) {
                            paused_handoff = active.park_for_update(profile,id,target,&market);
                        }
                    }
                }
            }
        }
        if queue_available && install.is_none() {
            let configured=data["settings"]["market"].as_str().unwrap_or("neutral");
            let auto_queued=parked_update.is_none() && play.is_none() && !steam.busy()
                && crate::core_auto_game_updates::idle(&data,online,!waiting.has_ready_work())
                && update_owner.as_ref().is_some_and(|account|crate::core_auto_game_updates::schedule(profile,&data,
                    crate::core_auto_game_updates::Ready{configured,account,rows:data["downloads"].as_array().map(Vec::as_slice).unwrap_or(&[])},
                    &mut waiting,&mut auto_game_updates,chrono::Utc::now()));
            let (next, changed)=match (play.as_ref(), parked_update.as_deref()) {
                (None,Some(id))=>{
                    let result=waiting.pump_parked(profile,configured,&data["auth"],id);
                    parked_update=None;
                    result
                }
                (Some(_),Some(_))=>(None,false),
                (None,None)=>waiting.pump(profile,configured,&data["auth"]),
                (Some(session),None)=>session.transfer_lease(&data["auth"]).map_or((None,false),|transfer|
                    waiting.pump_during_play(profile,configured,&data["auth"],&data["games"],&session.id,transfer)),
            };
            if changed || auto_queued {
                let rows=data["downloads"].as_array_mut().ok_or_else(||invalid("Invalid install queue"))?;
                waiting.refresh_checkpoints(profile,rows)?;
                if let Some(active)=next {
                    download_notices=Some(crate::download_notices::Owned::capture(&active.id,rows));
                    rows.retain(|row|row["id"]!=active.id);
                    rows.push(active.row());install=Some(active);
                }
                waiting.project(rows);
                data["waitingInstallQueueUnavailable"]=waiting.unavailable().into();
                data[crate::core_game_content::INSTALL_ACTIVE] = install.is_some().into();
                seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
            }
        }
        if !stopping_signal && !save_import.mutating() && shutdown_after_install.is_none() && closing_after_launch.is_none() && login.is_none() {
            offline_accounts.settle(profile);
            let idle=offline_check.is_none() && !offline_accounts.pending() && play.is_none() && launching.is_none()
                && install.is_none() && vc.is_none() && !steam.busy() && !components.applying() && !runtime_import.busy()
                && !content.busy() && !update_preview.busy() && game_updates.is_none();
            if let Some(owner)=offline_reconnect.take(idle,&data["auth"]) {
                offline_check=crate::core_offline_status::Check::start(profile,None,owner).ok();
            }
        }
        let incoming=if stopping_signal {Err(std::sync::mpsc::RecvTimeoutError::Disconnected)}else{rx.recv_timeout(std::time::Duration::from_millis(120))};
        let request = match incoming {
            Ok(Ok(request)) => request,
            Ok(Err(WireError::Closed)) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                drop(observed_preview.take());
                catalog_jobs.cancel_achievements();
                if party.busy(){party.abandon(&data["auth"]);}
                if let Some((_,_,job))=launching.take(){job.cancel();if let Ok(session)=job.finish(){play=Some(session);}}
                if let Some(mut session)=play.take(){let _=session.stop();while matches!(session.poll(),Ok(None)){std::thread::sleep(std::time::Duration::from_millis(100));}}
                if let Some(active)=install.take(){active.settle_after_host_exit();}
                return Ok(());
            },
            Ok(Err(error)) => return Err(Box::new(error)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
        };
        let Some(id) = request.get("id").and_then(Value::as_str).filter(|value| !value.is_empty() && value.len() <= 80) else {
            return Err(invalid("Invalid Rust Core request ID").into());
        };
        let method = request.get("method").and_then(Value::as_str);
        let main_request = request.get("kind").and_then(Value::as_str) == Some("request")
            && request.get("window").and_then(Value::as_str) == Some("main");
        let args = request.get("args").and_then(Value::as_array);
        if main_request {if let Some(method)=method{journal.begin(id,method,&methods);}}
        if shutdown_after_install.is_some()||closing_after_launch.is_some() {
            send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{
                "code":"SHUTTING_DOWN","message":"Waiting for the current installation to settle.","retryable":false}}))?;
            continue;
        }
        let shutdown_request=method==Some("shutdown");
        if shutdown_request {
            match shutdown_consent(main_request,args.map(Vec::as_slice),install.as_ref().map(|job|job.id.as_str())) {
                Ok(())=>(),
                Err(Some(active))=>{
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{
                        "code":"ACTIVE_DOWNLOAD_CONFIRMATION","message":"A download is still in progress.","downloadId":active,"retryable":false}}))?;
                    continue;
                }
                Err(None)=>{
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{
                        "code":"BAD_ARGUMENTS","message":"Invalid launcher shutdown request.","retryable":false}}))?;
                    continue;
                }
            }
        }
        if launching.is_some() && data["auth"]["action"]==crate::core_saved_accounts::READ
            && !matches!(method,Some("get-snapshot"|"shutdown"|"cancel-game")) {
            send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{
                "code":"PROFILE_BUSY","message":"Wait for the game's Store account to be checked.","retryable":true}}))?;
            continue;
        }
        if login.as_ref().is_some_and(|op|op.local_account_job()) {
            if shutdown_request {
                shutdown_after_install=Some(id.to_owned());
                continue;
            }
            if method!=Some("get-snapshot") {
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{
                    "code":"PROFILE_BUSY","message":"Wait for the account operation to finish.","retryable":true}}))?;
                continue;
            }
        }
        if save_import.mutating() && !matches!(method, Some("get-snapshot" | SAVE_CANCEL)) {
            if shutdown_request {
                save_import.cancel(); shutdown_after_install=Some(id.to_owned());
            } else {
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"PROFILE_BUSY","message":"Wait for the saved-data import to finish.","retryable":true}}))?;
            }
            continue;
        }
        if let Some(operation @ (SAVE_PREVIEW | SAVE_APPLY | SAVE_DISMISS | SAVE_CANCEL))=method {
            let outcome=(||->io::Result<Option<Value>>{
                let values=args.filter(|_|main_request).ok_or_else(||invalid("Invalid saved-data request."))?;
                if operation==SAVE_CANCEL && values.is_empty() && save_import.mutating() {
                    save_import.cancel(); return Ok(Some(json!({"cancelling":true})));
                }
                if data["settings"]["firstRunCompleted"]!=true || login.is_some() {
                    return Err(invalid("Complete first-time setup before importing saved data."));
                }
                if data["saveImportOfferDismissed"]==true {
                    return Err(invalid("The saved-data offer has already been resolved."));
                }
                if operation==SAVE_PREVIEW {
                    // Discovery is read-only, so initial offline probes may overlap it.
                    automatic_save_import_preview(values,save_import_checked)?;
                    save_import.start(profile,id,operation,values)?;
                    save_import_checked=true;
                    return Ok(None);
                }
                if operation==SAVE_DISMISS && values.is_empty() && save_import.reviewed.is_some() {
                    let result=save_data::dismiss(profile)?;
                    save_import.reviewed=None;
                    data["saveImportOfferDismissed"]=true.into();return Ok(Some(result));
                }
                if operation!=SAVE_APPLY{return Err(invalid("Invalid saved-data request."));}
                if play.is_some()||launching.is_some()||install.is_some()||vc.is_some()||components.applying()||runtime_import.busy()
                    ||content.busy()||steam.busy()||offline_check.is_some()||offline_accounts.pending()||runtime_probe.is_some()||vc_probe.busy()||update_preview.busy()||game_updates.is_some()||cancel_download.is_some() {
                    return Err(invalid("Finish the active game or launcher operation before importing saved data."));
                }
                save_import.start(profile,id,operation,values)?;Ok(None)
            })();
            match outcome {
                Ok(Some(result))=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?,
                Ok(None)=>(),
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"SAVE_IMPORT_UNAVAILABLE","message":error.to_string(),"retryable":true}}))?,
            }
            continue;
        }
        if let Some(method)=method.filter(|m|party_supported && crate::core_party::METHODS.contains(m)) {
            let args=args.filter(|_|main_request).map(Vec::as_slice);
            let can_start=login.is_none() && launching.is_none() && !offline_accounts.pending();
            match party.request(profile,&data["auth"],method,args,can_start) {
                Ok(())=>{
                    data["partyVoice"]=party.view();
                    seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":{"queued":true}}))?;
                }
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,
                    "error":{"code":"XBOX_PARTY_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,
            }
            continue;
        }
        if method==Some(crate::core_logout::METHOD) {
            let result=(||->Result<(),RpcError> {
                let (mode,expected)=args.filter(|_|main_request).and_then(|a|crate::core_logout::Mode::request(a))
                    .ok_or(("BAD_ARGUMENTS","Confirm sign-out for the displayed active accounts.",false))?;
                let current=crate::core_logout::Roles::observed(&data["auth"]).filter(|r|r.active())
                    .ok_or(("SIGN_OUT_UNAVAILABLE","Refresh the active accounts before signing out.",false))?;
                if current!=expected {return Err(("ACCOUNT_CHANGED","The active account changed. Refresh its status before signing out.",false));}
                if party.busy(){return Err(("PROFILE_BUSY","Leave Xbox Party before signing out.",true));}
                if login.is_some()||play.is_some()||launching.is_some()||install.is_some()||cancel_download.is_some()
                    ||vc.is_some()||offline_check.is_some()||offline_accounts.pending()||components.applying()
                    ||runtime_import.busy()||steam.busy()||content.busy()||update_preview.busy()||game_updates.is_some()
                    ||!social.close_for_account_change() {
                    return Err(("PROFILE_BUSY","Finish the active launcher operation before signing out.",true));
                }
                login=Some(crate::core_login::Login::sign_out(profile,id,mode,expected)
                    .map_err(|_|("SIGN_OUT_UNAVAILABLE","Sign-out could not be started.",false))?);
                if mode==crate::core_logout::Mode::Device {
                    library_jobs.clear();
                    content.invalidate_store();
                    offline_confirmation.clear();
                }
                data["auth"]["running"]=true.into();
                data["auth"]["action"]=crate::core_logout::METHOD.into();
                data["auth"]["note"]=if mode==crate::core_logout::Mode::Player {
                    "Signing out the Xbox player…"
                } else {"Signing out of Microsoft…"}.into();
                Ok(())
            })();
            match result {
                Ok(())=>{seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;},
                Err((code,message,retryable))=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":code,"message":message,"retryable":retryable}}))?,
            }
            continue;
        }
        if matches!(method,Some(crate::core_saved_players::READ|crate::core_saved_players::ENABLE|crate::core_saved_players::USE|crate::core_saved_players::FORGET)) {
            let result=(||->Result<(),RpcError>{
                use crate::core_saved_players::{self as saved,Mode};
                let bad=("BAD_ARGUMENTS","Invalid saved Xbox player request.",false);
                if data["savedPlayersSupported"]!=true {return Err(("SAVED_PLAYERS_UNAVAILABLE","This backend does not support saved Xbox players.",false));}
                let args=args.filter(|_|main_request).ok_or(bad)?;
                let (mode,target,scope)=match (method,args.as_slice()) {
                    (Some(saved::READ),[]) => (Mode::Read,None,None),
                    (Some(saved::ENABLE),[scope]) => (Mode::Enable,None,Some(saved::valid_scope(scope).ok_or(bad)?)),
                    (Some(saved::USE|saved::FORGET),[target,scope]) => (
                        if method==Some(saved::USE){Mode::Use}else{Mode::Forget},
                        Some(crate::core_saved_accounts::license_account(target).ok_or(bad)?),Some(saved::valid_scope(scope).ok_or(bad)?)),
                    _=>return Err(bad),
                };
                if data["settings"]["firstRunCompleted"]!=true {return Err(("SETUP_REQUIRED","Finish launcher setup before managing Xbox players.",false));}
                if login.is_some()||install.is_some()||play.is_some()||launching.is_some()||vc.is_some()||offline_check.is_some()
                    ||offline_accounts.pending()||components.applying()||runtime_import.busy()||content.busy()||update_preview.busy()||game_updates.is_some() {
                    return Err(("PROFILE_BUSY","Finish the active launcher operation before managing Xbox players.",true));
                }
                let expected=crate::core_logout::Roles::observed(&data["auth"]).ok_or(("ACCOUNT_UNAVAILABLE","Refresh account status before managing Xbox players.",false))?;
                if let Some(scope)=scope {
                    let status=&data["auth"]["savedPlayers"];
                    if status["scope"].as_str()!=Some(scope)||!saved::allows(mode,status,target) {
                        return Err(("SAVED_PLAYER_NOT_AVAILABLE","Review the current saved Xbox players in Settings.",false));
                    }
                    if mode==Mode::Use && (party.busy()||!social.close_for_account_change()) {
                        return Err(("PROFILE_BUSY","Leave Xbox Party and finish the active social operation first.",true));
                    }
                }
                login=Some(crate::core_login::Login::saved_players(profile,id,mode,expected,target.map(str::to_owned),scope.map(str::to_owned))
                    .map_err(|_|("SAVED_PLAYERS_UNAVAILABLE","The saved Xbox player operation could not be started.",false))?);
                data["auth"]["running"]=true.into();
                data["auth"]["action"]=saved::READ.into();
                Ok(())
            })();
            match result {
                Ok(())=>{seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;},
                Err((code,message,retryable))=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":code,"message":message,"retryable":retryable}}))?,
            }
            continue;
        }
        if matches!(method,Some(crate::core_saved_accounts::READ|crate::core_saved_accounts::USE|crate::core_saved_accounts::FORGET)) || (method==Some("update-settings")
            && args.and_then(|a|a.first()).is_some_and(|value|value.get(crate::core_saved_accounts::KEY).is_some())) {
            let result=(||->Result<(),RpcError>{
                use crate::core_saved_accounts::{self as saved,Mode};
                let bad=("BAD_ARGUMENTS","Invalid saved account management request.",false);
                let a=args.filter(|_|main_request).ok_or(bad)?;
                let (mode,target,scope)=match method {
                    Some(saved::USE|saved::FORGET)=>{
                        let [target,store,player]=a.as_slice() else {return Err(bad);};
                        let target=saved::name(target).ok_or(bad)?;
                        let scope=crate::core_logout::Roles::scope(&[store.clone(),player.clone()]).ok_or(bad)?;
                        (if method==Some(saved::USE){Mode::Use}else{Mode::Forget},Some(target),Some(scope))
                    }
                    Some(saved::READ) if a.is_empty()=>(Mode::Read,None,None),
                    Some("update-settings")=>{
                        let [patch]=a.as_slice() else {return Err(bad);};
                        if patch.as_object().is_none_or(|p|p.len()!=1) {return Err(bad);}
                        let mode=match patch[saved::KEY].as_bool() {Some(true)=>Mode::Show,Some(false)=>Mode::Hide,None=>return Err(bad)};
                        (mode,None,None)
                    }
                    _=>return Err(bad),
                };
                if data["settings"]["firstRunCompleted"]!=true {return Err(("SETUP_REQUIRED","Finish launcher setup before managing saved accounts.",false));}
                if party.busy(){return Err(("PROFILE_BUSY","Leave Xbox Party before managing saved accounts.",true));}
                let expected=crate::core_logout::Roles::observed(&data["auth"]);
                if mode!=Mode::Hide && expected.is_none() {return Err(("ACCOUNT_UNAVAILABLE","Refresh account status before managing saved accounts.",false));}
                if login.is_some()||install.is_some()||play.is_some()||launching.is_some()||vc.is_some()||offline_check.is_some()
                    ||components.applying()||runtime_import.busy()||content.busy()||update_preview.busy()||game_updates.is_some() {
                    return Err(("PROFILE_BUSY","Finish the active launcher operation before managing saved accounts.",true));
                }
                let reset_store=if let (Some(name),Some(scope))=(target,scope.as_ref()) {
                    if expected.as_ref()!=Some(scope) {return Err(("ACCOUNT_CHANGED","The active accounts changed. Refresh the list.",false));}
                    if data["settings"][saved::KEY]!=true || data["auth"]["savedAccountsEnabled"]!=true
                        || !data["auth"]["saved"].as_array().is_some_and(|list|list.iter().any(|row|row.as_str()==Some(name))) {
                        return Err(("SAVED_ACCOUNT_NOT_AVAILABLE","Choose a confirmed saved account in Settings.",false));
                    }
                    if offline_accounts.pending() || !social.close_for_account_change() {
                        return Err(("PROFILE_BUSY","Finish the active account operation first.",true));
                    }
                    mode.retires(scope,name)
                } else {false};
                login=Some(crate::core_login::Login::saved_accounts(profile,id,mode,expected,target.map(str::to_owned))
                    .map_err(|_|("SAVED_ACCOUNTS_UNAVAILABLE","The saved account operation could not be started.",false))?);
                if reset_store {library_jobs.clear();content.invalidate_store();offline_confirmation.clear();}
                data["auth"]["running"]=true.into();
                data["auth"]["action"]=saved::READ.into();
                Ok(())
            })();
            match result {
                Ok(())=>{seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;},
                Err((code,message,retryable))=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":code,"message":message,"retryable":retryable}}))?,
            }
            continue;
        }
        if method==Some("update-settings") && args.and_then(|a|a.first()).is_some_and(|value|value.get(crate::shader_cache::KEY).is_some()) {
            let saved=(||->io::Result<crate::shader_cache::Limit>{
                let patch=args.filter(|a|main_request&&a.len()==1).and_then(|a|a[0].as_object()).filter(|p|p.len()==1)
                    .ok_or_else(||invalid("Save the shader cache limit separately from other settings."))?;
                if launching.is_some(){return Err(invalid("Finish preparing the current launch before saving its next-launch preferences."));}
                crate::shader_cache::save(profile,&patch[crate::shader_cache::KEY])
            })();
            match saved {
                Ok(limit)=>{
                    data["settings"][crate::shader_cache::KEY]=json!(limit.gib());
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":data["settings"]}))?;
                    seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                }
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"SETTINGS_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,
            }
            continue;
        }
        if method==Some("update-settings") && args.and_then(|a|a.first()).is_some_and(|value|value.get(crate::core_download_limit::KEY).is_some()) {
            let saved=(||->io::Result<f64>{
                let patch=args.filter(|a|main_request&&a.len()==1).and_then(|a|a[0].as_object()).filter(|p|p.len()==1)
                    .ok_or_else(||invalid("Save the download speed limit separately from other settings."))?;
                crate::core_download_limit::save(profile,&patch[crate::core_download_limit::KEY],bandwidth_available)
            })();
            match saved {
                Ok(limit)=>{
                    data["settings"][crate::core_download_limit::KEY]=json!(limit);
                    data["downloadBandwidthRecordInvalid"]=false.into();
                    let applied=install.as_ref().is_none_or(|active|active.update_live_limit(crate::core_download_limit::kib(limit)));
                    seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                    if applied {send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":data["settings"]}))?;}
                    else {send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"DOWNLOAD_LIMIT_LIVE_UNCONFIRMED","message":"The speed limit was saved, but could not be sent to the active download. Retry the installation to apply it.","retryable":true}}))?;}
                }
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"SETTINGS_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,
            }
            continue;
        }
        if shutdown_request{catalog_jobs.cancel_achievements();if let Some(job)=&offline_check{job.cancel();}steam.cancel_owned();components.cancel_owned();components.drop_discovery();runtime_import.cancel_owned();content.cancel_owned();update_preview.cancel();}
        if shutdown_request {
            if let Some((request,job))=observed_preview.take() {
                drop(job);
                send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":false,"error":{"code":"INSTALL_PREVIEW_CANCELLED","message":"The installation check was cancelled.","retryable":true}}))?;
            }
        }
        let independent_ui = method == Some("update-settings") && args.is_some_and(|args| args.len() == 1 && crate::core_settings::ui::isolated(&args[0]));
        let check_control = !update_preview.busy() && game_updates.as_ref().is_some_and(crate::core_game_updates::Check::concurrent)
            && args.is_some_and(|args| crate::core_game_updates::concurrent_control(method.unwrap_or(""),args,
                |id| install.as_ref().is_some_and(|worker| worker.owns(id))));
        if !independent_ui && !check_control && crate::core_game_updates::blocks_request(game_updates.is_some(),update_preview.busy(),method.unwrap_or("")){
            send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"UPDATE_CHECK_BUSY","message":"Finish or stop the current update check before changing its captured inputs.","retryable":true}}))?;continue;
        }
        if matches!(method,Some("check-game-updates"|"stop-game-update-check")){
            let outcome=(||->io::Result<Option<Value>>{
                let args=args.filter(|_|main_request).ok_or_else(||invalid("Only the main launcher owns update checks"))?;
                if method==Some("stop-game-update-check"){if !args.is_empty(){return Err(invalid("Stop update check takes no arguments"));}if let Some(job)=game_updates.as_ref(){job.cancel();}return Ok(Some(json!({"stopping":game_updates.is_some()})));}
                let background=crate::core_game_updates::background_arg(args);
                 if !background&&(args.len()>1||args.first().is_some_and(|v|!v.is_string())){return Err(invalid("Choose zero or one saved game id"));}
                 if background&&(!online||data["settings"]["firstRunCompleted"]!=true||offline_check.is_some()||offline_accounts.pending()) {
                     return Err(invalid("Background game update checks require an idle, online launcher."));
                 }
                // Manual checks can open a no-write lane alongside an already
                // owned game/transfer. Automatic checking, Play preparation,
                // installation admission and the update mutator gates stay put.
                let concurrent = !background && (play.is_some() || install.is_some());
                if let Err(reason)=crate::core_game_updates::requestable(update_preview.busy(),game_updates.is_some(),
                    play.is_some()&&!concurrent,launching.is_some(),install.is_some()&&!concurrent,vc.is_some(),login.is_some(),cancel_download.is_some(),
                    false,false,steam.busy(),components.applying(),runtime_import.busy(),content.busy()){
                    return Err(invalid(reason));
                }
                let owner=crate::core_install_queue::waiting::Waiting::account(&data["auth"]).ok_or_else(||invalid("Sign in before checking game updates"))?.to_owned();
                 let all=data["games"].as_array().ok_or_else(||invalid("Saved game list is unavailable"))?;let target=args.first().and_then(Value::as_str);
                  let mut games=if background {crate::core_game_updates::candidate_scope(all,&data["gameUpdates"],chrono::Utc::now())}
                       else {all.iter().filter(|g|target.is_none_or(|id|g["id"]==id)).cloned().collect::<Vec<_>>()};
                  if background && games.is_empty(){return Ok(Some(json!({"cancelled":false})));}
                  if concurrent {
                      let transfer = install.as_ref().map(|worker| worker.row());
                      let running = play.as_ref().and_then(|_| {
                          let id = data["gameOperation"]["gameId"].as_str()?;
                          let game = all.iter().find(|row| row["id"] == id)?;
                          Some(json!({"gameId":id,"productId":game["storeId"],"destination":game["path"]}))
                      });
                      if play.is_some() && running.is_none() { return Err(invalid("The running game could not be separated from this update check.")); }
                      games = crate::core_game_updates::concurrent_targets(games, running.as_ref(), transfer.as_ref());
                      if games.is_empty() { return Err(invalid("No separate installed game is available to check during this operation.")); }
                  }
                  let job=crate::core_game_updates::Check::start(profile,id,&owner,games,&mut data,background,concurrent)?;game_updates_owner=Some(owner);game_updates=Some(job);Ok(None)
            })();match outcome{Ok(Some(result))=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?,Ok(None)=>{seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;},Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"UPDATE_CHECK_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,}continue;
        }
        if method==Some("game-update-preview"){
            let result=(||->io::Result<()>{let game=args.filter(|a|main_request&&a.len()==1).and_then(|a|a[0].as_str()).filter(|id|!id.is_empty()&&id.len()<=128).ok_or_else(||invalid("Choose one saved game for update preparation"))?;if game_updates.is_some()||play.is_some()||launching.is_some()||install.is_some()||vc.is_some()||login.is_some()||cancel_download.is_some()||runtime_probe.is_some()||vc_probe.busy()||steam.busy()||components.busy()||runtime_import.busy()||content.busy(){return Err(invalid("Finish the active operation before preparing an update"));}update_preview.start(profile,id,&data,game)})();if let Err(error)=result{send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"UPDATE_PREVIEW_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?;}continue;
        }
        if components.applying() && crate::core_vc_runtime::blocks_mutation(method.unwrap_or("")) {
            send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"COMPONENT_UPDATE_BUSY","message":"Wait for the current component update to finish.","retryable":true}}))?;continue;
        }
        if runtime_import.busy()&&crate::core_vc_runtime::blocks_mutation(method.unwrap_or("")){
            send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"RUNTIME_IMPORT_BUSY","message":"Finish or cancel the active runtime operation before changing its captured inputs.","retryable":true}}))?;continue;
        }
        if crate::core_runtime_import::METHODS.contains(&method.unwrap_or("")){
            let result=(||->io::Result<Option<Value>>{
                let args=args.filter(|_|main_request).ok_or_else(||invalid("Invalid runtime import request"))?;
                if method==Some("cancel-runtime-family-import"){let request=args.first().and_then(Value::as_str).filter(|_|args.len()==1).ok_or_else(||invalid("Choose the active import request"))?;return runtime_import.cancel(request).map(Some);}
                if play.is_some()||launching.is_some()||install.is_some()||vc.is_some()||login.is_some()||cancel_download.is_some()||runtime_probe.is_some()||components.busy(){return Err(invalid("Finish the current launcher operation before changing a runtime"));}
                if method==Some("runtime-family-install") {
                    if args.len()==4 && (game_updates.is_some()||update_preview.busy()||vc_probe.busy()||steam.busy()||content.busy()) {
                        return Err(invalid("Finish the active launcher operation before applying component updates"));
                    }
                    let approval=components.approve_install(&snapshot(profile)?,args)?;
                    if crate::app_paths::default_runtime_path().as_deref()==Some(approval.root()) {
                        crate::app_paths::ensure_default_runtime(std::fs::metadata("/proc/self")?.uid())?;
                    }
                    runtime_import.start_published(profile,id,approval)?;
                 } else if method==Some(crate::core_runtime_import::rollback::APPLY) {
                     let [family,stamp]=args.as_slice() else{return Err(invalid("Review the same runtime family before applying rollback"));};
                     runtime_import.start_rollback(profile,id,family.as_str().unwrap_or(""),stamp.as_str().unwrap_or(""))?;
                 } else {runtime_import.start(profile,id,args)?;}
                data["runtimeImport"]=runtime_import.view();
                seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))
                    .map_err(|_|invalid("Runtime progress could not be sent"))?;
                Ok(None)
            })();
            match result{Ok(Some(result))=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?,Ok(None)=>(),Err(e)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":if method==Some("runtime-family-install"){"RUNTIME_INSTALL_UNAVAILABLE"}else{"RUNTIME_IMPORT_UNAVAILABLE"},"message":e.to_string(),"retryable":false}}))?,}continue;
        }
        if method==Some("game-content") {
            let result=(||->io::Result<Option<Value>> {
                let game=args.filter(|a|main_request&&a.len()==1).and_then(|a|a[0].as_str()).filter(|s|!s.is_empty()&&s.len()<=128)
                    .ok_or_else(||invalid("Choose a saved game for related content"))?;
                let configured=data["settings"]["market"].as_str().unwrap_or("neutral");
                let owner=crate::core_install_queue::waiting::Waiting::account(&data["auth"])
                    .ok_or_else(||invalid("Sign in to the Store to check related content."))?;
                let target = data["games"].as_array().into_iter().flatten().find(|row|row["id"]==game && row["installState"]=="ready"
                    && row["storeId"].as_str().is_some_and(crate::core_entitlements::product_id))
                    .ok_or_else(||invalid("Choose a saved installed Store game"))?;
                if install.as_ref().is_some_and(|active| crate::core_game_content::overlaps_transfer(target, &active.row())) {
                    return Err(io::Error::new(io::ErrorKind::WouldBlock,"Wait for this game's transfer before checking add-ons."));
                }
                let observe_only = install.is_some() || play.is_some() || launching.is_some();
                content.start(profile,id,game,configured,owner,observe_only)?;Ok(None)
            })();
            match result {
                Ok(Some(plan))=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":plan}))?,
                Ok(None)=>(),
                Err(e)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":if e.kind()==io::ErrorKind::WouldBlock {crate::core_game_content::TRANSFER_BUSY}else{"GAME_CONTENT_UNAVAILABLE"},"message":e.to_string(),"retryable":true}}))?,
            }
            continue;
        }
        if matches!(method,Some(crate::core_offline_status::READ|crate::core_offline_status::SET)) {
            let changing=method==Some(crate::core_offline_status::SET);
            let result=(||->Result<(),RpcError>{
                let bad=("BAD_ARGUMENTS","Invalid offline-permission request.",false);
                let values=args.filter(|_|main_request).ok_or(bad)?;
                let desired=match (changing,values.as_slice()) {
                    (false,[])=>None,
                    (true,[enabled,token])=>Some((enabled.as_bool().ok_or(bad)?,token.as_str().filter(|s|
                        s.len()==32 && s.bytes().all(|b|b.is_ascii_hexdigit())).ok_or(bad)?)),
                    _=>return Err(bad),
                };
                let owner=crate::core_offline_status::owner(&data["auth"]).ok_or(("NOT_SIGNED_IN","Sign in with the Store account before checking offline permissions.",false))?;
                if offline_check.is_some()||login.is_some()||install.is_some()||play.is_some()||launching.is_some()||vc.is_some()
                    ||runtime_import.busy()||components.applying()||offline_accounts.pending()
                    ||(changing&&(steam.busy()||content.busy()||update_preview.busy()||game_updates.is_some())) {
                    return Err(("OFFLINE_STATUS_BUSY","Finish the active launcher operation, then refresh offline permissions.",true));
                }
                let job=if let Some((enabled,token))=desired {
                    if !offline_confirmation.consume(owner,token,enabled) {
                        return Err(("OFFLINE_CONFIRMATION_STALE","Refresh offline permissions and confirm the change again.",false));
                    }
                    crate::core_offline_status::Check::start_change(profile,id,owner,enabled)
                } else {
                    offline_confirmation.clear();
                    crate::core_offline_status::Check::start(profile,Some(id),owner)
                };
                offline_check=Some(job.map_err(|_|("OFFLINE_STATUS_UNAVAILABLE","The offline-permission request could not be started.",false))?);
                Ok(())
            })();
            if let Err((code,message,retryable))=result {
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":code,"message":message,"retryable":retryable}}))?;
            }
            continue;
        }
        if crate::core_components::METHODS.contains(&method.unwrap_or("")){
            let outcome=(||->io::Result<Option<Value>>{
                let args=args.filter(|_|main_request).ok_or_else(||invalid("Invalid component check arguments"))?;
                let fresh=snapshot(profile)?;
                match method.unwrap() {
                    "component-updates-status" if args.is_empty()=>return Ok(Some(components.status(&fresh))),
                    crate::core_components::BACKEND_CHECK if args.is_empty() => components.start_backend_check(id)?,
                     crate::core_components::BACKEND_VERIFY_DOWNLOAD => components.start_backend_download(id,args)?,
                    "runtime-family-check"=>{
                        if runtime_import.busy(){return Err(invalid("Finish the active runtime operation before checking releases"));}
                        components.start_review(id,&fresh,args)?;
                    }
                    "component-updates-plan" if args.is_empty()=>components.start(id,&fresh)?,
                     "component-updates-plan" if matches!(args.as_slice(),[scope] if scope=="backend")=>components.start_backend_plan(id)?,
                    "component-updates-apply"|"component-updates-retry"=>{
                        if play.is_some()||launching.is_some()||install.is_some()||vc.is_some()||login.is_some()||cancel_download.is_some()
                            ||game_updates.is_some()||update_preview.busy()||runtime_probe.is_some()||vc_probe.busy()||runtime_import.busy()||steam.busy()||content.busy(){
                            return Err(invalid("Finish the active launcher operation before applying component updates"));
                        }
                        components.start_batch(profile,id,&fresh,args,method==Some("component-updates-retry"))?;
                    }
                    _=>return Err(invalid("Invalid component check arguments")),
                }
                data["componentUpdates"]=components.status(&fresh);data["runtimeReleaseReviews"]=components.reviews();seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data})).map_err(|_|invalid("Component status could not be sent"))?;Ok(None)
            })();
            match outcome{Ok(Some(result))=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?,Ok(None)=>(),Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":if matches!(method,Some("component-updates-apply"|"component-updates-retry")){"COMPONENT_UPDATE_UNAVAILABLE"}else{"COMPONENT_CHECK_UNAVAILABLE"},"message":error.to_string(),"retryable":false}}))?,}continue;
        }
        if crate::core_steam::METHODS.contains(&method.unwrap_or("")){
            let outcome=(||->io::Result<Option<Value>>{
                let args=args.filter(|_|main_request).ok_or_else(||invalid("Invalid Steam shortcut request"))?;
                match method.unwrap(){
                    "prepare-steam-shortcut"=>{let game=match args.as_slice(){[]=>None,[Value::String(game)] if crate::game_shortcuts::valid_id(game)=>Some(game.as_str()),_=>return Err(invalid("Choose an installed game or the launcher"))};steam.prepare(profile,id,game)?;Ok(None)},
                    "add-to-steam"=>{steam.add(profile,id,args)?;Ok(None)},
                    "cancel-steam-shortcut" if args.len()==1=>{let request=args[0].as_str().ok_or_else(||invalid("Choose the current Steam request"))?;steam.cancel(request).map(Some)},
                    _=>Err(invalid("Invalid Steam shortcut arguments")),
                }
            })();
            match outcome{Ok(Some(result))=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?,Ok(None)=>(),Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"STEAM_SHORTCUT_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,}continue;
        }
        if crate::core_diagnostics::METHODS.contains(&method.unwrap_or("")){
            let outcome=(||->io::Result<Option<Value>>{
                let args=args.filter(|_|main_request).ok_or_else(||invalid("Invalid diagnostic request"))?;
                match method.unwrap(){
                    "read-backend-diagnostic-log" if args.is_empty()=>Ok(Some(journal.read())),
                    "read-diagnostic-log"|"copy-diagnostic-log"|"reveal-diagnostic-log" if args.len()==1=>{let operation=args[0].as_str().ok_or_else(||invalid("Choose the current captured diagnostic session"))?;if method==Some("reveal-diagnostic-log"){crate::core_diagnostics::retained::folder(profile,&data,operation).map(Some)}else{crate::core_diagnostics::retained::read(profile,&data,operation,method==Some("copy-diagnostic-log")).map(Some)}},
                    "create-diagnostic-report" if args.is_empty()||(args.len()==1&&args[0].as_str().is_some_and(|s|!s.is_empty()&&s.len()<=128))=>reports.create(profile,&data,&journal,args.first().and_then(Value::as_str)).map(Some),
                    "save-diagnostic-report" if matches!(args.len(),2|3)&&diagnostic_save.is_none()=>{
                        let token=args[0].as_str().ok_or_else(||invalid("Choose a reviewed diagnostic preview"))?;
                        let path=args[1].as_str().ok_or_else(||invalid("Choose a new report file"))?;
                        let reviewed=if args.len()==3{Some(args[2].as_str().ok_or_else(||invalid("Reviewed report must be text"))?)}else{None};diagnostic_save=Some((id.to_owned(),reports.save_reviewed(token,Path::new(path),reviewed)?));Ok(None)
                    },
                    _=>Err(invalid("Invalid diagnostic arguments or an export is already running")),
                }
            })();
            match outcome{Ok(Some(result))=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?,Ok(None)=>(),Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"DIAGNOSTICS_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,}continue;
        }
        if vc.is_some() && crate::core_vc_runtime::blocks_mutation(method.unwrap_or("")){
            send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"PREREQUISITE_BUSY","message":"Finish or cancel the VC++ operation before changing its captured inputs or starting another operation.","retryable":true}}))?;continue;
        }
        if matches!(method,Some("remove-download"|"clear-finished-downloads")) {
            let outcome=(||->io::Result<(Vec<Value>,usize,Option<io::Error>)> {
                let args=args.filter(|_|main_request).ok_or_else(||invalid("Invalid queue history request"))?;
                let target=match method {
                    Some("remove-download") if args.len()==1=>Some(args[0].as_str().ok_or_else(||invalid("Choose a queue entry"))?),
                    Some("clear-finished-downloads") if args.is_empty()=>None,
                    _=>return Err(invalid("Invalid queue history arguments")),
                };
                if install.is_some()||cancel_download.is_some(){return Err(invalid("Wait for the current transfer or cancellation cleanup before editing queue history"));}
                let cached=data["downloads"].as_array().ok_or_else(||invalid("Queue is unavailable"))?;
                if target.is_some_and(|id|cached.iter().any(|row|row["id"]==id && row["preTransferHistory"]==true)) {
                    let count=waiting.dismiss(target)?;
                    return Ok((cached.clone(),count,None));
                }
                // Receipt-backed history and pre-transfer history have separate journals.
                let published=cached.iter().filter(|row|row["preTransferHistory"]!=true).cloned().collect::<Vec<_>>();
                let (rows,count)=crate::core_queue_history::change(profile,&published,target)?;
                if target.is_some() {return Ok((rows,count,None));}
                match waiting.dismiss(None) {
                    Ok(extra)=>Ok((rows,count+extra,None)),
                    Err(error)=>Ok((rows,count,Some(error))),
                }
            })();
            match outcome {
                Ok((mut rows,count,error))=>{
                    waiting.project(&mut rows);data["downloads"]=json!(rows);
                    seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                    if let Some(error)=error {
                        send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"QUEUE_HISTORY_UNAVAILABLE","message":error.to_string(),"retryable":true}}))?;
                    } else {
                        send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":{"removed":count,"keptFiles":true}}))?;
                    }
                }
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"QUEUE_HISTORY_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,
            }
            continue;
        }
        if method==Some(crate::core_runtime_import::rollback::REVIEW) {
            let family=args.filter(|a|main_request&&a.len()==1).and_then(|a|a[0].as_str()).filter(|s|matches!(*s,"nexus"|"nexus-cachyos"));
            if let Some(family)=family.filter(|_|runtime_probe.is_none()&&!runtime_import.busy()) {
                let (family,profile)=(family.to_owned(),profile.to_owned());
                runtime_probe=Some((id.to_owned(),false,std::thread::spawn(move||match crate::core_runtime_import::rollback::review(&profile,&family) {
                    Ok(view)=>view,Err(error)=>json!({"family":family,"error":error.to_string()})
                })));
            }else{send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"RUNTIME_UNAVAILABLE","message":"Wait for the current runtime check to finish.","retryable":true}}))?;}
            continue;
        }
        if method == Some(GAME_REMOVAL_PREVIEW) {
            let outcome=(||->io::Result<()> {
                let game=args.filter(|a|main_request && a.len()==1).and_then(|a|a[0].as_str())
                    .filter(|id|crate::game_shortcuts::valid_id(id))
                    .filter(|id|data["games"].as_array().into_iter().flatten().any(|row|row["id"]==*id))
                    .ok_or_else(||invalid("Choose a game in the current library"))?;
                if removal_preview.is_some() || launching.is_some() || play.is_some() || install.is_some() || content.busy() {
                    return Err(invalid("Finish the active operation before reviewing the installation folder"));
                }
                let (profile,game)=(profile.to_owned(),game.to_owned());
                let worker=std::thread::Builder::new().name("nexus-removal-preview".into())
                    .spawn(move||game_removal::preview(&profile,&game))?;
                removal_preview=Some((id.to_owned(),false,worker));
                Ok(())
            })();
            if let Err(error)=outcome {
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"GAME_REMOVAL_PREVIEW_UNAVAILABLE","message":error.to_string(),"retryable":true}}))?;
            }
            continue;
        }
        if method == Some(GAME_DELETE_FILES) {
            let outcome=(||->io::Result<&str>{
                let args=args.filter(|a|main_request&&a.len()==2).ok_or_else(||invalid("Confirm the reviewed game installation"))?;
                let game=args[0].as_str().filter(|s|crate::game_shortcuts::valid_id(s))
                    .filter(|s|data["games"].as_array().into_iter().flatten().any(|row|row["id"]==*s))
                    .ok_or_else(||invalid("Choose a game in the current library"))?;
                let review=args[1].as_str().filter(|s|!s.is_empty()&&s.len()<=200&&s.bytes().all(|b|b.is_ascii_digit()||matches!(b,b':'|b'-')))
                    .ok_or_else(||invalid("Reopen the installation review before deleting the installation"))?;
                if launching.is_some()||play.is_some()||install.is_some()||login.is_some()||vc.is_some()||cancel_download.is_some()
                    ||game_updates.is_some()||update_preview.busy()||runtime_import.busy()||steam.busy()||content.busy()||components.busy() {
                    return Err(invalid("Finish the active launcher operation before deleting the installation"));
                }
                if data["downloads"].as_array().into_iter().flatten().any(|row|
                    matches!(row["status"].as_str(),Some("running"|"paused"|"queued")) && (row["id"]==game||row["gameId"]==game)) {
                    return Err(invalid("Finish or cancel the pending installation or add-on first"));
                }
                game_removal::delete_files(profile,game,review)?;
                Ok(game)
            })();
            match outcome {
                Ok(game)=>{
                    cleanup_game_shortcuts(profile,game);
                    if let Some(games)=data["games"].as_array_mut() {games.retain(|row|row["id"]!=game);}
                    if let Some(updates)=data["gameUpdates"].as_object_mut(){updates.remove(game);}
                    seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":{"id":game,"deletedFiles":true}}))?;
                }
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"GAME_DELETE_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,
            }
            continue;
        }
        if method == Some("remove-game") {
            let outcome = (|| -> io::Result<(&str, Vec<Value>)> {
                let raw = args.filter(|a| main_request && a.len() == 2 && a[1] == "library")
                    .and_then(|a| a[0].as_str()).filter(|id| crate::game_shortcuts::valid_id(id))
                    .ok_or_else(|| invalid("Only removing a saved game from the library is supported. No files can be deleted."))?;
                if launching.is_some() || play.is_some() || install.is_some() || login.is_some() || vc.is_some() || cancel_download.is_some()
                    || game_updates.is_some() || update_preview.busy() || runtime_import.busy() || steam.busy() || content.busy() {
                    return Err(invalid("Finish the active launcher operation before removing a library entry"));
                }
                let cached = data["games"].as_array().into_iter().flatten().find(|row| row["id"] == raw)
                    .ok_or_else(|| invalid("Game not found in this library"))?;
                crate::core_game_visibility::hide(profile, cached, raw).map(|games| (raw, games))
            })();
            match outcome {
                Ok((game, games)) => {
                    cleanup_game_shortcuts(profile,game);
                    data["games"] = json!(games);
                    if let Some(updates) = data["gameUpdates"].as_object_mut() { updates.remove(game); }
                    seq += 1;
                    send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":{"id":game,"keptFiles":true}}))?;
                }
                Err(error) => send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"GAME_REMOVE_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,
            }
            continue;
        }
        if matches!(method,Some("game-folder"|"download-folder"|crate::domain::wire::SAVE_FOLDER|crate::domain::wire::RUNTIME_FOLDER|crate::domain::wire::BACKEND_FOLDER)){
            let outcome=(||->io::Result<Value>{
                if method==Some(crate::domain::wire::BACKEND_FOLDER){
                    if !main_request || !args.is_some_and(Vec::is_empty){return Err(invalid("Open only the active backend folder"));}
                    return crate::core_managed_backend::folder();
                }
                if method==Some(crate::domain::wire::RUNTIME_FOLDER){
                    if !main_request || !args.is_some_and(Vec::is_empty){return Err(invalid("Open only the configured runtime folder"));}
                    return crate::core_folders::runtime(&snapshot(profile)?);
                }
                let target=args.filter(|a|main_request&&a.len()==1).and_then(|a|a[0].as_str()).ok_or_else(||invalid("Choose a saved installation"))?;
                if method==Some("download-folder"){return crate::core_folders::download(profile,target);}
                let fresh=snapshot(profile)?;let mut rows=fresh["games"].as_array().ok_or_else(||invalid("Saved library is unavailable"))?.iter().filter(|g|g["id"]==target);
                let game=rows.next().ok_or_else(||invalid("Game not found in this profile"))?;if rows.next().is_some(){return Err(invalid("The saved game identity is ambiguous"));}
                if method==Some(crate::domain::wire::SAVE_FOLDER){return crate::core_folders::saves(&fresh,game);}
                crate::core_folders::game(profile,game)
            })();
            match outcome{Ok(result)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?,Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"FOLDER_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,}continue;
        }
        if method==Some("create-game-shortcut"){
            let outcome=(||->io::Result<std::path::PathBuf>{
                let args=args.filter(|a|main_request&&a.len()==2).ok_or_else(||invalid("Choose an installed game and shortcut destination"))?;
                let game_id=args[0].as_str().ok_or_else(||invalid("Choose an installed game"))?;
                let kind=args[1].as_str().filter(|s|matches!(*s,"desktop"|"applications")).ok_or_else(||invalid("Invalid shortcut destination"))?;
                let fresh=snapshot(profile)?;let mut games=fresh["games"].as_array().ok_or_else(||invalid("Saved library is unavailable"))?.iter().filter(|g|g["id"]==game_id);
                let game=games.next().ok_or_else(||invalid("Game not found in this profile"))?;if games.next().is_some(){return Err(invalid("The saved game identity is ambiguous"));}
                crate::core_play::game_path(profile,game)?;
                let destination=crate::game_shortcuts::destination(kind)?;
                crate::game_shortcuts::Shortcuts::installed(profile)?.create(game,&destination,kind=="desktop",None)
            })();
            match outcome{Ok(path)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":path}))?,Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"SHORTCUT_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,}continue;
        }
        if method==Some(crate::domain::wire::ACKNOWLEDGE_CLOUD_WARNING){
            if main_request&&args.is_some_and(|a|a.len()==2&&a[0].is_string()&&a[1].is_string()&&a[0]==data["gameOperation"]["id"]&&a[1]==data["gameOperation"]["cloudSaveWarning"]){data["cloudSaveWarningAcknowledged"]=true.into();seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":{"acknowledged":true}}))?;}
            else{send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"BAD_ARGUMENTS","message":"Invalid warning acknowledgement.","retryable":false}}))?;}continue;
        }
        if shutdown_request&&play.is_none()&&launching.is_none()&&data["gameOperation"]["cloudSaveWarning"].is_string()&&data["cloudSaveWarningAcknowledged"]!=true{
            send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"CLOUD_SAVE_WARNING","message":"Review the cloud-save warning before closing. Local progress was preserved; upload completion was not confirmed.","retryable":false}}))?;continue;
        }
        if launching.is_some()&&["login","import-game","update-game","start-install","install-game-content","resume-download","pause-download","cancel-download","add-game-library","set-default-game-library","remove-game-library","set-store-market"].contains(&method.unwrap_or("")){
            send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"GAME_BUSY","message":"Wait for the current game preparation to finish or cancel it first.","retryable":true}}))?;continue;
        }
        if shutdown_request&&launching.is_some(){
            launching.as_ref().unwrap().2.cancel();closing_after_launch=Some(id.to_owned());data["gameOperation"]["status"]="stopping".into();seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;continue;
        }
        if method==Some("runtime-families"){
            let outcome=(||->io::Result<std::path::PathBuf>{
                if !main_request||!args.is_some_and(|a|a.is_empty()){return Err(invalid("Invalid runtime request"));}
                if runtime_probe.is_some(){return Err(invalid("A runtime check is already running"));}
                crate::core_runtime::configured_root(&data)
            })();
            match outcome{
                Ok(root)=>runtime_probe=Some((id.to_owned(),true,std::thread::spawn(move||crate::core_runtime::families(&root)))),
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"RUNTIME_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,
            }continue;
        }
        if method==Some("preview-game-runtime"){
            let request=args.filter(|a|main_request&&a.len()==1).map(|a|&a[0]).filter(|r|r.as_object().is_some_and(|o|o.len()==2&&o.contains_key("runtimeRoot")&&o.contains_key("game")));
            let root=request.and_then(|r|r["runtimeRoot"].as_str()).filter(|p|p.len()<=4096&&Path::new(p).is_absolute()&&!p.chars().any(char::is_control));
            let game=request.map(|r|&r["game"]).filter(|r|r.as_object().is_some_and(|o|o.len()<=6&&o.keys().all(|k|matches!(k.as_str(),"id"|"runtime"|"runtimeBuild"|"runtimePrefixes"|"runtimePrefixIdentity"))));
            if let (Some(root),Some(game),true)=(root,game,runtime_probe.is_none()){
                let root=std::path::PathBuf::from(root);let game=game.clone();runtime_probe=Some((id.to_owned(),false,std::thread::spawn(move||match crate::core_runtime::preview(&root,&game){Ok(context)=>json!({"ready":true,"context":context}),Err(error)=>json!({"ready":false,"reason":error.to_string(),"preserved":true})})));
            }else{send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"RUNTIME_UNAVAILABLE","message":"Choose a valid saved family and runtime location, or wait for the current check.","retryable":false}}))?;}
            continue;
        }
        if method==Some("inspect-runtime-root"){
            let path=args.filter(|a|main_request&&a.len()==1).and_then(|a|a[0].as_str()).filter(|p|p.len()<=4096&&Path::new(p).is_absolute()&&!p.chars().any(char::is_control));
            if let Some(path)=path.filter(|_|runtime_probe.is_none()){
                let path=std::path::PathBuf::from(path);runtime_probe=Some((id.to_owned(),false,std::thread::spawn(move||crate::core_runtime::inspect(&path))));
            }else{send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"RUNTIME_UNAVAILABLE","message":"Choose an existing runtime directory, or wait for its current check to finish.","retryable":false}}))?;}
            continue;
        }
        if let Some(operation @ ("import-game"|"inspect-game"))=method{
            let outcome=(||->io::Result<Value>{
                let path=args.filter(|a|main_request&&a.len()==1).and_then(|a|a[0].as_str()).filter(|p|p.len()<=4096&&!p.chars().any(char::is_control)).ok_or_else(||invalid("Choose an existing game folder"))?;
                if operation=="inspect-game"{return crate::core_import::preview(Path::new(path));}
                if login.is_some()||play.is_some()||paused_handoff.is_some()||parked_update.is_some()||cancel_download.is_some(){
                    return Err(invalid("Finish the current operation before importing a game"));
                }
                if let Some(active)=&install {
                    let loan=active.local_import_lease().ok_or_else(||invalid("Wait for the current download to finish preparing, then try importing again."))?;
                    return crate::core_import::register_during_download(profile,Path::new(path),loan);
                }
                let market=crate::core_entitlements::effective_market(data["settings"]["market"].as_str().unwrap_or("neutral"));
                crate::core_import::register(profile,Path::new(path),market.as_deref())
            })();
            match outcome{
                Ok(mut game)=>{
                    let fresh=if operation=="import-game" { match snapshot(profile) {
                        Ok(fresh)=>Some(fresh),
                        Err(_)=>{game["libraryRefreshPending"]=true.into();None},
                    }}else{None};
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":game}))?;
                    if let Some(fresh)=fresh{data["games"]=fresh["games"].clone();seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;}
                }
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"GAME_IMPORT_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,
            }
            continue;
        }
        if method==Some("update-game"){
            let outcome=(||->io::Result<Value>{
                if login.is_some()||play.is_some()||paused_handoff.is_some()||parked_update.is_some()||cancel_download.is_some(){return Err(invalid("Finish the current operation before changing game preferences"));}
                let values=args.filter(|a|main_request&&a.len()==2).ok_or_else(||invalid("Invalid game preferences request"))?;
                let game_id=values[0].as_str().ok_or_else(||invalid("Invalid game identity"))?;
                if let Some(active)=&install {
                    if active.row()["gameId"]==game_id {return Err(invalid("Wait for this game's download before changing its preferences"));}
                    let loan=active.local_import_lease().ok_or_else(||io::Error::new(io::ErrorKind::WouldBlock,"Wait for the current download to finish preparing, then save the game preferences again."))?;
                    return crate::core_game_settings::update_during_download(profile,game_id,&data,&values[1],loan);
                }
                crate::core_game_settings::update(profile,game_id,&values[1])
            })();
            match outcome{
                Ok(game)=>{
                    // The preferences transaction already returned the exact
                    // refreshed row; don't reopen changing transfer journals.
                    if let Some(saved)=data["games"].as_array_mut().and_then(|games|games.iter_mut().find(|row|row["id"]==game["id"])) {*saved=game.clone();}
                    seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":game}))?;
                }
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"GAME_PREFERENCES_UNAVAILABLE","message":error.to_string(),"retryable":error.kind()==io::ErrorKind::WouldBlock}}))?,
            }continue;
        }
        if method==Some("game-locales"){
            let outcome=(||->io::Result<Value>{
                let game_id=args.filter(|a|main_request&&a.len()==1).and_then(|a|a[0].as_str()).ok_or_else(||invalid("Invalid game language request"))?;
                let game=data["games"].as_array().and_then(|games|games.iter().find(|g|g["id"]==game_id)).ok_or_else(||invalid("Game not found in this profile"))?;
                let path=game["path"].as_str().ok_or_else(||invalid("The saved game directory is unavailable"))?;
                Ok(json!(crate::game_locale::installed(Path::new(path))?))
            })();
            match outcome{Ok(locales)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":locales}))?,Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"GAME_LOCALES_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,}continue;
        }
        if method==Some("update-settings"){
            let outcome=(||->io::Result<Value>{
                let patch=args.filter(|a|main_request&&a.len()==1).map(|a|&a[0]).ok_or_else(||invalid("Invalid preferences request"))?;
                if !crate::core_settings::ui::isolated(patch) && (launching.is_some()||login.is_some()||install.is_some()||play.is_some()){
                    return Err(invalid("Finish the current operation before saving game and download preferences"));
                }
                if patch.get("runtimeRoot").is_some()&&(play.is_some()||launching.is_some()||install.is_some()||login.is_some()||cancel_download.is_some()){return Err(invalid("Finish the active operation before changing its runtime folder"));}
                crate::core_settings::update(profile,patch)?;
                Ok(snapshot(profile)?["settings"].clone())
            })();
            match outcome{
                Ok(settings)=>{data["settings"]=settings.clone();send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":settings}))?;seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;}
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"SETTINGS_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,
            }
            continue;
        }
        if method == Some(crate::core_game_invite::SEND) {
            let result = (|| -> io::Result<()> {
                let args = args.filter(|a| main_request && a.len() == 3).ok_or_else(|| invalid("Invalid game invitation request."))?;
                let (Some(operation), Some(player), Some(peer)) = (args[0].as_str(), args[1].as_str(), args[2].as_str()) else { return Err(invalid("Invalid game invitation request.")); };
                if pending_game_invite.is_some() { return Err(invalid("Another game invitation is in progress.")); }
                play.as_mut().ok_or_else(|| invalid("No game is running."))?.send_game_invite(operation, player, peer, &data["auth"])?;
                pending_game_invite = Some((id.to_owned(), operation.to_owned()));
                Ok(())
            })();
            if let Err(error) = result {
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"GAME_INVITE_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?;
            }
            continue;
        }
        if method == Some(crate::core_game_invite::ACCEPT) {
            let result=(||->io::Result<()> {
                let args=args.filter(|a|main_request&&a.len()==3).ok_or_else(||invalid("Invalid game invitation request."))?;
                let (Some(operation),Some(player),Some(invitation))=(args[0].as_str(),args[1].as_str(),args[2].as_str()) else {return Err(invalid("Invalid game invitation request."));};
                play.as_mut().ok_or_else(||invalid("No game is running."))?.accept_game_invite(operation,player,invitation,&data["auth"])
            })();
            match result {
                Ok(())=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":{"queued":true}}))?,
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"GAME_INVITE_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,
            }
            continue;
        }
        if matches!(method,Some(crate::core_game_invite::CHOOSE|crate::core_game_invite::CANCEL)) {
            let choosing=method==Some(crate::core_game_invite::CHOOSE);
            let result=(||->io::Result<()> {
                let args=args.filter(|a|main_request&&a.len()==if choosing{4}else{3}).ok_or_else(||invalid("Invalid game invitation request."))?;
                let (Some(operation),Some(player),Some(invitation))=(args[0].as_str(),args[1].as_str(),args[2].as_str()) else{return Err(invalid("Invalid game invitation request."));};
                let recipient=if choosing {Some(args[3].as_str().ok_or_else(||invalid("Choose an Xbox player."))?)}else{None};
                play.as_mut().ok_or_else(||invalid("No game is running."))?.game_invite_picker_action(operation,player,invitation,recipient,&data["auth"])
            })();
            match result {
                Ok(())=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":{"phase":if choosing{"sending"}else{"cancelled"}}}))?,
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"GAME_INVITE_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,
            }
            continue;
        }
        if let Some(operation)=method.filter(|m|crate::core_social::METHODS.contains(m)){
            let outcome=(||->io::Result<()>{
                let args=args.filter(|a|main_request&&a.len()<=3).ok_or_else(||invalid("Invalid Xbox social request"))?;
                let owner=crate::core_xbox::account(&data["auth"]).ok_or_else(||invalid("Sign in through Settings to use Xbox social"))?;
                social.submit(profile,id,&owner,operation,args)
            })();
            if let Err(error)=outcome{send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"XBOX_SOCIAL_UNAVAILABLE","message":error.to_string(),"retryable":!matches!(operation,"xbox-social-send"|crate::social_relationship::CHANGE)}}))?;}
            continue;
        }
        if let Some(operation)=method.filter(|m|crate::core_xbox::METHODS.contains(m)){
            let Some(args)=args.filter(|a|main_request&&a.len()==2)else{
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"BAD_ARGUMENTS","message":"Invalid Xbox detail request.","retryable":false}}))?;continue;
            };
            if operation=="game-achievements" && args[1].is_object() {
                let outcome=(||->io::Result<()> {
                    let (game,operation)=crate::core_xbox::active_args(args).ok_or_else(||invalid("Invalid active achievement request"))?;
                    if !online || catalog_jobs.iter().any(|job|job.4.is_some())
                        || catalog_jobs.iter().filter(|job|job.2.is_some()).count()>=2 {
                        return Err(invalid("The active achievement read is unavailable"));
                    }
                    let auth=&data["auth"];
                    let title=play.as_mut().and_then(|session|session.achievement_title(operation,game,auth))
                        .ok_or_else(||invalid("This Xbox game session is not running"))?;
                    let owner=crate::core_xbox::account(auth).ok_or_else(||invalid("The Xbox player account changed"))?;
                    let store=auth["username"].as_str().ok_or_else(||invalid("The Store account changed"))?.to_owned();
                    let profile=profile.to_owned();let account=owner.clone();
                    let scope=AchievementRead{operation:operation.into(),game:game.into(),cancel:Default::default()};
                    let cancel=scope.cancel.clone();
                    let worker=std::thread::Builder::new().name("nexus-active-achievements".into())
                        .spawn(move||crate::core_xbox::active_achievements(&profile,&account,&store,title,&cancel))?;
                    achievement_on_exit.0=std::sync::Arc::downgrade(&scope.cancel);
                    catalog_jobs.push((id.to_owned(),String::new(),Some(owner),worker,Some(scope)));
                    Ok(())
                })();
                if outcome.is_err(){send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"ACHIEVEMENTS_UNAVAILABLE","message":"Could not verify achievements for the active game.","retryable":true}}))?;}
                continue;
            }
            let Some(owner)=crate::core_xbox::account(&data["auth"])else{
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":{"status":"unsupported"}}))?;continue;
            };
            if catalog_jobs.iter().filter(|job|job.2.is_some()).count()>=2{
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"XBOX_BUSY","message":"Wait for the current Xbox reads to finish.","retryable":true}}))?;continue;
            }
            let Some(market)=crate::core_entitlements::effective_market(data["settings"]["market"].as_str().unwrap_or("neutral"))else{
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":{"status":"unsupported"}}))?;continue;
            };
            let captured=market.clone();let account=owner.clone();let operation=operation.to_owned();let args=args.clone();let games=data["games"].clone();let profile=profile.to_owned();
            catalog_jobs.push((id.to_owned(),market,Some(owner),std::thread::spawn(move||crate::core_xbox::request(&profile,&account,&operation,&args,&captured,&games)),None));continue;
        }
        if let Some(operation)=method.filter(|m|crate::core_catalog::METHODS.contains(m)){
            let Some(args)=args.filter(|a|main_request&&a.len()<=2)else{
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"BAD_ARGUMENTS","message":"Invalid Store request.","retryable":false}}))?;continue;
            };
            if catalog_jobs.iter().filter(|job|job.2.is_none()).count()>=4{
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"CATALOG_BUSY","message":"The Store is finishing other requests. Retry shortly.","retryable":true}}))?;continue;
            }
            let Some(market)=crate::core_entitlements::effective_market(data["settings"]["market"].as_str().unwrap_or("neutral"))else{
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"STORE_REGION_UNAVAILABLE","message":"Choose your Store region in Settings.","retryable":false}}))?;continue;
            };
            let captured=market.clone();let operation=operation.to_owned();let args=args.clone();let games=data["games"].clone();
            catalog_jobs.push((id.to_owned(),market,None,std::thread::spawn(move||crate::core_catalog::request(&operation,&args,&captured,&games)),None));continue;
        }
        if let Some(operation @ ("add-game-library" | "set-default-game-library" | "remove-game-library")) = method {
            let result = (|| -> Result<Value, RpcError> {
                if login.is_some() || install.is_some() || play.is_some() { return Err(("PROFILE_BUSY", "Finish the active operation before changing libraries.", true)); }
                let value = args.filter(|a|main_request && a.len()==1).and_then(|a|a[0].as_str()).ok_or(("BAD_ARGUMENTS", "Choose a valid game library.", false))?;
                crate::core_game_libraries::change(profile, operation, value).map_err(|_|("LIBRARY_LOCATION_UNAVAILABLE", "The library folder is unavailable, unsafe, overlapping or not writable. No games were moved or deleted.", false))
            })();
            match result {
                Ok(locations) => {
                    if let Some(root)=crate::core_game_libraries::default_path(&locations) {data["settings"]["installRoot"]=json!(root);}
                    data["gameLibraries"] = locations.clone();
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":locations}))?;
                    seq+=1; send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                },
                Err((code,message,retryable)) => send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":code,"message":message,"retryable":retryable}}))?
            }
            continue;
        }
        if matches!(method, Some("login" | "cancel-login")) {
            let cancelling=method==Some("cancel-login");
            let purpose=args.and_then(|a|crate::core_login::Intent::parse(a));
            let valid=main_request && if cancelling {args.is_some_and(Vec::is_empty)} else {purpose.is_some()};
            let outcome = (|| -> Result<Option<Value>, RpcError> {
                if !valid { return Err(("BAD_ARGUMENTS", "Invalid sign-in intent.", false)); }
                if method == Some("cancel-login") {
                    let active = login.as_ref().ok_or(("NOT_SIGNING_IN", "No sign-in is running.", false))?;
                    active.cancel();
                    return Ok(Some(json!({"cancelling":true})));
                }
                if !crate::core_login::backend_available() {
                    return Err(("AUTH_BACKEND_UNAVAILABLE", "Microsoft sign-in needs the separately installed Nexus Backend.", true));
                }
                if login.is_some() || install.is_some() || play.is_some() || launching.is_some() || offline_check.is_some() {
                    return Err(("PROFILE_BUSY", "Finish the active operation before signing in.", true));
                }
                if party.busy(){return Err(("PROFILE_BUSY","Leave Xbox Party before signing in.",true));}
                let current = crate::core_account::status(profile).map_err(|_|("ACCOUNT_UNAVAILABLE", "The local account could not be checked.", false))?;
                let intent=purpose.unwrap();
                let player=intent.player();
                if !intent.admits(&current) { return Err(("ACCOUNT_CHANGED", "The account changed before sign-in. No credentials were replaced.", false)); }
                if !player {
                    offline_accounts.observe(&current);
                    offline_accounts.settle(profile);
                } else if offline_accounts.pending() || !social.close_for_account_change() {
                    return Err(("PROFILE_BUSY","Finish the active account operation before changing the Xbox player.",true));
                }
                let market = data["settings"]["market"].as_str().unwrap_or("neutral");
                login = Some(crate::core_login::Login::start(profile, market, id, intent)
                    .map_err(|_|("AUTH_BROWSER_UNAVAILABLE", "The selected installed sign-in browser could not start. No replacement was selected.", true))?);
                if !player { offline_confirmation.clear(); library_jobs.clear(); content.invalidate_store(); }
                data["auth"] = current;
                data["auth"]["running"]=true.into();
                data["auth"]["note"]=if player {"Starting Xbox player sign-in…"}else{"Starting Microsoft sign-in..."}.into();
                Ok(None)
            })();
            match outcome {
                Ok(result) => {
                    seq += 1;
                    send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                    if let Some(result) = result { send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?; }
                }
                Err((code,message,retryable)) => send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":code,"message":message,"retryable":retryable}}))?,
            }
            continue;
        }
        if let Some(active) = login.as_ref() {
            if shutdown_request {
                active.cancel(); shutdown_after_install = Some(id.to_owned()); continue;
            }
            if method != Some("get-snapshot") {
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{
                    "code":"PROFILE_BUSY","message":"Finish or cancel Microsoft sign-in first.","retryable":true}}))?;
                continue;
            }
        }
        if method==Some(game_removal::DOWNLOAD_OPTIONS) {
            let task=args.filter(|a|main_request&&a.len()==1).and_then(|a|a[0].as_str());
            let scope=task.and_then(|task|{
                let row=data["downloads"].as_array()?.iter().find(|row|row["id"]==task && row["kind"]=="install" && row["gameId"].is_null()
                    && matches!(row["status"].as_str(),Some("running"|"queued"|"paused")))?;
                let path=row["destination"].as_str()?;
                let blocked=play.is_some()||launching.is_some()||install.as_ref().is_some_and(|active|!active.owns(task))||cancel_download.is_some()
                    ||vc.is_some()||components.applying()||runtime_import.busy();
                Some((task.to_owned(),path.to_owned(),!blocked&&install.is_none()&&crate::core_queue_history::interrupted_base(row),!blocked))
            });
            if let Some((task,path,dismiss,delete))=scope.filter(|_|removal_preview.is_none()) {
                let profile=profile.to_owned();
                match std::thread::Builder::new().name("nexus-download-review".into()).spawn(move||Ok(game_removal::download_options(&profile,&task,&path,dismiss,delete))) {
                    Ok(worker)=>{removal_preview=Some((id.to_owned(),true,worker));continue;},
                    Err(_)=>(),
                }
            }
            send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"DOWNLOAD_REVIEW_UNAVAILABLE","message":"The download folder could not be reviewed. Try again shortly.","retryable":true}}))?;continue;
        }
        if method==Some("cancel-download") && args.is_some_and(|a|a.get(1).and_then(Value::as_str)==Some("dismiss-checkpoint")) {
            let result=(||->io::Result<&str>{
                let [task,_,path,review]=args.filter(|_|main_request).map(Vec::as_slice).ok_or_else(||invalid("Invalid download dismissal"))? else{return Err(invalid("Invalid download dismissal"));};
                let (Some(task),Some(path),Some(review))=(task.as_str(),path.as_str(),review.as_str())else{return Err(invalid("Invalid download dismissal"));};
                if install.is_some()||cancel_download.is_some()||launching.is_some()||play.is_some()||vc.is_some()||components.applying()||runtime_import.busy() {
                    return Err(invalid("Finish the active operation before removing this download entry"));
                }
                if !data["downloads"].as_array().into_iter().flatten().any(|row|row["id"]==task&&row["destination"]==path&&crate::core_queue_history::interrupted_base(row)) {
                    return Err(invalid("The interrupted download is no longer available"));
                }
                crate::core_queue_history::dismiss_interrupted(profile,task,path,review)?;
                Ok(task)
            })();
            match result {
                Ok(task)=>{
                    let rows=data["downloads"].as_array_mut().ok_or_else(||invalid("Invalid install queue"))?;
                    rows.retain(|row|row["id"]!=task);
                    waiting.project(rows);
                    seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":{"removedFromDownloads":true,"keptFiles":true}}))?;
                }
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"DOWNLOAD_DISMISS_UNAVAILABLE","message":error.to_string(),"retryable":true}}))?,
            }
            continue;
        }
        if method==Some("cancel-download") && args.is_some_and(|a|a.get(1)==Some(&json!("delete-files"))) {
            let outcome=(||->io::Result<Option<(String,std::sync::mpsc::Receiver<bool>,Option<(String,String)>)>>{
                let a=args.filter(|v|main_request&&v.len()==3).ok_or_else(||invalid("Invalid download deletion request"))?;
                let task=a[0].as_str().ok_or_else(||invalid("Invalid download identity"))?;
                let review=a[2].as_str().ok_or_else(||invalid("Review download deletion again"))?;
                if play.is_some()||launching.is_some()||cancel_download.is_some()||vc.is_some()||login.is_some()||components.applying()||runtime_import.busy() {
                    return Err(invalid("Finish the current operation before deleting a download"));
                }
                let row=data["downloads"].as_array().into_iter().flatten().find(|row|row["id"]==task&&row["kind"]=="install"&&row["gameId"].is_null()
                    && matches!(row["status"].as_str(),Some("running"|"queued"|"paused"))).ok_or_else(||invalid("This is not an incomplete standalone download"))?;
                let (path,stamp)=game_removal::download_delete_options(profile,task)?;
                if stamp!=review || row["destination"].as_str().map(Path::new)!=Some(path.as_path()) {return Err(invalid("The download folder changed. Reopen the confirmation."));}
                if let Some(active)=install.as_ref() {
                    if !active.owns(task){return Err(invalid("Wait for the current transfer to finish"));}
                    let reply=active.cancel_keep().ok_or_else(||invalid("The download could not be stopped"))?;
                    return Ok(Some((id.into(),reply,Some((task.into(),stamp)))));
                }
                if row["recovered"]!=true && row["queuedRecovery"]!=true {return Err(invalid("The download no longer has a paused checkpoint"));}
                waiting.cancel_queued_checkpoint(task)?;
                game_removal::delete_download(profile,task,&stamp)?;
                Ok(None)
            })();
            match outcome {
                Ok(Some(job))=>cancel_download=Some(job),
                Ok(None)=>{
                    let task=&args.unwrap()[0];let rows=data["downloads"].as_array_mut().ok_or_else(||invalid("Invalid install queue"))?;
                    rows.retain(|row|row["id"]!=*task);waiting.refresh_checkpoints(profile,rows)?;waiting.project(rows);
                    seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":{"cancelled":true,"keptFiles":false}}))?;
                }
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"DOWNLOAD_DELETE_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,
            }
            continue;
        }
        if method == Some("cancel-download") {
            let recovery_only=args.is_some_and(|args|args.len()==3 && args[2]=="queued-resume");
            let task = args.filter(|args| main_request && (args.len()==2 || recovery_only) && args[1]=="keep")
                .and_then(|args| args[0].as_str());
            match task.map(|task|if recovery_only {waiting.cancel_queued_checkpoint(task)}else{waiting.cancel(task)}).transpose() {
                Ok(Some(true))=>{
                    let rows=data["downloads"].as_array_mut().ok_or_else(||invalid("Invalid install queue"))?;
                    waiting.refresh_checkpoints(profile,rows)?;waiting.project(rows);
                    seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":{"cancelled":true,"keptFiles":true}}))?;
                    continue;
                }
                Err(error)=>{
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"INSTALL_QUEUE_UNAVAILABLE","message":error.to_string(),"retryable":true}}))?;
                    continue;
                }
                _=>(),
            }
            let accepted = task.filter(|_|!recovery_only).and_then(|task| install.as_ref().filter(|job| job.owns(task) && cancel_download.is_none()))
                .and_then(crate::core_install_queue::Queue::cancel_keep);
            if let Some(reply) = accepted { cancel_download = Some((id.to_owned(), reply,None)); }
            else {
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{
                    "code":"INSTALL_CONTROL_UNAVAILABLE","message":"Only a waiting installation or an active transfer can be cancelled, keeping its files.","retryable":false}}))?;
            }
            continue;
        }
        if method == Some("update-installed-game") {
            let result = (|| -> io::Result<Value> {
                let game = args.filter(|a| main_request && a.len()==1).and_then(|a| a[0].as_str()).ok_or_else(|| invalid("Choose an installed game"))?;
                if launching.is_some() || login.is_some() || vc.is_some() || content.busy()
                    || components.applying() || runtime_import.busy() || runtime_probe.is_some() || vc_probe.busy() || cancel_download.is_some() {
                    return Err(invalid("Finish the active game or launcher operation before updating"));
                }
                let account=crate::core_install_queue::waiting::Waiting::account(&data["auth"])
                    .ok_or_else(||invalid("Sign in before updating an installed game"))?;
                waiting.attach(profile)?;
                let rows=data["downloads"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                let row=waiting.enqueue_update(profile,game,data["settings"]["market"].as_str().unwrap_or("neutral"),account,install.as_ref(),rows)?;
                Ok(json!({"id":row["id"],"status":"queued"}))
            })();
            match result {
                Ok(result) => {
                    waiting.project(data["downloads"].as_array_mut().ok_or_else(||invalid("Invalid install queue"))?);
                    seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?;
                },
                Err(error) => send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"GAME_UPDATE_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,
            }
            continue;
        }
        if method==Some("install-game-content") {
            let outcome=(||->io::Result<Value> {
                let args=args.filter(|a|main_request&&a.len()==2).ok_or_else(||invalid("Choose an installed game and licensed add-on"))?;
                let parent=args[0].as_str().ok_or_else(||invalid("Invalid content parent"))?;
                let product=args[1].as_str().filter(|s|crate::core_entitlements::product_id(s)).ok_or_else(||invalid("Invalid add-on product"))?;
                if launching.is_some()||login.is_some()||vc.is_some()||cancel_download.is_some()||content.busy()
                    ||components.applying()||runtime_import.busy()||runtime_probe.is_some()||vc_probe.busy() {
                    return Err(invalid("Finish the active operation before installing content"));
                }
                let account=crate::core_install_queue::waiting::Waiting::account(&data["auth"])
                    .ok_or_else(||invalid("Sign in before installing add-ons"))?;
                let configured=data["settings"]["market"].as_str().unwrap_or("neutral");
                let verified=match content.cached(profile,parent,configured,account) {
                    Some(plan)=>Some(plan.package(product).ok_or_else(||invalid("Choose a verified licensed add-on from Manage content."))?),
                    None if install.is_some()||play.is_some()=>return Err(invalid("Open Manage content again to verify this game and add-on before adding it to the queue.")),
                    None=>None,
                };
                waiting.attach(profile)?;
                let rows=data["downloads"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                let row=waiting.enqueue_content(profile,parent,product,configured,account,verified,install.as_ref(),rows)?;
                Ok(json!({"id":row["id"],"status":"queued"}))
            })();
            match outcome {
                Ok(result)=>{
                    waiting.project(data["downloads"].as_array_mut().ok_or_else(||invalid("Invalid install queue"))?);
                    seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?;
                }
                Err(e)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"CONTENT_INSTALL_UNAVAILABLE","message":e.to_string(),"retryable":true}}))?,
            }
            continue;
        }
        if let Some(operation @ ("start-install" | "pause-download" | "resume-download")) = method {
            let bad = ("BAD_ARGUMENTS", "Choose a valid Store package or current installation.", false);
            let result = (|| -> Result<Value, RpcError> {
                let args = args.filter(|_| main_request).ok_or(bad)?;
                if operation == "start-install" {
                    let configured = data["settings"]["market"].as_str().unwrap_or("neutral");
                    let selection = crate::core_install_queue::Selection::parse(args, configured).ok_or(bad)?;
                    if login.is_some() || vc.is_some() || components.applying() || runtime_import.busy() {
                        return Err(("INSTALL_BUSY", "Another operation is active.", true));
                    }
                    let account=crate::core_install_queue::waiting::Waiting::account(&data["auth"])
                        .ok_or(("INSTALL_ACCOUNT_REQUIRED","Sign in before adding a game to the install queue.",false))?;
                     if play.is_some() && !install_previews.permits(profile,&args[0],configured,account) {
                         return Err(install_preview::NEED_CURRENT_PREVIEW);
                    }
                    waiting.attach(profile).map_err(|_|("INSTALL_QUEUE_UNAVAILABLE","The saved install queue could not be opened.",true))?;
                    let rows=data["downloads"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                    let row=waiting.enqueue(selection,configured,account,install.as_ref(),rows)
                        .map_err(|error|match error.kind(){
                            io::ErrorKind::AlreadyExists=>("INSTALL_ALREADY_QUEUED","This game is already in the install queue.",false),
                            io::ErrorKind::WouldBlock=>("INSTALL_QUEUE_FULL","The install queue is full. Cancel an installation before adding another.",false),
                            _=>("INSTALL_FAILED","Could not add the game to the install queue.",true),
                        })?;
                    Ok(json!({"id":row["id"],"status":"queued"}))
                } else {
                    let [task] = args.as_slice() else { return Err(bad) };
                    let task = task.as_str().ok_or(bad)?;
                    if operation == "resume-download" && !install.as_ref().is_some_and(|active|active.owns(task)) {
                        let configured=data["settings"]["market"].as_str().unwrap_or("neutral");
                        if launching.is_some() || login.is_some() || vc.is_some() || components.applying() || runtime_import.busy() {
                            return Err(("INSTALL_BUSY", "Finish the active launcher operation before resuming this download.", true));
                        }
                        match waiting.resume(task,configured,&data["auth"]) {
                            Ok(true)=>return Ok(json!({"accepted":true,"recovery":true,"queued":true})),
                            Ok(false)=>(),
                            Err(_)=>return Err(("INSTALL_RESUME_UNAVAILABLE","Sign in to the original Store account and select the original market before resuming this waiting installation.",false)),
                        }
                        let account=crate::core_install_queue::waiting::Waiting::account(&data["auth"])
                            .ok_or(("INSTALL_RESUME_UNAVAILABLE","Sign in before resuming a saved download.",false))?;
                        let rows=data["downloads"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                        waiting.enqueue_checkpoint(profile,task,configured,account,install.as_ref(),rows)
                            .map_err(|error|match error.kind(){
                                io::ErrorKind::AlreadyExists=>("INSTALL_ALREADY_QUEUED","This download is already in the install queue.",false),
                                io::ErrorKind::WouldBlock=>("INSTALL_QUEUE_FULL","The install queue is full. Cancel an installation before resuming another.",true),
                                _=>("INSTALL_RESUME_UNAVAILABLE","No matching resumable checkpoint is available for the current Store market.",false),
                            })?;
                        return Ok(json!({"accepted":true,"recovery":true,"queued":true}));
                    }
                    let active = install.as_ref().filter(|job| job.owns(task))
                        .ok_or(("INSTALL_NOT_RUNNING", "That installation is not running.", false))?;
                    if !active.pause(operation == "pause-download") {
                        return Err(("INSTALL_CONTROL_UNAVAILABLE", "The installation cannot change state now.", true));
                    }
                    Ok(json!({"accepted":true}))
                }
            })();
            match result {
                Ok(result) => {
                    if operation=="start-install" || result["queued"]==true {
                        waiting.project(data["downloads"].as_array_mut().ok_or_else(||invalid("Invalid install queue"))?);
                        seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                    }
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?;
                }
                Err((code,message,retryable)) => send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":code,"message":message,"retryable":retryable}}))?,
            }
            continue;
        }
        if matches!(method,Some("game-runtime-readiness"|"game-launch-options")) {
            let options=method==Some("game-launch-options");
            let game_id=args.filter(|a|main_request&&a.len()==1).and_then(|a|a[0].as_str());
            let fresh=snapshot(profile)?;
            let game=game_id.and_then(|id|fresh["games"].as_array()?.iter().find(|g|g["id"]==id)).cloned();
            if let Some(game)=game {
                let settings=fresh["settings"].clone();let runtime=runtime.clone();let profile=profile.to_path_buf();
                let key=json!([game,settings,data["runtime"]]);
                let probe=if options{&mut vc_probe}else{&mut readiness_probe};
                let stale=probe.request(id,key,move||{
                    if options {return crate::core_vc_runtime::options(&profile,&game,runtime.is_some());}
                    match runtime {
                        Some(runtime)=>json!(runtime.ready_for(&profile,&game,settings["market"].as_str().unwrap_or("neutral"))),
                        None=>match crate::core_play::shared_readiness(&profile,&game,&settings) {
                            Ok(())=>json!(true),Err(reason)=>json!({"ready":false,"reason":reason}),
                        },
                    }
                });
                for request in stale {send(json!({"v":wire::VERSION,"kind":"response","id":request,"ok":true,"result":{"superseded":true}}))?;}
            }else{send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"GAME_NOT_FOUND","message":"The game is no longer in this library.","retryable":false}}))?;}
            continue;
        }
        if method==Some("install-game-vc-runtime"){
            let outcome=(||->io::Result<crate::core_vc_runtime::Operation>{
                let game_id=args.filter(|a|main_request&&a.len()==1).and_then(|a|a[0].as_str()).ok_or_else(||invalid("Choose a valid installed game"))?;
                if play.is_some()||launching.is_some()||install.is_some()||login.is_some(){return Err(invalid("Finish the active game, installation or sign-in first"));}
                if data["gameOperation"]["cloudSaveWarning"].is_string()&&data["cloudSaveWarningAcknowledged"]!=true{return Err(invalid("Review the cloud-save warning before starting another operation"));}
                let fresh=snapshot(profile)?;let game=fresh["games"].as_array().and_then(|rows|rows.iter().find(|g|g["id"]==game_id)).cloned().ok_or_else(||invalid("Game not found in this profile"))?;
                Ok(crate::core_vc_runtime::Operation::start(profile,id,game))
            })();
            match outcome{Ok(job)=>{data["gameOperation"]=job.projection();vc=Some(job);seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;},Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"VC_INSTALL_UNAVAILABLE","message":error.to_string(),"retryable":false}}))?,}continue;
        }
        if matches!(method,Some("launch-game"|"cancel-game")){
            let mut preempted=None;
            let outcome=(||->io::Result<Option<Value>>{
                let values=args.filter(|_|main_request).ok_or_else(||invalid("Invalid game session request"))?;
                if method==Some("launch-game"){
                    let game_id=values.first().filter(|_|matches!(values.len(),1..=3)).and_then(Value::as_str).ok_or_else(||invalid("Invalid game identity"))?;
                    let confirm_battleye_install=match values.get(2) {
                        None=>false,
                        Some(value) if value=="install-battleye-lutris"=>true,
                        _=>return Err(invalid("Invalid game prerequisite confirmation")),
                    };
                    let steam=values.get(1).filter(|value|!(confirm_battleye_install && value.is_null())).map(crate::steam_context::Steam::from_value).transpose()?;
                    if play.is_some()||launching.is_some()||login.is_some()||vc.is_some()||cancel_download.is_some(){return Err(invalid("Another game, cancellation or account operation is active"));}
                     if data["downloads"].as_array().into_iter().flatten().any(|row|row["gameId"]==game_id && row["kind"]=="update"
                         && matches!(row["status"].as_str(),Some("queued"|"running"|"paused"))) {
                         return Err(invalid("Finish or cancel this game's update before playing."));
                     }
                     if data["downloads"].as_array().into_iter().flatten().any(|row|row["gameId"]==game_id && row["kind"]=="content"
                         && (row["waiting"]==true || install.as_ref().is_some_and(|job| row["id"].as_str().is_some_and(|task|job.owns(task))))
                         && matches!(row["status"].as_str(),Some("queued"|"running"|"paused"))) {
                         return Err(invalid("Finish or cancel this game's add-on download before playing."));
                     }
                    if data["gameOperation"]["cloudSaveWarning"].is_string()&&data["cloudSaveWarningAcknowledged"]!=true{return Err(invalid("Review the cloud-save warning before starting another game."));}
                    let game=data["games"].as_array().and_then(|a|a.iter().find(|g|g["id"]==game_id)).cloned().ok_or_else(||invalid("Game not found in this profile"))?;
                    if offline_check.is_some() || offline_accounts.pending() {
                        return Err(invalid("Wait for the offline-permission check, or refresh your Store account before playing."));
                     }
                     if paused_handoff.is_some() || parked_update.is_some() {
                         return Err(invalid("Wait for the paused download to hand off to the queued update, then try Play again."));
                     }
                     let download=install.as_ref().map(|active|active.play_lease(&data["auth"],&game)
                          .ok_or_else(||invalid("This transfer is not ready to share the game session. Wait and try Play again."))).transpose()?;
                     let cancelled_check=game_updates.take().map(|mut check|{
                         let drain=check.preempt(&mut data);
                         preempted=Some(check.request.clone());
                         drain
                     });
                      let job=crate::core_launch::Preparing::start(profile,game,data["settings"].clone(),runtime.clone(),steam,connectivity.clone(),download,cancelled_check,confirm_battleye_install);
                    launching=Some((id.to_owned(),game_id.to_owned(),job));data["cloudSaveWarningAcknowledged"]=false.into();data["gameOperation"]=json!({"requestId":id,"gameId":game_id,"kind":"launch","status":"preparing"});Ok(None)
                }else{
                    if values.len()>1||values.first().is_some_and(|token|!token.is_string()||token!=&data["gameOperation"]["requestId"]){return Err(invalid("The captured game operation changed. This Stop was not applied."));}
                    if let Some(job)=&vc{job.cancel();data["gameOperation"]["status"]="stopping".into();return Ok(Some(json!({"cancelling":true})));}
                    if let Some((_,_,job))=&launching{job.cancel();data["gameOperation"]["status"]="stopping".into();return Ok(Some(json!({"cancelling":true})));}
                    let active=play.as_mut().ok_or_else(||invalid("No game is running"))?;
                     catalog_jobs.cancel_achievements();active.stop()?;
                    let mut terminal=active.projection();terminal["status"]="complete".into();terminal["phase"]="The game was stopped. Forced shutdown may leave unsynchronized saves.".into();if data["gameOperation"]["cloudSaveWarning"]!=terminal["cloudSaveWarning"]{data["cloudSaveWarningAcknowledged"]=false.into();}data["gameOperation"]=terminal;play.take();Ok(Some(json!({"stopped":true})))
                }
            })();
            if let Some(check)=preempted {
                send(json!({"v":wire::VERSION,"kind":"response","id":check,"ok":true,"result":{"cancelled":true,"preempted":true}}))?;
            }
            match outcome{
                Ok(result)=>{seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;if let Some(result)=result{send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?;}}
                Err(error)=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":if method==Some("cancel-game"){"GAME_STOP_FAILED"}else{"GAME_LAUNCH_FAILED"},"message":error.to_string(),"retryable":false}}))?,
            }continue;
        }
        if method == Some("install-plan") {
            let product = args.filter(|values| main_request && values.len() == 1)
                .and_then(|values| values[0].as_str()).filter(|id| crate::core_entitlements::product_id(id));
            let configured = data["settings"]["market"].as_str().unwrap_or("neutral");
            let outcome = product.ok_or(("BAD_ARGUMENTS", "Invalid Store product ID.", false)).and_then(|offer| {
                if observed_preview.is_some() {
                    return Err(("PROFILE_BUSY", "An installation plan is already being checked. Try again shortly.", true));
                }
                if play.is_some() {
                    let account=crate::core_install_queue::waiting::Waiting::account(&data["auth"]);
                    if let Some(plan)=install_previews.during_play(profile,offer,configured,account) {return Ok(Some(plan));}
                }
                if play.is_some() || install.is_some() {
                    observed_preview=Some((id.to_owned(),install_preview::ObservedPreview::start(profile,configured,offer)?));
                    return Ok(None);
                }
                install_previews.remove(offer);
                let (plan, verified_account)=install_preview::read(profile,configured,offer)?;
                install_previews.remember(verified_account,configured,&plan);
                Ok(Some(plan))
            });
            match outcome {
                Ok(Some(result)) => send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?,
                Ok(None) => (),
                Err((code,message,retryable)) => send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":code,"message":message,"retryable":retryable}}))?,
            }
            continue;
        }
        if method == Some("account-library") {
            let market = data["settings"]["market"].as_str().unwrap_or("neutral");
            let Some(args) = args.filter(|_| main_request) else {
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{
                    "code":"BAD_ARGUMENTS","message":"Invalid account Library request.","retryable":false}}))?;
                continue;
            };
            if library_jobs.busy() {
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{
                    "code":"PROFILE_BUSY","message":"The Library is already loading another page. Try again.","retryable":true}}))?;
                continue;
            }
            match library_jobs.start(profile, market, args, id) {
                Ok(())=>(),
                Err(error)=>{
                    let (code,message,retryable)=read_jobs::library_error(error);
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":code,"message":message,"retryable":retryable}}))?;
                }
            }
            continue;
        }
        if method == Some("store-access") {
            let ids = args.filter(|args| main_request && args.len() == 1).and_then(|args| args[0].as_array())
                .filter(|ids| ids.len() <= 24).and_then(|ids| {
                    ids.iter().map(|value| value.as_str().filter(|id| crate::core_entitlements::product_id(id)).map(str::to_owned)).collect::<Option<Vec<_>>>()
                });
            let market = data["settings"]["market"].as_str().unwrap_or("neutral");
            if let Err((code,message,retryable)) = ids.ok_or(("BAD_ARGUMENTS", "Invalid Store product list.", false))
                .and_then(|ids| library_jobs.start_access(profile, market, ids, id)) {
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":code,"message":message,"retryable":retryable}}))?;
            }
            continue;
        }
        let valid_request = main_request && (shutdown_request || args.is_some_and(Vec::is_empty));
        if method == Some(crate::domain::wire::SET_SIGNIN_BROWSER) {
            let key = args.filter(|a| main_request && a.len()==1).and_then(|a|a[0].as_str());
            let result = (|| -> Result<Value, RpcError> {
                let key=key.ok_or(("BAD_ARGUMENTS","Choose an installed browser from the list.",false))?;
                if install.is_some() || play.is_some() {return Err(("PROFILE_BUSY","Finish the active operation first.",true));}
                crate::core_login_browser::save(profile,key).map_err(|_|("BROWSER_UNAVAILABLE","The chosen browser is unavailable or unsupported. No replacement was selected.",false))
            })();
            match result {
                Ok(browser) => {
                    data["credentialStore"] = snapshot(profile)?["credentialStore"].clone();
                    seq+=1;
                    send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":browser}))?;
                }
                Err((code,message,retryable)) => send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":code,"message":message,"retryable":retryable}}))?,
            }
            continue;
        }
        if method == Some(crate::domain::wire::CREDENTIAL_PROVIDER_STATUS) {
            if !valid_request {
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"BAD_ARGUMENTS","message":"This check takes no arguments.","retryable":false}}))?;
                continue;
            }
            let health = crate::core_account::provider_status(profile);
            if data["credentialStore"]["availability"] != health["availability"] || data["credentialStore"]["healthCode"] != health["code"] {
                data["credentialStore"]["availability"] = health["availability"].clone();
                data["credentialStore"]["healthCode"] = health["code"].clone();
                seq += 1;
                send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
            }
            send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":health}))?;
            continue;
        }
        if method == Some(crate::domain::wire::SET_LIBRARY_FILTERS) {
            match library_filters::save(profile, args.filter(|_| main_request).map(Vec::as_slice)) {
                Ok(filters) => {
                    data["settings"]["libraryFilters"] = filters.clone();
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":filters}))?;
                }
                Err((code,message,retryable)) => send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":code,"message":message,"retryable":retryable}}))?,
            }
            continue;
        }
        if method == Some(crate::domain::wire::SET_STORE_MARKET) {
            let outcome = (|| -> Result<String, RpcError> {
                let bad = ("BAD_ARGUMENTS", "Enter a two-letter Store region or neutral.", false);
                let [previous, new] = args.filter(|_| main_request).map(Vec::as_slice).ok_or(bad)? else { return Err(bad) };
                let previous = previous.as_str().filter(|s| *s == "neutral" || crate::core_entitlements::market_code(s)).ok_or(bad)?;
                let new = new.as_str().and_then(crate::core_market::normalized).ok_or(bad)?;
                if install.is_some() || play.is_some() { return Err(("PROFILE_BUSY", "Stop the running game or installation before changing the Store region.", true)); }
                crate::core_market::save(profile, previous, &new).map_err(|error| match error.kind() {
                    io::ErrorKind::AlreadyExists => ("STALE", "The Store region changed. Check it before saving again.", true),
                    io::ErrorKind::WouldBlock => ("PROFILE_BUSY", "The launcher profile is busy. Try again later.", true),
                    _ => ("PREFERENCE_UNAVAILABLE", "Could not save the Store region.", false),
                })?;
                Ok(new)
            })();
            let current = match &outcome {
                Ok(market) => Some(Value::from(market.as_str())),
                Err(("STALE", _, _)) => snapshot(profile).ok().map(|s| s["settings"]["market"].clone()),
                _ => None,
            };
            if let Some(current) = current.filter(|m| *m != data["settings"]["market"]) {
                library_jobs.clear();
                content.invalidate_store();
                data["settings"]["market"] = current;
                seq += 1;
                send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
            }
            match outcome {
                Ok(market) => send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":{"market":market}}))?,
                Err((code,message,retryable)) => send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":code,"message":message,"retryable":retryable}}))?,
            }
            continue;
        }
        if method == Some(crate::domain::wire::FINISH_LOCAL_SETUP) {
            let choice=match args.filter(|_|main_request).map(Vec::as_slice) {
                Some([])=>Some(None),
                Some([Value::String(path)]) if crate::platform::chooser::valid_path(path)=>Some(Some(path.as_str())),
                _=>None,
            };
            let outcome=if let Some(choice)=choice {
                if login.is_some()||play.is_some()||launching.is_some()||install.is_some()||runtime_import.busy()||components.applying() {
                    Err(("PROFILE_BUSY","Finish the active launcher operation before saving setup".to_owned(),true))
                } else {finish_setup(profile,choice).map_err(|error|("SETUP_NOT_SAVED",error.to_string(),error.kind()==io::ErrorKind::WouldBlock))}
            } else {Err(("BAD_ARGUMENTS","Choose one absolute games folder.".to_owned(),false))};
            match outcome {
                Ok(libraries)=>{
                    if let Some(root)=crate::core_game_libraries::default_path(&libraries) {data["settings"]["installRoot"]=json!(root);}
                    data["settings"]["firstRunCompleted"]=true.into();data["gameLibraries"]=libraries;
                    seq+=1;
                    send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":data["settings"]}))?;
                }
                Err((code,message,retryable))=>send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":code,"message":message,"retryable":retryable}}))?,
            }
            continue;
        }
        if valid_request && method == Some("shutdown") {
            if let Some(session) = play.as_mut() {
                if session.stop().is_err() {
                    send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{
                        "code":"GAME_STOP_FAILED","message":"The game has not exited yet.","retryable":true}}))?;
                    continue;
                }
                let mut terminal=session.projection();terminal["status"]="complete".into();if data["gameOperation"]["cloudSaveWarning"]!=terminal["cloudSaveWarning"]{data["cloudSaveWarningAcknowledged"]=false.into();}data["gameOperation"]=terminal;play.take();
                seq+=1;send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
            }
            if data["gameOperation"]["cloudSaveWarning"].is_string()&&data["cloudSaveWarningAcknowledged"]!=true{
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{"code":"CLOUD_SAVE_WARNING","message":"Cloud upload completion was not confirmed. Review the warning before closing.","retryable":false}}))?;continue;
            }
            // Play and a standalone transfer may coexist. Settle Play and
            // surface any cloud warning before waiting only on transfers/jobs.
            if let Some(active) = install.as_ref() {
                active.drain();
                shutdown_after_install = Some(id.to_owned());
                continue;
            }
            if update_preview.busy(){update_preview.cancel();shutdown_after_install=Some(id.to_owned());continue;}
            // Cancel and reap backend helpers; detach only pure catalog work.
            for response in library_jobs.abandon_replies(){send(response)?;}
            if let Some(active)=game_updates.as_ref(){active.cancel();shutdown_after_install=Some(id.to_owned());continue;}
            if let Some(active)=vc.as_ref(){active.cancel();shutdown_after_install=Some(id.to_owned());continue;}
            if party.busy(){party.leave_for_quit();shutdown_after_install=Some(id.to_owned());continue;}
            if diagnostic_save.is_some()||steam.busy()||components.busy()||runtime_import.busy()||content.busy()||offline_check.is_some(){shutdown_after_install=Some(id.to_owned());continue;}
        }
        if valid_request && method == Some("account-refresh") {
            profiles.refresh();
            let account = crate::core_account::status(profile);
            let ok = account.is_ok();
            if login.is_none() {
                if let Ok(account)=&account {offline_accounts.observe(account);}
                offline_accounts.settle(profile);
            }
            if !account.as_ref().is_ok_and(|current| current["stored"] == true
                && current["username"] == data["auth"]["username"]) {
                library_jobs.clear();
                content.invalidate_store();
            }
            if account.as_ref().ok().and_then(crate::core_offline_status::owner)!=crate::core_offline_status::owner(&data["auth"]) {
                offline_confirmation.clear();
            }
            data["auth"] = account.unwrap_or_else(|_| json!({"stored":null,"running":false,
                "note":"The launcher could not read its local encrypted account profile."}));
            if party_supported {party.poll(&data["auth"]);data["partyVoice"]=party.view();}
            if let Some(session) = play.as_mut() { session.check_invite_owner(&data["auth"]); }
            seq += 1;
            send(json!({"v":wire::VERSION,"kind":"event","seq":seq,"target":"main","name":"snapshot","data":data}))?;
            if ok {
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":data["auth"]}))?;
            } else {
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,"error":{
                    "code":"PORTABLE_ACCOUNT_UNAVAILABLE","message":"The launcher could not read its local encrypted account profile.","retryable":false}}))?;
            }
            continue;
        }
        let result = match (valid_request, method) {
            (true, Some("get-snapshot")) => data.clone(),
            (true, Some("shutdown")) => json!({"stopping": true, "pending": [], "saved": true}),
            _ => {
                let code = if matches!(method, Some("get-snapshot" | "shutdown" | "account-refresh")) { "BAD_ARGUMENTS" } else { "NOT_IMPLEMENTED" };
                send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":false,
                    "error":{"code":code,"message":"This request is not accepted by the Rust Core.","retryable":false}}))?;
                continue;
            }
        };
        send(json!({"v":wire::VERSION,"kind":"response","id":id,"ok":true,"result":result}))?;
        if method == Some("shutdown") { return Ok(()); }
    }
}

#[cfg(test)]
mod account_capability_tests {
    use super::*;

    #[test]
    fn setup_survives_restart_without_writing_state_credentials_or_games() {
        use std::os::unix::fs::symlink;
        let slot = tempfile::Builder::new().prefix("setup-").tempdir_in(profiles_root()).unwrap();
        let profile = slot.path().join("service");
        assert_eq!(snapshot(&profile).unwrap()["settings"]["firstRunCompleted"], false);
        assert!(!profile.exists());
        finish_setup(&profile,None).unwrap();
        finish_setup(&profile,None).unwrap();
        assert_eq!(snapshot(&profile).unwrap()["settings"]["firstRunCompleted"], true);
        assert_eq!(snapshot(&profile).unwrap()["settings"]["installRoot"], json!(profile.join("Games")));
        assert_eq!(crate::core_account::status(&profile).unwrap()["stored"], false);
        assert_eq!(profile.read_dir().unwrap().count(), 1);
        let foreign = tempfile::tempdir().unwrap();
        let other = tempfile::Builder::new().prefix("setup-foreign-").tempdir_in(profiles_root()).unwrap();
        symlink(foreign.path(), other.path().join("service")).unwrap();
        assert!(finish_setup(&other.path().join("service"),None).is_err());
        assert_eq!(foreign.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn first_run_setup_selects_an_existing_library_atomically_without_touching_its_games() {
        use std::os::unix::fs::symlink;
        let slot=tempfile::Builder::new().prefix("setup-choice-").tempdir_in(profiles_root()).unwrap();
        let profile=slot.path().join("service");
        let external=tempfile::tempdir().unwrap();
        let folder=external.path().join("Games & Archive");std::fs::create_dir(&folder).unwrap();
        let marker=folder.join("existing-game.sav");std::fs::write(&marker,b"fixture only").unwrap();
        let alias=external.path().join("alias");symlink(&folder,&alias).unwrap();
        for forbidden in [alias,external.path().join("missing"),profile.join("portable-sdk"),PathBuf::from("/")] {
            assert!(finish_setup(&profile,forbidden.to_str()).is_err(),"{}",forbidden.display());
            assert!(!profile.exists());
        }
        let view=finish_setup(&profile,folder.to_str()).unwrap();
        assert_eq!(crate::core_game_libraries::default_path(&view),folder.to_str());
        let state=snapshot(&profile).unwrap();
        assert_eq!(state["settings"]["firstRunCompleted"],true);
        assert_eq!(state["settings"]["installRoot"],json!(folder));
        assert_eq!(state["gameLibraries"],view);
        let owner=std::fs::metadata("/proc/self").unwrap().uid();let lease=profile_directory(&profile,owner).unwrap();
        let id=view["defaultId"].as_str().unwrap();
        let selected=crate::core_game_libraries::selected(&profile,&lease,owner,id,false).unwrap();
        let binding=selected.binding().unwrap();assert_eq!(selected.path,folder);
        assert!(!profile.join("Games").exists());assert!(!profile.join("portable-sdk").exists());
        assert!(!profile.join("launcher-state.json").exists());
        assert_eq!(profile.read_dir().unwrap().count(),1);
        assert!(finish_setup(&profile,external.path().to_str()).is_err(),"A setup replay must not change the library");
        assert_eq!(finish_setup(&profile,None).unwrap(),view);
        crate::core_game_libraries::change(&profile,"set-default-game-library","default").unwrap();
        let state=snapshot(&profile).unwrap();
        assert_eq!(state["settings"]["firstRunCompleted"],true);assert_eq!(state["settings"]["installRoot"],json!(profile.join("Games")));
        assert_eq!(crate::core_game_libraries::recorded(&profile,&lease,owner,&binding).unwrap().path,folder);
        assert_eq!(std::fs::read(marker).unwrap(),b"fixture only");assert_eq!(folder.read_dir().unwrap().count(),2);
        assert!(binding["marker"].is_string());
        eprintln!("[first-run-library] selected-default-persisted=true legacy-default-restored=true existing-receipt-keeps-folder=true no-game-or-auth-writes=true");
    }

    #[test]
    fn fresh_profile_offers_only_the_present_browser_without_initializing_the_store() {
        let fixture = tempfile::Builder::new().prefix("browser-capability-").tempdir_in(profiles_root()).unwrap();
        let profile = fixture.path().join("service");
        std::fs::create_dir(&profile).unwrap();
        let capabilities = snapshot(&profile).unwrap()["credentialStore"].clone();
        assert_eq!(capabilities["provider"], "portable");
        assert_eq!(capabilities["signIn"], if crate::core_login::available(&profile) { "available" } else { "unavailable" });
        if !crate::core_login::available(&profile) { assert_eq!(capabilities["reason"], "AUTH_BROWSER_NOT_SELECTED"); }
        assert_eq!(crate::core_account::status(&profile).unwrap()["stored"], false);
        assert!(profile.read_dir().unwrap().next().is_none(), "status must not initialize credentials");
    }
}

#[cfg(test)]
mod save_import_offer_tests {
    use super::*;

    #[test]
    fn automatic_steam_shortcut_requires_opt_in_and_new_ready_install() {
        let notice=json!({"id":"fixture-install","kind":"install","title":"Fixture game"});
        let mut snapshot=json!({"settings":{},"games":[{"id":"fixture-install","path":"/fixture/game","installState":"ready"}]});
        assert_eq!(auto_steam_install(&snapshot,&notice),None);
        snapshot["settings"][crate::core_settings::AUTO_STEAM]=true.into();
        assert_eq!(auto_steam_install(&snapshot,&notice),Some(("fixture-install","Fixture game")));
        for kind in ["update","content"] {
            let mut other=notice.clone();other["kind"]=kind.into();assert_eq!(auto_steam_install(&snapshot,&other),None);
        }
        snapshot["games"][0]["installState"]="interrupted".into();
        assert_eq!(auto_steam_install(&snapshot,&notice),None);
    }

    #[test]
    fn quitting_with_a_download_requires_consent_for_that_exact_worker() {
        assert_eq!(shutdown_consent(true,Some(&[]),None),Ok(()));
        assert_eq!(shutdown_consent(true,Some(&[]),Some("older")),Err(Some("older")));
        assert_eq!(shutdown_consent(true,Some(&[json!("older")]),Some("older")),Ok(()));
        assert_eq!(shutdown_consent(true,Some(&[json!("older")]),Some("newer")),Err(Some("newer")));
        assert_eq!(shutdown_consent(true,Some(&[json!("older")]),None),Ok(()));
        assert_eq!(shutdown_consent(false,Some(&[]),None),Err(None));
        assert_eq!(shutdown_consent(true,Some(&[json!("../../outside")]),None),Err(None));
    }

    #[test]
    fn automatic_save_import_preview_rejects_manual_and_repeat_requests() {
        assert!(automatic_save_import_preview(&[json!(true)], false).is_ok());
        assert!(automatic_save_import_preview(&[json!(true)], true).is_err());
        for invalid in [vec![], vec![json!(false)], vec![json!("true")], vec![json!(true), json!(true)]] {
            assert!(automatic_save_import_preview(&invalid, false).is_err());
        }
    }
}

#[cfg(test)]mod reviewed_frame_tests{use super::*;
 #[test]fn large_request_exception_is_only_main_owned_reviewed_text_shape(){let text="x".repeat(wire::CONTROL_LIMIT+1);let request=json!({"v":1,"kind":"request","window":"main","id":"fixture","method":"save-diagnostic-report","args":["00000000-0000-4000-8000-000000000000","/unexecuted-reviewed.txt",text]});let frame=wire::encode_frame(&request,wire::STREAM_LIMIT).unwrap();assert!(read_launcher_request(&mut std::io::Cursor::new(&frame)).is_ok());for patch in [json!({"window":"foreign"}),json!({"method":"update-settings"}),json!({"extra":"not admitted"})]{let mut bad=request.clone();for(k,v)in patch.as_object().unwrap(){bad[k]=v.clone();}let frame=wire::encode_frame(&bad,wire::STREAM_LIMIT).unwrap();assert!(matches!(read_launcher_request(&mut std::io::Cursor::new(frame)),Err(WireError::TooLarge{limit:wire::CONTROL_LIMIT,..})));}let mut bad=request;bad["args"][2]="x".repeat(crate::core_diagnostics::REPORT_LIMIT+1).into();let frame=wire::encode_frame(&bad,wire::STREAM_LIMIT).unwrap();assert!(read_launcher_request(&mut std::io::Cursor::new(frame)).is_err());let mut header=std::io::Cursor::new(((wire::STREAM_LIMIT+1)as u32).to_be_bytes());assert!(matches!(read_launcher_request(&mut header),Err(WireError::TooLarge{limit:wire::STREAM_LIMIT,..})));}
}
