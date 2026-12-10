//! Optional Xbox player retention. Tokens are never read by the launcher.
use crate::{core::{invalid, profile_directory}, core_account, core_logout::Roles};
use serde_json::{json, Value};
use std::{fs, io, os::unix::fs::MetadataExt, path::Path, time::Duration};

pub(crate) const READ: &str = "saved-players";
pub(crate) const ENABLE: &str = "remember-players";
pub(crate) const USE: &str = "use-player";
pub(crate) const FORGET: &str = "forget-player";
pub(crate) const METHODS: &[&str] = &[READ, ENABLE, USE, FORGET];

pub(crate) fn available(profile: &Path) -> bool {
    // Both the account worker and the player browser sign-in must use the
    // same vault-aware binary. Never opt in on legacy split packages.
    (|| -> io::Result<bool> {
        let owner=fs::metadata("/proc/self")?.uid();
        let Some(backend)=core_account::saved_players_cli(owner)? else {return Ok(false);};
        let mut command=core_account::portable_command(profile,&backend);
        // Clap help returns before opening the credential provider.
        command.args([READ,"--help"]);
        let output=core_account::read_bounded(&mut command,16*1024,Duration::from_secs(2))?;
        Ok(output.windows(b"--scope".len()).any(|part|part==b"--scope"))
    })().unwrap_or(false)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode { Read, Enable, Use, Forget }

pub(crate) struct Updated {
    pub status: Option<Value>,
    pub auth: Option<Value>,
    pub verified: bool,
}

fn name(value: &Value) -> Option<&str> {
    crate::core_saved_accounts::name(value).filter(|s| s.len() <= 128 && s.trim() == *s)
}

pub(crate) fn valid_scope(value: &Value) -> Option<&str> {
    let text = value.as_str()?;
    let mut parts = text.split(':');
    let uuid = |s: &str| s.len() == 36 && s.bytes().enumerate().all(|(i,b)| {
        if matches!(i,8|13|18|23) { b == b'-' } else { b.is_ascii_hexdigit() }
    });
    if uuid(parts.next()?) && uuid(parts.next()?)
        && parts.next().is_some_and(|s| s == "none" || uuid(s)) && parts.next().is_none() {
        Some(text)
    } else { None }
}

fn parse(bytes: &[u8]) -> io::Result<Value> {
    let bad = || invalid("Saved Xbox players are unavailable with this backend or profile.");
    let reply: Value = serde_json::from_slice(bytes).map_err(|_| bad())?;
    if reply["schema"] != 1 { return Err(bad()); }
    let row = &reply["players"];
    let enabled = row["enabled"].as_bool().ok_or_else(bad)?;
    let roles = Roles::scope(&[row.get("store").ok_or_else(bad)?.clone(),row.get("active").ok_or_else(bad)?.clone()]).ok_or_else(bad)?;
    let scope = valid_scope(&row["scope"]).ok_or_else(bad)?;
    let accounts = row["accounts"].as_array().filter(|v| v.len() <= 64 && (enabled || v.is_empty())).ok_or_else(bad)?;
    let mut unique = std::collections::HashSet::new();
    if !accounts.iter().all(|value| name(value).is_some_and(|n| unique.insert(n))) { return Err(bad()); }
    Ok(json!({"enabled":enabled,"accounts":accounts,"active":roles.player(),"store":roles.store(),"scope":scope}))
}

fn matches_roles(status: &Value, roles: &Roles) -> bool {
    status["store"].as_str() == roles.store() && status["active"].as_str() == roles.player()
}

pub(crate) fn allows(mode: Mode, status: &Value, target: Option<&str>) -> bool {
    match mode {
        Mode::Read => true,
        Mode::Enable => status["enabled"] == false && target.is_none(),
        Mode::Use | Mode::Forget => status["enabled"] == true && target.is_some_and(|target| {
            status["active"].as_str() != Some(target)
                && status["accounts"].as_array().is_some_and(|rows| rows.iter().any(|row| row.as_str() == Some(target)))
        }),
    }
}

fn query(profile: &Path, backend: &fs::File, action: Option<(&str, &str)>) -> io::Result<Value> {
    let mut command = core_account::portable_command(profile, backend);
    command.args([READ, "--json"]);
    if let Some((flag, scope)) = action { command.arg(flag).arg(format!("--scope={scope}")); }
    let bytes = core_account::read_bounded(&mut command, 48 * 1024, Duration::from_secs(8))?;
    parse(&bytes)
}

pub(crate) fn run(profile: &Path, mode: Mode, expected: &Roles, target: Option<&str>, scope: Option<&str>) -> io::Result<Updated> {
    let changed = || invalid("The Xbox player or saved list changed. Review it and try again.");
    let owner = fs::metadata("/proc/self")?.uid();
    let lease = profile_directory(profile, owner)?;
    if lease.metadata()?.mode() & 0o077 != 0 { return Err(changed()); }
    lease.try_lock().map_err(|_| invalid("Finish the active launcher operation before changing Xbox players."))?;
    let store = core_account::existing_store(profile, owner)?.ok_or_else(||invalid("Sign in first to remember Xbox players on this device."))?;
    let backend = core_account::saved_players_cli(owner)?.ok_or_else(||invalid("A compatible Nexus Backend is required for saved Xbox players."))?;
    let observe = || -> io::Result<Value> {
        crate::core_entitlements::lease_owner(profile, &lease).map_err(|_| changed())?;
        crate::core_saved_accounts::same_store(profile, owner, &store)?;
        core_account::status(profile)
    };
    if Roles::observed(&observe()?).as_ref() != Some(expected) { return Err(changed()); }
    let before = query(profile, &backend, None)?;
    if !matches_roles(&before, expected) { return Err(changed()); }
    if mode == Mode::Read {
        if Roles::observed(&observe()?).as_ref() != Some(expected) { return Err(changed()); }
        return Ok(Updated {status:Some(before),auth:None,verified:true});
    }
    let scope = scope.filter(|scope| before["scope"].as_str() == Some(*scope)).ok_or_else(changed)?;
    if !allows(mode, &before, target) || Roles::observed(&observe()?).as_ref() != Some(expected) { return Err(changed()); }
    let flag = match mode {
        Mode::Enable => "--enable".to_owned(),
        Mode::Use => format!("--use={}", target.ok_or_else(changed)?),
        Mode::Forget => format!("--forget={}", target.ok_or_else(changed)?),
        Mode::Read => unreachable!(),
    };
    // A reply can be lost after a local commit. Never repeat the mutation;
    // read back both roles and the vault even on a failed command.
    let _ = query(profile, &backend, Some((&flag,scope)));
    let status = query(profile, &backend, None).ok();
    let auth = observe().ok();
    let roles = auth.as_ref().and_then(Roles::observed);
    let status = status.filter(|status| roles.as_ref().is_some_and(|roles| matches_roles(status,roles)));
    let verified = status.as_ref().is_some_and(|after| {
        let mut current=after["scope"].as_str().unwrap_or_default().split(':');
        let mut previous=scope.split(':');
        let same_store=current.next()==previous.next();
        let same_player=current.next()==previous.next();
        after["enabled"] == true && after["store"].as_str() == expected.store()
            && same_store && same_player==(mode!=Mode::Use)
            && match mode {
                Mode::Enable => after["active"].as_str() == expected.player(),
                Mode::Use => after["active"].as_str() == target,
                Mode::Forget => after["active"].as_str() == expected.player()
                    && after["accounts"].as_array().is_some_and(|rows| !rows.iter().any(|row| row.as_str() == target)),
                Mode::Read => false,
            }
    });
    let auth=auth.or_else(|| Some(json!({"stored":null,"running":false})));
    Ok(Updated {status,auth,verified})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_is_metadata_only_and_rejects_stale_or_active_targets() {
        let scope = "22222222-2222-2222-2222-222222222222:33333333-3333-3333-3333-333333333333:44444444-4444-4444-4444-444444444444";
        let reply = json!({"schema":1,"players":{"enabled":true,"active":"one","store":"store","scope":scope,"accounts":["one","two"],"unused":"secret-fixture"}});
        let status = parse(&serde_json::to_vec(&reply).unwrap()).unwrap();
        assert!(allows(Mode::Use,&status,Some("two")));
        assert!(!allows(Mode::Use,&status,Some("store")));
        assert!(!allows(Mode::Forget,&status,Some("one")));
        assert!(!status.to_string().contains("secret-fixture"));
        assert!(parse(br#"{"schema":1,"players":{"enabled":true,"scope":"invalid"}}"#).is_err());
    }
}
