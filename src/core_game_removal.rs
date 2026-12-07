//! Read-only review for the Remove dialog. A completed receipt proves the
//! directory identity, not which files still belong to the downloaded payload.
use crate::{
    core::{beneath, descend, invalid, profile_directory},
    core_install_state::evidence::mount_id,
};
#[path = "core_game_trash.rs"]
mod trash;
pub(crate) use trash::forward as forward_trash_home;

use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs::{self, File, Metadata, OpenOptions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) const PREVIEW: &str = "game-removal-preview";
pub(crate) const DELETE: &str = "delete-game-files";
const LOCK: &str = ".nexus-streaming.lock";
const LIMIT: u64 = 200_000;
const MAX_BYTES: u64 = 4 * 1024_u64.pow(4);
const PROTECTED_FOLDER:&str="The folder contains saved data or personal files; only library removal is available";

fn absolute(value: &Value) -> Option<&Path> {
    value
        .as_str()
        .filter(|s| s.len() <= 4096 && !s.chars().any(char::is_control))
        .map(Path::new)
        .filter(|path| path.is_absolute())
}
fn overlaps(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}
#[derive(Default, Debug, PartialEq, Eq)]
struct Totals {
    entries: u64,
    files: u64,
    bytes: u64,
}
#[derive(PartialEq, Eq)]
struct Stamp(u64, u64, u32, i64, i64, i64, i64);
impl Stamp {
    fn of(m: &Metadata) -> Self {
        Self(
            m.dev(),
            m.ino(),
            m.mode(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    }
}
struct Scan {
    owner: u32,
    dev: u64,
    mount: u64,
    until: Instant,
    totals: Totals,
    protect_user_data: bool,
    identities: Vec<String>,
}
pub(crate) fn verify_legacy_checkpoint_tree(root:&File,owner:u32)->io::Result<()> {
    Scan::review(root,owner,true).map(|_|())
}
impl Scan {
    fn inventory(dir: &File, owner: u32) -> io::Result<Totals> {Ok(Self::review(dir,owner,false)?.0)}
    fn review(dir: &File, owner: u32, protect_user_data: bool) -> io::Result<(Totals,u64)> {
        let mut scan = Self {
            owner,
            dev: dir.metadata()?.dev(),
            mount: mount_id(dir)?,
            until: Instant::now() + Duration::from_secs(5),
            totals: Totals::default(), protect_user_data, identities:Vec::new(),
        };
        scan.walk(dir, 0)?;
        scan.identities.sort_unstable();
        use std::hash::{Hash,Hasher};
        let mut proof=std::collections::hash_map::DefaultHasher::new();
        scan.identities.hash(&mut proof);
        Ok((scan.totals,proof.finish()))
    }
    fn walk(&mut self, dir: &File, depth: u32) -> io::Result<()> {
        if depth > 40 || Instant::now() >= self.until || mount_id(dir)? != self.mount {
            return Err(invalid(
                "The folder is too large to review or contains a mounted directory",
            ));
        }
        let before = Stamp::of(&dir.metadata()?);
        for item in fs::read_dir(beneath(dir))? {
            self.totals.entries += 1;
            if self.totals.entries > LIMIT || Instant::now() >= self.until {
                return Err(invalid(
                    "The installation folder inventory exceeded its review limit",
                ));
            }
            let name = item?.file_name();
            let info = fs::symlink_metadata(beneath(dir).join(&name))?;
            if self.protect_user_data {
                let label=name.to_str().filter(|s|!s.chars().any(char::is_control)).ok_or_else(||invalid("The folder contains an unsafe name"))?;
                if protected_name(label) {return Err(invalid(PROTECTED_FOLDER));}
                if info.is_file() {
                    let fd=OpenOptions::new().read(true).custom_flags(nix::libc::O_NOFOLLOW|nix::libc::O_NONBLOCK).open(beneath(dir).join(&name))?;
                    if mount_id(&fd)?!=self.mount || Stamp::of(&fd.metadata()?)!=Stamp::of(&info) {
                        return Err(invalid("The folder contains a mount or changed file"));
                    }
                }
                let parent=dir.metadata()?;
                self.identities.push(format!("{}:{label}:{}:{}:{}:{}:{}",parent.ino(),info.ino(),info.len(),info.mode(),info.mtime(),info.mtime_nsec()));
            }
            if info.uid() != self.owner || info.dev() != self.dev || info.mode() & 0o022 != 0 {
                return Err(invalid(
                    "The installation folder contains an unowned or shared entry",
                ));
            }
            if info.is_dir() {
                let child = descend(dir.try_clone()?, Path::new(&name), Some(self.owner))?;
                if Stamp::of(&child.metadata()?) != Stamp::of(&info) {
                    return Err(invalid("The installation folder changed during review"));
                }
                self.walk(&child, depth + 1)?;
            } else if info.is_file() && info.nlink() == 1 {
                self.totals.files += 1;
                self.totals.bytes = self
                    .totals
                    .bytes
                    .checked_add(info.len())
                    .filter(|n| *n <= MAX_BYTES)
                    .ok_or_else(|| invalid("The installation folder is too large to review"))?;
            } else {
                return Err(invalid(
                    "The installation folder contains a link or special file",
                ));
            }
        }
        if Stamp::of(&dir.metadata()?) != before {
            return Err(invalid("The installation folder changed during review"));
        }
        Ok(())
    }
}

struct Target {
    profile: File,
    owner: u32,
    folder: File,
    parent: crate::core_game_libraries::Location,
    receipt: Value,
    game: Value,
    path: PathBuf,
    addons: usize,
}
fn target(profile: &Path, id: &str) -> io::Result<(Value, Option<Target>)> {
    if !crate::game_shortcuts::valid_id(id) {
        return Err(invalid("Choose a saved game"));
    }
    let owner = fs::metadata("/proc/self")?.uid();
    let dir = profile_directory(profile, owner)?;
    // No account, backend or gameplay lock is acquired by this metadata read.
    let view = crate::core::snapshot_including_hidden(profile)?;
    let games = view["games"]
        .as_array()
        .ok_or_else(|| invalid("The saved library is unavailable"))?;
    let game = games
        .iter()
        .find(|row| row["id"] == id)
        .ok_or_else(|| invalid("The saved game is unavailable"))?;
    let path =
        absolute(&game["path"]).ok_or_else(|| invalid("The saved game folder is unavailable"))?;
    let result = json!({"id":id,"path":path,"kind":"library-only"});
    if game["origin"] == "import" || game.get("offerProductId").is_none() {
        return Ok((result, None));
    }
    if game["installState"] != "ready" {
        return Err(invalid(
            "Finish the interrupted installation update before reviewing this folder",
        ));
    }
    if games
        .iter()
        .filter(|row| row["id"] != id)
        .filter_map(|row| absolute(&row["path"]))
        .any(|other| overlaps(path, other))
    {
        return Err(invalid(
            "This installation folder overlaps another saved game",
        ));
    }
    if view["downloads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| {
            matches!(
                row["status"].as_str(),
                Some("queued" | "running" | "paused")
            )
        })
        .any(|row| {
            row["id"] == id
                || row["gameId"] == id
                || absolute(&row["destination"]).is_some_and(|other| overlaps(path, other))
        })
    {
        return Err(invalid(
            "Finish or cancel the pending installation or add-on before reviewing this folder",
        ));
    }
    let (receipt, target) = crate::core_install_state::parent_game(&dir, owner, id)?;
    if receipt["base"] != game["storeId"]
        || receipt["offer"] != game["offerProductId"]
        || receipt["library"] != game["library"]
        || fs::read_link(beneath(&target))? != PathBuf::from(path)
    {
        return Err(invalid("The installation directory changed"));
    }
    let owner_boundary =
        crate::core_game_libraries::recorded(profile, &dir, owner, &receipt["library"])?;
    if mount_id(&owner_boundary.dir)? != mount_id(&target)? {
        return Err(invalid(
            "The installation folder is mounted separately from its library",
        ));
    }
    let addons = crate::core_install_state::content_products(profile, &dir, owner, id)?.len();
    let target = Target {
        profile: dir,
        owner,
        folder: target,
        parent: owner_boundary,
        receipt,
        game: game.clone(),
        path: path.to_owned(),
        addons,
    };
    Ok((result, Some(target)))
}

pub(crate) fn preview(profile: &Path, id: &str) -> io::Result<Value> {
    if let Some(game)=imported_game(profile,id)? {
        let mut result=json!({"id":id,"path":game["path"],"kind":"library-only"});
        if let Ok(FolderReview{totals,token,..})=imported_folder(profile,&game) {
            result["kind"]="imported-inventory".into();result["packageEvidence"]="matches".into();
            result["files"]=totals.files.into();result["logicalBytes"]=totals.bytes.into();result["separateAddOns"]=0.into();
            result["deleteReview"]=token.into();
        }
        return Ok(result);
    }
    let (mut result, target) = target(profile, id)?;
    let Some(target) = target else {
        return Ok(result);
    };
    let totals = Scan::inventory(&target.folder, target.owner)?;
    if fs::read_link(beneath(&target.folder))? != target.path {
        return Err(invalid("The installation directory changed during review"));
    }
    result["kind"] = "managed-inventory".into();
    result["files"] = totals.files.into();
    result["logicalBytes"] = totals.bytes.into();
    result["separateAddOns"] = target.addons.into();
    if let Some(saved) = target.receipt.get("installPayload") {
        let executable = target.game["executable"]
            .as_str()
            .ok_or_else(|| invalid("The installed executable is unavailable"))?;
        match crate::core_install_state::evidence::trash_files(
            &target.folder,
            target.owner,
            executable,
            saved,
            false,
        ) {
            Ok(mut files) => {
                result["packageEvidence"] = "matches".into();
                files.insert(LOCK.into());
                if target.addons == 0
                    && no_foreign_tree(&target.folder, target.owner, files).is_ok()
                    && target.lock().is_ok()
                {
                    result["deleteReview"] = target.review()?;
                }
            }
            Err(_) => result["packageEvidence"] = "unverified".into(),
        }
    }
    Ok(result)
}

fn no_foreign_tree(root: &File, owner: u32, mut files: BTreeSet<String>) -> io::Result<()> {
    let reject = || {
        invalid("This folder contains unrecorded files or user data. Only library removal is available.")
    };
    let mut directories = BTreeSet::new();
    for file in &files {
        for part in file.split('/') {
            if protected_name(part)
            {
                return Err(reject());
            }
        }
        for parent in Path::new(file)
            .ancestors()
            .skip(1)
            .filter(|p| !p.as_os_str().is_empty())
        {
            directories.insert(parent.to_str().ok_or_else(reject)?.to_owned());
        }
    }
    let mount = mount_id(root)?;
    fn walk(
        dir: &File,
        prefix: &str,
        owner: u32,
        mount: u64,
        files: &mut BTreeSet<String>,
        dirs: &mut BTreeSet<String>,
        until: Instant,
    ) -> io::Result<()> {
        let reject = || {
            invalid("This folder contains unrecorded files or user data. Only library removal is available.")
        };
        if prefix.split('/').count() > 40 || mount_id(dir)? != mount {
            return Err(reject());
        }
        let before = Stamp::of(&dir.metadata()?);
        for entry in fs::read_dir(beneath(dir))? {
            if Instant::now() >= until {
                return Err(reject());
            }
            let name = entry?.file_name();
            let name = name.to_str().ok_or_else(reject)?;
            let path = if prefix.is_empty() {
                name.into()
            } else {
                format!("{prefix}/{name}")
            };
            let info = fs::symlink_metadata(beneath(dir).join(name))?;
            if info.is_dir() && dirs.remove(&path) {
                let child = descend(dir.try_clone()?, Path::new(name), Some(owner))?;
                if Stamp::of(&child.metadata()?) != Stamp::of(&info) {
                    return Err(reject());
                }
                walk(&child, &path, owner, mount, files, dirs, until)?;
            } else if !(info.is_file()
                && info.nlink() == 1
                && info.uid() == owner
                && files.remove(&path))
            {
                return Err(reject());
            }
        }
        if Stamp::of(&dir.metadata()?) != before {
            return Err(reject());
        }
        Ok(())
    }
    walk(
        root,
        "",
        owner,
        mount,
        &mut files,
        &mut directories,
        Instant::now() + Duration::from_secs(5),
    )?;
    if !files.is_empty() || !directories.is_empty() {
        return Err(reject());
    }
    Ok(())
}
impl Target {
    fn review(&self) -> io::Result<Value> {
        let id = self.game["id"]
            .as_str()
            .ok_or_else(|| invalid("The saved game identifier is unavailable"))?;
        Ok(json!(crate::core_install_state::receipt_version(
            &self.profile,
            self.owner,
            id
        )?))
    }
    fn lock(&self) -> io::Result<File> {
        let lock = OpenOptions::new()
            .read(true)
            .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
            .open(beneath(&self.folder).join(LOCK))?;
        let m = lock.metadata()?;
        if !m.is_file()
            || m.len() != 0
            || m.nlink() != 1
            || m.uid() != self.owner
            || m.mode() & 0o022 != 0
            || mount_id(&lock)? != mount_id(&self.folder)?
        {
            return Err(invalid("The installation lock could not be verified"));
        }
        lock.try_lock().map_err(|_| {
            invalid("Close the game or finish its installation before deleting its files")
        })?;
        Ok(lock)
    }
    fn package_tree(&self, verify_tails: bool) -> io::Result<()> {
        let executable = self.game["executable"]
            .as_str()
            .ok_or_else(|| invalid("The installed executable is unavailable"))?;
        let mut files = crate::core_install_state::evidence::trash_files(
            &self.folder,
            self.owner,
            executable,
            &self.receipt["installPayload"],
            verify_tails,
        )?;
        files.insert(LOCK.into());
        no_foreign_tree(&self.folder, self.owner, files)
    }
}

fn protected_name(name:&str)->bool {
    let name=name.to_ascii_lowercase();
    matches!(name.as_str(),"save"|"saves"|"saved games"|"savedgames"|"userdata"|"compatdata"|"pfx"|"mods"|".git"|".ssh"|".config")
        || [".sav",".save",".savegame",".kdbx"].iter().any(|suffix|name.ends_with(suffix))
}
fn imported_game(profile:&Path,id:&str)->io::Result<Option<Value>> {
    Ok(crate::core::snapshot_including_hidden(profile)?["games"].as_array().into_iter().flatten()
        .find(|row|row["id"]==id&&row["origin"]=="import").cloned())
}
struct FolderReview {path:PathBuf, parent:File, folder:File, leaf:String, owner:u32, totals:Totals, token:String, proof:u64}
fn reviewed_folder(path:PathBuf,folder:File,owner:u32)->io::Result<FolderReview> {
    let parent_path=path.parent().ok_or_else(||invalid("Choose a game folder, not a storage root"))?;
    let parent=descend(crate::core::directory(Path::new("/"))?,parent_path.strip_prefix("/").map_err(|_|invalid("Invalid game folder"))?,None)?;
    let leaf=path.file_name().and_then(|p|p.to_str()).filter(|s|s.len()<=100&&!s.starts_with('.')&&!s.chars().any(char::is_control)).ok_or_else(||invalid("Unsafe installation folder name"))?.to_owned();
    let meta=folder.metadata()?;
    if meta.uid()!=owner || meta.mode()&0o022!=0 || mount_id(&folder)?!=mount_id(&parent)?
        || fs::read_link(beneath(&folder))?!=path || fs::read_link(beneath(&parent))?!=parent_path {
        return Err(invalid("The game folder is shared, mounted separately, or changed during review"));
    }
    let (totals,proof)=Scan::review(&folder,owner,true)?;
    let token=format!("{}:{}:{}:{}",meta.dev(),meta.ino(),meta.mtime(),proof);
    Ok(FolderReview{path,parent,folder,leaf,owner,totals,token,proof})
}
fn imported_folder(profile:&Path,game:&Value)->io::Result<FolderReview> {
    let path=absolute(&game["path"]).ok_or_else(||invalid("The imported installation has no folder"))?.to_owned();
    let inspected=crate::core_import::inspect(&path)?;
    if ["id","path","importIdentity","storeId","packageName"].iter().any(|key|inspected[*key]!=game[*key]) {
        return Err(invalid("The imported game folder or manifest changed. Reimport it before deleting."));
    }
    let state=crate::core::snapshot_including_hidden(profile)?;
    let homes=[std::env::var_os("HOME").map(PathBuf::from),absolute(&state["settings"]["runtimeRoot"]).map(Path::to_owned),
        absolute(&state["settings"]["dataRoot"]).map(Path::to_owned)];
    if overlaps(&path,profile) || homes.iter().flatten().any(|p|p.starts_with(&path))
        || state["gameLibraries"]["locations"].as_array().into_iter().flatten().filter_map(|row|absolute(&row["path"])).any(|p|p.starts_with(&path))
        || state["games"].as_array().into_iter().flatten().any(|row|row["id"]!=game["id"]&&absolute(&row["path"]).is_some_and(|p|overlaps(p,&path)))
        || state["downloads"].as_array().into_iter().flatten().any(|row|absolute(&row["destination"]).is_some_and(|p|overlaps(p,&path))) {
        return Err(invalid("The imported game is not a separate installation folder"));
    }
    let owner=fs::metadata("/proc/self")?.uid();
    let folder=descend(crate::core::directory(Path::new("/"))?,path.strip_prefix("/").map_err(|_|invalid("Invalid folder"))?,None)?;
    let info=folder.metadata()?;
    if game["importIdentity"]["device"]!=info.dev() || game["importIdentity"]["inode"]!=info.ino() {return Err(invalid("The imported game folder changed"));}
    reviewed_folder(path,folder,owner)
}
impl FolderReview {
    fn delete(&self)->io::Result<()> {
        delete_owned(&self.parent,&self.folder,&self.leaf,&self.path,||{
            if Scan::review(&self.folder,self.owner,true)?.1!=self.proof {return Err(invalid("The selected folder changed"));}
            Ok(())
        })
    }
}
pub(crate) const DOWNLOAD_OPTIONS:&str="download-cancel-options";
pub(crate) const DOWNLOAD_PROTECTED:&str="This folder may contain saves or personal files. The files will be kept.";
pub(crate) fn download_options(profile:&Path,id:&str,path:&str,dismiss:bool,delete:bool)->Value {
    let mut options=json!({"id":id,"path":path});
    if dismiss {
        if let Ok(stamp)=crate::core_queue_history::interrupted_review(profile,id) {options["dismissReview"]=stamp.into();}
    }
    if delete {
        match download_delete_options(profile,id) {
            Ok((folder,stamp)) if folder==Path::new(path)=>options["review"]=stamp.into(),
            Ok(_)=>options["deleteBlocked"]="The download folder changed. Reopen the confirmation.".into(),
            Err(error)=>options["deleteBlocked"]=error.to_string().into(),
        }
    }else{
        options["deleteBlocked"]="Finish the active operation before deleting this download.".into();
    }
    options
}
pub(crate) fn download_delete_options(profile:&Path,id:&str)->io::Result<(PathBuf,String)> {
    let (review,receipt)=review_download_folder(profile,id)?;
    let token=format!("{receipt}:{}",review.token);
    Ok((review.path,token))
}
fn review_download_folder(profile:&Path,id:&str)->io::Result<(FolderReview,String)> {
    let owner=fs::metadata("/proc/self")?.uid();
    let (path,folder,stamp)=download_target(profile,id)?;
    // The receipt alone proves which directory belongs to the transfer,
    // not that its current contents can be erased. Use the same inventory
    // guard as the final operation before offering the destructive action.
    let preview=reviewed_folder(path,folder,owner).map_err(|error|{
        if error.to_string()==PROTECTED_FOLDER {invalid(DOWNLOAD_PROTECTED)}else{error}
    })?;
    Ok((preview,stamp))
}
fn download_target(profile:&Path,id:&str)->io::Result<(PathBuf,File,String)> {
    let owner=fs::metadata("/proc/self")?.uid();
    let lease=profile_directory(profile,owner)?;
    let (path,folder,stamp)=crate::core_install_state::discard_target(&lease,owner,id)?;
    let state=crate::core::snapshot_including_hidden(profile)?;
    if state["games"].as_array().into_iter().flatten().any(|row|absolute(&row["path"]).is_some_and(|p|overlaps(p,&path)))
        || state["downloads"].as_array().into_iter().flatten().filter(|row|row["id"]!=id)
            .any(|row|absolute(&row["destination"]).is_some_and(|p|overlaps(p,&path))) {
        return Err(invalid("The folder is shared with another game or download"));
    }
    Ok((path,folder,stamp))
}
pub(crate) fn delete_download(profile:&Path,id:&str,expected:&str)->io::Result<()> {
    let owner=fs::metadata("/proc/self")?.uid();
    let lease=profile_directory(profile,owner)?;
    lease.try_lock().map_err(|_|invalid("The download or another profile operation is still active"))?;
    let (folder,stamp)=review_download_folder(profile,id)?;
    let token=format!("{stamp}:{}",folder.token);
    if token!=expected {return Err(invalid("The incomplete installation changed. Review it again before deleting."));}
    folder.delete()?;
    crate::core_install_state::mark_discarded(&lease,owner,id,&stamp)
}

/// Detach the exact inode to an owned, same-mount temporary directory; never
/// use the desktop Trash and never erase a replacement at the old name.
fn delete_owned(parent:&File,folder:&File,leaf:&str,path:&Path,recheck:impl Fn()->io::Result<()>)->io::Result<()> {
    let original=folder.metadata()?;
    let same=|name:&Path|crate::core::directory(name).and_then(|dir|dir.metadata())
        .is_ok_and(|m|(m.dev(),m.ino())==(original.dev(),original.ino()));
    let source=beneath(parent).join(leaf);
    if path.parent()!=Some(fs::read_link(beneath(parent))?.as_path()) || path.file_name()!=Some(std::ffi::OsStr::new(leaf))
        || !same(&source) || fs::read_link(beneath(folder))?!=path || mount_id(parent)?!=mount_id(folder)? {
        return Err(invalid("The installation changed before deletion. No files were erased."));
    }
    recheck()?;
    let quarantine=tempfile::Builder::new().prefix(".nexus-delete-").tempdir_in(beneath(parent))?.keep();
    let moved=quarantine.join("files");
    if let Err(error)=crate::core_runtime_import::rename_new(&source,&moved) {
        let _=fs::remove_dir(&quarantine);return Err(error);
    }
    let restore=||{
        if crate::core_runtime_import::rename_new(&moved,&source).is_ok(){let _=fs::remove_dir(&quarantine);true}else{false}
    };
    if !same(&moved) || recheck().is_err() {
        let restored=restore();
        return Err(invalid(if restored{"The folder changed and was restored. No files were erased."}else{"The folder changed. Its files remain in the .nexus-delete folder beside the installation."}));
    }
    if let Err(error)=fs::remove_dir_all(&moved) {
        let restored=restore();
        return Err(io::Error::other(format!("Deletion was incomplete. {} {error}",if restored{"Remaining files are in the original folder."}else{"Remaining files are in the .nexus-delete folder beside the installation."})));
    }
    fs::remove_dir(&quarantine)?;parent.sync_all()
}

pub(crate) fn delete_files(profile:&Path,id:&str,expected:&str)->io::Result<()> {
    let owner=fs::metadata("/proc/self")?.uid();
    let lease=profile_directory(profile,owner)?;
    lease.try_lock().map_err(|_|invalid("Finish the current operation before deleting the game"))?;
    if let Some(game)=imported_game(profile,id)? {
        let target=imported_folder(profile,&game)?;
        if target.token!=expected {return Err(invalid("The folder changed. Reopen the installation review."));}
        target.delete()?;
        return crate::core_game_visibility::hide_deleted_import(&lease,owner,&game,id);
    }
    let (_,target)=target(profile,id)?;
    let target=target.ok_or_else(||invalid("The game installation could not be verified"))?;
    if target.addons!=0 || target.review()?!=expected {return Err(invalid("Reopen the installation review. Separate add-ons must be kept."));}
    let lock=target.lock()?;
    let stamp=Stamp::of(&lock.metadata()?);
    target.package_tree(true)?;
    let leaf = Path::new(&target.path).file_name().and_then(|name| name.to_str())
        .ok_or_else(|| invalid("The installation folder name is unavailable"))?;
    delete_owned(&target.parent.dir,&target.folder,leaf,&target.path,||{
        if Stamp::of(&fs::symlink_metadata(beneath(&target.folder).join(LOCK))?)!=stamp {return Err(invalid("The installation lock changed"));}
        target.package_tree(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn deletion_fixture(leaf: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::DirBuilderExt;
        let fixture = tempfile::Builder::new()
            .prefix("trash-install-fixture-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let profile = fixture.path().join("service");
        let path = profile.join("Games").join(leaf);
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&path)
            .unwrap();
        let folder = crate::core::directory(&profile).unwrap();
        let owner = folder.metadata().unwrap().uid();
        let id = "owned-test";
        let product = "AAA000000001";
        let content = "12345678-1234-abcd-9876-123456789abc";
        let receipt = if leaf == id {
            crate::core_install_state::Receipt::begin(&folder, owner, id, product, product, content, "CZ", "Fixture only")
        } else {
            let library = crate::core_game_libraries::selected(&profile, &folder, owner, "default", false).unwrap();
            let stage = crate::core::directory(&path).unwrap();
            crate::core_install_state::Receipt::begin_named(&folder, owner, id, product, product, content, "CZ", "Fixture only",
                &library, leaf, &stage, "inert", &[])
        }.unwrap().with_fresh_evidence();
        let config=br#"<Game><StoreId>AAA000000001</StoreId><Identity Name="Fixture.Base"/><ExecutableList><Executable TargetDeviceFamily="PC" Name="Game.exe"/></ExecutableList></Game>"#;
        let mut journal = String::new();
        for (name, bytes) in [
            ("Game.exe", b"MZ inert".as_slice()),
            ("MicrosoftGame.config", config.as_slice()),
            ("appxmanifest.xml", b"<Package/>".as_slice()),
        ] {
            fs::write(path.join(name), bytes).unwrap();
            journal+=&json!({"schema":1,"identity":"a".repeat(64),"file":name,"checkpoint":{"offset":bytes.len(),"tailSha256":format!("{:x}",Sha256::digest(bytes))}}).to_string();
            journal.push('\n');
        }
        fs::write(path.join(".nexus-streaming-v1.jsonl"), journal).unwrap();
        fs::write(
            path.join(".xodus-streaming.msixvc"),
            b"inert fixture metadata",
        )
        .unwrap();
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path.join(LOCK))
            .unwrap();
        // The downloader inherits the desktop umask and can create a 0644 lock.
        fs::set_permissions(path.join(LOCK), fs::Permissions::from_mode(0o644)).unwrap();
        receipt.finish(br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":13}"#).unwrap();
        (fixture, profile, path)
    }

    #[test]
    fn game_removal_deletes_only_reviewed_clean_fixture_and_preserves_saves() {
        let (root,profile,path)=deletion_fixture("owned-test");
        let sav=root.path().join("separate-prefix.save");fs::write(&sav,b"untouched").unwrap();
        let review=preview(&profile,"owned-test").unwrap();
        assert_eq!(review["packageEvidence"],"matches");
        let token=review["deleteReview"].as_str().unwrap();
        assert!(delete_files(&profile,"owned-test","1:2:3").is_err());assert!(path.exists());
        let lock=File::open(path.join(LOCK)).unwrap();lock.try_lock().unwrap();
        assert!(delete_files(&profile,"owned-test",token).is_err());drop(lock);
        delete_files(&profile,"owned-test",token).unwrap();
        assert!(!path.exists());assert_eq!(fs::read(&sav).unwrap(),b"untouched");
        assert!(crate::core::snapshot(&profile).unwrap()["games"].as_array().unwrap().is_empty());
        assert!(fs::read_dir(path.parent().unwrap()).unwrap().next().is_none());
    }

    #[test]
    fn game_removal_uses_reviewed_title_folder_not_task_id() {
        let (root, profile, path) = deletion_fixture("Fixture-only");
        let decoy = path.parent().unwrap().join("owned-test");
        fs::create_dir(&decoy).unwrap();
        fs::write(decoy.join("other.bin"), b"untouched sibling").unwrap();
        let save = root.path().join("prefix.save");
        fs::write(&save, b"untouched save").unwrap();
        let review = preview(&profile, "owned-test").unwrap();
        assert_eq!(review["path"], json!(path));
        let token = review["deleteReview"].as_str().unwrap();
        assert!(delete_files(&profile, "Fixture-only", token).is_err());
        delete_files(&profile, "owned-test", token).unwrap();
        assert!(!path.exists());
        assert_eq!(fs::read(decoy.join("other.bin")).unwrap(), b"untouched sibling");
        assert_eq!(fs::read(save).unwrap(), b"untouched save");
    }

    #[test]
    fn game_removal_refuses_a_stale_review_when_unknown_data_appears() {
        let (_root,profile,path)=deletion_fixture("owned-test");
        let review=preview(&profile,"owned-test").unwrap()["deleteReview"].as_str().unwrap().to_owned();
        let save=path.join("unexpected.save");fs::write(&save,b"do not delete").unwrap();
        assert!(preview(&profile,"owned-test").unwrap()["deleteReview"].is_null());
        assert!(delete_files(&profile,"owned-test",&review).is_err());
        assert_eq!(fs::read(save).unwrap(),b"do not delete");
        assert_eq!(fs::read(path.join("Game.exe")).unwrap(),b"MZ inert");
    }

    #[test]
    fn game_removal_deletes_the_original_imported_folder_without_trash() {
        let dir=tempfile::tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=dir.path().join("service");let path=dir.path().join("Imported-Game");
        fs::create_dir(&profile).unwrap();fs::create_dir(&path).unwrap();
        fs::write(path.join("MicrosoftGame.config"),br#"<Game><StoreId>AAA000000001</StoreId><Identity Name="Fixture.Base"/><ExecutableList><Executable TargetDeviceFamily="PC" Name="Game.exe"/></ExecutableList></Game>"#).unwrap();
        fs::write(path.join("Game.exe"),b"MZ fixture").unwrap();
        let game=crate::core_import::inspect(&path).unwrap();
        let id=game["id"].as_str().unwrap().to_owned();
        assert_eq!(game["installState"],"imported","A manifest-bearing import can be deleted even when it is not playable");
        fs::write(profile.join("launcher-state.json"),serde_json::to_vec(&json!({"games":[game]})).unwrap()).unwrap();
        let save=dir.path().join("prefix.save");fs::write(&save,b"unchanged").unwrap();
        let review=preview(&profile,&id).unwrap();assert_eq!(review["kind"],"imported-inventory");
        delete_files(&profile,&id,review["deleteReview"].as_str().unwrap()).unwrap();
        assert!(!path.exists());assert_eq!(fs::read(save).unwrap(),b"unchanged");
        assert!(!crate::core::snapshot(&profile).unwrap()["games"].as_array().unwrap().iter().any(|row|row["id"]==id));
    }

    #[test]
    fn cancelled_standalone_download_deletes_only_its_owned_partial_folder() {
        use std::os::unix::fs::DirBuilderExt;
        let dir=tempfile::tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=dir.path().join("service");let path=profile.join("Games/new-install");
        fs::DirBuilder::new().mode(0o700).recursive(true).create(&path).unwrap();let fd=crate::core::directory(&profile).unwrap();let uid=fd.metadata().unwrap().uid();
        let receipt=crate::core_install_state::Receipt::begin(&fd,uid,"new-install","AAA000000001","AAA000000001",
            "12345678-1234-abcd-9876-123456789abc","CZ","Fixture").unwrap();drop(receipt);
        let other=profile.join("Games/other-install");fs::create_dir(&other).unwrap();fs::write(other.join("other.bin"),b"untouched").unwrap();
        fs::write(path.join("partial.bin"),b"inert incomplete bytes").unwrap();
        let (got,review)=download_delete_options(&profile,"new-install").unwrap();assert_eq!(path,got);
        assert!(delete_download(&profile,"new-install","stale").is_err());
        fs::write(path.join("added.bin"),b"unreviewed late file").unwrap();
        assert!(delete_download(&profile,"new-install",&review).is_err());
        assert_eq!(fs::read(path.join("added.bin")).unwrap(),b"unreviewed late file");
        fs::write(path.join("saved.sav"),b"protected").unwrap();
        assert_eq!(download_delete_options(&profile,"new-install").unwrap_err().to_string(),DOWNLOAD_PROTECTED);
        assert!(delete_download(&profile,"new-install",&review).is_err());
        assert_eq!(fs::read(path.join("saved.sav")).unwrap(),b"protected");
        let from=path.join("saved.sav");let to=dir.path().join("safe.sav");
        assert_eq!(from.canonicalize().unwrap(),from);assert_eq!(to.parent().unwrap(),dir.path());
        fs::rename(from,to).unwrap();
        let (_,review)=download_delete_options(&profile,"new-install").unwrap();
        delete_download(&profile,"new-install",&review).unwrap();
        assert!(!path.exists());assert_eq!(fs::read(other.join("other.bin")).unwrap(),b"untouched");
        assert!(crate::core::snapshot(&profile).unwrap()["downloads"].as_array().unwrap().is_empty());
    }

    #[test]
    fn game_removal_inventory_counts_content_but_does_not_authorize_deletion() {
        let folder = tempfile::tempdir().unwrap();
        let base = folder.path();
        fs::create_dir(base.join("nested")).unwrap();
        fs::write(base.join("game.bin"), b"game").unwrap();
        fs::write(base.join("nested/inert.save"), b"save!").unwrap();
        let dir = crate::core::directory(base).unwrap();
        assert_eq!(
            Scan::inventory(&dir, dir.metadata().unwrap().uid()).unwrap(),
            Totals {
                entries: 3,
                files: 2,
                bytes: 9
            }
        );
        assert_eq!(fs::read(base.join("nested/inert.save")).unwrap(), b"save!");
    }

    #[test]
    fn game_removal_preview_uses_a_real_receipt_without_touching_installed_data() {
        use std::os::unix::fs::DirBuilderExt;
        let fixture = tempfile::Builder::new()
            .prefix("removal-preview-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let profile = fixture.path().join("service");
        fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let path = profile.join("Games").join("review-fixture");
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&path)
            .unwrap();
        let lease = crate::core::directory(&profile).unwrap();
        let owner = lease.metadata().unwrap().uid();
        let product = "AAA000000001";
        let receipt = crate::core_install_state::Receipt::begin(
            &lease,
            owner,
            "review-fixture",
            product,
            product,
            "12345678-1234-abcd-9876-123456789abc",
            "CZ",
            "Fixture only",
        )
        .unwrap();
        let config=br#"<Game><StoreId>AAA000000001</StoreId><Identity Name="Fixture.Base"/><ExecutableList><Executable TargetDeviceFamily="PC" Name="Game.exe"/></ExecutableList></Game>"#;
        fs::write(path.join("MicrosoftGame.config"), config).unwrap();
        fs::write(path.join("Game.exe"), b"MZ fixture").unwrap();
        fs::write(path.join("appxmanifest.xml"), b"<Package/>").unwrap();
        let saved = path.join("unrecognized.save");
        fs::write(&saved, b"keep me").unwrap();
        receipt.finish(br#"NEXUS_PROGRESS {"schema":1,"event":"progress","sequence":1,"phase":"complete","completedBytes":4}"#).unwrap();
        let stored = profile.join("rust-install-review-fixture.json");
        let proof = fs::read(&stored).unwrap();
        let review = preview(&profile, "review-fixture").unwrap();
        assert_eq!(
            review,
            json!({"id":"review-fixture","path":path,"kind":"managed-inventory","files":4,
            "logicalBytes":config.len()+10+10+7,"separateAddOns":0})
        );
        assert_eq!(fs::read(&stored).unwrap(), proof);
        assert_eq!(fs::read(saved).unwrap(), b"keep me");
        assert!(preview(&profile, "../../outside").is_err());
    }

    #[test]
    fn game_removal_inventory_refuses_shared_or_linked_content() {
        let folder = tempfile::tempdir().unwrap();
        let base = folder.path();
        let outside = tempfile::NamedTempFile::new().unwrap();
        let dir = crate::core::directory(base).unwrap();
        let owner = dir.metadata().unwrap().uid();
        symlink(outside.path(), base.join("foreign")).unwrap();
        assert!(Scan::inventory(&dir, owner).is_err());
        // Use a second fresh folder instead of changing the rejected fixture.
        let next = tempfile::tempdir().unwrap();
        let dir = crate::core::directory(next.path()).unwrap();
        let file = next.path().join("shared");
        fs::write(&file, b"shared").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(Scan::inventory(&dir, owner).is_err());
        assert!(overlaps(
            Path::new("/tmp/example"),
            Path::new("/tmp/example/child")
        ));
        assert!(!overlaps(
            Path::new("/tmp/example"),
            Path::new("/tmp/example-other")
        ));
    }
}
