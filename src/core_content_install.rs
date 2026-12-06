//! One licensed add-on transfer, in a fresh sibling stage, never in the base game.
use crate::core::{beneath, descend, invalid, profile_directory};
use crate::core_account::{cli, portable_command, status};
use crate::core_entitlements::{self as rights, product_id};
use crate::core_game_libraries::Location;
use crate::core_package_plan::content_id;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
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
        let (saved, _) = crate::core_install_state::parent_game(&lease, owner, parent)?;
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
        crate::core_install_state::parent_game(&self.lease, self.owner, &self.parent)?;
        Ok(())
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
        let m = self.root.dir.metadata()?;
        let actual = fs::metadata(&self.root.path)?;
        if (m.dev(), m.ino()) != (actual.dev(), actual.ino()) {
            return Err(invalid("The game library changed"));
        }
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
        fs::DirBuilder::new()
            .mode(0o700)
            .create(beneath(&self.root.dir).join(leaf))?;
        let command = self.command(leaf)?;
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
    fn command(&self, leaf: &str) -> io::Result<Command> {
        let stage = descend(
            self.root.dir.try_clone()?,
            Path::new(leaf),
            Some(self.owner),
        )?;
        let path = self.root.path.join(leaf);
        let a = stage.metadata()?;
        let b = fs::metadata(&path)?;
        if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
            return Err(invalid("The add-on stage changed"));
        }
        let mut c = portable_command(&self.profile, &self.binary);
        c.env("PATH", "/dev/null")
            .current_dir(&path)
            .args(["streaming", &self.addon.product])
            .arg(&path)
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
            metadata:Value::Null,expires:Utc::now() };
        let command=plan.command("stage").unwrap();
        let args=command.get_args().map(|arg|arg.to_str().unwrap()).collect::<Vec<_>>();
        assert!(args.windows(2).any(|args|args==["--parallel","1"]));
    }
}
