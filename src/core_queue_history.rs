//! Queue visibility only. Never deletes receipts, installed games or payloads.
//! A hidden row is bound to its receipt version, not a reusable install id.
use crate::core::{beneath, invalid, profile_directory};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
const NAME: &str = "rust-queue-history-v1.json";
const LIMIT: u64 = 512 * 1024;
type Hidden = BTreeMap<String, String>;
fn load(dir: &File, owner: u32) -> io::Result<Hidden> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
        .open(beneath(dir).join(NAME))
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Hidden::new()),
        Err(e) => return Err(e),
    };
    let m = file.metadata()?;
    if !m.is_file()
        || m.uid() != owner
        || m.nlink() != 1
        || m.mode() & 0o022 != 0
        || m.len() > LIMIT
    {
        return Err(invalid("Unsafe queue history preference"));
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(invalid("Queue history exceeds its limit"));
    }
    let data: Value =
        serde_json::from_slice(&bytes).map_err(|_| invalid("Invalid queue history preference"))?;
    if data["schema"] != 1 || data.as_object().is_none_or(|v| v.len() != 2) {
        return Err(invalid("Unknown queue history format"));
    }
    let map = data["hidden"]
        .as_object()
        .filter(|m| m.len() <= 2048)
        .ok_or_else(|| invalid("Invalid queue history entries"))?;
    map.iter()
        .map(|(id, key)| {
            let key = key
                .as_str()
                .filter(|s| {
                    !s.is_empty()
                        && s.len() <= 180
                        && s.bytes()
                            .all(|b| b.is_ascii_digit() || matches!(b, b':' | b'-'))
                })
                .ok_or_else(|| invalid("Invalid queue history version"))?;
            if !crate::game_shortcuts::valid_id(id) {
                return Err(invalid("Invalid queue history identity"));
            }
            Ok((id.clone(), key.to_owned()))
        })
        .collect()
}
fn epoch(dir: &File, owner: u32, id: &str) -> io::Result<String> {
    if crate::core_install_queue::installed_update::valid_task(id) {
        return crate::core_install_queue::installed_update::version(dir, owner, id);
    }
    match crate::core_install_state::receipt_version(dir,owner,id){Err(e)if e.kind()==io::ErrorKind::NotFound=>crate::core_import_content::record_version(dir,id),other=>other}
}
fn save(dir: &File, hidden: &Hidden) -> io::Result<()> {
    let bytes = serde_json::to_vec(&json!({"schema":1,"hidden":hidden}))
        .map_err(|_| invalid("Invalid queue history"))?;
    if bytes.len() as u64 > LIMIT || hidden.len() > 2048 {
        return Err(invalid("Queue history exceeds its limit"));
    }
    let mut temporary = tempfile::NamedTempFile::new_in(beneath(dir))?;
    temporary.write_all(&bytes)?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(beneath(dir).join(NAME))
        .map_err(|e| e.error)?;
    dir.sync_all()
}
pub(crate) fn filter(dir: Option<&File>, owner: u32, rows: &mut Vec<Value>) {
    let Some(dir) = dir else {
        return;
    };
    let hidden = load(dir, owner).unwrap_or_default();
    if hidden.is_empty() {
        return;
    }
    rows.retain(|row| {
        row["id"].as_str().is_none_or(|id| {
            epoch(dir, owner, id)
                .ok()
                .is_none_or(|current| hidden.get(id) != Some(&current))
        })
    });
}
fn terminal(row: &Value) -> bool {
    matches!(
        row["status"].as_str(),
        Some("completed" | "failed" | "cancelled")
    )
}
pub(crate) fn change(
    profile: &Path,
    cached: &[Value],
    target: Option<&str>,
) -> io::Result<(Vec<Value>, usize)> {
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = profile_directory(profile, owner)?;
    dir.try_lock().map_err(|_| {
        invalid("Finish the current launcher operation before editing queue history")
    })?;
    let old = load(&dir, owner)?;
    let mut hidden = old.clone();
    let view = crate::core::snapshot(profile)?;
    let mut rows = view["downloads"]
        .as_array()
        .cloned()
        .ok_or_else(|| invalid("Queue is unavailable"))?;
    // Preflight failures before receipt publication exist only in this process.
    // Preserve unrelated cached rows, but never resurrect a hidden real receipt.
    for row in cached {
        let Some(id) = row["id"]
            .as_str()
            .filter(|s| crate::game_shortcuts::valid_id(s))
        else {
            continue;
        };
        if !rows.iter().any(|r| r["id"] == id)
            && epoch(&dir, owner, id).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            rows.push(row.clone());
        }
    }
    if let Some(id) = target {
        let row = rows
            .iter()
            .find(|r| r["id"] == id)
            .ok_or_else(|| invalid("Queue entry not found"))?;
        if !terminal(row) {
            return Err(invalid(
                "Stop the installation before removing it from the queue",
            ));
        }
    }
    let selected: BTreeSet<String> = rows
        .iter()
        .filter(|row| terminal(row) && target.is_none_or(|id| row["id"] == id))
        .filter_map(|row| row["id"].as_str().map(str::to_owned))
        .collect();
    hidden.retain(|id, key| epoch(&dir, owner, id).is_ok_and(|current| &current == key));
    for id in &selected {
        match epoch(&dir, owner, id) {
            Ok(key) => {
                hidden.insert(id.clone(), key);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    if hidden != old {
        save(&dir, &hidden)?;
    }
    rows.retain(|row| row["id"].as_str().is_none_or(|id| !selected.contains(id)));
    Ok((rows, selected.len()))
}
#[cfg(test)]
#[path = "core_queue_history_tests.rs"]
mod tests;
