//! Relationship controls on the mapped Guide profile. Only a verified peer,
//! current row/confirmation token, and explicit click can reach the shared
//! account-bound Core relationship writer.
use super::{overlay_text, Action, App, Controller, Guide, Value, Wire, SEND};
use crate::{
    controller::relationship_controller::action_label,
    i18n::Lang,
    native_overlay::{RelationshipButton, RelationshipPanel},
    social_relationship::{self as relationship, Action as Change, Relationship, Request},
};
use serde_json::json;
use std::collections::HashMap;
use std::time::Instant;

pub(in crate::controller) const READ_REPLY: &str = "native-overlay-relationship-read";
pub(in crate::controller) const WRITE_REPLY: &str = "native-overlay-relationship-write";

#[derive(Default)]
pub(super) struct Pane {
    peer: Option<String>,
    refresh_token: i32,
    state: Option<Relationship>,
    read: Option<String>,
    write: Option<(String, Change)>,
    options: HashMap<i32, Change>,
    confirm: Option<(i32, Change)>,
    uncertain: bool,
    confirmed: bool,
    failed_read: bool,
}
impl Guide {
    pub(super) fn clear_relationship(&mut self) {
        self.relationship = Pane::default();
        if let Some(profile) = self.panel.profile.as_mut() {
            profile.relationship = RelationshipPanel::default();
        }
    }
    fn relation_token(&mut self) -> Option<i32> {
        self.next_token = self.next_token.checked_add(1)?;
        Some(self.next_token)
    }
    fn relationship_options(&mut self) {
        self.relationship.options.clear();
        let changes = self
            .relationship
            .state
            .as_ref()
            .map(Relationship::options)
            .unwrap_or_default();
        let verified = self
            .profile_visit
            .as_ref()
            .is_some_and(|visit| visit.verified_details());
        for change in changes
            .into_iter()
            .filter(|change| verified || *change == Change::Unblock)
        {
            let Some(token) = self.relation_token() else {
                break;
            };
            self.relationship.options.insert(token, change);
        }
    }
    fn paint_relationship(&mut self, lang: &Lang, change_enabled: bool, busy: bool) {
        let Some(profile) = self.panel.profile.as_mut() else {
            return;
        };
        let pane = &self.relationship;
        if pane.peer.is_none() {
            profile.relationship = RelationshipPanel::default();
            return;
        }
        let (en, cs) = if pane.write.is_some() || busy {
            ("Updating Xbox…", "Ukládám změnu na Xboxu…")
        } else if pane.read.is_some() {
            ("Checking relationship…", "Ověřuji vztah hráčů…")
        } else if pane.uncertain {
            (
                "Xbox did not confirm the change. Refresh before trying again.",
                "Xbox změnu nepotvrdil. Nejdřív obnov stav hráče.",
            )
        } else if pane.confirmed && pane.failed_read {
            (
                "Xbox confirmed the change, but the new status could not be loaded.",
                "Xbox změnu potvrdil, nový stav se ale nepodařilo načíst.",
            )
        } else if pane.failed_read {
            (
                "Xbox relationship is unavailable.",
                "Stav vztahu na Xboxu není dostupný.",
            )
        } else if pane.state.is_none() {
            ("Checking relationship…", "Ověřuji vztah hráčů…")
        } else if pane.confirmed {
            ("Xbox confirmed the change.", "Xbox změnu potvrdil.")
        } else {
            match pane.state.as_ref() {
                Some(state) if state.blocked => ("Blocked", "Zablokováno"),
                Some(state) if state.favorite => ("Friend · Favourite", "Přítel · Oblíbený"),
                Some(state) if state.friend => ("Friend", "Přítel"),
                Some(state) if state.request == Request::Incoming => {
                    ("Incoming friend request", "Příchozí žádost o přátelství")
                }
                Some(state) if state.request == Request::Outgoing => {
                    ("Friend request sent", "Žádost o přátelství odeslána")
                }
                Some(state) if state.request == Request::Unknown => (
                    "Friend request status unavailable.",
                    "Stav žádosti o přátelství není dostupný.",
                ),
                _ => ("", ""),
            }
        };
        let mut choices = if change_enabled
            && !busy
            && pane.read.is_none()
            && pane.write.is_none()
            && pane.confirm.is_none()
            && !pane.uncertain
            && !pane.failed_read
        {
            pane.options
                .iter()
                .map(|(&token, &change)| RelationshipButton {
                    token,
                    label: action_label(lang, change),
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        choices.sort_by_key(|row| row.token);
        let (confirm_token, confirm_label, confirm_detail) = pane.confirm.map_or_else(
            || (0, String::new(), String::new()),
            |(token, change)| {
                let (en, cs) = if change == Change::Block {
                    (
                        "Xbox will prevent communication and invitations from this player.",
                        "Xbox zablokuje komunikaci a pozvánky od tohoto hráče.",
                    )
                } else {
                    (
                        "Remove this player from your Xbox friends?",
                        "Odebrat tohoto hráče z přátel na Xboxu?",
                    )
                };
                (
                    token,
                    action_label(lang, change),
                    overlay_text(lang, en, cs),
                )
            },
        );
        let next = RelationshipPanel {
            status: overlay_text(lang, en, cs),
            choices,
            confirm_token,
            confirm_label,
            confirm_detail,
            cancel_label: lang.t("ui.cancel_19766ed"),
            refresh_label: lang.t("social.refresh_player_status_3699b2"),
            refresh_token: if !busy
                && pane.read.is_none()
                && pane.write.is_none()
                && pane.confirm.is_none()
            {
                pane.refresh_token
            } else {
                0
            },
        };
        if profile.relationship != next {
            profile.relationship = next;
            self.worker.show(self.panel.clone());
        }
    }
}
impl Controller {
    fn relationship_busy_in_guide(&self) -> bool {
        self.pending
            .values()
            .any(|method| method == relationship::CHANGE || method == SEND)
    }
    pub(in crate::controller) fn guide_blocks_peer(&self, peer: &str) -> bool {
        self.guide.as_ref().is_some_and(|guide| {
            guide.worker.mapped()
                && self.guide_scope().as_ref() == Some(&guide.scope)
                && guide.relationship_blocked.contains(peer)
        })
    }
    pub(in crate::controller) fn guide_relationship_invalidated(&mut self, peer: &str) {
        if let Some(guide) = self
            .guide
            .as_mut()
            .filter(|guide| guide.relationship.peer.as_deref() == Some(peer))
        {
            guide.clear_relationship();
            guide.worker.show(guide.panel.clone());
        }
    }
    pub(in crate::controller) fn guide_note_block(&mut self, peer: &str) {
        let scope = self.guide_scope();
        if let Some(guide) = self
            .guide
            .as_mut()
            .filter(|guide| guide.worker.mapped() && scope.as_ref() == Some(&guide.scope))
        {
            guide.relationship_blocked.insert(peer.to_owned());
            guide.sync_friend_avatars();
            if guide
                .panel
                .chat
                .as_ref()
                .and_then(|chat| guide.chat_peer(chat.token))
                == Some(peer)
            {
                guide.panel.chat = None;
                guide.chat_request = None;
                guide.recipients.chosen = None;
            }
            guide.worker.show(guide.panel.clone());
        }
    }
    fn paint_guide_relationship(&mut self) {
        let busy = self.relationship_busy_in_guide();
        let enabled = self.implemented(relationship::CHANGE);
        if let Some(guide) = self.guide.as_mut() {
            guide.paint_relationship(&self.lang, enabled, busy);
        }
    }
    fn request_guide_relationship(&mut self, ui: &App, wire: &Wire) {
        if self.relationship_busy_in_guide()
            || self
                .pending_labels
                .values()
                .any(|label| label == READ_REPLY)
        {
            return;
        }
        let Some(guide) = self.guide.as_ref() else {
            return;
        };
        let pane = &guide.relationship;
        if pane.read.is_some() || pane.write.is_some() || pane.confirm.is_some() {
            return;
        }
        let Some(peer) = pane.peer.as_ref() else {
            return;
        };
        let result = self
            .send(ui, wire, relationship::READ, vec![json!(peer)], READ_REPLY)
            .ok();
        let guide = self.guide.as_mut().unwrap();
        guide.relationship.read = result;
        guide.relationship.options.clear();
        guide.relationship.failed_read = guide.relationship.read.is_none();
        self.paint_guide_relationship();
    }
    pub(super) fn advance_guide_relationship(&mut self, ui: &App, wire: &Wire) {
        let enabled = self.implemented(relationship::READ);
        let scope = self.guide_scope();
        let Some(guide) = self
            .guide
            .as_mut()
            .filter(|guide| guide.worker.mapped() && scope.as_ref() == Some(&guide.scope))
        else {
            return;
        };
        let peer = guide
            .profile_visit
            .as_ref()
            .and_then(|visit| visit.relationship_peer())
            .filter(|_| enabled)
            .map(str::to_owned);
        if peer != guide.relationship.peer {
            guide.clear_relationship();
            if let Some(peer) = peer {
                let Some(token) = guide.relation_token() else {
                    return;
                };
                guide.relationship = Pane {
                    peer: Some(peer),
                    refresh_token: token,
                    ..Pane::default()
                };
            }
        }
        let pane = &guide.relationship;
        if pane.peer.is_some() && pane.state.is_none() && !pane.failed_read && !pane.uncertain {
            self.request_guide_relationship(ui, wire);
        }
        self.paint_guide_relationship();
    }
    pub(super) fn guide_relationship_action(
        &mut self,
        ui: &App,
        wire: &Wire,
        action: &Action,
    ) -> bool {
        if !matches!(
            action,
            Action::Relationship(..)
                | Action::ConfirmRelationship(..)
                | Action::RefreshRelationship(..)
        ) {
            return false;
        }
        let scope = self.guide_scope();
        let busy = self.relationship_busy_in_guide();
        let enabled = self.implemented(relationship::CHANGE);
        let Some(guide) = self
            .guide
            .as_mut()
            .filter(|guide| guide.worker.mapped() && scope.as_ref() == Some(&guide.scope))
        else {
            return true;
        };
        let pane = &guide.relationship;
        let Some(peer) = pane
            .peer
            .as_ref()
            .filter(|&peer| {
                guide
                    .profile_visit
                    .as_ref()
                    .and_then(|v| v.relationship_peer())
                    == Some(peer.as_str())
            })
            .cloned()
        else {
            return true;
        };
        if busy || pane.read.is_some() || pane.write.is_some() {
            return true;
        }
        if let Action::RefreshRelationship(token) = action {
            if *token == pane.refresh_token && pane.confirm.is_none() {
                self.request_guide_relationship(ui, wire);
            }
            return true;
        }
        if !enabled || pane.uncertain || pane.failed_read {
            return true;
        }
        let change = match *action {
            Action::Relationship(token) if pane.confirm.is_none() => {
                let Some(change) = pane.options.get(&token).copied() else {
                    return true;
                };
                if change.confirm() {
                    let Some(confirm) = guide.relation_token() else {
                        return true;
                    };
                    guide.relationship.confirm = Some((confirm, change));
                    self.paint_guide_relationship();
                    return true;
                }
                change
            }
            Action::ConfirmRelationship(token, accept) => {
                let Some((_, change)) = pane.confirm.filter(|(id, _)| *id == token) else {
                    return true;
                };
                if !accept {
                    guide.relationship.confirm = None;
                    guide.relationship_options();
                    self.paint_guide_relationship();
                    return true;
                }
                change
            }
            _ => return true,
        };
        if change != Change::Unblock
            && !guide
                .profile_visit
                .as_ref()
                .is_some_and(|visit| visit.verified_details())
        {
            return true;
        }
        if !pane
            .state
            .as_ref()
            .is_some_and(|state| state.options().contains(&change))
        {
            return true;
        }
        let account = guide.scope.account.clone();
        let reply = self
            .send(
                ui,
                wire,
                relationship::CHANGE,
                vec![json!(account), json!(peer), json!(change.key())],
                WRITE_REPLY,
            )
            .ok();
        self.invalidate_desktop_relationship(&peer);
        self.people_list_changed();
        if change == Change::Block {
            self.guide_note_block(&peer);
            self.close_pop_chat(&peer);
        }
        let guide = self.guide.as_mut().unwrap();
        guide.relationship.options.clear();
        guide.relationship.confirm = None;
        guide.relationship.confirmed = false;
        guide.relationship.write = reply.map(|id| (id, change));
        guide.relationship.uncertain = guide.relationship.write.is_none();
        self.paint_guide_relationship();
        true
    }
    pub(in crate::controller) fn guide_relationship_reply(
        &mut self,
        ui: &App,
        wire: &Wire,
        label: &str,
        id: &str,
        ok: bool,
        result: &Value,
    ) {
        let scope = self.guide_scope();
        let Some(guide) = self
            .guide
            .as_mut()
            .filter(|g| g.worker.mapped() && scope.as_ref() == Some(&g.scope))
        else {
            return;
        };
        let pane = &mut guide.relationship;
        let Some(peer) = pane.peer.clone() else {
            return;
        };
        if guide
            .profile_visit
            .as_ref()
            .and_then(|visit| visit.relationship_peer())
            != Some(peer.as_str())
        {
            return;
        }
        if label == READ_REPLY && pane.read.as_deref() == Some(id) {
            pane.read = None;
            if let Some(state) = ok
                .then(|| Relationship::from_value(result, &peer))
                .flatten()
            {
                let blocked = state.blocked;
                if !blocked {
                    guide.relationship_blocked.remove(&peer);
                }
                pane.state = Some(state);
                pane.failed_read = false;
                pane.uncertain = false;
                guide.relationship_options();
                if blocked {
                    self.guide_note_block(&peer);
                }
            } else {
                pane.failed_read = true;
            }
        } else if label == WRITE_REPLY
            && pane
                .write
                .as_ref()
                .is_some_and(|(request, _)| request == id)
        {
            pane.write = None;
            pane.confirmed =
                ok && result["success"] == true && result["xuid"].as_str() == Some(peer.as_str());
            pane.uncertain = !pane.confirmed;
            if pane.confirmed {
                pane.state = None;
                pane.failed_read = false;
                guide.next_refresh = Instant::now();
                self.social.poll_after = Some(Instant::now());
                self.request_guide_relationship(ui, wire);
            }
        } else {
            return;
        }
        self.paint_guide_relationship();
    }
}
