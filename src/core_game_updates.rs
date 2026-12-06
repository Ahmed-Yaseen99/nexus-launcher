//! Read-only native SDK message9. No catalog/version inference or install action.
use crate::core::{invalid, StoreReadScope};
use serde_json::{json, Map, Value};
use std::{
    io::{self, Read, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
const MAGIC: u32 = 0x58445358;
pub(crate) fn version(value: &str) -> Option<[u16; 4]> {
    if value.len() > 64 {
        return None;
    }
    let parts = value.split('.').collect::<Vec<_>>();
    if parts.len() != 4
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    Some([
        parts[0].parse().ok()?,
        parts[1].parse().ok()?,
        parts[2].parse().ok()?,
        parts[3].parse().ok()?,
    ])
}
fn field<'a>(doc: &'a roxmltree::Document<'_>, name: &str) -> io::Result<Option<&'a str>> {
    let mut nodes = doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == name);
    let value = nodes.next().and_then(|n| n.text());
    if nodes.next().is_some() {
        return Err(invalid("Ambiguous update response"));
    }
    Ok(value)
}
pub(crate) fn result(xml: &str, installed: &str, candidate_path: Option<&str>) -> io::Result<Value> {
    if xml.len() > 65535 {
        return Err(invalid("Update response too large"));
    }
    let doc = roxmltree::Document::parse(xml).map_err(|_| invalid("Invalid update response"))?;
    let latest =
        field(&doc, "LatestVersion")?.ok_or_else(|| invalid("No verified latest version"))?;
    let left = version(installed).ok_or_else(|| invalid("Invalid installed package version"))?;
    let right = version(latest).ok_or_else(|| invalid("Invalid latest package version"))?;
    let hr = field(&doc, "HResult")?.and_then(|s| s.parse::<u32>().ok());
    let verified = (hr == Some(0) && field(&doc, "Checked")? == Some("true"))
        || (hr == Some(0x80004001) && field(&doc, "ErrorStage")? == Some("version-comparison"));
    if !verified {
        return Err(invalid(
            "The account service did not verify update availability",
        ));
    }
    // checkedAt only orders verified results. `path` and `installedVersion`
    // record which installed candidate was verified, so a later reinstall or
    // runtime rebuild cannot inherit freshness from a row about other files.
    Ok(json!({"checking":false,"checkedAt":chrono::Utc::now().to_rfc3339(),"latestVersion":latest,
        "available":right>left,"installedVersion":installed,"path":candidate_path}))
}
fn read_exact(
    stream: &mut UnixStream,
    buffer: &mut [u8],
    stop: &AtomicBool,
    deadline: Instant,
) -> io::Result<()> {
    let mut offset = 0;
    while offset < buffer.len() {
        if stop.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Update check cancelled",
            ));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Update check timed out",
            ));
        }
        match stream.read(&mut buffer[offset..]) {
            Ok(0) => return Err(invalid("Update service disconnected")),
            Ok(n) => offset += n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                ()
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
fn exchange(
    stream: &mut UnixStream,
    product: &str,
    installed: &str,
    candidate_path: Option<&str>,
    stop: &AtomicBool,
) -> io::Result<Value> {
    if !crate::core_entitlements::product_id(product) || version(installed).is_none() {
        return Err(invalid(
            "A Store id and four-part installed version are required",
        ));
    }
    stream.set_read_timeout(Some(Duration::from_millis(75)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let body=format!("<Request><ProductId>{product}</ProductId><InstalledVersion>{installed}</InstalledVersion></Request>");
    let mut header = [0u8; 8];
    header[..4].copy_from_slice(&MAGIC.to_le_bytes());
    header[4..6].copy_from_slice(&9u16.to_le_bytes());
    header[6..].copy_from_slice(&(body.len() as u16).to_le_bytes());
    stream.write_all(&header)?;
    stream.write_all(body.as_bytes())?;
    let deadline = Instant::now() + Duration::from_secs(65);
    read_exact(stream, &mut header, stop, deadline)?;
    if u32::from_le_bytes(header[..4].try_into().unwrap()) != MAGIC
        || !matches!(u16::from_le_bytes(header[4..6].try_into().unwrap()), 9 | 10)
    {
        return Err(invalid("Unsupported update service response"));
    }
    let mut raw = vec![0; u16::from_le_bytes(header[6..8].try_into().unwrap()) as usize];
    read_exact(stream, &mut raw, stop, deadline)?;
    result(
        std::str::from_utf8(&raw).map_err(|_| invalid("Invalid update response encoding"))?,
        installed,
        candidate_path,
    )
}
fn error() -> Value {
    json!({"checking":false,"checkedAt":chrono::Utc::now().to_rfc3339(),"error":"Update availability could not be verified by the captured account service."})
}

fn read_only_reply(raw: &[u8], game: &Value, installed: &str, owner: &str) -> io::Result<(Value, String)> {
    let reply: Value = serde_json::from_slice(raw)?;
    if reply == json!({"schema":1,"state":"session-unavailable"}) {
        return Err(io::Error::new(io::ErrorKind::WouldBlock, "Store credentials need to be refreshed after the current operation."));
    }
    let bad = || invalid("The Store version reply did not match this game and account");
    if reply.as_object().map(Map::len) != Some(7) || reply["schema"] != 1 || reply["productId"] != game["storeId"]
        || reply["installedVersion"] != installed || reply["account"] != owner {
        return Err(bad());
    }
    let binding = crate::core_entitlements::store_binding(&reply).ok_or_else(bad)?.to_owned();
    let checked = reply["checkedAt"].as_str().filter(|s| s.len() <= 50)
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).ok_or_else(bad)?;
    let elapsed = chrono::Utc::now().signed_duration_since(checked.with_timezone(&chrono::Utc)).num_milliseconds();
    if !(-5_000..60_000).contains(&elapsed) { return Err(bad()); }
    let latest = reply["latestVersion"].as_str().ok_or_else(bad)?;
    let available = version(latest).ok_or_else(bad)? > version(installed).ok_or_else(bad)?;
    Ok((json!({"checking":false,"checkedAt":checked.to_rfc3339(),"latestVersion":latest,
        "available":available,"installedVersion":installed,"path":game["path"]}), binding))
}

type Target = crate::core_game_update_plan::Target;

#[derive(Default)]
struct Results { rows: Map<String, Value>, targets: Vec<(String, Target)> }

fn read_only_versions(profile: &Path, games: &[Value], owner: &str, stop: &AtomicBool) -> io::Result<Results> {
    use std::os::unix::process::CommandExt;
    let uid = std::fs::metadata("/proc/self")?.uid();
    let binary = crate::core_account::cli(uid)?;
    let stopped = || stop.load(Ordering::Acquire);
    let mut help = crate::core_account::portable_command(profile, &binary);
    help.arg0("xodus-cli").args(["game-version", "--help"]);
    let probe = crate::core_account::read_bounded_until_cancelled(&mut help, 16 * 1024, Duration::from_secs(3), stopped);
    let marker = "Nexus capabilities: store-version-read-only-v1";
    if !probe.is_ok_and(|bytes| std::str::from_utf8(&bytes).is_ok_and(|help| help.lines().any(|line| line == marker))) {
        return Err(invalid("This backend cannot check for updates during a game or download."));
    }
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut output = Map::new();
    let mut binding = None;
    let mut targets = Vec::new();
    for game in games {
        if stopped() { return Err(io::ErrorKind::Interrupted.into()); }
        let id = game["id"].as_str().unwrap();
        let result = (|| -> io::Result<_> {
            let target = Target::capture_concurrent(profile, game)?;
            let product = game["storeId"].as_str().ok_or_else(|| invalid("Missing Store product"))?;
            let mut command = crate::core_account::portable_command(profile, &binary);
            command.args(["game-version", "--json", "--product", product, "--installed-version", &target.version]);
            let time = Duration::from_secs(50).min(deadline.saturating_duration_since(Instant::now()));
            if time.is_zero() { return Err(io::ErrorKind::TimedOut.into()); }
            let bytes = crate::core_account::read_bounded_until_cancelled(&mut command, 8192, time, stopped)?;
            let (row, current) = read_only_reply(&bytes, game, &target.version, owner)?;
            target.assert_current(profile)?;
            Ok((row, current, target))
        })();
        match result {
            Ok((row, current, target)) => {
                if binding.as_ref().is_some_and(|prior| prior != &current) { return Err(invalid("The Store session changed during the update check")); }
                binding = Some(current);
                targets.push((id.to_owned(), target));
                output.insert(id.into(), row);
            }
            Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => return Err(error),
            Err(_) => { output.insert(id.into(), error()); }
        }
    }
    if let Some(binding) = binding {
        if !crate::core_entitlements::display_account_current(profile, owner, Some(&binding), stopped) {
            return Err(invalid("The Store session changed during the update check"));
        }
    }
    Ok(Results { rows: output, targets })
}

pub(crate) fn concurrent_targets(games: Vec<Value>, running: Option<&Value>, transfer: Option<&Value>) -> Vec<Value> {
    let mut ids = std::collections::HashSet::new();
    let mut duplicates = std::collections::HashSet::new();
    for game in &games {
        if let Some(id) = game["id"].as_str() { if !ids.insert(id) { duplicates.insert(id.to_owned()); } }
    }
    // Managed projections need not supply installedVersion. The worker reads
    // it from the exact complete receipt and verified manifest instead.
    games.into_iter().filter(|game| ready_store(game) && !duplicates.contains(game["id"].as_str().unwrap())
        && running.is_none_or(|active| !crate::core_game_content::overlaps_transfer(game, active))
        && transfer.is_none_or(|active| !crate::core_game_content::overlaps_transfer(game, active))).collect()
}
fn run(profile: PathBuf, games: Vec<Value>, stop: Arc<AtomicBool>) -> Map<String, Value> {
    let mut rows = Map::new();
    let work = (|| -> io::Result<()> {
        let owner = std::fs::metadata("/proc/self")?.uid();
        let root = crate::core::profile_directory(&profile, owner)?;
        let dir = tempfile::Builder::new()
            .prefix("update-check-")
            .tempdir_in(crate::core::beneath(&root))?;
        let log = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.path().join("service.log"))?;
        let service = crate::core_game_service::GameService::start_update_check(
            &profile,
            dir.path(),
            &stop,
            &log,
        )?;
        for game in &games {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let checked = (|| -> io::Result<Value> {
                let path = game["path"]
                    .as_str()
                    .ok_or_else(|| invalid("Missing saved game directory"))?;
                let inspected = crate::core_import::inspect(Path::new(path))?;
                let product = inspected["storeId"]
                    .as_str()
                    .ok_or_else(|| invalid("Missing installed Store id"))?;
                let installed = inspected["installedVersion"]
                    .as_str()
                    .ok_or_else(|| invalid("Missing installed version"))?;
                let mut stream = UnixStream::connect(&service.socket_path)?;
                exchange(&mut stream, product, installed, Some(path), &stop)
            })();
            if stop.load(Ordering::Acquire) {
                break;
            }
            rows.insert(
                game["id"].as_str().unwrap().into(),
                checked.unwrap_or_else(|_| error()),
            );
        }
        drop(service);
        Ok(())
    })();
    if work.is_err() && !stop.load(Ordering::Acquire) {
        for game in &games {
            rows.insert(game["id"].as_str().unwrap().into(), error());
        }
    }
    rows
}
fn valid_targets(games: &[Value]) -> bool {
    !games.is_empty()
        && games.len() <= 2048
        && games
            .iter()
            .all(|g| g["id"].is_string() && g["path"].is_string())
}
pub(crate) fn read_one(profile: &Path, game: &Value, stop: Arc<AtomicBool>) -> io::Result<Value> {
    let id = game["id"]
        .as_str()
        .ok_or_else(|| invalid("Missing saved game id"))?;
    let value = run(profile.to_owned(), vec![game.clone()], stop)
        .remove(id)
        .ok_or_else(|| invalid("Update verification cancelled"))?;
    if value.get("error").is_some() {
        Err(invalid("The account service could not verify this update"))
    } else {
        Ok(value)
    }
}
pub(crate) struct Check {
    pub request: String,
    pub owner: String,
    pub background: bool,
    previous: Map<String, Value>,
    ids: Vec<String>,
    stop: Arc<AtomicBool>,
    job: Option<JoinHandle<Results>>,
    concurrent: Option<Concurrent>,
}

struct Concurrent { scope: StoreReadScope, profile: PathBuf, market: String, games: Vec<Value> }
impl Check {
    pub fn start(
        profile: &Path,
        request: &str,
        owner: &str,
        games: Vec<Value>,
        data: &mut Value,
        background: bool,
        concurrent: bool,
    ) -> io::Result<Self> {
        if !valid_targets(&games) {
            return Err(invalid("Choose saved installed games for the update check"));
        }
        if !background && !concurrent {
            let uid = std::fs::metadata("/proc/self")?.uid();
            crate::core_account::game_service(uid)?;
            crate::core_account::existing_store(profile, uid)?
                .ok_or_else(|| invalid("Sign in before checking game updates"))?;
        }
        let ids = games
            .iter()
            .map(|g| g["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        let mut previous = Map::new();
        if !data["gameUpdates"].is_object() {
            data["gameUpdates"] = json!({});
        }
        for id in &ids {
            if let Some(old) = data["gameUpdates"].get(id) {
                previous.insert(id.clone(), old.clone());
            }
        }
        let stop = Arc::new(AtomicBool::new(false));
        let profile = profile.to_owned();
        let scope = if concurrent {
            let scope = StoreReadScope::capture(&profile).ok_or_else(|| invalid("Sign in before checking game updates"))?;
            if !scope.committed_account() { return Err(invalid("The Store session does not support a read-only update check yet.")); }
            Some(Concurrent { scope,
                profile:profile.clone(),market:data["settings"]["market"].as_str().unwrap_or("neutral").into(),games:games.clone() })
        } else { None };
        let account = owner.to_owned();
        let cancel = stop.clone();
        let job = thread::Builder::new()
            .name("game-update-read".into())
            .spawn(move || {
                if !concurrent { return Results { rows: run(profile, games, cancel), ..Results::default() }; }
                read_only_versions(&profile, &games, &account, &cancel).unwrap_or_else(|failure| Results {
                    rows: games.iter().map(|g| (g["id"].as_str().unwrap().to_owned(),
                        json!({"checking":false,"error":failure.to_string()}))).collect(), ..Results::default()
                })
            })?;
        for id in &ids {
            let mut row = data["gameUpdates"]
                .get(id)
                .cloned()
                .unwrap_or_else(|| json!({}));
            row["checking"] = true.into();
            data["gameUpdates"][id] = row;
        }
        Ok(Self {
            request: request.into(),
            owner: owner.into(),
            background,
            previous,
            ids,
            stop,
            job: Some(job),
            concurrent: scope,
        })
    }
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::Release);
    }
    // Called by Core before it dispatches Play. Joining the cancelled helper
    // belongs to the preparation worker, never the UI/Core request loop.
    pub(crate) fn preempt(&mut self, data: &mut Value) -> Drain {
        self.cancel();
        restore(data, &self.ids, &self.previous);
        Drain(self.job.take())
    }
    pub fn finished(&self) -> bool {
        self.job.as_ref().is_some_and(JoinHandle::is_finished)
    }
    pub(crate) fn concurrent(&self) -> bool { self.concurrent.is_some() }
    pub fn settle(&mut self, data: &mut Value, owner: Option<&str>) -> bool {
        let mut results = self.job.take().and_then(|j| j.join().ok());
        if let (Some(check), Some(results)) = (&self.concurrent, &mut results) {
            for (id, target) in &results.targets {
                if target.assert_current(&check.profile).is_err() { results.rows.insert(id.clone(), error()); }
            }
        }
        let rows = results.map(|result| result.rows);
        let owner_current = owner == Some(self.owner.as_str()) && self.concurrent.as_ref().is_none_or(|check|
            check.scope.market_current(&check.profile, &check.market));
        let cancelled = self.stop.load(Ordering::Acquire) || !owner_current;
        if !owner_current {
            if let Some(map) = data["gameUpdates"].as_object_mut() {
                for id in &self.ids {
                    map.remove(id);
                }
            }
        } else if cancelled && self.concurrent.is_some() {
            restore(data, &self.ids, &self.previous);
        } else if cancelled || self.background {
            restore(data, &self.ids, &self.previous);
            if let Some(rows) = rows {
                for (id, row) in rows {
                    if !self.background || row.get("error").is_none() {
                        data["gameUpdates"][&id] = row;
                    }
                }
            }
        } else {
            for id in &self.ids {
                if self.concurrent.as_ref().is_some_and(|check| {
                    let captured = check.games.iter().find(|row| row["id"] == id.as_str());
                    let current = data["games"].as_array().into_iter().flatten().find(|row| row["id"] == id.as_str());
                    !captured.zip(current).is_some_and(|(before, after)| before == after)
                }) {
                    if let Some(map) = data["gameUpdates"].as_object_mut() { map.remove(id); }
                    continue;
                }
                data["gameUpdates"][id] = rows
                    .as_ref()
                    .and_then(|r| r.get(id))
                    .cloned()
                    .unwrap_or_else(error);
            }
        }
        cancelled
    }
}
pub(crate) struct Drain(Option<JoinHandle<Results>>);
impl Drop for Drain {
    fn drop(&mut self) {
        if let Some(job) = self.0.take() {
            let _ = job.join();
        }
    }
}

fn ready_store(game: &Value) -> bool {
    game["installState"] == "ready"
        && game["id"].is_string()
        && game["path"].is_string()
        && game["storeId"]
            .as_str()
            .is_some_and(crate::core_entitlements::product_id)
}

pub(crate) fn eligible(game: &Value) -> bool {
    ready_store(game) && game["installedVersion"]
            .as_str()
            .and_then(version)
            .is_some()
}
pub(crate) fn blocks_request(comparison: bool, preview: bool, method: &str) -> bool {
    (preview || (comparison && method != "launch-game"))
        && crate::core_vc_runtime::blocks_mutation(method)
}

/// A metadata-only check of other games must not hold the current transfer's
/// stop/pause controls hostage. File deletion and checkpoint admission stay gated.
pub(crate) fn concurrent_control(method: &str, args: &[Value], active: impl Fn(&str) -> bool) -> bool {
    match (method, args) {
        ("pause-download" | "resume-download", [id]) => id.as_str().is_some_and(&active),
        ("cancel-download", [id, keep]) if keep == "keep" => id.as_str().is_some_and(active),
        _ => false,
    }
}

const FRESH_SECS: i64 = 1800;
/// `games` are the saved-game rows. The background check targets every ready
/// Store game with a verified four-part installed version. Its row is verified
/// when a successful check newer than 30 minutes exists, but only for that
/// game's currently recorded path and installed version: a reinstall or a new
/// component build must be checked again rather than inherit an old row.
pub(crate) fn candidate_scope(games: &[Value], updates: &Value, now: chrono::DateTime<chrono::Utc>) -> Vec<Value> {
    games
        .iter()
        .filter(|game| eligible(game))
        .filter(|game| {
            let Some(id) = game["id"].as_str() else { return false };
            let Some(row) = updates.get(id) else { return true };
            // A failed row keeps checkedAt but is not a verified check.
            let failed = matches!(row.get("error"), Some(error) if !error.is_null());
            if failed || row.get("checking").is_some_and(|v| v != false) || row["checkedAt"].as_str().is_none() {
                return true;
            }
            let recorded = |key: &str, current: Option<&Value>| {
                row.get(key).map_or(current.is_none(), |value| Some(value) == current)
            };
            let fresh = recorded("path", game.get("path"))
                && recorded("installedVersion", game.get("installedVersion"))
                && row["checkedAt"]
                    .as_str()
                    .and_then(|stamp| chrono::DateTime::parse_from_rfc3339(stamp).ok())
                    .is_some_and(|stamp| (0..FRESH_SECS).contains(&now.signed_duration_since(stamp).num_seconds()));
            !fresh
        })
        .cloned()
        .collect()
}
/// A pending passive recovery row (paused or recovered checkpoint that the
/// launcher did not start and is not transferring) is not an active transfer:
/// it must not suppress game update checks. An active download still does.
pub(crate) fn passive_download(download: &Value) -> bool {
    (download["status"] == "paused" && (download["recovered"]==true || download["waiting"]==true))
        || (download["status"] == "queued" && download["waiting"] == true)
}
/// Read-only overlap rule for the check-game-updates request. Component
/// discovery is a read-only planner probe; only a component apply, account
/// session, install/transfer, Play or runtime import owns the inputs this
/// check captures.
#[allow(clippy::too_many_arguments)]
pub(crate) fn requestable(
    preview: bool,
    update_check: bool,
    play: bool,
    launching: bool,
    install: bool,
    vc: bool,
    login: bool,
    cancel_download: bool,
    runtime_probe: bool,
    vc_probe: bool,
    steam: bool,
    components_applying: bool,
    runtime_import: bool,
    content: bool,
) -> Result<(), &'static str> {
    // Match the launcher's own admission text so the user sees one reason.
    if preview || update_check {
        return Err("Finish the active game, installation, sign-in or component operation first");
    }
    if play || launching || install || vc || login || cancel_download || runtime_probe || vc_probe || steam {
        return Err("Finish the active game, installation or sign-in operation first");
    }
    if components_applying {
        return Err("Wait for the current component update to finish");
    }
    if runtime_import {
        return Err("Finish the active runtime operation before checking game updates");
    }
    if content {
        return Err("Finish the active content transfer before checking game updates");
    }
    Ok(())
}
pub(crate) fn background_arg(args: &[Value]) -> bool {
    matches!(args,[arg] if *arg==json!({"background":true}))
}
fn restore(data: &mut Value, ids: &[String], previous: &Map<String, Value>) {
    for id in ids {
        if let Some(old) = previous.get(id) {
            data["gameUpdates"][id] = old.clone();
        } else if let Some(map) = data["gameUpdates"].as_object_mut() {
            map.remove(id);
        }
    }
}
impl Drop for Check {
    fn drop(&mut self) {
        self.cancel();
        if let Some(job) = self.job.take() {
            let _ = job.join();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_check_only_targets_distinct_ready_games() {
        let game = |id, product, path| json!({"id":id,"storeId":product,"path":path,"installedVersion":"1.0.0.0","installState":"ready"});
        let mut unrelated = game("other", "AAA000000003", "/library/other");
        unrelated.as_object_mut().unwrap().remove("installedVersion");
        let same_target = game("alias", "AAA000000004", "/library/transfer/game");
        let duplicates = game("duplicate", "AAA000000005", "/library/duplicate");
        let games = vec![game("playing", "AAA000000001", "/library/play"), game("transfer", "AAA000000002", "/library/transfer"),
            same_target, duplicates.clone(), duplicates, unrelated.clone()];
        let playing = json!({"gameId":"playing","destination":"/library/play"});
        let transfer = json!({"gameId":"transfer","destination":"/library/transfer"});
        assert_eq!(concurrent_targets(games, Some(&playing), Some(&transfer)), vec![unrelated]);
        let owns = |id: &str| id == "transfer";
        assert!(concurrent_control("pause-download", &[json!("transfer")], owns));
        assert!(concurrent_control("resume-download", &[json!("transfer")], owns));
        assert!(concurrent_control("cancel-download", &[json!("transfer"),json!("keep")], owns));
        assert!(!concurrent_control("cancel-download", &[json!("transfer"),json!("delete-files"),json!("review")], owns));
        assert!(!concurrent_control("resume-download", &[json!("checkpoint")], owns));
    }

    #[test]
    fn read_only_comparison_reply_rejects_stale_unbound_or_mismatched_results() {
        let game = json!({"storeId":"AAA000000001","path":"/library/one"});
        let base = json!({"schema":1,"productId":"AAA000000001","installedVersion":"1.0.0.0","latestVersion":"2.0.0.0",
            "account":"owner","storeBinding":"license:12345678-9abc-4def-8123-456789abcdef:","checkedAt":chrono::Utc::now().to_rfc3339()});
        let decode = |row: &Value| read_only_reply(&serde_json::to_vec(row).unwrap(), &game, "1.0.0.0", "owner");
        let (row, binding) = decode(&base).unwrap();
        assert_eq!(row["available"], true);
        assert!(row["storeBinding"].is_null());
        assert_eq!(binding, base["storeBinding"].as_str().unwrap());
        for (key, value) in [("account",json!("other")),("productId",json!("AAA000000002")),("latestVersion",json!("65536.0.0.0")),
            ("installedVersion",json!("1.1.0.0")),("storeBinding",Value::Null),("checkedAt",json!("2000-01-01T00:00:00Z"))] {
            let mut changed = base.clone(); changed[key] = value;
            assert!(decode(&changed).is_err(), "{key}");
        }
        assert_eq!(decode(&json!({"schema":1,"state":"session-unavailable"})).unwrap_err().kind(), io::ErrorKind::WouldBlock);
    }
    #[test]
    fn startup_updates_play_preempts_a_real_pending_socket_without_waiting_for_store() {
        use std::sync::mpsc::channel;
        let (mut client, mut remote) = UnixStream::pair().unwrap();
        remote
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let (drained, drain_result) = channel();
        let (finish, hold_worker) = channel();
        let worker = thread::spawn(move || {
            let result = exchange(&mut client, "9NJDD0JGPP2Q", "1.0.0.0", None, &worker_stop);
            drained.send(result.unwrap_err().kind()).unwrap();
            hold_worker.recv_timeout(Duration::from_secs(3)).unwrap();
            Results::default()
        });
        let mut header = [0; 8];
        remote.read_exact(&mut header).unwrap();
        assert_eq!(u16::from_le_bytes(header[4..6].try_into().unwrap()), 9);
        let mut check = Check {
            request: "startup".into(),
            owner: "same".into(),
            background: true,
            previous: Map::new(),
            ids: vec!["a".into()],
            stop,
            job: Some(worker),
            concurrent: None,
        };
        let mut data = json!({"gameUpdates":{"a":{"checking":true}}});
        assert!(!blocks_request(true, false, "launch-game"));
        assert!(blocks_request(true, false, "update-game"));
        assert!(
            blocks_request(true, true, "launch-game"),
            "explicit update preparation still protects its target"
        );
        let pending = check.preempt(&mut data);
        drop(check);
        assert!(data["gameUpdates"].get("a").is_none());
        // The peer never sends any version result. Core can immediately send
        // the Play preparation snapshot while the owned worker is still joined
        // later in its background cleanup path.
        assert_eq!(
            drain_result
                .recv_timeout(Duration::from_millis(500))
                .unwrap(),
            io::ErrorKind::Interrupted
        );
        finish.send(()).unwrap();
        drop(pending);
    }

    #[test]
    fn startup_updates_only_targets_ready_store_games_and_background_failures_are_silent() {
        let ready = json!({"id":"a","path":"/inert","storeId":"9NJDD0JGPP2Q","installedVersion":"1.0.0.0","installState":"ready"});
        assert!(eligible(&ready));
        for patch in [
            json!({"installedVersion":"1.0"}),
            json!({"installState":"incomplete"}),
            json!({"storeId":null}),
        ] {
            let mut game = ready.clone();
            game.as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            assert!(!eligible(&game));
        }
        assert!(background_arg(&[json!({"background":true})]));
        assert!(!background_arg(&[json!({"background":true,"gameId":"a"})]));
        let job = thread::spawn(|| {
            Results { rows: Map::from_iter([
                ("a".into(), error()),
                (
                    "b".into(),
                    json!({"checking":false,"available":true,"latestVersion":"2.0.0.0"}),
                ),
            ]), ..Results::default() }
        });
        let before = json!({"checking":false,"available":false,"latestVersion":"1.0.0.0"});
        let mut check = Check {
            request: "startup".into(),
            owner: "store".into(),
            background: true,
            previous: Map::from_iter([("a".into(), before.clone())]),
            ids: vec!["a".into(), "b".into()],
            stop: Arc::new(AtomicBool::new(false)),
            job: Some(job),
            concurrent: None,
        };
        let mut data = json!({"gameUpdates":{"a":{"checking":true},"b":{"checking":true}}});
        assert!(!check.settle(&mut data, Some("store")));
        assert_eq!(data["gameUpdates"]["a"], before);
        assert_eq!(data["gameUpdates"]["b"]["available"], true);
    }

    #[test]
    fn check_admission_matches_existing_2048_saved_game_contract() {
        let rows = vec![json!({"id":"fixture","path":"/unexecuted"}); 2048];
        assert!(valid_targets(&rows));
        let mut too_many = rows;
        too_many.push(json!({"id":"extra","path":"/unexecuted"}));
        assert!(!valid_targets(&too_many));
        assert!(!valid_targets(&[]));
        assert!(!valid_targets(&[json!({"id":"missing-path"})]));
    }
    #[test]
    fn accepts_only_authenticated_comparison_including_sanitized_sdk_e_notimpl() {
        assert_eq!(result("<Response><HResult>0</HResult><Checked>true</Checked><LatestVersion>2.0.0.0</LatestVersion></Response>","1.65535.0.0",None).unwrap()["available"],true);
        assert_eq!(result("<Response><HResult>2147500033</HResult><ErrorStage>version-comparison</ErrorStage><LatestVersion>1.0.0.0</LatestVersion></Response>","2.0.0.0",None).unwrap()["available"],false);
        for xml in ["<Response><HResult>0</HResult><Checked>false</Checked><LatestVersion>3.0.0.0</LatestVersion></Response>","<Response><HResult>2147500033</HResult><ErrorStage>license</ErrorStage><LatestVersion>3.0.0.0</LatestVersion></Response>","<Response><HResult>0</HResult><Checked>true</Checked><LatestVersion>65536.0.0.0</LatestVersion></Response>"]{assert!(result(xml,"1.0.0.0",None).is_err());}
        assert!(version("1.2.3").is_none());
        assert!(version("1.2.3.-1").is_none());
    }
    #[test]
    fn actual_unix_stream_uses_original_message9_frame_and_cancellation() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let job = thread::spawn(move || {
            let mut header = [0; 8];
            server.read_exact(&mut header).unwrap();
            assert_eq!(u32::from_le_bytes(header[..4].try_into().unwrap()), MAGIC);
            assert_eq!(u16::from_le_bytes(header[4..6].try_into().unwrap()), 9);
            let mut body = vec![0; u16::from_le_bytes(header[6..].try_into().unwrap()) as usize];
            server.read_exact(&mut body).unwrap();
            assert_eq!(std::str::from_utf8(&body).unwrap(),"<Request><ProductId>9NJDD0JGPP2Q</ProductId><InstalledVersion>1.0.0.0</InstalledVersion></Request>");
            let response=b"<Response><HResult>0</HResult><Checked>true</Checked><LatestVersion>2.0.0.0</LatestVersion></Response>";
            header[4..6].copy_from_slice(&10u16.to_le_bytes());
            header[6..].copy_from_slice(&(response.len() as u16).to_le_bytes());
            server.write_all(&header).unwrap();
            server.write_all(response).unwrap();
        });
        assert_eq!(
            exchange(
                &mut client,
                "9NJDD0JGPP2Q",
                "1.0.0.0",
                Some("/inert/game"),
                &AtomicBool::new(false)
            )
            .unwrap()["available"],
            true
        );
        job.join().unwrap();
        let (mut a, _b) = UnixStream::pair().unwrap();
        a.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        assert_eq!(
            read_exact(
                &mut a,
                &mut [0; 8],
                &AtomicBool::new(true),
                Instant::now() + Duration::from_secs(1)
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::Interrupted
        );
    }
    #[test]
    fn changed_account_drops_previous_owner_evidence() {
        let job = thread::spawn(|| Results { rows:serde_json::from_value(json!({"a":{"available":true}})).unwrap(), ..Results::default() });
        let mut check = Check {
            request: "fixture".into(),
            owner: "old".into(),
            background: false,
            previous: serde_json::from_value(json!({"a":{"available":true}})).unwrap(),
            ids: vec!["a".into()],
            stop: Arc::new(AtomicBool::new(false)),
            job: Some(job),
            concurrent: None,
        };
        let mut data = json!({"gameUpdates":{"a":{"checking":true}}});
        assert!(check.settle(&mut data, Some("new")));
        assert!(data["gameUpdates"].get("a").is_none());
    }
    #[test]
    fn stop_keeps_already_verified_rows_but_restores_unfinished_targets() {
        let job = thread::spawn(|| {
            Results { rows:serde_json::from_value(
                json!({"a":{"checking":false,"available":true,"latestVersion":"3.0.0.0"}}),
            )
            .unwrap(), ..Results::default() }
        });
        let mut check = Check {
            request: "fixture".into(),
            owner: "same".into(),
            background: false,
            previous: serde_json::from_value(
                json!({"b":{"checking":false,"available":false,"latestVersion":"1.0.0.0"}}),
            )
            .unwrap(),
            ids: vec!["a".into(), "b".into()],
            stop: Arc::new(AtomicBool::new(true)),
            job: Some(job),
            concurrent: None,
        };
        let mut data = json!({"gameUpdates":{"a":{"checking":true},"b":{"checking":true}}});
        assert!(check.settle(&mut data, Some("same")));
        assert_eq!(data["gameUpdates"]["a"]["latestVersion"], "3.0.0.0");
        assert_eq!(data["gameUpdates"]["b"]["available"], false);
    }
    #[test]
    fn verified_checks_stamp_the_candidate_they_verified(){let now=chrono::Utc::now();let game=|id:&str,installed:&str|json!({"id":id,"path":"/inert","installState":"ready","storeId":"9NJDD0JGPP2Q","installedVersion":installed});
  let stamp_ago=|secs:i64|(now-chrono::Duration::seconds(secs)).to_rfc3339();
  let games=vec![game("same","1.0.0.0"),game("rebuilt","1.0.0.0"),game("moved","1.0.0.0"),game("fresh","1.0.0.0")];
  let updates=json!({"same":{"checkedAt":stamp_ago(60),"path":"/inert","installedVersion":"1.0.0.0","available":false},
   "rebuilt":{"checkedAt":stamp_ago(60),"path":"/inert","installedVersion":"1.0.0.0","available":false},
   "moved":{"checkedAt":stamp_ago(60),"path":"/inert","installedVersion":"1.0.0.0","available":false},
   "fresh":{"checkedAt":stamp_ago(60),"path":"/inert","installedVersion":"1.0.0.0","available":false}});
  let ids=|games:&Vec<Value>,updates:&Value|{let _=updates;candidate_scope(games,updates,now).iter().filter_map(|g|g["id"].as_str().map(str::to_owned)).collect::<Vec<_>>()};
  assert!(ids(&games,&updates).is_empty(),"an unchanged, freshly verified candidate is not checked again");
  let mut changed=updates.clone();changed["rebuilt"]["installedVersion"]=json!("1.0.1.0");
  assert_eq!(ids(&games,&changed),vec!["rebuilt"]);
  let moved=games.iter().map(|g|if g["id"]=="moved"{let mut moved=g.clone();moved["path"]=json!("/moved");moved}else{g.clone()}).collect::<Vec<_>>();
  assert_eq!(ids(&moved,&updates),vec!["moved"]);
  let mut unable=updates.clone();unable["fresh"]["error"]="Update availability could not be verified by the captured account service.".into();
  assert_eq!(ids(&games,&unable),vec!["fresh"],"a failed manual check keeps checkedAt but is not a verified check");
  let mut stale=updates.clone();stale["fresh"]["checkedAt"]=json!(stamp_ago(1801));
  assert_eq!(ids(&games,&stale),vec!["fresh"]);
  assert_eq!(candidate_scope(&[game("nons","1.0")],&json!({}),now).len(),0,"Core and launcher share the four-part installed version rule");
 }
 #[test]
 fn passive_recovery_rows_scope_targets_instead_of_blocking_every_game(){
  // Admission does not consume download rows: the launcher scheduler treats a
  // passive checkpoint as idle and Core only scopes the targets.
  let pending=json!([{"status":"paused","recovered":true,"gameId":"fuzion"}]);
  assert!(pending.as_array().is_some_and(|rows|rows.iter().all(passive_download)));
  assert!(passive_download(&json!({"status":"paused","waiting":true})));
  assert!(!passive_download(&json!({"status":"paused","canPause":true})));
  assert!(!passive_download(&json!({"status":"running"})));
  let now=chrono::Utc::now();let fresh=(now-chrono::Duration::seconds(60)).to_rfc3339();
  let games=vec![json!({"id":"fuzion","path":"/inert","installState":"ready","storeId":"9NJDD0JGPP2Q","installedVersion":"1.0.0.0"}),
   json!({"id":"other","path":"/inert","installState":"ready","storeId":"9NJDD0JGPP2Q","installedVersion":"1.0.0.0"})];
  let scope=candidate_scope(&games,&json!({"fuzion":{"checkedAt":fresh,"path":"/inert","installedVersion":"1.0.0.0"}}),now);
  assert_eq!(scope.iter().filter_map(|g|g["id"].as_str()).collect::<Vec<_>>(),vec!["other"],"only the game without a verified check is targeted");
 }
 #[test]
 fn check_admission_allows_read_only_discovery_and_keeps_active_work_exclusive(){
  assert!(requestable(false,false,false,false,false,false,false,false,false,false,false,false,false,false).is_ok(),
   "component discovery, a parallel inbox read and passive rows do not own the captured inputs");
  assert!(requestable(false,true,false,false,false,false,false,false,false,false,false,false,false,false).is_err());
  assert!(requestable(true,false,false,false,false,false,false,false,false,false,false,false,false,false).is_err());
  for slot in 2..11 {
   let mut flags=[false;14];flags[slot]=true;
   assert!(requestable(flags[0],flags[1],flags[2],flags[3],flags[4],flags[5],flags[6],flags[7],flags[8],flags[9],flags[10],flags[11],flags[12],flags[13]).is_err(),"slot {slot} must stay exclusive");
  }
  assert!(requestable(false,false,false,false,false,false,false,false,false,false,false,true,false,false).is_err(),"component apply still blocks");
  assert!(requestable(false,false,false,false,false,false,false,false,false,false,false,false,true,false).is_err(),"runtime import still blocks");
  assert!(requestable(false,false,false,false,false,false,false,false,false,false,false,false,false,true).is_err(),"an active content transfer still blocks");
 }
     #[test]
    fn cancelled_check_restores_previous_versions_and_drops_unverified_new_rows() {
        let mut data = json!({"gameUpdates":{"a":{"checking":true},"b":{"checking":true}}});
        let previous = serde_json::from_value(
            json!({"a":{"checking":false,"available":true,"latestVersion":"2.0.0.0"}}),
        )
        .unwrap();
        restore(&mut data, &["a".into(), "b".into()], &previous);
        assert_eq!(data["gameUpdates"]["a"]["available"], true);
        assert!(data["gameUpdates"].get("b").is_none());
    }
}
