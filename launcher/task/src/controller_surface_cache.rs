//! Last confirmed UI data, never proof of ownership or launch readiness.
use super::*;
use std::time::Duration;

const TTL: Duration = Duration::from_secs(24 * 60 * 60);
const FEED_CAP: usize = 512 * 1024;
const FEEDS: [&str; 2] = ["catalog-featured", "catalog-recent-gamepass"];

fn public_page(value:&Value,market:&str)->Option<Value> {
    if value["market"]!=market {return None;}
    let rows=value["products"].as_array()?;
    if rows.is_empty() || rows.len()>1000 {return None;}
    let mut cards=Vec::with_capacity(rows.len());
    for row in rows {
        let id=row["productId"].as_str().filter(|id|crate::core_entitlements::product_id(id))?;
        let title=row["title"].as_str().filter(|s|!s.trim().is_empty()&&s.len()<=512&&!s.chars().any(char::is_control))?;
        let mut card=json!({"productId":id,"title":title});
        for key in ["publisher","imageUrl","squareUrl","posterUrl","heroUrl","coverUrl","installProductId","installability","includedWith","purchasePrice","releaseDate","packageFormat","supportNote"] {
            if let Some(s)=row[key].as_str().filter(|s|s.len()<=2048&&!s.chars().any(char::is_control)) {
                if !key.ends_with("Url") || crate::images::warm_art_url(s) {card[key]=s.into();}
            }
        }
        cards.push(card);
    }
    let cursor=value["cursor"].as_str().filter(|s|s.strip_prefix("paid-").is_some_and(|n|n.parse::<u8>().is_ok_and(|x|(1..=40).contains(&x))));
    Some(json!({"market":market,"products":cards,"cursor":cursor,"hasMore":cursor.is_some(),"source":"Microsoft Store"}))
}

fn activity(value:&Value)->Option<Value> {
    if value["status"]!="available" {return None;}
    let minutes=value["minutesPlayed"].as_f64().filter(|n|n.is_finite()&&(0.0..=1_000_000_000.0).contains(n));
    let date=value["lastPlayed"].as_str().filter(|d|d.len()<=40&&chrono::DateTime::parse_from_rfc3339(d).is_ok());
    if minutes.is_none()&&date.is_none(){return None;}
    Some(json!({"status":"available","minutesPlayed":minutes,"lastPlayed":date,"partial":value["partial"]==true}))
}

impl Controller {
    pub(super) fn restore_activity(&self,key:&ActivityKey)->Option<Json> {
        let profile=self.local_ui_profile.as_deref()?;
        let bytes=crate::surface_cache::read(profile,"activity",&key.disk_key(),64,1024,TTL)?;
        let mut cached=activity(&serde_json::from_slice(&bytes).ok()?)?;
        cached["cached"]=true.into();
        Some(Json::from_value(&cached))
    }
    pub(super) fn remember_activity(&self,key:&ActivityKey,result:&Value) {
        let Some(profile)=self.local_ui_profile.as_deref() else{return;};
        // An authoritative empty response replaces a prior stale record. An
        // IPC/network failure never reaches this writer.
        let payload=activity(result).unwrap_or(Value::Null);
        if let Ok(bytes)=serde_json::to_vec(&payload) {let _=crate::surface_cache::write(profile,"activity",&key.disk_key(),64,&bytes);}
    }
    pub(super) fn ui_catalog_market(&self)->Option<String> {
        let market=SettingsVm::from_json(&self.snapshot).market;
        if crate::core_entitlements::market_code(&market) {Some(market)} else {crate::wire::host_catalog_market()}
    }
    pub(super) fn restore_home_feeds(&mut self) {
        let (Some(profile),Some(market))=(self.local_ui_profile.as_deref(),self.ui_catalog_market()) else{return;};
        let load=|method| {
            let bytes=crate::surface_cache::read(profile,method,&market,8,FEED_CAP,TTL)?;
            public_page(&serde_json::from_slice(&bytes).ok()?,&market).map(|v|Json::from_value(&v))
        };
        let featured=load(FEEDS[0]);let pass=load(FEEDS[1]);
        if let Some(page)=featured {self.seed_featured(page);}
        if let Some(page)=pass {self.gamepass.shelf=Some(page);self.gamepass.phase=GamepassPhase::Rows;}
    }
    pub(super) fn remember_home_feed(&self,index:usize,market:&str,result:&Value) {
        let Some(profile)=self.local_ui_profile.as_deref() else{return;};
        let payload=match public_page(result,market) {
            Some(v)=>v,
            None if result["products"].as_array().is_some_and(Vec::is_empty)=>Value::Null,
            None=>return,
        };
        if let Ok(bytes)=serde_json::to_vec(&payload) {
            if bytes.len()<=FEED_CAP {let _=crate::surface_cache::write(profile,FEEDS[index],market,8,&bytes);}
        }
    }
}

impl ActivityKey {
    fn disk_key(&self)->String {
        // This is authenticated presentation scope only. The key is hashed by
        // surface_cache; neither identity nor local paths are stored in records.
        format!("{:?}",(&self.owner,&self.market,&self.target,self.installed.as_ref().map(|fields|&fields[..5])))
    }
}
