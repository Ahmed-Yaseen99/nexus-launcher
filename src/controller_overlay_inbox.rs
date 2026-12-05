//! Read-only inbox owned by the currently mapped game Guide. Only a unique
//! supported 1:1 row with a current local token can open a conversation.
use super::{clean, overlay_text, App, Controller, Guide, Person, Value, Wire};
use crate::{i18n::Lang, native_overlay::InboxRow};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

pub(super) const READ: &str = "xbox-social-inbox";
pub(in crate::controller) const REPLY: &str = "native-overlay-inbox";

#[derive(Default)]
pub(super) struct Inbox {
    request: Option<String>,
    due: Option<Instant>,
    recipients: HashMap<i32, Target>,
}
struct Target {
    conversation: String,
    peer: String,
    person: Person,
}
impl Inbox {
    pub(super) fn peer(&self, token: i32) -> Option<&str> {
        self.recipients
            .get(&token)
            .map(|target| target.peer.as_str())
    }
    pub(super) fn person(&self, token: i32) -> Option<&Person> {
        self.recipients.get(&token).map(|target| &target.person)
    }
    fn clear(&mut self) {
        self.request = None;
        self.due = None;
        self.recipients.clear();
    }
}
fn peer(row: &Value) -> Option<&str> {
    if row["type"] != "OneToOne" {
        return None;
    }
    let peers = row["participants"].as_array()?;
    if peers.len() != 1 {
        return None;
    }
    peers[0].as_str().filter(|id| crate::core_social::xuid(id))
}
fn conversation(row: &Value) -> Option<&str> {
    row["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control))
}
impl Guide {
    pub(super) fn hide_inbox(&mut self) {
        self.panel.inbox.open = false;
        self.panel.inbox.rows.clear();
        self.panel.inbox.status.clear();
        self.panel.inbox.retry = false;
        self.inbox.clear();
    }
    pub(super) fn show_inbox(&mut self, lang: &Lang) {
        self.panel.inbox.open = true;
        self.panel.inbox.status = overlay_text(
            lang,
            "Loading Xbox conversations…",
            "Načítám konverzace z Xboxu…",
        );
        self.inbox.due = Some(Instant::now());
    }
    pub(super) fn retry_inbox(&mut self, lang: &Lang) {
        if self.panel.inbox.retry && self.inbox.request.is_none() {
            self.panel.inbox.retry = false;
            self.show_inbox(lang);
        }
    }
    pub(super) fn chat_peer(&self, token: i32) -> Option<&str> {
        self.inbox
            .peer(token)
            .or_else(|| {
                self.recipients
                    .chosen
                    .as_ref()
                    .filter(|(person, _)| person.token == token)
                    .map(|(_, peer)| peer.as_str())
            })
            .or_else(|| self.peers.get(&token).map(String::as_str))
    }
    pub(super) fn chat_person(&self, token: i32) -> Option<&Person> {
        self.inbox
            .person(token)
            .or_else(|| {
                self.recipients
                    .chosen
                    .as_ref()
                    .filter(|(person, _)| person.token == token)
                    .map(|(person, _)| person)
            })
            .or_else(|| self.panel.people.iter().find(|p| p.token == token))
    }
    fn inbox_failed(&mut self, lang: &Lang) {
        self.panel.inbox.rows.clear();
        self.inbox.recipients.clear();
        self.panel.inbox.status = overlay_text(
            lang,
            "Xbox conversations could not be loaded.",
            "Konverzace z Xboxu se nepodařilo načíst.",
        );
        self.panel.inbox.retry = true;
        self.inbox.due = None;
    }
    fn inbox_rows(&mut self, lang: &Lang, rows: &[Value]) {
        let mut conversation_counts = HashMap::new();
        let mut peer_counts = HashMap::new();
        // The endpoint opens by XUID, not by conversation ID; two separate
        // rows claiming the same recipient would be ambiguous.
        for row in rows {
            if let Some(id) = conversation(row) {
                *conversation_counts.entry(id).or_insert(0usize) += 1;
            }
            if let Some(id) = peer(row) {
                *peer_counts.entry(id).or_insert(0usize) += 1;
            }
        }
        let old = std::mem::take(&mut self.inbox.recipients);
        let mut recipients = HashMap::new();
        let mut out = Vec::new();
        for row in rows.iter().take(40) {
            let Some(conversation) = conversation(row) else {
                continue;
            };
            let recipient = peer(row).filter(|id| {
                peer_counts.get(id) == Some(&1) && conversation_counts.get(conversation) == Some(&1)
            });
            let friend = recipient.and_then(|id| {
                self.panel
                    .people
                    .iter()
                    .find(|person| self.peers.get(&person.token).is_some_and(|peer| peer == id))
            });
            let name = friend.map(|p| p.name.clone()).unwrap_or_else(|| {
                let name = clean(row["gamertag"].as_str().unwrap_or_default(), 64);
                if name.is_empty() {
                    lang.t("notifications.player")
                } else {
                    name
                }
            });
            let token = recipient
                .and_then(|id| {
                    old.iter()
                        .find(|(_, target)| {
                            target.conversation == conversation && target.peer == id
                        })
                        .map(|(token, _)| *token)
                        .or_else(|| {
                            self.next_token = self.next_token.checked_add(1)?;
                            Some(self.next_token)
                        })
                })
                .unwrap_or_default();
            let preview = if token == 0 {
                overlay_text(
                    lang,
                    "This conversation cannot be opened in Guide.",
                    "Tuto konverzaci nelze otevřít v Guide.",
                )
            } else if row["lastMessage"]["hidden"] == true {
                lang.t("ui.message_hidden_or_unsupported_d199cb4")
            } else {
                let preview = clean(row["lastMessage"]["text"].as_str().unwrap_or_default(), 120);
                if preview.is_empty() {
                    lang.t("social.no_message_preview")
                } else {
                    preview
                }
            };
            if let Some(peer) = recipient.filter(|_| token > 0) {
                recipients.insert(
                    token,
                    Target {
                        conversation: conversation.into(),
                        peer: peer.into(),
                        person: Person {
                            token,
                            name: name.clone(),
                            presence: friend.map(|p| p.presence.clone()).unwrap_or_default(),
                            online: friend.is_some_and(|p| p.online),
                        },
                    },
                );
            }
            out.push(InboxRow {
                token,
                name,
                preview,
                unread: row["unread"] == true,
            });
        }
        self.inbox.recipients = recipients;
        self.panel.inbox.rows = out;
        self.panel.inbox.retry = false;
        self.panel.inbox.status = if self.panel.inbox.rows.is_empty() {
            lang.t("social.no_conversations_in_your_primary_inbox_7a7411")
        } else if rows.len() > 40 {
            overlay_text(
                lang,
                "Showing the first 40 conversations.",
                "Zobrazuji prvních 40 konverzací.",
            )
        } else {
            String::new()
        };
    }
    fn inbox_visible(&self) -> bool {
        self.panel.inbox.open
            && self.panel.recipient.visit == 0
            && !self.panel.party.open
            && self.panel.profile.is_none()
            && self.panel.chat.is_none()
    }
}
impl Controller {
    pub(super) fn advance_guide_inbox(&mut self, ui: &App, wire: &Wire) -> bool {
        let Some(guide) = self
            .guide
            .as_ref()
            .filter(|guide| guide.worker.mapped() && guide.inbox_visible())
        else {
            return false;
        };
        let now = Instant::now();
        if guide.inbox.request.is_some()
            || guide.inbox.due.is_none_or(|due| now < due)
            || self.pending.values().any(|method| method == READ)
        {
            return true;
        }
        let request = self.send(ui, wire, READ, Vec::new(), REPLY).ok();
        let guide = self.guide.as_mut().unwrap();
        guide.inbox.due = Some(now + Duration::from_secs(20));
        if request.is_none() {
            guide.inbox_failed(&self.lang);
        }
        guide.inbox.request = request;
        guide.worker.show(guide.panel.clone());
        true
    }
    pub(in crate::controller) fn guide_inbox_reply(&mut self, id: &str, ok: bool, result: &Value) {
        let scope = self.guide_scope();
        let Some(guide) = self.guide.as_mut().filter(|g| {
            g.worker.mapped()
                && scope.as_ref() == Some(&g.scope)
                && g.inbox.request.as_deref() == Some(id)
        }) else {
            return;
        };
        guide.inbox.request = None;
        if !guide.inbox_visible() {
            if guide.panel.inbox.open {
                guide.inbox.due = Some(Instant::now());
            }
            return;
        }
        if let Some(rows) = result.as_array().filter(|rows| ok && rows.len() <= 100) {
            guide.inbox_rows(&self.lang, rows);
        } else {
            guide.inbox_failed(&self.lang);
        }
        guide.worker.show(guide.panel.clone());
    }
}
