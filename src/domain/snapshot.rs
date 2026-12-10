//! Typed view over the real `AppSnapshot` (`upstream/src/shared/types.ts`).
//!
//! Every field keeps the source's absence semantics: `stored` may be `null`
//! (unknown), numbers may be `null` (unknown progress), and lists are never
//! synthesized. The UI receives display-ready strings derived here, so the
//! Slint side never invents a value.

use serde_json::Value;

use super::json::{format_timestamp, Fields, Json};

pub fn parse(value: &Value) -> Json {
    Json::from_value(value)
}

fn join(values: impl IntoIterator<Item = String>, separator: &str) -> String {
    values.into_iter().filter(|value| !value.is_empty()).collect::<Vec<_>>().join(separator)
}

/// Source `emptySnapshot` used only until the first real snapshot arrives; the
/// boot screen covers that window and this never stands in for data.
pub fn empty() -> Json {
    Json::from_value(&serde_json::json!({
        "backend": {"available": false, "source": "none", "updateAvailable": false, "checking": false,
            "updating": false, "externalRoot": "",
            "capabilities": {"commands": [], "account": false, "login": false, "logout": false,
                "download": false, "streaming": false, "run": false}},
        "runtime": {"installed": false, "checking": false, "updating": false, "runtimeRoot": "",
            "artifactAvailable": false,
            "prerequisites": {"gh": false, "authenticated": false, "tar": false, "sha512sum": false}},
        "games": [], "downloads": [],
        "settings": {"installRoot": "", "market": "neutral", "parallelDownloads": 4, "winePath": "",
            "externalXodusRoot": "", "runtimeRoot": "", "verboseLogs": false},
        "auth": {"running": false, "stored": null, "note": ""}
    }))
}

// ---------------------------------------------------------------- capabilities

pub struct Caps<'a>(pub Option<&'a Json>);

impl<'a> Caps<'a> {
    fn flag(&self, key: &str) -> bool {
        self.0.and_then(|value| value.flag(key)).unwrap_or(false)
    }
    pub fn run(&self) -> bool { self.flag("run") }
    pub fn library(&self) -> bool { self.flag("library") }
    pub fn streaming(&self) -> bool { self.flag("streaming") }
    pub fn login(&self) -> bool { self.flag("login") }
    pub fn logout(&self) -> bool { self.flag("logout") }
    pub fn account(&self) -> bool { self.flag("account") }
    pub fn native_social(&self) -> bool { self.flag("nativeSocial") }
    pub fn offline_pc(&self) -> bool { self.flag("offlinePc") }
    pub fn player_account(&self) -> bool { self.flag("playerAccount") }
    pub fn saved_accounts(&self) -> bool { self.flag("savedAccounts") }
    pub fn streaming_bandwidth_limit(&self) -> bool { self.flag("streamingBandwidthLimit") }
    pub fn achievements(&self) -> bool { self.flag("achievements") }
}

// ---------------------------------------------------------------------- games

#[derive(Clone, Debug, Default)]
pub struct GameVm {
    pub id: String,
    pub title: String,
    pub path: String,
    pub store_id: Option<String>,
    pub offer_product_id: Option<String>,
    pub publisher: Option<String>,
    pub executable: Option<String>,
    pub installed_version: Option<String>,
    pub install_state: String,
    pub install_message: Option<String>,
    pub update_incomplete: bool,
    pub cover_url: Option<String>,
    pub cover_data_url: Option<String>,
    pub hero_url: Option<String>,
    pub locale: Option<String>,
    pub added_at: String,
    pub installed_at: Option<String>,
    pub last_played:Option<String>,
    pub launch_tools: Option<Json>,
    pub runtime: Option<String>,
}

impl GameVm {
    pub fn from_json(value: &Json) -> Option<GameVm> {
        let id = value.text("id")?.to_string();
        Some(GameVm {
            title: value.string("title"),
            path: value.string("path"),
            store_id: value.text("storeId").map(str::to_string),
            offer_product_id: value.text("offerProductId").map(str::to_string),
            publisher: value.text("publisher").map(str::to_string),
            executable: value.text("executable").map(str::to_string),
            installed_version: value.text("installedVersion").map(str::to_string),
            install_state: value.string("installState"),
            install_message: value.text("installMessage").map(str::to_string),
            update_incomplete: value.bool_or("updateIncomplete", false),
            cover_url: value.text("coverUrl").map(str::to_string),
            cover_data_url: value.text("coverDataUrl").map(str::to_string),
            hero_url: value.text("heroUrl").map(str::to_string),
            locale: value.text("locale").map(str::to_string),
            added_at: value.string("addedAt"),
            installed_at: value.text("installedAt").map(str::to_string),
            last_played:value.text("lastPlayed").or_else(||value.text("lastPlayedAt")).map(str::to_string),
            launch_tools: value.child("launchTools").cloned(),
            runtime: value.text("runtime").map(str::to_string),
            id,
        })
    }

    pub fn ready(&self) -> bool {
        self.install_state == "ready"
    }

    pub fn matches_product(&self, product_id: &str) -> bool {
        [self.store_id.as_deref(), self.offer_product_id.as_deref()].into_iter().flatten().any(|id| id.eq_ignore_ascii_case(product_id))
    }

    /// Source `Cover`: hero art first for hero variants, then Store box art,
    /// then the local installation logo, then a placeholder.
    pub fn art(&self, hero: bool) -> Option<&str> {
        if hero {
            if let Some(hero) = self.hero_url.as_deref() {
                return Some(hero);
            }
        }
        self.cover_url.as_deref().or(self.cover_data_url.as_deref())
    }

    pub fn is_local_cover(&self) -> bool {
        self.cover_url.is_none() && self.cover_data_url.is_some()
    }
}

pub fn games(snapshot: &Json) -> Vec<GameVm> {
    snapshot.items("games").iter().filter_map(GameVm::from_json).collect()
}

pub fn game(snapshot: &Json, id: &str) -> Option<GameVm> {
    snapshot.items("games").iter().filter_map(GameVm::from_json).find(|game| game.id == id)
}

/// Only the Core's verified installed families are selectable, never the
/// legacy global pointer or an in-progress download candidate.
pub fn runtime_family_installed(snapshot: &Json, family: &str) -> bool {
    matches!(family, "nexus" | "nexus-cachyos") && snapshot.child("runtime").is_some_and(|runtime| {
        runtime.items("variants").iter().any(|item| item.text("id") == Some(family))
    })
}

// Source: upstream/src/shared/game-language.ts. These are override options,
// not a claim that the package provides these translations.
const GAME_LOCALE_OVERRIDES: &[&str] = &[
    "ar-SA", "bg-BG", "cs-CZ", "da-DK", "de-DE", "el-GR", "en-US", "en-GB", "es-ES", "es-MX", "fi-FI", "fr-FR", "he-IL", "hu-HU", "id-ID", "it-IT", "ja-JP", "ko-KR", "nb-NO", "nl-NL", "pl-PL", "pt-BR", "pt-PT", "ro-RO", "ru-RU", "sk-SK", "sv-SE", "th-TH", "tr-TR", "uk-UA", "vi-VN", "zh-CN", "zh-TW",
];

pub fn game_locale_label(locale: &str) -> String {
    let mut parts = locale.split('-');
    let language = parts.next().unwrap_or_default().to_ascii_lowercase();
    let name = match language.as_str() {
        "ar" => "Arabic", "bg" => "Bulgarian", "cs" => "Czech", "da" => "Danish", "de" => "German",
        "el" => "Greek", "en" => "English", "es" => "Spanish", "fi" => "Finnish", "fr" => "French",
        "he" => "Hebrew", "hu" => "Hungarian", "id" => "Indonesian", "it" => "Italian", "ja" => "Japanese",
        "ko" => "Korean", "nb" => "Norwegian Bokmål", "nl" => "Dutch", "pl" => "Polish", "pt" => "Portuguese",
        "ro" => "Romanian", "ru" => "Russian", "sk" => "Slovak", "sv" => "Swedish", "th" => "Thai",
        "tr" => "Turkish", "uk" => "Ukrainian", "vi" => "Vietnamese", "zh" => "Chinese",
        _ => return locale.to_owned(),
    };
    format!("{name} ({locale})")
}

pub fn game_locale_choices(locales: &[String], current: &str, t: &crate::i18n::Lang) -> Vec<(String, String, bool)> {
    let mut rows = vec![(String::new(), t.t("settings.system_language"), current.is_empty())];
    let mut seen = std::collections::HashSet::new();
    let listed: Vec<_> = locales.iter().filter(|code| !code.is_empty() && !code.starts_with(':') && seen.insert(code.to_ascii_lowercase())).collect();
    if !listed.is_empty() {
        rows.push((":package".into(), t.t("ui.package_listed_languages_df183fc"), false));
        rows.extend(listed.into_iter().map(|code| (code.clone(), game_locale_label(code), code.eq_ignore_ascii_case(current))));
    }
    rows.push((":overrides".into(), t.t("ui.language_overrides_support_varies_5d10f28"), false));
    for code in GAME_LOCALE_OVERRIDES {
        if seen.insert(code.to_ascii_lowercase()) {
            rows.push(((*code).into(), game_locale_label(code), code.eq_ignore_ascii_case(current)));
        }
    }
    if !current.is_empty() && !current.starts_with(':') && !seen.contains(&current.to_ascii_lowercase()) {
        rows.push((current.into(), game_locale_label(current), true));
    }
    rows
}

// ------------------------------------------------------------------ downloads

#[derive(Clone, Debug, Default)]
pub struct DownloadVm {
    pub id: String,
    pub title: String,
    pub product_id: String,
    pub destination: String,
    pub status: String,
    pub kind: Option<String>,
    pub game_id: Option<String>,
    pub msixvc2: bool,
    pub can_pause: bool,
    pub can_cancel: bool,
    pub recovered: bool,
    pub queued_recovery: bool,
    pub can_resume_recovered: bool,
    pub control_pending: bool,
    pub cancelling: bool,
    pub progress: Option<f64>,
    pub downloaded_bytes: Option<f64>,
    pub total_bytes: Option<f64>,
    pub reused_bytes: Option<f64>,
    pub network_bytes: Option<f64>,
    pub transfer_rate: Option<String>,
    pub bytes_per_second: Option<f64>,
    pub cover_url: Option<String>,
    pub phase: String,
    pub log: Vec<String>,
    pub exit_code: Option<i32>,
    pub exit_signal: Option<String>,
    pub error: Option<String>,
}

impl DownloadVm {
    pub fn from_json(value: &Json) -> Option<DownloadVm> {
        Some(DownloadVm {
            id: value.text("id")?.to_string(),
            title: value.string("title"),
            product_id: value.string("productId"),
            destination: value.string("destination"),
            status: if value.text("status") == Some("completed") { "complete".into() } else { value.string("status") },
            kind: value.text("kind").map(str::to_string),
            game_id: value.text("gameId").map(str::to_string),
            msixvc2: value.text("installFormat") == Some("MSIXVC2"),
            can_pause: value.bool_or("canPause", false),
            can_cancel: value.bool_or("canCancel", false),
            recovered: value.bool_or("recovered", false),
            queued_recovery: value.bool_or("queuedRecovery", false),
            can_resume_recovered: value.bool_or("canResumeRecovered", false),
            control_pending: value.bool_or("controlPending", false),
            cancelling: value.bool_or("cancelling", false),
            progress: value.number("progress"),
            downloaded_bytes: value.number("downloadedBytes"),
            total_bytes: value.number("totalBytes"),
            reused_bytes: value.number("reusedBytes"),
            network_bytes: value.number("networkBytes"),
            transfer_rate: value.text("transferRate").map(str::to_string),
            bytes_per_second:value.number("bytesPerSecond").filter(|n|n.fract()==0.0&&(1.0..=9_007_199_254_740_991.0).contains(n)),
            cover_url: value.text("coverUrl").map(str::to_string),
            phase: value.string("phase"),
            log: value.items("log").iter().rev().take(128).rev().filter_map(Json::as_str)
                .map(|line| line.chars().take(512).collect()).collect(),
            exit_code: value.number("exitCode").filter(|code| code.fract() == 0.0 && (-1.0..=255.0).contains(code)).map(|code| code as i32),
            exit_signal: value.text("exitSignal").filter(|signal| signal.starts_with("SIG") && (4..=12).contains(&signal.len())
                && signal.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())).map(str::to_string),
            error: value.text("error").map(str::to_string),
        })
    }

    pub fn active(&self) -> bool {
        matches!(self.status.as_str(), "running" | "paused" | "queued")
    }

    pub fn terminal(&self) -> bool {
        matches!(self.status.as_str(), "complete" | "failed" | "cancelled")
    }

    pub fn running(&self) -> bool {
        self.status == "running"
    }

    pub fn control_method(&self) -> Option<&'static str> {
        if self.control_pending || self.cancelling { return None; }
        if self.recovered {
            return (self.status == "paused" && self.can_resume_recovered).then_some("resume-download");
        }
        if !self.can_pause { return None; }
        match self.status.as_str() {
            "running" => Some("pause-download"),
            "paused" => Some("resume-download"),
            _ => None,
        }
    }
}

#[cfg(test)]
#[test]
fn queue_control_tracks_the_last_backend_status() {
    let mut row = DownloadVm { status: "running".into(), can_pause: true, ..DownloadVm::default() };
    assert_eq!(row.control_method(), Some("pause-download"));
    row.status = "paused".into();
    assert_eq!(row.control_method(), Some("resume-download"));
    row.control_pending = true;
    assert_eq!(row.control_method(), None);
    row.control_pending = false;
    row.cancelling = true;
    assert_eq!(row.control_method(), None);
    row.cancelling = false;
    row.status = "cancelled".into();
    assert_eq!(row.control_method(), None);
}

#[cfg(test)]
#[test]
fn recovered_queue_requires_distinct_core_permission() {
    let mut row = DownloadVm { status: "paused".into(), recovered: true, can_pause: true, ..DownloadVm::default() };
    assert_eq!(row.control_method(), None);
    row.can_pause = false;
    row.can_resume_recovered = true;
    assert_eq!(row.control_method(), Some("resume-download"));
    row.control_pending = true;
    assert_eq!(row.control_method(), None);
    row.control_pending = false;
    row.status = "running".into();
    assert_eq!(row.control_method(), None);
}

pub fn downloads(snapshot: &Json) -> Vec<DownloadVm> {
    snapshot.items("downloads").iter().filter_map(DownloadVm::from_json).collect()
}

/// Match the offer and its installable base against the owned queue. Content
/// downloads do not represent a pending installation of their base game.
pub fn product_install_queued(snapshot: &Json, product_id: &str, base_product: Option<&str>) -> bool {
    if product_id.is_empty() { return false; }
    snapshot.items("downloads").iter().any(|task| {
        matches!(task.text("status"), Some("running" | "queued" | "paused")) && task.text("kind") != Some("content")
            && [task.text("productId"), task.text("baseProductId")].into_iter().flatten().any(|queued| {
                !queued.is_empty() && (queued.eq_ignore_ascii_case(product_id) || base_product.is_some_and(|base| queued.eq_ignore_ascii_case(base)))
            })
    })
}

/// Source `DownloadsPage` ordering: running and paused first, then queued
/// reversed (next-to-start first), then finished.
pub fn ordered_downloads(snapshot: &Json) -> Vec<DownloadVm> {
    let all = downloads(snapshot);
    let mut out: Vec<DownloadVm> = all.iter().filter(|task| matches!(task.status.as_str(), "running" | "paused")).cloned().collect();
    let mut queued: Vec<DownloadVm> = all.iter().filter(|task| task.status == "queued").cloned().collect();
    queued.reverse();
    out.extend(queued);
    out.extend(all.into_iter().filter(|task| !matches!(task.status.as_str(), "running" | "paused" | "queued")));
    out
}

/// Recency is actual saved launch history, never an installation date.
pub fn recently_played(snapshot:&Json)->Vec<GameVm>{
    let mut games:Vec<_>=games(snapshot).into_iter().enumerate().filter_map(|(index,game)|{let at=timestamp(game.last_played.as_deref())?;Some((index,at,game))}).collect();
    games.sort_by(|a,b|b.1.cmp(&a.1).then(a.0.cmp(&b.0)));games.into_iter().map(|(_,_,game)|game).collect()
}
pub fn xbox_recent_key(key: &str) -> bool {
    key.strip_prefix("xbox-recent:").is_some_and(|id| id.parse::<u32>().is_ok_and(|id| id > 0))
}

/// Merge recorded launches with the signed-in player's Xbox title history.
/// Only an exact catalog identity can promote an Xbox-only history entry to
/// an installed row. A name match can only hide an older duplicate card.
pub fn home_recent<'a>(snapshot: &Json, xbox: Option<&Json>, xbox_product: impl Fn(u32) -> Option<&'a str>) -> Vec<GameVm> {
    let parse = |value: &str| chrono::DateTime::parse_from_rfc3339(value).ok();
    let name_key = |name: &str| {
        let name = name.trim().to_lowercase();
        name.strip_suffix(" - windows").or_else(|| name.strip_suffix(" (windows)")).unwrap_or(&name).to_owned()
    };
    let mut entries = recently_played(snapshot).into_iter().filter_map(|g| Some((parse(g.last_played.as_deref()?)?, g))).collect::<Vec<_>>();
    let installed = games(snapshot);
    use std::collections::{HashMap, HashSet};
    let mut local_by_name = HashMap::new();
    for (i,(_,game)) in entries.iter().enumerate() {
        local_by_name.entry(name_key(&game.title)).and_modify(|index|*index=None).or_insert(Some(i));
    }
    let rows = xbox.into_iter().flat_map(|data|data.items("")).take(100).filter_map(|row| {
        let id = row.text("titleId")?.parse::<u32>().ok().filter(|id|*id>0)?;
        let name = row.text("name")?.trim();
        if name.is_empty() || name.len() > 512 || name.chars().any(char::is_control) { return None; }
        let stamp = row.text("lastPlayed")?;
        let date = parse(stamp)?;
        Some((date, GameVm { id:format!("xbox-recent:{id}"), title:name.to_owned(), store_id:xbox_product(id).map(str::to_owned), last_played:Some(stamp.into()),
            cover_url:row.text("imageUrl").filter(|url|crate::images::is_allowed(url)).map(str::to_owned), ..GameVm::default() }))
    }).collect::<Vec<_>>();
    let mut xbox_count = HashMap::new();
    for (_,game) in &rows { *xbox_count.entry(name_key(&game.title)).or_insert(0) += 1; }
    let mut seen = HashSet::new();
    for (date, game) in rows {
        if !seen.insert(game.id.clone()) { continue; }
        if let Some(product_id) = game.store_id.as_deref() {
            let mut matches = installed.iter().filter(|local| local.matches_product(product_id));
            if let Some(local) = matches.next().filter(|local| matches.next().is_none()
                && !local.id.is_empty() && !xbox_recent_key(&local.id)
                && installed.iter().filter(|other| other.id == local.id).count() == 1) {
                if let Some((stamp, local)) = entries.iter_mut().find(|(_, entry)| entry.id == local.id) {
                    if date > *stamp { *stamp = date; local.last_played = game.last_played; }
                    if local.art(false).is_none() { local.cover_url = game.cover_url; }
                } else {
                    let mut local = local.clone();
                    local.last_played = game.last_played;
                    if local.art(false).is_none() { local.cover_url = game.cover_url; }
                    entries.push((date, local));
                }
                continue;
            }
        }
        let key = name_key(&game.title);
        let older_duplicate = game.store_id.is_none() && xbox_count[&key] == 1
            && local_by_name.get(&key).and_then(|index| *index).is_some_and(|index| entries[index].0 >= date);
        if !older_duplicate {
            entries.push((date,game));
        }
    }
    entries.sort_by(|a,b| b.0.cmp(&a.0));
    entries.into_iter().take(3).map(|(_,game)|game).collect()
}
/// Source `recentlyInstalledGames` (renderer/home-shelves.ts).
pub fn recently_installed(snapshot: &Json) -> Vec<GameVm> {
    let mut active = std::collections::HashSet::new();
    for task in downloads(snapshot) {
        if !task.active() || task.kind.as_deref() == Some("content") {
            continue;
        }
        if let Some(id) = &task.game_id {
            active.insert(id.clone());
        }
        if !task.product_id.is_empty() {
            active.insert(task.product_id.to_uppercase());
        }
    }
    let mut entries: Vec<(usize, GameVm, i64)> = games(snapshot)
        .into_iter()
        .enumerate()
        .filter(|(_, game)| game.install_state != "incomplete")
        .filter(|(_, game)| !active.contains(&game.id))
        .filter(|(_, game)| !game.store_id.as_ref().is_some_and(|id| active.contains(&id.to_uppercase())))
        .map(|(index, game)| {
            let time = timestamp(game.installed_at.as_deref()).or_else(|| timestamp(Some(&game.added_at)));
            (index, game, time.unwrap_or(i64::MIN))
        })
        .collect();
    entries.sort_by(|left, right| {
        match (left.2, right.2) {
            (a, b) if a != b => b.cmp(&a),
            _ => left.0.cmp(&right.0),
        }
    });
    entries.into_iter().map(|(_, game, _)| game).collect()
}

fn timestamp(value: Option<&str>) -> Option<i64> {
    let value = value.filter(|text| !text.is_empty())?;
    // RFC 3339 subset: YYYY-MM-DDTHH:MM:SS(.fff)?(Z|±HH:MM)
    let bytes = value.as_bytes();
    if bytes.len() < 19 || bytes[4] != b'-' || bytes[7] != b'-' || (bytes[10] != b'T' && bytes[10] != b' ') {
        return None;
    }
    let number = |range: std::ops::Range<usize>| value.get(range).and_then(|text| text.parse::<i64>().ok());
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    let days = days_from_civil(year, month, day);
    let mut seconds = days * 86_400 + hour * 3_600 + minute * 60 + second;
    if let Some(offset) = value.get(19..).filter(|tail| tail.starts_with('+') || tail.starts_with('-')) {
        let sign = if offset.starts_with('-') { -1 } else { 1 };
        let offset_hours = offset.get(1..3).and_then(|text| text.parse::<i64>().ok()).unwrap_or(0);
        let offset_minutes = offset.get(4..6).and_then(|text| text.parse::<i64>().ok()).unwrap_or(0);
        seconds -= sign * (offset_hours * 3_600 + offset_minutes * 60);
    }
    Some(seconds)
}

/// Howard Hinnant's days_from_civil.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// `KiB/MiB/GiB` like source `size()`.
pub fn size_text(bytes: f64) -> String {
    if bytes >= 1024.0_f64.powi(3) {
        format!("{:.1} GiB", bytes / 1024.0_f64.powi(3))
    } else if bytes >= 1024.0_f64.powi(2) {
        format!("{:.1} MiB", bytes / 1024.0_f64.powi(2))
    } else {
        format!("{} KiB", (bytes / 1024.0).round() as i64)
    }
}

/// Source `estimateTimeRemaining` (shared/utils.ts).
pub fn estimate_time_remaining(rate: Option<&str>, downloaded: Option<f64>, total: Option<f64>) -> Option<String> {
    let rate = rate?;
    let text = rate.trim();
    let (number, unit) = text.strip_suffix("/s")?.split_once(' ')?;
    let value: f64 = number.parse().ok()?;
    let multiplier = match unit.to_lowercase().as_str() {
        "b" => 1.0,
        "kib" => 1024.0,
        "mib" => 1024.0_f64.powi(2),
        "gib" => 1024.0_f64.powi(3),
        "tib" => 1024.0_f64.powi(4),
        "kb" => 1000.0,
        "mb" => 1000.0_f64.powi(2),
        "gb" => 1000.0_f64.powi(3),
        "tb" => 1000.0_f64.powi(4),
        _ => return None,
    };
    estimate_time_remaining_bytes(value * multiplier, downloaded, total)
}

pub fn estimate_time_remaining_bytes(per_second:f64, downloaded:Option<f64>, total:Option<f64>)->Option<String>{
    let downloaded=downloaded?;
    let remaining=total?-downloaded;
    if !remaining.is_finite() || remaining<=0.0 || !downloaded.is_finite() || downloaded<0.0 || !per_second.is_finite() || per_second<=0.0 {return None;}
    let seconds = (remaining / per_second).round().max(1.0) as i64;
    if seconds < 60 {
        return Some(format!("~{seconds}s left"));
    }
    let minutes = (seconds as f64 / 60.0).round() as i64;
    if minutes < 60 {
        return Some(format!("~{minutes}m left"));
    }
    let hours = minutes / 60;
    if hours < 24 {
        return Some(format!("~{hours}h {}m left", minutes % 60));
    }
    Some(format!("~{}d {}h left", hours / 24, hours % 24))
}

// --------------------------------------------------------------------- games updates

pub fn game_update_available(snapshot: &Json, game_id: &str) -> Option<bool> {
    snapshot.child("gameUpdates")?.child(game_id)?.flag("available")
}

pub fn any_game_update_checking(snapshot: &Json) -> bool {
    snapshot
        .child("gameUpdates")
        .map(|updates| match updates {
            Json::Object(entries) => entries.iter().any(|(_, update)| update.bool_or("checking", false)),
            _ => false,
        })
        .unwrap_or(false)
}

// ----------------------------------------------------------------------- auth

#[derive(Clone, Debug)]
pub struct AuthVm {
    pub running: bool,
    pub stored: Option<bool>,
    pub username: Option<String>,
    pub player: Option<String>,
    pub gamertag: Option<String>,
    pub avatar: Option<String>,
    pub license_avatar: Option<String>,
    pub saved: Vec<String>,
    pub saved_accounts_enabled: Option<bool>,
    pub subscription_badge: Option<String>,
    pub note: String,
}

impl AuthVm {
    pub fn from_json(snapshot: &Json) -> AuthVm {
        let auth = snapshot.child("auth").cloned().unwrap_or_else(Json::object);
        let subscription = auth.child("subscription").map(|value| super::util::subscription_badge(value)).unwrap_or(None);
        AuthVm {
            running: auth.bool_or("running", false),
            stored: auth.flag("stored"),
            username: auth.text("username").map(str::to_string),
            player: auth.text("player").filter(|value| !value.is_empty()).map(str::to_string),
            gamertag: auth.text("gamertag").filter(|value| !value.is_empty()).map(str::to_string),
            avatar: auth.text("avatarDataUrl").map(str::to_string),
            license_avatar: auth.text("licenseAvatarDataUrl").map(str::to_string),
            saved: auth.items("saved").iter().filter_map(Json::as_str).map(str::to_string).collect(),
            saved_accounts_enabled: auth.flag("savedAccountsEnabled"),
            subscription_badge: subscription,
            note: auth.string("note"),
        }
    }

    /// Source `Sidebar` account label fall-through.
    pub fn label(&self, t: &crate::i18n::Lang) -> String {
        self.gamertag
            .clone()
            .or_else(|| self.player.clone())
            .or_else(|| self.username.clone())
            .unwrap_or_else(|| match self.stored {
                Some(true) => t.t("ui.microsoft_account_6c2b1f2"),
                Some(false) => t.t("ui.sign_in_bfd402b"),
                None => t.t("ui.account_status_unavailable_3b97a47"),
            })
    }

    /// Source `AccountMembership`.
    pub fn membership(&self, t: &crate::i18n::Lang) -> Option<String> {
        if self.stored == Some(true) {
            return self.subscription_badge.clone();
        }
        Some(match self.stored {
            Some(false) if self.player.is_some() => t.t("auth.store_signed_out"),
            Some(false) => t.t("ui.not_signed_in_491fc91"),
            _ => t.t("ui.status_unavailable_7eb5af9"),
        })
    }
}

// ------------------------------------------------------------------- settings

#[derive(Clone, Debug)]
pub struct SettingsVm {
    pub install_root: String,
    pub market: String,
    pub parallel_downloads: i64,
    pub download_limit_mib: f64,
    pub shader_cache_limit_gib: f64,
    pub wine_path: String,
    pub external_xodus_root: String,
    pub runtime_root: String,
    pub verbose_logs: bool,
    pub close_to_tray: bool,
    pub multi_account_enabled: bool,
    pub interface_language: String,
    pub interface_scale: u16,
    pub overlay_enabled: bool,
    pub overlay_shortcut: String,
    pub overlay_side: String,
    pub first_run_completed: bool,
}

impl SettingsVm {
    pub fn from_json(snapshot: &Json) -> SettingsVm {
        let settings = snapshot.child("settings").cloned().unwrap_or_else(Json::object);
        SettingsVm {
            install_root: settings.string("installRoot"),
            market: settings.string("market"),
            parallel_downloads: settings.int("parallelDownloads").unwrap_or(4),
            download_limit_mib: settings.number("downloadLimitMiB").unwrap_or(0.0),
            shader_cache_limit_gib: settings.number("shaderCacheLimitGiB").unwrap_or(4.0),
            wine_path: settings.string("winePath"),
            external_xodus_root: settings.string("externalXodusRoot"),
            runtime_root: settings.string("runtimeRoot"),
            verbose_logs: settings.bool_or("verboseLogs", false),
            close_to_tray: settings.bool_or("closeToTray", false),
            multi_account_enabled: settings.bool_or("multiAccountEnabled", false),
            interface_language: settings.text("interfaceLanguage").unwrap_or("system").to_string(),
            interface_scale: settings.int(crate::core_settings::ui::SCALE).map(i64::from).and_then(crate::core_settings::ui::scale).unwrap_or_default(),
            overlay_enabled: settings.bool_or("overlayEnabled", false),
            overlay_shortcut: settings.text("overlayShortcut").unwrap_or("Super+G").to_string(),
            overlay_side: settings.text("overlaySide").unwrap_or("left").to_string(),
            first_run_completed: settings.bool_or("firstRunCompleted", false),
        }
    }
}

// -------------------------------------------------------------------- backend

pub struct BackendVm<'a>(pub &'a Json);

impl<'a> BackendVm<'a> {
    pub fn caps(&self) -> Caps<'a> {
        Caps(self.0.child("capabilities"))
    }
    pub fn available(&self) -> bool {
        self.0.bool_or("available", false)
    }
    pub fn checking(&self) -> bool {
        self.0.bool_or("checking", false)
    }
    pub fn updating(&self) -> bool {
        self.0.bool_or("updating", false)
    }
    pub fn block_reason(&self) -> Option<&'a str> {
        self.0.text("blockReason")
    }
    pub fn version(&self) -> Option<&'a str> {
        self.0.text("version")
    }
    pub fn delivery_local(&self) -> bool {
        self.0.text("delivery") == Some("local")
    }
    pub fn update_available(&self) -> bool {
        self.0.bool_or("updateAvailable", false)
    }
    pub fn release_available(&self) -> bool {
        self.0.bool_or("releaseAvailable", false)
    }
}

// ------------------------------------------------------------------ top status

/// An unapplied plan published by the current Core, not legacy UI metadata.
pub fn pending_component_plan(snapshot: &Json) -> Option<Json> {
    let status=snapshot.child("componentUpdates")?;
    let plan=status.child("plan")?;
    let id=plan.text("id")?;
    if status.flag("running")==Some(true) || plan.flag("nativeApplySupported")!=Some(true) || component_plan_expired(plan)
        || status.child("result").and_then(|result|result.text("planId"))==Some(id)
        || !plan.items("items").iter().any(|item|item.text("state")==Some("ready")) {return None;}
    Some(plan.clone())
}

/// Share the installed-runtime approval window with the badge and Update all.
/// Older projections without a timestamp retain their legacy behavior.
pub(crate) fn component_plan_expired(plan:&Json)->bool {
    plan.text("createdAt").is_some_and(|at|chrono::DateTime::parse_from_rfc3339(at).ok()
        .is_none_or(|at| !(0..crate::core_components::RUNTIME_UPDATE_MAX_AGE.as_secs() as i64)
            .contains(&chrono::Utc::now().signed_duration_since(at).num_seconds())))
}

pub fn top_status(snapshot: &Json, t: &crate::i18n::Lang) -> Option<(String, String)> {
    // Native Core publishes the reviewed plan into componentUpdates; legacy
    // fixture snapshots without that field retain the previous projection.
    if snapshot.flag("componentRestartRequired")==Some(true) {
        return Some((t.t("ui.restart_available_cad1527"),t.text_cs("Restart Nexus to finish the component updates.","Restartuj Nexus pro dokončení aktualizací.")));
    }
    if snapshot.child("componentUpdates").is_some() {
        let plan=pending_component_plan(snapshot)?;
        let updates=plan.items("items").iter().filter(|row|row.text("state")==Some("ready"))
            .filter_map(|item|Some(format!("{} {}",t.text(item.text("label")?),item.text("targetVersion")?.chars().take(80).collect::<String>())))
            .collect::<Vec<_>>();
        if updates.is_empty(){return None;}
        return Some((t.t("ui.update_available_ff8b555"),t.t_values("home.available_updates",&[("updates",&updates.join(", "))])));
    }
    let launcher = snapshot.child("launcherUpdate").cloned().unwrap_or_else(Json::object);
    let restart = launcher.bool_or("restartRequired", false);
    let mut updates: Vec<String> = Vec::new();
    if let Some(latest) = launcher.text("latestVersion") {
        if !restart && super::util::is_newer_version(latest, launcher.text("currentVersion").unwrap_or("")) {
            updates.push(t.t_values("ui.launcher_ba8971d", &[("version", latest)]));
        }
    }
    let backend = snapshot.child("backend").cloned().unwrap_or_else(Json::object);
    if backend.bool_or("releaseAvailable", false) && backend.bool_or("updateAvailable", false) {
        let text = t.t_values("ui.backend_35f8dc4", &[("version", backend.text("releaseVersion").unwrap_or(""))]);
        if !text.trim().is_empty() {
            updates.push(text.trim().to_string());
        }
    }
    if let Some(families) = snapshot.child("runtime").and_then(|runtime| runtime.child("managedFamilies")) {
        if let Json::List(items) = families {
            for family in items {
                let installed = family.child("installed").is_some_and(|value| !value.is_null());
                if !installed || family.flag("updateAvailable") != Some(true) {
                    continue;
                }
                let Some(candidate) = family.child("available") else { continue };
                let id = family.text("id").unwrap_or("");
                let version = candidate
                    .text("version")
                    .unwrap_or("")
                    .trim_start_matches("runtime-")
                    .trim_start_matches("cachyos-");
                let label = super::util::runtime_family_label(id);
                let mut entry = t.t_values("home.runtime_update", &[("version", &format!("{label} {version}"))]);
                entry = entry.trim().to_string();
                updates.push(entry);
            }
        }
    }
    if !restart && updates.is_empty() {
        return None;
    }
    let title = join(
        [
            if restart { t.t_values("home.restart_update", &[]) } else { String::new() },
            if !updates.is_empty() { t.t_values("home.available_updates", &[("updates", &updates.join(", "))]) } else { String::new() },
        ],
        " ",
    );
    let label = if restart { t.t_values("ui.restart_available_cad1527", &[]) } else { t.t_values("ui.update_available_ff8b555", &[]) };
    Some((label, title))
}

pub fn stamp(value: &str) -> String {
    format_timestamp(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_component_badge_only_reports_ready_unconsumed_updates_or_restart() {
        let lang=crate::i18n::Lang::new("en");
        let mut value=serde_json::json!({"componentUpdates":{"running":false,"plan":{"id":"one","nativeApplySupported":true,"items":[
            {"id":"backend","state":"deferred","label":"Nexus Backend","targetVersion":"9.1.0"},
            {"id":"runtime-nexus","state":"ready","label":"Standard runtime","targetVersion":"runtime-fixture"}
        ]}}});
        let (badge,body)=top_status(&parse(&value),&lang).unwrap();
        assert!(badge.contains("Update"));assert!(body.contains("runtime-fixture"));assert!(!body.contains("9.1.0"));
        value["componentUpdates"]["running"]=true.into();assert!(top_status(&parse(&value),&lang).is_none());
        value["componentUpdates"]["running"]=false.into();value["componentUpdates"]["result"]=serde_json::json!({"planId":"one"});
        assert!(top_status(&parse(&value),&lang).is_none());
        value["componentRestartRequired"]=true.into();assert!(top_status(&parse(&value),&lang).unwrap().0.contains("Restart"));
    }


    #[test]
    fn ordering_and_recent_installed_follow_source() {
        let snapshot = parse(&serde_json::json!({
            "games": [
                {"id": "a", "title": "A", "path": "/a", "installState": "ready", "addedAt": "2026-01-01T00:00:00Z", "installedAt": "2026-05-01T00:00:00Z"},
                {"id": "b", "title": "B", "path": "/b", "installState": "ready", "addedAt": "2026-02-01T00:00:00Z"},
                {"id": "c", "title": "C", "path": "/c", "installState": "incomplete", "addedAt": "2026-06-01T00:00:00Z"},
                {"id": "d", "title": "D", "path": "/d", "installState": "ready", "addedAt": "2026-04-01T00:00:00Z"}
            ],
            "downloads": [{"id": "t", "title": "D", "productId": "P", "destination": "/d", "status": "running", "progress": null, "phase": "x", "log": [], "startedAt": "", "gameId": "d"}]
        }));
        let recent: Vec<String> = recently_installed(&snapshot).into_iter().map(|game| game.id).collect();
        // d is filtered (active download), c is incomplete.
        assert_eq!(recent, vec!["a".to_string(), "b".to_string()]);
        let ordered: Vec<String> = ordered_downloads(&snapshot).into_iter().map(|task| task.status).collect();
        assert_eq!(ordered, vec!["running".to_string()]);
    }

    #[test]
    fn played_shelf_uses_launch_history_not_install_time_and_matches_primary_action(){
        let snapshot=parse(&serde_json::json!({"games":[
            {"id":"new-install","title":"Not played","addedAt":"2026-12-01T00:00:00Z"},
            {"id":"older","title":"Earlier","lastPlayedAt":"2026-11-01T10:00:00Z"},
            {"id":"latest","title":"Latest","lastPlayed":"2026-11-22T10:00:00Z"}
        ]}));
        let ids:Vec<_>=recently_played(&snapshot).into_iter().map(|g|g.id).collect();assert_eq!(ids,vec!["latest","older"]);assert_eq!(home_recent(&snapshot,None,|_|None)[0].id,"latest");
    }
    #[test]
    fn size_and_eta_formatting() {
        // 1536 MiB is 1.5 GiB only when expressed in GiB units.
        assert_eq!(size_text(1536.0 * 1024.0 * 1024.0), "1.5 GiB");
        assert_eq!(size_text(1536.0 * 1024.0), "1.5 MiB");
        assert_eq!(size_text(5.0 * 1024.0 * 1024.0), "5.0 MiB");
        assert_eq!(estimate_time_remaining(Some("1.0 MiB/s"), Some(0.0), Some(3.0 * 1024.0 * 1024.0)), Some("~3s left".into()));
        assert_eq!(estimate_time_remaining(Some("1.0 MiB/s"), Some(5.0), Some(5.0)), None);
    }
}
