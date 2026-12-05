//! Invitations for one verified, owned XGameRuntime launch.
//! The runtime, not the launcher, finds and invites to its joinable activity.
use crate::core::invalid;
use serde_json::Value;
use std::{
    fs::File,
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    process::Command,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

#[path = "core_game_invite_incoming.rs"]
mod incoming;
pub(crate) use incoming::{mailbox_previews, valid_id};
use incoming::{wall_millis, Incoming};
#[path = "core_game_invite_picker.rs"]
mod picker;
use picker::Picker;
#[path = "core_title_presence.rs"]
mod presence;

pub(crate) const SEND: &str = "xbox-game-invite-send";
pub(crate) const ACCEPT: &str = "game-invite-accept";
pub(crate) const CHOOSE: &str = "game-invite-choose";
pub(crate) const CANCEL: &str = "game-invite-cancel";
const OK: u32 = 0;
const PENDING: u32 = 0x8000_000a;
const DENIED: u32 = 0x8007_0005;
const INVALID: u32 = 0x8007_0057;
const ABORT: u32 = 0x8000_4004;
const NOT_IMPLEMENTED: u32 = 0x8000_4001;
const HEADER: usize = 72;
const MAX_BODY: usize = 32_768;
const LIVE: Duration = Duration::from_secs(20);

#[derive(PartialEq, Eq)]
pub(crate) struct Owner {
    store: String,
    pub(crate) player: String,
}
impl Owner {
    pub(crate) fn from_auth(auth: &Value) -> Option<Self> {
        if auth["running"] == true || auth["stored"] != true {
            return None;
        }
        let store = auth["username"].as_str()?.to_owned();
        let player = crate::core_xbox::account(auth)?;
        (!store.is_empty()).then_some(Self { store, player })
    }
    pub(crate) fn current(&self, auth: &Value) -> bool {
        Self::from_auth(auth).as_ref() == Some(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Sent,
    NotJoinable,
    Failed,
    Unconfirmed,
}
impl Outcome {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::NotJoinable => "not-joinable",
            Self::Failed => "failed",
            Self::Unconfirmed => "unconfirmed",
        }
    }
}
struct Invite {
    recipient: String,
    guid: String,
    sequence: u64,
    dispatched: bool,
    deadline: Instant,
}
struct State {
    stopped: bool,
    title: String,
    last_probe: Option<Instant>,
    last_verified: Option<Instant>,
    last_authenticated: Option<Instant>,
    other_player: bool,
    identity_in_flight: bool,
    identity_check_after: Instant,
    xuid: Option<String>,
    next_sequence: u64,
    invite: Option<Invite>,
    incoming: Incoming,
    inbox_after: Instant,
    inbox_pending: bool,
    picker: Picker,
    presence: Option<presence::Publisher>,
    pending_presence: Option<(Instant, presence::Proof)>,
    outcome: Option<Outcome>,
    // If the runtime received a request but did not confirm it, never send
    // another from that launch. A lost result is not evidence of failure.
    uncertain: bool,
}
impl State {
    fn new(title: u32, now: Instant) -> Self {
        Self {
            stopped: false,
            title: title.to_string(),
            last_probe: None,
            last_verified: None,
            last_authenticated: None,
            other_player: false,
            identity_in_flight: false,
            identity_check_after: now,
            xuid: None,
            next_sequence: 0,
            invite: None,
            incoming: Incoming::default(),
            inbox_after: now,
            inbox_pending: false,
            picker: Picker::default(),
            presence: None,
            pending_presence: None,
            outcome: None,
            uncertain: false,
        }
    }
    fn alive(at: Option<Instant>, now: Instant) -> bool {
        at.is_some_and(|last| now.saturating_duration_since(last) < LIVE)
    }
    fn expire(&mut self, now: Instant) {
        self.incoming.expire(now);
        self.picker.prune(now);
        if self.invite.as_ref().is_some_and(|i| {
            now >= i.deadline || !Self::alive(self.last_verified, now) && !i.dispatched
        }) {
            let dispatched = self.invite.take().unwrap().dispatched;
            self.uncertain |= dispatched;
            self.outcome = Some(if dispatched {
                Outcome::Unconfirmed
            } else {
                Outcome::Failed
            });
        }
    }
    fn view(&self, now: Instant) -> &'static str {
        if self.stopped {
            "closed"
        } else if self.uncertain {
            "unconfirmed"
        } else if self.invite.is_some() || self.outcome.is_some() {
            "sending"
        } else if self.xuid.is_none() && Self::alive(self.last_probe, now) {
            if self.identity_in_flight || now >= self.identity_check_after {
                "verifying-player"
            } else {
                "player-unavailable"
            }
        } else if self.other_player {
            "different-player"
        } else if Self::alive(self.last_verified, now) {
            "ready"
        } else {
            "waiting-for-game"
        }
    }
    fn query_identity(&mut self, now: Instant) -> bool {
        if self
            .pending_presence
            .as_ref()
            .is_some_and(|(received, _)| !Self::alive(Some(*received), now))
        {
            self.pending_presence = None;
        }
        if self.stopped
            || self.xuid.is_some()
            || self.identity_in_flight
            || now < self.identity_check_after
            || !Self::alive(self.last_probe, now)
        {
            return false;
        }
        self.identity_in_flight = true;
        true
    }
    fn identity(&mut self, xuid: Option<&str>, now: Instant) {
        if self.stopped || !self.identity_in_flight {
            return;
        }
        self.identity_in_flight = false;
        self.identity_check_after = now + LIVE;
        self.xuid = xuid
            .filter(|id| crate::core_social::xuid(id))
            .map(str::to_owned);
        if let Some((seen, proof)) = self.pending_presence.take() {
            if Self::alive(Some(seen), now) && self.xuid.as_deref() == Some(proof.xuid.as_str()) {
                if let Some(presence) = &self.presence {
                    presence.offer(proof, seen);
                }
            }
        }
    }
    fn queue(&mut self, recipient: &str, guid: String, now: Instant) -> io::Result<()> {
        self.expire(now);
        if self.view(now) != "ready" {
            return Err(invalid("The active game is not ready for an invitation."));
        }
        if !crate::core_social::xuid(recipient) || self.xuid.as_deref() == Some(recipient) {
            return Err(invalid("Choose a different Xbox player."));
        }
        if self.picker.contains(&guid) {
            return Err(invalid("The invitation identifier is already in use."));
        }
        self.next_sequence = self
            .next_sequence
            .checked_add(1)
            .ok_or_else(|| invalid("This invitation session is exhausted."))?;
        self.invite = Some(Invite {
            recipient: recipient.into(),
            guid,
            sequence: self.next_sequence,
            dispatched: false,
            deadline: now + Duration::from_secs(12),
        });
        Ok(())
    }
    fn exchange(&mut self, fields: &[&str], now: Instant) -> (u32, Vec<String>) {
        let answer = |code| (code, Vec::new());
        if self.stopped {
            return answer(DENIED);
        }
        self.expire(now);
        match fields {
            [op @ ("hello" | "hello-events"), xuid, title]
                if *title == self.title && crate::core_social::xuid(xuid) =>
            {
                // A game requesting its own picker may not have registered
                // an event callback. Direct launcher sends still require it.
                self.last_probe = Some(now);
                let Some(own) = self.xuid.as_deref() else {
                    return answer(PENDING);
                };
                if own != *xuid {
                    self.last_verified = None;
                    self.last_authenticated = None;
                    self.incoming.revoke();
                    self.picker.revoke();
                    if let Some(presence) = &self.presence {
                        presence.revoke();
                    }
                    self.other_player = true;
                    if let Some(old) = self.invite.take() {
                        self.uncertain |= old.dispatched;
                        self.outcome = Some(if old.dispatched {
                            Outcome::Unconfirmed
                        } else {
                            Outcome::Failed
                        });
                    }
                    return answer(DENIED);
                }
                self.last_authenticated = Some(now);
                if *op == "hello-events" {
                    self.last_verified = Some(now);
                    self.other_player = false;
                }
                answer(OK)
            }
            ["events", cursor] if State::alive(self.last_verified, now) => {
                let Some(cursor) = decimal::<u64>(cursor, 20) else {
                    return answer(INVALID);
                };
                if let Some(accepted) = self.incoming.next(cursor) {
                    let outgoing = self
                        .invite
                        .as_ref()
                        .filter(|i| !i.dispatched && cursor < i.sequence);
                    if outgoing.is_none_or(|i| accepted < i.sequence) {
                        // A lost reply is not proof that activation did not occur.
                        return (OK, self.incoming.consume(accepted));
                    }
                }
                let Some(invite) = self
                    .invite
                    .as_mut()
                    .filter(|i| !i.dispatched && cursor < i.sequence)
                else {
                    return answer(PENDING);
                };
                // Single delivery attempt even if the reply socket closes.
                invite.dispatched = true;
                invite.deadline = now + Duration::from_secs(90);
                (
                    OK,
                    vec![
                        invite.sequence.to_string(),
                        "activity".into(),
                        invite.guid.clone(),
                        invite.recipient.clone(),
                    ],
                )
            }
            [op @ ("present-activity" | "present"), args @ ..]
                if Self::alive(self.last_authenticated, now) =>
            {
                let collision = self.invite.as_ref().is_some_and(|invite| {
                    args.first()
                        .is_some_and(|id| invite.guid.eq_ignore_ascii_case(id))
                });
                answer(if !collision && self.picker.present(op, args, now) {
                    OK
                } else {
                    INVALID
                })
            }
            ["selection", id] if self.last_authenticated.is_some() => self.picker.selection(id),
            ["cancel", id] if self.last_authenticated.is_some() => {
                answer(if self.picker.cancel(id, true, now) {
                    OK
                } else {
                    INVALID
                })
            }
            ["present-activity" | "present" | "selection" | "cancel", ..] => answer(DENIED),
            ["notify", args @ ..] if Self::alive(self.last_authenticated, now) => {
                let accepted = self
                    .xuid
                    .as_deref()
                    .zip(wall_millis())
                    .is_some_and(|(receiver, wall)| self.incoming.offer(args, receiver, now, wall));
                answer(if accepted { OK } else { INVALID })
            }
            ["accept", uri] if Self::alive(self.last_verified, now) => {
                // Compatibility with the runtime-side UI: only previously
                // offered exact text for this owned recipient can be accepted.
                let accepted = self.incoming.accept(uri, true, &mut self.next_sequence);
                answer(if accepted { OK } else { INVALID })
            }
            ["notify" | "accept", ..] => answer(DENIED),
            ["complete", id, status] => {
                let Some(status) = decimal::<u32>(status, 10) else {
                    return answer(INVALID);
                };
                if self.picker.contains(id) {
                    return answer(
                        if self.last_authenticated.is_some()
                            && self.picker.complete(id, status, now)
                        {
                            OK
                        } else {
                            INVALID
                        },
                    );
                }
                if !self
                    .invite
                    .as_ref()
                    .is_some_and(|i| i.dispatched && &i.guid == id)
                {
                    return answer(INVALID);
                }
                self.invite = None;
                self.outcome = Some(match status {
                    OK => Outcome::Sent,
                    DENIED => Outcome::NotJoinable,
                    _ => {
                        // The existing DLL cannot tell us whether a transport
                        // failure happened before or after the Xbox POST.
                        self.uncertain = true;
                        Outcome::Unconfirmed
                    }
                });
                answer(OK)
            }
            ["presence-ready"] if self.presence.is_some() => {
                // Some titles never register invitation event callbacks. Start
                // the same independent account-to-XUID lookup from their probe.
                self.last_probe = Some(now);
                answer(OK)
            }
            ["presence", xuid, title, authorization, post, remove] if self.presence.is_some() => {
                if *title != self.title || !crate::core_social::xuid(xuid) {
                    return answer(INVALID);
                }
                self.last_probe = Some(now);
                let Some(proof) = presence::Proof::parse(xuid, authorization, post, remove) else {
                    return answer(INVALID);
                };
                let Some(own) = self.xuid.as_deref() else {
                    // Bound the handshake race to one current heartbeat. It
                    // cannot be published before the independent XUID result.
                    self.pending_presence = Some((now, proof));
                    return answer(PENDING);
                };
                if own != *xuid || self.other_player {
                    if let Some(presence) = &self.presence {
                        presence.revoke();
                    }
                    return answer(DENIED);
                }
                answer(
                    if self.presence.as_ref().is_some_and(|p| p.offer(proof, now)) {
                        OK
                    } else {
                        INVALID
                    },
                )
            }
            ["hello" | "hello-events", ..] => answer(INVALID),
            ["events", ..] => answer(PENDING),
            // No external URIs or arbitrary launcher operations.
            _ => answer(NOT_IMPLEMENTED),
        }
    }
}

fn decimal<T: std::str::FromStr>(text: &str, limit: usize) -> Option<T> {
    (!text.is_empty() && text.len() <= limit && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}
fn fields(mut raw: &[u8]) -> Option<Vec<&str>> {
    fn size(bytes: &mut &[u8]) -> Option<usize> {
        let (raw, rest) = bytes.split_at_checked(4)?;
        *bytes = rest;
        Some(u32::from_le_bytes(raw.try_into().ok()?) as usize)
    }
    let count = size(&mut raw)?;
    if count > 16 {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let n = size(&mut raw)?;
        if n > 8192 {
            return None;
        }
        let (text, rest) = raw.split_at_checked(n)?;
        if text.contains(&0) {
            return None;
        }
        out.push(std::str::from_utf8(text).ok()?);
        raw = rest;
    }
    raw.is_empty().then_some(out)
}
fn response(hr: u32, fields: &[String]) -> Vec<u8> {
    let mut out = Vec::with_capacity(128);
    let length = 8 + fields.iter().map(|s| 4 + s.len()).sum::<usize>();
    out.extend_from_slice(&(length as u32).to_le_bytes());
    out.extend_from_slice(&hr.to_le_bytes());
    out.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    for text in fields {
        out.extend_from_slice(&(text.len() as u32).to_le_bytes());
        out.extend_from_slice(text.as_bytes());
    }
    out
}
fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut raw = [0; N];
    File::open("/dev/urandom")?.read_exact(&mut raw)?;
    Ok(raw)
}
fn guid() -> io::Result<String> {
    let mut raw = random::<16>()?;
    raw[6] = (raw[6] & 15) | 64;
    raw[8] = (raw[8] & 63) | 128;
    let s = format!("{:032x}", u128::from_be_bytes(raw));
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &s[..8],
        &s[8..12],
        &s[12..16],
        &s[16..20],
        &s[20..]
    ))
}

struct Client {
    socket: TcpStream,
    deadline: Instant,
    input: Vec<u8>,
    reply: Option<(Vec<u8>, usize)>,
}
impl Client {
    fn step(&mut self, key: &[u8], state: &Mutex<State>, now: Instant) -> bool {
        if now >= self.deadline {
            return false;
        }
        if self.reply.is_none() {
            let mut chunk = [0; 4096];
            match self.socket.read(&mut chunk) {
                Ok(0) => return false,
                Ok(n) if self.input.len() + n <= HEADER + MAX_BODY => {
                    self.input.extend_from_slice(&chunk[..n])
                }
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::Interrupted =>
                {
                    return true
                }
                _ => return false,
            }
            if self.input.len() < HEADER {
                return true;
            }
            if !bool::from(self.input[..64].ct_eq(key)) || &self.input[64..68] != b"NXSI" {
                return false;
            }
            let n = u32::from_le_bytes(self.input[68..HEADER].try_into().unwrap()) as usize;
            if !(4..=MAX_BODY).contains(&n) || self.input.len() > HEADER + n {
                return false;
            }
            if self.input.len() < HEADER + n {
                return true;
            }
            let (hr, result) = match fields(&self.input[HEADER..]) {
                Some(values) => match state.lock() {
                    Ok(mut state) => state.exchange(&values, now),
                    Err(_) => return false,
                },
                None => (INVALID, Vec::new()),
            };
            self.reply = Some((response(hr, &result), 0));
        }
        // Keep revocation ordered with the nonblocking write. An already
        // delivered activity cannot be recalled, but no queued reply leaks
        // after the bridge's owner stops it.
        let Ok(alive) = state.lock() else {
            return false;
        };
        if alive.stopped {
            return false;
        }
        let (bytes, sent) = self.reply.as_mut().unwrap();
        match self.socket.write(&bytes[*sent..]) {
            Ok(0) => false,
            Ok(n) => {
                *sent += n;
                *sent < bytes.len()
            }
            Err(e) => {
                e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted
            }
        }
    }
}
fn worker(listener: TcpListener, key: &str, state: &Mutex<State>) {
    let mut clients = Vec::with_capacity(8);
    while state.lock().is_ok_and(|s| !s.stopped) {
        let now = Instant::now();
        // Bounded accepts and absolute per-client deadlines keep a stalled or
        // unauthenticated peer from blocking the Core or extending shutdown.
        for _ in 0..8 {
            match listener.accept() {
                Ok((socket, remote))
                    if remote.ip().is_loopback()
                        && clients.len() < 8
                        && socket.set_nonblocking(true).is_ok() =>
                {
                    clients.push(Client {
                        socket,
                        deadline: now + Duration::from_secs(3),
                        input: Vec::with_capacity(256),
                        reply: None,
                    });
                }
                Ok(_) => (),
                Err(_) => break,
            }
        }
        clients.retain_mut(|client| client.step(key.as_bytes(), state, now));
        thread::sleep(Duration::from_millis(12));
    }
}

pub(crate) struct Bridge {
    port: u16,
    secret: String,
    state: Arc<Mutex<State>>,
    worker: Option<JoinHandle<()>>,
}
impl Bridge {
    pub(crate) fn start(title: u32, log: Option<File>) -> io::Result<Self> {
        // Presence failure must not disable invitations or hold up game start.
        Self::start_with_presence(title, presence::Publisher::start(log).ok())
    }
    fn start_with_presence(title: u32, publisher: Option<presence::Publisher>) -> io::Result<Self> {
        let secret = random::<32>()?
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let mut session = State::new(title, Instant::now());
        session.presence = publisher;
        let state = Arc::new(Mutex::new(session));
        let shared = state.clone();
        let capability = secret.clone();
        let worker = thread::Builder::new()
            .name("nexus-game-invites".into())
            .spawn(move || worker(listener, &capability, &shared))?;
        Ok(Self {
            port,
            secret,
            state,
            worker: Some(worker),
        })
    }
    pub(crate) fn environment(&self, cmd: &mut Command) {
        cmd.env("NEXUS_INVITE_PORT", self.port.to_string())
            .env("NEXUS_INVITE_KEY", &self.secret);
    }
    pub(crate) fn view(&self) -> &'static str {
        self.state
            .lock()
            .map_or("closed", |s| s.view(Instant::now()))
    }
    pub(crate) fn query_identity(&self) -> bool {
        self.state
            .lock()
            .is_ok_and(|mut s| s.query_identity(Instant::now()))
    }
    pub(crate) fn identity(&self, xuid: Option<&str>) {
        if let Ok(mut state) = self.state.lock() {
            state.identity(xuid, Instant::now());
        }
    }
    pub(crate) fn queue(&self, recipient: &str) -> io::Result<()> {
        let guid = guid()?;
        self.state
            .lock()
            .map_err(|_| invalid("The invitation connection closed."))?
            .queue(recipient, guid, Instant::now())
    }
    pub(crate) fn query_inbox(&self) -> bool {
        self.state.lock().is_ok_and(|mut state| {
            let now = Instant::now();
            if state.stopped || state.inbox_pending || now < state.inbox_after
                || !State::alive(state.last_verified, now) || state.xuid.is_none() {
                return false;
            }
            state.inbox_pending = true;
            true
        })
    }
    pub(crate) fn apply_inbox(&self, raw: Option<&Value>) {
        if let Ok(mut state) = self.state.lock() {
            if !std::mem::take(&mut state.inbox_pending) { return; }
            let now = Instant::now();
            state.inbox_after = now + Duration::from_secs(30);
            let (Some(raw), Some(wall)) = (raw, wall_millis()) else { return };
            if state.stopped || !State::alive(state.last_verified, now) { return; }
            let State { xuid, title, incoming, .. } = &mut *state;
            let Some(receiver) = xuid.as_deref() else { return };
            incoming.expire(now);
            incoming.offer_activity_inbox(raw, receiver, title, now, wall);
        }
    }
    pub(crate) fn inbox_title(&self) -> Option<String> {
        let state = self.state.lock().ok()?;
        (!state.stopped && State::alive(state.last_verified, Instant::now())).then(|| state.title.clone())
    }
    pub(crate) fn incoming(&self) -> Vec<Value> {
        self.state.lock().map_or_else(
            |_| Vec::new(),
            |mut state| {
                let now = Instant::now();
                state.incoming.expire(now);
                if state.stopped || !State::alive(state.last_verified, now) {
                    return Vec::new();
                }
                state.incoming.project()
            },
        )
    }
    pub(crate) fn accept(&self, id: &str) -> io::Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| invalid("The invitation connection closed."))?;
        let now = Instant::now();
        state.incoming.expire(now);
        if state.stopped || !State::alive(state.last_verified, now) {
            return Err(invalid("The game is not ready to accept an invitation."));
        }
        let State {
            incoming,
            next_sequence,
            ..
        } = &mut *state;
        if !valid_id(id) || !incoming.accept(id, false, next_sequence) {
            return Err(invalid("This invitation expired or was already accepted."));
        }
        Ok(())
    }
    pub(crate) fn picker_requests(&self) -> Vec<Value> {
        self.state.lock().map_or_else(
            |_| Vec::new(),
            |mut state| {
                state.picker.prune(Instant::now());
                if state.stopped || state.last_authenticated.is_none() {
                    return Vec::new();
                }
                state.picker.project()
            },
        )
    }
    pub(crate) fn picker_action(&self, id: &str, recipient: Option<&str>) -> io::Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| invalid("The invitation connection closed."))?;
        let now = Instant::now();
        state.picker.prune(now);
        if state.stopped || state.last_authenticated.is_none() || !valid_id(id) {
            return Err(invalid("This invitation request is no longer available."));
        }
        let State { picker, xuid, .. } = &mut *state;
        let allowed = match recipient {
            Some(recipient) => xuid
                .as_deref()
                .is_some_and(|player| picker.choose(id, recipient, player)),
            None => picker.cancel(id, false, now),
        };
        if allowed {
            Ok(())
        } else {
            Err(invalid(
                "This invitation request or recipient is no longer available.",
            ))
        }
    }
    pub(crate) fn outcome(&self) -> Option<Outcome> {
        let mut state = self.state.lock().ok()?;
        state.expire(Instant::now());
        state.outcome.take()
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        // Mark stopped and retire the mailbox before closing the sockets.
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.stopped = true;
        state.invite = None;
        state.incoming.revoke();
        state.picker.revoke();
        state.pending_presence = None;
        let presence = state.presence.take();
        drop(state);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        // Stop publishing and try one cleanup only with this launch's proof.
        drop(presence);
    }
}

#[cfg(test)]
impl Bridge {
    pub(crate) fn fixture_start(title: u32) -> io::Result<Self> {
        Self::start_with_presence(title, None)
    }

    pub(crate) fn fixture_exchange(&self, words: &[&str]) -> (u32, Vec<String>) {
        fixture_exchange(self.port, &self.secret, words).unwrap()
    }
    pub(crate) fn fixture_address(&self) -> (Ipv4Addr, u16) {
        (Ipv4Addr::LOCALHOST, self.port)
    }
}
#[cfg(test)]
fn fixture_exchange(port: u16, secret: &str, words: &[&str]) -> io::Result<(u32, Vec<String>)> {
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    let body = response(0, &words.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    let body = &body[8..];
    let mut frame = secret.as_bytes().to_vec();
    frame.extend_from_slice(b"NXSI");
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(body);
    // Actual runtime waits for a response without first closing its write side.
    socket.write_all(&frame[..12])?;
    socket.write_all(&frame[12..])?;
    let mut header = [0; 8];
    socket.read_exact(&mut header)?;
    let length = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
    assert!((8..=MAX_BODY + 4).contains(&length));
    let mut bytes = vec![0; length - 4];
    socket.read_exact(&mut bytes)?;
    Ok((
        u32::from_le_bytes(header[4..].try_into().unwrap()),
        fields(&bytes)
            .unwrap()
            .into_iter()
            .map(str::to_owned)
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn title_presence_loopback_uses_only_the_owned_title_and_independently_verified_player() {
        let (publisher, actions) = presence::Publisher::fixture();
        let bridge = Bridge::start_with_presence(123, Some(publisher)).unwrap();
        let (_, port) = bridge.fixture_address();
        let signature = format!("{}==", "A".repeat(102));
        let offer = |xuid, title| {
            [
                "presence",
                xuid,
                title,
                "XBL3.0 x=user;test",
                &signature,
                &signature,
            ]
        };
        assert!(fixture_exchange(port, &"0".repeat(64), &["presence-ready"]).is_err());
        assert!(!bridge.query_identity());
        assert_eq!(bridge.fixture_exchange(&["presence-ready"]).0, OK);
        assert!(bridge.query_identity());
        assert_eq!(bridge.fixture_exchange(&offer("42", "321")).0, INVALID);
        assert_eq!(bridge.fixture_exchange(&offer("42", "123")).0, PENDING);
        assert!(
            actions.try_recv().is_err(),
            "No publish before account proof"
        );
        bridge.identity(Some("42"));
        assert!(actions.recv_timeout(Duration::from_secs(1)).unwrap());
        assert_eq!(bridge.fixture_exchange(&offer("43", "123")).0, DENIED);
        assert!(!actions.recv_timeout(Duration::from_secs(1)).unwrap());
        drop(bridge);
        assert!(
            actions.try_recv().is_err(),
            "No second cleanup or unauthorized write"
        );
    }

    #[test]
    fn game_invite_loopback_requires_key_title_identity_and_delivery_ack() {
        let bridge = Bridge::start(123, None).unwrap();
        let (_, port) = bridge.fixture_address();
        let mut stalled = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stalled.write_all(b"partial frame").unwrap();
        assert!(fixture_exchange(port, &"g".repeat(64), &["hello-events", "42", "123"]).is_err());
        assert_eq!(
            bridge.fixture_exchange(&["hello-events", "42", "999"]).0,
            INVALID
        );
        assert_eq!(
            bridge.fixture_exchange(&["hello-events", "042", "123"]).0,
            INVALID
        );
        assert!(!bridge.query_identity());
        assert_eq!(
            bridge.fixture_exchange(&["hello-events", "42", "123"]).0,
            PENDING
        );
        assert_eq!(bridge.view(), "verifying-player");
        assert!(bridge.query_identity());
        assert!(!bridge.query_identity());
        assert!(bridge.queue("88").is_err());
        bridge.identity(Some("42"));
        assert_eq!(
            bridge.fixture_exchange(&["hello-events", "43", "123"]).0,
            DENIED
        );
        assert_eq!(
            bridge.fixture_exchange(&["hello-events", "42", "123"]).0,
            OK
        );
        assert_eq!(bridge.view(), "ready");
        assert!(bridge.queue("42").is_err());
        assert!(bridge.queue("0").is_err());
        bridge.queue("88").unwrap();
        assert_eq!(bridge.view(), "sending");
        assert!(bridge.outcome().is_none());
        assert!(bridge.queue("88").is_err());
        assert_eq!(
            bridge.fixture_exchange(&["complete", "unsolicited", "0"]).0,
            INVALID
        );
        let (status, event) = bridge.fixture_exchange(&["events", "0"]);
        assert_eq!(status, OK);
        assert_eq!(
            [event[0].as_str(), event[1].as_str(), event[3].as_str()],
            ["1", "activity", "88"]
        );
        assert_eq!(event[2].len(), 36);
        assert_eq!(
            bridge.fixture_exchange(&["events", "0"]).0,
            PENDING,
            "Never emit a second event after a possibly delivered reply"
        );
        assert_eq!(bridge.fixture_exchange(&["complete", &event[2], "0"]).0, OK);
        assert_eq!(bridge.outcome(), Some(Outcome::Sent));
        assert_eq!(
            bridge.fixture_exchange(&["complete", &event[2], "0"]).0,
            INVALID
        );
        bridge.queue("88").unwrap();
        let (_, next) = bridge.fixture_exchange(&["events", "1"]);
        assert_eq!(
            bridge
                .fixture_exchange(&["complete", &next[2], "2147942405"])
                .0,
            OK
        );
        assert_eq!(bridge.outcome(), Some(Outcome::NotJoinable));
        assert_eq!(
            bridge.fixture_exchange(&["accept", "custom URI"]).0,
            INVALID
        );
        let start = Instant::now();
        drop(bridge);
        assert!(start.elapsed() < Duration::from_millis(500));
        assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err());
    }

    #[test]
    fn game_invite_incoming_loopback_preserves_capability_and_event_order() {
        const ID: &str = "12345678-1234-1234-1234-123456789abc";
        const SECOND: &str = "12345678-1234-1234-1234-123456789abd";
        const URI:&str="ms-xbl-multiplayer://inviteHandleAccept?handle=12345678-1234-1234-1234-123456789abc&invitedXuid=42&senderXuid=88&context=inert";
        const LEGACY:&str="ms-xbl-multiplayer://inviteAccept?invitedUser=42&sender=88&connectionString=inert%20title%20data";
        let bridge = Bridge::start(123, None).unwrap();
        let end = (wall_millis().unwrap() + 60_000).to_string();
        assert_eq!(
            bridge
                .fixture_exchange(&["notify", ID, URI, "Fixture friend", &end])
                .0,
            DENIED
        );
        assert_eq!(
            bridge.fixture_exchange(&["hello-events", "42", "123"]).0,
            PENDING
        );
        assert!(bridge.query_identity());
        bridge.identity(Some("42"));
        assert_eq!(bridge.fixture_exchange(&["hello", "42", "123"]).0, OK);
        for invalid_uri in [
            URI.replace("invitedXuid=42", "invitedXuid=43"),
            format!("{URI}&%68andle={ID}"),
            format!("{URI}&unexpected=x"),
            URI.replace("context=inert", "context=%0A"),
            URI.replace("ms-xbl-multiplayer:", "file:"),
            URI.replace("inviteHandleAccept?", "inviteHandleAccept/?"),
            URI.replace("inviteHandleAccept?", "user@inviteHandleAccept?"),
        ] {
            assert_eq!(
                bridge
                    .fixture_exchange(&["notify", ID, &invalid_uri, "Fixture friend", &end])
                    .0,
                INVALID
            );
        }
        assert_eq!(
            bridge
                .fixture_exchange(&["notify", ID, URI, "Fixture friend", &end])
                .0,
            OK
        );
        assert!(bridge.incoming().is_empty(), "wait for an event consumer");
        assert_eq!(
            bridge.fixture_exchange(&["hello-events", "42", "123"]).0,
            OK
        );
        assert_eq!(
            bridge.incoming(),
            vec![json!({"id":ID,"sender":"Fixture friend","senderXuid":"88","expires":end.parse::<u64>().unwrap()})]
        );
        assert!(!json!(bridge.incoming())
            .to_string()
            .contains("ms-xbl-multiplayer"));
        assert_eq!(
            bridge.fixture_exchange(&["events", "0"]).0,
            PENDING,
            "no automatic activation"
        );
        assert!(bridge.accept(URI).is_err());
        bridge.queue("89").unwrap();
        bridge.accept(ID).unwrap();
        assert!(bridge.accept(ID).is_err());
        assert!(bridge.incoming().is_empty());
        let (code, first) = bridge.fixture_exchange(&["events", "0"]);
        assert_eq!(code, OK);
        assert_eq!(&first[..2], ["1", "activity"]);
        let (code, accepted) = bridge.fixture_exchange(&["events", "1"]);
        assert_eq!(code, OK);
        assert_eq!(accepted, ["2", "accepted", URI]);
        assert_eq!(
            bridge.fixture_exchange(&["events", "1"]).0,
            PENDING,
            "never replay a possibly delivered activation"
        );
        assert_eq!(bridge.fixture_exchange(&["complete", &first[2], "0"]).0, OK);
        assert_eq!(bridge.outcome(), Some(Outcome::Sent));
        assert_eq!(
            bridge
                .fixture_exchange(&["notify", &ID.to_ascii_uppercase(), URI, "Duplicate", &end])
                .0,
            OK
        );
        assert!(bridge.incoming().is_empty());
        assert_eq!(
            bridge
                .fixture_exchange(&["notify", SECOND, LEGACY, "", &end])
                .0,
            OK
        );
        assert_eq!(bridge.incoming()[0]["sender"], "Xbox player");
        assert_eq!(bridge.fixture_exchange(&["accept", LEGACY]).0, OK);
        assert_eq!(
            bridge.fixture_exchange(&["hello-events", "43", "123"]).0,
            DENIED
        );
        assert_eq!(
            bridge.fixture_exchange(&["hello-events", "42", "123"]).0,
            OK
        );
        assert_eq!(
            bridge.fixture_exchange(&["events", "2"]).0,
            PENDING,
            "a different player invalidated the queued callback"
        );
        assert!(bridge.incoming().is_empty());
        eprintln!("[invite-loopback] incoming=true capability-redacted=true acceptance-ordered=true replay-blocked=true player-revocation=true");
    }

    #[test]
    fn game_invite_repeated_mpsd_handle_cannot_activate_twice() {
        const FIRST: &str = "12345678-1234-1234-1234-123456789abc";
        const SECOND: &str = "12345678-1234-1234-1234-123456789abd";
        const ORIGINAL: &str = "ms-xbl-multiplayer://inviteHandleAccept?handle=12345678-1234-1234-1234-123456789abc&invitedXuid=42&senderXuid=88&context=inert%20content";
        const REPLAY: &str = "MS-XBL-MULTIPLAYER://invitehandleaccept?context=inert+content&senderXuid=88&invitedXuid=42&handle=12345678-1234-1234-1234-123456789ABC";
        let mut incoming = Incoming::default();
        let now = Instant::now();
        let wall = 10_000;
        let mut sequence = 0;
        assert!(incoming.offer(&[FIRST, ORIGINAL, "Friend", "20000"], "42", now, wall));
        assert!(incoming.offer(&[SECOND, REPLAY, "Duplicate", "30000"], "42", now, wall));
        assert_eq!(incoming.project(), vec![json!({"id":FIRST,"sender":"Friend","senderXuid":"88","expires":20_000})]);
        assert!(incoming.accept(FIRST, false, &mut sequence));
        assert_eq!(incoming.consume(sequence), ["1", "accepted", ORIGINAL]);
        let after_expiry = now + Duration::from_millis(10_001);
        incoming.expire(after_expiry);
        assert!(incoming.offer(&[SECOND, REPLAY, "Duplicate", "30000"], "42", after_expiry, 20_001));
        assert!(incoming.project().is_empty());
        assert!(!incoming.accept(SECOND, false, &mut sequence));
        assert!(incoming.next(0).is_none());
        let distinct = ORIGINAL.replace(FIRST, SECOND);
        assert!(incoming.offer(&[SECOND, &distinct, "Another invite", "30000"], "42", after_expiry, 20_001));
        assert!(incoming.accept(SECOND, false, &mut sequence));
        assert_eq!(sequence, 2);
    }

    #[test]
    fn game_invite_incoming_rejects_expired_timestamps_and_bounds_offers() {
        let mut incoming = Incoming::default();
        let now = Instant::now();
        let wall = 10_000;
        let uri =
            "ms-xbl-multiplayer://inviteAccept?invitedUser=42&sender=88&connectionString=inert";
        let id = |n| format!("12345678-1234-1234-1234-{n:012x}");
        for deadline in ["10000", "09000", "86410001", "99999999999999999999"] {
            assert!(!incoming.offer(&[&id(0), uri, "Fixture", deadline], "42", now, wall));
        }
        let room = |n| format!("{uri}-{n}");
        for n in 0..32 {
            assert!(incoming.offer(&[&id(n), &room(n), "Fixture", "10010"], "42", now, wall));
        }
        assert!(!incoming.offer(&[&id(32), &room(32), "Fixture", "10010"], "42", now, wall));
        let mut sequence = 0;
        assert!(incoming.accept(&id(0), false, &mut sequence));
        incoming.expire(now + Duration::from_millis(10));
        assert!(incoming.project().is_empty());
        assert!(incoming.next(0).is_none());
        assert!(!incoming.accept(&id(1), false, &mut sequence));
    }

    #[test]
    fn game_invite_picker_loopback_returns_only_an_explicit_choice() {
        const FIRST: &str = "12345678-1234-1234-1234-123456789abc";
        const SECOND: &str = "12345678-1234-1234-1234-123456789abd";
        const THIRD: &str = "12345678-1234-1234-1234-123456789abe";
        let bridge = Bridge::start(123, None).unwrap();
        assert_eq!(
            bridge.fixture_exchange(&["present-activity", FIRST]).0,
            DENIED
        );
        assert_eq!(bridge.fixture_exchange(&["hello", "42", "123"]).0, PENDING);
        assert!(bridge.query_identity());
        bridge.identity(Some("42"));
        assert_eq!(bridge.fixture_exchange(&["hello", "42", "123"]).0, OK);
        assert_eq!(
            bridge.view(),
            "waiting-for-game",
            "direct send still requires the callback"
        );
        assert_eq!(bridge.fixture_exchange(&["present-activity", FIRST]).0, OK);
        assert_eq!(
            bridge
                .fixture_exchange(&["present-activity", &FIRST.to_ascii_uppercase()])
                .0,
            INVALID
        );
        assert_eq!(
            bridge.fixture_exchange(&["selection", FIRST]),
            (PENDING, vec![])
        );
        assert_eq!(
            bridge.picker_requests(),
            vec![json!({"id":FIRST,"phase":"choosing"})]
        );
        assert!(bridge.picker_action(FIRST, Some("42")).is_err());
        assert!(bridge.picker_action(FIRST, Some("not-an-xuid")).is_err());
        assert_eq!(
            bridge.fixture_exchange(&["complete", FIRST, "0"]).0,
            INVALID
        );
        bridge.picker_action(FIRST, Some("81")).unwrap();
        assert!(bridge.picker_action(FIRST, Some("82")).is_err());
        assert!(bridge.picker_action(FIRST, None).is_err());
        assert_eq!(
            bridge.fixture_exchange(&["complete", FIRST, "0"]).0,
            INVALID,
            "selection was not polled yet"
        );
        assert_eq!(
            bridge.fixture_exchange(&["events", "0"]).0,
            PENDING,
            "picker cannot enqueue an activity send"
        );
        for _ in 0..2 {
            assert_eq!(
                bridge.fixture_exchange(&["selection", FIRST]),
                (OK, vec!["81".into()])
            );
        }
        assert_eq!(
            bridge.picker_requests(),
            vec![json!({"id":FIRST,"phase":"sending"})]
        );
        assert_eq!(bridge.fixture_exchange(&["complete", FIRST, "0"]).0, OK);
        assert_eq!(
            bridge.fixture_exchange(&["complete", FIRST, "0"]).0,
            INVALID
        );
        assert_eq!(bridge.picker_requests()[0]["phase"], "sent");
        assert!(
            bridge.outcome().is_none(),
            "not a result for direct-send IPC"
        );
        assert_eq!(
            bridge.fixture_exchange(&["selection", FIRST]),
            (ABORT, vec![])
        );
        assert_eq!(
            bridge
                .fixture_exchange(&[
                    "present",
                    SECOND,
                    "not-a-guid",
                    "name",
                    "private-session",
                    "",
                    ""
                ])
                .0,
            INVALID
        );
        assert_eq!(
            bridge
                .fixture_exchange(&["present", SECOND, FIRST, "name", "private-session", "", ""])
                .0,
            OK
        );
        assert!(!json!(bridge.picker_requests())
            .to_string()
            .contains("private-session"));
        bridge.picker_action(SECOND, None).unwrap();
        assert_eq!(
            bridge.fixture_exchange(&["selection", SECOND]),
            (ABORT, vec![])
        );
        assert_eq!(bridge.fixture_exchange(&["present-activity", THIRD]).0, OK);
        bridge.picker_action(THIRD, Some("82")).unwrap();
        assert_eq!(bridge.fixture_exchange(&["cancel", THIRD]).0, OK);
        assert_eq!(
            bridge.fixture_exchange(&["selection", THIRD]),
            (ABORT, vec![])
        );
        assert_eq!(bridge.fixture_exchange(&["hello", "43", "123"]).0, DENIED);
        assert!(bridge.picker_requests().is_empty());
        assert!(bridge.picker_action(THIRD, Some("81")).is_err());
        eprintln!("[picker-loopback] hello-only=true exact-selection=true sent-only-on-complete=true dual-cancel=true redaction=true distinct-from-direct-send=true");
    }

    #[test]
    fn game_invite_picker_bounds_and_expires_requests_without_releasing_a_recipient() {
        let now = Instant::now();
        let mut state = State::new(123, now);
        state.xuid = Some("42".into());
        assert_eq!(state.exchange(&["hello", "42", "123"], now).0, OK);
        let id = |n| format!("12345678-1234-1234-1234-{n:012x}");
        let mut owner = state.picker;
        for n in 0..16 {
            assert!(owner.present("present-activity", &[&id(n)], now));
        }
        assert!(!owner.present("present-activity", &[&id(16)], now));
        assert!(owner.choose(&id(0), "73", "42"));
        assert_eq!(owner.selection(&id(0)), (OK, vec!["73".into()]));
        assert!(owner.complete(&id(0), DENIED, now));
        assert_eq!(owner.project()[0]["phase"], "failed");
        assert!(owner.choose(&id(1), "73", "42"));
        owner.prune(now + Duration::from_secs(180));
        assert_eq!(owner.selection(&id(1)), (ABORT, vec![]));
        assert_eq!(owner.selection(&id(2)), (ABORT, vec![]));
        assert!(!owner.choose(&id(2), "73", "42"));
        assert!(!owner.complete(&id(1), OK, now + Duration::from_secs(180)));
        owner.prune(now + Duration::from_secs(190));
        assert!(owner.project().is_empty());
    }

    #[test]
    fn game_invite_heartbeat_expires_and_ambiguous_delivery_is_not_retried() {
        let now = Instant::now();
        let mut state = State::new(123, now);
        state.xuid = Some("42".into());
        assert_eq!(state.exchange(&["hello", "42", "123"], now).0, OK);
        assert_eq!(state.view(now), "waiting-for-game");
        state.exchange(&["hello-events", "42", "123"], now);
        assert!(state.queue("88", "a".into(), now + LIVE).is_err());
        state.queue("88", "a".into(), now).unwrap();
        state.expire(now + Duration::from_secs(12));
        assert_eq!(state.outcome.take(), Some(Outcome::Failed));
        state.exchange(&["hello-events", "42", "123"], now + LIVE);
        state.queue("88", "b".into(), now + LIVE).unwrap();
        assert_eq!(state.exchange(&["events", "0"], now + LIVE).0, OK);
        state.expire(now + LIVE + Duration::from_secs(90));
        assert_eq!(state.outcome.take(), Some(Outcome::Unconfirmed));
        let later = now + Duration::from_secs(120);
        state.exchange(&["hello-events", "42", "123"], later);
        assert_eq!(state.view(later), "unconfirmed");
        assert!(state.queue("88", "c".into(), later).is_err());
        assert_eq!(state.exchange(&["complete", "b", "0"], later).0, INVALID);
    }

    #[test]
    fn game_invite_owner_requires_both_existing_account_roles() {
        let auth = json!({"stored":true,"username":"license","player":"player"});
        let owner = Owner::from_auth(&auth).unwrap();
        assert!(owner.current(&auth));
        for (field, value) in [
            ("stored", json!(false)),
            ("running", json!(true)),
            ("username", json!("different")),
            ("player", json!("different")),
        ] {
            let mut changed = auth.clone();
            changed[field] = value;
            assert!(!owner.current(&changed));
        }
    }

    #[test]
    fn game_invite_decoder_refuses_extras_truncation_and_invalid_utf8() {
        let input = [1, 0, 0, 0, 2, 0, 0, 0, b'a', b'b'];
        assert_eq!(fields(&input), Some(vec!["ab"]));
        for invalid in [
            &input[..9],
            &[17, 0, 0, 0],
            &[1, 0, 0, 0, 1, 0, 0, 0, 255],
            &[1, 0, 0, 0, 1, 0, 0, 0, 0],
            &[0, 0, 0, 0, 2],
        ] {
            assert!(fields(invalid).is_none());
        }
    }
}
