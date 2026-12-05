//! Public, bounded add-on discovery. Store metadata never grants a license.
use crate::core::invalid;
use crate::core_entitlements::{market_code, product_id, LibraryProof};
use crate::core_package_plan::content_id;
use chrono::Utc;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_OWNED_PRODUCTS: usize = 10_000;
const MAX_RELATED_PRODUCTS: usize = 256;
const MAX_PRODUCTS: usize = MAX_OWNED_PRODUCTS + MAX_RELATED_PRODUCTS;
const BODY: u64 = 8 * 1024 * 1024;
#[derive(Clone)]
struct Package {
    content: String,
    family: String,
    parent_family: Option<String>,
    download: Option<u64>,
    installed: Option<u64>,
}
#[derive(Clone)]
struct Product {
    id: String,
    title: String,
    kind: String,
    parents: Vec<String>,
    children: Vec<String>,
    bundles: Vec<String>,
    packages: Vec<Package>,
    license_only: bool,
}
type Cache = BTreeMap<(String, String, bool), (Instant, Option<Product>)>;
static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn family(s: &str) -> bool {
    s.len() <= 200
        && s.split_once('_').is_some_and(|(a, b)| {
            !a.is_empty()
                && !b.is_empty()
                && a.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
                && b.bytes().all(|c| c.is_ascii_alphanumeric())
        })
}
fn size(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| *n > 0 && *n < (1u64 << 53))
}
fn parse(v: &Value) -> io::Result<Product> {
    parse_scoped(v, false)
}
fn parse_scoped(v: &Value, include_base_bundles: bool) -> io::Result<Product> {
    let id = v["ProductId"]
        .as_str()
        .filter(|s| product_id(s))
        .ok_or_else(|| invalid("Invalid Store content identity"))?
        .to_owned();
    let title = list(v, "LocalizedProperties")
        .first()
        .and_then(|r| r["ProductTitle"].as_str())
        .unwrap_or(&id)
        .chars()
        .filter(|c| !c.is_control())
        .take(300)
        .collect();
    let kind = match v["ProductType"].as_str() {
        Some("Game") => "Game",
        Some("GameAddOn") => "GameAddOn",
        Some("Durable") => "Durable",
        _ => "Other",
    }
    .to_owned();
    let mut parents = BTreeSet::new();
    let mut children = BTreeSet::new();
    let mut bundles = BTreeSet::new();
    let mut packages: BTreeMap<String, Package> = BTreeMap::new();
    for market in list(v, "MarketProperties") {
        for r in list(market, "RelatedProducts") {
            if include_base_bundles && r["RelationshipType"] == "Bundle" {
                if let Some(id) = r["RelatedProductId"].as_str().filter(|id| product_id(id)) {
                    bundles.insert(id.to_owned());
                }
            }
            if r["RelationshipType"] == "addOnParent" {
                if let Some(p) = r["RelatedProductId"].as_str().filter(|s| product_id(s)) {
                    parents.insert(p.to_owned());
                }
            }
        }
    }
    let mut declared = false;
    let mut package_metadata_complete = true;
    let mut downloadable = false;
    for sku in list(v, "DisplaySkuAvailabilities") {
        let props = &sku["Sku"]["Properties"];
        if props["IsTrial"] != false
            || !["IsDemo", "IsPreOrder"]
                .iter()
                .all(|key| props.get(*key).is_none_or(|v| v.as_bool() == Some(false)))
        {
            continue;
        }
        if props["Packages"].is_array() || props.get("Packages").is_some_and(Value::is_null) {
            declared = true;
        } else {
            package_metadata_complete = false;
        }
        for child in list(props, "BundledSkus") {
            if let Some(p) = child["BigId"].as_str().filter(|s| product_id(s)) {
                children.insert(p.to_owned());
            }
        }
        for pkg in list(props, "Packages") {
            downloadable = true;
            if pkg["PackageFormat"] != "MSIXVC"
                || !list(pkg, "Architectures").iter().any(|a| a == "x64")
                || !list(pkg, "PlatformDependencies")
                    .iter()
                    .any(|d| d["PlatformName"] == "Windows.Desktop")
            {
                continue;
            }
            let Some(cid) = pkg["ContentId"]
                .as_str()
                .map(str::to_ascii_lowercase)
                .filter(|s| content_id(s))
            else {
                continue;
            };
            let Some(pfn) = pkg["PackageFamilyName"].as_str().filter(|s| family(s)) else {
                continue;
            };
            let parent = pkg["MainPackageFamilyNameForDlc"]
                .as_str()
                .filter(|s| family(s))
                .map(str::to_owned);
            let mut p = Package {
                content: cid.clone(),
                family: pfn.into(),
                parent_family: parent,
                download: size(&pkg["MaxDownloadSizeInBytes"]),
                installed: size(&pkg["MaxInstallSizeInBytes"]),
            };
            if let Some(old) = packages.get(&cid) {
                if old.family != p.family || old.parent_family != p.parent_family {
                    return Err(invalid("Ambiguous Store content package"));
                }
                p.download = p.download.max(old.download);
                p.installed = p.installed.max(old.installed);
            }
            packages.insert(cid, p);
        }
    }
    if packages.len() > 128 || parents.len() > 128 || children.len() > 128 || bundles.len() > 256 {
        return Err(io::Error::new(io::ErrorKind::InvalidData,format!("Store content scope too large ({id}: packages={}, parents={}, children={}, bundles={})",packages.len(),parents.len(),children.len(),bundles.len())));
    }
    Ok(Product {
        id,
        title,
        kind,
        parents: parents.into_iter().collect(),
        children: children.into_iter().collect(),
        bundles: bundles.into_iter().collect(),
        packages: packages.into_values().collect(),
        license_only: declared && package_metadata_complete && !downloadable,
    })
}
struct Catalog {
    market: String,
    products: BTreeMap<String, Product>,
    seen: BTreeSet<String>,
    bytes: AtomicU64,
    start: Instant,
    agent: ureq::Agent,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    bundle_base: Option<String>,
}
impl Catalog {
    fn new(market: &str) -> Self {
        Self {
            market: market.into(),
            bundle_base: None,
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            products: BTreeMap::new(),
            seen: BTreeSet::new(),
            bytes: AtomicU64::new(0),
            start: Instant::now(),
            agent: ureq::Agent::config_builder()
                .https_only(true)
                .max_redirects(0)
                .timeout_global(Some(Duration::from_secs(15)))
                .build()
                .into(),
        }
    }
    fn fetch_batch(&self, batch: &[String]) -> io::Result<Vec<Product>> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Content discovery cancelled",
            ));
        }
        if self.start.elapsed() > Duration::from_secs(90) {
            return Err(invalid("Content metadata lookup timed out"));
        }
        let mut url =
            url::Url::parse("https://displaycatalog.mp.microsoft.com/v7.0/products").unwrap();
        url.query_pairs_mut()
            .append_pair("bigIds", &batch.join(","))
            .append_pair("market", &self.market)
            .append_pair("languages", "en-us,neutral");
        let response = self
            .agent
            .get(url.as_str())
            .call()
            .map_err(|_| invalid("Store add-on metadata unavailable"))?;
        let mut reader = response.into_body().into_reader();
        let mut raw = Vec::new();
        let mut chunk = [0u8; 32 * 1024];
        loop {
            let count = reader.read(&mut chunk)?;
            if count == 0 {
                break;
            }
            let total = self.bytes.fetch_add(count as u64, Ordering::Relaxed) + count as u64;
            if raw.len() + count > BODY as usize || total > 64 * 1024 * 1024 {
                return Err(invalid("Content metadata too large"));
            }
            if self.cancel.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Content discovery cancelled",
                ));
            }
            if self.start.elapsed() > Duration::from_secs(90) {
                return Err(invalid("Content metadata lookup timed out"));
            }
            raw.extend_from_slice(&chunk[..count]);
        }
        let value: Value =
            serde_json::from_slice(&raw).map_err(|_| invalid("Invalid Store content response"))?;
        let rows = value["Products"]
            .as_array()
            .filter(|rows| rows.len() <= batch.len())
            .ok_or_else(|| invalid("Invalid Store product response"))?;
        let mut seen = BTreeSet::new();
        let mut result = Vec::new();
        for row in rows {
            let product = parse_scoped(
                row,
                self.bundle_base.as_deref() == row["ProductId"].as_str(),
            )?;
            if !batch.contains(&product.id) || !seen.insert(product.id.clone()) {
                return Err(invalid("Unexpected Store content identity"));
            }
            result.push(product);
        }
        Ok(result)
    }
    fn load(&mut self, ids: impl IntoIterator<Item = String>) -> io::Result<()> {
        let ids: BTreeSet<_> = ids.into_iter().collect();
        if ids.iter().any(|s| !product_id(s)) || self.seen.union(&ids).count() > MAX_PRODUCTS {
            return Err(invalid(
                "Too many owned products for bounded content discovery",
            ));
        }
        let cache = CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
        let mut needed = Vec::new();
        {
            let mut saved = cache
                .lock()
                .map_err(|_| invalid("Content cache unavailable"))?;
            saved.retain(|_, (until, _)| *until > Instant::now());
            for id in ids {
                if self.seen.contains(&id) {
                    continue;
                }
                if let Some((_, product)) = saved.get(&(
                    self.market.clone(),
                    id.clone(),
                    self.bundle_base.as_deref() == Some(id.as_str()),
                )) {
                    self.seen.insert(id.clone());
                    if let Some(p) = product {
                        self.products.insert(id, p.clone());
                    }
                } else {
                    needed.push(id);
                }
            }
        }
        let batches: Vec<_> = needed.chunks(20).collect();
        for group in batches.chunks(4) {
            let catalog: &Catalog = self;
            let fetched: Vec<(Vec<String>, Vec<Product>)> = std::thread::scope(|scope| {
                let jobs: Vec<_> = group
                    .iter()
                    .map(|batch| {
                        scope.spawn(move || {
                            catalog
                                .fetch_batch(batch)
                                .map(|rows| (batch.to_vec(), rows))
                        })
                    })
                    .collect();
                jobs.into_iter()
                    .map(|job| {
                        job.join()
                            .map_err(|_| invalid("Store content request failed"))?
                    })
                    .collect::<io::Result<Vec<_>>>()
            })?;
            for (batch, products) in fetched {
                for product in products {
                    self.products.insert(product.id.clone(), product);
                }
                let mut saved = cache
                    .lock()
                    .map_err(|_| invalid("Content cache unavailable"))?;
                for id in &batch {
                    self.seen.insert(id.clone());
                    let p = self.products.get(id).cloned();
                    let until =
                        Instant::now() + Duration::from_secs(if p.is_some() { 300 } else { 30 });
                    saved.insert(
                        (
                            self.market.clone(),
                            id.clone(),
                            self.bundle_base.as_deref() == Some(id.as_str()),
                        ),
                        (until, p),
                    );
                }
                while saved.len() > 512 {
                    if let Some(key) = saved.keys().next().cloned() {
                        saved.remove(&key);
                    } else {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}
fn licensed(proof: &LibraryProof, id: &str) -> bool {
    let now = Utc::now();
    proof.expiry > now
        && proof
            .entries
            .get(id)
            .is_some_and(|(kind, until)| matches!(*kind, "owned" | "gamepass") && *until > now)
}
fn offers(
    products: &BTreeMap<String, Product>,
    base: &str,
    content: &str,
    proof: &LibraryProof,
) -> io::Result<Vec<Value>> {
    let base = products
        .get(base)
        .ok_or_else(|| invalid("Base game metadata unavailable"))?;
    let families: BTreeSet<_> = base
        .packages
        .iter()
        .filter(|p| p.content == content)
        .map(|p| p.family.as_str())
        .collect();
    if families.is_empty() {
        return Err(invalid("The selected base package family is unavailable"));
    }
    let mut result = Vec::new();
    for p in products.values().filter(|p| {
        p.id != base.id
            && matches!(p.kind.as_str(), "Durable" | "GameAddOn")
            && licensed(proof, &p.id)
    }) {
        let related = p.parents.iter().any(|id| *id == base.id);
        let candidates: Vec<_> = p
            .packages
            .iter()
            .filter(|pkg| {
                pkg.parent_family
                    .as_deref()
                    .is_some_and(|f| families.contains(f))
            })
            .collect();
        if candidates.len() == 1 && (related || p.parents.is_empty()) {
            let pkg = candidates[0];
            result.push(json!({"productId":p.id,"contentId":pkg.content,"title":p.title,"parentProductId":base.id,"mainPackageFamilyName":pkg.parent_family,"packageFamilyName":pkg.family,"downloadBytes":pkg.download,"installBytes":pkg.installed,"installable":true}));
        } else if related && p.license_only {
            result.push(json!({"productId":p.id,"title":p.title,"parentProductId":base.id,"installable":false,"licenseOnly":true}));
        }
    }
    if result.len() > 128 {
        return Err(invalid("Too many related add-ons"));
    }
    Ok(result)
}
pub(crate) fn populate(plan: &mut Value, proof: &LibraryProof) -> io::Result<()> {
    if !market_code(&proof.market) || plan["market"] != proof.market {
        return Err(invalid("Content market changed"));
    }
    if proof.entries.len() > MAX_OWNED_PRODUCTS {
        return Err(invalid("Too many owned products for content discovery"));
    }
    let choices = plan["choices"]
        .as_array()
        .ok_or_else(|| invalid("Missing base choices"))?;
    let ids = proof
        .entries
        .keys()
        .cloned()
        .chain(
            choices
                .iter()
                .filter_map(|r| r["productId"].as_str().map(str::to_owned)),
        )
        .chain(plan["rootProductId"].as_str().map(str::to_owned));
    let mut catalog = Catalog::new(&proof.market);
    catalog.load(ids)?;
    // Limit the related graph, not the account's entire licensed library.
    // Bundle membership discovers candidates, never grants an entitlement.
    let bases: BTreeSet<_> = choices
        .iter()
        .filter_map(|r| r["productId"].as_str().map(str::to_owned))
        .collect();
    let families: BTreeSet<_> = choices
        .iter()
        .flat_map(|choice| {
            catalog
                .products
                .get(choice["productId"].as_str().unwrap_or(""))
                .into_iter()
                .flat_map(|p| p.packages.iter())
                .filter(move |p| Some(p.content.as_str()) == choice["contentId"].as_str())
                .map(|p| p.family.clone())
        })
        .collect();
    let mut frontier: BTreeSet<_> = bases
        .iter()
        .cloned()
        .chain(plan["rootProductId"].as_str().map(str::to_owned))
        .chain(
            catalog
                .products
                .values()
                .filter(|p| {
                    (matches!(p.kind.as_str(), "Durable" | "GameAddOn")
                        && (p.parents.iter().any(|id| bases.contains(id))
                            || p.packages.iter().any(|pkg| {
                                pkg.parent_family
                                    .as_ref()
                                    .is_some_and(|id| families.contains(id))
                            })))
                        || (licensed(proof, &p.id)
                            && p.children.iter().any(|id| bases.contains(id)))
                })
                .map(|p| p.id.clone()),
        )
        .collect();
    let mut graph = BTreeSet::new();
    let mut depth = 0;
    while !frontier.is_empty() {
        if depth > 6 || graph.len() + frontier.len() > MAX_RELATED_PRODUCTS {
            return Err(invalid("Related content graph is too large or deep"));
        }
        graph.extend(frontier.iter().cloned());
        let children: BTreeSet<_> = frontier
            .iter()
            .filter_map(|id| catalog.products.get(id))
            .flat_map(|p| p.children.iter().cloned())
            .filter(|id| !graph.contains(id))
            .collect();
        catalog.load(children.iter().cloned())?;
        frontier = children;
        depth += 1;
    }
    for row in plan["choices"].as_array_mut().unwrap() {
        let base = row["productId"]
            .as_str()
            .ok_or_else(|| invalid("Invalid base choice"))?;
        let content = row["contentId"]
            .as_str()
            .ok_or_else(|| invalid("Invalid package choice"))?;
        row["addons"] = offers(&catalog.products, base, content, proof)?.into();
    }
    Ok(())
}
/// Fresh package binding against a real current proof obtained by the caller.
pub(crate) fn selected(
    base: &str,
    base_content: &str,
    addon: &str,
    content: &str,
    proof: &LibraryProof,
) -> io::Result<Value> {
    if ![base, addon].into_iter().all(product_id)
        || !content_id(base_content)
        || !content_id(content)
        || !market_code(&proof.market)
        || !licensed(proof, base)
        || !licensed(proof, addon)
    {
        return Err(invalid("The add-on needs current access to both products"));
    }
    let mut catalog = Catalog::new(&proof.market);
    catalog.load([base.into(), addon.into()])?;
    offers(&catalog.products, base, base_content, proof)?
        .into_iter()
        .find(|r| r["installable"] == true && r["productId"] == addon && r["contentId"] == content)
        .ok_or_else(|| invalid("The selected add-on package changed"))
}

/// Sealed public discovery result. It contains no entitlement grant; projection
/// requires a second fresh proof for the same account and market.
pub(crate) struct ContentDiscovery {
    products: BTreeMap<String, Product>,
    related: BTreeSet<String>,
    graph: BTreeSet<String>,
    account: String,
    market: String,
    base: String,
    name: String,
}
fn scoped(
    product: &Product,
    base: &str,
    declared: &BTreeSet<String>,
    families: &BTreeSet<String>,
) -> bool {
    matches!(product.kind.as_str(), "Durable" | "GameAddOn")
        && (declared.contains(&product.id)
            || product.parents.iter().any(|p| p == base)
            || product.packages.iter().any(|p| {
                p.parent_family
                    .as_ref()
                    .is_some_and(|f| families.contains(f))
            }))
}
pub(crate) fn discover_content(
    base: &Value,
    offer: Option<&str>,
    installed: &[String],
    proof: &LibraryProof,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> io::Result<ContentDiscovery> {
    let id = base["storeId"]
        .as_str()
        .filter(|s| product_id(s))
        .ok_or_else(|| invalid("Invalid installed base Store ID"))?;
    let name = base["name"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 200)
        .ok_or_else(|| invalid("Missing base package name"))?;
    let declared = base["related"]
        .as_array()
        .filter(|r| r.len() <= 128)
        .ok_or_else(|| invalid("Invalid base related-products scope"))?
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|s| product_id(s))
                .map(str::to_owned)
                .ok_or_else(|| invalid("Invalid related product"))
        })
        .collect::<io::Result<BTreeSet<_>>>()?;
    if proof.entries.len() > MAX_OWNED_PRODUCTS
        || !market_code(&proof.market)
        || proof.expiry <= Utc::now()
        || installed.len() > 128
        || installed.iter().any(|s| !product_id(s))
    {
        return Err(invalid("Invalid account-bound content discovery scope"));
    }
    let mut catalog = Catalog::new(&proof.market);
    catalog.cancel = cancel;
    catalog.bundle_base = Some(id.to_owned());
    let offer = offer.filter(|s| product_id(s));
    catalog.load(
        std::iter::once(id.to_owned())
            .chain(declared.iter().cloned())
            .chain(installed.iter().cloned())
            .chain(offer.map(str::to_owned))
            .chain(proof.entries.keys().cloned()),
    )?;
    let families = catalog
        .products
        .get(id)
        .into_iter()
        .flat_map(|p| p.packages.iter())
        .filter(|p| p.family.starts_with(&format!("{name}_")))
        .map(|p| p.family.clone())
        .collect::<BTreeSet<_>>();
    let mut related = declared.clone();
    related.extend(installed.iter().cloned());
    let mut frontier = BTreeSet::from([id.to_owned()]);
    frontier.extend(declared.iter().cloned());
    frontier.extend(offer.map(str::to_owned));
    frontier.extend(
        catalog
            .products
            .values()
            .filter(|p| {
                scoped(p, id, &declared, &families)
                    || (proof.entries.contains_key(&p.id) && p.children.iter().any(|c| c == id))
            })
            .map(|p| p.id.clone()),
    );
    let mut graph = BTreeSet::new();
    let mut depth = 0;
    while !frontier.is_empty() {
        if catalog.cancel.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Content discovery cancelled",
            ));
        }
        if depth > 6 || graph.len() + frontier.len() > 256 {
            return Err(invalid("Related content graph exceeds its bounds"));
        }
        let mut next = BTreeSet::new();
        for key in frontier {
            if !graph.insert(key.clone()) {
                continue;
            }
            if let Some(p) = catalog.products.get(&key) {
                if scoped(p, id, &declared, &families) {
                    related.insert(key.clone());
                }
                next.extend(p.children.iter().cloned());
                if key == id {
                    next.extend(p.bundles.iter().cloned());
                }
            }
        }
        next.retain(|key| !graph.contains(key));
        if graph.len() + next.len() > 256 {
            return Err(invalid("Related content graph exceeds its bounds"));
        }
        catalog.load(next.iter().cloned())?;
        frontier = next;
        depth += 1;
    }
    related.remove(id);
    if related.len() > 128 {
        return Err(invalid("Too many related content products"));
    }
    Ok(ContentDiscovery {
        products: catalog.products,
        related,
        graph,
        account: proof.account.clone(),
        market: proof.market.clone(),
        base: id.into(),
        name: name.into(),
    })
}
impl ContentDiscovery {
    pub(crate) fn selected_package(&self,proof:&LibraryProof,product:&str)->io::Result<Value>{
        let mut selected=self.items(proof,&[])?.into_iter().find(|row|row["productId"]==product&&row["status"]=="available"&&matches!(row["access"].as_str(),Some("owned"|"gamepass"))).ok_or_else(||invalid("A unique related PC package and current add-on license are required"))?;
        selected["parentProductId"]=json!(self.base);selected["installable"]=json!(true);Ok(selected)
    }

    pub(crate) fn items(
        &self,
        proof: &LibraryProof,
        installed: &[String],
    ) -> io::Result<Vec<Value>> {
        if proof.account != self.account
            || proof.market != self.market
            || proof.expiry <= Utc::now()
        {
            return Err(invalid(
                "The account or Store license context changed. Refresh content.",
            ));
        }
        let mut verify = BTreeSet::new();
        for root in &self.graph {
            if !licensed(proof, root) {
                continue;
            }
            let mut visited = BTreeSet::from([root.clone()]);
            let mut pending = self
                .products
                .get(root)
                .map(|p| p.children.clone())
                .unwrap_or_default();
            while let Some(id) = pending.pop() {
                if !visited.insert(id.clone()) {
                    continue;
                }
                if visited.len() > 256 {
                    return Err(invalid("Related license-check graph exceeds its bound"));
                }
                if self.related.contains(&id) {
                    verify.insert(id.clone());
                }
                if let Some(p) = self.products.get(&id) {
                    pending.extend(p.children.iter().cloned());
                }
            }
        }
        let families = self
            .products
            .get(&self.base)
            .into_iter()
            .flat_map(|p| p.packages.iter())
            .filter(|p| p.family.starts_with(&format!("{}_", self.name)))
            .map(|p| p.family.as_str())
            .collect::<BTreeSet<_>>();
        let mut items = Vec::new();
        for id in &self.related {
            let product = self.products.get(id);
            let title = product.map(|p| p.title.as_str()).unwrap_or(id);
            let access = proof
                .entries
                .get(id)
                .filter(|_| licensed(proof, id))
                .map(|(kind, _)| *kind);
            let bundle = product.is_some_and(|p| p.kind == "Durable" && !p.children.is_empty());
            let license_only = product.is_some_and(|p| p.kind == "Durable" && p.license_only);
            let packages = product
                .filter(|p| matches!(p.kind.as_str(), "Durable" | "GameAddOn"))
                .map(|p| {
                    p.packages
                        .iter()
                        .filter(|pkg| {
                            pkg.parent_family
                                .as_deref()
                                .is_some_and(|f| families.contains(f))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let package = (packages.len() == 1).then(|| packages[0]);
            let (mut status,mut note)=match (access,verify.contains(id),bundle,license_only,package.is_some()){
    (None,true,true,_,_)=>("bundle","Included in an active offer. Its related add-ons are listed separately; bundle metadata is not an ownership grant."),
    (None,true,_,true,_)=>("license-only","Included in an active offer. No download is needed, but the game must verify this license through the runtime."),
    (None,true,_,_,true)=>("verify","Included in an active offer. The add-on license must be verified before downloading."),
    (None,_,_,_,_)=>("unlicensed","No active account license was verified."),
    (Some(_),_,true,_,_)=>("bundle","Content bundle. Its related add-ons are listed separately."),
    (Some(_),_,_,true,_)=>("license-only","No download required. The game must verify this license through the runtime."),
    (Some(_),_,_,_,true)=>("available","A related PC package and current license were verified. Standalone add-on installation is not available yet."),
    _=>("unsupported","No unambiguous related PC MSIXVC content package was verified."),
   };
            if installed.iter().any(|p| p == id) {
                if status == "verify" {
                    note="Installed files retained. A fresh add-on license check is required before repair.";
                } else {
                    status = "installed";
                    note = if access.is_some() {
                        "Installed. The runtime verifies its license when requested."
                    } else {
                        "Installed files retained, but no active account license was verified."
                    };
                }
            }
            let mut row = json!({"productId":id,"title":title,"status":status,"note":note,"installable":false});
            if let Some(access) = access {
                row["access"] = json!(access);
            }
            if let Some(package) = package {
                row["contentId"] = json!(package.content);
                row["packageFamilyName"] = json!(package.family);
                row["downloadBytes"] = json!(package.download);
                row["installBytes"] = json!(package.installed);
            }
            items.push(row);
        }
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn content_feature_requires_rights_and_an_unambiguous_parent_family() {
        let mut raw = json!({"ProductId":"AAA000000003","ProductType":"Durable","DisplaySkuAvailabilities":[{"Sku":{"Properties":{"IsTrial":false,"Packages":null}}}]});
        // Match original contentOffers: an explicit null declares no payload.
        // Missing metadata and unsupported platform packages remain unknown.
        assert!(parse(&raw).unwrap().license_only);
        raw["DisplaySkuAvailabilities"][0]["Sku"]["Properties"]["Packages"] = json!([]);
        assert!(parse(&raw).unwrap().license_only);
        let base = "AAA000000001";
        let addon = "AAA000000002";
        let cid = "12345678-1234-abcd-9876-123456789abc";
        let package = |id: &str, family: &str, parent: Option<&str>| Package {
            content: id.into(),
            family: family.into(),
            parent_family: parent.map(str::to_owned),
            download: Some(10),
            installed: Some(20),
        };
        let mut products = BTreeMap::new();
        products.insert(
            base.into(),
            Product {
                id: base.into(),
                title: "Base".into(),
                kind: "Game".into(),
                parents: vec![],
                children: vec![],
                bundles: vec![],
                packages: vec![package(cid, "Fixture.Base_publisher", None)],
                license_only: false,
            },
        );
        products.insert(
            addon.into(),
            Product {
                id: addon.into(),
                title: "Add-on".into(),
                kind: "Durable".into(),
                parents: vec![base.into()],
                children: vec![],
                bundles: vec![],
                packages: vec![package(
                    "22345678-1234-abcd-9876-123456789abc",
                    "Fixture.Addon_publisher",
                    Some("Fixture.Base_publisher"),
                )],
                license_only: false,
            },
        );
        let later = Utc::now() + chrono::Duration::minutes(5);
        let mut proof = LibraryProof {
            purchased_roots: Default::default(),
            account: "fixture".into(),
            market: "CZ".into(),
            checked_at: String::new(),
            expiry: later,
            entries: [
                (base.into(), ("owned", later)),
                (addon.into(), ("owned", later)),
            ]
            .into(),
        };
        assert_eq!(offers(&products, base, cid, &proof).unwrap().len(), 1);
        proof.entries.remove(addon);
        assert!(offers(&products, base, cid, &proof).unwrap().is_empty());
        proof.entries.insert(addon.into(), ("owned", later));
        products.get_mut(addon).unwrap().packages[0].parent_family =
            Some("Other.Base_publisher".into());
        assert!(offers(&products, base, cid, &proof).unwrap().is_empty());
        let product = products.get_mut(addon).unwrap();
        product.packages.clear();
        product.license_only = true;
        let only = offers(&products, base, cid, &proof).unwrap();
        assert_eq!(only.len(), 1);
        assert_eq!(only[0]["licenseOnly"], true);
        assert_eq!(only[0]["installable"], false);
        proof.expiry = Utc::now() - chrono::Duration::seconds(1);
        assert!(offers(&products, base, cid, &proof).unwrap().is_empty());
    }
}

#[cfg(test)]
mod discovery_tests {
    use super::*;
    fn product(id: &str, kind: &str) -> Product {
        Product {
            id: id.into(),
            title: id.into(),
            kind: kind.into(),
            parents: vec![],
            children: vec![],
            bundles: vec![],
            packages: vec![],
            license_only: false,
        }
    }
    fn fixture() -> (ContentDiscovery, LibraryProof) {
        let base = "AAA000000001";
        let addon = "BBB000000002";
        let bundle = "CCC000000003";
        let mut b = product(base, "Game");
        b.packages.push(Package {
            content: "12345678-1234-abcd-9876-123456789abc".into(),
            family: "Fixture.Base_pub".into(),
            parent_family: None,
            download: None,
            installed: None,
        });
        let mut a = product(addon, "Durable");
        a.parents.push(base.into());
        a.license_only = true;
        let mut pack = product(bundle, "Durable");
        pack.children.push(addon.into());
        let discovery = ContentDiscovery {
            products: [(base.into(), b), (addon.into(), a), (bundle.into(), pack)].into(),
            related: BTreeSet::from([addon.into()]),
            graph: BTreeSet::from([base.into(), bundle.into(), addon.into()]),
            account: "fixture".into(),
            market: "CZ".into(),
            base: base.into(),
            name: "Fixture.Base".into(),
        };
        let until = Utc::now() + chrono::Duration::seconds(50);
        let proof = LibraryProof {
            purchased_roots: Default::default(),
            account: "fixture".into(),
            market: "CZ".into(),
            checked_at: String::new(),
            expiry: until,
            entries: [(bundle.into(), ("owned", until))].into(),
        };
        (discovery, proof)
    }
    #[test]
    fn unrelated_bundle_edges_do_not_abort_discovery_and_base_edges_keep_graph_budget() {
        let edges = (0..131)
            .map(|i| json!({"RelationshipType":"Bundle","RelatedProductId":format!("B{i:011}")}))
            .collect::<Vec<_>>();
        let raw = json!({"ProductId":"AAA000000001","ProductType":"Game","MarketProperties":[{"RelatedProducts":edges}]});
        assert!(parse_scoped(&raw, false).unwrap().bundles.is_empty());
        assert_eq!(parse_scoped(&raw, true).unwrap().bundles.len(), 131);
        let mut too_many = raw.clone();
        too_many["MarketProperties"][0]["RelatedProducts"] = (0..257)
            .map(|i| json!({"RelationshipType":"Bundle","RelatedProductId":format!("B{i:011}")}))
            .collect::<Vec<_>>()
            .into();
        assert!(parse_scoped(&too_many, true).is_err());
        assert!(parse_scoped(&too_many, false).is_ok());
    }

    #[test]
    fn explicit_null_packages_are_license_only_but_missing_or_other_platform_packages_are_not() {
        let value = json!({"ProductId":"BBB000000002","ProductType":"Durable","LocalizedProperties":[{"ProductTitle":"Actual metadata"}],"DisplaySkuAvailabilities":[{"Sku":{"Properties":{"IsTrial":false,"Packages":null}}}]});
        assert!(parse(&value).unwrap().license_only);
        let mut missing = value.clone();
        missing["DisplaySkuAvailabilities"][0]["Sku"]["Properties"]
            .as_object_mut()
            .unwrap()
            .remove("Packages");
        assert!(!parse(&missing).unwrap().license_only);
        let mut xbox = value.clone();
        xbox["DisplaySkuAvailabilities"][0]["Sku"]["Properties"]["Packages"] = json!([{"PackageFormat":"MSIXVC","Architectures":["x64"],"PlatformDependencies":[{"PlatformName":"Windows.Xbox"}]}]);
        assert!(!parse(&xbox).unwrap().license_only);
    }
    #[test]
    fn bundle_membership_and_installed_files_never_grant_ownership_and_fresh_account_is_required() {
        let (d, mut proof) = fixture();
        let item = d.items(&proof, &[]).unwrap().remove(0);
        assert_eq!(item["status"], "license-only");
        assert!(item.get("access").is_none());
        assert_eq!(item["installable"], false);
        proof.entries.clear();
        let item = d.items(&proof, &["BBB000000002".into()]).unwrap().remove(0);
        assert_eq!(item["status"], "installed");
        assert!(item.get("access").is_none());
        let until = proof.expiry;
        proof
            .entries
            .insert("BBB000000002".into(), ("owned", until));
        assert_eq!(d.items(&proof, &[]).unwrap()[0]["access"], "owned");
        proof.account = "different".into();
        assert!(d.items(&proof, &[]).is_err());
        proof.account = "fixture".into();
        proof.expiry = Utc::now() - chrono::Duration::seconds(1);
        assert!(d.items(&proof, &[]).is_err());
    }
    #[test]
    fn ambiguous_or_wrong_parent_package_is_not_offered_and_install_is_never_faked() {
        let (mut d, mut proof) = fixture();
        proof
            .entries
            .insert("BBB000000002".into(), ("owned", proof.expiry));
        let addon = d.products.get_mut("BBB000000002").unwrap();
        addon.license_only = false;
        addon.packages.push(Package {
            content: "22345678-1234-abcd-9876-123456789abc".into(),
            family: "Fixture.Addon_pub".into(),
            parent_family: Some("Other.Base_pub".into()),
            download: Some(10),
            installed: Some(20),
        });
        assert_eq!(d.items(&proof, &[]).unwrap()[0]["status"], "unsupported");
        d.products.get_mut("BBB000000002").unwrap().packages[0].parent_family =
            Some("Fixture.Base_pub".into());
        let item = d.items(&proof, &[]).unwrap().remove(0);
        assert_eq!(item["status"], "available");
        assert_eq!(item["installable"], false);
        let mut second = d.products["BBB000000002"].packages[0].clone();
        second.content = "32345678-1234-abcd-9876-123456789abc".into();
        d.products
            .get_mut("BBB000000002")
            .unwrap()
            .packages
            .push(second);
        assert_eq!(d.items(&proof, &[]).unwrap()[0]["status"], "unsupported");
    }
}
