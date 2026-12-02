//! An explicitly approved backend is selected at the next Core startup. All
//! roles for a session use that one verified pair; credentials stay outside
//! the package store. An image can fill an empty session once, but never replace a selected pair.
use crate::{
    core::{beneath, descend, invalid, profile_directory},
    core_backend_release::{self as release, InstallTarget},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
    time::Duration,
};

const STORE: &str = "nexus-backends";
const ACTIVE: &str = "current.json";
const RECEIPT: &str = "receipt.json";
const MEMBERS: [&str; 3] = ["xodus-cli", "xodus-service", "LICENSE"];
const MAX: u64 = 256 * 1024 * 1024;

fn bad() -> io::Error {
    invalid("The selected native backend or package store could not be verified.")
}
fn uid() -> io::Result<u32> {
    Ok(fs::metadata("/proc/self")?.uid())
}
fn valid_id(s: &str) -> bool {
    release::hex(s, 64)
}
fn cancelled(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Backend installation cancelled.",
        ))
    } else {
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    schema: u8,
    id: String,
    version: String,
    sdk: String,
    minimum: String,
    hashes: [String; 3],
}
impl Receipt {
    pub(crate) fn new(
        id: &str,
        version: &str,
        sdk: &str,
        minimum: &str,
        hashes: [&str; 3],
    ) -> Self {
        Self {
            schema: 1,
            id: id.into(),
            version: version.into(),
            sdk: sdk.into(),
            minimum: minimum.into(),
            hashes: hashes.map(str::to_owned),
        }
    }
    fn checked(&self, id: &str) -> io::Result<()> {
        if self.schema != 1
            || self.id != id
            || !valid_id(id)
            || !self.hashes.iter().all(|x| valid_id(x))
            || !crate::core_runtime_release::version_satisfies(
                env!("CARGO_PKG_VERSION"),
                &self.minimum,
            )?
        {
            return Err(bad());
        }
        crate::core_runtime_release::version_satisfies(&self.version, &self.sdk)?;
        Ok(())
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pointer {
    schema: u8,
    active: String,
    previous: Option<String>,
}
struct Selected {
    dir: File,
    receipt: Receipt,
}
static SESSION: OnceLock<Result<Option<Selected>, String>> = OnceLock::new();

fn owned_file(dir: &File, name: &str, owner: u32, max: u64) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(beneath(dir).join(name))?;
    let info = file.metadata()?;
    if !info.is_file()
        || info.uid() != owner
        || info.nlink() != 1
        || info.mode() & 0o077 != 0
        || info.len() == 0
        || info.len() > max
    {
        return Err(bad());
    }
    Ok(file)
}
fn json<T: serde::de::DeserializeOwned>(dir: &File, name: &str, owner: u32) -> io::Result<T> {
    let file = owned_file(dir, name, owner, 32 * 1024)?;
    let mut raw = Vec::new();
    file.take(32 * 1024 + 1).read_to_end(&mut raw)?;
    if raw.len() > 32 * 1024 {
        return Err(bad());
    }
    serde_json::from_slice(&raw).map_err(Into::into)
}
fn dir(parent: &File, name: &str, owner: u32) -> io::Result<File> {
    let fd = descend(parent.try_clone()?, Path::new(name), Some(owner))?;
    if fd.metadata()?.mode() & 0o077 != 0 {
        return Err(bad());
    }
    Ok(fd)
}
fn pointer(root: &File, owner: u32) -> io::Result<Option<Pointer>> {
    let p: Pointer = match json(root, ACTIVE, owner) {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if p.schema != 1
        || !valid_id(&p.active)
        || p.previous
            .as_ref()
            .is_some_and(|s| !valid_id(s) || *s == p.active)
    {
        return Err(bad());
    }
    Ok(Some(p))
}
fn open_member(pkg: &File, receipt: &Receipt, index: usize, owner: u32) -> io::Result<File> {
    let mut file = owned_file(pkg, MEMBERS[index], owner, MAX)?;
    let size = file.metadata()?.len();
    if index < 2 && file.metadata()?.mode() & 0o100 == 0 {
        return Err(bad());
    }
    let mut hash = Sha256::new();
    if io::copy(&mut (&mut file).take(MAX + 1), &mut hash)? != size
        || format!("{:x}", hash.finalize()) != receipt.hashes[index]
    {
        return Err(bad());
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(file)
}
fn package(root: &File, id: &str, owner: u32) -> io::Result<Selected> {
    if !valid_id(id) {
        return Err(bad());
    }
    let dir = dir(root, id, owner)?;
    dir.try_lock_shared().map_err(|_| bad())?;
    let receipt: Receipt = json(&dir, RECEIPT, owner)?;
    receipt.checked(id)?;
    for i in 0..MEMBERS.len() {
        open_member(&dir, &receipt, i, owner)?;
    }
    Ok(Selected { dir, receipt })
}
fn capture(profile: &Path) -> io::Result<Option<Selected>> {
    let owner = uid()?;
    let p = match profile_directory(profile, owner) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let root = match dir(&p, STORE, owner) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    root.try_lock_shared().map_err(|_| bad())?;
    let Some(pointer) = pointer(&root, owner)? else {
        return Ok(None);
    };
    package(&root, &pointer.active, owner).map(Some)
}
pub(crate) fn initialize(profile: &Path) {
    let selection = capture(profile).map_err(|e| e.to_string());
    if crate::app_paths::APPIMAGE && matches!(selection, Ok(None)) {
        return;
    }
    let _ = SESSION.set(selection);
}
pub(crate) fn needs_first_install() -> bool {
    crate::app_paths::APPIMAGE && SESSION.get().is_none()
}
pub(crate) struct FirstInstall {
    cancel: std::sync::Arc<AtomicBool>,
    task: Option<std::thread::JoinHandle<io::Result<Selected>>>,
}
impl FirstInstall {
    pub(crate) fn start(profile: &Path) -> io::Result<Self> {
        let profile = profile.to_owned();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let task = std::thread::Builder::new()
            .name("nexus-backend-first-install".into())
            .spawn(move || {
                let target = release::first_install(&stop)?;
                let mut committed = false;
                install_kind(
                    &profile,
                    &target,
                    &stop,
                    &mut committed,
                    true,
                    release::download_install,
                )
                .map_err(|_| invalid("The verified Nexus Backend could not be installed."))
            })?;
        Ok(Self {
            cancel,
            task: Some(task),
        })
    }
    pub(crate) fn poll(&mut self) -> Option<io::Result<()>> {
        if !self
            .task
            .as_ref()
            .is_some_and(std::thread::JoinHandle::is_finished)
        {
            return None;
        }
        Some(
            self.task
                .take()
                .unwrap()
                .join()
                .map_err(|_| bad())
                .and_then(|result| result)
                .and_then(|selected| SESSION.set(Ok(Some(selected))).map_err(|_| bad())),
        )
    }
}
impl Drop for FirstInstall {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}
fn selected() -> io::Result<Option<&'static Selected>> {
    match SESSION.get() {
        Some(Ok(p)) => Ok(p.as_ref()),
        Some(Err(_)) => Err(bad()),
        None => Ok(None),
    }
}
pub(crate) fn versions() -> io::Result<Option<(&'static str, &'static str)>> {
    Ok(selected()?.map(|p| (p.receipt.version.as_str(), p.receipt.sdk.as_str())))
}
pub(crate) fn folder() -> io::Result<Value> {
    use std::os::fd::AsRawFd;
    let package=selected()?.ok_or_else(||invalid("No managed backend is active"))?;
    let path=fs::read_link(format!("/proc/self/fd/{}",package.dir.as_raw_fd()))?;
    crate::core_folders::projection("backend",&path,&package.dir)
}

pub(crate) fn member(name: &str, owner: u32) -> io::Result<Option<File>> {
    let Some(p) = selected()? else {
        return Ok(None);
    };
    let i = MEMBERS
        .iter()
        .position(|n| *n == name)
        .filter(|n| *n < 2)
        .ok_or_else(bad)?;
    open_member(&p.dir, &p.receipt, i, owner).map(Some)
}

fn provider_probe(
    pkg: &File,
    receipt: &Receipt,
    owner: u32,
    root: &File,
    cancel: &AtomicBool,
) -> io::Result<()> {
    // Never point a not-yet-selected executable at the user's profile. No
    // real account, service process, desktop bus or browser is involved.
    let scratch = tempfile::Builder::new()
        .prefix(".backend-probe-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(beneath(root))?;
    let home = scratch.path().canonicalize()?;
    let binary = open_member(pkg, receipt, 0, owner)?;
    for args in [&["--provider-status"][..], &["account", "--json"][..]] {
        cancelled(cancel)?;
        let mut cmd = Command::new(beneath(&binary));
        cmd.env_clear()
            .current_dir(&home)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .args([
                "--credential-store",
                "portable",
                "--profile",
                "native-test-profile",
            ])
            .args(args);
        for key in [
            "HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_CACHE_HOME",
            "TMPDIR",
        ] {
            cmd.env(key, &home);
        }
        let bytes = crate::core_account::read_bounded_until_cancelled(
            &mut cmd,
            4096,
            Duration::from_secs(6),
            || cancel.load(Ordering::Acquire),
        )?;
        let view: Value = serde_json::from_slice(&bytes)?;
        let good = if args[0] == "--provider-status" {
            view["schema"] == 1
                && view["provider"] == "portable"
                && view["state"] == "ready"
                && view["code"] == "credential-provider-ready"
        } else {
            view["stored"] == false
        };
        if !good || fs::read_dir(&home)?.next().transpose()?.is_some() {
            return Err(invalid(
                "The replacement backend did not pass the isolated portable-account probe.",
            ));
        }
    }
    Ok(())
}

fn prune(root: &File, keep: &Pointer, owner: u32) -> io::Result<usize> {
    let mut removed = 0;
    for entry in fs::read_dir(beneath(root))? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .filter(|s| valid_id(s) && *s != keep.active && keep.previous.as_deref() != Some(*s))
        else {
            continue;
        };
        let Ok(pkg) = dir(root, id, owner) else {
            continue;
        };
        // Every Core using this pair owns a shared lease, even while idle.
        if pkg.try_lock().is_err() {
            continue;
        }
        let Ok(receipt) = json::<Receipt>(&pkg, RECEIPT, owner) else {
            continue;
        };
        if receipt.checked(id).is_err()
            || MEMBERS
                .iter()
                .enumerate()
                .any(|(i, _)| open_member(&pkg, &receipt, i, owner).is_err())
        {
            continue;
        }
        let names = fs::read_dir(beneath(&pkg))?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        if names.len() != 4
            || names
                .iter()
                .any(|n| n != RECEIPT && !MEMBERS.iter().any(|m| n == *m))
        {
            continue;
        }
        let m = fs::symlink_metadata(entry.path())?;
        let pinned = pkg.metadata()?;
        if !m.is_dir() || (m.dev(), m.ino()) != (pinned.dev(), pinned.ino()) {
            continue;
        }
        // Never recurse or follow links. The exact verified package contains
        // four regular files and nothing else.
        for member in MEMBERS.into_iter().chain([RECEIPT]) {
            fs::remove_file(beneath(&pkg).join(member))?;
        }
        fs::remove_dir(entry.path())?;
        root.sync_all()?;
        removed += 1;
    }
    Ok(removed)
}

pub(crate) fn install(
    profile: &Path,
    target: &InstallTarget,
    cancel: &AtomicBool,
    committed: &mut bool,
) -> io::Result<()> {
    install_kind(
        profile,
        target,
        cancel,
        committed,
        false,
        release::download_install,
    )
    .map(drop)
}

fn install_kind(
    profile: &Path,
    target: &InstallTarget,
    cancel: &AtomicBool,
    committed: &mut bool,
    first: bool,
    download: impl FnOnce(&InstallTarget, &File, &AtomicBool) -> io::Result<Receipt>,
) -> io::Result<Selected> {
    cancelled(cancel)?;
    let owner = uid()?;
    let lease = crate::core::ensure_profile_directory(profile, owner)?;
    // The independent package store lease serializes first installation.
    // Do not block the setup wizard's profile preferences during a download.
    if !first {
        lease
            .try_lock()
            .map_err(|_| invalid("The launcher profile is busy"))?;
    }
    match DirBuilder::new()
        .mode(0o700)
        .create(beneath(&lease).join(STORE))
    {
        Ok(()) => lease.sync_all()?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    let root = dir(&lease, STORE, owner)?;
    root.try_lock()
        .map_err(|_| invalid("Another launcher is changing these backend packages"))?;
    let old = pointer(&root, owner)?;
    if first && old.is_some() {
        return Err(crate::core_components::stale(
            "A backend was selected by another launcher. Restart Nexus.",
        ));
    }
    let current = old
        .as_ref()
        .map(|p| package(&root, &p.active, owner))
        .transpose()?;
    let version = current
        .as_ref()
        .map(|p| p.receipt.version.as_str())
        .unwrap_or_else(|| {
            if crate::app_paths::APPIMAGE {
                "0.0.0"
            } else {
                crate::core_account::bundled_version()
            }
        });
    if crate::core_runtime_release::version_satisfies(version, &target.version)? {
        return Err(crate::core_components::stale(
            "The installed backend is no longer older than the reviewed version.",
        ));
    }
    let temp = tempfile::Builder::new()
        .prefix(".backend-stage-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(beneath(&root))?;
    let stage = crate::core::directory(temp.path())?;
    let receipt = download(target, &stage, cancel)?;
    receipt.checked(&target.token)?;
    provider_probe(&stage, &receipt, owner, &root, cancel)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .open(beneath(&stage).join(RECEIPT))?;
    file.write_all(&serde_json::to_vec(&receipt)?)?;
    file.sync_all()?;
    stage.sync_all()?;
    cancelled(cancel)?;
    let destination = beneath(&root).join(&target.token);
    match crate::core_runtime_import::rename_new(temp.path(), &destination) {
        Ok(()) => root.sync_all()?,
        Err(e)
            if e.kind() == io::ErrorKind::AlreadyExists
                && package(&root, &target.token, owner)?.receipt == receipt =>
        {
            ()
        }
        Err(e) => return Err(e),
    }
    let installed = package(&root, &target.token, owner)?;
    if installed.receipt != receipt {
        return Err(bad());
    }
    let next = Pointer {
        schema: 1,
        active: target.token.clone(),
        previous: old.map(|p| p.active),
    };
    // Ensure the pinned package store is still the one discoverable by the
    // selected profile, before publishing into it. Keep the verified package
    // lease in Selected; never re-read the mutable pointer for activation.
    if first {
        let current = profile_directory(profile, owner)?;
        let current = dir(&current, STORE, owner)?.metadata()?;
        let captured = root.metadata()?;
        if (current.dev(), current.ino()) != (captured.dev(), captured.ino()) {
            return Err(bad());
        }
    }
    let mut pointer = tempfile::NamedTempFile::new_in(beneath(&root))?;
    pointer.write_all(&serde_json::to_vec(&next)?)?;
    pointer.as_file().sync_all()?;
    cancelled(cancel)?;
    let pointer_path = beneath(&root).join(ACTIVE);
    if first {
        // A restored pointer can appear even outside the cooperative lease.
        pointer
            .persist_noclobber(pointer_path)
            .map_err(|e| e.error)?;
    } else {
        pointer.persist(pointer_path).map_err(|e| e.error)?;
    }
    *committed = true;
    root.sync_all()?;
    if !first {
        if let Err(e) = prune(&root, &next, owner) {
            eprintln!("[nexus] Old backend cleanup deferred: {e}");
        }
    }
    Ok(installed)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(root: &File, id: &str, owner: u32) {
        DirBuilder::new()
            .mode(0o700)
            .create(beneath(root).join(id))
            .unwrap();
        let pkg = dir(root, id, owner).unwrap();
        let bytes = [
            b"inert CLI".as_slice(),
            b"inert service",
            b"fixture license",
        ];
        let hashes = bytes.map(|data| format!("{:x}", Sha256::digest(data)));
        let receipt = Receipt::new(
            id,
            "0.2.18",
            "0.2.15",
            "0.5.1",
            hashes.each_ref().map(String::as_str),
        );
        for (name, bytes) in MEMBERS.into_iter().zip(bytes) {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o500)
                .open(beneath(&pkg).join(name))
                .unwrap()
                .write_all(bytes)
                .unwrap();
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o400)
            .open(beneath(&pkg).join(RECEIPT))
            .unwrap()
            .write_all(&serde_json::to_vec(&receipt).unwrap())
            .unwrap();
    }
    #[test]
    fn backend_first_install_has_separate_lease_and_keeps_existing_profile() {
        let slot = tempfile::Builder::new()
            .prefix("separate-backend-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let profile = slot.path().join("service");
        let owner = uid().unwrap();
        let profile_lease = crate::core::ensure_profile_directory(&profile, owner).unwrap();
        profile_lease.try_lock().unwrap();
        fs::write(
            profile.join("encrypted-fixture"),
            b"protected account fixture",
        )
        .unwrap();
        let id = "a".repeat(64);
        let target = InstallTarget {
            version: "0.2.18".into(),
            sdk: "0.2.15".into(),
            token: id.clone(),
        };
        let cancel = AtomicBool::new(false);
        let mut committed = false;
        let selected=install_kind(&profile,&target,&cancel,&mut committed,true,|input,stage,_| {
             // A script cannot be exec'd through the same CLOEXEC fd.
             let source=slot.path().join("probe.c");
             let binary=slot.path().join("probe");
             fs::write(&source, br#"#include <stdio.h>
#include <string.h>
int main(int argc, char **argv) {
  if (argc >= 6 && !strcmp(argv[5], "--provider-status")) {
    puts("{\"schema\":1,\"provider\":\"portable\",\"state\":\"ready\",\"code\":\"credential-provider-ready\"}");
    return 0;
  }
  if (argc >= 7 && !strcmp(argv[5], "account") && !strcmp(argv[6], "--json")) {
    puts("{\"stored\":false}");
    return 0;
  }
  return 7;
}
"#)?;
             if !Command::new("cc").arg(&source).arg("-o").arg(&binary).status()?.success() {return Err(bad());}
             let cli=fs::read(binary)?;
            let bytes=[cli.as_slice(),b"inert service",b"license"];
            let hashes=bytes.map(|chunk| format!("{:x}",Sha256::digest(chunk)));
            for (name,data) in MEMBERS.into_iter().zip(bytes) {
                OpenOptions::new().write(true).create_new(true).mode(0o500).open(beneath(stage).join(name))?.write_all(data)?;
            }
            Ok(Receipt::new(&input.token,&input.version,&input.sdk,"0.5.1",hashes.each_ref().map(String::as_str)))
        }).unwrap();
        assert!(committed);
        assert_eq!(selected.receipt.id, id);
        assert_eq!(
            fs::read(profile.join("encrypted-fixture")).unwrap(),
            b"protected account fixture"
        );
        assert_eq!(capture(&profile).unwrap().unwrap().receipt.id, id);
        let mut overwritten = false;
        assert!(install_kind(
            &profile,
            &target,
            &cancel,
            &mut overwritten,
            true,
            |_, _, _| panic!("bootstrap must not even start replacing a selected backend")
        )
        .is_err());
        assert!(!overwritten);
    }

    #[test]
    fn backend_prune_keeps_active_rollback_held_unknown_and_unrelated_files() {
        let slot = tempfile::tempdir().unwrap();
        let root = crate::core::directory(slot.path()).unwrap();
        let owner = uid().unwrap();
        let ids = ["a", "b", "c", "d", "e"].map(|v| v.repeat(64));
        for id in &ids {
            fixture(&root, id, owner);
        }
        let active = package(&root, &ids[2], owner).unwrap();
        fs::write(
            slot.path().join(&ids[4]).join("unrecognized"),
            b"unknown file stays",
        )
        .unwrap();
        fs::write(slot.path().join("credential-sentinel"), b"unrelated").unwrap();
        let current = Pointer {
            schema: 1,
            active: ids[0].clone(),
            previous: Some(ids[1].clone()),
        };
        assert_eq!(prune(&root, &current, owner).unwrap(), 1);
        assert!(!slot.path().join(&ids[3]).exists());
        drop(active);
        assert_eq!(prune(&root, &current, owner).unwrap(), 1);
        for i in [0, 1, 4] {
            assert!(slot.path().join(&ids[i]).is_dir());
        }
        assert_eq!(
            fs::read(slot.path().join("credential-sentinel")).unwrap(),
            b"unrelated"
        );
    }
}
