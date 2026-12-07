//! Library membership is independent of install receipts, content and saves.
//! The only writable object here is profile-local visibility metadata.
use crate::core::{beneath, invalid, profile_directory};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

const NAME: &str = "rust-library-visibility-v1.json";
const LIMIT: u64 = 1024 * 1024;
const ENTRIES: usize = 4096;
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
        || m.mode() & 0o077 != 0
        || m.len() > LIMIT
    {
        return Err(invalid("Unsafe library visibility record"));
    }
    let mut raw = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > LIMIT {
        return Err(invalid("Library visibility record is too large"));
    }
    let data: Value =
        serde_json::from_slice(&raw).map_err(|_| invalid("Invalid library visibility record"))?;
    if data["schema"] != 1 || data.as_object().is_none_or(|o| o.len() != 2) {
        return Err(invalid("Unknown library visibility format"));
    }
    data["hidden"]
        .as_object()
        .filter(|m| m.len() <= ENTRIES)
        .ok_or_else(|| invalid("Invalid hidden game list"))?
        .iter()
        .map(|(id, key)| {
            let key = key
                .as_str()
                .filter(|s| {
                    s.len() == 64
                        && s.bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
                .filter(|_| crate::game_shortcuts::valid_id(id))
                .ok_or_else(|| invalid("Invalid hidden game identity"))?;
            Ok((id.clone(), key.to_owned()))
        })
        .collect()
}

fn save(dir: &File, hidden: &Hidden) -> io::Result<()> {
    let bytes = serde_json::to_vec(&json!({"schema":1,"hidden":hidden}))
        .map_err(|_| invalid("Invalid library visibility record"))?;
    if bytes.len() as u64 > LIMIT || hidden.len() > ENTRIES {
        return Err(invalid("Too many hidden games"));
    }
    let mut temporary = tempfile::NamedTempFile::new_in(beneath(dir))?;
    temporary.write_all(&bytes)?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(beneath(dir).join(NAME))
        .map_err(|e| e.error)?;
    dir.sync_all()
}

fn identity(dir: &File, owner: u32, game: &Value, id: &str) -> io::Result<String> {
    let path = game["path"]
        .as_str()
        .map(Path::new)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| invalid("Invalid saved game folder"))?;
    let proof = if game["origin"] == "import" {
        let (Some(device), Some(inode)) = (
            game["importIdentity"]["device"].as_u64(),
            game["importIdentity"]["inode"].as_u64(),
        ) else {
            return Err(invalid(
                "Imported game does not have a saved folder identity",
            ));
        };
        json!(["import", device, inode])
    } else if game.get("offerProductId").is_some() {
        // A newly created receipt for the same id must not inherit an old hide.
        json!([
            "receipt",
            crate::core_install_state::receipt_version(dir, owner, id)?
        ])
    } else {
        let folder = crate::core::directory(path)?;
        let m = folder.metadata()?;
        if path.canonicalize()? != path || m.uid() != owner {
            return Err(invalid("Legacy game folder no longer matches"));
        }
        json!(["legacy", m.dev(), m.ino()])
    };
    let raw = serde_json::to_vec(&json!([id, path, proof]))
        .map_err(|_| invalid("Invalid saved game identity"))?;
    Ok(format!("{:x}", Sha256::digest(raw)))
}

pub(crate) fn filter(dir: Option<&File>, owner: u32, games: &mut Vec<Value>) {
    let Some(dir) = dir else {
        return;
    };
    // A damaged preference must not make the underlying library inaccessible.
    let Ok(hidden) = load(dir, owner) else {
        return;
    };
    games.retain(|game| {
        let Some(id) = game["id"].as_str() else {
            return true;
        };
        hidden.get(id).is_none_or(|saved| {
            !identity(dir, owner, game, id).is_ok_and(|current| &current == saved)
        })
    });
}

fn overlaps(game: &Value, task: &Value) -> bool {
    if !matches!(
        task["status"].as_str(),
        Some("queued" | "running" | "paused")
    ) {
        return false;
    }
    if game["id"] == task["id"] || game["id"] == task["gameId"] {
        return true;
    }
    let (Some(game_path), Some(destination)) =
        (game["path"].as_str(), task["destination"].as_str())
    else {
        return false;
    };
    let (game_path, destination) = (Path::new(game_path), Path::new(destination));
    game_path.is_absolute()
        && destination.is_absolute()
        && (game_path.starts_with(destination) || destination.starts_with(game_path))
}

fn lock(dir: &File) -> io::Result<()> {
    dir.try_lock()
        .map_err(|_| invalid("Finish the active operation before changing the library"))
}

/// Called under the profile lease only after the reviewed imported directory
/// has been deleted. The saved inode identity does not require the old path.
pub(crate) fn hide_deleted_import(dir:&File,owner:u32,game:&Value,id:&str)->io::Result<()> {
    if game["origin"]!="import" || game["id"]!=id {return Err(invalid("Invalid imported game identity"));}
    let mut hidden=load(dir,owner)?;
    hidden.insert(id.to_owned(),identity(dir,owner,game,id)?);
    save(dir,&hidden)
}

pub(crate) fn hide(profile: &Path, cached: &Value, id: &str) -> io::Result<Vec<Value>> {
    if !crate::game_shortcuts::valid_id(id) {
        return Err(invalid("Choose a saved game"));
    }
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = profile_directory(profile, owner)?;
    lock(&dir)?;
    let mut hidden = load(&dir, owner)?;
    let view = crate::core::snapshot(profile)?;
    let mut games = view["games"]
        .as_array()
        .cloned()
        .ok_or_else(|| invalid("Saved library is unavailable"))?;
    let mut found = games.iter().enumerate().filter(|(_, row)| row["id"] == id);
    let (index, game) = found
        .next()
        .ok_or_else(|| invalid("Game not found in this library"))?;
    if found.next().is_some()
        || [
            "id",
            "path",
            "origin",
            "importIdentity",
            "storeId",
            "packageName",
            "offerProductId",
            "library",
        ]
        .iter()
        .any(|k| game[*k] != cached[*k])
    {
        return Err(invalid("The saved game changed. Reopen its library entry."));
    }
    if view["downloads"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|task| overlaps(game, task))
    {
        return Err(invalid("Finish or cancel the pending installation or add-on before removing this library entry"));
    }
    hidden.insert(id.to_owned(), identity(&dir, owner, game, id)?);
    save(&dir, &hidden)?;
    games.remove(index);
    Ok(games)
}

/// Importing the same verified folder restores the original entry rather than
/// creating an imported duplicate of a native installation. No SDK or network.
pub(crate) fn restore(profile: &Path, path: &Path) -> io::Result<Option<Value>> {
    if !path.is_absolute() {
        return Ok(None);
    }
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = match profile_directory(profile, owner) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    lock(&dir)?;
    restore_locked(profile,path,&dir,owner)
}

/// With the exact profile lease already held by the local library writer.
pub(crate) fn restore_locked(profile:&Path,path:&Path,dir:&File,owner:u32)->io::Result<Option<Value>> {
    let mut hidden = load(dir, owner)?;
    let view = crate::core::snapshot_including_hidden(profile)?;
    let mut matches = view["games"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|g| g["path"].as_str().is_some_and(|p| Path::new(p) == path));
    let Some(game) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() {
        return Err(invalid("More than one saved game uses this folder"));
    }
    let id = game["id"]
        .as_str()
        .ok_or_else(|| invalid("Invalid saved game identity"))?;
    let is_hidden = hidden
        .get(id)
        .is_some_and(|old| identity(dir, owner, game, id).is_ok_and(|key| old == &key));
    if !is_hidden && game["origin"] == "import" {
        return Ok(None);
    }
    // The normal importer must validate a replacement folder under this path.
    if game["origin"] == "import" && crate::core_folders::game(profile, game).is_err() {
        return Ok(None);
    }
    if game["origin"] != "import" {
        crate::core_folders::game(profile, game)?;
    }
    if is_hidden {
        hidden.remove(id);
        save(dir, &hidden)?;
    }
    Ok(Some(game.clone()))
}
