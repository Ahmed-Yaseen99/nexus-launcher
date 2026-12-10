//! Durable prefix locations from the original launcher protocol.
//! Capturing or changing a family never copies, resets, or renames a prefix.
use crate::core::invalid;
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
const MARKER: &str = ".nexus-runtime-family.json";
fn bad() -> io::Error {
    invalid("The existing runtime prefix identity is invalid. Existing prefixes and saves were preserved.")
}
fn family(value: &str) -> bool {
    matches!(value, "nexus" | "nexus-cachyos")
}
fn hash(value: &str, n: usize) -> bool {
    value.len() == n
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 120 && !name.starts_with('.')
        && !name.ends_with('.') && name.trim() == name
        && !name.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
            | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}
fn game_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
fn approval(value: &Value) -> io::Result<(String, String, String)> {
    Ok((
        value["buildId"]
            .as_str()
            .filter(|v| hash(v, 64))
            .ok_or_else(bad)?
            .into(),
        value["sourceCommit"]
            .as_str()
            .filter(|v| hash(v, 40))
            .ok_or_else(bad)?
            .into(),
        value["manifestSha256"]
            .as_str()
            .filter(|v| hash(v, 64))
            .ok_or_else(bad)?
            .into(),
    ))
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Identity {
    Game,
    Named(String),
    Family(String),
    Build {
        family: String,
        build: String,
        source: String,
        manifest: String,
    },
}
impl Identity {
    pub fn parse(value: &Value) -> io::Result<Self> {
        match value["layout"].as_str() {
            Some("game") => Ok(Self::Game),
            Some("named") => Ok(Self::Named(value["name"].as_str().filter(|name| valid_name(name)).ok_or_else(bad)?.into())),
            Some("family") => Ok(Self::Family(
                value["family"]
                    .as_str()
                    .filter(|s| family(s))
                    .ok_or_else(bad)?
                    .into(),
            )),
            Some("build") => {
                let family = value["family"]
                    .as_str()
                    .filter(|s| family(s))
                    .ok_or_else(bad)?
                    .into();
                let (build, source, manifest) = approval(&value["origin"])?;
                Ok(Self::Build {
                    family,
                    build,
                    source,
                    manifest,
                })
            }
            _ => Err(bad()),
        }
    }
    pub fn value(&self) -> Value {
        match self {
            Self::Game => json!({"layout":"game"}),
            Self::Named(name) => json!({"layout":"named","name":name}),
            Self::Family(f) => json!({"layout":"family","family":f}),
            Self::Build {
                family,
                build,
                source,
                manifest,
            } => {
                json!({"layout":"build","family":family,"origin":{"buildId":build,"sourceCommit":source,"manifestSha256":manifest}})
            }
        }
    }
    pub fn paths(&self, data_root: &Path, id: &str) -> io::Result<Paths> {
        if !data_root.is_absolute() || !game_id(id) {
            return Err(bad());
        }
        let (compatibility, legacy_wine) = match self {
            Self::Game => (
                data_root.join("compatdata").join(id),
                data_root.join("prefixes").join(id),
            ),
            Self::Named(name) if valid_name(name) => (
                data_root.join("compatdata").join(name),
                data_root.join("prefixes").join(name),
            ),
            Self::Named(_) => return Err(bad()),
            Self::Family(f) => {
                let root = data_root
                    .join("runtime-prefixes")
                    .join(f)
                    .join("prefixes")
                    .join(id);
                (root.join("compatdata"), root.join("wine"))
            }
            Self::Build { family, build, .. } => {
                let root = data_root
                    .join("runtime-prefixes")
                    .join(family)
                    .join(build)
                    .join(id);
                (root.join("compatdata"), root.join("wine"))
            }
        };
        Ok(Paths {
            compatibility,
            legacy_wine,
        })
    }
}
#[derive(Clone, Debug)]
pub(crate) struct Paths {
    pub compatibility: PathBuf,
    pub legacy_wine: PathBuf,
}
fn present(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(info) => {
            if !info.is_dir() {
                Ok(true)
            } else {
                Ok(fs::read_dir(path)?.next().transpose()?.is_some())
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}
fn location(paths: &Paths) -> io::Result<bool> {
    Ok(present(&paths.compatibility)? || present(&paths.legacy_wine)?)
}
fn marker(path: &Path) -> io::Result<Option<Value>> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
        .open(path.join(MARKER))
    {
        Ok(f) => f,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let info = file.metadata()?;
    if !info.is_file()
        || info.len() > 16 * 1024
        || info.uid() != fs::metadata("/proc/self")?.uid()
        || info.mode() & 0o022 != 0
    {
        return Err(bad());
    }
    let mut bytes = Vec::new();
    file.by_ref().take(16 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 16 * 1024 {
        return Err(bad());
    }
    serde_json::from_slice(&bytes).map(Some).map_err(|_| bad())
}
pub(crate) fn saved_schema(compat: &Path) -> io::Result<Option<u64>> {
    let value = marker(compat)?;
    if let Some(value)=value {
        if value.get("arch").is_some() && value["arch"] != "x64" {
            return Err(invalid("This saved prefix is for a different architecture."));
        }
        Ok(value["prefixSchema"].as_u64())
    } else { Ok(None) }
}
pub(crate) fn selection(game: &Value) -> io::Result<&str> {
    match game.get("runtime") {
        None => Ok("default"),
        Some(value) => value
            .as_str()
            .filter(|v| *v == "default" || family(v))
            .ok_or_else(bad),
    }
}
fn origin(game: &Value) -> io::Result<Identity> {
    let selected = selection(game)?;
    if selected == "default" {
        return Ok(Identity::Game);
    }
    if let Some(anchors) = game.get("runtimePrefixes") {
        let anchors = anchors.as_object().ok_or_else(bad)?;
        for (name, anchor) in anchors {
            if !family(name) || !matches!(anchor["layout"].as_str(), Some("family" | "build")) {
                return Err(bad());
            }
            if anchor["layout"] == "build" {
                approval(&anchor["origin"])?;
            }
        }
        if let Some(anchor) = anchors.get(selected) {
            if anchor["layout"] == "family" {
                return Ok(Identity::Family(selected.into()));
            }
            let (build, source, manifest) = approval(&anchor["origin"])?;
            return Ok(Identity::Build {
                family: selected.into(),
                build,
                source,
                manifest,
            });
        }
    }
    if let Some(value) = game.get("runtimeBuild") {
        let (build, source, manifest) = approval(value)?;
        return Ok(Identity::Build {
            family: selected.into(),
            build,
            source,
            manifest,
        });
    }
    Ok(Identity::Family(selected.into()))
}
fn historical(data_root: &Path, id: &str) -> io::Result<Vec<Option<Identity>>> {
    let mut result = Vec::new();
    for family in ["nexus", "nexus-cachyos"] {
        let rows = match fs::read_dir(data_root.join("runtime-prefixes").join(family)) {
            Ok(rows) => rows,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for (index, row) in rows.enumerate() {
            if index > 4096 {
                return Err(bad());
            }
            let row = row?;
            let name = row.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name != "prefixes" && !hash(name, 64) {
                continue;
            }
            let root = data_root
                .join("runtime-prefixes")
                .join(family)
                .join(name)
                .join(id);
            let paths = Paths {
                compatibility: root.join("compatdata"),
                legacy_wine: root.join("wine"),
            };
            if !location(&paths)? {
                continue;
            }
            let binding = marker(&paths.compatibility)?;
            let identity=binding.as_ref().and_then(|m|{
                if m["family"]!=family{return None;}
                if name=="prefixes"{if m["schema"]==2&&m["layout"]=="family"{Some(Identity::Family(family.into()))}else{None}}
                else if m["schema"]==1&&m["buildId"]==name{Identity::parse(&json!({"layout":"build","family":family,"origin":{"buildId":m["buildId"],"sourceCommit":m["sourceCommit"],"manifestSha256":m["manifestSha256"]}})).ok()}else{None}
            });
            result.push(identity);
        }
    }
    Ok(result)
}
pub(crate) fn capture(data_root: &Path, id: &str, game: &Value) -> io::Result<Identity> {
    if !game_id(id) || !data_root.is_absolute() {
        return Err(bad());
    }
    if let Some(value) = game.get("runtimePrefixIdentity") {
        return Identity::parse(value);
    }
    let origin = origin(game)?;
    if location(&origin.paths(data_root, id)?)? {
        return Ok(origin);
    }
    let canonical = origin != Identity::Game && location(&Identity::Game.paths(data_root, id)?)?;
    let historical = historical(data_root, id)?;
    if historical.is_empty() {
        return Ok(Identity::Game);
    }
    if canonical || historical.len() > 1 {
        return Err(invalid("This game has several existing runtime prefixes. The runtime selection and all existing prefixes and saves were preserved."));
    }
    historical.into_iter().next().flatten().ok_or_else(||invalid("An existing runtime prefix has no verifiable binding. Existing prefixes and saves were preserved."))
}
pub(crate) fn verify(
    data_root: &Path,
    id: &str,
    identity: &Identity,
    prefix_schema: Option<u64>,
) -> io::Result<Paths> {
    verify_inner(data_root, id, identity, prefix_schema, false)
}

// A captured managed import may be inspected before the first prefix writer
// activates it. The strict check still requires the normal Proton layout.
pub(crate) fn verify_for_preparation(
    data_root: &Path,
    id: &str,
    identity: &Identity,
    prefix_schema: Option<u64>,
) -> io::Result<Paths> {
    verify_inner(data_root, id, identity, prefix_schema, true)
}

fn verify_inner(
    data_root: &Path,
    id: &str,
    identity: &Identity,
    prefix_schema: Option<u64>,
    allow_pending: bool,
) -> io::Result<Paths> {
    let paths = identity.paths(data_root, id)?;
    // Never follow an existing symlink in the backend-derived prefix location.
    for path in [&paths.compatibility, &paths.legacy_wine] {
        let relative = path.strip_prefix(data_root).map_err(|_| bad())?;
        let mut current = data_root.to_path_buf();
        for part in relative.components() {
            current.push(part);
            match fs::symlink_metadata(&current) {
                Ok(info) if info.is_dir() => (),
                Ok(_) => return Err(bad()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                Err(error) => return Err(error),
            }
        }
    }
    verify_binding(&paths.compatibility, id, identity, prefix_schema)?;
    if matches!(identity, Identity::Named(_)) {
        if allow_pending {
            let uid = fs::metadata("/proc/self")?.uid();
            let relative = paths.compatibility.strip_prefix(data_root).map_err(|_| bad())?;
            let parent = relative.parent().ok_or_else(bad)?;
            let container = crate::core::descend_game_data(
                crate::core::directory(data_root)?,
                parent,
                uid,
            )?;
            crate::core::check_game_data_container(&data_root.join(parent), &container.metadata()?, uid)?;
            let dir = crate::core::descend(
                container, Path::new(relative.file_name().ok_or_else(bad)?), Some(uid),
            )?;
            if crate::core_save_import::pending_prefix(&dir, id, uid)?.is_some() {
                return Ok(paths);
            }
        }
        if !fs::symlink_metadata(paths.compatibility.join("pfx")).is_ok_and(|info| info.is_dir()) {
            return Err(invalid("The imported save prefix is missing. Restore it before playing."));
        }
    }
    Ok(paths)
}

pub(crate) fn verify_open_binding(compat: &fs::File, id: &str, identity: &Identity) -> io::Result<()> {
    verify_binding(&crate::core::beneath(compat), id, identity, None)
}

/// Recognize a managed pending-import tree only for read-only inspection.
/// Folder names are not game identities; take the id from the owned binding.
pub(crate) fn inspect_named_pending(compat:&fs::File,name:&str,uid:u32)->io::Result<Option<fs::File>> {
    let path=crate::core::beneath(compat);
    let row=marker(&path)?.ok_or_else(bad)?;
    let id=row["gameId"].as_str().filter(|id|game_id(id)).ok_or_else(bad)?;
    if row["schema"]!=4||row["layout"]!="named"||row["name"]!=name||!valid_name(name){return Err(bad());}
    verify_open_binding(compat,id,&Identity::Named(name.into()))?;
    crate::core_save_import::pending_prefix(compat,id,uid)
}

fn verify_binding(compat: &Path, id: &str, identity: &Identity, prefix_schema: Option<u64>) -> io::Result<()> {
    let current = marker(compat)?;
    if let Some(current) = current {
        let mut expected = match identity {
            Identity::Game => json!({"schema":3,"layout":"game","gameId":id}),
            Identity::Named(name) => json!({"schema":4,"layout":"named","gameId":id,"name":name}),
            Identity::Family(family) => json!({"schema":2,"layout":"family","family":family}),
            Identity::Build {
                family,
                build,
                source,
                manifest,
            } => {
                json!({"schema":1,"family":family,"buildId":build,"sourceCommit":source,"manifestSha256":manifest})
            }
        };
        let current = current.as_object().ok_or_else(bad)?;
        let schema = current.get("prefixSchema");
        let arch = current.get("arch");
        match (schema, arch) {
            (None, None) if matches!(identity, Identity::Game | Identity::Named(_)) => (),
            (Some(schema), Some(arch))
                if schema.as_u64().is_some_and(|s| s >= 1)
                    && arch.as_str().is_some_and(|a| {
                        !a.is_empty()
                            && a.len() <= 16
                            && a.bytes()
                                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                    }) =>
            {
                if prefix_schema.is_some_and(|s| Some(s) != schema.as_u64() || arch != "x64") {
                    return Err(bad());
                }
                expected["prefixSchema"] = schema.clone();
                expected["arch"] = arch.clone();
            }
            _ => return Err(bad()),
        }
        if &expected != &Value::Object(current.clone()) {
            return Err(bad());
        }
    } else if matches!(identity, Identity::Named(_)) || (*identity != Identity::Game && present(compat)?) {
        return Err(invalid(
            "Experimental prefix has no runtime binding. Existing files were preserved.",
        ));
    }
    Ok(())
}
