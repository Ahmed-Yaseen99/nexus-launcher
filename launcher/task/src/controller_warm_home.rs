//! Restore only the current player's last verified recent-title presentation.
use super::*;
use crate::images::warm_art_url;
use std::{path::Path, time::Duration};

const TTL:Duration=Duration::from_secs(24*60*60);
const MAX:usize=96*1024;

fn project(rows:&Value)->Vec<Value> {
    rows.as_array().into_iter().flatten().take(100).filter_map(|row| {
        let id=row["titleId"].as_str()?.parse::<u32>().ok().filter(|id|*id>0)?;
        let name=row["name"].as_str().filter(|s|!s.trim().is_empty()&&s.len()<=512&&!s.chars().any(char::is_control))?;
        let played=row["lastPlayed"].as_str().filter(|s|s.len()<=40&&chrono::DateTime::parse_from_rfc3339(s).is_ok())?;
        let image=row["imageUrl"].as_str().filter(|s|warm_art_url(s));
        Some(json!({"titleId":id.to_string(),"name":name,"lastPlayed":played,"imageUrl":image}))
    }).take(12).collect()
}

fn read(profile:&Path,scope:&str)->Option<Value> {
    let bytes=crate::surface_cache::read(profile,"recent",scope,8,MAX,TTL)?;
    serde_json::from_slice(&bytes).ok()
}

impl Controller {
    pub(super) fn restore_warm_home(&mut self) {
        let Some(profile)=self.local_ui_profile.as_deref() else{return;};
        let Some(owner)=Self::home_history_owner(&self.snapshot) else{return;};
        let market=SettingsVm::from_json(&self.snapshot).market;
        let key=json!([owner,market]).to_string();
        let Some(value)=read(profile,&key) else {return;};
        if self.home_history.is_none() {
            self.home_history=Some((owner,Json::from_value(&json!(project(&value["history"])))));
        }
        for entry in value["art"].as_array().into_iter().flatten().take(12) {
            // Ignore artwork written by the old name-based lookup; keep its history.
            let Some(title_id)=entry["titleId"].as_u64().and_then(|id|u32::try_from(id).ok()).filter(|id|*id>0) else{continue;};
            let Some(hero)=entry["hero"].as_str().filter(|s|warm_art_url(s)&&crate::images::is_store_art(s)) else{continue;};
            if !self.recent_art.iter().any(|art|art.market==market&&art.title_id==title_id){
                if self.recent_art.len()>=24 {break;}
                self.recent_art.push(RecentArtwork{title_id,market:market.clone(),request:None,attempts:0,retry_at:None,hero:Some(hero.into())});
            }
        }
    }

    pub(super) fn remember_warm_home(&self) {
        let Some(profile)=self.local_ui_profile.as_ref() else{return;};
        let Some((owner,history))=self.home_history.as_ref() else{return;};
        if Self::home_history_owner(&self.snapshot).as_ref()!=Some(owner){return;}
        let market=SettingsVm::from_json(&self.snapshot).market;
        let key=json!([owner,market]).to_string();
        let rows:Vec<_>=history.items("").iter().take(100).map(|row|json!({"titleId":row.text("titleId"),"name":row.text("name"),
            "lastPlayed":row.text("lastPlayed"),"imageUrl":row.text("imageUrl")})).collect();
        let art:Vec<_>=self.recent_art.iter().filter(|row|row.market==market&&row.hero.as_deref().is_some_and(|url|warm_art_url(url)&&crate::images::is_store_art(url)))
            .take(12).map(|row|json!({"titleId":row.title_id,"hero":row.hero})).collect();
        let Ok(bytes)=serde_json::to_vec(&json!({"history":project(&json!(rows)),"art":art})) else{return;};
        if bytes.len()<=MAX {let _=crate::surface_cache::write(profile,"recent",&key,8,&bytes);}
    }
}
