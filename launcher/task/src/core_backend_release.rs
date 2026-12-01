//! Native backend release review. The payload is the backend's own CLI and
//! service plus its license, as in the original backend distribution.
#[path = "core_backend_payload.rs"]
mod payload;
use crate::{core::invalid, core_runtime_release::version_satisfies};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, io, sync::atomic::AtomicBool};

const REPO: &str = "domsvoboda/nexus-backend";
const LIST: &str = "https://api.github.com/repos/domsvoboda/nexus-backend/releases?per_page=30";
const LIST_CAP: u64 = 2_000_000;
const MANIFEST_CAP: u64 = 32 * 1024;
const ARCHIVE_CAP: u64 = 256 * 1024 * 1024;
const SOURCE_CAP: u64 = 1024 * 1024 * 1024;
const PREFIX: &str = "nexus-backend-v";
const FILES: [&str; 3] = ["xodus-cli", "xodus-service", "LICENSE"];

pub(super) fn hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}
fn version(text: &str) -> bool {
    version_satisfies(text, text).is_ok()
}

// Keep the backend repository's manifest names. These two extra fields are
// required for native release selection, never inferred from a legacy tag.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    schema: u8,
    source_repository: String,
    version: String,
    commit: String,
    recipe_sha256: String,
    compatibility: String,
    auth_ui: String,
    platform: String,
    arch: String,
    archive: String,
    archive_sha512: String,
    files: Files,
    rustc: Option<String>,
    glibc: Option<String>,
    credential_format: Option<String>,
    minimum_launcher: Option<String>,
    sdk_base_version: Option<String>,
    account_status: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Files {
    #[serde(rename = "xodus-cli")]
    cli: String,
    #[serde(rename = "xodus-service")]
    service: String,
    #[serde(rename = "LICENSE")]
    license: String,
}
impl Files {
    fn digests(&self) -> [&str; 3] {
        [&self.cli, &self.service, &self.license]
    }
}
struct Asset {
    url: String,
    size: u64,
    sha256: String,
}
struct Reviewed {
    manifest: Manifest,
    archive: Asset,
    token: String,
    package: String,
    launcher_compatible: bool,
}

fn exact_asset(row: &Value, tag: &str, name: &str, limit: u64) -> io::Result<Asset> {
    let items = row["assets"]
        .as_array()
        .filter(|rows| rows.len() <= 64)
        .ok_or_else(|| invalid("Invalid backend asset list"))?;
    let mut matches = items.iter().filter(|asset| asset["name"] == name);
    let asset = matches
        .next()
        .ok_or_else(|| invalid("Backend release is incomplete"))?;
    let url = format!("https://github.com/{REPO}/releases/download/{tag}/{name}");
    if matches.next().is_some()
        || asset["browser_download_url"] != url
        || asset["state"] != "uploaded"
    {
        return Err(invalid("Invalid backend release asset identity"));
    }
    let size = asset["size"]
        .as_u64()
        .filter(|size| (1..=limit).contains(size))
        .ok_or_else(|| invalid("Invalid backend release asset size"))?;
    let sha256 = asset["digest"]
        .as_str()
        .and_then(|s| s.strip_prefix("sha256:"))
        .filter(|s| hex(s, 64))
        .ok_or_else(|| invalid("Missing GitHub asset SHA-256 for backend"))?
        .into();
    Ok(Asset { url, size, sha256 })
}
fn read_small(
    asset: &Asset,
    read: &mut impl FnMut(&str, u64) -> io::Result<Vec<u8>>,
) -> io::Result<Vec<u8>> {
    let raw = read(&asset.url, asset.size)?;
    if raw.len() as u64 != asset.size || format!("{:x}", Sha256::digest(&raw)) != asset.sha256 {
        return Err(invalid("Backend metadata differs from the published asset"));
    }
    Ok(raw)
}
fn parse_manifest(raw: &[u8], number: &str, package: &str) -> io::Result<Manifest> {
    let m: Manifest =
        serde_json::from_slice(raw).map_err(|_| invalid("Invalid backend manifest"))?;
    let bounded = |s: &str| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control);
    if m.schema != 2
        || m.source_repository != REPO
        || m.version != number
        || m.platform != "linux"
        || m.arch != "x64"
        || !hex(&m.commit, 40)
        || !hex(&m.recipe_sha256, 64)
        || !bounded(&m.compatibility)
        || m.archive != format!("{package}.tar.xz")
        || !hex(&m.archive_sha512, 128)
        || !m.files.digests().iter().all(|d| hex(d, 64))
        || [m.rustc.as_deref(), m.glibc.as_deref()]
            .into_iter()
            .flatten()
            .any(|v| !bounded(v))
        || m.sdk_base_version.as_deref().is_some_and(|v|!version(v))
        || m.account_status.as_deref().is_some_and(|v|v!="read-only-stdio-v1")
    {
        return Err(invalid(
            "Backend manifest does not match the published package",
        ));
    }
    Ok(m)
}
fn native_release(
    row: &Value,
    tag: &str,
    number: &str,
    launcher: &str,
    mut read: impl FnMut(&str, u64) -> io::Result<Vec<u8>>,
) -> io::Result<Reviewed> {
    if row["immutable"] != true || row["draft"] != false || row["prerelease"] != false {
        return Err(invalid(
            "Native backend release is not immutable and stable",
        ));
    }
    let package = format!("nexus-backend-{number}-linux-x86_64");
    let manifest = exact_asset(row, tag, &format!("{package}.manifest.json"), MANIFEST_CAP)?;
    let archive = exact_asset(row, tag, &format!("{package}.tar.xz"), ARCHIVE_CAP)?;
    let checksum = exact_asset(row, tag, &format!("{package}.sha512sum"), 1024)?;
    exact_asset(row, tag, &format!("{package}-source.tar.xz"), SOURCE_CAP)?;
    exact_asset(row, tag, &format!("{package}-source.sha512sum"), 1024)?;
    let m = parse_manifest(&read_small(&manifest, &mut read)?, number, &package)?;
    if m.credential_format.as_deref() != Some("nexus-portable-v1")
        || m.auth_ui != "external-stdio-v1"
    {
        return Err(invalid(
            "This backend does not declare the native account format and sign-in protocol",
        ));
    }
    let minimum = m
        .minimum_launcher
        .as_deref()
        .ok_or_else(|| invalid("Missing minimum launcher version"))?;
    let launcher_compatible = version_satisfies(launcher, minimum)?;
    let sum = read_small(&checksum, &mut read)?;
    if sum.strip_suffix(b"\n").unwrap_or(&sum)
        != format!("{}  {}", m.archive_sha512, m.archive).as_bytes()
    {
        return Err(invalid(
            "Backend SHA-512 checksum differs from the manifest",
        ));
    }
    let token = format!(
        "{:x}",
        Sha256::digest(format!("{tag}:{}:{}", manifest.sha256, archive.sha256))
    );
    Ok(Reviewed {
        manifest: m,
        archive,
        token,
        package,
        launcher_compatible,
    })
}
fn lookup(
    launcher: &str,
    mut read: impl FnMut(&str, u64) -> io::Result<Vec<u8>>,
) -> io::Result<Option<Reviewed>> {
    let raw = read(LIST, LIST_CAP)?;
    let list: Vec<Value> =
        serde_json::from_slice(&raw).map_err(|_| invalid("Invalid GitHub backend release list"))?;
    if list.len() > 30 {
        return Err(invalid("Too many GitHub backend release rows"));
    }
    let mut found: Option<(&Value, &str, &str)> = None;
    let mut versions = HashSet::new();
    for row in &list {
        if row["draft"] != false || row["prerelease"] != false {
            continue;
        }
        let Some(tag) = row["tag_name"].as_str().filter(|tag| tag.len() <= 64) else {
            continue;
        };
        let Some(number) = tag.strip_prefix(PREFIX).filter(|n| version(n)) else {
            continue;
        };
        if !versions.insert(number) {
            return Err(invalid("Duplicate native backend release version"));
        }
        if found.is_none_or(|(_, _, best)| version_satisfies(number, best).unwrap_or(false)) {
            found = Some((row, tag, number));
        }
    }
    found
        .map(|(row, tag, number)| native_release(row, tag, number, launcher, read))
        .transpose()
}
#[derive(Clone)]
pub(crate) struct InstallTarget {
    pub version:String,
    pub(crate) sdk:String,
    pub(crate) token:String,
}
fn install_target(r:&Reviewed,current:Option<&str>)->Option<InstallTarget> {
    let sdk=r.manifest.sdk_base_version.as_ref()?;
    if !r.launcher_compatible || r.manifest.account_status.as_deref()!=Some("read-only-stdio-v1")
        || version_satisfies(current?,&r.manifest.version).ok()? {return None;}
    Some(InstallTarget{version:r.manifest.version.clone(),sdk:sdk.clone(),token:r.token.clone()})
}
pub(crate) fn first_install(cancel: &AtomicBool) -> io::Result<InstallTarget> {
    if !cfg!(all(target_os="linux",target_arch="x86_64")) {
        return Err(invalid("This system does not support the native backend release."));
    }
    first_install_with(|url, limit| crate::core_components::fetch(url, limit, cancel))
}
fn first_install_with(read: impl FnMut(&str, u64) -> io::Result<Vec<u8>>) -> io::Result<InstallTarget> {
    let release = lookup(env!("CARGO_PKG_VERSION"), read)?.ok_or_else(|| io::Error::new(
        io::ErrorKind::NotFound, "No compatible native Nexus Backend release has been published."))?;
    // First install has no current backend version. It still needs the same
    // complete native ABI/account contract as an explicit update.
    install_target(&release, Some("0.0.0"))
        .ok_or_else(|| invalid("The published Nexus Backend does not match this launcher."))
}
pub(crate) fn plan(current:Option<&str>,read:impl FnMut(&str,u64)->io::Result<Vec<u8>>)->(Value,Option<InstallTarget>) {
    let mut row=json!({"id":"backend","component":"backend","label":"Nexus Backend","state":"deferred","currentVersion":current});
    if !cfg!(all(target_os="linux",target_arch="x86_64")) {row["reason"]="This system does not support the native backend release.".into();return (row,None);}
    let result=lookup(env!("CARGO_PKG_VERSION"),read);
    let mut target=None;
    let reason=match result{
        Ok(None)=>"No compatible native backend has been published.",
        Err(_)=>"The native backend release could not be verified.",
        Ok(Some(r))=>{
            row["targetVersion"]=r.manifest.version.clone().into();
            if current.is_some_and(|v|version_satisfies(v,&r.manifest.version).unwrap_or(false)) {
                row["state"]="unchanged".into();"The installed backend is already current."
            }else if let Some(ready)=install_target(&r,current){
                row["state"]="ready".into();target=Some(ready);"The new backend will be used after restarting Nexus."
            }else{"The native release is missing a supported account or SDK compatibility contract."}
        }
    };
    row["reason"]=reason.into(); (row,target)
}

pub(crate) fn download_install(target:&InstallTarget,stage:&std::fs::File,cancel:&AtomicBool)->io::Result<super::core_managed_backend::Receipt> {
    let r=lookup(env!("CARGO_PKG_VERSION"),|url,limit|crate::core_components::fetch(url,limit,cancel))?
        .filter(|r|r.token==target.token && r.launcher_compatible && r.manifest.version==target.version
            && r.manifest.sdk_base_version.as_deref()==Some(target.sdk.as_str()) && r.manifest.account_status.as_deref()==Some("read-only-stdio-v1"))
        .ok_or_else(||crate::core_components::stale("The reviewed backend changed. Check again."))?;
    let archive=crate::core_components::asset_response(&r.archive.url,true,cancel)?.into_body().into_reader();
    payload::verify_into(&r.package,&r.manifest,&r.archive,archive,cancel,Some(stage))?;
    Ok(super::core_managed_backend::Receipt::new(&target.token,&target.version,&target.sdk,
        r.manifest.minimum_launcher.as_deref().ok_or_else(||invalid("Missing backend minimum launcher version"))?,r.manifest.files.digests()))
}

pub(crate) fn discover(
    launcher: &str,
    read: impl FnMut(&str, u64) -> io::Result<Vec<u8>>,
) -> io::Result<Value> {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return Ok(json!({"state":"unsupported-target"}));
    }
    Ok(match lookup(launcher, read)? {
        Some(r) => {
            json!({"state":"metadata-verified","version":r.manifest.version,"launcherCompatible":r.launcher_compatible,"review":r.token})
        }
        None => json!({"state":"no-native-release"}),
    })
}
fn verify_with<R: io::Read>(
    launcher: &str,
    review: &str,
    cancel: &AtomicBool,
    read: impl FnMut(&str, u64) -> io::Result<Vec<u8>>,
    open: impl FnOnce(&str) -> io::Result<R>,
) -> io::Result<Value> {
    let r = lookup(launcher, read)?
        .filter(|r| r.launcher_compatible && r.token == review)
        .ok_or_else(|| invalid("The reviewed backend release changed. Check again."))?;
    payload::check(cancel)?;
    payload::verify(
        &r.package,
        &r.manifest,
        &r.archive,
        open(&r.archive.url)?,
        cancel,
    )?;
    Ok(json!({"state":"archive-verified","version":r.manifest.version}))
}
pub(crate) fn verify_download(review: &str, cancel: &AtomicBool) -> io::Result<Value> {
    let read = |url: &str, max| crate::core_components::fetch(url, max, cancel);
    verify_with(env!("CARGO_PKG_VERSION"), review, cancel, read, |url| {
        Ok(crate::core_components::asset_response(url, true, cancel)?
            .into_body()
            .into_reader())
    })
}

#[cfg(test)]
#[path = "core_backend_release_tests.rs"]
mod tests;
