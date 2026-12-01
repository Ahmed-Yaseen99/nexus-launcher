//! Profile-local display preferences. Never persist a query, account, result or path.
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use nix::fcntl::OFlag;
use serde_json::{json, Value};

use crate::core::{beneath, invalid, profile_directory};

const NAME: &str = ".nexus-library-filters-v1";
const LIMIT: u64 = 192;

fn valid(value: &Value) -> bool {
    let Some(fields) = value.as_object() else { return false };
    matches!(value["kind"].as_str(), Some("all" | "owned" | "gamepass" | "other"))
        && matches!(value["playState"].as_str(), Some("all" | "installed" | "installable"))
        && match fields.get("sort") {
            None => fields.len() == 2,
            Some(sort) => fields.len() == 3 && value["kind"] == "gamepass" && sort == "recent-gamepass",
        }
}

// Inspect the entry itself without following it or opening a pipe or device for I/O.
fn existing(dir: &File, owner: u32) -> io::Result<Option<File>> {
    let path = beneath(dir).join(NAME);
    let file = match OpenOptions::new().read(true).custom_flags((OFlag::O_PATH | OFlag::O_NOFOLLOW).bits()).open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let m = file.metadata()?;
    if !m.is_file() || m.uid() != owner || m.mode() & 0o077 != 0 || m.nlink() != 1 || m.len() > LIMIT {
        return Err(invalid("Unsafe Library preference"));
    }
    Ok(Some(file))
}

pub(super) fn load(dir: Option<&File>, owner: u32) -> Value {
    let read = || -> Option<Value> {
        let entry = existing(dir?, owner).ok()??;
        let mut buf = Vec::new();
        File::open(beneath(&entry)).ok()?.take(LIMIT + 1).read_to_end(&mut buf).ok()?;
        if buf.len() as u64 > LIMIT { return None; }
        serde_json::from_slice(&buf).ok().filter(valid)
    };
    // A bad cosmetic preference must not prevent access to the rest of the launcher.
    read().unwrap_or_else(|| json!({"kind":"all", "playState":"all"}))
}

pub(super) fn save(profile: &Path, args: Option<&[Value]>) -> Result<Value, super::RpcError> {
    let bad = ("BAD_ARGUMENTS", "Choose valid Library filters.", false);
    let [new] = args.ok_or(bad)? else { return Err(bad) };
    if !valid(new) { return Err(bad); }
    let persist = || -> io::Result<()> {
        let owner = std::fs::metadata("/proc/self")?.uid();
        let dir = profile_directory(profile, owner)?;
        existing(&dir, owner)?;
        // Independent of game/install state: concurrent windows publish whole choices,
        // last rename wins. No caller-controlled filename or shared settings rewrite.
        let mut temp = tempfile::NamedTempFile::new_in(beneath(&dir))?;
        temp.write_all(&serde_json::to_vec(new)?)?;
        temp.as_file().sync_all()?;
        temp.persist(beneath(&dir).join(NAME)).map_err(|e| e.error)?;
        dir.sync_all()
    };
    persist().map_err(|_| ("PREFERENCE_UNAVAILABLE", "Library filters could not be saved. They may reset after restarting Nexus Launcher.", false))?;
    Ok(new.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_supported_combinations_can_be_written() {
        for kind in ["all", "owned", "gamepass", "other"] {
            for play in ["all", "installed", "installable"] {
                let mut value = json!({"kind":kind, "playState":play});
                assert!(valid(&value));
                value["sort"] = "recent-gamepass".into();
                assert_eq!(valid(&value), kind == "gamepass");
            }
        }
        for v in [json!({"kind":"all"}), json!({"kind":"owned","playState":"ready"}),
            json!({"kind":"all","playState":"all","query":"session"}),
            json!({"kind":"gamepass","playState":"all","sort":null})] { assert!(!valid(&v)); }
    }
}
