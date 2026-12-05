//! Owns one explicit Xbox Party allocation and one credential-free media process.
//! The worker has no renderer endpoint; its caller must keep the exact account
//! roles reserved until the remote operation settles.
use crate::{
    core_logout::Roles,
    core_party_media::{Answer, Event as MediaEvent, Media, Relay},
    core_party_privacy::{Change, Privacy, Probe},
    core_party_service::{invalid, Document, Member, PartyId, Service},
    core_party_signal::{self as signal, Notice},
    core_social,
};
use serde_json::Value;
use std::{
    io,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tungstenite::stream::MaybeTlsStream;

type Socket = signal::PartySocket<MaybeTlsStream<signal::OwnedIo>>;
const TICK: Duration = Duration::from_millis(15);
const CREATE_UNKNOWN: &str = "Xbox did not confirm whether a Party was created. Refresh the Party overview before trying again.";
const JOIN_UNKNOWN: &str =
    "Xbox did not confirm connecting to the selected Party. Refresh before trying again.";
const ACCEPT_UNKNOWN: &str =
    "Xbox did not confirm accepting this Party invitation. Refresh before trying again.";
const STALE_INVITE: &str =
    "This Party invitation expired, changed, or cannot be accepted while already in a Party.";
const STALE_EXISTING: &str = "That Xbox Party is no longer available. Refresh the Party overview.";
const LEAVE_UNKNOWN: &str =
    "Xbox did not confirm leaving this Party. Retry Leave to release the same session.";
const OWNER_CHANGED: &str =
    "The Xbox account changed. Audio stopped; no leave was sent through the new account.";
const CONNECTION_LOST: &str = "The Xbox Party voice connection stopped.";
fn voice_failure(error: io::Error) -> &'static str {
    if crate::core_party_media::output_unavailable(&error) {
        crate::core_party_media::OUTPUT_UNAVAILABLE
    } else {
        CONNECTION_LOST
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Scope {
    store: Option<String>,
    player: Option<String>,
}
impl Scope {
    pub(crate) fn observed(auth: &Value) -> Option<Self> {
        let roles = Roles::observed(auth)?;
        roles.active().then(|| Self {
            store: roles.store().map(str::to_owned),
            player: roles.player().map(str::to_owned),
        })
    }
    pub(crate) fn from_roles(args: &[Value]) -> Option<Self> {
        let roles = Roles::request(args)?;
        Some(Self {
            store: roles.store().map(str::to_owned),
            player: roles.player().map(str::to_owned),
        })
    }
    fn xbox(&self) -> &str {
        self.player
            .as_deref()
            .or(self.store.as_deref())
            .expect("validated Party scope")
    }
}

#[derive(Default, Clone)]
struct Control {
    stop: Arc<AtomicBool>,
    revoked: Arc<AtomicBool>,
}
impl Control {
    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire) || self.revoked()
    }
    fn revoked(&self) -> bool {
        self.revoked.load(Ordering::Acquire)
    }
    fn leave(&self) {
        self.stop.store(true, Ordering::Release);
    }
    fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
        self.leave();
    }
    fn check(&self, deadline: Instant) -> io::Result<()> {
        if self.stopping() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Xbox Party connection cancelled",
            ));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Xbox Party did not connect in time",
            ));
        }
        Ok(())
    }
}

pub(crate) enum Update {
    Connected {
        own: String,
        owner: Option<String>,
        members: Vec<Member>,
    },
    Members {
        owner: Option<String>,
        members: Vec<Member>,
    },
    Microphone {
        on: bool,
        ok: bool,
    },
    MicrophoneLost,
    PeerMuted {
        xuid: String,
        muted: bool,
        ok: bool,
    },
    Invitation {
        confirmed: bool,
    },
    Leaving,
}

enum Command {
    Microphone(bool),
    MutePeer { xuid: String, muted: bool },
    Invite(String),
}

pub(crate) struct End {
    pub(crate) error: Option<&'static str>,
    /// Bound to the exact captured roles. May only be used for an explicit retry.
    pub(crate) retained: Option<PartyId>,
}

pub(crate) struct Session {
    pub(crate) scope: Scope,
    control: Control,
    updates: mpsc::Receiver<Update>,
    commands: mpsc::SyncSender<Command>,
    worker: Option<JoinHandle<End>>,
}
pub(crate) enum Entry {
    Create,
    Existing(String),
    Invitation(String),
}
enum Target {
    Create,
    Existing(PartyId),
    Invitation(core_social::PartyInvite),
}
impl Session {
    pub(crate) fn start(profile: &Path, scope: Scope, entry: Entry) -> io::Result<Self> {
        if !crate::core_party_media::built() {
            return Err(invalid("Native Party audio is not available in this build"));
        }
        let profile = profile.to_owned();
        let worker_scope = scope.clone();
        Self::launch(scope, move |control, updates, commands| {
            let Ok(service) = Service::new(&profile, worker_scope.xbox()) else {
                return End {
                    error: Some("The pinned Xbox Party SDK is unavailable."),
                    retained: None,
                };
            };
            let mut owned = None;
            let result = connect(
                &profile,
                worker_scope.xbox(),
                &service,
                &control,
                &mut owned,
                entry,
            )
            .and_then(|mut live| {
                run_live(&mut live, &service, &control, &updates, commands).map_err(voice_failure)
            }); // drop media and close the socket BEFORE any leave request
            let failure = match result {
                Ok(LiveExit::Requested) => None,
                Ok(LiveExit::Kicked) => {
                    owned = None;
                    Some("Xbox removed you from the Party.")
                }
                Err(error @ (CREATE_UNKNOWN | JOIN_UNKNOWN | ACCEPT_UNKNOWN)) => Some(error),
                Err(_) if control.stopping() => None,
                Err(error) => Some(error),
            };
            if owned.is_some() && !control.revoked() {
                let _ = updates.send(Update::Leaving);
            }
            retire(owned, &control, failure, |id| {
                service.leave(id, || control.revoked())
            })
        })
    }
    pub(crate) fn leave_existing(profile: &Path, scope: Scope, key: String) -> io::Result<Self> {
        let profile = profile.to_owned();
        let worker_scope = scope.clone();
        Self::launch(scope, move |control, updates, _| {
            let service = Service::new(&profile, worker_scope.xbox());
            let selected = service
                .as_ref()
                .ok()
                .and_then(|service| service.existing(&key, || control.stopping()).ok());
            if control.stopping() {
                return End {
                    error: None,
                    retained: None,
                };
            }
            let (Some(selected), Ok(service)) = (selected, service) else {
                return End {
                    error: Some(STALE_EXISTING),
                    retained: None,
                };
            };
            let _ = updates.send(Update::Leaving);
            retire(Some(selected), &control, None, |id| {
                service.leave(id, || control.revoked())
            })
        })
    }
    pub(crate) fn retry_leave(profile: &Path, scope: Scope, id: PartyId) -> io::Result<Self> {
        let profile = profile.to_owned();
        let worker_scope = scope.clone();
        Self::launch(scope, move |control, updates, _| {
            let _ = updates.send(Update::Leaving);
            retire(Some(id), &control, None, |id| {
                Service::new(&profile, worker_scope.xbox())?.leave(id, || control.revoked())
            })
        })
    }
    fn launch(
        scope: Scope,
        work: impl FnOnce(Control, mpsc::Sender<Update>, mpsc::Receiver<Command>) -> End
            + Send
            + 'static,
    ) -> io::Result<Self> {
        let control = Control::default();
        let shared = control.clone();
        let (update_tx, updates) = mpsc::channel();
        let (commands, command_rx) = mpsc::sync_channel(2);
        let worker = thread::Builder::new()
            .name("nexus-xbox-party".into())
            .spawn(move || work(shared, update_tx, command_rx))?;
        Ok(Self {
            scope,
            control,
            updates,
            commands,
            worker: Some(worker),
        })
    }
    pub(crate) fn leave(&self) {
        self.control.leave();
    }
    pub(crate) fn revoke(&self) {
        self.control.revoke();
    }
    pub(crate) fn microphone(&self, on: bool) -> io::Result<()> {
        self.command(Command::Microphone(on))
    }
    pub(crate) fn mute_peer(&self, xuid: &str, muted: bool) -> io::Result<()> {
        if !core_social::xuid(xuid) {
            return Err(invalid("Choose a current Party member"));
        }
        self.command(Command::MutePeer {
            xuid: xuid.into(),
            muted,
        })
    }
    pub(crate) fn invite(&self, peer: &str) -> io::Result<()> {
        if !core_social::xuid(peer) {
            return Err(invalid("Choose an Xbox friend"));
        }
        self.command(Command::Invite(peer.into()))
    }
    fn command(&self, command: Command) -> io::Result<()> {
        if self.control.stopping() {
            return Err(invalid("The Xbox Party is closing"));
        }
        self.commands
            .try_send(command)
            .map_err(|_| invalid("The Party audio control is busy"))
    }
    pub(crate) fn poll(&self) -> Option<Update> {
        self.updates.try_recv().ok()
    }
    pub(crate) fn is_finished(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
    }
    pub(crate) fn finish(mut self) -> End {
        assert!(
            self.is_finished(),
            "do not block Core on the network worker"
        );
        self.worker.take().unwrap().join().unwrap_or(End {
            error: Some(CONNECTION_LOST),
            retained: None,
        })
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.control.leave();
    }
}

fn retire(
    owned: Option<PartyId>,
    control: &Control,
    failure: Option<&'static str>,
    leave: impl FnOnce(&PartyId) -> io::Result<()>,
) -> End {
    if control.revoked() {
        return End {
            error: Some(OWNER_CHANGED),
            retained: None,
        };
    }
    let Some(id) = owned else {
        return End {
            error: failure,
            retained: None,
        };
    };
    let outcome = leave(&id);
    if control.revoked() {
        End {
            error: Some(OWNER_CHANGED),
            retained: None,
        }
    } else if outcome.is_ok() {
        End {
            error: failure,
            retained: None,
        }
    } else {
        End {
            error: Some(LEAVE_UNKNOWN),
            retained: Some(id),
        }
    }
}

// In-flight creates are not interrupted by a user's Leave. Capture the exact
// confirmed ID first so the caller can retire it even if media never connects.
fn allocate(
    owned: &mut Option<PartyId>,
    control: &Control,
    xuid: &str,
    target: &Target,
    create: impl FnOnce() -> io::Result<Document>,
) -> Result<Document, &'static str> {
    if control.stopping() {
        return Err(CONNECTION_LOST);
    }
    let unknown = match target {
        Target::Create => CREATE_UNKNOWN,
        Target::Existing(_) => JOIN_UNKNOWN,
        Target::Invitation(_) => ACCEPT_UNKNOWN,
    };
    let doc = create().map_err(|_| unknown)?;
    if control.revoked() {
        return Err(OWNER_CHANGED);
    }
    if !doc.has_member(xuid)
        || match target {
            Target::Existing(id) => doc.id != *id,
            Target::Create => doc.owner.as_deref().is_some_and(|owner| owner != xuid),
            Target::Invitation(_) => false,
        }
    {
        return Err(unknown);
    }
    *owned = Some(doc.id.clone());
    if control.stopping() {
        return Err(CONNECTION_LOST);
    }
    Ok(doc)
}

struct Live {
    media: Media,
    socket: Socket,
    document: Document,
    pending_media: Vec<MediaEvent>,
    pending_roster: Option<u64>,
}

type SetupResult<T> = Result<T, &'static str>;
fn connect(
    profile: &Path,
    owner: &str,
    service: &Service,
    control: &Control,
    owned: &mut Option<PartyId>,
    entry: Entry,
) -> SetupResult<Live> {
    let mut media = Media::spawn().map_err(|_| "Native Party audio could not start.")?;
    media
        .start()
        .map_err(|_| "Native Party audio could not prepare an offer.")?;
    let deadline = Instant::now() + Duration::from_secs(8);
    let offer = loop {
        control.check(deadline).map_err(|_| CONNECTION_LOST)?;
        match media.poll().map_err(|_| CONNECTION_LOST)? {
            Some(MediaEvent::Offer(offer)) => break offer,
            Some(_) => return Err(CONNECTION_LOST),
            None => thread::sleep(TICK),
        }
    };
    let mut socket = signal::open(profile, owner, control.stop.clone())
        .map_err(|_| "Could not connect to Xbox Party notifications.")?;
    let identity = &socket.identity;
    let target = match entry {
        Entry::Create => Target::Create,
        Entry::Existing(key) => Target::Existing(
            service
                .existing(&key, || control.stopping())
                .map_err(|_| STALE_EXISTING)?,
        ),
        Entry::Invitation(key) => Target::Invitation(
            service
                .invitation(&key, &identity.xuid, || control.stopping())
                .map_err(|_| STALE_INVITE)?,
        ),
    };
    let mut doc = allocate(owned, control, &identity.xuid, &target, || match &target {
        Target::Create => service.create(&offer, identity, || control.revoked()),
        Target::Existing(id) => service.join(id, &offer, identity, || control.revoked()),
        Target::Invitation(invite) => {
            service.accept(invite, &offer, identity, || control.revoked())
        }
    })?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let answer = loop {
        control
            .check(deadline)
            .map_err(|_| "Xbox did not provide a Party relay connection.")?;
        if let Some(answer) = doc.answer.take() {
            break Answer::from_relay(&answer)
                .map_err(|_| "Xbox returned an invalid Party relay answer.")?;
        }
        let retry = Instant::now() + Duration::from_millis(900);
        while Instant::now() < retry {
            control.check(deadline).map_err(|_| CONNECTION_LOST)?;
            thread::sleep(TICK);
        }
        doc = service
            .get(
                &doc.id,
                deadline.saturating_duration_since(Instant::now()),
                || control.stopping(),
            )
            .map_err(|_| "Xbox did not return the newly created Party.")?;
        if !doc.has_member(&identity.xuid) {
            return Err("Xbox did not verify local Party membership.");
        }
    };
    socket
        .bind_party(doc.id.as_str(), doc.change)
        .map_err(|_| CONNECTION_LOST)?;
    media.use_answer(answer).map_err(|_| CONNECTION_LOST)?;
    let (mut local, mut relay, mut activating) = (false, false, false);
    let mut peers = Vec::new();
    let mut pending_roster = None;
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        control.check(deadline).map_err(|_| CONNECTION_LOST)?;
        while let Some(event) = media.poll().map_err(voice_failure)? {
            control.check(deadline).map_err(|_| CONNECTION_LOST)?;
            match event {
                MediaEvent::TransportReady => local = true,
                MediaEvent::Relay(Relay::Connected(on)) => relay = on,
                MediaEvent::Relay(Relay::Disconnect) => return Err(CONNECTION_LOST),
                MediaEvent::Active if local && relay && activating => {
                    return Ok(Live {
                        media,
                        socket,
                        document: doc,
                        pending_media: peers,
                        pending_roster,
                    })
                }
                event @ (MediaEvent::Track(_) | MediaEvent::Removed(_) | MediaEvent::Relay(_))
                    if peers.len() < 48 =>
                {
                    peers.push(event)
                }
                MediaEvent::AnswerApplied => (),
                _ => return Err(CONNECTION_LOST),
            }
            if local && relay && !activating {
                media.activate().map_err(|_| CONNECTION_LOST)?;
                activating = true;
            }
        }
        match socket.poll().map_err(|_| CONNECTION_LOST)? {
            Some(Notice::Kicked) => {
                *owned = None;
                return Err("Xbox removed you from the Party.");
            }
            Some(Notice::Changed(version)) => pending_roster = Some(version),
            None => (),
        }
    }
}

enum LiveExit {
    Requested,
    Kicked,
}
fn apply(media: &mut Media, changes: Vec<Change>, control: &Control) -> io::Result<()> {
    for change in changes {
        if control.stopping() {
            return Err(invalid(CONNECTION_LOST));
        }
        change.apply(media)?;
    }
    Ok(())
}

fn media_changes(event: MediaEvent, privacy: &mut Privacy) -> io::Result<Vec<Change>> {
    match event {
        MediaEvent::Track(track) => privacy.add_track(track),
        MediaEvent::Removed(track) => Ok(privacy.remove_track(&track)),
        MediaEvent::Relay(Relay::PeerAdded { xuid, mid }) => privacy.add_peer(xuid, mid),
        MediaEvent::Relay(Relay::PeerRemoved(xuid)) => Ok(privacy.remove_peer(&xuid)),
        MediaEvent::Relay(Relay::PrivacyChanged) => Ok(privacy.refresh()),
        MediaEvent::Relay(Relay::Disconnect | Relay::Connected(false)) => {
            Err(invalid(CONNECTION_LOST))
        }
        _ => Ok(Vec::new()),
    }
}

// One cancellable network worker for the active session. Media, account
// revocation and local mute do not wait for SDK requests on the audio loop.
enum ReadRequest {
    Policy(Probe),
    Roster,
    Invite(String),
}
enum ReadReply {
    Policy(Probe, bool),
    Roster(io::Result<Document>),
    Invite(bool),
}

fn run_live(
    live: &mut Live,
    service: &Service,
    control: &Control,
    updates: &mpsc::Sender<Update>,
    commands: mpsc::Receiver<Command>,
) -> io::Result<LiveExit> {
    let (jobs, rx) = mpsc::sync_channel(1);
    let (tx, replies) = mpsc::sync_channel(1);
    let id = live.document.id.clone();
    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            let (rx, tx) = (rx, tx);
            let cancelled = || control.stopping() || stop.load(Ordering::Acquire);
            while !cancelled() {
                let Ok(query) = rx.recv() else {
                    break;
                };
                if cancelled() {
                    break;
                }
                let reply = match query {
                    ReadRequest::Policy(probe) => {
                        let allowed = service
                            .voice_allowed(&probe.xuid, cancelled)
                            .unwrap_or(false);
                        ReadReply::Policy(probe, allowed)
                    }
                    ReadRequest::Roster => {
                        ReadReply::Roster(service.get(&id, Duration::from_secs(8), cancelled))
                    }
                    ReadRequest::Invite(peer) => {
                        ReadReply::Invite(service.invite(&id, &peer, cancelled).is_ok())
                    }
                };
                if cancelled() || tx.try_send(reply).is_err() {
                    break;
                }
            }
        });
        let outcome = serve_live(live, control, updates, commands, &jobs, &replies);
        stop.store(true, Ordering::Release);
        drop(jobs);
        outcome
    })
}

fn served_roster_owner(doc: &Document) -> Option<String> {
    if let Some(owner) = &doc.owner {
        return doc.has_member(owner).then(|| owner.clone());
    }
    let mut candidates = doc
        .members
        .iter()
        .filter(|member| member.role.as_deref() == Some("owner"));
    let candidate = candidates.next()?;
    candidates.next().is_none().then(|| candidate.xuid.clone())
}

fn serve_live(
    live: &mut Live,
    control: &Control,
    updates: &mpsc::Sender<Update>,
    commands: mpsc::Receiver<Command>,
    jobs: &mpsc::SyncSender<ReadRequest>,
    replies: &mpsc::Receiver<ReadReply>,
) -> io::Result<LiveExit> {
    if control.stopping() {
        return Ok(LiveExit::Requested);
    }
    let own = live.socket.identity.xuid.clone();
    let mut privacy = Privacy::new(&own, &live.document.members);
    for event in std::mem::take(&mut live.pending_media) {
        let changes = media_changes(event, &mut privacy)?;
        apply(&mut live.media, changes, control)?;
    }
    if updates
        .send(Update::Connected {
            own: own.clone(),
            owner: served_roster_owner(&live.document),
            members: live.document.members.clone(),
        })
        .is_err()
    {
        return Ok(LiveExit::Requested);
    }
    let mut mic_pending: Option<Instant> = None;
    let mut read_pending = false;
    let mut invitation: Option<String> = None;
    let mut roster_needed = live.pending_roster.take();
    if roster_needed.is_some() {
        apply(&mut live.media, privacy.suspend_roster(), control)?;
    }
    let mut policy_recheck = Instant::now() + Duration::from_secs(60);
    loop {
        if control.stopping() {
            return Ok(LiveExit::Requested);
        }
        // Process revocations and current media mappings BEFORE any SDK reply.
        match live.socket.poll()? {
            Some(Notice::Kicked) => return Ok(LiveExit::Kicked),
            Some(Notice::Changed(version))
                if live.document.change.is_none_or(|current| version > current) =>
            {
                roster_needed = Some(version);
                apply(&mut live.media, privacy.suspend_roster(), control)?;
            }
            _ => (),
        }
        if control.stopping() {
            return Ok(LiveExit::Requested);
        }
        for _ in 0..32 {
            let Some(event) = live.media.poll()? else {
                break;
            };
            match event {
                MediaEvent::Microphone { on, ok } if mic_pending.is_some() => {
                    mic_pending = None;
                    if updates.send(Update::Microphone { on, ok }).is_err() {
                        return Ok(LiveExit::Requested);
                    }
                }
                MediaEvent::Microphone { .. } => return Err(invalid(CONNECTION_LOST)),
                MediaEvent::MicrophoneLost => {
                    // This is not the reply to a pending mute/unmute. The
                    // helper has already cut capture; keep the control ordered.
                    if updates.send(Update::MicrophoneLost).is_err() {
                        return Ok(LiveExit::Requested);
                    }
                }
                event => apply(
                    &mut live.media,
                    media_changes(event, &mut privacy)?,
                    control,
                )?,
            }
        }
        if Instant::now() >= policy_recheck {
            policy_recheck = Instant::now() + Duration::from_secs(60);
            apply(&mut live.media, privacy.refresh(), control)?;
        }
        if mic_pending.is_some_and(|end| Instant::now() >= end) {
            return Err(invalid(CONNECTION_LOST));
        }
        if mic_pending.is_none() {
            match commands.try_recv() {
                Ok(Command::Microphone(on)) => {
                    if control.stopping() {
                        return Ok(LiveExit::Requested);
                    }
                    live.media.microphone(on)?;
                    mic_pending = Some(Instant::now() + Duration::from_secs(2));
                }
                Ok(Command::MutePeer { xuid, muted }) => {
                    let changes = privacy.mute(&xuid, muted);
                    let ok = changes.is_some();
                    if let Some(changes) = changes {
                        apply(&mut live.media, changes, control)?;
                    }
                    if updates.send(Update::PeerMuted { xuid, muted, ok }).is_err() {
                        return Ok(LiveExit::Requested);
                    }
                }
                Ok(Command::Invite(peer)) => {
                    if invitation.is_some() || peer == own || live.document.has_member(&peer) {
                        if updates
                            .send(Update::Invitation { confirmed: false })
                            .is_err()
                        {
                            return Ok(LiveExit::Requested);
                        }
                    } else {
                        invitation = Some(peer);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => return Ok(LiveExit::Requested),
                Err(mpsc::TryRecvError::Empty) => (),
            }
        }
        if control.stopping() {
            return Ok(LiveExit::Requested);
        }
        match replies.try_recv() {
            Ok(reply) => {
                read_pending = false;
                match reply {
                    ReadReply::Policy(probe, allowed) => {
                        apply(&mut live.media, privacy.reply(probe, allowed), control)?
                    }
                    ReadReply::Invite(confirmed) => {
                        if updates.send(Update::Invitation { confirmed }).is_err() {
                            return Ok(LiveExit::Requested);
                        }
                    }
                    ReadReply::Roster(reply) => {
                        let doc = reply?;
                        if !doc.has_member(&own) {
                            return Ok(LiveExit::Kicked);
                        }
                        if roster_needed
                            .is_some_and(|target| doc.change.is_none_or(|got| got < target))
                        {
                            return Err(invalid("Xbox returned an older Party roster"));
                        }
                        roster_needed = None;
                        apply(
                            &mut live.media,
                            privacy.accept_roster(&doc.members),
                            control,
                        )?;
                        let owner = served_roster_owner(&doc);
                        if (doc.members != live.document.members
                            || owner != served_roster_owner(&live.document))
                            && updates
                                .send(Update::Members {
                                    owner,
                                    members: doc.members.clone(),
                                })
                                .is_err()
                        {
                            return Ok(LiveExit::Requested);
                        }
                        live.document = doc;
                    }
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => return Err(invalid(CONNECTION_LOST)),
            Err(mpsc::TryRecvError::Empty) => (),
        }
        if !read_pending {
            let next = if roster_needed.is_some() {
                Some(ReadRequest::Roster)
            } else if let Some(peer) = invitation.take() {
                if live.document.has_member(&peer) {
                    if updates
                        .send(Update::Invitation { confirmed: false })
                        .is_err()
                    {
                        return Ok(LiveExit::Requested);
                    }
                    None
                } else {
                    Some(ReadRequest::Invite(peer))
                }
            } else {
                privacy.next_probe().map(ReadRequest::Policy)
            };
            if let Some(next) = next {
                jobs.try_send(next).map_err(|_| invalid(CONNECTION_LOST))?;
                read_pending = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn allocated(xuid: &str) -> Document {
        Document {
            id: PartyId::parse(&json!("confirmed-party")).unwrap(),
            owner: Some(xuid.into()),
            members: vec![Member {
                xuid: xuid.into(),
                role: Some("owner".into()),
            }],
            change: Some(1),
            answer: None,
        }
    }
    #[test]
    fn party_roster_owner_requires_current_membership_or_unique_verified_role() {
        let mut doc = allocated("42");
        doc.members.push(Member {
            xuid: "43".into(),
            role: None,
        });
        assert_eq!(served_roster_owner(&doc).as_deref(), Some("42"));
        doc.owner = Some("43".into());
        assert_eq!(served_roster_owner(&doc).as_deref(), Some("43"));
        doc.owner = Some("99".into());
        assert_eq!(served_roster_owner(&doc), None);
        doc.owner = None;
        assert_eq!(served_roster_owner(&doc).as_deref(), Some("42"));
        doc.members[1].role = Some("owner".into());
        assert_eq!(served_roster_owner(&doc), None);
    }

    #[test]
    fn party_session_late_create_after_user_leave_retires_the_exact_owned_id_once() {
        let control = Control::default();
        let mut owned = None;
        assert!(allocate(&mut owned, &control, "42", &Target::Create, || {
            control.leave();
            Ok(allocated("42"))
        })
        .is_err());
        let mut writes = 0;
        let end = retire(owned, &control, None, |id| {
            assert_eq!(id.as_str(), "confirmed-party");
            writes += 1;
            Ok(())
        });
        assert_eq!(writes, 1);
        assert!(end.error.is_none() && end.retained.is_none());
        assert!(
            allocate(&mut None, &control, "42", &Target::Create, || panic!(
                "early Leave must suppress allocation"
            ))
            .is_err()
        );
    }

    #[test]
    fn party_session_unconfirmed_leave_retains_only_the_current_scope_and_id() {
        let control = Control::default();
        let mut owned = None;
        assert!(allocate(&mut owned, &control, "42", &Target::Create, || Ok(
            allocated("43")
        ))
        .is_err());
        assert!(owned.is_none());
        allocate(&mut owned, &control, "42", &Target::Create, || {
            Ok(allocated("42"))
        })
        .unwrap();
        let end = retire(owned, &control, Some(CONNECTION_LOST), |_| {
            Err(invalid("fixture failed"))
        });
        assert_eq!(end.error, Some(LEAVE_UNKNOWN));
        assert_eq!(end.retained.as_ref().unwrap().as_str(), "confirmed-party");
        control.revoke();
        let end = retire(end.retained, &control, None, |_| {
            panic!("a replaced account must not send Leave")
        });
        assert_eq!(end.error, Some(OWNER_CHANGED));
        assert!(end.retained.is_none());
    }

    #[test]
    fn party_session_rejoin_captures_only_the_selected_active_party_even_with_another_owner() {
        let control = Control::default();
        let mut owned = None;
        let target = PartyId::parse(&json!("confirmed-party")).unwrap();
        let doc = || {
            let mut doc = allocated("42");
            doc.owner = Some("43".into());
            doc
        };
        let wrong = PartyId::parse(&json!("other-party")).unwrap();
        assert!(
            allocate(&mut owned, &control, "42", &Target::Existing(wrong), || Ok(
                doc()
            ))
            .is_err()
        );
        assert!(owned.is_none());
        assert!(allocate(
            &mut owned,
            &control,
            "42",
            &Target::Existing(target),
            || Ok(doc())
        )
        .is_ok());
        assert_eq!(owned.as_ref().unwrap().as_str(), "confirmed-party");
    }

    #[test]
    fn party_session_same_player_with_distinct_store_is_not_the_same_owner() {
        let snapshot =
            |store| json!({"running":false,"stored":true,"username":store,"player":"same-player"});
        let scope = Scope::observed(&snapshot("store-one")).unwrap();
        assert_eq!(scope.xbox(), "same-player");
        assert_ne!(Some(scope.clone()), Scope::observed(&snapshot("store-two")));
        assert_eq!(
            Some(scope),
            Scope::from_roles(&[json!("store-one"), json!("same-player")])
        );
        let mut busy = snapshot("store-one");
        busy["running"] = true.into();
        assert!(Scope::observed(&busy).is_none());
    }
}
