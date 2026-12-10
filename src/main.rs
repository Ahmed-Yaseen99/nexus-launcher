//! Nexus Launcher, native Slint frontend and Rust Core.
//!
//! The executable starts the Core as a separate instance of itself with private
//! stdio pipes. Keeping the protocol boundary preserves process ownership and
//! lets the Rust implementation be tested separately from the Slint window.

mod app;
mod app_paths;
mod scene_input;
mod notifications;
mod generated;
mod controller;
#[cfg(test)]
mod native_focus_tests;
mod core;
mod core_battleye;
mod core_diagnostics;
mod core_folders;
mod core_queue_history;
mod core_account;
mod core_logout;
mod core_saved_accounts;
mod core_saved_players;
mod core_offline_status;
mod core_offline_cache;
mod core_offline_launch;
mod core_offline_lifecycle;
mod core_connectivity;
mod core_profile;
mod core_xbox;
mod core_social;
mod core_party_signal;
mod core_party_media;
mod core_party_service;
mod core_party_privacy;
mod core_party_session;
mod core_party;
mod social_relationship;
mod core_auth_attempt;
mod core_auth_protocol;

mod core_login;
mod core_login_browser;
// The hosted Xodus protocol uses a dedicated Chromium process, never Electron.
mod core_browser_pipe;
mod core_browser_flatpak;
mod core_browser_firefox;
mod core_browser_navigation;
mod core_browser_realm;
mod core_browser_dispatch;
mod core_browser_view;
#[cfg(test)]
mod core_auth_landing;
#[cfg(test)]
mod core_webkit_view;
#[cfg(test)]
mod core_webkit_live_test;

mod core_entitlements;
mod core_install;
mod core_install_job;
mod core_install_queue;
mod download_notices;
mod core_install_state;
mod core_library;
mod core_import;
mod core_catalog;
mod core_game_libraries;
mod core_game_visibility;
mod core_content_catalog;
mod core_game_content;
mod core_content_files;
mod core_legacy_content;
mod core_content_install;
mod core_import_content;
mod core_market;
mod core_settings;
mod core_download_limit;
mod core_game_settings;
mod core_package_plan;
mod core_play;
mod core_launch;
mod core_game_service;
mod core_game_invite;
mod core_game_updates;
mod core_auto_game_updates;
mod core_game_update_plan;
mod core_cloud_diagnostics;
mod detail_cloud;
mod core_content_license;
mod core_game_diagnostic_history;
mod core_runtime;
mod core_prefix;
mod core_save_import;
mod core_proton;
mod core_vc_runtime;
mod core_elytra;
mod core_signer;
mod play_log;
mod play_runner;
mod shader_cache;
mod play_context;
mod steam_context;
mod process_signals;
mod native_instance;
mod guide_process;
mod native_overlay;
mod game_tools;
mod game_locale;
mod game_shortcuts;
mod steam_shortcuts;
mod steam_install;
mod steam_artwork;
mod core_steam;
mod core_runtime_release;
mod core_runtime_archive;
mod core_runtime_import;
mod core_components;
mod core_backend_release;
mod core_managed_backend;
mod core_launcher_release;
mod domain;
mod images;
mod surface_cache;
mod i18n;
mod focus;
mod input;
mod lifecycle;
mod platform;
mod ui;
mod wire;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os();
    if args.next().as_deref().and_then(|arg| std::path::Path::new(arg).file_name())
        == Some(std::ffi::OsStr::new(play_runner::ENTRY)) {
        app_paths::initialize(true)?;
        std::process::exit(play_runner::entry());
    }
    let mode = args.next();
    if mode.as_deref()==Some(std::ffi::OsStr::new(core_connectivity::MODE)) {
        if args.next().is_some() {return Err("Unexpected connectivity probe argument".into());}
        std::process::exit(core_connectivity::probe_exit_code());
    }
    if mode.as_deref() == Some(std::ffi::OsStr::new("--native-overlay-check")) {
        if args.next().is_some() { return Err("Unexpected native overlay check argument".into()); }
        return native_overlay::check();
    }
    if mode.as_deref() == Some(std::ffi::OsStr::new("--native-browser-picker")) {
        if args.next().is_some() { return Err("Unexpected native chooser argument".into()); }
        std::process::exit(platform::browser_chooser::entry());
    }
    app_paths::initialize(false)?;
    if mode.as_deref() == Some(std::ffi::OsStr::new("--rust-core")) {
        let profile = args.next().ok_or("Rust Core requires an isolated profile")?;
        if args.next().is_some() { return Err("Unexpected Rust Core argument".into()); }
        process_signals::install()?;
        return core::serve(std::path::Path::new(&profile));
    }
    process_signals::install()?;
    app::run()
}
