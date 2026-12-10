//! Private native adapter from the Xodus launch image to managed Proton.
//! The Core will supply verified, captured paths. This can also be compiled as
//! a standalone Rust executable for an isolated launcher/backend probe.
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

pub(crate) const VERBOSE_ENV: &str = "NEXUS_VERBOSE_LOGS";
// Input-only alias for existing shell scripts. Never propagate it to children.
const LEGACY_VERBOSE_ENV: &str = "XODUS_NEXUS_VERBOSE_LOGS";
// Only the isolated runner uses environment instead of the private shared plan.
pub(crate) const ISOLATED_VERBOSE_ENV: &str = "NEXUS_RUST_ISOLATED_VERBOSE_LOGS";

pub(crate) fn verbose_override() -> bool {
    verbose_from(|name| std::env::var_os(name))
}

fn verbose_from(get: impl Fn(&str) -> Option<OsString>) -> bool {
    get(VERBOSE_ENV).or_else(|| get(LEGACY_VERBOSE_ENV)).as_deref() == Some(OsStr::new("1"))
}

fn game_logging(command: &mut Command, verbose: bool) {
    command.env_remove(ISOLATED_VERBOSE_ENV).env_remove(LEGACY_VERBOSE_ENV);
    if verbose {
        command.env(VERBOSE_ENV, "1");
    } else {
        command
            .env_remove(VERBOSE_ENV)
            .env("WINEDEBUG", "-fixme")
            .env("VKD3D_DEBUG", "warn")
            .env("VKD3D_SHADER_DEBUG", "warn");
    }
}

fn unsafe_context() -> io::Error {
    io::Error::other("Invalid private Proton session context")
}

struct Runner {
    proton: PathBuf,
    files: PathBuf,
    compat: PathBuf,
    home: PathBuf,
    shared: Option<crate::play_context::Shared>,
}

impl Runner {
    fn from_environment() -> io::Result<Self> {
        if let Some(path) = std::env::var_os("NEXUS_RUST_SESSION_CONTEXT") {
            let plan = crate::play_context::Shared::read(Path::new(&path))?;
            return Ok(Self {
                proton: plan.root.join("proton"),
                files: plan.root.join("files"),
                compat: plan.compat.clone(),
                home: plan.home.clone(),
                shared: Some(plan),
            });
        }
        let path = |key| {
            std::env::var_os(key)
                .map(PathBuf::from)
                .ok_or_else(unsafe_context)
        };
        let runtime = path("NEXUS_RUST_PROTON_ROOT")?;
        let compat = path("NEXUS_RUST_COMPAT_ROOT")?;
        let home = path("NEXUS_RUST_PLAY_HOME")?;
        let uid = std::fs::metadata("/proc/self")?.uid();
        for dir in [&runtime, &compat, &home] {
            let info = std::fs::symlink_metadata(dir)?;
            if !info.is_dir()
                || dir.canonicalize()? != *dir
                || info.uid() != uid
                || info.mode() & 0o022 != 0
            {
                return Err(unsafe_context());
            }
        }
        let profile = compat.parent().ok_or_else(unsafe_context)?;
        let owned_profile = if crate::app_paths::APPIMAGE && !cfg!(test) {
            crate::app_paths::open_profile(profile, uid, false).is_ok()
        } else {
            crate::app_paths::source_profile(profile).is_ok()
        };
        if !owned_profile
            || home != compat.join("home")
            || std::fs::metadata(&compat)?.mode() & 0o077 != 0
        {
            return Err(unsafe_context());
        }
        let proton = runtime.join("proton");
        let files = runtime.join("files");
        for binary in [&proton, &files.join("bin/wineserver")] {
            let meta = std::fs::symlink_metadata(binary)?;
            if !meta.is_file()
                || binary.canonicalize()? != *binary
                || meta.uid() != uid
                || meta.mode() & 0o022 != 0
                || meta.mode() & 0o111 == 0
            {
                return Err(unsafe_context());
            }
        }
        Ok(Self {
            proton,
            files,
            compat,
            home,
            shared: None,
        })
    }

    fn prefix(&self) -> PathBuf {
        self.compat.join("pfx")
    }

    fn environment(&self, command: &mut Command) -> io::Result<()> {
        if let Some(plan) = &self.shared {
            return plan.environment(command);
        }
        let libs = ["x86_64-linux-gnu", "aarch64-linux-gnu", "i386-linux-gnu"]
            .map(|s| self.files.join("lib").join(s));
        let dlls = [self.files.join("lib/vkd3d"), self.files.join("lib/wine")];
        let gst = libs.each_ref().map(|lib| lib.join("gstreamer-1.0"));
        command
            .env("HOME", &self.home)
            .env("WINEPREFIX", self.prefix())
            .env("WINEARCH", "win64")
            .env("PATH", "/usr/bin:/bin")
            .env(
                "LD_LIBRARY_PATH",
                std::env::join_paths(libs).map_err(|_| unsafe_context())?,
            )
            .env(
                "WINEDLLPATH",
                std::env::join_paths(dlls).map_err(|_| unsafe_context())?,
            )
            .env("ESPEAK_DATA_PATH", self.files.join("share"))
            .env(
                "GST_PLUGIN_SYSTEM_PATH_1_0",
                std::env::join_paths(gst).map_err(|_| unsafe_context())?,
            )
            .env("GST_PLUGIN_PATH_1_0", "")
            .env("WINE_GST_REGISTRY_DIR", self.compat.join("gstreamer-1.0"))
            .env(
                "MEDIACONV_BLANK_VIDEO_FILE",
                self.files.join("share/media/blank.mkv"),
            )
            .env(
                "MEDIACONV_BLANK_AUDIO_FILE",
                self.files.join("share/media/blank.ptna"),
            )
            .env("PYTHONDONTWRITEBYTECODE", "1");
        Ok(())
    }

    fn wine_server(&self, argument: &str) -> io::Result<ExitStatus> {
        let pfx = self.prefix();
        let info = std::fs::symlink_metadata(&pfx)?;
        if !info.is_dir()
            || pfx.canonicalize()? != pfx
            || info.uid() != std::fs::metadata(&self.compat)?.uid()
        {
            return Err(unsafe_context());
        }
        let mut command = Command::new(self.files.join("bin/wineserver"));
        command.env_clear().stdin(Stdio::null()).arg(argument);
        self.environment(&mut command)?;
        command.status()
    }

    fn launch(&self, mut args: impl Iterator<Item = OsString>) -> io::Result<ExitStatus> {
        let first = args.next().ok_or_else(unsafe_context)?;
        let tools = self.shared.as_ref().and_then(|plan| plan.tools.as_ref());
        let exe = game_entry_argument(first, &self.files, tools);
        let mut game_args = vec![OsString::from("run"), exe];
        game_args.extend(args);
        let overlay = self
            .shared
            .as_ref()
            .and_then(|plan| {
                plan.steam
                    .as_ref()
                    .map(|steam| steam.overlay_libraries(&plan.home))
            })
            .unwrap_or_default();
        let mut command = if let Some(tools) = tools {
            tools.command(&self.proton, game_args, &overlay)
        } else {
            let mut command = Command::new(&self.proton);
            command.args(game_args);
            command
        };
        self.environment(&mut command)?;
        let verbose = self.shared.as_ref().map_or_else(
            || std::env::var_os(ISOLATED_VERBOSE_ENV).as_deref() == Some(OsStr::new("1")),
            |plan| plan.verbose_logs,
        );
        game_logging(&mut command, verbose);
        if let Some(shared) = &self.shared {
            if let Some(locale) = &shared.locale {
                locale.apply(&mut command)?;
            }
            if let Some(tools) = tools {
                if let Some(steam) = &shared.steam {
                    steam.identity_environment(&mut command);
                }
                tools.apply_environment(&mut command);
            } else {
                shared.game_environment(&mut command);
            }
        }
        if self.shared.is_none() {
            command
                .env("STEAM_COMPAT_DATA_PATH", &self.compat)
                .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", self.home.join("steam"))
                .env("STEAM_COMPAT_SHADER_PATH", self.compat.join("shadercache"))
                .env_remove("STEAM_COMPAT_INSTALL_PATH")
                .env_remove("STEAM_COMPAT_LIBRARY_PATHS")
                .env("UMU_ID", "xodus-nexus")
                .env("UMU_USE_STEAM", "0")
                .env(
                    "WINEDLLOVERRIDES",
                    "dxgi=n;d3d11=n;d3d10core=n;d3d9=n;d3d12=n;d3d12core=n",
                );
        }
        let shader_limit = self.shared.as_ref().map_or_else(
            || {
                std::env::var(crate::shader_cache::ISOLATED_ENV)
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .and_then(crate::shader_cache::Limit::from_gib)
                    .unwrap_or_default()
            },
            |plan| plan.shader_limit,
        );
        crate::shader_cache::game_environment(&mut command, &self.compat, shader_limit)?;
        let finish = |result: ExitStatus| {
            if !self.prefix().exists() {
                return Ok(result);
            }
            let wait = self.wine_server("-w")?;
            Ok(if result.success() { wait } else { result })
        };
        if verbose {
            finish(command.status()?)
        } else {
            crate::play_log::quiet(command, finish)
        }
    }
}

fn game_entry_argument(
    first: OsString,
    files: &Path,
    tools: Option<&crate::game_tools::Captured>,
) -> OsString {
    if !first.as_bytes().starts_with(b"/") {
        return first;
    }
    // UMU selects its Windows process launcher only for Unix paths. This lets
    // Proton handle the original BattlEye launcher before it starts a service.
    // Leave the established route alone for other games and older runtimes.
    if tools.is_some_and(|tools| {
        let env = &tools.environment;
        env.get("UMU_USE_STEAM").map(String::as_str) != Some("1")
            && env.get("PROTON_BATTLEYE_RUNTIME").is_some_and(|path| {
                let path = Path::new(path);
                path.is_absolute() && path.join("BEClient_x64.so").is_file()
            })
            && ["lib", "lib64"].iter().any(|lib| {
                files.join(lib).join("wine/x86_64-windows/umu.exe").is_file()
            })
    }) {
        return first;
    }
    let mut mapped = OsString::from("Z:");
    mapped.push(first);
    mapped
}

fn run() -> io::Result<ExitStatus> {
    let runner = Runner::from_environment()?;
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == OsStr::new("--nexus-stop-prefix") {
        runner.wine_server("-k")
    } else if args.len() == 1 && args[0] == OsStr::new("--nexus-wait-prefix") {
        runner.wine_server("-w")
    } else {
        runner.launch(args.into_iter())
    }
}

pub(crate) const ENTRY: &str = "nexus-rust-proton-runner";

pub(crate) fn entry() -> i32 {
    match run() {
        Ok(status) => status.code().unwrap_or(1),
        Err(_) => {
            eprintln!("Private Proton adapter could not continue.");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_alias_is_input_only_and_canonical_has_priority() {
        assert!(verbose_from(|key| (key == LEGACY_VERBOSE_ENV).then(|| "1".into())));
        assert!(!verbose_from(|key| Some(if key == VERBOSE_ENV { "0" } else { "1" }.into())));
        let mut cmd=Command::new("/unused");
        game_logging(&mut cmd,true);
        let env: std::collections::HashMap<_,_> = cmd.get_envs().collect();
        assert_eq!(env.get(OsStr::new(VERBOSE_ENV)), Some(&Some(OsStr::new("1"))));
        assert_eq!(env.get(OsStr::new(LEGACY_VERBOSE_ENV)), Some(&None));
    }

    #[test]
    fn captured_tools_affect_only_game_not_wait_or_stop_helpers() {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let slot = tempfile::Builder::new()
            .prefix("runner-tools-check-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let root = slot.path().join("runtime");
        let compat = slot.path().join("compat");
        let home = slot.path().join("home");
        let profile = slot.path().join("service");
        for path in [
            root.join("files/bin"),
            compat.join("pfx"),
            home.clone(),
            profile.clone(),
        ] {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path)
                .unwrap();
        }
        let proton = root.join("proton");
        let server = root.join("files/bin/wineserver");
        std::fs::write(&proton,"#!/bin/sh\nprintf '%s\\n' \"$TRACE\" \"$TOOL_LAYER\" \"$SteamGameId\" \"$@\" \"$WINEUSERLOCALE\" \"$XODUS_PACKAGE_LOCALE\" \"$LC_ALL\" \"$PATH\" > \"$WINEPREFIX/game-observed\"\n").unwrap();
        std::fs::write(&server,"#!/bin/sh\nprintf '%s|%s|%s|%s|%s|%s\\n' \"$1\" \"${TRACE-unset}\" \"${TOOL_LAYER-unset}\" \"$SteamGameId\" \"${WINEUSERLOCALE-unset}\" \"${XODUS_PACKAGE_LOCALE-unset}\" >> \"$WINEPREFIX/helpers-observed\"\n").unwrap();
        for path in [&proton, &server] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let saved = compat.join("pfx/existing-save.dat");
        std::fs::write(&saved, b"keep-existing-save").unwrap();
        let mut plan =
            crate::play_context::Shared::capture(&root, &compat, &home, false, "dxgi=n".into())
                .unwrap();
        plan.steam = Some(
            crate::steam_context::Steam::from_value(
                &serde_json::json!({"environment":{"SteamGameId":"456"},"overlayFiltered":false}),
            )
            .unwrap(),
        );
        plan.tools=Some(crate::game_tools::Options::parse(&serde_json::json!({"launchOptions":"TRACE=game-only /usr/bin/env TOOL_LAYER=custom %command% '--literal=$HOME'"})).unwrap().capture(slot.path(),false).unwrap());
        plan.locale = Some(crate::game_locale::Captured::capture("zh-Hant").unwrap());
        let private = crate::play_context::create_runner_directory(&profile).unwrap();
        let file = private.path().join("session.json");
        plan.write(&file).unwrap();
        let plan = crate::play_context::Shared::read(&file).unwrap();
        let runner = Runner {
            proton,
            files: root.join("files"),
            compat: compat.clone(),
            home,
            shared: Some(plan),
        };
        assert!(runner
            .launch(
                vec![
                    OsString::from("/fixture/game.exe"),
                    OsString::from("original-arg")
                ]
                .into_iter()
            )
            .unwrap()
            .success());
        assert!(runner.wine_server("-k").unwrap().success());
        let observed = std::fs::read_to_string(compat.join("pfx/game-observed")).unwrap();
        assert!(observed.starts_with(
            "game-only\ncustom\n456\nrun\nZ:/fixture/game.exe\noriginal-arg\n--literal=$HOME\nzh-TW\nzh-Hant\nzh_TW.UTF-8\n"
        ));
        assert!(observed.contains(&format!("{}/files/bin:", root.display())));
        assert_eq!(
            std::fs::read_to_string(compat.join("pfx/helpers-observed")).unwrap(),
            "-w|unset|unset|0|unset|unset\n-k|unset|unset|0|unset|unset\n"
        );
        assert_eq!(std::fs::read(saved).unwrap(), b"keep-existing-save");
    }
    #[test]
    fn only_unix_absolute_paths_map_to_z_drive() {
        assert_eq!(
            game_entry_argument("/path with spaces/game.exe".into(), Path::new("/unused"), None),
            "Z:/path with spaces/game.exe"
        );
        assert_eq!(
            game_entry_argument("C:\\game.exe".into(), Path::new("/unused"), None),
            "C:\\game.exe"
        );
    }

    #[test]
    fn configured_battleye_keeps_unix_entry_only_with_umu_available() {
        let dir = tempfile::tempdir().unwrap();
        let files = dir.path().join("files");
        let umu = files.join("lib/wine/x86_64-windows/umu.exe");
        let client = dir.path().join("BattlEye Runtime");
        std::fs::create_dir_all(umu.parent().unwrap()).unwrap();
        std::fs::create_dir(&client).unwrap();
        let mut tools = crate::game_tools::Options::parse(&serde_json::json!({
            "launchOptions": format!("PROTON_BATTLEYE_RUNTIME=\"{}\" %command%", client.display())
        }))
        .unwrap()
        .capture(dir.path(), false)
        .unwrap();
        let entry = "/fixture paths/game.exe";
        let mapped = "Z:/fixture paths/game.exe";
        let observe = |tools: &crate::game_tools::Captured| {
            game_entry_argument(entry.into(), &files, Some(tools))
        };
        assert_eq!(observe(&tools), mapped);
        std::fs::write(&umu, b"inert umu fixture").unwrap();
        assert_eq!(observe(&tools), mapped);
        std::fs::write(client.join("BEClient_x64.so"), b"inert client fixture").unwrap();
        assert_eq!(observe(&tools), entry);
        assert_eq!(
            game_entry_argument("C:\\fixture\\game.exe".into(), &files, Some(&tools)),
            "C:\\fixture\\game.exe"
        );
        tools.environment.insert("UMU_USE_STEAM".into(), "1".into());
        assert_eq!(observe(&tools), mapped);
        tools.environment.remove("UMU_USE_STEAM");
        tools.environment.insert("PROTON_BATTLEYE_RUNTIME".into(), String::new());
        assert_eq!(observe(&tools), mapped);
    }
}
