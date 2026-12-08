//! Read the original launcher's completed content registry for an imported game.
//! Files/markers are discovery metadata, never proof of an account license.
//! This module cannot install, remove, migrate or re-register any content.
use crate::core::{beneath, descend_game_data, directory, invalid, check_game_data_container};
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
const MARKER: &str = ".nexus-content-complete.json";
#[derive(Debug)]
pub(crate) struct Roots {
    pub paths: Vec<String>,
    pub products: Vec<String>,
    pub protected_bucket: Option<PathBuf>,
}
fn empty() -> Roots {
    Roots {
        paths: Vec::new(),
        products: Vec::new(),
        protected_bucket: None,
    }
}
fn marker(dir: &File, owner: u32) -> io::Result<Value> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
        .open(beneath(dir).join(MARKER))?;
    let info = file.metadata()?;
    if !info.is_file()
        || info.uid() != owner
        || info.mode() & 0o022 != 0
        || info.nlink() != 1
        || info.len() > 1024 * 1024
    {
        return Err(invalid("The original content completion marker is unsafe"));
    }
    let mut bytes = Vec::new();
    file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 1024 * 1024 {
        return Err(invalid(
            "The original content completion marker is too large",
        ));
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| invalid("The original content completion marker is invalid"))
}
fn owned_root(path: &Path, owner: u32, forbidden: u32) -> io::Result<File> {
    if !path.is_absolute()
        || path.components().any(|c| {
            !matches!(
                c,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            )
        })
    {
        return Err(invalid("The original content location is invalid"));
    }
    let root = directory(path)?;
    let info = root.metadata()?;
    if !info.is_dir() || info.uid() != owner || info.mode() & forbidden != 0 {
        return Err(invalid("The original content location is unsafe"));
    }
    Ok(root)
}
fn bucket(id: &str, base_path: &str) -> PathBuf {
    Path::new("content").join(crate::core_import_content::content_key(id, Path::new(base_path)))
}

pub(crate) fn roots(game: &Value) -> io::Result<Roots> {
    if game["origin"] != "import" {
        return Ok(empty());
    }
    let Some(data) = game["importedRuntimeContext"]["dataRoot"].as_str() else {
        return Ok(empty());
    };
    let id = game["id"]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
        .ok_or_else(|| invalid("The imported game identity is invalid"))?;
    let base_id = game["storeId"]
        .as_str()
        .filter(|id| crate::core_entitlements::product_id(id))
        .ok_or_else(|| invalid("The imported base Store identity is invalid"))?;
    let base_path = game["path"]
        .as_str()
        .ok_or_else(|| invalid("The imported game path is unavailable"))?;
    let owner = fs::metadata("/proc/self")?.uid();
    let base = owned_root(Path::new(base_path), owner, crate::core::GAME_DATA_FORBIDDEN)?;
    if Path::new(base_path).canonicalize()? != Path::new(base_path) {
        return Err(invalid("The imported base location changed"));
    }
    let canonical = Path::new(data).canonicalize()?;
    let data = owned_root(&canonical, owner, crate::core::GAME_DATA_FORBIDDEN)?;
    let data_info = data.metadata()?;
    check_game_data_container(&canonical, &data_info, owner)?;
    let relative = bucket(id, base_path);
    let root_path = canonical.join(&relative);
    if root_path.starts_with(base_path) || Path::new(base_path).starts_with(&root_path) {
        return Err(invalid("Content storage overlaps the imported base game"));
    }
    let (root, relaxed) = match content_container(data, &canonical, &relative, owner, data_info.mode() & 0o020 != 0) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(empty()),
        Err(e) => return Err(e),
    };
    let mut products = Vec::new();
    for (i, row) in fs::read_dir(beneath(&root))?.enumerate() {
        if i >= 256 {
            return Err(invalid("The original content registry exceeds its limit"));
        }
        let row = row?;
        let name = row.file_name();
        if let Some(id) = name
            .to_str()
            .filter(|id| crate::core_entitlements::product_id(id))
        {
            products.push(id.to_owned());
        }
    }
    products.sort();
    let mut result = empty();
    for product in products {
        // Match the original installedIds contract: incomplete/foreign/tampered
        // children stay uninstalled. No synthetic native receipt is created.
        let validated = (|| -> io::Result<()> {
            let (child, _) = content_container(root.try_clone()?, &root_path, Path::new(&product), owner, relaxed)?;
            let stamp = marker(&child, owner)?;
            if stamp["schema"] != 1
                || stamp["parent"] != base_id
                || stamp["productId"] != product
                || !stamp["contentId"]
                    .as_str()
                    .is_some_and(|s| crate::core_package_plan::content_id(&s.to_ascii_lowercase()))
            {
                return Err(invalid(
                    "The original content marker belongs to another package",
                ));
            }
            let content =
                crate::core_content_files::verify_legacy(&base, &child, owner, base_id, &product)?;
            if stamp["name"] != content["name"] || stamp["version"] != content["version"] {
                return Err(invalid(
                    "The original content marker no longer matches its files",
                ));
            }
            Ok(())
        })();
        if validated.is_err() {
            continue;
        }
        let path = root_path.join(&product);
        let path = path
            .to_str()
            .ok_or_else(|| invalid("The content path cannot be represented by the runtime"))?;
        if path.contains([';', '\\', ':'])
            || path.chars().any(char::is_control)
            || path.encode_utf16().count() + 2 >= 260
        {
            return Err(invalid(
                "Original content paths exceed runtime discovery limits",
            ));
        }
        result.paths.push(format!("Z:{}", path.replace('/', "\\")));
        result.products.push(product);
        if result.paths.len() > 128
            || result
                .paths
                .iter()
                .map(|p| p.encode_utf16().count())
                .sum::<usize>()
                + result.paths.len()
                > 16000
        {
            return Err(invalid(
                "Original content roots exceed runtime discovery limits",
            ));
        }
    }
    if !result.paths.is_empty() { result.protected_bucket = Some(root_path); }
    Ok(result)
}

fn content_container(mut dir: File, base: &Path, relative: &Path, owner: u32, mut relaxed: bool) -> io::Result<(File, bool)> {
    use crate::core_install_state::evidence::mount_id;

    let mut path = base.to_owned();
    for part in relative.components() {
        let std::path::Component::Normal(name) = part else { return Err(invalid("Invalid original content path")); };
        path.push(name);
        let next = descend_game_data(dir.try_clone()?, Path::new(name), owner)?;
        let info = next.metadata()?;
        check_game_data_container(&path, &info, owner)?;
        relaxed |= info.mode() & 0o020 != 0;
        if relaxed && mount_id(&next)? != mount_id(&dir)? {
            return Err(invalid("The original content location crosses a mount"));
        }
        dir = next;
    }
    Ok((dir, relaxed))
}
#[cfg(test)]
#[path = "core_legacy_content_tests.rs"]
mod tests;
