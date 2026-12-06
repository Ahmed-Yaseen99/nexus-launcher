//! Public Store descriptions for verified account products. Descriptions never grant access.
use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::path::Path;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use serde_json::{json, Map, Value};
use url::Url;

use crate::core_account;
use crate::core_entitlements::{effective_market, library_proof, market_code, product_id, LibraryProof, VerifyError};

#[path="core_owned_bundles.rs"]
pub(crate) mod bundles;

const PAGE: usize = 60;
const BATCH: usize = 25;
const LIMIT: usize = 8_000_000;
const ENDPOINT: &str = "https://displaycatalog.mp.microsoft.com/v7.0/products";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Error {
    Arguments, OrderUnavailable, CursorExpired, Expired, Catalog, Verify(VerifyError),
}

fn catalog_error() -> io::Error { io::Error::other("Microsoft Store metadata unavailable") }

fn image(item: &Value,purposes:&[&str]) -> Option<String> {
    let images = item["Images"].as_array()?;
    for &purpose in purposes {
        for image in images.iter().take(200).filter(|entry| entry["ImagePurpose"] == purpose) {
            let Some(raw) = image["Uri"].as_str().filter(|url| url.len() <= 2048) else { continue };
            let absolute = if raw.starts_with("//") { format!("https:{raw}") } else { raw.to_owned() };
            if crate::images::is_allowed(&absolute) { return Some(absolute); }
        }
    }
    None
}

/// A positive Library badge requires one real package on this game's full SKU.
/// Missing data and bundle references defer to the separate install-plan lookup.
fn has_direct_pc_package(game: &Value) -> bool {
    let ordinary = |props: &Value| ["IsDemo", "IsTrial", "IsPreOrder"].iter()
        .all(|key| props.get(*key).is_none_or(|flag| flag.as_bool() == Some(false)));
    if !matches!(game["ProductType"].as_str(),Some("Game"|"Bundle")) || game.get("Properties").is_some_and(|props| !props.is_object() || !ordinary(props)) { return false; }
    game["DisplaySkuAvailabilities"].as_array().is_some_and(|rows| rows.iter().any(|row| {
        let sku = &row["Sku"];
        let props = &sku["Properties"];
        sku["SkuType"].as_str().is_some_and(|kind|!kind.is_empty()&&!kind.eq_ignore_ascii_case("trial")&&!kind.eq_ignore_ascii_case("demo")) && ordinary(props)
            && props["Packages"].as_array().is_some_and(|packages| packages.iter().any(|pkg| {
                pkg["PackageFormat"].as_str().is_some_and(|s| s.eq_ignore_ascii_case("MSIXVC"))
                    && pkg["ContentId"].as_str().is_some_and(|id| id.len()==36&&id!="00000000-0000-0000-0000-000000000000"&&crate::core_package_plan::content_id(&id.to_ascii_lowercase()))
                    && pkg["PlatformDependencies"].as_array().is_some_and(|deps| deps.iter().any(|dep| dep["PlatformName"] == "Windows.Desktop"))
                    && pkg["Architectures"].as_array().is_some_and(|rows|rows.iter().any(|arch|arch=="x64"))
            }))
    }))
}

// A complete catalogue can prove there are no compatible direct packages.
// None is an unresolved check; Some(false) is a declared-empty wrapper.
fn incompatible_direct_packages(game: &Value) -> Option<bool> {
    let mut eligible = false;
    let mut any_package = false;
    for entry in game["DisplaySkuAvailabilities"].as_array()? {
        let sku = &entry["Sku"];
        let props = &sku["Properties"];
        let kind=sku["SkuType"].as_str().filter(|s|!s.is_empty())?;
        if ["IsTrial","IsDemo","IsPreOrder"].iter().any(|k| props[*k] == true)
            || ["trial","demo"].iter().any(|k|kind.eq_ignore_ascii_case(k)) { continue; }
        eligible = true;
        let packages=match props.get("Packages")? {Value::Null=>continue,Value::Array(rows)=>rows,_=>return None};
        for pkg in packages {
            let format = pkg["PackageFormat"].as_str().filter(|s|!s.is_empty())?;
            let deps = pkg["PlatformDependencies"].as_array().filter(|a|!a.is_empty())?;
            let desktop = deps.iter().any(|d| d["PlatformName"] == "Windows.Desktop");
            if desktop && format.eq_ignore_ascii_case("MSIXVC") && pkg["Architectures"].as_array().is_none_or(|list|list.is_empty()||list.iter().any(|arch|arch=="x64")) { return None; }
            let known_format=["Appx","AppxBundle","EAppx","EAppxBundle","Xap","Xvc","Msix","MsixBundle","Msixvc"]
                .iter().any(|kind|format.eq_ignore_ascii_case(kind));
            let known_platform=deps.iter().all(|d|d["PlatformName"].as_str().is_some_and(|s|
                s.starts_with("Xbox.")||matches!(s,"Windows.Xbox"|"Windows.Desktop"|"Windows.Universal"|"Windows.WindowsPhone8x")));
            let only_console=deps.iter().all(|d|d["PlatformName"].as_str().is_some_and(|s|s=="Windows.Xbox"||s.starts_with("Xbox.")));
            if !known_platform || (!known_format && !only_console) {return None;}
            any_package = true;
        }
    }
    eligible.then_some(any_package)
}
pub(crate) fn xbox_title_id(product:&Value)->Option<String>{
    let rows=product["AlternateIds"].as_array().filter(|rows|rows.len()<=100)?;let mut ids=HashSet::new();
    for row in rows.iter().filter(|row|row["IdType"]=="XboxTitleId"){
        let id=row["Value"].as_str().filter(|s|!s.is_empty()&&s.len()<=10&&s.bytes().all(|b|b.is_ascii_digit()))?.parse::<u32>().ok().filter(|id|*id>0)?;
        ids.insert(id.to_string());
    }
    if ids.len()==1{ids.into_iter().next()}else{None}
}
fn text(value:&Value,limit:usize)->Option<String>{
    let value=value.as_str()?.trim();if value.is_empty(){return None;}
    let mut end=value.len().min(limit);while !value.is_char_boundary(end){end-=1;}
    Some(value[..end].to_owned())
}
fn public_offer(product:&Value)->Value{
    let props=&product["Properties"];
    let blocked=props["IsDemo"]==true||props["IsTrial"]==true;
    let (mut retail,mut paid,mut free,mut unknown,mut trial)=(false,false,false,false,false);
    for row in product["DisplaySkuAvailabilities"].as_array().into_iter().flatten(){
        let sku=&row["Sku"];if !sku.is_object(){continue;}
        let props=&sku["Properties"];let kind=sku["SkuType"].as_str().unwrap_or("");
        if props["IsTrial"]==true||props["IsDemo"]==true||["trial","demo"].iter().any(|k|kind.eq_ignore_ascii_case(k)){trial=true;continue;}
        if props["IsPreOrder"]==true{continue;}retail=true;
        let offers=row["Availabilities"].as_array();let mut zero=offers.is_some_and(|a|!a.is_empty());
        for offer in offers.into_iter().flatten(){
            let price=&offer["OrderManagementData"]["Price"];
            let values:Vec<_>=["MSRP","ListPrice","BasePrice"].iter().filter_map(|k|price[*k].as_f64().filter(|v|v.is_finite()&&*v>=0.0)).collect();
            let positive=values.iter().any(|v|*v>0.0);paid|=positive;
            let malformed=["MSRP","ListPrice","BasePrice"].iter().any(|k|price.get(*k).is_some_and(|v|v.as_f64().is_none_or(|v|!v.is_finite()||v<0.0)));
            if values.is_empty()||positive||malformed{zero=false;}
        }
        if zero{free=true;}else{unknown=true;}
    }
    json!({"blocked":blocked||(trial&&!retail),"paidOrUnknown":paid||unknown,"free":free})
}
#[cfg(test)]
fn products(data:&Value,wanted:&[&str])->io::Result<Vec<Value>>{normalize_products(data,wanted,false,None)}
fn normalize_products(data: &Value, wanted: &[&str], all_types:bool, market:Option<&str>) -> io::Result<Vec<Value>> {
    let list = data["Products"].as_array().filter(|rows| rows.len() <= 1024).ok_or_else(catalog_error)?;
    let mut unique: HashMap<&str, Value> = HashMap::new();
    let mut seen = HashSet::new();
    for row in list {
        let Some(id) = row["ProductId"].as_str().filter(|id| wanted.contains(id)) else { continue };
        if !seen.insert(id) { unique.remove(id); continue; }
        let kind=row["ProductType"].as_str().unwrap_or("");
        if kind!="Game"&&(!all_types||!matches!(kind,"Bundle"|"GameAddOn"|"Durable")){continue;}
        let item = &row["LocalizedProperties"][0];
        let Some(title) = item["ProductTitle"].as_str().map(str::trim)
            .filter(|title| !title.is_empty() && *title != id && title.len() <= 512 && !title.chars().any(char::is_control)) else { continue };
        let mut screenshots=Vec::new();
        if let Some(images)=item["Images"].as_array(){
            for entry in images.iter().take(200).filter(|entry|entry["ImagePurpose"]=="Screenshot"){
                if let Some(url)=image(&json!({"Images":[entry]}),&["Screenshot"]){if !screenshots.contains(&url){screenshots.push(url);}}
                if screenshots.len()==24{break;}
            }
        }
        let categories:Vec<_>=row["Properties"]["Categories"].as_array().into_iter().flatten().take(12).filter_map(|v|text(v,80)).collect();
        let mut references=Vec::new();
        let mut complete_references=true;
        for sku in row["DisplaySkuAvailabilities"].as_array().into_iter().flatten(){
            let props=&sku["Sku"]["Properties"];let kind=sku["Sku"]["SkuType"].as_str().unwrap_or("");
            if ["IsTrial","IsDemo","IsPreOrder"].iter().any(|k|props[*k]==true)||["trial","demo"].iter().any(|k|kind.eq_ignore_ascii_case(k)){continue;}
            if props.get("BundledSkus").is_some_and(|v|!v.is_array()&&!v.is_null()) {complete_references=false;}
            for reference in props["BundledSkus"].as_array().into_iter().flatten(){
                if let Some(child)=reference["BigId"].as_str().map(str::to_ascii_uppercase).filter(|id|product_id(id)){if !references.contains(&child){references.push(child);}}
                else {complete_references=false;}
            }
        }
        if references.len()>512{return Err(catalog_error());}
        let mut card = json!({"productId":id,"title":title,"productType":kind,"bundleRefs":references,"productGroupId":text(&row["Properties"]["ProductGroupId"],256).map(|id|id.to_ascii_lowercase()),
            "posterUrl":image(item,&["BoxArt","TitledPoster","Poster","FeaturePromotionalSquareArt"]),
            "squareUrl":image(item,&["BoxArt","FeaturePromotionalSquareArt","Logo"]),
            "heroUrl":image(item,&["TitledHeroArt","SuperHeroArt","Hero","Screenshot"]),
            "publisher":text(&item["PublisherName"],512),"description":text(&item["ProductDescription"],64_000).unwrap_or_default(),
            "releaseDate":text(&row["MarketProperties"][0]["OriginalReleaseDate"],128),"categories":categories,"screenshots":screenshots,
            "storeUrl":format!("https://www.xbox.com/games/store/a/{id}"),"publicOffer":public_offer(row),
            "xboxTitleId":xbox_title_id(row),
            "installability":"unknown","supportNote":"PC package support has not been verified."});
        if has_direct_pc_package(row) {
            card["installability"] = "supported".into();
            card["packageFormat"] = "MSIXVC".into();
            card["supportNote"] = "The Store lists a direct PC package. Installation still requires a verified package and license.".into();
        } else if let Some(any_package)=incompatible_direct_packages(row) {
            card["directPackagesExcluded"]=true.into();
            if complete_references && card["bundleRefs"].as_array().is_some_and(Vec::is_empty) && any_package {
                card["installability"] = "unsupported".into();
                card["supportNote"] = "The Store lists no supported Windows.Desktop MSIXVC package for this title.".into();
            }
        }
        card["bundleReferencesComplete"]=complete_references.into();
        if let Some(market)=market {bundles::annotate(&mut card,row,market);}
        unique.insert(id, card);
    }
    Ok(wanted.iter().filter_map(|id| unique.remove(id)).collect())
}

pub(crate) fn fetch_metadata(ids: &[&str], market: &str) -> io::Result<Vec<Value>> {
    fetch_metadata_mode(ids, market, false)
}

fn fetch_metadata_mode(ids: &[&str], market: &str, parallel: bool) -> io::Result<Vec<Value>> {
    if ids.len() > PAGE || !market_code(market) || ids.iter().any(|id| !product_id(id)) { return Err(catalog_error()); }
    if ids.is_empty() { return Ok(Vec::new()); }
    static AGENT:std::sync::OnceLock<ureq::Agent>=std::sync::OnceLock::new();
    let agent=AGENT.get_or_init(||ureq::Agent::config_builder().https_only(true).max_redirects(0)
        .timeout_global(Some(Duration::from_secs(8))).build().into());
    public_batches(ids, parallel, |batch| {
        let mut url = Url::parse(ENDPOINT).map_err(|_| catalog_error())?;
        url.query_pairs_mut().append_pair("bigIds", &batch.join(",")).append_pair("market", market).append_pair("languages", "en-us,neutral");
        let response = agent.get(url.as_str()).header("Accept", "application/json").call().map_err(|_| catalog_error())?;
        if response.status().as_u16() != 200 { return Err(catalog_error()); }
        let mut raw = Vec::new();
        response.into_body().into_reader().take(LIMIT as u64 + 1).read_to_end(&mut raw).map_err(|_| catalog_error())?;
        if raw.len() > LIMIT { return Err(catalog_error()); }
        let body: Value = serde_json::from_slice(&raw).map_err(|_| catalog_error())?;
        normalize_products(&body,batch,true,Some(market))
    })
}

fn public_batches(ids: &[&str], parallel: bool, fetch: impl Fn(&[&str]) -> io::Result<Vec<Value>> + Sync) -> io::Result<Vec<Value>> {
    // Callers validate PAGE; only the Library worker fans its requests out
    // (at most three 25-ID requests). Preserve deterministic input order.
    let mut result = Vec::new();
    if parallel && ids.len() > BATCH {
        std::thread::scope(|scope| -> io::Result<()> {
            let fetch = &fetch;
            let jobs = ids.chunks(BATCH).map(|batch| scope.spawn(move || fetch(batch))).collect::<Vec<_>>();
            for job in jobs { result.extend(job.join().map_err(|_| catalog_error())??); }
            Ok(())
        })?;
    } else {
        for batch in ids.chunks(BATCH) { result.extend(fetch(batch)?); }
    }
    Ok(result)
}

pub(crate) fn metadata(ids:&[&str],market:&str)->io::Result<Vec<Value>>{Ok(resolved_metadata(ids,market)?.into_iter().filter(|row|row["productType"]=="Game").collect())}
// Store editions are often wrappers, not the downloadable base product.
// Resolve the same bounded official bundle graph as the original launcher.
pub(crate) fn resolved_metadata(ids:&[&str],market:&str)->io::Result<Vec<Value>>{
    resolved_metadata_mode(ids, market, false)
}

fn resolved_metadata_mode(ids:&[&str],market:&str,parallel:bool)->io::Result<Vec<Value>>{
    let mut roots=catalog_metadata_mode(ids,market,parallel)?;
    let mut details:HashMap<String,Value>=roots.iter().filter_map(|v|Some((v["productId"].as_str()?.to_owned(),v.clone()))).collect();
    let mut requested:HashSet<String>=details.keys().cloned().collect();
    let deadline=std::time::Instant::now()+Duration::from_secs(35);
    for _ in 0..6{
        let mut needed=Vec::new();
        for row in details.values(){for id in row["bundleRefs"].as_array().into_iter().flatten().filter_map(Value::as_str){
            if requested.len()>=512{break;}if requested.insert(id.to_owned()){needed.push(id.to_owned());}
        }}
        if needed.is_empty()||std::time::Instant::now()>=deadline{break;}
        for chunk in needed.chunks(60){if std::time::Instant::now()>=deadline{break;}let refs:Vec<_>=chunk.iter().map(String::as_str).collect();
            if let Ok(rows)=catalog_metadata_mode(&refs,market,parallel){for row in rows{if let Some(id)=row["productId"].as_str(){details.insert(id.to_owned(),row);}}}
        }
    }
    for row in &mut roots {project_bundle_support(row,&details);}
    Ok(roots)
}

fn project_bundle_support(row:&mut Value,details:&HashMap<String,Value>) {
    fn supported(id:&str,map:&HashMap<String,Value>,visited:&mut HashSet<String>)->Option<String>{
        if visited.len()>6||!visited.insert(id.to_owned()){return None;}
        let row=map.get(id)?;if row["installability"]=="supported"{return Some(id.to_owned());}
        let refs=row["bundleRefs"].as_array()?;
        let found=refs.iter().filter_map(Value::as_str).find_map(|child|supported(child,map,&mut visited.clone()));
        found.map(|target|if refs.len()==1{target}else{id.to_owned()})
    }
    fn all_bases_incompatible(id:&str,map:&HashMap<String,Value>,ancestors:&mut Vec<String>,budget:&mut usize)->bool {
        let Some(row)=map.get(id) else{return false;};
        if *budget==0 || ancestors.len()>=6 || ancestors.iter().any(|s|s==id) {return false;}
        *budget-=1;
        let addon=matches!(row["productType"].as_str(),Some("GameAddOn"|"Durable"));
        if row["installability"]=="unsupported" {return true;}
        if row["installability"]=="supported" || row["bundleReferencesComplete"]!=true
            || (!addon && row["directPackagesExcluded"]!=true) {return false;}
        let Some(refs)=row["bundleRefs"].as_array() else{return false;};
        if refs.is_empty() {return addon;}
        ancestors.push(id.into());
        let complete=refs.iter().all(|child|child.as_str().is_some_and(|child|all_bases_incompatible(child,map,ancestors,budget)));
        ancestors.pop();
        complete
    }
    if row["installability"]=="supported" {return;}
    let Some(id)=row["productId"].as_str() else{return;};
    if let Some(target)=supported(id,details,&mut HashSet::new()) {
        row["installability"]="supported".into();row["packageFormat"]="MSIXVC".into();
        row["supportNote"]="The Store edition resolves to a verified Windows.Desktop MSIXVC package. Installation still verifies the selected package and current license.".into();
        if row["productId"]!=target{row["installProductId"]=target.into();}
    } else if row["installability"]=="unknown" && all_bases_incompatible(id,details,&mut Vec::new(),&mut 512) {
        row["installability"]="unsupported".into();
        row["supportNote"]="No base game in this Store edition provides a supported Windows.Desktop MSIXVC package.".into();
    }
}
pub(crate) fn catalog_metadata(ids:&[&str],market:&str)->io::Result<Vec<Value>>{
    catalog_metadata_mode(ids, market, false)
}

fn catalog_metadata_mode(ids:&[&str],market:&str,parallel:bool)->io::Result<Vec<Value>>{
    use std::sync::{Mutex,OnceLock};use std::time::Instant;
    type Cache=HashMap<(String,String),(Instant,Value)>;
    static CACHE:OnceLock<Mutex<Cache>>=OnceLock::new();
    if ids.len()>PAGE||!market_code(market)||ids.iter().any(|id|!product_id(id)){return Err(catalog_error());}
    let cache=CACHE.get_or_init(||Mutex::new(HashMap::new()));let now=Instant::now();let mut found=HashMap::new();
    {let locked=cache.lock().map_err(|_|catalog_error())?;
        for id in ids{if let Some((at,value))=locked.get(&(market.to_owned(),(*id).to_owned())).filter(|(at,_)|now.duration_since(*at)<Duration::from_secs(600)){let _=at;found.insert((*id).to_owned(),value.clone());}}
    }
    let missing:Vec<_>=ids.iter().copied().filter(|id|!found.contains_key(*id)).collect();
    if !missing.is_empty(){
        let fetched=if parallel { fetch_metadata_mode(&missing,market,true)? } else { fetch_metadata(&missing,market)? };
        let mut locked=cache.lock().map_err(|_|catalog_error())?;
        for value in fetched{
            let Some(id)=value["productId"].as_str().map(str::to_owned)else{continue;};
            if locked.len()>=192{if let Some(key)=locked.iter().min_by_key(|(_,entry)|entry.0).map(|(key,_)|key.clone()){locked.remove(&key);}}
            locked.insert((market.to_owned(),id.clone()),(Instant::now(),value.clone()));found.insert(id,value);
        }
    }
    Ok(ids.iter().filter_map(|id|found.get(*id).cloned()).collect())
}
pub(crate) fn recent_ids(market:&str)->io::Result<Vec<String>>{recent::fetch(market).map_err(|_|catalog_error())}
#[path = "core_library_recent.rs"]
mod recent;

struct Request<'a> { kind: &'a str, cursor: Option<&'a str>, refresh: bool, recent: bool }

impl<'a> Request<'a> {
    fn parse(args: &'a [Value]) -> Result<Self, Error> {
        let [kind,cursor,refresh,sort] = args else { return Err(Error::Arguments) };
        let kind = kind.as_str().filter(|k| matches!(*k, "all" | "owned" | "gamepass" | "other")).ok_or(Error::Arguments)?;
        let cursor = if cursor.is_null() { None } else { Some(cursor.as_str().filter(|c| !c.is_empty() && c.len() <= 64).ok_or(Error::Arguments)?) };
        let refresh = refresh.as_bool().ok_or(Error::Arguments)?;
        let recent = match (sort, kind) {
            (Value::Null, _) => false,
            (Value::String(order), "gamepass") if order == "recent-gamepass" => true,
            _ => return Err(Error::Arguments),
        };
        Ok(Self { kind, cursor: if refresh { None } else { cursor }, refresh, recent })
    }
}

#[derive(Default)]
pub(crate) struct Library { generation: u64, current: Option<LibraryProof>, recent_ids: Option<Vec<String>>, display_binding: Option<String> }

impl Library {
    pub(crate) fn clear(&mut self) { self.current = None; self.recent_ids = None; self.display_binding = None; }
    pub(crate) fn current_account(&self) -> Option<&str> {
        self.current.as_ref().map(|proof| proof.account.as_str())
    }

    fn replace(&mut self, proof: LibraryProof) -> Result<(), Error> {
        self.generation = self.generation.checked_add(1).ok_or(Error::Expired)?;
        self.recent_ids = None;
        self.display_binding = None;
        self.current = Some(proof);
        Ok(())
    }

    /// The signer still holds the exclusive profile lease. Use the Store response
    /// that confirmed authorization, rather than dropping the lock and fetching it again.
    pub(crate) fn after_login(&mut self, profile: &Path, market: &str, lease: &std::fs::File) -> Result<Value, Error> {
        self.clear();
        let proof = crate::core_entitlements::confirm_license_login_locked(profile, market, lease).map_err(Error::Verify)?;
        self.replace(proof)?;
        let first = self.current_page(profile, Request { kind: "all", cursor: None, refresh: false, recent: false })
            .and_then(|page| crate::core_entitlements::lease_owner(profile, lease).map(|_| page).map_err(Error::Verify));
        if first.is_err() { self.clear(); }
        first
    }

    pub(crate) fn prepare(&mut self, profile: &Path, market: &str, args: &[Value]) -> Result<(), Error> {
        self.prepare_with(profile, market, args, || false, |profile, market| library_proof(profile, market).map(|proof| (proof, None)))
    }

    pub(crate) fn prepare_display(&mut self, profile: &Path, market: &str, args: &[Value], cancelled: impl Fn() -> bool) -> Result<(), Error> {
        self.prepare_with(profile, market, args, &cancelled, |profile, market|
            crate::core_entitlements::library_display_proof(profile, market, &cancelled))
    }

    fn prepare_with(&mut self, profile: &Path, market: &str, args: &[Value], cancelled: impl Fn() -> bool,
        proof: impl FnOnce(&Path, &str) -> Result<(LibraryProof, Option<String>), VerifyError>,
    ) -> Result<(), Error> {
        let request = Request::parse(args)?;
        if cancelled() { return Err(Error::Expired); }
        let now = DateTime::<Utc>::from(SystemTime::now());
        if request.refresh || self.current.as_ref().is_some_and(|entry| entry.expiry <= now || effective_market(market).as_deref() != Some(&entry.market)) {
            self.clear();
        }
        if self.current.is_none() {
            if request.cursor.is_some() { return Err(Error::CursorExpired); }
            let (proof, binding) = proof(profile, market).map_err(Error::Verify)?;
            self.replace(proof)?;
            self.display_binding = binding;
        }
        if let Some(proof) = self.current.as_ref() {
            if !same_display_account(profile, &proof.account, self.display_binding.as_deref(), cancelled) {
                self.clear();
                return Err(Error::Expired);
            }
        }
        Ok(())
    }

    /// Serve a page from a proof already prepared on the Core thread. The
    /// worker performs only account-local projection and public catalog
    /// requests; it has no profile path, lease or account-status helper.
    pub(crate) fn serve(&mut self, args: &[Value]) -> Result<Value, Error> {
        let request = Request::parse(args)?;
        self.page_rows(request, true)
    }

    pub(crate) fn finish(&mut self, profile: &Path) -> Result<(), Error> {
        self.finish_display(profile, || false)
    }

    /// Recheck the account and proof expiry after fetching public metadata.
    pub(crate) fn finish_display(&mut self, profile: &Path, cancelled: impl Fn() -> bool) -> Result<(), Error> {
        let Some(proof) = self.current.as_ref() else { return Err(Error::Expired) };
        if !same_display_account(profile, &proof.account, self.display_binding.as_deref(), cancelled)
            || proof.expiry <= DateTime::<Utc>::from(SystemTime::now())
        {
            self.clear();
            return Err(Error::Expired);
        }
        Ok(())
    }

    pub(crate) fn get(&mut self, profile: &Path, market: &str, args: &[Value]) -> Result<Value, Error> {
        self.prepare(profile, market, args)?;
        let page = self.serve(args)?;
        self.finish(profile)?;
        Ok(page)
    }

    #[cfg(test)]
    pub(crate) fn fixture_cache(&mut self) {
        let expiry = DateTime::<Utc>::from(SystemTime::now()) + chrono::Duration::seconds(30);
        self.current = Some(LibraryProof {
            account: "fixture".into(),
            market: "CZ".into(),
            checked_at: "fixture".into(),
            expiry,
            entries: HashMap::new(),
            purchased_roots: HashMap::new(),
        });
    }

    #[cfg(test)]
    pub(crate) fn has_cached_proof(&self) -> bool { self.current.is_some() }

    fn current_page(&mut self, profile: &Path, request: Request<'_>) -> Result<Value, Error> {
        {
            let proof = self.current.as_ref().ok_or(Error::Expired)?;
            if !same_account(profile, &proof.account) {
                self.clear();
                return Err(Error::Expired);
            }
        }
        let page = self.page_rows(request, false)?;
        self.finish(profile)?;
        Ok(page)
    }

    /// Public metadata only: no profile path, account helper or lease is held
    /// here, so this stage can run in a worker and be abandoned on shutdown.
    fn page_rows(&mut self, request: Request<'_>, parallel: bool) -> Result<Value, Error> {
        let proof = self.current.as_ref().ok_or(Error::Expired)?;
        // Freeze the public order for this entitlement generation. A failed fetch
        // is retryable and a default-order request never needs the public feed.
        let order = if request.recent {
            if self.recent_ids.is_none() { self.recent_ids = Some(recent::fetch(&proof.market)?); }
            self.recent_ids.as_deref().unwrap_or_default()
        } else { &[] };
        let mut result = page(proof, self.generation, request, order, |ids,market|resolved_metadata_mode(ids,market,parallel))?;
        bundles::add_library_members(&mut result,proof,Utc::now(),|ids,market|catalog_metadata_mode(ids,market,parallel));
        if proof.expiry <= DateTime::<Utc>::from(SystemTime::now()) {
            self.clear();
            return Err(Error::Expired);
        }
        Ok(result)
    }
}

fn same_account(profile: &Path, account: &str) -> bool {
    same_account_until(profile, account, || false)
}

fn same_account_until(profile: &Path, account: &str, cancelled: impl Fn() -> bool) -> bool {
    core_account::status_until_cancelled(profile, cancelled).is_ok_and(|state| state["stored"] == true && state["username"].as_str() == Some(account))
}

fn same_display_account(profile: &Path, account: &str, binding: Option<&str>, cancelled: impl Fn() -> bool) -> bool {
    crate::core_entitlements::display_account_current(profile, account, binding, cancelled)
}

fn offset(cursor: Option<&str>, generation: u64, kind: &str, length: usize) -> Result<usize, Error> {
    let Some(cursor) = cursor else { return Ok(0) };
    let prefix = format!("{generation}:{kind}:");
    let offset = cursor.strip_prefix(&prefix).and_then(|text| text.parse::<usize>().ok()).ok_or(Error::CursorExpired)?;
    if offset == 0 || offset % PAGE != 0 || offset >= length || cursor != format!("{prefix}{offset}") { return Err(Error::CursorExpired); }
    Ok(offset)
}

fn page(proof: &LibraryProof, generation: u64, request: Request<'_>, order: &[String],
    fetch: impl FnOnce(&[&str], &str) -> io::Result<Vec<Value>>) -> Result<Value, Error> {
    let scope = if request.recent { "gamepass:recent-gamepass" } else { request.kind };
    let ranks: HashMap<_,_> = order.iter().enumerate().map(|(i, id)| (id.as_str(), i)).collect();
    let rank = |id: &str| ranks.get(id).copied().unwrap_or(usize::MAX);
    // Only the proof supplies IDs. Rank before slicing so the first card can
    // come from beyond the first default-order page. Keep offsets stable even
    // if an individual license expires during the metadata request.
    let mut ids: Vec<_> = proof.entries.iter().filter(|(_, (access,_))| request.kind == "all" || request.kind == *access)
        .map(|(id, (access,_))| (rank(id), *access != "owned", id.as_str())).collect();
    ids.sort_unstable();
    let start = offset(request.cursor,generation,scope,ids.len())?;
    let end = (start + PAGE).min(ids.len());
    let batch: Vec<_> = ids[start..end].iter().map(|(_,_,id)| *id).collect();
    let list = fetch(&batch,&proof.market).map_err(|_|Error::Catalog)?;
    let now = DateTime::<Utc>::from(SystemTime::now());
    let access: Map<String, Value> = proof.entries.iter().filter(|(_, (_, expiry))| *expiry > now)
        .map(|(id, (kind,_))| (id.clone(), Value::from(*kind))).collect();
    let mut cards: Vec<_> = list.into_iter().filter_map(|mut entry| {
        let id = entry["productId"].as_str().filter(|id| batch.contains(id))?;
        if entry["productType"]=="Bundle" && entry["ownedBundleRefs"].is_null() {return None;}
        if matches!(entry["productType"].as_str(),Some("GameAddOn"|"Durable")) {return None;}
        entry["access"] = access.get(id)?.clone();
        Some(entry)
    }).collect();
    cards.sort_by(|a,b| rank(a["productId"].as_str().unwrap_or_default()).cmp(&rank(b["productId"].as_str().unwrap_or_default()))
        .then_with(|| a["title"].as_str().cmp(&b["title"].as_str())));
    let cursor = (end < ids.len()).then(|| format!("{generation}:{scope}:{end}"));
    let recent_ids = request.recent.then(|| order.iter().filter(|id| access.get(id.as_str()).and_then(Value::as_str) == Some("gamepass")).collect::<Vec<_>>());
    let mut page = json!({"kind":request.kind,"checkedAt":proof.checked_at,"products":cards,"accessByProductId":access,"cursor":cursor});
    if let Some(recent_ids) = recent_ids { page["sort"] = json!("recent-gamepass"); page["recentProductIds"] = json!(recent_ids); }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_public_batches_overlap_and_preserve_order() {
        use std::sync::{Condvar, Mutex};
        let raw: Vec<_> = (0..PAGE).map(|n|format!("9{n:011}")).collect();
        let ids: Vec<_> = raw.iter().map(String::as_str).collect();
        let gate = (Mutex::new(0usize), Condvar::new());
        let reply = public_batches(&ids, true, |batch| {
            let (lock, signal) = &gate;
            let mut running = lock.lock().unwrap();
            *running += 1;
            signal.notify_all();
            let (running, _) = signal.wait_timeout_while(running, Duration::from_secs(2), |n| *n < 3).unwrap();
            if *running != 3 { return Err(catalog_error()); }
            Ok(batch.iter().map(|id|json!(id)).collect())
        }).unwrap();
        assert_eq!(reply, raw.into_iter().map(Value::String).collect::<Vec<_>>());
    }

    #[test]
    fn page_finish_without_a_prepared_proof_is_expired() {
        let mut library = Library::default();
        assert_eq!(library.finish(Path::new("/unexecuted")), Err(Error::Expired));
    }

    #[test]
    fn scopes_catalog_rows_and_preserves_unknown_when_packages_are_missing() {
        let id = "AAA000000001";
        let record = |id: &str, kind: &str| json!({"ProductId":id,"ProductType":kind,"LocalizedProperties":[{"ProductTitle":"Fixture Game",
            "Images":[{"ImagePurpose":"Poster","Uri":"//store-images.s-microsoft.com/example.png"}]}]});
        let result = products(&json!({"Products":[record(id,"Game"),record("AAA000000002","Game"),record("AAA000000003","Application")]}),&[id,"AAA000000003"]).unwrap();
        assert_eq!(result.len(),1);
        assert_eq!(result[0]["installability"],"unknown");
        assert_eq!(result[0]["posterUrl"],"https://store-images.s-microsoft.com/example.png");
        let mixed=json!({"Products":[record(id,"Game"),record("AAA000000002","Bundle"),record("AAA000000003","Durable")]});
        assert_eq!(products(&mixed,&[id,"AAA000000002","AAA000000003"]).unwrap().len(),1);
        assert_eq!(normalize_products(&mixed,&[id,"AAA000000002","AAA000000003"],true,None).unwrap().len(),3);
        assert!(products(&json!({"Products":[record(id,"Game"),record(id,"Game")]}),&[id]).unwrap().is_empty());
        assert_eq!(crate::core_entitlements::locale_market("cs_CZ.UTF-8").as_deref(),Some("CZ"));
        assert_eq!(crate::core_entitlements::locale_market("C.UTF-8"),None);
    }

    #[test]
    fn explicit_desktop_appx_is_unsupported_but_unresolved_pc_choices_stay_unknown() {
        let id = "AAA000000001";
        let make = |format, deps| json!({"ProductId":id,"ProductType":"Game","LocalizedProperties":[{"ProductTitle":"Fixture"}],"DisplaySkuAvailabilities":[{"Sku":{"SkuType":"Full","Properties":{"Packages":[{"PackageFormat":format,"PlatformDependencies":deps}]}}}]});
        let desktop = json!([{"PlatformName":"Windows.Desktop"}]);
        for (format, deps, expected) in [("APPX",desktop.clone(),"unsupported"),("MSIXVC",desktop,"unknown"),("APPX",Value::Null,"unknown"),
            ("AppxBundle",json!([{"PlatformName":"Windows.Universal"}]),"unsupported"),
            ("EAppx",json!([{"PlatformName":"Windows.Xbox"}]),"unsupported"),
            ("Xap",json!([{"PlatformName":"Windows.WindowsPhone8x"}]),"unsupported")] {
            assert_eq!(products(&json!({"Products":[make(format,deps)]}), &[id]).unwrap()[0]["installability"], expected);
        }
    }
    #[test]
    fn library_support_marks_dead_space_xvc_and_resolves_incompatible_ark_base() {
        const DEAD:&str="BP73LMGB1DFD";
        const ARK:&str="9NBLGGH52XC6";
        const EDITION:&str="9P686C1GJ91L";
        const DLC:&str="9P9CH81RL6LH";
        const DLC_CHILD:&str="9NBLGGH52R25";
        let pkg=|format:&str,platform:&str|json!({"PackageFormat":format,"Architectures":["x64"],
            "PlatformDependencies":[{"PlatformName":platform}],"ContentId":"12345678-1234-abcd-9876-123456789abc"});
        let offer=|id:&str,kind:&str,properties:Value|json!({"ProductId":id,"ProductType":kind,
            "LocalizedProperties":[{"ProductTitle":format!("Fixture {id}")}],"DisplaySkuAvailabilities":[{"Sku":{"SkuType":"full","Properties":properties}}]});
        let dead=offer(DEAD,"Game",json!({"Packages":[pkg("XVC","Windows.Xbox")]}));
        let ark=offer(ARK,"Game",json!({"Packages":[pkg("EAppxBundle","Windows.Desktop")]}));
        let edition=offer(EDITION,"Game",json!({"Packages":null,"BundledSkus":[{"BigId":ARK},{"BigId":DLC}]}));
        let dlc=offer(DLC,"Durable",json!({"Packages":null,"BundledSkus":[{"BigId":DLC_CHILD}]}));
        let check=|ark:Value,edition:Value,dlc:Option<Value>,expected:&str|{
            let mut raw=vec![dead.clone(),ark,edition,offer(DLC_CHILD,"Durable",json!({"Packages":null}))];raw.extend(dlc);
            let rows=normalize_products(&json!({"Products":raw}),&[DEAD,ARK,EDITION,DLC,DLC_CHILD],true,None).unwrap();
            let records:HashMap<String,Value>=rows.into_iter().map(|row|(row["productId"].as_str().unwrap().into(),row)).collect();
            assert_eq!(records[DEAD]["installability"],"unsupported");
            let mut card=records[EDITION].clone();project_bundle_support(&mut card,&records);
            assert_eq!(card["installability"],expected);
        };
        check(ark.clone(),edition.clone(),Some(dlc.clone()),"unsupported");
        check(ark.clone(),edition.clone(),None,"unknown");
        let mut partial=edition.clone();partial["DisplaySkuAvailabilities"][0]["Sku"]["Properties"].as_object_mut().unwrap().remove("Packages");
        check(ark.clone(),partial,Some(dlc.clone()),"unknown");
        let mut cyclic=edition.clone();cyclic["DisplaySkuAvailabilities"][0]["Sku"]["Properties"]["BundledSkus"]=json!([{"BigId":EDITION}]);
        check(ark.clone(),cyclic,Some(dlc.clone()),"unknown");
        check(offer(ARK,"Game",json!({"Packages":[pkg("MSIXVC","Windows.Desktop")]})),edition,Some(dlc),"supported");
    }
    #[test]
    fn home_uses_titled_box_art_instead_of_unbranded_promotional_images(){
        let id="AAA000000001";let data=json!({"Products":[{"ProductId":id,"ProductType":"Game","LocalizedProperties":[{"ProductTitle":"Fixture","Images":[{"ImagePurpose":"FeaturePromotionalSquareArt","Uri":"//store-images.s-microsoft.com/promo"},{"ImagePurpose":"BoxArt","Uri":"//store-images.s-microsoft.com/titled-box"}]}]}]});
        let rows=products(&data,&[id]).unwrap();assert_eq!(rows[0]["squareUrl"],"https://store-images.s-microsoft.com/titled-box");
    }
    #[test]
    fn ready_to_install_filter_accepts_only_a_direct_full_desktop_package() {
        use crate::domain::util::library_product_matches_play_state;
        let id = "AAA000000001";
        let package = json!({"PackageFormat":"msixvc","ContentId":"12345678-1234-ABCD-9876-123456789ABC",
            "PlatformDependencies":[{"PlatformName":"Windows.Desktop"}],"Architectures":["x64"]});
        let sku = json!({"Sku":{"SkuType":"Full","Properties":{"Packages":[package]}}});
        let game = json!({"ProductId":id,"ProductType":"Game","LocalizedProperties":[{"ProductTitle":"Fixture"}],"DisplaySkuAvailabilities":[sku]});
        let check = |input: Value, expected: bool| {
            let cards = products(&json!({"Products":[input]}), &[id]).unwrap();
            let [card] = cards.as_slice() else { panic!("expected one licensed-catalog candidate") };
            assert_eq!(library_product_matches_play_state(card["installability"].as_str().unwrap(),"installable"),expected);
            assert_eq!(card.get("packageFormat").and_then(Value::as_str), expected.then_some("MSIXVC"));
            for key in ["access","contentId","installProductId","choices","downloadUrl"] { assert!(card.get(key).is_none()); }
        };
        check(game.clone(),true);
        for (path, value) in [
            ("/Sku/SkuType",json!("trial")), ("/Sku/SkuType",json!("demo")), ("/Sku/SkuType",Value::Null),
            ("/Sku/Properties/Packages/0/PackageFormat",json!("APPX")), ("/Sku/Properties/Packages/0/ContentId",json!("bad")),
            ("/Sku/Properties/Packages/0/ContentId",json!("00000000-0000-0000-0000-000000000000")),
            ("/Sku/Properties/Packages/0/PlatformDependencies/0/PlatformName",json!("Windows.Xbox"))] {
            let mut different = game.clone(); *different["DisplaySkuAvailabilities"][0].pointer_mut(path).unwrap() = value;
            check(different,false);
        }
        for flag in ["IsTrial","IsDemo","IsPreOrder"] {
            let mut different = game.clone(); different["DisplaySkuAvailabilities"][0]["Sku"]["Properties"][flag] = true.into();
            check(different.clone(),false);
            // A real full SKU can qualify independently of a trial on the same title.
            different["DisplaySkuAvailabilities"].as_array_mut().unwrap().push(sku.clone()); check(different,true);
            let mut excluded = game.clone(); excluded["Properties"][flag] = true.into(); check(excluded.clone(),false);
            excluded["Properties"][flag] = "false".into(); check(excluded,false);
        }
        let mut split = game.clone(); let packages = &mut split["DisplaySkuAvailabilities"][0]["Sku"]["Properties"]["Packages"];
        *packages = json!([{"PackageFormat":"MSIXVC","ContentId":package["ContentId"]}, {"PlatformDependencies":package["PlatformDependencies"]}]);
        check(split,false);
        let mut bundle = game.clone(); bundle["DisplaySkuAvailabilities"][0]["Sku"]["Properties"] = json!({"BundledSkus":[{"BigId":id}]}); check(bundle,false);
    }

    #[test]
    fn an_unsuccessful_login_discards_the_previous_accounts_library() {
        use std::os::unix::fs::MetadataExt;
        let parent = tempfile::Builder::new().prefix("after-login-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile = parent.path().join("service");
        std::fs::create_dir(&profile).unwrap();
        let owner = std::fs::metadata("/proc/self").unwrap().uid();
        let lease = crate::core::profile_directory(&profile, owner).unwrap();
        lease.try_lock().unwrap();
        let expiry = DateTime::<Utc>::from(SystemTime::now()) + chrono::Duration::seconds(30);
        let mut library = Library::default();
        library.replace(LibraryProof { account:"previous".into(), market:"US".into(), checked_at:"fixture".into(), expiry,purchased_roots:Default::default(),
            entries:HashMap::from([("AAA000000001".into(), ("owned", expiry))]) }).unwrap();
        assert_eq!(library.after_login(&profile, "US", &lease), Err(Error::Verify(VerifyError::NotSignedIn)));
        assert!(library.current.is_none());
        assert!(profile.read_dir().unwrap().next().is_none());
    }

    #[test]
    fn pagination_preserves_scope_and_rejects_old_generation() {
        let expiry = DateTime::<Utc>::from(SystemTime::now()) + chrono::Duration::seconds(30);
        let proof = LibraryProof { account:"fixture".into(),market:"CZ".into(),checked_at:"fixture".into(),expiry,purchased_roots:Default::default(),
            entries:(0..61).map(|n|(format!("AAA{n:09}"),("owned",expiry))).collect() };
        let request = |cursor| Request {kind:"owned",cursor,refresh:false,recent:false};
        let first = page(&proof,4,request(None),&[],|ids,market| {
            assert_eq!(market,"CZ");assert_eq!(ids.len(),60);
            Ok(vec![json!({"productId":ids[0],"title":"Fixture"}),json!({"productId":"UNLICENSED00","title":"Reject"})])
        }).unwrap();
        assert_eq!(first["products"].as_array().unwrap().len(),1);
        let next = first["cursor"].as_str();
        assert_eq!(offset(next,5,"owned",61),Err(Error::CursorExpired));
        assert_eq!(offset(next,4,"all",61),Err(Error::CursorExpired));
        assert!(page(&proof,4,request(next),&[],|ids,_| {assert_eq!(ids.len(),1);Ok(Vec::new())}).unwrap()["cursor"].is_null());
    }

    #[test]
    fn recent_gamepass_ranks_licensed_ids_before_paging_and_binds_its_cursor() {
        let expiry = Utc::now() + chrono::Duration::seconds(50);
        let id = |i:usize| format!("AAA{i:09}");
        let mut proof = LibraryProof { account:"fixture".into(),market:"US".into(),checked_at:"fixture".into(),expiry,purchased_roots:Default::default(),
            entries:(0..65).map(|i|(id(i),("gamepass",expiry))).collect() };
        proof.entries.insert(id(65), ("owned", expiry));
        proof.entries.insert(id(66), ("gamepass", Utc::now() - chrono::Duration::seconds(1)));
        let order = [id(99),id(64),id(65),id(66),id(63)];
        let request = |cursor| Request {kind:"gamepass",cursor,refresh:false,recent:true};
        let catalog = |ids:&[&str],_:&str| Ok(ids.iter().rev().map(|id|json!({"productId":id,"title":id})).collect());
        let first = page(&proof,7,request(None),&order,catalog).unwrap();
        assert_eq!(first["products"][0]["productId"],id(64)); assert_eq!(first["products"][1]["productId"],id(63));
        assert_eq!(first["recentProductIds"],json!([id(64),id(63)]));
        assert!(first["accessByProductId"].get(id(99)).is_none());
        let cursor = first["cursor"].as_str().unwrap();
        let second = page(&proof,7,request(Some(cursor)),&order,catalog).unwrap();
        let cards:Vec<_> = [&first,&second].iter().flat_map(|p|p["products"].as_array().unwrap()).collect();
        assert_eq!(cards.len(),65); assert_eq!(cards.iter().map(|p|p["productId"].as_str().unwrap()).collect::<HashSet<_>>().len(),65);
        assert!(cards.iter().all(|p|p["access"]=="gamepass"));
        assert_eq!(offset(Some(cursor),7,"gamepass",66),Err(Error::CursorExpired));
        assert_eq!(offset(Some("7:gamepass:60"),7,"gamepass:recent-gamepass",66),Err(Error::CursorExpired));
        assert!(matches!(Request::parse(&[json!("owned"),Value::Null,json!(false),json!("recent-gamepass")]), Err(Error::Arguments)));
    }

    #[test]
    #[ignore = "uses a public Microsoft catalogue endpoint with no credentials"]
    fn fetches_real_catalog_title_without_granting_any_access() {
        let ids = ["9NBLGGH2JHXJ", "9NZKPMG8TXXP"];
        let rows = metadata(&ids,"US").unwrap();
        assert!(rows.iter().any(|p| p["title"].as_str().is_some_and(|t| t.contains("Minecraft") || t.contains("Forza Horizon"))));
        assert!(rows.iter().all(|p| p.get("access").is_none() && p.get("contentId").is_none()
            && ((matches!(p["installability"].as_str(),Some("unknown" | "unsupported")) && p.get("packageFormat").is_none())
                || (p["installability"] == "supported" && p["packageFormat"] == "MSIXVC"))));
        println!("PASS: real Microsoft Store descriptions arrived without credentials, ownership, or install admission.");
    }
}
