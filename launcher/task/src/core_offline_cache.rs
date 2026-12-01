//! Profile-owned generation for the SDK license cache and Proton identity key.
//! Retiring a generation is atomic and never traverses or mutates game prefixes.
use crate::core::{beneath, descend, invalid};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const ROOT: &str = "offline-v1";
const RECORD: &str = "active.json";
const LIMIT: u64 = 1024;

fn key(domain: &[u8], account: &str, generation: &str) -> io::Result<String> {
    let account = account.trim();
    if account.is_empty() || account.len() > 128 || account.chars().any(char::is_control) {
        return Err(invalid("Missing offline account identity"));
    }
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update(b"\0");
    hash.update(generation.as_bytes());
    hash.update(b"\0");
    // Same account normalization as the Electron identity key.
    hash.update(account.to_lowercase().as_bytes());
    Ok(format!("{:x}", hash.finalize()))
}
fn owner_key(account: &str) -> io::Result<String> {
    key(b"nexus-native-offline-store-v1", account, "")
}
fn hex(text: &str, n: usize) -> bool {
    text.len() == n
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn generation() -> io::Result<String> {
    let mut random = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    Ok(random.iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Debug)]
struct Active {
    owner: String,
    generation: String,
}
fn read(root: &File, uid: u32) -> io::Result<Option<Active>> {
    let f = match OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(beneath(root).join(RECORD))
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let m = f.metadata()?;
    let bad = || invalid("The offline cache record is not an owned private record");
    if !m.is_file() || m.uid() != uid || m.nlink() != 1 || m.mode() & 0o077 != 0 || m.len() > LIMIT
    {
        return Err(bad());
    }
    let mut bytes = Vec::new();
    f.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(bad());
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| bad())?;
    if value["schema"] != 1 || value.as_object().is_none_or(|m| m.len() != 2) {
        return Err(bad());
    }
    match value.get("active") {
        Some(Value::Null) => Ok(None),
        Some(Value::Object(fields)) if fields.len() == 2 => {
            let owner = fields
                .get("owner")
                .and_then(Value::as_str)
                .filter(|s| hex(s, 64))
                .ok_or_else(bad)?;
            let generation = fields
                .get("generation")
                .and_then(Value::as_str)
                .filter(|s| hex(s, 32))
                .ok_or_else(bad)?;
            Ok(Some(Active {
                owner: owner.into(),
                generation: generation.into(),
            }))
        }
        _ => Err(bad()),
    }
}
fn write(root: &File, active: Option<&Active>) -> io::Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(beneath(root))?;
    tmp.write_all(&serde_json::to_vec(&json!({"schema":1,"active":active.map(|a|json!({"owner":a.owner,"generation":a.generation}))}))?)?;
    tmp.as_file().sync_all()?;
    tmp.persist(beneath(root).join(RECORD))
        .map_err(|e| e.error)?;
    root.sync_all()
}

pub(crate) struct Cache<'a> {
    profile: &'a Path,
    lease: &'a File,
    uid: u32,
}
impl<'a> Cache<'a> {
    /// The caller owns the profile lease for the entire observation or session.
    pub(crate) fn under_lease(profile: &'a Path, lease: &'a File) -> io::Result<Self> {
        let uid = crate::core_entitlements::lease_owner(profile, lease)
            .map_err(|_| invalid("The offline cache profile changed"))?;
        if lease.metadata()?.mode() & 0o077 != 0 {
            return Err(invalid(
                "The offline cache requires a private launcher profile",
            ));
        }
        Ok(Self {
            profile,
            lease,
            uid,
        })
    }
    fn root(&self) -> io::Result<Option<File>> {
        crate::core_entitlements::lease_owner(self.profile, self.lease)
            .map_err(|_| invalid("The offline cache profile changed"))?;
        match descend(self.lease.try_clone()?, Path::new(ROOT), Some(self.uid)) {
            Ok(dir) if dir.metadata()?.mode() & 0o077 == 0 => Ok(Some(dir)),
            Ok(_) => Err(invalid("The offline cache is not private")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    /// An unanswered Microsoft request must not call this. A confirmed loss of
    /// designation, or a different Store owner, invalidates any active paths.
    /// No unsigned, empty profile gets a cache from a Settings read.
    pub(crate) fn observe_designation(&self, store_account: &str, enabled: bool) -> io::Result<()> {
        let owner = owner_key(store_account)?;
        let Some(root) = self.root()? else {
            return Ok(());
        };
        if read(&root, self.uid)?.is_some_and(|active| !enabled || active.owner != owner) {
            write(&root, None)?;
        }
        Ok(())
    }
    /// The caller supplies a verified Store account, or a verified sign-out.
    pub(crate) fn observe_account(&self, store: Option<&str>) -> io::Result<()> {
        let Some(root) = self.root()? else { return Ok(()); };
        let owner = store.map(owner_key).transpose()?;
        if read(&root, self.uid)?.is_some_and(|active| Some(&active.owner) != owner.as_ref()) {
            write(&root, None)?;
        }
        Ok(())
    }

    pub(crate) fn has_generation(&self)->io::Result<bool> {
        let Some(root)=self.root()? else {return Ok(false);};
        Ok(read(&root,self.uid)?.is_some())
    }

    /// Preparation for an *online* licensed launch after Microsoft
    /// confirmed this device. Never call to recover an offline or unknown state.
    pub(crate) fn prepare_online(&self, store_account: &str) -> io::Result<Generation> {
        let owner = owner_key(store_account)?;
        if self.root()?.is_none() {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(beneath(self.lease).join(ROOT))?;
            self.lease.sync_all()?;
        }
        let root = self
            .root()?
            .ok_or_else(|| invalid("The offline cache directory changed"))?;
        if let Some(active) = read(&root, self.uid)? {
            if active.owner == owner {
                return self.resolve(&root, active);
            }
            write(&root, None)?;
        }
        let active = Active {
            owner,
            generation: generation()?,
        };
        let basename = format!("licences-{}", active.generation);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(beneath(&root).join(&basename))?;
        root.sync_all()?;
        let resolved = self.resolve(&root, active)?;
        write(&root, Some(&resolved.active))?;
        Ok(resolved)
    }
    /// Resolve only the currently admitted generation, with no fallback to any
    /// retired directory or an Electron cache. Matching is not license proof.
    pub(crate) fn attached(&self, store_account: &str) -> io::Result<Option<Generation>> {
        let owner = owner_key(store_account)?;
        let Some(root) = self.root()? else {
            return Ok(None);
        };
        read(&root, self.uid)?
            .filter(|active| active.owner == owner)
            .map(|active| self.resolve(&root, active))
            .transpose()
    }
    fn resolve(&self, root: &File, active: Active) -> io::Result<Generation> {
        let name = format!("licences-{}", active.generation);
        let pinned = descend(root.try_clone()?, Path::new(&name), Some(self.uid))?;
        let meta = pinned.metadata()?;
        if meta.mode() & 0o077 != 0 {
            return Err(invalid("The offline license folder is not private"));
        }
        let path = self.profile.join(ROOT).join(name);
        let visible = fs::symlink_metadata(&path)?;
        if path.canonicalize()? != path
            || !visible.is_dir()
            || (visible.dev(), visible.ino()) != (meta.dev(), meta.ino())
        {
            return Err(invalid("The offline license folder changed"));
        }
        Ok(Generation { path, active, identity:(meta.dev(),meta.ino()) })
    }
}

pub(crate) struct Generation {
    path: PathBuf,
    active: Active,
    identity:(u64,u64),
}
impl Generation {
    pub(crate) fn same(&self,other:&Self)->bool {
        self.active.generation==other.active.generation && self.active.owner==other.active.owner && self.path==other.path
            && self.identity==other.identity
    }
    pub(crate) fn licence_folder(&self) -> &Path {
        &self.path
    }
    /// The runtime accepts a 32-hex identity key. A Store generation rotation
    /// or a different player must never select the old cache inside a prefix.
    pub(crate) fn identity_key(&self, player: &str) -> io::Result<String> {
        Ok(key(
            b"nexus-native-offline-player-v1",
            player,
            &self.active.generation,
        )?[..32]
            .into())
    }
}

#[cfg(test)]
#[path = "core_offline_cache_tests.rs"]
mod tests;
