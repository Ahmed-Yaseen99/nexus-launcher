//! Account-bound Store entitlement verification. Never reads the legacy profile.
use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use serde_json::{json, Map, Value};

use crate::{core, core_account};

const PLANS: [&str; 6] = ["CFQ7TTC0KGQ8", "CFQ7TTC0KHS0", "CFQ7TTC0P85B", "CFQ7TTC0K5DJ", "CFQ7TTC0K6L8", "CFQ7TTC10QFD"];
const LIMIT: usize = 8_000_000;

pub fn product_id(id: &str) -> bool {
    id.len() == 12 && id.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

pub fn market_code(market: &str) -> bool { market.len() == 2 && market.bytes().all(|c| c.is_ascii_uppercase()) }

struct Row<'a> {
    active: bool,
    until: DateTime<Utc>,
    parent: Option<&'a str>,
    conditional: bool,
}

impl<'a> Row<'a> {
    fn parse(data: &'a Value) -> Option<Self> {
        let status = data["status"].as_str().filter(|text| text.len() < 40)?;
        let sharing = data["sharingSource"].as_str().filter(|text| text.len() < 40)?;
        let trial = data["isTrial"].as_bool()?;
        let special = data["special"].as_bool()?;
        let conditional = match data.get("isPositron") {
            Some(value) => value.as_bool()?,
            None => false,
        };
        if conditional && !special { return None; }
        let until = timestamp(data["endDate"].as_str()?)?;
        let parent = match data.get("satisfiedByProductId") {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.as_str().filter(|text| product_id(text))?),
        };
        Some(Self { active: status == "Active" && sharing == "None" && !trial && (!special || conditional),
            until, parent, conditional })
    }
}

fn timestamp(s: &str) -> Option<DateTime<Utc>> {
    if s.len() >= 50 { return None; }
    DateTime::parse_from_rfc3339(s).ok().map(|time| time.with_timezone(&Utc))
}

struct Entitlements<'a> {
    rows: HashMap<&'a str, Row<'a>>,
    rejected: HashSet<&'a str>,
    expiry: DateTime<Utc>,
}

impl<'a> Entitlements<'a> {
    fn parse(value: &'a Value, account: &str, market: &str, now: DateTime<Utc>) -> Option<Self> {
        if value["schema"].as_u64() != Some(1) || value["account"].as_str() != Some(account) || value["market"].as_str() != Some(market) { return None; }
        let checked = timestamp(value["checkedAt"].as_str()?)?;
        let skew = now.signed_duration_since(checked).num_milliseconds();
        if !(-60_000..60_000).contains(&skew) { return None; }
        if value.get("skippedEntitlements").is_some_and(|n| !n.as_u64().is_some_and(|n| n <= 200_000)) { return None; }
        let raw = value["entitlements"].as_array().filter(|items| items.len() <= 10_000)?;
        let mut rows = HashMap::new();
        let mut rejected = HashSet::new();
        for entry in raw {
            let Some(id) = entry["productId"].as_str().filter(|id| product_id(id)) else { continue };
            if rejected.contains(id) { continue; }
            match Row::parse(entry) {
                Some(row) if !rows.contains_key(id) => { rows.insert(id, row); }
                _ => { rows.remove(id); rejected.insert(id); }
            }
        }
        let expiry = checked.min(now).checked_add_signed(chrono::Duration::seconds(60))?;
        Some(Self { rows, rejected, expiry })
    }

    fn access(&self, id: &str, now: DateTime<Utc>) -> Option<(&'static str, DateTime<Utc>)> {
        let mut current = id;
        let mut visited = HashSet::new();
        let (mut subscription, mut conditional) = (false, false);
        let mut expiry = self.expiry;
        for depth in 0..16 {
            if self.rejected.contains(current) || !visited.insert(current) || expiry <= now { return None; }
            subscription |= PLANS.contains(&current);
            let Some(row) = self.rows.get(current) else {
                // A typed conditional effective license or known plan can have
                // no parent row. An unknown missing parent never grants access.
                return (depth > 0 && (subscription || conditional)).then_some((if conditional { "owned" } else { "gamepass" }, expiry));
            };
            if !row.active || row.until <= now { return None; }
            expiry = expiry.min(row.until);
            conditional |= row.conditional;
            match row.parent {
                Some(parent) => current = parent,
                None if depth == 0 && subscription => return None,
                None => return Some((if subscription && !conditional { "gamepass" } else { "owned" }, expiry)),
            }
        }
        None
    }

    fn project(&self, account: &str, market: &str, ids: &[&str], now: DateTime<Utc>) -> Value {
        let mut expiry = self.expiry;
        let mut results = Map::new();
        for &id in ids {
            if let Some((access, until)) = self.access(id, now) {
                expiry = expiry.min(until);
                results.insert(id.to_owned(), Value::from(access));
            }
        }
        json!({"account": account, "configuredMarket": market, "expiresAtMs": expiry.timestamp_millis(), "accessByProductId": results})
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VerifyError { NotSignedIn, MarketRequired, ProfileBusy, Unavailable }

pub(crate) struct LibraryProof {
    pub account: String,
    pub market: String,
    pub checked_at: String,
    pub expiry: DateTime<Utc>,
    pub entries: HashMap<String, (&'static str, DateTime<Utc>)>,
    // Ordinary, direct purchases only; no Game Pass, sharing or special grant.
    pub purchased_roots: HashMap<String, DateTime<Utc>>,
}

pub(crate) fn effective_market(configured: &str) -> Option<String> {
    if market_code(configured) { return Some(configured.to_owned()); }
    std::env::var("NEXUS_CORE_LOCALE_MARKET").ok().filter(|market| market_code(market))
}

pub(crate) fn locale_market(locale: &str) -> Option<String> {
    let (language, region) = locale.split_once(['_', '-'])?;
    if !(2..=3).contains(&language.len()) || !language.bytes().all(|b| b.is_ascii_alphabetic()) { return None; }
    let region = region.split(['.', '@']).next()?.to_ascii_uppercase();
    market_code(&region).then_some(region)
}

pub fn store_access(profile: &std::path::Path, configured: &str, ids: &[&str]) -> Result<Value, VerifyError> {
    with_verified(profile, configured, |account, market, payload, entitlements, now| {
        let mut result=entitlements.project(account, configured, ids, now);
        let proof=project_library(account,market,payload,entitlements,now);
        let missing:Vec<_>=ids.iter().copied().filter(|id| !proof.entries.contains_key(*id)).collect();
        if let Ok(members)=crate::core_library::bundles::resolve(&proof,&missing,None,now,crate::core_library::catalog_metadata) {
            let mut checks=Map::new();
            let mut expires=result["expiresAtMs"].as_i64().unwrap_or(0);
            for (id,member) in members {
                expires=expires.min(member.expiry.timestamp_millis());checks.insert(id,true.into());
            }
            if !checks.is_empty() {result["bundleInstallByProductId"]=checks.into();result["expiresAtMs"]=expires.into();}
        }
        if let Ok(routes)=crate::core_library::bundles::subscription_base_routes(&proof,&missing,now,crate::core_library::catalog_metadata) {
            let mut bases=Map::new();
            let mut expires=result["expiresAtMs"].as_i64().unwrap_or(0);
            for (offer,(base,until)) in routes {
                expires=expires.min(until.timestamp_millis());bases.insert(offer,base.into());
            }
            if !bases.is_empty() {result["subscriptionBaseByOffer"]=bases.into();result["expiresAtMs"]=expires.into();}
        }
        result
    })
}

pub(crate) fn library_proof(profile: &std::path::Path, configured: &str) -> Result<LibraryProof, VerifyError> {
    with_verified(profile, configured, project_library)
}

pub(crate) fn library_proof_locked(profile: &std::path::Path, configured: &str, binary: &std::fs::File) -> Result<LibraryProof, VerifyError> {
    with_verified_locked(profile, configured, binary, project_library)
}

fn project_library(account: &str, market: &str, payload: &Value, entitlements: &Entitlements<'_>, now: DateTime<Utc>) -> LibraryProof {
    LibraryProof { account: account.to_owned(), market: market.to_owned(), checked_at: payload["checkedAt"].as_str().unwrap_or_default().to_owned(),
        expiry: entitlements.expiry,
        entries: entitlements.rows.keys().filter_map(|id| Some((id.to_string(), entitlements.access(id, now)?))).collect(),
        purchased_roots: entitlements.rows.iter().filter_map(|(id,row)| {
            if row.parent.is_some() || row.conditional {return None;}
            let (kind,until)=entitlements.access(id,now)?;
            (kind=="owned").then_some((id.to_string(),until))
        }).collect() }
}

fn with_verified<T>(profile: &std::path::Path, configured: &str,
    project: impl FnOnce(&str, &str, &Value, &Entitlements<'_>, DateTime<Utc>) -> T) -> Result<T, VerifyError> {
    use VerifyError::*;
    let owner = { use std::os::unix::fs::MetadataExt; std::fs::metadata("/proc/self").map_err(|_| Unavailable)?.uid() };
    let lease = core::profile_directory(profile, owner).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound { NotSignedIn } else { Unavailable }
    })?;
    lease.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => ProfileBusy,
        std::fs::TryLockError::Error(_) => Unavailable,
    })?;
    let binary = core_account::cli(owner).map_err(|_| Unavailable)?;
    with_verified_locked(profile, configured, &binary, project)
}

pub(crate) fn install_proof_locked(profile: &std::path::Path, market: &str, binary: &std::fs::File,
    offer: &str, base: &str) -> Result<(String, DateTime<Utc>), VerifyError> {
    with_verified_locked(profile, market, binary, |account, _, _, entitlements, now| {
        let offer = entitlements.access(offer, now)?.1;
        let base = entitlements.access(base, now)?.1;
        Some((account.to_owned(), offer.min(base)))
    })?.ok_or(VerifyError::Unavailable)
}

/// Initial/recovered standalone installs can use an exact owned-bundle member.
/// All other callers retain their independent entitlement policy.
pub(crate) fn standalone_install_proof_locked(profile:&std::path::Path, market:&str, binary:&std::fs::File,
    offer:&str, base:&str) -> Result<(String,DateTime<Utc>),VerifyError> {
    with_verified_locked(profile,market,binary,|account,market,payload,entitlements,now|{
        if let (Some((_,a)),Some((_,b)))=(entitlements.access(offer,now),entitlements.access(base,now)) {
            return Some((account.to_owned(),a.min(b)));
        }
        let proof=project_library(account,market,payload,entitlements,now);
        let member=crate::core_library::bundles::resolve(&proof,&[base],(offer!=base).then_some(offer),now,crate::core_library::fetch_metadata)
            .ok()?.remove(base)?;
        (member.expiry>Utc::now()).then_some((account.to_owned(),member.expiry))
    })?.ok_or(VerifyError::Unavailable)
}

pub(crate) fn lease_owner(profile: &std::path::Path, lease: &std::fs::File) -> Result<u32, VerifyError> {
    use std::os::unix::fs::MetadataExt;
    let retained = lease.metadata().map_err(|_| VerifyError::Unavailable)?;
    let path = core::profile_directory(profile, retained.uid()).map_err(|_| VerifyError::Unavailable)?;
    let current = path.metadata().map_err(|_| VerifyError::Unavailable)?;
    ((retained.dev(), retained.ino()) == (current.dev(), current.ino())).then_some(retained.uid()).ok_or(VerifyError::Unavailable)
}

/// Check actual Store authorization while an owned sign-in still holds the
/// profile lease. A valid empty library still proves authorized access.
pub(crate) fn confirm_license_login_locked(profile: &std::path::Path, configured: &str, lease: &std::fs::File) -> Result<LibraryProof, VerifyError> {
    let binary = core_account::cli(lease_owner(profile, lease)?).map_err(|_| VerifyError::Unavailable)?;
    let proof = with_verified_locked(profile, configured, &binary, project_library)?;
    lease_owner(profile, lease)?;
    Ok(proof)
}

fn with_verified_locked<T>(profile: &std::path::Path, configured: &str, binary: &std::fs::File,
    project: impl FnOnce(&str, &str, &Value, &Entitlements<'_>, DateTime<Utc>) -> T) -> Result<T, VerifyError> {
    use VerifyError::*;
    let initial = core_account::status(profile).map_err(|_| Unavailable)?;
    let account = initial["username"].as_str().filter(|_| initial["stored"] == true).ok_or(NotSignedIn)?;
    let market = effective_market(configured).ok_or(MarketRequired)?;
    let confirm = || {
        let current = core_account::status(profile).map_err(|_| Unavailable)?;
        if current["stored"] != true || current["username"].as_str() != Some(account) { return Err(Unavailable); }
        Ok(())
    };
    let mut command = core_account::portable_command(profile, binary);
    let raw = core_account::read_bounded(command.args(["library", "--json", "--market", &market]), LIMIT, Duration::from_secs(50))
        .map_err(|_| Unavailable)?;
    confirm()?;
    let data: Value = serde_json::from_slice(&raw).map_err(|_| Unavailable)?;
    let now = DateTime::<Utc>::from(SystemTime::now());
    let entitlements = Entitlements::parse(&data, account, &market, now).ok_or(Unavailable)?;
    let result=project(account, &market, &data, &entitlements, now);
    confirm()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(id: &str, parent: Option<&str>) -> Value {
        json!({"productId":id,"status":"Active","isTrial":false,"sharingSource":"None","special":false,
            "isPositron":false,"endDate":"2026-11-20T20:00:20Z","satisfiedByProductId":parent})
    }
    #[test]
    fn license_confirmation_rejects_signed_out_and_wrong_profile() {
        use std::os::unix::fs::MetadataExt;
        let parent = tempfile::Builder::new().prefix("license-confirm-").tempdir_in(core::profiles_root()).unwrap();
        let profile = parent.path().join("service");
        let other = parent.path().join("other");
        for dir in [&profile, &other] { std::fs::create_dir(dir).unwrap(); }
        let owner = std::fs::metadata("/proc/self").unwrap().uid();
        let held = core::profile_directory(&profile, owner).unwrap();
        held.try_lock().unwrap();
        assert!(matches!(confirm_license_login_locked(&profile, "US", &held), Err(VerifyError::NotSignedIn)));
        assert!(matches!(confirm_license_login_locked(&other, "US", &held), Err(VerifyError::Unavailable)));
        assert!(profile.read_dir().unwrap().next().is_none());
    }

    #[test]
    #[ignore = "requires an already authorized disposable account overlay and Store network access"]
    fn live_license_confirmation_validates_actual_store_access_under_lease() {
        use std::os::unix::fs::MetadataExt;
        let profile = std::path::PathBuf::from(std::env::var_os("NEXUS_LICENSE_CONFIRM_PROFILE").unwrap());
        let owner = std::fs::metadata("/proc/self").unwrap().uid();
        let held = core::profile_directory(&profile, owner).unwrap();
        held.try_lock().unwrap();
        assert_eq!(store_access(&profile, "US", &[]), Err(VerifyError::ProfileBusy));
        let mut library = crate::core_library::Library::default();
        let first = library.after_login(&profile, "US", &held).unwrap();
        assert_eq!(first["kind"], "all");
        // This explicitly opted-in fixture uses the previously authorized, known nonempty library.
        // Under the same exclusive lease, a second entitlement fetch would fail as shown above.
        let cursor = first["cursor"].as_str().expect("the authorized test library must span two pages");
        let next = library.get(&profile, "US", &[json!("all"), json!(cursor), json!(false), Value::Null]).unwrap();
        let mut seen = std::collections::HashSet::new();
        for page in [&first, &next] {
            let cards = page["products"].as_array().unwrap();
            assert!(!cards.is_empty());
            for card in cards {
                let id = card["productId"].as_str().unwrap();
                assert!(product_id(id) && seen.insert(id));
                assert!(card["title"].as_str().is_some_and(|title| !title.is_empty()));
                assert!(matches!(card["access"].as_str(), Some("owned" | "gamepass")));
                assert_eq!(page["accessByProductId"][id], card["access"]);
            }
        }
        assert!(first["checkedAt"].is_string() && next["checkedAt"] == first["checkedAt"]);
        println!("PASS: authorized encrypted overlay: {} + {} distinct licensed game cards, two Store catalogue pages under one lease.", first["products"].as_array().unwrap().len(), next["products"].as_array().unwrap().len());
    }

    #[test]
    fn owned_bundle_sources_exclude_trials_sharing_subscription_conditional_and_revocation() {
        let now=Utc::now();let until=now+chrono::Duration::minutes(10);
        let row=|id:&str, parent:Option<&str>|json!({"productId":id,"status":"Active","isTrial":false,"sharingSource":"None","special":false,"isPositron":false,"endDate":until.to_rfc3339(),"satisfiedByProductId":parent});
        let root="9PLCPC32SWLZ";
        let mut trial=row("AAA000000001",None);trial["isTrial"]=true.into();
        let mut shared=row("AAA000000002",None);shared["sharingSource"]="Family".into();
        let sub=row("AAA000000003",Some(PLANS[0]));
        let mut special=row("AAA000000004",None);special["special"]=true.into();special["isPositron"]=true.into();
        let mut revoked=row("AAA000000005",None);revoked["status"]="Revoked".into();
        let data=json!({"schema":1,"account":"fixture","market":"PL","checkedAt":now.to_rfc3339(),"entitlements":[row(root,None),trial,shared,sub,special,revoked]});
        assert!(Entitlements::parse(&data,"foreign","PL",now).is_none());
        assert!(Entitlements::parse(&data,"fixture","US",now).is_none());
        let parsed=Entitlements::parse(&data,"fixture","PL",now).unwrap();
        let p=project_library("fixture","PL",&data,&parsed,now);
        assert_eq!(p.purchased_roots.keys().map(String::as_str).collect::<Vec<_>>(),[root]);
        assert_eq!(p.entries["AAA000000003"].0,"gamepass");
    }

    #[test]
    fn flight_sim_ultimate_and_pc_game_pass_both_need_a_valid_game_row() {
        let now=Utc::now();let until=now+chrono::Duration::minutes(30);let base="9P38D19T7LRV";
        for plan in ["CFQ7TTC0KGQ8","CFQ7TTC0KHS0"] {
            assert!(PLANS.contains(&plan));
            let make=|id,parent,status|json!({"productId":id,"status":status,"sharingSource":"None","special":false,"isTrial":false,
                "satisfiedByProductId":parent,"endDate":until.to_rfc3339()});
            let project=|entries|{
                let data=json!({"schema":1,"account":"fixture","market":"DE","checkedAt":now.to_rfc3339(),"entitlements":entries});
                let rights=Entitlements::parse(&data,"fixture","DE",now).unwrap();project_library("fixture","DE",&data,&rights,now).entries
            };
            assert!(!project(vec![make(plan,None,"Active")]).contains_key(base));
            assert_eq!(project(vec![make(base,Some(plan),"Active")])[base].0,"gamepass");
            assert!(!project(vec![make(base,Some(plan),"Revoked")]).contains_key(base));
        }
    }

    const DIRECT: &str = "AAA000000001";
    const SUB: &str = "AAA000000002";
    const SELF_CYCLE: &str = "AAA000000003";
    const DUP: &str = "AAA000000004";
    const CHILD: &str = "AAA000000005";
    const TRIAL: &str = "AAA000000006";
    const CONDITIONAL: &str = "AAA000000007";
    const MISSING_PARENT: &str = "AAA000000008";
    const UNRECOGNIZED_SPECIAL: &str = "AAA000000009";

    #[test]
    fn allows_only_current_account_and_market_with_fresh_timestamps() {
        let now = timestamp("2026-11-20T20:00:05Z").unwrap();
        let mut input = json!({"schema":1,"account":"fixture","market":"CZ","checkedAt":"2026-11-20T20:00:00Z","entitlements":[row(DIRECT,None)]});
        assert!(Entitlements::parse(&input,"different","CZ",now).is_none());
        assert!(Entitlements::parse(&input,"fixture","US",now).is_none());
        assert!(Entitlements::parse(&input,"fixture","CZ",now + chrono::Duration::seconds(55)).is_none());
        assert!(Entitlements::parse(&input,"fixture","CZ",now - chrono::Duration::seconds(66)).is_none());
        let projected = Entitlements::parse(&input,"fixture","CZ",now).unwrap().project("fixture","CZ",&[DIRECT],now);
        assert_eq!(projected["accessByProductId"], json!({(DIRECT):"owned"}));
        assert_eq!(projected["expiresAtMs"], timestamp("2026-11-20T20:00:20Z").unwrap().timestamp_millis());
        input["entitlements"][0]["endDate"] = "2026-11-20T21:00:00+01:00".into();
        assert!(Entitlements::parse(&input,"fixture","CZ",now).unwrap().access(DIRECT,now).is_none());
    }

    #[test]
    fn excludes_trials_duplicates_unsafe_ancestors_and_unknown_access() {
        let now = timestamp("2026-11-20T20:00:05Z").unwrap();
        let mut trial = row(TRIAL,None); trial["isTrial"] = true.into();
        let mut conditional = row(CONDITIONAL,Some(MISSING_PARENT));
        conditional["special"] = true.into(); conditional["isPositron"] = true.into();
        let mut special = row(UNRECOGNIZED_SPECIAL,None); special["special"] = true.into();
        let input = json!({"schema":1,"account":"fixture","market":"CZ","checkedAt":"2026-11-20T20:00:00Z","entitlements":[
            row(DIRECT,None),row(SUB,Some(PLANS[0])),row(SELF_CYCLE,Some(SELF_CYCLE)),row(DUP,None),row(DUP,None),
            row(CHILD,Some(DUP)),trial,conditional,row(MISSING_PARENT,Some("ZZZ000000001")),special]});
        let licences = Entitlements::parse(&input,"fixture","CZ",now).unwrap();
        assert_eq!(licences.access(DIRECT, now).unwrap().0,"owned");
        assert_eq!(licences.access(SUB, now).unwrap().0,"gamepass");
        assert_eq!(licences.access(CONDITIONAL, now).unwrap().0,"owned");
        for id in [DUP,CHILD,SELF_CYCLE,TRIAL,MISSING_PARENT,UNRECOGNIZED_SPECIAL,PLANS[0]] { assert!(licences.access(id,now).is_none()); }
    }
}
