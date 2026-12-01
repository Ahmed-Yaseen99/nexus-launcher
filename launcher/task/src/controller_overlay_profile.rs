//! Read-only profile navigation on the existing mapped Guide. No separate
//! window or raw account identifiers in the view. Relationship actions live in the sibling module.
use super::{overlay_text, Action, App, Controller, Fields, Guide, PartyRecipient, Value, Wire};
use crate::{
    i18n::Lang,
    native_overlay::{Person, ProfilePane, OWN_PROFILE},
};
use serde_json::json;

pub(super) const PEOPLE: &str = "xbox-social-people";
pub(in crate::controller) const REPLY: &str = "native-overlay-profile";
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Details,
    History,
    Done,
}
pub(super) struct Visit {
    target: String,
    history_target: Option<String>,
    is_self: bool,
    retained_target: bool,
    listed_blocked: bool,
    phase: Phase,
    request: Option<String>,
    party_offer: Option<(i32, PartyRecipient)>,
}
impl Visit {
    pub(super) fn verified_details(&self) -> bool {
        self.history_target.as_deref() == Some(self.target.as_str())
    }
    pub(super) fn relationship_peer(&self) -> Option<&str> {
        (!self.is_self && self.target != "me" && (self.verified_details() || self.listed_blocked))
            .then_some(self.target.as_str())
    }
}
fn clean(value: &Value, max: usize) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .chars()
        .filter(|ch| !ch.is_control() || *ch == '\n')
        .take(max)
        .collect::<String>()
        .trim()
        .into()
}
fn score(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|n| *n <= u32::MAX.into())
}
fn load_message(lang: &Lang, phase: Phase) -> String {
    match phase {
        Phase::Details => lang.t("social.loading_xbox_profile_ffd580"),
        Phase::History => overlay_text(lang, "Loading Xbox games…", "Načítám hry z Xboxu…"),
        Phase::Done => String::new(),
    }
}
fn mark_failure(panel: &mut ProfilePane, phase: Phase, lang: &Lang) {
    panel.retry = true;
    match phase {
        Phase::Details => panel.status = overlay_text(
            lang,
            "Xbox could not load this profile. The player’s privacy settings may limit access.",
            "Profil Xboxu se nepodařilo načíst. Přístup může omezovat nastavení soukromí hráče.",
        ),
        Phase::History => {
            panel.history_status = overlay_text(
                lang,
                "Xbox could not load this player’s games.",
                "Hry tohoto hráče se nepodařilo načíst.",
            )
        }
        Phase::Done => (),
    }
}
impl Guide {
    pub(super) fn begin_profile(
        &mut self,
        target: String,
        person: Person,
        retained_target: bool,
        listed_blocked: bool,
        lang: &Lang,
    ) {
        self.profile_visit = Some(Visit {
            target,
            history_target: None,
            is_self: false,
            retained_target,
            listed_blocked,
            phase: Phase::Details,
            request: None,
            party_offer: None,
        });
        self.panel.profile = Some(ProfilePane {
            relationship: Default::default(),
            party: None,
            person,
            status: load_message(lang, Phase::Details),
            score: String::new(),
            about: String::new(),
            location: String::new(),
            history: Vec::new(),
            history_status: String::new(),
            retry: false,
        });
    }
    pub(super) fn close_profile(&mut self) {
        self.panel.profile = None;
        self.profile_visit = None;
        self.clear_relationship();
    }
    pub(super) fn revoke_removed_profile(&mut self) {
        if self
            .profile_visit
            .as_ref()
            .is_some_and(|visit| visit.retained_target)
        {
            return;
        }
        if self.panel.profile.as_ref().is_some_and(|pane| {
            pane.person.token != OWN_PROFILE && self.chat_peer(pane.person.token).is_none()
        }) {
            self.close_profile();
        }
    }
}
impl Controller {
    fn guide_profile_party_target(&self) -> Option<PartyRecipient> {
        let guide = self
            .guide
            .as_ref()
            .filter(|g| g.worker.mapped() && self.guide_scope().as_ref() == Some(&g.scope))?;
        if guide.panel.party.open {
            return None;
        }
        let pane = guide.panel.profile.as_ref()?;
        if pane.relationship.confirm_token > 0 {
            return None;
        }
        let visit = guide.profile_visit.as_ref()?;
        if visit.listed_blocked || !visit.verified_details() {
            return None;
        }
        let peer = visit.relationship_peer()?;
        let session = self.party_prepare_session(peer)?;
        let token = guide
            .panel
            .people
            .iter()
            .find(|person| {
                guide
                    .peers
                    .get(&person.token)
                    .is_some_and(|key| key == peer)
            })?
            .token;
        Some(PartyRecipient {
            session: session.into(),
            token,
            peer: peer.into(),
        })
    }

    pub(super) fn update_guide_profile_party(&mut self) {
        let target = self.guide_profile_party_target();
        let Some(guide) = self.guide.as_mut() else {
            return;
        };
        let (Some(visit), Some(pane)) =
            (guide.profile_visit.as_mut(), guide.panel.profile.as_mut())
        else {
            return;
        };
        if visit.party_offer.as_ref().map(|(_, choice)| choice) == target.as_ref() {
            return;
        }
        visit.party_offer = target.and_then(|target| {
            guide.next_profile_party = guide.next_profile_party.checked_add(1)?;
            Some((guide.next_profile_party, target))
        });
        pane.party = visit.party_offer.as_ref().map(|(token, _)| {
            (
                *token,
                self.lang.text_cs("Invite to Party", "Pozvat do Party"),
            )
        });
        guide.worker.show(guide.panel.clone());
    }

    pub(super) fn guide_profile_party_action(
        &mut self,
        ui: &App,
        wire: &Wire,
        action: &Action,
    ) -> bool {
        let Action::ProfileParty(token) = action else {
            return false;
        };
        let Some(target) = self.guide_profile_party_target() else {
            return true;
        };
        let guide = self.guide.as_mut().unwrap();
        if !guide
            .profile_visit
            .as_ref()
            .and_then(|visit| visit.party_offer.as_ref())
            .is_some_and(|(shown, choice)| shown == token && *choice == target)
        {
            return true;
        }
        guide.close_profile();
        guide.panel.party.open = true;
        guide.party_buttons.current.clear();
        self.stage_guide_party_recipient(target);
        self.request_party_reads(ui, wire);
        self.update_guide_party();
        true
    }

    pub(super) fn guide_profile_action(&mut self, action: &Action) -> bool {
        // Called only after advance's live scope/mapped check and repeated
        // immediately on admission, so queued input from an old Guide is inert.
        let scope = self.guide_scope();
        let Some(guide) = self
            .guide
            .as_mut()
            .filter(|g| g.worker.mapped() && scope.as_ref() == Some(&g.scope))
        else {
            return true;
        };
        match *action {
            Action::OpenProfile(token) | Action::DirectoryProfile(token) => {
                if !guide.panel.profile_available
                    || guide.panel.party.open
                    || guide.panel.profile.is_some()
                    || guide.panel.recipient.visit > 0
                    || guide.send_request.is_some()
                {
                    return true;
                }
                let from_directory = matches!(action, Action::DirectoryProfile(_));
                let (target, person, listed_blocked) = if from_directory {
                    let Some((peer, person, blocked)) = guide.directory_profile(token) else {
                        return true;
                    };
                    (peer, person, blocked)
                } else if token == OWN_PROFILE {
                    if guide.panel.inbox.open {
                        return true;
                    }
                    (
                        "me".into(),
                        Person {
                            token,
                            name: self
                                .snapshot
                                .child("auth")
                                .and_then(|auth| auth.text("gamertag"))
                                .filter(|name| !name.is_empty())
                                .unwrap_or(&guide.panel.own_profile_label)
                                .chars()
                                .take(80)
                                .collect(),
                            presence: String::new(),
                            online: false,
                        },
                        false,
                    )
                } else {
                    if (guide.panel.selected != token
                        || guide.panel.inbox.open
                        || guide.directory.list
                            != crate::controller::people_controller::List::Friends)
                        && guide
                            .panel
                            .chat
                            .as_ref()
                            .is_none_or(|chat| chat.token != token)
                    {
                        return true;
                    }
                    let Some(peer) = guide.chat_peer(token) else {
                        return true;
                    };
                    let Some(person) = guide.chat_person(token) else {
                        return true;
                    };
                    (peer.to_owned(), person.clone(), false)
                };
                guide.begin_profile(target, person, from_directory, listed_blocked, &self.lang);
            }
            Action::CloseProfile if guide.profile_visit.is_some() => guide.close_profile(),
            Action::RetryProfile => {
                let Some(visit) = guide
                    .profile_visit
                    .as_ref()
                    .filter(|visit| visit.request.is_none() && visit.phase != Phase::Done)
                else {
                    return true;
                };
                let Some(pane) = guide.panel.profile.as_mut().filter(|pane| pane.retry) else {
                    return true;
                };
                pane.retry = false;
                let status = load_message(&self.lang, visit.phase);
                if visit.phase == Phase::Details {
                    pane.status = status;
                } else {
                    pane.history_status = status;
                }
            }
            _ => return guide.profile_visit.is_some(),
        }
        guide.worker.show(guide.panel.clone());
        true
    }

    pub(super) fn advance_guide_profile(&mut self, ui: &App, wire: &Wire) {
        let scope = self.guide_scope();
        let Some(guide) = self
            .guide
            .as_ref()
            .filter(|g| g.worker.mapped() && scope.as_ref() == Some(&g.scope))
        else {
            return;
        };
        let Some(visit) = guide
            .profile_visit
            .as_ref()
            .filter(|v| v.request.is_none() && v.phase != Phase::Done)
        else {
            return;
        };
        if guide.panel.profile.as_ref().is_none_or(|pane| pane.retry)
            || self.pending_labels.values().any(|label| label == REPLY)
        {
            return;
        }
        let phase = visit.phase;
        let (operation, peer) = match phase {
            Phase::Details => ("profile", &visit.target),
            Phase::History => {
                let Some(peer) = visit.history_target.as_ref() else {
                    return;
                };
                ("games", peer)
            }
            Phase::Done => return,
        };
        let request = self
            .send(ui, wire, PEOPLE, vec![json!(operation), json!(peer)], REPLY)
            .ok();
        let guide = self.guide.as_mut().unwrap();
        if request.is_none() {
            mark_failure(guide.panel.profile.as_mut().unwrap(), phase, &self.lang);
        }
        guide.profile_visit.as_mut().unwrap().request = request;
        guide.worker.show(guide.panel.clone());
    }

    pub(in crate::controller) fn guide_profile_reply(
        &mut self,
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
        let Some(visit) = guide
            .profile_visit
            .as_mut()
            .filter(|v| v.request.as_deref() == Some(id))
        else {
            return;
        };
        let Some(pane) = guide.panel.profile.as_mut() else {
            return;
        };
        visit.request = None;
        let lang = &self.lang;
        match visit.phase {
            Phase::Details => {
                let name = clean(&result["gamertag"], 80);
                let xuid = result["xuid"].as_str().filter(|xuid| {
                    crate::core_social::xuid(xuid)
                        && (*xuid == visit.target
                            || (visit.target == "me" && result["isSelf"] == true))
                });
                if let Some(xuid) = xuid.filter(|_| ok && !name.is_empty()) {
                    pane.person.name = name;
                    pane.status.clear();
                    pane.score = score(&result["gamerscore"])
                        .map_or_else(String::new, |total| format!("{total} Gamerscore"));
                    pane.about = clean(&result["bio"], 700);
                    pane.location = clean(&result["location"], 96);
                    visit.history_target = Some(xuid.into());
                    visit.is_self = result["isSelf"] == true;
                    visit.phase = Phase::History;
                    pane.history_status = load_message(lang, Phase::History);
                } else {
                    mark_failure(pane, Phase::Details, lang);
                }
            }
            Phase::History => {
                if let Some(rows) = result["items"].as_array().filter(|_| {
                    ok && result
                        .get("xuid")
                        .is_none_or(|value| value.as_str() == visit.history_target.as_deref())
                }) {
                    pane.history = rows
                        .iter()
                        .take(32)
                        .filter_map(|row| {
                            let name = clean(&row["name"], 112);
                            if name.is_empty() {
                                return None;
                            }
                            let current = score(&row["currentGamerscore"]);
                            let total = score(&row["totalGamerscore"]);
                            Some(match (current, total) {
                                (Some(current), Some(total)) if total >= current => {
                                    format!("{name} · {current}/{total} G")
                                }
                                (Some(current), _) => format!("{name} · {current} G"),
                                _ => name,
                            })
                        })
                        .collect();
                    pane.history_status = if rows.len() > 32 || result["truncated"] == true {
                        overlay_text(
                            lang,
                            "Showing a partial Xbox game history.",
                            "Zobrazuji část herní historie Xboxu.",
                        )
                    } else if pane.history.is_empty() {
                        overlay_text(
                            lang,
                            "No Xbox games were returned.",
                            "Xbox nevrátil žádné hry.",
                        )
                    } else {
                        String::new()
                    };
                    visit.phase = Phase::Done;
                } else {
                    mark_failure(pane, Phase::History, lang);
                }
            }
            Phase::Done => return,
        }
        guide.worker.show(guide.panel.clone());
    }
}
