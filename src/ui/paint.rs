// Paint step: writes the complete view model into the Slint window. It is the
// only place that touches window properties, so no page can show stale state
// and every control receives a value derived from the current snapshot.

use crate::controller::{Controller, package_bytes};
use crate::domain::json::{Fields, Json};
use crate::domain::snapshot::{self, AuthVm, BackendVm, GameVm, SettingsVm};
use crate::game_tools::{DUAL_SENSE, DUAL_SHOCK_4};
use crate::generated::{App, GameCard, NavRow, RecentRow, Icons, QueuePreviewRow};
use slint::ComponentHandle;
use crate::ui::models::{model,sync_control_rows,sync_model};
use slint::Model;

fn same_game_controls(a: &GameCard, b: &GameCard) -> bool {
    a.key == b.key && a.product == b.product && a.action == b.action
        && a.focus_id == b.focus_id && a.action_id == b.action_id && a.menu_id == b.menu_id
}

/// Builds one typed row for the shared `GameCard` model.
#[allow(clippy::too_many_arguments)]
fn card_row(
    key: &str,
    title: &str,
    subtitle: &str,
    line3: &str,
    image: Option<slint::Image>,
    fit: bool,
    status: &str,
    status_tone: &str,
    focus_id: i32,
    menu_id: i32,
) -> GameCard {
    let loaded = image.is_some();
    GameCard {
        key: key.into(),
        title: title.into(),
        subtitle: subtitle.into(),
        line3: line3.into(),
        art: image.unwrap_or_default(),
        loaded,
        fit,
        badge: Default::default(),
        badge_tone: Default::default(),
        status: status.into(),
        status_tone: status_tone.into(),
        action: Default::default(),
        action_enabled: false,
        busy: false,
        focus_id,
        action_id: 0,
        menu_id,
        product: false,
    }
}

fn title_case(status: &str) -> String {
    let mut chars = status.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

const QUEUE_PREVIEW_LIMIT: usize = 6;

fn queue_cover(ctrl: &mut Controller, task: &snapshot::DownloadVm, games: &[GameVm]) -> Option<slint::Image> {
    let game = games.iter().find(|g| task.game_id.as_deref() == Some(g.id.as_str())
        || g.store_id.as_deref() == Some(task.product_id.as_str()) || g.offer_product_id.as_deref() == Some(task.product_id.as_str()));
    let catalog = ctrl.store_product(&task.product_id);
    let art = task.cover_url.as_deref().filter(|url| !url.is_empty())
        .or_else(|| game.and_then(|g| g.art(false)))
        .or_else(|| catalog.as_ref().and_then(|g| g.text("squareUrl").or_else(|| g.text("posterUrl"))))
        .or_else(|| ctrl.cached_product_art(&task.product_id, false)).map(str::to_owned);
    ctrl.peek_art(art.as_deref())
}

fn preview_state(t: &crate::i18n::Lang, task: &snapshot::DownloadVm) -> String {
    match task.status.as_str() {
        "queued" => t.text_cs("Queued", "Ve frontě"),
        "paused" => t.text_cs("Paused", "Pozastaveno"),
        _ if task.cancelling => t.text_cs("Cancelling", "Ruší se"),
        _ if matches!(task.phase.as_str(), "finalizing" | "complete") => t.text_cs("Installing", "Instaluje se"),
        _ => t.text_cs("Downloading", "Stahuje se"),
    }
}

fn queue_preview_row(t: &crate::i18n::Lang, task: &snapshot::DownloadVm, cover: Option<slint::Image>) -> QueuePreviewRow {
    let queued = task.status == "queued";
    let current = task.downloaded_bytes.filter(|n| n.is_finite() && *n >= 0.0);
    let total = task.total_bytes.filter(|n| n.is_finite() && *n > 0.0);
    let detail = if queued {
        t.text_cs("Waiting to start", "Čeká na spuštění")
    } else if let Some(total) = total {
        let current = current.map(snapshot::size_text).unwrap_or_else(|| t.text_cs("Size pending", "Velikost zatím neznámá"));
        format!("{} / {}", current, snapshot::size_text(total))
    } else if let Some(current) = current {
        let size = snapshot::size_text(current);
        if t.code().split('-').next() == Some("cs") { format!("Staženo {size}") }
        else { t.t_values("ui.downloaded_6d09ba2", &[("size", &size)]) }
    } else {
        t.text_cs("Size not reported yet", "Velikost zatím neznámá")
    };
    let progress = task.progress.filter(|value| !queued && value.is_finite()).map(|value| value.clamp(0., 100.));
    let marker = if task.running() && !task.cancelling {
        progress.map(|value| format!("{}%", value.round() as i64)).unwrap_or_else(|| preview_state(t, task))
    } else { preview_state(t, task) };
    QueuePreviewRow {
        title: task.title.as_str().into(), detail: detail.into(), marker: marker.into(),
        progress: progress.unwrap_or_default() as f32,
        indeterminate: task.running() && !task.cancelling && progress.is_none(),
        cover_loaded: cover.is_some(), cover: cover.unwrap_or_default(),
    }
}

fn paint_queue_preview(ctrl: &mut Controller, ui: &App, t: &crate::i18n::Lang, snapshot: &Json, games: &[GameVm]) {
    let mut active = snapshot::ordered_downloads(snapshot);
    active.retain(|task| task.active());
    // The active transfer wins over older paused checkpoints; the remaining
    // queued entries keep the same FIFO order as the full queue page.
    active.sort_by_key(|task| !task.running());
    ui.set_queue_active(ctrl.page == "downloads");
    ui.set_queue_preview_count(active.len().min(i32::MAX as usize) as i32);
    ui.set_queue_preview_more(t.text_cs("Open Install Queue to see all items", "Všechny položky najdeš ve frontě instalací").into());
    let rows: Vec<_> = active.iter().take(QUEUE_PREVIEW_LIMIT).map(|task| {
        queue_preview_row(t, task, queue_cover(ctrl, task, games))
    }).collect();
    if let (Some(task), Some(row)) = (active.first(), rows.first()) {
        let state = preview_state(t, task);
        let label = if active.len() == 1 { state } else { format!("{state} (1/{})", active.len()) };
        ui.set_queue_title(label.into());
        ui.set_queue_detail(row.title.clone());
        ui.set_queue_head(row.clone());
    } else {
        ui.set_queue_title(t.t("ui.install_queue_128d2c9").into());
        ui.set_queue_detail(t.t("ui.manage_installations_88e169c").into());
        ui.set_queue_head(QueuePreviewRow::default());
    }
    ui.set_queue_preview_rows(sync_model(ui.get_queue_preview_rows(), rows));
}

pub fn paint(ctrl: &mut Controller, ui: &App) {
    ctrl.pad_mode=ui.get_pad();
    ui.global::<crate::generated::Focus>().set_pad(ctrl.pad_mode);
    ui.set_page(ctrl.page.clone().into());
    ui.set_social_open(ctrl.social_open);
    ui.set_expanded_profile(ctrl.social_open && ctrl.expanded_profile && ctrl.social.tab == "profile");
    ui.set_notifications_open(ctrl.notifications_open);
    if let Some((kind, message)) = &ctrl.toast {
        ui.set_toast_kind(kind.clone().into());
        ui.set_toast_message(message.clone().into());
        ui.set_toast_visible(true);
    } else {
        ui.set_toast_visible(false);
    }
    let account_action = ctrl.account_action();
    let account_busy = ctrl.account_busy();
    ui.set_credential_check_status(account_availability(ctrl).into());
    let cancelling = account_action == Some(crate::domain::wire::CANCEL_LOGIN);
    let label = if cancelling { ctrl.lang().text("Cancel sign-in") }
        else if account_action == Some("login") { ctrl.lang().t("ui.sign_in_bfd402b") }
        else { ctrl.lang().t("ui.refresh_0e91610") };
    ui.set_credential_check_label(label.into());
    ui.set_credential_check_enabled(account_action.is_some() && (!account_busy || cancelling));
    ui.set_credential_check_busy(account_busy && !cancelling);

    // ------------------------------------------------------------- sidebar
    let t = ctrl.lang().clone();
    ui.set_pad_hint_label(t.text_cs(
        "D-pad / Left stick: Move   •   A: Select   •   B: Back   •   X: Options   •   Y: Search   •   View: Social   •   LB / RB: Pages   •   Right stick: Scroll",
        "D-pad / Levá páčka: Pohyb   •   A: Vybrat   •   B: Zpět   •   X: Možnosti   •   Y: Hledat   •   View: Social   •   LB / RB: Stránky   •   Pravá páčka: Posun").into());
    ui.set_pad_hint_social_label(t.text_cs(
        "D-pad / Left stick: Move   •   A: Select   •   B: Back   •   View: Close Social   •   Right stick: Scroll",
        "D-pad / Levá páčka: Pohyb   •   A: Vybrat   •   B: Zpět   •   View: Zavřít Social   •   Pravá páčka: Posun").into());
    let snapshot = ctrl.snapshot().clone();
    let games = snapshot::games(&snapshot);
    let auth = AuthVm::from_json(&snapshot);
    let backend = BackendVm(&snapshot);
    let settings = SettingsVm::from_json(&snapshot);

    let nav = vec![
        NavRow { key: "home".into(), label: t.t("ui.home_3a78695").into(), active: ctrl.page == "home", focus_id: 1101 },
        NavRow { key: "library".into(), label: t.t("ui.my_library_d931dba").into(), active: ctrl.page == "library", focus_id: 1102 },
        NavRow { key: "store".into(), label: t.t("ui.store_ee7da93").into(), active: ctrl.page == "store", focus_id: 1103 },
    ];
    let bottom = vec![NavRow {
        key: "settings".into(),
        label: t.t("ui.settings_74a883a").into(),
        active: ctrl.page == "settings",
        focus_id: 1104,
    }];
    ui.set_nav(sync_model(ui.get_nav(), nav));
    ui.set_nav_icons(model(vec![ui.global::<Icons>().get_home(), ui.global::<Icons>().get_library(), ui.global::<Icons>().get_store()]));
    ui.set_bottom_nav(sync_model(ui.get_bottom_nav(), bottom));
    ui.set_bottom_icons(model(vec![ui.global::<Icons>().get_settings()]));

    let mut recents = Vec::new();
    // Queue visible Home art before sidebar, decoration, or store shelves.
    if ctrl.page=="home" && !ctrl.detail.open {
        for (index,game) in ctrl.home_recent().iter().enumerate() {let _=ctrl.recent_image(game,index>0);}
    }
    let mut sidebar_games=games.clone();sidebar_games.sort_by(|a,b|b.last_played.cmp(&a.last_played));
    for (index, game) in sidebar_games.iter().take(5).enumerate() {
        let cover = ctrl.installed_cover(game, false).map(str::to_owned);
        let image = cover.as_deref().filter(|url| !url.is_empty())
            .and_then(|url| ctrl.images().request_shelf(&format!("nexus-thumb:{url}")));
        recents.push(RecentRow {
            id: game.id.clone().into(),
            title: game.title.clone().into(),
            detail: game.last_played.as_deref().and_then(|value|chrono::DateTime::parse_from_rfc3339(value).ok()).map(|time|{let days=(chrono::Utc::now()-time.with_timezone(&chrono::Utc)).num_days().max(0);t.text(&if days==0{"Last played today".to_owned()}else{format!("Last played {days}d ago")})}).unwrap_or_else(||t.text(if game.ready(){"Ready to play"}else{"In your library"})).into(),
            art: image.clone().unwrap_or_default(),
            loaded: image.is_some(),
            focus_id: 1110 + index as i32,
        });
    }
    ui.set_recents(sync_control_rows(ui.get_recents(), recents, |a,b| a.id == b.id));
    ui.set_recents_label(t.t("ui.most_recent_7459b86").into());

    ui.set_account_name(auth.label(&t).into());
    let membership = auth.membership(&t).unwrap_or_default();
    ui.set_membership_badge(auth.stored == Some(true) && auth.subscription_badge.is_some());
    ui.set_membership(membership.into());
    let avatar = ctrl.peek_avatar(auth.avatar.as_deref());
    ui.set_avatar(avatar.clone().unwrap_or_default());
    ui.set_avatar_loaded(avatar.is_some());

    paint_queue_preview(ctrl, ui, &t, &snapshot, &games);

    ui.set_social_label(t.t("social.social_f1b750").into());
    ui.set_close_label(t.t("ui.close_7d9eb7a").into());
    // The host owns shutdown labels so unrelated snapshots and paints cannot
    // overwrite a pending shutdown reason.
    ui.set_quit_label(t.t("ui.loading_nexus_2e92cfd").into());
    ui.set_search_placeholder(t.t("ui.search_games_add_ons_and_your_library_55858e9").into());
    ui.set_search_label(t.text(if ctrl.global_suggestions_loading(){"Searching..."}else{"Search all games"}).into());
    ui.set_search_loading(ctrl.global_suggestions_loading());
    ui.set_notices_title(t.t("notifications.title").into());
    ui.set_notices_empty(t.t("notifications.empty").into());
    let notices=ctrl.notifications.items(&snapshot);
    ui.set_unread_count(notices.iter().filter(|n|n.unread).count() as i32);
    ui.set_notices_failed(if ctrl.notifications.failed{t.t("notifications.refresh_failed")}else{String::new()}.into());
    let mut unavailable=Vec::new();
    if ctrl.notifications.account.is_some()&&!ctrl.implemented("xbox-social-inbox"){unavailable.push(t.t("notifications.unsupported"));}
    if !ctrl.implemented("check-game-updates"){unavailable.push(t.text("Game update notifications are not available in the native service yet."));}
    if ctrl.notifications.account.is_some()&&ctrl.notifications.inbox.is_none()&&!ctrl.notifications.failed&&ctrl.implemented("xbox-social-inbox"){unavailable.push(t.text("Loading notifications..."));}
    ui.set_notices_unsupported(unavailable.join(" ").into());
    let rows = notices.into_iter().enumerate().map(|(index,n)|crate::generated::Notice{key:n.key.into(),target:n.target.into(),kind:n.kind.into(),title:if n.title.is_empty(){t.t("notifications.player")}else{n.title}.into(),detail:if n.kind=="message"{t.t("notifications.message")}else{t.t_values("notifications.update",&[("version",n.detail.as_str())])}.into(),unread:n.unread,focus_id:15100+index as i32,dismiss_id:21000+index as i32}).collect();
    ui.set_notices(sync_control_rows(ui.get_notices(),rows,|a,b| a.key == b.key && a.target == b.target && a.kind == b.kind));
    ui.set_notices_dismiss_label(t.text_cs("Remove notification", "Odebrat oznámení").into());

    // -------------------------------------------------------------- topbar
    ui.set_query(ctrl.search.clone().into());
    let term = ctrl.search.trim().to_lowercase();
    let matches: Vec<&GameVm> = games
        .iter()
        .filter(|game| !term.is_empty() && format!("{} {}", game.title, game.store_id.clone().unwrap_or_default()).to_lowercase().contains(&term))
        .collect();
    let show_all = term.chars().count() >= 2;
    let open = ctrl.search_open && (!matches.is_empty() || show_all);
    let mut results = Vec::new();
    for (index, game) in matches.iter().take(8).enumerate() {
        let image = ctrl.peek_art(game.art(false));
        results.push(RecentRow {
            id: game.id.clone().into(),
            title: game.title.clone().into(),
            detail: game.last_played.as_deref().and_then(|value|chrono::DateTime::parse_from_rfc3339(value).ok()).map(|time|{let days=(chrono::Utc::now()-time.with_timezone(&chrono::Utc)).num_days().max(0);t.text(&if days==0{"Last played today".to_owned()}else{format!("Last played {days}d ago")})}).unwrap_or_else(||t.text(if game.ready(){"Ready to play"}else{"In your library"})).into(),
            art: image.clone().unwrap_or_default(),
            loaded: image.is_some(),
            focus_id: 14100 + index as i32,
        });
    }
    if let Some(page)=ctrl.global_suggestions.clone(){
        for product in page.items("products"){
            if results.len()>=8{break;}let Some(id)=product.text("productId")else{continue};
            if games.iter().any(|game|game.store_id.as_deref()==Some(id)||game.offer_product_id.as_deref()==Some(id)){continue;}
            let image=ctrl.peek_art(product.text("posterUrl").or_else(||product.text("thumbnailUrl")));
            results.push(RecentRow{id:format!("catalog:{id}").into(),title:product.string("title").into(),detail:product.string("publisher").into(),art:image.clone().unwrap_or_default(),loaded:image.is_some(),focus_id:14100+results.len() as i32});
        }
    }
    ui.set_search_open(open);
    ui.set_show_search_all(show_all);
    ui.set_search_results(sync_control_rows(ui.get_search_results(),results,|a,b| a.id == b.id));
    match snapshot::top_status(&snapshot, &t) {
        Some((label, tooltip)) => {
            ui.set_show_update(true);
            ui.set_update_label(label.into());
            ui.set_update_tooltip(tooltip.into());
        }
        None => ui.set_show_update(false),
    }

    // Hidden pages must not fetch/compete for the visible page's textures.
    if ctrl.page=="home" && !ctrl.detail.open {
    // ---------------------------------------------------------------- home
    let recent = ctrl.home_recent();
    let featured = recent.first();
    let mut primary = t.t("ui.import_a_game_54c0a6d");
    let mut primary_mode = "setup";
    let mut primary_enabled = true;
    let mut primary_busy = false;
    let mut state = String::new();
    let mut tone = "green";
    let mut body = String::new();
    let mut overline = "NEXUS LAUNCHER".to_string();
    let mut title = t.t("ui.your_pc_games_brought_together_354f2fc");
    let mut spotlight_art = None;
    if let Some(game) = featured.as_ref() {
        let history_only = snapshot::xbox_recent_key(&game.id);
        overline = t.t("ui.continue_playing_86c00e5");
        title = game.title.clone();
        let ready_body = t.t_values("ui.ready_in_your_library_ac8a64f", &[("publisher", game.publisher.as_deref().unwrap_or(&t.t("home.local_installation")))]);
        body = t.text(game.install_message.clone().unwrap_or(ready_body).as_str());
        let art = ctrl.recent_hero(game, false).or_else(||game.art(false).map(str::to_owned));
        spotlight_art = ctrl.peek_blur(art.as_deref());
        state = match game.install_state.as_str() {
            "ready" => t.t("ui.ready_5fa7aac"),
            "staged" => {
                tone = "amber";
                t.text_cs("Installed, launch unavailable", "Nainstalováno, spuštění není dostupné")
            }
            "incomplete" => {
                tone = "amber";
                t.t("ui.incomplete_75f33cd")
            }
            _ => {
                tone = "grey";
                t.t("ui.imported_321f179")
            }
        };
        primary = if history_only {
            overline = t.text_cs("Played on Xbox", "Hráno na Xboxu");
            body.clear();
            state.clear();
            if game.store_id.is_some() {
                primary_mode = "details";
                t.text_cs("Open game details", "Otevřít podrobnosti hry")
            } else {
                primary_mode = "store";
                primary_enabled = ctrl.implemented("catalog-search");
                t.text_cs("Search Store", "Hledat v Obchodě")
            }
        } else if ctrl.game_busy(&game.id) {
            primary_mode = "stop";
            primary_enabled = ctrl.can_stop_game(&game.id);
            primary_busy = !primary_enabled;
            if snapshot.child("gameOperation").and_then(|op|op.text("status"))==Some("finalizing"){t.text("Finishing session...")}else{t.t("ui.stop_cae7d57")}
        } else if ctrl.home_vc_blocks_play(&game.id) && !ctrl.home_runtime_checking(&game.id) {
            primary_mode = "details";
            body = t.text("Install the required Microsoft VC++ runtime before playing.");
            t.text("Open game details")
        } else if ctrl.can_attempt_home(&game.id) || ctrl.home_runtime_checking(&game.id) {
            primary_mode = "play";
            primary_enabled = ctrl.can_launch_home(&game.id);
            primary_busy = !primary_enabled && ctrl.home_runtime_checking(&game.id);
            t.t("ui.play_436e610")
        } else { t.t("ui.finish_setup_bc01ae7") };
    } else {
        body = t.text(&t.t("ui.import_an_existing_xodus_installation_or_install_a7f793f"));
    }
    if spotlight_art.is_none(){
        let art=ctrl.store.featured.as_ref().and_then(|feed|feed.items("products").first()).and_then(|p|p.text("heroUrl").or_else(||p.text("posterUrl"))).map(str::to_owned);
        spotlight_art=ctrl.peek_blur(art.as_deref());
    }
    ui.set_home_has_featured(featured.is_some());
    ui.set_cloud_saves(false);
    ui.set_cloud_label(Default::default());
    let featured_card = featured.map(|game| {
        let (image, contain) = ctrl.recent_image(game, false);
        card_row(&game.id, &game.title, &overline, "", image, contain, "", "", 1020, 0)
    }).unwrap_or_default();
    let featured_actions=featured.map(|game|serde_json::json!([game.id,primary_mode]).to_string().into()).into_iter().collect();
    ui.set_home_spotlight_action(sync_control_rows(ui.get_home_spotlight_action(),featured_actions,PartialEq::eq));
    ui.set_home_featured_card(featured_card);
    ui.set_spotlight_art(spotlight_art.clone().unwrap_or_default());
    ui.set_spotlight_art_loaded(spotlight_art.is_some());
    ui.set_spotlight_overline(overline.into());
    ui.set_spotlight_title(title.into());
    ui.set_spotlight_body(body.into());
    ui.set_spotlight_primary(primary.into());
    ui.set_spotlight_primary_mode(primary_mode.into());
    ui.set_spotlight_primary_enabled(primary_enabled);
    ui.set_spotlight_primary_busy(primary_busy);
    ui.set_spotlight_library(t.t("ui.view_library_108eb25").into());
    ui.set_spotlight_state(state.into());
    ui.set_spotlight_state_tone(tone.into());

    let picks:Vec<Json>=ctrl.store.featured.as_ref().map(|feed|feed.items("products").iter().take(40).cloned().collect()).unwrap_or_default();
    let secondary_cards:Vec<GameCard>=picks.iter().enumerate().map(|(index,product)|{
        let art=product.text("squareUrl").or_else(||product.text("posterUrl")).or_else(||product.text("imageUrl"));
        let image=ctrl.shelf_art(0,index,art);
        let id=product.text("productId").unwrap_or("");let mut row=card_row(id,product.text("title").unwrap_or(""),product.text("publisher").unwrap_or(""),"",image,false,"","",1250+index as i32,0);
        if ctrl.product_access(id).as_deref()==Some("gamepass")||product.text("includedWith").is_some_and(|value|value.to_ascii_lowercase().contains("game pass")){row.badge=t.t("ui.game_pass_5c83b40").into();}row
    }).collect();
    ui.set_home_secondary(sync_control_rows(ui.get_home_secondary(),secondary_cards,same_game_controls));
    ui.set_home_picks_title(t.text("Picks for you").into());
    ui.set_home_picks_busy(picks.is_empty() && ctrl.store.featured_loading);
    ui.set_home_picks_note(if let Some(error)=&ctrl.store.featured_error{t.text(error)}else if picks.is_empty() && ctrl.store.featured_loading{t.text("Loading game picks...")}else if picks.is_empty(){t.text("Browse the Store to discover games.")}else{String::new()}.into());

    let recent_cards: Vec<GameCard> = recent.iter()
        .enumerate()
        .map(|(index, game)| {
            let (image, contain) = if index == 0 { (None, true) } else { ctrl.recent_image(game, true) };
            card_row(&game.id, &game.title, game.publisher.as_deref().unwrap_or_default(), "", image, contain, "", "", 1200 + index as i32, 0)
        })
        .collect();
    ui.set_recent_title(t.text("Recently played").into());
    ui.set_see_all(t.t("ui.see_all_d7a8c44").into());
    ui.set_recent_games(sync_control_rows(ui.get_recent_games(),recent_cards,same_game_controls));
    ui.set_publisher_fallback(t.t("ui.in_your_library_b9da1b7").into());
    ui.set_home_empty_title(t.text("Nothing played yet").into());
    ui.set_home_empty_action(t.t("ui.view_library_108eb25").into());
    ui.set_home_empty_detail(t.text("Games you launch from Nexus will appear here.").into());

    // Game Pass shelf: honest state, rows only from a successful reply.
    let gamepass = ctrl.gamepass.clone();

    let gamepass_rows: Vec<GameCard> = gamepass
        .shelf
        .as_ref()
        .map(|shelf| {
            shelf
                .items("products")
                .iter()
                .enumerate()
                .map(|(index, product)| {
                    let image = ctrl.shelf_art(1,index,product.text("squareUrl").or_else(||product.text("posterUrl")));
                    let publisher = product.text("publisher").unwrap_or(product.text("productId").unwrap_or("")).to_string();
                    let mut row = card_row(product.text("productId").unwrap_or(""), product.text("title").unwrap_or(""), &publisher, "", image, false, "", "", 1300 + index as i32, 0);
                    row.badge = t.t("ui.game_pass_5c83b40").into();
                    row
                })
                .collect()
        })
        .unwrap_or_default();
    ui.set_gamepass_games(sync_control_rows(ui.get_gamepass_games(),gamepass_rows,same_game_controls));
    ui.set_gamepass_busy(gamepass.phase == crate::controller::GamepassPhase::Loading);
    ui.set_gamepass_error(if gamepass.shelf.is_none(){gamepass.error.clone().unwrap_or_default()}else{String::new()}.into());
    ui.set_gamepass_stale(if gamepass.phase == crate::controller::GamepassPhase::Stale && gamepass.shelf.is_some() {
        t.text_cs("Last loaded", "Naposledy načtené")
    } else { String::new() }.into());
    ui.set_gamepass_title(t.text("Recently added to Game Pass").into());
    ui.set_gamepass_badge(t.t("ui.game_pass_5c83b40").into());
    ui.set_gamepass_loading(t.t("ui.loading_live_store_collection_20763b0").into());
    // Only an actually successful, empty reply may claim an empty shelf.
    ui.set_gamepass_warning(
        match gamepass.phase {
            crate::controller::GamepassPhase::Empty => t.t("ui.no_new_pc_game_pass_games_are_available_right_now_08d8175"),
            crate::controller::GamepassPhase::Stale => t.t("ui.showing_the_last_loaded_pc_game_pass_list_try_agai_4344aca"),
            _ => String::new(),
        }
        .into(),
    );
    ui.set_gamepass_retry(t.t("ui.try_again_d8b839").into());

    }
    // First run: blocks the app until `firstRunCompleted` is written.
    paint_wizard(ctrl, ui);
    let _ = settings;
    paint_library(ctrl, ui, &snapshot, &games, &auth);
    paint_store(ctrl, ui);
    paint_queue(ctrl, ui);
    paint_settings(ctrl, ui);
    paint_detail(ctrl, ui);
    paint_social(ctrl, ui);
    paint_content(ctrl, ui);
    if ctrl.detail.open {
        eprintln!(
            "[nexus-detail] rendered gallery={}/{} achievements={} facts={} art_ready={}",
            ctrl.gallery.map(|index| index + 1).unwrap_or(0),
            ctrl.detail_gallery().len(),
            slint::Model::row_count(&ui.get_detail_achievements()),
            slint::Model::row_count(&ui.get_detail_facts()),
            ctrl.images_ready_count(),
        );
    }
    paint_overlays(ctrl, ui);
}

/// DLC/content dialog (renderer `GameContentDialog` + `ContentList`). Item
/// statuses and their action enablement come from the applied plan.
fn paint_content(ctrl: &mut Controller, ui: &App) {
    let t = ctrl.lang().clone();
    let content = ctrl.content.clone();
    ui.set_content_open(content.open);
    if !content.open {
        return;
    }
    let snapshot = ctrl.snapshot().clone();
    let game = snapshot::game(&snapshot, &content.game_id);
    let plan = content.plan.clone().unwrap_or(Json::Null);
    ui.set_content_title(t.t_values("ui.content_for_73287b5", &[("game", game.as_ref().map(|game| game.title.as_str()).unwrap_or(""))]).into());
    ui.set_content_game_title(game.as_ref().map(|game| game.title.clone()).unwrap_or_default().into());
    let can_install = ctrl.implemented("install-game-content");
    ui.set_content_policy(if can_install { String::new() }
        else { t.text_cs("Add-on installation is unavailable.","Instalace doplňků není dostupná.") }.into());
    ui.set_content_loading_label(if content.waiting_for_transfer {
        if ctrl.library_install_active() {
            t.text_cs("Waiting for the active transfer to finish before checking add-ons.","Doplňky ověříme, jakmile skončí probíhající přenos.")
        } else { t.text_cs("Add-ons will be checked after you close the game.","Doplňky se ověří po ukončení hry.") }
    } else {t.t("ui.checking_account_licenses_and_packages_1ace530")}.into());
    ui.set_content_error(t.text(&content.error.clone().unwrap_or_default()).into());
    ui.set_content_runtime_warning(
        if plan.flag("runtimeSupported") == Some(false) { plan.text("runtimeReason").map(|reason|t.text(reason)).unwrap_or_else(||t.t("ui.update_the_nexus_runtime_in_settings_before_inst_ace6eca")) } else { String::new() }.into(),
    );
    ui.set_content_refresh_label(t.t("ui.refresh_0e91610").into());
    ui.set_content_close_label(t.t("ui.close_7d9eb7a").into());
    ui.set_content_empty_label(if content.retry.is_some() { t.text("This add-on is no longer listed for the installed game.") }
        else { t.t("ui.no_related_add_ons_were_found_for_this_game_37fb940") }.into());
    ui.set_content_loading(content.loading || content.waiting_for_transfer);
    ui.set_content_pending(content.pending.clone().unwrap_or_default().into());
    let queue_active = snapshot::downloads(&snapshot).iter().any(|task| task.active() && task.game_id.as_deref() == Some(content.game_id.as_str()));
    ui.set_content_queue_note(
        if queue_active { t.t("ui.content_download_is_in_install_queue_pause_resum_69c2b12") } else { String::new() }.into(),
    );
    let op_busy = snapshot
        .child("gameOperation")
        .map(|operation| matches!(operation.text("status").unwrap_or(""), "preparing" | "running" | "stopping" | "finalizing"))
        .unwrap_or(false);
    ui.set_content_busy(op_busy);
    let mut items = Vec::new();
    for item in plan.items("items") {
        if content.retry.as_ref().is_some_and(|(_, product)| item.text("productId") != Some(product.as_str())) { continue; }
        let status = item.text("status").unwrap_or("");
        let status_label = match status {
            "installed" => t.t("ui.installed_f8b32f4"),
            "verify" => t.t("ui.license_check_required_cb65e96"),
            "available" => t.t("ui.not_installed_d177cdc"),
            "license-only" => t.t("ui.no_download_required_56d8478"),
            "bundle" => t.t("ui.content_bundle_ccfe4f2"),
            "unsupported" => t.t("ui.unsupported_package_d72ac5f"),
            _ => t.t("ui.unavailable_ca18449"),
        };
        let access = match item.text("access") {
            Some("owned") => t.t("ui.owned_17b760c"),
            Some("gamepass") => t.t("ui.game_pass_5c83b40"),
            Some("other") => t.t("ui.other_access_542b2ae"),
            _ => t.t("ui.license_not_verified_b4ac386"),
        };
        let enabled = ctrl.content_item_installable(item);
        let action = if enabled { t.t("ui.install_569ca49") } else { String::new() };
        let mut detail = format!("{access} · {status_label}");
        if let Some(bytes) = item.number("downloadBytes") {
            detail.push_str(&format!(" · {}", &t.t("ui.download_7502fd3")));
            detail.push_str(&format!(" {:.1} {}", bytes / 1024.0 / 1024.0, t.t("ui.mib_dea6cb8")));
        }
        let note = item.text("note").unwrap_or("");
        items.push(crate::generated::ContentItem {
            product_id: item.text("productId").unwrap_or("").into(),
            title: item.text("title").unwrap_or("").into(),
            status: status_label.into(),
            detail: if note.is_empty() { detail } else { format!("{detail}
{}", t.text(note)) }.into(),
            action: action.into(),
            action_enabled: enabled,
        });
    }
    ui.set_content_items(sync_control_rows(ui.get_content_items(),items,|a,b| a.product_id == b.product_id && a.action == b.action));
}

/// Xbox social surface (XboxSocial.tsx): tabs, people, inbox, conversation and
/// the party panel from real replies only.
fn paint_social(ctrl: &mut Controller, ui: &App) {
    if !ctrl.social_open{return;}
    let t = ctrl.lang().clone();
    let snapshot = ctrl.snapshot().clone();
    let auth = AuthVm::from_json(&snapshot);
    let identity=auth.player.clone().or_else(||if auth.stored==Some(true){auth.username.clone()}else{None});
    let social=if ctrl.social.identity==identity{ctrl.social.clone()}else{crate::controller::SocialState::default()};
    let signed_in = auth.player.is_some() || auth.stored == Some(true);
    ui.set_social_signed_in(signed_in);
    ui.set_social_sign_in_notice(t.t("social.sign_in_through_nexus_settings_to_load_friends_and_mess_134b98").into());
    ui.set_social_people_title(if social.choosing_chat{t.text("New chat")}else{t.t("social.people_7db208")}.into());
    ui.set_social_chats_title(t.t("social.chats_ef5b40").into());
    ui.set_social_refresh(t.t("ui.refresh_0e91610").into());
    ui.set_social_back(t.text("Back").into());
    ui.set_social_new_chat(t.text("New chat").into());
    ui.set_social_search_label(t.text("Search players").into());
    ui.set_social_search_placeholder(t.text("Search gamertags").into());
    ui.set_social_search_value(social.search.clone().into());
    ui.set_social_empty(t.t("social.message_unavailable").into());
    ui.set_social_loading(t.t("ui.loading_ba3bbbe").into());
    ui.set_social_loading_active(ctrl.social_loading());
    ui.set_social_busy(ctrl.social_sending());
    ui.set_social_problem(social.problem.clone().unwrap_or_default().into());
    let own_profile=social.profile_target.is_empty()||social.profile_target=="me";
    ui.set_social_profile_is_own(own_profile);
    ui.set_social_profile_message_label(t.t("social.send_message_93a26b").into());
    ui.set_social_profile_party_session(ctrl.profile_party_invite_session(&social.profile_target).unwrap_or_default().into());
    ui.set_social_profile_party_label(t.text_cs("Invite to Party", "Pozvat do Party").into());
    ctrl.paint_relationship(ui);
    ctrl.paint_people_list(ui);
    ui.set_social_choosing_chat(social.choosing_chat);
    ui.set_social_profile_target(social.profile_target.clone().into());
    ui.set_social_in_detail(social.selected.is_some()||social.choosing_chat||(social.tab=="profile"&&!own_profile));
    ui.set_social_tab(social.tab.clone().into());

    // Read-only Party is available independently of the media owner.
    let party_available = ctrl.party_reads_available();
    let mut tabs = Vec::new();
    let mut icons: Vec<slint::Image> = Vec::new();
    let icons_global = ui.global::<Icons>();
    let mut push = |key: &str, label: String, icon: slint::Image, index: i32| {
        tabs.push(crate::generated::SocialTab { key: key.into(), label: label.into(), selected: social.tab == key, focus_id: 9500 + index });
        icons.push(icon);
    };
    if party_available {
        push("party", t.t("social.party_dfa82f"), slint::Image::default(), 0);
    }
    push("friends", t.t("social.people_7db208"), icons_global.get_people(), 1);
    push("chats", t.t("social.chats_ef5b40"), icons_global.get_chat(), 2);
    push("profile", t.t("social.your_xbox_profile_95979b"), icons_global.get_toast_info(), 3);
    ui.set_social_tabs(sync_control_rows(ui.get_social_tabs(),tabs,|a,b| a.key == b.key));
    ui.set_social_tab_icons(sync_model(ui.get_social_tab_icons(),icons));
    let own_initial = auth.gamertag.clone().or_else(|| auth.player.clone()).unwrap_or_default();
    let initial: String = own_initial.chars().next().map(|ch| ch.to_uppercase().to_string()).unwrap_or_default();
    ui.set_social_own_initial(initial.into());
    let avatar = ctrl.peek_avatar(auth.avatar.as_deref());
    ui.set_social_own_avatar(avatar.clone().unwrap_or_default());
    ui.set_social_own_avatar_loaded(avatar.is_some());

    let profile=social.profile.as_ref();
    let known_profile=social.people.as_ref().into_iter().chain(social.friends.as_ref()).chain(social.lists.rows.as_ref()).flat_map(|rows|rows.items("")).find(|person|person.text("xuid")==Some(social.profile_target.as_str()));
    let profile_name=profile.and_then(|p|p.text("gamertag")).or_else(||known_profile.and_then(|p|p.text("gamertag"))).map(str::to_owned).or_else(||if own_profile{auth.gamertag.clone()}else{None}).unwrap_or_else(||t.text("Xbox player"));
    let profile_art=ctrl.peek_avatar(profile.and_then(|p|p.text("avatarUrl")).or_else(||known_profile.and_then(|p|p.text("avatarUrl"))).or_else(||if own_profile{auth.avatar.as_deref()}else{None}));
    ui.set_social_profile_name(profile_name.into());
    ui.set_social_profile_games_label(t.t("social.games_d9dae7").into());
    ui.set_social_full_profile_label(t.t("social.open_full_xbox_profile_640631").into());
    ui.set_social_full_profile_enabled(false);
    let score=profile.and_then(|p|p.text("gamerscore").map(str::to_owned).or_else(||p.number("gamerscore").map(|n|format!("{n:.0}"))));
    ui.set_social_profile_score(score.map(|n|format!("{n} G")).unwrap_or_default().into());
    ui.set_social_profile_avatar(profile_art.clone().unwrap_or_default());ui.set_social_profile_avatar_loaded(profile_art.is_some());
    let bio=profile.and_then(|p|p.text("bio")).unwrap_or("");
    let location=profile.and_then(|p|p.text("location")).unwrap_or("");
    let counts=[("friends","Friends"),("followers","Followers"),("following","Following")].into_iter().filter_map(|(key,label)|{
        let value=profile?.child("counts")?.number(key)?;
        (value.is_finite() && value>=0.0 && value.fract()==0.0).then(||crate::generated::ProfileCount{label:t.text(label).into(),value:format!("{value:.0}").into()})
    }).collect::<Vec<_>>();
    let additional_details=!bio.is_empty() || !location.is_empty() || !counts.is_empty();
    ui.set_social_profile_bio(bio.into());
    ui.set_social_profile_location(location.into());
    ui.set_social_profile_counts(model(counts));
    ui.set_social_profile_about(t.t("social.about_4efca0").into());
    let active_profile=signed_in && social.tab=="profile";
    ui.set_social_profile_status(if active_profile && social.profile_failed {
        t.text("Xbox could not load this player’s profile. Their privacy settings may limit the details available.")
    } else if active_profile && profile.is_none() {
        t.t("social.loading_xbox_profile_ffd580")
    } else if ctrl.expanded_profile && !additional_details {
        t.t("social.xbox_hasn_t_shared_additional_profile_details_for_this_a223b6")
    } else {String::new()}.into());
    let can_retry=active_profile && ctrl.implemented("xbox-social-people");
    ui.set_social_profile_failed(can_retry && social.profile_failed);
    ui.set_social_profile_games_failed(can_retry && social.profile_games_failed);
    ui.set_social_profile_retry_label(t.t("social.try_again_d8b839").into());
    let history=social.profile_games.as_ref().map(|games|games.items("items").iter().take(100).map(|game|{
        let art=ctrl.peek_art(game.text("imageUrl"));
        let mut detail=Vec::new();
        if let Some(last)=game.text("lastPlayed").and_then(|last|chrono::DateTime::parse_from_rfc3339(last).ok()) {
            let pattern = match t.code().split('-').next() { Some("en") => "%-d %b %Y, %H:%M", Some("cs" | "sk" | "de") => "%-d. %-m. %Y, %H:%M", _ => "%-d/%-m/%Y, %H:%M" };
            detail.push(format!("{}: {}",t.t("ui.last_played_63abe4e"),last.with_timezone(&chrono::Local).format(pattern)));
        }
        for (current, total, label, no_total) in [("achievementsUnlocked","achievementsTotal","achievements","achievements unlocked"),("currentGamerscore","totalGamerscore","Gamerscore","Gamerscore")] {
            let Some(count)=game.number(current).filter(|count|count.is_finite() && *count>=0.0 && count.fract()==0.0) else {continue;};
            let max=game.number(total).filter(|max|*max>0.0 && *max>=count && max.fract()==0.0);
            if let Some(max)=max {detail.push(format!("{count:.0} / {max:.0} {}",t.text(label)));}
            else if count>0.0 {detail.push(format!("{count:.0} {}",t.text(no_total)));}
        }
        crate::generated::ProfileGame{title:game.string("name").into(),detail:detail.join("\n").into(),art:art.clone().unwrap_or_default(),loaded:art.is_some()}
    }).collect::<Vec<_>>()).unwrap_or_default();
    ui.set_social_profile_games_status(if active_profile && social.profile_games_failed {
        t.text("Xbox could not share this player’s game history. It may be private.")
    } else if active_profile && social.profile_games.is_none() {
        t.t("ui.loading_games_578df84")
    } else if active_profile && history.is_empty() {
        t.t("social.no_games_shared_by_this_player_282d02")
    } else if social.profile_games.as_ref().is_some_and(|games|games.flag("truncated")==Some(true)) {
        format!("{} {} {}",t.t("social.showing_the_first_7e92a4"),history.len(),t.t("social.games_shared_by_xbox_307e6c"))
    } else {String::new()}.into());
    ui.set_social_profile_games(model(history));

    // People list.
    let mut people = Vec::new();
    let remote = !social.choosing_chat && social.search.trim().is_empty() && social.lists.list != crate::controller::people_controller::List::Friends;
    let shown_people = if remote { social.lists.rows.as_ref() } else if social.search.trim().is_empty() { social.friends.as_ref() } else { social.people.as_ref() };
    if let Some(friends) = shown_people {
        for (index, friend) in friends.items("").iter().enumerate().take(if remote { 100 } else { 40 }) {
            let (gamertag, suffix) = crate::domain::util::split_gamertag(friend.text("gamertag").unwrap_or(""));
            let image = ctrl.peek_avatar(friend.text("avatarUrl"));
            people.push(crate::generated::SocialPerson {
                xuid: friend.text("xuid").unwrap_or("").into(),
                gamertag: gamertag.into(),
                suffix: suffix.unwrap_or_default().into(),
                presence: friend.text("presence").unwrap_or("").to_string().into(),
                online: friend.bool_or("online", false),
                avatar: image.clone().unwrap_or_default(),
                avatar_loaded: image.is_some(),
                reason: friend.text("reason").unwrap_or("").into(),
                focus_id: 9600 + index as i32,
                menu_id: 9700 + index as i32,
            });
        }
    }
    ui.set_social_people_count(people.len().to_string().into());
    ui.set_social_people(sync_control_rows(ui.get_social_people(),people,|a,b| a.xuid == b.xuid));
    ctrl.paint_incoming_invites(ui);
    ctrl.paint_runtime_invite_picker(ui);

    // Inbox.
    let mut inbox = Vec::new();
    if let Some(conversations) = &social.inbox {
        for (index, row) in conversations.items("").iter().enumerate().take(40) {
            let peer=row.items("participants").first().and_then(Json::as_str);
            let person=social.friends.as_ref().and_then(|friends|friends.items("").iter().find(|person|person.text("xuid")==peer));
            let image = ctrl.peek_avatar(person.and_then(|p|p.text("avatarUrl")).or_else(||row.text("avatarUrl")));
            let preview = row.child("lastMessage").and_then(|message| message.text("text")).unwrap_or("").to_string();
            inbox.push(crate::generated::SocialConversation {
                id: row.text("id").unwrap_or("").into(),
                gamertag: person.and_then(|p|p.text("gamertag")).or_else(||row.text("gamertag")).unwrap_or("").into(),
                preview: preview.into(),
                unread: row.bool_or("unread", false),
                avatar: image.clone().unwrap_or_default(),
                avatar_loaded: image.is_some(),
                enabled: row.text("type")==Some("OneToOne")&&row.items("participants").len()==1,
                focus_id: 9800 + index as i32,
            });
        }
    }
    ui.set_social_inbox(sync_control_rows(ui.get_social_inbox(),inbox,|a,b| a.id == b.id && a.enabled == b.enabled));

    // Conversation view.
    let selected = social.selected.clone();
    let person=social.friends.as_ref().and_then(|friends|friends.items("").iter().find(|person|person.text("xuid")==selected.as_deref()));
    let peer_profile=social.profile.as_ref().filter(|p|p.text("xuid")==selected.as_deref());
    let peer_name=person.and_then(|p|p.text("gamertag")).or_else(||peer_profile.and_then(|p|p.text("gamertag"))).unwrap_or("Xbox player");
    ui.set_social_chat_heading(if selected.is_some(){peer_name}else{""}.into());
    ui.set_chat_pop_out_enabled(selected.as_ref().is_some_and(|peer| ctrl.can_pop_chat(peer)));
    ui.set_chat_pop_out_peer(selected.clone().unwrap_or_default().into());
    ui.set_profile_pop_out_enabled(ctrl.can_pop_chat(&social.profile_target));
    ui.set_pop_out_chat_label(if t.code().split('-').next()==Some("cs"){"Otevřít chat v okně".into()}else{t.t("social.pop_out_chat_b325ca").into()});
    let peer_art=ctrl.peek_avatar(person.and_then(|p|p.text("avatarUrl")).or_else(||peer_profile.and_then(|p|p.text("avatarUrl"))));
    ui.set_social_chat_avatar(peer_art.clone().unwrap_or_default());ui.set_social_chat_avatar_loaded(peer_art.is_some());
    ui.set_social_chat_subtitle(t.t("social.chats_ef5b40").into());
    ui.set_social_chat_empty(t.text("No messages in this conversation.").into());
    ui.set_social_chat_compose(t.t("social.type_a_message_00cd58").into());
    ui.set_social_chat_draft(social.draft.clone().into());
    ui.set_social_chat_send(t.text("Send").into());
    ui.set_social_chat_typed(social.draft.chars().count() as i32);
    ui.set_social_chat_sending(ctrl.social_sending());
    ui.set_social_chat_problem(social.chat_problem.clone().unwrap_or_default().into());
    ui.set_social_messages(chat_messages(social.conversation.as_ref(), ctrl.social_pending_text(), &t));

    // The read-only overview is retained when the media service is unavailable.
    let party = &ctrl.party_reads;
    let voice=ctrl.party_voice();
    let phase=voice.and_then(|v|v.text("phase")).unwrap_or("idle");
    let mic=voice.is_some_and(|v|v.bool_or("mic",false));
    let retry=voice.is_some_and(|v|v.bool_or("retryLeave",false));
    let actions=party_actions(ctrl,|id|ctrl.party_friend_name(id).or_else(||social.friends.as_ref().and_then(|rows|rows.items("").iter().find(|row|row.text("xuid")==Some(id)))
        .and_then(|row|row.text("gamertag")).map(str::to_owned)));
    ui.set_social_party_members_title(if actions.iter().any(|row|!row.member_name.is_empty()) {t.text_cs("Party members", "Členové Party").into()} else {Default::default()});
    let session=voice.and_then(|v|v.text("session")).unwrap_or("");
    let same_session=ui.get_social_party_session().as_str()==session;
    ui.set_social_party_actions(sync_control_rows(ui.get_social_party_actions(),actions,|a,b| same_session && a.key == b.key && a.label == b.label));
    ui.set_social_party_session(session.into());
    ui.set_social_party_error(voice.and_then(|v|v.text("error")).map(|s|t.text(s)).unwrap_or_default().into());
    ui.set_social_party_status(match phase {
        "connecting"=>t.text_cs("Connecting to Xbox Party…","Připojuji se k Xbox Party…"),
        "connected"=>t.text_cs("Connected to Xbox Party","Připojeno k Xbox Party"),
        "leaving"=>t.text_cs("Leaving Xbox Party…","Opouštím Xbox Party…"),
        _=>t.t("social.party_dfa82f"),
    }.into());
    let mut voice_note=if voice.is_none() {
        t.text_cs("Joining parties and voice chat are not available yet.", "Připojení k Party a hlasový chat zatím nejsou dostupné.")
    } else if phase=="connected" && mic {
        t.text_cs("Your microphone is on.","Mikrofon je zapnutý.")
    } else if phase=="connected" {
        t.text_cs("Your microphone is off.","Mikrofon je vypnutý.")
    } else if !party.existing.is_empty() && matches!(phase,"idle"|"error") && !retry {
        t.text_cs("Leaving an existing Party also disconnects this account on the other device.","Opuštění existující Party odpojí tento účet i na druhém zařízení.")
    } else {
        t.text_cs("Voice starts with your microphone off.","Hovor začíná s vypnutým mikrofonem.")
    };
    if ctrl.party_recipient_waits_for_connection() {
        voice_note.push('\n');
        voice_note.push_str(&t.text_cs("Connect here to review the proposed recipient. No invitation has been sent.","Po připojení tady můžeš zkontrolovat navrženého příjemce. Pozvánka zatím neodešla."));
    }
    ui.set_social_party_voice_note(voice_note.into());
    ui.set_social_party_refresh_label(t.text_cs("Refresh", "Obnovit").into());
    ui.set_social_party_refresh_ready(party_available && !party.loading());
    ui.set_social_party_active_summary(if matches!(phase,"connecting"|"connected"|"leaving") || retry {
        String::new()
    } else if !party_available {
        t.text_cs("Xbox Party status is unavailable.", "Stav Xbox Party není dostupný.")
    } else if party.failed[0] {
        t.text_cs("Could not check active Xbox parties.", "Aktivní Xbox Party se nepodařilo ověřit.")
    } else {
        match party.active {
            Some(0) => t.text_cs("No active Xbox party on this account.", "Tento účet není v žádné aktivní Xbox Party."),
            Some(_) => t.text_cs("This Xbox account is already in a party.", "Tento účet Xbox už je v Party."),
            None => t.t("ui.loading_ba3bbbe"),
        }
    }.into());
    let now = chrono::Utc::now().timestamp_millis() as f64;
    let invitations: Vec<slint::SharedString> = party.invites.as_ref().filter(|_| party_available).into_iter()
        .flat_map(|rows| rows.items(""))
        .filter(|row| row.number("expiresAt").is_some_and(|at| at > now))
        .filter_map(|row| row.text("gamertag").map(Into::into))
        .collect();
    ui.set_social_party_invitations_title(t.text_cs("Party invitations", "Pozvánky do Party").into());
    ui.set_social_party_invite_summary(if !party_available || party.failed[1] {
        t.text_cs("Could not load Xbox Party invitations.", "Pozvánky do Xbox Party se nepodařilo načíst.")
    } else if party.invites.is_none() {
        t.t("ui.loading_ba3bbbe")
    } else if invitations.is_empty() {
        t.text_cs("No active Party invitations.", "Žádné platné pozvánky do Party.")
    } else { String::new() }.into());
    ui.set_social_party_invitations(model(invitations));
    let recipients=ctrl.party_recipient_view();
    ui.set_social_party_recipient_open(recipients.is_some());
    ui.set_social_party_recipient_title(t.text_cs("Invite an Xbox friend", "Pozvat přítele z Xboxu").into());
    ui.set_social_party_recipient_send(t.text_cs("Invite", "Pozvat").into());
    ui.set_social_party_recipient_can_choose(recipients.as_ref().is_some_and(|v|v.can_choose));
    ui.set_social_party_recipient_can_send(recipients.as_ref().is_some_and(|v|v.can_send));
    if let Some(view)=recipients {
        let selected=view.options.iter().position(|(token,_)|token==&view.selected).map_or(0,|index|index as i32+1);
        let (mut keys,mut names)=(vec![slint::SharedString::default()],vec![slint::SharedString::from(t.text_cs("Choose a friend","Vyber přítele"))]);
        for (token,name) in view.options {keys.push(token.into());names.push(name.into());}
        ui.set_social_party_recipient_keys(sync_model(ui.get_social_party_recipient_keys(),keys));
        ui.set_social_party_recipient_names(sync_model(ui.get_social_party_recipient_names(),names));
        ui.set_social_party_recipient_key(view.selected.into());
        ui.set_social_party_recipient_index(selected);
        ui.set_social_party_recipient_label(view.label.into());
        ui.set_social_party_recipient_status(view.status.into());
    } else {
        ui.set_social_party_recipient_keys(model(Vec::new()));
        ui.set_social_party_recipient_names(model(Vec::new()));
        ui.set_social_party_recipient_key(Default::default());
    }
    let _ = &snapshot;
}

pub(crate) fn party_actions(ctrl:&Controller, friend_name:impl Fn(&str)->Option<String>)->Vec<crate::generated::PartyAction>{
    let t=ctrl.lang();let party=&ctrl.party_reads;let voice=ctrl.party_voice();
    let phase=voice.and_then(|v|v.text("phase")).unwrap_or("idle");
    let mic=voice.is_some_and(|v|v.bool_or("mic",false));
    let retry=voice.is_some_and(|v|v.bool_or("retryLeave",false));
    let pending=ctrl.party_command_pending();
    let audio_pending=pending||voice.is_some_and(|v|v.bool_or("controlPending",false));
    let mut actions=Vec::new();
    let mut action=|key:&str,label:String,focus_id,enabled,member:Option<(String,String)>| {
        let (name,detail)=member.unwrap_or_default();
        actions.push(crate::generated::PartyAction{key:key.into(),label:label.into(),focus_id,enabled,member_name:name.into(),member_detail:detail.into()});
    };
    let detail=|row:&Json,status:String|if row.text("role")==Some("owner") {
        format!("{} · {status}",t.text_cs("Owner","Vlastník"))
    }else{status};
    if let Some(voice)=voice {
        if retry || matches!(phase,"connected"|"connecting") {
            action("leave",if retry {t.text_cs("Retry Leave","Zkusit opustit znovu")} else {t.text_cs("Leave Party","Opustit Party")},9461,!ctrl.party_leave_pending(),None);
        } else if matches!(phase,"idle"|"error") {
            if party.existing.is_empty() {
                action("start",t.text_cs("Start a Party","Založit Party"),9460,party.active==Some(0)&&!pending&&!party.loading(),None);
            } else {
                for (i,key) in party.existing.iter().enumerate() {
                    let i=i as i32;
                    let connect=t.text_cs("Connect here","Připojit se tady");
                    let leave=t.text_cs("Leave existing Party","Opustit existující Party");
                    let suffix=if party.existing.len()>1 {format!(" ({})",i+1)}else{String::new()};
                    action(&format!("connect-existing:{key}"),format!("{connect}{suffix}"),16200+2*i,!pending&&!party.loading(),None);
                    action(&format!("leave-existing:{key}"),format!("{leave}{suffix}"),16201+2*i,!pending&&!party.loading(),None);
                }
            }
        }
        if matches!(phase,"idle"|"error") && !retry && party.active==Some(0) {
            if let Some(inbox)=party.invites.as_ref() {
                let now=chrono::Utc::now().timestamp_millis() as f64;
                for (index,invite) in inbox.items("").iter().take(100).enumerate() {
                    let (Some(key),Some(name))=(invite.text("selection").filter(|key|crate::core_party_service::valid_selection(key)),invite.text("gamertag")) else{continue;};
                    if !invite.number("expiresAt").is_some_and(|when|when>now){continue;}
                    let join=t.text_cs("Join Party from","Přijmout pozvánku do Party od");
                    action(&format!("accept-invite:{key}"),format!("{join} {name}"),16400+index as i32,!pending&&!party.loading(),None);
                }
            }
        }
        if phase=="connected" {
            action(if mic{"mic-off"}else{"mic-on"},if mic{t.text_cs("Turn microphone off","Vypnout mikrofon")}else{t.text_cs("Turn microphone on","Zapnout mikrofon")},9462,!audio_pending,None);
            if let Some(me)=voice.child("selfMember").filter(|row|matches!(row,Json::Object(_))) {
                let status=if mic{t.text_cs("Microphone on","Mikrofon zapnutý")}else{t.text_cs("Microphone off","Mikrofon vypnutý")};
                action("",String::new(),0,false,Some((t.text_cs("You","Ty"),detail(me,status))));
            }
            for (i,peer) in voice.items("peers").iter().take(128).enumerate() {
                let Some(id)=peer.text("xuid").filter(|id|crate::core_social::xuid(id)) else {continue;};
                let name=friend_name(id).map(|name|name.chars().filter(|c|!c.is_control()).take(64).collect::<String>())
                    .filter(|name|!name.trim().is_empty()).unwrap_or_else(||t.text_cs("Xbox player","Hráč Xboxu"));
                let muted=peer.bool_or("muted",false);
                let verb=if muted{t.text_cs("Unmute","Zrušit ztlumení")}else{t.text_cs("Mute","Ztlumit")};
                let status=if muted{t.text_cs("Muted for you","U tebe ztlumený")}else{t.text_cs("Not muted locally","U tebe neztlumený")};
                action(&format!("{}:{id}",if muted{"unmute"}else{"mute"}),verb,16000+i as i32,!audio_pending,Some((name,detail(peer,status))));
            }
        }
    }
    actions
}

fn chat_timestamp(raw: &str, today: chrono::NaiveDate, czech: bool) -> String {
    use chrono::Datelike;
    let Ok(value) = chrono::DateTime::parse_from_rfc3339(raw) else { return String::new() };
    let local = value.with_timezone(&chrono::Local);
    let format = match (local.date_naive() == today, local.year() == today.year(), czech) {
        (true, _, _) => "%H:%M",
        (false, true, true) => "%-d. %-m. %H:%M",
        (false, true, false) => "%b %-d, %H:%M",
        (false, false, true) => "%-d. %-m. %Y %H:%M",
        (false, false, false) => "%b %-d, %Y %H:%M",
    };
    local.format(format).to_string()
}

#[test]
fn chat_timestamp_uses_local_time_and_keeps_dates_for_older_messages() {
    let raw = "2026-11-30T21:15:00Z";
    let local = chrono::DateTime::parse_from_rfc3339(raw).unwrap().with_timezone(&chrono::Local);
    let day = local.date_naive();
    assert_eq!(chat_timestamp(raw, day, true), local.format("%H:%M").to_string());
    assert_eq!(chat_timestamp(raw, day.pred_opt().unwrap(), true), local.format("%-d. %-m. %H:%M").to_string());
    assert_eq!(chat_timestamp(raw, day.pred_opt().unwrap(), false), local.format("%b %-d, %H:%M").to_string());
    assert!(chat_timestamp("bad input", day, false).is_empty());
}

pub(crate) fn chat_messages(conversation: Option<&Json>, pending: Option<(&str,&str)>, lang: &crate::i18n::Lang) -> slint::ModelRc<crate::generated::SocialMessage> {
    let today = chrono::Local::now().date_naive();
    let czech = lang.code().split('-').next() == Some("cs");
    let mut messages = Vec::new();
    if let Some(conversation) = conversation {
        for message in conversation.items("").iter() {
            messages.push(crate::generated::SocialMessage {
                id: message.text("id").unwrap_or("").into(),
                text: message.text("text").unwrap_or("").into(),
                time: message.text("timestamp").map(|raw| chat_timestamp(raw, today, czech)).unwrap_or_default().into(),
                mine: message.bool_or("mine", false),
                filtered: message.bool_or("hidden", false),
            });
        }
    }
    if let Some((id,text))=pending {
        messages.push(crate::generated::SocialMessage {
            id:format!("local-sending:{id}").into(), text:text.into(), mine:true, filtered:false,
            time:lang.text_cs("Sending…","Odesílá se…").into(),
        });
    }
    model(messages)
}

fn account_storage_note(ctrl: &Controller, auth: &AuthVm) -> String {
    let mut note = ctrl.lang().text(&auth.note);
    let store = ctrl.snapshot().child("credentialStore");
    let text = match store.and_then(|s| s.text("availability")) {
        Some("ready") if auth.stored != Some(true) => "Local encrypted storage is available.",
        Some("unavailable") if store.and_then(|s| s.text("healthCode")) == Some("provider-component-unavailable") =>
            "The local credential component is unavailable.",
        Some("unavailable") => "Local encrypted storage could not be verified.",
        _ => return note,
    };
    if !note.is_empty() { note.push('\n'); }
    note.push_str(&ctrl.lang().text(text));
    note
}

fn backend_bootstrap_status(ctrl:&Controller) -> String {
    let t=ctrl.lang();
    match ctrl.snapshot().text("backendBootstrap") {
        Some("installing") => t.text_cs("Installing Nexus Backend before sign-in…", "Před přihlášením se instaluje Nexus Backend…"),
        Some("no-release") => t.text_cs("No compatible Nexus Backend is published on the native channel yet.", "Na nativním kanálu zatím není vydaný kompatibilní Nexus Backend."),
        Some("failed") => t.text_cs("Nexus Backend could not be installed or verified. Check your connection and restart Nexus to retry.", "Nexus Backend se nepodařilo nainstalovat nebo ověřit. Zkontroluj připojení a restartuj Nexus."),
        _ => t.text_cs("Nexus Backend is unavailable. Microsoft sign-in cannot start.", "Nexus Backend není dostupný. Přihlášení k Microsoftu nelze spustit."),
    }
}

fn account_availability(ctrl: &Controller) -> String {
    let store = ctrl.snapshot().child("credentialStore");
    let note = match store.and_then(|value| value.text("reason")) {
        Some("AUTH_SYSTEM_BROWSER_UNSUPPORTED") if AuthVm::from_json(ctrl.snapshot()).stored != Some(true) =>
            "This build cannot add a Microsoft Store account through your browser yet.",
        Some("AUTH_SYSTEM_BROWSER_UNSUPPORTED") => return String::new(),
        Some("AUTH_BROWSER_NOT_SELECTED") if AuthVm::from_json(ctrl.snapshot()).stored == Some(true) => return String::new(),
        Some("AUTH_BROWSER_NOT_SELECTED") => "Sign in opens the system browser chooser.",
        Some("AUTH_BROWSER_UNAVAILABLE") => "The selected browser is unavailable. Choose another explicitly.",
        Some("AUTH_DISPLAY_UNAVAILABLE") => "Microsoft sign-in needs a graphical session.",
        Some("AUTH_BACKEND_UNAVAILABLE") => return backend_bootstrap_status(ctrl),
        Some(_) => "Microsoft sign-in is unavailable.",
        None => return String::new(),
    };
    ctrl.lang().text(note)
}

fn paint_offline_permissions(ctrl:&Controller,ui:&App,t:&crate::i18n::Lang) {
    let (status,error)=ctrl.offline_permissions_info();
    let enabled=status.and_then(|row|row["enabled"].as_bool());
    ui.set_settings_offline_visible(ctrl.offline_permissions_visible());
    ui.set_settings_offline_title(t.text_cs("Offline permissions", "Oprávnění pro hraní offline").into());
    ui.set_settings_offline_status(enabled.map(|enabled|t.t(if enabled{"offline.on"}else{"offline.off"})).unwrap_or_default().into());
    ui.set_settings_offline_tone(if enabled==Some(true) {"ready"}else{"off"}.into());
    ui.set_settings_offline_refresh(t.t("offline.refresh").into());
    ui.set_settings_offline_busy(ctrl.offline_permissions_busy());
    ui.set_settings_offline_refresh_enabled(ctrl.offline_permissions_can_check());
    let can_set=ctrl.implemented(crate::core_offline_status::SET);
    ui.set_settings_offline_toggle_visible(can_set && enabled.is_some());
    ui.set_settings_offline_toggle_enabled(ctrl.offline_permissions_can_change());
    ui.set_settings_offline_checked(enabled==Some(true));
    ui.set_settings_offline_toggle_label(t.t("offline.toggle").into());
    let detail=if let Some(error)=error {t.text(error)} else if ctrl.offline_permissions_busy() {
        t.t("offline.checking")
    } else if let Some(enabled)=enabled {
        if enabled { String::new() } else { t.t("offline.disabled_note") }
    } else {t.text("Check the current Xbox offline designation for this device.")};
    ui.set_settings_offline_detail(detail.into());
    let quota=status.map(|row|{
        let count=|key|row[key].as_u64().filter(|n|*n<=10_000);
        let days=count("periodDays").filter(|days|*days>0 && *days!=365).map(|days|days.to_string());
        let max=count("maxToggles").filter(|max|*max>0).map(|max|max.to_string());
        let next=row["nextChangeAt"].as_str().and_then(|date|chrono::DateTime::parse_from_rfc3339(date).ok())
            .map(|date|date.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string());
        match (count("remainingToggles"),days.as_deref(),max.as_deref(),next.as_deref()) {
            (Some(0),Some(days),_,Some(date))=>t.t_values("message.you_have_used_every_change_for_this_cd98b78",&[("days",days),("date",date)]),
            (Some(0),None,_,Some(date))=>t.t_values("message.you_have_used_every_change_for_this_d9c16e9",&[("date",date)]),
            (Some(0),Some(days),_,None)=>t.t_values("message.you_have_used_every_change_for_this_ad01041",&[("days",days)]),
            (Some(0),_,_,_)=>t.t("message.you_have_used_every_change_for_this_484928d"),
            (Some(remaining),Some(days),Some(max),_)=>t.t_values("message.changes_left_in_this_day_period_of_95e484e",&[("days",days),("remaining",&remaining.to_string()),("max",max)]),
            (Some(remaining),None,Some(max),_)=>t.t_values("message.changes_left_this_year_of_5c74aad",&[("remaining",&remaining.to_string()),("max",max)]),
            (Some(remaining),Some(days),None,_)=>t.t_values("message.changes_left_in_this_day_period_10bace0",&[("days",days),("remaining",&remaining.to_string())]),
            (Some(remaining),_,_,_)=>t.t_values("message.changes_left_this_year_ff06332",&[("remaining",&remaining.to_string())]),
            (None,Some(days),Some(max),_)=>t.t_values("offline.limit_days_other",&[("count",max),("days",days)]),
            (None,None,Some(max),_)=>t.t_values("offline.limit_year_other",&[("count",max)]),
            _=>t.t("offline.limit_unknown"),
        }
    }).unwrap_or_default();
    ui.set_settings_offline_quota(quota.into());
    let limit=if can_set {
        if status.is_some_and(|row|row["launchSupported"]==false) {t.t("offline.compatible_components_required")}
        else if enabled==Some(true) {t.t("offline.enabled_note")} else {String::new()}
    } else {t.text(match status.and_then(|row|row["launchSupported"].as_bool()) {
        Some(true)=>"Changing the designated device is not available here. On a designated device, play each game once online before playing offline.",
        Some(false)=>"Changing the designated device is not available here. Offline play requires a compatible managed runtime.",
        None=>"Changing the designated device is not available here.",
    })};
    ui.set_settings_offline_limit(limit.into());
}

/// First-run wizard labels (renderer/App.tsx `FirstRunWizard`). Every string is
/// an existing catalog key; the account line mirrors `backendSetupHint`.
fn paint_wizard(ctrl: &mut Controller, ui: &App) {
    let t = ctrl.lang().clone();
    let snapshot = ctrl.snapshot().clone();
    let settings = SettingsVm::from_json(&snapshot);
    ui.set_first_run(!settings.first_run_completed && ctrl.has_snapshot());
    ui.set_wizard_overline(t.t("ui.welcome_26ded03").into());
    ui.set_wizard_title(t.t("ui.set_up_nexus_e3954fb").into());
    ui.set_wizard_disclaimer_title(t.t("ui.independent_unofficial_project_4197cf7").into());
    ui.set_wizard_disclaimer_lead(t.t("ui.nexus_is_built_on_xodus_but_it_is_551be13").into());
    ui.set_wizard_disclaimer_strong(t.t("ui.not_an_official_xodus_project_d61df4f").into());
    ui.set_wizard_disclaimer_report(t.t("ui.please_report_nexus_issues_only_in_the_c9de146").into());
    ui.set_wizard_disclaimer_link(t.t("ui.nexus_repository_068a220").into());
    ui.set_wizard_choose_hint(t.t("ui.choose_where_games_install_everything_else_can_b_5cfa4a3").into());
    ui.set_wizard_folder_label(t.t("ui.games_folder_4253203").into());
    ui.set_wizard_folder_hint(if crate::platform::chooser::valid_path(&ctrl.settings.install_root) {
        t.t("ui.new_games_download_and_extract_into_this_folder_a8af21b")
    } else {t.text("Choose an absolute games folder or use Browse.")}.into());
    ui.set_wizard_browse_label(t.t("ui.browse_3227aa9").into());
    ui.set_wizard_account_title(t.t("ui.microsoft_account_6c2b1f2").into());
    let auth = AuthVm::from_json(&snapshot);
    ui.set_wizard_account_state(account_storage_note(ctrl, &auth).into());
    ui.set_wizard_start(t.t("ui.start_using_nexus_0eef2be").into());
    ui.set_wizard_saving(ctrl.wizard_saving);
    ui.set_wizard_folder_enabled(ctrl.wizard_can_edit());
    ui.set_wizard_start_enabled(ctrl.wizard_can_finish());
    ui.set_wizard_install_root(ctrl.settings.install_root.clone().into());
    ui.set_wizard_signin_hint(t.t("ui.signing_in_can_also_be_done_later_from_settings_7753fd0").into());
}

/// Game detail (`GameDetails.tsx`). Values come only from the applied
/// `game-details` / `game-activity` / `game-achievements` replies.
fn paint_detail(ctrl: &mut Controller, ui: &App) {
    let t = ctrl.lang().clone();
    let snapshot = ctrl.snapshot().clone();
    let detail = ctrl.detail.clone();
    ui.set_detail_open(detail.open);
    // Key the viewport to navigation, not to asynchronously refreshed metadata.
    ui.set_detail_view_key(if detail.open {
        serde_json::json!([detail.kind, detail.id, detail.product_id]).to_string().into()
    } else { Default::default() });
    ui.set_achievements_dialog_open(detail.open && detail.achievements_open);
    let cloud=if detail.open&&detail.kind=="game"{ctrl.detail_cloud.for_game(&snapshot,&detail.id)}else{None};
    use crate::detail_cloud::Status;
    let (label,heading,body)=cloud.as_ref().map(|view|{
        let label=if view.status==Status::Finishing{t.text_cs("Finishing cloud saves…","Dokončují se cloudové savy…")}
            else{t.text_cs("Cloud saves need attention","Cloudové savy vyžadují pozornost")};
        let heading=match view.status {
            Status::Finishing=>t.text_cs("Finishing cloud saves","Dokončují se cloudové savy"),
            Status::Conflict|Status::Resolver=>t.text_cs("Local and cloud saves differ","Místní a cloudový postup se liší"),
            Status::Unavailable=>t.text_cs("Cloud saves unavailable","Cloudové savy nejsou dostupné"),
            Status::Upload=>t.text_cs("Upload not confirmed","Nahrání nepotvrzeno"),
            Status::Other=>t.text_cs("Cloud saves need attention","Cloudové savy vyžadují pozornost"),
        };
        let body=if view.status==Status::Finishing {
            t.text_cs("Nexus is waiting for the game and cloud service to finish. The upload is not yet confirmed.","Nexus čeká na ukončení hry a cloudové služby. Nahrání ještě není potvrzené.")
        }else{t.text(&view.warning)};
        (label,heading,body)
    }).unwrap_or_default();
    ui.set_detail_cloud_label(label.into());
    ui.set_detail_cloud_heading(heading.into());
    ui.set_detail_cloud_detail(body.into());
    ui.set_detail_cloud_expanded(cloud.is_some()&&detail.cloud_expanded);
    ui.set_detail_cloud_finishing(cloud.as_ref().is_some_and(|v|v.status==Status::Finishing));
    ui.set_detail_cloud_review_label(if cloud.as_ref().is_some_and(|v|v.review)&&ctrl.implemented(crate::domain::wire::ACKNOWLEDGE_CLOUD_WARNING) {
        t.text_cs("Review warning","Zkontrolovat upozornění").into()
    }else{Default::default()});
    ui.set_detail_cloud_compare_label(if cloud.as_ref().is_some_and(|v|v.status==Status::Resolver) {
        t.text_cs("How to compare saves","Jak porovnat uložené pozice").into()
    }else{Default::default()});
    if !detail.open {
        ui.set_gallery_open(false);
        ui.set_detail_backdrop_loaded(false);
        ui.set_detail_backdrop(Default::default());
        return;
    }
    let game = snapshot::game(&snapshot, &detail.id);
    let metadata = detail.metadata.clone().unwrap_or(Json::Null);
    let product = if detail.kind != "catalog" { None } else if detail.back_to == "library" {
        ctrl.library_product(&detail.product_id).cloned()
    } else { ctrl.store_product(&detail.product_id) };

    let title = metadata.text("title").map(str::to_string)
        .or_else(|| game.as_ref().map(|game| game.title.clone()))
        .or_else(|| product.as_ref().and_then(|product| product.text("title")).map(str::to_string))
        .unwrap_or_default();
    let publisher = metadata.text("publisher").map(str::to_string)
        .or_else(|| game.as_ref().and_then(|game| game.publisher.clone()))
        .or_else(|| product.as_ref().and_then(|product| product.text("publisher")).map(str::to_string))
        .unwrap_or_default();
    let hero_url = metadata.text("heroUrl").map(str::to_string)
        .or_else(|| game.as_ref().and_then(|game| game.hero_url.clone()))
        .or_else(|| product.as_ref().and_then(|product| product.text("heroUrl").or_else(||product.text("posterUrl"))).map(str::to_string));
    let hero = hero_url.as_deref().filter(|url| !url.is_empty())
        .and_then(|url|ctrl.images().request_detail_hero(url, ui.get_detail_hero_aspect()));
    let backdrop = ctrl.peek_blur(hero_url.as_deref());
    ui.set_detail_back_label(match detail.back_to.as_str() {
        "store" => t.t("game.back_to_store"), "home" => t.t("game.back_to_home"),
        "downloads" => t.text("Back to Install Queue"), _ => t.t("ui.my_library_d931dba"),
    }.into());
    ui.set_detail_title(title.clone().into());
    ui.set_detail_publisher(publisher.clone().into());
    ui.set_detail_hero(hero.clone().unwrap_or_default());
    ui.set_detail_hero_loaded(hero.is_some());
    ui.set_detail_backdrop_loaded(backdrop.is_some());
    ui.set_detail_backdrop(backdrop.unwrap_or_default());
    ui.set_detail_about_title(t.t("ui.about_the_game_e2a1493").into());
    ui.set_detail_read_more(t.t("ui.read_more_83b7941").into());
    ui.set_detail_show_less(t.t("ui.show_less_94ea9b1").into());
    ui.set_detail_gallery_title(t.t("ui.screenshots_067348c").into());
    ui.set_detail_info_title(t.t("ui.game_information_978fa44").into());
    ui.set_detail_refresh(t.t("ui.refresh_0e91610").into());
    ui.set_detail_manage_label(t.t("ui.manage_5a23444").into());
    ui.set_detail_store_label(t.t("ui.store_page_9c667df").into());
    ui.set_detail_about_expanded(detail.about_expanded);
    ui.set_detail_description(metadata.text("description").unwrap_or("").to_string().into());
    let vc = ctrl.detail_vc_hint();
    ui.set_detail_compatibility_note(Default::default());
    let launch_note = if game.as_ref().is_some_and(|game| game.ready()) {
        let backend = BackendVm(snapshot.child("backend").unwrap_or(&Json::Null));
        if !ctrl.companion_note.is_empty() {
            t.text(&ctrl.companion_note)
        } else if !ctrl.implemented("launch-game") {
            t.text("Game launch is not available yet.")
        } else if snapshot.flag("portablePlay") != Some(true) && (!backend.available() || !backend.caps().run()) {
            t.text("The selected backend cannot launch games.")
        } else if !ctrl.implemented("game-runtime-readiness") {
            t.text("The selected runtime could not be verified.")
        } else if ctrl.detail_runtime_checking() {
            // Pending work is shown by the busy Play control, not a red error.
            String::new()
        } else if detail.runtime_ready.is_none() {
            // No completed result can mean a busy channel or a superseded
            // read. Only a real refusal may describe a runtime problem.
            detail.runtime_problem.as_deref().map(|reason|t.text(reason)).unwrap_or_default()
        } else if detail.runtime_ready == Some(false) {
            detail.runtime_problem.as_deref().or_else(|| detail.launch_options.as_ref().and_then(|value| value.text("runtimeReason")))
                .map(|reason| t.text(reason)).unwrap_or_else(|| t.text("The selected runtime is not ready."))
        } else if vc.and_then(|hint| hint.flag("vcBlocksPlay")) == Some(true) {
            t.text("Install the required Microsoft VC++ runtime before playing.")
        } else {
            String::new()
        }
    } else { String::new() };
    let problem = detail.error.as_deref().map(|message|t.text(message)).unwrap_or(launch_note);
    ui.set_detail_problem(problem.into());
    let update = game.as_ref().and_then(|game| snapshot.child("gameUpdates").and_then(|updates| updates.child(&game.id)));
    let (update_text, update_tone) = match update {
        Some(status) if status.flag("checking") == Some(true) => (t.t("ui.checking_ec963ff"), "neutral"),
        Some(status) if status.text("error").is_some() => (t.text(&status.string("error")), "error"),
        Some(status) if status.flag("available") == Some(true) => {
            let installed = game.as_ref().and_then(|game| game.installed_version.clone()).unwrap_or_else(|| t.t("game.installed_version"));
            (format!("{} {installed} → {}", t.t("ui.update_available_0ed88ac"), status.string("latestVersion")), "ready")
        }
        Some(status) if status.flag("available") == Some(false) => {
            (format!("{} {}", t.t("ui.up_to_date_0aa8a28"), status.string("latestVersion")), "neutral")
        }
        _ => (String::new(), "neutral"),
    };
    ui.set_detail_update_status(update_text.into());
    ui.set_detail_update_tone(update_tone.into());
    ui.set_detail_metadata_loading(detail.metadata_loading);

    // Readiness + Play availability: only a fully installed game may launch.
    let (readiness, tone) = match &game {
        Some(game) => {
            let label = match game.install_state.as_str() {
                "ready" => t.t("ui.installed_f8b32f4"),
                "staged" => t.text_cs("Installed, launch unavailable", "Nainstalováno, spuštění není dostupné"),
                "incomplete" => t.t("ui.incomplete_75f33cd"),
                "imported" => t.t("ui.imported_321f179"),
                _ => t.t("ui.not_installed_d177cdc"),
            };
            (label, if game.ready() { "ok" } else { "neutral" })
        }
        None => (t.t("ui.not_installed_d177cdc"), "neutral"),
    };
    ui.set_detail_readiness(readiness.into());
    ui.set_detail_readiness_tone(tone.into());
    let operation = snapshot.child("gameOperation").filter(|operation| operation.text("gameId") == Some(detail.id.as_str()));
    let (diagnostic_id, diagnostics) = ctrl.detail_launch_diagnostics().unwrap_or_default();
    ui.set_detail_launch_log_key(diagnostic_id.into());
    ui.set_detail_launch_log(diagnostics.into());
    ui.set_detail_launch_log_copy_label(t.text("Copy log").into());
    ui.set_detail_launch_log_title(t.text("Launch diagnostics").into());
    ui.set_detail_retained_log_read_label(t.text("Read retained log").into());ui.set_detail_retained_log_copy_label(t.text("Copy full redacted log").into());ui.set_detail_retained_log_folder_label(t.text("Show log folder").into());
    let launch_busy = ctrl.game_busy(&detail.id);
    let can_stop = ctrl.can_stop_game(&detail.id);
    let installed = game.is_some();
    let queued = ctrl.detail_install_queued();
    ui.set_detail_play_visible(installed || ctrl.detail_install_access());
    ui.set_detail_play_mode(if launch_busy { "stop" } else if installed { "play" } else { "install" }.into());
    ui.set_detail_play_label(if operation.is_some_and(|op|op.text("status")==Some("finalizing")){t.text("Finishing saves...")}else if launch_busy { t.t("ui.stop_cae7d57") } else if installed { t.t("ui.play_436e610") }
        else if queued { t.t("ui.in_install_queue_7c818f2") } else if ctrl.detail_checks_package() { t.text("Check packages") }
        else if ctrl.detail_bundle_install() { t.text_cs("Verify and install","Ověřit a instalovat") }
        else if ctrl.detail_subscription_base().is_some() { t.text_cs("Install base game","Instalovat základní hru") }
        else { t.t("ui.install_569ca49") }.into());
    let staged = game.as_ref().is_some_and(|game| game.install_state == "staged");
    ui.set_detail_play_enabled(!staged && (can_stop || ctrl.can_launch_detail() || ctrl.can_install_detail()));
    ui.set_detail_play_busy(launch_busy && !can_stop);
    let update = if installed && !launch_busy {ctrl.game_update_button(&detail.id)} else {None};
    ui.set_detail_update_enabled(update.as_ref().is_some_and(|item|item.enabled));
    ui.set_detail_update_label(update.map(|item|if item.action=="apply-game-update"&&item.label==t.t("ui.update_game_60a47ea"){t.text_cs("Update","Aktualizovat")}else{item.label}).unwrap_or_default().into());
    ui.set_detail_manage_visible(ctrl.detail_has_manage_menu());
    ui.set_detail_activity_available(ctrl.implemented("game-activity"));
    let (operation_title, operation_phase, operation_tone) = operation
        .map(|op| detail_operation(&t, op))
        .unwrap_or_else(|| (String::new(), String::new(), "neutral"));
    ui.set_detail_operation_title(operation_title.into());
    ui.set_detail_operation_phase(operation_phase.into());
    ui.set_detail_operation_tone(operation_tone.into());
    ui.set_detail_store_enabled(ctrl.detail_has_store_page() && !ctrl.detail_store_page_in_menu());

    // Activity: minutes played and the source's note per status.
    let activity = detail.activity.clone().unwrap_or(Json::Null);
    let minutes = activity.number("minutesPlayed");
    let value = match minutes {
        None if detail.activity_loading && detail.activity.is_none() => t.t("ui.loading_ba3bbbe"),
        Some(minutes) if minutes < 1.0 => t.t("time.under_minute"),
        Some(minutes) => {
            let hours = (minutes / 60.0).floor() as i64;
            let rest = (minutes % 60.0).floor() as i64;
            if hours > 0 && rest > 0 {
                t.t_values("time.hours_minutes", &[("hours", &hours.to_string()), ("minutes", &rest.to_string())])
            } else if hours > 0 {
                t.t_values("time.hours", &[("count", &hours.to_string())])
            } else {
                t.t_values("time.minutes", &[("count", &rest.to_string())])
            }
        }
        None => t.t("ui.unavailable_ca18449"),
    };
    let xbox_date=activity.text("lastPlayed");
    let local_date=game.as_ref().and_then(|game|game.last_played.as_deref()).filter(|date|chrono::DateTime::parse_from_rfc3339(date).is_ok());
    let local_is_newer=local_date.is_some_and(|date| {
        xbox_date.and_then(|date|chrono::DateTime::parse_from_rfc3339(date).ok())
            .is_none_or(|xbox|chrono::DateTime::parse_from_rfc3339(date).is_ok_and(|local|local>xbox))
    });
    let last_played=(if local_is_newer {local_date}else{xbox_date})
        .and_then(|date|crate::domain::json::format_detail_datetime(date,t.code())).unwrap_or_else(||
            t.t(if detail.activity_loading && detail.activity.is_none() {"ui.loading_ba3bbbe"}else{"ui.unavailable_ca18449"}));
    let note = match activity.text("status") {
        _ if activity.bool_or("cached",false) => t.text_cs("Last verified Xbox activity","Naposledy ověřená aktivita na Xboxu"),
        _ if detail.activity_loading && detail.activity.is_none() => String::new(),
        Some("signed-out") => t.t("ui.sign_in_to_view_xbox_activity_8f133b5"),
        Some("unsupported") => t.text("Xbox activity is unavailable for this Store product."),
        Some("error") => t.t("ui.xbox_activity_could_not_be_loaded_try_refreshing_4198490"),
        Some("available" | "unavailable") if activity.bool_or("partial", false) => t.t("ui.some_xbox_activity_could_not_be_retrieved_2983ce6"),
        Some("unavailable") => t.t("ui.xbox_has_no_activity_available_for_this_game_1316723"),
        _ => String::new(),
    };
    ui.set_detail_activity_label(t.text_cs("Time played", "Odehraný čas").into());
    ui.set_detail_activity_value(value.into());
    ui.set_detail_last_played_label(if local_is_newer {t.text_cs("Last played on this device","Naposledy hráno na tomto zařízení")}else{t.t("ui.last_played_63abe4e")}.into());
    ui.set_detail_last_played_value(last_played.into());
    ui.set_detail_activity_note(note.into());
    ui.set_detail_activity_loading(detail.activity_loading);

    // Facts (publisher, release date, categories, metadata source).
    let mut facts = Vec::new();
    let mut fact = |label: String, value: String| {
        if !value.is_empty() {
            facts.push(crate::generated::FactRow { label: label.into(), value: value.into() });
        }
    };
    let unavailable = t.t("ui.unavailable_ca18449");
    fact(t.t("ui.publisher_2137854"), if publisher.is_empty() { unavailable.clone() } else { publisher.clone() });
    let release=metadata.text("releaseDate").filter(|date|!date.is_empty()).map(|date|chrono::DateTime::parse_from_rfc3339(date).map(|d|d.format("%b %-d, %Y").to_string()).unwrap_or_else(|_|date.to_owned())).unwrap_or_else(||unavailable.clone());
    fact(t.t("ui.release_date_bd84924"),release);
    let categories: Vec<&str> = metadata.items("categories").iter().filter_map(Json::as_str).collect();
    fact(t.t("ui.categories_b8b1d89"), if categories.is_empty() { unavailable } else { categories.join(" · ") });
    if detail.metadata.is_some() { fact(t.t("ui.metadata_source_7be21e8"), "Microsoft Store".into()); }
    if let Some(hint) = vc {
        let value = match hint.text("vcStatus") {
            Some("ready") => format!("{} {}", t.text("Ready"), hint.text("vcVersion").unwrap_or("")).trim_end().to_owned(),
            Some("needs-runtime") if hint.flag("vcAutoInstall") == Some(true) => t.text_cs("Installed as needed on Play", "Doplní se automaticky při spuštění"),
            Some("needs-runtime") if hint.flag("vcBlocksPlay") == Some(true) => t.text("Required before Play"),
            Some("needs-runtime") => t.text("Optional update available"),
            Some("not-required") => t.text("Not required"),
            _ => String::new(),
        };
        fact("Microsoft VC++".into(), value);
        let elytra = match hint.text("elytraStatus") {
            Some("installed") => t.text_cs("Installed in the Proton prefix", "Nainstalováno v prefixu Proton"),
            Some("install-on-play") => t.text_cs("Installed as needed on Play", "Doplní se automaticky při spuštění"),
            Some("runtime-required") => t.text_cs("Requires a managed Proton runtime", "Vyžaduje spravovaný runtime Proton"),
            Some("unavailable") => t.text_cs("Installation could not be verified", "Instalaci se nepodařilo ověřit"),
            _ => String::new(),
        };
        fact("Elytra".into(), elytra);
    }
    ui.set_detail_facts(model(facts));

    // Like Electron's Installation details, only displayed for a saved game.
    let technical = game.as_ref().map(|game| {
        let missing = t.t("ui.not_found_e3ebaa1");
        [
            ("ui.store_id_4a3eac6", game.store_id.as_deref()),
            ("ui.executable_72cd8a6", game.executable.as_deref()),
            ("ui.location_15b6197", Some(game.path.as_str())),
        ].into_iter().map(|(label, value)| crate::generated::FactRow {
            label: t.t(label).into(), value: value.filter(|value| !value.is_empty()).unwrap_or(&missing).into(),
        }).collect()
    }).unwrap_or_default();
    ui.set_detail_installation_title(t.t("ui.installation_details_7ee3b59").into());
    ui.set_detail_installation_key(game.as_ref().map(|game| game.id.as_str()).unwrap_or_default().into());
    ui.set_detail_installation_facts(model(technical));

    // Gallery from the applied metadata screenshots.
    let images = ctrl.detail_gallery();
    let mut thumbs = Vec::new();
    for (index, url) in images.iter().take(4).enumerate() {
        let image = ctrl.images().request_gallery(url, false);
        thumbs.push(crate::generated::GalleryThumb { index: index as i32, art: image.clone().unwrap_or_default(), loaded: image.is_some(), focus_id: 7300 + index as i32 });
    }
    ui.set_detail_gallery_count(images.len() as i32);
    ui.set_detail_gallery(sync_model(ui.get_detail_gallery(), thumbs));
    match ctrl.gallery {
        Some(index) if index < images.len() => {
            let image = ctrl.images().request_gallery(&images[index], true)
                .or_else(|| ctrl.images().request_gallery(&images[index], false));
            ui.set_gallery_open(true);
            ui.set_gallery_title(title.clone().into());
            ui.set_gallery_index(index as i32);
            ui.set_gallery_count(images.len() as i32);
            ui.set_gallery_current(image.clone().unwrap_or_default());
            ui.set_gallery_current_loaded(image.is_some());
            ui.set_gallery_source_label(t.t("ui.microsoft_store_d4479a8").into());
            ui.set_gallery_close_label(t.t("ui.close_7d9eb7a").into());
            ui.set_gallery_previous_label(t.t("ui.previous_a57b08a").into());
            ui.set_gallery_next_label(t.t("ui.next_1ff57a2").into());
        }
        _ => {
            ui.set_gallery_open(false);
            if ctrl.gallery.is_some() {
                ctrl.gallery = None;
            }
        }
    }
    ui.set_detail_index(ctrl.gallery.unwrap_or(0) as i32);

    // Unsupported is not the same as a successful Xbox response with no items.
    let achievements = detail.achievements.as_ref().unwrap_or(&Json::Null);
    ui.set_detail_achievements_title(t.t("ui.achievements_74cf2bc").into());
    let supported = ctrl.implemented("game-achievements");
    let status = achievements.text("status");
    let partial = achievements.bool_or("partial", false);
    let mut items = if supported && status == Some("available") { achievements.items("items").iter().collect::<Vec<_>>() } else { Vec::new() };
    items.sort_by(|a, b| {
        (b.text("state") == Some("unlocked")).cmp(&(a.text("state") == Some("unlocked")))
            .then_with(|| b.text("unlockedAt").cmp(&a.text("unlockedAt")))
            .then_with(|| a.text("name").cmp(&b.text("name")))
    });
    let unlocked = items.iter().filter(|item| item.text("state") == Some("unlocked")).count();
    let mut summary = String::new();
    if !items.is_empty() {
        summary = t.t_values(if partial { "ui.unlocked_in_loaded_7f6b13b" } else { "ui.unlocked_39d0a88" },
            &[("earned", &unlocked.to_string()), ("total", &items.len().to_string())]);
        if items.iter().all(|item| item.number("gamerscore").is_some()) {
            let total: f64 = items.iter().filter_map(|item| item.number("gamerscore")).sum();
            let earned: f64 = items.iter().filter(|item| item.text("state") == Some("unlocked")).filter_map(|item| item.number("gamerscore")).sum();
            summary.push_str(&format!(" · {earned:.0} / {total:.0} G"));
        }
    }
    ui.set_detail_achievements_summary(summary.into());
    let auth = AuthVm::from_json(&snapshot);
    let note = if !supported {
        t.text("Xbox achievements are unavailable in this build.")
    } else if detail.achievements_loading && status.is_none() {
        t.t("ui.loading_xbox_achievements_cb468cf")
    } else if !items.is_empty() {
        if partial { t.t("ui.incomplete_list_counts_and_gamerscore_describe_l_87878b8") } else { String::new() }
    } else {
        match status {
            Some("signed-out") => t.t("ui.sign_in_to_view_your_xbox_achievements_970a464"),
            Some("unsupported") => t.text("Xbox achievements are unavailable for this Store product."),
            Some("error") => t.t("ui.xbox_achievements_could_not_be_loaded_try_refres_4abc110"),
            Some("available" | "unavailable") if partial => t.t("ui.the_achievement_list_is_incomplete_try_refreshin_876bc80"),
            Some("available" | "unavailable") => t.t("ui.no_xbox_achievements_are_available_for_this_game_9615682"),
            None if auth.stored == Some(false) => t.t("ui.sign_in_to_view_your_xbox_achievements_970a464"),
            _ => t.t("ui.unavailable_ca18449"),
        }
    };
    ui.set_detail_achievements_empty(note.into());
    ui.set_detail_achievements_refresh_visible(supported);
    ui.set_detail_achievements_loading(detail.achievements_loading);
    ui.set_detail_achievements_view_all(if items.is_empty() { String::new() }
        else { t.text_cs("View all", "Zobrazit vše") }.into());
    let mut row = |item: &Json, index: usize, hidden: bool, load_art: bool| {
        let icon = if hidden || !load_art { None } else { ctrl.peek_art(item.text("iconUrl")) };
        crate::generated::AchievementRow {
            key: item.text("id").unwrap_or("").into(),
            name: if hidden { t.t("ui.secret_achievement_92cc1bc") } else { item.string("name") }.into(),
            description: if hidden { t.t("ui.reveal_the_details_only_if_you_want_to_see_spoil_bed0858") } else { item.string("description") }.into(),
            points: item.number("gamerscore").map(|score| format!("{} G", score as i64)).unwrap_or_default().into(),
            state: match item.text("state") {
                Some("unlocked") => item.text("unlockedAt").and_then(|at|crate::domain::json::format_detail_datetime(at,t.code()))
                    .map(|at| format!("{} · {at}", t.t("ui.unlocked_531c7b2"))).unwrap_or_else(|| t.t("ui.unlocked_531c7b2")),
                Some("in-progress") => t.t("ui.in_progress_c1f88e9"),
                Some("locked") if item.bool_or("revoked", false) => t.t("ui.revoked_f6f738d"),
                _ => t.t("ui.locked_a424e33"),
            }.into(),
            icon: icon.clone().unwrap_or_default(), icon_loaded: icon.is_some(),
            progress: item.number("progress").unwrap_or(0.0).clamp(0.0, 100.0) as f32,
            show_progress: !hidden && item.text("state") == Some("in-progress") && item.number("progress").is_some(),
            secret: hidden,
            focus_id: 7700 + index as i32,
        }
    };
    let secret = |item: &Json| item.bool_or("secret", false) && item.text("state") != Some("unlocked");
    ui.set_detail_achievements(model(items.iter().filter(|item| !item.bool_or("secret", false))
        .take(3).enumerate().map(|(index, item)| row(item, index, false, true)).collect()));
    if detail.achievements_open {
        let rows = items.iter().filter(|item| match detail.achievements_filter.as_str() {
            "unlocked" => item.text("state") == Some("unlocked"),
            "locked" => item.text("state") != Some("unlocked"),
            _ => true,
        }).enumerate().map(|(index, item)| {
            let revealed = detail.achievements_revealed.iter().any(|id| Some(id.as_str()) == item.text("id"));
            row(item, index, secret(item) && !revealed, index < 24 || revealed)
        }).collect::<Vec<_>>();
        ui.set_achievements_dialog_filter(detail.achievements_filter.into());
        ui.set_achievements_dialog_all(t.t("ui.all_achievements_e2adb0c").into());
        ui.set_achievements_dialog_unlocked(t.t("ui.unlocked_531c7b2").into());
        ui.set_achievements_dialog_locked(t.t("ui.locked_a424e33").into());
        ui.set_achievements_dialog_close(t.t("ui.close_7d9eb7a").into());
        ui.set_achievements_dialog_reveal(t.t("ui.reveal_details_e929755").into());
        ui.set_achievements_dialog_note(if partial { t.t("ui.only_part_of_the_achievement_list_is_available_c_676ba89") } else { String::new() }.into());
        ui.set_achievements_dialog_empty(t.t("ui.no_achievements_match_this_filter_311c982").into());
        ui.set_achievements_dialog_items(sync_control_rows(ui.get_achievements_dialog_items(),rows,|a,b|
            a.key == b.key && a.secret == b.secret));
    } else {
        ui.set_achievements_dialog_items(model(Vec::new()));
    }

    // Manage menu items follow the source enablement rules.
    ui.set_detail_manage_open(ctrl.manage_menu_open);
    if ctrl.manage_menu_open && ctrl.menu.is_none(){
        let manage_items = ctrl.manage_menu_items();
        let (x,y)=ctrl.manage_menu_anchor;
        ui.set_menu_x(x.clamp(8.0,(ui.get_rendered_width()-223.0).max(8.0)));
        ui.set_menu_y(y.clamp(8.0,(ui.get_rendered_height()-manage_items.len()as f32*38.0-18.0).max(8.0)));
        ui.set_menu_items(sync_control_rows(ui.get_menu_items(),manage_items,|a,b| a.key == b.key));
    }
}

fn detail_operation(t: &crate::i18n::Lang, op: &Json) -> (String, String, &'static str) {
    let prerequisite = matches!(op.text("kind"), Some("vc-runtime" | "prerequisite"));
    let status = op.text("status");
    let mut phase = op.text("phase").map(|phase| t.text(phase)).unwrap_or_default();
    let title = match status {
        Some("failed") if prerequisite => t.t("ui.prerequisite_failed_6280cb4"),
        Some("failed") => t.t("ui.launch_failed_1755d50"),
        Some("complete") if prerequisite => t.t("ui.prerequisite_ready_69e19bb"),
        Some("complete") => t.t("ui.game_exited_f7bab8a"),
        Some("preparing" | "running" | "stopping" | "finalizing") if prerequisite => t.t("ui.installing_prerequisite_5a71466"),
        Some("preparing") => t.t("ui.launching_game_1f36888"),
        Some("running") => { phase.clear(); t.text("Game running") }
        Some("stopping") => t.text("Stopping game…"),
        Some("finalizing") => t.text("Finishing saves..."),
        _ => return (String::new(), String::new(), "neutral"),
    };
    (title, phase, if status == Some("failed") { "error" } else { "neutral" })
}

#[test]
fn detail_operation_renders_distinct_launch_and_play_states() {
    let t = crate::i18n::Lang::new("en");
    for (status, label) in [("preparing", "Launching game"), ("running", "Game running"), ("stopping", "Stopping game…"), ("finalizing", "Finishing saves..."), ("failed", "Launch failed")] {
        let op = Json::from_value(&serde_json::json!({"kind":"launch","status":status,"phase":"Game session is active."}));
        let (title, phase, tone) = detail_operation(&t, &op);
        assert_eq!(title, label);
        assert_eq!(phase.is_empty(), status == "running");
        assert_eq!(tone == "error", status == "failed");
    }
}

fn localized_eta(t: &crate::i18n::Lang, value: &str) -> String {
    let mut parts=value.strip_prefix('~').unwrap_or_default().split_whitespace();
    let Some(first)=parts.next() else {return value.into();};
    let count=first.trim_end_matches(|c:char|c.is_ascii_alphabetic());
    let second=parts.next().unwrap_or_default().trim_end_matches(|c:char|c.is_ascii_alphabetic());
    match first.strip_prefix(count) {
        Some("s")=>t.t_values("time.seconds_left",&[("count",count)]),
        Some("m")=>t.t_values("time.minutes_left",&[("count",count)]),
        Some("h")=>t.t_values("time.hours_left",&[("first",count),("second",second)]),
        Some("d")=>t.t_values("time.days_left",&[("first",count),("second",second)]),
        _=>value.into(),
    }
}

// Downloads / Install Queue (ui-inventory S-07 and Appendix B).
fn paint_queue(ctrl: &mut Controller, ui: &App) {
    let t = ctrl.lang().clone();
    let snapshot = ctrl.snapshot().clone();
    let tasks = snapshot::ordered_downloads(&snapshot);
    ui.set_queue_page_title(t.t("ui.install_queue_128d2c9").into());
    ui.set_queue_clear_finished(t.t("ui.clear_finished_2a16b4f").into());
    let finished = tasks.iter().any(|task| task.terminal());
    ui.set_queue_updates(ctrl.queue_updates);
    ui.set_queue_downloads_label(t.text_cs("Downloads","Stahování").into());
    ui.set_queue_updates_label(t.text_cs("Updates","Aktualizace").into());
    let cleanup_busy = ctrl.queue_cleanup_pending() || !ctrl.companion_note.is_empty()
        || snapshot.flag(crate::core_game_content::INSTALL_ACTIVE) == Some(true)
        || tasks.iter().any(|task| task.cancelling);
    ui.set_queue_show_clear(ctrl.implemented("clear-finished-downloads"));
    ui.set_queue_clear_enabled(finished && !cleanup_busy && tasks.iter().all(|task| {
        task.active() || (task.terminal() && !task.control_pending)
    }));
    ui.set_queue_empty_title(if ctrl.queue_updates{t.text_cs("No game updates","Žádné aktualizace her")}else{t.t("ui.nothing_in_the_queue_ef2b1ef")}.into());
    ui.set_queue_empty_detail(if ctrl.queue_updates{t.text_cs("Available updates appear here.","Dostupné aktualizace se zobrazí tady.")}else{t.t("ui.installations_started_from_store_will_appear_her_a8638da")}.into());
    ui.set_queue_progress_note(if !ctrl.implemented("start-install") {
        t.text("Starting new downloads is not available in this build.")
    } else if ctrl.game_delays_installs() && tasks.iter().any(|task|task.status=="queued") {
        t.text_cs("Downloads that overlap the running game wait until it closes.","Přenosy, které by zasáhly do spuštěné hry, počkají na její ukončení.")
    } else if snapshot.flag("downloadProgressSupported") == Some(false) {
        t.t("ui.update_the_nexus_backend_in_settings_for_numeric_0385fd0")
    } else { String::new() }.into());
    let mut rows = Vec::new();
    let games = snapshot::games(&snapshot);
    let updates = if ctrl.queue_updates {
        games.iter().filter_map(|game| {
            let version=snapshot.child("gameUpdates")?.child(&game.id)?;
            if version.flag("available")!=Some(true)||version.text("error").is_some_and(|e|!e.is_empty())||version.flag("error")==Some(true){return None;}
            if tasks.iter().any(|task|task.kind.as_deref()==Some("update")&&task.game_id.as_deref()==Some(&game.id)&&task.active()){return None;}
            let last=version.text("latestVersion").filter(|text|!text.is_empty())?;
            let version=game.installed_version.as_deref().map_or_else(||last.to_owned(),|old|format!("{old} → {last}"));
            Some((game,version))
        }).take(256).enumerate().map(|(i,(game,version))|{
            let action=ctrl.game_update_button(&game.id);
            let url=game.art(false).or_else(||game.store_id.as_deref().and_then(|id|ctrl.cached_product_art(id,false))).map(str::to_owned);
            let cover=ctrl.peek_art(url.as_deref());
            crate::generated::GameUpdateRow {
            id:game.id.clone().into(), title:game.title.clone().into(),version:version.into(),
            label:action.as_ref().filter(|item|item.action=="preview-update").map(|item|item.label.clone()).unwrap_or_else(||t.text_cs("Update","Aktualizovat")).into(),
            enabled:action.is_some_and(|item|item.enabled), focus_id:22000+i as i32,
            cover_loaded:cover.is_some(), cover:cover.unwrap_or_default(),
        }}).collect::<Vec<_>>()
    }else{Vec::new()};
    ui.set_queue_update_rows(sync_control_rows(ui.get_queue_update_rows(),updates,|a,b|
        a.id==b.id && a.focus_id==b.focus_id));
    for (index, task) in tasks.iter().enumerate() {
        if (task.kind.as_deref()==Some("update")) != ctrl.queue_updates {continue;}
        let running = task.running();
        let recovering = task.recovered && ctrl.checkpoint_resume_pending(&task.id);
        let paused = task.status == "paused";
        let queued = task.status == "queued";
        let failed = task.status == "failed";
        let active = task.active();
        let cover = queue_cover(ctrl, task, &games);
        let complete = task.status == "complete";
        let progress = if complete { Some(100.0) } else { task.progress };
        let detail = if task.destination.is_empty() {task.product_id.clone()}else{format!("{} · {}", task.product_id, task.destination)};
        let mut phase = if let Some(error)=&task.error {t.text(error)} else if paused && !task.recovered {
            t.text_cs("Paused","Pozastaveno")
        } else { match task.phase.as_str() {
            "addon-waiting"=>t.text_cs("Waiting to install","Čeká na instalaci"),
            "addon-preparing"=>t.text_cs("Preparing add-on installation","Připravuji instalaci doplňku"),
            "addon-not-started"=>t.text_cs("Add-on not started. Select Resume to install it.","Instalace doplňku nezačala. Spustíte ji tlačítkem Pokračovat."),
            "initializing"=>t.text_cs("Preparing download","Připravuji stahování"),
            "metadata"=>t.text_cs("Reading package metadata","Načítám metadata balíčku"),
            "downloading" if task.msixvc2 => t.text_cs("Downloading game files", "Stahuji soubory hry"),
            "downloading" if task.reused_bytes.is_some()=>t.text_cs("Updating files from local data and downloads","Aktualizuji soubory z místních dat a stahování"),
            "downloading" if task.kind.as_deref()==Some("content")=>t.text_cs("Downloading and extracting add-on files","Stahuji a rozbaluji doplněk"),
            "downloading"=>t.text_cs("Downloading and extracting game files","Stahuji a rozbaluji soubory hry"),
            "finalizing"|"complete" if !complete=>t.text_cs("Finalizing installation","Dokončuji instalaci"),
            _=>t.text(&task.phase),
        }};
        if recovering { phase = t.text("Checking saved download…"); }
        if complete {
            phase = if task.msixvc2 {
                t.text_cs("Installed, launch unavailable", "Nainstalováno, spuštění není dostupné")
            } else {
                t.t("message.installation_complete_2cee7aa")
            };
        }
        else if phase.is_empty() { phase = title_case(&task.status); }
        if let Some(total) = task.total_bytes.or_else(|| complete.then_some(task.downloaded_bytes).flatten()).filter(|total| *total > 0.0) {
            phase.push_str(&format!(" · {} / {}", snapshot::size_text(task.downloaded_bytes.unwrap_or(0.0)), snapshot::size_text(total)));
        }
        let breakdown=match (task.reused_bytes,task.network_bytes) {
            (Some(reused),Some(network))=>Some(t.t_values("downloads.reused_and_network",&[("reused",&snapshot::size_text(reused)),("network",&snapshot::size_text(network))])),
            (Some(reused),None)=>Some(format!("{} {}",snapshot::size_text(reused),t.text_cs("reused locally","z místních dat"))),
            (None,Some(network))=>Some(format!("{} {}",snapshot::size_text(network),t.text_cs("downloaded","staženo"))),
            (None,None)=>None,
        };
        if let Some(breakdown)=breakdown{phase.push_str(&format!(" · {breakdown}"));}
        // Retain terminal byte counts, but not the last live speed or ETA.
        if running && !task.cancelling && !task.control_pending {
            let measured=task.bytes_per_second;
            let display=measured.map(|n|if n<1024.0 {format!("{n:.0} B/s")} else if n<1024.0*1024.0 {format!("{:.2} KiB/s",n/1024.0)}else{format!("{:.2} MiB/s",n/1048576.0)}).or_else(||task.transfer_rate.clone());
            if let Some(rate)=display {
                phase.push_str(&format!(" · {rate}"));
                let eta=if let Some(bytes)=measured {snapshot::estimate_time_remaining_bytes(bytes,task.downloaded_bytes,task.total_bytes)}
                    else{snapshot::estimate_time_remaining(Some(&rate),task.downloaded_bytes,task.total_bytes)};
                if let Some(eta)=eta{phase.push_str(&format!(" · {}",localized_eta(&t,&eta)));}
            }
        }
        let expanded = ctrl.expanded_download.as_deref() == Some(task.id.as_str());
        let mut log = Vec::new();
        if expanded {
            if task.terminal() {
                if let Some(signal) = &task.exit_signal {
                    log.push(format!("{}: {signal}", t.text("Process signal")));
                } else if let Some(code) = task.exit_code {
                    log.push(if code < 0 { t.text("No process exit status was recorded.") }
                        else { format!("{}: {code}", t.text("Process exit code")) });
                }
            }
            log.extend(task.log.iter().cloned());
            if log.is_empty() { log.push(t.t("ui.xodus_has_not_emitted_text_output_yet_31c3664")); }
        }
        let row = crate::generated::DownloadRow {
            id: task.id.clone().into(),
            heading: (if task.kind.as_deref() == Some("update") { t.t_values("ui.update_dfb8b4a", &[("game", &task.title)]) } else { task.title.clone() }).into(),
            detail: detail.into(),
            percent: (if task.recovered { t.text("Interrupted") } else {
                match progress {
                    Some(value) => format!("{}%", if complete {100}else{value.round().clamp(0.,99.) as i64}),
                    None if running => t.t("ui.active_9234069"),
                    None => title_case(&task.status),
                }
            }).into(),
            progress: progress.unwrap_or(0.0) as f32,
            indeterminate: progress.is_none() && running,
            state: (if task.recovered { "recovered" } else { task.status.as_str() }).into(),
            status: phase.clone().into(),
            cover: cover.clone().unwrap_or_default(),
            cover_loaded: cover.is_some(),
            log: log.join("\n").into(),
            log_label: if expanded { t.text("Hide log") } else { t.t("ui.show_log_34b6683") }.into(),
            expanded,
            error: if failed { phase.into() } else { Default::default() },
            show_pause: active && !queued && (!task.recovered || task.can_resume_recovered || recovering)
                && ctrl.implemented(if paused { "resume-download" } else { "pause-download" }),
            pause_enabled: task.control_method().is_some() && !ctrl.queue_control_pending(task.recovered),
            pause_busy: task.control_pending || recovering,
            paused,
            pause_label: t.t(if paused { "ui.resume_download_808463a" } else if task.can_pause { "ui.pause_download_13bbded" }
                else { "ui.pause_is_available_while_downloading_game_files_04c9c46" }).into(),
            show_cancel: (task.can_cancel || ctrl.can_review_download_delete(&task)) && ctrl.implemented("cancel-download"),
            cancel_busy: task.cancelling || recovering,
            show_retry: match task.kind.as_deref() {
                Some("update") => ctrl.implemented("check-game-updates") && ctrl.queue_update_game(&task.id).is_some(),
                Some("content") => ctrl.implemented("game-content") && ctrl.queue_content_target(&task.id).is_some(),
                _ => ctrl.implemented("install-plan") && ctrl.implemented("start-install") && ctrl.retry_queue_product(&task.id).is_some(),
            },
            retry_enabled: match task.kind.as_deref() {
                Some("update") => ctrl.can_recheck_queue_update(&task.id),
                Some("content") => ctrl.can_review_queue_content(&task.id),
                _ => ctrl.can_retry_queue_install(&task.id),
            },
            retry_label: match task.kind.as_deref() {
                Some("update") => t.text("Check update again"),
                Some("content") => t.text("Check add-on again"),
                _ => t.t("ui.retry_installation_c427806"),
            }.into(),
            show_remove: task.terminal() && ctrl.implemented("remove-download"),
            busy: cleanup_busy || task.control_pending,
            pause_id: 5100 + index as i32,
            cancel_id: 5200 + index as i32,
            retry_id: 5300 + index as i32,
            log_id: 5400 + index as i32,
            show_folder: ctrl.implemented(crate::domain::wire::DOWNLOAD_FOLDER),
            folder_enabled: ctrl.folder_available(crate::domain::wire::DOWNLOAD_FOLDER),
            folder_id: 5500 + index as i32,
            remove_id: 5600 + index as i32,
        };
        rows.push(row);
    }
    // Progress, speed and log changes must not destroy a pressed Pause button.
    // If the target or meaning changes, cancel the old press instead.
    ui.set_queue_rows(sync_control_rows(ui.get_queue_rows(),rows,|a,b|
        a.id==b.id && a.pause_id==b.pause_id && a.paused==b.paused && a.state==b.state));
}

/// Settings (ui-inventory S-08): every card reads the real draft/snapshot.
fn paint_settings(ctrl: &mut Controller, ui: &App) {
    let t = ctrl.lang().clone();
    let snapshot = ctrl.snapshot().clone();
    let settings = SettingsVm::from_json(&snapshot);
    let auth = AuthVm::from_json(&snapshot);
    let backend = BackendVm(&snapshot);
    let draft = ctrl.settings.clone();

    ui.set_settings_libraries_visible(ctrl.implemented("add-game-library"));
    ui.set_settings_libraries_title(t.text("Game libraries").into());
    ui.set_settings_library_add(t.text("Add library").into());
    ui.set_settings_library_default(t.text("Make default").into());
    ui.set_settings_library_default_badge(t.text_cs("Default", "Výchozí").into());
    ui.set_settings_library_remove(t.text("Remove location").into());
    ui.set_settings_library_restore(t.text_cs("Use built-in library", "Použít vestavěnou knihovnu").into());
    ui.set_settings_libraries_help(t.text("Choose a library for each installation. Removing a location never moves or deletes its games.").into());
    let locations = snapshot.child("gameLibraries");
    ui.set_settings_library_restore_visible(locations.is_some_and(|view|view.flag("builtinHidden")==Some(true)));
    let rows = locations.as_ref().map(|data|data.items("locations")).unwrap_or(&[]).iter().enumerate().map(|(i,row)| {
        let is_default=row.bool_or("default",false);
        let available=row.bool_or("available",false);
        let name=row.text("name").unwrap_or("Game library");
        let name=if row.text("id")==Some("default") {t.text_cs("Built-in library","Vestavěná knihovna")}else{t.text(name)};
        let capacity=if !available {t.text("Drive or folder unavailable")}else{
            let free=package_bytes(row,"availableBytes").map(snapshot::size_text).unwrap_or_else(||t.text("Unavailable"));
            let total=package_bytes(row,"totalBytes").map(snapshot::size_text).unwrap_or_else(||t.text("Unavailable"));
            format!("{}: {free} / {total}",t.text("Free space"))
        };
        crate::generated::LibraryLocationRow {id:row.text("id").unwrap_or("").into(),name:name.into(),path:row.text("path").unwrap_or("").into(),capacity:capacity.into(),is_default,available,removable:row.bool_or("removable",false),default_focus_id:6700+i as i32*2,remove_focus_id:6701+i as i32*2}
    }).collect();
    ui.set_settings_library_locations(sync_control_rows(ui.get_settings_library_locations(),rows,|a,b|
        a.id == b.id && a.path == b.path));
    ui.set_settings_title(t.t("ui.settings_74a883a").into());
    ui.set_settings_language_options(sync_control_rows(ui.get_settings_language_options(),ctrl.interface_language_options().into_iter().map(|(_,label,_)|label.into()).collect(),PartialEq::eq));
    ui.set_settings_language_enabled(ctrl.supports_setting("interfaceLanguage") && !ctrl.interface_saving());
    let scale_options=ctrl.interface_scale_options();
    let scale_value=scale_options.iter().find(|(_,_,selected)| *selected).map(|(_,label,_)|label.clone()).unwrap_or_default();
    ui.set_settings_scale_options(sync_control_rows(ui.get_settings_scale_options(),scale_options.into_iter().map(|(_,label,_)|label.into()).collect(),PartialEq::eq));
    ui.set_settings_scale_value(scale_value.into());
    ui.set_settings_scale_visible(ctrl.supports_setting(crate::core_settings::ui::SCALE));
    ui.set_settings_scale_enabled(ctrl.supports_setting(crate::core_settings::ui::SCALE) && !ctrl.interface_saving());
    ui.set_settings_scale_label(t.text_cs("Interface scale","Měřítko rozhraní").into());
    ui.set_settings_scale_note(t.text_cs("Scale changes apply the next time you open Nexus.","Změna měřítka se použije při příštím otevření Nexusu.").into());
    ui.set_settings_interface_title(t.text_cs("Interface settings","Nastavení rozhraní").into());
    ui.set_settings_interface_saving(ctrl.interface_saving());
    ui.set_settings_tray_editable(ctrl.supports_setting("closeToTray"));
    ui.set_settings_shader_enabled(ctrl.shader_cache_editable());
    ui.set_settings_language_label(t.t("settings.interface_language").into());
    ui.set_settings_system_language(t.t("settings.system_language").into());
    ui.set_settings_save_language(t.t("ui.save_1509f56").into());
    ui.set_settings_language_value(if draft.interface_language == "system" { t.t("settings.system_language") } else { crate::domain::json::language_display_name(&draft.interface_language) }.into());
    ui.set_settings_tray_label(t.t("settings.close_to_tray").into());
    let tray_available = ctrl.tray_capability == crate::platform::tray::TrayCapability::Published;
    let tray_help = if tray_available {
        t.t("settings.close_to_tray_help")
    } else {
        t.text("The system tray is unavailable in this session.")
    };
    ui.set_settings_tray_help(tray_help.into());
    ui.set_settings_tray_available(tray_available);
    ui.set_settings_tray_on(settings.close_to_tray);
    ui.set_settings_launcher_check_enabled(ctrl.can_check_component_updates());
    ui.set_settings_launcher_check_busy(ctrl.component_update_check_pending());
    ui.set_settings_update_all_visible(ctrl.component_update_ready());
    ui.set_settings_update_all_label(t.text_cs("Update all", "Aktualizovat vše").into());
    ui.set_settings_launcher_steam_label(t.text("Add launcher to Steam").into());
    ui.set_settings_launcher_steam_enabled(ctrl.launcher_steam_available());
    ui.set_settings_launcher_steam_busy(ctrl.steam_shortcut_pending());
    ui.set_settings_launcher_quit_label(t.text_cs("Quit Nexus", "Ukončit Nexus").into());
    ui.set_settings_auto_steam_label(t.text_cs("Import installed games to Steam", "Importovat nainstalované hry do Steamu").into());
    ui.set_settings_auto_steam_help(t.text_cs("Automatically imports games into your Steam Library after you install them in Nexus.", "Po instalaci hry v Nexusu ji automaticky přidá do knihovny Steamu.").into());
    ui.set_settings_auto_steam_on(snapshot.child("settings").and_then(|s|s.flag(crate::core_settings::AUTO_STEAM))==Some(true));
    ui.set_settings_auto_steam_enabled(ctrl.supports_setting(crate::core_settings::AUTO_STEAM));
    let auto_update=crate::core_settings::AUTO_GAME_UPDATES;
    ui.set_settings_auto_update_label(t.text_cs("Automatically update games", "Automaticky aktualizovat hry").into());
    ui.set_settings_auto_update_help(t.text_cs("Downloads available updates when Nexus is idle and no game is running.", "Stahuje dostupné aktualizace, když je Nexus nečinný a neběží žádná hra.").into());
    ui.set_settings_auto_update_on(snapshot.child("settings").and_then(|s|s.flag(auto_update))==Some(true));
    ui.set_settings_auto_update_enabled(ctrl.supports_setting(auto_update)&&ctrl.implemented("update-installed-game"));
    ui.set_settings_controller_title(t.text_cs("Controllers", "Ovladače").into());
    ui.set_settings_controller_help(t.text_cs("Defaults for all games. Override them in each game's launch tools.",
        "Výchozí nastavení pro všechny hry. Výjimky lze nastavit v možnostech spuštění jednotlivých her.").into());
    let controller_rows = [(DUAL_SENSE, 6126), (DUAL_SHOCK_4, 6127)].into_iter().map(|(key, focus_id)| crate::generated::ToggleRow {
        key: key.into(), label: ctrl.controller_label(key).into(), detail: controller_help(&t, key).into(),
        checked: ctrl.controller_default(key), enabled: ctrl.controller_default_editable(key), as_switch: true, focus_id,
    }).collect();
    ui.set_settings_controller_defaults(sync_model(ui.get_settings_controller_defaults(), controller_rows));
    ui.set_settings_launcher_version(env!("CARGO_PKG_VERSION").into());
    let overline = t.t("auth.store_account");
    ui.set_settings_account_overline(overline.into());
    let account_name = if auth.player.is_some() { auth.username.as_deref() }
        else { auth.gamertag.as_deref().or(auth.username.as_deref()) };
    ui.set_settings_account_title(account_name.map(str::to_owned).unwrap_or_else(|| {
        if auth.stored == Some(false) { t.t("ui.not_signed_in_491fc91") } else { t.t("ui.account_status_unavailable_3b97a47") }
    }).into());
    ui.set_settings_player_overline(t.t("ui.xbox_player_account_021c236").into());
    ui.set_settings_player_title(auth.player.as_deref().map(|player| match auth.gamertag.as_deref().filter(|tag| *tag != player) {
        Some(tag) => format!("{tag} · {player}"), None => player.to_owned(),
    }).unwrap_or_else(||t.t("ui.no_separate_player_account_44980b5")).into());
    ui.set_settings_player_detail(t.t("ui.player_account_help_1d6f365").into());
    let account_busy = ctrl.account_busy();
    let can_cancel = ctrl.can_cancel_sign_in();
    ui.set_settings_account_login_label(if can_cancel { t.text("Cancel sign-in") }
        else if auth.stored == Some(true) { t.t("ui.sign_in_again_51fbe1d") } else { t.text("Sign in with Microsoft") }.into());
    ui.set_settings_account_refresh_label(t.t("ui.refresh_status_442c4b8").into());
    ui.set_settings_account_login_enabled(can_cancel || (!account_busy && auth.stored.is_some() && ctrl.account_sign_in_available()));
    ui.set_settings_account_refresh_enabled(!account_busy && ctrl.account_refresh_available());
    ui.set_settings_account_login_busy(!can_cancel && ctrl.account_request_pending("login"));
    ui.set_settings_account_refresh_busy(ctrl.account_request_pending("account-refresh"));
    ui.set_settings_account_logout_label(t.t(if auth.player.is_some() {"auth.sign_out_all"}else{"ui.sign_out_48f0d3d"}).into());
    ui.set_settings_account_logout_visible(ctrl.signout_visible(false));
    ui.set_settings_account_logout_enabled(ctrl.signout_enabled(false));
    ui.set_settings_account_logout_busy(ctrl.signout_pending(false));
    ui.set_settings_player_logout_label(t.t("ui.sign_out_player_account_013bd34").into());
    let players=ctrl.saved_players();
    let show_player=ctrl.saved_management_open() || players.is_some();
    ui.set_settings_player_logout_visible(show_player && ctrl.signout_visible(true));
    ui.set_settings_player_logout_enabled(ctrl.signout_enabled(true));
    ui.set_settings_player_logout_busy(ctrl.signout_pending(true));
    let player_signin=show_player && ctrl.player_signin_args().is_some();
    ui.set_settings_player_login_visible(player_signin);
    ui.set_settings_player_login_enabled(player_signin&&!account_busy);
    ui.set_settings_player_login_label(t.t(if auth.player.is_some() {"auth.change_player_account"} else {"ui.sign_in_player_account_c15aa58"}).into());
    ui.set_settings_saved_player_visible(ctrl.saved_player_management());
    ui.set_settings_saved_player_hide_visible(ctrl.saved_players_expanded());
    ui.set_settings_saved_player_open(players.is_some());
    ui.set_settings_saved_player_actions_enabled(!account_busy);
    ui.set_settings_saved_player_enable_visible(players.is_some_and(|p|p.flag("enabled")==Some(false)));
    ui.set_settings_saved_player_check_label(t.text_cs(if players.is_some(){"Refresh saved Xbox players"}else{"Saved Xbox players"},
        if players.is_some(){"Obnovit uložené Xbox hráče"}else{"Uložení Xbox hráči"}).into());
    ui.set_settings_saved_player_enable_label(t.text_cs("Remember Xbox players on this device", "Zapamatovat Xbox hráče v tomto zařízení").into());
    ui.set_settings_saved_player_hide_label(t.text_cs("Hide saved players", "Skrýt uložené hráče").into());
    ui.set_settings_saved_player_note(t.text_cs("Xbox sign-ins are kept separately from Store accounts in the encrypted portable profile.","Přihlášení Xbox hráčů se ukládají odděleně od Store účtů v šifrovaném portable profilu.").into());
    let active_player=auth.player.as_deref().unwrap_or_default();
    let active_store=auth.username.as_deref().unwrap_or_default();
    let same_account=ui.get_settings_saved_active_account().as_str()==active_store && ui.get_settings_saved_player_active().as_str()==active_player;
    let player_scope=players.and_then(|p|p.text("scope")).unwrap_or_default();
    let same_scope=same_account && ui.get_settings_saved_player_scope().as_str()==player_scope;
    ui.set_settings_saved_player_active(active_player.into());
    ui.set_settings_saved_player_scope(player_scope.into());
    ui.set_settings_saved_player_names(sync_control_rows(ui.get_settings_saved_player_names(),players.into_iter().flat_map(|p|p.items("accounts").iter()).filter_map(Json::as_str).map(Into::into).collect(),|a,b| same_scope && a==b));
    let saved_open=ctrl.saved_management_open();
    ui.set_settings_saved_management_visible(ctrl.saved_management_visible());
    ui.set_settings_saved_management_enabled(ctrl.saved_management_visible() && !account_busy && auth.stored.is_some());
    ui.set_settings_saved_management_busy(ctrl.saved_management_busy());
    ui.set_settings_saved_management_open(saved_open);
    ui.set_settings_saved_management_label(t.t(if saved_open {"auth.hide_management"}else{"auth.manage_multiple"}).into());
    ui.set_settings_saved_management_title(t.t("ui.saved_store_accounts_a1c4e72").into());
    ui.set_settings_saved_current_label(t.t("ui.account_in_use_5b09d3f").into());
    ui.set_settings_saved_active_account(active_store.into());
    ui.set_settings_saved_empty_note(t.text("No saved Store accounts yet. Store sign-ins will be kept on this device.").into());
    ui.set_settings_saved_account_names(sync_control_rows(ui.get_settings_saved_account_names(),if saved_open {auth.saved.iter().map(|name|name.as_str().into()).collect()}else{Vec::new()},|a,b| same_account && a==b));
    ui.set_settings_saved_use_allowed(ctrl.implemented(crate::core_saved_accounts::USE));
    ui.set_settings_saved_forget_allowed(ctrl.implemented(crate::core_saved_accounts::FORGET));
    ui.set_settings_saved_actions_enabled(ctrl.saved_actions_enabled());
    ui.set_settings_saved_use_label(t.t("ui.use_this_account_e71c0a8").into());
    ui.set_settings_saved_forget_label(t.t("ui.forget_account_3d8f6b1").into());
    paint_offline_permissions(ctrl,ui,&t);
    let (status, tone) = match auth.stored {
        Some(true) => (t.t("ui.stored_1afc73e"), "ready"),
        Some(false) => (t.t("ui.signed_out_db8436b"), "off"),
        None => (t.t("ui.unknown_2375999"), "unknown"),
    };
    ui.set_settings_account_status(status.into());
    ui.set_settings_account_status_tone(tone.into());
    ui.set_settings_account_note(account_availability(ctrl).into());
    ui.set_settings_busy(auth.running);
    let portable = snapshot.child("portableBackend");
    let native_sdk_check = ctrl.implemented(crate::core_components::BACKEND_CHECK);
    ui.set_settings_portable_visible(portable.is_some() || native_sdk_check);
    ui.set_settings_native_sdk_check(native_sdk_check);
    ui.set_settings_portable_title(t.text_cs("Nexus Backend", "Nexus Backend").into());
    ui.set_settings_portable_detail(if snapshot.text("backendBootstrap").is_some_and(|s|s!="ready") {backend_bootstrap_status(ctrl)} else {match (snapshot.flag("nativeBackendUnavailable"),snapshot.text("nativeBackendVersion")) {
        (Some(true),_)=>t.text("Unavailable"),
        (_,Some(version))=>version.to_owned(),
        _=>String::new(),
    }}.into());
    ui.set_settings_backend_title(t.text("Game backend").into());
    ui.set_settings_backend_version(
        backend
            .version()
            .map(|version| t.t_values("ui.nexus_backend_909289e", &[("version", version)]))
            .or_else(|| backend.0.child("capabilities").and_then(|caps| caps.text("version")).map(|version| t.t_values("ui.backend_cli_02229de", &[("version", version)])))
            .unwrap_or_else(|| t.t("ui.install_the_prebuilt_nexus_backend_bd247cd"))
            .into(),
    );
    ui.set_settings_backend_available(backend.available());
    ui.set_settings_backend_status(if backend.available() { t.t("ui.validated_3dac322") } else { t.text("Unavailable") }.into());
    ui.set_settings_backend_status_tone(if backend.available() { "ready" } else { "unknown" }.into());
    ui.set_settings_backend_block(backend.block_reason().map(|reason| t.text(reason)).unwrap_or_default().into());
    let component_updates=ctrl.implemented("component-updates-plan");
    ui.set_settings_backend_check(t.t("ui.check_for_updates_f26f327").into());
    ui.set_settings_backend_check_enabled(if component_updates {ctrl.can_check_component_updates()} else {ctrl.can_check_backend_packages()});
    ui.set_settings_backend_check_busy(ctrl.backend_release_check_pending());
    ui.set_settings_backend_update_visible(ctrl.pending_backend_update().is_some());
    ui.set_settings_backend_update_enabled(ctrl.backend_update_enabled());
    ui.set_settings_backend_folder_label(if snapshot.flag("nativeBackendManaged")==Some(true) && ctrl.implemented(crate::domain::wire::BACKEND_FOLDER) {t.text_cs("Open backend folder","Otevřít složku backendu").into()} else {Default::default()});
    ui.set_settings_backend_folder_enabled(ctrl.backend_folder_available());
    ui.set_settings_backend_diagnostics_label(t.text_cs("Open diagnostic log", "Otevřít diagnostický log").into());
    ui.set_settings_backend_diagnostics_visible(ctrl.implemented("read-backend-diagnostic-log"));
    ui.set_settings_backend_diagnostics_enabled(ctrl.backend_diagnostics_available());
    ui.set_settings_backend_import(t.t("backend.install_from_archive").into());
    ui.set_settings_backend_update(if component_updates {t.text_cs("Update", "Aktualizovat")} else if backend.available() { t.t("ui.update_backend_bddcd8b") } else { t.t("ui.install_backend_73e7239") }.into());
    ui.set_settings_runtime_title("Nexus Runtime".into());
    ui.set_settings_runtime_detail(Default::default());
    ui.set_settings_runtime_location_label(t.text("Choose runtime folder").into());
    ui.set_settings_runtime_root_enabled(ctrl.can_choose_runtime_root());
    ui.set_settings_runtime_open_label(t.text_cs("Open runtime folder", "Otevřít složku runtimů").into());
    ui.set_settings_runtime_open_enabled(ctrl.runtime_folder_available());
    ui.set_settings_runtime_check_label(t.text_cs("Check releases", "Zkontrolovat vydání").into());
    ui.set_settings_runtime_check_enabled(ctrl.can_check_runtime_release());
    ui.set_settings_runtime_check_busy(ctrl.runtime_release_pending().unwrap_or("").into());
    ui.set_settings_runtime_check_visible(ctrl.implemented("runtime-family-check"));
    ui.set_settings_runtime_scan(t.text("Refresh installed runtimes").into());
    ui.set_settings_runtime_scan_enabled(ctrl.can_scan_runtimes());
    ui.set_settings_runtime_scan_busy(ctrl.runtime_scan_pending());
    let runtime = snapshot.child("runtime").unwrap_or(&Json::Null);
    let scanned = matches!(runtime.child("variants"), Some(Json::List(_)));
    let families = [
        ("nexus", t.text("Standard Runtime")),
        ("nexus-cachyos", t.text("CachyOS Runtime")),
    ].into_iter().map(|(id, title)| {
        let state = runtime.items("managedFamilies").iter().find(|item| item.text("id") == Some(id));
        let installed = state.and_then(|item| item.child("installed")).filter(|item| item.text("id") == Some(id))
            .or_else(|| runtime.items("variants").iter().find(|item| item.text("id") == Some(id)));
        let (status, tone) = if installed.is_some() { (t.t("ui.ready_c2e3ac4"), "ready") }
            else if ctrl.runtime_scan_pending() { (t.text("Checking"), "unknown") }
            else if scanned { (t.t("runtime.families_not_installed"), "unknown") }
            else { (t.text("Not checked"), "unknown") };
        let mut lines = Vec::new();
        if let Some(installed) = installed {
            let version = state.and_then(|item| item.text("version")).or_else(|| installed.text("version"));
            if let Some(version) = version { lines.push(t.t_values("runtime.families_version", &[("version", version)])); }
            else if let Some(build) = installed.text("buildId").filter(|s| s.len()==64 && s.bytes().all(|b|b.is_ascii_hexdigit())) {
                lines.push(format!("{} {}", t.text_cs("Build", "Sestavení"), &build[..12]));
            }
        }
        if let Some(review)=ctrl.runtime_release_review(id) {
            if let Some(error)=review.text("error") {lines.push(t.text(error));}
            if let Some(available)=review.child("available") {
                if let Some(version)=available.text("version") {
                    let channel=t.text(if available.text("channel")==Some("prerelease"){"Prerelease"}else{"Stable"});
                    lines.push(format!("{} · {channel}",t.t_values("runtime.families_available",&[("version",version)])));
                }
                if let (false,Some(launcher),Some(backend))=(review.flag("installSupported").unwrap_or(true),available.text("requiresLauncherVersion"),available.text("requiresBackendVersion")) {
                    lines.push(t.t_values("runtime.families_requires",&[("launcher",launcher),("backend",backend)]));
                }
                if installed.is_some() && review.flag("updateAvailable")==Some(false) {lines.push(t.t("runtime.families_current"));}
                if review.flag("installSupported")==Some(false) {
                    lines.push(t.text("Release metadata checked. Download and installation are not available here yet."));
                } else if ctrl.runtime_import_root().is_none() {
                    lines.push(t.text("Choose a runtime folder and check the release again before installing."));
                }
            }
        }
        if let Some(state) = state {
            if let Some(version) = state.child("available").and_then(|item| item.text("version")) {
                if installed.is_some() && state.flag("updateAvailable") == Some(false) {
                    lines.push(t.t("runtime.families_current"));
                } else {
                    lines.push(t.t_values("runtime.families_available", &[("version", version)]));
                }
            }
            if let Some(error) = state.text("error") { lines.push(t.text(error)); }
        }
        let install_label=ctrl.runtime_install_offer(id).map(|offer|if installed.is_some() || offer.text("planId").is_some() {
            t.text_cs("Update", "Aktualizovat")
        } else {t.t("ui.install_569ca49")});
        crate::generated::RuntimeFamilyRow {id:id.into(),title:title.into(),detail:lines.join("\n").into(),status:status.into(),tone:tone.into(),
            install_label:install_label.unwrap_or_default().into(),install_enabled:ctrl.can_install_runtime_release(id)}
    }).collect();
    ui.set_settings_runtime_families(sync_control_rows(ui.get_settings_runtime_families(),families,|a,b|
        a.id == b.id && a.install_label == b.install_label));
    ui.set_settings_storage_title(t.text_cs("Advanced", "Pokročilé").into());
    ui.set_settings_install_root_label(t.t("ui.default_game_location_5e830cb").into());
    ui.set_settings_market_label(t.text_cs("Store region", "Region obchodu").into());
    ui.set_settings_market_help(t.text_cs("Controls which Microsoft Store catalog Nexus uses. Keep neutral unless you need a specific region, such as US or GB (UK).", "Určuje katalog Microsoft Store. Nech neutral, pokud nepotřebuješ konkrétní region, třeba US nebo GB (Spojené království).").into());
    ui.set_settings_parallel_label(t.text_cs("Parallel download streams", "Souběžné přenosy při stahování").into());
    ui.set_settings_parallel_help(t.text_cs("Number of connections used to download one game. The default is 4; change it only if downloads are slow or unstable.", "Počet spojení pro stahování jedné hry. Výchozí hodnota je 4; měň ji jen při pomalém nebo nestabilním stahování.").into());
    ui.set_settings_runtime_root_label(t.t("ui.versioned_runtime_directory_3764480").into());
    ui.set_settings_wine_label(t.t("ui.wine_proton_binary_2b08a4a").into());
    ui.set_settings_save(t.t("ui.save_1509f56").into());
    ui.set_settings_shader_title(t.t("ui.shader_cache_d7b5738").into());
    ui.set_settings_shader_detail(t.t("ui.limit_mesa_and_nvidia_driver_caches_per_game_13f5b89").into());
    ui.set_settings_shader_label(t.t("ui.driver_cache_limit_gib_acf77d9").into());
    ui.set_settings_save_shader(t.t("ui.save_cache_limit_a1d0333").into());
    ui.set_settings_bandwidth_title(t.text_cs("Limit download speed", "Omezit rychlost stahování").into());
    ui.set_settings_bandwidth_detail(t.t("ui.limit_the_combined_game_download_speed_across_al_baea745").into());
    ui.set_settings_bandwidth_label(t.t("ui.download_speed_limit_mib_s_1b1cf51").into());
    ui.set_settings_save_bandwidth(t.t("ui.save_download_limit_8abf702").into());
    ui.set_settings_guide_title("Nexus Overlay".into());
    ui.set_settings_guide_enabled(ctrl.guide_enabled());
    ui.set_settings_guide_state(t.text(if ctrl.guide_open(){"Close overlay"}else{"Open overlay"}).into());
    {
        use crate::platform::guide_shortcut::Status;
        let shortcut = &ctrl.guide_shortcut;
        let available = ctrl.guide_shortcut_available();
        let status = match &shortcut.status {
            Status::Waiting => t.text("Approve the shortcut in your desktop settings."),
            Status::Active(key) => format!("{}: {key}", t.text("Global shortcut")),
            Status::Unassigned => t.text("No key was assigned. Use Change in desktop."),
            Status::Failed if shortcut.opted_in() => t.text("Shortcut could not be restored. Turn it off and back on to retry."),
            Status::Failed => t.text("The desktop did not enable the shortcut. Check permissions and retry."),
            Status::Stopping => t.text("Closing the desktop shortcut session…"),
            Status::Off if available => t.t("settings.guide_off"),
            Status::Off => match ctrl.guide_display.status {
                crate::native_overlay::DisplayCapability::Checking => t.text_cs("Checking Guide display support…","Ověřuji podporu zobrazení Guide…"),
                crate::native_overlay::DisplayCapability::MissingLayerShell => t.text_cs("This Wayland compositor does not support the layer needed by Guide.","Tomuto kompozitoru Wayland chybí vrstva potřebná pro Guide."),
                crate::native_overlay::DisplayCapability::Unavailable => t.text_cs("The Wayland connection for Guide could not be verified.","Připojení Wayland pro Guide se nepodařilo ověřit."),
                crate::native_overlay::DisplayCapability::NoWayland => t.text_cs("The in-game Guide needs a supported Wayland compositor or a local X11 display.","Herní Guide potřebuje podporovaný kompozitor Wayland nebo místní displej X11."),
                crate::native_overlay::DisplayCapability::X11Unavailable => t.text_cs("The local X11 display could not support the Guide window.","Místní displej X11 nepodporuje okno Guide nebo není dostupný."),
                crate::native_overlay::DisplayCapability::Ready|crate::native_overlay::DisplayCapability::X11Ready => t.text_cs("The launcher service is not ready for Guide.","Služba launcheru zatím není připravená pro Guide."),
            },
        };
        let save = available && shortcut.draft.is_some() && shortcut.can_record() && !shortcut.recording;
        let status = if save { t.text("Save to request the recorded shortcut.") } else { status };
        ui.set_settings_guide_shortcut_status(if shortcut.preference_problem || shortcut.side_save_failed { format!("{status} {}", t.text("Preference could not be saved.")) } else { status }.into());
        ui.set_settings_guide_shortcut_label(t.t("settings.guide_save").into());
        ui.set_settings_guide_shortcut_enabled(save);
        ui.set_settings_guide_on(shortcut.enabled());
        ui.set_settings_guide_switch_enabled(available && shortcut.status != Status::Stopping && !shortcut.recording);
        ui.set_settings_guide_recording(shortcut.recording);
        ui.set_settings_guide_controls_label(t.t("settings.guide_controls").into());
        ui.set_settings_guide_keyboard_label(t.t("settings.guide_shortcut").into());
        ui.set_settings_guide_keyboard_help(t.t("settings.guide_shortcut_help").into());
        ui.set_settings_guide_side_label(t.t("settings.guide_side").into());
        ui.set_settings_guide_side_value(t.t(if shortcut.side == crate::native_overlay::Side::Right { "settings.guide_right" } else { "settings.guide_left" }).into());
        ui.set_settings_guide_side_enabled(available && !shortcut.recording);
        ui.set_settings_guide_shortcut_binding(if shortcut.recording { t.text("Press a shortcut, or Esc to cancel") } else { shortcut.binding().to_owned() }.into());
        ui.set_settings_guide_shortcut_record(t.text(if shortcut.recording { "Cancel" } else { "Record" }).into());
        ui.set_settings_guide_shortcut_record_enabled(available && shortcut.can_record());
        ui.set_settings_guide_shortcut_desktop_visible(available && !shortcut.recording && matches!(shortcut.status, Status::Active(_) | Status::Unassigned));
        ui.set_settings_guide_shortcut_desktop_label(t.text("Change in desktop").into());
    }
    ui.set_settings_verbose_label(t.t("ui.verbose_game_logs_58e750b").into());
    ui.set_settings_verbose_help(t.text("Applies to the next game launch. The launcher keeps only summarized diagnostics.").into());
    ui.set_settings_save_diagnostics(t.t("ui.save_diagnostics_52fe7bd").into());
    ui.set_settings_diagnostics_editable(ctrl.can_edit_diagnostics());
    ui.set_settings_diagnostics_can_save(ctrl.can_save_diagnostics());
    ui.set_settings_verbose_logs(draft.verbose_logs);
    ui.set_settings_diagnostic_report_heading(t.t("ui.diagnostic_report_abb39b8").into());
    ui.set_settings_diagnostic_report_help(t.t("ui.versions_system_information_backend_and_recent_d_49311e0").into());
    let diagnostic_games = ctrl.diagnostics_game_options();
    let diagnostic_index = diagnostic_games.iter().position(|(_,_,selected)|*selected).unwrap_or_default();
    ui.set_settings_diagnostic_game(diagnostic_games[diagnostic_index].1.clone().into());
    ui.set_settings_diagnostic_game_index(diagnostic_index as i32);
    let keys=diagnostic_games.iter().map(|(key,_,_)|slint::SharedString::from(key.as_str())).collect::<Vec<_>>();
    let current_keys=ui.get_settings_diagnostic_game_keys();
    let same_targets=current_keys.iter().eq(keys.iter().cloned());
    ui.set_settings_diagnostic_game_keys(sync_control_rows(current_keys,keys,PartialEq::eq));
    ui.set_settings_diagnostic_game_options(sync_control_rows(ui.get_settings_diagnostic_game_options(),diagnostic_games.into_iter().map(|(_,title,_)|title.into()).collect(),|a,b| same_targets && a==b));
    ui.set_settings_guide_side_options(sync_control_rows(ui.get_settings_guide_side_options(),vec![t.t("settings.guide_left").into(),t.t("settings.guide_right").into()],PartialEq::eq));
    ui.set_settings_diagnostic_report_label(t.t("ui.export_diagnostic_report_f984fba").into());
    ui.set_settings_diagnostic_report_visible(true);
    ui.set_settings_diagnostic_report_enabled(ctrl.diagnostic_report_available());
    ui.set_settings_install_root(draft.install_root.clone().into());
    ui.set_settings_market(draft.market.clone().into());
    ui.set_settings_market_only(ctrl.implemented(crate::domain::wire::SET_STORE_MARKET));
    let market = crate::core_market::normalized(&draft.market);
    ui.set_settings_market_valid(market.is_some());
    let parallel_supported=ctrl.supports_setting("parallelDownloads");
    ui.set_settings_parallel_supported(parallel_supported);
    ui.set_settings_parallel_valid(ctrl.parallel_draft().is_some());
    ui.set_settings_market_save_enabled(market.is_some_and(|m|m!=settings.market || (parallel_supported && ctrl.parallel_changed()))
        && (!parallel_supported || ctrl.parallel_draft().is_some())
        && !ctrl.parallel_pending() && !ctrl.account_request_pending(crate::domain::wire::SET_STORE_MARKET));
    ui.set_settings_parallel(draft.parallel_downloads.clone().into());
    ui.set_settings_runtime_root(draft.runtime_root.clone().into());
    ui.set_settings_wine_path(draft.wine_path.clone().into());
    let bandwidth = ctrl.bandwidth_draft();
    ui.set_settings_shader_limit(draft.shader_cache.clone().into());
    ui.set_settings_shader_invalid(ctrl.shader_cache_draft().is_none());
    ui.set_settings_bandwidth_limit(draft.download_limit.clone().into());
    let active_limit=settings.download_limit_mib>0.0;
    ui.set_settings_bandwidth_active(active_limit);
    ui.set_settings_bandwidth_can_toggle(ctrl.can_save_bandwidth(0.0) && (active_limit || ctrl.bandwidth_available()));
    ui.set_settings_bandwidth_needs_repair(ctrl.snapshot().flag("downloadBandwidthRecordInvalid")==Some(true));
    ui.set_settings_bandwidth_disabled(ctrl.bandwidth_locked() || ctrl.bandwidth_pending() || !ctrl.supports_setting("downloadLimitMiB"));
    ui.set_settings_bandwidth_invalid(bandwidth.is_none());
    ui.set_settings_bandwidth_can_save(bandwidth.is_some_and(|value| ctrl.can_save_bandwidth(value)));
    ui.set_settings_bandwidth_pending(ctrl.bandwidth_pending());
    let help = if ctrl.snapshot().flag("downloadBandwidthRecordInvalid")==Some(true) {
        t.text("The saved download speed limit is invalid. Save a new value before downloading.")
    } else if ctrl.bandwidth_locked() {
        t.text("Stop the current download before changing its speed limit.")
    } else if bandwidth.is_none() {
        t.text("Enter 0 for unlimited, or 0.001 to 1024 MiB/s.")
    } else if !ctrl.bandwidth_available() {
        t.text("Positive speed limits require a verified download backend. Set 0 to clear an old limit.")
    } else {
        t.t("ui.0_unlimited_applies_to_active_and_future_game_do_2374ba9")
    };
    ui.set_settings_bandwidth_help(help.into());
}

/// `publicStorePrice` (renderer/CatalogGameDetails.tsx): a parsed price is only
/// shown as USD when the market is US; otherwise the raw string stands alone.
fn public_store_price(product: &Json, market: &str) -> (String, bool) {
    let price = product.text("purchasePrice").unwrap_or("").to_string();
    let parsed = price.trim_start().starts_with('$');
    (price, parsed && market.eq_ignore_ascii_case("US"))
}

/// Store (ui-inventory S-04). One visible feed at a time; featured landing plus
/// its continuation, or the search feed.
fn paint_store(ctrl: &mut Controller, ui: &App) {
    if ctrl.page!="store" || ctrl.detail.open{return;}
    let t = ctrl.lang().clone();
    let snapshot = ctrl.snapshot().clone();
    let settings = SettingsVm::from_json(&snapshot);
    let state = ctrl.store.clone();
    let collection=ctrl.recent_collection_open;
    ui.set_store_title(if collection{t.text("Recently added to Game Pass")}else{t.t("ui.store_ee7da93")}.into());
    ui.set_store_source("Microsoft Store".into());
    ui.set_store_featured_title(t.t("ui.featured_c533caf").into());
    ui.set_store_top_paid_title(t.t("ui.top_paid_games_8040f77").into());
    ui.set_store_loading(if state.searching{t.text("Searching games...")}else{t.t("ui.loading_live_store_collection_20763b0")}.into());
    ui.set_store_try_again(t.t("ui.try_again_d8b839").into());
    ui.set_store_no_more_pages(t.t("store.no_more_pages").into());
    ui.set_store_load_more(t.t("ui.load_more_results_e03f1e4").into());
    ui.set_store_empty_title(t.t("ui.featured_games_are_temporarily_unavailable_3901a69").into());
    ui.set_store_empty_detail(t.t("ui.search_still_works_with_live_microsoft_store_dat_b3eeb72").into());
    // The loading block is shown only before the FIRST reply; once a featured
    // page is applied the rail owns the area and the block is not instantiated.
    ui.set_store_featured_loading(!collection && state.featured_loading && state.featured.is_none() && state.search.is_none());
    let search_mode = collection || state.search.is_some() || state.searching || state.search_error.is_some();
    ui.set_store_search_mode(search_mode);
    ui.set_store_searching(if collection{ctrl.gamepass.phase==crate::controller::GamepassPhase::Loading}else{state.searching});
    if search_mode {
        ui.set_store_empty_title(t.t("ui.no_games_found_6da4c04").into());
        ui.set_store_empty_detail(t.t("ui.try_a_different_title_or_a_microsoft_store_produ_326af8c").into());
    }
    ui.set_store_results_title(
        if collection { t.text("Recently added to Game Pass") } else if state.search.is_some() { t.t_values("ui.results_for_343a212", &[("query", &state.search_query)]) } else { t.t_values("ui.results_for_343a212", &[("query", &state.search_query)]) }.into(),
    );
    let error = if collection {ctrl.gamepass.error.clone()}else if search_mode { state.search_error.clone() } else { state.featured_error.clone().or_else(|| state.browse_error.clone()) }.unwrap_or_default();
    ui.set_store_error(t.text(&error).into());

    // Featured rail = first three products, artwork only (no price).
    let featured: Vec<Json> = state.featured.as_ref().map(|page| page.items("products").iter().take(3).cloned().collect()).unwrap_or_default();
    let mut ids = Vec::new();
    let mut titles = Vec::new();
    let mut subtitles = Vec::new();
    let mut art = Vec::new();
    let mut art_loaded = Vec::new();
    for product in &featured {
        let image = ctrl.peek_hero(product.text("heroUrl")).or_else(||ctrl.peek_art(product.text("posterUrl")));
        ids.push(product.text("productId").unwrap_or("").into());
        titles.push(product.text("title").unwrap_or("").into());
        let publisher = product.text("publisher").unwrap_or("Microsoft Store");
        let support = if product.text("installability") == Some("supported") { t.t("store.verified_pc") } else { t.t("ui.check_package_support_79592da") };
        subtitles.push(format!("{publisher} · {support}").into());
        art_loaded.push(image.is_some());
        art.push(image.unwrap_or_default());
    }
    ui.set_store_featured_ids(sync_control_rows(ui.get_store_featured_ids(), ids, PartialEq::eq));
    ui.set_store_featured_titles(sync_model(ui.get_store_featured_titles(), titles));
    ui.set_store_featured_subtitles(sync_model(ui.get_store_featured_subtitles(), subtitles));
    ui.set_store_featured_art_loaded(sync_model(ui.get_store_featured_art_loaded(), art_loaded));
    ui.set_store_featured_art(sync_model(ui.get_store_featured_art(), art));

    // Grid rows: search results, or the featured landing after its first three
    // tiles continued by the browse collection (deduplicated by product id).
    let mut products: Vec<Json> = Vec::new();
    if collection{products=ctrl.gamepass.shelf.as_ref().map(|page|page.items("products").to_vec()).unwrap_or_default();}
    else if let Some(search) = &state.search {
        products = search.items("products").to_vec();
    } else if !search_mode {
        if let Some(landing) = &state.featured {
            products.extend(landing.items("products").iter().skip(3).cloned());
        }
        if let Some(browse) = &state.browse {
            for product in browse.items("products") {
                let id = product.text("productId").unwrap_or("");
                if !products.iter().any(|entry| entry.text("productId") == Some(id)) {
                    products.push(product.clone());
                }
            }
        }
    }
    let page = if state.search.is_some() { state.search.clone() } else { state.browse.clone() };
    let has_more = if collection {false}else if search_mode { state.search.as_ref().is_some_and(|page| page.bool_or("hasMore", false) && page.text("cursor").is_some()) } else { state.browse.as_ref().is_some_and(|page| page.bool_or("hasMore", false)) };
    ui.set_store_has_more(has_more);
    ui.set_store_page_loading(if collection {false}else if search_mode { state.searching && state.search.is_some() } else { state.browse_loading });
    ui.set_store_stalled(!collection && page.as_ref().is_some_and(|page| page.bool_or("stalled", false)));
    let content_width = ui.get_rendered_width() - if ui.get_narrow_sidebar() { 82.0 } else { 242.0 };
    let window_width = ui.get_rendered_width();
    let inset = if window_width <= 820.0 { 20.0 } else if window_width <= 1100.0 { 28.0 } else { 38.0 };
    let columns = (content_width - 2.0 * inset + 13.0) / (175.0 + 13.0);
    ui.set_store_columns((columns.floor() as i32).clamp(1, 8));

    let installed: Vec<String> = snapshot::games(&snapshot).into_iter()
        .flat_map(|game| [game.store_id, game.offer_product_id]).flatten().map(|id| id.to_uppercase()).collect();
    let queued: Vec<String> = snapshot::downloads(&snapshot)
        .into_iter()
        .filter(|task| task.active())
        .map(|task| task.product_id.to_uppercase())
        .collect();
    let mut rows = Vec::new();
    for (index, product) in products.iter().enumerate() {
        let id = product.text("productId").unwrap_or("");
        let image = ctrl.peek_art(product.text("posterUrl"));
        let (price, usd) = public_store_price(product, &settings.market);
        let mut price_line = if price.is_empty() { t.t("ui.price_unavailable_6a9e657") } else { price };
        if usd {
            price_line.push_str(&format!(" · {}", t.t("store.us_price_short")));
        }
        if let Some(included) = product.text("includedWith") {
            price_line.push_str(&format!(" · {included}"));
        }
        let installability = product.text("installability").unwrap_or("unknown");
        let base=ctrl.subscription_base(id);
        let is_installed = installed.contains(&id.to_uppercase()) || base.is_some_and(|base|installed.contains(&base.to_uppercase()));
        let is_queued = queued.contains(&id.to_uppercase()) || base.is_some_and(|base|queued.contains(&base.to_uppercase()));
        // Install needs capability + package support + POSITIVE entitlement
        // evidence from `store-access`; public catalog metadata is not a
        // licence, so without that evidence the card keeps the Store-page
        // action instead.
        let access = ctrl.product_access(id);
        let bundle = ctrl.bundle_install_available(id);
        let licensed = matches!(access.as_deref(), Some("owned" | "gamepass")) || bundle || base.is_some();
        let can_install = ctrl.implemented("start-install") && installability == "supported" && !is_installed && !is_queued && licensed;
        let can_open_store = id.len() == 12 && id.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit());
        let store_page = !licensed || installability != "supported";
        let label = if store_page {
            t.t("ui.store_page_9c667df")
        } else if is_installed {
            t.t("ui.installed_f8b32f4")
        } else if is_queued {
            t.t("ui.in_install_queue_7c818f2")
        } else if bundle {
            t.text_cs("Verify and install","Ověřit a instalovat")
        } else if base.is_some() {
            t.text_cs("Install base game","Instalovat základní hru")
        } else {
            t.t("ui.install_569ca49")
        };
        rows.push(crate::generated::CatalogCard {
            product_id: id.into(),
            title: product.text("title").unwrap_or("").into(),
            publisher: product.text("publisher").unwrap_or(id).into(),
            price: price_line.into(),
            support: if installability == "supported" { "PC".into() } else if installability == "unsupported" { t.t("ui.unsupported_5432465").to_uppercase().into() } else { Default::default() },
            support_tone: if installability == "supported" { "ok".into() } else { "warn".into() },
            art: image.clone().unwrap_or_default(),
            loaded: image.is_some(),
            action: label.into(),
            action_enabled: if store_page { can_open_store } else { can_install },
            install_action: !store_page,
            busy: false,
            verify: false,
            focus_id: 3100 + index as i32 + 10,
            action_id: 3400 + index as i32,
        });
    }
    // Wrap into typed rows of `columns` cards: Slint GridLayout does not wrap.
    let columns = ui.get_store_columns().max(1) as usize;
    let mut grouped: Vec<crate::generated::CatalogRow> = Vec::new();
    for (index, chunk) in rows.chunks(columns).enumerate() {
        let previous=ui.get_store_rows().row_data(index).map(|row|row.cards).unwrap_or_default();
        grouped.push(crate::generated::CatalogRow { index: index as i32, cards: sync_control_rows(previous,chunk.to_vec(),|a,b|
            a.product_id == b.product_id && a.install_action == b.install_action && a.verify == b.verify
                && a.focus_id == b.focus_id && a.action_id == b.action_id) });
    }
    ui.set_store_rows(sync_model(ui.get_store_rows(), grouped));
    // The bounded `store-access` read for the visible products is issued from
    // the controller tick, which owns the wire (paint is a pure apply step).
    // Store page content counters (actual window models, not test scaffolding).
    eprintln!(
        "[nexus-store] featured={} grid={} art_ready={}/{}",
        slint::Model::row_count(&ui.get_store_featured_ids()),
        slint::Model::row_count(&ui.get_store_rows()),
        {
            let art = ui.get_store_featured_art_loaded();
            (0..slint::Model::row_count(&art)).filter(|index| slint::Model::row_data(&art, *index).unwrap_or(false)).count()
        },
        slint::Model::row_count(&ui.get_store_featured_art_loaded()),
    );
    let _ = page;
}

fn controller_help(t: &crate::i18n::Lang, key: &str) -> String {
    if key == DUAL_SENSE {
        t.text_cs("Use SDL input if a DualSense is not detected in-game. Advanced haptics and adaptive triggers may be unavailable.",
            "Pokud hra nerozpozná DualSense, použij vstup přes SDL. Pokročilá haptika a adaptivní triggery nemusí fungovat.")
    } else {
        t.text_cs("Use SDL input if a DualShock 4 is not detected. Also applies to third-party dongles that identify as DualShock 4 (054c:09cc).",
            "Pokud hra nerozpozná DualShock 4, použij vstup přes SDL. Platí i pro adaptéry jiných výrobců, které se hlásí jako DualShock 4 (054c:09cc).")
    }
}

/// Overlays: menu, dialog, select picker.
fn paint_overlays(ctrl: &mut Controller, ui: &App) {
    let t = ctrl.lang().clone();
    match &ctrl.menu {
        Some(menu) => {
            let surface = if menu.social_owner.is_some() { "social" } else { "library" };
            let items = menu.items.iter().map(|item| item.row(surface,&menu.game_id)).collect();
            ui.set_menu_items(sync_control_rows(ui.get_menu_items(),items,|a,b| a.key == b.key));
            ui.set_menu_x(menu.x);
            ui.set_menu_y(menu.y);
            ui.set_menu_open(true);
        }
        None => ui.set_menu_open(false),
    }
    ui.set_dialog_game_settings(ctrl.game_settings.is_some());
    if let Some(draft) = &ctrl.game_settings {
        ui.set_game_settings_name(draft.title.clone().into());
        let cloud_disable_supported=ctrl.game_cloud_disable_supported(&draft.runtime);
        ui.set_game_settings_cloud_saves_label(t.text_cs("Disable cloud saves", "Vypnout ukládání do cloudu").into());
        ui.set_game_settings_cloud_saves_enabled(cloud_disable_supported || draft.cloud_saves_disabled);
        ui.set_game_settings_cloud_saves_detail(if cloud_disable_supported {
            t.text_cs("Applies to Xbox Game Saves from the next launch, not to the game's own cloud services.","Od příštího spuštění vypne synchronizaci přes Xbox Game Saves, ne vlastní cloud hry.")
        } else {String::new()}.into());
        ui.set_game_settings_cloud_saves_disabled(draft.cloud_saves_disabled);
        let tools = &draft.launch_tools;
        let previous = ui.get_game_settings_launch_tools();
        let controller_field = |key, focus_id, previous| {
            let options = ctrl.game_controller_options(key);
            let value = options.iter().find(|(_, _, selected)| *selected).map(|(_, label, _)| label.as_str().into()).unwrap_or_default();
            crate::generated::ControllerModeFieldData {
                key: key.into(), label: ctrl.controller_label(key).into(), help: controller_help(&t, key).into(), focus_id, value,
                options: sync_model(previous, options.into_iter().map(|(_, label, _)| label.into()).collect()),
            }
        };
        ui.set_game_settings_launch_tools(crate::generated::LaunchToolFields {
            general_tab: t.text("General").into(),
            tools_tab: t.t("ui.launch_tools_c1a69e7").into(),
            save_only: Default::default(),
            mango_hud_label: t.t("ui.enable_mangohud_dcae6c8").into(),
            gamescope_label: t.t("ui.run_in_gamescope_58f2d35").into(),
            gamescope_args_label: t.t("ui.gamescope_options_cb81326").into(),
            launch_options_label: t.t("ui.launch_options_5dfe538").into(),
            launch_options_help: t.text("NAME=value and wrappers before %command%, game arguments after it.").into(),
            dual_sense: controller_field(DUAL_SENSE, 5310, previous.dual_sense.options),
            dual_shock: controller_field(DUAL_SHOCK_4, 5311, previous.dual_shock.options),
            mango_hud: tools.mango_hud, gamescope: tools.gamescope,
            gamescope_args: tools.gamescope_args.clone().into(),
            launch_options: tools.launch_options.clone().into(),
        });
        let name = match draft.runtime.as_str() {
            "default" => t.t("runtime.family_standard_default"),
            "nexus" => "Standard".into(),
            "nexus-cachyos" => "CachyOS".into(),
            other => other.to_owned(),
        };
        let current_runtime_verified=ctrl.detail.runtime_ready==Some(true)&&ctrl.detail_runtime_current()
            &&ctrl.dialog.as_ref().is_some_and(|dialog|dialog.target==ctrl.detail.id)
            &&snapshot::game(ctrl.snapshot(),&ctrl.detail.id).is_some_and(|game|game.runtime.as_deref()==Some(draft.runtime.as_str()));
        let imported_runtime=ctrl.game_runtime_uses_import_origin();
        let runtime_label = if imported_runtime { name.clone() }
            else if ctrl.runtime_choices_loading() { t.text("Checking installed runtimes…") }
            else if draft.runtime != "default" && !current_runtime_verified && !snapshot::runtime_family_installed(ctrl.snapshot(), &draft.runtime) {
                t.t_values("runtime.unavailable", &[("name", &name)])
            } else { name };
        let mut runtime_options:Vec<slint::SharedString>=ctrl.game_runtime_options().into_iter().map(|(_,label,_)|label.into()).collect();
        if !runtime_options.iter().any(|label|label.as_str()==runtime_label){runtime_options.push(runtime_label.clone().into());}
        ui.set_game_settings_runtime_options(sync_model(ui.get_game_settings_runtime_options(),runtime_options));
        ui.set_game_settings_runtime(runtime_label.into());
        ui.set_game_settings_runtime_label(t.t("runtime.game_runtime").into());
        ui.set_game_settings_runtime_scanning(ctrl.runtime_choices_loading());
        ui.set_game_settings_runtime_hint(if imported_runtime {
            t.text_cs("This game keeps its imported runtime location and family.","Tato hra používá původní složku a variantu importovaného runtime.")
        } else {t.text("Install managed runtimes in Settings. Changing the family keeps the existing game prefix and saves.")}.into());
        ui.set_game_settings_name_label(t.t("ui.display_name_2b7f6a8").into());
        ui.set_game_settings_locale_label(t.t("ui.game_language_2334975").into());
        let scanning = draft.locale_loading();
        let locale = if scanning { t.text("Reading package languages…") }
            else if draft.locale.is_empty() { t.t("settings.system_language") }
            else { snapshot::game_locale_label(&draft.locale) };
        let mut locale_options:Vec<slint::SharedString>=ctrl.game_locale_options().into_iter().filter(|(key,_,_)|!key.starts_with(':')).map(|(_,label,_)|label.into()).collect();
        if !locale_options.iter().any(|label|label.as_str()==locale){locale_options.push(locale.clone().into());}
        ui.set_game_settings_locale_options(sync_model(ui.get_game_settings_locale_options(),locale_options));
        ui.set_game_settings_locale(locale.into());
        ui.set_game_settings_locale_scanning(scanning);
        ui.set_game_settings_locale_hint(t.text_cs("Choosing a language does not download language packs.", "Volba jazyka nestahuje jazykové balíčky.").into());
    }
    ui.set_dialog_report_editor(ctrl.diagnostic_editor_visible());
    ui.set_dialog_editor_key(ctrl.dialog.as_ref().filter(|d|d.kind=="diagnostic-report").map(|d|d.target.clone()).unwrap_or_default().into());
    ui.set_dialog_editor_note(t.text("Automatic redaction is best effort. Review and remove private details before sharing. Maximum 4 MiB.").into());
    ui.set_dialog_folder_label(if ctrl.diagnostic_folder_target().is_some() { t.text_cs("Show log folder", "Otevřít složku logu").into() } else { "".into() });
    ui.set_dialog_folder_enabled(ctrl.diagnostic_folder_available());
    let save_preview=ctrl.dialog.as_ref().is_some_and(|d|d.kind=="save-import-preview");
    ui.set_dialog_save_import_path(if save_preview {ctrl.save_import_path.as_str().into()}else{Default::default()});
    ui.set_dialog_save_import_destination(t.text_cs("DESTINATION IN NEXUS","CÍLOVÁ SLOŽKA V NEXUSU").into());
    ui.set_dialog_save_import_note(t.text_cs("Close the previous launcher and any games before importing. Linked folders outside the prefix stay in place.", "Před importem zavři předchozí launcher a všechny spuštěné hry. Odkazované složky mimo prefix zůstanou na svém místě.").into());
    let location_step=ctrl.dialog.as_ref().is_some_and(|d|d.kind=="package-location");
    let content_open=ctrl.dialog.as_ref().is_some_and(|d|matches!(d.kind.as_str(),"package-content"|"package-location"))&&ctrl.install_content_selection().is_some();
    match &ctrl.dialog {
        Some(dialog) => {
            ui.set_dialog_title(dialog.title.clone().into());
            let detail = if dialog.kind == "component-update-running" {
                ctrl.component_update_phase(&dialog.target).unwrap_or_else(|| dialog.detail.clone())
            } else if dialog.kind == "vc-running" {
                ctrl.vc_phase(&dialog.target).unwrap_or_else(|| dialog.detail.clone())
            } else if dialog.kind=="runtime-import-running"{
                ctrl.snapshot().child("runtimeImport").filter(|v|v.text("requestId")==Some(dialog.target.as_str())).and_then(|v|v.text("phase")).map(|p|t.text(p)).unwrap_or_else(||dialog.detail.clone())
            } else { dialog.detail.clone() };
            ui.set_dialog_detail(detail.into());
            ui.set_dialog_scroll_detail(matches!(dialog.kind.as_str(), "package-preview" | "component-update-preview" | "component-update-result" | "component-restart" | "backend-package-check" | "diagnostic-report" | "backend-diagnostics" | "runtime-import-confirm" | "runtime-import-result"));
            ui.set_dialog_log_style(matches!(dialog.kind.as_str(),"diagnostic-report"|"backend-diagnostics"));
            ui.set_dialog_cancel(dialog.cancel.clone().into());
            ui.set_dialog_confirm(dialog.confirm.clone().unwrap_or_else(|| t.t("ui.save_1509f56")).into());
            ui.set_dialog_danger(dialog.danger.clone().unwrap_or_default().into());
            ui.set_dialog_show_cancel(true);
            ui.set_dialog_show_confirm(dialog.confirm.is_some());
            ui.set_dialog_confirm_danger(dialog.kind=="delete-files-confirm");
            let deletion_checkbox=dialog.kind=="cancel-download" && dialog.danger.is_some();
            ui.set_dialog_delete_check_label(if deletion_checkbox {t.text_cs("Permanently delete this incomplete installation","Trvale smazat tuto neúplnou instalaci").into()}else{Default::default()});
            ui.set_dialog_delete_checked(deletion_checkbox&&ctrl.cancel_delete_checked);
            let download_cancel=dialog.kind=="cancel-download";
            let delete_hint=deletion_checkbox && ctrl.cancel_delete_needs_confirmation && !dialog.busy;
            ui.set_dialog_progress_note(if download_cancel && dialog.busy {
                if ctrl.cancel_download_deleting {t.text_cs("Stopping the download before deleting its files…","Zastavuji stahování před smazáním souborů…").into()}
                else {t.text_cs("Cancelling the download…","Ruším stahování…").into()}
            }else{Default::default()});
            ui.set_dialog_delete_hint(if delete_hint {t.text_cs("Tick the box to confirm permanent deletion.","Zaškrtni políčko pro potvrzení trvalého smazání.").into()}else{Default::default()});
            ui.set_dialog_show_danger(dialog.danger.is_some());
            let manual_import = dialog.kind == "import-path";
            ui.set_dialog_import_path(manual_import);
            ui.set_dialog_confirm_enabled(!dialog.busy && (dialog.kind!="diagnostic-report"||ctrl.diagnostic_report_content_valid()) && (!manual_import || ctrl.import_path_valid())
                && ctrl.game_settings.as_ref().is_none_or(|draft| !draft.title.trim().is_empty() && ctrl.companion_note.is_empty()));
            // A VC++ operation can be cancelled, not dismissed while its prefix is owned.
            ui.set_dialog_busy(if dialog.kind=="vc-running"{!ctrl.can_cancel_vc()}else if matches!(dialog.kind.as_str(),"steam-preparing"|"steam-running"){!ctrl.can_cancel_steam()}else if dialog.kind=="runtime-import-running"{!ctrl.can_cancel_runtime_import()}else if dialog.kind=="save-import-running"{!ctrl.can_cancel_save_import()}else{dialog.busy});
            ui.set_dialog_open(!content_open);
        }
        None => { ui.set_dialog_open(false); ui.set_dialog_import_path(false); }
    }
    ui.set_install_content_open(content_open);
    ui.set_install_location_step(location_step);
    if !content_open || !location_step { ui.set_install_library_dropdown_open(false); }
    if content_open && !location_step {
        let (plan,content,selected)=ctrl.install_content_selection().unwrap();
        let mut rows=Vec::new();
        let package_sizes=|row:&Json| {
            let download=package_bytes(row,"downloadBytes");
            let installed=package_bytes(row,"installBytes");
            let size=|bytes:Option<f64>|bytes.map(snapshot::size_text).unwrap_or_else(||t.text("Unavailable"));
            // A catalog size can describe only a descriptor, not the payload it references.
            if download.is_some() && installed.is_none() {
                format!("{}: {} · {}",t.text_cs("Store reports","Store uvádí"),size(download),t.text_cs("Total size unavailable","Celková velikost není k dispozici"))
            } else {
                format!("{}: {} · {}: {}",t.text("Download"),size(download),t.text("Installed"),size(installed))
            }
        };
        if let Some(base)=plan.items("choices").iter().find(|r|r.text("contentId")==Some(content)) {
            rows.push(crate::generated::InstallContentRow{content_id:content.into(),title:format!("{} ({})",base.text("title").unwrap_or("Base game"),t.text("Required")).into(),detail:package_sizes(base).into(),checked:true,enabled:false});
            for addon in base.items("addons") {
                let cid=addon.text("contentId").unwrap_or("");let checked=selected.iter().any(|s|s==cid);
                let enabled=addon.bool_or("installable",false)&&!cid.is_empty()&&(checked||selected.len()<32);
                let detail=if addon.bool_or("licenseOnly",false){t.text("No separate download. The game verifies this license.")}else{package_sizes(addon)};
                rows.push(crate::generated::InstallContentRow{content_id:cid.into(),title:addon.text("title").unwrap_or("Add-on").into(),detail:detail.into(),checked,enabled});
            }
        }
        let (total,known)=ctrl.install_space();
        let mut summary=if let Some(bytes)=total {format!("{}: {}",t.text("Estimated disk space"),snapshot::size_text(bytes))}
            else if known>0.0 {format!("{}: {}",t.text_cs("Minimum disk space","Minimální místo na disku"),snapshot::size_text(known))}
            else {t.text_cs("The Store did not report a package size.","Store neposkytl velikost balíku.")};
        summary.push_str(&format!("\n{}: {}",t.text("Selected add-ons"),selected.len()));
        let mut detail=t.text("The base game is required. Only add-ons with current Store access and a matching PC package can be selected.");
        if let Some(note)=plan.text("addonsUnavailable"){detail.push_str(&format!("\n{}",t.text(note)));}
        ui.set_dialog_detail(detail.into());ui.set_install_content_summary(summary.into());
        ui.set_install_content_items(sync_model(ui.get_install_content_items(),rows));
    }
    if content_open && location_step {
        let mut rows=Vec::new();
        let mut location_name=t.text_cs("Choose a library","Vyber knihovnu");
        let mut location_detail=String::new();
        if let Some((libraries,selected))=ctrl.install_library_selection(){
            for row in libraries.items("locations"){
                let id=row.text("id").unwrap_or("");
                let free=package_bytes(row,"availableBytes").map(snapshot::size_text).unwrap_or_else(||t.text("Unavailable"));
                let available=row.bool_or("available",false);
                let capacity=if available{format!("{}: {free}",t.text("Free space"))}else{t.text_cs("Offline","Nedostupná")};
                let title=t.text(row.text("name").unwrap_or("Game library"));
                let detail=format!("{}\n{capacity}",row.text("path").unwrap_or(""));
                if id==selected {location_name=title.clone();location_detail=detail.clone();}
                rows.push(crate::generated::InstallContentRow{content_id:id.into(),title:title.into(),detail:detail.into(),checked:id==selected,enabled:available});
            }
        }
        ui.set_install_content_items(sync_model(ui.get_install_content_items(),rows));
        ui.set_install_location_label(t.text("Game library").into());
        ui.set_install_location_name(location_name.into());
        ui.set_install_location_detail(location_detail.into());
        if !ui.get_dialog_show_confirm() {ui.set_dialog_confirm(t.t("ui.install_569ca49").into());}
        ui.set_install_content_summary(ctrl.dialog.as_ref().map(|d|d.detail.clone()).unwrap_or_default().into());
        ui.set_dialog_detail(t.text("Select a game library. Existing games and saves stay where they are.").into());
    }
    match &ctrl.picker {
        Some(picker) => {
            let options: Vec<crate::generated::MenuEntry> = picker
                .options
                .iter()
                .enumerate()
                .map(|(index, (key, label, checked))| crate::generated::MenuEntry {
                    key: key.clone().into(),
                    scope: picker.kind.as_str().into(),
                    label: label.clone().into(),
                    detail: Default::default(),
                    checked: *checked,
                    enabled: !key.starts_with(':') || (picker.kind=="diagnostic-game" && key==":none"),
                    focus_id: if key.starts_with(':') && picker.kind != "diagnostic-game" { 0 } else { 4100 + index as i32 },
                })
                .collect();
            if !ui.get_picker_open() {
                let initial = options.iter().find(|option| option.enabled && option.checked)
                    .or_else(|| options.iter().find(|option| option.enabled));
                ui.set_picker_focus_id(initial.map_or(4099, |option| option.focus_id));
            }
            ui.set_picker_title(picker.title.clone().into());
            ui.set_picker_options(sync_control_rows(ui.get_picker_options(),options,|a,b| a.scope == b.scope && a.key == b.key));
            ui.set_picker_cancel(t.t("ui.cancel_19766ed").into());
            ui.set_picker_open(true);
        }
        None => ui.set_picker_open(false),
    }
}

/// One Library card's artwork for the current account/market scope. A card
/// keeps its own previously ready texture while a changed preferred source
/// loads, and rows outside the viewport window only display artwork that is
/// already decoded, so they never queue offscreen fetches.
fn library_art(ctrl:&mut Controller,scope:&str,slot:&str,url:Option<&str>,visible:bool)->Option<slint::Image>{
    let key=url.filter(|url|!url.is_empty()).map(|url|format!("nexus-thumb:{url}"));
    if visible {ctrl.images().slot_art(slot,scope,key.as_deref(),true)} else {ctrl.images().slot_peek(slot,scope,key.as_deref())}
}

/// Library page (ui-inventory S-03). Views merge the installed snapshot games
/// with the account library page exactly like `AccountGames`.
fn paint_library(ctrl: &mut Controller, ui: &App, snapshot: &Json, games: &[GameVm], auth: &AuthVm) {
    if ctrl.page!="library" || ctrl.detail.open{return;}
    let t = ctrl.lang().clone();
    let state = ctrl.library.clone();
    // Artwork kept across a preferred-source change stays inside this account
    // and market, never a previous scope.
    let art_scope = format!(
        "{}\u{1}{}",
        SettingsVm::from_json(snapshot).market,
        auth.player.as_deref().or(auth.username.as_deref()).unwrap_or_default()
    );

    ui.set_library_title(t.t("ui.my_library_d931dba").into());
    ui.set_library_check_updates(t.t("ui.check_game_updates_11270a1").into());
    ui.set_library_stop_updates(if ctrl.game_update_stopping() { t.text("Stopping check…") } else { t.t("library.stop_update_check") }.into());
    ui.set_library_import_game(t.t("ui.import_game_692bcb8").into());
    ui.set_library_import_enabled(ctrl.can_import_game());
    ui.set_library_checking(ctrl.game_update_checking() || ctrl.game_update_stopping());
    ui.set_library_updates_enabled(ctrl.can_check_game_updates());
    ui.set_library_stop_updates_enabled(ctrl.can_stop_game_update_check());
    let kind_label = match state.kind.as_str() {
        "owned" => t.t("ui.owned_17b760c"),
        "gamepass" => t.t("ui.in_game_pass_69c8edf"),
        "other" => t.t("ui.other_access_542b2ae"),
        _ => t.t("ui.all_games_cf2bf15"),
    };
    let play_label = match state.play_state.as_str() {
        "installed" => t.t("ui.installed_f8b32f4"),
        "installable" => t.t("ui.ready_to_install_bda18b9"),
        _ => t.t("ui.all_states_f189411"),
    };
    let options=|kind:&str|ctrl.library_filter_options(kind).1.into_iter().map(|(_,label,_)|slint::SharedString::from(label)).collect();
    ui.set_library_access_options(sync_control_rows(ui.get_library_access_options(),options("library-access"),PartialEq::eq));
    ui.set_library_play_options(sync_control_rows(ui.get_library_play_options(),options("library-play"),PartialEq::eq));
    ui.set_library_sort_options(sync_control_rows(ui.get_library_sort_options(),options("library-sort"),PartialEq::eq));
    ui.set_library_access_label(t.t("ui.access_ec5ba0a").into());
    ui.set_library_access_value(kind_label.into());
    ui.set_library_play_label(t.t("ui.play_state_6f423d1").into());
    ui.set_library_play_value(play_label.into());
    ui.set_library_show_sort(state.kind == "gamepass");
    ui.set_library_sort_label(t.t("ui.sort_bec6903").into());
    ui.set_library_sort_value(if state.sort.as_deref() == Some("recent-gamepass") { t.t("ui.recently_added_to_game_pass_0c69d8c") } else { t.t("ui.default_order_f44484d") }.into());
    ui.set_library_search_label(t.t("ui.search_49c266b").into());
    ui.set_library_search_placeholder(t.t("ui.search_your_games_17caf33").into());
    ui.set_library_query(state.query.clone().into());
    ui.set_library_refresh_label(t.t("ui.refresh_library_c628c56").into());
    let available = ctrl.library_available();
    let current = ctrl.library_page_current();
    let deferred = current && state.refresh_after_install;
    ui.set_library_refresh_enabled(available && !state.loading && !deferred);
    ui.set_library_refresh_busy(state.loading);
    ui.set_library_busy(state.loading);
    ui.set_library_unavailable_note(
        if !available {
            if auth.running {
                t.t("ui.wait_for_sign_in_to_finish_621aaa0")
            } else if auth.stored == Some(false) {
                t.t("ui.sign_in_to_load_your_account_games_installed_gam_580df7e")
            } else {
                t.text("Account library is unavailable. Installed games remain available.")
            }
        } else if deferred {
            if ctrl.library_install_active() { t.text_cs("Library refresh pending until installation finishes.", "Knihovna se obnoví po dokončení instalace.") }
            else { t.text_cs("Library will refresh after you close the game.", "Knihovna se obnoví po ukončení hry.") }
        } else {
            String::new()
        }
        .into(),
    );
    ui.set_library_error(if current { state.error.clone().unwrap_or_default() } else { String::new() }.into());
    let page = state.page.as_deref().filter(|_| current);
    ui.set_library_skipped_note(
        page
            .map(|page| {
                let skipped = page.int("skippedEntitlements").unwrap_or(0) + page.int("excludedEntitlements").unwrap_or(0);
                if skipped > 0 { t.t("ui.some_license_records_could_not_be_verified_and_w_8d3b7e0") } else { String::new() }
            })
            .unwrap_or_default()
            .into(),
    );
    ui.set_library_license_note(Default::default());
    ui.set_library_gamepass_note(Default::default());
    ui.set_library_load_more(t.t("ui.load_more_games_e0e4528").into());
    ui.set_library_loading_games(t.t("ui.loading_games_578df84").into());
    ui.set_library_searching_games(t.t("ui.searching_all_library_games_69f22cc").into());
    ui.set_library_has_more(!deferred && state.play_state != "installed" && page.and_then(|page| page.text("cursor")).is_some());
    let query = state.query.trim().to_lowercase();
    let searching = ctrl.library_searching();
    ui.set_library_searching(searching);
    let page_width = ui.get_rendered_width();
    let content_width = page_width - if ui.get_narrow_sidebar() { 82.0 } else { 242.0 };
    let (inset, minimum) = if ui.get_narrow_page() { (18.0, 150.0) } else if page_width <= 1280.0 { (24.0, 160.0) } else { (38.0, 175.0) };
    let columns = ((content_width - 2.0 * inset + 13.0) / (minimum + 13.0)).floor().clamp(1.0, 8.0);
    ui.set_library_columns(columns as i32);
    let columns = columns as usize;

    // Rows: installed games filtered by access + title, then account products
    // filtered by play state; all filtered by the query (source AccountGames).
    let access_of = |game: &GameVm| -> Option<String> {
        let store = game.store_id.as_ref()?.to_uppercase();
        page?.child("accessByProductId")?.text(&store).map(str::to_string)
    };
    let mut installed: Vec<GameVm> = games
        .iter()
        .filter(|game| state.play_state != "installable")
        .filter(|game| state.kind == "all" || access_of(game).as_deref() == Some(state.kind.as_str()))
        .filter(|game| game.title.to_lowercase().contains(&query))
        .cloned()
        .collect();
    installed.sort_by(|left, right| left.title.to_lowercase().cmp(&right.title.to_lowercase()));
    let installed_keys: std::collections::HashSet<String> = games.iter()
        .flat_map(|game| [game.store_id.as_deref(), game.offer_product_id.as_deref()]).flatten().map(str::to_uppercase).collect();
    let products: Vec<&Json> = page
        .map(|page| {
            page.items("products")
                .iter()
                .filter(|product| {
                    let id = product.text("productId").unwrap_or("").to_uppercase();
                    let install_id = product.text("installProductId").unwrap_or("").to_uppercase();
                    !installed_keys.contains(&id) && (install_id.is_empty() || !installed_keys.contains(&install_id))
                })
                .filter(|product| crate::domain::util::library_product_matches_play_state(product.text("installability").unwrap_or(""), &state.play_state))
                .filter(|product| product.text("title").unwrap_or("").to_lowercase().contains(&query))
                .collect()
        })
        .unwrap_or_default();

    // Each card keeps its own source so artwork is requested only after the
    // final order (including the recent-gamepass ranking) is known.
    let mut cards: Vec<(GameCard, String, Option<String>)> = Vec::new();
    for (index, game) in installed.iter().enumerate() {
        let cover = ctrl.installed_cover(game, true).map(str::to_owned);
        let slot = format!("game:{}", game.id);
        let license = match access_of(game).as_deref() {
            Some("owned") => t.t("ui.owned_17b760c"),
            Some("gamepass") => t.t("ui.game_pass_5c83b40"),
            Some("other") => t.t("ui.other_access_542b2ae"),
            _ => t.t("ui.local_installation_e5d8322"),
        };
        let (status, tone) = match game.install_state.as_str() {
            "staged" => (t.text_cs("Installed, launch unavailable", "Nainstalováno, spuštění není dostupné"), "amber"),
            "incomplete" => (t.t("ui.incomplete_75f33cd"), "amber"),
            "imported" => (t.t("ui.imported_321f179"), "grey"),
            _ => {
                let status = snapshot.child("gameUpdates").and_then(|updates| updates.child(&game.id));
                match status {
                    Some(update) if update.flag("checking") == Some(true) => (t.t("ui.checking_ec963ff"), "grey"),
                    Some(update) if update.text("error").is_some() => (t.text("Update check failed"), "amber"),
                    Some(update) if update.flag("available") == Some(true) => (t.t("ui.update_available_ff8b555"), "green"),
                    Some(update) if update.flag("available") == Some(false) && update.text("latestVersion").is_some() => {
                        (format!("{} {}", t.t("ui.up_to_date_0aa8a28"), update.string("latestVersion")), "green")
                    }
                    _ => (t.t("ui.installed_f8b32f4"), "green"),
                }
            }
        };
        let publisher = game.publisher.clone().unwrap_or_else(|| t.t("ui.local_installation_e5d8322"));
        cards.push((card_row(&game.id, &game.title, &publisher, &license, None, game.is_local_cover(), &status, tone, 2300 + index as i32, 2500 + index as i32), slot, cover));
    }
    for (index, product) in products.iter().enumerate() {
        let id = product.text("productId").unwrap_or("");
        let slot = format!("product:{id}");
        let title = product.text("title").unwrap_or("");
        let publisher = product.text("publisher").unwrap_or(id).to_string();
        let access = match product.text("access") {
            Some("owned") => t.t("ui.owned_17b760c"),
            Some("bundle") => t.text_cs("Owned bundle","Koupený balík"),
            Some("gamepass") => t.t("ui.game_pass_5c83b40"),
            _ => t.t("ui.other_access_542b2ae"),
        };
        let installable = product.text("installability") == Some("supported");
        let queued = snapshot::product_install_queued(snapshot, id, product.text("installProductId"));
        let preparing = ctrl.install_preview_pending(id);
        let unsupported = product.text("installability") == Some("unsupported");
        let label = if unsupported { t.t("ui.store_page_9c667df") }
            else if queued { t.t("ui.in_install_queue_7c818f2") }
            else if preparing { t.t("ui.preparing_5d1fa38") }
            else if !installable {t.text_cs("Check support","Ověřit podporu")}
            else if product.text("access")==Some("bundle") {t.text_cs("Verify and install","Ověřit a instalovat")}
            else { t.t("ui.install_569ca49") };
        let can_install = available && ctrl.library_can_preview_package(product);
        let mut row = card_row(id, title, &publisher, &access, None, false, &label, "", 2700 + index as i32, 0);
        row.product = true;
        row.badge = if installable { "PC".into() } else if unsupported { t.t("ui.unsupported_5432465").to_uppercase().into() } else { Default::default() };
        row.badge_tone = if installable { "ok".into() } else { "warn".into() };
        row.action = label.into();
        row.action_enabled = can_install || (unsupported && crate::core_entitlements::product_id(id));
        row.busy = preparing && !queued;
        row.action_id = 2900 + index as i32;
        cards.push((row, slot, product.text("posterUrl").map(str::to_owned)));
    }
    // Electron ranks the combined grid, not only the uninstalled products.
    // Stable sorting keeps its default relative order for unranked cards.
    if state.kind == "gamepass" && state.sort.as_deref() == Some("recent-gamepass") {
        if let Some(page) = page {
            let ranks: std::collections::HashMap<_, _> = page.items("recentProductIds").iter().enumerate()
                .filter_map(|(index, id)| id.as_str().map(|id| (id.to_ascii_uppercase(), index)))
                .collect();
            let installed_ids: std::collections::HashMap<_, _> = installed.iter()
                .filter_map(|game| game.store_id.as_ref().map(|id| (game.id.as_str(), id.to_ascii_uppercase())))
                .collect();
            cards.sort_by_cached_key(|entry| {
                let row=&entry.0;
                (if row.product { ranks.get(&row.key.as_str().to_ascii_uppercase()).copied() }
                else { installed_ids.get(row.key.as_str()).and_then(|id| ranks.get(id)).copied() }).unwrap_or(usize::MAX)
            });
        }
    }
    // Artwork follows the final order, so the viewport window covers exactly the
    // rows on screen in every sort mode and offscreen rows queue nothing.
    for (index, (row, slot, source)) in cards.iter_mut().enumerate() {
        let visible = ctrl.library_art_visible(index / columns);
        let image = library_art(ctrl, &art_scope, slot.as_str(), source.as_deref(), visible);
        row.loaded = image.is_some();
        row.art = image.unwrap_or_default();
    }
    let rows: Vec<GameCard> = cards.into_iter().map(|(row, _, _)| row).collect();
    let mut grouped: Vec<crate::generated::LibraryRow> = Vec::new();
    for (index, chunk) in rows.chunks(columns).enumerate() {
        let previous=ui.get_library_rows().row_data(index).map(|row|row.cards).unwrap_or_default();
        grouped.push(crate::generated::LibraryRow { index: index as i32, cards: sync_control_rows(previous,chunk.to_vec(),same_game_controls) });
    }
    ui.set_library_rows(sync_model(ui.get_library_rows(), grouped));
    let row_count = installed.len() + products.len();
    ui.set_library_empty_note(
        if row_count == 0 && available && !state.loading && !searching && state.error.is_none() {
            if page.and_then(|page| page.text("cursor")).is_some() && state.play_state != "installed" {
                t.t("ui.no_games_match_these_filters_in_the_loaded_resul_10d7834")
            } else {
                t.t("ui.no_games_match_these_filters_e0e0d54")
            }
        } else {
            String::new()
        }
        .into(),
    );
    ui.set_library_selected_game(state.selected.clone().unwrap_or_default().into());
}
