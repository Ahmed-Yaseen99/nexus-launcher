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

/// Build Store badges from the freshly verified display proof. Only this public
/// catalog phase may run outside the cancellable backend-helper gate.
pub(crate) fn project_store_access(proof: &LibraryProof, configured: &str, ids: &[&str], now: DateTime<Utc>) -> Value {
        let mut expiry = proof.expiry;
        let mut results = Map::new();
        for &id in ids {
            if let Some(&(access, until)) = proof.entries.get(id).filter(|(_, until)| *until > now) {
                expiry = expiry.min(until);
                results.insert(id.to_owned(), Value::from(access));
            }
        }
        let missing:Vec<_>=ids.iter().copied().filter(|id| !results.contains_key(*id)).collect();
        let mut result=json!({"account":proof.account,"configuredMarket":configured,"expiresAtMs":expiry.timestamp_millis(),"accessByProductId":results});
        if let Ok(members)=crate::core_library::bundles::resolve(proof,&missing,None,now,crate::core_library::catalog_metadata) {
            let mut checks=Map::new();
            let mut expires=result["expiresAtMs"].as_i64().unwrap_or(0);
            for (id,member) in members {
                expires=expires.min(member.expiry.timestamp_millis());checks.insert(id,true.into());
            }
            if !checks.is_empty() {result["bundleInstallByProductId"]=checks.into();result["expiresAtMs"]=expires.into();}
        }
        if let Ok(routes)=crate::core_library::bundles::subscription_base_routes(proof,&missing,now,crate::core_library::catalog_metadata) {
            let mut bases=Map::new();
            let mut expires=result["expiresAtMs"].as_i64().unwrap_or(0);
            for (offer,(base,until)) in routes {
                expires=expires.min(until.timestamp_millis());bases.insert(offer,base.into());
            }
            if !bases.is_empty() {result["subscriptionBaseByOffer"]=bases.into();result["expiresAtMs"]=expires.into();}
        }
        result
}

pub(crate) fn library_proof(profile: &std::path::Path, configured: &str) -> Result<LibraryProof, VerifyError> {
    with_verified(profile, configured, project_library)
}

/// Library display may use a positively identified read-only backend. This is
/// not used by sign-in, Play or installation authorization.
pub(crate) fn library_display_proof(profile: &std::path::Path, configured: &str,
    cancelled: impl Fn() -> bool,
) -> Result<(LibraryProof, Option<String>), VerifyError> {
    display_proof(profile, configured, true, cancelled)
}

/// A read admitted alongside an owned operation must not turn into a legacy
/// or renewal writer if that operation exits halfway through discovery.
pub(crate) fn display_proof(profile: &std::path::Path, configured: &str,
    allow_renewal: bool, cancelled: impl Fn() -> bool,
) -> Result<(LibraryProof, Option<String>), VerifyError> {
    with_verified_display(profile, configured, allow_renewal, cancelled, |account, market, payload, entitlements, now|
        (project_library(account, market, payload, entitlements, now), store_binding(payload).map(str::to_owned)))
}

pub(crate) fn store_binding(payload: &Value) -> Option<&str> {
    let binding = payload["storeBinding"].as_str()?;
    let uuid = binding.strip_prefix("license:")?.strip_suffix(':')?;
    (uuid.len() == 36 && uuid.bytes().enumerate().all(|(index, byte)| {
        if matches!(index, 8 | 13 | 18 | 23) { byte == b'-' }
        else { byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase() }
    })).then_some(binding)
}

pub(crate) fn display_binding_current(profile: &std::path::Path, expected: &str, cancelled: impl Fn() -> bool) -> bool {
    use std::os::unix::fs::MetadataExt;
    let read = || -> std::io::Result<Value> {
        let owner = std::fs::metadata("/proc/self")?.uid();
        let binary = core_account::cli(owner)?;
        let mut command = core_account::portable_command(profile, &binary);
        let bytes = core_account::read_bounded_until_cancelled(command.args(["library", "--json", "--read-only", "--binding-only"]),
            1024, Duration::from_secs(6), cancelled)?;
        Ok(serde_json::from_slice(&bytes)?)
    };
    read().is_ok_and(|reply| reply == json!({"schema":1,"storeBinding":expected}))
}

pub(crate) fn display_account_current(profile: &std::path::Path, account: &str, binding: Option<&str>, cancelled: impl Fn() -> bool) -> bool {
    core_account::status_until_cancelled(profile, &cancelled).is_ok_and(|state|
        state["stored"] == true && state["username"].as_str() == Some(account))
        && binding.is_none_or(|binding| display_binding_current(profile, binding, cancelled))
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
    lock_profile(&lease)?;
    let binary = core_account::cli(owner).map_err(|_| Unavailable)?;
    with_verified_locked(profile, configured, &binary, project)
}

fn lock_profile(lease: &std::fs::File) -> Result<(), VerifyError> {
    use VerifyError::*;
    lease.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => ProfileBusy,
        std::fs::TryLockError::Error(_) => Unavailable,
    })
}

fn library_read_only_capability(help: &[u8]) -> Option<bool> {
    let text = std::str::from_utf8(help).ok()?;
    let mut usage = false;
    let mut flag = false;
    let mut version = false;
    for line in text.lines() {
        usage |= matches!(line, "Usage: xodus-cli library [OPTIONS]" | "Usage: library [OPTIONS]");
        flag |= line.split_whitespace().next() == Some("--read-only");
        version |= line == "Nexus capabilities: library-read-only-v1";
    }
    let binding = text.lines().any(|line| line.split_whitespace().next() == Some("--binding-only"));
    (usage && flag == version && binding == version).then_some(version)
}

fn with_verified_display<T>(profile: &std::path::Path, configured: &str, allow_renewal: bool, cancelled: impl Fn() -> bool,
    project: impl FnOnce(&str, &str, &Value, &Entitlements<'_>, DateTime<Utc>) -> T,
) -> Result<T, VerifyError> {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::process::CommandExt;
    use VerifyError::*;
    if cancelled() { return Err(Unavailable); }
    let owner = std::fs::metadata("/proc/self").map_err(|_| Unavailable)?.uid();
    let profile_fd = core::profile_directory(profile, owner).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound { NotSignedIn } else { Unavailable }
    })?;
    let binary = core_account::cli(owner).map_err(|_| Unavailable)?;
    let mut capability = core_account::portable_command(profile, &binary);
    // Keep descriptor-pinned execution but stabilize Clap's help banner.
    capability.arg0("xodus-cli");
    let help = core_account::read_bounded_until_cancelled(capability.args(["library", "--help"]),
        16 * 1024, Duration::from_secs(3), &cancelled).map_err(|_| Unavailable)?;
    let supports_read_only = library_read_only_capability(&help).ok_or(Unavailable)?;
    if cancelled() { return Err(Unavailable); }
    if !supports_read_only {
        if !allow_renewal { return Err(ProfileBusy); }
        lock_profile(&profile_fd)?;
        lease_owner(profile, &profile_fd)?;
        let result = with_verified_process(profile, configured, &binary, None, &cancelled, project);
        lease_owner(profile, &profile_fd)?;
        return result;
    }
    let identity = || lease_owner(profile, &profile_fd).map(|_| ());
    identity()?;
    let value = with_verified_process(profile, configured, &binary, Some((&profile_fd, allow_renewal)), &cancelled, project);
    identity()?;
    value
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
    with_verified_process(profile, configured, binary, None, || false, project)
}

fn with_verified_process<T>(profile: &std::path::Path, configured: &str, binary: &std::fs::File,
    display_profile: Option<(&std::fs::File, bool)>, cancelled: impl Fn() -> bool,
    project: impl FnOnce(&str, &str, &Value, &Entitlements<'_>, DateTime<Utc>) -> T) -> Result<T, VerifyError> {
    use VerifyError::*;
    let initial = core_account::status_until_cancelled(profile, &cancelled).map_err(|_| Unavailable)?;
    let account = initial["username"].as_str().filter(|_| initial["stored"] == true).ok_or(NotSignedIn)?;
    let market = effective_market(configured).ok_or(MarketRequired)?;
    let confirm = || {
        let current = core_account::status_until_cancelled(profile, &cancelled).map_err(|_| Unavailable)?;
        if current["stored"] != true || current["username"].as_str() != Some(account) { return Err(Unavailable); }
        Ok(())
    };
    let read = |read_only| -> Result<Value, VerifyError> {
        let mut command = core_account::portable_command(profile, binary);
        command.args(["library", "--json", "--market", &market]);
        if read_only { command.arg("--read-only"); }
        let raw = core_account::read_bounded_until_cancelled(&mut command, LIMIT, Duration::from_secs(50), &cancelled)
            .map_err(|_| Unavailable)?;
        confirm()?;
        serde_json::from_slice(&raw).map_err(|_| Unavailable)
    };
    let mut data = read(display_profile.is_some())?;
    if let Some((lease, allow_renewal)) = display_profile {
        let binding = store_binding(&data).ok_or(Unavailable)?.to_owned();
        if data == json!({"schema":1,"state":"needs-profile-lease","storeBinding":binding}) {
            if !allow_renewal { return Err(ProfileBusy); }
            // Renewal is never attempted while Play/Install owns the profile.
            // The marker is not license evidence: admit a fresh, locked check
            // only for the same durable Store session, on the same profile.
            lease_owner(profile, lease)?;
            if cancelled() { return Err(Unavailable); }
            lock_profile(lease)?;
            lease_owner(profile, lease)?;
            if !display_account_current(profile, account, Some(&binding), &cancelled) { return Err(Unavailable); }
            data = read(false)?;
            lease_owner(profile, lease)?;
            if !display_account_current(profile, account, Some(&binding), &cancelled) { return Err(Unavailable); }
            data.as_object_mut().ok_or(Unavailable)?.insert("storeBinding".to_owned(), binding.into());
        }
    }
    let now = DateTime::<Utc>::from(SystemTime::now());
    let entitlements = Entitlements::parse(&data, account, &market, now).ok_or(Unavailable)?;
    let result=project(account, &market, &data, &entitlements, now);
    confirm()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_backend_help_and_store_binding_are_fail_closed() {
        const OLD: &[u8] = b"Usage: xodus-cli library [OPTIONS]\r\n\r\nOptions:\r\n  --json\r\n";
        const NEW: &[u8] = b"Usage: xodus-cli library [OPTIONS]\n  --read-only\n  --binding-only\nNexus capabilities: library-read-only-v1\n";
        assert_eq!(library_read_only_capability(OLD), Some(false));
        assert_eq!(library_read_only_capability(NEW), Some(true));
        assert_eq!(library_read_only_capability(b"network error"), None);
        assert_eq!(library_read_only_capability(b"Usage: xodus-cli library [OPTIONS]\n  --read-only\n"), None);
        let binding = "license:12345678-9abc-4def-8123-456789abcdef:";
        assert_eq!(store_binding(&json!({"storeBinding":binding})), Some(binding));
        assert!(store_binding(&json!({"storeBinding":binding.replace("license", "xbox")})).is_none());
    }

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
        assert!(matches!(library_proof(&profile, "US"), Err(VerifyError::ProfileBusy)));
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
        let proof = project_library("fixture", "CZ", &input, &Entitlements::parse(&input,"fixture","CZ",now).unwrap(), now);
        let projected = project_store_access(&proof, "CZ", &[DIRECT], now);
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
