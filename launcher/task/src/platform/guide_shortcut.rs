//! User-approved global overlay shortcut over XDG Desktop Portal. One private
//! D-Bus connection owns the registration and any open consent dialog. No global
//! keyboard listener or compositor scripting.
use crate::native_overlay::Side;
use futures_util::StreamExt;
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::{sync::oneshot, time::timeout};
use zbus::{
    zvariant::{OwnedObjectPath, OwnedValue, Value},
    Connection, Proxy,
};

const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const ROOT: &str = "/org/freedesktop/portal/desktop";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
const SESSION: &str = "org.freedesktop.portal.Session";
const REQUEST: &str = "org.freedesktop.portal.Request";
const APPIMAGE_ID: &str = "org.xodusgaming.nexus";
const NATIVE_ID: &str = "nexus-launcher";
pub(crate) const APP_ID: &str = if crate::app_paths::APPIMAGE {
    APPIMAGE_ID
} else {
    NATIVE_ID
};
const ID: &str = "nexus-overlay-toggle";
pub(crate) const DEFAULT_BINDING: &str = "Super+G";
const LIMIT: Duration = Duration::from_secs(5);
const CONSENT: Duration = Duration::from_secs(120);
const PREF: &str = "overlay-shortcut-opt-in";
const SIDE_PREF: &str = "overlay-shelf-position";
const YES: &[u8] = b"nexus-guide-shortcut-v2:enabled\n";
const NO: &[u8] = b"nexus-guide-shortcut-v1:disabled\n";

type Error = Box<dyn std::error::Error>;
type Options = HashMap<&'static str, Value<'static>>;
type Fields = HashMap<String, OwnedValue>;
type Shortcuts = Vec<(String, Fields)>;

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    #[default]
    Off,
    Waiting,
    Active(String),
    Unassigned,
    Failed,
    Stopping,
}

#[derive(Default)]
struct Mail {
    update: Option<Status>,
    pressed: bool,
}
struct Worker {
    cancel: Option<oneshot::Sender<()>>,
    mail: Arc<Mutex<Mail>>,
    task: Option<JoinHandle<Result<(), String>>>,
    configure: Arc<tokio::sync::Notify>,
}
impl Worker {
    fn start(description: String, preferred: String) -> io::Result<Self> {
        let (cancel, stop) = oneshot::channel();
        let mail = Arc::new(Mutex::new(Mail::default()));
        let shared = mail.clone();
        let configure = Arc::new(tokio::sync::Notify::new());
        let config = configure.clone();
        let task = thread::Builder::new()
            .name("nexus-portal-shortcut".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| e.to_string())?;
                rt.block_on(owned_session(
                    &description,
                    &preferred,
                    &shared,
                    &config,
                    stop,
                ))
                .map_err(|e| e.to_string())
            })?;
        Ok(Self {
            cancel: Some(cancel),
            mail,
            task: Some(task),
            configure,
        })
    }
    fn stop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
    }
    fn finished(&self) -> bool {
        self.task.as_ref().is_none_or(JoinHandle::is_finished)
    }
    fn reap(mut self) -> Result<(), String> {
        self.task
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| Err("Shortcut worker stopped unexpectedly".into()))
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Default)]
pub(crate) struct Shortcut {
    profile: Option<PathBuf>,
    restore: bool,
    opted_in: bool,
    pub status: Status,
    pub preference_problem: bool,
    worker: Option<Worker>,
    pub(crate) recording: bool,
    pub(crate) draft: Option<String>,
    preferred: Option<String>,
    restart: bool,
    pub(crate) side: Side,
    pub(crate) side_save_failed: bool,
}
impl Shortcut {
    pub(crate) fn set_primary_profile(&mut self, profile: &Path) {
        self.profile = Some(profile.to_owned());
        let saved = preference(profile).unwrap_or_default();
        self.opted_in = saved.0;
        self.preferred = saved.1;
        self.restore = self.opted_in;
        self.side = read_side(profile).unwrap_or_default();
    }
    fn remember(&mut self, enabled: bool) {
        if enabled == self.opted_in && !enabled {
            return;
        }
        self.preference_problem = self
            .profile
            .as_ref()
            .is_some_and(|path| save_preference(path, enabled, self.preferred.as_deref()).is_err());
        self.opted_in = enabled;
    }
    fn start(&mut self, description: String) {
        self.restore = false;
        if self.worker.is_some() {
            return;
        }
        let preferred = portal_trigger(self.preferred.as_deref().unwrap_or(DEFAULT_BINDING))
            .unwrap_or_else(|| "LOGO+g".into());
        if let Err(error) = ensure_desktop_entry() {
            eprintln!("[nexus-overlay-shortcut] desktop identity: {error}");
            self.status = Status::Failed;
            return;
        }
        match Worker::start(description, preferred) {
            Ok(worker) => {
                self.worker = Some(worker);
                self.status = Status::Waiting;
            }
            Err(_) => self.status = Status::Failed,
        }
    }
    pub(crate) fn toggle(&mut self, description: String) {
        if self.status == Status::Stopping {
            return;
        }
        self.restore = false;
        self.restart = false;
        self.recording = false;
        if self.worker.is_some() || self.opted_in {
            if self.worker.is_some() {
                self.stop();
            } else {
                self.status = Status::Off;
            }
            self.remember(false);
        } else {
            self.start(description);
        }
    }
    pub(crate) fn enabled(&self) -> bool {
        self.opted_in
            || matches!(
                self.status,
                Status::Waiting | Status::Active(_) | Status::Unassigned
            )
    }
    pub(crate) fn set_side(&mut self, side: Side) {
        if self.side != side || self.side_save_failed {
            self.side = side;
            self.side_save_failed = self
                .profile
                .as_ref()
                .is_some_and(|path| write_side(path, side).is_err());
        }
    }
    pub(crate) fn can_record(&self) -> bool {
        !matches!(self.status, Status::Waiting | Status::Stopping)
    }
    pub(crate) fn binding(&self) -> &str {
        self.draft
            .as_deref()
            .or(match &self.status {
                Status::Active(key) => Some(key.as_str()),
                _ => None,
            })
            .or(self.preferred.as_deref())
            .unwrap_or(DEFAULT_BINDING)
    }
    pub(crate) fn apply_recorded(&mut self, description: String) {
        let Some(binding) = self.draft.take() else {
            return;
        };
        self.preferred = Some(binding);
        if self.worker.is_some() {
            self.stop();
            self.restart = true;
        } else {
            self.start(description);
        }
    }
    pub(crate) fn configure_desktop(&self) {
        if matches!(self.status, Status::Active(_) | Status::Unassigned) {
            if let Some(worker) = &self.worker {
                worker.configure.notify_one();
            }
        }
    }
    pub(crate) fn opted_in(&self) -> bool {
        self.opted_in
    }
    pub(crate) fn stop(&mut self) {
        if let Some(worker) = &mut self.worker {
            worker.stop();
            self.status = Status::Stopping;
        }
    }
    /// Returns a coalesced press from the still-current registration. No
    /// signal is forwarded while permission is pending or the worker is stopping.
    pub(crate) fn poll(&mut self, available: bool, description: impl FnOnce() -> String) -> bool {
        if !available {
            self.stop();
            self.restart = false;
            self.recording = false;
        }
        if available && (self.restore || self.restart && self.worker.is_none()) {
            self.restart = false;
            self.start(description());
        }
        let Some(worker) = self.worker.as_ref() else {
            return false;
        };
        if worker.finished() {
            let stopped = self.status == Status::Stopping;
            let worker = self.worker.take().unwrap();
            if let Err(error) = worker.reap() {
                eprintln!("[nexus-overlay-shortcut] {error}");
            }
            self.status = if stopped { Status::Off } else { Status::Failed };
            return false;
        }
        if self.status == Status::Stopping {
            return false;
        }
        let mut mailbox = worker
            .mail
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let pressed = std::mem::take(&mut mailbox.pressed);
        let update = mailbox.update.take();
        drop(mailbox);
        if let Some(status) = update {
            self.status = status;
            if matches!(self.status, Status::Active(_)) {
                self.remember(true);
            }
        }
        available && pressed && !self.recording && matches!(self.status, Status::Active(_))
    }
}

fn preference(profile: &Path) -> io::Result<(bool, Option<String>)> {
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = crate::core::profile_directory(profile, owner)?;
    let mut bytes = Vec::new();
    match checked_preference(&dir, owner, PREF)? {
        Some(file) => {
            file.take(160).read_to_end(&mut bytes)?;
        }
        None => return Ok((false, None)),
    }
    if bytes == NO || bytes == b"nexus-guide-shortcut-v1:enabled\n" {
        return Ok((false, None));
    }
    if bytes == YES {
        return Ok((true, None));
    }
    let value = bytes
        .strip_prefix(YES)
        .and_then(|bytes| bytes.strip_suffix(b"\n"))
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .filter(|value| portal_trigger(value).is_some())
        .ok_or_else(|| crate::core::invalid("Invalid shortcut opt-in preference"))?;
    Ok((true, Some(value.to_owned())))
}
fn checked_preference(dir: &fs::File, owner: u32, name: &str) -> io::Result<Option<fs::File>> {
    let flags = nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK;
    match OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits())
        .open(crate::core::beneath(dir).join(name))
    {
        Ok(file) => {
            let m = file.metadata()?;
            if m.is_file() && m.uid() == owner && m.nlink() == 1 && m.mode() & 0o077 == 0 {
                Ok(Some(file))
            } else {
                Err(crate::core::invalid("Unsafe shortcut opt-in preference"))
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
fn save_preference(profile: &Path, enabled: bool, preferred: Option<&str>) -> io::Result<()> {
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = crate::core::profile_directory(profile, owner)?;
    checked_preference(&dir, owner, PREF)?;
    let root = crate::core::beneath(&dir);
    let mut file = tempfile::NamedTempFile::new_in(&root)?;
    file.write_all(if enabled { YES } else { NO })?;
    if let Some(binding) = preferred.filter(|_| enabled) {
        if portal_trigger(binding).is_none() {
            return Err(crate::core::invalid("Invalid overlay shortcut"));
        }
        writeln!(file, "{binding}")?;
    }
    file.as_file().sync_all()?;
    file.persist(root.join(PREF)).map_err(|e| e.error)?;
    dir.sync_all()
}

fn read_side(profile: &Path) -> io::Result<Side> {
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = crate::core::profile_directory(profile, owner)?;
    let mut bytes = Vec::new();
    if let Some(file) = checked_preference(&dir, owner, SIDE_PREF)? {
        file.take(8).read_to_end(&mut bytes)?;
    }
    Ok(if bytes == b"right\n" {
        Side::Right
    } else {
        Side::Left
    })
}
fn write_side(profile: &Path, side: Side) -> io::Result<()> {
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = crate::core::profile_directory(profile, owner)?;
    checked_preference(&dir, owner, SIDE_PREF)?;
    let root = crate::core::beneath(&dir);
    let mut file = tempfile::NamedTempFile::new_in(&root)?;
    file.write_all(if side == Side::Right {
        b"right\n"
    } else {
        b"left\n"
    })?;
    file.as_file().sync_all()?;
    file.persist(root.join(SIDE_PREF)).map_err(|e| e.error)?;
    dir.sync_all()
}

fn portal_trigger(binding: &str) -> Option<String> {
    if !crate::domain::util::overlay_shortcut_valid(binding) {
        return None;
    }
    let mut parts: Vec<_> = binding.split('+').collect();
    let key = parts.pop()?;
    let mut output: Vec<String> = parts
        .into_iter()
        .map(|m| {
            match m {
                "Super" => "LOGO",
                "Control" => "CTRL",
                "Alt" => "ALT",
                "Shift" => "SHIFT",
                _ => "",
            }
            .to_owned()
        })
        .collect();
    output.push(match key {
        "PageUp" => "Page_Up".into(),
        "PageDown" => "Page_Down".into(),
        "Space" => "space".into(),
        k if k.len() == 1 => k.to_ascii_lowercase(),
        k => k.into(),
    });
    Some(output.join("+"))
}

pub(crate) fn recorded_binding(
    key: &slint::winit_030::winit::keyboard::Key,
    modifiers: slint::winit_030::winit::keyboard::ModifiersState,
) -> Option<String> {
    use slint::winit_030::winit::keyboard::{Key, NamedKey};
    let key = match key {
        Key::Character(c) if c.len() == 1 => c.to_ascii_uppercase(),
        Key::Named(NamedKey::ArrowUp) => "Up".into(),
        Key::Named(NamedKey::ArrowDown) => "Down".into(),
        Key::Named(NamedKey::ArrowLeft) => "Left".into(),
        Key::Named(NamedKey::ArrowRight) => "Right".into(),
        Key::Named(key) => format!("{key:?}"),
        _ => return None,
    };
    let mut parts = Vec::new();
    for (has, name) in [
        (modifiers.super_key(), "Super"),
        (modifiers.control_key(), "Control"),
        (modifiers.alt_key(), "Alt"),
        (modifiers.shift_key(), "Shift"),
    ] {
        if has {
            parts.push(name);
        }
    }
    parts.push(&key);
    let binding = parts.join("+");
    portal_trigger(&binding).map(|_| binding)
}

// The host uses this stable desktop identity for the portal and, for an
// AppImage, the running window's icon. Preserve custom desktop entries.
pub(crate) fn ensure_desktop_entry() -> io::Result<()> {
    let data = if let Some(data) = crate::app_paths::shortcut_data_home() {
        data.to_owned()
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
            })
            .filter(|p| p.is_absolute())
            .ok_or_else(|| crate::core::invalid("Desktop application directory unavailable"))?
    };
    let exe = crate::app_paths::shortcut_entry()?;
    desktop_entry(&data.join("applications"), &exe, crate::app_paths::APPIMAGE)
}

fn same_desktop_entry(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
}

fn legacy_stub(path: &Path, expected: &fs::Metadata) -> io::Result<Option<String>> {
    // Match only the complete, iconless Electron portal stub, not a user entry
    // that happens to use the same desktop ID or retains its old marker.
    const START: &str = "[Desktop Entry]\nType=Application\nName=Nexus Launcher\nExec=\"";
    const END: &str =
        "\" %U\nNoDisplay=true\nStartupWMClass=org.xodusgaming.nexus\nX-Nexus-Managed=true\n";
    const LIMIT: u64 = 8192;
    if expected.nlink() != 1 || expected.len() > LIMIT {
        return Ok(None);
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    if !same_desktop_entry(expected, &file.metadata()?) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    let Ok(body) = String::from_utf8(bytes) else {
        return Ok(None);
    };
    let matches = body.len() as u64 <= LIMIT
        && body
            .strip_prefix(START)
            .and_then(|value| value.strip_suffix(END))
            .is_some_and(|exe| exe.starts_with('/') && !exe.chars().any(char::is_control));
    Ok(matches.then_some(body))
}

fn appimage_icon_line(applications: &Path, owner: u32) -> io::Result<String> {
    // The absolute path works without a mounted AppDir or icon-theme cache.
    let icon = applications.join(format!("{APPIMAGE_ID}.png"));
    let installed = fs::canonicalize(applications)?.join(format!("{APPIMAGE_ID}.png"));
    let installed = installed
        .to_str()
        .filter(|p| !p.chars().any(char::is_control))
        .ok_or_else(|| crate::core::invalid("Desktop application icon path unavailable"))?;
    match fs::symlink_metadata(&icon) {
        Ok(m) if m.is_file() && m.uid() == owner && m.mode() & 0o022 == 0 => (),
        Ok(_) => {
            return Err(crate::core::invalid(
                "Existing Nexus application icon was preserved",
            ))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let mut png = tempfile::NamedTempFile::new_in(applications)?;
            png.write_all(include_bytes!("../../../assets/icon.png"))?;
            png.as_file().sync_all()?;
            png.persist_noclobber(&icon).map_err(|e| e.error)?;
        }
        Err(e) => return Err(e),
    }
    Ok(format!("Icon={}\n", installed.replace('\\', "\\\\")))
}

fn desktop_entry(applications: &Path, exe: &Path, appimage: bool) -> io::Result<()> {
    fs::create_dir_all(applications)?;
    let directory = crate::core::directory(applications)?;
    let owner = fs::metadata("/proc/self")?.uid();
    let info = directory.metadata()?;
    if info.uid() != owner || info.mode() & 0o022 != 0 {
        return Err(crate::core::invalid(
            "Desktop application directory is not owned",
        ));
    }
    let applications = crate::core::beneath(&directory);
    let id = if appimage { APPIMAGE_ID } else { NATIVE_ID };
    let path = applications.join(format!("{id}.desktop"));
    match fs::symlink_metadata(&path) {
        Ok(info) if info.is_file() && info.uid() == owner && info.mode() & 0o022 == 0 => {
            if appimage {
                if let Some(body) = legacy_stub(&path, &info)? {
                    let icon = appimage_icon_line(&applications, owner)?;
                    let mut tmp = tempfile::NamedTempFile::new_in(&applications)?;
                    write!(tmp, "{body}{icon}")?;
                    tmp.as_file().sync_all()?;
                    if same_desktop_entry(&info, &fs::symlink_metadata(&path)?) {
                        tmp.persist(&path).map_err(|e| e.error)?;
                        directory.sync_all()?;
                    }
                }
            }
            return Ok(());
        }
        Ok(_) => {
            return Err(crate::core::invalid(
                "Existing Nexus desktop identity was preserved",
            ))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    let text = exe
        .to_str()
        .filter(|s| !s.chars().any(char::is_control))
        .ok_or_else(|| crate::core::invalid("Launcher path unavailable"))?;
    let quoted = text
        .replace('\\', "\\\\\\\\")
        .replace('"', "\\\"")
        .replace('`', "\\`")
        .replace('$', "\\$")
        .replace('%', "%%");
    let mut tmp = tempfile::NamedTempFile::new_in(&applications)?;
    let extra = if appimage {
        format!(
            "{}Categories=Game;\n",
            appimage_icon_line(&applications, owner)?
        )
    } else {
        "NoDisplay=true\n".into()
    };
    write!(tmp, "[Desktop Entry]\nType=Application\nName=Nexus Launcher\nExec=\"{quoted}\"\n{extra}StartupWMClass={id}\nTerminal=false\n")?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path).map_err(|error| error.error)?;
    directory.sync_all()
}

fn request_path(
    connection: &Connection,
    kind: &str,
    token: &str,
) -> Result<OwnedObjectPath, Error> {
    let sender = connection
        .unique_name()
        .and_then(|name| name.as_str().strip_prefix(':'))
        .ok_or("Portal connection has no unique owner")?
        .replace('.', "_");
    Ok(OwnedObjectPath::try_from(format!(
        "{ROOT}/{kind}/{sender}/{token}"
    ))?)
}
async fn register_identity(connection: &Connection) -> Result<(), Error> {
    let registry = Proxy::new(
        connection,
        DESKTOP,
        ROOT,
        "org.freedesktop.host.portal.Registry",
    )
    .await?;
    let options = Options::new();
    match registry
        .call::<_, _, ()>("Register", &(APP_ID, options))
        .await
    {
        Ok(()) => Ok(()),
        // Some older portal implementations have no host registry. Fall back
        // to their own application discovery, not to a different app identity.
        Err(zbus::Error::MethodError(name, _, _))
            if matches!(
                name.as_str(),
                "org.freedesktop.DBus.Error.UnknownMethod"
                    | "org.freedesktop.DBus.Error.UnknownInterface"
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}
async fn request<B: serde::Serialize + zbus::zvariant::DynamicType>(
    portal: &Proxy<'_>,
    method: &str,
    body: &B,
    token: &str,
) -> Result<Fields, Error> {
    let connection = portal.connection();
    let expected = request_path(connection, "request", token)?;
    let request = Proxy::new(connection, DESKTOP, expected.as_str(), REQUEST).await?;
    // Subscribe before the call, since fast backends can reply immediately.
    let mut stream = request.receive_signal("Response").await?;
    let response: OwnedObjectPath = portal.call(method, body).await?;
    if response != expected {
        return Err("Portal returned a foreign request handle".into());
    }
    let message = stream
        .next()
        .await
        .ok_or("Portal ended the shortcut request")?;
    let (code, fields): (u32, Fields) = message.body().deserialize()?;
    if code != 0 {
        return Err("Shortcut was not approved by the desktop".into());
    }
    Ok(fields)
}
async fn create<'a>(
    connection: &'a Connection,
    session: &OwnedObjectPath,
) -> Result<Proxy<'a>, Error> {
    register_identity(connection).await?;
    let portal = Proxy::new(connection, DESKTOP, ROOT, SHORTCUTS).await?;
    let options = Options::from([
        ("handle_token", Value::from("create_overlay")),
        ("session_handle_token", Value::from("nexus_overlay")),
    ]);
    let result = request(&portal, "CreateSession", &options, "create_overlay").await?;
    let value = result
        .get("session_handle")
        .ok_or("Missing portal session handle")?;
    // Desktop Portal originally returned this field as a string, later as o.
    if <&str>::try_from(value).ok() != Some(session.as_str())
        && <&zbus::zvariant::ObjectPath<'_>>::try_from(value)
            .ok()
            .map(|p| p.as_str())
            != Some(session.as_str())
    {
        return Err("Portal returned a foreign shortcut session".into());
    }
    Ok(portal)
}
fn trigger(shortcuts: &Shortcuts) -> Option<String> {
    let info = shortcuts
        .iter()
        .find(|(id, _)| id == ID)?
        .1
        .get("trigger_description")?;
    let text = <&str>::try_from(info).ok()?.trim();
    (!text.is_empty() && text.chars().count() <= 120 && !text.chars().any(char::is_control))
        .then(|| text.to_owned())
}
fn update(mail: &Mutex<Mail>, value: Option<&str>) {
    let mut mail = mail.lock().unwrap_or_else(|poison| poison.into_inner());
    mail.update = Some(match value {
        Some(label) => Status::Active(label.into()),
        None => Status::Unassigned,
    });
    mail.pressed = false;
}
#[derive(Default)]
struct Key {
    down: bool,
}
impl Key {
    fn signal(&mut self, expected: &str, path: &str, id: &str, activate: bool) -> bool {
        if path != expected || id != ID {
            return false;
        }
        let old = std::mem::replace(&mut self.down, activate);
        activate && !old
    }
}
async fn watch(
    connection: &Connection,
    handle: &OwnedObjectPath,
    description: &str,
    preferred: &str,
    mail: &Mutex<Mail>,
    configure: &tokio::sync::Notify,
) -> Result<(), Error> {
    let portal = timeout(LIMIT, create(connection, handle)).await??;
    let session = Proxy::new(connection, DESKTOP, handle.as_str(), SESSION).await?;
    // A single signal stream preserves press/release order even if both were
    // queued while the launcher was busy rendering or the desktop was loaded.
    let (mut signals, mut closed) = timeout(LIMIT, async {
        tokio::try_join!(
            portal.receive_all_signals(),
            session.receive_signal("Closed")
        )
    })
    .await??;
    let shortcut = vec![(
        ID,
        Options::from([
            ("description", Value::from(description.to_owned())),
            ("preferred_trigger", Value::from(preferred.to_owned())),
        ]),
    )];
    let options = Options::from([("handle_token", Value::from("bind_overlay"))]);
    // An empty parent is supported by the portal and avoids passing an X11
    // handle for a Wayland surface. Only the explicit user opt-in calls Bind.
    let mut result = timeout(
        CONSENT,
        request(
            &portal,
            "BindShortcuts",
            &(handle, shortcut, "", options),
            "bind_overlay",
        ),
    )
    .await??;
    let shortcuts = Shortcuts::try_from(
        result
            .remove("shortcuts")
            .ok_or("Portal did not report any bindings")?,
    )?;
    let mut binding = trigger(&shortcuts);
    update(mail, binding.as_deref());
    let mut key = Key::default();
    loop {
        tokio::select! {
            signal = signals.next() => {
                let signal = signal.ok_or("Portal stopped delivering shortcut signals")?;
                let header = signal.header();
                match header.member().map(|name| name.as_str()) {
                    Some(member @ ("Activated" | "Deactivated")) => {
                        let (path, id, _, _): (OwnedObjectPath, String, u64, Fields) = signal.body().deserialize()?;
                        if key.signal(handle.as_str(), path.as_str(), &id, member == "Activated") && binding.is_some() {
                            mail.lock().unwrap_or_else(|poison| poison.into_inner()).pressed ^= true;
                        }
                    }
                    Some("ShortcutsChanged") => {
                        let (path, shortcuts): (OwnedObjectPath, Shortcuts) = signal.body().deserialize()?;
                        if &path == handle { binding = trigger(&shortcuts); update(mail, binding.as_deref()); }
                    }
                    _ => (),
                }
            }
            _ = configure.notified() => {
                // v2 opens the desktop-owned editor for the bound action;
                // no direct write into KGlobalAccel or compositor settings.
                if let Err(error) = timeout(LIMIT, portal.call::<_, _, ()>("ConfigureShortcuts", &(handle, "", Options::new()))).await.map_err(|e|e.to_string()).and_then(|r|r.map_err(|e|e.to_string())) {
                    eprintln!("[nexus-overlay-shortcut] desktop editor unavailable: {error}");
                }
            }
            _ = closed.next() => return Err("Desktop closed the shortcut session".into()),
        }
    }
}
async fn close(connection: &Connection, handle: &OwnedObjectPath) -> Result<(), Error> {
    let session = Proxy::new(connection, DESKTOP, handle.as_str(), SESSION).await?;
    session.call::<_, _, ()>("Close", &()).await?;
    Ok(())
}
async fn owned_session(
    description: &str,
    preferred: &str,
    mail: &Mutex<Mail>,
    configure: &tokio::sync::Notify,
    mut stop: oneshot::Receiver<()>,
) -> Result<(), Error> {
    let connection = tokio::select! { _ = &mut stop => return Ok(()), result = timeout(LIMIT, Connection::session()) => result?? };
    let handle = request_path(&connection, "session", "nexus_overlay")?;
    let result = tokio::select! { biased; _ = &mut stop => Ok(()), r = watch(&connection, &handle, description, preferred, mail, configure) => r };
    // Request cancellation drops the async operation (also while awaiting user
    // consent). Close the pinned session, then disconnect our dedicated bus peer.
    let _ = timeout(LIMIT, close(&connection, &handle)).await;
    let _ = timeout(LIMIT, connection.close()).await;
    result
}

#[cfg(test)]
#[path = "guide_shortcut_bus_test.rs"]
mod bus_test;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_hotkey_records_valid_keyboard_chords_and_normalizes_portal_keys() {
        use slint::winit_030::winit::keyboard::{Key, ModifiersState, NamedKey};
        assert_eq!(
            recorded_binding(&Key::Character("h".into()), ModifiersState::ALT).as_deref(),
            Some("Alt+H")
        );
        assert_eq!(portal_trigger("Alt+H").as_deref(), Some("ALT+h"));
        assert_eq!(portal_trigger("Super+G").as_deref(), Some("LOGO+g"));
        assert_eq!(
            recorded_binding(&Key::Named(NamedKey::F9), ModifiersState::empty()).as_deref(),
            Some("F9")
        );
        assert_eq!(
            recorded_binding(&Key::Named(NamedKey::ArrowLeft), ModifiersState::CONTROL).as_deref(),
            Some("Control+Left")
        );
        assert!(recorded_binding(&Key::Character("h".into()), ModifiersState::empty()).is_none());
        assert!(recorded_binding(&Key::Named(NamedKey::Alt), ModifiersState::ALT).is_none());
        assert!(portal_trigger("Alt+Unknown").is_none());
    }
    #[test]
    fn overlay_hotkey_desktop_identity_is_native_and_does_not_overwrite_entries() {
        let fixture = tempfile::tempdir().unwrap();
        let old = fixture.path().join("xodus-nexus.desktop");
        fs::write(&old, b"original").unwrap();
        desktop_entry(fixture.path(), Path::new("/example/Nexus Launcher"), false).unwrap();
        let entry = fixture.path().join("nexus-launcher.desktop");
        let initial = fs::read_to_string(&entry).unwrap();
        assert!(initial.contains("Name=Nexus Launcher"));
        assert!(initial.contains("StartupWMClass=nexus-launcher"));
        assert!(initial.contains("Exec=\"/example/Nexus Launcher\""));
        desktop_entry(fixture.path(), Path::new("/replacement"), false).unwrap();
        assert_eq!(initial, fs::read_to_string(entry).unwrap());
        assert_eq!(fs::read(&old).unwrap(), b"original");
    }

    const LEGACY_STUB: &str = "[Desktop Entry]\nType=Application\nName=Nexus Launcher\nExec=\"/legacy/Xodus Nexus.AppImage\" %U\nNoDisplay=true\nStartupWMClass=org.xodusgaming.nexus\nX-Nexus-Managed=true\n";

    #[test]
    fn appimage_desktop_icon_repairs_only_the_legacy_portal_stub() {
        let fixture = tempfile::tempdir().unwrap();
        let entry = fixture.path().join("org.xodusgaming.nexus.desktop");
        let icon = fixture.path().join("org.xodusgaming.nexus.png");
        fs::write(&entry, LEGACY_STUB).unwrap();
        desktop_entry(fixture.path(), Path::new("/new/Nexus.AppImage"), true).unwrap();
        let repaired = format!("{LEGACY_STUB}Icon={}\n", icon.display());
        assert_eq!(fs::read_to_string(&entry).unwrap(), repaired);
        assert_eq!(
            fs::read(&icon).unwrap(),
            include_bytes!("../../../assets/icon.png")
        );
        let installed = fs::metadata(&entry).unwrap();
        desktop_entry(fixture.path(), Path::new("/other/Nexus.AppImage"), true).unwrap();
        assert_eq!(fs::read_to_string(&entry).unwrap(), repaired);
        assert_eq!(fs::metadata(&entry).unwrap().ino(), installed.ino());
    }

    #[test]
    fn appimage_desktop_icon_preserves_custom_and_linked_entries() {
        let fixture = tempfile::tempdir().unwrap();
        let entry = fixture.path().join("org.xodusgaming.nexus.desktop");
        let icon = fixture.path().join("org.xodusgaming.nexus.png");
        let exe = Path::new("/new/Nexus.AppImage");
        let custom = format!("{LEGACY_STUB}Icon=my-custom-icon\n");
        fs::write(&entry, &custom).unwrap();
        desktop_entry(fixture.path(), exe, true).unwrap();
        assert_eq!(fs::read_to_string(&entry).unwrap(), custom);
        assert!(!icon.exists());

        fs::write(&entry, LEGACY_STUB).unwrap();
        let other = fixture.path().join("another.desktop");
        fs::hard_link(&entry, &other).unwrap();
        desktop_entry(fixture.path(), exe, true).unwrap();
        assert_eq!(fs::read_to_string(&entry).unwrap(), LEGACY_STUB);
        assert!(!icon.exists());

        let unsafe_icon = tempfile::tempdir().unwrap();
        let entry = unsafe_icon.path().join("org.xodusgaming.nexus.desktop");
        fs::write(&entry, LEGACY_STUB).unwrap();
        std::os::unix::fs::symlink(&other, unsafe_icon.path().join("org.xodusgaming.nexus.png"))
            .unwrap();
        assert!(desktop_entry(unsafe_icon.path(), exe, true).is_err());
        assert_eq!(fs::read_to_string(&entry).unwrap(), LEGACY_STUB);
        assert_eq!(fs::read_to_string(&other).unwrap(), LEGACY_STUB);
    }

    #[test]
    fn overlay_hotkey_filters_other_sessions_and_waits_for_matching_release() {
        let mut key = Key::default();
        assert!(!key.signal("owned", "other", ID, true));
        assert!(!key.signal("owned", "owned", "other", true));
        assert!(key.signal("owned", "owned", ID, true));
        assert!(!key.signal("owned", "other", ID, false));
        assert!(!key.signal("owned", "owned", ID, true));
        assert!(!key.signal("owned", "owned", ID, false));
        assert!(key.signal("owned", "owned", ID, true));
    }

    #[test]
    fn overlay_hotkey_preference_roundtrips_without_editing_core_settings() {
        let temp = tempfile::tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = temp.path().join("service");
        fs::create_dir(&profile).unwrap();
        assert_eq!(preference(&profile).unwrap(), (false, None));
        save_preference(&profile, true, Some("Alt+H")).unwrap();
        assert_eq!(preference(&profile).unwrap(), (true, Some("Alt+H".into())));
        save_preference(&profile, false, None).unwrap();
        assert_eq!(preference(&profile).unwrap(), (false, None));
        assert_eq!(read_side(&profile).unwrap(), Side::Left);
        write_side(&profile, Side::Right).unwrap();
        assert_eq!(read_side(&profile).unwrap(), Side::Right);
        assert_eq!(preference(&profile).unwrap(), (false, None));
        assert!(!profile.join("launcher-state.json").exists());
    }

    #[test]
    #[ignore = "requires a real Desktop Portal; creates and closes a session without binding"]
    fn overlay_hotkey_real_portal_creates_and_closes_without_registering_keys() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let connection = timeout(LIMIT, Connection::session())
                .await
                .unwrap()
                .unwrap();
            let handle = request_path(&connection, "session", "nexus_overlay").unwrap();
            timeout(LIMIT, create(&connection, &handle))
                .await
                .unwrap()
                .unwrap();
            timeout(LIMIT, close(&connection, &handle))
                .await
                .unwrap()
                .unwrap();
            timeout(LIMIT, connection.close()).await.unwrap().unwrap();
            eprintln!("[nexus-shortcut-check] actual session created and closed; no keys bound");
        });
    }
}
