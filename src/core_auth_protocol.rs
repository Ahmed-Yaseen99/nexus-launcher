//! Typed, bounded bridge protocol for the pinned native Xodus signer.
//! Browser integration is separate. Never format a frame for logs or UI.
#![allow(dead_code)] // The Rust browser transport will consume this module.

use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};

use serde_json::{json, Value};
use url::Url;

const PREFIX: &[u8] = b"NEXUS_AUTH_V1 ";
const FRAME_LIMIT: usize = 128 * 1024;
const OUTPUT_LIMIT: usize = 2 * 1024 * 1024;
const MAX_SESSIONS: u32 = 32;
const SAFE_HOSTS: [&str; 6] = ["login.live.com", "account.live.com", "login.microsoftonline.com", "login.microsoft.com", "account.microsoft.com", "sisu.xboxlive.com"];
const SAFE_HEADERS: [&str; 9] = ["cxh-capabilities", "cxh-correlationid", "cxh-msabinaryversion", "cxh-identityclientbinaryversion", "cxh-osversioninfo", "cxh-platform", "cxh-protocol", "cxh-source", "hostapp"];

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid Xodus sign-in protocol")
}

// Deliberately not Debug: URLs, headers and context can contain private sign-in data.
pub enum Frame {
    Ready,
    Open { session: u64, url: Url, headers: BTreeMap<String, String> },
    Context { session: u64, context: String },
    Close { session: u64 },
}

pub(crate) fn trusted_url(raw: &str) -> Option<Url> {
    if raw.len() > 32_768 || raw.chars().any(char::is_control) || raw.contains('\\') { return None; }
    let authority = raw.strip_prefix("https://")?.split(['/', '?', '#']).next()?;
    if !SAFE_HOSTS.iter().any(|host| authority.eq_ignore_ascii_case(host)) { return None; }
    let url = Url::parse(raw).ok()?;
    if url.scheme() != "https" || url.port().is_some() || !url.username().is_empty() || url.password().is_some()
        || !url.host_str().is_some_and(|host| SAFE_HOSTS.contains(&host)) { return None; }
    Some(url)
}

fn parse(line: &[u8]) -> io::Result<Option<Frame>> {
    let Some(payload) = line.strip_prefix(PREFIX) else { return Ok(None); };
    let data: Value = serde_json::from_slice(payload).map_err(|_| invalid())?;
    let kind = data.get("type").and_then(Value::as_str).ok_or_else(invalid)?;
    if kind == "ready" {
        return if data.get("version").and_then(Value::as_u64) == Some(1) { Ok(Some(Frame::Ready)) } else { Err(invalid()) };
    }
    let session = data.get("session").and_then(Value::as_u64).filter(|&n| (1..=(1 << 53) - 1).contains(&n)).ok_or_else(invalid)?;
    let frame = match kind {
        "open" => {
            let url = data.get("url").and_then(Value::as_str).and_then(trusted_url).ok_or_else(invalid)?;
            let entries = data.get("headers").and_then(Value::as_object).filter(|items| items.len() <= SAFE_HEADERS.len()).ok_or_else(invalid)?;
            let mut headers = BTreeMap::new();
            for (name, value) in entries {
                let name = name.to_ascii_lowercase();
                let value = value.as_str().filter(|value| value.len() <= 4096 && value.bytes().all(|b| (0x20..=0x7e).contains(&b))).ok_or_else(invalid)?;
                if !SAFE_HEADERS.contains(&name.as_str()) || headers.insert(name, value.to_owned()).is_some() { return Err(invalid()); }
            }
            Frame::Open { session, url, headers }
        }
        "context" => {
            let context = data.get("context").and_then(Value::as_str).filter(|value| value.len() <= 4096).ok_or_else(invalid)?.to_owned();
            Frame::Context { session, context }
        }
        "close" => Frame::Close { session },
        _ => return Err(invalid()),
    };
    Ok(Some(frame))
}

/// Reads one protocol frame, ignoring non-protocol diagnostic lines. Bounds
/// apply before allocation, even to diagnostics with no line terminator.
#[derive(Default)]
pub struct Reader { total: usize, line: Vec<u8> }
impl Reader {
    pub fn next(&mut self, source: &mut impl BufRead) -> io::Result<Option<Frame>> {
        loop {
            let chunk = source.fill_buf()?;
            if chunk.is_empty() {
                return if self.line.is_empty() { Ok(None) } else { Err(invalid()) };
            }
            let newline = chunk.iter().position(|&b| b == b'\n');
            let take = newline.map_or(chunk.len(), |index| index + 1);
            self.total += take;
            if self.total > OUTPUT_LIMIT || self.line.len() + take > FRAME_LIMIT { return Err(invalid()); }
            self.line.extend_from_slice(&chunk[..newline.unwrap_or(take)]);
            source.consume(take);
            if newline.is_some() {
                let parsed = parse(self.line.strip_suffix(b"\r").unwrap_or(&self.line));
                self.line.clear();
                if let Some(frame) = parsed? { return Ok(Some(frame)); }
            }
        }
    }
}

#[derive(Default)]
pub struct Session {
    ready: bool,
    active: Option<u64>,
    latest: u64,
    opened: u32,
    cancelled: bool,
    failed: bool,
}
impl Session {
    /// Return a required signer reply for Ready. Open/Context/Close are consumed
    /// by the browser only after this ordering check succeeds.
    pub fn receive(&mut self, frame: &Frame) -> io::Result<Option<Value>> {
        if self.failed || self.cancelled { return Err(invalid()); }
        let answer = match frame {
            Frame::Ready if !self.ready => { self.ready = true; Some(json!({"type":"hello","version":1})) }
            Frame::Open { session, .. } if self.ready && self.active.is_none() && *session > self.latest && self.opened < MAX_SESSIONS => {
                self.latest = *session;
                self.active = Some(*session);
                self.opened += 1;
                None
            }
            Frame::Context { session, .. } if self.active == Some(*session) => None,
            Frame::Close { session } if self.active == Some(*session) => { self.active = None; None }
            _ => { self.failed = true; return Err(invalid()); }
        };
        Ok(answer)
    }

    pub fn ipc(&self, session: u64, payload: &str) -> io::Result<Value> {
        if self.failed || self.cancelled || self.active != Some(session) || payload.len() > FRAME_LIMIT / 2 { return Err(invalid()); }
        Ok(json!({"type":"ipc","session":session,"payload":payload}))
    }

    /// Distinguish cancellation from success forever. Caller must also close
    /// stdin as appropriate and wait for the actual signer process to settle.
    pub fn cancel(&mut self) -> Option<Value> {
        if self.cancelled { return None; }
        self.cancelled = true;
        self.active.map(|session| json!({"type":"closed","session":session}))
    }

    /// Only a first necessary condition. The caller must also verify that the
    /// currently owned encrypted profile reports the intended stored account.
    pub fn completed(&self, signer_exited_successfully: bool) -> bool {
        signer_exited_successfully && self.opened > 0 && self.active.is_none() && !self.cancelled && !self.failed
    }
}

pub fn send(destination: &mut impl Write, command: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(command).map_err(|_| invalid())?;
    if bytes.len() >= FRAME_LIMIT { return Err(invalid()); }
    destination.write_all(&bytes)?;
    destination.write_all(b"\n")?;
    destination.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor};

    fn open(session: u64) -> Frame {
        Frame::Open { session, url: trusted_url("https://login.live.com/example").unwrap(), headers: BTreeMap::new() }
    }

    #[test]
    fn rejects_origins_and_non_auth_headers() {
        for url in ["http://login.live.com", "https://login.live.com.evil.invalid", "https://user@login.live.com", "https://login.live.com:443", "https://login.live.com\\@other.invalid"] {
            assert!(trusted_url(url).is_none());
        }
        let line = |headers: Value| format!("NEXUS_AUTH_V1 {}", json!({"type":"open","session":1,"url":"https://login.live.com/","headers":headers}));
        for bad in [json!({"Authorization":"no"}), json!({"cxh-source":"one\ntwo"}), json!({"hostapp":"a","HostApp":"b"})] {
            assert!(parse(line(bad).as_bytes()).is_err());
        }
        assert!(matches!(parse(line(json!({"HostApp":"valid"})).as_bytes()), Ok(Some(Frame::Open { .. }))));
    }

    #[test]
    fn requires_close_and_real_os_exit_and_rejects_replay() {
        let mut state = Session::default();
        assert_eq!(state.receive(&Frame::Ready).unwrap(), Some(json!({"type":"hello","version":1})));
        assert!(!state.completed(true));
        state.receive(&open(10)).unwrap();
        assert!(!state.completed(true));
        assert!(state.ipc(8, "test").is_err());
        assert!(state.ipc(10, "test").is_ok());
        state.receive(&Frame::Close { session: 10 }).unwrap();
        assert!(!state.completed(false));
        assert!(state.completed(true));
        assert!(state.receive(&open(10)).is_err());
        assert!(!state.completed(true));
    }

    #[test]
    fn cancel_is_one_shot_and_cannot_report_success() {
        let mut state = Session::default();
        state.receive(&Frame::Ready).unwrap();
        state.receive(&open(1)).unwrap();
        assert_eq!(state.cancel(), Some(json!({"type":"closed","session":1})));
        assert!(state.cancel().is_none());
        assert!(state.receive(&Frame::Close { session: 1 }).is_err());
        assert!(state.ipc(1, "test").is_err());
        assert!(!state.completed(true));
    }

    #[test]
    fn bounded_fragmented_input_truncation_and_diagnostics() {
        let mut reader = Reader::default();
        let mut source = BufReader::with_capacity(3, Cursor::new(b"private diagnostic\nNEXUS_AUTH_V1 {\"type\":\"ready\",\"version\":1}\r\n"));
        assert!(matches!(reader.next(&mut source), Ok(Some(Frame::Ready))));
        assert!(matches!(reader.next(&mut source), Ok(None)));
        assert!(Reader::default().next(&mut Cursor::new(b"NEXUS_AUTH_V1 {" as &[u8])).is_err());
        assert!(Reader::default().next(&mut Cursor::new(vec![b'x'; FRAME_LIMIT + 1])).is_err());
        let mut output = Vec::new();
        send(&mut output, &json!({"type":"hello","version":1})).unwrap();
        assert!(output.ends_with(b"\n"));
    }
}
