//! Fixed private Party service calls through the existing hash-pinned SDK.
//! No UI, SDP, invitation handle or challenge is serialized to launcher IPC.
use crate::{core_account, core_party_signal::Identity, core_social};
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use nix::fcntl::{fcntl, FcntlArg, OFlag};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(super) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn bounded(value: &Value, cap: usize) -> Option<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= cap && !s.chars().any(char::is_control))
}
const MAX_REPLY: usize = 2 * 1024 * 1024;
const SDK_LIMIT: Duration = Duration::from_secs(47);
const TICK: Duration = Duration::from_millis(8);

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PartyId(String);
impl PartyId {
    pub(super) fn parse(value: &Value) -> Option<Self> {
        bounded(value, 128)
            .filter(|s| {
                s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            })
            .map(|s| Self(s.to_owned()))
    }
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
    pub(crate) fn selection(&self) -> String {
        // Only a UI correlation key, never an authorization capability. Core
        // resolves it against fresh server evidence for the exact account.
        let mut digest = Sha256::new();
        digest.update(b"nexus.active-party.v1\0");
        digest.update(self.0.as_bytes());
        format!("{:x}", digest.finalize())
    }
}

pub(crate) fn valid_selection(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn active_ids(result: &Value) -> io::Result<Vec<PartyId>> {
    let error = || invalid("Xbox returned an invalid active Party list");
    let items = result["ids"]
        .as_array()
        .filter(|ids| ids.len() <= 16)
        .ok_or_else(error)?;
    let mut seen = HashSet::new();
    items
        .iter()
        .map(|item| {
            let id = PartyId::parse(item).ok_or_else(error)?;
            if !seen.insert(id.0.clone()) {
                return Err(error());
            }
            Ok(id)
        })
        .collect()
}
fn existing_selection(ids: Vec<PartyId>, key: &str) -> io::Result<PartyId> {
    if !valid_selection(key) {
        return Err(invalid("Choose a current Xbox Party"));
    }
    ids.into_iter()
        .find(|id| id.selection() == key)
        .ok_or_else(|| invalid("That Xbox Party is no longer active on this account"))
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Member {
    pub(crate) xuid: String,
    pub(crate) role: Option<String>,
}
pub(crate) struct Document {
    pub(crate) id: PartyId,
    pub(crate) owner: Option<String>,
    pub(crate) members: Vec<Member>,
    pub(crate) change: Option<u64>,
    pub(crate) answer: Option<String>,
}
impl Document {
    fn parse(value: &Value) -> io::Result<Self> {
        let error = || invalid("Xbox returned an invalid Party document");
        let id = PartyId::parse(&value["id"]).ok_or_else(error)?;
        let rows = value["members"]
            .as_array()
            .filter(|xs| xs.len() <= 128)
            .ok_or_else(error)?;
        let mut ids = HashSet::new();
        let mut members = Vec::with_capacity(rows.len());
        for row in rows {
            let xuid = row["xuid"]
                .as_str()
                .filter(|s| core_social::xuid(s) && ids.insert(*s))
                .ok_or_else(error)?
                .into();
            let role = nullable(&row["role"], |v| bounded(v, 64).map(str::to_owned))?;
            members.push(Member { xuid, role });
        }
        let owner = nullable(&value["owner"], |v| {
            v.as_str()
                .filter(|s| core_social::xuid(s))
                .map(str::to_owned)
        })?;
        let change = nullable(&value["changeNumber"], |v| {
            v.as_u64().filter(|n| *n <= 9_007_199_254_740_991)
        })?;
        let answer = nullable(&value["transportResponse"], |v| {
            v.as_str()
                .filter(|s| !s.is_empty() && s.len() <= 128 * 1024)
                .map(str::to_owned)
        })?;
        Ok(Self {
            id,
            owner,
            members,
            change,
            answer,
        })
    }
    pub(crate) fn has_member(&self, xuid: &str) -> bool {
        self.members.iter().any(|row| row.xuid == xuid)
    }
}
fn nullable<T>(v: &Value, f: impl FnOnce(&Value) -> Option<T>) -> io::Result<Option<T>> {
    if v.is_null() {
        Ok(None)
    } else {
        f(v).map(Some)
            .ok_or_else(|| invalid("Xbox returned an invalid Party value"))
    }
}

fn create_fields(offer: &str, identity: &Identity) -> io::Result<Value> {
    if !offer.starts_with("v=0\r\n")
        || offer.len() > 100 * 1024
        || offer.contains('\0')
        || !offer.is_ascii()
    {
        return Err(invalid("Invalid local Party offer"));
    }
    let mut random = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let reference = format!("{}.0", STANDARD_NO_PAD.encode(random));
    let offer =
        json!({"messageType":"transportConnectionRequestMessage", "sdp":offer,"cv":reference,
        "configuration":{"control":{"minVersion":1,"maxVersion":1}}})
        .to_string();
    Ok(
        json!({"connectionId":identity.connection_id,"serverNonce":identity.server_nonce,"offer":offer}),
    )
}
fn envelope(bytes: &[u8], owner: &str, operation: &str) -> io::Result<Value> {
    let fail = || invalid("The SDK returned a different Xbox account or Party operation");
    let mut v: Value = serde_json::from_slice(bytes).map_err(|_| fail())?;
    if v["schema"] != 1
        || v["kind"] != "party"
        || v["account"] != owner
        || v["operation"] != operation
        || !v["result"].is_object()
    {
        return Err(fail());
    }
    Ok(v["result"].take())
}
fn accept_selection(
    bytes: &[u8],
    owner: &str,
    xuid: &str,
    key: &str,
    now: i64,
) -> io::Result<core_social::PartyInvite> {
    let error = || invalid("That Xbox Party invitation is no longer available");
    let value: Value = serde_json::from_slice(bytes).map_err(|_| error())?;
    if value["schema"] != 1 || value["kind"] != "invites" || value["account"] != owner {
        return Err(error());
    }
    core_social::party_invites(&value, now, Some(xuid))?
        .into_iter()
        .find(|row| row.selection == key)
        .ok_or_else(error)
}
fn inviteable_friend(bytes: &[u8], owner: &str, peer: &str) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    value["schema"] == 1
        && value["kind"] == "people"
        && value["operation"] == "relationship"
        && value["account"] == owner
        && value["result"]["xuid"] == peer
        && value["result"]["isFriend"] == true
        && value["result"]["blocked"] == false
}
fn cancelled() -> io::Error {
    io::Error::new(
        io::ErrorKind::Interrupted,
        "Xbox Party operation was cancelled",
    )
}
fn check(deadline: Instant, stop: &impl Fn() -> bool) -> io::Result<()> {
    if stop() {
        return Err(cancelled());
    }
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Xbox Party request timed out",
        ));
    }
    Ok(())
}

fn exchange(
    command: &mut Command,
    input: &[u8],
    deadline: Instant,
    stop: impl Fn() -> bool,
) -> io::Result<Vec<u8>> {
    check(deadline, &stop)?;
    let failure = || invalid("The pinned SDK did not confirm the Party request");
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| failure())?;
    let result = (|| {
        let mut stdin = child.stdin.take().ok_or_else(failure)?;
        let mut stdout = child.stdout.take().ok_or_else(failure)?;
        for fd in [stdin.as_raw_fd(), stdout.as_raw_fd()] {
            fcntl(fd, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
        }
        let mut written = 0;
        // The fixed CLI reads its bounded request until EOF before producing any output.
        while written < input.len() {
            check(deadline, &stop)?;
            match stdin.write(&input[written..]) {
                Ok(n) if n > 0 => written += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(TICK),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                _ => return Err(failure()),
            }
        }
        drop(stdin);
        let mut out = Vec::new();
        let mut buffer = [0; 8192];
        let mut eof = false;
        loop {
            check(deadline, &stop)?;
            if !eof {
                match stdout.read(&mut buffer) {
                    Ok(0) => eof = true,
                    Ok(n) if out.len() + n <= MAX_REPLY => {
                        out.extend_from_slice(&buffer[..n]);
                        continue;
                    }
                    Ok(_) => return Err(failure()),
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) =>
                    {
                        ()
                    }
                    Err(_) => return Err(failure()),
                }
            }
            if let Some(status) = child.try_wait()? {
                if !status.success() {
                    return Err(failure());
                }
                if eof {
                    return Ok(out);
                }
            }
            thread::sleep(TICK);
        }
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    result
}

pub(crate) struct Service {
    profile: PathBuf,
    owner: String,
    cli: File,
}
impl Service {
    pub(crate) fn new(profile: &Path, owner: &str) -> io::Result<Self> {
        if owner.is_empty()
            || owner.len() > 128
            || owner.trim() != owner
            || owner.chars().any(char::is_control)
        {
            return Err(invalid("Invalid Xbox Party account scope"));
        }
        let cli = core_account::cli(fs::metadata("/proc/self")?.uid())?;
        Ok(Self {
            profile: profile.to_owned(),
            owner: owner.into(),
            cli,
        })
    }
    fn request(
        &self,
        operation: &str,
        mut fields: Value,
        limit: Duration,
        stop: impl Fn() -> bool,
    ) -> io::Result<Value> {
        fields["operation"] = operation.into();
        fields["account"] = self.owner.as_str().into();
        let input = fields.to_string();
        if input.len() > 160 * 1024 {
            return Err(invalid("Xbox Party request is too large"));
        }
        let mut child = core_account::portable_command(&self.profile, &self.cli);
        child.args(["native-social", "party"]);
        let bytes = exchange(
            &mut child,
            input.as_bytes(),
            Instant::now() + limit.min(SDK_LIMIT),
            stop,
        )?;
        envelope(&bytes, &self.owner, operation)
    }
    pub(crate) fn create(
        &self,
        offer: &str,
        identity: &Identity,
        revoked: impl Fn() -> bool,
    ) -> io::Result<Document> {
        Document::parse(&self.request(
            "create",
            create_fields(offer, identity)?,
            SDK_LIMIT,
            revoked,
        )?)
    }
    pub(crate) fn invitation(
        &self,
        key: &str,
        xuid: &str,
        stop: impl Fn() -> bool,
    ) -> io::Result<core_social::PartyInvite> {
        if !valid_selection(key) || !core_social::xuid(xuid) {
            return Err(invalid("Choose a current Xbox Party invitation"));
        }
        let active = self.request("active", json!({}), Duration::from_secs(8), &stop)?;
        if !active_ids(&active)?.is_empty() {
            return Err(invalid(
                "Leave the current Xbox Party before accepting an invitation",
            ));
        }
        let mut child = core_account::portable_command(&self.profile, &self.cli);
        child.args(["native-social", "invites"]);
        let bytes = exchange(
            &mut child,
            b"",
            Instant::now() + Duration::from_secs(8),
            stop,
        )?;
        accept_selection(
            &bytes,
            &self.owner,
            xuid,
            key,
            chrono::Utc::now().timestamp_millis(),
        )
    }
    pub(crate) fn accept(
        &self,
        invite: &core_social::PartyInvite,
        offer: &str,
        identity: &Identity,
        revoked: impl Fn() -> bool,
    ) -> io::Result<Document> {
        if invite.expires <= chrono::Utc::now().timestamp_millis() {
            return Err(invalid("The Xbox Party invitation expired"));
        }
        let mut fields = create_fields(offer, identity)?;
        fields["inviteId"] = invite.handle.as_str().into();
        Document::parse(&self.request("accept-invite", fields, SDK_LIMIT, revoked)?)
    }
    pub(crate) fn invite(
        &self,
        id: &PartyId,
        peer: &str,
        stop: impl Fn() -> bool,
    ) -> io::Result<()> {
        if !core_social::xuid(peer) {
            return Err(invalid("Choose an Xbox friend"));
        }
        let mut child = core_account::portable_command(&self.profile, &self.cli);
        child.args(["native-social", "people"]);
        let input =
            json!({"operation":"relationship","account":self.owner,"target":peer}).to_string();
        let bytes = exchange(
            &mut child,
            input.as_bytes(),
            Instant::now() + Duration::from_secs(8),
            &stop,
        )?;
        if !inviteable_friend(&bytes, &self.owner, peer) {
            return Err(invalid(
                "The selected player is not a confirmed Xbox friend",
            ));
        }
        let result = self.request(
            "invite",
            json!({"partyId":id.as_str(),"xuid":peer}),
            Duration::from_secs(8),
            stop,
        )?;
        if result["success"] != true {
            return Err(invalid("Xbox did not confirm the Party invitation"));
        }
        Ok(())
    }
    pub(crate) fn existing(&self, key: &str, stop: impl Fn() -> bool) -> io::Result<PartyId> {
        if !valid_selection(key) {
            return Err(invalid("Choose a current Xbox Party"));
        }
        let result = self.request("active", json!({}), Duration::from_secs(8), stop)?;
        existing_selection(active_ids(&result)?, key)
    }
    pub(crate) fn join(
        &self,
        id: &PartyId,
        offer: &str,
        identity: &Identity,
        revoked: impl Fn() -> bool,
    ) -> io::Result<Document> {
        let mut fields = create_fields(offer, identity)?;
        fields["partyId"] = id.as_str().into();
        let doc = Document::parse(&self.request("join", fields, SDK_LIMIT, revoked)?)?;
        if doc.id != *id {
            return Err(invalid("Xbox returned a different Party"));
        }
        Ok(doc)
    }
    pub(crate) fn get(
        &self,
        id: &PartyId,
        limit: Duration,
        stop: impl Fn() -> bool,
    ) -> io::Result<Document> {
        let doc =
            Document::parse(&self.request("get", json!({"partyId":id.as_str()}), limit, stop)?)?;
        if doc.id != *id {
            return Err(invalid("Xbox returned a different Party"));
        }
        Ok(doc)
    }
    pub(crate) fn voice_allowed(&self, xuid: &str, stop: impl Fn() -> bool) -> io::Result<bool> {
        if !core_social::xuid(xuid) {
            return Err(invalid("Invalid Xbox voice-policy player"));
        }
        let reply = self.request(
            "voice-policy",
            json!({"xuid":xuid}),
            Duration::from_secs(8),
            stop,
        )?;
        reply["isAllowed"]
            .as_bool()
            .ok_or_else(|| invalid("Xbox did not confirm the voice policy"))
    }
    pub(crate) fn leave(&self, id: &PartyId, revoked: impl Fn() -> bool) -> io::Result<()> {
        let reply = self.request("leave", json!({"partyId":id.as_str()}), SDK_LIMIT, revoked)?;
        if reply["success"] != true {
            return Err(invalid("Xbox did not confirm leaving the Party"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn party_invitation_revalidates_account_recipient_expiry_and_the_same_private_handle() {
        let mut inbox = json!({"schema":1,"kind":"invites","account":"player","recipient":"42","items":[
            {"id":"notice","kind":"party","gamertag":"Friend","sender":"43","handle":"server-handle","handleType":"mpsd","expiration":"2030-01-01T00:00:00Z"}
        ]});
        let key = core_social::party_invites(&inbox, 0, Some("42")).unwrap()[0]
            .selection
            .clone();
        let pick = |v: &Value, owner, recipient, now| {
            accept_selection(v.to_string().as_bytes(), owner, recipient, &key, now)
        };
        assert_eq!(
            pick(&inbox, "player", "42", 0).unwrap().handle.as_str(),
            "server-handle"
        );
        assert!(pick(&inbox, "other", "42", 0).is_err());
        assert!(pick(&inbox, "player", "44", 0).is_err());
        assert!(pick(&inbox, "player", "42", i64::MAX).is_err());
        inbox["items"][0]["handle"] = "new-server-handle".into();
        assert!(pick(&inbox, "player", "42", 0).is_err());
        inbox["items"][0]["kind"] = "game".into();
        assert!(pick(&inbox, "player", "42", 0).is_err());
    }

    #[test]
    fn party_invite_requires_confirmed_friendship_and_same_account_on_the_sdk_reply() {
        let mut reply = json!({"schema":1,"kind":"people","account":"player","operation":"relationship","result":{"xuid":"43","isFriend":true,"blocked":false}});
        let check =
            |r: &Value, owner, peer| inviteable_friend(r.to_string().as_bytes(), owner, peer);
        assert!(check(&reply, "player", "43"));
        assert!(!check(&reply, "other", "43"));
        assert!(!check(&reply, "player", "44"));
        reply["result"]["blocked"] = true.into();
        assert!(!check(&reply, "player", "43"));
        reply["result"]["blocked"] = false.into();
        reply["result"]["isFriend"] = false.into();
        assert!(!check(&reply, "player", "43"));
    }

    #[test]
    fn party_existing_selection_resolves_only_the_exact_id_on_the_fresh_active_list() {
        let old = active_ids(&json!({"ids":["same-party","left-party"]})).unwrap();
        let (same, stale) = (old[0].selection(), old[1].selection());
        let current = active_ids(&json!({"ids":["new-party","same-party"]})).unwrap();
        assert_eq!(
            existing_selection(current.clone(), &same).unwrap().as_str(),
            "same-party"
        );
        assert!(existing_selection(current.clone(), &stale).is_err());
        assert!(
            existing_selection(current, "same-party").is_err(),
            "a backend ID is not a UI selection"
        );
        assert!(active_ids(&json!({"ids":["same-party","same-party"]})).is_err());
        assert!(active_ids(&json!({"ids":["../same-party"]})).is_err());
    }

    #[test]
    fn party_service_validates_the_real_sdk_envelope_and_retains_no_foreign_fields() {
        let value = json!({"schema":1,"kind":"party","account":"player","operation":"create","result":{
            "id":"new-session","owner":"42","members":[{"xuid":"42","role":"owner","token":"inert"}],
            "changeNumber":1,"transportResponse":null}});
        let check = |v: &Value, owner, op| envelope(v.to_string().as_bytes(), owner, op);
        let doc = Document::parse(&check(&value, "player", "create").unwrap()).unwrap();
        assert_eq!(doc.id.as_str(), "new-session");
        assert!(doc.has_member("42") && !doc.has_member("43"));
        assert_eq!(doc.members[0].role.as_deref(), Some("owner"));
        assert!(check(&value, "another-player", "create").is_err());
        assert!(check(&value, "player", "leave").is_err());
        let mut duplicate = value.clone();
        duplicate["result"]["members"]
            .as_array_mut()
            .unwrap()
            .push(json!({"xuid":"42"}));
        assert!(Document::parse(&check(&duplicate, "player", "create").unwrap()).is_err());
        let fields = create_fields(
            "v=0\r\ns=-\r\n",
            &Identity {
                xuid: "42".into(),
                connection_id: "connection".into(),
                server_nonce: "nonce".into(),
            },
        )
        .unwrap();
        let offer: Value = serde_json::from_str(fields["offer"].as_str().unwrap()).unwrap();
        assert_eq!(fields["connectionId"], "connection");
        assert_eq!(fields["serverNonce"], "nonce");
        assert_eq!(offer["messageType"], "transportConnectionRequestMessage");
        assert_eq!(
            offer["configuration"]["control"],
            json!({"minVersion":1,"maxVersion":1})
        );
        assert!(offer["cv"].as_str().unwrap().ends_with(".0"));
    }

    #[test]
    fn party_service_writes_private_input_to_an_owned_child_and_rejects_unconfirmed_exit() {
        let input =
            json!({"operation":"leave","account":"fixture-player","partyId":"fixture-owned"})
                .to_string();
        // Child returns exactly what it got on stdin; no profile, SDK, shell interpolation or network.
        let command = || {
            let mut cmd = Command::new("/bin/sh");
            cmd.env_clear().args(["-c", "exec /bin/cat"]);
            cmd
        };
        let deadline = || Instant::now() + Duration::from_secs(2);
        let output = exchange(&mut command(), input.as_bytes(), deadline(), || false).unwrap();
        assert_eq!(output, input.as_bytes());
        assert_eq!(
            exchange(&mut command(), input.as_bytes(), deadline(), || true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        let mut uncertain = Command::new("/bin/sh");
        uncertain.env_clear().args(["-c", "/bin/cat; exit 1"]);
        assert!(exchange(&mut uncertain, input.as_bytes(), deadline(), || false).is_err());
    }
}
