//! Private, account-bound transport to the existing native Xbox social SDK.
//! One owned helper keeps its HTTP/XSTS session. Messages stay on private stdin.
use crate::{core::invalid, core_account, social_relationship as relationship};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
pub(crate) const PARTY_ACTIVE: &str = "xbox-party-active";
pub(crate) const PARTY_INVITES: &str = "xbox-invites";
/// Private worker identifier, never used for a renderer request.
pub(crate) const GAME_INBOX: &str = "internal-game-invite-inbox";
pub(crate) const GAME_INBOX_PREVIEW: &str = "xbox-game-invite-inbox";
// The visible inbox and the in-game poll share this account-scoped cache.
// A successful background poll must not repeatedly hit an older snapshot.
pub(crate) const INBOX_FRESHNESS: Duration = Duration::from_secs(6);
pub(crate) const METHODS: &[&str] = &[
    "xbox-social-friends",
    "xbox-social-inbox",
    "xbox-social-conversation",
    "xbox-social-send",
    "xbox-social-profile",
    "xbox-social-people",
    relationship::READ,
    relationship::CHANGE,
    PARTY_ACTIVE,
    PARTY_INVITES,
    GAME_INBOX_PREVIEW,
];
pub(crate) fn xuid(value: &str) -> bool {
    !value.starts_with('0')
        && !value.is_empty()
        && value.len() <= 20
        && value.bytes().all(|c| c.is_ascii_digit())
        && value.parse::<u64>().is_ok_and(|v| v > 0)
}
fn string(value: &Value, limit: usize) -> io::Result<String> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= limit && !s.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(|| invalid("Invalid Xbox social input"))
}
struct Operation {
    args: Vec<String>,
    input: Option<String>,
    kind: String,
    peer: Option<String>,
    sent: bool,
    people_operation: Option<String>,
    relationship: bool,
}
fn operation(owner: &str, method: &str, args: &[Value]) -> io::Result<Operation> {
    let mut op = Operation {
        args: Vec::new(),
        input: None,
        kind: String::new(),
        peer: None,
        sent: false,
        people_operation: None,
        relationship: false,
    };
    match (method, args) {
        ("xbox-social-friends", []) => {
            op.args.push("friends".into());
            op.kind = "friends".into();
        }
        ("xbox-social-inbox", []) => {
            op.args.push("inbox".into());
            op.kind = "inbox".into();
        }
        (PARTY_INVITES | GAME_INBOX_PREVIEW, []) => {
            op.args.push("invites".into());
            op.kind = if method == PARTY_INVITES { "invites" } else { "game-invite-preview" }.into();
        }
        (PARTY_ACTIVE, []) => {
            op.args.push("party".into());
            op.kind = "party".into();
            op.input = Some(json!({"account":owner,"operation":"active"}).to_string());
        }
        ("xbox-social-conversation", [peer]) => {
            let peer = string(peer, 20)?;
            if !xuid(&peer) {
                return Err(invalid("Choose an Xbox player"));
            }
            op.args = vec!["conversation".into(), peer.clone()];
            op.kind = "conversation".into();
            op.peer = Some(peer);
        }
        ("xbox-social-profile", [peer]) => {
            let peer = string(peer, 20)?;
            if peer != "me" && !xuid(&peer) {
                return Err(invalid("Choose an Xbox player"));
            }
            op.args = vec!["profile".into(), peer.clone()];
            op.kind = "profile".into();
            op.peer = Some(peer);
        }
        ("xbox-social-send", [account, peer, text]) => {
            if account.as_str() != Some(owner) {
                return Err(invalid("The Xbox account changed. Open Social again."));
            }
            let peer = string(peer, 20)?;
            let text = text
                .as_str()
                .filter(|s| {
                    !s.trim().is_empty()
                        && s.chars().count() <= 256
                        && !s
                            .chars()
                            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
                })
                .ok_or_else(|| invalid("Enter a message of 1–256 characters"))?;
            if !xuid(&peer) {
                return Err(invalid("Choose an Xbox player"));
            }
            op.args.push("send-message".into());
            op.input = Some(json!({"account":owner,"xuid":peer,"text":text}).to_string());
            op.kind = "sent".into();
            op.sent = true;
        }
        (relationship::READ, [peer]) => {
            let peer = string(peer, 20)?;
            if !xuid(&peer) {
                return Err(invalid("Choose an Xbox player"));
            }
            op.people(owner, "relationship", &peer, false);
        }
        (relationship::CHANGE, [account, peer, action]) => {
            if account.as_str() != Some(owner) {
                return Err(invalid("The Xbox account changed. Open Social again."));
            }
            let peer = string(peer, 20)?;
            let action = action
                .as_str()
                .and_then(relationship::Action::parse)
                .ok_or_else(|| invalid("Unknown Xbox player action"))?;
            if !xuid(&peer) {
                return Err(invalid("Choose an Xbox player"));
            }
            op.people(owner, action.key(), &peer, true);
        }
        ("xbox-social-people", [kind, value]) => {
            let kind = string(kind, 32)?;
            let mut input = json!({"account":owner,"operation":kind});
            match kind.as_str() {
                "search" => {
                    let query = string(value, 256)?;
                    if query.chars().count() > 64 {
                        return Err(invalid("Xbox search is limited to 64 characters"));
                    }
                    input["query"] = query.into();
                }
                "recent" | "suggested" | "blocked" | "received-requests" | "sent-requests" => {
                    if !value.is_null() && value.as_str() != Some("") {
                        return Err(invalid("Invalid people request"));
                    }
                }
                "profile" | "games" => {
                    let peer = string(value, 20)?;
                    if !xuid(&peer) && peer != "me" {
                        return Err(invalid("Choose an Xbox player"));
                    }
                    input["xuid"] = peer.into();
                }
                _ => return Err(invalid("Invalid Xbox people operation")),
            }
            op.args.push("people".into());
            op.input = Some(input.to_string());
            op.kind = "people".into();
            op.people_operation = Some(kind.clone());
            if kind=="games" {op.peer=value.as_str().map(str::to_owned);}
        }
        _ => return Err(invalid("Invalid Xbox social request")),
    }
    Ok(op)
}
impl Operation {
    fn own_history(&self)->bool {
        !self.sent && self.kind=="people" && self.people_operation.as_deref()==Some("games") && self.peer.as_deref()==Some("me")
    }
    fn people(&mut self, owner: &str, action: &str, peer: &str, write: bool) {
        self.args.push("people".into());
        self.kind = "people".into();
        self.people_operation = Some(action.into());
        self.input = Some(json!({"account":owner,"operation":action,"xuid":peer}).to_string());
        self.peer = Some(peer.into());
        self.relationship = true;
        self.sent = write;
    }
}
fn clean_message(raw: &Value, peer: Option<&str>) -> io::Result<Value> {
    let id = string(&raw["id"], 256)?;
    let sender = string(&raw["sender"], 20)?;
    let mine = raw["mine"]
        .as_bool()
        .ok_or_else(|| invalid("Invalid Xbox message"))?;
    let hidden = raw["hidden"]
        .as_bool()
        .ok_or_else(|| invalid("Invalid Xbox message"))?;
    if sender != "0" && !xuid(&sender) {
        return Err(invalid("Invalid Xbox sender"));
    }
    if let Some(peer) = peer {
        if sender == "0" || (mine && sender == peer) || (!mine && sender != peer) {
            return Err(invalid("Xbox returned a different conversation"));
        }
    }
    let date = raw["timestamp"]
        .as_str()
        .filter(|s| s.len() <= 64 && chrono::DateTime::parse_from_rfc3339(s).is_ok());
    if peer.is_some() && date.is_none() {
        return Err(invalid("Invalid Xbox message date"));
    }
    let text = if hidden {
        ""
    } else {
        raw["text"]
            .as_str()
            .filter(|s| {
                s.len() <= 64 * 1024
                    && !s
                        .chars()
                        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
            })
            .ok_or_else(|| invalid("Invalid Xbox message"))?
    };
    Ok(json!({"id":id,"sender":sender,"timestamp":date,"text":text,"hidden":hidden,"mine":mine}))
}
fn people_list(page: &Value) -> io::Result<Value> {
    let error = || invalid("Invalid Xbox people list response");
    let rows = page["items"]
        .as_array()
        .filter(|rows| rows.len() <= 100)
        .ok_or_else(error)?;
    let truncated = page["truncated"].as_bool().ok_or_else(error)?;
    let mut cleaned = Vec::with_capacity(rows.len());
    let mut seen = HashSet::new();
    for row in rows {
        let id = row["xuid"]
            .as_str()
            .filter(|id| xuid(id) && seen.insert(*id))
            .ok_or_else(error)?;
        let name = string(&row["gamertag"], 256)?;
        let optional_text = |key: &str| string(&row[key], 1024).ok().unwrap_or_default();
        cleaned.push(
            json!({"xuid":id,"gamertag":name,"online":row["online"]==true,
            "avatarUrl":row["avatarUrl"].as_str().filter(|url| crate::images::is_allowed(url)),
            "presence":optional_text("presence"),"reason":optional_text("reason")}),
        );
    }
    Ok(json!({"items":cleaned,"truncated":truncated}))
}
fn invite_time(value: &Value) -> Option<i64> {
    let date = value.as_str().filter(|s| s.len() <= 128 && s.is_ascii())?;
    chrono::DateTime::parse_from_rfc3339(date)
        .map(|dt| dt.timestamp_millis())
        .ok()
        .or_else(|| {
            let utc = chrono::NaiveDateTime::parse_from_str(date, "%m/%d/%Y %I:%M:%S %p").ok()?.and_utc();
            ((100..=9999).contains(&chrono::Datelike::year(&utc))).then(|| utc.timestamp_millis())
        })
}

pub(crate) struct PartyInvite {
    pub(crate) selection:String,
    pub(crate) handle:crate::core_party_service::PartyId,
    pub(crate) expires:i64,
    gamertag:String,
    sent:Option<i64>,
}

pub(crate) fn party_invites(raw:&Value, now:i64, expected_xuid:Option<&str>)->io::Result<Vec<PartyInvite>> {
    use sha2::{Digest,Sha256};
    use crate::core_party_service::PartyId;
    let error=||invalid("Invalid Xbox Party invitation inbox");
    let recipient=raw["recipient"].as_str().filter(|id|xuid(id)&&expected_xuid.is_none_or(|expected|expected==*id)).ok_or_else(error)?;
    let rows=raw["items"].as_array().filter(|rows|rows.len()<=100).ok_or_else(error)?;
    let mut seen=HashSet::new();let mut visible=Vec::new();
    for row in rows.iter().filter(|row|row["kind"]=="party") {
        let expires=invite_time(&row["expiration"]).ok_or_else(error)?;
        if expires<=now {continue;}
        let id=string(&row["id"],256)?;
        let handle=(row["handleType"]=="mpsd").then(||PartyId::parse(&row["handle"])).flatten().ok_or_else(error)?;
        let sender=row["sender"].as_str().filter(|s|xuid(s)&&*s!=recipient).ok_or_else(error)?;
        if !seen.insert(id.clone()) {return Err(error());}
        let gamertag=string(&row["gamertag"],256)?;
        let sent=if row["timestamp"].is_null(){None}else{Some(invite_time(&row["timestamp"]).ok_or_else(error)?)};
        let mut hash=Sha256::new();hash.update(b"nexus.party-invite.v1\0");
        hash.update(json!([recipient,id,handle.as_str(),expires,sender]).to_string());
        visible.push(PartyInvite{selection:format!("{:x}",hash.finalize()),handle,expires,gamertag,sent});
    }
    visible.sort_by_key(|row|std::cmp::Reverse(row.sent));
    Ok(visible)
}

fn project_party_invites(raw:&Value,now:i64)->io::Result<Value>{
    // Handles, original identifiers and activation information stay outside the UI.
    Ok(Value::Array(party_invites(raw,now,None)?.into_iter().map(|row|
        json!({"gamertag":row.gamertag,"expiresAt":row.expires,"selection":row.selection})).collect()))
}

fn project(raw: Value, owner: &str, op: &Operation) -> io::Result<Value> {
    let previews = op.kind == "game-invite-preview";
    let backend_kind = if previews { "invites" } else { op.kind.as_str() };
    if raw["schema"] != 1 || raw["account"] != owner || raw["kind"] != backend_kind {
        return Err(invalid("Xbox response has the wrong account or format"));
    }
    if previews {
        if !raw["recipient"].as_str().is_some_and(xuid) || raw["items"].as_array().is_none_or(|rows| rows.len() > 100) {
            return Err(invalid("Invalid game invitation inbox response"));
        }
        let wall = u64::try_from(chrono::Utc::now().timestamp_millis()).map_err(|_| invalid("Invalid invite time"))?;
        return Ok(crate::core_game_invite::mailbox_previews(&raw, wall));
    }
    if op.kind == "invites" {
        return project_party_invites(&raw, chrono::Utc::now().timestamp_millis());
    }
    if op.kind == "party" {
        let error = || invalid("Invalid active Xbox Party response");
        if raw["operation"] != "active" { return Err(error()); }
        let ids = crate::core_party_service::active_ids(&raw["result"])?;
        let choices:Vec<_> = ids.iter().map(crate::core_party_service::PartyId::selection).collect();
        return Ok(json!({"count":ids.len(),"choices":choices}));
    }
    if op.kind == "people" {
        if raw["operation"].as_str() != op.people_operation.as_deref() {
            return Err(invalid("Xbox returned a different people operation"));
        }
        if op.relationship {
            let peer = op.peer.as_deref().unwrap();
            let result = &raw["result"];
            if op.sent {
                if result["xuid"].as_str() != Some(peer) || result["success"] != true {
                    return Err(invalid("Xbox did not confirm this player action"));
                }
                return Ok(json!({"xuid":peer,"success":true}));
            }
            return relationship::Relationship::from_value(result, peer)
                .map(|r| r.value(peer))
                .ok_or_else(|| {
                    invalid("Xbox returned a different player or an incomplete relationship")
                });
        }
        if matches!(
            op.people_operation.as_deref(),
            Some("recent" | "suggested" | "blocked" | "received-requests" | "sent-requests")
        ) {
            return people_list(&raw["result"]);
        }
        return raw
            .get("result")
            .filter(|v| v.is_object())
            .cloned()
            .ok_or_else(|| invalid("Invalid Xbox people response"));
    }
    let rows = raw["items"]
        .as_array()
        .filter(|a| a.len() <= if op.kind == "friends" { 2000 } else { 100 })
        .ok_or_else(|| invalid("Invalid Xbox social response"))?;
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for raw in rows {
        let value = match op.kind.as_str() {
            "friends" | "profile" => {
                let id = string(&raw["xuid"], 20)?;
                if !xuid(&id) || !seen.insert(id.clone()) {
                    return Err(invalid("Invalid Xbox player"));
                }
                let name = string(&raw["gamertag"], 256)?;
                let avatar = raw["avatarUrl"]
                    .as_str()
                    .filter(|s| crate::images::is_allowed(s));
                if op.kind == "profile" {
                    if op.peer.as_deref().is_some_and(|p| p != "me" && p != id) {
                        return Err(invalid("Xbox returned a different profile"));
                    }
                    json!({"xuid":id,"gamertag":name,"avatarUrl":avatar,"gamerscore":raw["gamerscore"]})
                } else {
                    json!({"xuid":id,"gamertag":name,"avatarUrl":avatar,"online":raw["online"].as_bool().unwrap_or(false),"presence":raw["presence"].as_str().unwrap_or("Presence unavailable"),"favorite":raw["favorite"]==true,"inParty":raw["inParty"]==true})
                }
            }
            "inbox" => {
                let id = string(&raw["id"], 256)?;
                if !seen.insert(id.clone()) {
                    return Err(invalid("Duplicate Xbox conversation"));
                }
                let peers = raw["participants"]
                    .as_array()
                    .filter(|a| a.len() <= 100 && a.iter().all(|v| v.as_str().is_some_and(xuid)))
                    .ok_or_else(|| invalid("Invalid Xbox participants"))?;
                let last = if raw["lastMessage"].is_null() {
                    Value::Null
                } else {
                    clean_message(&raw["lastMessage"], None)?
                };
                json!({"id":id,"type":raw["type"],"participants":peers,"gamertag":raw["gamertag"].as_str().unwrap_or("Xbox player"),"unread":raw["unread"]==true,"lastMessage":last})
            }
            "conversation" => {
                let value = clean_message(raw, op.peer.as_deref())?;
                if !seen.insert(value["id"].as_str().unwrap().to_owned()) {
                    return Err(invalid("Duplicate Xbox message"));
                }
                value
            }
            "sent" => json!({"id":string(&raw["id"],256)?}),
            _ => return Err(invalid("Invalid Xbox social result")),
        };
        result.push(value);
    }
    if op.kind == "profile" || op.sent {
        if result.len() != 1 {
            return Err(invalid("Xbox did not confirm this request"));
        }
        return Ok(result.remove(0));
    }
    Ok(Value::Array(result))
}
struct Job {
    id: String,
    game_operation: Option<String>,
    owner: String,
    op: Operation,
}
pub(crate) struct Reply {
    pub id: String,
    pub game_operation: Option<String>,
    pub owner: String,
    pub result: io::Result<Value>,
    pub sent: bool,
    pub relationship: bool,
}
struct Session {
    owner: String,
    tx: SyncSender<Job>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
fn line(stdout: &mut ChildStdout, stop: &AtomicBool, sent: bool) -> io::Result<Value> {
    let deadline = Instant::now() + Duration::from_secs(if sent { 61 } else { 51 });
    let mut raw = Vec::new();
    let mut buffer = [0u8; 32 * 1024];
    loop {
        if (!sent && stop.load(Ordering::Relaxed)) || Instant::now() >= deadline {
            return Err(invalid("Xbox social request did not finish"));
        }
        match stdout.read(&mut buffer) {
            Ok(0) => return Err(invalid("Xbox social helper disconnected")),
            Ok(count) => {
                raw.extend_from_slice(&buffer[..count]);
                if raw.len() > 8_000_000 {
                    return Err(invalid("Xbox social response is too large"));
                }
                if raw.contains(&b'\n') {
                    return serde_json::from_slice(&raw)
                        .map_err(|_| invalid("Invalid Xbox social reply"));
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                thread::sleep(Duration::from_millis(8))
            }
            Err(error) => return Err(error),
        }
    }
}
fn exchange(
    stdin: &mut ChildStdin,
    stdout: &mut ChildStdout,
    sequence: u64,
    job: &Job,
    stop: &AtomicBool,
) -> io::Result<Value> {
    let raw = json!({"id":sequence,"args":job.op.args,"input":job.op.input}).to_string();
    stdin.write_all(raw.as_bytes())?;
    stdin.write_all(b"\n")?;
    stdin.flush()?;
    let reply = line(stdout, stop, job.op.sent)?;
    if reply["id"].as_u64() != Some(sequence) {
        return Err(invalid("Invalid Xbox social reply identity"));
    }
    if reply["ok"] != true {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            if job.op.sent && job.op.relationship {
                "Xbox did not confirm the player action. Refresh before trying again."
            } else if job.op.sent {
                "Message delivery could not be confirmed. Refresh before trying again."
            } else {
                "Xbox social is unavailable. Check your connection and account privacy, then retry."
            },
        ));
    }
    if job.game_operation.is_some() && job.id == GAME_INBOX {
        let result = &reply["result"];
        if job.op.kind != "invites" || result["schema"] != 1 || result["kind"] != "invites" || result["account"] != job.owner
            || !result["recipient"].as_str().is_some_and(xuid)
            || result["items"].as_array().is_none_or(|rows| rows.len() > 100) {
            return Err(invalid("Invalid private game invite response"));
        }
        // This reply stays private to Core, never serialized onto launcher IPC.
        return Ok(json!({"recipient":result["recipient"],"items":result["items"]}));
    }
    project(reply["result"].clone(), &job.owner, &job.op)
}
fn serve(
    mut child: Child,
    mut stdin: ChildStdin,
    mut stdout: ChildStdout,
    jobs: Receiver<Job>,
    replies: mpsc::Sender<Reply>,
    stop: Arc<AtomicBool>,
) {
    let mut sequence = 0u64;
    let mut waiting = VecDeque::new();
    let mut cache: HashMap<String, (Instant, Value, usize)> = HashMap::new();
    let mut cache_bytes = 0usize;
    while !stop.load(Ordering::Relaxed) {
        if waiting.is_empty() {
            match jobs.recv_timeout(Duration::from_millis(200)) {
                Ok(job) => waiting.push_back(job),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => break,
            }
        }
        while let Ok(job) = jobs.try_recv() {
            waiting.push_back(job);
        }
        let priority = waiting
            .iter()
            .position(|job| job.op.sent || job.op.kind == "conversation")
            .unwrap_or(0);
        let job = waiting.remove(priority).unwrap();
        let own_history=job.op.own_history();
        let key = format!(
            "{}:{}",
            job.op.kind,
            job.op.args.get(1).map(String::as_str).unwrap_or("")
        );
        let ttl = match job.op.kind.as_str() {
            "conversation" => Duration::from_secs(3),
            "inbox" => INBOX_FRESHNESS,
            "people" if own_history => Duration::from_secs(90),
            _ => Duration::from_secs(30),
        };
        let cacheable = job.game_operation.is_none() && (job.op.input.is_none() || own_history) && job.op.kind != "invites";
        let cached = if cacheable {
            cache
                .get(&key)
                .filter(|(at, _, _)| at.elapsed() < ttl)
                .map(|(_, value, _)| value.clone())
        } else {
            None
        };
        if job.op.sent {
            cache.clear();
            cache_bytes = 0;
        }
        let cache_hit = cached.is_some();
        let result = match cached {
            Some(value) => Ok(value),
            None => {
                sequence += 1;
                exchange(&mut stdin, &mut stdout, sequence, &job, &stop)
            }
        };
        if let Ok(value) = &result {
            if cacheable && !cache_hit {
                let bytes = serde_json::to_vec(value)
                    .map(|v| v.len())
                    .unwrap_or(8_000_001);
                if bytes <= 8_000_000 {
                    while cache.len() >= 64 || cache_bytes + bytes > 8_000_000 {
                        let Some(old) = cache
                            .iter()
                            .min_by_key(|(_, v)| v.0)
                            .map(|(key, _)| key.clone())
                        else {
                            break;
                        };
                        if let Some((_, _, size)) = cache.remove(&old) {
                            cache_bytes = cache_bytes.saturating_sub(size);
                        }
                    }
                    if let Some((_, _, size)) = cache.remove(&key) {
                        cache_bytes = cache_bytes.saturating_sub(size);
                    }
                    cache_bytes += bytes;
                    cache.insert(key, (Instant::now(), value.clone(), bytes));
                }
            }
        }
        let failed = result
            .as_ref()
            .is_err_and(|error| error.kind() != io::ErrorKind::PermissionDenied);
        let result = if job.op.sent && result.is_err() {
            Err(invalid(if job.op.relationship {
                "Xbox did not confirm the player action. Refresh before trying again."
            } else {
                "Message delivery could not be confirmed. Refresh the conversation before trying again."
            }))
        } else {
            result
        };
        let _ = replies.send(Reply {
            id: job.id,
            game_operation: job.game_operation,
            owner: job.owner,
            result,
            sent: job.op.sent,
            relationship: job.op.relationship,
        });
        if failed {
            break;
        }
    }
    stop.store(true, Ordering::Relaxed);
    drop(stdin);
    // Only this private helper is owned here; never a game, browser or GUI.
    let _ = child.kill();
    let _ = child.wait();
    while let Ok(job) = jobs.try_recv() {
        waiting.push_back(job);
    }
    for job in waiting {
        let _ = replies.send(Reply {
            id: job.id,
            game_operation: job.game_operation,
            owner: job.owner,
            result: Err(invalid(
                "Xbox social disconnected. The request was not retried.",
            )),
            sent: job.op.sent,
            relationship: job.op.relationship,
        });
    }
}
pub(crate) struct Social {
    session: Option<Session>,
    history: Option<Session>,
    writes: Option<Session>,
    game_inbox: Option<Session>,
    tx: mpsc::Sender<Reply>,
    rx: Receiver<Reply>,
    sending: Option<String>,
    pending: usize,
}
impl Default for Social {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            session: None,
            history: None,
            writes: None,
            game_inbox: None,
            tx,
            rx,
            sending: None,
            pending: 0,
        }
    }
}
impl Social {
    /// Never interrupt an in-flight Xbox action just to switch accounts.
    pub(crate) fn close_for_account_change(&mut self)->bool {
        if self.pending!=0 {return false;}
        self.session.take();
        self.history.take();
        self.writes.take();
        self.close_game_invite_inbox();
        true
    }

    pub(crate) fn submit(
        &mut self,
        profile: &Path,
        id: &str,
        owner: &str,
        method: &str,
        args: &[Value],
    ) -> io::Result<()> {
        let op = operation(owner, method, args)?;
        self.submit_job(profile, id, owner, op, None)
    }
    /// Not a renderer RPC. The game request is separate from all wire IDs.
    pub(crate) fn resolve_game_invite_identity(
        &mut self,
        profile: &Path,
        game_operation: &str,
        owner: &str,
    ) -> io::Result<()> {
        let op = operation(owner, "xbox-social-profile", &[json!("me")])?;
        self.submit_job(profile, "", owner, op, Some(game_operation.to_owned()))
    }
    pub(crate) fn read_game_invite_inbox(&mut self, profile: &Path, game_operation: &str, owner: &str) -> io::Result<()> {
        let op = operation(owner, PARTY_INVITES, &[])?;
        self.submit_job(profile, GAME_INBOX, owner, op, Some(game_operation.to_owned()))
    }
    pub(crate) fn close_game_invite_inbox(&mut self) {
        self.game_inbox.take();
    }
    fn submit_job(
        &mut self,
        profile: &Path,
        id: &str,
        owner: &str,
        op: Operation,
        game_operation: Option<String>,
    ) -> io::Result<()> {
        if op.sent && self.sending.is_some() {
            return Err(invalid("An Xbox social action is already in progress"));
        }
        let background_invites = game_operation.is_some() && id == GAME_INBOX;
        if !background_invites && self.pending >= 32 {
            return Err(invalid("Xbox social is busy. Retry shortly."));
        }
        // Mutations retain the single in-flight guard above, but never wait
        // behind read-only friend, inbox or profile refreshes.
        let session=if background_invites {&mut self.game_inbox} else if op.sent {&mut self.writes} else if op.own_history() || op.kind == "game-invite-preview" {&mut self.history} else {&mut self.session};
        if session
            .as_ref()
            .is_some_and(|s| s.owner != owner || s.stop.load(Ordering::Relaxed))
        {
            session.take();
        }
        if session.is_none() {
            let uid = fs::metadata("/proc/self")?.uid();
            let cli = core_account::cli(uid)?;
            let mut child = core_account::portable_command(profile, &cli)
                .args(["native-social", "listen"])
                .stdin(Stdio::piped())
                .spawn()?;
            let stdin = child
                .stdin
                .take()
                .ok_or_else(|| invalid("Missing private social input"))?;
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| invalid("Missing private social output"))?;
            if let Err(error) = nix::fcntl::fcntl(
                stdout.as_raw_fd(),
                nix::fcntl::FcntlArg::F_SETFL(nix::fcntl::OFlag::O_NONBLOCK),
            ) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::from(error));
            }
            let (tx, rx) = mpsc::sync_channel(32);
            let stop = Arc::new(AtomicBool::new(false));
            let captured = stop.clone();
            let replies = self.tx.clone();
            let worker = thread::spawn(move || serve(child, stdin, stdout, rx, replies, captured));
            *session = Some(Session {
                owner: owner.to_owned(),
                tx,
                stop,
                worker: Some(worker),
            });
        }
        let sent = op.sent;
        session
            .as_ref()
            .unwrap()
            .tx
            .try_send(Job {
                id: id.to_owned(),
                game_operation,
                owner: owner.to_owned(),
                op,
            })
            .map_err(|_| invalid("Xbox social is busy. Retry shortly."))?;
        if !background_invites { self.pending += 1; }
        if sent {
            self.sending = Some(id.to_owned());
        }
        Ok(())
    }
    pub(crate) fn poll(&mut self) -> Option<Reply> {
        let reply = self.rx.try_recv().ok()?;
        if !(reply.game_operation.is_some() && reply.id == GAME_INBOX) {
            self.pending = self.pending.saturating_sub(1);
        }
        if reply.game_operation.is_none() && self.sending.as_deref() == Some(reply.id.as_str()) {
            self.sending = None;
        }
        Some(reply)
    }
}

#[cfg(test)]
mod party_read_tests {
    use super::*;

    #[test]
    fn loading_speed_only_own_read_only_history_can_leave_the_social_lane() {
        let games=|peer|operation("fixture", "xbox-social-people", &[json!("games"),json!(peer)]).unwrap();
        assert!(games("me").own_history());
        assert!(!games("123").own_history());
        assert!(!operation("fixture", "xbox-social-friends", &[]).unwrap().own_history());
        assert!(!operation("fixture", "xbox-social-inbox", &[]).unwrap().own_history());
    }

    #[test]
    fn party_active_accepts_only_the_bound_read_and_never_projects_ids() {
        let op = operation("player", PARTY_ACTIVE, &[]).unwrap();
        assert_eq!(op.args, ["party"]);
        assert!(!op.sent);
        assert_eq!(serde_json::from_str::<Value>(op.input.as_ref().unwrap()).unwrap(), json!({"account":"player","operation":"active"}));
        assert!(operation("player", PARTY_ACTIVE, &[json!("leave")]).is_err());
        let envelope = |owner, verb, ids| json!({"schema":1,"kind":"party","account":owner,"operation":verb,"result":{"ids":ids}});
        let visible=project(envelope("player", "active", json!(["party-1"])), "player", &op).unwrap();
        assert_eq!(visible["count"],1);
        assert_eq!(visible["choices"].as_array().unwrap().len(),1);
        assert!(visible["choices"][0].as_str().is_some_and(crate::core_party_service::valid_selection));
        assert!(!visible.to_string().contains("party-1"));
        for raw in [envelope("other", "active", json!([])), envelope("player", "leave", json!([])),
            envelope("player", "active", json!(["x", "x"])), envelope("player", "active", json!(["../x"]))] {
            assert!(project(raw, "player", &op).is_err());
        }
    }

    #[test]
    fn party_invites_are_current_sorted_and_send_no_handles_or_game_data() {
        let op = operation("player", PARTY_INVITES, &[]).unwrap();
        assert_eq!(op.args, ["invites"]);
        assert!(!op.sent && op.input.is_none());
        assert!(operation("player", PARTY_INVITES, &[json!("other")]).is_err());
        let invite = |id, name, timestamp, expiration| json!({"id":id,"kind":"party","handle":"private-handle","handleType":"mpsd",
            "sender":"123","gamertag":name,"expiration":expiration,"timestamp":timestamp,"activationInfo":"private-activation"});
        let now = invite_time(&json!("2099-01-02T00:00:00Z")).unwrap();
        let later = "2099-01-03T04:05:06Z";
        let first = invite("one", "First", "2099-01-01T06:00:00Z", "1/3/2099 4:05:06 AM");
        let second = invite("two", "Second", "2099-01-01T10:00:00+02:00", later);
        let raw = json!({"schema":1,"kind":"invites","account":"player","recipient":"456","items":[
            first, {"kind":"game","handle":"game-handle"}, second,
            invite("expired", "Expired", "2099-01-01T00:00:00Z", "2099-01-02T00:00:00Z")
        ]});
        let expires = invite_time(&json!(later)).unwrap();
        let visible=project_party_invites(&raw,now).unwrap();
        assert_eq!(visible.as_array().unwrap().len(),2);
        assert_eq!(visible[0]["gamertag"],"Second");assert_eq!(visible[1]["gamertag"],"First");
        assert_eq!(visible[0]["expiresAt"],expires);assert_eq!(visible[1]["expiresAt"],expires);
        assert_ne!(visible[0]["selection"],visible[1]["selection"]);
        assert!(!visible.to_string().contains("private-handle")&&!visible.to_string().contains("private-activation"));
        assert!(project(raw.clone(), "other", &op).is_err());
        assert!(invite_time(&json!("2/30/2099 4:05:06 AM")).is_none());
        for (field, value) in [("sender", json!("456")), ("handle", json!("https://example.test/")), ("handleType", json!("activity"))] {
            let mut bad = raw.clone();
            bad["items"][0][field] = value;
            assert!(project_party_invites(&bad, now).is_err());
        }
    }
}

#[cfg(test)]
mod relationship_tests {
    use super::*;
    #[test]
    fn people_lists_prepare_and_validate_the_existing_private_helper_contract() {
        let person = json!({"xuid":"7","gamertag":"Fixture","presence":"Offline","reason":"Played before","unknown":"not projected"});
        for kind in [
            "recent",
            "suggested",
            "blocked",
            "received-requests",
            "sent-requests",
        ] {
            let op =
                operation("account", "xbox-social-people", &[json!(kind), Value::Null]).unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(op.input.as_ref().unwrap()).unwrap(),
                json!({"account":"account","operation":kind})
            );
            let envelope = |account: &str, event: &str, result: Value| json!({"schema":1,"kind":"people","account":account,"operation":event,"result":result});
            let page = json!({"items":[person.clone()],"truncated":true});
            let projected =
                project(envelope("account", kind, page.clone()), "account", &op).unwrap();
            assert_eq!(projected["items"][0]["xuid"], "7");
            assert_eq!(projected["items"][0]["reason"], "Played before");
            assert!(projected["items"][0].get("unknown").is_none());
            assert_eq!(projected["truncated"], true);
            assert!(project(envelope("old-account", kind, page.clone()), "account", &op).is_err());
            assert!(project(envelope("account", "search", page), "account", &op).is_err());
            assert!(project(
                envelope(
                    "account",
                    kind,
                    json!({"items":[person.clone(), person.clone()],"truncated":false})
                ),
                "account",
                &op
            )
            .is_err());
        }
    }

    #[test]
    fn social_relationship_validates_account_peer_action_and_exact_helper_reply() {
        let read = operation("current-player", relationship::READ, &[json!("42")]).unwrap();
        assert_eq!(serde_json::from_str::<Value>(read.input.as_deref().unwrap()).unwrap(), json!({"account":"current-player","operation":"relationship","xuid":"42"}));
        let state = json!({"xuid":"42","isFriend":true,"isFollowing":true,"isFollower":true,"favorite":false,"blocked":false,"requestState":"none","secret":"should be discarded"});
        let reply = |operation, account, result| json!({"schema":1,"kind":"people","account":account,"operation":operation,"result":result});
        let actual = project(reply("relationship", "current-player", state.clone()), "current-player", &read).unwrap();
        assert!(actual["secret"].is_null());
        for (operation, account, result) in [("games", "current-player", state.clone()), ("relationship", "previous-player", state.clone()), ("relationship", "current-player", json!({"xuid":"43"}))] {
            assert!(project(reply(operation, account, result), "current-player", &read).is_err());
        }
        for args in [json!(["other","42","block"]), json!(["current-player","me","block"]), json!(["current-player","042","block"]), json!(["current-player","42","invent-action"])] {
            assert!(operation("current-player", relationship::CHANGE, args.as_array().unwrap()).is_err());
        }
        assert!(operation("current-player", "xbox-social-people", &[json!("block"), json!("42")]).is_err());
        for action in relationship::Action::ALL {
            let write = operation("current-player", relationship::CHANGE, &[json!("current-player"), json!("42"), json!(action.key())]).unwrap();
            assert!(write.sent && write.relationship);
            assert!(project(reply(action.key(), "current-player", json!({"xuid":"42","success":true})),"current-player",&write).is_ok());
            assert!(project(reply(action.key(), "current-player", json!({"xuid":"42","success":false})),"current-player",&write).is_err());
            assert!(project(reply(action.key(), "current-player", json!({"xuid":"43","success":true})),"current-player",&write).is_err());
        }
    }

    #[test]
    fn social_relationship_options_match_the_old_launcher_without_guessing_state() {
        use relationship::Action::*;
        let get = |is_friend, favorite, blocked, state| {
            relationship::Relationship::from_value(&json!({"xuid":"42","isFriend":is_friend,"isFollowing":false,"isFollower":false,"favorite":favorite,"blocked":blocked,"requestState":state}), "42").unwrap().options()
        };
        assert_eq!(get(true,true,true,"none"), [Unblock]);
        assert_eq!(get(true,false,false,"none"), [Favorite,Remove,Block]);
        assert_eq!(get(true,true,false,"none"), [Unfavorite,Remove,Block]);
        assert_eq!(get(false,false,false,"incoming"), [Accept,Decline,Block]);
        assert_eq!(get(false,false,false,"outgoing"), [Withdraw,Block]);
        assert_eq!(get(false,false,false,"none"), [Request,Block]);
        assert_eq!(get(false,false,false,"unknown"), [Block]);
        assert_eq!(relationship::Action::ALL.into_iter().filter(|a| a.confirm()).collect::<Vec<_>>(), [Remove,Block]);
    }
}
