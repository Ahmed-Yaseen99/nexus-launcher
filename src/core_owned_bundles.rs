//! A verified purchase of a bundle can offer an exact standalone PC member
//! for installation. This is not a direct entitlement, nor a content key.
use crate::core_entitlements::{product_id, LibraryProof};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashMap},
    io,
};

const MAX_MEMBERS: usize = 24;

/// Extract strict forward edges. Ownership is reported per product, not per
/// SKU; accept an edge only if all full SKUs of this wrapper agree on it.
fn forward(product: &Value) -> Option<(Vec<String>, bool)> {
    let ordinary = |props: &Value| {
        props.is_object()
            && ["IsTrial", "IsDemo", "IsPreOrder"]
                .iter()
                .all(|k| props.get(k).is_none_or(|v| v == false))
    };
    if !matches!(product["ProductType"].as_str(), Some("Game" | "Bundle"))
        || !ordinary(&product["Properties"])
    {
        return None;
    }
    let own = product["ProductId"].as_str()?;
    let mut common: Option<BTreeSet<String>> = None;
    let mut single = true;
    for row in product["DisplaySkuAvailabilities"]
        .as_array()
        .filter(|r| r.len() <= 64)?
    {
        let sku = &row["Sku"];
        let props = &sku["Properties"];
        let kind = sku["SkuType"].as_str()?;
        if matches!(kind, "trial" | "demo")
            || ["IsTrial", "IsDemo", "IsPreOrder"]
                .iter()
                .any(|k| props[k] == true)
        {
            continue;
        }
        if kind != "full"
            || !ordinary(props)
            || !matches!(props.get("Packages"), Some(Value::Null) | None)
                && !props["Packages"].as_array().is_some_and(Vec::is_empty)
        {
            return None;
        }
        let mut members = BTreeSet::new();
        for edge in props["BundledSkus"]
            .as_array()
            .filter(|r| !r.is_empty() && r.len() <= 128)?
        {
            let id = edge["BigId"]
                .as_str()
                .filter(|id| product_id(id) && *id != own)?;
            members.insert(id.to_owned());
        }
        single &= members.len() == 1;
        common = Some(match common {
            Some(old) => old.intersection(&members).cloned().collect(),
            None => members,
        });
    }
    common
        .filter(|ids| !ids.is_empty())
        .map(|ids| (ids.into_iter().collect(), single))
}

pub(super) fn annotate(card: &mut Value, product: &Value, market: &str) {
    let Some(regions) = product["MarketProperties"]
        .as_array()
        .filter(|r| r.len() <= 64)
    else {
        return;
    };
    let mut matching = regions.iter().filter(|r| {
        r["Markets"]
            .as_array()
            .is_some_and(|markets| markets.iter().any(|m| m == market))
    });
    let Some(region) = matching.next() else {
        return;
    };
    if matching.next().is_some() {
        return;
    }
    if let Some((members, single)) = forward(product) {
        if single && members.len() == 1 {
            card["singlePcBaseCandidate"] = members[0].clone().into();
        }
        card["ownedBundleRefs"] = json!(members);
    }
    // Reverse relationships only discover which owned product to inspect.
    let Some(related) = region["RelatedProducts"]
        .as_array()
        .filter(|r| r.len() <= 256)
    else {
        return;
    };
    let parents: BTreeSet<_> = related
        .iter()
        .filter(|r| r["RelationshipType"] == "Bundle")
        .filter_map(|r| {
            r["RelatedProductId"]
                .as_str()
                .filter(|id| product_id(id) && product["ProductId"] != *id)
        })
        .collect();
    if !parents.is_empty() && parents.len() <= MAX_MEMBERS {
        card["bundleParents"] = json!(parents);
    }
}

fn refs<'a>(card: &'a Value, key: &str) -> impl Iterator<Item = &'a str> {
    card[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().filter(|id| product_id(id)))
}
fn pc_member(card: &Value) -> bool {
    card["productType"] == "Game"
        && card["packageFormat"] == "MSIXVC"
        && card["installability"] == "supported"
        && card["publicOffer"]["blocked"] != true
}
/// An unlicensed edition never becomes owned. Expose a separate link to the
/// one included standalone game only when that exact base has a current
/// Game Pass entitlement. Starting the install sends the base ID, not the
/// wrapper or any add-ons it might advertise.
pub(crate) fn subscription_base_routes(
    proof: &LibraryProof,
    offers: &[&str],
    now: DateTime<Utc>,
    fetch: impl Fn(&[&str], &str) -> io::Result<Vec<Value>>,
) -> io::Result<HashMap<String, (String, DateTime<Utc>)>> {
    if proof.expiry <= now
        || offers.is_empty()
        || offers.len() > MAX_MEMBERS
        || !proof
            .entries
            .values()
            .any(|(kind, expiry)| *kind == "gamepass" && *expiry > now)
    {
        return Ok(HashMap::new());
    }
    let rows = fetch(offers, &proof.market)?;
    let possible = rows
        .iter()
        .filter_map(|row| {
            let id = row["productId"]
                .as_str()
                .filter(|id| offers.contains(id) && !proof.entries.contains_key(*id))?;
            if row["publicOffer"]["blocked"] == true {
                return None;
            }
            let base = row["singlePcBaseCandidate"]
                .as_str()
                .filter(|base| *base != id && product_id(base))?;
            let (kind, expiry) = proof
                .entries
                .get(base)
                .filter(|(kind, expiry)| *kind == "gamepass" && *expiry > now)?;
            let _ = kind;
            Some((id, base, (*expiry).min(proof.expiry)))
        })
        .collect::<Vec<_>>();
    let ids = possible
        .iter()
        .map(|(_, base, _)| *base)
        .collect::<BTreeSet<_>>();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let bases = fetch(&ids.into_iter().collect::<Vec<_>>(), &proof.market)?;
    Ok(possible
        .into_iter()
        .filter(|(_, base, _)| {
            bases
                .iter()
                .any(|r| r["productId"] == *base && pc_member(r))
        })
        .map(|(offer, base, expiry)| (offer.into(), (base.into(), expiry)))
        .collect())
}

fn purchase_expiry(
    proof: &LibraryProof,
    source: &str,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    proof
        .purchased_roots
        .get(source)
        .copied()
        .map(|expiry| expiry.min(proof.expiry))
        .filter(|expiry| *expiry > now)
}

#[derive(Debug)]
pub(crate) struct Member {
    pub source: String,
    pub expiry: DateTime<Utc>,
}

/// For an individual game the candidate bundle is discovered from the exact
/// product. For a bundle preview the already-selected offer is the candidate.
/// In both cases only a matching strict forward edge can yield a member.
pub(crate) fn resolve(
    proof: &LibraryProof,
    ids: &[&str],
    offer: Option<&str>,
    now: DateTime<Utc>,
    fetch: impl Fn(&[&str], &str) -> io::Result<Vec<Value>>,
) -> io::Result<HashMap<String, Member>> {
    if proof.expiry <= now
        || proof.purchased_roots.is_empty()
        || ids.is_empty()
        || ids.len() > MAX_MEMBERS
    {
        return Ok(HashMap::new());
    }
    let targets = fetch(ids, &proof.market)?;
    let parents: BTreeSet<_> = targets
        .iter()
        .filter(|row| pc_member(row))
        .flat_map(|row| {
            offer
                .into_iter()
                .chain(refs(row, "bundleParents").filter(|_| offer.is_none()))
        })
        .filter(|id| purchase_expiry(proof, id, now).is_some())
        .collect();
    if parents.is_empty() || parents.len() > MAX_MEMBERS {
        return Ok(HashMap::new());
    }
    let sources = fetch(&parents.iter().copied().collect::<Vec<_>>(), &proof.market)?;
    let mut result = HashMap::new();
    for row in &targets {
        let Some(id) = row["productId"]
            .as_str()
            .filter(|id| ids.contains(id) && pc_member(row))
        else {
            continue;
        };
        let source = sources
            .iter()
            .filter_map(|parent| {
                let source = parent["productId"]
                    .as_str()
                    .filter(|source| *source != id && parents.contains(source))?;
                if !offer.map_or_else(
                    || refs(row, "bundleParents").any(|hint| hint == source),
                    |expected| expected == source,
                ) || !refs(parent, "ownedBundleRefs").any(|child| child == id)
                {
                    return None;
                }
                Some((purchase_expiry(proof, source, now)?, source))
            })
            .max();
        if let Some((expiry, source)) = source {
            result.insert(
                id.to_owned(),
                Member {
                    source: source.into(),
                    expiry,
                },
            );
        }
    }
    Ok(result)
}

pub(super) fn add_library_members(
    page: &mut Value,
    proof: &LibraryProof,
    now: DateTime<Utc>,
    fetch: impl Fn(&[&str], &str) -> io::Result<Vec<Value>>,
) {
    if !matches!(page["kind"].as_str(), Some("all" | "owned")) {
        return;
    }
    let Some(rows) = page["products"].as_array_mut() else {
        return;
    };
    let mut allowed = std::collections::BTreeMap::new();
    for row in rows.iter() {
        let Some(source) = row["productId"]
            .as_str()
            .filter(|id| purchase_expiry(proof, id, now).is_some())
        else {
            continue;
        };
        for id in refs(row, "ownedBundleRefs")
            .filter(|id| !proof.entries.contains_key(*id) && *id != source)
        {
            allowed
                .entry(id.to_owned())
                .or_insert_with(|| source.to_owned());
        }
    }
    let ids: Vec<_> = allowed
        .keys()
        .map(String::as_str)
        .take(MAX_MEMBERS)
        .collect();
    if ids.is_empty() {
        return;
    }
    let Ok(entries) = fetch(&ids, &proof.market) else {
        return;
    };
    for mut row in entries {
        let Some(id) = row["productId"]
            .as_str()
            .filter(|id| ids.contains(id) && pc_member(&row))
        else {
            continue;
        };
        let source = &allowed[id];
        // Individual Store/preview/install uses this same official pair.
        if !refs(&row, "bundleParents").any(|parent| parent == source) {
            continue;
        }
        row["access"] = "bundle".into();
        rows.push(row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ROOT: &str = "9PLCPC32SWLZ";
    const FIRST: &str = "9NQ387M27TMV";
    const SECOND: &str = "9NM5W1TDNQZ3";
    const OTHER: &str = "9P60KL3MHCNH";
    fn catalog() -> Value {
        serde_json::from_str(include_str!("core_owned_bundles_fixture.json")).unwrap()
    }
    fn proof(now: DateTime<Utc>) -> LibraryProof {
        let expiry = now + chrono::Duration::seconds(30);
        LibraryProof {
            account: "fixture".into(),
            market: "PL".into(),
            checked_at: now.to_rfc3339(),
            expiry,
            entries: [(ROOT.into(), ("owned", expiry))].into(),
            purchased_roots: [(ROOT.into(), expiry)].into(),
        }
    }
    #[test]
    fn flight_sim_base_route_never_grants_the_edition_or_addons() {
        const EDITION: &str = "9P2VGCTBMM52";
        const BASE: &str = "9P38D19T7LRV";
        const PREMIUM: &str = "9N7J4DKK7V15";
        let now = Utc::now();
        let mut rights = proof(now);
        rights.market = "DE".into();
        let until = now + chrono::Duration::seconds(10);
        let wrapper = |id: &str, members: &[&str]| {
            json!({"ProductId":id,"ProductType":"Game","Properties":{},"LocalizedProperties":[{"ProductTitle":format!("Edition {id}")}],
            "MarketProperties":[{"Markets":["DE"]}],"DisplaySkuAvailabilities":[{"Sku":{"SkuType":"full","Properties":{"Packages":[],
                "BundledSkus":members.iter().map(|id|json!({"BigId":id})).collect::<Vec<_>>()}}}]})
        };
        let pc = json!({"ProductId":BASE,"ProductType":"Game","LocalizedProperties":[{"ProductTitle":"Microsoft Flight Simulator 2024"}],"Properties":{},"MarketProperties":[{"Markets":["DE"]}],
            "DisplaySkuAvailabilities":[{"Sku":{"SkuType":"full","Properties":{"Packages":[{"PackageFormat":"MSIXVC","ContentId":"12345678-1234-abcd-9876-123456789abc","Architectures":["x64"],"PlatformDependencies":[{"PlatformName":"Windows.Desktop"}]}]}}}]});
        let mut data =
            json!({"Products":[wrapper(EDITION,&[BASE]),wrapper(PREMIUM,&[BASE,OTHER]),pc]});
        let resolve = |data: &Value, rights: &LibraryProof, time| {
            subscription_base_routes(rights, &[EDITION, PREMIUM], time, |ids, region| {
                super::super::normalize_products(data, ids, true, Some(region))
            })
            .unwrap()
        };
        assert!(resolve(&data, &rights, now).is_empty());
        rights.entries.insert(BASE.into(), ("gamepass", until));
        let route = resolve(&data, &rights, now);
        assert_eq!(route.len(), 1);
        assert_eq!(route[EDITION], (BASE.into(), until));
        assert!(!rights.entries.contains_key(EDITION));
        assert!(!route.contains_key(PREMIUM));
        assert!(resolve(&data, &rights, until).is_empty());
        rights.market = "CZ".into();
        assert!(resolve(&data, &rights, now).is_empty());
        rights.market = "DE".into();
        let extra_sku = wrapper(EDITION, &[BASE, OTHER])["DisplaySkuAvailabilities"][0].clone();
        data["Products"][0]["DisplaySkuAvailabilities"]
            .as_array_mut()
            .unwrap()
            .push(extra_sku);
        assert!(
            resolve(&data, &rights, now).is_empty(),
            "intersection of multiple SKUs must not masquerade as a single-base offer"
        );
    }

    #[test]
    fn metro_bundle_members_are_separate_pc_choices_not_direct_ownership() {
        let now = Utc::now();
        let data = catalog();
        let proof = proof(now);
        let fetch = |ids: &[&str], market: &str| {
            super::super::normalize_products(&data, ids, true, Some(market))
        };
        let resolved = resolve(&proof, &[FIRST, SECOND, OTHER], None, now, fetch).unwrap();
        assert_eq!(
            resolved.len(),
            2,
            "Only the actual reverse + forward pair is usable from an individual card"
        );
        for id in [FIRST, SECOND] {
            assert_eq!(resolved[id].source, ROOT);
            assert!(!proof.entries.contains_key(id));
        }
        let only = resolve(&proof, &[OTHER], Some(ROOT), now, fetch).unwrap();
        assert_eq!(
            only[OTHER].source, ROOT,
            "the explicit owned parent needs no reverse hint"
        );
        let mut page = json!({"kind":"owned","products":fetch(&[ROOT],"PL").unwrap(),"accessByProductId":{(ROOT):"owned"}});
        add_library_members(&mut page, &proof, now, fetch);
        for id in [FIRST, SECOND] {
            let card = page["products"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["productId"] == id)
                .unwrap();
            assert_eq!(card["access"], "bundle");
            assert_eq!(card["installability"], "supported");
            assert!(page["accessByProductId"].get(id).is_none());
        }
    }
    #[test]
    fn metro_bundle_admission_rejects_wrong_market_unowned_expired_and_conflicting_skus() {
        let now = Utc::now();
        let mut proof = proof(now);
        let original = catalog();
        let mut data = original.clone();
        let member = |data: &Value, proof: &LibraryProof, offer, clock| {
            resolve(proof, &[FIRST], offer, clock, |ids, market| {
                super::super::normalize_products(data, ids, true, Some(market))
            })
            .unwrap()
            .contains_key(FIRST)
        };
        assert!(member(&data, &proof, None, now));
        assert!(!member(&data, &proof, Some(OTHER), now));
        assert!(!member(&data, &proof, None, proof.expiry));
        proof.market = "US".into();
        assert!(!member(&data, &proof, None, now));
        proof.market = "PL".into();
        let source = proof.purchased_roots.remove(ROOT).unwrap();
        assert!(!member(&data, &proof, None, now));
        proof.purchased_roots.insert(ROOT.into(), source);
        let root = data["Products"]
            .as_array()
            .unwrap()
            .iter()
            .position(|p| p["ProductId"] == ROOT)
            .unwrap();
        let mut sku = data["Products"][root]["DisplaySkuAvailabilities"][0].clone();
        let refs = sku["Sku"]["Properties"]["BundledSkus"]
            .as_array_mut()
            .unwrap();
        refs.retain(|r| r["BigId"] != FIRST);
        data["Products"][root]["DisplaySkuAvailabilities"]
            .as_array_mut()
            .unwrap()
            .push(sku);
        assert!(
            !member(&data, &proof, None, now),
            "reverse hint cannot authorize a product absent from another full SKU"
        );
        data = original;
        let child = data["Products"]
            .as_array()
            .unwrap()
            .iter()
            .position(|p| p["ProductId"] == FIRST)
            .unwrap();
        for entry in data["Products"][child]["DisplaySkuAvailabilities"]
            .as_array_mut()
            .unwrap()
        {
            let packages = entry["Sku"]["Properties"]["Packages"]
                .as_array_mut()
                .unwrap();
            packages.retain(|p| p["PackageFormat"] != "MSIXVC");
        }
        assert!(!member(&data, &proof, None, now));
        assert!(!member(&data, &proof, Some(ROOT), now));
    }
}
