//! Launcher-owned social overlay. Only the controller resolves local row tokens
//! to Xbox recipients, and only while the original game and account are current.
use super::{App, Controller, Fields, Json, Value, Wire};
use crate::core_game_invite::SEND as INVITE;
use crate::native_overlay::{
    Action, AvatarPixels, Chat, IncomingInvite, Message, OutgoingInvite, Panel, PartyButton,
    PartyPanel, Person, Worker,
};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

#[path = "controller_overlay_profile.rs"]
mod profile;
pub(super) use profile::REPLY as PROFILE_REPLY;
#[path = "controller_overlay_inbox.rs"]
mod inbox;
pub(super) use inbox::REPLY as INBOX_REPLY;
#[path = "controller_overlay_recipient.rs"]
mod recipient;
pub(super) use recipient::REPLY as RECIPIENT_REPLY;
#[path = "controller_overlay_directory.rs"]
mod directory;
pub(super) use directory::REPLY as DIRECTORY_REPLY;
#[path = "controller_overlay_relationship.rs"]
mod relation;
pub(super) use relation::{
    READ_REPLY as GUIDE_RELATIONSHIP_READ, WRITE_REPLY as GUIDE_RELATIONSHIP_WRITE,
};

const FRIENDS: &str = "xbox-social-friends";
const CONVERSATION: &str = "xbox-social-conversation";
const SEND: &str = "xbox-social-send";
pub(super) const REPLY: &str = "native-overlay-friends";
pub(super) const CHAT_REPLY: &str = "native-overlay-conversation";
pub(super) const SEND_REPLY: &str = "native-overlay-send";
pub(super) const INVITE_REPLY: &str = "native-overlay-game-invite";
pub(super) const PARTY_REPLY: &str = "native-overlay-party";
#[path = "controller_overlay_notices.rs"]
mod notices;
pub(crate) use notices::GameNotices;
pub(super) use notices::NOTICE_SENDER;
pub(crate) use notices::{AchievementNotices, NOTICE_ACHIEVEMENTS};

#[derive(Debug, PartialEq, Eq)]
struct Scope {
    operation: String,
    game: String,
    account: String,
    login: Option<String>,
    player: Option<String>,
}
impl Scope {
    fn current(snapshot: &Json) -> Option<Self> {
        let operation = snapshot.child("gameOperation")?;
        if operation.text("kind") != Some("launch") || operation.text("status") != Some("running") {
            return None;
        }
        let owned = |key| {
            operation
                .text(key)
                .filter(|s| {
                    !s.is_empty()
                        && s.len() <= 128
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                })
                .map(str::to_owned)
        };
        let auth = snapshot.child("auth")?;
        if auth.flag("running") == Some(true) || auth.flag("stored") != Some(true) {
            return None;
        }
        let valid = |s: &&str| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control);
        let login = auth.text("username").filter(valid);
        let player = auth.text("player");
        let account = player.or(login).filter(valid)?;
        Some(Self {
            operation: owned("id")?,
            game: owned("gameId")?,
            account: account.to_owned(),
            login: login.map(str::to_owned),
            player: player.map(str::to_owned),
        })
    }
}

#[derive(Clone, Copy)]
enum Failure {
    Open,
    Interrupted,
}
impl Failure {
    fn message(self, lang: &crate::i18n::Lang) -> String {
        match self {
            Self::Open => overlay_text(
                lang,
                "Nexus Overlay could not open. Reopen the overlay and try again.",
                "Nexus Overlay se nepodařilo otevřít. Zkus ho otevřít znovu.",
            ),
            Self::Interrupted => overlay_text(
                lang,
                "Nexus Overlay closed unexpectedly. Reopen the overlay and try again.",
                "Nexus Overlay se neočekávaně zavřel. Zkus ho otevřít znovu.",
            ),
        }
    }
}
pub(super) struct GuideProblem {
    scope: Scope,
    failure: Failure,
}

#[derive(PartialEq, Eq)]
struct PartyRecipient {
    session: String,
    token: i32,
    peer: String,
}

pub(super) struct Guide {
    scope: Scope,
    worker: Worker,
    panel: Panel,
    profile_visit: Option<profile::Visit>,
    inbox: inbox::Inbox,
    directory: directory::Directory,
    recipients: recipient::Recipients,
    relationship: relation::Pane,
    relationship_blocked: HashSet<String>,
    request: Option<String>,
    next_refresh: Instant,
    peers: HashMap<i32, String>,
    all_friends: Vec<Person>,
    friend_avatar_urls: HashMap<String, String>,
    friend_avatars: HashMap<i32, (String, AvatarPixels)>,
    loaded_chat_avatar_url: Option<String>,
    next_token: i32,
    chat_request: Option<(String, i32)>,
    chat_refresh: Instant,
    send_request: Option<(String, i32)>,
    unconfirmed_token: Option<i32>,
    invite_request: Option<(String, i32)>,
    invite_note: Option<(i32, InviteNote)>,
    outgoing_tokens: HashMap<i32, String>,
    next_outgoing_token: i32,
    party_buttons: PartyTokens,
    party_recipient: Option<PartyRecipient>,
    party_draft: Option<super::party_invitation_controller::Draft>,
    next_profile_party: i32,
    party_request: Option<String>,
    party_error: String,
}

impl Guide {
    fn party_friends(&self) -> &[Person] {
        if self.all_friends.is_empty() {
            &self.panel.people
        } else {
            &self.all_friends
        }
    }
    fn new(scope: Scope, worker: Worker, panel: Panel) -> Self {
        Self {
            scope,
            worker,
            panel,
            profile_visit: None,
            inbox: Default::default(),
            directory: Default::default(),
            recipients: Default::default(),
            relationship: Default::default(),
            relationship_blocked: HashSet::new(),
            request: None,
            next_refresh: Instant::now(),
            peers: HashMap::new(),
            all_friends: Vec::new(),
            friend_avatar_urls: HashMap::new(),
            friend_avatars: HashMap::new(),
            loaded_chat_avatar_url: None,
            next_token: 0,
            chat_request: None,
            chat_refresh: Instant::now(),
            send_request: None,
            unconfirmed_token: None,
            invite_request: None,
            invite_note: None,
            outgoing_tokens: HashMap::new(),
            next_outgoing_token: 0,
            party_buttons: PartyTokens::default(),
            party_recipient: None,
            party_draft: None,
            next_profile_party: 0,
            party_request: None,
            party_error: String::new(),
        }
    }
}

#[derive(Default)]
struct PartyTokens {
    next: i32,
    current: HashMap<i32, (String, String)>,
}
impl PartyTokens {
    fn update(
        &mut self,
        session: &str,
        buttons: Vec<crate::generated::PartyAction>,
    ) -> Vec<PartyButton> {
        let mut old = std::mem::take(&mut self.current);
        let mut rows = Vec::new();
        for row in buttons {
            let key = row.key.to_string();
            let token = if row.enabled && !key.is_empty() {
                let found = old
                    .iter()
                    .find_map(|(token, (s, k))| (s == session && k == &key).then_some(*token));
                if let Some(token) = found {
                    old.remove(&token);
                    self.current.insert(token, (session.into(), key));
                    token
                } else if let Some(token) = self.next.checked_add(1) {
                    self.next = token;
                    self.current.insert(token, (session.into(), key));
                    token
                } else {
                    0
                }
            } else {
                0
            };
            rows.push(PartyButton {
                token,
                label: row.label.into(),
                member_name: row.member_name.into(),
                member_detail: row.member_detail.into(),
                enabled: token > 0,
            });
        }
        rows
    }
    fn resolve(&self, token: i32) -> Option<(String, String)> {
        self.current.get(&token).cloned()
    }
}

#[derive(Clone, Copy)]
enum InviteNote {
    Sent,
    NotJoinable,
    Failed,
    Unconfirmed,
    Unavailable,
}
impl InviteNote {
    fn text(self, lang: &crate::i18n::Lang) -> String {
        let (en, cs) = match self {
            Self::Sent => (
                "Xbox accepted the invite. Delivery is not confirmed.",
                "Xbox přijal pozvánku. Doručení není potvrzené.",
            ),
            Self::NotJoinable => (
                "Xbox did not confirm the invite. Nexus could not verify whether the lobby is joinable through Xbox.",
                "Xbox pozvánku nepotvrdil. Nexusu se nepodařilo ověřit, jestli se k lobby dá připojit přes Xbox.",
            ),
            Self::Failed => (
                "The game could not send the invitation.",
                "Hře se nepodařilo odeslat pozvánku.",
            ),
            Self::Unconfirmed => (
                "The game did not confirm delivery. Do not resend yet.",
                "Hra odeslání nepotvrdila. Pozvánku zatím neopakuj.",
            ),
            Self::Unavailable => (
                "The game is no longer ready for invitations.",
                "Hra už není připravená na pozvánky.",
            ),
        };
        overlay_text(lang, en, cs)
    }
}

fn clean(text: &str, length: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(length)
        .collect::<String>()
        .trim()
        .to_owned()
}
#[derive(Default)]
struct FriendsProjection {
    people: Vec<Person>,
    peers: HashMap<i32, String>,
    avatar_urls: HashMap<String, String>,
}

fn people_with_limit(
    rows: &[Value],
    previous: &HashMap<i32, String>,
    next: &mut i32,
    limit: usize,
) -> FriendsProjection {
    let old: HashMap<_, _> = previous
        .iter()
        .map(|(token, id)| (id.as_str(), *token))
        .collect();
    let mut seen = HashSet::new();
    let mut projection = FriendsProjection::default();
    let mut list: Vec<_> = rows
        .iter()
        .take(2000)
        .filter_map(|row| {
            let id = row["xuid"]
                .as_str()
                .filter(|id| crate::core_social::xuid(id))?;
            let name = clean(row["gamertag"].as_str()?, 64);
            (!name.is_empty() && seen.insert(id)).then_some((id, name, row))
        })
        .collect();
    list.sort_by_key(|(_, _, row)| row["online"].as_bool() != Some(true));
    for (id, name, row) in list.into_iter().take(limit) {
        let token = if let Some(token) = old.get(id) {
            *token
        } else if let Some(token) = next.checked_add(1) {
            *next = token;
            token
        } else {
            continue;
        };
        projection.peers.insert(token, id.to_owned());
        if let Some(url) = row["avatarUrl"].as_str().filter(|url| {
            url.len() <= 2048 && !url.chars().any(char::is_control) && crate::images::is_allowed(url)
        }) {
            projection.avatar_urls.insert(id.to_owned(), url.to_owned());
        }
        projection.people.push(Person {
            token,
            name,
            presence: clean(row["presence"].as_str().unwrap_or_default(), 120),
            online: row["online"].as_bool() == Some(true),
        });
    }
    projection
}

fn overlay_text(lang: &crate::i18n::Lang, en: &str, cs: &str) -> String {
    if lang.code().split('-').next() == Some("cs") {
        cs.to_owned()
    } else {
        lang.text(en)
    }
}

fn messages(rows: &[Value], peer: &str, lang: &crate::i18n::Lang) -> Vec<Message> {
    let mut sorted: Vec<_> = rows
        .iter()
        .take(100)
        .filter_map(|row| {
            let when = chrono::DateTime::parse_from_rfc3339(row["timestamp"].as_str()?).ok()?;
            let mine = row["mine"].as_bool()?;
            let text = if row["hidden"].as_bool() == Some(true) {
                overlay_text(
                    lang,
                    "Message hidden by Xbox.",
                    "Zprávu skryla služba Xbox.",
                )
            } else {
                row["text"]
                    .as_str()?
                    .chars()
                    .filter(|c| !c.is_control() || *c == '\n')
                    .take(640)
                    .collect()
            };
            let time = when.format("%H:%M %:z").to_string();
            Some((
                when,
                Message {
                    author: if mine {
                        lang.t("ui.you_08b0419")
                    } else {
                        peer.to_owned()
                    },
                    text,
                    time,
                    mine,
                },
            ))
        })
        .collect();
    sorted.sort_by_key(|(when, _)| *when);
    let start = sorted.len().saturating_sub(40);
    sorted
        .into_iter()
        .skip(start)
        .map(|(_, message)| message)
        .collect()
}

impl Controller {
    pub(crate) fn guide_shortcut_available(&self) -> bool {
        self.has_snapshot
            && self.companion_note.is_empty()
            && self.implemented(FRIENDS)
            && self.guide_display.status.supported()
    }
    fn guide_scope(&self) -> Option<Scope> {
        self.guide_shortcut_available()
            .then(|| Scope::current(&self.snapshot))
            .flatten()
    }
    pub(super) fn configure_guide_shortcut(&mut self, ui: &App, ready: bool, apply: bool) {
        if !ready
            || self.page != "settings"
            || self.dialog.is_some()
            || self.picker.is_some()
            || !self.guide_shortcut_available()
        {
            return;
        }
        let description = self.lang.text("Open or close Nexus Overlay");
        if self.guide_shortcut.draft.is_some() && (apply || !self.guide_shortcut.enabled()) {
            self.guide_shortcut.apply_recorded(description);
        } else if !apply {
            self.guide_shortcut.toggle(description);
        }
        self.paint(ui);
    }
    pub(super) fn open_guide_side(&mut self, ui: &App, ready: bool) {
        use crate::native_overlay::Side;
        if !ready
            || self.page != "settings"
            || self.dialog.is_some()
            || self.picker.is_some()
            || !self.guide_shortcut_available()
        {
            return;
        }
        let side = self.guide_shortcut.side;
        self.picker = Some(super::PickerState {
            kind: "guide-side".into(),
            title: self.lang.t("settings.guide_side"),
            options: vec![
                (
                    "left".into(),
                    self.lang.t("settings.guide_left"),
                    side == Side::Left,
                ),
                (
                    "right".into(),
                    self.lang.t("settings.guide_right"),
                    side == Side::Right,
                ),
            ],
        });
        self.paint(ui);
    }
    pub(super) fn set_guide_side(&mut self, ui: &App, value: &str) {
        use crate::native_overlay::Side;
        if self.page != "settings" || self.dialog.is_some() || !self.guide_shortcut_available() {
            return;
        }
        let side = match value {
            "left" => Side::Left,
            "right" => Side::Right,
            _ => return,
        };
        self.guide_shortcut.set_side(side);
        self.paint(ui);
    }
    pub(super) fn record_guide_shortcut(&mut self, ui: &App, ready: bool) {
        if ready
            && self.page == "settings"
            && self.dialog.is_none()
            && self.picker.is_none()
            && self.guide_shortcut_available()
            && self.guide_shortcut.can_record()
        {
            self.guide_shortcut.recording = !self.guide_shortcut.recording;
            self.paint(ui);
        }
    }
    pub(super) fn edit_guide_shortcut_on_desktop(&self, ready: bool) {
        if ready
            && self.page == "settings"
            && self.dialog.is_none()
            && self.picker.is_none()
            && !self.guide_shortcut.recording
        {
            self.guide_shortcut.configure_desktop();
        }
    }
    pub(crate) fn finish_guide_recording(&mut self, ui: &App, binding: Option<String>) {
        if !self.guide_shortcut.recording {
            return;
        }
        self.guide_shortcut.recording = false;
        if let Some(binding) = binding {
            self.guide_shortcut.draft = Some(binding);
        }
        self.paint(ui);
    }
    pub(crate) fn advance_guide_shortcut(&mut self, ui: &App, connected: bool) {
        let display_changed = connected && self.guide_display.poll();
        let before = self.guide_shortcut.status.clone();
        let before_persistence = self.guide_shortcut.preference_problem;
        let available = connected && self.guide_shortcut_available();
        if self.guide_shortcut.recording
            && (!available
                || self.page != "settings"
                || self.dialog.is_some()
                || self.picker.is_some())
        {
            self.finish_guide_recording(ui, None);
        }
        let press = self
            .guide_shortcut
            .poll(available, || self.lang.text("Open or close Nexus Overlay"));
        if press {
            self.toggle_guide_from_shortcut(ui, connected);
        }
        if display_changed
            || self.guide_shortcut.status != before
            || self.guide_shortcut.preference_problem != before_persistence
        {
            self.paint(ui);
        }
    }
    fn guide_failed(&mut self, ui: &App, scope: Scope, failure: Failure) {
        self.guide_problem = Some(GuideProblem { scope, failure });
        self.toast(ui, "error", &failure.message(&self.lang));
    }

    pub(crate) fn deliver_guide_problem(
        &mut self,
        launcher_foreground: bool,
        notify: impl FnOnce(&str, &str),
    ) {
        let Some(problem) = self.guide_problem.take() else {
            return;
        };
        if !launcher_foreground && Scope::current(&self.snapshot).as_ref() == Some(&problem.scope) {
            notify("Nexus Overlay", &problem.failure.message(&self.lang));
        }
    }

    pub(crate) fn guide_open(&self) -> bool {
        self.guide
            .as_ref()
            .is_some_and(|guide| !guide.worker.stopping() && !guide.worker.finished())
    }
    pub(super) fn guide_mapped(&self) -> bool {
        self.guide.as_ref().is_some_and(|guide| {
            guide.worker.mapped() && self.guide_scope().as_ref() == Some(&guide.scope)
        })
    }
    pub(crate) fn guide_enabled(&self) -> bool {
        // Do not enable a second map while the old surface is being destroyed.
        if self.guide.is_some() {
            return self.guide_open();
        }
        self.guide_scope().is_some()
    }
    pub(super) fn toggle_guide(&mut self, ui: &App, ready: bool) {
        if self.page != "settings" || self.dialog.is_some() || self.picker.is_some() {
            return;
        }
        self.toggle_guide_from_shortcut(ui, ready);
    }
    fn toggle_guide_from_shortcut(&mut self, ui: &App, ready: bool) {
        if !ready {
            return;
        }
        let Some(scope) = self.guide_scope() else {
            return;
        };
        if self.guide.is_some() {
            self.stop_guide();
            self.paint(ui);
            return;
        }
        let lang = &self.lang;
        let panel = Panel {
            heading: lang.t("ui.friends_bd104d1"),
            close_label: overlay_text(lang, "Back to game", "Zpět do hry"),
            binding: match &self.guide_shortcut.status {
                crate::platform::guide_shortcut::Status::Active(binding) => binding.clone(),
                _ => String::new(),
            },
            summary: overlay_text(lang, "Loading Xbox friends…", "Načítám přátele z Xboxu…"),
            chat_label: overlay_text(lang, "Messages", "Zprávy"),
            inbox: crate::native_overlay::InboxPanel {
                available: self.implemented(inbox::READ),
                retry_label: lang.t("social.try_again_d8b839"),
                ..Default::default()
            },
            recipient: recipient::labels(lang, self.implemented(recipient::SEARCH)),
            directory: directory::labels(lang, self.implemented(directory::METHOD)),
            profile_available: self.implemented(profile::PEOPLE),
            profile_title: lang.t("social.xbox_player_profile_b05c1d"),
            own_profile_label: overlay_text(lang, "My profile", "Můj profil"),
            profile_label: overlay_text(lang, "Profile", "Profil"),
            profile_back_label: overlay_text(lang, "Back", "Zpět"),
            profile_retry_label: lang.t("social.try_again_d8b839"),
            profile_history_label: lang.t("social.games_d9dae7"),
            message_label: overlay_text(lang, "Message", "Napsat"),
            invite_label: lang.t("social.invite_to_game_1da866"),
            incoming_title: lang.t("ui.game_invitations_f9a1a45"),
            accept_label: super::game_invite_controller::join_label(lang),
            compose_label: lang.t("social.type_a_message_00cd58"),
            send_label: lang.t("ui.send_f6f4688"),
            keyboard_unavailable: overlay_text(
                lang,
                "This display does not allow typing here.",
                "Na tomto displeji nelze psát.",
            ),
            chat_available: self.implemented(CONVERSATION) && self.implemented(SEND),
            ..Panel::default()
        };
        let process = self
            .snapshot
            .child("gameOperation")
            .and_then(|op| op.child("guideProcess"))
            .and_then(crate::guide_process::GuideProcess::from_json);
        match Worker::start_on(
            panel.clone(),
            self.guide_shortcut.side,
            self.guide_display.status,
            process,
        ) {
            Ok(worker) => {
                self.guide = Some(Guide::new(scope, worker, panel));
            }
            Err(error) => {
                eprintln!("[nexus-overlay] renderer could not start: {error}");
                self.guide_failed(ui, scope, Failure::Open);
            }
        }
        self.paint(ui);
    }
    pub(crate) fn stop_guide(&mut self) {
        self.guide_problem = None;
        if let Some(guide) = &mut self.guide {
            guide.worker.stop();
            guide.request = None;
            guide.panel.people.clear();
            guide.panel.party = PartyPanel::default();
            guide.party_buttons.current.clear();
            guide.party_recipient = None;
            guide.party_draft = None;
            guide.party_request = None;
            guide.party_error.clear();
            guide.panel.incoming.clear();
            guide.panel.outgoing.clear();
            guide.panel.recipients.clear();
            guide.outgoing_tokens.clear();
            guide.panel.incoming_failure.clear();
            guide.panel.chat = None;
            guide.close_profile();
            guide.relationship_blocked.clear();
            guide.hide_inbox();
            guide.clear_directory(&self.lang);
            guide.clear_recipient_picker();
            guide.peers.clear();
            guide.all_friends.clear();
            guide.friend_avatar_urls.clear();
            guide.friend_avatars.clear();
            guide.panel.friend_pictures.clear();
            guide.loaded_chat_avatar_url = None;
            guide.chat_request = None;
            guide.send_request = None;
            guide.invite_request = None;
        }
    }
    pub(super) fn check_guide_scope(&mut self) {
        if self
            .guide
            .as_ref()
            .is_some_and(|guide| self.guide_scope().as_ref() != Some(&guide.scope))
        {
            self.stop_guide();
        }
    }
    pub(crate) fn advance_guide(&mut self, ui: &App, wire: &Wire, connected: bool) {
        if !connected {
            self.stop_guide();
        }
        self.check_guide_scope();
        let Some(guide) = self.guide.as_ref() else {
            return;
        };
        if guide.worker.finished() {
            let guide = self.guide.take().unwrap();
            let stopped = guide.worker.stopping();
            let failure = if guide.worker.was_presented() {
                Failure::Interrupted
            } else {
                Failure::Open
            };
            if let Err(error) = guide.worker.reap() {
                if !stopped {
                    eprintln!("[nexus-overlay] renderer unavailable: {error}");
                    self.guide_failed(ui, guide.scope, failure);
                }
            }
            self.paint(ui);
            return;
        }
        if !guide.worker.mapped() {
            return;
        }
        let state = self.guide_invite_state().to_owned();
        let actions = guide.worker.actions();
        self.guide
            .as_mut()
            .unwrap()
            .update_invites(&self.lang, &state);
        self.update_guide_incoming();
        self.update_guide_outgoing();
        self.update_guide_party();
        self.update_guide_profile_party();
        for action in actions {
            self.guide_action(ui, wire, action);
        }
        self.advance_guide_chat_avatar();
        self.advance_guide_friend_avatars();
        if self
            .guide
            .as_ref()
            .is_some_and(|guide| guide.profile_visit.is_some())
        {
            self.advance_guide_profile(ui, wire);
            self.advance_guide_relationship(ui, wire);
            return;
        }
        self.update_guide_incoming();
        self.update_guide_outgoing();
        if self.guide.as_ref().is_some_and(|g| g.panel.party.open)
            && self
                .party_reads
                .next
                .is_none_or(|next| Instant::now() >= next)
        {
            self.request_party_reads(ui, wire);
        }
        self.update_guide_party();
        if self.advance_guide_inbox(ui, wire) || self.advance_guide_directory(ui, wire) {
            return;
        }
        let guide = self.guide.as_ref().unwrap();
        if !guide.worker.mapped() {
            return;
        }
        let now = Instant::now();
        if guide.request.is_none()
            && now >= guide.next_refresh
            && !self.pending.values().any(|method| method == FRIENDS)
        {
            let request = self.send(ui, wire, FRIENDS, Vec::new(), REPLY);
            let guide = self.guide.as_mut().unwrap();
            guide.next_refresh = now + Duration::from_secs(20);
            match request {
                Ok(request) => guide.request = Some(request),
                Err(_) => guide.friends_unavailable(&self.lang),
            }
        }
        let guide = self.guide.as_ref().unwrap();
        if guide.panel.party.open {
            return;
        }
        let Some(chat) = guide.panel.chat.as_ref().filter(|c| !c.sending) else {
            return;
        };
        if guide.chat_request.is_some()
            || now < guide.chat_refresh
            || self.pending.values().any(|method| method == CONVERSATION)
        {
            return;
        }
        let token = chat.token;
        let Some(peer) = guide.chat_peer(token).map(str::to_owned) else {
            return;
        };
        let request = self.send(ui, wire, CONVERSATION, vec![json!(peer)], CHAT_REPLY);
        let guide = self.guide.as_mut().unwrap();
        guide.chat_refresh = now + Duration::from_secs(5);
        match request {
            Ok(id) => guide.chat_request = Some((id, token)),
            Err(_) => {
                guide.panel.chat.as_mut().unwrap().status = overlay_text(
                    &self.lang,
                    "Could not load Xbox messages.",
                    "Zprávy z Xboxu se nepodařilo načíst.",
                );
                guide.worker.show(guide.panel.clone());
            }
        }
    }

    fn advance_guide_chat_avatar(&mut self) {
        let Some(guide) = self.guide.as_ref().filter(|guide| {
            guide.worker.mapped() && !guide.panel.party.open && guide.panel.profile.is_none()
        }) else {
            return;
        };
        let Some(chat) = guide.panel.chat.as_ref() else {
            return;
        };
        let url = guide.chat_avatar_url(chat.token);
        if (url.is_none() && chat.avatar.is_none())
            || (chat.avatar.is_some() && url == guide.loaded_chat_avatar_url.as_deref())
        {
            return;
        }
        let url = url.map(str::to_owned);
        let pixels = self
            .peek_avatar(url.as_deref())
            .and_then(|image| AvatarPixels::from_image(&image));
        let guide = self.guide.as_mut().unwrap();
        let chat = guide.panel.chat.as_mut().unwrap();
        guide.loaded_chat_avatar_url = pixels.as_ref().and(url);
        if chat.avatar.is_some() || pixels.is_some() {
            chat.avatar = pixels;
            guide.worker.show(guide.panel.clone());
        }
    }

    /// Roster pictures arrive asynchronously, so this re-checks the roster rows
    /// whose current validated source is not cached yet. Every unresolved row
    /// is probed (a cache hit is cheap and a bounded queue drops the rest), so
    /// a few slow or failing CDN images cannot starve later rows. No new
    /// source, and a publish whenever the row pictures actually change,
    /// including a removal.
    fn advance_guide_friend_avatars(&mut self) {
        let Some(guide) = self.guide.as_ref().filter(|guide| {
            guide.worker.mapped() && !guide.panel.party.open && guide.panel.profile.is_none()
        }) else {
            return;
        };
        let mut rows = Vec::new();
        for person in guide.panel.people.iter().take(40) {
            let Some(url) = guide.friend_avatar_source(person.token) else {
                continue;
            };
            let cached = guide
                .friend_avatars
                .get(&person.token)
                .is_some_and(|(loaded, _)| loaded == url);
            if !cached {
                rows.push((person.token, url.to_owned()));
            }
        }
        for (token, url) in rows {
            if !self
                .guide
                .as_ref()
                .is_some_and(|guide| guide.friend_avatar_source(token) == Some(url.as_str()))
            {
                continue;
            }
            // A cache miss only queues a bounded fetch; the image itself is
            // re-checked when it arrives, never fetched outside guide scope.
            let Some(pixels) = self
                .peek_avatar(Some(&url))
                .and_then(|image| AvatarPixels::from_image(&image))
            else {
                continue;
            };
            let guide = self.guide.as_mut().unwrap();
            if guide.friend_avatar_source(token) == Some(url.as_str()) {
                guide.cache_friend_avatar(token, &url, pixels);
            }
        }
        let guide = self.guide.as_mut().unwrap();
        if guide.sync_friend_avatars() {
            guide.worker.show(guide.panel.clone());
        }
    }

    fn guide_invite_state(&self) -> &str {
        if !self.implemented(INVITE) {
            return "unsupported-runtime";
        }
        self.snapshot
            .child("gameOperation")
            .and_then(|op| op.text("inviteState"))
            .unwrap_or("unsupported-runtime")
    }

    fn update_guide_incoming(&mut self) {
        let rows = self
            .incoming_invite_rows()
            .into_iter()
            .map(|offer| IncomingInvite {
                token: offer.focus_id,
                title: offer.title.to_string(),
                detail: offer.detail.to_string(),
                enabled: offer.enabled,
            })
            .collect::<Vec<_>>();
        let chat_rows = self.guide.as_ref()
            .and_then(|guide| guide.panel.chat.as_ref().and_then(|chat| guide.chat_peer(chat.token)))
            .map_or_else(Vec::new, |peer| self.invite_rows_for(Some(peer)))
            .into_iter().map(|row| IncomingInvite { token: row.focus_id, title: row.title.to_string(), detail: row.detail.to_string(), enabled: row.enabled }).collect::<Vec<_>>();
        let failure = self.incoming_invite_failure();
        if let Some(guide) = self.guide.as_mut().filter(|g| g.worker.mapped()) {
            if guide.panel.incoming != rows || guide.panel.chat_incoming != chat_rows || guide.panel.incoming_failure != failure {
                guide.panel.incoming = rows;
                guide.panel.chat_incoming = chat_rows;
                guide.panel.incoming_failure = failure;
                guide.worker.show(guide.panel.clone());
            }
        }
    }

    fn update_guide_outgoing(&mut self) {
        let options = self.recipient_options();
        let rows = self.runtime_picker_rows(&options);
        let failure = self.runtime_picker_failure();
        let labels = if rows.is_empty() {
            Vec::new()
        } else {
            std::iter::once(self.lang.t("friends.friend"))
                .chain(options.into_iter().map(|(_, label)| label))
                .collect::<Vec<_>>()
        };
        let cancel_label = self.lang.t("ui.cancel_19766ed");
        let Some(guide) = self.guide.as_mut().filter(|g| g.worker.mapped()) else {
            return;
        };
        let mut tokens = HashMap::new();
        let outgoing = rows
            .into_iter()
            .filter_map(|row| {
                let id = row.id.to_string();
                let token = if let Some((&token, _)) = guide
                    .outgoing_tokens
                    .iter()
                    .find(|(_, known)| **known == id)
                {
                    token
                } else {
                    guide.next_outgoing_token = guide.next_outgoing_token.checked_add(1)?;
                    guide.next_outgoing_token
                };
                tokens.insert(token, id);
                Some(OutgoingInvite {
                    token,
                    title: row.title.to_string(),
                    phase: row.phase.to_string(),
                    choosing: row.choosing,
                    can_choose: row.can_choose,
                    can_send: row.can_send,
                    can_cancel: row.enabled,
                    recipient: row.recipient.to_string(),
                    send_label: row.send_label.to_string(),
                })
            })
            .collect::<Vec<_>>();
        guide.outgoing_tokens = tokens;
        if guide.panel.outgoing != outgoing
            || guide.panel.recipients != labels
            || guide.panel.outgoing_failure != failure
            || guide.panel.cancel_label != cancel_label
        {
            guide.panel.outgoing = outgoing;
            guide.panel.recipients = labels;
            guide.panel.outgoing_failure = failure;
            guide.panel.cancel_label = cancel_label;
            guide.worker.show(guide.panel.clone());
        }
    }

    fn open_guide_party_picker(&mut self, session: &str) {
        let options = self
            .guide
            .as_ref()
            .filter(|guide| guide.panel.party.open)
            .map(|guide| {
                guide
                    .party_friends()
                    .iter()
                    .filter_map(|person| {
                        let peer = guide.peers.get(&person.token)?;
                        (self.party_prepare_session(peer) == Some(session)).then_some(peer.clone())
                    })
                    .collect::<HashSet<_>>()
            })
            .unwrap_or_default();
        if options.is_empty() {
            return;
        }
        if let Some(guide) = self.guide.as_mut() {
            guide.open_party_recipient(session, options, &self.lang);
        }
    }

    fn stage_guide_party_recipient(&mut self, target: PartyRecipient) {
        use super::party_invitation_controller::Draft;
        let voice = self.party_voice();
        let connected = voice.and_then(|v| v.text("phase")) == Some("connected");
        let draft = if connected {
            None
        } else {
            Self::home_history_owner(&self.snapshot)
                .zip(target.session.parse().ok())
                .map(|(owner, before)| Draft::new(owner, before, &target.peer))
        };
        if let Some(guide) = self.guide.as_mut() {
            guide.party_error.clear();
            guide.party_draft = draft;
            guide.party_recipient = connected.then_some(target);
        }
    }

    fn sync_guide_party_draft(&mut self) {
        use super::party_invitation_controller::Progress;
        let Some(guide) = self.guide.as_ref() else {
            return;
        };
        let Some(draft) = guide.party_draft.as_ref() else {
            return;
        };
        let current = (|| {
            let view = self.party_voice()?;
            let session = view.text("session")?;
            let phase = view.text("phase")?;
            let owner = Self::home_history_owner(&self.snapshot)?;
            let peer = draft.peer();
            if !guide.panel.party.open
                || self.guide_scope().as_ref() != Some(&guide.scope)
                || self.relationship_blocks_message(peer)
            {
                return None;
            }
            let token = guide
                .party_friends()
                .iter()
                .find(|p| guide.peers.get(&p.token).is_some_and(|key| key == peer))?
                .token;
            let progress = draft.progress(
                &owner,
                session.parse().ok()?,
                phase,
                view.bool_or("retryLeave", false) || self.party_leave_pending(),
            );
            Some((
                progress,
                PartyRecipient {
                    session: session.into(),
                    token,
                    peer: peer.into(),
                },
            ))
        })();
        let guide = self.guide.as_mut().unwrap();
        match current {
            Some((Progress::Wait, _)) => (),
            Some((Progress::Ready, target)) => {
                guide.party_draft = None;
                guide.party_recipient = Some(target);
            }
            _ => guide.party_draft = None,
        }
    }

    fn update_guide_party(&mut self) {
        self.sync_guide_party_draft();
        let Some(guide) = self.guide.as_ref() else {
            return;
        };
        let available = self.party_voice().is_some();
        let open = available && guide.panel.party.open;
        let view = self.party_voice();
        let session = view
            .and_then(|v| v.text("session"))
            .unwrap_or("")
            .to_owned();
        let phase = view.and_then(|v| v.text("phase")).unwrap_or("idle");
        let selected = guide.party_recipient.as_ref().filter(|choice| {
            open && phase == "connected"
                && choice.session == session
                && guide.peers.get(&choice.token) == Some(&choice.peer)
                && guide
                    .party_friends()
                    .iter()
                    .any(|person| person.token == choice.token)
                && !self.relationship_blocks_message(&choice.peer)
                && view.is_some_and(|v| {
                    !v.items("peers")
                        .iter()
                        .any(|row| row.text("xuid") == Some(choice.peer.as_str()))
                })
        });
        let selection_valid = selected.is_some();
        let title = self.lang.text("Party");
        let status = match phase {
            "connected" => self
                .lang
                .text_cs("Connected to Xbox Party", "Připojeno k Xbox Party"),
            "connecting" => self
                .lang
                .text_cs("Connecting to Xbox Party…", "Připojuji se k Xbox Party…"),
            "leaving" => self
                .lang
                .text_cs("Leaving Xbox Party…", "Opouštím Xbox Party…"),
            _ => title.clone(),
        };
        let mut detail = if !guide.party_error.is_empty() {
            guide.party_error.clone()
        } else if let Some(error) = view.and_then(|v| v.text("error")) {
            self.lang.text(error)
        } else if phase == "connected" {
            if view.and_then(|v| v.flag("inviteResult")) == Some(true) {
                self.lang
                    .text_cs("Party invitation sent.", "Pozvánka do Party odeslána.")
            } else if view.and_then(|v| v.flag("inviteResult")) == Some(false) {
                self.lang.text_cs(
                    "Xbox did not confirm sending the Party invitation.",
                    "Xbox nepotvrdil odeslání pozvánky do Party.",
                )
            } else if view.is_some_and(|v| v.bool_or("mic", false)) {
                self.lang
                    .text_cs("Your microphone is on.", "Mikrofon je zapnutý.")
            } else {
                self.lang
                    .text_cs("Your microphone is off.", "Mikrofon je vypnutý.")
            }
        } else if self.party_reads.failed[0] {
            self.lang.text_cs(
                "Could not check active Xbox parties.",
                "Aktivní Xbox Party se nepodařilo ověřit.",
            )
        } else if !self.party_reads.existing.is_empty() && matches!(phase, "idle" | "error") {
            self.lang.text_cs(
                "Leaving an existing Party also disconnects this account on the other device.",
                "Opuštění existující Party odpojí tento účet i na druhém zařízení.",
            )
        } else {
            self.lang.text_cs(
                "Voice starts with your microphone off.",
                "Hovor začíná s vypnutým mikrofonem.",
            )
        };
        let mut buttons = Vec::new();
        if open {
            if guide.party_draft.is_some() {
                detail.push_str(&format!("\n{}",self.lang.text_cs("Connect here to review the proposed recipient. No invitation has been sent.","Po připojení tady můžeš zkontrolovat navrženého příjemce. Pozvánka zatím neodešla.")));
            }
            buttons.extend(crate::ui::paint::party_actions(self, |peer| {
                guide
                    .party_friends()
                    .iter()
                    .find(|p| guide.peers.get(&p.token).is_some_and(|id| id == peer))
                    .map(|p| p.name.clone())
            }));
            if phase == "connected" {
                if let Some(choice) = selected {
                    let name = guide
                        .party_friends()
                        .iter()
                        .find(|row| row.token == choice.token)
                        .unwrap()
                        .name
                        .as_str();
                    buttons.push(crate::generated::PartyAction {
                        key: format!("send-friend:{}", choice.token).into(),
                        label: format!(
                            "{}: {name}",
                            self.lang.text_cs("Invite to Party", "Pozvat do Party")
                        )
                        .into(),
                        enabled: self.party_invite_args(&choice.peer).is_some(),
                        ..Default::default()
                    });
                    buttons.push(crate::generated::PartyAction {
                        key: format!("cancel-friend:{}", choice.token).into(),
                        label: self
                            .lang
                            .text_cs("Cancel recipient selection", "Zrušit výběr příjemce")
                            .into(),
                        enabled: true,
                        ..Default::default()
                    });
                }
            }
            if guide.party_draft.is_some() {
                buttons.push(crate::generated::PartyAction {
                    key: "cancel-draft".into(),
                    label: self
                        .lang
                        .text_cs("Cancel recipient selection", "Zrušit výběr příjemce")
                        .into(),
                    enabled: true,
                    ..Default::default()
                });
            }
            if selected.is_none()
                && guide.party_draft.is_none()
                && guide.party_friends().iter().any(|person| {
                    guide.peers.get(&person.token).is_some_and(|peer| {
                        self.party_prepare_session(peer) == Some(session.as_str())
                    })
                })
            {
                buttons.push(crate::generated::PartyAction {
                    key: "choose-recipient".into(),
                    label: self
                        .lang
                        .text_cs("Choose recipient…", "Vybrat příjemce…")
                        .into(),
                    enabled: true,
                    ..Default::default()
                });
            }
            buttons.push(crate::generated::PartyAction {
                key: "refresh".into(),
                label: self.lang.text_cs("Refresh", "Obnovit").into(),
                enabled: !self.party_reads.loading(),
                ..Default::default()
            });
        }
        let members_title = if buttons.iter().any(|row| !row.member_name.is_empty()) {
            self.lang.text_cs("Party members", "Členové Party")
        } else {
            String::new()
        };
        let guide = self.guide.as_mut().unwrap();
        if !selection_valid {
            guide.party_recipient = None;
        }
        let actions = guide.party_buttons.update(&session, buttons);
        let panel = PartyPanel {
            available,
            open,
            title,
            status,
            detail,
            members_title,
            actions,
        };
        if guide.panel.party != panel {
            guide.panel.party = panel;
            guide.worker.show(guide.panel.clone());
        }
    }

    pub(super) fn guide_party_reply(&mut self, id: &str, ok: bool) {
        let Some(guide) = self
            .guide
            .as_mut()
            .filter(|g| g.party_request.as_deref() == Some(id))
        else {
            return;
        };
        super::party_invitation_controller::Draft::reply(&mut guide.party_draft, id, ok);
        guide.party_request = None;
        if !ok && guide.panel.party.open && guide.worker.mapped() {
            guide.party_error = self.lang.text_cs(
                "Xbox Party request unavailable.",
                "Požadavek Xbox Party není dostupný.",
            );
        }
    }

    fn guide_action(&mut self, ui: &App, wire: &Wire, action: Action) {
        if self.guide_profile_party_action(ui, wire, &action)
            || self.guide_directory_action(&action)
            || self.guide_relationship_action(ui, wire, &action)
            || self.guide_profile_action(&action)
            || self.guide_recipient_action(ui, wire, &action)
        {
            return;
        }
        let peer_token = match &action {
            Action::Send(token, _)
            | Action::OpenChat(token)
            | Action::OpenInboxChat(token)
            | Action::Invite(token) => Some(*token),
            _ => None,
        };
        if peer_token
            .and_then(|token| self.guide.as_ref()?.chat_peer(token))
            .is_some_and(|peer| self.relationship_blocks_message(peer))
        {
            return;
        }
        let scope = self.guide_scope();
        let invitation_state = self.guide_invite_state().to_owned();
        let invite_ready = invitation_state == "ready";
        let Some(guide) = self
            .guide
            .as_mut()
            .filter(|g| g.worker.mapped() && Some(&g.scope) == scope.as_ref())
        else {
            return;
        };
        match action {
            Action::ShowParty(open) if !open || guide.panel.party.available => {
                guide.panel.party.open = open;
                guide.party_buttons.current.clear();
                guide.party_recipient = None;
                guide.party_draft = None;
                guide.party_error.clear();
                if open {
                    self.request_party_reads(ui, wire);
                }
                self.update_guide_party();
                return;
            }
            Action::Party(token) if guide.panel.party.open => {
                let Some((session, key)) = guide.party_buttons.resolve(token) else {
                    return;
                };
                if key == "choose-recipient" {
                    self.open_guide_party_picker(&session);
                    return;
                }
                if key == "refresh" || key == "cancel-draft" {
                    guide.party_draft = None;
                    guide.party_recipient = None;
                    if key == "refresh" {
                        self.request_party_reads(ui, wire);
                    }
                    self.update_guide_party();
                    return;
                }
                let friend = key
                    .split_once(':')
                    .and_then(|(op, number)| {
                        matches!(op, "cancel-friend" | "send-friend")
                            .then_some((op, number.parse::<i32>().ok()?))
                    })
                    .and_then(|(op, token)| {
                        let peer = guide.peers.get(&token)?.clone();
                        let staged = guide.party_recipient.as_ref().is_some_and(|choice| {
                            choice.token == token
                                && choice.session == session
                                && choice.peer == peer
                        });
                        Some((op, token, peer, staged))
                    });
                let request = if let Some((op, token, peer, staged)) = friend {
                    if self.party_voice().and_then(|v| v.text("session")) != Some(session.as_str())
                    {
                        return;
                    }
                    match op {
                        "cancel-friend" if staged => {
                            self.guide.as_mut().unwrap().party_recipient = None;
                            self.update_guide_party();
                            return;
                        }
                        "send-friend" if staged => self
                            .party_invite_args(&peer)
                            .map(|args| (crate::core_party::INVITE, args)),
                        _ => None,
                    }
                } else {
                    self.party_action_args(&key, &session)
                };
                if let Some((method, args)) = request {
                    let id = self
                        .send_party_action(ui, wire, method, args, PARTY_REPLY)
                        .ok();
                    let guide = self.guide.as_mut().unwrap();
                    if let Some(id) = id.as_deref() {
                        super::party_invitation_controller::Draft::command(
                            &mut guide.party_draft,
                            method,
                            id,
                        );
                    }
                    if method == crate::core_party::INVITE && id.is_some() {
                        guide.party_recipient = None;
                    }
                    guide.party_error = if id.is_none() {
                        self.lang.text("Xbox Party request unavailable.")
                    } else {
                        String::new()
                    };
                    guide.party_request = id;
                }
                self.update_guide_party();
                return;
            }
            Action::Party(_) | Action::ShowParty(_) => return,
            Action::OpenInbox => (), // Tab navigation is a read-only transition.
            _ if guide.panel.party.open => return,
            _ => (),
        }
        if guide.panel.inbox.open
            && matches!(
                action,
                Action::StageOutgoing(..) | Action::SubmitOutgoing(..) | Action::AcceptIncoming(..)
            )
        {
            return; // This tab does not present those confirmation controls.
        }
        match &action {
            Action::StageOutgoing(token, label) => {
                if let Some(id) = guide.outgoing_tokens.get(token).cloned().filter(|_| {
                    guide
                        .panel
                        .outgoing
                        .iter()
                        .any(|r| r.token == *token && r.choosing && r.can_choose)
                }) {
                    self.stage_runtime_choice(ui, &id, label, true);
                }
                return;
            }
            Action::SubmitOutgoing(token, invite) => {
                if let Some(id) = guide.outgoing_tokens.get(token).cloned().filter(|_| {
                    guide.panel.outgoing.iter().any(|r| {
                        r.token == *token
                            && r.choosing
                            && if *invite { r.can_send } else { r.can_cancel }
                    })
                }) {
                    self.submit_runtime_choice(ui, wire, &id, *invite);
                }
                return;
            }
            _ => (),
        }
        if let Action::AcceptIncoming(token) = action {
            if !guide
                .panel
                .incoming
                .iter()
                .any(|offer| offer.token == token && offer.enabled)
            {
                return;
            }
            let operation = guide.scope.operation.clone();
            if let Some(offer) = self
                .incoming_invite_rows()
                .into_iter()
                .find(|row| row.focus_id == token && row.enabled)
            {
                self.queue_incoming_invite(ui, wire, offer.id.as_str(), &operation);
            }
            return;
        }
        match action {
            Action::OpenInbox
                if guide.panel.inbox.available
                    && guide.panel.chat_available
                    && guide.panel.recipient.visit == 0
                    && guide.profile_visit.is_none()
                    && (guide.panel.party.open
                        || (guide.panel.chat.is_none() && !guide.panel.inbox.open)) =>
            {
                guide.panel.party.open = false;
                guide.party_buttons.current.clear();
                guide.party_recipient = None;
                guide.party_draft = None;
                guide.party_error.clear();
                guide.show_inbox(&self.lang);
            }
            Action::RetryInbox if guide.panel.inbox.open && guide.panel.chat.is_none() => {
                guide.retry_inbox(&self.lang)
            }
            Action::ShowFriends if guide.panel.inbox.open && guide.send_request.is_none() => {
                guide.panel.chat = None;
                guide.chat_request = None;
                guide.hide_inbox();
                guide.clear_recipient_picker();
            }
            Action::Select(token)
                if !guide.panel.inbox.open
                    && guide.directory.list == super::people_controller::List::Friends
                    && guide
                        .panel
                        .people
                        .iter()
                        .any(|person| person.token == token) =>
            {
                guide.panel.selected = token;
            }
            Action::OpenChat(token)
                if !guide.panel.inbox.open
                    && guide.directory.list == super::people_controller::List::Friends
                    && guide.panel.chat_available
                    && guide.send_request.is_none() =>
            {
                let Some(person) = guide
                    .panel
                    .people
                    .iter()
                    .find(|person| person.token == token)
                    .cloned()
                else {
                    return;
                };
                guide.panel.selected = token;
                guide.begin_chat(person, &self.lang);
            }
            Action::OpenInboxChat(token)
                if guide.panel.inbox.open
                    && guide.panel.chat_available
                    && guide.panel.chat.is_none() =>
            {
                let Some(person) = guide.inbox.person(token).cloned() else {
                    return;
                };
                guide.begin_chat(person, &self.lang);
            }
            Action::CloseChat if guide.send_request.is_none() => {
                guide.panel.chat = None;
                guide.chat_request = None;
                guide.recipients.chosen = None;
            }
            Action::Invite(token) if invite_ready && guide.invite_request.is_none() => {
                if (guide.panel.selected != token
                    || guide.panel.inbox.open
                    || guide.directory.list != super::people_controller::List::Friends)
                    && guide.panel.chat.as_ref().is_none_or(|c| c.token != token)
                {
                    return;
                }
                let Some(peer) = guide.online_friend(token) else {
                    return;
                };
                let args = vec![
                    json!(guide.scope.operation),
                    json!(guide.scope.account),
                    json!(peer),
                ];
                let result = self.send(ui, wire, INVITE, args, INVITE_REPLY);
                let state = self.guide_invite_state().to_owned();
                let guide = self.guide.as_mut().unwrap();
                match result {
                    Ok(request) => {
                        guide.invite_request = Some((request, token));
                        guide.invite_note = None;
                    }
                    Err(_) => guide.invite_note = Some((token, InviteNote::Unavailable)),
                }
                guide.update_invites(&self.lang, &state);
                return;
            }
            Action::Send(token, text)
                if guide.panel.chat_available && guide.send_request.is_none() =>
            {
                let Some(peer) = guide.chat_peer(token).map(str::to_owned) else {
                    return;
                };
                let Some(chat) = guide.panel.chat.as_mut().filter(|chat| chat.token == token)
                else {
                    return;
                };
                if text.trim().is_empty()
                    || text.chars().count() > 256
                    || text.chars().any(char::is_control)
                {
                    chat.status = overlay_text(
                        &self.lang,
                        "Enter a message of 1–256 characters.",
                        "Zadej zprávu o délce 1 až 256 znaků.",
                    );
                } else {
                    let args = vec![json!(guide.scope.account), json!(peer), json!(text)];
                    let request = self.send(ui, wire, SEND, args, SEND_REPLY);
                    let guide = self.guide.as_mut().unwrap();
                    let chat = guide.panel.chat.as_mut().unwrap();
                    match request {
                        Ok(id) => {
                            guide.send_request = Some((id, token));
                            guide.unconfirmed_token = None;
                            chat.sending = true;
                            chat.status = overlay_text(&self.lang, "Sending…", "Odesílám…");
                        }
                        Err(_) => {
                            guide.unconfirmed_token = Some(token);
                            chat.status = self
                                .lang
                                .t("ui.sending_could_not_be_confirmed_your_draft_is_kep_504246d");
                        }
                    }
                    guide.worker.show(guide.panel.clone());
                    return;
                }
            }
            _ => return,
        }
        guide.update_invites(&self.lang, &invitation_state);
        guide.worker.show(guide.panel.clone());
    }

    pub(super) fn guide_reply(&mut self, label: &str, id: &str, ok: bool, result: &Value) {
        let current = self.guide_scope();
        let state = self.guide_invite_state().to_owned();
        let Some(guide) = self
            .guide
            .as_mut()
            .filter(|g| current.as_ref() == Some(&g.scope) && g.worker.mapped())
        else {
            return;
        };
        let lang = &self.lang;
        match label {
            REPLY if guide.request.as_deref() == Some(id) => {
                guide.request = None;
                let Some(rows) = result.as_array().filter(|_| ok) else {
                    guide.friends_unavailable(lang);
                    return;
                };
                let friends = people_with_limit(rows, &guide.peers, &mut guide.next_token, 2000);
                guide.all_friends = friends.people;
                guide.peers = friends.peers;
                guide.friend_avatar_urls = friends.avatar_urls;
                guide.panel.people = guide.all_friends.iter().take(40).cloned().collect();
                guide.revoke_removed_profile();
                guide.replace_recipient_friends(lang);
                if !guide
                    .panel
                    .people
                    .iter()
                    .any(|person| person.token == guide.panel.selected)
                {
                    guide.panel.selected =
                        guide.panel.people.first().map_or(0, |person| person.token);
                }
                if let Some(chat) = guide.panel.chat.as_mut() {
                    if let Some(person) = guide.panel.people.iter().find(|p| p.token == chat.token)
                    {
                        chat.name = person.name.clone();
                        chat.presence = person.presence.clone();
                        chat.online = person.online;
                    } else if guide.inbox.peer(chat.token).is_none()
                        && !guide
                            .recipients
                            .chosen
                            .as_ref()
                            .is_some_and(|(person, _)| person.token == chat.token)
                        && guide.send_request.is_none()
                    {
                        guide.panel.chat = None;
                        guide.chat_request = None;
                    }
                }
                let count = guide.panel.people.iter().filter(|p| p.online).count();
                guide.panel.summary = if guide.panel.people.is_empty() {
                    lang.t("ui.no_friends_returned_by_xbox_decddb3")
                } else if !guide.panel.chat_available {
                    overlay_text(
                        lang,
                        "Xbox messages are unavailable.",
                        "Zprávy Xbox nejsou dostupné.",
                    )
                } else {
                    format!("{count} {}", lang.t("ui.online_0d21bd5").to_lowercase())
                };
                // A kept picture is republished only when its exact validated
                // source is still current, so this snapshot never carries a
                // row picture that no longer matches the reply.
                guide.sync_friend_avatars();
            }
            CHAT_REPLY
                if guide
                    .chat_request
                    .as_ref()
                    .is_some_and(|(request, _)| request == id) =>
            {
                let (_, token) = guide.chat_request.take().unwrap();
                if guide.chat_peer(token).is_none() {
                    return;
                }
                let Some(chat) = guide.panel.chat.as_mut().filter(|chat| chat.token == token)
                else {
                    return;
                };
                if let Some(rows) = result.as_array().filter(|_| ok) {
                    chat.messages = messages(rows, &chat.name, lang);
                    if !chat.sending && guide.unconfirmed_token != Some(token) {
                        chat.status = if chat.messages.is_empty() {
                            lang.t("social.no_messages_in_this_conversation_1e56e8")
                        } else {
                            String::new()
                        };
                    }
                } else if !chat.sending && guide.unconfirmed_token != Some(token) {
                    chat.status = overlay_text(
                        lang,
                        "Could not load Xbox messages.",
                        "Zprávy z Xboxu se nepodařilo načíst.",
                    );
                }
            }
            INVITE_REPLY
                if guide
                    .invite_request
                    .as_ref()
                    .is_some_and(|(request, _)| request == id) =>
            {
                let (_, token) = guide.invite_request.take().unwrap();
                let note = if !ok {
                    InviteNote::Unavailable
                } else {
                    match result["outcome"].as_str() {
                        Some("sent") => InviteNote::Sent,
                        Some("not-joinable") => InviteNote::NotJoinable,
                        Some("failed") => InviteNote::Failed,
                        _ => InviteNote::Unconfirmed,
                    }
                };
                guide.invite_note = Some((token, note));
                guide.update_invites(lang, &state);
                return;
            }
            SEND_REPLY
                if guide
                    .send_request
                    .as_ref()
                    .is_some_and(|(request, _)| request == id) =>
            {
                let (_, token) = guide.send_request.take().unwrap();
                let current_peer = guide.chat_peer(token).is_some();
                let Some(chat) = guide.panel.chat.as_mut().filter(|chat| chat.token == token)
                else {
                    return;
                };
                chat.sending = false;
                if !current_peer {
                    guide.panel.chat = None;
                    guide.chat_request = None;
                } else if ok && result["id"].as_str().is_some_and(|id| !id.is_empty()) {
                    chat.sent = chat.sent.wrapping_add(1);
                    chat.status = overlay_text(lang, "Message sent.", "Zpráva odeslána.");
                    guide.unconfirmed_token = None;
                } else {
                    guide.unconfirmed_token = Some(token);
                    chat.status =
                        lang.t("ui.sending_could_not_be_confirmed_your_draft_is_kep_504246d");
                }
                guide.chat_refresh = Instant::now();
            }
            _ => return,
        }
        guide.update_invites(lang, &state);
        guide.worker.show(guide.panel.clone());
    }
}

impl Guide {
    fn chat_avatar_url(&self, token: i32) -> Option<&str> {
        // A conversation opened from the inbox or recipient picker can have a
        // different local token from the same person in the Friends roster.
        let peer = self.chat_peer(token)?;
        if self.relationship_blocked.contains(peer) {
            return None;
        }
        self.friend_avatar_urls.get(peer).map(String::as_str)
    }

    /// The validated Friends source for one roster row, or `None` when the row
    /// token, the peer projection or the blocked state is no longer current.
    fn friend_avatar_source(&self, token: i32) -> Option<&str> {
        let peer = self.peers.get(&token)?;
        if self.relationship_blocked.contains(peer) {
            return None;
        }
        self.friend_avatar_urls.get(peer).map(String::as_str)
    }

    /// Republishable pictures: only cached pixels whose exact validated source
    /// is still current. The stored URL is the identity, so a changed or
    /// revoked source can never keep painting an older picture.
    fn friend_pictures(&self) -> HashMap<i32, AvatarPixels> {
        self.panel
            .people
            .iter()
            .filter_map(|person| {
                let (url, pixels) = self.friend_avatars.get(&person.token)?;
                (self.friend_avatar_source(person.token) == Some(url.as_str()))
                    .then(|| (person.token, pixels.clone()))
            })
            .collect()
    }

    /// Recomputes the panel map after the source set changed in place (for
    /// example after a block). Returns whether the published map changed, so
    /// the caller only pays for a `show` when a row picture actually goes away.
    pub(super) fn sync_friend_avatars(&mut self) -> bool {
        let wanted = self.friend_pictures();
        // Do not pin old image buffers as friends enter and leave the visible roster.
        self.friend_avatars.retain(|token, _| wanted.contains_key(token));
        if self.panel.friend_pictures == wanted {
            return false;
        }
        self.panel.friend_pictures = wanted;
        true
    }

    /// Caches one decoded roster avatar. The URL is kept only as identity for
    /// the exact source that produced these pixels; nothing is fetched here.
    fn cache_friend_avatar(&mut self, token: i32, url: &str, pixels: AvatarPixels) {
        self.friend_avatars.insert(token, (url.to_owned(), pixels));
    }

    fn begin_chat(&mut self, person: Person, lang: &crate::i18n::Lang) {
        if self
            .panel
            .chat
            .as_ref()
            .is_some_and(|chat| chat.token == person.token)
        {
            return;
        }
        self.panel.chat = Some(Chat {
            token: person.token,
            name: person.name,
            presence: person.presence,
            online: person.online,
            status: lang.t("social.desktop_loading"),
            ..Chat::default()
        });
        self.chat_request = None;
        self.chat_refresh = Instant::now();
    }
    fn online_friend(&self, token: i32) -> Option<&str> {
        let peer = self.chat_peer(token)?;
        if self.relationship_blocked.contains(peer) {
            return None;
        }
        self.panel
            .people
            .iter()
            .any(|person| {
                person.online && self.peers.get(&person.token).is_some_and(|id| id == peer)
            })
            .then_some(peer)
    }
    fn update_invites(&mut self, lang: &crate::i18n::Lang, state: &str) {
        let present = |token| self.online_friend(token).is_some();
        let chat = self.panel.chat.as_ref().map_or(0, |chat| chat.token);
        let available = |token| state == "ready" && self.invite_request.is_none() && present(token);
        let detail = |token| {
            if self.invite_request.is_some() {
                return overlay_text(
                    lang,
                    "Waiting for the game to confirm the invitation…",
                    "Čekám na potvrzení pozvánky od hry…",
                );
            }
            if let Some((_, note)) = self.invite_note.filter(|(peer, _)| *peer == token) {
                return note.text(lang);
            }
            let (en, cs) = match state {
                "ready" if token == 0 => {
                    ("Select a friend to invite.", "Vyber kamaráda pro pozvánku.")
                }
                "ready"
                    if self
                        .inbox
                        .peer(token)
                        .is_some_and(|peer| !self.peers.values().any(|id| id == peer)) =>
                {
                    (
                        "Game invitations in Guide require an Xbox friend.",
                        "Herní pozvánku z Guide lze poslat jen příteli na Xboxu.",
                    )
                }
                "ready" if !present(token) => ("This friend is offline.", "Kamarád je offline."),
                "ready" => (
                    "An online lobby with an open slot is required.",
                    "Pozvánka vyžaduje online lobby s volným místem.",
                ),
                "waiting-for-game" => (
                    "Start or join an online lobby to enable invitations.",
                    "Pro pozvánky otevři ve hře online lobby.",
                ),
                "verifying-player" => (
                    "Verifying the Xbox player for this game…",
                    "Ověřuji hráče Xbox pro tuto hru…",
                ),
                "player-unavailable" => (
                    "Could not verify the Xbox player. Checking again shortly.",
                    "Hráče Xbox se nepodařilo ověřit. Zkusím to znovu.",
                ),
                "different-player" => (
                    "The game is using a different Xbox player.",
                    "Ve hře je přihlášený jiný hráč Xbox.",
                ),
                "missing-title" => (
                    "This game has no verified Xbox title ID.",
                    "Hra nemá ověřené ID titulu Xbox.",
                ),
                "account-changed" => (
                    "The Xbox account changed. Restart the game.",
                    "Účet Xbox se změnil. Spusť hru znovu.",
                ),
                "bridge-unavailable" => (
                    "Could not connect to the game's invite service.",
                    "Službu pozvánek hry se nepodařilo připojit.",
                ),
                "sending" => (
                    "Waiting for the game to confirm the invitation…",
                    "Čekám na potvrzení pozvánky od hry…",
                ),
                "unconfirmed" => (
                    "Delivery unconfirmed. Restart the game before inviting again.",
                    "Odeslání nepotvrzeno. Před další pozvánkou restartuj hru.",
                ),
                "closed" => ("The game session has closed.", "Herní relace skončila."),
                _ => (
                    "The selected runtime does not support game invitations.",
                    "Vybraný runtime nepodporuje herní pozvánky.",
                ),
            };
            overlay_text(lang, en, cs)
        };
        let left = (available(self.panel.selected), detail(self.panel.selected));
        let right = (available(chat), detail(chat));
        if left != (self.panel.invite_enabled, self.panel.invite_reason.clone())
            || right
                != (
                    self.panel.chat_invite_enabled,
                    self.panel.chat_invite_reason.clone(),
                )
        {
            (self.panel.invite_enabled, self.panel.invite_reason) = left;
            (
                self.panel.chat_invite_enabled,
                self.panel.chat_invite_reason,
            ) = right;
            self.worker.show(self.panel.clone());
        }
    }
    fn friends_unavailable(&mut self, lang: &crate::i18n::Lang) {
        self.panel.summary = overlay_text(
            lang,
            "Xbox friends are unavailable.",
            "Přátelé z Xboxu nejsou dostupní.",
        );
        // Keep the last validated projection while this same game and account
        // are active; stale data never survives an owner or connection change.
        if self.recipients.filtering_friends() && self.panel.recipient.people.is_empty() {
            self.panel.recipient.status = overlay_text(
                lang,
                "Could not load Xbox friends.",
                "Přátele z Xboxu se nepodařilo načíst.",
            );
        }
        self.worker.show(self.panel.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    #[ignore = "run with the synthetic Windows SDK fixture in a network namespace"]
    fn cross_runtime_invite_reaches_both_surfaces_and_one_callback() {
        use std::io::{BufRead, BufReader, Write};
        use std::process::{Child, Command, Stdio};
        use std::rc::Rc;
        use slint::{ComponentHandle, Model, PhysicalSize};
        use slint::platform::{Platform, PlatformError, WindowAdapter};
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};

        struct Offscreen(Rc<MinimalSoftwareWindow>);
        impl Platform for Offscreen {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(self.0.clone())
            }
        }
        struct Reap(Child);
        impl Drop for Reap {
            fn drop(&mut self) {
                if self.0.try_wait().ok().flatten().is_none() {
                    let _ = self.0.kill();
                    let _ = self.0.wait();
                }
            }
        }

        let standalone = std::env::var_os("NEXUS_INVITE_LOOPBACK_FIXTURE")
            .expect("Run only through the isolated loopback script");
        let bridge = crate::core_game_invite::Bridge::fixture_start(123).unwrap();
        let mut command = Command::new(standalone);
        bridge.environment(&mut command);
        let mut child = Reap(command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap());
        let mut commands = child.0.stdin.take().unwrap();
        let mut output = BufReader::new(child.0.stdout.take().unwrap());
        let mut next = || {
            let mut line = String::new();
            assert_ne!(output.read_line(&mut line).unwrap(), 0, "SDK fixture ended early");
            line.trim_end().to_owned()
        };
        assert_eq!(next(), "HELLO_PROBE");
        assert!(bridge.query_identity());
        bridge.identity(Some("42"));
        writeln!(commands, "verified").unwrap();
        assert_eq!(next(), "PUBLISHED");

        let offers = bridge.incoming();
        assert_eq!(offers.len(), 1);
        let id = offers[0]["id"].as_str().unwrap();
        assert_eq!(offers[0]["sender"], "Ada Fixture");
        assert!(offers[0].get("uri").is_none());
        let mut snapshot = json!({
            "settings":{"firstRunCompleted":true,"interfaceLanguage":"en"},
            "auth":{"stored":true,"running":false,"username":"fixture-store","player":"fixture-player"},
            "games":[{"id":"fixture","title":"Fixture lobby"}],
            "gameOperation":{"id":"fixture-operation","kind":"launch","status":"running","gameId":"fixture","offline":false,"incomingInvites":offers}
        });
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
        let ui = App::new().unwrap();
        window.set_size(PhysicalSize::new(1280, 800));
        ui.show().unwrap();
        let (wire, requests) = Wire::capturing_for_tests();
        let mut controller = Controller::new(crate::i18n::Lang::new("en"));
        controller.implemented.extend([FRIENDS.into(), crate::core_game_invite::ACCEPT.into()]);
        controller.guide_display.status = crate::native_overlay::DisplayCapability::Ready;
        controller.social_open = true;
        controller.social.tab = "friends".into();
        controller.apply_snapshot(&ui, &snapshot);
        assert!(ui.get_social_open() && !ui.get_social_in_detail());
        assert!(controller.current_input_scope(&ui).starts_with("social:"));
        let scope = controller.guide_scope().expect("synthetic owned game");
        controller.guide = Some(Guide::new(scope, Worker::fixture_mapped(), Panel {
            heading: "Friends".into(),
            incoming_title: "Pozvánky".into(),
            accept_label: crate::controller::game_invite_controller::join_label(&controller.lang),
            ..Panel::default()
        }));
        controller.update_guide_incoming();
        let panel = controller.guide.as_ref().unwrap().panel.clone();
        let social = ui.get_social_incoming_invites();
        assert_eq!(social.row_count(), 1);
        let row = social.row_data(0).unwrap();
        assert_eq!(row.id, id);
        assert_eq!(ui.get_social_invite_accept(), "Join");
        assert_eq!(panel.accept_label, "Join");
        assert_eq!(panel.incoming.len(), 1);
        assert_eq!(panel.incoming[0].token, row.focus_id);
        assert_eq!(panel.incoming[0].detail, row.detail.as_str());
        assert!(requests.try_recv().is_err(), "display is never acceptance");
        assert_eq!(bridge.fixture_exchange(&["events", "0"]).0, 0x8000_000a,
            "the game mailbox stays pending before either explicit Join");

        let pressed = crate::native_overlay::fixture_press_incoming(panel).expect("enabled overlay control");
        controller.guide_action(&ui, &wire, Action::AcceptIncoming(pressed));
        let frame = requests.try_recv().expect("overlay must issue the real Core request");
        let request: Value = serde_json::from_slice(&frame[4..]).unwrap();
        assert_eq!(request["method"], crate::core_game_invite::ACCEPT);
        assert_eq!(request["args"], json!(["fixture-operation", "fixture-player", id]));
        controller.intent(&ui, &wire, "fixture", &crate::domain::connection::Connection::Ready,
            "social-runtime-invite-accept", id, "fixture-operation");
        assert!(requests.try_recv().is_err(), "a second surface cannot queue a second acceptance");

        bridge.accept(request["args"][2].as_str().unwrap()).unwrap();
        let rpc = request["id"].as_str().unwrap();
        wire.complete_request(rpc);
        controller.response(&ui, &wire, rpc, true, &json!({"queued":true}), None);
        writeln!(commands, "accept").unwrap();
        drop(commands);
        assert_eq!(next(), "ACTIVATED 1");
        assert!(child.0.wait().unwrap().success());
        assert!(bridge.accept(id).is_err(), "retired offer cannot activate again");
        assert!(bridge.incoming().is_empty());
        snapshot["gameOperation"]["incomingInvites"] = json!([]);
        controller.apply_snapshot(&ui, &snapshot);
        controller.update_guide_incoming();
        assert_eq!(ui.get_social_incoming_invites().row_count(), 0);
        assert!(controller.guide.as_ref().unwrap().panel.incoming.is_empty());
        controller.stop_guide();
    }

    #[test]
    fn overlay_scope_requires_a_running_owned_launch_and_changes_with_account_or_game() {
        let mut snapshot = json!({"gameOperation":{"id":"nexus-runner-a","gameId":"saved-game","kind":"launch","status":"running"},"auth":{"stored":true,"username":"login-a","player":"player-a"}});
        let first = Scope::current(&Json::from_value(&snapshot)).unwrap();
        snapshot["gameOperation"]["status"] = "finalizing".into();
        assert!(Scope::current(&Json::from_value(&snapshot)).is_none());
        snapshot["gameOperation"]["status"] = "running".into();
        snapshot["gameOperation"]["id"] = "nexus-runner-b".into();
        assert_ne!(Scope::current(&Json::from_value(&snapshot)).unwrap(), first);
        snapshot["gameOperation"]["id"] = "nexus-runner-a".into();
        snapshot["auth"]["username"] = "login-b".into();
        assert_ne!(Scope::current(&Json::from_value(&snapshot)).unwrap(), first);
        snapshot["auth"]["running"] = true.into();
        assert!(Scope::current(&Json::from_value(&snapshot)).is_none());
        snapshot["auth"]["running"] = false.into();
        snapshot["auth"]["stored"] = false.into();
        assert!(Scope::current(&Json::from_value(&snapshot)).is_none());
    }

    #[test]
    fn party_guide_tokens_survive_reorder_but_not_disconnect_or_a_new_session() {
        let mut map = PartyTokens::default();
        let rows = |reverse| {
            let mut rows = vec![
                ("mic-on".to_owned(), "Microphone".to_owned(), true),
                ("leave".to_owned(), "Leave".to_owned(), true),
            ];
            if reverse {
                rows.reverse();
            }
            rows.into_iter()
                .map(|(key, label, enabled)| crate::generated::PartyAction {
                    key: key.into(),
                    label: label.into(),
                    enabled,
                    ..Default::default()
                })
                .collect()
        };
        let first = map.update("4", rows(false));
        assert_eq!(
            map.resolve(first[0].token),
            Some(("4".into(), "mic-on".into()))
        );
        assert_eq!(map.update("4", rows(true))[1].token, first[0].token);
        map.update("5", rows(false));
        assert!(map.resolve(first[0].token).is_none());
        let changed = map.update("5", rows(false));
        map.update("5", vec![]);
        let reopened = map.update("5", rows(false));
        assert!(map.resolve(changed[0].token).is_none());
        assert_ne!(reopened[0].token, changed[0].token);
    }

    #[test]
    fn overlay_people_projection_only_contains_bounded_display_data() {
        let rows: Vec<_> = (1..=45).map(|i| json!({"gamertag":"Friend\n", "presence":"Game".repeat(100), "online":true, "xuid":i.to_string(), "avatarUrl":"not-forwarded"})).collect();
        let mut next = 0;
        let first = people_with_limit(&rows, &HashMap::new(), &mut next, 40);
        assert_eq!(first.people.len(), 40);
        assert_eq!(first.people[0].name, "Friend");
        assert_eq!(first.people[0].presence.len(), 120);
        assert!(first.people[0].online);
        assert!(first.avatar_urls.is_empty());
        let selected = first.people[0].token;
        let switched = people_with_limit(
            &[rows[1].clone(), rows[0].clone()],
            &first.peers,
            &mut next,
            40,
        );
        assert_eq!(
            switched.people[1].token, selected,
            "Reordering cannot change the original recipient"
        );
        assert_eq!(switched.peers[&selected], "1");
        let empty = people_with_limit(
            &[json!({"gamertag":"Invalid", "xuid":"not a recipient"})],
            &switched.peers,
            &mut next,
            40,
        );
        assert!(!empty.peers.contains_key(&selected));
    }

    #[test]
    fn guide_chat_avatar_uses_only_current_validated_friend_for_the_exact_peer() {
        const AVATAR: &str = "https://gamerpic.xboxlive.com/fixture.png?size=96";
        let rows = [
            json!({"xuid":"1","gamertag":"Same name","avatarUrl":AVATAR}),
            json!({"xuid":"2","gamertag":"Same name","avatarUrl":"https://example.test/fixture.png"}),
            json!({"xuid":"3","gamertag":"Userinfo","avatarUrl":"https://user@gamerpic.xboxlive.com/fixture.png"}),
            json!({"xuid":"4","gamertag":"Port","avatarUrl":"https://gamerpic.xboxlive.com:8443/fixture.png"}),
            json!({"xuid":"5","gamertag":"Inline","avatarUrl":"data:image/png;base64,AA=="}),
            json!({"xuid":"6","gamertag":"Long","avatarUrl":format!("{AVATAR}{}", "a".repeat(2048))}),
            json!({"xuid":"7","gamertag":"Control","avatarUrl":format!("{AVATAR}\n")}),
        ];
        let mut next = 0;
        let friends = people_with_limit(&rows, &HashMap::new(), &mut next, 40);
        assert_eq!(friends.avatar_urls.len(), 1);
        let first = friends.people[0].clone();
        let other = friends.people[1].clone();
        let mut guide = Guide::new(
            Scope {
                operation: "fixture".into(),
                game: "fixture".into(),
                account: "fixture".into(),
                login: None,
                player: None,
            },
            Worker::fixture_failure(false),
            Panel::default(),
        );
        guide.peers = friends.peers;
        guide.friend_avatar_urls = friends.avatar_urls;
        assert_eq!(guide.chat_avatar_url(first.token), Some(AVATAR));
        assert_eq!(guide.chat_avatar_url(other.token), None);
        assert_eq!(guide.chat_avatar_url(50), None);

        guide.recipients.chosen = Some((Person { token: 50, ..first }, "1".into()));
        assert_eq!(guide.chat_avatar_url(50), Some(AVATAR));
        guide.relationship_blocked.insert("1".into());
        assert_eq!(guide.chat_avatar_url(50), None);
        guide.relationship_blocked.clear();
        guide.friend_avatar_urls.clear();
        assert_eq!(guide.chat_avatar_url(50), None);
    }

    #[test]
    fn guide_friend_pictures_follow_the_current_validated_source_per_row() {
        const AVATAR: &str = "https://gamerpic.xboxlive.com/fixture.png?size=96";
        const SECOND: &str = "https://avatar-ssl.xboxlive.com/fixture.png";
        let scope = || Scope {
            operation: "fixture".into(),
            account: "fixture".into(),
            login: None,
            player: None,
            game: "fixture".into(),
        };
        let mut next = 0;
        let friends = people_with_limit(
            &[
                json!({"xuid":"1","gamertag":"Loaded","avatarUrl":AVATAR}),
                json!({"xuid":"2","gamertag":"Fallback"}),
            ],
            &HashMap::new(),
            &mut next,
            40,
        );
        let mut guide = Guide::new(scope(), Worker::fixture_failure(false), Panel::default());
        let loaded = friends.people[0].clone();
        let neighbour = friends.people[1].clone();
        guide.panel.people = friends.people;
        guide.peers = friends.peers;
        guide.friend_avatar_urls = friends.avatar_urls;
        let decode = |rgb: [u8; 4]| {
            AvatarPixels::from_image(&slint::Image::from_rgba8(
                slint::SharedPixelBuffer::clone_from_slice(&rgb.repeat(16), 4, 4),
            ))
            .unwrap()
        };
        let first = decode([247, 20, 129, 255]);
        guide.cache_friend_avatar(loaded.token, AVATAR, first.clone());
        assert!(guide.sync_friend_avatars());
        assert_eq!(guide.panel.friend_pictures.len(), 1);
        assert!(guide.panel.friend_pictures[&loaded.token] == first);
        assert!(!guide.panel.friend_pictures.contains_key(&neighbour.token));
        assert!(!guide.sync_friend_avatars(), "unchanged map must not publish");

        // A row whose validated source changed must not keep the old picture.
        guide.friend_avatar_urls.insert("1".into(), SECOND.to_owned());
        assert!(guide.sync_friend_avatars());
        assert!(guide.panel.friend_pictures.is_empty());
        // The same source replaced by a re-decoded image is the only change.
        let second = decode([9, 9, 9, 255]);
        guide.friend_avatar_urls.insert("1".into(), AVATAR.to_owned());
        guide.cache_friend_avatar(loaded.token, AVATAR, second.clone());
        assert!(guide.sync_friend_avatars());
        assert!(guide.panel.friend_pictures[&loaded.token] == second);

        // A revoked or blocked row drops out in the same publish.
        guide.relationship_blocked.insert("1".into());
        assert!(guide.sync_friend_avatars());
        assert!(guide.panel.friend_pictures.is_empty());
        guide.relationship_blocked.clear();
        guide.friend_avatar_urls.clear();
        guide.cache_friend_avatar(loaded.token, AVATAR, second);
        assert!(!guide.sync_friend_avatars());
        assert!(guide.panel.friend_pictures.is_empty());

        // Removal from the roster clears immediately even if a token lingers.
        let mut next = 0;
        let narrowed = people_with_limit(
            &[json!({"xuid":"2","gamertag":"Fallback"})],
            &guide.peers,
            &mut next,
            40,
        );
        guide.panel.people = narrowed.people;
        guide.peers = narrowed.peers;
        guide.friend_avatar_urls = narrowed.avatar_urls;
        guide.cache_friend_avatar(loaded.token, AVATAR, decode([1, 2, 3, 255]));
        assert!(!guide.sync_friend_avatars());
        assert!(guide.panel.friend_pictures.is_empty());
        assert!(guide.friend_avatars.is_empty());
    }

    #[test]
    fn guide_party_filter_reaches_friends_beyond_the_visible_roster() {
        let mut rows = (1..=120)
            .map(|i| json!({"xuid":i.to_string(),"gamertag":format!("Friend {i:03}")}))
            .collect::<Vec<_>>();
        rows[119]["gamertag"] = "Unique late friend".into();
        let mut next = 0;
        let friends = people_with_limit(&rows, &HashMap::new(), &mut next, 2000);
        assert_eq!(friends.people.len(), 120);
        assert!(!friends.people[..40]
            .iter()
            .any(|p| p.name == "Unique late friend"));
        let mut guide = Guide::new(
            Scope {
                operation: "fixture".into(),
                account: "fixture".into(),
                login: None,
                player: None,
                game: "fixture".into(),
            },
            Worker::fixture_failure(false),
            Panel::default(),
        );
        guide.all_friends = friends.people;
        guide.peers = friends.peers;
        guide.next_token = next;
        let options = guide.peers.values().cloned().collect();
        let lang = crate::i18n::Lang::new("en");
        guide.open_party_recipient("17", options, &lang);
        assert_eq!(guide.panel.recipient.people.len(), 60);
        guide.test_filter_party("UNIQUE", &lang);
        assert_eq!(guide.panel.recipient.people[0].name, "Unique late friend");
        assert_eq!(guide.panel.recipient.people.len(), 1);
    }
    #[test]
    fn guide_failure_notice_is_scoped_one_shot_and_only_outside_foreground() {
        use slint::platform::{
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
            Platform, PlatformError, WindowAdapter,
        };
        use std::rc::Rc;
        struct Headless(Rc<MinimalSoftwareWindow>);
        impl Platform for Headless {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(self.0.clone())
            }
        }
        slint::platform::set_platform(Box::new(Headless(MinimalSoftwareWindow::new(
            RepaintBufferType::NewBuffer,
        ))))
        .unwrap();
        let ui = App::new().unwrap();
        let (wire, requests) = Wire::capturing_for_tests();
        let mut controller = Controller::new(crate::i18n::Lang::new("en"));
        controller.implemented.push(FRIENDS.into());
        controller.guide_display.status = crate::native_overlay::DisplayCapability::Ready;
        let state = |id: &str, status: &str| json!({"settings":{"firstRunCompleted":true},"gameOperation":{"id":id,"gameId":"fixture","kind":"launch","status":status},"auth":{"stored":true,"username":"private-fixture"}});
        controller.apply_snapshot(&ui, &state("owned", "running"));
        let fail = |controller: &mut Controller, mapped: bool| {
            let worker = Worker::fixture_failure(mapped);
            assert!(worker.finished());
            controller.guide = Some(Guide::new(
                controller.guide_scope().unwrap(),
                worker,
                Panel::default(),
            ));
            controller.advance_guide(&ui, &wire, true);
        };
        let mut delivered = vec![];
        let mut emit =
            |title: &str, body: &str| delivered.push((title.to_string(), body.to_string()));
        fail(&mut controller, false);
        assert!(controller
            .toast
            .as_ref()
            .unwrap()
            .1
            .contains("could not open"));
        controller.deliver_guide_problem(false, &mut emit);
        controller.deliver_guide_problem(false, &mut emit);
        fail(&mut controller, true);
        assert!(controller
            .toast
            .as_ref()
            .unwrap()
            .1
            .contains("closed unexpectedly"));
        controller.deliver_guide_problem(false, &mut emit);
        fail(&mut controller, false);
        controller.deliver_guide_problem(true, &mut emit);
        controller.deliver_guide_problem(false, &mut emit);
        fail(&mut controller, true);
        controller.apply_snapshot(&ui, &state("replacement", "running"));
        controller.deliver_guide_problem(false, &mut emit);
        let worker = Worker::fixture_failure(true);
        controller.guide = Some(Guide::new(
            controller.guide_scope().unwrap(),
            worker,
            Panel::default(),
        ));
        controller.stop_guide();
        controller.advance_guide(&ui, &wire, true);
        controller.deliver_guide_problem(false, &mut emit);
        let worker = Worker::fixture_failure(false);
        controller.guide = Some(Guide::new(
            controller.guide_scope().unwrap(),
            worker,
            Panel::default(),
        ));
        controller.apply_snapshot(&ui, &state("replacement", "complete"));
        controller.advance_guide(&ui, &wire, true);
        controller.deliver_guide_problem(false, &mut emit);
        assert_eq!(
            delivered,
            [
                (
                    "Nexus Overlay".into(),
                    "Nexus Overlay could not open. Reopen the overlay and try again.".into()
                ),
                (
                    "Nexus Overlay".into(),
                    "Nexus Overlay closed unexpectedly. Reopen the overlay and try again.".into()
                )
            ]
        );
        assert!(requests.try_recv().is_err());
    }

    #[test]
    #[ignore = "requires a connected Wayland compositor with layer-shell"]
    fn overlay_owned_session_routes_chat_and_unmaps_on_game_exit() {
        use slint::platform::{
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
            Platform, PlatformError, WindowAdapter,
        };
        use std::rc::Rc;

        struct Offscreen(Rc<MinimalSoftwareWindow>);
        impl Platform for Offscreen {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(self.0.clone())
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window))).unwrap();
        let ui = App::new().unwrap();
        let (wire, requests) = Wire::capturing_for_tests();
        let mut controller = Controller::new(crate::i18n::Lang::new("en"));
        controller.guide_display.status = crate::native_overlay::DisplayCapability::Ready;
        controller.page = "library".into();
        controller.implemented.extend(
            [
                FRIENDS,
                CONVERSATION,
                SEND,
                INVITE,
                profile::PEOPLE,
                inbox::READ,
                crate::core_game_invite::ACCEPT,
                crate::core_game_invite::CHOOSE,
                crate::core_game_invite::CANCEL,
            ]
            .into_iter()
            .map(str::to_owned),
        );
        assert!(!controller.guide_enabled());
        controller.toggle_guide_from_shortcut(&ui, true);
        assert!(
            !controller.guide_open(),
            "Global trigger requires a game session"
        );
        let mut snapshot = json!({"gameOperation":{"id":"nexus-runner-test","gameId":"owned-fixture","kind":"launch","status":"running","offline":false},"games":[{"id":"owned-fixture","title":"Fixture title"}],"auth":{"stored":true,"username":"inert-store","player":"inert"}});
        controller.apply_snapshot(&ui, &snapshot);
        assert!(
            controller.guide_enabled(),
            "Fixture launch and account should admit the action"
        );
        controller.toggle_guide(&ui, true);
        assert!(
            !controller.guide_open(),
            "Settings action is not a global trigger"
        );
        controller.toggle_guide_from_shortcut(&ui, false);
        assert!(
            !controller.guide_open(),
            "Disconnected launcher may not open the overlay"
        );
        controller.toggle_guide_from_shortcut(&ui, true);
        let deadline = Instant::now() + Duration::from_secs(5);
        let frame = loop {
            controller.advance_guide(&ui, &wire, true);
            if let Ok(frame) = requests.try_recv() {
                break frame;
            }
            assert!(
                Instant::now() < deadline,
                "No friends request after compositor map"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let request: Value = serde_json::from_slice(&frame[4..]).unwrap();
        assert_eq!(request["method"], FRIENDS);
        assert_eq!(request["window"], "main");
        assert_eq!(request["args"], json!([]));
        let id = request["id"].as_str().unwrap();
        controller.guide_reply(
            REPLY,
            "different-request",
            true,
            &json!([{"gamertag":"Wrong view"}]),
        );
        assert!(controller.guide.as_ref().unwrap().panel.people.is_empty());
        wire.complete_request(id);
        controller.response(
            &ui,
            &wire,
            id,
            true,
            &json!([{"gamertag":"Inert friend", "presence":"Online", "online":true, "xuid":"123"}]),
            None,
        );
        assert_eq!(
            controller.guide.as_ref().unwrap().panel.people[0].name,
            "Inert friend"
        );
        let token = controller.guide.as_ref().unwrap().panel.people[0].token;
        let queue =
            |ctrl: &Controller, action| ctrl.guide.as_ref().unwrap().worker.fixture_action(action);
        let next_request = || -> Value {
            serde_json::from_slice(
                &requests
                    .try_recv()
                    .expect("Expected bounded fixture request")[4..],
            )
            .unwrap()
        };
        let inbox_answer = |ctrl: &mut Controller, req: &Value, ok: bool, data: Value| {
            let id = req["id"].as_str().unwrap();
            wire.complete_request(id);
            ctrl.response(&ui, &wire, id, ok, &data, None);
        };
        let party_methods = crate::core_party::METHODS.iter().copied().chain([
            crate::core_social::PARTY_ACTIVE,
            crate::core_social::PARTY_INVITES,
        ]);
        controller
            .implemented
            .extend(party_methods.map(str::to_owned));
        snapshot["partyVoice"] = json!({"phase":"connected","session":"16","mic":false,"peers":[]});
        controller.apply_snapshot(&ui, &snapshot);
        controller.advance_guide(&ui, &wire, true);
        queue(&controller, Action::ShowParty(true));
        controller.advance_guide(&ui, &wire, true);
        for (method, result) in [
            (crate::core_social::PARTY_ACTIVE, json!({"count":0})),
            (crate::core_social::PARTY_INVITES, json!([])),
        ] {
            let request = next_request();
            assert_eq!(request["method"], method);
            inbox_answer(&mut controller, &request, true, result);
        }
        let party_button = |ctrl: &Controller, label: &str| {
            ctrl.guide
                .as_ref()
                .unwrap()
                .panel
                .party
                .actions
                .iter()
                .find(|row| row.label == label && row.enabled)
                .unwrap_or_else(|| panic!("Expected enabled Guide Party action: {label}"))
                .token
        };
        let choose = |ctrl: &mut Controller| {
            queue(ctrl, Action::Party(party_button(ctrl, "Choose recipient…")));
            ctrl.advance_guide(&ui, &wire, true);
            let panel = &ctrl.guide.as_ref().unwrap().panel.recipient;
            assert!(panel.party_picker && panel.visit > 0);
            let token = panel
                .people
                .iter()
                .find(|p| p.name == "Inert friend")
                .unwrap()
                .token;
            queue(ctrl, Action::ChooseRecipient(panel.visit, token));
        };
        let confirm = |ctrl: &Controller| party_button(ctrl, "Invite to Party: Inert friend");
        choose(&mut controller);
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        let cancelled = confirm(&controller);
        queue(
            &controller,
            Action::Party(party_button(&controller, "Cancel recipient selection")),
        );
        queue(&controller, Action::Party(cancelled));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        choose(&mut controller);
        controller.advance_guide(&ui, &wire, true);
        let expired = confirm(&controller);
        snapshot["partyVoice"]["session"] = "17".into();
        controller.apply_snapshot(&ui, &snapshot);
        queue(&controller, Action::Party(expired));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        choose(&mut controller);
        controller.advance_guide(&ui, &wire, true);
        let joined = confirm(&controller);
        snapshot["partyVoice"]["peers"] = json!([{"xuid":"123","muted":false}]);
        controller.apply_snapshot(&ui, &snapshot);
        queue(&controller, Action::Party(joined));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        snapshot["partyVoice"]["peers"] = json!([]);
        controller.apply_snapshot(&ui, &snapshot);
        controller.advance_guide(&ui, &wire, true);
        choose(&mut controller);
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        let selected = confirm(&controller);
        queue(&controller, Action::Party(selected));
        queue(&controller, Action::Party(selected));
        controller.advance_guide(&ui, &wire, true);
        let invite = next_request();
        assert_eq!(invite["method"], crate::core_party::INVITE);
        assert_eq!(invite["args"], json!(["inert-store", "inert", "17", "123"]));
        assert!(requests.try_recv().is_err());
        inbox_answer(&mut controller, &invite, true, json!({"queued":true}));
        controller.advance_guide(&ui, &wire, true);
        eprintln!("[guide-party-invite] selection read-only; cancel, generation and membership retire confirmation; exactly one separate Invite");
        queue(&controller, Action::ShowParty(false));
        controller.advance_guide(&ui, &wire, true);
        let profile_party = |c: &Controller| {
            c.guide
                .as_ref()?
                .panel
                .profile
                .as_ref()?
                .party
                .as_ref()
                .map(|(t, _)| *t)
        };
        let load_profile = |c: &mut Controller| {
            queue(c, Action::OpenProfile(token));
            c.advance_guide(&ui, &wire, true);
            assert!(
                profile_party(c).is_none(),
                "Loading details must not offer Party"
            );
            let details = next_request();
            assert_eq!(details["args"], json!(["profile", "123"]));
            inbox_answer(
                c,
                &details,
                true,
                json!({"xuid":"123","isSelf":false,"gamertag":"Inert friend"}),
            );
            c.advance_guide(&ui, &wire, true);
            let history = next_request();
            assert_eq!(history["args"], json!(["games", "123"]));
            inbox_answer(c, &history, true, json!({"items":[]}));
            profile_party(c).expect("A loaded current friend can open the Party chooser")
        };
        let old_visit = load_profile(&mut controller);
        queue(&controller, Action::CloseProfile);
        controller.advance_guide(&ui, &wire, true);
        let old_session = load_profile(&mut controller);
        assert_ne!(old_visit, old_session);
        queue(&controller, Action::ProfileParty(old_visit));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        assert!(profile_party(&controller).is_some());
        snapshot["partyVoice"]["session"] = "18".into();
        controller.apply_snapshot(&ui, &snapshot);
        queue(&controller, Action::ProfileParty(old_session));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        let current = profile_party(&controller).unwrap();
        assert_ne!(old_session, current);
        queue(&controller, Action::ProfileParty(current));
        queue(&controller, Action::ProfileParty(current));
        controller.advance_guide(&ui, &wire, true);
        for (method, result) in [
            (crate::core_social::PARTY_ACTIVE, json!({"count":0})),
            (crate::core_social::PARTY_INVITES, json!([])),
        ] {
            let req = next_request();
            assert_eq!(req["method"], method);
            inbox_answer(&mut controller, &req, true, result);
        }
        assert!(requests.try_recv().is_err());
        assert!(controller.guide.as_ref().unwrap().panel.profile.is_none());
        queue(&controller, Action::Party(confirm(&controller)));
        controller.advance_guide(&ui, &wire, true);
        let invite = next_request();
        assert_eq!(invite["method"], crate::core_party::INVITE);
        assert_eq!(invite["args"], json!(["inert-store", "inert", "18", "123"]));
        inbox_answer(&mut controller, &invite, true, json!({"queued":true}));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        eprintln!("[guide-profile-party] stale profile and session rejected; profile button only stages, separate Invite sent once");
        queue(&controller, Action::ShowParty(false));
        controller.advance_guide(&ui, &wire, true);
        snapshot["partyVoice"] = json!({"phase":"idle","session":"18","mic":false,"peers":[]});
        controller.apply_snapshot(&ui, &snapshot);
        let proposal = load_profile(&mut controller);
        queue(&controller, Action::ProfileParty(proposal));
        controller.advance_guide(&ui, &wire, true);
        for (method, result) in [
            (crate::core_social::PARTY_ACTIVE, json!({"count":0})),
            (crate::core_social::PARTY_INVITES, json!([])),
        ] {
            let req = next_request();
            assert_eq!(req["method"], method);
            inbox_answer(&mut controller, &req, true, result);
        }
        assert!(requests.try_recv().is_err());
        controller.advance_guide(&ui, &wire, true);
        let draft_panel = &controller.guide.as_ref().unwrap().panel.party;
        assert!(draft_panel.detail.contains("No invitation has been sent"));
        assert!(!draft_panel
            .actions
            .iter()
            .any(|row| row.label.starts_with("Invite to Party:")));
        queue(
            &controller,
            Action::Party(party_button(&controller, "Start a Party")),
        );
        controller.advance_guide(&ui, &wire, true);
        let start = next_request();
        assert_eq!(start["method"], crate::core_party::START);
        assert!(requests.try_recv().is_err());
        snapshot["partyVoice"] =
            json!({"phase":"connecting","session":"19","mic":false,"peers":[]});
        controller.apply_snapshot(&ui, &snapshot);
        controller.advance_guide(&ui, &wire, true);
        inbox_answer(&mut controller, &start, true, json!({"queued":true}));
        snapshot["partyVoice"]["phase"] = "connected".into();
        controller.apply_snapshot(&ui, &snapshot);
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::Party(confirm(&controller)));
        controller.advance_guide(&ui, &wire, true);
        let invite = next_request();
        assert_eq!(invite["method"], crate::core_party::INVITE);
        assert_eq!(invite["args"], json!(["inert-store", "inert", "19", "123"]));
        inbox_answer(&mut controller, &invite, true, json!({"queued":true}));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        eprintln!("[guide-party-draft] disconnected profile stages only; explicit Start and scoped acknowledgement, then one separate Invite");
        queue(
            &controller,
            Action::Party(party_button(&controller, "Turn microphone on")),
        );
        controller.advance_guide(&ui, &wire, true);
        let mic = next_request();
        assert_eq!(mic["method"], crate::core_party::MIC);
        assert_eq!(mic["args"], json!(["inert-store", "inert", "19", true]));
        let leave_token = party_button(&controller, "Leave Party");
        queue(&controller, Action::Party(leave_token));
        queue(&controller, Action::Party(leave_token));
        controller.advance_guide(&ui, &wire, true);
        let leave = next_request();
        assert_eq!(leave["method"], crate::core_party::LEAVE);
        assert_eq!(leave["args"], json!(["inert-store", "inert", "19"]));
        assert!(requests.try_recv().is_err());
        snapshot["partyVoice"]["phase"] = "leaving".into();
        controller.apply_snapshot(&ui, &snapshot);
        inbox_answer(&mut controller, &leave, true, json!({"queued":true}));
        inbox_answer(&mut controller, &mic, false, Value::Null);
        assert!(controller.guide.as_ref().unwrap().party_error.is_empty());
        assert!(controller.guide.as_ref().unwrap().panel.party.open);
        controller.guide_action(&ui, &wire, Action::OpenInbox);
        let panel = &controller.guide.as_ref().unwrap().panel;
        assert!(
            !panel.party.open && panel.inbox.open,
            "Messages switches from Party without toggling it first"
        );
        controller.guide_action(&ui, &wire, Action::ShowFriends);
        assert!(
            requests.try_recv().is_err(),
            "Tab navigation did not send a write"
        );
        snapshot.as_object_mut().unwrap().remove("partyVoice");
        controller.apply_snapshot(&ui, &snapshot);
        controller.implemented.retain(|method| {
            !crate::core_party::METHODS.contains(&method.as_str())
                && method != crate::core_social::PARTY_ACTIVE
                && method != crate::core_social::PARTY_INVITES
        });
        eprintln!("[guide-party] Leave interrupts pending mic request; exact account/session sent once and late error ignored");
        queue(&controller, Action::ChooseDirectory(42));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::ChooseDirectory(1));
        controller.advance_guide(&ui, &wire, true);
        let recent = next_request();
        assert_eq!(recent["method"], directory::METHOD);
        assert_eq!(recent["args"], json!(["recent", null]));
        queue(&controller, Action::ChooseDirectory(2));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        inbox_answer(
            &mut controller,
            &recent,
            true,
            json!({"items":[{"xuid":"333","gamertag":"Old recent player"}],"truncated":false}),
        );
        assert!(controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .directory
            .people
            .is_empty());
        controller.advance_guide(&ui, &wire, true);
        let suggestion = next_request();
        assert_eq!(suggestion["args"], json!(["suggested", null]));
        inbox_answer(
            &mut controller,
            &suggestion,
            true,
            json!({"items":[{"xuid":"456","gamertag":"Suggested fixture","reason":"Fixture reason"}],"truncated":true}),
        );
        let current = &controller.guide.as_ref().unwrap().panel.directory;
        assert!(current.status.contains("incomplete"));
        assert_eq!(current.people[0].presence, "Fixture reason");
        let previous = current.people[0].token;
        queue(&controller, Action::ChooseDirectory(3));
        queue(&controller, Action::DirectoryProfile(previous));
        controller.advance_guide(&ui, &wire, true);
        let incoming = next_request();
        assert_eq!(incoming["args"], json!(["received-requests", null]));
        assert!(requests.try_recv().is_err());
        inbox_answer(&mut controller, &incoming, false, Value::Null);
        assert!(controller.guide.as_ref().unwrap().panel.directory.refresh);
        queue(&controller, Action::RefreshDirectory);
        controller.advance_guide(&ui, &wire, true);
        let retry_directory = next_request();
        assert_eq!(retry_directory["args"], incoming["args"]);
        inbox_answer(
            &mut controller,
            &retry_directory,
            true,
            json!({"items":[],"truncated":false}),
        );
        queue(&controller, Action::ChooseDirectory(4));
        controller.advance_guide(&ui, &wire, true);
        let sent_requests = next_request();
        assert_eq!(sent_requests["args"], json!(["sent-requests", null]));
        inbox_answer(
            &mut controller,
            &sent_requests,
            true,
            json!({"items":[],"truncated":false}),
        );
        queue(&controller, Action::ChooseDirectory(5));
        controller.advance_guide(&ui, &wire, true);
        let blocked_directory = next_request();
        assert_eq!(blocked_directory["args"], json!(["blocked", null]));
        inbox_answer(
            &mut controller,
            &blocked_directory,
            true,
            json!({"items":[{"xuid":"444","gamertag":"Blocked fixture"}],"truncated":false}),
        );
        let blocked_token = controller.guide.as_ref().unwrap().panel.directory.people[0].token;
        assert!(controller.guide_blocks_peer("444"));
        let relationship_read = crate::social_relationship::READ;
        let relationship_write = crate::social_relationship::CHANGE;
        controller
            .implemented
            .extend([relationship_read, relationship_write].map(str::to_owned));
        queue(&controller, Action::DirectoryProfile(blocked_token));
        controller.advance_guide(&ui, &wire, true);
        let directory_profile = next_request();
        assert_eq!(directory_profile["args"], json!(["profile", "444"]));
        let check_blocked = next_request();
        assert_eq!(check_blocked["method"], relationship_read);
        assert_eq!(check_blocked["args"], json!(["444"]));
        inbox_answer(&mut controller, &directory_profile, false, Value::Null);
        let state = |blocked| json!({"xuid":"444","favorite":false,"isFriend":false,"blocked":blocked,"requestState":"none","isFollowing":false,"isFollower":false});
        inbox_answer(&mut controller, &check_blocked, true, state(true));
        let options = &controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .profile
            .as_ref()
            .unwrap()
            .relationship
            .choices;
        assert_eq!(options.len(), 1);
        assert_eq!(options[0].label, "Unblock");
        let unblock = options[0].token;
        queue(&controller, Action::Relationship(unblock));
        controller.advance_guide(&ui, &wire, true);
        let unblocked = next_request();
        assert_eq!(unblocked["method"], relationship_write);
        assert_eq!(unblocked["args"], json!(["inert", "444", "unblock"]));
        inbox_answer(
            &mut controller,
            &unblocked,
            true,
            json!({"success":true,"xuid":"444"}),
        );
        let unblocked_read = next_request();
        assert_eq!(unblocked_read["method"], relationship_read);
        inbox_answer(&mut controller, &unblocked_read, true, state(false));
        assert!(!controller.guide_blocks_peer("444"));
        queue(&controller, Action::CloseProfile);
        queue(&controller, Action::DirectoryProfile(blocked_token));
        controller.advance_guide(&ui, &wire, true);
        let refreshed = next_request();
        assert_eq!(refreshed["args"], blocked_directory["args"]);
        assert!(requests.try_recv().is_err());
        inbox_answer(
            &mut controller,
            &refreshed,
            true,
            json!({"items":[],"truncated":false}),
        );
        controller.implemented.retain(|method| {
            !matches!(
                method.as_str(),
                crate::social_relationship::READ | crate::social_relationship::CHANGE
            )
        });
        queue(&controller, Action::ChooseDirectory(0));
        controller.advance_guide(&ui, &wire, true);
        let friend_refresh = next_request();
        assert_eq!(friend_refresh["method"], FRIENDS);
        inbox_answer(
            &mut controller,
            &friend_refresh,
            true,
            json!([{"gamertag":"Inert friend","presence":"Online","online":true,"xuid":"123"}]),
        );
        eprintln!("[guide-people] five exact lists, stale reply/token and wrong index refused, retry/partial details, verified blocked-row Unblock and refresh");
        queue(&controller, Action::FindPlayer);
        controller.advance_guide(&ui, &wire, true);
        let picker = &controller.guide.as_ref().unwrap().panel.recipient;
        let find_visit = picker.visit;
        assert!(picker.profile_picker);
        queue(&controller, Action::EditRecipient(find_visit, "Ada".into()));
        queue(&controller, Action::OpenProfile(token));
        controller.advance_guide(&ui, &wire, true);
        assert!(
            requests.try_recv().is_err(),
            "Typing and hidden People rows must not issue requests"
        );
        queue(
            &controller,
            Action::SearchRecipient(find_visit, "Ada".into()),
        );
        controller.advance_guide(&ui, &wire, true);
        let find = next_request();
        assert_eq!(find["method"], recipient::SEARCH);
        assert_eq!(find["args"], json!(["search", "Ada"]));
        inbox_answer(
            &mut controller,
            &find,
            true,
            json!({"items":[{"xuid":"543","gamertag":"Ada fixture"}],"truncated":false}),
        );
        let found_token = controller.guide.as_ref().unwrap().panel.recipient.people[0].token;
        queue(
            &controller,
            Action::ChooseRecipient(find_visit, found_token + 1),
        );
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(
            &controller,
            Action::ChooseRecipient(find_visit, found_token),
        );
        controller.advance_guide(&ui, &wire, true);
        let exact_profile = next_request();
        assert_eq!(exact_profile["args"], json!(["profile", "543"]));
        assert!(requests.try_recv().is_err());
        assert!(controller.guide.as_ref().unwrap().panel.chat.is_none());
        inbox_answer(
            &mut controller,
            &exact_profile,
            true,
            json!({"xuid":"543","gamertag":"Exact Ada"}),
        );
        assert_eq!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .profile
                .as_ref()
                .unwrap()
                .person
                .name,
            "Exact Ada"
        );
        queue(&controller, Action::CloseProfile);
        queue(&controller, Action::FindPlayer);
        controller.advance_guide(&ui, &wire, true);
        let cancel_find = controller.guide.as_ref().unwrap().panel.recipient.visit;
        assert_ne!(cancel_find, find_visit);
        queue(
            &controller,
            Action::SearchRecipient(cancel_find, "Grace".into()),
        );
        controller.advance_guide(&ui, &wire, true);
        let pending_find = next_request();
        queue(&controller, Action::CancelNewChat(cancel_find));
        controller.advance_guide(&ui, &wire, true);
        inbox_answer(
            &mut controller,
            &pending_find,
            true,
            json!({"items":[{"xuid":"654","gamertag":"Cancelled"}]}),
        );
        assert!(controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .recipient
            .people
            .is_empty());
        assert!(requests.try_recv().is_err());
        eprintln!("[guide-people-search] explicit query, hidden controls ignored, exact profile instead of chat, late reply cannot reopen picker");
        queue(&controller, Action::OpenInbox);
        controller.advance_guide(&ui, &wire, true);
        let inbox_request = next_request();
        assert_eq!(inbox_request["method"], inbox::READ);
        assert_eq!(inbox_request["args"], json!([]));
        inbox_answer(&mut controller, &inbox_request, false, Value::Null);
        assert!(controller.guide.as_ref().unwrap().panel.inbox.retry);
        queue(&controller, Action::RetryInbox);
        controller.advance_guide(&ui, &wire, true);
        let retry_inbox = next_request();
        assert_eq!(retry_inbox["method"], inbox::READ);
        let rows = json!([
            {"id":"outside-friends","type":"OneToOne","participants":["789"],"gamertag":"Inert outside friend list","unread":true,"lastMessage":{"hidden":true,"text":"DO NOT DISPLAY"}},
            {"id":"group","type":"Group","participants":["123","789"],"gamertag":"Group"},
            {"id":"duplicate-a","type":"OneToOne","participants":["555"],"gamertag":"First duplicate"},
            {"id":"duplicate-b","type":"OneToOne","participants":["555"],"gamertag":"Second duplicate"}
        ]);
        inbox_answer(&mut controller, &retry_inbox, true, rows.clone());
        let inbox_rows = &controller.guide.as_ref().unwrap().panel.inbox.rows;
        assert_eq!(inbox_rows.len(), 4);
        let inbox_token = inbox_rows[0].token;
        assert!(inbox_token > 0 && inbox_token != token);
        assert!(inbox_rows[0].unread);
        assert!(!inbox_rows[0].preview.contains("DO NOT DISPLAY"));
        assert!(inbox_rows[1..].iter().all(|row| row.token == 0));
        queue(&controller, Action::OpenInboxChat(0));
        queue(&controller, Action::OpenInboxChat(token));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::OpenInboxChat(inbox_token));
        controller.advance_guide(&ui, &wire, true);
        let conversation = next_request();
        assert_eq!(conversation["method"], CONVERSATION);
        assert_eq!(conversation["args"], json!(["789"]));
        assert!(controller
            .guide
            .as_ref()
            .unwrap()
            .online_friend(inbox_token)
            .is_none());
        inbox_answer(
            &mut controller,
            &conversation,
            true,
            json!([{"text":"Outside-friends message","timestamp":"2026-11-24T10:00:00Z","mine":false}]),
        );
        assert_eq!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .chat
                .as_ref()
                .unwrap()
                .messages[0]
                .text,
            "Outside-friends message"
        );
        queue(
            &controller,
            Action::Send(token, "Hidden friend must not receive this".into()),
        );
        queue(&controller, Action::Send(inbox_token, "Inert reply".into()));
        controller.advance_guide(&ui, &wire, true);
        let reply = next_request();
        assert_eq!(reply["method"], SEND);
        assert_eq!(reply["args"], json!(["inert", "789", "Inert reply"]));
        assert!(requests.try_recv().is_err());
        inbox_answer(&mut controller, &reply, true, json!({"id":"sent-inert"}));
        queue(&controller, Action::CloseChat);
        controller.advance_guide(&ui, &wire, true);
        assert!(controller.guide.as_ref().unwrap().panel.inbox.open);
        queue(&controller, Action::NewChat);
        controller.advance_guide(&ui, &wire, true);
        let picker = &controller.guide.as_ref().unwrap().panel.recipient;
        let picker_id = picker.visit;
        let old_friend = picker.people[0].token;
        queue(&controller, Action::EditRecipient(picker_id, "Al".into()));
        queue(&controller, Action::ChooseRecipient(picker_id, old_friend));
        queue(&controller, Action::SearchRecipient(picker_id, "A".into()));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(
            &controller,
            Action::SearchRecipient(picker_id, "  Alpha  ".into()),
        );
        controller.advance_guide(&ui, &wire, true);
        let alpha = next_request();
        assert_eq!(alpha["method"], recipient::SEARCH);
        assert_eq!(alpha["args"], json!(["search", "Alpha"]));
        queue(&controller, Action::EditRecipient(picker_id, "Beta".into()));
        controller.advance_guide(&ui, &wire, true);
        inbox_answer(
            &mut controller,
            &alpha,
            true,
            json!({"items":[{"xuid":"912","gamertag":"Expired result"}]}),
        );
        assert!(controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .recipient
            .people
            .is_empty());
        queue(
            &controller,
            Action::SearchRecipient(picker_id, "Beta".into()),
        );
        controller.advance_guide(&ui, &wire, true);
        let beta = next_request();
        assert_eq!(beta["args"], json!(["search", "Beta"]));
        inbox_answer(
            &mut controller,
            &beta,
            true,
            json!({"items":[{"xuid":"987","gamertag":"Beta player"}],"truncated":false}),
        );
        let beta_token = controller.guide.as_ref().unwrap().panel.recipient.people[0].token;
        queue(&controller, Action::ChooseRecipient(picker_id, beta_token));
        controller.advance_guide(&ui, &wire, true);
        let beta_chat = next_request();
        assert_eq!(beta_chat["method"], CONVERSATION);
        assert_eq!(beta_chat["args"], json!(["987"]));
        assert!(
            requests.try_recv().is_err(),
            "Selecting a search result must not send a message"
        );
        inbox_answer(&mut controller, &beta_chat, true, json!([]));
        queue(&controller, Action::CloseChat);
        queue(&controller, Action::NewChat);
        controller.advance_guide(&ui, &wire, true);
        let picker = &controller.guide.as_ref().unwrap().panel.recipient;
        let new_visit = picker.visit;
        let friend = picker.people[0].token;
        assert_ne!(new_visit, picker_id);
        queue(&controller, Action::ChooseRecipient(picker_id, beta_token));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::ChooseRecipient(new_visit, friend));
        controller.advance_guide(&ui, &wire, true);
        let friend_chat = next_request();
        assert_eq!(friend_chat["method"], CONVERSATION);
        assert_eq!(friend_chat["args"], json!(["123"]));
        inbox_answer(&mut controller, &friend_chat, true, json!([]));
        queue(&controller, Action::CloseChat);
        queue(&controller, Action::NewChat);
        controller.advance_guide(&ui, &wire, true);
        let cancel_visit = controller.guide.as_ref().unwrap().panel.recipient.visit;
        queue(&controller, Action::CancelNewChat(cancel_visit));
        controller.advance_guide(&ui, &wire, true);
        assert_eq!(controller.guide.as_ref().unwrap().panel.recipient.visit, 0);
        assert!(controller.guide.as_ref().unwrap().panel.inbox.open);
        assert!(requests.try_recv().is_err());
        eprintln!("[guide-new-chat] explicit bounded search, edited/stale results rejected, remote and friend conversations only read, cancel restores inbox");
        queue(&controller, Action::ShowFriends);
        controller.advance_guide(&ui, &wire, true);
        assert!(!controller.guide.as_ref().unwrap().panel.inbox.open);
        queue(&controller, Action::OpenInbox);
        controller.advance_guide(&ui, &wire, true);
        let late = next_request();
        queue(&controller, Action::OpenInboxChat(inbox_token));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::ShowFriends);
        controller.advance_guide(&ui, &wire, true);
        inbox_answer(&mut controller, &late, true, rows);
        assert!(controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .inbox
            .rows
            .is_empty());
        eprintln!("[guide-inbox] exact main-window read/retry, hidden preview, disabled group/duplicate, exact nonfriend chat+send, stale row/reply rejected");
        queue(&controller, Action::OpenChat(token + 1));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::OpenChat(token));
        controller.advance_guide(&ui, &wire, true);
        let read = next_request();
        assert_eq!(read["method"], CONVERSATION);
        assert_eq!(read["args"], json!(["123"]));
        let read_id = read["id"].as_str().unwrap();
        wire.complete_request(read_id);
        controller.response(&ui, &wire, read_id, true, &json!([
            {"text":"Hello from the fixture", "timestamp":"2026-11-24T10:00:00Z","mine":false,"hidden":false}
        ]), None);
        assert_eq!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .chat
                .as_ref()
                .unwrap()
                .messages[0]
                .text,
            "Hello from the fixture"
        );
        let answer_profile = |ctrl: &mut Controller, request: &Value, ok: bool, value: Value| {
            let id = request["id"].as_str().unwrap();
            wire.complete_request(id);
            ctrl.response(&ui, &wire, id, ok, &value, None);
        };
        queue(&controller, Action::OpenProfile(token + 1));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::OpenProfile(token));
        queue(
            &controller,
            Action::Send(token, "Hidden chat must not send".into()),
        );
        controller.advance_guide(&ui, &wire, true);
        let first = next_request();
        assert_eq!(first["method"], profile::PEOPLE);
        assert_eq!(first["window"], "main");
        assert_eq!(first["args"], json!(["profile", "123"]));
        assert!(requests.try_recv().is_err());
        answer_profile(
            &mut controller,
            &first,
            true,
            json!({"xuid":"456","gamertag":"Foreign player"}),
        );
        assert!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .profile
                .as_ref()
                .unwrap()
                .retry
        );
        queue(&controller, Action::RetryProfile);
        controller.advance_guide(&ui, &wire, true);
        let retry = next_request();
        assert_eq!(retry["args"], first["args"]);
        answer_profile(
            &mut controller,
            &retry,
            true,
            json!({"xuid":"123","gamertag":"Confirmed friend","gamerscore":"125","bio":"Inert bio"}),
        );
        controller.advance_guide(&ui, &wire, true);
        let history = next_request();
        assert_eq!(history["args"], json!(["games", "123"]));
        answer_profile(
            &mut controller,
            &history,
            true,
            json!({"items":[{"name":"Fixture game","currentGamerscore":5,"totalGamerscore":25}]}),
        );
        let card = controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .profile
            .as_ref()
            .unwrap();
        assert_eq!(card.person.name, "Confirmed friend");
        assert_eq!(card.score, "125 Gamerscore");
        assert_eq!(card.about, "Inert bio");
        assert_eq!(card.history, ["Fixture game · 5/25 G"]);
        use crate::social_relationship as relation_api;
        controller
            .implemented
            .extend([relation_api::READ, relation_api::CHANGE].map(str::to_owned));
        controller.advance_guide(&ui, &wire, true);
        let relationship_read = next_request();
        assert_eq!(relationship_read["method"], relation_api::READ);
        assert_eq!(relationship_read["args"], json!(["123"]));
        let state = |favorite| json!({"xuid":"123","favorite":favorite,"isFriend":true,"blocked":false,"requestState":"none","isFollowing":false,"isFollower":false});
        answer_profile(&mut controller, &relationship_read, true, state(false));
        let key = |ctrl: &Controller, label: &str| {
            ctrl.guide
                .as_ref()
                .unwrap()
                .panel
                .profile
                .as_ref()
                .unwrap()
                .relationship
                .choices
                .iter()
                .find(|row| row.label == label)
                .unwrap()
                .token
        };
        let remove = key(&controller, "Remove friend");
        queue(&controller, Action::ConfirmRelationship(remove, true));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::Relationship(remove));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        let confirm = controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .profile
            .as_ref()
            .unwrap()
            .relationship
            .confirm_token;
        assert_ne!(confirm, remove);
        queue(&controller, Action::ConfirmRelationship(confirm + 1, true));
        queue(&controller, Action::ConfirmRelationship(confirm, false));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::ConfirmRelationship(confirm, true));
        queue(&controller, Action::Relationship(remove));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        let favorite = key(&controller, "Add to favourites");
        queue(&controller, Action::Relationship(favorite));
        queue(&controller, Action::Relationship(favorite));
        controller.advance_guide(&ui, &wire, true);
        let mark = next_request();
        assert_eq!(mark["method"], relation_api::CHANGE);
        assert_eq!(mark["window"], "main");
        assert_eq!(mark["args"], json!(["inert", "123", "favorite"]));
        assert!(requests.try_recv().is_err());
        answer_profile(
            &mut controller,
            &mark,
            true,
            json!({"success":true,"xuid":"999"}),
        );
        queue(&controller, Action::Relationship(favorite));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        let pane = &controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .profile
            .as_ref()
            .unwrap()
            .relationship;
        assert!(pane.choices.is_empty());
        assert!(pane.status.contains("Refresh before"));
        let refresh = pane.refresh_token;
        queue(&controller, Action::RefreshRelationship(refresh));
        controller.advance_guide(&ui, &wire, true);
        let read = next_request();
        assert_eq!(read["method"], relation_api::READ);
        answer_profile(&mut controller, &read, true, state(true));
        let unmark = key(&controller, "Remove from favourites");
        queue(&controller, Action::Relationship(unmark));
        controller.advance_guide(&ui, &wire, true);
        let verified = next_request();
        assert_eq!(verified["args"], json!(["inert", "123", "unfavorite"]));
        answer_profile(
            &mut controller,
            &verified,
            true,
            json!({"success":true,"xuid":"123"}),
        );
        let fresh = next_request();
        assert_eq!(fresh["method"], relation_api::READ);
        assert_eq!(fresh["args"], json!(["123"]));
        answer_profile(&mut controller, &fresh, true, state(false));
        eprintln!("[guide-relationship] allowlisted choices, distinct confirmation, Cancel+stale rejection, exact account/peer writes, ambiguous no replay, confirmed readback");
        queue(&controller, Action::CloseProfile);
        controller.advance_guide(&ui, &wire, true);
        let new_roster = next_request();
        assert_eq!(new_roster["method"], FRIENDS);
        answer_profile(
            &mut controller,
            &new_roster,
            true,
            json!([{"gamertag":"Inert friend","presence":"Online","online":true,"xuid":"123"}]),
        );
        assert_eq!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .chat
                .as_ref()
                .unwrap()
                .messages[0]
                .text,
            "Hello from the fixture"
        );
        queue(
            &controller,
            Action::OpenProfile(crate::native_overlay::OWN_PROFILE),
        );
        controller.advance_guide(&ui, &wire, true);
        let own = next_request();
        assert_eq!(own["args"], json!(["profile", "me"]));
        queue(&controller, Action::CloseProfile);
        controller.advance_guide(&ui, &wire, true);
        answer_profile(
            &mut controller,
            &own,
            true,
            json!({"xuid":"41","gamertag":"Closed profile","isSelf":true}),
        );
        assert!(controller.guide.as_ref().unwrap().panel.profile.is_none());
        assert!(requests.try_recv().is_err());
        eprintln!("[guide-profile] exact friend and own reads, mismatched reply retry, history, hidden chat protected, old reply ignored after Back");
        queue(&controller, Action::Send(token + 1, "Wrong peer".into()));
        queue(&controller, Action::Send(token, "x".repeat(257)));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(&controller, Action::Send(token, "Fixture message".into()));
        queue(&controller, Action::Send(token, "Duplicate".into()));
        controller.advance_guide(&ui, &wire, true);
        let sent = next_request();
        assert_eq!(sent["method"], SEND);
        assert_eq!(sent["args"], json!(["inert", "123", "Fixture message"]));
        assert!(requests.try_recv().is_err());
        let sent_id = sent["id"].as_str().unwrap();
        controller.guide_reply(SEND_REPLY, "wrong-send-reply", true, &json!({"id":"wrong"}));
        assert!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .chat
                .as_ref()
                .unwrap()
                .sending
        );
        wire.complete_request(sent_id);
        controller.response(&ui, &wire, sent_id, false, &Value::Null, None);
        assert_eq!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .chat
                .as_ref()
                .unwrap()
                .sent,
            0
        );
        queue(&controller, Action::Send(token, "Fixture message".into()));
        controller.advance_guide(&ui, &wire, true);
        let retry = next_request();
        assert_eq!(retry["args"], sent["args"]);
        let retry_id = retry["id"].as_str().unwrap();
        wire.complete_request(retry_id);
        controller.response(
            &ui,
            &wire,
            retry_id,
            true,
            &json!({"id":"fixture-confirmation"}),
            None,
        );
        assert_eq!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .chat
                .as_ref()
                .unwrap()
                .sent,
            1
        );
        queue(&controller, Action::Invite(token));
        // Consume the refresh after message confirmation; unavailable invitations
        // must never emit an invite request regardless of a stale worker click.
        controller.advance_guide(&ui, &wire, true);
        let refresh = next_request();
        assert_eq!(refresh["method"], CONVERSATION);
        assert!(requests.try_recv().is_err());
        snapshot["gameOperation"]["inviteState"] = "ready".into();
        controller.apply_snapshot(&ui, &snapshot);
        queue(&controller, Action::Invite(token + 1));
        queue(&controller, Action::Invite(token));
        queue(&controller, Action::Invite(token));
        controller.advance_guide(&ui, &wire, true);
        let invite = next_request();
        assert_eq!(invite["method"], INVITE);
        assert_eq!(invite["args"], json!(["nexus-runner-test", "inert", "123"]));
        assert!(requests.try_recv().is_err());
        assert!(!controller.guide.as_ref().unwrap().panel.invite_enabled);
        controller.guide_reply(
            INVITE_REPLY,
            "wrong-invite-reply",
            true,
            &json!({"outcome":"sent"}),
        );
        assert!(controller.guide.as_ref().unwrap().invite_request.is_some());
        let invite_id = invite["id"].as_str().unwrap();
        wire.complete_request(invite_id);
        controller.response(
            &ui,
            &wire,
            invite_id,
            true,
            &json!({"outcome":"not-joinable"}),
            None,
        );
        assert!(controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .invite_reason
            .contains("Xbox did not confirm the invite"));
        const OUT: &str = "12345678-1234-1234-1234-123456789010";
        const CANCELLED: &str = "12345678-1234-1234-1234-123456789011";
        snapshot["gameOperation"]["invitePickerRequests"] =
            json!([{"id":OUT,"phase":"choosing"},{"id":CANCELLED,"phase":"choosing"}]);
        controller.apply_snapshot(&ui, &snapshot);
        assert!(
            !controller.advance_runtime_invite_picker(&ui, &wire),
            "an open Guide owns the reveal; no desktop focus change"
        );
        assert!(!controller.social_open);
        let req = next_request();
        assert_eq!(req["method"], FRIENDS);
        let id = req["id"].as_str().unwrap();
        wire.complete_request(id);
        controller.response(
            &ui,
            &wire,
            id,
            true,
            &json!([{"xuid":"77","gamertag":"Fixture picker friend"}]),
            None,
        );
        controller.advance_guide(&ui, &wire, true);
        let panel = &controller.guide.as_ref().unwrap().panel;
        assert_eq!(panel.outgoing.len(), 2);
        assert_eq!(panel.recipients.last().unwrap(), "Fixture picker friend");
        let first = panel.outgoing[0].token;
        let second = panel.outgoing[1].token;
        queue(&controller, Action::StageOutgoing(first, "Foreign".into()));
        queue(&controller, Action::SubmitOutgoing(first, true));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        queue(
            &controller,
            Action::StageOutgoing(first, "Fixture picker friend".into()),
        );
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        assert_eq!(
            controller.runtime_picker_rows(&controller.recipient_options())[0].recipient,
            "Fixture picker friend"
        );
        queue(&controller, Action::SubmitOutgoing(first, true));
        queue(&controller, Action::SubmitOutgoing(second, false));
        controller.advance_guide(&ui, &wire, true);
        let req = next_request();
        assert_eq!(req["method"], crate::core_game_invite::CHOOSE);
        assert_eq!(req["window"], "main");
        assert_eq!(
            req["args"],
            json!(["nexus-runner-test", "inert", OUT, "77"])
        );
        assert!(requests.try_recv().is_err());
        let id = req["id"].as_str().unwrap();
        wire.complete_request(id);
        controller.response(&ui, &wire, id, true, &json!({"phase":"sending"}), None);
        controller.advance_guide(&ui, &wire, true);
        assert!(!controller.guide.as_ref().unwrap().panel.outgoing[0].choosing);
        queue(&controller, Action::SubmitOutgoing(second, false));
        controller.advance_guide(&ui, &wire, true);
        let req = next_request();
        assert_eq!(req["method"], crate::core_game_invite::CANCEL);
        assert_eq!(
            req["args"],
            json!(["nexus-runner-test", "inert", CANCELLED])
        );
        let id = req["id"].as_str().unwrap();
        wire.complete_request(id);
        controller.response(&ui, &wire, id, true, &json!({"phase":"cancelled"}), None);
        snapshot["gameOperation"]["invitePickerRequests"][0]["phase"] = "sent".into();
        snapshot["gameOperation"]["invitePickerRequests"][1]["phase"] = "cancelled".into();
        controller.apply_snapshot(&ui, &snapshot);
        controller.advance_guide(&ui, &wire, true);
        assert!(controller.guide.as_ref().unwrap().panel.outgoing[0]
            .phase
            .to_lowercase()
            .contains("sent"));
        queue(&controller, Action::SubmitOutgoing(first, false));
        eprintln!("[guide-outgoing] no-desktop-takeover=true staged-locally=true exact-choose-and-cancel=true shared-pending=true runtime-sent=true");
        const OFFER: &str = "12345678-1234-1234-1234-123456789abc";
        const OTHER: &str = "12345678-1234-1234-1234-123456789abd";
        let expiry = chrono::Utc::now().timestamp_millis() + 60_000;
        snapshot["gameOperation"]["incomingInvites"] = json!([
            {"id":OFFER,"sender":"Fixture sender","expires":expiry},
            {"id":OTHER,"sender":"Second sender","expires":expiry}
        ]);
        controller.apply_snapshot(&ui, &snapshot);
        controller.advance_guide(&ui, &wire, true);
        let rows = &controller.guide.as_ref().unwrap().panel.incoming;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].title, "Fixture title");
        assert!(rows[0].detail.contains("Fixture sender"));
        let accept = rows[0].token;
        let other = rows[1].token;
        queue(&controller, Action::CloseChat);
        queue(&controller, Action::OpenInbox);
        queue(&controller, Action::AcceptIncoming(accept));
        queue(
            &controller,
            Action::OpenProfile(crate::native_overlay::OWN_PROFILE),
        );
        controller.advance_guide(&ui, &wire, true);
        let inbox_only = next_request();
        assert_eq!(inbox_only["method"], inbox::READ);
        assert!(
            requests.try_recv().is_err(),
            "Hidden People controls may not queue an invite or profile read"
        );
        queue(&controller, Action::ShowFriends);
        controller.advance_guide(&ui, &wire, true);
        inbox_answer(&mut controller, &inbox_only, true, json!([]));
        queue(&controller, Action::AcceptIncoming(accept - 1));
        queue(&controller, Action::AcceptIncoming(accept));
        queue(&controller, Action::AcceptIncoming(other));
        controller.advance_guide(&ui, &wire, true);
        let accepted = next_request();
        assert_eq!(accepted["window"], "main");
        assert_eq!(accepted["method"], crate::core_game_invite::ACCEPT);
        assert_eq!(
            accepted["args"],
            json!(["nexus-runner-test", "inert", OFFER])
        );
        assert!(
            requests.try_recv().is_err(),
            "one pending accept across both surfaces"
        );
        assert!(controller.incoming_invite_rows().iter().all(|r| !r.enabled));
        let request = accepted["id"].as_str().unwrap();
        wire.complete_request(request);
        controller.response(&ui, &wire, request, false, &Value::Null, None);
        controller.advance_guide(&ui, &wire, true);
        assert!(!controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .incoming_failure
            .is_empty());
        controller.queue_incoming_invite(&ui, &wire, OFFER, "nexus-runner-test");
        let accepted = next_request();
        queue(&controller, Action::AcceptIncoming(other));
        controller.advance_guide(&ui, &wire, true);
        assert!(
            requests.try_recv().is_err(),
            "main-window request also blocks Guide"
        );
        let request = accepted["id"].as_str().unwrap();
        wire.complete_request(request);
        controller.response(&ui, &wire, request, true, &json!({"queued":true}), None);
        controller.advance_guide(&ui, &wire, true);
        assert_eq!(
            controller
                .guide
                .as_ref()
                .unwrap()
                .panel
                .incoming
                .iter()
                .map(|row| row.token)
                .collect::<Vec<_>>(),
            [other]
        );
        queue(&controller, Action::OpenProfile(token));
        controller.advance_guide(&ui, &wire, true);
        let inspected = next_request();
        assert_eq!(inspected["args"], json!(["profile", "123"]));
        answer_profile(
            &mut controller,
            &inspected,
            true,
            json!({"xuid":"123","gamertag":"Inert friend","isSelf":false}),
        );
        controller.advance_guide(&ui, &wire, true);
        let history = next_request();
        assert_eq!(history["args"], json!(["games", "123"]));
        let read = next_request();
        assert_eq!(read["method"], relation_api::READ);
        answer_profile(&mut controller, &history, true, json!({"items":[]}));
        answer_profile(&mut controller, &read, true, state(false));
        let block = key(&controller, "Block player");
        queue(&controller, Action::Relationship(block));
        controller.advance_guide(&ui, &wire, true);
        assert!(requests.try_recv().is_err());
        let confirm = controller
            .guide
            .as_ref()
            .unwrap()
            .panel
            .profile
            .as_ref()
            .unwrap()
            .relationship
            .confirm_token;
        queue(&controller, Action::ConfirmRelationship(confirm, true));
        controller.advance_guide(&ui, &wire, true);
        let blocked = next_request();
        assert_eq!(blocked["method"], relation_api::CHANGE);
        assert_eq!(blocked["args"], json!(["inert", "123", "block"]));
        assert!(controller.guide_blocks_peer("123"));
        queue(&controller, Action::AcceptIncoming(other));
        queue(&controller, Action::Invite(token));
        queue(
            &controller,
            Action::Send(token, "Queued before shutdown".into()),
        );
        snapshot["gameOperation"]["status"] = "finalizing".into();
        controller.apply_snapshot(&ui, &snapshot);
        assert!(
            !controller.guide_open(),
            "A terminal snapshot must stop the overlay immediately"
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while controller.guide.is_some() {
            assert!(
                Instant::now() < deadline,
                "Overlay worker must settle after game exit"
            );
            controller.advance_guide(&ui, &wire, true);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            requests.try_recv().is_err(),
            "Closed overlay may not poll Social"
        );
        assert!(!controller.guide_enabled());
        answer_profile(
            &mut controller,
            &blocked,
            true,
            json!({"success":true,"xuid":"123"}),
        );
        assert!(
            requests.try_recv().is_err(),
            "Late relationship response must not reopen Guide or read a previous peer"
        );
        eprintln!("[guide-relationship-close] exact confirmed block command and late write reply ignored after exit");
        eprintln!("[guide-owned-layer] incoming=true exact-main-frame=true shared-pending=true failure-visible=true accepted-row-removed=true exit-revokes=true");
    }
}
