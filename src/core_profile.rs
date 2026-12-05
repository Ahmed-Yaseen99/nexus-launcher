//! Account-bound Xbox presentation data from the existing packaged SDK.
//! This never starts login, changes account roles, or grants Store access.
use crate::core::{invalid, profile_directory};
use crate::core_account;
use serde_json::{json, Value};
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    thread::JoinHandle,
    time::Duration,
};

#[derive(Clone, PartialEq, Eq)]
struct Identity {
    license: Option<String>,
    player: String,
}
fn identity(auth: &Value) -> Option<Identity> {
    let license = (auth["stored"] == true)
        .then(|| auth["username"].as_str().map(str::to_owned))
        .flatten();
    let player = auth["player"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| license.clone())?;
    Some(Identity { license, player })
}
fn query(profile: &Path, license: bool) -> io::Result<Value> {
    let owner = fs::metadata("/proc/self")?.uid();
    let directory = profile_directory(profile, owner)?;
    let cli = core_account::cli(owner)?;
    let mut command = core_account::portable_command(profile, &cli);
    command.args(["profile", "--json"]);
    if license {
        command.arg("--license");
    }
    let raw = core_account::read_bounded(&mut command, 3 * 1024 * 1024, Duration::from_secs(50))?;
    let bound = directory.metadata()?;
    let current = profile_directory(profile, owner)?.metadata()?;
    if (bound.dev(), bound.ino()) != (current.dev(), current.ino()) {
        return Err(invalid("Xbox profile directory changed"));
    }
    let value: Value =
        serde_json::from_slice(&raw).map_err(|_| invalid("Invalid Xbox profile reply"))?;
    if value["schema"] != 1 {
        return Err(invalid("Unsupported Xbox profile reply"));
    }
    Ok(value)
}
fn picture(value: &Value) -> Value {
    value["gamerpicDataUrl"]
        .as_str()
        .filter(|s| {
            s.len() <= 2_800_000
                && [
                    "data:image/png;base64,",
                    "data:image/jpeg;base64,",
                    "data:image/webp;base64,",
                ]
                .iter()
                .any(|prefix| s.starts_with(prefix))
        })
        .map(Value::from)
        .unwrap_or(Value::Null)
}
fn display(profile: &Path, expected: &Identity) -> io::Result<Value> {
    let view = query(profile, false)?;
    if view["account"].as_str() != Some(expected.player.as_str()) {
        return Err(invalid("Xbox profile account changed"));
    }
    let tag = view["gamertag"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
        .ok_or_else(|| invalid("Invalid Xbox gamertag"))?;
    let mut data = json!({"gamertag":tag,"avatarDataUrl":picture(&view),"subscription":view["subscription"],"profileStatus":"ready"});
    if expected
        .license
        .as_deref()
        .is_some_and(|s| s != expected.player)
    {
        if let Ok(license) = query(profile, true) {
            if license["account"].as_str() == expected.license.as_deref() {
                data["licenseAvatarDataUrl"] = picture(&license);
                data["subscription"] = license["subscription"].clone();
            }
        }
    }
    if identity(&core_account::status(profile)?).as_ref() != Some(expected) {
        return Err(invalid("Xbox profile account changed"));
    }
    Ok(data)
}
#[derive(Default)]
pub(crate) struct Profiles {
    current: Option<Identity>,
    requested: bool,
    apply: bool,
    cached: Option<Value>,
    worker: Option<(Identity, JoinHandle<io::Result<Value>>)>,
}
impl Profiles {
    pub(crate) fn refresh(&mut self) {
        if self.worker.is_none() {
            self.requested = false;
        }
    }
    pub(crate) fn poll(&mut self, profile: &Path, auth: &mut Value) -> bool {
        let current = identity(auth);
        if self.current != current {
            self.current = current.clone();
            self.cached = None;
            self.requested = false;
        }
        let mut changed = false;
        if self
            .worker
            .as_ref()
            .is_some_and(|(_, job)| job.is_finished())
        {
            let (owner, job) = self.worker.take().unwrap();
            if Some(&owner) == current.as_ref() {
                match job.join().ok().and_then(Result::ok) {
                    Some(value) => {
                        self.cached = Some(value);
                        self.requested = true;
                        self.apply = true;
                    }
                    None => {
                        auth["profileStatus"] = "unavailable".into();
                        self.requested = true;
                        changed = true;
                    }
                }
            }
        }
        if let Some(value) = self.cached.as_ref() {
            if self.apply || auth["gamertag"].is_null() {
                for (key, value) in value.as_object().unwrap() {
                    auth[key] = value.clone();
                }
                self.apply = false;
                changed = true;
            }
        }
        if !self.requested && self.worker.is_none() {
            if let Some(owner) = current {
                let path: PathBuf = profile.to_owned();
                let captured = owner.clone();
                self.worker = Some((owner, std::thread::spawn(move || display(&path, &captured))));
                self.requested = true;
                auth["profileStatus"] = "loading".into();
                changed = true;
            }
        }
        changed
    }
}
impl Drop for Profiles {
    fn drop(&mut self) {
        // Let this owned, bounded SDK read finish before the Core exits.
        if let Some((_, worker)) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
