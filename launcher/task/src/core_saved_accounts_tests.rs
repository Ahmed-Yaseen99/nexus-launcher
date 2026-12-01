use super::*;
use std::cell::Cell;

#[test]
fn saved_accounts_filters_projects_and_bounds_the_backend_list() {
    let wire = json!({"enabled":true,"accounts":["inert-a","inert-a","inert-b","",false,"bad\nline"],"active":"inert-a","token":"must not be projected"});
    let status = parse(&serde_json::to_vec(&wire).unwrap()).unwrap();
    assert_eq!(
        status.value(),
        json!({"enabled":true,"accounts":["inert-a","inert-b"],"active":"inert-a"})
    );
    let mut auth = json!({"stored":true,"username":"inert-a","player":"inert-player"});
    status.publish(&mut auth);
    assert_eq!(
        auth,
        json!({"stored":true,"username":"inert-a","player":"inert-player","savedAccountsEnabled":true,"saved":["inert-a","inert-b"]})
    );
    let list: Vec<_> = (0..150).map(|n| format!("inert-{n}")).collect();
    assert_eq!(
        parse(&serde_json::to_vec(&json!({"enabled":true,"accounts":list,"active":null})).unwrap())
            .unwrap()
            .accounts
            .len(),
        64
    );
    assert!(
        parse(br#"{"enabled":false,"accounts":["do not display"],"active":null}"#)
            .unwrap()
            .accounts
            .is_empty()
    );
    for invalid in [
        b"{}".as_slice(),
        br#"{"accounts":[],"active":null}"#,
        br#"{"enabled":true,"accounts":[],"active":"a\nb"}"#,
    ] {
        assert!(parse(invalid).is_err());
    }
    assert!(parse(&vec![b' '; MAX_REPLY + 1]).is_err());
}

#[test]
fn saved_accounts_requires_authoritative_readback_and_never_retries_enable() {
    let calls = Cell::new(0);
    let enabled = || Status {
        enabled: true,
        ..Status::empty()
    };
    let status = settle_show(
        Status::empty(),
        || {
            calls.set(calls.get() + 1);
            Err(invalid("Inert timeout after commit"))
        },
        || Ok(enabled()),
    )
    .unwrap();
    assert_eq!(calls.get(), 1);
    assert!(status.enabled);
    assert!(settle_show(Status::empty(), || Ok(enabled()), || Ok(Status::empty())).is_err());
    assert!(settle_show(
        Status::empty(),
        || Ok(enabled()),
        || Err(invalid("Inert unreadable status"))
    )
    .is_err());
    assert!(
        settle_show(
            enabled(),
            || panic!("Do not enable retention twice"),
            || panic!("Already checked")
        )
        .unwrap()
        .enabled
    );
}

#[test]
fn saved_accounts_mutation_checks_exact_target_and_preserves_unrelated_roles() {
    let a = "a@example.invalid";
    let b = "b@example.invalid";
    let player = "p@example.invalid";
    let auth = |store: Option<&str>, p: Option<&str>| json!({"stored":store.is_some(),"username":store,"player":p,"running":false});
    let status = |active: Option<&str>, names: &[&str]| Status {
        active: active.map(str::to_owned),
        accounts: names.iter().map(|s| s.to_string()).collect(),
        enabled: true,
    };
    let current = Roles::observed(&auth(Some(a), Some(player))).unwrap();
    assert!(check_mutation(Mode::Use, &current, a, &status(Some(a), &[a, b])).is_err());
    assert!(check_mutation(Mode::Use, &current, b, &status(Some(a), &[a])).is_err());
    assert!(check_mutation(Mode::Forget, &current, a, &status(Some(b), &[a, b])).is_err());
    assert_eq!(
        check_mutation(Mode::Use, &current, b, &status(Some(a), &[a, b]))
            .unwrap()
            .args(),
        [READ, "--use=b@example.invalid", "--json"]
    );
    assert_eq!(
        Action::Forget("--enable").args(),
        [READ, "--forget=--enable", "--json"]
    );
    assert!(
        Mode::Use.retires(&current, b)
            && Mode::Forget.retires(&current, a)
            && !Mode::Forget.retires(&current, b)
    );
    assert!(settle_mutation(
        Mode::Use,
        &current,
        b,
        true,
        Some(auth(Some(b), Some(player))),
        Some(status(Some(b), &[a, b]))
    )
    .issue
    .is_none());
    assert!(settle_mutation(
        Mode::Forget,
        &current,
        a,
        true,
        Some(auth(None, Some(player))),
        Some(status(None, &[b]))
    )
    .issue
    .is_none());
    assert!(settle_mutation(
        Mode::Forget,
        &current,
        b,
        true,
        Some(auth(Some(a), Some(player))),
        Some(status(Some(a), &[a]))
    )
    .issue
    .is_none());
    let ambiguous = settle_mutation(
        Mode::Use,
        &current,
        b,
        false,
        Some(auth(Some(b), Some(player))),
        Some(status(Some(b), &[a, b])),
    );
    assert!(ambiguous.issue.is_some());
    assert_eq!(ambiguous.auth.unwrap()["username"], b);
    assert!(settle_mutation(
        Mode::Use,
        &current,
        b,
        true,
        Some(auth(Some(b), None)),
        Some(status(Some(b), &[a, b]))
    )
    .issue
    .is_some());
    assert!(settle_mutation(
        Mode::Forget,
        &current,
        b,
        true,
        Some(auth(Some(a), Some(player))),
        Some(status(Some(a), &[a, b]))
    )
    .issue
    .is_some());
}
