//! Microsoft VC++ prerequisite operation for manual install and verified Play preparation.
//! This installer starts no game, SDK login, launch tools, Steam overlay or cloud operation.
use crate::{
    core::{beneath, descend, directory, invalid, open_windows_package_path, profile_directory},
    play_context::Shared,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{symlink, DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
pub(crate) const VERSION: &str = "14.44.35211.0";
const SHA: &str = "cc0ff0eb1dc3f5188ae6300faef32bf5beeba4bdd6e8e445a9184072096b713b";
const URL: &str = "https://download.visualstudio.microsoft.com/download/pr/bd1c8d9d-ba95-4eee-bc6e-df1fcc876373/CC0FF0EB1DC3F5188AE6300FAEF32BF5BEEBA4BDD6E8E445A9184072096B713B/VC_redist.x64.exe";
const MAX_INSTALLER: u64 = 64 * 1024 * 1024;
const SECTION: &str = "Software\\\\Microsoft\\\\VisualStudio\\\\14.0\\\\VC\\\\Runtimes\\\\x64";
fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "VC++ installation cancelled. The existing prefix and saves were kept.",
        ))
    } else {
        Ok(())
    }
}
fn version(value: &str) -> Option<Vec<u32>> {
    if value.is_empty() || value.len() > 80 {
        return None;
    }
    let parts: Vec<_> = value.split('.').collect();
    if parts.len() > 8
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    parts.into_iter().map(|p| p.parse().ok()).collect()
}
pub(crate) fn at_least(actual: &str, minimum: &str) -> bool {
    let (Some(mut left), Some(mut right)) = (version(actual), version(minimum)) else {
        return false;
    };
    let len = left.len().max(right.len());
    left.resize(len, 0);
    right.resize(len, 0);
    left >= right
}
fn registry_version(raw: &str) -> io::Result<Option<String>> {
    let mut active = false;
    let mut seen = false;
    let mut installed = None;
    let mut found = None;
    for line in raw.lines().map(str::trim) {
        if let Some(section) = line
            .strip_prefix('[')
            .and_then(|v| v.split_once(']'))
            .map(|v| v.0)
        {
            active = section.eq_ignore_ascii_case(SECTION);
            if active {
                if seen {
                    return Err(invalid("The VC++ registry section is ambiguous"));
                }
                seen = true;
            }
            continue;
        }
        if !active {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.eq_ignore_ascii_case("\"Installed\"") {
            if installed.is_some() {
                return Err(invalid("The VC++ registry installation flag is ambiguous"));
            }
            installed = Some(value.eq_ignore_ascii_case("dword:00000001"));
        }
        if key.eq_ignore_ascii_case("\"Version\"") {
            if found.is_some() {
                return Err(invalid("The VC++ registry version is ambiguous"));
            }
            let value = value
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .ok_or_else(|| invalid("The VC++ registry version is invalid"))?;
            let value = value.strip_prefix(['v', 'V']).unwrap_or(value);
            if version(value).is_none() {
                return Err(invalid("The VC++ registry version is invalid"));
            }
            found = Some(value.to_owned());
        }
    }
    Ok(if installed == Some(true) { found } else { None })
}
fn owned_read(path: &Path, limit: u64, forbidden: u32) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
        .open(path)?;
    let info = file.metadata()?;
    if !info.is_file()
        || info.uid() != fs::metadata("/proc/self")?.uid()
        || info.mode() & forbidden != 0
        || info.len() > limit
    {
        return Err(invalid("The prerequisite file is unavailable or unsafe"));
    }
    Ok(file)
}
fn installed_in_prefix(prefix: &File) -> io::Result<Option<String>> {
    let mut raw = String::new();
    // This is generated Wine registry data, not an installer or a cache receipt.
    owned_read(&beneath(prefix).join("system.reg"), 64 * 1024 * 1024, crate::core::GAME_DATA_FORBIDDEN)?
        .take(64 * 1024 * 1024 + 1)
        .read_to_string(&mut raw)?;
    if raw.len() > 64 * 1024 * 1024 {
        return Err(invalid("The Wine registry is too large"));
    }
    registry_version(&raw)
}
pub(crate) fn installed(compat: &Path) -> io::Result<Option<String>> {
    let result = (|| {
        let root = directory(compat)?;
        let prefix = descend(
            root,
            Path::new("pfx"),
            Some(fs::metadata("/proc/self")?.uid()),
        )?;
        installed_in_prefix(&prefix)
    })();
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        other => other,
    }
}
fn installed_for_context(context: &crate::core_runtime::Context) -> io::Result<Option<String>> {
    if context.managed_import && matches!(&context.identity, crate::core_prefix::Identity::Named(_)) {
        let compat = directory(&context.paths.compatibility)?;
        let uid = fs::metadata("/proc/self")?.uid();
        if let Some(prefix) = crate::core_save_import::pending_prefix(&compat, &context.game_id, uid)? {
            return installed_in_prefix(&prefix);
        }
    }
    installed(&context.paths.compatibility)
}
pub(crate) fn encrypted_prerequisite(game: &Path) -> io::Result<bool> {
    let root = directory(game)?;
    let Some(xml) = crate::core_import::xml(&root, "MicrosoftGame.config")? else {
        return Ok(false);
    };
    let doc = roxmltree::Document::parse(&xml)
        .map_err(|_| invalid("The game dependency manifest is invalid"))?;
    if !doc.descendants().any(|n| {
        n.is_element()
            && n.tag_name().name() == "KnownDependency"
            && n.attribute("Name")
                .is_some_and(|v| v.eq_ignore_ascii_case("VC14"))
    }) {
        return Ok(false);
    }
    let file = open_windows_package_path(&root, "Engine/Extras/Redist/en-us/vc_redist.x64.exe",
        fs::metadata("/proc/self")?.uid(), false,
        |dir, name| owned_read(&beneath(dir).join(name), MAX_INSTALLER, crate::core::GAME_DATA_FORBIDDEN));
    let mut file = match file {
        Ok((_, f)) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let mut magic = [0; 2];
    let count = file.read(&mut magic)?;
    Ok(count != 2 || magic != *b"MZ")
}
fn automatic_install_needed(required: bool, installed: Option<&str>, borrowed_download: bool) -> io::Result<bool> {
    if !required || installed.is_some_and(|version| at_least(version, VERSION)) {
        return Ok(false);
    }
    if borrowed_download {
        return Err(invalid("Finish the active download before installing Microsoft VC++ and starting this game."));
    }
    Ok(true)
}

/// Determine whether this is a game with a known x64 prerequisite. Validate the
/// existing (possibly staged) prefix before bootstrap, without preparing it.
pub(crate) fn automatic_prerequisite(game:&Path, context:&crate::core_runtime::Context, borrowed_download:bool) -> io::Result<bool> {
    let required = encrypted_prerequisite(game)?;
    if required {
        automatic_install_needed(true, installed_for_context(context)?.as_deref(), borrowed_download)?;
    }
    Ok(required)
}
#[path = "core_game_compatibility.rs"]
mod compatibility;

pub(crate) fn options(profile: &Path, game: &Value, isolated_runtime:bool) -> Value {
    let unavailable=|error:io::Error|json!({"vcStatus":"unavailable","vcInstall":false,"vcReason":error.to_string(),
        "cloudSaves":false,"cloudReason":"Manual cloud-save preview is not available.","cloudSync":"runtime-unverified"});
    let (id,path)=match crate::core_play::game_path(profile,game){
        Ok(game)=>game,
        Err(error)=>{let mut result=unavailable(error);result["cloudSync"]="installation-unverified".into();return result;}
    };
    let checked=crate::core::snapshot(profile).and_then(|snapshot|launch_options_context(&snapshot,game));
    let elytra=crate::core_elytra::status(&path,checked.as_ref().ok(),isolated_runtime);
    let mut result=match checked {
        Ok(context)=>{
            let cloud=if isolated_runtime {"isolated-runtime"}else{cloud_status(&context.runtime,||{
                fs::metadata("/proc/self").is_ok_and(|m|crate::core_account::game_service(m.uid()).is_ok())
            })};
            let mut result=runtime_options(&context,&path,!isolated_runtime).unwrap_or_else(unavailable);
            result["cloudSync"]=cloud.into();
            result
        }
        Err(error)=>unavailable(error),
    };
    if isolated_runtime {result["cloudSync"]="isolated-runtime".into();}
    if let Some(elytra)=elytra {result["elytraStatus"]=elytra.into();}
    if let Some(observation)=compatibility::installed(profile,game,id,&path) {result["compatibility"]=observation;}
    result
}
fn launch_options_context(snapshot:&Value,game:&Value)->io::Result<crate::core_runtime::Context>{
    let root=crate::core_runtime::root_for_game(snapshot,game)?;
    let data=crate::core_game_settings::prefix_root(game,&root)?;
    crate::core_runtime::capture(&root,Some(&data),game)
}
fn cloud_status(runtime:&crate::core_runtime::Resolved,service:impl FnOnce()->bool)->&'static str {
    use crate::core_runtime::CloudContract::*;
    match runtime.cloud_contract(){
        Ok(Legacy)=>"legacy-runtime",
        Ok(NotDeclared)=>"not-declared",
        Ok(MissingBridge)=>"missing-bridge",
        Ok(Verified) if service()=>"components-verified",
        Ok(Verified)=>"service-unverified",
        Err(_)=>"runtime-unverified",
    }
}
fn runtime_options(context:&crate::core_runtime::Context, path:&Path, shared_play:bool) -> io::Result<Value> {
    let current=installed_for_context(context)?;
    let required=automatic_install_needed(encrypted_prerequisite(path)?,current.as_deref(),false)?;
    Ok(json!({"vcStatus":if current.as_deref().is_some_and(|v|at_least(v,VERSION)){"ready"}else{"needs-runtime"},"vcInstall":true,"vcVersion":current,"vcRequiredVersion":VERSION,"vcBlocksPlay":required&&!shared_play,"vcAutoInstall":required&&shared_play,
         "vcReason":if required&&!shared_play{Some("The package prerequisite is encrypted. Install / update VC++ in this game's existing Proton prefix before playing.")}else{None},
         "cloudSaves":false,"cloudReason":"Manual cloud-save preview is not available."}))
}
// Reserve the operation before its first asynchronous step. These commands may
// change captured inputs or start another prefix writer; read-only UI remains live.
pub(crate) fn blocks_mutation(method: &str) -> bool {
    matches!(
        method,
        "launch-game"
            | "install-game-vc-runtime"
            | "login"
            | "import-game"
            | "update-game"
            | "update-settings"
            | "start-install"
            | "update-installed-game"
            | "install-game-content"
            | "resume-download"
            | "pause-download"
            | "cancel-download"
            | "add-game-library"
            | "set-default-game-library"
            | "remove-game-library"
            | "remove-game"
            | "set-store-market"
            | "runtime-family-install"
            | "runtime-family-import"
            | "runtime-rollback"
            | "runtime-install"
            | "runtime-install-nexus"
            | "runtime-rollback-preview"
            | "backend-update"
            | "backend-import"
            | "component-updates-apply"
            | "component-updates-retry"
    )
}
pub(crate) type Progress = Arc<Mutex<String>>;
pub(crate) fn phase(progress: &Progress, message: impl Into<String>) {
    if let Ok(mut value) = progress.lock() {
        *value = message.into();
    }
}
fn digest(mut file: &File) -> io::Result<String> {
    let mut h = Sha256::new();
    let mut count = 0;
    let mut bytes = [0; 65536];
    loop {
        let n = file.read(&mut bytes)?;
        if n == 0 {
            break;
        }
        count += n as u64;
        if count > MAX_INSTALLER {
            return Err(invalid("The VC++ installer exceeds its limit"));
        }
        h.update(&bytes[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}
fn cache_directory(data: &Path) -> io::Result<File> {
    let root = directory(data)?;
    let owner = fs::metadata("/proc/self")?.uid();
    let info = root.metadata()?;
    crate::core::check_game_data_container(data, &info, owner)?;
    match fs::DirBuilder::new()
        .mode(0o700)
        .create(beneath(&root).join("prerequisites"))
    {
        Ok(()) => root.sync_all()?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    let cache = descend(root.try_clone()?, Path::new("prerequisites"), Some(owner))?;
    if info.mode() & 0o020 != 0 {
        use crate::core_install_state::evidence::mount_id;
        if mount_id(&cache)? != mount_id(&root)? {
            return Err(invalid("The prerequisite cache crosses a mount"));
        }
    }
    Ok(cache)
}
fn verified(cache: &File) -> io::Result<Option<File>> {
    let path = beneath(cache).join(format!("vc_redist.x64-{VERSION}.exe"));
    match owned_read(&path, MAX_INSTALLER, 0o022) {
        Ok(mut file) => {
            if digest(&file)? != SHA {
                return Ok(None);
            }
            file.rewind()?;
            Ok(Some(file))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
fn download(cache: &File, cancel: &AtomicBool, progress: &Progress) -> io::Result<File> {
    check(cancel)?;
    if let Some(file) = verified(cache)? {
        return Ok(file);
    }
    phase(
        progress,
        format!("Downloading verified Microsoft VC++ {VERSION}..."),
    );
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(300)))
        .timeout_recv_response(Some(Duration::from_secs(15)))
        .timeout_recv_body(Some(Duration::from_secs(300)))
        .timeout_per_read(Some(Duration::from_secs(3)))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_resolve(Some(Duration::from_secs(15)))
        .max_redirects(0)
        .build();
    let mut response = ureq::Agent::new_with_config(config)
        .get(URL)
        .call()
        .map_err(|_| invalid("Microsoft VC++ download failed. No installer was executed."))?;
    let mut temporary = tempfile::NamedTempFile::new_in(beneath(cache))?;
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    let mut hash = Sha256::new();
    let mut downloaded = 0u64;
    let mut buffer = [0; 65536];
    let mut reader = response.body_mut().as_reader();
    loop {
        check(cancel)?;
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        downloaded += count as u64;
        if downloaded > MAX_INSTALLER {
            return Err(invalid("The VC++ download exceeds its limit"));
        }
        temporary.write_all(&buffer[..count])?;
        hash.update(&buffer[..count]);
        phase(
            progress,
            format!(
                "Downloading Microsoft VC++: {} MiB",
                downloaded / 1024 / 1024
            ),
        );
    }
    check(cancel)?;
    if format!("{:x}", hash.finalize()) != SHA {
        return Err(invalid(
            "Microsoft VC++ SHA-256 verification failed. Nothing was executed.",
        ));
    }
    temporary.as_file().sync_all()?;
    temporary
        .persist(beneath(cache).join(format!("vc_redist.x64-{VERSION}.exe")))
        .map_err(|e| e.error)?;
    cache.sync_all()?;
    verified(cache)?.ok_or_else(|| invalid("The verified VC++ installer is unavailable"))
}
fn command(
    plan: &Shared,
    executable: &Path,
    display: &[(&'static str, std::ffi::OsString)],
) -> io::Result<Command> {
    plan.verify()?;
    let mut command = Command::new(executable);
    command
        .env_clear()
        .envs(display.iter().map(|(k, v)| (*k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    crate::core_proton::environment(
        &mut command,
        &plan.root,
        &plan.compat,
        &plan.home,
        plan.host_libraries,
    )?;
    command
        .env("WINEDLLOVERRIDES", &plan.wine_overrides)
        .env("WINEDEBUG", "-all");
    Ok(command)
}
struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(self.0.id() as i32),
                nix::sys::signal::Signal::SIGKILL,
            );
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
fn stop_group(child: &Child) {
    let pid = nix::unistd::Pid::from_raw(child.id() as i32);
    let _ = nix::sys::signal::killpg(pid, nix::sys::signal::Signal::SIGTERM);
    let _ = nix::sys::signal::killpg(pid, nix::sys::signal::Signal::SIGKILL);
}
fn execute(
    plan: &Shared,
    installer: &Path,
    display: &[(&'static str, std::ffi::OsString)],
    cancel: &AtomicBool,
    progress: &Progress,
) -> io::Result<()> {
    run_quiet_prefix_installer(plan, installer, display, cancel, progress, "Microsoft VC++")?;
    Ok(())
}

/// Run a previously verified standalone prerequisite under the caller's
/// captured prefix lease. Never start the title or any named service here.
pub(crate) fn run_quiet_prefix_installer(
    plan: &Shared,
    installer: &Path,
    display: &[(&'static str, std::ffi::OsString)],
    cancel: &AtomicBool,
    progress: &Progress,
    component: &'static str,
) -> io::Result<std::process::ExitStatus> {
    let check = || if cancel.load(Ordering::Acquire) {
        Err(io::Error::new(io::ErrorKind::Interrupted, format!("{component} installation cancelled.")))
    } else { Ok(()) };
    check()?;
    phase(
        progress,
        format!("Installing {component} into this game's Proton prefix..."),
    );
    let mut owner = crate::core_proton::ServerOwner::capture(plan, display)?;
    let mut child = OwnedChild(
        command(plan, &plan.root.join("proton"), display)?
            .current_dir(installer.parent().ok_or_else(|| invalid("Missing private installer directory"))?)
            .args([
                std::ffi::OsStr::new("run"),
                installer.as_os_str(),
                std::ffi::OsStr::new("/install"),
                std::ffi::OsStr::new("/quiet"),
                std::ffi::OsStr::new("/norestart"),
            ])
            .spawn()?,
    );
    let deadline = Instant::now() + Duration::from_secs(300);
    let mut interrupted = false;
    let status = loop {
        if !interrupted && (cancel.load(Ordering::Acquire) || Instant::now() >= deadline) {
            interrupted = true;
            stop_group(&child.0);
            phase(
                progress,
                format!("Stopping the owned {component} installer and waiting for its prefix to settle..."),
            );
        }
        if let Some(status) = child.0.try_wait()? {
            break status;
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    let stopped = owner.settle(cancel, deadline)?;
    check()?;
    if interrupted || stopped || Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("{component} installation timed out. The owned prefix was stopped before release."),
        ));
    }
    Ok(status)
}
fn confirm(compat: &Path) -> io::Result<String> {
    installed(compat)?.filter(|v|at_least(v,VERSION)).ok_or_else(||invalid("The installer exited without registering the required Microsoft VC++ version. Installation was not marked complete."))
}
fn install_verified(
    plan: &Shared,
    cache: &File,
    file: &File,
    display: &[(&'static str, std::ffi::OsString)],
    cancel: &AtomicBool,
    progress: &Progress,
) -> io::Result<String> {
    let staged = tempfile::Builder::new().prefix(".nexus-vc-run-").tempdir_in(beneath(cache))?;
    // Wine receives an .exe name, backed by the exact verified, open inode.
    let installer = staged.path().canonicalize()?.join("vc_redist.x64.exe");
    symlink(format!("/proc/{}/fd/{}", std::process::id(), file.as_raw_fd()), &installer)?;
    execute(plan, &installer, display, cancel, progress)?;
    let current = confirm(&plan.compat)?;
    check(cancel)?;
    Ok(current)
}

/// Continue the same owned Play attempt, using its already-prepared prefix.
/// No second runtime/profile lookup, no transfer loan writes, no offline fetch.
pub(crate) fn automatic_after_prepare(
    required:bool, context:&crate::core_runtime::Context, plan:&Shared,
    display:&[(&'static str,std::ffi::OsString)],
    offline:bool, borrowed_download:bool, cancel:&AtomicBool, progress:&Progress,
) -> io::Result<()> {
    if !required { return Ok(()); }
    let installed=installed(&plan.compat)?;
    if !automatic_install_needed(required,installed.as_deref(),borrowed_download)? { return Ok(()); }
    check(cancel)?;
    let cache=cache_directory(&context.data_root)?;
    let file=if offline {
        verified(&cache)?.ok_or_else(||invalid("Connect to the internet once to install the Microsoft VC++ runtime required by this game."))?
    } else {
        download(&cache,cancel,progress)?
    };
    install_verified(plan,&cache,&file,display,cancel,progress)?;
    phase(progress,"");
    Ok(())
}

fn run(
    profile: &Path,
    game: &Value,
    cancel: &AtomicBool,
    progress: &Progress,
) -> io::Result<Value> {
    check(cancel)?;
    let owner = fs::metadata("/proc/self")?.uid();
    let lease = profile_directory(profile, owner)?;
    if lease.metadata()?.mode() & 0o077 != 0 {
        return Err(invalid("The launcher profile is not private"));
    }
    lease
        .try_lock()
        .map_err(|_| invalid("Another operation owns this launcher profile"))?;
    let fresh = crate::core::snapshot(profile)?;
    if !fresh["games"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|g| g == game))
    {
        return Err(invalid(
            "The game changed before VC++ installation. Open its details again.",
        ));
    }
    let _ = crate::core_play::game_path(profile, game)?;
    let managed_import = crate::core_runtime::requires_managed_import(game);
    let root = if managed_import {
        crate::core_runtime::root_for_game(&fresh, game)?
    } else {
        crate::core_runtime::configured_root(&fresh)?
    };
    let _runtime_lease = if managed_import {
        crate::core_runtime_import::hold_runtime(&root)?
    } else {
        None
    };
    let data = crate::core_game_settings::prefix_root(game, &root)?;
    let original = crate::core_runtime::capture(&root, Some(&data), game)?;
    let title_prefix = crate::core_proton::title_prefix(&original, game, &fresh)?;
    let context = title_prefix.as_ref().unwrap_or(&original);
    if let Some(current) = installed_for_context(&original)?.filter(|v| at_least(v, VERSION))
    {
        return Ok(json!({"status":"complete","changed":false,"version":current}));
    }
    let cache = cache_directory(&context.data_root)?;
    let file = download(&cache, cancel, progress)?;
    check(cancel)?;
    let home = game["importedRuntimeContext"]["home"]
        .as_str()
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .ok_or_else(|| invalid("The original desktop HOME is unavailable"))?;
    crate::play_context::validate_home(&home)?;
    let display: Vec<_> = [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XAUTHORITY",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "LIBGL_ALWAYS_SOFTWARE",
    ]
    .into_iter()
    .filter_map(|k| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty() && v.len() <= 4096)
            .map(|v| (k, v))
    })
    .collect();
    if !display
        .iter()
        .any(|(k, _)| matches!(*k, "DISPLAY" | "WAYLAND_DISPLAY"))
    {
        return Err(invalid("The desktop display is unavailable"));
    }
    phase(progress, "Preparing the captured Proton prefix...");
    if let Some(proposed) = title_prefix.as_ref() {
        check(cancel)?;
        crate::core_proton::reserve_title_prefix(profile, &lease, game, &original, proposed)?;
    }
    let prepared = crate::core_proton::prepare(context, &home, &display, cancel, None)?;
    let plan = Shared::capture(
        &context.runtime.root,
        &context.paths.compatibility,
        &home,
        prepared.host_libraries,
        prepared.wine_overrides.clone(),
    )?;
    let current = install_verified(&plan, &cache, &file, &display, cancel, progress)?;
    drop(prepared);
    Ok(json!({"status":"complete","changed":true,"version":current}))
}
pub(crate) struct Operation {
    pub request: String,
    pub game_id: String,
    title: String,
    cancel: Arc<AtomicBool>,
    progress: Progress,
    job: Option<JoinHandle<io::Result<Value>>>,
}
impl Operation {
    pub fn start(profile: &Path, request: &str, game: Value) -> Self {
        let profile = profile.to_owned();
        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new("Checking the captured game prefix...".into()));
        let flag = cancel.clone();
        let phase = progress.clone();
        let game_id = game["id"].as_str().unwrap_or("").to_owned();
        let title = game["title"].as_str().unwrap_or("").to_owned();
        let job = std::thread::spawn(move || run(&profile, &game, &flag, &phase));
        Self {
            request: request.into(),
            game_id,
            title,
            cancel,
            progress,
            job: Some(job),
        }
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
    pub fn projection(&self) -> Value {
        json!({"id":format!("vc-{}",self.game_id),"requestId":self.request,"gameId":self.game_id,"title":self.title,"kind":"vc-runtime","status":if self.cancelled(){"stopping"}else{"preparing"},"phase":self.progress.lock().map(|v|v.clone()).unwrap_or_else(|_|"Waiting for prerequisite operation".into())})
    }
    pub fn poll(&mut self) -> Option<io::Result<Value>> {
        if !self.job.as_ref().is_some_and(|j| j.is_finished()) {
            return None;
        }
        Some(
            self.job
                .take()
                .unwrap()
                .join()
                .unwrap_or_else(|_| Err(invalid("The VC++ worker could not complete"))),
        )
    }
}
impl Drop for Operation {
    fn drop(&mut self) {
        self.cancel();
        if let Some(job) = self.job.take() {
            let _ = job.join();
        }
    }
}
#[cfg(test)]
#[path = "core_vc_runtime_tests.rs"]
mod tests;
