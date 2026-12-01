//! Production portal calls exercised on a private session bus, never the desktop.
use super::*;
use futures_util::StreamExt;
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
};
use zbus::{
    message::{Message, Type},
    zvariant::OwnedValue,
    MessageStream,
};

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(crate) enum Reply {
    Direct,
    Delayed,
    Never,
}
pub(crate) struct Portal {
    worker: thread::JoinHandle<()>,
    _daemon: Daemon,
    _slot: tempfile::TempDir,
    pub(crate) address: String,
    seen: mpsc::Receiver<()>,
    unpause: Arc<AtomicBool>,
}

async fn next_method(stream: &mut MessageStream) -> Message {
    loop {
        let msg = stream.next().await.unwrap().unwrap();
        if msg.message_type() == Type::MethodCall {
            return msg;
        }
    }
}

impl Portal {
    pub(crate) fn start(reply: Reply) -> Self {
        let slot = tempfile::Builder::new()
            .prefix("game-display-bus-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let socket = format!("--address=unix:path={}/bus", slot.path().display());
        let daemon = Command::new("/usr/bin/dbus-daemon")
            .env_clear()
            .args(["--session", "--nofork", "--print-address=1", &socket])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut daemon = Daemon(daemon);
        let mut address = String::new();
        BufReader::new(daemon.0.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        assert!(address.starts_with("unix:path="));
        let address = address.trim().to_owned();
        let server_address = address.clone();
        let (ready, ready_rx) = mpsc::channel();
        let (seen, seen_rx) = mpsc::channel();
        let unpause = Arc::new(AtomicBool::new(false));
        let released = unpause.clone();
        let worker = thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                timeout(Duration::from_secs(8),async {
                    let server=Builder::address(server_address.as_str()).unwrap().build().await.unwrap();
                    server.request_name(DESKTOP).await.unwrap();
                    let mut stream=MessageStream::from(&server);
                    ready.send(()).unwrap();
                    let inhibit=next_method(&mut stream).await;
                    let header=inhibit.header();
                    assert_eq!(header.path().unwrap().as_str(),ROOT);
                    assert_eq!(header.interface().unwrap().as_str(),INHIBIT);
                    assert_eq!(header.member().unwrap().as_str(),"Inhibit");
                    let (window,flags,options):(String,u32,HashMap<String,OwnedValue>)=inhibit.body().deserialize().unwrap();
                    assert!(window.is_empty());assert_eq!(flags,8);assert_eq!(options.len(),2);
                    assert_eq!(<&str>::try_from(&options["reason"]).unwrap(),REASON);
                    assert_eq!(<&str>::try_from(&options["handle_token"]).unwrap(),TOKEN);
                    let sender=header.sender().unwrap().as_str();
                    let key=sender.strip_prefix(':').unwrap().replace('.',"_");
                    let anticipated=format!("{ROOT}/request/{key}/{TOKEN}");
                    seen.send(()).unwrap();
                    if matches!(reply,Reply::Delayed) {
                        while !released.load(Ordering::Acquire) {tokio::time::sleep(Duration::from_millis(5)).await;}
                    }
                    let path=if matches!(reply,Reply::Never){anticipated}else{
                        // Unlike CreateMonitor, Inhibit already returns the request.
                        // Deliberately do not send any Response signal.
                        let actual=format!("{ROOT}/request/{key}/fixture_returned");
                        let object=OwnedObjectPath::try_from(actual.clone()).unwrap();
                        server.reply(&header,&object).await.unwrap();
                        actual
                    };
                    let close=next_method(&mut stream).await;
                    let closing=close.header();
                    assert_eq!(closing.interface().unwrap().as_str(),REQUEST);
                    assert_eq!(closing.member().unwrap().as_str(),"Close");
                    assert_eq!(closing.path().unwrap().as_str(),path);
                    assert_eq!(closing.sender().unwrap().as_str(),sender);
                    server.reply(&closing,&()).await.unwrap();
                    assert!(timeout(Duration::from_millis(100),next_method(&mut stream)).await.is_err(),"a display lease closes at most once");
                    eprintln!("[private-display-portal] idle-only=8 same-owner=true exact-close=true no-response-signal=true");
                }).await.unwrap();
            });
        });
        ready_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        Self {
            worker,
            _daemon: daemon,
            _slot: slot,
            address,
            seen: seen_rx,
            unpause,
        }
    }
    pub(crate) fn acquired(&self) {
        self.seen.recv_timeout(Duration::from_secs(3)).unwrap();
    }
    pub(crate) fn finish(self) {
        self.worker.join().unwrap();
    }
}

#[test]
fn game_display_closes_a_request_returned_after_release() {
    let portal = Portal::start(Reply::Delayed);
    let mut lease = GameDisplay::fixture(&portal.address);
    portal.acquired();
    lease.release();
    lease.release();
    portal.unpause.store(true, Ordering::Release);
    drop(lease);
    portal.finish();
}

#[test]
fn game_display_times_out_and_closes_only_its_predictable_request() {
    let portal = Portal::start(Reply::Never);
    let lease = GameDisplay::fixture(&portal.address);
    portal.acquired();
    drop(lease);
    portal.finish();
}
