//! Configured installation roots. Removing a location never removes its games.
use crate::core::{beneath, directory, ensure_profile_directory, invalid};
use crate::core_install_state::evidence::mount_id;
use nix::fcntl::OFlag;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

const FILE: &str = ".nexus-game-libraries-v1.json";
const MARKER: &str = ".nexus-library-id-v1";
const LIMIT: u64 = 65536;
const MAX: usize = 16;
const MAX_LEGACY: usize = 128;

pub(crate) struct Location {
    pub id: String,
    pub path: PathBuf,
    pub dir: File,
    pub(crate) marker: Option<String>,
}
impl Location {
    pub fn binding(&self) -> io::Result<Value> {
        let m = self.dir.metadata()?;
        let mut row = json!({"id":self.id,"path":self.path,"device":m.dev(),"inode":m.ino()});
        if let Some(marker) = &self.marker { row["marker"] = json!(marker); }
        Ok(row)
    }
}
fn id(path: &Path) -> String {
    format!(
        "library-{:x}",
        Sha256::digest(path.as_os_str().as_encoded_bytes())
    )
}
fn path(value: &Value) -> io::Result<PathBuf> {
    let text = value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control))
        .ok_or_else(|| invalid("Invalid library folder"))?;
    let p = PathBuf::from(text);
    if !p.is_absolute()
        || p == Path::new("/")
        || text.split('/').any(|part| matches!(part,"."|".."))
        || !p
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
    {
        return Err(invalid("Choose an absolute library folder"));
    }
    let normalized: PathBuf = p.components().collect();
    // Native directory pickers may return a trailing slash (or repeated
    // separators). Normalize those without accepting dot/parent traversal.
    Ok(normalized)
}
fn safe_external(p: &Path, profile: &Path) -> io::Result<()> {
    let code = crate::app_paths::application_root()?;
    let private = crate::app_paths::instance_data_directory()?;
    if [code.as_path(), private.as_path(), profile]
        .iter()
        .any(|root| p.starts_with(root) || root.starts_with(p))
    {
        return Err(invalid(
            "Choose a game folder separate from launcher files and account storage",
        ));
    }
    Ok(())
}
const FOLDER_LOCATION: &str = "Choose an existing game folder without symlinks.";
const FOLDER_OWNER: &str = "Choose a game folder owned by your user account.";
const FOLDER_MODE: &str = "The game folder must not be writable by everyone. Remove write access for others or choose another folder.";

fn open(p: &Path, owner: u32) -> io::Result<File> {
    let mut dir = directory(Path::new("/"))?;
    for c in p
        .strip_prefix("/")
        .map_err(|_| invalid("Invalid library folder"))?
        .components()
    {
        let Component::Normal(name) = c else {
            return Err(invalid("Invalid library folder"));
        };
        dir = directory(&beneath(&dir).join(name)).map_err(|error| {
            // Some callers distinguish an absent library from an unsafe one.
            io::Error::new(error.kind(), FOLDER_LOCATION)
        })?;
    }
    let m = dir.metadata()?;
    if m.uid() != owner { return Err(invalid(FOLDER_OWNER)); }
    // User-selected libraries may inherit group write (e.g. mkdir with
    // umask 0002). The built-in library and private data keep their own rules.
    if m.mode() & 0o002 != 0 { return Err(invalid(FOLDER_MODE)); }
    let actual = fs::metadata(p)?;
    if (actual.dev(), actual.ino()) != (m.dev(), m.ino()) {
        return Err(invalid("The library folder changed"));
    }
    Ok(dir)
}
fn valid_marker(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn marker_value(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| valid_marker(s))
}
fn read_marker(dir: &File, owner: u32) -> io::Result<Option<String>> {
    let mut file = match OpenOptions::new().read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(beneath(dir).join(MARKER)) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let m = file.metadata()?;
    if !m.is_file() || m.uid() != owner || m.mode() & 0o077 != 0 || m.nlink() != 1
        || m.len() != 32 || mount_id(&file)? != mount_id(dir)? {
        return Err(invalid("Unsafe game-library marker"));
    }
    let mut text = String::new();
    Read::by_ref(&mut file).take(33).read_to_string(&mut text)?;
    if !valid_marker(&text) { return Err(invalid("Invalid game-library marker")); }
    Ok(Some(text))
}
fn enroll_marker(dir: &File, owner: u32) -> io::Result<String> {
    // Keep an existing safe marker when another profile adds the same folder.
    // Never truncate an existing path, even if it is not one of our markers.
    if let Some(marker) = read_marker(dir, owner)? { return Ok(marker); }
    let mut random = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let token = format!("{:032x}", u128::from_be_bytes(random));
    let mut temporary = tempfile::NamedTempFile::new_in(beneath(dir))?;
    temporary.write_all(token.as_bytes())?;
    temporary.as_file().sync_all()?;
    match temporary.persist_noclobber(beneath(dir).join(MARKER)) {
        Ok(_) => dir.sync_all()?,
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.error),
    }
    read_marker(dir, owner)?.ok_or_else(|| invalid("The game-library marker disappeared"))
}
fn empty() -> Value {
    json!({"schema":1,"default":"default","libraries":[]})
}
fn load(dir: &File, owner: u32) -> io::Result<Value> {
    let mut f = match OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(beneath(dir).join(FILE))
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(empty()),
        Err(e) => return Err(e),
    };
    let m = f.metadata()?;
    if !m.is_file()
        || m.uid() != owner
        || m.nlink() != 1
        || m.mode() & 0o077 != 0
        || m.len() > LIMIT
    {
        return Err(invalid("Unsafe game-library configuration"));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut f)
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(invalid("Game-library configuration too large"));
    }
    let state: Value = serde_json::from_slice(&bytes)
        .map_err(|_| invalid("Invalid game-library configuration"))?;
    let rows = state["libraries"]
        .as_array()
        .filter(|r| r.len() <= MAX)
        .ok_or_else(|| invalid("Invalid game libraries"))?;
    let mut ids = std::collections::HashSet::new();
    let validate_row = |row: &Value| -> io::Result<PathBuf> {
        let p = path(&row["path"])?;
        if row["id"] != id(&p)
            || row["device"].as_u64().is_none()
            || row["inode"].as_u64().is_none()
            || row.get("marker").is_some_and(|v| marker_value(v).is_none())
        {
            return Err(invalid("Invalid game-library identity"));
        }
        Ok(p)
    };
    for row in rows {
        if !ids.insert(id(&validate_row(row)?)) { return Err(invalid("Duplicate game-library identity")); }
    }
    if let Some(legacy) = state.get("legacyBindings") {
        let rows = legacy.as_array().filter(|rows| rows.len() <= MAX_LEGACY)
            .ok_or_else(|| invalid("Invalid legacy game-library bindings"))?;
        let mut seen = std::collections::HashSet::new();
        for row in rows {
            let p = validate_row(row)?;
            if marker_value(&row["marker"]).is_none() || !seen.insert((p, row["device"].as_u64(), row["inode"].as_u64())) {
                return Err(invalid("Invalid legacy game-library identity"));
            }
        }
    }
    if state["schema"] != 1
        || state.get("setupCompleted").is_some_and(|value|!value.is_boolean())
        || state.get("builtinHidden").is_some_and(|value|!value.is_boolean())
        || (state["builtinHidden"]==true && state["default"]=="default")
        || !state["default"]
            .as_str()
            .is_some_and(|s| s == "default" || ids.contains(s))
    {
        return Err(invalid("Invalid default game library"));
    }
    Ok(state)
}
fn save(dir: &File, state: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(state).map_err(|_| invalid("Invalid game libraries"))?;
    if bytes.len() as u64 > LIMIT {
        return Err(invalid("Too many game libraries"));
    }
    let mut f = tempfile::NamedTempFile::new_in(beneath(dir))?;
    f.write_all(&bytes)?;
    f.as_file().sync_all()?;
    f.persist(beneath(dir).join(FILE)).map_err(|e| e.error)?;
    dir.sync_all()
}
fn capacity(dir: &File) -> Value {
    let Ok(s) = nix::sys::statvfs::fstatvfs(dir) else {
        return json!({});
    };
    let unit = s.fragment_size() as u64;
    let mut value = json!({});
    for (key, blocks) in [
        ("availableBytes", s.blocks_available() as u64),
        ("totalBytes", s.blocks() as u64),
    ] {
        if let Some(n) = unit
            .checked_mul(blocks)
            .filter(|n| unit > 0 && *n < 1u64 << 53)
        {
            value[key] = n.into();
        }
    }
    value
}
fn external(profile: &Path, row: &Value, owner: u32, legacy: Option<&File>) -> io::Result<Location> {
    let p = path(&row["path"])?;
    safe_external(&p, profile)?;
    if row["id"] != id(&p) || row["path"].as_str() != p.to_str() {
        return Err(invalid("Invalid library identity"));
    }
    let dir = open(&p, owner)?;
    let m = dir.metadata()?;
    if row["inode"].as_u64() != Some(m.ino()) || row["device"].as_u64().is_none() {
        return Err(invalid("The library drive or folder changed; add it again explicitly"));
    }
    let mut marker = marker_value(&row["marker"]).map(str::to_owned);
    if marker.is_none() && row.get("marker").is_some() {
        return Err(invalid("Invalid game-library marker"));
    }
    let same_device = row["device"].as_u64() == Some(m.dev());
    if marker.is_none() {
        // A pre-upgrade receipt has no marker. Trust only a private profile
        // anchor associated with this exact historical (path, dev, ino).
        // Once enrolled, check the marker even if Linux reuses the old number.
        if let Some(lease) = legacy {
            let state = load(lease, owner)?;
            marker = state["legacyBindings"].as_array().and_then(|rows| rows.iter().find(|r| {
                r["id"] == row["id"] && r["path"] == row["path"] && r["device"] == row["device"] && r["inode"] == row["inode"]
            })).and_then(|r| marker_value(&r["marker"])).map(str::to_owned);
        }
    }
    match marker.as_deref() {
        Some(expected) if read_marker(&dir, owner)?.as_deref() == Some(expected) => (),
        None if same_device => (),
        _ => return Err(invalid("The game-library identity could not be verified; reconnect the original drive or select its folder again in Settings")),
    }
    Ok(Location {
        id: id(&p),
        path: p,
        dir,
        marker,
    })
}
pub(crate) fn selected(
    profile: &Path,
    lease: &File,
    owner: u32,
    key: &str,
    create: bool,
) -> io::Result<Location> {
    if key == "default" {
        let p = profile.join("Games");
        if create {
            match fs::DirBuilder::new()
                .mode(0o700)
                .create(beneath(lease).join("Games"))
            {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e),
            }
        }
        let dir = directory(&beneath(lease).join("Games"))?;
        let m = dir.metadata()?;
        if m.uid() != owner || m.mode() & 0o077 != 0 {
            return Err(invalid("Unsafe Games folder"));
        }
        Ok(Location {
            id: "default".into(),
            path: p,
            dir,
            marker: None,
        })
    } else {
        let state = load(lease, owner)?;
        let row = state["libraries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"].as_str() == Some(key))
            .ok_or_else(|| invalid("The chosen library is no longer configured"))?;
        external(profile, row, owner, None)
    }
}
/// New installs must use a listed location. Historical receipts may still
/// access the built-in folder through `recorded` after it is hidden.
pub(crate) fn selected_for_install(profile:&Path,lease:&File,owner:u32,key:&str)->io::Result<Location> {
    if key=="default" && load(lease,owner)?["builtinHidden"]==true {
        return Err(invalid("The built-in library is not in the list of installation locations"));
    }
    selected(profile,lease,owner,key,true)
}
/// A receipt pins the original root even when its Settings entry was removed.
pub(crate) fn recorded(
    profile: &Path,
    lease: &File,
    owner: u32,
    binding: &Value,
) -> io::Result<Location> {
    if binding.is_null() {
        return selected(profile, lease, owner, "default", false);
    }
    if binding["id"] != "default" { return external(profile, binding, owner, Some(lease)); }
    let location = selected(profile, lease, owner, "default", false)?;
    let m = location.dir.metadata()?;
    if binding["path"].as_str() != location.path.to_str()
        || binding["device"].as_u64() != Some(m.dev())
        || binding["inode"].as_u64() != Some(m.ino())
    {
        return Err(invalid("The saved library folder changed"));
    }
    Ok(location)
}
pub(crate) fn projection(profile:&Path,lease:Option<&File>,owner:u32)->io::Result<Value> {
    projection_with_setup(profile,lease,owner).map(|(view,_)|view)
}
pub(crate) fn default_path(view:&Value)->Option<&str> {
    view["locations"].as_array()?.iter().find(|row|row["id"]==view["defaultId"])?["path"].as_str()
}
pub(crate) fn projection_with_setup(profile:&Path,lease:Option<&File>,owner:u32)->io::Result<(Value,bool)> {
    let state = match lease {
        Some(d) => load(d, owner)?,
        None => empty(),
    };
    let mut rows = vec![
        json!({"id":"default","path":profile.join("Games"),"name":"Built-in library","default":state["default"]=="default","removable":false,"available":false}),
    ];
    if let Some(d) = lease {
        match selected(profile, d, owner, "default", false) {
            Ok(l) => {
                rows[0]["available"] = true.into();
                let stats = capacity(&l.dir);
                for k in ["availableBytes", "totalBytes"] {
                    if !stats[k].is_null() {
                        rows[0][k] = stats[k].clone();
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                rows[0]["available"] = true.into();
                let stats = capacity(d);
                for k in ["availableBytes", "totalBytes"] {
                    if !stats[k].is_null() {
                        rows[0][k] = stats[k].clone();
                    }
                }
            }
            Err(_) => (),
        }
        for row in state["libraries"].as_array().unwrap() {
            let p = path(&row["path"])?;
            let name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("Game library");
            let mut item = json!({"id":row["id"],"path":p,"name":name,"default":row["id"]==state["default"],"removable":true,"available":false});
            if let Ok(l) = external(profile, row, owner, None) {
                item["available"] = true.into();
                let stats = capacity(&l.dir);
                for k in ["availableBytes", "totalBytes"] {
                    if !stats[k].is_null() {
                        item[k] = stats[k].clone();
                    }
                }
            }
            rows.push(item);
        }
    }
    if state["builtinHidden"]==true {rows.remove(0);}
    else {
        let replacement_ready=rows.iter().skip(1).any(|row|row["default"]==true && row["available"]==true);
        rows[0]["removable"]=replacement_ready.into();
    }
    Ok((json!({"defaultId":state["default"],"locations":rows,"builtinHidden":state["builtinHidden"]==true}),state["setupCompleted"]==true))
}
fn add_external(state:&mut Value,p:&Path,dir:&File,owner:u32)->io::Result<()> {
    let rows=state["libraries"].as_array_mut().unwrap();
    if rows.iter().any(|row|row["path"].as_str().is_some_and(|s|{
        let other=Path::new(s);p.starts_with(other) || other.starts_with(p)
    })) {return Err(invalid("This folder overlaps an existing game library"));}
    if rows.len()>=MAX {return Err(invalid("Too many game libraries"));}
    // Verify write access without changing the permissions of the chosen folder.
    let probe=tempfile::NamedTempFile::new_in(beneath(dir))?;
    probe.close()?;
    let m=dir.metadata()?;
    let marker = enroll_marker(dir, owner)?;
    assert_current(p, dir, owner)?;
    rows.push(json!({"id":id(p),"path":p,"device":m.dev(),"inode":m.ino(),"marker":marker}));
    Ok(())
}

fn assert_current(path: &Path, dir: &File, owner: u32) -> io::Result<()> {
    let a = dir.metadata()?;
    let current = open(path, owner)?;
    let b = current.metadata()?;
    if (a.dev(), a.ino()) != (b.dev(), b.ino()) || mount_id(dir)? != mount_id(&current)? {
        return Err(invalid("The selected game folder changed"));
    }
    Ok(())
}

fn enroll_legacy(state: &mut Value, index: usize, p: &Path, dir: &File, owner: u32) -> io::Result<()> {
    let mut row = state["libraries"][index].clone();
    if row.get("marker").is_some() || row["inode"].as_u64() != Some(dir.metadata()?.ino()) {
        return Err(invalid("The saved library folder changed"));
    }
    if state.get("legacyBindings").is_none() { state["legacyBindings"] = json!([]); }
    let anchors = state["legacyBindings"].as_array_mut().unwrap();
    if anchors.len() >= MAX_LEGACY { return Err(invalid("Too many legacy game-library bindings")); }
    let marker = enroll_marker(dir, owner)?;
    assert_current(p, dir, owner)?;
    row["marker"] = json!(marker);
    if let Some(old) = anchors.iter().find(|r| r["path"] == row["path"] && r["device"] == row["device"] && r["inode"] == row["inode"]) {
        if *old != row { return Err(invalid("Conflicting legacy game-library identity")); }
    } else {
        anchors.push(row.clone());
    }
    state["libraries"][index] = row;
    Ok(())
}

/// Upgrade only legacy libraries that still pass their original device and
/// inode checks. A drive that has already renumbered needs explicit selection.
pub(crate) fn upgrade_legacy(profile: &Path) -> io::Result<()> {
    let owner = fs::metadata("/proc/self")?.uid();
    let lease = match crate::core::profile_directory(profile, owner) {
        Ok(lease) => lease,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if lease.try_lock().is_err() { return Ok(()); }
    let mut state = load(&lease, owner)?;
    let mut changed = false;
    for i in 0..state["libraries"].as_array().unwrap().len() {
        let row = &state["libraries"][i];
        if row.get("marker").is_some() { continue; }
        if let Ok(location) = external(profile, row, owner, None) {
            changed |= enroll_legacy(&mut state, i, &location.path, &location.dir, owner).is_ok();
        }
    }
    if changed { save(&lease, &state)?; }
    Ok(())
}

pub(crate) struct SetupFolder {path:PathBuf,external:Option<File>}
pub(crate) fn check_setup_folder(profile:&Path,raw:&str,owner:u32)->io::Result<SetupFolder> {
    let path=path(&json!(raw))?;
    let external=if path==profile.join("Games") {None} else {
        safe_external(&path,profile)?;
        Some(open(&path,owner)?)
    };
    Ok(SetupFolder{path,external})
}
/// Commit the initial default and first-run flag in the same atomic library record.
/// No receipt or installed game location is changed by configuring a default.
pub(crate) fn finish_setup(profile:&Path,lease:&File,owner:u32,folder:SetupFolder)->io::Result<()> {
    let mut state=load(lease,owner)?;
    if state["setupCompleted"]==true {return Err(invalid("Setup is already complete. Change the default in Settings."));}
    let SetupFolder{path,external:captured}=folder;
    let default=if let Some(captured)=captured {
        let current=open(&path,owner)?.metadata()?;
        let captured_info=captured.metadata()?;
        if (current.dev(),current.ino())!=(captured_info.dev(),captured_info.ino()) {return Err(invalid("The selected game folder changed"));}
        let key=id(&path);
        if let Some(row)=state["libraries"].as_array().unwrap().iter().position(|row|row["id"]==key) {
            if state["libraries"][row].get("marker").is_none() {
                enroll_legacy(&mut state,row,&path,&captured,owner)?;
            } else { external(profile,&state["libraries"][row],owner,None)?; }
            tempfile::NamedTempFile::new_in(beneath(&captured))?.close()?;
        } else {add_external(&mut state,&path,&captured,owner)?;}
        let current=open(&path,owner)?.metadata()?;
        if (current.dev(),current.ino())!=(captured_info.dev(),captured_info.ino()) {return Err(invalid("The selected game folder changed"));}
        key
    } else {
        match selected(profile,lease,owner,"default",false) {
            Ok(_)=>(),Err(error) if error.kind()==io::ErrorKind::NotFound=>(),
            Err(_)=>return Err(invalid("The default Games folder is unsafe")),
        }
        state["builtinHidden"]=false.into();
        "default".to_owned()
    };
    state["default"]=default.into();state["setupCompleted"]=true.into();
    save(lease,&state)
}

pub(crate) fn change(profile: &Path, method: &str, value: &str) -> io::Result<Value> {
    let owner = fs::metadata("/proc/self")?.uid();
    let lease = ensure_profile_directory(profile, owner)?;
    lease
        .try_lock()
        .map_err(|_| io::Error::new(io::ErrorKind::WouldBlock, "The launcher profile is busy"))?;
    change_locked(profile, &lease, owner, method, value)
}
fn change_locked(
    profile: &Path,
    lease: &File,
    owner: u32,
    method: &str,
    value: &str,
) -> io::Result<Value> {
    let mut state = load(lease, owner)?;
    match method {
        "add-game-library" => {
            let p=path(&json!(value))?;
            safe_external(&p,profile)?;
            let folder=open(&p,owner)?;
            if let Some(i) = state["libraries"].as_array().unwrap().iter().position(|row| row["id"] == id(&p) && row.get("marker").is_none()) {
                // Explicit re-selection recovers an already-renumbered legacy
                // folder only when its configured path and inode still agree.
                enroll_legacy(&mut state, i, &p, &folder, owner)?;
            } else {
                add_external(&mut state,&p,&folder,owner)?;
            }
        }
        "set-default-game-library" => {
            if value != "default"
                && !state["libraries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["id"] == value)
            {
                return Err(invalid("Unknown game library"));
            }
            if value != "default" {
                selected(profile, &lease, owner, value, false)?;
            } else {
                state["builtinHidden"]=false.into();
            }
            state["default"] = value.into();
        }
        "remove-game-library" => {
            if value == "default" {
                let replacement=state["default"].as_str().filter(|id|*id!="default")
                    .ok_or_else(||invalid("Make another library the default first"))?;
                selected(profile,lease,owner,replacement,false)?;
                state["builtinHidden"]=true.into();
            } else {
                let rows = state["libraries"].as_array_mut().unwrap();
                let n = rows.len();
                rows.retain(|r| r["id"] != value);
                if rows.len() == n {
                    return Err(invalid("Unknown game library"));
                }
                if state["default"] == value {
                    state["builtinHidden"]=false.into();
                    state["default"] = "default".into();
                }
            }
        }
        _ => return Err(invalid("Unknown game-library operation")),
    }
    save(lease, &state)?;
    projection(profile, Some(lease), owner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn marker_survives_device_renumbering_for_library_and_completed_games() {
        let profile = tempfile::tempdir().unwrap();
        let library = tempfile::tempdir().unwrap();
        let lease = directory(profile.path()).unwrap();
        let owner = lease.metadata().unwrap().uid();
        let key = id(library.path());
        let p = library.path().to_str().unwrap();
        change_locked(profile.path(), &lease, owner, "add-game-library", p).unwrap();
        let root = selected(profile.path(), &lease, owner, &key, false).unwrap();
        let marker = read_marker(&root.dir, owner).unwrap().unwrap();
        assert_eq!(root.binding().unwrap()["marker"], marker);
        let package = library.path().join("test-game");
        fs::DirBuilder::new().mode(0o700).create(&package).unwrap();
        fs::write(package.join("MicrosoftGame.config"), br#"<Game><Identity Name="Fixture.Game"/><StoreId>AAA000000001</StoreId><ExecutableList><Executable TargetDeviceFamily="PC" Name="Game.exe"/></ExecutableList></Game>"#).unwrap();
        fs::write(package.join("appxmanifest.xml"), b"<Package/>").unwrap();
        fs::write(package.join("Game.exe"), b"MZ inert fixture").unwrap();
        let receipt = crate::core_install_state::Receipt::begin_in(&lease, owner, "test-game",
            "AAA000000001", "AAA000000001", "12345678-1234-abcd-9876-123456789abc", "CZ", "Fixture", root.binding().unwrap()).unwrap();
        receipt.finish(br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":10,"totalBytes":10}"#).unwrap();
        // Simulate the records from the previous boot, not a change to the
        // filesystem. The live directory handles still supply all real checks.
        let old_dev = if root.dir.metadata().unwrap().dev() == 66311 { 66307 } else { 66311 };
        let mut state = load(&lease, owner).unwrap();
        state["libraries"][0]["device"] = json!(old_dev);
        save(&lease, &state).unwrap();
        let receipt_path = profile.path().join("rust-install-test-game.json");
        let mut row: Value = serde_json::from_slice(&fs::read(&receipt_path).unwrap()).unwrap();
        row["device"] = json!(old_dev);
        row["library"]["device"] = json!(old_dev);
        let write_receipt = |row: &Value| fs::write(&receipt_path, serde_json::to_vec(row).unwrap()).unwrap();
        write_receipt(&row);
        let games = || crate::core_install_state::projection(profile.path(), &lease, owner).unwrap().0;
        assert_eq!(projection(profile.path(), Some(&lease), owner).unwrap()["locations"][1]["available"], true);
        assert_eq!(games()[0]["path"], package.to_str().unwrap());
        row["device"] = json!(package.metadata().unwrap().dev());
        write_receipt(&row);
        assert!(games().is_empty(), "even an exact child device cannot bypass the historical same-mount check");
        row["device"] = json!(old_dev);
        write_receipt(&row);
        change_locked(profile.path(), &lease, owner, "remove-game-library", &key).unwrap();
        assert_eq!(games().len(), 1, "saved installs retain the marker after removal from Settings");
        fs::write(library.path().join(MARKER), b"00000000000000000000000000000000").unwrap();
        assert!(games().is_empty(), "the wrong marker cannot authorize a remount");
        assert_eq!(fs::read(package.join("Game.exe")).unwrap(), b"MZ inert fixture");
    }

    #[test]
    fn legacy_renumbering_requires_explicit_reselection_and_preserves_receipt_binding() {
        let profile = tempfile::tempdir().unwrap();
        let library = tempfile::tempdir().unwrap();
        let lease = directory(profile.path()).unwrap();
        let owner = lease.metadata().unwrap().uid();
        let p = library.path();
        let key = id(p);
        let info = p.metadata().unwrap();
        let old_dev = if info.dev() == 66311 { 66307 } else { 66311 };
        let binding = json!({"id":key,"path":p,"device":old_dev,"inode":info.ino()});
        let mut state = empty();
        state["libraries"] = json!([binding]);
        save(&lease, &state).unwrap();
        assert!(selected(profile.path(), &lease, owner, &key, false).is_err());
        assert!(recorded(profile.path(), &lease, owner, &binding).is_err());
        assert!(!p.join(MARKER).exists());

        let mut wrong = state.clone();
        wrong["libraries"][0]["inode"] = json!(info.ino().wrapping_add(1));
        save(&lease, &wrong).unwrap();
        assert!(change_locked(profile.path(), &lease, owner, "add-game-library", p.to_str().unwrap()).is_err());
        assert!(!p.join(MARKER).exists());

        save(&lease, &state).unwrap();
        change_locked(profile.path(), &lease, owner, "add-game-library", p.to_str().unwrap()).unwrap();
        assert_eq!(load(&lease, owner).unwrap()["libraries"][0]["device"], old_dev);
        assert!(recorded(profile.path(), &lease, owner, &binding).unwrap().marker.is_some());
        change_locked(profile.path(), &lease, owner, "remove-game-library", &key).unwrap();
        assert!(recorded(profile.path(), &lease, owner, &binding).is_ok());
        fs::set_permissions(p.join(MARKER), fs::Permissions::from_mode(0o660)).unwrap();
        assert!(recorded(profile.path(), &lease, owner, &binding).is_err());
    }

    #[test]
    fn startup_enrolls_only_verified_legacy_libraries_and_never_clobbers_markers() {
        let slot = tempfile::Builder::new().prefix("library-marker-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = slot.path().join("service");
        fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let lease = directory(&profile).unwrap();
        let owner = lease.metadata().unwrap().uid();
        let library = tempfile::tempdir().unwrap();
        let unavailable = tempfile::tempdir().unwrap();
        let row = |p: &Path, dev: u64| json!({"id":id(p),"path":p,"device":dev,"inode":p.metadata().unwrap().ino()});
        let mut state = empty();
        state["libraries"] = json!([row(library.path(), library.path().metadata().unwrap().dev()),
            row(unavailable.path(), unavailable.path().metadata().unwrap().dev().wrapping_add(1))]);
        save(&lease, &state).unwrap();

        let protected = slot.path().join("outside");
        fs::write(&protected, b"unrelated contents").unwrap();
        symlink(&protected, library.path().join(MARKER)).unwrap();
        upgrade_legacy(&profile).unwrap();
        assert_eq!(fs::read(&protected).unwrap(), b"unrelated contents");
        assert_eq!(load(&lease, owner).unwrap(), state);
        fs::remove_file(library.path().join(MARKER)).unwrap();

        upgrade_legacy(&profile).unwrap();
        let updated = load(&lease, owner).unwrap();
        assert!(marker_value(&updated["libraries"][0]["marker"]).is_some());
        assert_eq!(updated["libraries"][1], state["libraries"][1]);
        assert_eq!(updated["legacyBindings"][0], updated["libraries"][0]);
        assert!(!unavailable.path().join(MARKER).exists());
        upgrade_legacy(&profile).unwrap();
        assert_eq!(load(&lease, owner).unwrap(), updated);
        let binding = &state["libraries"][0];
        assert!(recorded(&profile, &lease, owner, binding).unwrap().marker.is_some());
        change_locked(&profile, &lease, owner, "remove-game-library", binding["id"].as_str().unwrap()).unwrap();
        fs::remove_file(library.path().join(MARKER)).unwrap();
        assert!(recorded(&profile, &lease, owner, binding).is_err(), "enrolled receipts still need the marker on an unchanged device");
    }

    #[test]
    fn setup_and_settings_accept_group_writable_owned_library_without_changing_it() {
        let profile = tempfile::tempdir().unwrap();
        let settings_profile = tempfile::tempdir().unwrap();
        let library = tempfile::tempdir().unwrap();
        let lease = File::open(profile.path()).unwrap();
        let owner = lease.metadata().unwrap().uid();
        let path = library.path().to_str().unwrap();
        let key = id(library.path());
        fs::set_permissions(library.path(), fs::Permissions::from_mode(0o775)).unwrap();

        let folder = check_setup_folder(profile.path(), path, owner).unwrap();
        finish_setup(profile.path(), &lease, owner, folder).unwrap();
        let view = projection(profile.path(), Some(&lease), owner).unwrap();
        assert_eq!(view["defaultId"], key);
        assert_eq!(default_path(&view), Some(path));

        let settings_lease = File::open(settings_profile.path()).unwrap();
        let view = change_locked(settings_profile.path(), &settings_lease, owner, "add-game-library", path).unwrap();
        assert!(view["locations"].as_array().unwrap().iter().any(|row| row["id"] == key && row["available"] == true));
        let choice = selected_for_install(settings_profile.path(), &settings_lease, owner, &key).unwrap();
        let receipt = choice.binding().unwrap();
        assert_eq!(recorded(settings_profile.path(), &settings_lease, owner, &receipt).unwrap().path, library.path());
        assert_eq!(fs::metadata(library.path()).unwrap().mode() & 0o777, 0o775);

        fs::set_permissions(library.path(), fs::Permissions::from_mode(0o777)).unwrap();
        let setup = check_setup_folder(profile.path(), path, owner).err().unwrap();
        let settings = change_locked(settings_profile.path(), &settings_lease, owner, "add-game-library", path).unwrap_err();
        assert_eq!(setup.to_string(), FOLDER_MODE);
        assert_eq!(settings.to_string(), FOLDER_MODE);
        assert!(selected_for_install(settings_profile.path(), &settings_lease, owner, &key).is_err());
        assert!(recorded(settings_profile.path(), &settings_lease, owner, &receipt).is_err());
        assert_eq!(fs::metadata(library.path()).unwrap().mode() & 0o777, 0o777);
    }

    #[test]
    fn external_library_policy_still_rejects_foreign_owners_and_symlinks() {
        let profile = tempfile::tempdir().unwrap();
        let library = tempfile::tempdir().unwrap();
        let alias = tempfile::tempdir().unwrap();
        let lease = File::open(profile.path()).unwrap();
        let owner = lease.metadata().unwrap().uid();
        fs::set_permissions(library.path(), fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(open(library.path(), owner ^ 1).unwrap_err().to_string(), FOLDER_OWNER);
        let link = alias.path().join("linked-library");
        symlink(library.path(), &link).unwrap();
        assert_eq!(open(&link, owner).unwrap_err().to_string(), FOLDER_LOCATION);

        let built_in = selected_for_install(profile.path(), &lease, owner, "default").unwrap();
        fs::set_permissions(&built_in.path, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(selected_for_install(profile.path(), &lease, owner, "default").is_err());
    }

    #[test]
    fn built_in_library_can_be_hidden_without_breaking_saved_receipts() {
        let profile=tempfile::tempdir().unwrap();
        let replacement=tempfile::tempdir().unwrap();
        let lease=File::open(profile.path()).unwrap();
        let owner=lease.metadata().unwrap().uid();
        let builtin=selected_for_install(profile.path(),&lease,owner,"default").unwrap();
        let binding=builtin.binding().unwrap();
        let sentinel=builtin.path.join("installed-fixture");
        fs::write(&sentinel,b"untouched").unwrap();
        let change=|method,value|change_locked(profile.path(),&lease,owner,method,value);
        assert!(change("remove-game-library","default").is_err());
        change("add-game-library",replacement.path().to_str().unwrap()).unwrap();
        let external=id(replacement.path());
        change("set-default-game-library",&external).unwrap();
        let view=change("remove-game-library","default").unwrap();
        assert_eq!(view["defaultId"],external);
        assert_eq!(view["locations"].as_array().unwrap().len(),1);
        assert_eq!(view["builtinHidden"],true);
        assert!(selected_for_install(profile.path(),&lease,owner,"default").is_err());
        assert_eq!(recorded(profile.path(),&lease,owner,&binding).unwrap().path,builtin.path);
        assert_eq!(recorded(profile.path(),&lease,owner,&Value::Null).unwrap().path,builtin.path);
        let restored=change("remove-game-library",&external).unwrap();
        assert_eq!(restored["defaultId"],"default");
        assert_eq!(restored["builtinHidden"],false);
        assert_eq!(fs::read(&sentinel).unwrap(),b"untouched");
    }
    #[test]
    fn native_directory_picker_paths_normalize_without_allowing_traversal(){
        assert_eq!(path(&json!("/mnt/data/LibraryNexus/" )).unwrap(),Path::new("/mnt/data/LibraryNexus"));
        assert_eq!(path(&json!("/mnt/data//LibraryNexus//")).unwrap(),Path::new("/mnt/data/LibraryNexus"));
        for dirty in ["/mnt/data/../LibraryNexus/","/mnt/data/./LibraryNexus/","/","relative/"]{assert!(path(&json!(dirty)).is_err());}
    }
    #[test]
    fn locations_persist_and_removal_preserves_files_and_recovery_binding() {
        let profile = tempfile::tempdir().unwrap();
        let library = tempfile::tempdir().unwrap();
        let lease = File::open(profile.path()).unwrap();
        let owner = lease.metadata().unwrap().uid();
        let key = id(library.path());
        let data = change_locked(
            profile.path(),
            &lease,
            owner,
            "add-game-library",
            library.path().to_str().unwrap(),
        )
        .unwrap();
        assert_eq!(data["locations"].as_array().unwrap().len(), 2);
        change_locked(
            profile.path(),
            &lease,
            owner,
            "set-default-game-library",
            &key,
        )
        .unwrap();
        assert_eq!(load(&lease, owner).unwrap()["default"], key);
        let root = selected(profile.path(), &lease, owner, &key, false).unwrap();
        let binding = root.binding().unwrap();
        fs::DirBuilder::new()
            .mode(0o700)
            .create(library.path().join("fixture-stage"))
            .unwrap();
        fs::write(
            library.path().join("fixture-stage/keep.sav"),
            b"unchanged fixture",
        )
        .unwrap();
        let offer = "AAA000000001";
        let cid = "12345678-1234-abcd-9876-123456789abc";
        let receipt = crate::core_install_state::Receipt::begin_in(
            &lease,
            owner,
            "fixture-stage",
            offer,
            offer,
            cid,
            "CZ",
            "Fixture",
            binding.clone(),
        )
        .unwrap();
        drop(receipt);
        change_locked(profile.path(), &lease, owner, "remove-game-library", &key).unwrap();
        assert_eq!(load(&lease, owner).unwrap()["default"], "default");
        assert!(selected(profile.path(), &lease, owner, &key, false).is_err());
        assert!(recorded(profile.path(), &lease, owner, &binding).is_ok());
        assert!(crate::core_install_state::Receipt::recover(
            &lease,
            owner,
            "fixture-stage",
            offer,
            offer,
            cid,
            "CZ"
        )
        .is_ok());
        assert_eq!(
            fs::read(library.path().join("fixture-stage/keep.sav")).unwrap(),
            b"unchanged fixture"
        );
        assert!(!profile.path().join("Games").exists());
    }
    #[test]
    fn libraries_reject_symlinks_overlaps_and_replaced_roots() {
        use std::os::unix::fs::symlink;
        let profile = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let lease = File::open(profile.path()).unwrap();
        let owner = lease.metadata().unwrap().uid();
        let game = parent.path().join("library");
        fs::create_dir(&game).unwrap();
        let alias = parent.path().join("alias");
        symlink(&game, &alias).unwrap();
        assert!(change_locked(
            profile.path(),
            &lease,
            owner,
            "add-game-library",
            alias.to_str().unwrap()
        )
        .is_err());
        assert!(change_locked(
            profile.path(),
            &lease,
            owner,
            "add-game-library",
            profile.path().to_str().unwrap()
        )
        .is_err());
        change_locked(
            profile.path(),
            &lease,
            owner,
            "add-game-library",
            game.to_str().unwrap(),
        )
        .unwrap();
        assert!(change_locked(
            profile.path(),
            &lease,
            owner,
            "add-game-library",
            game.to_str().unwrap()
        )
        .is_err());
        let key = id(&game);
        let binding = selected(profile.path(), &lease, owner, &key, false)
            .unwrap()
            .binding()
            .unwrap();
        fs::rename(&game, parent.path().join("original-library")).unwrap();
        fs::create_dir(&game).unwrap();
        fs::copy(parent.path().join("original-library").join(MARKER), game.join(MARKER)).unwrap();
        assert!(selected(profile.path(), &lease, owner, &key, false).is_err());
        assert!(recorded(profile.path(), &lease, owner, &binding).is_err());
        assert!(
            !projection(profile.path(), Some(&lease), owner).unwrap()["locations"][1]["available"]
                .as_bool()
                .unwrap()
        );
    }
}
