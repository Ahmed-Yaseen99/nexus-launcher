//! Private process boundary for the optional GStreamer Party media owner.
//! Neither credentials nor the profile path are arguments to this process.
use crate::core_social;
use nix::{
    fcntl::{fcntl, FcntlArg, OFlag, SealFlag},
    sys::memfd::{memfd_create, MemFdCreateFlag},
};
use serde_json::{json, Value};
use std::{
    fs::{self, File, Permissions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, PermissionsExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

#[cfg(nexus_party_media)]
const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/nexus-party-media"));
#[cfg(not(nexus_party_media))]
const HELPER: &[u8] = &[];
const FRAME_CAP: usize = 384 * 1024;
const CONTROL_CAP: usize = 32 * 1024;
const SDP_CAP: usize = 100 * 1024;
const IO_TICK: Duration = Duration::from_millis(5);

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn text(value: &Value, cap: usize) -> Option<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= cap && !s.contains('\0'))
}
fn mid(value: &Value) -> Option<&str> {
    text(value, 128).filter(|s| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    })
}
fn sdp(value: &Value) -> Option<&str> {
    text(value, SDP_CAP).filter(|s| s.starts_with("v=0\r\n") && s.is_ascii())
}

pub(crate) fn built() -> bool {
    !HELPER.is_empty()
}

fn embedded_file() -> io::Result<File> {
    if !built() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Nexus Party audio was not built",
        ));
    }
    let mut file = File::from(memfd_create(
        c"nexus-party-media",
        MemFdCreateFlag::MFD_CLOEXEC | MemFdCreateFlag::MFD_ALLOW_SEALING,
    )?);
    file.write_all(HELPER)?;
    file.set_permissions(Permissions::from_mode(0o500))?;
    fcntl(
        file.as_raw_fd(),
        FcntlArg::F_ADD_SEALS(
            SealFlag::F_SEAL_WRITE
                | SealFlag::F_SEAL_GROW
                | SealFlag::F_SEAL_SHRINK
                | SealFlag::F_SEAL_SEAL,
        ),
    )?;
    Ok(file)
}

fn command(inode: &File, scratch: &Path) -> io::Result<Command> {
    let uid = fs::metadata("/proc/self")?.uid();
    let audio_socket = format!("unix:/run/user/{uid}/pulse/native");
    let mut cmd = Command::new(crate::core::beneath(inode));
    cmd.current_dir("/")
        .env_clear()
        // Load only system media plugins. A private scratch registry avoids
        // importing user GST/plugin configuration or writing their cache.
        .env("HOME", scratch)
        .env("XDG_CONFIG_HOME", scratch)
        .env("XDG_CACHE_HOME", scratch)
        .env("GST_REGISTRY", scratch.join("registry.bin"))
        .env("PULSE_SERVER", audio_socket)
        .env("PULSE_BINARY", "/bin/false")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    Ok(cmd)
}

pub(crate) struct Answer {
    sdp: String,
    candidates: Vec<Value>,
}
impl Answer {
    pub(crate) fn from_relay(raw: &str) -> io::Result<Self> {
        let error = || invalid("Xbox did not provide a valid Party relay answer");
        if raw.len() > 128 * 1024 {
            return Err(error());
        }
        let value: Value = serde_json::from_str(raw).map_err(|_| error())?;
        if value["sdpType"] != "answer" || value["status"] != "success" {
            return Err(error());
        }
        let description = sdp(&value["sdp"]).ok_or_else(error)?.to_owned();
        let rows = value["iceCandidates"]
            .as_array()
            .filter(|rows| rows.len() <= 128)
            .ok_or_else(error)?;
        let mut candidates = Vec::with_capacity(rows.len());
        for row in rows {
            let c = row["candidate"]
                .as_str()
                .filter(|s| s.len() <= 4096 && s.is_ascii() && !s.chars().any(char::is_control))
                .ok_or_else(error)?;
            let candidate = c.strip_prefix("a=").unwrap_or(c);
            if candidate.is_empty() || candidate == "end-of-candidates" {
                candidates.push(json!({"candidate":"a=end-of-candidates"}));
                continue;
            }
            let name = if row["sdpMid"].is_null() {
                None
            } else {
                Some(mid(&row["sdpMid"]).ok_or_else(error)?)
            };
            let index = if row["sdpMLineIndex"].is_null() {
                None
            } else {
                Some(
                    row["sdpMLineIndex"]
                        .as_u64()
                        .filter(|n| *n < 17)
                        .ok_or_else(error)?,
                )
            };
            if !candidate.starts_with("candidate:") || (name.is_none() && index.is_none()) {
                return Err(error());
            }
            candidates.push(json!({"candidate":candidate, "sdpMid":name, "sdpMLineIndex":index}));
        }
        Ok(Self {
            sdp: description,
            candidates,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Track {
    pub(crate) mid: String,
    pub(crate) serial: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Relay {
    Connected(bool),
    PeerAdded { xuid: String, mid: String },
    PeerRemoved(String),
    PrivacyChanged,
    Disconnect,
}
impl Relay {
    fn parse(raw: &str) -> io::Result<Option<Self>> {
        let error = || invalid("Invalid Xbox voice relay control");
        let message: Value = serde_json::from_str(raw).map_err(|_| error())?;
        if !message.is_object() {
            return Err(error());
        }
        if message["channelVersion"] != 1 {
            return Ok(None);
        }
        let kind = message["type"].as_str().ok_or_else(error)?;
        if !matches!(
            kind,
            "RelayConnectionState"
                | "PeerAdded"
                | "PeerRemoved"
                | "PrivacyChanged"
                | "CleanDisconnect"
        ) {
            return Ok(None);
        }
        let payload: Value =
            serde_json::from_str(text(&message["contentMessage"], CONTROL_CAP).ok_or_else(error)?)
                .map_err(|_| error())?;
        if !payload.is_object() {
            return Err(error());
        }
        let user = || {
            text(&payload["xuid"], 20)
                .filter(|s| core_social::xuid(s))
                .map(str::to_owned)
                .ok_or_else(error)
        };
        Ok(Some(match kind {
            "RelayConnectionState" => {
                Self::Connected(text(&payload["state"], 32).ok_or_else(error)? == "Connected")
            }
            "PeerAdded" => Self::PeerAdded {
                xuid: user()?,
                mid: mid(&payload["transportSinkId"])
                    .ok_or_else(error)?
                    .to_owned(),
            },
            "PeerRemoved" => Self::PeerRemoved(user()?),
            "PrivacyChanged" => Self::PrivacyChanged,
            "CleanDisconnect" => Self::Disconnect,
            _ => unreachable!(),
        }))
    }
}

pub(crate) const OUTPUT_UNAVAILABLE: &str =
    "Party audio output is unavailable. Check the system output device, then reconnect to Party.";

#[derive(Debug)]
struct PlaybackUnavailable;
impl std::fmt::Display for PlaybackUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(OUTPUT_UNAVAILABLE)
    }
}
impl std::error::Error for PlaybackUnavailable {}

pub(crate) fn output_unavailable(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|e| e.is::<PlaybackUnavailable>())
}

pub(crate) enum Event {
    Ready,
    Offer(String),
    AnswerApplied,
    TransportReady,
    Active,
    Track(Track),
    Removed(Track),
    Relay(Relay),
    Peer { track: u32, applied: bool },
    Microphone { on: bool, ok: bool },
    MicrophoneLost,
}
fn decode(frame: &[u8]) -> io::Result<Option<Event>> {
    let error = || invalid("Invalid private Party audio reply");
    let value: Value = serde_json::from_slice(frame).map_err(|_| error())?;
    let keys = value.as_object().ok_or_else(error)?.len();
    let serial = || {
        value["track"]
            .as_u64()
            .filter(|n| (1..=i32::MAX as u64).contains(n))
            .map(|n| n as u32)
            .ok_or_else(error)
    };
    let boolean = |key: &str| value[key].as_bool().ok_or_else(error);
    Ok(Some(match (value["event"].as_str(), keys) {
        (Some("ready"), 2) if value["version"] == 1 => Event::Ready,
        (Some("offer"), 2) => Event::Offer(sdp(&value["sdp"]).ok_or_else(error)?.to_owned()),
        (Some("answer-applied"), 1) => Event::AnswerApplied,
        (Some("transport-ready"), 1) => Event::TransportReady,
        (Some("active"), 1) => Event::Active,
        (Some(kind @ ("track" | "track-removed")), 3) => {
            let track = Track {
                mid: mid(&value["mid"]).ok_or_else(error)?.into(),
                serial: serial()?,
            };
            if kind == "track" {
                Event::Track(track)
            } else {
                Event::Removed(track)
            }
        }
        (Some("relay"), 2) => {
            return Ok(
                Relay::parse(text(&value["text"], CONTROL_CAP).ok_or_else(error)?)?
                    .map(Event::Relay),
            )
        }
        (Some("peer"), 3) => Event::Peer {
            track: serial()?,
            applied: boolean("applied")?,
        },
        (Some("microphone"), 3) => {
            let (on, ok) = (boolean("on")?, boolean("ok")?);
            if on && !ok {
                return Err(error());
            }
            Event::Microphone { on, ok }
        }
        (Some("microphone-lost"), 1) => Event::MicrophoneLost,
        (Some("playback-unavailable"), 1) => return Err(io::Error::other(PlaybackUnavailable)),
        (Some("failed"), 1) => return Err(invalid("The Party audio process could not continue")),
        _ => return Err(error()),
    }))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Boot,
    Ready,
    OfferPending,
    Offered,
    AnswerPending,
    Negotiating,
    Transport,
    Activating,
    Active,
}

pub(crate) struct Media {
    child: Child,
    _scratch: TempDir,
    pending: Vec<u8>,
    phase: Phase,
    relay_connected: bool,
}
impl Media {
    pub(crate) fn spawn() -> io::Result<Self> {
        let file = embedded_file()?;
        let scratch = tempfile::Builder::new()
            .prefix("nexus-party-media-")
            .tempdir_in("/tmp")?;
        let child = command(&file, scratch.path())?
            .spawn()
            .map_err(|_| invalid("Native Party audio could not start"))?;
        let mut owner = Self {
            child,
            _scratch: scratch,
            pending: Vec::new(),
            phase: Phase::Boot,
            relay_connected: false,
        };
        let input = owner
            .child
            .stdin
            .as_ref()
            .ok_or_else(|| invalid("Missing private Party audio input"))?;
        let output = owner
            .child
            .stdout
            .as_ref()
            .ok_or_else(|| invalid("Missing private Party audio output"))?;
        for fd in [input.as_raw_fd(), output.as_raw_fd()] {
            fcntl(fd, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
        }
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            if Instant::now() >= end {
                return Err(invalid("Native Party audio did not become ready"));
            }
            if matches!(owner.poll()?, Some(Event::Ready)) {
                return Ok(owner);
            }
            thread::sleep(IO_TICK);
        }
    }

    fn send(&mut self, message: Value) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(&message)
            .map_err(|_| invalid("Could not encode private Party audio input"))?;
        if bytes.len() + 1 >= FRAME_CAP {
            return Err(invalid("Private Party audio input is too large"));
        }
        bytes.push(b'\n');
        let stdin = self
            .child
            .stdin
            .as_mut()
            .ok_or_else(|| invalid("Party audio process is closed"))?;
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut sent = 0;
        while sent < bytes.len() {
            if Instant::now() >= deadline {
                return Err(invalid("Party audio process did not accept input"));
            }
            match stdin.write(&bytes[sent..]) {
                Ok(n) if n > 0 => sent += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(IO_TICK),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                _ => return Err(invalid("Party audio process is closed")),
            }
        }
        Ok(())
    }

    fn event(&mut self) -> io::Result<Option<Event>> {
        let mut buffer = [0; 8192];
        if !self.pending.contains(&b'\n') {
            let stdout = self
                .child
                .stdout
                .as_mut()
                .ok_or_else(|| invalid("Party audio process is closed"))?;
            match stdout.read(&mut buffer) {
                Ok(0) => return Err(invalid("Party audio process disconnected")),
                Ok(n) => self.pending.extend_from_slice(&buffer[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    return Ok(None)
                }
                Err(_) => return Err(invalid("Party audio process could not be read")),
            }
        }
        let end = self.pending.iter().position(|b| *b == b'\n');
        if end.unwrap_or(self.pending.len()) >= FRAME_CAP {
            return Err(invalid("Private Party audio reply is too large"));
        }
        let Some(end) = end else {
            return Ok(None);
        };
        let evt = decode(&self.pending[..end]);
        self.pending.drain(..=end);
        evt
    }

    pub(crate) fn poll(&mut self) -> io::Result<Option<Event>> {
        let Some(event) = self.event()? else {
            return Ok(None);
        };
        self.phase = match (&event, self.phase) {
            (Event::Ready, Phase::Boot) => Phase::Ready,
            (Event::Offer(_), Phase::OfferPending) => Phase::Offered,
            (Event::AnswerApplied, Phase::AnswerPending) => Phase::Negotiating,
            (Event::TransportReady, Phase::Negotiating) => Phase::Transport,
            (Event::Active, Phase::Activating) if self.relay_connected => Phase::Active,
            (Event::MicrophoneLost, Phase::Active) => Phase::Active,
            (
                Event::Track(_) | Event::Removed(_) | Event::Relay(_),
                phase @ (Phase::Negotiating | Phase::Transport | Phase::Activating | Phase::Active),
            ) => phase,
            (
                Event::Peer { .. } | Event::Microphone { .. },
                phase @ (Phase::Transport | Phase::Activating | Phase::Active),
            ) => phase,
            _ => {
                return Err(invalid(
                    "Party audio process returned an out-of-order reply",
                ))
            }
        };
        if let Event::Relay(Relay::Connected(on)) = &event {
            self.relay_connected = *on;
        }
        if let Event::Relay(Relay::Disconnect) = &event {
            self.relay_connected = false;
        }
        Ok(Some(event))
    }

    pub(crate) fn start(&mut self) -> io::Result<()> {
        self.advance(
            Phase::Ready,
            Phase::OfferPending,
            json!({"command":"start"}),
        )
    }
    pub(crate) fn use_answer(&mut self, answer: Answer) -> io::Result<()> {
        self.advance(
            Phase::Offered,
            Phase::AnswerPending,
            json!({"command":"answer","sdp":answer.sdp,"candidates":answer.candidates}),
        )
    }
    /// Called only after the coordinator verifies its own Party allocation.
    pub(crate) fn activate(&mut self) -> io::Result<()> {
        if !self.relay_connected {
            return Err(invalid("Xbox has not confirmed the voice relay"));
        }
        self.advance(
            Phase::Transport,
            Phase::Activating,
            json!({"command":"activate"}),
        )
    }
    fn advance(&mut self, expected: Phase, next: Phase, command: Value) -> io::Result<()> {
        if self.phase != expected {
            return Err(invalid(
                "Party audio command is not available in this phase",
            ));
        }
        self.send(command)?;
        self.phase = next;
        Ok(())
    }
    pub(crate) fn peer(&mut self, track: &Track, enabled: bool) -> io::Result<()> {
        if self.phase != Phase::Active || (enabled && !self.relay_connected) {
            return Err(invalid("Party audio is not active"));
        }
        self.send(json!({"command":"peer","mid":track.mid,"track":track.serial,"enabled":enabled}))
    }
    pub(crate) fn microphone(&mut self, on: bool) -> io::Result<()> {
        if self.phase != Phase::Active || (on && !self.relay_connected) {
            return Err(invalid("Party microphone is not available"));
        }
        self.send(json!({"command":"microphone","on":on}))
    }
    pub(crate) fn send_policy(&mut self, xuid: &str, allowed: bool, muted: bool) -> io::Result<()> {
        if !core_social::xuid(xuid)
            || !matches!(
                self.phase,
                Phase::Transport | Phase::Activating | Phase::Active
            )
        {
            return Err(invalid("Party voice policy cannot be sent"));
        }
        for (ty, content) in [
            (
                "BlockState",
                json!({"messageVersion":1,"blocked":!allowed,"xuid":xuid}),
            ),
            (
                "MuteState",
                json!({"messageVersion":1,"muted":!allowed||muted,"xuid":xuid}),
            ),
        ] {
            let text = json!({"type":ty,"channelVersion":1,"contentMessage":content.to_string()})
                .to_string();
            self.send(json!({"command":"control","text":text}))?;
        }
        Ok(())
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        // EOF closes media immediately. A stuck native library cannot leave an
        // independent audio child alive after the parent retires the session.
        self.child.stdin.take();
        let end = Instant::now() + Duration::from_millis(250);
        while Instant::now() < end {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => thread::sleep(IO_TICK),
                Err(_) => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn party_media_output_failure_reports_only_the_fixed_device_hint() {
        let error = decode(br#"{"event":"playback-unavailable"}"#)
            .err()
            .unwrap();
        assert!(output_unavailable(&error));
        assert_eq!(error.to_string(), OUTPUT_UNAVAILABLE);
        for frame in [
            br#"{"event":"playback-unavailable","device":"private"}"#.as_slice(),
            br#"{"event":"failed"}"#,
        ] {
            let error = decode(frame).err().unwrap();
            assert!(!output_unavailable(&error));
            assert!(!error.to_string().contains("system output device"));
        }
        assert!(crate::i18n::message("cs-CZ", OUTPUT_UNAVAILABLE).contains("výstupní zařízení"));
    }

    #[test]
    fn party_media_microphone_loss_is_a_fixed_local_event_not_a_control_reply() {
        assert!(matches!(
            decode(br#"{"event":"microphone-lost"}"#).unwrap(),
            Some(Event::MicrophoneLost)
        ));
        for frame in [
            br#"{"event":"microphone-lost","on":true}"#.as_slice(),
            br#"{"event":"microphone-lost","device":"private"}"#,
        ] {
            assert!(decode(frame).is_err());
        }
    }

    #[test]
    fn party_media_rejects_wrong_wire_versions_track_tokens_and_relay_shapes() {
        for command in [
            json!({"event":"ready","version":2}),
            json!({"event":"track","track":0,"mid":"0"}),
            json!({"event":"track","track":1,"mid":"../0"}),
            json!({"event":"ready","version":1,"unexpected":true}),
            json!({"event":"microphone","on":true,"ok":false}),
        ] {
            assert!(decode(command.to_string().as_bytes()).is_err());
        }
        let frame = |ty, content: Value| {
            json!({"channelVersion":1,"type":ty,"contentMessage":content.to_string()}).to_string()
        };
        assert_eq!(
            Relay::parse(&frame(
                "PeerAdded",
                json!({"xuid":"42","transportSinkId":"audio-1"})
            ))
            .unwrap(),
            Some(Relay::PeerAdded {
                xuid: "42".into(),
                mid: "audio-1".into()
            })
        );
        assert!(Relay::parse(&frame(
            "PeerAdded",
            json!({"xuid":"042","transportSinkId":"audio-1"})
        ))
        .is_err());
        assert!(Relay::parse(&frame(
            "PeerAdded",
            json!({"xuid":"42","transportSinkId":"a\u{0000}b"})
        ))
        .is_err());
        assert!(Relay::parse(&frame("Unimplemented", json!({})))
            .unwrap()
            .is_none());
    }

    #[test]
    fn party_media_parses_only_the_expected_relay_answer_and_projects_candidates() {
        let mut value = json!({"status":"success","sdpType":"answer","sdp":"v=0\r\ns=-\r\n","iceCandidates":[
            {"candidate":"a=candidate:1 1 UDP 1 192.0.2.5 1234 typ host","sdpMid":"0","unexpected":"not projected"},
            {"candidate":"a=end-of-candidates"} ]});
        let answer = Answer::from_relay(&value.to_string()).unwrap();
        assert_eq!(answer.sdp, "v=0\r\ns=-\r\n");
        assert_eq!(
            answer.candidates[0]["candidate"],
            "candidate:1 1 UDP 1 192.0.2.5 1234 typ host"
        );
        assert!(answer.candidates[0].get("unexpected").is_none());
        for bad in [json!("0"), json!(17), json!(-1)] {
            value["iceCandidates"][0]["sdpMLineIndex"] = bad;
            assert!(Answer::from_relay(&value.to_string()).is_err());
        }
        value["iceCandidates"][0]["sdpMLineIndex"] = json!(0);
        value["iceCandidates"][0]["candidate"] = "candidate:1\nextra".into();
        assert!(Answer::from_relay(&value.to_string()).is_err());
    }

    #[cfg(nexus_party_media)]
    #[test]
    fn party_media_executes_the_immutable_embedded_worker_and_reaps_it() {
        let sealed = embedded_file().unwrap();
        let seals = fcntl(sealed.as_raw_fd(), FcntlArg::F_GET_SEALS).unwrap();
        assert_eq!(
            seals & SealFlag::F_SEAL_WRITE.bits(),
            SealFlag::F_SEAL_WRITE.bits()
        );
        let mut worker = Media::spawn().unwrap();
        let proc = format!("/proc/{}", worker.child.id());
        assert!(fs::read_link(format!("{proc}/exe"))
            .unwrap()
            .to_str()
            .unwrap()
            .contains("memfd:nexus-party-media"));
        let environment = fs::read(format!("{proc}/environ")).unwrap();
        let mut names: Vec<_> = environment
            .split(|c| *c == 0)
            .filter(|s| !s.is_empty())
            .map(|s| s.split(|c| *c == b'=').next().unwrap())
            .collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                b"GST_REGISTRY".as_slice(),
                b"HOME",
                b"PULSE_BINARY",
                b"PULSE_SERVER",
                b"XDG_CACHE_HOME",
                b"XDG_CONFIG_HOME"
            ]
        );
        assert!(worker.microphone(true).is_err());
        assert!(worker.activate().is_err());
        worker.start().unwrap();
        assert!(worker.start().is_err());
        let end = Instant::now() + Duration::from_secs(5);
        let offer = loop {
            assert!(Instant::now() < end, "media worker did not return an offer");
            match worker.poll().unwrap() {
                Some(Event::Offer(sdp)) => break sdp,
                Some(_) => panic!("unexpected offer event"),
                None => thread::sleep(IO_TICK),
            }
        };
        assert_eq!(offer.matches("a=recvonly\r\n").count(), 15);
        assert_eq!(offer.matches("a=sendonly\r\n").count(), 1);
        assert!(offer.contains("m=application"));
        assert!(worker.microphone(true).is_err());
        let scratch = worker._scratch.path().to_owned();
        drop(worker);
        assert!(!Path::new(&proc).exists());
        assert!(!scratch.exists());
    }
}
