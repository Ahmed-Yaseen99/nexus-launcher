//! Explicit opt-in to remembered Store accounts. Observing the account or
//! hiding the management panel never enables or disables backend retention.
use crate::{
    core::{invalid, profile_directory},
    core_account,
    core_logout::Roles,
};
use serde_json::{json, Value};
use std::{fs, io, os::unix::fs::MetadataExt, path::Path, time::Duration};

pub(crate) const READ: &str = "saved-accounts";
pub(crate) const USE: &str = "use-account";
pub(crate) const FORGET: &str = "forget-account";
pub(crate) const KEY: &str = "multiAccountEnabled";
const MAX_REPLY: usize = 100_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Read,
    Show,
    Hide,
    Use,
    Forget,
}
impl Mode {
    pub(crate) fn mutation(self) -> bool {
        matches!(self, Self::Use | Self::Forget)
    }
    pub(crate) fn retires(self, current: &Roles, target: &str) -> bool {
        self == Self::Use || (self == Self::Forget && current.store() == Some(target))
    }
    fn target_store<'a>(self, current: &'a Roles, target: &'a str) -> Option<&'a str> {
        if self == Self::Use {
            Some(target)
        } else if current.store() == Some(target) {
            None
        } else {
            current.store()
        }
    }
}
pub(crate) struct Updated {
    pub status: Option<Status>,
    pub settings: Option<Value>,
    pub auth: Option<Value>,
    pub issue: Option<io::Error>,
}

pub(crate) struct Status {
    enabled: bool,
    accounts: Vec<String>,
    active: Option<String>,
}
impl Status {
    fn empty() -> Self {
        Self {
            enabled: false,
            accounts: Vec::new(),
            active: None,
        }
    }
    pub(crate) fn value(&self) -> Value {
        json!({"enabled":self.enabled,"accounts":self.accounts,"active":self.active})
    }
    pub(crate) fn publish(&self, auth: &mut Value) {
        auth["savedAccountsEnabled"] = self.enabled.into();
        auth["saved"] = json!(self.accounts);
    }
}
pub(crate) fn name(v: &Value) -> Option<&str> {
    v.as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
}
/// Game bindings must be comparable to the exact Store name projected by
/// the private account reader. A binding is metadata, never proof of access.
pub(crate) fn license_account(value: &Value) -> Option<&str> {
    name(value).filter(|name| name.len() <= 128 && name.trim() == *name)
}
fn parse(bytes: &[u8]) -> io::Result<Status> {
    let bad = || invalid("The backend returned an unreadable saved account list.");
    if bytes.len() > MAX_REPLY {
        return Err(bad());
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| bad())?;
    let enabled = value["enabled"].as_bool().ok_or_else(bad)?;
    let active = match value.get("active").ok_or_else(bad)? {
        Value::Null => None,
        v => Some(name(v).ok_or_else(bad)?.to_owned()),
    };
    let list = value["accounts"].as_array().ok_or_else(bad)?;
    let mut accounts = Vec::new();
    for text in list.iter().filter_map(name) {
        if !accounts.iter().any(|seen| seen == text) {
            accounts.push(text.to_owned());
        }
        if accounts.len() >= 64 {
            break;
        }
    }
    if !enabled {
        accounts.clear();
    }
    Ok(Status {
        enabled,
        accounts,
        active,
    })
}

enum Action<'a> {
    Read,
    Enable,
    Use(&'a str),
    Forget(&'a str),
}
impl Action<'_> {
    fn args(self) -> Vec<String> {
        let mut result = vec![READ.into()];
        match self {
            Self::Read => (),
            Self::Enable => result.push("--enable".into()),
            Self::Use(name) => result.push(format!("--use={name}")),
            Self::Forget(name) => result.push(format!("--forget={name}")),
        }
        result.push("--json".into());
        result
    }
}
fn query(profile: &Path, backend: &fs::File, action: Action<'_>) -> io::Result<Status> {
    let mut cmd = core_account::portable_command(profile, backend);
    let bytes =
        core_account::read_bounded(cmd.args(action.args()), MAX_REPLY, Duration::from_secs(10))
            .map_err(|_| invalid("Saved Store accounts could not be checked."))?;
    parse(&bytes)
}

fn settle_show(
    initial: Status,
    enable: impl FnOnce() -> io::Result<Status>,
    read: impl FnOnce() -> io::Result<Status>,
) -> io::Result<Status> {
    if initial.enabled {
        return Ok(initial);
    }
    // The first process may commit but time out before delivering its reply.
    // Read back once; never repeat the opt-in or trust a failed read.
    let _ = enable();
    let verified = read().map_err(|_| {
        invalid(
            "Account retention could not be verified. Refresh account status before trying again.",
        )
    })?;
    if !verified.enabled {
        return Err(invalid("Account retention was not enabled."));
    }
    Ok(verified)
}

pub(crate) fn run(
    profile: &Path,
    mode: Mode,
    expected: Option<&Roles>,
    target: Option<&str>,
) -> io::Result<Updated> {
    let uid = fs::metadata("/proc/self")?.uid();
    let lease = profile_directory(profile, uid)?;
    if lease.metadata()?.mode() & 0o077 != 0 {
        return Err(invalid("Account management requires a private profile."));
    }
    lease.try_lock().map_err(|_| {
        invalid("Finish the active launcher operation before managing saved accounts.")
    })?;
    if mode == Mode::Hide {
        crate::core_settings::account_management_under_lease(profile, &lease, false)?;
        return Ok(Updated {
            settings: Some(crate::core::snapshot(profile)?["settings"].clone()),
            status: None,
            auth: None,
            issue: None,
        });
    }
    let check = || -> io::Result<Value> {
        crate::core_entitlements::lease_owner(profile, &lease)
            .map_err(|_| invalid("The launcher profile changed."))?;
        let current = core_account::status(profile)?;
        if expected.is_none() || Roles::observed(&current).as_ref() != expected {
            return Err(invalid(
                "The active accounts changed. Refresh account status.",
            ));
        }
        Ok(current)
    };
    check()?;
    let existing = core_account::existing_store(profile, uid)?;
    if existing.is_none() && mode == Mode::Read {
        return Ok(Updated {
            settings: None,
            status: Some(Status::empty()),
            auth: None,
            issue: None,
        });
    }
    let backend =
        core_account::cli(uid).map_err(|_| invalid("The native backend could not be verified."))?;
    let assert_store = || {
        existing
            .as_ref()
            .map_or(Ok(()), |store| same_store(profile, uid, store))
    };
    if mode.mutation() {
        let current =
            expected.ok_or_else(|| invalid("Refresh the active accounts before changing them."))?;
        let target = target
            .filter(|name| {
                !name.trim().is_empty() && name.len() <= 512 && !name.chars().any(char::is_control)
            })
            .ok_or_else(|| invalid("Choose a saved account."))?;
        if existing.is_none() {
            return Err(invalid("No saved accounts are available."));
        }
        let initial = query(profile, &backend, Action::Read)?;
        let issue = check_mutation(mode, current, target, &initial)?;
        check()?;
        assert_store()?;
        return mutate(
            profile,
            &lease,
            mode,
            current,
            target,
            issue,
            &backend,
            assert_store,
        );
    }
    let initial = if existing.is_some() {
        query(profile, &backend, Action::Read)?
    } else {
        Status::empty()
    };
    let status = if mode == Mode::Show {
        check()?;
        settle_show(
            initial,
            || query(profile, &backend, Action::Enable),
            || query(profile, &backend, Action::Read),
        )?
    } else {
        initial
    };
    let account = check()?;
    if status.active.as_deref() != account["username"].as_str() {
        return Err(invalid(
            "The active Store account changed while reading saved accounts.",
        ));
    }
    assert_store()?;
    let settings = if mode == Mode::Show {
        crate::core_settings::account_management_under_lease(profile, &lease, true)?;
        Some(crate::core::snapshot(profile)?["settings"].clone())
    } else {
        None
    };
    Ok(Updated {
        status: Some(status),
        settings,
        auth: None,
        issue: None,
    })
}

pub(crate) fn same_store(profile: &Path, uid: u32, previous: &fs::File) -> io::Result<()> {
    let old = previous.metadata()?;
    let now = core_account::existing_store(profile, uid)?
        .ok_or_else(|| invalid("The saved account profile changed."))?
        .metadata()?;
    if (old.dev(), old.ino()) != (now.dev(), now.ino()) {
        return Err(invalid("The saved account profile changed."));
    }
    Ok(())
}

/// The launch worker already owns the profile lease and validated the game row.
/// Check membership before asking the event loop to reserve the account change.
/// This is an explicit Play action, not a passive status or a retention opt-in.
pub(crate) fn select_for_launch(
    profile: &Path,
    lease: &fs::File,
    game: &Value,
    auth: &Value,
    authorize: impl FnOnce() -> io::Result<()>,
    check_cancel: impl Fn() -> io::Result<()>,
) -> io::Result<Option<Updated>> {
    let Some(target) = license_account(&game["licenseAccount"]) else {
        return Ok(None);
    };
    let current = Roles::observed(auth)
        .ok_or_else(|| invalid("Refresh the Store account before playing."))?;
    if current.store() == Some(target) {
        return Ok(None);
    }
    let current_lease = || {
        crate::core_entitlements::lease_owner(profile, lease)
            .map_err(|_| invalid("The launcher profile changed."))
    };
    let uid = current_lease()?;
    let Some(store) = core_account::existing_store(profile, uid)? else {
        return Ok(None);
    };
    let backend = core_account::cli(uid)?;
    let status = query(profile, &backend, Action::Read)?;
    if status.active.as_deref() != current.store() {
        return Err(invalid("The active Store account changed before launch."));
    }
    if !status.enabled || !status.accounts.iter().any(|name| name == target) {
        return Ok(None);
    }
    let action = check_mutation(Mode::Use, &current, target, &status)?;
    check_cancel()?;
    authorize()?;
    current_lease()?;
    if Roles::observed(&core_account::status(profile)?).as_ref() != Some(&current) {
        return Err(invalid("The active accounts changed before launch."));
    }
    let recheck = || same_store(profile, uid, &store);
    recheck()?;
    check_cancel()?;
    mutate(
        profile,
        lease,
        Mode::Use,
        &current,
        target,
        action,
        &backend,
        recheck,
    )
    .map(Some)
}

fn mutate(
    profile: &Path,
    lease: &fs::File,
    mode: Mode,
    current: &Roles,
    target: &str,
    action: Action<'_>,
    backend: &fs::File,
    same_store: impl Fn() -> io::Result<()>,
) -> io::Result<Updated> {
    if mode.retires(current, target) {
        crate::core_offline_cache::Cache::under_lease(profile, lease)?.observe_account(None)?;
    }
    let write = query(profile, backend, action);
    let after = same_store()
        .and_then(|_| core_account::status(profile))
        .ok();
    let latest = same_store()
        .and_then(|_| query(profile, backend, Action::Read))
        .ok();
    Ok(settle_mutation(
        mode,
        current,
        target,
        write.is_ok(),
        after,
        latest,
    ))
}

fn check_mutation<'a>(
    mode: Mode,
    current: &Roles,
    target: &'a str,
    status: &Status,
) -> io::Result<Action<'a>> {
    if !status.enabled
        || status.active.as_deref() != current.store()
        || !status.accounts.iter().any(|account| account == target)
    {
        return Err(invalid(
            "The saved account list changed. Refresh it and try again.",
        ));
    }
    match mode {
        Mode::Use
            if current.store() != Some(target)
                && target.trim() == target
                && target.len() <= 128 =>
        {
            Ok(Action::Use(target))
        }
        Mode::Forget => Ok(Action::Forget(target)),
        _ => Err(invalid("Choose a different saved Store account.")),
    }
}

fn settle_mutation(
    mode: Mode,
    current: &Roles,
    target: &str,
    confirmed: bool,
    auth: Option<Value>,
    status: Option<Status>,
) -> Updated {
    let observed = auth.as_ref().and_then(Roles::observed);
    let status = status.filter(|value| {
        observed
            .as_ref()
            .is_some_and(|roles| value.active.as_deref() == roles.store())
    });
    let verified = confirmed
        && observed.as_ref().is_some_and(|after| {
            after.store() == mode.target_store(current, target)
                && after.player() == current.player()
        })
        && status.as_ref().is_some_and(|after| {
            after.enabled && after.accounts.iter().any(|name| name == target) == (mode == Mode::Use)
        });
    let issue=(!verified).then(||invalid("The saved account change could not be verified. Refresh account status before trying again."));
    Updated {
        settings: None,
        status,
        auth: Some(auth.unwrap_or_else(|| json!({"stored":null,"running":false}))),
        issue,
    }
}

#[cfg(test)]
#[path = "core_saved_accounts_tests.rs"]
mod tests;
