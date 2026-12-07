//! A selectable install preview requires current offer and base licenses. No reservation.
use super::{access_error, descend, profile_directory, read_state, RpcError, StoreReadScope};
use crate::{
    core_account,
    core_entitlements::{self as rights, LibraryProof, VerifyError},
    core_market, core_package_plan,
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{
    collections::VecDeque,
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const DENIED: RpcError = (
    "INSTALL_ACCESS_REQUIRED",
    "This installation needs a current Store license for the offer and its selected base game.",
    false,
);
const STALE: RpcError = (
    "STALE",
    "The Store account or market changed. Try again.",
    true,
);
const UNSAFE: RpcError = (
    "INSTALL_TARGET_UNAVAILABLE",
    "The private installation folder is unavailable.",
    false,
);
const RESOLVER: RpcError = (
    "PACKAGE_LOOKUP_FAILED",
    "Store packages could not be resolved. Try again later.",
    true,
);
const PROFILE_BUSY: RpcError = ("PROFILE_BUSY", "The private launcher profile is busy.", true);
const OBSERVE_LICENSE_BUSY: RpcError = (
    "PROFILE_BUSY",
    "Store licenses cannot be checked right now. Try again, or finish the active game or download first.",
    true,
);

pub(super) const NEED_CURRENT_PREVIEW: RpcError = (
    "INSTALL_PLAN_REQUIRED",
    "The checked installation selection is missing or no longer current. Open the installation again.",
    true,
);

struct Entry {
    account: String,
    configured: String,
    checked: Instant,
    plan: Value,
    observed: Option<(DateTime<Utc>, StoreReadScope)>,
}

/// These are display/selection records, not reusable Steam or Store rights.
/// The dispatcher still performs the normal licensed admission under its lease.
#[derive(Default)]
pub(super) struct RecentPreviews(VecDeque<Entry>);
impl RecentPreviews {
    pub(super) fn retain_scope(&mut self, account: Option<&str>, configured: &str) {
        self.0.retain(|entry| {
            Some(entry.account.as_str()) == account
                && entry.configured == configured
                && entry.checked.elapsed() < Duration::from_secs(600)
        });
    }
    pub(super) fn remove(&mut self, offer: &str) {
        self.0.retain(|entry| entry.plan["rootProductId"] != offer);
    }
    pub(super) fn remember(&mut self, account: String, configured: &str, plan: &Value) {
        self.store(account, configured, plan, None);
    }
    fn store(&mut self, account: String, configured: &str, plan: &Value, observed: Option<(DateTime<Utc>, StoreReadScope)>) {
        self.0.retain(|entry| entry.account != account || entry.configured != configured || entry.plan["rootProductId"] != plan["rootProductId"]);
        if plan["choices"].as_array().is_none_or(Vec::is_empty) {
            return;
        }
        if self.0.len() >= 4 {
            self.0.pop_front();
        }
        self.0.push_back(Entry {
            account,
            configured: configured.into(),
            checked: Instant::now(),
            plan: plan.clone(),
            observed,
        });
    }
    fn lookup(&self, profile: &Path, offer: &str, configured: &str, account: Option<&str>) -> Option<&Value> {
        let market = rights::effective_market(configured)?;
        self.0
            .iter()
            .find(|entry| {
                Some(entry.account.as_str()) == account
                    && entry.configured == configured
                    && entry.checked.elapsed() < Duration::from_secs(600)
                    && entry.plan["rootProductId"] == offer
                    && entry.plan["market"] == market
                    && entry.observed.as_ref().is_none_or(|(expires,scope)| *expires > Utc::now() && scope.market_current(profile,configured))
            })
            .map(|entry| &entry.plan)
    }
    pub(super) fn during_play(
        &self,
        profile: &Path,
        offer: &str,
        configured: &str,
        account: Option<&str>,
    ) -> Option<Value> {
        self.lookup(profile,offer,configured,account).cloned().map(play_view)
    }
    pub(super) fn permits(&self, profile:&Path, request: &Value, configured: &str, account: &str) -> bool {
        let Some(plan) = request["productId"]
            .as_str()
            .and_then(|offer| self.lookup(profile, offer, configured, Some(account)))
        else {
            return false;
        };
        if plan["market"] != request["selectionMarket"] {
            return false;
        }
        let library = request["libraryId"].as_str().unwrap_or("default");
        if !plan["gameLibraries"]["locations"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|row| row["id"] == library && row["available"] == true)
        {
            return false;
        }
        let Some(base) = plan["choices"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["contentId"] == request["selectedContentId"])
        else {
            return false;
        };
        request["selectedAddons"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|addon| {
                base["addons"].as_array().into_iter().flatten().any(|row| {
                    row["installable"] == true
                        && row["productId"] == addon["productId"]
                        && row["contentId"] == addon["contentId"]
                })
            })
    }
}

fn play_view(mut plan:Value)->Value {
    // Capacity is rechecked at dispatch, not reserved by a selection preview.
    if let Some(object)=plan.as_object_mut() {object.remove("availableBytes");}
    if let Some(rows)=plan.get_mut("gameLibraries").and_then(|libraries|libraries.get_mut("locations")).and_then(Value::as_array_mut) {
        for row in rows {if let Some(object)=row.as_object_mut() {object.remove("availableBytes");}}
    }
    plan["duringPlay"]=true.into();
    plan
}

fn licensed(proof: &LibraryProof, product: &str, now: DateTime<Utc>) -> bool {
    proof.expiry > now
        && proof
            .entries
            .get(product)
            .is_some_and(|(kind, until)| matches!(*kind, "owned" | "gamepass") && *until > now)
}

fn select(
    plan: &mut Value,
    proof: &LibraryProof,
    offer: &str,
    now: DateTime<Utc>,
    members: &std::collections::HashMap<String,crate::core_library::bundles::Member>,
) -> Result<bool, RpcError> {
    if plan["rootProductId"].as_str() != Some(offer)
        || plan["market"].as_str() != Some(&proof.market)
    {
        return Err(STALE);
    }
    if proof.expiry <= now {
        return Err(STALE);
    }
    let direct = licensed(proof,offer,now);
    let bundle = |id:&str| members.get(id).is_some_and(|m| m.expiry>now && (id==offer || m.source==offer));
    if !direct && !bundle(offer) {return Err(DENIED);}
    let rows = plan["choices"].as_array_mut().ok_or(RESOLVER)?;
    let had_packages = !rows.is_empty();
    let mut verify_bundle=false;
    rows.retain(|row| row["productId"].as_str().is_some_and(|id| {
        if direct && licensed(proof,id,now) {return true;}
        if !bundle(id) {return false;}
        verify_bundle=true;
        true
    }));
    if !rows.is_empty() {
        if verify_bundle {plan["bundleLicenseCheck"]=true.into();}
        return Ok(true);
    }
    if had_packages {
        plan["unavailableReason"] =
            "No supported base game in this edition has a verified direct license.".into();
    }
    Ok(false)
}

fn target_filesystem(profile: &File, owner: u32) -> io::Result<File> {
    let games = match descend(profile.try_clone()?, Path::new("Games"), Some(owner)) {
        Ok(games) => games,
        // claim_streaming creates the missing Games directory under this exact parent.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return profile.try_clone(),
        Err(e) => return Err(e),
    };
    if games.metadata()?.mode() & 0o077 != 0 {
        return Err(super::invalid("Unsafe Games directory permissions"));
    }
    Ok(games)
}

fn capacity(dir: &File) -> Option<u64> {
    let fs = nix::sys::statvfs::fstatvfs(dir).ok()?;
    let unit = fs.fragment_size() as u64;
    let bytes = unit.checked_mul(fs.blocks_available() as u64)?;
    (unit != 0 && bytes <= (1u64 << 53) - 1).then_some(bytes)
}

fn preview_directory(profile: &Path, owner: u32) -> Result<File, RpcError> {
    let dir = profile_directory(profile, owner).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            access_error(VerifyError::NotSignedIn)
        } else {
            UNSAFE
        }
    })?;
    if dir.metadata().map_err(|_| UNSAFE)?.mode() & 0o077 != 0 {
        return Err(UNSAFE);
    }
    Ok(dir)
}

pub(super) fn read(
    profile: &Path,
    configured: &str,
    offer: &str,
) -> Result<(Value, String), RpcError> {
    let market = rights::effective_market(configured)
        .ok_or_else(|| access_error(VerifyError::MarketRequired))?;
    let owner = fs::metadata("/proc/self").map_err(|_| UNSAFE)?.uid();
    let lease = preview_directory(profile, owner)?;
    lease.try_lock().map_err(|_| PROFILE_BUSY)?;
    let binary = core_account::cli(owner).map_err(|_| RESOLVER)?;
    let proof = rights::library_proof_locked(profile, configured, &binary).map_err(access_error)?;
    let plan = build_plan(profile, offer, &proof, &lease, owner,
        || core_package_plan::resolve_pinned(offer, &market, &binary).map_err(|_| RESOLVER),
        |_| {
            let current = core_account::status(profile).map_err(|_| STALE)?;
            if current["stored"] != true || current["username"].as_str() != Some(&proof.account) {
                return Err(STALE);
            }
            rights::lease_owner(profile, &lease).map_err(|_| STALE)?;
            let state = read_state(&lease, owner).map_err(|_| STALE)?;
            if core_market::configured(Some(&lease), owner, &state["settings"]).map_err(|_| STALE)?
                != configured
            {
                return Err(STALE);
            }
            Ok(())
        })?;
    Ok((plan, proof.account))
}

fn build_plan(
    profile: &Path, offer: &str, proof: &LibraryProof, profile_dir: &File, owner: u32,
    resolve: impl FnOnce() -> Result<Value, RpcError>,
    check_current: impl Fn(bool) -> Result<(), RpcError>,
) -> Result<Value, RpcError> {
    let now=Utc::now();
    let direct=licensed(proof,offer,now);
    let member=if !direct {
        let mut members=crate::core_library::bundles::resolve(proof,&[offer],None,now,crate::core_library::catalog_metadata).map_err(|_|RESOLVER)?;
        Some(members.remove(offer).ok_or(DENIED)?)
    }else{None};
    let mut plan = resolve()?;
    let mut members=std::collections::HashMap::new();
    if let Some(member)=member {members.insert(offer.to_owned(),member);}
    else if proof.purchased_roots.contains_key(offer) {
        let missing:Vec<_>=plan["choices"].as_array().into_iter().flatten().filter_map(|r|r["productId"].as_str()).filter(|id|*id!=offer&&!licensed(proof,id,Utc::now())).take(24).collect();
        members=crate::core_library::bundles::resolve(proof,&missing,Some(offer),Utc::now(),crate::core_library::catalog_metadata).unwrap_or_default();
    }
    check_current(false)?;
    if select(&mut plan, proof, offer, Utc::now(),&members)? {
        let addon_result=if plan["bundleLicenseCheck"]==true {Ok(())} else {crate::core_content_catalog::populate(&mut plan,proof)};
        if let Err(error)=addon_result {
            plan["addonsUnavailable"] =
                "Add-on metadata could not be verified. The base game can still be installed."
                    .into();
            plan["addonsUnavailableReason"] = error
                .to_string()
                .chars()
                .filter(|c| !c.is_control())
                .take(160)
                .collect::<String>()
                .into();
            if let Some(choices) = plan["choices"].as_array_mut() {
                for row in choices {
                    row["addons"] = serde_json::json!([]);
                }
            }
        }
        let dir = target_filesystem(profile_dir, owner).map_err(|_| UNSAFE)?;
        plan["gameLibraries"] =
            crate::core_game_libraries::projection(profile, Some(profile_dir), owner)
                .map_err(|_| UNSAFE)?;
        plan["targetRoot"] = serde_json::json!(profile.join("Games"));
        if let Some(bytes) = capacity(&dir) {
            plan["availableBytes"] = bytes.into();
        }
    }
    check_current(true)?;
    select(&mut plan, proof, offer, Utc::now(),&members)?;
    Ok(plan)
}

#[derive(Default)]
struct PreviewIo {
    cancelled: AtomicBool,
    helper: Mutex<()>,
}

impl PreviewIo {
    fn cancelled(&self) -> bool { self.cancelled.load(Ordering::Acquire) }

    fn check(&self) -> Result<(), RpcError> {
        if self.cancelled() { Err(STALE) } else { Ok(()) }
    }

    fn local<T>(&self, action: impl FnOnce() -> Result<T, RpcError>) -> Result<T, RpcError> {
        let _owned = self.helper.lock().map_err(|_| RESOLVER)?;
        self.check()?;
        action()
    }

    fn settle(&self) {
        self.cancelled.store(true, Ordering::Release);
        // The helper polls cancellation and reaps its child. Do not join the
        // worker here: it may be waiting on public catalog HTTP without a child.
        drop(self.helper.lock());
    }
}

struct ObservedPlan {
    value: Value,
    account: String,
    expires: DateTime<Utc>,
    scope: StoreReadScope,
}

impl ObservedPlan {
    fn publish(self, profile: &Path, configured: &str, account: Option<&str>, previews: &mut RecentPreviews, playing:bool) -> Result<Value, RpcError> {
        if account != Some(self.account.as_str()) || self.expires <= Utc::now()
            || !self.scope.market_current(profile, configured)
        {
            return Err(STALE);
        }
        previews.store(self.account,configured,&self.value,Some((self.expires,self.scope)));
        Ok(if playing {play_view(self.value)}else{self.value})
    }
}

/// A selection preview, never a proof for starting a payload writer. A job
/// admitted during Play or a transfer cannot renew credentials after it ends.
pub(super) struct ObservedPreview {
    configured: String,
    io: Arc<PreviewIo>,
    worker: Option<JoinHandle<Result<ObservedPlan, RpcError>>>,
}

impl ObservedPreview {
    pub(super) fn start(profile: &Path, configured: &str, offer: &str) -> Result<Self, RpcError> {
        let market = rights::effective_market(configured)
            .ok_or_else(|| access_error(VerifyError::MarketRequired))?;
        let (profile, worker_configured, offer) = (profile.to_owned(), configured.to_owned(), offer.to_owned());
        let io = Arc::new(PreviewIo::default());
        let worker_io = io.clone();
        let worker = thread::Builder::new().name("nexus-install-preview".into()).spawn(move || {
            observe(&profile, &worker_configured, &market, &offer, &worker_io)
        }).map_err(|_| RESOLVER)?;
        Ok(Self { configured: configured.into(), io, worker: Some(worker) })
    }

    pub(super) fn poll(&mut self, profile: &Path, configured: &str, account: Option<&str>, previews:&mut RecentPreviews, playing:bool)
        -> Option<Result<Value, RpcError>>
    {
        if !self.worker.as_ref()?.is_finished() { return None; }
        let result = self.worker.take()?.join().unwrap_or(Err(RESOLVER)).and_then(|plan| {
            if self.configured != configured { return Err(STALE); }
            plan.publish(profile, configured, account, previews, playing)
        });
        Some(result)
    }
}

impl Drop for ObservedPreview {
    fn drop(&mut self) { self.io.settle(); }
}

fn observe(profile: &Path, configured: &str, market: &str, offer: &str, io: &PreviewIo)
    -> Result<ObservedPlan, RpcError>
{
    io.check()?;
    let owner = fs::metadata("/proc/self").map_err(|_| UNSAFE)?.uid();
    let dir = preview_directory(profile, owner)?;
    let scope = StoreReadScope::capture(profile)
        .filter(StoreReadScope::committed_account).ok_or(STALE)?;
    let check_scope = || {
        io.check()?;
        rights::lease_owner(profile, &dir).map_err(|_| STALE)?;
        if !scope.market_current(profile, configured) { return Err(STALE); }
        Ok(())
    };
    check_scope()?;
    let (proof, binding) = io.local(|| {
        rights::display_proof(profile, configured, false, || io.cancelled()).map_err(|error| {
            if error == VerifyError::ProfileBusy { OBSERVE_LICENSE_BUSY } else { access_error(error) }
        })
    })?;
    let binding = binding.ok_or(STALE)?;
    let value = build_plan(profile, offer, &proof, &dir, owner, || io.local(|| {
        let binary = core_account::cli(owner).map_err(|_| RESOLVER)?;
        core_package_plan::resolve_pinned_until_cancelled(offer, market, &binary, || io.cancelled())
            .map_err(|_| RESOLVER)
    }), |final_check| {
        if final_check {
            io.local(|| {
                rights::display_account_current(profile, &proof.account, Some(&binding), || io.cancelled())
                    .then_some(()).ok_or(STALE)
            })?;
        }
        check_scope()
    })?;
    Ok(ObservedPlan { value, account: proof.account, expires: proof.expiry, scope })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const OFFER: &str = "AAA000000001";
    const BASE: &str = "AAA000000002";
    const OTHER: &str = "AAA000000003";

    #[test]
    fn fresh_preview_during_play_enqueues_only_the_checked_selection_under_a_held_lease() {
        use crate::core_install_queue::{waiting::Waiting, Selection};
        use sha2::{Digest, Sha256};
        use std::{io::Write, os::unix::fs::{DirBuilderExt, OpenOptionsExt}};

        let slot = tempfile::Builder::new().prefix("download-preview-")
            .tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = slot.path().join("service");
        let store = profile.join("portable-sdk/sdk/state/xodus/credential-profiles/native-test-profile");
        let ciphertext = store.join("ciphertext");
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&ciphertext).unwrap();
        let write_private = |path: &Path| {
            fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
                .open(path).unwrap().write_all(b"fixture ciphertext").unwrap();
        };
        for name in ["profile.marker", "identity.key", "store.lock"] { write_private(&store.join(name)); }
        let account_record = ciphertext.join(format!("rec-{:x}", Sha256::digest(
            b"nexus-portable-credentials/record/v1\0native-test-profile\0user-accounts-v2")));
        write_private(&account_record);
        core_market::save(&profile, "neutral", "CZ").unwrap();
        let owner = fs::metadata("/proc/self").unwrap().uid();
        let held = preview_directory(&profile, owner).unwrap();
        held.try_lock().unwrap();
        let content = "12345678-1234-abcd-9876-123456789abc";
        let value = json!({"rootProductId":OFFER,"market":"CZ","availableBytes":200,
            "gameLibraries":{"locations":[{"id":"default","available":true,"availableBytes":200}]},
            "choices":[{"productId":BASE,"contentId":content}]});
        let result = || {
            let scope = StoreReadScope::capture(&profile).unwrap();
            assert!(scope.committed_account());
            ObservedPlan { value: value.clone(), account: "fixture".into(),
                expires: Utc::now() + chrono::Duration::minutes(1), scope }
        };
        let mut previews=RecentPreviews::default();
        assert!(previews.during_play(&profile,OFFER,"CZ",Some("fixture")).is_none());
        let observed=result();
        let worker=thread::spawn(move || Ok(observed));
        let mut preview=ObservedPreview{configured:"CZ".into(),io:Arc::new(PreviewIo::default()),worker:Some(worker)};
        let deadline=Instant::now()+Duration::from_secs(2);
        let response=loop {
            if let Some(result)=preview.poll(&profile,"CZ",Some("fixture"),&mut previews,true) {break result.unwrap();}
            assert!(Instant::now()<deadline);
            thread::park_timeout(Duration::from_millis(1));
        };
        assert_eq!(response,play_view(value.clone()));
        assert!(response.get("availableBytes").is_none());
        let request=json!({"productId":OFFER,"selectionMarket":"CZ","selectedContentId":content,"libraryId":"default"});
        assert!(previews.permits(&profile,&request,"CZ","fixture"));
        let mut wrong=request.clone();wrong["selectedContentId"]="22345678-1234-abcd-9876-123456789abc".into();
        assert!(!previews.permits(&profile,&wrong,"CZ","fixture"));
        let mut waiting=Waiting::restore(&profile);
        waiting.attach(&profile).unwrap();
        let row=waiting.enqueue(Selection::parse(&[request.clone()],"CZ").unwrap(),"CZ","fixture",None,&[]).unwrap();
        assert_eq!(row["status"],"queued");
        assert!(row["destination"].is_null());
        assert_eq!(result().publish(&profile,"CZ",Some("fixture"),&mut previews,false),Ok(value.clone()));
        assert_eq!(result().publish(&profile,"US",Some("fixture"),&mut previews,true),Err(STALE));
        assert_eq!(result().publish(&profile,"CZ",Some("other"),&mut previews,true),Err(STALE));
        assert!(preview_directory(&profile, owner).unwrap().try_lock().is_err());
        assert!(!profile.join("Games").exists());
        assert_eq!(fs::read(&account_record).unwrap(), b"fixture ciphertext");

        let in_flight = result();
        let next = ciphertext.join("fixture-new-account-record");
        write_private(&next);
        fs::rename(next, account_record).unwrap();
        assert_eq!(in_flight.publish(&profile,"CZ",Some("fixture"),&mut previews,true),Err(STALE));
        assert!(!previews.permits(&profile,&request,"CZ","fixture"));
    }

    #[test]
    fn dropping_observed_preview_settles_local_helpers_but_not_public_work() {
        use std::sync::mpsc;
        let io = Arc::new(PreviewIo::default());
        let worker_io = io.clone();
        let (entered, entered_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let (outcome, outcome_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            worker_io.local(|| {
                entered.send(()).unwrap();
                let deadline = Instant::now() + Duration::from_secs(2);
                while !worker_io.cancelled() {
                    assert!(Instant::now() < deadline);
                    thread::park_timeout(Duration::from_millis(1));
                }
                Ok(())
            })?;
            // Model a public metadata tail parked outside the helper gate.
            release_rx.recv_timeout(Duration::from_secs(2)).map_err(|_| RESOLVER)?;
            let late_child = worker_io.local(|| -> Result<(), RpcError> { panic!("started a child after cancel") });
            outcome.send(late_child).unwrap();
            Err(STALE)
        });
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut job = ObservedPreview { configured: "CZ".into(), io, worker: Some(worker) };
        assert!(job.poll(Path::new("/unused"), "CZ", Some("fixture"), &mut RecentPreviews::default(), true).is_none());
        drop(job);
        release.send(()).unwrap();
        assert_eq!(outcome_rx.recv_timeout(Duration::from_secs(2)).unwrap(), Err(STALE));
    }

    #[test]
    fn edition_and_each_base_need_unexpired_independent_rights() {
        let now = Utc::now();
        let later = now + chrono::Duration::seconds(30);
        let mut proof = LibraryProof {
            purchased_roots:Default::default(),
            account: "fixture".into(),
            market: "CZ".into(),
            checked_at: now.to_rfc3339(),
            expiry: later,
            entries: [
                (OFFER.into(), ("owned", later)),
                (BASE.into(), ("gamepass", later)),
                (OTHER.into(), ("owned", now)),
            ]
            .into(),
        };
        let plan = || json!({"rootProductId":OFFER,"market":"CZ","choices":[{"productId":OTHER},{"productId":BASE}]});
        let mut good = plan();
        assert!(select(&mut good, &proof, OFFER, now,&Default::default()).unwrap());
        assert_eq!(good["choices"], json!([{"productId":BASE}]));
        proof.entries.remove(BASE);
        let mut none = plan();
        assert!(!select(&mut none, &proof, OFFER, now,&Default::default()).unwrap());
        assert_eq!(none["choices"], json!([]));
        assert!(none["unavailableReason"].is_string());
        assert!(none.get("targetRoot").is_none() && none.get("availableBytes").is_none());
        proof.entries.remove(OFFER);
        proof.entries.insert(BASE.into(), ("owned", later));
        assert_eq!(select(&mut plan(), &proof, OFFER, now,&Default::default()), Err(DENIED));
        proof.entries.insert(OFFER.into(), ("owned", later));
        assert_eq!(select(&mut plan(), &proof, OFFER, later,&Default::default()), Err(STALE));
        proof.market = "US".into();
        assert_eq!(select(&mut plan(), &proof, OFFER, now,&Default::default()), Err(STALE));
    }

    #[test]
    fn metro_bundle_preview_admits_only_exact_member_without_marking_it_direct() {
        let now=Utc::now();let expiry=now+chrono::Duration::seconds(30);
        let source="9PLCPC32SWLZ";let child="9NM5W1TDNQZ3";
        let p=LibraryProof{account:"fixture".into(),market:"PL".into(),checked_at:now.to_rfc3339(),expiry,
            entries:[(source.into(),("owned",expiry))].into(),purchased_roots:[(source.into(),expiry)].into()};
        let member=crate::core_library::bundles::Member{source:source.into(),expiry:expiry-chrono::Duration::seconds(1)};
        let map=[(child.into(),member)].into();
        let plan=|offer:&str|json!({"rootProductId":offer,"market":"PL","choices":[{"productId":child},{"productId":OTHER}]});
        for offer in [source,child] {
            let mut tested=plan(offer);
            assert!(select(&mut tested,&p,offer,now,&map).unwrap());
            assert_eq!(tested["bundleLicenseCheck"],true);assert_eq!(tested["choices"],json!([{"productId":child}]));
        }
        assert_eq!(select(&mut plan(OTHER),&p,OTHER,now,&map),Err(DENIED));
        assert_eq!(select(&mut plan(child),&p,child,expiry-chrono::Duration::seconds(1),&map),Err(DENIED));
        assert!(!p.entries.contains_key(child));
    }

    #[test]
    fn queue_during_play_uses_exact_recent_selection_without_touching_held_profile_data() {
        use crate::core_install_queue::{waiting::Waiting, Selection};
        use std::os::unix::fs::DirBuilderExt;
        let tmp = tempfile::Builder::new()
            .prefix("queue-during-play-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let profile = tmp.path().join("service");
        fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let owner = fs::metadata("/proc/self").unwrap().uid();
        let held = profile_directory(&profile, owner).unwrap();
        held.try_lock().unwrap();
        let protected = profile.join("inert-existing-save");
        fs::write(&protected, b"unchanged fixture").unwrap();
        let content = "12345678-1234-abcd-9876-123456789abc";
        let addon = "22345678-1234-abcd-9876-123456789abc";
        let plan = json!({"rootProductId":OFFER,"market":"CZ","availableBytes":200,
            "gameLibraries":{"locations":[{"id":"default","available":true,"availableBytes":200},{"id":"unavailable","available":false}]},
            "choices":[{"contentId":content,"productId":BASE,"addons":[{"productId":OTHER,"contentId":addon,"installable":true}]}]});
        let mut cached = RecentPreviews::default();
        assert!(cached.during_play(&profile,OFFER,"CZ",Some("fixture")).is_none());
        cached.remember("fixture".into(), "CZ", &plan);
        let ready = cached.during_play(&profile,OFFER,"CZ",Some("fixture")).unwrap();
        assert_eq!(ready["duringPlay"], true);
        assert!(ready.get("availableBytes").is_none());
        assert!(ready["gameLibraries"]["locations"][0]
            .get("availableBytes")
            .is_none());
        assert!(cached.during_play(&profile,OFFER,"US",Some("fixture")).is_none());
        assert!(cached.during_play(&profile,OFFER,"CZ",Some("other")).is_none());
        let request = json!({"productId":OFFER,"selectionMarket":"CZ","selectedContentId":content,"libraryId":"default",
            "selectedAddons":[{"productId":OTHER,"contentId":addon}]});
        assert!(cached.permits(&profile,&request,"CZ","fixture"));
        for (key, replacement) in [
            ("productId", json!(BASE)),
            ("selectedContentId", json!(addon)),
            ("libraryId", json!("unavailable")),
            (
                "selectedAddons",
                json!([{"productId":OTHER,"contentId":content}]),
            ),
        ] {
            let mut bad = request.clone();
            bad[key] = replacement;
            assert!(!cached.permits(&profile,&bad,"CZ","fixture"));
        }
        let args = [request];
        let mut waiting = Waiting::restore(&profile);
        waiting.attach(&profile).unwrap();
        let row = waiting
            .enqueue(
                Selection::parse(&args, "CZ").unwrap(),
                "CZ",
                "fixture",
                None,
                &[],
            )
            .unwrap();
        assert_eq!(row["status"], "queued");
        assert!(row["destination"].is_null());
        assert!(profile_directory(&profile, owner)
            .unwrap()
            .try_lock()
            .is_err());
        assert!(!profile.join("Games").exists());
        assert_eq!(fs::read(&protected).unwrap(), b"unchanged fixture");
        drop(waiting);
        drop(held);
        let mut restored = Waiting::restore(&profile);
        let mut rows = vec![];
        restored.project(&mut rows);
        assert_eq!(rows[0]["id"], row["id"]);
        assert_eq!(rows[0]["status"], "paused");
        assert!(restored
            .resume(
                row["id"].as_str().unwrap(),
                "CZ",
                &json!({"stored":true,"username":"other"})
            )
            .is_err());
        cached.0.front_mut().unwrap().checked = Instant::now() - Duration::from_secs(601);
        assert!(!cached.permits(&profile,&args[0],"CZ","fixture"));
    }

    #[test]
    fn only_observe_private_games_or_its_parent_when_absent() {
        use std::os::unix::fs::{symlink, DirBuilderExt};
        let tmp = tempfile::tempdir().unwrap();
        let parent = File::open(tmp.path()).unwrap();
        let owner = parent.metadata().unwrap().uid();
        let dir = target_filesystem(&parent, owner).unwrap();
        assert_eq!(
            dir.metadata().unwrap().ino(),
            parent.metadata().unwrap().ino()
        );
        let games = tmp.path().join("Games");
        assert!(!games.exists());
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), &games).unwrap();
        assert!(target_filesystem(&parent, owner).is_err());
        assert!(outside.path().read_dir().unwrap().next().is_none());
        let another = tempfile::tempdir().unwrap();
        let parent = File::open(another.path()).unwrap();
        let games = another.path().join("Games");
        fs::DirBuilder::new().mode(0o700).create(&games).unwrap();
        let dir = target_filesystem(&parent, owner).unwrap();
        assert_eq!(
            dir.metadata().unwrap().ino(),
            fs::metadata(games).unwrap().ino()
        );
        assert!(capacity(&dir).is_some());
    }
}
