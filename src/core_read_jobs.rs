//! Off-thread public Library page work.
//!
//! The Core thread owns the cursor generation, not network or backend I/O.
//! Clear and login replacement stay queued in submission order, and every
//! page still replies exactly once.

use super::RpcError;
use crate::{core_entitlements, core_library::{Error as LibraryError, Library}};
use serde_json::{Value, json};
use std::{fs::{File, OpenOptions}, os::unix::fs::{MetadataExt, OpenOptionsExt}, path::Path};
use std::sync::{Arc, Mutex, mpsc, atomic::{AtomicBool, Ordering}};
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
    pub(super) profile: Option<ProfileScope>,
    pub(super) account: Option<String>,
}

pub(crate) struct ProfileScope {
    root: File,
    store: File,
    owner: u32,
    account: Option<AccountStamp>,
}

impl ProfileScope {
    pub(crate) fn capture(profile: &Path) -> Option<Self> {
        let owner = std::fs::metadata("/proc/self").ok()?.uid();
        let root = super::profile_directory(profile, owner).ok()?;
        let store = crate::core_account::existing_store(profile, owner).ok()??;
        let mut scope = Self { root, store, owner, account: None };
        scope.account = match scope.stamp_account() {
            Ok(stamp) => Some(stamp),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None, // Older encrypted session, still lease-bound.
            Err(_) => return None,
        };
        Some(scope)
    }

    pub(crate) fn market_current(&self, profile: &Path, market: &str) -> bool {
        let check = || -> std::io::Result<bool> {
            let current = super::profile_directory(profile, self.owner)?;
            let store = crate::core_account::existing_store(profile, self.owner)?.ok_or_else(|| super::invalid("Store profile changed"))?;
            let inode = |dir: &File| dir.metadata().map(|m| (m.dev(), m.ino()));
            if inode(&current)? != inode(&self.root)? || inode(&store)? != inode(&self.store)? { return Ok(false); }
            if self.account.as_ref().is_some_and(|stamp| !self.account_current(stamp)) { return Ok(false); }
            let state = super::read_state(&current, self.owner)?;
            Ok(crate::core_market::configured(Some(&current), self.owner, &state["settings"])? == market)
        };
        check().unwrap_or(false)
    }

    fn account_record(&self) -> std::io::Result<File> {
        let cipher = super::descend(self.store.try_clone()?, Path::new("ciphertext"), Some(self.owner))?;
        let file = OpenOptions::new().read(true).custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(super::beneath(&cipher).join(account_record_name()))?;
        let m = file.metadata()?;
        if !m.is_file() || m.uid() != self.owner || m.mode() & 0o077 != 0 || m.nlink() != 1 || m.len() > 128*1024 {
            return Err(super::invalid("The encrypted Store account record changed"));
        }
        Ok(file)
    }

    fn stamp_account(&self) -> std::io::Result<AccountStamp> {
        let file = self.account_record()?;
        let signature = account_signature(&file)?;
        Ok(AccountStamp { _held: file, signature })
    }

    fn account_current(&self, expected: &AccountStamp) -> bool {
        self.account_record().and_then(|current| account_signature(&current)).is_ok_and(|stamp| stamp == expected.signature)
    }

    pub(crate) fn committed_account(&self) -> bool { self.account.is_some() }
}

fn account_record_name() -> String {
    use sha2::{Digest, Sha256};
    // Portable credentials v1 derives this non-secret name from profile +
    // record name. This binds the inode without ever accessing plaintext.
    format!("rec-{:x}", Sha256::digest(b"nexus-portable-credentials/record/v1\0native-test-profile\0user-accounts-v2"))
}

// Holding the old inode prevents reuse after atomic replacement. ctime/mtime
// also invalidate in-place edits even if the namespace has not changed.
type AccountSignature = (u64, u64, u64, i64, i64, i64, i64);
struct AccountStamp { _held: File, signature: AccountSignature }
fn account_signature(file: &File) -> std::io::Result<AccountSignature> {
    let m = file.metadata()?;
    Ok((m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()))
}

type LibraryResult = (Library, Result<Value, LibraryError>, Option<ProfileScope>);

enum LibraryAction {
    Clear,
    Replace(Box<Library>),
}

struct LibraryWorker {
    id: String,
    epoch: u64,
    market: String,
    io: Arc<IoGate>,
    worker: JoinHandle<LibraryResult>,
}

struct AccessWorker {
    id: String,
    epoch: u64,
    market: String,
    io: Arc<IoGate>,
    worker: JoinHandle<(Result<Value, LibraryError>, Option<ProfileScope>)>,
}

#[derive(Default)]
struct IoGate {
    cancelled: AtomicBool,
    local_io: Mutex<()>,
}

impl IoGate {
    fn cancelled(&self) -> bool { self.cancelled.load(Ordering::Acquire) }
    fn cancel(&self) { self.cancelled.store(true, Ordering::Release); }
    fn check(&self) -> Result<(), LibraryError> {
        if self.cancelled() { Err(LibraryError::Expired) } else { Ok(()) }
    }
    fn local<T>(&self, action: impl FnOnce() -> Result<T, LibraryError>) -> Result<T, LibraryError> {
        let _owned_io = self.local_io.lock().map_err(|_| LibraryError::Expired)?;
        self.check()?;
        action()
    }
    fn settle(&self) {
        self.cancel();
        // The helper polls cancellation and reaps its child. Do not join the
        // public HTTP tail, which never holds this mutex or the profile lease.
        drop(self.local_io.lock());
    }
}

/// Owns the cursor generation and proof while one page's public metadata runs
/// off the Core loop. Clear and login replacement are queued in submission
/// order and applied when the page returns; a page carrying an older epoch is
/// answered as stale.
pub(super) struct LibraryJobs {
    library: Option<Library>,
    active: Option<LibraryWorker>,
    access: Option<AccessWorker>,
    deferred: Vec<LibraryAction>,
    epoch: u64,
}

impl LibraryJobs {
    pub(super) fn new(library: Library) -> Self {
        Self {
            library: Some(library),
            active: None,
            access: None,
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
        if let Some(active) = &self.access { active.io.cancel(); }
        if let Some(active) = &self.active {
            active.io.cancel();
            self.deferred.push(LibraryAction::Clear);
        } else if let Some(library) = self.library.as_mut() {
            library.clear();
        }
    }

    pub(super) fn replace(&mut self, library: Library) {
        self.epoch = self.epoch.wrapping_add(1);
        if let Some(active) = &self.access { active.io.cancel(); }
        if let Some(active) = &self.active {
            active.io.cancel();
            self.deferred.push(LibraryAction::Replace(Box::new(library)));
        } else {
            self.library = Some(library);
        }
    }

    /// The worker obtains the proof, then serves public metadata without a lease.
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
        let args = args.to_vec();
        let profile = profile.to_path_buf();
        let configured = market.to_owned();
        self.spawn_with_io(id, market, move |mut library, io| {
            let scope = ProfileScope::capture(&profile);
            let result = (|| {
                io.local(|| library.prepare_display(&profile, &configured, &args, || io.cancelled()))?;
                if scope.as_ref().is_none_or(|scope| !scope.market_current(&profile, &configured)) {
                    return Err(LibraryError::Expired);
                }
                io.check()?;
                let page = library.serve(&args)?;
                io.local(|| library.finish_display(&profile, || io.cancelled()))?;
                Ok(page)
            })();
            // A failed catalog phase must not leave the newly fetched proof in
            // circulation without the post-metadata account check.
            if result.as_ref().is_err_and(|e| !matches!(e, LibraryError::Arguments | LibraryError::CursorExpired)) {
                library.clear();
            }
            (library, result, scope)
        })
    }

    /// Reap any local helper, detach public HTTP and send a terminal response.
    pub(super) fn abandon(&mut self) -> Option<String> {
        let active = self.active.take()?;
        active.io.settle();
        self.deferred.clear();
        if self.library.is_none() {
            self.library = Some(Library::default());
        }
        Some(active.id)
    }

    pub(super) fn abandon_reply(&mut self) -> Option<Value> {
        let id = self.abandon()?;
        Some(json!({"v":crate::wire::VERSION,"kind":"response","id":id,"ok":false,
            "error":{"code":"SHUTTING_DOWN","message":"The Library page was cancelled because the launcher is closing.","retryable":false}}))
    }

    pub(super) fn abandon_replies(&mut self) -> impl Iterator<Item=Value> {
        let library = self.abandon_reply();
        let access = self.access.take().map(|active| {
            active.io.settle();
            json!({"v":crate::wire::VERSION,"kind":"response","id":active.id,"ok":false,
                "error":{"code":"SHUTTING_DOWN","message":"The Store access check was cancelled because the launcher is closing.","retryable":false}})
        });
        library.into_iter().chain(access)
    }

    pub(super) fn start_access(&mut self, profile: &Path, market: &str, ids: Vec<String>, id: &str) -> Result<(), RpcError> {
        if self.access.is_some() {
            return Err(("PROFILE_BUSY", "Store access is already being checked.", true));
        }
        let profile = profile.to_owned();
        let configured = market.to_owned();
        self.spawn_access(id, market, move |io| {
            let scope = ProfileScope::capture(&profile);
            let result = (|| {
                let (proof, binding) = io.local(|| core_entitlements::library_display_proof(&profile, &configured, || io.cancelled()).map_err(LibraryError::Verify))?;
                if scope.as_ref().is_none_or(|scope| !scope.market_current(&profile, &configured)) {
                    return Err(LibraryError::Expired);
                }
                let ids = ids.iter().map(String::as_str).collect::<Vec<_>>();
                io.check()?;
                let result = core_entitlements::project_store_access(&proof, &configured, &ids, chrono::Utc::now());
                io.local(|| {
                    if !core_entitlements::display_account_current(&profile, &proof.account, binding.as_deref(), || io.cancelled())
                        || !result["expiresAtMs"].as_i64().is_some_and(|until| until > chrono::Utc::now().timestamp_millis())
                    { return Err(LibraryError::Expired); }
                    Ok(result)
                })
            })();
            (result, scope)
        })
    }

    fn spawn_access(&mut self, id: &str, market: &str,
        compute: impl FnOnce(&IoGate) -> (Result<Value, LibraryError>, Option<ProfileScope>) + Send + 'static,
    ) -> Result<(), RpcError> {
        let io = Arc::new(IoGate::default());
        let work_io = io.clone();
        let worker = thread::Builder::new().name("nexus-store-access".into()).spawn(move || compute(&work_io))
            .map_err(|_| ("LIBRARY_UNAVAILABLE", "The Store access check could not start.", true))?;
        self.access = Some(AccessWorker { id: id.into(), epoch: self.epoch, market: market.into(), io, worker });
        Ok(())
    }

    pub(super) fn poll_access(&mut self) -> Option<LibraryDone> {
        if !self.access.as_ref().is_some_and(|active| active.worker.is_finished()) { return None; }
        let active = self.access.take()?;
        let (result, profile) = active.worker.join().unwrap_or((Err(LibraryError::Expired), None));
        let account = result.as_ref().ok().and_then(|value| value["account"].as_str()).map(str::to_owned);
        Some(LibraryDone { id: active.id, epoch: active.epoch, market: active.market, result, profile, account })
    }

    #[cfg(test)]
    fn spawn_with<F>(&mut self, id: &str, market: &str, compute: F) -> Result<(), LibraryError>
    where
        F: FnOnce(Library) -> (Library, Result<Value, LibraryError>) + Send + 'static,
    {
        self.spawn_with_io(id, market, move |library, _| {
            let (library, result) = compute(library);
            (library, result, None)
        })
    }

    fn spawn_with_io<F>(&mut self, id: &str, market: &str, compute: F) -> Result<(), LibraryError>
    where
        F: FnOnce(Library, &IoGate) -> LibraryResult + Send + 'static,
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
        let io = Arc::new(IoGate::default());
        let worker_io = io.clone();
        let worker = thread::Builder::new()
            .name("nexus-library".into())
            .spawn(move || {
                let Ok(library) = receive.recv() else {
                    return (Library::default(), Err(LibraryError::Expired), None);
                };
                compute(library, &worker_io)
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
            io,
            worker,
        });
        Ok(())
    }

    pub(super) fn poll(&mut self) -> Option<LibraryDone> {
        if !self.active.as_ref().is_some_and(|active| active.worker.is_finished()) {
            return None;
        }
        let active = self.active.take()?;
        let (mut library, result, profile) = active
            .worker
            .join()
            .unwrap_or_else(|_| (Library::default(), Err(LibraryError::Expired), None));
        let account = library.current_account().map(str::to_owned);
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
            profile,
            account,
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
        let _ = self.abandon_replies();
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
    fn pending_store_access_does_not_block_library_and_is_cancelled_once_on_close() {
        let mut jobs = LibraryJobs::new(Library::default());
        let (entered, entered_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let (stopped, stopped_rx) = mpsc::channel();
        jobs.spawn_access("store-read", "CZ", move |io| {
            entered.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            stopped.send(io.cancelled()).unwrap();
            (io.check().map(|()| Value::Null), None)
        }).unwrap();
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(jobs.poll_access().is_none());
        assert_eq!(jobs.start_access(Path::new("/unused"), "CZ", vec![], "second").unwrap_err().0, "PROFILE_BUSY");
        jobs.spawn_with("other-page", "CZ", |library| (library, Ok(Value::Null))).unwrap();
        assert_eq!(wait_library(&mut jobs).unwrap().id, "other-page");
        let replies: Vec<_> = jobs.abandon_replies().collect();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0]["id"], "store-read");
        assert_eq!(replies[0]["error"]["code"], "SHUTTING_DOWN");
        assert!(jobs.abandon_replies().next().is_none());
        release.send(()).unwrap();
        assert!(stopped_rx.recv_timeout(Duration::from_secs(2)).unwrap());
    }

    #[test]
    fn delayed_scope_refuses_replaced_store_and_changed_region() {
        use std::{fs, os::unix::fs::DirBuilderExt};
        let slot = tempfile::Builder::new().prefix("library-profile-scope-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = slot.path().join("service");
        let store = profile.join("portable-sdk/sdk/state/xodus/credential-profiles/native-test-profile");
        let initialize = || {
            fs::DirBuilder::new().recursive(true).mode(0o700).create(store.join("ciphertext")).unwrap();
            for name in ["profile.marker", "identity.key", "store.lock"] {
                use std::os::unix::fs::OpenOptionsExt;
                fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(store.join(name)).unwrap();
            }
        };
        initialize();
        crate::core_market::save(&profile, "neutral", "CZ").unwrap();
        let scope = ProfileScope::capture(&profile).unwrap();
        assert!(scope.market_current(&profile, "CZ"));
        crate::core_market::save(&profile, "CZ", "US").unwrap();
        assert!(!scope.market_current(&profile, "CZ"));
        assert!(scope.market_current(&profile, "US"));
        let account = store.join("ciphertext").join(account_record_name());
        let write = |path: &Path| {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).unwrap().write_all(b"ciphertext fixture").unwrap();
        };
        write(&account);
        let new_scope = ProfileScope::capture(&profile).unwrap();
        assert!(new_scope.committed_account());
        let stamp = scope.stamp_account().unwrap();
        assert!(scope.account_current(&stamp));
        let new_account = account.with_file_name("next-record");
        write(&new_account);
        fs::rename(new_account, &account).unwrap();
        assert!(!scope.account_current(&stamp), "A same-name reauthentication must still change the encrypted account record");
        assert!(!new_scope.market_current(&profile, "US"));
        fs::rename(&store, store.with_file_name("prior-fixture-store")).unwrap();
        initialize();
        assert!(!scope.market_current(&profile, "US"));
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
        jobs.start(&profile, "CZ", &args, "library").unwrap();
        let error = wait_library(&mut jobs).unwrap().result.unwrap_err();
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
