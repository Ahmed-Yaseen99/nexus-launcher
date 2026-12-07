//! Native platform ports.
//!
//! Contract (planning/IMPLEMENTATION-CONTRACT.md): an action either performs the
//! real OS integration and reports its actual result, or answers with an
//! explicit typed `UNSUPPORTED`. It never reports success for work it did not
//! do, and it never forwards an arbitrary process/shell/eval/read-file request.
//!
//! What is real today:
//!  * `clipboard-write`: copies text to the real OS clipboard through the
//!    `arboard` crate on a dedicated worker thread, so the UI never blocks and
//!    the platform-request reply carries the clipboard's actual result;
//!  * `open-external` / `reveal-path`: runs a fixed system opener (`xdg-open`)
//!    with the target as a single argv element — no shell, no command string;
//!    the source does the same for desktop targets (`main/desktop-open.ts`).
//!    The outcome is the actual spawned opener status, and failures are typed.
//!  * Steam keyboard requests are owned by the focused native UI, never the
//!    companion platform-action channel.
//!
//! File/directory choosers are real through the maintained `rfd` portal client
//! (`chooser.rs`) and the tray through `ksni` (`tray.rs`); notifications,
//! display inhibit and additional windows remain typed-unavailable in this
//! uncompiled slice.

pub(crate) mod steam_keyboard;
pub mod chooser;
pub(crate) mod browser_chooser;
pub mod game_folder;
pub(crate) mod guide_shortcut;
pub mod inhibit;
pub mod notifications;
pub mod pad;
pub(crate) mod sign_in_browser;
pub(crate) mod owned_sign_in;
pub mod tray;

use serde_json::Value;

use crate::wire::Wire;

/// Actions allowed to reach this host (frozen contract list).
pub const ALLOWED: &[&str] = &[
    "choose-directory",
    "choose-file",
    "save-file",
    "clipboard-write",
    "reveal-path",
    "open-external",
    "notification",
    "window-open",
    "window-close",
    "window-focus",
];

pub fn handle(_ui: &crate::generated::App, _wire: &Wire, action: &str, params: &Value) -> Result<Value, Value> {
    if !ALLOWED.contains(&action) {
        return Err(error("UNKNOWN_ACTION", "This native action is not part of the host allowlist."));
    }
    match action {
        "open-external" => open_external(params),
        // Revealing a path is opening its containing directory with the system
        // file manager; the source has no separate implementation.
        "reveal-path" => reveal(params),
        "window-focus" | "window-close" => Err(error(
            "UNSUPPORTED",
            "Only the main window is registered; additional native windows are not implemented yet.",
        )),
        "window-open" => Err(error("UNSUPPORTED", "Additional native windows are not implemented yet.")),
        "clipboard-write" => clipboard_write(params),
        // Pending + correlated: the reply acknowledges the queued OS request;
        // the real result arrives later through `poll_notifications`, keyed by the same id.
        "notification" => {
            let title = params.get("title").and_then(Value::as_str).unwrap_or("");
            let body = params.get("body").and_then(Value::as_str).unwrap_or("");
            notify_desktop(title,body).map(|id|serde_json::json!({"request":id,"state":"pending"}))
                .map_err(|reason|error("UNAVAILABLE",&reason))
        }
        // Real native dialogs through `rfd` on a dedicated worker. The reply
        // acknowledges the opened dialog; the SELECTED path (or a real cancel)
        // arrives asynchronously and is correlated by request id.
        chooser @ ("choose-directory" | "choose-file" | "save-file") => {
            let kind = match chooser {
                "choose-directory" => chooser::Kind::Directory,
                "choose-file" => chooser::Kind::File,
                _ => chooser::Kind::Save,
            };
            let default = params.get("defaultPath").and_then(Value::as_str);
            let file_name = params.get("fileName").and_then(Value::as_str);
            request_chooser(kind, default, file_name)
                .map(|id| serde_json::json!({ "dialog": id, "state": "opened" }))
                .map_err(|reason| error("CHOOSER_UNAVAILABLE", &reason))
        }
        _ => Err(error("UNSUPPORTED", "This native capability is not implemented yet.")),
    }
}

thread_local! {
    /// Long-lived clipboard owner channel (the object itself never leaves the
    /// owner thread, so ownership is retained for the process lifetime).
    static CLIPBOARD: std::cell::RefCell<Option<std::sync::mpsc::Sender<(String, std::sync::mpsc::Sender<Result<(), String>>)>>> =
        const { std::cell::RefCell::new(None) };
}

/// Owner thread: creates the clipboard once, keeps it alive, and serves writes.
fn clipboard_owner(receiver: std::sync::mpsc::Receiver<(String, std::sync::mpsc::Sender<Result<(), String>>)>) {
    let mut clipboard = match arboard::Clipboard::new() {
        Ok(clipboard) => clipboard,
        Err(error) => {
            // Report the real failure to every queued request, then stop.
            while let Ok((_, reply)) = receiver.recv() {
                let _ = reply.send(Err(format!("no clipboard: {error}")));
            }
            return;
        }
    };
    // The clipboard is owned for as long as this thread serves requests.
    while let Ok((text, reply)) = receiver.recv() {
        let _ = reply.send(clipboard.set_text(text).map_err(|error| error.to_string()));
    }
    drop(clipboard);
}

/// Copies text to the OS clipboard through the long-lived owner. `arboard` needs the
/// display connection, which is only safe off the UI thread; the reply is the
/// clipboard's actual outcome (a failure is reported, never assumed).
fn clipboard_write(params: &Value) -> Result<Value, Value> {
    let text = params
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| error("BAD_REQUEST", "clipboard-write needs a text value."))?;
    // The source refuses a clipboard copy of a log that no longer fits
    // (`The full log is no longer available.`); keep the same bound locally.
    if text.len() > 4 * 1024 * 1024 {
        return Err(error("TOO_LARGE", "This text is too large for the clipboard."));
    }
    // A clipboard owner must OUTLIVE the write on X11/Wayland: dropping the
    // object immediately ends ownership. One long-lived actor owns the
    // clipboard for the whole process and serves queued writes, so the reply
    // reports the real set_text outcome without the object being dropped.
    let (reply_tx, reply_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    CLIPBOARD.with(|slot| -> Result<(), Value> {
        let mut holder = slot.borrow_mut();
        if holder.is_none() {
            let (write_tx, write_rx) = std::sync::mpsc::channel::<(String, std::sync::mpsc::Sender<Result<(), String>>)>();
            std::thread::Builder::new()
                .name("nexus-clipboard-owner".into())
                .spawn(move || clipboard_owner(write_rx))
                .map_err(|_| error("UNAVAILABLE", "The clipboard owner could not start."))?;
            *holder = Some(write_tx);
        }
        let sender = holder.clone();
        match sender {
            Some(sender) => sender
                .send((text.to_string(), reply_tx))
                .map_err(|_| error("UNAVAILABLE", "The clipboard owner stopped.")),
            None => Err(error("UNAVAILABLE", "The clipboard owner stopped.")),
        }
    })?;
    // Bounded, non-blocking poll of the owner: the UI is only held for a short
    // spin, and a slow X11/Wayland owner is reported as pending rather than
    // freezing the interface.
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
    loop {
        match reply_rx.try_recv() {
            Ok(Ok(())) => return Ok(serde_json::json!({ "copied": true })),
            Ok(Err(detail)) => return Err(error("CLIPBOARD_FAILED", &format!("The clipboard could not be written: {detail}"))),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => return Err(error("UNAVAILABLE", "The clipboard owner stopped.")),
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                if std::time::Instant::now() >= deadline {
                    return Err(error("CLIPBOARD_PENDING", "The clipboard write is still pending."));
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }
}

/// Validates and opens an external target with the fixed system opener.
fn open_external(params: &Value) -> Result<Value, Value> {
    let target = params
        .get("target")
        .or_else(|| params.get("url"))
        .and_then(Value::as_str)
        .ok_or_else(|| error("BAD_REQUEST", "open-external needs a target string."))?;
    if target.is_empty() || target.len() > 4096 || target.chars().any(|ch| ch.is_control()) {
        return Err(error("BAD_REQUEST", "That external target is not valid."));
    }
    let allowed = target.starts_with("https://") || target.starts_with("http://");
    if !allowed {
        return Err(error("BAD_REQUEST", "Only http(s) links can be opened externally."));
    }
    run_opener(target)
}

/// Reveals a path: the containing directory is handed to the system opener.
fn reveal(params: &Value) -> Result<Value, Value> {
    let path = params.get("path").and_then(Value::as_str).ok_or_else(|| error("BAD_REQUEST", "reveal-path needs a path."))?;
    if path.is_empty() || path.len() > 4096 || path.chars().any(|ch| ch.is_control()) {
        return Err(error("BAD_REQUEST", "That path is not valid."));
    }
    let path = std::path::Path::new(path);
    // A file is revealed by opening its parent directory; a directory is opened.
    let directory = if path.is_dir() { path.to_path_buf() } else { path.parent().map(std::path::Path::to_path_buf).unwrap_or_else(|| path.to_path_buf()) };
    run_opener(directory.to_string_lossy().as_ref())
}

/// Spawns the fixed system opener directly (no shell). Reports the actual
/// exit status of the opener, so a missing/failing opener is visible.
fn run_opener(target: &str) -> Result<Value, Value> {
    match opener_command(target, |key| std::env::var(key).ok()).status() {
        Ok(status) if status.success() => Ok(serde_json::json!({ "opened": true })),
        Ok(status) => Err(error("OPEN_FAILED", &format!("The system opener exited with status {}.", status.code().unwrap_or(-1)))),
        Err(_) => Err(error("OPEN_UNAVAILABLE", "The system opener (xdg-open) is not available on this system.")),
    }
}

fn opener_command(target: &str, mut desktop_env: impl FnMut(&str) -> Option<String>) -> std::process::Command {
    let mut command = std::process::Command::new("/usr/bin/xdg-open");
    command.arg(target).env_clear().env("PATH", "/usr/bin:/bin").env("HOME", desktop_env("HOME").unwrap_or_default());
    // Keep application discovery (including exported Snap launchers), desktop
    // handler selection and session portals without inheriting the full environment.
    for key in ["XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR", "DISPLAY", "WAYLAND_DISPLAY",
        "XDG_DATA_DIRS", "XDG_CURRENT_DESKTOP", "DBUS_SESSION_BUS_ADDRESS"] {
        if let Some(value) = desktop_env(key) { command.env(key, value); }
    }
    command
}

#[cfg(test)]
#[test]
fn system_opener_keeps_desktop_handler_context_and_fixed_path() {
    let target="https://apps.microsoft.com/detail/fixture";
    let input=std::collections::BTreeMap::from([
        ("HOME","/fixture/home"),("XDG_DATA_DIRS","/var/lib/snapd/desktop:/usr/share"),
        ("XDG_CURRENT_DESKTOP","ubuntu:GNOME"),("DBUS_SESSION_BUS_ADDRESS","unix:path=/run/user/1000/bus"),
        ("WAYLAND_DISPLAY","wayland-0"),("XDG_RUNTIME_DIR","/run/user/1000"),
        ("PATH","/fixture/bin"),("BROWSER","/fixture/browser"),("LD_PRELOAD","/fixture/library.so"),
    ]);
    let command=opener_command(target,|key|input.get(key).map(|value|(*value).to_owned()));
    assert_eq!(command.get_program(),"/usr/bin/xdg-open");
    assert_eq!(command.get_args().collect::<Vec<_>>(),[std::ffi::OsStr::new(target)]);
    let env=command.get_envs().map(|(key,value)|(key.to_str().unwrap(),value.unwrap().to_str().unwrap())).collect::<std::collections::BTreeMap<_,_>>();
    assert_eq!(env,std::collections::BTreeMap::from([
        ("PATH","/usr/bin:/bin"),("HOME","/fixture/home"),("XDG_DATA_DIRS","/var/lib/snapd/desktop:/usr/share"),
        ("XDG_CURRENT_DESKTOP","ubuntu:GNOME"),("DBUS_SESSION_BUS_ADDRESS","unix:path=/run/user/1000/bus"),
        ("WAYLAND_DISPLAY","wayland-0"),("XDG_RUNTIME_DIR","/run/user/1000"),
    ]));
}

thread_local! {
    /// One persistent chooser worker for the process; dialogs are serialized.
    static CHOOSER: std::cell::RefCell<Option<std::rc::Rc<chooser::Chooser>>> = const { std::cell::RefCell::new(None) };
}

pub fn request_chooser(kind: chooser::Kind, default: Option<&str>, file_name: Option<&str>) -> Result<u64, String> {
    chooser_worker()
        .ok_or_else(|| "The native file chooser could not be started.".to_owned())?
        .request(kind, "Nexus Launcher", default, file_name)
}

fn chooser_worker() -> Option<std::rc::Rc<chooser::Chooser>> {
    CHOOSER.with(|slot| {
        let mut holder = slot.borrow_mut();
        if holder.is_none() {
            *holder = Some(std::rc::Rc::new(chooser::Chooser::start()));
        }
        holder.clone()
    })
}

thread_local! {
    static NOTIFICATIONS: std::cell::RefCell<Option<std::rc::Rc<notifications::Notifications>>> = const { std::cell::RefCell::new(None) };
}

fn notifications() -> Option<std::rc::Rc<notifications::Notifications>> {
    NOTIFICATIONS.with(|slot| {
        let mut holder = slot.borrow_mut();
        if holder.is_none() {
            *holder = Some(std::rc::Rc::new(notifications::Notifications::start()));
        }
        holder.clone()
    })
}

pub(crate) fn notify_desktop(title:&str,body:&str)->Result<u64,String> {
    notifications().ok_or_else(||"The notification worker could not be started.".to_string())?.notify(title,body)
}

pub(crate) fn notify_cloud_warning(title:&str,body:&str)->Result<u64,String> {
    notifications().ok_or_else(||"The notification worker could not be started.".to_string())?.cloud_warning(title,body)
}

pub(crate) fn notify_game_invite(title:&str,body:&str)->Result<u64,String> {
    notifications().ok_or_else(||"The notification worker could not be started.".to_string())?.game_invite(title,body)
}

pub(crate) fn take_notification_activations()->Vec<notifications::Activation> {
    NOTIFICATIONS.with(|slot|slot.borrow().as_ref().map(|worker|worker.take_activations())).unwrap_or_default()
}

/// Non-blocking drains of finished OS requests, correlated by request id.
pub fn poll_notifications() -> Vec<(u64, notifications::Outcome)> {
    NOTIFICATIONS.with(|slot| slot.borrow().as_ref().map(|worker| worker.poll())).unwrap_or_default()
}

/// Drains finished dialogs once per UI frame, correlated by request id. Never
/// blocks and never waits on the worker.
pub fn poll_chooser() -> Vec<(u64, chooser::Outcome)> {
    CHOOSER
        .with(|slot| slot.borrow().as_ref().map(|worker| worker.poll()))
        .unwrap_or_default()
}

fn error(code: &str, message: &str) -> Value {
    serde_json::json!({ "code": code, "message": message, "retryable": false })
}
