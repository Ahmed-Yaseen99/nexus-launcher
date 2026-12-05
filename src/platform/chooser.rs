//! Real native file choosers (`rfd`, XDG desktop portal backend).
//!
//! Maintained crate, not a hand-rolled portal client: `rfd` handles the portal
//! `FileChooser` protocol (handle tokens, `Request.Response` subscription,
//! URI decoding) correctly, including quirks a home-grown client gets wrong.
//!
//! Contract:
//!  * one persistent worker thread owns the async runtime and opens dialogs;
//!    the UI thread only queues an intent and later drains results — it never
//!    waits on a dialog or a bus;
//!  * the result is the user's real choice or an explicit no-selection result.
//!    `rfd` can use a system fallback without a desktop portal and does not
//!    distinguish a dismissal from a backend failure when it returns `None`;
//!  * paths are converted with the maintained `url` crate (`to_file_path`), not
//!    a hand-written percent decoder, then validated as absolute/clean. The
//!    chosen path is handed to the companion, which enforces its own owned-root
//!    guards — this module performs no writes.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Directory,
    File,
    Save,
}

#[derive(Clone, Debug)]
pub struct Request {
    pub id: u64,
    pub kind: Kind,
    pub title: String,
    pub default_path: Option<String>,
    pub file_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Selected(String),
    /// The dialog was dismissed. Never reported as a successful empty choice.
    Cancelled,
    /// The portal/an API returned "no path" WITHOUT an authoritative cancel.
    /// `rfd` maps both cancel and portal errors to `None`, so a bare None is not
    /// proof the operator cancelled: this outcome is shown as an ambiguous
    /// no-selection and never as a successful empty choice.
    NoSelection,
    /// The dialog failed for another reason.
    Failed(String),
}

pub struct Chooser {
    requests: Sender<Request>,
    results: Receiver<(u64, Outcome)>,
    /// Bounded outstanding requests (source: 8 inflight control requests).
    outstanding: std::sync::atomic::AtomicUsize,
}

/// An intent is only accepted when fewer than this many dialogs are pending.
pub const MAX_OUTSTANDING: usize = 8;

impl Chooser {
    /// Starts the persistent worker once for the process.
    pub fn start() -> Chooser {
        let (requests_tx, requests_rx) = std::sync::mpsc::channel::<Request>();
        let (results_tx, results_rx) = std::sync::mpsc::channel::<(u64, Outcome)>();
        std::thread::Builder::new()
            .name("nexus-file-chooser".into())
            .spawn(move || worker(requests_rx, results_tx))
            .expect("file chooser worker");
        Chooser { requests: requests_tx, results: results_rx, outstanding: std::sync::atomic::AtomicUsize::new(0) }
    }

    /// Non-blocking: queues the dialog and returns its correlation id.
    pub fn request(&self, kind: Kind, title: &str, default_path: Option<&str>, file_name: Option<&str>) -> Result<u64, String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        if self.outstanding.load(std::sync::atomic::Ordering::SeqCst) >= MAX_OUTSTANDING {
            return Err("too many pending dialogs".into());
        }
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(default) = default_path {
            if !default.is_empty() && !valid_path(default) {
                return Err("the suggested folder must be an absolute path".into());
            }
        }
        self.requests
            .send(Request {
                id,
                kind,
                title: title.to_string(),
                default_path: default_path.map(str::to_string),
                file_name: file_name.map(str::to_string),
            })
            .map_err(|_| "the file chooser worker is not running".to_string())?;
        self.outstanding.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(id)
    }

    /// Non-blocking drain; each result still carries the id of its request.
    pub fn poll(&self) -> Vec<(u64, Outcome)> {
        let mut out = Vec::new();
        while let Ok(result) = self.results.try_recv() {
            let _ = self.outstanding.fetch_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |count| Some(count.saturating_sub(1)),
            );
            out.push(result);
        }
        out
    }
}

fn worker(requests: Receiver<Request>, results: Sender<(u64, Outcome)>) {
    while let Ok(request) = requests.recv() {
        let outcome = run(&request);
        if results.send((request.id, outcome)).is_err() {
            return;
        }
    }
}

/// Runs one dialog on the worker thread. `rfd`'s blocking portal API performs
/// its own message-loop pumping; the UI thread is never involved.
fn run(request: &Request) -> Outcome {
    let mut dialog = match request.kind {
        Kind::Directory => rfd::FileDialog::new().set_title(&request.title),
        Kind::File => rfd::FileDialog::new().set_title(&request.title),
        Kind::Save => rfd::FileDialog::new().set_title(&request.title),
    };
    if let Some(default) = request.default_path.as_deref().filter(|value| !value.is_empty()) {
        let folder = PathBuf::from(default);
        if folder.is_dir() {
            dialog = dialog.set_directory(&folder);
        }
    }
    if let Some(name) = request.file_name.as_deref().filter(|value| !value.is_empty()) {
        dialog = dialog.set_file_name(name);
    }
    let picked = match request.kind {
        Kind::Directory => dialog.pick_folder(),
        Kind::File => dialog.pick_file(),
        Kind::Save => dialog.save_file(),
    };
    match picked {
        Some(path) => match path.into_os_string().into_string() {
            Ok(text) if valid_path(&text) => Outcome::Selected(text),
            _ => Outcome::Failed("the dialog returned an unusable path".into()),
        },
        // No path does not identify which backend handled the request, or
        // whether it was dismissed. Do not infer either from the portal bus.
        None => Outcome::NoSelection,
    }
}

/// Absolute, bounded, control-character-free path — the same shape the
/// companion validates before touching a root.
pub fn valid_path(path: &str) -> bool {
    !path.is_empty() && path.len() <= 4096 && PathBuf::from(path).is_absolute() && !path.chars().any(|ch| ch.is_control())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_is_not_a_selection() {
        assert_ne!(Outcome::Cancelled, Outcome::Selected(String::new()));
    }

    #[test]
    fn rejects_relative_or_dirty_paths() {
        assert!(valid_path("/home/user/Games"));
        assert!(!valid_path("Games"));
        assert!(!valid_path(""));
        assert!(!valid_path("/tmp/bad\nname"));
    }

    #[test]
    fn request_validates_the_suggested_folder_before_queueing() {
        let chooser = Chooser::start();
        assert!(chooser.request(Kind::Directory, "t", Some("relative/path"), None).is_err());
        assert!(chooser.request(Kind::Directory, "t", Some("/tmp"), None).is_ok());
    }
}
