//! The original bounded Steam identity/controller context. No executable,
//! preload, display, credential or arbitrary environment paths are accepted.
use serde_json::{json, Value};
use std::{collections::BTreeMap, io, path::Path, process::Command};
const NAMES: &[&str] = &[
    "SteamAppId",
    "SteamGameId",
    "SteamOverlayGameId",
    "STEAM_COMPAT_APP_ID",
    "SDL_GAMECONTROLLERCONFIG",
    "SDL_GAMECONTROLLER_IGNORE_DEVICES",
    "SDL_GAMECONTROLLER_IGNORE_DEVICES_EXCEPT",
    "SDL_GAMECONTROLLER_ALLOW_STEAM_VIRTUAL_GAMEPAD",
    "SteamVirtualGamepadInfo",
    "SteamVirtualGamepadInfo_Proton",
];
const FILTERED: &str = "NEXUS_STEAM_OVERLAY_FILTERED";
// Read only for already-generated launchers. New wrappers emit FILTERED.
const LEGACY_FILTERED: &str = "XODUS_NEXUS_STEAM_OVERLAY_FILTERED";
#[derive(Clone)]
pub(crate) struct Steam {
    environment: BTreeMap<String, String>,
    filtered: bool,
}
fn bad() -> io::Error {
    io::Error::other("Invalid Steam controller launch context")
}
impl Steam {
    fn capture(get: impl Fn(&str) -> Option<String>) -> io::Result<Option<Self>> {
        let Some(game) = get("SteamGameId").filter(|s| {
            !s.starts_with('0')
                && s.len() <= 20
                && !s.is_empty()
                && s.bytes().all(|c| c.is_ascii_digit())
                && s.parse::<u64>().is_ok_and(|v| v > 0)
        }) else {
            return Ok(None);
        };
        let mut environment = BTreeMap::new();
        environment.insert("SteamGameId".into(), game);
        for name in NAMES {
            if let Some(value) = get(name) {
                if value.len() > 32768
                    || value.contains('\0')
                    || *name != "SDL_GAMECONTROLLERCONFIG"
                        && (value.contains('\r') || value.contains('\n'))
                {
                    return Err(bad());
                }
                if matches!(
                    *name,
                    "SteamAppId" | "SteamOverlayGameId" | "STEAM_COMPAT_APP_ID"
                ) && (value.is_empty()
                    || value.len() > 20
                    || !value.bytes().all(|c| c.is_ascii_digit()))
                {
                    return Err(bad());
                }
                environment.insert((*name).to_owned(), value);
            }
        }
        Ok(Some(Self {
            environment,
            filtered: get(FILTERED).or_else(|| get(LEGACY_FILTERED)).as_deref() == Some("1"),
        }))
    }
    pub fn current() -> io::Result<Option<Self>> {
        if std::env::var_os("NEXUS_RUST_STEAM_CONTEXT_INVALID").is_some() {
            return Err(bad());
        }
        Self::capture(|name| std::env::var(name).ok())
    }
    pub fn game_id(&self) -> &str {
        self.environment
            .get("SteamGameId")
            .map(String::as_str)
            .unwrap_or_default()
    }
    pub fn value(&self) -> Value {
        json!({"environment":self.environment,"overlayFiltered":self.filtered})
    }
    pub fn from_value(value: &Value) -> io::Result<Self> {
        let object = value
            .as_object()
            .filter(|o| {
                o.len() == 2 && o.contains_key("environment") && o.contains_key("overlayFiltered")
            })
            .ok_or_else(bad)?;
        let _ = object;
        let environment = value["environment"]
            .as_object()
            .filter(|o| {
                o.keys().all(|k| NAMES.contains(&k.as_str())) && o.values().all(Value::is_string)
            })
            .ok_or_else(bad)?;
        let filtered = value["overlayFiltered"].as_bool().ok_or_else(bad)?;
        Self::capture(|name| {
            if name == FILTERED {
                Some(if filtered { "1" } else { "0" }.into())
            } else {
                environment.get(name)?.as_str().map(str::to_owned)
            }
        })?
        .ok_or_else(bad)
    }
    pub fn identity_environment(&self, command: &mut Command) {
        command.envs(&self.environment);
    }
    pub fn overlay_libraries(&self, home: &Path) -> Vec<std::path::PathBuf> {
        if !self.filtered {
            return Vec::new();
        }
        // A handoff may report filtering, never an executable/library path.
        let root = home.join(".steam/root");
        for pair in [["steamrt64", "steamrt32"], ["ubuntu12_64", "ubuntu12_32"]] {
            let paths = pair.map(|dir| root.join(dir).join("gameoverlayrenderer.so"));
            if paths.iter().all(|p| {
                std::fs::metadata(p).is_ok_and(|m| m.is_file()) && std::fs::File::open(p).is_ok()
            }) {
                return paths.into_iter().collect();
            }
        }
        Vec::new()
    }
    pub fn game_environment(&self, command: &mut Command, home: &Path) {
        self.identity_environment(command);
        let libraries = self.overlay_libraries(home);
        if !libraries.is_empty() {
            if let Ok(value) = std::env::join_paths(libraries) {
                command.env("LD_PRELOAD", value);
            }
        }
    }
}
/// Capture from the launcher's own startup only. Authentication/services still
/// use their existing env_clear commands and never receive game overlay libs.
pub(crate) fn forward(command: &mut Command) {
    match Steam::current() {
        Ok(Some(context)) => {
            command.envs(context.environment);
            if context.filtered {
                command.env(FILTERED, "1");
            }
        }
        Ok(None) => (),
        Err(_) => {
            command.env("NEXUS_RUST_STEAM_CONTEXT_INVALID", "1");
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canonical_steam_overlay_marker_has_priority_over_legacy_input() {
        let legacy = |name: &str| match name {
            "SteamGameId" => Some("123".into()),
            LEGACY_FILTERED => Some("1".into()),
            _=>None,
        };
        assert!(Steam::capture(legacy).unwrap().unwrap().filtered);
        let capture=Steam::capture(|name| if name==FILTERED {Some("0".into())}else{legacy(name)});
        assert!(!capture.unwrap().unwrap().filtered);
    }
    #[test]
    fn only_own_valid_steam_identity_and_bounded_controller_values_cross() {
        assert!(Steam::capture(|name| if name == FILTERED {
            Some("1".into())
        } else {
            None
        })
        .unwrap()
        .is_none());
        let value = json!({"environment":{"SteamGameId":"456","SteamAppId":"0","SDL_GAMECONTROLLERCONFIG":"device,name,\nbuttons","SDL_GAMECONTROLLER_IGNORE_DEVICES":""},"overlayFiltered":true});
        let context = Steam::from_value(&value).unwrap();
        assert_eq!(context.value(), value);
        let mut injected = value.clone();
        injected["environment"]["LD_PRELOAD"] = "/request/library.so".into();
        assert!(Steam::from_value(&injected).is_err());
        let mut invalid = value;
        invalid["environment"]["SteamGameId"] = "18446744073709551616".into();
        assert!(Steam::from_value(&invalid).is_err());
    }
}
