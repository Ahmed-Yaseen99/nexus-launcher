//! Shared Proton prerequisite preparation at the captured, existing prefix.
//! This does not select a runtime, relocate a prefix, or transfer saved games.
use crate::{
    core::{beneath, descend, descend_game_data, directory, invalid},
    core_prefix::Identity,
    core_runtime::Context,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{symlink, DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
fn fail() -> io::Error {
    invalid("The captured Proton prefix could not be prepared. Existing prefix location and saves were preserved.")
}
fn read(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::fcntl::OFlag::O_NONBLOCK.bits())
        .open(path)?;
    let info = file.metadata()?;
    if !info.is_file() || info.len() > max {
        return Err(fail());
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(max + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(fail());
    }
    Ok(bytes)
}
pub(crate) fn host_libraries(root: &Path) -> io::Result<bool> {
    let metadata: Value = serde_json::from_slice(&read(
        &root.join("XODUS_NEXUS_PATCH.json"),
        2 * 1024 * 1024,
    )?)
    .map_err(|_| fail())?;
    Ok(feature(&metadata, "wine-host-libraries-v1"))
}
fn feature(metadata: &Value, name: &str) -> bool {
    metadata["features"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == name))
}
pub(crate) fn environment(
    command: &mut Command,
    root: &Path,
    compat: &Path,
    home: &Path,
    host: bool,
) -> io::Result<()> {
    let files = root.join("files");
    let mut libraries = Vec::new();
    if host {
        libraries.push(std::path::PathBuf::from("/usr/lib"));
    }
    libraries.extend(
        ["x86_64-linux-gnu", "aarch64-linux-gnu", "i386-linux-gnu"]
            .map(|p| files.join("lib").join(p)),
    );
    let gst = if host {
        vec![std::path::PathBuf::from("/usr/lib/gstreamer-1.0")]
    } else {
        libraries.iter().map(|p| p.join("gstreamer-1.0")).collect()
    };
    command
        .env("HOME", home)
        .env("WINEPREFIX", compat.join("pfx"))
        .env("WINEARCH", "win64")
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", files.join("bin").display()),
        )
        .env(
            "LD_LIBRARY_PATH",
            std::env::join_paths(libraries).map_err(|_| fail())?,
        )
        .env(
            "WINEDLLPATH",
            std::env::join_paths([files.join("lib/vkd3d"), files.join("lib/wine")])
                .map_err(|_| fail())?,
        )
        .env(
            "GST_PLUGIN_SYSTEM_PATH_1_0",
            std::env::join_paths(gst).map_err(|_| fail())?,
        )
        .env("GST_PLUGIN_PATH_1_0", "")
        .env("WINE_GST_REGISTRY_DIR", compat.join("gstreamer-1.0"))
        .env("ESPEAK_DATA_PATH", files.join("share"))
        .env(
            "MEDIACONV_BLANK_VIDEO_FILE",
            files.join("share/media/blank.mkv"),
        )
        .env(
            "MEDIACONV_BLANK_AUDIO_FILE",
            files.join("share/media/blank.ptna"),
        )
        .env("STEAM_COMPAT_DATA_PATH", compat)
        .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", home.join(".steam/root"))
        .env("STEAM_COMPAT_SHADER_PATH", compat.join("shadercache"))
        .env("SteamAppId", "0")
        .env("SteamGameId", "0")
        .env("UMU_ID", "xodus-nexus")
        .env("UMU_USE_STEAM", "0")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env_remove("STEAM_COMPAT_INSTALL_PATH")
        .env_remove("STEAM_COMPAT_LIBRARY_PATHS");
    Ok(())
}
fn ensure(root: &File, root_path: &Path, relative: &Path, owner: u32, relaxed: bool) -> io::Result<(File, bool)> {
    walk_directories(root, root_path, relative, owner, relaxed, true)
}

fn walk_directories(root: &File, root_path: &Path, relative: &Path, owner: u32, mut relaxed: bool, create: bool) -> io::Result<(File, bool)> {
    use crate::core_install_state::evidence::mount_id;

    let mut current = root.try_clone()?;
    let mut path = root_path.to_owned();
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(leaf) = part else {
            return Err(fail());
        };
        if create {
            match fs::DirBuilder::new()
                .mode(0o700)
                .create(beneath(&current).join(leaf))
            {
                Ok(()) => current.sync_all()?,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error),
            }
        }
        path.push(leaf);
        let next = if parts.peek().is_some() {
            // E.g. an old 0775 compatdata container inside a private data root.
            // The actual compatibility directory and pfx stay protected.
            let next = descend_game_data(current.try_clone()?, Path::new(leaf), owner)?;
            let info = next.metadata()?;
            crate::core::check_game_data_container(&path, &info, owner)?;
            relaxed |= info.mode() & 0o020 != 0;
            next
        } else {
            descend(current.try_clone()?, Path::new(leaf), Some(owner))?
        };
        if relaxed && mount_id(&next)? != mount_id(&current)? { return Err(fail()); }
        current = next;
    }
    Ok((current, relaxed))
}

/// Browse the same layout as Play without creating or changing any directory.
pub(crate) fn existing_prefix(root: &File, data: &Path, compatibility: &Path, owner: u32) -> io::Result<(File, File)> {
    let info = root.metadata()?;
    crate::core::check_game_data_container(data, &info, owner)?;
    let relative = compatibility.strip_prefix(data).map_err(|_| fail())?;
    let (compat, relaxed) = walk_directories(root, data, relative, owner, info.mode() & 0o020 != 0, false)?;
    let (prefix, _) = walk_directories(&compat, compatibility, Path::new("pfx"), owner, relaxed, false)?;
    Ok((compat, prefix))
}
fn private(dir: &File, owner: u32) -> io::Result<()> {
    let info = dir.metadata()?;
    if !info.is_dir() || info.uid() != owner {
        return Err(fail());
    }
    if info.mode() & 0o777 != 0o700 {
        dir.set_permissions(Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn prefix_container(data: &Path, owner: u32, create: bool) -> io::Result<File> {
    use crate::core_install_state::evidence::mount_id;

    let root = directory(data)?;
    if fs::read_link(beneath(&root))? != data { return Err(fail()); }
    crate::core::check_game_data_container(data, &root.metadata()?, owner)?;
    if create {
        match fs::DirBuilder::new().mode(0o700).create(beneath(&root).join("compatdata")) {
            Ok(()) => root.sync_all()?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error),
        }
    }
    let dir = descend_game_data(root.try_clone()?, Path::new("compatdata"), owner)?;
    let info = dir.metadata()?;
    let path = data.join("compatdata");
    crate::core::check_game_data_container(&path, &info, owner)?;
    if fs::read_link(beneath(&dir))? != path
        || (root.metadata()?.mode() | info.mode()) & 0o020 != 0 && mount_id(&dir)? != mount_id(&root)?
    { return Err(fail()); }
    Ok(dir)
}

fn unused_title(data: &Path, container: Option<&File>, title: &str, snapshot: &Value) -> io::Result<String> {
    let mut used: std::collections::HashSet<_> = snapshot["games"].as_array().into_iter().flatten()
        .chain(snapshot["downloads"].as_array().into_iter().flatten())
        .filter_map(|row| row["id"].as_str().map(str::to_lowercase)).collect();
    let base = crate::core_save_import::title_name(title);
    // Keep the on-disk namespace for future imported IDs and native receipts
    // distinct even if a game title happens to look exactly like one of them.
    let hex = |s: &str, len| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit());
    if hex(&base, 16) || base.split_once('-').is_some_and(|(product, nonce)| {
        product.len() == 12 && product.bytes().all(|b| b.is_ascii_alphanumeric()) && hex(nonce, 32)
    }) { used.insert(base.to_lowercase()); }
    let legacy = match directory(&data.join("prefixes")) {
        Ok(dir) => Some(dir),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    for dir in [container, legacy.as_ref()].into_iter().flatten() {
        for (i, row) in fs::read_dir(beneath(dir))?.enumerate() {
            if i >= 16_384 { return Err(invalid("The Proton folder has too many entries to choose an unused name.")); }
            if let Some(name) = row?.file_name().to_str() { used.insert(name.to_lowercase()); }
        }
    }
    crate::core_save_import::allocate(&base, &mut used)
}

/// Old ID-based directories, including empty ones, remain at their original
/// path. Only an uncreated normal game prefix is eligible for a new name.
fn has_existing_location(context: &Context) -> io::Result<bool> {
    for path in [&context.paths.compatibility, &context.paths.legacy_wine] {
        match fs::symlink_metadata(path) {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}

pub(crate) fn title_prefix(context: &Context, game: &Value, snapshot: &Value) -> io::Result<Option<Context>> {
    if context.identity != Identity::Game || has_existing_location(context)? { return Ok(None); }
    let Some(title) = game["title"].as_str().filter(|title| !title.trim().is_empty()) else { return Ok(None); };
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = match prefix_container(&context.data_root, owner, false) {
        Ok(dir) => Some(dir),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let name = unused_title(&context.data_root, dir.as_ref(), title, snapshot)?;
    let mut proposed = context.clone();
    proposed.identity = Identity::Named(name);
    proposed.paths = proposed.identity.paths(&proposed.data_root, &proposed.game_id)?;
    Ok(Some(proposed))
}

/// Reserve a fully bound empty prefix before any Wine process can write saves.
/// Caller holds the profile/runtime reservations and checked the planned paths.
pub(crate) fn reserve_title_prefix(
    profile: &Path, lease: &File, game: &Value, original: &Context, proposed: &Context,
) -> io::Result<()> {
    use crate::core_install_state::evidence::mount_id;

    let changed = || invalid("The Proton folder name or game settings changed. Try again. Existing saves were kept.");
    let _state_write = crate::core_import::concurrent_state_write()?;
    let owner = crate::core_entitlements::lease_owner(profile, lease).map_err(|_| changed())?;
    let live = crate::core::snapshot(profile)?;
    if !live["games"].as_array().is_some_and(|games| games.iter().any(|row| row == game))
        || original.identity != Identity::Game || has_existing_location(original)?
        || original.game_id != proposed.game_id || original.data_root != proposed.data_root
    { return Err(changed()); }
    let Identity::Named(name) = &proposed.identity else { return Err(changed()); };
    let compat_path = proposed.data_root.join("compatdata").join(name);
    if proposed.paths.compatibility != compat_path { return Err(changed()); }
    let parent = prefix_container(&proposed.data_root, owner, true)?;
    parent.try_lock().map_err(|_| changed())?;
    if has_existing_location(original)?
        || unused_title(&proposed.data_root, Some(&parent), game["title"].as_str().ok_or_else(changed)?, &live)? != *name {
        return Err(changed());
    }
    let mut state = crate::core::read_state(lease, owner)?;
    if state["gamePreferences"].is_null() { state["gamePreferences"] = json!({}); }
    let preferences = state["gamePreferences"].as_object_mut().ok_or_else(changed)?;
    if !preferences.contains_key(&proposed.game_id) && preferences.len() >= 2048 { return Err(changed()); }
    let row = preferences.entry(&proposed.game_id).or_insert_with(|| json!({})).as_object_mut().ok_or_else(changed)?;
    row.insert("runtimePrefixIdentity".into(), proposed.identity.value());
    row.insert("runtimePrefixDataRoot".into(), json!(proposed.data_root));

    let stage = tempfile::Builder::new().prefix(".nexus-prefix-")
        .permissions(Permissions::from_mode(0o700)).tempdir_in(beneath(&parent))?;
    let dir = directory(stage.path())?;
    if mount_id(&dir)? != mount_id(&parent)? { return Err(changed()); }
    // Include the game-bound marker and an empty pfx in the same no-replace
    // publication so ordinary verification never sees a half-bound prefix.
    let mut binding = json!({"schema":4,"layout":"named","gameId":proposed.game_id,"name":name});
    if let Some(schema) = proposed.runtime.prefix_schema {
        binding["prefixSchema"] = schema.into();
        binding["arch"] = "x64".into();
    }
    let mut marker = OpenOptions::new().write(true).create_new(true).mode(0o600)
        .open(beneath(&dir).join(".nexus-runtime-family.json"))?;
    marker.write_all(&serde_json::to_vec(&binding)?)?;
    marker.sync_all()?;
    fs::DirBuilder::new().mode(0o700).create(beneath(&dir).join("pfx"))?;
    dir.sync_all()?;
    crate::core_runtime_import::rename_new(stage.path(), &beneath(&parent).join(name))?;
    let _ = stage.keep(); // Its old staging name is no longer ours to remove.
    parent.sync_all()?;
    if fs::read_link(beneath(&dir))? != compat_path { return Err(changed()); }
    // If writing the binding fails, return before booting Wine. A reserved
    // empty folder can be left behind, but no save can become undiscoverable.
    crate::core_import::save(lease, &state)
}

fn bind(context: &Context, compat: &File) -> io::Result<()> {
    let marker = beneath(compat).join(".nexus-runtime-family.json");
    match fs::symlink_metadata(&marker) {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    if fs::read_dir(beneath(compat))?.next().transpose()?.is_some() {
        if context.identity == Identity::Game {
            return Ok(());
        }
        return Err(fail());
    }
    let Some(schema) = context.runtime.prefix_schema else {
        return Ok(());
    };
    let mut value = match &context.identity {
        Identity::Game => json!({"schema":3,"layout":"game","gameId":context.game_id}),
        Identity::Named(_) => return Err(fail()), // An imported prefix must already have a durable binding.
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
    value["prefixSchema"] = schema.into();
    value["arch"] = "x64".into();
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
        .open(marker)?;
    file.write_all(&serde_json::to_vec(&value).map_err(|_| fail())?)?;
    file.sync_all()?;
    compat.sync_all()
}
fn rebase(prefix: &File, runtime: &crate::core_runtime::Resolved, compat: &File) -> io::Result<()> {
    let uid=prefix.metadata()?.uid();
    let mount=crate::core_install_state::evidence::mount_id(prefix)?;
    fn walk(
        dir: &File,
        relative: &Path,
        releases: &Path,
        files: &Path,
        active: &Path,
        managed_root: Option<&Path>,
        verified_runtime: &crate::core_runtime::Resolved,
        prefix: &File,
        compat: &File,
        uid:u32,
        mount:u64,
        count: &mut usize,
        depth: usize,
    ) -> io::Result<()> {
        if depth > 64 {
            return Err(fail());
        }
        let path=beneath(dir);
        let rows = match fs::read_dir(&path) {
            Ok(r) => r,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        for row in rows {
            *count += 1;
            if *count > 200_000 {
                return Err(fail());
            }
            let row = row?;
            let entry=row.path();
            let info=entry.symlink_metadata()?;
            if info.uid()!=uid {continue;}
            let kind = info.file_type();
            if kind.is_dir() {
                if !crate::core::owned_game_data(&info,uid){continue;}
                let child=directory(&entry)?;
                let opened=child.metadata()?;
                if !crate::core::owned_game_data(&opened,uid) || !same_entry(&info,&opened)
                    || crate::core_install_state::evidence::mount_id(&child)?!=mount {continue;}
                walk(&child,&relative.join(row.file_name()),releases, files, active, managed_root, verified_runtime, prefix, compat,uid,mount,count,depth+1)?;
            } else if kind.is_symlink() {
                let target = fs::read_link(&entry)?;
                if !target.is_absolute() {
                    continue;
                }
                let suffix=if let Ok(relative)=target.strip_prefix(releases) {
                    let mut components=relative.components();
                    match (components.next(),components.next()) {
                        (Some(Component::Normal(_)),Some(Component::Normal(name))) if name=="files"=>Some(components.as_path()),
                        _=>None,
                    }
                }else{managed_root.and_then(|root| {
                    let mut components=target.strip_prefix(root.join("variants")).ok()?.components();
                    let Some(Component::Normal(family))=components.next() else{return None;};
                    if !matches!(family.to_str(),Some("nexus"|"nexus-cachyos")){return None;}
                    match components.next() {
                        Some(Component::Normal(name)) if name==".nexus-active-files"=>Some(components.as_path()),
                        Some(Component::Normal(name)) if name=="releases"=>match(components.next(),components.next()) {
                            (Some(Component::Normal(build)),Some(Component::Normal(dir))) if dir=="files" && build.to_str().is_some_and(|id|crate::core_backend_release::hex(id,64))=>Some(components.as_path()),
                            _=>None,
                        },
                        _=>None,
                    }
                })};
                let Some(suffix)=suffix.filter(|p|!p.as_os_str().is_empty() && p.components().all(|part|matches!(part,Component::Normal(_)))) else{continue;};
                let replacement=active.join(suffix);
                if replacement == target { continue; }
                if let Some(root)=managed_root.filter(|_|active==files) {
                    // The pinned alias can also appear in arbitrary user data.
                    // Rebase only known Wine-owned component slots with a
                    // currently usable old generation.
                    if !crate::core_save_import::runtime_component(&relative.join(row.file_name()),suffix).is_some_and(|s|s==suffix)
                        || !crate::core_runtime_import::old_managed_file(root,&target).unwrap_or(false) {continue;}
                }
                let bound=descend_game_data(prefix.try_clone()?,relative,uid)?;
                if !same_entry(&bound.metadata()?,&dir.metadata()?) || crate::core_install_state::evidence::mount_id(&bound)?!=mount
                    || !same_entry(&info,&entry.symlink_metadata()?) || fs::read_link(&entry)?!=target {return Err(fail());}
                let verified=files.join(suffix);
                if let Err(error) = verified.canonicalize().and_then(|resolved| {
                    if !resolved.starts_with(files){return Err(fail());}
                    File::open(resolved).map(drop)
                }) {
                    let managed_target = managed_root.is_some() && target.strip_prefix(releases).map_or(true, |relative| {
                        matches!(relative.components().next(), Some(Component::Normal(build)) if build.to_str().is_some_and(|id|crate::core_backend_release::hex(id,64)))
                    });
                    if managed_target && !verified_runtime.legacy && error.kind() == io::ErrorKind::NotFound {
                        crate::core_save_import::retire_optional_link(compat,prefix,dir,&relative.join(row.file_name()),suffix,&target,verified_runtime)?;
                    }
                    continue;
                }
                let temporary = tempfile::Builder::new()
                    .prefix(".nexus-runtime-")
                    .tempdir_in(&path)?;
                let link = temporary.path().join("link");
                symlink(&replacement, &link)?;
                let bound=descend_game_data(prefix.try_clone()?,relative,uid)?;
                if !same_entry(&bound.metadata()?,&dir.metadata()?) || crate::core_install_state::evidence::mount_id(&bound)?!=mount
                    || !same_entry(&info,&entry.symlink_metadata()?) || fs::read_link(&entry)?!=target {return Err(fail());}
                fs::rename(link,&entry)?;
            }
        }
        Ok(())
    }
    let files=runtime.root.join("files");
    let active=crate::core_runtime_import::current_files(&runtime.root)?.unwrap_or_else(||files.clone());
    let managed_root=crate::core_runtime_import::managed_runtime_root(&runtime.root);
    fn same_entry(a:&fs::Metadata,b:&fs::Metadata)->bool {(a.dev(),a.ino(),a.mode(),a.uid())==(b.dev(),b.ino(),b.mode(),b.uid())}
    walk(prefix,Path::new(""),runtime.root.parent().ok_or_else(fail)?,&files,&active,managed_root,runtime,prefix,compat,uid,mount,&mut 0,0)
}
#[cfg(test)]
pub(crate) fn rebase_fixture(compat:&Path,runtime:&crate::core_runtime::Resolved)->io::Result<()> {
    rebase(&directory(&compat.join("pfx"))?,runtime,&directory(compat)?)
}
fn missing(prefix: &Path) -> bool {
    ["libvkd3d-utils-1.dll", "dxgi.dll", "d3d12.dll"]
        .iter()
        .any(|n| File::open(prefix.join("drive_c/windows/system32").join(n)).is_err())
}
fn stage(context: &Context, prefix: &File, metadata: &Value) -> io::Result<()> {
    let root = &context.runtime.root;
    let mut names = Vec::new();
    for (flag, name, library) in [
        ("wine-winhttp-http2-v1", "libnghttp2.dll", "wine"),
        ("winrt-json-v1", "windows.web.dll", "wine"),
        ("hlsl-state-keywords-v1", "libvkd3d-shader-1.dll", "vkd3d"),
        ("appstate-registration-v1", "twinapi.appcore.dll", "wine"),
    ] {
        if feature(metadata, flag) {
            names.push((name, library));
        }
    }
    if feature(metadata, "dxvk-constant-compare-v1") {
        for name in [
            "d3d8.dll",
            "d3d9.dll",
            "d3d10core.dll",
            "d3d11.dll",
            "dxgi.dll",
        ] {
            names.push((name, "wine/dxvk"));
        }
    }
    let components = metadata["componentsByArch"]
        .get("x86_64-windows")
        .unwrap_or(&metadata["components"]);
    let mut verified = Vec::new();
    let mut total = 0;
    // Validate the complete declared set before replacing any prefix entry.
    for (name, library) in names {
        let bytes = read(
            &root
                .join("files/lib")
                .join(library)
                .join("x86_64-windows")
                .join(name),
            128 * 1024 * 1024,
        )?;
        total += bytes.len();
        if total > 512 * 1024 * 1024
            || components[name].as_str() != Some(format!("{:x}", Sha256::digest(&bytes)).as_str())
        {
            return Err(invalid("A shared runtime prerequisite failed its component checksum. Prefix modules were not replaced."));
        }
        verified.push((name, bytes));
    }
    if verified.is_empty() {
        return Ok(());
    }
    let owner = fs::metadata("/proc/self")?.uid();
    let prefix_meta = prefix.metadata()?;
    if prefix_meta.uid() != owner || prefix_meta.mode() & 0o077 != 0 {
        return Err(fail());
    }
    let system = descend_game_data(
        prefix.try_clone()?,
        Path::new("drive_c/windows/system32"),
        owner,
    )?;
    for (name, bytes) in verified {
        if read(&beneath(&system).join(name), 128 * 1024 * 1024)
            .ok()
            .as_deref()
            == Some(bytes.as_slice())
        {
            continue;
        }
        let mut temporary = tempfile::NamedTempFile::new_in(beneath(&system))?;
        temporary
            .as_file()
            .set_permissions(Permissions::from_mode(0o644))?;
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        temporary
            .persist(beneath(&system).join(name))
            .map_err(|e| e.error)?;
    }
    system.sync_all()
}
fn cancelled(cancel: &std::sync::atomic::AtomicBool) -> io::Result<()> {
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Game launch preparation cancelled",
        ))
    } else {
        Ok(())
    }
}
/// Keeps a prefix writer's exact server alive through cancellation/error cleanup.
/// The caller must hold the prefix lease longer than this owner.
pub(crate) struct ServerOwner {
    plan: crate::play_context::Shared,
    server: File,
    display: Vec<(&'static str, std::ffi::OsString)>,
    armed: bool,
}
impl ServerOwner {
    pub fn capture(plan: &crate::play_context::Shared, display: &[(&'static str,std::ffi::OsString)]) -> io::Result<Self> {
        Ok(Self { server: plan.server_file()?, plan: plan.clone(), display: display.to_vec(), armed: true })
    }
    fn spawn(&self, arg: &str) -> io::Result<OwnedHelper> {
        use std::os::{fd::AsRawFd,unix::process::CommandExt};
        let path=format!("/proc/{}/fd/{}",std::process::id(),self.server.as_raw_fd());
        let mut command=Command::new(path);
        command.env_clear().envs(self.display.iter().map(|(k,v)|(*k,v))).arg(arg).process_group(0)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        environment(&mut command,&self.plan.root,&self.plan.compat,&self.plan.home,self.plan.host_libraries)?;
        command.env("WINEDLLOVERRIDES",&self.plan.wine_overrides).env("WINEDEBUG","-all");
        Ok(OwnedHelper { child:command.spawn()?, group:true })
    }
    pub fn settle(&mut self, cancel: &std::sync::atomic::AtomicBool, deadline: Instant) -> io::Result<bool> {
        let mut waiter=self.spawn("-w")?;let mut stop=None;let mut stopping=false;let mut cleanup_deadline=None;
        loop {
            if let Some(status)=waiter.child.try_wait()? {
                if !status.success(){return Err(invalid("The captured prefix could not confirm that Wine exited"));}
                self.armed=false;return Ok(stopping || cancel.load(std::sync::atomic::Ordering::Acquire));
            }
            if !stopping && (cancel.load(std::sync::atomic::Ordering::Acquire)||Instant::now()>=deadline) {
                stop=Some(self.spawn("-k")?);stopping=true;cleanup_deadline=Some(Instant::now()+Duration::from_secs(10));
            }
            if cleanup_deadline.is_some_and(|d|Instant::now()>=d){return Err(invalid("Waiting for the captured prefix to stop"));}
            let _=&stop;std::thread::sleep(Duration::from_millis(30));
        }
    }
}
impl Drop for ServerOwner {
    fn drop(&mut self) {
        // Never release the caller's lease and claim completion while an owned
        // Wine installer may still write the registry. Retry the captured fd,
        // not a newly selected family or another game's server.
        while self.armed {
            let stop=std::sync::atomic::AtomicBool::new(true);
            if self.settle(&stop,Instant::now()).is_err(){std::thread::sleep(Duration::from_millis(100));}
        }
    }
}
struct OwnedHelper {
    child: std::process::Child,
    group: bool,
}
impl Drop for OwnedHelper {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            if self.group {
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(self.child.id() as i32),
                    nix::sys::signal::Signal::SIGTERM,
                );
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
/// Optional locale registry work uses the same owned process-group policy as
/// prefix initialization, never launch tools or another runtime's wineserver.
pub(crate) fn run_locale(
    mut command: Command,
    cancel: &std::sync::atomic::AtomicBool,
) -> io::Result<bool> {
    cancelled(cancel)?;
    use std::os::unix::process::CommandExt;
    command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut helper = OwnedHelper {
        child: command.spawn()?,
        group: true,
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        cancelled(cancel)?;
        if let Some(status) = helper.child.try_wait()? {
            return Ok(status.success());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Game locale synchronization timed out.",
            ));
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}
fn prefix_idle(
    context: &Context,
    home: &Path,
    host: bool,
    cancel: &std::sync::atomic::AtomicBool,
) -> io::Result<()> {
    cancelled(cancel)?;
    let prefix = context.paths.compatibility.join("pfx");
    if !prefix.exists() {
        return Ok(());
    }
    let mut command = Command::new(context.runtime.root.join("files/bin/wineserver"));
    command
        .env_clear()
        .arg("-w")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    environment(
        &mut command,
        &context.runtime.root,
        &context.paths.compatibility,
        home,
        host,
    )?;
    // -w is only a waiter: it does not start or terminate a Wine server.
    let mut waiter = OwnedHelper {
        child: command.spawn()?,
        group: false,
    };
    let deadline = Instant::now() + Duration::from_millis(250);
    loop {
        cancelled(cancel)?;
        if let Some(status) = waiter.child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(invalid("The existing Wine prefix could not be checked"))
            };
        }
        if Instant::now() >= deadline {
            return Err(invalid("This game's prefix already has an active Wine session. Close that session before playing here."));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn wine_overrides(metadata: &Value) -> String {
    let mut value = "dxgi=n;d3d11=n;d3d10core=n;d3d9=n;d3d12=n;d3d12core=n".to_owned();
    if feature(metadata, "wine-winhttp-http2-v1") {
        value.push_str(";winhttp=b;libnghttp2=n");
    }
    if feature(metadata, "dxvk-constant-compare-v1") {
        value.push_str(";d3d8=n");
    }
    value
}
pub(crate) struct Prepared {
    pub _prefix_lease: File,
    _runtime_lease: Option<File>,
    pub host_libraries: bool,
    pub wine_overrides: String,
    pub cloud_enabled: bool,
}
pub(crate) fn prepare(
    context: &Context,
    home: &Path,
    display: &[(&'static str, std::ffi::OsString)],
    cancel: &std::sync::atomic::AtomicBool,
    bootstrap_stderr: Option<File>,
) -> io::Result<Prepared> {
    cancelled(cancel)?;
    let runtime_lease=crate::core_runtime_import::managed_runtime_root(&context.runtime.root)
        .map(crate::core_runtime_import::hold_runtime).transpose()?.flatten();
    let metadata: Value = serde_json::from_slice(&read(
        &context.runtime.root.join("XODUS_NEXUS_PATCH.json"),
        2 * 1024 * 1024,
    )?)
    .map_err(|_| fail())?;
    let host = feature(&metadata, "wine-host-libraries-v1");
    let cloud = feature(&metadata, "cloud-saves-pr28");
    if cloud && !feature(&metadata, "xodus-tcp-bridge-v1") {
        return Err(invalid("The active runtime has cloud saves without the required service bridge. Update that runtime before playing."));
    }
    let owner = fs::metadata("/proc/self")?.uid();
    let root = directory(&context.data_root)?;
    let root_info = root.metadata()?;
    crate::core::check_game_data_container(&context.data_root, &root_info, owner)?;
    let relative = context
        .paths
        .compatibility
        .strip_prefix(&context.data_root)
        .map_err(|_| fail())?;
    // Check the binding before any mkdir/chmod. Pending imports do not yet
    // expose the normal pfx path, so prefix_idle doesn't start its waiter.
    let managed_named = context.managed_import && matches!(&context.identity, Identity::Named(_));
    let verify = if managed_named {
        crate::core_prefix::verify_for_preparation
    } else {
        crate::core_prefix::verify
    };
    verify(
        &context.data_root,
        &context.game_id,
        &context.identity,
        context.runtime.prefix_schema,
    )?;
    prefix_idle(context, home, host, cancel)?;
    let (compat, relaxed) = ensure(&root, &context.data_root, relative, owner, root_info.mode() & 0o020 != 0)?;
    compat
        .try_lock()
        .map_err(|_| invalid("This game prefix is already in use by another launcher session"))?;
    private(&compat, owner)?;
    cancelled(cancel)?;
    if managed_named {
        if runtime_lease.is_none() {
            return Err(invalid("The installed Nexus runtime could not be reserved for this imported prefix."));
        }
        crate::core_save_import::activate_pending(&compat, context, cancel)?;
        crate::core_prefix::verify(
            &context.data_root,
            &context.game_id,
            &context.identity,
            context.runtime.prefix_schema,
        )?;
    }
    bind(context, &compat)?;
    let (prefix, _) = ensure(&compat, &context.paths.compatibility, Path::new("pfx"), owner, relaxed)?;
    private(&prefix, owner)?;

    rebase(&prefix, &context.runtime, &compat)?;
    if missing(&context.paths.compatibility.join("pfx")) {
        let mut command = Command::new(context.runtime.root.join("proton"));
        command
            .env_clear()
            .envs(display.iter().map(|(k, v)| (*k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(bootstrap_stderr.map_or_else(Stdio::null, Stdio::from))
            .args(["run", "cmd", "/c", "exit"]);
        environment(
            &mut command,
            &context.runtime.root,
            &context.paths.compatibility,
            home,
            host,
        )?;
        let bootstrap_plan=crate::play_context::Shared::capture(&context.runtime.root,&context.paths.compatibility,home,host,wine_overrides(&metadata))?;
        let mut bootstrap_owner=ServerOwner::capture(&bootstrap_plan,display)?;
        use std::os::unix::process::CommandExt;
        command.process_group(0);
        let mut helper = OwnedHelper {
            child: command.spawn()?,
            group: true,
        };
        let deadline = Instant::now() + Duration::from_secs(90);
        let status = loop {
            cancelled(cancel)?;
            if let Some(status) = helper.child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                return Err(invalid(
                    "Proton prefix preparation timed out. The prefix location was not changed.",
                ));
            }
            std::thread::sleep(Duration::from_millis(40));
        };
        if !status.success() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!(
                "Proton exited during prefix initialization ({status}). The existing prefix location was kept."
            )));
        }
        if missing(&context.paths.compatibility.join("pfx")) {
            return Err(invalid("Proton finished without installing all required prefix modules. The existing prefix location was kept."));
        }
        if bootstrap_owner.settle(cancel,deadline)? {
            cancelled(cancel)?;
            return Err(invalid("Proton prefix preparation timed out while settling Wine"));
        }
    }
    private(&compat, owner)?;
    private(&prefix, owner)?;
    rebase(&prefix, &context.runtime, &compat)?;
    cancelled(cancel)?;
    stage(context, &prefix, &metadata)?;
    Ok(Prepared {
        _prefix_lease: compat,
        _runtime_lease: runtime_lease,
        host_libraries: host,
        wine_overrides: wine_overrides(&metadata),
        cloud_enabled: cloud,
    })
}
#[cfg(test)]
mod tests {
    use super::*;

    fn location(data: &Path, game: &Value) -> Context {
        let id = game["id"].as_str().unwrap();
        let identity = crate::core_prefix::capture(data, id, game).unwrap();
        Context {
            runtime: crate::core_runtime::Resolved {
                family: "nexus".into(), root: data.join("runtime"), wine: data.join("runtime/files/bin/wine"),
                source_commit: String::new(), build_id: None, manifest_sha256: String::new(), prefix_schema: Some(1), legacy: false,
            },
            paths: identity.paths(data, id).unwrap(), identity, data_root: data.to_owned(),
            game_id: id.into(), selection: "default".into(), managed_import: false,
        }
    }

    #[test]
    fn new_prefix_uses_title_and_saves_a_stable_binding_without_replacing_a_collision() {
        let slot = tempfile::Builder::new().permissions(Permissions::from_mode(0o700))
            .tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = slot.path().join("service");
        let data = slot.path().join("data");
        for path in [&profile, &data] { fs::DirBuilder::new().mode(0o700).create(path).unwrap(); }
        let lease = crate::core::profile_directory(&profile, fs::metadata("/proc/self").unwrap().uid()).unwrap();
        lease.try_lock().unwrap();
        let mut rows = Vec::new();
        for id in ["first", "second", "old"] {
            let installed = profile.join("Games").join(id);
            fs::DirBuilder::new().recursive(true).mode(0o700).create(&installed).unwrap();
            rows.push(json!({"id":id,"path":installed,"title":"ARC: Riders / Demo","installState":"ready"}));
        }
        crate::core_import::save(&lease, &json!({"games":rows,"gamePreferences":{"first":{"runtimePrefixIdentity":{"layout":"game"},"lastPlayed":"old value"}}})).unwrap();
        let snapshot = crate::core::snapshot(&profile).unwrap();
        let first = &snapshot["games"][0];
        let second = &snapshot["games"][1];
        let old = &snapshot["games"][2];
        let original = location(&data, first);
        let candidate = title_prefix(&original, first, &snapshot).unwrap().unwrap();
        assert_eq!(candidate.paths.compatibility, data.join("compatdata/ARC Riders Demo"));
        assert!(!data.join("compatdata").exists(), "planning is read-only");

        let collided = data.join("compatdata/arc riders demo");
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&collided).unwrap();
        fs::write(collided.join("do not replace.sav"), b"not ours").unwrap();
        assert!(reserve_title_prefix(&profile, &lease, first, &original, &candidate).is_err());
        assert!(!candidate.paths.compatibility.exists());
        let candidate = title_prefix(&original, first, &snapshot).unwrap().unwrap();
        assert_eq!(candidate.paths.compatibility, data.join("compatdata/ARC Riders Demo (2)"));
        reserve_title_prefix(&profile, &lease, first, &original, &candidate).unwrap();
        assert_eq!(fs::read(collided.join("do not replace.sav")).unwrap(), b"not ours");
        assert!(!original.paths.compatibility.exists());
        crate::core_prefix::verify(&data, "first", &candidate.identity, Some(1)).unwrap();
        let prefix = candidate.paths.compatibility.join("pfx");
        fs::create_dir(prefix.join("drive_c")).unwrap();
        fs::write(prefix.join("drive_c/original.sav"), b"new save").unwrap();
        let view = crate::core::snapshot(&profile).unwrap();
        let mut cached = snapshot.clone();
        crate::core_game_settings::refresh_prefix_binding(&profile, &mut cached, "first").unwrap();
        assert_eq!(cached["games"][0], view["games"][0], "a second operation in the same process sees the saved binding");
        assert_eq!(cached["games"][1], snapshot["games"][1]);
        let mut renamed = view["games"][0].clone();
        renamed["title"] = "Name changed later".into();
        renamed["runtime"] = "nexus-cachyos".into();
        assert_eq!(renamed["lastPlayed"], "old value");
        let reopened = location(&data, &renamed);
        assert_eq!(reopened.paths.compatibility, candidate.paths.compatibility);
        assert!(title_prefix(&reopened, &renamed, &view).unwrap().is_none());
        assert_eq!(crate::core_folders::saves(&view, &renamed).unwrap()["folder"], json!(prefix));
        assert_eq!(fs::read(prefix.join("drive_c/original.sav")).unwrap(), b"new save");

        let another = location(&data, second);
        let next = title_prefix(&another, second, &view).unwrap().unwrap();
        assert_eq!(next.paths.compatibility, data.join("compatdata/ARC Riders Demo (3)"));
        let old = location(&data, old);
        fs::create_dir(&old.paths.compatibility).unwrap();
        assert!(title_prefix(&old, &snapshot["games"][2], &view).unwrap().is_none(), "even an empty existing ID directory is preserved");
        assert_eq!(unused_title(&data, None, "SECOND", &view).unwrap(), "SECOND (2)");
        assert_eq!(unused_title(&data, None, "0123456789abcdef", &view).unwrap(), "0123456789abcdef (2)");
        let future_native = format!("BASE00000001-{}", "a".repeat(32));
        assert_eq!(unused_title(&data, None, &future_native, &view).unwrap(), format!("{future_native} (2)"));
    }

    #[test]
    fn existing_prefix_and_save_bytes_survive_module_refresh_and_failure() {
        let test = tempfile::Builder::new()
            .prefix("runtime-prefix-check-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("private"))
            .unwrap();
        let data = test.path().join("data");
        let runtime = data.join("runtime/variants/nexus/releases/current");
        let old = data.join("runtime/variants/nexus/releases/previous");
        let compat = data.join("compatdata/game");
        let prefix = compat.join("pfx");
        let system = prefix.join("drive_c/windows/system32");
        let saves = prefix.join("drive_c/users/steamuser/Documents");
        let module = "files/lib/wine/x86_64-windows/libnghttp2.dll";
        for path in [
            &system,
            &saves,
            &runtime.join("files/lib/wine/x86_64-windows"),
            &old.join("files/lib/wine/x86_64-windows"),
        ] {
            fs::DirBuilder::new().recursive(true).mode(0o700).create(path).unwrap();
        }
        fs::set_permissions(&prefix, Permissions::from_mode(0o700)).unwrap();
        let generated = [data.join("compatdata"), prefix.join("drive_c"), prefix.join("drive_c/windows"), system.clone()];
        for path in &generated {
            fs::set_permissions(path, Permissions::from_mode(0o775)).unwrap();
        }
        fs::DirBuilder::new().recursive(true).mode(0o700).create(runtime.join("files/bin")).unwrap();
        let waiter = runtime.join("files/bin/wineserver");
        fs::write(&waiter, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&waiter, Permissions::from_mode(0o700)).unwrap();
        let save = saves.join("existing.sav");
        let saved = b"existing nonempty user save stays exactly here";
        fs::write(&save, saved).unwrap();
        for name in ["libvkd3d-utils-1.dll", "dxgi.dll", "d3d12.dll"] {
            fs::write(system.join(name), b"existing prefix module").unwrap();
        }
        fs::write(system.join("libnghttp2.dll"), b"older prefix component").unwrap();
        let link_module = "files/lib/wine/x86_64-windows/reference.dll";
        fs::write(old.join(link_module), b"older linked resource").unwrap();
        fs::write(runtime.join(link_module), b"current linked resource").unwrap();
        symlink(old.join(link_module), system.join("reference.dll")).unwrap();
        let component = b"new checked shared component";
        fs::write(runtime.join(module), component).unwrap();
        fs::set_permissions(runtime.join(module), Permissions::from_mode(0o644)).unwrap();
        fs::write(runtime.join("XODUS_NEXUS_PATCH.json"),serde_json::to_vec(&json!({"features":["wine-winhttp-http2-v1"],"components":{"libnghttp2.dll":format!("{:x}",Sha256::digest(component))}})).unwrap()).unwrap();
        let context = Context {
            runtime: crate::core_runtime::Resolved {
                family: "nexus".into(),
                root: runtime.clone(),
                wine: runtime.join("files/bin/wine"),
                source_commit: "0".repeat(40),
                build_id: Some("0".repeat(64)),
                manifest_sha256: "0".repeat(64),
                prefix_schema: Some(1),
                legacy: false,
            },
            identity: Identity::Game,
            paths: crate::core_prefix::Paths {
                compatibility: compat.clone(),
                legacy_wine: data.join("prefixes/game"),
            },
            data_root: data.clone(),
            game_id: "game".into(),
            selection: "nexus".into(),
            managed_import: false,
        };
        fs::set_permissions(&data, Permissions::from_mode(0o755)).unwrap();
        let before = fs::metadata(&prefix).unwrap();
        let guard = prepare(
            &context,
            test.path(),
            &[],
            &std::sync::atomic::AtomicBool::new(false),
            None,
        )
        .unwrap();
        drop(guard);
        fs::set_permissions(&data, Permissions::from_mode(0o775)).unwrap();
        drop(prepare(&context, test.path(), &[], &std::sync::atomic::AtomicBool::new(false), None).unwrap());
        assert_eq!(fs::metadata(&data).unwrap().mode() & 0o777, 0o775);
        assert_eq!(fs::read(&save).unwrap(), saved);
        assert_eq!(fs::read(system.join("libnghttp2.dll")).unwrap(), component);
        assert_eq!(
            fs::read_link(system.join("reference.dll")).unwrap(),
            runtime.join(link_module)
        );
        let after = fs::metadata(&prefix).unwrap();
        assert_eq!((before.dev(), before.ino()), (after.dev(), after.ino()));
        for path in &generated {
            assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o775);
        }
        assert!(!compat.join(".nexus-runtime-family.json").exists());
        fs::set_permissions(&system, Permissions::from_mode(0o777)).unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        assert!(prepare(&context, test.path(), &[], &cancel, None).is_err());
        assert_eq!(fs::metadata(&system).unwrap().mode() & 0o777, 0o777);
        fs::set_permissions(&system, Permissions::from_mode(0o775)).unwrap();
        fs::set_permissions(&prefix, Permissions::from_mode(0o770)).unwrap();
        assert!(prepare(&context, test.path(), &[], &cancel, None).is_err());
        assert_eq!(fs::metadata(&prefix).unwrap().mode() & 0o777, 0o770);
        fs::set_permissions(&prefix, Permissions::from_mode(0o700)).unwrap();
        assert_eq!(fs::read(&save).unwrap(), saved);
        fs::write(runtime.join(module), b"invalid runtime bytes").unwrap();
        assert!(prepare(
            &context,
            test.path(),
            &[],
            &std::sync::atomic::AtomicBool::new(false),
            None,
        )
        .is_err());
        assert_eq!(fs::read(&save).unwrap(), saved);
        assert_eq!(fs::read(system.join("libnghttp2.dll")).unwrap(), component);
        let stopped = std::sync::atomic::AtomicBool::new(true);
        assert_eq!(
            prepare(&context, test.path(), &[], &stopped, None)
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::Interrupted
        );
        fs::write(&waiter, b"#!/bin/sh\nexec /bin/sleep 5\n").unwrap();
        let busy = prepare(
            &context,
            test.path(),
            &[],
            &std::sync::atomic::AtomicBool::new(false),
            None,
        )
        .err()
        .unwrap();
        assert!(busy.to_string().contains("active Wine session"));
        assert_eq!(fs::read(&save).unwrap(), saved);

        // A real child error remains available to the game's diagnostic log;
        // the launch error itself does not prescribe a distribution package.
        fs::write(&waiter,b"#!/bin/sh\nexit 0\n").unwrap();
        let proton = runtime.join("proton");
        fs::write(&proton,b"#!/bin/sh\nprintf '%s\\n' '/lib/ld-linux.so.2: could not open' >&2\nexit 34\n").unwrap();
        fs::set_permissions(&proton,Permissions::from_mode(0o700)).unwrap();
        let mut fresh = context;
        fresh.game_id = "fresh-fixture".into();
        fresh.paths = fresh.identity.paths(&data, &fresh.game_id).unwrap();
        let path = test.path().join("bootstrap.stderr");
        let log = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).unwrap();
        let error = prepare(&fresh, test.path(), &[], &std::sync::atomic::AtomicBool::new(false), Some(log)).err().unwrap();
        assert!(error.to_string().contains("exit status: 34"), "{error}");
        assert!(!error.to_string().contains("glibc.i686"));
        assert_eq!(fs::read_to_string(path).unwrap(),"/lib/ld-linux.so.2: could not open\n");
        assert_eq!(fs::read(save).unwrap(),saved);

    }
}
