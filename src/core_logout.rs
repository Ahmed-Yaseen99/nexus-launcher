//! Explicit device or Xbox-player sign-out. Only the existing private portable store and its
//! active roles are addressed; the SDK owns credential removal.
use crate::{
    core::{invalid, profile_directory},
    core_account, core_entitlements,
    core_offline_cache::Cache,
};
use serde_json::{json, Value};
use std::{fs, io, os::unix::fs::MetadataExt, path::Path, time::Duration};

pub(crate) const METHOD: &str = "logout";
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Device,
    Player,
}
impl Mode {
    pub(crate) fn request(args: &[Value]) -> Option<(Self, Roles)> {
        let (mode, roles) = match args {
            [_, _] => (Self::Device, Roles::request(args)?),
            [_, _, Value::Bool(true)] => (Self::Player, Roles::request(&args[..2])?),
            _ => return None,
        };
        mode.admits(&roles).then_some((mode, roles))
    }
    fn admits(self, roles: &Roles) -> bool {
        match self {
            Self::Device => roles.active(),
            Self::Player => roles.player.is_some(),
        }
    }
    fn sdk_args(self) -> [&'static str; 2] {
        [
            METHOD,
            match self {
                Self::Device => "--device",
                Self::Player => "--player",
            },
        ]
    }
    fn verified(self, before: &Roles, after: &Roles) -> bool {
        match self {
            Self::Device => !after.active(),
            Self::Player => after.player.is_none() && after.store == before.store,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Roles {
    store: Option<String>,
    player: Option<String>,
}
fn name(value: &Value) -> Option<Option<String>> {
    if value.is_null() {
        return Some(None);
    }
    value
        .as_str()
        .filter(|name| {
            !name.is_empty()
                && name.len() <= 128
                && name.trim() == *name
                && !name.chars().any(char::is_control)
        })
        .map(|name| Some(name.to_owned()))
}
impl Roles {
    pub(crate) fn scope(args: &[Value]) -> Option<Self> {
        let [store, player] = args else {
            return None;
        };
        Some(Self {
            store: name(store)?,
            player: name(player)?,
        })
    }
    pub(crate) fn request(args: &[Value]) -> Option<Self> {
        let roles = Self::scope(args)?;
        roles.active().then_some(roles)
    }
    pub(crate) fn store(&self) -> Option<&str> {
        self.store.as_deref()
    }
    pub(crate) fn player(&self) -> Option<&str> {
        self.player.as_deref()
    }
    pub(crate) fn observed(auth: &Value) -> Option<Self> {
        if auth["running"] == true {
            return None;
        }
        let store = match auth["stored"].as_bool()? {
            true => Some(name(&auth["username"])??),
            false => None,
        };
        Some(Self {
            store,
            player: name(&auth["player"])?,
        })
    }
    pub(crate) fn active(&self) -> bool {
        self.store.is_some() || self.player.is_some()
    }
    pub(crate) fn verifies_player_signin(&self, auth: &Value) -> bool {
        Self::observed(auth)
            .is_some_and(|after| after.player.is_some() && after.store == self.store)
    }
}

fn apply(
    mode: Mode,
    expected: &Roles,
    observed: impl FnOnce() -> io::Result<Value>,
    assert_scope: impl FnOnce() -> io::Result<()>,
    retire: impl FnOnce() -> io::Result<()>,
    logout: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    if Roles::observed(&observed()?).as_ref() != Some(expected) || !mode.admits(expected) {
        return Err(invalid(
            "The active account changed. Refresh its status before signing out.",
        ));
    }
    assert_scope()?;
    // Changing just the player leaves the Store's device and offline grant
    // intact. Device sign-out retires that grant before the SDK can mutate it.
    if mode == Mode::Device {
        retire()?;
    }
    logout()
}

fn settle(
    mode: Mode,
    expected: &Roles,
    result: io::Result<()>,
    observed: io::Result<Value>,
) -> (Value, io::Result<()>) {
    let auth = observed.unwrap_or_else(|_| json!({"stored":null,"running":false}));
    let result = result.and_then(|_| match Roles::observed(&auth) {
        Some(roles) if mode.verified(expected, &roles) => Ok(()),
        _ => Err(invalid(
            "Sign-out could not be verified. Refresh your account status.",
        )),
    });
    (auth, result)
}

pub(crate) fn run(profile: &Path, mode: Mode, expected: &Roles) -> (Value, io::Result<()>) {
    let owned = (|| -> io::Result<_> {
        let uid = fs::metadata("/proc/self")?.uid();
        let lease = profile_directory(profile, uid)?;
        let _ = Cache::under_lease(profile, &lease)?; // Validate private ownership before SDK admission.
        lease
            .try_lock()
            .map_err(|_| invalid("Finish the active launcher operation before signing out."))?;
        Ok((uid, lease))
    })();
    let (uid, lease) = match owned {
        Ok(owned) => owned,
        Err(e) => return settle(mode, expected, Err(e), core_account::status(profile)),
    };
    let result = (|| -> io::Result<()> {
        let missing =
            || invalid("The active account changed. Refresh its status before signing out.");
        let store = core_account::existing_store(profile, uid)?.ok_or_else(missing)?;
        let stamp = store.metadata()?;
        let backend = core_account::cli(uid)
            .map_err(|_| invalid("The native backend could not be verified."))?;
        let cache = Cache::under_lease(profile, &lease)?;
        apply(
            mode,
            expected,
            || core_account::status(profile),
            || {
                core_entitlements::lease_owner(profile, &lease).map_err(|_| missing())?;
                let current = core_account::existing_store(profile, uid)?
                    .ok_or_else(missing)?
                    .metadata()?;
                if (current.dev(), current.ino()) != (stamp.dev(), stamp.ino()) {
                    return Err(missing());
                }
                Ok(())
            },
            || cache.observe_account(None),
            || {
                let mut command = core_account::portable_command(profile, &backend);
                core_account::read_bounded(command.args(mode.sdk_args()),64*1024,Duration::from_secs(12)).map(|_|()).map_err(|_|{
                invalid("The backend did not confirm sign-out. Refresh your account status before trying again.")
            })
            },
        )
    })();
    // Keep the lease during the fresh passive read, including after a partial
    // failure. A successful exit alone cannot verify the expected role state.
    let settled = settle(mode, expected, result, core_account::status(profile));
    drop(lease);
    settled
}

#[cfg(test)]
#[path = "core_logout_tests.rs"]
mod tests;
