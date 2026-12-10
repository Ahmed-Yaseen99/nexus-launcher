//! Friends UI for a runtime-requested invitation. Choosing a row only stages
//! the recipient locally; only the explicit Invite action submits their ID.
use super::{
    game_invite_controller::{game_title, owner, Owner},
    App, Controller, Fields, Json, PickerState, Value, Wire,
};
use crate::core_game_invite::{valid_id, CANCEL, CHOOSE};
use serde_json::json;
use std::collections::HashMap;

pub(super) const LABEL: &str = "runtime-invite-picker";
pub(super) const FRIENDS_LABEL: &str = "runtime-picker-friends";
const FRIENDS: &str = "xbox-social-friends";
pub(super) const PICKER_PREFIX: &str = "runtime-recipient:";
const FAILURE: &str = "ui.the_invitation_could_not_be_processed_check_that_0e251ae";

struct Request {
    id: String,
    phase: String,
    choice: Option<String>,
    committed: Option<&'static str>,
}
impl Request {
    fn choosing(&self) -> bool {
        self.phase == "choosing" && self.committed.is_none()
    }
}
#[derive(Default)]
pub(super) struct RuntimeInvitePicker {
    owner: Option<Owner>,
    rows: Vec<Request>,
    reveal: bool,
    pending: Option<(String, String, &'static str)>,
    failed: bool,
    friends: Option<Json>,
    friends_request: Option<String>,
    friends_attempted: bool,
}

impl Controller {
    pub(super) fn sync_runtime_invite_picker(&mut self) {
        let next = owner(&self.snapshot);
        let state = &mut self.runtime_invites;
        let owner_changed = state.owner != next;
        if owner_changed {
            *state = RuntimeInvitePicker {
                owner: next,
                ..RuntimeInvitePicker::default()
            };
        }
        let mut rows = Vec::new();
        if state.owner.is_some() {
            if let Some(op) = self.snapshot.child("gameOperation") {
                for row in op.items("invitePickerRequests").iter().take(16) {
                    let Some(id) = row.text("id").filter(|id| valid_id(id)) else {
                        continue;
                    };
                    let Some(phase) = row.text("phase").filter(|phase| {
                        matches!(
                            *phase,
                            "choosing" | "sending" | "sent" | "failed" | "cancelled"
                        )
                    }) else {
                        continue;
                    };
                    if rows.iter().any(|row: &Request| row.id == id) {
                        continue;
                    }
                    let mut view =
                        if let Some(index) = state.rows.iter().position(|row| row.id == id) {
                            state.rows.remove(index)
                        } else {
                            state.reveal |= phase == "choosing";
                            Request {
                                id: id.into(),
                                phase: String::new(),
                                choice: None,
                                committed: None,
                            }
                        };
                    view.phase = phase.into();
                    if phase != "choosing" {
                        view.choice = None;
                        view.committed = None;
                    }
                    rows.push(view);
                }
            }
        }
        state.rows = rows;
        if state
            .pending
            .as_ref()
            .is_some_and(|(_, id, _)| !state.rows.iter().any(|row| row.id == *id))
        {
            state.pending = None;
        }
        if self
            .picker
            .as_ref()
            .and_then(|picker| picker.kind.strip_prefix(PICKER_PREFIX))
            .is_some_and(|id| {
                owner_changed || !state.rows.iter().any(|row| row.id == id && row.choosing())
            })
        {
            self.picker = None;
        }
    }

    pub(crate) fn advance_runtime_invite_picker(&mut self, ui: &App, wire: &Wire) -> bool {
        if !self.runtime_picker_supported() {
            return false;
        }
        if !std::mem::take(&mut self.runtime_invites.reveal)
            || !self.runtime_invites.rows.iter().any(Request::choosing)
        {
            return false;
        }
        if self.guide_mapped() {
            self.load_runtime_picker_friends(ui, wire);
            return false;
        }
        self.show_invite_friends(ui, wire);
        self.load_runtime_picker_friends(ui, wire);
        true
    }

    fn runtime_picker_supported(&self) -> bool {
        self.runtime_invites.owner.is_some()
            && self.companion_note.is_empty()
            && self.implemented(CHOOSE)
            && self.implemented(CANCEL)
    }
    fn load_runtime_picker_friends(&mut self, ui: &App, wire: &Wire) {
        if self.runtime_invites.friends_attempted || !self.implemented(FRIENDS) {
            return;
        }
        self.runtime_invites.friends_attempted = true;
        self.runtime_invites.friends_request =
            self.send(ui, wire, FRIENDS, Vec::new(), FRIENDS_LABEL).ok();
        if self.runtime_invites.friends_request.is_none() {
            self.runtime_invites.failed = true;
            self.paint(ui);
        }
    }
    pub(super) fn runtime_picker_friends_reply(
        &mut self,
        ui: &App,
        id: &str,
        ok: bool,
        result: &Value,
    ) {
        if self.runtime_invites.friends_request.as_deref() != Some(id) {
            return;
        }
        self.runtime_invites.friends_request = None;
        if ok && result.is_array() {
            self.runtime_invites.friends = Some(Json::from_value(result));
        } else {
            self.runtime_invites.failed = true;
        }
        self.paint(ui);
    }
    pub(super) fn recipient_options(&self) -> Vec<(String, String)> {
        let mut unique = HashMap::new();
        for row in self
            .runtime_invites
            .friends
            .as_ref()
            .into_iter()
            .flat_map(|rows| rows.items(""))
            .take(500)
        {
            let Some(id) = row.text("xuid").filter(|id| crate::core_social::xuid(id)) else {
                continue;
            };
            let Some(name) = row.text("gamertag").filter(|name| {
                !name.trim().is_empty() && name.len() <= 128 && !name.chars().any(char::is_control)
            }) else {
                continue;
            };
            if self
                .snapshot
                .child("auth")
                .and_then(|auth| auth.text("playerXuid"))
                == Some(id)
            {
                continue;
            }
            unique.entry(id).or_insert(name);
        }
        let mut options = unique.into_iter().collect::<Vec<_>>();
        options.sort_unstable_by(|(a, name), (b, other)| {
            name.to_lowercase()
                .cmp(&other.to_lowercase())
                .then(a.cmp(b))
        });
        let mut counts = HashMap::new();
        for (_, name) in &options {
            *counts.entry(*name).or_insert(0) += 1;
        }
        // ComboBox reports a label, not a peer. Duplicate gamertags are kept
        // distinct so a selection can never silently resolve to a different ID.
        let mut used = std::collections::HashSet::from([self.lang.t("friends.friend")]);
        options
            .into_iter()
            .map(|(id, name)| {
                let mut label = if counts[name] > 1 {
                    format!("{name} ({id})")
                } else {
                    name.to_owned()
                };
                while !used.insert(label.clone()) {
                    label = format!("{label} ({id})");
                }
                (id.to_owned(), label)
            })
            .collect()
    }

    pub(super) fn runtime_picker_failure(&self) -> String {
        if self.runtime_picker_supported() && self.runtime_invites.failed {
            self.lang.t(FAILURE)
        } else {
            String::new()
        }
    }

    pub(super) fn runtime_picker_rows(
        &self,
        options: &[(String, String)],
    ) -> Vec<crate::generated::RuntimePickerRow> {
        let mut rows = Vec::new();
        let placeholder = self.lang.t("friends.friend");
        if self.runtime_picker_supported() {
            let title = game_title(&self.snapshot).unwrap_or("");
            for (index, row) in self.runtime_invites.rows.iter().enumerate() {
                let phase = row.committed.unwrap_or(&row.phase);
                let phase_label = match phase {
                    "choosing" => "ui.choose_a_friend_below_then_send_an_invitation_27e80a3",
                    "sending" => "ui.waiting_for_the_game_to_send_the_invitation_c4d60eb",
                    "sent" => "ui.invitation_sent_b413595",
                    "failed" => "ui.the_game_could_not_confirm_invitation_delivery_d434e95",
                    _ => "ui.invitation_cancelled_134517d",
                };
                let choice = options
                    .iter()
                    .find(|(id, _)| row.choice.as_deref() == Some(id));
                let enabled = self.runtime_invites.pending.is_none();
                rows.push(crate::generated::RuntimePickerRow {
                    id: row.id.as_str().into(),
                    title: title.into(),
                    phase: self.lang.t(phase_label).into(),
                    choosing: row.choosing(),
                    enabled,
                    can_choose: enabled && !options.is_empty(),
                    can_send: enabled && choice.is_some(),
                    recipient: choice
                        .map_or(placeholder.as_str(), |(_, label)| label)
                        .into(),
                    send_label: self
                        .lang
                        .t_values(
                            "friends.invite_friend",
                            &[(
                                "name",
                                choice.map_or(placeholder.as_str(), |(_, label)| label),
                            )],
                        )
                        .into(),
                    select_id: 14800 + index as i32 * 3,
                    send_id: 14801 + index as i32 * 3,
                    cancel_id: 14802 + index as i32 * 3,
                });
            }
        }
        rows
    }

    pub(crate) fn paint_runtime_invite_picker(&self, ui: &App) {
        use crate::ui::models::sync_control_rows;
        let options = self.recipient_options();
        let labels = std::iter::once(self.lang.t("friends.friend").into())
            .chain(options.iter().map(|(_, label)| label.as_str().into()))
            .collect::<Vec<slint::SharedString>>();
        ui.set_social_runtime_outgoing(sync_control_rows(ui.get_social_runtime_outgoing(),self.runtime_picker_rows(&options),|a,b|
            a.id == b.id && a.choosing == b.choosing && a.recipient == b.recipient));
        ui.set_social_runtime_recipients(sync_control_rows(ui.get_social_runtime_recipients(),labels,PartialEq::eq));
        ui.set_social_runtime_cancel(self.lang.t("ui.cancel_19766ed").into());
        ui.set_social_runtime_error(self.runtime_picker_failure().into());
    }

    fn runtime_picker_can_act(&self, ui: &App, id: &str) -> bool {
        self.social_open
            && self.social.tab == "friends"
            && !ui.get_social_in_detail()
            && self.current_input_scope(ui).starts_with("social:")
            && self.runtime_request_can_act(id)
    }
    fn runtime_request_can_act(&self, id: &str) -> bool {
        self.runtime_picker_supported()
            && self.runtime_invites.pending.is_none()
            && self
                .runtime_invites
                .rows
                .iter()
                .any(|r| r.id == id && r.choosing())
    }
    pub(super) fn open_runtime_recipients(&mut self, ui: &App, id: &str) {
        if !self.pad_mode || !self.runtime_picker_can_act(ui, id) {
            return;
        }
        let selected = self
            .runtime_invites
            .rows
            .iter()
            .find(|r| r.id == id)
            .and_then(|r| r.choice.as_deref());
        let options = self
            .recipient_options()
            .into_iter()
            .map(|(key, label)| {
                let current = selected == Some(key.as_str());
                (key, label, current)
            })
            .collect::<Vec<_>>();
        if options.is_empty() {
            return;
        }
        self.picker = Some(PickerState {
            kind: format!("{PICKER_PREFIX}{id}"),
            title: self.lang.t("ui.friends_list_e79cc91"),
            options,
        });
        self.paint(ui);
    }
    pub(super) fn stage_runtime_recipient(&mut self, ui: &App, id: &str, value: &str, label: bool) {
        if !self.runtime_picker_can_act(ui, id) {
            return;
        }
        self.stage_runtime_choice(ui, id, value, label);
    }
    pub(super) fn stage_runtime_choice(&mut self, ui: &App, id: &str, value: &str, label: bool) {
        if !self.runtime_request_can_act(id) {
            return;
        }
        let options = self.recipient_options();
        let mut matches =
            options
                .into_iter()
                .filter(|(key, text)| if label { text == value } else { key == value });
        let choice = matches
            .next()
            .filter(|_| matches.next().is_none())
            .map(|(key, _)| key);
        if choice.is_none() && (!label || value != self.lang.t("friends.friend")) {
            return;
        }
        let row = self
            .runtime_invites
            .rows
            .iter_mut()
            .find(|row| row.id == id)
            .unwrap();
        row.choice = choice;
        self.paint(ui);
    }
    pub(super) fn submit_runtime_picker(&mut self, ui: &App, wire: &Wire, id: &str, invite: bool) {
        if !self.runtime_picker_can_act(ui, id) {
            return;
        }
        self.submit_runtime_choice(ui, wire, id, invite);
    }
    pub(super) fn submit_runtime_choice(&mut self, ui: &App, wire: &Wire, id: &str, invite: bool) {
        if !self.runtime_request_can_act(id) {
            return;
        }
        let owner = self.runtime_invites.owner.as_ref().unwrap();
        let mut args = vec![json!(owner.operation), json!(owner.player), json!(id)];
        if invite {
            let Some(recipient) = self
                .runtime_invites
                .rows
                .iter()
                .find(|row| row.id == id)
                .and_then(|row| row.choice.as_deref())
            else {
                return;
            };
            if !self
                .recipient_options()
                .iter()
                .any(|(key, _)| key == recipient)
            {
                return;
            }
            args.push(json!(recipient));
        }
        self.runtime_invites.failed = false;
        let expected = if invite { "sending" } else { "cancelled" };
        match self.send(ui, wire, if invite { CHOOSE } else { CANCEL }, args, LABEL) {
            Ok(request) => self.runtime_invites.pending = Some((request, id.into(), expected)),
            Err(_) => self.runtime_invites.failed = true,
        }
        self.paint(ui);
    }
    pub(super) fn runtime_picker_reply(&mut self, ui: &App, id: &str, ok: bool, result: &Value) {
        if !self
            .runtime_invites
            .pending
            .as_ref()
            .is_some_and(|(request, _, _)| request == id)
        {
            return;
        }
        let (_, target, expected) = self.runtime_invites.pending.take().unwrap();
        if let Some(row) = self
            .runtime_invites
            .rows
            .iter_mut()
            .find(|row| row.id == target && row.choosing())
        {
            if ok && result["phase"] == expected {
                row.committed = Some(expected);
                row.choice = None;
            } else {
                self.runtime_invites.failed = true;
            }
        }
        self.paint(ui);
    }
}
