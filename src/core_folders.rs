//! Resolve only saved game/receipt directories, never a caller-supplied path.
//! Opening happens in the native host with this exact directory identity.
use crate::core::{directory, invalid};
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::Path,
};
pub(crate) fn projection(id: &str, path: &Path, dir: &File) -> io::Result<Value> {
    project(id, path, dir, 0o022)
}
fn game_projection(id: &str, path: &Path, dir: &File) -> io::Result<Value> {
    project(id, path, dir, crate::core::GAME_DATA_FORBIDDEN)
}
fn project(id: &str, path: &Path, dir: &File, forbidden: u32) -> io::Result<Value> {
    if path.canonicalize()?.as_path() != path {
        return Err(invalid("The installation folder spelling changed"));
    }
    let info = dir.metadata()?;
    let owner = fs::metadata("/proc/self")?.uid();
    if !info.is_dir() || info.uid() != owner || info.mode() & forbidden != 0 {
        return Err(invalid("The installation folder is unsafe"));
    }
    Ok(
        json!({"id":id,"folder":path,"device":info.dev().to_string(),"inode":info.ino().to_string()}),
    )
}
pub(crate) fn runtime(snapshot: &Value) -> io::Result<Value> {
    let path=crate::core_runtime::configured_root(snapshot)?;
    let id=path.to_str().ok_or_else(||invalid("The runtime folder path is not valid"))?;
    projection(id,&path,&directory(&path)?)
}

pub(crate) fn game(profile: &Path, game: &Value) -> io::Result<Value> {
    let id = game["id"]
        .as_str()
        .filter(|s| crate::game_shortcuts::valid_id(s))
        .ok_or_else(|| invalid("Invalid saved game identity"))?;
    let path = Path::new(
        game["path"]
            .as_str()
            .ok_or_else(|| invalid("The saved game folder is unavailable"))?,
    );
    if !path.is_absolute() {
        return Err(invalid("The saved game folder is invalid"));
    }
    if game["origin"] == "import" {
        let dir = directory(path)?;
        let info = dir.metadata()?;
        if game["importIdentity"]["device"].as_u64() != Some(info.dev())
            || game["importIdentity"]["inode"].as_u64() != Some(info.ino())
        {
            return Err(invalid(
                "The imported game folder was replaced. Reimport it before browsing.",
            ));
        }
        // Browsing damaged or incomplete files is useful and does not execute
        // them. Require the captured directory, not a ready executable.
        game_projection(id, path, &dir)
    } else {
        let (actual, dir) = crate::core_install_state::folder(profile, id)?;
        if actual != path {
            return Err(invalid("The saved installation location changed"));
        }
        game_projection(id, &actual, &dir)
    }
}

/// No per-game Windows save subpath is assumed. The game-bound prefix is the
/// smallest known common location for local saves across all Windows titles.
pub(crate) fn saves(snapshot: &Value, game: &Value) -> io::Result<Value> {
    let id = game["id"].as_str().filter(|s| crate::game_shortcuts::valid_id(s))
        .ok_or_else(|| invalid("Invalid saved game identity"))?;
    let data = crate::core_game_settings::browse_prefix_root(snapshot, game)?;
    let root = directory(&data)?;
    if fs::read_link(crate::core::beneath(&root))? != data {
        return Err(invalid("The saved prefix data folder changed"));
    }
    let identity = crate::core_prefix::capture(&crate::core::beneath(&root), id, game)?;
    let paths = identity.paths(&data, id)?;
    let owner = fs::metadata("/proc/self")?.uid();
    let pfx = paths.compatibility.join("pfx");
    let (compat, dir) = match crate::core_proton::existing_prefix(&root, &data, &paths.compatibility, owner) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(invalid("There is no active Proton save folder yet. Start this game once to prepare it.")),
        Err(e) => return Err(e),
    };
    crate::core_prefix::verify_open_binding(&compat, id, &identity)?;
    if fs::read_link(crate::core::beneath(&dir))? != pfx {
        return Err(invalid("The Proton folder changed before it could be opened"));
    }
    // Never open a detached import stage, an empty container or a drive link.
    crate::core::descend_game_data(dir.try_clone()?, Path::new("drive_c"), owner)?;
    projection(id, &pfx, &dir)
}
pub(crate) fn download(profile: &Path, id: &str) -> io::Result<Value> {
    if crate::core_install_queue::installed_update::valid_task(id) {
        return crate::core_install_queue::installed_update::folder(profile, id);
    }
    let (path,dir)=if crate::core_import_content::record_exists(profile,id)?{crate::core_import_content::folder(profile,id)?}else{crate::core_install_state::folder(profile,id)?};
    projection(id, &path, &dir)
}
#[cfg(test)]
#[path = "core_folders_tests.rs"]
mod tests;
