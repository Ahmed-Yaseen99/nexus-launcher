//! Main-window admission and sanitized projection for the owned Party worker.
use crate::{
    core_party_service::{invalid, Member, PartyId},
    core_party_session::{Entry, Scope, Session, Update},
    core_social,
};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    io,
    path::Path,
    time::{Duration, Instant},
};

pub(crate) const START: &str = "xbox-party-start";
pub(crate) const LEAVE: &str = "xbox-party-leave";
pub(crate) const MIC: &str = "xbox-party-microphone";
pub(crate) const MUTE: &str = "xbox-party-mute-member";
pub(crate) const CONNECT: &str = "xbox-party-connect-existing";
pub(crate) const LEAVE_EXISTING: &str = "xbox-party-leave-existing";
pub(crate) const ACCEPT: &str = "xbox-party-accept";
pub(crate) const INVITE: &str = "xbox-party-invite";
pub(crate) const METHODS: &[&str] = &[
    START,
    LEAVE,
    MIC,
    MUTE,
    CONNECT,
    LEAVE_EXISTING,
    ACCEPT,
    INVITE,
];

#[derive(Default)]
pub(crate) struct Party {
    worker: Option<Session>,
    scope: Option<Scope>,
    retry: Option<PartyId>,
    generation: u64,
    phase: &'static str,
    error: Option<&'static str>,
    own: Option<String>,
    owner: Option<String>,
    members: Vec<Member>,
    muted: HashSet<String>,
    mic: bool,
    audio_control_pending: bool,
    invitation_pending: bool,
    invitation_result: Option<bool>,
}
impl Party {
    pub(crate) fn busy(&self) -> bool {
        self.worker.is_some()
    }
    pub(crate) fn leave_for_quit(&self) {
        if let Some(s) = &self.worker {
            s.leave();
        }
    }
    pub(crate) fn abandon(&mut self, auth: &Value) {
        self.poll(auth);
        self.leave_for_quit();
        let end = Instant::now() + Duration::from_secs(3);
        while self.busy() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
            self.poll(auth);
        }
        if let Some(worker) = &self.worker {
            worker.revoke();
        }
    }
    fn clear_media(&mut self) {
        self.mic = false;
        self.audio_control_pending = false;
        self.invitation_pending = false;
        self.invitation_result = None;
        self.own = None;
        self.owner = None;
        self.members.clear();
        self.muted.clear();
    }
    fn microphone_lost(&mut self) {
        self.mic = false;
        self.error = Some("The Party microphone disconnected. Check the input device and turn the microphone on again.");
    }
    pub(crate) fn poll(&mut self, auth: &Value) {
        if self.scope.is_some() && self.scope != Scope::observed(auth) {
            if let Some(s) = &self.worker {
                s.revoke();
            }
            self.scope = None;
            self.retry = None;
            self.phase = "idle";
            self.error = None;
            self.clear_media();
        }
        while let Some(update) = self.worker.as_ref().and_then(Session::poll) {
            if self.scope.is_none() {
                continue;
            }
            match update {
                Update::Connected {
                    own,
                    owner,
                    members,
                } if self.phase == "connecting" => {
                    self.phase = "connected";
                    self.own = Some(own);
                    self.owner = owner;
                    self.members = members;
                }
                Update::Members { owner, members } if self.phase == "connected" => {
                    self.owner = owner;
                    self.muted
                        .retain(|id| members.iter().any(|m| &m.xuid == id));
                    self.members = members;
                }
                Update::Microphone { on, ok } if self.phase == "connected" => {
                    self.mic = on;
                    self.audio_control_pending = false;
                    self.error = (!ok).then_some("Could not enable the Party microphone.");
                }
                Update::MicrophoneLost if self.phase == "connected" => self.microphone_lost(),
                Update::PeerMuted { xuid, muted, ok } if self.phase == "connected" => {
                    self.audio_control_pending = false;
                    if ok {
                        if muted {
                            self.muted.insert(xuid);
                        } else {
                            self.muted.remove(&xuid);
                        }
                    } else {
                        self.error = Some("The selected Xbox player is no longer in this Party.");
                    }
                }
                Update::Invitation { confirmed }
                    if self.phase == "connected" && self.invitation_pending =>
                {
                    self.invitation_pending = false;
                    self.invitation_result = Some(confirmed);
                }
                Update::Leaving => {
                    self.phase = "leaving";
                    self.clear_media();
                }
                _ => (),
            }
        }
        if self.worker.as_ref().is_some_and(Session::is_finished) {
            let end = self.worker.take().unwrap().finish();
            self.clear_media();
            if self.scope.is_some() {
                self.phase = if end.error.is_some() { "error" } else { "idle" };
                self.error = end.error;
                self.retry = end.retained;
            }
        }
    }
    pub(crate) fn view(&self) -> Value {
        let role = |xuid: &str| (self.owner.as_deref() == Some(xuid)).then_some("owner");
        let own = self
            .own
            .as_deref()
            .filter(|own| {
                self.phase == "connected" && self.members.iter().any(|row| row.xuid == *own)
            })
            .map(|own| json!({"role":role(own)}));
        let peers: Vec<_> = self
            .members
            .iter()
            .filter(|m| self.own.as_deref() != Some(&m.xuid))
            .map(|m| json!({"xuid":m.xuid,"role":role(&m.xuid),"muted":self.muted.contains(&m.xuid)}))
            .collect();
        json!({"phase":if self.phase.is_empty(){"idle"}else{self.phase}, "error":self.error,"session":self.generation.to_string(),
            "retryLeave":self.retry.is_some(),"mic":self.mic,"controlPending":self.audio_control_pending,"peers":peers,"selfMember":own,
            "invitePending":self.invitation_pending,"inviteResult":self.invitation_result})
    }
    pub(crate) fn request(
        &mut self,
        profile: &Path,
        auth: &Value,
        method: &str,
        args: Option<&[Value]>,
        can_start: bool,
    ) -> io::Result<()> {
        let bad = || invalid("Invalid main-window Xbox Party request");
        let args = args.ok_or_else(bad)?;
        // Store and player are compared independently, even for the same Xbox identity.
        let scope = Scope::from_roles(args.get(..2).ok_or_else(bad)?).ok_or_else(bad)?;
        if Scope::observed(auth).as_ref() != Some(&scope) {
            return Err(invalid("The Xbox account changed. Reopen Party."));
        }
        if matches!(method, START | CONNECT | LEAVE_EXISTING | ACCEPT) {
            if !can_start || self.busy() || self.retry.is_some() {
                return Err(invalid(
                    "Finish the active operation before changing Xbox Party.",
                ));
            }
            let (worker, phase) = match (method, &args[2..]) {
                (START, []) => (
                    Session::start(profile, scope.clone(), Entry::Create)?,
                    "connecting",
                ),
                (method @ (CONNECT | LEAVE_EXISTING), [Value::String(key)])
                    if crate::core_party_service::valid_selection(key) =>
                {
                    if method == CONNECT {
                        (
                            Session::start(profile, scope.clone(), Entry::Existing(key.clone()))?,
                            "connecting",
                        )
                    } else {
                        (
                            Session::leave_existing(profile, scope.clone(), key.clone())?,
                            "leaving",
                        )
                    }
                }
                (ACCEPT, [Value::String(key)])
                    if crate::core_party_service::valid_selection(key) =>
                {
                    (
                        Session::start(profile, scope.clone(), Entry::Invitation(key.clone()))?,
                        "connecting",
                    )
                }
                _ => return Err(bad()),
            };
            self.generation += 1;
            self.worker = Some(worker);
            self.scope = Some(scope);
            self.phase = phase;
            self.error = None;
            self.clear_media();
            return Ok(());
        }
        let session = self.generation.to_string();
        if self.scope.as_ref() != Some(&scope)
            || args.get(2).and_then(Value::as_str) != Some(session.as_str())
        {
            return Err(invalid("This Xbox Party is no longer current."));
        }
        match (method, &args[3..]) {
            (LEAVE, []) if matches!(self.phase, "connecting" | "connected") => {
                self.worker.as_ref().ok_or_else(bad)?.leave();
                self.phase = "leaving";
                self.clear_media();
            }
            (LEAVE, []) if !self.busy() && self.retry.is_some() => {
                let retry = self.retry.as_ref().unwrap().clone();
                self.worker = Some(Session::retry_leave(profile, scope, retry)?);
                self.retry = None;
                self.phase = "leaving";
            }
            (MIC, [Value::Bool(on)])
                if self.phase == "connected" && !self.audio_control_pending && *on != self.mic =>
            {
                self.worker.as_ref().ok_or_else(bad)?.microphone(*on)?;
                self.audio_control_pending = true;
            }
            (MUTE, [Value::String(peer), Value::Bool(muted)])
                if self.phase == "connected"
                    && !self.audio_control_pending
                    && core_social::xuid(peer)
                    && self.own.as_ref() != Some(peer)
                    && self.members.iter().any(|m| &m.xuid == peer) =>
            {
                self.worker
                    .as_ref()
                    .ok_or_else(bad)?
                    .mute_peer(peer, *muted)?;
                self.audio_control_pending = true;
            }
            (INVITE, [Value::String(peer)])
                if self.phase == "connected"
                    && !self.invitation_pending
                    && core_social::xuid(peer)
                    && self.own.as_ref().is_some_and(|own| own != peer)
                    && self.members.iter().all(|member| &member.xuid != peer) =>
            {
                self.worker.as_ref().ok_or_else(bad)?.invite(peer)?;
                self.invitation_result = None;
                self.invitation_pending = true;
            }
            _ => return Err(bad()),
        }
        self.error = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn party_local_microphone_loss_does_not_change_relay_or_complete_a_control() {
        let mut party = Party {
            phase: "connected",
            generation: 4,
            mic: true,
            audio_control_pending: true,
            ..Default::default()
        };
        party.microphone_lost();
        let view = party.view();
        assert_eq!(view["phase"], "connected");
        assert_eq!(view["session"], "4");
        assert_eq!(view["mic"], false);
        assert_eq!(view["controlPending"], true);
        assert!(view["error"]
            .as_str()
            .unwrap()
            .contains("turn the microphone on again"));
    }

    #[test]
    fn party_main_admission_refuses_foreign_scope_missing_session_and_early_audio() {
        let auth = json!({"running":false,"stored":true,"username":"fixture-store","player":"fixture-player"});
        let profile = Path::new("/not-used-by-admission");
        let args = [json!("fixture-store"), json!("fixture-player")];
        let mut party = Party::default();
        assert!(party.request(profile, &auth, START, None, true).is_err());
        assert!(party
            .request(profile, &auth, START, Some(&args), false)
            .is_err());
        assert!(party
            .request(
                profile,
                &auth,
                START,
                Some(&[json!("other-store"), args[1].clone()]),
                true
            )
            .is_err());
        party.scope = Scope::observed(&auth);
        party.generation = 8;
        party.phase = "connecting";
        assert!(party
            .request(
                profile,
                &auth,
                MIC,
                Some(&[args[0].clone(), args[1].clone(), json!("8"), json!(true)]),
                true
            )
            .is_err());
        assert!(party
            .request(
                profile,
                &auth,
                LEAVE,
                Some(&[args[0].clone(), args[1].clone(), json!("7")]),
                true
            )
            .is_err());
        assert!(!party.busy());
        party.own = Some("42".into());
        party.members = vec![
            Member {
                xuid: "42".into(),
                role: None,
            },
            Member {
                xuid: "43".into(),
                role: None,
            },
        ];
        assert_eq!(
            party.view()["peers"],
            json!([{"xuid":"43","role":null,"muted":false}])
        );
        assert!(party.view()["selfMember"].is_null());
        party.phase = "connected";
        party.owner = Some("42".into());
        assert_eq!(party.view()["selfMember"], json!({"role":"owner"}));
        party.owner = Some("43".into());
        assert_eq!(party.view()["selfMember"], json!({"role":null}));
        assert_eq!(
            party.view()["peers"],
            json!([{"xuid":"43","role":"owner","muted":false}])
        );
        assert!(!party.view().to_string().contains("fixture-store"));
        party.poll(&json!({"running":false,"stored":true,"username":"other-store","player":"fixture-player"}));
        assert_eq!(party.view()["peers"], json!([]));
        assert_eq!(party.view()["phase"], "idle");
    }
}
