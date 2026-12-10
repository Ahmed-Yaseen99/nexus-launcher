//! Read the status of only the Rust launcher's existing portable account store.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use nix::fcntl::{fcntl, FcntlArg, OFlag};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::core::{beneath, descend, directory, invalid, profile_directory};

const LABEL: &str = "native-test-profile";
const BUNDLE_LOCK: &str = include_str!("backend-lock.json");
// Internal build input, not a runtime override. The installed build does not
// consult an environment variable or a writable manifest for trust decisions.
const LOCAL_BUNDLE_LOCK: Option<&str> = option_env!("NEXUS_UNIFIED_LOCAL_BACKEND_LOCK");
const UNIFIED_BACKEND: bool = LOCAL_BUNDLE_LOCK.is_some();
fn bundle_lock() -> &'static Value {
    static LOCK: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| serde_json::from_str(LOCAL_BUNDLE_LOCK.unwrap_or(BUNDLE_LOCK)).unwrap_or(Value::Null))
}
const OUTPUT_LIMIT: usize = 64 * 1024;
const ROOTS: [(&str, &str); 6] = [("HOME", "home"), ("XDG_STATE_HOME", "state"), ("XDG_DATA_HOME", "data"),
    ("XDG_CONFIG_HOME", "config"), ("XDG_CACHE_HOME", "cache"), ("TMPDIR", "tmp")];

fn verified_file(parent: &File, name: &str, owner: u32, limit: u64, pin: &str) -> io::Result<File> {
    let mut file = OpenOptions::new().read(true).custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(beneath(parent).join(name))?;
    let info = file.metadata()?;
    if !info.is_file() || info.uid() != owner || info.mode() & 0o022 != 0 || info.nlink() != 1 || info.len() > limit {
        return Err(invalid("Unsafe packaged account component"));
    }
    let mut hasher = Sha256::new();
    let read = io::copy(&mut (&mut file).take(limit + 1), &mut hasher)?;
    if read != info.len() || format!("{:x}", hasher.finalize()) != pin {
        return Err(invalid("The packaged account component does not match its pin"));
    }
    Ok(file)
}

/// Compatibility version comes from the hash-pinned SDK receipt, never from
/// the Rust launcher's own version or an authentication/profile operation.
pub(crate) fn sdk_version(owner:u32)->io::Result<String>{
    if let Some((_,sdk))=crate::core_managed_backend::versions()? {let _=cli(owner)?;let _=game_service(owner)?;return Ok(sdk.to_owned());}
    let _cli=cli(owner)?;let _service=game_service(owner)?;
    pinned_sdk_version(owner)
}

pub(crate) fn bundled_version()->&'static str {
    bundle_lock()["backendVersion"].as_str().or_else(||bundle_lock()["sdkBaseVersion"].as_str()).unwrap_or("0.0.0")
}
pub(crate) fn backend_version(owner:u32)->io::Result<&'static str>{
    let _=sdk_version(owner)?;
    Ok(crate::core_managed_backend::versions()?.map(|(version,_)|version).unwrap_or_else(bundled_version))
}

fn pinned_sdk_version(owner:u32)->io::Result<String>{
    let root = backend_root(owner)?;
    let package = packaged_directory(root, Path::new("package"), owner)?;
    let pin = receipt_pin("package")?;
    let mut receipt=verified_file(&package,"artifact-receipt.json",owner,32*1024,pin)?;receipt.seek(SeekFrom::Start(0))?;
    let mut bytes=Vec::new();receipt.take(32*1024+1).read_to_end(&mut bytes)?;
    if format!("{:x}",Sha256::digest(&bytes))!=pin{return Err(invalid("The SDK receipt changed while its version was being read"));}
    let data:Value=serde_json::from_slice(&bytes).map_err(|_|invalid("Invalid pinned SDK receipt"))?;
    if data["schema"]!=1||data["kind"]!="private-portable-sdk-build" || data["sdkBaseVersion"]!=bundle_lock()["sdkBaseVersion"]{return Err(invalid("Unknown pinned SDK receipt format"));}
    let version=data["sdkBaseVersion"].as_str().filter(|v|v.len()<=48).ok_or_else(||invalid("SDK version is unavailable"))?;
    crate::core_runtime_release::version_satisfies(version,version)?;Ok(version.to_owned())
}

/// Check the exact packages Core uses, without reading a profile or running an SDK helper.
pub(crate) fn sdk_package_check(owner: u32) -> Value {
    let checks: [(&str, fn(u32) -> io::Result<File>); 5] = [
        ("backend-cli", cli),
        ("game-service", game_service),
        ("account-reader", readonly_cli),
        ("sign-in", sign_in_cli),
        ("reauthentication", reauth_cli),
    ];
    let mut result = json!({"updateChannel": "unconfigured", "parts": {}});
    for (role, open) in checks {
        let verified = open(owner).and_then(|file| file.metadata()).is_ok_and(|info| info.mode() & 0o111 != 0);
        result["parts"][role] = json!(verified);
    }
    if result["parts"]["backend-cli"] == true && result["parts"]["game-service"] == true {
        if let Ok(version) = sdk_version(owner) {
            result["currentVersion"] = json!(version);
            if let Ok(Some((managed,_)))=crate::core_managed_backend::versions() {
                result["backendVersion"] = json!(managed);
            } else if UNIFIED_BACKEND {
                result["backendVersion"] = bundle_lock()["backendVersion"].clone();
            }
        }
    }
    result
}

pub(crate) fn cli(owner: u32) -> io::Result<File> {
    pinned_role(owner, "backend-cli", "package", "xodus-cli")
}

/// Same pinned package receipt, distinct service executable. Never fall back
/// to a system service or change the already-established credential namespace.
pub(crate) fn game_service(owner: u32) -> io::Result<File> {
    pinned_role(owner, "game-service", "package", "xodus-service")
}
pub(crate) fn game_service_command(profile:&Path,binary:&File)->Command{
    let sdk=profile.join("portable-sdk/sdk");let mut command=Command::new(beneath(binary));
    // xodus-service takes NO command-line arguments. Unlike the CLI it needs
    // the explicit captured base root as well as mode and profile in its env.
    command.env_clear().env("RUST_LOG","off").env("XODUS_LOG","error")
        .env("NEXUS_CREDENTIAL_STORE","portable").env("NEXUS_CREDENTIAL_PROFILE",LABEL)
        .env("NEXUS_CREDENTIAL_ROOT",sdk.join("state/xodus")).current_dir("/").stdin(Stdio::null());
    for (key,folder) in ROOTS{command.env(key,sdk.join(folder));}command
}
/// The corrected login build is not an alternate backend for other operations.
/// A missing or mismatched package makes sign-in unavailable; never downgrade.
pub(crate) fn sign_in_cli(owner: u32) -> io::Result<File> {
    pinned_role(owner, "sign-in", "signin-package", "xodus-cli")
}

pub(crate) fn saved_players_cli(owner: u32) -> io::Result<Option<File>> {
    if let Some(file)=crate::core_managed_backend::member("xodus-cli",owner)? {return Ok(Some(file));}
    if UNIFIED_BACKEND {return pinned_role_in(backend_root(owner)?,owner,"backend-cli","package","xodus-cli").map(Some);}
    Ok(None)
}

pub(crate) fn reauth_cli(owner: u32) -> io::Result<File> {
    pinned_role(owner, "reauthentication", "reauth-package", "xodus-cli")
}

fn backend_root(owner: u32) -> io::Result<File> {
    if crate::app_paths::APPIMAGE {
        return Err(io::Error::new(io::ErrorKind::NotFound, "Nexus Backend is not installed"));
    }
    if LOCAL_BUNDLE_LOCK.is_some() {
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR"));
        let local_builds = checkout.join("cache/local-build");
        let root = bundle_lock()["localRoot"].as_str().map(Path::new)
            .filter(|path|path.starts_with(&local_builds))
            .ok_or_else(||invalid("Missing compiled local backend root"))?;
        let dir=descend(directory(Path::new("/"))?,root.strip_prefix("/").map_err(|_|invalid("Invalid compiled local backend root"))?,None)?;
        let metadata=dir.metadata()?;
        if metadata.uid()!=owner || metadata.mode()&0o077!=0 {return Err(invalid("Unsafe local backend root"));}
        return Ok(dir);
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let legacy = root.join("launcher/backend-portable");
    let bundle = if matches!(std::fs::symlink_metadata(&legacy), Err(e) if e.kind() == io::ErrorKind::NotFound) {
        Path::new("private/backend")
    } else { Path::new("launcher/backend-portable") };
    let root = descend(directory(Path::new("/"))?, root.strip_prefix("/").map_err(|_|invalid("Missing application root"))?, None)?;
    descend(root, bundle, None)
}

fn packaged_directory(parent:File,path:&Path,owner:u32)->io::Result<File>{
    descend(parent,path,Some(owner))
}

fn receipt_pin(package: &str) -> io::Result<&'static str> {
    let lock=bundle_lock();
    if lock["schema"]!=1 { return Err(invalid("Unknown compiled backend lock")); }
    lock["receipts"][package].as_str().ok_or_else(||invalid("Missing compiled backend receipt pin"))
}

fn pinned_role(owner: u32, role: &str, package: &str, name: &str) -> io::Result<File> {
    if let Some(file)=crate::core_managed_backend::member(name,owner)? {return Ok(file);}
    let package=if UNIFIED_BACKEND { "package" } else { package };
    pinned_role_in(backend_root(owner)?, owner, role, package, name)
}

fn pinned_role_in(root: File, owner: u32, role: &str, package: &str, name: &str) -> io::Result<File> {
    let locked = &bundle_lock()["roles"][role];
    if locked["path"]!=format!("{package}/bin/{name}") {return Err(invalid("Invalid compiled backend role path"));}
    let size=locked["size"].as_u64().ok_or_else(||invalid("Missing compiled backend role size"))?;
    let digest=locked["sha256"].as_str().ok_or_else(||invalid("Missing compiled backend role pin"))?;
    let package_dir = packaged_directory(root, Path::new(package), owner)?;
    verified_file(&package_dir, "artifact-receipt.json", owner, 32*1024, receipt_pin(package)?)?;
    let bin = packaged_directory(package_dir, Path::new("bin"), owner)?;
    let file = verified_file(&bin, name, owner, size, digest)?;
    let info=file.metadata()?;
    if info.len()!=size || info.mode()&0o111==0 {return Err(invalid("Invalid pinned backend executable"));}
    Ok(file)
}

pub(crate) fn existing_store(profile: &Path, owner: u32) -> io::Result<Option<File>> {
    let profile = match profile_directory(profile, owner) {
        Ok(dir) => dir,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let sdk = match descend(profile, Path::new("portable-sdk/sdk"), Some(owner)) {
        Ok(dir) => dir,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    for (_, folder) in ROOTS {
        match descend(sdk.try_clone()?, Path::new(folder), Some(owner)) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    let store = match descend(sdk, &Path::new("state/xodus/credential-profiles").join(LABEL), Some(owner)) {
        Ok(dir) => dir,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if store.metadata()?.mode() & 0o077 != 0 { return Err(invalid("Unsafe encrypted store permissions")); }
    for (index, entry) in fs::read_dir(beneath(&store))?.enumerate() {
        if index >= 64 { return Err(invalid("Unexpected encrypted store contents")); }
        let entry = entry?;
        let info = fs::symlink_metadata(entry.path())?;
        if info.uid() != owner || info.mode() & 0o077 != 0 {
            return Err(invalid("Unsafe encrypted store entry"));
        }
        if entry.file_name() == "ciphertext" {
            let ciphertext = directory(&entry.path())?;
            for (index, item) in fs::read_dir(beneath(&ciphertext))?.enumerate() {
                if index >= 1024 { return Err(invalid("Unexpected encrypted store contents")); }
                let info = fs::symlink_metadata(item?.path())?;
                if !info.is_file() || info.uid() != owner || info.nlink() != 1 || info.mode() & 0o077 != 0 {
                    return Err(invalid("Unsafe ciphertext entry"));
                }
            }
        } else if !info.is_file() || info.nlink() != 1 { return Err(invalid("Unsafe encrypted store entry")); }
    }
    // Refuse a partial or damaged existing store; never create or repair it on refresh.
    directory(&beneath(&store).join("ciphertext"))?;
    for name in ["profile.marker", "identity.key", "store.lock"] {
        if !fs::symlink_metadata(beneath(&store).join(name))?.is_file() { return Err(invalid("Incomplete encrypted store")); }
    }
    Ok(Some(store))
}

pub(crate) fn portable_command(profile: &Path, binary: &File) -> Command {
    let sdk = profile.join("portable-sdk/sdk");
    // Bind exec to the verified open inode, not a fresh lookup of xodus-cli.
    let mut command = Command::new(beneath(binary));
    command.args(["--credential-store", "portable", "--profile", LABEL])
        .env_clear().env("RUST_LOG", "off").env("XODUS_LOG", "off")
        .env("NEXUS_CREDENTIAL_STORE", "portable").env("NEXUS_CREDENTIAL_PROFILE", LABEL)
        .current_dir("/").stdin(Stdio::null()).stderr(Stdio::null()).stdout(Stdio::piped());
    for (key, folder) in ROOTS { command.env(key, sdk.join(folder)); }
    command
}

fn readonly_cli(owner: u32) -> io::Result<File> {
    pinned_role(owner, "account-reader", "package/readonly-account", "xodus-cli")
}

fn observe_account(profile: &Path, owner: u32, cancelled:impl Fn()->bool) -> io::Result<Vec<u8>> {
    // A passive refresh must neither convert legacy records nor run an encrypted
    // write-readiness probe. No fallback for a missing or changed reader.
    let reader = readonly_cli(owner)?;
    read_bounded_until_cancelled(portable_command(profile,&reader).args(["account","--json"]),OUTPUT_LIMIT,Duration::from_secs(6),cancelled)
}

// Only publish recognized non-secret states; never propagate the raw CLI output.
fn health_code(reply: &Value) -> Option<&'static str> {
    if reply["schema"].as_u64() != Some(1) || reply["provider"] != "portable" { return None; }
    match (reply["state"].as_str()?, reply["code"].as_str()?) {
        ("ready", "credential-provider-ready") => Some("credential-provider-ready"),
        ("unavailable", "credential-profile-mismatch") => Some("credential-profile-mismatch"),
        ("unavailable", "credential-provider-unusable") => Some("credential-provider-unusable"),
        _ => None,
    }
}

/// Provider availability is not credential presence, write readiness, or sign-in.
/// Even when no profile exists, ask the exact local component, without creating one.
pub(crate) fn provider_status(profile: &Path) -> Value {
    let query = || -> Result<&'static str, &'static str> {
        let owner = fs::metadata("/proc/self").map_err(|_| "provider-check-failed")?.uid();
        existing_store(profile, owner).map_err(|_| "credential-provider-unusable")?;
        let reader = readonly_cli(owner).map_err(|_| "provider-component-unavailable")?;
        let bytes = read_bounded(portable_command(profile, &reader).arg("--provider-status"), 1024, Duration::from_secs(6))
            .map_err(|_| "provider-check-failed")?;
        serde_json::from_slice(&bytes).ok().as_ref().and_then(health_code).ok_or("provider-check-failed")
    };
    let code = query().unwrap_or_else(|code| code);
    json!({"provider":"portable", "availability":if code == "credential-provider-ready" { "ready" } else { "unavailable" }, "code":code})
}

#[cfg(test)]
pub(crate) fn read_status(command: &mut Command) -> io::Result<Vec<u8>> {
    read_bounded(command, OUTPUT_LIMIT, Duration::from_secs(6))
}

pub(crate) fn read_bounded(command: &mut Command, limit: usize, timeout: Duration) -> io::Result<Vec<u8>> {
    read_bounded_until_cancelled(command,limit,timeout,||false)
}

pub(crate) fn read_bounded_until_cancelled(command:&mut Command,limit:usize,timeout:Duration,cancelled:impl Fn()->bool)->io::Result<Vec<u8>> {
    let stopped=||io::Error::new(io::ErrorKind::Interrupted,"The backend read was stopped");
    if cancelled() {return Err(stopped());}
    let mut child = command.spawn()?;
    let result = (|| {
        let mut stdout = child.stdout.take().ok_or_else(|| invalid("Missing account output"))?;
        fcntl(stdout.as_raw_fd(), FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).map_err(io::Error::from)?;
        let deadline = Instant::now() + timeout;
        let mut out = Vec::new();
        let mut eof = false;
        let mut chunk = [0u8; 32 * 1024];
        loop {
            if cancelled() {return Err(stopped());}
            if !eof {
                match stdout.read(&mut chunk) {
                    Ok(0) => eof = true,
                    Ok(n) if out.len() + n <= limit => {
                        out.extend_from_slice(&chunk[..n]);
                        if Instant::now() < deadline { continue; }
                    }
                    Ok(_) => return Err(invalid("Account reply exceeds its bound")),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
            if let Some(status) = child.try_wait()? {
                if !status.success() { return Err(invalid("Account read failed")); }
                if eof { return Ok(out); }
            }
            if Instant::now() >= deadline { return Err(invalid("Account read timed out")); }
            std::thread::sleep(Duration::from_millis(8));
        }
    })();
    if result.is_err() { let _ = child.kill(); let _ = child.wait(); }
    result
}

fn signed_out() -> Value {
    json!({"stored":false,"running":false,"note":"No Microsoft Store account is stored in this launcher profile."})
}

pub fn status(profile: &Path) -> io::Result<Value> {status_until_cancelled(profile,||false)}

pub(crate) fn status_until_cancelled(profile:&Path,cancelled:impl Fn()->bool)->io::Result<Value> {
    if cancelled(){return Err(io::Error::new(io::ErrorKind::Interrupted,"The account check was stopped"));}
    let owner = fs::metadata("/proc/self")?.uid();
    let Some(store) = existing_store(profile, owner)? else { return Ok(signed_out()) };
    let info = store.metadata()?;
    let raw = observe_account(profile, owner, cancelled)?;
    let latest = existing_store(profile, owner)?.ok_or_else(|| invalid("Encrypted store changed"))?.metadata()?;
    if (info.dev(), info.ino()) != (latest.dev(), latest.ino()) { return Err(invalid("Encrypted store changed")); }
    let reply: Value = serde_json::from_slice(&raw).map_err(|_| invalid("Invalid account status reply"))?;
    project_roles(&reply)
}

fn account_name(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| s.len() <= 128 && !s.chars().any(char::is_control))
        .map(str::trim).filter(|s| !s.is_empty())
}

fn project_roles(reply: &Value) -> io::Result<Value> {
    // Store status is independent of the optional Xbox identity. A player alone
    // must not provide a Store username or satisfy a license prerequisite.
    let mut state = match reply["stored"].as_bool() {
        Some(false) => signed_out(),
        Some(true) => {
            let user = account_name(&reply["username"]).ok_or_else(|| invalid("Invalid stored account name"))?;
            json!({"stored":true,"username":user,"running":false,
                "note":"Credentials are stored in this launcher’s local encrypted profile."})
        }
        None => return Err(invalid("Unknown account status")),
    };
    if let Some(player) = account_name(&reply["player"]["username"]) {
        state["player"] = player.into();
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a private exported backend bundle"]
    fn backend_bundle_verifies_all_five_roles_at_relocated_root() {
        let path = std::env::var_os("NEXUS_BACKEND_BUNDLE_TEST_ROOT").expect("explicit disposable bundle root");
        let root = directory(Path::new(&path)).unwrap();
        let owner = fs::metadata("/proc/self").unwrap().uid();
        for (role, package, name) in [
            ("backend-cli", "package", "xodus-cli"),
            ("game-service", "package", "xodus-service"),
            ("account-reader", "package/readonly-account", "xodus-cli"),
            ("sign-in", "signin-package", "xodus-cli"),
            ("reauthentication", "reauth-package", "xodus-cli"),
        ] {
            assert!(pinned_role_in(root.try_clone().unwrap(), owner, role, package, name).is_ok(), "{role}");
        }
        assert!(pinned_role_in(root, owner, "sign-in", "package", "xodus-cli").is_err());
    }

    #[test]
    fn health_needs_the_matching_provider_state_and_code() {
        let mut reply = json!({"schema":1,"provider":"portable","state":"ready","code":"credential-provider-ready"});
        assert_eq!(health_code(&reply), Some("credential-provider-ready"));
        reply["state"] = "unavailable".into(); assert_eq!(health_code(&reply), None);
        reply["code"] = "credential-provider-unusable".into(); assert_eq!(health_code(&reply), Some("credential-provider-unusable"));
        reply["provider"] = "legacy".into(); assert_eq!(health_code(&reply), None);
    }

    #[test]
    fn player_is_an_optional_display_name_not_a_store_identity() {
        let state = project_roles(&json!({"stored":false,"username":"ignored", "player":{"username":" Xbox ","puid":"private"}})).unwrap();
        assert_eq!(state["stored"], false); assert_eq!(state["player"], "Xbox"); assert!(state.get("username").is_none());
        for name in [json!(false), json!("a\nb"), json!(" "), json!("x".repeat(129))] {
            let state = project_roles(&json!({"stored":true,"username":"Store","player":{"username":name}})).unwrap();
            assert_eq!(state["username"], "Store"); assert!(state.get("player").is_none());
        }
        assert!(project_roles(&json!({"stored":true,"player":{"username":"Xbox"}})).is_err());
    }
}
