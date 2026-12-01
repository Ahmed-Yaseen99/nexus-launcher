//! Read-only Xbox activity and achievements, bound to the active player account.
use crate::{core::invalid, core_account};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::{Mutex, OnceLock},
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
fn manifest_title(target: &Value, games: &Value) -> Option<String> {
    let id = target.as_str()?;
    let game = games.as_array()?.iter().find(|g| g["id"] == id)?;
    let directory = Path::new(game["path"].as_str()?);
    let bound = crate::core::directory(directory).ok()?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
        .open(crate::core::beneath(&bound).join("MicrosoftGame.config"))
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > 1_000_000 {
        return None;
    }
    let mut raw = String::new();
    file.take(1_000_001).read_to_string(&mut raw).ok()?;
    if raw.len() > 1_000_000 {
        return None;
    }
    let document = roxmltree::Document::parse(&raw).ok()?;
    let root = document.root_element();
    if root.tag_name().name() != "Game" {
        return None;
    }
    let values: Vec<_> = root
        .children()
        .filter(|node| node.is_element() && node.tag_name().name() == "TitleId")
        .collect();
    if values.len() != 1 {
        return None;
    }
    let text = values[0].text()?.trim();
    if text.is_empty() || text.len() > 8 || !text.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(text, 16)
        .ok()
        .filter(|id| *id > 0)
        .map(|id| id.to_string())
}
fn title(target: &Value, games: &Value, market: &str) -> io::Result<Option<String>> {
    if let Some(id) = manifest_title(target, games) {
        return Ok(Some(id));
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
    let owner = fs::metadata("/proc/self")?.uid();
    let cli = core_account::cli(owner)?;
    let command = if method == "game-activity" {
        "game-activity"
    } else if method == "game-achievements" {
        "achievements"
    } else {
        return Err(invalid("Invalid Xbox read"));
    };
    let raw = core_account::read_bounded(
        core_account::portable_command(profile, &cli).args([command, &title, "--json"]),
        4_000_000,
        Duration::from_secs(36),
    )?;
    let raw: Value = serde_json::from_slice(&raw).map_err(|_| invalid("Invalid Xbox response"))?;
    if raw["schema"] != 1
        || raw["account"] != expected
        || raw["titleId"] != title
        || account(&core_account::status(profile)?).as_deref() != Some(expected)
    {
        return Err(invalid("Xbox detail identity changed"));
    }
    let result = if method == "game-activity" {
        activity(&raw)?
    } else {
        achievements(&raw)?
    };
    let mut locked = cache
        .lock()
        .map_err(|_| invalid("Xbox cache unavailable"))?;
    if locked.len() >= 32 {
        if let Some(old) = locked
            .iter()
            .min_by_key(|(_, v)| v.0)
            .map(|(key, _)| key.clone())
        {
            locked.remove(&old);
        }
    }
    locked.insert(key, (Instant::now(), result.clone()));
    Ok(result)
}
