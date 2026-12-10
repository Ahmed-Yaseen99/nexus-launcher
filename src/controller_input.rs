//! Input ownership for the real Slint scene, not a second per-control action table.
use super::*;
#[path="social_focus.rs"]mod social_focus;
#[path="pad_navigation.rs"]pub(super) mod pad_navigation;
use pad_navigation::{Layout,Region};
use slint::{ComponentHandle,Model};
#[derive(Clone,Debug)]
pub(crate) enum UiInput{Activate(i32,u64),Reveal(crate::input::Rect,crate::input::Rect),Scroll(f32)}
impl Controller{
 /// Current view membership comes from the same models that build the scene.
 /// A late layout callback is not proof that its old control is still mounted.
 fn collect_view_focus(&self,ui:&App)->std::collections::HashSet<i32>{
  let mut ids=std::collections::HashSet::from([1001,1002,1003,1010,1050]);
   if !ui.get_pad(){ids.insert(1060);}
  if ui.get_show_update(){ids.insert(1011);}
  ids.extend(ui.get_nav().iter().chain(ui.get_bottom_nav().iter()).map(|r|r.focus_id));ids.extend(ui.get_recents().iter().map(|r|r.focus_id));
  if self.detail.open{ids.extend(7200..7300);ids.extend([7410,7411]);return ids;}
  match self.page.as_str(){
   "home"=>{ids.extend([1022,1025,1061,1062,1063,1064]);if ui.get_home_has_featured(){ids.extend([1020,1021]);}if ui.get_recent_games().row_count()==0{ids.insert(1023);}if !ui.get_gamepass_error().is_empty(){ids.insert(1024);}let featured=ui.get_home_featured_card();ids.extend([featured.focus_id,featured.action_id,featured.menu_id]);for card in ui.get_recent_games().iter().chain(ui.get_home_secondary().iter()).chain(ui.get_gamepass_games().iter()){ids.extend([card.focus_id,card.action_id,card.menu_id]);}},
   "library"=>{ids.extend(2200..2215);if ui.get_library_has_more(){ids.insert(2990);}if !ui.get_library_show_sort(){ids.remove(&2212);}for row in ui.get_library_rows().iter(){for card in row.cards.iter(){ids.extend([card.focus_id,card.action_id,card.menu_id]);}}},
   "store"=>{if !ui.get_store_search_mode(){ids.extend((0..ui.get_store_featured_ids().row_count()).map(|i|3100+i as i32));}if !ui.get_store_error().is_empty(){ids.insert(3200);}if ui.get_store_has_more(){ids.insert(3300);}for row in ui.get_store_rows().iter(){for card in row.cards.iter(){ids.extend([card.focus_id,card.action_id]);}}},
   "downloads"=>{ids.extend([5097,5098]);ids.extend(ui.get_queue_update_rows().iter().filter(|row|row.enabled).map(|row|row.focus_id));if ui.get_queue_show_clear()&&ui.get_queue_clear_enabled(){ids.insert(5099);}for row in ui.get_queue_rows().iter(){if row.show_pause&&row.pause_enabled&&!row.pause_busy{ids.insert(row.pause_id);}if row.show_cancel&&!row.cancel_busy{ids.insert(row.cancel_id);}if row.show_retry&&row.retry_enabled{ids.insert(row.retry_id);}if !row.log.is_empty(){ids.insert(row.log_id);}if row.show_folder&&row.folder_enabled{ids.insert(row.folder_id);}if row.show_remove&&!row.busy{ids.insert(row.remove_id);}}},
     "settings"=>{ids.extend(6100..6200);ids.insert(6690);if ui.get_settings_library_restore_visible(){ids.insert(6691);}for row in ui.get_settings_library_locations().iter(){if !row.is_default&&row.available{ids.insert(row.default_focus_id);}if row.removable{ids.insert(row.remove_focus_id);}}
         if ui.get_settings_saved_player_visible(){ids.insert(18600);}
         if ui.get_settings_saved_player_enable_visible(){ids.insert(18601);}
         if ui.get_settings_saved_player_hide_visible(){ids.insert(18602);}
         for (i,name) in ui.get_settings_saved_player_names().iter().take(64).enumerate(){if name!=ui.get_settings_saved_player_active(){ids.extend([18400+i as i32,18500+i as i32]);}}
     },_=>(),
  }ids.remove(&0);ids
 }
  fn collect_pad_layout(&self,ui:&App)->Layout {
    let mut layout=Layout::default();
    for id in [1001,1002,1003]{layout.set(id,Region::Sidebar);}
    layout.primary_sidebar=ui.get_nav().iter().map(|row|row.focus_id).collect();
    for row in ui.get_nav().iter().chain(ui.get_bottom_nav().iter()){
        layout.set(row.focus_id,Region::Sidebar);
        if row.active {layout.active_sidebar=row.focus_id;}
    }
    for row in ui.get_recents().iter(){layout.card(Region::Sidebar,&row.id,row.focus_id,0);}
    for id in [1010,1011]{layout.set(id,Region::Topbar);}
    layout.set(1060,Region::Social);
    if self.detail.open {
        layout.preferred_body=7210;
        for id in [7200,7210,7211,7212,7213,7214]{layout.set(id,Region::Header);}
        return layout;
    }
    fn game(layout:&mut Layout, region:Region, card:crate::generated::GameCard){
        if card.key.is_empty(){return;}
        for (part,id) in [card.focus_id,card.action_id,card.menu_id].into_iter().enumerate(){layout.card(region,&card.key,id,part as u8);}
    }
    match self.page.as_str(){
        "home"=>{
            layout.preferred_body=1021;
            for id in [1020,1021,1023]{layout.set(id,Region::Hero);}
             layout.set(1022,Region::Header);
            for id in [1061,1062]{layout.set(id,Region::Picks);}
             for id in [1063,1064]{layout.set(id,Region::GamePass);}
            for id in [1024,1025]{layout.set(id,Region::GamePass);}
            let mut featured=ui.get_home_featured_card();featured.focus_id=1021;game(&mut layout,Region::Hero,featured);
            for card in ui.get_recent_games().iter().skip(1){game(&mut layout,Region::Hero,card);}
             for card in ui.get_home_secondary().iter(){game(&mut layout,Region::Picks,card);}
            for card in ui.get_gamepass_games().iter(){game(&mut layout,Region::GamePass,card);}
        }
        "library"=>{
            layout.more=ui.get_library_has_more();
            for id in 2200..2210{layout.set(id,Region::Header);}for id in 2210..=2214{layout.set(id,Region::Filters);}
            layout.set(2990,Region::Footer);
            for row in ui.get_library_rows().iter(){for card in row.cards.iter(){game(&mut layout,Region::Grid,card);}}
        }
        "store"=>{
            layout.more=ui.get_store_has_more();
            for (index,key) in ui.get_store_featured_ids().iter().enumerate(){layout.card(Region::Featured,&key,3100+index as i32,0);}
            for row in ui.get_store_rows().iter(){for card in row.cards.iter(){
                layout.card(Region::Grid,&card.product_id,card.focus_id,0);layout.card(Region::Grid,&card.product_id,card.action_id,1);
            }}
            layout.set(3200,Region::Footer);layout.set(3300,Region::Footer);
        }
        "settings"=>for id in &self.focus_view_ids { if layout.region(*id)==Region::Body{layout.set(*id,Region::Settings);} },
        "downloads"=>{for id in [5097,5098,5099]{layout.set(id,Region::Header);}}
        _=>{}
    }
    layout
  }
  pub(super) fn remember_page_focus(&mut self) {
    if self.focus_scope.starts_with("page:") && self.focused>0 && self.focus_layout.region(self.focused).page(){
        if self.focus_page_memory.len()>=32 && !self.focus_page_memory.contains_key(&self.focus_scope){self.focus_page_memory.clear();}
        self.focus_page_memory.insert(self.focus_scope.clone(),self.focus_layout.address(self.focused));
    }
  }
  pub(super) fn pad_sidebar_page(&self,ui:&App,from:i32,to:i32,direction:crate::input::Direction)->Option<String>{
    if !self.pad_mode || !self.focus_scope.starts_with("page:") || self.focus_layout.region(from)!=Region::Sidebar
        || !matches!(direction,crate::input::Direction::Up|crate::input::Direction::Down){return None;}
    ui.get_nav().iter().find(|r|r.focus_id==to && !r.active && matches!(r.key.as_str(),"home"|"library"|"store")).map(|r|r.key.to_string())
  }
  pub(super) fn can_scroll_for_more(&self)->bool{
    self.focus_scope.starts_with("page:") && self.focus_layout.more && self.focus_layout.region(self.focused)==Region::Grid
  }
 fn collect_foreground_focus(&self,ui:&App)->std::collections::HashSet<i32>{let mut ids=std::collections::HashSet::new();
  if self.notifications_open{ids.insert(1070);ids.extend(ui.get_notices().iter().flat_map(|n|[n.focus_id,n.dismiss_id]).filter(|id|*id!=0));return ids;}
  if self.social_open{return social_focus::targets(ui);}
  if ui.get_search_open(){ids.insert(1010);if !ui.get_query().is_empty(){ids.insert(14098);}if ui.get_show_search_all(){ids.insert(14099);}ids.extend(ui.get_search_results().iter().map(|r|r.focus_id));}ids
 }
 pub(super) fn current_input_scope(&self,ui:&App)->String{
  if ui.get_shutdown_pending(){return "shutdown".into();}
  if let Some(p)=&self.picker{return format!("picker:{}",p.kind);}
  if self.game_settings.is_some(){return "game-settings".into();}
  if let Some(d)=&self.dialog{return format!("dialog:{}:{}",d.kind,d.target);}
  if let Some(m)=&self.menu{return format!("menu:{}",m.game_id);}
  if self.manage_menu_open{return format!("menu:{}",self.detail.id);}
  if self.gallery.is_some(){return "gallery".into();}
  if self.detail.achievements_open{return "achievements".into();}
  if self.content.open{return format!("content:{}",self.content.game_id);}
  // These independent drawers still need complete native focus identities.
  // Do not send a coordinate activation through an unowned foreground layer.
  if self.notifications_open{return "notifications".into();}
  if self.social_open{return format!("social:{}:{}:{}:{}:{}",ui.get_social_tab(),ui.get_social_profile_target(),ui.get_social_in_detail(),ui.get_social_choosing_chat(),self.social.selected.as_deref().unwrap_or("")) + ":" + ui.get_people_list_key().as_str();}
  if ui.get_search_open(){return "search".into();}
  if ui.get_first_run(){return "wizard".into();}
   if self.detail.open && self.detail.kind=="catalog" {return format!("page:{}:catalog:{}",self.page,self.detail.product_id);}
  format!("page:{}:{}",self.page,if self.detail.open{self.detail.id.as_str()}else{""})
 }
 pub(super) fn input_allows(&self,id:i32)->bool{
  let s=self.focus_scope.as_str();if id<=0{return false;}
  if s.starts_with("unported:"){return false;}
  if s=="shutdown"{return id==9100;}
  if s.starts_with("picker:"){return id==4099||self.picker.as_ref().is_some_and(|p|id>=4100&&(id-4100)<p.options.len()as i32);}
  if s=="game-settings"{return (5301..=5315).contains(&id);}
  if s.starts_with("dialog:"){return (8800..=8840).contains(&id)||(11898..=12100).contains(&id);}
   if s.starts_with("menu:"){let items=if let Some(m)=&self.menu{m.items.clone()}else{self.detail_menu_specs()};return items.iter().any(|i|i.focus_id==id&&i.enabled);}
  if s=="gallery"{return (7100..=7102).contains(&id)||(7300..7400).contains(&id);}
   if s=="achievements"{return id==7420||(self.pad_mode&&(7421..=7423).contains(&id))||(7700..7900).contains(&id);}
  if s.starts_with("content:"){return (10100..=10191).contains(&id);}
  if matches!(s,"notifications"|"search")||s.starts_with("social:"){return self.focus_front_ids.contains(&id);}
  if s=="wizard"{return (8000..8200).contains(&id);}
  self.focus_view_ids.contains(&id)
 }
 pub(super) fn switch_input_scope(&mut self,next:String){
   if next==self.focus_scope{return;}
   self.remember_page_focus();
   let old=self.focus_layout.address(self.focused);
   self.focus_restore=if let Some(index)=self.focus_stack.iter().rposition(|(scope,_)|scope==&next){
      let restore=self.focus_stack[index].1.clone();self.focus_stack.truncate(index);Some(restore)
   }else{
      self.focus_stack.push((self.focus_scope.clone(),old));
      if self.focus_stack.len()>16{self.focus_stack.remove(0);}
      None
   };
   self.focused=self.focus_restore.as_ref().map(|address|address.fallback()).unwrap_or(0);
   self.focus_reveal_pending=self.focus_restore.is_some() && next.starts_with("page:");
   self.focus_missing=None;
    self.focus_scope=next;
  }
  pub(crate) fn prepare_input_frame(&mut self,ui:&App){
    let next=self.current_input_scope(ui);
    let entering=next!=self.focus_scope;
    let retained=(next==self.focus_scope&&self.focused>0).then(||self.focus_layout.address(self.focused));
   self.switch_input_scope(next);
   self.focus_view_ids=self.collect_view_focus(ui);
   self.focus_front_ids=self.collect_foreground_focus(ui);
   self.focus_layout=self.collect_pad_layout(ui);
    if let Some(address)=self.focus_restore.take().or(retained){self.focused=self.focus_layout.resolve(&address);}
    else if entering && self.pad_mode {
        // The layout publishes buttons and repeater rows separately. Make
        // the intended landing target logical before any rect can settle focus.
         if self.focus_scope.starts_with("dialog:quit-active-download:"){self.focused=8800;}
         else if self.focus_scope.starts_with("dialog:package-location:"){self.focused=8821;}
        else if self.focus_scope.starts_with("dialog:package-content:") {
            self.focused=ui.get_install_content_items().iter().take(201).position(|row|row.enabled)
                .map_or(if ui.get_dialog_show_confirm() {11899} else {11898},|index|11900+index as i32);
        }
    }
   self.paint_generation=self.paint_generation%1_000_000_000+1;self.geometry.set_route(&self.focus_scope);
   self.registry.invalidate(self.paint_generation,&self.focus_scope);
   }
  pub(super) fn restore_search_origin(&mut self){
    if self.focus_scope.starts_with("page:") && self.focused==1010 {
      self.focused=self.focus_page_memory.get(&self.focus_scope).map(|a|self.focus_layout.resolve(a))
        .filter(|&id|self.input_allows(id)).unwrap_or(self.focus_layout.active_sidebar);
    }
  }
  /// Input handoff changes which Slint controls exist even without a page paint.
  pub(crate) fn input_mode_changed(&mut self,ui:&App,pad:bool){
    self.pad_mode=pad;ui.set_pad(pad);ui.global::<crate::generated::Focus>().set_pad(pad);
    self.focus_view_ids=self.collect_view_focus(ui);
    self.focus_front_ids=self.collect_foreground_focus(ui);
    for (id,_) in self.registry.candidates(0,0){if !self.input_allows(id){self.registry.unregister(id);}}
  }
 pub(crate) fn finish_input_frame(&self,ui:&App){ui.global::<crate::generated::Focus>().set_generation(self.paint_generation as i32);ui.global::<crate::generated::Focus>().set_focused(self.focused);}
 pub(crate) fn keyboard_field_allowed(&self,ui:&App,id:i32)->bool{
   self.current_input_scope(ui)==self.focus_scope && self.input_allows(id)
  }
  pub(crate) fn activation_rect(&self,id:i32,generation:u64,ui:&App)->Option<crate::input::Rect>{
  if self.current_input_scope(ui)!=self.focus_scope||self.paint_generation!=generation||self.registry.generation()!=generation||self.focused!=id||!self.input_allows(id){return None;}
  let r=self.registry.rect(id)?;let(x,y)=((r.left+r.right)/2.,(r.top+r.bottom)/2.);if !x.is_finite()||!y.is_finite()||x<0.||y<0.||x>=ui.get_rendered_width()||y>=ui.get_rendered_height(){return None;}Some(r)
 }
 // Keep selection while its current-generation geometry is still publishing.
  fn awaiting_current_focus(&mut self)->bool {
    if self.focused<=0 || !self.input_allows(self.focused) || self.registry.reported(self.focused) {
        self.focus_missing=None;
        return false;
    }
    let now=std::time::Instant::now();
    let since=match self.focus_missing {
        Some((id,since)) if id==self.focused=>since,
        _=>{self.focus_missing=Some((self.focused,now));now},
    };
    now.saturating_duration_since(since)<std::time::Duration::from_millis(100)
  }
  pub(super) fn settle_focus(&mut self){
  if self.awaiting_current_focus() || self.registry.rect(self.focused).is_some()&&self.input_allows(self.focused){return;}
  // A freshly invalidated frame has a short gap before the one-shot layout
  // publishers fire. Keep the logical return target, but never activate it
  // without a current rectangle. Repaints must not erase keyboard ownership.
   let candidates=self.input_candidates();
   let preferred=if self.pad_mode && self.focus_scope.starts_with("page:") {
       if self.detail.open && candidates.iter().any(|(id,_)|*id==7210) {7210} else if self.detail.open {7200} else {self.focus_layout.active_sidebar}
    }else if self.pad_mode && self.focus_scope.starts_with("dialog:package-location:"){8821}else{0};
   if preferred!=0&&candidates.iter().any(|(id,_)|*id==preferred){self.focused=preferred;}
   else if let Some((id,_))=candidates.first(){self.focused=*id;}
 }
  fn input_candidates(&self)->Vec<(i32,crate::input::Rect)>{let mut items=self.registry.candidates(0,0).into_iter().filter(|(id,_)|self.input_allows(*id)).collect::<Vec<_>>();items.sort_by(|(ai,a),(bi,b)|a.top.total_cmp(&b.top).then(a.left.total_cmp(&b.left)).then(ai.cmp(bi)));items}
  pub(super) fn return_to_chats_tab(&mut self,ui:&App,direction:crate::input::Direction)->bool {
    use crate::input::Direction::{Down,Up};
    if !self.pad_mode || !self.focus_scope.starts_with("social:chats:") || ui.get_social_in_detail()
        || !matches!((self.focused,direction),(9411,Up)|(9401,Down)) {return false;}
    // Close and + share a right-aligned beam that misses the centered tab
    // strip. Cross that gap explicitly, using only live tabs in this scope.
    let Some(tab)=ui.get_social_tabs().iter().find(|tab|tab.key=="chats"
        && self.input_allows(tab.focus_id) && self.registry.rect(tab.focus_id).is_some()) else {return false;};
    self.focus_moved(ui,tab.focus_id);
    true
  }
  pub(super) fn move_input_focus(&mut self,direction:crate::input::Direction)->Option<i32>{
   if self.awaiting_current_focus(){return None;}
    let mut candidates=self.input_candidates();
   if self.pad_mode && self.focus_scope.starts_with("page:") {
       candidates.retain(|(id,_)| *id==self.focused||!self.focus_layout.tile_action(*id));
       let next=self.focus_layout.choose(&candidates,self.focused,direction,self.focus_page_memory.get(&self.focus_scope))?;
       self.focused=next;self.remember_page_focus();return Some(next);
   }
   let old=candidates.iter().find(|(id,_)|*id==self.focused).map(|(_,r)|*r);
   let next=if let Some(from)=old{
       let others=candidates.iter().copied().filter(|(id,_)|*id!=self.focused).collect::<Vec<_>>();
       if self.focus_scope.starts_with("menu:")&&matches!(direction,crate::input::Direction::Up|crate::input::Direction::Down){
           let index=candidates.iter().position(|(id,_)|*id==self.focused)?;
           let step=if direction==crate::input::Direction::Up{-1}else{1};
           Some(candidates[(index as i32+step).rem_euclid(candidates.len()as i32)as usize].0)
        } else if self.pad_mode {crate::input::navigation_target(from,&others,direction).or_else(||{
            // Close is right-aligned; the next row of filters/tabs starts at
            // the left. A strict vertical beam alone strands the controller.
            (self.focus_scope=="achievements"||self.focus_scope.starts_with("social:"))
                .then(||crate::input::grid_navigation_target(from,&others,direction)).flatten()
        })}
       else {crate::input::grid_navigation_target(from,&others,direction)}
   }else{candidates.first().map(|(id,_)|*id)}?;
   self.focused=next;self.remember_page_focus();Some(next)
  }
  pub(crate) fn take_focus_reveal(&mut self,ui:&App)->Option<UiInput>{
    if !self.focus_reveal_pending || !self.pad_mode || self.focus_scope!=self.current_input_scope(ui){return None;}
    let rect=self.registry.rect(self.focused)?;
    self.focus_reveal_pending=false;
    if !self.focus_layout.region(self.focused).page(){return None;}
    let top=if self.page=="home"&&!self.detail.open{0.}else{62.};
    let delta=crate::input::reveal_delta(rect.top,rect.bottom,top+10.,ui.get_rendered_height()-ui.get_pad_bottom_inset()-10.);
    (delta!=0.).then_some(UiInput::Scroll(delta))
  }
 pub(super) fn tab_input_focus(&mut self,previous:bool)->Option<UiInput>{let items=self.input_candidates();if items.is_empty(){return None;}let index=items.iter().position(|(id,_)|*id==self.focused);let next=match index{Some(i)=>(i as i32+if previous{-1}else{1}).rem_euclid(items.len()as i32)as usize,None=>if previous{items.len()-1}else{0}};let old=self.registry.rect(self.focused);self.focused=items[next].0;old.map(|from|UiInput::Reveal(from,items[next].1))}
 pub(super) fn open_focused_menu(&mut self,ui:&App){
  if self.menu.is_some()||self.manage_menu_open{self.menu=None;self.manage_menu_open=false;self.paint(ui);return;}
  if !self.focus_scope.starts_with("page:"){return;}
  if self.picker.is_some()||self.dialog.is_some()||self.content.open||self.gallery.is_some(){return;}
   if self.detail.open{if !self.detail_has_manage_menu(){return;}if let Some(r)=self.registry.rect(7213){self.manage_menu_anchor=(r.right-215.0,r.bottom+6.0);}self.manage_menu_open=!self.manage_menu_open;self.paint(ui);return;}
  let card=ui.get_library_rows().iter().flat_map(|row|row.cards.iter().collect::<Vec<_>>()).find(|c|c.focus_id==self.focused||c.menu_id==self.focused).map(|c|c.key.to_string())
   .or_else(||ui.get_recent_games().iter().find(|c|c.focus_id==self.focused).map(|c|c.key.to_string()))
   .or_else(||ui.get_recents().iter().find(|c|c.focus_id==self.focused).map(|c|c.id.to_string()));
  let Some(id)=card.filter(|id|snapshot::game(&self.snapshot,id).is_some())else{return;};let position=self.registry.rect(self.focused).map(|r|format!("{},{}",r.left,r.bottom)).unwrap_or_default();self.open_library_menu(ui,&id,&position);
 }
 pub(super) fn social_step_back(&mut self,ui:&App){
   if self.social.relationship.cancel_confirmation(){self.paint(ui);return;}
    if self.expanded_profile && self.social.tab=="profile" {self.expanded_profile=false;self.paint(ui);return;}
  if self.social.choosing_chat{self.social.choosing_chat=false;self.social.tab="chats".into();}
  if self.social.tab=="profile"&&!self.social.profile_target.is_empty()&&self.social.profile_target!="me"{self.social.tab="friends".into();self.social.profile_target="me".into();self.social.profile=None;}
  self.social.selected=None;self.social.conversation=None;self.paint(ui);
 }
 pub(crate) fn scroll_pad_view(&self,ui:&App,distance:f32)->bool {
  use crate::generated::{PadScroll,PadScrollLayer::*};
  if !distance.is_finite()||distance==0.||ui.get_booting()||self.text_entry_active(ui)||self.current_input_scope(ui)!=self.focus_scope{return false;}
  let scope=self.focus_scope.as_str();
  let layer=if scope.starts_with("page:"){Page}
  else if scope.starts_with("picker:"){Picker}
  else if scope=="game-settings"{GameSettings}
  else if scope.starts_with("dialog:")&&ui.get_install_content_open(){Install}
  else if scope.starts_with("dialog:"){Dialog}
  else if scope.starts_with("content:"){Content}
  else if scope=="achievements"{Achievements}
  else if scope=="notifications"{Notifications}
  else if scope.starts_with("social:"){
    match ui.get_social_tab().as_str(){
      "friends"=>People,"chats" if ui.get_social_in_detail()&&!ui.get_social_choosing_chat()=>Chat,
      "chats" if ui.get_social_choosing_chat()=>People,"chats"=>Inbox,"profile"=>Profile,"party"=>Party,_=>return false,
    }
  }else{return false;};
  let scroll=ui.global::<PadScroll>();scroll.set_layer(layer);scroll.set_distance(distance);
  scroll.set_sequence(scroll.get_sequence()%1_000_000_000+1);true
 }
 pub(crate) fn keyboard_input(&mut self,ui:&App,wire:&Wire,text:&str,control:bool,shift:bool,alt:bool,meta:bool)->Option<UiInput>{
  // Winit releases the visual pad mode before dispatching a real key.
  self.pad_mode=ui.get_pad();
  self.switch_input_scope(self.current_input_scope(ui));self.settle_focus();
  use slint::platform::Key;use crate::input::{PadAction,Direction};if control||alt||meta{return None;}
  let is=|key:Key|{let value:slint::SharedString=key.into();text==value.as_str()};
  if self.text_entry_active&&!is(Key::Tab){if is(Key::Escape){self.text_entry_active=false;ui.global::<crate::generated::Focus>().set_text_entry(false);}return None;}
  if is(Key::Tab){self.text_entry_active=false;ui.global::<crate::generated::Focus>().set_text_entry(false);}
  let effect=if is(Key::Escape){self.pad_action(ui,wire,PadAction::Back)}else if is(Key::Tab){self.tab_input_focus(shift)}else if is(Key::Return)||text==" "{self.pad_action(ui,wire,PadAction::Accept)}else if is(Key::F10)&&shift{self.open_focused_menu(ui);None}else{
   let action=[(Key::UpArrow,Direction::Up),(Key::DownArrow,Direction::Down),(Key::LeftArrow,Direction::Left),(Key::RightArrow,Direction::Right)].into_iter().find(|(key,_)|is(*key)).map(|(_,d)|PadAction::Direction(d));action.and_then(|action|self.pad_action(ui,wire,action))};ui.global::<crate::generated::Focus>().set_focused(self.focused);ui.global::<crate::generated::Focus>().set_keyboard(true);effect
 }
}

#[cfg(test)]
mod tests{
 use super::*;
 fn controller()->Controller{let mut c=Controller::new(crate::i18n::Lang::new("en"));c.focus_scope="page:library:".into();c.paint_generation=7;c.focus_view_ids.extend([2210,2211,2212,25001]);c.geometry.set_route(&c.focus_scope);c}
 fn rect(c:&mut Controller,id:i32,y:f32,enabled:bool){c.publish_geometry(FocusRectDto{generation:c.paint_generation as i32,id,layer:0,x:260.,y,width:100.,height:30.,enabled});}
 #[test]
 fn navigation_acquires_first_target_and_disabled_rect_removes_previous_target(){let mut c=controller();rect(&mut c,2210,10.,true);rect(&mut c,2211,60.,true);c.flush_geometry();c.focused=0;assert_eq!(c.navigate_focus(crate::input::Direction::Down),Some(2210));rect(&mut c,2210,10.,false);c.flush_geometry();assert_eq!(c.focused,2211);assert!(c.registry.rect(2210).is_none());}
 #[test]
 fn previous_frame_publication_and_removed_control_cannot_survive_route_generation(){let mut c=controller();rect(&mut c,2210,10.,true);c.flush_geometry();let old=c.paint_generation;c.paint_generation+=1;c.geometry.set_route("page:settings:");c.registry.invalidate(c.paint_generation,"page:settings:");c.publish_geometry(FocusRectDto{generation:old as i32,id:2210,layer:0,x:1.,y:1.,width:50.,height:30.,enabled:true});c.flush_geometry();assert!(c.registry.rect(2210).is_none());assert!(c.registry.rect(c.focused).is_none());}
 #[test]
 fn menu_wrap_skips_disabled_entries_and_never_navigates_background(){let mut c=controller();c.menu=Some(MenuState{game_id:"fixture".into(),social_owner:None,x:0.,y:0.,items:vec![MenuItemSpec{action:"one".into(),label:"One".into(),enabled:true,danger:false,focus_id:7500},MenuItemSpec{action:"two".into(),label:"Two".into(),enabled:false,danger:false,focus_id:7501},MenuItemSpec{action:"three".into(),label:"Three".into(),enabled:true,danger:false,focus_id:7502}]});c.focus_scope="menu:fixture".into();rect(&mut c,2210,0.,true);rect(&mut c,7500,10.,true);rect(&mut c,7501,50.,true);rect(&mut c,7502,90.,true);c.flush_geometry();c.focused=7500;assert_eq!(c.navigate_focus(crate::input::Direction::Down),Some(7502));assert_eq!(c.navigate_focus(crate::input::Direction::Down),Some(7500));assert_eq!(c.navigate_focus(crate::input::Direction::Up),Some(7502));}
 #[test]
 fn empty_republish_gap_keeps_logical_focus_but_never_old_geometry(){let mut c=controller();rect(&mut c,2212,10.,true);c.flush_geometry();c.focused=2212;c.paint_generation+=1;c.registry.invalidate(c.paint_generation,&c.focus_scope);c.flush_geometry();assert_eq!(c.focused,2212);assert!(c.registry.rect(2212).is_none());rect(&mut c,2212,10.,true);c.flush_geometry();assert_eq!(c.focused,2212);}
 #[test]
 fn gamepad_regression_partial_layout_never_moves_focus_to_an_earlier_report() {
   let mut c=controller();c.pad_mode=true;c.focused=2212;
   rect(&mut c,2212,60.,true);c.flush_geometry();
   c.paint_generation+=1;c.registry.invalidate(c.paint_generation,&c.focus_scope);
   rect(&mut c,2210,10.,true);c.flush_geometry();assert_eq!(c.focused,2212);
   assert!(c.navigate_focus(crate::input::Direction::Up).is_none());
   assert!(c.registry.rect(2212).is_none(),"no activation may use its previous rectangle");
   rect(&mut c,2212,60.,true);c.flush_geometry();assert_eq!(c.focused,2212);
   rect(&mut c,2212,60.,false);c.flush_geometry();assert_eq!(c.focused,2210);
 }
 #[test]
 fn unported_foreground_never_reuses_a_background_control(){let mut c=controller();c.focus_scope="unported:social".into();rect(&mut c,2210,10.,true);c.flush_geometry();assert!(!c.input_allows(2210));assert!(c.navigate_focus(crate::input::Direction::Down).is_none());}
 #[test]
 fn nested_picker_restores_dialog_then_original_card_focus(){let mut c=controller();c.focused=25001;c.switch_input_scope("dialog:fixture:one".into());c.focused=5302;c.switch_input_scope("picker:game-locale".into());c.focused=4100;c.switch_input_scope("dialog:fixture:one".into());assert_eq!(c.focused,5302);c.switch_input_scope("page:library:".into());assert_eq!(c.focused,25001);}
}
