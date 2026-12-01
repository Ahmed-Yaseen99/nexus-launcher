//! Alternate People views for the owned Guide, using the desktop list contract.
//! Only displayed, current row tokens can open the exact corresponding profile.
use super::{clean, overlay_text, Action, App, Controller, Guide, Person, Value, Wire};
use crate::{controller::people_controller::List, i18n::Lang, native_overlay::DirectoryPanel};
use serde_json::json;
use std::collections::{HashMap, HashSet};

pub(super) const METHOD: &str = "xbox-social-people";
pub(in crate::controller) const REPLY: &str = "native-overlay-people-list";

#[derive(Default)]
pub(super) struct Directory {
    pub(super) list: List,
    request: Option<String>,
    needs_read: bool,
    rows: HashMap<i32, String>,
}

impl Guide {
    pub(super) fn showing_directory(&self) -> bool {
        self.panel.directory.available
            && !self.panel.inbox.open
            && self.panel.chat.is_none()
            && self.panel.profile.is_none()
            && !self.panel.party.open
            && self.panel.recipient.visit == 0
    }
    pub(super) fn directory_profile(&self, token: i32) -> Option<(String, Person, bool)> {
        if !self.showing_directory()
            || self.directory.list == List::Friends
            || self.directory.needs_read
            || self.directory.request.is_some()
        {
            return None;
        }
        let peer = self.directory.rows.get(&token)?.clone();
        let person = self
            .panel
            .directory
            .people
            .iter()
            .find(|row| row.token == token)?
            .clone();
        Some((peer, person, self.directory.list == List::Blocked))
    }
    fn reset_directory_read(&mut self, lang: &Lang) {
        self.directory.request = None;
        self.directory.needs_read = self.directory.list != List::Friends;
        self.directory.rows.clear();
        self.panel.directory.people.clear();
        self.panel.directory.refresh = false;
        self.panel.directory.status = if self.directory.needs_read {
            overlay_text(lang, "Loading Xbox people…", "Načítám hráče z Xboxu…")
        } else {
            String::new()
        };
    }
    pub(super) fn clear_directory(&mut self, lang: &Lang) {
        self.directory.list = List::Friends;
        self.panel.directory.index = 0;
        self.reset_directory_read(lang);
    }
    fn directory_failed(&mut self, lang: &Lang) {
        self.panel.directory.status = overlay_text(
            lang,
            "Xbox could not load this list.",
            "Xbox tento seznam nemohl načíst.",
        );
        self.panel.directory.refresh = true;
    }
    fn directory_result(&mut self, lang: &Lang, rows: &[Value], partial: bool) {
        let mut seen = HashSet::new();
        let mut people = Vec::new();
        for row in rows.iter().take(40) {
            let Some(peer) = row["xuid"]
                .as_str()
                .filter(|peer| crate::core_social::xuid(peer) && seen.insert(*peer))
            else {
                continue;
            };
            let name = clean(row["gamertag"].as_str().unwrap_or_default(), 64);
            if name.is_empty() {
                continue;
            }
            let Some(token) = self.next_token.checked_add(1) else {
                break;
            };
            self.next_token = token;
            let blocked = self.directory.list == List::Blocked;
            if blocked {
                self.relationship_blocked.insert(peer.to_owned());
            }
            let detail = if blocked {
                overlay_text(lang, "Blocked", "Zablokováno")
            } else {
                clean(
                    row["reason"]
                        .as_str()
                        .filter(|v| !v.is_empty())
                        .or_else(|| row["presence"].as_str())
                        .unwrap_or_default(),
                    120,
                )
            };
            self.directory.rows.insert(token, peer.to_owned());
            people.push(Person {
                token,
                name,
                presence: detail,
                online: !blocked && row["online"] == true,
            });
        }
        self.panel.directory.people = people;
        self.panel.directory.refresh = true;
        self.panel.directory.status = if partial || rows.len() > 40 {
            overlay_text(
                lang,
                "Xbox reports that this list is incomplete.",
                "Xbox hlásí, že seznam není úplný.",
            )
        } else if self.panel.directory.people.is_empty() {
            overlay_text(lang, "No players to display.", "Žádní hráči k zobrazení.")
        } else {
            String::new()
        };
    }
}

impl Controller {
    pub(in crate::controller) fn guide_directory_changed(&mut self) {
        let Some(guide) = self
            .guide
            .as_mut()
            .filter(|guide| guide.worker.mapped() && guide.directory.list != List::Friends)
        else {
            return;
        };
        guide.reset_directory_read(&self.lang);
        guide.worker.show(guide.panel.clone());
    }
    pub(super) fn guide_directory_action(&mut self, action: &Action) -> bool {
        if !matches!(
            action,
            Action::ChooseDirectory(_) | Action::RefreshDirectory
        ) {
            return false;
        }
        let scope = self.guide_scope();
        let Some(guide) = self.guide.as_mut().filter(|guide| {
            guide.worker.mapped()
                && scope.as_ref() == Some(&guide.scope)
                && guide.showing_directory()
        }) else {
            return true;
        };
        match *action {
            Action::ChooseDirectory(index) => {
                let Some(&list) = usize::try_from(index).ok().and_then(|i| List::ALL.get(i)) else {
                    return true;
                };
                if guide.directory.list == list {
                    return true;
                }
                guide.directory.list = list;
                guide.panel.directory.index = index;
            }
            Action::RefreshDirectory
                if guide.panel.directory.refresh && guide.directory.list != List::Friends =>
            {
                ()
            }
            _ => return true,
        }
        guide.reset_directory_read(&self.lang);
        guide.worker.show(guide.panel.clone());
        true
    }
    pub(super) fn advance_guide_directory(&mut self, ui: &App, wire: &Wire) -> bool {
        let Some(guide) = self.guide.as_ref().filter(|guide| {
            guide.worker.mapped()
                && guide.showing_directory()
                && guide.directory.list != List::Friends
        }) else {
            return false;
        };
        if !guide.directory.needs_read || self.pending_labels.values().any(|label| label == REPLY) {
            return true;
        }
        let request = self
            .send(
                ui,
                wire,
                METHOD,
                vec![json!(guide.directory.list.key()), Value::Null],
                REPLY,
            )
            .ok();
        let guide = self.guide.as_mut().unwrap();
        guide.directory.needs_read = false;
        guide.directory.request = request;
        if guide.directory.request.is_none() {
            guide.directory_failed(&self.lang);
            guide.worker.show(guide.panel.clone());
        }
        true
    }
    pub(in crate::controller) fn guide_directory_reply(
        &mut self,
        id: &str,
        ok: bool,
        result: &Value,
    ) {
        let scope = self.guide_scope();
        let Some(guide) = self.guide.as_mut().filter(|g| {
            g.worker.mapped()
                && scope.as_ref() == Some(&g.scope)
                && g.directory.request.as_deref() == Some(id)
        }) else {
            return;
        };
        guide.directory.request = None;
        if !guide.showing_directory() {
            guide.reset_directory_read(&self.lang);
            return;
        }
        if let Some(rows) = result["items"]
            .as_array()
            .filter(|rows| ok && rows.len() <= 100)
        {
            guide.directory_result(&self.lang, rows, result["truncated"] == true);
        } else {
            guide.directory_failed(&self.lang);
        }
        guide.worker.show(guide.panel.clone());
    }
}

pub(super) fn labels(lang: &Lang, available: bool) -> DirectoryPanel {
    DirectoryPanel {
        available,
        labels: List::ALL.into_iter().map(|list| list.label(lang)).collect(),
        refresh_label: overlay_text(lang, "Refresh", "Obnovit"),
        ..DirectoryPanel::default()
    }
}
