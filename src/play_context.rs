//! Captured, private handoff from Core to its SDK-invoked native runner.
//! No family pointers are followed by the runner or by Stop.
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
};
fn bad() -> io::Error {
    io::Error::other("The captured game session context is unavailable")
}
#[derive(Clone)]
pub(crate) struct Shared {
    schema: u32,
    pub root: PathBuf,
    pub compat: PathBuf,
    pub home: PathBuf,
    proton: String,
    wineserver: String,
    pub host_libraries: bool,
    pub wine_overrides: String,
    pub steam: Option<crate::steam_context::Steam>,
    pub tools: Option<crate::game_tools::Captured>,
    pub locale: Option<crate::game_locale::Captured>,
    pub verbose_logs: bool,
    pub shader_limit: crate::shader_cache::Limit,
}
fn digest(path: &Path, owner: u32) -> io::Result<String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
        .open(path)?;
    let info = file.metadata()?;
    if !info.is_file()
        || info.uid() != owner
        || info.mode() & 0o022 != 0
        || info.mode() & 0o111 == 0
        || info.len() > 64 * 1024 * 1024
        || path.canonicalize()? != path
    {
        return Err(bad());
    }
    let mut hasher = Sha256::new();
    let mut bytes = [0; 65536];
    let mut total = 0;
    loop {
        let count = file.read(&mut bytes)?;
        if count == 0 {
            break;
        }
        total += count;
        if total > 64 * 1024 * 1024 {
            return Err(bad());
        }
        hasher.update(&bytes[..count]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}
fn owned_directory(path: &Path, owner: u32, private: bool, canonical: bool) -> io::Result<()> {
    if !path.is_absolute()
        || path.components().any(|c| {
            !matches!(
                c,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            )
        })
    {
        return Err(bad());
    }
    let info = if canonical {
        fs::symlink_metadata(path)?
    } else {
        fs::metadata(path)?
    };
    if !info.is_dir()
        || info.uid() != owner
        || info.mode() & (if private { 0o077 } else { 0o022 }) != 0
        || canonical && path.canonicalize()? != path
    {
        return Err(bad());
    }
    Ok(())
}
pub(crate) fn validate_home(home: &Path) -> io::Result<()> {
    let owner = fs::metadata("/proc/self")?.uid();
    if owned_directory(home, owner, false, false).is_ok() { return Ok(()); }
    if !home.is_absolute() || home.components().skip(1).any(|p| !matches!(p, std::path::Component::Normal(_))) {
        return Err(bad());
    }
    // Keep an ordinary existing HOME alias unchanged. The compatibility
    // allowance, however, requires an anchored path, not a mutable alias.
    let info = fs::symlink_metadata(home)?;
    crate::core::check_game_data_container(home, &info, owner)
}
impl Shared {
    /// Called only AFTER full runtime verification and the prefix lease. Keep
    /// HOME exactly as the original desktop used it, including a legitimate
    /// home alias; canonicalizing HOME would change Windows user-folder links.
    pub fn capture(
        root: &Path,
        compat: &Path,
        home: &Path,
        host_libraries: bool,
        wine_overrides: String,
    ) -> io::Result<Self> {
        let owner = fs::metadata("/proc/self")?.uid();
        owned_directory(root, owner, false, true)?;
        owned_directory(compat, owner, true, true)?;
        validate_home(home)?;
        Ok(Self {
            schema: 1,
            root: root.into(),
            compat: compat.into(),
            home: home.into(),
            proton: digest(&root.join("proton"), owner)?,
            wineserver: digest(&root.join("files/bin/wineserver"), owner)?,
            host_libraries,
            wine_overrides,
            steam: None,
            tools: None,
            locale: None,
            verbose_logs: false,
            shader_limit: Default::default(),
        })
    }
    pub fn verify(&self) -> io::Result<()> {
        let owner = fs::metadata("/proc/self")?.uid();
        if self.schema != 1
            || self.wine_overrides.len() > 1024
            || self.wine_overrides.chars().any(char::is_control)
        {
            return Err(bad());
        }
        owned_directory(&self.root, owner, false, true)?;
        owned_directory(&self.compat, owner, true, true)?;
        validate_home(&self.home)?;
        if digest(&self.root.join("proton"), owner)? != self.proton
            || digest(&self.root.join("files/bin/wineserver"), owner)? != self.wineserver
        {
            return Err(bad());
        }
        Ok(())
    }
    /// Pin the exact captured server inode for prerequisite cleanup, even if a
    /// family pointer changes. No newly resolved executable may receive Stop.
    pub(crate) fn server_file(&self) -> io::Result<std::fs::File> {
        self.verify()?;
        let mut file = OpenOptions::new().read(true)
            .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
            .open(self.root.join("files/bin/wineserver"))?;
        let info=file.metadata()?;
        if !info.is_file() || info.uid()!=fs::metadata("/proc/self")?.uid() || info.mode()&0o022!=0 || info.len()>64*1024*1024 { return Err(bad()); }
        let mut hash=Sha256::new();let mut buffer=[0u8;65536];let mut count=0;
        loop{let n=file.read(&mut buffer)?;if n==0{break;}count+=n;if count>64*1024*1024{return Err(bad());}hash.update(&buffer[..n]);}
        if format!("{:x}",hash.finalize())!=self.wineserver{return Err(bad());}Ok(file)
    }
    pub fn write(&self, path: &Path) -> io::Result<()> {
        let owner = fs::metadata("/proc/self")?.uid();
        let parent = path.parent().ok_or_else(bad)?;
        private_parent(parent, owner)?;
        let data=serde_json::to_vec(&json!({"schema":self.schema,"root":self.root,"compat":self.compat,"home":self.home,"proton":self.proton,"wineserver":self.wineserver,"hostLibraries":self.host_libraries,"wineOverrides":self.wine_overrides,"steam":self.steam.as_ref().map(|s|s.value()),"tools":self.tools.as_ref().map(|t|t.value()),"locale":self.locale.as_ref().map(|l|l.value()),"verboseLogs":self.verbose_logs,"shaderCacheLimitGiB":self.shader_limit.gib()})).map_err(|_|bad())?;
        if data.len() > 524288 {
            return Err(bad());
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
            .open(path)?;
        file.write_all(&data)?;
        file.sync_all()
    }
    pub fn read(path: &Path) -> io::Result<Self> {
        let owner = fs::metadata("/proc/self")?.uid();
        private_parent(path.parent().ok_or_else(bad)?, owner)?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
            .open(path)?;
        let info = file.metadata()?;
        if !info.is_file()
            || info.uid() != owner
            || info.mode() & 0o077 != 0
            || info.nlink() != 1
            || info.len() > 524288
        {
            return Err(bad());
        }
        let mut bytes = Vec::new();
        file.take(524289).read_to_end(&mut bytes)?;
        if bytes.len() > 524288 {
            return Err(bad());
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| bad())?;
        let object = value
            .as_object()
            .filter(|o| {
                matches!(o.len(), 8..=13)
                    && o.keys().all(|k| {
                        matches!(
                            k.as_str(),
                            "schema"
                                | "root"
                                | "compat"
                                | "home"
                                | "proton"
                                | "wineserver"
                                | "hostLibraries"
                                | "wineOverrides"
                                | "steam"
                                | "tools"
                                | "locale"
                                | "verboseLogs"
                                | "shaderCacheLimitGiB"
                        )
                    })
            })
            .ok_or_else(bad)?;
        let verbose_logs = match object.get("verboseLogs") {
            None => false,
            Some(value) => value.as_bool().ok_or_else(bad)?,
        };
        let text = |key: &str, max: usize| {
            value[key]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control))
                .map(str::to_owned)
                .ok_or_else(bad)
        };
        if value["schema"].as_u64() != Some(1) {
            return Err(bad());
        }
        let context = Self {
            schema: 1,
            root: PathBuf::from(text("root", 4096)?),
            compat: PathBuf::from(text("compat", 4096)?),
            home: PathBuf::from(text("home", 4096)?),
            proton: text("proton", 64)?,
            wineserver: text("wineserver", 64)?,
            host_libraries: value["hostLibraries"].as_bool().ok_or_else(bad)?,
            wine_overrides: text("wineOverrides", 1024)?,
            steam: if value["steam"].is_null() {
                None
            } else {
                Some(crate::steam_context::Steam::from_value(&value["steam"])?)
            },
            tools: if value["tools"].is_null() {
                None
            } else {
                Some(crate::game_tools::Captured::from_value(&value["tools"])?)
            },
            verbose_logs,
            shader_limit: object.get(crate::shader_cache::KEY).map(crate::shader_cache::Limit::parse)
                .transpose()?.unwrap_or_default(),
            locale: if value["locale"].is_null() {
                None
            } else {
                Some(crate::game_locale::Captured::from_value(&value["locale"])?)
            },
        };
        context.verify()?;
        Ok(context)
    }
    pub fn game_environment(&self, command: &mut Command) {
        if let Some(steam) = &self.steam {
            steam.game_environment(command, &self.home);
        }
    }
    pub fn environment(&self, command: &mut Command) -> io::Result<()> {
        crate::core_proton::environment(
            command,
            &self.root,
            &self.compat,
            &self.home,
            self.host_libraries,
        )?;
        if std::env::var_os("WINEDLLOVERRIDES").is_none() {
            command.env("WINEDLLOVERRIDES", &self.wine_overrides);
        }
        if std::env::var_os("WINE_LARGE_ADDRESS_AWARE").is_some()
            && std::env::var_os("PROTON_FORCE_LARGE_ADDRESS_AWARE").is_none()
        {
            command.env("PROTON_FORCE_LARGE_ADDRESS_AWARE", "0");
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
    #[test]
    fn group_writable_home_requires_a_private_path_and_keeps_runtime_strict() {
        let private = tempfile::Builder::new().permissions(fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let home = private.path().join("desktop");
        let compat = private.path().join("compat");
        let runtime = private.path().join("runtime");
        for path in [&home, &compat, &runtime] {
            fs::DirBuilder::new().mode(0o700).create(path).unwrap();
        }
        fs::DirBuilder::new().recursive(true).mode(0o700).create(runtime.join("files/bin")).unwrap();
        for p in [runtime.join("proton"), runtime.join("files/bin/wineserver")] {
            fs::write(&p, b"inert fixture").unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::set_permissions(&home, fs::Permissions::from_mode(0o775)).unwrap();
        let context = Shared::capture(&runtime, &compat, &home, false, String::new()).unwrap();
        assert_eq!(context.home, home);
        context.verify().unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(context.verify().is_err());
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(context.verify().is_err());
    }
    #[test]
    fn ordinary_desktop_umask_keeps_new_runner_handoff_private() {
        let slot = tempfile::Builder::new().permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = slot.path().join("service");
        fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let private = create_runner_directory(&profile).unwrap();
        assert_eq!(private.path().metadata().unwrap().mode() & 0o777, 0o700);
        let default = tempfile::tempdir_in(&profile).unwrap();
        if default.path().metadata().unwrap().mode() & 0o077 != 0 {
            assert_eq!(private_parent(default.path(), fs::metadata("/proc/self").unwrap().uid()).unwrap_err().to_string(),
                "The captured game session context is unavailable");
        }
    }
    #[test]
    fn captured_home_and_runner_survive_pointer_changes_but_not_binary_tampering() {
        let slot = tempfile::Builder::new()
            .prefix("plan-check-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let base = slot.path();
        let parent = base.join("service/runner");
        let runtime = base.join("runtime/retained");
        let compat = base.join("data/compat");
        let real_home = base.join("desktop-home");
        for path in [&parent, &runtime.join("files/bin"), &compat, &real_home] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path)
                .unwrap();
        }
        for (name, bytes) in [
            ("proton", b"captured-proton".as_slice()),
            ("files/bin/wineserver", b"captured-server".as_slice()),
        ] {
            let path = runtime.join(name);
            fs::write(&path, bytes).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let alias = base.join("old-home-alias");
        symlink(&real_home, &alias).unwrap();
        let mut context =
            Shared::capture(&runtime, &compat, &alias, false, "dxgi=n".into()).unwrap();
        context.steam=Some(crate::steam_context::Steam::from_value(&serde_json::json!({"environment":{"SteamGameId":"456","SteamAppId":"123"},"overlayFiltered":true})).unwrap());
        context.verbose_logs = true;
        let file = parent.join("context.json");
        context.write(&file).unwrap();
        fs::write(
            base.join("runtime/current.json"),
            b"new family pointer does not redirect this session",
        )
        .unwrap();
        let saved = Shared::read(&file).unwrap();
        assert_eq!(saved.root, runtime);
        assert_eq!(saved.home, alias);
        assert_eq!(saved.compat, compat);
        assert_eq!(saved.steam.as_ref().unwrap().game_id(), "456");
        assert!(saved.verbose_logs);
        let mut raw:serde_json::Value=serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        raw["verboseLogs"]="true".into();
        fs::write(&file,serde_json::to_vec(&raw).unwrap()).unwrap();
        assert!(Shared::read(&file).is_err());
        raw.as_object_mut().unwrap().remove("verboseLogs");
        fs::write(&file,serde_json::to_vec(&raw).unwrap()).unwrap();
        assert!(!Shared::read(&file).unwrap().verbose_logs);
        fs::write(runtime.join("proton"), b"different runner").unwrap();
        assert!(saved.verify().is_err());
    }
}
pub(crate) fn create_runner_directory(profile: &Path) -> io::Result<tempfile::TempDir> {
    // tempfile otherwise uses 0777 & umask for directories. A normal desktop
    // umask of 022 cannot satisfy the runner's private handoff requirement.
    let owner = fs::metadata("/proc/self")?.uid();
    owned_directory(profile, owner, true, true)?;
    let directory = tempfile::Builder::new()
        .prefix("runner-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(profile)?;
    private_parent(directory.path(), owner)?;
    Ok(directory)
}

fn private_parent(path: &Path, owner: u32) -> io::Result<()> {
    let (private, depth) = if crate::app_paths::APPIMAGE && !cfg!(test) {
        let profile = crate::app_paths::default_profile();
        crate::app_paths::open_profile(&profile, owner, false)?;
        (profile, 1)
    } else {
        let source = crate::app_paths::source_profile(path)?;
        (crate::app_paths::source_private_root().join(source.directory), 3)
    };
    let relative = path.strip_prefix(&private).map_err(|_| bad())?;
    if relative.components().count() < depth {
        return Err(bad());
    }
    let mut parent = private;
    owned_directory(&parent, owner, true, true)?;
    for part in relative.components() {
        let std::path::Component::Normal(part) = part else {
            return Err(bad());
        };
        parent.push(part);
        owned_directory(&parent, owner, true, true)?;
    }
    Ok(())
}
