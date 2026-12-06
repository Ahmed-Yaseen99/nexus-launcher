//! Off-thread public Library page work.
//!
//! The Core thread still owns the short proof/lease phase and the cursor
//! generation. Only the account readback and public catalog metadata run in
//! the worker, so an install preview or other lease-taking request is never
//! blocked by the cold Library graph. Clear and login replacement stay queued
//! in submission order, and every page still replies exactly once.

use super::RpcError;
use crate::core_library::{Error as LibraryError, Library};
use serde_json::Value;
use std::path::Path;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

pub(crate) const LIBRARY_PROFILE_BUSY: &str = "LIBRARY_PROFILE_BUSY";

pub(super) fn library_error(error: LibraryError) -> RpcError {
    use crate::core_library::Error::*;
    match error {
        Arguments => ("BAD_ARGUMENTS", "Invalid account Library request.", false),
        OrderUnavailable => (
            "LIBRARY_ORDER_UNAVAILABLE",
            "Recently added order is unavailable. Choose Default order.",
            false,
        ),
        CursorExpired => (
            "LIBRARY_CURSOR_EXPIRED",
            "Refresh the Library and try again.",
            true,
        ),
        Expired => (
            "LIBRARY_CHANGED",
            "The Store account or market could not be verified. Refresh the Library.",
            true,
        ),
        Catalog => (
            "LIBRARY_UNAVAILABLE",
            "Microsoft Store game details could not be loaded.",
            true,
        ),
        Verify(crate::core_entitlements::VerifyError::ProfileBusy) => (
            LIBRARY_PROFILE_BUSY,
            "The launcher profile is busy. Try refreshing the Library again.",
            true,
        ),
        Verify(error) => super::access_error(error),
    }
}

pub(super) struct LibraryDone {
    pub(super) id: String,
    pub(super) epoch: u64,
    pub(super) market: String,
    pub(super) result: Result<Value, LibraryError>,
}

enum LibraryAction {
    Clear,
    Replace(Box<Library>),
}

struct LibraryWorker {
    id: String,
    epoch: u64,
    market: String,
    worker: JoinHandle<(Library, Result<Value, LibraryError>)>,
}

/// Owns the cursor generation and proof while one page's public metadata runs
/// off the Core loop. Clear and login replacement are queued in submission
/// order and applied when the page returns; a page carrying an older epoch is
/// answered as stale.
pub(super) struct LibraryJobs {
    library: Option<Library>,
    active: Option<LibraryWorker>,
    deferred: Vec<LibraryAction>,
    epoch: u64,
}

impl LibraryJobs {
    pub(super) fn new(library: Library) -> Self {
        Self {
            library: Some(library),
            active: None,
            deferred: Vec::new(),
            epoch: 0,
        }
    }

    pub(super) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(super) fn busy(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn clear(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.active.is_some() {
            self.deferred.push(LibraryAction::Clear);
        } else if let Some(library) = self.library.as_mut() {
            library.clear();
        }
    }

    pub(super) fn replace(&mut self, library: Library) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.active.is_some() {
            self.deferred.push(LibraryAction::Replace(Box::new(library)));
        } else {
            self.library = Some(library);
        }
    }

    /// Prepare the proof on the calling (Core) thread, then serve the public
    /// metadata in one worker. The worker holds no profile lease.
    pub(super) fn start(
        &mut self,
        profile: &Path,
        market: &str,
        args: &[Value],
        id: &str,
    ) -> Result<(), LibraryError> {
        if self.active.is_some() {
            return Err(LibraryError::Expired);
        }
        {
            let Some(library) = self.library.as_mut() else {
                return Err(LibraryError::Expired);
            };
            library.prepare(profile, market, args)?;
        }
        let args = args.to_vec();
        self.spawn_with(id, market, move |mut library| {
            let result = library.serve(&args);
            (library, result)
        })
    }

    /// Recheck the account and proof expiry on the Core thread after the page
    /// returns. The worker itself never reads the profile or starts a helper.
    pub(super) fn finish(&mut self, profile: &Path) -> Result<(), LibraryError> {
        self.library
            .as_mut()
            .ok_or(LibraryError::Expired)?
            .finish(profile)
    }

    /// Detach a running page on explicit shutdown. The worker holds no lease
    /// or backend child, so it can finish its public HTTP work unobserved; the
    /// caller still sends the pending request a terminal result.
    pub(super) fn abandon(&mut self) -> Option<String> {
        let active = self.active.take()?;
        self.deferred.clear();
        if self.library.is_none() {
            self.library = Some(Library::default());
        }
        Some(active.id)
    }

    pub(super) fn abandon_reply(&mut self) -> Option<Value> {
        let id = self.abandon()?;
        Some(serde_json::json!({"v":crate::wire::VERSION,"kind":"response","id":id,"ok":false,
            "error":{"code":"SHUTTING_DOWN","message":"The Library page was cancelled because the launcher is closing.","retryable":false}}))
    }

    fn spawn_with<F>(&mut self, id: &str, market: &str, compute: F) -> Result<(), LibraryError>
    where
        F: FnOnce(Library) -> (Library, Result<Value, LibraryError>) + Send + 'static,
    {
        if self.active.is_some() {
            return Err(LibraryError::Expired);
        }
        let Some(library) = self.library.take() else {
            return Err(LibraryError::Expired);
        };
        let epoch = self.epoch;
        // Hand the Library over after a successful spawn so a thread-creation
        // failure can restore the exact cursor state instead of discarding it.
        let (send, receive) = mpsc::channel::<Library>();
        let worker = thread::Builder::new()
            .name("nexus-library".into())
            .spawn(move || {
                let Ok(library) = receive.recv() else {
                    return (Library::default(), Err(LibraryError::Expired));
                };
                compute(library)
            });
        let worker = match worker {
            Ok(worker) => worker,
            Err(_) => {
                self.library = Some(library);
                return Err(LibraryError::Catalog);
            }
        };
        if let Err(mpsc::SendError(library)) = send.send(library) {
            self.library = Some(library);
            let _ = worker.join();
            return Err(LibraryError::Catalog);
        }
        self.active = Some(LibraryWorker {
            id: id.to_owned(),
            epoch,
            market: market.to_owned(),
            worker,
        });
        Ok(())
    }

    pub(super) fn poll(&mut self) -> Option<LibraryDone> {
        if !self.active.as_ref().is_some_and(|active| active.worker.is_finished()) {
            return None;
        }
        let active = self.active.take()?;
        let (mut library, result) = active
            .worker
            .join()
            .unwrap_or_else(|_| (Library::default(), Err(LibraryError::Expired)));
        for action in self.deferred.drain(..) {
            match action {
                LibraryAction::Clear => library.clear(),
                LibraryAction::Replace(replacement) => library = *replacement,
            }
        }
        self.library = Some(library);
        Some(LibraryDone {
            id: active.id,
            epoch: active.epoch,
            market: active.market,
            result,
        })
    }

    #[cfg(test)]
    pub(crate) fn cached(&self) -> bool {
        self.library
            .as_ref()
            .is_some_and(Library::has_cached_proof)
    }
}

impl Drop for LibraryJobs {
    fn drop(&mut self) {
        // The worker has no profile path, lease or backend child. Explicit
        // shutdown abandons it with a terminal reply before acknowledging; a
        // stdin close detaches the bounded public HTTP tail instead of
        // stalling process exit.
        let _ = self.active.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait_library(jobs: &mut LibraryJobs) -> Option<LibraryDone> {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Some(done) = jobs.poll() {
                return Some(done);
            }
            thread::sleep(Duration::from_millis(2));
        }
        None
    }

    fn blocked_library_page(jobs: &mut LibraryJobs, id: &str) -> mpsc::Sender<()> {
        let (started, started_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<()>();
        jobs.spawn_with(id, "CZ", move |library| {
            let _ = started.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
            (library, Ok(Value::Null))
        })
        .unwrap();
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("library worker must start");
        release
    }

    #[test]
    fn library_page_runs_off_thread_and_clear_marks_it_stale() {
        let mut initial = Library::default();
        initial.fixture_cache();
        let mut jobs = LibraryJobs::new(initial);
        let release = blocked_library_page(&mut jobs, "page-1");
        assert!(jobs.poll().is_none(), "a running page must not block or reply early");
        jobs.clear();
        let epoch = jobs.epoch();
        release.send(()).unwrap();
        let done = wait_library(&mut jobs).expect("the page worker must settle");
        assert_eq!(done.id, "page-1");
        assert!(done.epoch < epoch, "the page carries the pre-clear generation");
        assert!(!jobs.cached(), "the deferred clear must be applied after the page returns");
    }

    #[test]
    fn deferred_replace_survives_and_a_later_clear_wins() {
        let mut jobs = LibraryJobs::new(Library::default());
        let release = blocked_library_page(&mut jobs, "page-replace");
        let mut replacement = Library::default();
        replacement.fixture_cache();
        jobs.replace(replacement);
        release.send(()).unwrap();
        let done = wait_library(&mut jobs).expect("the page worker must settle");
        assert_eq!(done.epoch + 1, jobs.epoch());
        assert!(jobs.cached(), "the login replacement must be kept");

        let mut jobs = LibraryJobs::new(Library::default());
        let release = blocked_library_page(&mut jobs, "page-clear");
        let mut replacement = Library::default();
        replacement.fixture_cache();
        jobs.replace(replacement);
        jobs.clear();
        release.send(()).unwrap();
        let _ = wait_library(&mut jobs).expect("the page worker must settle");
        assert!(!jobs.cached(), "a clear submitted after the replacement must win");
    }

    #[test]
    fn one_page_at_a_time_is_typed_busy() {
        let mut jobs = LibraryJobs::new(Library::default());
        let release = blocked_library_page(&mut jobs, "page-1");
        assert!(jobs.busy());
        assert!(jobs
            .spawn_with("page-2", "CZ", |library| (library, Ok(Value::Null)))
            .is_err());
        release.send(()).unwrap();
        let done = wait_library(&mut jobs).expect("the page worker must settle");
        assert_eq!(done.id, "page-1");
    }

    #[test]
    fn shutdown_abandons_the_page_without_joining() {
        let mut initial = Library::default();
        initial.fixture_cache();
        let mut jobs = LibraryJobs::new(initial);
        let release = blocked_library_page(&mut jobs, "page-abandon");
        let reply = jobs.abandon_reply().unwrap();
        assert_eq!(reply["id"], "page-abandon");
        assert_eq!(reply["error"]["code"], "SHUTTING_DOWN");
        assert_eq!(reply["ok"], false);
        assert!(jobs.abandon_reply().is_none(), "the abandoned page gets one terminal response");
        assert!(!jobs.busy());
        assert!(!jobs.cached(), "an abandoned page must not keep its cursor proof");
        release.send(()).unwrap();
    }

    #[test]
    fn library_profile_lock_contention_is_not_a_license_failure() {
        use serde_json::json;
        use std::{fs, os::unix::fs::{DirBuilderExt, MetadataExt}};
        let slot = tempfile::Builder::new().prefix("library-profile-busy-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = slot.path().join("service");
        fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let owner = fs::metadata("/proc/self").unwrap().uid();
        let held = crate::core::profile_directory(&profile, owner).unwrap();
        held.try_lock().unwrap();
        let mut jobs = LibraryJobs::new(Library::default());
        let args = [json!("all"), Value::Null, json!(true), Value::Null];
        let error = jobs.start(&profile, "CZ", &args, "library").unwrap_err();
        assert_eq!(library_error(error).0, LIBRARY_PROFILE_BUSY);
        assert!(!jobs.busy());
        assert!(!jobs.cached());
        assert_eq!(library_error(LibraryError::Verify(crate::core_entitlements::VerifyError::Unavailable)).0, "LIBRARY_UNAVAILABLE");
        drop(held);
        crate::core::profile_directory(&profile, owner).unwrap().try_lock().unwrap();
    }

    #[test]
    fn library_errors_keep_the_existing_codes() {
        assert_eq!(library_error(LibraryError::Arguments).0, "BAD_ARGUMENTS");
        assert_eq!(
            library_error(LibraryError::CursorExpired).0,
            "LIBRARY_CURSOR_EXPIRED"
        );
        assert_eq!(library_error(LibraryError::Expired).0, "LIBRARY_CHANGED");
        assert_eq!(library_error(LibraryError::Catalog).0, "LIBRARY_UNAVAILABLE");
    }
}
