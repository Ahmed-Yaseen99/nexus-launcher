use super::*;
use std::os::unix::fs::{symlink, DirBuilderExt};
fn state() -> Value {
    json!({"backend":{"available":true,"version":"fixture"},"runtime":{"name":"Standard","installed":true,"commit":"fixture"},"auth":{"username":"PRIVATE_PERSON_CANARY"},"games":[{"id":"fixture-game","title":"Fixture game","storeId":"BASE00000001","installedVersion":"1.0.0.0","installState":"imported"}],"downloads":[],"gameOperation":null})
}
fn profile() -> (tempfile::TempDir, std::path::PathBuf) {
    let root = tempfile::Builder::new()
        .prefix("diagnostics-check-")
        .tempdir_in(crate::core::profiles_root())
        .unwrap();
    let profile = root.path().join("service");
    fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
    (root, profile)
}
fn finish(mut saving: Saving) -> io::Result<Value> {
    saving.0.take().unwrap().join().unwrap()
}
#[test]
fn diagnostics_redacts_known_secret_records_paths_urls_keys_and_tokens() {
    let secret_lines = [
        "Authorization: Bearer BEARER_CANARY",
        "refresh_token=REFRESH_CANARY",
        "Cookie: COOKIE_CANARY",
        "xuid=12345678901234567",
        "hostname=HOST_CANARY",
        "gamertag=TAG_CANARY",
        "NEXUS_INVITE_KEY=INVITATION_CAPABILITY_CANARY",
    ];
    let mut input = secret_lines.join("\n");
    input.push_str("\nsafe status: completed\nhttps://fixture.invalid/signed?private=URL_CANARY\nmailbox MAIL_CANARY@example.invalid\n/home/PATH_CANARY/file /run/user/918273/file\nC:\\Users\\WIN_CANARY\\file\nPRIVATE_PERSON_CANARY\nAAAAAAAA.BBBBBBBBBB.CCCCCCCCCC\n-----BEGIN RSA PRIVATE KEY-----\nKEY_CANARY\n-----END RSA PRIVATE KEY-----\n\x1b[31mred\x1b[0m\0");
    let output = redact(&input, &["PRIVATE_PERSON_CANARY".into()]);
    for secret in [
        "BEARER_CANARY",
        "REFRESH_CANARY",
        "COOKIE_CANARY",
        "12345678901234567",
        "HOST_CANARY",
        "TAG_CANARY",
        "INVITATION_CAPABILITY_CANARY",
        "URL_CANARY",
        "MAIL_CANARY",
        "PATH_CANARY",
        "918273",
        "WIN_CANARY",
        "PRIVATE_PERSON_CANARY",
        "AAAAAAAA.BBBBBBBBBB.CCCCCCCCCC",
        "KEY_CANARY",
    ] {
        assert!(!output.contains(secret), "unredacted fixture: {secret}");
    }
    assert!(output.contains("safe status: completed"));
    assert!(output.contains("red"));
    assert!(!output.contains(['\x1b', '\0']));
}
#[test]
fn diagnostics_log_tail_bounds_do_not_strip_secret_labels_or_mislabel_captured_runtime() {
    let (_root, path) = profile();
    let mut data = state();
    let secret = "BOUNDARY_CANARY";
    let prefix = "Authorization: ";
    let mut logs = vec![format!(
        "{prefix}{}{secret}",
        " ".repeat(8192 - prefix.len() - secret.len())
    )];
    logs.extend((0..7).map(|_| "x".repeat(8192)));
    data["downloads"] = json!([{"title":"Fixture","log":logs}]);
    let digest = "a".repeat(64);
    data["gameOperation"] = json!({"gameId":"fixture-game","runtimeRoot":format!("/private/captured/cachyos/releases/{digest}")});
    let text = report(&path, &data, &Journal::default(), Some("fixture-game")).unwrap();
    assert!(!text.contains(secret));
    assert!(text.contains("Default runtime snapshot: Standard"));
    assert!(text.contains(&format!("Captured runtime build: {digest}")));
    assert!(!text.contains("/private/captured"));
}
#[test]
fn diagnostics_journal_keeps_only_allowlisted_method_outcomes_not_payloads() {
    let journal = Journal::default();
    journal.begin("PRIVATE_REQUEST_CANARY", "get-snapshot", &["get-snapshot"]);
    journal.observe(&json!({"kind":"response","id":"PRIVATE_REQUEST_CANARY","ok":false,"error":{"code":"CODE_CANARY","message":"MESSAGE_CANARY"},"result":{"token":"PAYLOAD_CANARY"}}));
    journal.begin("unknown", "INJECTED_METHOD_CANARY", &["get-snapshot"]);
    journal.observe(&json!({"kind":"response","id":"unknown","ok":true}));
    let text = journal.read()["content"].as_str().unwrap().to_owned();
    assert!(text.contains("get-snapshot: failed"));
    for canary in [
        "PRIVATE_REQUEST_CANARY",
        "CODE_CANARY",
        "MESSAGE_CANARY",
        "PAYLOAD_CANARY",
        "INJECTED_METHOD_CANARY",
    ] {
        assert!(!text.contains(canary));
    }
    let view = journal.read();
    assert_eq!(view["sessionOnly"], true);
    assert_eq!(view["truncated"], false);
}

#[test]
fn diagnostics_ring_still_limits_nonroutine_results() {
    let journal = Journal::default();
    for i in 0..80 {
        let id = i.to_string();
        journal.begin(&id, "update-installed-game", &["update-installed-game"]);
        journal.observe(&json!({"kind":"response","id":id,"ok":true}));
    }
    let view = journal.read();
    assert_eq!(view["sessionOnly"], true);
    assert_eq!(view["truncated"], true);
    assert!(view["content"].as_str().unwrap().lines().count() <= 40);
    assert!(view["content"].as_str().unwrap().len() <= 8192);
}

#[test]
fn diagnostics_summarizes_routine_checks_without_burying_failures_or_exporting_old_versions() {
    let (_root, path) = profile();
    let journal = Journal::default();
    let methods = ["get-snapshot", "backend-refresh", "launch-game", "update-installed-game"];
    let record = |id: &str, method: &str, ok: bool| {
        journal.begin(id, method, &methods);
        journal.observe(&json!({"kind":"response","id":id,"ok":ok,"result":{"backendVersion":"HISTORICAL_BACKEND_CANARY"}}));
    };
    record("1", "launch-game", false);
    record("2", "backend-refresh", false);
    for _ in 0..1537 {
        record("3", "get-snapshot", true);
        record("4", "backend-refresh", true);
    }
    record("5", "update-installed-game", true);
    let view = journal.read();
    assert_eq!(view["truncated"], false);
    let content = view["content"].as_str().unwrap();
    assert_eq!(content.lines().count(), 5);
    assert!(content.contains("get-snapshot: 1537, backend-refresh: 1537"));
    assert!(content.contains("launch-game: failed"));
    assert!(content.contains("backend-refresh: failed"));
    assert!(content.contains("update-installed-game: ok"));
    let mut data = state();
    data["backend"]["version"] = "OLD_BACKEND_CANARY".into();
    data["nativeBackendVersion"] = "0.2.20".into();
    let text = report(&path, &data, &journal, None).unwrap();
    assert_eq!(text.matches("0.2.20").count(), 1);
    assert!(!text.contains("BACKEND_CANARY"));
    assert!(text.contains("launch-game: failed"));
    data["nativeBackendUnavailable"] = true.into();
    let unavailable = report(&path, &data, &journal, None).unwrap();
    assert!(unavailable.contains("Backend: unavailable"));
    assert!(!unavailable.contains("0.2.20"));
}
#[test]
fn diagnostics_preview_is_immutable_private_and_export_token_single_use() {
    let (_root, path) = profile();
    let mut reports = Reports::default();
    let mut data = state();
    data["downloads"] = json!([{"title":"Fixture","status":"failed","log":["Authorization: TOKEN_CANARY","safe failure stage"]}]);
    let before = data.clone();
    let preview = reports
        .create(&path, &data, &Journal::default(), Some("fixture-game"))
        .unwrap();
    assert_eq!(data, before);
    let text = preview["content"].as_str().unwrap();
    assert!(text.contains("Fixture game"));
    assert!(!text.contains("PRIVATE_PERSON_CANARY"));
    assert!(!text.contains("TOKEN_CANARY"));
    assert!(!text.contains(path.to_str().unwrap()));
    let token = preview["exportToken"].as_str().unwrap();
    assert_eq!(token.len(), 36);
    let output = path.join("chosen report.txt");
    let result = finish(reports.save(token, &output).unwrap()).unwrap();
    assert_eq!(result["saved"], true);
    assert_eq!(result["name"], preview["name"]);
    assert_eq!(fs::read_to_string(&output).unwrap(), text);
    assert_eq!(fs::metadata(&output).unwrap().mode() & 0o777, 0o600);
    assert!(reports.save(token, &path.join("replayed.txt")).is_err());
    assert!(!path.join("replayed.txt").exists());
}
#[test]
fn diagnostics_export_never_overwrites_existing_files_or_follows_destination_links() {
    let (_root, path) = profile();
    let mut reports = Reports::default();
    let existing = path.join("existing.txt");
    fs::write(&existing, b"original bytes").unwrap();
    let link = path.join("redirect.txt");
    symlink(&existing, &link).unwrap();
    for destination in [&existing, &link] {
        let preview = reports
            .create(&path, &state(), &Journal::default(), None)
            .unwrap();
        assert!(finish(
            reports
                .save(preview["exportToken"].as_str().unwrap(), destination)
                .unwrap()
        )
        .is_err());
        assert_eq!(fs::read(&existing).unwrap(), b"original bytes");
    }
    assert!(fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
}
#[test]
fn diagnostics_expired_foreign_or_unreviewed_tokens_cannot_create_files() {
    let (_root, path) = profile();
    let mut reports = Reports::default();
    let preview = reports
        .create(&path, &state(), &Journal::default(), None)
        .unwrap();
    let token = preview["exportToken"].as_str().unwrap();
    assert!(reports
        .save("foreign-token", &path.join("foreign.txt"))
        .is_err());
    assert!(reports
        .save(token, &path.join("not-a-report.desktop"))
        .is_err());
    assert_eq!(reports.previews.len(), 1);
    reports.previews[0].expires = Instant::now() - Duration::from_secs(1);
    assert!(reports.save(token, &path.join("expired.txt")).is_err());
    assert!(!path.join("expired.txt").exists());
    assert!(!path.join("foreign.txt").exists());
    assert!(reports
        .create(&path, &state(), &Journal::default(), Some("missing-game"))
        .is_err());
}
#[test]
fn diagnostics_game_log_read_is_current_game_scoped_bounded_and_nofollow() {
    let (_root, path) = profile();
    let runner = tempfile::Builder::new()
        .prefix("runner-")
        .tempdir_in(&path)
        .unwrap();
    let log = runner.path().join("sdk.log");
    let mut data = state();
    data["gameOperation"] = json!({"gameId":"fixture-game","diagnosticsPath":log});
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&log)
        .unwrap();
    file.write_all(&vec![b'A'; LOG_LIMIT as usize + 32])
        .unwrap();
    file.write_all(b"\nsafe final line\n").unwrap();
    drop(file);
    let (tail, truncated) = game_tail(&path, &data, "fixture-game").unwrap();
    assert!(truncated);
    assert_eq!(tail, "safe final line\n");
    assert!(game_tail(&path, &data, "other-game").is_err());
    let outside = path.join("protected.txt");
    fs::write(&outside, b"PROTECTED_CANARY").unwrap();
    let redirected = tempfile::Builder::new()
        .prefix("runner-linked-")
        .tempdir_in(&path)
        .unwrap();
    let linked = redirected.path().join("sdk.log");
    symlink(&outside, &linked).unwrap();
    data["gameOperation"]["diagnosticsPath"] = json!(linked);
    assert!(game_tail(&path, &data, "fixture-game").is_err());
    data["gameOperation"]["diagnosticsPath"] = json!(outside);
    assert!(game_tail(&path, &data, "fixture-game").is_err());
    assert_eq!(fs::read(&outside).unwrap(), b"PROTECTED_CANARY");
}

#[test]
fn edited_report_exports_exact_reviewed_text_once_and_preserves_original_preview(){
 let(_root,path)=profile();let mut reports=Reports::default();let preview=reports.create(&path,&state(),&Journal::default(),None).unwrap();let token=preview["exportToken"].as_str().unwrap();let original=preview["content"].as_str().unwrap().to_owned();let edited="User-reviewed text\nRemoved private lines.\nLiteral <script> is plain text.\n";let target=path.join("reviewed.txt");finish(reports.save_reviewed(token,&target,Some(edited)).unwrap()).unwrap();assert_eq!(fs::read_to_string(&target).unwrap(),edited);assert_eq!(preview["content"],original);assert_eq!(fs::metadata(&target).unwrap().mode()&0o777,0o600);assert!(reports.save_reviewed(token,&path.join("replay.txt"),Some(edited)).is_err());assert!(!path.join("replay.txt").exists());
}
#[test]
fn edited_report_validation_token_and_no_clobber_stay_fail_closed(){
 let(_root,path)=profile();let mut reports=Reports::default();let preview=reports.create(&path,&state(),&Journal::default(),None).unwrap();let token=preview["exportToken"].as_str().unwrap();let target=path.join("never.txt");for invalid in ["".to_owned()," \n".to_owned(),"bad\0text".to_owned(),"x".repeat(REPORT_LIMIT+1)]{assert!(reports.save_reviewed(token,&target,Some(&invalid)).is_err());assert!(!target.exists());}assert!(reports.save_reviewed("foreign",&target,Some("reviewed")).is_err());assert!(!target.exists());fs::write(&target,"ORIGINAL_CANARY").unwrap();assert!(finish(reports.save_reviewed(token,&target,Some("reviewed")).unwrap()).is_err());assert_eq!(fs::read_to_string(&target).unwrap(),"ORIGINAL_CANARY");
}
