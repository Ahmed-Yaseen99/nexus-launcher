//! Native component discovery and explicit apply of supported managed runtime updates.
#[path="core_component_batch.rs"]
mod batch;
use crate::{
    core::invalid,
    core_runtime_release::{self as release, Published},
};
use serde_json::{json, Value};
use sha2::{Digest,Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::Duration,
};
pub(crate) const BACKEND_CHECK: &str = "backend-check-update";
pub(crate) const BACKEND_VERIFY_DOWNLOAD: &str = "backend-verify-download";
pub(crate) const METHODS: &[&str] = &[BACKEND_CHECK, BACKEND_VERIFY_DOWNLOAD, "component-updates-plan", "component-updates-status", "component-updates-apply", "component-updates-retry", "runtime-family-check"];
fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Component update check cancelled. No component was changed.",
        ))
    } else {
        Ok(())
    }
}
fn nonce() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let hex = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}
fn redirected(current:&url::Url, location:&str)->io::Result<url::Url> {
    let next=current.join(location).map_err(|_|invalid("Invalid runtime metadata redirect"))?;
    if next.scheme()!="https" || !next.username().is_empty() || next.password().is_some() || next.port().is_some()
        || !matches!(next.host_str(),Some("release-assets.githubusercontent.com"|"objects.githubusercontent.com")) {
        return Err(invalid("Untrusted runtime metadata redirect"));
    }
    Ok(next)
}
pub(crate) fn asset_response(url:&str,archive:bool,cancel:&AtomicBool)->io::Result<ureq::http::Response<ureq::Body>> {
    check(cancel)?;
    let config=ureq::Agent::config_builder().https_only(true).max_redirects(0)
        .timeout_global(Some(Duration::from_secs(if archive {900} else {20})))
        .timeout_connect(Some(Duration::from_secs(8))).timeout_resolve(Some(Duration::from_secs(8)))
        .timeout_recv_response(Some(Duration::from_secs(8))).timeout_recv_body(Some(Duration::from_secs(if archive {880} else {10})))
        .timeout_per_read(Some(Duration::from_secs(3))).build();
    let client=ureq::Agent::new_with_config(config);
    let mut next=url::Url::parse(url).map_err(|_|invalid("Invalid runtime release URL"))?;
    if next.scheme()!="https" || !next.username().is_empty() || next.password().is_some() || next.port().is_some()
        || !matches!(next.host_str(),Some("api.github.com"|"github.com")) {
        return Err(invalid("Untrusted runtime release URL"));
    }
    for _ in 0..5 {
        check(cancel)?;
        let response=client.get(next.as_str())
            .header("User-Agent",concat!("Nexus-native/",env!("CARGO_PKG_VERSION")))
            .header("Accept",if archive {"application/octet-stream"}else{"application/json"})
            .call().map_err(|_|invalid("Published runtime asset could not be downloaded"))?;
        if matches!(response.status().as_u16(),301|302|303|307|308) {
            let location=response.headers().get("location").and_then(|v|v.to_str().ok()).ok_or_else(||invalid("Missing runtime release redirect"))?;
            next=redirected(&next,location)?;
            continue;
        }
        if !response.status().is_success() {return Err(invalid("Published runtime asset is unavailable"));}
        return Ok(response);
    }
    Err(invalid("Too many runtime release redirects"))
}

pub(crate) fn fetch(url:&str,max:u64,cancel:&AtomicBool)->io::Result<Vec<u8>> {
    let mut response=asset_response(url,false,cancel)?;
    let mut data=Vec::new();let mut chunk=[0u8;8192];let mut reader=response.body_mut().as_reader();
    loop {
        check(cancel)?;
        let size=reader.read(&mut chunk)?;
        if size==0 {break;}
        if data.len() as u64+size as u64>max {return Err(invalid("Published runtime metadata exceeds its size limit"));}
        data.extend_from_slice(&chunk[..size]);
    }
    check(cancel)?;Ok(data)
}

fn publication(family:&str, allow_prerelease:bool, exact:Option<bool>,
               mut read:impl FnMut(&str,u64)->io::Result<Vec<u8>>)->io::Result<(release::Release,Published,Vec<u8>)> {
    let repository=release::repository(family)?;
    let raw=read(&format!("https://api.github.com/repos/{repository}/releases?per_page=30"),release::METADATA_LIMIT)?;
    let list:Value=serde_json::from_slice(&raw).map_err(|_|invalid("Invalid published runtime release list"))?;
    let row=if let Some(channel)=exact {release::select_release(family,channel,&list)?}
        else {release::select_for_review(family,allow_prerelease,None,&list)?};
    let channel=row["prerelease"].as_bool().ok_or_else(||invalid("Missing runtime release channel"))?;
    let selected=release::parse_release(family,channel,row)?;
    let bytes=read(&selected.candidate.url,selected.candidate.size)?;
    let candidate=release::parse_candidate(&bytes,&selected)?;
    Ok((selected,candidate,bytes))
}

#[derive(Clone,Copy,PartialEq,Eq)]
struct Review { family:&'static str, allow_prerelease:bool }
impl Review {
    fn parse(args:&[Value])->io::Result<Self> {
        let [family,options]=args else {return Err(invalid("Choose a managed runtime family and release policy"));};
        let family=match family.as_str(){Some("nexus")=>"nexus",Some("nexus-cachyos")=>"nexus-cachyos",_=>return Err(invalid("Unknown runtime family"))};
        let policy=options.as_object().filter(|p|p.len()==2).ok_or_else(||invalid("Invalid runtime release policy"))?;
        let flag=|key:&str|policy.get(key).and_then(Value::as_bool).ok_or_else(||invalid("Invalid runtime release policy"));
        let allow_cachyos=flag("allowCachyos")?;
        let allow_prerelease=flag("allowPrerelease")?;
        if family=="nexus-cachyos" && !allow_cachyos {return Err(invalid("Explicit CachyOS selection is required"));}
        if std::env::consts::ARCH!="x86_64" {return Err(invalid("This launcher supports x64 runtime payloads only"));}
        Ok(Self{family,allow_prerelease})
    }
}

fn review_pointer(root:Option<&Path>,family:&str)->io::Result<Option<(Vec<u8>,Value)>> {
    let Some(root)=root else {return Ok(None);};
    match crate::core_runtime::update_pointer(root,family) {
        Ok(pointer)=>Ok(Some(pointer)),
        Err(error) if error.kind()==io::ErrorKind::NotFound=>Ok(None),
        Err(error)=>Err(error),
    }
}
fn review_release(policy:Review,root:Option<&Path>,launcher:&str,backend:&str,
                  read:impl FnMut(&str,u64)->io::Result<Vec<u8>>)->io::Result<Value> {
    let before=review_pointer(root,policy.family)?;
    let (selected,target,_)=publication(policy.family,policy.allow_prerelease,None,read)?;
    if review_pointer(root,policy.family)?.as_ref().map(|(bytes,_)|bytes)!=before.as_ref().map(|(bytes,_)|bytes) {
        return Err(invalid("The selected runtime changed while checking"));
    }
    let launcher_ok=release::version_satisfies(launcher,&target.required_launcher)?;
    let backend_ok=release::version_satisfies(backend,&target.required_backend)?;
    let reason=if !launcher_ok {Some("Update the launcher before installing this runtime.")}
        else if !backend_ok {Some("Update the backend before installing this runtime.")}else{None};
    let matches=before.as_ref().is_some_and(|(_,p)|p["local"]!=true && p["candidateSha256"]==target.candidate_sha256 && p["sourceCommit"]==target.commit);
    Ok(json!({"id":policy.family,"checking":false,"updateAvailable":!matches,"installSupported":true,
        "activePointerSha256":before.as_ref().map(|(bytes,_)|pointer_digest(bytes)),"allowPrerelease":policy.allow_prerelease,
        "compatible":reason.is_none(),"error":reason,"available":{
            "version":target.tag,"channel":if selected.prerelease {"prerelease"} else {"stable"},"arch":"x64",
            "candidateSha256":target.candidate_sha256,"sourceCommit":target.commit,
            "archiveName":selected.files[0].name,"archiveBytes":selected.files[0].size,
            "requiresLauncherVersion":target.required_launcher,"requiresBackendVersion":target.required_backend,
        }}))
}

fn review_compatibility(review:&mut Value,sdk:Option<&str>) {
    let available=&review["available"];
    let (Some(launcher),Some(required))=(available["requiresLauncherVersion"].as_str(),available["requiresBackendVersion"].as_str())else{return;};
    let reason=if !release::version_satisfies(env!("CARGO_PKG_VERSION"),launcher).unwrap_or(false) {Some("Update the launcher before installing this runtime.")}
        else if sdk.is_none(){Some("Nexus Backend must be installed before installing this runtime.")}
        else if !sdk.is_some_and(|v|release::version_satisfies(v,required).unwrap_or(false)){Some("Update the backend before installing this runtime.")}
        else {None};
    review["compatible"]=reason.is_none().into();review["error"]=json!(reason);
}

fn pointer_digest(bytes:&[u8])->String {format!("{:x}",Sha256::digest(bytes))}

/// Session approval comes only from the latest Core review, never from an asset URL or path supplied by the UI.
#[derive(Clone)]
pub(crate) struct ApprovedRelease {
    family: &'static str,
    allow_prerelease: bool,
    root: PathBuf,
    candidate_sha256: String,
    tag: String,
    prerelease: bool,
    active_pointer:Option<String>,
    exact_channel:Option<bool>,
}
impl ApprovedRelease {
    pub(crate) fn root(&self)->&Path {&self.root}
    pub(crate) fn family(&self)->&str {self.family}
    pub(crate) fn matches_activation(&self,pointer:&Value)->bool {
        pointer["local"]!=true && pointer["releaseTag"]==self.tag && pointer["prerelease"]==self.prerelease
            && pointer["candidateSha256"]==self.candidate_sha256
    }
    pub(crate) fn requires_installed_build(&self)->bool {self.exact_channel.is_some()}
    pub(crate) fn matches_pointer(&self,current:Option<&[u8]>)->bool {current.map(pointer_digest)==self.active_pointer}
    pub(crate) fn revalidate(&self,launcher:&str,backend:&str,
                        read:impl FnMut(&str,u64)->io::Result<Vec<u8>>)->io::Result<(release::Release,Published,Vec<u8>)> {
        let (selected,target,raw)=publication(self.family,self.allow_prerelease,self.exact_channel,read)?;
        if selected.tag!=self.tag || selected.prerelease!=self.prerelease || target.candidate_sha256!=self.candidate_sha256 {
            return Err(stale("The published runtime changed. Check the release again before downloading."));
        }
        if !release::version_satisfies(launcher,&target.required_launcher)? || !release::version_satisfies(backend,&target.required_backend)? {
            return Err(invalid("Update the compatible native launcher and SDK before downloading this runtime"));
        }
        Ok((selected,target,raw))
    }
}

#[derive(Debug)]
struct StaleRelease(&'static str);
impl std::fmt::Display for StaleRelease {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {f.write_str(self.0)}
}
impl std::error::Error for StaleRelease {}
pub(crate) fn stale(message:&'static str)->io::Error {io::Error::other(StaleRelease(message))}
fn is_stale(error:&io::Error)->bool {error.get_ref().is_some_and(|inner|inner.is::<StaleRelease>())}

fn hex(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
fn assess(item:&mut Value,pointer:&Value,target:&Published,launcher:&str,backend:Option<&str>)->io::Result<bool> {
    item["targetVersion"] = json!(target.tag);
    item["targetCandidateSha256"] = json!(target.candidate_sha256);
    item["targetSourceCommit"] = json!(target.commit);
    if pointer["candidateSha256"] == target.candidate_sha256
        && pointer["sourceCommit"] == target.commit
    {
        item["state"] = json!("unchanged");
        item["reason"]=json!("The verified installed candidate matches the current published release in its recorded channel.");
        Ok(false)
    } else {
        let compatible=release::version_satisfies(launcher,&target.required_launcher)?
            && backend.map(|sdk|release::version_satisfies(sdk,&target.required_backend)).transpose()?.unwrap_or(false);
        item["state"]=json!(if compatible {"ready"} else {"deferred"});
        if !compatible {
            item["reason"]=json!(format!("Requires launcher {} and native SDK {}. Update the required component, then check again.",target.required_launcher,target.required_backend));
        }
        Ok(compatible)
    }
}
fn family(root:&Path,id:&'static str,cancel:&AtomicBool,backend:Option<&str>,
          read:impl FnMut(&str,u64)->io::Result<Vec<u8>>)->(Value,Option<ApprovedRelease>) {
    let mut item = json!({"id":format!("runtime-{id}"),"component":"runtime","label":if id=="nexus"{"Standard runtime"}else{"CachyOS runtime"},"state":"deferred"});
    let result = (|| -> io::Result<Option<ApprovedRelease>> {
        check(cancel)?;
        let (before, pointer) = crate::core_runtime::update_pointer(root, id)?;
        let installed = crate::core_runtime::managed(root, id)?;
        if crate::core_runtime::update_pointer(root, id)?.0 != before {
            return Err(invalid("The installed runtime changed while checking"));
        }
        if pointer["local"]==true{return Err(invalid("Local diagnostic runtimes have no implicit published update channel. Choose a published release explicitly to replace one."));}
        let tag = pointer["releaseTag"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
            .ok_or_else(|| invalid("The installed runtime has no verified release tag"))?;
        let channel=pointer["prerelease"].as_bool().ok_or_else(||invalid("The installed runtime has no recorded release channel; choose one explicitly before updating"))?;
        if !hex(&pointer["candidateSha256"])
            || pointer["buildId"]
                != installed
                    .build_id
                    .as_deref()
                    .map(Value::from)
                    .unwrap_or(Value::Null)
            || pointer["manifestSha256"] != installed.manifest_sha256
        {
            return Err(invalid(
                "The installed runtime candidate identity is unavailable",
            ));
        }
        crate::core_runtime::published_provenance(root,id,&pointer)?;
        item["currentVersion"] = json!(tag);
        item["channel"] = json!(if channel { "prerelease" } else { "stable" });
        item["currentBuildId"] = json!(installed.build_id);
        item["currentManifestSha256"] = json!(installed.manifest_sha256);
        let (selected,target,_)=publication(id,channel,Some(channel),read)?;
        if crate::core_runtime::update_pointer(root, id)?.0 != before {
            return Err(invalid(
                "The selected runtime changed during the release check",
            ));
        }
        let ready=assess(&mut item,&pointer,&target,env!("CARGO_PKG_VERSION"),backend)?;
        Ok(ready.then(||ApprovedRelease{family:id,allow_prerelease:channel,root:root.to_owned(),
            candidate_sha256:target.candidate_sha256,tag:target.tag,prerelease:selected.prerelease,
            active_pointer:Some(pointer_digest(&before)),exact_channel:Some(channel)}))
    })();
    let target=match result {
        Ok(target)=>target,
        Err(error)=>{
            let absent=error.kind()==io::ErrorKind::NotFound
                && fs::symlink_metadata(root.join("variants").join(id).join("current.json"))
                    .is_err_and(|error|error.kind()==io::ErrorKind::NotFound);
            item["state"]=json!(if absent {"skipped"} else {"deferred"});
            item["reason"]=json!(if absent {
                "This optional managed family is not installed. It will not be installed or substituted implicitly.".to_owned()
            } else {format!("Runtime update discovery unavailable: {error}")});
            None
        }
    };
    (item,target)
}

fn installed_review_view(family: &str, root: &Path, row: &Value, target: Option<&ApprovedRelease>) -> Value {
    let mut view = json!({
        "id": family, "runtimeRoot": root, "currentVersion": row["currentVersion"],
        "checking": false, "installSupported": true,
        "updateAvailable": row["targetVersion"].is_string() && row["state"] != "unchanged",
        "compatible": matches!(row["state"].as_str(), Some("ready" | "unchanged")),
        "allowPrerelease": row["channel"] == "prerelease",
    });
    if let Some(target) = target {
        view["updateAvailable"] = true.into();
        view["compatible"] = true.into();
        view["allowPrerelease"] = target.allow_prerelease.into();
        view["available"] = json!({"version": target.tag, "channel": if target.prerelease {"prerelease"} else {"stable"},
            "candidateSha256": target.candidate_sha256});
    } else if row["targetVersion"].is_string() {
        view["available"] = json!({"version": row["targetVersion"], "channel": row["channel"],
            "candidateSha256": row["targetCandidateSha256"]});
    }
    if row["state"] == "deferred" { view["error"] = row["reason"].clone(); }
    view
}

fn checked_runtime_review(policy: Review, root: Option<&Path>, sdk: Option<&str>, cancel: &AtomicBool,
    read: impl FnMut(&str, u64) -> io::Result<Vec<u8>>,
) -> io::Result<(Value, Vec<ApprovedRelease>)> {
    if let Some(root) = root {
        if review_pointer(Some(root), policy.family)?.is_some_and(|(_, pointer)| pointer["local"] != true) {
            // An installed published build always follows its verified recorded
            // channel, even when Check releases was clicked instead of Update all.
            let (row, target) = family(root, policy.family, cancel, sdk, read);
            check(cancel)?;
            let mut view = installed_review_view(policy.family, root, &row, target.as_ref());
            if target.is_some() {
                view["planId"] = json!(nonce()?);
                view["createdAt"] = json!(chrono::Utc::now().to_rfc3339());
                view["scope"] = json!("runtime-family");
            }
            return Ok((view, target.into_iter().collect()));
        }
    }
    review_release(policy, root, env!("CARGO_PKG_VERSION"), sdk.unwrap_or("0.0.0"), read)
        .map(|view| (view, Vec::new()))
}

#[cfg(test)]
pub(crate) fn batch_family_fixture(root:&Path,id:&'static str,read:impl FnMut(&str,u64)->io::Result<Vec<u8>>)->(Value,Option<ApprovedRelease>) {
    family(root,id,&AtomicBool::new(false),Some("0.2.15"),read)
}
const RUNTIME_FAMILIES: [(&str,&str);2] = [("nexus","Standard"),("nexus-cachyos","CachyOS")];

fn discover_initial_runtime_reviews(root:&Path,cancel:&AtomicBool,mut read:impl FnMut(&str,u64)->io::Result<Vec<u8>>)->io::Result<Value> {
    let mut reviews=json!({});
    for (family,label) in RUNTIME_FAMILIES {
        check(cancel)?;
        if !matches!(review_pointer(Some(root),family),Ok(None)) {continue;}
        let policy=Review{family,allow_prerelease:false};
        let preview=review_release(policy,Some(root),env!("CARGO_PKG_VERSION"),"0.0.0",&mut read);
        reviews[family]=preview.unwrap_or_else(|_|json!({"id":family,"checking":false,
            "error":format!("No verified {label} runtime release was found. Check the connection or try again.")}));
    }
    Ok(reviews)
}

fn backend_only_plan(current:Option<&str>,cancel:&AtomicBool,read:impl FnMut(&str,u64)->io::Result<Vec<u8>>)->io::Result<(Value,Vec<ApprovedRelease>)> {
    check(cancel)?;
    let (row,target)=crate::core_backend_release::plan(current,read);
    check(cancel)?;
    let mut plan=json!({"id":nonce()?,"scope":"backend","createdAt":chrono::Utc::now().to_rfc3339(),"nativeApplySupported":target.is_some(),"items":[row]});
    if let Some(target)=target {plan["backendReview"]=json!({"version":target.version,"sdk":target.sdk,"token":target.token});}
    Ok((plan,Vec::new()))
}

/// A separate approval ID, but the exact same verified Backend release as
/// discovery for Update all. The backend card must never apply a batch plan.
fn backend_from_batch(plan:&Value)->Option<Value> {
    if plan["nativeApplySupported"]!=true {return None;}
    let id=plan["id"].as_str().filter(|id|!id.is_empty()&&id.len()<=72)?;
    let row=plan["items"].as_array()?.iter().find(|row|
        row["id"]=="backend"&&row["component"]=="backend"&&row["state"]=="ready")?;
    let review=&plan["backendReview"];
    if !plan["createdAt"].is_string() || !review["version"].is_string() || row["targetVersion"]!=review["version"] || !review["sdk"].is_string()
        || !review["token"].as_str().is_some_and(|token|crate::core_backend_release::hex(token,64)) {return None;}
    Some(json!({"id":format!("{id}-backend"),"scope":"backend","createdAt":plan["createdAt"],
        "nativeApplySupported":true,"items":[row],"backendReview":review}))
}

fn discover(snapshot:&Value,cancel:&AtomicBool)->io::Result<(Value,Vec<ApprovedRelease>)> {
    std::thread::scope(|scope| {
        check(cancel)?;
        let launcher=std::thread::Builder::new().name("nexus-launcher-release".into()).spawn_scoped(scope,||{
            crate::core_launcher_release::plan_install(env!("CARGO_PKG_VERSION"),|url,limit|fetch(url,limit,cancel))
        })?;
        let backend=std::thread::Builder::new().name("nexus-backend-release".into()).spawn_scoped(scope,||{
            let version=fs::metadata("/proc/self").and_then(|m|crate::core_account::backend_version(std::os::unix::fs::MetadataExt::uid(&m))).ok();
            crate::core_backend_release::plan(version,|url,limit|fetch(url,limit,cancel))
        })?;
        let runtime=(|| {
            let (mut view,targets)=discover_base(snapshot,cancel)?;
            // Look up first installs as well, but don't add them to Update all.
            if let Ok(root)=crate::core_runtime::configured_root(snapshot) {
                view["initialRuntimeReviews"]=discover_initial_runtime_reviews(&root,cancel,|url,max|fetch(url,max,cancel))?;
            }
            Ok::<_,io::Error>((view,targets))
        })();
        let launcher=launcher.join().map_err(|_|invalid("Launcher release check could not finish"));
        let backend=backend.join().map_err(|_|invalid("Backend release check could not finish"));
        check(cancel)?;
        let (mut view,targets)=runtime?;
        let (row,launcher_target)=launcher?;
        view["items"].as_array_mut().unwrap().push(row);
        if let Some(target)=launcher_target {
            view["launcherReview"]=target.wire();view["nativeApplySupported"]=true.into();
        }
        let (row,backend)=backend?;
        view["items"][0]=row;
        if let Some(backend)=backend {
            view["backendReview"]=json!({"version":backend.version,"sdk":backend.sdk,"token":backend.token});
            view["nativeApplySupported"]=true.into();
        }
        Ok((view,targets))
    })
}
#[cfg(test)]
fn discover_with_launcher(snapshot:&Value,cancel:&AtomicBool,read_launcher:impl FnMut(&str,u64)->io::Result<Vec<u8>>)->io::Result<(Value,Vec<ApprovedRelease>)> {
    let (mut plan,targets)=discover_base(snapshot,cancel)?;
    plan["items"].as_array_mut().unwrap().push(crate::core_launcher_release::plan_row(env!("CARGO_PKG_VERSION"),read_launcher));
    Ok((plan,targets))
}
fn discover_base(snapshot:&Value,cancel:&AtomicBool)->io::Result<(Value,Vec<ApprovedRelease>)> {
    check(cancel)?;
    let mut items = vec![
        json!({"id":"backend","component":"backend","label":"Nexus backend","state":"deferred","reason":"No verified update channel is configured for Nexus backend. Electron backend packages are not compatible replacements."}),
    ];
    let sdk=fs::metadata("/proc/self").and_then(|m|crate::core_account::sdk_version(std::os::unix::fs::MetadataExt::uid(&m))).ok();
    if let Some(version)=&sdk {items[0]["currentVersion"]=json!(version);}
    else {items[0]["reason"]=json!("The pinned SDK package or version could not be verified. No backend replacement is allowed.");}
    let mut targets=Vec::new();
    match crate::core_runtime::configured_root(snapshot) {
        Ok(root)
            if root.canonicalize().ok().as_deref() == Some(root.as_path())
                && fs::metadata(&root).is_ok_and(|m| m.is_dir()) =>
        {
            for id in ["nexus", "nexus-cachyos"] {
                check(cancel)?;
                let (row,target)=family(&root,id,cancel,sdk.as_deref(),|url,max|fetch(url,max,cancel));
                items.push(row);targets.extend(target);
            }
        }
        _ => {
            for id in ["nexus", "nexus-cachyos"] {
                items.push(json!({"id":format!("runtime-{id}"),"component":"runtime","label":if id=="nexus"{"Standard runtime"}else{"CachyOS runtime"},"state":"deferred","reason":"Choose an existing, unambiguous runtime folder before checking its recorded release channel."}));
            }
        }
    }
    check(cancel)?;
    Ok((json!({"id":nonce()?,"createdAt":chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).to_rfc3339(),"nativeApplySupported":!targets.is_empty(),"items":items}),targets))
}
fn backend_committed(result:&io::Result<Value>)->bool {
    result.as_ref().is_ok_and(|report|report["items"].as_array().is_some_and(|rows|
        rows.iter().any(|row|row["id"]=="backend" && row["committed"]==true)))
}

enum CheckKind {
    Batch,
    BackendPlan,
    Runtime(Review),
    Backend,
    BackendDownload,
}
struct Job {
    request: String,
    root: Option<PathBuf>,
    kind: CheckKind,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<io::Result<(Value,Vec<ApprovedRelease>)>>>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            // Batch discovery has no subprocess or persistent writes. A
            // closing launcher need not wait for a failed metadata connection.
            if !matches!(self.kind,CheckKind::Batch | CheckKind::BackendPlan) {let _=worker.join();}
        }
    }
}
pub(crate) const RUNTIME_UPDATE_MAX_AGE: Duration = Duration::from_secs(300);

struct RuntimeUpdateReview {
    approval: ApprovedRelease,
    at: std::time::Instant,
    view: Value,
}

#[derive(Default)]
pub(crate) struct Planner {
    job: Option<Job>,
    last: Option<(Option<PathBuf>, Value)>,
    reviews: std::collections::BTreeMap<&'static str, Value>,
    policies: std::collections::BTreeMap<&'static str, (Review,Option<String>)>,
    runtime_updates: std::collections::BTreeMap<&'static str, RuntimeUpdateReview>,
    batch:batch::State,
    backend_review:Option<(String,std::time::Instant)>,
    backend_plan:Option<(std::time::Instant,Value)>,
    backend_batch:batch::State,
}
impl Planner {
    pub fn busy(&self) -> bool {
        self.job.is_some() || self.applying()
    }
    pub fn applying(&self)->bool {self.batch.running() || self.backend_batch.running()}
    pub fn cancel_owned(&self) {
        self.batch.cancel();self.backend_batch.cancel();
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Release);
        }
    }
    pub fn drop_discovery(&mut self) {
        if self.job.as_ref().is_some_and(|job|matches!(job.kind,CheckKind::Batch|CheckKind::BackendPlan)) {self.job.take();}
    }
    pub fn status(&self, snapshot: &Value) -> Value {
        let root = crate::core_runtime::configured_root(snapshot).ok();
        let plan = self
            .last
            .as_ref()
            .filter(|(context,_)| *context==root)
            .map(|(_, plan)| plan);
        let mut view=json!({"running":self.busy(),"applying":self.applying()});
        if let Some(plan)=plan {
            view["plan"]=plan.clone();self.batch.project(&mut view);
        }
        if let Some((at,plan))=&self.backend_plan {
            // Preserve a running operation's progress after its approval window.
            if at.elapsed()<Duration::from_secs(300) || self.backend_batch.running() {
                let mut backend=json!({"plan":plan});self.backend_batch.project(&mut backend);
                view["backend"]=backend;
            }
        }
        view
    }
    pub fn start(&mut self, request: &str, snapshot: &Value) -> io::Result<()> {
        if self.busy() {
            return Err(invalid("A component update check is already running"));
        }
        let snapshot = snapshot.clone();
        let root = crate::core_runtime::configured_root(&snapshot).ok();
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let worker = std::thread::Builder::new()
            .name("nexus-component-check".into())
            .spawn(move || discover(&snapshot, &signal))?;
        self.clear_batch_plan();
        self.job = Some(Job {
            request: request.into(),
            root,
            kind:CheckKind::Batch,
            cancel,
            worker: Some(worker),
        });
        Ok(())
    }
    pub fn start_backend_plan(&mut self,request:&str)->io::Result<()> {
        if self.busy(){return Err(invalid("A component update check is already running"));}
        let cancel=Arc::new(AtomicBool::new(false));let signal=cancel.clone();
        let worker=std::thread::Builder::new().name("nexus-backend-update-check".into()).spawn(move|| {
            use std::os::unix::fs::MetadataExt;
            let current=fs::metadata("/proc/self").and_then(|m|crate::core_account::backend_version(m.uid())).ok();
            backend_only_plan(current,&signal,|url,limit|fetch(url,limit,&signal))
        })?;
        self.backend_plan=None;self.backend_batch.reset(Vec::new());
        self.job=Some(Job{request:request.into(),root:None,kind:CheckKind::BackendPlan,cancel,worker:Some(worker)});
        Ok(())
    }

    pub fn start_backend_check(&mut self, request: &str) -> io::Result<()> {
        if self.busy() { return Err(invalid("A component update check is already running")); }
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let worker = std::thread::Builder::new().name("nexus-sdk-check".into()).spawn(move || {
            use std::os::unix::fs::MetadataExt;
            check(&signal)?;
            let mut result = crate::core_account::sdk_package_check(fs::metadata("/proc/self")?.uid());
            result["release"] = crate::core_backend_release::discover(env!("CARGO_PKG_VERSION"), |url,limit|fetch(url,limit,&signal))
                .unwrap_or_else(|_|json!({"state":"unverified"}));
            check(&signal)?;
            Ok((result, Vec::new()))
        })?;
        self.backend_review=None;
        self.job = Some(Job { request: request.into(), root: None, kind: CheckKind::Backend, cancel, worker: Some(worker) });
        Ok(())
    }
    pub fn start_backend_download(&mut self,request:&str,args:&[Value])->io::Result<()> {
        if self.busy() {return Err(invalid("A component operation is already running"));}
        let [review]=args else {return Err(invalid("Review the native backend release before downloading"));};
        let Some((expected,until))=self.backend_review.as_ref() else {return Err(invalid("Check the native backend release first"));};
        if review.as_str()!=Some(expected.as_str()) || std::time::Instant::now()>=*until {
            return Err(invalid("The reviewed backend release expired or changed. Check again."));
        }
        let expected=expected.clone();let cancel=Arc::new(AtomicBool::new(false));let signal=cancel.clone();
        let worker=std::thread::Builder::new().name("nexus-backend-verify-download".into()).spawn(move||{
            crate::core_backend_release::verify_download(&expected,&signal).map(|result|(result,Vec::new()))
        })?;
        self.backend_review=None;
        self.job=Some(Job{request:request.into(),root:None,kind:CheckKind::BackendDownload,cancel,worker:Some(worker)});
        Ok(())
    }
    pub fn start_review(&mut self,request:&str,snapshot:&Value,args:&[Value])->io::Result<()> {
        if self.busy() {return Err(invalid("A component update check is already running"));}
        let policy=Review::parse(args)?;
        let root=crate::core_runtime::configured_root(snapshot).ok();
        let captured=root.clone();let cancel=Arc::new(AtomicBool::new(false));let signal=cancel.clone();
        let worker=std::thread::Builder::new().name("nexus-runtime-release-check".into()).spawn(move||{
            use std::os::unix::fs::MetadataExt;
            let backend=crate::core_account::sdk_version(fs::metadata("/proc/self")?.uid()).ok();
            checked_runtime_review(policy,captured.as_deref(),backend.as_deref(),&signal,|url,max|fetch(url,max,&signal))
        })?;
        self.reviews.remove(policy.family);self.policies.remove(policy.family);self.runtime_updates.remove(policy.family);
        self.job=Some(Job{request:request.into(),root,kind:CheckKind::Runtime(policy),cancel,worker:Some(worker)});
        Ok(())
    }
    pub fn reviews(&self)->Value {
        let mut view = json!(self.reviews);
        for (&family, update) in &self.runtime_updates { view[family] = update.view.clone(); }
        view
    }
    pub fn clear_reviews(&mut self) {self.reviews.clear();self.policies.clear();self.runtime_updates.clear();}
    pub fn clear_batch_plan(&mut self) {
        // Explicit backend checks are independent of the runtime folder and
        // batch. A Backend offer derived from the discarded batch is not.
        if self.last.as_ref().and_then(|(_,plan)|plan["id"].as_str()).is_some_and(|id|
            self.backend_plan.as_ref().is_some_and(|(_,plan)|plan["id"].as_str()==Some(format!("{id}-backend").as_str()))) {
            self.backend_plan=None;
            self.backend_batch.reset(Vec::new());
        }
        self.last = None;
        self.batch.reset(Vec::new());
        self.runtime_updates.clear();
    }
    pub(crate) fn approve_release(&self,snapshot:&Value,family:&str,expected:&str)->io::Result<ApprovedRelease> {
        if self.busy() {return Err(invalid("Wait for the active runtime check"));}
        let ((policy,active_pointer),review)=self.policies.get(family).zip(self.reviews.get(family)).ok_or_else(||invalid("Check this published runtime first"))?;
        let root=crate::core_runtime::configured_root(snapshot)?;
        let candidate=&review["available"];
        if review["runtimeRoot"].as_str()!=root.to_str() || review["compatible"]!=true || review["updateAvailable"]!=true
            || !hex(&candidate["candidateSha256"]) || candidate["candidateSha256"]!=expected {
            return Err(invalid("The approved runtime release or folder changed. Check the release again."));
        }
        let pointer = review_pointer(Some(&root), family)?;
        if pointer.as_ref().is_some_and(|(_, value)| value["local"] != true) {
            return Err(invalid("Review and confirm the installed runtime update before applying it."));
        }
        if pointer.as_ref().map(|(bytes, _)| pointer_digest(bytes)).as_ref() != active_pointer.as_ref() {
            return Err(stale("The selected runtime changed. Check the release again."));
        }
        Ok(ApprovedRelease{family:policy.family,allow_prerelease:policy.allow_prerelease,root,
            candidate_sha256:expected.into(),tag:candidate["version"].as_str().ok_or_else(||invalid("Missing approved release tag"))?.into(),
            prerelease:candidate["channel"]=="prerelease",active_pointer:active_pointer.clone(),exact_channel:None})
    }
    pub(crate) fn approve_install(&self,snapshot:&Value,args:&[Value])->io::Result<ApprovedRelease> {
        let (family, digest, options, plan_id) = match args {
            [family, digest, options] => (family, digest, options, None),
            [family, digest, options, Value::String(plan_id)] => (family, digest, options, Some(plan_id.as_str())),
            _ => return Err(invalid("Choose one reviewed runtime release")),
        };
        let policy=Review::parse(&[family.clone(),options.clone()])?;
        if let Some(plan_id) = plan_id {
            if self.busy() {return Err(invalid("Wait for the active runtime check"));}
            let changed = || stale("The reviewed runtime update changed or expired. Check again.");
            let review = self.runtime_updates.get(policy.family).ok_or_else(changed)?;
            let approval = &review.approval;
            let root = crate::core_runtime::configured_root(snapshot)?;
            if review.at.elapsed() >= RUNTIME_UPDATE_MAX_AGE || review.view["planId"].as_str() != Some(plan_id)
                || digest.as_str() != Some(approval.candidate_sha256.as_str()) || approval.root() != root.as_path()
                || approval.exact_channel != Some(policy.allow_prerelease) {
                return Err(changed());
            }
            let pointer = review_pointer(Some(&root), policy.family)?;
            if !approval.matches_pointer(pointer.as_ref().map(|(bytes, _)| bytes.as_slice())) {
                return Err(changed());
            }
            return Ok(approval.clone());
        }
        if !hex(digest) || self.policies.get(policy.family).is_none_or(|(recorded,_)|*recorded!=policy) {
            return Err(invalid("Check this published runtime again before installing"));
        }
        self.approve_release(snapshot,policy.family,digest.as_str().unwrap())
    }
    pub(crate) fn refresh_review_compatibility(&mut self) {
        use std::os::unix::fs::MetadataExt;
        let sdk=fs::metadata("/proc/self").and_then(|m|crate::core_account::sdk_version(m.uid())).ok();
        for review in self.reviews.values_mut() {review_compatibility(review,sdk.as_deref());}
    }
    fn record_review(&mut self,policy:Review,root:Option<&Path>,plan:&mut Value) {
        plan["runtimeRoot"]=json!(root);
        let stamp=plan.as_object_mut().and_then(|plan|plan.remove("activePointerSha256")).and_then(|v|v.as_str().map(str::to_owned));
        self.reviews.insert(policy.family,plan.clone());
        self.policies.insert(policy.family,(policy,stamp));
    }
    fn record_initial_runtime_reviews(&mut self,root:Option<&Path>,plan:&mut Value) {
        let Some(Value::Object(mut reviews))=plan.as_object_mut().and_then(|plan|plan.remove("initialRuntimeReviews")) else {return;};
        for (family,_) in RUNTIME_FAMILIES {
            if let Some(mut review)=reviews.remove(family) {
                self.record_review(Review{family,allow_prerelease:false},root,&mut review);
            }
        }
        self.refresh_review_compatibility();
    }
    fn record_runtime_updates(&mut self, root:Option<&Path>,plan: &Value, targets: &[ApprovedRelease]) {
        // Keep the exact channel and installed-pointer binding discovered for each family.
        self.runtime_updates.clear();
        let (Some(root),Some(items)) = (root,plan["items"].as_array()) else { return; };
        for (family,_) in RUNTIME_FAMILIES {
            let id=format!("runtime-{family}");
            let Some(row)=items.iter().find(|row|row["id"]==id && row["component"]=="runtime"
                && row["currentVersion"].is_string() && matches!(row["state"].as_str(),Some("deferred"|"unchanged"))) else {continue;};
            // Read-only card state, not an install approval. Missing optional
            // families retain their independent first-install review.
            let mut view=installed_review_view(family,root,row,None);
            // Incompatible targets are visible but have no policy or approval
            // and cannot pass either path of approve_install.
            view["planId"]=plan["id"].clone();
            view["createdAt"]=plan["createdAt"].clone();
            self.policies.remove(family);
            self.reviews.insert(family,view);
        }
        for approval in targets.iter().filter(|target| target.requires_installed_build()) {
            let id = format!("runtime-{}", approval.family);
            let Some(row) = items.iter().find(|row| row["id"] == id && row["state"] == "ready") else { continue; };
            let mut view = installed_review_view(approval.family, approval.root(), row, Some(approval));
            view["planId"] = plan["id"].clone();
            view["createdAt"] = plan["createdAt"].clone();
            self.record_runtime_update(approval.clone(), view);
        }
    }
    fn record_runtime_update(&mut self, approval: ApprovedRelease, view: Value) {
        let family = approval.family;
        self.reviews.remove(family);
        self.policies.remove(family);
        self.runtime_updates.insert(family, RuntimeUpdateReview { approval, at: std::time::Instant::now(), view });
    }
    #[cfg(test)]
    pub(crate) fn review_fixture(&mut self,snapshot:&Value,args:&[Value],
        read:impl FnMut(&str,u64)->io::Result<Vec<u8>>)->io::Result<Value> {
        let policy=Review::parse(args)?;
        let root=crate::core_runtime::configured_root(snapshot).ok();
        let (mut result, targets) = checked_runtime_review(policy, root.as_deref(), Some("0.2.15"), &AtomicBool::new(false), read)?;
        if let Some(target) = targets.into_iter().next() { self.record_runtime_update(target, result.clone()); }
        else { self.record_review(policy, root.as_deref(), &mut result); }
        Ok(result)
    }
    pub fn start_batch(&mut self,profile:&Path,request:&str,snapshot:&Value,args:&[Value],retry:bool)->io::Result<()> {
        if self.busy() {return Err(invalid("A component operation is already running"));}
        if let Some((at,plan))=self.backend_plan.as_ref().filter(|(_,plan)|args.first()==plan.get("id")) {
            if at.elapsed()>=Duration::from_secs(300){return Err(stale("The backend update check expired. Check again."));}
            return self.backend_batch.start(profile,request,plan,args,retry);
        }
        let (context,plan)=self.last.as_ref().ok_or_else(||invalid("The component update plan is stale. Check again."))?;
        if crate::core_runtime::configured_root(snapshot).ok().as_ref()!=context.as_ref() {
            return Err(stale("The component update folder changed. Check again."));
        }
        if !retry && plan["createdAt"].as_str().is_some_and(|at|chrono::DateTime::parse_from_rfc3339(at).ok()
            .is_none_or(|at|!(0..RUNTIME_UPDATE_MAX_AGE.as_secs() as i64)
                .contains(&chrono::Utc::now().signed_duration_since(at).num_seconds()))) {
            return Err(stale("The component update check expired. Check again."));
        }
        self.batch.start(profile,request,plan,args,retry)?;
        self.runtime_updates.clear();
        Ok(())
    }
    pub fn poll_batch(&mut self)->Option<(String,io::Result<Value>)> {
        if let Some(result)=self.batch.poll() {
            if backend_committed(&result.1){self.backend_plan=None;self.backend_batch.reset(Vec::new());}
            return Some(result);
        }
        let result=self.backend_batch.poll()?;
        // A general plan can contain stale backend/runtime dependencies after
        // the backend pointer changes. A check alone must not discard it.
        if backend_committed(&result.1){self.clear_batch_plan();}
        Some(result)
    }
    pub fn ready(&self) -> bool {
        self.job
            .as_ref()
            .and_then(|j| j.worker.as_ref())
            .is_some_and(|w| w.is_finished())
    }
    pub fn poll(&mut self, current: &Value) -> Option<(String, io::Result<Value>)> {
        if !self.ready() {
            return None;
        }
        let mut job = self.job.take().unwrap();
        let mut result = job
            .worker
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| Err(invalid("Component update check worker failed")));
        if !matches!(job.kind, CheckKind::Backend | CheckKind::BackendDownload | CheckKind::BackendPlan) && crate::core_runtime::configured_root(current).ok() != job.root {
            result = Err(invalid(
                "The component update context changed. Check again.",
            ));
        }
        let result=result.map(|(mut plan,targets)| {
            match job.kind {
                CheckKind::Runtime(policy) => {
                    if let Some(target) = targets.into_iter().next() {
                        self.record_runtime_update(target, plan.clone());
                    } else {
                        use std::os::unix::fs::MetadataExt;
                        let sdk=fs::metadata("/proc/self").and_then(|m|crate::core_account::sdk_version(m.uid())).ok();
                        review_compatibility(&mut plan,sdk.as_deref());
                        self.record_review(policy, job.root.as_deref(), &mut plan);
                    }
                }
                CheckKind::Batch => {
                    plan["createdAt"]=chrono::Utc::now().to_rfc3339().into();
                    self.record_initial_runtime_reviews(job.root.as_deref(),&mut plan);
                    self.record_runtime_updates(job.root.as_deref(),&plan, &targets);
                    // A failed/unavailable Backend discovery in the batch
                    // cannot erase a separate, still-live manual review.
                    if let Some(backend)=backend_from_batch(&plan) {
                        self.backend_plan=Some((std::time::Instant::now(),backend));
                        self.backend_batch.reset(Vec::new());
                    }
                    self.last = Some((job.root.clone(),plan.clone()));
                    self.batch.reset(targets);
                }
                CheckKind::BackendPlan => {
                    self.backend_plan=Some((std::time::Instant::now(),plan.clone()));
                    self.backend_batch.reset(Vec::new());
                }
                CheckKind::Backend => {
                    let release=&plan["release"];
                    self.backend_review=release["review"].as_str().filter(|v|release["launcherCompatible"]==true && crate::core_backend_release::hex(v,64))
                        .map(|v|(v.to_owned(),std::time::Instant::now()+Duration::from_secs(300)));
                }
                CheckKind::BackendDownload => (),
            }
            plan
        });
        Some((job.request.clone(),result))
    }
}
#[cfg(test)]
#[path = "core_components_tests.rs"]
mod tests;
