//! Coordinate browser and signer settlement without conflating transport
//! completion with verified account sign-in.
#![allow(dead_code)] // Not exposed through Core until the browser adapter is ready.

use std::collections::BTreeMap;
use std::io;

use serde_json::Value;
use url::Url;

use crate::core_auth_protocol::{Frame, Session};
use crate::core_signer::{Progress, Signer};

pub(crate) trait AuthView {
    fn open(&mut self, id: u64, url: Url, headers: BTreeMap<String, String>) -> io::Result<()>;
    fn context(&mut self, id: u64, context: String) -> io::Result<()>;
    fn close_leg(&mut self, id: u64) -> io::Result<()>;
    fn poll_reply(&mut self, signer: &Session) -> io::Result<Option<Value>>;
    /// Stop accepting page data and reap this attempt's browser. On failure the
    /// implementation must still dispose of its own browser before returning.
    fn dispose(&mut self) -> io::Result<()>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Settlement {
    Cancelled,
    Failed(Failure),
    TransportComplete,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Failure { BrowserOpen, BrowserProtocol, BackendProtocol, BackendExit, Cleanup }

pub(crate) struct Attempt<V: AuthView> {
    signer: Signer,
    view: Option<V>,
    stop: Option<Settlement>,
    settled: Option<Settlement>,
}

impl<V: AuthView> Attempt<V> {
    pub(crate) fn new(signer: Signer, view: V) -> Self {
        Self { signer, view: Some(view), stop: None, settled: None }
    }

    pub(crate) fn cancel(&mut self) { self.stop(Settlement::Cancelled); }

    /// Call on the attempt's worker after browser disposal and signer OS exit.
    /// A transport success alone says nothing about Store licensing.
    pub(crate) fn first_library_page(&self, market: &str, library: &mut crate::core_library::Library) -> Result<Value, crate::core_library::Error> {
        library.clear();
        if self.settled != Some(Settlement::TransportComplete) {
            return Err(crate::core_library::Error::Verify(crate::core_entitlements::VerifyError::Unavailable));
        }
        self.signer.first_library_page(market, library)
    }

    pub(crate) fn player_status(&self,expected:&crate::core_logout::Roles,cancel:&std::sync::atomic::AtomicBool)->io::Result<Value> {
        if self.settled!=Some(Settlement::TransportComplete) {
            return Err(crate::core::invalid("The Xbox player sign-in did not complete."));
        }
        self.signer.player_status(expected,cancel)
    }

    #[cfg(test)]
    pub(crate) fn view(&self) -> Option<&V> { self.view.as_ref() }

    #[cfg(test)]
    pub(crate) fn reap_disposable_test_signer(&mut self) -> io::Result<()> {
        self.signer.reap_disposable_test_child()
    }

    fn dispose_view(&mut self) -> io::Result<()> {
        self.view.take().map_or(Ok(()), |mut view| view.dispose())
    }

    fn stop(&mut self, reason: Settlement) {
        if self.settled.is_some() || self.stop.is_some() { return; }
        self.stop = Some(reason);
        // Retire the view regardless of whether the signer pipe is still open.
        let cancelled = self.signer.cancel();
        let disposed = self.dispose_view();
        if (cancelled.is_err() || disposed.is_err()) && reason==Settlement::Cancelled {
            self.stop = Some(Settlement::Failed(Failure::Cleanup));
        }
    }

    pub(crate) fn poll(&mut self) -> Option<Settlement> {
        if let Some(settled) = self.settled { return Some(settled); }
        match self.signer.poll() {
            Ok(Progress::Exited { complete }) => {
                let disposed = self.dispose_view();
                let result = self.stop.unwrap_or_else(|| if disposed.is_err(){ Settlement::Failed(Failure::Cleanup) }
                    else if complete {Settlement::TransportComplete} else {Settlement::Failed(Failure::BackendExit)});
                self.settled = Some(result);
                return Some(result);
            }
            Err(_) => self.stop(Settlement::Failed(Failure::BackendProtocol)),
            Ok(Progress::Browser(frame)) => {
                if let Some(view) = self.view.as_mut() {
                    let failure = if matches!(frame,Frame::Open{..}){Failure::BrowserOpen}else{Failure::BrowserProtocol};
                    let result = match frame {
                        Frame::Ready => Ok(()),
                        Frame::Open { session, url, headers } => view.open(session, url, headers),
                        Frame::Context { session, context } => view.context(session, context),
                        Frame::Close { session } => view.close_leg(session),
                    };
                    if result.is_err() { self.stop(Settlement::Failed(failure)); }
                }
            }
            Ok(Progress::Pending) => {
                // Signer frames have priority, so a queued close or replacement
                // leg can retire stale browser replies before forwarding them.
                if let Some(view) = self.view.as_mut() {
                    match view.poll_reply(&self.signer.session) {
                        Err(_) => self.stop(Settlement::Failed(Failure::BrowserProtocol)),
                        Ok(Some(reply)) if self.signer.forward(&reply).is_err() => self.stop(Settlement::Failed(Failure::BackendProtocol)),
                        _ => (),
                    }
                }
            }
        }
        None
    }
}

impl<V: AuthView> Drop for Attempt<V> {
    fn drop(&mut self) { self.cancel(); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::File, path::PathBuf, process::Command, time::{Duration, Instant}};
    use crate::core_browser_pipe::BrowserPipe;
    use serde_json::json;

    struct BlankView {
        scratch: PathBuf,
        display: String,
        bus: String,
        opened: PathBuf,
        closed: PathBuf,
        pipe: Option<BrowserPipe>,
    }

    impl AuthView for BlankView {
        fn open(&mut self, id: u64, url: Url, _headers: BTreeMap<String, String>) -> io::Result<()> {
            assert_eq!(id, 1);
            assert_eq!(url.host_str(), Some("login.live.com"));
            let mut pipe = BrowserPipe::spawn(&self.scratch, &[("DISPLAY", &self.display), ("DBUS_SESSION_BUS_ADDRESS", &self.bus)])?;
            let targets = pipe.startup_call("Target.getTargets", json!({}))?;
            assert!(targets["targetInfos"].as_array().unwrap().iter().any(|target| target["type"] == "page" && target["url"] == "about:blank"));
            self.pipe = Some(pipe);
            File::create(&self.opened)?;
            Ok(())
        }
        fn context(&mut self, _: u64, _: String) -> io::Result<()> { panic!("Unexpected context") }
        fn close_leg(&mut self, _: u64) -> io::Result<()> { panic!("Unexpected signer close") }
        fn poll_reply(&mut self, _: &Session) -> io::Result<Option<Value>> { Ok(None) }
        fn dispose(&mut self) -> io::Result<()> {
            if let Some(mut pipe) = self.pipe.take() {
                pipe.close()?;
                File::create(&self.closed)?;
            }
            Ok(())
        }
    }

    #[test]
    #[ignore = "requires private Xvfb and fresh browser and scratch directories"]
    fn cancelling_reaps_blank_chrome_and_waits_for_fixture_signer() {
        let scratch = PathBuf::from(std::env::var_os("NEXUS_PRIVATE_BROWSER_TEST_ROOT").unwrap());
        let markers = PathBuf::from(std::env::var_os("NEXUS_AUTH_ATTEMPT_TEST_ROOT").unwrap());
        let opened = markers.join("browser-opened");
        let closed = markers.join("browser-closed");
        let cancelled = markers.join("signer-cancelled");
        let release = markers.join("signer-release");
        let mut command = Command::new("/bin/sh");
        command.env_clear().args(["-c",r#"
            printf '%s\n' 'NEXUS_AUTH_V1 {"type":"ready","version":1}'
            IFS= read -r line && [ "$line" = '{"type":"hello","version":1}' ] || exit 1
            printf '%s\n' 'NEXUS_AUTH_V1 {"type":"open","session":1,"url":"https://login.live.com/","headers":{}}'
            IFS= read -r line && [ "$line" = '{"session":1,"type":"closed"}' ] || exit 2
            : > "$1"
            for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
                [ -f "$2" ] && exit 0
                /usr/bin/sleep 0.1
            done
            exit 3
        "#,"fixture"]).arg(&cancelled).arg(&release);
        let signer = Signer::test_child(&mut command).unwrap();
        let view = BlankView { scratch, display:std::env::var("DISPLAY").unwrap(), bus:std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
            opened:opened.clone(), closed:closed.clone(), pipe:None };
        let mut attempt = Attempt::new(signer, view);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !opened.exists() {
            assert_eq!(attempt.poll(),None);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        attempt.cancel();
        assert!(closed.exists(), "Chrome must be reaped before settlement");
        while !cancelled.exists() {
            assert_eq!(attempt.poll(),None);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(attempt.poll(),None,"The signer is deliberately still running");
        File::create(release).unwrap();
        loop {
            if let Some(result) = attempt.poll() { assert_eq!(result,Settlement::Cancelled); break; }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(attempt.poll(),Some(Settlement::Cancelled));
        println!("PASS: typed signer open launched real blank Chrome; cancellation reaped Chrome, delivered the scoped close, and settled only after the fixture signer exited.");
    }
}
