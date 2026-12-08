//! Read existing shared family installations, never install or activate one.
//! Per-game family selection is distinct from the captured prefix identity.
use crate::core::invalid;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
const MAX_JSON: u64 = 8 * 1024 * 1024;
fn bad() -> io::Error {
    invalid("The installed runtime could not be verified")
}
fn hex(value: &str, n: usize) -> bool {
    value.len() == n
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn repo(family: &str) -> io::Result<&'static str> {
    match family {
        "nexus" => Ok("domsvoboda/nexus-runtime"),
        "nexus-cachyos" => Ok("domsvoboda/nexus-runtime-cachyos"),
        _ => Err(bad()),
    }
}
fn relative(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\\')
        && !Path::new(path).is_absolute()
        && path
            .split('/')
            .all(|p| !p.is_empty() && !matches!(p, "." | ".."))
}
fn bytes(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
        .open(path)?;
    let info = file.metadata()?;
    if !info.is_file()
        || info.uid() != fs::metadata("/proc/self")?.uid()
        || info.mode() & 0o022 != 0
        || info.len() > limit
    {
        return Err(bad());
    }
    let mut raw = Vec::new();
    file.by_ref().take(limit + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > limit {
        return Err(bad());
    }
    Ok(raw)
}
fn object(path: &Path, limit: u64) -> io::Result<(Vec<u8>, Value)> {
    let raw = bytes(path, limit)?;
    let value = serde_json::from_slice(&raw).map_err(|_| bad())?;
    Ok((raw, value))
}
fn digest(path: &Path, deadline: Instant) -> io::Result<String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
        .open(path)?;
    let before = file.metadata()?;
    if !before.is_file()
        || before.uid() != fs::metadata("/proc/self")?.uid()
        || before.mode() & 0o022 != 0
    {
        return Err(bad());
    }
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 256 * 1024];
    let mut count = 0u64;
    loop {
        if Instant::now() > deadline {
            return Err(invalid(
                "Runtime verification timed out. No runtime or prefix was changed",
            ));
        }
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        count += n as u64;
        if count > 4 * 1024 * 1024 * 1024 {
            return Err(bad());
        }
        hash.update(&buffer[..n]);
    }
    let after = fs::symlink_metadata(path)?;
    if !after.is_file()
        || before.len() != count
        || (
            before.dev(),
            before.ino(),
            before.size(),
            before.mtime(),
            before.mtime_nsec(),
            before.ctime(),
            before.ctime_nsec(),
        ) != (
            after.dev(),
            after.ino(),
            after.size(),
            after.mtime(),
            after.mtime_nsec(),
            after.ctime(),
            after.ctime_nsec(),
        )
    {
        return Err(bad());
    }
    Ok(format!("{:x}", hash.finalize()))
}
fn real_directory(path: &Path) -> io::Result<PathBuf> {
    let info = fs::symlink_metadata(path)?;
    if !info.is_dir() || info.uid() != fs::metadata("/proc/self")?.uid() || info.mode() & 0o022 != 0
    {
        return Err(bad());
    }
    Ok(path.canonicalize()?)
}
fn launch_file(path: &Path) -> io::Result<()> {
    let info = fs::symlink_metadata(path)?;
    if !info.is_file()
        || info.mode() & 0o111 == 0
        || info.uid() != fs::metadata("/proc/self")?.uid()
        || info.mode() & 0o022 != 0
    {
        return Err(bad());
    }
    Ok(())
}
fn within(root: &Path, path: &Path) -> bool {
    path != root && path.starts_with(root)
}
#[derive(Clone)]
pub(crate) struct Resolved {
    pub family: String,
    pub root: PathBuf,
    pub wine: PathBuf,
    pub source_commit: String,
    pub build_id: Option<String>,
    pub manifest_sha256: String,
    pub prefix_schema: Option<u64>,
    pub legacy: bool,
}
impl Resolved {
    pub fn value(&self) -> Value {
        json!({"id":self.family,"label":if self.family=="nexus"{"Standard"}else{"CachyOS"},"root":self.root,"winePath":self.wine,"sourceCommit":self.source_commit,"buildId":self.build_id,"manifestSha256":if self.legacy{None}else{Some(&self.manifest_sha256)},"legacyIdentity":if self.legacy{Some(&self.manifest_sha256)}else{None},"prefixSchema":self.prefix_schema,"legacy":self.legacy,"arch":"x64"})
    }
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CloudContract { Legacy, NotDeclared, MissingBridge, Verified }

const XGAME_DLLS: [&str; 2] = [
    "files/lib/wine/x86_64-windows/xgameruntime.dll",
    "files/lib/wine/i386-windows/xgameruntime.dll",
];
const CLOUD_SAVE_LOADERS: [&str; 2] = [
    "files/lib/wine/x86_64-unix/ntdll.so",
    "files/lib/wine/i386-unix/ntdll.so",
];

/// Recheck the optional contract against the captured managed manifest,
/// never against a freshly selected pointer or an unverified capability flag.
impl Resolved {
    pub(crate) fn supports_game_invites(&self) -> bool {self.supports_xgame_runtime_feature("xgame-invitations-v1")}
    pub(crate) fn supports_offline_identity(&self) -> bool {self.supports_xgame_runtime_feature("xuser-offline-identity-v2")}
    /// Validate both save SDKs and the Wine loaders that prohibit fallback to
    /// a different SDK when a game opts out of cloud saves.
    pub(crate) fn supports_cloud_save_disable(&self) -> bool {
        self.supports_xgame_runtime_feature_with("cloud-save-disable-v1", &CLOUD_SAVE_LOADERS)
    }

    pub(crate) fn captured_manifest(&self) -> io::Result<Value> {
        let (raw, manifest) = object(&self.root.join("nexus-family.json"), MAX_JSON)?;
        if format!("{:x}", Sha256::digest(raw)) != self.manifest_sha256 {
            return Err(bad());
        }
        Ok(manifest)
    }

    fn xgame_contract_metadata(&self)->io::Result<(Value,Value)> {
        let manifest = self.captured_manifest()?;
        let patch="XODUS_NEXUS_PATCH.json";
        let (raw,metadata)=object(&self.root.join(patch),2*1024*1024)?;
        if manifest["files"][patch].as_str()!=Some(&format!("{:x}",Sha256::digest(raw))) {return Err(bad());}
        Ok((manifest,metadata))
    }
    fn verify_xgame_modules(&self,manifest:&Value,additional:&[&str])->io::Result<()> {
        let deadline=Instant::now()+Duration::from_secs(4);
        for name in XGAME_DLLS.into_iter().chain(additional.iter().copied()) {
            let path=self.root.join(name);
            let m=fs::symlink_metadata(&path)?;
            if !m.is_file() || m.len()>64*1024*1024 || !within(&self.root,&path.canonicalize()?)
                || manifest["files"][name].as_str()!=Some(&digest(&path,deadline)?) {return Err(bad());}
        }
        Ok(())
    }
    fn supports_xgame_runtime_feature(&self,feature:&str)->bool {
        self.supports_xgame_runtime_feature_with(feature,&[])
    }
    fn supports_xgame_runtime_feature_with(&self,feature:&str,additional:&[&str])->bool {
        if self.legacy {return false;}
        self.xgame_contract_metadata().is_ok_and(|(manifest,metadata)|
            metadata["features"].as_array().is_some_and(|f|f.iter().any(|v|v==feature))&&self.verify_xgame_modules(&manifest,additional).is_ok())
    }
    pub(crate) fn cloud_contract(&self)->io::Result<CloudContract> {
        if self.legacy {return Ok(CloudContract::Legacy);}
        let (manifest,metadata)=self.xgame_contract_metadata()?;
        let features=metadata["features"].as_array().ok_or_else(bad)?;
        if !features.iter().any(|v|v=="cloud-saves-pr28") {return Ok(CloudContract::NotDeclared);}
        if !features.iter().any(|v|v=="xodus-tcp-bridge-v1") {return Ok(CloudContract::MissingBridge);}
        self.verify_xgame_modules(&manifest,&[])?;
        Ok(CloudContract::Verified)
    }
}

#[cfg(test)]
mod invite_tests {
    use super::*;
    #[test]
    fn game_invite_runtime_requires_the_same_manifest_flag_and_both_dlls() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let paths = [XGAME_DLLS[0], XGAME_DLLS[1], CLOUD_SAVE_LOADERS[0], CLOUD_SAVE_LOADERS[1]];
        let patch = "XODUS_NEXUS_PATCH.json";
        // A real capture signs exact bytes, so every trusted fixture rewrite
        // must recompute both the patch hash in the manifest and the manifest
        // hash in `Resolved`, then re-read the runtime. A raw overwrite alone
        // is indistinguishable from tampering and must stay untrusted.
        let write = |features: &[&str]| {
            let body = serde_json::to_vec(&json!({"features":features})).unwrap();
            fs::write(root.join(patch), &body).unwrap();
            let mut files = serde_json::Map::new();
            files.insert(patch.into(), json!(format!("{:x}", Sha256::digest(&body))));
            for path in paths {
                files.insert(path.into(), json!(format!("{:x}", Sha256::digest(b"fixture dll"))));
            }
            let manifest = serde_json::to_vec(&json!({"files":files})).unwrap();
            fs::write(root.join("nexus-family.json"), &manifest).unwrap();
            Resolved { family: "nexus".into(), root:root.clone(), wine:root.join("unused"), source_commit:"fixture".into(), build_id:Some("fixture".into()), manifest_sha256:format!("{:x}", Sha256::digest(manifest)), prefix_schema:Some(1), legacy:false }
        };
        fs::write(root.join(patch), b"fixture patch").unwrap();
        for path in paths {
            let name = root.join(path);
            fs::create_dir_all(name.parent().unwrap()).unwrap();
            fs::write(name, b"fixture dll").unwrap();
        }
        let mut runtime = write(&["xgame-invitations-v1","xuser-offline-identity-v2"]);
        assert!(runtime.supports_game_invites());
        assert!(runtime.supports_offline_identity());
        // A disable capability must be declared separately and verified like
        // the other runtime features; the old cloud flags are not enough.
        assert!(!runtime.supports_cloud_save_disable());
        assert!(!runtime.supports_xgame_runtime_feature("not-declared"));
        runtime = write(&["cloud-saves-pr28","xodus-tcp-bridge-v1","cloud-save-disable-v1"]);
        assert!(runtime.supports_cloud_save_disable());
        runtime.legacy = true;
        assert!(!runtime.supports_game_invites() && !runtime.supports_offline_identity());
        assert!(!runtime.supports_cloud_save_disable());
        runtime.legacy = false;
        assert!(runtime.supports_cloud_save_disable());
        // Tampering without re-signing stays untrusted, so the false claim is
        // never delivered to a launch plan.
        fs::write(root.join(paths[1]), b"replaced dll").unwrap();
        assert!(!runtime.supports_game_invites() && !runtime.supports_offline_identity());
        assert!(!runtime.supports_cloud_save_disable());
        fs::write(root.join(paths[1]), b"fixture dll").unwrap();
        assert!(runtime.supports_cloud_save_disable());
        fs::write(root.join(CLOUD_SAVE_LOADERS[1]), b"old loader").unwrap();
        assert!(!runtime.supports_cloud_save_disable());
        assert!(!write(&[]).supports_game_invites());
        assert!(!write(&[]).supports_offline_identity());
        assert!(!write(&[]).supports_cloud_save_disable());
    }

    #[test]
    #[ignore = "requires both installed managed Proton families; strictly read-only"]
    fn game_invite_runtime_admits_both_installed_families() {
        let root = PathBuf::from(std::env::var_os("NEXUS_VERIFY_INVITE_RUNTIMES").unwrap());
        for family in ["nexus", "nexus-cachyos"] {
            // Only the optional manifest/ABI is being probed, never execution.
            let runtime = managed_mode(&root, family, false).unwrap();
            assert!(runtime.supports_game_invites(), "The captured {family} does not declare and match the packaged invitation DLLs");
        }
    }
}

fn walk(
    root: &Path,
    current: &Path,
    files: &mut HashSet<String>,
    count: &mut usize,
    depth: usize,
    deadline: Instant,
) -> io::Result<()> {
    if depth > 64 || Instant::now() > deadline {
        return Err(bad());
    }
    real_directory(current)?;
    for item in fs::read_dir(current)? {
        *count += 1;
        if *count > 100_000 {
            return Err(bad());
        }
        let item = item?;
        let path = item.path();
        let kind = item.file_type()?;
        if kind.is_dir() {
            walk(root, &path, files, count, depth + 1, deadline)?;
        } else {
            let name = path
                .strip_prefix(root)
                .map_err(|_| bad())?
                .to_str()
                .ok_or_else(bad)?
                .to_owned();
            if name != "nexus-family.json" {
                if !kind.is_file() && !kind.is_symlink() {
                    return Err(bad());
                }
                files.insert(name);
            }
        }
    }
    Ok(())
}
/// Read only a known managed family's owned canonical pointer.
pub(crate) fn update_pointer(root:&Path,family:&str)->io::Result<(Vec<u8>,Value)>{
    repo(family)?;let root=real_directory(root)?;let variants=real_directory(&root.join("variants"))?;let family_root=real_directory(&variants.join(family))?;object(&family_root.join("current.json"),64*1024)
}

/// A pointer alone does not give an old or diagnostic build a release channel.
pub(crate) fn published_provenance(root:&Path,family:&str,pointer:&Value)->io::Result<()> {
    let repository=repo(family)?;
    let expected=||invalid("The installed runtime has no matching published release provenance");
    let identity=|key|pointer[key].as_str().filter(|value|hex(value,64)).ok_or_else(expected);
    let build=identity("buildId")?;let candidate=identity("candidateSha256")?;
    let root=real_directory(root)?;
    let variants=real_directory(&root.join("variants"))?;
    let family_dir=real_directory(&variants.join(family))?;
    let dir=real_directory(&family_dir.join("provenance"))?;
    let (_,proof)=object(&dir.join(format!("{build}.{candidate}.json")),64*1024).map_err(|_|expected())?;
    if pointer["local"]==true || proof["local"]==true || proof["schema"]!=1 || proof["family"]!=family
        || proof["sourceRepository"]!=repository || proof["buildId"]!=build || proof["candidateSha256"]!=candidate
        || proof["sourceCommit"]!=pointer["sourceCommit"] || proof["manifestSha256"]!=pointer["manifestSha256"]
        || pointer["prerelease"].as_bool().is_none() || proof["prerelease"]!=pointer["prerelease"]
        || pointer["releaseTag"].as_str().is_none() || proof["tag"]!=pointer["releaseTag"] {
        return Err(expected());
    }
    Ok(())
}

pub(crate) fn managed(runtime_root: &Path, family: &str) -> io::Result<Resolved> {
    managed_mode(runtime_root,family,true)
}
// Inventory is not an execution authorization. Validate provenance/pointers and
// required entry points, but reserve payload hashing/tree validation for select().
fn managed_mode(runtime_root: &Path, family: &str, verify_payload:bool) -> io::Result<Resolved> {
    let (pointer_bytes,pointer)=update_pointer(runtime_root,family)?;
    let result=verify_managed_build(runtime_root,family,&pointer,verify_payload)?;
    if update_pointer(runtime_root,family)?.0!=pointer_bytes {
        return Err(invalid("The selected runtime changed while it was being checked"));
    }
    Ok(result)
}

pub(crate) fn verify_managed_build(runtime_root:&Path,family:&str,pointer:&Value,verify_payload:bool)->io::Result<Resolved> {
    let repository=repo(family)?;
    if std::env::consts::ARCH!="x86_64" {
        return Err(invalid("This backend currently supports x64 runtime payloads only"));
    }
    let deadline=Instant::now()+Duration::from_secs(90);
    let runtime_root=real_directory(runtime_root)?;
    let variants=real_directory(&runtime_root.join("variants"))?;
    let family_root=real_directory(&variants.join(family))?;
    let source = pointer["sourceCommit"]
        .as_str()
        .filter(|s| hex(s, 40))
        .ok_or_else(bad)?;
    let manifest_hash = pointer["manifestSha256"]
        .as_str()
        .filter(|s| hex(s, 64))
        .ok_or_else(bad)?;
    let build = pointer["buildId"]
        .as_str()
        .filter(|s| hex(s, 64))
        .ok_or_else(bad)?;
    if pointer["schema"] != 1
        || pointer["family"] != family
        || pointer["sourceRepository"] != repository
    {
        return Err(bad());
    }
    let releases = real_directory(&family_root.join("releases"))?;
    let root = real_directory(&releases.join(build))?;
    if !within(&runtime_root, &family_root)
        || !within(&family_root, &releases)
        || !within(&releases, &root)
    {
        return Err(bad());
    }
    let (manifest_bytes, manifest) = object(&root.join("nexus-family.json"), MAX_JSON)?;
    if format!("{:x}", Sha256::digest(&manifest_bytes)) != manifest_hash
        || manifest["schema"] != 1
        || manifest["family"] != family
        || manifest["sourceRepository"] != repository
        || manifest["sourceCommit"] != source
        || manifest["buildId"] != build
        || manifest["arch"] != "x64"
        || manifest["prefixSchema"] != 1
    {
        return Err(bad());
    }
    let files = manifest["files"]
        .as_object()
        .filter(|m| m.len() <= 100_000)
        .ok_or_else(bad)?;
    let critical = [
        "proton",
        "files/bin/wine",
        "files/bin/wineserver",
        "files/bin/wine.nexus-original",
        "XODUS_NEXUS_PATCH.json",
        "files/share/xodus-nexus/compat/PlayFabGameSave.dll",
        "files/share/xodus-nexus/compat/gaming-services-version.exe",
        "files/share/xodus-nexus/compat/package-registration.exe",
    ];
    for name in critical {
        if !files
            .get(name)
            .and_then(Value::as_str)
            .is_some_and(|s| hex(s, 64))
        {
            return Err(bad());
        }
    }
    for arch in ["x86_64", "i386"] {
        for name in ["xgameruntime.dll", "winhttp.dll", "libnghttp2.dll"] {
            if !files
                .get(&format!("files/lib/wine/{arch}-windows/{name}"))
                .and_then(Value::as_str)
                .is_some_and(|s| hex(s, 64))
            {
                return Err(bad());
            }
        }
    }
    let mut expected = HashSet::new();
    for (name, hash) in files {
        let hash = hash.as_str().filter(|s| hex(s, 64)).ok_or_else(bad)?;
        if !relative(name) {
            return Err(bad());
        }
        if verify_payload {
            let target = root.join(name);
            let canonical = target.canonicalize()?;
            if !within(&root, &canonical) || digest(&target, deadline)? != hash { return Err(bad()); }
        } else if critical.contains(&name.as_str()) || name.ends_with("/xgameruntime.dll") || name.ends_with("/winhttp.dll") || name.ends_with("/libnghttp2.dll") {
            let target=root.join(name);let m=fs::symlink_metadata(&target)?;
            if !m.is_file()||m.uid()!=fs::metadata("/proc/self")?.uid()||m.mode()&0o022!=0||!within(&root,&target.canonicalize()?){return Err(bad());}
        }
        expected.insert(name.clone());
    }
    if let Some(links) = manifest.get("symlinks") {
        for (name, target) in links
            .as_object()
            .filter(|m| m.len() <= 100_000)
            .ok_or_else(bad)?
        {
            let target = target.as_str().filter(|s| !s.is_empty()).ok_or_else(bad)?;
            let mapping = name == "files/share/default_pfx/dosdevices/z:" && target == "/";
            if !relative(name)
                || files.contains_key(name)
                || (Path::new(target).is_absolute() && !mapping)
            {
                return Err(bad());
            }
            let path = root.join(name);
            if verify_payload && (!fs::symlink_metadata(&path)?.is_symlink()
                || fs::read_link(&path)?.as_os_str() != std::ffi::OsStr::new(target)
                || !within(&root, &path.parent().ok_or_else(bad)?.canonicalize()?)
                || (!mapping && !within(&root, &path.canonicalize()?)))
            {
                return Err(bad());
            }
            expected.insert(name.clone());
        }
    }
    // This exact published Standard source omitted three regular license files.
    // Preserve the original narrow compatibility exception, not an extras waiver.
    if family == "nexus" && source == "efa482d163cbd299602bce12317d863a1fda384c" {
        for (name, hash) in [
            (
                "GCC-runtime-copyright",
                "20390f8a6f3b1e4d7cb45dd8652dabb259bbef688cbad839bcdb0b9ba7252f79",
            ),
            (
                "MinGW-runtime-copyright",
                "50e5bb66d222c7d4692c2d13670ddcd3664779358e389a026b69a0e0e18e7be5",
            ),
            (
                "libxml2-COPYING",
                "c5c63674f8a83c4d2e385d96d1c670a03cb871ba2927755467017317878574bd",
            ),
        ] {
            let name = format!("files/share/doc/nexus-runtime/{name}");
            if !expected.contains(&name) {
                if verify_payload && digest(&root.join(&name), deadline)? != hash {
                    return Err(bad());
                }
                expected.insert(name);
            }
        }
    }
    if verify_payload {
        let mut actual = HashSet::new();
        walk(&root, &root, &mut actual, &mut 0, 0, deadline)?;
        if expected != actual { return Err(bad()); }
    }
    let (_, metadata) = object(&root.join("XODUS_NEXUS_PATCH.json"), 2 * 1024 * 1024)?;
    if metadata["schema"] != 1
        || metadata["sourceGraph"]["proton"] != source
        || !metadata["sourceLockSha256"]
            .as_str()
            .is_some_and(|s| hex(s, 64))
        || metadata["sourceLockSha256"] != manifest["sourceLockSha256"]
    {
        return Err(bad());
    }
    real_directory(&root.join("files/share/default_pfx"))?;
    for name in ["proton", "files/bin/wine", "files/bin/wineserver"] {
        launch_file(&root.join(name))?;
    }
    Ok(Resolved {
        family: family.into(),
        wine: root.join("files/bin/wine"),
        root,
        source_commit: source.into(),
        build_id: Some(build.into()),
        manifest_sha256: manifest_hash.into(),
        prefix_schema: Some(1),
        legacy: false,
    })
}
pub(crate) fn legacy(
    runtime_root: &Path,
    family: &str,
    configured_wine: Option<&str>,
) -> io::Result<Resolved> {
    let repository = repo(family)?;
    let runtime_root = real_directory(runtime_root)?;
    let (raw, pointer) = object(&runtime_root.join("current.json"), 64 * 1024)?;
    let name = pointer["name"].as_str().ok_or_else(bad)?;
    let tag = pointer["commit"].as_str().ok_or_else(bad)?;
    let (prefix, tag_prefix) = if family == "nexus" {
        ("nexus-runtime-", "runtime-")
    } else {
        ("nexus-runtime-cachyos-", "runtime-cachyos-")
    };
    let check = |value: &str, prefix: &str| -> bool {
        let Some(rest) = value.strip_prefix(prefix) else {
            return false;
        };
        let Some((body, hint)) = rest.rsplit_once("-g") else {
            return false;
        };
        !body.is_empty()
            && !value.contains("..")
            && body
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            && (8..=40).contains(&hint.len())
            && hex(hint, hint.len())
    };
    if !check(name, prefix)
        || !name
            .strip_prefix(prefix)
            .is_some_and(|s| s.as_bytes()[0].is_ascii_digit())
        || !check(tag, tag_prefix)
    {
        return Err(bad());
    }
    let hint = name.rsplit_once("-g").ok_or_else(bad)?.1;
    if tag.rsplit_once("-g").map(|p| p.1) != Some(hint) {
        return Err(bad());
    }
    let root = real_directory(&real_directory(&runtime_root.join("releases"))?.join(name))?;
    let wine = root.join("files/bin/wine");
    if pointer["winePath"].as_str() != wine.to_str()
        || configured_wine.is_some_and(|p| !p.is_empty() && Some(p) != wine.to_str())
        || pointer
            .get("sourceRepository")
            .is_some_and(|r| r != repository)
        || pointer.get("prerelease").is_some_and(|v| !v.is_boolean())
    {
        return Err(bad());
    }
    real_directory(&root.join("files"))?;
    real_directory(&root.join("files/bin"))?;
    let (metadata_raw, metadata) = object(&root.join("XODUS_NEXUS_PATCH.json"), 2 * 1024 * 1024)?;
    let source = metadata["sourceGraph"]["proton"]
        .as_str()
        .filter(|s| hex(s, 40) && s.starts_with(hint))
        .ok_or_else(bad)?;
    if metadata["schema"] != 1
        || !metadata["sourceLockSha256"]
            .as_str()
            .is_some_and(|s| hex(s, 64))
        || if family == "nexus" {
            metadata["variant"]["family"] == "nexus-cachyos"
        } else {
            metadata["variant"]
                .get("family")
                .is_some_and(|v| v != "nexus-cachyos")
        }
    {
        return Err(bad());
    }
    for name in ["proton", "files/bin/wine", "files/bin/wineserver"] {
        launch_file(&root.join(name))?;
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    let wine_hash = digest(&wine, deadline)?;
    if bytes(&runtime_root.join("current.json"), 64 * 1024)? != raw {
        return Err(bad());
    }
    let identity = format!(
        "{:x}",
        Sha256::digest([raw, metadata_raw, wine_hash.into_bytes()].concat())
    );
    Ok(Resolved {
        family: family.into(),
        root,
        wine,
        source_commit: source.into(),
        build_id: None,
        manifest_sha256: identity,
        prefix_schema: None,
        legacy: true,
    })
}
fn receipt_present(root: &Path, family: &str) -> io::Result<bool> {
    match fs::symlink_metadata(root.join("variants").join(family).join("current.json")) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}
pub(crate) fn select_managed(root: &Path, selection: &str) -> io::Result<Resolved> {
    match selection {
        "default" | "nexus" => managed(root, "nexus"),
        "nexus-cachyos" => managed(root, "nexus-cachyos"),
        _ => Err(invalid("Choose an installed Nexus runtime in Settings")),
    }
}

pub(crate) fn select(root: &Path, selection: &str) -> io::Result<Resolved> {
    match selection {
        "nexus" => managed(root, "nexus"),
        "nexus-cachyos" => {
            if receipt_present(root, "nexus-cachyos")? {
                managed(root, "nexus-cachyos")
            } else {
                legacy(root, "nexus-cachyos", None)
            }
        }
        "default" => {
            if receipt_present(root, "nexus")? {
                return managed(root, "nexus");
            }
            if receipt_present(root, "nexus-cachyos")?
                || legacy(root, "nexus-cachyos", None).is_ok()
            {
                return Err(invalid(
                    "Install Standard in Settings. CachyOS is not the default runtime.",
                ));
            }
            legacy(root, "nexus", None)
        }
        _ => Err(invalid(
            "Choose Standard or CachyOS, not an arbitrary runtime executable",
        )),
    }
}
#[derive(Clone)]
pub(crate) struct Context {
    pub runtime: Resolved,
    pub identity: crate::core_prefix::Identity,
    pub paths: crate::core_prefix::Paths,
    pub data_root: PathBuf,
    pub game_id: String,
    pub selection: String,
    pub managed_import: bool,
}
impl Context {
    pub fn value(&self) -> Value {
        json!({"runtime":self.runtime.value(),"selection":self.selection,"runtimePrefixIdentity":self.identity.value(),"compatibilityDataPath":self.paths.compatibility,"legacyPrefixRoot":self.paths.legacy_wine,"dataRoot":self.data_root,"unchanged":true})
    }
}
pub(crate) fn capture(root: &Path, data_root: Option<&Path>, game: &Value) -> io::Result<Context> {
    let root = real_directory(root)?;
    let data_root = data_root.unwrap_or(root.parent().ok_or_else(bad)?);
    let data = crate::core::directory(data_root)?;
    crate::core::check_game_data_container(data_root, &data.metadata()?, fs::metadata("/proc/self")?.uid())?;
    let id = game["id"].as_str().ok_or_else(bad)?;
    let identity = crate::core_prefix::capture(data_root, id, game)?;
    let selection = crate::core_prefix::selection(game)?;
    let runtime = select_for_game(&root, selection, game)?;
    let managed_import = requires_managed_import(game);
    let paths = if managed_import {
        crate::core_prefix::verify_for_preparation(data_root, id, &identity, runtime.prefix_schema)?
    } else {
        crate::core_prefix::verify(data_root, id, &identity, runtime.prefix_schema)?
    };
    Ok(Context {
        runtime,
        identity,
        paths,
        data_root: data_root.to_path_buf(),
        game_id: id.into(),
        selection: selection.into(),
        managed_import,
    })
}
pub(crate) fn preview(root: &Path, game: &Value) -> io::Result<Value> {
    let data = crate::core_game_settings::prefix_root(game, root)?;
    Ok(capture(root, Some(&data), game)?.value())
}
#[cfg(test)]
mod discovery_tests{
    use super::*;
    #[test]
    fn default_runtime_never_rebinds_an_imported_game_or_changes_with_visibility(){
        let native=json!({"id":"native"});
        let imported=json!({"id":"import","importedRuntimeContext":{"runtimeRoot":"/legacy/runtimes"}});
        let mut state=json!({"settings":{"runtimeRoot":"/new/nexus/runtimes","defaultRuntimeRoot":"/new/nexus/runtimes"},"games":[native.clone(),imported.clone()]});
        assert_eq!(root_for_game(&state,&native).unwrap(),Path::new("/new/nexus/runtimes"));
        assert_eq!(root_for_game(&state,&imported).unwrap(),Path::new("/legacy/runtimes"));
        state["games"]=json!([native]);
        assert_eq!(configured_root(&state).unwrap(),Path::new("/new/nexus/runtimes"));
        state["settings"]["defaultRuntimeRoot"]=Value::Null;
        assert_eq!(root_for_game(&state,&imported).unwrap(),Path::new("/new/nexus/runtimes"));
    }
    #[test]
    fn imported_origins_are_discovered_without_guessing_or_mutating_choices(){
        let mut state=json!({"settings":{},"games":[{"runtime":"nexus-cachyos","importedRuntimeContext":{"runtimeRoot":"/owned/runtimes"}}]});
        let before=state.clone();assert_eq!(configured_root(&state).unwrap(),Path::new("/owned/runtimes"));assert_eq!(state,before);
        state["games"].as_array_mut().unwrap().push(json!({"importedRuntimeContext":{"runtimeRoot":"/other/runtimes"}}));assert!(configured_root(&state).is_err());
        state["settings"]["runtimeRoot"]="/chosen/runtimes".into();assert_eq!(configured_root(&state).unwrap(),Path::new("/chosen/runtimes"));
    }
}
/// Root discovery is read-only. Multiple imported origins never pick one at
/// random, and discovering an optional family never changes the default.
fn runtime_path(value: &Value) -> Option<PathBuf> {
    let value = value.as_str().filter(|s| !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control))?;
    let path = PathBuf::from(value);
    path.is_absolute().then_some(path)
}
pub(crate) fn configured_root(snapshot:&Value)->io::Result<PathBuf>{
    if let Some(root)=runtime_path(&snapshot["settings"]["runtimeRoot"]){return Ok(root);}
    let mut roots=std::collections::HashSet::new();
    for game in snapshot["games"].as_array().into_iter().flatten(){if let Some(root)=runtime_path(&game["importedRuntimeContext"]["runtimeRoot"]){roots.insert(root);}}
    if roots.len()==1{return Ok(roots.into_iter().next().unwrap());}
    Err(invalid(if roots.is_empty(){"Choose an existing runtime folder in Settings"}else{"Imported games refer to different runtime folders. Choose one explicitly in Settings"}))
}
pub(crate) fn requires_managed_import(game: &Value) -> bool {
    game["importedRuntimeContext"]["runtimePolicy"] == "managed"
}
pub(crate) fn select_for_game(root: &Path, selection: &str, game: &Value) -> io::Result<Resolved> {
    if requires_managed_import(game) {
        select_managed(root, selection).map_err(|error| if error.kind() == io::ErrorKind::NotFound {
            invalid("Install the required Nexus runtime in Settings before playing this imported game")
        } else { error })
    } else {
        select(root, selection)
    }
}
/// The implicit Standard folder is not an explicit override of an imported
/// game's established runtime and prefix. An explicit settings choice retains
/// the launcher's prior behavior for existing configurations.
pub(crate) fn root_for_game(snapshot:&Value,game:&Value)->io::Result<PathBuf> {
    let settings=&snapshot["settings"];
    if requires_managed_import(game) {
        return runtime_path(&settings["runtimeRoot"]).ok_or_else(|| invalid("Install the required Nexus runtime in Settings before playing this imported game"));
    }
    if settings["runtimeRoot"].as_str().is_none_or(str::is_empty)
        || (settings["defaultRuntimeRoot"].is_string() && settings["defaultRuntimeRoot"]==settings["runtimeRoot"]) {
        if let Some(root)=game["importedRuntimeContext"]["runtimeRoot"].as_str() {
            return Ok(PathBuf::from(root));
        }
    }
    configured_root(snapshot)
}
pub(crate) fn families(root:&Path)->Value{
    let mut result=inspect_mode(root,false);
    result["payloadVerified"]=false.into();
    let rows:Vec<_>=["nexus","nexus-cachyos"].iter().map(|id|{
        let installed=result["variants"].as_array().and_then(|a|a.iter().find(|v|v["id"]==*id)).cloned().unwrap_or(Value::Null);
        // Label the exact build returned by the local scan. A newer pointer for
        // the same source commit must not lend its tag to the preceding build.
        let pointer=(!installed.is_null()).then(||update_pointer(root,id).ok()).flatten().map(|(_,pointer)|pointer);
        let channel=pointer.as_ref().filter(|pointer| pointer["local"]!=true && pointer["sourceCommit"]==installed["sourceCommit"])
            .and_then(|pointer|pointer["prerelease"].as_bool().map(|pre|if pre {"prerelease"} else {"stable"}));
        let version=pointer.as_ref().and_then(|pointer|installed_release_tag(root,id,&installed,pointer));
        json!({"id":id,"installed":installed,"version":version,"channel":channel,"error":result["errors"][*id]})
    }).collect();
    result["managedFamilies"]=rows.into();result
}

fn installed_release_tag<'a>(root:&Path,family:&str,installed:&Value,pointer:&'a Value)->Option<&'a str> {
    if installed["id"] != family || installed["buildId"].as_str().is_none()
        || ["sourceCommit","buildId","manifestSha256"].iter().any(|key| pointer[*key] != installed[*key]) { return None; }
    let tag = pointer["releaseTag"].as_str().filter(|tag| !tag.is_empty() && tag.len() <= 128 && !tag.chars().any(char::is_control))?;
    published_provenance(root,family,pointer).ok()?;
    Some(tag)
}

#[cfg(test)]
#[test]
fn installed_runtime_tags_come_from_the_exact_local_provenance() {
    let temp=tempfile::tempdir().unwrap();
    let root=temp.path().canonicalize().unwrap();
    for (family,tag) in [("nexus","runtime-11.0-gaaaaaaaa"),("nexus-cachyos","runtime-11.0-gbbbbbbbb")] {
        let dir=root.join("variants").join(family).join("provenance");
        fs::create_dir_all(&dir).unwrap();
        let build="a".repeat(64);let candidate="b".repeat(64);let hash="c".repeat(64);let source="d".repeat(40);
        let installed=json!({"id":family,"buildId":build,"manifestSha256":hash,"sourceCommit":source});
        let mut pointer=json!({"buildId":build,"candidateSha256":candidate,"manifestSha256":hash,"sourceCommit":source,
            "releaseTag":tag,"prerelease":false,"local":false});
        let proof=dir.join(format!("{build}.{candidate}.json"));
        assert_eq!(installed_release_tag(&root,family,&installed,&pointer),None);
        fs::write(&proof,serde_json::to_vec(&json!({"schema":1,"family":family,"sourceRepository":repo(family).unwrap(),
            "buildId":build,"candidateSha256":candidate,"manifestSha256":hash,"sourceCommit":source,"tag":tag,"prerelease":false})).unwrap()).unwrap();
        assert_eq!(installed_release_tag(&root,family,&installed,&pointer),Some(tag));
        let mut stale=installed.clone();stale["buildId"]="e".repeat(64).into();
        assert_eq!(installed_release_tag(&root,family,&stale,&pointer),None);
        pointer["releaseTag"]="newer-tag".into();
        assert_eq!(installed_release_tag(&root,family,&installed,&pointer),None);
        pointer["local"]=true.into();pointer["releaseTag"]=tag.into();
        assert_eq!(installed_release_tag(&root,family,&installed,&pointer),None);
    }
}
pub(crate) fn inspect(root: &Path) -> Value {inspect_mode(root,true)}
fn inspect_mode(root:&Path,verify_payload:bool)->Value{
    if let Err(error) = real_directory(root) {
        return json!({"variants":[],"legacy":null,"checked":false,"problem":error.to_string(),"root":root});
    }
    let mut managed_rows = Vec::new();
    let mut failures = HashMap::new();
    for family in ["nexus", "nexus-cachyos"] {
        let pointer = root.join("variants").join(family).join("current.json");
        if fs::symlink_metadata(pointer).is_ok() {
            match managed_mode(root, family,verify_payload) {
                Ok(value) => {
                    let mut row=value.value();
                    // This proves the managed runtime feature, not its SDK,
                    // designation or authorization to launch with a lease.
                    row["offlineIdentitySupported"]=value.supports_offline_identity().into();
                    // Exact key the UI reads before offering the per-game
                    // cloud-save switch; false means "needs a newer runtime".
                    row["cloudSaveDisableSupported"]=value.supports_cloud_save_disable().into();
                    managed_rows.push(row);
                }
                Err(error) => {
                    failures.insert(family, error.to_string());
                }
            }
        }
    }
    let legacy = legacy(root, "nexus", None)
        .or_else(|_| legacy(root, "nexus-cachyos", None))
        .ok()
        .map(|v| v.value());
    json!({"variants":managed_rows,"legacy":legacy,"errors":failures,"checked":true,"root":root})
}
