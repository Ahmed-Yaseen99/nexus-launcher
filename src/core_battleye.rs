//! Select or provision the verified BattlEye component for one launch.
//! Never modify game files or Wine prefixes here.
use crate::core::{beneath, descend, descend_game_data, directory, invalid, private_game_data};
use crate::game_tools::Captured;
use nix::fcntl::OFlag;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const ENV: &str = "PROTON_BATTLEYE_RUNTIME";
const LOCATION: &str = "prerequisites/battleye_runtime";
const COMPONENT: &str = "battleye_runtime";
const URL: &str =
    "https://github.com/lutris/buildbot/releases/download/2024-05-21/battleeye_runtime.tar.xz";
const ARCHIVE_LEN: usize = 9_002_564;
const ARCHIVE_SHA: &str = "229eaedf3bc16d5bf548bc2aed94bc48c44e2038337eedacbd17c6c7244cd212";
const TAR_LEN: u64 = 10_047_488;
const CONFIGURED: &str = "BattlEye: using the verified standalone component.";
pub(crate) const CONSENT_CODE: &str = "BATTLEYE_INSTALL_CONFIRMATION";
const CANCELLED: &str = "BattlEye installation cancelled.";

#[derive(Debug)]
struct ConsentRequired;
impl std::fmt::Display for ConsentRequired {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("Open the game in Nexus and confirm the one-time BattlEye download (~9 MB) from Lutris.")
    }
}
impl std::error::Error for ConsentRequired {}

pub(crate) fn needs_consent(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<ConsentRequired>())
}

pub(crate) struct Install<'a> {
    pub confirmed: bool,
    pub offline: bool,
    pub borrowed_download: bool,
    pub cancel: &'a AtomicBool,
    pub progress: &'a crate::core_vc_runtime::Progress,
}

type Asset = (&'static str, u64, &'static str);
// Unmodified Lutris battleye_runtime.tar.xz (release 2024-05-21).
// These hashes identify the exact component tested on WinGDK, not a download
// URL or an authorization to distribute the binaries.
const STANDALONE: &[Asset] = &[
    (
        "BEClient.so",
        3_370_976,
        "6d4aedcf0e309dcda367cc3add5b0dcf6867c3494811e86a265dd876c3a53a85",
    ),
    (
        "BEClient_x64.so",
        6_456_252,
        "c39d4f934d76043ba7183dea0807809bdad3afe6e973a5469f1143c4ca45dd82",
    ),
    (
        "v1/lib/wine/beclient.dll.so",
        98_720,
        "64301dcfcccc68e741eb14a1914b6296cc9a15fc38afd400c25ff7272b639e48",
    ),
    (
        "v1/lib/wine/fakedlls/beclient.dll",
        1_032,
        "31481e5cb1a6f00538ae27b54754877597537696d7c94ab4c30602941792aa7e",
    ),
    (
        "v1/lib64/wine/beclient_x64.dll.so",
        106_792,
        "6aa86ad273fb5a533d018a9d7d5ca3b7ca31d9cc6f6b5e5f108fff71c2876cdc",
    ),
    (
        "v1/lib64/wine/fakedlls/beclient_x64.dll",
        1_032,
        "158a3dfe5f9204589419862e7625ab63e0fa371e6c4bb178e04952a3be79e247",
    ),
];

fn regular(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("BattlEye component entry is not a regular file"));
    }
    Ok(file)
}

fn detected(game: &Path, executable: &str, owner: u32) -> bool {
    let relative = executable.replace('\\', "/");
    let relative = Path::new(&relative);
    if !relative
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
        || !relative
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.to_ascii_lowercase().ends_with("_be.exe"))
    {
        return false;
    }
    let Some(parent) = relative.parent() else {
        return false;
    };
    let marker =
        directory(game).and_then(|root| descend_game_data(root, &parent.join("BattlEye"), owner));
    marker.is_ok_and(|dir| {
        ["BELauncher.ini", "BEClient_x64.dll"].iter().all(|name| {
            regular(&beneath(&dir).join(name))
                .and_then(|file| file.metadata())
                .is_ok_and(|meta| meta.uid() == owner && meta.mode() & 0o002 == 0 && meta.len() > 0)
        })
    })
}

fn verify_tree(dir: &File, prefix: &Path, owner: u32, spec: &[Asset]) -> io::Result<()> {
    let altered = || invalid("BattlEye component does not match the verified layout");
    let mut expected = spec
        .iter()
        .filter_map(|(path, _, _)| {
            Path::new(path)
                .strip_prefix(prefix)
                .ok()?
                .components()
                .next()
                .map(|c| c.as_os_str())
        })
        .collect::<BTreeSet<_>>();
    for item in fs::read_dir(beneath(dir))? {
        let name = item?.file_name();
        if !expected.remove(name.as_os_str()) {
            return Err(altered());
        }
        let relative = prefix.join(&name);
        if let Some((_, size, expected_hash)) =
            spec.iter().find(|(path, _, _)| Path::new(path) == relative)
        {
            let file = regular(&beneath(dir).join(&name))?;
            let info = file.metadata()?;
            if info.len() != *size || info.uid() != owner || info.mode() & 0o022 != 0 {
                return Err(altered());
            }
            let mut hash = Sha256::new();
            if io::copy(&mut file.take(*size + 1), &mut hash)? != *size
                || format!("{:x}", hash.finalize()) != *expected_hash
            {
                return Err(altered());
            }
        } else {
            let child = descend(dir.try_clone()?, Path::new(&name), Some(owner))?;
            verify_tree(&child, &relative, owner, spec)?;
        }
    }
    if !expected.is_empty() {
        return Err(altered());
    }
    Ok(())
}

fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, CANCELLED));
    }
    Ok(())
}

fn data_directory(data_root: &Path, owner: u32) -> io::Result<File> {
    let root = private_game_data(data_root, owner)?;
    if root.metadata()?.mode() & 0o022 != 0 {
        return Err(invalid(
            "BattlEye prerequisites require a protected Nexus data folder.",
        ));
    }
    Ok(root)
}

fn same_mount(parent: &File, child: &File) -> io::Result<()> {
    use crate::core_install_state::evidence::mount_id;
    if mount_id(parent)? != mount_id(child)? {
        return Err(invalid(
            "BattlEye prerequisites must stay inside the Nexus data folder.",
        ));
    }
    Ok(())
}

fn verified(data_root: &Path, root: &File, owner: u32) -> io::Result<Option<PathBuf>> {
    let component = match descend(root.try_clone()?, Path::new(LOCATION), Some(owner)) {
        Ok(component) => component,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    same_mount(root, &component)?;
    verify_tree(&component, Path::new(""), owner, STANDALONE).map_err(|_| {
        invalid("Existing BattlEye component did not pass verification. Nothing was replaced.")
    })?;
    let path = data_root.join(LOCATION);
    let at_path = directory(&path)?.metadata()?;
    let pinned = component.metadata()?;
    if (at_path.dev(), at_path.ino()) != (pinned.dev(), pinned.ino()) {
        return Err(invalid(
            "The BattlEye component location changed during verification.",
        ));
    }
    Ok(Some(path))
}

fn pinned_archive(bytes: &[u8]) -> io::Result<()> {
    if bytes.len() != ARCHIVE_LEN || format!("{:x}", Sha256::digest(bytes)) != ARCHIVE_SHA {
        return Err(invalid(
            "The Lutris BattlEye download did not match the pinned archive. Nothing was installed.",
        ));
    }
    Ok(())
}

fn download(cancel: &AtomicBool) -> io::Result<Vec<u8>> {
    let failed =
        || invalid("Could not download BattlEye from the Lutris GitHub release. Try Play again.");
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut response = crate::core_components::asset_response(URL, true, cancel).map_err(|e| {
        if e.kind() == io::ErrorKind::Interrupted {
            e
        } else {
            failed()
        }
    })?;
    let mut reader = response.body_mut().as_reader();
    let mut bytes = Vec::with_capacity(ARCHIVE_LEN);
    let mut buffer = [0; 65536];
    loop {
        check(cancel)?;
        if Instant::now() >= deadline {
            return Err(failed());
        }
        let count = reader.read(&mut buffer).map_err(|_| failed())?;
        if count == 0 {
            break;
        }
        if bytes.len() + count > ARCHIVE_LEN {
            return Err(invalid(
                "The Lutris BattlEye download exceeded its pinned size. Nothing was installed.",
            ));
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
    pinned_archive(&bytes)?;
    Ok(bytes)
}

fn unpack(bytes: &[u8], stage: &File, owner: u32, cancel: &AtomicBool) -> io::Result<()> {
    const DIRECTORIES: &[&str] = &[
        "",
        "v1",
        "v1/lib",
        "v1/lib64",
        "v1/lib/wine",
        "v1/lib64/wine",
        "v1/lib/wine/fakedlls",
        "v1/lib64/wine/fakedlls",
    ];
    const METADATA: &[&str] = &[
        "v1/lib/wine/.directory",
        "v1/lib64/wine/.directory",
        "v1/lib/wine/fakedlls/.directory",
    ];
    let altered =
        || invalid("The pinned BattlEye archive does not match the expected file layout.");
    // Both decompression and file paths are bounded; tar is never asked to unpack.
    let input = lzma_rust2::XzReader::new_mem_limit(bytes, false, 16 * 1024);
    let mut archive = tar::Archive::new(input.take(TAR_LEN));
    let mut seen = BTreeSet::new();
    for entry in archive.entries()?.raw(true) {
        check(cancel)?;
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        let name = entry.path_bytes();
        let relative = name
            .strip_prefix(b"battleeye_runtime/")
            .ok_or_else(altered)?;
        let relative = if kind.is_dir() {
            relative.strip_suffix(b"/").unwrap_or(relative)
        } else {
            relative
        };
        let path = std::str::from_utf8(relative).map_err(|_| altered())?;
        if !seen.insert(path.to_owned()) {
            return Err(altered());
        }
        if kind.is_dir() && entry.size() == 0 && DIRECTORIES.contains(&path) {
            continue;
        }
        if kind.is_file() && entry.size() == 64 && METADATA.contains(&path) {
            continue;
        }
        let (relative, size, _) = STANDALONE
            .iter()
            .find(|(relative, _, _)| *relative == path)
            .filter(|(_, size, _)| kind.is_file() && entry.size() == *size)
            .ok_or_else(altered)?;
        let dest = beneath(stage).join(relative);
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dest.parent().ok_or_else(altered)?)?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(dest)?;
        if io::copy(&mut entry, &mut output)? != *size {
            return Err(altered());
        }
        output.sync_all()?;
    }
    verify_tree(stage, Path::new(""), owner, STANDALONE)?;
    for path in DIRECTORIES.iter().rev() {
        descend(stage.try_clone()?, Path::new(path), Some(owner))?.sync_all()?;
    }
    Ok(())
}

fn install_archive(
    data_root: &Path,
    root: &File,
    owner: u32,
    bytes: &[u8],
    cancel: &AtomicBool,
) -> io::Result<PathBuf> {
    check(cancel)?;
    pinned_archive(bytes)?;
    match DirBuilder::new()
        .mode(0o700)
        .create(beneath(root).join("prerequisites"))
    {
        Ok(()) => root.sync_all()?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error),
    }
    let parent = descend(root.try_clone()?, Path::new("prerequisites"), Some(owner))?;
    same_mount(root, &parent)?;
    let dest = beneath(&parent).join(COMPONENT);
    match fs::symlink_metadata(&dest) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
        Ok(_) => {
            return verified(data_root, root, owner)?
                .ok_or_else(|| invalid("The BattlEye install location changed."))
        }
    }
    let stage = tempfile::Builder::new()
        .prefix(".battleye-stage-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(beneath(&parent))?;
    unpack(bytes, &directory(stage.path())?, owner, cancel)?;
    check(cancel)?;
    let current = descend(
        data_directory(data_root, owner)?,
        Path::new("prerequisites"),
        Some(owner),
    )?
    .metadata()?;
    let pinned = parent.metadata()?;
    if (current.dev(), current.ino()) != (pinned.dev(), pinned.ino()) {
        return Err(invalid(
            "The BattlEye destination changed before installation.",
        ));
    }
    match crate::core_runtime_import::rename_new(stage.path(), &dest) {
        Ok(()) => parent.sync_all()?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error),
    }
    verified(data_root, root, owner)?
        .ok_or_else(|| invalid("The installed BattlEye component could not be verified."))
}

fn configure_with(
    tools: &mut Captured,
    game: &Path,
    executable: &str,
    owner: u32,
    source: impl FnOnce() -> io::Result<PathBuf>,
) -> io::Result<Option<&'static str>> {
    if tools.environment.contains_key(ENV) || !detected(game, executable, owner) {
        return Ok(None);
    }
    let path = source()?
        .into_os_string()
        .into_string()
        .ok()
        .filter(|path| path.len() <= 4096 && !path.chars().any(char::is_control))
        .ok_or_else(|| invalid("Invalid BattlEye component path."))?;
    tools.environment.insert(ENV.into(), path);
    Ok(Some(CONFIGURED))
}

pub(crate) fn configure(
    tools: &mut Captured,
    game: &Path,
    executable: &str,
    owner: u32,
    install: Install<'_>,
    data_directory_path: impl FnOnce() -> io::Result<PathBuf>,
    protected: &[&Path],
) -> io::Result<Option<&'static str>> {
    configure_with(tools, game, executable, owner, || {
        check(install.cancel)?;
        let data_root = data_directory_path()?;
        let prerequisites = data_root.join("prerequisites");
        if std::iter::once(game)
            .chain(protected.iter().copied())
            .any(|path| prerequisites.starts_with(path) || path.starts_with(&prerequisites))
        {
            return Err(invalid(
                "The Nexus prerequisites folder overlaps the game, prefix or runtime.",
            ));
        }
        let root = data_directory(&data_root, owner)?;
        if let Some(path) = verified(&data_root, &root, owner)? {
            return Ok(path);
        }
        if install.offline {
            return Err(invalid(
                "Connect to the internet once to install the BattlEye component from Lutris.",
            ));
        }
        if install.borrowed_download {
            return Err(invalid(
                "Finish the active download before installing BattlEye.",
            ));
        }
        if !install.confirmed {
            return Err(io::Error::other(ConsentRequired));
        }
        crate::core_vc_runtime::phase(
            install.progress,
            "Downloading BattlEye from Lutris (~9 MB)…",
        );
        let bytes = download(install.cancel)?;
        crate::core_vc_runtime::phase(install.progress, "Verifying and installing BattlEye…");
        let path = install_archive(&data_root, &root, owner, &bytes, install.cancel)?;
        crate::core_vc_runtime::phase(install.progress, "");
        Ok(path)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn private_temp() -> tempfile::TempDir {
        tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap()
    }

    #[test]
    fn component_rejects_extra_missing_modified_symlink_and_writable_entries() {
        const SPEC: &[Asset] = &[(
            "v1/client.so",
            3,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        )];
        let dir = private_temp();
        let dir = dir.path();
        let owner = fs::metadata(dir).unwrap().uid();
        DirBuilder::new()
            .mode(0o700)
            .create(dir.join("v1"))
            .unwrap();
        let check = || verify_tree(&directory(dir).unwrap(), Path::new(""), owner, SPEC);
        assert!(check().is_err());
        let file = dir.join("v1/client.so");
        fs::write(&file, b"abc").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(check().is_ok());
        fs::write(dir.join("v1/other.dll"), b"abc").unwrap();
        assert!(check().is_err());
        fs::remove_file(dir.join("v1/other.dll")).unwrap();
        fs::write(&file, b"axc").unwrap();
        assert!(check().is_err());
        fs::write(&file, b"abc").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o660)).unwrap();
        assert!(check().is_err());
        let outside = tempfile::NamedTempFile::new().unwrap();
        fs::write(outside.path(), b"abc").unwrap();
        fs::remove_file(&file).unwrap();
        symlink(outside.path(), &file).unwrap();
        assert!(check().is_err());
    }

    #[test]
    fn sets_only_for_matching_package_and_preserves_even_empty_explicit_values() {
        let dir = private_temp();
        let dir = dir.path();
        let owner = fs::metadata(dir).unwrap().uid();
        let be = dir.join("Game/Binaries/BattlEye");
        fs::create_dir_all(&be).unwrap();
        fs::write(be.join("BELauncher.ini"), b"fixture").unwrap();
        let exe = "Game\\Binaries\\Game_BE.exe";
        let capture = |options| {
            crate::game_tools::Options::parse(&serde_json::json!({"launchOptions":options}))
                .unwrap()
                .capture(dir, false)
                .unwrap()
        };
        let mut tools = capture("%command%");
        assert_eq!(
            configure_with(&mut tools, dir, exe, owner, || panic!("missing marker")).unwrap(),
            None
        );
        fs::write(be.join("BEClient_x64.dll"), b"fixture").unwrap();
        for ordinary in ["Game/Binaries/Game.exe", "../Game/Binaries/Game_BE.exe"] {
            assert_eq!(
                configure_with(&mut tools, dir, ordinary, owner, || panic!("not BattlEye"))
                    .unwrap(),
                None
            );
        }
        for manual in [
            "PROTON_BATTLEYE_RUNTIME= %command%",
            "PROTON_BATTLEYE_RUNTIME=/custom %command%",
        ] {
            let mut tools = capture(manual);
            let original = tools.environment.clone();
            assert_eq!(
                configure_with(&mut tools, dir, exe, owner, || panic!("explicit")).unwrap(),
                None
            );
            assert_eq!(tools.environment, original);
        }
        assert!(configure_with(&mut tools, dir, exe, owner, || Err(invalid("missing"))).is_err());
        assert_eq!(
            configure_with(&mut tools, dir, exe, owner, || Ok(
                dir.join("managed runtime")
            ))
            .unwrap(),
            Some(CONFIGURED)
        );
        assert_eq!(
            tools.environment[ENV],
            dir.join("managed runtime").to_str().unwrap()
        );
    }

    #[test]
    fn missing_component_checks_offline_transfer_and_consent_before_install() {
        let dir = private_temp();
        let dir = dir.path();
        let owner = fs::metadata(dir).unwrap().uid();
        let game = dir.join("game");
        let marker = game.join("BattlEye");
        fs::create_dir_all(&marker).unwrap();
        for file in ["BELauncher.ini", "BEClient_x64.dll"] {
            fs::write(marker.join(file), b"fixture").unwrap();
        }
        let mut tools = crate::game_tools::Options::parse(&serde_json::Value::Null)
            .unwrap()
            .capture(dir, false)
            .unwrap();
        let cancel = AtomicBool::new(false);
        let progress = Default::default();
        for (offline, borrowed_download, confirmed) in [
            (true, false, true),
            (false, true, true),
            (false, false, false),
        ] {
            let err = configure(
                &mut tools,
                &game,
                "fixture_BE.exe",
                owner,
                Install {
                    confirmed,
                    offline,
                    borrowed_download,
                    cancel: &cancel,
                    progress: &progress,
                },
                || Ok(dir.to_owned()),
                &[],
            )
            .unwrap_err();
            assert_eq!(needs_consent(&err), !offline && !borrowed_download);
            assert!(!dir.join("prerequisites").exists());
            assert!(!tools.environment.contains_key(ENV));
        }
        let err = configure(
            &mut tools,
            &game,
            "fixture_BE.exe",
            owner,
            Install {
                confirmed: true,
                offline: false,
                borrowed_download: false,
                cancel: &cancel,
                progress: &progress,
            },
            || Ok(game.clone()),
            &[],
        )
        .unwrap_err();
        assert!(err.to_string().contains("overlaps"));
        assert!(!game.join("prerequisites").exists());
        let root = data_directory(dir, owner).unwrap();
        assert!(install_archive(dir, &root, owner, b"untrusted archive", &cancel).is_err());
        assert!(!dir.join("prerequisites").exists());
    }

    #[test]
    #[ignore = "downloads the exact Lutris release from the public internet"]
    fn live_lutris_download_install_and_reuse() {
        let dir = private_temp();
        let dir = dir.path();
        let owner = fs::metadata(dir).unwrap().uid();
        let game = dir.join("game");
        let marker = game.join("BattlEye");
        fs::create_dir_all(&marker).unwrap();
        for file in ["BELauncher.ini", "BEClient_x64.dll"] {
            fs::write(marker.join(file), b"fixture").unwrap();
        }
        let capture = || {
            crate::game_tools::Options::parse(&serde_json::Value::Null)
                .unwrap()
                .capture(dir, false)
                .unwrap()
        };
        let cancel = AtomicBool::new(false);
        let progress = Default::default();
        let run = |tools: &mut Captured, confirmed, offline| {
            configure(
                tools,
                &game,
                "fixture_BE.exe",
                owner,
                Install {
                    confirmed,
                    offline,
                    borrowed_download: false,
                    cancel: &cancel,
                    progress: &progress,
                },
                || Ok(dir.to_owned()),
                &[],
            )
        };
        let mut first = capture();
        assert_eq!(run(&mut first, true, false).unwrap(), Some(CONFIGURED));
        let installed = dir.join(LOCATION);
        assert_eq!(first.environment[ENV], installed.to_str().unwrap());
        let before = fs::metadata(&installed).unwrap().ino();
        assert_eq!(fs::metadata(&installed).unwrap().mode() & 0o777, 0o700);
        assert_eq!(fs::read_dir(dir.join("prerequisites")).unwrap().count(), 1);
        let mut second = capture();
        assert_eq!(run(&mut second, false, true).unwrap(), Some(CONFIGURED));
        assert_eq!(first.environment, second.environment);
        assert_eq!(fs::metadata(installed).unwrap().ino(), before);
    }
}
