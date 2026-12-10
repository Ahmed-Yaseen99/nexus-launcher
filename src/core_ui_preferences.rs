//! Window and language preferences do not take or rewrite a game/profile lease.
use crate::core::{beneath, invalid, profile_directory};
use serde_json::{Map, Value};
use std::{fs::{self, File, OpenOptions}, io::{self, Read, Write}, os::unix::fs::{MetadataExt, OpenOptionsExt}, path::Path};

const RECORD: &str = ".nexus-ui-preferences-v1.json";
// Older AppImages reject unknown fields in the original record. Keep their
// record usable while committing the new interface controls together.
const INTERFACE_RECORD: &str = ".nexus-interface-preferences-v1.json";
const LOCK: &str = ".nexus-ui-preferences-v1.lock";
const LIMIT: u64 = 512;
pub(crate) const SCALE: &str = "interfaceScalePercent";
pub(crate) const SCALES: &[u16] = &[0, 100, 125, 150, 175, 200];
const KEYS: &[&str] = &["interfaceLanguage", "closeToTray", SCALE];

pub(crate) fn scale(percent: i64) -> Option<u16> {
    u16::try_from(percent).ok().filter(|value| SCALES.contains(value))
}

pub(super) fn contains(patch: &Map<String, Value>) -> bool {
    patch.keys().any(|key| KEYS.contains(&key.as_str()))
}

pub(crate) fn isolated(patch: &Value) -> bool {
    patch.as_object().is_some_and(|fields| !fields.is_empty() && fields.keys().all(|key| KEYS.contains(&key.as_str())))
}

fn validate(fields: &Map<String, Value>) -> bool {
    fields.iter().all(|(key, value)| match key.as_str() {
        "interfaceLanguage" => value.as_str().is_some_and(|lang| lang == "system" || crate::i18n::interface_languages().contains(&lang)),
        "closeToTray" => value.is_boolean(),
        SCALE => value.as_i64().and_then(scale).is_some(),
        _ => false,
    })
}

fn private(file: &File, owner: u32, limit: u64) -> io::Result<()> {
    let m = file.metadata()?;
    if m.is_file() && m.uid() == owner && m.mode() & 0o077 == 0 && m.nlink() == 1 && m.len() <= limit {
        Ok(())
    } else { Err(invalid("Unsafe UI preferences record")) }
}

fn load(dir: &File, owner: u32, record: &str) -> io::Result<Map<String, Value>> {
    let file = match OpenOptions::new().read(true).custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(beneath(dir).join(record)) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(e),
    };
    private(&file, owner, LIMIT)?;
    let mut raw = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > LIMIT { return Err(invalid("UI preferences exceed their limit")); }
    let fields = serde_json::from_slice::<Map<String, Value>>(&raw)?;
    if !validate(&fields) || (record == RECORD && fields.contains_key(SCALE))
        || (record == INTERFACE_RECORD && fields.contains_key("closeToTray")) {
        return Err(invalid("Invalid saved UI preferences"));
    }
    Ok(fields)
}

/// Roll forward from the old UI fields without mutating the old state record.
pub(crate) fn view(dir: Option<&File>, owner: u32) -> Map<String, Value> {
    let Some(dir) = dir else { return Map::new(); };
    let mut fields = load(dir, owner, RECORD).unwrap_or_default();
    fields.extend(load(dir, owner, INTERFACE_RECORD).unwrap_or_default());
    fields
}

pub(crate) fn startup_scale(profile: &Path) -> Option<String> {
    let owner = fs::metadata("/proc/self").ok()?.uid();
    let dir = profile_directory(profile, owner).ok()?;
    let percent = load(&dir, owner, INTERFACE_RECORD).ok()?.get(SCALE)?.as_i64().and_then(scale)?;
    (percent != 0).then(|| (f32::from(percent) / 100.0).to_string())
}

pub(super) fn save(profile: &Path, patch: &Map<String, Value>) -> io::Result<()> {
    if patch.is_empty() || !validate(patch) { return Err(invalid("Choose valid interface preferences")); }
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = profile_directory(profile, owner)?;
    let lock = OpenOptions::new().read(true).write(true).create(true).mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK).open(beneath(&dir).join(LOCK))?;
    private(&lock, owner, 0)?;
    lock.try_lock().map_err(|_| invalid("Interface preferences are being saved. Try again."))?;
    // Keep tray updates in the older record. Its read and write behavior is
    // independent of newer interface preferences, including version fallback.
    let interface = if patch.contains_key("interfaceLanguage") || patch.contains_key(SCALE) {
        load(&dir, owner, INTERFACE_RECORD)?
    } else { Map::new() };
    let (record, mut fields) = if patch.contains_key(SCALE) || !interface.is_empty() {
        if patch.contains_key("closeToTray") { return Err(invalid("Save tray preferences separately from interface settings")); }
        (INTERFACE_RECORD, interface)
    } else {
        (RECORD, load(&dir, owner, RECORD)?)
    };
    fields.extend(patch.clone());
    let mut temp = tempfile::NamedTempFile::new_in(beneath(&dir))?;
    temp.write_all(&serde_json::to_vec(&fields)?)?;
    temp.as_file().sync_all()?;
    temp.persist(beneath(&dir).join(record)).map_err(|error| error.error)?;
    dir.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::{DirBuilderExt, symlink};

    #[test]
    fn ui_settings_keep_working_while_the_game_or_installer_owns_the_profile() {
        let slot = tempfile::Builder::new().prefix("ui-prefs-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = slot.path().join("service");
        fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let original = br#"{"settings":{"interfaceLanguage":"en","closeToTray":false,"market":"CZ","parallelDownloads":4},"kept":true}"#;
        fs::write(profile.join("launcher-state.json"), original).unwrap();
        let owner = fs::metadata("/proc/self").unwrap().uid();
        let held = profile_directory(&profile, owner).unwrap();
        held.try_lock().unwrap();
        crate::core_settings::update(&profile, &json!({"interfaceLanguage":"de"})).unwrap();
        crate::core_settings::update(&profile, &json!({"closeToTray":true})).unwrap();
        let settings = crate::core::snapshot(&profile).unwrap()["settings"].clone();
        assert_eq!(settings["interfaceLanguage"], "de");
        assert_eq!(settings["closeToTray"], true);
        assert_eq!(settings["market"], "CZ");
        assert!(crate::core_settings::update(&profile, &json!({"parallelDownloads":2})).is_err());
        assert!(crate::core_settings::update(&profile, &json!({"closeToTray":false,"parallelDownloads":2})).is_err());
        assert_eq!(view(Some(&held), owner)["closeToTray"], true);
        assert_eq!(fs::read(profile.join("launcher-state.json")).unwrap(), original);
    }

    #[test]
    fn ui_settings_refuse_linked_record_and_unknown_fields() {
        let slot = tempfile::Builder::new().prefix("ui-linked-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = slot.path().join("service");
        fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let target = slot.path().join("untouched");
        fs::write(&target, b"untouched").unwrap();
        symlink(&target, profile.join(RECORD)).unwrap();
        assert!(crate::core_settings::update(&profile, &json!({"closeToTray":true})).is_err());
        assert!(crate::core_settings::update(&profile, &json!({"interfaceLanguage":"invalid/locale"})).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"untouched");
        assert!(profile.join(RECORD).is_symlink());
    }

    #[test]
    fn interface_scale_saves_atomically_with_language_and_keeps_old_record_readable() {
        let slot = tempfile::Builder::new().prefix("ui-scale-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = slot.path().join("service");
        fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        crate::core_settings::update(&profile, &json!({"interfaceLanguage":"en","closeToTray":true})).unwrap();
        let old = fs::read(profile.join(RECORD)).unwrap();
        assert_eq!(startup_scale(&profile), None);
        let held = File::open(&profile).unwrap();
        held.try_lock().unwrap();
        crate::core_settings::update(&profile, &json!({"interfaceLanguage":"de",(SCALE):150})).unwrap();
        let snapshot = crate::core::snapshot(&profile).unwrap();
        assert_eq!(snapshot["settings"][SCALE],150);
        assert_eq!(snapshot["settings"]["interfaceLanguage"],"de");
        assert_eq!(snapshot["settings"]["closeToTray"],true);
        assert_eq!(startup_scale(&profile).as_deref(),Some("1.5"));
        assert_eq!(fs::read(profile.join(RECORD)).unwrap(),old);
        let approved = fs::read(profile.join(INTERFACE_RECORD)).unwrap();
        for bad in [json!(-1),json!(101),json!(201),json!(150.0),json!("150")] {
            assert!(crate::core_settings::update(&profile, &json!({"interfaceLanguage":"en",(SCALE):bad})).is_err());
            assert_eq!(fs::read(profile.join(INTERFACE_RECORD)).unwrap(),approved);
        }
        crate::core_settings::update(&profile, &json!({(SCALE):0})).unwrap();
        assert_eq!(startup_scale(&profile),None);
        assert_eq!(crate::core::snapshot(&profile).unwrap()["settings"]["interfaceLanguage"],"de");
    }
}
