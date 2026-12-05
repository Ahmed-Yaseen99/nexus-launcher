//! System-triggered, read-only previews scoped to the current owned game and Xbox account.
use super::{overlay_text, Controller, Scope, Value};
use crate::domain::json::{Fields, Json};
use crate::native_overlay::{AvatarPixels, Notice, NoticeKind, NoticeWorker};
use crate::{generated::App, wire::Wire};
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

const MAX_SEEN: usize = 512;
const MAX_QUEUE: usize = 4;
const MAX_LOOKUPS: usize = 32;
const LOOKUP_WAIT: Duration = Duration::from_secs(2);
const AVATAR_WAIT: Duration = Duration::from_millis(850);
const LOOKUP_RETRY: Duration = Duration::from_secs(30);
pub(in crate::controller) const NOTICE_SENDER: &str = "notification-sender";
#[path = "controller_overlay_achievements.rs"]
mod achievements;
pub(crate) use achievements::AchievementNotices;
pub(crate) const NOTICE_ACHIEVEMENTS:&str="game-notice-achievements";
struct SenderRequest {
    id: String,
    peer: String,
    expires: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    Incoming(String),
    Message { peer: String, id: String },
    Achievement(AchievementKey),
}
impl Key {
    fn achievement(&self) -> Option<&AchievementKey> {
        match self {
            Self::Achievement(key) => Some(key),
            _ => None,
        }
    }
}
/// Exact owned session an achievement card belongs to. The card is withdrawn
/// when the operation, game or player is no longer current.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct AchievementKey {
    pub(super) operation: String,
    pub(super) game: String,
    pub(super) player: String,
    pub(super) id: String,
}
#[derive(Default)]
pub(crate) struct GameNotices {
    owner: Option<Scope>,
    since: Option<DateTime<Utc>>,
    inbox_request: Option<String>,
    seen: HashSet<Key>,
    sender_names: HashMap<String, String>,
    sender_avatars: HashMap<String, String>,
    avatar_wait: Option<(Key, Instant)>,
    sender_attempted: HashMap<String, Instant>,
    sender_request: Option<SenderRequest>,
    queued: VecDeque<(Key, Notice)>,
    worker: Option<NoticeWorker>,
    showing: Option<Key>,
    show: bool,
}
impl GameNotices {
    fn reset(&mut self, owner: Option<Scope>) {
        if let Some(worker) = &self.worker {
            worker.stop();
        }
        self.showing = None;
        self.since = owner.as_ref().map(|_| Utc::now());
        self.owner = owner;
        self.inbox_request = None;
        self.seen.clear();
        self.sender_names.clear();
        self.sender_avatars.clear();
        self.avatar_wait = None;
        self.sender_attempted.clear();
        self.sender_request = None;
        self.queued.clear();
        self.show = false;
    }
    pub(crate) fn owns_invite(&self, id: &str) -> bool {
        let same = |key: &Key| matches!(key, Key::Incoming(current) if current == id);
        self.showing.as_ref().is_some_and(same)
            || (self.show && self.queued.iter().any(|(key, _)| same(key)))
    }
    fn record(&mut self, key: Key, notice: Notice) {
        if self.seen.len() >= MAX_SEEN || !self.seen.insert(key.clone()) || !self.show {
            return;
        }
        if self.queued.len() >= MAX_QUEUE {
            // An invitation is the most important card. An achievement follows
            // it and may displace an ordinary message; a message never
            // displaces either.
            if notice.kind == NoticeKind::Invitation {
                if let Some(i) = self
                    .queued
                    .iter()
                    .rposition(|(_, item)| item.kind == NoticeKind::Message)
                    .or_else(||self.queued.iter().rposition(|(_,item)|matches!(item.kind,NoticeKind::Achievement {..})))
                {
                    self.queued.remove(i);
                } else {
                    return;
                }
            } else if matches!(notice.kind, NoticeKind::Achievement { .. }) {
                if let Some(i) = self
                    .queued
                    .iter()
                    .rposition(|(_, item)| item.kind == NoticeKind::Message)
                {
                    self.queued.remove(i);
                } else {
                    return;
                }
            } else {
                return;
            }
        }
        if notice.kind == NoticeKind::Invitation {
            // Runtime-delivered invitations also outrank queued achievements.
            let index = self
                .queued
                .iter()
                .position(|(_, row)| row.kind != NoticeKind::Invitation)
                .unwrap_or(self.queued.len());
            self.queued.insert(index, (key, notice));
        } else if matches!(notice.kind, NoticeKind::Achievement { .. }) {
            // Achievements come after any invitation but before plain messages.
            let index = self
                .queued
                .iter()
                .position(|(_, row)| row.kind == NoticeKind::Message)
                .unwrap_or(self.queued.len());
            self.queued.insert(index, (key, notice));
        } else {
            self.queued.push_back((key, notice));
        }
    }
}

fn owner(snapshot: &Json) -> Option<Scope> {
    if snapshot.child("gameOperation")?.flag("offline") != Some(false) {
        return None;
    }
    Scope::current(snapshot)
}
// Remote data is never a link or markup. Keep the preview to natural plain
// text, excluding control and explicit bidi layout commands.
pub(super) fn preview(text: &str, limit: usize) -> String {
    let bounded:String=text.chars().take(2048).map(|c|if c.is_control(){' '}else{c})
        .filter(|c| !matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')).collect();
    let mut result = String::new();
    let mut remaining = limit;
    for word in bounded.split_whitespace() {
        if remaining == 0 {
            result.push('…');
            break;
        }
        if !result.is_empty() {
            result.push(' ');
            remaining -= 1;
        }
        let mut letters = word.chars();
        for ch in letters.by_ref().take(remaining) {
            result.push(ch);
            remaining -= 1;
        }
        if letters.next().is_some() {
            if result.ends_with(' ') {
                result.pop();
            }
            result.push('…');
            break;
        }
    }
    result
}
fn display_name(raw: &str) -> Option<String> {
    let name = preview(raw, 56);
    (!matches!(name.as_str(), "" | "Xbox player")).then_some(name)
}
fn incoming_message(
    row: &Value,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Option<(&str, &str, String)> {
    if row["type"] != "OneToOne" || row["unread"] != true {
        return None;
    }
    let peers = row["participants"].as_array().filter(|p| p.len() == 1)?;
    let peer = peers[0]
        .as_str()
        .filter(|peer| crate::core_social::xuid(peer))?;
    let last = &row["lastMessage"];
    if last["mine"] != false || last["hidden"] != false || last["sender"].as_str() != Some(peer) {
        return None;
    }
    let time = DateTime::parse_from_rfc3339(last["timestamp"].as_str()?)
        .ok()?
        .with_timezone(&Utc);
    if time < since || time > now + chrono::TimeDelta::seconds(30) {
        return None;
    }
    let id = last["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control))?;
    let body = preview(last["text"].as_str()?, 180);
    (!body.is_empty()).then_some((peer, id, body))
}

impl Controller {
    pub(crate) fn check_game_notice_scope(&mut self) {
        if self.game_notices.owner.is_some() && self.game_notices.owner != owner(&self.snapshot) {
            self.game_notices.reset(None);
        }
        // Achievement baselines are bound to an exact operation/game/player, so
        // they reset independently of the display-only notice scope above.
        self.check_achievement_notice_scope();
    }
    pub(crate) fn game_notice_inbox_due(&self) -> bool {
        self.guide_display.status.supported()
            && self.game_notices.owner.is_some()
            && self.game_notices.owner == owner(&self.snapshot)
    }
    pub(crate) fn bind_game_notice_inbox(&mut self, request: &str) {
        if self.game_notice_inbox_due() {
            self.game_notices.inbox_request = Some(request.into());
        }
    }
    pub(crate) fn receive_game_notice_inbox(&mut self, request: &str, rows: &Value) {
        if self.game_notices.inbox_request.as_deref() != Some(request) {
            return;
        }
        self.game_notices.inbox_request = None;
        if !self.game_notice_inbox_due() {
            return;
        }
        let Some(since) = self.game_notices.since else {
            return;
        };
        let now = Utc::now();
        for row in rows.as_array().into_iter().flatten().take(100) {
            let Some((peer, id, body)) = incoming_message(row, since, now) else {
                continue;
            };
            if !self.message_notice_current(peer, id) {
                continue;
            }
            let known = self
                .notifications
                .friends
                .as_ref()
                .and_then(|rows| {
                    rows.items("")
                        .iter()
                        .find(|row| row.text("xuid") == Some(peer))
                })
                .and_then(|row| row.text("gamertag"));
            let sender = known
                .and_then(display_name)
                .or_else(|| self.game_notices.sender_names.get(peer).cloned())
                .or_else(|| row["gamertag"].as_str().and_then(display_name));
            self.game_notices.record(
                Key::Message {
                    peer: peer.into(),
                    id: id.into(),
                },
                Notice {
                    kind: NoticeKind::Message,
                    title: sender.unwrap_or_default(),
                    body,
                    avatar: None,
                },
            );
        }
    }
    fn message_notice_current(&self, peer: &str, id: &str) -> bool {
        !self.relationship_blocks_message(peer)
            && !self
                .notifications
                .reads
                .contains(&crate::notifications::message_key(peer, id))
    }
    fn discard_stale_message_notices(&mut self) {
        let still_current = |key: &Key| match key {
            Key::Message { peer, id } => self.message_notice_current(peer, id),
            _ => true,
        };
        if self
            .game_notices
            .showing
            .as_ref()
            .is_some_and(|key| !still_current(key))
        {
            if let Some(worker) = self.game_notices.worker.as_ref() {
                worker.stop();
            }
        }
        let mut queue = std::mem::take(&mut self.game_notices.queued);
        queue.retain(|(key, _)| match key {
            Key::Message { peer, id } => self.message_notice_current(peer, id),
            _ => true,
        });
        self.game_notices.queued = queue;
    }
    fn notice_peer<'a>(&'a self, key: &'a Key) -> Option<&'a str> {
        match key {
            Key::Message { peer, .. } => Some(peer),
            Key::Incoming(id) => self.game_invite_sender_peer(id),
            Key::Achievement(_) => None,
        }
    }
    /// An achievement card is valid only for the exact owned session that
    /// produced it: same launch operation, same installed game and the same
    /// signed-in Xbox player.
    fn achievement_notice_current(&self, card: &AchievementKey) -> bool {
        let Some(scope) = Scope::current(&self.snapshot) else { return false };
        let operation = self.snapshot.child("gameOperation");
        if !operation.is_some_and(|op|op.flag("offline")==Some(false) && op.flag("achievementNotices")==Some(true))
            || self.snapshot.child("connectivity").and_then(|op|op.text("state"))!=Some("online") {
            return false;
        }
        let player = scope.player.clone().or_else(|| scope.login.clone());
        scope.operation == card.operation
            && scope.game == card.game
            && player.as_deref() == Some(card.player.as_str())
    }
    fn notice_avatar_url(&self, peer: &str) -> Option<&str> {
        self.notifications.friends.as_ref().and_then(|rows| rows.items("").iter()
            .find(|row| row.text("xuid") == Some(peer)))
            .and_then(|row| row.text("avatarUrl")).filter(|url| crate::images::is_allowed(url))
            .or_else(|| self.game_notices.sender_avatars.get(peer).map(String::as_str))
    }
    /// Allow a short avatar fetch but never hold back the notification if a
    /// picture is missing, rejected, or the CDN is slow.
    fn prepare_notice_avatar(&mut self) -> bool {
        let Some((key, _)) = self.game_notices.queued.front() else { return true };
        let key = key.clone();
        let Some(peer) = self.notice_peer(&key).map(str::to_owned) else { return true };
        let url = self.notice_avatar_url(&peer).map(str::to_owned);
        let avatar = self.peek_avatar(url.as_deref()).and_then(|image| AvatarPixels::from_image(&image));
        if avatar.is_some() {
            if let Some((_, card)) = self.game_notices.queued.front_mut() { card.avatar = avatar; }
            return true;
        }
        if url.is_none() && !self.implemented("xbox-social-profile") { return true; }
        let at = Instant::now();
        if self.game_notices.avatar_wait.as_ref().is_none_or(|(waiting, _)| waiting != &key) {
            self.game_notices.avatar_wait = Some((key, at + AVATAR_WAIT));
        }
        self.game_notices.avatar_wait.as_ref().is_some_and(|(_, until)| at >= *until)
    }
    fn resolve_notice_sender(&mut self, peer: &str, name: Option<String>) {
        let verified = name.is_some();
        let title = name
            .unwrap_or_else(|| overlay_text(&self.lang, "New Xbox message", "Nová zpráva z Xboxu"));
        for (key, card) in &mut self.game_notices.queued {
            if matches!(key,Key::Message{peer: sender,..}if sender==peer)
                && (card.title.is_empty() || verified)
            {
                card.title = title.clone();
            }
        }
    }
    pub(in crate::controller) fn advance_game_notice_sender(&mut self, ui: &App, wire: &Wire) {
        if !self.game_notices.show || !self.game_notice_inbox_due() {
            return;
        }
        let now = Instant::now();
        if let Some(peer) = self
            .game_notices
            .sender_request
            .as_ref()
            .filter(|req| now >= req.expires)
            .map(|req| req.peer.clone())
        {
            // Do not delay this card, but keep response ownership. A slow valid
            // reply can name subsequent messages from this exact peer.
            self.resolve_notice_sender(&peer, None);
        }
        let Some((key, card)) = self.game_notices.queued.front() else { return };
        let Some(peer) = self.notice_peer(key) else { return };
        if (!card.title.is_empty() && self.notice_avatar_url(peer).is_some())
            || self
                .game_notices
                .sender_request
                .as_ref()
                .is_some_and(|req| now < req.expires)
        {
            return;
        }
        let peer = peer.to_owned();
        self.game_notices
            .sender_attempted
            .retain(|_, until| now < *until);
        if self.game_notices.sender_attempted.len() < MAX_LOOKUPS
            && self.game_notices.sender_names.len() < MAX_LOOKUPS
            && self.implemented("xbox-social-profile")
            && self.game_notices.sender_request.is_none()
            && !self
                .pending_labels
                .values()
                .any(|label| label == NOTICE_SENDER)
            && !self.game_notices.sender_attempted.contains_key(&peer)
        {
            self.game_notices
                .sender_attempted
                .insert(peer.clone(), now + LOOKUP_RETRY);
            if let Ok(id) = self.send(
                ui,
                wire,
                "xbox-social-profile",
                vec![serde_json::json!(peer)],
                NOTICE_SENDER,
            ) {
                self.game_notices.sender_request = Some(SenderRequest {
                    id,
                    peer,
                    expires: now + LOOKUP_WAIT,
                });
                return;
            }
        }
        self.resolve_notice_sender(&peer, None);
    }
    pub(in crate::controller) fn game_notice_sender_reply(
        &mut self,
        id: &str,
        ok: bool,
        result: &Value,
    ) {
        if !self
            .game_notices
            .sender_request
            .as_ref()
            .is_some_and(|req| req.id == id)
        {
            return;
        }
        let req = self.game_notices.sender_request.take().unwrap();
        if !self.game_notice_inbox_due() {
            return;
        }
        let verified = ok && result["xuid"].as_str() == Some(req.peer.as_str());
        let name = verified.then(|| result["gamertag"].as_str().and_then(display_name)).flatten();
        if verified && self.game_notices.sender_avatars.len() < MAX_LOOKUPS {
            if let Some(url) = result["avatarUrl"].as_str().filter(|url| crate::images::is_allowed(url)) {
                self.game_notices.sender_avatars.insert(req.peer.clone(), url.to_owned());
            }
        }
        if let Some(name) = name.as_ref() {
            self.game_notices
                .sender_names
                .insert(req.peer.clone(), name.clone());
        }
        self.resolve_notice_sender(&req.peer, name);
    }
    pub(crate) fn advance_game_notices(&mut self, connected: bool, launcher_foreground: bool) {
        let next = (connected && self.companion_note.is_empty())
            .then(|| owner(&self.snapshot))
            .flatten();
        if self.game_notices.owner != next {
            self.game_notices.reset(next);
            if self.game_notices.owner.is_some() {
                self.notifications.sync(&self.snapshot);
                self.notifications.next = Some(Instant::now());
            }
        }
        if self
            .game_notices
            .worker
            .as_ref()
            .is_some_and(NoticeWorker::presented)
            && matches!(self.game_notices.showing, Some(Key::Incoming(_)))
        {
            if let Some(Key::Incoming(id)) = self.game_notices.showing.take() {
                self.mark_game_notice_invite(&id);
            }
        }
        let supported = self.guide_display.status.supported();
        self.game_notices.show =
            supported && self.game_notices.owner.is_some() && !launcher_foreground;
        if !self.game_notices.show {
            self.game_notices.queued.clear();
            if let Some(worker) = &self.game_notices.worker {
                worker.stop();
            }
        }
        if self
            .game_notices
            .worker
            .as_ref()
            .is_some_and(NoticeWorker::finished)
        {
            let worker = self.game_notices.worker.take().unwrap();
            if let Some(Key::Incoming(id)) = self.game_notices.showing.take() {
                if worker.presented() {
                    self.mark_game_notice_invite(&id);
                }
            }
            if let Err(error) = worker.reap() {
                eprintln!("[nexus-game-notice] {error}");
            }
        }
        if !supported || self.game_notices.owner.is_none() {
            return;
        }
        self.discard_stale_message_notices();
        // An achievement card belongs to one exact owned session. It is
        // withdrawn if the game, operation or player moved on while it waited.
        if self.game_notices.showing.as_ref().and_then(Key::achievement).is_some_and(|card|!self.achievement_notice_current(card)) {
            if let Some(worker)=&self.game_notices.worker {worker.stop();}
        }
        let mut queued=std::mem::take(&mut self.game_notices.queued);
        queued.retain(|(key,_)|key.achievement().is_none_or(|card|self.achievement_notice_current(card)));
        self.game_notices.queued=queued;
        // Reuse the same authoritative, live invite rows that feed the Guide.
        let invites = self.game_notice_invites();
        self.game_notices.queued.retain(|(key, _)| {
            !matches!(key,Key::Incoming(id) if !invites.iter().any(|(current,_)| current == id))
        });
        for (id, sender) in invites {
            let title = display_name(&sender)
                .unwrap_or_else(|| overlay_text(&self.lang, "Xbox player", "Hráč Xboxu"));
            let Some(game) = super::super::game_invite_controller::game_title(&self.snapshot) else { continue };
            let body = self.lang.text_cs(
                &format!("Invited you to play {game}"),
                &format!("Zve tě do hry {game}"),
            );
            self.game_notices.record(
                Key::Incoming(id),
                Notice {
                    kind: NoticeKind::Invitation,
                    title,
                    body,
                    avatar: None,
                },
            );
        }
        if !self.game_notices.show || self.game_notices.worker.is_some(){return;}
        // An achievement card already carries its own title, so it never waits
        // behind a sender name lookup; only its icon may be awaited briefly.
        let achievement = self
            .game_notices
            .queued
            .front()
            .is_some_and(|(key, _)| matches!(key, Key::Achievement(_)));
        let ready = if achievement {
            self.prepare_achievement_avatar()
        } else {
            self.game_notices
                .queued
                .front()
                .is_some_and(|(_, row)| !row.title.is_empty())
                && self.prepare_notice_avatar()
        };
        if self.game_notices.show && self.game_notices.worker.is_none() && ready {
            self.game_notices.avatar_wait = None;
            if let Some((key, notice)) = self.game_notices.queued.pop_front() {
                let process = self
                    .snapshot
                    .child("gameOperation")
                    .and_then(|op| op.child("guideProcess"))
                    .and_then(crate::guide_process::GuideProcess::from_json);
                match NoticeWorker::start(notice, self.guide_display.status, process) {
                    Ok(worker) => {
                        self.game_notices.showing = Some(key);
                        self.game_notices.worker = Some(worker);
                    }
                    Err(error) => eprintln!("[nexus-game-notice] {error}"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn game(login: &str, op: &str) -> Value {
        json!({"gameOperation":{"kind":"launch","status":"running","id":op,"gameId":"fixture","offline":false},"auth":{"stored":true,"username":login,"player":"fixture-player"}})
    }
    fn inbox(id: &str) -> Value {
        json!([{"id":"fake-conversation","type":"OneToOne","participants":["123"],"gamertag":"Friend","unread":true,"lastMessage":{"id":id,"sender":"123","mine":false,"hidden":false,"timestamp":Utc::now().to_rfc3339(),"text":"Fixture\n line"}}])
    }
    fn fixture() -> Controller {
        let mut c = Controller::new(crate::i18n::Lang::new("en"));
        c.snapshot = Json::from_value(&game("fixture-store", "first"));
        c.guide_display.status = crate::native_overlay::DisplayCapability::Ready;
        c.game_notices.reset(owner(&c.snapshot));
        c.game_notices.show = true;
        c
    }
    #[test]
    fn game_notice_sender_lookup_pins_request_account_and_xuid() {
        let mut c = fixture();
        let mut rows = inbox("unlisted");
        rows[0]["gamertag"] = "Xbox player".into();
        rows[0]["lastMessage"]["text"] = "První řádek\nAhoj\u{202e} světe!".into();
        c.bind_game_notice_inbox("read-inbox");
        c.receive_game_notice_inbox("read-inbox", &rows);
        assert_eq!(c.game_notices.queued[0].1.body, "První řádek Ahoj světe!");
        assert!(c.game_notices.queued[0].1.title.is_empty());
        c.game_notices.sender_request = Some(SenderRequest {
            id: "request".into(),
            peer: "123".into(),
            expires: Instant::now() + LOOKUP_WAIT,
        });
        c.game_notice_sender_reply(
            "unrelated",
            true,
            &json!({"xuid":"123","gamertag":"Wrong request"}),
        );
        assert!(c.game_notices.queued[0].1.title.is_empty());
        c.game_notice_sender_reply(
            "request",
            true,
            &json!({"xuid":"123","gamertag":"Actual player#12","avatarUrl":"https://gamerpic.xboxlive.com/fixture.png"}),
        );
        assert_eq!(c.game_notices.queued[0].1.title, "Actual player#12");
        assert_eq!(c.notice_avatar_url("123"), Some("https://gamerpic.xboxlive.com/fixture.png"));
        assert!(c.notifications.reads.is_empty());
        rows[0]["lastMessage"]["id"] = "second".into();
        c.game_notices.sender_names.clear();
        c.bind_game_notice_inbox("second");
        c.receive_game_notice_inbox("second", &rows);
        c.game_notices.sender_request = Some(SenderRequest {
            id: "other-player".into(),
            peer: "123".into(),
            expires: Instant::now() + LOOKUP_WAIT,
        });
        c.game_notice_sender_reply(
            "other-player",
            true,
            &json!({"xuid":"999","gamertag":"Wrong player","avatarUrl":"https://gamerpic.xboxlive.com/wrong.png"}),
        );
        assert_eq!(c.notice_avatar_url("123"), Some("https://gamerpic.xboxlive.com/fixture.png"));
        assert!(c.notice_avatar_url("999").is_none());
        assert_eq!(c.game_notices.queued[1].1.title, "New Xbox message");
        assert!(c.game_notices.sender_names.is_empty());
        c.game_notices.sender_request = Some(SenderRequest {
            id: "outdated".into(),
            peer: "123".into(),
            expires: Instant::now() + LOOKUP_WAIT,
        });
        c.snapshot = Json::from_value(&game("new-store", "first"));
        c.check_game_notice_scope();
        c.game_notice_sender_reply(
            "outdated",
            true,
            &json!({"xuid":"123","gamertag":"Old account sender"}),
        );
        assert!(c.game_notices.queued.is_empty() && c.game_notices.sender_names.is_empty());
    }
    #[test]
    fn game_notice_late_verified_sender_is_cached_but_read_previews_are_discarded() {
        let mut c = fixture();
        let mut rows = inbox("first");
        rows[0]["gamertag"] = "Xbox player".into();
        c.bind_game_notice_inbox("first");
        c.receive_game_notice_inbox("first", &rows);
        c.game_notices.sender_request = Some(SenderRequest {
            id: "late".into(),
            peer: "123".into(),
            expires: Instant::now() - Duration::from_secs(1),
        });
        c.resolve_notice_sender("123", None);
        c.notifications
            .remember([crate::notifications::message_key("123", "first")]);
        c.discard_stale_message_notices();
        assert!(c.game_notices.queued.is_empty());
        c.game_notice_sender_reply(
            "late",
            true,
            &json!({"xuid":"123","gamertag":"Late verified name"}),
        );
        rows[0]["lastMessage"]["id"] = "second".into();
        c.bind_game_notice_inbox("second");
        c.receive_game_notice_inbox("second", &rows);
        assert_eq!(c.game_notices.queued[0].1.title, "Late verified name");
    }

    #[test]
    fn game_notice_body_is_bounded_plain_text() {
        assert_eq!(preview("\t A\n B \r C ", 10), "A B C");
        assert_eq!(preview("Červená louka", 7), "Červená…");
        assert!(preview(&"č".repeat(4096), 180).chars().count() <= 181);
    }

    #[test]
    fn game_notice_invite_routes_to_native_or_desktop_once() {
        let mut c = fixture();
        let id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
        let mut state = game("fixture-store", "first");
        state["games"] = json!([{"id":"fixture","title":"Inert game"}]);
        state["gameOperation"]["incomingInvites"] = json!([{"id":id,"sender":"Inert player","expires":Utc::now().timestamp_millis()+60000}]);
        c.snapshot = Json::from_value(&state);
        c.game_invites.sync(&c.snapshot);
        c.implemented.push(crate::core_game_invite::ACCEPT.into());
        let make = || Notice {
            kind: NoticeKind::Invitation,
            title: "Invitation".into(),
            body: "Test fixture".into(),
            avatar: None,
        };
        let mut desktop = 0;
        assert_eq!(c.game_notice_invites().len(), 1);
        c.game_notices.record(Key::Incoming(id.into()), make());
        c.notify_incoming_invites(|_, _| {
            desktop += 1;
            Some(5)
        });
        assert_eq!(desktop, 0);
        // Stopping a drawing worker does not release its route until it settles.
        c.game_notices.queued.clear();
        c.game_notices.showing = Some(Key::Incoming(id.into()));
        c.game_notices.show = false;
        c.notify_incoming_invites(|_, _| {
            desktop += 1;
            Some(5)
        });
        assert_eq!(desktop, 0);
        // An unpresented, settled worker now releases it for desktop fallback.
        c.game_notices.showing = None;
        c.notify_incoming_invites(|_, _| {
            desktop += 1;
            Some(5)
        });
        c.notify_incoming_invites(|_, _| {
            desktop += 1;
            Some(5)
        });
        assert_eq!(desktop, 1);
        assert!(c.game_notice_invites().is_empty());
        state["gameOperation"]["id"] = "second".into();
        c.snapshot = Json::from_value(&state);
        c.game_invites.sync(&c.snapshot);
        c.mark_game_notice_invite(id); // Submitted frame, not just a request to render it.
        c.notify_incoming_invites(|_, _| {
            desktop += 1;
            Some(6)
        });
        assert_eq!(desktop, 1);
    }
    #[test]
    fn game_notice_admits_only_fresh_unread_incoming_and_never_duplicates() {
        let mut c = fixture();
        let mut rows = inbox("first");
        c.bind_game_notice_inbox("read-one");
        c.receive_game_notice_inbox("wrong-id", &rows);
        assert!(c.game_notices.queued.is_empty());
        c.receive_game_notice_inbox("read-one", &rows);
        assert_eq!(c.game_notices.queued[0].1.body, "Fixture line");
        assert!(c.notifications.reads.is_empty());
        assert_eq!(c.game_notices.queued[0].1.title, "Friend");
        c.bind_game_notice_inbox("duplicate");
        c.receive_game_notice_inbox("duplicate", &rows);
        assert_eq!(c.game_notices.queued.len(), 1);
        for (flag, value) in [
            ("hidden", json!(true)),
            ("mine", json!(true)),
            ("sender", json!("456")),
            ("timestamp", json!("2001-01-01T00:00:00Z")),
        ] {
            rows = inbox(flag);
            rows[0]["lastMessage"][flag] = value;
            c.bind_game_notice_inbox("rejected");
            c.receive_game_notice_inbox("rejected", &rows);
            assert_eq!(c.game_notices.queued.len(), 1);
        }
        c.bind_game_notice_inbox("expired-owner");
        c.snapshot = Json::from_value(&game("another-store", "first"));
        c.check_game_notice_scope();
        c.receive_game_notice_inbox("expired-owner", &inbox("late"));
        assert!(c.game_notices.queued.is_empty() && c.game_notices.owner.is_none());
    }
    #[test]
    fn game_notice_queue_is_bounded_and_keeps_invitation_priority() {
        let mut c = fixture();
        for i in 0..10 {
            c.bind_game_notice_inbox("fixture");
            c.receive_game_notice_inbox("fixture", &inbox(&i.to_string()));
        }
        assert_eq!(c.game_notices.queued.len(), MAX_QUEUE);
        c.game_notices.record(
            Key::Incoming("offer".into()),
            Notice {
                kind: NoticeKind::Invitation,
                title: "Offer".into(),
                body: "Test".into(),
                avatar: None,
            },
        );
        assert_eq!(c.game_notices.queued.len(), MAX_QUEUE);
        assert_eq!(
            c.game_notices.queued.front().unwrap().1.kind,
            NoticeKind::Invitation
        );
        c.advance_game_notices(false, false);
        assert!(c.game_notices.queued.is_empty());
    }
}
