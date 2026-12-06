//! Next-launch shader cache policy. This never evicts cache files or changes
//! the cache directory of an already running game.
use crate::core::{beneath, descend_game_data, directory, invalid, profile_directory, GAME_DATA_FORBIDDEN};
use serde_json::Value;
use std::{
    ffi::OsStr,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::Path,
    process::Command,
};

pub(crate) const KEY: &str = "shaderCacheLimitGiB";
const RECORD: &str = ".nexus-shader-cache-limit-v1";
pub(crate) const ISOLATED_ENV: &str = "NEXUS_RUST_ISOLATED_SHADER_CACHE_GIB";
const RANGE: &str = "Shader cache limit must be between 0.25 and 1024 GiB, in steps of 0.25 GiB.";
const UNSAFE: &str = "The managed shader cache directory is not safe to use.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limit(u16);
impl Default for Limit {
    fn default() -> Self {
        Self(16)
    }
}
impl Limit {
    pub(crate) fn from_gib(gib: f64) -> Option<Self> {
        crate::domain::util::shader_cache_limit_valid(gib).then(|| Self((gib * 4.0) as u16))
    }
    pub(crate) fn parse(value: &Value) -> io::Result<Self> {
        value
            .as_f64()
            .and_then(Self::from_gib)
            .ok_or_else(|| invalid(RANGE))
    }
    pub(crate) fn gib(self) -> f64 {
        f64::from(self.0) / 4.0
    }
    fn bytes(self) -> u64 {
        u64::from(self.0) * 256 * 1024 * 1024
    }
    fn mesa(self) -> String {
        if self.0 % 4 == 0 {
            format!("{}G", self.0 / 4)
        } else {
            format!("{}M", u32::from(self.0) * 256)
        }
    }
}

fn read_record(dir: &File, owner: u32) -> io::Result<Limit> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(beneath(dir).join(RECORD))?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.uid() != owner
        || meta.mode() & 0o077 != 0
        || meta.nlink() != 1
        || meta.len() > 32
    {
        return Err(invalid(RANGE));
    }
    let mut bytes = Vec::new();
    file.take(33).read_to_end(&mut bytes)?;
    if bytes.len() > 32 {
        return Err(invalid(RANGE));
    }
    Limit::parse(&serde_json::from_slice(&bytes).map_err(|_| invalid(RANGE))?)
}

pub(crate) fn configured(dir: Option<&File>, owner: u32, settings: &Value) -> Limit {
    if let Some(dir) = dir {
        match read_record(dir, owner) {
            Ok(limit) => return limit,
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(_) => return Limit::default(),
        }
    }
    Limit::parse(&settings[KEY]).unwrap_or_default()
}

/// Separate from the installation/Play lease: a next-launch setting cannot
/// mutate any of the active session's captured inputs.
pub(crate) fn save(profile: &Path, value: &Value) -> io::Result<Limit> {
    let limit = Limit::parse(value)?;
    let dir = profile_directory(profile, fs::metadata("/proc/self")?.uid())?;
    let mut file = tempfile::NamedTempFile::new_in(beneath(&dir))?;
    write!(file, "{}", limit.gib())?;
    file.as_file().sync_all()?;
    file.persist(beneath(&dir).join(RECORD))
        .map_err(|error| error.error)?;
    dir.sync_all()?;
    Ok(limit)
}

fn child(parent: &File, name: &str, uid: u32) -> io::Result<File> {
    match DirBuilder::new()
        .mode(0o700)
        .create(beneath(parent).join(name))
    {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error),
    }
    descend_game_data(parent.try_clone()?, Path::new(name), uid)
}

fn same_directory(path: &Path, file: &File, forbidden: u32) -> io::Result<()> {
    let a = fs::symlink_metadata(path)?;
    let b = file.metadata()?;
    if !a.is_dir()
        || (a.dev(), a.ino(), a.uid()) != (b.dev(), b.ino(), b.uid())
        || a.mode() & forbidden != 0
    {
        return Err(invalid(UNSAFE));
    }
    Ok(())
}

// Tools add their explicit assignments before this step. An explicit (even
// empty) driver path skips managed defaults for that driver entirely.
fn is_set(command: &Command, key: &str) -> bool {
    command
        .get_envs()
        .find(|(name, _)| *name == OsStr::new(key))
        .map_or_else(
            || std::env::var_os(key).is_some(),
            |(_, value)| value.is_some(),
        )
}

pub(crate) fn game_environment(
    command: &mut Command,
    compat: &Path,
    limit: Limit,
) -> io::Result<()> {
    command.env_remove(ISOLATED_ENV);
    let uid = fs::metadata("/proc/self")?.uid();
    let root = directory(compat).map_err(|_| invalid(UNSAFE))?;
    if !compat.is_absolute()
        || compat.canonicalize().ok().as_deref() != Some(compat)
        || root.metadata()?.uid() != uid
        || root.metadata()?.mode() & 0o077 != 0
    {
        return Err(invalid(UNSAFE));
    }
    let cache = child(&root, "shadercache", uid).map_err(|_| invalid(UNSAFE))?;
    let cache_path = compat.join("shadercache");
    same_directory(compat, &root, 0o077)?;
    same_directory(&cache_path, &cache, GAME_DATA_FORBIDDEN)?;
    for (key, name, defaults) in [
        ("VKD3D_SHADER_CACHE_PATH", "vkd3d-proton", vec![]),
        (
            "__GL_SHADER_DISK_CACHE_PATH",
            "nvidia",
            vec![
                ("__GL_SHADER_DISK_CACHE", "1".into()),
                ("__GL_SHADER_DISK_CACHE_SIZE", limit.bytes().to_string()),
            ],
        ),
        (
            "MESA_SHADER_CACHE_DIR",
            "mesa",
            vec![("MESA_SHADER_CACHE_MAX_SIZE", limit.mesa())],
        ),
    ] {
        if is_set(command, key) {
            continue;
        }
        let driver = child(&cache, name, uid).map_err(|_| invalid(UNSAFE))?;
        let path = cache_path.join(name);
        same_directory(&path, &driver, GAME_DATA_FORBIDDEN)?;
        command.env(key, path);
        for (name, value) in defaults {
            if !is_set(command, name) {
                command.env(name, value);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn existing_group_writable_driver_caches_work_under_a_private_compat_dir() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let compat = tmp.path().canonicalize().unwrap();
        fs::set_permissions(&compat, fs::Permissions::from_mode(0o700)).unwrap();
        let cache = compat.join("shadercache");
        let mesa = cache.join("mesa");
        fs::create_dir_all(&mesa).unwrap();
        for dir in [&cache, &mesa] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o775)).unwrap();
        }
        let mut command = Command::new("unused");
        game_environment(&mut command, &compat, Limit::default()).unwrap();
        assert_eq!(fs::metadata(&mesa).unwrap().mode() & 0o777, 0o775);
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(game_environment(&mut Command::new("unused"), &compat, Limit::default()).is_err());
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o775)).unwrap();
        fs::set_permissions(&compat, fs::Permissions::from_mode(0o775)).unwrap();
        assert!(game_environment(&mut Command::new("unused"), &compat, Limit::default()).is_err());
    }

    #[test]
    fn quarter_gib_validation_and_exact_driver_units() {
        for value in [
            json!(0),
            json!(-1),
            json!(0.26),
            json!(1024.25),
            json!("1.5"),
            Value::Null,
        ] {
            assert!(Limit::parse(&value).is_err());
        }
        let min = Limit::parse(&json!(0.25)).unwrap();
        assert_eq!(min.bytes(), 268_435_456);
        assert_eq!(min.mesa(), "256M");
        assert_eq!(Limit::default().mesa(), "4G");
        let max = Limit::parse(&json!(1024)).unwrap();
        assert_eq!(max.bytes(), 1_099_511_627_776);
        assert_eq!(max.mesa(), "1024G");
    }
}
