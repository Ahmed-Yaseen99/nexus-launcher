//! Explicit imported-parent DLC admission and no-overwrite publication.
//! Does not turn an imported base into a native installation receipt.
#[path="core_import_content_records.rs"]
mod records;
pub(crate) use records::Recovery;
pub(crate) fn record_info(profile:&Path,id:&str)->io::Result<Value>{records::info(profile,id)}
pub(crate) fn record_version(dir:&File,id:&str)->io::Result<String>{records::version(dir,id)}
pub(crate) fn record_exists(profile:&Path,id:&str)->io::Result<bool>{match record_info(profile,id){Ok(_)=>Ok(true),Err(e)if e.kind()==io::ErrorKind::NotFound=>Ok(false),Err(e)=>Err(e)}}
pub(crate) fn projection(profile:&Path,dir:&File,games:&[Value])->io::Result<Vec<Value>>{records::projection(profile,dir,games)}
pub(crate) fn folder(profile:&Path,id:&str)->io::Result<(PathBuf,File)>{records::folder(profile,id)}
pub(crate) fn install_supported(game:&Value)->bool{(
 ||->io::Result<bool>{if game["origin"]!="import"||game["installState"]!="ready"{return Ok(false);}let base=Dir::base(Path::new(game["path"].as_str().ok_or_else(||invalid("Missing base"))?))?;let root=Dir::open(&Path::new(game["importedRuntimeContext"]["dataRoot"].as_str().ok_or_else(||invalid("Missing data root"))?).canonicalize()?)?;let target=root.path.join("content").join(content_key(game["id"].as_str().ok_or_else(||invalid("Missing base ID"))?,&base.path));Ok(!target.starts_with(&base.path)&&!base.path.starts_with(&target))})().unwrap_or(false)}
use crate::core::{beneath, descend, directory, invalid, profile_directory, snapshot};
use crate::core_entitlements::{self as rights, LibraryProof};
use crate::core_install::{DownloadPlay, PlayTransfer};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
    process::Command,
    sync::{atomic::AtomicBool, Arc},
};
const FLAGS: i32 = (nix::fcntl::OFlag::O_NOFOLLOW.bits() | nix::fcntl::OFlag::O_NONBLOCK.bits());
fn owner() -> io::Result<u32> {
    Ok(fs::metadata("/proc/self")?.uid())
}
fn slug(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
struct Dir {
    path: PathBuf,
    fd: File,
    forbidden: u32,
}
impl Dir {
    fn open(path: &Path) -> io::Result<Self> {
        Self::open_with_mask(path, 0o022)
    }
    fn base(path: &Path) -> io::Result<Self> {
        Self::open_with_mask(path, crate::core::GAME_DATA_FORBIDDEN)
    }
    fn open_with_mask(path: &Path, forbidden: u32) -> io::Result<Self> {
        let fd = directory(path)?;
        let m = fd.metadata()?;
        if m.uid() != owner()? || m.mode() & forbidden != 0 || path.canonicalize()? != path {
            return Err(invalid(
                "Content directory must be canonical, owned and not writable by others",
            ));
        }
        Ok(Self {
            path: path.into(),
            fd,
            forbidden,
        })
    }
    fn check(&self) -> io::Result<()> {
        let a = self.fd.metadata()?;
        let b = fs::symlink_metadata(&self.path)?;
        if !b.is_dir()
            || (a.dev(), a.ino()) != (b.dev(), b.ino())
            || b.uid() != owner()?
            || b.mode() & self.forbidden != 0
            || self.path.canonicalize()? != self.path
        {
            return Err(invalid("Content directory identity changed"));
        }
        Ok(())
    }
    fn child(&self, name: &str) -> io::Result<Self> {
        self.check()?;
        if !slug(name) {
            return Err(invalid("Invalid managed content directory"));
        }
        match fs::DirBuilder::new()
            .mode(0o700)
            .create(beneath(&self.fd).join(name))
        {
            Ok(()) => self.fd.sync_all()?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        let result = Self::open(&self.path.join(name))?;
        self.check()?;
        Ok(result)
    }
    fn content_dir_during_play(&self, play: &PlayTransfer) -> io::Result<Self> {
        self.check()?;
        play.check_directory_entry_write(&self.path)?;
        let path = self.path.join("content");
        match Self::open(&path) {
            Ok(dir) => Ok(dir),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // Checking the whole common directory is necessary only when
                // creating it. Existing sibling buckets remain independent.
                play.check_path(&path)?;
                self.child("content")
            }
            Err(error) => Err(error),
        }
    }
}
fn selected_game(profile: &Path, id: &str) -> io::Result<Value> {
    snapshot(profile)?["games"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|g| g["id"] == id && g["origin"] == "import" && g["installState"] == "ready")
        })
        .cloned()
        .ok_or_else(|| invalid("Choose a ready imported base game"))
}
fn signature(game: &Value) -> Value {
    let mut out = json!({});
    for key in [
        "id",
        "path",
        "storeId",
        "origin",
        "importIdentity",
        "importedRuntimeContext",
        "executable",
    ] {
        out[key] = game[key].clone();
    }
    out
}
fn read_target(profile:&Path,id:&str)->io::Result<(Value,Dir,Dir)> {
    let game = selected_game(profile, id)?;
    let (_, path) = crate::core_play::game_path(profile, &game)?;
    let base = Dir::base(&path)?;
    let root = game["importedRuntimeContext"]["dataRoot"]
        .as_str()
        .map(Path::new)
        .ok_or_else(|| invalid("The imported game has no recorded content data root"))?;
    let root = Dir::open(&root.canonicalize()?)?;
    let destination = root.path.join("content").join(content_key(
        game["id"]
            .as_str()
            .ok_or_else(|| invalid("Missing imported identity"))?,
        &base.path,
    ));
    if destination.starts_with(&base.path) || base.path.starts_with(&destination) {
        return Err(invalid("Content storage overlaps the base game"));
    }
    Ok((game,base,root))
}

fn target_key(game:&Value,base:&Dir,root:&Dir)->io::Result<String> {
    base.check()?;
    root.check()?;
    let base_meta=base.fd.metadata()?;
    let root_meta=root.fd.metadata()?;
    let value=json!([signature(game),base.path,base_meta.dev(),base_meta.ino(),root.path,root_meta.dev(),root_meta.ino()]);
    Ok(format!("{:x}",Sha256::digest(serde_json::to_vec(&value).map_err(io::Error::other)?)))
}

/// Verify and bind the current imported parent without taking the transfer lease or creating a stage.
pub(crate) fn queued_target(profile:&Path,id:&str)->io::Result<String> {
    let (game,base,root)=read_target(profile,id)?;
    target_key(&game,&base,&root)
}

fn play_paths(lease: &File, game: &Value, base: &Dir, root: &Dir, task: &str, product: &str) -> io::Result<Vec<PathBuf>> {
    if !slug(task) || !rights::product_id(product) {
        return Err(invalid("Invalid imported content task"));
    }
    base.check()?;
    root.check()?;
    let content = root.path.join("content");
    let bucket = content.join(content_key(game["id"].as_str().ok_or_else(|| invalid("Missing imported identity"))?, &base.path));
    let stage = bucket.join(format!("stage-{task}"));
    let destination = bucket.join(product);
    // A bind alias of the imported parent is not a suitable publication
    // target even if it is disjoint from the other, running game.
    let base_scope = crate::core_install::PlayPaths::capture(vec![base.path.clone()])?;
    for path in [&bucket, &stage, &destination] {
        base_scope.check(path)?;
    }
    let mut paths = vec![
        base.path.clone(),
        root.path.join(".nexus-content.lock"),
        bucket,
        stage,
        destination,
        // The journal's temporary file is a new regular sibling, not an
        // existing directory (the default Games library can be in this profile).
        fs::read_link(beneath(lease))?.join(records::name(task)?),
    ];
    match Dir::open(&content) {
        Ok(_) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => paths.push(content),
        Err(error) => return Err(error),
    }
    Ok(paths)
}

/// No profile, content lock, bucket, stage or journal is created by dispatch preflight.
pub(crate) fn queued_play_paths(profile: &Path, parent: &str, id: &str, product: &str) -> io::Result<Vec<PathBuf>> {
    let (game, base, root) = read_target(profile, parent)?;
    let lease = profile_directory(profile, owner()?)?;
    play_paths(&lease, &game, &base, &root, id, product)
}

fn check_play_paths(play: &PlayTransfer, lease: &File, game: &Value, base: &Dir, root: &Dir, task: &str, product: &str) -> io::Result<()> {
    for path in play_paths(lease, game, base, root, task, product)? {
        play.check_path(&path)?;
    }
    play.check_directory_entry_write(&fs::read_link(beneath(lease))?)?;
    play.check_directory_entry_write(&root.path)
}

fn play_account_current(profile: &Path, play: &PlayTransfer) -> io::Result<()> {
    let auth = crate::core_account::status(profile)?;
    if auth["stored"] != true || auth["username"].as_str() != Some(play.account.as_str()) {
        return Err(invalid("The active Store account changed"));
    }
    Ok(())
}

fn reserve_root(root: &Dir) -> io::Result<File> {
    root.check()?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(FLAGS)
        .open(beneath(&root.fd).join(".nexus-content.lock"))?;
    let m = file.metadata()?;
    if !m.is_file() || m.nlink() != 1 || m.uid() != owner()? || m.mode() & 0o077 != 0 {
        return Err(invalid("Unsafe shared content reservation"));
    }
    file.try_lock().map_err(|_| invalid("The shared content root is busy"))?;
    Ok(file)
}

fn current_access(proof: &LibraryProof, id: &str) -> bool {
    proof.expiry > chrono::Utc::now()
        && proof.entries.get(id).is_some_and(|(kind, until)| {
            matches!(*kind, "owned" | "gamepass") && *until > chrono::Utc::now()
        })
}
/// Holds the profile and shared data-root reservations during license checks
/// and transfer. Every imported game/profile using the data root shares its lock.
pub(crate) struct Reservation {
    profile: PathBuf,
    lease: File,
    root: Dir,
    base: Dir,
    game: Value,
    configured: String,
    market: String,
    parallel: u8,
    product: String,
    global: Option<File>,
    play: Option<(PlayTransfer, String)>,
}
impl Reservation {
    pub(crate) fn profile_path(&self) -> &Path { &self.profile }
    pub fn capture(profile: &Path, id: &str, product: &str, configured: &str) -> io::Result<Self> {
        Self::capture_inner(profile, id, product, configured, true, None, None)
    }
    pub(crate) fn capture_queued(profile:&Path,id:&str,product:&str,configured:&str,key:&str)->io::Result<Self> {
        Self::capture_inner(profile,id,product,configured,true,Some(key),None)
    }
    pub(crate) fn capture_queued_during_play(
        profile: &Path, id: &str, product: &str, configured: &str, key: &str, task: &str, transfer: PlayTransfer,
    ) -> io::Result<Self> {
        Self::capture_inner(profile, id, product, configured, true, Some(key), Some((transfer, task)))
    }
    fn capture_inner(
        profile: &Path,
        id: &str,
        product: &str,
        configured: &str,
        reserve: bool,
        expected: Option<&str>,
        play: Option<(PlayTransfer, &str)>,
    ) -> io::Result<Self> {
        if !rights::product_id(product) {
            return Err(invalid("Invalid add-on product"));
        }
        let uid = owner()?;
        let lease = if let Some((play, _)) = &play {
            if rights::lease_owner(profile, &play.lease).ok() != Some(uid) {
                return Err(invalid("The running game no longer owns this profile"));
            }
            play.lease.try_clone()?
        } else {
            let lease = profile_directory(profile, uid)?;
            lease.try_lock().map_err(|_| invalid("The launcher profile is busy"))?;
            lease
        };
        let parallel = crate::core_settings::capture_parallel_downloads(&lease, uid)?;
        let (game,base,root)=read_target(profile,id)?;
        if expected.is_some_and(|key|target_key(&game,&base,&root).as_deref().ok()!=Some(key)) {
            return Err(invalid("The imported game or content root changed while the add-on was waiting"));
        }
        if let Some((play, task)) = &play {
            check_play_paths(play, &lease, &game, &base, &root, task, product)?;
        }
        // While borrowing Play, keep dispatcher admission read-only. Verify
        // the live Store account and acquire the root lock in the worker.
        let global = (reserve && play.is_none()).then(|| reserve_root(&root)).transpose()?;
        let market =
            rights::effective_market(configured).ok_or_else(|| invalid("Choose a Store market"))?;
        let result = Self {
            profile: profile.into(),
            lease,
            root,
            base,
            game,
            configured: configured.into(),
            market,
            parallel,
            product: product.into(),
            global,
            play: play.map(|(play, task)| (play, task.into())),
        };
        result.current()?;
        Ok(result)
    }
    fn current(&self) -> io::Result<()> {
        rights::lease_owner(&self.profile, &self.lease)
            .map_err(|_| invalid("The profile changed"))?;
        self.root.check()?;
        self.base.check()?;
        if self.game["importedRuntimeContext"]["dataRoot"]
            .as_str()
            .map(Path::new)
            .ok_or_else(|| invalid("Missing recorded content data root"))?
            .canonicalize()?
            != self.root.path
        {
            return Err(invalid("The recorded content data-root alias changed"));
        }
        let id = self.game["id"]
            .as_str()
            .ok_or_else(|| invalid("Missing imported identity"))?;
        if signature(&selected_game(&self.profile, id)?) != signature(&self.game)
            || snapshot(&self.profile)?["settings"]["market"] != self.configured
        {
            return Err(invalid("The imported parent or Store market changed"));
        }
        crate::core_play::game_path(&self.profile, &self.game)?;
        if let Some((_, task)) = &self.play {
            self.check_play_paths(task)?;
        }
        Ok(())
    }
    fn check_play_paths(&self, task: &str) -> io::Result<()> {
        if let Some((play, expected)) = &self.play {
            if expected != task {
                return Err(invalid("The imported content task changed during Play"));
            }
            check_play_paths(play, &self.lease, &self.game, &self.base, &self.root, task, &self.product)?;
        }
        Ok(())
    }
    pub(crate) fn admit(mut self, expected: Option<(&str,Option<&str>)>) -> io::Result<Prepared> {
        self.current()?;
        if let Some((play, task)) = &self.play {
            play_account_current(&self.profile, play)?;
            self.check_play_paths(task)?;
            self.global = Some(reserve_root(&self.root)?);
        }
        let binary = crate::core_account::cli(owner()?)?;
        let base = crate::core_content_files::base_metadata(
            &self.base.fd,
            owner()?,
            self.game["storeId"]
                .as_str()
                .ok_or_else(|| invalid("Missing base Store ID"))?,
        )?;
        let first = rights::library_proof_locked(&self.profile, &self.market, &binary)
            .map_err(|_| invalid("Current Store licenses could not be verified"))?;
        if expected.is_some_and(|(owner,_)|first.account!=owner)
            || self.play.as_ref().is_some_and(|(play, _)| play.account != first.account)
        {
            return Err(invalid("The current Store account no longer matches this queued add-on"));
        }
        let discovery = crate::core_content_catalog::discover_content(
            &base,
            self.game["offerProductId"].as_str(),
            &[],
            &first,
            Arc::new(AtomicBool::new(false)),
        )?;
        let proof = rights::library_proof_locked(&self.profile, &self.market, &binary)
            .map_err(|_| invalid("The add-on license could not be refreshed"))?;
        let metadata = discovery.selected_package(&proof, &self.product)?;
        if expected.and_then(|(_,content)|content).is_some_and(|content|metadata["contentId"]!=content) {
            return Err(invalid("The verified add-on package changed while it was waiting"));
        }
        if !current_access(&proof, self.game["storeId"].as_str().unwrap())
            || first.account != proof.account
        {
            return Err(invalid(
                "Current access to both the base and add-on is required",
            ));
        }
        self.current()?;
        Ok(Prepared {
            binding: self,
            binary,
            metadata,
            account: proof.account,
        })
    }
}
pub(crate) struct Prepared {
    binding: Reservation,
    binary: File,
    pub metadata: Value,
    account: String,
}
impl Prepared {
    pub fn recover(&self,id:&str)->io::Result<Recovery<'_>>{records::recover(self,id)}
    fn fresh(&self) -> io::Result<()> {
        self.binding.current()?;
        let proof =
            rights::library_proof_locked(&self.binding.profile, &self.binding.market, &self.binary)
                .map_err(|_| invalid("Current base/add-on licenses could not be confirmed"))?;
        if proof.account != self.account
            || !current_access(&proof, &self.binding.product)
            || !current_access(&proof, self.binding.game["storeId"].as_str().unwrap())
        {
            return Err(invalid("The Store account or add-on license changed"));
        }
        self.binding.current()
    }
    pub fn claim(&self, id: &str) -> io::Result<Stage<'_>> {
        if self.binding.global.is_none() {
            return Err(invalid(
                "A shared-root reservation is required before staging",
            ));
        }
        if !slug(id) {
            return Err(invalid("Invalid content task identity"));
        }
        self.fresh()?;
        let required = self.metadata["downloadBytes"]
            .as_u64()
            .ok_or_else(|| invalid("Content download size is unavailable"))?
            .checked_add(self.metadata["installBytes"].as_u64().unwrap_or_else(|| {
                self.metadata["downloadBytes"]
                    .as_u64()
                    .unwrap()
                    .saturating_mul(2)
            }))
            .and_then(|n| n.checked_add(64 * 1024 * 1024))
            .ok_or_else(|| invalid("Invalid content space requirement"))?;
        let stats = nix::sys::statvfs::fstatvfs(&self.binding.root.fd).map_err(io::Error::from)?;
        if stats
            .fragment_size()
            .checked_mul(stats.blocks_available())
            .is_none_or(|available| available < required)
        {
            return Err(invalid("Not enough free space for this add-on"));
        }
        let key = content_key(
            self.binding.game["id"].as_str().unwrap(),
            &self.binding.base.path,
        );
        self.binding.check_play_paths(id)?;
        let content = if let Some((play, _)) = &self.binding.play {
            self.binding.root.content_dir_during_play(play)?
        } else {
            self.binding.root.child("content")?
        };
        self.binding.check_play_paths(id)?;
        let root = content.child(&key)?;
        if fs::symlink_metadata(beneath(&root.fd).join(&self.binding.product)).is_ok() {
            return Err(invalid("Existing content was preserved; repair/replacement requires a separate explicit operation"));
        }
        let leaf = format!("stage-{id}");
        self.binding.check_play_paths(id)?;
        root.check()?;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(beneath(&root.fd).join(&leaf))?;
        root.fd.sync_all()?;
        let dir = Dir::open(&root.path.join(&leaf))?;
        let stage = Stage {
            prepared: self,
            root,
            dir,
            id: id.into(),
            leaf,
            recovered:false,
            bytes:None,
        };
        stage.check_play_scope()?;
        stage.save("prepared", false)?;
        Ok(stage)
    }
}
pub(crate) fn content_key(id: &str, path: &Path) -> String {
    let mut hash = Sha256::new();
    hash.update(id.as_bytes());
    hash.update([0]);
    hash.update(path.as_os_str().as_bytes());
    format!("{:x}", hash.finalize())[..32].into()
}
pub(crate) struct Stage<'a> {
    prepared: &'a Prepared,
    root: Dir,
    dir: Dir,
    id: String,
    leaf: String,
    recovered:bool,
    bytes:Option<u64>,
}
#[derive(Debug,Eq,PartialEq)]
pub(crate) struct Publication {
    pub path: PathBuf,
    pub committed: bool,
    pub durable: bool,
    pub error: Option<String>,
}
impl Stage<'_> {
    pub fn path(&self)->&Path{&self.dir.path}
    pub fn finish_transfer(mut self,bytes:u64)->io::Result<Publication>{if bytes==0&&!self.recovered{return Err(invalid("No completed bytes in fresh imported transfer"));}self.bytes=Some(bytes);self.publish()}
    pub fn reconcile(self)->io::Result<Publication>{records::reconcile(self)}
    fn check_play_scope(&self) -> io::Result<()> {
        let b = &self.prepared.binding;
        if let Some((play, _)) = &b.play {
            b.check_play_paths(&self.id)?;
            self.root.check()?;
            self.dir.check()?;
            if self.dir.path.parent() != Some(self.root.path.as_path()) {
                return Err(invalid("Content stage escaped its publication root"));
            }
            play.check_path(&self.dir.path)?;
        }
        Ok(())
    }
    fn save(&self, state: &str, replace: bool) -> io::Result<()> {
        let b = &self.prepared.binding;
        let info = self.dir.fd.metadata()?;
        let row = json!({"schema":1,"kind":"imported-content","id":self.id,"game":signature(&b.game),"dataRoot":b.root.path,"rootDevice":b.root.fd.metadata()?.dev(),"rootInode":b.root.fd.metadata()?.ino(),"stage":self.leaf,"device":info.dev(),"inode":info.ino(),"productId":b.product,"metadata":self.prepared.metadata,"market":b.market,"accountSha256":format!("{:x}",Sha256::digest(self.prepared.account.as_bytes())),"state":state,"bytes":self.bytes});
        let mut file = tempfile::NamedTempFile::new_in(beneath(&b.lease))?;
        file.write_all(&serde_json::to_vec(&row)?)?;
        file.as_file().sync_all()?;
        let target = beneath(&b.lease).join(records::name(&self.id)?);
        if replace {
            file.persist(target).map_err(|e| e.error)?;
        } else {
            file.persist_noclobber(target).map_err(|e| e.error)?;
        }
        b.lease.sync_all()
    }
    pub fn command(&self) -> io::Result<Command> {
        self.prepared.binding.current()?;
        if let Some((play, _)) = &self.prepared.binding.play {
            play_account_current(&self.prepared.binding.profile, play)?;
        }
        self.root.check()?;
        self.dir.check()?;
        let path = self
            .dir
            .path
            .to_str()
            .filter(|p| p.len() < 190 && !p.contains(';'))
            .ok_or_else(|| invalid("Content stage exceeds supported path limits"))?;
        let p = if self.prepared.binding.play.is_some() { "." } else { path };
        let mut command = crate::core_account::portable_command(
            &self.prepared.binding.profile,
            &self.prepared.binary,
        );
        command
            .env("PATH", "/dev/null")
            .current_dir(&self.dir.path)
            .args([
                "streaming",
                &self.prepared.binding.product,
                p,
                "--parallel",
                &self.prepared.binding.parallel.to_string(),
                "--market",
                &self.prepared.binding.market,
                "--selected-content-id",
                self.prepared.metadata["contentId"]
                    .as_str()
                    .ok_or_else(|| invalid("Missing admitted content ID"))?,
                "--progress-json",
            ]);
        Ok(command)
    }
    pub(crate) fn check_before_spawn(&self, command: &mut Command) -> io::Result<()> {
        if self.prepared.binding.play.is_some() {
            self.prepared.binding.current()?;
            self.check_play_scope()?;
            crate::core_content_install::pin_streaming_cwd(
                command, &self.dir.path, &self.prepared.binding.product, self.dir.fd.try_clone()?,
            )?;
        }
        Ok(())
    }
    pub(crate) fn lend_play(&self) -> io::Result<DownloadPlay> {
        let binding = &self.prepared.binding;
        binding.base.check()?;
        self.root.check()?;
        self.dir.check()?;
        // The stable, pinned per-game directory covers both the verified
        // stage and its final name without invalidating a disjoint Play.
        if self.dir.path.parent() != Some(self.root.path.as_path()) {
            return Err(invalid("Content stage escaped its publication root"));
        }
        DownloadPlay::capture(&binding.lease, &self.prepared.account, &self.root.path)?
            .protect_path(&binding.base.path)
    }
    /// Caller must observe the pinned transfer's successful OS exit and a validated
    /// terminal progress record before invoking this boundary. No base files change.
    pub fn publish(mut self) -> io::Result<Publication> {
        self.prepared.fresh()?;
        self.check_play_scope()?;
        self.root.check()?;
        self.dir.check()?;
        let b = &self.prepared.binding;
        let base = b.game["storeId"].as_str().unwrap();
        let family = self.prepared.metadata["packageFamilyName"]
            .as_str()
            .ok_or_else(|| invalid("Missing admitted content family"))?;
        complete_payload(
            &b.base.fd,
            &self.dir.fd,
            base,
            &b.product,
            self.prepared.metadata["contentId"]
                .as_str()
                .ok_or_else(|| invalid("Missing admitted content ID"))?,
            family,
        )?;
        self.prepared.binding.current()?;
        self.check_play_scope()?;
        self.root.check()?;
        self.dir.check()?;
        rename_new(
            &beneath(&self.root.fd).join(&self.leaf),
            &beneath(&self.root.fd).join(&b.product),
        )?;
        self.leaf = b.product.clone();
        self.dir.path = self.root.path.join(&b.product);
        // Publication already happened. A later fsync/journal failure is NOT an
        // uncommitted failure, and must never trigger an automatic replacement retry.
        let durability = self
            .root
            .fd
            .sync_all()
            .and_then(|_| self.save("complete", true));
        Ok(Publication {
            path: self.dir.path.clone(),
            committed: true,
            durable: durability.is_ok(),
            error: durability.err().map(|e| e.to_string()),
        })
    }
}
fn complete_payload(
    base: &File,
    addon: &File,
    base_id: &str,
    product: &str,
    content: &str,
    family: &str,
) -> io::Result<()> {
    let proof =
        crate::core_content_files::verify_staged(base, addon, owner()?, base_id, product, family)?;
    crate::core_content_files::materialize_configuration(addon, owner()?)?;
    crate::core_content_files::verify(base, addon, owner()?, base_id, product, family)?;
    let marker = json!({"schema":1,"productId":product,"contentId":content,"parent":base_id,"name":proof["name"],"version":proof["version"]});
    let mut temporary = tempfile::NamedTempFile::new_in(beneath(addon))?;
    temporary.write_all(&serde_json::to_vec(&marker)?)?;
    temporary.as_file().sync_all()?;
    let target=beneath(addon).join(".nexus-content-complete.json");
    match rename_new(temporary.path(),&target){Ok(())=>(),Err(e)if e.kind()==io::ErrorKind::AlreadyExists=>{let f=OpenOptions::new().read(true).custom_flags(FLAGS).open(&target)?;let m=f.metadata()?;if !m.is_file()||m.uid()!=owner()?||m.nlink()!=1||m.mode()&0o022!=0||m.len()>16384{return Err(invalid("Existing completion marker is unsafe and was preserved"));}let existing:Value=serde_json::from_reader(std::io::Read::take(f,16385)).map_err(|_|invalid("Existing completion marker was preserved"))?;if existing!=marker{return Err(invalid("Existing completion marker differs and was preserved"));}},Err(e)=>return Err(e)}
    addon.sync_all()
}
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    let from = std::ffi::CString::new(from.as_os_str().as_bytes())
        .map_err(|_| invalid("Invalid content stage name"))?;
    let to = std::ffi::CString::new(to.as_os_str().as_bytes())
        .map_err(|_| invalid("Invalid content target name"))?;
    let result = unsafe {
        nix::libc::renameat2(
            nix::libc::AT_FDCWD,
            from.as_ptr(),
            nix::libc::AT_FDCWD,
            to.as_ptr(),
            nix::libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const BASE: &str = "BASE00000001";
    const ADDON: &str = "ADDON0000001";
    const CONTENT: &str = "12345678-1234-abcd-9876-123456789abc";
    #[test]
    fn parallel_streams_reaches_imported_dlc_command() {
        let f=Fixture::new();
        crate::core_settings::update(&f.profile,&json!({"parallelDownloads":9})).unwrap();
        let binding=Reservation::capture(&f.profile,f.game["id"].as_str().unwrap(),ADDON,"CZ").unwrap();
        let root=Dir::open(&f.data).unwrap().child("stream-test").unwrap();
        let dir=root.child("stage").unwrap();
        let prepared=Prepared {binding,binary:File::open("/dev/null").unwrap(),metadata:json!({"contentId":CONTENT}),account:"inert".into()};
        let stage=Stage {prepared:&prepared,root,dir,id:"stream-test".into(),leaf:"stage".into(),recovered:false,bytes:None};
        let command=stage.command().unwrap();
        let args=command.get_args().map(|arg|arg.to_str().unwrap()).collect::<Vec<_>>();
        assert!(args.windows(2).any(|args|args==["--parallel","9"]));
        f.preserved();
    }

    #[test]
    fn imported_content_play_loan_protects_base_and_publication_parent() {
        let f = Fixture::new();
        let id = f.game["id"].as_str().unwrap();
        let binding = Reservation::capture(&f.profile, id, ADDON, "CZ").unwrap();
        let content = Dir::open(&f.data).unwrap().child("content").unwrap();
        let root = content.child(&content_key(id, &f.base)).unwrap();
        let sibling = root.child("other-product").unwrap();
        let other_base = f.base.with_file_name("another-game");
        let other_bucket = content.path.join(content_key("other-game",&other_base));
        let dir = root.child("stage-fixture").unwrap();
        let prepared = Prepared {
            binding,
            binary: File::open("/dev/null").unwrap(),
            metadata: json!({"contentId": CONTENT}),
            account: "inert".into(),
        };
        let stage = Stage {
            prepared: &prepared,
            root,
            dir,
            id: "fixture".into(),
            leaf: "stage-fixture".into(),
            recovered: false,
            bytes: None,
        };
        let loan = stage.lend_play().unwrap();
        assert!(loan.check_paths(&[stage.path()]).is_err());
        assert!(loan.check_paths(&[&f.base]).is_err());
        assert!(loan.check_paths(&[&sibling.path]).is_err());
        assert!(loan.check_paths(&[&other_bucket]).is_ok());
        rename_new(stage.path(), &stage.root.path.join(ADDON)).unwrap();
        assert!(loan.check_paths(&[&other_bucket]).is_ok());
        assert!(loan.check_paths(&[&stage.root.path.join(ADDON)]).is_err());
        f.preserved();
    }

    #[test]
    fn queued_imported_content_during_play_preflights_exact_paths_without_writes() {
        use crate::core_install::PlayPaths;
        let f = Fixture::new();
        let parent = f.game["id"].as_str().unwrap();
        let key = queued_target(&f.profile, parent).unwrap();
        let task = "ADDON0000001-fixture";
        let content = f.data.join("content");
        let bucket = content.join(content_key(parent, &f.base));
        let lock = f.data.join(".nexus-content.lock");
        let journal = f.profile.join(records::name(task).unwrap());
        let uid = owner().unwrap();
        let lease = profile_directory(&f.profile, uid).unwrap();
        lease.try_lock().unwrap();
        let paths = queued_play_paths(&f.profile, parent, task, ADDON).unwrap();
        assert!(paths.contains(&content) && paths.contains(&bucket.join(ADDON)));
        assert!(paths.contains(&bucket.join(format!("stage-{task}"))));
        let transfer = |paths| PlayTransfer {
            lease: lease.try_clone().unwrap(),
            account: "inert".into(),
            protected: PlayPaths::capture(paths).unwrap(),
        };
        for protected in [&f.base, &bucket, &lock, &journal] {
            let result = Reservation::capture_queued_during_play(
                &f.profile, parent, ADDON, "CZ", &key, task, transfer(vec![protected.to_path_buf()]),
            );
            assert!(result.err().unwrap().to_string().contains("overlap"));
            assert!(!lock.exists() && !content.exists() && !journal.exists());
        }

        // A shared data root or profile alone must not block an unrelated game.
        let sibling = Dir::open(&f.data).unwrap().child("content").unwrap().child("other-game").unwrap();
        let active = f.profile.join("Games/active");
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&active).unwrap();
        let reservation = Reservation::capture_queued_during_play(
            &f.profile, parent, ADDON, "CZ", &key, task, transfer(vec![active, sibling.path]),
        ).unwrap();
        assert!(reservation.global.is_none());
        drop(lease);
        let outsider = profile_directory(&f.profile, uid).unwrap();
        assert!(outsider.try_lock().is_err());
        assert!(reservation.admit(Some(("inert", Some(CONTENT)))).err().unwrap().to_string().contains("account"));
        outsider.try_lock().unwrap();
        assert!(!lock.exists() && !bucket.exists() && !journal.exists());
        f.preserved();
    }

    struct Fixture {
        _slot: tempfile::TempDir,
        profile: PathBuf,
        base: PathBuf,
        data: PathBuf,
        game: Value,
    }
    impl Fixture {
        fn new() -> Self {
            Self::placed(false)
        }
        fn placed(nested: bool) -> Self {
            let slot = tempfile::Builder::new()
                .prefix("import-content-")
                .tempdir_in(crate::core::profiles_root())
                .unwrap();
            let data = slot.path().join("data");
            let base = if nested {
                data.join("base")
            } else {
                slot.path().join("base")
            };
            let profile = slot.path().join("service");
            for p in [&data, &base, &profile] {
                fs::DirBuilder::new().mode(0o700).create(p).unwrap();
            }
            fs::write(base.join("MicrosoftGame.config"),format!("<Game><Identity Name=\"Fixture.Base\" Publisher=\"CN=Fixture\" Version=\"1.0.0.0\"/><StoreId>{BASE}</StoreId><ExecutableList><Executable Name=\"Game.exe\" TargetDeviceFamily=\"PC\"/></ExecutableList></Game>")).unwrap();
            fs::write(base.join("Game.exe"), b"MZ inert, never execute").unwrap();
            fs::write(
                base.join(".xodus-streaming.msixvc"),
                b"inert completed fixture container",
            )
            .unwrap();
            fs::write(base.join("original.sav"), b"preserve base save").unwrap();
            let mut game = crate::core_import::inspect(&base).unwrap();
            game["importedRuntimeContext"] = json!({"dataRoot":data});
            let fd = profile_directory(&profile, owner().unwrap()).unwrap();
            crate::core_import::save(
                &fd,
                &json!({"games":[game.clone()],"settings":{"market":"CZ"}}),
            )
            .unwrap();
            Self {
                _slot: slot,
                profile,
                base,
                data,
                game,
            }
        }
        fn payload(&self, stage: &Dir) {
            fs::create_dir(stage.path.join("SRC")).unwrap();
            let xml=format!("<Game><Identity Name=\"Fixture.Content\" Publisher=\"CN=Fixture\" Version=\"1.2.3.4\"/><StoreId>{ADDON}</StoreId><AllowedProducts><AllowedProduct>{BASE}</AllowedProduct></AllowedProducts><DesktopRegistration><MainPackageDependency Name=\"Fixture.Base\"/></DesktopRegistration></Game>");
            fs::write(stage.path.join("SRC/MicrosoftGame.config"), xml).unwrap();
            fs::write(stage.path.join("SRC/data.pak"), b"inert DLC bytes").unwrap();
            fs::write(stage.path.join("appxmanifest.xml"),"<Package><Identity Name=\"Fixture.Content\" Publisher=\"CN=Fixture\" Version=\"1.2.3.4\"/><Dependencies><MainPackageDependency Name=\"Fixture.Base\"/></Dependencies></Package>").unwrap();
            fs::write(stage.path.join(format!("layout_{CONTENT}.xml")),"<Package><FileGroup SourcePath=\"SRC\" Include=\"MicrosoftGame.config\"/><FileGroup SourcePath=\"SRC\" Include=\"*.pak\"/></Package>").unwrap();
        }
        fn preserved(&self) {
            assert_eq!(
                fs::read(self.base.join("original.sav")).unwrap(),
                b"preserve base save"
            );
        }
    }
    #[test]
    fn imported_content_allows_sibling_content_for_base_inside_data_root() {
        let f = Fixture::placed(true);
        let reservation =
            Reservation::capture(&f.profile, f.game["id"].as_str().unwrap(), ADDON, "CZ").unwrap();
        assert!(reservation.base.path.starts_with(&reservation.root.path));
        reservation.current().unwrap();
        f.preserved();
    }
    #[test]
    fn imported_content_pins_recorded_alias_and_rejects_retargeting() {
        use std::os::unix::fs::symlink;
        let mut f = Fixture::new();
        let alias = f._slot.path().join("data-alias");
        symlink(&f.data, &alias).unwrap();
        f.game["importedRuntimeContext"]["dataRoot"] = json!(alias);
        let fd = profile_directory(&f.profile, owner().unwrap()).unwrap();
        crate::core_import::save(
            &fd,
            &json!({"games":[f.game.clone()],"settings":{"market":"CZ"}}),
        )
        .unwrap();
        let captured =
            Reservation::capture(&f.profile, f.game["id"].as_str().unwrap(), ADDON, "CZ").unwrap();
        captured.current().unwrap();
        let other = f._slot.path().join("other-data");
        fs::DirBuilder::new().mode(0o700).create(&other).unwrap();
        assert!(alias.starts_with(f._slot.path()));
        assert!(fs::symlink_metadata(&alias)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_link(&alias).unwrap(), f.data);
        fs::remove_file(&alias).unwrap();
        symlink(other, &alias).unwrap();
        assert!(captured.current().is_err());
        f.preserved();
    }

    #[test]
    fn imported_content_reserves_profile_and_cross_profile_root_before_sdk_work() {
        let f = Fixture::new();
        let id = f.game["id"].as_str().unwrap();
        let first = Reservation::capture(&f.profile, id, ADDON, "CZ").unwrap();
        let second = f._slot.path().join("second");
        fs::DirBuilder::new().mode(0o700).create(&second).unwrap();
        let fd = profile_directory(&second, owner().unwrap()).unwrap();
        crate::core_import::save(
            &fd,
            &json!({"games":[f.game.clone()],"settings":{"market":"CZ"}}),
        )
        .unwrap();
        assert!(Reservation::capture(&second, id, ADDON, "CZ").is_err());
        assert!(profile_directory(&f.profile, owner().unwrap())
            .unwrap()
            .try_lock()
            .is_err());
        drop(first);
        assert!(Reservation::capture(&second, id, ADDON, "CZ").is_ok());
        f.preserved();
    }
    #[test]
    fn waiting_imported_content_can_enqueue_under_an_owned_lease_and_reject_a_changed_root() {
        use crate::core_install_queue::waiting::Waiting;
        let f=Fixture::new();let parent=f.game["id"].as_str().unwrap();
        let active=profile_directory(&f.profile,owner().unwrap()).unwrap();active.try_lock().unwrap();
        assert!(Reservation::capture(&f.profile,parent,ADDON,"CZ").is_err());
        let key=queued_target(&f.profile,parent).unwrap();
        let mut queue=Waiting::restore(&f.profile);queue.attach(&f.profile).unwrap();
        assert!(queue.enqueue_content(&f.profile,parent,ADDON,"CZ","inert",Some((&"f".repeat(64),CONTENT)),None,&[]).is_err());
        let row=queue.enqueue_content(&f.profile,parent,ADDON,"CZ","inert",Some((&key,CONTENT)),None,&[]).unwrap();
        let id=row["id"].as_str().unwrap();assert_eq!(row["kind"],"content");assert_eq!(row["gameId"],parent);
        assert!(row["targetKey"].is_null() && row["destination"].is_null());
        assert!(queue.enqueue_content(&f.profile,parent,ADDON,"CZ","inert",Some((&key,CONTENT)),None,&[]).is_err());
        assert!(!f.data.join("content").exists() && !f.data.join(".nexus-content.lock").exists());
        drop(queue);drop(active);
        let mut queue=Waiting::restore(&f.profile);let mut rows=vec![];queue.project(&mut rows);
        assert_eq!(rows[0]["status"],"paused");assert!(queue.resume(id,"CZ",&json!({"stored":true,"username":"other"})).is_err());
        let auth=json!({"stored":true,"username":"inert"});assert!(queue.pump(&f.profile,"CZ",&auth).0.is_none());
        assert!(queue.cancel(id).unwrap());drop(queue);
        let mut queue=Waiting::restore(&f.profile);rows.clear();queue.project(&mut rows);
        assert_eq!(rows.len(),1);assert_eq!(rows[0]["id"],id);assert_eq!(rows[0]["status"],"cancelled");
        let row=queue.enqueue_content(&f.profile,parent,ADDON,"CZ","inert",Some((&key,CONTENT)),None,&[]).unwrap();
        let id=row["id"].as_str().unwrap();
        let kept=f.data.with_file_name("previous-fixture-data");fs::rename(&f.data,&kept).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&f.data).unwrap();
        let (worker,changed)=queue.pump(&f.profile,"CZ",&auth);assert!(worker.is_none()&&changed);
        assert!(!f.data.join("content").exists() && !f.data.join(".nexus-content.lock").exists());
        assert!(!f.profile.join(format!("rust-import-content-{id}.json")).exists());
        f.preserved();
        eprintln!("[waiting-dlc] enqueue-under-transfer-lease=true restart-paused=true cancelled-without-staging=true replaced-root-refused-before-worker=true");
    }

    #[test]
    fn imported_content_publication_is_no_clobber_and_original_reader_recognizes_only_complete_target(
    ) {
        let f = Fixture::new();
        let data = Dir::open(&f.data).unwrap();
        let root = data
            .child("content")
            .unwrap()
            .child(&content_key(f.game["id"].as_str().unwrap(), &f.base))
            .unwrap();
        let stage = root.child("stage-fixture").unwrap();
        f.payload(&stage);
        assert!(crate::core_legacy_content::roots(&f.game)
            .unwrap()
            .products
            .is_empty());
        complete_payload(
            &Dir::open(&f.base).unwrap().fd,
            &stage.fd,
            BASE,
            ADDON,
            CONTENT,
            "Fixture.Content_pub",
        )
        .unwrap();
        assert_eq!(
            fs::read(stage.path.join("MicrosoftGame.config")).unwrap(),
            fs::read(stage.path.join("SRC/MicrosoftGame.config")).unwrap()
        );
        // A normal already-materialized root plus equal SRC config is valid.
        crate::core_content_files::materialize_configuration(&stage.fd,owner().unwrap()).unwrap();
        rename_new(&stage.path, &root.path.join(ADDON)).unwrap();
        assert_eq!(
            crate::core_legacy_content::roots(&f.game).unwrap().products,
            vec![ADDON]
        );
        let extra = root.child("stage-second").unwrap();
        fs::write(extra.path.join("keep"), b"retain stage").unwrap();
        assert!(rename_new(&extra.path, &root.path.join(ADDON)).is_err());
        assert_eq!(fs::read(extra.path.join("keep")).unwrap(), b"retain stage");
        f.preserved();
    }
    #[test]
    fn imported_content_rejects_wrong_family_before_marker_and_rejects_existing_marker_overwrite() {
        let f = Fixture::new();
        let dir = Dir::open(&f.data).unwrap().child("fixture").unwrap();
        f.payload(&dir);
        let base = Dir::open(&f.base).unwrap();
        assert!(complete_payload(
            &base.fd,
            &dir.fd,
            BASE,
            ADDON,
            CONTENT,
            "Foreign.Content_pub"
        )
        .is_err());
        assert!(!dir.path.join(".nexus-content-complete.json").exists());
        fs::write(
            dir.path.join(".nexus-content-complete.json"),
            b"preserve existing marker",
        )
        .unwrap();
        assert!(complete_payload(
            &base.fd,
            &dir.fd,
            BASE,
            ADDON,
            CONTENT,
            "Fixture.Content_pub"
        )
        .is_err());
        assert_eq!(
            fs::read(dir.path.join(".nexus-content-complete.json")).unwrap(),
            b"preserve existing marker"
        );
        f.preserved();
    }
    #[test]
    #[ignore = "explicit authorized real account read-only admission, no root reservation file/stage/download"]
    fn live_imported_content_admission_readonly() {
        let profile = PathBuf::from(std::env::var_os("NEXUS_CONTENT_ADMISSION_PROFILE").unwrap());
        let id = std::env::var("NEXUS_CONTENT_ADMISSION_GAME").unwrap();
        let product = std::env::var("NEXUS_CONTENT_ADMISSION_PRODUCT").unwrap();
        let before = snapshot(&profile).unwrap();
        let game = selected_game(&profile, &id).unwrap();
        let root = PathBuf::from(game["importedRuntimeContext"]["dataRoot"].as_str().unwrap());
        let lock_existed = root.join(".nexus-content.lock").exists();
        let prepared = Reservation::capture_inner(
            &profile,
            &id,
            &product,
            before["settings"]["market"].as_str().unwrap_or("neutral"),
            false,
            None,
            None,
        )
        .unwrap()
        .admit(None)
        .unwrap();
        assert!(prepared.binding.global.is_none());
        assert!(prepared.claim("forbidden-readonly").is_err());
        assert_eq!(prepared.metadata["productId"], product);
        assert_eq!(prepared.metadata["parentProductId"], game["storeId"]);
        assert_eq!(prepared.metadata["installable"], true);
        assert_eq!(lock_existed, root.join(".nexus-content.lock").exists());
        let after = snapshot(&profile).unwrap();
        assert_eq!(before["games"], after["games"]);
        assert_eq!(before["settings"], after["settings"]);
        eprintln!("[import-content-admission] genuine-license-and-PC-package=true parent-bound=true root-lock-created=false stage-created=false download-started=false");
    }
    #[test]
    #[ignore="explicit real licensed download into owned separate stage, never publishes or starts game"]
    fn live_imported_content_streaming_stage_only(){use std::io::Read;let profile=PathBuf::from(std::env::var_os("NEXUS_CONTENT_ADMISSION_PROFILE").unwrap());let id=std::env::var("NEXUS_CONTENT_ADMISSION_GAME").unwrap();let product=std::env::var("NEXUS_CONTENT_ADMISSION_PRODUCT").unwrap();let before=snapshot(&profile).unwrap();let game=selected_game(&profile,&id).unwrap();let registry=Path::new(game["importedRuntimeContext"]["dataRoot"].as_str().unwrap()).join("compatdata").join(&id).join("pfx/system.reg");let hash=format!("{:x}",Sha256::digest(fs::read(&registry).unwrap()));let prepared=Reservation::capture(&profile,&id,&product,before["settings"]["market"].as_str().unwrap_or("neutral")).unwrap().admit(None).unwrap();let mut random=[0;16];File::open("/dev/urandom").unwrap().read_exact(&mut random).unwrap();let task=format!("{product}-{:032x}",u128::from_be_bytes(random));let stage=prepared.claim(&task).unwrap();eprintln!("[import-content-streaming] task={task} isolated-stage={} published=false",stage.dir.path.display());let mut command=stage.command().unwrap();let output=crate::core_account::read_bounded(&mut command,4*1024*1024,std::time::Duration::from_secs(300)).unwrap();let terminal=output.split(|b|*b==b'\n').filter_map(|line|line.strip_prefix(b"NEXUS_PROGRESS ")).filter_map(|line|serde_json::from_slice::<Value>(line).ok()).last().unwrap();assert_eq!(terminal["phase"],"complete");assert!(terminal["completedBytes"].as_u64().is_some_and(|b|b>0));crate::core_content_files::verify_staged(&prepared.binding.base.fd,&stage.dir.fd,owner().unwrap(),game["storeId"].as_str().unwrap(),&product,prepared.metadata["packageFamilyName"].as_str().unwrap()).unwrap();assert!(!stage.root.path.join(&product).exists());assert!(!stage.dir.path.join(".nexus-content-complete.json").exists());let after=snapshot(&profile).unwrap();assert_eq!(before["games"],after["games"]);assert_eq!(before["settings"],after["settings"]);assert_eq!(hash,format!("{:x}",Sha256::digest(fs::read(registry).unwrap())));eprintln!("[import-content-streaming] sdk-exit=success terminal=complete full-payload=verified task={task} retained-for-explicit-recovery=true published=false game-started=false prefix-unchanged=true");}

    #[test]
    fn imported_content_only_exempts_known_shell_resources_in_registration_chunk(){let f=Fixture::new();let dir=Dir::open(&f.data).unwrap().child("fixture").unwrap();f.payload(&dir);let base=Dir::open(&f.base).unwrap();let file=dir.path.join(format!("layout_{CONTENT}.xml"));let original=fs::read_to_string(&file).unwrap();let resources=r#"<Chunk Id="Registration"><FileGroup SourcePath=".\" DestinationPath="\" Include="resources.pri"/><FileGroup SourcePath=".\resources" DestinationPath="\resources" Include="*.*"/></Chunk>"#;fs::write(&file,original.replace("</Package>",&format!("{resources}</Package>"))).unwrap();crate::core_content_files::verify_staged(&base.fd,&dir.fd,owner().unwrap(),BASE,ADDON,"Fixture.Content_pub").unwrap();fs::write(&file,original.replace("</Package>",&format!("{}</Package>",resources.replace("Registration","1000")))).unwrap();assert!(crate::core_content_files::verify_staged(&base.fd,&dir.fd,owner().unwrap(),BASE,ADDON,"Fixture.Content_pub").is_err());fs::write(&file,original.replace("</Package>",&format!("{resources}</Package>"))).unwrap();std::os::unix::fs::symlink("/outside/unread-resource",dir.path.join("resources.pri")).unwrap();assert!(crate::core_content_files::verify_staged(&base.fd,&dir.fd,owner().unwrap(),BASE,ADDON,"Fixture.Content_pub").is_err());f.preserved();}
    #[test]
    #[ignore="explicit real downloaded stage validation, no redownload, marker or publication"]
    fn live_imported_content_existing_stage_validation(){let profile=PathBuf::from(std::env::var_os("NEXUS_CONTENT_ADMISSION_PROFILE").unwrap());let id=std::env::var("NEXUS_CONTENT_ADMISSION_GAME").unwrap();let product=std::env::var("NEXUS_CONTENT_ADMISSION_PRODUCT").unwrap();let path=PathBuf::from(std::env::var_os("NEXUS_CONTENT_EXISTING_STAGE").unwrap());let before=snapshot(&profile).unwrap();let prepared=Reservation::capture(&profile,&id,&product,before["settings"]["market"].as_str().unwrap_or("neutral")).unwrap().admit(None).unwrap();let expected=prepared.binding.root.path.join("content").join(content_key(&id,&prepared.binding.base.path));assert_eq!(path.parent(),Some(expected.as_path()));let stage=Dir::open(&path).unwrap();crate::core_content_files::verify_staged(&prepared.binding.base.fd,&stage.fd,owner().unwrap(),prepared.binding.game["storeId"].as_str().unwrap(),&product,prepared.metadata["packageFamilyName"].as_str().unwrap()).unwrap();assert!(!expected.join(&product).exists());assert!(!path.join(".nexus-content-complete.json").exists());let after=snapshot(&profile).unwrap();assert_eq!(before["games"],after["games"]);assert_eq!(before["settings"],after["settings"]);eprintln!("[import-content-existing] genuine-license=true full-runtime-payload=verified optional-Windows-registration-only=true marker-created=false published=false redownload=false");}

    #[test]
    fn imported_journal_projection_folder_and_history_bind_exact_stage_and_commit(){let f=Fixture::new();let id="ADDON0000001-0123456789abcdef";let root=Dir::open(&f.data).unwrap().child("content").unwrap().child(&content_key(f.game["id"].as_str().unwrap(),&f.base)).unwrap();let stage=root.child(&format!("stage-{id}")).unwrap();f.payload(&stage);fs::write(stage.path.join(".nexus-streaming-v1.jsonl"),b"{\"schema\":1}\n").unwrap();let info=stage.fd.metadata().unwrap();let data=Dir::open(&f.data).unwrap();let r=data.fd.metadata().unwrap();let mut row=json!({"schema":1,"kind":"imported-content","id":id,"game":signature(&f.game),"dataRoot":f.data,"rootDevice":r.dev(),"rootInode":r.ino(),"stage":format!("stage-{id}"),"device":info.dev(),"inode":info.ino(),"productId":ADDON,"metadata":{"productId":ADDON,"contentId":CONTENT,"packageFamilyName":"Fixture.Content_pub","parentProductId":BASE,"title":"Fixture content"},"market":"CZ","accountSha256":"0".repeat(64),"state":"prepared"});let profile=profile_directory(&f.profile,owner().unwrap()).unwrap();let save=|row:&Value|{let mut file=tempfile::NamedTempFile::new_in(beneath(&profile)).unwrap();file.write_all(&serde_json::to_vec(row).unwrap()).unwrap();file.persist(beneath(&profile).join(format!("rust-import-content-{id}.json"))).unwrap();};save(&row);let rows=projection(&f.profile,&profile,&[f.game.clone()]).unwrap();assert_eq!(rows[0]["status"],"paused");assert_eq!(rows[0]["canResumeRecovered"],true);let folder=crate::core_folders::download(&f.profile,id).unwrap();assert_eq!(folder["inode"],info.ino().to_string());let epoch=record_version(&profile,id).unwrap();row["inode"]=json!(info.ino()+1);save(&row);assert_eq!(projection(&f.profile,&profile,&[f.game.clone()]).unwrap()[0]["canResumeRecovered"],false);assert!(crate::core_folders::download(&f.profile,id).is_err());row["inode"]=json!(info.ino());save(&row);complete_payload(&Dir::open(&f.base).unwrap().fd,&stage.fd,BASE,ADDON,CONTENT,"Fixture.Content_pub").unwrap();rename_new(&stage.path,&root.path.join(ADDON)).unwrap();let crash=projection(&f.profile,&profile,&[f.game.clone()]).unwrap();assert_eq!(crash[0]["committed"],true);assert_eq!(crash[0]["status"],"paused");assert_eq!(crash[0]["canResumeRecovered"],true);row["stage"]=json!(ADDON);row["state"]=json!("complete");save(&row);assert_ne!(record_version(&profile,id).unwrap(),epoch);assert_eq!(projection(&f.profile,&profile,&[f.game.clone()]).unwrap()[0]["status"],"completed");let (_,hidden)=crate::core_queue_history::change(&f.profile,&[],Some(id)).unwrap();assert_eq!(hidden,1);assert!(root.path.join(ADDON).exists());assert!(snapshot(&f.profile).unwrap()["downloads"].as_array().unwrap().is_empty());f.preserved();}

}
