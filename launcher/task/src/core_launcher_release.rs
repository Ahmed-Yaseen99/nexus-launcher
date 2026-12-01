//! Native launcher channel. Electron AppImage releases are never candidates.
use crate::{core::invalid, core_runtime_release::version_satisfies};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, io};

const REPO: &str = "domsvoboda/nexus-launcher";
const LIST: &str = "https://api.github.com/repos/domsvoboda/nexus-launcher/releases?per_page=30";
const ARCH: &str = "linux-x86_64";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    schema: u8,
    kind: String,
    version: String,
    target: String,
    source_commit: String,
    executable: Artifact,
    install_contract: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Artifact {
    name: String,
    size: u64,
    sha256: String,
}

fn asset(row: &Value, tag: &str, name: &str, cap: u64) -> io::Result<(String, u64, String)> {
    let rows = row["assets"]
        .as_array()
        .filter(|rows| rows.len() <= 64)
        .ok_or_else(|| invalid("Invalid native launcher asset list"))?;
    let mut assets = rows.iter().filter(|item| item["name"] == name);
    let item = assets
        .next()
        .ok_or_else(|| invalid("Native launcher release is incomplete"))?;
    let url = format!("https://github.com/{REPO}/releases/download/{tag}/{name}");
    if assets.next().is_some() || item["state"] != "uploaded" || item["browser_download_url"] != url
    {
        return Err(invalid("Invalid native launcher asset identity"));
    }
    let size = item["size"]
        .as_u64()
        .filter(|n| *n > 0 && *n <= cap)
        .ok_or_else(|| invalid("Invalid native launcher asset size"))?;
    let digest = item["digest"]
        .as_str()
        .and_then(|s| s.strip_prefix("sha256:"))
        .filter(|s| crate::core_backend_release::hex(s, 64))
        .ok_or_else(|| invalid("Missing native launcher asset digest"))?;
    Ok((url, size, digest.into()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InstallTarget {
    pub version: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
    compatible: bool,
}
impl InstallTarget {
    pub(crate) fn wire(&self) -> Value {
        json!({"version":self.version,"url":self.url,"size":self.size,"sha256":self.sha256})
    }
    pub(crate) fn from_wire(value: &Value) -> Option<Self> {
        Some(Self {
            version: value["version"].as_str()?.into(),
            url: value["url"].as_str()?.into(),
            size: value["size"].as_u64()?,
            sha256: value["sha256"]
                .as_str()
                .filter(|v| crate::core_backend_release::hex(v, 64))?
                .into(),
            compatible: true,
        })
    }
}
fn lookup(
    current: &str,
    mut read: impl FnMut(&str, u64) -> io::Result<Vec<u8>>,
) -> io::Result<Option<InstallTarget>> {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return Ok(None);
    }
    let bytes = read(LIST, 2_000_000)?;
    let releases: Vec<Value> = serde_json::from_slice(&bytes)
        .map_err(|_| invalid("Invalid GitHub launcher release list"))?;
    if releases.len() > 30 {
        return Err(invalid("Too many launcher releases"));
    }
    let mut seen = HashSet::new();
    let mut latest: Option<(&Value, &str, &str)> = None;
    for row in &releases {
        if row["draft"] != false || row["prerelease"] != false {
            continue;
        }
        let Some(tag) = row["tag_name"].as_str().filter(|v| v.len() <= 64) else {
            continue;
        };
        let Some(number) = tag
            .strip_prefix("native-v")
            .filter(|v| version_satisfies(v, v).is_ok())
        else {
            continue;
        };
        if !seen.insert(number) {
            return Err(invalid("Duplicate native launcher release"));
        }
        if version_satisfies(current, number)? {
            continue;
        }
        if latest.is_none_or(|(_, _, best)| version_satisfies(number, best).unwrap_or(false)) {
            latest = Some((row, tag, number));
        }
    }
    let Some((row, tag, number)) = latest else {
        return Ok(None);
    };
    if row["immutable"] != true {
        return Err(invalid("The native launcher release is not immutable"));
    }
    let stem = format!("nexus-launcher-{number}-{ARCH}");
    let (url, size, digest) = asset(row, tag, &format!("{stem}.manifest.json"), 32 * 1024)?;
    let (binary_url, binary_size, binary_digest) = asset(row, tag, &stem, 256 * 1024 * 1024)?;
    let raw = read(&url, size)?;
    if raw.len() as u64 != size || format!("{:x}", Sha256::digest(&raw)) != digest {
        return Err(invalid("Native launcher manifest hash mismatch"));
    }
    let m: Manifest =
        serde_json::from_slice(&raw).map_err(|_| invalid("Invalid native launcher manifest"))?;
    if m.schema != 1
        || m.kind != "nexus-native-launcher"
        || m.target != ARCH
        || m.version != number
        || !crate::core_backend_release::hex(&m.source_commit, 40)
        || m.executable.name != stem
        || m.executable.size != binary_size
        || m.executable.sha256 != binary_digest
    {
        return Err(invalid(
            "Native launcher manifest does not bind the published executable",
        ));
    }
    Ok(Some(InstallTarget {
        version: number.into(),
        url: binary_url,
        size: binary_size,
        sha256: binary_digest,
        compatible: m.install_contract.as_deref() == Some("portable-core-v1"),
    }))
}

#[cfg(test)]
fn review(
    current: &str,
    read: impl FnMut(&str, u64) -> io::Result<Vec<u8>>,
) -> io::Result<Option<String>> {
    Ok(lookup(current, read)?.map(|r| r.version))
}
pub(crate) fn plan_install(
    current: &str,
    read: impl FnMut(&str, u64) -> io::Result<Vec<u8>>,
) -> (Value, Option<InstallTarget>) {
    let mut row = json!({"id":"launcher","component":"launcher","label":"Nexus Launcher","currentVersion":current,"state":"deferred"});
    let mut target = None;
    let message = match lookup(current, read) {
        Ok(None) => {
            "No newer native Rust/Slint release is available. Electron AppImage assets are not native updates."
        }
        Err(_) => "Native launcher release could not be verified. Nothing will be replaced.",
        Ok(Some(reviewed)) => {
            row["targetVersion"] = reviewed.version.clone().into();
            if reviewed.compatible && launcher_location().is_ok() {
                row["state"] = "ready".into();
                target = Some(reviewed);
                "The launcher will be replaced after the other updates finish and Nexus restarts."
            } else {
                "This native release or launcher location does not support in-place replacement."
            }
        }
    };
    row["reason"] = message.into();
    (row, target)
}
pub(crate) fn stage(
    target: &InstallTarget,
    profile: &std::path::Path,
    cancel: &std::sync::atomic::AtomicBool,
) -> io::Result<()> {
    let exact = lookup(env!("CARGO_PKG_VERSION"), |url, limit| {
        crate::core_components::fetch(url, limit, cancel)
    })?
    .filter(|r| r == target && r.compatible)
    .ok_or_else(|| crate::core_components::stale("The reviewed launcher changed. Check again."))?;
    let mut data = crate::core_components::asset_response(&exact.url, true, cancel)?
        .into_body()
        .into_reader();
    let location = launcher_location()?;
    stage_with(&location, profile, &exact, &mut data, cancel)
}

use crate::core::{beneath, descend, directory, profile_directory};
use serde::Serialize;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const UPDATE_REQUEST: &str = "launcher-update-pending.json";
const PREVIOUS: &str = ".nexus-launcher-previous";
const MAX_EXEC: u64 = 256 * 1024 * 1024;
const MAX_EXISTING_EXEC: u64 = 2 * 1024 * 1024 * 1024;
struct Location {
    path: PathBuf,
    parent: File,
    current: File,
    uid: u32,
}
fn local_error() -> io::Error {
    invalid("The native launcher is not in a writable, owned installation or its file changed.")
}
fn owned_exec(parent: &File, name: &std::ffi::OsStr, uid: u32) -> io::Result<File> {
    let fd = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(beneath(parent).join(name))?;
    let m = fd.metadata()?;
    if !m.is_file()
        || m.uid() != uid
        || m.mode() & 0o6022 != 0
        || m.mode() & 0o100 == 0
        || m.len() == 0
        || m.len() > MAX_EXISTING_EXEC
    {
        return Err(local_error());
    }
    Ok(fd)
}
fn identical(a: &File, b: &File) -> io::Result<bool> {
    let a = a.metadata()?;
    let b = b.metadata()?;
    Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
}
fn launcher_location() -> io::Result<Location> {
    // A staged native executable must never replace the executable inside an
    // AppImage mount/extraction. Whole-image updates are a separate format.
    if crate::app_paths::APPIMAGE { return Err(local_error()); }
    let uid = fs::metadata("/proc/self")?.uid();
    let path = std::env::current_exe()?;
    if path.file_name().and_then(|p| p.to_str()) != Some("nexus") || path.canonicalize()? != path {
        return Err(local_error());
    }
    let parent_path = path.parent().ok_or_else(local_error)?;
    let parent = descend(
        directory(Path::new("/"))?,
        parent_path.strip_prefix("/").map_err(|_| local_error())?,
        None,
    )?;
    let m = parent.metadata()?;
    if m.uid() != uid || m.mode() & 0o022 != 0 {
        return Err(local_error());
    }
    let current = owned_exec(&parent, path.file_name().unwrap(), uid)?;
    let running = File::open("/proc/self/exe")?;
    if !identical(&current, &running)? {
        return Err(local_error());
    }
    Ok(Location {
        path,
        parent,
        current,
        uid,
    })
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    schema: u8,
    version: String,
    path: PathBuf,
    device: u64,
    inode: u64,
    size: u64,
    sha256: String,
}
impl Pending {
    fn leaf(&self) -> String {
        format!(".nexus-next-{}", self.sha256)
    }
    fn check(&self, location: &Location) -> io::Result<()> {
        let m = location.current.metadata()?;
        if self.schema != 1
            || !crate::core_backend_release::hex(&self.sha256, 64)
            || self.size == 0
            || self.size > MAX_EXEC
            || self.path != location.path
            || (self.device, self.inode) != (m.dev(), m.ino())
            || version_satisfies(env!("CARGO_PKG_VERSION"), &self.version)?
        {
            return Err(local_error());
        }
        Ok(())
    }
}
fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Launcher update cancelled.",
        ))
    } else {
        Ok(())
    }
}
fn stream(
    input: &mut impl Read,
    mut output: impl Write,
    size: u64,
    hash: &str,
    cancel: &AtomicBool,
) -> io::Result<()> {
    check(cancel)?;
    let mut bytes = [0u8; 64 * 1024];
    let mut head = [0u8; 64];
    if size < 64 {
        return Err(invalid("Native launcher executable is too small."));
    }
    input.read_exact(&mut head)?;
    if !head.starts_with(b"\x7fELF\x02\x01\x01")
        || !matches!(u16::from_le_bytes([head[16], head[17]]), 2 | 3)
        || u16::from_le_bytes([head[18], head[19]]) != 62
    {
        return Err(invalid(
            "Native launcher payload is not an x86-64 executable.",
        ));
    }
    let mut remaining = size - 64;
    let mut digest = Sha256::new();
    digest.update(head);
    output.write_all(&head)?;
    loop {
        check(cancel)?;
        let n = input.read(&mut bytes)?;
        if n == 0 {
            break;
        }
        remaining = remaining
            .checked_sub(n as u64)
            .ok_or_else(|| invalid("Launcher payload exceeds the approved size."))?;
        output.write_all(&bytes[..n])?;
        digest.update(&bytes[..n]);
    }
    if remaining != 0 || format!("{:x}", digest.finalize()) != hash {
        return Err(invalid("Launcher executable SHA-256 or size mismatch."));
    }
    check(cancel)
}
fn stage_with(
    location: &Location,
    profile: &Path,
    target: &InstallTarget,
    input: &mut impl Read,
    cancel: &AtomicBool,
) -> io::Result<()> {
    let lease = crate::core::ensure_profile_directory(profile, location.uid)?;
    lease
        .try_lock()
        .map_err(|_| invalid("The launcher profile is busy"))?;
    location.parent.try_lock().map_err(|_| local_error())?;
    let m = location.current.metadata()?;
    let pending = Pending {
        schema: 1,
        path: location.path.clone(),
        version: target.version.clone(),
        device: m.dev(),
        inode: m.ino(),
        size: target.size,
        sha256: target.sha256.clone(),
    };
    pending.check(location)?;
    let mut staged = tempfile::NamedTempFile::new_in(beneath(&location.parent))?;
    stream(input, &mut staged, pending.size, &pending.sha256, cancel)?;
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o700))?;
    staged.as_file().sync_all()?;
    // Linux rejects exec while any writable descriptor for the image is open.
    let staged = staged.into_temp_path();
    let image = File::open(&staged)?;
    let mut probe = std::process::Command::new(beneath(&image));
    probe
        .env_clear()
        .current_dir("/")
        .arg("--help")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped());
    let reply = crate::core_account::read_bounded_until_cancelled(
        &mut probe,
        16 * 1024,
        std::time::Duration::from_secs(5),
        || cancel.load(Ordering::Acquire),
    )?;
    if !reply.starts_with(b"nexus [") {
        return Err(invalid(
            "The replacement launcher did not pass its read-only startup probe.",
        ));
    }

    let leaf = pending.leaf();
    let path = beneath(&location.parent).join(&leaf);
    match crate::core_runtime_import::rename_new(staged.as_ref(), &path) {
        Ok(()) => location.parent.sync_all()?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            stream(
                &mut owned_exec(&location.parent, leaf.as_ref(), location.uid)?,
                io::sink(),
                pending.size,
                &pending.sha256,
                cancel,
            )?;
        }
        Err(e) => return Err(e),
    }
    let mut record = tempfile::NamedTempFile::new_in(beneath(&lease))?;
    record.write_all(&serde_json::to_vec(&pending)?)?;
    record.as_file().sync_all()?;
    check(cancel)?;
    record
        .persist(beneath(&lease).join(UPDATE_REQUEST))
        .map_err(|e| e.error)?;
    lease.sync_all()
}
fn pending(lease: &File, uid: u32) -> io::Result<Option<Pending>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(beneath(lease).join(UPDATE_REQUEST))
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let m = file.metadata()?;
    if !m.is_file()
        || m.uid() != uid
        || m.nlink() != 1
        || m.mode() & 0o077 != 0
        || m.len() > 16 * 1024
    {
        return Err(local_error());
    }
    let mut data = Vec::new();
    file.take(16 * 1024 + 1).read_to_end(&mut data)?;
    if data.len() > 16 * 1024 {
        return Err(local_error());
    }
    Ok(Some(serde_json::from_slice(&data)?))
}
pub(crate) fn staged(profile: &Path) -> bool {
    let Ok(location) = launcher_location() else {
        return false;
    };
    let Ok(lease) = profile_directory(profile, location.uid) else {
        return false;
    };
    pending(&lease, location.uid)
        .ok()
        .flatten()
        .is_some_and(|next| next.check(&location).is_ok())
}
/// GUI calls this only after explicit restart consent and OS-confirmed Core exit.
pub(crate) fn install_on_restart(profile: &Path) -> io::Result<Option<PathBuf>> {
    let uid = fs::metadata("/proc/self")?.uid();
    let lease = match profile_directory(profile, uid) {
        Ok(lease) => lease,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    lease
        .try_lock()
        .map_err(|_| invalid("The launcher profile is still busy."))?;
    let Some(next) = pending(&lease, uid)? else {
        return Ok(None);
    };
    let location = launcher_location()?;
    activate(&location, &next).map(Some)
}
fn activate(location: &Location, next: &Pending) -> io::Result<PathBuf> {
    next.check(location)?;
    location.parent.try_lock().map_err(|_| local_error())?;
    let leaf = next.leaf();
    let mut staged = owned_exec(&location.parent, leaf.as_ref(), location.uid)?;
    if staged.metadata()?.nlink() != 1 {
        return Err(local_error());
    }
    stream(
        &mut staged,
        io::sink(),
        next.size,
        &next.sha256,
        &AtomicBool::new(false),
    )?;
    staged.seek(SeekFrom::Start(0))?;
    let base = beneath(&location.parent);
    let target = base.join(location.path.file_name().unwrap());
    let previous = base.join(PREVIOUS);
    match fs::symlink_metadata(&previous) {
        Ok(m) if m.is_file() && m.uid() == location.uid && m.mode() & 0o6022 == 0 => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Ok(_) => return Err(local_error()),
        Err(e) => return Err(e),
    }
    let saved = tempfile::Builder::new()
        .prefix(".nexus-launcher-rollback-")
        .tempdir_in(&base)?;
    let saved_path = saved.path().join("nexus");
    fs::hard_link(&target, &saved_path)?;
    let current = owned_exec(
        &location.parent,
        location.path.file_name().unwrap(),
        location.uid,
    )?;
    if !identical(&location.current, &current)?
        || !identical(
            &staged,
            &owned_exec(&location.parent, leaf.as_ref(), location.uid)?,
        )?
    {
        return Err(local_error());
    }
    fs::rename(&saved_path, &previous)?;
    location.parent.sync_all()?;
    fs::rename(base.join(leaf), &target)?;
    location.parent.sync_all()?;
    // Retain the tiny receipt. It cannot be replayed against the new inode.
    Ok(location.path.clone())
}

#[cfg(test)]
pub(super) fn plan_row(current: &str, read: impl FnMut(&str, u64) -> io::Result<Vec<u8>>) -> Value {
    let version = lookup(current, read).map(|opt| opt.map(|r| r.version));
    let reason = match &version {
        Ok(None) => {
            "No newer native Rust/Slint release is available. Electron AppImage assets are not native updates."
        }
        Ok(Some(_)) => {
            "Native release metadata verified. Applying a launcher replacement is not supported by this build."
        }
        Err(_) => "Native launcher release could not be verified. Nothing will be replaced.",
    };
    let mut row = json!({"id":"launcher","component":"launcher","label":"Native Nexus launcher","currentVersion":current,"state":"deferred","reason":reason});
    if let Ok(Some(version)) = version {
        row["targetVersion"] = version.into();
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn launcher_stage_runs_read_only_help_and_defers_replacement_until_restart() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("nexus");
        let uid = fs::metadata("/proc/self").unwrap().uid();
        fs::write(&path, b"unmodified old launcher").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let parent = directory(root.path()).unwrap();
        let current = owned_exec(&parent, "nexus".as_ref(), uid).unwrap();
        let location = Location {
            path: path.clone(),
            parent,
            current,
            uid,
        };
        let source = root.path().join("help.c");
        let candidate = root.path().join("candidate");
        fs::write(
            &source,
            br#"#include <stdio.h>
#include <string.h>
int main(int argc, char **argv) {
    if (argc != 2 || strcmp(argv[1], "--help") != 0) return 2;
    puts("nexus [fixture-only]");
    return 0;
}"#,
        )
        .unwrap();
        assert!(
            std::process::Command::new("/usr/bin/cc")
                .arg(&source)
                .arg("-o")
                .arg(&candidate)
                .status()
                .unwrap()
                .success()
        );
        let binary = fs::read(&candidate).unwrap();
        let target = InstallTarget {
            version: "0.6.99".into(),
            size: binary.len() as u64,
            sha256: format!("{:x}", Sha256::digest(&binary)),
            url: String::new(),
            compatible: true,
        };
        let slot = tempfile::tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = slot.path().join("service");
        stage_with(
            &location,
            &profile,
            &target,
            &mut binary.as_slice(),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"unmodified old launcher");
        let lease = profile_directory(&profile, uid).unwrap();
        let next = pending(&lease, uid).unwrap().unwrap();
        location.parent.unlock().ok();
        assert_eq!(activate(&location, &next).unwrap(), path);
        assert_eq!(fs::read(&path).unwrap(), binary);
    }

    #[test]
    fn launcher_replacement_checks_bytes_and_inode_preserving_one_rollback() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("nexus");
        let uid = fs::metadata("/proc/self").unwrap().uid();
        fs::write(&path, b"current executable sentinel").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let parent = directory(root.path()).unwrap();
        let current = owned_exec(&parent, "nexus".as_ref(), uid).unwrap();
        let metadata = current.metadata().unwrap();
        let location = Location {
            path: path.clone(),
            parent,
            current,
            uid,
        };
        let mut binary = vec![0u8; 256];
        binary[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        binary[16] = 3;
        binary[18] = 62;
        let hash = format!("{:x}", Sha256::digest(&binary));
        let mut next = Pending {
            schema: 1,
            version: "0.6.99".into(),
            path: path.clone(),
            device: metadata.dev(),
            inode: metadata.ino(),
            size: binary.len() as u64,
            sha256: hash,
        };
        let next_path = root.path().join(next.leaf());
        fs::write(&next_path, b"broken").unwrap();
        fs::set_permissions(&next_path, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(activate(&location, &next).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"current executable sentinel");
        fs::write(&next_path, &binary).unwrap();
        next.inode += 1;
        assert!(activate(&location, &next).is_err());
        next.inode -= 1;
        // Close the preparation lock from the failed attempt as a fresh GUI
        // process would; unopened paths cannot bypass a clean close handshake.
        location.parent.unlock().ok();
        assert_eq!(activate(&location, &next).unwrap(), path);
        assert_eq!(fs::read(&path).unwrap(), binary);
        assert_eq!(
            fs::read(root.path().join(PREVIOUS)).unwrap(),
            b"current executable sentinel"
        );
    }

    #[test]
    #[ignore = "requires a captured public GitHub release list"]
    fn launcher_release_real_public_list_has_no_native_update() {
        let path = std::env::var_os("NEXUS_LAUNCHER_RELEASE_LIST").expect("captured release list");
        let raw = std::fs::read(path).unwrap();
        let result = review("0.5.1", |url, _| {
            assert_eq!(url, LIST);
            Ok(raw.clone())
        })
        .unwrap();
        assert_eq!(result, None);
    }
    #[test]
    fn launcher_release_uses_exact_native_assets_and_ignores_electron() {
        let tag = "native-v0.5.2";
        let name = "nexus-launcher-0.5.2-linux-x86_64";
        let digest = "a".repeat(64);
        let body = serde_json::to_vec(
            &json!({"schema":1,"kind":"nexus-native-launcher","version":"0.5.2","target":ARCH,
            "sourceCommit":"b".repeat(40),"executable":{"name":name,"size":1024,"sha256":digest}}),
        )
        .unwrap();
        let asset = |name: &str, size: u64, hash: &str| {
            json!({"name":name,"size":size,"digest":format!("sha256:{hash}"),"state":"uploaded",
            "browser_download_url":format!("https://github.com/{REPO}/releases/download/{tag}/{name}")})
        };
        let electron = json!({"tag_name":"v9.9.9","draft":false,"prerelease":false});
        let native = json!({"tag_name":tag,"draft":false,"prerelease":false,"immutable":true,"assets":[asset(name,1024,&digest),
            asset(&format!("{name}.manifest.json"),body.len() as u64,&format!("{:x}",Sha256::digest(&body)))]});
        let body = &body;
        let read = |rows: Vec<Value>| {
            move |url: &str, _| {
                if url == LIST {
                    Ok(serde_json::to_vec(&rows).unwrap())
                } else {
                    assert!(url.ends_with(".manifest.json"));
                    Ok(body.to_vec())
                }
            }
        };
        assert_eq!(review("0.5.1", read(vec![electron.clone()])).unwrap(), None);
        assert_eq!(review("0.5.2", read(vec![native.clone()])).unwrap(), None);
        let row = plan_row("0.5.1", read(vec![electron, native.clone()]));
        assert_eq!(row["targetVersion"], "0.5.2");
        assert_eq!(row["state"], "deferred");
        let mut wrong = native.clone();
        wrong["assets"][0]["browser_download_url"] = "https://github.com/other/release".into();
        assert!(review("0.5.1", read(vec![wrong])).is_err());
        let mut mutable = native;
        mutable["immutable"] = false.into();
        assert!(review("0.5.1", read(vec![mutable])).is_err());
    }
}
