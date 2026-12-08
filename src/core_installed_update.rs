//! Original launcher flow: drive the pinned SDK's in-place updater and resume
//! the same owned game using its existing recovery files. No separate payload UI.
use super::*;
use crate::core::{beneath, profile_directory};
use crate::core_install::{DownloadPlay, PlayTransfer};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};

const PREFIX: &str = "rust-game-update-";
const MAX: u64 = 32768;

pub(super) fn requires_recovery(path:&Path)->io::Result<bool> {
    match fs::symlink_metadata(path.join(".nexus-update-incomplete-v1")) {
        Ok(_)=>Ok(true),
        Err(error) if error.kind()==io::ErrorKind::NotFound=>Ok(false),
        Err(error)=>Err(error),
    }
}

fn owner() -> io::Result<u32> {
    Ok(fs::metadata("/proc/self")?.uid())
}
pub(crate) fn valid_task(id: &str) -> bool {
    id.strip_prefix("update-").is_some_and(|s| {
        s.len() == 32
            && s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}
fn name(id: &str) -> io::Result<String> {
    if !valid_task(id) {
        return Err(invalid("Invalid update queue id"));
    }
    Ok(format!("{PREFIX}{id}.json"))
}
fn receipt(dir: &File, uid: u32, id: &str) -> io::Result<(Value, fs::Metadata)> {
    let mut flags = OpenOptions::new();
    flags
        .read(true)
        .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits());
    let file = flags.open(beneath(dir).join(name(id)?))?;
    let m = file.metadata()?;
    if !m.is_file() || m.uid() != uid || m.mode() & 0o077 != 0 || m.nlink() != 1 || m.len() > MAX {
        return Err(invalid("Unsafe saved update"));
    }
    let mut data = Vec::new();
    file.take(MAX + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX {
        return Err(invalid("Saved update record is too large"));
    }
    let row: Value = serde_json::from_slice(&data).map_err(|_| invalid("Invalid saved update"))?;
    if row["schema"] != 1
        || row["id"] != id
        || !matches!(row["status"].as_str(), Some("pending" | "completed"))
        || !row["gameId"]
            .as_str()
            .is_some_and(crate::game_shortcuts::valid_id)
        || !row["productId"].as_str().is_some_and(product_id)
        || !row["baseProductId"].as_str().is_some_and(product_id)
        || !row["contentId"].as_str().is_some_and(content_id)
        || !row["market"].as_str().is_some_and(market_code)
        || !row["accountKey"]
            .as_str()
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        || !row["packageName"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
        || !row["destination"].as_str().is_some_and(|s| {
            s.len() <= 4096 && Path::new(s).is_absolute() && !s.chars().any(char::is_control)
        })
        || !row["title"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
    {
        return Err(invalid("Invalid saved update fields"));
    }
    Ok((row, m))
}
fn save(dir: &File, id: &str, row: &Value, new: bool) -> io::Result<()> {
    let path = beneath(dir).join(name(id)?);
    let bytes = serde_json::to_vec(row).map_err(io::Error::other)?;
    if bytes.len() as u64 > MAX {
        return Err(invalid("Saved update record is too large"));
    }
    let mut tmp = tempfile::NamedTempFile::new_in(beneath(dir))?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    if new {
        tmp.persist_noclobber(path).map_err(|e| e.error)?;
    } else {
        tmp.persist(path).map_err(|e| e.error)?;
    }
    dir.sync_all()
}
fn public_row(row: &Value, status: &str) -> Value {
    json!({"id":row["id"],"title":row["title"],"productId":row["productId"],"kind":"update","gameId":row["gameId"],"destination":row["destination"],"status":status,"downloadedBytes":row["downloadedBytes"],"recovered":status=="paused","canResumeRecovered":status=="paused"})
}
pub(crate) fn projection(dir: &File, uid: u32) -> io::Result<Vec<Value>> {
    let mut rows = Vec::new();
    for (n, entry) in fs::read_dir(beneath(dir))?.enumerate() {
        if n >= 2048 {
            return Err(invalid("Too many profile records"));
        }
        let name = entry?.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_prefix(PREFIX)?.strip_suffix(".json"))
            .filter(|s| valid_task(s))
        else {
            continue;
        };
        let (row, _) = receipt(dir, uid, id)?;
        rows.push(public_row(
            &row,
            if row["status"] == "completed" {
                "completed"
            } else {
                "paused"
            },
        ));
    }
    rows.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    Ok(rows)
}
pub(crate) fn folder(profile: &Path, id: &str) -> io::Result<Value> {
    let uid = owner()?;
    let dir = profile_directory(profile, uid)?;
    let (row, _) = receipt(&dir, uid, id)?;
    let game = checked_game(profile, &dir, uid, &row)?;
    let mut folder = crate::core_folders::game(profile, &game)?;
    folder["id"] = id.into();
    Ok(folder)
}

pub(crate) fn version(dir: &File, uid: u32, id: &str) -> io::Result<String> {
    receipt(dir,uid,id).map(|(_,meta)|version_key(&meta))
}
pub(super) fn checkpoint_identity(dir:&File,uid:u32,id:&str)->io::Result<(String,Value)> {
    let (row,meta)=receipt(dir,uid,id)?;
    if row["status"]!="pending" {return Err(invalid("This update is already finished"));}
    Ok((version_key(&meta),row["market"].clone()))
}
fn version_key(m:&fs::Metadata)->String {
    format!(
        "{}:{}:{}:{}:{}:{}:{}",
        m.dev(),
        m.ino(),
        m.ctime(),
        m.ctime_nsec(),
        m.mtime(),
        m.mtime_nsec(),
        m.len()
    )
}
fn saved_game(profile: &Path, dir: &File, uid: u32, id: &str) -> io::Result<Value> {
    let state = crate::core::read_state(dir, uid)?;
    if let Some(game) = state["games"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|g| g["id"] == id && g["origin"] == "import")
    {
        return crate::core_import::project(game)
            .ok_or_else(|| invalid("The imported update target is no longer registered"));
    }
    crate::core_install_state::update_target(profile, dir, uid, id)
}
fn checked_game(profile: &Path, dir: &File, uid: u32, task: &Value) -> io::Result<Value> {
    let id = task["gameId"]
        .as_str()
        .ok_or_else(|| invalid("Missing game id"))?;
    let game = saved_game(profile, dir, uid, id)?;
    let proof = crate::core_folders::game(profile, &game)?;
    if game["path"] != task["destination"]
        || game["storeId"] != task["baseProductId"]
        || proof["device"] != task["device"]
        || proof["inode"] != task["inode"]
    {
        return Err(invalid(
            "The original game folder no longer matches this update",
        ));
    }
    Ok(game)
}
fn ensure_destination(
    profile: &Path,
    snapshot: &Value,
    game: &Value,
    path: &Path,
) -> io::Result<()> {
    let overlaps = |p: &Path| path.starts_with(p) || p.starts_with(path);
    if path == profile
        || profile.starts_with(path)
        || (path.starts_with(profile) && !path.starts_with(profile.join("Games")))
        || snapshot["settings"]["runtimeRoot"]
            .as_str()
            .is_some_and(|s| overlaps(Path::new(s)))
        || snapshot["games"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|other| other["id"] != game["id"])
            .any(|other| {
                other["path"]
                    .as_str()
                    .is_some_and(|p| overlaps(Path::new(p)))
            })
    {
        return Err(invalid(
            "The update folder overlaps another game, launcher data or a runtime",
        ));
    }
    Ok(())
}

pub(super) fn capture_target(profile: &Path, game: &str, id: &str, verified:Option<(&str,&str,&str)>) -> io::Result<Value> {
    if !crate::game_shortcuts::valid_id(game) {
        return Err(invalid("Choose an installed game"));
    }
    let uid = owner()?;
    let dir = profile_directory(profile, uid)?;
    let view = crate::core::snapshot(profile)?;
    let entry = view["games"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|g| g["id"] == game)
        .filter(|g| g["storeId"].as_str().is_some_and(product_id))
        .ok_or_else(|| invalid("No verified Store installation to update"))?;
    if projection(&dir, uid)?
        .iter()
        .any(|r| r["gameId"] == game && r["status"] == "paused")
    {
        return Err(invalid("Resume this game's update from Downloads"));
    }
    let path = Path::new(
        entry["path"]
            .as_str()
            .ok_or_else(|| invalid("Missing game path"))?,
    );
    ensure_destination(
        profile,
        &crate::core::snapshot_including_hidden(profile)?,
        entry,
        path,
    )?;
    let proof = crate::core_folders::game(profile, entry)?;
    let inspected = crate::core_import::inspect(path)?;
    if verified.is_some_and(|(product,expected_path,version)|entry["storeId"]!=product
        || path!=Path::new(expected_path) || entry["installedVersion"]!=version
        || inspected["installedVersion"]!=version || inspected["installState"]!="ready") {
        return Err(invalid("The installation changed since the update was checked"));
    }
    if inspected["storeId"] != entry["storeId"]
        || !matches!(
            inspected["installState"].as_str(),
            Some("ready" | "incomplete")
        )
    {
        return Err(invalid("No verified Store installation to update"));
    }
    // Only the SDK's in-place state is resumable here, not an incomplete initial install.
    if !crate::core_install_state::has_update_container(path, uid)? {
        return Err(invalid("Finish installing this game before updating it"));
    }
    let binding = json!({"schema":1,"id":id,"gameId":game,"baseProductId":entry["storeId"],"productId":entry["storeId"],"title":entry["title"],"destination":path,"device":proof["device"],"inode":proof["inode"],"packageName":inspected["packageName"],"status":"pending"});
    if !valid_queued_target(&binding,id) {return Err(invalid("Invalid installed update target"));}
    Ok(binding)
}

pub(super) fn valid_queued_target(row:&Value,id:&str)->bool {
    let text=|key:&str,max|row[key].as_str().is_some_and(|s|!s.is_empty()&&s.len()<=max&&!s.chars().any(char::is_control));
    valid_task(id) && row.as_object().is_some_and(|o|o.len()==11) && row["schema"]==1 && row["id"]==id && row["status"]=="pending"
        && row["gameId"].as_str().is_some_and(crate::game_shortcuts::valid_id)
        && row["productId"].as_str().is_some_and(product_id) && row["baseProductId"]==row["productId"]
        && text("title",512) && text("packageName",512) && text("destination",4096) && row["destination"].as_str().is_some_and(|p|Path::new(p).is_absolute())
        && ["device","inode"].iter().all(|&key|row[key].as_str().is_some_and(|s|s.parse::<u64>().is_ok()))
}

fn validate_play_lease(profile: &Path, uid: u32, lease: &File) -> io::Result<()> {
    if crate::core_entitlements::lease_owner(profile, lease).ok() != Some(uid) {
        return Err(invalid("The running game no longer owns this profile"));
    }
    Ok(())
}

fn check_play_target(
    prepared: &Prepared,
    profile: &Path,
    uid: u32,
    binding: &Value,
    path: &Path,
) -> io::Result<()> {
    validate_play_lease(profile, uid, prepared.lease())?;
    checked_game(profile, prepared.lease(), uid, binding)?;
    prepared.check_play_path(path)
}

fn check_play_update_outputs(path:&Path, dir:&File, uid:u32)->io::Result<()> {
    use std::{io::Read, os::unix::ffi::OsStrExt};
    use crate::core_install_state::evidence::mount_id;

    // The pinned streaming SDK stages package files before replacing them,
    // but opens its root cache directly with truncate. Reject aliases at its
    // fixed leaves, and submounts that could redirect a package path.
    let mount=mount_id(dir)?;
    let unsafe_output=||invalid("The update folder has unsafe scratch files or mounted paths and cannot be updated during Play");
    if requires_recovery(&beneath(dir))? {return Err(invalid("An interrupted update must wait until the game closes"));}
    let mut mounts=Vec::new();
    File::open("/proc/self/mountinfo")?.take(4*1024*1024+1).read_to_end(&mut mounts)?;
    if mounts.len()>4*1024*1024 {return Err(unsafe_output());}
    for line in mounts.split(|&byte|byte==b'\n').filter(|line|!line.is_empty()) {
        let field=line.split(|&byte|byte==b' ').nth(4).ok_or_else(unsafe_output)?;
        let mut decoded=Vec::with_capacity(field.len());
        let mut bytes=field.iter().copied();
        while let Some(byte)=bytes.next() {
            if byte!=b'\\' {decoded.push(byte);continue;}
            let a=bytes.next().filter(|ch|matches!(ch,b'0'..=b'3')).ok_or_else(unsafe_output)?-b'0';
            let b=bytes.next().filter(|ch|matches!(ch,b'0'..=b'7')).ok_or_else(unsafe_output)?-b'0';
            let c=bytes.next().filter(|ch|matches!(ch,b'0'..=b'7')).ok_or_else(unsafe_output)?-b'0';
            decoded.push(a*64+b*8+c);
        }
        let ancestor=Path::new(std::ffi::OsStr::from_bytes(&decoded));
        if ancestor!=path && ancestor.starts_with(path){return Err(unsafe_output());}
    }
    for leaf in [".xodus-streaming.msixvc",".xodus-streaming-tmp.msixvc",".nexus-streaming.lock",".nexus-streaming-v1.jsonl"] {
        let file=match OpenOptions::new().read(true).custom_flags(nix::libc::O_NOFOLLOW|nix::libc::O_NONBLOCK).open(beneath(dir).join(leaf)) {
            Ok(file)=>file,
            Err(error) if error.kind()==io::ErrorKind::NotFound && leaf!=".xodus-streaming.msixvc"=>continue,
            Err(_)=>return Err(unsafe_output()),
        };
        let m=file.metadata()?;
        if !m.is_file() || m.uid()!=uid || m.mode()&0o002!=0 || m.nlink()!=1 || mount_id(&file)?!=mount {
            return Err(unsafe_output());
        }
    }
    Ok(())
}

fn arm_play_update_destination(
    command: &mut std::process::Command,
    path: &Path,
    binding: &Value,
) -> io::Result<()> {
    use std::os::{fd::AsRawFd, unix::process::CommandExt};

    let dir = crate::core::directory(path)?;
    let meta = dir.metadata()?;
    let args: Vec<_> = command.get_args().collect();
    let relative_output = matches!(args.as_slice(), [store, portable, profile, _, subcommand, offer, output, ..]
        if *store == "--credential-store" && *portable == "portable" && *profile == "--profile"
            && *subcommand == "streaming" && binding["productId"].as_str().is_some_and(|id| *offer == id) && *output == ".");
    if binding["device"] != meta.dev().to_string()
        || binding["inode"] != meta.ino().to_string()
        || fs::read_link(beneath(&dir))? != path
        || command.get_current_dir() != Some(path)
        || !relative_output
    {
        return Err(invalid(
            "The update command no longer matches the original game folder",
        ));
    }
    check_play_update_outputs(path,&dir,meta.uid())?;
    // The SDK uses the relative output for its payload and recovery files.
    // Pin it to the checked directory even if the pathname changes at spawn.
    // SAFETY: this runs in the forked child and only calls fchdir and reads errno.
    unsafe {
        command.pre_exec(move || {
            if nix::libc::fchdir(dir.as_raw_fd()) == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        });
    }
    Ok(())
}

impl Queue {
    pub(super) fn start_queued_update(profile:&Path,configured:&str,binding:&Value,account:&str)->io::Result<Self> {
        let id=binding["id"].as_str().filter(|id|valid_queued_target(binding,id)).ok_or_else(||invalid("Invalid saved update target"))?;
        let uid=owner()?;let dir=profile_directory(profile,uid)?;
        checked_game(profile,&dir,uid,binding)?;
        Self::spawn_update(profile,configured,id.into(),binding.clone(),false,Some(account.into()),None)
    }

    pub(super) fn start_queued_update_during_play(
        profile: &Path,
        configured: &str,
        binding: &Value,
        account: &str,
        transfer: PlayTransfer,
    ) -> io::Result<Self> {
        let id = binding["id"]
            .as_str()
            .filter(|id| valid_queued_target(binding, id))
            .ok_or_else(|| invalid("Invalid saved update target"))?;
        if account.is_empty() || transfer.account != account {
            return Err(invalid(
                "The running game's Store account does not match this queued update",
            ));
        }
        let uid = owner()?;
        validate_play_lease(profile, uid, &transfer.lease)?;
        checked_game(profile, &transfer.lease, uid, binding)?;
        let path=Path::new(binding["destination"].as_str().unwrap());
        transfer.check_path(path)?;
        transfer.check_directory_entry_write(profile)?;
        transfer.check_path(&profile.join(name(id)?))?;
        check_play_update_outputs(path,&crate::core::directory(path)?,uid)?;
        Self::spawn_update(
            profile,
            configured,
            id.into(),
            binding.clone(),
            false,
            Some(account.into()),
            Some(transfer),
        )
    }

    pub(super) fn recover_update(profile: &Path, configured: &str, id: &str, account:&str) -> io::Result<Self> {
        let uid = owner()?;
        let dir = profile_directory(profile, uid)?;
        let (row, _) = receipt(&dir, uid, id)?;
        if row["status"] != "pending" {
            return Err(invalid("This update is already finished"));
        }
        checked_game(profile, &dir, uid, &row)?;
        Self::spawn_update(profile, configured, id.into(), row, true, Some(account.into()), None)
    }
    fn spawn_update(
        profile: &Path,
        configured: &str,
        id: String,
        binding: Value,
        recovering: bool,
        queued_account: Option<String>,
        during_play: Option<PlayTransfer>,
    ) -> io::Result<Self> {
        let row = Arc::new(Mutex::new(public_row(&binding, "queued")));
        let (send, rx) = Controls::new();
        let stopping = rx.stopping.clone();
        let (shared, task, profile, market) = (
            row.clone(),
            id.clone(),
            profile.to_owned(),
            configured.to_owned(),
        );
        let live=Arc::new(Mutex::new(false));let transfer=live.clone();
        let play_loan = Arc::new(Mutex::new(None));
        let loan = play_loan.clone();
        let worker = thread::Builder::new()
            .name("nexus-game-update".into())
            .spawn(move || {
                if let Err(error) = run(&profile, &market, &task, binding, recovering, queued_account.as_deref(), during_play, &shared, &rx, &transfer, &loan)
                {
                    let mut row = shared.lock().unwrap();
                    row["status"] = "failed".into();
                    row["error"] = error.to_string().into();
                    for key in ["canPause", "canCancel", "controlPending", "cancelling"] {
                        row[key] = false.into();
                    }
                }
            })?;
        Ok(Self {
            id,
            row,
            live,
            play_loan,
            stopping,
            send: Some(send),
            worker: Some(worker),
        })
    }
}

fn run(
    profile: &Path,
    configured: &str,
    id: &str,
    mut binding: Value,
    recovering: bool,
    queued_account: Option<&str>,
    during_play: Option<PlayTransfer>,
    row: &Mutex<Value>,
    rx: &Controls,
    live: &Mutex<bool>,
    play_loan: &Mutex<Option<DownloadPlay>>,
) -> io::Result<()> {
    let market = effective_market(configured)
        .ok_or_else(|| invalid("Choose a Store market before updating"))?;
    let uid = owner()?;
    let while_playing = during_play.is_some();
    let ordinary_dir = (!while_playing)
        .then(|| profile_directory(profile, uid))
        .transpose()?;
    let offer = binding["productId"].as_str().unwrap().to_owned();
    let wanted = if recovering {
        Some(binding["contentId"].as_str().unwrap())
    } else {
        None
    };
    let prepared = match during_play {
        Some(transfer) => Prepared::capture_update_during_play(
            profile, configured, &market, &offer, wanted, transfer,
        )?,
        None => Prepared::capture_update(profile, configured, &market, &offer, wanted)?,
    };
    let dir = ordinary_dir.as_ref().unwrap_or_else(|| prepared.lease());
    if queued_account.is_some_and(|owner|!prepared.account_matches(owner)) {
        return Err(invalid("The current Store account no longer matches this queued update"));
    }
    let (base, content, account) = prepared.update_binding();
    if binding["baseProductId"] != base
        || (recovering && (binding["market"] != market || binding["accountKey"] != account))
    {
        return Err(invalid(
            "The saved update belongs to another package, Store market or account",
        ));
    }
    let game = checked_game(profile, dir, uid, &binding)?;
    let path = PathBuf::from(binding["destination"].as_str().unwrap());
    let snapshot = crate::core::snapshot_including_hidden(profile)?;
    ensure_destination(profile, &snapshot, &game, &path)?;
    if !recovering
        && (!crate::core::snapshot(profile)?["games"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|g| g["id"] == game["id"])
            || crate::core_import::inspect(&path)?["packageName"] != binding["packageName"]
            || projection(dir, uid)?
                .iter()
                .any(|r| r["gameId"] == game["id"] && r["status"] == "paused"))
    {
        return Err(invalid(
            "The saved installation changed or already has an update",
        ));
    }
    if !crate::core_install_state::has_update_container(&path, uid)? {
        return Err(invalid("The installed update container is missing"));
    }
    let mut command = prepared.installed_update_command(configured, &path)?;
    if while_playing {
        check_play_target(&prepared, profile, uid, &binding, &path)?;
        prepared.check_play_path(&profile.join(name(id)?))?;
        check_play_update_outputs(&path,&crate::core::directory(&path)?,uid)?;
    }
    if !recovering {
        binding["market"] = market.into();
        binding["contentId"] = content.into();
        binding["accountKey"] = account.into();
        save(dir, id, &binding, true)?;
    }
    let completion = Completion {
        profile,
        dir,
        uid,
        id,
        binding,
    };
    if imported::draining_before_spawn(rx) {
        return Ok(());
    }
    let loan = prepared.lend_play(&command).and_then(|loan| {
        // Only lend for the recorded directory identity; do not change transfer admission.
        checked_game(profile, dir, uid, &completion.binding)?;
        Ok(loan)
    }).ok();
    if let Ok(mut slot) = play_loan.lock() {
        *slot = loan;
    }
    let result = drive_with_limit(
        profile,
        live,
        &mut command,
        |command| {
            if while_playing {
                check_play_target(&prepared, profile, uid, &completion.binding, &path)?;
                arm_play_update_destination(command, &path, &completion.binding)?;
            }
            Job::spawn_installed_update(command, completion)
        },
        row,
        rx,
    );
    if let Ok(mut slot) = play_loan.lock() {
        *slot = None;
    }
    if let Err(error)=&result {
        if crate::core_content_license::Failure::from_io(error)==Some(crate::core_content_license::Failure::PackageMetadata)
            && zip_update_header(&path,uid).unwrap_or(false) {
            return Err(invalid("Microsoft Store sent an update in a package format Nexus cannot install yet."));
        }
    }
    result.map(|_| ())
}

// Read only the pinned install folder's partial package header, never arbitrary
// backend stderr or archive contents. This changes presentation, not recovery.
fn zip_update_header(path:&Path,uid:u32)->io::Result<bool> {
    let root=crate::core::directory(path)?;
    let mut file=OpenOptions::new().read(true)
        .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW|nix::fcntl::OFlag::O_NONBLOCK).bits())
        .open(beneath(&root).join(".xodus-streaming-tmp.msixvc"))?;
    let meta=file.metadata()?;
    if !meta.is_file() || meta.uid()!=uid || meta.nlink()!=1 {return Ok(false);}
    let mut header=[0;4];
    file.read_exact(&mut header)?;
    Ok(header==*b"PK\x03\x04")
}

pub(crate) struct Completion<'a> {
    profile: &'a Path,
    dir: &'a File,
    uid: u32,
    id: &'a str,
    binding: Value,
}
impl Completion<'_> {
    pub(crate) fn finish(mut self, bytes: u64) -> io::Result<u64> {
        let saved = checked_game(self.profile, self.dir, self.uid, &self.binding)?;
        let path = Path::new(self.binding["destination"].as_str().unwrap());
        let fresh = crate::core_import::inspect(path)?;
        if fresh["installState"] != "ready"
            || fresh["storeId"] != self.binding["baseProductId"]
            || fresh["packageName"] != self.binding["packageName"]
        {
            return Err(invalid(
                "The installed update did not finish with the expected game and package",
            ));
        }
        if saved["origin"] == "import" {
            crate::core_import::refresh_after_update(self.dir, self.uid, &saved, &fresh)?;
        } else {
            let fd = crate::core::directory(path)?;
            crate::core_install_state::verified_game(
                &fd,
                fresh["storeId"].as_str().unwrap(),
                self.uid,
            )?;
        }
        self.binding["status"] = "completed".into();
        self.binding["downloadedBytes"] = bytes.into();
        save(self.dir, self.id, &self.binding, false)?;
        Ok(bytes)
    }
}

#[cfg(test)]
#[path = "core_installed_update_tests.rs"]
mod tests;
