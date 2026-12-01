//! Full read-only fingerprint of an owned, completed SDK stage. This is not
//! a Store signature, nor permission to replace any installed files.
use crate::core::{beneath, descend, invalid};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

const MAX_ENTRIES: usize = 200_000;
const MAX_DEPTH: usize = 40;
const MAX_PATH_BYTES: usize = 1024;
const MAX_PAYLOAD_BYTES: u64 = 4 * 1024_u64.pow(4);

#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    identity: (u64, u64),
    length: u64,
    mode: u32,
    modified: (i64, i64),
    changed: (i64, i64),
}
impl Stamp {
    fn from(m: &Metadata) -> Self {
        Self {
            identity: (m.dev(), m.ino()),
            length: m.len(),
            mode: m.mode(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        }
    }
}
struct Entry {
    stamp: Stamp,
    content: Option<[u8; 32]>,
}
struct Scan {
    owner: u32,
    device: u64,
    entries: BTreeMap<String, Entry>,
    bytes: u64,
    files: u64,
    buffer: Vec<u8>,
}
impl Scan {
    fn check(&self, m: &Metadata) -> io::Result<()> {
        if m.dev() != self.device
            || m.uid() != self.owner
            || m.mode() & 0o022 != 0
            || !(m.is_dir() || (m.is_file() && m.nlink() == 1))
        {
            return Err(invalid(
                "Update payload contains a link, special file, or unowned entry",
            ));
        }
        Ok(())
    }
    fn walk(&mut self, dir: &File, prefix: &str, depth: usize) -> io::Result<()> {
        if depth > MAX_DEPTH {
            return Err(invalid("Update payload is nested too deeply"));
        }
        let start = dir.metadata()?;
        self.check(&start)?;
        for item in fs::read_dir(beneath(dir))? {
            if self.entries.len() >= MAX_ENTRIES {
                return Err(invalid("Update payload contains too many entries"));
            }
            let item = item?;
            let leaf = item.file_name();
            let name = leaf
                .to_str()
                .filter(|name| {
                    !name.is_empty()
                        && !name.ends_with(['.', ' '])
                        && !name.chars().any(|c| {
                            c.is_control()
                                || matches!(c, '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
                        })
                })
                .ok_or_else(|| invalid("Invalid relative path in update payload"))?;
            let path = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            if path.len() > MAX_PATH_BYTES {
                return Err(invalid("Update payload path is too long"));
            }
            let path_on_fd = beneath(dir).join(&leaf);
            let m = fs::symlink_metadata(&path_on_fd)?;
            self.check(&m)?;
            let stamp = Stamp::from(&m);
            if m.is_dir() {
                let child = descend(dir.try_clone()?, Path::new(&leaf), Some(self.owner))?;
                if Stamp::from(&child.metadata()?) != stamp {
                    return Err(invalid("Update directory changed during verification"));
                }
                self.entries.insert(
                    path.clone(),
                    Entry {
                        stamp,
                        content: None,
                    },
                );
                self.walk(&child, &path, depth + 1)?;
            } else {
                // No FIFO/symlink opens even if the name is exchanged after lstat.
                let mut file = OpenOptions::new()
                    .read(true)
                    .custom_flags(
                        (nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits(),
                    )
                    .open(path_on_fd)?;
                let opened = file.metadata()?;
                self.check(&opened)?;
                if Stamp::from(&opened) != stamp {
                    return Err(invalid("Update file changed before verification"));
                }
                self.bytes = self
                    .bytes
                    .checked_add(m.len())
                    .filter(|n| *n <= MAX_PAYLOAD_BYTES)
                    .ok_or_else(|| invalid("Update payload exceeds the size limit"))?;
                let mut hash = Sha256::new();
                let mut remaining = m.len();
                while remaining > 0 {
                    let n = self
                        .buffer
                        .len()
                        .min(remaining.min(usize::MAX as u64) as usize);
                    file.read_exact(&mut self.buffer[..n])?;
                    hash.update(&self.buffer[..n]);
                    remaining -= n as u64;
                }
                if Stamp::from(&file.metadata()?) != stamp {
                    return Err(invalid("Update file changed during verification"));
                }
                self.files += 1;
                self.entries.insert(
                    path,
                    Entry {
                        stamp,
                        content: Some(hash.finalize().into()),
                    },
                );
            }
        }
        if Stamp::from(&dir.metadata()?) != Stamp::from(&start) {
            return Err(invalid("Update directory changed during verification"));
        }
        Ok(())
    }
}

pub(super) fn capture(root: &File, owner: u32) -> io::Result<Value> {
    let start = root.metadata()?;
    let mut scan = Scan {
        owner,
        device: start.dev(),
        entries: BTreeMap::new(),
        bytes: 0,
        files: 0,
        buffer: vec![0; 1024 * 1024],
    };
    scan.walk(root, "", 0)?;
    // Revisit metadata without following any path component. A late change in
    // a file read earlier must not silently become part of a different tree.
    for (path, entry) in &scan.entries {
        let path = Path::new(path);
        let parent = descend(
            root.try_clone()?,
            path.parent().unwrap_or(Path::new("")),
            Some(owner),
        )?;
        let m = fs::symlink_metadata(beneath(&parent).join(path.file_name().unwrap()))?;
        scan.check(&m)?;
        if Stamp::from(&m) != entry.stamp {
            return Err(invalid("Update payload changed during verification"));
        }
    }
    if Stamp::from(&root.metadata()?) != Stamp::from(&start) {
        return Err(invalid("Update payload root changed during verification"));
    }
    let mut hash = Sha256::new();
    hash.update(b"nexus staged update payload v1\0");
    for (path, entry) in &scan.entries {
        hash.update((path.len() as u64).to_be_bytes());
        hash.update(path.as_bytes());
        hash.update([u8::from(entry.content.is_some())]);
        if let Some(content) = entry.content {
            hash.update(entry.stamp.length.to_be_bytes());
            hash.update(content);
        }
        hash.update((entry.stamp.mode & 0o777).to_be_bytes());
    }
    Ok(
        json!({"algorithm":"sha256-tree-v1","sha256":format!("{:x}",hash.finalize()),"entries":scan.entries.len(),"files":scan.files,"bytes":scan.bytes}),
    )
}
