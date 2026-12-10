//! Opt-in, account-free copy of an Electron game's active Proton prefix.
//! The old registry and prefixes are always input-only. Publication is no-replace;
//! the native profile changes only after the copies have been verified.
use crate::{
    core::{beneath, descend, directory, invalid, profile_directory, read_state},
    core_import::{carry_preferences, inspect, legacy_profile, legacy_state, save},
    core_prefix::{self, Identity},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::{CString, OsStr},
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{symlink, DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
};

pub(crate) const PREVIEW: &str = "preview-save-import";
pub(crate) const APPLY: &str = "apply-save-import";
pub(crate) const DISMISS: &str = "dismiss-save-import";
pub(crate) const CANCEL: &str = "cancel-save-import";
const MARKER: &str = ".nexus-runtime-family.json";
const PENDING: &str = ".nexus-pending-pfx";
const PENDING_RECEIPT: &str = ".nexus-pending-prefix-v1.json";
const PENDING_LIMIT: u64 = 8 * 1024 * 1024;

const MAX_GAMES: usize = 64;
const MAX_FILES: usize = 200_000;

fn owner() -> io::Result<u32> {
    Ok(fs::metadata("/proc/self")?.uid())
}
fn denied() -> io::Error {
    invalid(
        "An old game folder or saved data could not be safely verified. The originals were not changed.",
    )
}
fn absolute(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .skip(1)
            .all(|p| matches!(p, Component::Normal(_)))
}
fn open(path: &Path, private: Option<u32>) -> io::Result<File> {
    if !absolute(path) {
        return Err(denied());
    }
    let file = descend(
        directory(Path::new("/"))?,
        path.strip_prefix("/").map_err(|_| denied())?,
        None,
    )?;
    if let Some(uid) = private {
        trusted(&file.metadata()?, uid)?;
    }
    Ok(file)
}

fn legacy_container(path: &Path, uid: u32) -> io::Result<File> {
    let dir = open(path, None)?;
    crate::core::check_game_data_container(path, &dir.metadata()?, uid)?;
    Ok(dir)
}

fn confined_legacy_source(dir: &File, path: &Path, data: &Path, uid: u32) -> io::Result<bool> {
    let compat = legacy_container(path.parent().ok_or_else(denied)?, uid)?;
    let data = legacy_container(data, uid)?;
    let confined = crate::core::private_game_data(path, uid).and_then(|current| {
        Ok(Stamp::new(&current.metadata()?) == Stamp::new(&dir.metadata()?))
    }).unwrap_or(false);
    if !confined && (compat.metadata()?.mode() | data.metadata()?.mode()) & 0o020 != 0 {
        return Err(denied());
    }
    Ok(confined)
}
fn trusted(info: &fs::Metadata, uid: u32) -> io::Result<()> {
    if info.uid() != uid || info.mode() & 0o022 != 0 {
        Err(denied())
    } else {
        Ok(())
    }
}
fn child(parent: &File, leaf: &OsStr, uid: u32, create: bool) -> io::Result<File> {
    if create {
        match DirBuilder::new()
            .mode(0o700)
            .create(beneath(parent).join(leaf))
        {
            Ok(()) => parent.sync_all()?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
    }
    descend(parent.try_clone()?, Path::new(leaf), Some(uid))
}
fn entry_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[derive(Clone)]
struct Locations {
    home: PathBuf,
    config: PathBuf,
    dest: PathBuf,
}
impl Locations {
    fn current() -> io::Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| absolute(p))
            .ok_or_else(denied)?;
        let xdg = |key, default| {
            std::env::var_os(key)
                .map(PathBuf::from)
                .filter(|p| absolute(p))
                .unwrap_or_else(|| home.join(default))
        };
        Ok(Self {
            config: xdg("XDG_CONFIG_HOME", ".config"),
            dest: xdg("XDG_DATA_HOME", ".local/share").join("nexus"),
            home,
        })
    }
    fn destination(&self, create: bool, uid: u32) -> io::Result<File> {
        let parts = self.dest.strip_prefix("/").map_err(|_| denied())?;
        let mut dir = directory(Path::new("/"))?;
        for part in parts.components() {
            let Component::Normal(leaf) = part else {
                return Err(denied());
            };
            match directory(&beneath(&dir).join(leaf)) {
                Ok(next) => dir = next,
                Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                    trusted(&dir.metadata()?, uid)?;
                    dir = child(&dir, leaf, uid, true)?;
                }
                Err(error) => return Err(error),
            }
        }
        trusted(&dir.metadata()?, uid)?;
        Ok(dir)
    }
}

fn closed(profile: &File) -> io::Result<()> {
    // Chromium's Linux singleton stores <host>-<pid> in a symbolic link. An
    // existing PID is conservatively treated as busy (even after PID reuse).
    let lock = beneath(profile).join("SingletonLock");
    match fs::read_link(&lock) {
        Ok(value) => {
            let pid = value
                .to_str()
                .and_then(|s| s.rsplit_once('-'))
                .and_then(|(_, s)| s.parse::<u32>().ok());
            if pid.is_none_or(|pid| pid == 0 || Path::new("/proc").join(pid.to_string()).exists()) {
                return Err(invalid(
                    "Close the previous launcher and its games before importing saved data.",
                ));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
            return Err(invalid(
                "Close the previous launcher and its games before importing saved data.",
            ));
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

pub(crate) fn title_name(title: &str) -> String {
    let mut result = String::new();
    for c in title.chars() {
        if result.len() + c.len_utf8() > 102 {
            break;
        }
        result.push(
            if c.is_control()
                || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
            | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                ' '
            } else {
                c
            },
        );
    }
    let name = result
        .trim_matches(|c: char| c == '.' || c.is_whitespace())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let reserved = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    if !core_prefix::valid_name(&name)
        || matches!(reserved.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$")
        || ((reserved.starts_with("COM") || reserved.starts_with("LPT"))
            && reserved.len() == 4
            && reserved.as_bytes()[3].is_ascii_digit())
    {
        return if core_prefix::valid_name(&name) {
            format!("Game {name}")
        } else {
            "Game".into()
        };
    }
    name
}
pub(crate) fn allocate(base: &str, used: &mut HashSet<String>) -> io::Result<String> {
    for i in 1..=4096 {
        let name = if i == 1 {
            base.to_string()
        } else {
            format!("{base} ({i})")
        };
        if used.insert(name.to_lowercase()) {
            return Ok(name);
        }
    }
    Err(invalid("No unused destination folder name is available."))
}

#[derive(Clone)]
struct Row {
    game: Value,
    compat: PathBuf,
    runtime_root: PathBuf,
    name: String,
    stamp: (u64, u64),
    registries: [Stamp; 2],
    schema: Option<u64>,
}
#[derive(Clone)]
pub(crate) struct Plan {
    locations: Locations,
    rows: Vec<Row>,
    skipped: usize,
    review: String,
}
impl Plan {
    pub(crate) fn view(&self) -> Value {
        json!({
            "destination": self.locations.dest.join("compatdata"),
            "gameCount": self.rows.len(),
            "skipped": self.skipped,
            "review": self.review,
        })
    }
}
fn path_setting(value: &Value) -> Option<PathBuf> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control))
        .map(PathBuf::from)
        .filter(|s| absolute(s))
}
fn names(locations: &Locations, uid: u32) -> io::Result<HashSet<String>> {
    let compat = locations
        .destination(false, uid)
        .and_then(|d| destination_compatdata(&d, &locations.dest, uid, false));
    match compat {
        Ok(dir) => fs::read_dir(beneath(&dir))?
            .map(|e| e.map(|e| e.file_name().to_string_lossy().to_lowercase()))
            .collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(HashSet::new()),
        Err(e) => Err(e),
    }
}

fn destination_compatdata(dest: &File, path: &Path, uid: u32, create: bool) -> io::Result<File> {
    let leaf = beneath(dest).join("compatdata");
    let dir = match directory(&leaf) {
        Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
            child(dest, OsStr::new("compatdata"), uid, true)?
        }
        result => result?,
    };
    crate::core::check_game_data_container(&path.join("compatdata"), &dir.metadata()?, uid)?;
    Ok(dir)
}

fn selected(
    row: &Value,
    old_root: &Path,
    snapshot: &Value,
    locations: &Locations,
    uid: u32,
) -> io::Result<Option<Row>> {
    let path = path_setting(&row["path"]).ok_or_else(denied)?;
    let mut fresh = inspect(&path)?;
    if fresh["id"] != row["id"]
        || fresh["path"] != row["path"]
        || fresh["installState"] != "ready"
        || ["storeId", "packageName"]
            .into_iter()
            .any(|key| !row[key].is_null() && row[key] != fresh[key])
    {
        return Err(denied());
    }
    let id = fresh["id"].as_str().ok_or_else(denied)?.to_owned();
    let old_data = old_root.parent().ok_or_else(denied)?;
    let _ = legacy_container(old_data, uid)?;
    // This is Electron input, never a native named-prefix mapping.
    let old_id = core_prefix::capture(old_data, &id, row)?;
    if matches!(old_id, Identity::Named(_)) {
        return Err(denied());
    }
    let from = core_prefix::verify(old_data, &id, &old_id, None)?;
    let old_prefix = from.compatibility.join("pfx");
    if !entry_exists(&old_prefix)? {
        return if entry_exists(&from.legacy_wine)? {
            Err(denied())
        } else {
            Ok(None)
        };
    }
    let prefix = legacy_container(&old_prefix, uid)?;
    let stamp = prefix.metadata()?;
    let _ = crate::core::descend_game_data(prefix.try_clone()?, Path::new("drive_c"), uid)?;
    let confined = confined_legacy_source(&prefix, &old_prefix, old_data, uid)?;
    let registries = [
        legacy_registry(&prefix, Path::new("user.reg"), uid, confined)?.1,
        legacy_registry(&prefix, Path::new("system.reg"), uid, confined)?.1,
    ];
    let schema = core_prefix::saved_schema(&from.compatibility)?;
    let current_games = snapshot["games"].as_array().ok_or_else(denied)?;
    let mut matches = current_games
        .iter()
        .filter(|g| g["id"] == fresh["id"] || g["path"] == fresh["path"]);
    let current = matches.next();
    if matches.next().is_some() {
        return Err(denied());
    }
    if let Some(current) = current {
        if current["id"] != fresh["id"]
            || current["path"] != fresh["path"]
            || current["storeId"] != fresh["storeId"]
            || current["packageName"] != fresh["packageName"]
        {
            return Err(denied());
        }
        if let Some(binding) = current.get("runtimePrefixIdentity") {
            if matches!(Identity::parse(binding)?, Identity::Named(_)) {
                return Ok(None);
            }
        }
        if let Some(root) = path_setting(&current["runtimePrefixDataRoot"])
            .or_else(|| path_setting(&current["importedRuntimeContext"]["dataRoot"]))
            .or_else(|| {
                path_setting(&snapshot["settings"]["runtimeRoot"])
                    .and_then(|p| p.parent().map(Path::to_owned))
            })
        {
            let identity = core_prefix::capture(&root, &id, current)?;
            let native = identity.paths(&root, &id)?;
            if (native.compatibility != from.compatibility && entry_exists(&native.compatibility)?)
                || entry_exists(&native.legacy_wine)?
            {
                return Err(invalid("This game already has a different native prefix."));
            }
        }
        carry_preferences(current, &mut fresh);
    } else {
        carry_preferences(row, &mut fresh);
        // Only use metadata from a newly inspected install, except its display title.
        if let Some(title) = row["title"]
            .as_str()
            .filter(|s| s.len() <= 256 && !s.trim().is_empty() && !s.chars().any(char::is_control))
        {
            fresh["title"] = title.into();
        }
    }
    if let Some(native_root) = path_setting(&snapshot["settings"]["runtimeRoot"])
        .and_then(|p| p.parent().map(Path::to_owned))
        .filter(|p| p != old_data)
    {
        if entry_exists(&native_root)? {
            let native =
                core_prefix::capture(&native_root, &id, &fresh)?.paths(&native_root, &id)?;
            let default = Identity::Game.paths(&native_root, &id)?;
            if [
                &native.compatibility,
                &native.legacy_wine,
                &default.compatibility,
                &default.legacy_wine,
            ]
            .into_iter()
            .try_fold(false, |found, path| {
                Ok::<_, io::Error>(found || entry_exists(path)?)
            })? {
                return Err(invalid("This game already has a different native prefix."));
            }
        }
    }
    let native_compat = Identity::Game.paths(&locations.dest, &id)?;
    if entry_exists(&native_compat.compatibility)? || entry_exists(&native_compat.legacy_wine)? {
        return Err(denied());
    }
    // Preserve the location of installed content and the desktop home, not
    // the previous Proton selection. Only the importer uses old_root below.
    fresh["importedRuntimeContext"] =
        json!({"runtimePolicy":"managed","dataRoot":old_data,"home":locations.home});
    Ok(Some(Row {
        game: fresh,
        compat: from.compatibility,
        runtime_root: old_root.into(),
        name: String::new(),
        stamp: (stamp.dev(), stamp.ino()),
        registries,
        schema,
    }))
}
fn scan(locations: Locations, snapshot: &Value, automatic: bool) -> io::Result<Plan> {
    let uid = owner()?;
    let mut plan = Plan {
        locations,
        rows: Vec::new(),
        skipped: 0,
        review: String::new(),
    };
    if automatic && snapshot["saveImportOfferDismissed"] == true {
        return Ok(plan);
    }
    let Some(profile) = legacy_profile(&plan.locations.config)? else {
        return Ok(plan);
    };
    let Some(previous) = legacy_state(&profile)? else {
        return Ok(plan);
    };
    let Some(old_root) = path_setting(&previous["settings"]["runtimeRoot"]) else {
        return Ok(plan);
    };
    let old_data = old_root.parent().ok_or_else(denied)?;
    if plan.locations.dest.starts_with(old_data) || old_data.starts_with(&plan.locations.dest) {
        return Err(denied());
    }
    let games = previous["games"]
        .as_array()
        .filter(|v| v.len() <= 2048)
        .ok_or_else(denied)?;
    let mut used = names(&plan.locations, uid)?;
    let mut counts = BTreeMap::new();
    for row in games {
        if let Some(id) = row["id"].as_str() {
            *counts.entry(id).or_insert(0u16) += 1;
        }
    }
    let mut sorted: Vec<_> = games.iter().collect();
    sorted.sort_by_key(|row| {
        (
            row["title"].as_str().unwrap_or(""),
            row["id"].as_str().unwrap_or(""),
        )
    });
    for row in sorted {
        if plan.rows.len() == MAX_GAMES {
            plan.skipped += 1;
            continue;
        }
        if counts.get(row["id"].as_str().unwrap_or("")) != Some(&1) {
            plan.skipped += 1;
            continue;
        }
        match selected(row, &old_root, snapshot, &plan.locations, uid) {
            Ok(Some(mut item)) => {
                item.name = allocate(
                    &title_name(item.game["title"].as_str().unwrap_or("Game")),
                    &mut used,
                )?;
                plan.rows.push(item);
            }
            Ok(None) => (),
            Err(_) => plan.skipped += 1,
        }
    }
    // Bind review to the exact rediscovered candidates and user-visible path.
    let review: Vec<_> = plan
        .rows
        .iter()
        .map(|r| json!([r.game, r.compat, r.runtime_root, r.stamp, r.registries, r.schema, r.name]))
        .collect();
    plan.review = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&json!([
            review,
            plan.locations.dest,
            plan.skipped
        ]))?)
    );
    Ok(plan)
}

fn cancelled(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Saved-data import was cancelled. The originals were kept.",
        ))
    } else {
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
struct Stamp(u64, u64, u64, u32, i64, i64, i64, i64);
impl Stamp {
    fn new(m: &fs::Metadata) -> Self {
        Self(
            m.dev(),
            m.ino(),
            m.len(),
            m.mode(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum Node {
    Dir(Stamp),
    File(Stamp),
    Link(Stamp, PathBuf),
    // A narrowly recognized Proton-generated cache file. Pin its metadata
    // for source consistency, but never read its bytes into the new prefix.
    Generated(Stamp),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InventoryRole {
    LegacySource { confined: bool },
    PendingCopy,
}

fn generated_runtime_file(path: &Path) -> bool {
    // Wine can spell the Windows DriverStore path in different cases. Keep
    // this exception scoped to the exact generated Intel payload.
    if path.as_os_str().as_encoded_bytes().eq_ignore_ascii_case(
        b"drive_c/windows/system32/DriverStore/FileRepository/igd_faux.inf_1/igdext64.dll",
    ) {
        return true;
    }
    let Some(leaf) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    let Some(parent) = path.parent().and_then(Path::to_str) else {
        return false;
    };
    match parent {
        "drive_c/Program Files (x86)/Steam" => matches!(
            leaf,
            "GameOverlayRenderer64.dll"
                | "Steam.dll"
                | "steam.exe"
                | "steamclient.dll"
                | "steamclient64.dll"
        ),
        "drive_c/vrclient/bin" => matches!(leaf, "vrclient.dll" | "vrclient_x64.dll"),
        "drive_c/openxr" => leaf == "wineopenxr64.json",
        "drive_c/windows/system32/discord" => leaf == "bridge.exe",
        "drive_c/windows/system32" => {
            common_graphics_output(leaf) || matches!(leaf, "nvapi64.dll" | "nvofapi64.dll")
        }
        "drive_c/windows/syswow64" => {
            common_graphics_output(leaf) || matches!(leaf, "ddraw.dll" | "nvapi.dll")
        }
        _ => false,
    }
}

fn common_graphics_output(leaf: &str) -> bool {
    matches!(
        leaf,
        "d3d8.dll"
            | "d3d9.dll"
            | "d3d10core.dll"
            | "d3d11.dll"
            | "d3d12.dll"
            | "d3d12core.dll"
            | "dxgi.dll"
            | "nvcuda.dll"
            | "openvr_api_dxvk.dll"
    )
}

fn exclude(relative: &Path) -> bool {
    let components: Vec<_> = relative
        .components()
        .map(|c| c.as_os_str().as_encoded_bytes())
        .collect();
    components.len() == 7
        && components[0].eq_ignore_ascii_case(b"drive_c")
        && components[1].eq_ignore_ascii_case(b"users")
        && components[3].eq_ignore_ascii_case(b"AppData")
        && components[4].eq_ignore_ascii_case(b"Local")
        && (components[5].eq_ignore_ascii_case(b"Xodus Nexus")
            || components[5].eq_ignore_ascii_case(b"Nexus"))
        && components[6].eq_ignore_ascii_case(b"offline-identity")
}
fn inventory(
    from: &File,
    rel: &Path,
    nodes: &mut BTreeMap<PathBuf, Node>,
    uid: u32,
    device: u64,
    depth: usize,
    cancel: &AtomicBool,
    role: InventoryRole,
) -> io::Result<()> {
    if depth > 64 {
        return Err(denied());
    }
    for entry in fs::read_dir(beneath(from))? {
        cancelled(cancel)?;
        if nodes.len() >= MAX_FILES {
            return Err(denied());
        }
        let entry = entry?;
        let path = rel.join(entry.file_name());
        if exclude(&path) {
            continue;
        }
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.dev() != device || metadata.uid() != uid {
            return Err(denied());
        }
        let stamp = Stamp::new(&metadata);
        if metadata.is_dir() {
            let fd = if matches!(role, InventoryRole::LegacySource { .. }) {
                // This copy never mutates the selected legacy tree. Validate the
                // captured inode before/after, but don't reject its mkdir umask.
                crate::core::descend_game_data(from.try_clone()?, Path::new(&entry.file_name()), uid)?
            } else {
                child(from, &entry.file_name(), uid, false)?
            };
            if Stamp::new(&fd.metadata()?) != stamp {
                return Err(denied());
            }
            if matches!(role, InventoryRole::LegacySource { confined: true }) && !same_mount(from, &fd)? {
                return Err(denied());
            }
            inventory(&fd, &path, nodes, uid, device, depth + 1, cancel, role)?;
            nodes.insert(path, Node::Dir(stamp));
        } else if metadata.is_file() {
            if matches!(role, InventoryRole::LegacySource { .. }) && legacy_registry_name(&path) {
                let confined = matches!(role, InventoryRole::LegacySource { confined: true });
                let (_, opened) = legacy_registry(from, &path, uid, confined)?;
                if opened != stamp {
                    return Err(denied());
                }
                nodes.insert(path, Node::File(stamp));
            } else if matches!(role, InventoryRole::LegacySource { .. })
                && metadata.mode() & 0o7022 == 0o020
                && generated_runtime_file(&path)
            {
                nodes.insert(path, Node::Generated(stamp));
            } else if matches!(role, InventoryRole::LegacySource { confined: true }) && metadata.mode() & 0o020 != 0 {
                let (_, opened) = legacy_data_file(from, Path::new(&entry.file_name()), uid, false)?;
                if opened != stamp { return Err(denied()); }
                nodes.insert(path, Node::File(stamp));
            } else {
                trusted(&metadata, uid)?;
                nodes.insert(path, Node::File(stamp));
            }
        } else if metadata.is_symlink() {
            nodes.insert(path, Node::Link(stamp, fs::read_link(entry.path())?));
        } else {
            return Err(denied());
        }
    }
    Ok(())
}

fn runtime_file_suffix(relative: &Path) -> Option<&Path> {
    let mut parts = relative.components();
    match parts.next()? {
        Component::Normal(first) if first == "files" => (),
        Component::Normal(first) if first == "releases" => {
            if !matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), Some(Component::Normal(dir))) if dir == "files")
            {
                return None;
            }
        }
        Component::Normal(first) if first == "variants" => {
            if !matches!(parts.next(), Some(Component::Normal(family)) if family == "nexus" || family == "nexus-cachyos")
            {
                return None;
            }
            match parts.next()? {
                Component::Normal(dir) if dir == ".nexus-active-files" => (),
                Component::Normal(dir) if dir == "releases" => {
                    if !matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), Some(Component::Normal(dir))) if dir == "files")
                    {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        _ => return None,
    }
    let tail = parts.as_path();
    (!tail.as_os_str().is_empty() && tail.components().all(|c| matches!(c, Component::Normal(_))))
        .then_some(tail)
}

pub(crate) fn runtime_component(path: &Path, mut suffix: &Path) -> Option<PathBuf> {
    let leaf = path.file_name()?;
    if suffix.file_name()? != leaf {
        return None;
    }
    let parent = path.parent()?;
    let target_dir = suffix.parent()?;
    if parent == Path::new("drive_c/windows/Fonts")
        && matches!(
            path.extension().and_then(OsStr::to_str),
            Some("ttf" | "ttc")
        )
        && [
            "share/fonts",
            "share/fonts/alt",
            "share/wine/fonts",
            "share/wine/fonts/alt",
        ]
        .iter()
        .any(|dir| target_dir == Path::new(dir))
    {
        return Some(suffix.to_owned());
    }
    // Proton's builtin PE files are linked from Windows and a few standard
    // program folders. Never turn a link in Saved Games or user data into a
    // writable path into the shared runtime, even if its basename matches.
    let builtin = parent.starts_with("drive_c/windows")
        || ["drive_c/Program Files", "drive_c/Program Files (x86)"]
            .iter()
            .any(|base| {
                parent.strip_prefix(base).is_ok_and(|relative| {
                    [
                        "Common Files/System/ADO",
                        "Common Files/System/OLE DB",
                        "Windows NT/Accessories",
                        "Windows Media Player",
                        "Internet Explorer",
                    ]
                    .iter()
                    .any(|dir| relative == Path::new(dir))
                })
            });
    if !builtin {
        return None;
    }
    let legacy = suffix.starts_with("lib64/wine");
    if legacy {
        suffix = suffix.strip_prefix("lib64").ok()?;
    }
    let dir = if legacy {
        suffix.parent()?
    } else {
        target_dir.strip_prefix("lib").ok()?
    };
    if ![
        "wine/x86_64-windows",
        "wine/i386-windows",
        "wine/icu/x86_64-windows",
        "wine/icu/i386-windows",
    ]
    .iter()
    .any(|known| dir == Path::new(known))
    {
        return None;
    }
    Some(if legacy {
        Path::new("lib").join(suffix)
    } else {
        suffix.to_owned()
    })
}

fn retired_wine_cache(prefix_path: &Path, old_runtime_relative: &Path) -> bool {
    let mut parts = old_runtime_relative.components();
    let (Some(Component::Normal(store)), Some(Component::Normal(object)), None) =
        (parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if store != "retained-prefix-files" {
        return false;
    }
    let Some(object) = object.to_str() else {
        return false;
    };
    let Some(leaf) = prefix_path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    if !object
        .get(..64)
        .is_some_and(|key| crate::core_backend_release::hex(key, 64))
        || object.get(64..).and_then(|name| name.strip_prefix('-')) != Some(leaf)
    {
        return false;
    }
    // The historic flat store did not record the PE architecture. Restore
    // only recognized Wine-managed slots, never the old target's bytes.
    let suffix = if matches!(
        prefix_path.extension().and_then(OsStr::to_str),
        Some("ttf" | "ttc")
    ) {
        Path::new("share/fonts").join(leaf)
    } else {
        Path::new("lib/wine/x86_64-windows").join(leaf)
    };
    regenerable_wine_link(prefix_path, &suffix)
}

fn regenerable_wine_link(path: &Path, suffix: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(OsStr::to_str)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some(
            "ttc"
                | "ttf"
                | "acm"
                | "ax"
                | "com"
                | "cpl"
                | "dll"
                | "drv"
                | "exe"
                | "msstyles"
                | "ocx"
                | "sys"
                | "tlb"
                | "vxd"
        )
    ) && runtime_component(path, suffix).as_deref() == Some(suffix)
}

enum CopyLink {
    Immediate(PathBuf),
    Runtime(PathBuf),
    GeneratedCache,
    HostMapping,
}

fn host_dos_mapping(path: &Path, target: &Path) -> bool {
    if path.parent() != Some(Path::new("dosdevices")) || !absolute(target) {
        return false;
    }
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    // DOS mappings outside C and Z are associations, not files in the
    // prefix. Do not follow or recreate them, including original host paths.
    match name.as_bytes() {
        [b'd'..=b'y', b':'] => target != Path::new("/"),
        [b'd'..=b'y', b':', b':'] => target
            .strip_prefix("/dev")
            .is_ok_and(|p| !p.as_os_str().is_empty()),
        _ => name
            .strip_prefix("com")
            .and_then(|s| s.parse::<u16>().ok())
            .is_some_and(|port| {
                if !(1..=256).contains(&port) || name != format!("com{port}") {
                    return false;
                }
                if port <= 32 && target == Path::new(&format!("/dev/ttyS{}", port - 1)) {
                    return true;
                }
                // USB CDC serial devices can be assigned a higher COM port.
                // Recognize only the literal device name; neither open the
                // device nor consult its existence on the importing host.
                target.to_str().and_then(|t| t.strip_prefix("/dev/ttyACM"))
                    .and_then(|s| s.parse::<u8>().ok())
                    .is_some_and(|id| target.as_os_str() == OsStr::new(&format!("/dev/ttyACM{id}")))
            }),
    }
}

fn link_path(
    path: &Path,
    target: &Path,
    original: &Path,
    previous_runtime: &Path,
    home: &Path,
) -> io::Result<CopyLink> {
    // Keep only known Proton drive mounts and known external references. A
    // symlink into the old prefix is rewritten to the copy; never follow it.
    let parent = path.parent().ok_or_else(denied)?;
    if target.is_absolute() {
        if host_dos_mapping(path, target) && target.strip_prefix(original).is_err() {
            return Ok(CopyLink::HostMapping);
        }
        if let Ok(within) = target.strip_prefix(original) {
            if !within
                .components()
                .all(|s| matches!(s, Component::Normal(_)))
                || exclude(within)
            {
                return Err(denied());
            }
            let mut relative = PathBuf::new();
            for _ in parent.components() {
                relative.push("..");
            }
            relative.push(within);
            return Ok(CopyLink::Immediate(if relative.as_os_str().is_empty() {
                ".".into()
            } else {
                relative
            }));
        }
        if absolute(target) && target.starts_with(previous_runtime) {
            let relative = target
                .strip_prefix(previous_runtime)
                .map_err(|_| denied())?;
            if retired_wine_cache(path, relative) {
                return Ok(CopyLink::GeneratedCache);
            }
            let suffix = runtime_file_suffix(relative)
                .and_then(|suffix| runtime_component(path, suffix))
                .ok_or_else(|| invalid("This prefix has a nonstandard link to the previous runtime. The original saves were kept."))?;
            return Ok(CopyLink::Runtime(suffix));
        }
        if (path == Path::new("dosdevices/z:") && target == Path::new("/"))
            || ([
                "Desktop",
                "Documents",
                "Downloads",
                "Music",
                "Pictures",
                "Videos",
                "Saved Games",
                "Templates",
                "Public",
            ]
            .iter()
            .any(|leaf| target == home.join(leaf))
                && parent.starts_with("drive_c/users"))
        {
            return Ok(CopyLink::Immediate(target.into()));
        }
        return Err(invalid(
            "This prefix uses an external link Nexus cannot safely copy. The original was kept.",
        ));
    }
    let mut resolved = parent.to_path_buf();
    for part in target.components() {
        match part {
            Component::Normal(v) => resolved.push(v),
            Component::CurDir => (),
            Component::ParentDir if resolved.pop() => (),
            _ => return Err(denied()),
        }
    }
    if exclude(&resolved) {
        return Err(denied());
    }
    Ok(CopyLink::Immediate(target.into()))
}
fn byte_hash(file: &mut File, limit: u64, cancel: &AtomicBool) -> io::Result<[u8; 32]> {
    let mut digest = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut length = 0u64;
    loop {
        cancelled(cancel)?;
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        length = length
            .checked_add(n as u64)
            .filter(|n| *n <= limit)
            .ok_or_else(denied)?;
        digest.update(&buf[..n]);
    }
    if length != limit {
        return Err(denied());
    }
    Ok(digest.finalize().into())
}
fn available(dir: &File) -> io::Result<u64> {
    let mut stats = std::mem::MaybeUninit::<nix::libc::statvfs>::uninit();
    let result = unsafe { nix::libc::fstatvfs(dir.as_raw_fd(), stats.as_mut_ptr()) };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    let stats = unsafe { stats.assume_init() };
    Ok((stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64))
}
fn regular(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
}
fn legacy_registry_name(path: &Path) -> bool {
    path == Path::new("user.reg") || path == Path::new("system.reg")
}

/// Wine can write these exact legacy prefix hives with umask 0002. Read
/// them as data from the pinned prefix, never inherit their write modes.
fn legacy_registry(prefix: &File, name: &Path, uid: u32, confined: bool) -> io::Result<(File, Stamp)> {
    if !legacy_registry_name(name) {
        return Err(denied());
    }
    let (file, stamp) = legacy_data_file(prefix, name, uid, true)?;
    if !confined && stamp.3 & 0o020 != 0 { return Err(denied()); }
    Ok((file, stamp))
}

fn same_mount(a: &File, b: &File) -> io::Result<bool> {
    use crate::core_install_state::evidence::mount_id;
    Ok(mount_id(a)? == mount_id(b)?)
}

fn legacy_data_file(parent: &File, name: &Path, uid: u32, nonempty: bool) -> io::Result<(File, Stamp)> {
    let file = regular(&beneath(parent).join(name))?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || (nonempty && metadata.len() == 0)
        || metadata.uid() != uid
        || metadata.mode() & 0o7002 != 0
        || metadata.nlink() != 1
        || metadata.dev() != parent.metadata()?.dev()
        || !same_mount(&file, parent)?
    {
        return Err(denied());
    }
    Ok((file, Stamp::new(&metadata)))
}

fn copy_tree(
    from: &File,
    to: &File,
    row: &Row,
    home: &Path,
    uid: u32,
    cancel: &AtomicBool,
) -> io::Result<([u8; 32], Stamp, BTreeMap<PathBuf, PathBuf>)> {
    let before = Stamp::new(&from.metadata()?);
    let old_prefix = row.compat.join("pfx");
    let old_data = row.runtime_root.parent().ok_or_else(denied)?;
    let confined = confined_legacy_source(from, &old_prefix, old_data, uid)?;
    let role = InventoryRole::LegacySource { confined };
    let mut nodes = BTreeMap::new();
    inventory(
        from,
        Path::new(""),
        &mut nodes,
        uid,
        before.0,
        0,
        cancel,
        role,
    )?;
    if !matches!(nodes.get(Path::new("drive_c")), Some(Node::Dir(_)))
        || ["user.reg", "system.reg"].into_iter().zip(&row.registries).any(|(name, expected)| {
            !matches!(nodes.get(Path::new(name)), Some(Node::File(actual)) if actual == expected)
        })
    {
        return Err(denied());
    }
    let total = nodes.values().try_fold(0u64, |total, node| {
        total
            .checked_add(match node {
                Node::File(stamp) => stamp.2,
                _ => 4096,
            })
            .ok_or_else(denied)
    })?;
    if total.saturating_add(1024 * 1024) > available(to)? {
        return Err(invalid(
            "There is not enough free space to copy the saved data. The originals were kept.",
        ));
    }
    let mut deferred = BTreeMap::new();
    let mut buf = vec![0u8; 256 * 1024];
    for (relative, node) in &nodes {
        cancelled(cancel)?;
        let parent = relative.parent().ok_or_else(denied)?;
        let leaf = relative.file_name().ok_or_else(denied)?;
        let new = descend(to.try_clone()?, parent, Some(uid))?;
        let output = beneath(&new).join(leaf);
        match node {
            Node::Generated(_) => (),
            Node::Dir(_) => DirBuilder::new().mode(0o700).create(&output)?,
            Node::Link(_, target) => {
                match link_path(relative, target, &old_prefix, &row.runtime_root, home)? {
                    CopyLink::Immediate(link) => symlink(link, &output)?,
                    CopyLink::HostMapping | CopyLink::GeneratedCache => (),
                    // No dangling legacy links or paths into the new runtime are
                    // part of the copied prefix. These links are created at activation.
                    CopyLink::Runtime(suffix) => {
                        deferred.insert(relative.clone(), suffix);
                    }
                }
            }
            Node::File(stamp) => {
                let src = crate::core::descend_game_data(from.try_clone()?, parent, uid)?;
                let hive = legacy_registry_name(relative);
                let (mut input, opened) = if hive {
                    legacy_registry(&src, relative, uid, confined)?
                } else if stamp.3 & 0o020 != 0 {
                    if !same_mount(from, &src)? { return Err(denied()); }
                    legacy_data_file(&src, Path::new(leaf), uid, false)?
                } else {
                    let input = regular(&beneath(&src).join(leaf))?;
                    if confined && !same_mount(from, &input)? { return Err(denied()); }
                    let opened = Stamp::new(&input.metadata()?);
                    (input, opened)
                };
                if opened != *stamp {
                    return Err(denied());
                }
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600 | if hive { 0 } else { stamp.3 & 0o100 })
                    .open(&output)?;
                let mut left = stamp.2;
                let mut digest = Sha256::new();
                while left != 0 {
                    cancelled(cancel)?;
                    let len = (left.min(buf.len() as u64)) as usize;
                    input.read_exact(&mut buf[..len])?;
                    file.write_all(&buf[..len])?;
                    digest.update(&buf[..len]);
                    left -= len as u64;
                }
                if Stamp::new(&input.metadata()?) != *stamp {
                    return Err(denied());
                }
                file.sync_all()?;
                let hash: [u8; 32] = digest.finalize().into();
                if byte_hash(&mut regular(&output)?, stamp.2, cancel)? != hash {
                    return Err(denied());
                }
            }
        }
    }
    for (relative, node) in nodes.iter().rev() {
        if matches!(node, Node::Dir(_)) {
            descend(to.try_clone()?, relative, Some(uid))?.sync_all()?;
        }
    }
    let mut after = BTreeMap::new();
    inventory(
        from,
        Path::new(""),
        &mut after,
        uid,
        before.0,
        0,
        cancel,
        role,
    )?;
    if nodes != after || before != Stamp::new(&from.metadata()?) {
        return Err(invalid(
            "The old save prefix changed while copying. Close the old game and try again.",
        ));
    }
    to.sync_all()?;
    Ok((inventory_fingerprint(&after), before, deferred))
}
fn inventory_fingerprint(nodes: &BTreeMap<PathBuf, Node>) -> [u8; 32] {
    let mut digest = Sha256::new();
    for (path, node) in nodes {
        digest.update(path.as_os_str().as_bytes());
        digest.update([0]);
        digest.update(format!("{node:?}").as_bytes());
        digest.update([0]);
    }
    digest.finalize().into()
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    version: u32,
    game: String,
    device: u64,
    inode: u64,
    inventory: [u8; 32],
    // Deny-only metadata. Never use this path to find a runtime to execute.
    old_runtime: PathBuf,
    links: BTreeMap<PathBuf, PathBuf>,
}

fn pending_denied() -> io::Error {
    invalid(
        "The copied saves could not be activated safely. The copy and original saves were kept.",
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PendingPin {
    device: u64,
    inode: u64,
    mount: u64,
}

fn pending_pin(dir: &File, uid: u32) -> io::Result<PendingPin> {
    let m = dir.metadata()?;
    if !m.is_dir() || m.uid() != uid || m.mode() & 0o077 != 0 {
        return Err(pending_denied());
    }
    Ok(PendingPin {
        device: m.dev(),
        inode: m.ino(),
        mount: crate::core_install_state::evidence::mount_id(dir)?,
    })
}

fn verify_pending_name(compat: &File, dir: &File, pin: PendingPin, uid: u32) -> io::Result<()> {
    let current = child(compat, OsStr::new(PENDING), uid, false)?;
    if pending_pin(dir, uid)? != pin
        || pending_pin(&current, uid)? != pin
        || entry_exists(&beneath(compat).join("pfx"))?
    {
        return Err(pending_denied());
    }
    Ok(())
}

fn read_pending(compat: &File, id: &str, uid: u32) -> io::Result<Option<(File, Pending, PendingPin)>> {
    let dir = match child(compat, OsStr::new(PENDING), uid, false) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if entry_exists(&beneath(compat).join("pfx"))? {
        return Err(pending_denied());
    }
    let pin = pending_pin(&dir, uid)?;
    if pin.device != compat.metadata()?.dev()
        || pin.mount != crate::core_install_state::evidence::mount_id(compat)?
    {
        return Err(pending_denied());
    }
    let receipt_path = beneath(compat).join(PENDING_RECEIPT);
    let file = regular(&receipt_path).map_err(|_| pending_denied())?;
    let m = file.metadata()?;
    if !m.is_file()
        || m.uid() != uid
        || m.mode() & 0o077 != 0
        || m.nlink() != 1
        || m.len() > PENDING_LIMIT
        || m.dev() != pin.device
        || crate::core_install_state::evidence::mount_id(&file)? != pin.mount
    {
        return Err(pending_denied());
    }
    let mut bytes = Vec::new();
    (&file).take(PENDING_LIMIT + 1).read_to_end(&mut bytes)?;
    let current = regular(&receipt_path).map_err(|_| pending_denied())?;
    if bytes.len() as u64 > PENDING_LIMIT
        || Stamp::new(&file.metadata()?) != Stamp::new(&m)
        || Stamp::new(&current.metadata()?) != Stamp::new(&m)
        || crate::core_install_state::evidence::mount_id(&current)? != pin.mount
    {
        return Err(pending_denied());
    }
    let receipt: Pending = serde_json::from_slice(&bytes).map_err(|_| pending_denied())?;
    if receipt.version != 1
        || receipt.game != id
        || receipt.inode != pin.inode
        || !absolute(&receipt.old_runtime)
        || receipt.links.len() > MAX_FILES
    {
        return Err(pending_denied());
    }
    verify_pending_name(compat, &dir, pin, uid)?;
    Ok(Some((dir, receipt, pin)))
}

/// Read-only readiness: a pending registry may be inspected, but only the
/// activation worker can turn the private tree into the ordinary `pfx` path.
pub(crate) fn pending_prefix(compat: &File, id: &str, uid: u32) -> io::Result<Option<File>> {
    let Some((dir, receipt, pin)) = read_pending(compat, id, uid)? else {
        return Ok(None);
    };
    // On a renumbered mount, do not expose even a read-only prefix without
    // proving the full original inventory. Proton preparation repeats the
    // proof under its exclusive lease before changing any deferred link.
    if receipt.device != pin.device {
        verify_pending_inventory(compat, &dir, &receipt, pin, uid, &AtomicBool::new(false))?;
    }
    Ok(Some(dir))
}

fn known_generated(target: &Path, suffix: &Path, former: &Path) -> bool {
    absolute(target)
        && !target.starts_with(former)
        && target.ancestors().any(|files| {
            files.file_name() == Some(OsStr::new("files"))
                && files.join(suffix) == target
                && files
                    .parent()
                    .and_then(crate::core_runtime_import::managed_runtime_root)
                    .is_some()
        })
}

fn pending_inventory(
    dir: &File,
    links: &BTreeMap<PathBuf, PathBuf>,
    former: &Path,
    uid: u32,
    receipt_device: u64,
    cancel: &AtomicBool,
) -> io::Result<[u8; 32]> {
    let mut nodes = BTreeMap::new();
    inventory(
        dir,
        Path::new(""),
        &mut nodes,
        uid,
        dir.metadata()?.dev(),
        0,
        cancel,
        InventoryRole::PendingCopy,
    )?;
    for (path, suffix) in links {
        let valid_path =
            !path.is_absolute() && path.components().all(|p| matches!(p, Component::Normal(_)));
        if !valid_path || runtime_component(path, suffix).as_deref() != Some(suffix.as_path()) {
            return Err(pending_denied());
        }
        match nodes.remove(path) {
            None => (),
            // A crash can leave precisely these links half-installed. They
            // are the only entries allowed to change before publication.
            Some(Node::Link(_, target)) if known_generated(&target, suffix, former) => (),
            _ => return Err(pending_denied()),
        }
    }
    let mut digest = Sha256::new();
    for (path, mut node) in nodes {
        digest.update(path.as_os_str().as_bytes());
        digest.update([0]);
        // The walk above enforces the actual mount's current device. Replay
        // the v1 digest with its historical device as a serialization input
        // only; all inode, timestamp, mode and link checks remain intact.
        match &mut node {
            Node::Dir(stamp) | Node::File(stamp) | Node::Link(stamp, _) | Node::Generated(stamp) => {
                stamp.0 = receipt_device;
            }
        }
        // Creating the deferred links updates the parent dir timestamps.
        // Pin the actual directory and permissions, not those timestamps.
        match node {
            Node::Dir(Stamp(dev, ino, _, mode, ..)) => {
                digest.update(format!("dir:{dev}:{ino}:{mode}"))
            }
            node => digest.update(format!("{node:?}")),
        }
        digest.update([0]);
    }
    Ok(digest.finalize().into())
}

fn verify_pending_inventory(
    compat: &File,
    dir: &File,
    receipt: &Pending,
    pin: PendingPin,
    uid: u32,
    cancel: &AtomicBool,
) -> io::Result<()> {
    if pending_inventory(
        dir,
        &receipt.links,
        &receipt.old_runtime,
        uid,
        receipt.device,
        cancel,
    )? != receipt.inventory
    {
        return Err(pending_denied());
    }
    verify_pending_name(compat, dir, pin, uid)
}

fn write_pending(
    compat: &File,
    dir: &File,
    id: &str,
    old_runtime: &Path,
    links: BTreeMap<PathBuf, PathBuf>,
    uid: u32,
    cancel: &AtomicBool,
) -> io::Result<()> {
    let info = dir.metadata()?;
    let former = old_runtime
        .canonicalize()
        .unwrap_or_else(|_| old_runtime.to_owned());
    let receipt = Pending {
        version: 1,
        game: id.to_owned(),
        device: info.dev(),
        inode: info.ino(),
        inventory: pending_inventory(dir, &links, &former, uid, info.dev(), cancel)?,
        old_runtime: former,
        links,
    };
    let bytes = serde_json::to_vec(&receipt).map_err(|_| pending_denied())?;
    if bytes.len() as u64 > PENDING_LIMIT {
        return Err(pending_denied());
    }
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(beneath(compat).join(PENDING_RECEIPT))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    compat.sync_all()
}

#[cfg(test)]
pub(crate) fn cleanup_pending_fixture(compat:&Path,old_runtime:&Path)->std::path::PathBuf {
    let uid=owner().unwrap();
    let dir=crate::core::directory(compat).unwrap();
    let pending=child(&dir,OsStr::new(PENDING),uid,true).unwrap();
    let path=compat.join(PENDING);
    fs::create_dir(path.join("drive_c")).unwrap();
    fs::create_dir(path.join("dosdevices")).unwrap();
    std::os::unix::fs::symlink("../drive_c",path.join("dosdevices/c:")).unwrap();
    std::os::unix::fs::symlink("/",path.join("dosdevices/z:")).unwrap();
    let id="fixture-pending-game";
    let name=compat.file_name().unwrap().to_str().unwrap();
    write_pending(&dir,&pending,id,old_runtime,BTreeMap::new(),uid,&AtomicBool::new(false)).unwrap();
    let mut binding=OpenOptions::new().write(true).create_new(true).mode(0o600).open(compat.join(MARKER)).unwrap();
    serde_json::to_writer(&mut binding,&json!({"schema":4,"layout":"named","gameId":id,"name":name,"prefixSchema":1,"arch":"x64"})).unwrap();
    path
}

fn removed_optional_wine_link(path: &Path, suffix: &Path) -> bool {
    let Some(leaf) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    let (system, abi) = if path.parent() == Some(Path::new("drive_c/windows/system32")) {
        ("drive_c/windows/system32", "lib/wine/x86_64-windows")
    } else if path.parent() == Some(Path::new("drive_c/windows/syswow64")) {
        ("drive_c/windows/syswow64", "lib/wine/i386-windows")
    } else {
        // This older Wine supplied an optional KMDF loader shim in drivers/.
        return path == Path::new("drive_c/windows/system32/drivers/wdfldr.sys")
            && suffix == Path::new("lib/wine/x86_64-windows/wdfldr.sys");
    };
    // Older Wine builds populated these compatibility stubs or optional
    // backends. Only the exact shipped prefix destinations may be omitted.
    matches!(
        leaf,
        "atidxx64.dll" | "icuin.dll" | "icuuc.dll" | "lsass.exe" | "winewayland.drv" | "wpcap.dll"
    ) && path == Path::new(system).join(leaf)
        && suffix == Path::new(abi).join(leaf)
}

/// Check a recognized active-prefix link before removing it during a managed
/// family switch. Other active links retain their existing behavior.
pub(crate) fn retire_optional_link(
    compat: &File,
    prefix: &File,
    parent: &File,
    relative: &Path,
    suffix: &Path,
    old: &Path,
    runtime: &crate::core_runtime::Resolved,
) -> io::Result<()> {
    if !removed_optional_wine_link(relative, suffix) {
        return Ok(());
    }
    let manifest = runtime.captured_manifest()?;
    if activation_target(&runtime.root, &manifest, relative, suffix)?.is_none() {
        let uid = owner()?;
        let meta = prefix.metadata()?;
        if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
            return Err(pending_denied());
        }
        let rebound = crate::core::descend_game_data(
            prefix.try_clone()?,
            relative.parent().ok_or_else(pending_denied)?,
            uid,
        )?;
        let original=parent.metadata()?;
        let bound=rebound.metadata()?;
        let mount=crate::core_install_state::evidence::mount_id;
        if (original.dev(),original.ino())!=(bound.dev(),bound.ino()) || mount(parent)?!=mount(prefix)? || mount(&rebound)?!=mount(prefix)? {
            return Err(pending_denied());
        }
        escrow_generated_link(
            compat,
            parent,
            relative.file_name().ok_or_else(pending_denied)?,
            old,
        )?;
        parent.sync_all()?;
    }
    Ok(())
}

pub(crate) fn activation_target(
    runtime: &Path,
    manifest: &Value,
    path: &Path,
    suffix: &Path,
) -> io::Result<Option<PathBuf>> {
    let component_error = || {
        invalid("The selected runtime has a missing or unsafe component. The copied saves and originals were kept.")
    };
    let files = runtime.join("files");
    let name = Path::new("files").join(suffix);
    let key = name.to_str().ok_or_else(pending_denied)?;
    let wanted = runtime.join(&name);
    // An escaped/broken parent or dangling symlink is not a retired artifact.
    if !wanted.parent().is_some_and(|p| {
        p.starts_with(&files) && p.canonicalize().is_ok_and(|resolved| resolved == p)
    }) {
        return Err(component_error());
    }
    match fs::symlink_metadata(&wanted) {
        Ok(info) => {
            let declared = if info.is_symlink() {
                manifest["symlinks"][key].as_str().is_some_and(|literal| {
                    fs::read_link(&wanted)
                        .is_ok_and(|target| target.as_os_str() == OsStr::new(literal))
                })
            } else {
                info.is_file() && manifest["files"][key].is_string()
            };
            if !declared {
                return Err(component_error());
            }
            let resolved = wanted.canonicalize().map_err(|_| component_error())?;
            if resolved.starts_with(&files)
                && fs::symlink_metadata(&resolved).is_ok_and(|m| m.is_file())
                && resolved
                    .strip_prefix(runtime)
                    .ok()
                    .and_then(Path::to_str)
                    .is_some_and(|relative| manifest["files"][relative].is_string())
            {
                Ok(Some(wanted))
            } else {
                Err(component_error())
            }
        }
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && manifest["files"].get(key).is_none()
                && manifest["symlinks"].get(key).is_none()
                && removed_optional_wine_link(path, suffix) =>
        {
            // A new release can drop these optional Wine modules. A declared
            // but absent artifact is broken, not obsolete, and still fails.
            Ok(None)
        }
        Err(_) => Err(component_error()),
    }
}

/// Called only from shared Proton preparation, after the compatibility and
/// verified runtime leases are held (Play and the VC++ installer both use it).
/// If cancelled or interrupted, the inactive tree remains retryable. The
/// no-replace rename is the only point at which a `pfx` becomes usable.
pub(crate) fn activate_pending(
    compat: &File,
    context: &crate::core_runtime::Context,
    cancel: &AtomicBool,
) -> io::Result<()> {
    if !matches!(context.identity, Identity::Named(_)) {
        return Ok(());
    }
    let uid = owner()?;
    let Some((dir, receipt, pin)) = read_pending(compat, &context.game_id, uid)? else {
        return Ok(());
    };
    cancelled(cancel)?;
    if context.runtime.legacy
        || crate::core_runtime_import::managed_runtime_root(&context.runtime.root).is_none()
        || context.runtime.root.starts_with(&receipt.old_runtime)
    {
        return Err(invalid(
            "Install the new Nexus runtime in Settings to use these copied saves.",
        ));
    }
    let schema = core_prefix::saved_schema(&beneath(compat))?;
    if schema.is_some() && schema != context.runtime.prefix_schema {
        return Err(invalid("The new runtime is not compatible with these copied saves. The copy and originals were kept."));
    }
    verify_pending_inventory(compat, &dir, &receipt, pin, uid, cancel)?;
    let manifest = context.runtime.captured_manifest()?;
    // Validate every target before changing the private tree. Re-running may
    // remap or retire half-published links after changing runtime families.
    let mut targets = Vec::with_capacity(receipt.links.len());
    for (path, suffix) in &receipt.links {
        cancelled(cancel)?;
        targets.push(activation_target(
            &context.runtime.root,
            &manifest,
            path,
            suffix,
        )?);
    }
    verify_pending_name(compat, &dir, pin, uid)?;
    for ((path, suffix), wanted) in receipt.links.iter().zip(targets) {
        cancelled(cancel)?;
        let parent = descend(
            dir.try_clone()?,
            path.parent().ok_or_else(pending_denied)?,
            Some(uid),
        )?;
        let destination = beneath(&parent).join(path.file_name().ok_or_else(pending_denied)?);
        match fs::read_link(&destination) {
            Ok(current) if wanted.as_ref() == Some(&current) => (),
            Ok(current) if known_generated(&current, suffix, &receipt.old_runtime) => {
                escrow_generated_link(
                    compat,
                    &parent,
                    path.file_name().ok_or_else(pending_denied)?,
                    &current,
                )?;
                if let Some(wanted) = wanted {
                    symlink(wanted, &destination)?;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if let Some(wanted) = wanted {
                    symlink(wanted, &destination)?;
                }
            }
            _ => return Err(pending_denied()),
        }
        parent.sync_all()?;
    }
    verify_pending_inventory(compat, &dir, &receipt, pin, uid, cancel)?;
    cancelled(cancel)?;
    // A copied real prefix retains creation_sync_guard, so Proton skips initial
    // copy_pfx (which normally creates tracked_files) and goes straight into
    // updating its builtins. Seed only an empty private list; never reuse the
    // source list, which could make Proton remove unrelated imported files.
    let tracked = beneath(compat).join("tracked_files");
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&tracked)
    {
        Ok(file) => {
            file.sync_all()?;
            compat.sync_all()?;
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let info = regular(&tracked)?.metadata()?;
            if !info.is_file()
                || info.uid() != uid
                || info.mode() & 0o077 != 0
                || info.nlink() != 1
                || info.len() != 0
            {
                return Err(pending_denied());
            }
        }
        Err(e) => return Err(e),
    }
    cancelled(cancel)?;
    verify_pending_name(compat, &dir, pin, uid)?;
    no_replace(compat, OsStr::new(PENDING), "pfx")?;
    compat.sync_all()
}

fn escrow_generated_link(
    compat: &File,
    parent: &File,
    leaf: &OsStr,
    current: &Path,
) -> io::Result<()> {
    let destination = beneath(parent).join(leaf);
    let prior = fs::symlink_metadata(&destination)?;
    if !prior.is_symlink() || fs::read_link(&destination)? != current {
        return Err(pending_denied());
    }
    // Never overwrite either path. An uncooperative same-user replacement
    // is restored, or retained in escrow if destination became occupied.
    let temp = tempfile::Builder::new()
        .prefix(".nexus-link-escrow-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(beneath(compat))?;
    let holder = directory(temp.path())?;
    transfer_no_replace(parent, leaf, &holder, OsStr::new("previous"))?;
    let moved = beneath(&holder).join("previous");
    let expected = fs::symlink_metadata(&moved)
        .is_ok_and(|m| m.is_symlink() && (m.dev(), m.ino()) == (prior.dev(), prior.ino()))
        && fs::read_link(&moved).is_ok_and(|target| target == current);
    if !expected {
        if transfer_no_replace(&holder, OsStr::new("previous"), parent, leaf).is_err() {
            let _ = temp.keep();
            compat.sync_all()?;
        }
        return Err(pending_denied());
    }
    Ok(())
}

fn no_replace(dir: &File, stage: &OsStr, name: &str) -> io::Result<()> {
    transfer_no_replace(dir, stage, dir, OsStr::new(name))
}

fn transfer_no_replace(from: &File, old: &OsStr, to: &File, new: &OsStr) -> io::Result<()> {
    let old = CString::new(old.as_bytes())?;
    let new = CString::new(new.as_bytes())?;
    let n = unsafe {
        nix::libc::renameat2(
            from.as_raw_fd(),
            old.as_ptr(),
            to.as_raw_fd(),
            new.as_ptr(),
            nix::libc::RENAME_NOREPLACE,
        )
    };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
fn settings_map<'a>(
    state: &'a mut Value,
    key: &str,
) -> io::Result<&'a mut serde_json::Map<String, Value>> {
    if state[key].is_null() {
        state[key] = json!({});
    }
    state[key]
        .as_object_mut()
        .filter(|r| r.len() <= 2048)
        .ok_or_else(denied)
}
fn bind(state: &mut Value, row: &Row, dest: &Path) -> io::Result<()> {
    let id = row.game["id"].as_str().ok_or_else(denied)?;
    if state["games"].is_null() {
        state["games"] = json!([]);
    }
    let games = state["games"]
        .as_array_mut()
        .filter(|v| v.len() < 2048)
        .ok_or_else(denied)?;
    let mut existing = games
        .iter()
        .enumerate()
        .filter(|(_, g)| g["id"] == id || g["path"] == row.game["path"]);
    if let Some((index, previous)) = existing.next() {
        if ["id", "path", "storeId", "packageName"]
            .into_iter()
            .any(|key| previous[key] != row.game[key])
            || existing.next().is_some()
        {
            return Err(denied());
        }
        games[index]["importedRuntimeContext"] = row.game["importedRuntimeContext"].clone();
    } else {
        games.push(row.game.clone());
    }
    // Do not replace the current game's metadata or saved account preference.
    let preferences = settings_map(state, "gamePreferences")?
        .entry(id)
        .or_insert_with(|| json!({}));
    if !preferences.is_object() {
        return Err(denied());
    }
    preferences["runtimePrefixIdentity"] = Identity::Named(row.name.clone()).value();
    preferences["runtimePrefixDataRoot"] = json!(dest);
    Ok(())
}
fn apply(plan: &Plan, state: &mut Value, lease: &File, cancel: &AtomicBool) -> io::Result<Value> {
    let uid = owner()?;
    let old = legacy_profile(&plan.locations.config)?.ok_or_else(denied)?;
    closed(&old)?;
    // Reserve the eventual named binding without creating a usable Wine prefix.
    for row in &plan.rows {
        cancelled(cancel)?;
        bind(state, row, &plan.locations.dest)?;
    }
    state["saveImportOfferDismissed"] = true.into();
    let dest = plan.locations.destination(true, uid)?;
    let compat = destination_compatdata(&dest, &plan.locations.dest, uid, true)?;
    compat
        .try_lock()
        .map_err(|_| invalid("Another Nexus save import is using the destination."))?;
    let mut staged = Vec::new();
    for row in &plan.rows {
        cancelled(cancel)?;
        closed(&old)?;
        let from = legacy_container(&row.compat, uid)?;
        from.try_lock()
            .map_err(|_| invalid("Close the other launcher or game before importing its saves."))?;
        let _proton_lock = match regular(&beneath(&from).join("pfx.lock")) {
            Ok(lock) if lock.metadata()?.is_file() => {
                lock.try_lock()
                    .map_err(|_| invalid("Close the previous game before importing its saves."))?;
                Some(lock)
            }
            Ok(_) => return Err(denied()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let pfx = directory(&beneath(&from).join("pfx"))?;
        let info = pfx.metadata()?;
        crate::core::check_game_data_container(&row.compat.join("pfx"), &info, uid)?;
        if (info.dev(), info.ino()) != row.stamp || entry_exists(&beneath(&compat).join(&row.name))?
        {
            return Err(denied());
        }
        let temp = tempfile::Builder::new()
            .prefix(".save-import-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(beneath(&compat))?;
        let slot = directory(temp.path())?;
        let target = child(&slot, OsStr::new(PENDING), uid, true)?;
        let (inventory, root_stamp, deferred) =
            copy_tree(&pfx, &target, row, &plan.locations.home, uid, cancel)?;
        let id = row.game["id"].as_str().ok_or_else(denied)?;
        write_pending(&slot, &target, id, &row.runtime_root, deferred, uid, cancel)?;
        let mut binding =
            json!({"layout":"named","schema":4,"gameId":row.game["id"],"name":row.name});
        if let Some(schema) = row.schema {
            binding["prefixSchema"] = schema.into();
            binding["arch"] = "x64".into();
        }
        let mut marker = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(beneath(&slot).join(MARKER))?;
        marker.write_all(&serde_json::to_vec(&binding)?)?;
        marker.sync_all()?;
        slot.sync_all()?;
        staged.push((row, temp, from, _proton_lock, pfx, inventory, root_stamp));
    }
    cancelled(cancel)?;
    closed(&old)?;
    for (row, _, _, _, pfx, expected, root) in &staged {
        let mut current = BTreeMap::new();
        let path = row.compat.join("pfx");
        let old_data = row.runtime_root.parent().ok_or_else(denied)?;
        let reopened = legacy_container(&path, uid)?;
        if Stamp::new(&pfx.metadata()?) != *root
            || Stamp::new(&reopened.metadata()?) != *root
        {
            return Err(denied());
        }
        inventory(
            pfx,
            Path::new(""),
            &mut current,
            uid,
            root.0,
            0,
            cancel,
            InventoryRole::LegacySource { confined: confined_legacy_source(&reopened, &path, old_data, uid)? },
        )?;
        if Stamp::new(&pfx.metadata()?) != *root || inventory_fingerprint(&current) != *expected {
            return Err(denied());
        }
    }
    cancelled(cancel)?;
    closed(&old)?;
    for (row, temp, ..) in &staged {
        no_replace(
            &compat,
            temp.path().file_name().ok_or_else(denied)?,
            &row.name,
        )?;
        compat.sync_all()?;
        let id = row.game["id"].as_str().ok_or_else(denied)?;
        core_prefix::verify_for_preparation(
            &plan.locations.dest,
            id,
            &Identity::Named(row.name.clone()),
            row.schema,
        )?;
    }
    // No profile write was made on cancellation or failed verification. If
    // interrupted between directory publication and this write, leave the
    // verified orphan intact rather than delete a possibly referenced copy.
    save(lease, state)?;
    Ok(json!({"imported":plan.rows.len(),"keptOriginals":true,"activationPending":true}))
}

pub(crate) fn dismiss(profile: &Path) -> io::Result<Value> {
    let uid = owner()?;
    let lease = profile_directory(profile, uid)?;
    lease.try_lock()?;
    let mut state = read_state(&lease, uid)?;
    state["saveImportOfferDismissed"] = true.into();
    save(&lease, &state)?;
    Ok(json!({"dismissed":true}))
}

pub(crate) enum Outcome {
    Preview(Plan),
    Applied(Value),
}
#[derive(Default)]
pub(crate) struct Service {
    pub reviewed: Option<Plan>,
    job: Option<(
        String,
        bool,
        Arc<AtomicBool>,
        JoinHandle<io::Result<Outcome>>,
    )>,
}
impl Drop for Service {
    fn drop(&mut self) {
        self.cancel();
        if let Some((_, true, _, worker)) = self.job.take() {
            let _ = worker.join();
        }
    }
}
impl Service {
    pub fn mutating(&self) -> bool {
        self.job.as_ref().is_some_and(|job| job.1)
    }
    pub fn cancel(&self) {
        if let Some(job) = &self.job {
            job.2.store(true, Ordering::Release);
        }
    }
    pub fn start(
        &mut self,
        profile: &Path,
        id: &str,
        method: &str,
        args: &[Value],
    ) -> io::Result<()> {
        if self.job.is_some() {
            return Err(invalid("A saved-data check or import is already running."));
        }
        let profile = profile.to_owned();
        let cancel = Arc::new(AtomicBool::new(false));
        let mutating = method == APPLY;
        let worker = if mutating {
            let [Value::String(token)] = args else {
                return Err(denied());
            };
            let reviewed = self
                .reviewed
                .take()
                .filter(|p| !p.rows.is_empty() && p.review == *token)
                .ok_or_else(|| {
                    invalid("Review the saved-data locations again before importing.")
                })?;
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                let uid = owner()?;
                let lease = profile_directory(&profile, uid)?;
                lease.try_lock().map_err(|_| {
                    invalid("Finish the current launcher operation before importing saved data.")
                })?;
                let mut state = read_state(&lease, uid)?;
                let snapshot = crate::core::snapshot_including_hidden(&profile)?;
                let fresh = scan(Locations::current()?, &snapshot, false)?;
                if fresh.review != reviewed.review {
                    return Err(invalid(
                        "The old library or destination changed. Review the saved data again.",
                    ));
                }
                apply(&fresh, &mut state, &lease, &cancel).map(Outcome::Applied)
            })
        } else {
            let [Value::Bool(automatic)] = args else {
                return Err(denied());
            };
            let automatic = *automatic;
            self.reviewed = None;
            std::thread::spawn(move || {
                scan(
                    Locations::current()?,
                    &crate::core::snapshot_including_hidden(&profile)?,
                    automatic,
                )
                .map(Outcome::Preview)
            })
        };
        self.job = Some((id.into(), mutating, cancel, worker));
        Ok(())
    }
    pub fn poll(&mut self) -> Option<(String, io::Result<Value>)> {
        if !self.job.as_ref()?.3.is_finished() {
            return None;
        }
        let (id, _, _, worker) = self.job.take()?;
        let result = worker
            .join()
            .unwrap_or_else(|_| Err(denied()))
            .map(|outcome| match outcome {
                Outcome::Applied(result) => result,
                Outcome::Preview(plan) => {
                    let result = plan.view();
                    self.reviewed = Some(plan);
                    result
                }
            });
        Some((id, result))
    }
}

// The launcher capture path is read-only, uses the actual discovery code, and
// is never consulted by the authenticated IPC path.
pub(crate) fn screenshot_preview() -> io::Result<Value> {
    Ok(scan(
        Locations::current()?,
        &json!({"games":[],"settings":{}}),
        false,
    )?
    .view())
}

#[cfg(test)]
#[path = "core_save_import_tests.rs"]
mod tests;
