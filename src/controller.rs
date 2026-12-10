#[path="controller_surface_cache.rs"]mod surface_cache_controller;
#[path="controller_warm_home.rs"]mod warm_home_controller;
#[path="controller_retained_log.rs"]mod retained_controller;
#[path="controller_notifications.rs"]mod notification_controller;
#[path="controller_overlay.rs"]mod overlay_controller;
#[path="controller_relationship.rs"]mod relationship_controller;
#[path="controller_people.rs"]pub(crate) mod people_controller;
#[path="controller_chat_window.rs"]mod chat_window_controller;
#[path="controller_game_invites.rs"]mod game_invite_controller;
#[path="controller_invite_picker.rs"]mod runtime_invite_controller;
#[path="controller_party_invitation.rs"]mod party_invitation_controller;
// UI controller and presenter: one Rust state object owns the typed view
// models, the semantic-intent mapping to preload method names/args, and the
// focus/layer model. Pages never call the wire directly.

#[path="controller_input.rs"]
mod native_input;
pub(crate) use native_input::UiInput;
use std::collections::HashMap;

use serde_json::{json, Value};

use crate::domain::json::{Fields, Json};
use crate::domain::snapshot::{self, AuthVm, BackendVm, SettingsVm};
use crate::domain::wire::{BACKEND_FOLDER,DOWNLOAD_FOLDER, EXPORT_APPLICATION_SHORTCUT, EXPORT_DESKTOP_SHORTCUT, EXPORT_DETAIL_SHORTCUT, EXPORT_FOLDER_SHORTCUT, EXPORT_STEAM_SHORTCUT, GAME_FOLDER, RUNTIME_FOLDER, SAVE_FOLDER};
use crate::game_tools::{ControllerMode, DUAL_SENSE, DUAL_SHOCK_4};
use crate::i18n::Lang;
use crate::wire::{self, Ready, Wire};
use crate::generated::App;

/// One interactive control's window rectangle, published by the UI.
#[derive(Clone, Debug, Default)]
pub struct FocusRectDto {
    pub generation:i32,
    pub id: i32,
    pub layer: i32,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub enabled: bool,
}

fn ui_rects_ready(rects: &[FocusRectDto]) -> bool {
    !rects.is_empty()
}

/// Truthful error text: an unimplemented channel keeps its typed wording, any
/// other error is the companion's own message (localized only if it is a
/// launcher-owned English string).
fn text_or(lang: &Lang, code: &str, message: &str) -> String {
    if code == "UNSUPPORTED" {
        return format!("Operation not implemented yet");
    }
    lang.text(message)
}

struct HomeRuntime {
    key: Vec<Option<Json>>,
    readiness_request: Option<String>,
    options_request: Option<String>,
    ready: Option<bool>,
    vc_blocks_play: bool,
    cloud_components_verified: bool,
}

struct HomeArtwork {
    product_id: String,
    market: String,
    request: Option<String>,
    details: Option<Json>,
    retry: bool,
    retried: bool,
}

struct RecentArtwork {
    title_id: u32,
    market: String,
    request: Option<String>,
    attempts: u8,
    retry_at: Option<std::time::Instant>,
    hero: Option<String>,
    product_id: Option<String>,
}

fn recent_title_id(game: &snapshot::GameVm) -> Option<u32> {
    game.id.strip_prefix("xbox-recent:")?.parse().ok().filter(|id| *id > 0)
}

struct PackageScope {
    product: String,
    market: String,
    identity: String,
    retry: Option<String>,
    plan: Json,
    library: String,
    content: String,
    addons: Vec<String>,
}

#[cfg(test)]
mod install_flow_tests {
    use super::*;
    #[test]
    fn install_ui_feature_keeps_content_and_location_across_exactly_two_steps(){
        let base="12345678-1234-abcd-9876-123456789abc";let addon="22345678-1234-abcd-9876-123456789abc";
        let mut data=json!({"choices":[{"contentId":base,"title":"Fixture base","downloadBytes":100,"installBytes":200,"addons":[{"contentId":addon,"title":"Fixture add-on","installable":true,"downloadBytes":10,"installBytes":20},{"contentId":"license-only","installable":false}]}],"gameLibraries":{"locations":[{"id":"default","name":"Fixture primary","path":"/fixture/primary","available":true,"availableBytes":1000},{"id":"second","name":"Fixture second","path":"/fixture/second","available":true,"availableBytes":50},{"id":"offline","path":"/fixture/offline","available":false,"availableBytes":10000}]}});
        let mut ctrl=Controller::new(Lang::new("en"));
        ctrl.package_scope=Some(PackageScope{product:"AAA000000001".into(),market:"CZ".into(),identity:"fixture".into(),retry:None,plan:Json::from_value(&data),library:"default".into(),content:base.into(),addons:Vec::new()});
        ctrl.show_package_preview(base,"Fixture base","Windows.Desktop · MSIXVC");
        ctrl.toggle_install_addon(addon);ctrl.toggle_install_addon("license-only");ctrl.toggle_install_addon(base);
        assert_eq!(ctrl.install_space(),(Some(330.0),330.0));
        assert_eq!(ctrl.package_scope.as_ref().unwrap().addons,vec![addon]);
        ctrl.choose_install_library();assert!(ctrl.picker.is_none());
        assert_eq!(ctrl.dialog.as_ref().unwrap().kind,"package-location");assert!(ctrl.dialog.as_ref().unwrap().confirm.is_some());
        assert!(ctrl.dialog.as_ref().unwrap().detail.is_empty(),"capacity summary belongs on step one, not the location selector");
        ctrl.select_install_library("second");assert!(ctrl.dialog.as_ref().unwrap().confirm.is_none());
        assert_eq!(ctrl.dialog.as_ref().unwrap().detail,"Not enough free space in this library.");
        ctrl.select_install_library("offline");assert_eq!(ctrl.package_scope.as_ref().unwrap().library,"second");
        assert!(ctrl.back_to_install_content());assert_eq!(ctrl.dialog.as_ref().unwrap().kind,"package-content");
        assert_eq!(ctrl.package_scope.as_ref().unwrap().addons,vec![addon]);
        ctrl.choose_install_library();assert_eq!(ctrl.package_scope.as_ref().unwrap().library,"second");assert!(ctrl.dialog.as_ref().unwrap().confirm.is_none());
        ctrl.select_install_library("default");assert!(ctrl.dialog.as_ref().unwrap().confirm.is_some());
        assert_ne!(ctrl.dialog.as_ref().unwrap().confirm.as_deref(),Some("Add to queue"));
        ctrl.snapshot=Json::from_value(&json!({"gameOperation":{"kind":"launch","status":"running"}}));
        ctrl.select_install_library("default");
        assert_eq!(ctrl.dialog.as_ref().unwrap().confirm.as_deref(),Some("Add to queue"));
        assert!(ctrl.dialog.as_ref().unwrap().detail.contains("This can download while you play"));
        assert_eq!(ctrl.package_scope.as_ref().unwrap().addons,vec![addon]);
        data["choices"][0]["addons"][0]["installBytes"]=serde_json::Value::Null;
        ctrl.package_scope.as_mut().unwrap().plan=Json::from_value(&data);
        assert_eq!(ctrl.install_space(),(None,310.0));
    }
    #[test]
    fn home_catalog_install_requires_current_account_evidence_but_can_preview_unknown_packages(){
        let mut ctrl=Controller::new(Lang::new("en"));let id="AAA000000001";
        ctrl.implemented=vec!["account-library".into(),"install-plan".into(),"start-install".into()];
        ctrl.snapshot=Json::from_value(&json!({"auth":{"stored":true,"running":false,"username":"fixture"},"credentialStore":{"provider":"portable"},"settings":{"market":"CZ"},"downloads":[]}));
        ctrl.store.featured=Some(Json::from_value(&json!({"products":[{"productId":id,"installability":"unknown","includedWith":"Game Pass"}]})));
        ctrl.detail=DetailState{open:true,kind:"catalog".into(),product_id:id.into(),back_to:"home".into(),..Default::default()};
        assert!(!ctrl.can_install_detail(),"A marketing badge is not a licence");
        let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()as u64;
        let proof=|account:&str,expiry:u64|Json::from_value(&json!({"account":account,"configuredMarket":"CZ","expiresAtMs":expiry,"accessByProductId":{(id):"gamepass"}}));
        ctrl.store_access=Some(proof("fixture",now+60000));assert!(ctrl.can_install_detail(),"Home must allow the same verified package preview as Library");
        ctrl.store_access=Some(proof("other",now+60000));assert!(!ctrl.can_install_detail());ctrl.store_access=Some(proof("fixture",now-1));assert!(!ctrl.can_install_detail());
    }
    #[test]
    fn flight_sim_standard_detail_targets_only_the_verified_base() {
        let mut c=Controller::new(Lang::new("en"));let offer="9P2VGCTBMM52";let base="9P38D19T7LRV";
        c.implemented=vec!["account-library".into(),"install-plan".into(),"start-install".into()];
        c.snapshot=Json::from_value(&json!({"auth":{"stored":true,"running":false,"username":"fixture"},"credentialStore":{"provider":"portable"},"settings":{"market":"DE"},"downloads":[]}));
        c.store.featured=Some(Json::from_value(&json!({"products":[{"productId":offer,"installability":"supported","includedWith":"Xbox Game Pass","installProductId":base}]})));
        c.detail=DetailState{open:true,kind:"catalog".into(),product_id:offer.into(),back_to:"store".into(),..Default::default()};
        assert!(!c.can_install_detail());
        let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let rights=|account:&str,market:&str,at:u64|Some(Json::from_value(&json!({"account":account,"configuredMarket":market,"expiresAtMs":at,"accessByProductId":{},"subscriptionBaseByOffer":{(offer):base}})));
        for bad in [rights("other","DE",now+60_000),rights("fixture","CZ",now+60_000),rights("fixture","DE",now-1)] {
            c.store_access=bad;assert!(!c.can_install_detail());
        }
        c.store_access=rights("fixture","DE",now+60_000);assert!(c.can_install_detail());
        assert_eq!(c.detail_install_product(),base);assert_eq!(c.product_access(offer),None);
        c.snapshot.set("downloads",Some(Json::from_value(&json!([{"id":"fixture","productId":base,"status":"queued"}]))));
        assert!(c.detail_install_queued());assert!(!c.can_install_detail());
    }
    #[test]
    fn metro_bundle_store_option_requires_scoped_core_proof_and_is_not_direct_access() {
        let mut ctrl=Controller::new(Lang::new("en"));let id="9NM5W1TDNQZ3";
        ctrl.implemented=vec!["account-library".into(),"install-plan".into(),"start-install".into()];
        ctrl.snapshot=Json::from_value(&json!({"auth":{"stored":true,"running":false,"username":"fixture"},"credentialStore":{"provider":"portable"},"settings":{"market":"PL"},"downloads":[]}));
        ctrl.store.featured=Some(Json::from_value(&json!({"products":[{"productId":id,"installability":"supported","bundleParents":["9PLCPC32SWLZ"]}]})));
        ctrl.detail=DetailState{open:true,kind:"catalog".into(),product_id:id.into(),back_to:"store".into(),..Default::default()};
        assert!(!ctrl.can_install_detail());
        let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let proof=|account:&str,market:&str,expiry:u64|Some(Json::from_value(&json!({"account":account,"configuredMarket":market,"expiresAtMs":expiry,"accessByProductId":{},"bundleInstallByProductId":{(id):true}})));
        ctrl.store_access=proof("fixture","PL",now+60_000);assert!(ctrl.can_install_detail());assert!(ctrl.detail_bundle_install());assert_eq!(ctrl.product_access(id),None);
        for bad in [proof("other","PL",now+60_000),proof("fixture","US",now+60_000),proof("fixture","PL",now-1)] {
            ctrl.store_access=bad;assert!(!ctrl.can_install_detail());
        }
    }
    #[test]
    fn desktop_game_choices_share_pad_values_and_reject_headers_unknown_or_busy_selection(){
        let mut ctrl=Controller::new(Lang::new("en"));
        ctrl.game_settings=Some(GameSettingsDraft{title:"Fixture".into(),locale:"sr-Latn-RS".into(),runtime:"default".into(),runtime_at_open:"default".into(),cloud_saves_disabled:false,cloud_saves_disabled_at_open:false,launch_tools:Default::default(),tools_at_open:Default::default(),package_locales:vec!["cs-CZ".into()],locale_request:None,save_request:None});
        let locale=ctrl.game_locale_options();let system=locale.iter().find(|(key,_,_)|key.is_empty()).unwrap();
        assert_eq!(ctrl.game_setting_key_for_label("game-locale",&system.1),Some(String::new()));
        let custom=locale.iter().find(|(key,_,_)|key=="sr-Latn-RS").unwrap();assert!(custom.2);
        assert_eq!(ctrl.game_setting_key_for_label("game-locale",&custom.1),Some("sr-Latn-RS".into()));
        let header=locale.iter().find(|(key,_,_)|key.starts_with(':')).unwrap();assert_eq!(ctrl.game_setting_key_for_label("game-locale",&header.1),None);
        assert_eq!(ctrl.game_setting_key_for_label("game-runtime","CachyOS"),None);
        let standard=ctrl.game_runtime_options();assert_eq!(ctrl.game_setting_key_for_label("game-runtime",&standard[0].1),Some("default".into()));
        assert_eq!(ctrl.game_setting_key_for_label("game-locale","not a real choice"),None);
        ctrl.game_settings.as_mut().unwrap().save_request=Some("pending".into());assert_eq!(ctrl.game_setting_key_for_label("game-runtime",&standard[0].1),None);
    }
}

pub(crate) fn package_bytes(value: &Json, field: &str) -> Option<f64> {
    value.number(field).filter(|value| value.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(value))
}

pub struct Controller {
    lang: Lang,
    language_preference: String,
    snapshot: Json,
    has_snapshot: bool,
    requested_snapshot: bool,
    startup_account_until: Option<std::time::Instant>,
    images: crate::images::Artwork,
    // Live local state that outlives a page switch (source keeps App mounted).
    pub page: String,
    pub(crate) queue_updates: bool,
    pub search: String,
    pub submitted_search: String,
    pub search_open: bool,
    pub(crate) global_suggestions:Option<Json>,
    pub(crate) global_suggest_after:Option<std::time::Instant>,
    global_suggest_request:Option<(String,String)>,
    pub social_open: bool,
    pub(crate) expanded_profile: bool,
    pop_chats: chat_window_controller::Windows,
    guide: Option<overlay_controller::Guide>,
    guide_problem: Option<overlay_controller::GuideProblem>,
    pub(crate) guide_shortcut: crate::platform::guide_shortcut::Shortcut,
    pub(crate) guide_display: crate::native_overlay::DisplayProbe,
    game_notices: overlay_controller::GameNotices,
    achievement_notices: overlay_controller::AchievementNotices,
    pub notifications_open: bool,
    pub notifications:crate::notifications::State,
    pub toast: Option<(String, String)>,
    pub toast_seq: u64,
    toast_until: Option<std::time::Instant>,
    pub implemented: Vec<String>,
    pub companion_note: String,
    // Request bookkeeping: host id -> semantic label used by the caller.
    pending: HashMap<String, String>,
    pub pending_kind: HashMap<String, String>,
    game_folder_query: Option<(String, String, &'static str)>,
    retained_log:retained_controller::State,
    game_folder_result: Option<(std::sync::mpsc::Receiver<Result<(), String>>, &'static str)>,
    pub snapshot_pending: bool,
    pub initial_pending: bool,
    backend_bootstrap_pending: bool,
    activity_cache: Vec<(ActivityKey,std::time::Instant,Json)>,
    home_feed_requests: [Option<(String,Option<String>)>;2],
    home_feed_next: [Option<std::time::Instant>;2],
    shelf_windows: [(usize,usize);2],
    pending_labels: HashMap<String, String>,
    pub home_gamepass: Value,
    pub recent_collection_open:bool,
    // Library page state (source keeps App mounted, so filters survive paging).
    pub library: LibraryState,
    library_request: Option<String>,
    package_request: Option<(String, String, String, Option<String>, (String, Option<(String, String)>))>,
    package_scope: Option<PackageScope>,
    component_update_plan: Option<Json>,
    pub(crate) component_restart_requested: bool,
    component_update_retry: Option<String>,
    offline_permissions: OfflinePermissionsUi,
    update_preview_request: Option<(String, String, String)>,
    vc_confirmation: Option<Vec<Option<Json>>>,
    diagnostic_export: Option<(String, String, String)>,
    diagnostic_folder_scope: Option<(String,String,String)>,
    diagnostics_game: Option<String>,
    diagnostic_chooser: Option<(u64,String,String)>,
    update_confirmation: Option<(String, String, std::time::Instant)>,
    pub store: StoreState,
    store_access: Option<Json>,
    store_access_attempt: Option<(Vec<String>, String, std::time::Instant)>,
    pub gamepass: GamepassState,
    pub settings: SettingsDraft,
    pub expanded_download: Option<String>,
    cancel_download_request: Option<String>,
    cancel_download_scope: Option<[String; 8]>,
    cancel_options_request: Option<String>,
    cancel_delete_review: Option<(String,String,String)>,
    cancel_dismiss_review: Option<(String,String,String)>,
    pub(crate) cancel_delete_checked: bool,
    pub(crate) cancel_delete_needs_confirmation: bool,
    pub(crate) cancel_download_deleting: bool,
    remove_game_request: Option<(String, String)>,
    remove_preview_request: Option<(String, String, String)>,
    remove_delete_review: Option<(String, String)>,
    pub detail: DetailState,
    pub(crate) detail_cloud:crate::detail_cloud::History,
    home_runtime: Option<HomeRuntime>,
    home_art: Vec<HomeArtwork>,
    home_art_retry_at: Option<std::time::Instant>,
    library_art_rows: (usize, usize),
    recent_art: Vec<RecentArtwork>,
    home_history: Option<(String, Json)>,
    local_ui_profile: Option<std::path::PathBuf>,
    home_history_request: Option<(String, String)>,
    home_history_next: Option<std::time::Instant>,
    pub manage_menu_open: bool,
    pub manage_menu_anchor:(f32,f32),
    pub gallery: Option<usize>,
    pub social: SocialState,
    pub(crate) party_reads: PartyReads,
    superseded_party_commands: std::collections::HashSet<String>,
    party_recipients: party_invitation_controller::Recipients,
    game_invites: game_invite_controller::IncomingInvites,
    chat_invite_mailbox: game_invite_controller::ChatMailbox,
    runtime_invites: runtime_invite_controller::RuntimeInvitePicker,
    pub content: ContentState,
    pub wizard_saving: bool,
    pub sending: bool,
    pub artwork_ready: usize,
    pub snapshot_retry_at: Option<std::time::Instant>,
    pub snapshot_attempts: u32,
    /// Set while a text field owns the controller/keyboard session.
    pub text_entry_active: bool,
    /// Focus geometry queue (filled by the UI on layout change, flushed after
    /// paint) and the live registry the controller navigates over.
    pub geometry: crate::focus::GeometryQueue,
    pub registry: crate::focus::Registry,
    /// Bumped on every paint so a new generation invalidates stale ids.
    pub paint_generation: u64,
    focus_scope:String,
    focus_view_ids:std::collections::HashSet<i32>,
    focus_front_ids:std::collections::HashSet<i32>,
    focus_stack:Vec<(String,native_input::pad_navigation::Address)>,
    focus_layout:native_input::pad_navigation::Layout,
    focus_restore:Option<native_input::pad_navigation::Address>,
    focus_page_memory:HashMap<String,native_input::pad_navigation::Address>,
    focus_reveal_pending:bool,
    focus_missing:Option<(i32,std::time::Instant)>,
    last_viewport:(f32,f32),
    pub focused: i32,
    pub scroll_y: f32,
    pub scroll_height: f32,
    pub pad_mode: bool,
    steam_launch_context:Option<crate::steam_context::Steam>,
    steam_choice:Option<(String,String)>,
    runtime_chooser:Option<(u64,String,Option<String>)>,
    runtime_import_choice:Option<(String,String,String)>,
    shortcut_launch_results:HashMap<String,Option<bool>>,
    pub pad_capability: crate::platform::pad::PadCapability,
    pub tray_capability: crate::platform::tray::TrayCapability,
    /// One UI-owned chooser at a time. Unrelated native replies cannot consume it.
    pending_chooser: Option<(u64, ChooserPurpose)>,
    import_path: String,
    pub viewport_height: f32,
    pub paint_count: u32,
    pub menu: Option<MenuState>,
    pub dialog: Option<DialogState>,
    save_import_checked: bool,
    save_import_offer: Option<Value>,
    pub(crate) save_import_path: String,
    pub game_settings: Option<GameSettingsDraft>,
    pub picker: Option<PickerState>,
    browser_chooser: Option<(crate::platform::browser_chooser::Chooser,Vec<Value>)>,
    signin_after_browser:Option<(String,Vec<Value>)>,
    saved_list_attempted:bool,
    saved_players_read: SavedPlayersRead,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChooserPurpose {
    AddGameLibrary,
    InstallRoot,
    WizardInstallRoot,
    RuntimeRoot,
    WinePath,
    ImportGame,
    ImportBackend,
    DiagnosticReport,
    NativeRuntimeRoot,
    RuntimeImportStandard,
    RuntimeImportCachyos,
}

#[derive(Default)]
struct OfflinePermissionsUi {
    scope:Option<String>,
    attempted:bool,
    request:Option<String>,
    result:Option<Value>,
    error:Option<String>,
}

#[derive(Default)]
enum SavedPlayersRead {
    #[default]
    Idle,
    Pending(String),
    Checked(Option<Json>),
}

/// Source `StorePage` state: one visible feed at a time (search results or the
/// featured landing continued by the browse collection).
#[derive(Clone, Debug, Default)]
pub struct StoreState {
    pub featured: Option<Json>,
    pub featured_loading: bool,
    pub featured_error: Option<String>,
    pub browse: Option<Json>,
    pub browse_loading: bool,
    pub browse_error: Option<String>,
    pub search: Option<Json>,
    pub searching: bool,
    pub search_error: Option<String>,
    pub search_query: String,
    pub generation: u64,
    pub selected: Option<String>,
}

/// An open context/manage menu (source `GameContextMenu`).
#[derive(Clone, Debug)]
pub struct MenuState {
    pub game_id: String,
    pub social_owner: Option<(String, Option<String>, Option<String>)>,
    pub x: f32,
    pub y: f32,
    pub items: Vec<MenuItemSpec>,
}

#[derive(Clone, Debug)]
pub struct MenuItemSpec {
    pub action: String,
    pub label: String,
    pub enabled: bool,
    pub danger: bool,
    pub focus_id: i32,
}

impl MenuItemSpec {
    fn key(&self, surface: &str, target: &str) -> String {
        json!([surface,target,self.action]).to_string()
    }

    pub(crate) fn row(&self, surface: &str, target: &str) -> crate::generated::MenuItem {
        crate::generated::MenuItem {
            key:self.key(surface,target).into(), label:self.label.as_str().into(),
            enabled:self.enabled, danger:self.danger, focus_id:self.focus_id,
        }
    }
}

/// An open modal (source `Confirmation`, remove, cancel-download, ...).
#[derive(Clone, Debug)]
pub struct DialogState {
    pub kind: String,
    pub target: String,
    pub title: String,
    pub detail: String,
    pub cancel: String,
    pub confirm: Option<String>,
    pub danger: Option<String>,
    pub busy: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchToolsDraft {
    dual_sense: ControllerMode,
    dual_shock_4: ControllerMode,
    pub mango_hud: bool,
    pub gamescope: bool,
    pub gamescope_args: String,
    pub launch_options: String,
}

impl LaunchToolsDraft {
    fn from_game(game: &Json) -> Self {
        let Some(tools) = game.child("launchTools") else { return Self::default() };
        let mode = |key| {
            if tools.flag(key) == Some(true) { ControllerMode::Enabled }
            else { tools.text(key).and_then(ControllerMode::from_key).unwrap_or_default() }
        };
        Self {
            dual_sense: mode(DUAL_SENSE),
            dual_shock_4: mode(DUAL_SHOCK_4),
            mango_hud: tools.flag("mangoHud") == Some(true),
            gamescope: tools.flag("gamescope") == Some(true),
            gamescope_args: tools.string("gamescopeArgs"),
            launch_options: tools.string("launchOptions"),
        }
    }

    fn patch(&self) -> Value {
        let mut patch = json!({"mangoHud": self.mango_hud, "gamescope": self.gamescope,
            "gamescopeArgs": self.gamescope_args, "launchOptions": self.launch_options});
        for (key, mode) in [(DUAL_SENSE, self.dual_sense), (DUAL_SHOCK_4, self.dual_shock_4)] {
            if let Some(value) = mode.saved_value() { patch[key] = value; }
        }
        patch
    }
}

#[derive(Clone, Debug)]
pub struct GameSettingsDraft {
    pub title: String,
    pub locale: String,
    pub runtime: String,
    runtime_at_open: String,
    pub cloud_saves_disabled:bool,
    cloud_saves_disabled_at_open:bool,
    pub launch_tools: LaunchToolsDraft,
    tools_at_open: LaunchToolsDraft,
    pub package_locales: Vec<String>,
    locale_request: Option<String>,
    save_request: Option<String>,
}

impl GameSettingsDraft {
    pub fn locale_loading(&self) -> bool { self.locale_request.is_some() }
}

/// Home "Recently added in Game Pass" shelf (renderer/HomeGamePass.tsx).
/// `idle` is the honest state before any request; an empty shelf is only
/// claimed after a successful reply.
#[derive(Clone, Debug, Default)]
pub struct GamepassState {
    pub phase: GamepassPhase,
    pub shelf: Option<Json>,
    pub error: Option<String>,
    pub requested: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GamepassPhase {
    #[default]
    Idle,
    Loading,
    Rows,
    Empty,
    Error,
    Stale,
}

/// Source `settings-draft.ts`: the visible form, reconciled against incoming
/// settings so a remote snapshot change does not clobber unsaved edits.
#[derive(Clone, Debug, Default)]
pub struct SettingsDraft {
    pub install_root: String,
    pub market: String,
    pub parallel_downloads: String,
    pub wine_path: String,
    pub runtime_root: String,
    pub shader_cache: String,
    pub download_limit: String,
    pub verbose_logs: bool,
    pub interface_language: String,
    pub interface_scale: u16,
    pub initialized: bool,
}

impl SettingsDraft {
    fn from_settings(settings: &SettingsVm) -> SettingsDraft {
        SettingsDraft {
            install_root: settings.install_root.clone(),
            market: settings.market.clone(),
            parallel_downloads: settings.parallel_downloads.to_string(),
            wine_path: settings.wine_path.clone(),
            runtime_root: settings.runtime_root.clone(),
            shader_cache: format!("{}", settings.shader_cache_limit_gib),
            download_limit: format!("{}", settings.download_limit_mib),
            verbose_logs: settings.verbose_logs,
            interface_language: settings.interface_language.clone(),
            interface_scale: settings.interface_scale,
            initialized: true,
        }
    }
}

/// DLC / content dialog state (source `GameContentDialog`).
#[derive(Clone, Debug, Default)]
pub struct ContentState {
    pub open: bool,
    request: Option<String>,
    pub waiting_for_transfer: bool,
    pub game_id: String,
    // Queue history identifies which add-on to review, not what may be installed.
    pub retry: Option<(String, String)>,
    pub plan: Option<Json>,
    pub loading: bool,
    pub error: Option<String>,
    pub pending: Option<String>,
}

/// Xbox social surface state (renderer/XboxSocial.tsx). Friends/inbox are push
/// and poll data from the core; every action goes through a preload channel.
#[derive(Clone, Debug, Default)]
pub struct SocialState {
    pub tab: String,
    pub choosing_chat: bool,
    pub identity: Option<String>,
    pub initialized: bool,
    pub poll_after: Option<std::time::Instant>,
    pub friends: Option<Json>,
    pub inbox: Option<Json>,
    pub conversation: Option<Json>,
    pub selected: Option<String>,
    pub draft: String,
    pub chat_problem: Option<String>,
    pub conversation_request: Option<(String,String)>,
    pub profile_request: Option<(String,String)>,
    pub profile: Option<Json>,
    pub profile_target: String,
    pub profile_games: Option<Json>,
    profile_owner: Option<String>,
    pub profile_details_request: Option<(String,String)>,
    pub profile_failed: bool,
    pub profile_games_failed: bool,
    pub(crate) relationship: relationship_controller::Pane,
    pub profile_games_request: Option<(String,String)>,
    pub send_request: Option<(String,String,String)>,
    pub search: String,
    pub search_after: Option<std::time::Instant>,
    pub people_request: Option<(String,String)>,
    pub people: Option<Json>,
    pub(crate) lists: people_controller::People,
    pub loading: bool,
    pub problem: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PartyReads {
    pub(crate) active: Option<u64>,
    pub(crate) existing: Vec<String>,
    pub(crate) invites: Option<Json>,
    pub(crate) failed: [bool; 2],
    requests: [Option<String>; 2],
    next: Option<std::time::Instant>,
}

impl PartyReads {
    pub(crate) fn loading(&self) -> bool { self.requests.iter().any(Option::is_some) }
}

impl SocialState {
    fn select_profile(&mut self, peer: &str) {
        self.tab = "profile".into();
        self.profile_target = peer.into();
        self.profile = None;
        self.profile_request = None;
        self.profile_details_request = None;
        self.profile_owner = None;
        self.profile_games = None;
        self.profile_games_request = None;
        self.profile_failed = false;
        self.profile_games_failed = false;
        self.selected = None;
    }
}

/// Open detail page (source `GameDetails` / `CatalogGameDetails`). Two
/// identities are kept apart exactly like the source: the *metadata* target
/// (public Store id for a catalog product) and the *account* target used for
/// activity/achievements.
#[derive(Clone, Debug, Default)]
pub struct DetailState {
    pub open: bool,
    /// "game" (installed) or "catalog" (Store product).
    pub kind: String,
    pub id: String,
    pub product_id: String,
    pub metadata: Option<Json>,
    pub metadata_loading: bool,
    metadata_request: Option<String>,
    pub activity: Option<Json>,
    pub activity_loading: bool,
    activity_request: Option<String>,
    activity_key: Option<ActivityKey>,
    xbox_auto_read: bool,
    xbox_reload: bool,
    pub achievements: Option<Json>,
    pub achievements_loading: bool,
    achievements_request: Option<String>,
    pub achievements_open: bool,
    pub achievements_filter: String,
    pub achievements_revealed: Vec<String>,
    pub error: Option<String>,
    pub about_expanded: bool,
    pub cloud_expanded:bool,
    pub back_to: String,
    runtime_key: Vec<Option<Json>>,
    runtime_ready_request: Option<String>,
    launch_options_request: Option<String>,
    pub runtime_ready: Option<bool>,
    pub runtime_problem: Option<String>,
    pub launch_options: Option<Json>,
    /// Artwork URLs already requested for this detail.
    pub art: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct ActivityKey {
    owner: String,
    market: String,
    target: String,
    installed: Option<[Option<Json>; 6]>,
}

impl DetailState {
    fn close(&mut self) {
        *self = DetailState::default();
    }
}

#[derive(Clone, Debug)]
pub struct PickerState {
    pub kind: String,
    pub title: String,
    pub options: Vec<(String, String, bool)>,
}

/// Source `LibraryFilters` + `AccountGames` result state.
#[derive(Clone, Debug)]
pub struct LibraryState {
    pub kind: String,
    pub play_state: String,
    pub sort: Option<String>,
    pub query: String,
    search_after: Option<std::time::Instant>,
    cursor_recovered: bool,
    pub page: Option<std::rc::Rc<Json>>,
    pub loaded_identity: String,
    pub loading: bool,
    pub refresh_after_install: bool,
    pub error: Option<String>,
    pub selected: Option<String>,
    /// A page request may be in flight; its generation guards late answers.
    pub generation: u64,
}

impl LibraryState {
    fn new() -> LibraryState {
        LibraryState {
            kind: "all".into(),
            play_state: "all".into(),
            sort: None,
            query: String::new(),
            search_after: None,
            cursor_recovered: false,
            page: None,
            loaded_identity: String::new(),
            loading: false,
            refresh_after_install: false,
            error: None,
            selected: None,
            generation: 0,
        }
    }
}

impl Controller {
    pub fn new(lang: Lang) -> Controller {
        Controller {
            lang,
            language_preference: "system".to_string(),
            snapshot: snapshot::empty(),
            has_snapshot: false,
            requested_snapshot: false,
            startup_account_until: None,
            images: crate::images::Artwork::new(),
            page: "home".to_string(),
            queue_updates: false,
            search: String::new(),
            submitted_search: String::new(),
            search_open: false,
            global_suggestions:None,global_suggest_after:None,global_suggest_request:None,
            social_open: false,
            expanded_profile: false,
            pop_chats: Default::default(),
            guide: None,
            guide_problem: None,
            guide_shortcut: Default::default(),
            guide_display: Default::default(),
            game_notices: Default::default(),
            achievement_notices: Default::default(),
            notifications_open: false,
            notifications:Default::default(),
            toast: None,
            toast_seq: 0,
            toast_until: None,
            implemented: Vec::new(),
            companion_note: String::new(),
            pending: HashMap::new(),
            pending_kind: HashMap::new(),
            game_folder_query: None,
            game_folder_result: None,
            retained_log:Default::default(),
            snapshot_pending: false,
            initial_pending: false,
            backend_bootstrap_pending: false,
            activity_cache: Vec::new(),
            home_feed_requests: [None,None],
            home_feed_next:[None,None],
            shelf_windows:[(0,7);2],
            pending_labels: HashMap::new(),
            home_gamepass: Value::Null,
            recent_collection_open:false,
            library: LibraryState::new(),
            library_request: None,
            package_request: None,
            package_scope: None,
            component_update_plan: None,
            component_restart_requested: false,
            component_update_retry: None,
            offline_permissions: OfflinePermissionsUi::default(),
            update_preview_request: None,
            vc_confirmation: None,
            diagnostic_export: None,
            diagnostic_folder_scope: None,
            diagnostics_game: None,
            diagnostic_chooser: None,
            update_confirmation: None,
            store: StoreState { featured_loading: false, ..StoreState::default() },
            store_access: None,
            store_access_attempt: None,
            gamepass: GamepassState::default(),
            settings: SettingsDraft::default(),
            expanded_download: None,
            cancel_download_request: None,
            cancel_download_scope: None,
            cancel_options_request: None,
            cancel_delete_review: None,
            cancel_dismiss_review: None,
            cancel_delete_checked: false,
            cancel_delete_needs_confirmation: false,
            cancel_download_deleting: false,
            remove_game_request: None,
            remove_preview_request: None,
            remove_delete_review: None,
            detail: DetailState::default(),
            detail_cloud:Default::default(),
            home_runtime: None,
            home_art: Vec::new(),
            home_art_retry_at: None,
            library_art_rows: (0, 3),
            recent_art: Vec::new(),
            home_history: None,
            local_ui_profile: None,
            home_history_request: None,
            home_history_next: None,
            manage_menu_open: false,
            manage_menu_anchor:(8.0,8.0),
            gallery: None,
            social: SocialState::default(),
            party_reads: PartyReads::default(),
            superseded_party_commands: Default::default(),
            party_recipients: Default::default(),
            game_invites: Default::default(),
            chat_invite_mailbox: Default::default(),
            runtime_invites: Default::default(),
            content: ContentState::default(),
            wizard_saving: false,
            sending: false,
            artwork_ready: 0,
            snapshot_retry_at: None,
            snapshot_attempts: 0,
            text_entry_active: false,
            geometry: crate::focus::GeometryQueue::new(),
            registry: crate::focus::Registry::new(),
            paint_generation: 0,
            focus_scope:String::new(),
            focus_view_ids:Default::default(),
            focus_front_ids:Default::default(),
            focus_stack:Vec::new(),
             focus_layout:Default::default(),
             focus_restore:None,
             focus_page_memory:HashMap::new(),
             focus_reveal_pending:false,
             focus_missing:None,
            last_viewport:(0.0,0.0),
            focused: 0,
            scroll_y: 0.0,
            scroll_height: 0.0,
            pad_mode: false,
            steam_launch_context:None,
            steam_choice:None,
            runtime_chooser:None,
            runtime_import_choice:None,
            shortcut_launch_results:HashMap::new(),
            pad_capability: crate::platform::pad::PadCapability::NoDevice,
            tray_capability: crate::platform::tray::TrayCapability::NoBus,
            pending_chooser: None,
            import_path: String::new(),
            viewport_height: 0.0,
            paint_count: 0,
            menu: None,
            dialog: None,
            save_import_checked: false,
            save_import_offer: None,
            save_import_path: String::new(),
            game_settings: None,
            picker: None,
            browser_chooser: None,
            signin_after_browser:None,
            saved_list_attempted:false,
            saved_players_read: SavedPlayersRead::Idle,
        }
    }

    // ------------------------------------------------------------ lifecycle

    pub fn boot(&self, ui: &App) {
        ui.set_booting(true);
        ui.set_boot_label(self.lang.t("ui.loading_nexus_2e92cfd").into());
        ui.set_close_label(self.lang.t("ui.close_7d9eb7a").into());
        use slint::ComponentHandle;
        { use slint::ComponentHandle as _; ui.global::<crate::generated::Focus>() }.set_pad(false);
    }

    pub fn set_connection(&mut self, ui: &App, state: crate::domain::connection::Connection) {
        self.companion_note = match state {
            crate::domain::connection::Connection::Connecting => self.lang.t("ui.loading_nexus_2e92cfd"),
            crate::domain::connection::Connection::Rejected => "The private companion handshake was rejected; see the host log.".to_string(),
            crate::domain::connection::Connection::Ready => String::new(),
            crate::domain::connection::Connection::Closed => "The private companion is not running. Launcher operations are unavailable.".to_string(),
        };
        if !matches!(state, crate::domain::connection::Connection::Ready) {
            self.party_reads = PartyReads::default();
            self.startup_account_until = None;
            ui.set_booting(matches!(state, crate::domain::connection::Connection::Connecting) && !self.has_snapshot);
            if let Some(dialog) = self.dialog.as_mut().filter(|d| d.kind == "import-path" && d.busy) {
                dialog.busy = false;
                dialog.target.clear();
                dialog.detail = self.lang.text("The launcher companion disconnected. The import result is unknown.");
            }
        }
        self.paint(ui);
    }

    pub fn initial(&mut self, ui: &App, wire: &Wire) {
        if std::mem::take(&mut self.backend_bootstrap_pending) {
            let backend_ready = !self.snapshot.child("credentialStore").is_some_and(|v|v.text("reason")==Some("AUTH_BACKEND_UNAVAILABLE"));
            // Resolve the local account before optional component/runtime checks.
            if backend_ready && self.implemented("account-refresh")
                && self.send(ui,wire,"account-refresh",Vec::new(),"account-refresh").is_err() {
                self.finish_startup_account(ui);
            }
            if backend_ready && (self.page == "settings" || !SettingsVm::from_json(&self.snapshot).first_run_completed) {
                self.check_local_provider(ui, wire);
            }
            if self.implemented("component-updates-plan") && !self.component_update_check_pending() {
                let _=self.send(ui,wire,"component-updates-plan",Vec::new(),"startup-components");
            }
            if backend_ready && self.implemented("backend-refresh") { let _ = self.send(ui, wire, "backend-refresh", Vec::new(), "backend-refresh"); }
            if self.snapshot.child("runtime").and_then(|r| r.child("variants")).is_none() {
                self.refresh_settings_runtimes(ui, wire);
            }
        }
        self.refresh_detail_runtime(ui, wire);
        self.refresh_home_history(ui, wire);
        self.refresh_home_runtime(ui, wire);
        self.refresh_home_art(ui, wire);
        if self.page == "home" && self.has_snapshot {
            self.gamepass_load(ui, wire, false);
            self.store_load_featured(ui,wire,false);
        }
        if self.page == "store" {
            self.store_load_featured(ui, wire, false);
        }
        self.ensure_library(ui, wire);
    }

    pub fn companion_ready(&mut self, ui: &App, ready: Ready) {
        self.companion_note.clear();
        self.implemented = ready.implemented_methods;
        if ready.mode == "demo" {
            ui.set_boot_label(self.lang.t("ui.loading_nexus_2e92cfd").into());
        }
        ui.set_booting(true);
    }

    pub fn companion_rejected(&mut self, ui: &App, problem: &str) {
        self.companion_note = format!("Companion handshake rejected: {problem}");
        ui.set_booting(false);
        self.paint(ui);
    }

    /// The OS confirmed the companion process exited. Reported with its real
    /// status: a failed/non-zero exit is not a clean success.
    pub fn companion_exit(&mut self, ui: &App, success: bool, code: Option<i32>) {
        self.game_invites=Default::default();
        self.runtime_invites=Default::default();
        self.party_reads = PartyReads::default();
        if self.picker.as_ref().is_some_and(|p|p.kind.starts_with(runtime_invite_controller::PICKER_PREFIX)){self.picker=None;}
        self.companion_note = if success {
            "The private companion exited.".to_string()
        } else if code == Some(crate::domain::connection::PROFILE_BUSY_EXIT) && !self.has_snapshot {
            let message = self.lang.text("This isolated profile is already open in another launcher.");
            self.toast(ui, "error", &message);
            message
        } else {
            format!("The private companion failed (exit code {}).", code.map(|code| code.to_string()).unwrap_or_else(|| "unknown".into()))
        };
        self.paint(ui);
    }

    pub fn companion_closed(&mut self, ui: &App, problem: &str) {
        self.detail_cloud=Default::default();
        self.detail.cloud_expanded=false;
        self.game_invites=Default::default();
        self.runtime_invites=Default::default();
        self.party_reads = PartyReads::default();
        if self.picker.as_ref().is_some_and(|p|p.kind.starts_with(runtime_invite_controller::PICKER_PREFIX)){self.picker=None;}
        if !problem.is_empty() {
            self.companion_note = format!("Companion channel fault: {problem}");
        }
        ui.set_booting(false);
        self.paint(ui);
    }

    pub fn request_snapshot(&mut self, ui: &App, wire: &Wire) {
        if self.requested_snapshot {
            return;
        }
        self.requested_snapshot = true;
        let _ = self.send(ui, wire, "get-snapshot", Vec::new(), "snapshot");
    }

    pub fn frame(&mut self, ui: &App, wire: &Wire) {
        if self.startup_account_until.is_some_and(|until| std::time::Instant::now() >= until) {
            self.finish_startup_account(ui);
            self.paint(ui);
        }
        self.poll_retained_folder(ui);
        if self.can_offer_save_import()
            && self.dialog.is_none() && self.picker.is_none() && !self.detail.open && !ui.get_booting() {
            if let Some(offer)=self.save_import_offer.take() {
                self.show_save_import(ui,&offer);
            } else if !self.save_import_checked {
                // A failed or interrupted import can be offered again next time Nexus opens.
                self.save_import_checked = true;
                let _ = self.send(ui,wire,crate::core_save_import::PREVIEW,vec![json!(true)],"save-import-auto");
            }
        }
        if self.page=="home" && !self.detail.open && !ui.get_booting() {
            let columns=ui.get_home_shelf_columns().clamp(1,24) as usize;
            let windows=[(ui.get_home_picks_first().max(0) as usize,columns),(ui.get_home_pass_first().max(0) as usize,columns)];
            if self.shelf_windows!=windows {self.shelf_windows=windows;self.paint(ui);}
        }

        // Reflow on the UI thread after resize, never inside a layout callback.
        let viewport=(ui.get_rendered_width(),ui.get_rendered_height());
        if viewport!=self.last_viewport&&viewport.0>0.0&&viewport.1>0.0{self.last_viewport=viewport;self.paint(ui);}
        if let Some(outcome)=self.browser_chooser.as_mut().and_then(|(chooser,_)|chooser.poll()) {
            let (_,args)=self.browser_chooser.take().unwrap();
            match outcome {
                Ok(Some(id)) => self.save_signin_browser(ui,wire,&id,args),
                Ok(None) => (),
                Err(reason) => self.toast(ui,"error",&self.lang.text(reason)),
            }
            self.paint(ui);
        }
        if self.saved_management_visible() && !self.saved_list_attempted && !self.account_busy()
            && SettingsVm::from_json(&self.snapshot).multi_account_enabled
            && AuthVm::from_json(&self.snapshot).stored.is_some()
            && AuthVm::from_json(&self.snapshot).saved_accounts_enabled.is_none() {
            self.saved_list_attempted=true;
            let _=self.send(ui,wire,crate::core_saved_accounts::READ,Vec::new(),"saved-account-list");
        }
        if matches!(self.saved_players_read, SavedPlayersRead::Idle)
            && self.saved_player_management() && !self.account_busy() {
            self.saved_players_read = match self.send(ui, wire, crate::core_saved_players::READ, Vec::new(), "saved-players-list") {
                Ok(id) => SavedPlayersRead::Pending(id),
                Err(reason) => {
                    self.toast(ui, "error", &self.lang.text(&reason));
                    SavedPlayersRead::Checked(None)
                }
            };
            self.paint(ui);
        }
        if self.page=="settings" && !self.offline_permissions.attempted {self.check_offline_permissions(ui,wire);}
        use std::sync::mpsc::TryRecvError;
        let Some((reply, method)) = &self.game_folder_result else { return };
        let outcome = match reply.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("The folder opener stopped before answering.".into()),
            Ok(outcome) => outcome,
        };
        let success = match *method {
            DOWNLOAD_FOLDER=>self.lang.text("Download folder opened."),
            RUNTIME_FOLDER=>self.lang.text_cs("Runtime folder opened.","Složka runtime otevřena."),
            BACKEND_FOLDER=>self.lang.text_cs("Backend folder opened.","Složka backendu otevřena."),
            SAVE_FOLDER=>self.lang.text_cs("The Proton folder for local saves was opened.","Otevřena složka Proton s místními savy."),
            _=>self.lang.text("Game folder opened."),
        };
        self.game_folder_result = None;
        match outcome {
            Ok(()) => self.toast(ui, "success", &success),
            Err(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
        }
        self.paint(ui);
    }

    // -------------------------------------------------------------- requests

    pub fn implemented(&self, method: &str) -> bool {
        self.implemented.iter().any(|entry| entry == method)
    }

    pub fn account_busy(&self) -> bool {
        AuthVm::from_json(&self.snapshot).running || self.browser_chooser.is_some()
            || self.pending.values().any(|method| matches!(method.as_str(), "login" | crate::core_logout::METHOD | "account-refresh" | "set-signin-browser" | crate::core_saved_accounts::READ))
            || self.pending.values().any(|method| crate::core_saved_players::METHODS.contains(&method.as_str()))
            || self.saved_management_busy()
    }

    fn can_offer_save_import(&self) -> bool {
        self.implemented(crate::core_save_import::PREVIEW) && self.companion_note.is_empty() && !self.account_busy()
            && self.has_snapshot && !self.wizard_active() && self.snapshot.flag("saveImportOfferDismissed") != Some(true)
            && !self.pending.values().any(|m|matches!(m.as_str(),crate::core_save_import::PREVIEW|crate::core_save_import::APPLY))
    }
    pub(crate) fn show_save_import(&mut self, ui: &App, result: &Value) -> bool {
        let Some(token)=result["review"].as_str().filter(|token|!token.is_empty()&&result["gameCount"].as_u64().unwrap_or(0)>0) else {return false;};
        let Some(path)=result["destination"].as_str().filter(|p|!p.is_empty()) else {return false;};
        self.save_import_path=std::env::var("HOME").ok().and_then(|home|path.strip_prefix(&format!("{home}/")).map(|p|format!("~/{p}/")))
            .unwrap_or_else(||format!("{path}/"));
        let mut detail=self.lang.text_cs("Copy saved game data to Nexus? Your original saves stay as a backup. Installed games stay where they are and accounts are not imported.","Zkopírovat uložená herní data do Nexusu? Původní savy zůstanou jako záloha. Stažené hry se nepřesunou a účty se neimportují.");
        if let Some(skipped)=result["skipped"].as_u64().filter(|n|*n>0) {
            detail.push_str(&format!("\n{} {skipped}",self.lang.text_cs("Entries that could not be verified:","Neověřené položky:")));
        }
        self.dialog=Some(DialogState{kind:"save-import-preview".into(),target:token.into(),title:self.lang.text_cs("Saved data from your previous launcher","Uložená data z předchozího launcheru"),detail,
            cancel:self.lang.text_cs("Not now","Teď ne"),confirm:Some(self.lang.text_cs("Import","Importovat")),danger:None,busy:false});
        self.paint(ui);
        true
    }

    fn wizard_active(&self)->bool {self.has_snapshot && !SettingsVm::from_json(&self.snapshot).first_run_completed}
    pub(crate) fn wizard_can_edit(&self)->bool {
        self.wizard_active() && self.companion_note.is_empty() && !self.wizard_saving && self.pending_chooser.is_none()
            && (self.implemented(crate::domain::wire::FINISH_LOCAL_SETUP) || self.implemented("update-settings"))
    }
    pub(crate) fn wizard_can_finish(&self)->bool {
        self.wizard_can_edit() && !self.account_busy() && crate::platform::chooser::valid_path(&self.settings.install_root)
    }
    fn offline_permissions_owner(&self)->Option<&str> {
        if self.page!="settings" || !self.has_snapshot || !self.companion_note.is_empty()
            || self.wizard_active() || !self.implemented(crate::core_offline_status::READ) {return None;}
        let auth=self.snapshot.child("auth")?;
        // Saved-account management temporarily marks auth busy even when the
        // same Store remains active. Keep its verified status, but the action
        // buttons still use account_busy and cannot issue another request.
        if auth.flag("stored")!=Some(true) || (auth.flag("running")==Some(true)
            && auth.text("action")!=Some(crate::core_saved_accounts::READ)) {return None;}
        auth.text("username").filter(|name|!name.is_empty() && name.len()<=128 && !name.chars().any(char::is_control))
    }
    fn sync_offline_permissions(&mut self) {
        let owner=self.offline_permissions_owner();
        if owner!=self.offline_permissions.scope.as_deref() {
            self.offline_permissions=OfflinePermissionsUi{scope:owner.map(str::to_owned),..Default::default()};
            if self.dialog.as_ref().is_some_and(|dialog|dialog.kind=="offline-confirm") {self.dialog=None;}
        }
    }
    pub(crate) fn offline_permissions_visible(&self)->bool {self.offline_permissions_owner().is_some()}
    pub(crate) fn offline_permissions_busy(&self)->bool {
        self.pending.values().any(|method|matches!(method.as_str(),crate::core_offline_status::READ|crate::core_offline_status::SET))
    }
    pub(crate) fn offline_permissions_can_check(&self)->bool {
        self.offline_permissions_visible() && !self.offline_permissions_busy() && !self.account_busy()
    }
    fn offline_change_args(&self)->Option<(bool,&str)> {
        if !self.implemented(crate::core_offline_status::SET) || !self.offline_permissions_can_check() {return None;}
        let (status,error)=self.offline_permissions_info();
        let status=status.filter(|_|error.is_none())?;
        let enabled=!status["enabled"].as_bool()?;
        let token=status["confirmationToken"].as_str().filter(|t|t.len()==32 && t.bytes().all(|b|b.is_ascii_hexdigit()))?;
        crate::core_offline_status::may_change(status,enabled).then_some((enabled,token))
    }
    pub(crate) fn offline_permissions_can_change(&self)->bool {self.offline_change_args().is_some()}
    fn confirm_offline_permissions(&mut self,ui:&App,enable:bool) {
        self.sync_offline_permissions();
        let Some((desired,token))=self.offline_change_args() else {return;};
        if desired!=enable || self.dialog.is_some() {return;}
        let status=self.offline_permissions.result.as_ref().unwrap();
        let limit=match (status["maxToggles"].as_u64().filter(|n|*n>0),status["periodDays"].as_u64().filter(|n|*n>0&&*n!=365)) {
            (Some(count),Some(days))=>self.lang.t_values("offline.limit_days_other",&[("count",&count.to_string()),("days",&days.to_string())]),
            (Some(count),_)=>self.lang.t_values("offline.limit_year_other",&[("count",&count.to_string())]),
            _=>self.lang.t("offline.limit_unknown"),
        };
        let after=match status["remainingToggles"].as_u64() {
            Some(1)=>self.lang.t("offline.last_change"),
            Some(n) if n>1=>self.lang.t_values("offline.changes_left_other",&[("count",&(n-1).to_string())]),
            _=>String::new(),
        };
        let detail=if enable {self.lang.t("offline.enable_message")} else {
            self.lang.text("Games on this device will need a connection to start. Its cached offline access will be revoked.")
        };
        self.dialog=Some(DialogState{kind:"offline-confirm".into(),target:token.into(),
            title:self.lang.t(if enable {"offline.enable_title"} else {"offline.disable_title"}),
            detail:format!("{detail} {limit} {after}").trim_end().into(),cancel:self.lang.text("Cancel"),
            confirm:Some(self.lang.t(if enable {"offline.turn_on"}else{"offline.turn_off"})),danger:None,busy:false});
        self.paint(ui);
    }
    pub(crate) fn offline_permissions_info(&self)->(Option<&Value>,Option<&str>) {
        if self.offline_permissions_owner().is_none() || self.offline_permissions_owner()!=self.offline_permissions.scope.as_deref() {return (None,None);}
        (self.offline_permissions.result.as_ref(),self.offline_permissions.error.as_deref())
    }
    fn check_offline_permissions(&mut self,ui:&App,wire:&Wire) {
        self.sync_offline_permissions();
        if !self.offline_permissions_can_check() {return;}
        self.offline_permissions.attempted=true;
        self.offline_permissions.error=None;
        match self.send(ui,wire,crate::core_offline_status::READ,Vec::new(),"offline-permission-status") {
            Ok(id)=>self.offline_permissions.request=Some(id),
            Err(reason)=>self.offline_permissions.error=Some(reason),
        }
        self.paint(ui);
    }
    pub(crate) fn saved_management_visible(&self)->bool {
        self.page=="settings" && self.has_snapshot && !self.wizard_active() && self.companion_note.is_empty()
            && self.implemented(crate::core_saved_accounts::READ) && self.implemented("update-settings")
    }
    pub(crate) fn saved_management_open(&self)->bool {
        self.saved_management_visible() && SettingsVm::from_json(&self.snapshot).multi_account_enabled
            && AuthVm::from_json(&self.snapshot).saved_accounts_enabled==Some(true)
    }
    pub(crate) fn saved_management_busy(&self)->bool {
        self.pending_labels.values().any(|label|matches!(label.as_str(),"account-management"|"saved-account-list"|"saved-account-use"|"saved-account-forget"))
    }
    pub(crate) fn saved_actions_enabled(&self)->bool {
        self.saved_management_open() && !self.account_busy() && AuthVm::from_json(&self.snapshot).stored.is_some()
    }
    fn saved_player_management_confirmed(snapshot: &Json) -> bool {
        snapshot.flag("savedPlayersSupported") == Some(true)
            && snapshot.child("settings").is_some_and(|settings| settings.flag("firstRunCompleted") == Some(true)
                && settings.flag(crate::core_saved_accounts::KEY) == Some(true))
            && snapshot.child("auth").is_some_and(|auth| auth.flag("savedAccountsEnabled") == Some(true)
                && auth.flag("stored").is_some())
    }
    pub(crate) fn saved_player_management(&self) -> bool {
        self.saved_management_open() && self.implemented(crate::core_saved_players::READ)
            && Self::saved_player_management_confirmed(&self.snapshot)
    }
    pub(crate) fn saved_players(&self) -> Option<&Json> {
        if !self.saved_player_management() {return None;}
        let SavedPlayersRead::Checked(Some(checked)) = &self.saved_players_read else {return None;};
        let auth=self.snapshot.child("auth")?;
        let status=auth.child("savedPlayers")?;
        let scope=json!(status.text("scope"));
        let vm=AuthVm::from_json(&self.snapshot);
        // A snapshot can still carry the previous opening's list. Use it only
        // after Core has confirmed the exact metadata for this opening/scope.
        (status == checked && status.flag("enabled") == Some(true) && crate::core_saved_players::valid_scope(&scope).is_some()
            && status.text("store")==vm.username.as_deref() && status.text("active")==vm.player.as_deref()).then_some(status)
    }
    fn saved_player_args(&self, method:&str, target:&str) -> Option<Vec<Value>> {
        if self.account_busy() || !self.implemented(method)
            || !matches!(method, crate::core_saved_players::USE | crate::core_saved_players::FORGET) {return None;}
        let status=self.saved_players()?;
        let scope=json!(status.text("scope")?);
        let name=json!(target);
        crate::core_saved_accounts::license_account(&name)?;
        (status.text("active") != Some(target) && status.items("accounts").iter().any(|row| row.as_str() == Some(target)))
            .then_some(vec![name, scope])
    }
    fn confirm_saved_player(&mut self,ui:&App,method:&str,target:&str) {
        if self.dialog.is_some() {return;}
        let Some(args)=self.saved_player_args(method,target) else {return;};
        let forgetting=method==crate::core_saved_players::FORGET;
        let title=if forgetting {self.lang.text_cs("Forget this player","Zapomenout hráče")} else {self.lang.text_cs("Switch Xbox player","Přepnout Xbox hráče")};
        let detail=if forgetting {
            self.lang.text_cs("Remove this saved sign-in from this device. Existing saves and the Store account stay unchanged.","Odstraní uložené přihlášení z tohoto zařízení. Savy a Store účet se nezmění.")
        } else {
            self.lang.text_cs("This changes the Xbox profile for play, achievements and cloud saves. The Store account and licenses stay unchanged.","Změní Xbox profil pro hraní, achievementy a cloudové savy. Store účet a licence se nezmění.")
        };
        self.dialog=Some(DialogState{kind:if forgetting {"saved-player-forget"}else{"saved-player-use"}.into(),target:Value::Array(args).to_string(),
            title:title.clone(),detail:format!("{target}\n\n{detail}"),cancel:self.lang.text("Cancel"),confirm:Some(title),danger:None,busy:false});
        self.paint(ui);
    }
    fn saved_mutation_args(&self,method:&str,target:&str)->Option<Vec<Value>> {
        if !self.saved_actions_enabled() || !self.implemented(method) {return None;}
        let auth=AuthVm::from_json(&self.snapshot);
        let name=json!(target);crate::core_saved_accounts::name(&name)?;
        if !auth.saved.iter().any(|account|account==target) || (method==crate::core_saved_accounts::USE && auth.username.as_deref()==Some(target)) {return None;}
        let store=if auth.stored==Some(true) {Some(auth.username?)} else {None};
        let args=vec![name,json!(store),json!(auth.player)];
        crate::core_logout::Roles::scope(&args[1..]).map(|_|args)
    }
    fn request_saved_mutation(&mut self,ui:&App,method:&str,target:&str) {
        if self.dialog.is_some() {return;}
        let Some(args)=self.saved_mutation_args(method,target) else {return;};
        let forgetting=method==crate::core_saved_accounts::FORGET;
        let title=self.lang.t(if forgetting {"ui.forget_account_3d8f6b1"}else{"ui.use_this_account_e71c0a8"});
        let active=args[1].as_str()==Some(target);
        let detail=if forgetting && active {"This removes the saved account and signs it out of the Store. The Xbox player, games and saves are kept."}
            else if forgetting {"This removes only the selected saved account. Games and saves are kept."}
            else {"This switches the Store and Game Pass account. The Xbox player, games and saves are kept."};
        self.dialog=Some(DialogState{kind:if forgetting {"saved-forget-confirm"}else{"saved-use-confirm"}.into(),
            target:Value::Array(args).to_string(),title:title.clone(),detail:format!("{target}\n\n{}",self.lang.text(detail)),
            cancel:self.lang.text("Cancel"),confirm:Some(title),danger:None,busy:false});
        self.paint(ui);
    }
    fn manage_saved_accounts(&mut self,ui:&App,wire:&Wire) {
        if !self.saved_management_visible() || self.account_busy() {return;}
        let show=!self.saved_management_open();
        if show && AuthVm::from_json(&self.snapshot).stored.is_none() {return;}
        if let Err(reason)=self.send(ui,wire,"update-settings",vec![json!({(crate::core_saved_accounts::KEY):show})],"account-management") {
            self.toast(ui,"error",&self.lang.text(&reason));
        }
        self.paint(ui);
    }
    pub fn account_sign_in_available(&self) -> bool {
        self.has_snapshot && self.companion_note.is_empty() && self.implemented("login")
            && self.implemented(crate::domain::wire::SET_SIGNIN_BROWSER)
            && self.snapshot.child("credentialStore").is_some_and(|store| store.text("provider") == Some("portable") && store.text("reason")!=Some("AUTH_BACKEND_UNAVAILABLE"))
            && AuthVm::from_json(&self.snapshot).stored.is_some()
    }

    pub fn account_refresh_available(&self) -> bool {
        self.has_snapshot && self.companion_note.is_empty() && self.implemented("account-refresh")
    }

    pub fn account_request_pending(&self, method: &str) -> bool {
        self.pending.values().any(|entry| entry == method)
    }

    pub(crate) fn can_cancel_sign_in(&self)->bool {
        let Some(auth)=self.snapshot.child("auth") else {return false;};
        auth.flag("running")==Some(true) && !matches!(auth.text("action"),Some(crate::core_logout::METHOD|crate::core_saved_accounts::READ|crate::core_saved_players::READ))
            && !self.account_request_pending(crate::core_logout::METHOD) && self.implemented(crate::domain::wire::CANCEL_LOGIN)
    }
    fn signout_args(&self,player_only:bool)->Option<Vec<Value>> {
        if self.page!="settings" || !self.has_snapshot || !self.companion_note.is_empty() || self.wizard_active()
            || !self.implemented(crate::core_logout::METHOD) || (player_only && !self.saved_management_open()) {return None;}
        let auth=self.snapshot.child("auth")?;
        let store=if auth.flag("stored")? {Some(auth.text("username")?)} else {None};
        let mut args=vec![json!(store),json!(auth.text("player"))];
        if player_only {args.push(json!(true));}
        crate::core_logout::Mode::request(&args).map(|_|args)
    }
    pub(crate) fn signout_visible(&self,player_only:bool)->bool {self.signout_args(player_only).is_some()}
    pub(crate) fn signout_enabled(&self,player_only:bool)->bool {self.signout_visible(player_only) && !self.account_busy()}
    pub(crate) fn signout_pending(&self,player_only:bool)->bool {
        let label=if player_only {"sign-out-player"} else {"sign-out"};
        self.pending_labels.values().any(|pending|pending==label)
    }
    fn request_signout(&mut self,ui:&App,player_only:bool) {
        if !self.signout_enabled(player_only) || self.dialog.is_some() {return;}
        let target=Value::Array(self.signout_args(player_only).unwrap()).to_string();
        let (kind,title,detail)=if player_only {
            ("player-signout-confirm",self.lang.t("ui.sign_out_player_account_013bd34"),
            self.lang.text("Only the separate Xbox player is signed out. The Store account, games and saves are kept."))
        } else {
            ("signout-confirm",self.lang.t("ui.sign_out_48f0d3d"),
            format!("{} {}",self.lang.t("auth.sign_out_active_help"),self.lang.text("Games and saves are kept.")))
        };
        self.dialog=Some(DialogState{kind:kind.into(),target,title,detail,
            cancel:self.lang.text("Cancel"),confirm:Some(self.lang.t("ui.sign_out_48f0d3d")),danger:None,busy:false});
        self.paint(ui);
    }
    pub fn account_action(&self) -> Option<&'static str> {
        if self.can_cancel_sign_in() {
            Some(crate::domain::wire::CANCEL_LOGIN)
        } else if self.account_sign_in_available() && AuthVm::from_json(&self.snapshot).stored == Some(false) {
            Some("login")
        } else if self.account_refresh_available() {
            Some("account-refresh")
        } else { None }
    }

    fn check_local_provider(&mut self, ui: &App, wire: &Wire) {
        use crate::domain::wire::{CREDENTIAL_PROVIDER_STATUS as CHECK, FINISH_LOCAL_SETUP};
        if self.has_snapshot && self.companion_note.is_empty() && self.implemented(FINISH_LOCAL_SETUP)
            && self.implemented(CHECK) && !self.account_request_pending(CHECK) {
            let _ = self.send(ui, wire, CHECK, Vec::new(), CHECK);
        }
    }

    pub(crate) fn player_signin_args(&self)->Option<Vec<Value>> {
        if !self.account_sign_in_available() || !self.saved_management_open() {return None;}
        let values=self.signout_args(false)?;
        let [store,previous]=values.as_slice() else {return None;};
        Some(vec![json!(true),store.clone(),previous.clone()])
    }
    fn current_signin_scope(&self,args:&[Value])->bool {
        match crate::core_login::Intent::parse(args) {
            Some(crate::core_login::Intent::Player(_))=>self.player_signin_args().as_deref()==Some(args),
            Some(crate::core_login::Intent::Store(_))=>true,
            None=>false,
        }
    }
    fn begin_signin_browser(&mut self,ui:&App,args:Vec<Value>) {
        match crate::platform::browser_chooser::Chooser::start() {
            Ok(chooser)=>self.browser_chooser=Some((chooser,args)),
            Err(_)=>self.toast(ui,"error",&self.lang.text("The native application chooser could not start.")),
        }
        self.paint(ui);
    }
    pub(crate) fn save_signin_browser(&mut self,ui:&App,wire:&Wire,browser:&str,args:Vec<Value>) {
        if !self.current_signin_scope(&args) {
            self.toast(ui,"error",&self.lang.text("The active accounts changed before player sign-in."));
            return;
        }
        match self.send(ui,wire,crate::domain::wire::SET_SIGNIN_BROWSER,vec![json!(browser)],"signin-browser") {
            Ok(request)=>self.signin_after_browser=Some((request,args)),
            Err(reason)=>self.toast(ui,"error",&reason),
        }
    }
    fn send_account_action(&mut self, ui: &App, wire: &Wire, method: &str) {
        if method == "login" {
            let args=if AuthVm::from_json(&self.snapshot).stored==Some(true) {vec![json!({"reauthenticate":true})]}else{Vec::new()};
            self.begin_signin_browser(ui,args);
            return;
        }
        if method == "account-refresh" { self.check_local_provider(ui, wire); }
        if let Err(error) = self.send(ui, wire, method, Vec::new(), method) {
            self.toast(ui, "error", &error);
        }
        self.paint(ui);
    }

    pub fn folder_available(&self, method: &str) -> bool {
        self.companion_note.is_empty() && self.implemented(method)
            && self.game_folder_query.is_none() && self.game_folder_result.is_none()
    }

    fn request_folder(&mut self, ui: &App, wire: &Wire, target: &str, download: bool) {
        let method = if download { DOWNLOAD_FOLDER } else { GAME_FOLDER };
        self.request_saved_folder(ui,wire,method,target,vec![json!(target)]);
    }

    pub(crate) fn runtime_folder_available(&self) -> bool {
        self.page=="settings" && self.dialog.is_none() && self.picker.is_none()
            && self.runtime_import_root().is_some() && self.folder_available(RUNTIME_FOLDER)
    }

    pub(crate) fn backend_folder_available(&self)->bool {
        self.page=="settings" && self.dialog.is_none() && self.picker.is_none()
            && self.snapshot.flag("nativeBackendManaged")==Some(true) && self.folder_available(BACKEND_FOLDER)
    }

    fn request_saved_folder(&mut self,ui:&App,wire:&Wire,method:&'static str,target:&str,args:Vec<Value>) {
        if !self.folder_available(method) { return; }
        match self.send(ui, wire, method, args, "open-folder") {
            Ok(request) => self.game_folder_query = Some((request, target.to_owned(), method)),
            Err(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
        }
        self.paint(ui);
    }

    pub fn detail_launch_diagnostics(&self) -> Option<(&str, String)> {
        if !self.detail.open || self.detail.id.is_empty() { return None; }
        let operation = self.snapshot.child("gameOperation")?;
        if operation.text("gameId") != Some(self.detail.id.as_str()) { return None; }
        let id = operation.text("id").filter(|id| !id.is_empty())?;
        let mut lines: Vec<_> = operation.items("log").iter().rev().take(12).filter_map(Json::as_str)
            .map(|line| self.lang.text(&line.chars().take(160).collect::<String>())).collect();
        lines.reverse();
        let text = lines.join("\n");
        (!text.trim().is_empty()||operation.text("diagnosticsPath").is_some()).then_some((id, text))
    }

    pub fn queue_cleanup_pending(&self) -> bool {
        self.pending.values().any(|method| matches!(method.as_str(), "remove-download" | "clear-finished-downloads"))
    }

    pub fn checkpoint_resume_pending(&self, target: &str) -> bool {
        self.pending_labels.values().any(|label| label.strip_prefix("queue-recovery:") == Some(target))
    }

    pub fn queue_control_pending(&self, recovered: bool) -> bool {
        self.pending_labels.values().any(|label| if recovered {
            label.starts_with("queue-recovery:")
        } else { label == "queue-control" })
    }

    /// Sends one request through the 120-name registry. A method the companion
    /// did not declare is refused locally with the same typed error the host
    /// would report, so the UI can show it truthfully.
    fn known_channel(method:&str)->bool{
        crate::domain::wire::INVOKE_CHANNELS.contains(&method)
        || crate::core_saved_players::METHODS.contains(&method)
        || matches!(method, crate::core_catalog::ARTWORK | crate::core_social::GAME_INBOX_PREVIEW)
         || matches!(method,"shutdown"|crate::domain::wire::FINISH_LOCAL_SETUP|crate::domain::wire::CANCEL_LOGIN|crate::domain::wire::SET_SIGNIN_BROWSER|crate::domain::wire::SET_STORE_MARKET|crate::domain::wire::SET_LIBRARY_FILTERS|crate::domain::wire::ACKNOWLEDGE_CLOUD_WARNING|crate::domain::wire::CREDENTIAL_PROVIDER_STATUS|GAME_FOLDER|SAVE_FOLDER|DOWNLOAD_FOLDER|RUNTIME_FOLDER|BACKEND_FOLDER|EXPORT_FOLDER_SHORTCUT|EXPORT_DETAIL_SHORTCUT|EXPORT_APPLICATION_SHORTCUT|EXPORT_DESKTOP_SHORTCUT|EXPORT_STEAM_SHORTCUT)
        || matches!(method,"xbox-social-profile"|crate::core_saved_accounts::READ|crate::core::GAME_REMOVAL_PREVIEW|crate::core::GAME_DELETE_FILES)
        || matches!(method,crate::core_save_import::PREVIEW|crate::core_save_import::APPLY|crate::core_save_import::DISMISS|crate::core_save_import::CANCEL)
        || matches!(method,crate::core_runtime_import::rollback::REVIEW)
         || crate::core_steam::METHODS.contains(&method)||crate::core_runtime_import::METHODS.contains(&method)||crate::core_party::METHODS.contains(&method)
    }
    pub fn send(&mut self, ui: &App, wire: &Wire, method: &str, args: Vec<Value>, label: &str) -> Result<String, String> {
        if !Self::known_channel(method) {
            return Err(format!("Unknown launcher channel {method}"));
        }
        // A refusal for a method the companion did not declare is only valid
        // once we have seen that companion's capability list; before that the
        // request must reach it and any error comes back typed and truthful.
        if !self.implemented.is_empty() && !self.implemented(method) {
            let message = format!("Operation not implemented yet: {method}");
            self.toast(ui, "error", &message);
            return Err(message);
        }
        let id = wire.allocate();
        wire.reserve(&id, method).map_err(|error| error.to_string())?;
        let frame = json!({
            "v": wire::VERSION,
            "kind": "request",
            "id": id,
            "window": "main",
            "method": method,
            "args": args,
        });
        if let Err(error) = wire.write_frame(&frame) {
            wire.complete_request(&id);
            return Err(error.to_string());
        }
        self.pending.insert(id.clone(), method.to_string());
        self.pending_labels.insert(id.clone(), label.to_string());
        Ok(id)
    }

    pub fn supports_setting(&self,key:&str)->bool{
        self.has_snapshot&&self.companion_note.is_empty()&&self.implemented("update-settings")&&self.snapshot.child("editableSettings").is_none_or(|keys|keys.items("").iter().any(|value|value.as_str()==Some(key)))
    }
    pub(crate) fn interface_saving(&self) -> bool {
        self.pending_labels.values().any(|label| label == "save-interface")
    }
    pub(crate) fn controller_default(&self, key: &str) -> bool {
        self.snapshot.child("settings").and_then(|settings| settings.flag(key)) == Some(true)
    }
    pub(crate) fn controller_default_editable(&self, key: &str) -> bool {
        matches!(key, DUAL_SENSE | DUAL_SHOCK_4) && self.supports_setting(key)
            && !self.pending.values().any(|method| method == "update-settings")
    }
    pub fn can_edit_diagnostics(&self) -> bool {
        self.supports_setting("verboseLogs")
            && !self.pending_labels.values().any(|label| label == "save-diagnostics")
    }

    pub fn can_save_diagnostics(&self) -> bool {
        self.can_edit_diagnostics() && self.settings.verbose_logs != SettingsVm::from_json(&self.snapshot).verbose_logs
    }

    pub(crate) fn runtime_import_root(&self)->Option<String>{
        if let Some(root)=self.snapshot.child("settings").and_then(|v|v.text("runtimeRoot")).filter(|v|crate::platform::chooser::valid_path(v)){return Some(root.into());}
        let roots=self.snapshot.items("games").iter().filter_map(|g|g.child("importedRuntimeContext")?.text("runtimeRoot")).filter(|v|crate::platform::chooser::valid_path(v)).collect::<std::collections::BTreeSet<_>>();
        (roots.len()==1).then(||roots.into_iter().next().unwrap().to_owned())
    }
    fn runtime_input_idle(&self)->bool{self.page=="settings"&&self.has_snapshot&&self.picker.is_none()&&self.companion_note.is_empty()&&!self.snapshot.child("runtimeImport").is_some_and(|v|v.bool_or("running",false))&&!self.pending.values().any(|m|matches!(m.as_str(),"runtime-family-import"|"runtime-family-install"|"runtime-family-check"|"runtime-families"|"component-updates-plan"|"component-updates-apply"|"component-updates-retry"|"update-settings"))}
    pub(crate) fn can_check_runtime_release(&self)->bool {
        self.runtime_input_idle() && self.implemented("runtime-family-check") && self.dialog.is_none()
            && self.pending_chooser.is_none() && !self.snapshot.child("componentUpdates").is_some_and(|v|v.bool_or("running",false))
    }
    pub(crate) fn runtime_release_pending(&self)->Option<&str> {
        self.pending_labels.values().find_map(|label|label.strip_prefix("runtime-release:"))
    }
    pub(crate) fn runtime_release_review(&self,family:&str)->Option<&Json> {
        let view=self.snapshot.child("runtimeReleaseReviews")?.child(family)?;
        if view.text("id")!=Some(family) || view.text("runtimeRoot")!=self.runtime_import_root().as_deref() {return None;}
        if let Some(id) = view.text("planId") {
            if view.text("scope") != Some("runtime-family") {
                let status = self.snapshot.child("componentUpdates")?;
                if status.child("plan").and_then(|plan| plan.text("id")) != Some(id)
                    || status.child("result").and_then(|result| result.text("planId")) == Some(id) { return None; }
            }
            if !view.text("createdAt").and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                    .is_some_and(|at| (0..crate::core_components::RUNTIME_UPDATE_MAX_AGE.as_secs() as i64)
                        .contains(&chrono::Utc::now().signed_duration_since(at).num_seconds())) {
                return None;
            }
        }
        Some(view)
    }
    fn check_runtime_release(&mut self,ui:&App,wire:&Wire,family:&str) {
        if !self.can_check_runtime_release() || !matches!(family,"all"|"nexus-cachyos") {return;}
        let (family,label)=if family=="all"{("nexus","runtime-release:all")}else{("nexus-cachyos","runtime-release:nexus-cachyos")};
        let allow_pre=self.snapshot.child("runtime").is_some_and(|runtime|runtime.items("managedFamilies").iter()
            .any(|item|item.text("id")==Some(family) && item.text("channel")==Some("prerelease")));
        let args=vec![json!(family),json!({"allowCachyos":family=="nexus-cachyos","allowPrerelease":allow_pre})];
        if let Err(error)=self.send(ui,wire,"runtime-family-check",args,label) {
            self.toast(ui,"error",&self.lang.text(&error));
        }
        self.paint(ui);
    }
    pub(crate) fn runtime_install_offer(&self,family:&str)->Option<&Json> {
        if !self.implemented("runtime-family-install") {return None;}
        self.runtime_release_review(family).filter(|view|view.flag("installSupported")==Some(true) && view.flag("updateAvailable")==Some(true))
    }
    fn runtime_mutation_idle(&self) -> bool {
        self.runtime_input_idle() && self.pending_chooser.is_none()
            && !self.snapshot.child("componentUpdates").is_some_and(|v|v.bool_or("running",false))
            && !self.snapshot.child("gameOperation").is_some_and(|v|matches!(v.text("status"),Some("preparing"|"running"|"stopping"|"finalizing")))
            && !self.snapshot.items("downloads").iter().any(|row| matches!(row.text("status"),Some("queued"|"running"))
                || row.text("status")==Some("paused") && row.flag("canPause")==Some(true))
    }
    pub(crate) fn can_install_runtime_release(&self,family:&str)->bool {
        self.runtime_mutation_idle() && self.dialog.is_none() && self.runtime_import_root().is_some()
            && self.runtime_install_offer(family).is_some_and(|view|view.flag("compatible")==Some(true))
    }
    fn install_runtime_release(&mut self,ui:&App,wire:&Wire,family:&str) {
        if !self.can_install_runtime_release(family) {return;}
        let Some((view, args)) = self.runtime_install_request(family) else {return;};
        if view.text("planId").is_some() {
            let name = self.lang.text(if family=="nexus" {"Standard Runtime"} else {"CachyOS Runtime"});
            let version = view.child("available").and_then(|available| available.text("version"));
            let version_line = match (view.text("currentVersion"), version) {
                (Some(current), Some(target)) => format!("{name}: {current} → {target}"),
                _ => name,
            };
            let explanation = self.lang.text_cs("Only this runtime family will be updated. Nexus reconnects verified prefix links and removes unused versions, including an unused rollback version. Games and saves stay in place.",
                "Aktualizuje se jen tato rodina runtime. Nexus přepojí ověřené odkazy v prefixech a smaže nepoužívané verze, případně i verzi pro návrat. Hry a uložené pozice zůstanou na místě.");
            self.dialog=Some(DialogState{kind:"runtime-update-confirm".into(),target:json!(args).to_string(),
                title:self.lang.text_cs("Update runtime?","Aktualizovat runtime?"),detail:format!("{version_line}\n\n{explanation}"),
                cancel:self.lang.t("ui.cancel_19766ed"),confirm:Some(self.lang.text_cs("Update","Aktualizovat")),danger:None,busy:false});
            self.paint(ui);
            return;
        }
        self.start_runtime_release(ui,wire,family,args);
    }
    fn runtime_install_request(&self, family:&str)->Option<(&Json, Vec<Value>)> {
        if !matches!(family,"nexus"|"nexus-cachyos") {return None;}
        let view = self.runtime_install_offer(family)?;
        let hash = view.child("available")?.text("candidateSha256").filter(|hash|crate::core_backend_release::hex(hash,64))?;
        let mut args=vec![json!(family),json!(hash),json!({"allowCachyos":family=="nexus-cachyos","allowPrerelease":view.flag("allowPrerelease")==Some(true)})];
        if let Some(plan_id) = view.text("planId") {args.push(json!(plan_id));}
        Some((view,args))
    }
    fn start_runtime_release(&mut self,ui:&App,wire:&Wire,family:&str,args:Vec<Value>) {
        match self.send(ui,wire,"runtime-family-install",args,&format!("runtime-install:{family}")) {
            Ok(request)=>self.dialog=Some(DialogState{kind:"runtime-import-running".into(),target:request,title:self.lang.text("Installing runtime"),
                detail:self.lang.text("Downloading and verifying the reviewed release before selecting it for this family."),
                cancel:self.lang.text("Cancel installation"),confirm:None,danger:None,busy:true}),
            Err(error)=>self.toast(ui,"error",&self.lang.text(&error)),
        }
        self.paint(ui);
    }
    pub(crate) fn can_import_runtime(&self)->bool{self.runtime_input_idle()&&self.implemented("runtime-family-import")&&self.runtime_import_root().is_some()&&self.pending_chooser.is_none()&&self.dialog.is_none()}
    pub(crate) fn can_rollback_runtime(&self)->bool{self.runtime_input_idle()&&self.implemented(crate::core_runtime_import::rollback::REVIEW)&&self.runtime_import_root().is_some()&&self.pending_chooser.is_none()&&self.dialog.is_none()}
    pub(crate) fn can_choose_runtime_root(&self)->bool{self.runtime_input_idle()&&self.supports_setting("runtimeRoot")&&self.snapshot.items("games").is_empty()&&self.pending_chooser.is_none()&&self.dialog.is_none()}
    fn begin_runtime_chooser(&mut self,ui:&App,family:&str){
        let root=self.runtime_import_root();let purpose=match family{"root" if self.can_choose_runtime_root()=>ChooserPurpose::NativeRuntimeRoot,"nexus" if self.can_import_runtime()=>ChooserPurpose::RuntimeImportStandard,"nexus-cachyos" if self.can_import_runtime()=>ChooserPurpose::RuntimeImportCachyos,_=>return};
        self.begin_chooser(ui,purpose,None);
        if let Some((id,actual))=self.pending_chooser.filter(|(_,p)|*p==purpose){let _=actual;self.runtime_chooser=Some((id,family.into(),root));self.runtime_import_choice=None;self.dialog=Some(DialogState{kind:"runtime-folder-pick".into(),target:family.into(),title:self.lang.text(if family=="root"{"Choose runtime folder"}else{"Choose local runtime build output"}),detail:self.lang.text("Use the system folder dialog. Local import requires candidate.json, the matching binary/source archives and both checksums. No files have been imported."),cancel:self.lang.t("ui.cancel_2ce02b7"),confirm:None,danger:None,busy:true});}
        self.paint(ui);
    }
    fn take_runtime_selection(&mut self,id:u64)->Option<(String,Option<String>)>{let (owner,family,root)=self.runtime_chooser.take()?;if owner!=id{self.runtime_chooser=Some((owner,family,root));return None;}if self.page!="settings"||self.runtime_import_root()!=root||!self.dialog.as_ref().is_some_and(|d|d.kind=="runtime-folder-pick"&&d.target==family){return None;}Some((family,root))}
    pub(crate) fn can_cancel_runtime_import(&self)->bool{self.companion_note.is_empty()&&self.implemented("cancel-runtime-family-import")&&!self.pending.values().any(|m|m=="cancel-runtime-family-import")&&self.dialog.as_ref().is_some_and(|d|d.kind=="runtime-import-running"&&self.pending.get(&d.target).is_some_and(|m|matches!(m.as_str(),"runtime-family-import"|"runtime-family-install"|crate::core_runtime_import::rollback::APPLY)))}
    fn cancel_runtime_import(&mut self,ui:&App,wire:&Wire){if !self.can_cancel_runtime_import(){return;}let request=self.dialog.as_ref().unwrap().target.clone();if let Err(e)=self.send(ui,wire,"cancel-runtime-family-import",vec![json!(request)],"runtime-stop"){self.toast(ui,"error",&self.lang.text(&e));}self.paint(ui);}
    fn runtime_import_result_valid(value:&Value,family:&str)->bool{value["family"]==family&&value["success"]==true&&value["committed"]==true&&value["durability"]=="confirmed"&&value["buildId"].as_str().is_some_and(|s|s.len()==64&&s.bytes().all(|b|b.is_ascii_digit()||(b'a'..=b'f').contains(&b)))}
    fn steam_available(&self)->bool{self.companion_note.is_empty()&&self.implemented("prepare-steam-shortcut")&&self.implemented("add-to-steam")&&!self.pending.values().any(|m|matches!(m.as_str(),"prepare-steam-shortcut"|"add-to-steam"))}
    pub(crate) fn steam_shortcut_pending(&self)->bool{self.pending.values().any(|m|matches!(m.as_str(),"prepare-steam-shortcut"|"add-to-steam"))}
    pub(crate) fn launcher_steam_available(&self)->bool{self.page=="settings"&&self.has_snapshot&&self.steam_available()&&self.dialog.is_none()&&self.picker.is_none()}
    fn open_steam(&mut self,ui:&App,wire:&Wire,game:Option<&str>){
        if !self.steam_available()||self.dialog.is_some()||self.picker.is_some(){return;}
        self.steam_choice=None;let args=game.into_iter().map(|id|json!(id)).collect();
        match self.send(ui,wire,"prepare-steam-shortcut",args,"steam-prepare"){
            Ok(request)=>self.dialog=Some(DialogState{kind:"steam-preparing".into(),target:request,title:self.lang.text("Add to Steam"),detail:self.lang.text("Checking Steam profiles and existing shortcuts…"),cancel:self.lang.t("ui.cancel_19766ed"),confirm:None,danger:None,busy:true}),
            Err(reason)=>self.toast(ui,"error",&self.lang.text(&reason)),
        }self.paint(ui);
    }
    fn steam_options(result:&Value)->Option<(String,Vec<(String,String,bool)>)>{
        let ticket=result["ticket"].as_str().filter(|s|s.len()==36&&s.bytes().all(|b|b.is_ascii_hexdigit()||b==b'-'))?;
        let rows=result["choices"].as_array().filter(|v|!v.is_empty()&&v.len()<=129)?;let mut options=Vec::new();let mut keys=std::collections::HashSet::new();
        for row in rows{let key=row["key"].as_str().filter(|s|!s.is_empty()&&s.len()<=80&&s.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-'))?;let label=row["label"].as_str().filter(|s|!s.trim().is_empty()&&s.len()<=180&&!s.chars().any(char::is_control))?;if !keys.insert(key){return None;}options.push((key.to_owned(),label.to_owned(),false));}
        Some((ticket.to_owned(),options))
    }
    fn take_steam_choice(&mut self,scope:&str)->Option<String>{
        if self.steam_choice.as_ref().is_none_or(|(request,_)|scope!=format!("steam-target:{request}")){return None;}
        self.steam_choice.take().map(|(_,ticket)|ticket)
    }
    fn send_steam_choice(&mut self,ui:&App,wire:&Wire,ticket:String,key:&str){
        match self.send(ui,wire,"add-to-steam",vec![json!({"ticket":ticket,"choice":key})],"steam-add"){
            Ok(request)=>self.dialog=Some(DialogState{kind:"steam-running".into(),target:request,title:self.lang.text("Add to Steam"),detail:self.lang.text("Waiting for a verified Steam shortcut. Stopping the wait will not undo an import already received by Steam."),cancel:self.lang.text("Stop waiting"),confirm:None,danger:None,busy:true}),
            Err(reason)=>self.toast(ui,"error",&self.lang.text(&reason)),
        }self.paint(ui);
    }
    fn steam_uri_valid(result:&Value)->bool{result.as_str().and_then(|s|s.strip_prefix("steam://rungameid/")).and_then(|s|s.parse::<u64>().ok()).is_some_and(|id|id&0xffffffff==0x02000000&&(id>>32)&0x80000000!=0)}
    pub(crate) fn can_cancel_steam(&self)->bool{
        self.implemented("cancel-steam-shortcut")&&self.dialog.as_ref().is_some_and(|d|d.busy&&matches!(d.kind.as_str(),"steam-preparing"|"steam-running")&&self.pending.get(&d.target).is_some_and(|m|matches!(m.as_str(),"prepare-steam-shortcut"|"add-to-steam")))&&!self.pending.values().any(|m|m=="cancel-steam-shortcut")
    }
    fn cancel_steam(&mut self,ui:&App,wire:&Wire){
        if !self.can_cancel_steam(){return;}let request=self.dialog.as_ref().unwrap().target.clone();if let Err(reason)=self.send(ui,wire,"cancel-steam-shortcut",vec![json!(request)],"steam-cancel"){self.toast(ui,"error",&self.lang.text(&reason));}self.paint(ui);
    }

    pub fn backend_diagnostics_available(&self) -> bool {
        self.companion_note.is_empty() && self.implemented("read-backend-diagnostic-log")
            && !self.pending.values().any(|method| method == "read-backend-diagnostic-log")
    }

    fn open_backend_diagnostics(&mut self, ui: &App, wire: &Wire) {
        if !self.backend_diagnostics_available() || self.dialog.is_some() || self.picker.is_some() { return; }
        match self.send(ui, wire, "read-backend-diagnostic-log", Vec::new(), "backend-diagnostics") {
            Ok(request) => {
                self.dialog = Some(DialogState {
                    kind: "backend-diagnostics".into(), target: request,
                    title: self.lang.text("Backend diagnostics"),
                    detail: self.lang.text("Preparing diagnostic preview…"),
                    cancel: self.lang.t("ui.close_7d9eb7a"), confirm: None, danger: None, busy: false,
                });
                self.paint(ui);
            }
            Err(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
        }
    }

    pub fn diagnostic_report_available(&self) -> bool {
        self.companion_note.is_empty() && self.implemented("create-diagnostic-report")
            && !self.pending.values().any(|method| method == "create-diagnostic-report")
    }

    pub(crate) fn selected_diagnostics_game(&self) -> Option<crate::domain::snapshot::GameVm> {
        self.diagnostics_game.as_deref().and_then(|id| snapshot::game(&self.snapshot, id))
    }

    pub(crate) fn diagnostics_game_options(&self) -> Vec<(String, String, bool)> {
        let mut games = snapshot::games(&self.snapshot);
        games.sort_by_cached_key(|g| (g.title.to_lowercase(),g.id.clone()));
        let mut options = vec![(":none".to_owned(),self.lang.t("ui.no_game_logs_17cede8"),self.selected_diagnostics_game().is_none())];
        options.extend(games.into_iter().map(|g| { let checked = self.diagnostics_game.as_deref()==Some(&g.id); (g.id,g.title,checked) }));
        options
    }

    fn open_diagnostic_game_picker(&mut self, ui: &App) {
        if !self.diagnostic_report_available() || self.dialog.is_some() { return; }
        self.picker = Some(PickerState { kind:"diagnostic-game".into(), title:self.lang.t("ui.diagnostic_report_abb39b8"), options:self.diagnostics_game_options() });
        self.paint(ui);
    }

    fn open_diagnostic_report(&mut self, ui: &App, wire: &Wire, game: Option<&str>) {
        if !self.diagnostic_report_available() || self.dialog.is_some()
            || game.is_some_and(|id| snapshot::game(&self.snapshot, id).is_none()) { return; }
        self.diagnostic_export = None;
        self.diagnostic_folder_scope = None;
        let args = game.into_iter().map(|id| json!(id)).collect();
        match self.send(ui, wire, "create-diagnostic-report", args, "diagnostic-report") {
            Ok(request) => {
                self.diagnostic_folder_scope = game.and_then(|game| {
                    let op=self.snapshot.child("gameOperation")?;
                    (op.text("gameId")==Some(game)&&op.text("diagnosticsPath").is_some()).then_some(())?;
                    Some((request.clone(),op.text("id")?.into(),game.into()))
                });
                self.dialog = Some(DialogState {
                    kind: "diagnostic-report".into(), target: request,
                    title: self.lang.text(if game.is_some() { "Game diagnostic preview" } else { "Launcher diagnostic preview" }),
                    detail: self.lang.text("Preparing diagnostic preview…"),
                    cancel: self.lang.t("ui.close_7d9eb7a"), confirm: None, danger: None, busy: false,
                });
                self.paint(ui);
            }
            Err(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
        }
    }

    pub fn response(&mut self, ui: &App, wire: &Wire, id: &str, ok: bool, result: &Value, error: Option<&Value>) {
        let method = self.pending.remove(id).unwrap_or_default();
        let label = self.pending_labels.remove(id).unwrap_or_default();
        if label=="startup-components" {self.paint(ui);return;}
        if matches!(label.as_str(), overlay_controller::GUIDE_RELATIONSHIP_READ | overlay_controller::GUIDE_RELATIONSHIP_WRITE) {self.guide_relationship_reply(ui,wire,&label,id,ok,result);return;}
        if label == overlay_controller::DIRECTORY_REPLY {self.guide_directory_reply(id,ok,result);return;}
        if label == overlay_controller::RECIPIENT_REPLY {self.guide_recipient_reply(id,ok,result);return;}
        if label == overlay_controller::INBOX_REPLY {self.guide_inbox_reply(id,ok,result);return;}
        if label == overlay_controller::PROFILE_REPLY {self.guide_profile_reply(id,ok,result);return;}
        if matches!(label.as_str(), overlay_controller::REPLY | overlay_controller::CHAT_REPLY | overlay_controller::SEND_REPLY | overlay_controller::INVITE_REPLY) {
            self.guide_reply(&label, id, ok, result);
            return;
        }
        if matches!(label.as_str(), chat_window_controller::READ | chat_window_controller::SEND) { self.pop_chat_reply(ui, wire, &label, id, ok, result); return; }
        if label == people_controller::LABEL { self.people_list_reply(ui, id, ok, result); return; }
        if label == "runtime-invite-accept" { self.incoming_invite_reply(ui, id, ok, result); return; }
        if label == party_invitation_controller::REPLY {self.party_recipients_reply(ui,id,ok,result);return;}
        if label == runtime_invite_controller::LABEL {self.runtime_picker_reply(ui,id,ok,result);return;}
        if label == runtime_invite_controller::FRIENDS_LABEL {self.runtime_picker_friends_reply(ui,id,ok,result);return;}
        if matches!(label.as_str(), relationship_controller::READ_LABEL | relationship_controller::WRITE_LABEL) { self.relationship_reply(ui, wire, &label, id, ok, result); return; }
        if matches!(label.as_str(), "social-profile-details" | "social-profile-games") {
            self.social_profile_reply(ui, id, ok, result, label == "social-profile-games");
            return;
        }
        if matches!(method.as_str(),"catalog-featured"|"catalog-recent-gamepass") {
            self.home_feed_reply(ui,wire,id,usize::from(method=="catalog-recent-gamepass"),ok,result);
            return;
        }
        if label == "recent-art" {
            if let Some(art) = self.recent_art.iter_mut().find(|art|art.request.as_deref()==Some(id)) {
                art.request = None;
                if ok && method == "catalog-search" {
                    let title_id = art.title_id.to_string();
                    if result["xboxTitleId"].as_str() == Some(title_id.as_str()) {
                        art.product_id = result["productId"].as_str()
                            .filter(|id| crate::core_entitlements::product_id(id)).map(str::to_owned);
                        if let Some(hero) = result["heroUrl"].as_str()
                            .filter(|url| url.len() <= 2048 && crate::images::is_store_art(url))
                        {
                            art.hero = Some(hero.to_owned());
                        }
                    }
                } else if art.attempts == 1 && error.is_some_and(|value|value["code"] == "CATALOG_BUSY") {
                    art.retry_at = Some(std::time::Instant::now() + std::time::Duration::from_millis(400));
                }
                self.remember_warm_home();
                self.paint(ui);
                self.refresh_home_runtime(ui, wire);
                self.refresh_recent_art(ui, wire);
            }
            return;
        }
        if label == "home-history" {
            if self.home_history_request.as_ref().is_some_and(|(request,_)|request==id) {
                let (_, owner) = self.home_history_request.take().unwrap();
                if Self::home_history_owner(&self.snapshot).as_deref() == Some(&owner) && ok && result["items"].is_array() {
                    self.home_history = Some((owner, Json::from_value(&result["items"])));
                    self.remember_warm_home();
                    self.paint(ui);
                    self.refresh_home_runtime(ui, wire);
                    self.refresh_home_art(ui, wire);
                }
            }
            return;
        }
        if label=="global-suggest"{
            if !self.global_suggest_request.as_ref().is_some_and(|(request,_)|request==id){return;}
            let (_,query)=self.global_suggest_request.take().unwrap();
            if query==self.search.trim()&&self.search_open{self.global_suggestions=ok.then(||Json::from_value(result));self.paint(ui);}return;
        }
        if method=="runtime-families"&&ok{self.paint(ui);return;}
        if label=="friends-game-invite" {
            let sent=ok && result["outcome"]=="sent";
            let message=match (ok,result["outcome"].as_str()) {
                (true,Some("sent"))=>self.lang.text_cs("Xbox accepted the invite. Delivery is not confirmed.","Xbox přijal pozvánku. Doručení není potvrzené."),
                // The current runtime also uses this outcome for Xbox service refusals.
                (true,Some("not-joinable"))=>self.lang.text_cs("Xbox did not confirm the invite. Nexus could not verify whether the lobby is joinable through Xbox.","Xbox pozvánku nepotvrdil. Nexusu se nepodařilo ověřit, jestli se k lobby dá připojit přes Xbox."),
                (true,_)=>self.lang.text_cs("The game did not confirm the invitation.","Hra odeslání pozvánky nepotvrdila."),
                _=>self.lang.text(error.and_then(|e|e["message"].as_str()).unwrap_or("The game could not send the invitation.")),
            };
            self.toast(ui,if sent{"success"}else{"error"},&message);self.paint(ui);return;
        }
        if method=="reveal-diagnostic-log"{self.retained_response(ui,id,ok,result);return;}
        if matches!(label.as_str(),"notification-inbox"|"notification-friends"){self.notification_response(ui,wire,id,&label,ok,result);return;}
        if label==overlay_controller::NOTICE_SENDER {self.game_notice_sender_reply(id,ok,result);return;}
        if label==overlay_controller::NOTICE_ACHIEVEMENTS {self.game_achievement_notice_reply(id,ok,result);return;}
        if label==game_invite_controller::CHAT_INBOX {self.chat_invite_mailbox_reply(ui,id,ok,result);return;}
        if matches!(method.as_str(),crate::core_offline_status::READ|crate::core_offline_status::SET) {
            let changing=method==crate::core_offline_status::SET;
            self.sync_offline_permissions();
            if self.offline_permissions.request.as_deref()==Some(id) {
                self.offline_permissions.request=None;
                if ok && result["enabled"].is_boolean() && result["launchSupported"].is_boolean() {
                    self.offline_permissions.result=Some(result.clone());
                    self.offline_permissions.error=None;
                    if changing {
                        let message=if result["enabled"]==true {self.lang.t("offline.enabled_toast")}
                            else {self.lang.text("Offline play is off for this device. Its cached offline access was revoked.")};
                        self.toast(ui,"success",&message);
                    }
                } else {
                    self.offline_permissions.result=None;
                    let message=error.and_then(|value|value["message"].as_str()).filter(|s|s.len()<=320 && !s.chars().any(char::is_control))
                        .unwrap_or("Offline permissions could not be checked. Try again.");
                    self.offline_permissions.error=Some(message.into());
                    if changing {
                        self.toast(ui,"error",&self.lang.text(message));
                        self.offline_permissions.attempted=false; // Re-read status, never retry the change.
                    }
                }
            }
            self.paint(ui);
            return;
        }
        if label == "wizard-complete" { self.wizard_saving = false; }
        if label=="signin-browser" && method == crate::domain::wire::SET_SIGNIN_BROWSER {
            let Some((_,args))=self.signin_after_browser.take().filter(|(request,_)|request==id) else {return;};
            if ok && self.current_signin_scope(&args) {
                let purpose=if matches!(args.first(),Some(Value::Bool(true))) {"login-player"}else{"login"};
                if let Err(reason)=self.send(ui,wire,"login",args,purpose) {self.toast(ui,"error",&reason);}
            } else if ok {
                self.toast(ui,"error",&self.lang.text("The active accounts changed before player sign-in."));
            } else {
                let reason=error.and_then(|e|e["message"].as_str()).unwrap_or("The selected sign-in browser could not be used.");
                self.toast(ui,"error",&self.lang.text(reason));
            }
            self.paint(ui);
            return;
        }
        if method == crate::domain::wire::SET_STORE_MARKET {
            if ok {
                self.toast(ui, "success", &self.lang.text("Store region saved."));
            } else {
                let message = error.and_then(|e| e["message"].as_str()).unwrap_or("Could not save the Store region.");
                self.toast(ui, "error", &self.lang.text(message));
            }
            self.paint(ui);
            return;
        }
        if method == crate::domain::wire::FINISH_LOCAL_SETUP {
            if ok {
                self.toast(ui,"success",&self.lang.t("ui.welcome_to_nexus_install_a_game_from_the_s_0988d7d"));
            } else {
                let message=error.and_then(|value|value["message"].as_str()).filter(|s|s.len()<=300 && !s.chars().any(char::is_control))
                    .unwrap_or("Could not save setup. Check the games folder and try again.");
                self.toast(ui,"error",&self.lang.text(message));
            }
            self.paint(ui);
            return;
        }
        if method == "import-game" && label == "import-path" {
            let Some(dialog) = self.dialog.as_mut().filter(|d| d.kind == "import-path" && d.target == id) else { return };
            if !ok {
                dialog.busy = false;
                dialog.target.clear();
                let reason = error.and_then(|data| data.get("message")).and_then(Value::as_str)
                    .filter(|text| !text.trim().is_empty() && text.len() <= 300 && !text.chars().any(char::is_control))
                    .unwrap_or("The folder could not be imported. Check the path and try again.");
                dialog.detail = self.lang.text(reason);
                self.paint(ui);
                return;
            }
            self.dialog = None;
            self.import_path.clear();
        }
        if method == "read-backend-diagnostic-log" {
            if let Some(dialog) = self.dialog.as_mut().filter(|d| d.kind == "backend-diagnostics" && d.target == id) {
                let content = result.get("content").and_then(Value::as_str).filter(|text| {
                    ok && result.get("sessionOnly").and_then(Value::as_bool) == Some(true)
                        && text.len() <= 8192 && text.lines().count() <= 40
                        && !text.chars().any(|c| c.is_control() && c != '\n')
                });
                dialog.detail = match content {
                    Some(text) => format!("{}\n\n{}", self.lang.text("Only backend results from this launcher session are shown."),
                        if text.is_empty() { self.lang.text("No backend results have been recorded yet.") } else { text.to_owned() }),
                    None => self.lang.t("ui.backend_diagnostics_could_not_be_opened_safely_8da774e"),
                };
            }
            self.paint(ui);
            return;
        }
        if method == "create-diagnostic-report" {
            let can_save = self.implemented("save-diagnostic-report") && self.companion_note.is_empty();
            if let Some(dialog) = self.dialog.as_mut().filter(|d| d.kind == "diagnostic-report" && d.target == id) {
                let content = result.get("content").and_then(Value::as_str).filter(|text| {
                    ok && !text.trim().is_empty() && text.len() <= crate::core_diagnostics::REPORT_LIMIT && !text.contains('\0')
                });
                dialog.detail = content.map(str::to_owned)
                    .unwrap_or_else(|| self.lang.text("The diagnostic preview is unavailable."));
                if content.is_none() { self.diagnostic_folder_scope=None; }
                if can_save && content.is_some() {
                    let token = result.get("exportToken").and_then(Value::as_str).filter(|token| {
                        token.len() == 36 && token.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
                    });
                    let name = result.get("name").and_then(Value::as_str).filter(|name| {
                        name.len() <= 80 && name.starts_with("nexus-diagnostics-") && name.ends_with(".txt")
                            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
                    });
                    if let Some((token, name)) = token.zip(name) {
                        self.diagnostic_export = Some((id.to_owned(), token.to_owned(), name.to_owned()));
                        dialog.confirm = Some(self.lang.t("ui.save_1509f56"));
                    }
                }
            }
            self.paint(ui);
            return;
        }
        if method == "save-diagnostic-report" {
            if !self.dialog.as_ref().is_some_and(|d| d.kind == "diagnostic-report" && d.target == label && d.busy) { return; }
            let expected = self.diagnostic_export.take();
            let saved = ok && result.get("saved")==Some(&Value::Bool(true)) && expected.as_ref().is_some_and(|(target, _, name)| {
                target == &label && result.get("name").and_then(Value::as_str) == Some(name.as_str())
            });
            if saved {
                self.dialog = None;
                self.toast(ui, "success", &self.lang.text("Diagnostic report saved."));
            } else {
                if let Some(dialog) = self.dialog.as_mut() { dialog.busy = false; dialog.confirm = None; }
                self.toast(ui, "error", &self.lang.text("The report could not be saved. Open a fresh diagnostic preview to retry."));
            }
            return;
        }
        if method=="runtime-family-check" {
            if !ok {
                let message=error.and_then(|e|e["message"].as_str()).unwrap_or("Published runtime could not be checked.");
                self.toast(ui,"error",&self.lang.text(message));
            }
            if label=="runtime-release:all" { self.check_runtime_release(ui,wire,"nexus-cachyos"); }
            self.paint(ui);return;
        }
        if method==crate::core_runtime_import::rollback::REVIEW {
            if !self.dialog.as_ref().is_some_and(|d|d.kind=="parity-review"&&d.target==id){return;}
            self.dialog=None;
            if ok && result["family"]==label && result["review"].as_str().is_some_and(|s|crate::core_backend_release::hex(s,64)) {
                let name=if label=="nexus"{"Standard"}else{"CachyOS"};
                let build=|k:&str|result[k].as_str().filter(|s|crate::core_backend_release::hex(s,64)).map(|s|&s[..12]).unwrap_or("?");
                let explanation=self.lang.text_cs("Only this runtime family changes. Games, saved data and prefix locations stay in place.","Změní se jen tato rodina runtime. Hry, savy a umístění prefixů zůstanou beze změny.");
                self.dialog=Some(DialogState{kind:"runtime-rollback-confirm".into(),target:json!([label,result["review"]]).to_string(),title:self.lang.text_cs("Return to the previous runtime?","Vrátit předchozí runtime?"),detail:format!("{name}: {} → {}\n\n{explanation}",build("current"),build("previous")),cancel:self.lang.t("ui.cancel_19766ed"),confirm:Some(self.lang.text_cs("Roll back","Vrátit verzi")),danger:None,busy:false});
            }else {
                let message=result["error"].as_str().or_else(||error.and_then(|e|e["message"].as_str())).unwrap_or("No verified previous runtime is available.");
                self.toast(ui,"error",&self.lang.text(message));
            }
            self.paint(ui);return;
        }
        if method=="cancel-runtime-family-import"{if !ok{let message=error.and_then(|e|e["message"].as_str()).unwrap_or("Runtime cancellation could not be confirmed.");self.toast(ui,"error",&self.lang.text(message));}self.paint(ui);return;}
        if matches!(method.as_str(),"runtime-family-import"|"runtime-family-install"|crate::core_runtime_import::rollback::APPLY) {
            if !self.dialog.as_ref().is_some_and(|d|d.kind=="runtime-import-running"&&d.target==id){return;}
            let published=method=="runtime-family-install";
            let rollback=method==crate::core_runtime_import::rollback::APPLY;
            let family=label.strip_prefix(if rollback{"runtime-rollback:"}else if published{"runtime-install:"}else{"runtime-import:"}).unwrap_or("");
            let success=ok&&Self::runtime_import_result_valid(result,family);
            let mut message=if success&&rollback {self.lang.text_cs("The previous runtime is active for this family.","V této rodině je aktivní předchozí runtime.")}else if success&&published {
                self.lang.text_cs("The verified runtime is active for this family. Games and saves stayed in place.","Ověřený runtime je pro tuto rodinu aktivní. Hry i uložené pozice zůstaly na místě.")
            }else if success{self.lang.text("Runtime imported and selected for this family. Existing games, prefixes, saves and global runtime selection were kept.")}else{
                let state=match result.get("committed").and_then(Value::as_bool){Some(false)=>"The active family selection was not changed.",Some(true)=>"The family selection was published. Verify its state before retrying; it was not rolled back automatically.",None=>"Publication could not be confirmed. Check the runtime selection before retrying."};
                let detail=result.get("error").and_then(Value::as_str).or_else(||error.and_then(|e|e["message"].as_str())).unwrap_or("Runtime import did not return a verified result.");format!("{}\n\n{}",self.lang.text(state),self.lang.text(detail))
            };
            if success&&published {
                if let Some(notice)=self.old_runtime_cleanup_notice(result["oldRuntimeCleanup"].as_str()) {
                    message.push_str("\n\n");message.push_str(&notice);
                }
            }
            self.dialog=Some(DialogState{kind:"runtime-import-result".into(),target:id.into(),title:if rollback {self.lang.text_cs("Runtime rollback","Návrat runtime")}else{self.lang.text(match (published,success){(true,true)=>"Runtime installed",(true,false)=>"Runtime installation needs attention",(false,true)=>"Runtime imported",(false,false)=>"Runtime import needs attention"})},detail:message,cancel:self.lang.t("ui.close_7d9eb7a"),confirm:None,danger:None,busy:false});self.refresh_settings_runtimes(ui,wire);self.paint(ui);return;
        }
        if method=="update-settings"&&label=="runtime-root"{
            if !self.dialog.as_ref().is_some_and(|d|d.kind=="runtime-root-saving"&&d.target==id){return;}
            if ok{let mut clone=self.snapshot.clone();clone.set("settings",Some(Json::from_value(result)));self.snapshot=clone;self.settings.runtime_root=result["runtimeRoot"].as_str().unwrap_or_default().into();self.dialog=None;self.refresh_settings_runtimes(ui,wire);}else{let message=error.and_then(|e|e["message"].as_str()).unwrap_or("Runtime folder could not be saved.");self.dialog=Some(DialogState{kind:"runtime-import-result".into(),target:id.into(),title:self.lang.text("Runtime folder save could not be confirmed"),detail:self.lang.text(message),cancel:self.lang.t("ui.close_7d9eb7a"),confirm:None,danger:None,busy:false});}self.paint(ui);return;
        }
        if method == "store-access" {
            self.store_access = ok.then(|| Json::from_value(result));
            self.paint(ui);
            return;
        }
        if matches!(method.as_str(), "check-game-updates" | "stop-game-update-check") {
            if label=="background-game-updates" {
                let retry = if !ok || result["cancelled"]==true || result["preempted"]==true {
                    Some(10)
                } else if !crate::notifications::stale_updates(&self.snapshot, chrono::Utc::now()).is_empty() {
                    // The preceding snapshot suppresses soft background failures.
                    // Retry stale eligible games later, not every UI tick.
                    Some(60)
                } else { None };
                if let Some(seconds)=retry {
                    self.notifications.next_updates=Some(std::time::Instant::now()+std::time::Duration::from_secs(seconds));
                }
                self.paint(ui);
                return;
            }
            if !ok {
                let message = error.and_then(|data| data.get("message")).and_then(Value::as_str)
                    .unwrap_or("The game update check could not finish.");
                self.toast(ui, "error", &self.lang.text(message));
            } else if method == "check-game-updates" {
                let message = if result.get("cancelled").and_then(Value::as_bool) == Some(true) {
                    self.lang.text("Update check stopped.")
                } else { self.lang.t("ui.update_check_finished_3f30d8a") };
                self.toast(ui, "info", &message);
            }
            self.paint(ui);
            return;
        }
        if matches!(method.as_str(), "component-updates-apply" | "component-updates-retry") {
            if !self.dialog.as_ref().is_some_and(|dialog| dialog.kind == "component-update-running" && dialog.target == label) { return; }
            self.component_update_retry = None;
            let plan = self.component_update_plan.as_ref();
            let verified = ok && result.get("planId").and_then(Value::as_str) == Some(label.as_str());
            let mut detail = if verified {
                self.component_update_result(plan, result)
            } else {
                self.lang.text(error.and_then(|data| data.get("message")).and_then(Value::as_str)
                    .unwrap_or("Component update results could not be verified."))
            };
            let mut confirm = None;
            if verified && self.implemented("component-updates-retry") {
                if let Some((item, name, committed)) = plan.filter(|plan|plan.text("scope")!=Some("backend") || !snapshot::component_plan_expired(plan))
                    .and_then(|plan| Self::retry_component(plan, result)) {
                    let action = self.lang.text(if committed { "Verify activation" } else { "Retry component" });
                    detail = format!("{action}: {name}\n\n{detail}");
                    self.component_update_retry = Some(item);
                    confirm = Some(action);
                }
            }
            let restart=verified && result["restartRequired"]==true;
            if restart && confirm.is_none() {
                confirm=Some(self.lang.text_cs("Restart Nexus","Restartovat Nexus"));
            }
            if self.component_update_retry.is_none() { self.component_update_plan = None; }
            self.dialog = Some(DialogState { kind: if restart&&self.component_update_retry.is_none(){"component-restart"}else{"component-update-result"}.into(), target: label,
                title: self.lang.text("Component update results"), detail, cancel: self.lang.t("ui.close_7d9eb7a"),
                confirm, danger: None, busy: false });
            self.paint(ui);
            return;
        }
        if method == "game-update-preview" {
            if !self.update_preview_request.as_ref().is_some_and(|(request,_,_)|request==id){return;}
            let Some((request, game_id, scope)) = self.update_preview_request.take() else { return };
            if request != id || !self.dialog.as_ref().is_some_and(|d| d.kind == "game-update-loading" && d.target == game_id) {
                return;
            }
            self.dialog = None;
            if self.update_ui_scope(&game_id).as_deref() != Some(scope.as_str()) {
                self.paint(ui);
                return;
            }
            let version = |key| result.get(key).and_then(Value::as_str).filter(|text| {
                text.len() <= 23 && text.split('.').count() == 4 && text.split('.').all(|part| {
                    !part.is_empty() && part.bytes().all(|c| c.is_ascii_digit()) && part.parse::<u16>().is_ok()
                })
            });
            if ok&&result.get("gameId").and_then(Value::as_str)==Some(game_id.as_str())&&result.get("canApply")==Some(&Value::Bool(false)){
                if let Some((installed,latest))=version("installedVersion").zip(version("latestVersion")){
                    self.update_confirmation=None;let reason=result.get("reason").and_then(Value::as_str).unwrap_or("Applying game updates is unavailable.");self.dialog=Some(DialogState{kind:"game-update-info".into(),target:game_id,title:self.lang.text("Game update"),detail:format!("{installed} → {latest}\n\n{}",self.lang.text(reason)),cancel:self.lang.text("Close"),confirm:None,danger:None,busy:false});self.paint(ui);return;
                }
            }
            let token = result.get("token").and_then(Value::as_str).filter(|token| !token.is_empty() && token.len() <= 128);
            let verified = (ok && self.implemented("update-installed-game") && result.get("gameId").and_then(Value::as_str) == Some(game_id.as_str())
                && result.get("retainsOriginal").and_then(Value::as_bool) == Some(true))
                .then(|| version("installedVersion").zip(version("latestVersion")).zip(token)).flatten();
            let (kind, detail, confirm) = if let Some(((installed, latest), token)) = verified {
                self.update_confirmation = Some((token.to_owned(), scope, std::time::Instant::now()));
                ("game-update-confirm", format!("{installed} → {latest}\n\n{}", self.lang.text("The update downloads a full replacement. The original game folder is kept and the runtime prefix is unchanged.")),
                    Some(self.lang.text("Download update")))
            } else {
                ("game-update-unavailable", self.lang.text(error.and_then(|data| data.get("message")).and_then(Value::as_str)
                    .unwrap_or("The game update could not be prepared.")), None)
            };
            let cancel = if confirm.is_some() { self.lang.t("ui.cancel_19766ed") } else { self.lang.text("Close") };
            self.dialog = Some(DialogState { kind: kind.into(), target: game_id, title: self.lang.text("Game update"), detail,
                cancel, confirm, danger: None, busy: false });
            self.paint(ui);
            return;
        }
        if method == "update-installed-game" {
            if !ok {
                let message = error.and_then(|data| data.get("message")).and_then(Value::as_str).unwrap_or("The game update failed.");
                self.toast(ui, "error", &self.lang.text(message));
            } else if result.get("status").and_then(Value::as_str) == Some("queued") {
                self.queue_updates=true;self.navigate_live(ui, wire, "downloads");
            } else if result.get("status").and_then(Value::as_str) == Some("complete") {
                self.toast(ui, "info", &self.lang.text("Game update complete."));
            } else {
                self.paint(ui);
            }
            return;
        }
        if method == "game-content" {
            if !self.content.open || self.content.request.as_deref() != Some(id) { return; }
            self.content.request = None;
            self.content.loading = false;
            if ok && result.get("gameId").and_then(Value::as_str) == Some(self.content.game_id.as_str()) {
                self.content.plan = Some(Json::from_value(result));
            } else if !ok && error.and_then(|data|data["code"].as_str())==Some(crate::core_game_content::TRANSFER_BUSY)
                && self.library_profile_active() {
                self.content.waiting_for_transfer = true;
            } else {
                self.content.error = Some(error.and_then(|data| data.get("message")).and_then(Value::as_str)
                    .unwrap_or("Related content could not be verified for this installation.").to_owned());
            }
            self.paint(ui);
            return;
        }
        if matches!(method.as_str(), "pause-download" | "resume-download") {
            if !ok {
                let message = error.and_then(|data| data.get("message")).and_then(Value::as_str)
                    .unwrap_or("Could not change the download state.");
                self.toast(ui, "error", &self.lang.text(message));
            }
            self.paint(ui);
            return;
        }
        if matches!(method.as_str(), "add-game-library" | "set-default-game-library" | "remove-game-library") {
            if !ok {
                let message=error.and_then(|e|e.get("message")).and_then(Value::as_str).unwrap_or("The game library could not be changed.");
                self.toast(ui,"error",&self.lang.text(message));
            } else {self.toast(ui,"info",&self.lang.text("Game libraries saved. Existing games were not moved."));}
            self.paint(ui);return;
        }
        if matches!(method.as_str(), "start-install" | "install-game-content") {
            if !ok {
                let message = error.and_then(|data| data.get("message")).and_then(Value::as_str).unwrap_or("The installation failed.");
                self.toast(ui, "error", &self.lang.text(message));
            } else if method=="start-install" && result["status"]=="queued" && (self.library_install_active() || self.game_delays_installs()) {
                self.toast(ui,"success",&self.lang.text_cs("Added to the download queue.","Přidáno do fronty stahování."));
            }
            self.paint(ui);
            return;
        }
        if method == "install-plan" {
            if self.package_request.as_ref().map(|pending| pending.0.as_str()) != Some(id) { return; }
            let (_, product_id, identity, retry, view) = self.package_request.take().unwrap();
            let owns_dialog = self.dialog.as_ref().is_some_and(|dialog| dialog.kind == "package-checking" && dialog.target == id);
            if owns_dialog { self.dialog = None; }
            if !owns_dialog || self.picker.is_some() || view != self.package_view() {
                // A cancelled preview or a different detail must stay closed.
                self.paint(ui);
                return;
            }
            if !self.package_origin_current(&product_id, &identity, retry.as_deref()) {
                self.toast(ui, "error", &self.lang.text_cs("The Store account or selection changed. Try again.", "Účet Microsoft Store nebo výběr se změnil. Zkus to znovu."));
                self.paint(ui);
                return;
            }
            if ok && result.get("rootProductId").and_then(Value::as_str) == Some(product_id.as_str()) {
                let plan = Json::from_value(result);
                let choices: Vec<_> = plan.items("choices").iter().filter_map(|item| {
                    let key = item.text("contentId")?;
                    let title = item.text("title")?;
                    let name = match item.child("downloadBytes").and_then(Json::as_number) {
                        Some(size) => format!("{title} · {:.1} GiB", size / 1_073_741_824.0),
                        None => title.to_owned(),
                    };
                    Some((key.to_owned(), name, false))
                }).collect();
                self.package_scope = plan.text("market").map(|market| PackageScope {
                    product: product_id.clone(), market: market.to_owned(), identity, retry, plan: plan.clone(),
                    library:plan.child("gameLibraries").and_then(|v|v.text("defaultId")).unwrap_or("default").to_owned(),content:String::new(),addons:Vec::new(),
                });
                if choices.is_empty() {
                    let note = plan.text("unavailableReason").unwrap_or("No supported Windows.Desktop MSIXVC package was found for this Store offer.");
                    self.package_scope=None;
                    self.dialog=Some(DialogState{kind:"unsupported-install".into(),target:product_id,title:self.lang.t("ui.unsupported_5432465"),detail:self.lang.text(note),cancel:self.lang.t("ui.close_7d9eb7a"),confirm:None,danger:None,busy:false});
                } else if choices.len() == 1 {
                    self.show_package_preview(&choices[0].0, &choices[0].1, "Windows.Desktop · MSIXVC");
                } else {
                    self.picker = Some(PickerState { kind: "install-package".into(), title: self.lang.t("ui.choose_files_to_install_4a6019d"), options: choices });
                }
            } else {
                let message = error.and_then(|data| data.get("message")).and_then(Value::as_str).unwrap_or("Store packages could not be resolved. Try again later.");
                self.toast(ui,"error",&self.lang.text(message));
            }
            self.paint(ui);
            return;
        }
        if method == "account-library" {
            if self.library_request.as_deref() != Some(id) {
                self.pending_kind.remove(id);
                return;
            }
            self.library_request = None;
            self.library.loading = false;
            if !self.library_available() || self.library_identity() != self.library.loaded_identity {
                self.pending_kind.remove(id);
                self.ensure_library(ui, wire);
                self.paint(ui);
                return;
            }
            if !ok {
                let more=self.pending_kind.remove(id).as_deref()==Some("library-more");
                let code=error.and_then(|value|value["code"].as_str());
                if code == Some(crate::core::LIBRARY_PROFILE_BUSY) && self.library_profile_active() {
                    self.library.refresh_after_install = true;
                    self.paint(ui);
                    return;
                }
                if more && code==Some("LIBRARY_CURSOR_EXPIRED") && !self.library.cursor_recovered {
                    self.library.cursor_recovered=true;
                    self.load_library_page(ui,wire,true);
                    return;
                }
                if code==Some("LIBRARY_CHANGED") {self.library.page=None;}
                let message=match code {
                    Some("LIBRARY_CURSOR_EXPIRED"|"LIBRARY_CHANGED") => self.lang.text_cs("Could not refresh your Library.","Knihovnu se nepodařilo obnovit."),
                    _ => self.lang.text(error.and_then(|value|value["message"].as_str()).unwrap_or("The account library could not be loaded.")),
                };
                self.library.error=Some(message);
                self.paint(ui);
                return;
            }
        }
        if matches!(method.as_str(), GAME_FOLDER | SAVE_FOLDER | DOWNLOAD_FOLDER | RUNTIME_FOLDER | BACKEND_FOLDER) {
            let Some((request, target, expected_method)) = &self.game_folder_query else { return };
            if request != id || method != *expected_method { return; }
            let expected_method = *expected_method;
            let valid = result.get("id").and_then(Value::as_str) == Some(target.as_str())
                && (expected_method != RUNTIME_FOLDER || self.page=="settings"
                    && self.runtime_import_root().as_deref()==Some(target.as_str())
                    && result["folder"].as_str()==Some(target.as_str()))
                && (expected_method!=BACKEND_FOLDER || self.page=="settings" && self.snapshot.flag("nativeBackendManaged")==Some(true));
            self.game_folder_query = None;
            let outcome = if !ok {
                Err(error.and_then(|data| data.get("message")).and_then(Value::as_str)
                    .unwrap_or("The folder could not be resolved.").to_owned())
            } else if let Some(folder) = result.get("folder").and_then(Value::as_str).filter(|_| valid) {
                let identity = |name| result.get(name).and_then(Value::as_str).and_then(|value| value.parse::<u64>().ok());
                match (identity("device"),identity("inode")){
                    (Some(device),Some(inode))=>crate::platform::game_folder::request(folder.to_owned(),Some((device,inode))),
                    _=>Err("The launcher did not verify the installation folder.".into()),
                }
            } else {
                Err("The companion returned a mismatched folder.".into())
            };
            match outcome {
                Ok(receive) => self.game_folder_result = Some((receive, expected_method)),
                Err(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
            }
            self.paint(ui);
            return;
        }
        if matches!(label.as_str(),"account-management"|"saved-account-list"|"saved-account-use"|"saved-account-forget") {
            if ok && label=="saved-account-use" {self.toast(ui,"success",&self.lang.t("ui.account_switched_6a2e91c"));}
            if ok && label=="saved-account-forget" {self.toast(ui,"success",&self.lang.t("ui.account_forgotten_c05d7e3"));}
            if !ok {
                let reason=error.and_then(|e|e["message"].as_str()).unwrap_or("Saved accounts could not be checked.");
                self.toast(ui,"error",&self.lang.text(reason));
            }
            self.paint(ui);return;
        }
        if crate::core_saved_players::METHODS.contains(&method.as_str()) {
            if method == crate::core_saved_players::READ {
                if !matches!(&self.saved_players_read, SavedPlayersRead::Pending(request) if request == id) {
                    self.paint(ui);
                    return;
                }
                self.saved_players_read = SavedPlayersRead::Checked(ok.then(|| Json::from_value(result)));
            } else if method == crate::core_saved_players::FORGET && matches!(self.saved_players_read, SavedPlayersRead::Checked(_)) {
                // Forget does not switch roles. Accept only the new readback,
                // not the old row, while waiting for the matching snapshot.
                self.saved_players_read = SavedPlayersRead::Checked(ok.then(|| Json::from_value(result)));
            }
            if !ok {
                let message=error.and_then(|e|e["message"].as_str()).unwrap_or("Saved Xbox players could not be checked.");
                self.toast(ui,"error",&self.lang.text(message));
            } else if method==crate::core_saved_players::USE {
                self.toast(ui,"success",&self.lang.text_cs("Xbox player switched.","Xbox hráč přepnut."));
            } else if method==crate::core_saved_players::FORGET {
                self.toast(ui,"success",&self.lang.text_cs("Saved Xbox player forgotten.","Uložený Xbox hráč byl zapomenut."));
            }
            self.paint(ui);return;
        }
        if method==crate::core_logout::METHOD {
            let player_only=label=="sign-out-player";
            if ok && result["player"].is_null() && (result["stored"]==false || (player_only && result["stored"]==true)) {
                let message=if player_only {self.lang.t("ui.player_account_signed_out_6752e8f")}
                    else {self.lang.text("Signed out. Games and saves were kept.")};
                self.toast(ui,"success",&message);
            } else {
                let message=error.and_then(|value|value["message"].as_str()).unwrap_or("Sign-out could not be verified. Refresh your account status.");
                self.toast(ui,"error",&self.lang.text(message));
            }
            self.paint(ui);
            return;
        }
        match method.as_str() {
            crate::core_save_import::PREVIEW => {
                if label=="save-import-auto" && ok && result["gameCount"].as_u64().unwrap_or(0)>0 {
                    self.save_import_offer=Some(result.clone());
                }
                return;
            }
            crate::core_save_import::APPLY => {
                if self.dialog.as_ref().is_some_and(|d|d.kind=="save-import-running"&&d.target==id){
                    let (title,detail)=if ok {
                        let count=result["imported"].as_u64().unwrap_or(0);
                        let (title,note)=if result["activationPending"]==true {
                            (self.lang.text_cs("Saved data copied","Uložená data byla zkopírována"),
                             self.lang.text_cs("Nexus will use the copies when you first select Play with a compatible Nexus runtime installed. Your original saves were kept as a backup.",
                                               "Nexus použije kopie při prvním spuštění hry s nainstalovaným kompatibilním runtime Nexusu. Původní uložená data zůstala jako záloha."))
                        } else {
                            (self.lang.text_cs("Saved data imported","Uložená data byla importována"),
                             self.lang.text_cs("These games will now use the folders in Nexus. Your original saves were kept as a backup.","Tyto hry teď používají složky v Nexusu. Původní uložená data zůstala jako záloha."))
                        };
                        (title,format!("{} {count}\n\n{note}",self.lang.text_cs("Game prefixes copied:","Zkopírováno herních prefixů:")))
                    } else {
                        let reason=error.and_then(|e|e["message"].as_str()).map(|text|self.lang.text(text)).unwrap_or_else(||
                            self.lang.text_cs("The import could not be confirmed. The original saves were kept.","Import se nepodařilo potvrdit. Původní uložená data zůstala beze změny."));
                        let retry=self.lang.text_cs("Restart Nexus to review the saved data again.","Pokud chceš uložená data znovu zkontrolovat, restartuj Nexus.");
                        (self.lang.text_cs("Import did not finish","Import se nedokončil"),format!("{reason}\n\n{retry}"))
                    };
                    self.dialog=Some(DialogState{kind:"save-import-result".into(),target:String::new(),title,detail,cancel:self.lang.t("ui.close_7d9eb7a"),confirm:None,danger:None,busy:false});
                }
                self.paint(ui);return;
            }
            crate::core_save_import::DISMISS | crate::core_save_import::CANCEL => {self.paint(ui);return;}
            _=>(),
        }
        if matches!(method.as_str(), "login" | "account-refresh" | "cancel-login" | "set-signin-browser") {
            if method == "account-refresh" { self.finish_startup_account(ui); }
            if ok && label=="login-player" && result["player"].is_string() {
                // A new sign-in can replace the credential even when its
                // display name (and therefore the projected role) is unchanged.
                self.saved_players_read = SavedPlayersRead::Idle;
                if result["playerSaved"] == false {
                    self.toast(ui, "info", &self.lang.text_cs("Xbox player signed in, but this sign-in could not be saved on this device.",
                        "Hráč Xbox je přihlášený, ale přihlášení se nepodařilo uložit v tomto zařízení."));
                } else {
                    self.toast(ui,"success",&self.lang.t("ui.player_account_signed_in_ac36aa2"));
                }
            }
            if !ok {
                let message = error.and_then(|value| value.get("message")).and_then(Value::as_str)
                    .unwrap_or("The account operation failed.");
                self.toast(ui, "error", &self.lang.text(message));
            }
            self.paint(ui);
            return;
        }
        if matches!(method.as_str(), "remove-download" | "clear-finished-downloads") && ok {
            let message = if method == "clear-finished-downloads" {
                self.lang.t("ui.finished_queue_entries_cleared_game_files_were_k_230b4d1")
            } else {
                self.lang.text("Entry removed from the install queue. Files were kept.")
            };
            self.toast(ui, "success", &message);
            return;
        }
        if method == "game-activity" {
            if self.detail.activity_request.as_deref() != Some(id) { return; }
            self.detail.activity_request = None;
            self.detail.activity_loading = false;
            if let Some(key)=self.detail.activity_key.take() {
                if self.detail_activity_key(&self.snapshot).as_ref()!=Some(&key) {self.paint(ui);return;}
                if ok {
                    self.remember_activity(&key,result);
                    self.activity_cache.retain(|(old,_,_)|old!=&key);
                    if result["status"]=="available" {
                        if self.activity_cache.len()>=24 {self.activity_cache.remove(0);}
                        self.activity_cache.push((key,std::time::Instant::now(),Json::from_value(result)));
                    }
                }
            }
            if ok {self.detail.activity=Some(Json::from_value(result));}
            else if self.detail.activity.is_none() {self.detail.activity=Some(Json::from_value(&json!({"status":"error"})));}
            else if let Some(cached)=self.detail.activity.as_mut() {cached.set("cached",Some(Json::Bool(true)));}
            self.paint(ui);
            return;
        }
        if method == "game-achievements" {
            if self.detail.achievements_request.as_deref() != Some(id) { return; }
            self.detail.achievements_request = None;
            self.detail.achievements_loading = false;
            if !ok || result.get("status").and_then(Value::as_str) != Some("available") {
                self.detail.achievements_open = false;
            }
            self.detail.achievements_revealed.clear();
            self.detail.achievements = Some(if ok { Json::from_value(result) } else { Json::from_value(&json!({ "status": "error" })) });
            self.paint(ui);
            return;
        }
        if label == "home-art" && matches!(method.as_str(), "game-details" | crate::core_catalog::ARTWORK) {
            let mut changed = false;
            let rows = if !ok { &[][..] }
                else if method == crate::core_catalog::ARTWORK { result["products"].as_array().map(Vec::as_slice).unwrap_or_default() }
                else { std::slice::from_ref(result) };
            for art in self.home_art.iter_mut().filter(|art| art.request.as_deref() == Some(id)) {
                art.request = None;
                if let Some(row) = rows.iter().find(|row| row["productId"].as_str() == Some(art.product_id.as_str())) {
                    art.details = Some(Json::from_value(row));
                    changed = true;
                }
                if error.is_some_and(|value| value["code"] == "CATALOG_BUSY" || value["retryable"] == true) {
                    art.retry = !art.retried;
                    self.home_art_retry_at = Some(std::time::Instant::now() + std::time::Duration::from_millis(550));
                }
            }
            if changed { self.paint(ui); }
            self.refresh_home_art(ui, wire);
            return;
        }
        if method == "game-details" {
            if label != "detail-metadata" || !self.detail.open || self.detail.metadata_request.as_deref() != Some(id) { return; }
            self.detail.metadata_request = None;
            self.detail.metadata_loading = false;
            // A missing public record or mismatched product must leave the
            // saved game or catalog card's own title and description in place.
            let details = Json::from_value(result);
            self.detail.metadata = (ok && !self.detail.product_id.is_empty()
                && details.text("productId") == Some(self.detail.product_id.as_str())).then_some(details);
            self.paint(ui);
            return;
        }
        if let Some(home) = self.home_runtime.as_mut() {
            if method == "game-runtime-readiness" && home.readiness_request.as_deref() == Some(id) {
                home.readiness_request = None;
                home.ready = ok.then(||result.as_bool().or_else(||result["ready"].as_bool())).flatten();
                self.paint(ui);
                return;
            }
            if method == "game-launch-options" && home.options_request.as_deref() == Some(id) {
                home.options_request = None;
                home.vc_blocks_play = ok && result.get("vcBlocksPlay").and_then(Value::as_bool) == Some(true);
                home.cloud_components_verified=ok&&result["cloudSync"]=="components-verified";
                self.paint(ui);
                return;
            }
        }
        if matches!(method.as_str(), "game-runtime-readiness" | "game-launch-options") {
            let expected = if method == "game-runtime-readiness" {
                &mut self.detail.runtime_ready_request
            } else {
                &mut self.detail.launch_options_request
            };
            if expected.as_deref() != Some(id) { return; }
            *expected = None;
            if method == "game-runtime-readiness" {
                self.detail.runtime_ready = ok.then(||result.as_bool().or_else(||result["ready"].as_bool())).flatten();
                self.detail.runtime_problem = if ok {result["reason"].as_str()}else{error.and_then(|value|value["message"].as_str())}.map(str::to_owned);
            } else if ok {
                self.detail.launch_options = Some(Json::from_value(result));
            }
            self.paint(ui);
            return;
        }
        if method=="cancel-steam-shortcut"{self.paint(ui);return;}
        if matches!(method.as_str(),"prepare-steam-shortcut"|"add-to-steam"){
            if !self.dialog.as_ref().is_some_and(|d|d.target==id&&matches!(d.kind.as_str(),"steam-preparing"|"steam-running")){return;}
            self.dialog=None;
            if !ok{let reason=error.and_then(|e|e.get("message")).and_then(Value::as_str).unwrap_or("Steam did not confirm this shortcut.");self.toast(ui,"error",&self.lang.text(reason));}
            else if method=="prepare-steam-shortcut"{
                if let Some((ticket,options))=Self::steam_options(result){
                    self.steam_choice=Some((id.to_owned(),ticket));let scope=format!("steam-target:{id}");
                    if options.len()==1{let ticket=self.take_steam_choice(&scope).unwrap();self.send_steam_choice(ui,wire,ticket,&options[0].0);}else{self.picker=Some(PickerState{kind:scope,title:self.lang.text("Choose Steam destination"),options});}
                }else{self.toast(ui,"error",&self.lang.text("Steam returned an invalid destination choice."));}
            }else if Self::steam_uri_valid(result){self.toast(ui,"success",&self.lang.text("Shortcut confirmed in Steam."));}
            else{self.toast(ui,"error",&self.lang.text("Steam did not confirm a shortcut ID."));}
            self.paint(ui);return;
        }
        if method=="create-game-shortcut"{
            let saved=ok&&result.as_str().is_some_and(|s|std::path::Path::new(s).is_absolute()&&s.ends_with(".desktop"));
            if saved{self.toast(ui,"success",&self.lang.text("Game shortcut created."));}else{
                let reason=error.and_then(|e|e.get("message")).and_then(Value::as_str).unwrap_or("The game shortcut could not be created.");self.toast(ui,"error",&self.lang.text(reason));
            }
            self.paint(ui);return;
        }
        if matches!(method.as_str(), EXPORT_FOLDER_SHORTCUT | EXPORT_DETAIL_SHORTCUT | EXPORT_APPLICATION_SHORTCUT | EXPORT_DESKTOP_SHORTCUT | EXPORT_STEAM_SHORTCUT) {
            if ok {
                let message = if method == EXPORT_STEAM_SHORTCUT {
                    "Steam shortcut file saved under private shortcut-exports. Steam was not changed."
                } else if method == EXPORT_DESKTOP_SHORTCUT {
                    "Game details shortcut saved on the private desktop. Your desktop was not changed."
                } else if method == EXPORT_APPLICATION_SHORTCUT {
                    "Game added to the private applications menu. The system menu was not changed."
                } else if method == EXPORT_DETAIL_SHORTCUT {
                    "Game details shortcut saved in the private profile, under shortcut-exports."
                } else { "Folder shortcut saved in the private profile, under shortcut-exports." };
                self.toast(ui, "success", &self.lang.text(message));
            } else {
                let detail = error.and_then(|data| data.get("message")).and_then(Value::as_str).unwrap_or("The shortcut could not be exported.");
                self.toast(ui, "error", &self.lang.text(detail));
            }
            self.paint(ui);
            return;
        }
        if method == crate::core::GAME_REMOVAL_PREVIEW {
            let Some((_,target,path))=self.remove_preview_request.take_if(|(request,_,_)|request==id) else {return;};
            let current=self.snapshot.items("games").iter().any(|row|row.text("id")==Some(&target)&&row.text("path")==Some(&path));
            let delete=self.implemented(crate::core::GAME_DELETE_FILES);
            let Some(dialog)=self.dialog.as_mut().filter(|dialog|dialog.kind=="remove-checking"&&dialog.target==target) else {return;};
            if !current {
                self.dialog=None;
                self.toast(ui,"info",&self.lang.text_cs("The game folder changed. Nothing was removed.","Složka hry se změnila. Nic se neodebralo."));
                self.paint(ui);
                return;
            }
            dialog.kind="remove".into();
            dialog.confirm=Some(self.lang.text("Remove from library"));
            if delete && ok && result["id"]==target && result["path"]==path && matches!(result["kind"].as_str(),Some("managed-inventory"|"imported-inventory")) && result["packageEvidence"]=="matches" {
                if let Some(review)=result["deleteReview"].as_str().filter(|s|!s.is_empty()&&s.len()<=200&&s.bytes().all(|b|b.is_ascii_digit()||matches!(b,b':'|b'-'))) {
                    self.remove_delete_review=Some((target.clone(),review.to_owned()));
                    dialog.danger=Some(self.lang.text_cs("Delete files permanently…","Trvale smazat soubory…"));
                }
            }
            let fallback=self.lang.text_cs("The installation folder could not be reviewed. No files will be deleted.","Obsah instalační složky se nepodařilo ověřit. Žádné soubory se nesmažou.");
            let note=if ok && result["id"]==target && result["path"]==path {
                match result["kind"].as_str() {
                    Some("library-only")=>self.lang.text_cs("This folder could not be verified for safe file removal. Its contents are left alone.","Složku se nepodařilo ověřit pro bezpečné odebrání souborů. Její obsah zůstane beze změny."),
                    Some("managed-inventory"|"imported-inventory")=>{
                        match (result["files"].as_u64(),result["logicalBytes"].as_u64(),result["separateAddOns"].as_u64()) {
                            (Some(files),Some(size),Some(addons)) if files<=200_000 && size<=4*1024_u64.pow(4) && addons<=128=>{
                                let size=if size>=1_073_741_824 {format!("{:.2} GiB",size as f64/1_073_741_824.)}
                                    else if size>=1_048_576 {format!("{:.1} MiB",size as f64/1_048_576.)} else {format!("{size} B")};
                                let folder=self.lang.text_cs("Installation folder","Instalační složka");
                                let files_label=self.lang.text_cs("Files","Soubory");
                                let addons_label=self.lang.text_cs("Separate add-ons not included in this size","Samostatné doplňky nezapočítané do velikosti");
                                let review=match result["packageEvidence"].as_str() {
                                    Some("matches") if result["kind"]=="imported-inventory"=>self.lang.text_cs("The imported game folder was verified.","Složka importované hry byla ověřena."),
                                     Some("matches")=>self.lang.text_cs("The installer’s recorded files match the installation.","Soubory zaznamenané instalátorem odpovídají instalaci."),
                                    Some("unverified")=>self.lang.text_cs("The installer’s file record could not be confirmed.","Záznam souborů instalátoru se nepodařilo potvrdit."),
                                    _=>String::new(),
                                };
                                let summary=format!("{folder}: {size} · {files_label}: {files}\n{addons_label}: {addons}");
                                if review.is_empty() {summary} else {format!("{summary}\n{review}")}
                            }
                            _=>fallback,
                        }
                    }
                    _=>fallback,
                }
            } else if !ok {
                error.and_then(|error|error["message"].as_str()).map(|message|self.lang.text(message)).unwrap_or(fallback)
            } else {fallback};
            dialog.detail=format!("{}\n\n{path}\n{note}",Self::remove_library_note(&self.lang));
            self.paint(ui);
            return;
        }
        if matches!(method.as_str(),"remove-game"|crate::core::GAME_DELETE_FILES) {
            let moved=method==crate::core::GAME_DELETE_FILES;
            let Some((request, target)) = self.remove_game_request.as_ref() else { return };
            if request != id { return; }
            let target = target.clone();
            self.remove_game_request = None;
            if ok && result.get("id").and_then(Value::as_str) == Some(target.as_str()) && (!moved || result["deletedFiles"]==true) {
                self.dialog = None;
                if self.detail.kind == "game" && self.detail.id == target {
                    self.detail.close();
                    self.navigate(ui, "library");
                }
                let message=if moved {self.lang.text_cs("Game files permanently deleted.","Soubory hry byly trvale smazány.")}
                    else {self.lang.text("Game removed from the library. Files and saves kept.")};
                self.toast(ui,"success",&message);
            } else if let Some(dialog) = self.dialog.as_mut().filter(|dialog| matches!(dialog.kind.as_str(),"remove"|"delete-files-confirm") && dialog.target == target) {
                dialog.busy = false;
                let detail = error.and_then(|data| data.get("message")).and_then(Value::as_str).unwrap_or("Could not confirm removal from the library.");
                dialog.detail = self.lang.text(detail);
            }
            self.paint(ui);
            return;
        }
        if method == "download-cancel-options" {
            if self.cancel_options_request.as_deref()!=Some(id){return;}
            self.cancel_options_request=None;
            if !self.cancellable_download(&label).is_some_and(|(_,scope)|Some(&scope)==self.cancel_download_scope.as_ref()) {return;}
            let Some(dialog)=self.dialog.as_mut().filter(|d|d.kind=="cancel-download"&&d.target==label&&!d.busy) else{return;};
            if let Some(path)=result["path"].as_str().filter(|path|ok && result["id"]==label && self.cancel_download_scope.as_ref().is_some_and(|scope|scope[1]==*path)) {
                if let Some(token)=result["dismissReview"].as_str() {
                    self.cancel_dismiss_review=Some((label.clone(),path.into(),token.into()));
                    dialog.confirm=Some(self.lang.text_cs("Remove from Downloads","Odebrat ze stahování"));
                }
                if let Some(token)=result["review"].as_str() {
                    self.cancel_delete_checked=false;
                    let detail=if self.cancel_dismiss_review.is_some(){self.lang.text_cs("Remove this entry without deleting its files, or permanently delete this incomplete installation.","Odeber položku bez mazání souborů, nebo tuto neúplnou instalaci trvale smaž.")}
                        else{self.lang.text_cs("Keep the downloaded files for a later retry, or permanently delete this incomplete installation.","Ponech stažené soubory pro pozdější pokračování, nebo tuto neúplnou instalaci trvale smaž.")};
                    dialog.detail=format!("{detail}\n\n{path}");
                    dialog.danger=Some(self.lang.text_cs("Cancel and delete files","Zrušit a smazat soubory"));
                    self.cancel_delete_review=Some((label,path.into(),token.into()));
                }else if let Some(reason)=result["deleteBlocked"].as_str() {
                    let note=if reason==crate::core::game_removal::DOWNLOAD_PROTECTED {
                        self.lang.text_cs(reason,"Složka může obsahovat savy nebo osobní soubory. Soubory zůstanou zachované.")
                    }else{self.lang.text(reason)};
                    dialog.detail=format!("{note}\n\n{path}");
                    dialog.danger=None;
                    self.cancel_delete_review=None;
                }
            }
            self.paint(ui);return;
        }
        if method == "cancel-download" {
            if self.cancel_download_request.as_deref() != Some(id) { return; }
            self.cancel_download_request = None;
            self.cancel_delete_checked=false;
            self.cancel_delete_needs_confirmation=false;
            let was_deleting=std::mem::take(&mut self.cancel_download_deleting);
            if ok {
                self.dialog = None;
                self.cancel_download_scope = None;
                self.cancel_options_request=None;
                self.cancel_delete_review=None;
                self.cancel_dismiss_review=None;
                let note=if result["removedFromDownloads"]==true {self.lang.text_cs("Removed from Downloads. Files were kept.","Položka byla odebrána ze stahování. Soubory zůstaly zachované.")}
                    else if result["keptFiles"]==false {self.lang.text_cs("Download cancelled and files deleted.","Stahování bylo zrušeno a soubory smazány.")}else{self.lang.text("Download cancelled. Files and checkpoints kept.")};
                self.toast(ui,"success",&note);
            } else if let Some(dialog) = self.dialog.as_mut().filter(|dialog| dialog.kind=="cancel-download") {
                dialog.busy = false;
                if was_deleting {dialog.danger=None;self.cancel_delete_review=None;}
                let detail = error.and_then(|data| data.get("message")).and_then(Value::as_str).unwrap_or("Could not cancel this download.");
                dialog.detail = self.lang.text(detail);
            }
            self.paint(ui);
            return;
        }
        if method=="launch-game" {
            if let Some(outcome)=self.shortcut_launch_results.get_mut(id){*outcome=Some(ok);}
            if !ok && error.and_then(|e|e["message"].as_str())==Some(crate::core_cloud_diagnostics::REVIEW_BEFORE_PLAY)
                && self.open_cloud_launch_review(ui) {return;}
            if !ok && error.is_some_and(|e|e["code"]==crate::core_battleye::CONSENT_CODE) {
                if let Some(game)=label.strip_prefix("launch:").filter(|game|snapshot::game(&self.snapshot,game).is_some_and(|g|g.ready())) {
                    if self.dialog.is_none() {
                        self.dialog=Some(DialogState {
                            kind:"battleye-install-confirm".into(), target:game.into(),
                            title:self.lang.text_cs("Install BattlEye?","Nainstalovat BattlEye?"),
                            detail:self.lang.text_cs("Nexus will download the standalone BattlEye component (~9 MB) from the Lutris GitHub release, verify it, and start the game.","Nexus stáhne samostatnou komponentu BattlEye (asi 9 MB) z GitHub vydání Lutrisu, ověří ji a spustí hru."),
                            cancel:self.lang.t("ui.cancel_19766ed"),
                            confirm:Some(self.lang.text_cs("Install and play","Nainstalovat a hrát")),
                            danger:None, busy:false,
                        });
                        self.paint(ui);
                        return;
                    }
                }
            }
            if label.strip_prefix("launch:").is_some_and(|game|!game.is_empty()&&self.detail.id==game) {
                self.detail.error=if ok {None}else{Some(error.and_then(|value|value["message"].as_str()).unwrap_or("The game could not be started.").to_owned())};
                self.paint(ui);
            }
            if ok {if let Some(warning)=result.get("languageWarning").and_then(Value::as_str){self.toast(ui,"info",&self.lang.text(warning));return;}}
        }
        if method==crate::domain::wire::ACKNOWLEDGE_CLOUD_WARNING{
            if !ok{self.toast(ui,"error",&self.lang.text("The cloud warning changed. Review the current warning again."));}
            self.paint(ui);
            return;
        }
        if method == "game-locales" {
            let Some(draft) = self.game_settings.as_mut().filter(|draft| draft.locale_request.as_deref() == Some(id)) else { return };
            draft.locale_request = None;
            if ok {
                draft.package_locales = result.as_array().into_iter().flatten()
                    .filter_map(Value::as_str).take(128).map(str::to_owned).collect();
                self.paint(ui);
                return;
            }
        }
        if method == "update-game" {
            if !self.game_settings.as_ref().is_some_and(|draft| draft.save_request.as_deref() == Some(id)) {
                return;
            }
            if ok {
                self.game_settings = None;
                self.dialog = None;
                self.toast(ui, "success", &self.lang.t("ui.game_settings_saved_7f466a5"));
                self.paint(ui);
                return;
            }
            if let Some(draft) = self.game_settings.as_mut() { draft.save_request = None; }
            if let Some(dialog) = self.dialog.as_mut() {
                dialog.busy = false;
                let message = error.and_then(|value| value.get("message")).and_then(Value::as_str)
                    .unwrap_or("The game settings could not be saved.");
                dialog.detail = self.lang.text(message);
            }
            self.paint(ui);
            return;
        }
        if method == "install-game-vc-runtime" {
            if self.home_runtime.as_ref().is_some_and(|home| home.key == self.game_runtime_key(&label)) {
                self.home_runtime = None;
                self.refresh_home_runtime(ui, wire);
            }
            if self.detail.id == label && self.detail_runtime_current() {
                self.refresh_detail_launch_options(ui, wire);
            }
            if self.dialog.as_ref().is_some_and(|dialog| dialog.kind == "vc-running") { self.dialog = None; }
            if !ok && error.and_then(|e|e["message"].as_str())==Some(crate::core_cloud_diagnostics::REVIEW_BEFORE_SETUP)
                && self.open_cloud_launch_review(ui) {return;}
            if ok && result.get("status").and_then(Value::as_str) == Some("complete") {
                let message = if result.get("changed").and_then(Value::as_bool) == Some(false) {
                    "Microsoft VC++ is already up to date."
                } else { "Microsoft VC++ is ready." };
                self.toast(ui, "success", &self.lang.text(message));
            } else {
                let message = error.and_then(|error| error.get("message")).and_then(Value::as_str)
                    .unwrap_or("Microsoft VC++ preparation did not complete.");
                self.toast(ui, "error", &self.lang.text(message));
            }
            return;
        }
        if crate::core_party::METHODS.contains(&method.as_str()) {
            let superseded = self.superseded_party_commands.remove(id);
            self.party_recipient_action_reply(id,ok&&!superseded);
            if label==overlay_controller::PARTY_REPLY {self.guide_party_reply(id,ok||superseded);}
            if !ok && !superseded && self.social_open && (self.social.tab=="party" || method==crate::core_party::INVITE) {
                let message=error.and_then(|e|e["message"].as_str()).unwrap_or("Xbox Party request unavailable.");
                self.toast(ui,"error",&self.lang.text(message));
            }
            self.paint(ui);
            return;
        }
        if let Some(index) = [crate::core_social::PARTY_ACTIVE, crate::core_social::PARTY_INVITES].iter().position(|m| *m == method) {
            self.receive_party_read(ui, id, index, ok, result);
            return;
        }
        if method=="xbox-social-conversation"&&!self.social.conversation_request.as_ref().is_some_and(|(request,peer)|request==id&&self.social.selected.as_deref()==Some(peer.as_str())){return;}
        if method=="xbox-social-profile"&&!self.social.profile_request.as_ref().is_some_and(|(request,peer)|request==id&&((self.social.tab=="profile"&&self.social.profile_target==*peer)||self.social.selected.as_deref()==Some(peer.as_str()))){return;}
        if method=="xbox-social-people"&&!self.social.people_request.as_ref().is_some_and(|(request,query)|request==id&&query==&self.social.search){return;}
        if !ok {
            let code = error.and_then(|value| value.get("code")).and_then(Value::as_str).unwrap_or("ERROR");
            let message = error.and_then(|value| value.get("message")).and_then(Value::as_str).unwrap_or("The companion reported an error.");
            let truth = match code {
                "UNSUPPORTED" => format!("Operation not implemented yet: {method}"),
                _ => self.lang.text(message),
            };
            match method.as_str() {
                "xbox-social-friends"|"xbox-social-inbox"|"xbox-social-conversation"|"xbox-social-send"|"xbox-social-profile"|"xbox-social-people"=>{
                    self.social.loading=false;
                    if matches!(method.as_str(),"xbox-social-send"|"xbox-social-conversation")||(self.social.selected.is_none()&&matches!(method.as_str(),"xbox-social-friends"|"xbox-social-inbox")){self.social.poll_after=None;}
                    if matches!(method.as_str(),"xbox-social-send"|"xbox-social-conversation"){self.social.chat_problem=Some(truth.clone());}
                    else if method!="xbox-social-profile"{self.social.problem=Some(truth.clone());}
                    if method=="xbox-social-send"&&self.social.send_request.as_ref().is_some_and(|(request,_,_)|request==id){
                        if let Some((_,peer,text))=self.social.send_request.take() {
                            if self.social.selected.as_deref()==Some(peer.as_str())&&self.social.draft.is_empty(){self.social.draft=text;}
                        }
                    }
                    self.paint(ui);
                }
            // Positive access evidence only. A product that is not in
            // `accessByProductId` stays ineligible: public catalog data is not a
            // licence (source store-access.ts).
            "store-access" => {
                self.store_access = Some(Json::from_value(result));
                self.paint(ui);
            }

                "catalog-browse" => {
                    self.store.browse_loading = false;
                    self.store.browse_error = Some(text_or(&self.lang, &code, message));
                }
                "catalog-search" => {
                    self.store.searching = false;
                    self.store.search_error = Some(text_or(&self.lang, &code, message));
                }
                _ => {}
            }
            eprintln!("[nexus] {method} failed: {code}: {message}");
            if method == "get-snapshot" {
                self.requested_snapshot = false;
                self.snapshot_retry_at = Some(std::time::Instant::now() + std::time::Duration::from_millis(800));
            }
            self.toast(ui, "error", &truth);
            return;
        }
        match method.as_str() {
            "get-snapshot" | "snapshot" => {
                self.apply_snapshot(ui, result);
            }
            crate::core_components::BACKEND_CHECK => {
                if self.page == "settings" && self.dialog.is_none() && self.picker.is_none() {
                    let title = self.lang.text_cs("Verify backend", "Ověřit backend");
                    let remote=&result["release"];
                    let status=match remote["state"].as_str() {
                        Some("no-native-release")=>self.lang.text_cs("GitHub has no stable release of the native backend. Electron packages cannot be used.","Na GitHubu není stabilní vydání nativního backendu. Balíky pro Electron nejsou kompatibilní."),
                        Some("metadata-verified")=>self.lang.text_cs("Native backend release metadata verified. Backend activation is not available in this build.","Metadata nativního vydání backendu byla ověřena. Tento build zatím neumí backend aktivovat."),
                        Some("unsupported-target")=>self.lang.text_cs("There is no native backend release check for this architecture.","Kontrola nativních vydání backendu není pro tuto architekturu dostupná."),
                        _=>self.lang.text_cs("The native backend release could not be verified on GitHub.","Nativní vydání backendu se na GitHubu nepodařilo ověřit."),
                    };
                    let mut lines = vec![status,self.lang.text_cs("No backend archive was downloaded or installed.","Žádný archiv backendu se nestáhl ani nenainstaloval.")];
                    if let Some(version)=remote["version"].as_str().filter(|v|v.len()<=48&&!v.chars().any(char::is_control)) {
                        lines.push(format!("{}: {version}",self.lang.text_cs("Native release", "Nativní vydání")));
                    }
                    if remote["launcherCompatible"]==false {
                        lines.push(self.lang.text_cs("This backend release requires a newer launcher.","Toto vydání backendu vyžaduje novější launcher."));
                    }
                    if let Some(version)=result["backendVersion"].as_str().filter(|v|v.len()<=48&&!v.chars().any(char::is_control)) {
                        lines.push(format!("{}: {version}",self.lang.text_cs("Local backend version", "Verze místního backendu")));
                    }
                    if let Some(version) = result["currentVersion"].as_str().filter(|v| v.len() <= 48 && !v.chars().any(char::is_control)) {
                        lines.push(format!("{}: {version}", self.lang.text_cs("SDK base version", "Základní verze SDK")));
                    }
                    for (role, english, czech) in [
                        ("backend-cli", "Backend command-line tool", "Nástroj backendu pro příkazovou řádku"),
                        ("game-service", "Game service", "Herní služba"),
                        ("account-reader", "Account reader", "Čtení stavu účtu"),
                        ("sign-in", "Sign-in", "Přihlášení"),
                        ("reauthentication", "Reauthentication", "Opětovné ověření účtu"),
                    ] {
                        let status = if result["parts"][role] == true { self.lang.t("ui.validated_3dac322") }
                            else { self.lang.text_cs("Missing or could not be verified", "Chybí nebo nelze ověřit") };
                        lines.push(format!("{}: {status}", self.lang.text_cs(english, czech)));
                    }
                    let review=remote["review"].as_str().filter(|token|self.implemented(crate::core_components::BACKEND_VERIFY_DOWNLOAD)
                        && remote["state"]=="metadata-verified" && remote["launcherCompatible"]==true && crate::core_backend_release::hex(token,64));
                    self.dialog = Some(DialogState {
                        kind: "backend-package-check".into(), target: review.unwrap_or_default().into(), title, detail: lines.join("\n"),
                        cancel: self.lang.t("ui.close_7d9eb7a"), confirm: review.map(|_|self.lang.text_cs("Verify download", "Ověřit stažením")), danger: None, busy: false,
                    });
                }
                self.paint(ui);
            }
            crate::core_components::BACKEND_VERIFY_DOWNLOAD => {
                if self.page=="settings" && self.dialog.is_none() && self.picker.is_none() && result["state"]=="archive-verified" {
                    self.dialog=Some(DialogState{
                        kind:"backend-package-check".into(),target:String::new(),title:self.lang.text_cs("Backend package verified","Balík backendu ověřen"),
                        detail:self.lang.text_cs("The archive and all files were verified. No backend or account was changed.","Archiv a všechny soubory byly ověřeny. Backend ani účet se nezměnil."),
                        cancel:self.lang.t("ui.close_7d9eb7a"),confirm:None,danger:None,busy:false,
                    });
                }
                self.paint(ui);
            }
            "component-updates-plan" => {
                if label=="check-backend-release" {
                    if self.page=="settings" {
                        let state=result["items"].get(0).and_then(|row|row["state"].as_str());
                        let message=match state {
                            Some("ready")=>self.lang.text_cs("A backend update is available.","Je dostupná aktualizace backendu."),
                            Some("unchanged")=>self.lang.text_cs("Nexus Backend is up to date.","Nexus Backend je aktuální."),
                            _=>self.lang.text_cs("No verified backend update is available.","Není dostupná ověřená aktualizace backendu."),
                        };
                        self.toast(ui,"info",&message);
                    }
                } else if label=="check-components" {self.show_component_plan(ui,Json::from_value(result));}
                self.paint(ui);
            }
            "update-settings" => {
                self.wizard_saving = false;
                // Core returns Settings directly, not an AppSnapshot. Apply a
                // committed preference before a subsequent window close.
                if let Some(settings) = result.as_object().map(|_| result) {
                    let previous_scale = SettingsVm::from_json(&self.snapshot).interface_scale;
                    let mut clone = self.snapshot.clone();
                    clone.set("settings", Some(Json::from_value(settings)));
                    self.snapshot = clone;
                    if label == "save-parallel" {
                        self.settings.parallel_downloads = SettingsVm::from_json(&self.snapshot).parallel_downloads.to_string();
                        self.toast(ui,"success",&self.lang.t("ui.settings_saved_ae493e2"));
                    } else if label == "save-bandwidth" {
                        self.settings.download_limit = SettingsVm::from_json(&self.snapshot).download_limit_mib.to_string();
                        self.toast(ui, "success", &self.lang.text("Download speed limit saved."));
                    } else if label == "save-shader" {
                        self.settings.shader_cache = SettingsVm::from_json(&self.snapshot).shader_cache_limit_gib.to_string();
                        self.toast(ui, "success", &self.lang.t("ui.shader_cache_limit_saved_applies_on_the_next_gam_4ca411d"));
                    } else if label == "save-diagnostics" {
                        if let Some(value) = settings.get("verboseLogs").and_then(Value::as_bool) {
                            self.settings.verbose_logs = value;
                            self.toast(ui, "success", &self.lang.t("ui.logging_settings_saved_5a9dd67"));
                        }
                    } else if label == "save-controller-default" {
                        self.toast(ui, "success", &self.lang.t("ui.settings_saved_ae493e2"));
                    }
                    self.apply_language();
                    if label == "save-interface" {
                        let updated = SettingsVm::from_json(&self.snapshot);
                        self.settings.interface_language = updated.interface_language;
                        self.settings.interface_scale = updated.interface_scale;
                        let message = if updated.interface_scale != previous_scale {
                            self.lang.text_cs("Saved. Reopen Nexus to apply the interface scale.", "Uloženo. Znovu otevři Nexus, aby se použilo nové měřítko.")
                        } else {
                            self.lang.t("ui.settings_saved_ae493e2")
                        };
                        self.toast(ui,"success",&message);
                    }
                    self.paint(ui);
                }
            }
            "xbox-social-friends" => {
                self.social.friends = Some(Json::from_value(result));
                self.social.loading = false;
                self.social.problem = None;
                self.paint(ui);
            }
            "xbox-social-inbox" => {
                self.social.inbox = Some(Json::from_value(result));
                self.social.loading = false;
                self.paint(ui);
            }
            "xbox-social-conversation" => {
                self.social.conversation=Some(Json::from_value(result));self.social.chat_problem=None;self.social.conversation_request=None;self.paint(ui);
            }
            "xbox-social-profile"=>{self.social.profile=Some(Json::from_value(result));self.social.profile_request=None;self.paint(ui);}
            "xbox-social-people"=>{
                self.social.people=Some(Json::from_value(&result["items"]));self.social.people_request=None;
                self.social.problem=None;self.paint(ui);
            }
            "xbox-social-send"=>{
                if let Some((request,peer,text))=self.social.send_request.take(){
                    if request==id&&self.social.selected.as_deref()==Some(peer.as_str()){
                        use crate::domain::json::Fields;
                        if let Some(message)=result["id"].as_str().filter(|s|!s.is_empty()&&s.len()<=256){
                            let log=self.social.conversation.get_or_insert_with(||Json::List(Vec::new()));
                            if let Json::List(rows)=log {
                                if !rows.iter().any(|row|row.text("id")==Some(message)) {
                                    rows.push(Json::from_value(&json!({"id":message,"text":text,"mine":true,"timestamp":chrono::Utc::now().to_rfc3339()})));
                                }
                            }
                        }
                        self.social.chat_problem=None;self.social_load_conversation(ui,wire,&peer);
                    }
                }
                self.paint(ui);
            }
            // Positive access evidence only. A product that is not in
            // `accessByProductId` stays ineligible: public catalog data is not a
            // licence (source store-access.ts).
            "store-access" => {
                self.store_access = Some(Json::from_value(result));
                self.paint(ui);
            }

            "catalog-browse" => {
                let cursor = self.store.browse.as_ref().and_then(|page| page.text("cursor")).map(str::to_string);
                self.apply_catalog_page(ui, Json::from_value(result), cursor);
                self.paint(ui);
            }
            "catalog-search" => {
                let page = Json::from_value(result);
                let next_cursor = page.text("cursor").map(str::to_string);
                let repeated = next_cursor.is_some() && self.store.search.as_ref().and_then(|page| page.text("cursor")).map(str::to_string) == next_cursor;
                let mut stored = page;
                if repeated {
                    stored.set("cursor", None);
                    stored.set("hasMore", Some(Json::Bool(false)));
                    stored.set("stalled", Some(Json::Bool(true)));
                }
                // Source `storePageState`: the previous page's products stay and
                // the next page appends without duplicates.
                let mut products: Vec<Json> = self.store.search.as_ref().map(|page| page.items("products").to_vec()).unwrap_or_default();
                let seen: Vec<String> = products.iter().filter_map(|product| product.text("productId").map(str::to_string)).collect();
                for product in stored.items("products") {
                    let id = product.text("productId").unwrap_or_default().to_string();
                    if !seen.contains(&id) {
                        products.push(product.clone());
                    }
                }
                stored.set("products", Some(Json::List(products)));
                self.store.search = Some(stored);
                self.store.searching = false;
                self.store.search_error = None;
                self.paint(ui);
            }
            "account-library" => {
                let kind = self.pending_kind.remove(id).unwrap_or_default();
                let result = Json::from_value(result);
                let identity = self.library_identity();
                if identity != self.library.loaded_identity {
                    self.library.loading = false;
                    self.paint(ui);
                    return;
                }
                let old_cursor = self.library.page.as_ref().and_then(|page| page.text("cursor")).map(str::to_string);
                let new_cursor = result.text("cursor").map(str::to_string);
                if kind == "library-more" {
                    if let (Some(old), Some(new)) = (old_cursor, new_cursor) {
                        if old == new {
                            self.library.error = Some("Library pagination did not advance. Refresh the library to try again.".into());
                            self.library.loading = false;
                            self.paint(ui);
                            return;
                        }
                    }
                }
                let merged = if kind == "library-more" {
                    let mut products: Vec<Json> = self
                        .library
                        .page
                        .as_ref()
                        .map(|page| page.items("products").to_vec())
                        .unwrap_or_default();
                    let mut seen: std::collections::HashSet<String> = products.iter().filter_map(|product| product.text("productId").map(str::to_owned)).collect();
                    for product in result.items("products") {
                        if product.text("productId").is_some_and(|id| seen.insert(id.to_owned())) {
                            products.push(product.clone());
                        }
                    }
                    let mut page = result;
                    page.set("products", Some(Json::List(products)));
                    page
                } else {
                    result
                };
                self.library.page = Some(std::rc::Rc::new(merged));
                self.library.loading = false;
                self.library.error = None;
                self.paint(ui);
                if self.page == "library" { self.refresh_home_art(ui, wire); }
            }
            "import-game" => {
                if self.page == "library" && !self.detail.open {
                    if let Some(id) = result.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()) {
                        // Only a rendered installed card can display this selection.
                        self.library.selected = Some(id.to_owned());
                    }
                }
                if result["libraryRefreshPending"]==true {
                    self.toast(ui,"info",&self.lang.text_cs("Game registered. It will appear when the Library refreshes.","Hra byla zaregistrována. Zobrazí se po obnovení knihovny."));
                } else if result.get("alreadyRegistered").and_then(Value::as_bool) == Some(true) {
                    self.toast(ui, "info", &self.lang.text("This folder is already registered in the Library. Nothing was changed."));
                } else if let Some(title) = result.get("title").and_then(Value::as_str) {
                    let message = self.lang.t_values("ui.imported_c53ba2c", &[("game", title)]);
                    self.toast(ui, "success", &message);
                }
            }
            "backend-import" if label == "backend-import-pick" => {
                self.toast(ui, "success", &self.lang.t("backend.local_installed"));
            }
            _ => {}
        }
    }

    // ---------------------------------------------------------------- events

    pub fn event(&mut self, ui: &App, name: &str, data: &Value, _seq: u64) {
        match name {
            "snapshot" => self.apply_snapshot(ui, data),
            crate::core_steam::AUTO_EVENT=>{
                let (Some(title),Some(confirmed))=(data["title"].as_str().filter(|s|!s.trim().is_empty()&&s.len()<=1024&&!s.chars().any(char::is_control)),data["confirmed"].as_bool())else{return;};
                let detail=if confirmed{self.lang.text_cs("Shortcut confirmed in Steam.","Zástupce ve Steamu je připravený.")}else{self.lang.text_cs("Steam did not confirm the shortcut. You can try Add to Steam from the game menu.","Steam zástupce nepotvrdil. Zkus Přidat do Steamu z nabídky hry.")};
                self.toast(ui,if confirmed{"success"}else{"error"},&format!("{title}: {detail}"));
                let _=crate::platform::notify_desktop(title,&detail);
            },
            _ => {
                // Other pushes (keyring-state, operation-log, ...) are routed to
                // their surfaces as those pages are wired.
                let _ = (ui, data);
            }
        }
    }

    pub fn apply_snapshot(&mut self, ui: &App, value: &Value) {
        let first_snapshot = !self.has_snapshot;
        let previous_settings = SettingsVm::from_json(&self.snapshot);
        let next = Json::from_value(value);
        let before_auth=AuthVm::from_json(&self.snapshot);
        let next_auth=AuthVm::from_json(&next);
        if before_auth.username != next_auth.username || before_auth.stored != next_auth.stored
            || before_auth.running != next_auth.running || previous_settings.market != SettingsVm::from_json(&next).market {
            self.store_access = None;
            self.store_access_attempt = None;
        }
        if before_auth.username!=next_auth.username || before_auth.stored!=next_auth.stored
            || (before_auth.saved_accounts_enabled.is_some() && next_auth.saved_accounts_enabled.is_none() && !next_auth.running) {
            self.saved_list_attempted=false;
        }
        if before_auth.username!=next_auth.username || before_auth.player!=next_auth.player || before_auth.stored!=next_auth.stored
            || Self::saved_player_management_confirmed(&self.snapshot) != Self::saved_player_management_confirmed(&next) {
            self.saved_players_read = SavedPlayersRead::Idle;
        }
        if self.expanded_download.as_deref().is_some_and(|id| {
            !next.items("downloads").iter().any(|row| row.text("id") == Some(id))
        }) {
            self.expanded_download = None;
        }
        let xbox_scope_changed=Self::detail_xbox_scope(&self.snapshot)!=Self::detail_xbox_scope(&next);
        if xbox_scope_changed {self.activity_cache.clear();}
        let detail_target_changed=self.detail.open && self.detail_activity_key(&self.snapshot)!=self.detail_activity_key(&next);
        if self.detail.open && (xbox_scope_changed || detail_target_changed) {
            // The previous account/market must not stay visible while new data loads.
            self.detail.activity = None;
            self.detail.activity_request = None;
            self.detail.activity_key = None;
            self.detail.activity_loading = false;
            self.detail.achievements = None;
            self.detail.achievements_request = None;
            self.detail.achievements_loading = false;
            self.detail.achievements_open = false;
            self.detail.achievements_revealed.clear();
            self.detail.xbox_reload = self.detail.xbox_auto_read;
        }
        if self.content.open && (Self::detail_xbox_scope(&self.snapshot) != Self::detail_xbox_scope(&next)
            || !Self::same_content_target(&self.snapshot,&next,&self.content.game_id)) {
            self.content = ContentState::default();
        }
        if Self::home_history_owner(&self.snapshot) != Self::home_history_owner(&next) {
            self.social.friends=None;
            self.social.inbox=None;
            self.party_reads = PartyReads::default();
            if self.social.tab == "profile" {
                let peer=self.social.profile_target.clone();
                self.social.select_profile(&peer);
            }
            self.home_history = None;
            self.home_history_request = None;
            self.home_history_next = None;
        }
        let previous_party=self.snapshot.child("partyVoice").and_then(|v|v.text("phase"));
        let next_party=next.child("partyVoice").and_then(|v|v.text("phase"));
        if matches!(previous_party,Some("connecting"|"connected"|"leaving"))&&matches!(next_party,Some("idle"|"error")) {
            self.party_reads.active=None;
            self.party_reads.existing.clear();
            self.party_reads.requests[0]=None;
            self.party_reads.next=None;
        }
        let old_voice=self.snapshot.child("partyVoice");
        let new_voice=next.child("partyVoice");
        let same_party=old_voice.and_then(|v|v.text("session"))==new_voice.and_then(|v|v.text("session"));
        if (!same_party || previous_party!=next_party) && self.menu.as_ref().is_some_and(|menu|menu.items.iter().any(|item|item.action=="social-party-invite")) {
            self.menu=None;
        }
        let party_invite_outcome=if same_party && Self::home_history_owner(&self.snapshot)==Self::home_history_owner(&next)
            && old_voice.is_some_and(|v|v.bool_or("invitePending",false)) {new_voice.and_then(|v|v.flag("inviteResult"))} else {None};
        self.game_invites.sync(&next);
        let history_scope_changed=Self::home_history_owner(&self.snapshot)!=Self::home_history_owner(&next)
            || previous_settings.market!=SettingsVm::from_json(&next).market;
        let backend_activated=self.snapshot.text("backendBootstrap")!=Some("ready") && next.text("backendBootstrap")==Some("ready");
        let previous_cloud=self.detail_cloud.for_game(&self.snapshot,&self.detail.id);
        let cloud_scope_changed=self.detail_cloud.update(&next);
        let next_cloud=self.detail_cloud.for_game(&next,&self.detail.id);
        if cloud_scope_changed||next_cloud.is_none(){self.detail.cloud_expanded=false;}
        if self.dialog.as_ref().is_some_and(|d|!d.busy&&d.kind=="cloud-compare-info")
            && (cloud_scope_changed||previous_cloud!=next_cloud) {self.dialog=None;}
        self.snapshot = next;
        self.sync_chat_invite_mailbox();
        if first_snapshot || previous_settings.market!=SettingsVm::from_json(&self.snapshot).market {
            self.home_feed_requests=[None,None];self.home_feed_next=[None,None];
            self.store.featured=None;self.store.featured_loading=false;self.store.featured_error=None;
            self.store.browse=None;self.store.browse_loading=false;self.store.browse_error=None;
            self.gamepass=GamepassState::default();
            self.restore_home_feeds();
        }
        if history_scope_changed {self.restore_warm_home();}
        if let Some(confirmed)=party_invite_outcome {
            let message=if confirmed{self.lang.text_cs("Party invitation sent.","Pozvánka do Party odeslána.")}
                else{self.lang.text_cs("Xbox did not confirm sending the Party invitation.","Xbox nepotvrdil odeslání pozvánky do Party.")};
            self.toast(ui,if confirmed{"success"}else{"error"},&message);
        }
        self.sync_runtime_invite_picker();
        self.has_snapshot = true;
        self.sync_offline_permissions();
        self.check_guide_scope();
        self.check_game_notice_scope();
        // The host drains multiple Core frames before initial() runs. A
        // second snapshot must not cancel the pending startup account read.
        self.backend_bootstrap_pending |= first_snapshot || backend_activated;
        self.apply_language();
        // Source `reconcileSettingsDraft`: refresh the draft only while the form
        // is untouched or the snapshot value changed since the last load.
        let settings = SettingsVm::from_json(&self.snapshot);
        // The first games snapshot is real, but its account field is a
        // placeholder until the bounded local credential observation settles.
        let account_pending = next_auth.stored.is_none() && settings.first_run_completed
            && self.implemented("account-refresh") && !self.snapshot.child("credentialStore")
                .is_some_and(|provider| provider.text("reason") == Some("AUTH_BACKEND_UNAVAILABLE"));
        if first_snapshot && self.requested_snapshot && ui.get_booting() && account_pending {
            self.startup_account_until = Some(std::time::Instant::now() + std::time::Duration::from_secs(8));
            ui.set_boot_label(self.lang.text_cs("Loading your profile…", "Načítání tvého profilu…").into());
        }
        if !account_pending { self.finish_startup_account(ui); }
        ui.set_booting(self.startup_account_until.is_some());
        if first_snapshot {
            if let Some(filters) = self.snapshot.child("settings").and_then(|settings| settings.child("libraryFilters")) {
                if let Some(kind @ ("all" | "owned" | "gamepass" | "other")) = filters.text("kind") {
                    self.library.kind = kind.into();
                }
                if let Some(play @ ("all" | "installed" | "installable")) = filters.text("playState") {
                    self.library.play_state = play.into();
                }
                if self.library.kind == "gamepass" && filters.text("sort") == Some("recent-gamepass") {
                    self.library.sort = Some("recent-gamepass".into());
                }
            }
        }
        if !self.settings.initialized {
            self.settings = SettingsDraft::from_settings(&settings);
        } else {
            // Unrelated snapshots must not erase a choice awaiting Save.
            if previous_settings.install_root!=settings.install_root && (settings.first_run_completed || self.settings.install_root==previous_settings.install_root) {
                self.settings.install_root=settings.install_root.clone();
            }
            if previous_settings.market != settings.market { self.settings.market = settings.market.clone(); }
            if previous_settings.parallel_downloads != settings.parallel_downloads {
                self.settings.parallel_downloads = settings.parallel_downloads.to_string();
            }
            if settings.verbose_logs != previous_settings.verbose_logs {
                self.settings.verbose_logs = settings.verbose_logs;
            }
            if self.settings.interface_language.is_empty() {
                self.settings.interface_language = settings.interface_language.clone();
            }
            if self.settings.interface_scale == previous_settings.interface_scale {
                self.settings.interface_scale = settings.interface_scale;
            }
        }
        self.paint(ui);
        self.snapshot_pending = true;
        self.initial_pending = true;
    }

    /// Runs the current page's own read once per new snapshot. This is what the
    /// source's `useEffect` dependency lists do; it never repeats identically.
    pub fn take_initial_pending(&mut self) -> bool {
        std::mem::take(&mut self.initial_pending)
    }

    fn finish_startup_account(&mut self, ui: &App) {
        if self.startup_account_until.take().is_some() { ui.set_booting(false); }
    }

    /// Visible Store products (flattened typed rows), for the bounded
    /// entitlement read.
    pub fn visible_store_products(&self, ui: &App) -> Vec<String> {
        let rows = ui.get_store_rows();
        let mut out = Vec::new();
        if self.detail.open && self.detail.kind == "catalog" && self.detail.back_to != "library" {
            out.push(self.detail.product_id.clone());
        }
        if self.page=="home"{
            for feed in [self.store.featured.as_ref(),self.gamepass.shelf.as_ref()].into_iter().flatten(){for product in feed.items("products"){if let Some(id)=product.text("productId"){if !out.iter().any(|value|value==id){out.push(id.to_owned());}}}}
            return out;
        }
        for index in 0..slint::Model::row_count(&rows) {
            let Some(group) = slint::Model::row_data(&rows, index) else { continue };
            for card in 0..slint::Model::row_count(&group.cards) {
                if let Some(card) = slint::Model::row_data(&group.cards, card) {
                    let id = card.product_id.to_string();
                    if !out.contains(&id) { out.push(id); }
                }
            }
        }
        out
    }

    /// Bounded startup retry (3 attempts total, no side effects are replayed).
    pub fn retry_snapshot(&mut self, ui: &App, wire: &Wire) {
        if let Some(at) = self.snapshot_retry_at {
            if std::time::Instant::now() >= at {
                self.snapshot_retry_at = None;
                self.snapshot_attempts += 1;
                if self.snapshot_attempts <= 3 {
                    self.requested_snapshot = false;
                    self.request_snapshot(ui, wire);
                }
            }
        }
    }

    pub fn settle(&mut self, ui: &App, wire: &Wire) {
        if !self.snapshot_pending || !self.has_snapshot {
            return;
        }
        self.snapshot_pending = false;
        self.refresh_home_runtime(ui, wire);
        self.refresh_home_art(ui, wire);
        self.refresh_detail_runtime(ui, wire);
        if std::mem::take(&mut self.detail.xbox_reload) && !AuthVm::from_json(&self.snapshot).running {
            self.detail_load_activity(ui, wire, false);
            self.detail_load_achievements(ui, wire, false);
            self.paint(ui);
        }
        self.ensure_library(ui, wire);
    }

    fn apply_language(&mut self) {
        let settings = SettingsVm::from_json(&self.snapshot);
        self.language_preference = settings.interface_language.clone();
        let resolved = crate::i18n::resolve(Some(&settings.interface_language), &[]);
        self.lang = Lang::new(&resolved);
    }

    // ----------------------------------------------------------------- intents

    pub fn navigate(&mut self, ui: &App, page: &str) {
        if page == "social" {
            self.social_open = !self.social_open;
            self.paint(ui);
            return;
        }
        if !matches!(page, "home" | "library" | "store" | "downloads" | "settings") {
            return;
        }
        self.social_open = false;
        self.expanded_profile = false;
        self.notifications_open = false;
        if self.page != page {
            self.detail.close();
            self.manage_menu_open = false;
            self.gallery = None;
            if page == "settings" && matches!(self.saved_players_read, SavedPlayersRead::Checked(None)) {
                self.saved_players_read = SavedPlayersRead::Idle;
            }
        }
        self.recent_collection_open=false;
        self.page = page.to_string();
        self.sync_offline_permissions();
        self.paint(ui);
    }

    pub(crate)fn runtime_choices_loading(&self)->bool{
        self.runtime_scan_pending()&&!self.snapshot.child("runtime").is_some_and(|r|matches!(r.child("variants"),Some(Json::List(_)))&&r.text("root")==self.runtime_import_root().as_deref())
    }
    pub fn runtime_scan_pending(&self) -> bool {
        self.pending.values().any(|method| method == "runtime-families")
    }

    pub fn can_scan_runtimes(&self) -> bool {
        self.has_snapshot && self.companion_note.is_empty() && self.implemented("runtime-families") && !self.runtime_scan_pending()&&self.runtime_import_root().is_some()&&!self.pending.values().any(|m|m=="runtime-family-import")
    }

    fn refresh_settings_runtimes(&mut self, ui: &App, wire: &Wire) {
        if self.can_scan_runtimes() {
            let _ = self.send(ui, wire, "runtime-families", Vec::new(), "runtime-families");
            self.paint(ui);
        }
    }

    fn ensure_settings_runtimes(&mut self,ui:&App,wire:&Wire){
        let current=self.snapshot.child("runtime").is_some_and(|r|r.text("root")==self.runtime_import_root().as_deref()&&matches!(r.child("variants"),Some(Json::List(_))));
        if !current{self.refresh_settings_runtimes(ui,wire);}
    }
    /// Navigation that also starts the page's own data read.
    pub fn navigate_live(&mut self, ui: &App, wire: &Wire, page: &str) {
        if page == "library" && self.page != "library" { self.library_art_rows = (0, 3); }
        let entering_settings=page=="settings" && self.page!="settings";
        self.navigate(ui, page);
        if page == "settings" {
            if self.snapshot.child("credentialStore").and_then(|s| s.text("availability")).is_none() {
                self.check_local_provider(ui, wire);
            }
            self.ensure_settings_runtimes(ui, wire);
            if entering_settings {self.refresh_expired_component_plan(ui,wire);}
        }
        if page == "library" {
            self.ensure_library(ui, wire);
            self.refresh_home_art(ui, wire);
        }
        if page == "store" {
            self.store_load_featured(ui, wire, false);
            self.start_store_continuation(ui,wire);
        }
        if page == "downloads" { self.refresh_home_art(ui, wire); }
        if page == "home" {
            self.refresh_home_history(ui, wire);
            self.refresh_home_runtime(ui, wire);
            self.refresh_home_art(ui, wire);
            self.gamepass_load(ui, wire, false);
            self.store_load_featured(ui,wire,false);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn intent(&mut self, ui: &App, wire: &Wire, _profile: &str, connection: &crate::domain::connection::Connection, action: &str, target: &str, value: &str) {
        let ready = matches!(connection, crate::domain::connection::Connection::Ready);
        match action {
            "navigate" => self.navigate_live(ui, wire, target),
            "detail-cloud-toggle" if self.detail.open&&self.detail.kind=="game" => {
                if self.detail_cloud.for_game(&self.snapshot,&self.detail.id).is_some(){
                    self.detail.cloud_expanded=!self.detail.cloud_expanded;
                    self.paint(ui);
                }
            }
            "detail-cloud-review" if ready&&self.detail.open&&self.detail.kind=="game"&&self.detail.cloud_expanded&&self.dialog.is_none() => {
                if !self.can_acknowledge_cloud_warning() || !self.detail_cloud.for_game(&self.snapshot,&self.detail.id).is_some_and(|v|v.review){return;}
                if let Some(args)=self.cloud_warning_args(){self.acknowledge_cloud_warning(ui,wire,args);}
            }
            "detail-cloud-compare" if self.detail.open&&self.detail.kind=="game"&&self.detail.cloud_expanded => {
                if self.detail_cloud.for_game(&self.snapshot,&self.detail.id).is_some_and(|v|v.status==crate::detail_cloud::Status::Resolver){
                    self.dialog=Some(DialogState{kind:"cloud-compare-info".into(),target:self.detail.id.clone(),
                        title:self.lang.text_cs("Where to compare saves","Kde porovnat uložené pozice"),
                        detail:self.lang.text_cs("When you next start this game, compare the local and cloud versions in the game's save selection dialog if it appears. Keep your local saves until your choice succeeds. Nexus cannot read the two save timestamps here.",
                            "Při příštím spuštění porovnej místní a cloudovou verzi v dialogu hry, pokud se zobrazí. Místní uložené pozice si ponech, dokud volba neproběhne úspěšně. Nexus tady časy obou verzí nezná."),
                        cancel:self.lang.t("ui.close_7d9eb7a"),confirm:None,danger:None,busy:false});
                    self.paint(ui);
                }
            }
            "native-guide-toggle" => self.toggle_guide(ui, ready),
            "native-guide-shortcut" => self.configure_guide_shortcut(ui, ready, false),
            "native-guide-shortcut-apply" => self.configure_guide_shortcut(ui, ready, true),
            "native-guide-side-menu" => self.open_guide_side(ui, ready),
            "native-guide-side-select" if ready => {
                let key = if value == self.lang.t("settings.guide_left") { "left" }
                    else if value == self.lang.t("settings.guide_right") { "right" } else { return; };
                self.set_guide_side(ui,key);
            }
            "native-guide-shortcut-record" => self.record_guide_shortcut(ui, ready),
            "native-guide-shortcut-desktop" => self.edit_guide_shortcut_on_desktop(ready),
            "social-toggle" => self.toggle_social(ui, wire, ready),
            "social-close" => {
                self.expanded_profile = false;
                self.social_open = false;
                self.paint(ui);
            }
            "notifications-toggle" => {
                self.notifications_open = !self.notifications_open;
                self.paint(ui);
            }
            "notice-dismiss" if self.notifications_open => {
                self.notifications.sync(&self.snapshot);
                if self.notifications.dismiss(&self.snapshot,target) { self.paint(ui); }
            }
            "notice-pick"=>{
                self.notifications.sync(&self.snapshot);
                let Some(notice)=self.notifications.items(&self.snapshot).into_iter().find(|n|n.key==target)else{return;};
                self.notifications_open=false;
                 if notice.kind=="update"{if self.notifications.account.is_some(){self.notifications.remember([notice.key]);}self.intent(ui,wire,_profile,connection,"search-pick",&notice.target,"");}
                else{if self.social.identity!=self.notifications.account{self.social=SocialState{identity:self.notifications.account.clone(),tab:"chats".into(),..SocialState::default()};}self.social.friends=self.notifications.friends.clone();self.social.inbox=self.notifications.inbox.clone();self.social_open=true;self.intent(ui,wire,_profile,connection,"social-open-chat",&notice.target,"");}
            }
            "notifications-close" => {
                self.notifications_open = false;
                self.paint(ui);
            }
            "toast-close" => {
                self.toast = None;
                self.toast_until = None;
                self.paint(ui);
            }
            "search-edit" => {
                self.search = value.to_string();self.search_open = true;self.global_suggestions=None;
                self.global_suggest_after=(value.trim().chars().count()>=2).then(||std::time::Instant::now()+std::time::Duration::from_millis(300));
                if self.global_suggest_after.is_none(){self.global_suggest_request=None;}
                self.paint(ui);
            }
            "search-submit" => {
                let term = self.search.trim().to_string();
                self.search_open = false;self.global_suggest_after=None;self.global_suggest_request=None;
                if term.chars().count() >= 2 {
                    self.submitted_search = term.clone();
                    self.page = "store".to_string();
                    self.store_search(ui, wire, &term);
                }
                self.paint(ui);
            }
            "search-clear" => {
                self.global_suggestions=None;self.global_suggest_after=None;self.global_suggest_request=None;
                self.search.clear();
                self.search_open = false;
                self.paint(ui);
            }
            "search-pick"=>{
                if let Some(product)=target.strip_prefix("catalog:"){
                    if !self.global_suggestions.as_ref().is_some_and(|page|page.items("products").iter().any(|row|row.text("productId")==Some(product))){return;}
                    self.search_open=false;self.search.clear();self.global_suggest_after=None;self.global_suggest_request=None;self.open_catalog_detail(ui,wire,product);return;
                }
                if snapshot::game(&self.snapshot,target).is_none(){return;}
                self.search.clear();self.search_open=false;self.social_open=false;
                self.library.kind="all".into();self.library.play_state="installed".into();self.library.query.clear();self.library.selected=Some(target.into());self.page="library".into();self.open_game_detail(ui,wire,target);
            }
            "home-primary" if self.home_spotlight_matches(ui,target) => self.home_primary(ui, wire),
            "home-featured-open" if self.home_spotlight_matches(ui,target) => {
                if let Some(game)=self.home_recent().into_iter().next(){self.open_home_recent(ui,wire,&game);}
            }
            "home-recent-open" if self.page == "home" && !self.detail.open => {
                if let Some(game) = self.home_recent().into_iter().find(|game| game.id == target) {
                    self.open_home_recent(ui, wire, &game);
                }
            }
            "home-gamepass-all"=>{self.recent_collection_open=true;self.page="store".into();self.detail.close();self.search.clear();self.search_open=false;self.gamepass_load(ui,wire,false);self.paint(ui);},
            // Library filter bar and paging. Values arrive as "index|value" so
            // the Rust side owns the option list (no UI-side option tables).
            "library-access-menu" => self.open_library_picker(ui, "library-access"),
            "library-play-menu" => self.open_library_picker(ui, "library-play"),
            "library-sort-menu" => self.open_library_picker(ui, "library-sort"),
            "library-access" | "library-play" | "library-sort" => {
                self.change_library_filter(ui, wire, action, value);
            }
            "library-access-select" | "library-play-select" | "library-sort-select" => {
                let kind=action.strip_suffix("-select").unwrap();
                let (_,options)=self.library_filter_options(kind);
                if let Some((key,_,_))=options.into_iter().find(|(_,label,_)|label==value){self.change_library_filter(ui,wire,kind,&key);}
            }
            "library-query" => {
                if self.library.query != value {
                    self.library.query = value.to_owned();
                    self.library_art_rows = (0, 3);
                    self.library.search_after = (!value.trim().is_empty()).then(|| {
                        std::time::Instant::now() + std::time::Duration::from_millis(300)
                    });
                    self.paint(ui);
                    self.refresh_home_art(ui, wire);
                }
            }
            "library-refresh" => self.library_load(ui, wire, true),
            "library-more" => self.library_load(ui, wire, false),
            "library-art-window" if self.page == "library" && !self.detail.open => {
                if let (Ok(first), Ok(last)) = (target.parse::<usize>(), value.parse::<usize>()) {
                    if last >= first && last < 100_000 && last - first < 32 && self.library_art_rows != (first,last) {
                        self.library_art_rows = (first,last);
                        self.paint(ui);
                        self.refresh_home_art(ui, wire);
                    }
                }
            },
            "library-select" => {
                self.library.selected = Some(target.to_string());
                self.open_game_detail(ui, wire, target);
            }
            "library-product" if ready => self.open_catalog_detail(ui, wire, target),
            "add-game-library" if ready && self.page == "settings" && self.implemented("add-game-library") => {
                self.begin_chooser(ui, ChooserPurpose::AddGameLibrary, None);
            },
            "set-default-game-library" | "remove-game-library" if ready && self.page == "settings" && self.implemented(action) => {
                if let Err(reason)=self.send(ui,wire,action,vec![json!(target)],action) {self.toast(ui,"error",&self.lang.text(&reason));}
            },
            "library-install" if ready => {
                if self.library_product(target).is_some_and(|p|p.text("installability")==Some("unsupported")) {
                    self.open_public_store_page(ui, wire, target);
                } else { self.preview_library_install(ui, wire, target); }
            }
            "library-card-menu" => self.open_library_menu(ui, target, value),
            "library-menu-close" if self.menu.is_some() => {
                self.menu = None;
                self.paint(ui);
            }
            "library-import" if ready && self.page == "library" && self.can_import_game() && self.dialog.is_none() => {
                let default=SettingsVm::from_json(&self.snapshot).install_root;
                self.begin_chooser(ui,ChooserPurpose::ImportGame,Some(&default));
            }
            "library-check-updates" if ready && self.can_check_game_updates() => {
                self.check_game_updates(ui, wire, None);
            }
            // Store: the landing featured read is only issued when the page is
            // actually opened (source: StorePage mount effect).
            "store-retry" => self.store_load_featured(ui, wire, true),
            "gamepass-refresh" => self.gamepass_load(ui, wire, true),
            "store-more" => self.store_load_more(ui, wire),
            "store-open" => self.open_catalog_detail(ui, wire, target),
            "detail-close" => {
                self.detail.close();
                self.manage_menu_open = false;
                self.gallery = None;
                self.paint(ui);
            }
            "detail-play" if ready => self.detail_play(ui, wire),
            "detail-update" if ready && self.detail.open && self.detail.kind=="game" => {
                let game=self.detail.id.clone();self.open_game_update(ui,wire,&game);
            }
            "queue-tab" if self.page=="downloads" && !self.detail.open && matches!(target,"downloads"|"updates") => {
                self.queue_updates = target=="updates";self.paint(ui);
            }
            "queue-update" if ready && self.page=="downloads" && !self.detail.open && self.queue_updates => {
                self.open_game_update(ui,wire,target);
            }
            "detail-store-page" => self.detail_store_page(ui, wire),
            "content-open" => self.content_open(ui, wire, target),
            "content-close" => {
                if self.content.pending.is_none() {
                    self.content = ContentState::default();
                    self.paint(ui);
                }
            }
            "content-refresh" => {
                let id = self.content.game_id.clone();
                self.content_load(ui, wire, &id);
            }
            "content-install" => self.content_install(ui, wire, target),
            "detail-manage" if self.detail.open && self.detail_has_manage_menu() => {
                let cursor=value.split_once(',').and_then(|(x,y)|Some((x.parse::<f32>().ok()?,y.parse::<f32>().ok()?))).filter(|(x,y)|x.is_finite()&&y.is_finite());
                if let Some(anchor)=cursor.or_else(||self.registry.rect(7213).map(|r|(r.left,r.bottom))){self.manage_menu_anchor=anchor;}
                self.manage_menu_open = !self.manage_menu_open;
                self.paint(ui);
            }
            "detail-activity-refresh" => self.detail_load_activity(ui, wire, true),
            "detail-achievements-refresh" => {
                self.detail_load_achievements(ui, wire, true);
                self.paint(ui);
            }
            "detail-achievements-open" if self.detail.open && self.implemented("game-achievements") => {
                if self.detail.achievements.as_ref().is_some_and(|result| result.text("status") == Some("available") && !result.items("items").is_empty()) {
                    self.detail.achievements_open = true;
                    self.detail.achievements_filter = "all".into();
                    self.detail.achievements_revealed.clear();
                    self.paint(ui);
                }
            }
            "detail-achievements-close" => {
                self.detail.achievements_open = false;
                self.detail.achievements_revealed.clear();
                self.paint(ui);
            }
            "detail-achievements-filter" if self.detail.achievements_open && matches!(target, "all" | "unlocked" | "locked") => {
                self.detail.achievements_filter = target.into();
                self.paint(ui);
            }
            "detail-achievements-reveal" if self.detail.open => {
                if !self.detail.achievements_revealed.iter().any(|id| id == target)
                    && self.detail.achievements.as_ref().is_some_and(|result| result.items("items").iter().any(|item| {
                        item.text("id") == Some(target) && item.bool_or("secret", false) && item.text("state") != Some("unlocked")
                    })) {
                    self.detail.achievements_revealed.push(target.into());
                    self.paint(ui);
                }
            }
            "diagnostic-open-folder" if ready=>self.request_diagnostic_folder(ui,wire),
            "diagnostic-report-edit" if self.diagnostic_editor_visible()&&self.pending_chooser.is_none()&&self.dialog.as_ref().is_some_and(|d|!d.busy&&d.target==target)=>{if let Some(dialog)=self.dialog.as_mut(){dialog.detail=value.to_owned();}self.paint(ui);}
            "copy-launch-diagnostics" if self.detail.open => {
                let Some((id, text)) = self.detail_launch_diagnostics() else { return };
                if id != target { return; }
                match crate::platform::handle(ui, wire, "clipboard-write", &json!({ "text": text })) {
                    Ok(_) => self.toast(ui, "success", &self.lang.text("Launch diagnostics copied.")),
                    Err(error) => {
                        let reason = error.get("message").and_then(Value::as_str).unwrap_or("Could not copy launch diagnostics.");
                        self.toast(ui, "error", &self.lang.text(reason));
                    }
                }
            }
            "detail-about" => {
                self.detail.about_expanded = !self.detail.about_expanded;
                self.paint(ui);
            }
            "detail-gallery-open" => {
                if let Ok(index) = target.parse::<usize>() {
                    self.gallery = Some(index);
                    self.paint(ui);
                }
            }
            "detail-gallery-close" => {
                self.gallery = None;
                self.paint(ui);
            }
            "detail-gallery-step" => {
                if let Some(index) = self.gallery {
                    let count = self.detail_gallery().len().max(1);
                    let next = if target == "next" { (index + 1) % count } else { (index + count - 1) % count };
                    self.gallery = Some(next);
                    self.paint(ui);
                }
            }
            "store-action" => self.store_action(ui, wire, target),
            // Overlay layers.
            "dialog-cancel" if self.dialog.as_ref().is_some_and(|d|matches!(d.kind.as_str(),"steam-preparing"|"steam-running"))=>self.cancel_steam(ui,wire),
            "runtime-check-release" if ready=>self.check_runtime_release(ui,wire,target),
            "runtime-install-release" if ready=>self.install_runtime_release(ui,wire,target),
            "runtime-rollback" if ready&&self.dialog.is_none()&&self.picker.is_none()=>{
                if !self.can_rollback_runtime()||!matches!(target,"nexus"|"nexus-cachyos"){return;}
                let method=crate::core_runtime_import::rollback::REVIEW;
                let args=vec![json!(target)];
                let title=self.lang.text_cs("Runtime rollback","Návrat runtime");
                if !self.implemented(method){return;}
                match self.send(ui,wire,method,args,target){
                    Ok(id)=>self.dialog=Some(DialogState{kind:"parity-review".into(),target:id,title,detail:self.lang.text_cs("Checking…","Ověřuji…"),cancel:self.lang.t("ui.cancel_19766ed"),confirm:None,danger:None,busy:false}),
                    Err(e)=>self.toast(ui,"error",&self.lang.text(&e)),
                }
                self.paint(ui);
            }
            "runtime-import" if ready=>self.begin_runtime_chooser(ui,target),
            "runtime-root-pick" if ready=>self.begin_runtime_chooser(ui,"root"),
            "settings-backend-folder" if ready&&self.backend_folder_available()=> {
                self.request_saved_folder(ui,wire,BACKEND_FOLDER,"backend",Vec::new());
            }
            "runtime-folder-open" if ready&&self.runtime_folder_available()=> {
                if let Some(root)=self.runtime_import_root(){self.request_saved_folder(ui,wire,RUNTIME_FOLDER,&root,Vec::new());}
            }

            "dialog-cancel" if self.dialog.as_ref().is_some_and(|d|d.kind=="runtime-import-running")=>self.cancel_runtime_import(ui,wire),
            "add-launcher-to-steam" if ready&&self.launcher_steam_available()=>self.open_steam(ui,wire,None),
            "settings-auto-steam" | "settings-auto-update" if ready&&self.page=="settings"&&matches!(value,"true"|"false")=>{
                let (key,label)=if action=="settings-auto-steam"{(crate::core_settings::AUTO_STEAM,"save-auto-steam")}else{
                    if !self.implemented("update-installed-game"){return;}
                    (crate::core_settings::AUTO_GAME_UPDATES,"save-auto-update")
                };
                if self.supports_setting(key)&&!self.pending.values().any(|m|m=="update-settings") {
                    if let Err(reason)=self.send(ui,wire,"update-settings",vec![json!({(key): value=="true"})],label){
                        self.toast(ui,"error",&self.lang.text(&reason));
                    }
                }
            }
            "settings-controller-default" if ready && self.page == "settings" && self.dialog.is_none()
                && self.picker.is_none() && matches!(value, "true" | "false") && self.controller_default_editable(target) => {
                if let Err(reason) = self.send(ui, wire, "update-settings", vec![json!({(target): value == "true"})], "save-controller-default") {
                    self.toast(ui, "error", &self.lang.text(&reason));
                }
                self.paint(ui);
            }

            "dialog-cancel" if self.dialog.as_ref().is_some_and(|dialog|dialog.kind=="vc-running") => self.cancel_vc(ui,wire),
            "dialog-cancel" if self.dialog.as_ref().is_some_and(|d|d.kind=="save-import-preview") => {
                self.cancel_dialog(ui);
                if self.implemented(crate::core_save_import::DISMISS) {let _=self.send(ui,wire,crate::core_save_import::DISMISS,vec![],"save-import-dismiss");}
            }
            "dialog-cancel" if self.dialog.as_ref().is_some_and(|d|d.kind=="save-import-running") => {
                if self.can_cancel_save_import() {let _=self.send(ui,wire,crate::core_save_import::CANCEL,vec![],"save-import-cancel");}
            }
            "dialog-cancel" => self.cancel_dialog(ui),
            "game-runtime-picker" => self.open_game_runtime_picker(ui),
            "game-locale-picker" => self.open_game_locale_picker(ui),
            "game-controller-picker" if self.picker.is_none() => {
                let options = self.game_controller_options(target);
                if !options.is_empty() {
                    self.picker = Some(PickerState { kind: target.into(), title: self.controller_label(target), options });
                    self.paint(ui);
                }
            }
            "game-controller-select" if self.picker.is_none() => {
                if let Some((key, _, _)) = self.game_controller_options(target).into_iter().find(|(_, label, _)| label == value) {
                    self.select_game_controller_mode(target, &key);
                    self.paint(ui);
                }
            }
            "game-locale-select"|"game-runtime-select"=>self.select_game_setting_label(ui,if action=="game-locale-select"{"game-locale"}else{"game-runtime"},target),
            "game-settings-edit" => {
                if target=="cloud-saves-disabled" && value=="true" && !self.game_settings.as_ref().is_some_and(|draft|self.game_cloud_disable_supported(&draft.runtime)) {return;}
                if let Some(draft) = self.game_settings.as_mut().filter(|draft| draft.save_request.is_none()) {
                    match target {
                        "title" => draft.title = value.to_owned(),
                        "cloud-saves-disabled" if matches!(value,"true"|"false")=>draft.cloud_saves_disabled=value=="true",
                        "mango-hud" => draft.launch_tools.mango_hud = value == "true",
                        "gamescope" => draft.launch_tools.gamescope = value == "true",
                        "gamescope-args" => draft.launch_tools.gamescope_args = value.to_owned(),
                        "launch-options" => draft.launch_tools.launch_options = value.to_owned(),
                        _ => return,
                    }
                    self.paint(ui);
                }
            }
            "import-path-edit" if self.dialog.as_ref().is_some_and(|d| d.kind == "import-path" && !d.busy) => {
                self.import_path = target.chars().take(4097).collect();
                self.paint(ui);
            }
            "install-library-select" if ready => {
                if self.select_install_library(target) {
                    ui.set_install_library_dropdown_open(false);
                    self.paint(ui);
                    self.focus_moved(ui,8821);
                }
            }
            "install-addon-toggle" if ready => {self.toggle_install_addon(target);self.paint(ui);}
            "dialog-delete-check" if ready && self.cancel_delete_review.is_some() && self.dialog.as_ref().is_some_and(|d|d.kind=="cancel-download"&&!d.busy&&d.danger.is_some()) => {
                self.cancel_delete_checked=value=="true";
                self.cancel_delete_needs_confirmation=false;
                self.paint(ui);
            }
            "dialog-danger" if ready && self.dialog.as_ref().is_some_and(|d|d.kind=="cancel-download") => self.submit_download_cancel(ui,wire,true),
            "dialog-danger" if ready => self.confirm_delete_files_dialog(ui),
            "dialog-confirm" if ready => self.dialog_confirm(ui, wire),
            "menu-pick" if ready => self.menu_pick(ui, wire, target, value),
            "menu-open-focused"=>self.open_focused_menu(ui),
            "picker-cancel" => {
                let back=self.picker.as_ref().is_some_and(|p|p.kind=="install-library");
                self.picker = None;
                if back {
                    let selected=self.package_scope.as_ref().map(|s|{let name=s.plan.items("choices").iter().find(|r|r.text("contentId")==Some(s.content.as_str())).and_then(|r|r.text("title")).unwrap_or("").to_owned();(s.content.clone(),name)});
                    if let Some((id,name))=selected{self.show_package_preview(&id,&name,"Windows.Desktop · MSIXVC");}
                }
                self.paint(ui);
            }
            "picker-pick" => self.picker_pick(ui, wire, target),
            "picker-navigate" => self.picker_navigate(ui, wire, target),
            // Queue (Install Queue page): rows open dialogs/actions from the
            // Appendix B matrix; every action is a real channel.
            "queue-pause" if ready => {
                let mut matches = snapshot::downloads(&self.snapshot).into_iter().filter(|task| task.id == target);
                let Some(task) = matches.next() else { return };
                if matches.next().is_some() || self.queue_control_pending(task.recovered) { return; }
                if let Some(method) = task.control_method().filter(|method| self.implemented(method)) {
                    let label = if task.recovered { format!("queue-recovery:{target}") } else { "queue-control".into() };
                    if let Err(reason) = self.send(ui, wire, method, vec![json!(target)], &label) {
                        self.toast(ui, "error", &self.lang.text(&reason));
                    }
                    self.paint(ui);
                }
            }
            "queue-cancel" if ready && self.page == "downloads" && self.dialog.is_none() && self.picker.is_none() => {
                let Some((task, scope)) = self.cancellable_download(target) else { return; };
                self.cancel_download_scope = Some(scope);
                self.cancel_options_request=None;
                self.cancel_delete_review=None;
                self.cancel_dismiss_review=None;
                self.cancel_delete_checked=false;
                self.cancel_delete_needs_confirmation=false;
                self.cancel_download_deleting=false;
                if self.implemented("download-cancel-options") && task.kind.as_deref()==Some("install") && task.game_id.is_none() && !task.destination.is_empty() {
                    self.cancel_options_request=self.send(ui,wire,"download-cancel-options",vec![json!(target)],target).ok();
                }
                let title = if task.title.trim().is_empty() { task.product_id } else { task.title };
                let detail = if task.queued_recovery {
                    self.lang.text("Cancel the queued resume and leave this download paused. Downloaded files and checkpoints will be kept.")
                } else if task.destination.is_empty() && (task.status=="queued" || task.recovered) {
                    self.lang.text("Remove this waiting installation from the queue. No files have been downloaded.")
                } else {self.lang.text("Downloaded files and checkpoints will be kept.")};
                self.dialog = Some(DialogState {
                    kind: "cancel-download".into(),
                    target: target.to_owned(),
                    title: self.lang.t("ui.cancel_download_de5b23e"),
                    detail: if title.is_empty() { detail } else { format!("{title}\n\n{detail}") },
                    cancel: self.lang.t("ui.go_back_6aadac2"),
                    confirm: Some(if task.can_cancel {self.lang.t("ui.cancel_and_keep_files_85a1bb9")} else {self.lang.t("ui.keep_files_fad3259")}),
                    danger: None,
                    busy: false,
                });
                self.paint(ui);
            }
            "queue-retry" if ready && self.page == "downloads" && self.can_retry_queue_install(target) => {
                if let Some(product) = self.retry_queue_product(target) {
                    self.request_package_preview_from(ui, wire, &product, Some(target));
                }
            }
            "queue-retry" if ready && self.can_recheck_queue_update(target) => {
                if let Some(game_id) = self.queue_update_game(target) {
                    if self.set_game_detail(&game_id, false) {
                        self.refresh_detail_runtime(ui, wire);
                        self.check_game_updates(ui, wire, Some(&game_id));
                    }
                }
            }
            "queue-retry" if ready && self.can_review_queue_content(target) => {
                if let Some((game_id, product)) = self.queue_content_target(target) {
                    self.content = ContentState { open: true, game_id: game_id.clone(), retry: Some((target.into(), product)), ..ContentState::default() };
                    self.content_load(ui, wire, &game_id);
                }
            }
            "queue-log" => {
                self.expanded_download = if self.expanded_download.as_deref() == Some(target) { None } else { Some(target.to_string()) };
                self.paint(ui);
            }
            "queue-folder" if ready => {
                if self.snapshot.items("downloads").iter().any(|item| item.text("id") == Some(target)) {
                    self.request_folder(ui, wire, target, true);
                }
            }
            "queue-remove" if ready => {
                if snapshot::downloads(&self.snapshot).iter().any(|task| task.id == target && task.terminal()) {
                    self.queue_cleanup(ui, wire, "remove-download", vec![json!(target)]);
                }
            }
            "queue-clear" if ready => {
                self.queue_cleanup(ui, wire, "clear-finished-downloads", Vec::new());
            }
            // Settings: draft edits stay local until an explicit save control.
            "wizard-field" if self.wizard_can_edit() => {
                self.settings.install_root=target.to_string();
                self.paint(ui);
            }
            "wizard-browse" if self.wizard_can_edit() => {
                let default=self.settings.install_root.clone();
                self.begin_chooser(ui,ChooserPurpose::WizardInstallRoot,Some(&default));
                self.paint(ui);
            }
            "wizard-start" if ready && self.wizard_can_finish() => {
                let result=if self.implemented(crate::domain::wire::FINISH_LOCAL_SETUP) {
                    self.send(ui,wire,crate::domain::wire::FINISH_LOCAL_SETUP,vec![json!(self.settings.install_root)],"wizard-complete")
                } else {
                    let patch=json!({"installRoot":self.settings.install_root,"firstRunCompleted":true});
                    self.send(ui,wire,"update-settings",vec![patch],"wizard-complete")
                };
                match result {Ok(_)=>self.wizard_saving=true,Err(reason)=>self.toast(ui,"error",&self.lang.text(&reason))}
                self.paint(ui);
            }
            "wizard-repository" if self.wizard_active()=>{
                self.open_external(ui,wire,"https://github.com/domsvoboda/nexus-launcher/issues","The Nexus issue tracker could not be opened.");
            }
            // Xbox social: reads and explicit actions, all real channels.
            "social-new-chat"=>{self.social.choosing_chat=true;self.social.search.clear();self.social.people=None;self.social.people_request=None;self.social.search_after=None;self.social.tab="friends".into();self.social.selected=None;self.social.conversation=None;self.social.problem=None;self.paint(ui);self.social_refresh(ui,wire);}
            "social-tab" => {
                if target == "party" && (!ready || !self.social_open || !self.party_reads_available()) { return; }
                self.social.choosing_chat=false;
                self.social.tab = target.to_string();
                if target=="profile" { self.social.select_profile("me"); }
                self.social.selected = None;
                self.social.conversation = None;
                self.social.problem = None;
                self.paint(ui);
                self.social_refresh(ui, wire);
            }
            "social-refresh" => self.social_refresh(ui, wire),
            "party-refresh" if ready => { self.refresh_party_reads(ui, wire); self.request_party_recipients(ui,wire,true); }
            "party-recipient-select" if ready && !self.pad_mode => self.choose_party_recipient(ui,target),
            "party-recipient-picker" if ready => self.open_party_recipient_picker(ui),
            "party-recipient-send" if ready => self.send_party_recipient(ui,wire,target,value),
            "profile-prepare-party-invite" if ready => {
                use slint::ComponentHandle;
                if ui.window().is_visible() && self.dialog.is_none() && self.picker.is_none() && self.menu.is_none()
                    && !self.notifications_open && !self.content.open && !ui.get_shutdown_pending()
                    && self.profile_party_invite_session(target)==Some(value) {
                    self.expanded_profile=false;
                    self.intent(ui,wire,_profile,connection,"social-tab","party","");
                    self.suggest_party_recipient(ui,wire,target);
                }
            }
            "party-action" if ready => self.party_action(ui,wire,target,value),
            "social-runtime-invite-accept" if ready => self.accept_incoming_invite(ui, wire, target, value),
            "social-runtime-chat-invite-accept" if ready => self.accept_chat_invite(ui, wire, target, value),
            "runtime-recipient-open" if ready => self.open_runtime_recipients(ui,target),
            "runtime-recipient-stage" if ready&&!self.pad_mode => self.stage_runtime_recipient(ui,target,value,true),
            "runtime-picker-invite" if ready => self.submit_runtime_picker(ui,wire,target,true),
            "runtime-picker-cancel" if ready => self.submit_runtime_picker(ui,wire,target,false),
            "social-profile-retry" if ready && self.social_open && self.social.tab=="profile" => {
                if target=="history" { self.social.profile_games_failed=false; }
                else if target=="details" { self.social.profile_failed=false; }
                else { return; }
                let peer=self.social.profile_target.clone();
                self.social_load_profile(ui,wire,&peer);
                self.paint(ui);
            }
            "social-back"=>{self.social_step_back(ui);if ready{self.ensure_people_list(ui,wire);}},
            "social-people-picker" if ready && self.pad_mode => self.open_people_picker(ui),
            "social-people-select" if ready && !self.pad_mode => self.select_people_label(ui,wire,value),
            "social-people-retry" if ready => self.retry_people_list(ui, wire),
            "social-person"|"social-open-chat"=>{
                let peer=if crate::core_social::xuid(target){Some(target.to_owned())}else{
                    self.social.inbox.as_ref().and_then(|rows|rows.items("").iter().find(|row|row.text("id")==Some(target)&&row.text("type")==Some("OneToOne")&&row.items("participants").len()==1)).and_then(|row|row.items("participants").first()?.as_str()).map(str::to_owned)
                };
                if let Some(peer)=peer{
                    if self.relationship_blocks_message(&peer) { return; }
                    self.social.choosing_chat=false;
                    if self.social.selected.as_deref()!=Some(peer.as_str()){self.social.draft.clear();}
                    self.social.selected=Some(peer.clone());self.social.conversation=None;self.social.profile=None;self.social.chat_problem=None;self.social.tab="chats".into();
                    if ready{self.social_load_conversation(ui,wire,&peer);self.social_load_profile(ui,wire,&peer);}self.paint(ui);
                }
            }
            "social-pop-chat" if ready => self.open_pop_chat(ui, wire, target),
            "social-open-full-profile" if ready && self.social_open && !self.expanded_profile && self.social.tab=="profile" && self.social.profile_target==target && self.can_open_full_profile(target) => {
                self.expanded_profile=true;
                self.paint(ui);
            }
            "social-chat-refresh" => {
                if let Some(xuid) = self.social.selected.clone() {
                    if ready {
                        self.social_load_conversation(ui,wire,&xuid);
                    }
                }
            }
            "social-compose" => {
                // 512 typed characters max, 256 send limit (source chat-compose).
                self.social.draft = value.chars().take(512).collect();
                self.paint(ui);
            }
            "social-send" => self.social_send(ui, wire),
            "social-search"=>{
                self.social.search=value.chars().take(64).collect();self.social.people=None;self.social.people_request=None;
                self.social.search_after=(!self.social.search.trim().is_empty()).then(||std::time::Instant::now()+std::time::Duration::from_millis(300));self.paint(ui);
            }
            "social-search-submit"=>self.social_search(ui,wire),
            "social-person-actions" if ready => self.open_social_person_menu(ui,wire,target),
            "social-person-menu" if ready && self.social_open && crate::core_social::xuid(target) => {
                self.social.select_profile(target);
                self.social_load_profile(ui,wire,target);self.ensure_relationship(ui, wire);self.paint(ui);
            }
            "social-relationship-action" | "social-relationship-confirm" | "social-relationship-cancel" | "social-relationship-refresh" if ready => {
                self.relationship_intent(ui, wire, action, target, value);
            }
            "settings-language-menu" if ready && self.supports_setting("interfaceLanguage") && !self.interface_saving() => self.open_language_picker(ui),
            "settings-language-select" if ready && self.supports_setting("interfaceLanguage") && !self.interface_saving() => {
                if let Some((key,_,_))=self.interface_language_options().into_iter().find(|(_,label,_)|label==value){self.settings.interface_language=key;self.paint(ui);}
            }
            "settings-scale-menu" if ready && self.supports_setting(crate::core_settings::ui::SCALE) && !self.interface_saving() => {
                self.picker=Some(PickerState{kind:"interface-scale".into(),title:self.lang.text_cs("Interface scale","Měřítko rozhraní"),options:self.interface_scale_options()});
                self.paint(ui);
            }
            "settings-scale-select" if ready && self.supports_setting(crate::core_settings::ui::SCALE) && !self.interface_saving() => {
                if let Some((key,_,_))=self.interface_scale_options().into_iter().find(|(_,label,_)|label==value) {
                    self.pick_interface_scale(&key);
                    self.paint(ui);
                }
            }
            "settings-save-interface" if ready && self.page=="settings" && self.supports_setting("interfaceLanguage") && !self.interface_saving() => {
                let mut patch=json!({"interfaceLanguage":self.settings.interface_language});
                if self.supports_setting(crate::core_settings::ui::SCALE) {
                    patch[crate::core_settings::ui::SCALE]=self.settings.interface_scale.into();
                }
                if let Err(message)=self.send(ui,wire,"update-settings",vec![patch],"save-interface") {
                    self.toast(ui,"error",&self.lang.text(&message));
                }
                self.paint(ui);
            }
            "settings-tray" => {
                let value = target == "true";
                if ready && (!value || self.tray_capability == crate::platform::tray::TrayCapability::Published) {
                    let _ = self.send(ui, wire, "update-settings", vec![json!({ "closeToTray": value })], "close-to-tray");
                }
            }
            "open-component-updates" if ready && self.dialog.is_none() && self.picker.is_none() => {
                if self.snapshot.flag("componentRestartRequired")==Some(true) {
                    self.navigate_live(ui,wire,"settings");
                    self.dialog=Some(DialogState{kind:"component-restart".into(),target:String::new(),
                        title:self.lang.text_cs("Restart Nexus to finish","Restartuj Nexus pro dokončení"),
                        detail:self.lang.text_cs("Verified component updates are ready. Restart Nexus to finish.","Ověřené aktualizace jsou připravené. Restartuj Nexus pro dokončení."),
                        cancel:self.lang.text_cs("Not now","Teď ne"),confirm:Some(self.lang.text_cs("Restart Nexus","Restartovat Nexus")),danger:None,busy:false});
                    self.paint(ui);
                } else if let Some(plan)=crate::domain::snapshot::pending_component_plan(&self.snapshot).filter(|plan|plan.text("scope")!=Some("backend")) {
                    self.navigate_live(ui,wire,"settings");
                    self.show_component_plan(ui,plan);
                } else if self.expired_component_plan() {
                    self.navigate_live(ui,wire,"settings");
                    self.refresh_expired_component_plan(ui,wire);
                }
            }
            "settings-check-updates" if ready && self.page == "settings" && self.can_check_component_updates() => {
                if let Err(reason) = self.send(ui, wire, "component-updates-plan", Vec::new(), "check-components") {
                    self.toast(ui, "error", &self.lang.text(&reason));
                }
                self.paint(ui);
            }
            "account-open" => self.open_own_profile(ui, wire, ready),
            "settings-account-sign-in"|"wizard-sign-in" if ready && (action=="settings-account-sign-in" || self.wizard_active() && !self.wizard_saving && self.pending_chooser.is_none()) => {
                let method=if self.can_cancel_sign_in() {
                    Some(crate::domain::wire::CANCEL_LOGIN)
                }else if !self.account_busy()&&self.account_sign_in_available(){Some("login")}else{None};
                if let Some(method)=method{self.send_account_action(ui,wire,method);}
            }
            "account-action" if ready => {
                if let Some(method) = self.account_action() {
                    if method == crate::domain::wire::CANCEL_LOGIN || !self.account_busy() {
                        self.send_account_action(ui, wire, method);
                    }
                }
            }
            "settings-account-management" if ready=>self.manage_saved_accounts(ui,wire),
            "settings-saved-use" if ready=>self.request_saved_mutation(ui,crate::core_saved_accounts::USE,target),
            "settings-saved-forget" if ready=>self.request_saved_mutation(ui,crate::core_saved_accounts::FORGET,target),
            "settings-player-use" if ready=>self.confirm_saved_player(ui,crate::core_saved_players::USE,target),
            "settings-player-forget" if ready=>self.confirm_saved_player(ui,crate::core_saved_players::FORGET,target),
            "settings-account-sign-out" if ready=>self.request_signout(ui,false),
            "settings-player-sign-out" if ready=>self.request_signout(ui,true),
            "settings-player-sign-in" if ready && !self.account_busy()=>{
                if let Some(args)=self.player_signin_args() {self.begin_signin_browser(ui,args);}
            }
            "settings-offline-refresh" if ready=>self.check_offline_permissions(ui,wire),
            "settings-offline-toggle" if ready && matches!(value,"true"|"false")=>self.confirm_offline_permissions(ui,value=="true"),
            "settings-account-refresh" if ready && !self.account_busy() && self.account_refresh_available() => {
                self.send_account_action(ui, wire, "account-refresh");
            }
            "settings-runtime-scan" if ready => self.refresh_settings_runtimes(ui, wire),
            "settings-backend-check" if ready && self.page=="settings" && self.can_check_component_updates()=>{
                if let Err(reason)=self.send(ui,wire,"component-updates-plan",vec![json!("backend")],"check-backend-release") {
                    self.toast(ui,"error",&self.lang.text(&reason));
                }
                self.paint(ui);
            }
            "settings-backend-check" if ready && self.page == "settings" && !self.implemented("component-updates-plan") && self.can_check_backend_packages() => {
                if let Err(reason) = self.send(ui, wire, crate::core_components::BACKEND_CHECK, Vec::new(), "backend-check") {
                    self.toast(ui, "error", &self.lang.text(&reason));
                }
                self.paint(ui);
            }
            "settings-backend-import" => {
                if ready && self.implemented("backend-import") {
                    self.begin_chooser(ui, ChooserPurpose::ImportBackend, None);
                }
            }
            "settings-backend-update" if ready && self.page=="settings"=>{
                if self.implemented("component-updates-plan") {
                    if let Some(plan)=self.pending_backend_update().filter(|plan|self.can_apply_component_plan(plan)) {
                        self.show_component_plan(ui,plan);
                    }
                } else if self.implemented("backend-update") {
                    let _=self.send(ui,wire,"backend-update",Vec::new(),"backend-update");
                }
            }
            "settings-field" => {
                match target {
                    "installRoot" => self.settings.install_root = value.to_string(),
                    "market" => self.settings.market = value.to_string(),
                    "parallelDownloads" => self.settings.parallel_downloads = value.to_string(),
                    "runtimeRoot" => self.settings.runtime_root = value.to_string(),
                    "winePath" => self.settings.wine_path = value.to_string(),
                    crate::shader_cache::KEY if self.page == "settings" && self.shader_cache_editable() => self.settings.shader_cache = value.to_string(),
                    "downloadLimitMiB" => self.settings.download_limit = value.to_string(),
                    _ => {}
                }
                self.paint(ui);
            }
            "settings-browse" => {
                let (purpose, default) = match target {
                    "installRoot" => (ChooserPurpose::InstallRoot, self.settings.install_root.clone()),
                    "runtimeRoot" => (ChooserPurpose::RuntimeRoot, self.settings.runtime_root.clone()),
                    "winePath" => (ChooserPurpose::WinePath, self.settings.wine_path.clone()),
                    _ => return,
                };
                self.begin_chooser(ui, purpose, Some(&default));
            }
            "settings-save-storage" if ready && self.implemented(crate::domain::wire::SET_STORE_MARKET) => {
                if self.page != "settings" || self.parallel_pending() || self.account_request_pending(crate::domain::wire::SET_STORE_MARKET) { return; }
                let Some(new) = crate::core_market::normalized(&self.settings.market) else { return; };
                if self.supports_setting("parallelDownloads") {
                    let Some(parallel) = self.parallel_draft() else { return; };
                    if self.parallel_changed() {
                        if let Err(reason)=self.send(ui,wire,"update-settings",vec![json!({"parallelDownloads":parallel})],"save-parallel") {
                            self.toast(ui,"error",&self.lang.text(&reason));
                            return;
                        }
                    }
                }
                let previous = SettingsVm::from_json(&self.snapshot).market;
                if new != previous {
                    let _ = self.send(ui, wire, crate::domain::wire::SET_STORE_MARKET, vec![json!(previous),json!(new)], "save-market");
                }
                self.paint(ui);
            }
            "settings-save-storage" => {
                if ready {
                    let patch = json!({
                        "installRoot": self.settings.install_root,
                        "market": self.settings.market,
                        "parallelDownloads": self.parallel_draft().unwrap_or(4),
                        "runtimeRoot": self.settings.runtime_root,
                        "winePath": self.settings.wine_path,
                    });
                    let _ = self.send(ui, wire, "update-settings", vec![patch], "save-storage");
                }
            }
            "settings-save-shader" if ready && self.page == "settings" && self.shader_cache_editable() => {
                if let Some(limit) = self.shader_cache_draft() {
                    if let Err(reason) = self.send(ui, wire, "update-settings", vec![json!({ "shaderCacheLimitGiB": limit.gib() })], "save-shader") {
                        self.toast(ui, "error", &self.lang.text(&reason));
                    }
                    self.paint(ui);
                }
            }
            "settings-save-bandwidth" | "settings-clear-bandwidth" if ready && self.page=="settings" => {
                let bandwidth=if action=="settings-clear-bandwidth" {Some(0.0)} else {self.bandwidth_draft()};
                if let Some(value) = bandwidth.filter(|value| self.can_save_bandwidth(*value)) {
                    if let Err(reason) = self.send(ui, wire, "update-settings", vec![json!({ "downloadLimitMiB": value })], "save-bandwidth") {
                        self.toast(ui, "error", &self.lang.text(&reason));
                    }
                    self.paint(ui);
                }
            }
            "settings-backend-diagnostics" if ready && self.page == "settings" => self.open_backend_diagnostics(ui, wire),
            "settings-diagnostic-game" if ready && self.page == "settings" => self.open_diagnostic_game_picker(ui),
            "settings-diagnostic-select" if ready && self.page == "settings" && self.diagnostic_report_available() && self.dialog.is_none() => {
                if let Some((id,_,_)) = target.parse::<usize>().ok().and_then(|i| self.diagnostics_game_options().into_iter().nth(i)).filter(|(_,label,_)|label==value) {
                    self.diagnostics_game = (id!=":none").then_some(id);
                    self.paint(ui);
                }
            }
            "settings-diagnostic-report" if ready && self.page == "settings" => {
                let game = self.selected_diagnostics_game();
                self.open_diagnostic_report(ui, wire, game.as_ref().map(|g| g.id.as_str()));
            }
            "settings-verbose" if self.page == "settings" && self.can_edit_diagnostics() => {
                self.settings.verbose_logs = target == "true";
                self.paint(ui);
            }
            "settings-save-diagnostics" if ready && self.page == "settings" && self.can_save_diagnostics() => {
                let value = self.settings.verbose_logs;
                if let Err(reason) = self.send(ui, wire, "update-settings", vec![json!({ "verboseLogs": value })], "save-diagnostics") {
                    self.toast(ui, "error", &self.lang.text(&reason));
                }
                self.paint(ui);
            }
            "library-stop-updates" if ready && self.can_stop_game_update_check() => {
                if let Err(error) = self.send(ui, wire, "stop-game-update-check", Vec::new(), "stop-updates") {
                    self.toast(ui, "error", &error);
                }
                self.paint(ui);
            }
            "open-library-game" => self.open_game_detail(ui, wire, target),
            "queue-refresh" => {}
            _ => {}
        }
    }

    pub(crate) fn shader_cache_editable(&self) -> bool {
        self.supports_setting(crate::shader_cache::KEY)
            && !self.pending_labels.values().any(|label| label == "save-shader")
    }

    pub(crate) fn shader_cache_draft(&self) -> Option<crate::shader_cache::Limit> {
        self.settings.shader_cache.trim().parse().ok().and_then(crate::shader_cache::Limit::from_gib)
    }

    pub fn bandwidth_draft(&self) -> Option<f64> {
        self.settings.download_limit.trim().parse::<f64>().ok().filter(|value| crate::domain::util::download_limit_valid(*value))
    }

    pub fn bandwidth_available(&self) -> bool {
        self.snapshot.child("downloadBandwidth").is_some_and(|vm| vm.flag("available") == Some(true))
    }

    pub fn bandwidth_locked(&self) -> bool {
        self.snapshot.child("downloadBandwidth").is_some_and(|vm| vm.flag("locked") == Some(true))
    }

    pub(crate) fn backend_release_check_pending(&self)->bool {
        self.backend_package_check_pending() || self.pending_labels.values().any(|label|label=="check-backend-release")
    }

    pub(crate) fn backend_package_check_pending(&self) -> bool {
        self.pending.values().any(|method| matches!(method.as_str(),crate::core_components::BACKEND_CHECK | crate::core_components::BACKEND_VERIFY_DOWNLOAD))
    }

    pub(crate) fn can_check_backend_packages(&self) -> bool {
        self.implemented(crate::core_components::BACKEND_CHECK) && self.has_snapshot && self.companion_note.is_empty()
            && !self.backend_package_check_pending() && !self.component_update_check_pending() && self.dialog.is_none() && self.picker.is_none()
            && !self.snapshot.child("componentUpdates").is_some_and(|status| status.bool_or("running", false))
    }

    fn show_component_plan(&mut self, ui:&App, plan:Json) {
        if self.page!="settings" || self.dialog.is_some() || self.picker.is_some() {return;}
        let applicable = self.can_apply_component_plan(&plan);
        let mut lines = Vec::new();
        for item in plan.items("items").iter().take(12) {
            let (Some(label), Some(state)) = (item.text("label"), item.text("state")) else { continue };
            let status = match (item.text("component"),state) {
                (_,"ready") => self.lang.t("updates.ready"),
                (_,"unchanged") => self.lang.t("updates.unchanged"),
                (Some("launcher"),"deferred") => self.lang.text_cs("No update offered", "Žádná aktualizace v nabídce"),
                (_,"skipped") => self.lang.t("updates.skipped"),
                (_,"deferred") => self.lang.text_cs("Unavailable", "Nedostupné"),
                _ => continue,
            };
            let label: String = label.chars().take(112).collect();
            let version = |key| item.text(key).filter(|v| v.len() <= 80 && !v.chars().any(char::is_control));
            let versions = match (version("currentVersion"), version("targetVersion")) {
                (Some(current), Some(target)) if current != target => format!(" ({current} → {target})"),
                (Some(current), _) => format!(" ({current})"),
                (_, Some(target)) => format!(" ({target})"),
                _ => String::new(),
            };
            lines.push(format!("{label}: {status}{versions}"));
        }
        if lines.is_empty() { lines.push(self.lang.text("No component update results are available.")); }
        let backend=plan.text("scope")==Some("backend");
        if applicable && backend {lines.push(self.lang.text_cs("Only Nexus Backend will be updated. Restart Nexus to use the new version.","Aktualizuje se jen Nexus Backend. Nová verze se použije po restartu Nexusu."));}
        if applicable && plan.items("items").iter().any(|row|row.text("component")==Some("runtime")&&row.text("state")==Some("ready")) {
            lines.push(self.lang.text_cs("Runtime updates reconnect verified prefix links and remove unused versions, including an unused rollback version. Games and saves stay in place.",
                "Aktualizace runtime přepojí ověřené odkazy v prefixech a smažou nepoužívané verze, případně i verzi pro návrat. Hry a uložené pozice zůstanou na místě."));
        }
        self.dialog = Some(DialogState {
            kind: "component-update-preview".into(), target: plan.string("id"),
            title: if backend {self.lang.text_cs("Nexus Backend update","Aktualizace backendu Nexus")} else {self.lang.text_cs("Component updates", "Aktualizace součástí")}, detail: lines.join("\n\n"),
            cancel: self.lang.t("ui.close_7d9eb7a"), confirm: applicable.then(|| if backend {self.lang.text_cs("Update backend","Aktualizovat backend")} else {self.lang.text_cs("Update all", "Aktualizovat vše")}), danger: None, busy: false,
        });
        self.component_update_plan = applicable.then_some(plan);
        self.component_update_retry = None;
        self.paint(ui);
    }
    pub(crate) fn pending_backend_update(&self)->Option<Json> {
        let status=self.snapshot.child("componentUpdates")?;
        let backend=status.child("backend")?;
        let plan=backend.child("plan")?;
        let id=plan.text("id")?;
        (status.flag("running")!=Some(true) && plan.text("scope")==Some("backend")
            && backend.child("result").and_then(|v|v.text("planId"))!=Some(id)
            && plan.flag("nativeApplySupported")==Some(true)
            && matches!(plan.items("items"),[row] if row.text("id")==Some("backend") && row.text("component")==Some("backend") && row.text("state")==Some("ready"))
            && plan.text("createdAt").and_then(|at|chrono::DateTime::parse_from_rfc3339(at).ok())
                .is_some_and(|at|(0..300).contains(&chrono::Utc::now().signed_duration_since(at).num_seconds())))
            .then(||plan.clone())
    }

    pub(crate) fn backend_update_enabled(&self)->bool {
        self.dialog.is_none() && self.picker.is_none() && self.pending_backend_update().is_some_and(|plan|self.can_apply_component_plan(&plan))
    }

    pub(crate) fn component_update_ready(&self) -> bool {
        crate::domain::snapshot::pending_component_plan(&self.snapshot).is_some_and(|plan|plan.text("scope")!=Some("backend"))
    }

    pub fn component_update_check_pending(&self) -> bool {
        self.pending.values().any(|method| method == "component-updates-plan")
    }

    fn expired_component_plan(&self)->bool {
        self.snapshot.child("componentUpdates").is_some_and(|status| {
            status.child("plan").is_some_and(|plan|snapshot::component_plan_expired(plan)
                && status.child("result").and_then(|result|result.text("planId"))!=plan.text("id"))
        })
    }

    fn refresh_expired_component_plan(&mut self,ui:&App,wire:&Wire) {
        if self.expired_component_plan() && self.can_check_component_updates()
            && self.send(ui,wire,"component-updates-plan",Vec::new(),"refresh-expired-components").is_ok() {self.paint(ui);}
    }

    pub fn can_check_component_updates(&self) -> bool {
        self.implemented("component-updates-plan") && self.has_snapshot && self.companion_note.is_empty()
            && !self.component_update_check_pending() && !self.backend_package_check_pending() && self.dialog.is_none() && self.picker.is_none()
            && !self.snapshot.child("componentUpdates").is_some_and(|status| status.bool_or("running", false))
            && !self.snapshot.child("runtimeImport").is_some_and(|status|status.flag("running")==Some(true))
            && !self.snapshot.child("gameOperation").is_some_and(|status|matches!(status.text("status"),Some("preparing"|"running"|"stopping"|"finalizing")))
            && !self.snapshot.items("downloads").iter().any(|row|matches!(row.text("status"),Some("queued"|"running"))
                || row.text("status")==Some("paused") && row.flag("canPause")==Some(true))
    }

    fn can_apply_component_plan(&self, plan: &Json) -> bool {
        let current=self.snapshot.child("componentUpdates").and_then(|status| {
            let section=if plan.text("scope")==Some("backend") {status.child("backend")?}else{status};
            section.child("plan")
        });
        if self.snapshot.child("gameOperation").is_some_and(|op|matches!(op.text("status"),Some("preparing"|"running"|"stopping"|"finalizing")))
            || self.snapshot.items("downloads").iter().any(|row|matches!(row.text("status"),Some("running"|"queued")))
            || self.page != "settings" || !self.companion_note.is_empty() || !self.implemented("component-updates-apply")
            || self.pending.values().any(|method| method == "component-updates-apply")
            || plan.flag("nativeApplySupported") != Some(true) || snapshot::component_plan_expired(plan)
            || (plan.text("scope")==Some("backend") && current!=Some(plan))
            || self.snapshot.child("componentUpdates")
                .is_some_and(|status| status.flag("running") == Some(true)) { return false; }
        if !plan.text("id").is_some_and(|id| !id.is_empty() && id.len() <= 80
            && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')) { return false; }
        let items = plan.items("items");
        let mut ready = items.iter().filter(|item| item.text("state") == Some("ready")).peekable();
        items.len() <= 12 && ready.peek().is_some() && ready.all(Self::supported_component)
    }

    fn supported_component(item: &Json) -> bool {
        matches!((item.text("component"), item.text("id")), (Some("backend"), Some("backend"))
            | (Some("runtime"), Some("runtime-nexus" | "runtime-nexus-cachyos")) | (Some("launcher"), Some("launcher")))
    }

    fn retry_component(plan: &Json, result: &Value) -> Option<(String, String, bool)> {
        let planned = plan.items("items");
        let result = Json::from_value(result);
        let items = result.items("items");
        // The coordinator stops at the first failure; never silently choose
        // one item when an inconsistent result offers several retries.
        let mut retryable = items.iter().filter(|item| item.flag("retryable") == Some(true));
        let item = retryable.next()?;
        if retryable.next().is_some() { return None; }
        let id = item.text("id")?;
        let committed = match (item.text("outcome"), item.flag("committed")) {
            (Some("committed-needs-attention"), Some(true)) => true,
            (Some("failed-before-commit"), Some(false)) => false,
            _ => return None,
        };
        let row = planned.iter().find(|row| row.text("id") == Some(id) && row.text("state") == Some("ready")
            && Self::supported_component(row))?;
        let title = row.text("label").unwrap_or(id).chars().filter(|ch| !ch.is_control()).take(112).collect();
        Some((id.to_owned(), title, committed))
    }

    fn component_update_result(&self, plan: Option<&Json>, result: &Value) -> String {
        let result = Json::from_value(result);
        let planned = plan.map(|plan| plan.items("items")).unwrap_or_default();
        let mut lines = Vec::new();
        for item in result.items("items").iter().take(12) {
            let Some(id) = item.text("id") else { continue };
            let label: String = planned.iter().find(|row| row.text("id") == Some(id)).and_then(|row| row.text("label"))
                .unwrap_or(id).chars().filter(|ch| !ch.is_control()).take(112).collect();
            let outcome = match item.text("outcome") {
                Some("updated") => self.lang.text("Updated"),
                Some("unchanged") => self.lang.t("updates.unchanged"),
                Some("skipped") => self.lang.t("updates.skipped"),
                Some("deferred") => self.lang.t("updates.deferred"),
                Some("stale") => self.lang.text("Stale plan"),
                Some("not-run") => self.lang.text("Not run"),
                Some("failed-before-commit") => self.lang.text("Failed before applying"),
                Some("committed-needs-attention") => self.lang.text("Applied, needs attention"),
                _ => self.lang.text("Result could not be verified"),
            };
            let mut line = format!("{label}: {outcome}");
            if let Some(message) = item.text("message") {
                let message: String = message.chars().filter(|ch| !ch.is_control()).take(320).collect();
                if !message.is_empty() { line.push_str(&format!("\n{}", self.lang.text(&message))); }
            }
            if matches!(id,"runtime-nexus"|"runtime-nexus-cachyos") && item.text("outcome")==Some("updated") {
                if let Some(notice)=self.old_runtime_cleanup_notice(item.text("oldRuntimeCleanup")) {
                    line.push('\n');line.push_str(&notice);
                }
            }
            lines.push(line);
        }
        if lines.is_empty() { return self.lang.text("No component update results are available."); }
        lines.join("\n\n")
    }

    fn old_runtime_cleanup_notice(&self,status:Option<&str>)->Option<String> {
        Some(match status? {
            "referenced"=>self.lang.text_cs("An older runtime was kept because an existing prefix still uses its files.","Starší runtime zůstal na disku, protože jeho soubory ještě používá některý prefix."),
            "unverified"=>self.lang.text_cs("Some old runtime files could not be verified and were kept.","Některé soubory staršího runtime nešlo ověřit, proto zůstaly na disku."),
            "incomplete"=>self.lang.text_cs("The new runtime is active, but checking whether older versions can be removed did not finish.","Nový runtime je aktivní, ale kontrola, zda lze smazat starší verze, nedoběhla."),
            "stopped"=>self.lang.text_cs("The new runtime is active. Cleanup stopped before all unused versions could be removed.","Nový runtime je aktivní. Úklid se zastavil před odstraněním všech nepoužívaných verzí."),
            _=>return None,
        })
    }

    pub fn component_update_phase(&self, plan_id: &str) -> Option<String> {
        let status = self.snapshot.child("componentUpdates")?;
        if status.flag("running") != Some(true) {return None;}
        let section=if status.child("plan").and_then(|p|p.text("id"))==Some(plan_id) {status} else {
            status.child("backend").filter(|b|b.child("plan").and_then(|p|p.text("id"))==Some(plan_id))?
        };
        let phase: String = section.text("phase")?.chars().filter(|ch| !ch.is_control()).take(112).collect();
        (!phase.is_empty()).then_some(phase)
    }

    pub(crate) fn parallel_draft(&self) -> Option<i64> {
        self.settings.parallel_downloads.trim().parse().ok().filter(|value|crate::core_settings::valid_parallel_downloads(*value))
    }

    pub(crate) fn parallel_pending(&self) -> bool {
        self.pending_labels.values().any(|label|label=="save-parallel")
    }

    pub(crate) fn parallel_changed(&self) -> bool {
        self.parallel_draft().is_some_and(|value|value!=i64::from(SettingsVm::from_json(&self.snapshot).parallel_downloads))
    }

    pub fn bandwidth_pending(&self) -> bool {
        self.pending_labels.values().any(|label| label == "save-bandwidth")
    }

    pub fn can_save_bandwidth(&self, value: f64) -> bool {
        self.supports_setting("downloadLimitMiB") && !self.bandwidth_locked()
            && !self.bandwidth_pending() && (value == 0.0 || self.bandwidth_available())
    }

    pub fn game_update_stopping(&self) -> bool {
        self.pending.values().any(|method| method == "stop-game-update-check")
    }

    pub fn game_update_checking(&self) -> bool {
        self.pending.values().any(|method| method == "check-game-updates") || snapshot::any_game_update_checking(&self.snapshot)
    }

    pub fn can_stop_game_update_check(&self) -> bool {
        self.implemented("stop-game-update-check") && self.companion_note.is_empty()
            && self.game_update_checking() && !self.game_update_stopping()
    }

    pub fn can_check_game_updates(&self) -> bool {
        let auth = AuthVm::from_json(&self.snapshot);
        let game_busy = self.snapshot.child("gameOperation").is_some_and(|op| matches!(op.text("status"), Some("preparing" | "stopping" | "finalizing")));
        self.implemented("check-game-updates") && self.companion_note.is_empty() && auth.stored == Some(true) && !auth.running
            && !self.snapshot.items("games").is_empty() && !game_busy && !self.game_update_checking() && !self.game_update_stopping()
            && !self.pending.values().any(|method|method=="launch-game")
    }

    fn can_check_game_update(&self, id: &str) -> bool {
        self.can_check_game_updates() && snapshot::game(&self.snapshot, id).is_some_and(|game| {
            game.ready() && game.store_id.is_some()
                && !self.snapshot.child("gameOperation").is_some_and(|op| op.text("status") == Some("running") && op.text("gameId") == Some(id))
                && !snapshot::downloads(&self.snapshot).iter().any(|task| task.active() && task.game_id.as_deref() == Some(id))
        })
    }

    fn update_ui_scope(&self, id: &str) -> Option<String> {
        let game = self.snapshot.items("games").into_iter().find(|game| game.text("id") == Some(id))?;
        let update = self.snapshot.child("gameUpdates")?.child(id)?;
        if update.flag("available") != Some(true) || update.flag("checking") == Some(true) { return None; }
        Some(json!([self.library_identity(), game.text("path"), game.text("installedVersion"), update.text("latestVersion"), update.text("checkedAt")]).to_string())
    }

    fn can_preview_game_update(&self, game: &str) -> bool {
        self.can_check_game_update(game) && !self.library_profile_active() && self.dialog.is_none()
            && self.update_preview_request.is_none() && self.implemented("game-update-preview")
            && !self.pending.values().any(|method| method == "update-installed-game")
    }

    fn preview_game_update(&mut self, ui: &App, wire: &Wire, game: &str) {
        if !self.can_preview_game_update(game) { return; }
        let Some(scope) = self.update_ui_scope(game) else { return };
        match self.send(ui, wire, "game-update-preview", vec![json!(game)], "game-update-preview") {
            Ok(id) => {
                self.update_preview_request = Some((id, game.to_owned(), scope));
                self.update_confirmation = None;
                self.dialog = Some(DialogState { kind: "game-update-loading".into(), target: game.to_owned(),
                    title: self.lang.text("Game update"), detail: self.lang.text("Checking whether the update can be prepared…"),
                    cancel: self.lang.t("ui.cancel_19766ed"), confirm: None, danger: None, busy: false });
                self.paint(ui);
            }
            Err(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
        }
    }

    fn check_game_updates(&mut self, ui: &App, wire: &Wire, game: Option<&str>) {
        if !game.map_or_else(|| self.can_check_game_updates(), |id| self.can_check_game_update(id)) { return; }
        let args = game.into_iter().map(|id| json!(id)).collect();
        if let Err(error) = self.send(ui, wire, "check-game-updates", args, "check-updates") {
            self.toast(ui, "error", &self.lang.text(&error));
        }
        self.paint(ui);
    }

    pub(crate) fn can_review_download_delete(&self,row:&snapshot::DownloadVm)->bool {
        self.implemented("download-cancel-options") && row.recovered && row.status=="paused"
            && row.kind.as_deref()==Some("install") && row.game_id.is_none() && !row.destination.is_empty()
    }

    fn cancellable_download(&self, id: &str) -> Option<(snapshot::DownloadVm, [String; 8])> {
        if !self.implemented("cancel-download") || !self.companion_note.is_empty() || self.cancel_download_request.is_some() { return None; }
        let mut rows = snapshot::downloads(&self.snapshot).into_iter().filter(|row| row.id == id);
        let row = rows.next()?;
        if rows.next().is_some() || !row.active() || (!row.can_cancel && !self.can_review_download_delete(&row)) || row.cancelling
            || (row.recovered && self.checkpoint_resume_pending(id)) { return None; }
        let scope = [row.product_id.clone(), row.destination.clone(), row.kind.clone().unwrap_or_default(), row.game_id.clone().unwrap_or_default(),row.queued_recovery.to_string(),row.status.clone(),row.recovered.to_string(),row.can_cancel.to_string()];
        Some((row, scope))
    }

    fn queue_cleanup(&mut self, ui: &App, wire: &Wire, method: &str, args: Vec<Value>) {
        if !self.implemented(method) || self.queue_cleanup_pending() { return; }
        if let Err(reason) = self.send(ui, wire, method, args, method) {
            self.toast(ui, "error", &self.lang.text(&reason));
        }
        self.paint(ui);
    }

    fn home_spotlight_matches(&self, ui: &App, key: &str) -> bool {
        use slint::Model;
        self.page=="home" && !self.detail.open && !key.is_empty()
            && ui.get_home_spotlight_action().row_data(0).is_some_and(|visible|visible.as_str()==key)
    }

    fn home_primary(&mut self, ui: &App, wire: &Wire) {
        if self.page != "home" || self.detail.open { return; }
        let Some(featured) = self.home_recent().into_iter().next() else {
            self.navigate_live(ui, wire, "library");
            return;
        };
        if snapshot::xbox_recent_key(&featured.id) {
            self.open_home_recent(ui, wire, &featured);
            return;
        }
        if self.game_busy(&featured.id) {
            self.dispatch_game_action(ui, wire, &featured.id, false);
        } else if self.home_vc_blocks_play(&featured.id) {
            self.open_game_detail(ui, wire, &featured.id);
        } else if self.can_attempt_home(&featured.id) {
            self.dispatch_game_action(ui, wire, &featured.id, self.can_launch_home(&featured.id));
        } else if !self.home_runtime_checking(&featured.id) {
            self.navigate_live(ui, wire, "settings");
        }
    }

    fn open_home_recent(&mut self, ui: &App, wire: &Wire, game: &snapshot::GameVm) {
        if !snapshot::xbox_recent_key(&game.id) {
            self.open_game_detail(ui, wire, &game.id);
        } else if let Some(product_id) = game.store_id.as_ref() {
            // Catalog history can show details and the Store page. It never
            // populates an installed id or follows the installed Play path.
            self.detail = DetailState {
                open: true,
                kind: "catalog".into(),
                product_id: product_id.clone(),
                metadata: Some(Json::from_value(&json!({"title":game.title}))),
                back_to: "home".into(),
                ..DetailState::default()
            };
            self.detail_load_metadata(ui, wire);
            self.paint(ui);
        } else if self.implemented("catalog-search") {
            self.navigate(ui, "store");
            let query = &game.title[..game.title.floor_char_boundary(120)];
            self.store_search(ui, wire, query.trim_end());
        }
    }

    fn toast(&mut self, ui: &App, kind: &str, message: &str) {
        self.toast = Some((kind.to_owned(), message.to_owned()));
        self.toast_seq = self.toast_seq.wrapping_add(1);
        self.toast_until = Some(std::time::Instant::now() + std::time::Duration::from_secs(if kind == "error" { 9 } else { 5 }));
        self.paint(ui);
    }

    pub(crate) fn advance_toast(&mut self, ui: &App, now: std::time::Instant) {
        if self.toast_until.is_some_and(|until| now >= until) {
            self.toast_until = None;
            if self.toast.take().is_some() { self.paint(ui); }
        }
    }

    // -------------------------------------------------------------- library

    fn library_identity(&self) -> String {
        let auth = AuthVm::from_json(&self.snapshot);
        let settings = SettingsVm::from_json(&self.snapshot);
        json!([auth.stored, auth.username, auth.running, settings.market, self.library.kind, self.library.sort]).to_string()
    }

    pub fn library_available(&self) -> bool {
        let auth = AuthVm::from_json(&self.snapshot);
        self.implemented("account-library") && self.companion_note.is_empty() && auth.stored == Some(true)
            && !auth.running && auth.username.is_some()
            && self.snapshot.child("credentialStore").and_then(|store| store.text("provider")) == Some("portable")
    }

    pub fn library_page_current(&self) -> bool {
        self.library_available() && self.library.loaded_identity == self.library_identity()
    }

    pub(crate) fn library_install_active(&self) -> bool {
        self.snapshot.flag(crate::core_game_content::INSTALL_ACTIVE) == Some(true)
    }

    fn library_profile_active(&self) -> bool {
        self.library_install_active() || self.snapshot.child("gameOperation").is_some_and(|op|
            matches!(op.text("status"), Some("preparing" | "running" | "stopping" | "finalizing")))
    }

    pub fn library_searching(&self) -> bool {
        self.library_page_current() && !self.library.refresh_after_install && self.library.play_state != "installed"
            && !self.library.query.trim().is_empty() && self.library.error.is_none()
            && (self.library.loading || self.library.page.as_ref().and_then(|page| page.text("cursor")).is_some())
    }

    /// The query filters locally. It may only advance the current account's
    /// cursor after the same 300 ms idle time as Electron, one page in flight.
    pub fn advance_library_search(&mut self, ui: &App, wire: &Wire) {
        if self.page == "library" && self.library_searching() && !self.library.loading
            && self.library.search_after.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
            self.library_load(ui, wire, false);
        }
    }

    /// The request args mirror preload: (kind, cursor, refresh, sort).
    pub fn library_load(&mut self, ui: &App, wire: &Wire, refresh: bool) {
        if refresh && !self.library.loading { self.library.cursor_recovered=false; }
        self.load_library_page(ui,wire,refresh);
    }
    fn load_library_page(&mut self, ui: &App, wire: &Wire, refresh: bool) {
        let identity = self.library_identity();
        if identity != self.library.loaded_identity || !self.library_available() {
            self.library.cursor_recovered=false;
            self.library_request = None;
            self.library.loading = false;
            self.library.refresh_after_install = false;
            self.library.page = None;
        }
        if self.library.loading || (self.library.refresh_after_install && self.library_profile_active()) { return; }
        let refresh = std::mem::take(&mut self.library.refresh_after_install) || refresh;
        self.library.loaded_identity = identity;
        self.library.generation += 1;
        self.library.error = None;
        if !self.library_available() {
            self.paint(ui);
            return;
        }
        let cursor = if refresh { Value::Null } else { self.library.page.as_ref().and_then(|page| page.text("cursor")).map(|text| json!(text)).unwrap_or(Value::Null) };
        let more = !cursor.is_null();
        let sort = self.library.sort.clone().map(|sort| json!(sort)).unwrap_or(Value::Null);
        let args = vec![json!(self.library.kind), cursor, json!(refresh), sort];
        match self.send(ui, wire, "account-library", args, "library") {
            Ok(id) => {
                self.library.loading = true;
                self.library_request = Some(id.clone());
                self.pending_kind.insert(id, if more { "library-more".into() } else { "library-first".into() });
            }
            Err(reason) => self.library.error = Some(reason),
        }
        self.paint(ui);
    }

    fn ensure_library(&mut self, ui: &App, wire: &Wire) {
        if self.page == "library" && self.library.loaded_identity != self.library_identity() {
            self.library_load(ui, wire, false);
        } else if self.page == "library" && self.library.refresh_after_install && !self.library_profile_active() {
            self.library_load(ui, wire, true);
        }
    }

    fn change_library_filter(&mut self, ui: &App, wire: &Wire, field: &str, value: &str) {
        let changes_request = match field {
            "library-access" if matches!(value, "all" | "owned" | "gamepass" | "other") && value != self.library.kind => {
                self.library.kind = value.into();
                if value != "gamepass" { self.library.sort = None; }
                true
            }
            "library-play" if matches!(value, "all" | "installed" | "installable") && value != self.library.play_state => {
                self.library.play_state = value.into();
                false
            }
            "library-sort" if self.library.kind == "gamepass" && matches!(value, "default" | "recent-gamepass") => {
                let sort = (value == "recent-gamepass").then(|| value.to_owned());
                if sort == self.library.sort { return; }
                self.library.sort = sort;
                true
            }
            _ => return,
        };
        if self.has_snapshot && self.companion_note.is_empty() {
            // Search, account state and loaded results never enter persistent preferences.
            let mut filters = json!({ "kind": self.library.kind, "playState": self.library.play_state });
            if let Some(sort) = &self.library.sort { filters["sort"] = json!(sort); }
            let request = if self.implemented(crate::domain::wire::SET_LIBRARY_FILTERS) {
                Some((crate::domain::wire::SET_LIBRARY_FILTERS, filters))
            } else if self.implemented("update-settings") {
                Some(("update-settings", json!({ "libraryFilters": filters })))
            } else { None };
            if let Some((method, arg)) = request {
                if let Err(error) = self.send(ui, wire, method, vec![arg], "library-filters") {
                    self.toast(ui, "error", &error);
                }
            }
        }
        if changes_request { self.reset_library(ui, wire); } else { self.paint(ui); }
    }

    fn reset_library(&mut self, ui: &App, wire: &Wire) {
        self.library.page = None;
        self.library.error = None;
        self.library_load(ui, wire, false);
    }

    // ------------------------------------------------------------- game pass

    /// Bounded, anonymous public catalog read issued when Home becomes visible.
    /// It needs no account and triggers no backend/runtime action; its reply can
    /// only ever fill the Game Pass shelf.
    pub fn gamepass_load(&mut self, ui: &App, wire: &Wire, force: bool) {
        if self.page!="home" && !self.recent_collection_open {return;}
        self.load_home_feed(ui,wire,1,force);
    }

    pub(crate)fn global_suggestions_loading(&self)->bool{
        self.global_suggest_after.is_some()||self.global_suggest_request.as_ref().is_some_and(|(_,query)|query==self.search.trim())
    }
    pub(crate)fn advance_global_search(&mut self,ui:&App,wire:&Wire){
        if !self.search_open||!self.has_snapshot||!self.companion_note.is_empty()||!self.global_suggest_after.is_some_and(|at|std::time::Instant::now()>=at){return;}
        self.global_suggest_after=None;let query=self.search.trim().to_owned();
        if query.chars().count()<2||!self.implemented("catalog-search"){self.paint(ui);return;}
        if let Ok(id)=self.send(ui,wire,"catalog-search",vec![json!(query)],"global-suggest"){self.global_suggest_request=Some((id,query));}
        self.paint(ui);
    }
    // ---------------------------------------------------------------- store

    fn store_load_featured(&mut self, ui: &App, wire: &Wire, force: bool) {
        self.load_home_feed(ui,wire,0,force);
    }

    fn load_home_feed(&mut self,ui:&App,wire:&Wire,index:usize,force:bool) {
        let method=["catalog-featured","catalog-recent-gamepass"][index];
        let now=std::time::Instant::now();
        if !self.has_snapshot || !self.implemented(method) || !self.companion_note.is_empty() || self.home_feed_requests[index].is_some()
            || (!force && self.home_feed_next[index].is_some_and(|due|now<due)){return;}
        self.home_feed_next[index]=Some(now+std::time::Duration::from_secs(30));
        let Ok(id)=self.send(ui,wire,method,Vec::new(),method) else {return;};
        self.home_feed_requests[index]=Some((id,self.ui_catalog_market()));
        if index==0 {self.store.featured_loading=true;self.store.featured_error=None;}
        else {
            self.gamepass.error=None;
            if self.gamepass.shelf.is_none() {self.gamepass.phase=GamepassPhase::Loading;}
        }
        self.paint(ui);
    }

    fn home_feed_reply(&mut self,ui:&App,wire:&Wire,id:&str,index:usize,ok:bool,result:&Value) {
        let Some((_,market))=self.home_feed_requests[index].take_if(|(request,_)|request==id) else{return;};
        if market!=self.ui_catalog_market(){return;}
        let good=ok && result["products"].is_array() && market.as_deref().is_some_and(|value|result["market"]==value);
        if good {
            self.home_feed_next[index]=Some(std::time::Instant::now()+std::time::Duration::from_secs(300));
            self.remember_home_feed(index,market.as_deref().unwrap(),result);
        }
        if index==0 {
            self.store.featured_loading=false;
            if good {
                self.seed_featured(Json::from_value(result));
                self.start_store_continuation(ui,wire);
            } else if self.store.featured.is_none() {self.store.featured_error=Some(self.lang.text("Microsoft Store could not be loaded. Check your connection and retry."));}
        } else if good {
            self.gamepass.phase=if result["products"].as_array().is_some_and(Vec::is_empty){GamepassPhase::Empty}else{GamepassPhase::Rows};
            self.gamepass.shelf=Some(Json::from_value(result));
            self.gamepass.error=None;
        } else if self.gamepass.shelf.is_some() {self.gamepass.phase=GamepassPhase::Stale;}
        else {
            self.gamepass.phase=GamepassPhase::Error;
            self.gamepass.error=Some(self.lang.t("ui.the_pc_game_pass_catalog_could_not_be_loaded_check_9d5d552"));
        }
        self.paint(ui);
    }

    fn store_load_browse(&mut self, ui: &App, wire: &Wire) {
        if self.store.browse_loading {
            return;
        }
        self.store.browse_loading = true;
        self.store.browse_error = None;
        // Preload passes an optional cursor as `undefined`; the companion's
        // argument contract therefore expects the argument to be ABSENT, not
        // JSON null, for the first page.
        let args = match self.store.browse.as_ref().and_then(|page| page.text("cursor")) {
            Some(cursor) => vec![json!(cursor)],
            None => Vec::new(),
        };
        if self.send(ui, wire, "catalog-browse", args, "browse").is_err() {
            self.store.browse_loading = false;
        }
        self.paint(ui);
    }

    fn store_search(&mut self, ui: &App, wire: &Wire, query: &str) {
        self.recent_collection_open=false;
        self.store.generation += 1;
        self.store.search_query = query.to_string();
        self.store.searching = true;
        self.store.search_error = None;
        self.store.search = None;
        if self.send(ui, wire, "catalog-search", vec![json!(query)], "search").is_err() {
            self.store.searching = false;
        }
        self.paint(ui);
    }

    fn store_load_more(&mut self, ui: &App, wire: &Wire) {
        if self.store.searching||self.store.browse_loading{return;}
        let search_mode = self.store.search.is_some() || self.store.searching;
        if search_mode {
            let Some(page) = self.store.search.clone() else { return };
            let (Some(cursor), true) = (page.text("cursor").map(str::to_string), page.bool_or("hasMore", false)) else { return };
            let query = self.store.search_query.clone();
            if self.send(ui, wire, "catalog-search", vec![json!(query), json!(cursor)], "search-more").is_err() {return;}
            self.store.searching=true;
            self.paint(ui);
        } else {
            self.store_load_browse(ui, wire);
        }
    }

    // -------------------------------------------------------------- detail

    /// Detail "Manage" menu (`GameMenuActions`). Enablement follows the source:
    /// update needs a store id + ready state + streaming capability and no
    /// active download; shortcuts need a ready installation; VC install needs
    /// a ready installation and the backend's own verdict (not known until
    /// `game-launch-options` is read, so it stays disabled here).
    /// Requests `store-access` for the visible products, in bounded batches, only
    /// when the backend can supply it. Never sent without a signed-in account.
    pub fn request_store_access(&mut self, ui: &App, wire: &Wire, products: &[String]) {
        if !self.implemented("store-access") || !self.library_available() || self.pending.values().any(|method| method == "store-access") { return; }
        let product_ids: Vec<String> = products.iter().filter(|id| id.len() == 12 && id.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())).take(24).cloned().collect();
        if product_ids.is_empty() { return; }
        let scope = self.library_identity();
        if self.store_access_attempt.as_ref().is_some_and(|(ids, account, at)| ids == &product_ids && account == &scope && at.elapsed().as_secs() < 30) { return; }
        self.store_access_attempt = Some((product_ids.clone(), scope, std::time::Instant::now()));
        let _ = self.send(ui, wire, "store-access", vec![json!(product_ids)], "store-access");
    }

    fn current_store_access(&self) -> Option<&Json> {
        let access = self.store_access.as_ref()?;
        let auth = AuthVm::from_json(&self.snapshot);
        let account = auth.username.as_deref()?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as f64;
        if auth.stored != Some(true) || auth.running || access.text("account") != Some(account)
            || access.text("configuredMarket") != Some(SettingsVm::from_json(&self.snapshot).market.as_str())
            || access.number("expiresAtMs")? <= now { return None; }
        Some(access)
    }

    pub fn product_access(&self, product_id: &str) -> Option<String> {
        self.current_store_access()?.child("accessByProductId")?.text(product_id).map(str::to_string)
    }

    pub fn bundle_install_available(&self, product_id: &str) -> bool {
        self.current_store_access().and_then(|proof| proof.child("bundleInstallByProductId"))
            .and_then(|rows| rows.flag(product_id)) == Some(true)
    }

    /// Separate account-bound route. It never marks the visible edition owned.
    pub fn subscription_base(&self, offer:&str)->Option<&str> {
        self.current_store_access()?.child("subscriptionBaseByOffer")?.text(offer)
            .filter(|base|*base!=offer && crate::core_entitlements::product_id(base))
    }

    pub fn detail_subscription_base(&self)->Option<&str> {
        (self.detail.back_to!="library").then(||self.subscription_base(&self.detail.product_id)).flatten()
    }

    fn detail_install_product(&self)->&str {
        self.detail_subscription_base().unwrap_or(&self.detail.product_id)
    }

    pub fn detail_bundle_install(&self) -> bool {
        if self.detail.back_to == "library" {
            self.library_product(&self.detail.product_id).is_some_and(|row|row.text("access")==Some("bundle"))
        } else { self.bundle_install_available(&self.detail.product_id) }
    }

    pub(crate) fn game_update_button(&self, id: &str) -> Option<MenuItemSpec> {
        self.game_menu_items(id).into_iter().find(|item| matches!(item.action.as_str(),"apply-game-update"|"update-downloads"|"preview-update"))
    }

    fn open_game_update(&mut self, ui:&App, wire:&Wire, id:&str) {
        if self.dialog.is_some() || self.picker.is_some() || !self.companion_note.is_empty() { return; }
        let Some(button)=self.game_update_button(id).filter(|item|item.enabled) else{return;};
        match button.action.as_str() {
            "apply-game-update" => {
                if let Err(reason)=self.send(ui,wire,"update-installed-game",vec![json!(id)],"update-installed-game") {
                    self.toast(ui,"error",&self.lang.text(&reason));
                }
                self.paint(ui);
            }
            "update-downloads" => { self.queue_updates=true; self.navigate_live(ui,wire,"downloads"); }
            "preview-update" => self.preview_game_update(ui,wire,id),
            _=>(),
        }
    }

    fn game_menu_items(&self, id: &str) -> Vec<MenuItemSpec> {
        let game = snapshot::game(&self.snapshot, id);
        let busy = self
            .snapshot
            .child("gameOperation")
            .filter(|operation| operation.text("gameId") == Some(id))
            .map(|operation| matches!(operation.text("status").unwrap_or(""), "preparing" | "running" | "stopping" | "finalizing"))
            .unwrap_or(false);
        // Queue admission and Manage content are safe during ordinary Play.
        // The worker still waits for the running title's paths to be released.
        let queueable=!busy||self.game_delays_installs();
        let has_store = game.as_ref().is_some_and(|game| game.store_id.is_some());
        let checking = self.snapshot.child("gameUpdates").and_then(|updates| updates.child(id))
            .is_some_and(|update| update.flag("checking") == Some(true));
        let mut items: Vec<MenuItemSpec> = Vec::new();
        let mut push = |action: &str, label: String, enabled: bool, danger: bool| {
            let focus_id = 7500 + items.len() as i32;
            items.push(MenuItemSpec { action: action.to_owned(), label, enabled, danger, focus_id });
        };
        let retry_in_queue = self.implemented("update-installed-game") && snapshot::downloads(&self.snapshot).iter()
            .any(|task| task.kind.as_deref() == Some("update") && task.game_id.as_deref() == Some(id) && task.active());
        let incomplete = self.snapshot.items("games").iter().any(|g| g.text("id") == Some(id) && g.flag("updateIncomplete") == Some(true));
        if retry_in_queue {
            push("update-downloads", self.lang.t("downloads.resume_update"), queueable, false);
        } else if self.implemented("update-installed-game") && (incomplete || self.update_ui_scope(id).is_some()) {
            let auth = AuthVm::from_json(&self.snapshot);
            let label=if self.game_delays_installs(){self.lang.text_cs("Add update to queue","Přidat aktualizaci do fronty")}
                else{self.lang.t(if incomplete {"downloads.resume_update"} else {"ui.update_game_60a47ea"})};
            push("apply-game-update", label, queueable && has_store && auth.stored == Some(true) && !auth.running
                && !self.pending.values().any(|m| m == "update-installed-game"), false);
        } else {
            push("check-update", self.lang.t(if checking { "ui.checking_ec963ff" } else { "ui.check_for_updates_f26f327" }), self.can_check_game_update(id), false);
        }
        if !self.implemented("update-installed-game") && self.implemented("game-update-preview") && self.update_ui_scope(id).is_some() {
            push("preview-update", self.lang.text(if self.implemented("update-installed-game"){"Review game update"}else{"View update details"}),
                self.can_preview_game_update(id), false);
        }
        push("browse", self.lang.t("ui.browse_game_files_3df9898"), game.is_some()
            && self.folder_available(GAME_FOLDER), false);
        if self.implemented(SAVE_FOLDER) {
            push("browse-saves", self.lang.text_cs("Browse save files", "Procházet uložené pozice"), game.is_some()
                && self.folder_available(SAVE_FOLDER), false);
        }
        push("content", self.lang.t("ui.manage_content_459a3de"), queueable && has_store && self.library_available()
            && self.implemented("game-content") && game.as_ref().is_some_and(|game| game.ready()), false);
        push("settings", self.lang.t("ui.game_settings_fece860"), self.implemented("update-game"), false);
        for (action,title) in [("desktop","Add to desktop"),("applications","Add to applications menu")]{
            push(action,self.lang.text(title),game.as_ref().is_some_and(|game|game.ready())&&self.companion_note.is_empty()&&self.implemented("create-game-shortcut")&&!self.pending.values().any(|method|method=="create-game-shortcut"),false);
        }
        push("steam",self.lang.text("Add to Steam"),game.as_ref().is_some_and(|game|game.ready())&&self.steam_available(),false);
        push("vc", self.lang.t("ui.install_update_vc_79a9f19"), self.can_install_vc(id), false);
        if self.implemented("create-diagnostic-report") {
            push("diagnostic-report", self.lang.text("Review diagnostics"), game.is_some() && self.diagnostic_report_available(), false);
        }
        push("remove", self.lang.t("ui.remove_game_7d93c8f"), self.implemented("remove-game") && !busy, true);
        items
    }

    pub(crate) fn detail_has_store_page(&self) -> bool {
        crate::core_entitlements::product_id(&self.detail.product_id)
    }

    pub(crate) fn detail_store_page_in_menu(&self) -> bool {
        self.detail_has_store_page() && (snapshot::game(&self.snapshot, &self.detail.id).is_some() || self.detail_install_access())
    }

    pub(crate) fn detail_has_manage_menu(&self) -> bool {
        snapshot::game(&self.snapshot, &self.detail.id).is_some() || self.detail_store_page_in_menu()
    }

    fn detail_menu_specs(&self) -> Vec<MenuItemSpec> {
        let mut items = if snapshot::game(&self.snapshot, &self.detail.id).is_some() { self.game_menu_items(&self.detail.id) } else { Vec::new() };
        if self.detail_store_page_in_menu() {
            let focus_id = 7500 + items.len() as i32;
            items.push(MenuItemSpec { action: "store-page".into(), label: self.lang.t("ui.store_page_9c667df"), enabled: true, danger: false, focus_id });
        }
        items
    }

    pub fn manage_menu_items(&self) -> Vec<crate::generated::MenuItem> {
        self.detail_menu_specs().iter().map(|item| item.row("detail",&self.detail.id)).collect()
    }

    fn open_library_menu(&mut self, ui: &App, id: &str, position: &str) {
        use slint::{ComponentHandle, Model};
        if !matches!(self.page.as_str(),"home"|"library") || self.detail.open { return; }
        let cursor = position.split_once(',').and_then(|(x, y)| {
            let (x, y) = (x.parse::<f32>().ok()?, y.parse::<f32>().ok()?);
            (x.is_finite() && y.is_finite()).then_some((x, y))
        });
        if self.menu.as_ref().is_some_and(|menu| menu.game_id == id) {
            self.menu = None;
            self.paint(ui);
            return;
        }
        if snapshot::game(&self.snapshot, id).is_none() { return; }
        let anchor = ui.get_library_rows().iter()
            .find_map(|row| row.cards.iter().find(|card| card.key == id))
            .and_then(|card| self.registry.rect(card.menu_id));
        let items = self.game_menu_items(id);
        let width=ui.get_rendered_width();
        let height=ui.get_rendered_height();
        let (x, y) = cursor.or_else(|| anchor.map(|rect| (rect.left, rect.bottom))).unwrap_or((width / 2.0, height / 3.0));
        self.library.selected = Some(id.to_owned());
        self.menu = Some(MenuState { game_id: id.to_owned(), social_owner: None,
            x: x.clamp(8.0, (width - 223.0).max(8.0)),
            y: y.clamp(8.0, (height - 18.0 - items.len() as f32 * 38.0).max(8.0)), items });
        self.paint(ui);
    }

    /// Gallery image URLs from the applied metadata (Microsoft Store
    /// screenshots only; the source also allows hero art as a fallback).
    pub fn detail_gallery(&self) -> Vec<String> {
        let Some(meta) = &self.detail.metadata else { return Vec::new() };
        let mut images: Vec<String> = meta.items("screenshots").iter().filter_map(Json::as_str).map(str::to_string).collect();
        if images.is_empty() {
            if let Some(hero) = meta.text("heroUrl") {
                images.push(hero.to_string());
            }
        }
        images
    }

    /// Opens a Store product's detail page by identity (real reply required for
    /// anything beyond the id itself).
    pub fn open_detail_for_check(&mut self, ui: &App, wire: &Wire, product_id: &str) {
        self.detail = DetailState {
            open: true,
            kind: "catalog".into(),
            product_id: product_id.to_string(),
            xbox_auto_read: true,
            back_to: "store".into(),
            ..DetailState::default()
        };
        self.detail_load_metadata(ui, wire);
        self.detail_load_activity(ui, wire, false);
        self.detail_load_achievements(ui, wire, false);
        self.paint(ui);
    }

    pub fn library_product(&self, product_id: &str) -> Option<&Json> {
        self.library.page.as_ref()?.items("products").iter().find(|product| product.text("productId") == Some(product_id))
    }

    fn open_catalog_detail(&mut self, ui: &App, wire: &Wire, product_id: &str) {
        let from_library = self.page == "library";
        if (from_library && self.library_product(product_id).is_none() && self.store_product(product_id).is_none())
            || (!from_library && self.store_product(product_id).is_none()) { return; }
        let base=(!from_library).then(||self.subscription_base(product_id)).flatten();
        let installed_id = snapshot::games(&self.snapshot).into_iter().find(|game|
            game.ready() && (game.matches_product(product_id)||base.is_some_and(|id|game.matches_product(id)))).map(|game| game.id);
        self.detail = DetailState {
            open: true,
            kind: "catalog".into(),
            id: installed_id.unwrap_or_default(),
            product_id: product_id.to_string(),
            xbox_auto_read: true,
            back_to: if from_library { "library" } else if self.page=="home"{"home"}else { "store" }.into(),
            ..DetailState::default()
        };
        if !from_library { self.store.selected = Some(product_id.to_string()); }
        self.refresh_detail_runtime(ui, wire);
        // Optional panels only request channels the Core actually serves.
        self.detail_load_metadata(ui, wire);
        self.detail_load_activity(ui, wire, false);
        self.detail_load_achievements(ui, wire, false);
        self.paint(ui);
    }

    pub fn open_saved_game_at_startup(&mut self, ui: &App, wire: &Wire, game_id: &str) {
        if !SettingsVm::from_json(&self.snapshot).first_run_completed {
            self.toast(ui, "error", &self.lang.text("Finish launcher setup before using a game shortcut."));
            return;
        }
        let count = self.snapshot.items("games").iter().filter(|row| row.text("id") == Some(game_id)).count();
        if count != 1 || !self.set_game_detail(game_id, false) {
            self.toast(ui, "error", &self.lang.text("The shortcut's game is not uniquely saved in this profile."));
            return;
        }
        // This startup intent is local navigation only. Do not load account
        // activity, fetch catalog metadata or issue a launch request.
        self.refresh_detail_runtime(ui, wire);
        self.paint(ui);
    }

    fn set_game_detail(&mut self, game_id: &str, load_metadata: bool) -> bool {
        let Some(game) = snapshot::game(&self.snapshot, game_id) else { return false };
        self.detail = DetailState {
            open: true,
            kind: "game".into(),
            id: game_id.to_string(),
            product_id: game.store_id.clone().unwrap_or_default(),
            xbox_auto_read: load_metadata,
            back_to: self.page.clone(),
            ..DetailState::default()
        };
        true
    }

    pub(crate) fn open_game_detail(&mut self, ui: &App, wire: &Wire, game_id: &str) {
        if self.detail.open && self.detail.kind=="game" && self.detail.id==game_id {
            self.refresh_detail_runtime(ui,wire);
            return;
        }
        if !self.set_game_detail(game_id, true) { return; }
        self.detail_load_metadata(ui, wire);
        self.detail_load_activity(ui, wire, false);
        self.detail_load_achievements(ui, wire, false);
        self.refresh_detail_runtime(ui, wire);
        self.paint(ui);
    }

    fn detail_load_metadata(&mut self, ui: &App, wire: &Wire) {
        if !self.detail.open || self.detail.product_id.is_empty() || !self.implemented("game-details") { return; }
        let target = if self.detail.kind == "catalog" {
            json!({ "productId": self.detail.product_id, "scope": "public-store" })
        } else { json!(self.detail.id) };
        self.detail.metadata_request = self.send(ui, wire, "game-details", vec![target], "detail-metadata").ok();
        self.detail.metadata_loading = self.detail.metadata_request.is_some();
    }

    fn detail_xbox_scope(snapshot: &Json) -> (Option<bool>, bool, Option<String>, Option<String>, String) {
        let auth = AuthVm::from_json(snapshot);
        (auth.stored, auth.running, auth.username, auth.player, SettingsVm::from_json(snapshot).market)
    }

    fn detail_load_achievements(&mut self, ui: &App, wire: &Wire, refresh: bool) {
        if !self.detail.open || !self.implemented("game-achievements") || self.detail.achievements_loading { return; }
        let target = if self.detail.kind == "catalog" { json!({ "productId": self.detail.product_id }) } else { json!(self.detail.id) };
        self.detail.achievements_request = self.send(ui, wire, "game-achievements", vec![target, json!(refresh)], "detail-achievements").ok();
        self.detail.achievements_loading = self.detail.achievements_request.is_some();
        if !self.detail.achievements_loading {
            self.detail.achievements = Some(Json::from_value(&json!({ "status": "error" })));
        }
    }

    fn detail_activity_key(&self,snapshot:&Json)->Option<ActivityKey> {
        let owner=Self::home_history_owner(snapshot)?;
        let market=SettingsVm::from_json(snapshot).market;
        let market=if crate::core_entitlements::market_code(&market) {market}else{crate::wire::host_catalog_market().unwrap_or(market)};
        if self.detail.kind=="catalog" {
            return Some(ActivityKey{owner,market,target:self.detail.product_id.clone(),installed:None});
        }
        let game=snapshot.items("games").iter().find(|row|row.text("id")==Some(self.detail.id.as_str()))?;
        let fields=["id","path","storeId","installedVersion","importIdentity","lastPlayed"]
            .map(|name|game.child(name).cloned());
        Some(ActivityKey{owner,market,target:self.detail.id.clone(),installed:Some(fields)})
    }

    fn detail_load_activity(&mut self, ui: &App, wire: &Wire, refresh: bool) {
        if !self.detail.open || !self.implemented("game-activity") || self.detail.activity_loading { return; }
        let target = if self.detail.kind == "catalog" { json!({ "productId": self.detail.product_id }) } else { json!(self.detail.id) };
        let key=self.detail_activity_key(&self.snapshot);
        if let Some(key)=key.as_ref() {
            if refresh {self.activity_cache.retain(|(old,_,_)|old!=key);}
            else if let Some((_,_,cached))=self.activity_cache.iter().find(|(old,at,_)|old==key && at.elapsed()<std::time::Duration::from_secs(120)) {
                self.detail.activity=Some(cached.clone());
                self.paint(ui);
                return;
            }
        }
        if self.detail.activity.is_none() {self.detail.activity=key.as_ref().and_then(|key|self.restore_activity(key));}
        self.detail.activity_key=key;
        self.detail.activity_request = self.send(ui, wire, "game-activity", vec![target, json!(refresh)], "detail-activity").ok();
        self.detail.activity_loading = self.detail.activity_request.is_some();
        if !self.detail.activity_loading && self.detail.activity.is_none() {
            self.detail.activity = Some(Json::from_value(&json!({ "status": "error" })));
        }
        self.paint(ui);
    }

    pub(crate) fn game_cloud_disable_supported(&self, selection:&str)->bool {
        let family=match selection {"default"|"nexus"=>"nexus","nexus-cachyos"=>"nexus-cachyos",_=>return false};
        self.snapshot.child("runtime").is_some_and(|runtime|runtime.items("variants").iter().any(|r|
            r.text("id")==Some(family) && r.flag("cloudSaveDisableSupported")==Some(true)))
    }

    fn game_runtime_key(&self, id: &str) -> Vec<Option<Json>> {
        let game = self.snapshot.items("games").iter().find(|v| v.text("id") == Some(id));
        let settings = self.snapshot.child("settings");
        let runtime = self.snapshot.child("runtime");
        let backend = self.snapshot.child("backend");
        let auth = self.snapshot.child("auth");
        ["id", "path", "storeId", "installState", "importIdentity", "installedVersion", "packageName", "executable", "runtime", "runtimePrefixes", "runtimePrefixIdentity", "runtimeBuild", "runtimeSeparatePrefix", "importedRuntimeContext", "launchTools", "locale", "licenseAccount", "cloudSavesDisabled"]
            .into_iter().map(|key| game.and_then(|v| v.child(key)).cloned())
            .chain(["runtimeRoot", "winePath", "market"].into_iter().map(|key| settings.and_then(|v| v.child(key)).cloned()))
            .chain(["stored", "username"].into_iter().map(|key| auth.and_then(|v| v.child(key)).cloned()))
            .chain(["variants", "winePath"].into_iter().map(|key| runtime.and_then(|v| v.child(key)).cloned()))
            .chain(["binaryPath", "commit", "available"].into_iter().map(|key| backend.and_then(|v| v.child(key)).cloned()))
            .collect()
    }

    fn refresh_detail_runtime(&mut self, ui: &App, wire: &Wire) {
        if !self.detail.open || self.detail.id.is_empty() || !self.companion_note.is_empty() { return; }
        let key = self.game_runtime_key(&self.detail.id);
        if key == self.detail.runtime_key { return; }
        self.detail.runtime_key = key;
        self.detail.runtime_ready = None;
        self.detail.runtime_problem = None;
        self.detail.launch_options = None;
        let id = self.detail.id.clone();
        self.detail.runtime_ready_request = if self.implemented("game-runtime-readiness") {
            self.send(ui, wire, "game-runtime-readiness", vec![json!(id)], "detail-runtime").ok()
        } else { None };
        self.refresh_detail_launch_options(ui, wire);
    }

    fn refresh_detail_launch_options(&mut self, ui: &App, wire: &Wire) {
        self.detail.launch_options = None;
        self.detail.launch_options_request = if self.implemented("game-launch-options") {
            let id = self.detail.id.clone();
            self.send(ui, wire, "game-launch-options", vec![json!(id)], "detail-options").ok()
        } else { None };
        self.paint(ui);
    }

    pub fn detail_runtime_current(&self) -> bool {
        self.detail.open && !self.detail.id.is_empty() && self.companion_note.is_empty()
            && self.detail.runtime_key == self.game_runtime_key(&self.detail.id)
    }

    pub fn detail_runtime_checking(&self) -> bool {
        !self.detail_runtime_current() || self.detail.runtime_ready_request.is_some()
    }

    pub(crate) fn can_open_full_profile(&self, peer: &str) -> bool {
        (peer == "me" || crate::core_social::xuid(peer)) && self.has_snapshot && self.companion_note.is_empty()
            && self.dialog.is_none() && self.picker.is_none() && self.implemented("xbox-social-people")
            && Self::home_history_owner(&self.snapshot).is_some()
    }

    fn open_own_profile(&mut self, ui: &App, wire: &Wire, ready: bool) {
        if self.dialog.is_some() || self.picker.is_some() {return;}
        if !ready || !self.open_full_profile(ui, wire, "me") { self.navigate_live(ui,wire,"settings"); }
    }

    fn open_full_profile(&mut self, ui: &App, wire: &Wire, peer: &str) -> bool {
        if !self.can_open_full_profile(peer) { return false; }
        self.social_open = true;
        self.expanded_profile = true;
        self.notifications_open = false;
        self.search_open = false;
        let auth=AuthVm::from_json(&self.snapshot);
        let identity=auth.player.or_else(||if auth.stored==Some(true){auth.username}else{None});
        if self.social.identity!=identity { self.social=SocialState {identity,..SocialState::default()}; }
        self.social.choosing_chat = false;
        self.social.select_profile(peer);
        self.social.conversation = None;
        self.social.problem = None;
        self.social_refresh(ui,wire);
        true
    }

    fn home_history_owner(snapshot: &Json) -> Option<String> {
        let auth = AuthVm::from_json(snapshot);
        if auth.running { return None; }
        let player = auth.player.as_ref().or_else(||auth.username.as_ref().filter(|_|auth.stored==Some(true)))?;
        Some(json!([player,auth.username]).to_string())
    }

    fn refresh_home_history(&mut self, ui: &App, wire: &Wire) {
        if self.page != "home" || !self.companion_note.is_empty() || !self.implemented("xbox-social-people") || self.home_history_request.is_some() { return; }
        let Some(owner) = Self::home_history_owner(&self.snapshot) else { return; };
        let now = std::time::Instant::now();
        if self.home_history_next.is_some_and(|next|now<next) { return; }
        self.home_history_next = Some(now + std::time::Duration::from_secs(120));
        if let Ok(id) = self.send(ui,wire,"xbox-social-people",vec![json!("games"),json!("me")],"home-history") {
            self.home_history_request = Some((id,owner));
        }
    }

    pub(crate) fn home_recent(&self) -> Vec<snapshot::GameVm> {
        let history = self.home_history.as_ref().filter(|(owner,_)|Self::home_history_owner(&self.snapshot).as_ref()==Some(owner)).map(|(_,history)|history);
        let market = SettingsVm::from_json(&self.snapshot).market;
        snapshot::home_recent(&self.snapshot, history, |title_id| self.recent_art.iter()
            .find(|art| art.title_id == title_id && art.market == market)
            .and_then(|art| art.product_id.as_deref()))
    }

    pub(crate) fn library_art_visible(&self, row: usize) -> bool {
        (self.library_art_rows.0..=self.library_art_rows.1).contains(&row)
    }

    pub(crate) fn advance_installed_art_retry(&mut self, ui: &App, wire: &Wire) {
        if self.home_art_retry_at.is_some_and(|at| std::time::Instant::now() >= at) {
            self.refresh_home_art(ui, wire);
        }
    }

    fn refresh_home_art(&mut self, ui: &App, wire: &Wire) {
        self.refresh_recent_art(ui, wire);
        if self.home_art_retry_at.is_some_and(|at| std::time::Instant::now() < at) { return; }
        self.home_art_retry_at = None;
        let batch = self.implemented(crate::core_catalog::ARTWORK);
        if (!batch && !self.implemented("game-details")) || !self.companion_note.is_empty() { return; }
        let market = SettingsVm::from_json(&self.snapshot).market;
        self.home_art.retain(|art| art.market == market);
        if self.home_art.iter().any(|art| art.request.is_some()) { return; }
        let mut products: Vec<String> = match self.page.as_str() {
            "downloads" => snapshot::ordered_downloads(&self.snapshot).into_iter().take(12).filter(|task|task.cover_url.is_none()).map(|task|task.product_id).collect(),
            "home" => self.home_recent().into_iter().filter(|g| g.hero_url.is_none() && !snapshot::xbox_recent_key(&g.id)).filter_map(|g| g.store_id).collect(),
            _ => Vec::new(),
        };
        let mut installed = snapshot::games(&self.snapshot);
        installed.sort_by(|a,b| b.last_played.cmp(&a.last_played));
        products.extend(installed.iter().take(5).filter(|g|g.art(false).is_none()).filter_map(|g|g.store_id.clone()));
        if self.page == "library" && self.library.play_state != "installable" {
            installed.sort_by_cached_key(|g|g.title.to_lowercase());
            let search = self.library.query.trim().to_lowercase();
            let access = self.library.page.as_ref().filter(|_| self.library_page_current()).and_then(|page| page.child("accessByProductId"));
            let cols = ui.get_library_columns().clamp(1,8) as usize;
            let ranked = self.library.kind == "gamepass" && self.library.sort.as_deref() == Some("recent-gamepass") && self.library.page.is_some();
            products.extend(installed.into_iter().filter(|g| {
                let eligible = self.library.kind == "all" || g.store_id.as_deref().and_then(|id| access?.text(id)) == Some(self.library.kind.as_str());
                eligible && g.title.to_lowercase().contains(&search)
            }).enumerate().filter(|(i,g)| (ranked || self.library_art_visible(i/cols))
                && g.art(false).is_none() && self.library_catalog_poster(g).is_none())
                .filter_map(|(_,g)| g.store_id).take(24));
        }
        let mut seen = std::collections::HashSet::new();
        let selected: Vec<_> = products.into_iter().filter(|id| crate::core_entitlements::product_id(id)
            && self.home_art.iter().find(|art| art.product_id == *id).is_none_or(|art| art.retry)
            && seen.insert(id.clone())).take(if batch { crate::core_catalog::ARTWORK_BATCH } else { 1 }).collect();
        let Some(first) = selected.first() else { return; };
        let (method, args) = if batch { (crate::core_catalog::ARTWORK, vec![json!(selected)]) }
            else { ("game-details", vec![json!({"productId":first,"scope":"public-store"})]) };
        if let Ok(request) = self.send(ui, wire, method, args, "home-art") {
            for product_id in selected {
                if let Some(art) = self.home_art.iter_mut().find(|art| art.product_id == product_id) {
                    art.request = Some(request.clone());
                    art.retry = false;
                    art.retried = true;
                } else {
                    // Do not recycle entries from the current view indefinitely.
                    if self.home_art.len() >= 64 { self.home_art.remove(0); }
                    self.home_art.push(HomeArtwork { product_id, market: market.clone(), request: Some(request.clone()), details: None, retry: false, retried: false });
                }
            }
        }
    }

    fn refresh_recent_art(&mut self, ui: &App, wire: &Wire) {
        if self.page != "home" || !self.implemented("catalog-search") || !self.companion_note.is_empty() { return; }
        let market = SettingsVm::from_json(&self.snapshot).market;
        self.recent_art.retain(|art|art.market==market);
        // Leave part of Core's shared catalog capacity for Store and Library.
        let mut slots = 2usize.saturating_sub(self.recent_art.iter().filter(|art|art.request.is_some()).count());
        if slots == 0 { return; }
        let now = std::time::Instant::now();
        for title_id in self.home_recent().iter().filter_map(recent_title_id) {
            let index = self.recent_art.iter().position(|art| art.title_id == title_id);
            if index.is_some_and(|index| {
                let art = &self.recent_art[index];
                art.request.is_some() || (art.attempts > 0 && !art.retry_at.is_some_and(|at| now >= at))
            }) { continue; }
            let Ok(request) = self.send(ui, wire, "catalog-search", vec![json!({"xboxTitleId":title_id.to_string()})], "recent-art") else { break; };
            if let Some(index) = index {
                let art = &mut self.recent_art[index];
                art.attempts += 1;
                art.retry_at = None;
                art.request = Some(request);
            } else {
                if self.recent_art.len() >= 24 {
                    if let Some(old) = self.recent_art.iter().position(|art|art.request.is_none()) { self.recent_art.remove(old); }
                }
                self.recent_art.push(RecentArtwork { title_id, market: market.clone(), request: Some(request), attempts: 1, retry_at: None, hero: None, product_id: None });
            }
            slots -= 1;
            if slots == 0 { break; }
        }
    }

    pub(crate) fn recent_hero(&self, game: &snapshot::GameVm, compact: bool) -> Option<String> {
        if let Some(hero) = game.hero_url.as_deref().or_else(||self.home_art(game,true)) { return Some(hero.to_owned()); }
        let title_id = recent_title_id(game);
        let market = SettingsVm::from_json(&self.snapshot).market;
        let hero = self.recent_art.iter().find_map(|art| {
            let matches = title_id.map_or_else(|| art.product_id.as_deref().is_some_and(|id| game.matches_product(id)), |id| art.title_id == id);
            (art.market == market && matches).then_some(art.hero.as_deref()).flatten()
        })?;
        // Proportional CDN scaling avoids fetching a full-size background for a side tile.
        Some(if hero.starts_with("https://store-images.s-microsoft.com/image/") && !hero.contains(['?', '#']) {
            let width = if compact { 960 } else { 1280 };
            format!("{hero}?w={width}")
        } else { hero.to_owned() })
    }

    pub(crate) fn recent_image(&mut self, game: &snapshot::GameVm, compact: bool) -> (Option<slint::Image>, bool) {
        let hero = self.recent_hero(game, compact);
        let image = hero.as_deref().and_then(|url|self.images.request_recent(url)).filter(|image|{
            let size = image.size();
            size.height > 0 && size.width.saturating_mul(2) >= size.height.saturating_mul(3)
        });
        if image.is_some() { return (image, false); }
        let cover = game.art(false).or_else(||self.home_art(game,false)).map(str::to_owned);
        (cover.as_deref().and_then(|url|self.images.request_recent(&format!("nexus-thumb:{url}"))), true)
    }

    pub(crate) fn cached_product_art(&self, product_id: &str, hero: bool) -> Option<&str> {
        let details = self.home_art.iter().find(|art| art.product_id == product_id && art.market == SettingsVm::from_json(&self.snapshot).market)?.details.as_ref()?;
        if hero { details.text("heroUrl") } else { details.text("squareUrl").or_else(|| details.text("posterUrl")).or_else(|| details.text("coverUrl")) }
    }

    pub fn home_art(&self, game: &snapshot::GameVm, hero: bool) -> Option<&str> {
        self.cached_product_art(game.store_id.as_deref()?, hero)
    }

    fn library_catalog_poster(&self, game: &snapshot::GameVm) -> Option<&str> {
        let id = game.store_id.as_deref()?;
        if !self.library_page_current() { return None; }
        let products = self.library.page.as_ref()?.child("products")?;
        let Json::List(products) = products else { return None; };
        products.iter().find(|p| p.text("productId") == Some(id))?.text("posterUrl")
            .filter(|url| crate::images::is_store_art(url))
    }

    pub(crate) fn installed_cover<'a>(&'a self, game: &'a snapshot::GameVm, portrait: bool) -> Option<&'a str> {
        if let Some(saved) = game.art(false) { return Some(saved); }
        if portrait {
            if let Some(url) = self.library_catalog_poster(game) { return Some(url); }
            let store = game.store_id.as_deref()?;
            let details = self.home_art.iter().find(|art|art.product_id == store && art.market == SettingsVm::from_json(&self.snapshot).market)?.details.as_ref()?;
            return ["posterUrl", "coverUrl", "squareUrl"].into_iter().filter_map(|k| details.text(k)).find(|url| crate::images::is_store_art(url));
        }
        self.home_art(game,false).filter(|url| crate::images::is_store_art(url)).or_else(|| self.library_catalog_poster(game))
    }

    fn refresh_home_runtime(&mut self, ui: &App, wire: &Wire) {
        if self.page != "home" || !self.implemented("game-runtime-readiness") || !self.companion_note.is_empty() { return; }
        let Some(game) = self.home_recent().into_iter().next().filter(|game| game.ready()) else {
            self.home_runtime = None;
            return;
        };
        let key = self.game_runtime_key(&game.id);
        if self.home_runtime.as_ref().is_some_and(|home| home.key == key) { return; }
        let readiness_request = self.send(ui, wire, "game-runtime-readiness", vec![json!(game.id)], "home-runtime").ok();
        let options_request = if readiness_request.is_some() && self.implemented("game-launch-options") {
            self.send(ui, wire, "game-launch-options", vec![json!(game.id)], "home-options").ok()
        } else { None };
        self.home_runtime = Some(HomeRuntime { key, readiness_request, options_request, ready: None, vc_blocks_play: false, cloud_components_verified:false });
        self.paint(ui);
    }

    fn current_home_runtime(&self, id: &str) -> Option<&HomeRuntime> {
        self.home_runtime.as_ref().filter(|home| self.companion_note.is_empty() && home.key == self.game_runtime_key(id))
    }

    pub fn home_ready(&self, id: &str) -> bool {
        self.current_home_runtime(id).is_some_and(|home| home.ready==Some(true)) && self.launch_backend_ready()
    }

    pub fn home_runtime_checking(&self, id: &str) -> bool {
        self.current_home_runtime(id).is_some_and(|home| home.readiness_request.is_some() || home.options_request.is_some())
    }

    pub(crate) fn cloud_offline_for(&self, id:&str)->bool {
        self.snapshot.child("connectivity").and_then(|state|state.text("state"))==Some("offline")
            || self.snapshot.child("gameOperation").is_some_and(|op|op.text("gameId")==Some(id)
                && matches!(op.text("status"),Some("preparing"|"running"|"stopping"|"finalizing"))
                && op.flag("offline")==Some(true))
    }

    pub(crate) fn home_cloud_components(&self,id:&str)->bool {
        self.current_home_runtime(id).is_some_and(|runtime|runtime.cloud_components_verified) && !self.cloud_offline_for(id)
    }

    pub fn home_vc_blocks_play(&self, id: &str) -> bool {
        self.current_home_runtime(id).is_some_and(|home| home.vc_blocks_play)
    }

    fn launch_backend_ready(&self) -> bool {
        self.companion_note.is_empty() && self.implemented("launch-game")
            && (self.snapshot.flag("portablePlay") == Some(true) || self.snapshot.child("backend").is_some_and(|status| {
                let backend = BackendVm(status);
                backend.available() && backend.caps().run()
            }))
    }

    pub fn detail_vc_hint(&self) -> Option<&Json> {
        self.detail.launch_options.as_ref().filter(|hint| self.detail_runtime_current() && hint.text("vcStatus").is_some())
    }

    fn can_install_vc(&self, id: &str) -> bool {
        let active_detail = self.detail.open && self.detail.id == id;
        (!active_detail || (self.detail.launch_options_request.is_none() && self.detail_vc_hint()
            .is_none_or(|hint| hint.flag("vcInstall") == Some(true))))
            && self.companion_note.is_empty() && self.implemented("install-game-vc-runtime")
            && snapshot::game(&self.snapshot, id).is_some_and(|game| game.ready() && game.store_id.is_some())
            && !self.pending.values().any(|method| matches!(method.as_str(), "launch-game" | "install-game-vc-runtime"))
            && !self.snapshot.child("gameOperation").is_some_and(|op| matches!(op.text("status"), Some("preparing" | "running" | "stopping" | "finalizing")))
    }

    pub fn vc_phase(&self, id: &str) -> Option<String> {
        let op = self.snapshot.child("gameOperation")?;
        (op.text("kind") == Some("vc-runtime") && op.text("gameId") == Some(id))
            .then(|| op.text("phase").map(|phase| self.lang.text(phase))).flatten()
    }

    fn can_launch_game(&self, id: &str, runtime_ready: bool) -> bool {
        runtime_ready && self.launch_backend_ready() && snapshot::game(&self.snapshot, id).is_some_and(|game| game.ready())
            && !self.snapshot.items("downloads").iter().any(|task|task.text("gameId")==Some(id)
                && matches!(task.text("status"),Some("queued"|"running"|"paused"))
                && (task.text("kind")==Some("update") || (task.text("kind")==Some("content") && task.flag("waiting")==Some(true))))
            && !self.pending.values().any(|method| matches!(method.as_str(), "launch-game" | "install-game-vc-runtime"))
            && !self.snapshot.child("gameOperation").is_some_and(|op| matches!(op.text("status"), Some("preparing" | "running" | "stopping" | "finalizing")))
    }

    pub fn game_busy(&self, id: &str) -> bool {
        self.snapshot.child("gameOperation").is_some_and(|op| op.text("gameId") == Some(id) && op.text("kind") != Some("vc-runtime")
            && matches!(op.text("status"), Some("preparing" | "running" | "stopping" | "finalizing")))
    }

    pub fn can_stop_game(&self, id: &str) -> bool {
        self.implemented("cancel-game") && !self.pending.values().any(|method| method == "cancel-game")
            && self.snapshot.child("gameOperation").is_some_and(|op| op.text("gameId") == Some(id)
                && op.text("kind") != Some("vc-runtime") && matches!(op.text("status"), Some("preparing" | "running")))
    }

    pub(crate) fn can_attempt_home(&self, id:&str)->bool {
        self.home_ready(id) || (self.snapshot.flag("portablePlay")==Some(true) && self.launch_backend_ready()
            && self.current_home_runtime(id).and_then(|home|home.ready)!=Some(false)
            && snapshot::game(&self.snapshot,id).is_some_and(|game|game.ready()))
    }
    pub fn can_launch_home(&self, id: &str) -> bool {
        !self.home_vc_blocks_play(id) && self.can_launch_game(id,self.can_attempt_home(id)
            && (self.snapshot.flag("portablePlay")==Some(true) || !self.home_runtime_checking(id)))
    }
    pub fn can_launch_detail(&self) -> bool {
        // Portable Core revalidates prerequisites as part of every Play. The
        // explanatory reads update the UI but are not a second launch gate.
        let portable=self.snapshot.flag("portablePlay")==Some(true);
        let runtime=self.detail_runtime_current().then_some(self.detail.runtime_ready).flatten();
        (portable || self.detail.launch_options_request.is_none())
            && self.detail_vc_hint().and_then(|hint| hint.flag("vcBlocksPlay")) != Some(true)
            && self.can_launch_game(&self.detail.id, if portable {runtime!=Some(false)} else {runtime==Some(true)})
    }

    pub fn detail_install_access(&self) -> bool {
        self.detail.kind == "catalog" && self.detail.id.is_empty() && self.library_available()
            && if self.detail.back_to == "library" { self.library_product(&self.detail.product_id).is_some() }
            else { matches!(self.product_access(&self.detail.product_id).as_deref(), Some("owned" | "gamepass")) || self.detail_bundle_install() || self.detail_subscription_base().is_some() }
    }

    pub fn detail_install_queued(&self) -> bool {
        let product = if self.detail.back_to == "library" { self.library_product(&self.detail.product_id).cloned() }
            else { self.store_product(&self.detail.product_id) };
        let base = self.detail_subscription_base().or_else(||product.as_ref().and_then(|product| product.text("installProductId")));
        snapshot::product_install_queued(&self.snapshot, &self.detail.product_id, base)
    }

    pub fn install_controls_available(&self) -> bool {
        self.implemented("install-plan") && self.implemented("start-install") && self.package_request.is_none()
            && !self.pending.values().any(|method| method == "start-install")
    }

    pub fn install_preview_pending(&self, product_id: &str) -> bool {
        self.package_request.as_ref().is_some_and(|(_, target, _, _, _)| target.eq_ignore_ascii_case(product_id))
    }

    /// An entitled Library row with unknown compatibility may open a preview,
    /// but only a resolved package in that preview can start a transfer.
    pub fn library_can_preview_package(&self, product: &Json) -> bool {
        self.library_page_current() && self.install_controls_available()
            && matches!(product.text("access"), Some("owned" | "gamepass" | "bundle"))
            && matches!(product.text("installability"), Some("supported" | "unknown"))
            && product.text("productId").is_some_and(|id|
                !snapshot::product_install_queued(&self.snapshot, id, product.text("installProductId")))
    }

    pub fn detail_checks_package(&self) -> bool {
        self.detail.back_to == "library" && self.library_product(&self.detail.product_id)
            .is_some_and(|product| product.text("installability") == Some("unknown"))
    }

    pub fn can_install_detail(&self) -> bool {
        if !self.detail_install_access() || self.detail_install_queued() || !self.install_controls_available()
            || self.detail_subscription_base().is_some_and(|base|snapshot::games(&self.snapshot).iter().any(|game|game.matches_product(base))) { return false; }
        if self.detail.back_to == "library" {
            return self.library_product(&self.detail.product_id).is_some_and(|product| self.library_can_preview_package(product));
        }
        self.store_product(&self.detail.product_id).as_ref().is_some_and(|product|matches!(product.text("installability"),Some("supported"|"unknown")))
    }

    pub fn set_steam_launch_context(&mut self,context:Option<crate::steam_context::Steam>){self.steam_launch_context=context;}
    fn launch_arguments(&self,id:&str,context:Option<&crate::steam_context::Steam>)->Vec<Value>{
        let mut args=vec![json!(id)];if let Some(context)=context.or(self.steam_launch_context.as_ref()){args.push(context.value());}args
    }
    pub fn launch_from_shortcut(&mut self,ui:&App,wire:&Wire,id:&str,context:Option<&crate::steam_context::Steam>)->Result<String,String>{
        if !self.implemented("launch-game")||!snapshot::game(&self.snapshot,id).is_some_and(|game|game.ready()){return Err(self.lang.text("The saved game is not ready to launch."));}
        let request=self.send(ui,wire,"launch-game",self.launch_arguments(id,context),"shortcut-launch")?;
        self.shortcut_launch_results.insert(request.clone(),None);Ok(request)
    }
    pub fn take_shortcut_launch_result(&mut self,id:&str)->Option<bool>{let result=self.shortcut_launch_results.get(id).copied().flatten()?;self.shortcut_launch_results.remove(id);Some(result)}
    pub fn forget_shortcut_launch(&mut self,id:&str){self.shortcut_launch_results.remove(id);}
    pub fn cancel_from_steam(&mut self,ui:&App,wire:&Wire,request_id:&str){
        if !self.pending.values().any(|method|method=="cancel-game"){let _=self.send(ui,wire,"cancel-game",vec![json!(request_id)],"steam-stop");}
    }
    pub fn shortcut_error(&mut self,ui:&App,message:&str){self.toast(ui,"error",&self.lang.text(message));}
    fn dispatch_game_action(&mut self, ui: &App, wire: &Wire, id: &str, can_launch: bool) {
        if self.can_stop_game(id) {
            let args=self.snapshot.child("gameOperation").and_then(|op|op.text("requestId")).map(|id|vec![json!(id)]).unwrap_or_default();
            if let Err(reason)=self.send(ui, wire, "cancel-game", args, "cancel-game") {self.toast(ui,"error",&self.lang.text(&reason));}
        } else if can_launch {
            if self.detail.id==id {self.detail.error=None;}
            if let Err(reason)=self.send(ui, wire, "launch-game", self.launch_arguments(id,None), &format!("launch:{id}")) {
                if self.detail.id==id {self.detail.error=Some(reason.clone());}
                self.toast(ui,"error",&self.lang.text(&reason));
            }
        }
        self.paint(ui);
    }

    fn detail_play(&mut self, ui: &App, wire: &Wire) {
        let game_id = self.detail.id.clone();
        if !game_id.is_empty() {
            self.dispatch_game_action(ui, wire, &game_id, self.can_launch_detail());
        } else if self.can_install_detail() {
            let product = self.detail_install_product().to_owned();
            self.request_package_preview(ui, wire, &product);
        }
    }

    fn detail_store_page(&mut self, ui: &App, wire: &Wire) {
        let product = self.detail.product_id.clone();
        self.open_public_store_page(ui, wire, &product);
    }

    /// Looks a product up in whatever feed the Store page currently shows.
    pub fn store_product(&self, product_id: &str) -> Option<Json> {
        let feeds = [self.store.search.as_ref(), self.store.featured.as_ref(), self.store.browse.as_ref(),self.gamepass.shelf.as_ref(),self.global_suggestions.as_ref()];
        for feed in feeds.into_iter().flatten() {
            if let Some(product) = feed.items("products").iter().find(|product| product.text("productId") == Some(product_id)) {
                return Some(product.clone());
            }
        }
        None
    }

    /// Applies the three catalog replies. Cursors and `hasMore` always come from
    /// the actual reply; a repeated cursor ends the feed instead of looping.
    fn seed_featured(&mut self,page:Json) {
        let cursor=page.text("cursor").map(str::to_owned);
        let has_more=page.bool_or("hasMore",false)&&cursor.is_some();
        self.store.featured=Some(page);
        self.store.featured_error=None;
        if self.store.browse.as_ref().is_none_or(|p|p.items("products").is_empty()) && !self.store.browse_loading {
            self.store.browse=Some(Json::from_value(&json!({"products":[],"cursor":cursor,"hasMore":has_more,"stalled":false})));
        }
    }
    fn start_store_continuation(&mut self,ui:&App,wire:&Wire) {
        if self.page=="store" && !self.recent_collection_open && self.implemented("catalog-browse") && self.store.browse_error.is_none()
            && self.store.browse.as_ref().is_some_and(|p|p.items("products").is_empty()&&p.text("cursor").is_some()) {
            self.store_load_browse(ui,wire);
        }
    }

    fn apply_catalog_page(&mut self, ui: &App, page: Json, requested_cursor: Option<String>) {
        let next_cursor = page.text("cursor").map(str::to_string);
        let repeated = match (&next_cursor, &requested_cursor) {
            (Some(next), _) => requested_cursor.as_deref() == Some(next.as_str()),
            (None, _) => false,
        };
        let mut stored = page.clone();
        if repeated {
            // The cursor we just used came back: this feed cannot advance.
            stored.set("cursor", None);
            stored.set("hasMore", Some(Json::Bool(false)));
            stored.set("stalled", Some(Json::Bool(true)));
        } else if next_cursor.is_none() {
            stored.set("hasMore", Some(Json::Bool(false)));
        }
        // Append + dedup by product id (store-pagination.ts appendStoreProducts).
        let mut products: Vec<Json> = self.store.browse.as_ref().map(|page| page.items("products").to_vec()).unwrap_or_default();
        let seen: Vec<String> = products.iter().filter_map(|product| product.text("productId").map(str::to_string)).collect();
        for product in stored.items("products") {
            let id = product.text("productId").unwrap_or_default().to_string();
            if !seen.contains(&id) {
                products.push(product.clone());
            }
        }
        stored.set("products", Some(Json::List(products.clone())));
        self.store.browse_loading = false;
        self.store.browse_error = None;
        self.store.browse = Some(stored);
    }

    fn store_action(&mut self, ui: &App, wire: &Wire, product_id: &str) {
        let Some(product) = self.store_product(product_id) else { return };
        let base=self.subscription_base(product_id);
        if product.text("installability") == Some("supported")
            && (matches!(self.product_access(product_id).as_deref(), Some("owned" | "gamepass")) || self.bundle_install_available(product_id) || base.is_some()) {
            let target=base.unwrap_or(product_id).to_owned();
            if snapshot::product_install_queued(&self.snapshot,product_id,base)
                || snapshot::games(&self.snapshot).iter().any(|game|game.matches_product(&target)) {return;}
            self.request_package_preview(ui, wire, &target);
        } else { self.open_public_store_page(ui, wire, product_id); }
    }

    fn open_public_store_page(&mut self, ui: &App, wire: &Wire, product_id: &str) {
        if !crate::core_entitlements::product_id(product_id) {
            return;
        }
        let target = format!("https://www.xbox.com/games/store/p/{product_id}");
        self.open_external(ui,wire,&target,"The Store page could not be opened.");
    }

    fn open_external(&mut self,ui:&App,wire:&Wire,target:&str,fallback:&str) {
        if let Err(error)=crate::platform::handle(ui,wire,"open-external",&json!({"target":target})) {
            let message=error.get("message").and_then(Value::as_str).unwrap_or(fallback);
            self.toast(ui, "error", &self.lang.text(message));
        }
    }

    // -------------------------------------------------------------- content

    fn content_open(&mut self, ui: &App, wire: &Wire, game_id: &str) {
        if !self.implemented("game-content") || !self.library_available()
            || !snapshot::game(&self.snapshot, game_id).is_some_and(|game| game.ready() && game.store_id.is_some()) { return; }
        self.content = ContentState { open: true, game_id: game_id.to_string(), ..ContentState::default() };
        self.content_load(ui, wire, game_id);
    }

    fn same_content_target(before:&Json,after:&Json,id:&str)->bool {
        let target=|snapshot:&Json|snapshot.items("games").iter().find(|g|g.text("id")==Some(id)
            && g.text("installState")==Some("ready")&&g.text("storeId").is_some()).map(|g| {
                ["path","storeId","origin","importIdentity","installedVersion"].map(|field|g.text(field).map(str::to_owned))
            });
        target(before).zip(target(after)).is_some_and(|(a,b)|a==b)
    }

    pub(crate) fn advance_content(&mut self,ui:&App,wire:&Wire) {
        if !self.content.open || !self.content.waiting_for_transfer
            || self.library_profile_active() {return;}
        if !self.library_available() || !self.implemented("game-content") {
            self.content=ContentState::default();
            self.paint(ui);
            return;
        }
        self.content.waiting_for_transfer=false;
        let id=self.content.game_id.clone();
        self.content_load(ui,wire,&id);
    }

    fn content_load(&mut self, ui: &App, wire: &Wire, game_id: &str) {
        if !self.content.open || self.content.loading || self.content.waiting_for_transfer || self.content.game_id != game_id { return; }
        self.content.error = None;
        self.content.plan = None;
        match self.send(ui, wire, "game-content", vec![json!(game_id)], "game-content") {
            Ok(id) => { self.content.request = Some(id); self.content.loading = true; }
            Err(reason) => self.content.error = Some(reason),
        }
        self.paint(ui);
    }

    pub fn content_item_installable(&self, item: &Json) -> bool {
        self.implemented("install-game-content") && !self.content.loading
            && self.content.plan.as_ref().is_some_and(|plan| plan.flag("runtimeSupported") == Some(true))
            && item.flag("installable") == Some(true) && item.text("status") == Some("available")
            && item.text("productId").is_some_and(|product|!snapshot::downloads(&self.snapshot).iter().any(|task|task.active()&&task.product_id==product))
            && matches!(item.text("access"), Some("owned" | "gamepass"))
    }

    fn can_install_content(&self, game: &str, product_id: &str) -> bool {
        self.content.open && self.content.game_id == game && self.library_available() && self.companion_note.is_empty()
            && self.content.retry.as_ref().is_none_or(|(row, selected)| selected == product_id
                && self.queue_content_target(row).is_some_and(|(parent, product)| parent == game && product == product_id))
            && !self.pending.values().any(|method| matches!(method.as_str(), "start-install" | "install-game-content"))
            && !self.snapshot.child("gameOperation").is_some_and(|op|op.text("status")==Some("preparing")
                || op.text("kind")!=Some("launch")&&matches!(op.text("status"),Some("running"|"stopping"|"finalizing")))
            && snapshot::game(&self.snapshot, game).is_some_and(|entry| entry.ready() && entry.store_id.is_some())
            && self.content.plan.as_ref().is_some_and(|plan| plan.text("gameId") == Some(game)
                && plan.items("items").iter().any(|item| item.text("productId") == Some(product_id) && self.content_item_installable(item)))
    }

    fn content_install(&mut self, ui: &App, _wire: &Wire, product_id: &str) {
        let game = self.content.game_id.clone();
        if !self.can_install_content(&game, product_id) { return; }
        self.dialog = Some(DialogState {
            kind: "content-install".into(),
            target: format!("{game}|{product_id}"),
            title: self.lang.t("ui.install_569ca49"),
            detail: self.lang.text("Install this add-on? You can follow progress in the install queue."),
            cancel: self.lang.t("ui.cancel_19766ed"),
            confirm: Some(if self.game_delays_installs(){self.lang.text_cs("Add to queue","Přidat do fronty")}else{self.lang.t("ui.install_569ca49")}),
            danger: None,
            busy: false,
        });
        self.paint(ui);
    }

    // --------------------------------------------------------------- social

    pub(crate) fn social_pending_text(&self)->Option<(&str,&str)> {
        let (id,peer,text)=self.social.send_request.as_ref()?;
        (self.social.selected.as_ref()==Some(peer)&&self.pending.contains_key(id)).then_some((id,text))
    }
    pub(crate) fn social_sending(&self)->bool{self.social.send_request.as_ref().is_some_and(|(id,_,_)|self.pending.contains_key(id))}
    pub(crate) fn social_loading(&self)->bool{self.pending.iter().any(|(id,method)|method.starts_with("xbox-social-")&&method!="xbox-social-send"&&self.pending_labels.get(id).is_none_or(|label|label!=chat_window_controller::READ))}
    fn social_load_conversation(&mut self,ui:&App,wire:&Wire,peer:&str){
        self.social.poll_after=Some(std::time::Instant::now()+std::time::Duration::from_secs(5));
        self.social.conversation_request=self.send(ui,wire,"xbox-social-conversation",vec![json!(peer)],"social-conversation").ok().map(|id|(id,peer.to_owned()));
    }
    fn social_load_profile(&mut self,ui:&App,wire:&Wire,peer:&str){
        if self.social.tab!="profile" {
            if self.implemented("xbox-social-profile") { self.social.profile_request=self.send(ui,wire,"xbox-social-profile",vec![json!(peer)],"social-profile").ok().map(|id|(id,peer.to_owned())); }
            return;
        }
        let Some(owner)=Self::home_history_owner(&self.snapshot) else { return; };
        if self.social.identity.is_none() || peer.is_empty() { return; }
        if self.social.profile_owner.as_ref()!=Some(&owner) {
            self.social.select_profile(peer);
            self.social.profile_owner=Some(owner);
        }
        if !self.implemented("xbox-social-people") {
            self.social.profile_failed=true;
            self.social.profile_games_failed=true;
            return;
        }
        if self.social.profile.is_none() && self.social.profile_details_request.is_none() && !self.social.profile_failed {
            self.social.profile_details_request=self.send(ui,wire,"xbox-social-people",vec![json!("profile"),json!(peer)],"social-profile-details").ok().map(|id|(id,peer.to_owned()));
            self.social.profile_failed=self.social.profile_details_request.is_none();
        }
        if self.social.profile_games.is_none() && self.social.profile_games_request.is_none() && !self.social.profile_games_failed {
            self.social.profile_games_request=self.send(ui,wire,"xbox-social-people",vec![json!("games"),json!(peer)],"social-profile-games").ok().map(|id|(id,peer.to_owned()));
            self.social.profile_games_failed=self.social.profile_games_request.is_none();
        }
    }

    fn social_profile_reply(&mut self,ui:&App,id:&str,ok:bool,result:&Value,games:bool) {
        let request=if games {&mut self.social.profile_games_request} else {&mut self.social.profile_details_request};
        if !request.as_ref().is_some_and(|(pending,_)|pending==id) {return;}
        let (_,peer)=request.take().unwrap();
        let auth=AuthVm::from_json(&self.snapshot);
        let identity=auth.player.or_else(||if auth.stored==Some(true){auth.username}else{None});
        if !self.social_open || self.social.tab!="profile" || self.social.profile_target!=peer || self.social.identity!=identity || identity.is_none()
            || self.social.profile_owner!=Self::home_history_owner(&self.snapshot) {return;}
        if games {
            self.social.profile_games=(ok && result["items"].is_array()).then(||Json::from_value(result));
            self.social.profile_games_failed=self.social.profile_games.is_none();
        } else {
            let matches=result["xuid"].as_str().is_some_and(|xuid|crate::core_social::xuid(xuid) && (xuid==peer || (peer=="me" && result["isSelf"]==true)));
            self.social.profile=(ok && matches && result["gamertag"].as_str().is_some()).then(||Json::from_value(result));
            self.social.profile_failed=self.social.profile.is_none();
        }
        self.paint(ui);
    }
    pub(crate) fn party_reads_available(&self) -> bool {
        self.has_snapshot && self.companion_note.is_empty() && Self::home_history_owner(&self.snapshot).is_some()
            && [crate::core_social::PARTY_ACTIVE, crate::core_social::PARTY_INVITES].iter().all(|m| self.implemented(m))
    }

    pub(crate) fn party_voice(&self) -> Option<&Json> {
        (self.party_reads_available() && crate::core_party::METHODS.iter().all(|m|self.implemented(m)))
            .then(||self.snapshot.child("partyVoice")).flatten()
    }

    pub(crate) fn party_command_pending(&self) -> bool {
        self.pending.values().any(|m|crate::core_party::METHODS.contains(&m.as_str()))
    }

    pub(crate) fn party_leave_pending(&self) -> bool {
        self.pending.values().any(|method| method == crate::core_party::LEAVE)
    }

    fn send_party_action(&mut self,ui:&App,wire:&Wire,method:&str,args:Vec<Value>,label:&str)->Result<String,String> {
        let id=self.send(ui,wire,method,args,label)?;
        if method==crate::core_party::LEAVE {
            // Only a successfully queued Leave replaces earlier control feedback.
            self.superseded_party_commands.extend(self.pending.iter().filter(|(key, op)| *key!=&id && crate::core_party::METHODS.contains(&op.as_str())).map(|(key,_)|key.clone()));
        }
        Ok(id)
    }

    fn party_action(&mut self,ui:&App,wire:&Wire,key:&str,session:&str) {
        use slint::{ComponentHandle,Model};
        if !self.social_open || self.social.tab!="party" || !ui.window().is_visible()
            || !ui.get_social_party_actions().iter().any(|row|row.key==key&&row.enabled) {return;}
        let Some((method,args))=self.party_action_args(key,session) else {return;};
        match self.send_party_action(ui,wire,method,args,method) {
            Ok(request)=>self.party_recipient_action(method,request),
            Err(error)=>self.toast(ui,"error",&self.lang.text(&error)),
        }
        self.paint(ui);
    }

    fn party_action_args(&self,key:&str,session:&str)->Option<(&'static str,Vec<Value>)> {
        use crate::core_party::{START,LEAVE,MIC,MUTE,CONNECT,LEAVE_EXISTING,ACCEPT};
        if if key=="leave" {self.party_leave_pending()} else {self.party_command_pending()} {return None;}
        let view=self.party_voice()?;
        if view.text("session")!=Some(session) {return None;}
        let auth=AuthVm::from_json(&self.snapshot);
        let mut args=vec![json!(auth.username.filter(|_|auth.stored==Some(true))),json!(auth.player)];
        let (method,extra)=match key {
            "start" if self.party_reads.active==Some(0)&&!self.party_reads.loading()&&matches!(view.text("phase"),Some("idle"|"error"))&&!view.bool_or("retryLeave",false)=> (START,vec![]),
            "leave" if matches!(view.text("phase"),Some("connecting"|"connected"))||view.bool_or("retryLeave",false)=> (LEAVE,vec![json!(session)]),
            "mic-on"|"mic-off" if view.text("phase")==Some("connected")&&!view.bool_or("controlPending",false)=> (MIC,vec![json!(session),json!(key=="mic-on")]),
            _ if !self.party_reads.loading()&&matches!(view.text("phase"),Some("idle"|"error"))&&!view.bool_or("retryLeave",false)=>{
                let (op,choice)=key.split_once(':')?;
                let method=match op {
                    "accept-invite" if self.party_reads.active==Some(0) && self.party_reads.invites.as_ref().is_some_and(|rows|rows.items("").iter().any(|row|
                        row.text("selection")==Some(choice) && crate::core_party_service::valid_selection(choice)
                            && row.number("expiresAt").is_some_and(|end|end>chrono::Utc::now().timestamp_millis() as f64)))=>ACCEPT,
                    "connect-existing" if self.party_reads.existing.iter().any(|key|key==choice)=>CONNECT,
                    "leave-existing" if self.party_reads.existing.iter().any(|key|key==choice)=>LEAVE_EXISTING,
                    _=>return None,
                };
                (method,vec![json!(choice)])
            }
            _ if view.text("phase")==Some("connected")&&!view.bool_or("controlPending",false)=>{
                let (op,peer)=key.split_once(':')?;
                if !matches!(op,"mute"|"unmute")||!crate::core_social::xuid(peer)||!view.items("peers").iter().any(|m|m.text("xuid")==Some(peer)) {return None;}
                (MUTE,vec![json!(session),json!(peer),json!(op=="mute")])
            }
            _=>return None,
        };
        args.extend(extra);
        Some((method,args))
    }

    fn refresh_party_reads(&mut self, ui: &App, wire: &Wire) {
        use slint::ComponentHandle;
        if !ui.window().is_visible() || !self.social_open || self.social.tab != "party" {return;}
        self.request_party_reads(ui,wire);
    }

    fn request_party_reads(&mut self,ui:&App,wire:&Wire) {
        if !self.party_reads_available() || self.party_reads.loading() { return; }
        self.party_reads.next = Some(std::time::Instant::now() + std::time::Duration::from_secs(30));
        self.party_reads.failed = [false; 2];
        for (index, method) in [crate::core_social::PARTY_ACTIVE, crate::core_social::PARTY_INVITES].into_iter().enumerate() {
            let request = self.send(ui, wire, method, Vec::new(), method).ok();
            if request.is_none() {
                self.party_reads.failed[index] = true;
                if index == 0 { self.party_reads.active = None; self.party_reads.existing.clear(); }
                else { self.party_reads.invites = None; }
            }
            self.party_reads.requests[index] = request;
        }
        self.paint(ui);
    }

    fn receive_party_read(&mut self, ui: &App, id: &str, index: usize, ok: bool, result: &Value) {
        if !self.party_reads_available() { return; }
        let reads = &mut self.party_reads;
        if reads.requests[index].as_deref() != Some(id) { return; }
        reads.requests[index] = None;
        if index == 0 {
            reads.active = ok.then(|| result["count"].as_u64().filter(|n| *n <= 16)).flatten();
            reads.existing.clear();
            if let (Some(count),Some(keys))=(reads.active,result["choices"].as_array()) {
                let mut unique=std::collections::HashSet::new();
                if keys.len()==count as usize && keys.iter().all(|key|key.as_str().is_some_and(|key|crate::core_party_service::valid_selection(key)&&unique.insert(key))) {
                    reads.existing=keys.iter().filter_map(Value::as_str).map(str::to_owned).collect();
                } else {reads.active=None;}
            }
            reads.failed[0] = reads.active.is_none();
        } else {
            reads.invites = (ok && result.as_array().is_some_and(|a| a.len() <= 100)).then(|| Json::from_value(result));
            reads.failed[1] = reads.invites.is_none();
        }
        self.paint(ui);
    }

    pub fn advance_social_search(&mut self,ui:&App,wire:&Wire){
        if !self.social_open{return;}
        let auth=AuthVm::from_json(&self.snapshot);let identity=auth.player.or_else(||if auth.stored==Some(true){auth.username}else{None});
        if identity!=self.social.identity||(identity.is_some()&&!self.social.initialized){self.social_refresh(ui,wire);return;}
        if self.social.tab == "party" {
            self.request_party_recipients(ui,wire,false);
            if self.party_reads.next.is_none_or(|at| std::time::Instant::now() >= at) {
                self.refresh_party_reads(ui, wire);
            }
            return;
        }
        if self.social.tab=="profile" && Self::home_history_owner(&self.snapshot).is_some_and(|owner|self.social.profile_owner.as_ref()!=Some(&owner)) {
            self.social_refresh(ui,wire);return;
        }
        self.ensure_people_list(ui, wire);
        self.ensure_relationship(ui, wire);
        if self.social.search_after.is_some_and(|at|std::time::Instant::now()>=at){self.social_search(ui,wire);}
        if self.social.poll_after.is_some_and(|at|std::time::Instant::now()>=at)&&!self.social_loading()&&!self.social_sending(){
            if let Some(peer)=self.social.selected.clone(){self.social_load_conversation(ui,wire,&peer);self.social.poll_after=Some(std::time::Instant::now()+std::time::Duration::from_secs(5));}
            else if matches!(self.social.tab.as_str(),"friends"|"chats"){self.social_refresh(ui,wire);}
        }
    }
    fn social_search(&mut self,ui:&App,wire:&Wire){
        self.social.search_after=None;
        if self.social.search.trim().is_empty(){self.social.people=None;self.social.people_request=None;self.paint(ui);return;}
        if !self.implemented("xbox-social-people"){return;}
        let query=self.social.search.clone();
        self.social.people_request=self.send(ui,wire,"xbox-social-people",vec![json!("search"),json!(query)],"social-people").ok().map(|id|(id,query));
        self.paint(ui);
    }
    fn toggle_social(&mut self, ui: &App, wire: &Wire, ready: bool) {
        self.expanded_profile = false;
        self.social_open = !self.social_open;
        if self.social_open && ready { self.social_refresh(ui, wire); } else { self.paint(ui); }
    }

    fn social_refresh(&mut self, ui: &App, wire: &Wire) {
        let auth = AuthVm::from_json(&self.snapshot);
        let identity = auth.player.clone().or_else(|| if auth.stored == Some(true) { auth.username.clone() } else { None });
        if self.social.identity!=identity{let tab=self.social.tab.clone();self.social=SocialState{tab,identity:identity.clone(),..SocialState::default()};}
        if identity.is_none() {
            self.social.friends = None;
            self.social.inbox = None;
            self.social.problem = None;
            self.paint(ui);
            return;
        }
        if self.social.tab.is_empty(){self.social.tab="friends".into();}
        self.social.initialized=true;
        if self.social.tab == "party" {
            self.refresh_party_reads(ui, wire);
            return;
        }
        self.social.poll_after=Some(std::time::Instant::now()+std::time::Duration::from_secs(20));
        // Reuse same-account startup reads, even if Social was never opened.
        self.notifications.sync(&self.snapshot);
        if self.social.friends.is_none() {self.social.friends=self.notifications.friends.clone();}
        if self.social.inbox.is_none() {self.social.inbox=self.notifications.inbox.clone();}
        self.social.loading = true;
        let (method,label)=if self.social.tab=="chats" {("xbox-social-inbox","social-inbox")}else{("xbox-social-friends","social-friends")};
        if self.implemented(method)&&!self.pending.values().any(|value|value==method){let _=self.send(ui,wire,method,Vec::new(),label);}
        if self.social.tab=="profile"{let target=if self.social.profile_target.is_empty(){"me".to_owned()}else{self.social.profile_target.clone()};self.social.profile_target=target.clone();self.social_load_profile(ui,wire,&target);}
        self.ensure_people_list(ui, wire);
        self.ensure_relationship(ui, wire);
        self.paint(ui);
    }

    fn social_send(&mut self, ui: &App, wire: &Wire) {
        let Some(xuid) = self.social.selected.clone() else { return };
        if self.social_sending()||self.relationship_blocks_message(&xuid)||self.pending.values().any(|method|method=="xbox-social-send"){return;}
        let text=self.social.draft.clone();
        if text.trim().is_empty()||text.chars().count()>256||text.chars().any(|c|c.is_control()&&!matches!(c,'\n'|'\r'|'\t')){
            self.social.problem=Some(self.lang.text("Enter a message of 1–256 characters."));self.paint(ui);return;
        }
        let account = AuthVm::from_json(&self.snapshot).player.or_else(|| AuthVm::from_json(&self.snapshot).username).unwrap_or_default();
        match self.send(ui,wire,"xbox-social-send",vec![json!(account),json!(xuid),json!(text)],"social-send") {
            Ok(id)=>{
                self.social.send_request=Some((id,xuid,text));
                self.social.draft.clear();
                self.social.chat_problem=None;
            }
            Err(problem)=>self.social.chat_problem=Some(self.lang.text(&problem)),
        }
        self.paint(ui);
    }

    // -------------------------------------------------------------- overlays

    fn social_menu_owner(&self) -> Option<(String, Option<String>, Option<String>)> {
        let auth=AuthVm::from_json(&self.snapshot);
        if !self.social_open || self.social.tab!="friends" || self.social.choosing_chat || auth.running || !self.companion_note.is_empty() {return None;}
        let store=auth.username.filter(|_|auth.stored==Some(true));
        let player=auth.player.or_else(||store.clone())?;
        let operation=game_invite_controller::owner(&self.snapshot).map(|context|context.operation);
        (self.social.identity.as_deref()==Some(player.as_str())).then_some((player,store,operation))
    }

    fn social_game_invite_args(&self,peer:&str,online:bool)->Option<Vec<Value>> {
        let owner=game_invite_controller::owner(&self.snapshot)?;
        (online && self.social.identity.as_deref()==Some(owner.player.as_str())
            && !self.relationship_blocks_message(peer) && self.implemented(crate::core_game_invite::SEND)
            && !self.pending.values().any(|m|m==crate::core_game_invite::SEND)
            && self.snapshot.child("gameOperation").and_then(|op|op.text("inviteState"))==Some("ready"))
            .then(||vec![json!(owner.operation),json!(owner.player),json!(peer)])
    }

    pub(crate) fn profile_party_invite_session(&self,peer:&str)->Option<&str> {
        if !self.social_open || self.social.tab!="profile" || self.social.profile_target!=peer
            || !self.implemented("xbox-social-friends") || self.social.profile_owner.is_none()
            || self.social.profile_owner!=Self::home_history_owner(&self.snapshot)
            || !self.social.profile.as_ref().is_some_and(|profile|profile.text("xuid")==Some(peer) && profile.flag("isSelf")==Some(false))
        {return None;}
        self.party_prepare_session(peer)
    }

    fn party_prepare_session(&self,peer:&str)->Option<&str> {
        let view=self.party_voice()?;
        let session=view.text("session").filter(|id|id.parse::<u64>().is_ok())?;
        if !self.implemented("xbox-social-friends") || self.party_command_pending() || self.relationship_blocks_message(peer)
            || !crate::core_social::xuid(peer) || view.bool_or("retryLeave",false) {return None;}
        match view.text("phase")? {
            "idle"|"error"=>Some(session),
            "connected" if self.party_invite_args(peer).is_some()=>Some(session),
            _=>None,
        }
    }

    fn can_prepare_friend_party_invite(&self,peer:&str)->bool {
        self.party_prepare_session(peer).is_some()
            && self.social.friends.as_ref().is_some_and(|rows|rows.items("").iter().any(|row|row.text("xuid")==Some(peer)))
    }

    fn party_invite_args(&self,peer:&str)->Option<Vec<Value>> {
        let view=self.party_voice()?;
        let session=view.text("session")?;
        let auth=AuthVm::from_json(&self.snapshot);
        (view.text("phase")==Some("connected") && !view.bool_or("invitePending",false)
            && !self.party_command_pending() && !self.relationship_blocks_message(peer)
            && crate::core_social::xuid(peer) && !view.items("peers").iter().any(|row|row.text("xuid")==Some(peer)))
            .then(||vec![json!(auth.username.filter(|_|auth.stored==Some(true))),json!(auth.player),json!(session),json!(peer)])
    }

    fn social_person_menu_items(&self,peer:&str,online:bool)->Vec<MenuItemSpec> {
        let message=self.implemented("xbox-social-conversation")&&!self.relationship_blocks_message(peer);
        let mut items=Vec::new();
        let mut add=|action:&str,label:String,enabled| {
            let focus_id=4510+items.len() as i32;
            items.push(MenuItemSpec{action:action.into(),label,enabled,danger:false,focus_id});
        };
        add("social-profile",self.lang.t("social.view_profile_d4788f"),true);
        add("social-full-profile",self.lang.t("social.open_full_profile_e4a83a"),self.can_open_full_profile(peer));
        add("social-message",self.lang.t("social.send_message_93a26b"),message);
        add("social-pop-out",self.lang.t("social.pop_out_chat_b325ca"),message&&self.can_pop_chat_from_menu(peer));
        add("social-game-invite",self.lang.t("social.invite_to_game_1da866"),self.social_game_invite_args(peer,online).is_some());
        if self.party_voice().is_some_and(|view|matches!(view.text("phase"),Some("idle"|"error"|"connected"))&&!view.bool_or("retryLeave",false)) {
            add("social-party-invite",self.lang.text_cs("Invite to Party","Pozvat do Party"),self.can_prepare_friend_party_invite(peer));
        }
        add("social-refresh-peer",self.lang.t("social.refresh_player_status_3699b2"),self.implemented(crate::social_relationship::READ));
        for (key,label) in self.relationship_menu_actions(peer) { add(key,label,true); }
        items
    }

    fn open_social_person_menu(&mut self, ui:&App, wire:&Wire,target:&str) {
        use slint::Model;
        if !crate::core_social::xuid(target) || self.dialog.is_some() || self.picker.is_some() {return;}
        let Some(owner)=self.social_menu_owner() else{return;};
        let Some(person)=ui.get_social_people().iter().find(|row|row.xuid==target) else{return;};
        let width=ui.get_rendered_width();let height=ui.get_rendered_height();
        let (x,y)=self.registry.rect(person.menu_id).map(|rect|(rect.right-215.,rect.bottom)).unwrap_or((width-235.,height/3.));
        let items=self.social_person_menu_items(target,person.online);
        self.menu=Some(MenuState{game_id:target.into(),social_owner:Some(owner),x:x.clamp(8.,(width-223.).max(8.)),y:y.clamp(8.,(height-18.-items.len() as f32*38.).max(8.)),items});
        self.ensure_relationship(ui,wire);
        self.paint(ui);
    }

    fn sync_social_menu_items(&mut self,ui:&App) {
        use slint::Model;
        let Some(menu)=self.menu.as_ref().filter(|m|m.social_owner.is_some()) else{return;};
        if menu.social_owner!=self.social_menu_owner(){self.menu=None;return;}
        let Some(person)=ui.get_social_people().iter().find(|row|row.xuid==menu.game_id) else{return;};
        let items=self.social_person_menu_items(&menu.game_id,person.online);
        let menu=self.menu.as_mut().unwrap();
        menu.y=menu.y.min((ui.get_rendered_height()-18.-items.len() as f32*38.).max(8.));
        menu.items=items;
    }

    fn menu_pick(&mut self, ui: &App, wire: &Wire, key: &str, index: &str) {
        let Ok(index) = index.parse::<usize>() else { return };
        if let Some(menu)=self.menu.clone().filter(|menu|menu.social_owner.is_some()) {
            use slint::Model;
            if self.social_menu_owner()!=menu.social_owner {self.menu=None;self.paint(ui);return;}
            let Some(person)=ui.get_social_people().iter().find(|row|row.xuid==menu.game_id) else{self.menu=None;self.paint(ui);return;};
            let peer=&menu.game_id;
            let Some(item)=menu.items.get(index).filter(|item|item.enabled && item.key("social",peer)==key) else{return;};
            if item.action=="social-refresh-peer" { self.refresh_relationship_menu(ui,wire);return; }
            self.menu=None;
            let ready=&crate::domain::connection::Connection::Ready;
            match item.action.as_str() {
                "social-profile"=>self.intent(ui,wire,"",ready,"social-person-menu",peer,""),
                "social-full-profile"=>{self.open_full_profile(ui,wire,peer);},
                "social-message"=>self.intent(ui,wire,"",ready,"social-open-chat",peer,""),
                "social-pop-out"=>self.open_pop_chat_from_menu(ui,wire,peer),
                "social-party-invite"=>{
                    if self.can_prepare_friend_party_invite(peer) {
                        self.intent(ui,wire,"",ready,"social-tab","party","");
                        self.suggest_party_recipient(ui,wire,peer);
                    }
                },
                "social-game-invite"=>{
                    if let Some(args)=self.social_game_invite_args(peer,person.online) {
                        if let Err(error)=self.send(ui,wire,crate::core_game_invite::SEND,args,"friends-game-invite") {self.toast(ui,"error",&self.lang.text(&error));}
                    }
                },
                key if crate::social_relationship::Action::parse(key).is_some()=>{
                    self.intent(ui,wire,"",ready,"social-person-menu",peer,"");
                    self.relationship_intent(ui,wire,"social-relationship-action",peer,key);
                },
                _=>(),
            }
            self.paint(ui);return;
        }
        let (surface, game_id, items) = if let Some(menu) = &self.menu {
            ("library", menu.game_id.clone(), menu.items.clone())
        } else if self.manage_menu_open && self.detail.open {
            ("detail", self.detail.id.clone(), self.detail_menu_specs())
        } else { return };
        let Some(item) = items.get(index).filter(|item| item.enabled && item.key(surface,&game_id)==key) else { return };
        self.menu = None;
        self.manage_menu_open = false;
        self.paint(ui);
        match item.action.as_str() {
            "store-page" => self.detail_store_page(ui, wire),
            "check-update" => self.check_game_updates(ui, wire, Some(&game_id)),
            "preview-update" => self.preview_game_update(ui, wire, &game_id),
            "update-downloads" | "apply-game-update" => self.open_game_update(ui,wire,&game_id),
            "browse" => self.request_folder(ui, wire, &game_id, false),
            "browse-saves" => self.request_saved_folder(ui, wire, SAVE_FOLDER, &game_id, vec![json!(game_id)]),
            "applications" | "desktop"=>{
                if let Err(reason)=self.send(ui,wire,"create-game-shortcut",vec![json!(game_id),json!(item.action)],"game-shortcut"){
                    self.toast(ui,"error",&self.lang.text(&reason));
                }
            }
            "steam"=>self.open_steam(ui,wire,Some(&game_id)),

            "content" => self.content_open(ui, wire, &game_id),
            "settings" => self.open_game_settings(ui, wire, &game_id),
            "diagnostic-report" => self.open_diagnostic_report(ui, wire, Some(&game_id)),
            "vc" if self.can_install_vc(&game_id) => {
                let Some(game) = snapshot::game(&self.snapshot, &game_id) else { return; };
                self.vc_confirmation = Some(self.game_runtime_key(&game_id));
                self.dialog = Some(DialogState {
                    kind: "vc-confirm".into(), target: game_id, title: self.lang.t("ui.install_update_vc_79a9f19"),
                    detail: format!("{}\n\n{}", game.title, self.lang.text("Download and install the verified Microsoft VC++ prerequisite in this game’s Proton prefix. The game will not start.")),
                    cancel: self.lang.t("ui.cancel_19766ed"), confirm: Some(self.lang.t("ui.install_569ca49")),
                    danger: None, busy: false,
                });
            }
            "remove" => {
                self.remove_preview_request=None;
                self.remove_delete_review=None;
                let path=self.snapshot.items("games").iter().find(|row|row.text("id")==Some(&game_id)).and_then(|row|row.text("path")).map(str::to_owned);
                let detail=Self::remove_library_note(&self.lang);
                self.dialog = Some(DialogState {
                    kind: "remove".into(),
                    target: game_id.clone(),
                    title: self.lang.t("ui.remove_game_7d93c8f"),
                    detail,
                    cancel: self.lang.t("ui.cancel_19766ed"),
                    confirm: Some(self.lang.text("Remove from library")),
                    danger: None,
                    busy: false,
                });
                if let Some(path)=path.filter(|path|path.starts_with('/')&&path.len()<=4096&&!path.chars().any(char::is_control)) {
                    if self.implemented(crate::core::GAME_REMOVAL_PREVIEW) {
                        let method=crate::core::GAME_REMOVAL_PREVIEW;
                        if let Ok(id)=self.send(ui,wire,method,vec![json!(game_id)],method) {
                            self.remove_preview_request=Some((id,game_id,path.clone()));
                            let dialog=self.dialog.as_mut().unwrap();
                            dialog.kind="remove-checking".into();
                            dialog.detail=self.lang.text_cs("Checking the installation folder…","Ověřuji instalační složku…");
                            dialog.confirm=None;
                        }
                    }
                    let dialog=self.dialog.as_mut().unwrap();
                    dialog.detail.push_str("\n\n");dialog.detail.push_str(&path);
                }
            }
            _ => {}
        }
        self.paint(ui);
    }

    fn remove_library_note(lang:&Lang)->String {
        lang.text_cs("Only the library entry will be removed. Game files and saves will be kept. To add it back, import the same folder.",
            "Odebere se jen záznam z knihovny. Soubory hry a uložené pozice zůstanou. Hru můžeš přidat zpět importem stejné složky.")
    }

    pub(crate) fn open_game_settings(&mut self, ui: &App, wire: &Wire, id: &str) {
        let Some(game) = self.snapshot.items("games").iter().find(|game| game.text("id") == Some(id)) else { return };
        let title = game.string("title");
        let locale = game.string("locale");
        let runtime = game.text("runtime").unwrap_or("default").to_owned();
        let launch_tools = LaunchToolsDraft::from_game(game);
        let cloud_saves_disabled=game.flag("cloudSavesDisabled")==Some(true);
        self.dialog = Some(DialogState {
            kind: "game-settings".into(), target: id.to_owned(), title: self.lang.t("ui.game_settings_fece860"),
            detail: String::new(), cancel: self.lang.t("ui.cancel_19766ed"),
            confirm: Some(self.lang.t("ui.save_1509f56")), danger: None, busy: false,
        });
        let locale_request = self.send(ui, wire, "game-locales", vec![json!(id)], "game-locales").ok();
        self.game_settings = Some(GameSettingsDraft {
            title, locale, runtime_at_open: runtime.clone(), runtime,
            cloud_saves_disabled,cloud_saves_disabled_at_open:cloud_saves_disabled,
            tools_at_open: launch_tools.clone(), launch_tools,
            package_locales: Vec::new(), locale_request, save_request: None,
        });
        self.ensure_settings_runtimes(ui, wire);
    }

    fn preview_library_install(&mut self, ui: &App, wire: &Wire, product_id: &str) {
        if self.library_product(product_id).is_some_and(|product| self.library_can_preview_package(product)) {
            self.request_package_preview(ui, wire, product_id);
        }
    }

    pub fn queue_update_game(&self, id: &str) -> Option<String> {
        let mut rows = self.snapshot.items("downloads").iter().filter(|row| row.text("id") == Some(id));
        let row = rows.next()?;
        if rows.next().is_some() || row.text("kind") != Some("update")
            || !matches!(row.text("status"), Some("failed" | "cancelled")) || row.bool_or("cancelling", false)
            || row.bool_or("controlPending", false) { return None; }
        let game_id = row.text("gameId")?;
        let product = row.text("productId")?;
        let mut games = self.snapshot.items("games").iter().filter(|game| game.text("id") == Some(game_id));
        let game = games.next()?;
        if games.next().is_some() || game.text("installState") != Some("ready")
            || !game.text("storeId").is_some_and(|store| store.eq_ignore_ascii_case(product)) { return None; }
        Some(game_id.into())
    }

    pub fn can_recheck_queue_update(&self, id: &str) -> bool {
        self.page == "downloads" && !self.detail.open && self.dialog.is_none() && self.picker.is_none()
            && !snapshot::downloads(&self.snapshot).iter().any(|task| task.active())
            && self.queue_update_game(id).is_some_and(|game| self.can_check_game_update(&game))
    }

    pub fn queue_content_target(&self, id: &str) -> Option<(String, String)> {
        let mut rows = self.snapshot.items("downloads").iter().filter(|row| row.text("id") == Some(id));
        let row = rows.next()?;
        if rows.next().is_some() || row.text("kind") != Some("content")
            || !matches!(row.text("status"), Some("failed" | "cancelled")) || row.bool_or("cancelling", false)
            || row.bool_or("controlPending", false) { return None; }
        let game_id = row.text("gameId")?;
        let product = row.text("productId")?;
        if product.len() != 12 || !product.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) { return None; }
        let mut games = self.snapshot.items("games").iter().filter(|game| game.text("id") == Some(game_id));
        let game = games.next()?;
        let store = game.text("storeId")?;
        if games.next().is_some() || game.text("installState") != Some("ready") || store.eq_ignore_ascii_case(product)
            || row.text("baseProductId").is_some_and(|base| !store.eq_ignore_ascii_case(base)) { return None; }
        Some((game_id.into(), product.into()))
    }

    pub fn can_review_queue_content(&self, id: &str) -> bool {
        self.page == "downloads" && !self.detail.open && !self.content.open && self.dialog.is_none() && self.picker.is_none()
            && self.library_available() && self.implemented("game-content")
            && !snapshot::downloads(&self.snapshot).iter().any(|task| task.active())
            && self.queue_content_target(id).is_some()
    }

    pub fn retry_queue_product(&self, id: &str) -> Option<String> {
        let mut rows = self.snapshot.items("downloads").iter().filter(|row| row.text("id") == Some(id));
        let row = rows.next()?;
        if rows.next().is_some() || !matches!(row.text("status"), Some("failed" | "cancelled"))
            || !matches!(row.text("kind"), None | Some("install")) || row.bool_or("cancelling", false)
            || row.bool_or("controlPending", false) { return None; }
        let product = row.text("productId")?;
        if product.len() != 12 || !product.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) { return None; }
        let base = row.text("baseProductId");
        if snapshot::product_install_queued(&self.snapshot, product, base)
            || snapshot::games(&self.snapshot).iter().any(|game| game.matches_product(product)
                || base.is_some_and(|base| game.matches_product(base))) { return None; }
        Some(product.to_owned())
    }

    pub fn can_retry_queue_install(&self, id: &str) -> bool {
        self.install_controls_available() && self.library_available() && self.companion_note.is_empty()
            && self.dialog.is_none() && self.picker.is_none() && self.retry_queue_product(id).is_some()
    }

    fn package_origin_current(&self, product: &str, identity: &str, retry: Option<&str>) -> bool {
        self.library_available() && self.library_identity() == identity && match retry {
            Some(id) => self.page == "downloads" && self.retry_queue_product(id).as_deref() == Some(product),
            None => match self.page.as_str() {
                "library" | "store" => true,
                "home" => self.detail.open && self.detail.back_to == "home"
                    && self.detail_install_product() == product && self.detail_install_access(),
                _ => false,
            },
        }
    }

    fn request_package_preview(&mut self, ui: &App, wire: &Wire, product_id: &str) {
        self.request_package_preview_from(ui, wire, product_id, None);
    }

    fn package_view(&self) -> (String, Option<(String, String)>) {
        (self.page.clone(), self.detail.open.then(|| (self.detail.id.clone(), self.detail.product_id.clone())))
    }

    fn request_package_preview_from(&mut self, ui: &App, wire: &Wire, product_id: &str, retry: Option<&str>) {
        if self.package_request.is_some() || self.dialog.is_some() || self.picker.is_some()
            || self.pending.values().any(|method| method == "start-install") || !self.implemented("install-plan") { return; }
        match self.send(ui, wire, "install-plan", vec![json!(product_id)], "install-plan") {
            Ok(request) => {
                self.package_scope = None;
                self.dialog = Some(DialogState {
                    kind: "package-checking".into(), target: request.clone(),
                    title: self.lang.text_cs("Preparing installation", "Připravuji instalaci"),
                    detail: self.lang.text_cs("Checking the Store license and available PC packages. Nothing is downloading yet.",
                        "Ověřuji licenci a dostupné balíky pro PC. Zatím se nic nestahuje."),
                    cancel: self.lang.t("ui.cancel_19766ed"), confirm: None, danger: None, busy: false,
                });
                self.package_request = Some((request, product_id.to_owned(), self.library_identity(), retry.map(str::to_owned), self.package_view()));
            }
            Err(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
        }
        self.paint(ui);
    }

    fn show_package_preview(&mut self, content_id: &str, name: &str, note: &str) {
        if let Some(scope)=self.package_scope.as_mut(){if scope.content!=content_id{scope.addons.clear();}scope.content=content_id.to_owned();}
        let mut detail = format!("{}\n{}",self.lang.text("Step 1 of 2: Content"),self.lang.text(note));
        let can_install = self.implemented("start-install") && self.package_scope.is_some() && !content_id.is_empty();
        if !name.is_empty() {
            let info = if can_install {
                self.lang.t("ui.xodus_checks_your_license_before_downloading_ca2f356")
            } else { self.lang.text("Downloading is not available in this build.") };
            detail = format!("{name}\n{detail}\n\n{info}");
            if let Some(scope) = self.package_scope.as_ref() {
                if scope.plan.flag("bundleLicenseCheck")==Some(true) {
                    detail.push_str(&format!("\n\n{}",self.lang.text_cs("Included in a purchased bundle. Microsoft must confirm this PC package before the download.","Hra je součástí koupeného balíku. Před stažením musí Microsoft potvrdit licenci k tomuto PC balíčku.")));
                }
                let choice = scope.plan.items("choices").iter().find(|item| item.text("contentId") == Some(content_id));
                let download=choice.and_then(|c|package_bytes(c,"downloadBytes"));
                let install=choice.and_then(|c|package_bytes(c,"installBytes"));
                let size=|n:Option<f64>|n.map(snapshot::size_text).unwrap_or_else(||self.lang.text("Unavailable"));
                detail.push_str(&format!("\n\n{}: {}\n{}: {}",self.lang.text("Download size"),size(download),self.lang.text("Installed size"),size(install)));
                if scope.retry.is_some() {
                    detail.push_str(&format!("\n\n{}", self.lang.text("This starts a new download. Previous files are kept and are not reused.")));
                }
            }
        }
        self.dialog = Some(DialogState {
            kind: "package-content".into(), target: content_id.to_owned(),
            title: self.lang.text("Step 1 of 2: Choose what to install"), detail,
            cancel: self.lang.t("ui.cancel_19766ed"),
            confirm: can_install.then(|| self.lang.text("Next")), danger: None, busy: false,
        });
    }

    pub(crate) fn install_content_selection(&self)->Option<(&Json,&str,&[String])>{
        let scope=self.package_scope.as_ref()?;Some((&scope.plan,&scope.content,&scope.addons))
    }
    pub(crate) fn install_space(&self)->(Option<f64>,f64){
        let Some((plan,content,selected))=self.install_content_selection()else{return (None,0.0)};
        let Some(base)=plan.items("choices").iter().find(|r|r.text("contentId")==Some(content))else{return (None,0.0)};
        let rows=std::iter::once(base).chain(base.items("addons").iter().filter(|r|r.text("contentId").is_some_and(|id|selected.iter().any(|s|s==id))));
        let mut all=true;let mut known=0.0;
        for row in rows{for key in ["downloadBytes","installBytes"]{if let Some(n)=package_bytes(row,key){known+=n;}else{all=false;}}}
        (all.then_some(known),known)
    }
    fn toggle_install_addon(&mut self,key:&str){
        if !self.dialog.as_ref().is_some_and(|d|d.kind=="package-content"&&!d.busy){return;}
        let Some(scope)=self.package_scope.as_mut()else{return};
        let Some(base)=scope.plan.items("choices").iter().find(|r|r.text("contentId")==Some(scope.content.as_str()))else{return};
        if !base.items("addons").iter().any(|r|r.text("contentId")==Some(key)&&r.bool_or("installable",false)){return;}
        if scope.addons.iter().any(|s|s==key){scope.addons.retain(|s|s!=key);}else if scope.addons.len()<32{scope.addons.push(key.into());}
    }

    fn choose_install_library(&mut self) {
        let Some(key)=self.package_scope.as_ref().map(|s|s.library.clone())else{return};
        self.show_install_location(&key);
    }
    pub(crate) fn install_library_selection(&self)->Option<(&Json,&str)>{
        let scope=self.package_scope.as_ref()?;Some((scope.plan.child("gameLibraries")?,&scope.library))
    }
    fn select_install_library(&mut self,key:&str)->bool{
        if !self.dialog.as_ref().is_some_and(|d|d.kind=="package-location"&&!d.busy){return false;}
        if !self.install_library_selection().is_some_and(|(data,_)|data.items("locations").iter().any(|r|r.text("id")==Some(key)&&r.bool_or("available",false))){return false;}
        self.show_install_location(key);
        true
    }

    pub(crate) fn game_delays_installs(&self)->bool {
        self.snapshot.child("gameOperation").is_some_and(|op|op.text("kind")==Some("launch")
            && matches!(op.text("status"),Some("running"|"stopping"|"finalizing")))
    }

    fn show_install_location(&mut self,key:&str) {
        let (_,minimum)=self.install_space();
        let game_delays_installs=self.game_delays_installs();
        let transfer_active=self.library_install_active();
        let Some(scope)=self.package_scope.as_mut() else{return};
        scope.library=key.to_owned();
        let Some(libraries)=scope.plan.child("gameLibraries") else{return};
        let Some(row)=libraries.items("locations").iter().find(|r|r.text("id")==Some(key)) else{return};
        let available=package_bytes(row,"availableBytes");
        let enough=available.is_none_or(|n|minimum<=n);
        let mut notes=Vec::new();
        if !enough {notes.push(self.lang.text("Not enough free space in this library."));}
        let content_path_ok=scope.addons.is_empty()||row.text("path").is_some_and(|s|s.len()<190&&!s.contains(';'));
        if !content_path_ok {notes.push(self.lang.text("Choose a shorter library path without semicolons for managed add-ons."));}
        let during_play=scope.plan.bool_or("duringPlay",false)||game_delays_installs;
        if during_play {notes.push(self.lang.text_cs("This can download while you play if the queue and installation location allow it.","Hra se může stahovat během hraní, pokud to fronta a umístění instalace dovolí."));}
        else if transfer_active {notes.push(self.lang.text_cs("Waits in the download queue. Licenses and disk space will be checked before starting.","Počká ve frontě stahování. Licence a volné místo se ověří před spuštěním."));}
        let detail=notes.join("\n");
        let confirm=(row.bool_or("available",false)&&enough&&content_path_ok).then(||if during_play||transfer_active{self.lang.text_cs("Add to queue","Přidat do fronty")}else{self.lang.t("ui.install_569ca49")});
        self.dialog=Some(DialogState{kind:"package-location".into(),target:scope.content.clone(),title:self.lang.text("Step 2 of 2: Installation location"),detail,cancel:self.lang.text("Back"),confirm,danger:None,busy:false});
    }

    fn back_to_install_content(&mut self)->bool {
        if !self.dialog.as_ref().is_some_and(|d|d.kind=="package-location"&&!d.busy){return false;}
        let Some(scope)=self.package_scope.as_ref()else{return false;};
        let id=scope.content.clone();
        let name=scope.plan.items("choices").iter().find(|c|c.text("contentId")==Some(id.as_str())).and_then(|c|c.text("title")).unwrap_or("").to_owned();
        self.show_package_preview(&id,&name,"Windows.Desktop · MSIXVC");true
    }
    pub(crate) fn can_cancel_vc(&self)->bool {
        let Some(dialog)=self.dialog.as_ref().filter(|d|d.kind=="vc-running")else{return false};
        let Some(op)=self.snapshot.child("gameOperation")else{return false};
        op.text("kind")==Some("vc-runtime") && op.text("gameId")==Some(dialog.target.as_str())
            && matches!(op.text("status"),Some("preparing"|"running"))
            && op.text("requestId").is_some_and(|id|self.pending.get(id).is_some_and(|m|m=="install-game-vc-runtime"))
            && !self.pending.values().any(|method|method=="cancel-game")
    }
    fn cancel_vc(&mut self,ui:&App,wire:&Wire){
        if !self.can_cancel_vc(){return;}
        let request=self.snapshot.child("gameOperation").and_then(|op|op.text("requestId")).unwrap().to_owned();
        if let Err(reason)=self.send(ui,wire,"cancel-game",vec![json!(request)],"vc-stop"){self.toast(ui,"error",&self.lang.text(&reason));}
        self.paint(ui);
    }
    fn cancel_dialog(&mut self, ui: &App) {
        if self.back_to_install_content(){self.paint(ui);return;}
        if self.dialog.as_ref().is_some_and(|dialog| dialog.kind == "package-checking") {
            self.package_request = None;
        }
        if !self.dialog.as_ref().is_some_and(|dialog| dialog.busy) {
            self.dialog = None;
            self.cancel_download_scope = None;
            self.cancel_options_request = None;
            self.cancel_dismiss_review = None;
            self.import_path.clear();
            self.package_scope = None;
            self.vc_confirmation = None;
            self.diagnostic_export = None;
            self.runtime_import_choice=None;
            self.update_confirmation = None;
            self.component_update_plan = None;
            self.component_update_retry = None;
            self.game_settings = None;
            self.paint(ui);
        }
    }

    fn start_component_update(&mut self, ui: &App, wire: &Wire, plan: &str, retry: Option<&str>) {
        let mut args = vec![json!(plan)];
        let method = if let Some(item) = retry {
            args.push(json!(item));
            "component-updates-retry"
        } else { "component-updates-apply" };
        match self.send(ui, wire, method, args, plan) {
            Ok(_) => {
                self.component_update_retry = None;
                self.dialog = Some(DialogState { kind: "component-update-running".into(), target: plan.into(),
                    title: self.lang.text("Updating components"), detail: self.lang.text("Waiting for the component update to finish…"),
                    cancel: self.lang.t("ui.close_7d9eb7a"), confirm: None, danger: None, busy: true });
            }
            Err(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
        }
    }

    fn submit_download_cancel(&mut self,ui:&App,wire:&Wire,deleting:bool) {
        let Some(dialog)=self.dialog.as_ref().filter(|d|d.kind=="cancel-download"&&!d.busy) else{return;};
        let target=dialog.target.clone();
        if deleting && dialog.danger.is_none() {return;}
        if deleting && !self.cancel_delete_checked {
            self.cancel_delete_needs_confirmation=true;
            self.focused=8825;
            self.paint(ui);
            return;
        }
        let Some((task,_))=self.cancellable_download(&target).filter(|(_,scope)|self.page=="downloads"&&Some(scope)==self.cancel_download_scope.as_ref()) else {
            self.cancel_dialog(ui);
            self.toast(ui,"info",&self.lang.text("This download changed. Nothing was cancelled."));
            return;
        };
        // A recovered checkpoint has no worker to cancel. Its separate
        // reviewed action removes the Downloads row without touching files.
        let dismiss=(!deleting && !task.can_cancel).then(||self.cancel_dismiss_review.as_ref()
            .filter(|(id,path,_)|id==&target && task.destination==*path)).flatten();
        if !deleting && self.cancel_dismiss_review.is_some() && dismiss.is_none() {
            self.cancel_dialog(ui);
            self.toast(ui,"info",&self.lang.text("This download changed. Nothing was cancelled."));
            return;
        }
        if !deleting && !task.can_cancel && dismiss.is_none() {self.cancel_dialog(ui);return;}
        let mut args=vec![json!(target),json!(if deleting{"delete-files"}else if dismiss.is_some(){"dismiss-checkpoint"}else{"keep"})];
        if deleting {
            let Some((_,_,review))=self.cancel_delete_review.as_ref().filter(|(id,path,_)|id==&target&&task.destination==*path) else {
                if let Some(dialog)=self.dialog.as_mut() {
                    dialog.detail=self.lang.text_cs("The download folder changed. Close this dialog and reopen it to check the folder again.","Složka stahování se změnila. Zavři dialog a otevři ho znovu, aby se složka ověřila.");
                    dialog.danger=None;
                }
                self.paint(ui);
                return;
            };
            args.push(json!(review));
        }else if let Some((_,path,review))=dismiss {args.extend([json!(path),json!(review)]);}
        else if task.queued_recovery {args.push(json!("queued-resume"));}
        match self.send(ui,wire,"cancel-download",args,"cancel-download") {
            Ok(id)=>{
                self.cancel_download_request=Some(id);
                self.cancel_download_deleting=deleting;
                self.cancel_delete_needs_confirmation=false;
                if let Some(dialog)=self.dialog.as_mut(){dialog.busy=true;}
            }
            Err(reason)=>self.toast(ui,"error",&self.lang.text(&reason)),
        }
        self.paint(ui);
    }

    fn confirm_delete_files_dialog(&mut self,ui:&App) {
        if !self.implemented(crate::core::GAME_DELETE_FILES) {return;}
        let Some(dialog)=self.dialog.as_mut().filter(|dialog|dialog.kind=="remove"&&!dialog.busy&&dialog.danger.is_some()) else {return;};
        if !self.remove_delete_review.as_ref().is_some_and(|(id,_)|id==&dialog.target) {return;}
        dialog.kind="delete-files-confirm".into();
        dialog.title=self.lang.text_cs("Permanently delete this game?","Trvale smazat tuto hru?");
        dialog.detail=self.lang.text_cs("The installation folder and its verified contents will be deleted permanently. Separate saved data and prefixes are not touched.","Instalační složka a její ověřený obsah se trvale smažou. Samostatná uložená data a prefixy zůstanou beze změny.");
        dialog.confirm=Some(self.lang.text_cs("Delete files permanently","Trvale smazat soubory"));
        dialog.danger=None;
        self.paint(ui);
    }

    pub(crate) fn can_cancel_save_import(&self)->bool {
        self.implemented(crate::core_save_import::CANCEL) && !self.pending.values().any(|method|method==crate::core_save_import::CANCEL)
            && self.dialog.as_ref().is_some_and(|d|d.kind=="save-import-running"&&d.cancel!="")
    }
    fn dialog_confirm(&mut self, ui: &App, wire: &Wire) {
        let Some(dialog) = self.dialog.clone().filter(|dialog| !dialog.busy) else { return };
        match dialog.kind.as_str() {
            "cloud-launch-review"=>{
                self.dialog=None;
                if self.can_acknowledge_cloud_warning() {
                    if let Some(args)=self.cloud_warning_args().filter(|args|json!(args).to_string()==dialog.target) {
                        self.acknowledge_cloud_warning(ui,wire,args);
                        return;
                    }
                }
                self.paint(ui);
            }
            "battleye-install-confirm" if dialog.confirm.is_some() => {
                self.dialog=None;
                let id=&dialog.target;
                if !self.pending.values().any(|method|method=="launch-game")
                    && snapshot::game(&self.snapshot,id).is_some_and(|g|g.ready()) {
                    let mut args=self.launch_arguments(id,None);
                    args.resize(2,Value::Null);
                    args.push(json!("install-battleye-lutris"));
                    if let Err(reason)=self.send(ui,wire,"launch-game",args,&format!("launch:{id}")) {
                        self.toast(ui,"error",&self.lang.text(&reason));
                    }
                }
                self.paint(ui);
            }
            "runtime-update-confirm" if dialog.confirm.is_some() => {
                self.dialog = None;
                let expected = serde_json::from_str::<Vec<Value>>(&dialog.target).ok();
                if let Some(expected) = expected.as_ref() {
                    if let Some(family) = expected.first().and_then(Value::as_str).filter(|family|self.can_install_runtime_release(family)) {
                        if let Some((_, args)) = self.runtime_install_request(family) {
                            if &args == expected {
                                self.start_runtime_release(ui,wire,family,args);
                                return;
                            }
                        }
                    }
                }
                self.toast(ui,"error",&self.lang.text_cs("The runtime update changed or expired. Check again.","Aktualizace runtime se změnila nebo vypršela. Zkontroluj ji znovu."));
                self.paint(ui);
            }
            "save-import-preview" if self.implemented(crate::core_save_import::APPLY) => {
                match self.send(ui,wire,crate::core_save_import::APPLY,vec![json!(dialog.target)],"save-import-apply") {
                    Ok(request)=>self.dialog=Some(DialogState{kind:"save-import-running".into(),target:request,title:self.lang.text_cs("Importing saved data","Import uložených dat"),detail:self.lang.text_cs("Copying and verifying the game folders. The original saves are not being changed.","Kopírujeme a ověřujeme herní složky. Původní savy se nemění."),cancel:self.lang.text_cs("Cancel import","Zrušit import"),confirm:None,danger:None,busy:true}),
                    Err(reason)=>self.toast(ui,"error",&self.lang.text(&reason)),
                }
                self.paint(ui);
            }
            "saved-use-confirm"|"saved-forget-confirm" if dialog.confirm.is_some()=>{
                self.dialog=None;
                let forgetting=dialog.kind=="saved-forget-confirm";
                let method=if forgetting {crate::core_saved_accounts::FORGET}else{crate::core_saved_accounts::USE};
                let captured=serde_json::from_str::<Vec<Value>>(&dialog.target).ok();
                let current=captured.as_ref().and_then(|args|args.first()).and_then(Value::as_str)
                    .and_then(|target|self.saved_mutation_args(method,target));
                if current.is_some() && current==captured {
                    if let Err(reason)=self.send(ui,wire,method,current.unwrap(),if forgetting {"saved-account-forget"}else{"saved-account-use"}) {
                        self.toast(ui,"error",&self.lang.text(&reason));
                    }
                } else {self.toast(ui,"error",&self.lang.text("The active accounts changed. Refresh the list."));}
                self.paint(ui);
            }
            "saved-player-use"|"saved-player-forget" if dialog.confirm.is_some()=>{
                self.dialog=None;
                let method=if dialog.kind=="saved-player-forget" {crate::core_saved_players::FORGET} else {crate::core_saved_players::USE};
                let captured=serde_json::from_str::<Vec<Value>>(&dialog.target).ok();
                let current=captured.as_ref().and_then(|args|args.first()).and_then(Value::as_str)
                    .and_then(|target|self.saved_player_args(method,target));
                if let Some(args)=current.filter(|args|Some(args)==captured.as_ref()) {
                    if let Err(message)=self.send(ui,wire,method,args,method) {self.toast(ui,"error",&message);}
                } else {self.toast(ui,"error",&self.lang.text_cs("The player list changed. Check it again.","Seznam hráčů se změnil. Zkontroluj ho znovu."));}
                self.paint(ui);
            }
            "signout-confirm"|"player-signout-confirm" if dialog.confirm.is_some()=>{
                self.dialog=None;
                let player_only=dialog.kind=="player-signout-confirm";
                let captured=serde_json::from_str::<Vec<Value>>(&dialog.target).ok();
                if let Some(args)=self.signout_args(player_only).filter(|args|self.signout_enabled(player_only)&&Some(args)==captured.as_ref()) {
                    let label=if player_only {"sign-out-player"} else {"sign-out"};
                    if let Err(reason)=self.send(ui,wire,crate::core_logout::METHOD,args,label) {
                        self.toast(ui,"error",&self.lang.text(&reason));
                    }
                } else {
                    self.toast(ui,"error",&self.lang.text("The active account changed. Refresh its status before signing out."));
                }
                self.paint(ui);
            }
            "offline-confirm" if dialog.confirm.is_some()=>{
                self.dialog=None;
                let args=self.offline_change_args().filter(|(_,token)|*token==dialog.target)
                    .map(|(enabled,token)|vec![json!(enabled),json!(token)]);
                if let Some(args)=args {
                    match self.send(ui,wire,crate::core_offline_status::SET,args,"offline-permission-change") {
                        Ok(id)=>self.offline_permissions.request=Some(id),
                        Err(reason)=>self.offline_permissions.error=Some(reason),
                    }
                }
                self.paint(ui);
            }
            "runtime-rollback-confirm" if dialog.confirm.is_some()=>{
                if self.page!="settings"{return;}
                let Ok(args)=serde_json::from_str::<Vec<Value>>(&dialog.target)else{return;};
                let Some(family)=args.first().and_then(Value::as_str)else{return;};
                let label=format!("runtime-rollback:{family}");
                match self.send(ui,wire,crate::core_runtime_import::rollback::APPLY,args,&label) {
                    Ok(id)=>self.dialog=Some(DialogState{kind:"runtime-import-running".into(),target:id,title:dialog.title,detail:self.lang.text_cs("Verifying the selection…","Ověřuji výběr…"),cancel:self.lang.t("ui.cancel_19766ed"),confirm:None,danger:None,busy:true}),
                    Err(e)=>{self.dialog=None;self.toast(ui,"error",&self.lang.text(&e));}
                }
            }
            "runtime-import-confirm" if dialog.confirm.is_some()=>{
                let Some((family,path,root))=self.runtime_import_choice.take().filter(|(family,_,root)|self.runtime_input_idle()&&self.runtime_import_root().as_deref()==Some(root.as_str())&&dialog.target==*family)else{self.cancel_dialog(ui);return;};
                let label=format!("runtime-import:{family}");let args=vec![json!(family),json!(path),json!({"allowCachyos":family=="nexus-cachyos","allowPrerelease":false}),json!(root)];
                match self.send(ui,wire,"runtime-family-import",args,&label){Ok(request)=>self.dialog=Some(DialogState{kind:"runtime-import-running".into(),target:request,title:self.lang.text("Importing runtime"),detail:self.lang.text("Verifying the local snapshot and payload before atomic publication. Cancellation cannot undo a selection already published."),cancel:self.lang.text("Cancel import"),confirm:None,danger:None,busy:true}),Err(e)=>{self.dialog=None;self.toast(ui,"error",&self.lang.text(&e));}}self.paint(ui);
            }
            "diagnostic-report" if dialog.confirm.is_some() && self.implemented("save-diagnostic-report") => {
                if !self.diagnostic_report_content_valid() || !self.companion_note.is_empty() || self.pending_chooser.is_some() { return; }
                self.begin_chooser(ui,ChooserPurpose::DiagnosticReport,None);
                if self.pending_chooser.is_some_and(|(_,purpose)|purpose==ChooserPurpose::DiagnosticReport){
                    if let Some(dialog)=self.dialog.as_mut(){dialog.busy=true;}
                }
                self.paint(ui);
            }
            "import-path" if self.import_path_valid() => {
                let result = self.send(ui, wire, "import-game", vec![json!(&self.import_path)], "import-path");
                if let Some(dialog) = self.dialog.as_mut() {
                    match result {
                        Ok(request) => {
                            dialog.target = request;
                            dialog.busy = true;
                            dialog.detail = self.lang.text("Checking the selected folder…");
                        }
                        Err(reason) => dialog.detail = self.lang.text(&reason),
                    }
                }
            }
            "package-content" if dialog.confirm.is_some() && self.implemented("start-install") => {
                self.choose_install_library();
            }
            "package-location" if dialog.confirm.is_some() && self.implemented("start-install") => {
                let Some(PackageScope { product, market, identity, retry, library, addons, plan, .. }) = self.package_scope.take() else { return };
                self.dialog = None;
                if self.package_origin_current(&product, &identity, retry.as_deref()) {
                    let base=plan.items("choices").iter().find(|r|r.text("contentId")==Some(dialog.target.as_str()));
                    let selected:Option<Vec<_>>=addons.iter().map(|cid|{let row=base?.items("addons").iter().find(|r|r.text("contentId")==Some(cid)&&r.bool_or("installable",false))?;Some(json!({"productId":row.text("productId")?,"contentId":cid}))}).collect();
                    let Some(selected)=selected else{self.toast(ui,"error",&self.lang.text("The selected content changed. Check it again."));return;};
                    let request = json!({"productId": product, "selectedContentId": dialog.target, "selectionMarket": market,"libraryId":library,"selectedAddons":selected});
                    match self.send(ui, wire, "start-install", vec![request], "start-install") {
                        Ok(_) => self.navigate_live(ui, wire, "downloads"),
                        Err(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
                    }
                }
            }
            "backend-package-check" if dialog.confirm.is_some() && self.page=="settings" && self.implemented(crate::core_components::BACKEND_VERIFY_DOWNLOAD) => {
                if !crate::core_backend_release::hex(&dialog.target,64) || self.backend_package_check_pending() {return;}
                self.dialog=None;
                if let Err(reason)=self.send(ui,wire,crate::core_components::BACKEND_VERIFY_DOWNLOAD,vec![json!(dialog.target)],"backend-download-check") {
                    self.toast(ui,"error",&self.lang.text(&reason));
                }
                self.paint(ui);
            }
            "component-update-preview" if dialog.confirm.is_some() => {
                let permitted = self.component_update_plan.as_ref().is_some_and(|plan| {
                    plan.text("id") == Some(dialog.target.as_str()) && self.can_apply_component_plan(plan)
                });
                if !permitted {
                    self.cancel_dialog(ui);
                    self.toast(ui, "error", &self.lang.text("The component update plan changed. Check again."));
                    return;
                }
                self.start_component_update(ui, wire, &dialog.target, None);
            }
            "component-restart" if dialog.confirm.is_some() && self.snapshot.flag("componentRestartRequired")==Some(true) => {
                let busy=self.snapshot.child("gameOperation").is_some_and(|op|matches!(op.text("status"),Some("preparing"|"running"|"stopping"|"finalizing")))
                    || self.snapshot.child("componentUpdates").is_some_and(|op|op.flag("running")==Some(true))
                    || self.snapshot.items("downloads").iter().any(|d|matches!(d.text("status"),Some("queued"|"running"))) || self.account_busy();
                if busy {self.toast(ui,"info",&self.lang.text_cs("Finish the current launcher operation before restarting.","Před restartem dokonči právě probíhající akci."));}
                else {self.component_restart_requested=true;self.dialog=None;}
                self.paint(ui);
            }
            "component-update-result" if dialog.confirm.is_some() && self.implemented("component-updates-retry") => {
                let Some(item) = self.component_update_retry.clone() else { return };
                let status = self.snapshot.child("componentUpdates");
                let backend=self.component_update_plan.as_ref().is_some_and(|p|p.text("scope")==Some("backend"));
                let stale=if backend {
                    status.and_then(|s|s.child("backend")).is_none_or(|s|
                        s.child("plan").is_none_or(|p|p.text("id")!=Some(dialog.target.as_str()) || snapshot::component_plan_expired(p))
                        || s.child("result").and_then(|r|r.text("planId"))!=Some(dialog.target.as_str()))
                }else{status.is_some_and(|s|s.child("plan").is_some_and(|p|p.text("id")!=Some(dialog.target.as_str())))};
                if self.page != "settings" || !self.companion_note.is_empty() || status.as_ref().is_some_and(|status| {
                    status.flag("running") == Some(true)
                }) || stale {
                    self.cancel_dialog(ui);
                    self.toast(ui, "error", &self.lang.text("The component update plan changed. Check again."));
                    return;
                }
                self.start_component_update(ui, wire, &dialog.target, Some(&item));
            }
            "game-update-confirm" if dialog.confirm.is_some() => {
                let Some((token, scope, opened)) = self.update_confirmation.take() else { return };
                self.dialog = None;
                if !self.can_check_game_update(&dialog.target) || self.update_ui_scope(&dialog.target).as_deref() != Some(scope.as_str())
                    || opened.elapsed().as_secs() >= 120 || !self.implemented("update-installed-game") {
                    self.toast(ui, "error", &self.lang.text("Open a fresh game update preview before confirming."));
                    return;
                }
                match self.send(ui, wire, "update-installed-game", vec![json!(dialog.target), json!(token)], "update-installed-game") {
                    Ok(_) => self.navigate_live(ui, wire, "downloads"),
                    Err(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
                }
            }
            "vc-confirm" => {
                let scope = self.vc_confirmation.take();
                self.dialog = None;
                if !self.can_install_vc(&dialog.target) || scope != Some(self.game_runtime_key(&dialog.target)) {
                    self.toast(ui, "error", &self.lang.text("The game or runtime changed. Open the VC++ action again."));
                    return;
                }
                match self.send(ui, wire, "install-game-vc-runtime", vec![json!(&dialog.target)], &dialog.target) {
                    Ok(_) => self.dialog = Some(DialogState {
                        kind: "vc-running".into(), target: dialog.target, title: self.lang.text("Preparing Microsoft VC++"),
                        detail: self.lang.text("Waiting for Microsoft VC++ preparation…"), cancel: self.lang.text("Cancel"),
                        confirm: None, danger: None, busy: true,
                    }),
                    Err(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
                }
            }
            "cancel-download" => self.submit_download_cancel(ui,wire,false),
            "game-settings" => {
                let Some(draft) = self.game_settings.as_ref().filter(|draft| !draft.title.trim().is_empty()) else { return };
                if draft.cloud_saves_disabled && (draft.runtime!=draft.runtime_at_open || !draft.cloud_saves_disabled_at_open)
                    && !self.game_cloud_disable_supported(&draft.runtime) {
                    if let Some(dialog)=self.dialog.as_mut(){dialog.detail=self.lang.text_cs("This runtime cannot disable cloud saves. Choose a newer runtime or turn off this option.","Tento runtime neumí vypnout cloudové savy. Vyber novější runtime nebo tuto volbu vypni.");}
                    self.paint(ui);return;
                }
                let mut patch = json!({"title": draft.title.trim(), "locale": draft.locale.trim()});
                if draft.runtime != draft.runtime_at_open {
                    if draft.runtime != "default" && !snapshot::runtime_family_installed(&self.snapshot, &draft.runtime) {
                        if let Some(dialog) = self.dialog.as_mut() {
                            dialog.detail = self.lang.text("The selected runtime is no longer available.");
                        }
                        self.paint(ui);
                        return;
                    }
                    patch["runtime"] = json!(draft.runtime);
                }
                if draft.launch_tools != draft.tools_at_open {
                    patch["launchTools"] = draft.launch_tools.patch();
                }
                if draft.cloud_saves_disabled!=draft.cloud_saves_disabled_at_open {
                    patch["cloudSavesDisabled"]=draft.cloud_saves_disabled.into();
                }
                match self.send(ui, wire, "update-game", vec![json!(dialog.target), patch], "game-settings") {
                    Ok(id) => {
                        if let Some(draft) = self.game_settings.as_mut() { draft.save_request = Some(id); }
                        if let Some(dialog) = self.dialog.as_mut() { dialog.busy = true; }
                    }
                    Err(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
                }
            }
            "content-install" => {
                let (game, product) = dialog.target.split_once('|').unwrap_or(("", ""));
                self.dialog = None;
                if self.can_install_content(game, product) {
                    let args = vec![json!(game), json!(product)];
                    match self.send(ui, wire, "install-game-content", args, "install-game-content") {
                        Ok(_) => {
                            self.content = ContentState::default();
                            self.navigate_live(ui, wire, "downloads");
                        }
                        Err(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
                    }
                }
                self.paint(ui);
                return;
            }
            "delete-files-confirm" if self.remove_game_request.is_none() && self.implemented(crate::core::GAME_DELETE_FILES) => {
                let Some((_,review))=self.remove_delete_review.as_ref().filter(|(id,_)|id==&dialog.target) else {return;};
                let method=crate::core::GAME_DELETE_FILES;
                match self.send(ui,wire,method,vec![json!(dialog.target),json!(review)],method) {
                    Ok(id)=>{
                        self.remove_game_request=Some((id,dialog.target));
                        self.remove_delete_review=None;
                        if let Some(dialog)=self.dialog.as_mut(){dialog.busy=true;dialog.confirm=None;}
                    }
                    Err(reason)=>self.toast(ui,"error",&self.lang.text(&reason)),
                }
            }
            "remove" if self.remove_game_request.is_none() => {
                match self.send(ui, wire, "remove-game", vec![json!(dialog.target), json!("library")], "remove-game") {
                    Ok(id) => {
                        self.remove_game_request = Some((id, dialog.target));
                        if let Some(dialog) = self.dialog.as_mut() { dialog.busy = true; }
                    }
                    Err(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
                }
            }
            _ => {}
        }
        self.paint(ui);
    }

    fn picker_navigate(&mut self, ui: &App, wire: &Wire, command: &str) {
        const CANCEL: i32 = 4099;
        const FIRST_OPTION: i32 = 4100;
        let Some(picker) = self.picker.as_ref() else { return };
        let focused = ui.get_picker_focus_id();
        if command == "accept" {
            if focused == CANCEL {
                self.picker = None;
                self.paint(ui);
            } else if let Some((key, _, _)) = focused.checked_sub(FIRST_OPTION)
                .and_then(|index| usize::try_from(index).ok()).and_then(|index| picker.options.get(index)) {
                if !key.starts_with(':') {
                    let key = key.clone();
                    self.picker_pick(ui, wire, &key);
                }
            }
            return;
        }
        let ids: Vec<_> = picker.options.iter().enumerate().filter(|(_, (key, _, _))| !key.starts_with(':'))
            .map(|(i, _)| FIRST_OPTION + i as i32).chain(std::iter::once(CANCEL)).collect();
        let current = ids.iter().position(|id| *id == focused).unwrap_or(0);
        let last = ids.len() - 1;
        let next = match command {
            "previous" => current.saturating_sub(1),
            "next" => (current + 1).min(last),
            "first" => 0,
            "last" => last.saturating_sub(1),
            _ => return,
        };
        ui.set_picker_focus_id(ids[next]);
    }

    fn picker_pick(&mut self, ui: &App, wire: &Wire, key: &str) {
        let Some(picker) = self.picker.clone() else { return };
        self.picker = None;
        match picker.kind.as_str() {
            "diagnostic-game" if self.page == "settings" && picker.options.iter().any(|(id,_,_)| id == key) => {
                self.diagnostics_game = (key != ":none" && snapshot::game(&self.snapshot, key).is_some()).then(|| key.to_owned());
            }
            "social-people-list" if picker.options.iter().any(|(option,_,_)|option==key) => self.pick_people_list(ui, wire, key),
            "party-recipient" if picker.options.iter().any(|(token,_,_)|token==key) => self.choose_party_recipient(ui,key),
            kind if kind.starts_with(runtime_invite_controller::PICKER_PREFIX) => {
                if picker.options.iter().any(|(choice,_,_)|choice==key) {
                    self.stage_runtime_recipient(ui,kind.strip_prefix(runtime_invite_controller::PICKER_PREFIX).unwrap(),key,false);
                }
            }
            kind if kind.starts_with("steam-target:")=>{
                if picker.options.iter().any(|(choice,_,_)|choice==key){if let Some(ticket)=self.take_steam_choice(kind){self.send_steam_choice(ui,wire,ticket,key);}}
            }
            "import-game-source" if self.page == "library" && self.dialog.is_none() && self.can_import_game() => {
                match key {
                    "browse" => {
                        let default = SettingsVm::from_json(&self.snapshot).install_root;
                        self.begin_chooser(ui, ChooserPurpose::ImportGame, Some(&default));
                    }
                    "path" => {
                        self.import_path.clear();
                        self.dialog = Some(DialogState {
                            kind: "import-path".into(), target: String::new(),
                            title: self.lang.t("ui.import_game_692bcb8"),
                            detail: self.lang.text("Enter the absolute path to a game folder inside this isolated profile."),
                            cancel: self.lang.t("ui.cancel_19766ed"), confirm: Some(self.lang.t("ui.import_game_692bcb8")), danger: None, busy: false,
                        });
                    }
                    _ => {}
                }
            }
            "library-access" | "library-play" | "library-sort" => {
                self.change_library_filter(ui, wire, &picker.kind, key);
            }
            "install-library" => {
                if !key.starts_with(':') && picker.options.iter().any(|(id,_,_)|id==key){self.show_install_location(key);}
            }
            "install-package" => {
                if let Some((id, name, _)) = picker.options.iter().find(|(id, _, _)| id == key) {
                    self.show_package_preview(id, name, "Windows.Desktop · MSIXVC");
                }
            }
            "game-locale" => {
                if !key.starts_with(':') && picker.options.iter().any(|(id, _, _)| id == key) {
                    if let Some(draft) = self.game_settings.as_mut().filter(|draft| draft.save_request.is_none()) {
                        draft.locale = key.to_owned();
                        if let Some(dialog) = self.dialog.as_mut() { dialog.detail.clear(); }
                    }
                }
            }
            "game-runtime" => {
                if let Some(draft) = self.game_settings.as_mut().filter(|draft| draft.save_request.is_none()) {
                    if picker.options.iter().any(|(id, _, _)| id == key)
                        && (key == "default" || snapshot::runtime_family_installed(&self.snapshot, key)) {
                        draft.runtime = key.to_owned();
                        if let Some(dialog) = self.dialog.as_mut() { dialog.detail.clear(); }
                    }
                }
            }
            DUAL_SENSE | DUAL_SHOCK_4 if picker.options.iter().any(|(option, _, _)| option == key) => {
                self.select_game_controller_mode(&picker.kind, key);
            }
            "guide-side" if picker.options.iter().any(|(choice, _, _)| choice == key) => {
                self.set_guide_side(ui, key);
            }
            "language" if picker.options.iter().any(|(option,_,_)| option==key) => {
                self.settings.interface_language = key.to_string();
            }
            "interface-scale" if self.page=="settings" && self.supports_setting(crate::core_settings::ui::SCALE)
                && !self.interface_saving() && picker.options.iter().any(|(option,_,_)| option==key) => self.pick_interface_scale(key),
            _ => {}
        }
        self.paint(ui);
    }

    pub(crate) fn game_locale_options(&self)->Vec<(String,String,bool)>{
        self.game_settings.as_ref().map(|draft|snapshot::game_locale_choices(&draft.package_locales,&draft.locale,&self.lang)).unwrap_or_default()
    }
    pub(crate) fn controller_label(&self, key: &str) -> String {
        match key {
            DUAL_SENSE => self.lang.text_cs("DualSense compatibility mode", "Režim kompatibility DualSense"),
            DUAL_SHOCK_4 => self.lang.text_cs("DualShock 4 compatibility mode", "Režim kompatibility DualShock 4"),
            _ => String::new(),
        }
    }
    pub(crate) fn can_acknowledge_cloud_warning(&self) -> bool {
        self.implemented(crate::domain::wire::ACKNOWLEDGE_CLOUD_WARNING)
            && self.companion_note.is_empty()
            && !self.pending_labels.values().any(|label|label=="cloud-warning")
    }

    fn cloud_warning_args(&self)->Option<Vec<Value>> {
        if self.snapshot.flag("cloudSaveWarningAcknowledged")==Some(true){return None;}
        let op=self.snapshot.child("gameOperation").filter(|o|o.text("kind")==Some("launch")
            && matches!(o.text("status"),Some("complete"|"failed"|"cancelled")))?;
        let id=op.text("id").filter(|id|!id.is_empty()&&id.len()<=256)?;
        let warning=op.text("cloudSaveWarning").filter(|s|!s.trim().is_empty()&&s.len()<=2048)?;
        Some(vec![json!(id),json!(warning)])
    }

    fn acknowledge_cloud_warning(&mut self,ui:&App,wire:&Wire,args:Vec<Value>) {
        if let Err(error)=self.send(ui,wire,crate::domain::wire::ACKNOWLEDGE_CLOUD_WARNING,args,"cloud-warning") {
            self.toast(ui,"error",&self.lang.text(&error));
        }
        self.paint(ui);
    }

    fn open_cloud_launch_review(&mut self,ui:&App)->bool {
        if ui.get_shutdown_pending() || self.dialog.is_some() || !self.can_acknowledge_cloud_warning(){return false;}
        let Some(args)=self.cloud_warning_args()else{return false;};
        // The current account may not own or show the previous game's details.
        // Allow an explicit acknowledgement without disclosing that warning.
        self.dialog=Some(DialogState{kind:"cloud-launch-review".into(),target:json!(args).to_string(),
            title:self.lang.text_cs("Previous cloud save warning","Předchozí upozornění na cloudové savy"),
            detail:self.lang.text_cs("Acknowledge the previous warning before starting another game operation, then try again. This does not synchronize or replace any saves.","Před další herní operací potvrď předchozí upozornění a zkus akci znovu. Potvrzení žádné savy nesynchronizuje ani nepřepíše."),
            cancel:self.lang.t("ui.cancel_19766ed"),confirm:Some(self.lang.text_cs("Acknowledge","Potvrdit")),danger:None,busy:false});
        self.paint(ui);
        true
    }

    pub(crate) fn game_controller_options(&self, key: &str) -> Vec<(String, String, bool)> {
        let Some(draft) = self.game_settings.as_ref() else { return Vec::new() };
        let selection = match key {
            DUAL_SENSE => draft.launch_tools.dual_sense,
            DUAL_SHOCK_4 => draft.launch_tools.dual_shock_4,
            _ => return Vec::new(),
        };
        let t = &self.lang;
        ControllerMode::ALL.into_iter().map(|mode| {
            let label = match mode {
                ControllerMode::Inherit => t.text_cs("Use global default", "Převzít globální nastavení"),
                ControllerMode::Enabled => t.text_cs("Enabled", "Zapnuto"),
                ControllerMode::Disabled => t.text_cs("Disabled", "Vypnuto"),
            };
            (mode.key().into(), label, mode == selection)
        }).collect()
    }
    fn select_game_controller_mode(&mut self, kind: &str, key: &str) {
        let Some(mode) = ControllerMode::from_key(key) else { return };
        let Some(draft) = self.game_settings.as_mut().filter(|draft| draft.save_request.is_none()) else { return };
        match kind {
            DUAL_SENSE => draft.launch_tools.dual_sense = mode,
            DUAL_SHOCK_4 => draft.launch_tools.dual_shock_4 = mode,
            _ => return,
        }
        if let Some(dialog) = self.dialog.as_mut() { dialog.detail.clear(); }
    }
    pub(crate) fn game_runtime_uses_import_origin(&self)->bool {
        let Some(settings)=self.snapshot.child("settings")else{return false;};
        let Some(default)=settings.text("defaultRuntimeRoot").filter(|root|Some(*root)==settings.text("runtimeRoot"))else{return false;};
        let Some(id)=self.dialog.as_ref().filter(|dialog|dialog.kind=="game-settings").map(|dialog|dialog.target.as_str())else{return false;};
        self.snapshot.items("games").iter().find(|game|game.text("id")==Some(id))
            .and_then(|game|game.child("importedRuntimeContext")?.text("runtimeRoot"))
            .is_some_and(|root|root!=default)
    }
    pub(crate) fn game_runtime_options(&self)->Vec<(String,String,bool)>{
        let Some(draft)=self.game_settings.as_ref()else{return Vec::new()};
        if self.game_runtime_uses_import_origin() { return Vec::new(); }
        let mut options=vec![("default".into(),self.lang.t("runtime.family_standard_default"),draft.runtime=="default")];
        if snapshot::runtime_family_installed(&self.snapshot,"nexus-cachyos"){options.push(("nexus-cachyos".into(),"CachyOS".into(),draft.runtime=="nexus-cachyos"));}
        if draft.runtime=="nexus"&&snapshot::runtime_family_installed(&self.snapshot,"nexus"){options.push(("nexus".into(),"Standard".into(),true));}options
    }
    fn game_setting_key_for_label(&self,kind:&str,label:&str)->Option<String>{
        if self.game_settings.as_ref().is_none_or(|draft|draft.save_request.is_some()||kind=="game-locale"&&draft.locale_loading())||kind=="game-runtime"&&self.runtime_choices_loading(){return None;}
        let options=match kind{"game-locale"=>self.game_locale_options(),"game-runtime"=>self.game_runtime_options(),_=>return None};
        options.into_iter().find(|(key,text,_)|!key.starts_with(':')&&text==label).map(|(key,_,_)|key)
    }
    fn select_game_setting_label(&mut self,ui:&App,kind:&str,label:&str){
        let Some(key)=self.game_setting_key_for_label(kind,label)else{return;};
        if let Some(draft)=self.game_settings.as_mut(){if kind=="game-locale"{draft.locale=key;}else{draft.runtime=key;}}
        if let Some(dialog)=self.dialog.as_mut(){dialog.detail.clear();}self.paint(ui);
    }
    fn open_game_locale_picker(&mut self, ui: &App) {
        let Some(_draft) = self.game_settings.as_ref().filter(|draft| draft.save_request.is_none() && draft.locale_request.is_none()) else { return };
        self.picker = Some(PickerState { kind: "game-locale".into(), title: self.lang.t("ui.game_language_2334975"), options: self.game_locale_options() });self.paint(ui);
    }
    fn open_game_runtime_picker(&mut self, ui: &App) {
        let Some(_draft) = self.game_settings.as_ref().filter(|draft| draft.save_request.is_none()) else { return };
        if self.runtime_choices_loading() || self.game_runtime_uses_import_origin() { return; }
        self.picker = Some(PickerState { kind: "game-runtime".into(), title: self.lang.t("runtime.game_runtime"), options:self.game_runtime_options() });self.paint(ui);
    }

    pub(crate) fn interface_language_options(&self)->Vec<(String,String,bool)> {
        std::iter::once("system").chain(crate::i18n::interface_languages()).map(|language|{
            let label=if language=="system"{self.lang.t("settings.system_language")}else{crate::domain::json::language_display_name(language)};
            (language.to_owned(),label,language==self.settings.interface_language)
        }).collect()
    }
    pub(crate) fn interface_scale_options(&self) -> Vec<(String,String,bool)> {
        crate::core_settings::ui::SCALES.iter().map(|&percent| {
            let label=if percent==0 {self.lang.t("settings.system_language")} else {format!("{percent}%")};
            (percent.to_string(),label,self.settings.interface_scale==percent)
        }).collect()
    }
    fn pick_interface_scale(&mut self, key: &str) {
        if let Some(percent)=key.parse().ok().and_then(crate::core_settings::ui::scale) {self.settings.interface_scale=percent;}
    }
    fn open_language_picker(&mut self, ui: &App) {
        let options = self.interface_language_options();
        self.picker = Some(PickerState { kind: "language".into(), title: self.lang.t("settings.interface_language"), options });
        self.paint(ui);
    }

    pub(crate) fn library_filter_options(&self,kind:&str)->(String,Vec<(String,String,bool)>) {
        let t = self.lang.clone();
        let (title, options) = match kind {
            "library-access" => (
                t.t("ui.access_ec5ba0a"),
                vec![("all", t.t("ui.all_games_cf2bf15")), ("owned", t.t("ui.owned_17b760c")), ("gamepass", t.t("ui.in_game_pass_69c8edf")), ("other", t.t("ui.other_access_542b2ae"))],
            ),
            "library-play" => (
                t.t("ui.play_state_6f423d1"),
                vec![("all", t.t("ui.all_states_f189411")), ("installed", t.t("ui.installed_f8b32f4")), ("installable", t.t("ui.ready_to_install_bda18b9"))],
            ),
            _ => (
                t.t("ui.sort_bec6903"),
                vec![("default", t.t("ui.default_order_f44484d")), ("recent-gamepass", t.t("ui.recently_added_to_game_pass_0c69d8c"))],
            ),
        };
        let current = match kind {
            "library-access" => self.library.kind.clone(),
            "library-play" => self.library.play_state.clone(),
            _ => self.library.sort.clone().unwrap_or_else(|| "default".into()),
        };
        (title,options.into_iter().map(|(key,label)|(key.to_string(),label,key==current)).collect())
    }
    fn open_library_picker(&mut self,ui:&App,kind:&str){
        let (title,options)=self.library_filter_options(kind);
        self.picker=Some(PickerState{kind:kind.into(),title,options});
        self.paint(ui);
    }

    // ------------------------------------------------------------- accessors

    /// Whether a controller text-entry session currently owns input. The Steam
    /// keyboard is opened for these sessions only; the pad is gated meanwhile.
    pub fn text_entry_active(&self, ui: &App) -> bool {
        ui.get_text_entry_active()
    }

    pub fn can_import_game(&self) -> bool {
        self.companion_note.is_empty() && self.implemented("import-game") && self.pending_chooser.is_none()
            && !self.pending.values().any(|method| method == "import-game")
    }

    pub fn import_path_valid(&self) -> bool {
        self.page == "library" && self.can_import_game() && crate::platform::chooser::valid_path(&self.import_path)
    }

    pub fn diagnostic_editor_visible(&self)->bool{self.diagnostic_preview().is_some()}
    pub fn diagnostic_report_content_valid(&self)->bool{self.diagnostic_editor_visible()&&self.dialog.as_ref().is_some_and(|d|crate::core_diagnostics::valid_report_content(&d.detail))}
    fn diagnostic_preview(&self)->Option<(String,String,String)>{
        let dialog=self.dialog.as_ref().filter(|d|d.kind=="diagnostic-report")?;
        self.diagnostic_export.as_ref().filter(|(target,_,_)|target==&dialog.target).cloned()
    }

    fn take_diagnostic_selection(&mut self,id:u64)->Option<(String,String,String)>{
        if self.diagnostic_chooser.as_ref()?.0!=id{return None;}
        let (_,target,token)=self.diagnostic_chooser.take()?;
        self.diagnostic_preview().filter(|(current,reviewed,_)|current==&target&&reviewed==&token)
    }

    fn begin_chooser(&mut self, ui: &App, purpose: ChooserPurpose, default: Option<&str>) {
        use crate::platform::chooser::{valid_path, Kind};
        if self.pending_chooser.is_some() {
            return;
        }
        let kind = match purpose{ChooserPurpose::WinePath=>Kind::File,ChooserPurpose::DiagnosticReport=>Kind::Save,_=>Kind::Directory};
        let preview=if purpose==ChooserPurpose::DiagnosticReport{let Some(preview)=self.diagnostic_preview()else{return;};Some(preview)}else{None};
        let name=preview.as_ref().map(|(_,_,name)|name.as_str());
        // A partial/relative draft must not prevent opening the chooser. A
        // file draft contributes its parent folder rather than the file itself.
        let default = default.filter(|path| valid_path(path));
        let default = if kind == Kind::File {
            default.and_then(|path| std::path::Path::new(path).parent()?.to_str())
        } else {
            default
        };
        match crate::platform::request_chooser(kind, default, name) {
            Ok(id) => {self.pending_chooser = Some((id, purpose));self.diagnostic_chooser=preview.map(|(target,token,_)|(id,target,token));},
            Err(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
        }
    }

    pub fn chooser_result(&mut self, ui: &App, wire: &Wire, id: u64, outcome: crate::platform::chooser::Outcome, connected: bool) {
        use crate::platform::chooser::Outcome;
        let Some((pending, purpose)) = self.pending_chooser else { return };
        if pending != id {
            return;
        }
        self.pending_chooser = None;
        if purpose==ChooserPurpose::WizardInstallRoot && !self.wizard_active() {self.paint(ui);return;}
        if matches!(purpose,ChooserPurpose::NativeRuntimeRoot|ChooserPurpose::RuntimeImportStandard|ChooserPurpose::RuntimeImportCachyos){
            let expected=self.runtime_chooser.as_ref().filter(|(owner,_,_)|*owner==id).map(|(_,family,_)|family.clone());
            let Some((family,root))=self.take_runtime_selection(id)else{if expected.as_deref().is_some_and(|family|self.dialog.as_ref().is_some_and(|d|d.kind=="runtime-folder-pick"&&d.target==family)){self.dialog=None;}self.paint(ui);return;};
            match outcome{
                Outcome::Selected(path) if connected&&self.companion_note.is_empty()=>{
                    if family=="root"{match self.send(ui,wire,"update-settings",vec![json!({"runtimeRoot":path})],"runtime-root"){Ok(request)=>{if let Some(d)=self.dialog.as_mut(){d.kind="runtime-root-saving".into();d.target=request;d.detail=self.lang.text("Saving the selected runtime folder. No runtime has been installed.");}},Err(e)=>{self.dialog=None;self.toast(ui,"error",&self.lang.text(&e));}}}
                    else if let Some(root)=root{self.runtime_import_choice=Some((family.clone(),path.clone(),root));self.dialog=Some(DialogState{kind:"runtime-import-confirm".into(),target:family.clone(),title:self.lang.text("Import local runtime"),detail:format!("{}\n\n{}\n\n{}",if family=="nexus-cachyos"{"CachyOS"}else{"Standard"},path,self.lang.text("Only a local diagnostic, non-promotable build output is accepted. This explicitly selects a verified release for this family, not another family. Games, prefixes, saves and global runtime selection stay in place.")),cancel:self.lang.t("ui.cancel_2ce02b7"),confirm:Some(self.lang.text("Import")),danger:None,busy:false});}
                },Outcome::Cancelled=>self.dialog=None,Outcome::NoSelection=>{self.dialog=None;self.toast(ui,"info",&self.lang.text("No runtime folder was selected."));},Outcome::Failed(e)=>{self.dialog=None;self.toast(ui,"error",&self.lang.text(&e));},Outcome::Selected(_)=>{self.dialog=None;self.toast(ui,"error",&self.lang.text("The launcher companion is not connected."));}
            }self.paint(ui);return;
        }
        if purpose==ChooserPurpose::DiagnosticReport{
            let Some((target,token,_))=self.take_diagnostic_selection(id).filter(|_|self.dialog.as_ref().is_some_and(|d|d.busy))else{return;};
            let mut waiting=false;
            match outcome{
                Outcome::Selected(path) if connected&&self.companion_note.is_empty()&&self.implemented("save-diagnostic-report")=>{
                    let Some(content)=self.dialog.as_ref().filter(|d|d.kind=="diagnostic-report"&&d.target==target&&crate::core_diagnostics::valid_report_content(&d.detail)).map(|d|d.detail.clone())else{self.paint(ui);return;};
                    match self.send(ui,wire,"save-diagnostic-report",vec![json!(token),json!(path),json!(content)],&target){
                        Ok(_)=>waiting=true,Err(reason)=>self.toast(ui,"error",&self.lang.text(&reason)),
                    }
                },
                Outcome::Selected(_)=>self.toast(ui,"error",&self.lang.text("The launcher companion is not connected.")),
                Outcome::Cancelled=>(),
                Outcome::NoSelection=>self.toast(ui,"info",&self.lang.text("No file was selected. The report was not saved.")),
                Outcome::Failed(reason)=>self.toast(ui,"error",&self.lang.text(&reason)),
            }
            if !waiting{if let Some(dialog)=self.dialog.as_mut().filter(|d|d.kind=="diagnostic-report"&&d.target==target){dialog.busy=false;}}
            self.paint(ui);return;
        }
        match outcome {
            Outcome::Selected(path) => {
                // Settings picks edit the draft only. Explicit imports pass a
                // single absolute path to the Core, which applies its own guards.
                let action = match purpose {
                    ChooserPurpose::AddGameLibrary => Some(("add-game-library", "add-game-library", path)),
                    ChooserPurpose::InstallRoot|ChooserPurpose::WizardInstallRoot => { self.settings.install_root = path; None }
                    ChooserPurpose::RuntimeRoot => { self.settings.runtime_root = path; None }
                    ChooserPurpose::WinePath => { self.settings.wine_path = path; None }
                    ChooserPurpose::ImportGame => Some(("import-game", "import-game", path)),
                    ChooserPurpose::ImportBackend => Some(("backend-import", "backend-import-pick", path)),
                    ChooserPurpose::DiagnosticReport => unreachable!("handled as a correlated report selection"),
                    ChooserPurpose::NativeRuntimeRoot|ChooserPurpose::RuntimeImportStandard|ChooserPurpose::RuntimeImportCachyos=>unreachable!("handled as a correlated runtime selection"),
                };
                if let Some((method, label, path)) = action {
                    if connected {
                        if let Err(reason) = self.send(ui, wire, method, vec![json!(path)], label) {
                            self.toast(ui, "error", &self.lang.text(&reason));
                        }
                    } else {
                        self.toast(ui, "error", &self.lang.text("The launcher companion is not connected."));
                    }
                }
            }
            Outcome::Cancelled => {}
            Outcome::NoSelection if purpose == ChooserPurpose::ImportGame => self.toast(ui, "info", &self.lang.text("No folder was selected.")),
            Outcome::NoSelection => self.toast(ui, "info", &self.lang.text("No selection was returned by the file dialog.")),
            Outcome::Failed(reason) => self.toast(ui, "error", &self.lang.text(&reason)),
        }
        self.paint(ui);
    }

    /// Records the real tray capability (published only when a watcher exists).
    pub fn set_tray_capability(&mut self, capability: crate::platform::tray::TrayCapability) {
        self.tray_capability = capability;
    }

    /// Records the real pad capability for honest UI reporting.
    pub fn set_pad_capability(&mut self, capability: crate::platform::pad::PadCapability) {
        self.pad_capability = capability;
    }

    pub fn pad_capability(&self) -> &crate::platform::pad::PadCapability {
        &self.pad_capability
    }

    /// Queues one control's geometry (called from the UI on layout change).
    pub fn publish_geometry(&mut self, rect: FocusRectDto) {
        if rect.generation<0||rect.generation as u64!=self.paint_generation||!self.input_allows(rect.id){return;}
        self.geometry.publish(crate::focus::FocusRect {
            id: rect.id,
            layer: rect.layer,
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
            enabled: rect.enabled,
        });
    }

    /// Flushes the queued geometry. Called by the host AFTER paint, outside any
    /// paint borrow, so geometry never re-enters a borrowed controller.
    pub fn flush_geometry(&mut self) {
        let generation = self.paint_generation;
        let mut registry = std::mem::take(&mut self.registry);
        self.geometry.flush(&mut registry, generation);
        self.registry = registry;
        self.settle_focus();
    }

    pub fn set_scroll(&mut self, scroll_y: f32, viewport_height: f32, scroll_height: f32) {
        self.registry.set_scroll(scroll_y, viewport_height);
        self.scroll_y = self.registry.scroll_y();
        self.viewport_height = viewport_height;
        self.scroll_height = scroll_height;
    }

    /// Applies one decoded pad action to the real UI target (not just a ring).
    /// A/B map onto the same semantic intents a pointer uses, so activation is
    /// identical for both input methods.
    pub fn pad_action(&mut self, ui: &App, wire: &Wire, action: crate::input::PadAction)->Option<UiInput> {
        use crate::input::{Direction, PadAction};
        use slint::ComponentHandle;
        self.switch_input_scope(self.current_input_scope(ui));self.settle_focus();
        if self.focus_scope.starts_with("unported:")&&!matches!(action,PadAction::Back|PadAction::Social){let text=self.lang.text("Controller navigation in this panel is not available yet. Use pointer or keyboard, or press Back.");self.toast(ui,"info",&text);return None;}
        // A modal picker owns pad navigation. Its ordered rows include offscreen
        // entries, unlike spatial navigation over the page's visible controls.
        if self.picker.is_some() {
            match action {
                PadAction::Direction(Direction::Up) => self.picker_navigate(ui, wire, "previous"),
                PadAction::Direction(Direction::Down) => self.picker_navigate(ui, wire, "next"),
                PadAction::Accept => self.picker_navigate(ui, wire, "accept"),
                PadAction::Back => self.back(ui, wire),
                _ => {}
            }
            return None;
        }
        match action {
            PadAction::Direction(direction) => {
                if self.return_to_chats_tab(ui,direction) {return None;}
                let old=self.focused;
                let before=self.registry.rect(old);
                if let Some(id) = self.navigate_focus(direction) {
                    if let Some(page)=self.pad_sidebar_page(ui,old,id,direction){
                        self.navigate_live(ui,wire,&page);
                        self.focused=id;
                        self.focus_reveal_pending=false;
                        ui.global::<crate::generated::Focus>().set_focused(id);
                        return None;
                    }
                    { use slint::ComponentHandle as _; ui.global::<crate::generated::Focus>() }.set_focused(id);
                    if let(Some(from),Some(to))=(before,self.registry.rect(id)){return Some(UiInput::Reveal(from,to));}
                } else if direction==Direction::Down && self.pad_mode && self.can_scroll_for_more(){return Some(UiInput::Scroll(150.));}
            }
            PadAction::Accept => return self.registry.rect(self.focused).filter(|_|self.input_allows(self.focused)).map(|_|UiInput::Activate(self.focused,self.paint_generation)),
            PadAction::Back => self.back(ui, wire),
            // Focus the real editor before the host asks that field to
            // confirm the explicit gamepad keyboard gesture.
            PadAction::Search=>{if self.input_allows(1010)&&self.registry.rect(1010).is_some(){self.focused=1010;ui.global::<crate::generated::Focus>().set_focused(1010);return Some(UiInput::Activate(1010,self.paint_generation));}}
            PadAction::Social if self.focus_scope.starts_with("page:")||self.focus_scope.starts_with("social:") => {
                self.toggle_social(ui,wire,self.has_snapshot&&self.companion_note.is_empty());
            }
            PadAction::Options => self.open_focused_menu(ui),
            PadAction::PreviousPage | PadAction::NextPage if self.focus_scope.starts_with("page:") => {
                let pages = ["home", "library", "store"];
                let current = pages.iter().position(|page| *page == self.page).unwrap_or(0) as i32;
                let delta = if action == PadAction::NextPage { 1 } else { -1 };
                let next = pages[((current + delta).rem_euclid(pages.len() as i32)) as usize];
                self.navigate_live(ui, wire, next);
            }
            PadAction::Social|PadAction::PreviousPage|PadAction::NextPage=>(),
        }
        None
    }

    /// B: topmost layer first (picker → menu → dialog → detail/search → page).
    fn back(&mut self,ui:&App,_wire:&Wire){
        use slint::ComponentHandle;
        if self.picker.is_some(){self.picker=None;}
        else if ui.get_install_content_open() && ui.get_install_location_step() && ui.get_install_library_dropdown_open(){
            ui.set_install_library_dropdown_open(false);
            self.focus_moved(ui,8821);
            return;
        }
        else if self.dialog.is_some(){self.cancel_dialog(ui);return;}
        else if self.menu.is_some()||self.manage_menu_open{self.menu=None;self.manage_menu_open=false;}
        else if self.gallery.is_some(){self.gallery=None;}
        else if self.detail.achievements_open{self.detail.achievements_open=false;self.detail.achievements_revealed.clear();}
        else if self.content.open{if self.content.pending.is_some(){return;}self.content=ContentState::default();}
        else if self.notifications_open{self.notifications_open=false;}
        else if self.social_open{if ui.get_social_in_detail(){self.social_step_back(ui);return;}self.expanded_profile=false;self.social_open=false;}
        else if self.search_open||!self.search.is_empty()||ui.get_editing_search(){
            self.search.clear();self.search_open=false;self.global_suggestions=None;
            self.global_suggest_after=None;self.global_suggest_request=None;
            self.text_entry_active=false;ui.global::<crate::generated::Focus>().set_text_entry(false);
            ui.invoke_focus_navigation();
            self.restore_search_origin();
        }
        else if self.detail.open{self.detail.close();}
        else if self.page!="home"{self.page="home".into();}
        self.paint(ui);
    }

    /// Directional move over the live registry (real beam + adjacent row).
    pub fn navigate_focus(&mut self,direction:crate::input::Direction)->Option<i32>{self.move_input_focus(direction)}

    /// Scrolls the page so the focused control is fully visible.
    fn reveal_focused(&mut self) {
        // Reserve the hint bar when pad navigation is active (controls.css).
        let inset = if self.pad_mode { 56.0 } else { 10.0 };
        let target = self.registry.reveal(self.focused, inset);
        self.scroll_y = target;
    }

    pub fn has_snapshot(&self) -> bool {
        self.has_snapshot
    }

    pub fn snapshot(&self) -> &Json {
        &self.snapshot
    }

    pub fn lang(&self) -> &Lang {
        &self.lang
    }

    /// `ui(key)` for the active language.
    pub fn t(&self, key: &str) -> String {
        self.lang.t(key)
    }

    pub fn t_values(&self, key: &str, values: &[(&str, &str)]) -> String {
        self.lang.t_values(key, values)
    }

    pub fn images(&mut self) -> &mut crate::images::Artwork {
        &mut self.images
    }

    /// Image for a real artwork URL, decoded once. A URL that is not decoded
    /// yet returns None and is fetched in the background, so the control shows
    /// its placeholder until the actual texture arrives.
    pub fn art(&mut self, url: Option<&str>) -> Option<slint::Image> {
        let url = url.filter(|value| !value.is_empty())?;
        self.images.request(url)
    }

    pub fn images_ready_count(&self) -> usize {
        self.images.ready_count()
    }

    /// Drains finished artwork textures. Called once per UI frame.
    pub fn poll_artwork(&mut self, ui: &App) {
        let changed = self.images.poll();
        let before_count = self.images.ready_count();
        if before_count != self.artwork_ready && self.paint_count < 4 {
            self.paint_count += 1;
            eprintln!("[nexus-artwork] ready {} -> repaint", before_count);
        }
        self.artwork_ready = before_count;
        if changed {
            self.paint_artwork(ui);
        }
    }

    /// Repaints once when the artwork cache gained a texture.
    pub fn repaint_if_artwork_changed(&mut self, ui: &App) {
        if self.images.ready_count() != self.artwork_ready {
            self.artwork_ready = self.images.ready_count();
            self.paint_artwork(ui);
        }
    }

    /// Texture for a real artwork URL: returns the decoded image when ready and
    /// otherwise queues a bounded background fetch. Paints call this for every
    /// visible artwork, so a newly visible page always requests its art.
    pub(crate) fn peek_avatar(&mut self,url:Option<&str>)->Option<slint::Image>{
        let url=url.filter(|value|!value.is_empty())?;self.peek_art(Some(&format!("nexus-avatar:{url}")))
    }
    pub(crate) fn shelf_art(&mut self,shelf:usize,index:usize,url:Option<&str>)->Option<slint::Image> {
        let (first,cols)=self.shelf_windows[shelf];
        if !(first.saturating_sub(1)..first.saturating_add(cols+2)).contains(&index){return None;}
        let url=url.filter(|s|!s.is_empty())?;
        self.images.request_shelf(&format!("nexus-thumb:{url}"))
    }
    pub fn peek_art(&mut self,url:Option<&str>)->Option<slint::Image>{
        let url=url.filter(|value|!value.is_empty())?;self.images.request(&format!("nexus-thumb:{url}"))
    }
    pub fn peek_hero(&mut self,url:Option<&str>)->Option<slint::Image>{self.art(url)}
    pub fn peek_blur(&mut self,url:Option<&str>)->Option<slint::Image>{let url=url.filter(|u|!u.is_empty())?;self.images.request(&format!("nexus-blur:{url}"))}

    // ---------------------------------------------------------- focus/keyboard

    pub fn focus_moved(&mut self,ui:&App,id:i32){if self.input_allows(id){self.focused=id;self.remember_page_focus();use slint::ComponentHandle;ui.global::<crate::generated::Focus>().set_focused(id);}}

    pub fn key(&mut self,ui:&App,wire:&Wire,text:&str,control:bool,shift:bool,alt:bool,meta:bool)->Option<UiInput>{self.keyboard_input(ui,wire,text,control,shift,alt,meta)}

    pub fn text_edited(&mut self, _ui: &App, _id: i32, _text: &str) {}

    // ----------------------------------------------------------------- paint

    pub fn paint(&mut self, ui: &App) {
        self.paint_with_focus(ui, true);
    }

    pub(crate) fn paint_artwork(&mut self, ui: &App) {
        // Artwork completions arrive just before the host flushes focus
        // geometry and polls the pad. Don't invalidate the install modal's
        // unchanged targets every frame while background textures stream in.
        let install_dialog = self.dialog.as_ref().is_some_and(|d|
            matches!(d.kind.as_str(), "package-checking" | "package-content" | "package-location"));
        let refresh_focus = !(install_dialog && self.focus_scope.starts_with("dialog:package-")
            && self.current_input_scope(ui)==self.focus_scope);
        self.paint_with_focus(ui, refresh_focus);
    }

    fn paint_with_focus(&mut self, ui: &App, refresh_focus: bool) {
        self.sync_people_scope();
        self.sync_party_recipients();
        self.sync_social_menu_items(ui);
        self.sync_relationship_scope();
        self.sync_pop_chats();
        self.notifications.sync(&self.snapshot);
        use slint::ComponentHandle;
        crate::ui::paint::paint(self, ui);
        if refresh_focus {
            self.prepare_input_frame(ui);
            self.finish_input_frame(ui);
        }
    }
}

#[cfg(test)]
mod vc_operation_tests {
    use super::*;
    #[test]
    fn vc_cancel_only_targets_its_owned_pending_request(){
        let mut ctrl=Controller::new(Lang::new("en"));
        ctrl.dialog=Some(DialogState{kind:"vc-running".into(),target:"fixture-game".into(),title:String::new(),detail:String::new(),cancel:"Cancel".into(),confirm:None,danger:None,busy:true});
        let op=|game:&str,request:&str,status:&str|Json::from_value(&json!({"gameOperation":{"kind":"vc-runtime","gameId":game,"requestId":request,"status":status}}));
        ctrl.snapshot=op("fixture-game","own","preparing");assert!(!ctrl.can_cancel_vc());
        ctrl.pending.insert("own".into(),"install-game-vc-runtime".into());assert!(ctrl.can_cancel_vc());
        ctrl.snapshot=op("other-game","own","preparing");assert!(!ctrl.can_cancel_vc());
        ctrl.snapshot=op("fixture-game","foreign","preparing");assert!(!ctrl.can_cancel_vc());
        ctrl.snapshot=op("fixture-game","own","stopping");assert!(!ctrl.can_cancel_vc());
        ctrl.snapshot=op("fixture-game","own","running");assert!(ctrl.can_cancel_vc());
        ctrl.pending.insert("stop".into(),"cancel-game".into());assert!(!ctrl.can_cancel_vc());
    }
}

#[cfg(test)]
mod diagnostic_preview_tests{
    use super::*;
    #[test]
    fn diagnostics_preview_never_uses_another_dialogs_export_token(){
        let mut ctrl=Controller::new(Lang::new("en"));
        ctrl.diagnostic_export=Some(("own".into(),"reviewed-token".into(),"nexus-diagnostics-fixture.txt".into()));
        assert!(ctrl.diagnostic_preview().is_none());
        ctrl.dialog=Some(DialogState{kind:"diagnostic-report".into(),target:"foreign".into(),title:String::new(),detail:String::new(),cancel:"Close".into(),confirm:Some("Save".into()),danger:None,busy:false});
        assert!(ctrl.diagnostic_preview().is_none());
        ctrl.dialog.as_mut().unwrap().target="own".into();assert_eq!(ctrl.diagnostic_preview().unwrap().1,"reviewed-token");
        ctrl.dialog.as_mut().unwrap().kind="other-dialog".into();assert!(ctrl.diagnostic_preview().is_none());
    }
}

#[cfg(test)]
mod diagnostic_selection_tests{
    use super::*;
    #[test]
    fn diagnostics_pending_picker_cannot_consume_other_previews_or_replay_selection(){
        let mut ctrl=Controller::new(Lang::new("en"));
        ctrl.dialog=Some(DialogState{kind:"diagnostic-report".into(),target:"own".into(),title:String::new(),detail:String::new(),cancel:"Close".into(),confirm:Some("Save".into()),danger:None,busy:true});
        ctrl.diagnostic_export=Some(("own".into(),"reviewed-A".into(),"nexus-diagnostics-A.txt".into()));
        ctrl.diagnostic_chooser=Some((7,"own".into(),"reviewed-A".into()));
        assert!(ctrl.take_diagnostic_selection(8).is_none());assert!(ctrl.diagnostic_chooser.is_some());
        assert_eq!(ctrl.take_diagnostic_selection(7).unwrap().1,"reviewed-A");assert!(ctrl.take_diagnostic_selection(7).is_none());
        ctrl.diagnostic_chooser=Some((9,"own".into(),"reviewed-A".into()));
        ctrl.diagnostic_export=Some(("own".into(),"reviewed-B".into(),"nexus-diagnostics-B.txt".into()));
        assert!(ctrl.take_diagnostic_selection(9).is_none());assert!(ctrl.diagnostic_chooser.is_none());assert_eq!(ctrl.diagnostic_preview().unwrap().1,"reviewed-B");
    }
}

#[cfg(test)]
mod steam_chooser_tests{
    use super::*;
    #[test]
    fn steam_picker_does_not_consume_a_replacement_ticket_or_replay_a_selection(){
        let mut ctrl=Controller::new(Lang::new("en"));ctrl.steam_choice=Some(("current".into(),"ticket".into()));assert!(ctrl.take_steam_choice("steam-target:foreign").is_none());assert!(ctrl.steam_choice.is_some());assert_eq!(ctrl.take_steam_choice("steam-target:current").as_deref(),Some("ticket"));assert!(ctrl.take_steam_choice("steam-target:current").is_none());
    }
    #[test]
    fn steam_choices_reject_duplicate_destinations_and_unconfirmed_success_values(){
        let option=json!({"ticket":"aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa","choices":[{"key":"live","label":"Active Steam account"}]});assert!(Controller::steam_options(&option).is_some());let mut duplicate=option.clone();duplicate["choices"].as_array_mut().unwrap().push(option["choices"][0].clone());assert!(Controller::steam_options(&duplicate).is_none());assert!(Controller::steam_uri_valid(&json!(crate::steam_shortcuts::uri(0x80000001))));for value in [json!(true),json!("steam://rungameid/0"),json!("https://example.invalid"),Value::Null]{assert!(!Controller::steam_uri_valid(&value));}
    }
}

#[cfg(test)]
mod launcher_steam_settings_tests{
    use super::*;
    #[test]
    fn launcher_steam_setting_requires_current_settings_route_capabilities_and_idle_dialog(){
        let mut ctrl=Controller::new(Lang::new("en"));ctrl.has_snapshot=true;ctrl.companion_note.clear();ctrl.implemented=vec!["prepare-steam-shortcut".into(),"add-to-steam".into()];assert!(!ctrl.launcher_steam_available());ctrl.page="settings".into();assert!(ctrl.launcher_steam_available());ctrl.pending.insert("own".into(),"prepare-steam-shortcut".into());assert!(!ctrl.launcher_steam_available());ctrl.pending.clear();ctrl.picker=Some(PickerState{kind:"other".into(),title:String::new(),options:Vec::new()});assert!(!ctrl.launcher_steam_available());ctrl.picker=None;ctrl.implemented.clear();assert!(!ctrl.launcher_steam_available());
    }
}

#[cfg(test)]
mod runtime_import_ui_tests{
 use super::*;
 fn controller()->Controller{let mut c=Controller::new(Lang::new("en"));c.page="settings".into();c.has_snapshot=true;c.companion_note.clear();c.implemented=vec!["runtime-family-import".into(),"cancel-runtime-family-import".into(),"update-settings".into(),"runtime-families".into()];c.snapshot=Json::from_value(&json!({"settings":{},"editableSettings":["runtimeRoot"],"games":[]}));c}
 #[test]
 fn native_channel_gate_allows_only_known_extensions_and_real_import(){for name in ["runtime-family-import","cancel-runtime-family-import","prepare-steam-shortcut","cancel-steam-shortcut"]{assert!(Controller::known_channel(name),"{name}");}assert!(!Controller::known_channel("arbitrary-native-method"));for name in ["runtime-family-import","component-updates-apply","component-updates-retry"]{assert!(crate::core_vc_runtime::blocks_mutation(name));}assert!(!crate::core_vc_runtime::blocks_mutation("component-updates-plan"));}
 #[test]
 fn runtime_import_controls_require_root_and_preserve_late_chooser_scope(){let mut c=controller();assert!(c.can_choose_runtime_root());assert!(!c.can_import_runtime());c.snapshot.set("settings",Some(Json::from_value(&json!({"runtimeRoot":"/fixture/runtimes"}))));assert!(c.can_import_runtime());c.runtime_chooser=Some((7,"nexus".into(),Some("/fixture/runtimes".into())));c.dialog=Some(DialogState{kind:"runtime-folder-pick".into(),target:"nexus".into(),title:String::new(),detail:String::new(),cancel:String::new(),confirm:None,danger:None,busy:true});assert!(c.take_runtime_selection(6).is_none());assert!(c.runtime_chooser.is_some());c.snapshot.set("settings",Some(Json::from_value(&json!({"runtimeRoot":"/fixture/changed"}))));assert!(c.take_runtime_selection(7).is_none());assert!(c.runtime_chooser.is_none());c.dialog=None;c.page="home".into();assert!(!c.can_import_runtime());}
 #[test]
 fn runtime_import_success_requires_confirmed_commit_expected_family_and_build(){let result=json!({"family":"nexus","success":true,"committed":true,"durability":"confirmed","buildId":"a".repeat(64)});assert!(Controller::runtime_import_result_valid(&result,"nexus"));assert!(!Controller::runtime_import_result_valid(&result,"nexus-cachyos"));for (key,value) in [("committed",json!(false)),("committed",Value::Null),("durability",json!("unconfirmed")),("buildId",json!("unknown"))]{let mut bad=result.clone();bad[key]=value;assert!(!Controller::runtime_import_result_valid(&bad,"nexus"));}}
}

#[cfg(test)]mod reviewed_report_content_tests{use super::*;
 #[test]fn edited_draft_requires_current_preview_and_valid_bounded_content(){let mut c=Controller::new(crate::i18n::Lang::new("en"));c.dialog=Some(DialogState{kind:"diagnostic-report".into(),target:"own".into(),title:String::new(),detail:"reviewed".into(),cancel:"Close".into(),confirm:Some("Save".into()),danger:None,busy:false});assert!(!c.diagnostic_editor_visible());c.diagnostic_export=Some(("own".into(),"reviewed-token".into(),"nexus-diagnostics-fixture.txt".into()));assert!(c.diagnostic_editor_visible()&&c.diagnostic_report_content_valid());c.dialog.as_mut().unwrap().detail=" \n".into();assert!(!c.diagnostic_report_content_valid());c.dialog.as_mut().unwrap().detail="bad\0text".into();assert!(!c.diagnostic_report_content_valid());c.dialog.as_mut().unwrap().detail="x".repeat(crate::core_diagnostics::REPORT_LIMIT+1);assert!(!c.diagnostic_report_content_valid());c.dialog.as_mut().unwrap().detail="reviewed".into();c.dialog.as_mut().unwrap().target="foreign".into();assert!(!c.diagnostic_editor_visible());}
}

#[cfg(test)]mod runtime_feedback_tests{
 use super::*;
 #[test]fn automatic_runtime_cleanup_notice_is_only_for_an_updated_runtime_with_a_known_blocker(){
  let c=Controller::new(Lang::new("en"));
  let report=|outcome,status|json!({"items":[{"id":"runtime-nexus","outcome":outcome,"oldRuntimeCleanup":status}]});
  for (outcome,status) in [("updated",Value::Null),("updated",json!("bad fixture")),("failed-before-commit",json!("referenced"))] {
      assert!(!c.component_update_result(None,&report(outcome,status)).contains("was kept because"));
  }
  let detail=c.component_update_result(None,&report("updated",json!("referenced")));
  assert!(detail.contains("Updated")&&detail.contains("was kept because an existing prefix still uses its files"));
 }
 #[test]fn existing_runtime_choices_remain_usable_only_for_matching_root(){
 let mut c=Controller::new(Lang::new("en"));c.pending.insert("inventory".into(),"runtime-families".into());c.snapshot=Json::from_value(&json!({"settings":{"runtimeRoot":"/owned/runtimes"},"runtime":{"root":"/owned/runtimes","variants":[]}}));assert!(c.runtime_scan_pending());assert!(!c.runtime_choices_loading());c.snapshot=Json::from_value(&json!({"settings":{"runtimeRoot":"/other/runtimes"},"runtime":{"root":"/owned/runtimes","variants":[]}}));assert!(c.runtime_choices_loading());
 }
}
