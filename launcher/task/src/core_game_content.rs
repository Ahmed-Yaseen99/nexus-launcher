//! Account-bound related-content browsing for a saved installation.
//! No download, license grant, registry write or content mutation is performed.
use crate::core::{directory, invalid, profile_directory, snapshot};
use serde_json::{json, Value};
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
};
pub(crate) const METHODS: &[&str] = &["game-content"];
pub(crate) const TRANSFER_BUSY: &str = "GAME_CONTENT_TRANSFER_BUSY";
pub(crate) const INSTALL_ACTIVE: &str = "ownedInstallActive";
fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Content discovery cancelled",
        ))
    } else {
        Ok(())
    }
}
fn game(profile: &Path, id: &str) -> io::Result<Value> {
    let data = snapshot(profile)?;
    let rows = data["games"]
        .as_array()
        .ok_or_else(|| invalid("Game library is unavailable"))?;
    rows.iter()
        .find(|g| {
            g["id"] == id
                && g["installState"] == "ready"
                && g["storeId"]
                    .as_str()
                    .is_some_and(crate::core_entitlements::product_id)
        })
        .cloned()
        .ok_or_else(|| invalid("Choose a saved installed Store game"))
}
fn signature(game: &Value) -> Value {
    let mut result = json!({});
    for key in [
        "id",
        "path",
        "origin",
        "storeId",
        "importIdentity",
        "library",
        "installedVersion",
        "executable",
        "importedRuntimeContext",
    ] {
        result[key] = game[key].clone();
    }
    result
}
/// The journal stores the sealed parent identity, never a UI-supplied path.
pub(crate) fn queued_target(profile:&Path,id:&str)->io::Result<(String,bool)> {
    let saved=game(profile,id)?;
    if saved["origin"]=="import" {
        return Ok((crate::core_import_content::queued_target(profile,id)?,true));
    }
    use sha2::{Digest,Sha256};
    let owner=fs::metadata("/proc/self")?.uid();
    let lease=profile_directory(profile,owner)?;
    let (receipt,base)=crate::core_install_state::parent_game(&lease,owner,id)?;
    let (_,path)=crate::core_play::game_path(profile,&saved)?;
    let location=crate::core_game_libraries::recorded(profile,&lease,owner,&receipt["library"])?;
    if !location.path.to_str().is_some_and(|s|s.len()<190&&!s.contains(';')) || !crate::core_package_plan::content_id(receipt["content"].as_str().unwrap_or("")) {
        return Err(invalid("This game's library or original package cannot bind a separate add-on"));
    }
    let m=base.metadata()?;
    let receipt_stamp=crate::core_install_state::receipt_version(&lease,owner,id)?;
    let binding=json!(["native-content-parent",id,path,m.dev(),m.ino(),receipt_stamp,signature(&saved)]);
    Ok((format!("{:x}",Sha256::digest(binding.to_string().as_bytes())),false))
}

fn read(
    profile: &Path,
    saved: &Value,
    configured: &str,
    cancel: Arc<AtomicBool>,
) -> io::Result<VerifiedPlan> {
    check(&cancel)?;
    let owner = fs::metadata("/proc/self")?.uid();
    let id = saved["id"]
        .as_str()
        .ok_or_else(|| invalid("Missing game identity"))?;
    let target=queued_target(profile,id).ok();
    let (_, path) = crate::core_play::game_path(profile, saved)?;
    let dir = directory(&path)?;
    let before = dir.metadata()?;
    if before.uid() != owner || before.mode() & 0o022 != 0 || path.canonicalize()? != path {
        return Err(invalid("The saved game directory is unsafe"));
    }
    let base =
        crate::core_content_files::base_metadata(&dir, owner, saved["storeId"].as_str().unwrap())?;
    let installed = if saved["origin"] == "import" {
        crate::core_legacy_content::roots(saved)?.products
    } else {
        let profile_dir = profile_directory(profile, owner)?;
        crate::core_install_state::content_products(profile, &profile_dir, owner, id)?
    };
    let market = crate::core_entitlements::effective_market(configured)
        .ok_or_else(|| invalid("Choose a Store market before checking content"))?;
    let proof = crate::core_entitlements::library_proof(profile, &market).map_err(|_| {
        invalid(
            "Current account licenses could not be verified. No content was installed or unlocked.",
        )
    })?;
    check(&cancel)?;
    let discovery = crate::core_content_catalog::discover_content(
        &base,
        saved["offerProductId"].as_str(),
        &installed,
        &proof,
        cancel.clone(),
    )?;
    check(&cancel)?;
    // Network discovery can outlive the initial entitlement snapshot. Re-query the
    // real SDK, never turn bundle membership into a grant or reuse expired rights.
    let current = crate::core_entitlements::library_proof(profile, &market)
        .map_err(|_| invalid("The account license check could not be refreshed"))?;
    check(&cancel)?;
    let mut items = discovery.items(&current, &installed)?;
    let target=target.filter(|key|queued_target(profile,id).as_ref().ok()==Some(key));
    let install_supported=target.is_some()&&current.entries.get(saved["storeId"].as_str().unwrap()).is_some_and(|(kind,until)|matches!(*kind,"owned"|"gamepass")&&*until>chrono::Utc::now());
    for item in &mut items{if install_supported&&item["status"]=="available"&&matches!(item["access"].as_str(),Some("owned"|"gamepass")){item["installable"]=json!(true);item["note"]=json!("A unique related PC package and current account licenses were verified. Install-time licensing is checked again.");}}

    let latest = game(profile, id)?;
    let info = fs::symlink_metadata(&path)?;
    let current_market = crate::core_entitlements::effective_market(
        snapshot(profile)?["settings"]["market"]
            .as_str()
            .unwrap_or("neutral"),
    );
    if signature(&latest) != signature(saved)
        || !info.is_dir()
        || (info.dev(), info.ino()) != (before.dev(), before.ino())
        || path.canonicalize()? != path
        || crate::core_content_files::base_metadata(
            &dir,
            owner,
            saved["storeId"].as_str().unwrap(),
        )? != base
        || current_market.as_deref() != Some(market.as_str())
    {
        return Err(invalid(
            "The game or Store context changed. Refresh content.",
        ));
    }
    check(&cancel)?;
    let plan = json!({"gameId":id,"checkedAt":current.checked_at,"expiresAtMs":current.expiry.timestamp_millis(),"runtimeSupported":install_supported,"runtimeReason":if install_supported{Value::Null}else{json!("This installation has no verified content binding or base access. Existing files were kept; no license was unlocked.")},"items":items});
    Ok(VerifiedPlan{owner:current.account,market,plan,target:target.map(|(key,_)|key)})
}
pub(crate) struct VerifiedPlan {
    pub owner:String,
    market:String,
    pub plan:Value,
    target:Option<String>,
}
impl VerifiedPlan {
    fn current(&self,profile:&Path,id:&str,configured:&str,owner:&str)->bool {
        self.owner==owner && self.plan["gameId"]==id
            && crate::core_entitlements::effective_market(configured).as_deref()==Some(self.market.as_str())
            && self.plan["expiresAtMs"].as_i64().is_some_and(|until|until>chrono::Utc::now().timestamp_millis())
            && self.target.as_ref().is_some_and(|key|queued_target(profile,id).is_ok_and(|(current,_)|current==*key))
    }
    pub(crate) fn package(&self,product:&str)->Option<(&str,&str)> {
        if self.plan["runtimeSupported"]!=true {return None;}
        let item=self.plan["items"].as_array()?.iter().find(|item|item["productId"]==product)?;
        if item["installable"]!=true || item["status"]!="available" || !matches!(item["access"].as_str(),Some("owned"|"gamepass")) {return None;}
        Some((self.target.as_deref()?,item["contentId"].as_str().filter(|id|crate::core_package_plan::content_id(id))?))
    }
}
struct Job {
    id: String,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<io::Result<VerifiedPlan>>>,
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
    cache: Option<VerifiedPlan>,
}
impl Service {
    pub fn remember(&mut self,plan:VerifiedPlan) {self.cache=Some(plan);}
    pub fn cached(&self,profile:&Path,id:&str,configured:&str,owner:&str)->Option<&VerifiedPlan> {
        self.cache.as_ref().filter(|plan|plan.current(profile,id,configured,owner))
    }
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }
    pub fn cancel_owned(&self) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Release);
        }
    }
    pub fn start(
        &mut self,
        profile: &Path,
        request: &str,
        id: &str,
        configured: &str,
    ) -> io::Result<()> {
        if self.busy() {
            return Err(invalid("A related-content lookup is already running"));
        }
        let saved = game(profile, id)?;
        let profile = PathBuf::from(profile);
        let market = configured.to_owned();
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let worker = std::thread::Builder::new()
            .name("nexus-game-content".into())
            .spawn(move || read(&profile, &saved, &market, signal))?;
        self.job = Some(Job {
            id: request.into(),
            cancel,
            worker: Some(worker),
        });
        Ok(())
    }
    pub fn poll(&mut self) -> Option<(String, io::Result<VerifiedPlan>)> {
        if !self
            .job
            .as_ref()
            .and_then(|j| j.worker.as_ref())
            .is_some_and(|w| w.is_finished())
        {
            return None;
        }
        let mut job = self.job.take().unwrap();
        let result = job
            .worker
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| Err(invalid("Related-content lookup failed")));
        Some((job.id.clone(), result))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn content_cached_plan_only_offers_the_exact_verified_package() {
        let mut plan=VerifiedPlan{owner:"original".into(),market:"CZ".into(),target:Some("a".repeat(64)),
            plan:json!({"gameId":"parent","runtimeSupported":true,"items":[
                {"productId":"AAA000000002","status":"available","access":"owned","installable":true,
                 "contentId":"12345678-1234-abcd-9876-123456789abc"},
                {"productId":"AAA000000003","status":"available","access":"other","installable":true,
                 "contentId":"12345678-1234-abcd-9876-123456789abc"}]})};
        assert_eq!(plan.package("AAA000000002"),Some(("a".repeat(64).as_str(),"12345678-1234-abcd-9876-123456789abc")));
        assert!(plan.package("AAA000000003").is_none());
        assert!(!plan.current(Path::new("/not-a-profile"),"parent","CZ","other"));
        assert!(!plan.current(Path::new("/not-a-profile"),"parent","US","original"));
        plan.plan["items"][0]["contentId"]="invalid".into();
        assert!(plan.package("AAA000000002").is_none());
    }

    #[test]
    fn content_saved_identity_signature_ignores_presentation_but_not_package_binding() {
        let value = json!({"id":"saved","path":"/fixture/game","storeId":"AAA000000001","title":"Before","importIdentity":"first"});
        let mut changed = value.clone();
        changed["title"] = json!("After");
        assert_eq!(signature(&value), signature(&changed));
        changed["importIdentity"] = json!("other");
        assert_ne!(signature(&value), signature(&changed));
    }
    #[test]
    fn content_base_manifest_bounds_relationships_and_matches_saved_store() {
        use std::os::unix::fs::DirBuilderExt;
        let slot = tempfile::Builder::new()
            .prefix("content-base-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let path = slot.path().join("game");
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let file = path.join("MicrosoftGame.config");
        let body="<Game><Identity Name=\"Fixture.Base\" Publisher=\"CN=Fixture\" Version=\"1.0.0.0\"/><StoreId>AAA000000001</StoreId><RelatedProducts><RelatedProduct>BBB000000002</RelatedProduct></RelatedProducts></Game>";
        fs::write(&file, body).unwrap();
        let dir = directory(&path).unwrap();
        let owner = dir.metadata().unwrap().uid();
        let base = crate::core_content_files::base_metadata(&dir, owner, "AAA000000001").unwrap();
        assert_eq!(base["related"], json!(["BBB000000002"]));
        assert!(crate::core_content_files::base_metadata(&dir, owner, "CCC000000003").is_err());
        fs::write(file, body.replace("</Game>", "<RelatedProducts/></Game>")).unwrap();
        assert!(crate::core_content_files::base_metadata(&dir, owner, "AAA000000001").is_err());
    }
}
