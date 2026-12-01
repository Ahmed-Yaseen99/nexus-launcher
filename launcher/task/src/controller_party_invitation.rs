//! Desktop Party recipient chooser. It never owns media or sends on selection.
use super::{App, Controller, PickerState, Value, Wire};
use crate::domain::json::Fields;
use slint::ComponentHandle;

const FRIENDS: &str = "xbox-social-friends";
pub(super) const REPLY: &str = "party-recipient-friends";
const PICKER: &str = "party-recipient";

struct Choice {
    token: String,
    name: String,
    peer: String,
}
pub(super) struct Draft {
    owner: String,
    before: u64,
    peer: String,
    connect: Option<(String, bool)>,
}
#[derive(PartialEq, Eq, Debug)]
pub(super) enum Progress {
    Forget,
    Wait,
    Ready,
}
impl Draft {
    pub(super) fn new(owner: String, before: u64, peer: &str) -> Self {
        Self {
            owner,
            before,
            peer: peer.into(),
            connect: None,
        }
    }

    pub(super) fn peer(&self) -> &str {
        &self.peer
    }

    pub(super) fn command(slot: &mut Option<Self>, method: &str, request: &str) {
        use crate::core_party::{ACCEPT, CONNECT, LEAVE, LEAVE_EXISTING, START};
        if matches!(method, LEAVE | LEAVE_EXISTING | ACCEPT) {
            *slot = None;
        }
        if let Some(draft) = slot
            .as_mut()
            .filter(|draft| matches!(method, START | CONNECT) && draft.connect.is_none())
        {
            draft.connect = Some((request.into(), false));
        }
    }

    pub(super) fn reply(slot: &mut Option<Self>, request: &str, ok: bool) {
        if let Some((_, ack)) = slot
            .as_mut()
            .and_then(|draft| draft.connect.as_mut())
            .filter(|(id, _)| id == request)
        {
            if ok {
                *ack = true;
            } else {
                *slot = None;
            }
        }
    }

    pub(super) fn progress(
        &self,
        owner: &str,
        generation: u64,
        phase: &str,
        exiting: bool,
    ) -> Progress {
        if owner != self.owner || exiting {
            return Progress::Forget;
        }
        if generation == self.before && matches!(phase, "idle" | "error") {
            return Progress::Wait;
        }
        // Core increments exactly once when it admits a Start or Connect.
        if self.before.checked_add(1) != Some(generation) {
            return Progress::Forget;
        }
        match (self.connect.as_ref(), phase) {
            (Some((_, true)), "connected") => Progress::Ready,
            (Some(_), "connecting" | "connected") => Progress::Wait,
            _ => Progress::Forget,
        }
    }
}
#[derive(Default)]
pub(super) struct Recipients {
    scope: Option<(String, String)>,
    request: Option<String>,
    read: bool,
    failed: bool,
    next: u64,
    choices: Vec<Choice>,
    selected: String,
    suggested_peer: Option<String>,
    suggestion_unverified: bool,
    draft: Option<Draft>,
}

pub(crate) struct RecipientView {
    pub options: Vec<(String, String)>,
    pub selected: String,
    pub label: String,
    pub status: String,
    pub can_choose: bool,
    pub can_send: bool,
}

impl Controller {
    fn draft_context(&self) -> Option<(String, u64, &str, bool)> {
        if !self.social_open || self.social.tab != "party" || !self.implemented(FRIENDS) {
            return None;
        }
        let voice = self.party_voice()?;
        Some((
            Self::home_history_owner(&self.snapshot)?,
            voice.text("session")?.parse().ok()?,
            voice.text("phase")?,
            voice.bool_or("retryLeave", false) || self.party_leave_pending(),
        ))
    }

    pub(crate) fn party_recipient_waits_for_connection(&self) -> bool {
        self.party_recipients.draft.is_some()
    }

    pub(super) fn party_recipient_action(&mut self, method: &str, request: String) {
        Draft::command(&mut self.party_recipients.draft, method, &request);
    }

    pub(super) fn party_recipient_action_reply(&mut self, request: &str, ok: bool) {
        Draft::reply(&mut self.party_recipients.draft, request, ok);
    }

    fn party_recipient_scope(&self) -> Option<(String, String)> {
        if !self.social_open || self.social.tab != "party" || !self.implemented(FRIENDS) {
            return None;
        }
        let voice = self.party_voice()?;
        if voice.text("phase") != Some("connected") {
            return None;
        }
        Some((
            Self::home_history_owner(&self.snapshot)?,
            voice.text("session")?.into(),
        ))
    }

    fn party_recipient_eligible(&self, peer: &str) -> bool {
        !self.relationship_blocks_message(peer)
            && self.party_voice().is_some_and(|v| {
                !v.items("peers")
                    .iter()
                    .any(|row| row.text("xuid") == Some(peer))
            })
    }

    pub(super) fn sync_party_recipients(&mut self) {
        let scope = self.party_recipient_scope();
        let draft_progress = self.party_recipients.draft.as_ref().map(|draft| {
            self.draft_context()
                .map_or(Progress::Forget, |(owner, generation, phase, exiting)| {
                    draft.progress(&owner, generation, phase, exiting)
                })
        });
        let recipients = &mut self.party_recipients;
        let draft = recipients.draft.take();
        if recipients.scope != scope {
            *recipients = Recipients {
                scope,
                next: recipients.next,
                ..Recipients::default()
            };
            if self
                .picker
                .as_ref()
                .is_some_and(|picker| picker.kind == PICKER)
            {
                self.picker = None;
            }
        } else if self.party_recipients.choices.iter().any(|row| {
            row.token == self.party_recipients.selected && !self.party_recipient_eligible(&row.peer)
        }) {
            self.party_recipients.selected.clear();
        }
        match (draft, draft_progress) {
            (Some(draft), Some(Progress::Wait)) => self.party_recipients.draft = Some(draft),
            (Some(draft), Some(Progress::Ready))
                if self.party_recipients.scope.is_some()
                    && self.party_recipients.selected.is_empty() =>
            {
                self.party_recipients.suggested_peer = Some(draft.peer);
                self.resolve_party_recipient_suggestion();
            }
            _ => (),
        }
    }

    pub(super) fn request_party_recipients(&mut self, ui: &App, wire: &Wire, refresh: bool) {
        self.sync_party_recipients();
        if !ui.window().is_visible()
            || self.party_recipients.scope.is_none()
            || self.party_recipients.request.is_some()
            || (self.party_recipients.read && !refresh)
        {
            return;
        }
        let request = self.send(ui, wire, FRIENDS, Vec::new(), REPLY).ok();
        self.party_recipients.read = true;
        self.party_recipients.failed = request.is_none();
        self.party_recipients.request = request;
        self.party_recipients.choices.clear();
        self.party_recipients.selected.clear();
        self.party_recipients.suggestion_unverified = false;
        if refresh || self.party_recipients.failed {
            self.party_recipients.suggested_peer = None;
        }
        self.paint(ui);
    }

    pub(super) fn party_recipients_reply(&mut self, ui: &App, id: &str, ok: bool, data: &Value) {
        self.sync_party_recipients();
        let recipients = &mut self.party_recipients;
        if recipients.request.as_deref() != Some(id) {
            return;
        }
        recipients.request = None;
        let rows = data.as_array().filter(|rows| ok && rows.len() <= 2000);
        recipients.failed = rows.is_none();
        let mut peers = std::collections::HashSet::new();
        for row in rows.into_iter().flatten() {
            let Some(peer) = row["xuid"]
                .as_str()
                .filter(|p| crate::core_social::xuid(p) && peers.insert(*p))
            else {
                continue;
            };
            let name: String = row["gamertag"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect();
            if name.trim().is_empty() {
                continue;
            }
            let Some(next) = recipients.next.checked_add(1) else {
                break;
            };
            recipients.next = next;
            recipients.choices.push(Choice {
                token: next.to_string(),
                name: name.trim().to_owned(),
                peer: peer.into(),
            });
        }
        self.resolve_party_recipient_suggestion();
        self.paint(ui);
    }

    fn resolve_party_recipient_suggestion(&mut self) {
        if !self.party_recipients.read || self.party_recipients.request.is_some() {
            return;
        }
        if let Some(peer) = self.party_recipients.suggested_peer.take() {
            let token = self
                .party_recipient_eligible(&peer)
                .then(|| {
                    self.party_recipients
                        .choices
                        .iter()
                        .find(|row| row.peer == peer)
                        .map(|row| row.token.clone())
                })
                .flatten();
            self.party_recipients.suggestion_unverified =
                token.is_none() && !self.party_recipients.failed;
            self.party_recipients.selected = token.unwrap_or_default();
        }
    }

    /// Called only from a revalidated Friends menu or player profile after
    /// switching to Party. A suggestion never becomes an RPC target.
    pub(super) fn suggest_party_recipient(&mut self, ui: &App, wire: &Wire, peer: &str) {
        self.sync_party_recipients();
        if !ui.window().is_visible() || !self.party_recipient_eligible(peer) {
            return;
        }
        if self.party_recipients.scope.is_none() {
            if let Some((owner, before, "idle" | "error", false)) = self
                .draft_context()
                .filter(|_| !self.party_command_pending())
            {
                self.party_recipients.draft = Some(Draft::new(owner, before, peer));
                self.paint(ui);
            }
            return;
        }
        if let Some(row) = self
            .party_recipients
            .choices
            .iter()
            .find(|row| row.peer == peer)
        {
            self.party_recipients.selected = row.token.clone();
            self.party_recipients.suggestion_unverified = false;
            self.paint(ui);
        } else if !self.party_recipients.read || self.party_recipients.request.is_some() {
            self.party_recipients.suggested_peer = Some(peer.to_owned());
            self.request_party_recipients(ui, wire, false);
        } else if !self.party_recipients.failed {
            self.party_recipients.selected.clear();
            self.party_recipients.suggestion_unverified = true;
            self.paint(ui);
        }
    }

    pub(crate) fn party_friend_name(&self, peer: &str) -> Option<String> {
        let scope = self.party_recipient_scope()?;
        if self.party_recipients.scope.as_ref() != Some(&scope) {
            return None;
        }
        self.party_recipients
            .choices
            .iter()
            .find(|row| row.peer == peer)
            .map(|row| row.name.clone())
    }

    pub(crate) fn party_recipient_view(&self) -> Option<RecipientView> {
        let scope = self.party_recipient_scope()?;
        let recipients = &self.party_recipients;
        if recipients.scope.as_ref() != Some(&scope) {
            return None;
        }
        let options: Vec<_> = recipients
            .choices
            .iter()
            .filter(|row| self.party_recipient_eligible(&row.peer))
            .map(|row| (row.token.clone(), row.name.clone()))
            .collect();
        let selected = options
            .iter()
            .find(|(token, _)| token == &recipients.selected);
        let label = selected
            .map(|(_, name)| name.clone())
            .unwrap_or_else(|| self.lang.text_cs("Choose a friend", "Vyber přítele"));
        let token = selected.map(|(token, _)| token.clone()).unwrap_or_default();
        let status = if recipients.request.is_some() || !recipients.read {
            self.lang.t("ui.loading_ba3bbbe")
        } else if recipients.failed {
            self.lang.text_cs(
                "Could not load friends. Refresh to try again.",
                "Přátele se nepodařilo načíst. Zkus obnovit seznam.",
            )
        } else if recipients.suggestion_unverified {
            self.lang.text_cs(
                "That player is not an eligible friend for this Party.",
                "Tento hráč není v aktuálním seznamu přátel, které lze pozvat do Party.",
            )
        } else if options.is_empty() {
            self.lang
                .text_cs("No friends available to invite.", "Není koho pozvat.")
        } else {
            String::new()
        };
        let busy = self.party_command_pending()
            || self
                .party_voice()
                .is_some_and(|v| v.bool_or("invitePending", false));
        Some(RecipientView {
            can_choose: !options.is_empty() && !busy,
            can_send: selected.is_some() && !busy,
            options,
            selected: token,
            label,
            status,
        })
    }

    pub(super) fn choose_party_recipient(&mut self, ui: &App, key: &str) {
        if !ui.window().is_visible()
            || self.picker.is_some()
            || self.dialog.is_some()
            || !self
                .party_recipient_view()
                .is_some_and(|v| v.can_choose && v.options.iter().any(|(token, _)| token == key))
        {
            return;
        }
        self.party_recipients.selected = key.to_owned();
        self.party_recipients.suggestion_unverified = false;
        self.paint(ui);
    }

    pub(super) fn open_party_recipient_picker(&mut self, ui: &App) {
        if !self.pad_mode
            || !ui.window().is_visible()
            || self.picker.is_some()
            || self.dialog.is_some()
        {
            return;
        }
        let Some(view) = self.party_recipient_view().filter(|v| v.can_choose) else {
            return;
        };
        self.picker = Some(PickerState {
            kind: PICKER.into(),
            title: self.lang.text_cs("Choose a friend", "Vyber přítele"),
            options: view
                .options
                .into_iter()
                .map(|(token, name)| {
                    let selected = token == view.selected;
                    (token, name, selected)
                })
                .collect(),
        });
        self.paint(ui);
    }

    pub(super) fn send_party_recipient(&mut self, ui: &App, wire: &Wire, key: &str, session: &str) {
        if !ui.window().is_visible()
            || self.picker.is_some()
            || self.dialog.is_some()
            || self.party_voice().and_then(|v| v.text("session")) != Some(session)
            || !self
                .party_recipient_view()
                .is_some_and(|v| v.can_send && v.selected == key)
        {
            return;
        }
        let Some(peer) = self
            .party_recipients
            .choices
            .iter()
            .find(|row| row.token == key)
            .map(|row| &row.peer)
        else {
            return;
        };
        let Some(args) = self.party_invite_args(peer) else {
            return;
        };
        match self.send(
            ui,
            wire,
            crate::core_party::INVITE,
            args,
            "party-recipient-send",
        ) {
            Ok(_) => self.party_recipients.selected.clear(),
            Err(error) => self.toast(ui, "error", &self.lang.text(&error)),
        }
        self.paint(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn party_draft_survives_only_the_acknowledged_next_connection() {
        let mut draft = Draft {
            owner: "account".into(),
            before: 9,
            peer: "73".into(),
            connect: None,
        };
        let observe =
            |draft: &Draft, phase, generation| draft.progress("account", generation, phase, false);
        assert_eq!(observe(&draft, "idle", 9), Progress::Wait);
        assert_eq!(observe(&draft, "connecting", 10), Progress::Forget);
        draft.connect = Some(("start-request".into(), false));
        assert_eq!(observe(&draft, "connecting", 10), Progress::Wait);
        assert_eq!(observe(&draft, "connected", 10), Progress::Wait);
        assert_eq!(observe(&draft, "error", 10), Progress::Forget);
        draft.connect.as_mut().unwrap().1 = true;
        assert_eq!(observe(&draft, "connected", 10), Progress::Ready);
        assert_eq!(observe(&draft, "connected", 11), Progress::Forget);
        assert_eq!(
            draft.progress("different-account", 10, "connected", false),
            Progress::Forget
        );
        assert_eq!(
            draft.progress("account", 10, "connected", true),
            Progress::Forget
        );
        assert_eq!(observe(&draft, "leaving", 10), Progress::Forget);
    }
}
