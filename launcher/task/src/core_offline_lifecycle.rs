//! Invalidate local offline access after verified account changes, and schedule
//! one passive designation read on return to Microsoft's sign-in hosts.
use crate::{core::profile_directory, core_offline_cache::Cache, core_offline_status};
use serde_json::Value;
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::Path,
    time::{Duration, Instant},
};

#[derive(PartialEq, Eq)]
enum Owner {
    Store(String),
    None,
}

#[derive(Default)]
pub(crate) struct AccountChanges {
    pending: Option<Owner>,
    retry_at: Option<Instant>,
}

impl AccountChanges {
    pub(crate) fn observe(&mut self, auth: &Value) {
        if auth["running"] == true {
            return;
        }
        let owner = if let Some(store) = core_offline_status::owner(auth) {
            Owner::Store(store.trim().to_lowercase())
        } else if auth["stored"] == false {
            Owner::None
        } else {
            // A failed local read is not a sign-out.
            return;
        };
        // If a lease is busy through more than one verified account state,
        // never keep an older generation merely because its owner came back.
        self.pending = Some(match self.pending.take() {
            Some(previous) if previous != owner => Owner::None,
            _ => owner,
        });
        self.retry_at = Some(Instant::now());
    }

    pub(crate) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn settle(&mut self, profile: &Path) {
        let Some(owner) = self.pending.as_ref() else {
            return;
        };
        if self.retry_at.is_none_or(|at| Instant::now() < at) {
            return;
        }
        self.retry_at = None;
        let result = (|| -> io::Result<()> {
            let uid = fs::metadata("/proc/self")?.uid();
            let lease = match profile_directory(profile, uid) {
                Ok(lease) => lease,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e),
            };
            lease.try_lock().map_err(io::Error::from)?;
            let cache = Cache::under_lease(profile, &lease)?;
            cache.observe_account(match owner {
                Owner::Store(store) => Some(store),
                Owner::None => None,
            })
        })();
        match result {
            Ok(()) => self.pending = None,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                self.retry_at = Some(Instant::now() + Duration::from_millis(400));
            }
            // No repeated disk churn for corrupt local data. Keep the offline
            // path blocked until the user refreshes a verified account again.
            Err(_) => (),
        }
    }
}

#[derive(Default)]
pub(crate) struct Reconnect {
    online: bool,
    pending: bool,
}

impl Reconnect {
    pub(crate) fn observe(&mut self, online: bool) {
        if online && !self.online {
            self.pending = true;
        }
        self.online = online;
    }
    pub(crate) fn take<'a>(&mut self, idle: bool, auth: &'a Value) -> Option<&'a str> {
        if !self.online || !self.pending || !idle {
            return None;
        }
        let account = core_offline_status::owner(auth)?;
        self.pending = false;
        Some(account)
    }
}

#[cfg(test)]
#[path = "core_offline_lifecycle_tests.rs"]
mod tests;
