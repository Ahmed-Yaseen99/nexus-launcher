//! One licensed add-on transfer, in a fresh sibling stage, never in the base game.
use crate::core::{beneath, descend, invalid, profile_directory};
use crate::core_account::{cli, portable_command, status};
use crate::core_entitlements::{self as rights, product_id};
use crate::core_game_libraries::Location;
use crate::core_install::PlayTransfer;
use crate::core_package_plan::content_id;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug)]
pub(crate) struct Addon {
    pub product: String,
    pub content: String,
}
impl Addon {
    pub fn parse(value: &Value) -> Option<Vec<Self>> {
        if value.is_null() {
            return Some(Vec::new());
        }
        let rows = value.as_array()?;
        if rows.len() > 32 {
            return None;
        }
        let mut products = std::collections::HashSet::new();
        let mut contents = std::collections::HashSet::new();
        rows.iter()
            .map(|r| {
                if r.as_object()?.len() != 2 {
                    return None;
                }
                let product = r["productId"].as_str().filter(|s| product_id(s))?;
                let content = r["contentId"].as_str().filter(|s| content_id(s))?;
                if !products.insert(product) || !contents.insert(content) {
                    return None;
                }
                Some(Self {
                    product: product.into(),
                    content: content.into(),
                })
            })
            .collect()
    }
    pub fn json(&self) -> Value {
        json!({"productId":self.product,"contentId":self.content})
    }
}
pub(crate) struct Prepared {
    profile: PathBuf,
    owner: u32,
    lease: File,
    binary: File,
    parent: String,
    base: String,
    addon: Addon,
    market: String,
    parallel: u8,
    account: String,
    expires: DateTime<Utc>,
    metadata: Value,
    root: Location,
    play: Option<(PlayTransfer, File)>,
    pub title: String,
}
impl Prepared {
    pub(crate) fn account_matches(&self, account: &str) -> bool { self.account == account }
    pub(crate) fn capture(
        profile: &Path,
        configured: &str,
        market: &str,
        parent: &str,
        addon: Addon,
        bundle_lease: Option<&File>,
    ) -> io::Result<Self> {
        Self::capture_inner(profile, configured, market, parent, addon, bundle_lease, None)
    }
    pub(crate) fn capture_during_play(
        profile: &Path,
        configured: &str,
        market: &str,
        parent: &str,
        addon: Addon,
        transfer: &PlayTransfer,
    ) -> io::Result<Self> {
        Self::capture_inner(profile, configured, market, parent, addon, Some(&transfer.lease), Some(transfer))
    }
    fn capture_inner(
        profile: &Path,
        configured: &str,
        market: &str,
        parent: &str,
        addon: Addon,
        bundle_lease: Option<&File>,
        transfer: Option<&PlayTransfer>,
    ) -> io::Result<Self> {
        if rights::effective_market(configured).as_deref() != Some(market) {
            return Err(invalid("Store market changed"));
        }
        let owner = fs::metadata("/proc/self")?.uid();
        let lease = match bundle_lease {
            Some(lease) if rights::lease_owner(profile, lease).ok() == Some(owner) => lease.try_clone()?,
            Some(_) => return Err(invalid("The bundle no longer owns this profile")),
            None => {
                let lease = profile_directory(profile, owner)?;
                lease.try_lock().map_err(|_| invalid("The launcher profile is busy"))?;
                lease
            }
        };
        if lease.metadata()?.mode() & 0o077 != 0 {
            return Err(invalid("Unsafe profile permissions"));
        }
        let parallel = crate::core_settings::capture_parallel_downloads(&lease, owner)?;
        let (saved, parent_dir) = crate::core_install_state::parent_game(&lease, owner, parent)?;
        let play = if let Some(transfer) = transfer {
            transfer.check_path(&fs::read_link(beneath(&parent_dir))?)?;
            transfer.check_directory_entry_write(&fs::read_link(beneath(&lease))?)?;
            let auth = status(profile)?;
            if auth["stored"] != true || auth["username"].as_str() != Some(transfer.account.as_str()) {
                return Err(invalid("The active Store account changed"));
            }
            Some((transfer.duplicate()?, parent_dir))
        } else {
            None
        };
        let base = saved["base"]
            .as_str()
            .filter(|s| product_id(s))
            .ok_or_else(|| invalid("Invalid base game"))?
            .to_owned();
        let base_content = saved["content"]
            .as_str()
            .filter(|s| content_id(s))
            .ok_or_else(|| invalid("The base game's package binding is unavailable"))?;
        let binary = cli(owner)?;
        let proof = rights::library_proof_locked(profile, market, &binary)
            .map_err(|_| invalid("Current Store access could not be verified"))?;
        if transfer.is_some_and(|transfer| transfer.account != proof.account) {
            return Err(invalid("The active Store account changed"));
        }
        let metadata = crate::core_content_catalog::selected(
            &base,
            base_content,
            &addon.product,
            &addon.content,
            &proof,
        )?;
        let root = crate::core_game_libraries::recorded(profile, &lease, owner, &saved["library"])?;
        let path = root
            .path
            .to_str()
            .filter(|s| !s.contains(';') && s.len() < 190)
            .ok_or_else(|| invalid("The library path is too long for managed runtime content"))?;
        let _ = path;
        let title = metadata["title"]
            .as_str()
            .ok_or_else(|| invalid("Missing add-on title"))?
            .to_owned();
        let expires = [
            proof.expiry,
            proof
                .entries
                .get(&base)
                .ok_or_else(|| invalid("Missing base access"))?
                .1,
            proof
                .entries
                .get(&addon.product)
                .ok_or_else(|| invalid("Missing add-on access"))?
                .1,
        ]
        .into_iter()
        .min()
        .unwrap();
        let value = Self {
            profile: profile.into(),
            owner,
            lease,
            binary,
            parent: parent.into(),
            base,
            addon,
            market: market.into(),
            parallel,
            account: proof.account,
            expires,
            metadata,
            root,
            play,
            title,
        };
        value.current(configured)?;
        Ok(value)
    }
    pub(crate) fn lend_play(&self, command: &Command) -> io::Result<crate::core_install::DownloadPlay> {
        let path = command.get_current_dir().ok_or_else(||invalid("Missing add-on destination"))?;
        let (_, parent) = crate::core_install_state::parent_game(&self.lease, self.owner, &self.parent)?;
        crate::core_install::DownloadPlay::capture(&self.lease, &self.account, path)?
            .protect_path(&fs::read_link(beneath(&parent))?)
    }
    fn current(&self, configured: &str) -> io::Result<()> {
        if crate::core::snapshot(&self.profile)?["settings"]["market"].as_str() != Some(configured)
        {
            return Err(invalid("The Store market changed"));
        }
        rights::lease_owner(&self.profile, &self.lease)
            .map_err(|_| invalid("The installation profile changed"))?;
        if rights::effective_market(configured).as_deref() != Some(&self.market)
            || Utc::now() >= self.expires
        {
            return Err(invalid("The add-on license or market changed"));
        }
        let account = status(&self.profile)?;
        if account["stored"] != true || account["username"].as_str() != Some(&self.account) {
            return Err(invalid("The Store account changed"));
        }
        self.check_parent()
    }
    fn check_parent(&self) -> io::Result<()> {
        let (_, parent) = crate::core_install_state::parent_game(&self.lease, self.owner, &self.parent)?;
        if let Some((play, original)) = &self.play {
            if !same_inode(original, &parent)? {
                return Err(invalid("The add-on parent changed"));
            }
            play.check_path(&fs::read_link(beneath(&parent))?)?;
        }
        Ok(())
    }
    fn check_root(&self) -> io::Result<()> {
        if fs::read_link(beneath(&self.root.dir))? != self.root.path
            || !same_inode(&self.root.dir, &crate::core::directory(&self.root.path)?)?
        {
            return Err(invalid("The game library changed"));
        }
        Ok(())
    }
    fn check_play_stage(&self, leaf: &str) -> io::Result<()> {
        if let Some((play, _)) = &self.play {
            play.check_path(&self.root.path.join(leaf))?;
            // Metadata temporaries are new regular siblings, never existing
            // directories (such as an active game in profile/Games).
            let profile = fs::read_link(beneath(&self.lease))?;
            play.check_directory_entry_write(&profile)?;
            play.check_path(&profile.join(format!("rust-install-{leaf}.json")))?;
        }
        Ok(())
    }
    pub(crate) fn check_before_spawn(
        &self,
        configured: &str,
        leaf: &str,
        receipt: &crate::core_install_state::Receipt<'_>,
        command: &mut Command,
    ) -> io::Result<()> {
        if self.play.is_none() {
            return Ok(());
        }
        // The claim already verified the live Store account under this same
        // lease. Do not start an account reader under the queue's spawn lock.
        rights::lease_owner(&self.profile, &self.lease)
            .map_err(|_| invalid("The installation profile changed"))?;
        if rights::effective_market(configured).as_deref() != Some(self.market.as_str()) || Utc::now() >= self.expires {
            return Err(invalid("The add-on license or market changed"));
        }
        self.check_parent()?;
        self.check_root()?;
        let path = self.root.path.join(leaf);
        self.check_play_stage(leaf)?;
        let stage = self.open_stage(leaf)?;
        if receipt.streaming_destination()? != path {
            return Err(invalid("The add-on stage no longer matches its receipt"));
        }
        pin_streaming_cwd(command, &path, &self.addon.product, stage)
    }
    pub(crate) fn claim(
        &self,
        configured: &str,
        leaf: &str,
    ) -> io::Result<(Command, crate::core_install_state::Receipt<'_>)> {
        self.current(configured)?;
        if leaf.is_empty()
            || leaf.len() > 64
            || !leaf.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(invalid("Invalid add-on stage"));
        }
        // Keep the public path and retained root descriptor bound until spawn.
        self.check_root()?;
        self.check_play_stage(leaf)?;
        let required = [
            self.metadata["downloadBytes"].as_u64(),
            self.metadata["installBytes"].as_u64(),
        ]
        .into_iter()
        .flatten()
        .try_fold(0u64, |a, b| a.checked_add(b))
        .ok_or_else(|| invalid("Invalid add-on size"))?;
        let stats = nix::sys::statvfs::fstatvfs(&self.root.dir).map_err(io::Error::from)?;
        let available = (stats.fragment_size() as u64)
            .checked_mul(stats.blocks_available() as u64)
            .ok_or_else(|| invalid("Library capacity unavailable"))?;
        if required > available {
            return Err(invalid("Not enough space for the selected add-on"));
        }
        if self.play.is_some() {
            self.check_root()?;
            self.check_parent()?;
            self.check_play_stage(leaf)?;
        }
        fs::DirBuilder::new()
            .mode(0o700)
            .create(beneath(&self.root.dir).join(leaf))?;
        let command = self.command(leaf)?;
        self.check_play_stage(leaf)?;
        let receipt = crate::core_install_state::Receipt::begin_content(
            &self.lease,
            self.owner,
            leaf,
            &self.parent,
            &self.metadata,
            &self.market,
            self.root.binding()?,
        )?;
        Ok((command, receipt))
    }
    pub(crate) fn recover(
        &self,
        configured: &str,
        leaf: &str,
    ) -> io::Result<(Command, crate::core_install_state::Receipt<'_>)> {
        if self.play.is_some() {
            return Err(invalid("Resuming add-on content must wait until Play finishes"));
        }
        self.current(configured)?;
        let receipt = crate::core_install_state::Receipt::recover(
            &self.lease,
            self.owner,
            leaf,
            &self.addon.product,
            &self.base,
            &self.addon.content,
            &self.market,
        )?;
        let saved = receipt.location()?;
        let a = saved.dir.metadata()?;
        let b = self.root.dir.metadata()?;
        if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
            return Err(invalid("The content library changed"));
        }
        Ok((self.command(leaf)?, receipt))
    }
    fn open_stage(&self, leaf: &str) -> io::Result<File> {
        let stage = descend(
            self.root.dir.try_clone()?,
            Path::new(leaf),
            Some(self.owner),
        )?;
        let path = self.root.path.join(leaf);
        if fs::read_link(beneath(&stage))? != path
            || !same_inode(&stage, &crate::core::directory(&path)?)?
        {
            return Err(invalid("The add-on stage changed"));
        }
        Ok(stage)
    }
    fn command(&self, leaf: &str) -> io::Result<Command> {
        self.open_stage(leaf)?;
        let path = self.root.path.join(leaf);
        let target = if self.play.is_some() { Path::new(".") } else { &path };
        let mut c = portable_command(&self.profile, &self.binary);
        c.env("PATH", "/dev/null")
            .current_dir(&path)
            .args(["streaming", &self.addon.product])
            .arg(target)
            .arg("--parallel").arg(self.parallel.to_string())
            .args([
                "--market",
                &self.market,
                "--selected-content-id",
                &self.addon.content,
                "--progress-json",
            ]);
        Ok(c)
    }
}

fn same_inode(a: &File, b: &File) -> io::Result<bool> {
    let a = a.metadata()?;
    let b = b.metadata()?;
    Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
}

pub(crate) fn pin_streaming_cwd(command: &mut Command, path: &Path, product: &str, stage: File) -> io::Result<()> {
    let relative_output = matches!(command.get_args().collect::<Vec<_>>().as_slice(),
        [store, portable, profile, _, subcommand, offer, output, ..]
        if *store == "--credential-store" && *portable == "portable" && *profile == "--profile"
            && *subcommand == "streaming" && *offer == product && *output == ".");
    if !relative_output || command.get_current_dir() != Some(path) || fs::read_link(beneath(&stage))? != path {
        return Err(invalid("The add-on command no longer matches the claimed stage"));
    }
    // The pinned CLI takes a relative output. CWD keeps the checked inode
    // alive after exec, without inheriting the directory descriptor.
    // SAFETY: the post-fork callback calls only fchdir and OS errno access.
    unsafe { command.pre_exec(move || {
        if nix::libc::fchdir(stage.as_raw_fd()) == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }) };
    Ok(())
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    #[test]
    fn parallel_streams_reaches_managed_dlc_command() {
        let slot=tempfile::Builder::new().prefix("streams-content-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=slot.path().join("service");fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let owner=fs::metadata("/proc/self").unwrap().uid();
        crate::core_settings::update(&profile,&json!({"parallelDownloads":1})).unwrap();
        let lease=profile_directory(&profile,owner).unwrap();
        let parallel=crate::core_settings::capture_parallel_downloads(&lease,owner).unwrap();
        let path=slot.path().join("games");fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        fs::DirBuilder::new().mode(0o700).create(path.join("stage")).unwrap();
        let root=Location{id:"inert".into(),dir:File::open(&path).unwrap(),path,marker:None};
        let plan=Prepared { profile, owner, lease, parallel, root, binary:File::open("/dev/null").unwrap(),
            parent:"inert".into(),base:"AAA000000001".into(),market:"US".into(),account:"inert".into(),title:"Inert DLC".into(),
            addon:Addon {product:"AAA000000002".into(),content:"12345678-1234-abcd-9876-123456789abc".into()},
            metadata:Value::Null,expires:Utc::now(),play:None };
        let command=plan.command("stage").unwrap();
        let args=command.get_args().map(|arg|arg.to_str().unwrap()).collect::<Vec<_>>();
        assert!(args.windows(2).any(|args|args==["--parallel","1"]));
    }

    #[test]
    fn borrowed_managed_dlc_checks_exact_sibling_and_requires_relative_output() {
        use crate::core_install::PlayPaths;
        let slot = tempfile::tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = slot.path().join("service");
        let library = profile.join("Games");
        let active = library.join("active-game");
        let parent = library.join("add-on-parent");
        let stage = library.join("new-stage");
        for path in [&active, &parent, &stage] {
            fs::DirBuilder::new().mode(0o700).recursive(true).create(path).unwrap();
        }
        let owner = fs::metadata("/proc/self").unwrap().uid();
        let lease = profile_directory(&profile, owner).unwrap();
        lease.try_lock().unwrap();
        let transfer = PlayTransfer {
            lease: lease.try_clone().unwrap(),
            account: "inert".into(),
            protected: PlayPaths::capture(vec![active]).unwrap(),
        };
        let root = Location { id: "default".into(), dir: File::open(&library).unwrap(), path: library, marker: None };
        let plan = Prepared {
            profile, owner, lease, parallel: 1, root, binary: File::open("/dev/null").unwrap(),
            parent: "inert".into(), base: "AAA000000001".into(), market: "US".into(),
            account: "inert".into(), title: "Inert DLC".into(),
            addon: Addon { product: "AAA000000002".into(), content: "12345678-1234-abcd-9876-123456789abc".into() },
            metadata: Value::Null, expires: Utc::now(), play: Some((transfer, File::open(parent).unwrap())),
        };
        assert!(plan.check_play_stage("active-game").is_err());
        assert!(plan.check_play_stage("new-stage").is_ok());
        let mut command = plan.command("new-stage").unwrap();
        assert!(pin_streaming_cwd(&mut command, &stage, &plan.addon.product, plan.open_stage("new-stage").unwrap()).is_ok());
        let mut foreign_output = portable_command(&plan.profile, &plan.binary);
        foreign_output.current_dir(&stage).args(["streaming", &plan.addon.product]).arg(&stage);
        assert!(pin_streaming_cwd(&mut foreign_output, &stage, &plan.addon.product, plan.open_stage("new-stage").unwrap()).is_err());
    }
}
