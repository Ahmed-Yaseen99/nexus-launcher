//! The exact 120 invoke channel names and 11 push names from the current
//! `src/preload/index.cts` (enumerated in planning/api-inventory.json), plus the
//! argument shapes that preload sends.
//!
//! The UI never names a method itself: a Slint intent carries a semantic action
//! and a target, and `controller::intent` maps it through one of these tables.
//! That keeps a visible control from turning into an arbitrary RPC console.

use serde_json::{json, Value};

/// Native-only, read-only operation, deliberately not an Electron alias.
pub const CREDENTIAL_PROVIDER_STATUS: &str = "credential-provider-status";
pub const FINISH_LOCAL_SETUP: &str = "finish-local-setup";
pub const CANCEL_LOGIN: &str = "cancel-login";
pub const SET_SIGNIN_BROWSER: &str = "set-signin-browser";
pub const SET_STORE_MARKET: &str = "set-store-market";
pub const SET_LIBRARY_FILTERS: &str = "set-library-filters";
pub const ACKNOWLEDGE_CLOUD_WARNING: &str = "acknowledge-cloud-warning";
pub const GAME_FOLDER: &str = "game-folder";
pub const SAVE_FOLDER: &str = "save-folder";
pub const DOWNLOAD_FOLDER: &str = "download-folder";
pub const RUNTIME_FOLDER: &str = "runtime-folder";
pub const BACKEND_FOLDER: &str = "backend-folder";
pub const EXPORT_FOLDER_SHORTCUT: &str = "export-folder-shortcut";
pub const EXPORT_DETAIL_SHORTCUT: &str = "export-detail-shortcut";
pub const EXPORT_APPLICATION_SHORTCUT: &str = "export-application-shortcut";
pub const EXPORT_DESKTOP_SHORTCUT: &str = "export-desktop-shortcut";
pub const EXPORT_STEAM_SHORTCUT: &str = "export-steam-shortcut";

/// Every `ipcRenderer.invoke` channel, in preload order.
pub const INVOKE_CHANNELS: &[&str] = &[
    // nativeSocial
    "pop-out-xbox-chat",
    "open-xbox-player-profile",
    "xbox-game-invite-availability",
    "xbox-game-invite-send",
    "xbox-player-details",
    "xbox-player-games",
    "xbox-social-people",
    "xbox-social-relationship",
    "xbox-social-relationship-change",
    "xbox-player-profile",
    "xbox-social-friends",
    "xbox-social-inbox",
    "xbox-social-conversation",
    "xbox-social-send",
    // launcher api
    "show-touch-keyboard",
    "xbox-overlay-recording",
    "xbox-desktop-profile",
    "close-xbox-chat",
    "xbox-chat-reads",
    "xbox-chat-viewed",
    "game-invite-friend",
    "game-invite-choose",
    "game-invite-cancel",
    "game-invite-accept",
    "xbox-friends",
    "xbox-conversation",
    "xbox-send-message",
    "xbox-social-close",
    "xbox-voice-state",
    "xbox-voice-control",
    "xbox-voice-owner-ready",
    "xbox-voice-owner-state",
    "xbox-voice-owner-complete",
    "xbox-party-state",
    "xbox-party-start",
    "xbox-party-active",
    "xbox-party-leave-existing",
    "xbox-party-connected",
    "xbox-party-leave",
    "xbox-party-invite",
    "xbox-party-voice-policy",
    "xbox-party-microphone",
    "xbox-invites",
    "xbox-party-accept",
    "get-snapshot",
    "backend-refresh",
    "backend-check-update",
    "backend-verify-download",
    "backend-update",
    "backend-import",
    "runtime-refresh",
    "runtime-families",
    "runtime-check-update",
    "runtime-family-check",
    "runtime-family-install",
    "runtime-family-import",
    "runtime-check-nexus",
    "runtime-install",
    "runtime-install-nexus",
    "runtime-rollback-preview",
    "account-refresh",
    "keyring-check",
    "keyring-start",
    "keyring-create",
    "component-updates-plan",
    "component-updates-apply",
    "component-updates-status",
    "component-updates-retry",
    "check-launcher-update",
    "install-launcher-update",
    "restart-launcher",
    "rollback-launcher-update",
    "stop-game-update-check",
    "check-game-updates",
    "game-update-preview",
    "read-diagnostic-log",
    "copy-diagnostic-log",
    "reveal-diagnostic-log",
    "read-backend-diagnostic-log",
    "create-diagnostic-report",
    "save-diagnostic-report",
    "login",
    "logout",
    "use-account",
    "forget-account",
    "offline-permissions",
    "set-offline-permissions",
    "catalog-search",
    "catalog-featured",
    "catalog-browse",
    "catalog-recent-gamepass",
    "store-access",
    "account-library",
    "start-install",
    "install-plan",
    "add-game-library",
    "set-default-game-library",
    "remove-game-library",
    "game-content",
    "install-game-content",
    "update-installed-game",
    "download-cancel-options",
    "cancel-download",
    "pause-download",
    "resume-download",
    "remove-download",
    "clear-finished-downloads",
    "import-game",
    "update-game",
    "game-locales",
    "remove-game",
    "game-runtime-readiness",
    "game-launch-options",
    "game-details",
    "game-activity",
    "game-achievements",
    "launch-game",
    "create-game-shortcut",
    "add-to-steam",
    "install-game-vc-runtime",
    "cancel-game",
    "update-settings",
    "choose-directory",
    "choose-file",
    "open-path",
];

/// The 11 `ipcRenderer.on` push names.
pub const PUSH_EVENTS: &[&str] = &[
    "snapshot",
    "launcher-page",
    "open-friends",
    "keyring-state",
    "operation-log",
    "xbox-chat-reads",
    "xbox-desktop-profile",
    "xbox-invites",
    "xbox-party-state",
    "xbox-voice-state",
    "xbox-voice-owner-command",
];

/// The probe stays internal: the companion's argument validator for
/// showTouchKeyboard builds its payload from a registry entry, so the host only
/// ever forwards an allowlisted shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    GetSnapshot,
    Shutdown,
    LauncherPageProbe,
}

impl Method {
    pub fn channel(self) -> &'static str {
        match self {
            Method::GetSnapshot => "get-snapshot",
            Method::Shutdown => "shutdown",
            Method::LauncherPageProbe => "launcher-page",
        }
    }
}

/// Argument builders that mirror preload exactly. `None` means "omit the
/// optional argument" exactly where preload passes `undefined`.
pub fn update_settings(patch: Value) -> Vec<Value> {
    vec![patch]
}

pub fn login(player: bool) -> Vec<Value> {
    vec![json!(player)]
}

pub fn pick_directory(default: Option<&str>) -> Vec<Value> {
    vec![default.map_or(Value::Null, |text| json!(text))]
}

pub fn pick_file(default: Option<&str>) -> Vec<Value> {
    vec![default.map_or(Value::Null, |text| json!(text))]
}

pub fn open_path(target: &str) -> Vec<Value> {
    vec![json!(target)]
}
