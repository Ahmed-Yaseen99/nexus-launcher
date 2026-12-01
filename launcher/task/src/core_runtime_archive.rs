//! Two-pass native extraction of a verified local runtime archive. The caller
//! owns the private stage and alone may publish the fully verified payload.
use crate::core::{beneath, directory, invalid};
use lzma_rust2::XzReader;
use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Write},
    os::unix::fs::{symlink, DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[path = "runtime_manifest_identity.rs"]
mod manifest;

const GIB: u64 = 1024 * 1024 * 1024;
const NOFOLLOW: i32 = nix::fcntl::OFlag::O_NOFOLLOW.bits() | nix::fcntl::OFlag::O_NONBLOCK.bits();
const MAX_PATH: usize = 4096;
const MAX_ENTRIES: usize = 200_000;
const MAX_META_BYTES: usize = 64 * 1024 * 1024;
const MAX_EXTENSION: u64 = 2 * 1024 * 1024;
const BLOCK: usize = 512;

struct Policy<'a> {
    cancel: &'a AtomicBool,
    deadline: Instant,
}
impl Policy<'_> {
    fn check(&self) -> io::Result<()> {
        if self.cancel.load(Ordering::Acquire) {
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Runtime archive operation cancelled. No active runtime was changed.",
            ))
        } else if Instant::now() >= self.deadline {
            Err(invalid("Runtime archive verification timed out"))
        } else {
            Ok(())
        }
    }
}

// Read::read_exact and several decoders retry Interrupted. Signal cancellation
// through a nonretryable read error, restoring Interrupted when leaving the worker.
struct Guard<'a, R> {
    input: R,
    policy: &'a Policy<'a>,
    remaining: u64,
}
impl<R: Read> Read for Guard<'_, R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.policy.check().map_err(io::Error::other)?;
        let limit =
            (output.len().min(128 * 1024) as u64).min(self.remaining.saturating_add(1)) as usize;
        let n = self.input.read(&mut output[..limit])?;
        self.remaining = self
            .remaining
            .checked_sub(n as u64)
            .ok_or_else(|| invalid("Runtime archive stream exceeds its limit"))?;
        Ok(n)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Kind {
    File,
    Directory,
    Symbolic(String),
    Hard(String),
}
#[derive(Debug, PartialEq, Eq)]
struct Entry {
    path: String,
    mode: u32,
    size: u64,
    kind: Kind,
}

fn safe_text(bytes: &[u8]) -> io::Result<&str> {
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("Archive path must be UTF-8"))?;
    if text.is_empty()
        || text.len() > MAX_PATH
        || text.bytes().any(|b| b < 32 || b == 127 || b == b'\\')
    {
        return Err(invalid("Unsafe archive path or link target"));
    }
    Ok(text)
}
fn name(bytes: &[u8], top: &str) -> io::Result<String> {
    let text = safe_text(bytes)?.trim_end_matches('/');
    let mut parts = text.split('/');
    if parts.next() != Some(top)
        || parts.clone().count() >= 64
        || parts.any(|p| matches!(p, "" | "." | ".."))
    {
        return Err(invalid("Archive leaves selected runtime root"));
    }
    Ok(text.to_owned())
}

// GNU and PAX extensions are read explicitly: a general tar iterator may
// allocate for an untrusted metadata size before exposing the next member.
#[derive(Default)]
struct Extensions {
    path: Option<Vec<u8>>,
    linkpath: Option<Vec<u8>>,
    size: Option<u64>,
}
fn pax(mut data: &[u8], extensions: &mut Extensions) -> io::Result<()> {
    let bad = || invalid("Malformed PAX archive metadata");
    while !data.is_empty() {
        let space = data
            .iter()
            .take(12)
            .position(|&ch| ch == b' ')
            .ok_or_else(bad)?;
        let length = std::str::from_utf8(&data[..space])
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or_else(bad)?;
        if length > data.len() || length <= space + 2 || data[length - 1] != b'\n' {
            return Err(bad());
        }
        let record = &data[space + 1..length - 1];
        let equals = record
            .iter()
            .position(|&ch| ch == b'=')
            .filter(|&i| i > 0)
            .ok_or_else(bad)?;
        let (key, value) = (&record[..equals], &record[equals + 1..]);
        match key {
            b"path" | b"linkpath" => {
                let slot = if key == b"path" {
                    &mut extensions.path
                } else {
                    &mut extensions.linkpath
                };
                if !value.is_empty() {
                    safe_text(value)?;
                }
                *slot = Some(value.to_vec());
            }
            b"size" => {
                if value.is_empty() {
                    return Err(bad());
                }
                extensions.size = Some(
                    std::str::from_utf8(value)
                        .ok()
                        .and_then(|s| s.parse::<u64>().ok())
                        .ok_or_else(bad)?,
                );
            }
            b"SCHILY.realsize" => return Err(invalid("Sparse runtime archives are unsupported")),
            other if other.starts_with(b"GNU.sparse") => {
                return Err(invalid("Sparse runtime archives are unsupported"))
            }
            _ => (), // Non-materialized attributes (timestamps, owner, xattrs).
        }
        data = &data[length..];
    }
    Ok(())
}

struct Tar<R> {
    input: R,
    global: Extensions,
    meta_bytes: usize,
    buffer: Vec<u8>,
}
impl<R: Read> Tar<R> {
    fn new(input: R) -> Self {
        Self {
            input,
            global: Extensions::default(),
            meta_bytes: 0,
            buffer: vec![0; 128 * 1024],
        }
    }
    fn transfer(&mut self, mut size: u64, out: &mut impl Write) -> io::Result<()> {
        while size > 0 {
            let n = (size.min(self.buffer.len() as u64)) as usize;
            self.input.read_exact(&mut self.buffer[..n])?;
            out.write_all(&self.buffer[..n])?;
            size -= n as u64;
        }
        Ok(())
    }
    fn padding(&mut self, size: u64) -> io::Result<()> {
        let n = (BLOCK - (size % BLOCK as u64) as usize) % BLOCK;
        self.input.read_exact(&mut self.buffer[..n])
    }
    fn next(&mut self, top: &str) -> io::Result<Option<Entry>> {
        let (mut gnu_path, mut gnu_link, mut local) = (None, None, None::<Extensions>);
        loop {
            let mut raw = [0u8; BLOCK];
            self.input.read_exact(&mut raw)?;
            if raw.iter().all(|&b| b == 0) {
                if gnu_path.is_some() || gnu_link.is_some() || local.is_some() {
                    return Err(invalid("Archive metadata lacks its member"));
                }
                self.input.read_exact(&mut raw)?;
                if raw.iter().any(|&b| b != 0) {
                    return Err(invalid("Invalid tar end marker"));
                }
                // Check XZ checksums/footer and reject hidden trailing tar entries.
                loop {
                    let n = self.input.read(&mut self.buffer)?;
                    if n == 0 {
                        break;
                    }
                    if self.buffer[..n].iter().any(|&b| b != 0) {
                        return Err(invalid("Unexpected archive data after tar end"));
                    }
                }
                return Ok(None);
            }
            let header = tar::Header::from_byte_slice(&raw);
            let checksum = raw[..148]
                .iter()
                .chain(&raw[156..])
                .map(|&b| u32::from(b))
                .sum::<u32>()
                + 8 * 32;
            if checksum != header.cksum()? {
                return Err(invalid("Runtime tar checksum mismatch"));
            }
            let entry_type = header.entry_type();
            let size = header.entry_size()?;
            if entry_type.is_gnu_longname()
                || entry_type.is_gnu_longlink()
                || entry_type.is_pax_local_extensions()
                || entry_type.is_pax_global_extensions()
            {
                if size > MAX_EXTENSION {
                    return Err(invalid("Runtime tar metadata entry exceeds its limit"));
                }
                self.meta_bytes += size as usize + BLOCK;
                if self.meta_bytes > MAX_META_BYTES {
                    return Err(invalid("Runtime tar metadata exceeds its limit"));
                }
                let mut bytes = vec![0; size as usize];
                self.input.read_exact(&mut bytes)?;
                self.padding(size)?;
                if entry_type.is_gnu_longname() || entry_type.is_gnu_longlink() {
                    let target = if entry_type.is_gnu_longname() {
                        &mut gnu_path
                    } else {
                        &mut gnu_link
                    };
                    if target.is_some() {
                        return Err(invalid("Duplicate GNU archive metadata"));
                    }
                    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                    if bytes[end..].iter().any(|&b| b != 0) {
                        return Err(invalid("Malformed GNU archive metadata"));
                    }
                    bytes.truncate(end);
                    safe_text(&bytes)?;
                    *target = Some(bytes);
                } else if entry_type.is_pax_global_extensions() {
                    pax(&bytes, &mut self.global)?;
                } else {
                    if local.is_some() {
                        return Err(invalid("Duplicate PAX archive metadata"));
                    }
                    let mut value = Extensions::default();
                    pax(&bytes, &mut value)?;
                    local = Some(value);
                }
                continue;
            }
            let local = local.unwrap_or_default();
            let path = header.path_bytes();
            let selected_path = local
                .path
                .as_deref()
                .or(self.global.path.as_deref())
                .filter(|p| !p.is_empty())
                .or(gnu_path.as_deref())
                .unwrap_or(&path);
            let path = name(selected_path, top)?;
            let size = local.size.or(self.global.size).unwrap_or(size);
            let kind = if entry_type.is_file() {
                Kind::File
            } else if entry_type.is_dir() {
                Kind::Directory
            } else if entry_type.is_symlink() || entry_type.is_hard_link() {
                let header_link = header.link_name_bytes();
                let link = local
                    .linkpath
                    .as_deref()
                    .or(self.global.linkpath.as_deref())
                    .filter(|p| !p.is_empty())
                    .or(gnu_link.as_deref())
                    .or(header_link.as_deref())
                    .unwrap_or_default();
                if entry_type.is_symlink() {
                    Kind::Symbolic(safe_text(link)?.to_owned())
                } else {
                    Kind::Hard(name(link, top)?)
                }
            } else {
                return Err(invalid("Unsupported runtime archive entry type"));
            };
            if size > 8 * GIB || (kind != Kind::File && size != 0) {
                return Err(invalid("Invalid runtime archive entry size"));
            }
            self.meta_bytes += path.len()
                + match &kind {
                    Kind::Hard(link) | Kind::Symbolic(link) => link.len(),
                    _ => 0,
                };
            if self.meta_bytes > MAX_META_BYTES {
                return Err(invalid("Runtime tar metadata exceeds its limit"));
            }
            return Ok(Some(Entry {
                path,
                mode: header.mode()? & 0o777,
                size,
                kind,
            }));
        }
    }
}

fn stream<'a>(
    archive: &File,
    policy: &'a Policy<'a>,
    maximum: u64,
    compressed: u64,
) -> io::Result<Tar<impl Read + 'a>> {
    // Reopen this exact fd so both streaming passes start independently at zero.
    let file = File::open(beneath(archive))?;
    let input = Guard {
        input: BufReader::with_capacity(128 * 1024, file),
        policy,
        remaining: compressed,
    };
    let input = XzReader::new_mem_limit(input, true, 256 * 1024);
    Ok(Tar::new(Guard {
        input,
        policy,
        remaining: maximum,
    }))
}

struct Tree<'a> {
    entries: &'a [Entry],
    index: BTreeMap<&'a str, usize>,
    top: &'a str,
    template: String,
}
impl<'a> Tree<'a> {
    fn get(&self, path: &str) -> Option<&'a Entry> {
        self.index.get(path).map(|&i| &self.entries[i])
    }
    fn has_children(&self, path: &str) -> bool {
        let prefix = format!("{path}/");
        self.index
            .range(prefix.as_str()..)
            .next()
            .is_some_and(|(key, _)| key.starts_with(&prefix))
    }
    fn is_directory(&self, path: &str) -> bool {
        self.get(path).map_or_else(
            || self.has_children(path),
            |entry| entry.kind == Kind::Directory,
        )
    }
    fn hard_target(&self, mut target: &'a str) -> io::Result<&'a Entry> {
        for _ in 0..128 {
            match self.get(target) {
                Some(Entry {
                    kind: Kind::Hard(next),
                    ..
                }) => target = next,
                Some(
                    entry @ Entry {
                        kind: Kind::File, ..
                    },
                ) => return Ok(entry),
                _ => return Err(invalid("Hardlink must resolve to an archived regular file")),
            }
        }
        Err(invalid("Cyclic or too deep archive hardlink"))
    }
    fn symlink(&self, link: &str, target: &str) -> io::Result<()> {
        if link == self.template && target == "/" {
            return Ok(());
        }
        let parent = link.rsplit_once('/').unwrap().0;
        // Reject escape in both the literal lexical spelling and the actual
        // chain. Check each component BEFORE processing subsequent '..'.
        let mut depth = parent.split('/').count();
        if target.starts_with('/') {
            return Err(invalid("Archive symlink escapes runtime"));
        }
        for part in target.split('/') {
            match part {
                "" | "." => (),
                ".." if depth > 1 => depth -= 1,
                ".." => return Err(invalid("Archive symlink escapes runtime")),
                _ => depth += 1,
            }
        }
        if depth <= 1 {
            return Err(invalid("Archive symlink points to the runtime root"));
        }
        let mut path = parent.to_owned();
        let mut pending: VecDeque<&str> = target.split('/').collect();
        let mut followed = 1;
        while let Some(part) = pending.pop_front() {
            if !self.is_directory(&path) {
                return Err(invalid("Archive symlink traverses a non-directory"));
            }
            if part == ".." {
                if path == self.top {
                    return Err(invalid("Archive symlink escapes runtime"));
                }
                path.truncate(path.rfind('/').unwrap());
            } else if !matches!(part, "" | ".") {
                let parent_len = path.len();
                path.push('/');
                path.push_str(part);
                if path.len() > MAX_PATH {
                    return Err(invalid("Expanded archive symlink exceeds path limit"));
                }
                if let Some(Entry {
                    kind: Kind::Symbolic(next),
                    ..
                }) = self.get(&path)
                {
                    if next.starts_with('/') {
                        return Err(invalid("Archive symlink follows external template mapping"));
                    }
                    if followed >= 40 {
                        return Err(invalid("Cyclic or too deep archive symlink"));
                    }
                    followed += 1;
                    path.truncate(parent_len);
                    for component in next.rsplit('/') {
                        pending.push_front(component);
                    }
                } else if self.get(&path).is_none() && !self.has_children(&path) {
                    return Err(invalid("Dangling archive symlink"));
                }
            }
        }
        if path == self.top {
            return Err(invalid("Archive symlink points to the runtime root"));
        }
        Ok(())
    }
    fn verify(&self, expanded: u64, maximum: u64, policy: &Policy<'_>) -> io::Result<()> {
        if !matches!(
            self.get(self.top),
            Some(Entry {
                kind: Kind::Directory,
                ..
            })
        ) {
            return Err(invalid("Missing runtime root directory"));
        }
        let mut total = expanded;
        for entry in self.entries {
            policy.check()?;
            for (pos, _) in entry.path.match_indices('/') {
                if self
                    .get(&entry.path[..pos])
                    .is_some_and(|parent| parent.kind != Kind::Directory)
                {
                    return Err(invalid("Archive writes through a link or non-directory"));
                }
            }
            match &entry.kind {
                Kind::Hard(target) => {
                    total = total
                        .checked_add(self.hard_target(target)?.size)
                        .filter(|&sum| sum <= maximum)
                        .ok_or_else(|| invalid("Expanded hardlink copies exceed limit"))?;
                }
                Kind::Symbolic(target) => self.symlink(&entry.path, target)?,
                _ => (),
            }
        }
        Ok(())
    }
}

fn parent(stage: &File, path: &str, owner: u32, create: bool) -> io::Result<(File, PathBuf)> {
    let mut dir = stage.try_clone()?;
    let mut remaining = path.split('/').peekable();
    while let Some(component) = remaining.next() {
        let path = beneath(&dir).join(component);
        if remaining.peek().is_none() {
            return Ok((dir, path));
        }
        dir = open_dir(&path, owner, create)?;
    }
    Err(invalid("Empty archive entry destination"))
}
fn open_dir(path: &Path, owner: u32, create: bool) -> io::Result<File> {
    if create {
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
    }
    let dir = directory(path)?;
    let m = dir.metadata()?;
    if m.uid() != owner || m.mode() & 0o022 != 0 {
        return Err(invalid("Unsafe runtime archive staging parent"));
    }
    Ok(dir)
}
fn output(path: &Path, mode: u32) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(NOFOLLOW)
        .mode(mode)
        .open(path)
}
fn stamp(m: &fs::Metadata) -> (u64, u64, u64, i64, i64, i64, i64, u32) {
    (
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
        m.mode(),
    )
}

pub(crate) fn materialize(
    archive: &File,
    stage: &File,
    top: &str,
    maximum: u64,
    cancel: &AtomicBool,
) -> io::Result<PathBuf> {
    let policy = Policy {
        cancel,
        deadline: Instant::now() + Duration::from_secs(600),
    };
    policy.check()?;
    let result = extract(archive, stage, top, maximum, &policy);
    policy.check()?;
    result
}

fn extract(
    archive: &File,
    stage: &File,
    top: &str,
    maximum: u64,
    policy: &Policy<'_>,
) -> io::Result<PathBuf> {
    if top.is_empty()
        || top.len() > 200
        || top.contains("..")
        || !top
            .bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_alphanumeric() || i > 0 && matches!(b, b'.' | b'_' | b'-'))
        || !(1..=32 * GIB).contains(&maximum)
    {
        return Err(invalid("Invalid runtime archive limits or root"));
    }
    let owner = fs::metadata("/proc/self")?.uid();
    let input = archive.metadata()?;
    let dir = stage.metadata()?;
    if !input.is_file()
        || input.uid() != owner
        || input.nlink() != 1
        || input.mode() & 0o022 != 0
        || !(1..=8 * GIB).contains(&input.len())
        || !dir.is_dir()
        || dir.uid() != owner
        || dir.mode() & 0o077 != 0
        || fs::read_dir(beneath(stage))?.next().is_some()
    {
        return Err(invalid(
            "Owned empty private runtime archive staging is required",
        ));
    }
    let path = fs::read_link(beneath(stage))?;
    let verify_stage = || -> io::Result<()> {
        let current = fs::symlink_metadata(&path)?;
        if !path.is_absolute()
            || path.canonicalize()? != path
            || !current.is_dir()
            || (dir.dev(), dir.ino()) != (current.dev(), current.ino())
            || current.uid() != owner
            || current.mode() & 0o077 != 0
        {
            return Err(invalid("Runtime staging directory changed"));
        }
        if stamp(&input) != stamp(&archive.metadata()?) {
            return Err(invalid("Runtime archive input changed"));
        }
        Ok(())
    };
    verify_stage()?;
    let mut entries = Vec::new();
    let mut total = 0u64;
    {
        let mut tar = stream(archive, policy, maximum, input.len())?;
        while let Some(entry) = tar.next(top)? {
            if entries.len() >= MAX_ENTRIES {
                return Err(invalid("Too many runtime archive entries"));
            }
            total = total
                .checked_add(entry.size)
                .filter(|&sum| sum <= maximum)
                .ok_or_else(|| invalid("Expanded runtime exceeds limit"))?;
            tar.transfer(entry.size, &mut io::sink())?;
            tar.padding(entry.size)?;
            entries.push(entry);
        }
    }
    let mut index = BTreeMap::new();
    for (i, entry) in entries.iter().enumerate() {
        if index.insert(entry.path.as_str(), i).is_some() {
            return Err(invalid("Duplicate runtime archive entry"));
        }
    }
    let tree = Tree {
        entries: &entries,
        index,
        top,
        template: format!("{top}/files/share/default_pfx/dosdevices/z:"),
    };
    tree.verify(total, maximum, policy)?;
    verify_stage()?;
    // Capture the root with one exclusive mkdir after validation. Do not adopt
    // an already-existing root even if it appeared after the initial check.
    fs::DirBuilder::new()
        .mode(0o700)
        .create(beneath(stage).join(top))?;
    let mut tar = stream(archive, policy, maximum, input.len())?;
    for entry in &entries {
        if tar.next(top)?.as_ref() != Some(entry) {
            return Err(invalid(
                "Runtime archive inventory changed during extraction",
            ));
        }
        match entry.kind {
            Kind::Directory | Kind::File => {
                let (_parent, path) = parent(stage, &entry.path, owner, true)?;
                if entry.kind == Kind::Directory {
                    open_dir(&path, owner, true)?;
                } else {
                    tar.transfer(entry.size, &mut output(&path, entry.mode)?)?;
                }
            }
            _ => (),
        }
        tar.padding(entry.size)?;
    }
    if tar.next(top)?.is_some() {
        return Err(invalid("Runtime archive gained entries during extraction"));
    }
    for entry in &entries {
        policy.check()?;
        match &entry.kind {
            Kind::Hard(target) => {
                let source = tree.hard_target(target)?;
                let (_source_parent, source_path) = parent(stage, &source.path, owner, false)?;
                let file = OpenOptions::new()
                    .read(true)
                    .custom_flags(NOFOLLOW)
                    .open(source_path)?;
                let info = file.metadata()?;
                if !info.is_file()
                    || info.uid() != owner
                    || info.nlink() != 1
                    || info.len() != source.size
                {
                    return Err(invalid("Runtime archive hardlink source changed"));
                }
                let (_parent, path) = parent(stage, &entry.path, owner, true)?;
                let mut input = Guard {
                    input: file,
                    remaining: source.size,
                    policy,
                };
                if io::copy(&mut input, &mut output(&path, entry.mode)?)? != source.size {
                    return Err(invalid("Runtime archive hardlink source changed"));
                }
            }
            Kind::Symbolic(target) => {
                let (_parent, path) = parent(stage, &entry.path, owner, true)?;
                symlink(target, path)?;
            }
            _ => (),
        }
    }
    // Verify the producer's original buildId contract before permissions are
    // applied. No symlink is followed, including the x64 template Z: mapping.
    let root = open_dir(&beneath(stage).join(top), owner, false)?;
    manifest::verify(&root, owner)?;
    let mut directories: Vec<_> = entries
        .iter()
        .filter(|entry| entry.kind == Kind::Directory)
        .collect();
    directories.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.path.len()));
    for entry in directories {
        policy.check()?;
        let (_parent, path) = parent(stage, &entry.path, owner, false)?;
        open_dir(&path, owner, false)?.set_permissions(fs::Permissions::from_mode(entry.mode))?;
    }
    verify_stage()?;
    Ok(path.join(top))
}

#[cfg(test)]
#[path = "core_runtime_archive_tests.rs"]
mod tests;
