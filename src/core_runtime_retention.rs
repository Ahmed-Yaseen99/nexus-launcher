//! Owned runtime storage only. Never remove a current, rollback, referenced,
//! foreign, unverifiable, or mounted generation. This runs after publication,
//! not during discovery. Prefix contents are read-only during cleanup.
use super::{Dir, owner, rename_new, runtime_lock, stamp};
use crate::core::{beneath, invalid, profile_directory, read_state};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashSet},
    ffi::{CString, OsStr},
    fs::{self, File},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, symlink},
    },
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const SHARED: &str = ".nexus-active-files";
const FAMILIES: [&str; 2] = ["nexus", "nexus-cachyos"];
const MAX_ENTRIES: usize = 650_000;

fn build_id(name: &str) -> bool {
    crate::core_backend_release::hex(name, 64)
}
fn deferred() -> io::Error {
    invalid("Old runtime dependencies could not be fully checked. The old releases were kept.")
}

pub(crate) fn hold_runtime(root: &Path) -> io::Result<Option<File>> {
    // Older unversioned runtimes are not part of this store or its cleanup.
    match fs::symlink_metadata(root.join("variants")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Ok(m) if m.is_dir() => runtime_lock(&Dir::capture(root)?, true).map(Some),
        Ok(_) => Err(deferred()),
        Err(e) => Err(e),
    }
}
fn expected_target(build: &str) -> PathBuf {
    Path::new("releases").join(build).join("files")
}
pub(super) fn set_link(family: &Dir, build: &str) -> io::Result<PathBuf> {
    if !build_id(build) {
        return Err(deferred());
    }
    family.check()?;
    let expected = expected_target(build);
    let link = family.base().join(SHARED);
    match fs::read_link(&link) {
        Ok(target) if target == expected => return Ok(family.path.join(SHARED)),
        Ok(target) => {
            let mut parts = target.components();
            if !matches!((parts.next(),parts.next(),parts.next(),parts.next()),
                (Some(Component::Normal(a)),Some(Component::Normal(b)),Some(Component::Normal(c)),None)
                 if a=="releases" && c=="files" && b.to_str().is_some_and(build_id))
            {
                return Err(deferred());
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    let stage = tempfile::Builder::new()
        .prefix(".nexus-runtime-link-")
        .tempdir_in(family.base())?;
    let temp = stage.path().join("link");
    symlink(&expected, &temp)?;
    family.check()?;
    // Linux rename replaces exactly the owned link and never follows it.
    match fs::symlink_metadata(&link) {
        Ok(m) if m.file_type().is_symlink() && m.uid() == owner()? => fs::rename(&temp, &link)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => match rename_new(&temp, &link) {
            Ok(()) => (),
            Err(e)
                if e.kind() == io::ErrorKind::AlreadyExists
                    && fs::read_link(&link)? == expected =>
            {
                ()
            }
            Err(e) => return Err(e),
        },
        _ => return Err(deferred()),
    }
    family.fd.sync_all()?;
    Ok(family.path.join(SHARED))
}

/// When Play holds the runtime root shared, its verified build is also the
/// correct target for prefix files. Legacy and independent fixture layouts
/// keep their original behavior.
pub(crate) fn managed_runtime_root(runtime: &Path) -> Option<&Path> {
    let Some(build) = runtime
        .file_name()
        .and_then(OsStr::to_str)
        .filter(|s| build_id(s))
    else {
        return None;
    };
    let Some(releases) = runtime
        .parent()
        .filter(|p| p.file_name() == Some(OsStr::new("releases")))
    else {
        return None;
    };
    let Some(family) = releases.parent().filter(|p| {
        p.file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|s| FAMILIES.contains(&s))
    }) else {
        return None;
    };
    let Some(root) = family
        .parent()
        .filter(|p| p.file_name() == Some(OsStr::new("variants")))
        .and_then(Path::parent)
    else {
        return None;
    };
    Some(root)
}

pub(crate) fn current_files(runtime: &Path) -> io::Result<Option<PathBuf>> {
    let Some(root) = managed_runtime_root(runtime) else {
        return Ok(None);
    };
    let family = runtime
        .parent()
        .and_then(Path::parent)
        .ok_or_else(deferred)?;
    let build = runtime
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(deferred)?;
    let (_, pointer) =
        crate::core_runtime::update_pointer(root, family.file_name().unwrap().to_str().unwrap())?;
    if pointer["buildId"] != build {
        return Err(deferred());
    }
    set_link(&Dir::capture(family)?, build).map(Some)
}

fn lexical(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                clean.pop();
            }
            Component::CurDir => (),
            _ => clean.push(part.as_os_str()),
        }
    }
    clean
}
fn noted(path: &Path, releases: &Path, retained: &mut HashSet<String>) {
    if let Ok(rest) = path.strip_prefix(releases) {
        if let Some(id) = rest
            .components()
            .next()
            .and_then(|p| p.as_os_str().to_str())
            .filter(|p| build_id(p))
        {
            retained.insert(id.into());
        }
    }
}
fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Runtime cleanup cancelled",
        ))
    } else {
        Ok(())
    }
}
fn budget(n: &mut usize, depth: usize) -> io::Result<()> {
    if *n >= MAX_ENTRIES || depth > 64 {
        Err(deferred())
    } else {
        *n += 1;
        Ok(())
    }
}
fn scan_links(
    dir: &Path,
    releases: &Path,
    used: &mut HashSet<String>,
    count: &mut usize,
    depth: usize,
    uid: u32,
    cancel: &AtomicBool,
    visit: &impl Fn(&Path) -> io::Result<()>,
) -> io::Result<()> {
    check(cancel)?;
    budget(count, depth)?;
    let info = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound && depth == 0 => return Ok(()),
        Err(e) => return Err(e),
    };
    if info.uid() != uid {
        return Err(deferred());
    }
    if info.file_type().is_symlink() {
        // Do not follow directory symlinks. Standard Proton user folders can
        // link outside the prefix; resolve the link only to find runtime refs.
        let link = fs::read_link(dir)?;
        let joined = if link.is_absolute() {
            link
        } else {
            dir.parent().ok_or_else(deferred)?.join(link)
        };
        let target = lexical(&joined);
        visit(&target)?;
        noted(&target, releases, used);
        if let Ok(path) = joined.canonicalize() {
            noted(&path, releases, used);
        }
        if depth == 0 {
            return Err(deferred());
        }
    } else if info.is_dir() {
        if info.mode() & 0o022 != 0 {
            return Err(deferred());
        }
        for item in fs::read_dir(dir)? {
            scan_links(
                &item?.path(),
                releases,
                used,
                count,
                depth + 1,
                uid,
                cancel,
                visit,
            )?;
        }
    }
    Ok(())
}
fn configured_roots(state: &Value, roots: &mut BTreeSet<PathBuf>) -> io::Result<()> {
    fn add(roots: &mut BTreeSet<PathBuf>, raw: &Value, parent: bool) -> io::Result<()> {
        if raw.is_null() || raw == "" {
            return Ok(());
        }
        let s = raw
            .as_str()
            .filter(|s| s.len() <= 4096 && !s.chars().any(char::is_control))
            .ok_or_else(deferred)?;
        let path = Path::new(s);
        if !path.is_absolute() || lexical(path) != path {
            return Err(deferred());
        }
        let path = if parent {
            path.parent().ok_or_else(deferred)?
        } else {
            path
        };
        roots.insert(path.into());
        Ok(())
    }
    add(roots, &state["settings"]["runtimeRoot"], true)?;
    if let Some(rows) = state["games"].as_array() {
        if rows.len() > 2048 {
            return Err(deferred());
        }
        for g in rows {
            add(roots, &g["runtimePrefixDataRoot"], false)?;
            add(roots, &g["importedRuntimeContext"]["dataRoot"], false)?;
        }
    }
    if let Some(prefs) = state["gamePreferences"].as_object() {
        if prefs.len() > 2048 {
            return Err(deferred());
        }
        for g in prefs.values() {
            add(roots, &g["runtimePrefixDataRoot"], false)?;
        }
    }
    if roots.len() > 96 {
        return Err(deferred());
    }
    Ok(())
}
fn prefix_roots(runtime: &Dir, profile: &Path) -> io::Result<(BTreeSet<PathBuf>, Vec<File>)> {
    let uid = owner()?;
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(deferred)?;
    let xdg = |name, default: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(default))
    };
    let mut roots = BTreeSet::from([
        runtime.path.parent().ok_or_else(deferred)?.to_path_buf(),
        home.join(".local/share/xodus-nexus"),
        xdg("XDG_DATA_HOME", ".local/share").join("nexus"),
    ]);
    if let Some(old) = crate::core_import::legacy_profile(&xdg("XDG_CONFIG_HOME", ".config"))? {
        // An older client has no shared runtime lease. Do not collect under it.
        match fs::read_link(beneath(&old).join("SingletonLock")) {
            Ok(target) => match target
                .to_str()
                .and_then(|s| s.rsplit_once('-'))
                .and_then(|(_, p)| p.parse::<u32>().ok())
            {
                Some(pid) if pid > 0 && !Path::new("/proc").join(pid.to_string()).exists() => (),
                _ => return Err(deferred()),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        if let Some(state) = crate::core_import::legacy_state(&old)? {
            configured_roots(&state, &mut roots)?;
        }
    }
    if crate::app_paths::APPIMAGE && !cfg!(test) {
        // Installed AppImages admit one selected profile, unlike the local
        // development slot tree. Include it in the retention check as before.
        crate::app_paths::check_retention_profile(profile, uid)?;
        let opened = profile_directory(profile, uid)?;
        configured_roots(&read_state(&opened, uid)?, &mut roots)?;
        return Ok((roots, vec![opened]));
    }
    let mut leases = Vec::new();
    let mut entries_left = 512;
    let mut found_root = false;
    for root in crate::app_paths::source_profile_roots() {
        match fs::symlink_metadata(&root) {
            Ok(info) if info.is_dir() => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            _ => return Err(deferred()),
        }
        let dir = Dir::capture(&root)?;
        found_root = true;
        for entry in fs::read_dir(dir.base())? {
            if entries_left == 0 { return Err(deferred()); }
            entries_left -= 1;
            let entry = entry?;
            if !entry.file_type()?.is_dir() { continue; }
            let service = dir.path.join(entry.file_name()).join("service");
            let opened = match profile_directory(&service, uid) {
                Ok(fd) => fd,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if service != profile { opened.try_lock().map_err(|_| deferred())?; }
            configured_roots(&read_state(&opened, uid)?, &mut roots)?;
            leases.push(opened);
        }
    }
    if !found_root { return Err(deferred()); }
    Ok((roots, leases))
}
fn active_processes(runtime: &Path) -> io::Result<()> {
    let uid = owner()?;
    let own = std::process::id();
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == own {
            continue;
        }
        let path = entry.path();
        let m = match fs::metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if m.uid() != uid {
            continue;
        }
        if fs::read_link(path.join("exe")).is_ok_and(|exe| exe.starts_with(runtime)) {
            return Err(deferred());
        }
        let cmd = match File::open(path.join("cmdline")) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let mut raw = Vec::new();
        cmd.take(2 * 1024 * 1024).read_to_end(&mut raw)?;
        if raw.split(|c| *c == 0).any(|arg| {
            arg == b"--rust-core"
                || arg == b"nexus-rust-proton-runner"
                || Path::new(OsStr::from_bytes(arg)).starts_with(runtime)
        }) {
            return Err(deferred());
        }
    }
    Ok(())
}
// Verify that recursive removal cannot cross a mounted directory (including a
// bind mount with the same device id). statx does not follow runtime symlinks.
fn mount_id(path: &Path) -> io::Result<u64> {
    let name = CString::new(path.as_os_str().as_bytes())?;
    let mut result = std::mem::MaybeUninit::<nix::libc::statx>::zeroed();
    let mask = nix::libc::STATX_MNT_ID;
    let rc = unsafe {
        nix::libc::statx(
            nix::libc::AT_FDCWD,
            name.as_ptr(),
            nix::libc::AT_SYMLINK_NOFOLLOW,
            mask,
            result.as_mut_ptr(),
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let result = unsafe { result.assume_init() };
    if result.stx_mask & mask == 0 {
        return Err(deferred());
    }
    Ok(result.stx_mnt_id)
}
fn owned_tree(
    path: &Path,
    mount: u64,
    uid: u32,
    count: &mut usize,
    depth: usize,
    cancel: &AtomicBool,
) -> io::Result<()> {
    check(cancel)?;
    budget(count, depth)?;
    let m = fs::symlink_metadata(path)?;
    if m.uid() != uid
        || mount_id(path)? != mount
        || (!m.file_type().is_symlink() && m.mode() & 0o022 != 0)
    {
        return Err(deferred());
    }
    if m.is_dir() {
        for item in fs::read_dir(path)? {
            owned_tree(&item?.path(), mount, uid, count, depth + 1, cancel)?;
        }
    } else if !m.is_file() && !m.file_type().is_symlink() {
        return Err(deferred());
    }
    Ok(())
}

fn prune(
    runtime: &Dir,
    family: &Dir,
    name: &str,
    keep: &HashSet<String>,
    cancel: &AtomicBool,
) -> io::Result<usize> {
    let releases = Dir::capture(&family.path.join("releases"))?;
    let receipts = Dir::capture(&family.path.join("receipts"))?;
    let mut removed = 0;
    let mount = mount_id(&releases.path)?;
    for entry in fs::read_dir(releases.base())? {
        check(cancel)?;
        let entry = entry?;
        let id = entry.file_name();
        let Some(id) = id.to_str().filter(|id| build_id(id) && !keep.contains(*id)) else {
            continue;
        };
        let Ok(raw) = receipts.read(&format!("{id}.json"), 64 * 1024) else {
            continue;
        };
        let Ok(receipt) = serde_json::from_slice::<Value>(&raw) else {
            continue;
        };
        if receipt["buildId"] != id
            || crate::core_runtime::verify_managed_build(&runtime.path, name, &receipt, false)
                .is_err()
        {
            continue;
        }
        let candidate = releases.path.join(id);
        let held = Dir::capture(&candidate)?;
        let original = stamp(&held.fd.metadata()?);
        owned_tree(&candidate, mount, owner()?, &mut 0, 0, cancel)?;
        active_processes(&runtime.path)?;
        releases.check()?;
        held.check()?;
        if stamp(&fs::symlink_metadata(&candidate)?) != original {
            return Err(deferred());
        }
        check(cancel)?;
        let trash = tempfile::Builder::new()
            .prefix(".nexus-runtime-retired-")
            .tempdir_in(releases.base())?;
        let target = trash.path().join(id);
        rename_new(&releases.base().join(id), &target)?;
        releases.fd.sync_all()?;
        // Removal is confined to this exact, successfully quarantined release.
        trash.close()?;
        removed += 1;
    }
    Ok(removed)
}

fn scan_store(
    runtime: &Dir,
    profile: &Path,
    releases: &Path,
    keep: &mut HashSet<String>,
    cancel: &AtomicBool,
    visit: impl Fn(&Path) -> io::Result<()>,
) -> io::Result<Vec<File>> {
    let (roots, leases) = prefix_roots(runtime, profile)?;
    let uid = owner()?;
    let mut count = 0;
    for dir in roots {
        match Dir::capture(&dir) {
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
        for leaf in ["compatdata", "prefixes", "runtime-prefixes"] {
            scan_links(
                &dir.join(leaf),
                releases,
                keep,
                &mut count,
                0,
                uid,
                cancel,
                &visit,
            )?;
        }
    }
    Ok(leases)
}

/// Existing stable pointers are switched only if the destination has each
/// file used by the already-linked managed prefixes. Absence/ambiguity is
/// a compatibility failure before changing the selected runtime.
pub(super) fn validate_followers(
    runtime: &Dir,
    family: &Dir,
    new_build: &Path,
    profile: &Path,
    cancel: &AtomicBool,
) -> io::Result<()> {
    let name = family.path.join(SHARED);
    match fs::symlink_metadata(&name) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Ok(m) if m.file_type().is_symlink() && m.uid() == owner()? => (),
        Ok(_) => return Err(deferred()),
        Err(e) => return Err(e),
    }
    active_processes(&runtime.path)?;
    scan_store(
        runtime,
        profile,
        &family.path.join("releases"),
        &mut HashSet::new(),
        cancel,
        |link| {
            if let Ok(suffix) = link.strip_prefix(&name) {
                let target = new_build.join("files").join(suffix);
                if File::open(&target).is_err() {
                    return Err(invalid(
                        "The new runtime is missing a shared prefix file. The current runtime and saves were kept.",
                    ));
                }
            }
            Ok(())
        },
    )?;
    Ok(())
}

pub(super) fn after_publication(
    runtime: &Dir,
    family: &Dir,
    name: &str,
    old: Option<&[u8]>,
    profile: &Path,
    cancel: &AtomicBool,
) -> io::Result<usize> {
    let (_, active) = crate::core_runtime::update_pointer(&runtime.path, name)?;
    let build = active["buildId"]
        .as_str()
        .filter(|s| build_id(s))
        .ok_or_else(deferred)?;
    set_link(family, build)?;
    let Some(previous) = old.map(serde_json::from_slice::<Value>).transpose()? else {
        return Ok(0);
    };
    let rollback = previous["buildId"]
        .as_str()
        .filter(|p| build_id(p) && *p != build)
        .ok_or_else(deferred)?;
    let mut keep = HashSet::from([build.to_owned(), rollback.to_owned()]);
    active_processes(&runtime.path)?;
    let _leases = scan_store(
        runtime,
        profile,
        &family.path.join("releases"),
        &mut keep,
        cancel,
        |_| Ok(()),
    )?;
    prune(runtime, family, name, &keep, cancel)
}
