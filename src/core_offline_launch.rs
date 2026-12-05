//! Select cached launch inputs without treating a local cache as a license.
//! The verified SDK authenticates its stored lease and alone enables identity reuse.
use crate::{
    core::invalid,
    core_connectivity::LaunchNetwork,
    core_offline_cache::{Cache, Generation},
    core_offline_status as offline_status,
};
use serde_json::Value;
use std::{fs::File, io, path::Path, process::Command, sync::atomic::AtomicBool, time::Duration};

#[derive(Default)]
pub(crate) struct Access {
    offline: bool,
    cache: Option<Bound>,
}
struct Bound {
    generation: Generation,
    store: String,
    player: String,
    key: String,
}

pub(crate) fn missing_lease() -> io::Error {
    io::Error::new(io::ErrorKind::NetworkUnreachable,
        "There is no offline license cache for this Store account. Set this device as your offline PC and launch the game once while online.")
}
fn player<'a>(auth: &'a Value, store: &'a str) -> &'a str {
    auth["player"].as_str().unwrap_or(store)
}

impl Access {
    pub(crate) fn prepare(
        network: LaunchNetwork,
        runtime_supports: bool,
        auth: &Value,
        profile: &Path,
        lease: &File,
        backend: &File,
        cancel: &AtomicBool,
    ) -> io::Result<Self> {
        let cache = Cache::under_lease(profile, lease)?;
        Self::select(network, runtime_supports, auth, &cache, |store| {
            offline_status::read_under_lease(
                profile,
                lease,
                store,
                backend,
                cancel,
                Duration::from_secs(8),
            )
            .map(|result| result["enabled"] == true)
        })
    }
    fn select(
        network: LaunchNetwork,
        runtime_supports: bool,
        auth: &Value,
        cache: &Cache<'_>,
        designation: impl FnOnce(&str) -> io::Result<bool>,
    ) -> io::Result<Self> {
        if network == LaunchNetwork::Unknown {
            return Ok(Self::default());
        }
        let offline = network == LaunchNetwork::Offline;
        if !runtime_supports {
            if offline {
                return Err(invalid(
                    "Offline play requires a compatible managed Nexus runtime",
                ));
            }
            return Ok(Self::default());
        }
        let store = offline_status::owner(auth)
            .ok_or_else(|| invalid("Sign in with your Store account before playing"))?;
        let generation = if offline {
            cache.attached(store)?.ok_or_else(missing_lease)?
        } else {
            match designation(store) {
                Ok(true) => cache.prepare_online(store)?,
                Ok(false) => {
                    cache.observe_designation(store, false)?;
                    return Ok(Self::default());
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                // Do not obstruct an ordinary online launch if the optional
                // designation endpoint was unavailable. No cache is passed.
                Err(_) => return Ok(Self::default()),
            }
        };
        let player = player(auth, store);
        let key = generation.identity_key(player)?;
        Ok(Self {
            offline,
            cache: Some(Bound {
                generation,
                store: store.into(),
                player: player.into(),
                key,
            }),
        })
    }
    pub(crate) fn online_services(&self) -> bool {
        !self.offline
    }
    pub(crate) fn recheck(&self, profile: &Path, lease: &File) -> io::Result<()> {
        let Some(bound) = &self.cache else {
            return Ok(());
        };
        let auth = crate::core_account::status(profile)?;
        self.verify(&Cache::under_lease(profile, lease)?, &auth, bound)
    }
    fn verify(&self, cache: &Cache<'_>, auth: &Value, bound: &Bound) -> io::Result<()> {
        let current = offline_status::owner(auth);
        if current != Some(bound.store.as_str())
            || player(auth, &bound.store) != bound.player
            || !cache
                .attached(&bound.store)?
                .is_some_and(|current| bound.generation.same(&current))
        {
            return Err(invalid(
                "The offline cache or account changed during game preparation. Try again.",
            ));
        }
        Ok(())
    }
    pub(crate) fn apply(&self, command: &mut Command) {
        // The launcher cannot assert an SDK license decision or a cached
        // identity mode, even if an inherited environment tried to do so.
        for name in [
            "XODUS_FORCE_OFFLINE",
            "XODUS_OFFLINE_IDENTITY",
            "XODUS_ACCOUNT_HASH",
        ] {
            command.env_remove(name);
        }
        if let Some(bound) = &self.cache {
            command
                .arg("--license-cache")
                .arg(bound.generation.licence_folder())
                .env("XODUS_ACCOUNT_HASH", &bound.key);
            if self.offline {
                command.arg("--offline").env("XODUS_FORCE_OFFLINE", "1");
            }
        }
    }
}

#[cfg(test)]
#[path = "core_offline_launch_tests.rs"]
mod tests;
