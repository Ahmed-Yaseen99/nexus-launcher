//! The download limit has its own record so an owned transfer can keep its
//! installation lease while the main Core changes this one preference.
use crate::core::{beneath, invalid, profile_directory, read_state};
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

const FILE: &str = ".nexus-download-limit-v1";
const RECORD_LIMIT: u64 = 32;
pub(crate) const KEY: &str = "downloadLimitMiB";

pub(crate) fn parse(value: &Value) -> io::Result<f64> {
    value.as_f64().filter(|limit| crate::domain::util::download_limit_valid(*limit))
        .ok_or_else(|| invalid("Download speed limit must be 0 (unlimited) or between 0.001 and 1024 MiB/s."))
}

pub(crate) fn kib(value: f64) -> u32 { (value * 1024.0).floor() as u32 }

pub(crate) fn configured(dir: Option<&File>, owner: u32, settings: &Value) -> io::Result<f64> {
    if let Some(dir) = dir {
        match OpenOptions::new().read(true).custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(beneath(dir).join(FILE)) {
            Ok(file) => {
                let info = file.metadata()?;
                if !info.is_file() || info.uid() != owner || info.mode() & 0o077 != 0
                    || info.nlink() != 1 || info.len() > RECORD_LIMIT {
                    return Err(invalid("Unsafe download speed limit record"));
                }
                let mut buf = Vec::new();
                file.take(RECORD_LIMIT + 1).read_to_end(&mut buf)?;
                if buf.len() as u64 > RECORD_LIMIT { return Err(invalid("Invalid download speed limit record")); }
                return parse(&serde_json::from_slice(&buf).map_err(|_| invalid("Invalid download speed limit record"))?);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
    }
    settings.get(KEY).map(parse).transpose().map(|limit| limit.unwrap_or(0.0))
}

pub(crate) fn current(profile: &Path) -> io::Result<u32> {
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = profile_directory(profile, owner)?;
    Ok(kib(configured(Some(&dir), owner, &read_state(&dir, owner)?["settings"])?))
}

pub(crate) fn save(profile: &Path, value: &Value, supported: bool) -> io::Result<f64> {
    let limit = parse(value)?;
    if limit > 0.0 && !supported { return Err(invalid("A verified download backend is required to use a speed limit.")); }
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = profile_directory(profile, owner)?;
    let mut temp = tempfile::NamedTempFile::new_in(beneath(&dir))?;
    temp.write_all(value.to_string().as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(beneath(&dir).join(FILE)).map_err(|error| error.error)?;
    dir.sync_all()?;
    Ok(limit)
}
