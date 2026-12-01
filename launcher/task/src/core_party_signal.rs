//! Private Xbox Party push connection. Only a Core Party owner may open this
//! transport; the UI and media host never get the socket key or WhoAmI fields.
use crate::{core_account, core_social};
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::Path,
    process::{Child, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use tungstenite::{
    client::IntoClientRequest,
    http::{header::SEC_WEBSOCKET_PROTOCOL, HeaderValue},
    protocol::WebSocketConfig,
    stream::MaybeTlsStream,
    Error, Message, WebSocket,
};

const HOST: &str = "chat.xboxlive.com";
const START_TIMEOUT: Duration = Duration::from_secs(20);
const IO_TICK: Duration = Duration::from_millis(200);
const AUTH_CAP: usize = 64 * 1024;
const MESSAGE_CAP: usize = 256 * 1024;
const MAX_SEQUENCE: u64 = 9_007_199_254_740_991;

fn bad(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn check(stop: &AtomicBool, deadline: Option<Instant>) -> io::Result<()> {
    if stop.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "Xbox Party was cancelled",
        ));
    }
    if deadline.is_some_and(|end| Instant::now() >= end) {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Xbox Party connection timed out",
        ));
    }
    Ok(())
}
fn not_ready(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}
fn bounded(value: &Value, max: usize) -> Option<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control))
}
fn party_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

// Deliberately no Debug, Serialize or IPC type for these values.
struct ChatAuth {
    xuid: String,
    key: String,
}
impl ChatAuth {
    fn parse(mut value: Value, owner: &str) -> io::Result<Self> {
        let invalid = || bad("Invalid Xbox Party credentials or account changed");
        if owner.is_empty()
            || value["schema"] != 1
            || value["kind"] != "chat-auth"
            || value["account"] != owner
        {
            return Err(invalid());
        }
        let xuid = bounded(&value["xuid"], 20)
            .filter(|s| core_social::xuid(s))
            .ok_or_else(invalid)?
            .to_owned();
        let Value::String(key) = value["authKey"].take() else {
            return Err(invalid());
        };
        if key.is_empty() || key.len() > 16 * 1024 || key.chars().any(char::is_control) {
            return Err(invalid());
        }
        Ok(Self { xuid, key })
    }

    fn request(&self) -> io::Result<tungstenite::handshake::client::Request> {
        // Only this fixed HTTPS-family endpoint gets the AuthKey. No redirect,
        // caller-supplied endpoint, query injection or raw error propagation.
        let key: String = url::form_urlencoded::byte_serialize(self.key.as_bytes()).collect();
        let target = format!(
            "wss://{HOST}/users/xuid({})/chat/connect?AuthKey={}",
            self.xuid,
            key.replace('+', "%20")
        );
        let mut request = target
            .into_client_request()
            .map_err(|_| bad("Could not form the Xbox Party handshake"))?;
        request
            .headers_mut()
            .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("chat"));
        Ok(request)
    }
}

fn read_auth_child(
    child: &mut Child,
    owner: &str,
    stop: &AtomicBool,
    deadline: Instant,
) -> io::Result<ChatAuth> {
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| bad("No private Xbox Party reply"))?;
    nix::fcntl::fcntl(
        stdout.as_raw_fd(),
        nix::fcntl::FcntlArg::F_SETFL(nix::fcntl::OFlag::O_NONBLOCK),
    )?;
    let mut raw = Vec::new();
    let mut bytes = [0; 8192];
    let mut eof = false;
    loop {
        check(stop, Some(deadline))?;
        if !eof {
            match stdout.read(&mut bytes) {
                Ok(0) => eof = true,
                Ok(n) if raw.len() + n <= AUTH_CAP => {
                    raw.extend_from_slice(&bytes[..n]);
                    continue;
                }
                Ok(_) => return Err(bad("Xbox Party authentication reply is too large")),
                Err(error) if not_ready(&error) || error.kind() == io::ErrorKind::Interrupted => (),
                Err(_) => return Err(bad("Xbox Party authentication reply could not be read")),
            }
        }
        if eof {
            if let Some(status) = child.try_wait()? {
                if !status.success() {
                    return Err(bad("Xbox Party authentication did not complete"));
                }
                let value = serde_json::from_slice(&raw)
                    .map_err(|_| bad("Invalid Xbox Party authentication reply"))?;
                return ChatAuth::parse(value, owner);
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn authenticate(profile: &Path, owner: &str, stop: &AtomicBool) -> io::Result<ChatAuth> {
    check(stop, None)?;
    let cli = core_account::cli(fs::metadata("/proc/self")?.uid())?;
    check(stop, None)?;
    let mut child = core_account::portable_command(profile, &cli)
        .args(["native-social", "chat-auth"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let result = read_auth_child(
        &mut child,
        owner,
        stop,
        Instant::now() + Duration::from_secs(47),
    );
    if result.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    result
}

// The low-level stream enforces an absolute startup deadline even when a peer
// trickles bytes. After startup a short read timeout allows the owner to poll.
pub(crate) struct OwnedIo {
    stream: TcpStream,
    stop: Arc<AtomicBool>,
    deadline: Option<Instant>,
}
impl OwnedIo {
    fn new(stream: TcpStream, stop: Arc<AtomicBool>, deadline: Instant) -> io::Result<Self> {
        stream.set_read_timeout(Some(IO_TICK))?;
        stream.set_write_timeout(Some(IO_TICK))?;
        Ok(Self {
            stream,
            stop,
            deadline: Some(deadline),
        })
    }
    fn run<T>(&self, mut action: impl FnMut(&TcpStream) -> io::Result<T>) -> io::Result<T> {
        loop {
            check(&self.stop, self.deadline)?;
            match action(&self.stream) {
                Err(e)
                    if (self.deadline.is_some() && not_ready(&e))
                        || e.kind() == io::ErrorKind::Interrupted =>
                {
                    continue
                }
                result => return result,
            }
        }
    }
}
impl Read for OwnedIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.run(|mut s| s.read(buf))
    }
}
impl Write for OwnedIo {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.run(|mut s| s.write(buf))
    }
    fn flush(&mut self) -> io::Result<()> {
        self.run(|mut s| s.flush())
    }
}

pub(crate) struct Identity {
    pub(crate) xuid: String,
    pub(crate) connection_id: String,
    pub(crate) server_nonce: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    Changed(u64),
    Kicked,
}
struct BoundParty {
    id: String,
    last_change: Option<u64>,
    kicked: bool,
}

pub(crate) struct PartySocket<S: Read + Write> {
    ws: WebSocket<S>,
    stop: Arc<AtomicBool>,
    pub(crate) identity: Identity,
    bound: Option<BoundParty>,
}

fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .read_buffer_size(16 * 1024)
        .write_buffer_size(0)
        .max_write_buffer_size(64 * 1024)
        .max_message_size(Some(MESSAGE_CAP))
        .max_frame_size(Some(MESSAGE_CAP))
}
fn control(sequence: u64, channel: Value, kind: &str) -> Message {
    Message::Text(
        json!({"clientSeqNum":sequence,"channel":channel,"messageType":kind})
            .to_string()
            .into(),
    )
}
fn receive(ws: &mut WebSocket<impl Read + Write>) -> io::Result<Option<Value>> {
    match ws.read() {
        Ok(Message::Text(frame)) => serde_json::from_str::<Value>(&frame)
            .ok()
            .filter(Value::is_object)
            .map(Some)
            .ok_or_else(|| bad("Invalid Xbox Party notification")),
        Ok(Message::Ping(_) | Message::Pong(_)) => Ok(None),
        Err(Error::Io(error)) if not_ready(&error) => Ok(None),
        Ok(Message::Binary(_) | Message::Frame(_)) => {
            Err(bad("Unsupported Xbox Party notification"))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "Xbox Party notification connection closed",
        )),
    }
}

impl<S: Read + Write> PartySocket<S> {
    fn subscribe(
        mut ws: WebSocket<S>,
        xuid: String,
        stop: Arc<AtomicBool>,
        deadline: Instant,
    ) -> io::Result<Self> {
        check(&stop, Some(deadline))?;
        let failed = || bad("Xbox Party notification handshake failed");
        ws.send(control(1, json!({"type":"System"}), "WhoAmI"))
            .map_err(|_| failed())?;
        let identity = loop {
            check(&stop, Some(deadline))?;
            let Some(value) = receive(&mut ws)? else {
                continue;
            };
            if value["channel"]["type"] == "System" && value["messageType"] == "WhoAmI" {
                let connection_id = bounded(&value["connectionId"], 512)
                    .ok_or_else(failed)?
                    .to_owned();
                let server_nonce = bounded(&value["serverNonce"], 4096)
                    .ok_or_else(failed)?
                    .to_owned();
                break Identity {
                    xuid,
                    connection_id,
                    server_nonce,
                };
            }
        };
        check(&stop, Some(deadline))?;
        ws.send(control(
            2,
            json!({"type":"Party","id":identity.xuid}),
            "JoinChannel",
        ))
        .map_err(|_| failed())?;
        check(&stop, Some(deadline))?;
        Ok(Self {
            ws,
            stop,
            identity,
            bound: None,
        })
    }

    /// A socket belongs to at most one Core-owned Party, never a replacement.
    pub(crate) fn bind_party(&mut self, id: &str, last_change: Option<u64>) -> io::Result<()> {
        check(&self.stop, None)?;
        if self.bound.is_some() || !party_id(id) || last_change.is_some_and(|n| n > MAX_SEQUENCE) {
            return Err(bad("Invalid Xbox Party notification scope"));
        }
        self.bound = Some(BoundParty {
            id: id.to_owned(),
            last_change,
            kicked: false,
        });
        Ok(())
    }

    pub(crate) fn poll(&mut self) -> io::Result<Option<Notice>> {
        check(&self.stop, None)?;
        let message = receive(&mut self.ws)?;
        check(&self.stop, None)?; // buffered network messages may arrive after revocation
        let (Some(value), Some(party)) = (message, &mut self.bound) else {
            return Ok(None);
        };
        if party.kicked
            || value["channel"]["type"] != "Party"
            || value["channel"]["id"] != self.identity.xuid
            || value["messageType"] != "Party"
        {
            return Ok(None);
        }
        let payload = &value["payload"];
        match payload["type"].as_str() {
            Some("ShoulderTap") if payload["partyId"] == party.id => {
                if let Some(n) = payload["changeNumber"].as_u64().filter(|n| {
                    *n <= MAX_SEQUENCE && party.last_change.is_none_or(|last| *n > last)
                }) {
                    party.last_change = Some(n);
                    return Ok(Some(Notice::Changed(n)));
                }
            }
            Some("Kicked")
                if payload
                    .get("partyId")
                    .is_none_or(|id| id.as_str() == Some(party.id.as_str())) =>
            {
                party.kicked = true;
                return Ok(Some(Notice::Kicked));
            }
            _ => (),
        }
        Ok(None)
    }
}

/// Blocking entry for one owned Party worker. Call the cancellation flag on
/// Store/player replacement, owner closure, or launcher shutdown. No automatic
/// reconnect, microphone or Party service write is performed here.
pub(crate) fn open(
    profile: &Path,
    owner: &str,
    stop: Arc<AtomicBool>,
) -> io::Result<PartySocket<MaybeTlsStream<OwnedIo>>> {
    let auth = authenticate(profile, owner, &stop)?;
    let deadline = Instant::now() + START_TIMEOUT;
    let addresses = (HOST, 443)
        .to_socket_addrs()
        .map_err(|_| bad("Xbox Party host is unavailable"))?;
    let mut stream = None;
    for address in addresses.take(4) {
        check(&stop, Some(deadline))?;
        let limit = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(4));
        if limit.is_zero() {
            break;
        }
        if let Ok(socket) = TcpStream::connect_timeout(&address, limit) {
            stream = Some(socket);
            break;
        }
    }
    check(&stop, Some(deadline))?;
    let owned = OwnedIo::new(
        stream.ok_or_else(|| bad("Xbox Party host is unavailable"))?,
        stop.clone(),
        deadline,
    )?;
    let (ws, response) =
        tungstenite::client_tls_with_config(auth.request()?, owned, Some(config()), None)
            .map_err(|_| bad("Xbox Party secure notification connection failed"))?;
    if response
        .headers()
        .get(SEC_WEBSOCKET_PROTOCOL)
        .and_then(|s| s.to_str().ok())
        != Some("chat")
    {
        return Err(bad("Unexpected Xbox Party notification protocol"));
    }
    let mut party = PartySocket::subscribe(ws, auth.xuid, stop, deadline)?;
    let MaybeTlsStream::Rustls(stream) = party.ws.get_mut() else {
        return Err(bad("Missing Xbox Party secure transport"));
    };
    stream.sock.deadline = None;
    Ok(party)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, process::Command};
    use tungstenite::{
        accept_hdr_with_config,
        handshake::server::{Request, Response},
    };

    fn fixture_auth(key: &str) -> Value {
        json!({"schema":1,"kind":"chat-auth","account":"fixture-player","xuid":"42","authKey":key})
    }

    #[test]
    fn party_signal_auth_is_private_bounded_and_has_one_fixed_secure_destination() {
        let secret = "fixture +&/?#= token";
        let auth = ChatAuth::parse(fixture_auth(secret), "fixture-player").unwrap();
        let request = auth.request().unwrap();
        let uri = url::Url::parse(&request.uri().to_string()).unwrap();
        assert_eq!(uri.scheme(), "wss");
        assert_eq!(uri.host_str(), Some(HOST));
        assert_eq!(uri.path(), "/users/xuid(42)/chat/connect");
        let mut pairs = uri.query_pairs();
        let (name, value) = pairs.next().unwrap();
        assert_eq!(name, "AuthKey");
        assert_eq!(value, secret);
        assert!(pairs.next().is_none());
        assert!(uri.fragment().is_none());
        assert_eq!(request.headers()[SEC_WEBSOCKET_PROTOCOL], "chat");
        assert!(ChatAuth::parse(fixture_auth(secret), "other-player").is_err());
        let mut invalid = fixture_auth(secret);
        invalid["xuid"] = "42/invalid".into();
        assert!(ChatAuth::parse(invalid, "fixture-player").is_err());
        assert!(ChatAuth::parse(fixture_auth("a\nb"), "fixture-player").is_err());

        let check_child = |content: String, exit: &str| {
            let mut child = Command::new("/bin/sh")
                .env_clear()
                .env("FIXTURE", content)
                .env("EXIT", exit)
                .args(["-c", "printf '%s\\n' \"$FIXTURE\"; exit \"$EXIT\""])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let result = read_auth_child(
                &mut child,
                "fixture-player",
                &AtomicBool::new(false),
                Instant::now() + Duration::from_secs(2),
            );
            if result.is_err() {
                let _ = child.kill();
            }
            child.wait().unwrap();
            result.is_ok()
        };
        assert!(check_child(fixture_auth(secret).to_string(), "0"));
        assert!(!check_child(fixture_auth(secret).to_string(), "1"));
        assert!(!check_child("x".repeat(AUTH_CAP + 1), "0"));
    }

    fn party_notice(xuid: &str, payload: Value) -> Message {
        Message::Text(
            json!({"messageType":"Party","channel":{"type":"Party","id":xuid},"payload":payload})
                .to_string()
                .into(),
        )
    }

    #[test]
    fn party_signal_real_local_socket_scopes_updates_and_revokes_buffered_events() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (finish, done) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
            s.set_write_timeout(Some(Duration::from_secs(4))).unwrap();
            let mut ws = accept_hdr_with_config(
                s,
                |request: &Request, mut response: Response| {
                    assert_eq!(request.headers()[SEC_WEBSOCKET_PROTOCOL], "chat");
                    response
                        .headers_mut()
                        .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("chat"));
                    Ok(response)
                },
                Some(config()),
            )
            .unwrap();
            assert_eq!(
                ws.read().unwrap(),
                control(1, json!({"type":"System"}), "WhoAmI")
            );
            ws.send(Message::Text(json!({"channel":{"type":"System"},"messageType":"WhoAmI","connectionId":"test-connection","serverNonce":"test-nonce"}).to_string().into())).unwrap();
            assert_eq!(
                ws.read().unwrap(),
                control(2, json!({"type":"Party","id":"42"}), "JoinChannel")
            );
            for (peer, id, sequence) in [
                ("17", "owned", 101),
                ("42", "foreign", 102),
                ("42", "owned", 5),
                ("42", "owned", 12),
                ("42", "owned", 12),
            ] {
                ws.send(party_notice(
                    peer,
                    json!({"type":"ShoulderTap","partyId":id,"changeNumber":sequence}),
                ))
                .unwrap();
            }
            for payload in [
                json!({"type":"Kicked","partyId":"foreign"}),
                json!({"type":"Kicked"}),
                json!({"type":"Kicked"}),
            ] {
                ws.send(party_notice("42", payload)).unwrap();
            }
            ws.send(Message::Binary(vec![1, 2, 3].into())).unwrap();
            let _ = done.recv_timeout(Duration::from_secs(4));
        });
        let deadline = Instant::now() + Duration::from_secs(4);
        let owned =
            OwnedIo::new(TcpStream::connect(address).unwrap(), stop.clone(), deadline).unwrap();
        let mut request = format!("ws://{address}/fixture")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static("chat"));
        let (ws, _) =
            tungstenite::client::client_with_config(request, owned, Some(config())).unwrap();
        let mut party = PartySocket::subscribe(ws, "42".into(), stop.clone(), deadline).unwrap();
        party.ws.get_mut().deadline = None;
        assert_eq!(party.identity.connection_id, "test-connection");
        assert_eq!(party.identity.server_nonce, "test-nonce");
        party.bind_party("owned", Some(9)).unwrap();
        assert!(party.bind_party("foreign", None).is_err());
        for expected in [
            None,
            None,
            None,
            Some(Notice::Changed(12)),
            None,
            None,
            Some(Notice::Kicked),
            None,
        ] {
            assert_eq!(party.poll().unwrap(), expected);
        }
        stop.store(true, Ordering::Release);
        assert_eq!(
            party.poll().unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
        drop(party);
        finish.send(()).unwrap();
        server.join().unwrap();
    }
}
