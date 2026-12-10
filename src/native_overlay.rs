//! Owned Wayland layer with an independent Slint context. The worker receives
//! only the current view model, never commands, credentials or a Core handle.
// Slint's generated code re-reads every in-property per expression, so the
// compiler's unused-variable lint cannot see uses inside the markup.
#![allow(unused_variables)]
use nix::poll::{poll, PollFd, PollFlags};
use nix::sys::memfd::{memfd_create, MemFdCreateFlag};
use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, ModelRc, PhysicalSize, VecModel};
use std::cell::Cell;
use std::collections::VecDeque;
use std::error::Error;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_pointer, wl_region, wl_seat, wl_shm,
    wl_shm_pool, wl_surface,
};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

use crate::guide_process::GuideProcess;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
#[path = "native_overlay_display.rs"]
mod display;
#[path = "native_overlay_keyboard.rs"]
mod keyboard;
#[path = "native_overlay_x11.rs"]
mod x11;
pub(crate) use display::{Capability as DisplayCapability, Probe as DisplayProbe};
#[path = "native_overlay_notice.rs"]
mod notice;
#[path = "native_overlay_achievement_audio.rs"]
mod achievement_audio;
pub(crate) use notice::{Notice, NoticeKind, NoticeWorker};

const WIDTH: u32 = 328;
const CHAT_WIDTH: u32 = 760;
const HEIGHT: u32 = 433;
const MAX_DIMENSION: u32 = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Person {
    pub token: i32,
    pub name: String,
    pub presence: String,
    pub online: bool,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Side {
    #[default]
    Left,
    Right,
}
// Position is measured inward from the configured horizontal edge. Keep
// that edge stable when the same Guide expands to its two-column chat layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Placement {
    edge: i32,
    top: i32,
}
impl Default for Placement {
    fn default() -> Self {
        Self { edge: 24, top: 24 }
    }
}
impl Placement {
    fn moved(self, side: Side, dx: i32, dy: i32) -> Self {
        let inward = if side == Side::Left {
            dx
        } else {
            dx.saturating_neg()
        };
        Self {
            edge: self.edge.saturating_add(inward),
            top: self.top.saturating_add(dy),
        }
    }
    fn clamped(self, bounds: (u32, u32), size: (u32, u32)) -> Self {
        Self {
            edge: self.edge.clamp(0, bounds.0.saturating_sub(size.0) as i32),
            top: self.top.clamp(0, bounds.1.saturating_sub(size.1) as i32),
        }
    }
    fn wayland(self, side: Side) -> (zwlr_layer_surface_v1::Anchor, (i32, i32, i32, i32)) {
        use zwlr_layer_surface_v1::Anchor;
        match side {
            Side::Left => (Anchor::Top | Anchor::Left, (self.top, 0, 0, self.edge)),
            Side::Right => (Anchor::Top | Anchor::Right, (self.top, self.edge, 0, 0)),
        }
    }
}
fn drag_zone(width: u32, position: LogicalPosition) -> bool {
    let bar = 344.0f32.min(width.saturating_sub(8) as f32);
    let x = position.x - (width as f32 - bar) / 2.;
    // Matches the isolated logo/grip, not the tabs or Close.
    x >= 3. && x < (if bar >= 285. { 72. } else { 42. }) && (4.0..46.0).contains(&position.y)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Message {
    pub author: String,
    pub text: String,
    pub time: String,
    pub mine: bool,
}
// Decoded pixels are thread-safe; Slint images belong to their own renderer.
#[derive(Clone, Debug)]
pub(crate) struct AvatarPixels(Arc<slint::SharedPixelBuffer<slint::Rgba8Pixel>>);

impl AvatarPixels {
    pub(crate) fn from_image(image: &slint::Image) -> Option<Self> {
        image.to_rgba8().map(|pixels| Self(Arc::new(pixels)))
    }

    fn image(&self) -> slint::Image {
        slint::Image::from_rgba8(self.0.as_ref().clone())
    }
}

impl PartialEq for AvatarPixels {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for AvatarPixels {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Chat {
    pub token: i32,
    pub name: String,
    pub presence: String,
    pub online: bool,
    pub avatar: Option<AvatarPixels>,
    pub messages: Vec<Message>,
    pub status: String,
    pub sending: bool,
    pub sent: i32,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IncomingInvite {
    pub token: i32,
    pub title: String,
    pub detail: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutgoingInvite {
    pub token: i32,
    pub title: String,
    pub phase: String,
    pub choosing: bool,
    pub can_choose: bool,
    pub can_send: bool,
    pub can_cancel: bool,
    pub recipient: String,
    pub send_label: String,
}

pub(crate) const OWN_PROFILE: i32 = -1;
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RelationshipPanel {
    pub status: String,
    pub choices: Vec<RelationshipButton>,
    pub confirm_token: i32,
    pub confirm_label: String,
    pub confirm_detail: String,
    pub cancel_label: String,
    pub refresh_token: i32,
    pub refresh_label: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RelationshipButton {
    pub token: i32,
    pub label: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProfilePane {
    pub person: Person,
    pub relationship: RelationshipPanel,
    pub party: Option<(i32, String)>,
    pub status: String,
    pub score: String,
    pub about: String,
    pub location: String,
    pub history: Vec<String>,
    pub history_status: String,
    pub retry: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct InboxPanel {
    pub available: bool,
    pub open: bool,
    pub status: String,
    pub retry: bool,
    pub retry_label: String,
    pub rows: Vec<InboxRow>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InboxRow {
    pub token: i32,
    pub name: String,
    pub preview: String,
    pub unread: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RecipientPanel {
    pub visit: i32,
    pub profile_picker: bool,
    pub party_picker: bool,
    pub party_title: String,
    pub profile_title: String,
    pub search_available: bool,
    pub title: String,
    pub back: String,
    pub placeholder: String,
    pub search: String,
    pub status: String,
    pub people: Vec<Person>,
    pub busy: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DirectoryPanel {
    pub available: bool,
    pub labels: Vec<String>,
    pub index: i32,
    pub people: Vec<Person>,
    pub status: String,
    pub refresh: bool,
    pub refresh_label: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Panel {
    pub party: PartyPanel,
    pub inbox: InboxPanel,
    pub directory: DirectoryPanel,
    pub recipient: RecipientPanel,
    pub profile: Option<ProfilePane>,
    pub profile_available: bool,
    pub profile_title: String,
    pub own_profile_label: String,
    pub profile_label: String,
    pub profile_back_label: String,
    pub profile_retry_label: String,
    pub profile_history_label: String,
    pub heading: String,
    pub close_label: String,
    pub binding: String,
    pub summary: String,
    pub chat_label: String,
    pub message_label: String,
    pub invite_label: String,
    pub incoming: Vec<IncomingInvite>,
    pub chat_incoming: Vec<IncomingInvite>,
    pub incoming_title: String,
    pub accept_label: String,
    pub incoming_failure: String,
    pub outgoing: Vec<OutgoingInvite>,
    pub recipients: Vec<String>,
    pub outgoing_failure: String,
    pub cancel_label: String,
    pub invite_reason: String,
    pub chat_invite_reason: String,
    pub invite_enabled: bool,
    pub chat_invite_enabled: bool,
    pub compose_label: String,
    pub send_label: String,
    pub keyboard_unavailable: String,
    pub people: Vec<Person>,
    // Decoded avatars for the Friends roster, keyed by the row's current
    // stable token. Only cached pixels live here; the validated source URL
    // stays in the controller so a changed or revoked source cannot paint.
    pub friend_pictures: std::collections::HashMap<i32, AvatarPixels>,
    pub selected: i32,
    pub chat_available: bool,
    pub chat: Option<Chat>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PartyPanel {
    pub available: bool,
    pub open: bool,
    pub title: String,
    pub status: String,
    pub detail: String,
    pub members_title: String,
    pub actions: Vec<PartyButton>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PartyButton {
    pub token: i32,
    pub label: String,
    pub enabled: bool,
    pub member_name: String,
    pub member_detail: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Action {
    ShowParty(bool),
    Party(i32),
    Select(i32),
    OpenProfile(i32),
    ProfileParty(i32),
    CloseProfile,
    RetryProfile,
    ChooseDirectory(i32),
    RefreshDirectory,
    DirectoryProfile(i32),
    Relationship(i32),
    ConfirmRelationship(i32, bool),
    RefreshRelationship(i32),
    OpenChat(i32),
    OpenInbox,
    NewChat,
    FindPlayer,
    CancelNewChat(i32),
    EditRecipient(i32, String),
    SearchRecipient(i32, String),
    ChooseRecipient(i32, i32),
    ShowFriends,
    RetryInbox,
    OpenInboxChat(i32),
    CloseChat,
    Invite(i32),
    AcceptIncoming(i32),
    StageOutgoing(i32, String),
    SubmitOutgoing(i32, bool),
    Send(i32, String),
}

slint::slint! {
    import { ComboBox } from "std-widgets.slint";
    struct OutgoingRow { token: int, title: string, phase: string, choosing: bool, can-choose: bool, can-send: bool, can-cancel: bool, recipient: string, send-label: string }
    struct FriendRow { token: int, name: string, presence: string, online: bool, initials: string, tint: color, picture: image, picture-loaded: bool }
    struct RelationshipRow {token:int,label:string}
    struct PartyRow {token:int,label:string,enabled:bool,member-name:string,member-detail:string}
    struct ConversationRow { token:int, name:string, preview:string, unread:bool }
    struct IncomingRow { token: int, title: string, detail: string, enabled: bool }
    struct ChatRow { author: string, message: string, time: string, mine: bool, offset: length, row-height: length }
    component BarButton inherits Rectangle {
        in property <string> label;
        in property <bool> tab: false;
        out property <length> label-width: measurement.preferred-width + 14px;
        measurement := Text { visible: false; text: root.label; font-size: 13px; font-weight: 600; }
        in property <bool> enabled: true;
        in property <bool> active;
        in property <bool> neutral;
        callback clicked;
        border-radius: 3px;
        background: !root.enabled ? #2c2e2c : root.active ? (hit.has-hover ? #3c8030 : #326c29) : root.neutral && !hit.has-hover ? transparent : hit.has-hover ? #454b43 : #383c37;
        Text { x: 4px; width: parent.width - 8px; height: parent.height; text: root.label; wrap: root.tab ? char-wrap : no-wrap; color: root.enabled ? #f2f4f0 : #b2b8b0; font-size: 13px; font-weight: 600; horizontal-alignment: center; vertical-alignment: center; overflow: root.tab ? clip : elide; }
        hit := TouchArea { enabled: root.enabled; clicked => { root.clicked(); } }
    }
    component Avatar inherits Rectangle {
        in property <string> initials;
        in property <color> tint: #506351;
        in property <bool> online;
        in property <image> picture;
        in property <bool> picture-loaded;
        border-radius: self.width / 2; background: root.tint;
        if !root.picture-loaded: Text { text: root.initials; color: #f4f6f1; font-size: 12px; font-weight: 600; overflow: elide; horizontal-alignment: center; vertical-alignment: center; }
        if root.picture-loaded: Image { width: parent.width; height: parent.height; source: root.picture; image-fit: contain; }
        Rectangle { x: parent.width - 9px; y: parent.height - 9px; width: 10px; height: 10px; border-radius: 5px; border-width: 2px; border-color: #252725; background: root.online ? #91d85d : #8b9189; }
    }
    export component GuideView inherits Window {
        background: transparent;
        in property <image> brand;
        in property <bool> party-available;
        in property <bool> party-open;
        in property <string> party-title;
        in property <string> party-status;
        in property <string> party-detail;
        in property <[PartyRow]> party-actions;
        in property <string> party-members-title;
        callback show-party(bool);
        callback party-action(int);
        in property <string> heading;
        in property <string> close-label;
        in property <string> binding;
        in property <string> summary;
        in property <string> chat-label;
        in property <string> message-label;
        in property <string> invite-label;
        in property <[IncomingRow]> incoming;
        in property <[IncomingRow]> chat-incoming;
        in property <string> incoming-title;
        in property <string> accept-label;
        in property <string> incoming-failure;
        in property <[OutgoingRow]> outgoing;
        in property <[string]> recipients;
        in property <string> outgoing-failure;
        in property <string> cancel-label;
        in property <string> invite-reason;
        in property <string> chat-invite-reason;
        in property <bool> invite-enabled;
        in property <bool> chat-invite-enabled;
        in property <string> compose-label;
        in property <string> send-label;
        in property <string> keyboard-unavailable;
        in property <[FriendRow]> people;
        in property <bool> directory-available;
        in property <[string]> directory-labels;
        in-out property <int> directory-index;
        in property <[FriendRow]> directory-people;
        in property <string> directory-status;
        in property <bool> directory-refresh;
        in property <string> directory-refresh-label;
        callback choose-directory(int);
        callback refresh-directory;
        callback directory-profile(int);
        private property <bool> alternate-people: directory-available && directory-index > 0;
        private property <[FriendRow]> visible-people: alternate-people ? directory-people : people;
        in property <int> selected;
        in property <bool> chat-available;
        in property <bool> chat-open;
        in property <bool> roster-right;
        in property <bool> profile-available;
        in property <bool> profile-open;
        in property <bool> profile-retry;
        in property <string> profile-title;
        in property <string> profile-label;
        in property <string> profile-back-label;
        in property <string> profile-retry-label;
        in property <string> profile-history-label;
        in property <FriendRow> profile-person;
        in property <[string]> profile-history;
        in property <string> profile-status;
        in property <int> profile-party-token;
        in property <string> profile-party-label;
        callback profile-party(int);
        in property <string> relationship-status;
        in property <[RelationshipRow]> relationship-choices;
        in property <int> relationship-confirm-token;
        in property <string> relationship-confirm-label;
        in property <string> relationship-confirm-detail;
        in property <string> relationship-cancel-label;
        in property <int> relationship-refresh-token;
        in property <string> relationship-refresh-label;
        callback relationship-action(int);
        callback confirm-relationship(int, bool);
        callback refresh-relationship(int);
        in property <string> profile-score;
        in property <string> profile-about;
        in property <string> profile-location;
        in property <string> profile-history-status;
        callback open-profile(int);
        callback close-profile;
        callback retry-profile;
        in property <FriendRow> peer;
        in property <image> peer-picture;
        in property <bool> peer-picture-loaded;
        in property <[ChatRow]> messages;
        in property <length> message-height;
        in property <string> status;
        in property <bool> sending;
        in property <bool> can-compose;
        in property <bool> typing;
        in-out property <string> draft: "";
        callback dismiss;
        callback select(int);
        callback open-chat(int);
        in property <bool> inbox-available;
        in property <bool> inbox-open;
        in property <string> inbox-status;
        in property <bool> inbox-retry;
        in property <string> inbox-retry-label;
        in property <[ConversationRow]> inbox-rows;
        callback open-inbox;
        callback show-friends;
        callback retry-inbox;
        callback open-inbox-chat(int);
        in property <int> recipient-visit;
        in property <bool> recipient-search-available;
        in property <bool> recipient-busy;
        in property <string> recipient-title;
        in property <string> recipient-back;
        in property <string> recipient-placeholder;
        in property <string> recipient-search;
        in property <string> recipient-status;
        in property <[FriendRow]> recipient-people;
        in-out property <string> recipient-query;
        callback new-chat;
        callback find-player;
        in property <bool> recipient-profile-picker;
        in property <bool> recipient-party-picker;
        in property <string> party-picker-title;
        private property <bool> can-search-xbox: root.recipient-search-available && !root.recipient-party-picker;
        out property <float> friends-tab-center: (bar.x + friends-tab.x + friends-tab.width / 2) / 1px;
        out property <float> messages-tab-center: (bar.x + messages-tab.x + messages-tab.width / 2) / 1px;
        out property <float> party-tab-center: (bar.x + party-tab.x + party-tab.width / 2) / 1px;
        out property <bool> tabs-fit-without-wrapping: bar.ideal <= bar.tab-room;
        in property <string> recipient-profile-title;
        callback cancel-new-chat(int);
        callback edit-recipient(int, string);
        callback search-recipient(int, string);
        callback choose-recipient(int, int);
        callback close-chat;
        callback compose;
        callback invite(int);
        callback accept-incoming(int);
        callback stage-outgoing(int, string);
        callback submit-outgoing(int, bool);
        callback send(int, string);
        public function focus-compose() { if root.recipient-visit > 0 { recipient-input.focus(); } else { input.focus(); } }
        public function scroll-end() { history.content-y = min(0px, history.height - history.content-height); }
        private property <length> pane-w: root.chat-open && root.width >= 560px ? clamp(root.width * 0.425, 236px, 320px) : root.width - 8px;
        private property <bool> pair: root.chat-open && root.width >= 560px;
        private property <bool> show-people: root.recipient-visit == 0 && !root.profile-open && !root.party-open && !root.inbox-open && (!root.chat-open || root.pair);
        private property <bool> show-inbox: root.inbox-open && root.recipient-visit == 0 && !root.profile-open && !root.party-open && (!root.chat-open || root.pair);
        private property <length> chat-x: root.pair && !root.roster-right ? root.pane-w + 16px : 4px;
        private property <length> chat-w: root.pair ? root.width - root.pane-w - 20px : root.width - 8px;
        private property <length> panel-y: 58px;
        private property <length> outgoing-height: root.outgoing.length * 126px + (root.outgoing-failure == "" ? 0px : 36px);
        private property <length> incoming-height: (root.incoming.length > 0 || root.incoming-failure != "" || root.outgoing.length > 0 || root.outgoing-failure != "" ? 24px : 0px) + root.incoming.length * 50px + (root.incoming-failure == "" ? 0px : 40px);

        bar := Rectangle {
            x: (root.width - self.width) / 2; y: 4px; width: min(344px, root.width - 8px); height: 42px;
            border-radius: 4px; border-width: 1px; border-color: #484b47; background: #191b19;
            property <length> grip-w: self.width >= 285px ? 72px : 42px;
            property <length> tab-room: max(0px,self.width - self.grip-w - 51px);
            property <length> ideal: friends-tab.label-width + messages-tab.label-width + (root.party-available ? party-tab.label-width : 0px);
            property <length> spare: max(0px,self.tab-room - self.ideal)/(root.party-available ? 3 : 2);
            property <float> squeeze: self.ideal > 0px ? min(1,self.tab-room/self.ideal) : 1;
            Image { x: 8px; y: 10px; width: 22px; height: 22px; source: root.brand; }
            Text { visible: bar.grip-w >= 70px; x: 33px; y: 0px; width: bar.grip-w - self.x; height: parent.height; text: "Nexus"; font-size: 12px; font-weight: 650; color: #f0f1ee; vertical-alignment: center; }
            friends-tab := BarButton { x: bar.grip-w; y: 4px; width: self.label-width * bar.squeeze + bar.spare; height: 33px; label: root.heading; neutral: true; tab: true; clicked => { if root.profile-open { root.close-profile(); } else if root.recipient-visit > 0 { root.cancel-new-chat(root.recipient-visit); } else if root.party-open { root.show-party(false); } else if root.inbox-open { root.show-friends(); } else if root.chat-open { root.close-chat(); } } }
            messages-tab := BarButton { x: friends-tab.x + friends-tab.width; y: 4px; width: self.label-width * bar.squeeze + bar.spare; height: 33px; label: root.chat-label; neutral: true; tab: true; enabled: root.recipient-visit == 0 && !root.profile-open && (!root.party-open || root.inbox-available) && root.chat-available && (root.inbox-available || root.chat-open || root.selected > 0); clicked => { if root.inbox-available && (root.party-open || !root.chat-open) { root.open-inbox(); } else if !root.chat-open { root.open-chat(root.selected); } } }
            party-tab := BarButton { visible: root.party-available; x: messages-tab.x + messages-tab.width; y: 4px; width: self.label-width * bar.squeeze + bar.spare; height: 33px; label: root.party-title; neutral: true; tab: true; enabled: root.recipient-visit == 0 && !root.profile-open; clicked => { root.show-party(!root.party-open); } }
            Rectangle { x: (root.party-open ? party-tab.x : (root.chat-open || root.inbox-open) ? messages-tab.x : friends-tab.x) + 3px; y: 38px; width: max(0px,(root.party-open ? party-tab.width : (root.chat-open || root.inbox-open) ? messages-tab.width : friends-tab.width)-6px); height: 2px; background: #91d35b; }
            Rectangle { x: parent.width - 48px; y: 3px; width: 43px; height: 35px; border-radius: 3px; background: exit-hit.has-hover ? #3a4038 : transparent;
                accessible-label: root.close-label; accessible-role: button;
                Text { width: parent.width; height: root.binding == "" ? 35px : 24px; text: "×"; color: #eff1ed; font-size: 20px; horizontal-alignment: center; vertical-alignment: center; }
                Text { visible: root.binding != ""; x: 2px; y: 22px; width: parent.width - 4px; height: 13px; text: root.binding; color: #c1c8be; font-size: 10px; horizontal-alignment: center; overflow: elide; }
                exit-hit := TouchArea { clicked => { root.dismiss(); } }
            }
        }

        if root.party-open && root.recipient-visit == 0: Rectangle {
            x: 4px; y: root.panel-y; width: root.width - 8px; height: root.height - root.panel-y - 4px;
            border-radius: 4px; border-width: 1px; border-color: #4c514b; background: #252725;
            Flickable {
                x: 12px; y: 12px; width: parent.width - 24px; height: parent.height - 24px;
                content-width: self.width; content-height: party-body.preferred-height;
                party-body := VerticalLayout {
                    width: parent.width; height: self.preferred-height; spacing: 8px;
                    Text { text: root.party-status; color: #f0f2ef; font-size: 16px; font-weight: 600; wrap: word-wrap; }
                    if root.party-detail != "": Text { text: root.party-detail; color: #c4cbc1; font-size: 13px; wrap: word-wrap; }
                    for row[i] in root.party-actions: VerticalLayout {
                        spacing: 6px;
                        if row.member-name == "": BarButton {
                            label: row.label; enabled: row.enabled; height: 36px;
                            clicked => { root.party-action(row.token); }
                        }
                        if row.member-name != "" && (i == 0 || root.party-actions[i - 1].member-name == ""): Text { text: root.party-members-title; color: #f0f2ef; font-size: 15px; font-weight: 600; }
                        if row.member-name != "": HorizontalLayout {
                            min-height: 40px; spacing: 6px;
                            VerticalLayout {
                                alignment: center; horizontal-stretch: 1;
                                Text { text: row.member-name; color: #f0f2ef; font-size: 14px; overflow: elide; }
                                Text { text: row.member-detail; color: #c4cbc1; font-size: 11px; wrap: word-wrap; }
                            }
                            if row.label != "": BarButton {
                                label: row.label; enabled: row.enabled; height: 32px; width: 92px;
                                accessible-role: button; accessible-label: row.label + ": " + row.member-name;
                                clicked => { root.party-action(row.token); }
                            }
                        }
                    }
                }
            }
        }
        Rectangle {
            x: root.pair && root.roster-right ? root.width - root.pane-w - 4px : 4px; y: root.panel-y;
            width: root.pane-w; height: root.height - root.panel-y - 4px;
            visible: root.show-people; border-radius: 4px; border-width: 1px; border-color: #4c514b; background: #252725; clip: true;
            Rectangle { x: 1px; y: 1px; width: parent.width - 2px; height: 40px; background: #1b1d1b;
                 Text { x: 13px; width: parent.width - 26px; height: parent.height; text: root.heading; color: #f0f2ef; font-size: 15px; font-weight: 600; vertical-alignment: center; overflow: elide; }
            }
            if root.directory-available: ComboBox {
                x: 13px; y: 46px; width: parent.width - (root.alternate-people ? 104px : 26px); height: 29px;
                model: root.directory-labels; current-index <=> root.directory-index; enabled: !root.chat-open;
                selected(value) => { root.choose-directory(self.current-index); }
            }
            if root.alternate-people: BarButton { x: parent.width - 86px; y: 46px; width: 73px; height: 29px;
                label: root.directory-refresh-label; enabled: root.directory-refresh; clicked => { root.refresh-directory(); } }
            if root.recipient-search-available && !root.chat-open: BarButton { x: parent.width - 111px; y: 77px; width: 98px; height: 25px;
                label: root.recipient-search; clicked => { root.find-player(); } }
            Text { x: 14px; y: root.directory-available ? 80px : 48px; width: parent.width - (root.recipient-search-available && !root.chat-open ? 132px : 28px); height: 21px;
                text: root.alternate-people ? root.directory-status : root.summary; color: #c4cbc1; font-size: 12px; vertical-alignment: center; overflow: elide; }
            Flickable {
                x: 7px; y: root.directory-available ? 105px : 73px; width: parent.width - 14px;
                height: parent.height - self.y - (root.alternate-people ? 8px : 90px);
                content-width: self.width; content-height: max(self.height, root.incoming-height + root.outgoing-height + root.visible-people.length * 49px);
                if root.incoming-height > 0px: Text {
                    x: 7px; y: 0px; width: parent.width - 14px; height: 20px;
                    text: root.incoming-title; color: #f0f2ef; font-size: 13px; font-weight: 600; overflow: elide;
                }
                for offer[i] in root.incoming: Rectangle {
                    y: 24px + i * 50px; width: parent.width; height: 46px;
                    background: #303630; border-radius: 3px;
                    Text { x: 8px; y: 5px; width: parent.width - 108px; height: 18px; text: offer.title; color: #f1f3ef; font-size: 13px; font-weight: 600; overflow: elide; }
                    Text { x: 8px; y: 24px; width: parent.width - 108px; height: 16px; text: offer.detail; color: #bfc6bd; font-size: 12px; overflow: elide; }
                    BarButton { x: parent.width - 92px; y: 7px; width: 84px; height: 32px; label: root.accept-label; active: true; enabled: offer.enabled;
                        accessible-role: button; accessible-label: root.accept-label;
                        accessible-action-default => { if (offer.enabled) { root.accept-incoming(offer.token); } }
                        clicked => { root.accept-incoming(offer.token); }
                    }
                }
                if root.incoming-failure != "": Text {
                    x: 7px; y: 24px + root.incoming.length * 50px; width: parent.width - 14px; height: 36px;
                    text: root.incoming-failure; color: #d9c6bc; font-size: 11px; wrap: word-wrap; overflow: elide;
                }
                for request[i] in root.outgoing: Rectangle {
                    x: 0px; y: root.incoming-height + i * 126px; width: parent.width; height: 121px;
                    background: #303630; border-radius: 3px;
                    Text { x: 8px; y: 5px; width: parent.width - 16px; height: 17px; text: request.title; color: #f1f3ef; font-size: 13px; font-weight: 600; overflow: elide; }
                    Text { x: 8px; y: 23px; width: parent.width - 16px; height: 32px; text: request.phase; color: #bfc6bd; font-size: 12px; wrap: word-wrap; overflow: elide; }
                    if request.choosing: ComboBox {
                        x: 8px; y: 56px; width: parent.width - 16px; height: 28px;
                        model: root.recipients; current-value: request.recipient; enabled: request.can-choose;
                        selected(value) => { root.stage-outgoing(request.token, value); }
                    }
                    if request.choosing: BarButton {
                        x: 8px; y: 88px; width: parent.width - 106px; height: 28px;
                        label: request.send-label; active: true; enabled: request.can-send;
                        clicked => { root.submit-outgoing(request.token, true); }
                    }
                    if request.choosing: BarButton {
                        x: parent.width - 92px; y: 88px; width: 84px; height: 28px;
                        label: root.cancel-label; enabled: request.can-cancel;
                        clicked => { root.submit-outgoing(request.token, false); }
                    }
                }
                if root.outgoing-failure != "": Text {
                    x: 7px; y: root.incoming-height + root.outgoing.length * 126px; width: parent.width - 14px; height: 32px;
                    text: root.outgoing-failure; color: #d9c6bc; font-size: 11px; wrap: word-wrap; overflow: elide;
                }
                for person[i] in root.visible-people: Rectangle {
                    x: 0px; y: root.incoming-height + root.outgoing-height + i * 49px; width: parent.width; height: 46px; border-radius: 3px;
                    background: person.token == root.selected ? #3a4038 : row-hit.has-hover ? #303530 : transparent;
                    Rectangle { visible: person.token == root.selected; x: 0px; y: 8px; width: 3px; height: 30px; border-radius: 1px; background: #91d35b; }
                    // Alternate directories render from their own token space,
                    // so they never bind the Friends roster picture map.
                    if root.alternate-people: Avatar { x: 10px; y: 7px; width: 32px; height: 32px; initials: person.initials; tint: person.tint; online: person.online; }
                    if !root.alternate-people: Avatar { x: 10px; y: 7px; width: 32px; height: 32px; initials: person.initials; tint: person.tint; online: person.online; picture: person.picture; picture-loaded: person.picture-loaded; }
                    Text { x: 52px; y: 6px; width: parent.width - 65px; height: 18px; text: person.name; color: #f1f3ef; font-size: 14px; font-weight: 600; overflow: elide; }
                    Text { x: 52px; y: 25px; width: parent.width - 65px; height: 16px; text: person.presence; color: #bfc6bd; font-size: 12px; overflow: elide; }
                    accessible-role: button; accessible-label: person.name;
                     row-hit := TouchArea { clicked => { if root.alternate-people { root.directory-profile(person.token); } else { root.select(person.token); } } }
                }
            }
            if !root.alternate-people: Rectangle { x: 13px; y: parent.height - 88px; width: parent.width - 26px; height: 1px; background: #424640; }
            if !root.alternate-people: BarButton { x: 13px; y: parent.height - 77px; width: (parent.width - 33px) * 0.41; height: 32px; label: root.message-label; enabled: root.selected > 0 && root.chat-available; clicked => { root.open-chat(root.selected); } }
            if !root.alternate-people: BarButton { x: parent.width - 13px - self.width; y: parent.height - 77px; width: (parent.width - 33px) * 0.59; height: 32px; label: root.invite-label; active: true; enabled: root.invite-enabled; clicked => { root.invite(root.selected); } }
            if !root.alternate-people: Text { x: 13px; y: parent.height - 38px; width: parent.width - 26px; height: 32px; text: root.invite-reason; color: #bdc5ba; font-size: 11px; wrap: word-wrap; overflow: elide; }
        }
        if root.show-inbox: Rectangle {
            x: root.pair && root.roster-right ? root.width - root.pane-w - 4px : 4px; y: root.panel-y;
            width: root.pane-w; height: root.height - root.panel-y - 4px;
            border-radius: 4px; border-width: 1px; border-color: #4c514b; background: #252725; clip: true;
            Rectangle { x: 1px; y: 1px; width: parent.width - 2px; height: 40px; background: #1b1d1b;
                Text { x: 13px; width: parent.width - 26px; height: parent.height; text: root.chat-label; color: #f0f2ef; font-size: 15px; font-weight: 600; vertical-alignment: center; overflow: elide; }
            }
            if !root.chat-open && root.chat-available: BarButton { x: parent.width - 100px; y: 6px; width: 90px; height: 30px; label: root.recipient-title; clicked => { root.new-chat(); } }
            if root.inbox-status != "": Text { x: 13px; y: 48px; width: parent.width - 26px; height: 35px; text: root.inbox-status; color: #c4cbc1; font-size: 12px; wrap: word-wrap; }
            if root.inbox-retry: BarButton { x: 13px; y: 88px; width: 112px; height: 32px; label: root.inbox-retry-label; clicked => { root.retry-inbox(); } }
            if root.inbox-rows.length > 0: Flickable {
                x: 7px; y: root.inbox-status == "" ? 46px : 84px; width: parent.width - 14px; height: parent.height - self.y - 6px;
                viewport-width: self.width; viewport-height: max(self.height, root.inbox-rows.length * 49px);
                for row[i] in root.inbox-rows: Rectangle {
                    x: 0px; y: i * 49px; width: root.pane-w - 14px; height: 46px; border-radius: 3px;
                    background: hit.has-hover ? #303530 : transparent;
                    accessible-label: row.name; accessible-description: row.preview; accessible-role: button; accessible-enabled: row.token > 0 && !root.chat-open;
                    if row.unread: Rectangle { x: 10px; y: 19px; width: 7px; height: 7px; border-radius: 4px; background: #91d35b; }
                    Text { x: 26px; y: 6px; width: parent.width - 35px; height: 18px; text: row.name; color: row.token > 0 ? #f1f3ef : #bfc6bd; font-size: 14px; font-weight: 600; overflow: elide; }
                    Text { x: 26px; y: 25px; width: parent.width - 35px; height: 16px; text: row.preview; color: #bfc6bd; font-size: 12px; overflow: elide; }
                    hit := TouchArea { enabled: row.token > 0 && !root.chat-open; clicked => { root.open-inbox-chat(row.token); } }
                }
            }
        }
        Rectangle {
            x: root.chat-x; y: root.panel-y; width: root.chat-w; height: root.height - root.panel-y - 4px;
            visible: root.chat-open && !root.party-open && !root.profile-open; border-radius: 4px; border-width: 1px; border-color: #4c514b; background: #252725; clip: true;
            Rectangle { x: 1px; y: 1px; width: parent.width - 2px; height: 40px; background: #1b1d1b;
                Text { x: 13px; width: parent.width - 56px; height: parent.height; text: root.chat-label; color: #f0f2ef; font-size: 15px; font-weight: 600; vertical-alignment: center; overflow: elide; }
                BarButton { x: parent.width - 40px; y: 5px; width: 33px; height: 29px; label: "×"; neutral: true; enabled: !root.sending; clicked => { root.close-chat(); } }
            }
            Avatar { x: 13px; y: 53px; width: 38px; height: 38px; initials: root.peer.initials; tint: root.peer.tint; online: root.peer.online; picture: root.peer-picture; picture-loaded: root.peer-picture-loaded; }
             if root.profile-available: Rectangle { x: 13px; y: 53px; width: max(38px, parent.width - 169px); height: 39px;
                 accessible-role: button; accessible-label: root.profile-label;
                 TouchArea { enabled: root.peer.token > 0; clicked => { root.open-profile(root.peer.token); } }
             }
            Text { x: 62px; y: 54px; width: max(24px, parent.width - 220px); height: 21px; text: root.peer.name; color: #eff1ed; font-size: 16px; font-weight: 600; overflow: elide; }
            Text { x: 62px; y: 76px; width: max(24px, parent.width - 220px); height: 16px; text: root.peer.presence; color: #bdc6ba; font-size: 12px; overflow: elide; }
            BarButton { x: parent.width - 148px; y: 55px; width: 135px; height: 30px; label: root.invite-label; active: true; enabled: root.chat-invite-enabled; clicked => { root.invite(root.peer.token); } }
            Text { x: 13px; y: 99px; width: parent.width - 26px; height: 25px; text: root.chat-invite-reason; color: #bdc5ba; font-size: 11px; overflow: elide; wrap: word-wrap; }
            Rectangle { x: 13px; y: 125px; width: parent.width - 26px; height: 1px; background: #434742; }
            history := Flickable {
                x: 13px; y: 133px; width: parent.width - 26px; height: max(40px, parent.height - 222px);
                content-width: self.width; content-height: max(self.height, root.message-height + root.chat-incoming.length * 72px);
                for item in root.messages: Rectangle {
                    x: 0px; y: item.offset; width: parent.width; height: item.row-height;
                    Text { x: 2px; y: 3px; width: parent.width - 68px; height: 17px; text: item.author; color: item.mine ? #d2d9d0 : #a0d584; font-size: 12px; font-weight: 600; overflow: elide; }
                    Text { x: parent.width - 62px; y: 4px; width: 59px; height: 15px; text: item.time; color: #aeb7ad; font-size: 11px; horizontal-alignment: right; }
                    Text { x: 2px; y: 22px; width: parent.width - 6px; height: parent.height - 26px; text: item.message; color: #eff1ec; font-size: 14px; wrap: word-wrap; overflow: elide; }
                }
                for offer[i] in root.chat-incoming: Rectangle {
                    x: 0px; y: root.message-height + i * 72px; width: history.width; height: 66px;
                    border-radius: 6px; background: #303630;
                    Text { x: 8px; y: 8px; width: parent.width - 106px; text: offer.title; color: #eff1ed; font-size: 15px; font-weight: 600; overflow: elide; }
                    Text { x: 8px; y: 31px; width: parent.width - 106px; text: offer.detail; color: #bdc5ba; font-size: 12px; overflow: elide; }
                    BarButton { x: parent.width - 92px; y: 17px; width: 84px; height: 32px; label: root.accept-label; active: true; enabled: offer.enabled;
                        accessible-role: button; accessible-label: root.accept-label; clicked => { root.accept-incoming(offer.token); } }
                }
            }
            Text { x: 13px; y: parent.height - 80px; width: parent.width - 26px; height: 32px; text: root.status; color: #c5cdc2; font-size: 12px; wrap: word-wrap; overflow: elide; vertical-alignment: center; }
            Rectangle { x: 13px; y: parent.height - 44px; width: parent.width - 112px; height: 32px; border-radius: 3px; border-width: 1px; border-color: root.typing ? #91d35b : #5b6059; background: #1b1d1b; clip: true;
                Text { x: 8px; width: parent.width - 16px; height: parent.height; visible: root.draft == ""; text: root.can-compose ? root.compose-label : root.keyboard-unavailable; color: #afb8ad; font-size: 12px; vertical-alignment: center; overflow: elide; }
                input := TextInput { x: 8px; width: parent.width - 16px; height: parent.height; text <=> root.draft; color: #f5f7f1; font-size: 13px; vertical-alignment: center; single-line: true; read-only: !root.typing || root.sending;
                    accepted => { if root.typing && !root.sending && root.draft != "" { root.send(root.peer.token, root.draft); } }
                }
                TouchArea { enabled: root.can-compose && !root.typing && !root.sending; clicked => { root.compose(); } }
            }
            BarButton { x: parent.width - 92px; y: parent.height - 44px; width: 79px; height: 32px; label: root.send-label; active: true; enabled: !root.sending && root.draft != ""; clicked => { root.send(root.peer.token, root.draft); } }
        }
        Rectangle {
            visible: root.recipient-visit > 0;
            x: 4px; y: root.panel-y; width: root.width - 8px; height: root.height - root.panel-y - 4px;
            border-radius: 4px; border-width: 1px; border-color: #4c514b; background: #252725; clip: true;
            Rectangle { x: 1px; y: 1px; width: parent.width - 2px; height: 40px; background: #1b1d1b;
                BarButton { x: 8px; y: 5px; width: 76px; height: 30px; label: root.recipient-back; clicked => { root.cancel-new-chat(root.recipient-visit); } }
                Text { x: 96px; width: parent.width - 106px; height: parent.height; text: root.recipient-party-picker ? root.party-picker-title : root.recipient-profile-picker ? root.recipient-profile-title : root.recipient-title; color: #f1f3ef; font-size: 15px; font-weight: 600; vertical-alignment: center; overflow: elide; }
            }
            Rectangle { x: 13px; y: 50px; width: parent.width - (root.can-search-xbox ? 119px : 26px); height: 32px; border-radius: 3px; border-width: 1px; border-color: root.typing ? #91d35b : #5b6059; background: #1b1d1b; clip: true;
                Text { x: 8px; width: parent.width - 16px; height: parent.height; visible: root.recipient-query == ""; text: root.can-compose ? root.recipient-placeholder : root.keyboard-unavailable; color: #afb8ad; font-size: 12px; vertical-alignment: center; overflow: elide; }
                recipient-input := TextInput { x: 8px; width: parent.width - 16px; height: parent.height; text <=> root.recipient-query; color: #f5f7f1; font-size: 13px; vertical-alignment: center; single-line: true; read-only: !root.typing;
                    edited => { root.edit-recipient(root.recipient-visit, self.text); }
                    accepted => { if root.typing && root.can-search-xbox && !root.recipient-busy { root.search-recipient(root.recipient-visit, self.text); } }
                }
                TouchArea { enabled: root.can-compose && !root.typing; clicked => { root.compose(); } }
            }
            if root.can-search-xbox: BarButton { x: parent.width - 102px; y: 50px; width: 89px; height: 32px; label: root.recipient-search; enabled: !root.recipient-busy && root.recipient-query != ""; clicked => { root.search-recipient(root.recipient-visit, root.recipient-query); } }
            if root.recipient-status != "": Text { x: 13px; y: 89px; width: parent.width - 26px; height: 34px; text: root.recipient-status; color: #c4cbc1; font-size: 12px; wrap: word-wrap; }
            Flickable {
                x: 7px; y: root.recipient-status == "" ? 90px : 126px; width: parent.width - 14px; height: parent.height - self.y - 6px;
                viewport-width: self.width; viewport-height: max(self.height, root.recipient-people.length * 46px);
                for person[i] in root.recipient-people: Rectangle {
                    x: 0px; y: i * 46px; width: root.width - 22px; height: 43px; border-radius: 4px; background: recipient-hit.has-hover ? #303530 : transparent;
                    accessible-role: button; accessible-label: person.name;
                    Avatar { x: 7px; y: 6px; width: 30px; height: 30px; initials: person.initials; tint: person.tint; online: person.online; }
                    Text { x: 45px; width: parent.width - 53px; height: parent.height; text: person.name; color: #f1f3ef; font-size: 14px; vertical-alignment: center; overflow: elide; }
                    recipient-hit := TouchArea { clicked => { root.choose-recipient(root.recipient-visit, person.token); } }
                }
            }
        }
        if root.profile-open: Rectangle {
            x: 4px; y: root.panel-y; width: root.width - 8px; height: root.height - root.panel-y - 4px;
            border-radius: 4px; border-width: 1px; border-color: #4c514b; background: #252725; clip: true;
            Rectangle { x: 1px; y: 1px; width: parent.width - 2px; height: 40px; background: #1b1d1b;
                BarButton { x: 8px; y: 5px; width: 76px; height: 30px; label: root.profile-back-label; clicked => { root.close-profile(); } }
                Text { x: 95px; width: parent.width - 105px; height: parent.height; text: root.profile-title; color: #f1f3ef; font-size: 15px; font-weight: 600; vertical-alignment: center; overflow: elide; }
            }
            Avatar { x: 13px; y: 53px; width: 42px; height: 42px; initials: root.profile-person.initials; tint: root.profile-person.tint; online: root.profile-person.online; }
            Text { x: 65px; y: 53px; width: parent.width - 78px; height: 23px; text: root.profile-person.name; color: #f1f3ef; font-size: 17px; font-weight: 650; overflow: elide; }
            Text { x: 65px; y: 77px; width: parent.width - 78px; height: 18px; text: root.profile-person.presence; color: #c4cbc1; font-size: 12px; overflow: elide; }
            Flickable {
                x: 13px; y: 107px; width: parent.width - 26px; height: parent.height - 119px;
                viewport-width: self.width; viewport-height: max(self.height, details.preferred-height);
                details := VerticalLayout { x: 0px; y: 0px; width: root.width - 34px; height: self.preferred-height; spacing: 8px; alignment: start;
                    if root.profile-party-token > 0 && root.relationship-confirm-token == 0: BarButton {
                        height: 32px; label: root.profile-party-label; clicked => { root.profile-party(root.profile-party-token); }
                    }
                    if root.profile-status != "": Text { text: root.profile-status; color: #d7dfd4; font-size: 13px; wrap: word-wrap; }
                    if root.relationship-status != "": Text { text: root.relationship-status; color: #d7dfd4; font-size: 13px; wrap: word-wrap; }
                    if root.relationship-confirm-token > 0: Text { text: root.relationship-confirm-detail; color: #f0d3a8; font-size: 13px; wrap: word-wrap; }
                    if root.relationship-confirm-token > 0: HorizontalLayout { spacing: 7px; height: 32px;
                        BarButton { label: root.relationship-cancel-label; clicked => { root.confirm-relationship(root.relationship-confirm-token, false); } }
                        BarButton { label: root.relationship-confirm-label; active: true; clicked => { root.confirm-relationship(root.relationship-confirm-token, true); } }
                    }
                    for choice in root.relationship-choices: BarButton { height: 30px; label: choice.label; clicked => { root.relationship-action(choice.token); } }
                    if root.relationship-refresh-token > 0: BarButton { height: 30px; label: root.relationship-refresh-label; clicked => { root.refresh-relationship(root.relationship-refresh-token); } }
                    if root.profile-score != "": Text { text: root.profile-score; color: #a7df76; font-size: 14px; }
                    if root.profile-about != "": Text { text: root.profile-about; color: #f1f3ef; font-size: 13px; wrap: word-wrap; }
                    if root.profile-location != "": Text { text: root.profile-location; color: #c4cbc1; font-size: 13px; wrap: word-wrap; }
                    if root.profile-history-status != "" || root.profile-history.length > 0: Text { text: root.profile-history-label; color: #f1f3ef; font-size: 14px; font-weight: 600; }
                    if root.profile-history-status != "": Text { text: root.profile-history-status; color: #c4cbc1; font-size: 12px; wrap: word-wrap; }
                    if root.profile-retry: BarButton { height: 32px; label: root.profile-retry-label; clicked => { root.retry-profile(); } }
                    for game in root.profile-history: Text { text: game; color: #e7ebe5; font-size: 13px; wrap: word-wrap; }
                }
            }
        }

    }
}

#[derive(Default)]
struct Mailbox {
    update: Option<Panel>,
    actions: VecDeque<Action>,
    stopped: bool,
    frames: usize,
}

pub(crate) struct Worker {
    mailbox: Arc<Mutex<Mailbox>>,
    task: Option<JoinHandle<std::result::Result<(), String>>>,
}
impl Worker {
    pub(crate) fn start(panel: Panel, side: Side) -> io::Result<Self> {
        Self::start_on(panel, side, DisplayCapability::Ready, None)
    }
    pub(crate) fn start_on(
        panel: Panel,
        side: Side,
        backend: DisplayCapability,
        process: Option<GuideProcess>,
    ) -> io::Result<Self> {
        let mailbox = Arc::new(Mutex::new(Mailbox {
            update: Some(panel),
            ..Default::default()
        }));
        let render = Arc::clone(&mailbox);
        let task = thread::Builder::new()
            .name("nexus-overlay-view".into())
            .spawn(move || {
                match backend {
                    DisplayCapability::Ready => run(&render, side, process),
                    DisplayCapability::X11Ready => x11::run(&render, side, process),
                    _ => Err("No verified Guide display backend".into()),
                }
                .map_err(|error| error.to_string())
            })?;
        Ok(Self {
            mailbox,
            task: Some(task),
        })
    }
    pub(crate) fn show(&self, panel: Panel) {
        if let Ok(mut state) = self.mailbox.lock() {
            if !state.stopped {
                state.update = Some(panel);
            }
        }
    }
    pub(crate) fn actions(&self) -> VecDeque<Action> {
        self.mailbox
            .lock()
            .map(|mut s| std::mem::take(&mut s.actions))
            .unwrap_or_default()
    }
    #[cfg(test)]
    pub(crate) fn fixture_failure(presented: bool) -> Self {
        let mailbox = Arc::new(Mutex::new(Mailbox {
            frames: usize::from(presented),
            ..Default::default()
        }));
        let task =
            thread::spawn(|| Err("raw failure with a path that must never become a notice".into()));
        let deadline = Instant::now() + Duration::from_secs(1);
        while !task.is_finished() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        Self {
            mailbox,
            task: Some(task),
        }
    }
    #[cfg(test)]
    pub(crate) fn fixture_mapped() -> Self {
        let mailbox = Arc::new(Mutex::new(Mailbox {
            frames: 1,
            ..Default::default()
        }));
        let state = Arc::clone(&mailbox);
        let task = thread::spawn(move || {
            while state.lock().is_ok_and(|s| !s.stopped) {
                thread::park_timeout(Duration::from_millis(10));
            }
            Ok(())
        });
        Self { mailbox, task: Some(task) }
    }
    #[cfg(test)]
    pub(crate) fn fixture_action(&self, action: Action) {
        push_action(&self.mailbox, action);
    }
    pub(crate) fn mapped(&self) -> bool {
        self.was_presented() && !self.stopping() && !self.finished()
    }
    pub(crate) fn was_presented(&self) -> bool {
        self.frames() > 0
    }
    fn frames(&self) -> usize {
        self.mailbox.lock().map(|state| state.frames).unwrap_or(0)
    }
    pub(crate) fn stopping(&self) -> bool {
        self.mailbox
            .lock()
            .map(|state| state.stopped)
            .unwrap_or(true)
    }
    pub(crate) fn stop(&self) {
        if let Ok(mut state) = self.mailbox.lock() {
            state.stopped = true;
            state.update = None;
            state.actions.clear();
        }
    }
    pub(crate) fn finished(&self) -> bool {
        self.task.as_ref().is_none_or(JoinHandle::is_finished)
    }
    pub(crate) fn reap(mut self) -> std::result::Result<(), String> {
        self.task
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| Err("Overlay rendering stopped unexpectedly".into()))
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

struct SoftwarePlatform(Rc<MinimalSoftwareWindow>);
impl Platform for SoftwarePlatform {
    fn create_window_adapter(&self) -> std::result::Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

// The window runs on its own Slint thread, just like the production overlay.
#[cfg(test)]
pub(crate) fn fixture_press_incoming(panel: Panel) -> Option<i32> {
    thread::spawn(move || {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        view.show().unwrap();
        apply_panel(&view, &panel, None);
        assert_eq!(view.get_accept_label(), panel.accept_label);
        let pressed = Rc::new(Cell::new(None));
        let result = pressed.clone();
        view.on_accept_incoming(move |token| result.set(Some(token)));
        // Primary Friends pane, first incoming row, Join button.
        let position = LogicalPosition::new(265., 177.);
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button: PointerEventButton::Left },
            WindowEvent::PointerReleased { position, button: PointerEventButton::Left },
        ] {
            view.window().dispatch_event(event);
        }
        pressed.get()
    }).join().unwrap()
}

struct Layer {
    surface: wl_surface::WlSurface,
    role: zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
    size: Option<(u32, u32)>,
    requested_width: u32,
    requested_height: u32,
    buffers: Vec<wl_buffer::WlBuffer>,
    resized: bool,
    frame_pending: bool,
    frames: usize,
}
impl Drop for Layer {
    fn drop(&mut self) {
        // Remove the layer role before destroying its surface. No reserve zone
        // or desktop setting remains when this owner hides or exits.
        self.role.destroy();
        self.surface.destroy();
        for buffer in self.buffers.drain(..) {
            buffer.destroy();
        }
    }
}

struct Host {
    layer: Option<Layer>,
    pointer: Option<wl_pointer::WlPointer>,
    pointer_position: Option<LogicalPosition>,
    drag_anchor: Option<LogicalPosition>,
    drag_delta: Option<(i32, i32)>,
    movable: bool,
    window: Rc<MinimalSoftwareWindow>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    keymap: Option<keyboard::Keyboard>,
    keyboard_focused: bool,
    wants_keyboard: bool,
    cursor: Option<wl_surface::WlSurface>,
    closed: bool,
    dismiss: bool,
    keyboard_entered: bool,
    escape_close: Option<u32>,
    left_pressed: bool,
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for Host {
    fn event(
        host: &mut Self,
        role: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(layer) = host.layer.as_mut().filter(|layer| &layer.role == role) else {
            return;
        };
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                role.ack_configure(serial);
                layer.resized = true;
                layer.size = Some((
                    if width == 0 {
                        layer.requested_width
                    } else {
                        width
                    },
                    if height == 0 {
                        layer.requested_height
                    } else {
                        height
                    },
                ));
            }
            zwlr_layer_surface_v1::Event::Closed => host.closed = true,
            _ => {}
        }
    }
}
impl Dispatch<wl_callback::WlCallback, wl_surface::WlSurface> for Host {
    fn event(
        host: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        surface: &wl_surface::WlSurface,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(layer) = host
            .layer
            .as_mut()
            .filter(|layer| &layer.surface == surface)
        {
            layer.frame_pending = false;
            layer.frames = layer.frames.saturating_add(1);
        }
    }
}
impl Dispatch<wl_seat::WlSeat, ()> for Host {
    fn event(
        host: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) {
                if host.pointer.is_none() {
                    host.pointer = Some(seat.get_pointer(qh, ()));
                }
            } else if let Some(pointer) = host.pointer.take() {
                if pointer.version() >= 3 {
                    pointer.release();
                }
                host.cancel_pointer();
            }
            if caps.contains(wl_seat::Capability::Keyboard) {
                if host.keyboard.is_none() {
                    host.keyboard = Some(seat.get_keyboard(qh, ()));
                }
            } else if let Some(keyboard) = host.keyboard.take() {
                if keyboard.version() >= 3 {
                    keyboard.release();
                }
                host.keymap = None;
                host.leave_keyboard();
            }
        }
    }
}
impl Host {
    fn cancel_pointer(&mut self) {
        self.pointer_position = None;
        self.drag_anchor = None;
        self.drag_delta = None;
        self.left_pressed = false;
        self.window
            .window()
            .dispatch_event(WindowEvent::PointerExited);
    }
    fn stop_typing(&mut self) {
        self.wants_keyboard = false;
        if let Some(map) = &self.keymap {
            map.reset();
        }
    }
    fn leave_keyboard(&mut self) {
        self.stop_typing();
        self.keyboard_focused = false;
        self.escape_close = None;
        self.window
            .window()
            .dispatch_event(WindowEvent::WindowActiveChanged(false));
    }
}
impl Dispatch<wl_keyboard::WlKeyboard, ()> for Host {
    fn event(
        host: &mut Self,
        device: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if host.keyboard.as_ref() != Some(device) {
            return;
        }
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                host.keymap = (1..=2 * 1024 * 1024)
                    .contains(&size)
                    .then(|| {
                        let mut bytes = vec![0; size as usize];
                        File::from(fd).read_exact_at(&mut bytes, 0).ok()?;
                        keyboard::Keyboard::new(bytes)
                    })
                    .flatten();
                if host.keymap.is_none() {
                    // Keymap decoding and compositor focus are independent.
                    host.stop_typing();
                }
            }
            wl_keyboard::Event::Keymap { .. } => {
                host.keymap = None;
                host.stop_typing();
            }
            wl_keyboard::Event::Enter { surface, .. }
                if host.layer.as_ref().is_some_and(|l| l.surface == surface) =>
            {
                host.keyboard_focused = true;
                host.keyboard_entered = true;
                host.window
                    .window()
                    .dispatch_event(WindowEvent::WindowActiveChanged(true));
            }
            wl_keyboard::Event::Leave { surface, .. }
                if host.layer.as_ref().is_some_and(|l| l.surface == surface) =>
            {
                host.leave_keyboard();
                // A shell popup or deliberate switch must not leave a visible,
                // inactive Guide on top of the desktop with no close route.
                if host.keyboard_entered {
                    host.dismiss = true;
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } if host.keyboard_focused => {
                if let Some(map) = &host.keymap {
                    map.modifiers(mods_depressed, mods_latched, mods_locked, group);
                }
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } if host.keyboard_focused => {
                // evdev KEY_ESC must also work without a usable compose map.
                let press = match &host.keymap {
                    Some(map) => map.press(key),
                    None if key == 1 => Some(keyboard::Press::Escape),
                    None => None,
                };
                match press {
                    Some(keyboard::Press::Text(text)) if host.wants_keyboard => {
                        host.window
                            .window()
                            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                        host.window
                            .window()
                            .dispatch_event(WindowEvent::KeyReleased { text });
                    }
                    Some(keyboard::Press::Escape) if host.wants_keyboard => host.stop_typing(),
                    Some(keyboard::Press::Escape) => host.escape_close = Some(key),
                    _ => {}
                }
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Released),
                ..
            } if host.keyboard_focused && host.escape_close == Some(key) => {
                host.escape_close = None;
                host.dismiss = true;
            }
            _ => {}
        }
    }
}
impl Dispatch<wl_pointer::WlPointer, ()> for Host {
    fn event(
        host: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if host.pointer.as_ref() != Some(pointer) || host.layer.is_none() {
            return;
        }
        let window = host.window.window();
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
                ..
            } if host
                .layer
                .as_ref()
                .is_some_and(|layer| layer.surface == surface) =>
            {
                if let Some(cursor) = &host.cursor {
                    pointer.set_cursor(serial, Some(cursor), 1, 1);
                }
                let position = LogicalPosition::new(surface_x as f32, surface_y as f32);
                host.pointer_position = Some(position);
                window.dispatch_event(WindowEvent::PointerMoved { position });
            }
            wl_pointer::Event::Leave { surface, .. }
                if host
                    .layer
                    .as_ref()
                    .is_some_and(|layer| layer.surface == surface) =>
            {
                host.cancel_pointer();
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } if host.pointer_position.is_some() => {
                let position = LogicalPosition::new(surface_x as f32, surface_y as f32);
                host.pointer_position = Some(position);
                if let Some(anchor) = host.drag_anchor {
                    host.drag_delta = Some((
                        (position.x - anchor.x).round() as i32,
                        (position.y - anchor.y).round() as i32,
                    ));
                } else {
                    window.dispatch_event(WindowEvent::PointerMoved { position });
                }
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => {
                if let Some(position) = host.pointer_position {
                    let (delta_x, delta_y) = if axis == wl_pointer::Axis::VerticalScroll {
                        (0.0, -value as f32)
                    } else {
                        (-value as f32, 0.0)
                    };
                    window.dispatch_event(WindowEvent::PointerScrolled {
                        position,
                        delta_x,
                        delta_y,
                    });
                }
            }
            wl_pointer::Event::Button {
                button: 0x110,
                state: WEnum::Value(state),
                ..
            } => {
                if let Some(position) = host.pointer_position {
                    let button = PointerEventButton::Left;
                    match state {
                        wl_pointer::ButtonState::Pressed if !host.left_pressed => {
                            host.left_pressed = true;
                            let width = host
                                .layer
                                .as_ref()
                                .and_then(|layer| layer.size)
                                .map_or(WIDTH, |s| s.0);
                            if host.movable && drag_zone(width, position) {
                                host.drag_anchor = Some(position);
                            } else {
                                window.dispatch_event(WindowEvent::PointerPressed {
                                    position,
                                    button,
                                });
                            }
                        }
                        wl_pointer::ButtonState::Released
                            if std::mem::take(&mut host.left_pressed) =>
                        {
                            if host.drag_anchor.take().is_none() {
                                window.dispatch_event(WindowEvent::PointerReleased {
                                    position,
                                    button,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

delegate_noop!(Host: ignore wl_compositor::WlCompositor);
delegate_noop!(Host: ignore wl_shm::WlShm);
delegate_noop!(Host: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Host: ignore wl_surface::WlSurface);
delegate_noop!(Host: ignore wl_region::WlRegion);
impl Dispatch<wl_buffer::WlBuffer, ()> for Host {
    fn event(
        host: &mut Self,
        buffer: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_buffer::Event::Release) {
            if let Some(layer) = &mut host.layer {
                if let Some(index) = layer.buffers.iter().position(|item| item == buffer) {
                    layer.buffers.swap_remove(index).destroy();
                }
            }
        }
    }
}
delegate_noop!(Host: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);

fn layout(width: u32, height: u32) -> io::Result<(usize, i32)> {
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unsupported overlay surface size",
        ));
    }
    Ok(((width * height) as usize, (width * 4) as i32))
}

// wl_shm ARGB8888 denotes native-endian 0xAARRGGBB, with premultiplied alpha.
fn argb(pixel: PremultipliedRgbaColor) -> [u8; 4] {
    u32::from_be_bytes([pixel.alpha, pixel.red, pixel.green, pixel.blue]).to_ne_bytes()
}

fn draw(
    host: &mut Host,
    shm: &wl_shm::WlShm,
    compositor: &wl_compositor::WlCompositor,
    qh: &QueueHandle<Host>,
    side: Side,
    chat: bool,
) -> Result<()> {
    let Some(layer) = host
        .layer
        .as_mut()
        .filter(|layer| !layer.frame_pending && layer.buffers.len() < 2)
    else {
        return Ok(());
    };
    let Some((width, height)) = layer.size else {
        return Ok(());
    };
    let (pixels_len, stride) = layout(width, height)?;
    if layer.resized {
        host.window.set_size(PhysicalSize::new(width, height));
        host.window.window().request_redraw();
        layer.resized = false;
    }
    let mut data = None;
    host.window.draw_if_needed(|renderer| {
        let mut pixels = vec![PremultipliedRgbaColor::default(); pixels_len];
        renderer.render(&mut pixels, width as usize);
        data = Some(pixels);
    });
    let Some(pixels) = data else { return Ok(()) };
    if layer.frames == 0 && (pixels[0].alpha != 0 || !pixels.iter().any(|pixel| pixel.alpha == 255))
    {
        return Err("Nexus Overlay frame lacks its transparent border or opaque content".into());
    }
    let bytes: Vec<_> = pixels.iter().flat_map(|pixel| argb(*pixel)).collect();
    let mut fd = File::from(memfd_create(
        c"nexus-overlay",
        MemFdCreateFlag::MFD_CLOEXEC,
    )?);
    fd.write_all(&bytes)?;
    let pool = shm.create_pool(fd.as_fd(), bytes.len() as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width as i32,
        height as i32,
        stride,
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    pool.destroy();
    let region = compositor.create_region(qh, ());
    // A passive surface supplies an empty region, not None (which would
    // make the entire surface receive pointer input).
    if host.cursor.is_some() {
        for (x, y, width, height) in input_rects(width, height, side, chat) {
            region.add(x, y, width, height);
        }
    }
    layer.surface.set_input_region(Some(&region));
    region.destroy();
    layer.surface.attach(Some(&buffer), 0, 0);
    layer.surface.damage(0, 0, width as i32, height as i32);
    layer.surface.frame(qh, layer.surface.clone());
    layer.surface.commit();
    layer.buffers.push(buffer);
    layer.frame_pending = true;
    Ok(())
}

fn dispatch(queue: &mut EventQueue<Host>, host: &mut Host) -> Result<()> {
    queue.dispatch_pending(host)?;
    queue.flush()?;
    if let Some(guard) = queue.prepare_read() {
        let mut fds = [PollFd::new(guard.connection_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, 30u16) {
            Ok(0) | Err(nix::errno::Errno::EINTR) => {}
            Ok(_) => {
                guard.read()?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    queue.dispatch_pending(host)?;
    Ok(())
}

fn input_rects(w: u32, h: u32, side: Side, chat: bool) -> Vec<(i32, i32, i32, i32)> {
    let (w, h) = (w as i32, h as i32);
    let bar = 344.min(w - 8);
    if bar <= 0 || h <= 62 {
        return Vec::new();
    }
    let mut rects = vec![((w - bar) / 2, 4, bar, 42)];
    if chat && w >= 560 {
        let pane = ((w as f32 * 0.425).clamp(236.0, 320.0)).round() as i32;
        let (roster_x, chat_x) = if side == Side::Right {
            (w - pane - 4, 4)
        } else {
            (4, pane + 16)
        };
        rects.push((roster_x, 58, pane, h - 62));
        rects.push((chat_x, 58, w - pane - 20, h - 62));
    } else {
        rects.push((4, 58, w - 8, h - 62));
    }
    rects
}

fn push_action(mailbox: &Mutex<Mailbox>, action: Action) {
    const MAX_ACTIONS: usize = 12;
    if let Ok(mut state) = mailbox.lock() {
        if state.stopped {
            return;
        }
        if let Action::EditRecipient(visit, _) = &action {
            if matches!(state.actions.back(),Some(Action::EditRecipient(last,_)) if visit==last) {
                *state.actions.back_mut().unwrap() = action;
                return;
            }
        }
        if state.actions.len() < MAX_ACTIONS {
            state.actions.push_back(action);
        }
    }
}

fn set_brand(view: &GuideView) {
    if let Ok(art) = image::load_from_memory(include_bytes!("../assets/icon.png")) {
        let art = art.thumbnail(56, 56).to_rgba8();
        let pixels = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
            art.as_raw(),
            art.width(),
            art.height(),
        );
        view.set_brand(slint::Image::from_rgba8(pixels));
    }
}

fn friend(person: &Person) -> FriendRow {
    let initials: String = person
        .name
        .split_whitespace()
        .take(2)
        .filter_map(|part| part.chars().next())
        .flat_map(char::to_uppercase)
        .take(2)
        .collect();
    let palette = [
        (75, 96, 115),
        (104, 75, 101),
        (109, 85, 51),
        (56, 101, 86),
        (81, 84, 116),
    ];
    let seed = person.name.bytes().fold(0usize, |hash, b| {
        hash.wrapping_mul(31).wrapping_add(b as usize)
    });
    let (r, g, b) = palette[seed % palette.len()];
    FriendRow {
        token: person.token,
        name: person.name.as_str().into(),
        presence: person.presence.as_str().into(),
        online: person.online,
        initials: initials.into(),
        tint: slint::Color::from_rgb_u8(r, g, b),
        picture: slint::Image::default(),
        picture_loaded: false,
    }
}

/// Friends rows in the primary roster only. Alternate directories reuse the
/// same `FriendRow` type from their own token space, so the decoded picture is
/// attached here from the panel map and never leaked to them.
fn roster(person: &Person, pictures: &std::collections::HashMap<i32, AvatarPixels>) -> FriendRow {
    let mut row = friend(person);
    if let Some(pixels) = pictures.get(&person.token) {
        row.picture = pixels.image();
        row.picture_loaded = true;
    }
    row
}

fn apply_panel(view: &GuideView, panel: &Panel, previous: Option<&Panel>) {
    view.set_party_available(panel.party.available);
    view.set_party_open(panel.party.open);
    view.set_party_title(panel.party.title.as_str().into());
    view.set_party_status(panel.party.status.as_str().into());
    view.set_party_detail(panel.party.detail.as_str().into());
    view.set_party_members_title(panel.party.members_title.as_str().into());
    if previous.is_none_or(|old| old.party.actions != panel.party.actions) {
        view.set_party_actions(ModelRc::new(VecModel::from(
            panel
                .party
                .actions
                .iter()
                .map(|row| PartyRow {
                    token: row.token,
                    label: row.label.as_str().into(),
                    enabled: row.enabled,
                    member_name: row.member_name.as_str().into(),
                    member_detail: row.member_detail.as_str().into(),
                })
                .collect::<Vec<_>>(),
        )));
    }
    let recipient = &panel.recipient;
    if previous.is_none_or(|old| old.recipient.visit != recipient.visit) {
        view.set_recipient_query("".into());
    }
    view.set_recipient_visit(recipient.visit);
    view.set_recipient_profile_picker(recipient.profile_picker);
    view.set_recipient_party_picker(recipient.party_picker);
    view.set_party_picker_title(recipient.party_title.as_str().into());
    view.set_recipient_profile_title(recipient.profile_title.as_str().into());
    view.set_recipient_search_available(recipient.search_available);
    view.set_recipient_busy(recipient.busy);
    view.set_recipient_title(recipient.title.as_str().into());
    view.set_recipient_back(recipient.back.as_str().into());
    view.set_recipient_placeholder(recipient.placeholder.as_str().into());
    view.set_recipient_search(recipient.search.as_str().into());
    view.set_recipient_status(recipient.status.as_str().into());
    if previous.is_none_or(|old| old.recipient.people != recipient.people) {
        view.set_recipient_people(ModelRc::new(VecModel::from(
            recipient.people.iter().map(friend).collect::<Vec<_>>(),
        )));
    }
    let directory = &panel.directory;
    view.set_directory_available(directory.available);
    view.set_directory_index(directory.index);
    view.set_directory_status(directory.status.as_str().into());
    view.set_directory_refresh(directory.refresh);
    view.set_directory_refresh_label(directory.refresh_label.as_str().into());
    if previous.is_none_or(|old| old.directory.people != directory.people) {
        view.set_directory_people(ModelRc::new(VecModel::from(
            directory.people.iter().map(friend).collect::<Vec<_>>(),
        )));
    }
    if previous.is_none_or(|old| old.directory.labels != directory.labels) {
        view.set_directory_labels(ModelRc::new(VecModel::from(
            directory
                .labels
                .iter()
                .map(|label| slint::SharedString::from(label.as_str()))
                .collect::<Vec<_>>(),
        )));
    }
    view.set_inbox_available(panel.inbox.available);
    view.set_inbox_open(panel.inbox.open);
    view.set_inbox_status(panel.inbox.status.as_str().into());
    view.set_inbox_retry(panel.inbox.retry);
    view.set_inbox_retry_label(panel.inbox.retry_label.as_str().into());
    if previous.is_none_or(|old| old.inbox.rows != panel.inbox.rows) {
        view.set_inbox_rows(crate::ui::models::sync_control_rows(view.get_inbox_rows(),
            panel
                .inbox
                .rows
                .iter()
                .map(|row| ConversationRow {
                    token: row.token,
                    name: row.name.as_str().into(),
                    preview: row.preview.as_str().into(),
                    unread: row.unread,
                })
                .collect(), |a,b| a.token == b.token));
    }
    view.set_profile_available(panel.profile_available);
    view.set_profile_open(panel.profile.is_some());
    let profile_party = panel
        .profile
        .as_ref()
        .and_then(|profile| profile.party.as_ref());
    view.set_profile_party_token(profile_party.map_or(0, |(token, _)| *token));
    view.set_profile_party_label(
        profile_party
            .map(|(_, label)| label.as_str())
            .unwrap_or_default()
            .into(),
    );
    let relation = panel.profile.as_ref().map(|profile| &profile.relationship);
    if previous
        .is_none_or(|old| old.profile.as_ref().map(|profile| &profile.relationship) != relation)
    {
        let empty = RelationshipPanel::default();
        let relation = relation.unwrap_or(&empty);
        view.set_relationship_status(relation.status.as_str().into());
        view.set_relationship_confirm_token(relation.confirm_token);
        view.set_relationship_confirm_label(relation.confirm_label.as_str().into());
        view.set_relationship_confirm_detail(relation.confirm_detail.as_str().into());
        view.set_relationship_cancel_label(relation.cancel_label.as_str().into());
        view.set_relationship_refresh_token(relation.refresh_token);
        view.set_relationship_refresh_label(relation.refresh_label.as_str().into());
        view.set_relationship_choices(ModelRc::new(VecModel::from(
            relation
                .choices
                .iter()
                .map(|row| RelationshipRow {
                    token: row.token,
                    label: row.label.as_str().into(),
                })
                .collect::<Vec<_>>(),
        )));
    }
    view.set_profile_title(panel.profile_title.as_str().into());
    view.set_profile_label(panel.profile_label.as_str().into());
    view.set_profile_back_label(panel.profile_back_label.as_str().into());
    view.set_profile_retry_label(panel.profile_retry_label.as_str().into());
    view.set_profile_history_label(panel.profile_history_label.as_str().into());
    if previous.is_none_or(|old| old.profile != panel.profile) {
        if let Some(profile) = &panel.profile {
            view.set_profile_person(friend(&profile.person));
            view.set_profile_status(profile.status.as_str().into());
            view.set_profile_score(profile.score.as_str().into());
            view.set_profile_about(profile.about.as_str().into());
            view.set_profile_location(profile.location.as_str().into());
            view.set_profile_history_status(profile.history_status.as_str().into());
            view.set_profile_retry(profile.retry);
            view.set_profile_history(ModelRc::new(VecModel::from(
                profile
                    .history
                    .iter()
                    .map(|s| slint::SharedString::from(s.as_str()))
                    .collect::<Vec<_>>(),
            )));
        } else {
            view.set_profile_person(FriendRow::default());
            view.set_profile_status("".into());
            view.set_profile_score("".into());
            view.set_profile_about("".into());
            view.set_profile_location("".into());
            view.set_profile_history_status("".into());
            view.set_profile_retry(false);
            view.set_profile_history(ModelRc::default());
        }
    }
    view.set_heading(panel.heading.as_str().into());
    view.set_close_label(panel.close_label.as_str().into());
    view.set_binding(panel.binding.as_str().into());
    view.set_summary(panel.summary.as_str().into());
    view.set_chat_label(panel.chat_label.as_str().into());
    view.set_message_label(panel.message_label.as_str().into());
    view.set_invite_label(panel.invite_label.as_str().into());
    view.set_invite_reason(panel.invite_reason.as_str().into());
    view.set_chat_invite_reason(panel.chat_invite_reason.as_str().into());
    view.set_invite_enabled(panel.invite_enabled);
    view.set_chat_invite_enabled(panel.chat_invite_enabled);
    view.set_compose_label(panel.compose_label.as_str().into());
    view.set_send_label(panel.send_label.as_str().into());
    view.set_keyboard_unavailable(panel.keyboard_unavailable.as_str().into());
    view.set_selected(panel.selected);
    view.set_chat_available(panel.chat_available);
    if previous.is_none_or(|old| {
        old.people != panel.people || old.friend_pictures != panel.friend_pictures
    }) {
        view.set_people(crate::ui::models::sync_control_rows(view.get_people(),
            panel
                .people
                .iter()
                .map(|person| roster(person, &panel.friend_pictures))
                .collect(), |a,b| a.token == b.token));
    }
    view.set_incoming_title(panel.incoming_title.as_str().into());
    view.set_accept_label(panel.accept_label.as_str().into());
    view.set_incoming_failure(panel.incoming_failure.as_str().into());
    if previous.is_none_or(|old| old.incoming != panel.incoming) {
        view.set_incoming(ModelRc::new(VecModel::from(
            panel
                .incoming
                .iter()
                .map(|offer| IncomingRow {
                    token: offer.token,
                    title: offer.title.as_str().into(),
                    detail: offer.detail.as_str().into(),
                    enabled: offer.enabled,
                })
                .collect::<Vec<_>>(),
        )));
    }
    if previous.is_none_or(|old| old.chat_incoming != panel.chat_incoming) {
        view.set_chat_incoming(ModelRc::new(VecModel::from(panel.chat_incoming.iter().map(|offer| IncomingRow {
            token: offer.token, title: offer.title.as_str().into(), detail: offer.detail.as_str().into(), enabled: offer.enabled,
        }).collect::<Vec<_>>())));
    }
    view.set_cancel_label(panel.cancel_label.as_str().into());
    view.set_outgoing_failure(panel.outgoing_failure.as_str().into());
    if previous.is_none_or(|old| old.recipients != panel.recipients) {
        view.set_recipients(ModelRc::new(VecModel::from(
            panel
                .recipients
                .iter()
                .map(|label| label.as_str().into())
                .collect::<Vec<slint::SharedString>>(),
        )));
    }
    if previous.is_none_or(|old| old.outgoing != panel.outgoing) {
        view.set_outgoing(ModelRc::new(VecModel::from(
            panel
                .outgoing
                .iter()
                .map(|r| OutgoingRow {
                    token: r.token,
                    title: r.title.as_str().into(),
                    phase: r.phase.as_str().into(),
                    choosing: r.choosing,
                    can_choose: r.can_choose,
                    can_send: r.can_send,
                    can_cancel: r.can_cancel,
                    recipient: r.recipient.as_str().into(),
                    send_label: r.send_label.as_str().into(),
                })
                .collect::<Vec<_>>(),
        )));
    }
    let old_chat = previous.and_then(|panel| panel.chat.as_ref());
    let chat = panel.chat.as_ref();
    let avatar = chat.and_then(|chat| chat.avatar.as_ref());
    if avatar != old_chat.and_then(|chat| chat.avatar.as_ref()) {
        view.set_peer_picture(avatar.map(AvatarPixels::image).unwrap_or_default());
        view.set_peer_picture_loaded(avatar.is_some());
    }
    if chat.map(|c| (c.token, c.sent)) != old_chat.map(|c| (c.token, c.sent)) {
        view.set_draft("".into());
    }
    view.set_chat_open(chat.is_some() && panel.profile.is_none());
    if let Some(chat) = chat {
        view.set_peer(friend(&Person {
            token: chat.token,
            name: chat.name.clone(),
            presence: chat.presence.clone(),
            online: chat.online,
        }));
        view.set_status(chat.status.as_str().into());
        view.set_sending(chat.sending);
        if old_chat.is_none_or(|old| old.token != chat.token || old.messages != chat.messages) {
            let mut height = 0.0f32;
            let rows: Vec<_> = chat
                .messages
                .iter()
                .map(|row| {
                    // Fixed per-row geometry with room for wrapped text; the view
                    // remains scrollable for long or older messages.
                    let lines: usize = row
                        .text
                        .split('\n')
                        .map(|line| line.chars().count().max(1).div_ceil(32))
                        .sum();
                    let row_height = 30. + 18. * lines.clamp(1, 20) as f32;
                    let item = ChatRow {
                        author: row.author.as_str().into(),
                        message: row.text.as_str().into(),
                        time: row.time.as_str().into(),
                        mine: row.mine,
                        offset: height,
                        row_height,
                    };
                    height += row_height;
                    item
                })
                .collect();
            view.set_messages(ModelRc::new(VecModel::from(rows)));
            view.set_message_height(height);
            view.invoke_scroll_end();
        }
    } else {
        view.set_messages(ModelRc::default());
        view.set_message_height(0.);
        view.set_sending(false);
    }
}

fn arrow_cursor(
    shm: &wl_shm::WlShm,
    compositor: &wl_compositor::WlCompositor,
    qh: &QueueHandle<Host>,
) -> Result<wl_surface::WlSurface> {
    // Stable arrow on compositors without a cursor-shape manager. The game
    // may have left the previously focused surface with a hidden cursor.
    const SIZE: i32 = 18;
    let mut bytes = Vec::new();
    for y in 0..SIZE {
        for x in 0..SIZE {
            let ink = (1..=13).contains(&y) && (1..=y.min(10)).contains(&x);
            let tail = (9..=16).contains(&y) && (4 + (y - 9) / 3..=7 + (y - 9) / 3).contains(&x);
            let white = (3..=11).contains(&y) && (2..=(y - 1).min(9)).contains(&x);
            let pixel: u32 = if white {
                0xffffffff
            } else if ink || tail {
                0xff141414
            } else {
                0
            };
            bytes.extend(pixel.to_ne_bytes());
        }
    }
    let mut fd = File::from(memfd_create(
        c"nexus-overlay-cursor",
        MemFdCreateFlag::MFD_CLOEXEC,
    )?);
    fd.write_all(&bytes)?;
    let pool = shm.create_pool(fd.as_fd(), bytes.len() as i32, qh, ());
    let buffer = pool.create_buffer(0, SIZE, SIZE, SIZE * 4, wl_shm::Format::Argb8888, qh, ());
    pool.destroy();
    let surface = compositor.create_surface(qh, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.damage(0, 0, SIZE, SIZE);
    surface.commit();
    buffer.destroy();
    Ok(surface)
}

struct Scene {
    window: Rc<MinimalSoftwareWindow>,
    view: GuideView,
    close: Rc<Cell<bool>>,
    compose: Rc<Cell<bool>>,
}
fn scene(mailbox: &Arc<Mutex<Mailbox>>, side: Side) -> Result<Scene> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone())))?;
    let view = GuideView::new()?;
    set_brand(&view);
    let close = Rc::new(Cell::new(false));
    let close_hit = close.clone();
    view.on_dismiss(move || close_hit.set(true));
    view.set_roster_right(side == Side::Right);
    let compose = Rc::new(Cell::new(false));
    let compose_hit = compose.clone();
    view.on_compose(move || compose_hit.set(true));
    let toggle_party = mailbox.clone();
    view.on_show_party(move |open| push_action(&toggle_party, Action::ShowParty(open)));
    let party = mailbox.clone();
    view.on_party_action(move |token| push_action(&party, Action::Party(token)));
    let select = mailbox.clone();
    view.on_select(move |token| push_action(&select, Action::Select(token)));
    let find = mailbox.clone();
    view.on_find_player(move || push_action(&find, Action::FindPlayer));
    let new_chat = mailbox.clone();
    view.on_new_chat(move || push_action(&new_chat, Action::NewChat));
    let cancel_recipient = mailbox.clone();
    view.on_cancel_new_chat(move |visit| {
        push_action(&cancel_recipient, Action::CancelNewChat(visit))
    });
    let edit_recipient = mailbox.clone();
    view.on_edit_recipient(move |visit, text| {
        push_action(
            &edit_recipient,
            Action::EditRecipient(visit, text.chars().take(65).collect()),
        )
    });
    let search_recipient = mailbox.clone();
    view.on_search_recipient(move |visit, text| {
        push_action(
            &search_recipient,
            Action::SearchRecipient(visit, text.chars().take(65).collect()),
        )
    });
    let choose_recipient = mailbox.clone();
    view.on_choose_recipient(move |visit, token| {
        push_action(&choose_recipient, Action::ChooseRecipient(visit, token))
    });
    let directory = mailbox.clone();
    view.on_choose_directory(move |index| push_action(&directory, Action::ChooseDirectory(index)));
    let refresh = mailbox.clone();
    view.on_refresh_directory(move || push_action(&refresh, Action::RefreshDirectory));
    let person = mailbox.clone();
    view.on_directory_profile(move |token| push_action(&person, Action::DirectoryProfile(token)));
    let inbox = mailbox.clone();
    view.on_open_inbox(move || push_action(&inbox, Action::OpenInbox));
    let friends = mailbox.clone();
    view.on_show_friends(move || push_action(&friends, Action::ShowFriends));
    let retry_inbox = mailbox.clone();
    view.on_retry_inbox(move || push_action(&retry_inbox, Action::RetryInbox));
    let inbox_chat = mailbox.clone();
    view.on_open_inbox_chat(move |token| push_action(&inbox_chat, Action::OpenInboxChat(token)));
    let relationship = mailbox.clone();
    view.on_relationship_action(move |token| {
        push_action(&relationship, Action::Relationship(token))
    });
    let confirm = mailbox.clone();
    view.on_confirm_relationship(move |token, accept| {
        push_action(&confirm, Action::ConfirmRelationship(token, accept))
    });
    let refresh = mailbox.clone();
    view.on_refresh_relationship(move |token| {
        push_action(&refresh, Action::RefreshRelationship(token))
    });
    let profile = mailbox.clone();
    view.on_open_profile(move |token| push_action(&profile, Action::OpenProfile(token)));
    let profile_party = mailbox.clone();
    view.on_profile_party(move |token| push_action(&profile_party, Action::ProfileParty(token)));
    let profile_back = mailbox.clone();
    view.on_close_profile(move || push_action(&profile_back, Action::CloseProfile));
    let profile_retry = mailbox.clone();
    view.on_retry_profile(move || push_action(&profile_retry, Action::RetryProfile));
    let open = mailbox.clone();
    view.on_open_chat(move |token| push_action(&open, Action::OpenChat(token)));
    let back = mailbox.clone();
    view.on_close_chat(move || push_action(&back, Action::CloseChat));
    let invite = mailbox.clone();
    view.on_invite(move |token| push_action(&invite, Action::Invite(token)));
    let accepted = mailbox.clone();
    view.on_accept_incoming(move |token| push_action(&accepted, Action::AcceptIncoming(token)));
    let stage = mailbox.clone();
    view.on_stage_outgoing(move |token, label| {
        if label.len() <= 512 {
            push_action(&stage, Action::StageOutgoing(token, label.into()));
        }
    });
    let submit = mailbox.clone();
    view.on_submit_outgoing(move |token, send| {
        push_action(&submit, Action::SubmitOutgoing(token, send))
    });
    let send = mailbox.clone();
    view.on_send(move |token, text| {
        // Keep even a malformed composer request bounded across the thread.
        let text: String = text.chars().take(257).collect();
        push_action(&send, Action::Send(token, text));
    });
    view.show()?;
    Ok(Scene {
        window,
        view,
        close,
        compose,
    })
}

fn wayland_output(
    registry: &mut display::Registry,
    process: Option<GuideProcess>,
) -> Result<Option<(u32, wayland_client::protocol::wl_output::WlOutput)>> {
    if registry.multiple_outputs() {
        if let Some(name) = process.and_then(x11::game_output_name) {
            if let Some(output) = registry.output(Some(&name))? {
                return Ok(Some(output));
            }
        }
        let preferred = display::active_output_hint();
        registry.output(preferred.as_deref())
    } else {
        registry.output(None)
    }
}

fn run(mailbox: &Arc<Mutex<Mailbox>>, side: Side, process: Option<GuideProcess>) -> Result<()> {
    let mut registry = display::Registry::current()?;
    let mut queue = registry.queue::<Host>();
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = registry.bind(&qh, 4)?;
    let shell: zwlr_layer_shell_v1::ZwlrLayerShellV1 = registry.bind(&qh, 4)?;
    let shm: wl_shm::WlShm = registry.bind(&qh, 1)?;
    let _seat: Option<wl_seat::WlSeat> = registry.bind(&qh, 5).ok();
    let selected = wayland_output(&mut registry, process)?;
    let Scene {
        window,
        view,
        close,
        compose,
    } = scene(mailbox, side)?;
    if mailbox
        .lock()
        .map_err(|_| "Overlay owner is unavailable")?
        .stopped
    {
        return Ok(());
    }
    let surface = compositor.create_surface(&qh, ());
    let role = shell.get_layer_surface(
        &surface,
        selected.as_ref().map(|(_, output)| output),
        zwlr_layer_shell_v1::Layer::Overlay,
        "nexus-overlay".into(),
        &qh,
        (),
    );
    role.set_size(WIDTH, HEIGHT);
    let initial_bounds = registry.bounds(selected.as_ref().map(|(id, _)| *id));
    let mut desired = Placement::default();
    let mut placed = initial_bounds.map_or(desired, |b| desired.clamped(b, (WIDTH, HEIGHT)));
    let (anchor, (top, right, bottom, left)) = placed.wayland(side);
    role.set_anchor(anchor);
    role.set_margin(top, right, bottom, left);
    role.set_exclusive_zone(0);
    // Opening the Guide deliberately focuses it while mapped, so ordinary
    // focus-bound game pointer locks can release. Unmapping returns focus.
    role.set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive);
    let cursor = arrow_cursor(&shm, &compositor, &qh)?;
    surface.commit();
    let mut host = Host {
        layer: Some(Layer {
            surface,
            role,
            size: None,
            requested_width: WIDTH,
            requested_height: HEIGHT,
            buffers: Vec::new(),
            resized: false,
            frame_pending: false,
            frames: 0,
        }),
        pointer: None,
        pointer_position: None,
        drag_anchor: None,
        drag_delta: None,
        movable: initial_bounds.is_some(),
        window,
        keyboard: None,
        keymap: None,
        keyboard_focused: false,
        wants_keyboard: false,
        cursor: Some(cursor),
        closed: false,
        dismiss: false,
        keyboard_entered: false,
        escape_close: None,
        left_pressed: false,
    };
    let mut previous = None;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        registry.dispatch_pending()?;
        if selected
            .as_ref()
            .is_some_and(|(id, _)| !registry.has_output(*id))
        {
            host.closed = true;
        }
        let frames = host.layer.as_ref().map_or(0, |layer| layer.frames);
        let update = {
            let mut state = mailbox.lock().map_err(|_| "Overlay owner is unavailable")?;
            if host.closed && !state.stopped && !close.get() && !host.dismiss {
                state.frames = state.frames.max(frames);
                return Err("Compositor removed the overlay surface".into());
            }
            if state.stopped || close.get() || host.dismiss {
                state.stopped = true;
                state.update = None;
                state.actions.clear();
                break;
            }
            state.frames = frames;
            state.update.take()
        };
        if frames == 0 && Instant::now() >= deadline {
            return Err("No compositor frame for Nexus Overlay".into());
        }
        if let Some(panel) = update.filter(|panel| previous.as_ref() != Some(panel)) {
            if panel.chat.as_ref().map(|c| c.token)
                != previous
                    .as_ref()
                    .and_then(|p: &Panel| p.chat.as_ref())
                    .map(|c| c.token)
                || panel.recipient.visit != previous.as_ref().map_or(0, |p| p.recipient.visit)
            {
                compose.set(false);
                host.stop_typing();
            }
            apply_panel(&view, &panel, previous.as_ref());
            previous = Some(panel);
        }
        let chat = previous.as_ref().is_some_and(|panel| {
            panel.chat.is_some() && !panel.party.open && panel.profile.is_none()
        });
        let recipient = previous.as_ref().is_some_and(|p| p.recipient.visit > 0);
        let can_compose = (chat || recipient) && host.keymap.is_some() && host.keyboard_focused;
        if compose.replace(false) && can_compose {
            host.wants_keyboard = true;
        }
        if !can_compose && host.wants_keyboard {
            host.stop_typing();
        }
        view.set_can_compose(can_compose);
        let typing = host.keyboard_focused && host.wants_keyboard;
        if view.get_typing() != typing {
            view.set_typing(typing);
            if typing {
                view.invoke_focus_compose();
            }
        }
        if let Some(layer) = host.layer.as_mut() {
            let requested_width = if chat { CHAT_WIDTH } else { WIDTH };
            let bounds = registry.bounds(selected.as_ref().map(|(id, _)| *id));
            host.movable = bounds.is_some();
            let size_changed = requested_width != layer.requested_width;
            if size_changed {
                layer.requested_width = requested_width;
                layer.role.set_size(requested_width, HEIGHT);
            }
            if let Some((dx, dy)) = host.drag_delta.take().filter(|_| host.movable) {
                if dx != 0 || dy != 0 {
                    desired = placed
                        .moved(side, dx, dy)
                        .clamped(bounds.unwrap(), (requested_width, HEIGHT));
                }
            }
            let next = bounds.map_or(placed, |b| desired.clamped(b, (requested_width, HEIGHT)));
            if size_changed || next != placed {
                placed = next;
                let (_, (top, right, bottom, left)) = placed.wayland(side);
                layer.role.set_margin(top, right, bottom, left);
                layer.surface.commit();
            }
        }
        slint::platform::update_timers_and_animations();
        draw(&mut host, &shm, &compositor, &qh, side, chat)?;
        dispatch(&mut queue, &mut host)?;
    }
    drop(host.layer.take());
    if let Some(cursor) = host.cursor.take() {
        cursor.destroy();
    }
    queue.flush()?;
    view.hide()?;
    Ok(())
}

pub(crate) fn check() -> Result<()> {
    // Install the ordinary main UI platform first. The renderer must use its
    // own thread-local Slint context rather than replace that platform.
    let _main = crate::generated::App::new()?;
    for (cycle, side) in [(1, Side::Left), (2, Side::Right)] {
        let mut panel = Panel {
            heading: "Friends".into(),
            close_label: "Close".into(),
            summary: "Checking the first frame".into(),
            ..Panel::default()
        };
        let worker = Worker::start(panel.clone(), side)?;
        let result = (|| {
            wait_frame(&worker, 1)?;
            panel.summary = "Checking an updated frame on the same surface".into();
            panel.people.push(Person {
                token: 1,
                name: "Sample row".into(),
                presence: "Renderer check only".into(),
                online: false,
            });
            worker.show(panel);
            wait_frame(&worker, 2)
        })();
        worker.stop();
        let until = Instant::now() + Duration::from_secs(4);
        while !worker.finished() && Instant::now() < until {
            thread::sleep(Duration::from_millis(15));
        }
        if !worker.finished() {
            return Err("Overlay worker did not stop".into());
        }
        worker.reap()?;
        result?;
        eprintln!(
            "[nexus-overlay-check] cycle={cycle} mapped-and-redrawn=true surface-destroyed=true"
        );
    }
    Ok(())
}
fn wait_frame(worker: &Worker, count: usize) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(4);
    while worker.frames() < count {
        if worker.finished() || Instant::now() >= until {
            return Err("Overlay frame was not acknowledged".into());
        }
        thread::sleep(Duration::from_millis(15));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_overlay_input_rects_leave_game_gaps_clickable() {
        assert_eq!(
            input_rects(WIDTH, HEIGHT, Side::Left, false),
            vec![(4, 4, 320, 42), (4, 58, 320, 371)]
        );
        assert_eq!(
            input_rects(CHAT_WIDTH, HEIGHT, Side::Right, true),
            vec![(208, 4, 344, 42), (436, 58, 320, 371), (4, 58, 420, 371)]
        );
        assert_eq!(
            input_rects(CHAT_WIDTH, HEIGHT, Side::Left, true)[2],
            (336, 58, 420, 371)
        );
        assert_eq!(
            input_rects(530, HEIGHT, Side::Right, true)[1],
            (4, 58, 522, 371)
        );
    }

    fn sample_panel() -> Panel {
        Panel {
            heading: "Přátelé".into(),
            close_label: "Zpět do hry".into(),
            binding: "Alt+G".into(),
            summary: "3 online".into(),
            chat_label: "Zprávy".into(),
            message_label: "Napsat".into(),
            invite_label: "Pozvat do hry".into(),
            invite_reason: "Nexus zatím nepodporuje herní pozvánky.".into(),
            compose_label: "Napsat zprávu…".into(),
            send_label: "Odeslat".into(),
            keyboard_unavailable: "Na tomto displeji nelze psát.".into(),
            people: [
                ("Rony", "Online", true),
                ("Jiskra", "Hraje Age of Empires II", true),
                ("Kubo", "Online", true),
                ("Tereza", "Offline", false),
            ]
            .into_iter()
            .enumerate()
            .map(|(idx, (name, presence, online))| Person {
                token: idx as i32 + 1,
                name: name.into(),
                presence: presence.into(),
                online,
            })
            .collect(),
            selected: 1,
            chat_available: true,
            ..Panel::default()
        }
    }

    #[test]
    fn native_overlay_friends_rows_paint_the_loaded_avatar_and_clear_it_on_change() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        view.show().unwrap();
        let mut model = sample_panel();
        model.heading = "Friends".into();
        model.chat_label = "Messages".into();
        model.people.truncate(2);
        // Selection repaints the row background, so no sampled row is the
        // selected one: the sample is then the Avatar disc or its initials.
        model.selected = 99;
        apply_panel(&view, &model, None);
        // Avatar centre of roster row `row`: pane (4, 58) + Flickable (7, 73)
        // + row `row * 49` + Avatar (10, 7) + 16px, with no incoming or
        // outgoing rows above the roster.
        let row_pixel = |row: i32| {
            let snapshot = view.window().take_snapshot().unwrap();
            let offset = (((154 + row * 49) * snapshot.width() as i32 + 37) * 4) as usize;
            <[u8; 4]>::try_from(&snapshot.as_bytes()[offset..offset + 4]).unwrap()
        };
        // Each row keeps its own tint, so compare every row with its baseline.
        let first_fallback = row_pixel(0);
        let neighbour_fallback = row_pixel(1);
        let loaded_rgb = [247, 20, 129, 255];
        let pixels = AvatarPixels::from_image(&slint::Image::from_rgba8(
            slint::SharedPixelBuffer::clone_from_slice(&loaded_rgb.repeat(16), 4, 4),
        ))
        .unwrap();
        let old = model.clone();
        model.friend_pictures.insert(model.people[0].token, pixels);
        apply_panel(&view, &model, Some(&old));
        assert_eq!(
            row_pixel(0),
            loaded_rgb,
            "the loaded Friends row must paint the decoded avatar"
        );
        assert_eq!(
            row_pixel(1),
            neighbour_fallback,
            "an unaffected neighbour keeps its own initials fallback"
        );
        // Revoking the source restores the first row's own fallback in the
        // same frame, without touching the neighbour.
        let old = model.clone();
        model.friend_pictures.clear();
        apply_panel(&view, &model, Some(&old));
        assert_eq!(row_pixel(0), first_fallback);
        assert_eq!(row_pixel(1), neighbour_fallback);
    }

    #[test]
    fn party_guide_compiled_scene_exposes_only_enabled_buttons_after_explicit_tab_click() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        view.show().unwrap();
        let tab = Rc::new(Cell::new(false));
        let called = tab.clone();
        view.on_show_party(move |open| called.set(open));
        let choice = Rc::new(Cell::new(0));
        let called = choice.clone();
        view.on_party_action(move |token| called.set(token));
        use slint::Model;
        let mut panel = sample_panel();
        panel.party = PartyPanel {
            available: true,
            title: "Party".into(),
            status: "Party".into(),
            members_title: "Party members".into(),
            actions: vec![
                PartyButton {
                    token: 27,
                    label: "Leave".into(),
                    enabled: true,
                    ..Default::default()
                },
                PartyButton {
                    token: 28,
                    label: "Microphone".into(),
                    enabled: false,
                    ..Default::default()
                },
                PartyButton {
                    member_name: "You".into(),
                    member_detail: "Owner · Microphone off".into(),
                    ..Default::default()
                },
                PartyButton {
                    token: 29,
                    label: "Mute".into(),
                    enabled: true,
                    member_name: "Fixture peer".into(),
                    member_detail: "Not muted locally".into(),
                },
            ],
            ..PartyPanel::default()
        };
        apply_panel(&view, &panel, None);
        let click = |x, y| {
            let position = LogicalPosition::new(x, y);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                },
                WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                },
            ] {
                view.window().dispatch_event(event);
            }
        };
        click(view.get_party_tab_center(), 22.);
        assert!(tab.get());
        assert_eq!(choice.get(), 0);
        panel.party.open = true;
        apply_panel(&view, &panel, None);
        click(70., 105.);
        assert_eq!(choice.get(), 27);
        click(70., 152.);
        assert_eq!(choice.get(), 27, "A disabled mic action cannot emit");
        let rows = view.get_party_actions();
        assert_eq!(view.get_party_members_title(), "Party members");
        let own = rows.row_data(2).unwrap();
        assert_eq!(own.member_name, "You");
        assert_eq!(own.member_detail, "Owner · Microphone off");
        assert_eq!(own.token, 0);
        assert_eq!(rows.row_data(3).unwrap().member_name, "Fixture peer");
        click(72., 224.);
        assert_eq!(choice.get(), 27, "The local roster row has no action");
        click(260., 273.);
        assert_eq!(choice.get(), 29);
        panel.party.members_title.clear();
        panel.party.actions = vec![PartyButton {
            token: 31,
            label: "Choose recipient…".into(),
            enabled: true,
            ..Default::default()
        }];
        apply_panel(&view, &panel, None);
        click(70., 105.);
        assert_eq!(
            choice.get(),
            31,
            "The person row emits only its selection token"
        );
        panel.party.actions = vec![
            PartyButton {
                token: 32,
                label: "Invite to Party: Fixture friend".into(),
                enabled: true,
                ..Default::default()
            },
            PartyButton {
                token: 33,
                label: "Cancel recipient selection".into(),
                enabled: true,
                ..Default::default()
            },
        ];
        apply_panel(&view, &panel, None);
        assert_eq!(
            choice.get(),
            31,
            "Rendering a confirmation must not click it"
        );
        click(70., 152.);
        assert_eq!(choice.get(), 33);
        click(70., 105.);
        assert_eq!(choice.get(), 32);
        click(view.get_friends_tab_center(), 22.);
        assert!(!tab.get());
    }

    #[test]
    fn native_overlay_people_search_and_new_chat_have_separate_entry_points() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        view.show().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let out = events.clone();
        view.on_find_player(move || out.borrow_mut().push(Action::FindPlayer));
        let out = events.clone();
        view.on_new_chat(move || out.borrow_mut().push(Action::NewChat));
        let out = events.clone();
        view.on_cancel_new_chat(move |visit| out.borrow_mut().push(Action::CancelNewChat(visit)));
        let click = |x: f32, y: f32| {
            let position = LogicalPosition::new(x, y);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                },
                WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                },
            ] {
                view.window().dispatch_event(event);
            }
        };
        let mut panel = Panel {
            chat_available: true,
            directory: DirectoryPanel {
                available: true,
                ..DirectoryPanel::default()
            },
            recipient: RecipientPanel {
                search_available: true,
                title: "New chat".into(),
                profile_title: "Find an Xbox player".into(),
                back: "Back".into(),
                search: "Search Xbox".into(),
                ..RecipientPanel::default()
            },
            ..Panel::default()
        };
        apply_panel(&view, &panel, None);
        click(255., 147.);
        let old = panel.clone();
        panel.recipient.visit = 6;
        panel.recipient.profile_picker = true;
        apply_panel(&view, &panel, Some(&old));
        assert!(view.get_recipient_profile_picker());
        assert_eq!(view.get_recipient_profile_title(), "Find an Xbox player");
        click(49., 81.);
        let old = panel.clone();
        panel.recipient.visit = 0;
        panel.recipient.profile_picker = false;
        panel.inbox.open = true;
        apply_panel(&view, &panel, Some(&old));
        click(270., 80.);
        assert_eq!(
            *events.borrow(),
            [
                Action::FindPlayer,
                Action::CancelNewChat(6),
                Action::NewChat
            ]
        );
    }

    #[test]
    fn guide_full_tabs_and_drag_boundaries() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        view.show().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        view.set_heading("Friends".into());
        view.set_chat_label("Messages".into());
        view.set_party_title("Party".into());
        view.set_party_available(true);
        assert!(view.get_tabs_fit_without_wrapping());
        for x in [
            view.get_friends_tab_center(),
            view.get_messages_tab_center(),
            view.get_party_tab_center(),
        ] {
            assert!(!drag_zone(WIDTH, LogicalPosition::new(x, 22.)));
        }
        assert!(drag_zone(WIDTH, LogicalPosition::new(22., 22.)));
        assert!(!drag_zone(WIDTH, LogicalPosition::new(22., 66.)));
        let wanted = Placement::default().moved(Side::Right, -180, 400);
        assert_eq!(
            wanted,
            Placement {
                edge: 204,
                top: 424
            }
        );
        assert_eq!(
            wanted.clamped((800, 600), (WIDTH, HEIGHT)),
            Placement {
                edge: 204,
                top: 167
            }
        );
        assert_eq!(
            wanted.clamped((800, 600), (CHAT_WIDTH, HEIGHT)),
            Placement { edge: 40, top: 167 }
        );
    }
    #[test]
    #[ignore = "only with an isolated virtual Wayland compositor"]
    fn guide_wayland_real_drag_moves_the_tab_hit_targets() {
        assert_eq!(
            std::env::var("NEXUS_PRIVATE_GUIDE_WAYLAND_TEST").as_deref(),
            Ok("yes")
        );
        let panel = Panel {
            heading: "Friends".into(),
            chat_label: "Messages".into(),
            party: PartyPanel {
                available: true,
                title: "Party".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let worker = Worker::start_on(panel, Side::Left, DisplayCapability::Ready, None).unwrap();
        wait_frame(&worker, 1).unwrap();
        let helper = std::env::var_os("NEXUS_OVERLAY_DRAG_FIXTURE").unwrap();
        assert!(std::process::Command::new(helper)
            .status()
            .unwrap()
            .success());
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(action) = worker.actions().pop_front() {
                assert_eq!(action, Action::ShowParty(true));
                break;
            }
            assert!(
                Instant::now() < until,
                "The tab must accept clicks after the Guide moved beyond its old surface"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    fn private_input(mode: &str) {
        assert_eq!(
            std::env::var("NEXUS_PRIVATE_GUIDE_WAYLAND_TEST").as_deref(),
            Ok("yes")
        );
        let helper = std::env::var_os("NEXUS_OVERLAY_TEST_INPUT").unwrap();
        assert!(std::process::Command::new(helper)
            .arg(mode)
            .status()
            .unwrap()
            .success());
    }
    fn wait_until(mut f: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(3);
        while !f() {
            assert!(
                Instant::now() < until,
                "Private Guide fixture did not settle"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    #[test]
    #[ignore = "requires a private KWin fullscreen pointer-lock fixture"]
    fn guide_locked_game_tabs_and_close() {
        assert_eq!(
            std::env::var("NEXUS_PRIVATE_GUIDE_WAYLAND_TEST").as_deref(),
            Ok("yes")
        );
        let worker = Worker::start(
            Panel {
                heading: "Friends".into(),
                chat_label: "Messages".into(),
                chat_available: true,
                party: PartyPanel {
                    available: true,
                    open: true,
                    title: "Party".into(),
                    ..Default::default()
                },
                inbox: InboxPanel {
                    available: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            Side::Left,
        )
        .unwrap();
        wait_frame(&worker, 1).unwrap();
        private_input("party");
        let mut actions = Vec::new();
        wait_until(|| {
            actions.extend(worker.actions());
            !actions.is_empty()
        });
        assert_eq!(actions, [Action::ShowParty(false)]);
        actions.clear();
        // With Party still open in the view, Messages should be directly clickable.
        private_input("messages");
        wait_until(|| {
            actions.extend(worker.actions());
            !actions.is_empty()
        });
        assert_eq!(actions, [Action::OpenInbox]);
        private_input("close");
        wait_until(|| worker.finished());
        assert!(worker.stopping());
        worker.reap().unwrap();
    }
    #[test]
    #[ignore = "requires a private KWin fullscreen input fixture"]
    fn guide_wayland_esc_and_notice_is_passive() {
        assert_eq!(
            std::env::var("NEXUS_PRIVATE_GUIDE_WAYLAND_TEST").as_deref(),
            Ok("yes")
        );
        let worker = Worker::start(Panel::default(), Side::Left).unwrap();
        wait_frame(&worker, 1).unwrap();
        private_input("escape-hold");
        wait_until(|| worker.finished());
        assert!(
            worker.stopping(),
            "Escape is a clean dismissal, not a compositor error"
        );
        worker.reap().unwrap();
        for kind in [NoticeKind::Message, NoticeKind::Invitation] {
            let toast = NoticeWorker::start(
                Notice {
                    kind,
                    title: "Inert notice".into(),
                    body: "Fixture only".into(),
                    avatar: None,
                },
                DisplayCapability::Ready,
                None,
            )
            .unwrap();
            wait_until(|| toast.presented());
            private_input("toast");
            let log = std::env::var_os("NEXUS_OVERLAY_TEST_GAME_LOG").unwrap();
            wait_until(|| {
                std::fs::read_to_string(&log).is_ok_and(|s| {
                    s.matches("game button 272 1").count()
                        >= if kind == NoticeKind::Message { 1 } else { 2 }
                })
            });
            toast.stop();
            wait_until(|| toast.finished());
            toast.reap().unwrap();
        }
    }

    #[test]
    fn native_overlay_people_directory_opens_current_profile_after_native_selection() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        view.show().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let out = events.clone();
        view.on_choose_directory(move |index| {
            out.borrow_mut().push(Action::ChooseDirectory(index))
        });
        let out = events.clone();
        view.on_directory_profile(move |token| {
            out.borrow_mut().push(Action::DirectoryProfile(token))
        });
        let out = events.clone();
        view.on_refresh_directory(move || out.borrow_mut().push(Action::RefreshDirectory));
        let click = |x: f32, y: f32| {
            let position = LogicalPosition::new(x, y);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                },
                WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                },
            ] {
                view.window().dispatch_event(event);
            }
        };
        let mut panel = Panel {
            directory: DirectoryPanel {
                available: true,
                labels: [
                    "Friends",
                    "Recent players",
                    "Suggested players",
                    "Incoming friend requests",
                    "Sent friend requests",
                    "Blocked players",
                ]
                .map(str::to_owned)
                .to_vec(),
                refresh_label: "Refresh".into(),
                ..DirectoryPanel::default()
            },
            ..Panel::default()
        };
        apply_panel(&view, &panel, None);
        click(125., 117.);
        for key in [
            slint::platform::Key::DownArrow,
            slint::platform::Key::Return,
        ] {
            view.window()
                .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
            view.window()
                .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        }
        assert_eq!(*events.borrow(), [Action::ChooseDirectory(1)]);
        let before = panel.clone();
        panel.directory.index = 1;
        panel.directory.refresh = true;
        panel.directory.people.push(Person {
            token: 18,
            name: "The current player".into(),
            presence: "Recent".into(),
            online: false,
        });
        apply_panel(&view, &panel, Some(&before));
        click(70., 184.);
        click(267., 117.);
        assert_eq!(
            *events.borrow(),
            [
                Action::ChooseDirectory(1),
                Action::DirectoryProfile(18),
                Action::RefreshDirectory
            ]
        );
    }

    #[test]
    fn native_overlay_new_chat_clicks_types_searches_and_returns() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        view.show().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let call = events.clone();
        view.on_new_chat(move || call.borrow_mut().push(Action::NewChat));
        let call = events.clone();
        view.on_search_recipient(move |visit, text| {
            call.borrow_mut()
                .push(Action::SearchRecipient(visit, text.into()))
        });
        let call = events.clone();
        view.on_choose_recipient(move |visit, token| {
            call.borrow_mut()
                .push(Action::ChooseRecipient(visit, token))
        });
        let call = events.clone();
        view.on_cancel_new_chat(move |visit| call.borrow_mut().push(Action::CancelNewChat(visit)));
        let click = |x: f32, y: f32| {
            let position = LogicalPosition::new(x, y);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                },
                WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                },
            ] {
                view.window().dispatch_event(event);
            }
        };
        let mut panel = Panel {
            chat_available: true,
            chat_label: "Chats".into(),
            inbox: InboxPanel {
                open: true,
                available: true,
                ..InboxPanel::default()
            },
            recipient: RecipientPanel {
                title: "New chat".into(),
                back: "Back".into(),
                placeholder: "Find player".into(),
                search: "Search Xbox".into(),
                search_available: true,
                ..RecipientPanel::default()
            },
            ..Panel::default()
        };
        apply_panel(&view, &panel, None);
        click(270., 80.);
        assert_eq!(*events.borrow(), [Action::NewChat]);
        panel.recipient.visit = 33;
        panel.recipient.people = vec![Person {
            token: 42,
            name: "Inert friend".into(),
            presence: String::new(),
            online: false,
        }];
        apply_panel(&view, &panel, None);
        view.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        view.set_can_compose(true);
        view.set_typing(true);
        view.invoke_focus_compose();
        for text in ["a", "b"] {
            view.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.into() });
            view.window()
                .dispatch_event(WindowEvent::KeyReleased { text: text.into() });
        }
        assert_eq!(view.get_recipient_query(), "ab");
        assert_eq!(*events.borrow(), [Action::NewChat]);
        click(265., 125.);
        click(70., 167.);
        click(50., 80.);
        assert_eq!(
            *events.borrow(),
            [
                Action::NewChat,
                Action::SearchRecipient(33, "ab".into()),
                Action::ChooseRecipient(33, 42),
                Action::CancelNewChat(33)
            ]
        );
    }

    #[test]
    fn native_overlay_inbox_uses_tabs_retry_and_only_enabled_threads() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        view.show().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let call = events.clone();
        view.on_open_inbox(move || call.borrow_mut().push(Action::OpenInbox));
        let call = events.clone();
        view.on_show_friends(move || call.borrow_mut().push(Action::ShowFriends));
        let call = events.clone();
        view.on_retry_inbox(move || call.borrow_mut().push(Action::RetryInbox));
        let call = events.clone();
        view.on_open_inbox_chat(move |token| call.borrow_mut().push(Action::OpenInboxChat(token)));
        let click = |x: f32, y: f32| {
            let position = LogicalPosition::new(x, y);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                },
                WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                },
            ] {
                view.window().dispatch_event(event);
            }
        };
        let mut panel = Panel {
            chat_available: true,
            heading: "People".into(),
            chat_label: "Chats".into(),
            inbox: InboxPanel {
                available: true,
                retry_label: "Try again".into(),
                ..InboxPanel::default()
            },
            ..Panel::default()
        };
        apply_panel(&view, &panel, None);
        click(view.get_messages_tab_center(), 24.);
        panel.inbox.open = true;
        panel.inbox.status = "Could not load conversations".into();
        panel.inbox.retry = true;
        apply_panel(&view, &panel, None);
        click(50., 160.);
        panel.inbox.retry = false;
        panel.inbox.status.clear();
        panel.inbox.rows = vec![
            InboxRow {
                token: 9,
                name: "Inert peer".into(),
                preview: "Hello".into(),
                unread: true,
            },
            InboxRow {
                token: 0,
                name: "Inert group".into(),
                preview: "Unavailable".into(),
                unread: false,
            },
        ];
        apply_panel(&view, &panel, None);
        click(77., 174.);
        click(77., 125.);
        click(view.get_friends_tab_center(), 24.);
        assert_eq!(
            *events.borrow(),
            [
                Action::OpenInbox,
                Action::RetryInbox,
                Action::OpenInboxChat(9),
                Action::ShowFriends
            ]
        );
    }

    #[test]
    fn native_overlay_relationship_requires_separate_confirmation_click() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        view.show().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let call = events.clone();
        view.on_relationship_action(move |token| {
            call.borrow_mut().push(Action::Relationship(token))
        });
        let call = events.clone();
        view.on_confirm_relationship(move |token, accept| {
            call.borrow_mut()
                .push(Action::ConfirmRelationship(token, accept))
        });
        let click = |x: f32, y: f32| {
            let position = LogicalPosition::new(x, y);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                },
                WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                },
            ] {
                view.window().dispatch_event(event);
            }
        };
        let mut panel = Panel {
            profile: Some(ProfilePane {
                party: None,
                person: Person {
                    token: 4,
                    name: "Inert player".into(),
                    presence: String::new(),
                    online: false,
                },
                relationship: RelationshipPanel {
                    choices: vec![RelationshipButton {
                        token: 9,
                        label: "Block player".into(),
                    }],
                    ..RelationshipPanel::default()
                },
                status: String::new(),
                score: String::new(),
                about: String::new(),
                location: String::new(),
                history: vec![],
                history_status: String::new(),
                retry: false,
            }),
            ..Panel::default()
        };
        apply_panel(&view, &panel, None);
        click(68., 178.);
        assert_eq!(*events.borrow(), [Action::Relationship(9)]);
        let previous = panel.clone();
        panel.profile.as_mut().unwrap().relationship = RelationshipPanel {
            confirm_token: 17,
            confirm_label: "Block player".into(),
            confirm_detail: "Confirm this change".into(),
            cancel_label: "Cancel".into(),
            ..RelationshipPanel::default()
        };
        apply_panel(&view, &panel, Some(&previous));
        click(68., 202.);
        click(254., 202.);
        assert_eq!(
            *events.borrow(),
            [
                Action::Relationship(9),
                Action::ConfirmRelationship(17, false),
                Action::ConfirmRelationship(17, true)
            ]
        );
    }

    #[test]
    fn native_overlay_profile_controls_preserve_the_chat_draft() {
        use slint::Model;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        set_brand(&view);
        view.set_roster_right(true);
        view.show().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let call = events.clone();
        view.on_open_profile(move |token| call.borrow_mut().push(Action::OpenProfile(token)));
        let call = events.clone();
        view.on_close_profile(move || call.borrow_mut().push(Action::CloseProfile));
        let call = events.clone();
        view.on_profile_party(move |token| call.borrow_mut().push(Action::ProfileParty(token)));
        let click = |x: f32, y: f32| {
            let position = LogicalPosition::new(x, y);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                },
                WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                },
            ] {
                view.window().dispatch_event(event);
            }
        };
        let mut model = sample_panel();
        model.profile_available = true;
        model.heading = "Friends".into();
        model.chat_label = "Chat".into();
        model.profile_label = "Profile".into();
        model.own_profile_label = "My profile".into();
        model.profile_back_label = "Back".into();
        model.profile_title = "Xbox player profile".into();
        model.profile_history_label = "Games".into();
        apply_panel(&view, &model, None);
        if let Some(path) = std::env::var_os("NEXUS_GUIDE_ROSTER_CAPTURE") {
            slint::platform::update_timers_and_animations();
            let pixels = view.window().take_snapshot().unwrap();
            image::RgbaImage::from_raw(pixels.width(), pixels.height(), pixels.as_bytes().to_vec())
                .unwrap()
                .save(path)
                .unwrap();
        }
        click(180., 79.);
        click(265., 79.);
        assert!(
            events.borrow().is_empty(),
            "Friends header has no profile buttons"
        );
        model.chat = Some(Chat {
            token: 1,
            name: "Inert friend".into(),
            ..Chat::default()
        });
        window.set_size(PhysicalSize::new(CHAT_WIDTH, HEIGHT));
        apply_panel(&view, &model, None);
        view.set_draft("keep my draft".into());
        let avatar_rgb = [247, 20, 129, 255];
        let snapshot_pixel = || {
            let snapshot = view.window().take_snapshot().unwrap();
            let offset = ((131 * snapshot.width() + 32) * 4) as usize;
            <[u8; 4]>::try_from(&snapshot.as_bytes()[offset..offset + 4]).unwrap()
        };
        assert!(!view.get_peer_picture_loaded());
        let fallback_pixel = snapshot_pixel();
        let old = model.clone();
        let pixels = slint::SharedPixelBuffer::clone_from_slice(&avatar_rgb.repeat(16), 4, 4);
        model.chat.as_mut().unwrap().avatar =
            AvatarPixels::from_image(&slint::Image::from_rgba8(pixels));
        apply_panel(&view, &model, Some(&old));
        assert!(view.get_peer_picture_loaded());
        assert_eq!(snapshot_pixel(), avatar_rgb);
        assert_eq!(view.get_draft(), "keep my draft");
        click(32., 131.);
        assert_eq!(events.borrow().last(), Some(&Action::OpenProfile(1)));
        let old = model.clone();
        model.chat.as_mut().unwrap().avatar = None;
        apply_panel(&view, &model, Some(&old));
        assert!(!view.get_peer_picture_loaded());
        assert_eq!(snapshot_pixel(), fallback_pixel);
        let old = model.clone();
        model.profile = Some(ProfilePane {
            party: None,
            relationship: RelationshipPanel::default(),
            person: Person {
                token: 1,
                name: "Inert friend".into(),
                presence: String::new(),
                online: true,
            },
            status: String::new(),
            score: "125 Gamerscore".into(),
            about: "Inert bio".into(),
            location: String::new(),
            history: vec!["Fixture game".into()],
            history_status: String::new(),
            retry: false,
        });
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        apply_panel(&view, &model, Some(&old));
        assert!(view.get_profile_open());
        assert!(!view.get_chat_open());
        assert_eq!(view.get_profile_history().row_count(), 1);
        if let Some(path) = std::env::var_os("NEXUS_GUIDE_PROFILE_CAPTURE") {
            slint::platform::update_timers_and_animations();
            let buffer = view.window().take_snapshot().unwrap();
            image::RgbaImage::from_raw(buffer.width(), buffer.height(), buffer.as_bytes().to_vec())
                .unwrap()
                .save(path)
                .unwrap();
        }
        click(100., 181.);
        assert_eq!(events.borrow().last(), Some(&Action::OpenProfile(1)));
        let without_party = model.clone();
        model.profile.as_mut().unwrap().party = Some((71, "Invite to Party".into()));
        apply_panel(&view, &model, Some(&without_party));
        assert_eq!(view.get_profile_party_token(), 71);
        click(100., 181.);
        assert_eq!(events.borrow().last(), Some(&Action::ProfileParty(71)));
        click(45., 79.);
        assert_eq!(events.borrow().last(), Some(&Action::CloseProfile));
        let previous = model.clone();
        model.profile = None;
        window.set_size(PhysicalSize::new(CHAT_WIDTH, HEIGHT));
        apply_panel(&view, &model, Some(&previous));
        assert!(view.get_chat_open());
        assert_eq!(view.get_draft(), "keep my draft");
        assert_eq!(view.get_profile_history().row_count(), 0);
    }

    #[test]
    fn native_overlay_real_scene_uses_game_bar_controls_and_keeps_draft_on_failed_send() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        set_brand(&view);
        view.set_roster_right(true);
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        view.show().unwrap();
        let open = Rc::new(Cell::new(0));
        let last_open = open.clone();
        view.on_open_chat(move |token| last_open.set(token));
        let mut model = sample_panel();
        apply_panel(&view, &model, None);
        let click = |x, y| {
            let position = LogicalPosition::new(x, y);
            view.window()
                .dispatch_event(WindowEvent::PointerMoved { position });
            view.window().dispatch_event(WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Left,
            });
            view.window().dispatch_event(WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Left,
            });
        };
        click(68., 355.);
        assert_eq!(open.get(), 1);
        model.chat = Some(Chat {
            token: 1,
            name: "Rony".into(),
            online: true,
            presence: "Online".into(),
            messages: vec![
                Message {
                    author: "Rony".into(),
                    text: "Máš ještě místo?".into(),
                    time: "22:46".into(),
                    mine: false,
                },
                Message {
                    author: "Ty".into(),
                    text: "Jo, pošlu ti pozvánku.".into(),
                    time: "22:47".into(),
                    mine: true,
                },
            ],
            ..Chat::default()
        });
        window.set_size(PhysicalSize::new(CHAT_WIDTH, HEIGHT));
        apply_panel(&view, &model, None);
        view.set_can_compose(true);
        let invites = Rc::new(Cell::new(0));
        let clicked_invite = invites.clone();
        view.on_invite(move |token| clicked_invite.set(token));
        click(355., 129.);
        assert_eq!(invites.get(), 0, "Unavailable must not dispatch");
        let previous = model.clone();
        model.invite_enabled = true;
        model.chat_invite_enabled = true;
        model.invite_reason = "Pozvánka vyžaduje online lobby s volným místem.".into();
        model.chat_invite_reason = model.invite_reason.clone();
        apply_panel(&view, &model, Some(&previous));
        click(355., 129.);
        assert_eq!(invites.get(), 1);
        invites.set(0);
        click(658., 360.);
        assert_eq!(invites.get(), 1);
        let compose = Rc::new(Cell::new(false));
        let clicked = compose.clone();
        view.on_compose(move || clicked.set(true));
        click(62., 401.);
        assert!(compose.get());
        if let Some(path) = std::env::var_os("NEXUS_OVERLAY_CAPTURE") {
            slint::platform::update_timers_and_animations();
            let buffer = view.window().take_snapshot().unwrap();
            image::RgbaImage::from_raw(buffer.width(), buffer.height(), buffer.as_bytes().to_vec())
                .unwrap()
                .save(path)
                .unwrap();
        }
        view.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        view.set_typing(true);
        view.invoke_focus_compose();
        let out = Rc::new(std::cell::RefCell::new(None));
        let reply = out.clone();
        view.on_send(move |token, text| {
            reply.replace(Some((token, text.to_string())));
        });
        for text in ["A", "h", "o", "j", "ř"] {
            view.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.into() });
            view.window()
                .dispatch_event(WindowEvent::KeyReleased { text: text.into() });
        }
        assert_eq!(view.get_draft(), "Ahojř");
        click(359., 401.);
        assert_eq!(out.borrow().as_ref(), Some(&(1, "Ahojř".into())));
        let old = model.clone();
        model.chat.as_mut().unwrap().status = "Delivery could not be confirmed".into();
        apply_panel(&view, &model, Some(&old));
        assert_eq!(view.get_draft(), "Ahojř");
        let old = model.clone();
        model.chat.as_mut().unwrap().sent = 1;
        apply_panel(&view, &model, Some(&old));
        assert_eq!(view.get_draft(), "");
    }

    #[test]
    fn native_overlay_outgoing_picker_stages_separately_from_confirmation() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        view.show().unwrap();
        let mut panel = sample_panel();
        panel.incoming_title = "Game invitations".into();
        panel.cancel_label = "Cancel".into();
        panel.recipients = vec!["Friend".into(), "Ada".into(), "Ben".into()];
        panel.outgoing = vec![OutgoingInvite {
            token: 17,
            title: "Fixture game".into(),
            phase: "Choose a friend below, then send an invitation.".into(),
            choosing: true,
            can_choose: true,
            can_send: false,
            can_cancel: true,
            recipient: "Friend".into(),
            send_label: "Invite".into(),
        }];
        let actions = Rc::new(std::cell::RefCell::new(Vec::new()));
        let out = actions.clone();
        view.on_stage_outgoing(move |token, label| {
            out.borrow_mut()
                .push(Action::StageOutgoing(token, label.into()))
        });
        let out = actions.clone();
        view.on_submit_outgoing(move |token, send| {
            out.borrow_mut().push(Action::SubmitOutgoing(token, send))
        });
        let click = |x, y| {
            let position = LogicalPosition::new(x, y);
            view.window()
                .dispatch_event(WindowEvent::PointerMoved { position });
            view.window().dispatch_event(WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Left,
            });
            view.window().dispatch_event(WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Left,
            });
        };
        let key = |key: slint::platform::Key| {
            view.window()
                .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
            view.window()
                .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        };
        apply_panel(&view, &panel, None);
        click(100., 255.);
        assert!(actions.borrow().is_empty());
        click(130., 225.);
        key(slint::platform::Key::DownArrow);
        key(slint::platform::Key::Return);
        assert_eq!(
            *actions.borrow(),
            vec![Action::StageOutgoing(17, "Ada".into())]
        );
        let previous = panel.clone();
        panel.outgoing[0].recipient = "Ada".into();
        panel.outgoing[0].can_send = true;
        apply_panel(&view, &panel, Some(&previous));
        click(100., 255.);
        click(270., 255.);
        assert_eq!(
            *actions.borrow(),
            vec![
                Action::StageOutgoing(17, "Ada".into()),
                Action::SubmitOutgoing(17, true),
                Action::SubmitOutgoing(17, false)
            ]
        );
        if let Some(path) = std::env::var_os("NEXUS_GUIDE_PICKER_CAPTURE") {
            let buffer = view.window().take_snapshot().unwrap();
            image::RgbaImage::from_raw(buffer.width(), buffer.height(), buffer.as_bytes().to_vec())
                .unwrap()
                .save(path)
                .unwrap();
        }
    }

    #[test]
    fn native_overlay_incoming_invite_hits_only_enabled_accept_control() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone()))).unwrap();
        let view = GuideView::new().unwrap();
        set_brand(&view);
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        view.show().unwrap();
        let mut panel = sample_panel();
        panel.incoming_title = "Game invitations".into();
        panel.accept_label = "Accept".into();
        panel.incoming = vec![IncomingInvite {
            token: 14400,
            title: "Fixture title".into(),
            detail: "Invitation from Fixture sender".into(),
            enabled: true,
        }];
        let clicked = Rc::new(Cell::new(0));
        let out = clicked.clone();
        view.on_accept_incoming(move |token| out.set(token));
        let click = |x, y| {
            let position = LogicalPosition::new(x, y);
            view.window()
                .dispatch_event(WindowEvent::PointerMoved { position });
            view.window().dispatch_event(WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Left,
            });
            view.window().dispatch_event(WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Left,
            });
        };
        apply_panel(&view, &panel, None);
        click(60., 177.);
        assert_eq!(clicked.get(), 0);
        click(265., 177.);
        assert_eq!(clicked.get(), 14400);
        if let Some(path) = std::env::var_os("NEXUS_GUIDE_INCOMING_CAPTURE") {
            let buffer = view.window().take_snapshot().unwrap();
            image::RgbaImage::from_raw(buffer.width(), buffer.height(), buffer.as_bytes().to_vec())
                .unwrap()
                .save(path)
                .unwrap();
        }
        let before = panel.clone();
        panel.incoming[0].enabled = false;
        clicked.set(0);
        apply_panel(&view, &panel, Some(&before));
        click(265., 177.);
        assert_eq!(clicked.get(), 0);
        eprintln!(
            "[guide-incoming-scene] real-pointer=true exact-token=true disabled-no-callback=true"
        );
    }

    #[test]
    #[ignore = "requires a private virtual Wayland compositor and its isolated input fixture"]
    fn native_overlay_receives_compositor_keyboard_only_in_explicit_composer() {
        let fixture = std::env::var_os("NEXUS_OVERLAY_INPUT_FIXTURE")
            .expect("Use the isolated input fixture");
        assert_eq!(
            std::env::var("WAYLAND_DISPLAY").as_deref(),
            Ok("nexus-fixture")
        );
        assert!(std::env::var_os("XDG_RUNTIME_DIR")
            .is_some_and(|p| p.to_string_lossy().contains("virtual-runtime")));
        let mut panel = sample_panel();
        panel.chat = Some(Chat {
            token: 1,
            name: "Fixture friend".into(),
            online: true,
            ..Chat::default()
        });
        let worker = Worker::start(panel, Side::Left).unwrap();
        wait_frame(&worker, 2).unwrap();
        let output = std::process::Command::new(fixture).output().unwrap();
        assert!(
            output.status.success(),
            "Virtual input helper failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let timeout = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(Action::Send(token, text)) = worker.actions().pop_front() {
                assert_eq!(
                    (token, text.as_str()),
                    (1, "hi"),
                    "Keys typed before targeting the composer must not be sent"
                );
                break;
            }
            assert!(
                Instant::now() < timeout,
                "No composed message from the real Wayland input path"
            );
            thread::sleep(Duration::from_millis(10));
        }
        worker.stop();
        worker.reap().unwrap();
    }

    #[test]
    fn native_overlay_pixel_and_buffer_contract() {
        assert_eq!(layout(360, 180).unwrap(), (64_800, 1440));
        for dimensions in [(0, 1), (1, 0), (u32::MAX, 1), (1, 1025)] {
            assert!(layout(dimensions.0, dimensions.1).is_err());
        }
        assert_eq!(argb(PremultipliedRgbaColor::default()), [0; 4]);
        assert_eq!(
            u32::from_ne_bytes(argb(PremultipliedRgbaColor {
                alpha: 128,
                red: 64,
                green: 32,
                blue: 16
            })),
            0x80402010
        );
    }
}
