//! One owned preparation job. Cancellation never detaches a launch task or
//! lets a newly-created SDK session escape its Core owner on shutdown.
use crate::core_play::{Runtime, Session};
use serde_json::Value;
use std::{
    io,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Arc,
    },
    thread::JoinHandle,
    time::Duration,
};

pub(crate) enum AccountEvent {
    Authorize(Sender<io::Result<()>>),
    Observed(crate::core_saved_accounts::Updated),
}

pub(crate) struct AccountSwitch(Sender<AccountEvent>);
impl AccountSwitch {
    pub(crate) fn authorize(&self, check_cancel: impl Fn() -> io::Result<()>) -> io::Result<()> {
        let closed = || io::Error::new(io::ErrorKind::Interrupted, "Game launch cancelled");
        let (tx, rx) = mpsc::channel();
        self.0
            .send(AccountEvent::Authorize(tx))
            .map_err(|_| closed())?;
        loop {
            check_cancel()?;
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(result) => return result,
                Err(RecvTimeoutError::Timeout) => (),
                Err(RecvTimeoutError::Disconnected) => return Err(closed()),
            }
        }
    }
    pub(crate) fn observed(&self, update: crate::core_saved_accounts::Updated) {
        let _ = self.0.send(AccountEvent::Observed(update));
    }
}

pub(crate) struct Preparing {
    cancel: Arc<AtomicBool>,
    job: Option<JoinHandle<io::Result<Session>>>,
    account_events: Receiver<AccountEvent>,
    prerequisite_progress: crate::core_vc_runtime::Progress,
}
impl Preparing {
    pub fn start(
        profile: &Path,
        game: Value,
        settings: Value,
        override_runtime: Option<Runtime>,
        steam: Option<crate::steam_context::Steam>,
        connectivity: Arc<crate::core_connectivity::Monitor>,
        download: Option<crate::core_install::DownloadPlay>,
        interrupted_check: Option<crate::core_game_updates::Drain>,
        confirm_battleye_install: bool,
    ) -> Self {
        let profile = profile.to_path_buf();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let (tx, account_events) = mpsc::channel();
        let prerequisite_progress = crate::core_vc_runtime::Progress::default();
        let progress = prerequisite_progress.clone();
        let job = std::thread::spawn(move || {
            // The explicit isolated runtime is the existing inert runner path.
            // Normal Play checks reachability before taking the game/profile lease.
            let network = if override_runtime.is_none() {
                connectivity.launch_network(&flag)?
            } else {
                crate::core_connectivity::LaunchNetwork::Unknown
            };
            // A cancelled comparison never waits for its Store reply. Drain
            // its own helper before this game uses the same portable account.
            drop(interrupted_check);
            Session::prepare(
                &profile,
                &game,
                &settings,
                override_runtime.as_ref(),
                steam,
                network,
                &flag,
                Some(&AccountSwitch(tx)),
                download,
                confirm_battleye_install,
                &progress,
            )
        });
        Self {
            cancel,
            job: Some(job),
            account_events,
            prerequisite_progress,
        }
    }
    pub(crate) fn prerequisite_phase(&self) -> String {
        self.prerequisite_progress.lock().map(|value|value.clone()).unwrap_or_default()
    }
    pub(crate) fn account_event(&self) -> Option<AccountEvent> {
        self.account_events.try_recv().ok()
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
    pub fn finish(mut self) -> io::Result<Session> {
        self.job
            .take()
            .ok_or_else(|| io::Error::other("Preparation already collected"))?
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("Game preparation could not finish")))
    }
    pub fn poll(&mut self) -> Option<io::Result<Session>> {
        if !self.job.as_ref().is_some_and(|j| j.is_finished()) {
            return None;
        }
        let result = self
            .job
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("Game preparation could not finish")));
        // Transfer ownership even if cancellation raced with SDK spawn. The
        // control loop must retain a session whose Stop has not completed.
        Some(result)
    }
}
impl Drop for Preparing {
    fn drop(&mut self) {
        self.cancel();
        if let Some(job) = self.job.take() {
            if let Ok(Ok(mut session)) = job.join() {
                let _ = session.stop();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_account_authorization_abandons_reply_on_cancellation() {
        let (send, receive) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let worker = std::thread::spawn(move || {
            AccountSwitch(send).authorize(|| {
                if worker_cancel.load(Ordering::Acquire) {
                    Err(io::Error::from(io::ErrorKind::Interrupted))
                } else {
                    Ok(())
                }
            })
        });
        let AccountEvent::Authorize(reply) = receive.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("missing reservation");
        };
        cancel.store(true, Ordering::Release);
        assert_eq!(
            worker.join().unwrap().unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        assert!(reply.send(Ok(())).is_err());
    }
}
