//! Runtime validation and explicit local import. Published staging does not activate a runtime.
#[path="core_runtime_published_stage.rs"]
pub(crate) mod published;
#[path="core_runtime_retention.rs"]
mod retention;
#[path="core_runtime_rollback.rs"]
pub(crate) mod rollback;
pub(crate) use retention::{hold_runtime, current_files, managed_runtime_root, old_managed_file};
use crate::{
    core::{beneath, directory, invalid},
    core_runtime_release as release,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256, Sha512};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
pub(crate) const METHODS: &[&str] = &["runtime-family-import", "runtime-family-install", "cancel-runtime-family-import", rollback::APPLY];
const FLAGS: i32 = (nix::fcntl::OFlag::O_NOFOLLOW.bits() | nix::fcntl::OFlag::O_NONBLOCK.bits());
fn owner() -> io::Result<u32> {
    Ok(fs::metadata("/proc/self")?.uid())
}
fn stamp(m: &fs::Metadata) -> (u64, u64, u64, i64, i64, i64, i64, u32) {
    (
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
        m.mode(),
    )
}
struct Dir {
    path: PathBuf,
    fd: File,
}
impl Dir {
    fn capture(path: &Path) -> io::Result<Self> {
        if !path.is_absolute() || path.canonicalize()? != path {
            return Err(invalid("Choose an owned canonical runtime directory"));
        }
        let fd = directory(path)?;
        let m = fd.metadata()?;
        if m.uid() != owner()? || m.mode() & 0o022 != 0 {
            return Err(invalid("Runtime directory permissions are unsafe"));
        }
        Ok(Self {
            path: path.into(),
            fd,
        })
    }
    fn base(&self) -> PathBuf {
        beneath(&self.fd)
    }
    fn check(&self) -> io::Result<()> {
        let m = fs::symlink_metadata(&self.path)?;
        let pinned = self.fd.metadata()?;
        if !m.is_dir()
            || self.path.canonicalize()? != self.path
            || (m.dev(), m.ino()) != (pinned.dev(), pinned.ino())
            || m.uid() != owner()?
            || m.mode() & 0o022 != 0
        {
            return Err(invalid("Runtime directory identity changed"));
        }
        Ok(())
    }
    fn child(&self, name: &str) -> io::Result<Self> {
        self.check()?;
        let p = self.base().join(name);
        match fs::DirBuilder::new().mode(0o700).create(&p) {
            Ok(()) => self.fd.sync_all()?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        let result = Self::capture(&self.path.join(name))?;
        self.check()?;
        Ok(result)
    }
    fn read(&self, name: &str, max: u64) -> io::Result<Vec<u8>> {
        let mut f = regular(&self.base().join(name), max)?;
        let mut bytes = Vec::new();
        Read::by_ref(&mut f).take(max + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > max {
            return Err(invalid("Runtime metadata exceeds its limit"));
        }
        Ok(bytes)
    }
    fn pointer(&self) -> io::Result<Option<Vec<u8>>> {
        match self.read("current.json", 64 * 1024) {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn immutable(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        self.check()?;
        let mut temporary = tempfile::NamedTempFile::new_in(self.base())?;
        temporary.write_all(bytes)?;
        temporary.as_file().sync_all()?;
        match rename_new(temporary.path(), &self.base().join(name)) {
            Ok(()) => self.fd.sync_all(),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if self.read(name, 8 * 1024 * 1024)? != bytes {
                    return Err(invalid(
                        "An existing runtime receipt differs and was preserved",
                    ));
                }
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
}
fn regular(path: &Path, max: u64) -> io::Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(FLAGS)
        .open(path)?;
    let m = f.metadata()?;
    if !m.is_file()
        || m.uid() != owner()?
        || m.mode() & 0o022 != 0
        || m.nlink() != 1
        || m.len() > max
    {
        return Err(invalid(
            "Runtime assets must be bounded owned regular files",
        ));
    }
    Ok(f)
}
struct Stage {
    temp: Option<tempfile::TempDir>,
    dir: Dir,
}
impl Stage {
    fn new(parent: &Dir) -> io::Result<Self> {Self::with_prefix(parent,".nexus-import-")}
    fn with_prefix(parent:&Dir,prefix:&str)->io::Result<Self> {
        parent.check()?;
        let temp = tempfile::Builder::new()
            .prefix(prefix)
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(parent.base())?;
        let dir = Dir::capture(&temp.path().canonicalize()?)?;
        Ok(Self {
            temp: Some(temp),
            dir,
        })
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        if let Some(temp) = self.temp.take() {
            let same = fs::symlink_metadata(temp.path())
                .ok()
                .zip(self.dir.fd.metadata().ok())
                .is_some_and(|(a, b)| a.is_dir() && (a.dev(), a.ino()) == (b.dev(), b.ino()));
            if same {
                let _ = temp.close();
            } else {
                let _ = temp.keep();
            }
        }
    }
}
struct Work {
    cancel: Arc<AtomicBool>,
    phase: Arc<Mutex<String>>,
    deadline: Instant,
}
impl Work {
    fn check(&self) -> io::Result<()> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Runtime import cancelled before publication",
            ));
        }
        if Instant::now() > self.deadline {
            return Err(invalid("Runtime import exceeded its time limit"));
        }
        Ok(())
    }
    fn phase(&self, s: &str) {
        if let Ok(mut p) = self.phase.lock() {
            *p = s.into();
        }
    }
}
fn copy_asset(
    source: &Dir,
    snapshot: &Dir,
    name: &str,
    size: u64,
    hash: &str,
    work: &Work,
) -> io::Result<()> {
    work.check()?;
    let mut input = regular(&source.base().join(name), size)?;
    let before = input.metadata()?;
    if before.len() != size {
        return Err(invalid("Local runtime asset size differs from candidate"));
    }
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(FLAGS)
        .open(snapshot.base().join(name))?;
    let mut digest = Sha256::new();
    let mut copied = 0u64;
    let mut buffer = [0u8; 256 * 1024];
    loop {
        work.check()?;
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        copied += n as u64;
        if copied > size {
            return Err(invalid("Local runtime asset grew during snapshot"));
        }
        output.write_all(&buffer[..n])?;
        digest.update(&buffer[..n]);
    }
    if copied != size
        || format!("{:x}", digest.finalize()) != hash
        || stamp(&before) != stamp(&input.metadata()?)
    {
        return Err(invalid(
            "Copied runtime inventory changed or failed SHA-256 verification",
        ));
    }
    output.sync_all()?;
    Ok(())
}
fn sha512(path: &Path, work: &Work) -> io::Result<String> {
    let mut f = regular(path, 32 * 1024 * 1024 * 1024)?;
    let mut h = Sha512::new();
    let mut b = [0u8; 256 * 1024];
    loop {
        work.check()?;
        let n = f.read(&mut b)?;
        if n == 0 {
            break;
        }
        h.update(&b[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}
fn payload_identity(root: &Path, work: &Work) -> io::Result<String> {
    fn walk(
        root: &Path,
        path: &Path,
        h: &mut Sha256,
        count: &mut usize,
        total: &mut u64,
        depth: usize,
        work: &Work,
    ) -> io::Result<()> {
        work.check()?;
        *count += 1;
        if *count > 200000 || depth > 64 {
            return Err(invalid("Runtime payload inventory exceeds limits"));
        }
        let before = fs::symlink_metadata(path)?;
        if before.uid() != owner()? {
            return Err(invalid("Runtime payload owner differs"));
        }
        let rel = path
            .strip_prefix(root)
            .map_err(|_| invalid("Runtime payload escaped its root"))?
            .to_str()
            .ok_or_else(|| invalid("Runtime paths must be UTF-8"))?;
        let record = if before.is_symlink() {
            json!([
                rel,
                "link",
                fs::read_link(path)?
                    .to_str()
                    .ok_or_else(|| invalid("Runtime link must be UTF-8"))?
            ])
        } else if before.is_dir() {
            h.update(serde_json::to_vec(&json!([
                rel,
                "directory",
                before.mode() & 0o7777
            ]))?);
            let mut rows = fs::read_dir(path)?.collect::<Result<Vec<_>, _>>()?;
            rows.sort_by_key(|e| e.file_name());
            for row in rows {
                walk(root, &row.path(), h, count, total, depth + 1, work)?;
            }
            Value::Null
        } else if before.is_file() {
            *total += before.len();
            if *total > 32 * 1024 * 1024 * 1024 {
                return Err(invalid("Runtime payload exceeds its byte limit"));
            }
            let mut f = regular(path, 8 * 1024 * 1024 * 1024)?;
            let mut d = Sha256::new();
            let mut buffer = [0u8; 256 * 1024];
            loop {
                work.check()?;
                let n = f.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                d.update(&buffer[..n]);
            }
            json!([
                rel,
                "file",
                before.mode() & 0o7777,
                before.len(),
                format!("{:x}", d.finalize())
            ])
        } else {
            return Err(invalid("Unsupported runtime payload entry"));
        };
        if !record.is_null() {
            h.update(serde_json::to_vec(&record)?);
        }
        if stamp(&before) != stamp(&fs::symlink_metadata(path)?) {
            return Err(invalid(
                "Runtime payload changed while comparing existing build",
            ));
        }
        Ok(())
    }
    let mut h = Sha256::new();
    walk(root, root, &mut h, &mut 0, &mut 0, 0, work)?;
    Ok(format!("{:x}", h.finalize()))
}
pub(crate) fn rename_new(source: &Path, target: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let source = CString::new(source.as_os_str().as_bytes())
        .map_err(|_| invalid("Invalid staged runtime path"))?;
    let target = CString::new(target.as_os_str().as_bytes())
        .map_err(|_| invalid("Invalid runtime destination"))?;
    let result = unsafe {
        nix::libc::renameat2(
            nix::libc::AT_FDCWD,
            source.as_ptr(),
            nix::libc::AT_FDCWD,
            target.as_ptr(),
            nix::libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
// Preserve the original manager's JSON.stringify field order and newline.
// This is an on-disk compatibility format, not a global serde map-order change.
fn receipt_bytes(value: &Value, proof: bool) -> io::Result<Vec<u8>> {
    fn fields(value: &Value, keys: &[&str]) -> io::Result<Vec<u8>> {
        let mut bytes = vec![b'{'];
        let mut first = true;
        for key in keys {
            let Some(value) = value.get(*key) else {
                continue;
            };
            if !first {
                bytes.push(b',');
            }
            first = false;
            bytes.extend(serde_json::to_vec(key)?);
            bytes.push(b':');
            if *key == "files" {
                bytes.push(b'[');
                for (i, file) in value.as_array().unwrap().iter().enumerate() {
                    if i > 0 {
                        bytes.push(b',');
                    }
                    bytes.extend(fields(file, &["name", "size", "sha256"])?);
                }
                bytes.push(b']');
            } else {
                bytes.extend(serde_json::to_vec(value)?);
            }
        }
        bytes.push(b'}');
        Ok(bytes)
    }
    let mut keys = vec![
        "schema",
        "family",
        "sourceRepository",
        "buildId",
        "manifestSha256",
        "sourceCommit",
    ];
    if proof {
        keys.extend([
            "tag",
            "prerelease",
            "candidateSha256",
            "files",
            "local",
            "diagnosticOnly",
            "promotable",
            "localBuildId",
        ]);
    }
    let mut bytes = fields(value, &keys)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn local_descriptor(
    family: &str,
    raw: &[u8],
) -> io::Result<(release::Release, release::Published, Value)> {
    let candidate: Value =
        serde_json::from_slice(raw).map_err(|_| invalid("Invalid local candidate.json"))?;
    let records = candidate["files"]
        .as_array()
        .filter(|a| a.len() == 4)
        .ok_or_else(|| invalid("Local candidate must name exactly four assets"))?;
    let prefix = if family == "nexus" {
        "nexus-runtime-"
    } else {
        "nexus-runtime-cachyos-"
    };
    let pattern = regex::Regex::new(&format!(
        r"^{}[0-9][A-Za-z0-9._-]*-g([a-f0-9]{{8,40}})-x86_64\.tar\.xz$",
        regex::escape(prefix)
    ))
    .unwrap();
    let binaries: Vec<_> = records
        .iter()
        .filter_map(|r| r["name"].as_str())
        .filter(|n| pattern.is_match(n))
        .collect();
    if binaries.len() != 1 {
        return Err(invalid(
            "Local candidate must bind one exact x64 family archive",
        ));
    }
    let hint = pattern.captures(binaries[0]).unwrap()[1].to_owned();
    let tag = format!(
        "{}local-g{hint}",
        if family == "nexus" {
            "runtime-"
        } else {
            "runtime-cachyos-"
        }
    );
    let repository = release::repository(family)?;
    let mut assets = vec![
        json!({"name":"candidate.json","size":raw.len(),"browser_download_url":format!("https://github.com/{repository}/releases/download/{tag}/candidate.json")}),
    ];
    for record in records {
        let name = record["name"]
            .as_str()
            .ok_or_else(|| invalid("Invalid local asset name"))?;
        assets.push(json!({"name":name,"size":record["size"],"browser_download_url":format!("https://github.com/{repository}/releases/download/{tag}/{name}")}));
    }
    let value = json!({"draft":false,"prerelease":false,"tag_name":tag,"target_commitish":candidate["commit"],"published_at":chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).to_rfc3339_opts(chrono::SecondsFormat::Secs,true),"assets":assets});
    let selected = release::parse_release(family, false, &value)?;
    let parsed = release::parse_local_candidate(raw, &selected)?;
    Ok((selected, parsed, candidate))
}
fn checksum_for_archive(bytes:&[u8],archive:&str)->io::Result<String> {
    let text=std::str::from_utf8(bytes).map_err(|_|invalid("Runtime SHA-512 checksum must be UTF-8"))?;
    let re=regex::Regex::new(r"\A([a-f0-9]{128})[ \t]+\*?([^\r\n]+)\r?\n?\z").unwrap();
    let fields=re.captures(text).ok_or_else(||invalid("Invalid runtime SHA-512 checksum record"))?;
    if &fields[2]!=archive {return Err(invalid("Runtime checksum does not name the selected archive"));}
    Ok(fields[1].to_owned())
}

fn check_space(root:&Dir,required:u64,binary:u64)->io::Result<()> {
    let free=nix::sys::statvfs::statvfs(&root.path).map_err(io::Error::other)?;
    let available=free.blocks_available().saturating_mul(free.fragment_size());
    if available<required.saturating_add((binary.saturating_mul(12)).min(32*1024*1024*1024)).saturating_add(64*1024*1024) {
        return Err(invalid("Not enough space for an isolated runtime snapshot and extraction"));
    }
    Ok(())
}

fn verified_payload(stage:&Stage,snapshot:&Dir,selected:&release::Release,target:&release::Published,candidate:&Value,
                    work:&Work)->io::Result<(crate::core_runtime::Resolved,Value)> {
    work.phase("Materializing and verifying runtime payload");
    let extraction = stage.dir.child("payload")?;
    let binary = &selected.files[0];
    let top = binary
        .name
        .strip_suffix("-x86_64.tar.xz")
        .ok_or_else(|| invalid("Invalid runtime archive root"))?;
    let archive = regular(&snapshot.base().join(&binary.name), 8 * 1024 * 1024 * 1024)?;
    let payload = crate::core_runtime_archive::materialize(
        &archive,
        &extraction.fd,
        top,
        32 * 1024 * 1024 * 1024,
        &work.cancel,
    )?;
    let payload_dir = Dir::capture(&payload)?;
    let manifest_raw = payload_dir.read("nexus-family.json", 8 * 1024 * 1024)?;
    let manifest: Value = serde_json::from_slice(&manifest_raw)?;
    let build = manifest["buildId"]
        .as_str()
        .filter(|s| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
        .ok_or_else(|| invalid("Invalid runtime build identity"))?
        .to_owned();
    let manifest_hash = format!("{:x}", Sha256::digest(&manifest_raw));
    let canonical = json!({"schema":1,"family":selected.family,"sourceRepository":selected.repository,"buildId":build,"manifestSha256":manifest_hash,"sourceCommit":target.commit});
    let shadow = stage.dir.child("verify")?;
    let shadow_family = shadow.child("variants")?.child(&selected.family)?;
    let shadow_releases = shadow_family.child("releases")?;
    fs::rename(&payload, shadow_releases.base().join(&build))?;
    shadow_family.immutable("current.json", &serde_json::to_vec(&canonical)?)?;
    let checked = crate::core_runtime::managed(&shadow.path, &selected.family)?;
    let metadata: Value = serde_json::from_slice(
        &Dir::capture(&checked.root)?.read("XODUS_NEXUS_PATCH.json", 2 * 1024 * 1024)?,
    )?;
    if metadata["sourceGraph"] != candidate["sourceGraph"]
        || metadata["requiresBackendVersion"] != candidate["requiresBackendVersion"]
        || metadata["requiresLauncherVersion"] != candidate["requiresLauncherVersion"]
    {
        return Err(invalid(
            "Runtime payload differs from candidate source graph or requirements",
        ));
    }
    work.check()?;
    Ok((checked,canonical))
}

fn install(
    profile: &Path,
    root: &Dir,
    family: &Dir,
    id: &str,
    source: &Dir,
    work: &Work,
    committed: &mut bool,
    build_out: &mut Option<String>,
    durability: &mut &'static str,
) -> io::Result<()> {
    work.check()?;
    if std::env::consts::ARCH != "x86_64" {
        return Err(invalid("Native runtime import currently supports x64 only"));
    }
    work.phase("Verifying local runtime candidate and SDK compatibility");
    let sdk = crate::core_account::sdk_version(owner()?)?;
    let raw = source.read("candidate.json", release::METADATA_LIMIT)?;
    let (selected, target, candidate) = local_descriptor(id, &raw)?;
    if !release::version_satisfies(env!("CARGO_PKG_VERSION"), &target.required_launcher)?
        || !release::version_satisfies(&sdk, &target.required_backend)?
    {
        return Err(invalid(
            "Update the compatible native launcher/SDK before importing this runtime",
        ));
    }
    let old = family.pointer()?;
    let stage = Stage::new(family)?;
    let snapshot = stage.dir.child("snapshot")?;
    snapshot.immutable("candidate.json", &raw)?;
    let required=selected.files.iter().map(|asset|asset.size).sum::<u64>();
    check_space(root,required,selected.files[0].size)?;
    work.phase("Copying and verifying complete local runtime inventory");
    for record in candidate["files"].as_array().unwrap() {
        let name = record["name"].as_str().unwrap();
        copy_asset(
            source,
            &snapshot,
            name,
            record["size"].as_u64().unwrap(),
            record["sha256"].as_str().unwrap(),
            work,
        )?;
    }
    for pair in [
        (&selected.files[0], &selected.files[1]),
        (&selected.files[2], &selected.files[3]),
    ] {
        let bytes = snapshot.read(&pair.1.name, 64 * 1024)?;
        if checksum_for_archive(&bytes,&pair.0.name)?!=sha512(&snapshot.base().join(&pair.0.name),work)? {
            return Err(invalid("Copied runtime archive failed SHA-512 verification"));
        }
    }
    let (checked,canonical)=verified_payload(&stage,&snapshot,&selected,&target,&candidate,work)?;
    let mut state=Publication::default();
    let followers=retention::validate_followers(root,family,&checked.root,profile,&work.cancel)?;
    let result=publish_verified(root,family,PublishInput{checked:&checked,canonical,selected:&selected,target:&target,candidate:&candidate,old:old.as_deref(),local:true,followers:&followers},work,&mut state,||{
        if crate::core_runtime::configured_root(&crate::core::snapshot(profile)?)? != root.path
            || crate::core_account::sdk_version(owner()?)? != sdk {
            return Err(invalid("Runtime folder or SDK context changed before publication"));
        }
        Ok(())
    });
    *committed=state.committed;*build_out=state.build;*durability=state.durability;
    if result.is_ok() {work.phase("Runtime imported");}
    result.map(drop)
}

struct Publication {committed:bool,build:Option<String>,durability:&'static str,old_runtime_cleanup:Option<&'static str>}
impl Default for Publication {
    fn default()->Self {Self{committed:false,build:None,durability:"not-committed",old_runtime_cleanup:None}}
}

struct PublishInput<'a> {
    checked:&'a crate::core_runtime::Resolved,
    canonical:Value,
    selected:&'a release::Release,
    target:&'a release::Published,
    candidate:&'a Value,
    old:Option<&'a [u8]>,
    local:bool,
    followers:&'a retention::Followers,
}

fn publish_verified(root:&Dir,family:&Dir,input:PublishInput<'_>,work:&Work,state:&mut Publication,
                     check_context:impl Fn()->io::Result<()>)->io::Result<Vec<u8>> {
    let PublishInput{checked,canonical,selected,target,candidate,old,local,followers}=input;
    let build=checked.build_id.as_deref().ok_or_else(||invalid("Missing verified runtime build identity"))?;
    state.build=Some(build.into());
    let still_current=||->io::Result<()> {
        work.check()?;root.check()?;family.check()?;
        if family.pointer()?.as_deref()!=old {return Err(invalid("Runtime selection changed before atomic publication"));}
        Ok(())
    };
    check_context()?;still_current()?;
    work.phase("Retaining verified runtime release");
    let releases=family.child("releases")?;
    let receipts=family.child("receipts")?;
    let provenance=family.child("provenance")?;
    let destination=releases.path.join(build);
    match fs::symlink_metadata(&destination) {
        Ok(m)=>{
            if !m.is_dir() || payload_identity(&checked.root,work)?!=payload_identity(&destination,work)? {
                return Err(invalid("An existing build differs and was preserved without overwrite"));
            }
        }
        Err(e) if e.kind()==io::ErrorKind::NotFound=>{
            rename_new(&checked.root,&releases.base().join(build))?;
            releases.fd.sync_all()?;
        }
        Err(e)=>return Err(e),
    }
    work.phase("Verifying retained runtime before activation");
    releases.check()?;
    crate::core_runtime::verify_managed_build(&root.path,&selected.family,&canonical,true)?;
    work.check()?;
    receipts.immutable(&format!("{build}.json"),&receipt_bytes(&canonical,false)?)?;
    let mut proof=canonical.clone();
    proof["tag"]=json!(target.tag);proof["prerelease"]=json!(selected.prerelease);
    proof["candidateSha256"]=json!(target.candidate_sha256);proof["files"]=candidate["files"].clone();
    let mut pointer=canonical;
    pointer["releaseTag"]=json!(target.tag);pointer["prerelease"]=json!(selected.prerelease);
    pointer["candidateSha256"]=json!(target.candidate_sha256);
    if local {
        for (key,value) in [("local",true),("diagnosticOnly",true),("promotable",false)] {
            proof[key]=value.into();pointer[key]=value.into();
        }
        if let Some(v)=candidate.get("localBuildId") {proof["localBuildId"]=v.clone();}
    }
    provenance.immutable(&format!("{build}.{}.json",target.candidate_sha256),&receipt_bytes(&proof,true)?)?;
    if let Some(bytes)=old {
        family.child("preserved")?.immutable(&format!("{}.json",format!("{:x}",Sha256::digest(bytes))),bytes)?;
    }
    work.phase("Publishing verified family selection");
    let mut temporary=tempfile::NamedTempFile::new_in(family.base())?;
    let raw_pointer=serde_json::to_vec(&pointer)?;
    temporary.write_all(&raw_pointer)?;temporary.as_file().sync_all()?;
    check_context()?;still_current()?;
    followers.preserve(family)?;
    let current=family.base().join("current.json");
    if old.is_none() {rename_new(temporary.path(),&current)?;}
    else {temporary.persist(&current).map_err(|e|e.error)?;}
    state.committed=true;state.durability="unconfirmed";
    family.fd.sync_all()?;
    state.durability="confirmed";
    if let Some(previous)=old.filter(|bytes|serde_json::from_slice::<Value>(bytes).is_ok_and(|old|old["buildId"]!=pointer["buildId"])) {
        rollback::record(family,&raw_pointer,previous)?;
    }
    if crate::core_runtime::update_pointer(&root.path,&selected.family)?.0!=raw_pointer {
        return Err(invalid("Published runtime needs verification; selection was not silently rolled back"));
    }
    Ok(raw_pointer)
}

fn lock_runtime_root(root:&Dir)->io::Result<File> {runtime_lock(root,false)}
fn runtime_lock(root:&Dir,shared:bool)->io::Result<File> {
    root.check()?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(FLAGS)
        .open(root.base().join(".nexus-runtime.lock"))?;
    let m = lock.metadata()?;
    if !m.is_file() || m.uid() != owner()? || m.nlink() != 1 || m.mode() & 0o077 != 0 {
        return Err(invalid("Unsafe runtime mutation lock"));
    }
    (if shared {lock.try_lock_shared()} else {lock.try_lock()})
        .map_err(|_| invalid("The shared runtime folder is being used by another session"))?;
    root.check()?;
    Ok(lock)
}

struct Job {
    request: String,
    family: String,
    cancel: Arc<AtomicBool>,
    phase: Arc<Mutex<String>>,
    worker: Option<JoinHandle<Value>>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
#[derive(Default)]
pub(crate) struct Service {
    job: Option<Job>,
}
impl Service {
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }
    pub fn cancel_owned(&self) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Release);
        }
    }
    pub fn cancel(&self, request: &str) -> io::Result<Value> {
        let job = self
            .job
            .as_ref()
            .filter(|j| j.request == request)
            .ok_or_else(|| invalid("Choose the exact active runtime import request"))?;
        job.cancel.store(true, Ordering::Release);
        Ok(json!({"cancelled":true,"publicationCannotBeUndone":true}))
    }
    pub fn view(&self) -> Value {
        match &self.job {
            Some(j) => {
                json!({"running":true,"requestId":j.request,"family":j.family,"phase":j.phase.lock().map(|p|p.clone()).unwrap_or_default(),"stopping":j.cancel.load(Ordering::Acquire)})
            }
            None => json!({"running":false}),
        }
    }
    pub fn start(&mut self, profile: &Path, request: &str, args: &[Value]) -> io::Result<()> {
        if self.busy() {
            return Err(invalid("A runtime import is already running"));
        }
        if !(3..=4).contains(&args.len()) {
            return Err(invalid(
                "Choose a runtime family, local build directory and explicit policy",
            ));
        }
        let id = args[0]
            .as_str()
            .ok_or_else(|| invalid("Invalid runtime family"))?;
        release::repository(id)?;
        let options = args[2]
            .as_object()
            .filter(|o| {
                o.len() == 2 && o.contains_key("allowCachyos") && o.contains_key("allowPrerelease")
            })
            .ok_or_else(|| invalid("Explicit runtime import policy is required"))?;
        let cachyos = options["allowCachyos"]
            .as_bool()
            .ok_or_else(|| invalid("Invalid CachyOS policy"))?;
        options["allowPrerelease"]
            .as_bool()
            .ok_or_else(|| invalid("Invalid prerelease policy"))?;
        if id == "nexus-cachyos" && !cachyos {
            return Err(invalid("CachyOS import requires an explicit opt-in"));
        }
        let root_path = crate::core_runtime::configured_root(&crate::core::snapshot(profile)?)?;
        if args.len() == 4 && args[3].as_str() != root_path.to_str() {
            return Err(invalid(
                "Runtime folder changed while choosing import files",
            ));
        }
        let root = Dir::capture(&root_path)?;
        let source = Dir::capture(Path::new(
            args[1]
                .as_str()
                .filter(|s| s.len() <= 4096 && !s.chars().any(char::is_control))
                .ok_or_else(|| invalid("Choose an absolute local build directory"))?,
        ))?;
        let lease = crate::core::profile_directory(profile, owner()?)?;
        lease
            .try_lock()
            .map_err(|_| invalid("The launcher profile is busy"))?;
        let lock=lock_runtime_root(&root)?;
        let family = root.child("variants")?.child(id)?;
        let profile = profile.to_owned();
        let id = id.to_owned();
        let cancel = Arc::new(AtomicBool::new(false));
        let phase = Arc::new(Mutex::new("Preparing runtime import".into()));
        let work = Work {
            cancel: cancel.clone(),
            phase: phase.clone(),
            deadline: Instant::now() + Duration::from_secs(1800),
        };
        let family_id = id.clone();
        let worker=std::thread::Builder::new().name("nexus-runtime-import".into()).spawn(move||{let (_lease,_lock)=(lease,lock);let mut committed=false;let mut build=None;let mut durability="not-committed";let result=install(&profile,&root,&family,&family_id,&source,&work,&mut committed,&mut build,&mut durability);json!({"family":family_id,"success":result.is_ok(),"committed":committed,"buildId":build,"durability":durability,"error":result.err().map(|e|e.to_string())})})?;
        self.job = Some(Job {
            request: request.into(),
            family: id,
            cancel,
            phase,
            worker: Some(worker),
        });
        Ok(())
    }
    pub(crate) fn start_published(&mut self,profile:&Path,request:&str,approval:crate::core_components::ApprovedRelease)->io::Result<()> {
        if self.busy() {return Err(invalid("A runtime operation is already running"));}
        let profile=profile.to_owned();let id=approval.family().to_owned();let family=id.clone();
        let cancel=Arc::new(AtomicBool::new(false));let phase=Arc::new(Mutex::new("Preparing published runtime".into()));
        let work=Work{cancel:cancel.clone(),phase:phase.clone(),deadline:Instant::now()+Duration::from_secs(1800)};
        let worker=std::thread::Builder::new().name("nexus-runtime-install".into()).spawn(move||{
            let mut state=Publication::default();
            let result=published::install(&profile,&approval,&work,&mut state);
            json!({"family":family,"success":result.is_ok(),"committed":state.committed,"buildId":state.build,"durability":state.durability,"oldRuntimeCleanup":state.old_runtime_cleanup,"error":result.err().map(|e|e.to_string())})
        })?;
        self.job=Some(Job{request:request.into(),family:id,cancel,phase,worker:Some(worker)});
        Ok(())
    }
    pub fn poll(&mut self) -> Option<(String, Value)> {
        if !self
            .job
            .as_ref()
            .and_then(|j| j.worker.as_ref())
            .is_some_and(|w| w.is_finished())
        {
            return None;
        }
        let mut job = self.job.take().unwrap();
        let result=job.worker.take().unwrap().join().unwrap_or_else(|_|json!({"family":job.family,"success":false,"committed":Value::Null,"durability":"unknown","error":"Runtime import worker failed; publication status must be checked before retry"}));
        Some((job.request.clone(), result))
    }
}
pub(crate) fn apply_component_runtime(profile:&Path,approval:&crate::core_components::ApprovedRelease,cancel:Arc<AtomicBool>)
    ->(io::Result<()>,bool,bool,Option<String>,Option<&'static str>) {
    let work=Work{cancel,phase:Arc::new(Mutex::new(String::new())),deadline:Instant::now()+Duration::from_secs(1800)};
    let mut state=Publication::default();
    let result=published::install(profile,approval,&work,&mut state);
    (result,state.committed,state.durability=="confirmed",state.build,state.old_runtime_cleanup)
}

pub(crate) fn reconcile_component_runtime(profile:&Path,approval:&crate::core_components::ApprovedRelease,build:&str,cancel:&AtomicBool)->io::Result<()> {
    published::reconcile(profile,approval,build,cancel)
}

#[cfg(test)]
#[path = "core_runtime_import_tests.rs"]
mod tests;
