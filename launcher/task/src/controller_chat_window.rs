//! Independent native desktop conversations. Only the launcher owns the wire.
use super::{App, Controller, Fields, Json, Value, Wire};
use crate::generated::DesktopChat;
use serde_json::json;
use slint::{winit_030::WinitWindowAccessor as _, ComponentHandle};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::Rc,
    time::{Duration, Instant},
};

pub(super) const READ: &str = "desktop-chat-read";
pub(super) const SEND: &str = "desktop-chat-send";
const CONVERSATION: &str = "xbox-social-conversation";
const MESSAGE: &str = "xbox-social-send";
const CAPACITY: usize = 8;

#[derive(Debug, PartialEq, Eq)]
struct Account {
    player: String,
    store: Option<String>,
    backend: Option<String>,
}
impl Account {
    fn current(snapshot: &Json) -> Option<Self> {
        let auth = snapshot.child("auth")?;
        if auth.flag("running") == Some(true) {
            return None;
        }
        let store = (auth.flag("stored") == Some(true))
            .then(|| auth.text("username"))
            .flatten()
            .map(str::to_owned);
        let player = auth
            .text("player")
            .or(store.as_deref())
            .filter(|p| !p.trim().is_empty() && p.len() <= 512 && !p.chars().any(char::is_control))?
            .to_owned();
        let backend = snapshot
            .child("backend")
            .and_then(|v| v.text("binaryPath"))
            .map(str::to_owned);
        Some(Self {
            player,
            store,
            backend,
        })
    }
}
#[derive(Default)]
struct Events {
    draft: Option<String>,
    send: Option<String>,
    refresh: bool,
    open_profile: bool,
    closed: bool,
}
struct Chat {
    view: DesktopChat,
    events: Rc<RefCell<Events>>,
    read: Option<String>,
    read_for_review: bool,
    refresh_requested: bool,
    writing: Option<String>,
    submitted: Option<String>,
    received: Option<Json>,
    seen: bool,
    due: Instant,
    uncertain: bool,
    send_busy: bool,
    read_error: bool,
    profile_error: bool,
}
impl Chat {
    fn new(view: DesktopChat) -> Self {
        let events = Rc::new(RefCell::new(Events::default()));
        let input = events.clone();
        view.on_compose(move |text| {
            input.borrow_mut().draft = Some(text.chars().take(512).collect())
        });
        let input = events.clone();
        let weak = view.as_weak();
        view.on_send(move || {
            let mut input = input.borrow_mut();
            let Some(view) = weak.upgrade() else {
                return;
            };
            if input.send.is_none() && !input.closed && view.get_can_send() {
                input.send = Some(
                    input
                        .draft
                        .clone()
                        .unwrap_or_else(|| view.get_draft().to_string()),
                );
            }
        });
        let input = events.clone();
        view.on_refresh(move || input.borrow_mut().refresh = true);
        let input = events.clone();
        view.on_open_profile(move || input.borrow_mut().open_profile = true);
        let input = events.clone();
        view.window().on_close_requested(move || {
            input.borrow_mut().closed = true;
            slint::CloseRequestResponse::HideWindow
        });
        Self {
            view,
            events,
            read: None,
            read_for_review: false,
            refresh_requested: false,
            writing: None,
            submitted: None,
            received: None,
            seen: false,
            due: Instant::now(),
            uncertain: false,
            send_busy: false,
            read_error: false,
            profile_error: false,
        }
    }
    fn active(&self) -> bool {
        self.view.window().is_visible()
            && self
                .view
                .window()
                .with_winit_window(|w| w.has_focus() && w.is_minimized() != Some(true))
                .unwrap_or(false)
    }
    fn raise(&self) {
        self.view.window().set_minimized(false);
        self.view.window().with_winit_window(|w| w.focus_window());
    }
    fn close(self) {
        let _ = self.view.hide();
    }
    fn update(&self, lang: &crate::i18n::Lang) {
        let typed = self.view.get_draft().chars().count() as i32;
        self.view.set_typed(typed);
        self.view.set_loading(self.read.is_some());
        self.view.set_sending(self.writing.is_some());
        let pending=self.writing.as_deref().zip(self.submitted.as_deref());
        self.view.set_messages(crate::ui::paint::chat_messages(self.received.as_ref(),pending,lang));
        self.view.set_can_send(
            !self.uncertain && self.writing.is_none() && valid_body(self.view.get_draft().as_str()),
        );
        self.view.set_problem(
            if self.uncertain {
                local(
                    lang,
                    "Xbox did not confirm delivery. Refresh before sending again.",
                    "Xbox doručení nepotvrdil. Před dalším odesláním obnov konverzaci.",
                )
            } else if self.send_busy {
                local(
                    lang,
                    "Another Xbox action is in progress. Try again when it finishes.",
                    "Jiná akce Xbox právě probíhá. Zkus to po jejím dokončení.",
                )
            } else if self.profile_error {
                lang.t("social.desktop_profile_failed")
            } else if self.read_error {
                local(
                    lang,
                    "Xbox could not load this conversation.",
                    "Konverzaci se z Xboxu nepodařilo načíst.",
                )
            } else {
                String::new()
            }
            .into(),
        );
    }
}
fn local(lang: &crate::i18n::Lang, en: &str, cs: &str) -> String {
    if lang.code().split('-').next() == Some("cs") {
        cs.into()
    } else {
        lang.text(en)
    }
}
fn valid_body(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= 256
        && !text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
}
#[derive(Default)]
pub(super) struct Windows {
    account: Option<Account>,
    chats: BTreeMap<String, Chat>,
}

impl Controller {
    fn pop_chat_account(&self) -> Option<Account> {
        if !self.has_snapshot
            || !self.companion_note.is_empty()
            || !self.implemented(CONVERSATION)
            || !self.implemented(MESSAGE)
        {
            return None;
        }
        Account::current(&self.snapshot)
    }
    pub(crate) fn close_pop_chats(&mut self) {
        for (_, chat) in std::mem::take(&mut self.pop_chats.chats) {
            chat.close();
        }
        self.pop_chats.account = None;
    }
    pub(super) fn sync_pop_chats(&mut self) {
        let account = self.pop_chat_account();
        if self.pop_chats.account != account {
            self.close_pop_chats();
            self.pop_chats.account = account;
        }
        self.pop_chats
            .chats
            .retain(|_, chat| !chat.events.borrow().closed);
    }
    pub(super) fn close_pop_chat(&mut self, peer: &str) {
        if let Some(chat) = self.pop_chats.chats.remove(peer) {
            chat.close();
        }
    }
    pub(crate) fn can_pop_chat(&self, peer: &str) -> bool {
        self.social_open
            && crate::core_social::xuid(peer)
            && !self.relationship_blocks_message(peer)
            && self
                .pop_chat_account()
                .is_some_and(|a| self.social.identity.as_deref() == Some(a.player.as_str()))
            && ((self.social.tab == "chats" && self.social.selected.as_deref() == Some(peer))
                || (self.social.tab == "profile" && self.social.profile_target == peer))
    }
    pub(super) fn can_pop_chat_from_menu(&self, peer:&str)->bool {
        self.social_open && self.social.tab=="friends" && crate::core_social::xuid(peer)
            && !self.relationship_blocks_message(peer)
            && self.pop_chat_account().is_some_and(|a|self.social.identity.as_deref()==Some(a.player.as_str()))
    }
    pub(super) fn open_pop_chat_from_menu(&mut self,ui:&App,wire:&Wire,peer:&str) {
        if self.dialog.is_none() && self.picker.is_none() && self.can_pop_chat_from_menu(peer) {
            self.show_pop_chat(ui,wire,peer);
        }
    }
    pub(super) fn open_pop_chat(&mut self, ui: &App, wire: &Wire, peer: &str) {
        if self.dialog.is_some()
            || self.picker.is_some()
            || !self.can_pop_chat(peer)
            || (self.social.tab == "profile" && !ui.get_relationship_message_allowed())
        {
            return;
        }
        self.show_pop_chat(ui,wire,peer);
    }
    fn show_pop_chat(&mut self,ui:&App,wire:&Wire,peer:&str) {
        self.sync_pop_chats();
        if let Some(chat) = self.pop_chats.chats.get(peer) {
            chat.raise();
            return;
        }
        if self.pop_chats.chats.len() >= CAPACITY {
            self.toast(ui,"error",&local(&self.lang,"Close an Xbox chat window before opening another. Up to eight chats can be open.","Nejdřív zavři některé okno chatu. Můžeš mít otevřených nejvýše osm."));
            return;
        }
        let result = (|| -> Result<Chat, slint::PlatformError> {
            let view = DesktopChat::new()?;
            let chat = Chat::new(view);
            self.paint_pop_chat_identity(peer, &chat.view);
            chat.view.set_subtitle("Xbox".into());
            chat.view.set_empty_label(
                local(
                    &self.lang,
                    "No messages in this conversation.",
                    "V této konverzaci nejsou žádné zprávy.",
                )
                .into(),
            );
            chat.view.set_loading_label(
                local(&self.lang, "Loading conversation…", "Načítám konverzaci…").into(),
            );
            chat.view
                .set_compose_hint(self.lang.t("social.type_a_message_00cd58").into());
            chat.view
                .set_send_label(local(&self.lang, "Send", "Odeslat").into());
            chat.view
                .set_refresh_label(self.lang.t("ui.refresh_0e91610").into());
            chat.view.set_profile_enabled(self.implemented("xbox-social-people"));
            chat.view.set_profile_label(self.lang.t("social.xbox_player_profile_b05c1d").into());
            chat.view.set_loading(true);
            chat.view.show()?;
            chat.raise();
            Ok(chat)
        })();
        let Ok(chat) = result else {
            self.toast(
                ui,
                "error",
                &local(
                    &self.lang,
                    "The Xbox chat window could not open.",
                    "Okno chatu Xbox se nepodařilo otevřít.",
                ),
            );
            return;
        };
        self.pop_chats.chats.insert(peer.to_owned(), chat);
        self.advance_pop_chats(ui, wire, true);
    }
    fn paint_pop_chat_identity(&mut self, peer: &str, view: &DesktopChat) {
        let rows = self
            .social
            .friends
            .as_ref()
            .into_iter()
            .chain(self.social.people.as_ref())
            .chain(self.social.lists.rows.as_ref());
        let person = self
            .social
            .profile
            .as_ref()
            .filter(|p| p.text("xuid") == Some(peer))
            .or_else(|| {
                rows.flat_map(|r| r.items(""))
                    .find(|p| p.text("xuid") == Some(peer))
            });
        let (name, avatar) = person
            .map(|p| {
                (
                    p.text("gamertag").map(str::to_owned),
                    p.text("avatarUrl").map(str::to_owned),
                )
            })
            .unwrap_or_default();
        if let Some(name) = name {
            view.set_heading(name.into());
        } else if view.get_heading().is_empty() {
            view.set_heading(local(&self.lang, "Xbox player", "Hráč Xbox").into());
        }
        view.set_avatar_initial(
            view.get_heading()
                .chars()
                .next()
                .map(|ch| ch.to_uppercase().to_string())
                .unwrap_or_default()
                .into(),
        );
        if let Some(art) = self.peek_avatar(avatar.as_deref()) {
            view.set_avatar(art);
            view.set_avatar_loaded(true);
        }
    }
    /// Returns true when the host should raise the main launcher window.
    pub(crate) fn advance_pop_chats(&mut self, ui: &App, wire: &Wire, connected: bool) -> bool {
        if !connected {
            self.close_pop_chats();
            return false;
        }
        self.sync_pop_chats();
        if self.pop_chats.chats.is_empty() {
            return false;
        }
        let account = self.pop_chats.account.as_ref().unwrap().player.clone();
        let now = Instant::now();
        let mut viewed = Vec::new();
        let mut profile = None;
        let peers = self.pop_chats.chats.keys().cloned().collect::<Vec<_>>();
        for peer in peers {
            let chat = self.pop_chats.chats.get_mut(&peer).unwrap();
            let events = std::mem::take(&mut *chat.events.borrow_mut());
            // A close beats even a send from the same event processing frame.
            if events.closed {
                self.close_pop_chat(&peer);
                continue;
            }
            if events.open_profile && chat.view.window().is_visible() && chat.view.get_profile_enabled() {
                profile.get_or_insert_with(||peer.clone());
            }
            if let Some(draft) = events.draft {
                chat.view.set_draft(draft.into());
                chat.update(&self.lang);
            }
            if events.refresh {
                chat.refresh_requested = true;
                chat.due = now;
            }
            if !chat.seen && chat.active() {
                if let Some(log) = &chat.received {
                    viewed.push((peer.clone(), log.clone()));
                    chat.seen = true;
                }
            }
            if let Some(text) = events
                .send
                .filter(|text| !chat.uncertain && chat.writing.is_none() && valid_body(text))
            {
                // A different window (including the main shelf) may already own a write.
                if self
                    .pending
                    .values()
                    .any(|m| matches!(m.as_str(), MESSAGE | crate::social_relationship::CHANGE))
                {
                    chat.send_busy = true;
                    chat.update(&self.lang);
                    continue;
                }
                let id = self
                    .send(
                        ui,
                        wire,
                        MESSAGE,
                        vec![json!(account), json!(peer), json!(text)],
                        SEND,
                    )
                    .ok();
                let chat = self.pop_chats.chats.get_mut(&peer).unwrap();
                chat.writing = id;
                if chat.writing.is_some() {
                    if chat.view.get_draft().as_str() == text { chat.view.set_draft("".into()); }
                    chat.submitted = Some(text);
                }
                chat.send_busy = false;
                chat.uncertain = chat.writing.is_none();
                chat.update(&self.lang);
            }
        }
        if !viewed.is_empty() {
            self.notifications.sync(&self.snapshot);
            if self.notifications.account.as_deref() == Some(account.as_str()) {
                let before = self.notifications.reads.clone();
                for (peer, log) in viewed {
                    self.notifications.viewed(&peer, &log);
                }
                if before != self.notifications.reads {
                    self.paint(ui);
                }
            }
        }
        let raise = profile.is_some_and(|peer| {
            let opened = self.open_full_profile(ui, wire, &peer);
            if let Some(chat) = self.pop_chats.chats.get_mut(&peer) {
                chat.profile_error = !opened;
                chat.update(&self.lang);
            }
            opened
        });
        // Minimized/hidden windows do not poll. Only one outstanding history
        // read across these windows, to leave room for the existing Social UI.
        if self.pending_labels.values().any(|label| label == READ) {
            return raise;
        }
        let next = self
            .pop_chats
            .chats
            .iter()
            .filter(|(_, c)| {
                c.due <= now
                    && (!c.uncertain || c.refresh_requested)
                    && c.read.is_none()
                    && c.writing.is_none()
                    && c.view.window().is_visible()
                    && c.view
                        .window()
                        .with_winit_window(|w| w.is_minimized() != Some(true))
                        .unwrap_or(true)
            })
            .min_by_key(|(_, c)| c.due)
            .map(|(peer, _)| peer.to_owned());
        if let Some(peer) = next {
            let id = self
                .send(ui, wire, CONVERSATION, vec![json!(peer)], READ)
                .ok();
            let chat = self.pop_chats.chats.get_mut(&peer).unwrap();
            chat.due = now + Duration::from_secs(if chat.active() { 5 } else { 20 });
            chat.read_for_review = chat.uncertain && chat.refresh_requested && id.is_some();
            chat.refresh_requested = false;
            chat.read = id;
            chat.read_error = chat.read.is_none();
            chat.update(&self.lang);
        }
        raise
    }
    pub(super) fn pop_chat_reply(
        &mut self,
        ui: &App,
        wire: &Wire,
        label: &str,
        id: &str,
        ok: bool,
        result: &Value,
    ) {
        self.sync_pop_chats();
        let peer = self
            .pop_chats
            .chats
            .iter()
            .find(|(_, chat)| {
                if label == READ {
                    chat.read.as_deref() == Some(id)
                } else {
                    chat.writing.as_deref() == Some(id)
                }
            })
            .map(|(peer, _)| peer.clone());
        let Some(peer) = peer else {
            return;
        };
        let chat = self.pop_chats.chats.get_mut(&peer).unwrap();
        let follow_up = if label == READ {
            chat.read = None;
            let reviewed = std::mem::take(&mut chat.read_for_review);
            if ok && result.is_array() {
                let log = Json::from_value(result);
                if chat.received.as_ref() != Some(&log) {
                    chat.received = Some(log);
                    chat.seen = false;
                }
                if reviewed {
                    chat.uncertain = false;
                }
                chat.read_error = false;
            } else {
                chat.read_error = true;
            }
            false
        } else {
            chat.writing = None;
            chat.uncertain = !ok || result["id"].as_str().is_none_or(str::is_empty);
            let submitted=chat.submitted.take();
            if !chat.uncertain {
                if let (Some(message),Some(text))=(result["id"].as_str(),submitted) {
                    let log=chat.received.get_or_insert_with(||Json::List(Vec::new()));
                    if let Json::List(rows)=log {
                        if !rows.iter().any(|row|row.text("id")==Some(message)) {
                            rows.push(Json::from_value(&json!({"id":message,"text":text,"mine":true,"timestamp":chrono::Utc::now().to_rfc3339()})));
                        }
                    }
                }
                chat.due = Instant::now();
            } else if chat.view.get_draft().is_empty() && chat.events.borrow().draft.is_none() {
                if let Some(text)=submitted { chat.view.set_draft(text.into()); }
            }
            !chat.uncertain
        };
        chat.update(&self.lang);
        let view = chat.view.clone_strong();
        self.paint_pop_chat_identity(&peer, &view);
        if follow_up {
            self.advance_pop_chats(ui, wire, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::{
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
        Platform, PointerEventButton, WindowAdapter, WindowEvent,
    };
    use slint::{Model, PhysicalSize, Rgb8Pixel, Timer};

    fn owner(store: &str) -> Value {
        json!({"settings":{"firstRunCompleted":true,"interfaceLanguage":"en"},"auth":{"stored":true,"username":store,"player":"fixture-xbox"},"backend":{"binaryPath":"/fixture/backend"}})
    }
    fn controller(ui: &App) -> Controller {
        let mut c = Controller::new(crate::i18n::Lang::new("en"));
        c.apply_snapshot(ui, &owner("fixture-store"));
        c.implemented = vec![CONVERSATION.into(), MESSAGE.into(), "xbox-social-people".into()];
        c.social_open = true;
        c.social.identity = Some("fixture-xbox".into());
        c.social.initialized = true;
        c.social.tab = "chats".into();
        c.social.selected = Some("42".into());
        c.social.friends = Some(Json::from_value(
            &json!([{"xuid":"42","gamertag":"Fixture peer"}]),
        ));
        c.paint(ui);
        c
    }
    fn message(peer: &str, id: &str, title: &str) -> Value {
        json!([{"id":id,"sender":peer,"timestamp":"2026-11-24T07:44:00Z","text":title,"mine":false,"hidden":false}])
    }

    #[test]
    fn native_chat_window_owns_reads_and_writes_per_peer_and_scope() {
        use std::cell::Cell;
        #[derive(Default)]
        struct Scenes {
            windows: RefCell<Vec<Rc<MinimalSoftwareWindow>>>,
            clock: Cell<Duration>,
        }
        struct Offscreen(Rc<Scenes>);
        impl Platform for Offscreen {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
                self.0.windows.borrow_mut().push(window.clone());
                Ok(window)
            }
            fn duration_since_start(&self) -> Duration {
                self.0.clock.get()
            }
        }
        let scenes = Rc::new(Scenes::default());
        slint::platform::set_platform(Box::new(Offscreen(scenes.clone()))).unwrap();
        let ui = App::new().unwrap();
        ui.window().set_size(PhysicalSize::new(1440, 900));
        ui.show().unwrap();
        let ctl = Rc::new(RefCell::new(controller(&ui)));
        let (wire, frames) = Wire::capturing_for_tests();
        let call = |action: &str, target: &str| {
            ctl.borrow_mut().intent(
                &ui,
                &wire,
                "fixture",
                &crate::domain::connection::Connection::Ready,
                action,
                target,
                "",
            )
        };
        let plc = ctl.clone();
        let w = wire.clone();
        let weak = ui.as_weak();
        ui.on_intent(move |action, target, value| {
            if let Some(ui) = weak.upgrade() {
                plc.borrow_mut().intent(
                    &ui,
                    &w,
                    "fixture",
                    &crate::domain::connection::Connection::Ready,
                    &action,
                    &target,
                    &value,
                );
            }
        });
        let next = || -> Value {
            serde_json::from_slice(&frames.try_recv().expect("expected fixture request")[4..])
                .unwrap()
        };
        let answer = |frame: &Value, ok, result: &Value| {
            let id = frame["id"].as_str().unwrap();
            wire.complete_request(id);
            ctl.borrow_mut().response(&ui, &wire, id, ok, result, None);
        };
        let advance = || ctl.borrow_mut().advance_pop_chats(&ui, &wire, true);
        let popup = |peer: &str| {
            ctl.borrow()
                .pop_chats
                .chats
                .get(peer)
                .unwrap()
                .view
                .clone_strong()
        };
        let click = |window: &slint::Window, x, y| {
            let position = slint::LogicalPosition::new(x, y);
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
                window.dispatch_event(event);
            }
        };
        let render = |index: usize, width: usize, height: usize| {
            let window = scenes.windows.borrow()[index].clone();
            let mut pixels = vec![Rgb8Pixel::default(); width * height];
            for _ in 0..7 {
                scenes
                    .clock
                    .set(scenes.clock.get() + Duration::from_millis(40));
                slint::platform::update_timers_and_animations();
                window.draw_if_needed(|r| {
                    r.render(&mut pixels, width);
                });
            }
        };
        call("social-pop-chat", "43");
        assert!(frames.try_recv().is_err());
        let hit = Rc::new(Cell::new((0., 0.)));
        let record = hit.clone();
        ui.global::<crate::generated::Focus>()
            .on_publish(move |_, id, _, x, y, w, h, enabled| {
                if id == 9452 && enabled {
                    record.set((x + w / 2., y + h / 2.));
                }
            });
        ctl.borrow_mut().paint(&ui);
        render(0, 1440, 900);
        let (x, y) = hit.get();
        assert!(x > 1000. && y > 0.);
        click(ui.window(), x, y);
        let read = next();
        assert_eq!(read["args"], json!(["42"]));
        let a = popup("42");
        assert!(a.window().is_visible());
        assert_eq!(a.get_heading(), "Fixture peer");
        assert_eq!(a.get_avatar_initial(), "F");
        call("social-pop-chat", "42");
        assert_eq!(scenes.windows.borrow().len(), 2);
        answer(&read, true, &message("42", "one", "Only first peer"));
        assert_eq!(a.get_messages().row_count(), 1);
        assert_eq!(
            a.get_messages().row_data(0).unwrap().text,
            "Only first peer"
        );
        a.window().set_size(PhysicalSize::new(500, 720));
        render(1, 500, 720);
        if let Some(path) = std::env::var_os("NEXUS_DESKTOP_CHAT_CAPTURE") {
            let shot = a.window().take_snapshot().unwrap();
            image::RgbaImage::from_raw(shot.width(), shot.height(), shot.as_bytes().to_vec())
                .unwrap()
                .save(path)
                .unwrap();
        }
        click(a.window(), 80., 684.);
        a.window()
            .dispatch_event(WindowEvent::KeyPressed { text: "Z".into() });
        a.window()
            .dispatch_event(WindowEvent::KeyReleased { text: "Z".into() });
        advance();
        assert_eq!(a.get_draft(), "Z");
        let enter: slint::SharedString = slint::platform::Key::Return.into();
        a.window().dispatch_event(WindowEvent::KeyPressed {
            text: enter.clone(),
        });
        a.window()
            .dispatch_event(WindowEvent::KeyReleased { text: enter });
        advance();
        let send = next();
        assert_eq!(send["args"], json!(["fixture-xbox", "42", "Z"]));
        assert_eq!(a.get_draft(), "", "Clear immediately, before the service replies");
        let pending=a.get_messages().row_data(1).unwrap();
        assert_eq!(pending.text,"Z");assert_eq!(pending.time,"Sending…");
        answer(&send, false, &Value::Null);
        assert_eq!(a.get_draft(), "Z");
        assert!(!a.get_can_send());
        ctl.borrow_mut().pop_chats.chats.get_mut("42").unwrap().due = Instant::now();
        a.invoke_send();
        advance();
        assert!(
            frames.try_recv().is_err(),
            "Never retry or poll-unlock an uncertain send"
        );
        a.invoke_refresh();
        advance();
        answer(&next(), true, &message("42", "one", "Only first peer"));
        assert!(a.get_can_send());
        a.invoke_send();
        advance();
        let send = next();
        answer(&send, true, &json!({"id":"sent"}));
        assert_eq!(a.get_draft(), "");
        answer(&next(), true, &message("42", "one", "Only first peer"));
        ctl.borrow_mut().social.selected = Some("43".into());
        call("social-pop-chat", "43");
        let late = next();
        assert_eq!(late["args"], json!(["43"]));
        let b = popup("43");
        assert!(b.window().is_visible());
        assert_eq!(b.get_messages().row_count(), 0);
        // The foreground conversation is now 43, but the first separate
        // window is bound to 42; click its actual avatar/name hit area.
        click(a.window(), 84., 32.);
        assert!(advance(), "The host should show the launcher even while another chat history read is outstanding");
        assert!(ui.get_expanded_profile());
        assert_eq!(ui.get_social_profile_target(),"42");
        assert!(!ui.get_social_profile_is_own());
        let profile=next();assert_eq!(profile["args"],json!(["profile","42"]));
        let games=next();assert_eq!(games["args"],json!(["games","42"]));
        answer(&profile,true,&json!({"xuid":"42","gamertag":"Exact player"}));
        answer(&games,true,&json!({"items":[{"titleId":"101","name":"Exact player's game"}]}));
        assert_eq!(ui.get_social_profile_name(),"Exact player");
        assert_eq!(ui.get_social_profile_games().row_data(0).unwrap().title,"Exact player's game");
        assert!(a.window().is_visible() && b.window().is_visible());
        a.window().dispatch_event(WindowEvent::CloseRequested);
        advance();
        assert!(!a.window().is_visible());
        assert!(b.window().is_visible());
        b.window().set_size(PhysicalSize::new(500, 720));render(2,500,720);
        click(b.window(),84.,32.);
        ctl.borrow_mut()
            .apply_snapshot(&ui, &owner("other-store-same-player"));
        assert!(!advance(),"An event queued by a previous account cannot raise the launcher");
        assert!(frames.try_recv().is_err(),"The previous account's click must not request a profile");
        answer(&late, true, &message("43", "late", "Old account only"));
        assert!(!b.window().is_visible());
        assert_eq!(b.get_messages().row_count(), 0);
        assert!(ctl.borrow().pop_chats.chats.is_empty());
        eprintln!("[desktop-profile] native-identity-click=true exact-origin-peer=true raise-main=true windows-preserved=true stale-account-click-rejected=true");
    }

    #[test]
    #[ignore = "requires an existing Wayland desktop, no Xbox account"]
    fn native_chat_window_maps_two_real_wayland_toplevels() {
        use slint::winit_030::winit::{
            event_loop::EventLoop, platform::wayland::EventLoopBuilderExtWayland,
        };
        let mut builder = EventLoop::<slint::winit_030::SlintEvent>::with_user_event();
        builder.with_any_thread(true).with_wayland();
        slint::BackendSelector::new()
            .backend_name("winit".into())
            .renderer_name("software".into())
            .with_winit_event_loop_builder(builder)
            .select()
            .unwrap();
        let ui = App::new().unwrap();
        let mut c = controller(&ui);
        let (wire, _frames) = Wire::capturing_for_tests();
        Timer::single_shot(Duration::ZERO, move || {
            c.open_pop_chat(&ui, &wire, "42");
            c.open_pop_chat(&ui, &wire, "42");
            assert_eq!(c.pop_chats.chats.len(), 1);
            c.social.selected = Some("43".into());
            c.open_pop_chat(&ui, &wire, "43");
            assert_eq!(c.pop_chats.chats.len(), 2);
            Timer::single_shot(Duration::from_millis(450), move || {
                let a = c.pop_chats.chats["42"].view.clone_strong();
                let b = c.pop_chats.chats["43"].view.clone_strong();
                let aid = a
                    .window()
                    .with_winit_window(|w| w.id())
                    .expect("real first Wayland window");
                let bid = b
                    .window()
                    .with_winit_window(|w| w.id())
                    .expect("real second Wayland window");
                assert_ne!(aid, bid);
                assert!(a.window().is_visible() && b.window().is_visible());
                assert!(a.window().take_snapshot().is_ok());
                a.window().dispatch_event(WindowEvent::CloseRequested);
                c.advance_pop_chats(&ui, &wire, true);
                assert_eq!(c.pop_chats.chats.len(), 1);
                assert!(b.window().is_visible());
                c.apply_snapshot(&ui, &owner("new-store"));
                assert!(c.pop_chats.chats.is_empty());
                assert!(!b.window().is_visible());
                eprintln!("[desktop-chat] real-winit-toplevels=2 same-peer-reused=true closed-one=true account-switch-closed-other=true");
                slint::quit_event_loop().unwrap();
            });
        });
        slint::run_event_loop_until_quit().unwrap();
    }
}
