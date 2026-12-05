use super::*;
use serde_json::json;

fn owner(name: &str) -> Value {
    json!({"stored":true,"running":false,"username":name})
}

#[test]
fn offline_lifecycle_reconnect_waits_for_idle_and_current_store_then_checks_once() {
    let mut reconnect = Reconnect::default();
    let account = owner("inert store");
    assert_eq!(reconnect.take(true, &account), None);
    reconnect.observe(true);
    assert_eq!(reconnect.take(true, &json!({"stored":false})), None);
    assert_eq!(reconnect.take(false, &account), None);
    assert_eq!(reconnect.take(true, &account), Some("inert store"));
    for _ in 0..10 {
        reconnect.observe(true);
        assert_eq!(reconnect.take(true, &account), None);
    }
    reconnect.observe(false);
    assert_eq!(reconnect.take(true, &account), None);
    reconnect.observe(true);
    assert_eq!(reconnect.take(false, &account), None);
    reconnect.observe(false);
    assert_eq!(reconnect.take(true, &account), None);
    reconnect.observe(true);
    assert_eq!(
        reconnect.take(true, &owner("different store")),
        Some("different store")
    );
    assert_eq!(reconnect.take(true, &account), None);
}

#[test]
fn offline_lifecycle_account_changes_ignore_unknown_and_retire_the_previous_owner() {
    let slot = tempfile::Builder::new()
        .prefix("offline-lifecycle-")
        .tempdir_in(crate::core::profiles_root())
        .unwrap();
    let profile = slot.path().join("service");
    let uid = fs::metadata("/proc/self").unwrap().uid();
    fn seed(profile: &Path, uid: u32, store: &str) -> std::path::PathBuf {
        let lease = crate::core::ensure_profile_directory(profile, uid).unwrap();
        lease.try_lock().unwrap();
        Cache::under_lease(profile, &lease)
            .unwrap()
            .prepare_online(store)
            .unwrap()
            .licence_folder()
            .into()
    }
    fn attached(profile: &Path, uid: u32, store: &str) -> bool {
        let lease = profile_directory(profile, uid).unwrap();
        lease.try_lock().unwrap();
        Cache::under_lease(profile, &lease)
            .unwrap()
            .attached(store)
            .unwrap()
            .is_some()
    }
    let retained = seed(&profile, uid, "first store");
    fs::write(retained.join("inert.json"), b"keep retired fixture bytes").unwrap();
    let mut changes = AccountChanges::default();
    changes.observe(&json!({"stored":null}));
    changes.observe(&json!({"stored":false,"running":true}));
    changes.settle(&profile);
    assert!(!changes.pending());
    assert!(attached(&profile, uid, "first store"));
    changes.observe(&owner(" FIRST STORE "));
    changes.settle(&profile);
    assert!(attached(&profile, uid, "first store"));
    changes.observe(&owner("another store"));
    changes.settle(&profile);
    assert!(!changes.pending());
    assert!(!attached(&profile, uid, "first store"));
    assert_eq!(
        fs::read(retained.join("inert.json")).unwrap(),
        b"keep retired fixture bytes"
    );

    let second = seed(&profile, uid, "first store");
    assert_ne!(retained, second);
    let busy = profile_directory(&profile, uid).unwrap();
    busy.try_lock().unwrap();
    changes.observe(&json!({"stored":false}));
    changes.settle(&profile);
    assert!(changes.pending());
    assert!(
        changes.retry_at.is_some_and(|at| at > Instant::now()),
        "Lock contention must be retried, not treated as bad data"
    );
    // An intervening sign-out is not forgotten even if the same account returns.
    changes.observe(&owner("first store"));
    drop(busy);
    changes.settle(&profile);
    assert!(!changes.pending());
    assert!(!attached(&profile, uid, "first store"));
    eprintln!("[offline-account] unknown-preserves-generation=true changed-store-retires=true signout-deferred-under-lease=true returning-store-cannot-restore-old-generation=true");
}
