//! Relocatable package paths and isolated profiles for source builds.
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use crate::core::{beneath, directory, invalid};

pub(crate) const APPIMAGE: bool = cfg!(feature = "appimage");
const SOURCE_PROFILES: &str = "profiles";
const PREVIOUS_PROFILES: &str = "rust-profiles";
const RUNNER_DATA_HOME: &str = "NEXUS_RUNNER_DATA_HOME";
const RUNNER_LAYOUT: &str = "NEXUS_RUNNER_PROFILE_LAYOUT";
static APP_PATHS: OnceLock<AppPaths> = OnceLock::new();

struct AppPaths {
    data_home: PathBuf,
    layout: ProfileLayout,
}

#[derive(Clone, Copy)]
enum ProfileLayout {
    Standard,
    InitialAppImage,
}
impl ProfileLayout {
    fn directories(self) -> &'static [&'static str] {
        match self {
            Self::Standard => &["profile"],
            Self::InitialAppImage => &[PREVIOUS_PROFILES, "default", "service"],
        }
    }
    fn path(self, root: &Path) -> PathBuf {
        self.directories()
            .iter()
            .fold(root.to_owned(), |p, name| p.join(name))
    }
    fn tag(self) -> &'static str {
        match self {
            Self::Standard => "profile",
            Self::InitialAppImage => "initial-appimage",
        }
    }
    fn open(self, mut parent: File, owner: u32, create: bool) -> io::Result<File> {
        for name in self.directories() {
            parent = private_dir(&parent, name.as_ref(), owner, create)?;
        }
        Ok(parent)
    }
}

fn absolute(input: OsString) -> Option<PathBuf> {
    let p = PathBuf::from(input);
    (p.is_absolute()
        && p.as_os_str().len() <= 2048
        && p.to_str().is_some_and(|s| !s.chars().any(char::is_control))
        && !p.components().any(|c| matches!(c, Component::ParentDir))
        && p != Path::new("/"))
    .then(|| p.components().collect())
}

fn data_home(xdg: Option<OsString>, home: Option<OsString>) -> io::Result<PathBuf> {
    xdg.and_then(absolute)
        .or_else(|| home.and_then(absolute).map(|p| p.join(".local/share")))
        .ok_or_else(|| {
            invalid(
                "The user data directory is unavailable. Set HOME or an absolute XDG_DATA_HOME.",
            )
        })
}

// Resolve only the user-selected XDG ancestry (ordinary Fedora/Bazzite HOME
// aliases are valid). Reopen it component-by-component with no-follow and
// owner/mode checks before opening or creating any private Nexus descendant.
fn normalize_data_home(path: &Path) -> io::Result<PathBuf> {
    let mut ancestor = path;
    let mut absent = Vec::new();
    loop {
        match fs::canonicalize(ancestor) {
            Ok(mut resolved) => {
                for part in absent.iter().rev() {
                    resolved.push(part);
                }
                return absolute(resolved.into_os_string())
                    .ok_or_else(|| invalid("Invalid resolved user data directory"));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // An existing dangling symlink is not a missing directory.
                match fs::symlink_metadata(ancestor) {
                    Ok(_) => return Err(e),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e),
                }
                absent.push(
                    ancestor
                        .file_name()
                        .ok_or_else(|| invalid("Missing user data directory"))?,
                );
                ancestor = ancestor
                    .parent()
                    .ok_or_else(|| invalid("Missing user data directory"))?;
            }
            Err(e) => return Err(e),
        }
    }
}

pub(crate) fn initialize(runner: bool) -> io::Result<()> {
    if APPIMAGE {
        // The Wine runner inherits a private SDK HOME, never the desktop HOME.
        let path = if runner {
            std::env::var_os(RUNNER_DATA_HOME)
                .and_then(absolute)
                .ok_or_else(|| invalid("The game session has no verified Nexus data directory"))?
        } else {
            data_home(std::env::var_os("XDG_DATA_HOME"), std::env::var_os("HOME"))?
        };
        let data_home = normalize_data_home(&path)?;
        let layout = if runner {
            // Keep the profile captured by the running game even if another
            // image is started or the user changes their desktop environment.
            match std::env::var(RUNNER_LAYOUT).as_deref() {
                Ok("profile") => ProfileLayout::Standard,
                Ok("initial-appimage") => ProfileLayout::InitialAppImage,
                _ => return Err(invalid("The game session has no verified Nexus profile")),
            }
        } else {
            let owner = fs::metadata("/proc/self")?.uid();
            existing_layout(&data_home, owner)?
        };
        APP_PATHS
            .set(AppPaths { data_home, layout })
            .map_err(|_| invalid("The data directory is already selected"))?;
    }
    Ok(())
}

fn app_paths() -> &'static AppPaths {
    APP_PATHS
        .get()
        .expect("initialize AppImage paths before dispatch")
}

fn selected_data_home() -> &'static Path {
    &app_paths().data_home
}

pub(crate) fn forward_core(command: &mut Command) {
    if APPIMAGE {
        command.env("XDG_DATA_HOME", selected_data_home());
        if let Ok(entry) = shortcut_entry() {
            command.env("APPIMAGE", entry);
        }
    }
}

pub(crate) fn forward_runner(command: &mut Command) {
    if APPIMAGE {
        command
            .env(RUNNER_DATA_HOME, selected_data_home())
            .env(RUNNER_LAYOUT, app_paths().layout.tag());
    }
}

fn source_private_at(repo: &Path) -> PathBuf {
    let legacy = repo.join("launcher/task/private");
    // Keep an existing source checkout's data in place after a Git pull.
    // Unsafe existing paths are rejected by the normal open/owner checks.
    if matches!(fs::symlink_metadata(&legacy), Err(e) if e.kind() == io::ErrorKind::NotFound) {
        repo.join("private")
    } else {
        legacy
    }
}

pub(crate) fn source_private_root() -> PathBuf {
    static SOURCE_PRIVATE: OnceLock<PathBuf> = OnceLock::new();
    SOURCE_PRIVATE.get_or_init(|| source_private_at(Path::new(env!("CARGO_MANIFEST_DIR")))).clone()
}

pub(crate) fn profiles_root() -> PathBuf {
    source_private_root().join(SOURCE_PROFILES)
}

pub(crate) fn source_profile_roots() -> [PathBuf; 2] {
    [profiles_root(), source_private_root().join(PREVIOUS_PROFILES)]
}

pub(crate) struct SourceProfile<'a> {
    pub directory: &'static str,
    pub suffix: &'a Path,
    pub existing_only: bool,
}

/// Keep explicit paths to existing local profiles valid without migrating
/// their absolute library and save bindings or creating new profiles there.
pub(crate) fn source_profile(profile: &Path) -> io::Result<SourceProfile<'_>> {
    for (directory, existing_only) in [(SOURCE_PROFILES, false), (PREVIOUS_PROFILES, true)] {
        if let Ok(suffix) = profile.strip_prefix(source_private_root().join(directory)) {
            if suffix.components().count() < 2 || !suffix.components().all(|c| matches!(c, Component::Normal(_))) {
                return Err(invalid("Nexus needs its own isolated profile directory"));
            }
            return Ok(SourceProfile { directory, suffix, existing_only });
        }
    }
    Err(invalid("The profile must be under the isolated Nexus profile root"))
}

pub(crate) fn instance_data_directory() -> io::Result<PathBuf> {
    if APPIMAGE && !cfg!(test) {
        return Ok(selected_data_home().join("nexus"));
    }
    Ok(source_private_root())
}

pub(crate) fn default_profile() -> PathBuf {
    if APPIMAGE && !cfg!(test) {
        app_paths().layout.path(&selected_data_home().join("nexus"))
    } else if cfg!(test) {
        profiles_root().join("default/service")
    } else {
        source_default_profile(&source_private_root())
    }
}

fn source_default_profile(private: &Path) -> PathBuf {
    let previous_root = private.join(PREVIOUS_PROFILES);
    let slot = previous_root.join("default");
    let previous = slot.join("service");
    for path in [private, &previous_root, &slot, &previous] {
        match path.symlink_metadata() {
            Ok(info) if info.is_dir() => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return private.join(SOURCE_PROFILES).join("default/service");
            }
            // Preserve the old selection so the guarded open rejects unsafe
            // ancestry instead of silently showing an empty profile.
            _ => break,
        }
    }
    previous
}

pub(crate) fn admit_profile(profile: &Path) -> io::Result<()> {
    if APPIMAGE && !cfg!(test) && profile != default_profile() {
        return Err(invalid(
            "This AppImage uses the current user's Nexus profile",
        ));
    }
    Ok(())
}

fn private_dir(
    parent: &File,
    leaf: &std::ffi::OsStr,
    owner: u32,
    create: bool,
) -> io::Result<File> {
    let path = beneath(parent).join(leaf);
    let dir = match directory(&path) {
        Ok(dir) => dir,
        Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
            match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => parent.sync_all()?,
                Err(race) if race.kind() == io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e),
            }
            directory(&path)?
        }
        Err(e) => return Err(e),
    };
    let m = dir.metadata()?;
    if m.uid() != owner || m.mode() & 0o077 != 0 {
        return Err(invalid(
            "The Nexus data directory must be private and owned by the current user",
        ));
    }
    Ok(dir)
}

fn app_data(data_home: &Path, owner: u32, create: bool) -> io::Result<File> {
    let mut parent = directory(Path::new("/"))?;
    let mut behind_private_ancestor = false;
    let trusted_parent = |m: &std::fs::Metadata, behind_private_ancestor| {
        (m.uid() == owner && m.mode() & (if behind_private_ancestor { 0o002 } else { 0o022 }) == 0)
            || (m.uid() == 0 && (m.mode() & 0o022 == 0 || m.mode() & 0o1000 != 0))
    };
    for piece in data_home
        .strip_prefix("/")
        .map_err(|_| invalid("Invalid user data directory"))?
        .components()
    {
        let Component::Normal(name) = piece else {
            return Err(invalid("Invalid user data directory"));
        };
        let m = parent.metadata()?;
        // Root-owned sticky temporary directories are safe to traverse, but
        // never create a new XDG ancestor directly in them.
        if !trusted_parent(&m, behind_private_ancestor) {
            return Err(invalid("The Nexus data path passes through a shared or unowned folder. Choose a private user data location."));
        }
        // A non-searchable owned ancestor prevents other users from reaching
        // group-writable XDG directories below it. The Nexus root is still 0700.
        behind_private_ancestor |= m.uid() == owner && m.mode() & 0o011 == 0;
        parent = match directory(&beneath(&parent).join(name)) {
            Err(e)
                if create
                    && e.kind() == io::ErrorKind::NotFound
                    && m.uid() == owner
                    && (behind_private_ancestor || m.mode() & 0o022 == 0) =>
            {
                private_dir(&parent, name, owner, true)?
            }
            result => result?,
        };
    }
    let m = parent.metadata()?;
    if m.uid() != owner || !trusted_parent(&m, behind_private_ancestor) {
        return Err(invalid("The user data folder must be owned and cannot be shared outside a private ancestor."));
    }
    private_dir(&parent, "nexus".as_ref(), owner, create)
}

fn existing_layout(data_home: &Path, owner: u32) -> io::Result<ProfileLayout> {
    let base = match app_data(data_home, owner, false) {
        Ok(base) => base,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(ProfileLayout::Standard),
        Err(e) => return Err(e),
    };
    let exists = |layout: ProfileLayout| -> io::Result<bool> {
        match layout.open(base.try_clone()?, owner, false) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    };
    let current = exists(ProfileLayout::Standard)?;
    let initial = exists(ProfileLayout::InitialAppImage)?;
    match (current, initial) {
        (true,true)=>Err(invalid("Two Nexus profiles were found. Neither was changed; keep a backup before choosing which one to use.")),
        (false,true)=>Ok(ProfileLayout::InitialAppImage),
        _=>Ok(ProfileLayout::Standard),
    }
}

// Retention can run long after startup, while another image may have created
// the other layout. Keep old runtime generations if the scope is now uncertain.
pub(crate) fn check_retention_profile(profile: &Path, owner: u32) -> io::Result<()> {
    let home = selected_data_home();
    if existing_layout(home, owner)?.path(&home.join("nexus")) != profile {
        return Err(invalid("The active Nexus profile layout changed"));
    }
    Ok(())
}

pub(crate) fn prepare_instance(owner: u32) -> io::Result<()> {
    if cfg!(test) {
        return Ok(());
    }
    if APPIMAGE {
        app_data(selected_data_home(), owner, true)?;
    } else {
        let private = source_private_root();
        let parent = private.parent().ok_or_else(|| invalid("Missing source data directory"))?;
        prepare_source_instance(parent, owner)?;
    }
    Ok(())
}

fn prepare_source_instance(package: &Path, owner: u32) -> io::Result<()> {
    // A public source checkout has no `private` directory. Create just the
    // IPC parent here; don't create or migrate a profile as a side effect.
    if package.canonicalize()? != package {
        return Err(invalid("Unsafe native data directory ancestry"));
    }
    let package = directory(package)?;
    let path = beneath(&package).join("private");
    match fs::DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => package.sync_all()?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    let metadata = directory(&path)?.metadata()?;
    if metadata.uid() != owner || metadata.mode() & 0o022 != 0 {
        return Err(invalid("Unsafe native data directory"));
    }
    Ok(())
}

pub(crate) fn open_profile(profile: &Path, owner: u32, create: bool) -> io::Result<File> {
    admit_profile(profile)?;
    let base = app_data(selected_data_home(), owner, create)?;
    app_paths().layout.open(base, owner, create)
}

/// Only the default AppImage destination is created by the launcher.
/// Never follow a symlink in the private Nexus subtree.
pub(crate) fn default_runtime_path() -> Option<PathBuf> {
    (APPIMAGE && !cfg!(test)).then(|| selected_data_home().join("nexus/runtimes"))
}
pub(crate) fn existing_default_runtime(owner: u32) -> Option<PathBuf> {
    let path = default_runtime_path()?;
    let parent = app_data(selected_data_home(), owner, false).ok()?;
    private_dir(&parent, "runtimes".as_ref(), owner, false).ok()?;
    Some(path)
}
pub(crate) fn ensure_default_runtime(owner: u32) -> io::Result<()> {
    let parent = app_data(selected_data_home(), owner, true)?;
    private_dir(&parent, "runtimes".as_ref(), owner, true).map(drop)
}

pub(crate) fn application_root() -> io::Result<PathBuf> {
    if !APPIMAGE {
        return Ok(PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    }
    let exe = std::env::current_exe()?;
    let bin = exe
        .parent()
        .ok_or_else(|| invalid("Invalid AppImage layout"))?;
    let usr = bin
        .parent()
        .ok_or_else(|| invalid("Invalid AppImage layout"))?;
    if exe.file_name() != Some("nexus".as_ref())
        || bin.file_name() != Some("bin".as_ref())
        || usr.file_name() != Some("usr".as_ref())
    {
        return Err(invalid("Invalid AppImage layout"));
    }
    Ok(usr
        .parent()
        .ok_or_else(|| invalid("Invalid AppImage layout"))?
        .into())
}

/// Persistent user-selected image, not an executable under a temporary mount.
pub(crate) fn shortcut_entry() -> io::Result<PathBuf> {
    if !APPIMAGE {
        return std::env::current_exe();
    }
    let bad =
        || invalid("Save the Nexus AppImage to a permanent location before creating shortcuts");
    let path = std::env::var_os("APPIMAGE")
        .and_then(absolute)
        .ok_or_else(bad)?
        .canonicalize()?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(&path)?;
    let m = file.metadata()?;
    let owner = fs::metadata("/proc/self")?.uid();
    if !m.is_file()
        || (m.uid() != owner && m.uid() != 0)
        || m.mode() & 0o022 != 0
        || m.mode() & 0o111 == 0
    {
        return Err(bad());
    }
    let mut hdr = [0u8; 11];
    file.read_exact(&mut hdr)?;
    if &hdr[..4] != b"\x7fELF" || &hdr[8..] != b"AI\x02" {
        return Err(bad());
    }
    absolute(path.into_os_string()).ok_or_else(bad)
}

pub(crate) fn shortcut_data_home() -> Option<&'static Path> {
    APPIMAGE.then(selected_data_home)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn source_profiles_use_new_root_and_only_reopen_previous_paths() {
        let [current, previous] = source_profile_roots();
        assert_eq!(current, source_private_root().join("profiles"));
        for (root, existing_only) in [(&current, false), (&previous, true)] {
            let path = root.join("inert-source-profile/service");
            let source = source_profile(&path).unwrap();
            assert_eq!(source.existing_only, existing_only);
            assert_eq!(source.suffix, Path::new("inert-source-profile/service"));
            assert!(source_profile(&root.join("slot/../other/service")).is_err());
        }
        let unused = previous.join(format!("missing-test-profile-{}/service", std::process::id()));
        assert!(!unused.parent().unwrap().exists());
        let owner = fs::metadata("/proc/self").unwrap().uid();
        assert_eq!(crate::core::ensure_profile_directory(&unused, owner).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(!unused.parent().unwrap().exists());
        assert_eq!(ProfileLayout::Standard.path(Path::new("/fixture/nexus")), Path::new("/fixture/nexus/profile"));
    }

    #[test]
    fn source_default_does_not_hide_unsafe_previous_ancestors() {
        let sandbox = tempfile::tempdir().unwrap();
        let private = sandbox.path();
        let previous = private.join(PREVIOUS_PROFILES);
        assert_eq!(source_default_profile(private), private.join("profiles/default/service"));
        symlink("missing", &previous).unwrap();
        assert_eq!(source_default_profile(private), previous.join("default/service"));
        fs::remove_file(&previous).unwrap();
        fs::create_dir(&previous).unwrap();
        symlink("missing", previous.join("default")).unwrap();
        assert_eq!(source_default_profile(private), previous.join("default/service"));
    }

    #[test]
    fn reorganized_source_keeps_existing_private_data_in_place() {
        let repo = tempfile::tempdir().unwrap();
        assert_eq!(source_private_at(repo.path()), repo.path().join("private"));
        let legacy = repo.path().join("launcher/task/private");
        fs::create_dir_all(&legacy).unwrap();
        let profile = legacy.join("rust-profiles");
        fs::create_dir(&profile).unwrap();
        fs::write(profile.join("sentinel"), b"unchanged").unwrap();
        assert_eq!(source_private_at(repo.path()), legacy);
        assert!(!repo.path().join("private").exists());
        assert_eq!(fs::read(profile.join("sentinel")).unwrap(), b"unchanged");
    }

    #[test]
    fn fresh_source_creates_private_ipc_parent_without_touching_existing_paths() {
        let package = tempfile::tempdir().unwrap();
        let owner = fs::metadata(package.path()).unwrap().uid();
        let private = package.path().join("private");
        prepare_source_instance(package.path(), owner).unwrap();
        assert_eq!(fs::metadata(&private).unwrap().mode() & 0o777, 0o700);
        for directory in [SOURCE_PROFILES, PREVIOUS_PROFILES] {
            assert!(!private.join(directory).exists());
        }

        // Existing checkouts with the earlier mkdir workaround still work.
        fs::set_permissions(&private, fs::Permissions::from_mode(0o755)).unwrap();
        prepare_source_instance(package.path(), owner).unwrap();
        assert_eq!(fs::metadata(&private).unwrap().mode() & 0o777, 0o755);
        fs::set_permissions(&private, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(prepare_source_instance(package.path(), owner).is_err());
        assert_eq!(fs::metadata(&private).unwrap().mode() & 0o777, 0o775);

        let linked = tempfile::tempdir().unwrap();
        symlink(&private, linked.path().join("private")).unwrap();
        assert!(prepare_source_instance(linked.path(), owner).is_err());
    }

    #[test]
    fn permissions_0002_xdg_ancestors_do_not_change_private_nexus_mode() {
        let home = tempfile::Builder::new().permissions(fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let local = home.path().join(".local");
        let share = local.join("share");
        fs::create_dir_all(&share).unwrap();
        for path in [&local, &share] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o775)).unwrap();
        }
        let uid = home.path().metadata().unwrap().uid();
        let nexus = app_data(&share, uid, true).unwrap();
        assert_eq!(nexus.metadata().unwrap().mode() & 0o777, 0o700);
        for path in [&local, &share] {
            assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o775);
        }
        let root = share.join("nexus");
        fs::set_permissions(&root, fs::Permissions::from_mode(0o770)).unwrap();
        assert!(app_data(&share, uid, false).is_err());
        assert_eq!(root.metadata().unwrap().mode() & 0o777, 0o770);
        fs::set_permissions(&share, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(app_data(&share, uid, false).is_err());
    }

    #[test]
    fn appimage_paths_follow_xdg_and_reject_traversal() {
        let home = || Some("/home/test".into());
        assert_eq!(
            data_home(Some("/mnt/userdata".into()), home()).unwrap(),
            Path::new("/mnt/userdata")
        );
        assert_eq!(
            data_home(Some("relative".into()), home()).unwrap(),
            Path::new("/home/test/.local/share")
        );
        assert_eq!(
            data_home(Some("/home/test/../other".into()), home()).unwrap(),
            Path::new("/home/test/.local/share")
        );
        assert!(data_home(None, None).is_err());
    }
}
