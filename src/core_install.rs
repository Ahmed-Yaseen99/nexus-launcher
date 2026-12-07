//! Resolve a fresh base package and corroborate both rights before starting Xodus.
#![allow(dead_code)] // The durable queue will own admission and observe the streaming child.

use std::collections::HashSet;
use std::fs::{self, DirBuilder, File};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::core::{beneath, descend, invalid, profile_directory};
use crate::core_account::{cli, portable_command, status};
use crate::core_entitlements::{effective_market, install_proof_locked, market_code, product_id};
use crate::core_game_libraries::Location;
use crate::core_install_state::Receipt;
use crate::core_package_plan::{content_id, resolve_pinned};
use crate::domain::util::{install_folder_name, INSTALL_FOLDER_BYTES};

// Only Core can issue this from its exact running online session. Cloning the
// open file description keeps the exclusive profile lock until both owners exit.
pub(crate) struct PlayTransfer {
    pub(crate) lease: File,
    pub(crate) account: String,
    pub(crate) protected: PlayPaths,
}

#[derive(Clone)]
pub(crate) struct PlayPaths(Vec<(PathBuf,PathBuf,Option<(u64,u64)>)>);

impl PlayPaths {
    pub(crate) fn capture(paths: Vec<PathBuf>) -> io::Result<Self> {
        paths.into_iter().map(|path| {
            let actual=canonical_uncreated(&path)?;
            let identity=path_identity(&actual)?;
            Ok((path,actual,identity))
        }).collect::<io::Result<_>>().map(Self)
    }
    pub(crate) fn check(&self,path:&Path)->io::Result<()> {
        self.check_impl(path,true)
    }
    fn check_impl(&self,path:&Path,whole_tree:bool)->io::Result<()> {
        let actual=canonical_uncreated(path)?;
        let ancestors=existing_ancestors(&actual)?;
        for (original,target,identity) in &self.0 {
            if canonical_uncreated(original)?!=*target || identity.is_some() && path_identity(target)?!=*identity {
                return Err(invalid("The running game's protected folders changed"));
            }
            let aliases=existing_ancestors(target)?;
            if actual.starts_with(target)||whole_tree&&target.starts_with(&actual)
                ||ancestors.iter().any(|(id,left)|aliases.iter().any(|(other,right)|id==other&&(left.starts_with(right)||whole_tree&&right.starts_with(left)))) {
                return Err(invalid("The installation folder overlaps the running game, its content, prefix or runtime"));
            }
        }
        Ok(())
    }
    pub(crate) fn check_library(&self,path:&Path)->io::Result<()> {
        // A containing directory may accept unrelated entries. The exact
        // future target is checked separately before creating or moving it.
        self.check_impl(path,false)
    }
    pub(crate) fn check_library_target(&self,path:&Path)->io::Result<()> {
        match fs::symlink_metadata(path) {
            Ok(_)=>self.check_library(path),
            Err(error) if error.kind()==io::ErrorKind::NotFound=>self.check(path),
            Err(error)=>Err(error),
        }
    }
}

fn path_identity(path:&Path)->io::Result<Option<(u64,u64)>> {
    match fs::metadata(path) {
        Ok(m)=>Ok(Some((m.dev(),m.ino()))),
        Err(e) if e.kind()==io::ErrorKind::NotFound=>Ok(None),
        Err(e)=>Err(e),
    }
}

impl PlayTransfer {
    pub(crate) fn check_path(&self,path:&Path)->io::Result<()> {self.protected.check(path)}
    pub(crate) fn check_directory_entry_write(&self,path:&Path)->io::Result<()> {self.protected.check_library(path)}
    pub(crate) fn duplicate(&self)->io::Result<Self> {
        Ok(Self{lease:self.lease.try_clone()?,account:self.account.clone(),protected:self.protected.clone()})
    }
}

pub(crate) struct DownloadPlay {
    pub(crate) lease: File,
    pub(crate) account: String,
    destination: PathBuf,
    identity: (u64,u64),
    additional_paths: Vec<PathBuf>,
}

fn canonical_uncreated(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() || path.components().any(|c|c==std::path::Component::ParentDir) {
        return Err(invalid("Invalid operation path"));
    }
    let mut ancestor=path;
    let mut suffix=Vec::new();
    loop {
        match ancestor.canonicalize() {
            Ok(mut actual)=>{
                for name in suffix.into_iter().rev(){actual.push(name);}
                return Ok(actual);
            }
            Err(error) if error.kind()==io::ErrorKind::NotFound &&
                ancestor.symlink_metadata().is_err_and(|e|e.kind()==io::ErrorKind::NotFound)=>{
                suffix.push(ancestor.file_name().ok_or_else(||invalid("Invalid operation path"))?);
                ancestor=ancestor.parent().ok_or_else(||invalid("Invalid operation path"))?;
            }
            Err(error)=>return Err(error),
        }
    }
}

fn existing_ancestors(path:&Path)->io::Result<Vec<((u64,u64),&Path)>> {
    let mut result=Vec::new();
    for ancestor in path.ancestors() {
        match fs::metadata(ancestor) {
            Ok(meta)=>result.push(((meta.dev(),meta.ino()),path.strip_prefix(ancestor).unwrap())),
            Err(error) if error.kind()==io::ErrorKind::NotFound=>(),
            Err(error)=>return Err(error),
        }
    }
    Ok(result)
}

fn aliased_overlap(a:&[((u64,u64),&Path)],b:&[((u64,u64),&Path)])->bool {
    a.iter().any(|(id,left)|b.iter().any(|(other,right)|id==other && (left.starts_with(right) || right.starts_with(left))))
}

impl DownloadPlay {
    pub(crate) fn capture(lease:&File,account:&str,destination:&Path)->io::Result<Self> {
        if destination.canonicalize()?!=destination || account.is_empty() {return Err(invalid("The current download changed"));}
        let m=fs::symlink_metadata(destination)?;
        if !m.is_dir(){return Err(invalid("The current download folder changed"));}
        Ok(Self{lease:lease.try_clone()?,account:account.into(),destination:destination.into(),identity:(m.dev(),m.ino()),additional_paths:Vec::new()})
    }
    /// Also cover the DLC parent/publication root and future bundle stages.
    /// A future stage may not exist, but its immediate parent must be canonical.
    pub(crate) fn protect_path(mut self, path: &Path) -> io::Result<Self> {
        let canonical = match path.canonicalize() {
            Ok(actual) => actual,
            Err(error) if error.kind() == io::ErrorKind::NotFound && path.symlink_metadata().is_err_and(|e|e.kind()==io::ErrorKind::NotFound) => {
                path.parent().ok_or_else(||invalid("Invalid download path"))?.canonicalize()?
                    .join(path.file_name().ok_or_else(||invalid("Invalid download path"))?)
            }
            Err(error) => return Err(error),
        };
        if canonical != path { return Err(invalid("The download path changed")); }
        self.additional_paths.push(canonical);
        Ok(self)
    }
    pub(crate) fn duplicate(&self)->io::Result<Self> {
        Ok(Self{lease:self.lease.try_clone()?,account:self.account.clone(),destination:self.destination.clone(),identity:self.identity,additional_paths:self.additional_paths.clone()})
    }
    pub(crate) fn check_paths(&self,protected:&[&Path])->io::Result<()> {
        let m=fs::symlink_metadata(&self.destination)?;
        if !m.is_dir() || (m.dev(),m.ino())!=self.identity || self.destination.canonicalize()?!=self.destination {
            return Err(invalid("The current download folder changed. Wait for the download to finish before playing."));
        }
        for path in protected {
            let actual=canonical_uncreated(path)?;
            let ancestors=existing_ancestors(&actual)?;
            for target in std::iter::once(&self.destination).chain(&self.additional_paths) {
                if canonical_uncreated(target)? != *target {
                    return Err(invalid("The download path changed"));
                }
                if target.starts_with(&actual) || actual.starts_with(target)
                    || aliased_overlap(&ancestors,&existing_ancestors(target)?) {
                    return Err(invalid("The current download overlaps this game, its saves or its runtime."));
                }
            }
        }
        Ok(())
    }
    pub(crate) fn permits_account(&self,auth:&Value,game:&Value)->bool {
        auth["stored"]==true && auth["running"]!=true && auth["username"]==self.account
            && crate::core_saved_accounts::license_account(&game["licenseAccount"]).is_none_or(|bound|bound==self.account)
    }
}

#[cfg(test)]
#[test]
fn download_play_recognizes_overlapping_relative_paths_across_directory_aliases() {
    let active=[((1,7),Path::new("")),((1,9),Path::new("active"))];
    assert!(aliased_overlap(&active,&[((1,7),Path::new("new/prefix"))]));
    let future_stage=[((1,7),Path::new("dlc-stage"))];
    assert!(aliased_overlap(&future_stage,&[((1,7),Path::new("dlc-stage/prefix"))]));
    assert!(!aliased_overlap(&future_stage,&[((1,7),Path::new("unrelated/prefix"))]));
}

/// Keep physical names separate from stable IDs. Claim an unpredictable,
/// private empty directory first, then publish its captured inode atomically.
fn reserve_install_folder(
    library: &Location, owner: u32, title: &str, product: &str, protected: &[PathBuf], play:Option<&PlayPaths>,
) -> io::Result<(String, File)> {
    if fs::read_link(beneath(&library.dir))? != library.path {
        return Err(invalid("The selected library folder changed"));
    }
    let mut occupied = HashSet::new();
    for path in protected {
        if library.path.starts_with(path) {
            return Err(invalid("The selected library overlaps a saved installation or runtime"));
        }
        if let Ok(relative) = path.strip_prefix(&library.path) {
            if let Some(std::path::Component::Normal(name)) = relative.components().next() {
                occupied.insert(name.to_string_lossy().to_lowercase());
            }
        }
    }
    for entry in fs::read_dir(beneath(&library.dir))? {
        occupied.insert(entry?.file_name().to_string_lossy().to_lowercase());
    }

    let base = install_folder_name(title, product);
    let candidates = (1..=128).map(|n| {
        let suffix = if n == 1 { String::new() } else { format!("-{n}") };
        let mut limit = base.len().min(INSTALL_FOLDER_BYTES - suffix.len());
        while !base.is_char_boundary(limit) { limit -= 1; }
        format!("{}{suffix}", base[..limit].trim_end_matches('-'))
    }).filter(|name| !occupied.contains(&name.to_lowercase())).collect::<Vec<_>>();
    let unavailable = || io::Error::new(io::ErrorKind::AlreadyExists, "No unused folder name is available for this game");
    if candidates.is_empty() { return Err(unavailable()); }
    if let Some(play)=play {play.check_library(&library.path)?;}

    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    // Do not recursively clean a directory reached through a mutable library
    // pathname on failure. At most a single empty private staging dir remains.
    let temp = tempfile::Builder::new().prefix(".nexus-install-stage-")
        .permissions(fs::Permissions::from_mode(0o700)).tempdir_in(beneath(&library.dir))?.keep();
    let leaf = temp.file_name().ok_or_else(|| invalid("Invalid staging directory"))?;
    let stage = descend(library.dir.try_clone()?, Path::new(leaf), Some(owner))?;
    if fs::read_link(beneath(&stage))? != library.path.join(leaf)
        || stage.metadata()?.mode() & 0o777 != 0o700
        || fs::read_dir(beneath(&stage))?.next().transpose()?.is_some() {
        return Err(invalid("The private installation folder changed"));
    }
    let from = std::ffi::CString::new(leaf.as_bytes())?;
    let fd = library.dir.as_raw_fd();
    for name in candidates {
        if let Some(play)=play {play.check(&library.path.join(&name))?;}
        let to = std::ffi::CString::new(name.as_bytes())?;
        // Both names are single components relative to the owned library FD.
        // Never fall back to a rename that can replace an existing directory.
        if unsafe { nix::libc::renameat2(fd, from.as_ptr(), fd, to.as_ptr(), nix::libc::RENAME_NOREPLACE) } == 0 {
            if fs::read_link(beneath(&stage))? != library.path.join(&name) {
                return Err(invalid("The claimed installation folder changed"));
            }
            library.dir.sync_all()?;
            return Ok((name, stage));
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::AlreadyExists { return Err(error); }
    }
    Err(unavailable())
}

pub(crate) struct Prepared {
    profile: PathBuf,
    owner: u32,
    lease: File,
    binary: File,
    offer: String,
    base: String,
    content: String,
    market: String,
    parallel: u8,
    account: String,
    pub(crate) title: String,
    pub(crate) addons: Vec<crate::core_content_install::Addon>,
    expires: DateTime<Utc>,
    library: String,
    required_bytes: u64,
    play_protected: Option<PlayPaths>,
}

fn selected_base<'a>(plan: &'a Value, offer: &str, market: &str, content: &str) -> io::Result<&'a str> {
    let refuse = || invalid("Selected PC base package is no longer available");
    if plan["rootProductId"].as_str() != Some(offer) || plan["market"].as_str() != Some(market) { return Err(refuse()); }
    let rows = plan["choices"].as_array().ok_or_else(refuse)?;
    let mut matches = rows.iter().filter(|row| row["contentId"].as_str() == Some(content));
    let row = matches.next().ok_or_else(refuse)?;
    if matches.next().is_some() { return Err(refuse()); }
    row["productId"].as_str().filter(|id| product_id(id)).ok_or_else(refuse)
}

fn supports_fresh_msixvc2(help: &[u8]) -> bool {
    help.split(|b| *b == b'\n')
        .any(|line| line.strip_suffix(b"\r").unwrap_or(line) == b"Nexus capabilities: msixvc2-fresh-v1")
}

impl Prepared {
    pub(crate) fn account_matches(&self, account: &str) -> bool { self.account == account }
    pub(crate) fn lend_play(&self,command:&Command)->io::Result<DownloadPlay> {
        let destination=command.get_current_dir().ok_or_else(||invalid("The active download has no destination"))?;
        DownloadPlay::capture(&self.lease,&self.account,destination)
    }
    pub(crate) fn lease(&self) -> &File { &self.lease }
    pub(crate) fn account(&self) -> &str { &self.account }
    pub(crate) fn capture(profile: &Path, configured: &str, market: &str, offer: &str, content: &str) -> io::Result<Self> {
        Self::capture_in(profile,configured,market,offer,content,"default")
    }

    pub(crate) fn capture_in(profile:&Path,configured:&str,market:&str,offer:&str,content:&str,library:&str)->io::Result<Self> {
        Self::capture_bundle(profile,configured,market,offer,content,library,&[])
    }
    pub(crate) fn capture_bundle(profile:&Path,configured:&str,market:&str,offer:&str,content:&str,library:&str,addons:&[crate::core_content_install::Addon])->io::Result<Self> {
        Self::capture_package(profile,configured,market,offer,Some(content),library,addons,None,true)
    }
    pub(crate) fn capture_update(profile:&Path,configured:&str,market:&str,offer:&str,content:Option<&str>)->io::Result<Self> {
        Self::capture_package(profile,configured,market,offer,content,"default",&[],None,false)
    }
    pub(crate) fn capture_during_play(profile:&Path, configured:&str,market:&str, offer:&str, content:&str,library:&str, addons:&[crate::core_content_install::Addon],transfer:PlayTransfer)->io::Result<Self> {
        Self::capture_package(profile,configured,market,offer,Some(content),library,addons,Some(transfer),true)
    }
    pub(crate) fn capture_update_during_play(profile:&Path,configured:&str,market:&str,offer:&str,wanted:Option<&str>,transfer:PlayTransfer)->io::Result<Self> {
        Self::capture_package(profile,configured,market,offer,wanted,"default",&[],Some(transfer),false)
    }
    pub(crate) fn check_play_path(&self,path:&Path)->io::Result<()> {
        self.play_protected.as_ref().map_or(Ok(()),|play|play.check(path))
    }
    fn capture_package(profile:&Path,configured:&str,market:&str,offer:&str,wanted:Option<&str>,library:&str,addons:&[crate::core_content_install::Addon],transfer:Option<PlayTransfer>,allow_owned_bundle:bool)->io::Result<Self> {
        if !product_id(offer) || wanted.is_some_and(|cid| !content_id(cid)) || !market_code(market)
            || effective_market(configured).as_deref() != Some(market) {
            return Err(invalid("Choose a Store package for the current market"));
        }
        let owner = fs::metadata("/proc/self")?.uid();
        let (lease, borrowed_account, play_protected)=if let Some(play)=transfer {
            if crate::core_entitlements::lease_owner(profile,&play.lease).ok()!=Some(owner) {
                return Err(invalid("The running game no longer owns this profile"));
            }
            play.check_directory_entry_write(profile)?;
            (play.lease,Some(play.account),Some(play.protected))
        } else {
            let lease=profile_directory(profile,owner)?;
            lease.try_lock().map_err(|_| invalid("The private launcher profile is busy"))?;
            (lease,None,None)
        };
        if lease.metadata()?.mode() & 0o077 != 0 { return Err(invalid("Unsafe install profile permissions")); }
        let parallel = crate::core_settings::capture_parallel_downloads(&lease, owner)?;
        let auth=status(profile)?;
        if auth["stored"] != true || borrowed_account.as_deref().is_some_and(|owner|auth["username"].as_str()!=Some(owner)) {
            return Err(invalid("Sign in with the installation's original Store account"));
        }
        let binary = cli(owner)?;
        let plan = resolve_pinned(offer, market, &binary)?;
        let content = match wanted {
            Some(cid) => cid,
            None => plan["choices"].as_array().filter(|rows| rows.len()==1).and_then(|rows| rows[0]["contentId"].as_str())
                .filter(|cid| content_id(cid)).ok_or_else(|| invalid("No unambiguous PC package is available to update this game"))?,
        };
        let base = selected_base(&plan, offer, market, content)?.to_owned();
        let title = plan["choices"].as_array().and_then(|rows| rows.iter().find(|row| row["contentId"].as_str() == Some(content)))
            .and_then(|row| row["title"].as_str()).ok_or_else(|| invalid("Missing package title"))?.to_owned();
        let choice=plan["choices"].as_array().and_then(|rows|rows.iter().find(|r|r["contentId"].as_str()==Some(content))).ok_or_else(||invalid("Missing package size data"))?;
        let mut required_bytes=[choice["downloadBytes"].as_u64(),choice["installBytes"].as_u64()].into_iter().flatten().try_fold(0u64,|sum,n|sum.checked_add(n)).ok_or_else(||invalid("Invalid package size"))?;
        let (account,expires)=if addons.is_empty(){
            let access=if allow_owned_bundle {
                crate::core_entitlements::standalone_install_proof_locked(profile,market,&binary,offer,&base)
            }else{install_proof_locked(profile,market,&binary,offer,&base)};
            access.map_err(|_|invalid("The current account does not have verified access to the selected game"))?
        }else{
            if addons.len()>32{return Err(invalid("Too many selected add-ons"));}
            let proof=crate::core_entitlements::library_proof_locked(profile,market,&binary).map_err(|_|invalid("Store access could not be verified"))?;
            let access=|id:&str|proof.entries.get(id).filter(|(kind,until)|matches!(*kind,"owned"|"gamepass")&&*until>Utc::now()).map(|(_,until)|*until).ok_or_else(||invalid("The selected content needs current Store access"));
            let mut expires=proof.expiry.min(access(offer)?).min(access(&base)?);
            let mut seen=std::collections::HashSet::new();
            for addon in addons {
                if !seen.insert(addon.product.clone()){return Err(invalid("Duplicate selected add-on"));}
                let metadata=crate::core_content_catalog::selected(&base,content,&addon.product,&addon.content,&proof)?;
                expires=expires.min(access(&addon.product)?);
                for n in [metadata["downloadBytes"].as_u64(),metadata["installBytes"].as_u64()].into_iter().flatten(){required_bytes=required_bytes.checked_add(n).ok_or_else(||invalid("Invalid content size"))?;}
            }
            (proof.account,expires)
        };
        if borrowed_account.is_some_and(|owner|owner!=account) {return Err(invalid("The Store account changed during preparation"));}
        Ok(Self { profile: profile.into(), owner, lease, binary, play_protected, offer: offer.into(), base, content: content.into(), market: market.into(), parallel, account, title, expires, library:library.into(),required_bytes,addons:addons.to_vec() })
    }

    /// Reserve a new direct child of the chosen library; publish its exact
    /// binding under the unchanged task ID before handing a command to the queue.
    pub(crate) fn claim_streaming(&self, configured: &str, id: &str) -> io::Result<(Command, Receipt<'_>)> {
        match crate::core_install_state::receipt_version(&self.lease, self.owner, id) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
            Ok(_) => return Err(invalid("An installation already owns this task ID")),
        }
        self.assert_current(configured)?;
        let snapshot = self.assert_not_installed()?;
        if snapshot["downloads"].as_array().is_some_and(|rows| rows.iter().any(|row| row["canResumeRecovered"] == true
            && (row["productId"] == self.offer || row["baseProductId"] == self.base))) {
            return Err(invalid("Resume the owned installation checkpoint instead"));
        }
        if self.library=="default" {
            if let Some(play)=&self.play_protected {play.check_library_target(&self.profile.join("Games"))?;}
        }
        self.check_play_path(&self.profile.join(format!("rust-install-{id}.json")))?;
        let location=crate::core_game_libraries::selected_for_install(&self.profile,&self.lease,self.owner,&self.library)?;
        if !self.addons.is_empty()&&!location.path.to_str().is_some_and(|s|s.len()<190&&!s.contains(';')){return Err(invalid("This library path exceeds managed add-on runtime limits"));}
        let stats=nix::sys::statvfs::fstatvfs(&location.dir).map_err(io::Error::from)?;
        let free=(stats.fragment_size() as u64).checked_mul(stats.blocks_available() as u64).ok_or_else(||invalid("Library capacity unavailable"))?;
        if self.required_bytes>free{return Err(invalid("Not enough free space in the selected library"));}

        let mut protected = crate::core_install_state::recorded_destinations(&self.profile, &self.lease, self.owner)?;
        let state = crate::core::read_state(&self.lease, self.owner)?;
        let paths = |rows: &Value, key: &str| -> Vec<PathBuf> {
            rows.as_array().into_iter().flatten().filter_map(|row| row[key].as_str())
                .map(Path::new).filter(|path| path.is_absolute()).map(Path::to_path_buf).collect()
        };
        // Keep even hidden or missing registered paths apart. A missing path
        // below a candidate also prevents using the candidate as a new base.
        protected.extend(paths(&state["games"], "path"));
        protected.extend(paths(&snapshot["downloads"], "destination"));
        protected.extend(paths(&snapshot["gameLibraries"]["locations"], "path").into_iter().filter(|path| *path != location.path));
        if let Some(runtime) = snapshot["settings"]["runtimeRoot"].as_str() { protected.push(runtime.into()); }
        for addon in &self.addons {self.check_play_path(&location.path.join(format!("{id}-{}",addon.product)))?;}
        let (leaf, stage) = reserve_install_folder(&location, self.owner, &self.title, &self.base, &protected,self.play_protected.as_ref())?;
        self.check_play_path(&location.path.join(&leaf))?;
        let receipt = Receipt::begin_named(&self.lease, self.owner, id, &self.offer, &self.base, &self.content,
            &self.market, &self.title, &location, &leaf, &stage, &self.account, &self.addons)?.with_fresh_evidence();
        let destination = receipt.streaming_destination()?;
        self.check_play_path(&destination)?;
        let mut command = self.streaming_into(&destination, Path::new("."));
        if self.addons.is_empty() {
            let mut capabilities = portable_command(&self.profile, &self.binary);
            capabilities.args(["streaming", "--help"]);
            if crate::core_account::read_bounded(&mut capabilities, 16 * 1024, std::time::Duration::from_secs(3))
                .is_ok_and(|bytes| supports_fresh_msixvc2(&bytes))
            {
                command.arg("--fresh-msixvc2");
            }
        }
        Ok((command, receipt))
    }

    pub(crate) fn recover_streaming(&self, configured: &str, id: &str) -> io::Result<(Command, Receipt<'_>)> {
        self.assert_current(configured)?;
        self.assert_not_installed()?;
        let receipt = Receipt::recover(&self.lease, self.owner, id,
            &self.offer, &self.base, &self.content, &self.market)?.bind_resumed_account(&self.account)?;
        let destination = receipt.streaming_destination()?;
        let argument = if receipt.uses_named_destination() { Path::new(".") } else { &destination };
        Ok((self.streaming_into(&destination, argument), receipt))
    }

    fn streaming_at(&self,destination:&Path)->Command{
        self.streaming_into(destination, destination)
    }

    fn streaming_into(&self,destination:&Path,argument:&Path)->Command{
        let mut command = portable_command(&self.profile, &self.binary);
        // No optional pkexec path; install requires already-verified device/account access.
        command.env("PATH", "/dev/null").current_dir(&destination).args(["streaming", &self.offer]).arg(argument)
            .arg("--parallel").arg(self.parallel.to_string())
            .args(["--market", &self.market, "--selected-content-id", &self.content, "--progress-json"]);
        command
    }

    pub(crate) fn claim_update_streaming(&self,configured:&str,game_id:&str,latest:&str)->io::Result<(Command,crate::core_game_update_plan::stage::Destination<'_>)>{
        self.assert_current(configured)?;
        let current=crate::core::snapshot(&self.profile)?;let game=current["games"].as_array().and_then(|rows|rows.iter().find(|g|g["id"]==game_id)).filter(|g|g["storeId"]==self.offer).ok_or_else(||invalid("The selected game does not match this update proof"))?;
        let destination=crate::core_game_update_plan::stage::Destination::claim(&self.profile,game,&self.base,&self.content,&self.market,latest,&self.update_account_key())?;
        destination.assert_saved(&self.profile,&self.offer,&self.base,&self.content,&self.market)?;
        if self.required_bytes>destination.available_bytes()?{return Err(invalid("Not enough free space beside the installed game for its separate update"));}
        let command=self.streaming_at(destination.path_for_sdk()?);Ok((command,destination))
    }

    pub(crate) fn update_binding(&self) -> (&str, &str, String) { (&self.base, &self.content, self.update_account_key()) }
    pub(crate) fn installed_update_command(&self, configured: &str, destination: &Path) -> io::Result<Command> {
        self.assert_current(configured)?;
        self.check_play_path(destination)?;
        Ok(if self.play_protected.is_some() {self.streaming_into(destination,Path::new("."))}else{self.streaming_at(destination)})
    }

    fn update_account_key(&self)->String{use sha2::Digest;format!("{:x}",sha2::Sha256::digest(self.account.as_bytes()))}
    pub(crate)fn recover_update_streaming(&self,configured:&str,game_id:&str,leaf:&str,latest:&str)->io::Result<crate::core_game_update_plan::stage::Recovered<'_>>{
        use crate::core_game_update_plan::stage::{Destination,Recovered};self.assert_current(configured)?;let current=crate::core::snapshot(&self.profile)?;let game=current["games"].as_array().and_then(|rows|rows.iter().find(|g|g["id"]==game_id)).filter(|g|g["storeId"]==self.offer).ok_or_else(||invalid("The saved update does not match this game proof"))?;
        let destination=Destination::recover(&self.profile,game,leaf,&self.base,&self.content,&self.market,latest,&self.update_account_key())?;destination.assert_saved(&self.profile,&self.offer,&self.base,&self.content,&self.market)?;
        if let Some(row)=destination.ready_receipt()?{return destination.recover_verified(row).map(Recovered::Verified);}
        let command=self.streaming_at(destination.path_for_sdk()?);Ok(Recovered::Transfer(command,destination))
    }
    fn assert_not_installed(&self) -> io::Result<Value> {
        let snapshot = crate::core::snapshot(&self.profile)?;
        if snapshot["games"].as_array().is_some_and(|rows| rows.iter().any(|row| ["storeId", "offerProductId"].iter().any(|key|
            row[*key].as_str().is_some_and(|id| id == self.offer || id == self.base)))) {
            return Err(invalid("The selected Store game is already installed"));
        }
        Ok(snapshot)
    }

    fn assert_current(&self, configured: &str) -> io::Result<()> {
        let current = profile_directory(&self.profile, self.owner)?.metadata()?;
        let lease = self.lease.metadata()?;
        if (current.dev(),current.ino()) != (lease.dev(),lease.ino())
            || effective_market(configured).as_deref() != Some(self.market.as_str())
            || DateTime::<Utc>::from(SystemTime::now()) >= self.expires {
            return Err(invalid("Install proof expired or no longer applies to this profile"));
        }
        let current = status(&self.profile)?;
        if current["stored"] != true || current["username"].as_str() != Some(&self.account)
            || DateTime::<Utc>::from(SystemTime::now()) >= self.expires {
            return Err(invalid("Install account or license changed"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn msixvc2_is_negotiated_only_with_the_exact_backend_capability() {
        assert!(supports_fresh_msixvc2(b"Usage: streaming\nNexus capabilities: msixvc2-fresh-v1\r\n"));
        assert!(!supports_fresh_msixvc2(b"Nexus capabilities: update-recovery-v1\n"));
        assert!(!supports_fresh_msixvc2(b"Nexus capabilities: msixvc2-fresh-v10\n"));
    }

    #[test]
    fn install_folder_reservation_never_reuses_a_case_variant_file_or_symlink() {
        use std::os::unix::fs::symlink;
        let slot = tempfile::tempdir().unwrap();
        let path = slot.path().canonicalize().unwrap().join("Games");
        fs::create_dir(&path).unwrap();
        let dir = File::open(&path).unwrap();
        let owner = dir.metadata().unwrap().uid();
        let library = Location { id: "fixture".into(), path: path.clone(), dir, marker: None };
        let title = "Forza Horizon 5";
        let product = "AAA000000001";
        let installed = path.join("forza-horizon-5");
        fs::create_dir(&installed).unwrap();
        fs::write(installed.join("saved.sav"), b"original save").unwrap();
        symlink(slot.path().join("missing"), path.join("Forza-Horizon-5-2")).unwrap();
        fs::write(path.join("FORZA-HORIZON-5-3"), b"existing regular file").unwrap();
        let protected = [path.join("Forza-Horizon-5-4/saved-registration")];

        let (name, stage) = reserve_install_folder(&library, owner, title, product, &protected,None).unwrap();
        assert_eq!(name, "Forza-Horizon-5-5");
        assert_eq!(fs::read_link(beneath(&stage)).unwrap(), path.join(&name));
        assert_eq!(fs::read_dir(beneath(&stage)).unwrap().count(), 0);
        let (other, _) = reserve_install_folder(&library, owner, title, "AAA000000002", &protected,None).unwrap();
        assert_eq!(other, "Forza-Horizon-5-6");
        assert_eq!(fs::read(installed.join("saved.sav")).unwrap(), b"original save");
        assert!(fs::symlink_metadata(path.join("Forza-Horizon-5-2")).unwrap().is_symlink());
        assert_eq!(fs::read(path.join("FORZA-HORIZON-5-3")).unwrap(), b"existing regular file");
        assert!(!path.join("Forza-Horizon-5-4").exists());
        assert!(reserve_install_folder(&library, owner, title, product, &[path.clone()],None).is_err());
    }

    #[test]
    fn install_folder_reservation_uses_readable_and_byte_bounded_unique_names() {
        let slot = tempfile::tempdir().unwrap();
        let path = slot.path().canonicalize().unwrap();
        let dir = File::open(&path).unwrap();
        let owner = dir.metadata().unwrap().uid();
        let library = Location { id: "fixture".into(), path, dir, marker: None };
        let (forza, _) = reserve_install_folder(&library, owner, "Forza Horizon 5", "AAA000000001", &[],None).unwrap();
        assert_eq!(forza, "Forza-Horizon-5");
        let title = "夏".repeat(200);
        let (first, _) = reserve_install_folder(&library, owner, &title, "AAA000000002", &[],None).unwrap();
        let (second, _) = reserve_install_folder(&library, owner, &title, "AAA000000003", &[],None).unwrap();
        assert!(first.len() <= INSTALL_FOLDER_BYTES && second.len() <= INSTALL_FOLDER_BYTES);
        assert!(second.ends_with("-2"));
        assert!(crate::domain::util::valid_install_folder_name(&second));
    }

    #[test]
    fn download_during_play_keeps_the_exclusive_lease_and_excludes_owned_paths() {
        let slot=tempfile::tempdir().unwrap();
        let held=File::open(slot.path()).unwrap();held.try_lock().unwrap();
        let shared=held.try_clone().unwrap();
        let external=File::open(slot.path()).unwrap();
        assert!(external.try_lock().is_err());
        drop(held);
        assert!(external.try_lock().is_err(),"The download must retain the original lock after game exit");
        drop(shared);external.try_lock().unwrap();
        let paths=vec![slot.path().join("games/running"),slot.path().join("prefix"),slot.path().join("runtime/build"),slot.path().join("dlc/in-use")];
        for path in &paths {fs::create_dir_all(path).unwrap();}
        let protected=PlayPaths::capture(paths.clone()).unwrap();
        let alias=slot.path().join("content-alias");
        std::os::unix::fs::symlink(&paths[3],&alias).unwrap();
        for path in [paths[0].clone(),paths[0].join("child"),paths[1].join("saves"),slot.path().join("runtime"),alias.join("new")] {
            assert!(protected.check(&path).is_err(),"{path:?}");
        }
        let unrelated=slot.path().join("games/new-game");
        assert!(protected.check(&unrelated).is_ok());
        fs::rename(&paths[3],slot.path().join("previous-dlc")).unwrap();
        fs::create_dir(&paths[3]).unwrap();
        assert!(protected.check(&unrelated).is_err(),"Replaced in-use content invalidates the loan");
    }

    #[test]
    fn launch_during_download_keeps_exact_lock_and_does_not_cross_accounts_or_paths() {
        let t=tempfile::tempdir().unwrap();let t=t.path().canonicalize().unwrap();
        let lease=File::open(&t).unwrap();lease.try_lock().unwrap();
        let destination=t.join("download");fs::create_dir(&destination).unwrap();
        let loan=DownloadPlay::capture(&lease,"owner@example.invalid",&destination).unwrap();
        let auth=json!({"stored":true,"username":"owner@example.invalid"});
        assert!(loan.permits_account(&auth,&json!({})));
        assert!(!loan.permits_account(&auth,&json!({"licenseAccount":"other@example.invalid"})));
        assert!(!loan.permits_account(&json!({"stored":true,"running":true,"username":"owner@example.invalid"}),&json!({})));
        assert!(loan.check_paths(&[&destination.join("save"),&t.join("other")]).is_err());
        assert!(loan.check_paths(&[&t.join("other")]).is_ok());
        let game=loan.duplicate().unwrap();drop(loan);drop(lease);
        let other=File::open(&t).unwrap();assert!(other.try_lock().is_err());
        fs::rename(&destination,t.join("held-old")).unwrap();fs::create_dir(&destination).unwrap();
        assert!(game.check_paths(&[&t.join("other")]).is_err());
        drop(game);other.try_lock().unwrap();
    }

    #[test]
    fn parallel_streams_reaches_base_and_update_command() {
        let slot=tempfile::Builder::new().prefix("streams-base-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=slot.path().join("service");DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let owner=fs::metadata("/proc/self").unwrap().uid();
        crate::core_settings::update(&profile,&json!({"parallelDownloads":16})).unwrap();
        let lease=profile_directory(&profile,owner).unwrap();
        let parallel=crate::core_settings::capture_parallel_downloads(&lease,owner).unwrap();
        let prepared=Prepared { owner, lease, parallel, profile, binary:File::open("/dev/null").unwrap(),
            offer:"AAA000000001".into(),base:"AAA000000002".into(),content:"12345678-1234-abcd-9876-123456789abc".into(),
            market:"CZ".into(),account:"inert".into(),title:"Inert".into(),addons:vec![],expires:Utc::now(),
            library:"default".into(),required_bytes:0,play_protected:None };
        let command=prepared.streaming_at(slot.path());
        let args=command.get_args().map(|arg|arg.to_str().unwrap()).collect::<Vec<_>>();
        assert!(args.windows(2).any(|args|args==["--parallel","16"]));
        assert!(args.windows(2).any(|args|args==["--market","CZ"]));
        assert!(args.contains(&"--progress-json"));
    }

    #[test]
    fn selected_choice_must_be_unique_and_bound_to_offer_and_market() {
        let offer = "AAA000000001";
        let base = "AAA000000002";
        let cid = "12345678-1234-abcd-9876-123456789abc";
        let mut plan = json!({"rootProductId":offer,"market":"US","choices":[{"productId":base,"contentId":cid}]});
        assert_eq!(selected_base(&plan,offer,"US",cid).unwrap(),base);
        assert!(selected_base(&plan,base,"US",cid).is_err());
        assert!(selected_base(&plan,offer,"CZ",cid).is_err());
        assert!(selected_base(&plan,offer,"US","unknown").is_err());
        let duplicate = plan["choices"][0].clone();
        plan["choices"].as_array_mut().unwrap().push(duplicate);
        assert!(selected_base(&plan,offer,"US",cid).is_err());
    }

    #[test]
    #[ignore = "requires the existing isolated account in an ephemeral overlay and a disposable seeded DOOM 64 stage"]
    fn actual_recovery_preserves_binding_and_commits() {
        use std::time::Duration;
        let root = PathBuf::from(std::env::var_os("NEXUS_RUST_INSTALL_TEST_ROOT").unwrap());
        let offer = "9MXND4PQLK3W";
        let plan = crate::core_package_plan::resolve(offer, "US").unwrap();
        let choices = plan["choices"].as_array().unwrap();
        assert_eq!(choices.len(), 1);
        let cid = choices[0]["contentId"].as_str().unwrap();
        let leaf = "doom64-stage";
        // Seed only the isolated test receipt. The transferred files are from
        // an earlier authenticated disposable run, never from an original game.
        if !root.join("rust-install-doom64-stage.json").exists() {
            let initial = Prepared::capture(&root, "US", "US", offer, cid).unwrap();
            crate::core_install_state::Receipt::begin(&initial.lease, initial.owner, leaf, offer,
                &initial.base, cid, "US", "DOOM 64").unwrap();
        }
        assert!(crate::core::snapshot(&root).unwrap()["games"].as_array().unwrap().is_empty());
        let resumed = Prepared::capture(&root, "US", "US", offer, cid).unwrap();
        assert!(resumed.recover_streaming("CZ", leaf).is_err());
        assert!(crate::core_install_state::Receipt::recover(&resumed.lease, resumed.owner, leaf, offer,
            &resumed.base, "12345678-1234-abcd-9876-123456789abc", "US").is_err());
        let (mut command, receipt) = resumed.recover_streaming("US", leaf).unwrap();
        receipt.arm_spawn_destination(&mut command).unwrap();
        let output = crate::core_account::read_bounded(&mut command, 2 * 1024 * 1024, Duration::from_secs(190)).unwrap();
        let transferred = receipt.finish(&output).unwrap();
        println!("Native recovery completed with {transferred} newly processed payload bytes.");
        assert_eq!(transferred, 0, "the seeded package must require no further payload processing");
        assert!(resumed.recover_streaming("US", leaf).is_err(), "a completed record must not restart");
        drop(resumed);
        let state = crate::core::snapshot(&root).unwrap();
        assert_eq!(state["downloads"][0]["status"], "completed");
        assert_eq!(state["games"][0]["storeId"], offer);
        println!("PASS: exact scoped recovery with actual Xodus exited successfully and committed one completed DOOM 64 record.");
    }

    #[test]
    #[ignore = "requires the existing isolated account in an ephemeral overlay and a fresh writable Games directory"]
    fn actual_doom64_installs_through_rust_with_a_fresh_account_proof() {
        use std::time::Duration;
        let root = PathBuf::from(std::env::var_os("NEXUS_RUST_INSTALL_TEST_ROOT").unwrap());
        let games = root.join("Games");
        assert!(games.read_dir().unwrap().next().is_none());
        let offer = "9MXND4PQLK3W";
        let plan = crate::core_package_plan::resolve(offer,"US").unwrap();
        let choices = plan["choices"].as_array().unwrap();
        assert_eq!(choices.len(),1);
        assert!(choices[0]["title"].as_str().unwrap().contains("DOOM 64"));
        let cid = choices[0]["contentId"].as_str().unwrap();
        let prepared = Prepared::capture(&root,"US","US",offer,cid).unwrap();
        assert_eq!(prepared.base,choices[0]["productId"].as_str().unwrap());
        assert!(prepared.claim_streaming("CZ","stale-doom64").is_err());
        assert!(!games.join("stale-doom64").exists());
        let (mut command, receipt) = prepared.claim_streaming("US","doom64-stage").unwrap();
        let stage = command.get_current_dir().unwrap().to_owned();
        assert_eq!(stage, games.join(install_folder_name(&prepared.title, &prepared.base)));
        assert!(prepared.claim_streaming("US","doom64-stage").is_err());
        println!("PASS: current account licensed the real base game and offer; scoped staging claim and stale-market rejection passed.");
        let before = crate::core::snapshot(&root).unwrap();
        assert!(before["games"].as_array().unwrap().is_empty());
        assert_eq!(before["downloads"][0]["status"], "failed");
        receipt.arm_spawn_destination(&mut command).unwrap();
        let output = crate::core_account::read_bounded(&mut command, 2 * 1024 * 1024, Duration::from_secs(190)).unwrap();
        receipt.finish(&output).unwrap();
        drop(prepared);
        let after = crate::core::snapshot(&root).unwrap();
        assert_eq!(after["games"][0]["installState"], "ready");
        assert_eq!(after["games"][0]["storeId"], offer);
        assert_eq!(after["downloads"][0]["status"], "completed");
        let frames: Vec<Value> = output.split(|ch| *ch == b'\n').filter_map(|line| line.strip_prefix(b"NEXUS_PROGRESS "))
            .map(|line| serde_json::from_slice(line).unwrap()).collect();
        assert!(frames.iter().all(|frame| frame["schema"] == 1 && frame["event"] == "progress"));
        assert!(frames.windows(2).all(|pair| pair[0]["sequence"].as_u64().unwrap() < pair[1]["sequence"].as_u64().unwrap()));
        let completion = frames.last().unwrap();
        assert_eq!(completion["phase"],"complete");
        let bytes = completion["completedBytes"].as_u64().unwrap();
        assert!(bytes > 50_000_000);
        let mut queue = vec![(stage,0)];
        let mut manifest = false;
        let mut executable = false;
        let mut seen = 0;
        while let Some((dir,depth)) = queue.pop() {
            assert!(depth < 12);
            for item in dir.read_dir().unwrap() {
                let item = item.unwrap();
                seen += 1; assert!(seen < 10_000);
                let kind = item.file_type().unwrap(); assert!(!kind.is_symlink());
                let name = item.file_name().to_string_lossy().to_ascii_lowercase();
                if kind.is_dir() { queue.push((item.path(),depth+1)); }
                if kind.is_file() && name == "appxmanifest.xml" { manifest = true; }
                if kind.is_file() && name.ends_with(".exe") { executable = true; }
            }
        }
        assert!(manifest && executable);
        println!("PASS: pinned Xodus streamed DOOM 64 into the fresh isolated directory, completed {bytes} bytes with exit 0, and wrote a real manifest and executable.");
    }
}
