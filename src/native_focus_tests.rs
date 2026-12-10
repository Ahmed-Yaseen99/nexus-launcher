//! Production Slint scene through Slint's offscreen software window.
//! No display server, account, SDK companion, controller device or game.
use slint::{ComponentHandle,PhysicalSize,Rgb8Pixel};
use slint::platform::{Platform,PlatformError,WindowAdapter};
use slint::platform::software_renderer::{MinimalSoftwareWindow,RepaintBufferType};
use std::{cell::{Cell,RefCell},rc::Rc,time::Duration};
use crate::controller::{Controller,FocusRectDto,UiInput,DialogState};
struct ScenePlatform{window:Rc<MinimalSoftwareWindow>,clock:Rc<Cell<Duration>>}
impl Platform for ScenePlatform{
 fn create_window_adapter(&self)->Result<Rc<dyn WindowAdapter>,PlatformError>{Ok(self.window.clone())}
 fn duration_since_start(&self)->Duration{self.clock.get()}
}
#[test]
fn gamepad_home_feedback_published_cards_arrows_hints_and_social() {
    use crate::input::{Direction::{Down,Left,Right},PadAction,PadFrame,PadInput};
    use crate::generated::Focus;
    use slint::Model;
    use serde_json::json;
    const W:usize=1280;
    const H:usize=800;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(W as u32,H as u32));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let (wire,_)=crate::wire::Wire::capturing_for_tests();
    let reports=Rc::new(RefCell::new(Vec::new()));let out=reports.clone();
    ui.global::<Focus>().on_publish(move|generation,id,layer,x,y,width,height,enabled|out.borrow_mut().push(FocusRectDto{generation,id,layer,x,y,width,height,enabled}));
    let c=ctrl.clone();let back=ui.as_weak();let w=wire.clone();
    ui.on_intent(move|action,target,value|if crate::scene_input::intent_allowed(){if let Some(ui)=back.upgrade(){c.borrow_mut().intent(&ui,&w,"inert",&crate::domain::connection::Connection::Ready,&action,&target,&value);}});
    let c=ctrl.clone();let back=ui.as_weak();
    ui.global::<Focus>().on_request(move|id,_|if crate::scene_input::focus_requested(id){if let Some(ui)=back.upgrade(){c.borrow_mut().focus_moved(&ui,id);}});
    let pixels=RefCell::new(vec![Rgb8Pixel::default();W*H]);
    let frame=||{
        for _ in 0..5 {
            clock.set(clock.get()+Duration::from_millis(20));slint::platform::update_timers_and_animations();
            let width=window.size().width as usize;
            window.draw_if_needed(|r|{r.render(&mut pixels.borrow_mut(),width);});
            let mut c=ctrl.borrow_mut();for rect in reports.borrow_mut().drain(..){c.publish_geometry(rect);}c.flush_geometry();
            ui.global::<Focus>().set_focused(c.focused);
            if let Some(UiInput::Scroll(distance))=c.take_focus_reveal(&ui){c.scroll_pad_view(&ui,distance);}
        }
    };
    let games=(0..3).map(|i|json!({"id":format!("played-{i}"),"title":format!("Played {i}"),"path":"/inert","installState":"ready","lastPlayed":format!("2026-11-{}T08:00:00Z",27-i)})).collect::<Vec<_>>();
    let products=|base:u64|crate::domain::json::Json::from_value(&json!({"products":(0..15).map(|i|json!({"productId":format!("{:012}",base+i),"title":format!("Fixture {base} {i}")})).collect::<Vec<_>>()}));
    {
        let mut c=ctrl.borrow_mut();c.apply_snapshot(&ui,&json!({"settings":{"firstRunCompleted":true},"games":games}));
        c.store.featured=Some(products(200));c.gamepass.shelf=Some(products(400));c.paint(&ui);
    }
    frame();assert!(ctrl.borrow().registry.rect(1060).is_some(),"mouse retains the Social shortcut");
    ctrl.borrow_mut().input_mode_changed(&ui,true);frame();
    assert!(ctrl.borrow().registry.rect(1060).is_none(),"no duplicate Social target in pad mode");
    ctrl.borrow_mut().input_mode_changed(&ui,false);frame();
    assert!(ctrl.borrow().registry.rect(1060).is_some(),"mouse target returns without a page repaint");
    ctrl.borrow_mut().input_mode_changed(&ui,true);ctrl.borrow_mut().paint(&ui);frame();
    let run=|action:PadAction| {
        let effect=ctrl.borrow_mut().pad_action(&ui,&wire,action);
        match effect {
            Some(UiInput::Activate(id,generation))=>{let rect=ctrl.borrow().activation_rect(id,generation,&ui).unwrap_or_else(||panic!("no live activation {id}"));crate::app::activate_scene_control(&ui,id,rect);}
            Some(UiInput::Reveal(_,to))=>{let dy=crate::input::reveal_delta(to.top,to.bottom,10.,ui.get_rendered_height()-ui.get_pad_bottom_inset()-10.);if dy!=0.{ctrl.borrow().scroll_pad_view(&ui,dy);}}
            Some(UiInput::Scroll(dy))=>{ctrl.borrow().scroll_pad_view(&ui,dy);}
            None=>(),
        }
        frame();
    };
    let at=||ctrl.borrow().focused;
    let dir=|d|run(PadAction::Direction(d));
    let pad_bar=|| {
        let width=window.size().width as usize;let height=window.size().height as usize;
        let edge=if ui.get_narrow_sidebar(){82}else{242};
        let inset=ui.get_pad_bottom_inset();assert!((32.0..=60.0).contains(&inset),"dock stays compact, including when wrapped: {inset}");
        let mut ink=0;
        let pixels=pixels.borrow();
        let top=height-inset.round() as usize;
        let tint=Rgb8Pixel{r:32,g:34,b:40};
        for x in [edge+4,width-4] {
            assert_ne!(pixels[(top-1)*width+x],tint,"dock must not start above the viewport boundary");
            assert_eq!(pixels[(top+2)*width+x],tint,"dock starts at the same line across the content lane");
            assert_eq!(pixels[(height-1)*width+x],tint,"no gap below or beside the dock");
        }
        let center=(width+edge)/2;
        for y in top+3..height-3 {for x in center-140..center+140 {let p=pixels[y*width+x];if p.r>210&&p.g>210&&p.b>210 {ink+=1;}}}
        assert!(ink>80,"rendered hint text must be visible, not just a frame ({ink} bright pixels)");
    };
    let assert_quiet_focus=|id|{
        let rect=ctrl.borrow().registry.rect(id).unwrap();
        let x=((rect.left+rect.right)/2.).round() as usize;
        let y=rect.top.round() as usize;
        let pixels=pixels.borrow();
        let near=(y-1..=y+4).map(|row|pixels[row*W+x]).collect::<Vec<_>>();
        assert_eq!(near.iter().filter(|&&p|p==Rgb8Pixel{r:160,g:187,b:152}).count(),1,
            "target {id} gets a single muted green edge: {near:?}");
        assert!(!near.iter().any(|p|p.r>240&&p.g>240&&p.b>240),"target {id} must not retain the old white border");
    };
    assert!(ui.get_pad_hint_label().contains("A: Select")&&ui.get_pad_hint_label().contains("View: Social"));pad_bar();
    ctrl.borrow_mut().focus_moved(&ui,1010);frame();assert_quiet_focus(1010);
    let home=ui.get_nav().row_data(0).unwrap().focus_id;
    ctrl.borrow_mut().focus_moved(&ui,home);dir(Right);assert_eq!(at(),1021);
    assert_quiet_focus(1021);
    dir(Right);assert_eq!(at(),1201,"right from lead reaches upper small card");
    run(PadAction::Accept);assert_eq!(ctrl.borrow().detail.id,"played-1");pad_bar();
    run(PadAction::Back);assert_eq!(at(),1201);
    dir(Down);assert_eq!(at(),1202,"down reaches lower small card");
    run(PadAction::Accept);assert_eq!(ctrl.borrow().detail.id,"played-2");
    run(PadAction::Back);assert_eq!(at(),1202);dir(Left);assert_eq!(at(),1021);
    dir(Down);if at()==1020 {dir(Down);}
    assert!((1250..1265).contains(&at()),"down enters Picks cards, got {}",at());
    let shelf=|left,right,base,first:&dyn Fn()->i32| {
        for _ in 0..20 {if at()==right{break;}dir(Right);}
        assert_eq!(at(),right,"right arrow belongs to the carousel");dir(Right);assert_eq!(at(),right);
        for _ in 0..20 {let old=first();run(PadAction::Accept);assert_eq!(ui.get_page(),"home");assert!(!ui.get_detail_open());assert_eq!(at(),right);if first()==old{break;}}
        assert!(first()>0,"the real right arrow pages the shelf");
        dir(Left);assert!((base..base+15).contains(&at()));
        for _ in 0..20 {if at()==left{break;}dir(Left);}
        assert_eq!(at(),left,"left arrow belongs to the carousel");dir(Left);assert_eq!(at(),left);
        for _ in 0..20 {let old=first();run(PadAction::Accept);assert_eq!(at(),left);assert_eq!(ui.get_page(),"home");if old==first(){break;}}
        assert_eq!(first(),0);dir(Right);assert_eq!(at(),base);dir(Left);assert_eq!(at(),base,"start-of-shelf Left cannot jump to Home");
    };
    shelf(1061,1062,1250,&||ui.get_home_picks_first());
    dir(Down);assert!((1300..1315).contains(&at()),"down enters Game Pass cards, got {}",at());
    shelf(1063,1064,1300,&||ui.get_home_pass_first());
    let saved=at();let mut decoder=PadInput::new();let start=std::time::Instant::now();let mut pad=PadFrame::default();
    assert_eq!(decoder.poll(&pad,start,false).0,None);
    pad.buttons[8]=true;run(decoder.poll(&pad,start+Duration::from_millis(16),false).0.unwrap());assert!(ui.get_social_open());
    ctrl.borrow_mut().focus_moved(&ui,9401);dir(Down);assert_ne!(at(),9401,"Down leaves the Social close button");
    pad.buttons[8]=false;assert_eq!(decoder.poll(&pad,start+Duration::from_millis(32),false).0,None);
    pad.buttons[8]=true;run(decoder.poll(&pad,start+Duration::from_millis(48),false).0.unwrap());assert!(!ui.get_social_open());assert_eq!(at(),saved);
    window.set_size(PhysicalSize::new(800,600));frame();pad_bar();
    ui.set_install_content_open(true);frame();assert_eq!(ui.get_pad_bottom_inset(),0.);
    ui.set_install_content_open(false);ui.set_pad(false);frame();assert_eq!(ui.get_pad_bottom_inset(),0.);
}

#[test]
fn gamepad_parity_compiled_library_store_and_scroll_layers() {
    use crate::input::{Direction,PadAction,PadFrame,PadInput};
    use slint::Model;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();ui.set_booting(false);
    window.set_size(PhysicalSize::new(1280,900));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let (wire,_)=crate::wire::Wire::capturing_for_tests();
    let reports=Rc::new(RefCell::new(Vec::new()));let out=reports.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|generation,id,layer,x,y,width,height,enabled|out.borrow_mut().push(FocusRectDto{generation,id,layer,x,y,width,height,enabled}));
    let c=ctrl.clone();let back=ui.as_weak();let w=wire.clone();
    ui.on_intent(move|action,target,value|{if crate::scene_input::intent_allowed(){if let Some(ui)=back.upgrade(){c.borrow_mut().intent(&ui,&w,"pad-parity-fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}}});
    let c=ctrl.clone();let back=ui.as_weak();
    ui.global::<crate::generated::Focus>().on_request(move|id,_|{if crate::scene_input::focus_requested(id){if let Some(ui)=back.upgrade(){c.borrow_mut().focus_moved(&ui,id);}}});
    let pixels=RefCell::new(vec![Rgb8Pixel::default();1280*900]);
    let frame=||{
        for _ in 0..4 {clock.set(clock.get()+Duration::from_millis(20));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut pixels.borrow_mut(),1280);});}
        let mut c=ctrl.borrow_mut();for rect in reports.borrow_mut().drain(..){c.publish_geometry(rect);}c.flush_geometry();
        ui.global::<crate::generated::Focus>().set_focused(c.focused);
        if let Some(UiInput::Scroll(distance))=c.take_focus_reveal(&ui){c.scroll_pad_view(&ui,distance);}
    };
    let data=|extra:bool| {
        let mut games=(0..32).map(|i|serde_json::json!({"id":format!("game-{i:02}"),"title":format!("Game {i:02}"),"path":format!("/inert/game-{i:02}"),"installState":"ready"})).collect::<Vec<_>>();
        if extra {games.push(serde_json::json!({"id":"new-first","title":"AAA","path":"/inert/front","installState":"ready"}));}
        serde_json::json!({"settings":{"firstRunCompleted":true,"libraryFilters":{"kind":"all"}},"games":games,"downloads":[]})
    };
    ui.set_pad(true);
    ctrl.borrow_mut().apply_snapshot(&ui,&data(false));frame();
    let nav=|key:&str|ui.get_nav().iter().find(|row|row.key==key).unwrap().focus_id;
    let card=|row,col|ui.get_library_rows().row_data(row).unwrap().cards.row_data(col).unwrap();
    let action=|key:PadAction| {
        let effect=ctrl.borrow_mut().pad_action(&ui,&wire,key);
        match effect {
            Some(UiInput::Activate(id,generation))=>{let rect=ctrl.borrow().activation_rect(id,generation,&ui).expect("live Slint target");crate::app::activate_scene_control(&ui,id,rect);}
            Some(UiInput::Scroll(delta))=>{ctrl.borrow().scroll_pad_view(&ui,delta);}
            _=>(),
        }
        frame();
    };
    ctrl.borrow_mut().focus_moved(&ui,nav("home"));
    let nav_before=ui.get_nav().iter().map(|row|(row.key.to_string(),row.focus_id,ctrl.borrow().registry.rect(row.focus_id))).collect::<Vec<_>>();
    assert!(nav_before.iter().all(|(_,_,rect)|rect.is_some()),"actual sidebar must publish nav: {nav_before:?}, scope={}",ctrl.borrow().geometry.route());
    action(PadAction::Direction(Direction::Down));assert_eq!(ui.get_page(),"library","nav={nav_before:?}, scope={}, focus={}, pad={}",ctrl.borrow().geometry.route(),ctrl.borrow().focused,ctrl.borrow().pad_mode);assert_eq!(ctrl.borrow().focused,nav("library"));
    action(PadAction::Direction(Direction::Right));assert_eq!(ctrl.borrow().focused,card(0,0).focus_id);
    action(PadAction::Direction(Direction::Right));let wanted=card(0,1);assert_eq!(ctrl.borrow().focused,wanted.focus_id);
    action(PadAction::Direction(Direction::Left));action(PadAction::Direction(Direction::Left));assert_eq!(ctrl.borrow().focused,nav("library"));
    action(PadAction::Direction(Direction::Right));assert_eq!(ctrl.borrow().focused,card(0,0).focus_id);
    action(PadAction::Direction(Direction::Right));assert_eq!(ctrl.borrow().focused,wanted.focus_id);
    action(PadAction::Accept);assert!(ui.get_detail_open());assert_eq!(ctrl.borrow().detail.id,wanted.key.as_str());
    {let mut c=ctrl.borrow_mut();c.detail.achievements_open=true;c.detail.achievements_filter="all".into();c.paint(&ui);}frame();
    ctrl.borrow_mut().focus_moved(&ui,7420);action(PadAction::Direction(Direction::Down));
    assert!(matches!(ctrl.borrow().focused,7422|7423),"Down reaches a live filter from Close");
    if ctrl.borrow().focused==7423{action(PadAction::Direction(Direction::Left));}
    action(PadAction::Accept);assert_eq!(ctrl.borrow().detail.achievements_filter,"unlocked");
    action(PadAction::Back);assert!(!ctrl.borrow().detail.achievements_open);
    ctrl.borrow_mut().apply_snapshot(&ui,&data(true));frame();action(PadAction::Back);assert!(!ui.get_detail_open());
    let same=ui.get_library_rows().iter().flat_map(|r|r.cards.iter().collect::<Vec<_>>()).find(|c|c.key==wanted.key).unwrap();
    assert_ne!(same.focus_id,wanted.focus_id,"Fixture must actually move the card");assert_eq!(ctrl.borrow().focused,same.focus_id,"B restores the game, not its reused slot");
    // The selection must be rendered, not just a number in the focus model.
    let focus_rect=ctrl.borrow().registry.rect(same.focus_id).unwrap();
    let x=((focus_rect.left+focus_rect.right)/2.) as usize;
    let y=focus_rect.top as usize;
    let active_edge=(y..y+7).map(|row|pixels.borrow()[row*1280+x]).collect::<Vec<_>>();
    assert_eq!(active_edge.iter().filter(|&&p|p==Rgb8Pixel{r:160,g:187,b:152}).count(),1,
        "the selected Library card must show one muted green edge: {active_edge:?}");
    assert!(!active_edge.iter().any(|p|p.r>240&&p.g>240&&p.b>240),"the selected card must not retain the old white ring");
    let before=ctrl.borrow().registry.rect(same.focus_id).unwrap().top;
    let mut decoder=PadInput::new();let time=std::time::Instant::now();let mut pad=PadFrame::default();decoder.poll(&pad,time,false);pad.right_y=0.9;
    let decoded=decoder.poll(&pad,time+Duration::from_millis(24),false);assert_eq!(decoded.0,None);assert_eq!(decoded.1,0.9);
    assert!(ctrl.borrow().scroll_pad_view(&ui,decoded.1*120.));frame();frame();
    let after=ctrl.borrow().registry.rect(same.focus_id).unwrap().top;assert!(after<before-20.,"{before} -> {after}");
    assert_eq!(ctrl.borrow().focused,same.focus_id,"scroll is not a focus move");
    {let mut c=ctrl.borrow_mut();c.dialog=Some(DialogState{kind:"backend-diagnostics".into(),target:"inert".into(),title:"Pad scroll fixture".into(),detail:(0..200).map(|n|format!("{n:03} {}",if n%2==0 {"A shorter row"}else{"A longer row of diagnostic characters"})).collect::<Vec<_>>().join("\n"),cancel:"Close".into(),confirm:None,danger:None,busy:false});c.paint(&ui);}frame();
    let pixels_at=|x:usize,y:usize,width:usize,height:usize| {
        let pixels=pixels.borrow();(y..y+height).flat_map(|r|(x..x+width).map(move|c|r*1280+c)).map(|i|(pixels[i].r,pixels[i].g,pixels[i].b)).collect::<Vec<_>>()
    };
    let dialog_before=pixels_at(180,210,300,260);let bg=pixels_at(1144,440,65,120);
    assert!(ctrl.borrow().scroll_pad_view(&ui,200.));frame();frame();
    assert!(dialog_before!=pixels_at(180,210,300,260),"the actual dialog text must scroll");assert!(bg==pixels_at(1144,440,65,120),"dialog scrolling must never reach its background");
    ui.set_text_entry_active(true);assert!(!ctrl.borrow().scroll_pad_view(&ui,180.));assert_eq!(decoder.poll(&pad,time+Duration::from_millis(48),true).1,0.);
    ui.set_text_entry_active(false);action(PadAction::Back);assert!(!ui.get_dialog_open());
    action(PadAction::NextPage);assert_eq!(ui.get_page(),"store");
    {
        let mut c=ctrl.borrow_mut();
        c.store.browse=Some(crate::domain::json::Json::from_value(&serde_json::json!({"products":[
            {"productId":"AAA000000001","title":"First Store card"},
            {"productId":"AAA000000002","title":"Second Store card"}]})));
        c.paint(&ui);
    }
    frame();ctrl.borrow_mut().focus_moved(&ui,nav("store"));
    action(PadAction::Direction(Direction::Right));let first=ui.get_store_rows().row_data(0).unwrap().cards.row_data(0).unwrap();
    assert_eq!(ctrl.borrow().focused,first.focus_id);action(PadAction::Accept);
    assert!(ui.get_detail_open());assert_eq!(ctrl.borrow().detail.product_id,first.product_id.as_str());
    action(PadAction::Back);assert!(!ui.get_detail_open());assert_eq!(ctrl.borrow().focused,first.focus_id);
    action(PadAction::PreviousPage);assert_eq!(ui.get_page(),"library");assert_eq!(ctrl.borrow().focused,same.focus_id);
    action(PadAction::Search);assert!(ui.get_editing_search());assert!(!ui.get_search_open());
    action(PadAction::Back);assert!(!ui.get_editing_search());assert_eq!(ui.get_page(),"library");
    assert_eq!(ctrl.borrow().focused,same.focus_id,"B leaves the empty search editor, not the Library");
    ctrl.borrow_mut().navigate(&ui,"settings");frame();
    let settings=ui.get_bottom_nav().row_data(0).unwrap().focus_id;
    assert!(ctrl.borrow().registry.rect(settings).is_some(),"actual Settings nav item participates");
    ctrl.borrow_mut().focus_moved(&ui,settings);action(PadAction::Direction(Direction::Right));
    let top_control=ctrl.borrow().focused;assert_ne!(top_control,settings);
    let top=ctrl.borrow().registry.rect(top_control).unwrap().top;
    assert!(ctrl.borrow().scroll_pad_view(&ui,180.));frame();frame();
    assert!(ctrl.borrow().registry.rect(top_control).unwrap().top < top-20.,"right stick scrolls Settings, not the sidebar");
}

#[test]
fn social_chats_pad_can_return_from_the_inbox_to_every_tab() {
    use crate::input::{Direction,PadAction};
    use serde_json::json;
    use slint::Model;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1431,902));
    ui.show().unwrap();
    let pending=Rc::new(RefCell::new(Vec::new()));
    let sink=pending.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|generation,id,layer,x,y,width,height,enabled|{
        sink.borrow_mut().push(FocusRectDto{generation,id,layer,x,y,width,height,enabled});
    });
    let mut ctrl=Controller::new(crate::i18n::Lang::new("en"));
    ctrl.implemented.extend([crate::core_social::PARTY_ACTIVE.into(),crate::core_social::PARTY_INVITES.into()]);
    ui.set_pad(true);
    ctrl.apply_snapshot(&ui,&json!({"settings":{"firstRunCompleted":true},"auth":{"stored":true,"username":"fixture","player":"fixture"}}));
    ctrl.social_open=true;
    ctrl.social.identity=Some("fixture".into());
    ctrl.social.tab="friends".into();
    ctrl.social.inbox=Some(crate::domain::json::Json::from_value(&json!((0..18).map(|i|
        json!({"id":format!("chat-{i}"),"type":"OneToOne","participants":[format!("{}",1000000000000000u64+i)],"gamertag":"Fixture peer"})
    ).collect::<Vec<_>>())));
    ctrl.paint(&ui);
    let (wire,_)=crate::wire::Wire::capturing_for_tests();
    let mut pixels=vec![Rgb8Pixel::default();1431*902];
    let mut frame=|ctrl:&mut Controller|{
        for _ in 0..5 {
            clock.set(clock.get()+Duration::from_millis(40));
            slint::platform::update_timers_and_animations();
            window.draw_if_needed(|r|{r.render(&mut pixels,1431);});
        }
        for rect in pending.borrow_mut().drain(..) {ctrl.publish_geometry(rect);}
        ctrl.flush_geometry();
    };
    frame(&mut ctrl);
    ctrl.intent(&ui,&wire,"native-social-fixture",&crate::domain::connection::Connection::Ready,"social-tab","chats","");
    frame(&mut ctrl);
    assert_eq!(ui.get_social_tab(),"chats");
    assert!(!ui.get_social_in_detail());
    assert_eq!(ui.get_social_tabs().row_count(),4);
    for id in [9401,9411,9500,9501,9502,9503,9800,9801] {
        assert!(ctrl.registry.rect(id).is_some(),"missing rendered control {id}; published={}",ctrl.registry.reported(id));
    }
    // The old geometry-only route skips the centered strip in this layout.
    ctrl.focus_moved(&ui,9411);
    assert_eq!(ctrl.navigate_focus(Direction::Up),Some(9401));
    assert_eq!(ctrl.navigate_focus(Direction::Down),Some(9411));
    let step=|ctrl:&mut Controller,dir|{ctrl.pad_action(&ui,&wire,PadAction::Direction(dir));ctrl.focused};
    ctrl.focus_moved(&ui,9801);
    assert_eq!(step(&mut ctrl,Direction::Up),9800);
    assert_eq!(step(&mut ctrl,Direction::Up),9411);
    assert_eq!(step(&mut ctrl,Direction::Up),9502,"Up from the + must not jump over the tabs to Close");
    assert_eq!(step(&mut ctrl,Direction::Left),9501);
    assert_eq!(step(&mut ctrl,Direction::Left),9500);
    assert_eq!(step(&mut ctrl,Direction::Right),9501);
    assert_eq!(step(&mut ctrl,Direction::Right),9502);
    assert_eq!(step(&mut ctrl,Direction::Right),9503);
    let before=ctrl.registry.rect(9800).unwrap().top;
    assert!(ctrl.scroll_pad_view(&ui,220.));
    frame(&mut ctrl);
    assert!(ctrl.registry.rect(9800).unwrap().top < before-100.);
    ctrl.focus_moved(&ui,9401);
    assert_eq!(step(&mut ctrl,Direction::Down),9502,"Down from Close must return to the tabs even with a scrolled inbox");
    ctrl.focus_moved(&ui,9411);
    assert_eq!(step(&mut ctrl,Direction::Up),9502,"clipped chat rows cannot steal the tab return");
}

#[test]
fn compiled_scene_routes_actual_select_hit_to_its_original_callback(){
 let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);let clock=Rc::new(Cell::new(Duration::ZERO));slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
 let ui=crate::generated::App::new().unwrap();ui.set_booting(false);ui.set_page("library".into());ui.set_pad(true);ui.set_library_show_sort(true);ui.set_library_sort_value("Default".into());ui.set_library_access_value("All".into());ui.set_library_play_value("All".into());window.set_size(PhysicalSize::new(1280,900));ui.show().unwrap();
 let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));ctrl.borrow_mut().page="library".into();ctrl.borrow_mut().library.kind="gamepass".into();let(wire,request_frames)=crate::wire::Wire::capturing_for_tests();
 let rects=Rc::new(RefCell::new(Vec::new()));let out=rects.clone();ui.global::<crate::generated::Focus>().on_publish(move|generation,id,layer,x,y,width,height,enabled|{out.borrow_mut().push(FocusRectDto{generation,id,layer,x,y,width,height,enabled});});
 let actions=Rc::new(RefCell::new(Vec::new()));let out=actions.clone();let c=ctrl.clone();let weak=ui.as_weak();let w=wire.clone();ui.on_intent(move|action,target,value|{if !crate::scene_input::intent_allowed(){return;}out.borrow_mut().push(action.to_string());if let Some(ui)=weak.upgrade(){// Intentionally borrow the SAME controller, detecting reentrant pad dispatch.
 c.borrow_mut().intent(&ui,&w,"native-scene-fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}});
 let c=ctrl.clone();let weak=ui.as_weak();ui.global::<crate::generated::Focus>().on_request(move|id,_|{if !crate::scene_input::focus_requested(id){return;}if let Some(ui)=weak.upgrade(){c.borrow_mut().focus_moved(&ui,id);}});
 let mut pixels=vec![Rgb8Pixel::default();1280*900];let mut frame=||{for _ in 0..4{clock.set(clock.get()+Duration::from_millis(20));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut pixels,1280);});}let mut c=ctrl.borrow_mut();for rect in rects.borrow_mut().drain(..){c.publish_geometry(rect);}c.flush_geometry();};
 ctrl.borrow_mut().prepare_input_frame(&ui);ctrl.borrow().finish_input_frame(&ui);frame();
 assert!(ctrl.borrow().focused>0,"Initial controller navigation must acquire a live target");assert!(ctrl.borrow().registry.rect(2212).is_some(),"Actual SelectControl publishes its own rectangle");for hidden in [1011,1012,5099,6170,6180,7200]{assert!(ctrl.borrow().registry.rect(hidden).is_none(),"Hidden page leaked focus id {hidden}");}
 let select=ctrl.borrow().registry.rect(2212).unwrap();crate::app::activate_scene_control(&ui,2211,select);assert!(!ui.get_picker_open(),"A covered/stale coordinate may not authorize a different owning control");
 ctrl.borrow_mut().focus_moved(&ui,2212);let effect=ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Accept);let Some(UiInput::Activate(id,generation))=effect else{panic!("A must return an owned scene action")};let rect=ctrl.borrow().activation_rect(id,generation,&ui).unwrap();crate::app::activate_scene_control(&ui,id,rect);
 assert!(actions.borrow().iter().any(|a|a=="library-sort-menu"));assert!(ui.get_picker_open(),"Original controller callback must open the actual picker");assert!(ctrl.borrow().activation_rect(id,generation,&ui).is_none(),"Queued previous-frame activation must be rejected");frame();
 let picker_target=ctrl.borrow_mut().navigate_focus(crate::input::Direction::Down).unwrap();assert!((4099..4230).contains(&picker_target),"Directional navigation cannot escape the active picker scope");
 ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Back);assert!(!ui.get_picker_open());assert_eq!(ctrl.borrow().focused,2212,"Back restores the invoking control, not the first page button");frame();
 ui.set_library_show_sort(false);ctrl.borrow_mut().prepare_input_frame(&ui);ctrl.borrow().finish_input_frame(&ui);frame();assert!(ctrl.borrow().registry.rect(2212).is_none(),"A removed control in the SAME page cannot be resurrected by a late callback");ui.set_library_show_sort(true);ctrl.borrow_mut().prepare_input_frame(&ui);ctrl.borrow().finish_input_frame(&ui);frame();assert!(ctrl.borrow().registry.rect(2212).is_some());
 ui.set_library_has_more(true);ui.set_library_load_more("More".into());ctrl.borrow_mut().prepare_input_frame(&ui);ctrl.borrow().finish_input_frame(&ui);frame();assert!(ctrl.borrow().registry.rect(2990).is_none(),"Automatic pagination has no redundant manual focus target");ui.set_library_has_more(false);ctrl.borrow_mut().prepare_input_frame(&ui);ctrl.borrow().finish_input_frame(&ui);frame();assert!(ctrl.borrow().registry.rect(2990).is_none());
 ctrl.borrow_mut().dialog=Some(DialogState{kind:"fixture".into(),target:"scene".into(),title:"Confirm".into(),detail:"No operation will run".into(),cancel:"Cancel".into(),confirm:Some("Confirm".into()),danger:None,busy:false});ui.set_dialog_open(true);ui.set_dialog_title("Confirm".into());ui.set_dialog_cancel("Cancel".into());ui.set_dialog_confirm("Confirm".into());ui.set_dialog_show_cancel(true);ui.set_dialog_show_confirm(true);ui.set_dialog_confirm_enabled(true);ctrl.borrow_mut().prepare_input_frame(&ui);ctrl.borrow().finish_input_frame(&ui);frame();
 ctrl.borrow_mut().focused=2212;assert!(ctrl.borrow().activation_rect(2212,ctrl.borrow().paint_generation,&ui).is_none(),"Modal ownership rejects a background page target");assert!(ctrl.borrow().registry.rect(8800).is_some());assert!(ctrl.borrow().registry.rect(8830).is_some());
 ui.set_dialog_confirm_enabled(false);frame();assert!(ctrl.borrow().registry.rect(8830).is_none(),"Disabled controls must invalidate their previous geometry");
 ctrl.borrow_mut().focus_moved(&ui,8800);let generation=ctrl.borrow().paint_generation;let rect=ctrl.borrow().activation_rect(8800,generation,&ui).unwrap();crate::app::activate_scene_control(&ui,8800,rect);assert!(actions.borrow().iter().any(|a|a=="dialog-cancel"));assert!(!ui.get_dialog_open());
 // PC keeps its native widget path. A change of route never retains the old
 // select/card ids merely because their old bounds are still in the registry.
 ctrl.borrow_mut().page="settings".into();ui.set_page("settings".into());ctrl.borrow_mut().prepare_input_frame(&ui);ctrl.borrow().finish_input_frame(&ui);ctrl.borrow_mut().flush_geometry();frame();assert!(ctrl.borrow().registry.rect(2212).is_none());assert!(ctrl.borrow().activation_rect(8800,generation,&ui).is_none());
 // An inert UI snapshot is sufficient to verify Options target resolution;
 // no entitlement, SDK service or executable is supplied to this scene test.
 ctrl.borrow_mut().page="library".into();ctrl.borrow_mut().library.kind="all".into();ctrl.borrow_mut().apply_snapshot(&ui,&serde_json::json!({"settings":{"firstRunCompleted":true,"libraryFilters":{"kind":"all"}},"games":[{"id":"scene-game","title":"Inert scene game","path":"/unexecuted/scene-game","installState":"ready"}],"downloads":[]}));frame();
 use slint::Model;let card=ui.get_library_rows().iter().flat_map(|row|row.cards.iter().collect::<Vec<_>>()).find(|card|card.key=="scene-game").expect("Original presenter must render the inert saved-game card");ctrl.borrow_mut().focus_moved(&ui,card.focus_id);ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Options);assert!(ui.get_menu_open());assert_eq!(ctrl.borrow().menu.as_ref().unwrap().game_id,"scene-game");frame();ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Back);assert!(!ui.get_menu_open());ctrl.borrow_mut().focus_moved(&ui,1010);ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Options);assert!(!ui.get_menu_open(),"Options on an unrelated search control may not reuse a saved game target");
 // Foreground search owns unique identities, never sidebar recent ids.
 ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"search-edit","","Inert");frame();assert!(ui.get_search_open());let found=ui.get_search_results().row_data(0).unwrap();assert_eq!(found.id,"scene-game");assert_eq!(found.focus_id,14100);assert!(ctrl.borrow().registry.rect(card.focus_id).is_none());ctrl.borrow_mut().focus_moved(&ui,found.focus_id);let Some(UiInput::Activate(id,generation))=ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Accept)else{panic!("Search row must own activation")};let rect=ctrl.borrow().activation_rect(id,generation,&ui).unwrap();crate::app::activate_scene_control(&ui,id,rect);assert!(!ui.get_search_open());assert!(ctrl.borrow().detail.open);assert_eq!(ctrl.borrow().detail.id,"scene-game");assert_eq!(ctrl.borrow().page,"library");ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Back);frame();
 ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"notifications-toggle","","");frame();assert!(ui.get_notifications_open());assert!(!ui.get_notices_unsupported().is_empty(),"Unavailable provider is not an empty inbox");assert!(ctrl.borrow().registry.rect(card.focus_id).is_none());ctrl.borrow_mut().focus_moved(&ui,1070);let generation=ctrl.borrow().paint_generation;let rect=ctrl.borrow().activation_rect(1070,generation,&ui).unwrap();crate::app::activate_scene_control(&ui,1070,rect);assert!(!ui.get_notifications_open());
 ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"search-edit","","Inert");frame();ctrl.borrow_mut().focus_moved(&ui,14098);let generation=ctrl.borrow().paint_generation;let rect=ctrl.borrow().activation_rect(14098,generation,&ui).unwrap();crate::app::activate_scene_control(&ui,14098,rect);assert!(ctrl.borrow().search.is_empty());assert!(!ui.get_search_open());
 // Native Social chrome/tabs, nested Back and a presenter-owned inert person.
 ctrl.borrow_mut().focus_moved(&ui,1060);ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Social);frame();assert!(ui.get_social_open());assert!(ctrl.borrow().registry.rect(card.focus_id).is_none());ctrl.borrow_mut().focus_moved(&ui,9502);let generation=ctrl.borrow().paint_generation;let rect=ctrl.borrow().activation_rect(9502,generation,&ui).unwrap();crate::app::activate_scene_control(&ui,9502,rect);assert_eq!(ui.get_social_tab(),"chats");frame();ctrl.borrow_mut().focus_moved(&ui,9411);let generation=ctrl.borrow().paint_generation;let rect=ctrl.borrow().activation_rect(9411,generation,&ui).unwrap();crate::app::activate_scene_control(&ui,9411,rect);assert!(ui.get_social_choosing_chat());frame();ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Back);assert!(ui.get_social_open());assert!(!ui.get_social_in_detail());assert_eq!(ui.get_social_tab(),"chats");
 {let mut c=ctrl.borrow_mut();c.apply_snapshot(&ui,&serde_json::json!({"auth":{"player":"inert-menu-owner"},"settings":{"firstRunCompleted":true},"games":[{"id":"scene-game","title":"Inert scene game","path":"/unexecuted/scene-game","installState":"ready"}]}));c.social.identity=Some("inert-menu-owner".into());c.social.tab="friends".into();c.social.friends=Some(crate::domain::json::Json::from_value(&serde_json::json!([{"xuid":"1234567890123456","gamertag":"Inert peer","presence":"","online":false}])));c.paint(&ui);}frame();let person=ui.get_social_people().row_data(0).unwrap();
  ctrl.borrow_mut().social.identity=Some("inert-menu-owner".into());
  let rect=ctrl.borrow().registry.rect(person.menu_id).unwrap();
  {use slint::platform::{PointerEventButton,WindowEvent};let position=slint::LogicalPosition::new((rect.left+rect.right)/2.,(rect.top+rect.bottom)/2.);
  for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}]{ui.window().dispatch_event(event);}}
  frame();assert!(ui.get_menu_open(),"Actions: {:?}; social tab: {}; peer: {}; menu rect: {:?}",actions.borrow(),ui.get_social_tab(),person.xuid,rect);assert_eq!(ui.get_social_tab(),"friends");assert_eq!(ui.get_menu_items().row_data(0).unwrap().label,"View profile");
  ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"library-menu-close","","");
  frame();
  ctrl.borrow_mut().focus_moved(&ui,person.focus_id);let generation=ctrl.borrow().paint_generation;let rect=ctrl.borrow().activation_rect(person.focus_id,generation,&ui).unwrap();crate::app::activate_scene_control(&ui,person.focus_id,rect);assert_eq!(ctrl.borrow().social.profile_target,"1234567890123456");assert_eq!(ui.get_social_tab(),"profile");frame();ctrl.borrow_mut().focus_moved(&ui,9420);let generation=ctrl.borrow().paint_generation;let rect=ctrl.borrow().activation_rect(9420,generation,&ui).unwrap();crate::app::activate_scene_control(&ui,9420,rect);assert_eq!(ctrl.borrow().social.selected.as_deref(),Some("1234567890123456"));frame();assert!(ctrl.borrow().registry.rect(9931).is_none(),"Empty draft send cannot become a navigation target");assert!(ctrl.borrow().registry.rect(14200).is_some());ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Back);assert!(ui.get_social_open());assert!(!ui.get_social_in_detail());frame();ctrl.borrow_mut().focus_moved(&ui,9401);let generation=ctrl.borrow().paint_generation;let rect=ctrl.borrow().activation_rect(9401,generation,&ui).unwrap();crate::app::activate_scene_control(&ui,9401,rect);assert!(!ui.get_social_open());
 // Options belongs to the foreground, not a still-mounted game detail behind it.
 ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"open-library-game","scene-game","");assert!(ctrl.borrow().detail.open);frame();ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Social);frame();assert!(ui.get_social_open());ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Options);assert!(!ui.get_menu_open());assert!(!ctrl.borrow().manage_menu_open);ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Back);assert!(!ui.get_social_open());assert!(ctrl.borrow().detail.open);ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Back);assert!(!ctrl.borrow().detail.open);
 // Notification-state.ts semantics: exact update/version ack, incoming IDs only
 // once the selected conversation is actually visible, never merely on click.
 ctrl.borrow_mut().apply_snapshot(&ui,&serde_json::json!({"auth":{"player":"notice-fixture"},"settings":{"firstRunCompleted":true},"games":[{"id":"scene-game","title":"Inert scene game","path":"/unexecuted/scene-game","installState":"ready"}],"gameUpdates":{"scene-game":{"available":true,"latestVersion":"2"}}}));ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"notifications-toggle","","");frame();assert_eq!(ui.get_unread_count(),1);let row=ui.get_notices().row_data(0).unwrap();assert_eq!(row.target,"scene-game");ctrl.borrow_mut().focus_moved(&ui,row.focus_id);let generation=ctrl.borrow().paint_generation;let rect=ctrl.borrow().activation_rect(row.focus_id,generation,&ui).unwrap();crate::app::activate_scene_control(&ui,row.focus_id,rect);assert_eq!(ctrl.borrow().detail.id,"scene-game");assert!(!ui.get_notifications_open());assert_eq!(ui.get_unread_count(),0);ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Back);frame();
 {let mut c=ctrl.borrow_mut();c.notifications.inbox=Some(crate::domain::json::Json::from_value(&serde_json::json!([{"type":"OneToOne","participants":["1234567890123456"],"unread":true,"lastMessage":{"id":"notice-message-1"},"gamertag":"Inert notice peer"}])));c.paint(&ui);}ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"notifications-toggle","","");frame();let row=ui.get_notices().row_data(0).unwrap();assert_eq!(row.kind,"message");ctrl.borrow_mut().focus_moved(&ui,row.focus_id);let generation=ctrl.borrow().paint_generation;let rect=ctrl.borrow().activation_rect(row.focus_id,generation,&ui).unwrap();crate::app::activate_scene_control(&ui,row.focus_id,rect);assert!(ui.get_social_open());assert_eq!(ctrl.borrow().social.selected.as_deref(),Some("1234567890123456"));assert_eq!(ui.get_unread_count(),1,"Opening a notice must NOT acknowledge unseen incoming messages");ctrl.borrow_mut().social.conversation=Some(crate::domain::json::Json::from_value(&serde_json::json!([{"id":"notice-message-1","text":"Inert incoming message"}])));ctrl.borrow_mut().advance_notifications(&ui,&wire,false,true);assert_eq!(ui.get_unread_count(),1);
  while request_frames.try_recv().is_ok(){}
  {let mut c=ctrl.borrow_mut();c.implemented.push("xbox-social-inbox".into());c.notifications.next=None;}
  ctrl.borrow_mut().advance_notifications(&ui,&wire,true,false);assert_eq!(ui.get_unread_count(),1,"Alt-Tab must not acknowledge a visible but unfocused chat");
  let pending=request_frames.try_recv().expect("Unfocused visible windows can still refresh the inbox");
  let pending:serde_json::Value=serde_json::from_slice(&pending[4..]).unwrap();assert_eq!(pending["method"],"xbox-social-inbox");assert_eq!(pending["args"],serde_json::json!([]));
  let pending=pending["id"].as_str().unwrap();wire.complete_request(pending);ctrl.borrow_mut().response(&ui,&wire,pending,false,&serde_json::Value::Null,None);
  ui.set_shutdown_pending(true);ctrl.borrow_mut().advance_notifications(&ui,&wire,true,true);assert_eq!(ui.get_unread_count(),1);ui.set_shutdown_pending(false);
  {let mut c=ctrl.borrow_mut();c.dialog=Some(DialogState{kind:"fixture".into(),target:String::new(),title:"Covering dialog".into(),detail:String::new(),cancel:"Close".into(),confirm:None,danger:None,busy:false});c.paint(&ui);}
  ctrl.borrow_mut().advance_notifications(&ui,&wire,true,true);assert_eq!(ui.get_unread_count(),1,"A covered chat is not visible to the user");
  {let mut c=ctrl.borrow_mut();c.dialog=None;c.paint(&ui);}
  ctrl.borrow_mut().advance_notifications(&ui,&wire,true,true);assert_eq!(ui.get_unread_count(),0);
  ctrl.borrow_mut().advance_notifications(&ui,&wire,true,true);assert_eq!(ctrl.borrow().notifications.reads.iter().filter(|key|key.contains("notice-message-1")).count(),1);ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Back);ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Back);
  // The launch detail has no redundant log buttons; only a reviewed game report can open its folder.
  let (_log_fixture,log_profile,log_data)=crate::core_diagnostics::retained::fixture();
  while request_frames.try_recv().is_ok(){}
  {let mut c=ctrl.borrow_mut();c.implemented.extend(["create-diagnostic-report","reveal-diagnostic-log"].into_iter().map(str::to_string));c.companion_note.clear();c.apply_snapshot(&ui,&log_data);c.intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"open-library-game","scene-game","");}frame();
  for id in [7218,7230,7231,7232]{assert!(ctrl.borrow().registry.rect(id).is_none());}
  assert!(ui.get_dialog_folder_label().is_empty());
  ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"detail-manage","","");frame();
   let (index,item)=ui.get_menu_items().iter().enumerate().find(|(_,row)|row.label=="Review diagnostics").unwrap();
   ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"menu-pick",&item.key,&index.to_string());frame();assert!(ui.get_dialog_folder_label().is_empty());
  let report:serde_json::Value=serde_json::from_slice(&request_frames.try_recv().unwrap()[4..]).unwrap();assert_eq!(report["method"],"create-diagnostic-report");
  let id=report["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&serde_json::json!({"content":"Inert reviewed diagnostics"}),None);frame();
  assert_eq!(ui.get_dialog_folder_label(),"Show log folder");
  ctrl.borrow_mut().focus_moved(&ui,8815);let generation=ctrl.borrow().paint_generation;let rect=ctrl.borrow().activation_rect(8815,generation,&ui).unwrap();crate::app::activate_scene_control(&ui,8815,rect);
  let request:serde_json::Value=serde_json::from_slice(&request_frames.try_recv().unwrap()[4..]).unwrap();assert_eq!(request["method"],"reveal-diagnostic-log");assert_eq!(request["args"],serde_json::json!(["runner-fixture"]));
  ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"dialog-cancel","","");
  let old_folder=crate::core_diagnostics::retained::folder(&log_profile,&log_data,"runner-fixture").unwrap();
  let id=request["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&old_folder,None);
  assert!(!ctrl.borrow().diagnostic_folder_available());assert!(ui.get_dialog_folder_label().is_empty());
  eprintln!("[native-retained-log] no-detail-controls=true preview-owned-folder=true closed-preview-no-os-action=true");

 // Original report textarea: actual native input, owned preview, frozen edits while saving.
 while request_frames.try_recv().is_ok(){}
 {let mut c=ctrl.borrow_mut();c.implemented.extend(["create-diagnostic-report","save-diagnostic-report"].into_iter().map(str::to_string));c.intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"detail-close","","");c.page="settings".into();c.intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"settings-diagnostic-report","","");}
 let raw=request_frames.try_recv().unwrap();let request:serde_json::Value=serde_json::from_slice(&raw[4..]).unwrap();assert_eq!(request["method"],"create-diagnostic-report");let mut reports=crate::core_diagnostics::Reports::default();let mut preview=reports.create(&log_profile,&log_data,&crate::core_diagnostics::Journal::default(),None).unwrap();let long=(0..180).map(|i|format!("{i:03} {}",if i%4==0{"Alpha"}else{"different report text"})).collect::<Vec<_>>().join("\n");preview["content"]=long.into();let id=request["id"].as_str().unwrap().to_owned();wire.complete_request(&id);ctrl.borrow_mut().response(&ui,&wire,&id,true,&preview,None);frame();assert!(ui.get_dialog_report_editor());assert!(ui.get_dialog_confirm_enabled());
 // Compare the editor's actual rendered contents, not just the controller's draft.
 {use slint::platform::WindowEvent;
 let rect=ctrl.borrow().registry.rect(8820).unwrap();
 let pos=slint::LogicalPosition::new(rect.left+40.,rect.top+65.);
 ui.window().dispatch_event(WindowEvent::PointerMoved{position:pos});frame();
 let region=|| { let image=ui.window().take_snapshot().unwrap();
     let stride=image.width() as usize*4;let x=rect.left as usize+12;let y=rect.top as usize+20;
     let bytes=image.as_bytes();(y..y+90).flat_map(|row|bytes[row*stride+x*4..row*stride+(x+240)*4].iter().copied()).collect::<Vec<_>>() };
 let before=region();ui.window().dispatch_event(WindowEvent::PointerScrolled{position:pos,delta_x:0.,delta_y:-420.});frame();
 assert_ne!(before,region(),"Mouse wheel must move actual report text");}
 ctrl.borrow_mut().focus_moved(&ui,8820);let generation=ctrl.borrow().paint_generation;let rect=ctrl.borrow().activation_rect(8820,generation,&ui).expect("Actual report editor field geometry");crate::app::activate_scene_control(&ui,8820,rect);let typed="EDITED_REVIEW_CANARY";ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed{text:typed.into()});ui.window().dispatch_event(slint::platform::WindowEvent::KeyReleased{text:typed.into()});assert!(ctrl.borrow().dialog.as_ref().unwrap().detail.contains(typed),"Actual multiline TextInput must edit owned report draft");assert!(ui.get_dialog_detail().contains(typed));
 let reviewed=ctrl.borrow().dialog.as_ref().unwrap().detail.clone();ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"diagnostic-report-edit","foreign-report","FOREIGN_OVERWRITE");assert_eq!(ctrl.borrow().dialog.as_ref().unwrap().detail,reviewed);
 {let mut c=ctrl.borrow_mut();c.dialog.as_mut().unwrap().busy=true;c.paint(&ui);}frame();ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"diagnostic-report-edit",&id,"FROZEN_OVERWRITE");assert_eq!(ctrl.borrow().dialog.as_ref().unwrap().detail,reviewed);assert!(!ui.get_dialog_confirm_enabled());
 {let mut c=ctrl.borrow_mut();c.dialog.as_mut().unwrap().busy=false;c.paint(&ui);}ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"diagnostic-report-edit",&id,"");assert!(!ui.get_dialog_confirm_enabled());ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"diagnostic-report-edit",&id,&reviewed);assert!(ui.get_dialog_confirm_enabled());ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"dialog-cancel","","");assert!(!ui.get_dialog_open());
 // The settings export can now target the game from its own selector.
 ui.invoke_intent("settings-diagnostic-game".into(),"".into(),"".into());frame();
 assert!(ui.get_picker_open());assert!(ui.get_picker_options().iter().any(|o|o.key==":none" && o.enabled));
 let choice=ui.get_picker_options().iter().find(|o|o.key=="scene-game").unwrap();
 ui.invoke_intent("picker-pick".into(),choice.key,"".into());frame();assert!(!ui.get_picker_open());
 ui.invoke_intent("settings-diagnostic-report".into(),"".into(),"".into());
 let raw=request_frames.try_recv().unwrap();let request:serde_json::Value=serde_json::from_slice(&raw[4..]).unwrap();
 assert_eq!(request["method"],"create-diagnostic-report");assert_eq!(request["args"],serde_json::json!(["scene-game"]));
 let id=request["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,false,&serde_json::Value::Null,None);
 ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"dialog-cancel","","");
 eprintln!("[native-report-editor] actual-owned-create-rpc=true actual-multiline-key-input=true draft-visible=true foreign-edit-denied=true saving-freezes-draft=true empty-save-disabled=true retained-log-and-original-input-regressions-preserved=true no-portal-or-real-account=true");

 // Read-only update details must be accessible without advertising an apply operation.
 while request_frames.try_recv().is_ok(){}
 let update_data=serde_json::json!({"settings":{"firstRunCompleted":true,"market":"US"},"auth":{"stored":true,"username":"inert-update-account"},"games":[{"id":"scene-game","title":"Inert update target","path":"/unexecuted/scene-game","installState":"ready","storeId":"9NJDD0JGPP2Q","installedVersion":"1.0.0.0","lastPlayed":"2026-11-22T10:00:00Z"}],"gameUpdates":{"scene-game":{"available":true,"latestVersion":"2.0.0.0","checkedAt":"2026-11-23T00:00:00Z"}}});
 {let mut c=ctrl.borrow_mut();c.implemented.extend(["check-game-updates","game-update-preview"].into_iter().map(str::to_string));c.apply_snapshot(&ui,&update_data);c.intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"open-library-game","scene-game","");}frame();assert!(!ctrl.borrow().implemented("update-installed-game"));ctrl.borrow_mut().focus_moved(&ui,7213);ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Options);frame();let row=ui.get_menu_items().iter().find(|item|item.label=="View update details").expect("Actual detail menu exposes honest read-only update action");assert!(row.enabled);ctrl.borrow_mut().focus_moved(&ui,row.focus_id);let generation=ctrl.borrow().paint_generation;let rect=ctrl.borrow().activation_rect(row.focus_id,generation,&ui).unwrap();crate::app::activate_scene_control(&ui,row.focus_id,rect);let raw=request_frames.try_recv().expect("Update details emits scoped read RPC");let request:serde_json::Value=serde_json::from_slice(&raw[4..]).unwrap();assert_eq!(request["method"],"game-update-preview");assert_eq!(request["args"],serde_json::json!(["scene-game"]));let id=request["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&serde_json::json!({"gameId":"scene-game","installedVersion":"1.0.0.0","latestVersion":"2.0.0.0","canApply":false,"reason":"Applying game updates is unavailable; original files remain unchanged."}),None);frame();assert_eq!(ctrl.borrow().dialog.as_ref().unwrap().kind,"game-update-info");assert!(!ui.get_dialog_show_confirm());assert!(ui.get_dialog_detail().contains("1.0.0.0 → 2.0.0.0"));assert!(request_frames.try_recv().is_err(),"Read-only view must not submit update payload or manufacture permission");ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"dialog-cancel","","");
 // A malformed overclaim cannot expose an unsupported update action.
 ctrl.borrow_mut().focus_moved(&ui,7213);ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Options);frame();let row=ui.get_menu_items().iter().find(|item|item.label=="View update details").unwrap();ctrl.borrow_mut().focus_moved(&ui,row.focus_id);let generation=ctrl.borrow().paint_generation;let rect=ctrl.borrow().activation_rect(row.focus_id,generation,&ui).unwrap();crate::app::activate_scene_control(&ui,row.focus_id,rect);let raw=request_frames.try_recv().unwrap();let request:serde_json::Value=serde_json::from_slice(&raw[4..]).unwrap();let id=request["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&serde_json::json!({"gameId":"scene-game","installedVersion":"1.0.0.0","latestVersion":"2.0.0.0","canApply":true,"retainsOriginal":true,"token":"must-not-grant-permission"}),None);assert!(!ui.get_dialog_show_confirm());assert_eq!(ctrl.borrow().dialog.as_ref().unwrap().kind,"game-update-unavailable");ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"dialog-cancel","","");
 eprintln!("[native-update-preview] actual-manage-menu=true exact-read-rpc=true readonly-info-visible=true no-apply-advertised=true no-confirm-or-payload=true all-prior-regressions-retained=true");

 // The native updater uses the original confirm -> Downloads -> Resume flow.
 ctrl.borrow_mut().implemented.extend(["update-installed-game","resume-download"].into_iter().map(str::to_owned));
 let activate_update = |id| { let rect = { let mut c=ctrl.borrow_mut();c.focus_moved(&ui,id);c.activation_rect(id,c.paint_generation,&ui).unwrap() };crate::app::activate_scene_control(&ui,id,rect); };
 ctrl.borrow_mut().focus_moved(&ui,7213);ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Options);frame();
 let action=ui.get_menu_items().iter().find(|item|item.label=="Update game").expect("original update menu item");assert!(action.enabled);
 activate_update(action.focus_id);frame();assert!(ui.get_dialog_show_confirm());assert!(ui.get_dialog_detail().contains("in place"));assert!(request_frames.try_recv().is_err());
 activate_update(8830);frame();let raw=request_frames.try_recv().expect("confirmed update emits request");let request:serde_json::Value=serde_json::from_slice(&raw[4..]).unwrap();
 assert_eq!(request["method"],"update-installed-game");assert_eq!(request["args"],serde_json::json!(["scene-game"]));
 let id=request["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&serde_json::json!({"id":"update-fixture","status":"queued"}),None);frame();assert_eq!(ctrl.borrow().page,"downloads");
 let mut resumed=update_data.clone();resumed["downloads"]=serde_json::json!([{"id":"update-fixture","kind":"update","title":"Inert update target","gameId":"scene-game","status":"paused","recovered":true,"canResumeRecovered":true}]);
 ctrl.borrow_mut().apply_snapshot(&ui,&resumed);frame();while request_frames.try_recv().is_ok(){}
 activate_update(5100);frame();let raw=request_frames.try_recv().expect("recovered update emits Resume");let request:serde_json::Value=serde_json::from_slice(&raw[4..]).unwrap();
 assert_eq!(request["method"],"resume-download");assert_eq!(request["args"],serde_json::json!(["update-fixture"]));
 let id=request["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&serde_json::json!({"accepted":true,"recovery":true}),None);ctrl.borrow_mut().apply_snapshot(&ui,&update_data);
 eprintln!("[native-update-parity] actual-menu=true real-confirm=true download-page=true recovered-resume-rpc=true");

 // Feedback: actual featured background owns Details, and Play remains a separate callback.
 {let mut c=ctrl.borrow_mut();c.intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"detail-close","","");c.page="home".into();c.paint(&ui);}frame();assert!(ui.get_home_has_featured());assert_eq!(ui.get_home_featured_card().key,"scene-game");
 actions.borrow_mut().clear();ctrl.borrow_mut().focus_moved(&ui,1021);let g=ctrl.borrow().paint_generation;let rect=ctrl.borrow().activation_rect(1021,g,&ui).expect("Featured background owns live detail geometry");crate::app::activate_scene_control(&ui,1021,rect);assert_eq!(actions.borrow().last().map(String::as_str),Some("home-recent-open"));assert_eq!(ctrl.borrow().detail.id,"scene-game");
 {let mut c=ctrl.borrow_mut();c.intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"detail-close","","");c.page="home".into();c.paint(&ui);}ui.set_spotlight_primary_enabled(true);frame();actions.borrow_mut().clear();ctrl.borrow_mut().focus_moved(&ui,1020);let g=ctrl.borrow().paint_generation;let rect=ctrl.borrow().activation_rect(1020,g,&ui).unwrap();crate::app::activate_scene_control(&ui,1020,rect);assert!(actions.borrow().iter().any(|a|a=="home-primary"));assert!(!actions.borrow().iter().any(|a|a=="home-recent-open"),"Play may not leak through to the background detail action");
 // Stable Social chrome for both ordinary tabs and own-profile view.
 {let mut c=ctrl.borrow_mut();c.dialog=None;c.intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"detail-close","","");c.social_open=true;c.social.tab="friends".into();c.paint(&ui);}ui.set_social_signed_in(true);ui.set_social_profile_is_own(false);frame();let tab=ctrl.borrow().registry.rect(9501).unwrap();let close=ctrl.borrow().registry.rect(9401).unwrap();assert!(ctrl.borrow().registry.rect(9410).is_none(),"Friends no longer has redundant manual refresh");ui.set_social_profile_is_own(true);frame();let own_tab=ctrl.borrow().registry.rect(9501).unwrap();let own_close=ctrl.borrow().registry.rect(9401).unwrap();assert_eq!(tab.top,own_tab.top);assert_eq!(close.top,own_close.top);
 eprintln!("[native-ui-feedback] featured-background-detail=true primary-callback-isolated=true social-tabs-stable=true close-stable=true redundant-refresh-absent=true");
 // Runtime reply must repaint after removing pending; the earlier snapshot was still busy.
 {let mut c=ctrl.borrow_mut();c.dialog=None;c.social_open=false;c.search_open=false;c.intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"detail-close","","");c.page="settings".into();c.implemented.extend(["runtime-families","runtime-family-import"].into_iter().map(str::to_string));c.apply_snapshot(&ui,&serde_json::json!({"settings":{"firstRunCompleted":true,"runtimeRoot":"/owned/runtimes"},"runtime":{"root":"/owned/runtimes","variants":[]},"games":[]}));}while request_frames.try_recv().is_ok(){}
 ctrl.borrow_mut().intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"settings-runtime-scan","","");assert!(ui.get_settings_runtime_scan_busy());let raw=request_frames.try_recv().unwrap();let request:serde_json::Value=serde_json::from_slice(&raw[4..]).unwrap();assert_eq!(request["method"],"runtime-families");let id=request["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&serde_json::json!([]),None);assert!(!ui.get_settings_runtime_scan_busy());
 // Actual catalog-search debounce, stale query rejection and precise suggestion activation.
 {let mut c=ctrl.borrow_mut();c.page="home".into();c.implemented.push("catalog-search".into());c.intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"search-edit","","Call");c.global_suggest_after=Some(std::time::Instant::now());c.advance_global_search(&ui,&wire);}let raw=request_frames.try_recv().unwrap();let first:serde_json::Value=serde_json::from_slice(&raw[4..]).unwrap();assert_eq!(first["method"],"catalog-search");assert_eq!(first["args"],serde_json::json!(["Call"]));
 {let mut c=ctrl.borrow_mut();c.intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"search-edit","","Call Of");c.global_suggest_after=Some(std::time::Instant::now());c.advance_global_search(&ui,&wire);}let raw=request_frames.try_recv().unwrap();let second:serde_json::Value=serde_json::from_slice(&raw[4..]).unwrap();let id=first["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&serde_json::json!({"products":[{"productId":"9NJDD0JGPP2Q","title":"Stale query"}]}),None);assert!(ctrl.borrow().global_suggestions.is_none());let id=second["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&serde_json::json!({"products":[{"productId":"9NJDD0JGPP2Q","title":"Inert matching catalog game","publisher":"Fixture publisher"}]}),None);frame();let result=ui.get_search_results().row_data(0).unwrap();assert_eq!(result.title,"Inert matching catalog game");assert_eq!(result.id,"catalog:9NJDD0JGPP2Q");ctrl.borrow_mut().focus_moved(&ui,result.focus_id);let g=ctrl.borrow().paint_generation;let rect=ctrl.borrow().activation_rect(result.focus_id,g,&ui).unwrap();crate::app::activate_scene_control(&ui,result.focus_id,rect);assert!(ctrl.borrow().detail.open);assert_eq!(ctrl.borrow().detail.product_id,"9NJDD0JGPP2Q");
 // Reaching the end schedules the existing pagination callbacks, not a layout callback.
 {let mut c=ctrl.borrow_mut();c.intent(&ui,&wire,"native-scene-fixture",&crate::domain::connection::Connection::Ready,"detail-close","","");c.page="library".into();c.paint(&ui);}ui.set_library_has_more(true);ui.set_library_busy(false);ui.set_library_searching(false);ui.set_library_error("".into());actions.borrow_mut().clear();frame();clock.set(clock.get()+Duration::from_millis(250));frame();assert!(actions.borrow().iter().any(|action|action=="library-more"));
 {let mut c=ctrl.borrow_mut();c.page="store".into();c.paint(&ui);}ui.set_store_has_more(true);ui.set_store_featured_loading(false);ui.set_store_page_loading(false);ui.set_store_searching(false);ui.set_store_stalled(false);ui.set_store_error("".into());actions.borrow_mut().clear();frame();clock.set(clock.get()+Duration::from_millis(250));frame();assert!(actions.borrow().iter().any(|action|action=="store-more"));
 eprintln!("[native-followup] runtime-reply-repaint=true import-unblocked=true real-search-abi=true old-query-rejected=true suggestion-detail=true library-auto-page=true store-auto-page=true");
// Open the actual Manage action, cancel once, then check the exact wire and rendered list.
 while request_frames.try_recv().is_ok() {}
 let saved=serde_json::json!({"settings":{"firstRunCompleted":true},"games":[{"id":"library-remove-fixture","title":"Inert library entry","path":"/fixture/game","installState":"ready"}]});
 {let mut c=ctrl.borrow_mut();c.implemented.extend(["remove-game",crate::core::GAME_REMOVAL_PREVIEW,crate::core::GAME_DELETE_FILES].map(str::to_owned));c.apply_snapshot(&ui,&saved);c.intent(&ui,&wire,"fixture",&crate::domain::connection::Connection::Ready,"open-library-game","library-remove-fixture","");}frame();
 let activate=|id|{let rect={let mut c=ctrl.borrow_mut();c.focus_moved(&ui,id);c.activation_rect(id,c.paint_generation,&ui).unwrap()};crate::app::activate_scene_control(&ui,id,rect);};
 for button in [8800,8840,8830]{
   ctrl.borrow_mut().focus_moved(&ui,7213);ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Options);frame();
   let row=ui.get_menu_items().iter().find(|item|item.label=="Remove game…").expect("Visible removal action");assert!(row.enabled);
   activate(row.focus_id);frame();assert!(ui.get_dialog_detail().contains("Checking the installation folder"));assert!(!ui.get_dialog_show_confirm());assert!(!ui.get_dialog_show_danger());
    let req:serde_json::Value=serde_json::from_slice(&request_frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(req["method"],crate::core::GAME_REMOVAL_PREVIEW);assert_eq!(req["args"],serde_json::json!(["library-remove-fixture"]));
    assert!(request_frames.try_recv().is_err(),"Opening only emits the read-only preview");
    if button==8800 {activate(button);frame();}
    let id=req["id"].as_str().unwrap();wire.complete_request(id);
    ctrl.borrow_mut().response(&ui,&wire,id,true,&serde_json::json!({"id":"library-remove-fixture","path":"/fixture/game","kind":"managed-inventory","files":45,"logicalBytes":1073741824,"separateAddOns":0,"packageEvidence":"matches","deleteReview":"1:2:3:4"}),None);frame();
    if button==8800 {assert!(!ui.get_dialog_open(),"Late preview cannot reopen a cancelled dialog");}
    else {assert!(ui.get_dialog_detail().contains("1.00 GiB"));assert!(ui.get_dialog_detail().contains("Files: 45"));assert!(request_frames.try_recv().is_err());activate(button);frame();
        if button==8840 {
            assert!(ui.get_dialog_title().contains("Permanently delete this game?"));assert!(request_frames.try_recv().is_err());
            activate(8830);frame();
            let req:serde_json::Value=serde_json::from_slice(&request_frames.try_recv().unwrap()[4..]).unwrap();
            assert_eq!(req["method"],crate::core::GAME_DELETE_FILES);assert_eq!(req["args"],serde_json::json!(["library-remove-fixture","1:2:3:4"]));
            let id=req["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,false,&serde_json::Value::Null,Some(&serde_json::json!({"message":"Fixture refusal"})));frame();
            assert!(ui.get_dialog_detail().contains("Fixture refusal"));activate(8800);frame();
        }
    }
 }
 let req:serde_json::Value=serde_json::from_slice(&request_frames.try_recv().expect("explicit confirmation emits library removal only")[4..]).unwrap();
 assert_eq!(req["method"],"remove-game");assert_eq!(req["args"],serde_json::json!(["library-remove-fixture","library"]));
 let id=req["id"].as_str().unwrap();wire.complete_request(id);
 {let mut c=ctrl.borrow_mut();c.apply_snapshot(&ui,&serde_json::json!({"settings":{"firstRunCompleted":true},"games":[]}));c.response(&ui,&wire,id,true,&serde_json::json!({"id":"library-remove-fixture","keptFiles":true}),None);}
  assert!(!ui.get_dialog_open());assert!(!ctrl.borrow().detail.open);assert!(!ui.get_library_rows().iter().any(|r| r.cards.iter().any(|row|row.key=="library-remove-fixture")));
  eprintln!("[library-removal] actual-manage=true cancel-no-write=true confirmed-library-only=true snapshot-clears-detail=true");
  let queue=serde_json::json!({"settings":{"firstRunCompleted":true},"downloads":[{"id":"finished-fixture","title":"Completed fixture","status":"completed","downloadedBytes":500}],"games":[]});
  {let mut c=ctrl.borrow_mut();c.page="downloads".into();c.apply_snapshot(&ui,&queue);}frame();
  assert_eq!(ui.get_queue_detail(),"Manage installations");let row=ui.get_queue_rows().row_data(0).unwrap();assert_eq!(row.percent,"100%");assert_eq!(row.progress,100.0);
  eprintln!("[native-scene] notice-update-exact-target=true notice-message-exact-peer=true click-not-ack=true hidden-not-viewed=true visible-exact-id-ack=true no-background-options=true social-own-tab=true social-new-chat-back=true social-exact-peer=true empty-draft-send-disabled=true social-close=true search-exact-game=true search-foreground-trap=true notification-close=true notification-provider-unavailable-honest=true options-exact-game=true unrelated-focus-no-menu=true own-select-callback=true picker-open=true no-reentrant-borrow=true stale-generation-rejected=true hidden-pages-removed=true back-restores-owner=true modal-trap=true disabled-target-removed=true own-cancel-callback=true");ui.hide().unwrap();
}

#[test]
fn compiled_detail_cloud_badge_routes_read_only_controls_and_exact_ack(){
  let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
  let clock=Rc::new(Cell::new(Duration::ZERO));
  slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
  let ui=crate::generated::App::new().unwrap();ui.set_booting(false);ui.set_pad(true);
  window.set_size(PhysicalSize::new(1280,900));ui.show().unwrap();
  let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
  let (wire,request_frames)=crate::wire::Wire::capturing_for_tests();
  let rects=Rc::new(RefCell::new(Vec::new()));let out=rects.clone();
  ui.global::<crate::generated::Focus>().on_publish(move|generation,id,layer,x,y,width,height,enabled|{out.borrow_mut().push(FocusRectDto{generation,id,layer,x,y,width,height,enabled});});
  let c=ctrl.clone();let weak=ui.as_weak();let w=wire.clone();
  ui.on_intent(move|action,target,value|{if crate::scene_input::intent_allowed(){if let Some(ui)=weak.upgrade(){c.borrow_mut().intent(&ui,&w,"cloud-detail-fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}}});
  let c=ctrl.clone();let weak=ui.as_weak();ui.global::<crate::generated::Focus>().on_request(move|id,_|{if crate::scene_input::focus_requested(id){if let Some(ui)=weak.upgrade(){c.borrow_mut().focus_moved(&ui,id);}}});
  let mut pixels=vec![Rgb8Pixel::default();1280*900];
  let mut frame=||{for _ in 0..4{clock.set(clock.get()+Duration::from_millis(20));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut pixels,1280);});}let mut c=ctrl.borrow_mut();for rect in rects.borrow_mut().drain(..){c.publish_geometry(rect);}c.flush_geometry();};
  let activate=|id|{let rect={let mut c=ctrl.borrow_mut();c.focus_moved(&ui,id);c.activation_rect(id,c.paint_generation,&ui).unwrap_or_else(||panic!("Control {id} must be painted and active"))};crate::app::activate_scene_control(&ui,id,rect);};
   let mut cloud=serde_json::json!({"settings":{"firstRunCompleted":true},"auth":{"stored":true,"username":"store-fixture"},"gameOperation":{"kind":"launch","gameId":"save-fixture","id":"fixture-cloud","status":"complete","cloudSaveWarning":"Save warning fixture","cloudSaveWarningKind":"unavailable","cloudSaveReason":"provider-start","cloudSaveErrorCode":"0x80072EE2"},"games":[{"id":"save-fixture","title":"Save fixture","installState":"ready","path":"/fixture/save"}]});
  {let mut c=ctrl.borrow_mut();c.page="library".into();c.implemented.push(crate::domain::wire::ACKNOWLEDGE_CLOUD_WARNING.into());c.apply_snapshot(&ui,&cloud);}frame();
  assert_eq!(ui.get_unread_count(),0);
  {let mut c=ctrl.borrow_mut();c.intent(&ui,&wire,"fixture",&crate::domain::connection::Connection::Ready,"open-library-game","save-fixture","");}frame();
  while request_frames.try_recv().is_ok() {}
   assert_eq!(ui.get_detail_cloud_label(),"Cloud save failed");assert!(!ui.get_detail_cloud_expanded());
   activate(7215);frame();assert!(ui.get_detail_cloud_expanded());assert_eq!(ui.get_detail_cloud_heading(),"Cloud synchronization did not start");
   assert!(ui.get_detail_cloud_detail().contains("when the game closed"));
   assert!(ui.get_detail_cloud_detail().contains("Error code: 0x80072EE2"));
   assert!(request_frames.try_recv().is_err(),"Disclosure is read-only");
   cloud["gameOperation"]["cloudSaveWarningKind"]="conflict-with-resolver".into();
   cloud["gameOperation"]["cloudSaveReason"]="conflict".into();
   cloud["gameOperation"]["cloudSaveErrorCode"]="malformed 0x80070005".into();
   ctrl.borrow_mut().apply_snapshot(&ui,&cloud);frame();
   assert_eq!(ui.get_detail_cloud_heading(),"Local and cloud saves differ");
   assert!(!ui.get_detail_cloud_detail().contains("Error code:"));
  activate(7216);frame();assert_eq!(ui.get_dialog_title(),"Where to compare saves");assert!(!ui.get_dialog_show_confirm());
  assert!(request_frames.try_recv().is_err(),"Comparison guidance must not launch or write");
  activate(8800);frame();
   activate(7217);frame();assert!(!ui.get_dialog_open());assert_eq!(ui.get_unread_count(),0);
  let req:serde_json::Value=serde_json::from_slice(&request_frames.try_recv().expect("Optional inline acknowledgement must reach Core")[4..]).unwrap();
 assert_eq!(req["method"],crate::domain::wire::ACKNOWLEDGE_CLOUD_WARNING);
 assert_eq!(req["args"],serde_json::json!(["fixture-cloud","Save warning fixture"]));
 let id=req["id"].as_str().unwrap();wire.complete_request(id);
  {let mut c=ctrl.borrow_mut();let mut reviewed=cloud.clone();reviewed["cloudSaveWarningAcknowledged"]=true.into();c.apply_snapshot(&ui,&reviewed);c.response(&ui,&wire,id,true,&serde_json::json!({"acknowledged":true}),None);}
   frame();assert!(!ui.get_dialog_open());assert_eq!(ui.get_unread_count(),0);assert!(!ui.get_detail_cloud_label().is_empty());

   // The separate next-Play guard is still actionable after switching accounts
   // or removing the old game, without displaying the previous warning text.
   cloud["auth"]["username"]="other-store".into();
   cloud["games"]=serde_json::json!([{"id":"other-game","title":"Other game","installState":"ready","path":"/fixture/other"}]);
   let launch={let mut c=ctrl.borrow_mut();c.implemented.push("launch-game".into());c.apply_snapshot(&ui,&cloud);
       c.send(&ui,&wire,"launch-game",vec![serde_json::json!("other-game")],"launch:other-game").unwrap()};
   let sent:serde_json::Value=serde_json::from_slice(&request_frames.try_recv().unwrap()[4..]).unwrap();
   assert_eq!(sent["id"],launch);wire.complete_request(&launch);
   ctrl.borrow_mut().response(&ui,&wire,&launch,false,&serde_json::Value::Null,Some(&serde_json::json!({"message":crate::core_cloud_diagnostics::REVIEW_BEFORE_PLAY})));frame();
   assert_eq!(ui.get_dialog_title(),"Previous cloud save warning");assert!(!ui.get_dialog_detail().contains("Save warning fixture"));
   assert!(request_frames.try_recv().is_err());activate(8830);frame();
   let ack:serde_json::Value=serde_json::from_slice(&request_frames.try_recv().unwrap()[4..]).unwrap();
   assert_eq!(ack["method"],crate::domain::wire::ACKNOWLEDGE_CLOUD_WARNING);
   assert_eq!(ack["args"],serde_json::json!(["fixture-cloud","Save warning fixture"]));
   assert!(request_frames.try_recv().is_err(),"Acknowledging must not retry Play or mutate saves");
   ui.hide().unwrap();
}

#[test]
#[ignore = "requires a Wayland environment to enable overlay settings; uses no live account or portal"]
fn compiled_overlay_settings_match_reference_and_route_real_controls() {
    use slint::platform::WindowEvent;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform {window:window.clone(), clock:clock.clone()})).unwrap();
    let ui = crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1440,1000));
    ui.show().unwrap();
    let mut controller = Controller::new(crate::i18n::Lang::new("en"));
    controller.page = "settings".into();
    controller.implemented.extend(["xbox-social-friends".into(),"create-diagnostic-report".into()]);
    controller.apply_snapshot(&ui, &serde_json::json!({"settings":{"firstRunCompleted":true},"games":[{"id":"fixture","title":"Desktop test game","path":"/inert"}]}));
    ui.set_booting(false);
    controller.guide_shortcut.status = crate::platform::guide_shortcut::Status::Active("Alt+G".into());
    controller.paint(&ui);
    assert_eq!(ui.get_settings_guide_shortcut_binding(), "Alt+G");
    assert_eq!(ui.get_settings_guide_side_value(), "Left (default)");
    let controller = Rc::new(RefCell::new(controller));
    let (wire, _) = crate::wire::Wire::capturing_for_tests();
    let c = controller.clone();
    let actions=Rc::new(RefCell::new(Vec::new()));let reported_actions=actions.clone();
    let weak = ui.as_weak();
    ui.on_intent(move |action,target,value| {
        reported_actions.borrow_mut().push(action.to_string());
        if let Some(ui) = weak.upgrade() { c.borrow_mut().intent(&ui, &wire, "fixture", &crate::domain::connection::Connection::Ready, &action, &target, &value); }
    });
    let positions = Rc::new(RefCell::new(std::collections::BTreeMap::new()));
    let reported = positions.clone();
    ui.global::<crate::generated::Focus>().on_publish(move |_,id,_,x,y,w,h,enabled| {
        if enabled { reported.borrow_mut().insert(id, (x,y,w,h)); }
    });
    let mut pixels = vec![Rgb8Pixel::default();1440*1000];
    let mut draw = || {
        for _ in 0..5 {
            clock.set(clock.get()+Duration::from_millis(40));
            slint::platform::update_timers_and_animations();
            window.draw_if_needed(|renderer| { renderer.render(&mut pixels, 1440); });
        }
    };
    draw();
    if let Some(path) = std::env::var_os("NEXUS_OVERLAY_SETTINGS_CAPTURE") {
        let buffer = ui.window().take_snapshot().unwrap();
        image::RgbaImage::from_raw(buffer.width(), buffer.height(), buffer.as_bytes().to_vec()).unwrap().save(path).unwrap();
    }
    let record = positions.borrow()[&6188];
    let side = positions.borrow()[&6185];
    assert_eq!(record.3, 40.);
    assert!((record.2-side.2).abs()<3. && record.0<side.0 && (record.1-side.1).abs()<3., "Shortcut and side must be equal-width fields in the same row: {record:?} {side:?}");
    let click = |(x,y,w,h): (f32,f32,f32,f32)| {
        let position = slint::LogicalPosition::new(x+w/2.,y+h/2.);
        use slint::platform::PointerEventButton::Left;
        ui.window().dispatch_event(WindowEvent::PointerMoved {position});
        ui.window().dispatch_event(WindowEvent::PointerPressed {position,button:Left});
        ui.window().dispatch_event(WindowEvent::PointerReleased {position,button:Left});
    };
    click(record);
    assert!(controller.borrow().guide_shortcut.recording);
    controller.borrow_mut().finish_guide_recording(&ui, Some("Alt+H".into()));
    assert_eq!(ui.get_settings_guide_shortcut_binding(), "Alt+H");
    assert!(ui.get_settings_guide_shortcut_enabled());
    draw();
    let key = |key:slint::platform::Key| {
        ui.window().dispatch_event(WindowEvent::KeyPressed {text:key.into()});
        ui.window().dispatch_event(WindowEvent::KeyReleased {text:key.into()});
    };
    click(side);draw();assert!(!ui.get_picker_open(), "Mouse must open the anchored combo, not the handheld modal");
    key(slint::platform::Key::DownArrow);key(slint::platform::Key::Return);draw();
    assert_eq!(controller.borrow().guide_shortcut.side, crate::native_overlay::Side::Right);
    let location=slint::LogicalPosition::new(920.,740.);
    ui.window().dispatch_event(WindowEvent::PointerMoved{position:location});
    ui.window().dispatch_event(WindowEvent::PointerScrolled{position:location,delta_x:0.,delta_y:-3200.});draw();
     let diag=positions.borrow()[&6193];
    click(diag);draw();assert!(!ui.get_picker_open());
    key(slint::platform::Key::DownArrow);key(slint::platform::Key::Return);draw();
    assert_eq!(ui.get_settings_diagnostic_game(),"Desktop test game");
    assert!(actions.borrow().iter().any(|action|action=="settings-diagnostic-select"));
    eprintln!("[desktop-select] shelf=anchored diagnostics=anchored selections=applied");
}

#[test]
fn compiled_runtime_recipient_picker_stages_then_confirms_or_cancels() {
    use serde_json::{json,Value};
    use slint::{Model,platform::{Key,PointerEventButton,WindowEvent}};
    const FIRST:&str="12345678-1234-1234-1234-123456789abc";
    const SECOND:&str="12345678-1234-1234-1234-123456789abd";
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1280,950));ui.show().unwrap();
    let (wire,requests)=crate::wire::Wire::capturing_for_tests();
    let controller=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    controller.borrow_mut().implemented=["game-invite-choose","game-invite-cancel","xbox-social-friends"].into_iter().map(str::to_owned).collect();
    let mut view=json!({"settings":{"firstRunCompleted":true,"interfaceLanguage":"en"},"auth":{"stored":true,"username":"fixture-store","player":"fixture-player"},"games":[{"id":"sample","title":"Fixture game"}],"gameOperation":{"id":"fixture-operation","kind":"launch","status":"running","offline":false,"gameId":"sample","invitePickerRequests":[{"id":FIRST,"phase":"choosing"},{"id":SECOND,"phase":"choosing"}]}});
    let c=controller.clone();let w=wire.clone();let weak=ui.as_weak();
    ui.on_intent(move|action,target,value|if crate::scene_input::intent_allowed(){if let Some(ui)=weak.upgrade(){c.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}});
    let c=controller.clone();let weak=ui.as_weak();
    ui.global::<crate::generated::Focus>().on_request(move|id,_|if crate::scene_input::focus_requested(id){if let Some(ui)=weak.upgrade(){c.borrow_mut().focus_moved(&ui,id);}});
    let geometry=Rc::new(RefCell::new(Vec::new()));let sink=geometry.clone();
    ui.global::<crate::generated::Focus>().on_publish(move |generation,id,layer,x,y,width,height,enabled|sink.borrow_mut().push(FocusRectDto{generation,id,layer,x,y,width,height,enabled}));
    let mut pixels=vec![Rgb8Pixel::default();1280*950];
    let mut frame=||{for _ in 0..8{clock.set(clock.get()+Duration::from_millis(40));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut pixels,1280);});}let mut c=controller.borrow_mut();for rect in geometry.borrow_mut().drain(..){c.publish_geometry(rect);}c.flush_geometry();};
    let reply=|request:&Value,ok,result:&Value|{let id=request["id"].as_str().unwrap();wire.complete_request(id);controller.borrow_mut().response(&ui,&wire,id,ok,result,None);};
    let read=||->Value{let bytes=requests.try_recv().expect("expected real UI request");serde_json::from_slice(&bytes[4..]).unwrap()};
    let click=|x,y|{let position=slint::LogicalPosition::new(x,y);ui.window().dispatch_event(WindowEvent::PointerMoved{position});ui.window().dispatch_event(WindowEvent::PointerPressed{position,button:PointerEventButton::Left});ui.window().dispatch_event(WindowEvent::PointerReleased{position,button:PointerEventButton::Left});};
    let key=|key:Key|{ui.window().dispatch_event(WindowEvent::KeyPressed{text:key.into()});ui.window().dispatch_event(WindowEvent::KeyReleased{text:key.into()});};
    controller.borrow_mut().apply_snapshot(&ui,&view);
    assert!(controller.borrow_mut().advance_runtime_invite_picker(&ui,&wire));
    assert!(!controller.borrow_mut().advance_runtime_invite_picker(&ui,&wire));
    assert!(ui.get_social_open());assert_eq!(ui.get_social_tab(),"friends");
    let friends=json!([{"xuid":"42","gamertag":"Ada"},{"xuid":"43","gamertag":"Ben"}]);
    for _ in 0..2 {let req=read();assert_eq!(req["method"],"xbox-social-friends");reply(&req,true,&friends);}
    frame();
    assert_eq!(ui.get_social_runtime_outgoing().row_count(),2);
    assert!(!ui.get_social_runtime_outgoing().row_data(0).unwrap().can_send);
    let first=ui.get_social_runtime_outgoing().row_data(0).unwrap();
    let cancel=controller.borrow().registry.rect(first.cancel_id).unwrap();
    click(cancel.left-40.,cancel.top-25.);frame();
    assert!(!ui.get_picker_open(),"desktop gets the anchored ComboBox, not the controller modal");
    key(Key::DownArrow);key(Key::Return);frame();
    let first=ui.get_social_runtime_outgoing().row_data(0).unwrap();
    assert_eq!(first.recipient,"Ada");assert!(first.can_send);
    assert!(requests.try_recv().is_err(),"selecting alone must never send");
    let invite=controller.borrow().registry.rect(first.send_id).unwrap();
    click((invite.left+invite.right)/2.,(invite.top+invite.bottom)/2.);
    let req=read();assert_eq!(req["method"],"game-invite-choose");assert_eq!(req["args"],json!(["fixture-operation","fixture-player",FIRST,"42"]));
    ui.invoke_intent("runtime-picker-invite".into(),FIRST.into(),"".into());assert!(requests.try_recv().is_err());
    reply(&req,true,&json!({"phase":"sending"}));
    assert!(!ui.get_social_runtime_outgoing().row_data(0).unwrap().choosing);
    assert!(ui.get_social_runtime_outgoing().row_data(0).unwrap().phase.contains("Waiting"));
    controller.borrow_mut().pad_mode=true;ui.set_pad(true);controller.borrow_mut().paint(&ui);frame();
    let second=ui.get_social_runtime_outgoing().row_data(1).unwrap();
    let pad=|id|{controller.borrow_mut().focus_moved(&ui,id);let effect=controller.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Accept);let Some(UiInput::Activate(focus,generation))=effect else{panic!("Missing pad target {id}")};let rect=controller.borrow().activation_rect(focus,generation,&ui).unwrap();crate::app::activate_scene_control(&ui,focus,rect);};
    pad(second.select_id);assert!(ui.get_picker_open());
    ui.set_picker_focus_id(4101);controller.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Accept);frame();
    assert_eq!(ui.get_social_runtime_outgoing().row_data(1).unwrap().recipient,"Ben");
    assert!(requests.try_recv().is_err());
    pad(second.cancel_id);let cancel=read();assert_eq!(cancel["method"],"game-invite-cancel");assert_eq!(cancel["args"],json!(["fixture-operation","fixture-player",SECOND]));
    view["gameOperation"]["status"]="complete".into();controller.borrow_mut().apply_snapshot(&ui,&view);
    reply(&cancel,false,&Value::Null);frame();
    assert_eq!(ui.get_social_runtime_outgoing().row_count(),0);assert!(ui.get_social_runtime_error().is_empty());
    view["gameOperation"]["status"]="running".into();controller.borrow_mut().apply_snapshot(&ui,&view);
    assert!(controller.borrow_mut().advance_runtime_invite_picker(&ui,&wire));
    for _ in 0..2 {let req=read();assert_eq!(req["method"],"xbox-social-friends");reply(&req,true,&friends);}
    frame();let row=ui.get_social_runtime_outgoing().row_data(0).unwrap();pad(row.select_id);assert!(ui.get_picker_open());
    view["auth"]["username"]="replacement-store".into();controller.borrow_mut().apply_snapshot(&ui,&view);frame();
    assert!(!ui.get_picker_open(),"An owner change closes the modal even if the request ID is reused");
    assert_eq!(ui.get_social_runtime_recipients().row_count(),1,"Old account labels do not survive owner replacement");
    eprintln!("[runtime-picker] anchored-desktop=true pad-picker=true no-send-on-selection=true explicit-choose-and-cancel=true stale-reply-ignored=true owner-change-closes-modal=true");
}

#[test]
fn compiled_party_overview_reads_on_click_and_discards_old_account_replies() {
    use serde_json::{json, Value};
    use slint::{Model, platform::{PointerEventButton, WindowEvent}};
    use crate::core_social::{PARTY_ACTIVE, PARTY_INVITES};
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform { window:window.clone(), clock:clock.clone() })).unwrap();
    let ui = crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1280,800)); ui.show().unwrap();
    let (wire, requests) = crate::wire::Wire::capturing_for_tests();
    let ctrl = Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    ctrl.borrow_mut().implemented = vec![PARTY_ACTIVE.into(), PARTY_INVITES.into()];
    let snapshot = |store| json!({"settings":{"firstRunCompleted":true,"interfaceLanguage":"en"},
        "auth":{"stored":true,"username":store,"player":"same-player"}});
    ctrl.borrow_mut().apply_snapshot(&ui, &snapshot("store-one"));
    let published = Rc::new(RefCell::new(Vec::new()));
    let out = published.clone();
    ui.global::<crate::generated::Focus>().on_publish(move |generation,id,layer,x,y,width,height,enabled|
        out.borrow_mut().push(FocusRectDto{generation,id,layer,x,y,width,height,enabled}));
    let c = ctrl.clone(); let weak = ui.as_weak();
    ui.global::<crate::generated::Focus>().on_request(move |id,_| {
        if crate::scene_input::focus_requested(id) {
            if let Some(ui) = weak.upgrade() { c.borrow_mut().focus_moved(&ui,id); }
        }
    });
    let c = ctrl.clone(); let w = wire.clone(); let weak = ui.as_weak();
    ui.on_intent(move |action,target,value| if crate::scene_input::intent_allowed() {
        if let Some(ui) = weak.upgrade() { c.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value); }
    });
    let mut pixels = vec![Rgb8Pixel::default();1280*800];
    let mut frame = || {
        for _ in 0..8 { clock.set(clock.get()+Duration::from_millis(35)); slint::platform::update_timers_and_animations(); window.draw_if_needed(|r| {r.render(&mut pixels,1280);}); }
        let mut c = ctrl.borrow_mut(); for row in published.borrow_mut().drain(..) {c.publish_geometry(row);} c.flush_geometry();
    };
    let click = |id| {
        let rect = ctrl.borrow().registry.rect(id).unwrap_or_else(|| panic!("Missing Party control {id}"));
        let position=slint::LogicalPosition::new((rect.left+rect.right)/2.,(rect.top+rect.bottom)/2.);
        for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}] {
            ui.window().dispatch_event(event);
        }
    };
    let read = |method: &str| -> Value {
        let bytes = requests.try_recv().expect("Party control did not emit IPC");
        let request:Value = serde_json::from_slice(&bytes[4..]).unwrap();
        assert_eq!(request["method"], method); assert_eq!(request["args"], json!([]));
        request
    };
    let reply = |request: &Value, ok, result: Value| {
        let id=request["id"].as_str().unwrap(); wire.complete_request(id);
        ctrl.borrow_mut().response(&ui,&wire,id,ok,&result,None);
    };
    let offer = json!([{"gamertag":"Fixture inviter","expiresAt":chrono::Utc::now().timestamp_millis()+60_000}]);
    ui.invoke_intent("social-toggle".into(),"".into(),"".into()); frame();
    assert!(requests.try_recv().is_err(), "Party must not read while another tab is open");
    click(9500); frame(); assert_eq!(ui.get_social_tab(), "party");
    let active=read(PARTY_ACTIVE); let invites=read(PARTY_INVITES);
    assert!(requests.try_recv().is_err()); assert!(!ui.get_social_party_refresh_ready());
    reply(&active,true,json!({"count":1})); reply(&invites,true,offer.clone()); frame();
    assert!(ui.get_social_party_active_summary().contains("already in a party"));
    assert_eq!(ui.get_social_party_invitations().row_data(0).unwrap(),"Fixture inviter");
    assert!(ui.get_social_party_voice_note().contains("not available yet"));
    for id in [9300,9301,9302] {assert!(ctrl.borrow().registry.rect(id).is_none());}
    ctrl.borrow_mut().focus_moved(&ui,9454);
    let Some(UiInput::Activate(id,generation)) = ctrl.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Accept)
        else {panic!("Party Refresh must be an owned controller target")};
    let rect = ctrl.borrow().activation_rect(id,generation,&ui).unwrap();
    crate::app::activate_scene_control(&ui,id,rect);
    let active=read(PARTY_ACTIVE); let invites=read(PARTY_INVITES);
    ctrl.borrow_mut().apply_snapshot(&ui, &snapshot("store-two"));
    reply(&active,true,json!({"count":1})); reply(&invites,true,offer);
    assert_eq!(ui.get_social_party_invitations().row_count(),0);
    assert!(!ui.get_social_party_active_summary().contains("already in a party"));
    ctrl.borrow_mut().advance_social_search(&ui,&wire);
    reply(&read(PARTY_ACTIVE),true,json!({"count":0})); reply(&read(PARTY_INVITES),false,Value::Null);
    assert!(ui.get_social_party_active_summary().contains("No active"));
    assert!(ui.get_social_party_invite_summary().contains("Could not load"));
    ui.hide().unwrap();
    ui.invoke_intent("party-refresh".into(),"".into(),"".into());
    assert!(requests.try_recv().is_err(), "A hidden window cannot poll Party");
}

#[test]
fn cloud_capability_compiled_home_and_detail_distinguish_components_from_offline_sync() {
    use serde_json::{json,Value};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1280,800));ui.show().unwrap();
    let (wire,requests)=crate::wire::Wire::capturing_for_tests();let mut ctrl=Controller::new(crate::i18n::Lang::new("en"));
    ctrl.implemented.extend(["launch-game","game-runtime-readiness","game-launch-options"].map(str::to_owned));
    let mut state=json!({"settings":{"firstRunCompleted":true},"portablePlay":true,"connectivity":{"state":"online"},"games":[{
        "id":"cloud-fixture","title":"Inert fixture","path":"/fixture/game","installState":"ready","lastPlayed":"2026-11-22T10:00:00Z","installedVersion":"1.0.0.0"}]});
    ctrl.apply_snapshot(&ui,&state);ctrl.initial(&ui,&wire);assert!(!ui.get_cloud_saves());
    let answer=|ctrl:&mut Controller,method:&str,result:&Value|{
        let req:Value=serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap();assert_eq!(req["method"],method);assert_eq!(req["args"],json!(["cloud-fixture"]));
        let id=req["id"].as_str().unwrap();wire.complete_request(id);ctrl.response(&ui,&wire,id,true,result,None);
    };
    let options=json!({"vcStatus":"ready","cloudSaves":false,"cloudSync":"components-verified"});
    answer(&mut ctrl,"game-runtime-readiness",&json!(true));answer(&mut ctrl,"game-launch-options",&options);
    assert!(!ui.get_cloud_saves());assert!(ui.get_cloud_label().is_empty());
    ctrl.open_game_detail(&ui,&wire,"cloud-fixture");
    answer(&mut ctrl,"game-runtime-readiness",&json!(true));answer(&mut ctrl,"game-launch-options",&options);
     assert!(ui.get_detail_cloud_label().is_empty());assert!(ui.get_detail_play_enabled());
    state["connectivity"]["state"]="offline".into();ctrl.apply_snapshot(&ui,&state);
     assert!(ui.get_detail_cloud_label().is_empty());
    state["games"][0]["installedVersion"]="2.0.0.0".into();ctrl.apply_snapshot(&ui,&state);
     assert!(ui.get_detail_cloud_label().is_empty(),"The old runtime result must not survive an installation change");
    ctrl.intent(&ui,&wire,"fixture",&crate::domain::connection::Connection::Ready,"detail-close","","");
    assert!(!ui.get_cloud_saves(),"Home clears the online badge when visible again");
}

#[test]
fn quiet_launcher_uncertain_eac_does_not_add_a_banner_or_block_play() {
    use serde_json::{json,Value};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1280,800));ui.show().unwrap();
    let (wire,requests)=crate::wire::Wire::capturing_for_tests();
    let mut ctrl=Controller::new(crate::i18n::Lang::new("en"));
    ctrl.implemented.extend(["launch-game","game-runtime-readiness","game-launch-options"].map(str::to_owned));
    let mut state=json!({"settings":{"firstRunCompleted":true},"portablePlay":true,"games":[{"id":"compatibility-fixture","title":"Inert game","path":"/fixture/game","installState":"ready","installedVersion":"1.0.0.0"}]});
    ctrl.apply_snapshot(&ui,&state);ctrl.open_game_detail(&ui,&wire,"compatibility-fixture");
    let answer=|ctrl:&mut Controller,method:&str,result:&Value|{
        let req:Value=serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap();
        assert_eq!(req["method"],method);assert_eq!(req["args"],json!(["compatibility-fixture"]));
        let id=req["id"].as_str().unwrap();wire.complete_request(id);ctrl.response(&ui,&wire,id,true,result,None);
    };
    answer(&mut ctrl,"game-runtime-readiness",&json!(true));
    answer(&mut ctrl,"game-launch-options",&json!({"vcStatus":"ready","vcBlocksPlay":false,"compatibility":{"antiCheat":"easy-anti-cheat","target":"non-standard-header"}}));
    assert!(ui.get_detail_compatibility_note().is_empty());
    assert!(ui.get_detail_problem().is_empty());assert!(ui.get_detail_play_enabled());
    state["games"][0]["installedVersion"]="2.0.0.0".into();ctrl.apply_snapshot(&ui,&state);
    assert!(ui.get_detail_compatibility_note().is_empty(),"An old installation observation must not follow a version change");
}

#[test]
fn quiet_launcher_library_recovers_one_expired_cursor_and_stops_on_failure() {
    use crate::domain::json::Fields;
    use serde_json::{json,Value};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    let (wire,requests)=crate::wire::Wire::capturing_for_tests();
    let mut ctrl=Controller::new(crate::i18n::Lang::new("en"));ctrl.page="library".into();
    ctrl.implemented.push("account-library".into());
    ctrl.apply_snapshot(&ui,&json!({"settings":{"firstRunCompleted":true,"market":"CZ"},"auth":{"stored":true,"username":"inert"},"credentialStore":{"provider":"portable"}}));
    ctrl.library.kind="gamepass".into();ctrl.library.sort=Some("recent-gamepass".into());ctrl.library.query="fixture".into();
    let take=|args:Value| {
        let msg:Value=serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap();
        assert_eq!(msg["method"],"account-library");assert_eq!(msg["args"],args);
        msg["id"].as_str().unwrap().to_owned()
    };
    let reply=|ctrl:&mut Controller,id:&str,result:Value,error:Option<Value>| {
        wire.complete_request(id);ctrl.response(&ui,&wire,id,error.is_none(),&result,error.as_ref());
    };
    let expiry=||Some(json!({"code":"LIBRARY_CURSOR_EXPIRED","message":"fixture raw diagnostic"}));
    ctrl.library_load(&ui,&wire,false);
    let page=take(json!(["gamepass",null,false,"recent-gamepass"]));
    reply(&mut ctrl,&page,json!({"products":[{"productId":"AAA000000001"}],"cursor":"old"}),None);
    ctrl.library_load(&ui,&wire,false);
    let stale=take(json!(["gamepass","old",false,"recent-gamepass"]));
    reply(&mut ctrl,&stale,Value::Null,expiry());
    let recovered=take(json!(["gamepass",null,true,"recent-gamepass"]));
    assert!(ctrl.library.loading && ctrl.library.error.is_none());
    assert_eq!(ctrl.library.query,"fixture");
    reply(&mut ctrl,&recovered,json!({"products":[{"productId":"AAA000000002"}],"cursor":"new"}),None);
    assert_eq!(ctrl.library.page.as_ref().unwrap().items("products").len(),1);
    ctrl.library_load(&ui,&wire,false);
    let stale=take(json!(["gamepass","new",false,"recent-gamepass"]));
    reply(&mut ctrl,&stale,Value::Null,expiry());
    assert_eq!(ui.get_library_error(),"Could not refresh your Library.");
    assert!(ui.get_library_refresh_enabled());assert!(requests.try_recv().is_err());
    ctrl.library_load(&ui,&wire,true);
    let retry=take(json!(["gamepass",null,true,"recent-gamepass"]));
    reply(&mut ctrl,&retry,Value::Null,Some(json!({"code":"LIBRARY_CHANGED"})));
    assert!(ctrl.library.page.is_none());assert!(requests.try_recv().is_err());
}

#[test]
fn compiled_library_defers_busy_profile_until_install_finishes() {
    use crate::domain::json::Fields;
    use serde_json::{json, Value};
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform { window, clock })).unwrap();
    let ui = crate::generated::App::new().unwrap();
    let (wire, requests) = crate::wire::Wire::capturing_for_tests();
    let mut ctrl = Controller::new(crate::i18n::Lang::new("en"));
    ctrl.page = "library".into();
    ctrl.implemented.push("account-library".into());
    let snapshot = |active, account| json!({(crate::core_game_content::INSTALL_ACTIVE):active,
        "settings":{"firstRunCompleted":true,"market":"CZ"}, "auth":{"stored":true,"username":account},
        "credentialStore":{"provider":"portable"}});
    let take = |refresh| {
        let msg: Value = serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap();
        assert_eq!(msg["method"], "account-library");
        assert_eq!(msg["args"], json!(["all", null, refresh, null]));
        msg["id"].as_str().unwrap().to_owned()
    };
    let busy = json!({"code":crate::core::LIBRARY_PROFILE_BUSY,"message":"Profile busy"});
    ctrl.apply_snapshot(&ui, &snapshot(false, "inert"));
    ctrl.settle(&ui, &wire);
    let first = take(false);
    wire.complete_request(&first);
    ctrl.response(&ui, &wire, &first, true, &json!({"products":[{"productId":"AAA000000001"}],"cursor":"old"}), None);

    ctrl.apply_snapshot(&ui, &snapshot(true, "inert"));
    ctrl.settle(&ui, &wire);
    ctrl.library_load(&ui, &wire, true);
    let refresh = take(true);
    wire.complete_request(&refresh);
    ctrl.response(&ui, &wire, &refresh, false, &Value::Null, Some(&busy));
    assert!(ui.get_library_error().is_empty());
    assert_eq!(ui.get_library_unavailable_note(), "Library refresh pending until installation finishes.");
    assert_eq!(ctrl.library.page.as_ref().unwrap().items("products").len(), 1);
    assert!(!ui.get_library_refresh_enabled() && !ui.get_library_has_more());
    ctrl.library_load(&ui, &wire, true);
    ctrl.apply_snapshot(&ui, &snapshot(true, "inert"));
    ctrl.settle(&ui, &wire);
    assert!(requests.try_recv().is_err());

    ctrl.apply_snapshot(&ui, &snapshot(false, "inert"));
    ctrl.settle(&ui, &wire);
    let auto = take(true);
    assert!(ui.get_library_unavailable_note().is_empty());
    wire.complete_request(&auto);
    let failure = json!({"code":"LIBRARY_UNAVAILABLE","message":"Microsoft account licenses could not be verified."});
    ctrl.response(&ui, &wire, &auto, false, &Value::Null, Some(&failure));
    ctrl.settle(&ui, &wire);
    assert_eq!(ui.get_library_error(), failure["message"].as_str().unwrap());
    assert!(ui.get_library_refresh_enabled());
    assert!(requests.try_recv().is_err());

    ctrl.apply_snapshot(&ui, &snapshot(true, "inert"));
    ctrl.library_load(&ui, &wire, true);
    let second = take(true);
    wire.complete_request(&second);
    ctrl.response(&ui, &wire, &second, false, &Value::Null, Some(&busy));
    ctrl.apply_snapshot(&ui, &snapshot(false, "different"));
    ctrl.settle(&ui, &wire);
    let new_account = take(false);
    assert!(ctrl.library.page.is_none());
    assert!(!ctrl.library.refresh_after_install);
    wire.complete_request(&new_account);
}

#[test]
fn quiet_launcher_store_access_is_not_reused_after_same_name_signin() {
    use serde_json::{json, Value};
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform { window, clock })).unwrap();
    let ui = crate::generated::App::new().unwrap();
    let (wire, requests) = crate::wire::Wire::capturing_for_tests();
    let mut ctrl = Controller::new(crate::i18n::Lang::new("en"));
    ctrl.implemented.push("store-access".into());
    ctrl.implemented.push("account-library".into());
    let mut state = json!({"settings":{"firstRunCompleted":true,"market":"CZ"},"auth":{"stored":true,"username":"inert"},
        "credentialStore":{"provider":"portable"}});
    let product = "AAA000000001";
    ctrl.apply_snapshot(&ui, &state);
    ctrl.request_store_access(&ui, &wire, &[product.to_owned()]);
    let request: Value = serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"], "store-access");
    let id = request["id"].as_str().unwrap();
    wire.complete_request(id);
    let proof = json!({"account":"inert","configuredMarket":"CZ","expiresAtMs":chrono::Utc::now().timestamp_millis()+30000,
        "accessByProductId":{(product):"owned"}});
    ctrl.response(&ui, &wire, id, true, &proof, None);
    assert_eq!(ctrl.product_access(product).as_deref(), Some("owned"));
    state["auth"]["running"] = true.into();
    ctrl.apply_snapshot(&ui, &state);
    assert!(ctrl.product_access(product).is_none());
    state["auth"]["running"] = false.into();
    ctrl.apply_snapshot(&ui, &state);
    assert!(ctrl.product_access(product).is_none());
    ctrl.request_store_access(&ui, &wire, &[product.to_owned()]);
    let new_request: Value = serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(new_request["method"], "store-access");
}

#[test]
fn compiled_party_voice_control_requires_explicit_click_and_current_snapshot() {
    use serde_json::{json,Value};
    use slint::{Model,platform::{PointerEventButton,WindowEvent}};
    use crate::core_party::{METHODS,START,LEAVE,MIC,MUTE,CONNECT,LEAVE_EXISTING,ACCEPT,INVITE};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1280,800));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let (wire,requests)=crate::wire::Wire::capturing_for_tests();
    ctrl.borrow_mut().implemented=METHODS.iter().copied().chain([crate::core_social::PARTY_ACTIVE,crate::core_social::PARTY_INVITES]).map(str::to_owned).collect();
    let mut state=json!({"settings":{"firstRunCompleted":true,"interfaceLanguage":"en"},"auth":{"stored":true,"username":"store","player":"player"},
        "partyVoice":{"phase":"idle","session":"3","mic":false,"retryLeave":false,"peers":[]}});
    ctrl.borrow_mut().apply_snapshot(&ui,&state);
    let rects=Rc::new(RefCell::new(Vec::new()));let out=rects.clone();
    ui.global::<crate::generated::Focus>().on_publish(move |generation,id,layer,x,y,width,height,enabled|
        out.borrow_mut().push(FocusRectDto{generation,id,layer,x,y,width,height,enabled}));
    let c=ctrl.clone();let w=wire.clone();let weak=ui.as_weak();
    ui.on_intent(move |action,target,value| {if let Some(ui)=weak.upgrade() {c.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}});
    let mut pixels=vec![Rgb8Pixel::default();1280*800];
    let mut draw=||{
        for _ in 0..8 {clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut pixels,1280);});}
        let mut c=ctrl.borrow_mut();for rect in rects.borrow_mut().drain(..){c.publish_geometry(rect);}c.flush_geometry();
    };
    let read=||->Value{let bytes=requests.try_recv().unwrap();serde_json::from_slice(&bytes[4..]).unwrap()};
    let ack=|req:Value|{let id=req["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&json!({"queued":true}),None);};
    let click=|id| {
        let rect=ctrl.borrow().registry.rect(id).unwrap_or_else(||panic!("Missing owned Party button {id}"));
        let position=slint::LogicalPosition::new((rect.left+rect.right)/2.,(rect.top+rect.bottom)/2.);
        for event in [WindowEvent::PointerMoved{position}, WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}] {ui.window().dispatch_event(event);}
    };
    ui.invoke_intent("social-toggle".into(),"".into(),"".into());ui.invoke_intent("social-tab".into(),"party".into(),"".into());draw();
    let invite="d".repeat(64);let expired="e".repeat(64);
    let expires=chrono::Utc::now().timestamp_millis()+60_000;
    let inbox=json!([{"gamertag":"Inviter","expiresAt":expires,"selection":invite},{"gamertag":"Expired","expiresAt":1,"selection":expired}]);
    for (method,result) in [(crate::core_social::PARTY_ACTIVE,json!({"count":0})),(crate::core_social::PARTY_INVITES,inbox)] {
        let req=read();assert_eq!(req["method"],method);
        let id=req["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&result,None);
    }
    assert!(requests.try_recv().is_err());draw();
    ui.invoke_intent("party-action".into(),format!("accept-invite:{expired}").into(),"3".into());
    assert!(requests.try_recv().is_err());
    click(16400);let received=read();assert_eq!(received["method"],ACCEPT);assert_eq!(received["args"],json!(["store","player",invite]));ack(received);draw();
    click(9460);let start=read();assert_eq!(start["method"],START);assert_eq!(start["args"],json!(["store","player"]));
    state["partyVoice"]=json!({"phase":"connecting","session":"4","mic":false,"peers":[]});
    ctrl.borrow_mut().apply_snapshot(&ui,&state);draw();
    assert!(ctrl.borrow().registry.rect(9462).is_none());
    ui.invoke_intent("party-action".into(),"mic-on".into(),"4".into());assert!(requests.try_recv().is_err());
    click(9461);let leave=read();assert_eq!(leave["method"],LEAVE);assert_eq!(leave["args"],json!(["store","player","4"]));
    ui.invoke_intent("party-action".into(),"leave".into(),"4".into());assert!(requests.try_recv().is_err());
    ack(leave);
    let toast_before=ctrl.borrow().toast_seq;
    let start_id=start["id"].as_str().unwrap();wire.complete_request(start_id);
    ctrl.borrow_mut().response(&ui,&wire,start_id,false,&Value::Null,Some(&json!({"message":"Superseded Start failure"})));
    assert_eq!(ctrl.borrow().toast_seq,toast_before);
    state["partyVoice"]=json!({"phase":"connected","session":"5","mic":false,"selfMember":{"role":"owner"},"peers":[{"xuid":"42","muted":false}]});
    ctrl.borrow_mut().apply_snapshot(&ui,&state);draw();
    assert!(ui.get_social_party_voice_note().contains("microphone is off"));
    assert_eq!(ui.get_social_party_members_title(),"Party members");
    let roster=ui.get_social_party_actions().iter().filter(|row|!row.member_name.is_empty()).collect::<Vec<_>>();
    assert_eq!(roster.len(),2);assert_eq!(roster[0].member_name,"You");assert_eq!(roster[0].member_detail,"Owner · Microphone off");assert!(!roster[0].enabled);
    assert_eq!(roster[1].member_name,"Xbox player");assert_eq!(roster[1].member_detail,"Not muted locally");
    state["partyVoice"]["selfMember"]["role"]=Value::Null;
    state["partyVoice"]["peers"][0]["role"]="owner".into();
    ctrl.borrow_mut().apply_snapshot(&ui,&state);draw();
    assert_eq!(ui.get_social_party_actions().iter().find(|row|row.focus_id==16000).unwrap().member_detail,"Owner · Not muted locally");
    assert!(ui.get_social_party_active_summary().is_empty(),"A stale overview must not contradict the connected session");
    ui.invoke_intent("party-action".into(),"mic-on".into(),"4".into());assert!(requests.try_recv().is_err());
    click(9462);let req=read();assert_eq!(req["method"],MIC);assert_eq!(req["args"],json!(["store","player","5",true]));ack(req);
    draw();click(16000);let req=read();assert_eq!(req["method"],MUTE);assert_eq!(req["args"],json!(["store","player","5","42",true]));ack(req);
    assert!(requests.try_recv().is_err());

    // Returning to idle invalidates the former active-list snapshot and awaits
    // an actual new account-scoped read before showing external Party actions.
    state["partyVoice"]=json!({"phase":"idle","session":"5"});
    ctrl.borrow_mut().apply_snapshot(&ui,&state);draw();
    assert!(ctrl.borrow().registry.rect(9460).is_none());
    ctrl.borrow_mut().advance_social_search(&ui,&wire);
    let first="a".repeat(64);let second="b".repeat(64);
    for (method,result) in [(crate::core_social::PARTY_ACTIVE,json!({"count":2,"choices":[first,second]})),(crate::core_social::PARTY_INVITES,json!([]))] {
        let req=read();assert_eq!(req["method"],method);
        let id=req["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&result,None);
    }
    assert!(requests.try_recv().is_err());draw();
    ui.invoke_intent("party-action".into(),format!("connect-existing:{}","c".repeat(64)).into(),"5".into());
    assert!(requests.try_recv().is_err());
    click(16202);let req=read();assert_eq!(req["method"],CONNECT);assert_eq!(req["args"],json!(["store","player",second]));ack(req);
    draw();click(16201);let req=read();assert_eq!(req["method"],LEAVE_EXISTING);assert_eq!(req["args"],json!(["store","player",first]));ack(req);
    assert!(requests.try_recv().is_err());

    state["partyVoice"]=json!({"phase":"connected","session":"6","mic":false,"peers":[]});
    ctrl.borrow_mut().apply_snapshot(&ui,&state);
    ui.invoke_intent("social-tab".into(),"friends".into(),"".into());
    ctrl.borrow_mut().implemented.push("xbox-social-friends".into());
    ctrl.borrow_mut().social.friends=Some(crate::domain::json::Json::from_value(&json!([{"xuid":"73","gamertag":"Old display name","online":true}])));
    ctrl.borrow_mut().paint(&ui);draw();
    let person=ui.get_social_people().row_data(0).unwrap();click(person.menu_id);draw();
    assert!(requests.try_recv().is_err(),"Opening the friend menu must not send an invitation");
    let invite_row=ui.get_menu_items().iter().find(|row|row.label=="Invite to Party"&&row.enabled).unwrap();
    click(invite_row.focus_id);draw();
    assert_eq!(ctrl.borrow().social.tab,"party");
    assert!(!ui.get_social_party_recipient_can_send(),"Menu selection must wait for the current friends list");
    state["partyVoice"]["peers"]=json!([{"xuid":"51","muted":false}]);
    ctrl.borrow_mut().apply_snapshot(&ui,&state);
    for method in [crate::core_social::PARTY_ACTIVE,crate::core_social::PARTY_INVITES] {
        let req=read();assert_eq!(req["method"],method);ack(req);
    }
    ctrl.borrow_mut().advance_social_search(&ui,&wire);
    let friends_req=read();assert_eq!(friends_req["method"],"xbox-social-friends");
    let friends=|req:Value| {
        let id=req["id"].as_str().unwrap();wire.complete_request(id);
        ctrl.borrow_mut().response(&ui,&wire,id,true,&json!([
            {"xuid":"51","gamertag":"Already connected"},{"xuid":"73","gamertag":"Guest Ada"},{"xuid":"84","gamertag":"Guest Ben"}]),None);
    };
    friends(friends_req);draw();
    assert_eq!(ui.get_social_party_recipient_names().iter().collect::<Vec<_>>(),["Choose a friend","Guest Ada","Guest Ben"]);
    assert!(ui.get_social_party_recipient_can_send());
    assert_eq!(ui.get_social_party_recipient_label(),"Guest Ada","The selected identity and label come from the refreshed list");
    assert!(requests.try_recv().is_err(),"Friend menu and refresh must not send an invitation");
    let stale=ui.get_social_party_recipient_key();
    ui.invoke_intent("party-recipient-send".into(),stale.clone(),"5".into());assert!(requests.try_recv().is_err());
    click(9464);let req=read();assert_eq!(req["method"],INVITE);assert_eq!(req["args"],json!(["store","player","6","73"]));
    assert!(!ui.get_social_party_recipient_can_send());
    ui.invoke_intent("party-recipient-send".into(),stale,"6".into());assert!(requests.try_recv().is_err());
    ack(req);draw();
    click(9463);
    for key in [slint::platform::Key::DownArrow,slint::platform::Key::Return] {
        ui.window().dispatch_event(WindowEvent::KeyPressed{text:key.into()});ui.window().dispatch_event(WindowEvent::KeyReleased{text:key.into()});
    }
    draw();assert_eq!(ui.get_social_party_recipient_label(),"Guest Ada");assert!(requests.try_recv().is_err());
    ctrl.borrow_mut().pad_mode=true;ui.set_pad(true);ctrl.borrow_mut().paint(&ui);draw();
    click(9463);assert!(ui.get_picker_open());
    let ben=ui.get_social_party_recipient_keys().row_data(2).unwrap();
    ui.invoke_intent("picker-pick".into(),ben.clone(),"".into());draw();
    assert_eq!(ui.get_social_party_recipient_label(),"Guest Ben");assert!(requests.try_recv().is_err());
    state["auth"]["username"]="next-store".into();
    ctrl.borrow_mut().apply_snapshot(&ui,&state);
    ui.invoke_intent("party-recipient-send".into(),ben,"6".into());assert!(requests.try_recv().is_err());
    assert!(!ui.get_social_party_recipient_can_send());

    ctrl.borrow_mut().implemented.push("xbox-social-people".into());
    let profile=|peer:&str,own:bool|{
        ui.invoke_intent("social-person-menu".into(),peer.into(),"".into());
        assert!(ui.get_social_profile_party_session().is_empty(),"A loading profile cannot stage an invite");
        for operation in ["profile","games"] {
            let req=read();assert_eq!(req["method"],"xbox-social-people");assert_eq!(req["args"],json!([operation,peer]));
            let id=req["id"].as_str().unwrap();wire.complete_request(id);
            let result=if operation=="profile"{json!({"xuid":peer,"isSelf":own,"gamertag":"Profile label"})}else{json!({"items":[]})};
            ctrl.borrow_mut().response(&ui,&wire,id,true,&result,None);
        }
    };
    let profile_party_reads=||{
        for method in [crate::core_social::PARTY_ACTIVE,crate::core_social::PARTY_INVITES] {
            let req=read();assert_eq!(req["method"],method);ack(req);
        }
        let req=read();assert_eq!(req["method"],"xbox-social-friends");friends(req);
        assert!(requests.try_recv().is_err(),"The profile click and refreshed friends list are read-only");
    };
    profile("73",true);draw();assert!(ctrl.borrow().registry.rect(9456).is_none());
    profile("999",false);draw();
    ui.invoke_intent("profile-prepare-party-invite".into(),"73".into(),"6".into());
    ui.invoke_intent("profile-prepare-party-invite".into(),"999".into(),"5".into());
    assert!(requests.try_recv().is_err());assert_eq!(ui.get_social_tab(),"profile");
    click(9456);profile_party_reads();draw();
    assert!(!ui.get_social_party_recipient_can_send());
    assert_eq!(ui.get_social_party_recipient_status(),"That player is not an eligible friend for this Party.");
    profile("84",false);draw();
    state["auth"]["username"]="another-store".into();ctrl.borrow_mut().apply_snapshot(&ui,&state);
    ui.invoke_intent("profile-prepare-party-invite".into(),"84".into(),"6".into());
    assert!(requests.try_recv().is_err());assert_eq!(ui.get_social_tab(),"profile");
    profile("84",false);draw();click(9456);profile_party_reads();draw();
    assert_eq!(ui.get_social_party_recipient_label(),"Guest Ben");
    click(9464);let req=read();assert_eq!(req["method"],INVITE);assert_eq!(req["args"],json!(["another-store","player","6","84"]));ack(req);
    assert!(requests.try_recv().is_err());
    state["partyVoice"]=json!({"phase":"idle","session":"6","mic":false,"peers":[]});
    ctrl.borrow_mut().apply_snapshot(&ui,&state);
    let read_idle=||{
        for (method,result) in [(crate::core_social::PARTY_ACTIVE,json!({"count":0})),(crate::core_social::PARTY_INVITES,json!([]))] {
            let req=read();assert_eq!(req["method"],method);let id=req["id"].as_str().unwrap();wire.complete_request(id);
            ctrl.borrow_mut().response(&ui,&wire,id,true,&result,None);
        }
        assert!(requests.try_recv().is_err());
    };
    profile("73",false);draw();click(9456);read_idle();draw();
    assert!(!ui.get_social_party_recipient_can_send());
    assert!(ui.get_social_party_voice_note().contains("No invitation has been sent"));
    click(9460);let rejected=read();assert_eq!(rejected["method"],START);
    let id=rejected["id"].as_str().unwrap();wire.complete_request(id);
    ctrl.borrow_mut().response(&ui,&wire,id,false,&Value::Null,None);
    assert!(!ui.get_social_party_voice_note().contains("No invitation has been sent"));
    profile("73",false);draw();click(9456);read_idle();draw();
    click(9460);let start=read();assert_eq!(start["method"],START);assert_eq!(start["args"],json!(["another-store","player"]));
    assert!(requests.try_recv().is_err());
    state["partyVoice"]=json!({"phase":"connecting","session":"7","mic":false,"peers":[]});
    ctrl.borrow_mut().apply_snapshot(&ui,&state);ack(start);
    assert!(requests.try_recv().is_err());
    state["partyVoice"]["phase"]="connected".into();ctrl.borrow_mut().apply_snapshot(&ui,&state);
    ctrl.borrow_mut().advance_social_search(&ui,&wire);
    let req=read();assert_eq!(req["method"],"xbox-social-friends");friends(req);draw();
    assert_eq!(ui.get_social_party_recipient_label(),"Guest Ada");assert!(requests.try_recv().is_err());
    click(9464);let invite=read();assert_eq!(invite["method"],INVITE);assert_eq!(invite["args"],json!(["another-store","player","7","73"]));ack(invite);
    assert!(requests.try_recv().is_err());
}

#[test]
fn compiled_runtime_invite_rows_activate_only_the_current_owned_game() {
    use serde_json::{json,Value};
    use slint::{Model,platform::{PointerEventButton,WindowEvent}};
    const FIRST:&str="12345678-1234-1234-1234-123456789abc";
    const SECOND:&str="12345678-1234-1234-1234-123456789def";
    const METHOD:&str=crate::core_game_invite::ACCEPT;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1280,800));ui.show().unwrap();
    let (wire,requests)=crate::wire::Wire::capturing_for_tests();
    let controller=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    controller.borrow_mut().implemented=vec![METHOD.into()];
    let snapshot=|operation,store,player,rows|json!({
        "settings":{"firstRunCompleted":true,"interfaceLanguage":"en"},
        "auth":{"stored":true,"running":false,"username":store,"player":player},
        "games":[{"id":"sample","title":"Fixture game"}],
        "gameOperation":{"id":operation,"kind":"launch","status":"running","gameId":"sample","offline":false,"incomingInvites":rows}
    });
    let expires=chrono::Utc::now().timestamp_millis()+60_000;
    let one=json!({"id":FIRST,"sender":"Ada","senderXuid":"88","expires":expires});
    let two=json!({"id":SECOND,"sender":"Ben","senderXuid":"99","expires":expires});
    let mut fixture=snapshot("operation-one","player","player",json!([one,two,{"id":"12345678-1234-1234-1234-123456789000","sender":"Expired sender","expires":1},{"id":"not-an-id","sender":"Unknown sender","expires":expires}]));
    fixture["auth"].as_object_mut().unwrap().remove("player"); // ordinary unified account, no dedicated Xbox role
    let apply=|view:&Value|controller.borrow_mut().apply_snapshot(&ui,view);
    apply(&fixture);
    let pending_geometry=Rc::new(RefCell::new(Vec::new()));
    let sink=pending_geometry.clone();
    ui.global::<crate::generated::Focus>().on_publish(move |generation,id,layer,x,y,width,height,enabled|sink.borrow_mut().push(FocusRectDto{generation,id,layer,x,y,width,height,enabled}));
    let c=controller.clone();let weak=ui.as_weak();
    ui.global::<crate::generated::Focus>().on_request(move |id,_|{
        if crate::scene_input::focus_requested(id) {if let Some(ui)=weak.upgrade(){c.borrow_mut().focus_moved(&ui,id);}}
    });
    let c=controller.clone();let w=wire.clone();let weak=ui.as_weak();
    ui.on_intent(move|action,target,value|if crate::scene_input::intent_allowed(){
        if let Some(ui)=weak.upgrade(){c.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}
    });
    let mut pixels=vec![Rgb8Pixel::default();1280*800];
    let mut frame=||{
        for _ in 0..8{clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut pixels,1280);});}
        let mut c=controller.borrow_mut();for rect in pending_geometry.borrow_mut().drain(..){c.publish_geometry(rect);}c.flush_geometry();
    };
    let read=||->Value{let bytes=requests.try_recv().expect("click did not emit IPC");serde_json::from_slice(&bytes[4..]).unwrap()};
    let respond=|request:&Value,ok:bool,result:&Value|{
        let id=request["id"].as_str().unwrap();wire.complete_request(id);
        controller.borrow_mut().response(&ui,&wire,id,ok,result,None);
    };
    let mut sent=Vec::new();
    controller.borrow_mut().notify_incoming_invites(|title,body|{
        sent.push((title.to_owned(),body.to_owned()));Some(200+sent.len() as u64)
    });
    assert_eq!(sent.iter().map(|(title,body)|(title.as_str(),body.as_str())).collect::<Vec<_>>(),[
        ("Game invitation","Ada invited you to Fixture game. Open Friends to accept."),
        ("Game invitation","Ben invited you to Fixture game. Open Friends to accept."),
    ]);
    apply(&fixture);
    controller.borrow_mut().notify_incoming_invites(|_,_|panic!("Repeated snapshot must not repost invites"));
    ui.invoke_intent("social-tab".into(),"chats".into(),"".into());
    assert!(!ui.get_social_open());
    assert!(!controller.borrow_mut().open_friends_for_invite(&ui,&wire,999));
    assert!(controller.borrow_mut().open_friends_for_invite(&ui,&wire,201));frame();
    assert!(ui.get_social_open());assert_eq!(ui.get_social_tab(),"friends");
    assert!(!controller.borrow_mut().open_friends_for_invite(&ui,&wire,201),"one shot");
    assert!(requests.try_recv().is_err(),"clicking a notice may only navigate, never accept");
    assert_eq!(ui.get_social_incoming_invites().row_count(),2);
    assert_eq!(ui.get_social_invite_accept(),"Join");
    let first=ui.get_social_incoming_invites().row_data(0).unwrap();
    let second=ui.get_social_incoming_invites().row_data(1).unwrap();
    assert_eq!(first.title,"Fixture game");assert!(first.detail.contains("Ada"));
    assert_eq!(ui.get_social_party_invitations().row_count(),0);
    assert!(requests.try_recv().is_err());
    if let Some(path)=std::env::var_os("NEXUS_INVITATION_CAPTURE") {
        let buf=ui.window().take_snapshot().unwrap();
        image::RgbaImage::from_raw(buf.width(),buf.height(),buf.as_bytes().to_vec()).unwrap().save(path).unwrap();
    }
    {
        let mut c=controller.borrow_mut();
        c.social.tab="chats".into(); c.social.selected=Some("88".into()); c.paint(&ui);
    }
    frame();
    let chats=ui.get_social_chat_invites();
    assert_eq!(chats.row_count(),1);
    assert_eq!(chats.row_data(0).unwrap().id,FIRST);
    assert_eq!(ui.get_social_chat_join_game_label(),"Join game");
    ui.invoke_intent("social-runtime-chat-invite-accept".into(),SECOND.into(),"operation-one".into());
    assert!(requests.try_recv().is_err(),"wrong friend's invitation must not be activated from chat");
    let rect=controller.borrow().registry.rect(first.focus_id).unwrap();
    crate::app::activate_scene_control(&ui,first.focus_id,rect);
    let from_chat=read(); assert_eq!(from_chat["method"],METHOD); assert_eq!(from_chat["args"],json!(["operation-one","player",FIRST]));
    ui.invoke_intent("social-runtime-chat-invite-accept".into(),FIRST.into(),"operation-one".into());
    assert!(requests.try_recv().is_err(),"pending invitation is shared with the Friends pane");
    respond(&from_chat,false,&Value::Null);
    {
        let mut c=controller.borrow_mut();
        c.social.tab="friends".into(); c.social.selected=None; c.paint(&ui);
    }
    frame();
    let mouse=controller.borrow().registry.rect(first.focus_id).unwrap();
    let position=slint::LogicalPosition::new((mouse.left+mouse.right)/2.,(mouse.top+mouse.bottom)/2.);
    ui.window().dispatch_event(WindowEvent::PointerMoved{position});
    ui.window().dispatch_event(WindowEvent::PointerPressed{position,button:PointerEventButton::Left});
    ui.window().dispatch_event(WindowEvent::PointerReleased{position,button:PointerEventButton::Left});
    let click=read();assert_eq!(click["method"],METHOD);assert_eq!(click["args"],json!(["operation-one","player",FIRST]));
    ui.invoke_intent("social-runtime-invite-accept".into(),SECOND.into(),"operation-one".into());
    assert!(requests.try_recv().is_err(),"pending action must not replay or accept a different invite");
    frame();assert!(controller.borrow().registry.rect(first.focus_id).is_none());
    respond(&click,false,&Value::Null);frame();assert!(!ui.get_social_invite_failure().is_empty());
    controller.borrow_mut().focus_moved(&ui,second.focus_id);
    let effect=controller.borrow_mut().pad_action(&ui,&wire,crate::input::PadAction::Accept);
    let Some(UiInput::Activate(focus,generation))=effect else{panic!("A must activate the visible invite")};
    let rect=controller.borrow().activation_rect(focus,generation,&ui).unwrap();
    crate::app::activate_scene_control(&ui,focus,rect);
    let pad=read();assert_eq!(pad["args"],json!(["operation-one","player",SECOND]));
    assert!(controller.borrow().activation_rect(focus,generation,&ui).is_none());
    respond(&pad,true,&json!({"queued":true}));frame();
    assert_eq!(ui.get_social_incoming_invites().row_count(),1);
    assert_eq!(ui.get_social_incoming_invites().row_data(0).unwrap().focus_id,first.focus_id);
    ui.invoke_intent("social-runtime-invite-accept".into(),FIRST.into(),"operation-one".into());
    let late=read();
    fixture["auth"]["username"]="different-store".into();fixture["gameOperation"]["id"]="operation-two".into();
    apply(&fixture);frame();
    assert!(!controller.borrow_mut().open_friends_for_invite(&ui,&wire,202),"old account and operation cannot open Friends");
    let mut failed_delivery=0;
    controller.borrow_mut().notify_incoming_invites(|_,_|{failed_delivery+=1;None});
    controller.borrow_mut().notify_incoming_invites(|_,_|panic!("Unavailable portal must not replay notices"));
    assert_eq!(failed_delivery,2);
    assert_eq!(ui.get_social_incoming_invites().row_count(),2,"portal failure must leave the dock usable");
    respond(&late,false,&Value::Null);assert!(ui.get_social_invite_failure().is_empty());
    ui.invoke_intent("social-runtime-invite-accept".into(),FIRST.into(),"operation-one".into());
    assert!(requests.try_recv().is_err(),"a previous game operation cannot accept in the new game");
    fixture["gameOperation"]["status"]="complete".into();apply(&fixture);frame();
    assert_eq!(ui.get_social_incoming_invites().row_count(),0);
    assert!(controller.borrow().registry.rect(first.focus_id).is_none());
    {
        let mut c = controller.borrow_mut();
        c.social.tab = "chats".into(); c.social.selected = Some("88".into());
        c.implemented.push(crate::core_social::GAME_INBOX_PREVIEW.into());
        c.advance_notifications(&ui, &wire, true, true);
    }
    let preview = read();
    assert_eq!(preview["method"], crate::core_social::GAME_INBOX_PREVIEW);
    let mailbox = json!([
        {"senderXuid":"88","sender":"Ada","titleId":"123","title":"Fixture game","expires":expires},
        {"senderXuid":"99","sender":"Ben","titleId":"123","title":"Do not show in Ada's chat","expires":expires},
        {"senderXuid":"88","sender":"Ada","titleId":"456","title":"Expired game","expires":0}
    ]);
    respond(&preview, true, &mailbox); frame();
    let rows = ui.get_social_chat_invites();
    assert_eq!(rows.row_count(), 1);
    let preview_card = rows.row_data(0).unwrap();
    assert_eq!(preview_card.title, "Fixture game");
    assert!(preview_card.id.is_empty() && !preview_card.enabled);
    assert!(requests.try_recv().is_err(), "Reading a chat preview is not permission to start or join a game");
    fixture["gameOperation"]["status"] = "running".into();
    fixture["gameOperation"]["inviteInboxTitle"] = "123".into();
    apply(&fixture); frame();
    let active = ui.get_social_chat_invites();
    assert_eq!(active.row_count(), 1, "A verified running title replaces its mailbox preview");
    assert_eq!(active.row_data(0).unwrap().id, FIRST);
    fixture["auth"]["username"] = "third-store".into();
    fixture["gameOperation"]["status"] = "complete".into(); apply(&fixture); frame();
    assert_eq!(ui.get_social_chat_invites().row_count(), 0, "Mailbox rows cannot cross accounts");
    eprintln!("[native-invite-friends] pointer=true pad=true exact-frames=true pending-disabled=true late-owner-rejected=true expiry-filtered=true party-untouched=true notification-opens-friends-only=true one-notice-per-offer=true optional-portal=true");
    ui.hide().unwrap();
}

#[test]
fn compiled_social_relationship_requires_confirmation_and_rereads_after_mutation() {
    use slint::{Model, platform::{PointerEventButton, WindowEvent}};
    use serde_json::{json, Value};
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform { window: window.clone(), clock: clock.clone() })).unwrap();
    let ui = crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1440, 950));
    ui.show().unwrap();
    let mut controller = Controller::new(crate::i18n::Lang::new("en"));
    let (wire, requests) = crate::wire::Wire::capturing_for_tests();
    let ready = crate::domain::connection::Connection::Ready;
    let auth = |account: &str| json!({"settings":{"firstRunCompleted":true,"interfaceLanguage":"en"},"auth":{"stored":true,"running":false,"username":account,"player":"fixture-xbox"}});
    controller.apply_snapshot(&ui, &auth("fixture-store"));
    controller.social.identity = Some("fixture-xbox".into());
    controller.social.initialized = true;
    controller.social.friends = Some(crate::domain::json::Json::from_value(&json!([{"xuid":"42","gamertag":"Rony","presence":"Online","online":true}])));
    controller.implemented = vec![crate::social_relationship::READ.into(), crate::social_relationship::CHANGE.into()];
    let controller = Rc::new(RefCell::new(controller));
    let peer = "42";
    let call = |action: &str, target: &str, value: &str| controller.borrow_mut().intent(&ui, &wire, "fixture", &ready, action, target, value);
    let next = || -> Value { serde_json::from_slice(&requests.try_recv().expect("expected a fixture frame")[4..]).unwrap() };
    let answer = |frame: &Value, ok, value: &Value| {
        let id = frame["id"].as_str().unwrap();
        wire.complete_request(id);
        controller.borrow_mut().response(&ui, &wire, id, ok, value, None);
    };
    let c = controller.clone(); let w = wire.clone(); let weak = ui.as_weak();
    ui.on_intent(move |action, target, value| if let Some(ui) = weak.upgrade() {
        c.borrow_mut().intent(&ui, &w, "fixture", &crate::domain::connection::Connection::Ready, &action, &target, &value);
    });
    let positions = Rc::new(RefCell::new(std::collections::BTreeMap::new())); let recorded = positions.clone();
    ui.global::<crate::generated::Focus>().on_publish(move |_, id, _, x, y, width, height, enabled| {
        if enabled { recorded.borrow_mut().insert(id, (x, y, width, height)); } else { recorded.borrow_mut().remove(&id); }
    });
    let mut pixels = vec![Rgb8Pixel::default(); 1440*950];
    let mut frame = || {
        for _ in 0..7 { clock.set(clock.get()+Duration::from_millis(40)); slint::platform::update_timers_and_animations(); window.draw_if_needed(|renderer| { renderer.render(&mut pixels, 1440); }); }
    };
    let click = |id| {
        let (x,y,w,h) = *positions.borrow().get(&id).unwrap_or_else(|| panic!("Visible focus target {id} was not published"));
        let position = slint::LogicalPosition::new(x + w/2., y + h/2.);
        ui.window().dispatch_event(WindowEvent::PointerMoved {position});
        ui.window().dispatch_event(WindowEvent::PointerPressed {position,button:PointerEventButton::Left});
        ui.window().dispatch_event(WindowEvent::PointerReleased {position,button:PointerEventButton::Left});
    };
    call("social-toggle", "", "");
    call("social-person-menu", peer, "");
    let read = next();
    assert_eq!(read["method"], crate::social_relationship::READ);
    assert_eq!(read["args"], json!([peer]));
    let state = |blocked| json!({"xuid":peer,"isFriend":true,"isFollowing":true,"isFollower":true,"favorite":false,"blocked":blocked,"requestState":"none"});
    answer(&read, true, &state(false));
    frame();
    if let Some(path) = std::env::var_os("NEXUS_RELATIONSHIP_CAPTURE") {
        let buf = ui.window().take_snapshot().unwrap();
        image::RgbaImage::from_raw(buf.width(),buf.height(),buf.as_bytes().to_vec()).unwrap().save(path).unwrap();
    }
    call("social-relationship-confirm", peer, "block");
    assert!(requests.try_recv().is_err());
    click(9437);
    assert_eq!(ui.get_relationship_confirm(), "block");
    assert!(requests.try_recv().is_err());
    frame(); click(9442);
    assert_eq!(ui.get_relationship_confirm(), "");
    frame(); click(9437); frame(); click(9441);
    let write = next();
    assert_eq!(write["method"], crate::social_relationship::CHANGE);
    assert_eq!(write["args"], json!(["fixture-xbox",peer,"block"]));
    answer(&write, false, &Value::Null);
    assert!(ui.get_relationship_status().contains("did not confirm"));
    call("social-relationship-action", peer, "favorite");
    assert!(requests.try_recv().is_err(), "Uncertain change must not be repeated or followed by another write until refreshing");
    frame(); click(9440);
    answer(&next(), true, &state(false));
    frame(); click(9437); frame(); click(9441);
    answer(&next(), true, &json!({"xuid":peer,"success":true}));
    let refresh = next();
    assert_eq!(refresh["method"], crate::social_relationship::READ);
    answer(&refresh, true, &state(true));
    assert!(!ui.get_relationship_message_allowed());
    assert_eq!(ui.get_relationship_actions().row_data(0).unwrap().key, "unblock");
    assert_eq!(ui.get_relationship_actions().row_count(), 1);
    call("social-relationship-action", peer, "unblock");
    let stale_write = next();
    controller.borrow_mut().apply_snapshot(&ui, &auth("second-fixture-store"));
    answer(&stale_write, true, &json!({"xuid":peer,"success":true}));
    assert!(requests.try_recv().is_err(), "Do not refresh from a reply under the previous store scope");
    assert_eq!(ui.get_relationship_actions().row_count(), 0);
}

#[test]
fn compiled_people_lists_route_buttons_and_ignore_stale_responses() {
    use serde_json::{json, Value};
    use slint::{Model, platform::{PointerEventButton, WindowEvent}};
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui = crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1440, 950));
    ui.show().unwrap();
    let auth = |store: &str| json!({"settings":{"firstRunCompleted":true},"auth":{"stored":true,"username":store,"player":"fixture-xbox"}});
    let mut controller = Controller::new(crate::i18n::Lang::new("en"));
    controller.apply_snapshot(&ui,&auth("fixture-store"));
    controller.social.identity = Some("fixture-xbox".into());
    controller.social.initialized = true;
    controller.social.tab = "friends".into();
    controller.implemented = ["xbox-social-people",crate::social_relationship::READ,crate::social_relationship::CHANGE].map(str::to_owned).to_vec();
    let c = Rc::new(RefCell::new(controller));
    let (wire, requests) = crate::wire::Wire::capturing_for_tests();
    let ready = crate::domain::connection::Connection::Ready;
    let call = |intent: &str, target: &str, value: &str| c.borrow_mut().intent(&ui,&wire,"fixture",&ready,intent,target,value);
    let ctl = c.clone(); let weak = ui.as_weak(); let w = wire.clone();
    ui.on_intent(move |intent,target,value| if let Some(ui) = weak.upgrade() {
        ctl.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&intent,&target,&value);
    });
    let positions = Rc::new(RefCell::new(std::collections::BTreeMap::new())); let out = positions.clone();
    ui.global::<crate::generated::Focus>().on_publish(move |_,id,_,x,y,width,height,enabled| {
        if enabled {out.borrow_mut().insert(id,(x,y,width,height));} else {out.borrow_mut().remove(&id);}
    });
    let mut pixels = vec![Rgb8Pixel::default();1440*950];
    let mut frame = || { for _ in 0..7 {
        clock.set(clock.get()+Duration::from_millis(40)); slint::platform::update_timers_and_animations();
        window.draw_if_needed(|r| {r.render(&mut pixels,1440);});
    }};
    let click = |id| {
        let (x,y,w,h) = *positions.borrow().get(&id).unwrap_or_else(|| panic!("Missing focus target {id}"));
        let position = slint::LogicalPosition::new(x+w/2.,y+h/2.);
        ui.window().dispatch_event(WindowEvent::PointerMoved{position});
        for event in [WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}] {ui.window().dispatch_event(event);}
    };
    let next = || -> Value { serde_json::from_slice(&requests.try_recv().expect("expected fixture request")[4..]).unwrap() };
    let answer = |frame: &Value, ok, result: &Value| {
        let id = frame["id"].as_str().unwrap(); wire.complete_request(id); c.borrow_mut().response(&ui,&wire,id,ok,result,None);
    };
    let row = |xuid: &str, name: &str, truncated| json!({"items":[{"xuid":xuid,"gamertag":name,"presence":"Offline","online":false}],"truncated":truncated});
    call("social-toggle","","");
    frame(); click(9450); frame(); assert!(!ui.get_picker_open(),"Desktop dropdown must stay anchored");
    for key in [slint::platform::Key::DownArrow,slint::platform::Key::Return] {
        ui.window().dispatch_event(WindowEvent::KeyPressed{text:key.into()});
        ui.window().dispatch_event(WindowEvent::KeyReleased{text:key.into()});
    }
    frame(); let recent=next(); assert_eq!(recent["args"],json!(["recent",null]));
    answer(&recent,true,&row("44","Recent example",false));
    assert_eq!(ui.get_people_list_key(),"recent");
    c.borrow_mut().pad_mode=true;ui.set_pad(true);c.borrow_mut().paint(&ui);
    frame(); click(9450); frame();
    assert_eq!(ui.get_picker_options().row_count(),6);
    click(4103);
    let incoming = next(); assert_eq!(incoming["args"],json!(["received-requests",null]));
    assert!(ui.get_people_list_busy());
    frame(); click(9450); frame(); click(4104);
    let sent = next(); assert_eq!(sent["args"],json!(["sent-requests",null]));
    answer(&sent,true,&row("42","Sent example",true));
    answer(&incoming,true,&row("43","Wrong list",false));
    assert_eq!(ui.get_social_people().row_data(0).unwrap().xuid,"42");
    assert!(ui.get_people_list_status().contains("incomplete"));
    frame(); click(9450); frame(); click(4105);
    let blocked = next(); assert_eq!(blocked["args"],json!(["blocked",null]));
    answer(&blocked,false,&Value::Null);
    assert!(ui.get_people_list_retry());
    frame(); click(9451);
    answer(&next(),true,&row("47","Xbox player",false));
    frame();
    if let Some(path) = std::env::var_os("NEXUS_PEOPLE_LIST_CAPTURE") {
        let shot = ui.window().take_snapshot().unwrap();
        image::RgbaImage::from_raw(shot.width(),shot.height(),shot.as_bytes().to_vec()).unwrap().save(path).unwrap();
    }
    click(9600);
    // Expanded details, title history and relationship have independent reads.
    let details = next(); assert_eq!(details["args"],json!(["profile","47"]));
    let other = next(); assert_eq!(other["args"],json!(["games","47"]));
    let rel = next(); assert_eq!(rel["method"],crate::social_relationship::READ);
    answer(&details,true,&json!({"xuid":"48","gamertag":"Wrong player"}));
    assert!(ui.get_social_profile_failed());
    assert_ne!(ui.get_social_profile_name(),"Wrong player");
    answer(&other,true,&json!({"items":[]}));
    answer(&rel,false,&Value::Null);
    frame();
    call("social-open-full-profile","48","");assert!(!ui.get_expanded_profile());
    click(9448);frame();
    assert!(ui.get_expanded_profile());assert_eq!(ui.get_social_profile_target(),"47");
    assert!(!ui.get_social_full_profile_enabled());
    assert!(requests.try_recv().is_err(),"Expanding the current profile reuses its loaded data");
    click(9400);frame();assert!(!ui.get_expanded_profile());assert_eq!(ui.get_social_profile_target(),"47");
    eprintln!("[full-profile] compact-button-click=true exact-peer=true back-to-same-card=true");
    assert!(!ui.get_relationship_message_allowed());
    assert_eq!(ui.get_relationship_actions().row_count(),1);
    assert_eq!(ui.get_relationship_actions().row_data(0).unwrap().key,"unblock");
    call("social-relationship-action","47","block"); assert!(requests.try_recv().is_err());
    frame(); click(9438);
    let write = next(); assert_eq!(write["args"],json!(["fixture-xbox","47","unblock"]));
    answer(&write,true,&json!({"xuid":"47","success":true}));
    answer(&next(),false,&Value::Null);
    assert_eq!(ui.get_relationship_actions().row_count(),0,"Do not offer a repeat from stale list membership");
    frame(); click(9400);
    let reload = next(); assert_eq!(reload["args"],json!(["blocked",null]));
    c.borrow_mut().apply_snapshot(&ui,&auth("other-store-same-player"));
    answer(&reload,true,&row("48","Previous account",false));
    assert_eq!(ui.get_social_people().row_count(),0);
    assert_eq!(ui.get_people_list_key(),"friends");
    call("social-new-chat","","");
    assert!(!ui.get_people_list_enabled());
    {let mut c=c.borrow_mut();c.social.choosing_chat=false;
      c.social.friends=Some(crate::domain::json::Json::from_value(&json!([{"xuid":"49","gamertag":"Inert friend","online":false}])));c.paint(&ui);}
    frame();let person=ui.get_social_people().row_data(0).unwrap();click(person.menu_id);frame();
    let check=next();assert_eq!(check["method"],crate::social_relationship::READ);assert_eq!(check["args"],json!(["49"]));
    let relationship=json!({"xuid":"49","isFriend":true,"favorite":true,"blocked":false,"requestState":"none","isFollowing":true,"isFollower":true});
    answer(&check,true,&relationship);frame();assert!(ui.get_menu_open());assert_eq!(ui.get_social_tab(),"friends");
    let options=ui.get_menu_items();assert!(options.iter().any(|row|row.label=="Open full profile"&&row.enabled));
    assert!(options.iter().any(|row|row.label=="Invite to game"&&!row.enabled));
    let remove=options.iter().find(|row|row.label=="Remove friend").unwrap();click(remove.focus_id);frame();
    assert_eq!(ui.get_social_profile_target(),"49");assert_eq!(ui.get_relationship_confirm(),"remove-friend");
    assert!(requests.try_iter().map(|frame|serde_json::from_slice::<Value>(&frame[4..]).unwrap()).all(|frame|frame["method"]!=crate::social_relationship::CHANGE));
    eprintln!("[desktop-people] anchored-keyboard-selection=true controller-picker=true relationship-read=true remove-requires-confirmation=true");
}

#[test]
fn installed_art_reaches_sidebar_and_library_without_saved_covers() {
    use serde_json::{json, Value};
    use slint::Model;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock})).unwrap();
    let ui = crate::generated::App::new().unwrap();
    let (wire, frames) = crate::wire::Wire::capturing_for_tests();
    let mut c = Controller::new(crate::i18n::Lang::new("en"));
    c.implemented.push(crate::core_catalog::ARTWORK.into());
    let a = "9AAAAAAAAAAA";
    let b = "9BBBBBBBBBBB";
    let poster = "https://store-images.s-microsoft.com/image/fixture-install-poster";
    let square = "https://store-images.s-microsoft.com/image/fixture-install-square";
    let data = json!({"settings":{"firstRunCompleted":true,"market":"CZ"},"games":[
        {"id":"alpha","title":"Alpha","installState":"ready","storeId":a,"lastPlayed":"2026-11-29T12:00:00Z"},
        {"id":"beta","title":"Beta","installState":"ready","storeId":b}
    ]});
    c.apply_snapshot(&ui,&data);
    let image = |w,h| slint::Image::from_rgba8(slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(w,h));
    c.images().insert_fixture(format!("nexus-thumb:{poster}"), image(16,24));
    c.images().insert_fixture(format!("nexus-thumb:{square}"), image(24,24));
    c.navigate_live(&ui,&wire,"library");
    let take = || serde_json::from_slice::<Value>(&frames.try_recv().unwrap()[4..]).unwrap();
    let answer = |c: &mut Controller, request: Value, result: Value| {
        let id = request["id"].as_str().unwrap();
        wire.complete_request(id);
        c.response(&ui,&wire,id,true,&result,None);
    };
    let first = take();
    assert_eq!(first["method"],crate::core_catalog::ARTWORK);
    assert_eq!(first["args"],json!([[a,b]]),"deduplicate exact IDs and resolve visible games together");
    answer(&mut c,first,json!({"products":[{"productId":a,"posterUrl":poster,"squareUrl":square},
        {"productId":"9CCCCCCCCCCC","posterUrl":poster,"squareUrl":square}]}));
    assert_eq!(ui.get_recents().row_data(0).unwrap().art.size().width,24);
    let cards = ui.get_library_rows().row_data(0).unwrap().cards;
    assert_eq!(cards.row_data(0).unwrap().art.size().height,24);
    assert_eq!(cards.row_data(0).unwrap().art.size().width,16);
    assert!(!ui.get_recents().row_data(1).unwrap().loaded,"another product's image must not leak into this row");
    assert!(frames.try_recv().is_err());
    let mut next=data;
    next["auth"]=json!({"stored":true,"username":"fixture"});
    next["credentialStore"]=json!({"provider":"portable"});
    c.implemented.push("account-library".into());
    c.apply_snapshot(&ui,&next);
    c.navigate_live(&ui,&wire,"library");
    let page=take(); assert_eq!(page["method"],"account-library");
    let pending_poster="https://store-images.s-microsoft.com/image/fixture-later-poster";
    // This ready texture belongs to the now signed-in, still CZ card, not to the previous profile.
    assert_eq!(ui.get_library_rows().row_data(0).unwrap().cards.row_data(0).unwrap().art.size().width,16);
    answer(&mut c,page,json!({"products":[{"productId":a,"posterUrl":pending_poster}]}));
    let first_card=||ui.get_library_rows().row_data(0).unwrap().cards.row_data(0).unwrap();
    assert_eq!(first_card().art.size().width,16,"late catalog artwork must not wipe the installed card");
    c.images().insert_fixture(format!("nexus-thumb:{pending_poster}"), image(20,24)); c.paint(&ui);
    assert_eq!(first_card().art.size().width,20);
    next["settings"]["market"]="US".into();
    c.apply_snapshot(&ui,&next);
    assert!(!ui.get_recents().row_data(0).unwrap().loaded,"never reuse a previous market's metadata");
    assert!(!first_card().loaded,"do not keep fallback art when the scoped market changes");
}

#[test]
fn warm_catalog_seeds_both_home_feeds_before_rpc_and_keeps_market_scope() {
    use serde_json::{json,Value};
    use slint::Model;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    let (_root,profile)=crate::surface_cache::test_profile();
    let data=json!({"settings":{"firstRunCompleted":true,"market":"CZ"}});
    let image="https://store-images.s-microsoft.com/image/fixture-warm-shelf";
    let mut bytes=Vec::new();bytes.extend_from_slice(&24u32.to_le_bytes());bytes.extend_from_slice(&24u32.to_le_bytes());bytes.extend(vec![255;24*24*4]);
    crate::surface_cache::write(&profile,"shelf-art",image,64,&bytes).unwrap();
    let methods=["catalog-featured","catalog-recent-gamepass","catalog-browse"];
    let make=||{let mut c=Controller::new(crate::i18n::Lang::new("en"));c.set_notification_store(&profile);c.implemented.extend(methods.map(str::to_owned));c};
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let take=||frames.try_iter().map(|b|serde_json::from_slice::<Value>(&b[4..]).unwrap()).collect::<Vec<_>>();
    let mut c=make();c.apply_snapshot(&ui,&data);c.initial(&ui,&wire);
    let read=take();assert_eq!(read.len(),2);
    for frame in &read {
        let pass=frame["method"]==methods[1];
        let result=json!({"market":"CZ","products":[{"productId":if pass{"9AAAAAAAAAAA"}else{"9BBBBBBBBBBB"},"title":if pass{"Game Pass fixture"}else{"Picks fixture"},"installability":"supported","squareUrl":image}],
            "cursor":if pass{None}else{Some("paid-2")},"hasMore":!pass});
        let id=frame["id"].as_str().unwrap();wire.complete_request(id);c.response(&ui,&wire,id,true,&result,None);
    }
    assert!(take().is_empty(),"Home must not load hidden Store pagination");drop(c);
    let mut c=make();c.apply_snapshot(&ui,&data);
    assert_eq!(ui.get_home_secondary().row_data(0).unwrap().title,"Picks fixture");
    assert_eq!(ui.get_gamepass_games().row_data(0).unwrap().title,"Game Pass fixture");
    assert!(take().is_empty());
    for _ in 0..100 {
        c.poll_artwork(&ui);
        if ui.get_home_secondary().row_data(0).unwrap().loaded && ui.get_gamepass_games().row_data(0).unwrap().loaded {break;}
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(ui.get_home_secondary().row_data(0).unwrap().loaded && ui.get_gamepass_games().row_data(0).unwrap().loaded);
    c.initial(&ui,&wire);
    let read=take();assert_eq!(read.len(),2);
    assert!(!ui.get_home_picks_busy()&&!ui.get_gamepass_busy());
    for frame in &read {
        let id=frame["id"].as_str().unwrap();wire.complete_request(id);c.response(&ui,&wire,id,false,&Value::Null,None);
    }
    assert_eq!(ui.get_home_secondary().row_count(),1);assert_eq!(ui.get_gamepass_games().row_count(),1);
    c.navigate_live(&ui,&wire,"store");
    let other=take();assert_eq!(other.len(),1);assert_eq!(other[0]["method"],"catalog-browse");assert_eq!(other[0]["args"],json!(["paid-2"]));
    c.navigate_live(&ui,&wire,"home");
    let mut next=data;next["settings"]["market"]="US".into();c.apply_snapshot(&ui,&next);
    assert_eq!(ui.get_home_secondary().row_count(),0);assert_eq!(ui.get_gamepass_games().row_count(),0);
}

#[test]
fn warm_catalog_activity_restores_across_restart_and_never_guesses_xbox_time() {
    use serde_json::{json,Value};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    let (_root,profile)=crate::surface_cache::test_profile();
    let data=json!({"settings":{"firstRunCompleted":true,"market":"CZ"},"auth":{"stored":true,"username":"store-fixture","player":"xbox-a"},"games":[{"id":"fixture","title":"Game","path":"/inert","installState":"ready","lastPlayed":"2026-11-23T10:00:00Z"}]});
    let make=||{let mut c=Controller::new(crate::i18n::Lang::new("en"));c.set_notification_store(&profile);c.implemented.push("game-activity".into());c};
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let read=||serde_json::from_slice::<Value>(&frames.try_recv().unwrap()[4..]).unwrap();
    let mut c=make();c.apply_snapshot(&ui,&data);c.open_game_detail(&ui,&wire,"fixture");
    assert_eq!(ui.get_detail_last_played_label(),"Last played on this device");assert_eq!(ui.get_detail_activity_value(),crate::i18n::Lang::new("en").t("ui.loading_ba3bbbe"));
    let req=read();let id=req["id"].as_str().unwrap();wire.complete_request(id);
    c.response(&ui,&wire,id,true,&json!({"status":"available","minutesPlayed":91,"lastPlayed":"2026-11-24T10:00:00Z"}),None);drop(c);
    let mut c=make();c.apply_snapshot(&ui,&data);c.open_game_detail(&ui,&wire,"fixture");
    assert_eq!(ui.get_detail_activity_note(),"Last verified Xbox activity");
    assert_ne!(ui.get_detail_activity_value(),crate::i18n::Lang::new("en").t("ui.loading_ba3bbbe"));assert_eq!(ui.get_detail_last_played_label(),"Last played");
    let req=read();let id=req["id"].as_str().unwrap();wire.complete_request(id);c.response(&ui,&wire,id,false,&Value::Null,None);
    assert_eq!(ui.get_detail_activity_note(),"Last verified Xbox activity");
    let mut next=data;next["auth"]["player"]="xbox-b".into();c.apply_snapshot(&ui,&next);c.open_game_detail(&ui,&wire,"fixture");assert!(c.detail.activity.is_none());
}

#[test]
fn fast_surface_recent_titles_and_pixels_restore_before_any_live_reply() {
    use serde_json::{json,Value};
    use slint::Model;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    let (_root,profile)=crate::surface_cache::test_profile();
    let data=json!({"settings":{"firstRunCompleted":true,"market":"CZ"},"auth":{"stored":true,"username":"store-fixture","player":"xbox-a"},
        "games":[{"id":"fixture-game","title":"Fixture game","lastPlayed":"2026-11-24T10:00:00Z","path":"/inert","installState":"ready"}]});
    let image="https://images-eds-ssl.xboxlive.com/image/fixture";
    let hero="https://store-images.s-microsoft.com/image/fixture-wide";
    let result=json!({"items":[{"titleId":"123","name":"Other One","lastPlayed":"2026-11-23T10:00:00Z","imageUrl":image},
        {"titleId":"124","name":"Other Two","lastPlayed":"2026-11-22T10:00:00Z","imageUrl":image}]});
    let image_pixels=|w:u32,h:u32| {
        let mut raw=Vec::new();raw.extend_from_slice(&w.to_le_bytes());raw.extend_from_slice(&h.to_le_bytes());raw.extend(vec![255;(w*h*4) as usize]);raw
    };
    crate::surface_cache::write(&profile,"art",image,24,&image_pixels(20,30)).unwrap();
    crate::surface_cache::write(&profile,"art",&format!("{hero}?w=960"),24,&image_pixels(40,24)).unwrap();
    let mut c=Controller::new(crate::i18n::Lang::new("en"));
    c.set_notification_store(&profile);
    c.implemented.extend(["xbox-social-people".into(),"catalog-search".into()]);
    c.apply_snapshot(&ui,&data);
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    c.initial(&ui,&wire);
    let read:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(read["args"],json!(["games","me"]));
    let id=read["id"].as_str().unwrap();wire.complete_request(id);c.response(&ui,&wire,id,true,&result,None);
    let requests:Vec<Value>=frames.try_iter().map(|raw|serde_json::from_slice(&raw[4..]).unwrap()).collect();
    assert_eq!(requests.len(),2);
    for request in requests {
        assert_eq!(request["method"],"catalog-search");
        let id=request["id"].as_str().unwrap();wire.complete_request(id);
        // Only 123's reply is exact; 124 must keep its portrait fallback.
        c.response(&ui,&wire,id,true,&json!({"xboxTitleId":"123","productId":"AAA000000001","heroUrl":hero}),None);
    }
    drop(c);
    let mut c=Controller::new(crate::i18n::Lang::new("en"));c.set_notification_store(&profile);
    let now=std::time::Instant::now();
    c.apply_snapshot(&ui,&data);
    assert_eq!(c.home_recent().iter().map(|row|row.title.as_str()).collect::<Vec<_>>(),["Fixture game","Other One","Other Two"]);
    assert_eq!(c.home_recent()[1].store_id.as_deref(), Some("AAA000000001"));
    let fitted=|index|ui.get_recent_games().row_data(index).filter(|row|row.loaded).map(|row|row.fit);
    for _ in 0..100 {
        c.poll_artwork(&ui);
        if fitted(1)==Some(false) && fitted(2)==Some(true) {break;}
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(fitted(1),Some(false),"exact title's cached image must fill the landscape card");
    assert_eq!(fitted(2),Some(true),"mismatched reply must retain unstretched portrait fallback");
    eprintln!("[warm-home] three cards before RPC; cached artwork ready at {} ms",now.elapsed().as_millis());
    let mut next=data;next["auth"]["player"]="xbox-b".into();c.apply_snapshot(&ui,&next);
    assert_eq!(c.home_recent().len(),1);
}

#[test]
fn fast_surface_play_does_not_wait_for_info_but_respects_known_blocks() {
    use serde_json::{json,Value};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    let mut c=Controller::new(crate::i18n::Lang::new("en"));
    c.implemented.extend(["game-runtime-readiness","game-launch-options","game-activity","launch-game"].map(str::to_owned));
    let data=json!({"portablePlay":true,"settings":{"firstRunCompleted":true},"games":[{"id":"fixture-game","title":"Fixture game","path":"/inert","installState":"ready","lastPlayed":"2026-11-24T10:00:00Z"}]});
    c.apply_snapshot(&ui,&data);
    assert!(ui.get_spotlight_primary_enabled());
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    c.open_game_detail(&ui,&wire,"fixture-game");
    let reads:Vec<Value>=frames.try_iter().map(|b|serde_json::from_slice(&b[4..]).unwrap()).collect();
    assert_eq!(reads.len(),3);
    assert!(ui.get_detail_play_enabled());
    c.intent(&ui,&wire,"fixture",&crate::domain::connection::Connection::Ready,"detail-play","","");
    let play:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(play["method"],"launch-game");assert_eq!(play["args"],json!(["fixture-game"]));
    let id=play["id"].as_str().unwrap();wire.complete_request(id);c.response(&ui,&wire,id,true,&json!({}),None);
    let id=reads.iter().find(|r|r["method"]=="game-runtime-readiness").unwrap()["id"].as_str().unwrap();
    wire.complete_request(id);c.response(&ui,&wire,id,true,&json!({"ready":false,"reason":"Fixture runtime missing"}),None);
    assert!(!ui.get_detail_play_enabled());
}

#[test]
fn home_recent_primary_plays_only_the_exact_installed_game() {
    use crate::domain::connection::Connection;
    use serde_json::{json, Value};
    use slint::Model;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform { window, clock })).unwrap();
    let ui = crate::generated::App::new().unwrap();
    let mut c = Controller::new(crate::i18n::Lang::new("en"));
    c.implemented.extend(["xbox-social-people", "catalog-search", "game-details", "launch-game"].map(str::to_owned));
    let wrong = json!({"id":"same-name-but-different","title":"Batman: Arkham Knight","storeId":"AAA000000002",
        "coverDataUrl":"data:image/png;base64,fixture","path":"/inert","installState":"ready"});
    let mut data = json!({"portablePlay":true,"settings":{"firstRunCompleted":true,"market":"CZ"},
        "auth":{"stored":true,"username":"fixture-store","player":"fixture-player"},"games":[wrong.clone()]});
    c.apply_snapshot(&ui, &data);
    let (wire, frames) = crate::wire::Wire::capturing_for_tests();
    let next = || -> Value { serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap() };
    let answer = |c: &mut Controller, request: &Value, response: &Value| {
        let id = request["id"].as_str().unwrap();
        wire.complete_request(id);
        c.response(&ui, &wire, id, true, response, None);
    };
    let activate = |c: &mut Controller, action: &str, target: &str| {
        c.intent(&ui, &wire, "fixture", &Connection::Ready, action, target, "");
    };
    c.initial(&ui, &wire);
    let history = next();
    assert_eq!(history["args"], json!(["games", "me"]));
    answer(&mut c, &history, &json!({"items":[{"titleId":"42","name":"Batman: Arkham Knight","lastPlayed":"2026-11-25T10:00:00Z"}]}));
    let lookup = next();
    assert_eq!(lookup["args"], json!([{"xboxTitleId":"42"}]));
    assert_eq!(ui.get_home_featured_card().key, "xbox-recent:42");
    assert_eq!(ui.get_spotlight_primary_mode(), "store");
    assert_eq!(ui.get_spotlight_primary(), "Search Store");
    activate(&mut c, "home-primary", &ui.get_home_spotlight_action().row_data(0).unwrap());
    assert_eq!(c.page, "store");
    let search = next();
    assert_eq!(search["method"], "catalog-search");
    assert_eq!(search["args"], json!(["Batman: Arkham Knight"]));
    answer(&mut c, &search, &json!({"products":[]}));
    c.navigate_live(&ui, &wire, "home");

    answer(&mut c, &lookup, &json!({"xboxTitleId":"42","productId":"AAA000000001"}));
    assert_eq!(ui.get_spotlight_primary_mode(), "details");
    assert_eq!(ui.get_home_featured_card().subtitle, "Played on Xbox");
    activate(&mut c, "home-primary", &ui.get_home_spotlight_action().row_data(0).unwrap());
    assert!(c.detail.open && c.detail.id.is_empty() && !ui.get_expanded_profile());
    let metadata = next();
    assert_eq!(metadata["method"], "game-details");
    assert_eq!(metadata["args"], json!([{"productId":"AAA000000001","scope":"public-store"}]));
    activate(&mut c, "detail-play", "");
    assert!(frames.try_recv().is_err(), "A history-only detail has no executable target");
    activate(&mut c, "detail-close", "");

    let installed = json!({"id":"installed-batman","title":"Batman (PC)","storeId":"AAA000000001","path":"/inert","installState":"ready"});
    let ambiguous = json!({"id":"another-installation","title":"Batman (backup)","offerProductId":"AAA000000001","path":"/inert","installState":"ready"});
    data["games"] = json!([wrong.clone(), installed.clone(), ambiguous]);
    c.apply_snapshot(&ui, &data);
    assert_eq!(ui.get_spotlight_primary_mode(), "details", "An ambiguous installed match is not launchable from history");
    data["games"] = json!([wrong, installed]);
    c.apply_snapshot(&ui, &data);
    assert_eq!(ui.get_home_featured_card().key, "installed-batman");
    assert_eq!(ui.get_spotlight_primary_mode(), "play");
    assert!(ui.get_spotlight_primary_enabled());
    activate(&mut c, "home-primary", &ui.get_home_spotlight_action().row_data(0).unwrap());
    let launch = next();
    assert_eq!(launch["method"], "launch-game");
    assert_eq!(launch["args"], json!(["installed-batman"]));
}

#[test]
fn fast_surface_social_shows_startup_friends_before_open_refresh_finishes() {
    use serde_json::{json,Value};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    let mut c=Controller::new(crate::i18n::Lang::new("en"));
    c.implemented.extend(["xbox-social-friends","xbox-social-inbox"].map(str::to_owned));
    let mut data=json!({"settings":{"firstRunCompleted":true},"auth":{"stored":true,"username":"store-fixture","player":"player-a"}});
    c.apply_snapshot(&ui,&data);
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    c.advance_notifications(&ui,&wire,true,true);
    let read:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(read["method"],"xbox-social-friends");assert!(frames.try_recv().is_err());
    let id=read["id"].as_str().unwrap();wire.complete_request(id);c.response(&ui,&wire,id,true,&json!([{"xuid":"123","gamertag":"Fast friend","online":true}]),None);
    c.intent(&ui,&wire,"fixture",&crate::domain::connection::Connection::Ready,"social-toggle","","");
    assert!(c.social_open);assert!(c.social.friends.is_some());
    assert!(frames.try_iter().map(|b|serde_json::from_slice::<Value>(&b[4..]).unwrap()).all(|r|r["method"]!="xbox-social-inbox"));
    data["auth"]["username"]="other-store-fixture".into();c.apply_snapshot(&ui,&data);
    assert!(c.social.friends.is_none());
}

#[test]
fn loading_speed_xbox_activity_reopens_without_a_second_request_and_never_crosses_roles() {
    use serde_json::{json,Value};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    let mut c=Controller::new(crate::i18n::Lang::new("en"));
    c.implemented.push("game-activity".into());
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let mut data=json!({"settings":{"firstRunCompleted":true,"market":"CZ"},"auth":{"stored":true,"username":"store-fixture","player":"xbox-a"},
        "games":[{"id":"fixture-game","title":"Fixture game","path":"/inert","installState":"ready"}]});
    c.apply_snapshot(&ui,&data);
    c.open_game_detail(&ui,&wire,"fixture-game");
    let read:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(read["method"],"game-activity");
    let result=json!({"status":"available","minutesPlayed":91,"lastPlayed":"2026-11-21T12:00:00Z"});
    let id=read["id"].as_str().unwrap();wire.complete_request(id);c.response(&ui,&wire,id,true,&result,None);
    c.open_game_detail(&ui,&wire,"fixture-game");
    assert!(frames.try_recv().is_err());
    assert_eq!(c.detail.activity.as_ref().and_then(|v|v.get("lastPlayed")).and_then(|v|v.as_str()),Some("2026-11-21T12:00:00Z"));
    assert!(!ui.get_detail_activity_loading());
    c.intent(&ui,&wire,"fixture",&crate::domain::connection::Connection::Ready,"detail-activity-refresh","","");
    let refresh:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(refresh["args"][1],true);
    data["auth"]["player"]="xbox-b".into();
    c.apply_snapshot(&ui,&data);
    let id=refresh["id"].as_str().unwrap();wire.complete_request(id);c.response(&ui,&wire,id,true,&result,None);
    c.open_game_detail(&ui,&wire,"fixture-game");
    assert!(c.detail.activity.is_none());
    let new:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(new["args"][1],false);
}

#[test]
fn native_updates_run_once_per_start_and_show_ready_plan_without_modal() {
    use serde_json::{json,Value};
    use slint::Model;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    let mut c=Controller::new(crate::i18n::Lang::new("en"));
    c.implemented.extend(["component-updates-plan","component-updates-apply","component-updates-retry","runtime-family-install"].map(str::to_owned));
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let mut snap=json!({"settings":{"firstRunCompleted":true,"runtimeRoot":"/owned/update-fixture"},"games":[],"componentUpdates":{"running":false}});
    c.apply_snapshot(&ui,&snap);c.initial(&ui,&wire);c.initial(&ui,&wire);
    let request:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"component-updates-plan");assert!(frames.try_recv().is_err());
    let created=chrono::Utc::now().to_rfc3339();
    let plan=json!({"id":"review-one","createdAt":created,"nativeApplySupported":true,"items":[
        {"id":"runtime-nexus","component":"runtime","label":"Standard runtime","state":"ready","targetVersion":"verified-next"},
        {"id":"backend","component":"backend","label":"Backend","state":"ready","targetVersion":"0.2.22"}
    ]});
    snap["componentUpdates"]["plan"]=plan.clone();
    snap["componentUpdates"]["backend"]["plan"]=json!({"id":"review-one-backend","scope":"backend","createdAt":created,"nativeApplySupported":true,"items":[plan["items"][1]]});
    snap["runtimeReleaseReviews"]=json!({
        "nexus":{"id":"nexus","planId":"review-one","createdAt":created,"runtimeRoot":"/owned/update-fixture","installSupported":true,"updateAvailable":true,"compatible":true,"available":{"version":"verified-next","candidateSha256":"a".repeat(64)}},
        "nexus-cachyos":{"id":"nexus-cachyos","planId":"review-one","createdAt":created,"runtimeRoot":"/owned/update-fixture","installSupported":true,"updateAvailable":true,"compatible":false,"available":{"version":"cachy-next"},"error":"Requires a newer SDK"}
    });
    c.page="settings".into();c.apply_snapshot(&ui,&snap);
    let id=request["id"].as_str().unwrap();wire.complete_request(id);c.response(&ui,&wire,id,true,&plan,None);
    assert!(ui.get_show_update());assert!(c.dialog.is_none());
    assert!(ui.get_settings_update_all_visible());
    assert!(ui.get_settings_backend_update_enabled());
    let rows=ui.get_settings_runtime_families();
    let ready_row=rows.row_data(0).unwrap();assert_eq!(ready_row.install_label,"Update");assert!(ready_row.install_enabled);
    let deferred=rows.row_data(1).unwrap();assert_eq!(deferred.install_label,"Update");assert!(!deferred.install_enabled);
    assert!(deferred.detail.contains("Requires a newer SDK"));assert!(deferred.detail.contains("cachy-next"));
    let ready=&crate::domain::connection::Connection::Ready;
    c.intent(&ui,&wire,"fixture",ready,"runtime-install-release","nexus-cachyos","");
    assert!(c.dialog.is_none());assert!(frames.try_recv().is_err());
    c.intent(&ui,&wire,"fixture",&crate::domain::connection::Connection::Ready,"open-component-updates","", "");
    assert_eq!(c.page,"settings");assert_eq!(ui.get_dialog_confirm(),"Update all");
    assert!(frames.try_recv().is_err(),"indicator uses the reviewed plan without a second network check");
    c.intent(&ui,&wire,"fixture",ready,"dialog-cancel","","");
    c.intent(&ui,&wire,"fixture",ready,"settings-backend-update","","");
    assert_eq!(ui.get_dialog_confirm(),"Update backend");assert!(frames.try_recv().is_err());
    c.intent(&ui,&wire,"fixture",ready,"dialog-confirm","","");
    let request:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"component-updates-apply");assert_eq!(request["args"],json!(["review-one-backend"]));
    let report=json!({"planId":"review-one-backend","items":[{"id":"backend","outcome":"failed-before-commit","committed":false,"retryable":true}]});
    snap["componentUpdates"]["backend"]["result"]=report.clone();c.apply_snapshot(&ui,&snap);
    let id=request["id"].as_str().unwrap();wire.complete_request(id);c.response(&ui,&wire,id,true,&report,None);
    assert_eq!(ui.get_dialog_confirm(),"Retry component");
    c.intent(&ui,&wire,"fixture",ready,"dialog-confirm","","");
    let request:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"component-updates-retry");assert_eq!(request["args"],json!(["review-one-backend","backend"]));
    assert!(frames.try_recv().is_err());
}

#[test]
fn expired_component_discovery_is_refreshed_once_on_opening_settings() {
    use serde_json::{json,Value};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock:Rc::new(Cell::new(Duration::ZERO))})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    let mut c=Controller::new(crate::i18n::Lang::new("en"));
    c.implemented.push("component-updates-plan".into());
    let expired=(chrono::Utc::now()-chrono::Duration::minutes(6)).to_rfc3339();
    let state=json!({"settings":{"firstRunCompleted":true},"componentUpdates":{"plan":{"id":"expired","createdAt":expired,"nativeApplySupported":true,
        "items":[{"id":"backend","component":"backend","label":"Backend","state":"ready","targetVersion":"0.2.22"}]}}});
    c.apply_snapshot(&ui,&state);assert!(!ui.get_show_update());assert!(!ui.get_settings_update_all_visible());
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    for _ in 0..2{c.navigate_live(&ui,&wire,"settings");}
    let request:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"component-updates-plan");assert_eq!(request["args"],json!([]));
    assert!(frames.try_recv().is_err());
    let id=request["id"].as_str().unwrap();wire.complete_request(id);c.response(&ui,&wire,id,true,&json!({"id":"fresh"}),None);
    assert!(c.dialog.is_none());
}

#[test]
fn user_report_startup_reads_account_once_even_if_snapshots_share_one_tick() {
    use serde_json::{json,Value};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    let mut c=Controller::new(crate::i18n::Lang::new("en"));
    c.implemented.push("account-refresh".into());
    c.implemented.push("get-snapshot".into());
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    c.boot(&ui);
    c.set_connection(&ui,crate::domain::connection::Connection::Connecting);
    assert!(ui.get_booting(), "a connecting launcher is not an empty profile");
    c.request_snapshot(&ui,&wire);
    let request:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"get-snapshot");
    let snapshot_id=request["id"].as_str().unwrap();
    let data=json!({"settings":{"firstRunCompleted":true},"auth":{"stored":null},"games":[{"id":"inert","title":"Saved game","installState":"ready","path":"/fixture"}]});
    wire.complete_request(snapshot_id);
    c.response(&ui,&wire,snapshot_id,true,&data,None);
    c.apply_snapshot(&ui,&data);
    assert!(ui.get_booting(), "the first data frame does not yet know the saved account");
    c.initial(&ui,&wire);
    let req:Value=serde_json::from_slice(&frames.try_recv().expect("Startup account refresh was lost")[4..]).unwrap();
    assert_eq!(req["method"],"account-refresh");
    let id=req["id"].as_str().unwrap();
    wire.complete_request(id);
    let mut signed=data;
    signed["auth"]=json!({"stored":true,"username":"fixture-account","playerGamertag":"Fixture player"});
    c.apply_snapshot(&ui,&signed);
    c.response(&ui,&wire,id,true,&signed["auth"],None);
    c.initial(&ui,&wire);
    assert!(!ui.get_booting());
    assert_eq!(ui.get_account_name(),"fixture-account");
    assert!(frames.try_recv().is_err(),"Passive account refresh must only run once");
}

#[test]
fn boot_spinner_is_centered_above_the_loading_label() {
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    ui.set_booting(true);
    ui.set_boot_label("Loading Nexus Launcher".into());
    ui.show().unwrap();
    for (width,height) in [(1431,902),(1000,640)] {
        window.set_size(PhysicalSize::new(width,height));
        clock.set(clock.get()+Duration::from_millis(32));
        slint::platform::update_timers_and_animations();
        let w=width as usize;
        let h=height as usize;
        let mut pixels=vec![Rgb8Pixel::default();w*h];
        assert!(window.draw_if_needed(|renderer|{renderer.render(&mut pixels,w);}));
        let mut spinner=0;
        let mut label=0;
        for (i,p) in pixels.iter().enumerate() {
            let (x,y)=(i%w,i/w);
            if p.g.saturating_sub(p.r)>24 && p.g.saturating_sub(p.b)>24 {
                assert!(x.abs_diff(w/2)<=12 && (h/2-32..h/2+2).contains(&y),"green pixels outside the centered spinner at {x},{y}");
                spinner+=1;
            }
            if x.abs_diff(w/2)<110 && (h/2+2..h/2+33).contains(&y) && p.r>100 && p.r.abs_diff(p.g)<16 && p.g.abs_diff(p.b)<16 {
                label+=1;
            }
        }
        assert!(spinner>12 && label>30,"expected a visible spinner above the centered loading label");
    }
}

#[test]
fn user_report_home_hero_overlay_is_smooth_in_a_short_window() {
    use serde_json::json;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1280,640));
    ui.show().unwrap();
    let geometry=Rc::new(Cell::new((0.0,0.0,0.0,0.0)));
    let published=geometry.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,w,h,enabled|{
        if id==1021 && enabled {published.set((x,y,w,h));}
    });
    let mut c=Controller::new(crate::i18n::Lang::new("en"));
    c.page="home".into();
    c.apply_snapshot(&ui,&json!({"settings":{"firstRunCompleted":true},"auth":{"stored":false},"games":[
        {"id":"fixture-hero","title":"Fixture","lastPlayed":"2026-11-24T10:00:00Z","path":"/inert","installState":"ready"}]}));
    assert!(ui.get_home_has_featured());
    let mut source=slint::SharedPixelBuffer::<Rgb8Pixel>::new(24,16);
    source.make_mut_slice().fill(Rgb8Pixel{r:224,g:208,b:192});
    let mut card=ui.get_home_featured_card();card.art=slint::Image::from_rgb8(source);card.loaded=true;
    ui.set_home_featured_card(card);
    let mut max_dark_jump=0i32;
    for (width,height) in [(1280u32,640u32),(1365,668),(1440,720),(1691,735)] {
        window.set_size(PhysicalSize::new(width,height));
        let mut pixels=vec![Rgb8Pixel::default();(width*height) as usize];
        let mut drawn=false;
        for _ in 0..5 {
            clock.set(clock.get()+Duration::from_millis(35));
            slint::platform::update_timers_and_animations();
            drawn|=window.draw_if_needed(|renderer|{renderer.render(&mut pixels,width as usize);});
        }
        assert!(drawn);
        let (x,y,w,h)=geometry.get();
        assert!(w>=200.0 && h>=200.0 && y+h<height as f32,"{width}x{height}: {x},{y},{w},{h}");
        let column=(x+w-44.0).round() as usize;
        let red=|pos:usize|i32::from(pixels[pos*width as usize+column].r);
        for sample in (y+h*0.38).round() as usize..(y+h*0.90).round() as usize {
            max_dark_jump=max_dark_jump.max(red(sample)-red(sample+1));
        }
    }
    // At this size the fade changes by roughly 1-2 values per row. A full- or
    // half-width strip at a gradient stop must not have a hard dark edge.
    assert!(max_dark_jump<=4,"visible hero seam: dark jump {max_dark_jump}");
}

#[test]
fn detail_hero_art_scrim_has_no_vertical_seam() {
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    ui.set_booting(false);ui.set_page("library".into());ui.set_detail_open(true);ui.set_detail_title("Fixture".into());
    let (w,h,pixels)=crate::images::feather_detail_hero(&(80,24,[221,207,193,255].repeat(80*24)),14).unwrap();
    let image=slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&pixels,w,h);
    ui.set_detail_hero(slint::Image::from_rgba8(image));ui.set_detail_hero_loaded(true);
    let back=Rc::new(Cell::new((0.0,0.0)));let published=back.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,_,_,enabled|{if id==7200 && enabled {published.set((x,y));}});
    window.set_size(PhysicalSize::new(1365,720));ui.show().unwrap();
    for (width,height) in [(1280,640),(1365,720),(1498,742),(1691,755)] {
        window.set_size(PhysicalSize::new(width,height));
        let mut pixels=vec![Rgb8Pixel::default();(width*height) as usize];
        for _ in 0..5 {
            clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();
            window.draw_if_needed(|r|{r.render(&mut pixels,width as usize);});
        }
        let (x,y)=back.get();assert!(x>220. && y>65.);
        let start=x as usize+24;
        let end=width as usize-95;
        for dy in [65,106] {
            let row=y as usize+dy;
            let red=|column:usize| i32::from(pixels[row*width as usize+column].r);
            assert!(red(end)-red(start)>120,"fixture must sample the artwork's dark-to-light fade");
            for col in start..end {assert!((red(col+1)-red(col)).abs()<=4,"visible artwork seam at {width}x{height}, {col},{row}");}
        }
    }
}

#[test]
fn compiled_home_shows_three_played_games_and_account_opens_expanded_profile() {
    use serde_json::json;
    use slint::{Model, LogicalPosition, platform::{PointerEventButton,WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1900,900));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let rects=Rc::new(RefCell::new(Vec::new()));let collected=rects.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|generation,id,layer,x,y,width,height,enabled|collected.borrow_mut().push(FocusRectDto{generation,id,layer,x,y,width,height,enabled}));
    let (wire, requests)=crate::wire::Wire::capturing_for_tests();
    let state=ctrl.clone();let weak=ui.as_weak();ui.on_intent(move|action,target,value|{
        if let Some(ui)=weak.upgrade(){state.borrow_mut().intent(&ui,&wire,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}
    });
    let game=|id:&str,played:Option<&str>|json!({"id":id,"title":id,"lastPlayed":played,"path":"/inert","installState":"ready"});
    let snapshot=|games:Vec<serde_json::Value>|json!({"settings":{"firstRunCompleted":true},"games":games,"auth":{"stored":true,"player":"fixture-xbox","playerGamertag":"Fixture Profile"}});
    let visual=std::env::var_os("NEXUS_RECENT_ART_CAPTURE");
    let mut last=game("last",Some("2026-11-24T08:00:00Z"));
    let (second_name, third_name) = ("Age of Empires II: Definitive Edition", "Sniper Ghost Warrior Contracts 2");
    let hero_ii = "https://store-images.s-microsoft.com/image/apps.40318.13991012152837663.1297136a-f273-41f1-947f-59044c848c55.f4593f31-dd4c-4ede-850a-bed086930be1";
    let hero_sniper = "https://store-images.s-microsoft.com/image/apps.39546.14403486953530579.6bfc3ab0-0fcb-4aba-afa5-8c49b9b8755d.35198801-8741-4302-8e1a-422d0a71aec2";
    if let Some(art) = std::env::var_os("NEXUS_RECENT_ART_PRIMARY") {
        use base64::Engine as _;
        last["title"]=json!("John Carpenter's Toxic Commando - Windows");
        last["heroUrl"]=json!(format!("data:image/jpeg;base64,{}",base64::engine::general_purpose::STANDARD.encode(std::fs::read(art).unwrap())));
    }
    let second=game("second",Some("2026-11-22T08:00:00Z"));let third=game("third",Some("2026-11-20T08:00:00Z"));let fourth=game("fourth",Some("2026-11-18T08:00:00Z"));let unplayed=game("installed-unplayed",None);
    let mut frame=||{
        let size=window.size();let mut pixels=vec![Rgb8Pixel::default();(size.width*size.height) as usize];
        for _ in 0..5 {clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut pixels,size.width as usize);});}
        let mut c=ctrl.borrow_mut();for rect in rects.borrow_mut().drain(..){c.publish_geometry(rect);}c.flush_geometry();
    };
    {let mut c=ctrl.borrow_mut();c.page="home".into();c.implemented.extend(["xbox-social-profile".into(),"xbox-social-people".into()]);c.apply_snapshot(&ui,&snapshot(vec![unplayed.clone(),third,second,last.clone(),fourth]));}frame();
    assert_eq!(ui.get_home_featured_card().key,"last");
    assert_eq!(ui.get_recent_games().iter().map(|row|row.key.to_string()).collect::<Vec<_>>(),vec!["last","second","third"]);
    let geometry=||{let c=ctrl.borrow();[1021,1201,1202].map(|id|c.registry.rect(id).unwrap())};
    let [hero,top,bottom]=geometry();
    let heading=ctrl.borrow().registry.rect(1022).unwrap();
    assert_eq!(ui.get_recent_title(),"Recently played");
    assert!((heading.left-hero.left).abs()<1. && heading.bottom<=hero.top,"Recently played heading must be above the cards: {heading:?}, {hero:?}");
    assert!(hero.right < top.left && top.left == bottom.left && top.bottom < bottom.top);
    assert!((hero.top-top.top).abs()<4. && (hero.bottom-bottom.bottom).abs()<4.);
    assert!((hero.right-hero.left)>1.9*(top.right-top.left));
    let area_left=1900.-(1900.-242.);
    assert!(((hero.left+top.right)/2.-(1900.+area_left)/2.).abs()<4., "The shelf is centered in Home, not the whole window including sidebar");
    ui.set_narrow_page(true);window.set_size(PhysicalSize::new(1040,900));frame();let [hero,top,bottom]=geometry();
    assert!(hero.right<top.left && top.bottom<bottom.top,"Narrow desktop still shows both recent side cards");
    let click=|x,y| { let position=LogicalPosition::new(x,y);ui.window().dispatch_event(WindowEvent::PointerMoved{position});ui.window().dispatch_event(WindowEvent::PointerPressed{position,button:PointerEventButton::Left});ui.window().dispatch_event(WindowEvent::PointerReleased{position,button:PointerEventButton::Left}); };
    click((top.left+top.right)/2.,(top.top+top.bottom)/2.);assert_eq!(ctrl.borrow().detail.id,"second");
    ui.invoke_intent("detail-close".into(),"".into(),"".into());ctrl.borrow_mut().apply_snapshot(&ui,&snapshot(vec![unplayed.clone(),last]));frame();
    assert_eq!(ui.get_recent_games().row_count(),1);assert!(ctrl.borrow().registry.rect(1201).is_none());
    // The real reported case: only one launch stored locally. The Home view
    // must request the signed-in player's history and handle that own reply.
    ctrl.borrow_mut().implemented.push("catalog-search".into());
    let (history_wire, history_requests) = crate::wire::Wire::capturing_for_tests();
    ctrl.borrow_mut().navigate_live(&ui,&history_wire,"home");
    let request = history_requests.try_iter().map(|raw|serde_json::from_slice::<serde_json::Value>(&raw[4..]).unwrap())
        .find(|row|row["method"]=="xbox-social-people" && row["args"]==json!(["games","me"])).unwrap();
    let id = request["id"].as_str().unwrap();history_wire.complete_request(id);
    let duplicate = if visual.is_some() { "John Carpenter's Toxic Commando" } else { "last - Windows" };
    let reply = json!({"items":[{"titleId":"42","name":duplicate,"lastPlayed":"2026-11-23T12:00:00Z"},
        {"titleId":"1864659895","name":third_name,"lastPlayed":"2026-11-20T12:00:00Z"},
        {"titleId":"30","name":second_name,"lastPlayed":"2026-11-22T12:00:00Z"},
        {"titleId":"5","name":"Unplayed on Xbox"}]});
    ctrl.borrow_mut().response(&ui,&history_wire,id,true,&reply,None);frame();
    assert_eq!(ui.get_recent_games().iter().map(|row|row.key.to_string()).collect::<Vec<_>>(),vec!["last","xbox-recent:30","xbox-recent:1864659895"]);
    let [_,top,bottom]=geometry();assert!(top.bottom<bottom.top);
    let art_requests=history_requests.try_iter().map(|raw|serde_json::from_slice::<serde_json::Value>(&raw[4..]).unwrap())
        .filter(|row|row["method"]=="catalog-search").collect::<Vec<_>>();
    assert_eq!(art_requests.len(),2,"Both catalog reads start before either reply");
    for (title_id, hero) in [("1864659895",hero_sniper),("30",hero_ii)] {
        let request=art_requests.iter().find(|row|row["args"]==json!([{"xboxTitleId":title_id}])).unwrap();
        let id=request["id"].as_str().unwrap();history_wire.complete_request(id);
        let result=json!({"xboxTitleId":title_id,"heroUrl":hero});
        ctrl.borrow_mut().response(&ui,&history_wire,id,true,&result,None);
        let c=ctrl.borrow();let game=c.home_recent().into_iter().find(|game|game.id==format!("xbox-recent:{title_id}")).unwrap();
        assert_eq!(c.recent_hero(&game,true).unwrap(),format!("{hero}?w=960"));
        assert_eq!(c.recent_hero(&game,false).unwrap(),format!("{hero}?w=1280"));
    }
    if let Some(path) = visual {
        // Optional actual-CDN scene capture, with inert personal-history fixtures.
        ui.set_narrow_page(false);window.set_size(PhysicalSize::new(1550,900));
        let ready=||ui.get_home_featured_card().loaded && (1..=2).all(|i|ui.get_recent_games().row_data(i).is_some_and(|g|g.loaded && !g.fit));
        let until=std::time::Instant::now()+Duration::from_secs(15);
        while !ready() && std::time::Instant::now()<until {
            ctrl.borrow_mut().poll_artwork(&ui);std::thread::sleep(Duration::from_millis(50));
        }
        assert!(ready(),"All three public images must decode as landscape artwork");
        frame();let shot=ui.window().take_snapshot().unwrap();
        image::RgbaImage::from_raw(shot.width(),shot.height(),shot.as_bytes().to_vec()).unwrap().save(path).unwrap();
    }
    let mut other = snapshot(vec![unplayed]);other["auth"]["player"]=json!("different-account");
    ctrl.borrow_mut().apply_snapshot(&ui,&other);frame();assert!(!ui.get_home_has_featured());
    ctrl.borrow_mut().response(&ui,&history_wire,id,true,&reply,None);frame();assert!(!ui.get_home_has_featured());
    let account=ctrl.borrow().registry.rect(1001).unwrap();click((account.left+account.right)/2.,(account.top+account.bottom)/2.);frame();
    assert!(ui.get_expanded_profile());assert_eq!(ctrl.borrow().page,"home");assert_eq!(ui.get_social_tab(),"profile");
    let events=requests.try_iter().map(|raw|serde_json::from_slice::<serde_json::Value>(&raw[4..]).unwrap()).collect::<Vec<_>>();
    let read=|kind:&str| events.iter().find(|m|m["method"]=="xbox-social-people" && m["args"]==json!([kind,"me"])).unwrap()["id"].as_str().unwrap();
    let (details, games)=(read("profile"),read("games"));
    assert!(ui.get_social_profile_status().contains("Loading Xbox profile"));
    let (fixture_wire, _) = crate::wire::Wire::capturing_for_tests();
    ctrl.borrow_mut().response(&ui,&fixture_wire,details,true,&json!({"xuid":"21","isSelf":true,"gamertag":"Fixture profile","gamerscore":"1811","bio":"Example bio","location":"Prague","counts":{"friends":3,"followers":0,"following":6}}),None);
    ctrl.borrow_mut().response(&ui,&fixture_wire,games,false,&json!(null),None);frame();
    assert_eq!(ui.get_social_profile_bio(),"Example bio");
    assert_eq!(ui.get_social_profile_location(),"Prague");
    assert_eq!(ui.get_social_profile_counts().iter().map(|row|row.value.to_string()).collect::<Vec<_>>(),vec!["3","0","6"]);
    assert!(ui.get_social_profile_games_status().contains("may be private"));
    let retry=ctrl.borrow().registry.rect(9447).expect("Game history retry is visible");
    click((retry.left+retry.right)/2.,(retry.top+retry.bottom)/2.);frame();
    let retry=requests.try_iter().map(|raw|serde_json::from_slice::<serde_json::Value>(&raw[4..]).unwrap())
        .find(|m|m["method"]=="xbox-social-people" && m["args"]==json!(["games","me"])).unwrap();
    ctrl.borrow_mut().response(&ui,&fixture_wire,retry["id"].as_str().unwrap(),true,&json!({"truncated":true,"items":[
        {"titleId":"30","name":"Xbox Game","lastPlayed":"2026-11-22T12:00:00Z","achievementsUnlocked":0,"achievementsTotal":56,"currentGamerscore":0,"totalGamerscore":1000},
        {"titleId":"32","name":"No progress totals","achievementsUnlocked":0,"achievementsTotal":0}]}),None);frame();
    assert!(ui.get_social_profile_games_status().contains("first 2"));
    let model=ui.get_social_profile_games();assert!(model.row_data(0).unwrap().detail.contains("0 / 56 achievements"));
    assert!(model.row_data(0).unwrap().detail.contains("0 / 1000 Gamerscore"));
    assert!(model.row_data(1).unwrap().detail.is_empty());
    assert!(ctrl.borrow().registry.rect(9447).is_none());
    let mut other_store=other.clone();other_store["auth"]["username"]=json!("another-store-same-player");
    ctrl.borrow_mut().apply_snapshot(&ui,&other_store);frame();
    assert_eq!(ui.get_social_profile_counts().row_count(),0);
    assert_eq!(ui.get_social_profile_games().row_count(),0);
    ctrl.borrow_mut().response(&ui,&fixture_wire,details,true,&json!({"xuid":"21","isSelf":true,"gamertag":"Late previous scope","counts":{"friends":999}}),None);
    assert_eq!(ui.get_social_profile_counts().row_count(),0);
    eprintln!("[expanded-profile] profile-details=true zero-valued-counts=true history-retry-actual-click=true real-progress-lines=true absent-totals-hidden=true");
    eprintln!("[home-profile] heading-above-cards=true exact-catalog-hero=true parallel-art-reads=true compact-side-hero=true three-ordered=true centered=true narrow-side-tiles=true exact-card=true no-installed-fallback=true one-local-plus-two-xbox=true account-switch-clears-history=true avatar-opens-own-profile=true");
}

#[test]
fn compiled_settings_saves_parallel_streams_without_resaving_market() {
    use serde_json::{json,Value};
    use slint::{LogicalPosition,platform::{Key,PointerEventButton,WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1440,1050));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    {let mut c=ctrl.borrow_mut();c.page="settings".into();
     c.implemented.extend(["update-settings".into(),crate::domain::wire::SET_STORE_MARKET.into()]);
     c.apply_snapshot(&ui,&json!({"settings":{"firstRunCompleted":true,"market":"CZ","parallelDownloads":4},"editableSettings":["parallelDownloads"]}));}
    let hits=Rc::new(RefCell::new(std::collections::BTreeMap::new()));let observed=hits.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,w,h,enabled|{
         if matches!(id,6160|6161|6162|6173|6180) && enabled { observed.borrow_mut().insert(id,(x+w/2.,y+h/2.)); }
    });
    let (wire, frames)=crate::wire::Wire::capturing_for_tests();
    let c=ctrl.clone();let weak=ui.as_weak();let w=wire.clone();ui.on_intent(move|action,target,value|{
        if let Some(ui)=weak.upgrade(){c.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}
    });
    let mut pixels=vec![Rgb8Pixel::default();1440*1050];
    let mut draw=||{for _ in 0..6 {
        clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();
        window.draw_if_needed(|renderer| {renderer.render(&mut pixels,1440);});
    }};
    ctrl.borrow_mut().paint(&ui);draw();
    assert!(ui.get_settings_market_only());assert!(ui.get_settings_parallel_supported());
     let (x,y)=hits.borrow()[&6173];
    let wheel=LogicalPosition::new(x,650.);
    ui.window().dispatch_event(WindowEvent::PointerMoved{position:wheel});
     ui.window().dispatch_event(WindowEvent::PointerScrolled{position:wheel,delta_x:0.,delta_y:475.-y});draw();
     let click=|(x,y)|{assert!((80.0..1000.0).contains(&y),"control y={y}");let position=LogicalPosition::new(x,y);
        ui.window().dispatch_event(WindowEvent::PointerMoved{position});
        ui.window().dispatch_event(WindowEvent::PointerPressed{position,button:PointerEventButton::Left});
        ui.window().dispatch_event(WindowEvent::PointerReleased{position,button:PointerEventButton::Left});};
    let type_key=|text:slint::SharedString|{
      ui.window().dispatch_event(WindowEvent::KeyPressed{text:text.clone()});ui.window().dispatch_event(WindowEvent::KeyReleased{text});};
    let keyboard_offer=Rc::new(Cell::new(None));let capture=keyboard_offer.clone();
    ui.global::<crate::generated::Focus>().on_keyboard_offer(move|token,id,_,_,_,_,mode|capture.set(Some((token,id,mode))));
    let field=hits.borrow()[&6173];click(field);draw();assert!(keyboard_offer.get().is_none());
    ui.global::<crate::generated::Focus>().set_keyboard_probe(1);draw();assert_eq!(keyboard_offer.get(),Some((1,6173,3)));
    type_key(Key::Backspace.into());type_key("1".into());type_key("7".into());draw();
    assert_eq!(ui.get_settings_parallel(),"17");assert!(!ui.get_settings_parallel_valid());assert!(!ui.get_settings_market_save_enabled());
    assert!(frames.try_recv().is_err());
    type_key(Key::Backspace.into());type_key(Key::Backspace.into());type_key("9".into());draw();
    assert_eq!(ui.get_settings_parallel(),"9");assert!(ui.get_settings_market_save_enabled());
    let save=hits.borrow()[&6180];click(save);draw();
    let frame:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(frame["method"],"update-settings");assert_eq!(frame["args"],json!([{"parallelDownloads":9}]));
    assert!(frames.try_recv().is_err());
    let id=frame["id"].as_str().unwrap();wire.complete_request(id);
    ctrl.borrow_mut().response(&ui,&wire,id,true,&json!({"firstRunCompleted":true,"market":"CZ","parallelDownloads":9}),None);
    draw();assert!(!ui.get_settings_market_save_enabled());assert_eq!(ui.get_settings_parallel(),"9");
    eprintln!("[stream-settings] actual-text-entry=true invalid-value-disabled=true exact-save-click=true market-preserved=true");
    let active=json!({"settings":{"firstRunCompleted":true,"market":"CZ","parallelDownloads":9,"downloadLimitMiB":0},
        "editableSettings":["parallelDownloads","downloadLimitMiB"],"downloadBandwidth":{"available":true},
        "downloads":[{"id":"inert","title":"Inert transfer","status":"running"}]});
    ctrl.borrow_mut().apply_snapshot(&ui,&active);draw();assert!(!ui.get_settings_bandwidth_disabled());
     assert!(!hits.borrow().contains_key(&6160));
     let (x,y)=hits.borrow()[&6162];
    let wheel=LogicalPosition::new(x,650.);
    ui.window().dispatch_event(WindowEvent::PointerMoved{position:wheel});
     ui.window().dispatch_event(WindowEvent::PointerScrolled{position:wheel,delta_x:0.,delta_y:510.-y});draw();
     let bandwidth_switch=hits.borrow()[&6162];click(bandwidth_switch);draw();
    let field=hits.borrow()[&6160];click(field);type_key(Key::Backspace.into());
    for ch in ["2",".","2","5"] {type_key(ch.into());}draw();
    assert_eq!(ui.get_settings_bandwidth_limit(),"2.25");assert!(ui.get_settings_bandwidth_can_save());
    let save=hits.borrow()[&6161];click(save);draw();
    let request:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
     assert_eq!(request["method"],"update-settings");assert_eq!(request["args"],json!([{"downloadLimitMiB":2.25}]));
     assert!(ui.get_settings_bandwidth_pending());
     assert!(frames.try_recv().is_err());
     let id=request["id"].as_str().unwrap();wire.complete_request(id);
     ctrl.borrow_mut().response(&ui,&wire,id,true,&json!({"firstRunCompleted":true,"market":"CZ","parallelDownloads":9,"downloadLimitMiB":2.25}),None);
     draw();assert!(ui.get_settings_bandwidth_active());
     let bandwidth_switch=hits.borrow()[&6162];click(bandwidth_switch);draw();
     let clear:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
     assert_eq!(clear["method"],"update-settings");assert_eq!(clear["args"],json!([{"downloadLimitMiB":0.0}]));
    eprintln!("[bandwidth-settings] actual-decimal-and-save-click=true save-available-during-running-transfer=true");
}

#[test]
fn compiled_install_queue_shortcut_shows_live_progress_and_fifo_hover() {
    use serde_json::json;
    use slint::{ComponentHandle, LogicalPosition, Model, platform::{PointerEventButton, WindowEvent}};
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform { window: window.clone(), clock: clock.clone() })).unwrap();
    let ui = crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1280, 760));
    ui.show().unwrap();
    let ctrl = Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let (wire, requests) = crate::wire::Wire::capturing_for_tests();
    let (capture, weak, wire) = (ctrl.clone(), ui.as_weak(), wire.clone());
    ui.on_intent(move |action, target, value| {
        if let Some(ui) = weak.upgrade() {
            capture.borrow_mut().intent(&ui, &wire, "fixture", &crate::domain::connection::Connection::Ready, &action, &target, &value);
        }
    });
    let mut state = json!({"settings":{"firstRunCompleted":true}, "downloads":[
        {"id":"paused", "title":"Another paused download", "status":"paused", "progress":15},
        {"id":"running", "title":"Avowed Standard Edition", "status":"running", "progress":2, "downloadedBytes":1288490189u64, "totalBytes":72799695667u64},
        {"id":"last", "title":"Last in queue", "status":"queued", "progress":99},
        {"id":"next", "title":"FAR CRY 4", "status":"queued"},
        {"id":"finished", "title":"Completed game", "status":"complete", "progress":100}
    ]});
    ctrl.borrow_mut().apply_snapshot(&ui, &state);
    let frame = || {
        clock.set(clock.get() + Duration::from_millis(80));
        slint::platform::update_timers_and_animations();
    };
    let hover = |x, y| { ui.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(x, y) }); frame(); };
    frame();
    assert_eq!(ui.get_queue_detail(), "Avowed Standard Edition");
    assert_eq!(ui.get_queue_head().marker, "2%");
    assert_eq!(ui.get_queue_head().progress, 2.0);
    assert!(!ui.get_queue_head().cover_loaded, "progress must also work without cover art");
    assert_eq!(ui.get_queue_preview_count(), 4);
    assert_eq!(ui.get_queue_preview_rows().iter().map(|r| r.title.to_string()).collect::<Vec<_>>(),
        ["Avowed Standard Edition", "Another paused download", "FAR CRY 4", "Last in queue"]);
    let waiting = ui.get_queue_preview_rows().row_data(2).unwrap();
    assert_eq!(waiting.detail, "Waiting to start");
    assert_eq!(waiting.marker, "Queued");
    assert_eq!(ui.get_queue_preview_rows().row_data(3).unwrap().progress, 0.0);
    assert!(!ui.get_queue_preview_visible());
    hover(98., 715.);
    assert!(ui.get_queue_preview_visible());
    assert!(ui.get_queue_head().detail.contains("1.2 GiB / 67.8 GiB"));
    if let Some(path) = std::env::var_os("NEXUS_QUEUE_HOVER_CAPTURE") {
        let pixels = ui.window().take_snapshot().unwrap();
        image::RgbaImage::from_raw(pixels.width(), pixels.height(), pixels.as_bytes().to_vec()).unwrap().save(path).unwrap();
    }
    state["downloads"][1]["progress"] = json!(42);
    ctrl.borrow_mut().apply_snapshot(&ui, &state);
    frame();
    assert!(ui.get_queue_preview_visible());
    assert_eq!(ui.get_queue_preview_rows().row_data(0).unwrap().marker, "42%");
    ui.set_notifications_open(true);
    assert!(!ui.get_queue_preview_visible());
    ui.set_notifications_open(false);
    hover(600., 715.);
    assert!(!ui.get_queue_preview_visible());
    hover(98., 715.);
    let position = LogicalPosition::new(98., 715.);
    ui.window().dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    ui.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    frame();
    assert_eq!(ui.get_page(), "downloads");
    assert!(!ui.get_queue_preview_visible());
    assert!(requests.try_recv().is_err(), "hover and navigation never control a transfer");
    window.set_size(PhysicalSize::new(850, 560));
    ui.set_narrow_sidebar(true);
    hover(200., 530.);
    hover(43., 520.);
    assert!(ui.get_queue_preview_visible());
    state["downloads"] = json!([]);
    ctrl.borrow_mut().apply_snapshot(&ui, &state);
    frame();
    assert!(!ui.get_queue_preview_visible());
    assert_eq!(ui.get_queue_title(), "Install Queue");
}

#[test]
fn compiled_install_queue_card_spacing_and_clear_finished() {
    use serde_json::{json, Value};
    use slint::{ComponentHandle, LogicalPosition, Model, platform::{PointerEventButton, WindowEvent}};
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform { window: window.clone(), clock: clock.clone() })).unwrap();
    let ui = crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1280, 760));
    ui.show().unwrap();
    let ctrl = Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let (wire, requests) = crate::wire::Wire::capturing_for_tests();
    let rects = Rc::new(RefCell::new(Vec::<FocusRectDto>::new()));
    let geometry = rects.clone();
    ui.global::<crate::generated::Focus>().on_publish(move |generation,id,layer,x,y,width,height,enabled| {
        geometry.borrow_mut().push(FocusRectDto { generation,id,layer,x,y,width,height,enabled });
    });
    let (capture, weak, channel) = (ctrl.clone(), ui.as_weak(), wire.clone());
    ui.on_intent(move |action,target,value| {
        if let Some(ui) = weak.upgrade() {
            capture.borrow_mut().intent(&ui, &channel, "fixture", &crate::domain::connection::Connection::Ready, &action, &target, &value);
        }
    });
    let frame = || {
        let size = ui.window().size();
        let mut buffer = vec![Rgb8Pixel::default(); size.width as usize * size.height as usize];
        for _ in 0..5 {
            clock.set(clock.get() + Duration::from_millis(30));
            slint::platform::update_timers_and_animations();
            window.draw_if_needed(|r| { r.render(&mut buffer, size.width as usize); });
        }
        let mut c = ctrl.borrow_mut();
        for rect in rects.borrow_mut().drain(..) { c.publish_geometry(rect); }
        c.flush_geometry();
    };
    let mut snapshot = json!({"ownedInstallActive":true,"settings":{"firstRunCompleted":true},"downloads":[
        {"id":"transfer","productId":"AAA000000001","destination":"/fixture/Avowed","title":"Avowed Standard Edition",
         "status":"running","phase":"downloading","progress":76,"canPause":true,"canCancel":true,"downloadedBytes":19_590_000_000u64,
         "totalBytes":25_500_000_000u64,"transferRate":"21.60 MiB/s"},
        {"id":"finished","productId":"AAA000000002","title":"Completed game","status":"complete","progress":100}
    ]});
    {
        let mut c = ctrl.borrow_mut();
        c.page = "downloads".into();
        c.implemented.extend(["start-install", "pause-download", "cancel-download", "download-folder", "clear-finished-downloads"].map(str::to_owned));
        c.apply_snapshot(&ui, &snapshot);
    }
    frame();
    assert!(ui.get_queue_show_clear() && !ui.get_queue_clear_enabled());
    let row = ui.get_queue_rows().row_data(0).unwrap();
    let bounds = |id| ctrl.borrow().registry.rect(id).unwrap_or_else(|| panic!("No rendered button {id}"));
    let check_layout = |stacked: bool, tag: &str, card_right: f32| {
        let pause = bounds(row.pause_id);
        let folder = bounds(row.folder_id);
        let cancel = bounds(row.cancel_id);
        assert!((cancel.left - pause.right - 8.).abs() < 1.);
        // The collapsed log is pointer-clickable, but is not in this focus
        // registry without log content. Measure its 44px slot and both gaps.
        assert!((folder.left - cancel.right - 60.).abs() < 1.);
        assert!((card_right - folder.right - 17.).abs() < 1., "folder is inset from the card edge");
        let pixels = ui.window().take_snapshot().unwrap();
        let w = pixels.width() as usize;
        let track_color = [0x3b, 0x3f, 0x44, 0xff];
        let progress_color = [0x52, 0x9b, 0x48, 0xff];
        let y_range = if stacked { (pause.top as usize).saturating_sub(110)..pause.top as usize }
                      else { pause.top as usize..pause.top as usize + 85 };
        let end = y_range.filter_map(|y| {
            let scan = &pixels.as_bytes()[y*w*4..(y+1)*w*4];
            scan.chunks_exact(4).any(|p| p == progress_color).then(|| scan.chunks_exact(4).rposition(|p| p == track_color)).flatten()
        }).max().expect("the 76% progress track must be drawn");
        if stacked { assert!((end as f32 - folder.right).abs() < 4.); }
        else { assert!((pause.left - end as f32 - 13.).abs() < 4., "progress must not touch the pause button"); }
        if let Some(base) = std::env::var_os("NEXUS_QUEUE_CARD_CAPTURE_DIR") {
            image::RgbaImage::from_raw(pixels.width(), pixels.height(), pixels.as_bytes().to_vec()).unwrap()
                .save(std::path::PathBuf::from(base).join(format!("queue-{tag}.png"))).unwrap();
        }
    };
    check_layout(false, "wide", 1242.);
    window.set_size(PhysicalSize::new(520, 680));
    ui.set_narrow_page(true); ui.set_narrow_sidebar(true);
    frame();
    check_layout(true, "narrow", 500.);
    snapshot["ownedInstallActive"] = false.into();
    snapshot["downloads"][0]["status"] = "paused".into();
    snapshot["downloads"][0]["recovered"] = true.into();
    ctrl.borrow_mut().apply_snapshot(&ui, &snapshot);
    frame();
    assert!(ui.get_queue_clear_enabled());
    let click = |position: LogicalPosition| {
        for event in [WindowEvent::PointerMoved { position }, WindowEvent::PointerPressed { position, button: PointerEventButton::Left }, WindowEvent::PointerReleased { position, button: PointerEventButton::Left }] {
            ui.window().dispatch_event(event);
        }
    };
    let button = bounds(5099);
    let clear = LogicalPosition::new((button.left+button.right)/2., (button.top+button.bottom)/2.);
    click(clear);
    frame();
    let sent: Value = serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(sent["method"], "clear-finished-downloads");
    assert_eq!(sent["args"], json!([]));
    assert!(!ui.get_queue_clear_enabled());
    let id = sent["id"].as_str().unwrap(); wire.complete_request(id);
    ctrl.borrow_mut().response(&ui, &wire, id, true, &json!({"removed":1,"keptFiles":true}), None);
    snapshot["downloads"].as_array_mut().unwrap().pop();
    ctrl.borrow_mut().apply_snapshot(&ui, &snapshot);
    frame();
    assert!(ui.get_queue_show_clear() && !ui.get_queue_clear_enabled());
    click(clear);
    assert!(requests.try_recv().is_err());
    assert_eq!(ui.get_queue_rows().row_data(0).unwrap().id, "transfer");
}

#[test]
fn compiled_download_progress_preserves_pressed_settings_and_pause() {
    use serde_json::json;
    use slint::{LogicalPosition, Model, platform::{PointerEventButton::Left, WindowEvent}};

    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1280,760));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let rects=Rc::new(RefCell::new(Vec::new()));let out=rects.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|generation,id,layer,x,y,width,height,enabled|{out.borrow_mut().push(FocusRectDto{generation,id,layer,x,y,width,height,enabled});});
    let c=ctrl.clone();let channel=wire.clone();let weak=ui.as_weak();
    ui.on_intent(move|action,target,value|{if let Some(ui)=weak.upgrade(){c.borrow_mut().intent(&ui,&channel,"queue-progress-fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}});
    let mut buffer=vec![Rgb8Pixel::default();1280*760];
    let mut draw=||{
        for _ in 0..4{clock.set(clock.get()+Duration::from_millis(25));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut buffer,1280);});}
        let mut c=ctrl.borrow_mut();for rect in rects.borrow_mut().drain(..){c.publish_geometry(rect);}c.flush_geometry();
    };
    let position=|id|{let r=ctrl.borrow().registry.rect(id).unwrap_or_else(||panic!("Control {id} not rendered"));LogicalPosition::new((r.left+r.right)/2.,(r.top+r.bottom)/2.)};
    let press=|position|{ui.window().dispatch_event(WindowEvent::PointerMoved{position});ui.window().dispatch_event(WindowEvent::PointerPressed{position,button:Left});};
    let release=|position|ui.window().dispatch_event(WindowEvent::PointerReleased{position,button:Left});
    let mut snapshot=json!({"ownedInstallActive":true,"settings":{"firstRunCompleted":true},"downloads":[
        {"id":"first","title":"Inert game","productId":"AAA000000001","status":"running","phase":"downloading","progress":10,"downloadedBytes":100_000,"totalBytes":1_000_000,"canPause":true},
        {"id":"second","title":"Other game","productId":"AAA000000002","status":"running","phase":"downloading","progress":15,"downloadedBytes":150_000,"totalBytes":1_000_000,"canPause":true}
    ]});
    {let mut c=ctrl.borrow_mut();c.implemented.push("pause-download".into());c.page="downloads".into();c.apply_snapshot(&ui,&snapshot);}
    draw();assert!(ui.get_queue_rows().row_data(0).unwrap().pause_enabled);
    let update=|snapshot:&mut serde_json::Value,progress|{snapshot["downloads"][0]["progress"]=json!(progress);snapshot["downloads"][0]["downloadedBytes"]=json!(progress*10_000);ctrl.borrow_mut().apply_snapshot(&ui,snapshot);};
    let settings=position(1104);press(settings);
    for progress in [11,12]{update(&mut snapshot,progress);draw();}release(settings);
    let settings_worked=ctrl.borrow().page=="settings";
    ctrl.borrow_mut().intent(&ui,&wire,"queue-progress-fixture",&crate::domain::connection::Connection::Ready,"navigate","downloads","");
    while frames.try_recv().is_ok(){}
    update(&mut snapshot,13);draw();
    let pause=position(5100);press(pause);
    snapshot["downloads"].as_array_mut().unwrap().swap(0,1);
    ctrl.borrow_mut().apply_snapshot(&ui,&snapshot);draw();release(pause);
    assert!(frames.try_recv().is_err(),"A click must not retarget to a different transfer after reordering");
    snapshot["downloads"].as_array_mut().unwrap().swap(0,1);
    ctrl.borrow_mut().apply_snapshot(&ui,&snapshot);draw();
    let pause=position(5100);press(pause);
    for progress in [14,15]{update(&mut snapshot,progress);draw();}release(pause);
    let command=frames.try_recv().ok().map(|frame|serde_json::from_slice::<serde_json::Value>(&frame[4..]).unwrap());
    assert_eq!(ui.get_queue_rows().row_data(0).unwrap().progress,15.);
    assert!(settings_worked && command.as_ref().is_some_and(|c|c["method"]=="pause-download"&&c["args"]==json!(["first"])),
        "progress interrupted input: Settings={settings_worked}, Pause={command:?}");
    assert!(frames.try_recv().is_err());
    ui.hide().unwrap();
}

#[test]
fn compiled_background_repaint_preserves_only_the_pressed_target() {
    use crate::{controller::{MenuItemSpec,MenuState}, domain::connection::Connection::Ready};
    use serde_json::json;
    use slint::{LogicalPosition,Model,platform::{PointerEventButton::Left,WindowEvent}};

    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1280,800));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let rects=Rc::new(RefCell::new(Vec::new()));let out=rects.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|generation,id,layer,x,y,width,height,enabled|{out.borrow_mut().push(FocusRectDto{generation,id,layer,x,y,width,height,enabled});});
    let c=ctrl.clone();let channel=wire.clone();let weak=ui.as_weak();
    ui.on_intent(move|action,target,value|{if let Some(ui)=weak.upgrade(){c.borrow_mut().intent(&ui,&channel,"repaint-fixture",&Ready,&action,&target,&value);}});
    let intent=|action,target,value|ctrl.borrow_mut().intent(&ui,&wire,"repaint-fixture",&Ready,action,target,value);
    let mut buffer=vec![Rgb8Pixel::default();1280*800];
    let mut draw=||{
        for _ in 0..4{clock.set(clock.get()+Duration::from_millis(25));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut buffer,1280);});}
        let mut c=ctrl.borrow_mut();for rect in rects.borrow_mut().drain(..){c.publish_geometry(rect);}c.flush_geometry();
    };
    let press_at=|position|{
        ui.window().dispatch_event(WindowEvent::PointerMoved{position});
        ui.window().dispatch_event(WindowEvent::PointerPressed{position,button:Left});position
    };
    let press=|id|{
        let r=ctrl.borrow().registry.rect(id).unwrap_or_else(||panic!("Control {id} not rendered"));
        press_at(LogicalPosition::new((r.left+r.right)/2.,(r.top+r.bottom)/2.))
    };
    let release=|position|ui.window().dispatch_event(WindowEvent::PointerReleased{position,button:Left});
    let mut state=json!({"settings":{"firstRunCompleted":true},"auth":{"player":"repaint-inert"},"downloads":[
        {"id":"other-transfer","status":"running","progress":10}],"games":[
        {"id":"alpha","title":"Fixture Alpha","installState":"ready","path":"/inert/alpha"},
        {"id":"beta","title":"Fixture Beta","installState":"ready","path":"/inert/beta"}],
        "gameUpdates":{"alpha":{"available":true,"latestVersion":"2"}}});
    let tick=|state:&mut serde_json::Value,p|{state["downloads"][0]["progress"]=json!(p);ctrl.borrow_mut().apply_snapshot(&ui,state);};
    tick(&mut state,10);
    intent("search-edit","","Fixture");draw();
    assert_eq!(ui.get_search_results().row_data(0).unwrap().id,"alpha");
    let hit=press(14100);state["games"].as_array_mut().unwrap().swap(0,1);tick(&mut state,11);draw();release(hit);
    assert!(!ctrl.borrow().detail.open,"A displaced search result must not open another game");
    assert_eq!(ui.get_search_results().row_data(0).unwrap().id,"beta");
    let hit=press(14100);tick(&mut state,12);draw();release(hit);
    assert_eq!(ctrl.borrow().detail.id,"beta","A repaint must not drop the same search result");

    intent("detail-close","","");
    {let mut c=ctrl.borrow_mut();c.implemented.extend(["check-game-updates".into(),"xbox-social-inbox".into()]);
        c.notifications.inbox=Some(crate::domain::json::Json::from_value(&json!([])));}
    intent("notifications-toggle","","");draw();
    assert!(ui.get_notifications_open());assert_eq!(ui.get_notices().row_count(),1);
    let notice=LogicalPosition::new(if ui.get_narrow_sidebar(){170.}else{330.},150.);
    let hit=press_at(notice);state["gameUpdates"]=json!({"beta":{"available":true,"latestVersion":"3"}});tick(&mut state,13);draw();release(hit);
    assert!(ui.get_notifications_open());assert!(!ctrl.borrow().detail.open,"A replacement notice must not be opened or read");
    assert_eq!(ui.get_unread_count(),1);
    let hit=press_at(notice);tick(&mut state,14);draw();release(hit);
    assert_eq!(ctrl.borrow().detail.id,"beta");assert!(!ui.get_notifications_open());

    intent("detail-close","","");intent("social-toggle","","");draw();
    let hit=press(9502);tick(&mut state,15);draw();release(hit);
    assert_eq!(ui.get_social_tab(),"chats","A progress snapshot must not swallow a tab click");

    intent("social-close","","");intent("navigate","library","");
    {let mut c=ctrl.borrow_mut();c.implemented.extend(["game-folder".into(),"save-folder".into()]);
        c.menu=Some(MenuState{game_id:"beta".into(),social_owner:None,x:500.,y:250.,items:vec![MenuItemSpec{action:"browse".into(),label:"Browse game files".into(),enabled:true,danger:false,focus_id:7500}]});c.paint(&ui);}
    draw();while frames.try_recv().is_ok(){}
    let old_key=ui.get_menu_items().row_data(0).unwrap().key;
    let hit=press(7500);
    {let mut c=ctrl.borrow_mut();let item=&mut c.menu.as_mut().unwrap().items[0];item.action="browse-saves".into();item.label="Browse save files".into();c.paint(&ui);}
    draw();release(hit);
    intent("menu-pick",&old_key,"0");
    assert!(frames.try_recv().is_err(),"A stale menu index or press must never dispatch the new action");
    assert!(ui.get_menu_open());
    let hit=press(7500);tick(&mut state,16);draw();release(hit);
    let raw=frames.try_recv().expect("Same menu item remains clickable through progress updates");
    let request:serde_json::Value=serde_json::from_slice(&raw[4..]).unwrap();
    assert_eq!(request["method"],"save-folder");assert_eq!(request["args"],json!(["beta"]));
    assert!(frames.try_recv().is_err());

    intent("navigate","home","");
    state["games"][0]["lastPlayedAt"]="2026-12-01T10:00:00Z".into();tick(&mut state,17);draw();
    assert_eq!(ui.get_home_featured_card().key,"beta");
    let spotlight=ui.get_home_spotlight_action().row_data(0).unwrap();
    let hit=press(1021);state["games"][1]["lastPlayedAt"]="2026-12-02T10:00:00Z".into();tick(&mut state,18);draw();release(hit);
    intent("home-featured-open",&spotlight,"");intent("home-primary",&spotlight,"");
    assert_eq!(ui.get_home_featured_card().key,"alpha");assert!(!ctrl.borrow().detail.open);
    let hit=press(1021);tick(&mut state,19);draw();release(hit);
    assert_eq!(ctrl.borrow().detail.id,"alpha");ui.hide().unwrap();
}

#[test]
fn compiled_waiting_install_can_cancel_only_the_selected_queue_entry() {
    use serde_json::{json,Value};
    use slint::{ComponentHandle,LogicalPosition,Model,platform::{PointerEventButton,WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1440,950));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let state=json!({"settings":{"firstRunCompleted":true},"downloads":[
        {"id":"active-task","productId":"AAA000000001","title":"Current game","status":"running","canCancel":true},
        {"id":"waiting-task","productId":"AAA000000002","title":"Waiting game","status":"queued","waiting":true,"canCancel":true},
        {"id":"other-task","productId":"AAA000000003","title":"Other waiting game","status":"queued","waiting":true,"canCancel":true}
    ]});
    let positions=Rc::new(RefCell::new(Vec::<FocusRectDto>::new()));let capture=positions.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|generation,id,layer,x,y,width,height,enabled|capture.borrow_mut().push(FocusRectDto{generation,id,layer,x,y,width,height,enabled}));
    let (wire, requests)=crate::wire::Wire::capturing_for_tests();
    let c=ctrl.clone();let w=wire.clone();let weak=ui.as_weak();ui.on_intent(move|action,target,value|{
        if let Some(ui)=weak.upgrade(){c.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}
    });
    {let mut c=ctrl.borrow_mut();c.page="downloads".into();c.implemented.extend(["cancel-download".into(),"pause-download".into()]);c.apply_snapshot(&ui,&state);}
    let mut pixels=vec![Rgb8Pixel::default();1440*950];
    let mut draw=||{for _ in 0..6 {clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut pixels,1440);});}
        let mut c=ctrl.borrow_mut();for rect in positions.borrow_mut().drain(..){c.publish_geometry(rect);}c.flush_geometry();};
    let click=|id|{let rect=ctrl.borrow().registry.rect(id).unwrap_or_else(||panic!("Missing live control {id}"));let position=LogicalPosition::new((rect.left+rect.right)/2.,(rect.top+rect.bottom)/2.);
        for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}]{ui.window().dispatch_event(event);}};
    draw();
    let target=ui.get_queue_rows().iter().find(|row|row.id=="waiting-task").unwrap();
    assert!(target.show_cancel && !target.show_pause);
    click(target.cancel_id);draw();
    assert!(ui.get_dialog_detail().contains("No files have been downloaded"));
    click(8830);draw();
    let request:Value=serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"cancel-download");assert_eq!(request["args"],json!(["waiting-task","keep"]));
    assert!(requests.try_recv().is_err());
    let id=request["id"].as_str().unwrap();wire.complete_request(id);
    ctrl.borrow_mut().response(&ui,&wire,id,true,&json!({"cancelled":true,"keptFiles":true}),None);
    assert!(!ui.get_dialog_open());
    eprintln!("[waiting-install] actual-cancel=true exact-row=true keep-only=true no-pause-until-start=true");
    let mut reopened=state.clone();reopened["downloads"][1]["status"]="paused".into();
    reopened["downloads"][1]["recovered"]=true.into();reopened["downloads"][1]["canResumeRecovered"]=true.into();
    ctrl.borrow_mut().implemented.push("resume-download".into());
    ctrl.borrow_mut().apply_snapshot(&ui,&reopened);draw();
    let target=ui.get_queue_rows().iter().find(|row|row.id=="waiting-task").unwrap();
    assert!(target.paused && target.show_pause && target.pause_enabled);
    click(target.pause_id);draw();
    let request:Value=serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"resume-download");assert_eq!(request["args"],json!(["waiting-task"]));
    assert!(requests.try_recv().is_err());
    eprintln!("[waiting-restart-ui] actual-resume-click=true exact-row=true");
    let id=request["id"].as_str().unwrap();wire.complete_request(id);
    ctrl.borrow_mut().response(&ui,&wire,id,true,&json!({"accepted":true,"recovery":true,"queued":true}),None);
    let mut queued=state.clone();queued["downloads"][1]["queuedRecovery"]=true.into();
    queued["downloads"][1]["destination"]="/inert/checkpoint".into();
    ctrl.borrow_mut().apply_snapshot(&ui,&queued);draw();
    let target=ui.get_queue_rows().iter().find(|row|row.id=="waiting-task").unwrap();
    click(target.cancel_id);draw();assert!(ui.get_dialog_detail().contains("leave this download paused"));
    let mut started=queued.clone();started["downloads"][1]["queuedRecovery"]=false.into();started["downloads"][1]["status"]="running".into();
    ctrl.borrow_mut().apply_snapshot(&ui,&started);draw();click(8830);draw();
    assert!(requests.try_recv().is_err(),"A stale dialog cannot cancel the newly running transfer");
    ctrl.borrow_mut().apply_snapshot(&ui,&queued);draw();
    let target=ui.get_queue_rows().iter().find(|row|row.id=="waiting-task").unwrap();click(target.cancel_id);draw();click(8830);draw();
    let request:Value=serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"cancel-download");assert_eq!(request["args"],json!(["waiting-task","keep","queued-resume"]));
    eprintln!("[queued-checkpoint-ui] actual-scoped-cancel=true stale-confirm-did-not-cancel-active=true");
    let id=request["id"].as_str().unwrap();wire.complete_request(id);
    ctrl.borrow_mut().response(&ui,&wire,id,true,&json!({"cancelled":true,"keptFiles":true}),None);
    let history=json!({"settings":{"firstRunCompleted":true},"downloads":[
        {"id":"waiting-task","productId":"AAA000000002","title":"Cancelled before start","status":"cancelled","preTransferHistory":true},
        {"id":"other-task","productId":"AAA000000003","title":"Failed before start","status":"failed","preTransferHistory":true}
    ]});
    {let mut c=ctrl.borrow_mut();c.implemented.extend(["remove-download".into(),"clear-finished-downloads".into()]);c.apply_snapshot(&ui,&history);}
    draw();let row=ui.get_queue_rows().iter().find(|row|row.id=="waiting-task").unwrap();
    assert!(row.show_remove && !row.show_cancel && !row.show_pause);
    click(row.remove_id);draw();
    let request:Value=serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"remove-download");assert_eq!(request["args"],json!(["waiting-task"]));
    let id=request["id"].as_str().unwrap();wire.complete_request(id);
    ctrl.borrow_mut().response(&ui,&wire,id,true,&json!({"removed":1,"keptFiles":true}),None);
    draw();click(5099);draw();
    let request:Value=serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"clear-finished-downloads");assert_eq!(request["args"],json!([]));
    assert!(requests.try_recv().is_err());
    eprintln!("[waiting-history-ui] restored-history-remains-removable=true actual-clear-finished=true");
}

#[test]
fn compiled_dlc_waits_for_owned_transfer_and_never_retries_closed_or_changed_selection() {
    use serde_json::{json,Value};
    use slint::Model;
    use crate::core_game_content::{INSTALL_ACTIVE,TRANSFER_BUSY};
    use crate::domain::connection::Connection;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1440,950));ui.show().unwrap();
    let mut ctrl=Controller::new(crate::i18n::Lang::new("en"));
    ctrl.implemented.extend(["game-content".into(),"account-library".into()]);
    let (wire,requests)=crate::wire::Wire::capturing_for_tests();
    let state=|active:bool,account:&str,path:&str|json!({(INSTALL_ACTIVE):active,"settings":{"firstRunCompleted":true,"market":"CZ"},
        "auth":{"stored":true,"username":account},"credentialStore":{"provider":"portable"},
        "games":[{"id":"inert-parent","title":"Fixture","storeId":"AAA000000001","installState":"ready","path":path}],
        "downloads":[{"id":"other","status":"paused","recovered":true}]});
    let take=||->String{let msg:Value=serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap();
        assert_eq!(msg["method"],"game-content");assert_eq!(msg["args"],json!(["inert-parent"]));msg["id"].as_str().unwrap().into()};
    let intent=|ctrl:&mut Controller,action:&str|ctrl.intent(&ui,&wire,"fixture",&Connection::Ready,action,"inert-parent","");
    let busy=|ctrl:&mut Controller,id:&str|{
        wire.complete_request(id);
        ctrl.response(&ui,&wire,id,false,&Value::Null,Some(&json!({"code":TRANSFER_BUSY,"message":"Transfer is active"})));
    };
    ctrl.apply_snapshot(&ui,&state(true,"test","/inert"));
    intent(&mut ctrl,"content-open");let first=take();busy(&mut ctrl,&first);
    assert!(ui.get_content_loading());assert!(ui.get_content_loading_label().contains("Waiting for the active transfer"));assert!(ui.get_content_error().is_empty());
    intent(&mut ctrl,"content-refresh");ctrl.advance_content(&ui,&wire);assert!(requests.try_recv().is_err());
    ctrl.apply_snapshot(&ui,&state(false,"test","/inert"));
    ctrl.advance_content(&ui,&wire);let retry=take();assert_ne!(retry,first);
    ctrl.advance_content(&ui,&wire);assert!(requests.try_recv().is_err());
    wire.complete_request(&retry);
    ctrl.response(&ui,&wire,&retry,true,&json!({"gameId":"inert-parent","items":[{"title":"Fixture DLC","productId":"AAA000000002","status":"installed"}]}),None);
    assert!(ui.get_content_open());assert!(!ui.get_content_loading());assert_eq!(ui.get_content_items().row_count(),1);
    for (reason,account,path) in [("close","test","/inert"),("account","new-account","/inert"),("replacement","test","/replacement")] {
        ctrl.apply_snapshot(&ui,&state(true,"test","/inert"));intent(&mut ctrl,"content-open");let first=take();busy(&mut ctrl,&first);
        if reason=="close"{intent(&mut ctrl,"content-close");}
        ctrl.apply_snapshot(&ui,&state(false,account,path));ctrl.advance_content(&ui,&wire);
        assert!(!ui.get_content_open(),"{reason}");assert!(requests.try_recv().is_err(),"{reason}");
    }
    let mut playing = state(false,"test","/inert");
    playing["gameOperation"] = json!({"id":"owned-play","status":"running"});
    ctrl.apply_snapshot(&ui, &playing);
    intent(&mut ctrl,"content-open");let first=take();busy(&mut ctrl,&first);
    assert_eq!(ui.get_content_loading_label(),"Add-ons will be checked after you close the game.");
    ctrl.advance_content(&ui,&wire);assert!(requests.try_recv().is_err());
    playing["gameOperation"]["status"] = "complete".into();
    ctrl.apply_snapshot(&ui,&playing);
    ctrl.advance_content(&ui,&wire);
    assert_ne!(take(),first);
    eprintln!("[dlc-wait] visible wait, one exact read after owned transfer ends, no outbound retry after close/account/replacement");
}

#[test]
fn compiled_dlc_can_be_queued_while_another_game_downloads() {
    use serde_json::{json,Value};
    use slint::{LogicalPosition,Model,platform::{PointerEventButton,WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1440,950));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let state=json!({"settings":{"firstRunCompleted":true},"auth":{"stored":true,"username":"fixture"},"credentialStore":{"provider":"portable"},
        "games":[{"id":"inert-parent","title":"Fixture game","storeId":"AAA000000001","installState":"ready","path":"/inert"}],
        "downloads":[{"id":"other-transfer","productId":"AAA000000003","status":"running"}]});
    let plan=json!({"gameId":"inert-parent","runtimeSupported":true,"items":[{"productId":"AAA000000002","title":"Fixture DLC","installable":true,"access":"owned","status":"available"}]});
    let boxes=Rc::new(RefCell::new(Vec::<FocusRectDto>::new()));let out=boxes.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|generation,id,layer,x,y,width,height,enabled|out.borrow_mut().push(FocusRectDto{generation,id,layer,x,y,width,height,enabled}));
    let (wire,requests)=crate::wire::Wire::capturing_for_tests();
    let c=ctrl.clone();let w=wire.clone();let weak=ui.as_weak();ui.on_intent(move|action,target,value|{
        if let Some(ui)=weak.upgrade(){c.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}
    });
    {let mut c=ctrl.borrow_mut();c.page="library".into();c.implemented.extend(["install-game-content".into(),"account-library".into()]);
        c.apply_snapshot(&ui,&state);c.content.open=true;c.content.game_id="inert-parent".into();
        c.content.plan=Some(crate::domain::json::Json::from_value(&plan));c.paint(&ui);}
    let mut pixels=vec![Rgb8Pixel::default();1440*950];
    let mut draw=||{for _ in 0..6 {clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut pixels,1440);});}
        let mut c=ctrl.borrow_mut();for rect in boxes.borrow_mut().drain(..){c.publish_geometry(rect);}c.flush_geometry();};
    let click=|id|{let rect=ctrl.borrow().registry.rect(id).unwrap_or_else(||panic!("Missing live control {id}"));let position=LogicalPosition::new((rect.left+rect.right)/2.,(rect.top+rect.bottom)/2.);
        for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}]{ui.window().dispatch_event(event);}};
    draw();assert!(ui.get_content_items().row_data(0).unwrap().action_enabled);
    assert!(!ui.get_content_busy());click(10100);draw();assert!(ui.get_dialog_open());
    click(8830);draw();
    let request:Value=serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"install-game-content");assert_eq!(request["args"],json!(["inert-parent","AAA000000002"]));
    assert!(requests.try_recv().is_err());
    eprintln!("[waiting-dlc-ui] actual-install-and-confirm=true running-unrelated-transfer=true exact-parent-and-product=true");
}

#[test]
fn compiled_runtime_versions_render_without_release_reviews() {
    use serde_json::json;
    use slint::Model;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    let mut ctrl=Controller::new(crate::i18n::Lang::new("en"));
    ctrl.page="settings".into();
    let mut report=json!({"settings":{"firstRunCompleted":true},"runtime":{"managedFamilies":[
        {"id":"nexus","installed":{"id":"nexus","buildId":"a".repeat(64)},"version":"runtime-11.0-gaaaaaaaa"},
        {"id":"nexus-cachyos","installed":{"id":"nexus-cachyos","buildId":"b".repeat(64)},"version":"runtime-11.0-gbbbbbbbb"}]}});
    ctrl.apply_snapshot(&ui,&report);
    let versions=ui.get_settings_runtime_families();
    assert!(versions.row_data(0).unwrap().detail.contains("runtime-11.0-gaaaaaaaa"));
    assert!(versions.row_data(1).unwrap().detail.contains("runtime-11.0-gbbbbbbbb"));
    report["runtime"]["managedFamilies"][1]["version"]=serde_json::Value::Null;
    ctrl.apply_snapshot(&ui,&report);
    assert_eq!(ui.get_settings_runtime_families().row_data(1).unwrap().detail,"Build bbbbbbbbbbbb");
}

#[test]
fn compiled_runtime_release_checks_both_families_before_first_install() {
    use serde_json::{json,Value};
    use slint::{LogicalPosition,Model,platform::{PointerEventButton,WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1440,1050));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let state=json!({"settings":{"firstRunCompleted":true},"games":[],"runtime":{"variants":[]}});
    {let mut c=ctrl.borrow_mut();c.page="settings".into();c.implemented.extend(["runtime-family-check".into(),"runtime-family-install".into(),"cancel-runtime-family-import".into()]);c.apply_snapshot(&ui,&state);}
    let hits=Rc::new(RefCell::new(std::collections::BTreeMap::new()));let observed=hits.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,w,h,enabled|{
        if matches!(id,6147|6149|6194|6195) && enabled {observed.borrow_mut().insert(id,(x+w/2.,y+h/2.));}
    });
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let c=ctrl.clone();let w=wire.clone();let weak=ui.as_weak();ui.on_intent(move|action,target,value|{
        if let Some(ui)=weak.upgrade(){c.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}
    });
    let mut pixels=vec![Rgb8Pixel::default();1440*1050];
    let mut draw=||{for _ in 0..6 {clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();window.draw_if_needed(|renderer|{renderer.render(&mut pixels,1440);});}};
    let click=|(x,y)|{assert!((80.0..1000.0).contains(&y),"control y={y}");let position=LogicalPosition::new(x,y);
        for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}]{ui.window().dispatch_event(event);}};
    let to_frame=|id,draw:&mut dyn FnMut()|{let (x,y)=hits.borrow()[&id];if !(100.0..950.0).contains(&y) {
        let position=LogicalPosition::new(x,650.);ui.window().dispatch_event(WindowEvent::PointerMoved{position});
        ui.window().dispatch_event(WindowEvent::PointerScrolled{position,delta_x:0.,delta_y:570.-y});draw();}
        let hit=hits.borrow()[&id];click(hit);draw();};
    ctrl.borrow_mut().paint(&ui);draw();assert!(ui.get_settings_runtime_check_enabled());
    to_frame(6147,&mut draw);
    let request:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"runtime-family-check");assert_eq!(request["args"],json!(["nexus",{"allowCachyos":false,"allowPrerelease":false}]));
    assert_eq!(ui.get_settings_runtime_check_busy(),"all");
    let review=json!({"id":"nexus","runtimeRoot":null,"compatible":true,"installSupported":true,"updateAvailable":true,"allowPrerelease":false,"available":{
        "version":"runtime-11.0-gaaaaaaaa","channel":"stable","requiresBackendVersion":"0.2.15","requiresLauncherVersion":"0.5.1","candidateSha256":"a".repeat(64)}});
    let mut report=state.clone();report["runtimeReleaseReviews"]=json!({"nexus":review});
    ctrl.borrow_mut().apply_snapshot(&ui,&report);
    let id=request["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&review,None);
    draw();let standard=ui.get_settings_runtime_families().iter().find(|row|row.id=="nexus").unwrap();
    assert!(standard.detail.contains("runtime-11.0-gaaaaaaaa"));assert!(standard.detail.contains("Choose a runtime folder"));assert!(!standard.install_enabled);
    assert!(!hits.borrow().contains_key(&6149),"Only one runtime check control is rendered");
    let request:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"runtime-family-check");assert_eq!(request["args"],json!(["nexus-cachyos",{"allowCachyos":true,"allowPrerelease":false}]));
    assert!(frames.try_recv().is_err());
    let id=request["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&json!({}),None);
    report["settings"]["runtimeRoot"]="/owned/inert-runtime".into();
    ctrl.borrow_mut().apply_snapshot(&ui,&report);draw();
    let standard=ui.get_settings_runtime_families().iter().find(|row|row.id=="nexus").unwrap();
    assert!(standard.install_label.is_empty(),"A previous root must not authorize installation");
    report["runtimeReleaseReviews"]["nexus"]["runtimeRoot"]="/owned/inert-runtime".into();
    ctrl.borrow_mut().apply_snapshot(&ui,&report);draw();
    let standard=ui.get_settings_runtime_families().iter().find(|row|row.id=="nexus").unwrap();
    assert!(standard.install_enabled && !standard.install_label.is_empty());
    to_frame(6194,&mut draw);
    let request:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"runtime-family-install");
    assert_eq!(request["args"],json!(["nexus","a".repeat(64),{"allowCachyos":false,"allowPrerelease":false}]));
    assert!(ui.get_dialog_open());assert_eq!(ui.get_dialog_title(),"Installing runtime");assert!(frames.try_recv().is_err());
    let id=request["id"].as_str().unwrap();wire.complete_request(id);
    ctrl.borrow_mut().response(&ui,&wire,id,true,&json!({"family":"nexus","success":true,"committed":true,"durability":"confirmed","buildId":"b".repeat(64)}),None);
    draw();assert_eq!(ui.get_dialog_title(),"Runtime installed");
    eprintln!("[runtime-release-ui] actual-checks-for-both-families=true first-install-requires-root-and-current-review=true actual-install-click=true exact-candidate-and-policy=true");
}

#[test]
fn compiled_dialog_footer_aligns_only_visible_actions_and_keeps_cancel_clickable() {
    use slint::{LogicalPosition, platform::{PointerEventButton, WindowEvent}};
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform { window: window.clone(), clock: clock.clone() })).unwrap();
    let ui = crate::generated::App::new().unwrap();
    let hits = Rc::new(RefCell::new(std::collections::BTreeMap::new()));
    let observed = hits.clone();
    ui.global::<crate::generated::Focus>().on_publish(move |_, id, _, x, y, w, h, enabled| {
        if matches!(id, 8800 | 8830 | 8840) && enabled { observed.borrow_mut().insert(id, (x, y, w, h)); }
    });
    let actions = Rc::new(RefCell::new(Vec::new()));
    let observed = actions.clone();
    ui.on_intent(move |a, _, _| observed.borrow_mut().push(a));
    window.set_size(PhysicalSize::new(900, 540));
    ui.show().unwrap();
    ui.set_booting(false);
    ui.set_dialog_open(true);
    ui.set_dialog_show_cancel(true);
    // Nonempty hidden labels make placeholder widths easy to detect.
    ui.set_dialog_confirm("Confirm with spare room".into());
    ui.set_dialog_danger("Not displayed".into());
    ui.set_dialog_show_confirm(false);
    ui.set_dialog_show_danger(false);
    ui.set_dialog_busy(false);
    let mut pixels = vec![Rgb8Pixel::default(); 900 * 540];
    let mut draw = || {
        for _ in 0..6 {
            clock.set(clock.get() + Duration::from_millis(35));
            slint::platform::update_timers_and_animations();
            window.draw_if_needed(|renderer| { renderer.render(&mut pixels, 900); });
        }
    };
    for (title, label) in [("Importing saved data", "Cancel import"), ("Installing runtime", "Cancel installation")] {
        ui.set_dialog_title(title.into());
        ui.set_dialog_cancel(label.into());
        draw();
        let (x, y, w, h) = hits.borrow()[&8800];
        assert!((x + w - 684.).abs() < 1., "{title}: cancel edge was {}", x + w);
        assert!(!hits.borrow().contains_key(&8830) && !hits.borrow().contains_key(&8840));
        let position = LogicalPosition::new(x + w / 2., y + h / 2.);
        for event in [WindowEvent::PointerMoved { position }, WindowEvent::PointerPressed { position, button: PointerEventButton::Left }, WindowEvent::PointerReleased { position, button: PointerEventButton::Left }] {
            ui.window().dispatch_event(event);
        }
        assert_eq!(actions.borrow_mut().pop().unwrap(), "dialog-cancel");
    }
    ui.set_dialog_show_confirm(true);
    draw();
    let (cx, _, cw, _) = hits.borrow()[&8830];
    let (x, _, w, _) = hits.borrow()[&8800];
    assert!((cx + cw - 684.).abs() < 1. && (cx - x - w - 8.).abs() < 1.);
}

#[test]
fn compiled_shader_cache_accepts_only_quarter_steps_and_saves_exact_value() {
    use serde_json::{json,Value};
    use slint::{LogicalPosition,platform::{Key,PointerEventButton,WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1440,1050));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let state=json!({"settings":{"firstRunCompleted":true,"market":"CZ","shaderCacheLimitGiB":4},"editableSettings":["shaderCacheLimitGiB"]});
    {let mut c=ctrl.borrow_mut();c.page="settings".into();c.implemented.push("update-settings".into());c.apply_snapshot(&ui,&state);}
    let hits=Rc::new(RefCell::new(std::collections::BTreeMap::new()));let observed=hits.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,w,h,enabled|{
        if matches!(id,6150|6151)&&enabled {observed.borrow_mut().insert(id,(x+w/2.,y+h/2.));}
    });
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let c=ctrl.clone();let w=wire.clone();let weak=ui.as_weak();ui.on_intent(move|action,target,value|{
        if let Some(ui)=weak.upgrade(){c.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}
    });
    let mut pixels=vec![Rgb8Pixel::default();1440*1050];
    let mut draw=||{for _ in 0..8{clock.set(clock.get()+Duration::from_millis(40));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut pixels,1440);});}};
    ctrl.borrow_mut().paint(&ui);draw();
    let position=LogicalPosition::new(960.,740.);let (_,start_y)=hits.borrow()[&6150];
    ui.window().dispatch_event(WindowEvent::PointerMoved{position});
    ui.window().dispatch_event(WindowEvent::PointerScrolled{position,delta_x:0.,delta_y:500.-start_y});draw();
    let click=|id|{let (x,y)=hits.borrow()[&id];assert!((80.0..1030.0).contains(&y),"button y={y}");let position=LogicalPosition::new(x,y);
        for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}]{ui.window().dispatch_event(event);}};
    let key=|text:slint::SharedString|{ui.window().dispatch_event(WindowEvent::KeyPressed{text:text.clone()});ui.window().dispatch_event(WindowEvent::KeyReleased{text});};
    click(6150);key(Key::End.into());key(Key::Backspace.into());draw();assert!(ui.get_settings_shader_invalid());assert!(ui.get_settings_shader_limit().is_empty());
    for text in ["1", ".", "3"] {key(text.into());}draw();
    assert_eq!(ui.get_settings_shader_limit(),"1.3");assert!(ui.get_settings_shader_invalid());
    ui.invoke_intent("settings-save-shader".into(),"".into(),"".into());assert!(frames.try_recv().is_err());
    key(Key::Backspace.into());key("5".into());draw();
    assert_eq!(ui.get_settings_shader_limit(),"1.5");assert!(!ui.get_settings_shader_invalid());
    click(6151);draw();let req:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(req["method"],"update-settings");assert_eq!(req["args"],json!([{"shaderCacheLimitGiB":1.5}]));assert!(!ui.get_settings_shader_enabled());
    ui.invoke_intent("settings-save-shader".into(),"".into(),"".into());assert!(frames.try_recv().is_err());
    let id=req["id"].as_str().unwrap();wire.complete_request(id);
    ctrl.borrow_mut().response(&ui,&wire,id,true,&json!({"firstRunCompleted":true,"market":"CZ","shaderCacheLimitGiB":1.5}),None);
    draw();assert_eq!(ui.get_settings_shader_limit(),"1.5");assert!(ui.get_settings_shader_enabled());
    eprintln!("[shader-settings] empty-and-invalid-preserved=true decimal-input=true exact-save-frame=true duplicate-suppressed=true");
}

#[test]
fn compiled_verbose_logging_toggle_only_saves_on_explicit_click() {
    use serde_json::{json,Value};
    use slint::{LogicalPosition,platform::{PointerEventButton,WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1440,1050));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let mut state=json!({"settings":{"firstRunCompleted":true,"market":"CZ","verboseLogs":false},"editableSettings":["verboseLogs"]});
    {let mut c=ctrl.borrow_mut();c.page="settings".into();c.implemented.push("update-settings".into());c.apply_snapshot(&ui,&state);}
    let hits=Rc::new(RefCell::new(std::collections::BTreeMap::new()));let observed=hits.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,w,h,enabled|{
          if matches!(id,6190|6192)&&enabled {observed.borrow_mut().insert(id,(x+w/2.,y+h/2.));}
    });
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let c=ctrl.clone();let w=wire.clone();let weak=ui.as_weak();ui.on_intent(move|action,target,value|{
        if let Some(ui)=weak.upgrade(){c.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}
    });
    let mut pixels=vec![Rgb8Pixel::default();1440*1050];
    let mut draw=||{for _ in 0..8{clock.set(clock.get()+Duration::from_millis(40));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut pixels,1440);});}};
    ctrl.borrow_mut().paint(&ui);draw();
    let position=LogicalPosition::new(960.,740.);
    ui.window().dispatch_event(WindowEvent::PointerMoved{position});
    ui.window().dispatch_event(WindowEvent::PointerScrolled{position,delta_x:0.,delta_y:-3200.});draw();
     let click=|id|{let (x,y)=hits.borrow()[&id];assert!((80.0..1030.0).contains(&y),"button y={y}");let position=LogicalPosition::new(x,y);
         for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}]{ui.window().dispatch_event(event);}};
    assert!(!ui.get_settings_diagnostics_can_save());
    click(6190);draw();assert!(ui.get_settings_verbose_logs());assert!(ui.get_settings_diagnostics_can_save());assert!(frames.try_recv().is_err());
    click(6192);draw();let req:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(req["method"],"update-settings");assert_eq!(req["args"],json!([{"verboseLogs":true}]));
    assert!(!ui.get_settings_diagnostics_can_save());assert!(frames.try_recv().is_err());
    let id=req["id"].as_str().unwrap();wire.complete_request(id);
    state["settings"]["verboseLogs"]=true.into();
    ctrl.borrow_mut().response(&ui,&wire,id,true,&state["settings"],None);
    ctrl.borrow_mut().apply_snapshot(&ui,&state);draw();assert!(ui.get_settings_verbose_logs());assert!(!ui.get_settings_diagnostics_can_save());
    let mut reopened=Controller::new(crate::i18n::Lang::new("en"));reopened.page="settings".into();reopened.implemented.push("update-settings".into());reopened.apply_snapshot(&ui,&state);draw();
    assert!(ui.get_settings_verbose_logs());assert!(!ui.get_settings_diagnostics_can_save());
    eprintln!("[verbose-settings] draft-only=true exact-save-frame=true persisted-snapshot-restored=true");
}

#[test]
fn soft_solid_play_and_library_actions_keep_their_visuals_and_hits() {
    use slint::{LogicalPosition, platform::{PointerEventButton, WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1440,1050));ui.show().unwrap();ui.set_booting(false);
    let hits=Rc::new(RefCell::new(std::collections::BTreeMap::new()));let out=hits.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,w,h,enabled|{
        if enabled && matches!(id,6700|6701|6703|7210|7213|7214) {out.borrow_mut().insert(id,(x,y,w,h));}
    });
    let actions=Rc::new(RefCell::new(Vec::new()));let out=actions.clone();
    ui.on_intent(move|action,target,_|out.borrow_mut().push((action.to_string(),target.to_string())));
    let render=|pixels:&mut [Rgb8Pixel]|{for _ in 0..6 {
        clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();
        window.draw_if_needed(|r|{r.render(pixels,1440);});
    }};
    let click=|id|{
        let (x,y,w,h)=hits.borrow()[&id];assert!((62.0..1050.0).contains(&(y+h/2.0)));
        let position=LogicalPosition::new(x+w/2.0,y+h/2.0);
        for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}]{ui.window().dispatch_event(event);}
    };
    let mut px=vec![Rgb8Pixel::default();1440*1050];
    ui.set_page("settings".into());ui.set_settings_libraries_visible(true);
    ui.set_settings_library_default("Make default".into());ui.set_settings_library_remove("Remove location".into());
    ui.set_settings_library_default_badge("Default".into());
    let row=|id:&str, is_default:bool, focus_id:i32|crate::generated::LibraryLocationRow {
        id:id.into(),name:id.into(),path:"/fixture".into(),is_default,available:true,removable:true,
        default_focus_id:focus_id,remove_focus_id:focus_id+1,..Default::default()
    };
    ui.set_settings_library_locations(crate::ui::models::model(vec![row("built-in",false,6700),row("external",true,6702)]));
    render(&mut px);
    let pin=hits.borrow()[&6700];let trash=hits.borrow()[&6701];
    assert_eq!((pin.1,pin.2,pin.3),(trash.1,38.0,38.0));assert_eq!((trash.2,trash.3),(38.0,38.0));
    let wheel=LogicalPosition::new(950.,720.);ui.window().dispatch_event(WindowEvent::PointerMoved{position:wheel});
    ui.window().dispatch_event(WindowEvent::PointerScrolled{position:wheel,delta_x:0.,delta_y:550.-pin.1});render(&mut px);
    click(6700);click(6701);
    assert_eq!(&*actions.borrow(),&[("set-default-game-library".into(),"built-in".into()),("remove-game-library".into(),"built-in".into())]);
    actions.borrow_mut().clear();
    ui.set_page("home".into());ui.set_detail_open(true);ui.set_detail_title("Fixture game".into());
    ui.set_detail_play_visible(true);ui.set_detail_play_enabled(true);ui.set_detail_play_mode("play".into());ui.set_detail_play_label("Play".into());
    ui.set_detail_manage_visible(true);ui.set_detail_update_enabled(true);ui.set_detail_update_label("Update".into());
    render(&mut px);
    let (x,y,w,h)=hits.borrow()[&7210];assert_eq!((w,h),(224.,52.));
    let center_y=|id|{let (_,y,_,h)=hits.borrow()[&id];y+h/2.0};
    assert_eq!((center_y(7213),center_y(7214)),(y+h/2.0,y+h/2.0));
    let fill=Rgb8Pixel{r:44,g:118,b:72};
    for row in (y as usize+12)..(y as usize+28) {
        assert!(px[row*1440+x as usize+12..row*1440+x as usize+35].iter().all(|pixel|*pixel==fill),"Play must have a solid green fill with no icon beside its label");
    }
    click(7210);assert_eq!(&*actions.borrow(),&[("detail-play".into(),String::new())]);
}

#[test]
fn detail_store_page_moves_into_the_menu_for_installed_games() {
    use serde_json::json;
    use slint::Model;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock:Rc::new(Cell::new(Duration::ZERO))})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    let mut c=Controller::new(crate::i18n::Lang::new("en"));c.page="library".into();
    let product="9NV8BWGH15GN";
    c.apply_snapshot(&ui,&json!({"settings":{"firstRunCompleted":true},"games":[{"id":"installed","title":"Local fixture","storeId":product,"installState":"ready"}]}));
    c.detail.open=true;c.detail.kind="game".into();c.detail.id="installed".into();c.detail.product_id=product.into();
    c.paint(&ui);
    assert!(ui.get_detail_play_visible());assert!(!ui.get_detail_store_enabled());assert!(ui.get_detail_manage_visible());
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    c.intent(&ui,&wire,"fixture",&crate::domain::connection::Connection::Ready,"detail-manage","","900,400");
    let row=ui.get_menu_items().iter().find(|row|row.label=="Store page").unwrap();
    assert!(row.enabled && row.focus_id>=7500);assert!(frames.try_recv().is_err());
    c.manage_menu_open=false;c.detail.id.clear();c.detail.kind="catalog".into();c.paint(&ui);
    assert!(ui.get_detail_store_enabled());assert!(!ui.get_detail_manage_visible());
}

#[test]
fn detail_05c_backdrop_fills_page_and_achievement_actions_stay_clickable() {
    use slint::{LogicalPosition,platform::{PointerEventButton,WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    ui.set_booting(false);ui.set_page("library".into());ui.set_detail_open(true);ui.set_detail_title("Fixture".into());
    ui.set_detail_readiness("Installed".into());ui.set_detail_publisher("Fixture studio".into());
    ui.set_detail_play_visible(true);ui.set_detail_play_label("Play".into());ui.set_detail_play_mode("play".into());ui.set_detail_play_enabled(true);
    ui.set_detail_manage_visible(true);ui.set_detail_update_enabled(true);ui.set_detail_update_label("Update".into());
    ui.set_detail_activity_available(true);ui.set_detail_activity_label("Time played".into());ui.set_detail_activity_value("3 min".into());
    ui.set_detail_last_played_label("Last played".into());ui.set_detail_last_played_value("Nov 30, 2026, 6:22 PM".into());
    ui.set_detail_achievements_title("Achievements".into());ui.set_detail_achievements_refresh_visible(true);ui.set_detail_achievements_view_all("View all".into());
    ui.set_detail_achievements(crate::ui::models::model(vec![crate::generated::AchievementRow{name:"Fixture award".into(),..Default::default()}]));
    let area=Rc::new(RefCell::new(std::collections::BTreeMap::new()));let out=area.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,w,h,on|{
        if on && matches!(id,7200|7210|7212|7213|7214|7220|7410|7411) {out.borrow_mut().insert(id,(x,y,w,h));}
    });
    let render=|w:u32,h:u32|{
        let mut px=vec![Rgb8Pixel::default();(w*h) as usize];
        for _ in 0..6 {clock.set(clock.get()+Duration::from_millis(32));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut px,w as usize);});}px
    };
    window.set_size(PhysicalSize::new(1440,1080));ui.show().unwrap();let flat=render(1440,1080);
    let (left,back_y,_,_)=area.borrow()[&7200];
    assert_eq!(flat[(back_y as usize+78)*1440+left as usize+180],flat[1000*1440+1200],"pending artwork must not flash a colored placeholder");
    assert!(area.borrow().contains_key(&7210) && !area.borrow().contains_key(&7220),"Play remains available, but empty details have no Read more target");
    let mut buffer=slint::SharedPixelBuffer::<Rgb8Pixel>::new(80,24);
    buffer.make_mut_slice().fill(Rgb8Pixel{r:135,g:170,b:225});
    ui.set_detail_backdrop(slint::Image::from_rgb8(buffer));ui.set_detail_backdrop_loaded(true);
    let art=render(1440,1080);
    let (left,_,_,_)=area.borrow()[&7200];let (refresh_x,refresh_y,_,_)=area.borrow()[&7410];
    let below=1000*1440+1200;assert!(art[below].b>flat[below].b+35,"backdrop must reach the bottom of the detail");
    assert_eq!(art[1000*1440+48],flat[1000*1440+48],"sidebar must keep its own surface");
    for row in [16,60,61,62,70] {
        assert_eq!(art[row*1440+250],art[80*1440+250],"detail backdrop crosses the search row without a seam at y={row}");
    }
    let card=(refresh_y as usize+59)*1440+left as usize+158;
    assert!(art[card].b>flat[card].b+15 && art[card].b<art[below].b,"card must darken, not replace, the backdrop");
    let edge=(refresh_y as usize+20)*1440+refresh_x as usize+4;
    assert_eq!(art[edge],art[edge-10],"refresh has no always-painted plate");
    assert!(!area.borrow().contains_key(&7212));
    let actions=Rc::new(RefCell::new(Vec::new()));let out=actions.clone();ui.on_intent(move|action,_,_|out.borrow_mut().push(action.to_string()));
    for id in [7410,7411] {
        let (x,y,w,h)=area.borrow()[&id];let position=LogicalPosition::new(x+w/2.0,y+h/2.0);
        for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}]{ui.window().dispatch_event(event);}
    }
    assert_eq!(&*actions.borrow(),&["detail-achievements-refresh","detail-achievements-open"]);
    window.set_size(PhysicalSize::new(670,970));ui.set_narrow_page(true);
    ui.set_detail_update_label("Check for the newest available game update".into());
    render(670,970);
    let positions=area.borrow();let play=positions[&7210];let update=positions[&7214];
    assert!(update.1>=play.1+play.3 && update.0+update.2<670.0,"Update moves below Play instead of clipping: {play:?}, {update:?}");
}

#[test]
fn detail_menu_browses_the_selected_games_saves_without_an_activity_refresh_button() {
    use serde_json::{json,Value};
    use slint::Model;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock:Rc::new(Cell::new(Duration::ZERO))})).unwrap();
    let ui=crate::generated::App::new().unwrap();let mut c=Controller::new(crate::i18n::Lang::new("en"));c.page="library".into();
    c.implemented.extend(["game-activity", "game-folder", "save-folder"].map(str::to_owned));
    c.apply_snapshot(&ui,&json!({"settings":{"firstRunCompleted":true},"games":[{"id":"fixture-game","title":"Local fixture","installState":"ready"}]}));
    c.detail.open=true;c.detail.kind="game".into();c.detail.id="fixture-game".into();
    c.detail.activity=Some(crate::domain::json::Json::from_value(&json!({"status":"available","minutesPlayed":3})));
    c.paint(&ui);assert_eq!(ui.get_detail_activity_label(),"Time played");assert_eq!(ui.get_detail_activity_note(),"");
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();let ready=&crate::domain::connection::Connection::Ready;
    c.intent(&ui,&wire,"fixture",ready,"detail-manage","","900,400");
    let menu=ui.get_menu_items();
    assert!(menu.iter().any(|row|row.enabled && row.label=="Browse game files"));
    assert!(!menu.iter().any(|row|row.label=="Refresh play activity"));
     let (row,item)=menu.iter().enumerate().find(|(_,row)|row.enabled && row.label=="Browse save files").unwrap();
     c.intent(&ui,&wire,"fixture",ready,"menu-pick",&item.key,&row.to_string());
    let frame:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(frame["method"],"save-folder");assert_eq!(frame["args"],json!(["fixture-game"]));
    assert!(!c.manage_menu_open && !ui.get_detail_activity_loading());
}

#[test]
fn game_detail_achievement_preview_only_shows_public_entries() {
    use serde_json::json;
    use slint::Model;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(ScenePlatform { window, clock: Rc::new(Cell::new(Duration::ZERO)) })).unwrap();
    let ui = crate::generated::App::new().unwrap();
    let mut ctrl = Controller::new(crate::i18n::Lang::new("en"));
    ctrl.implemented.push("game-achievements".into());
    ctrl.detail.open = true;
    let items = json!([
        {"id":"earned-secret","name":"Earned secret","secret":true,"state":"unlocked","unlockedAt":"2023-05-02T17:43:00Z","gamerscore":10},
        {"id":"a-secret","name":"A secret","secret":true,"state":"locked","gamerscore":10},
        {"id":"b-public","name":"B public","state":"locked","gamerscore":10},
        {"id":"c-public","name":"C public","state":"locked","gamerscore":10},
        {"id":"d-public","name":"D public","state":"locked","gamerscore":10},
        {"id":"e-public","name":"E public","state":"locked","gamerscore":10}
    ]);
    ctrl.detail.achievements = Some(crate::domain::json::Json::from_value(&json!({"status":"available","items":items})));
    ctrl.paint(&ui);
    let preview = || ui.get_detail_achievements().iter().map(|row| row.key.to_string()).collect::<Vec<_>>();
    assert_eq!(preview(), ["b-public", "c-public", "d-public"]);
    assert!(ui.get_detail_achievements_summary().contains("10 / 60 G"));
    assert_eq!(ui.get_detail_achievements_view_all(), "View all");

    ctrl.detail.achievements_open = true;
    ctrl.paint(&ui);
    let dialog = ui.get_achievements_dialog_items();
    assert_eq!(dialog.row_count(), 6);
    let unlocked=dialog.iter().find(|row|row.key=="earned-secret").unwrap();
    let date=crate::domain::json::format_detail_datetime("2023-05-02T17:43:00Z","en").unwrap();
    assert_eq!(unlocked.state,format!("Unlocked · {date}"));
    assert!(dialog.iter().find(|row| row.key == "a-secret").unwrap().secret);
    ctrl.detail.achievements_revealed.push("a-secret".into());
    ctrl.paint(&ui);
    assert_eq!(preview(), ["b-public", "c-public", "d-public"]);
    assert_eq!(ui.get_achievements_dialog_items().iter().find(|row| row.key == "a-secret").unwrap().name, "A secret");
}

#[test]
fn detail_show_more_moves_screenshots_and_collapse_restores_layout() {
    use slint::{LogicalPosition,platform::{PointerEventButton,WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1440,1180));ui.show().unwrap();
    ui.set_booting(false);ui.set_detail_open(true);ui.set_detail_title("Fixture game".into());
    ui.set_detail_description(("The verified preview has multiple lines of original text. ".repeat(45)).into());
    ui.set_detail_gallery(crate::ui::models::model((0..4).map(|i|crate::generated::GalleryThumb{index:i,focus_id:7300+i,..Default::default()}).collect()));
    let weak=ui.as_weak();ui.on_intent(move|action,_,_| {
        if action=="detail-about" {if let Some(ui)=weak.upgrade(){ui.set_detail_about_expanded(!ui.get_detail_about_expanded());}}
    });
    let hits=Rc::new(RefCell::new(std::collections::BTreeMap::new()));let out=hits.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,w,h,enabled|{
        if enabled && matches!(id,7220|7300..=7303) {out.borrow_mut().insert(id,(x+w/2.,y+h/2.));}
    });
    let mut px=vec![Rgb8Pixel::default();1440*1180];
    let mut frame=||{for _ in 0..6 {clock.set(clock.get()+Duration::from_millis(32));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut px,1440);});}};
    let click=||{
        let (x,y)=hits.borrow()[&7220];assert!((62.0..1180.0).contains(&y),"description toggle y={y}");
        let position=LogicalPosition::new(x,y);
        for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}]{ui.window().dispatch_event(event);}
    };
    frame();let before=hits.borrow().clone();click();frame();assert!(ui.get_detail_about_expanded());
    let after=hits.borrow().clone();let delta=after[&7220].1-before[&7220].1;assert!(delta>50.0);
    for id in 7300..=7303 {assert!((after[&id].1-before[&id].1-delta).abs()<2.0);}
    click();frame();assert!(!ui.get_detail_about_expanded());assert_eq!(before,*hits.borrow());
}

#[test]
fn search_header_shares_the_tab_background_without_a_divider() {
    const W:usize=1440;
    const H:usize=900;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(W as u32,H as u32));ui.show().unwrap();
    let mut controller=Controller::new(crate::i18n::Lang::new("en"));
    controller.apply_snapshot(&ui,&serde_json::json!({"settings":{"firstRunCompleted":true},"games":[]}));
    let mut pixels=vec![Rgb8Pixel::default();W*H];
    for page in ["library","store","downloads","settings"] {
        controller.page=page.into();controller.paint(&ui);
        for _ in 0..4 {
            clock.set(clock.get()+Duration::from_millis(32));slint::platform::update_timers_and_animations();
            window.draw_if_needed(|r|{r.render(&mut pixels,W);});
        }
        // Sample the canvas just inside the left edge, outside the buttons and cards.
        for y in [16,60,61,62,70] {
            assert_eq!(pixels[y*W+250],Rgb8Pixel{r:29,g:31,b:36},"{page} header row {y}");
        }
    }
}

#[test]
fn settings_runtime_row_updates_one_reviewed_family_after_confirmation() {
    use serde_json::{json,Value};
    use slint::Model;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock:Rc::new(Cell::new(Duration::ZERO))})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    let mut c=Controller::new(crate::i18n::Lang::new("en"));c.page="settings".into();
    c.implemented.extend(["runtime-family-install","component-updates-plan"].map(str::to_owned));
    let hash="a".repeat(64);
    let view=|id:&str|json!({"id":id,"runtimeRoot":"/owned/runtime-fixture","planId":"verified-batch","createdAt":chrono::Utc::now().to_rfc3339(),
        "currentVersion":"1","installSupported":true,"updateAvailable":true,"compatible":true,
        "allowPrerelease":false,"available":{"version":"2","channel":"stable","candidateSha256":hash}});
    c.apply_snapshot(&ui,&json!({"settings":{"firstRunCompleted":true,"runtimeRoot":"/owned/runtime-fixture"},
        "runtime":{"variants":[{"id":"nexus"},{"id":"nexus-cachyos"}]},"componentUpdates":{"plan":{"id":"verified-batch"}},
        "runtimeReleaseReviews":{"nexus":view("nexus"),"nexus-cachyos":view("nexus-cachyos")}}));
    let rows=ui.get_settings_runtime_families();assert_eq!(rows.row_count(),2);
    assert!(rows.iter().all(|row| row.install_label=="Update" && row.install_enabled));
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();let ready=&crate::domain::connection::Connection::Ready;
    c.intent(&ui,&wire,"fixture",ready,"runtime-install-release","nexus","");
    assert_eq!(c.dialog.as_ref().map(|d|d.kind.as_str()),Some("runtime-update-confirm"));assert!(frames.try_recv().is_err());
    c.intent(&ui,&wire,"fixture",ready,"dialog-confirm","","");
    let request:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"runtime-family-install");
    assert_eq!(request["args"],json!(["nexus",hash,{"allowCachyos":false,"allowPrerelease":false},"verified-batch"]));
    assert!(frames.try_recv().is_err());
}

#[test]
fn compiled_runtime_updates_replace_manual_cleanup_and_report_retained_versions() {
    use serde_json::{json, Value};
    use slint::{LogicalPosition, Model, platform::{PointerEventButton::Left, WindowEvent}};

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform { window: window.clone(), clock: clock.clone() })).unwrap();
    let ui = crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1440, 1050));
    ui.show().unwrap();
    let ctrl = Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    ctrl.borrow_mut().page = "settings".into();
    ctrl.borrow_mut().implemented.extend([
        "runtime-family-install", "cancel-runtime-family-import", "runtime-family-cleanup",
    ].map(str::to_owned));
    let (wire, frames) = crate::wire::Wire::capturing_for_tests();
    let ready = &crate::domain::connection::Connection::Ready;
    let c = ctrl.clone(); let w = wire.clone(); let weak = ui.as_weak();
    ui.on_intent(move |action, target, value| {
        if let Some(ui) = weak.upgrade() {
            c.borrow_mut().intent(&ui, &w, "fixture", &crate::domain::connection::Connection::Ready, &action, &target, &value);
        }
    });
    let hits = Rc::new(RefCell::new(std::collections::BTreeMap::new()));
    let observed = hits.clone();
    ui.global::<crate::generated::Focus>().on_publish(move |_, id, _, x, y, w, h, enabled| {
        if matches!(id, 6156 | 6157) || enabled && matches!(id, 6194 | 6195 | 8800 | 8830) {
            observed.borrow_mut().insert(id, (x + w / 2., y + h / 2.));
        }
    });
    let mut pixels = vec![Rgb8Pixel::default(); 1440 * 1050];
    let mut draw = || {
        for _ in 0..6 {
            clock.set(clock.get() + Duration::from_millis(35));
            slint::platform::update_timers_and_animations();
            window.draw_if_needed(|r| { r.render(&mut pixels, 1440); });
        }
    };
    let locate = |id, draw: &mut dyn FnMut()| {
        let (x, y) = hits.borrow()[&id];
        if !(100.0..975.0).contains(&y) {
            let position = LogicalPosition::new(x, 650.);
            ui.window().dispatch_event(WindowEvent::PointerMoved { position });
            ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: 570. - y });
            draw();
        }
        let (x, y) = hits.borrow()[&id];
        assert!((80.0..1000.0).contains(&y), "control {id} y={y}");
        LogicalPosition::new(x, y)
    };
    let press = |position| {
        ui.window().dispatch_event(WindowEvent::PointerMoved { position });
        ui.window().dispatch_event(WindowEvent::PointerPressed { position, button: Left });
    };
    let release = |position| ui.window().dispatch_event(WindowEvent::PointerReleased { position, button: Left });
    let click = |id, draw: &mut dyn FnMut()| { let at = locate(id, draw); press(at); release(at); draw(); };
    let next = || serde_json::from_slice::<Value>(&frames.try_recv().unwrap()[4..]).unwrap();
    let reply = |request: &Value, result: Value| {
        let id = request["id"].as_str().unwrap();
        wire.complete_request(id);
        ctrl.borrow_mut().response(&ui, &wire, id, true, &result, None);
    };
    let put = |state: &Value| ctrl.borrow_mut().apply_snapshot(&ui, state);
    let root = "/owned/fixture-runtime";
    let review = |id: &str| json!({
        "id":id,"runtimeRoot":root,"planId":"verified-batch","createdAt":chrono::Utc::now().to_rfc3339(),
        "currentVersion":"1","installSupported":true,"updateAvailable":true,"compatible":true,
        "allowPrerelease":false,"available":{"version":"2","channel":"stable","candidateSha256":"c".repeat(64)},
    });
    let state = json!({"settings":{"firstRunCompleted":true,"runtimeRoot":root},"games":[],
        "runtime":{"root":root,"variants":[],"managedFamilies":[
            {"id":"nexus","installed":{"id":"nexus","buildId":"a".repeat(64)}},
            {"id":"nexus-cachyos","installed":{"id":"nexus-cachyos","buildId":"b".repeat(64)}}]},
        "componentUpdates":{"plan":{"id":"verified-batch"}},
        "runtimeReleaseReviews":{"nexus":review("nexus"),"nexus-cachyos":review("nexus-cachyos")},
    });
    put(&state); draw();
    assert!(ui.get_settings_runtime_families().iter().all(|row| row.install_label == "Update" && row.install_enabled));
    for (update, obsolete) in [(6194, 6156), (6195, 6157)] {
        assert!(hits.borrow().contains_key(&update));
        assert!(!hits.borrow().contains_key(&obsolete), "A legacy capability must not expose manual cleanup");
    }
    ctrl.borrow_mut().intent(&ui, &wire, "fixture", ready, "runtime-cleanup", "nexus",
        &json!(["nexus", root, "a".repeat(64)]).to_string());
    assert!(!ui.get_dialog_open() && frames.try_recv().is_err());

    click(6194, &mut draw);
    assert_eq!(ui.get_dialog_title(), "Update runtime?");
    let detail = ui.get_dialog_detail();
    for expected in ["Standard Runtime", "verified prefix links", "removes unused versions", "rollback", "saves stay"] {
        assert!(detail.contains(expected), "missing update disclosure: {expected}");
    }
    assert!(frames.try_recv().is_err(), "Opening the review must never start an update");
    click(8800, &mut draw);
    assert!(!ui.get_dialog_open() && frames.try_recv().is_err());
    click(6194, &mut draw); click(8830, &mut draw);
    let update = next();
    assert_eq!(update["method"], "runtime-family-install");
    assert_eq!(update["args"], json!(["nexus", "c".repeat(64), {"allowCachyos":false,"allowPrerelease":false}, "verified-batch"]));
    assert_eq!(ui.get_dialog_title(), "Installing runtime");
    assert!(!ui.get_dialog_show_confirm());
    assert!(frames.try_recv().is_err());
    click(8800, &mut draw);
    let cancel = next();
    assert_eq!(cancel["method"], "cancel-runtime-family-import");
    assert_eq!(cancel["args"], json!([update["id"]]));
    assert!(ui.get_dialog_open() && ui.get_dialog_busy() && frames.try_recv().is_err());
    reply(&cancel, json!({"cancelled":true}));
    reply(&update, json!({"family":"nexus","success":true,"committed":true,"durability":"confirmed",
        "buildId":"d".repeat(64),"oldRuntimeCleanup":"stopped"}));
    draw();
    assert_eq!(ui.get_dialog_title(), "Runtime installed");
    let detail = ui.get_dialog_detail();
    assert!(detail.contains("The verified runtime is active") && detail.contains("Cleanup stopped"), "{detail}");
    assert!(!ui.get_dialog_show_confirm() && frames.try_recv().is_err());
}

#[test]
fn settings_have_a_scoped_backend_update_and_no_saved_data_import() {
    use serde_json::json;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1440,1100));ui.show().unwrap();
    let mut c=Controller::new(crate::i18n::Lang::new("en"));c.page="settings".into();
    c.implemented.extend(["component-updates-plan", "component-updates-apply", "backend-check-update", "backend-folder", "read-backend-diagnostic-log", "preview-save-import", "update-settings", "update-installed-game", "runtime-family-import", "runtime-folder"].map(str::to_owned));
    let hits=Rc::new(RefCell::new(std::collections::HashMap::new()));let render=hits.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,_,_,enabled|{if enabled {render.borrow_mut().insert(id,(x,y));}});
    c.apply_snapshot(&ui,&json!({"settings":{"firstRunCompleted":true,"runtimeRoot":"/private/runtime-fixture","closeToTray":true},"editableSettings":["closeToTray","autoAddGamesToSteam","autoUpdateGames"],"nativeBackendVersion":"0.2.17","nativeBackendManaged":true,"portableBackend":{"baseVersion":"0.2.15"},"games":[]}));
    assert_eq!(ui.get_settings_portable_detail(),"0.2.17");
    assert!(!ui.get_settings_runtime_detail().contains("/private/"));
    let mut pixels=vec![Rgb8Pixel::default();1440*1100];
    for _ in 0..8 {clock.set(clock.get()+Duration::from_millis(40));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut pixels,1440);});}
    assert_eq!(ui.get_settings_launcher_version(),"0.6.0");
    assert_eq!(ui.get_settings_auto_steam_label(),"Import installed games to Steam");
    let positions=hits.borrow();
    assert!(positions[&6120].1 < positions[&6124].1 && positions[&6124].1 < positions[&6123].1 && positions[&6123].1 < positions[&6110].1);
    assert!(positions.contains_key(&6158));
    assert_eq!(positions[&6140].1,positions[&6148].1);
    assert_eq!(positions[&6140].1,positions[&6159].1);
    assert!(positions[&6159].0>positions[&6148].0);
    for id in [6145,6146,6174,6185,6198] {assert!(!positions.contains_key(&id));}
    drop(positions);
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let ready=&crate::domain::connection::Connection::Ready;
    c.intent(&ui,&wire,"fixture",ready,"settings-save-import","","");
    assert!(frames.try_recv().is_err());assert!(c.dialog.is_none());
    c.intent(&ui,&wire,"fixture",ready,"settings-backend-check","","");
    let check:serde_json::Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(check["method"],"component-updates-plan");assert_eq!(check["args"],json!(["backend"]));
    let check_id=check["id"].as_str().unwrap();
    let plan=json!({"id":"backend-fixture","scope":"backend","createdAt":chrono::Utc::now().to_rfc3339(),"nativeApplySupported":true,
        "items":[{"id":"backend","component":"backend","state":"ready","label":"Nexus Backend","currentVersion":"0.2.17","targetVersion":"0.2.18"}]});
    c.apply_snapshot(&ui,&json!({"settings":{"firstRunCompleted":true,"runtimeRoot":"/private/runtime-fixture"},"componentUpdates":{"backend":{"plan":plan}},"editableSettings":["autoUpdateGames"],"games":[]}));
    wire.complete_request(check_id);c.response(&ui,&wire,check_id,true,&plan,None);
    assert!(ui.get_settings_backend_update_visible() && ui.get_settings_backend_update_enabled());
    c.intent(&ui,&wire,"fixture",ready,"settings-backend-update","","");
    assert!(frames.try_recv().is_err());
    assert_eq!(c.dialog.as_ref().and_then(|d|d.confirm.as_deref()),Some("Update backend"));
    c.intent(&ui,&wire,"fixture",ready,"dialog-cancel","","");
    c.intent(&ui,&wire,"fixture",ready,"runtime-folder-open","/not-a-trusted-argument","");
    let folder:serde_json::Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(folder["method"],"runtime-folder");assert_eq!(folder["args"],json!([]));
    assert!(!ui.get_settings_auto_update_on());
    c.intent(&ui,&wire,"fixture",ready,"settings-auto-update","","true");
    let update:serde_json::Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(update["method"],"update-settings");assert_eq!(update["args"],json!([{"autoUpdateGames":true}]));
}

#[test]
fn controller_defaults_and_game_overrides_are_wired_in_native_settings() {
    use serde_json::{json, Value};
    use slint::platform::{PointerEventButton, WindowEvent};
    use slint::Model;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform { window: window.clone(), clock: clock.clone() })).unwrap();
    let ui = crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1440, 1100));
    ui.show().unwrap();
    let mut c = Controller::new(crate::i18n::Lang::new("en"));
    c.page = "settings".into();
    c.implemented.extend(["update-settings", "update-game", "game-locales"].map(str::to_owned));
    let hits = Rc::new(RefCell::new(std::collections::HashMap::new()));
    let render = hits.clone();
    ui.global::<crate::generated::Focus>().on_publish(move |_, id, _, x, y, w, h, _| {
        render.borrow_mut().insert(id, (x + w / 2., y + h / 2.));
    });
    let emitted = Rc::new(RefCell::new(Vec::new()));
    let intents = emitted.clone();
    ui.on_intent(move |action, key, value| intents.borrow_mut().push((action, key, value)));
    c.apply_snapshot(&ui, &json!({"settings":{"firstRunCompleted":true,"interfaceLanguage":"en","closeToTray":true},
        "editableSettings":["closeToTray","dualSenseCompatibility","dualShock4Compatibility"],
        "games":[{"id":"fixture-game","title":"Fixture","installState":"ready", "launchTools":{
            "dualSenseCompatibility":true,"dualShock4Compatibility":false,"mangoHud":true,"launchOptions":"TEST=1 %command%"}}]}));
    let (wire, frames) = crate::wire::Wire::capturing_for_tests();
    let ready = &crate::domain::connection::Connection::Ready;
    assert_eq!(ui.get_settings_controller_title(), "Controllers");
    assert!(ui.get_settings_controller_defaults().iter().all(|row| row.enabled && !row.checked));
    let mut pixels = vec![Rgb8Pixel::default(); 1440 * 1100];
    for _ in 0..8 {
        clock.set(clock.get() + Duration::from_millis(40));
        slint::platform::update_timers_and_animations();
        window.draw_if_needed(|r| { r.render(&mut pixels, 1440); });
    }
    let positions = hits.borrow();
    assert!(positions[&6110].1 < positions[&6126].1 && positions[&6126].1 < positions[&6127].1 && positions[&6127].1 < positions[&6184].1);
    let (x, y) = positions[&6127];
    drop(positions);
    let position = slint::LogicalPosition::new(x, y);
    for event in [WindowEvent::PointerMoved { position }, WindowEvent::PointerPressed { position, button: PointerEventButton::Left }, WindowEvent::PointerReleased { position, button: PointerEventButton::Left }] {
        ui.window().dispatch_event(event);
    }
    let (action, key, value) = emitted.borrow_mut().pop().unwrap();
    assert_eq!((action.as_str(), key.as_str(), value.as_str()), ("settings-controller-default", "dualShock4Compatibility", "true"));
    c.intent(&ui, &wire, "fixture", ready, &action, &key, &value);
    let request: Value = serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"], "update-settings");
    assert_eq!(request["args"], json!([{"dualShock4Compatibility":true}]));
    assert!(ui.get_settings_controller_defaults().iter().all(|row| !row.enabled && !row.checked));
    let id = request["id"].as_str().unwrap();
    wire.complete_request(id);
    c.response(&ui, &wire, id, true, &json!({"firstRunCompleted":true,"interfaceLanguage":"en","dualShock4Compatibility":true}), None);
    assert!(ui.get_settings_controller_defaults().row_data(1).unwrap().checked);

    c.open_game_settings(&ui, &wire, "fixture-game");
    let locales: Value = serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(locales["method"], "game-locales");
    c.paint(&ui);
    let tools = ui.get_game_settings_launch_tools();
    assert_eq!(tools.dual_sense.value, "Enabled");
    assert_eq!(tools.dual_shock.value, "Use global default");
    assert_eq!(tools.dual_shock.options.row_count(), 3);
    assert!(tools.dual_shock.help.contains("054c:09cc"));
    c.intent(&ui, &wire, "fixture", ready, "game-controller-select", "dualSenseCompatibility", "Use global default");
    assert!(!ui.get_picker_open());
    assert_eq!(ui.get_game_settings_launch_tools().dual_sense.value, "Use global default");
    ui.set_pad(true);
    c.intent(&ui, &wire, "fixture", ready, "game-controller-picker", "dualShock4Compatibility", "");
    assert!(ui.get_picker_open());
    c.intent(&ui, &wire, "fixture", ready, "picker-cancel", "", "");
    assert_eq!(ui.get_game_settings_launch_tools().dual_shock.value, "Use global default");
    c.intent(&ui, &wire, "fixture", ready, "game-controller-picker", "dualShock4Compatibility", "");
    c.intent(&ui, &wire, "fixture", ready, "picker-pick", "disabled", "");
    assert_eq!(ui.get_game_settings_launch_tools().dual_shock.value, "Disabled");
    assert!(frames.try_recv().is_err(), "Selections edit only the draft until Save");
    c.intent(&ui, &wire, "fixture", ready, "dialog-confirm", "", "");
    let request: Value = serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"], "update-game");
    assert_eq!(request["args"][0], "fixture-game");
    let tools = &request["args"][1]["launchTools"];
    assert!(tools.get("dualSenseCompatibility").is_none());
    assert_eq!(tools["dualShock4Compatibility"], "disabled");
    assert_eq!(tools["mangoHud"], true);
    assert_eq!(tools["launchOptions"], "TEST=1 %command%");
}

#[test]
fn launcher_polish_queue_updates_immediately_and_steam_switch_keeps_its_scope() {
    use serde_json::{json,Value};
    use slint::Model;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:Rc::new(Cell::new(Duration::ZERO))})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1440,940));
    let mut c=Controller::new(crate::i18n::Lang::new("en"));
    c.implemented.extend(["update-installed-game","update-settings"].map(str::to_owned));
    c.page="downloads".into();
    c.apply_snapshot(&ui,&json!({"settings":{"firstRunCompleted":true},"editableSettings":["autoAddGamesToSteam"],"auth":{"stored":true,"username":"fixture"},
        "games":[{"id":"game","title":"One","installState":"ready","storeId":"9NBLGGH4R315","installedVersion":"1.0.0.0"}],
        "gameUpdates":{"game":{"available":true,"latestVersion":"2.0.0.0"}},"downloads":[{"id":"install","kind":"install","status":"queued"},{"id":"patch","gameId":"other","kind":"update","status":"paused"}]}));
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let ready=&crate::domain::connection::Connection::Ready;
    assert_eq!(ui.get_queue_rows().iter().map(|r|r.id.to_string()).collect::<Vec<_>>(),["install"]);
    c.intent(&ui,&wire,"fixture",ready,"queue-tab","updates","");
    assert_eq!(ui.get_queue_rows().iter().map(|r|r.id.to_string()).collect::<Vec<_>>(),["patch"]);
    assert_eq!(ui.get_queue_update_rows().row_data(0).unwrap().version,"1.0.0.0 → 2.0.0.0");
    c.intent(&ui,&wire,"fixture",ready,"queue-update","game","");
    assert!(c.dialog.is_none());
    let update:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(update["method"],"update-installed-game");assert_eq!(update["args"],json!(["game"]));
    c.intent(&ui,&wire,"fixture",ready,"queue-update","game","");
    assert!(frames.try_recv().is_err(),"Do not queue a duplicate while waiting for Core");
    c.page="settings".into();c.paint(&ui);
    assert!(!ui.get_settings_auto_steam_on());
    c.intent(&ui,&wire,"fixture",ready,"settings-auto-steam","","true");
    let req:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(req["method"],"update-settings");assert_eq!(req["args"],json!([{"autoAddGamesToSteam":true}]));
    let id=req["id"].as_str().unwrap();wire.complete_request(id);
    c.response(&ui,&wire,id,true,&json!({"firstRunCompleted":true,"autoAddGamesToSteam":true}),None);
    assert!(ui.get_settings_auto_steam_on());
}

#[test]
fn launcher_error_toast_is_above_social_at_the_bottom_right() {
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(900,660));ui.show().unwrap();
    ui.set_booting(false);ui.set_toast_visible(true);ui.set_toast_kind("error".into());ui.set_toast_message("Test error".into());
    let seen=Rc::new(Cell::new(None));let observed=seen.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,w,h,enabled|{if enabled&&id==1050{observed.set(Some((x+w/2.,y+h/2.)));}});
    let mut pixels=vec![Rgb8Pixel::default();900*660];
    for _ in 0..5 {clock.set(clock.get()+Duration::from_millis(32));slint::platform::update_timers_and_animations();window.request_redraw();window.draw_if_needed(|r|{r.render(&mut pixels,900);});}
    let (x,y)=seen.get().unwrap();
    assert!(x>840. && y>610.,"Toast close geometry at ({x},{y})");
    let background=pixels[640*900+844];
    assert_eq!((background.r,background.g,background.b),(52,34,37),"Toast background covers the Social shortcut");
}

#[test]
fn launcher_polish_chat_opens_with_latest_message_visible() {
    use slint::platform::WindowEvent;
    use slint::{LogicalPosition,VecModel};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let chat=crate::generated::DesktopChat::new().unwrap();
    window.set_size(PhysicalSize::new(500,660));chat.show().unwrap();
    let mut draw=||{
        let mut pixels=vec![Rgb8Pixel::default();500*660];
        window.request_redraw();
        for _ in 0..5 {
            clock.set(clock.get()+Duration::from_millis(32));
            slint::platform::update_timers_and_animations();
            window.request_redraw();window.draw_if_needed(|r|{r.render(&mut pixels,500);});
        }
        pixels[500*85..500*560].iter().filter(|p|(p.r,p.g,p.b)==(0,109,59)).count()
    };
    draw();
    let messages=(0..35).map(|i|crate::generated::SocialMessage{
        id:format!("message-{i}").into(),
        text:if i==34{"The last message is the only one with a green bubble.".into()}else{format!("Earlier message {i}").into()},
        time:"09:00".into(),mine:i==34,filtered:false,
    }).collect::<Vec<_>>();
    chat.set_messages(Rc::new(VecModel::from(messages)).into());
    assert!(draw()>500,"Last bubble is visible after the first transcript load, without moving the wheel");
    let position=LogicalPosition::new(250.,350.);
    chat.window().dispatch_event(WindowEvent::PointerMoved{position});
    chat.window().dispatch_event(WindowEvent::PointerScrolled{position,delta_x:0.,delta_y:420.});
    assert_eq!(draw(),0,"Can still scroll up and read older messages");
}

#[test]
fn saved_data_offer_is_automatic_after_setup_once_per_process() {
    use serde_json::{json,Value};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    for (initialized,dismissed,eligible) in [(false,false,true),(true,false,true),(true,false,false),(true,true,true)] {
        let (wire,frames)=crate::wire::Wire::capturing_for_tests();
        let mut c=Controller::new(crate::i18n::Lang::new("en"));
        c.implemented.extend(["preview-save-import","dismiss-save-import"].map(str::to_owned));
        let mut state=json!({"settings":{"firstRunCompleted":initialized},"saveImportOfferDismissed":dismissed,"auth":{"stored":false},"games":[]});
        c.apply_snapshot(&ui,&state);
        ui.set_booting(false);
        if !initialized {
            c.frame(&ui,&wire);
            assert!(frames.try_recv().is_err());assert!(c.dialog.is_none());
            state["settings"]["firstRunCompleted"]=true.into();
            c.apply_snapshot(&ui,&state);
        }
        c.frame(&ui,&wire);
        if dismissed {
            assert!(frames.try_recv().is_err());assert!(c.dialog.is_none());
            continue;
        }
        let frame=frames.try_recv().expect("one automatic legacy scan");
        let req:Value=serde_json::from_slice(&frame[4..]).unwrap();
        assert_eq!(req["method"],"preview-save-import");assert_eq!(req["args"],json!([true]));
        c.frame(&ui,&wire);assert!(frames.try_recv().is_err(),"do not duplicate an in-flight scan");
        let id=req["id"].as_str().unwrap();wire.complete_request(id);
        c.response(&ui,&wire,id,true,&json!({"gameCount":usize::from(eligible),"review":"inert","destination":"/fixture/compatdata"}),None);
        c.frame(&ui,&wire);
        assert_eq!(c.dialog.as_ref().is_some_and(|dialog|dialog.kind=="save-import-preview"),eligible);
        assert!(frames.try_recv().is_err(),"preview alone must not start an import");
        if eligible {
            c.intent(&ui,&wire,"fixture",&crate::domain::connection::Connection::Ready,"dialog-cancel","","");
            let dismissal:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
            assert_eq!(dismissal["method"],"dismiss-save-import");assert_eq!(dismissal["args"],json!([]));
        }
        c.frame(&ui,&wire);
        assert!(frames.try_recv().is_err());assert!(c.dialog.is_none());
    }
}

#[test]
fn saved_data_offer_confirms_exact_review_and_reports_deferred_activation() {
    use serde_json::{json,Value};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    let ready=&crate::domain::connection::Connection::Ready;
    for success in [false,true] {
        let (wire,frames)=crate::wire::Wire::capturing_for_tests();
        let mut c=Controller::new(crate::i18n::Lang::new("en"));
        c.implemented.extend(["preview-save-import","apply-save-import"].map(str::to_owned));
        c.apply_snapshot(&ui,&json!({"settings":{"firstRunCompleted":true},"games":[]}));
        ui.set_booting(false);c.frame(&ui,&wire);
        let discovery:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
        assert_eq!(discovery["method"],"preview-save-import");
        let id=discovery["id"].as_str().unwrap();wire.complete_request(id);
        c.response(&ui,&wire,id,true,&json!({"gameCount":2,"review":"sealed-fixture","destination":"/fixture/compatdata"}),None);
        c.frame(&ui,&wire);assert!(frames.try_recv().is_err());
        c.intent(&ui,&wire,"fixture",ready,"dialog-confirm","forged-target","forged-value");
        let apply:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
        assert_eq!(apply["method"],"apply-save-import");assert_eq!(apply["args"],json!(["sealed-fixture"]));
        c.intent(&ui,&wire,"fixture",ready,"dialog-confirm","","");assert!(frames.try_recv().is_err());
        let id=apply["id"].as_str().unwrap();wire.complete_request(id);
        if success {
            c.response(&ui,&wire,id,true,&json!({"imported":2,"keptOriginals":true,"activationPending":true}),None);
            assert_eq!(ui.get_dialog_title(),"Saved data copied");
            let detail=ui.get_dialog_detail();
            assert!(detail.contains("Game prefixes copied: 2"));
            assert!(detail.contains("first select Play with a compatible Nexus runtime"));
            assert!(detail.contains("original saves were kept"));
        } else {
            let error=json!({"message":"Fixture refusal"});
            c.response(&ui,&wire,id,false,&Value::Null,Some(&error));
            assert_eq!(ui.get_dialog_title(),"Import did not finish");
            assert!(ui.get_dialog_detail().contains("Restart Nexus to review the saved data again."));
        }
        c.intent(&ui,&wire,"fixture",ready,"dialog-cancel","","");
        c.frame(&ui,&wire);
        assert!(frames.try_recv().is_err());assert!(c.dialog.is_none());
    }
}

#[test]
fn cancel_download_delete_needs_exact_review_and_explicit_confirmation() {
    use serde_json::{json,Value};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let mut c=Controller::new(crate::i18n::Lang::new("en"));c.page="downloads".into();
    let ready=&crate::domain::connection::Connection::Ready;
    c.implemented.extend(["download-cancel-options","cancel-download"].map(str::to_owned));
    c.apply_snapshot(&ui,&json!({"settings":{"firstRunCompleted":true},"downloads":[{"id":"test-install","title":"Fixture","destination":"/fixture/game","status":"running","kind":"install","canCancel":true}]}));
    c.intent(&ui,&wire,"fixture",ready,"queue-cancel","test-install","");
    assert!(c.dialog.as_ref().unwrap().danger.is_none());
    let req:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();assert_eq!(req["method"],"download-cancel-options");
    let id=req["id"].as_str().unwrap();wire.complete_request(id);
    c.response(&ui,&wire,id,true,&json!({"id":"test-install","path":"/fixture/game","review":"1:2:3"}),None);
    assert!(c.dialog.as_ref().unwrap().danger.is_some());assert!(frames.try_recv().is_err());
    assert!(ui.get_dialog_show_confirm());assert!(!ui.get_dialog_delete_checked());
    let title=ui.get_dialog_title();
    c.intent(&ui,&wire,"fixture",ready,"dialog-danger","","");assert!(frames.try_recv().is_err());
    c.intent(&ui,&wire,"fixture",ready,"dialog-delete-check","","true");
    assert_eq!(ui.get_dialog_title(),title);assert!(ui.get_dialog_delete_checked());
    c.intent(&ui,&wire,"fixture",ready,"dialog-danger","","");
    let req:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();assert_eq!(req["method"],"cancel-download");
    assert_eq!(req["args"],json!(["test-install","delete-files","1:2:3"]));
    let id=req["id"].as_str().unwrap();wire.complete_request(id);
    c.response(&ui,&wire,id,true,&json!({"cancelled":true,"keptFiles":false}),None);
    assert!(c.dialog.is_none());
    c.apply_snapshot(&ui,&json!({"settings":{"firstRunCompleted":true},"downloads":[{"id":"recover","title":"Interrupted fixture","destination":"/fixture/game","status":"paused","kind":"install","recovered":true,"canResumeRecovered":true}]}));
    c.intent(&ui,&wire,"fixture",ready,"queue-cancel","recover","");
    let check:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();assert_eq!(check["method"],"download-cancel-options");
    let id=check["id"].as_str().unwrap();wire.complete_request(id);
    c.response(&ui,&wire,id,true,&json!({"id":"recover","path":"/fixture/game","review":"4:5:6"}),None);
    assert_eq!(ui.get_dialog_confirm(),"Keep files");assert!(!ui.get_dialog_delete_checked());
    c.intent(&ui,&wire,"fixture",ready,"dialog-confirm","","");
    assert!(c.dialog.is_none());assert!(frames.try_recv().is_err(),"keeping paused files needs no cancellation RPC");

    c.intent(&ui,&wire,"fixture",ready,"queue-cancel","recover","");
    let check:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    let id=check["id"].as_str().unwrap();wire.complete_request(id);
    c.response(&ui,&wire,id,true,&json!({"id":"recover","path":"/fixture/game","dismissReview":"4:5:6",
        "deleteBlocked":crate::core::game_removal::DOWNLOAD_PROTECTED}),None);
    assert_eq!(ui.get_dialog_confirm(),"Remove from Downloads");
    assert!(!ui.get_dialog_show_danger());assert!(ui.get_dialog_delete_check_label().is_empty());
    assert!(ui.get_dialog_detail().contains("may contain saves"));
    c.intent(&ui,&wire,"fixture",ready,"dialog-danger","","");assert!(frames.try_recv().is_err());
    c.intent(&ui,&wire,"fixture",ready,"dialog-confirm","","");
    let req:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(req["method"],"cancel-download");
    assert_eq!(req["args"],json!(["recover","dismiss-checkpoint","/fixture/game","4:5:6"]));
    let id=req["id"].as_str().unwrap();wire.complete_request(id);
    c.response(&ui,&wire,id,true,&json!({"removedFromDownloads":true,"keptFiles":true}),None);
    assert!(c.dialog.is_none());

    // An older reply for the same path must not arm a reopened dialog.
    c.intent(&ui,&wire,"fixture",ready,"queue-cancel","recover","");
    let old:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    c.intent(&ui,&wire,"fixture",ready,"dialog-cancel","","");
    c.intent(&ui,&wire,"fixture",ready,"queue-cancel","recover","");
    let current:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    let id=old["id"].as_str().unwrap();wire.complete_request(id);
    c.response(&ui,&wire,id,true,&json!({"id":"recover","path":"/fixture/game","review":"7:8:9","dismissReview":"4:5:6"}),None);
    assert!(!ui.get_dialog_show_danger());assert_eq!(ui.get_dialog_confirm(),"Keep files");
    let id=current["id"].as_str().unwrap();wire.complete_request(id);
    c.response(&ui,&wire,id,true,&json!({"id":"recover","path":"/fixture/game","dismissReview":"4:5:6"}),None);
    assert_eq!(ui.get_dialog_confirm(),"Remove from Downloads");
    c.apply_snapshot(&ui,&json!({"settings":{"firstRunCompleted":true},"downloads":[{"id":"recover","title":"Interrupted fixture","destination":"/fixture/game","status":"running","kind":"install","canCancel":true}]}));
    c.intent(&ui,&wire,"fixture",ready,"dialog-confirm","","");
    assert!(frames.try_recv().is_err(),"A stale Remove action must never cancel a newly running transfer");
    assert!(c.dialog.is_none());
}

#[test]
fn compiled_install_location_has_one_dropdown_without_search() {
    use crate::generated::{Focus,InstallContentRow};
    use slint::{LogicalPosition,platform::{PointerEventButton,WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(980,720));ui.show().unwrap();
    ui.set_booting(false);ui.set_install_content_open(true);ui.set_install_location_step(true);
    ui.set_install_location_label("Game library".into());ui.set_install_location_name("Default library".into());
    ui.set_install_location_detail("/default/path\n506 GiB free".into());
    ui.set_dialog_title("Installation location".into());ui.set_dialog_detail("Select a game library.".into());
    ui.set_dialog_confirm("Install".into());ui.set_dialog_cancel("Back".into());ui.set_dialog_show_confirm(true);ui.set_dialog_confirm_enabled(true);
    let row=|id:&str,title:&str,detail:&str,checked,enabled|InstallContentRow{content_id:id.into(),title:title.into(),detail:detail.into(),checked,enabled};
    ui.set_install_content_items(crate::ui::models::model(vec![row("default","Default library","/default/path\n506 GiB free",true,true),row("games","Other drive","/mnt/Archive/Stuff\n50 GiB free",false,true),row("offline","Offline drive","/mnt/offline\nOffline",false,false)]));
    let hits=Rc::new(RefCell::new(std::collections::BTreeMap::new()));let observed=hits.clone();
    ui.global::<Focus>().on_publish(move|_,id,_,x,y,w,h,enabled|{if matches!(id,8821|8822|11899|11900|11901|11902) {observed.borrow_mut().insert(id,(x+w/2.,y+h/2.,enabled));}});
    let chosen=Rc::new(RefCell::new(Vec::<String>::new()));let out=chosen.clone();let weak=ui.as_weak();
    ui.on_intent(move|action,target,_|{if action=="install-library-select" {out.borrow_mut().push(target.to_string());if let Some(ui)=weak.upgrade(){ui.set_install_location_name("Other drive".into());}}});
    let mut pixels=vec![Rgb8Pixel::default();980*720];
    let mut draw=||{for _ in 0..6 {clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();window.draw_if_needed(|renderer|{renderer.render(&mut pixels,980);});}};
    let click=|id|{let (x,y,_)=hits.borrow()[&id];let position=LogicalPosition::new(x,y);
        for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}]{ui.window().dispatch_event(event);}};
    draw();assert!(!hits.borrow().contains_key(&11900));click(8821);draw();
    assert!(hits.borrow()[&11900].2);assert!(hits.borrow()[&11901].2);assert!(!hits.borrow()[&11902].2);assert!(!hits.borrow()[&11899].2);
    click(11902);draw();assert!(chosen.borrow().is_empty());
    assert!(!hits.borrow().contains_key(&8822),"the open list must not create or focus a search field");
    click(11901);draw();assert_eq!(&*chosen.borrow(),&["games"]);assert_eq!(ui.get_install_location_name(),"Other drive");assert!(hits.borrow()[&11899].2);
}

#[test]
fn compiled_cancel_dialog_clicks_checkbox_and_delete_in_place() {
    use serde_json::{json,Value};
    use slint::{LogicalPosition,platform::{PointerEventButton,WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(980,720));ui.show().unwrap();
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    {let mut c=ctrl.borrow_mut();c.page="downloads".into();c.implemented.extend(["download-cancel-options","cancel-download"].map(str::to_owned));
        c.apply_snapshot(&ui,&json!({"settings":{"firstRunCompleted":true},"downloads":[{"id":"fixture","title":"Fixture","destination":"/fixture/download","status":"paused","kind":"install","recovered":true,"canResumeRecovered":true}]}));}
    let hits=Rc::new(RefCell::new(std::collections::BTreeMap::new()));let observed=hits.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,w,h,enabled|{
        if matches!(id,8825|8840) && enabled {observed.borrow_mut().insert(id,(x+w/2.,y+h/2.));}
    });
    let c=ctrl.clone();let w=wire.clone();let weak=ui.as_weak();ui.on_intent(move|action,target,value|{
        if let Some(ui)=weak.upgrade(){c.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}
    });
    let receive=||->Value {serde_json::from_slice(&frames.try_recv().expect("exact cancel RPC")[4..]).unwrap()};
    let mut pixels=vec![Rgb8Pixel::default();980*720];
    let mut draw=||{for _ in 0..6 {clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();window.draw_if_needed(|renderer|{renderer.render(&mut pixels,980);});}};
    let click=|id|{let (x,y)=*hits.borrow().get(&id).unwrap_or_else(||panic!("real modal control {id} must be visible"));let position=LogicalPosition::new(x,y);
        for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}]{ui.window().dispatch_event(event);}};
    ui.invoke_intent("queue-cancel".into(),"fixture".into(),"".into());
    let preview=receive();let id=preview["id"].as_str().unwrap();wire.complete_request(id);
    ctrl.borrow_mut().response(&ui,&wire,id,true,&json!({"id":"fixture","path":"/fixture/download","review":"1:2:3"}),None);draw();
    let title=ui.get_dialog_title();click(8840);draw();
    assert!(ui.get_dialog_delete_hint().contains("Tick the box"));assert!(frames.try_recv().is_err());
    click(8825);draw();assert!(ui.get_dialog_delete_checked());assert!(ui.get_dialog_delete_hint().is_empty());
    click(8840);draw();assert_eq!(ui.get_dialog_title(),title);assert!(ui.get_dialog_busy());
    assert!(ui.get_dialog_progress_note().contains("Stopping the download"));
    let request=receive();assert_eq!(request["method"],"cancel-download");assert_eq!(request["args"],json!(["fixture","delete-files","1:2:3"]));
    assert!(frames.try_recv().is_err());
    let id=request["id"].as_str().unwrap();wire.complete_request(id);
    ctrl.borrow_mut().response(&ui,&wire,id,false,&Value::Null,Some(&json!({"message":"Fixture rejection"})));draw();
    assert!(!ui.get_dialog_busy());assert!(!ui.get_dialog_delete_checked());assert!(!ui.get_dialog_show_danger());assert!(ui.get_dialog_detail().contains("Fixture rejection"));
}

#[test]
fn library_install_pointer_and_pad_work_through_both_steps_and_pending_plan() {
    use crate::controller::UiInput;
    use crate::input::{Direction,PadAction};
    use serde_json::{json, Value};
    use slint::Model;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform { window: window.clone(), clock: clock.clone() })).unwrap();
    let ui = crate::generated::App::new().unwrap();
    ui.set_booting(false);
    window.set_size(PhysicalSize::new(1280, 900));
    ui.show().unwrap();
    let ctrl = Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let (wire, frames) = crate::wire::Wire::capturing_for_tests();
    let reports = Rc::new(RefCell::new(Vec::new()));
    let out = reports.clone();
    ui.global::<crate::generated::Focus>().on_publish(move |generation,id,layer,x,y,width,height,enabled| {
        out.borrow_mut().push(FocusRectDto {generation,id,layer,x,y,width,height,enabled});
    });
    let c = ctrl.clone(); let weak = ui.as_weak(); let w = wire.clone();
    ui.on_intent(move|action,target,value| {
        if crate::scene_input::intent_allowed() { if let Some(ui)=weak.upgrade() {
            c.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);
        }}
    });
    let c=ctrl.clone(); let weak=ui.as_weak();
    ui.global::<crate::generated::Focus>().on_request(move|id,_| {
        if crate::scene_input::focus_requested(id) {
            if let Some(ui)=weak.upgrade() { c.borrow_mut().focus_moved(&ui,id); }
        }
    });
    let mut pixels=vec![Rgb8Pixel::default();1280*900];
    let mut frame = || {
        for _ in 0..4 {
            clock.set(clock.get()+Duration::from_millis(20)); slint::platform::update_timers_and_animations();
            window.draw_if_needed(|r| { r.render(&mut pixels,1280); });
            let mut c=ctrl.borrow_mut(); for rect in reports.borrow_mut().drain(..) { c.publish_geometry(rect); } c.flush_geometry();
        }
    };
    let click = |id| {
        let rect = { let mut c=ctrl.borrow_mut(); c.focus_moved(&ui,id); c.activation_rect(id,c.paint_generation,&ui).unwrap() };
        crate::app::activate_scene_control(&ui,id,rect);
    };
    let press = |action, target| {
        let effect=ctrl.borrow_mut().pad_action(&ui,&wire,action);
        if action==PadAction::Accept {
            let Some(UiInput::Activate(id,generation))=effect else {panic!("no target for pad Accept, expected {target}")};
            assert_eq!(id,target);
            let rect=ctrl.borrow().activation_rect(id,generation,&ui).unwrap();
            crate::app::activate_scene_control(&ui,id,rect);
        } else {
            assert_eq!(ctrl.borrow().focused,target);
        }
    };
    let take = || serde_json::from_slice::<Value>(&frames.try_recv().unwrap()[4..]).unwrap();
    let answer = |request:&Value, result:Value| {
        let id=request["id"].as_str().unwrap(); wire.complete_request(id); ctrl.borrow_mut().response(&ui,&wire,id,true,&result,None);
    };
    const ID:&str="9AAAAAAAAAAA";
    {
        let mut c=ctrl.borrow_mut();
        c.implemented.extend(["account-library","install-plan","start-install"].map(str::to_owned));
        let mut active=json!({"settings":{"firstRunCompleted":true,"market":"US"},"auth":{"stored":true,"username":"fixture"},"credentialStore":{"provider":"portable"}});
        active[crate::core_game_content::INSTALL_ACTIVE]=true.into();
        c.apply_snapshot(&ui,&active);
        c.navigate_live(&ui,&wire,"library");
    }
    let first=take(); assert_eq!(first["method"],"account-library");
    answer(&first,json!({"products":[{"productId":ID,"title":"Fixture PC game","access":"owned","installability":"supported"}]}));
    frame();
    let card = ui.get_library_rows().row_data(0).unwrap().cards.row_data(0).unwrap();
    for i in 0..crate::wire::MAX_INFLIGHT { wire.reserve(&format!("art-{i}"),crate::core_catalog::ARTWORK).unwrap(); }
    click(card.action_id);
    assert!(ui.get_dialog_open() && !ui.get_dialog_show_confirm());
    assert_eq!(ui.get_dialog_title(),"Preparing installation");
    let from_card=take(); assert_eq!(from_card["method"],"install-plan"); assert_eq!(from_card["args"],json!([ID]));
    const CONTENT:&str="12345678-1234-abcd-9876-123456789abc";
    const ADDON:&str="22345678-1234-abcd-9876-123456789abc";
    let plan=json!({"rootProductId":ID,"market":"US","choices":[
        {"contentId":CONTENT,"title":"Fixture PC game","downloadBytes":100,"installBytes":200,"addons":[
            {"contentId":ADDON,"productId":"9BBBBBBBBBBB","title":"Fixture add-on","installable":true,"downloadBytes":10,"installBytes":20}
        ]}],"gameLibraries":{"defaultId":"hdd","locations":[
            {"id":"default","name":"Built-in library","path":"/home/fixture/.local/share/nexus/Games","available":true,"availableBytes":50},
            {"id":"hdd","name":"HDD_DATA","path":"/fixture/HDD_DATA/Games","available":true,"availableBytes":1000}
        ]}});
    ui.set_pad(true);ui.global::<crate::generated::Focus>().set_pad(true);
    ctrl.borrow_mut().pad_mode=true;
    frame();
    for _ in 0..3 {
        // Host flushes publications after these repaints, before it samples A.
        let mut c=ctrl.borrow_mut();c.paint_artwork(&ui);c.flush_geometry();
        assert!(c.activation_rect(8800,c.paint_generation,&ui).is_some(),"Cancel must remain actionable while install-plan is pending");
    }
    press(PadAction::Accept,8800);answer(&from_card,plan.clone());
    assert!(!ui.get_dialog_open() && !ui.get_install_content_open());
    frame(); click(card.focus_id); frame(); assert!(ui.get_detail_open() && ui.get_detail_play_enabled());
    click(7210); assert_eq!(ui.get_dialog_title(),"Preparing installation");
    let from_detail=take(); assert_eq!(from_detail["method"],"install-plan"); assert_eq!(from_detail["args"],json!([ID]));
    answer(&from_detail,plan); assert!(ui.get_install_content_open());
    frame();
    let row={let c=ctrl.borrow();c.activation_rect(11901,c.paint_generation,&ui)
        .unwrap_or_else(||panic!("first selectable row: focused={}, rows={}",c.focused,ui.get_install_content_items().row_count()))};
    assert!(row.bottom-row.top>=68.,"focus and hit target span the outer add-on card");
    press(PadAction::Accept,11901);
    assert!(ui.get_install_content_items().row_data(1).unwrap().checked);
    frame();press(PadAction::Direction(Direction::Down),11898);
    press(PadAction::Direction(Direction::Right),11899);press(PadAction::Accept,11899);frame();
    assert!(ui.get_install_location_step());
    assert_eq!(ui.get_install_location_name(),"HDD_DATA");
    press(PadAction::Accept,8821);frame();
    press(PadAction::Direction(Direction::Down),11900);press(PadAction::Accept,11900);frame();
    assert_eq!(ui.get_install_location_name(),"Built-in library");
    assert!(ui.get_install_location_detail().contains("/.local/share/"));
    assert!(!ui.get_dialog_show_confirm(),"not enough space in the built-in library");
    assert!(!ui.get_install_library_dropdown_open());
    press(PadAction::Accept,8821);frame();
    press(PadAction::Direction(Direction::Down),11900);
    press(PadAction::Back,8821);frame();
    assert!(ui.get_install_location_step() && !ui.get_install_library_dropdown_open());
    press(PadAction::Accept,8821);frame();
    press(PadAction::Direction(Direction::Down),11900);press(PadAction::Direction(Direction::Down),11901);
    press(PadAction::Accept,11901);frame();
    assert_eq!(ui.get_install_location_name(),"HDD_DATA");
    assert!(ui.get_dialog_show_confirm());
    assert_eq!(ui.get_dialog_confirm(),"Add to queue");
    assert!(ui.get_install_content_summary().contains("Waits in the download queue."));
    assert!(frames.try_recv().is_err(),"Opening the preview is not consent to download");
    for i in 0..crate::wire::MAX_INFLIGHT { assert!(wire.complete_request(&format!("art-{i}"))); }
    // Explicit pointer activation of the final button checks the selected
    // stable library ID without any real download or library writes.
    click(11899);
    let request=take();assert_eq!(request["method"],"start-install");
    assert_eq!(request["args"][0]["libraryId"],"hdd");
    assert_eq!(request["args"][0]["selectedAddons"],json!([{"productId":"9BBBBBBBBBBB","contentId":ADDON}]));
}

#[test]
fn detail_play_is_sent_when_background_rpc_slots_are_full() {
    use serde_json::{json,Value};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    for i in 0..crate::wire::MAX_INFLIGHT {wire.reserve(&format!("background-{i}"),"catalog-search").unwrap();}
    let mut c=Controller::new(crate::i18n::Lang::new("en"));
    c.implemented.extend(["game-runtime-readiness","game-launch-options","launch-game","cancel-game"].map(str::to_owned));
    c.apply_snapshot(&ui,&json!({"portablePlay":true,"settings":{"firstRunCompleted":true},"games":[{"id":"fixture","title":"Fixture game","path":"/fixture/game","installState":"ready"}]}));
    c.open_game_detail(&ui,&wire,"fixture");
    assert!(ui.get_detail_play_enabled());assert!(ui.get_detail_problem().is_empty());
    c.intent(&ui,&wire,"fixture",&crate::domain::connection::Connection::Ready,"detail-play","","");
    let request:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"launch-game");assert_eq!(request["args"],json!(["fixture"]));
    assert!(wire.reserve("extra-play","launch-game").is_err());assert!(wire.reserve("stop-owned-game","cancel-game").is_ok());
    assert!(wire.reserve("another-stop","cancel-game").is_err());assert!(wire.reserve("more-background","catalog-search").is_err());
    let id=request["id"].as_str().unwrap();wire.complete_request(id);
    c.response(&ui,&wire,id,false,&Value::Null,Some(&json!({"code":"GAME_LAUNCH_FAILED","message":"Fixture: a precise launch failure"})));
    assert!(ui.get_detail_problem().contains("a precise launch failure"));
}

#[test]
fn rapid_recent_reopen_preserves_the_pending_exact_runtime_probe() {
    use serde_json::{json,Value};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window,clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let mut c=Controller::new(crate::i18n::Lang::new("en"));
    c.implemented.extend(["game-runtime-readiness","launch-game"].map(str::to_owned));
    c.apply_snapshot(&ui,&json!({"portablePlay":true,"settings":{"firstRunCompleted":true},"games":[{"id":"test","title":"Fixture","path":"/fixture/game","installState":"ready","lastPlayed":"2026-11-22T15:00:00Z"}]}));
    for _ in 0..5 {c.open_game_detail(&ui,&wire,"test");}
    let request:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();assert_eq!(request["method"],"game-runtime-readiness");
    assert!(frames.try_recv().is_err());assert!(ui.get_detail_problem().is_empty());
    let id=request["id"].as_str().unwrap();wire.complete_request(id);c.response(&ui,&wire,id,true,&json!(true),None);
    assert!(ui.get_detail_play_enabled());assert!(ui.get_detail_problem().is_empty());
}

#[test]
fn compiled_component_update_preview_apply_and_retry_use_exact_ids() {
    use serde_json::{json,Value};
    use slint::{LogicalPosition,platform::{PointerEventButton,WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1440,1050));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let state=json!({"settings":{"firstRunCompleted":true,"runtimeRoot":"/owned/inert-runtime"},"games":[]});
    {let mut c=ctrl.borrow_mut();c.page="settings".into();c.implemented.extend(["component-updates-plan".into(),"component-updates-apply".into(),"component-updates-retry".into()]);c.apply_snapshot(&ui,&state);}
    let hits=Rc::new(RefCell::new(std::collections::BTreeMap::new()));let observed=hits.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,w,h,enabled|{
        if matches!(id,6120|8830) && enabled {observed.borrow_mut().insert(id,(x+w/2.,y+h/2.));}
    });
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let c=ctrl.clone();let w=wire.clone();let weak=ui.as_weak();ui.on_intent(move|action,target,value|{
        if let Some(ui)=weak.upgrade(){c.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}
    });
    let mut pixels=vec![Rgb8Pixel::default();1440*1050];
    let mut draw=||{for _ in 0..6 {clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();window.draw_if_needed(|renderer|{renderer.render(&mut pixels,1440);});}};
    let click=|id|{let (x,y)=hits.borrow()[&id];let position=LogicalPosition::new(x,y);assert!((80.0..1000.0).contains(&y),"control y={y}");
        for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}]{ui.window().dispatch_event(event);}};
    let frame=||->Value {serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap()};
    let reply=|req:&Value,result:Value|{let id=req["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&result,None);};
    ctrl.borrow_mut().paint(&ui);draw();click(6120);draw();let request=frame();assert_eq!(request["method"],"component-updates-plan");
    let plan=json!({"id":"inert-plan","nativeApplySupported":true,"items":[{"id":"runtime-nexus","component":"runtime","label":"Standard runtime","state":"ready","currentVersion":"old","targetVersion":"new"},
        {"id":"backend","component":"backend","label":"Native SDK","state":"deferred","reason":"No native update channel"}]});
    reply(&request,plan.clone());draw();assert_eq!(ui.get_dialog_title(),"Component updates");assert!(ui.get_dialog_detail().contains("Standard runtime"));
    assert_eq!(ui.get_dialog_confirm(),"Update all");assert!(frames.try_recv().is_err());
    click(8830);draw();let request=frame();assert_eq!(request["method"],"component-updates-apply");assert_eq!(request["args"],json!(["inert-plan"]));
    assert_eq!(ui.get_dialog_title(),"Updating components");
    let mut applying=state.clone();applying["componentUpdates"]=json!({"running":true,"plan":plan,"phase":"Standard runtime"});
    ctrl.borrow_mut().apply_snapshot(&ui,&applying);draw();assert_eq!(ui.get_dialog_detail(),"Standard runtime");
    reply(&request,json!({"planId":"inert-plan","items":[{"id":"runtime-nexus","outcome":"failed-before-commit","committed":false,"retryable":true,"message":"Inert transfer failure"}]}));
    ctrl.borrow_mut().apply_snapshot(&ui,&state);draw();assert_eq!(ui.get_dialog_confirm(),"Retry component");assert!(ui.get_dialog_detail().contains("Inert transfer failure"));
    click(8830);draw();let request=frame();assert_eq!(request["method"],"component-updates-retry");assert_eq!(request["args"],json!(["inert-plan","runtime-nexus"]));
    assert!(frames.try_recv().is_err());
    eprintln!("[component-update-ui] check-and-confirm-clicked=true exact-plan-and-retry-ids=true actual-phase-and-retry-rendered=true");
}

#[test]
fn compiled_first_run_wizard_edits_selected_folder_and_keeps_optional_sign_in_separate() {
    use serde_json::{json,Value};
    use slint::{LogicalPosition,platform::{Key,PointerEventButton,WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1440,1050));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let start=json!({"settings":{"firstRunCompleted":false,"installRoot":"/fixture/Built-in Games"},"credentialStore":{"provider":"portable"},"auth":{"stored":false,"running":false},"games":[]});
    {let mut c=ctrl.borrow_mut();c.page="library".into();c.implemented.extend(["finish-local-setup","set-signin-browser","login","cancel-login"].into_iter().map(str::to_owned));c.apply_snapshot(&ui,&start);}
    let hits=Rc::new(RefCell::new(std::collections::BTreeMap::new()));let observed=hits.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,w,h,enabled|{
        if matches!(id,8090|8100|8101|8111|8120) {observed.borrow_mut().insert(id,((x+w/2.,y+h/2.),enabled));}
    });
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let actions=Rc::new(RefCell::new(Vec::new()));let out=actions.clone();let c=ctrl.clone();let w=wire.clone();let weak=ui.as_weak();
    let simulate_browser=Rc::new(Cell::new(true));let browser=simulate_browser.clone();
    ui.on_intent(move|action,target,value|{
        out.borrow_mut().push((action.to_string(),target.to_string()));
        // No desktop portal, browser or issue page opens in this offscreen test.
        if matches!(action.as_str(),"wizard-browse"|"wizard-repository") || (action=="wizard-sign-in" && browser.get()) {return;}
        if let Some(ui)=weak.upgrade(){c.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}
    });
    let mut pixels=vec![Rgb8Pixel::default();1440*1050];
    let mut draw=||{for _ in 0..6 {clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();window.draw_if_needed(|renderer|{renderer.render(&mut pixels,1440);});}};
    let at=|(x,y)|{assert!((80.0..1000.0).contains(&y),"control y={y}");let position=LogicalPosition::new(x,y);
        for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}]{ui.window().dispatch_event(event);}};
    let click=|id|{let (point,_)=hits.borrow()[&id];at(point);};
    let type_key=|text:slint::SharedString|{ui.window().dispatch_event(WindowEvent::KeyPressed{text:text.clone()});ui.window().dispatch_event(WindowEvent::KeyReleased{text});};
    ctrl.borrow_mut().paint(&ui);draw();assert!(ui.get_first_run());assert!(ui.get_wizard_start_enabled());
    at((40.,220.));assert!(actions.borrow().is_empty(),"The modal's outside area must block underlying navigation");
    click(8101);assert_eq!(actions.borrow().last().unwrap().0,"wizard-browse");
    click(8090);assert_eq!(actions.borrow().last().unwrap().0,"wizard-repository");
    click(8111);assert_eq!(actions.borrow().last().unwrap().0,"wizard-sign-in");assert!(frames.try_recv().is_err());
    let mut busy=start.clone();busy["auth"]["running"]=true.into();
    ctrl.borrow_mut().apply_snapshot(&ui,&busy);draw();assert!(!ui.get_wizard_start_enabled());
    simulate_browser.set(false);click(8111);draw();
    let receive=||->Value{serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap()};
    let cancel=receive();assert_eq!(cancel["method"],"cancel-login");assert_eq!(cancel["args"],json!([]));
    let id=cancel["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&json!({"cancelling":true}),None);
    ctrl.borrow_mut().apply_snapshot(&ui,&start);draw();
    click(8100);type_key(Key::End.into());type_key("/Folder".into());draw();
    let selected="/fixture/Built-in Games/Folder";
    assert_eq!(ui.get_wizard_install_root(),selected);assert!(ui.get_wizard_start_enabled());
    ctrl.borrow_mut().apply_snapshot(&ui,&start);draw();assert_eq!(ui.get_wizard_install_root(),selected,"An unrelated snapshot must keep the draft path");
    click(8120);draw();let request=receive();assert_eq!(request["method"],"finish-local-setup");assert_eq!(request["args"],json!([selected]));
    assert!(!ui.get_wizard_start_enabled());click(8120);assert!(frames.try_recv().is_err());
    let id=request["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,false,&Value::Null,Some(&json!({"message":"Choose an existing game folder"})));
    draw();assert!(ui.get_first_run() && ui.get_wizard_start_enabled());assert_eq!(ui.get_wizard_install_root(),selected);
    click(8120);draw();let request=receive();assert_eq!(request["args"],json!([selected]));
    let mut completed=start.clone();completed["settings"]=json!({"firstRunCompleted":true,"installRoot":selected});
    ctrl.borrow_mut().apply_snapshot(&ui,&completed);
    let id=request["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&completed["settings"],None);
    draw();assert!(!ui.get_first_run());assert!(frames.try_recv().is_err());
    eprintln!("[first-run-slnt] actual-text-edit-and-browse=true sign-in-and-issues-actions=true sign-in-cancel-routed=true start-sends-one-custom-path=true retry-keeps-draft=true no-authentication=true");
}

#[test]
fn compiled_offline_status_and_designation_confirmation_are_account_scoped() {
    use serde_json::{json,Value};
    use slint::{LogicalPosition,platform::{PointerEventButton,WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1440,1050));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let signed=|user:&str,player:&str|json!({"settings":{"firstRunCompleted":true},"games":[],"auth":{"stored":true,"username":user,"player":player,"running":false}});
    let player_only=json!({"settings":{"firstRunCompleted":true},"games":[],"auth":{"stored":false,"player":"player-only"}});
    {let mut c=ctrl.borrow_mut();c.page="settings".into();c.implemented.push("offline-permissions".into());c.apply_snapshot(&ui,&player_only);}
    let hit=Rc::new(RefCell::new(std::collections::HashMap::new()));let out=hit.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,w,h,enabled|{
        if matches!(id,6196|6197|8800|8830) && enabled {out.borrow_mut().insert(id,(x+w/2.,y+h/2.));}
    });
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let c=ctrl.clone();let w=wire.clone();let weak=ui.as_weak();ui.on_intent(move|action,target,value|{
        if let Some(ui)=weak.upgrade(){c.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}
    });
    let mut pixels=vec![Rgb8Pixel::default();1440*1050];
    let mut draw=||{for _ in 0..6 {clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();window.draw_if_needed(|renderer|{renderer.render(&mut pixels,1440);});}};
    let click=|id,draw:&mut dyn FnMut()|{let (x,y)=hit.borrow()[&id];if !(100.0..950.0).contains(&y){
        let pos=LogicalPosition::new(x,650.);ui.window().dispatch_event(WindowEvent::PointerMoved{position:pos});
        ui.window().dispatch_event(WindowEvent::PointerScrolled{position:pos,delta_x:0.,delta_y:560.-y});draw();}
        let (x,y)=hit.borrow()[&id];assert!((80.0..1000.0).contains(&y));let position=LogicalPosition::new(x,y);
        for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}]{ui.window().dispatch_event(event);}};
    let frame=||->Value{let request:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
        assert_eq!(request["method"],"offline-permissions");assert_eq!(request["args"],json!([]));request};
    let reply=|request:&Value,result:&Value|{let id=request["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,result,None);};
    ctrl.borrow_mut().frame(&ui,&wire);draw();assert!(!ui.get_settings_offline_visible());assert!(frames.try_recv().is_err());
    ctrl.borrow_mut().apply_snapshot(&ui,&signed("store-a","player-a"));
    ctrl.borrow_mut().frame(&ui,&wire);ctrl.borrow_mut().frame(&ui,&wire);draw();
    let first=frame();assert!(frames.try_recv().is_err());assert!(ui.get_settings_offline_busy());assert!(!ui.get_settings_offline_refresh_enabled());
    let enabled=json!({"enabled":true,"launchSupported":false,"remainingToggles":2,"maxToggles":3,"periodDays":365});
    reply(&first,&enabled);draw();assert_eq!(ui.get_settings_offline_status(),"ON");assert!(ui.get_settings_offline_quota().contains("2 of 3"));
    assert!(ui.get_settings_offline_limit().contains("not available"));
    let mut managing=signed("store-a","player-a"); managing["auth"]["running"]=true.into();managing["auth"]["action"]=crate::core_saved_accounts::READ.into();
    ctrl.borrow_mut().apply_snapshot(&ui,&managing);ctrl.borrow_mut().frame(&ui,&wire);draw();
    assert_eq!(ui.get_settings_offline_status(),"ON");assert!(!ui.get_settings_offline_refresh_enabled());assert!(frames.try_recv().is_err());
    ctrl.borrow_mut().apply_snapshot(&ui,&signed("store-a","player-a"));ctrl.borrow_mut().frame(&ui,&wire);draw();
    assert_eq!(ui.get_settings_offline_status(),"ON");assert!(ui.get_settings_offline_refresh_enabled());assert!(frames.try_recv().is_err());
    ctrl.borrow_mut().apply_snapshot(&ui,&signed("store-a","other-player"));ctrl.borrow_mut().frame(&ui,&wire);draw();
    assert_eq!(ui.get_settings_offline_status(),"ON");assert!(frames.try_recv().is_err());
    click(6196,&mut draw);draw();let old=frame();
    ctrl.borrow_mut().apply_snapshot(&ui,&signed("store-b","other-player"));ctrl.borrow_mut().frame(&ui,&wire);draw();
    assert!(ui.get_settings_offline_status().is_empty());assert!(frames.try_recv().is_err());
    reply(&old,&enabled);draw();assert!(ui.get_settings_offline_status().is_empty());
    ctrl.borrow_mut().frame(&ui,&wire);draw();let current=frame();
    reply(&current,&json!({"enabled":false,"launchSupported":false,"remainingToggles":0,"periodDays":90,"nextChangeAt":"2027-03-01T10:00:00Z"}));draw();
    assert_eq!(ui.get_settings_offline_status(),"OFF");assert!(ui.get_settings_offline_quota().contains("90-day period"));assert!(ui.get_settings_offline_quota().contains("2027-03-01"));
    ctrl.borrow_mut().implemented.push("set-offline-permissions".into());
    ctrl.borrow_mut().apply_snapshot(&ui,&signed("store-b","other-player"));draw();
    assert!(ui.get_settings_offline_toggle_visible() && !ui.get_settings_offline_toggle_enabled());
    let token="11111111111111111111111111111111";
    let eligible=json!({"enabled":false,"launchSupported":true,"remainingToggles":1,"maxToggles":3,"periodDays":90,"confirmationToken":token});
    click(6196,&mut draw);draw();reply(&frame(),&eligible);draw();assert!(ui.get_settings_offline_toggle_enabled());
    click(6197,&mut draw);draw();assert!(ui.get_dialog_open());assert!(!ui.get_settings_offline_checked());
    assert!(ui.get_dialog_detail().contains("last change") && ui.get_dialog_detail().contains("90 days"));assert!(frames.try_recv().is_err());
    click(8800,&mut draw);draw();assert!(!ui.get_dialog_open());assert!(frames.try_recv().is_err());
    click(6197,&mut draw);draw();assert!(ui.get_dialog_open());
    ctrl.borrow_mut().apply_snapshot(&ui,&signed("store-c","other-player"));draw();assert!(!ui.get_dialog_open());assert!(frames.try_recv().is_err());
    ctrl.borrow_mut().frame(&ui,&wire);draw();reply(&frame(),&eligible);draw();
    click(6197,&mut draw);draw();click(8830,&mut draw);draw();
    let mutation:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(mutation["method"],"set-offline-permissions");assert_eq!(mutation["args"],json!([true,token]));
    assert!(ui.get_settings_offline_busy() && !ui.get_settings_offline_checked());assert!(frames.try_recv().is_err());
    reply(&mutation,&json!({"enabled":true,"launchSupported":false,"remainingToggles":0,"confirmationToken":"22222222222222222222222222222222"}));draw();
    assert!(ui.get_settings_offline_checked() && ui.get_settings_offline_toggle_enabled());
    ctrl.borrow_mut().apply_snapshot(&ui,&player_only);ctrl.borrow_mut().frame(&ui,&wire);draw();assert!(!ui.get_settings_offline_visible());assert!(frames.try_recv().is_err());
    eprintln!("[offline-designation-ui] real-toggle-cancel-confirm-clicks=true no-write-without-confirm=true scope-switch-closes-modal=true quota-and-last-change-rendered=true disable-remains-available=true");
}


#[test]
fn compiled_logout_confirmation_applies_only_to_the_displayed_account_roles() {
    use serde_json::{json,Value};
    use slint::{LogicalPosition,platform::{PointerEventButton,WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1440,1050));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let state=|store:Option<&str>,player:Option<&str>|json!({"settings":{"firstRunCompleted":true,"multiAccountEnabled":true},"games":[],
        "auth":{"stored":store.is_some(),"savedAccountsEnabled":true,"running":false,"username":store,"player":player}});
    let active=state(Some("inert Store"),Some("inert Player"));
    let signed_out=state(None,None);
    {let mut c=ctrl.borrow_mut();c.page="settings".into();c.implemented.extend(["logout".into(),"cancel-login".into(),"saved-accounts".into(),"update-settings".into()]);c.apply_snapshot(&ui,&signed_out);}
    let hit=Rc::new(RefCell::new(std::collections::HashMap::new()));let out=hit.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,w,h,enabled|{
        if matches!(id,6134|6135|8800|8830) && enabled {out.borrow_mut().insert(id,(x+w/2.,y+h/2.));}
    });
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let c=ctrl.clone();let w=wire.clone();let weak=ui.as_weak();ui.on_intent(move|action,target,value|{
        if let Some(ui)=weak.upgrade(){c.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}
    });
    let mut pixels=vec![Rgb8Pixel::default();1440*1050];
    let mut draw=||{for _ in 0..6 {clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut pixels,1440);});}};
    let click=|id,draw:&mut dyn FnMut()|{let (x,y)=hit.borrow()[&id];if !(90.0..980.0).contains(&y){
        let pos=LogicalPosition::new(x,650.);ui.window().dispatch_event(WindowEvent::PointerMoved{position:pos});
        ui.window().dispatch_event(WindowEvent::PointerScrolled{position:pos,delta_x:0.,delta_y:570.-y});draw();}
        let (x,y)=hit.borrow()[&id];assert!((80.0..1000.0).contains(&y));let position=LogicalPosition::new(x,y);
        for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}]{ui.window().dispatch_event(event);}};
    draw();assert!(!ui.get_settings_account_logout_visible());
    ctrl.borrow_mut().apply_snapshot(&ui,&active);draw();assert!(ui.get_settings_account_logout_enabled());
    click(6134,&mut draw);draw();assert!(ui.get_dialog_open());assert!(ui.get_dialog_detail().contains("removes device registration"));
    assert!(ui.get_dialog_detail().contains("Games and saves are kept"));assert!(frames.try_recv().is_err());
    click(8800,&mut draw);draw();assert!(!ui.get_dialog_open());assert!(frames.try_recv().is_err());
    click(6134,&mut draw);draw();
    ctrl.borrow_mut().apply_snapshot(&ui,&state(Some("different Store"),Some("inert Player")));draw();
    click(8830,&mut draw);draw();assert!(!ui.get_dialog_open());assert!(frames.try_recv().is_err());
    click(6134,&mut draw);draw();click(8830,&mut draw);draw();
    let request:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"logout");assert_eq!(request["args"],json!(["different Store","inert Player"]));
    assert!(ui.get_settings_account_logout_busy() && !ui.get_settings_account_logout_enabled());
    let mut busy=active.clone();busy["auth"]["running"]=true.into();busy["auth"]["action"]="logout".into();
    ctrl.borrow_mut().apply_snapshot(&ui,&busy);draw();assert!(!ctrl.borrow().can_cancel_sign_in());
    let id=request["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&signed_out["auth"],None);
    ctrl.borrow_mut().apply_snapshot(&ui,&signed_out);draw();assert!(!ui.get_settings_account_logout_visible());assert!(frames.try_recv().is_err());
    assert!(!ui.get_settings_player_logout_visible());
    ctrl.borrow_mut().apply_snapshot(&ui,&active);draw();assert!(ui.get_settings_player_logout_enabled());
    click(6135,&mut draw);draw();assert!(ui.get_dialog_title().contains("player"));
    assert!(ui.get_dialog_detail().contains("The Store account, games and saves are kept"));
    assert!(!ui.get_dialog_detail().contains("removes device registration"));assert!(frames.try_recv().is_err());
    let changed_player=state(Some("inert Store"),Some("different Player"));
    ctrl.borrow_mut().apply_snapshot(&ui,&changed_player);draw();click(8830,&mut draw);draw();assert!(frames.try_recv().is_err());
    click(6135,&mut draw);draw();click(8830,&mut draw);draw();
    let request:Value=serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
    assert_eq!(request["method"],"logout");assert_eq!(request["args"],json!(["inert Store","different Player",true]));
    assert!(ui.get_settings_player_logout_busy()&&!ui.get_settings_account_logout_busy());
    assert!(!ui.get_settings_player_logout_enabled()&&!ui.get_settings_account_logout_enabled());
    let store_only=state(Some("inert Store"),None);
    let id=request["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&store_only["auth"],None);
    ctrl.borrow_mut().apply_snapshot(&ui,&store_only);draw();assert!(ui.get_settings_account_logout_enabled());
    assert!(!ui.get_settings_player_logout_visible());assert!(frames.try_recv().is_err());
    eprintln!("[logout-slnt] device-and-player-clicks=true cancel-and-stale-scope-send-nothing=true distinct-bounded-request=true player-cleared-Store-display-preserved=true");
}


#[test]
fn compiled_player_login_keeps_the_player_scope_through_browser_selection() {
    use serde_json::{json,Value};
    use slint::{LogicalPosition,Model,platform::{PointerEventButton,WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1440,1050));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let state=|store:Option<&str>,player:Option<&str>|json!({"settings":{"firstRunCompleted":true,"multiAccountEnabled":true},"games":[],"credentialStore":{"provider":"portable"},
        "auth":{"stored":store.is_some(),"savedAccountsEnabled":true,"running":false,"username":store,"player":player}});
    let active=state(Some("inert Store"),None);
    let changed=state(Some("inert Store"),Some("old Player"));
    {let mut c=ctrl.borrow_mut();c.page="settings".into();c.implemented.extend(["login".into(),"logout".into(),"saved-accounts".into(),"saved-players".into(),"update-settings".into(),"set-signin-browser".into()]);c.apply_snapshot(&ui,&state(None,None));}
    let hit=Rc::new(Cell::new(None));let out=hit.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,w,h,enabled|if id==6136 && enabled {out.set(Some((x+w/2.,y+h/2.)));});
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    // Verify the real Slint button invokes the player pathway. Supply the
    // chooser completion explicitly to avoid opening a browser or a picker.
    let clicked=Rc::new(Cell::new(0));let out=clicked.clone();
    ui.on_intent(move|action,_,_|if action=="settings-player-sign-in" {out.set(out.get()+1);});
    let mut pixels=vec![Rgb8Pixel::default();1440*1050];
    let mut draw=||{for _ in 0..6 {clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut pixels,1440);});}};
    draw();assert!(!ui.get_settings_player_login_visible());
    ctrl.borrow_mut().apply_snapshot(&ui,&active);ctrl.borrow_mut().frame(&ui,&wire);draw();
    assert!(ui.get_settings_player_card_visible() && ui.get_settings_player_login_enabled());
    assert_eq!(ui.get_settings_saved_player_names().row_count(),0);
    assert!(frames.try_recv().is_err(),"Legacy Backend must not read the vault or disable ordinary player sign-in");
    let (x,y)=hit.get().unwrap();
    if !(80.0..1000.0).contains(&y) {
        let position=LogicalPosition::new(x,650.);
        ui.window().dispatch_event(WindowEvent::PointerMoved{position});
        ui.window().dispatch_event(WindowEvent::PointerScrolled{position,delta_x:0.,delta_y:570.-y});draw();
    }
    let (x,y)=hit.get().unwrap();let position=LogicalPosition::new(x,y);
    assert!((80.0..1000.0).contains(&y));
    for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}]{ui.window().dispatch_event(event);}
    assert_eq!(clicked.get(),1);
    let receive=||->Value{serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap()};
    let args=ctrl.borrow().player_signin_args().unwrap();assert_eq!(args,json!([true,"inert Store",null]).as_array().unwrap().to_owned());
    ctrl.borrow_mut().save_signin_browser(&ui,&wire,"fixture-browser",args);
    let save=receive();assert_eq!(save["method"],"set-signin-browser");
    ctrl.borrow_mut().apply_snapshot(&ui,&changed);draw();assert!(!ui.get_settings_player_login_enabled());
    let reply=|request:&Value|{let id=request["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,&json!({}),None);};
    reply(&save);draw();assert!(frames.try_recv().is_err(),"A changed player must not send the earlier browser intent");
    assert_eq!(ui.get_settings_player_login_label(),"Sign in");
    let args=ctrl.borrow().player_signin_args().unwrap();
    ctrl.borrow_mut().save_signin_browser(&ui,&wire,"fixture-browser",args);
    let save=receive();reply(&save);draw();
    let login=receive();assert_eq!(login["method"],"login");assert_eq!(login["args"],json!([true,"inert Store","old Player"]));
    assert!(frames.try_recv().is_err());
    assert!(!ui.get_settings_player_login_enabled());
    let id=login["id"].as_str().unwrap();wire.complete_request(id);
    ctrl.borrow_mut().response(&ui,&wire,id,true,&json!({"player":"old Player","playerSaved":false}),None);
    assert!(ui.get_toast_message().contains("could not be saved"));
    assert!(ui.get_settings_account_player_role().contains("old Player"));
    eprintln!("[player-login-slnt] real-player-button=true scoped-browser-ack=true stale-role-never-falls-back-to-Store=true");
}


#[test]
fn compiled_saved_accounts_panel_is_opt_in_and_hides_without_forgetting() {
    use serde_json::{json,Value};
    use slint::{LogicalPosition,Model,platform::{PointerEventButton,WindowEvent}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1440,1050));ui.show().unwrap();
    let ctrl=Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let state=|requested:bool,enabled:Option<bool>|json!({"settings":{"firstRunCompleted":true,"multiAccountEnabled":requested},"games":[],
        "auth":{"stored":true,"username":"inert-a","player":"inert-player","savedAccountsEnabled":enabled,"saved":["inert-a","inert-b"]}});
    let hidden=state(false,None);
    {let mut c=ctrl.borrow_mut();c.page="settings".into();c.implemented.extend(["saved-accounts".into(),"update-settings".into(),"use-account".into(),"forget-account".into()]);c.apply_snapshot(&ui,&hidden);}
    let hit=Rc::new(RefCell::new(std::collections::HashMap::new()));let out=hit.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,w,h,enabled|if matches!(id,6137|18201|18300|18301|8800|8830) && enabled {out.borrow_mut().insert(id,(x+w/2.,y+h/2.));});
    let (wire,frames)=crate::wire::Wire::capturing_for_tests();
    let c=ctrl.clone();let w=wire.clone();let weak=ui.as_weak();ui.on_intent(move|action,target,value|{
        if let Some(ui)=weak.upgrade(){c.borrow_mut().intent(&ui,&w,"fixture",&crate::domain::connection::Connection::Ready,&action,&target,&value);}
    });
    let mut pixels=vec![Rgb8Pixel::default();1440*1050];
    let mut draw=||{for _ in 0..6 {clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut pixels,1440);});}};
    let click=|id,draw:&mut dyn FnMut()|{let (x,y)=hit.borrow()[&id];if !(90.0..980.0).contains(&y){
        let pos=LogicalPosition::new(x,650.);ui.window().dispatch_event(WindowEvent::PointerMoved{position:pos});
        ui.window().dispatch_event(WindowEvent::PointerScrolled{position:pos,delta_x:0.,delta_y:560.-y});draw();}
        let (x,y)=hit.borrow()[&id];assert!((80.0..1000.0).contains(&y));let position=LogicalPosition::new(x,y);
        for event in [WindowEvent::PointerMoved{position},WindowEvent::PointerPressed{position,button:PointerEventButton::Left},WindowEvent::PointerReleased{position,button:PointerEventButton::Left}]{ui.window().dispatch_event(event);}};
    let receive=||->Value{serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap()};
    let reply=|request:&Value,result:&Value|{let id=request["id"].as_str().unwrap();wire.complete_request(id);ctrl.borrow_mut().response(&ui,&wire,id,true,result,None);};
    ctrl.borrow_mut().frame(&ui,&wire);draw();assert!(ui.get_settings_saved_management_enabled());
    assert!(!ui.get_settings_saved_management_open());assert_eq!(ui.get_settings_saved_account_names().row_count(),0);assert!(frames.try_recv().is_err());
    click(6137,&mut draw);draw();let show=receive();assert_eq!(show["method"],"update-settings");assert_eq!(show["args"],json!([{"multiAccountEnabled":true}]));
    assert!(ui.get_settings_saved_management_busy()&&!ui.get_settings_saved_management_open());
    let open=state(true,Some(true));reply(&show,&open["settings"]);draw();assert!(!ui.get_settings_saved_management_open());
    ctrl.borrow_mut().apply_snapshot(&ui,&open);draw();assert!(ui.get_settings_saved_management_open());
    assert_eq!(ui.get_settings_saved_account_names().row_count(),2);assert_eq!(ui.get_settings_saved_active_account(),"inert-a");
    click(6137,&mut draw);draw();let hide=receive();assert_eq!(hide["method"],"update-settings");assert_eq!(hide["args"],json!([{"multiAccountEnabled":false}]));
    let closed=state(false,Some(true));reply(&hide,&closed["settings"]);ctrl.borrow_mut().apply_snapshot(&ui,&closed);draw();
    assert!(!ui.get_settings_saved_management_open());assert_eq!(ui.get_settings_saved_account_names().row_count(),0);assert!(frames.try_recv().is_err());
    ctrl.borrow_mut().apply_snapshot(&ui,&state(true,None));ctrl.borrow_mut().frame(&ui,&wire);draw();
    let list=receive();assert_eq!(list["method"],"saved-accounts");assert_eq!(list["args"],json!([]));
    reply(&list,&json!({"enabled":false,"accounts":[],"active":"inert-a"}));
    ctrl.borrow_mut().apply_snapshot(&ui,&state(true,Some(false)));ctrl.borrow_mut().frame(&ui,&wire);draw();
    assert!(!ui.get_settings_saved_management_open());assert!(frames.try_recv().is_err());
    ctrl.borrow_mut().apply_snapshot(&ui,&open);draw();
    click(18201,&mut draw);draw();assert!(ui.get_dialog_open());assert!(ui.get_dialog_detail().contains("inert-b"));
    click(8800,&mut draw);draw();assert!(frames.try_recv().is_err());
    click(18301,&mut draw);draw();assert!(ui.get_dialog_title().contains("Forget"));
    let mut changed=open.clone();changed["auth"]["player"]="different player".into();
    ctrl.borrow_mut().apply_snapshot(&ui,&changed);draw();click(8830,&mut draw);draw();assert!(frames.try_recv().is_err());
    ctrl.borrow_mut().apply_snapshot(&ui,&open);draw();click(18201,&mut draw);draw();click(8830,&mut draw);draw();
    let use_account=receive();assert_eq!(use_account["method"],"use-account");assert_eq!(use_account["args"],json!(["inert-b","inert-a","inert-player"]));
    assert!(!ui.get_settings_saved_actions_enabled());
    let mut switched=open.clone();switched["auth"]["username"]="inert-b".into();
    reply(&use_account,&switched["auth"]);ctrl.borrow_mut().apply_snapshot(&ui,&switched);draw();
    assert_eq!(ui.get_settings_saved_active_account(),"inert-b");
    click(18301,&mut draw);draw();assert!(ui.get_dialog_detail().contains("signs it out of the Store"));
    click(8830,&mut draw);draw();let forget=receive();assert_eq!(forget["method"],"forget-account");
    assert_eq!(forget["args"],json!(["inert-b","inert-b","inert-player"]));
    assert!(frames.try_recv().is_err());
    eprintln!("[saved-accounts-slnt] real-open-hide-and-mutation-clicks=true only-captured-saved-account=true cancelled-or-stale-scope-sends-nothing=true active-forget-explained=true");
}

#[test]
fn compiled_saved_players_follow_confirmed_management_and_current_roles() {
    use serde_json::{json, Value};
    use slint::{LogicalPosition, Model, platform::{PointerEventButton, WindowEvent}};
    const FIRST: &str = "11111111-1111-1111-1111-111111111111:22222222-2222-2222-2222-222222222222:none";
    const SECOND: &str = "33333333-3333-3333-3333-333333333333:22222222-2222-2222-2222-222222222222:none";
    const THIRD: &str = "33333333-3333-3333-3333-333333333333:44444444-4444-4444-4444-444444444444:none";
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform {window: window.clone(), clock: clock.clone()})).unwrap();
    let ui = crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1440, 1100));
    ui.show().unwrap();
    let ctrl = Rc::new(RefCell::new(Controller::new(crate::i18n::Lang::new("en"))));
    let state = |open, store, player, scope, accounts: &[&str]| json!({
        "settings":{"firstRunCompleted":true,"interfaceLanguage":"en","multiAccountEnabled":open},
        "credentialStore":{"provider":"portable"},"savedPlayersSupported":true,"games":[],
        "auth":{"stored":true,"running":false,"savedAccountsEnabled":true,"username":store,"player":player,
            "savedPlayers":{"enabled":true,"store":store,"active":player,"scope":scope,"accounts":accounts}},
    });
    let (a, b) = ("inert-player-a", "inert-player-b");
    let (store_a, store_b) = ("inert-store-a", "inert-store-b");
    let cached = state(false, store_a, a, FIRST, &[a, "stale-player"]);
    let open = state(true, store_a, a, FIRST, &[a, b]);
    let second = state(true, store_b, a, SECOND, &[a, b]);
    let third = state(true, store_b, b, THIRD, &[a, b]);
    {
        let mut c = ctrl.borrow_mut();
        c.page = "settings".into();
        c.implemented.extend(["update-settings", "saved-accounts", "saved-players", "use-player", "forget-player",
            "remember-players", "login", "logout", "set-signin-browser"].map(str::to_owned));
        c.apply_snapshot(&ui, &cached);
    }
    let (wire, frames) = crate::wire::Wire::capturing_for_tests();
    let report = Rc::new(RefCell::new(std::collections::HashMap::new()));
    let out = report.clone();
    ui.global::<crate::generated::Focus>().on_publish(move |generation,id,_,x,y,w,h,enabled| {
        out.borrow_mut().insert(id, (generation, LogicalPosition::new(x+w/2.,y+h/2.), enabled));
    });
    let weak = ui.as_weak();
    let c = ctrl.clone();
    let w = wire.clone();
    ui.on_intent(move |action,target,value| if let Some(ui) = weak.upgrade() {
        c.borrow_mut().intent(&ui, &w, "fixture", &crate::domain::connection::Connection::Ready, &action, &target, &value);
    });
    let mut pixels = vec![Rgb8Pixel::default(); 1440*1100];
    let mut draw = || for _ in 0..6 {
        clock.set(clock.get() + Duration::from_millis(35));
        slint::platform::update_timers_and_animations();
        window.draw_if_needed(|r| { r.render(&mut pixels, 1440); });
    };
    let rendered = |id| report.borrow().get(&id).copied().filter(|(generation, _, _)|
        *generation == ui.global::<crate::generated::Focus>().get_generation());
    let hit = |id| rendered(id).filter(|(_, _, enabled)| *enabled).map(|(_, p, _)| p);
    let click = |id, draw: &mut dyn FnMut()| {
        let mut position = hit(id).unwrap_or_else(|| panic!("No rendered control {id}"));
        if !(80.0..1060.0).contains(&position.y) {
            let scroll = LogicalPosition::new(position.x, 700.0);
            ui.window().dispatch_event(WindowEvent::PointerMoved {position: scroll});
            ui.window().dispatch_event(WindowEvent::PointerScrolled {position: scroll, delta_x: 0.0, delta_y: 550.0-position.y});
            draw();
            position = hit(id).unwrap();
        }
        assert!((80.0..1060.0).contains(&position.y), "Control {id} is not clickable: {position:?}");
        for event in [WindowEvent::PointerMoved {position}, WindowEvent::PointerPressed {position, button: PointerEventButton::Left},
            WindowEvent::PointerReleased {position, button: PointerEventButton::Left}] {
            ui.window().dispatch_event(event);
        }
        draw();
    };
    let request = |method: &str, args: Value| -> Value {
        let frame: Value = serde_json::from_slice(&frames.try_recv().unwrap()[4..]).unwrap();
        assert_eq!(frame["method"], method);
        assert_eq!(frame["args"], args);
        assert!(frames.try_recv().is_err());
        frame
    };
    let reply = |frame: &Value, result: &Value| {
        let id = frame["id"].as_str().unwrap();
        wire.complete_request(id);
        ctrl.borrow_mut().response(&ui, &wire, id, true, result, None);
    };
    let put = |view: &Value| ctrl.borrow_mut().apply_snapshot(&ui, view);
    let tick = || ctrl.borrow_mut().frame(&ui, &wire);

    tick(); draw();
    assert!(!ui.get_settings_player_card_visible());
    assert_eq!(ui.get_settings_account_player_role(), "Xbox player: inert-player-a");
    assert!(hit(6135).is_none() && hit(6136).is_none() && frames.try_recv().is_err());
    click(6137, &mut draw);
    let show = request("update-settings", json!([{"multiAccountEnabled":true}]));
    reply(&show, &open["settings"]);
    tick(); draw();
    assert!(!ui.get_settings_player_card_visible() && frames.try_recv().is_err());
    let mut open_with_cached_list = cached.clone();
    open_with_cached_list["settings"]["multiAccountEnabled"] = true.into();
    put(&open_with_cached_list); tick(); tick(); draw();
    let list = request("saved-players", json!([]));
    assert!(ui.get_settings_player_card_visible());
    assert_eq!(ui.get_settings_player_title(), "Separate player account");
    assert_eq!(ui.get_settings_saved_player_names().row_count(), 0);
    reply(&list, &open["auth"]["savedPlayers"]);
    assert_eq!(ui.get_settings_saved_player_names().row_count(), 0, "Wait for the matching Core snapshot");
    put(&open); tick(); draw();
    assert_eq!(ui.get_settings_saved_player_names().row_count(), 2);
    assert_eq!(ui.get_settings_player_login_label(), "Sign in");
    assert_eq!(ui.get_settings_saved_current_label(), "In use");
    assert!(hit(6136).is_some() && hit(18401).is_some() && hit(18501).is_some());
    assert!(hit(18400).is_none() && hit(18500).is_none());
    for id in [18600, 18601, 18602] { assert!(rendered(id).is_none(), "Obsolete control {id} is rendered"); }
    for (action, target) in [("settings-player-use", a), ("settings-player-forget", a), ("settings-player-use", "unknown"),
        ("settings-players-read", ""), ("settings-players-enable", ""), ("settings-players-hide", "")] {
        ctrl.borrow_mut().intent(&ui, &wire, "fixture", &crate::domain::connection::Connection::Ready, action, target, "");
    }
    assert!(!ui.get_dialog_open() && frames.try_recv().is_err());
    click(18401, &mut draw);
    assert!(ui.get_dialog_detail().contains(b) && frames.try_recv().is_err());
    put(&second);
    assert_eq!(ui.get_settings_saved_player_names().row_count(), 0);
    tick(); tick();
    let list = request("saved-players", json!([]));
    reply(&list, &second["auth"]["savedPlayers"]);
    put(&second); tick(); draw();
    click(8830, &mut draw);
    assert!(!ui.get_dialog_open() && frames.try_recv().is_err(), "The same inactive name is not confirmation for a new scope");
    click(18401, &mut draw); click(8830, &mut draw);
    let use_player = request("use-player", json!([b, SECOND]));
    reply(&use_player, &third["auth"]["savedPlayers"]);
    put(&third); tick(); tick();
    let list = request("saved-players", json!([]));
    reply(&list, &third["auth"]["savedPlayers"]);
    put(&third); tick(); draw();
    assert_eq!(ui.get_settings_saved_player_active(), b);
    // Focus announcements are not removals: the log can retain a last
    // rectangle for a repeater row destroyed within the same render frame.
    // Controller navigation must use the live model rather than that log.
    assert_eq!(ui.get_settings_saved_player_names().row_data(1).unwrap(), b);
    assert!(!ctrl.borrow().keyboard_field_allowed(&ui,18401) && !ctrl.borrow().keyboard_field_allowed(&ui,18501));
    assert!(ctrl.borrow().keyboard_field_allowed(&ui,18500));
    click(18500, &mut draw); click(8830, &mut draw);
    let forget = request("forget-player", json!([a, THIRD]));
    let after_forget = state(true, store_b, b, THIRD, &[b]);
    reply(&forget, &after_forget["auth"]["savedPlayers"]);
    put(&after_forget); tick(); draw();
    assert_eq!(ui.get_settings_saved_player_names().row_count(), 1);
    click(6137, &mut draw);
    let hide = request("update-settings", json!([{"multiAccountEnabled":false}]));
    let closed = state(false, store_b, b, THIRD, &[b]);
    reply(&hide, &closed["settings"]);
    put(&closed); tick(); tick(); draw();
    assert!(!ui.get_settings_player_card_visible() && ui.get_settings_saved_player_names().row_count() == 0);
    assert_eq!(ui.get_settings_account_player_role(), "Xbox player: inert-player-b");
    assert_eq!(ui.get_settings_account_title(), store_b);
    for action in ["settings-player-sign-in", "settings-player-sign-out"] {
        ctrl.borrow_mut().intent(&ui, &wire, "fixture", &crate::domain::connection::Connection::Ready, action, "", "");
    }
    assert!(!ui.get_dialog_open() && frames.try_recv().is_err());
}


#[test]
fn download_telemetry_compiled_queue_shows_rate_breakdown_and_eta_only_when_known() {
    use serde_json::{json,Value};
    use slint::Model;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1280,800));ui.show().unwrap();
    let mut ctrl=Controller::new(crate::i18n::Lang::new("en"));ctrl.page="downloads".into();
    let row=|ctrl:&mut Controller,frame:&Value,status:&str|{
        let mut transfer=json!({"id":"inert","title":"Inert telemetry","status":status,"phase":frame["phase"]});
        crate::core_install_job::fixture_download_telemetry(&mut transfer,frame,status=="running");
        let input=json!({"settings":{"firstRunCompleted":true},"downloads":[transfer]});
        let frame=json!({"v":crate::wire::VERSION,"kind":"event","seq":1,"target":"main","name":"snapshot","data":input});
        let wire=crate::wire::encode_frame(&frame,1024*1024).unwrap();
        let snapshot=crate::wire::read_frame(&mut wire.as_slice(),1024*1024).unwrap();
        ctrl.apply_snapshot(&ui,&snapshot["data"]);
        ui.get_queue_rows().row_data(0).unwrap()
    };
    let mut frame=json!({"schema":1,"event":"progress","phase":"downloading","sequence":1,"completedBytes":2097152,"totalBytes":10485760,"bytesPerSecond":1048576,"reusedBytes":1048576,"networkBytes":1048576,"paused":false,"canPause":true});
    let active=row(&mut ctrl,&frame,"running");
    assert_eq!(active.percent,"20%");assert!(active.status.contains("1.00 MiB/s"),"{}",active.status);
    assert!(active.status.contains("~8s left"),"{}",active.status);assert!(active.status.contains("reused locally"));
    frame["totalBytes"]=Value::Null;frame["networkBytes"]=Value::Null;frame["bytesPerSecond"]=32.into();
    let unknown=row(&mut ctrl,&frame,"running");assert!(unknown.indeterminate);assert!(unknown.status.contains("32 B/s"));assert!(!unknown.status.contains("left"));assert!(!unknown.status.contains("0 B downloaded"));
    frame["paused"]=true.into();let paused=row(&mut ctrl,&frame,"paused");assert!(paused.status.starts_with("Paused"));assert!(!paused.status.contains("/s"));
    frame["phase"]="complete".into();frame["paused"]=false.into();let complete=row(&mut ctrl,&frame,"completed");assert_eq!(complete.percent,"100%");assert!(!complete.status.contains("/s"));
}

#[test]
fn compiled_selected_addons_distinguish_automatic_waiting_from_manual_resume() {
    use serde_json::json;
    use slint::Model;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform { window: window.clone(), clock })).unwrap();
    let ui = crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1280, 800));
    ui.show().unwrap();
    let mut ctrl = Controller::new(crate::i18n::Lang::new("en"));
    ctrl.page = "downloads".into();
    ctrl.implemented.push("resume-download".into());
    let mut active = json!({"id":"first","title":"First DLC","kind":"content","gameId":"base","status":"queued",
        "phase":"addon-preparing","contentStep":1,"contentCount":2});
    let pending = json!({"id":"second","title":"Second DLC","kind":"content","gameId":"base","status":"paused",
        "phase":"addon-not-started","pendingContent":true,"contentStep":2,"contentCount":2,"recovered":true,"canResumeRecovered":true});
    let mut rows = vec![pending.clone()];
    assert!(crate::core_install_queue::project_bundle_followups(&mut rows, &active));
    let snapshot = |rows| json!({"settings":{"firstRunCompleted":true},"downloads":rows});
    let find = |id| ui.get_queue_rows().iter().find(|r| r.id == id).unwrap();
    rows.push(active.clone());
    ctrl.apply_snapshot(&ui, &snapshot(rows.clone()));
    assert_eq!(find("first").status, "Preparing add-on installation");
    let next = find("second");
    assert_eq!(next.state, "queued");
    assert_eq!(next.status, "Waiting to install");
    assert!(!next.show_pause && !next.show_cancel && next.error.is_empty());

    active["phase"] = "downloading".into();
    active["status"] = "running".into();
    rows[1] = active;
    ctrl.apply_snapshot(&ui, &snapshot(rows));
    assert_eq!(find("first").status, "Downloading and extracting add-on files");
    assert_eq!(find("second").state, "queued");

    ctrl.apply_snapshot(&ui, &snapshot(vec![pending]));
    let restored = find("second");
    assert_eq!(restored.state, "recovered");
    assert_eq!(restored.status, "Add-on not started. Select Resume to install it.");
    assert!(restored.show_pause && restored.pause_enabled && restored.error.is_empty());
}

#[test]
fn compiled_msixvc2_download_shows_payload_size_and_installed_without_play() {
    use serde_json::json;
    use slint::Model;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform { window: window.clone(), clock })).unwrap();
    let ui = crate::generated::App::new().unwrap();
    window.set_size(PhysicalSize::new(1280, 800));
    ui.show().unwrap();
    let mut ctrl = Controller::new(crate::i18n::Lang::new("en"));
    ctrl.page = "downloads".into();
    let mut installed = json!({"settings":{"firstRunCompleted":true},"portablePlay":true,
        "games":[],"downloads":[{"id":"fixture","title":"Morrowind","status":"running","kind":"install",
            "installFormat":"MSIXVC2","phase":"downloading","downloadedBytes":16_777_216,
            "totalBytes":812_383_792,"progress":2.0,"canPause":false}]});
    ctrl.apply_snapshot(&ui, &installed);
    let row = ui.get_queue_rows().row_data(0).unwrap();
    assert!(row.status.contains("Downloading game files"));
    let size = crate::domain::snapshot::size_text(812_383_792.0);
    assert!(row.status.contains(&size));
    assert!(!row.pause_enabled);

    installed["downloads"][0]["status"] = "completed".into();
    installed["downloads"][0]["downloadedBytes"] = 812_383_792u64.into();
    installed["games"] = json!([{"id":"fixture","title":"Morrowind","path":"/unexecuted",
        "installState":"staged","installFormat":"MSIXVC2","launchAvailable":false}]);
    ctrl.apply_snapshot(&ui, &installed);
    let row = ui.get_queue_rows().row_data(0).unwrap();
    assert_eq!(row.percent, "100%");
    assert!(row.status.contains("Installed, launch unavailable") && row.status.contains(&size));
    let (wire, _requests) = crate::wire::Wire::capturing_for_tests();
    ctrl.intent(&ui, &wire, "fixture", &crate::domain::connection::Connection::Ready, "open-library-game", "fixture", "");
    assert_eq!(ui.get_detail_readiness(), "Installed, launch unavailable");
    assert!(!ui.get_detail_play_enabled() && !ui.get_detail_update_enabled());
}

#[test]
fn compiled_content_license_failure_shows_safe_actionable_guidance() {
    use serde_json::json;
    use slint::Model;
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1440,1050));ui.show().unwrap();
    let mut ctrl=Controller::new(crate::i18n::Lang::new("en"));
    let limit="NEXUS_CONTENT_LICENSE_DIAGNOSTIC_V1 content-device-limit 200\nprivate@example.invalid t=DO_NOT_EXPOSE\n";
    let terminal=crate::core_play::session_tests::fixture_license_terminal(1,limit);
    let body=json!({"settings":{"firstRunCompleted":true},"games":[{"id":"fixture","title":"Fixture","path":"/never-executed","installState":"ready"}],
        "gameOperation":terminal,"downloads":[{"id":"failed-transfer","title":"Fixture transfer","status":"failed","error":terminal["error"]}]});
    let frame=crate::wire::encode_frame(&json!({"v":1,"kind":"event","seq":1,"target":"main","name":"snapshot","data":body}),1024*1024).unwrap();
    let event=crate::wire::read_frame(&mut frame.as_slice(),1024*1024).unwrap();
    assert!(!event.to_string().contains("DO_NOT_EXPOSE"));
    let body=&event["data"];
    ctrl.apply_snapshot(&ui,body);
    let (wire,_)=crate::wire::Wire::capturing_for_tests();
    ctrl.intent(&ui,&wire,"fixture",&crate::domain::connection::Connection::Ready,"open-library-game","fixture","");
    let mut pixels=vec![Rgb8Pixel::default();1440*1050];
    let mut draw=||{for _ in 0..6 {clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut pixels,1440);});}};
    draw();
    assert_eq!(ui.get_detail_operation_title(),"Launch failed");
    assert!(ui.get_detail_operation_phase().contains("https://account.microsoft.com/devices/content"));
    ctrl.page="downloads".into();ctrl.detail.open=false;ctrl.paint(&ui);draw();
    let queue=ui.get_queue_rows().row_data(0).unwrap();assert!(queue.status.contains("Microsoft Store device limit reached"));
    assert!(queue.error.contains("https://account.microsoft.com/devices/content"));
    eprintln!("[license-slnt] owned-child-terminal-framed=true game-detail-guidance=true downloads-guidance=true raw-provider-text-omitted=true");
}


#[test]
fn compiled_steam_keyboard_probe_requires_focused_main_search_input() {
    use crate::{input::Rect,platform::steam_keyboard::{Field,Gesture,Owner}};
    let window=MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock=Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(ScenePlatform{window:window.clone(),clock:clock.clone()})).unwrap();
    let ui=crate::generated::App::new().unwrap();window.set_size(PhysicalSize::new(1440,1050));ui.show().unwrap();
    let mut ctrl=Controller::new(crate::i18n::Lang::new("en"));
    ctrl.apply_snapshot(&ui,&serde_json::json!({"settings":{"firstRunCompleted":true},"games":[]}));
    let region=Rc::new(Cell::new(None));let capture=region.clone();
    ui.global::<crate::generated::Focus>().on_publish(move|_,id,_,x,y,w,h,enabled|if id==1010 && enabled {capture.set(Some(Rect::new(x,y,w,h)));});
    let offer=Rc::new(Cell::new(None));let capture=offer.clone();
    ui.global::<crate::generated::Focus>().on_keyboard_offer(move|token,id,x,y,w,h,mode|capture.set(Some((token,Field{id,rect:Rect::new(x,y,w,h),mode}))));
    let mut pixels=vec![Rgb8Pixel::default();1440*1050];
    let mut draw=||{for _ in 0..6 {clock.set(clock.get()+Duration::from_millis(35));slint::platform::update_timers_and_animations();window.draw_if_needed(|r|{r.render(&mut pixels,1440);});}};
    ctrl.paint(&ui);draw();
    ui.global::<crate::generated::Focus>().set_keyboard_probe(1);draw();assert!(offer.get().is_none());
    let rect=region.get().expect("actual main search geometry");
    crate::app::activate_scene_control(&ui,1010,rect);draw();assert!(offer.get().is_none(),"focus/ordinary pointer does not request Steam");
    let mut owner=Owner::default();let now=std::time::Instant::now();
    let point=Gesture{id:Some(1010),x:(rect.left+rect.right)/2.,y:(rect.top+rect.bottom)/2.};
    let _=owner.begin(point,now); // The test already assigned Slint probe 1.
    let token=owner.begin(point,now).unwrap();
    ui.global::<crate::generated::Focus>().set_keyboard_probe(token);draw();
    let (returned,field)=offer.get().expect("focused Slint editor offered itself in response to the explicit gesture");
    assert_eq!(returned,token);assert_eq!(field.id,1010);assert_eq!(field.mode,0);
    assert!(ctrl.keyboard_field_allowed(&ui,field.id));
    let url=owner.take_offer(returned,field,now).expect("pad point is inside the actual focused editor");
    assert!(url.starts_with("steam://open/keyboard?XPosition=")&&url.ends_with("&Mode=0"));
    assert!(owner.take_offer(returned,field,now).is_none());
    ui.invoke_focus_navigation();draw();offer.set(None);
    ui.global::<crate::generated::Focus>().set_keyboard_probe(token+1);draw();
    assert!(offer.get().is_none(),"focus moved to noneditable navigation");
    eprintln!("[steam-keyboard-slnt] real-main-search-field=true window-local-geometry=true pointer-only-no-request=true no-offer-after-blur=true");
}
