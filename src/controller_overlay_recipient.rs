//! Shared, opt-in gamertag lookup for People profiles and new conversations.
//! A selected row never submits a write channel.
use super::{
    clean, overlay_text, Action, App, Controller, Guide, PartyRecipient, Person, Value, Wire,
};
use crate::{i18n::Lang, native_overlay::RecipientPanel};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

pub(super) const SEARCH: &str = "xbox-social-people";
pub(in crate::controller) const REPLY: &str = "native-overlay-chat-recipient";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Destination {
    #[default]
    Conversation,
    Profile,
    Party,
}
#[derive(Default)]
pub(super) struct Recipients {
    visit: i32,
    destination: Destination,
    query: String,
    remote: bool,
    request: Option<String>,
    party_session: String,
    party_options: HashSet<String>,
    rows: HashMap<i32, String>,
    // Keep one exact, non-retargetable recipient while its chat remains open.
    pub(super) chosen: Option<(Person, String)>,
}
impl Recipients {
    pub(super) fn filtering_friends(&self) -> bool {
        self.visit > 0 && !self.remote
    }
}
fn trimmed(query: &str) -> Option<String> {
    (query.chars().count() <= 64 && !query.chars().any(char::is_control))
        .then(|| query.trim().to_owned())
}
impl Guide {
    pub(super) fn clear_recipient_picker(&mut self) {
        self.panel.recipient.visit = 0;
        self.panel.recipient.profile_picker = false;
        self.panel.recipient.party_picker = false;
        self.panel.recipient.people.clear();
        self.panel.recipient.status.clear();
        self.panel.recipient.busy = false;
        self.recipients = Recipients::default();
    }
    pub(super) fn open_party_recipient(
        &mut self,
        session: &str,
        options: HashSet<String>,
        lang: &Lang,
    ) {
        if self.recipients.visit != 0 {
            return;
        }
        let Some(next) = self.next_token.checked_add(1) else {
            return;
        };
        self.next_token = next;
        self.recipients = Recipients {
            visit: next,
            destination: Destination::Party,
            party_session: session.into(),
            party_options: options,
            ..Default::default()
        };
        self.panel.recipient.visit = next;
        self.panel.recipient.party_picker = true;
        self.replace_recipient_friends(lang);
        self.worker.show(self.panel.clone());
    }
    #[cfg(test)]
    pub(super) fn test_filter_party(&mut self, query: &str, lang: &Lang) {
        self.recipients.query = query.into();
        self.replace_recipient_friends(lang);
    }
    pub(super) fn replace_recipient_friends(&mut self, lang: &Lang) {
        if self.recipients.visit == 0 || self.recipients.remote {
            return;
        }
        let Some(query) = trimmed(&self.recipients.query) else {
            self.recipients.rows.clear();
            self.panel.recipient.people.clear();
            self.panel.recipient.status =
                overlay_text(lang, "Use up to 64 characters.", "Použij nejvýše 64 znaků.");
            return;
        };
        let query = query.to_lowercase();
        let mut rows = HashMap::new();
        let mut people = Vec::new();
        let party = self.recipients.destination == Destination::Party;
        let mut more = false;
        // The Party filter sees the whole bounded friends roster. Only a
        // limited page of matching names and ephemeral tokens reaches Slint.
        let source = if party && !self.all_friends.is_empty() {
            &self.all_friends
        } else {
            &self.panel.people
        };
        for friend in source
            .iter()
            .filter(|person| person.name.to_lowercase().contains(&query))
        {
            let Some(peer) = self.peers.get(&friend.token) else {
                continue;
            };
            if party && !self.recipients.party_options.contains(peer) {
                continue;
            }
            if people.len() >= 60 {
                more = true;
                break;
            }
            let Some(next) = self.next_token.checked_add(1) else {
                break;
            };
            self.next_token = next;
            rows.insert(next, peer.clone());
            people.push(Person {
                token: next,
                ..friend.clone()
            });
        }
        self.recipients.rows = rows;
        self.panel.recipient.people = people;
        self.panel.recipient.status = if self.panel.recipient.people.is_empty() {
            overlay_text(lang, "No matching friends.", "Žádní odpovídající přátelé.")
        } else if more {
            overlay_text(
                lang,
                "Type a name to narrow the list.",
                "Zadej jméno pro zúžení seznamu.",
            )
        } else {
            String::new()
        };
    }
    fn recipient_error(&mut self, lang: &Lang) {
        self.panel.recipient.busy = false;
        self.panel.recipient.status = overlay_text(
            lang,
            "Xbox search could not be completed. Try again.",
            "Hledání na Xboxu se nepodařilo dokončit. Zkus to znovu.",
        );
    }
}
impl Controller {
    pub(super) fn guide_recipient_action(
        &mut self,
        ui: &App,
        wire: &Wire,
        action: &Action,
    ) -> bool {
        let scope = self.guide_scope();
        let Some(guide) = self
            .guide
            .as_mut()
            .filter(|g| g.worker.mapped() && scope.as_ref() == Some(&g.scope))
        else {
            return true;
        };
        let lang = &self.lang;
        let visit = guide.recipients.visit;
        match action {
            Action::NewChat | Action::FindPlayer
                if visit == 0
                    && guide.panel.chat.is_none()
                    && !guide.panel.party.open
                    && match action {
                        Action::NewChat => guide.panel.inbox.open && guide.panel.chat_available,
                        _ => {
                            guide.showing_directory()
                                && guide.panel.profile_available
                                && guide.panel.recipient.search_available
                        }
                    } =>
            {
                let Some(next) = guide.next_token.checked_add(1) else {
                    return true;
                };
                guide.next_token = next;
                let profile = matches!(action, Action::FindPlayer);
                guide.recipients = Recipients {
                    visit: next,
                    destination: if profile {
                        Destination::Profile
                    } else {
                        Destination::Conversation
                    },
                    ..Recipients::default()
                };
                guide.panel.recipient.visit = next;
                guide.panel.recipient.profile_picker = profile;
                guide.replace_recipient_friends(lang);
                if guide.panel.recipient.people.is_empty() {
                    guide.next_refresh = Instant::now();
                    guide.panel.recipient.status =
                        overlay_text(lang, "Loading Xbox friends…", "Načítám přátele z Xboxu…");
                }
            }
            Action::CancelNewChat(id) if *id == visit && visit > 0 => {
                guide.clear_recipient_picker()
            }
            Action::EditRecipient(id, text) if *id == visit && visit > 0 => {
                let query = trimmed(text).unwrap_or_else(|| text.clone());
                if query == guide.recipients.query {
                    return true;
                }
                guide.recipients.query = query;
                guide.recipients.remote = false;
                guide.recipients.request = None;
                guide.panel.recipient.busy = false;
                guide.replace_recipient_friends(lang);
            }
            Action::SearchRecipient(id, text)
                if *id == visit
                    && visit > 0
                    && guide.recipients.destination != Destination::Party
                    && guide.panel.recipient.search_available =>
            {
                let Some(query) = trimmed(text).filter(|query| query.chars().count() >= 2) else {
                    guide.panel.recipient.status = overlay_text(
                        lang,
                        "Enter 2 to 64 characters to search Xbox.",
                        "Pro hledání na Xboxu zadej 2 až 64 znaků.",
                    );
                    guide.worker.show(guide.panel.clone());
                    return true;
                };
                if self.pending_labels.values().any(|label| label == REPLY) {
                    guide.panel.recipient.status = overlay_text(
                        lang,
                        "Wait for the previous search, then try again.",
                        "Počkej na předchozí hledání a zkus to znovu.",
                    );
                    guide.worker.show(guide.panel.clone());
                    return true;
                }
                guide.recipients.query = query.clone();
                guide.recipients.remote = true;
                guide.recipients.rows.clear();
                guide.panel.recipient.people.clear();
                guide.panel.recipient.busy = true;
                guide.panel.recipient.status =
                    overlay_text(lang, "Searching Xbox…", "Hledám na Xboxu…");
                let request = self
                    .send(ui, wire, SEARCH, vec![json!("search"), json!(query)], REPLY)
                    .ok();
                let guide = self.guide.as_mut().unwrap();
                if request.is_none() {
                    guide.recipient_error(&self.lang);
                }
                guide.recipients.request = request;
                guide.worker.show(guide.panel.clone());
                return true;
            }
            Action::ChooseRecipient(id, token) if *id == visit && visit > 0 => {
                let Some(peer) = guide.recipients.rows.get(token).cloned() else {
                    return true;
                };
                let Some(person) = guide
                    .panel
                    .recipient
                    .people
                    .iter()
                    .find(|person| person.token == *token)
                    .cloned()
                else {
                    return true;
                };
                let destination = guide.recipients.destination;
                if destination == Destination::Party {
                    let session = guide.recipients.party_session.clone();
                    let target = guide
                        .party_friends()
                        .iter()
                        .find(|p| guide.peers.get(&p.token) == Some(&peer))
                        .map(|p| p.token);
                    if !guide.panel.party.open || !guide.recipients.party_options.contains(&peer) {
                        return true;
                    }
                    guide.clear_recipient_picker();
                    if let Some(token) = target
                        .filter(|_| self.party_prepare_session(&peer) == Some(session.as_str()))
                    {
                        self.stage_guide_party_recipient(PartyRecipient {
                            session,
                            token,
                            peer,
                        });
                    }
                    self.update_guide_party();
                    if let Some(guide) = self.guide.as_ref() {
                        guide.worker.show(guide.panel.clone());
                    }
                    return true;
                }
                guide.clear_recipient_picker();
                if destination == Destination::Profile {
                    guide.begin_profile(peer, person, true, false, lang);
                } else {
                    guide.begin_chat(person.clone(), lang);
                    guide.recipients.chosen = Some((person, peer));
                }
            }
            Action::NewChat
            | Action::FindPlayer
            | Action::CancelNewChat(_)
            | Action::EditRecipient(..)
            | Action::SearchRecipient(..)
            | Action::ChooseRecipient(..) => return true,
            _ => return visit > 0,
        }
        guide.worker.show(guide.panel.clone());
        true
    }
    pub(in crate::controller) fn guide_recipient_reply(
        &mut self,
        id: &str,
        ok: bool,
        result: &Value,
    ) {
        let scope = self.guide_scope();
        let Some(guide) = self.guide.as_mut().filter(|g| {
            g.worker.mapped()
                && scope.as_ref() == Some(&g.scope)
                && g.recipients.visit > 0
                && g.recipients.remote
                && g.recipients.request.as_deref() == Some(id)
        }) else {
            return;
        };
        guide.recipients.request = None;
        if let Some(rows) = result["items"]
            .as_array()
            .filter(|rows| ok && rows.len() <= 100)
        {
            let projected = super::people_with_limit(rows, &HashMap::new(), &mut guide.next_token, 40);
            guide.recipients.rows = projected.peers;
            guide.panel.recipient.people = projected.people;
            guide.panel.recipient.busy = false;
            guide.panel.recipient.status = if guide.panel.recipient.people.is_empty() {
                overlay_text(
                    &self.lang,
                    "No Xbox players found.",
                    "Nebyli nalezeni žádní hráči Xboxu.",
                )
            } else if result["truncated"] == true || rows.len() > 40 {
                overlay_text(
                    &self.lang,
                    "Showing part of the Xbox results.",
                    "Zobrazuji část výsledků Xboxu.",
                )
            } else {
                String::new()
            };
        } else {
            guide.recipient_error(&self.lang);
        }
        guide.worker.show(guide.panel.clone());
    }
}
pub(super) fn labels(lang: &Lang, search_available: bool) -> RecipientPanel {
    RecipientPanel {
        search_available,
        title: lang.t("social.new_chat_db1838"),
        profile_title: lang.t("social.find_an_xbox_player_1a269c"),
        party_title: overlay_text(lang, "Choose Party recipient", "Vyber příjemce do Party"),
        back: overlay_text(lang, "Back", "Zpět"),
        placeholder: lang.t("social.search_gamertags_f72069"),
        search: lang.t("social.search_xbox_b4c198"),
        ..RecipientPanel::default()
    }
}
