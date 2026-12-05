//! Private, launch-scoped invitation capabilities. The projection has no URI.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DAY_MS: u64 = 86_400_000;
const MAX_ACTIVE: usize = 32;
const MAX_TRACKED: usize = 128;

pub(crate) fn valid_id(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

pub(super) fn wall_millis() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis()
        .try_into()
        .ok()
}

enum Capability {
    Mpsd([u8; 32]),
    Activity([u8; 32]),
}

// Identity of the underlying accept capability, independent of display ID or
// query encoding. Retired entries retain only this digest, not the URI.
fn capability(text: &str, receiver: &str) -> Option<(Capability, String)> {
    if text.len() > 4096 || text.bytes().any(|b| b <= b' ' || b == 0x7f) || text.contains('#') {
        return None;
    }
    let (scheme, rest) = text.split_once("://")?;
    let (authority, _) = rest.split_once('?')?;
    if !scheme.eq_ignore_ascii_case("ms-xbl-multiplayer") {
        return None;
    }
    let handle = authority.eq_ignore_ascii_case("inviteHandleAccept");
    if !handle && !authority.eq_ignore_ascii_case("inviteAccept") {
        return None;
    }
    let uri = url::Url::parse(text).ok()?;
    let allowed = if handle {
        &["handle", "invitedXuid", "senderXuid", "context"][..]
    } else {
        &["invitedUser", "sender", "connectionString"][..]
    };
    let mut values = std::collections::HashMap::new();
    for (key, value) in uri.query_pairs() {
        if !allowed.contains(&key.as_ref())
            || value.bytes().any(|b| b < b' ' || b == 0x7f)
            || values.insert(key, value).is_some()
        {
            return None;
        }
    }
    let get = |key| values.get(key).map_or("", |value| value.as_ref());
    if handle {
        if !valid_id(get("handle")) || get("invitedXuid") != receiver
            || !crate::core_social::xuid(get("senderXuid"))
        {
            return None;
        }
        let mut hash = Sha256::new();
        hash.update(b"nexus-mpsd-invite-v1\0");
        hash.update(get("handle").to_ascii_lowercase());
        Some((Capability::Mpsd(hash.finalize().into()), get("senderXuid").into()))
    } else {
        // A connection identifies a lobby. Collapse repeated offers from the
        // same player to that lobby, whether from the runtime or the mailbox.
        if get("invitedUser") != receiver || !crate::core_social::xuid(get("sender"))
            || get("connectionString").is_empty() {
            return None;
        }
        let mut hash = Sha256::new();
        hash.update(b"nexus-mpa-invite-v1\0");
        hash.update(get("sender"));
        hash.update(b"\0");
        hash.update(get("connectionString"));
        Some((Capability::Activity(hash.finalize().into()), get("sender").into()))
    }
}

enum Phase {
    Offered { sender: String, uri: String },
    Queued { sequence: u64, uri: String },
    Retired,
}
struct Entry {
    key: String,
    capability: Option<[u8; 32]>,
    activity: Option<[u8; 32]>,
    sender_xuid: String,
    expires: u64,
    deadline: Instant,
    phase: Phase,
}
#[derive(Default)]
pub(super) struct Incoming(Vec<Entry>);
impl Incoming {
    pub(super) fn expire(&mut self, now: Instant) {
        // Keep a consumed or revoked MPSD handle for this launch, even if a
        // later notification claims a different expiry. Storage stays bounded.
        self.0.retain(|entry| {
            entry.deadline > now
                || entry.capability.is_some() && matches!(entry.phase, Phase::Retired)
        });
    }

    pub(super) fn revoke(&mut self) {
        for entry in &mut self.0 {
            entry.phase = Phase::Retired;
        }
    }

    pub(super) fn offer(
        &mut self,
        args: &[&str],
        receiver: &str,
        now: Instant,
        wall_ms: u64,
    ) -> bool {
        self.expire(now);
        let [key, uri, sender, expires] = args else {
            return false;
        };
        let Some(expires) = super::decimal::<u64>(expires, 16) else {
            return false;
        };
        let Some(remaining) = expires
            .checked_sub(wall_ms)
            .filter(|ms| (1..=DAY_MS).contains(ms))
        else {
            return false;
        };
        let Some((parsed, sender_xuid)) = capability(uri, receiver) else { return false };
        let (capability, activity) = match parsed {
            Capability::Mpsd(hash) => (Some(hash), None),
            Capability::Activity(hash) => (None, Some(hash)),
        };
        if !valid_id(key)
            || sender.encode_utf16().count() > 128
            || sender.bytes().any(|b| b < b' ' || b == 0x7f)
        {
            return false;
        }
        // A retransmission can have a different UI identifier or URI encoding.
        // Do not let it create a second activation or extend its lifetime.
        if self
            .0
            .iter()
            .any(|offer| offer.key.eq_ignore_ascii_case(key)
                || capability.is_some() && offer.capability == capability
                || activity.is_some() && offer.activity == activity)
        {
            return true;
        }
        if self.0.len() >= MAX_TRACKED
            || self
                .0
                .iter()
                .filter(|e| !matches!(e.phase, Phase::Retired))
                .count()
                >= MAX_ACTIVE
        {
            return false;
        }
        let sender = if sender.trim().is_empty() {
            "Xbox player"
        } else {
            sender
        };
        self.0.push(Entry {
            key: key.to_ascii_lowercase(),
            capability,
            activity,
            sender_xuid,
            expires,
            deadline: now + Duration::from_millis(remaining),
            phase: Phase::Offered {
                sender: sender.into(),
                uri: (*uri).into(),
            },
        });
        true
    }

    /// Admit MPA inbox offers from the pinned social backend only. Party and
    /// MPSD rows are not converted here; their activation contracts differ.
    pub(super) fn offer_activity_inbox(&mut self, raw: &Value, receiver: &str, title: &str, now: Instant, wall_ms: u64) {
        for row in activity_records(raw, receiver, wall_ms).into_iter().filter(|r| r.title == title) {
            let mut url = url::Url::parse("ms-xbl-multiplayer://inviteAccept").expect("fixed protocol");
            url.query_pairs_mut().append_pair("invitedUser", receiver).append_pair("sender", row.sender).append_pair("connectionString", row.connection);
            let mut hash = Sha256::new();
            hash.update(b"nexus-mpa-inbox-id-v1\0");
            hash.update(json!([row.id, row.sender, row.connection, row.expires]).to_string());
            let hex = format!("{:x}", hash.finalize());
            let key = format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32]);
            // Match the runtime's RFC3986 spelling, including spaces as %20.
            let uri = url.as_str().replace('+', "%20");
            self.offer(&[&key, &uri, row.sender_name, &row.expires.to_string()], receiver, now, wall_ms);
        }
    }

    pub(super) fn project(&self) -> Vec<Value> {
        self.0
            .iter()
            .filter_map(|entry| {
                let Phase::Offered { sender, .. } = &entry.phase else {
                    return None;
                };
                Some(json!({"id":entry.key,"sender":sender,"senderXuid":entry.sender_xuid,"expires":entry.expires}))
            })
            .collect()
    }

    pub(super) fn accept(&mut self, key: &str, by_uri: bool, sequence: &mut u64) -> bool {
        let Some(entry) = self.0.iter_mut().find(|entry| {
            matches!(&entry.phase, Phase::Offered { uri, .. } if if by_uri { uri == key } else { entry.key == key })
        }) else { return false; };
        let Some(next) = sequence.checked_add(1) else {
            return false;
        };
        let Phase::Offered { uri, .. } = std::mem::replace(&mut entry.phase, Phase::Retired) else {
            unreachable!()
        };
        entry.phase = Phase::Queued {
            sequence: next,
            uri,
        };
        *sequence = next;
        true
    }

    pub(super) fn next(&self, cursor: u64) -> Option<u64> {
        self.0
            .iter()
            .filter_map(|entry| match entry.phase {
                Phase::Queued { sequence, .. } if sequence > cursor => Some(sequence),
                _ => None,
            })
            .min()
    }

    pub(super) fn consume(&mut self, sequence: u64) -> Vec<String> {
        let entry = self
            .0
            .iter_mut()
            .find(|entry| matches!(entry.phase, Phase::Queued { sequence: n, .. } if n == sequence))
            .unwrap();
        let Phase::Queued { uri, .. } = std::mem::replace(&mut entry.phase, Phase::Retired) else {
            unreachable!()
        };
        vec![sequence.to_string(), "accepted".into(), uri]
    }
}

struct ActivityOffer<'a> {
    id: &'a str,
    sender: &'a str,
    sender_name: &'a str,
    title: &'a str,
    title_name: &'a str,
    connection: &'a str,
    expires: u64,
}

fn text(value: &Value, n: usize) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty() && s.len() <= n && !s.chars().any(|c| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')))
}

fn activity_records<'a>(raw: &'a Value, receiver: &str, wall: u64) -> Vec<ActivityOffer<'a>> {
    if raw["recipient"].as_str() != Some(receiver) || !crate::core_social::xuid(receiver) { return Vec::new(); }
    let Some(rows) = raw["items"].as_array().filter(|rows| rows.len() <= 100) else { return Vec::new() };
    rows.iter().filter_map(|row| {
        if row["kind"] != "game" || row["handleType"] != "activity" { return None; }
        let title = row["titleId"].as_str().filter(|s| !s.starts_with('0') && super::decimal::<u32>(s, 10).is_some())?;
        let expires = chrono::DateTime::parse_from_rfc3339(text(&row["expiration"], 64)?).ok()?.timestamp_millis().try_into().ok()?;
        if !(1..=DAY_MS).contains(&u64::checked_sub(expires, wall)?) { return None; }
        Some(ActivityOffer {
            id: text(&row["id"], 256)?, title, expires,
            sender: row["sender"].as_str().filter(|s| *s != receiver && crate::core_social::xuid(s))?,
            sender_name: text(&row["gamertag"], 512).filter(|s| s.encode_utf16().count() <= 128).unwrap_or("Xbox player"),
            title_name: text(&row["titleName"], 256).unwrap_or(""),
            connection: row["handle"].as_str().filter(|s| !s.trim().is_empty() && s.len() <= 2048 && !s.chars().any(char::is_control))?,
        })
    }).collect()
}

/// The launcher can show these rows even without a game. A preview is not an
/// activation capability; no handle, connection string or URI crosses IPC.
pub(crate) fn mailbox_previews(raw: &Value, wall: u64) -> Value {
    let Some(receiver) = raw["recipient"].as_str() else { return json!([]) };
    let mut records = activity_records(raw, receiver, wall);
    records.sort_by_key(|row| std::cmp::Reverse(row.expires));
    let mut seen = std::collections::HashSet::new();
    Value::Array(records.into_iter().filter(|row| seen.insert((row.sender, row.title, row.connection))).take(MAX_ACTIVE)
        .map(|r| json!({"senderXuid":r.sender,"sender":r.sender_name,"titleId":r.title,"title":r.title_name,"expires":r.expires})).collect())
}

#[cfg(test)]
mod inbox_tests {
    use super::*;

    const EXPIRES: &str = "2026-11-30T12:00:00Z";
    fn expiry() -> u64 { chrono::DateTime::parse_from_rfc3339(EXPIRES).unwrap().timestamp_millis() as u64 }
    fn mailbox() -> Value {
        json!({"recipient":"42","items":[{"id":"inbox event","kind":"game","handleType":"activity","titleId":"123",
            "sender":"88","gamertag":"A friend","handle":"opaque + text&?","expiration":EXPIRES}]})
    }
    const OFFER_ID: &str = "11111111-2222-3333-4444-555555555555";
    const URI: &str = "ms-xbl-multiplayer://inviteAccept?invitedUser=42&sender=88&connectionString=opaque%20%2B%20text%26%3F";

    #[test]
    fn game_inbox_filters_owner_title_transport_and_expiry() {
        let now = Instant::now(); let wall = expiry() - 1000;
        let mut inbox = Incoming::default();
        inbox.offer_activity_inbox(&mailbox(), "41", "123", now, wall);
        inbox.offer_activity_inbox(&mailbox(), "42", "1234", now, wall);
        inbox.offer_activity_inbox(&mailbox(), "42", "123", now, expiry());
        for (field, value) in [("handleType", "mpsd"), ("kind", "party"), ("sender", "42"), ("handle", "\0bad")] {
            let mut raw = mailbox(); raw["items"][0][field] = json!(value);
            inbox.offer_activity_inbox(&raw, "42", "123", now, wall);
        }
        assert!(inbox.project().is_empty());
        inbox.offer_activity_inbox(&mailbox(), "42", "123", now, wall);
        let value = inbox.project().pop().unwrap();
        assert_eq!(value["sender"], "A friend");
        assert_eq!(value["senderXuid"], "88");
        assert_eq!(value.as_object().unwrap().len(), 4);
        assert!(!value.to_string().contains("opaque"));
    }

    #[test]
    fn game_inbox_preview_groups_resends_and_does_not_expose_join_data() {
        let mut raw = mailbox();
        raw["items"][0]["titleName"] = json!("Fixture game");
        let mut duplicate = raw["items"][0].clone();
        duplicate["id"] = json!("another send");
        duplicate["expiration"] = json!("2026-11-30T12:01:00Z");
        let mut different_lobby = duplicate.clone();
        different_lobby["handle"] = json!("second lobby secret");
        raw["items"].as_array_mut().unwrap().extend([duplicate, different_lobby]);
        let preview = mailbox_previews(&raw, expiry() - 1000);
        assert_eq!(preview.as_array().unwrap().len(), 2);
        assert_eq!(preview[0]["title"], "Fixture game");
        assert_eq!(preview[0]["senderXuid"], "88");
        assert!(preview[0]["expires"].as_u64().unwrap() > expiry());
        let visible = preview.to_string();
        for private in ["opaque", "another send", "second lobby secret", "ms-xbl-multiplayer"] { assert!(!visible.contains(private)); }
    }

    #[test]
    fn game_inbox_and_runtime_deliver_one_activation_in_either_order() {
        let now = Instant::now(); let wall = expiry() - 1000;
        let expired_at = expiry().to_string();
        for inbox_first in [true, false] {
            let mut inbox = Incoming::default();
            if inbox_first { inbox.offer_activity_inbox(&mailbox(), "42", "123", now, wall); }
            assert!(inbox.offer(&[OFFER_ID, URI, "A friend", &expired_at], "42", now, wall));
            inbox.offer_activity_inbox(&mailbox(), "42", "123", now, wall);
            let [row]: [Value; 1] = inbox.project().try_into().unwrap();
            let mut seq = 0;
            assert!(inbox.accept(row["id"].as_str().unwrap(), false, &mut seq));
            assert_eq!(inbox.consume(1)[2], URI);
            inbox.offer_activity_inbox(&mailbox(), "42", "123", now, wall);
            assert!(inbox.offer(&[OFFER_ID, URI, "A friend", &expired_at], "42", now, wall));
            assert!(inbox.project().is_empty());
            assert!(inbox.next(0).is_none());
            // A fresh send of the same lobby is still a duplicate during the
            // original invitation's lifetime. A different lobby is preserved.
            assert!(inbox.offer(&["11111111-2222-3333-4444-666666666666", URI, "A friend", &(expiry()+1000).to_string()], "42", now, wall));
            assert!(inbox.project().is_empty());
            let other_uri = URI.replace("opaque", "another");
            assert!(inbox.offer(&["11111111-2222-3333-4444-666666666666", &other_uri, "A friend", &(expiry()+1000).to_string()], "42", now, wall));
            assert_eq!(inbox.project().len(), 1);
        }
    }
}
