//! The native Store region is a profile preference, not a credential or ownership grant.
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use nix::fcntl::OFlag;
use serde_json::Value;
use crate::core::{beneath, invalid, profile_directory};
use crate::core_entitlements::market_code;

const FILE: &str = ".nexus-store-market-v1";

pub(crate) fn normalized(s: &str) -> Option<String> {
    let raw = s.trim();
    if raw.eq_ignore_ascii_case("neutral") { return Some("neutral".into()); }
    let code = raw.to_ascii_uppercase();
    market_code(&code).then_some(code)
}

fn local(dir: &File, owner: u32) -> io::Result<Option<String>> {
    let file = match OpenOptions::new().read(true).custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits()).open(beneath(dir).join(FILE)) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let info = file.metadata()?;
    if !info.is_file() || info.uid() != owner || info.mode() & 0o077 != 0 || info.nlink() != 1 || info.len() > 7 {
        return Err(invalid("Unsafe Store market preference"));
    }
    let mut raw = String::new(); file.take(8).read_to_string(&mut raw)?;
    if raw != "neutral" && !market_code(&raw) { return Err(invalid("Invalid saved Store market")); }
    Ok(Some(raw))
}

pub(crate) fn configured(dir: Option<&File>, owner: u32, settings: &Value) -> io::Result<String> {
    if let Some(market) = dir.map(|d| local(d, owner)).transpose()?.flatten() { return Ok(market); }
    Ok(settings["market"].as_str().filter(|s| market_code(s)).unwrap_or("neutral").into())
}

pub(crate) fn save(profile: &Path, expected: &str, new: &str) -> io::Result<()> {
    if normalized(new).as_deref() != Some(new) { return Err(invalid("Invalid Store market")); }
    let owner = std::fs::metadata("/proc/self")?.uid();
    let dir = profile_directory(profile, owner)?;
    dir.try_lock().map_err(|_| io::Error::new(io::ErrorKind::WouldBlock, "Profile is busy"))?;
    let state = crate::core::read_state(&dir, owner)?;
    let current = configured(Some(&dir), owner, &state["settings"])?;
    if current != expected { return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Store region changed")); }
    if current == new { return Ok(()); }
    let mut temp = tempfile::NamedTempFile::new_in(beneath(&dir))?;
    temp.write_all(new.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(beneath(&dir).join(FILE)).map_err(|error| error.error)?;
    dir.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use crate::core::{profiles_root, snapshot};

    #[test]
    fn scoped_override_does_not_rewrite_state_or_open_an_account() {
        let slot = tempfile::Builder::new().prefix("store-region-").tempdir_in(profiles_root()).unwrap();
        let profile = slot.path().join("service"); fs::create_dir(&profile).unwrap();
        let original = br#"{ "settings":{"market":"GB"}, "games":[], "untouched": true }"#;
        fs::write(profile.join("launcher-state.json"), original).unwrap();
        assert_eq!(snapshot(&profile).unwrap()["settings"]["market"], "GB");
        assert_eq!(normalized(" cz ").as_deref(), Some("CZ"));
        assert!(normalized("../../CZ").is_none());
        assert!(save(&profile, "GB", "CZ/name").is_err());
        assert!(!profile.join(FILE).exists());
        let held = profile_directory(&profile, fs::metadata("/proc/self").unwrap().uid()).unwrap();
        held.try_lock().unwrap(); assert_eq!(save(&profile,"GB","CZ").unwrap_err().kind(),io::ErrorKind::WouldBlock); drop(held);
        save(&profile, "GB", "CZ").unwrap();
        assert_eq!(save(&profile, "GB", "US").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(snapshot(&profile).unwrap()["settings"]["market"], "CZ");
        save(&profile, "CZ", "neutral").unwrap();
        assert_eq!(snapshot(&profile).unwrap()["settings"]["market"], "neutral");
        assert_eq!(fs::read(profile.join("launcher-state.json")).unwrap(), original);
        assert!(!profile.join("portable-sdk").exists() && !profile.join("Games").exists());
    }

    #[test]
    fn a_linked_preference_is_never_replaced() {
        let slot = tempfile::Builder::new().prefix("store-region-").tempdir_in(profiles_root()).unwrap();
        let profile = slot.path().join("service"); fs::create_dir(&profile).unwrap();
        let target = slot.path().join("untouched"); fs::write(&target, b"GB").unwrap();
        symlink(&target, profile.join(FILE)).unwrap();
        assert!(save(&profile, "GB", "US").is_err());
        assert!(profile.join(FILE).is_symlink()); assert_eq!(fs::read(&target).unwrap(), b"GB");
    }
}
