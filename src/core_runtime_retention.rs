//! Owned runtime storage only. Never remove a current, rollback, referenced,
//! foreign, unverifiable, or mounted generation. This runs after publication,
//! not during discovery. Prefix contents are read-only during cleanup.
use super::{Dir, owner, rename_new, runtime_lock, stamp};
use crate::core::{beneath, directory, invalid, profile_directory, read_state};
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

#[path="core_runtime_cleanup.rs"]
pub(super) mod cleanup;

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
// Keep exactly the same resolved path, but explicitly fence out older
// launchers: their set_link accepts only the three plain path components.
fn pinned_target(build: &str) -> PathBuf {
    Path::new(".").join(expected_target(build))
}

fn read_alias(family:&Dir)->io::Result<Option<(String,bool)>> {
    family.check()?;
    let path=family.base().join(SHARED);
    let before=match fs::symlink_metadata(&path) {
        Ok(m) if m.file_type().is_symlink()&&m.uid()==owner()?=>m,
        Ok(_)=>return Err(deferred()),
        Err(e) if e.kind()==io::ErrorKind::NotFound=>return Ok(None),
        Err(e)=>return Err(e),
    };
    let target=fs::read_link(&path)?;
    if stamp(&before)!=stamp(&fs::symlink_metadata(&path)?) {return Err(deferred());}
    let mut parts=target.components();
    let pinned=parts.clone().next()==Some(Component::CurDir);
    if pinned {parts.next();}
    let (Some(Component::Normal(a)),Some(Component::Normal(b)),Some(Component::Normal(c)),None)=
        (parts.next(),parts.next(),parts.next(),parts.next()) else {return Err(deferred());};
    let id=b.to_str().filter(|id|build_id(id)).ok_or_else(deferred)?;
    let expected=if pinned {pinned_target(id)}else{expected_target(id)};
    if a!="releases" || c!="files" || target.as_os_str()!=expected.as_os_str(){return Err(deferred());}
    Ok(Some((id.into(),pinned)))
}

#[derive(Default)]
pub(super) struct Followers {anchor:Option<String>,incomplete:bool}
impl Followers {
    /// False means the old shared link must not be moved or cleaned up.
    pub(super) fn may_redirect(&self)->bool {self.anchor.is_none()}

    pub(super) fn preserve(&self,family:&Dir)->io::Result<()> {
        let Some(id)=&self.anchor else{return Ok(());};
        let Some((actual,pinned))=read_alias(family)? else{return Err(deferred());};
        if actual!=*id{return Err(deferred());}
        if pinned{return Ok(());}
        let stage=tempfile::Builder::new().prefix(".nexus-runtime-link-").tempdir_in(family.base())?;
        let link=stage.path().join("link");
        symlink(pinned_target(id),&link)?;
        if read_alias(family)?!=Some((id.clone(),false)){return Err(deferred());}
        fs::rename(link,family.base().join(SHARED))?;
        family.fd.sync_all()
    }
}

fn checked_alias_files(family:&Dir,id:&str)->io::Result<()> {
    let files=Dir::capture(&family.path.join(expected_target(id)))?;
    if family.path.join(SHARED).canonicalize()?!=files.path{return Err(deferred());}
    Ok(())
}

/// A direct rebase must be a migration of a working managed link, not an
/// opportunity to adopt an arbitrary or already broken prefix symlink.
pub(crate) fn old_managed_file(root:&Path,target:&Path)->io::Result<bool> {
    let Ok(relative)=target.strip_prefix(root.join("variants")) else{return Ok(false);};
    let mut parts=relative.components();
    let Some(Component::Normal(family))=parts.next() else{return Ok(false);};
    if !family.to_str().is_some_and(|name|FAMILIES.contains(&name)){return Ok(false);}
    let family=Dir::capture(&root.join("variants").join(family))?;
    let build=match parts.next() {
        Some(Component::Normal(link)) if link==SHARED=>{
            let Some((id,_))=read_alias(&family)? else{return Ok(false);};
            id
        }
        Some(Component::Normal(releases)) if releases=="releases"=>{
            let (Some(Component::Normal(id)),Some(Component::Normal(files)))=(parts.next(),parts.next()) else{return Ok(false);};
            let Some(id)=id.to_str().filter(|id|build_id(id)&&files=="files") else{return Ok(false);};
            id.to_owned()
        }
        _=>return Ok(false),
    };
    let files=family.path.join(expected_target(&build));
    let Ok(resolved)=target.canonicalize() else{return Ok(false);};
    Ok(resolved.starts_with(&files)&&Dir::capture(&files).is_ok()&&resolved.is_file())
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
    let family=Dir::capture(family)?;
    match read_alias(&family)? {
        // Per-prefix rebase can still use the verified new build. Do not silently
        // rewrite a shared alias (including one left behind by a crash) on Play.
        Some((target,pinned))=>{
            checked_alias_files(&family,&target)?;
            Ok(Some(if pinned||target!=build{runtime.join("files")}else{family.path.join(SHARED)}))
        }
        None=>set_link(&family,build).map(Some),
    }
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
        Err(incomplete_scan("Runtime prefix scan reached its safety limit."))
    } else {
        *n += 1;
        Ok(())
    }
}

#[derive(Debug)]
struct IncompleteScan(&'static str);
impl std::fmt::Display for IncompleteScan {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {f.write_str(self.0)}
}
impl std::error::Error for IncompleteScan {}
fn incomplete_scan(reason:&'static str)->io::Error {io::Error::other(IncompleteScan(reason))}
#[derive(Debug)]
struct MissingSharedFile;
impl std::fmt::Display for MissingSharedFile {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
        f.write_str("The new runtime is missing a shared prefix file. The current runtime and saves were kept.")
    }
}
impl std::error::Error for MissingSharedFile {}
fn scan_links(
    entry: &Path,
    logical_path: &Path,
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
    let info = match fs::symlink_metadata(entry) {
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
        let link = fs::read_link(entry)?;
        let joined = if link.is_absolute() {
            link
        } else {
            logical_path.parent().ok_or_else(deferred)?.join(link)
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
        // Prefix directories are user data, not the managed runtime store.
        // Wine and Proton can create directories under umask 0002. Check
        // their links rather than rejecting or skipping the subtree.
        let dir = directory(entry)?;
        let opened = dir.metadata()?;
        if stamp(&info) != stamp(&opened) || opened.uid() != uid {
            return Err(deferred());
        }
        if opened.mode() & 0o002 != 0 {
            return Err(incomplete_scan("A prefix directory is writable by other users."));
        }
        for item in fs::read_dir(beneath(&dir))? {
            let item = item?;
            scan_links(
                &item.path(),
                &logical_path.join(item.file_name()),
                releases,
                used,
                count,
                depth + 1,
                uid,
                cancel,
                visit,
            )?;
        }
        if stamp(&fs::symlink_metadata(entry)?) != stamp(&opened) {
            return Err(deferred());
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
            add(roots, &g["importedRuntimeContext"]["runtimeRoot"], true)?;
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
    cleanup:Option<(&super::Work,&dyn Fn()->io::Result<()>)>,
    removed:&mut usize,
) -> io::Result<()> {
    let releases = Dir::capture(&family.path.join("releases"))?;
    let receipts = Dir::capture(&family.path.join("receipts"))?;
    let mount = mount_id(&releases.path)?;
    for entry in fs::read_dir(releases.base())? {
        check(cancel)?;
        if let Some((work,_))=cleanup{work.check()?;}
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
            || crate::core_runtime::verify_managed_build(&runtime.path, name, &receipt, cleanup.is_some())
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
        if let Some((_,bound))=cleanup{bound()?;}
        check(cancel)?;
        let trash = tempfile::Builder::new()
            .prefix(".nexus-runtime-retired-")
            .tempdir_in(releases.base())?;
        let target = trash.path().join(id);
        rename_new(&releases.base().join(id), &target)?;
        releases.fd.sync_all()?;
        // Removal is confined to this exact, successfully quarantined release.
        trash.close()?;
        *removed += 1;
    }
    Ok(())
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
        scan_data_root(&dir, releases, keep, &mut count, uid, cancel, &visit).map_err(|error| {
            // Only ordinary prefix traversal failures are eligible for the
            // preserved-alias fallback. Profile/active-client errors and a
            // positive incompatible file finding are not scan uncertainty.
            if error.kind()==io::ErrorKind::Interrupted || error.get_ref().is_some_and(|e|e.is::<IncompleteScan>()||e.is::<MissingSharedFile>()) {error}
            else {incomplete_scan("Some existing prefix dependencies could not be inspected.")}
        })?;
    }
    Ok(leases)
}

fn scan_data_root(
    path: &Path,
    releases: &Path,
    keep: &mut HashSet<String>,
    count: &mut usize,
    uid: u32,
    cancel: &AtomicBool,
    visit: &impl Fn(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let expected = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if path.canonicalize()? != path {
        return Err(deferred());
    }
    let dir = directory(path)?;
    let meta = dir.metadata()?;
    if stamp(&expected) != stamp(&meta) || meta.uid() != uid || meta.mode() & 0o002 != 0 {
        return Err(deferred());
    }
    for leaf in ["compatdata", "prefixes", "runtime-prefixes"] {
        scan_links(&beneath(&dir).join(leaf), &path.join(leaf), releases, keep, count, 0, uid, cancel, visit)?;
    }
    if stamp(&fs::symlink_metadata(path)?) != stamp(&meta) {
        return Err(deferred());
    }
    Ok(())
}

/// Move the shared link only after proving the whole prefix dependency set.
/// If a bounded scan is incomplete, keep that link on the old verified build
/// and let Play rebase each already-managed prefix against the current build.
fn keep_alias(runtime:&Dir,family:&Dir,anchor:String,incomplete:bool)->io::Result<Followers> {
    let family_name=family.path.file_name().and_then(OsStr::to_str).ok_or_else(deferred)?;
    let receipts=Dir::capture(&family.path.join("receipts"))?;
    let receipt:Value=serde_json::from_slice(&receipts.read(&format!("{anchor}.json"),64*1024)?)?;
    if receipt["buildId"]!=anchor{return Err(deferred());}
    crate::core_runtime::verify_managed_build(&runtime.path,family_name,&receipt,false)?;
    checked_alias_files(family,&anchor)?;
    Ok(Followers{anchor:Some(anchor),incomplete})
}

/// A verified in-channel update need not walk all prefixes before selecting
/// the new build. Leave the old alias pointing at exactly the old files;
/// automatic reclamation can then prove what the prefixes actually use.
pub(super) fn preserve_for_published_update(runtime:&Dir,family:&Dir,cancel:&AtomicBool)->io::Result<Followers> {
    check(cancel)?;
    active_processes(&runtime.path)?;
    let Some((anchor,_))=read_alias(family)? else{return Ok(Followers::default());};
    keep_alias(runtime,family,anchor,false)
}

pub(super) fn validate_followers(
    runtime: &Dir,
    family: &Dir,
    new_build: &Path,
    profile: &Path,
    cancel: &AtomicBool,
) -> io::Result<Followers> {
    let name = family.path.join(SHARED);
    let Some((anchor,pinned))=read_alias(family)? else{return Ok(Followers::default());};
    active_processes(&runtime.path)?;
    if pinned {
        check(cancel)?;
        // Still check profile identity/other Launcher leases, but don't try
        // again to prove a dependency set that we're explicitly retaining.
        let _scope=prefix_roots(runtime,profile)?;
        return keep_alias(runtime,family,anchor,false);
    }
    match scan_store(
        runtime,
        profile,
        &family.path.join("releases"),
        &mut HashSet::new(),
        cancel,
        |link| {
            if let Ok(suffix) = link.strip_prefix(&name) {
                let target = new_build.join("files").join(suffix);
                if File::open(&target).is_err() {
                    return Err(io::Error::other(MissingSharedFile));
                }
            }
            Ok(())
        },
    ) {
        Ok(_)=>Ok(Followers::default()),
        Err(e) if e.get_ref().is_some_and(|e|e.is::<IncompleteScan>())=>{check(cancel)?;keep_alias(runtime,family,anchor,true)},
        Err(e)=>Err(e),
    }
}

pub(super) fn after_publication(
    runtime: &Dir,
    family: &Dir,
    name: &str,
    old: Option<&[u8]>,
    followers:&Followers,
    profile: &Path,
    cancel: &AtomicBool,
) -> io::Result<usize> {
    let (_, active) = crate::core_runtime::update_pointer(&runtime.path, name)?;
    let build = active["buildId"]
        .as_str()
        .filter(|s| build_id(s))
        .ok_or_else(deferred)?;
    // Unknown dependencies may exist even outside the folders we scanned.
    // Don't scan twice on a failed pass. Future cleanup can retry, but the
    // legacy anchor is still retained even after a complete check.
    if followers.incomplete{return Ok(0);}
    match &followers.anchor {
        Some(anchor)=>{
            if read_alias(family)?!=Some((anchor.clone(),true)){return Err(deferred());}
            checked_alias_files(family,anchor)?;
        }
        None=>{set_link(family,build)?;}
    }
    let Some(previous) = old.map(serde_json::from_slice::<Value>).transpose()? else {
        return Ok(0);
    };
    let rollback = previous["buildId"]
        .as_str()
        .filter(|p| build_id(p) && *p != build)
        .ok_or_else(deferred)?;
    let mut keep = HashSet::from([build.to_owned(), rollback.to_owned()]);
    keep.extend(followers.anchor.iter().cloned());
    active_processes(&runtime.path)?;
    let _leases = scan_store(
        runtime,
        profile,
        &family.path.join("releases"),
        &mut keep,
        cancel,
        |_| Ok(()),
    )?;
    let mut removed=0;
    prune(runtime, family, name, &keep, cancel,None,&mut removed)?;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, os::unix::fs::PermissionsExt};

    #[test]
    fn scan_budget_returns_only_the_typed_incomplete_kind() {
        let mut count=MAX_ENTRIES-1;
        assert!(budget(&mut count,0).is_ok());
        let e=budget(&mut count,0).unwrap_err();
        assert!(e.get_ref().unwrap().is::<IncompleteScan>());
        assert!(deferred().get_ref().is_none_or(|e|!e.is::<IncompleteScan>()));
    }

    #[test]
    fn scan_scope_includes_the_parent_of_runtime_only_imports() {
        let state=serde_json::json!({"settings":{"runtimeRoot":"/owned/native/runtimes"},"games":[
            {"importedRuntimeContext":{"runtimeRoot":"/owned/other/runtimes"}}
        ]});
        let mut roots=BTreeSet::new();configured_roots(&state,&mut roots).unwrap();
        assert_eq!(roots,BTreeSet::from([PathBuf::from("/owned/native"),PathBuf::from("/owned/other")]));
    }

    #[test]
    fn prefix_scan_reads_owned_group_writable_directories_and_keeps_referenced_builds() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().canonicalize().unwrap();
        let cache = data.join("compatdata/game/pfx/drive_c/ProgramData/Package Cache");
        fs::create_dir_all(&cache).unwrap();
        for dir in [&data, &data.join("compatdata"), &cache] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o775)).unwrap();
        }
        let family = data.join("runtimes/variants/nexus");
        let releases = family.join("releases");
        let id = "a".repeat(64);
        let files = releases.join(&id).join("files");
        fs::create_dir_all(&files).unwrap();
        fs::write(files.join("module.dll"), b"fixture").unwrap();
        symlink(expected_target(&id), family.join(SHARED)).unwrap();
        let stable = family.join(SHARED).join("module.dll");
        symlink("../../../../../../runtimes/variants/nexus/.nexus-active-files/module.dll", cache.join("relative.dll")).unwrap();
        symlink(files.join("module.dll"), cache.join("direct.dll")).unwrap();
        // Never traverse a user symlink to a different directory.
        let outside = data.join("unscanned");
        fs::create_dir(&outside).unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o777)).unwrap();
        symlink(&outside, cache.join("user-folder")).unwrap();
        let seen = RefCell::new(Vec::new());
        let mut keep = HashSet::new();
        scan_data_root(&data, &releases, &mut keep, &mut 0, owner().unwrap(), &AtomicBool::new(false), &|path| {
            seen.borrow_mut().push(path.to_owned());
            Ok(())
        }).unwrap();
        assert_eq!(keep, HashSet::from([id]));
        assert!(seen.borrow().contains(&stable));
        assert_eq!(fs::symlink_metadata(&cache).unwrap().mode() & 0o777, 0o775);
    }

    #[test]
    fn prefix_scan_rejects_world_writable_foreign_and_symlinked_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().canonicalize().unwrap();
        let cache = data.join("compatdata/game/pfx/Wine Cache");
        fs::create_dir_all(&cache).unwrap();
        let scan = |uid| scan_data_root(&data, &data.join("releases"), &mut HashSet::new(), &mut 0, uid, &AtomicBool::new(false), &|_| Ok(()));
        let uid = owner().unwrap();
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(scan(uid).is_err());
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(scan(uid).is_ok());
        assert!(scan(uid.wrapping_add(1)).is_err());
        symlink(&cache, data.join("prefixes")).unwrap();
        assert!(scan(uid).is_err());
    }

    #[test]
    #[ignore = "explicit read-only audit of existing prefix directories"]
    fn prefix_scan_read_only_existing_data_root() {
        let data = PathBuf::from(std::env::var_os("NEXUS_PREFIX_SCAN_DATA_ROOT").unwrap());
        let runtime = data.join("runtimes/variants");
        let uid = owner().unwrap();
        for name in FAMILIES {
            let family = runtime.join(name);
            let stable = family.join(SHARED);
            let mut keep = HashSet::new();
            let mut count = 0;
            let followers = std::cell::Cell::new(0usize);
            scan_data_root(&data, &family.join("releases"), &mut keep, &mut count, uid,
                &AtomicBool::new(false), &|path| {
                    if path.starts_with(&stable) { followers.set(followers.get()+1); }
                    Ok(())
                }).unwrap();
            eprintln!("{name}: {count} prefix entries, {} stable followers, {} referenced generations", followers.get(), keep.len());
        }
    }
}
