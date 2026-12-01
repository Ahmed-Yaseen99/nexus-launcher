use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};

fn fixture() -> (tempfile::TempDir, PathBuf, File) {
    let slot = tempfile::Builder::new()
        .prefix("offline-cache-fixture-")
        .tempdir_in(crate::core::profiles_root())
        .unwrap();
    let profile = slot.path().join("service");
    let uid = fs::metadata("/proc/self").unwrap().uid();
    let file = crate::core::ensure_profile_directory(&profile, uid).unwrap();
    file.try_lock().unwrap();
    (slot, profile, file)
}

#[test]
fn offline_cache_rotation_never_reuses_prior_licence_or_prefix_key() {
    let (_slot, profile, lease) = fixture();
    let cache = Cache::under_lease(&profile, &lease).unwrap();
    assert!(cache.attached("store-a").unwrap().is_none());
    cache.observe_designation("store-a", true).unwrap();
    cache.observe_designation("store-a", false).unwrap();
    assert!(
        !profile.join(ROOT).exists(),
        "The designation check must not introduce a cache"
    );

    let first = cache.prepare_online("Store-A").unwrap();
    let licence = first.licence_folder().join("synthetic-title.json");
    fs::write(&licence, b"inert lease placeholder").unwrap();
    let first_key = first.identity_key("Player A").unwrap();
    assert!(hex(&first_key, 32));
    assert_ne!(first_key, first.identity_key("Player B").unwrap());
    assert_eq!(first_key, first.identity_key(" player a ").unwrap());
    let rec = fs::read_to_string(profile.join(ROOT).join(RECORD)).unwrap();
    assert!(!rec.to_lowercase().contains("store-a") && !rec.contains("Player"));
    let recovered = Cache::under_lease(&profile, &lease)
        .unwrap()
        .attached(" store-a ")
        .unwrap()
        .unwrap();
    assert_eq!(recovered.licence_folder(), first.licence_folder());
    assert_eq!(recovered.identity_key("Player A").unwrap(), first_key);
    assert!(cache.attached("store-b").unwrap().is_none());
    cache.observe_designation("store-a", true).unwrap();
    assert_eq!(
        fs::read_to_string(profile.join(ROOT).join(RECORD)).unwrap(),
        rec
    );

    let save = profile.join("inert-save.txt");
    fs::write(&save, b"preserve offline fixture").unwrap();
    cache.observe_designation("store-a", false).unwrap();
    let inactive: Value =
        serde_json::from_slice(&fs::read(profile.join(ROOT).join(RECORD)).unwrap()).unwrap();
    assert_eq!(inactive, json!({"schema":1,"active":null}));
    assert!(cache.attached("store-a").unwrap().is_none());
    cache.observe_designation("store-a", true).unwrap();
    assert!(cache.attached("store-a").unwrap().is_none());
    let second = cache.prepare_online("store-a").unwrap();
    assert_ne!(first.licence_folder(), second.licence_folder());
    assert_ne!(first_key, second.identity_key("Player A").unwrap());
    assert!(!second
        .licence_folder()
        .join("synthetic-title.json")
        .exists());
    assert_eq!(
        fs::read(licence).unwrap(),
        b"inert lease placeholder",
        "Retirement does not delete unrelated or previous data"
    );
    assert_eq!(fs::read(save).unwrap(), b"preserve offline fixture");
    eprintln!("[offline-cache] designation-off-durably-inactive=true next-licence-folder-and-prefix-key-rotated=true unrelated-data-unchanged=true");
}

#[test]
fn offline_cache_abandons_the_previous_store_account_and_cannot_reactivate_it_by_reading() {
    let (_slot, profile, lease) = fixture();
    let cache = Cache::under_lease(&profile, &lease).unwrap();
    let prior = cache.prepare_online("first licence owner").unwrap();
    assert!(cache.attached("different licence owner").unwrap().is_none());
    cache
        .observe_designation("different licence owner", true)
        .unwrap();
    assert!(cache.attached("first licence owner").unwrap().is_none());
    assert!(cache.attached("different licence owner").unwrap().is_none());
    let second = cache.prepare_online("different licence owner").unwrap();
    let third = cache.prepare_online("first licence owner").unwrap();
    for previous in [&prior, &second] {
        assert_ne!(third.licence_folder(), previous.licence_folder());
        assert_ne!(
            third.identity_key("same player").unwrap(),
            previous.identity_key("same player").unwrap()
        );
    }
    assert!(cache.attached("different licence owner").unwrap().is_none());
}

#[test]
fn offline_cache_refuses_unowned_paths_and_records_without_writing_through_links() {
    let (_slot, profile, lease) = fixture();
    let cache = Cache::under_lease(&profile, &lease).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let sentinel = outside.path().join("sentinel.json");
    fs::write(&sentinel, b"preserve").unwrap();
    let root = profile.join(ROOT);
    symlink(outside.path(), &root).unwrap();
    assert!(cache.observe_designation("owner", false).is_err());
    assert!(cache.prepare_online("owner").is_err());
    assert_eq!(fs::read(&sentinel).unwrap(), b"preserve");
    fs::remove_file(&root).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let record = root.join(RECORD);
    symlink(&sentinel, &record).unwrap();
    assert!(cache.observe_designation("owner", false).is_err());
    assert!(cache.attached("owner").is_err());
    fs::remove_file(&record).unwrap();
    let owned = cache.prepare_online("owner").unwrap();
    fs::set_permissions(&record, fs::Permissions::from_mode(0o640)).unwrap();
    assert!(cache.attached("owner").is_err());
    assert!(cache.observe_designation("owner", false).is_err());
    fs::set_permissions(&record, fs::Permissions::from_mode(0o600)).unwrap();
    fs::remove_dir(owned.licence_folder()).unwrap();
    symlink(outside.path(), owned.licence_folder()).unwrap();
    assert!(cache.attached("owner").is_err());
    cache.observe_designation("owner", false).unwrap();
    assert!(cache.attached("owner").unwrap().is_none());
    assert_eq!(fs::read(sentinel).unwrap(), b"preserve");
}
