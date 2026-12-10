//! Desktop Xbox player actions, bound to the displayed profile and account.
use super::{App, Controller, Fields, Json, Value, Wire};
use crate::social_relationship::{Action, Relationship, Request, CHANGE, READ};
use serde_json::json;

pub(super) const READ_LABEL: &str = "social-relationship-read";
pub(super) const WRITE_LABEL: &str = "social-relationship-change";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Scope {
    player: String,
    store: Option<String>,
    peer: String,
}
impl Scope {
    fn current(snapshot: &Json, peer: &str) -> Option<Self> {
        if !crate::core_social::xuid(peer) {
            return None;
        }
        let auth = snapshot.child("auth")?;
        if auth.flag("running") == Some(true) {
            return None;
        }
        let store = (auth.flag("stored") == Some(true))
            .then(|| auth.text("username"))
            .flatten();
        let player = auth
            .text("player")
            .or(store)
            .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))?;
        Some(Self {
            player: player.into(),
            store: store.map(str::to_owned),
            peer: peer.into(),
        })
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Pane {
    scope: Option<Scope>,
    state: Option<Relationship>,
    read: Option<String>,
    write: Option<(String, Action)>,
    confirm: Option<Action>,
    uncertain: bool,
    confirmed: bool,
    failed_read: bool,
}
impl Pane {
    pub(super) fn cancel_confirmation(&mut self) -> bool {
        self.confirm.take().is_some()
    }
}

fn localized(lang: &crate::i18n::Lang, en: &str, cs: &str) -> String {
    if lang.code().split('-').next() == Some("cs") {
        cs.to_owned()
    } else {
        lang.text(en)
    }
}
pub(super) fn action_label(lang: &crate::i18n::Lang, action: Action) -> String {
    let cs = match action {
        Action::Request => "Přidat přítele",
        Action::Accept => "Přijmout žádost o přátelství",
        Action::Decline => "Odmítnout žádost o přátelství",
        Action::Withdraw => "Zrušit žádost o přátelství",
        Action::Remove => "Odebrat přítele",
        Action::Favorite => "Přidat do oblíbených",
        Action::Unfavorite => "Odebrat z oblíbených",
        Action::Block => "Zablokovat hráče",
        Action::Unblock => "Odblokovat hráče",
    };
    localized(lang, action.label(), cs)
}

impl Controller {
    fn relationship_scope(&self) -> Option<Scope> {
        if !self.social_open || !self.companion_note.is_empty()
            || !self.implemented(READ)
        {
            return None;
        }
        let peer=if self.social.tab=="profile" { self.social.profile_target.as_str() }
            else if self.social.tab=="friends" { self.menu.as_ref().filter(|menu|menu.social_owner.is_some())?.game_id.as_str() }
            else { return None; };
        Scope::current(&self.snapshot, peer)
            .filter(|scope| self.social.identity.as_deref() == Some(scope.player.as_str()))
    }
    pub(super) fn sync_relationship_scope(&mut self) {
        let scope = self.relationship_scope();
        if self.social.relationship.scope != scope {
            self.social.relationship = Pane {
                scope,
                ..Pane::default()
            };
        }
    }
    pub(super) fn ensure_relationship(&mut self, ui: &App, wire: &Wire) {
        self.sync_relationship_scope();
        let pane = &self.social.relationship;
        if pane.scope.is_some() && pane.state.is_none() && !pane.failed_read && !pane.uncertain {
            self.load_relationship(ui, wire);
        }
    }
    pub(super) fn invalidate_desktop_relationship(&mut self,peer:&str) {
        let pane=&mut self.social.relationship;
        if pane.scope.as_ref().is_some_and(|scope|scope.peer==peer){
            *pane=Pane{scope:pane.scope.take(),..Pane::default()};
        }
    }
    fn relationship_busy(&self) -> bool {
        self.pending.values().any(|method| method == CHANGE)
    }
    fn load_relationship(&mut self, ui: &App, wire: &Wire) {
        let pane = &self.social.relationship;
        if self.relationship_busy() || pane.read.is_some() || pane.write.is_some() {
            return;
        }
        let Some(scope) = pane.scope.clone() else {
            return;
        };
        let read = self
            .send(ui, wire, READ, vec![json!(scope.peer)], READ_LABEL)
            .ok();
        let pane = &mut self.social.relationship;
        pane.read = read;
        pane.failed_read = pane.read.is_none();
        pane.confirm = None;
        self.paint(ui);
    }
    pub(super) fn relationship_intent(
        &mut self,
        ui: &App,
        wire: &Wire,
        intent: &str,
        peer: &str,
        key: &str,
    ) {
        if self.dialog.is_some() || self.picker.is_some() {
            return;
        }
        self.sync_relationship_scope();
        let pane = &self.social.relationship;
        let Some(scope) = pane.scope.clone().filter(|s| s.peer == peer) else {
            return;
        };
        match intent {
            "social-relationship-cancel" => {
                self.social.relationship.confirm = None;
                self.paint(ui);
                return;
            }
            "social-relationship-refresh"
                if pane.confirm.is_none() && (pane.failed_read || pane.uncertain) =>
            {
                self.load_relationship(ui, wire);
                return;
            }
            _ => {}
        }
        let listed_unblock = pane.failed_read && !pane.confirmed && self.listed_blocked(peer);
        if !self.implemented(CHANGE)
            || self.relationship_busy()
            || pane.read.is_some()
            || (pane.failed_read && !listed_unblock)
            || pane.uncertain
        {
            return;
        }
        let Some(action) = Action::parse(key).filter(|a| {
            if listed_unblock {
                *a == Action::Unblock
            } else {
                pane.state.as_ref().is_some_and(|s| s.options().contains(a))
            }
        }) else {
            return;
        };
        match intent {
            "social-relationship-action" if pane.confirm.is_none() && action.confirm() => {
                self.social.relationship.confirm = Some(action);
                self.paint(ui);
                return;
            }
            "social-relationship-action" if pane.confirm.is_none() && !action.confirm() => {}
            "social-relationship-confirm" if pane.confirm == Some(action) && action.confirm() => {}
            _ => return,
        }
        let write = self
            .send(
                ui,
                wire,
                CHANGE,
                vec![json!(scope.player), json!(scope.peer), json!(action.key())],
                WRITE_LABEL,
            )
            .ok();
        if write.is_some() {
            self.guide_relationship_invalidated(peer);
            self.people_list_changed();
        }
        let pane = &mut self.social.relationship;
        pane.write = write.map(|id| (id, action));
        pane.confirm = None;
        pane.confirmed = false;
        pane.uncertain = pane.write.is_none();
        self.paint(ui);
    }
    pub(super) fn relationship_reply(
        &mut self,
        ui: &App,
        wire: &Wire,
        label: &str,
        id: &str,
        ok: bool,
        result: &Value,
    ) {
        self.sync_relationship_scope();
        let pane = &mut self.social.relationship;
        let Some(scope) = pane.scope.as_ref() else {
            return;
        };
        if label == READ_LABEL && pane.read.as_deref() == Some(id) {
            pane.read = None;
            if let Some(state) = ok
                .then(|| Relationship::from_value(result, &scope.peer))
                .flatten()
            {
                pane.state = Some(state);
                pane.failed_read = false;
                pane.uncertain = false;
            } else {
                pane.failed_read = true;
            }
        } else if label == WRITE_LABEL
            && pane
                .write
                .as_ref()
                .is_some_and(|(request, _)| request == id)
        {
            let (_, action) = pane.write.take().unwrap();
            pane.confirmed = ok
                && result["success"] == true
                && result["xuid"].as_str() == Some(scope.peer.as_str());
            pane.uncertain = !pane.confirmed;
            if pane.confirmed {
                if action == Action::Block {
                    let peer = scope.peer.clone();
                    self.guide_note_block(&peer);
                    self.close_pop_chat(&peer);
                }
                // Do not act on the former relationship while Xbox rereads it.
                self.social.poll_after = Some(std::time::Instant::now());
                self.load_relationship(ui, wire);
                return;
            }
        } else {
            return;
        }
        self.paint(ui);
    }
    pub(super) fn refresh_relationship_menu(&mut self,ui:&App,wire:&Wire) {
        self.sync_relationship_scope();
        self.load_relationship(ui,wire);
    }
    pub(super) fn relationship_menu_actions(&self,peer:&str)->Vec<(&'static str,String)> {
        if !self.implemented(CHANGE) || self.relationship_busy(){return Vec::new();}
        let pane=&self.social.relationship;
        if pane.scope!=self.relationship_scope() || !pane.scope.as_ref().is_some_and(|s|s.peer==peer)
            || pane.read.is_some() || pane.write.is_some() || pane.uncertain {return Vec::new();}
        let options=if pane.failed_read {
            if !pane.confirmed&&self.listed_blocked(peer){vec![Action::Unblock]} else {Vec::new()}
        } else {pane.state.as_ref().map_or_else(Vec::new,Relationship::options)};
        options.into_iter().map(|a|(a.key(),action_label(&self.lang,a))).collect()
    }

    pub(crate) fn relationship_blocks_message(&self, peer: &str) -> bool {
        if self.listed_blocked(peer) || self.guide_blocks_peer(peer) {
            return true;
        }
        self.social
            .relationship
            .scope
            .as_ref()
            .is_some_and(|scope| scope.peer == peer)
            && self
                .social
                .relationship
                .state
                .as_ref()
                .is_some_and(|state| state.blocked)
    }

    pub(crate) fn paint_relationship(&self, ui: &App) {
        use crate::generated::MenuEntry;
        let scope = self.relationship_scope();
        let pane = &self.social.relationship;
        let open = scope.is_some();
        let current = open && pane.scope == scope;
        let state = pane.state.as_ref().filter(|_| current);
        let writing = current && pane.write.is_some();
        let reading = current && pane.read.is_some();
        let confirm = pane.confirm.filter(|_| current);
        let busy = self.relationship_busy();
        let enabled = !reading && !busy && !writing && !pane.uncertain && !pane.failed_read;
        // Keeping the last confirmed blocked state on a failed read avoids
        // accidentally offering a chat action for a still-blocked player.
        let listed = open && self.listed_blocked(&self.social.profile_target);
        let listed_unblock =
            listed && current && pane.failed_read && !pane.confirmed && !pane.uncertain;
        let blocked = listed || state.is_some_and(|s| s.blocked);
        let mut rows = Vec::new();
        if confirm.is_none() && self.implemented(CHANGE) {
            let actions = if listed_unblock {
                vec![Action::Unblock]
            } else {
                state.map(Relationship::options).unwrap_or_default()
            };
            for action in actions {
                let index = Action::ALL.iter().position(|a| *a == action).unwrap();
                rows.push(MenuEntry {
                    key: action.key().into(),
                    scope: self.social.profile_target.as_str().into(),
                    label: action_label(&self.lang, action).into(),
                    detail: "".into(),
                    checked: false,
                    enabled: enabled || (listed_unblock && !reading && !busy && !writing),
                    focus_id: 9430 + index as i32,
                });
            }
        }
        let lang = &self.lang;
        let (en, cs) = if !open {
            ("", "")
        } else if writing || busy {
            ("Updating Xbox…", "Ukládám změnu na Xboxu…")
        } else if reading || !current || (state.is_none() && !pane.failed_read) {
            ("Checking relationship…", "Ověřuji vztah hráčů…")
        } else if pane.uncertain {
            (
                "Xbox did not confirm the change. Refresh before trying again.",
                "Xbox změnu nepotvrdil. Nejdřív obnov stav hráče.",
            )
        } else if pane.failed_read && pane.confirmed {
            (
                "Xbox confirmed the change, but the new status could not be loaded.",
                "Xbox změnu potvrdil, nový stav se ale nepodařilo načíst.",
            )
        } else if listed_unblock {
            (
                "Blocked · Profile unavailable",
                "Zablokováno · Profil není dostupný",
            )
        } else if pane.failed_read {
            (
                "Xbox relationship is unavailable.",
                "Stav vztahu na Xboxu není dostupný.",
            )
        } else if pane.confirmed {
            ("Xbox confirmed the change.", "Xbox změnu potvrdil.")
        } else {
            match state {
                Some(s) if s.blocked => ("Blocked", "Zablokováno"),
                Some(s) if s.friend && s.favorite => ("Friend · Favourite", "Přítel · Oblíbený"),
                Some(s) if s.friend => ("Friend", "Přítel"),
                Some(s) if s.request == Request::Incoming => {
                    ("Incoming friend request", "Příchozí žádost o přátelství")
                }
                Some(s) if s.request == Request::Outgoing => {
                    ("Friend request sent", "Žádost o přátelství odeslána")
                }
                Some(s) if s.request == Request::Unknown => (
                    "Friend request status unavailable.",
                    "Stav žádosti o přátelství není dostupný.",
                ),
                _ => ("", ""),
            }
        };
        ui.set_relationship_status(localized(lang, en, cs).into());
        ui.set_relationship_actions(crate::ui::models::sync_control_rows(ui.get_relationship_actions(),rows,|a,b|
            a.scope == b.scope && a.key == b.key));
        ui.set_relationship_confirm(confirm.map_or("", Action::key).into());
        ui.set_relationship_confirm_label(
            confirm
                .map_or_else(String::new, |a| action_label(lang, a))
                .into(),
        );
        let detail = match confirm {
            Some(Action::Block) => localized(
                lang,
                "Xbox will prevent communication and invitations from this player.",
                "Xbox zablokuje komunikaci a pozvánky od tohoto hráče.",
            ),
            Some(Action::Remove) => localized(
                lang,
                "Remove this player from your Xbox friends?",
                "Odebrat tohoto hráče z přátel na Xboxu?",
            ),
            _ => String::new(),
        };
        ui.set_relationship_confirm_detail(detail.into());
        ui.set_relationship_cancel_label(lang.t("ui.cancel_19766ed").into());
        ui.set_relationship_refresh_label(lang.t("social.refresh_player_status_3699b2").into());
        ui.set_relationship_can_refresh(
            current
                && !reading
                && !busy
                && confirm.is_none()
                && (pane.failed_read || pane.uncertain),
        );
        ui.set_relationship_message_allowed(
            !blocked
                && confirm.is_none()
                && !(current
                    && (writing
                        || pane.uncertain
                        || pane.failed_read
                        || (reading && pane.confirmed))),
        );
    }
}
