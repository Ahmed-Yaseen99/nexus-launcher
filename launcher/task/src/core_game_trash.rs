//! Same-mount, recoverable freedesktop Trash handoff. There is no recursive
//! removal or copy fallback. The caller proves the exact installation tree.
use crate::{
    core::{beneath, descend, directory, invalid},
    core_install_state::evidence::mount_id,
};
use std::{
    ffi::CString,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

const HOME: &str = "NEXUS_TRASH_DATA_HOME";
pub(crate) fn forward(command: &mut std::process::Command) {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(".local/share"))
        });
    if let Some(data) = data {
        command.env(HOME, data);
    }
}

fn open_absolute(path: &Path) -> io::Result<File> {
    descend(
        directory(Path::new("/"))?,
        path.strip_prefix("/")
            .map_err(|_| invalid("Invalid Trash path"))?,
        None,
    )
}
fn private_child(parent: &File, name: &str, owner: u32) -> io::Result<File> {
    let path = beneath(parent).join(name);
    match DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => parent.sync_all()?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error),
    }
    let child = directory(&path)?;
    let m = child.metadata()?;
    if m.uid() != owner || m.mode() & 0o077 != 0 || mount_id(&child)? != mount_id(parent)? {
        return Err(invalid(
            "The desktop Trash folder is not private and on the same mount",
        ));
    }
    Ok(child)
}
fn rename(from: &File, old: &str, to: &File, new: &str) -> io::Result<()> {
    let old = CString::new(old).map_err(|_| invalid("Invalid source name"))?;
    let new = CString::new(new).map_err(|_| invalid("Invalid Trash name"))?;
    let status = unsafe {
        nix::libc::renameat2(
            from.as_raw_fd(),
            old.as_ptr(),
            to.as_raw_fd(),
            new.as_ptr(),
            nix::libc::RENAME_NOREPLACE,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
fn encode(path: &Path) -> String {
    let mut out = String::new();
    for byte in path.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || b"/._~-".contains(byte) {
            out.push(*byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

pub(super) struct Trash {
    files: File,
    info: File,
    mount_root: Option<PathBuf>,
}
impl Trash {
    pub(super) fn destination(library: &Path, parent: &File, owner: u32) -> io::Result<Self> {
        let mount = mount_id(parent)?;
        if let Some(data) = std::env::var_os(HOME)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && !p.starts_with(library))
        {
            if let Ok(base) = open_absolute(&data) {
                let m = base.metadata()?;
                if m.uid() == owner && m.mode() & 0o022 == 0 && mount_id(&base)? == mount {
                    return Self::at(&base, "Trash", owner, None);
                }
            }
        }
        let mut top = library;
        while let Some(next) = top.parent() {
            if mount_id(&open_absolute(next)?)? != mount {
                break;
            }
            top = next;
        }
        let base = open_absolute(top)?;
        if mount_id(&base)? != mount {
            return Err(invalid("The installation mount changed"));
        }
        Self::at(
            &base,
            &format!(".Trash-{owner}"),
            owner,
            Some(top.to_owned()),
        )
    }
    pub(super) fn at(
        base: &File,
        name: &str,
        owner: u32,
        mount_root: Option<PathBuf>,
    ) -> io::Result<Self> {
        let home = private_child(base, name, owner)?;
        let files = private_child(&home, "files", owner)?;
        let info = private_child(&home, "info", owner)?;
        Ok(Self {
            files,
            info,
            mount_root,
        })
    }
    pub(super) fn move_owned(
        &self,
        parent: &File,
        installation: &File,
        leaf: &str,
        path: &Path,
        review: impl Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        if mount_id(parent)? != mount_id(&self.files)? {
            return Err(invalid("The desktop Trash is on a different mount"));
        }
        let original = installation.metadata()?;
        let same = |parent: &File, leaf: &str| {
            directory(&beneath(parent).join(leaf))
                .and_then(|dir| dir.metadata())
                .is_ok_and(|m| (m.dev(), m.ino()) == (original.dev(), original.ino()))
        };
        let absolute = fs::read_link(beneath(installation))?;
        if absolute != path || !same(parent, leaf) {
            return Err(invalid("The installation directory changed"));
        }
        let recorded = if let Some(top) = &self.mount_root {
            path.strip_prefix(top)
                .map_err(|_| invalid("The installation is not on the Trash mount"))?
        } else {
            path
        };
        let mut nonce = [0; 16];
        File::open("/dev/urandom")?.read_exact(&mut nonce)?;
        let name = format!("nexus-{leaf}-{:032x}", u128::from_be_bytes(nonce));
        let info_path = beneath(&self.info).join(format!("{name}.trashinfo"));
        let mut record = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&info_path)?;
        write!(
            record,
            "[Trash Info]\nPath={}\nDeletionDate={}\n",
            encode(recorded),
            chrono::Local::now().format("%Y-%m-%dT%H:%M:%S")
        )?;
        record.sync_all()?;
        self.info.sync_all()?;
        let info = record.metadata()?;
        let discard_info = || {
            if fs::symlink_metadata(&info_path)
                .is_ok_and(|m| (m.dev(), m.ino()) == (info.dev(), info.ino()))
            {
                let _ = fs::remove_file(&info_path);
                let _ = self.info.sync_all();
            }
        };
        if !same(parent, leaf) {
            discard_info();
            return Err(invalid("The installation directory changed"));
        }
        if let Err(error) = rename(parent, leaf, &self.files, &name) {
            discard_info();
            return Err(error);
        }
        // Never discard a moved directory. If validation discovers a race,
        // restore without overwriting, or keep it recoverable in Trash.
        if !same(&self.files, &name) || review().is_err() {
            if rename(&self.files, &name, parent, leaf).is_ok() {
                discard_info();
                let _ = parent.sync_all();
                let _ = self.files.sync_all();
                return Err(invalid(
                    "The installation changed and was restored without deleting any files",
                ));
            }
            return Err(invalid("The installation changed, and its original name is occupied. Check the desktop Trash; no files were erased."));
        }
        parent.sync_all().and_then(|_|self.files.sync_all())
            .map_err(|_|invalid("The game is in the desktop Trash, but the disk did not confirm the move. No files were erased."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn game_removal_trash_handoff_can_be_restored_and_recovers_a_failed_postcheck() {
        let root = tempfile::tempdir().unwrap();
        let base = directory(root.path()).unwrap();
        let owner = base.metadata().unwrap().uid();
        let trash = Trash::at(&base, "test-trash", owner, None).unwrap();
        let path = root.path().join("fixture");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("fixture.bin"), b"fixture bytes").unwrap();
        let folder = directory(&path).unwrap();
        assert!(trash
            .move_owned(&base, &folder, "fixture", &path, || Err(invalid(
                "forced stale review"
            )))
            .is_err());
        assert!(path.exists());
        assert_eq!(fs::read_dir(beneath(&trash.files)).unwrap().count(), 0);
        trash
            .move_owned(&base, &folder, "fixture", &path, || Ok(()))
            .unwrap();
        assert!(!path.exists());
        let label = fs::read_dir(beneath(&trash.info))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let text = fs::read_to_string(&label).unwrap();
        assert!(text.contains(&format!("Path={}\n", encode(&path))));
        let name = label.file_stem().unwrap().to_str().unwrap();
        rename(&trash.files, name, &base, "fixture").unwrap();
        assert_eq!(
            fs::read(path.join("fixture.bin")).unwrap(),
            b"fixture bytes"
        );
    }
}
