//! Latest bounded SDK diagnostic log per installed game, in the owned launcher profile.
use crate::core::{beneath, descend, invalid, profile_directory};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const LEAF: &str = "rust-game-diagnostics";
const LIMIT: u64 = 1024 * 1024;

fn log_name(game: &str) -> io::Result<PathBuf> {
    if !crate::game_shortcuts::valid_id(game) {
        return Err(invalid("Invalid diagnostics game"));
    }
    Ok(format!("{game}.log").into())
}
fn directory(profile: &File, create: bool) -> io::Result<(File, u32)> {
    let uid = fs::metadata("/proc/self")?.uid();
    if create {
        match fs::DirBuilder::new()
            .mode(0o700)
            .create(beneath(profile).join(LEAF))
        {
            Ok(()) => profile.sync_all()?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
    }
    let dir = descend(profile.try_clone()?, Path::new(LEAF), Some(uid))?;
    if dir.metadata()?.mode() & 0o077 != 0 {
        return Err(invalid("Game diagnostics directory is not private"));
    }
    Ok((dir, uid))
}
fn open(path: &Path, uid: u32) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
        .open(path)?;
    let info = file.metadata()?;
    if !info.is_file() || info.uid() != uid || info.nlink() != 1 || info.mode() & 0o077 != 0 {
        return Err(invalid("Unsafe game diagnostic log"));
    }
    Ok(file)
}

pub(crate) fn keep(profile: &File, game: &str, log: &Path) -> io::Result<()> {
    let name = log_name(game)?;
    let (out, uid) = directory(profile, true)?;
    let mut log = open(log, uid)?;
    let len = log.metadata()?.len();
    if len == 0 {
        return Ok(());
    }
    let start = len.saturating_sub(LIMIT);
    log.seek(SeekFrom::Start(start))?;
    let mut tmp = tempfile::NamedTempFile::new_in(beneath(&out))?;
    // Store a one-byte truncation marker separately from the reportable bytes.
    tmp.write_all(&[u8::from(start > 0)])?;
    if io::copy(&mut log.take(len - start), &mut tmp)? != len - start {
        return Err(invalid("The game log changed during retention"));
    }
    tmp.as_file().sync_all()?;
    tmp.persist(beneath(&out).join(name))
        .map_err(|err| err.error)?;
    out.sync_all()
}

pub(crate) fn read(profile: &Path, game: &str) -> io::Result<(String, bool)> {
    let uid = fs::metadata("/proc/self")?.uid();
    let profile = profile_directory(profile, uid)?;
    let (dir, uid) = directory(&profile, false)?;
    let mut file = open(&beneath(&dir).join(log_name(game)?), uid)?;
    if file.metadata()?.len() > LIMIT + 1 {
        return Err(invalid("Saved game diagnostics exceed the report limit"));
    }
    let mut header = [0];
    file.read_exact(&mut header)?;
    let truncated = match header[0] {
        0 => false,
        1 => true,
        _ => return Err(invalid("Invalid saved game diagnostics")),
    };
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(invalid("Saved game diagnostics exceed the report limit"));
    }
    let text = String::from_utf8_lossy(&bytes);
    Ok((
        if truncated {
            text.split_once('\n')
                .map_or("", |(_, tail)| tail)
                .to_owned()
        } else {
            text.into_owned()
        },
        truncated,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keeps_only_latest_owned_log_for_each_game_across_reopen() {
        let root = tempfile::Builder::new()
            .prefix("game-report-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let profile = root.path().join("service");
        fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let uid = fs::metadata("/proc/self").unwrap().uid();
        let dir = profile_directory(&profile, uid).unwrap();
        let mut src = tempfile::NamedTempFile::new_in(root.path()).unwrap();
        src.write_all(b"old alpha").unwrap();
        keep(&dir, "alpha", src.path()).unwrap();
        fs::write(src.path(), b"current beta").unwrap();
        keep(&dir, "beta", src.path()).unwrap();
        let mut tail = vec![b'a'; LIMIT as usize + 1];
        tail.extend_from_slice(b"\ncurrent alpha\n");
        fs::write(src.path(), tail).unwrap();
        keep(&dir, "alpha", src.path()).unwrap();
        drop(dir);
        assert_eq!(
            read(&profile, "alpha").unwrap(),
            ("current alpha\n".into(), true)
        );
        assert_eq!(
            read(&profile, "beta").unwrap(),
            ("current beta".into(), false)
        );
        assert!(read(&profile, "../alpha").is_err());
    }
}
