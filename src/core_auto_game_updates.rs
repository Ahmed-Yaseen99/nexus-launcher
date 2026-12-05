//! Opt-in automatic installed-game updates. The scheduler never downloads
//! anything itself: it only writes the same guarded owned update request that
//! `update-installed-game` writes, and only after a verified background check
//! proved a newer version for the exact current installed scope. Dispatcher
//! admission still re-verifies account, market, license, install state and the
//! unchanged game folder, and every failure stays a one-shot terminal row.
use crate::core_install_queue::waiting::Waiting;
use serde_json::Value;
use std::{collections::HashSet, os::unix::fs::MetadataExt, path::Path};

/// Freshness of the verified check row. Matches the background check's own
/// scope: an older row means the version evidence is not current any more.
const FRESH_SECS: i64 = 1800;

/// The verified row must name both the saved game folder and the installed
/// version it verified, and both must still match the saved game. A row without
/// an explicit binding (written by an older launcher) never authorizes an update.
fn evidence(game: &Value, row: &Value, now: chrono::DateTime<chrono::Utc>) -> bool {
    let Some(path) = game["path"].as_str().filter(|path| !path.is_empty()) else { return false };
    let Some(installed) = game["installedVersion"].as_str() else { return false };
    row.get("error").is_none()
        && row["checking"].as_bool() != Some(true)
        && row["available"] == true
        && row["path"].as_str() == Some(path)
        && row["installedVersion"].as_str() == Some(installed)
        && row["checkedAt"]
            .as_str()
            .and_then(|stamp| chrono::DateTime::parse_from_rfc3339(stamp).ok())
            .is_some_and(|stamp| (0..FRESH_SECS).contains(&now.signed_duration_since(stamp).num_seconds()))
        && row["latestVersion"].as_str().is_some_and(|latest| {
            crate::core_game_updates::version(latest) > crate::core_game_updates::version(installed)
        })
}

/// The games a verified background check may authorize right now: currently
/// eligible Store games whose latest check verified a strictly newer version for
/// the scope they still have.
pub(crate) fn candidates(games: &[Value], updates: &Value, now: chrono::DateTime<chrono::Utc>) -> Vec<String> {
    games.iter()
        .filter(|game| crate::core_game_updates::eligible(game))
        .filter(|game| game["id"].as_str().is_some_and(|id| updates.get(id).is_some_and(|row| evidence(game, row, now))))
        .filter_map(|game| game["id"].as_str().map(str::to_owned))
        .collect()
}

/// Remember each version attempted, including jobs that fail before the SDK
/// creates a receipt. Do not evict old entries and retry them in a busy loop.
#[derive(Default)]
pub(crate) struct Attempts(HashSet<(String, String, String)>);
impl Attempts {
    fn admit(&mut self, id:&str, installed:&str, latest:&str)->bool {
        self.0.len()<512 && self.0.insert((id.into(),installed.into(),latest.into()))
    }
}

/// Pure admission rule. A launcher that is playing, launching, signing in,
/// transferring, checking or preparing anything is never a candidate, so the
/// schedule runs only after a completed background check while no other writer
/// owns the queue. The scheduler separately acquires the profile lease before
/// touching the live dispatcher.
pub(crate) fn idle(snapshot: &Value, connectivity_online: bool, queue_idle: bool) -> bool {
    let auth = &snapshot["auth"];
    snapshot["settings"]["firstRunCompleted"] == true
        && crate::core_settings::auto_game_updates(&snapshot["settings"])
        && !(snapshot["gameOperation"]["cloudSaveWarning"].is_string() && snapshot["cloudSaveWarningAcknowledged"]!=true)
        && connectivity_online
        && auth["stored"] == true
        && auth["running"] != true
        && snapshot["credentialStore"]["provider"] == "portable"
        && snapshot["gameOperation"]["status"].as_str()
            .is_none_or(|status| !matches!(status, "preparing" | "running" | "stopping" | "finalizing"))
        && !snapshot["gameUpdates"]
            .as_object()
            .is_some_and(|rows| rows.values().any(|row| row["checking"].as_bool() == Some(true)))
        && queue_idle
}

pub(crate) struct Ready<'a> {
    pub configured: &'a str,
    pub account: &'a str,
    pub rows: &'a [Value],
}

fn has_existing_update(rows:&[Value], id:&str)->bool {
    rows.iter().any(|row| row["gameId"]==id && row["kind"]=="update"
        && matches!(row["status"].as_str(),Some("queued"|"running"|"paused"|"failed"|"cancelled")))
}

/// Submit at most one update to Core's actual dispatcher. Keep durable failed
/// or interrupted attempts for an explicit user decision in the queue.
pub(crate) fn schedule(profile:&Path,snapshot:&Value,ready:Ready<'_>,waiting:&mut Waiting,
                       attempts:&mut Attempts,now:chrono::DateTime<chrono::Utc>)->bool {
    let games=snapshot["games"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let Some((id,installed,latest))=candidates(games,&snapshot["gameUpdates"],now).into_iter().find_map(|id| {
        if has_existing_update(ready.rows,&id){return None;}
        let game=games.iter().find(|game|game["id"]==id)?;
        let installed=game["installedVersion"].as_str()?;
        let latest=snapshot["gameUpdates"][&id]["latestVersion"].as_str()?;
        let candidate=(id,installed.to_owned(),latest.to_owned());
        (!attempts.0.contains(&candidate)&&attempts.0.len()<512).then_some(candidate)
    }) else{return false;};
    let Ok(owner)=std::fs::metadata("/proc/self").map(|m|m.uid()) else{return false;};
    let Ok(lease)=crate::core::profile_directory(profile,owner) else{return false;};
    if lease.try_lock().is_err(){return false;}
    let Ok(fresh)=crate::core::snapshot(profile) else{return false;};
    let Some(game)=games.iter().find(|game|game["id"]==id) else{return false;};
    if !crate::core_settings::auto_game_updates(&fresh["settings"])
        || fresh["settings"]["market"].as_str().unwrap_or("neutral")!=ready.configured
        || !fresh["games"].as_array().is_some_and(|rows|rows.contains(game)){return false;}
    let (Some(product),Some(path))=(game["storeId"].as_str(),game["path"].as_str()) else{return false;};
    if waiting.attach(profile).is_err() || waiting.has_ready_work(){return false;}
    if !attempts.admit(&id,&installed,&latest){return false;}
    waiting.enqueue_bound_update(profile,&id,ready.configured,ready.account,None,ready.rows,Some((product,path,&installed))).is_ok()
}

#[cfg(test)]
#[path = "core_auto_game_updates_tests.rs"]
mod tests;
