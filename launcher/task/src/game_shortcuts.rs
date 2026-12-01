//! Persistent native game launch entries. Own markers and no-clobber publishing
//! prevent a title collision from replacing a user's unrelated desktop file.
use crate::core::invalid;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
pub(crate) struct Launch {
    pub title: String,
    pub executable: String,
    pub options: String,
    pub directory: PathBuf,
    pub identity: String,
    pub icon: String,
}
pub(crate) struct Shortcuts {
    root: PathBuf,
    profile: PathBuf,
    launcher: PathBuf,
    native_binary: Option<PathBuf>,
    profile_id: String,
}
fn bad() -> io::Error {
    invalid("Refusing to replace an unrelated or unsafe shortcut file.")
}
pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('-')
        && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}
fn shell(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}
fn desktop_value(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}
pub(crate) fn desktop_argument(value: &str) -> String {
    let mut text = String::from("\"");
    for c in value.chars() {
        if c == '%' {
            text.push_str("%%");
            continue;
        }
        if matches!(c, '"' | '`' | '$' | '\\') {
            text.push('\\');
        }
        text.push(c);
    }
    text.push('"');
    desktop_value(&text)
}
pub(crate) fn steam_argument(value: &str) -> io::Result<String> {
    if value.contains(['\0', '\r', '\n']) || value.contains("%command%") {
        return Err(invalid("This path cannot be used in a Steam shortcut."));
    }
    let mut text = String::from("\"");
    for c in value.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            text.push('\\');
        }
        text.push(c);
    }
    text.push('"');
    Ok(text)
}
fn safe_directory(path: &Path, create: bool) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(invalid("Shortcut directories must be absolute."));
    }
    if create {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)?;
    }
    let info = fs::symlink_metadata(path)?;
    if !info.is_dir() || info.uid() != fs::metadata("/proc/self")?.uid() || info.mode() & 0o022 != 0
    {
        return Err(invalid(
            "Shortcut directory must be owned by your user and not writable by others.",
        ));
    }
    Ok(())
}
fn read_safe(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let info = file.metadata()?;
    if !info.is_file()
        || info.uid() != fs::metadata("/proc/self")?.uid()
        || info.mode() & 0o022 != 0
        || info.nlink() != 1
        || info.len() > 128 * 1024
    {
        return Err(bad());
    }
    let mut bytes = Vec::new();
    file.take(128 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 128 * 1024 {
        return Err(bad());
    }
    Ok(Some(bytes))
}
fn owned(path: &Path, markers: &[String]) -> bool {
    read_safe(path)
        .ok()
        .flatten()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .is_some_and(|text| {
            markers
                .iter()
                .all(|marker| text.lines().any(|line| line == marker))
        })
}
fn publish(path: &Path, bytes: &[u8], mode: u32, markers: &[String]) -> io::Result<bool> {
    let existing = match read_safe(path) {
        Ok(existing) => existing,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::InvalidData | io::ErrorKind::PermissionDenied
            ) || e.raw_os_error() == Some(nix::libc::ELOOP) =>
        {
            return Ok(false)
        }
        Err(e) => return Err(e),
    };
    if existing.is_some() && !owned(path, markers) {
        return Ok(false);
    }
    let parent = path.parent().ok_or_else(bad)?;
    safe_directory(parent, false)?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".nexus-shortcut-")
        .tempfile_in(parent)?;
    temporary.write_all(bytes)?;
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    temporary.as_file().sync_all()?;
    if existing.is_some() {
        if read_safe(path)? != existing || !owned(path, markers) {
            return Err(invalid("The shortcut changed during export."));
        }
        temporary.persist(path).map_err(|e| e.error)?;
    } else {
        match temporary.persist_noclobber(path) {
            Ok(_) => (),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
            Err(e) => return Err(e.error),
        }
    }
    File::open(parent)?.sync_all()?;
    Ok(true)
}
fn stem(title: &str) -> String {
    let clean: String = title
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let clean = clean.trim_matches(['.', ' ']);
    let mut text = String::new();
    let mut escaped = 0;
    for c in clean.chars() {
        let cost = if c.is_ascii_alphanumeric() || matches!(c, '_' | '.') {
            1
        } else {
            c.len_utf8() * 4
        };
        if escaped + cost > 150 || text.len() + c.len_utf8() > 120 {
            break;
        }
        escaped += cost;
        text.push(c);
    }
    if text.trim_end().is_empty() {
        "Nexus game".into()
    } else {
        text.trim_end().to_owned()
    }
}
impl Shortcuts {
    pub fn installed(profile: &Path) -> io::Result<Self> {
        if crate::app_paths::APPIMAGE {
            return Self::new(profile,&crate::app_paths::shortcut_entry()?);
        }
        let launcher = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .ok_or_else(bad)?
            .join("run.sh");
        let mut shortcuts = Self::new(profile, &launcher)?;
        let binary = std::env::current_exe()?;
        let info = fs::metadata(&binary)
            .map_err(|_| invalid("Restart Nexus before creating a persistent game shortcut."))?;
        if !binary.is_absolute()
            || !info.is_file()
            || info.mode() & 0o111 == 0
            || binary
                .to_str()
                .is_none_or(|s| s.chars().any(char::is_control))
        {
            return Err(invalid(
                "The current native launcher has no persistent executable path.",
            ));
        }
        shortcuts.native_binary = Some(binary);
        Ok(shortcuts)
    }
    fn new(profile: &Path, launcher: &Path) -> io::Result<Self> {
        if !profile.is_absolute()
            || !launcher.is_absolute()
            || launcher
                .to_str()
                .is_none_or(|s| s.contains(['\0', '\r', '\n']))
        {
            return Err(invalid(
                "Shortcuts require a persistent installed native launcher path.",
            ));
        }
        let info = fs::metadata(launcher)?;
        if !info.is_file()
            || info.mode() & 0o111 == 0
            || nix::unistd::access(launcher, nix::unistd::AccessFlags::X_OK).is_err()
        {
            return Err(invalid("The persistent launcher entry is not executable."));
        }
        let profile_id = format!(
            "{:x}",
            Sha256::digest(profile.as_os_str().as_encoded_bytes())
        )[..12]
            .to_owned();
        let root = profile.join("shortcuts");
        Ok(Self {
            root,
            profile: profile.to_owned(),
            launcher: launcher.to_owned(),
            native_binary: None,
            profile_id,
        })
    }
    fn marker(&self) -> String {
        format!("X-Xodus-Nexus-Profile={}", self.profile_id)
    }
    fn game_marker(&self, id: &str) -> String {
        format!("X-Xodus-Nexus-Game={id}")
    }
    fn lock(&self) -> io::Result<File> {
        safe_directory(&self.profile, false)?;
        safe_directory(&self.root, true)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(self.root.join(".export.lock"))?;
        let info = lock.metadata()?;
        if !info.is_file()
            || info.uid() != fs::metadata("/proc/self")?.uid()
            || info.mode() & 0o077 != 0
            || info.nlink() != 1
        {
            return Err(bad());
        }
        lock.try_lock()
            .map_err(|_| invalid("Another shortcut export is in progress."))?;
        Ok(lock)
    }
    fn icon(&self, id: Option<&str>, png: Option<&[u8]>) -> io::Result<PathBuf> {
        let directory = self.root.join("icons");
        safe_directory(&directory, true)?;
        let data = png.unwrap_or(include_bytes!("../../assets/icon.png"));
        if data.len() > 4 * 1024 * 1024 || !data.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(invalid("Invalid shortcut icon."));
        }
        let path = directory.join(format!(
            "{}.png",
            if png.is_some() {
                id.unwrap_or("nexus")
            } else {
                "nexus"
            }
        ));
        if !path.exists() {
            let mut temporary = tempfile::NamedTempFile::new_in(&directory)?;
            temporary.write_all(data)?;
            temporary
                .as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))?;
            temporary.as_file().sync_all()?;
            match temporary.persist_noclobber(&path) {
                Ok(_) => (),
                Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e.error),
            }
        }
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(&path)?;
        let info = file.metadata()?;
        if !info.is_file()
            || info.uid() != fs::metadata("/proc/self")?.uid()
            || info.mode() & 0o022 != 0
            || info.nlink() != 1
            || info.len() > 4 * 1024 * 1024
        {
            return Err(bad());
        }
        let mut header = [0; 8];
        file.read_exact(&mut header)?;
        if header != *b"\x89PNG\r\n\x1a\n" {
            return Err(bad());
        }
        Ok(path)
    }
    fn initialize(&self) -> io::Result<()> {
        let marker = format!("# {}", self.marker());
        for (name, game) in [("launch-game", true), ("launch-nexus", false)] {
            let binary = self
                .native_binary
                .as_ref()
                .map(|p| {
                    p.to_str()
                        .map(|p| format!("export NEXUS_LAUNCHER_BINARY={}\n", shell(p)))
                        .ok_or_else(bad)
                })
                .transpose()?
                .unwrap_or_default();
            let data_home=crate::app_paths::shortcut_data_home().map(|path|path.to_str()
                .map(|path|format!("export XDG_DATA_HOME={}\n",shell(path))).ok_or_else(bad)).transpose()?.unwrap_or_default();
            let body=format!("#!/bin/sh\n{marker}\n{binary}{data_home}unset APPIMAGE APPDIR ARGV0 OWD ELECTRON_RUN_AS_NODE VITE_DEV_SERVER_URL XODUS_DEMO XODUS_DEMO_TOUR XODUS_DEMO_CAPTURE_DIR XODUS_SMOKE_SCREENSHOT NEXUS_SLINT_INSTALL_PROBE\nexec {} --profile {}{} \"$@\"\n",shell(self.launcher.to_str().ok_or_else(bad)?),shell(self.profile.to_str().ok_or_else(bad)?),if game{" --launch-game"}else{""});
            if !publish(
                &self.root.join(name),
                body.as_bytes(),
                0o700,
                &[marker.clone()],
            )? {
                return Err(bad());
            }
        }
        Ok(())
    }
    /// Remove only launcher-owned desktop/menu files for the exact saved ID.
    /// A Steam entry is in Steam's database, not an exported .desktop file.
    pub(crate) fn remove_owned_game(&self, id: &str, dirs: &[PathBuf]) -> io::Result<usize> {
        if !valid_id(id) { return Err(bad()); }
        if !self.root.exists() { return Ok(0); }
        let _lock = self.lock()?;
        let markers=[self.marker(),self.game_marker(id)];
        let exec=format!("Exec=/bin/sh {} {}",desktop_argument(self.root.join("launch-game").to_str().ok_or_else(bad)?),desktop_argument(id));
        let owner=fs::metadata("/proc/self")?.uid();
        let mut removed=0;
        for path in dirs {
            if !path.is_absolute() || path.canonicalize().as_ref().ok()!=Some(path) || safe_directory(path,false).is_err() { continue; }
            let dir=crate::core::directory(path)?;
            let meta=dir.metadata()?;
            if meta.uid()!=owner || meta.mode()&0o022!=0 {continue;}
            let anchor=crate::core::beneath(&dir);
            for entry in fs::read_dir(&anchor)?.take(4096) {
                let name=entry?.file_name();
                if Path::new(&name).extension().and_then(|s|s.to_str())!=Some("desktop") {continue;}
                let target=anchor.join(name);
                let Ok(Some(bytes))=read_safe(&target) else{continue;};
                let Ok(text)=std::str::from_utf8(&bytes) else{continue;};
                if !text.starts_with("[Desktop Entry]\n") || !markers.iter().all(|m|text.lines().any(|l|l==m))
                    || !text.lines().any(|l|l==exec) {continue;}
                let quarantine=tempfile::Builder::new().prefix(".nexus-shortcut-remove-").tempdir_in(&anchor)?;
                // After detaching, never unlink the original pathname. If it was
                // replaced before rename, restore the bytes without clobbering.
                let detached=quarantine.path().join("entry.desktop");
                match crate::core_runtime_import::rename_new(&target,&detached) {
                    Ok(())=>(),
                    Err(e) if e.kind()==io::ErrorKind::NotFound=>continue,
                    Err(e)=>return Err(e),
                }
                if read_safe(&detached).ok().flatten().as_deref()!=Some(bytes.as_slice()) {
                    if crate::core_runtime_import::rename_new(&detached,&target).is_err() {let _=quarantine.keep();}
                    continue;
                }
                if let Err(error)=fs::remove_file(&detached) {let _=quarantine.keep();return Err(error);}
                dir.sync_all()?;
                removed+=1;
            }
        }
        Ok(removed)
    }

    pub fn create(
        &self,
        game: &Value,
        destination: &Path,
        desktop: bool,
        png: Option<&[u8]>,
    ) -> io::Result<PathBuf> {
        let id = game["id"]
            .as_str()
            .filter(|s| valid_id(s))
            .ok_or_else(|| invalid("Invalid game shortcut identity."))?;
        if game["installState"] != "ready" {
            return Err(invalid(
                "Only installed, ready games can have launch shortcuts.",
            ));
        }
        let _lock = self.lock()?;
        self.initialize()?;
        safe_directory(destination, true)?;
        let title = game["title"]
            .as_str()
            .unwrap_or("Nexus game")
            .replace(['\0', '\r', '\n', '\t'], " ");
        let title = title.trim();
        let markers = vec![self.marker(), self.game_marker(id)];
        let icon = self.icon(Some(id), png)?;
        let body=format!("[Desktop Entry]\nType=Application\nVersion=1.0\nName={}\nComment=Play with Nexus\nExec=/bin/sh {} {}\nIcon={}\nTerminal=false\nCategories=Game;\nStartupNotify=false\n{}\n{}\n",desktop_value(title),desktop_argument(self.root.join("launch-game").to_str().ok_or_else(bad)?),desktop_argument(id),desktop_value(icon.to_str().ok_or_else(bad)?),markers[0],markers[1]);
        for index in 0..100 {
            let suffix = match index {
                0 => String::new(),
                1 => format!(" ({})", &id[..id.len().min(8)]),
                _ => format!(
                    " ({}-{}{})",
                    &id[..id.len().min(8)],
                    &self.profile_id[..6],
                    if index > 2 {
                        format!("-{index}")
                    } else {
                        String::new()
                    }
                ),
            };
            let target = destination.join(format!("{}{suffix}.desktop", stem(title)));
            if publish(
                &target,
                body.as_bytes(),
                if desktop { 0o755 } else { 0o644 },
                &markers,
            )? {
                // Only this profile/game's previously owned .desktop entries.
                for entry in fs::read_dir(destination)? {
                    let path = entry?.path();
                    if path != target
                        && path.extension().is_some_and(|e| e == "desktop")
                        && owned(&path, &markers)
                    {
                        fs::remove_file(path)?;
                    }
                }
                return Ok(target);
            }
        }
        Err(invalid(
            "No free shortcut filename could be found for this game.",
        ))
    }
    pub fn steam_desktop(
        &self,
        game: Option<&Value>,
        png: Option<&[u8]>,
    ) -> io::Result<(Launch, PathBuf)> {
        let id = match game {
            Some(game) => Some(
                game["id"]
                    .as_str()
                    .filter(|id| valid_id(id) && game["installState"] == "ready")
                    .ok_or_else(|| invalid("Only installed, ready games can be added to Steam."))?,
            ),
            None => None,
        };
        let _lock = self.lock()?;
        self.initialize()?;
        let entry = self.root.join(if id.is_some() {
            "launch-game"
        } else {
            "launch-nexus"
        });
        let title = game
            .and_then(|g| g["title"].as_str())
            .unwrap_or("Nexus")
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(256)
            .collect::<String>();
        let options = format!(
            "{}{}",
            steam_argument(entry.to_str().ok_or_else(bad)?)?,
            id.map(|id| steam_argument(id).map(|s| format!(" {s}")))
                .transpose()?
                .unwrap_or_default()
        );
        let launch = Launch {
            title: title.trim().to_owned(),
            executable: steam_argument("/bin/sh")?,
            options,
            directory: self.root.clone(),
            identity: format!("{}:{}", self.profile_id, id.unwrap_or("launcher")),
            icon: self.icon(id, png)?.to_str().ok_or_else(bad)?.to_owned(),
        };
        let directory = self.root.join("steam");
        safe_directory(&directory, true)?;
        let path = directory.join(format!("{}.desktop", id.unwrap_or("launcher")));
        let identity = format!("X-Xodus-Nexus-Steam={}", id.unwrap_or("launcher"));
        let body=format!("[Desktop Entry]\nType=Application\nName={}\nExec=/bin/sh {}{}\nPath={}\nIcon={}\nTerminal=false\nCategories=Game;\n{}\n{}\n",desktop_value(&launch.title),desktop_argument(entry.to_str().ok_or_else(bad)?),id.map(|s|format!(" {}",desktop_argument(s))).unwrap_or_default(),desktop_value(self.root.to_str().ok_or_else(bad)?),desktop_value(&launch.icon),self.marker(),identity);
        if !publish(&path, body.as_bytes(), 0o600, &[self.marker(), identity])? {
            return Err(bad());
        }
        Ok((launch, path))
    }
}
pub(crate) fn destination(kind: &str) -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| invalid("Desktop HOME is unavailable."))?;
    match kind {
        "applications" => Ok(std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".local/share"))
            .join("applications")),
        "desktop" => {
            let config = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(".config"))
                .join("user-dirs.dirs");
            if let Some(bytes) = read_safe(&config)? {
                let text = std::str::from_utf8(&bytes)
                    .map_err(|_| invalid("The desktop directory configuration is invalid."))?;
                for line in text.lines() {
                    let Some(value) = line.trim().strip_prefix("XDG_DESKTOP_DIR=") else {
                        continue;
                    };
                    let value = value
                        .strip_prefix('"')
                        .and_then(|s| s.strip_suffix('"'))
                        .ok_or_else(|| {
                            invalid("The desktop directory configuration is invalid.")
                        })?;
                    let value = value.replace("\\\"", "\"").replace("\\\\", "\\");
                    let path = if let Some(tail) = value.strip_prefix("$HOME/") {
                        home.join(tail)
                    } else if value == "$HOME" {
                        home.clone()
                    } else {
                        PathBuf::from(value)
                    };
                    if !path.is_absolute()
                        || path.to_str().is_none_or(|s| s.contains(['\0', '\r', '\n']))
                    {
                        return Err(invalid("The configured Desktop path is invalid."));
                    }
                    return Ok(path);
                }
            }
            Ok(home.join("Desktop"))
        }
        _ => Err(invalid("Invalid shortcut destination.")),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn persistent_shortcut_launches_native_game_and_preserves_unrelated_entries() {
        let slot = tempfile::Builder::new()
            .prefix("shortcut-check-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let profile = slot.path().join("profile with spaces");
        let desktop = slot.path().join("Desktop");
        safe_directory(&profile, true).unwrap();
        safe_directory(&desktop, true).unwrap();
        let launcher = slot.path().join("launcher ' literal.sh");
        let observed = slot.path().join("observed");
        fs::write(
            &launcher,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\n",
                shell(observed.to_str().unwrap())
            ),
        )
        .unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
        let shortcuts = Shortcuts::new(&profile, &launcher).unwrap();
        let game = serde_json::json!({"id":"0123456789abcdef","title":"Same title","installState":"ready"});
        let unrelated = desktop.join("Same title.desktop");
        fs::write(&unrelated, b"user-owned-entry").unwrap();
        let target = shortcuts.create(&game, &desktop, true, None).unwrap();
        assert_ne!(target, unrelated);
        assert_eq!(fs::read(&unrelated).unwrap(), b"user-owned-entry");
        let result = std::process::Command::new("/bin/sh")
            .arg(profile.join("shortcuts/launch-game"))
            .arg("0123456789abcdef")
            .status()
            .unwrap();
        assert!(result.success());
        assert_eq!(
            fs::read_to_string(&observed).unwrap(),
            format!(
                "--profile\n{}\n--launch-game\n0123456789abcdef\n",
                profile.display()
            )
        );
        assert!(fs::read_to_string(&target)
            .unwrap()
            .contains("X-Xodus-Nexus-Game=0123456789abcdef"));
        let again = shortcuts.create(&game, &desktop, true, None).unwrap();
        assert_eq!(again, target);
        let (launch, steam) = shortcuts.steam_desktop(Some(&game), None).unwrap();
        assert_eq!(launch.executable, "\"/bin/sh\"");
        assert!(launch.options.contains("0123456789abcdef"));
        assert!(steam.is_file());
        assert!(steam_argument("bad%command%path").is_err());
    }
}

#[cfg(test)]
mod native_shortcut_tests {
    use super::*;
    #[test]
    fn native_shortcut_ids_match_supported_launch_arguments() {
        for id in ["0123456789abcdef", "doom-64", "s", "NativeGame9"] {
            assert!(valid_id(id));
        }
        for id in ["", "-game", "../game", "a/b", "%command%", "game\n", "a b"] {
            assert!(!valid_id(id));
        }
    }
    #[test]
    fn native_shortcut_preserves_captured_binary_profile_short_id_and_foreign_files() {
        let slot = tempfile::Builder::new()
            .prefix("native-shortcut-check-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let profile = slot.path().join("profile with spaces");
        let desktop = slot.path().join("Desktop");
        safe_directory(&profile, true).unwrap();
        safe_directory(&desktop, true).unwrap();
        let launcher = slot.path().join("launcher ' literal.sh");
        let observed = slot.path().join("observed");
        fs::write(
            &launcher,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$NEXUS_LAUNCHER_BINARY\" \"$@\" > {}\n",
                shell(observed.to_str().unwrap())
            ),
        )
        .unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
        let mut shortcuts = Shortcuts::new(&profile, &launcher).unwrap();
        let binary = slot.path().join("captured ' binary");
        shortcuts.native_binary = Some(binary.clone());
        let foreign = desktop.join("Native title.desktop");
        fs::write(&foreign, b"unrelated entry").unwrap();
        let game = serde_json::json!({"id":"s","title":"Native title","installState":"ready"});
        let target = shortcuts.create(&game, &desktop, true, None).unwrap();
        assert_ne!(target, foreign);
        assert_eq!(fs::read(&foreign).unwrap(), b"unrelated entry");
        assert_eq!(fs::metadata(&target).unwrap().mode() & 0o777, 0o755);
        let status = std::process::Command::new("/bin/sh")
            .arg(profile.join("shortcuts/launch-game"))
            .arg("s")
            .env("NEXUS_LAUNCHER_BINARY", "/wrong/inherited/launcher")
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(
            fs::read_to_string(&observed).unwrap(),
            format!(
                "{}\n--profile\n{}\n--launch-game\ns\n",
                binary.display(),
                profile.display()
            )
        );
        assert_eq!(
            shortcuts.create(&game, &desktop, true, None).unwrap(),
            target
        );
        let appdir = slot.path().join("applications");
        let menu = shortcuts.create(&game, &appdir, false, None).unwrap();
        assert_eq!(fs::metadata(menu).unwrap().mode() & 0o777, 0o644);
    }
    #[test]
    fn cleanup_removes_only_the_exact_exported_game_shortcut() {
        let temp=tempfile::tempdir().unwrap();let path=temp.path().canonicalize().unwrap();
        let profile=path.join("profile");fs::create_dir(&profile).unwrap();
        let desk=path.join("applications");fs::create_dir(&desk).unwrap();
        let shortcut=Shortcuts::new(&profile,Path::new("/bin/sh")).unwrap();
        let make=|id:&str,title:&str|serde_json::json!({"id":id,"title":title,"installState":"ready"});
        let owned=shortcut.create(&make("fixture-one","Test one"),&desk,true,None).unwrap();
        let other=shortcut.create(&make("fixture-two","Test two"),&desk,true,None).unwrap();
        let sentinel=desk.join("foreign.desktop");fs::write(&sentinel,format!("[Desktop Entry]\n{}\n{}\nExec=/bin/true\n",shortcut.marker(),shortcut.game_marker("fixture-one"))).unwrap();
        let alias=desk.join("alias.desktop");std::os::unix::fs::symlink(&other,&alias).unwrap();
        assert_eq!(shortcut.remove_owned_game("fixture-one",&[desk]).unwrap(),1);
        assert!(!owned.exists());assert!(other.exists());assert!(sentinel.exists());assert!(alias.is_symlink());
    }

}
