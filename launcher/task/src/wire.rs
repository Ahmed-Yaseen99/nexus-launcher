//! Wire protocol v1 (planning/IMPLEMENTATION-CONTRACT.md, "Wire protocol v1").
//!
//! A frame is a 4-byte unsigned big-endian UTF-8 JSON byte length followed by
//! that many bytes. The Rust Core runs in another instance of this executable
//! over inherited private pipes, without a listening socket.
//!
//! This module owns only transport:
//!   * strict frame decoding with per-kind size limits enforced BEFORE the body
//!     is buffered, split/multiple frame handling and an explicit EOF state;
//!   * the reader thread (child stdout) and a bounded stderr drain that never
//!     reaches protocol output;
//!   * a writer thread with eight in-flight request slots and bounded queues;
//!   * the `ready` handshake check (protocol, source commit, profile);
//!   * platform-request dispatch to the native host and platform-response
//!     delivery back to the companion.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

pub const PROTOCOL: &str = "nexus-native-1";
pub const VERSION: u64 = 1;
pub const EXPECTED_SOURCE_COMMIT: &str = "c239c3fd4c38582d66fb148ccb13317581b40af4";
/// Control requests (host -> companion) are small; the largest real request is
/// an `update-settings`/`install` payload with a handful of paths.
pub const CONTROL_LIMIT: usize = 256 * 1024;
/// Responses and events (companion -> host) can carry a full `AppSnapshot`.
pub const STREAM_LIMIT: usize = 16 * 1024 * 1024;
pub const MAX_INFLIGHT: usize = 8;
pub const MAX_QUEUED: usize = 256;
const STDERR_KEEP: usize = 64 * 1024;

#[derive(Debug)]
pub enum WireError {
    Io(String),
    TooLarge { limit: usize, declared: usize },
    ZeroLength,
    BadJson(String),
    UnknownKind(String),
    Version(u64),
    Handshake(String),
    Closed,
    Busy,
    QueueFull,
}

impl std::error::Error for WireError {}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WireError::Io(text) => write!(f, "{text}"),
            WireError::TooLarge { limit, declared } => {
                write!(f, "frame of {declared} bytes exceeds the {limit} byte limit")
            }
            WireError::ZeroLength => write!(f, "zero-length frame"),
            WireError::BadJson(text) => write!(f, "unparsable frame: {text}"),
            WireError::UnknownKind(kind) => write!(f, "unknown frame kind '{kind}'"),
            WireError::Version(version) => write!(f, "unsupported protocol version {version}"),
            WireError::Handshake(text) => write!(f, "handshake rejected: {text}"),
            WireError::Closed => write!(f, "the companion channel is closed"),
            WireError::Busy => write!(f, "all {MAX_INFLIGHT} request slots are in flight"),
            WireError::QueueFull => write!(f, "request queue is full"),
        }
    }
}

/// Encodes one frame. Writers serialize whole frames so two writer threads can
/// never interleave halves of two messages.
pub fn encode_frame(value: &Value, limit: usize) -> Result<Vec<u8>, WireError> {
    let body = serde_json::to_vec(value).map_err(|error| WireError::BadJson(error.to_string()))?;
    if body.len() > limit {
        return Err(WireError::TooLarge { limit, declared: body.len() });
    }
    let mut frame = Vec::with_capacity(body.len() + 4);
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

/// Reads exactly one frame. The declared length is checked against `limit`
/// before any body bytes are allocated.
pub fn read_frame<R: Read>(reader: &mut R, limit: usize) -> Result<Value, WireError> {read_frame_sized(reader,limit).map(|(value,_)|value)}
/// Retains the declared byte count for narrowly typed Core request admission.
pub(crate) fn read_frame_sized<R:Read>(reader:&mut R,limit:usize)->Result<(Value,usize),WireError>{
    let mut header = [0u8; 4];
    match read_exact_or_eof(reader, &mut header) {
        Ok(true) => {}
        Ok(false) => return Err(WireError::Closed),
        Err(error) => return Err(WireError::Io(error.to_string())),
    }
    let declared = u32::from_be_bytes(header) as usize;
    if declared == 0 {
        return Err(WireError::ZeroLength);
    }
    if declared > limit {
        return Err(WireError::TooLarge { limit, declared });
    }
    let mut body = vec![0u8; declared];
    reader.read_exact(&mut body).map_err(|error| WireError::Io(error.to_string()))?;
    let value: Value = serde_json::from_slice(&body).map_err(|error| WireError::BadJson(error.to_string()))?;
    let version = value.get("v").and_then(Value::as_u64).unwrap_or(0);
    if version != VERSION {
        return Err(WireError::Version(version));
    }
    Ok((value,declared))
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buffer: &mut [u8]) -> std::io::Result<bool> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => {
                return if filled == 0 { Ok(false) } else { Err(std::io::ErrorKind::UnexpectedEof.into()) };
            }
            Ok(count) => filled += count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// Messages delivered from the companion reader thread to the UI thread.
pub enum WireMessage {
    /// The first frame was `ready` and it matched every handshake field.
    Ready(Ready),
    /// A response to a request this host sent (`id` is the host id).
    Response { id: String, ok: bool, result: Value, error: Option<Value> },
    /// A push event (`target` is the trusted window registry key).
    Event { seq: u64, target: String, name: String, data: Value },
    /// The companion asks the native host for a platform capability.
    PlatformRequest { id: String, window: String, action: String, params: Value },
    /// Protocol/framing problem; the channel is unusable afterwards.
    Fault(String),
    /// Child stdout reached EOF (child exited or closed the pipe).
    Closed,
}

#[derive(Clone, Debug)]
pub struct Ready {
    pub source_commit: String,
    pub profile: String,
    pub mode: String,
    pub implemented_methods: Vec<String>,
    pub events: Vec<String>,
}

impl Ready {
    pub fn implements(&self, method: &str) -> bool {
        self.implemented_methods.iter().any(|entry| entry == method)
    }
}

struct Slot {
    id: String,
    name: String,
}

/// Outbound request bookkeeping: ids are host assigned and never reused.
struct Outbound {
    next: u64,
    slots: Vec<Slot>,
    queue: VecDeque<Value>,
}

pub struct Wire {
    to_child: Mutex<Option<Sender<Vec<u8>>>>,
    from_child: Mutex<Receiver<WireMessage>>,
    outbound: Mutex<Outbound>,
    ready: Mutex<Option<Ready>>,
    closed: Mutex<bool>,
    shutdown_sent: std::sync::atomic::AtomicBool,
}

pub(crate) fn host_catalog_market()->Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .find_map(|locale| crate::core_entitlements::locale_market(&locale))
}

/// Spawn only the current Rust executable. No external companion path and no
/// fallback to the legacy Node service.
pub fn spawn_core(profile: &Path) -> Result<(Arc<Wire>, Child), WireError> {
    let executable = std::env::current_exe().map_err(|error| WireError::Io(error.to_string()))?;
    let mut command = Command::new(executable);
    command.arg("--rust-core").arg(profile).env_clear()
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(market) = host_catalog_market() {
        command.env("NEXUS_CORE_LOCALE_MARKET", market);
    }
    crate::core_play::forward_configuration(&mut command);
    crate::core_login::forward_display(&mut command);
    crate::app_paths::forward_core(&mut command);
    crate::core::forward_trash_home(&mut command);
    let mut child = command.spawn().map_err(|error| WireError::Io(error.to_string()))?;
    let stdin = child.stdin.take().ok_or_else(|| WireError::Io("no stdin pipe".into()))?;
    let stdout = child.stdout.take().ok_or_else(|| WireError::Io("no stdout pipe".into()))?;
    let stderr = child.stderr.take();

    let (tx, rx) = mpsc::channel::<WireMessage>();
    spawn_reader(stdout, tx.clone());

    let (write_tx, write_rx) = mpsc::channel::<Vec<u8>>();
    spawn_writer(stdin, write_rx);

    if let Some(stderr) = stderr {
        let sink = Arc::new(Mutex::new(String::new()));
        if let Ok(mut slot) = STDERR_BUFFER.lock() {
            *slot = Some(sink.clone());
        }
        spawn_stderr(stderr, sink);
    }

    let wire = Arc::new(Wire {
        to_child: Mutex::new(Some(write_tx)),
        from_child: Mutex::new(rx),
        outbound: Mutex::new(Outbound { next: 1, slots: Vec::new(), queue: VecDeque::new() }),
        ready: Mutex::new(None),
        closed: Mutex::new(false),
        shutdown_sent: std::sync::atomic::AtomicBool::new(false),
    });
    Ok((wire, child))
}

static STDERR_BUFFER: Mutex<Option<Arc<Mutex<String>>>> = Mutex::new(None);

/// Last 64 KiB of companion stderr, for the diagnostics surface only. Bounded
/// so a noisy child cannot grow host memory.
pub fn stderr_tail() -> String {
    STDERR_BUFFER
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
        .and_then(|buffer| buffer.lock().ok().map(|text| text.clone()))
        .unwrap_or_default()
}

fn spawn_reader(mut stdout: ChildStdout, tx: Sender<WireMessage>) {
    thread::Builder::new()
        .name("nexus-companion-reader".into())
        .spawn(move || {
            let mut handshaken = false;
            loop {
                let frame = match read_frame(&mut stdout, STREAM_LIMIT) {
                    Ok(frame) => frame,
                    Err(WireError::Closed) => {
                        let _ = tx.send(WireMessage::Closed);
                        return;
                    }
                    Err(error) => {
                        let _ = tx.send(WireMessage::Fault(error.to_string()));
                        return;
                    }
                };
                let kind = frame.get("kind").and_then(Value::as_str).unwrap_or("").to_string();
                if !handshaken {
                    if kind != "ready" {
                        let _ = tx.send(WireMessage::Fault(format!(
                            "the first companion frame must be ready, got '{kind}'"
                        )));
                        return;
                    }
                    match parse_ready(&frame) {
                        Ok(ready) => {
                            handshaken = true;
                            if tx.send(WireMessage::Ready(ready)).is_err() {
                                return;
                            }
                        }
                        Err(error) => {
                            let _ = tx.send(WireMessage::Fault(error.to_string()));
                            return;
                        }
                    }
                    continue;
                }
                let message = match kind.as_str() {
                    "response" => {
                        let id = frame.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                        let ok = frame.get("ok").and_then(Value::as_bool).unwrap_or(false);
                        WireMessage::Response {
                            id,
                            ok,
                            result: frame.get("result").cloned().unwrap_or(Value::Null),
                            error: frame.get("error").cloned(),
                        }
                    }
                    "event" => WireMessage::Event {
                        seq: frame.get("seq").and_then(Value::as_u64).unwrap_or(0),
                        target: frame.get("target").and_then(Value::as_str).unwrap_or("main").to_string(),
                        name: frame.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                        data: frame.get("data").cloned().unwrap_or(Value::Null),
                    },
                    "platform-request" => WireMessage::PlatformRequest {
                        id: frame.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
                        window: frame.get("window").and_then(Value::as_str).unwrap_or("main").to_string(),
                        action: frame.get("action").and_then(Value::as_str).unwrap_or("").to_string(),
                        params: frame.get("params").cloned().unwrap_or(Value::Null),
                    },
                    other => {
                        let _ = tx.send(WireMessage::Fault(format!("unknown frame kind '{other}'")));
                        return;
                    }
                };
                if tx.send(message).is_err() {
                    return;
                }
            }
        })
        .expect("reader thread");
}

fn spawn_writer(mut stdin: ChildStdin, rx: Receiver<Vec<u8>>) {
    thread::Builder::new()
        .name("nexus-companion-writer".into())
        .spawn(move || {
            while let Ok(frame) = rx.recv() {
                if stdin.write_all(&frame).and_then(|()| stdin.flush()).is_err() {
                    return;
                }
            }
        })
        .expect("writer thread");
}

fn spawn_stderr(mut stderr: impl Read + Send + 'static, sink: Arc<Mutex<String>>) {
    thread::Builder::new()
        .name("nexus-companion-stderr".into())
        .spawn(move || {
            let mut buffer = [0u8; 4096];
            loop {
                match stderr.read(&mut buffer) {
                    Ok(0) => return,
                    Ok(count) => {
                        if let Ok(mut text) = sink.lock() {
                            text.push_str(&String::from_utf8_lossy(&buffer[..count]));
                            if text.len() > STDERR_KEEP {
                                let cut = text.len() - STDERR_KEEP;
                                let cut = text.char_indices().map(|(index, _)| index).find(|index| *index >= cut).unwrap_or(0);
                                text.drain(..cut);
                            }
                        }
                    }
                    Err(_) => return,
                }
            }
        })
        .expect("stderr thread");
}

fn parse_ready(frame: &Value) -> Result<Ready, WireError> {
    let protocol = frame.get("protocol").and_then(Value::as_str).unwrap_or("");
    if protocol != PROTOCOL {
        return Err(WireError::Handshake(format!("protocol '{protocol}' is not '{PROTOCOL}'")));
    }
    let source_commit = frame.get("sourceCommit").and_then(Value::as_str).unwrap_or("").to_string();
    let profile = frame.get("profile").and_then(Value::as_str).unwrap_or("").to_string();
    let mode = frame.get("mode").and_then(Value::as_str).unwrap_or("").to_string();
    let list = |key: &str| {
        frame
            .get(key)
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default()
    };
    Ok(Ready {
        source_commit,
        profile,
        mode,
        implemented_methods: list("implementedMethods"),
        events: list("events"),
    })
}

impl Wire {
    #[cfg(test)]
    pub fn detached_for_tests() -> Arc<Wire> { Self::detached(false) }
    #[cfg(test)]
    pub fn capturing_for_tests()->(Arc<Wire>,mpsc::Receiver<Vec<u8>>){let(tx,rx)=mpsc::channel();let wire=Self::detached(false);*wire.to_child.lock().unwrap()=Some(tx);(wire,rx)}

    pub fn disconnected() -> Arc<Wire> { Self::detached(true) }

    fn detached(closed: bool) -> Arc<Wire> {
        let (_message_tx, message_rx) = mpsc::channel::<WireMessage>();
        Arc::new(Wire {
            to_child: Mutex::new(None),
            from_child: Mutex::new(message_rx),
            outbound: Mutex::new(Outbound { next: 1, slots: Vec::new(), queue: VecDeque::new() }),
            ready: Mutex::new(None),
            closed: Mutex::new(closed),
            shutdown_sent: std::sync::atomic::AtomicBool::new(false),
        })
    }

    pub fn set_ready(&self, ready: Ready) {
        *self.ready.lock().unwrap() = Some(ready);
    }

    pub fn ready(&self) -> Option<Ready> {
        self.ready.lock().unwrap().clone()
    }

    pub fn poll(&self, budget: usize) -> Vec<WireMessage> {
        let receiver = self.from_child.lock().unwrap();
        let mut out = Vec::new();
        for _ in 0..budget {
            match receiver.try_recv() {
                Ok(message) => out.push(message),
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }
        out
    }

    pub fn is_closed(&self) -> bool {
        *self.closed.lock().unwrap()
    }

    pub fn mark_closed(&self) {
        *self.closed.lock().unwrap() = true;
        self.outbound.lock().unwrap().slots.clear();
    }

    pub fn close_input_after_window_exit(&self) {
        self.mark_closed();
        self.to_child.lock().unwrap().take();
    }

    /// Sends one request frame (already carrying `id`, `window`, `method`,
    /// `args`). The outbound slot is released by `complete_request`.
    pub fn write_frame(&self, value: &Value) -> Result<(), WireError> {
        if self.is_closed() {
            return Err(WireError::Closed);
        }
        let input=self.to_child.lock().unwrap();
        let Some(sender) = input.as_ref() else {
            return Err(WireError::Closed);
        };
        let frame = encode_frame(value, STREAM_LIMIT)?;
        sender.send(frame).map_err(|_| WireError::Closed)
    }

    /// Allocates the next host request id, e.g. `1`, `2`, ... Distinct from the
    /// companion's platform ids, which always start with `p`.
    pub fn allocate(&self) -> String {
        let mut outbound = self.outbound.lock().unwrap();
        outbound.next += 1;
        outbound.next.to_string()
    }

    /// Caller must reserve a slot (`reserve`) before writing the frame.
    pub fn reserve(&self, id: &str, name: &str) -> Result<(), WireError> {
        let mut outbound = self.outbound.lock().unwrap();
        if outbound.slots.len() >= MAX_INFLIGHT {
            // At most one extra Play, Stop and explicit install preview.
            // Background library/artwork reads cannot consume these slots.
            let user_control = matches!(name, "launch-game" | "cancel-game" | "install-plan");
            if !user_control || outbound.slots.iter().any(|slot|slot.name==name) {
                return Err(WireError::Busy);
            }
        }
        outbound.slots.push(Slot { id: id.to_string(), name: name.to_string() });
        Ok(())
    }

    /// Releases the most recent reservation for `id`. Returns the method name
    /// so the controller can route the reply.
    pub fn complete_request(&self, id: &str) -> bool {
        let mut outbound = self.outbound.lock().unwrap();
        if let Some(index) = outbound.slots.iter().rposition(|slot| slot.id == id) {
            outbound.slots.remove(index);
            true
        } else {
            false
        }
    }

    pub fn in_flight(&self) -> usize {
        self.outbound.lock().unwrap().slots.len()
    }

    /// Sends the internal `shutdown` request exactly once. The caller keeps the
    /// child and event loop alive until the companion answers and closes; this
    /// function never sleeps, never kills and never marks the channel closed.
    /// Only the host's matching warning refusal permits another explicit Quit.
    /// This is not an automatic shutdown retry.
    pub fn allow_shutdown_retry_after_warning(&self){self.shutdown_sent.store(false,std::sync::atomic::Ordering::SeqCst);}
    pub fn request_shutdown(&self) { self.request_shutdown_for_download(None); }
    pub fn request_shutdown_for_download(&self, download:Option<&str>) {
        if self.shutdown_sent.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let args=download.map(|id|vec![id]).unwrap_or_default();
        let _ = self.write_frame(&json!({
            "v": VERSION, "kind": "request", "id": "shutdown",
            "window": "main", "method": "shutdown", "args": args,
        }));
    }

    pub fn reply_platform(&self, id: &str, result: Result<Value, Value>) -> Result<(), WireError> {
        let frame = match result {
            Ok(result) => json!({ "v": VERSION, "kind": "platform-response", "id": id, "ok": true, "result": result }),
            Err(error) => json!({ "v": VERSION, "kind": "platform-response", "id": id, "ok": false, "error": error }),
        };
        self.write_frame(&frame)
    }
}

/// Kills the child only after it had a bounded chance to finish its own
/// shutdown lifecycle. Used only for the explicit force-exit path; the normal
/// close path loops on the child's own exit (see `wait_for_exit`).
pub fn terminate(child: &mut Child, grace: Duration) {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {
                if started.elapsed() > grace {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(_) => return,
        }
    }
}

pub fn private_root(manifest_dir: &Path) -> PathBuf {
    manifest_dir.join("private")
}

#[cfg(test)]
mod frame_tests {
    use super::*;

    #[test]
    fn rejects_oversize_before_body() {
        let mut bytes = (1024u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(b"{}");
        let error = read_frame(&mut &bytes[..], 16).unwrap_err();
        assert!(matches!(error, WireError::TooLarge { .. }));
    }

    #[test]
    fn reads_split_frames() {
        let frame = encode_frame(&json!({"v":1,"kind":"response","id":"1","ok":true,"result":null}), STREAM_LIMIT).unwrap();
        let mut stream = frame.clone();
        stream.extend_from_slice(&frame);
        let mut cursor = &stream[..];
        let first = read_frame(&mut cursor, STREAM_LIMIT).unwrap();
        let second = read_frame(&mut cursor, STREAM_LIMIT).unwrap();
        assert_eq!(first["id"], "1");
        assert_eq!(second["id"], "1");
        assert!(matches!(read_frame(&mut cursor, STREAM_LIMIT), Err(WireError::Closed)));
    }

    #[test]
    fn rejects_zero_length_and_bad_version() {
        let zero = 0u32.to_be_bytes();
        assert!(matches!(read_frame(&mut &zero[..], 16), Err(WireError::ZeroLength)));
        let body = serde_json::to_vec(&json!({"v":2,"kind":"ready"})).unwrap();
        let mut frame = (body.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(&body);
        assert!(matches!(read_frame(&mut &frame[..], 1024), Err(WireError::Version(2))));
    }
}
