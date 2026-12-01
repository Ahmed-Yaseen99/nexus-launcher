//! Owned native Steam integration. Steam owns live imports; offline writes are
//! backed up, concurrency checked and forbidden whenever Steam is running.
use crate::{core::invalid, game_shortcuts::Launch, steam_shortcuts};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
const LIMIT: u64 = 32 * 1024 * 1024;
#[derive(Clone)]
pub(crate) struct Profile {
    pub key: String,
    pub label: String,
    pub config: PathBuf,
    dir: Arc<File>,
}
impl Profile {
    pub(crate) fn capture(config: PathBuf) -> io::Result<Self> {
        if !config.is_absolute() || config.canonicalize()? != config {
            return Err(invalid("Steam profile location changed."));
        }
        let dir = crate::core::directory(&config)?;
        let m = dir.metadata()?;
        if m.uid() != fs::metadata("/proc/self")?.uid() || m.mode() & 0o022 != 0 {
            return Err(invalid("Unsafe Steam profile directory."));
        }
        let key = format!(
            "{:x}",
            Sha256::digest(format!("{}:{}:{}", config.display(), m.dev(), m.ino()).as_bytes())
        );
        let label = format!(
            "Steam profile {}",
            config
                .parent()
                .and_then(Path::file_name)
                .unwrap_or_default()
                .to_string_lossy()
        );
        let profile = Self {
            key,
            label,
            config,
            dir: Arc::new(dir),
        };
        profile.check()?;
        Ok(profile)
    }
    fn check(&self) -> io::Result<()> {
        let current = crate::core::directory(&self.config)?.metadata()?;
        let pinned = self.dir.metadata()?;
        if self.config.canonicalize()? != self.config
            || (current.dev(), current.ino()) != (pinned.dev(), pinned.ino())
            || pinned.uid() != fs::metadata("/proc/self")?.uid()
            || pinned.mode() & 0o022 != 0
        {
            return Err(invalid(
                "The selected Steam profile changed. Choose it again.",
            ));
        }
        Ok(())
    }
    fn base(&self) -> PathBuf {
        crate::core::beneath(&self.dir)
    }
}
#[derive(Default)]
pub(crate) struct Artwork {
    pub cover: Option<Vec<u8>>,
    pub wide: Option<Vec<u8>>,
}
fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Steam shortcut operation cancelled.",
        ))
    } else {
        Ok(())
    }
}
fn safe_directory(path: &Path) -> io::Result<()> {
    let info = fs::symlink_metadata(path)?;
    if !info.is_dir() || info.uid() != fs::metadata("/proc/self")?.uid() || info.mode() & 0o022 != 0
    {
        return Err(invalid("Unsafe Steam configuration directory."));
    }
    Ok(())
}
pub(crate) fn profiles(home: &Path) -> io::Result<Vec<Profile>> {
    let mut configs = BTreeSet::new();
    let mut flatpak = false;
    for candidate in [
        home.join(".steam/steam"),
        home.join(".local/share/Steam"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
    ] {
        let root = match candidate.canonicalize() {
            Ok(root) => root,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        safe_directory(&root)?;
        let userdata = root.join("userdata");
        match safe_directory(&userdata) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        for entry in fs::read_dir(&userdata)? {
            let entry = entry?;
            let id = entry.file_name();
            let Some(id) = id
                .to_str()
                .filter(|s| !s.is_empty() && *s != "0" && s.bytes().all(|b| b.is_ascii_digit()))
            else {
                continue;
            };
            let user = userdata.join(id);
            safe_directory(&user)?;
            let config = user.join("config");
            match safe_directory(&config) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if config
                .to_string_lossy()
                .contains("/.var/app/com.valvesoftware.Steam/")
            {
                flatpak = true;
            } else {
                configs.insert(config);
            }
        }
    }
    if configs.is_empty() {
        return Err(invalid(if flatpak {
            "Adding shortcuts currently requires native Linux Steam. Flatpak Steam is not yet supported."
        } else {
            "No Steam profile found. Open Steam, sign in, then try again."
        }));
    }
    if configs.len() > 128 {
        return Err(invalid("Too many Steam profiles to choose safely."));
    }
    configs.into_iter().map(Profile::capture).collect()
}
pub(crate) fn running() -> io::Result<bool> {
    let owner = fs::metadata("/proc/self")?.uid();
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        if !entry
            .file_name()
            .as_encoded_bytes()
            .iter()
            .all(u8::is_ascii_digit)
        {
            continue;
        }
        let info = match fs::metadata(entry.path()) {
            Ok(info) => info,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if info.uid() != owner {
            continue;
        }
        let comm = match fs::read_to_string(entry.path().join("comm")) {
            Ok(comm) => comm,
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    || e.raw_os_error() == Some(nix::libc::ESRCH) =>
            {
                continue
            }
            Err(e) => return Err(e),
        };
        if matches!(
            comm.trim().to_ascii_lowercase().as_str(),
            "steam" | "steamwebhelper"
        ) {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(crate) fn read(file: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(file)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let before = file.metadata()?;
    if !before.is_file()
        || before.uid() != fs::metadata("/proc/self")?.uid()
        || before.nlink() != 1
        || before.mode() & 0o022 != 0
        || before.len() > LIMIT
    {
        return Err(invalid("Unsafe Steam shortcuts file."));
    }
    let mut bytes = Vec::new();
    let mut limited = &file;
    limited.take(LIMIT + 1).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    if bytes.len() as u64 != before.len()
        || after.len() != before.len()
        || after.mtime() != before.mtime()
        || after.mtime_nsec() != before.mtime_nsec()
        || after.ctime() != before.ctime()
        || after.ctime_nsec() != before.ctime_nsec()
    {
        return Err(invalid("Steam shortcuts changed concurrently."));
    }
    Ok(Some(bytes))
}
pub(crate) fn matches(profile: &Profile, launch: &Launch) -> io::Result<Vec<u32>> {
    profile.check()?;
    let Some(bytes) = read(&profile.base().join("shortcuts.vdf"))? else {
        return Ok(Vec::new());
    };
    steam_shortcuts::find(&bytes, launch)
}
pub(crate) fn artwork(profile: &Profile, appid: u32, art: &Artwork) -> io::Result<()> {
    if appid & 0x80000000 == 0 {
        return Err(invalid("Invalid Steam shortcut ID."));
    }
    profile.check()?;
    let grid = profile.base().join("grid");
    match fs::DirBuilder::new().mode(0o700).create(&grid) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    safe_directory(&grid)?;
    let wide = art.wide.as_ref().or(art.cover.as_ref());
    for (name, bytes) in [
        (format!("{appid}p.png"), art.cover.as_ref()),
        (format!("{appid}.png"), wide),
        (format!("{appid}_hero.png"), wide),
    ] {
        let Some(bytes) =
            bytes.filter(|b| b.len() <= 4 * 1024 * 1024 && b.starts_with(b"\x89PNG\r\n\x1a\n"))
        else {
            continue;
        };
        let mut temporary = tempfile::NamedTempFile::new_in(&grid)?;
        temporary.write_all(bytes)?;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        temporary.as_file().sync_all()?;
        match temporary.persist_noclobber(grid.join(name)) {
            Ok(_) => (),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.error),
        }
    }
    Ok(())
}
struct Lock {
    file: File,
    path: PathBuf,
}
impl Drop for Lock {
    fn drop(&mut self) {
        if let (Ok(ours), Ok(current)) = (self.file.metadata(), fs::symlink_metadata(&self.path)) {
            if ours.dev() == current.dev() && ours.ino() == current.ino() && current.is_file() {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}
pub(crate) fn offline(
    profile: &Profile,
    launch: &Launch,
    art: &Artwork,
    cancel: &AtomicBool,
) -> io::Result<String> {
    offline_with(profile, launch, art, cancel, running)
}
fn offline_with(
    profile: &Profile,
    launch: &Launch,
    art: &Artwork,
    cancel: &AtomicBool,
    mut running: impl FnMut() -> io::Result<bool>,
) -> io::Result<String> {
    let stopped = |running: &mut dyn FnMut() -> io::Result<bool>| -> io::Result<()> {
        if running()? {
            Err(invalid("Close Steam completely, then try Add to Steam again. Nexus will not close Steam for you."))
        } else {
            Ok(())
        }
    };
    check(cancel)?;
    stopped(&mut running)?;
    profile.check()?;
    let base = profile.base();
    let path = base.join(".xodus-nexus-shortcuts.lock");
    let file = OpenOptions::new()
        .write(true)
        .read(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(&path)
        .map_err(|_| invalid("Another Steam shortcut update is in progress."))?;
    let _lock = Lock { file, path };
    let target = base.join("shortcuts.vdf");
    let original = read(&target)?;
    let planned = steam_shortcuts::plan(original.as_deref(), launch)?;
    check(cancel)?;
    stopped(&mut running)?;
    profile.check()?;
    if planned.added {
        let mut temporary = tempfile::Builder::new()
            .prefix(".nexus-shortcuts-")
            .tempfile_in(&base)?;
        temporary.write_all(&planned.bytes)?;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        temporary.as_file().sync_all()?;
        if let Some(bytes) = &original {
            let mut backup = tempfile::Builder::new()
                .prefix("shortcuts.vdf.nexus-backup-")
                .tempfile_in(&base)?;
            backup.write_all(bytes)?;
            backup
                .as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))?;
            backup.as_file().sync_all()?;
            backup.keep().map_err(|e| e.error)?;
        }
        if read(&target)? != original {
            return Err(invalid(
                "Steam shortcuts changed concurrently. Try again after closing Steam.",
            ));
        }
        check(cancel)?;
        stopped(&mut running)?;
        profile.check()?;
        if original.is_some() {
            temporary.persist(&target).map_err(|e| e.error)?;
        } else {
            temporary.persist_noclobber(&target).map_err(|e| e.error)?;
        }
        profile.dir.sync_all()?;
    }
    check(cancel)?;
    profile.check()?;
    artwork(profile, planned.appid, art)?;
    Ok(steam_shortcuts::uri(planned.appid))
}
pub(crate) fn reuse(
    profile: &Profile,
    launch: &Launch,
    art: &Artwork,
    cancel: &AtomicBool,
) -> io::Result<String> {
    check(cancel)?;
    let appid = matches(profile, launch)?
        .first()
        .copied()
        .ok_or_else(|| invalid("The existing Steam shortcut changed. Try Add to Steam again."))?;
    artwork(profile, appid, art)?;
    Ok(steam_shortcuts::uri(appid))
}
struct Child(std::process::Child);
impl Drop for Child {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(self.0.id() as i32),
                nix::sys::signal::Signal::SIGTERM,
            );
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
fn encoded(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}
fn request(desktop: &Path, cancel: &AtomicBool) -> io::Result<()> {
    check(cancel)?;
    if !desktop.is_absolute()
        || desktop.extension().is_none_or(|s| s != "desktop")
        || desktop
            .to_str()
            .is_none_or(|s| s.contains(['\0', '\r', '\n']))
    {
        return Err(invalid("Invalid Steam import launcher."));
    }
    let info = fs::symlink_metadata(desktop)?;
    let owner = fs::metadata("/proc/self")?.uid();
    if !info.is_file() || info.uid() != owner || info.mode() & 0o022 != 0 {
        return Err(invalid("Unsafe Steam import launcher."));
    }
    let sentinel = OpenOptions::new()
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open("/tmp/addnonsteamgamefile")?;
    let info = sentinel.metadata()?;
    if !info.is_file()
        || info.uid() != owner
        || info.nlink() != 1
        || info.len() != 0
        || info.mode() & 0o022 != 0
    {
        return Err(invalid("Unsafe Steam import handshake file."));
    }
    sentinel.set_times(
        fs::FileTimes::new()
            .set_accessed(std::time::SystemTime::now())
            .set_modified(std::time::SystemTime::now()),
    )?;
    drop(sentinel);
    check(cancel)?;
    let mut command = Command::new("/usr/bin/steam");
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .arg(format!(
            "steam://addnonsteamgame/{}",
            encoded(desktop.to_str().unwrap())
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    crate::core_login::forward_display(&mut command);
    let mut child = Child(command.spawn()?);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        check(cancel)?;
        if let Some(status) = child.0.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(invalid(
                    "Could not send the shortcut to the running Steam client.",
                ))
            };
        }
        if Instant::now() >= deadline {
            return Err(invalid(
                "The running Steam client did not accept the import request.",
            ));
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}
pub(crate) fn live(
    profiles: &[Profile],
    launch: &Launch,
    desktop: &Path,
    art: &Artwork,
    cancel: &AtomicBool,
) -> io::Result<String> {
    live_with(
        profiles,
        launch,
        desktop,
        art,
        cancel,
        Duration::from_secs(15),
        request,
    )
}
fn live_with(
    profiles: &[Profile],
    launch: &Launch,
    desktop: &Path,
    art: &Artwork,
    cancel: &AtomicBool,
    confirmation: Duration,
    request: impl FnOnce(&Path, &AtomicBool) -> io::Result<()>,
) -> io::Result<String> {
    check(cancel)?;
    let before = profiles
        .iter()
        .map(|p| matches(p, launch))
        .collect::<io::Result<Vec<_>>>()?;
    request(desktop, cancel)?;
    let deadline = Instant::now() + confirmation;
    loop {
        check(cancel)?;
        let mut added = Vec::new();
        let mut complete = true;
        for (index, profile) in profiles.iter().enumerate() {
            match matches(profile, launch) {
                Ok(ids) => {
                    for id in ids {
                        if !before[index].contains(&id) {
                            added.push((profile, id));
                        }
                    }
                }
                Err(_) => complete = false,
            }
        }
        if complete && added.len() > 1 {
            return Err(invalid(
                "Steam changed more than one matching shortcut. Check Steam, then try again.",
            ));
        }
        if complete && added.len() == 1 {
            check(cancel)?;
            artwork(added[0].0, added[0].1, art)?;
            return Ok(steam_shortcuts::uri(added[0].1));
        }
        if Instant::now() >= deadline {
            return Err(invalid("Steam has not confirmed the shortcut yet. Check Steam, then try Add to Steam again."));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn launch() -> Launch {
        Launch {
            title: "Native game".into(),
            executable: "\"/bin/sh\"".into(),
            options: "\"/fixture/launch-game\" \"0123456789abcdef\"".into(),
            directory: "/fixture".into(),
            identity: "profile:game".into(),
            icon: String::new(),
        }
    }
    #[test]
    fn offline_updates_keep_exact_backup_custom_art_and_refuse_a_running_steam() {
        let slot = tempfile::Builder::new()
            .prefix("steam-files-check-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let profile = Profile::capture(slot.path().to_owned()).unwrap();
        let launch = launch();
        let cancel = AtomicBool::new(false);
        let art =
            crate::steam_artwork::prepare(None, include_bytes!("../../assets/icon.png"), &cancel);
        let uri = offline_with(&profile, &launch, &art, &cancel, || Ok(false)).unwrap();
        assert!(uri.starts_with("steam://rungameid/"));
        let file = profile.config.join("shortcuts.vdf");
        let original = fs::read(&file).unwrap();
        assert!(offline_with(&profile, &launch, &art, &cancel, || Ok(true)).is_err());
        assert_eq!(fs::read(&file).unwrap(), original);
        let id = matches(&profile, &launch).unwrap()[0];
        let custom = profile.config.join(format!("grid/{id}p.png"));
        let landscape = profile.config.join(format!("grid/{id}.png"));
        let hero = profile.config.join(format!("grid/{id}_hero.png"));
        let dimensions = |path: &Path| {
            image::ImageReader::open(path)
                .unwrap()
                .into_dimensions()
                .unwrap()
        };
        assert_eq!(dimensions(&custom), (600, 900));
        assert_eq!(dimensions(&landscape), (1280, 720));
        assert_eq!(fs::read(&hero).unwrap(), fs::read(&landscape).unwrap());
        fs::write(&custom, b"user custom artwork").unwrap();
        offline_with(&profile, &launch, &art, &cancel, || Ok(false)).unwrap();
        assert_eq!(fs::read(custom).unwrap(), b"user custom artwork");
        let mut other = launch;
        other.title = "Another game".into();
        other.identity = "other".into();
        other.options.push_str(" other");
        offline_with(&profile, &other, &art, &cancel, || Ok(false)).unwrap();
        let backup = fs::read_dir(&profile.config)
            .unwrap()
            .filter_map(Result::ok)
            .find(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("shortcuts.vdf.nexus-backup-")
            })
            .unwrap();
        assert_eq!(fs::read(backup.path()).unwrap(), original);
        assert!(!profile.config.join(".xodus-nexus-shortcuts.lock").exists());
    }
    #[test]
    fn live_import_returns_only_an_observed_new_id_and_never_fakes_confirmation() {
        let slot = tempfile::Builder::new()
            .prefix("steam-live-check-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let profile = Profile::capture(slot.path().to_owned()).unwrap();
        let launch = launch();
        let cancel = AtomicBool::new(false);
        let art = Artwork::default();
        let result = live_with(
            &[profile.clone()],
            &launch,
            Path::new("/fixture.desktop"),
            &art,
            &cancel,
            Duration::ZERO,
            |_, _| Ok(()),
        );
        assert!(result.is_err());
        let result = live_with(
            &[profile.clone()],
            &launch,
            Path::new("/fixture.desktop"),
            &art,
            &cancel,
            Duration::ZERO,
            |_, _| {
                fs::write(
                    profile.config.join("shortcuts.vdf"),
                    steam_shortcuts::plan(None, &launch)?.bytes,
                )?;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            result,
            steam_shortcuts::uri(matches(&profile, &launch).unwrap()[0])
        );
    }

    #[test]
    fn offline_rejects_replaced_profile_before_publishing_to_another_account() {
        let slot = tempfile::Builder::new()
            .prefix("steam-pin-check-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let config = slot.path().join("config");
        fs::DirBuilder::new().mode(0o700).create(&config).unwrap();
        let profile = Profile::capture(config.clone()).unwrap();
        let kept = slot.path().join("kept-original");
        let cancel = AtomicBool::new(false);
        let art = Artwork::default();
        let mut other = launch();
        other.title = "Unrelated fixture".into();
        other.identity = "unrelated-profile:game".into();
        other.options.push_str(" other");
        let original = steam_shortcuts::plan(None, &other).unwrap().bytes;
        fs::write(config.join("shortcuts.vdf"), &original).unwrap();
        let mut calls = 0;
        let result = offline_with(&profile, &launch(), &art, &cancel, || {
            calls += 1;
            if calls == 2 {
                fs::rename(&config, &kept)?;
                fs::DirBuilder::new().mode(0o700).create(&config)?;
                fs::write(config.join("shortcuts.vdf"), &original)?;
            }
            Ok(false)
        });
        assert_eq!(calls, 2, "the fixture must reach directory replacement");
        assert!(result.is_err());
        assert_eq!(fs::read(config.join("shortcuts.vdf")).unwrap(), original);
        assert_eq!(fs::read(kept.join("shortcuts.vdf")).unwrap(), original);
        assert!(!kept.join(".xodus-nexus-shortcuts.lock").exists());
        assert_ne!(Profile::capture(config).unwrap().key, profile.key);
    }
}
