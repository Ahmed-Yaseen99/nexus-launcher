//! Read-only Xbox activity and achievements, bound to the active player account.
use crate::{core::invalid, core_account};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::{atomic::{AtomicBool, Ordering}, Mutex, OnceLock},
    time::{Duration, Instant},
};
pub(crate) const METHODS: &[&str] = &["game-activity", "game-achievements"];
pub(crate) fn account(auth: &Value) -> Option<String> {
    if auth["running"] == true {
        return None;
    }
    auth["player"]
        .as_str()
        .or_else(|| {
            if auth["stored"] == true {
                auth["username"].as_str()
            } else {
                None
            }
        })
        .filter(|s| !s.is_empty() && s.len() <= 512)
        .map(str::to_owned)
}
fn title(target: &Value, games: &Value, market: &str) -> io::Result<Option<String>> {
    if let Some(path) = target.as_str().and_then(|id| {
        games.as_array()?.iter().find(|game| game["id"] == id)?["path"].as_str()
    }) {
        // Use the same identity as the Play path. Never silently substitute
        // a catalog ID for a conflicting or malformed installed declaration.
        if let Some(hex) = crate::game_locale::title_id(Path::new(path))? {
            let id = u32::from_str_radix(&hex, 16).map_err(|_| invalid("Invalid Xbox title"))?;
            return Ok(Some(id.to_string()));
        }
    }
    let id = crate::core_catalog::detail_id(target, games)?;
    Ok(crate::core_library::metadata(&[&id], market)?
        .first()
        .and_then(|meta| meta["xboxTitleId"].as_str())
        .map(str::to_owned))
}
fn date(value: &Value) -> io::Result<Option<String>> {
    if value.is_null() {
        return Ok(None);
    }
    let text = value
        .as_str()
        .filter(|s| s.len() <= 40)
        .ok_or_else(|| invalid("Invalid Xbox date"))?;
    let date =
        chrono::DateTime::parse_from_rfc3339(text).map_err(|_| invalid("Invalid Xbox date"))?;
    let now = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now());
    if date > now + chrono::Duration::minutes(5) {
        return Err(invalid("Invalid Xbox date"));
    }
    Ok(Some(date.to_rfc3339()))
}
fn safe_text(value: &Value, limit: usize, empty: bool) -> io::Result<String> {
    value
        .as_str()
        .filter(|s| {
            (empty || !s.trim().is_empty())
                && s.len() <= limit
                && !s
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        })
        .map(str::to_owned)
        .ok_or_else(|| invalid("Invalid Xbox text"))
}
fn activity(value: &Value) -> io::Result<Value> {
    let minutes = if value["minutesPlayed"].is_null() {
        None
    } else {
        Some(
            value["minutesPlayed"]
                .as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0 && *n <= 1_000_000_000.0)
                .ok_or_else(|| invalid("Invalid Xbox time played"))?,
        )
    };
    let last = date(&value["lastPlayed"])?;
    let partial = value["partial"]
        .as_bool()
        .ok_or_else(|| invalid("Invalid Xbox activity"))?;
    Ok(
        json!({"status":if minutes.is_none()&&last.is_none(){"unavailable"}else{"available"},"minutesPlayed":minutes,"lastPlayed":last,"partial":partial}),
    )
}
fn achievements(value: &Value) -> io::Result<Value> {
    let source = value["items"]
        .as_array()
        .filter(|a| a.len() <= 500)
        .ok_or_else(|| invalid("Invalid Xbox achievements"))?;
    let partial = value["partial"]
        .as_bool()
        .ok_or_else(|| invalid("Invalid Xbox achievements"))?;
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for raw in source {
        let id = safe_text(&raw["id"], 180, false)?;
        if !seen.insert(id.clone()) {
            return Err(invalid("Duplicate Xbox achievement"));
        }
        let name = safe_text(&raw["name"], 256, false)?;
        let description = safe_text(&raw["description"], 1500, true)?;
        let state = raw["state"]
            .as_str()
            .filter(|s| matches!(*s, "unlocked" | "in-progress" | "locked"))
            .ok_or_else(|| invalid("Invalid Xbox achievement state"))?;
        let secret = raw["secret"]
            .as_bool()
            .ok_or_else(|| invalid("Invalid Xbox achievement flags"))?;
        let revoked = raw["revoked"]
            .as_bool()
            .ok_or_else(|| invalid("Invalid Xbox achievement flags"))?;
        if revoked && state == "unlocked" {
            return Err(invalid("Invalid revoked achievement"));
        }
        let score = if raw["gamerscore"].is_null() {
            None
        } else {
            Some(
                raw["gamerscore"]
                    .as_u64()
                    .filter(|n| *n <= 10000)
                    .ok_or_else(|| invalid("Invalid gamerscore"))?,
            )
        };
        let progress = if raw["progress"].is_null() {
            None
        } else {
            Some(
                raw["progress"]
                    .as_f64()
                    .filter(|n| n.is_finite() && *n >= 0.0 && *n <= 100.0)
                    .ok_or_else(|| invalid("Invalid achievement progress"))?,
            )
        };
        let unlocked = date(&raw["unlockedAt"])?;
        if unlocked.is_some() && state != "unlocked" {
            return Err(invalid("Invalid unlock date"));
        }
        let icon = raw["iconUrl"]
            .as_str()
            .filter(|url| url.len() <= 2048 && crate::images::is_allowed(url));
        items.push(json!({"id":id,"name":name,"description":description,"state":state,"secret":secret,"revoked":revoked,"gamerscore":score,"progress":progress,"unlockedAt":unlocked,"iconUrl":icon}));
    }
    Ok(
        json!({"status":if items.is_empty()&&!partial{"unavailable"}else{"available"},"items":items,"partial":partial}),
    )
}
pub(crate) fn request(
    profile: &Path,
    expected: &str,
    method: &str,
    args: &[Value],
    market: &str,
    games: &Value,
) -> io::Result<Value> {
    let [target, refresh] = args else {
        return Err(invalid("Invalid Xbox detail request"));
    };
    let refresh = refresh
        .as_bool()
        .ok_or_else(|| invalid("Invalid Xbox refresh"))?;
    if account(&core_account::status(profile)?).as_deref() != Some(expected) {
        return Err(invalid("Xbox account changed"));
    }
    let Some(title) = title(target, games, market)? else {
        return Ok(json!({"status":"unsupported"}));
    };
    type Cache = HashMap<(String, String, String), (Instant, Value)>;
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (expected.to_owned(), method.to_owned(), title.clone());
    let ttl = Duration::from_secs(if method == "game-activity" { 300 } else { 120 });
    if !refresh {
        if let Some((_, value)) = cache
            .lock()
            .map_err(|_| invalid("Xbox cache unavailable"))?
            .get(&key)
            .filter(|(at, _)| at.elapsed() < ttl)
        {
            return Ok(value.clone());
        }
    }
    let result=read_title(profile,expected,None,method,&title,Duration::from_secs(36),||false)?;
    let mut locked = cache.lock().map_err(|_| invalid("Xbox cache unavailable"))?;
    if locked.len() >= 32 {
        if let Some(old) = locked.iter().min_by_key(|(_, v)| v.0).map(|(key, _)| key.clone()) {
            locked.remove(&old);
        }
    }
    locked.insert(key, (Instant::now(), result.clone()));
    Ok(result)
}

/// The ordinary boolean detail request is unchanged. The only other shape is
/// the generation of a real running game, never a caller-provided Xbox title.
pub(crate) fn active_args(args:&[Value])->Option<(&str,&str)> {
    let [game, scope]=args else{return None};
    let game=game.as_str().filter(|id|crate::game_shortcuts::valid_id(id))?;
    if scope.as_object()?.len()!=1{return None;}
    let operation=scope["operationId"].as_str().filter(|id|crate::game_shortcuts::valid_id(id))?;
    Some((game,operation))
}

fn matches_account(auth:&Value,player:&str,store:Option<&str>)->bool {
    account(auth).as_deref()==Some(player) && store.is_none_or(|store|auth["stored"]==true&&auth["username"]==store)
}

pub(crate) fn active_achievements(profile:&Path,expected:&str,store:&str,title:u32,cancel:&AtomicBool)->io::Result<Value> {
    let cancelled=||cancel.load(Ordering::Acquire);
    if title==0 || !matches_account(&core_account::status_until_cancelled(profile,cancelled)?,expected,Some(store)) {
        return Err(invalid("The active Xbox game session changed"));
    }
    read_title(profile,expected,Some(store),"game-achievements",&title.to_string(),Duration::from_secs(15),cancelled)
}

fn read_title(profile:&Path,expected:&str,store:Option<&str>,method:&str,title:&str,timeout:Duration,cancelled:impl Fn()->bool)->io::Result<Value> {
    let owner = fs::metadata("/proc/self")?.uid();
    let cli = core_account::cli(owner)?;
    let command = if method == "game-activity" {
        "game-activity"
    } else if method == "game-achievements" {
        "achievements"
    } else {
        return Err(invalid("Invalid Xbox read"));
    };
    let raw = core_account::read_bounded_until_cancelled(
        core_account::portable_command(profile, &cli).args([command, title, "--json"]),
        4_000_000, timeout, &cancelled,
    )?;
    let raw: Value = serde_json::from_slice(&raw).map_err(|_| invalid("Invalid Xbox response"))?;
    if raw["schema"] != 1
        || raw["account"] != expected
        || raw["titleId"] != title
        || cancelled()
        || !matches_account(&core_account::status_until_cancelled(profile,&cancelled)?, expected, store)
        || cancelled()
    {
        return Err(invalid("Xbox detail identity changed"));
    }
    if method=="game-activity" {activity(&raw)} else {achievements(&raw)}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn achievement_active_args_require_an_owned_operation_shape() {
        assert_eq!(active_args(&[json!("game-id"),json!({"operationId":"runner-abc"})]),Some(("game-id","runner-abc")));
        assert!(active_args(&[json!("game-id"),true.into()]).is_none());
        for selector in [json!({}),json!({"operationId":"../other"}),json!({"operationId":"runner-abc","titleId":42}),json!({"operationId":42})] {
            assert!(active_args(&[json!("game-id"),selector]).is_none());
        }
        assert!(active_args(&[json!({"storeId":"123"}),json!({"operationId":"runner-abc"})]).is_none());
    }

    #[test]
    fn achievement_active_request_checks_both_account_roles_and_honors_cancel() {
        let auth=json!({"stored":true,"username":"store","player":"player"});
        assert!(matches_account(&auth,"player",Some("store")));
        assert!(!matches_account(&auth,"other",Some("store")));
        assert!(!matches_account(&auth,"player",Some("other")));
        assert!(matches_account(&auth,"player",None),"ordinary detail still does not require a separate Store identity");
        let cancel=AtomicBool::new(true);
        let err=active_achievements(Path::new("/inert/not-a-profile"),"player","store",42,&cancel).unwrap_err();
        assert_eq!(err.kind(),io::ErrorKind::Interrupted);
    }

    #[test]
    fn installed_activity_uses_the_same_title_as_the_launch() {
        let slot = tempfile::Builder::new()
            .prefix("xbox-details-manifest-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let config = slot.path().join("MicrosoftGame.Config");
        let game = json!([{"id":"ffxiii-fixture", "path":slot.path(), "storeId":"9MTV87HFMF43"}]);
        let target = json!("ffxiii-fixture");
        fs::write(&config, "<Game><TitleId>0x70A54983</TitleId></Game>").unwrap();
        assert_eq!(title(&target, &game, "US").unwrap(), Some(0x70a5_4983u32.to_string()));
        fs::write(&config, "<Game><TitleId>70A54983</TitleId><TitleId>1</TitleId></Game>").unwrap();
        assert!(title(&target, &game, "US").is_err());
    }
}
