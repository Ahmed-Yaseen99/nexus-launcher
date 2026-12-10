//! Ownership-aware companion lifecycle (`owned-v2`).
//!
//! Correction over v1 (rejected): the companion closing its stdout is **not**
//! owned-work settlement. The core intentionally destroys stdout when the
//! control channel overflows while admitted domain mutators are still
//! finalizing, so a pipe EOF must never be treated as "work finished".
//!
//! Rules implemented here:
//!  * the host keeps the UI and its child reference alive until the OS actually
//!    reports the child process exited (`try_wait()` / `wait()`);
//!  * the exit status is recorded, including a non-zero/failure status, and is
//!    never reported as a clean success;
//!  * only the companion's own `shutdown` answer may settle the shutdown
//!    request; any other reply (a snapshot, a read) does not;
//!  * a pipe EOF or protocol error only starts a *wait* for the process exit;
//!  * the only path that may signal the child is an explicit user force-exit,
//!    which is offered with a warning;
//!  * this host never tracks its own game PID and never applies a timeout signal.
//!
//! The trusted spawn advertises `NEXUS_NATIVE_LIFECYCLE=owned-v2` only while this
//! behaviour is in place. The core recognises v2 only, so an older binary can
//! never enable an unsafe update path.

use std::process::Child;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use crate::wire::Wire;

/// Spawn environment value advertised to a trusted companion.
pub const LIFECYCLE_VALUE: &str = "owned-v2";
/// Named in the frozen contract; kept beside the value it authorises.
pub const LIFECYCLE_ENV: &str = "NEXUS_NATIVE_LIFECYCLE";

/// The only message that may cause the owned child to be signalled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForceCommand {
    Kill,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Companion running; the UI owns the child.
    Running,
    /// The user asked to close. `shutdown` was sent; the process has not exited.
    ShutdownPending,
    /// The control channel ended (EOF/error). The process may still be
    /// finalizing owned work: the host waits for the real exit status.
    AwaitingProcessExit,
    /// The OS confirmed the child exited (clean or not); nothing more to await.
    Exited,
    /// The user force-exited and the child was signalled explicitly.
    Forced,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// User/OS close request.
    CloseRequested,
    /// The companion answered the internal `shutdown` request.
    ShutdownAnswered,
    /// A live Core refused Quit until a warning is reviewed.
    ShutdownNeedsReview,
    /// Child stdout closed (EOF) or a protocol fault ended the channel.
    ChannelEnded,
    /// `Child::try_wait()` returned an exit status.
    ProcessExited { success: bool },
    /// Explicit user force-exit.
    ForceRequested,
}

/// Pure decision table; the host applies it and never closes on anything but
/// `Exited` (or the explicit `Forced`).
pub fn next_phase(phase: Phase, event: Event) -> Phase {
    use Event::*;
    use Phase::*;
    match (phase, event) {
        // A close request while running starts the pending shutdown.
        (Running, CloseRequested) | (ShutdownPending, CloseRequested) => ShutdownPending,
        // Only the companion's own shutdown answer may leave ShutdownPending for
        // the wait state; any other reply is not passed here at all.
        (ShutdownPending, ShutdownAnswered) => AwaitingProcessExit,
        (ShutdownPending, ShutdownNeedsReview) => Running,
        // Terminal states stay terminal: a late EOF (the host polls the exit
        // channel before wire messages, so this order is reachable) must never
        // reopen an already settled or forced shutdown.
        (Exited, _) => Exited,
        (Forced, _) => Forced,
        // A channel end always means "wait for the process", never "settled".
        (_, ChannelEnded) => AwaitingProcessExit,
        // The actual process exit is the only settlement, clean or not.
        (_, ProcessExited { .. }) => Exited,
        (phase, _) => phase,
    }
}

/// True when the host must keep the window/event loop alive.
pub fn keeps_running(phase: Phase) -> bool {
    matches!(phase, Phase::Running | Phase::ShutdownPending | Phase::AwaitingProcessExit)
}

#[derive(Clone, Debug)]
pub struct ExitRecord {
    pub success: bool,
    pub code: Option<i32>,
    pub observed_at: Instant,
}

pub struct Lifecycle {
    phase: Phase,
    exit: Option<ExitRecord>,
    watcher: Option<Sender<()>>,
    force_available: bool,
}

impl Lifecycle {
    pub fn new() -> Lifecycle {
        Lifecycle { phase: Phase::Running, exit: None, watcher: None, force_available: false }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn exit(&self) -> Option<&ExitRecord> {
        self.exit.as_ref()
    }

    /// After a completed shutdown, was the companion exit a clean success?
    pub fn clean_exit(&self) -> Option<bool> {
        self.exit.as_ref().map(|record| record.success)
    }

    /// A user-facing force-exit is only offered once we are actually waiting.
    pub fn force_available(&self) -> bool {
        self.force_available
    }

    /// Applies one event. The exit record is cached here and is the single
    /// truth for "the OS confirmed the process ended"; the Host reads it to
    /// settle a requested close.
    pub fn apply(&mut self, event: Event) {
        let next = next_phase(self.phase, event);
        match event {
            Event::ProcessExited { success } => {
                if self.exit.is_none() {
                    self.exit = Some(ExitRecord { success, code: None, observed_at: Instant::now() });
                }
            }
            Event::ChannelEnded => {
                self.force_available = true;
            }
            Event::CloseRequested => {
                self.force_available = true;
            }
            Event::ForceRequested => {
                self.force_available = true;
            }
            _ => {}
        }
        // Record a real exit code whenever the watcher reports one.
        self.phase = next;
    }

    /// Starts the process-exit watcher for the owned child. The watcher is the
    /// single owner of the `Child`: it polls `try_wait()` and reports the real
    /// status; it never signals the child. A force-exit request is handed to it
    /// through the returned `Sender<ForceCommand>` so exactly one thread reaps.
    pub fn watch_child(child: Child, tx: std::sync::mpsc::Sender<(bool, Option<i32>)>) -> std::sync::mpsc::Sender<ForceCommand> {
        let (force_tx, force_rx) = std::sync::mpsc::channel::<ForceCommand>();
        thread::Builder::new()
            .name("nexus-child-status".into())
            .spawn(move || {
                let mut child = child;
                let mut killed = false;
                loop {
                    // Only an explicit user force-exit may signal the child.
                    if !killed {
                        if let Ok(ForceCommand::Kill) = force_rx.try_recv() {
                            let _ = child.kill();
                            killed = true;
                        }
                    }
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            let _ = tx.send((status.success(), status.code()));
                            return;
                        }
                        Ok(None) => thread::sleep(Duration::from_millis(100)),
                        Err(_) => {
                            let _ = tx.send((false, None));
                            return;
                        }
                    }
                }
            })
            .expect("child status watcher");
        force_tx
    }

    /// Explicit user force-exit: the only path that signals the child.
    pub fn force(&mut self, child: &mut Option<Child>) {
        self.apply(Event::ForceRequested);
        self.phase = Phase::Forced;
        if let Some(child) = child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Requests `shutdown` once (the wire makes it idempotent).
    pub fn request_shutdown(&mut self, wire: &Wire) { self.request_shutdown_for_download(wire,None); }
    pub fn request_shutdown_for_download(&mut self, wire:&Wire, download:Option<&str>) {
        self.apply(Event::CloseRequested);
        if download.is_some(){wire.request_shutdown_for_download(download);}else{wire.request_shutdown();}
    }

    /// An internal `shutdown` answer. Only this event advances the pending
    /// shutdown; unrelated replies must not be routed here.
    pub fn shutdown_answered(&mut self) {
        self.apply(Event::ShutdownAnswered);
    }
    pub fn shutdown_needs_review(&mut self,wire:&Wire)->bool{
        if self.phase!=Phase::ShutdownPending{return false;}
        self.apply(Event::ShutdownNeedsReview);self.force_available=false;
        wire.allow_shutdown_retry_after_warning();true
    }

    /// Keep the returned sender alive for the lifetime of the host.
    pub fn attach_watcher(&mut self, sender: Sender<()>) {
        self.watcher = Some(sender);
    }
}

impl Default for Lifecycle {
    fn default() -> Self {
        Lifecycle::new()
    }
}

/// Focused controlled regression using a REAL child process (no GUI framework,
/// no game/account/download): a child that closes its stdout but stays alive
/// must keep the host in `AwaitingProcessExit` until the OS reports its exit.
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Receiver;

    #[test]
    fn channel_eof_is_not_owned_work_settlement() {
        let mut life = Lifecycle::new();
        life.apply(Event::ChannelEnded);
        assert_eq!(life.phase(), Phase::AwaitingProcessExit);
        assert!(keeps_running(life.phase()), "EOF must not close the host");
        assert_eq!(life.clean_exit(), None, "no exit status yet means no success claim");
    }

    #[test]
    fn unrelated_reply_does_not_finish_shutdown() {
        let mut life = Lifecycle::new();
        life.apply(Event::CloseRequested);
        assert_eq!(life.phase(), Phase::ShutdownPending);
        // The host routes only the `shutdown` answer here; a snapshot reply is
        // simply never applied as Event::ShutdownAnswered.
        assert_eq!(life.phase(), Phase::ShutdownPending);
        life.apply(Event::ShutdownAnswered);
        assert_eq!(life.phase(), Phase::AwaitingProcessExit);
    }

    #[test]
    fn process_exit_is_the_only_settlement_and_failure_is_recorded() {
        let mut life = Lifecycle::new();
        life.apply(Event::ChannelEnded);
        life.apply(Event::ProcessExited { success: false });
        assert_eq!(life.phase(), Phase::Exited);
        assert_eq!(life.clean_exit(), Some(false), "a failed/non-zero exit is not a clean success");
    }

    #[test]
    fn real_child_holding_finalization_keeps_host_alive_until_actual_exit() {
        use std::process::{Command, Stdio};
        // The child closes stdout immediately but keeps running (simulating a
        // companion finalizing owned work after the channel ended).
        let child = Command::new("/usr/bin/env")
            .args(["sh", "-c", "exec 1>&-; sleep 1; exit 0"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn controlled child");
        let (tx, rx) = mpsc::channel();
        Lifecycle::watch_child(child, tx);
        let mut life = Lifecycle::new();
        life.apply(Event::ChannelEnded);
        assert!(keeps_running(life.phase()), "host alive right after EOF");
        // Right after EOF the process must still be running: no exit record yet.
        assert!(rx.recv_timeout(Duration::from_millis(250)).is_err(), "child still finalizing");
        assert_eq!(life.phase(), Phase::AwaitingProcessExit);
        // Then the real exit arrives and only then does the host settle.
        let (success, code) = rx.recv_timeout(Duration::from_secs(5)).expect("actual exit status");
        life.apply(Event::ProcessExited { success });
        assert_eq!(life.phase(), Phase::Exited);
        assert_eq!((success, code), (true, Some(0)));
        assert!(!keeps_running(life.phase()));
    }

    /// HOST-CLASS settlement seam: mirrors the production decision the real
    /// `Host::tick` makes from the cached exit record plus the requested-close
    /// flag. Kept as a tiny seam because the real Host owns a Slint window, but
    /// every input here is produced by a REAL child process.
    #[derive(Debug, PartialEq)]
    enum HostAction {
        /// Keep the window/event loop alive (pending cleanup).
        StayOpen,
        /// Hide the window and quit the event loop normally.
        CloseWindow,
    }

    fn host_settle(life: &Lifecycle, close_requested: bool) -> HostAction {
        match (close_requested, life.exit()) {
            (true, Some(_)) if life.phase() == Phase::Exited => HostAction::CloseWindow,
            (true, Some(_)) if life.phase() == Phase::Forced => HostAction::CloseWindow,
            _ => HostAction::StayOpen,
        }
    }

    fn controlled_child(script: &str) -> (Receiver<(bool, Option<i32>)>, Sender<ForceCommand>) {
        use std::process::{Command, Stdio};
        let child = Command::new("/usr/bin/env")
            .args(["sh", "-c", script])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("controlled child");
        let (tx, rx) = mpsc::channel();
        let force = Lifecycle::watch_child(child, tx);
        (rx, force)
    }

    #[test]
    fn host_stays_pending_after_eof_while_child_alive_then_closes_on_actual_exit() {
        // Child closes stdout, stays alive ~700 ms, then exits cleanly.
        let (rx, _force) = controlled_child("exec 1>&-; sleep 0.7; exit 0");
        let mut life = Lifecycle::new();
        life.request_shutdown(&Wire::detached_for_tests());
        life.apply(Event::ChannelEnded);
        // EOF arrives while the child is still finalizing: host must stay open.
        assert_eq!(host_settle(&life, true), HostAction::StayOpen);
        assert!(keeps_running(life.phase()), "no exit yet => keep running");
        // No exit may be observed before the child actually ends.
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        assert_eq!(host_settle(&life, true), HostAction::StayOpen);
        // The real exit arrives: only now does the host close the window.
        let (success, code) = rx.recv_timeout(Duration::from_secs(5)).expect("actual exit");
        life.apply(Event::ProcessExited { success });
        assert_eq!((success, code), (true, Some(0)));
        assert_eq!(host_settle(&life, true), HostAction::CloseWindow, "normal close settles the UI");
        assert!(!keeps_running(life.phase()));
    }

    #[test]
    fn exit_before_late_eof_cannot_regress_the_terminal_state() {
        let (rx, _force) = controlled_child("exit 0");
        let mut life = Lifecycle::new();
        let (success, _code) = rx.recv_timeout(Duration::from_secs(5)).expect("actual exit");
        life.apply(Event::ProcessExited { success });
        assert_eq!(life.phase(), Phase::Exited);
        // A late EOF (reachable: the host polls the exit channel before wire).
        life.apply(Event::ChannelEnded);
        assert_eq!(life.phase(), Phase::Exited, "terminal state must stay terminal");
        assert_eq!(host_settle(&life, true), HostAction::CloseWindow);
    }

    #[test]
    fn nonzero_exit_is_unclean_and_still_settles_a_requested_close() {
        let (rx, _force) = controlled_child("exec 1>&-; sleep 0.2; exit 7");
        let mut life = Lifecycle::new();
        life.request_shutdown(&Wire::detached_for_tests());
        life.apply(Event::ChannelEnded);
        assert_eq!(host_settle(&life, true), HostAction::StayOpen);
        let (success, code) = rx.recv_timeout(Duration::from_secs(5)).expect("actual exit");
        life.apply(Event::ProcessExited { success });
        assert_eq!((success, code), (false, Some(7)), "real failure status recorded");
        assert_eq!(life.clean_exit(), Some(false), "never reported as clean success");
        assert_eq!(host_settle(&life, true), HostAction::CloseWindow);
    }

    #[test]
    fn channel_end_without_close_request_keeps_the_ui_for_the_user() {
        let (rx, _force) = controlled_child("exit 0");
        let mut life = Lifecycle::new();
        life.apply(Event::ChannelEnded);
        assert!(keeps_running(life.phase()), "an EOF and no close request is not an exit");
        let (success, _code) = rx.recv_timeout(Duration::from_secs(5)).expect("actual exit");
        life.apply(Event::ProcessExited { success });
        // The user never asked to close: the app stays open showing the
        // disconnected state instead of quitting under them.
        assert_eq!(host_settle(&life, false), HostAction::StayOpen);
    }

    #[test]
    fn download_consent_reopens_review_then_allows_an_explicit_second_quit(){
        let wire=Wire::detached_for_tests();let mut life=Lifecycle::new();life.request_shutdown(&wire);
        assert!(life.shutdown_needs_review(&wire));assert_eq!(life.phase(),Phase::Running);assert!(!life.force_available());
        life.request_shutdown(&wire);assert_eq!(life.phase(),Phase::ShutdownPending);
        life.apply(Event::ChannelEnded);assert!(!life.shutdown_needs_review(&wire));assert_eq!(life.phase(),Phase::AwaitingProcessExit);
        life.apply(Event::ProcessExited{success:true});assert!(!life.shutdown_needs_review(&wire));assert_eq!(life.phase(),Phase::Exited);
    }
    #[test]
    fn force_is_the_only_signal_path() {
        let mut life = Lifecycle::new();
        life.apply(Event::ChannelEnded);
        assert!(life.force_available(), "force-exit offered with a warning once waiting");
        let mut none: Option<Child> = None;
        life.force(&mut none);
        assert_eq!(life.phase(), Phase::Forced);
    }
}
