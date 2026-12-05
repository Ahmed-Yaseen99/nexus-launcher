//! A selectable install preview requires current offer and base licenses. No reservation.
use super::{access_error, descend, profile_directory, read_state, RpcError};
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

pub(super) const NEED_PREVIEW_AFTER_PLAY: RpcError = (
    "INSTALL_PLAN_AFTER_PLAY",
    "Check this package after the current game closes. No recent checked selection is available.",
    true,
);

struct Entry {
    account: String,
    configured: String,
    checked: Instant,
    plan: Value,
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
        });
    }
    fn lookup(&self, offer: &str, configured: &str, account: Option<&str>) -> Option<&Value> {
        let market = rights::effective_market(configured)?;
        self.0
            .iter()
            .find(|entry| {
                Some(entry.account.as_str()) == account
                    && entry.configured == configured
                    && entry.checked.elapsed() < Duration::from_secs(600)
                    && entry.plan["rootProductId"] == offer
                    && entry.plan["market"] == market
            })
            .map(|entry| &entry.plan)
    }
    pub(super) fn during_play(
        &self,
        offer: &str,
        configured: &str,
        account: Option<&str>,
    ) -> Result<Value, RpcError> {
        let mut plan = self
            .lookup(offer, configured, account)
            .ok_or(NEED_PREVIEW_AFTER_PLAY)?
            .clone();
        // Disk capacity is not a reservation and can change during the game.
        if let Some(object) = plan.as_object_mut() {
            object.remove("availableBytes");
        }
        for row in plan["gameLibraries"]["locations"]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            if let Some(object) = row.as_object_mut() {
                object.remove("availableBytes");
            }
        }
        plan["deferredDuringPlay"] = true.into();
        Ok(plan)
    }
    pub(super) fn permits(&self, request: &Value, configured: &str, account: &str) -> bool {
        let Some(plan) = request["productId"]
            .as_str()
            .and_then(|offer| self.lookup(offer, configured, Some(account)))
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

pub(super) fn read(
    profile: &Path,
    configured: &str,
    offer: &str,
) -> Result<(Value, String), RpcError> {
    let market = rights::effective_market(configured)
        .ok_or_else(|| access_error(VerifyError::MarketRequired))?;
    let owner = fs::metadata("/proc/self").map_err(|_| UNSAFE)?.uid();
    let lease = profile_directory(profile, owner).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            access_error(VerifyError::NotSignedIn)
        } else {
            UNSAFE
        }
    })?;
    if lease.metadata().map_err(|_| UNSAFE)?.mode() & 0o077 != 0 {
        return Err(UNSAFE);
    }
    lease.try_lock().map_err(|_| {
        (
            "PROFILE_BUSY",
            "The private launcher profile is busy.",
            true,
        )
    })?;
    let binary = core_account::cli(owner).map_err(|_| RESOLVER)?;
    let proof = rights::library_proof_locked(profile, configured, &binary).map_err(access_error)?;
    let now=Utc::now();
    let direct=licensed(&proof,offer,now);
    let member=if !direct {
        let mut members=crate::core_library::bundles::resolve(&proof,&[offer],None,now,crate::core_library::catalog_metadata).map_err(|_|RESOLVER)?;
        Some(members.remove(offer).ok_or(DENIED)?)
    }else{None};
    let mut plan =
        core_package_plan::resolve_pinned(offer, &market, &binary).map_err(|_| RESOLVER)?;
    let mut members=std::collections::HashMap::new();
    if let Some(member)=member {members.insert(offer.to_owned(),member);}
    else if proof.purchased_roots.contains_key(offer) {
        let missing:Vec<_>=plan["choices"].as_array().into_iter().flatten().filter_map(|r|r["productId"].as_str()).filter(|id|*id!=offer&&!licensed(&proof,id,Utc::now())).take(24).collect();
        members=crate::core_library::bundles::resolve(&proof,&missing,Some(offer),Utc::now(),crate::core_library::catalog_metadata).unwrap_or_default();
    }
    let account = core_account::status(profile).map_err(|_| STALE)?;
    if account["stored"] != true || account["username"].as_str() != Some(&proof.account) {
        return Err(STALE);
    }
    rights::lease_owner(profile, &lease).map_err(|_| STALE)?;
    let state = read_state(&lease, owner).map_err(|_| STALE)?;
    if core_market::configured(Some(&lease), owner, &state["settings"]).map_err(|_| STALE)?
        != configured
    {
        return Err(STALE);
    }
    if select(&mut plan, &proof, offer, Utc::now(),&members)? {
        let addon_result=if plan["bundleLicenseCheck"]==true {Ok(())} else {crate::core_content_catalog::populate(&mut plan,&proof)};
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
        let dir = target_filesystem(&lease, owner).map_err(|_| UNSAFE)?;
        plan["gameLibraries"] =
            crate::core_game_libraries::projection(profile, Some(&lease), owner)
                .map_err(|_| UNSAFE)?;
        plan["targetRoot"] = serde_json::json!(profile.join("Games"));
        if let Some(bytes) = capacity(&dir) {
            plan["availableBytes"] = bytes.into();
        }
    }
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
    select(&mut plan, &proof, offer, Utc::now(),&members)?;
    Ok((plan, proof.account))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const OFFER: &str = "AAA000000001";
    const BASE: &str = "AAA000000002";
    const OTHER: &str = "AAA000000003";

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
        assert_eq!(
            cached.during_play(OFFER, "CZ", Some("fixture")),
            Err(NEED_PREVIEW_AFTER_PLAY)
        );
        cached.remember("fixture".into(), "CZ", &plan);
        let ready = cached.during_play(OFFER, "CZ", Some("fixture")).unwrap();
        assert_eq!(ready["deferredDuringPlay"], true);
        assert!(ready.get("availableBytes").is_none());
        assert!(ready["gameLibraries"]["locations"][0]
            .get("availableBytes")
            .is_none());
        assert!(cached.during_play(OFFER, "US", Some("fixture")).is_err());
        assert!(cached.during_play(OFFER, "CZ", Some("other")).is_err());
        let request = json!({"productId":OFFER,"selectionMarket":"CZ","selectedContentId":content,"libraryId":"default",
            "selectedAddons":[{"productId":OTHER,"contentId":addon}]});
        assert!(cached.permits(&request, "CZ", "fixture"));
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
            assert!(!cached.permits(&bad, "CZ", "fixture"));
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
        assert!(!cached.permits(&args[0], "CZ", "fixture"));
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
