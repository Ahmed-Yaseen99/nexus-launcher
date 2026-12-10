// The real native host: spawns the private Rust Core, routes the wire
// protocol into typed view models, and presents them in the Slint window.
// Nothing here fabricates data; when the companion is missing or its handshake
// is wrong the window says so and stays unavailable.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::ComponentHandle;
use slint::{LogicalSize, Timer, TimerMode};


use crate::controller::Controller;
use crate::domain::json::Fields;
use crate::generated::App;
use crate::domain::connection::{self, Connection};
use crate::i18n::Lang;
use crate::wire::{self, Wire, WireMessage};

#[derive(Clone, Debug)]
pub struct Options {
    pub profile: PathBuf,
    pub quit_after_ms: Option<u64>,
    pub initial_page: Option<String>,
    pub screenshot: Option<PathBuf>,
    pub screenshot_delay_ms: u64,
    pub width: f32,
    pub height: f32,
    pub no_companion: bool,
    pub open_product: Option<String>,
    pub open_game: Option<String>,
    pub launch_game:bool,
    pub social: bool,
    pub open_chooser: bool,
    pub request_close_ms: Option<u64>,
}

pub fn parse_options() -> Result<Options, String> {
    let mut options = Options {
        profile: crate::app_paths::default_profile(),
        quit_after_ms: None,
        initial_page: None,
        screenshot: None,
        screenshot_delay_ms: 1500,
        width: 1440.0,
        height: 900.0,
        no_companion: false,
        open_product: None,
        open_game: None,
        launch_game:false,
        social: false,
        open_chooser: false,
        request_close_ms: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--page" => options.initial_page = Some(args.next().ok_or("--page needs home|library|store|downloads|settings|social|queue")?),
            "--child" | "--node" => return Err("External and Node companions are not supported by the Rust launcher".into()),
            "--profile" => options.profile = PathBuf::from(args.next().ok_or("--profile needs a path")?),
            "--quit-after" => options.quit_after_ms = Some(args.next().ok_or("--quit-after needs milliseconds")?.parse().map_err(|_| "--quit-after needs an integer")?),
            "--screenshot" => options.screenshot = Some(PathBuf::from(args.next().ok_or("--screenshot needs a PNG path")?)),
            "--screenshot-delay" => options.screenshot_delay_ms = args.next().ok_or("--screenshot-delay needs milliseconds")?.parse().map_err(|_| "--screenshot-delay needs an integer")?,
            "--size" => {
                let value = args.next().ok_or("--size needs WIDTHxHEIGHT")?;
                let (width, height) = value.split_once('x').ok_or("--size needs WIDTHxHEIGHT")?;
                options.width = width.parse().map_err(|_| "invalid width")?;
                options.height = height.parse().map_err(|_| "invalid height")?;
            }
            "--no-companion" => options.no_companion = true,
            "--open-product" => options.open_product = Some(args.next().ok_or("--open-product needs a Store product id")?),
            "--open-game" | "--launch-game" => {
                options.launch_game=arg=="--launch-game";
                let id = args.next().ok_or("--open-game needs a saved game ID")?;
                if options.open_game.is_some() || id.is_empty() || id.len() > 128
                    || !id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                    || id.starts_with('-') {
                    return Err("--open-game needs one valid saved game ID".into());
                }
                options.open_game = Some(id);
            }
            // Local verification aid: opens the social shelf the same way the
            // Social toggle intent does.
            "--social" => options.social = true,
            // Local verification aid: opens the real native folder chooser once,
            // exactly through the platform intent route the Browse button uses.
            "--open-chooser" => options.open_chooser = true,
            // Local verification aid: issue one real window close request at
            // N ms (identical to clicking the WM close button).
            "--request-close" => options.request_close_ms = Some(args.next().ok_or("--request-close needs milliseconds")?.parse().map_err(|_| "--request-close needs an integer")?),
            "--help" | "-h" => {
                println!("nexus [--page PAGE] [--open-game SAVED_ID | --launch-game SAVED_ID] [--profile DIR] [--size WxH] [--screenshot PNG] [--screenshot-delay MS] [--quit-after MS] [--no-companion]");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if options.open_game.is_some() {
        if options.open_product.is_some() || options.no_companion {
            return Err("--open-game requires the launcher Core and cannot be combined with --open-product".into());
        }
        if options.initial_page.as_deref().is_some_and(|page| page != "library") || options.open_chooser || options.social {
            return Err("--open-game starts in the library and cannot be combined with another startup view".into());
        }
        options.initial_page = Some("library".into());
    }
    if !options.profile.is_absolute() {
        return Err("--profile must be an absolute launcher profile path".into());
    }
    crate::app_paths::admit_profile(&options.profile).map_err(|e|e.to_string())?;
    Ok(options)
}

thread_local! {
    /// Geometry queued by the UI, drained after paint (never during a borrow).
    static GEOMETRY_QUEUE: RefCell<Option<Arc<Mutex<Vec<crate::controller::FocusRectDto>>>>> = RefCell::new(None);
    /// Real window activity / visibility, set from winit window events.
    static ACTIVITY: RefCell<Option<Rc<std::cell::Cell<bool>>>> = RefCell::new(None);
    static VISIBILITY: RefCell<Option<Rc<std::cell::Cell<bool>>>> = RefCell::new(None);
    /// Published tray (None when this desktop has no StatusNotifier host).
    static TRAY: RefCell<Option<crate::platform::tray::TrayHandle>> = RefCell::new(None);
    /// Connected pads (opened once) and their per-device decoders.
    static PADS: RefCell<Option<(crate::platform::pad::Pads, crate::platform::pad::PadState)>> = RefCell::new(None);
}

// An opt-in debug-only observation lane. It never synthesizes input, changes
// RPC state, or emits credentials, catalog titles, paths or server payloads.
#[cfg(debug_assertions)]
thread_local! {
    static INSTALL_PROBE: RefCell<Option<InstallProbe>> = const { RefCell::new(None) };
}

#[cfg(debug_assertions)]
struct InstallProbe {
    product: String,
    last_card: Option<serde_json::Value>,
    last_dialog: Option<serde_json::Value>,
}

#[cfg(debug_assertions)]
impl InstallProbe {
    fn new(product: String) -> Self { Self { product, last_card: None, last_dialog: None } }

    fn inspect(&mut self, ui: &App, pending: &[crate::controller::FocusRectDto]) {
        use slint::Model as _;
        let rect = |id| pending.iter().rev().find(|r| r.id == id).map(|r|
            serde_json::json!({"x":r.x,"y":r.y,"w":r.width,"h":r.height,"enabled":r.enabled}));
        let groups = ui.get_library_rows();
        if let Some(card) = groups.iter().find_map(|group| group.cards.iter()
            .find(|card| card.key.as_str() == self.product && card.product)) {
            let bounds = rect(card.action_id);
            if bounds.is_some() || self.last_card.is_none() {
                let value = serde_json::json!({"kind":"card","enabled":card.action_enabled,"bounds":bounds});
                if self.last_card.as_ref() != Some(&value) {
                    eprintln!("NX-INSTALL-PROBE {value}");
                    self.last_card = Some(value);
                }
            }
        } else {
            self.last_card = None;
        }
        if ui.get_dialog_open() {
            let confirm = ui.get_dialog_show_confirm() && ui.get_dialog_confirm_enabled();
            let bounds = rect(8830);
            if confirm && bounds.is_none() { return; }
            let value = serde_json::json!({"kind":"dialog","confirm":confirm,"pc":ui.get_dialog_detail().contains("Windows.Desktop"),"bounds":bounds});
            if self.last_dialog.as_ref() != Some(&value) {
                eprintln!("NX-INSTALL-PROBE {value}");
                self.last_dialog = Some(value);
            }
        } else {
            self.last_dialog = None;
        }
    }
}

struct Host {
    wire: Arc<Wire>,
    lifecycle: RefCell<crate::lifecycle::Lifecycle>,
    exit_rx: RefCell<std::sync::mpsc::Receiver<(bool, Option<i32>)>>,
    /// Handed to the watcher only on an explicit user force-exit.
    force_tx: Option<std::sync::mpsc::Sender<crate::lifecycle::ForceCommand>>,
    /// Whether this process actually owns a companion child.
    has_child: std::cell::Cell<bool>,
    /// Whether the user/OS asked to close and we are waiting for the exit.
    close_requested: std::cell::Cell<bool>,
    component_restart: std::cell::Cell<bool>,
    component_restart_allowed: bool,
    /// The window was deliberately hidden and can be restored from the tray.
    hidden_to_tray: std::cell::Cell<bool>,
    shortcut_promoted: std::cell::Cell<bool>,
    /// Real window focus/visibility, driven by Slint window events.
    window_active: std::cell::Cell<bool>,
    window_visible: std::cell::Cell<bool>,
    expected_profile: String,
    connection: RefCell<Connection>,
    controller: RefCell<Controller>,
    keyboard: RefCell<crate::platform::steam_keyboard::Owner>,
    download_notices: RefCell<crate::download_notices::Desktop>,
    cloud_notice: RefCell<crate::notifications::DesktopCloud>,
    started: Instant,
}

struct ActivationLease{event:crate::native_instance::Activation,handled:bool,launcher:bool,owns_launch:bool,request_id:Option<String>,seen_operation:bool,review_shown:bool}
impl ActivationLease{fn new(event:crate::native_instance::Activation)->Self{Self{event,handled:false,launcher:false,owns_launch:false,request_id:None,seen_operation:false,review_shown:false}}}
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let options = parse_options().map_err(|error| format!("{error}"))?;
    let scale_override = crate::core_settings::ui::startup_scale(&options.profile);
    let inherited_scale = std::env::var_os("SLINT_SCALE_FACTOR");
    // Set the backend override before acquiring the instance or creating
    // threads/windows. System default leaves Slint's normal DPI handling alone.
    if let Some(scale) = &scale_override {
        std::env::set_var("SLINT_SCALE_FACTOR", scale);
    }
    let steam=crate::steam_context::Steam::current()?;
    // Read-only capture views are available only with an explicit screenshot.
    let capture_settings=options.screenshot.is_some()&&std::env::var("NEXUS_UI_CAPTURE_VIEW").as_deref()==Ok("game-settings");
    let capture_detail=options.screenshot.is_some()&&std::env::var("NEXUS_UI_CAPTURE_VIEW").as_deref()==Ok("game-detail");
    let isolated=options.no_companion||options.screenshot.is_some()||options.quit_after_ms.is_some()||options.request_close_ms.is_some()||options.open_chooser||options.social||std::env::var_os("NEXUS_SLINT_INSTALL_PROBE").is_some();
    let primary_steam=steam.is_some();
    let instance=if isolated{None}else{
        let request=crate::native_instance::Request{game:options.open_game.clone(),launch:options.launch_game,product:options.open_product.clone(),page:options.initial_page.clone(),steam:steam.clone()};
        match crate::native_instance::Instance::acquire(&options.profile,request)?{
            crate::native_instance::Instance::Primary(primary)=>Some(primary),
            crate::native_instance::Instance::Secondary=>return Ok(()),
        }
    };
    let language = Lang::new(&crate::i18n::resolve(None, &system_languages()));
    #[cfg(debug_assertions)]
    let probe = std::env::var("NEXUS_SLINT_INSTALL_PROBE").ok().filter(|id| crate::core_entitlements::product_id(id));
    let ui = match App::new() {
        Ok(ui) => ui,
        Err(error) => {
            eprintln!("[nexus] could not create the Slint window: {error}");
            return Err(Box::new(error));
        }
    };
    // App::new selects a backend; the Wayland/X11 identity is applied on show.
    slint::set_xdg_app_id(crate::platform::guide_shortcut::APP_ID)?;
    if crate::app_paths::APPIMAGE && !isolated && crate::app_paths::shortcut_entry().is_ok() {
        if let Err(error) = crate::platform::guide_shortcut::ensure_desktop_entry() {
            eprintln!("[nexus] Could not register the AppImage icon: {}",error.kind());
        }
    }
    if scale_override.is_some() {
        // Magnify the contents, not the initial window footprint. A logical
        // size here would make the default window 2880x1800 at 200%.
        ui.window().set_size(slint::PhysicalSize::new(options.width.round() as u32, options.height.round() as u32));
    } else {
        ui.window().set_size(LogicalSize::new(options.width, options.height));
    }
    #[cfg(debug_assertions)]
    {
        ui.set_probe_install_geometry(probe.is_some());
        INSTALL_PROBE.with(|slot| *slot.borrow_mut() = probe.map(InstallProbe::new));
    }

    let profile = options.profile.display().to_string();
    let (wire, child) = if options.no_companion {
        (Wire::disconnected(), None)
    } else {
        match wire::spawn_core(&options.profile) {
            Ok((wire, child)) => (wire, Some(child)),
            Err(error) => {
                eprintln!("[nexus] Rust Core could not start: {error}");
                (Wire::disconnected(), None)
            }
        }
    };

    // Real process-exit ownership: a watcher polls `try_wait()` on the owned child
    // and reports the actual status through this channel; the host keeps the UI
    // alive until that status arrives. The watcher never signals the child.
    let (exit_tx, exit_rx) = std::sync::mpsc::channel::<(bool, Option<i32>)>();
    let has_child = child.is_some();
    let force_tx = child.map(|owned| crate::lifecycle::Lifecycle::watch_child(owned, exit_tx));
    let activity: Rc<std::cell::Cell<bool>> = Rc::new(std::cell::Cell::new(true));
    let visibility: Rc<std::cell::Cell<bool>> = Rc::new(std::cell::Cell::new(true));
    ACTIVITY.with(|slot| slot.borrow_mut().replace(activity.clone()));
    VISIBILITY.with(|slot| slot.borrow_mut().replace(visibility.clone()));
    let recording_host: Rc<RefCell<std::rc::Weak<Host>>> = Rc::new(RefCell::new(std::rc::Weak::new()));
    {
        // The real winit window events are the only evidence that this window
        // owns the user's attention: `Focused` and `Occluded`/minimized state.
        use slint::winit_030::{winit, WinitWindowAccessor as _};
        let activity_filter = activity.clone();
        let visibility_filter = visibility.clone();
        let input_ui=ui.as_weak();
        let recording_host = recording_host.clone();
        let modifiers = std::cell::Cell::new(winit::keyboard::ModifiersState::empty());
        let touch_start = std::cell::Cell::new(None);
        let cursor_anchor: std::cell::Cell<Option<(f64,f64)>>=std::cell::Cell::new(None);
        ui.window().on_winit_window_event(move |_window, event| {
            if let winit::event::WindowEvent::ModifiersChanged(value) = event { modifiers.set(value.state()); }
            if let (Some(host), Some(ui)) = (recording_host.borrow().upgrade(), input_ui.upgrade()) {
                let recording = host.controller.borrow().guide_shortcut.recording;
                if recording {
                    match event {
                        winit::event::WindowEvent::Focused(false) => host.controller.borrow_mut().finish_guide_recording(&ui, None),
                        winit::event::WindowEvent::KeyboardInput { event, .. } => {
                            if event.state.is_pressed() && !event.repeat {
                                use winit::keyboard::{Key, NamedKey};
                                use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
                                let key = event.key_without_modifiers();
                                if key == Key::Named(NamedKey::Escape) {
                                    host.controller.borrow_mut().finish_guide_recording(&ui, None);
                                } else if let Some(binding) = crate::platform::guide_shortcut::recorded_binding(&key, modifiers.get()) {
                                    host.controller.borrow_mut().finish_guide_recording(&ui, Some(binding));
                                }
                            }
                            return slint::winit_030::EventResult::PreventDefault;
                        }
                        _ => (),
                    }
                }
                match event {
                    winit::event::WindowEvent::Touch(touch) => {
                        use winit::event::TouchPhase;
                        let point=touch.location.to_logical::<f32>(ui.window().scale_factor() as f64);
                        let key=(touch.device_id,touch.id);
                        let close_to=|x:f32,y:f32|(x-point.x).hypot(y-point.y)<=12.;
                        match touch.phase {
                            TouchPhase::Started if touch_start.get().is_none() && host.keyboard_window(&ui)=>touch_start.set(Some((key,point.x,point.y))),
                            TouchPhase::Moved if touch_start.get().is_some_and(|(first,x,y)|first==key&&close_to(x,y))=>(),
                            TouchPhase::Ended => {
                                if touch_start.take().is_some_and(|(first,x,y)|first==key&&close_to(x,y)) {
                                    // Let Slint handle the touch before probing its focused editor.
                                    let weak=ui.as_weak();let host=Rc::downgrade(&host);
                                    slint::Timer::single_shot(std::time::Duration::ZERO,move||{
                                        if let (Some(ui),Some(host))=(weak.upgrade(),host.upgrade()) {
                                            host.probe_keyboard(&ui,crate::platform::steam_keyboard::Gesture{id:None,x:point.x,y:point.y});
                                        }
                                    });
                                }
                            }
                            _=>touch_start.set(None),
                        }
                    }
                    winit::event::WindowEvent::KeyboardInput {event,..} if event.state.is_pressed() && !event.repeat
                        && event.logical_key==winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape)=>{host.end_keyboard(&ui);}
                    winit::event::WindowEvent::Focused(false) | winit::event::WindowEvent::Occluded(true)=>touch_start.set(None),
                    _=>(),
                }
            }
            let mouse_handoff=match event {
                winit::event::WindowEvent::Focused(active) => {activity_filter.set(*active);cursor_anchor.set(None);false}
                winit::event::WindowEvent::Occluded(occluded) => {visibility_filter.set(!*occluded);false}
                winit::event::WindowEvent::CursorMoved{position,..}=>{
                    let next=(position.x,position.y);
                    match cursor_anchor.get() {
                        Some((x,y)) if (next.0-x).hypot(next.1-y)>=3. => {cursor_anchor.set(Some(next));true}
                        None=>{cursor_anchor.set(Some(next));false}
                        _=>false,
                    }
                }
                winit::event::WindowEvent::MouseInput{..}|winit::event::WindowEvent::MouseWheel{..}|winit::event::WindowEvent::Touch(..)=>true,
                _=>false,
            };
            let keyboard_pressed=matches!(event,winit::event::WindowEvent::KeyboardInput{event,..} if event.state.is_pressed());
            if mouse_handoff||keyboard_pressed {
                if let Some(ui)=input_ui.upgrade(){
                    if ui.get_pad(){if let Some(host)=recording_host.borrow().upgrade(){host.controller.borrow_mut().input_mode_changed(&ui,false);}}
                    if mouse_handoff{ui.global::<crate::generated::Focus>().set_keyboard(false);}
                }
            }
            slint::winit_030::EventResult::Propagate
        });
    }
    let host = Rc::new(Host {
        exit_rx: RefCell::new(exit_rx),
        force_tx,
        has_child: std::cell::Cell::new(has_child),
        close_requested: std::cell::Cell::new(false),
        component_restart: std::cell::Cell::new(false),
        component_restart_allowed: !isolated,
        hidden_to_tray: std::cell::Cell::new(false),
        shortcut_promoted: std::cell::Cell::new(false),
        window_active: std::cell::Cell::new(true),
        window_visible: std::cell::Cell::new(true),
        wire: wire.clone(),
        lifecycle: RefCell::new(crate::lifecycle::Lifecycle::new()),
        expected_profile: connection::normalize(&profile),
        connection: RefCell::new(Connection::Connecting),
        controller: RefCell::new(Controller::new(language)),
        keyboard: RefCell::new(crate::platform::steam_keyboard::Owner::default()),
        download_notices: RefCell::new(crate::download_notices::Desktop::default()),
        cloud_notice: RefCell::default(),
        started: Instant::now(),
    });
    recording_host.replace(Rc::downgrade(&host));
    host.controller.borrow_mut().set_notification_store(&options.profile);
    if instance.is_some() { host.controller.borrow_mut().guide_shortcut.set_primary_profile(&options.profile); }
    host.controller.borrow_mut().set_steam_launch_context(steam.clone());
    host.controller.borrow_mut().boot(&ui);
    if !has_child { host.set_connection(&ui, Connection::Closed); }
    {
        // Publish the tray once, only when the desktop really has a watcher;
        // the capability is reported to the controller, never assumed.
        let weak = ui.as_weak();
        let lang = host.controller.borrow().lang().clone();
        let tray = crate::platform::tray::TrayHandle::start(lang, move || {
            // OS actions must wake the event loop even when no window renders.
            let _ = weak.upgrade_in_event_loop(|ui| {
                ui.invoke_intent("_native-tray-wake".into(), "".into(), "".into());
            });
        });
        eprintln!("[nexus-tray] capability={:?}", tray.capability());
        host.controller.borrow_mut().set_tray_capability(tray.capability());
        TRAY.with(|slot| slot.borrow_mut().replace(tray));
    }

    wire_host_callbacks(&ui, &host);

    if let Some(ms) = options.request_close_ms {
        // Dispatches the exact event the window manager sends on a close
        // button, so the real close handler + settlement path runs.
        let weak = ui.as_weak();
        let closer = Timer::default();
        closer.start(TimerMode::SingleShot, Duration::from_millis(ms), move || {
            if let Some(ui) = weak.upgrade() {
                ui.window().dispatch_event(slint::platform::WindowEvent::CloseRequested);
            }
        });
        std::mem::forget(closer);
    }
    if options.open_chooser {
        // Same platform route a Browse click takes; the result is logged with
        // its real outcome (selection, cancel, unavailable).
        let reply = crate::platform::handle(&ui, &wire, "choose-directory", &serde_json::json!({}));
        eprintln!("[nexus-chooser] open reply: {reply:?}");
    }
    if options.social {
        host.controller.borrow_mut().navigate(&ui, "social");
    }
    if let Some(page) = options.initial_page.clone() {
        // Same path a sidebar click takes, including that page's data reads.
        host.controller.borrow_mut().navigate_live(&ui, &wire, &page);
    }
    host.controller.borrow_mut().paint(&ui);

    let weak = ui.as_weak();
    let host_for_tick = host.clone();
    let pending_open_game = RefCell::new(if options.launch_game{None}else{options.open_game.clone()});
    let pending_launch_game=RefCell::new(if options.launch_game{options.open_game.clone()}else{None});
    let startup_launch_request=RefCell::<Option<String>>::new(None);
    let startup_warning_shown=std::cell::Cell::new(false);
    let shortcut_only=options.launch_game;
    let pending_open_product = RefCell::new(options.open_product.clone());
    let instance_for_tick=instance.clone();
    let activations=RefCell::new(Vec::<ActivationLease>::new());
    let tick = Timer::default();
    tick.start(TimerMode::Repeated, Duration::from_millis(50), move || {
        let Some(ui) = weak.upgrade() else { return };
        if crate::process_signals::take_close_request(){host_for_tick.request_close(&ui);}
        host_for_tick.tick(&ui);
        let clicks=crate::platform::take_notification_activations();
        let mut reveal=false;
        if !host_for_tick.close_requested.get() {
            use crate::platform::notifications::Activation;
            for click in clicks {
                reveal |= match click {
                    Activation::ShowLauncher=>true,
                    Activation::OpenFriends(id) if *host_for_tick.connection.borrow()==Connection::Ready=>
                        host_for_tick.controller.borrow_mut().open_friends_for_invite(&ui,&host_for_tick.wire,id),
                    Activation::OpenFriends(_)=>false,
                };
            }
        }
        if !host_for_tick.close_requested.get() && *host_for_tick.connection.borrow()==Connection::Ready {
            reveal |= host_for_tick.controller.borrow_mut().advance_runtime_invite_picker(&ui,&host_for_tick.wire);
        }
        if reveal {
            // Like a tray activation, clicking a notice promotes a shortcut-only
            // run to a normal interactive launcher session.
            host_for_tick.shortcut_promoted.set(true);
            host_for_tick.show_launcher(&ui);
            use slint::winit_030::WinitWindowAccessor as _;
            ui.window().with_winit_window(|window|window.request_user_attention(Some(slint::winit_030::winit::window::UserAttentionType::Informational)));
        }
        host_for_tick.poll_chooser(&ui);
        if let Some(instance)=&instance_for_tick{
            while let Some(event)=instance.next(){activations.borrow_mut().push(ActivationLease::new(event));}
            let mut pending=activations.borrow_mut();let mut index=0;
            while index<pending.len(){
                let has_steam_owner=primary_steam||pending.iter().any(|lease|lease.handled&&lease.event.request.steam.is_some()&&lease.event.alive.load(std::sync::atomic::Ordering::Acquire));
                let lease=&mut pending[index];
                let (op_game,op_request,op_steam,status,warning,ack)={
                    let ctrl=host_for_tick.controller.borrow();let op=ctrl.snapshot().child("gameOperation");
                    (op.and_then(|o|o.text("gameId")).map(str::to_owned),op.and_then(|o|o.text("requestId")).map(str::to_owned),op.and_then(|o|o.text("steamGameId")).map(str::to_owned),op.and_then(|o|o.text("status")).unwrap_or("").to_owned(),op.and_then(|o|o.text("cloudSaveWarning")).is_some(),ctrl.snapshot().flag("cloudSaveWarningAcknowledged")==Some(true))
                };
                let active=matches!(status.as_str(),"preparing"|"running"|"stopping"|"finalizing");
                let alive=lease.event.alive.load(std::sync::atomic::Ordering::Acquire);
                if !alive||host_for_tick.close_requested.get(){
                    let mut ctrl=host_for_tick.controller.borrow_mut();
                    if lease.owns_launch&&(!lease.seen_operation||active&&lease.request_id.as_ref()==op_request.as_ref()){if let Some(request)=&lease.request_id{ctrl.cancel_from_steam(&ui,&host_for_tick.wire,request);}}
                    if lease.launcher&&!primary_steam{ctrl.set_steam_launch_context(None);}
                    if let Some(request)=&lease.request_id{ctrl.forget_shortcut_launch(request);}drop(ctrl);
                    let mut lease=pending.remove(index);lease.event.complete(false);continue;
                }
                if lease.handled{
                    if !lease.launcher&&!host_for_tick.has_child.get(){host_for_tick.show_launcher(&ui);let mut lease=pending.remove(index);lease.event.complete(false);continue;}
                    if lease.launcher{
                        if active&&lease.event.request.steam.as_ref().is_some_and(|steam|Some(steam.game_id())==op_steam.as_deref()){
                            lease.request_id=op_request;lease.owns_launch=true;lease.seen_operation=true;
                        }
                        index+=1;continue;
                    }
                    if let Some(request)=&lease.request_id{
                        let result=host_for_tick.controller.borrow_mut().take_shortcut_launch_result(request);
                        if result==Some(false){host_for_tick.shortcut_promoted.set(true);host_for_tick.show_launcher(&ui);let mut lease=pending.remove(index);lease.event.complete(false);continue;}
                        if result==Some(true)&&lease.event.request.steam.is_none(){let mut lease=pending.remove(index);lease.event.complete(true);continue;}
                        if Some(request)==op_request.as_ref(){
                            lease.seen_operation=true;
                            if matches!(status.as_str(),"complete"|"failed"|"cancelled"){
                                if warning&&!ack{if !lease.review_shown{lease.review_shown=true;host_for_tick.show_launcher(&ui);}index+=1;continue;}
                                let success=status=="complete";let mut lease=pending.remove(index);lease.event.complete(success);continue;
                            }
                        }else if lease.seen_operation{
                            // Core cannot admit a replacement until the previous
                            // captured session and cloud warning are settled.
                            let mut lease=pending.remove(index);lease.event.complete(true);continue;
                        }
                    }
                    index+=1;continue;
                }
                let connection=host_for_tick.connection.borrow().clone();
                let needs_core=lease.event.request.game.is_some()||lease.event.request.product.is_some();
                if needs_core&&(connection!=Connection::Ready||!host_for_tick.controller.borrow().has_snapshot()){
                    if matches!(connection,Connection::Closed|Connection::Rejected){let mut lease=pending.remove(index);lease.event.complete(false);continue;}
                    index+=1;continue;
                }
                if lease.event.request.launch{
                    if pending_launch_game.borrow().is_some(){index+=1;continue;}
                    let game=lease.event.request.game.as_deref().unwrap();
                    if active{
                        let compatible=op_game.as_deref()==Some(game)&&lease.event.request.steam.as_ref().is_none_or(|steam|op_steam.as_deref()==Some(steam.game_id()));
                        if compatible{
                            if lease.event.request.steam.is_none(){let mut lease=pending.remove(index);lease.event.complete(true);continue;}
                            lease.handled=true;lease.owns_launch=false;lease.request_id=op_request;lease.seen_operation=true;index+=1;continue;
                        }
                        host_for_tick.shortcut_promoted.set(true);host_for_tick.controller.borrow_mut().shortcut_error(&ui,"Another captured game session is already active.");host_for_tick.show_launcher(&ui);
                        let mut lease=pending.remove(index);lease.event.complete(false);continue;
                    }
                    let launch=host_for_tick.controller.borrow_mut().launch_from_shortcut(&ui,&host_for_tick.wire,game,lease.event.request.steam.as_ref());
                    match launch{
                        Ok(request)=>{if shortcut_only&&!host_for_tick.shortcut_promoted.get(){startup_launch_request.borrow_mut().replace(request.clone());}lease.request_id=Some(request);lease.handled=true;lease.owns_launch=true;index+=1;},
                        Err(error)=>{host_for_tick.shortcut_promoted.set(true);host_for_tick.controller.borrow_mut().shortcut_error(&ui,&error);host_for_tick.show_launcher(&ui);let mut lease=pending.remove(index);lease.event.complete(false);},
                    }
                    continue;
                }
                host_for_tick.shortcut_promoted.set(true);
                {
                    let mut ctrl=host_for_tick.controller.borrow_mut();
                    if let Some(page)=&lease.event.request.page{ctrl.navigate_live(&ui,&host_for_tick.wire,page);}
                    if let Some(game)=&lease.event.request.game{ctrl.open_saved_game_at_startup(&ui,&host_for_tick.wire,game);}
                    if let Some(product)=&lease.event.request.product{ctrl.open_detail_for_check(&ui,&host_for_tick.wire,product);}
                    if lease.event.request.steam.is_some()&&!has_steam_owner{
                        ctrl.set_steam_launch_context(lease.event.request.steam.clone());lease.launcher=true;lease.handled=true;eprintln!("[nexus-steam] lease=launcher");
                    }
                }
                host_for_tick.show_launcher(&ui);eprintln!("[nexus-activation] applied=true");
                if lease.launcher{index+=1;}else{let mut lease=pending.remove(index);lease.event.complete(true);}
            }
        }
        let mut finish_shortcut=false;let mut show_shortcut=false;let show_profile;
        {
            let mut controller = host_for_tick.controller.borrow_mut();
            controller.retry_snapshot(&ui, &host_for_tick.wire);
            if matches!(ui.get_page().as_str(),"store"|"home") {
                let visible = controller.visible_store_products(&ui);
                controller.request_store_access(&ui, &host_for_tick.wire, &visible);
            }
            controller.settle(&ui, &host_for_tick.wire);
            TRAY.with(|slot| { if let Some(tray) = slot.borrow_mut().as_mut() { tray.sync_language(controller.lang()); } });
            if controller.take_initial_pending() {
                if *host_for_tick.connection.borrow() == Connection::Ready && controller.has_snapshot() {
                    if let Some(id) = pending_open_game.borrow_mut().take() {
                        if capture_detail{controller.open_game_detail(&ui,&host_for_tick.wire,&id);}else if !capture_settings{controller.open_saved_game_at_startup(&ui, &host_for_tick.wire, &id);}
                        if capture_settings{
                            controller.open_game_settings(&ui,&host_for_tick.wire,&id);
                            // Fixed 960x1100 read-only capture fixture: exercise the actual ComboBox
                            // through Slint's public pointer dispatch, not a fake selected value.
                            if let Ok(field)=std::env::var("NEXUS_UI_CAPTURE_SELECT"){
                                if matches!(field.as_str(),"runtime"|"locale"|"caret"){
                                    let weak=ui.as_weak();slint::Timer::single_shot(Duration::from_millis(1800),move||{
                                        let Some(ui)=weak.upgrade()else{return};
                                        let size=ui.window().size();let scale=ui.window().scale_factor();
                                        let logical_height=size.height as f32/scale;
                                        if (size.width as f32/scale).round()!=960.0||!(720.0..=1200.0).contains(&logical_height){return;}
                                        let dy=((logical_height-980.0)/2.0).max(18.0)-60.0;
                                        let position=if field=="caret"{slint::LogicalPosition::new(218.0,178.0+dy)}else{slint::LogicalPosition::new(480.0,(if field=="runtime"{398.0}else{264.0})+dy)};
                                        use slint::platform::{WindowEvent,PointerEventButton};
                                        ui.window().dispatch_event(WindowEvent::PointerMoved{position});
                                        ui.window().dispatch_event(WindowEvent::PointerPressed{position,button:PointerEventButton::Left});
                                        ui.window().dispatch_event(WindowEvent::PointerReleased{position,button:PointerEventButton::Left});
                                        if field=="caret"{
                                            ui.window().dispatch_event(WindowEvent::KeyPressed{text:"x".into()});
                                            ui.window().dispatch_event(WindowEvent::KeyReleased{text:"x".into()});
                                            eprintln!("[nexus-field-capture] caret-near-click={} save-not-invoked=true",ui.get_game_settings_name().find('x').is_some_and(|index|index<8));
                                        }else{eprintln!("[nexus-select-capture] field={field} console-picker={}",ui.get_picker_open());}
                                    });
                                }
                            }
                        }
                    }
                    // Like an actual Store click, wait for Core capabilities.
                    if let Some(product)=pending_open_product.borrow_mut().take(){controller.open_detail_for_check(&ui,&host_for_tick.wire,&product);}
                }
                controller.initial(&ui, &host_for_tick.wire);
            }
            if !host_for_tick.close_requested.get()&&*host_for_tick.connection.borrow()==Connection::Ready&&controller.has_snapshot(){
                if let Some(game)=pending_launch_game.borrow_mut().take(){
                    match controller.launch_from_shortcut(&ui,&host_for_tick.wire,&game,None){
                        Ok(request)=>{startup_launch_request.borrow_mut().replace(request);},
                        Err(error)=>{controller.shortcut_error(&ui,&error);show_shortcut=true;},
                    }
                }
                let request=startup_launch_request.borrow().clone();
                if let Some(request)=request{
                    if controller.take_shortcut_launch_result(&request)==Some(false){startup_launch_request.borrow_mut().take();show_shortcut=true;}
                    else if let Some(op)=controller.snapshot().child("gameOperation").filter(|op|op.text("requestId")==Some(request.as_str())){
                        if op.text("status")==Some("complete"){
                            let warning=op.text("cloudSaveWarning").is_some()&&controller.snapshot().flag("cloudSaveWarningAcknowledged")!=Some(true);
                            if warning{if !startup_warning_shown.replace(true){show_shortcut=true;}}
                            else if !host_for_tick.shortcut_promoted.get()&&!crate::domain::snapshot::downloads(controller.snapshot()).iter().any(|task|task.active()){finish_shortcut=true;}
                        }else if matches!(op.text("status"),Some("failed"|"cancelled")){startup_launch_request.borrow_mut().take();show_shortcut=true;}
                    }
                }
            }
            let connected = !host_for_tick.close_requested.get() && *host_for_tick.connection.borrow() == Connection::Ready;
            controller.advance_toast(&ui, std::time::Instant::now());
            controller.advance_guide_shortcut(&ui, connected);
            controller.advance_guide(&ui, &host_for_tick.wire, connected);
            let (launcher_visible, launcher_foreground) = notification_window_state(&ui);
            controller.advance_game_notices(connected, launcher_foreground);
            if connected {
                controller.notify_incoming_invites(|title,body|crate::platform::notify_game_invite(title,body).ok());
            }
            controller.deliver_guide_problem(launcher_foreground, |title,body| {
                let _=crate::platform::notify_desktop(title,body);
            });
            show_profile = controller.advance_pop_chats(&ui, &host_for_tick.wire, connected);
            if connected {
                controller.advance_content(&ui,&host_for_tick.wire);
                controller.advance_library_search(&ui, &host_for_tick.wire);
                controller.advance_installed_art_retry(&ui, &host_for_tick.wire);
                controller.advance_global_search(&ui,&host_for_tick.wire);
                controller.advance_social_search(&ui,&host_for_tick.wire);
                controller.advance_notifications(&ui,&host_for_tick.wire,launcher_visible,launcher_foreground);
            }
        }
        if show_shortcut || show_profile {host_for_tick.show_launcher(&ui);}
        if finish_shortcut&&!host_for_tick.close_requested.get(){host_for_tick.request_close(&ui);}
    });
    std::mem::forget(tick);

    // Frame-paced timers the controller owns (animation clocks, polling).
    let weak = ui.as_weak();
    let host_for_frame = host.clone();
    let frame = Timer::default();
    frame.start(TimerMode::Repeated, Duration::from_millis(16), move || {
        let Some(ui) = weak.upgrade() else { return };
        host_for_frame.frame(&ui);
    });
    std::mem::forget(frame);

    if let Some(path) = options.screenshot.clone() {
        if std::env::var("NEXUS_UI_CAPTURE_MAXIMIZE").as_deref()==Ok("resize"){
            for (delay,width,height) in [(7000,850.0,650.0),(10500,1000.0,720.0)]{
                let weak=ui.as_weak();Timer::single_shot(Duration::from_millis(delay),move||{if let Some(ui)=weak.upgrade(){eprintln!("[nexus-resize-capture] restore-size={width}x{height}");ui.window().set_maximized(false);ui.window().set_size(LogicalSize::new(width,height));}});
            }
            for delay in [8500,12000]{let weak=ui.as_weak();Timer::single_shot(Duration::from_millis(delay),move||{if let Some(ui)=weak.upgrade(){eprintln!("[nexus-resize-capture] maximize-after-loaded=true");ui.window().set_maximized(true);}});}
        }
        if std::env::var("NEXUS_UI_CAPTURE_MAXIMIZE").as_deref()==Ok("1"){
            for (delay,maximized) in [(1200,true),(2400,false),(3600,true)]{
                let weak=ui.as_weak();Timer::single_shot(Duration::from_millis(delay),move||{if let Some(ui)=weak.upgrade(){eprintln!("[nexus-maximize-capture] requested={maximized}");ui.window().set_maximized(maximized);}});
            }
        }

        if options.no_companion && std::env::var("NEXUS_UI_CAPTURE_VIEW").as_deref()==Ok("save-import") {
            let view=crate::core_save_import::screenshot_preview()?;
            if !host.controller.borrow_mut().show_save_import(&ui,&view) {
                return Err("No eligible saved data in the isolated screenshot fixture".into());
            }
        }
        if std::env::var("NEXUS_UI_CAPTURE_ACTION").as_deref()==Ok("search-typing"){
            let weak=ui.as_weak();let typed_host=host.clone();Timer::single_shot(Duration::from_millis(3000),move||{
                let Some(ui)=weak.upgrade()else{return};let rect={let mut c=typed_host.controller.borrow_mut();c.focus_moved(&ui,1010);c.activation_rect(1010,c.paint_generation,&ui)};
                if let Some(rect)=rect{activate_scene_control(&ui,1010,rect);for ch in "Call Of".chars(){let text:slint::SharedString=ch.to_string().into();ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed{text:text.clone()});ui.window().dispatch_event(slint::platform::WindowEvent::KeyReleased{text});}eprintln!("[nexus-search-capture] native-typing-query={}",ui.get_query());}
            });
        }
        if std::env::var("NEXUS_UI_CAPTURE_ACTION").as_deref()==Ok("auto-page"){
            let weak=ui.as_weak();let fired=std::rc::Rc::new(std::cell::Cell::new(false));let watch=Timer::default();
            watch.start(TimerMode::Repeated,Duration::from_millis(100),move||{
                use slint::Model;let Some(ui)=weak.upgrade()else{return};if fired.get()||ui.get_booting(){return;}
                let ready=if ui.get_page().as_str()=="library"{ui.get_library_has_more()&&!ui.get_library_busy()}else{ui.get_page().as_str()=="store"&&ui.get_store_has_more()&&!ui.get_store_page_loading()&&!ui.get_store_searching()};if !ready{return;}
                let count=if ui.get_page().as_str()=="library"{ui.get_library_rows().iter().map(|row|row.cards.row_count()).sum::<usize>()}else{ui.get_store_rows().iter().map(|row|row.cards.row_count()).sum::<usize>()};fired.set(true);
                let size=ui.window().size().to_logical(ui.window().scale_factor());let position=slint::LogicalPosition::new(size.width*0.7,size.height*0.75);ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved{position});ui.window().dispatch_event(slint::platform::WindowEvent::PointerScrolled{position,delta_x:0.0,delta_y:-100000.0});eprintln!("[nexus-autopage-capture] page={} before={count} native-bottom-scroll=true",ui.get_page());
            });std::mem::forget(watch);
        }
        if std::env::var("NEXUS_UI_CAPTURE_ACTION").as_deref()==Ok("pc-focus"){
            use slint::Model;
            let weak=ui.as_weak();let click_host=host.clone();let proof=path.with_file_name("after-update-click.png");
            Timer::single_shot(Duration::from_millis(2200),move||{
                let Some(ui)=weak.upgrade()else{return};let rect={let mut c=click_host.controller.borrow_mut();c.focus_moved(&ui,2201);c.activation_rect(2201,c.paint_generation,&ui)};
                if let Some(rect)=rect{activate_scene_control(&ui,2201,rect);eprintln!("[nexus-pc-feedback] updates-pointer=true keyboard-ring={} pad={}",ui.global::<crate::generated::Focus>().get_keyboard(),ui.get_pad());save_snapshot(&ui,&proof);}
            });
            let weak=ui.as_weak();let store_host=host.clone();
            Timer::single_shot(Duration::from_millis(3400),move||{if let Some(ui)=weak.upgrade(){store_host.controller.borrow_mut().navigate_live(&ui,&store_host.wire,"store");}});
            let weak=ui.as_weak();let home_host=host.clone();
            Timer::single_shot(Duration::from_millis(4400),move||{
                let Some(ui)=weak.upgrade()else{return};let id=ui.get_nav().iter().find(|row|row.key.as_str()=="home").map(|row|row.focus_id);
                if let Some(id)=id{let rect={let mut c=home_host.controller.borrow_mut();c.focus_moved(&ui,id);c.activation_rect(id,c.paint_generation,&ui)};if let Some(rect)=rect{activate_scene_control(&ui,id,rect);eprintln!("[nexus-pc-feedback] home-pointer=true page={} active-navs={} keyboard-ring={} pad={}",ui.get_page(),ui.get_nav().iter().filter(|row|row.active).count(),ui.global::<crate::generated::Focus>().get_keyboard(),ui.get_pad());}}
            });
        }
        if let Ok(view)=std::env::var("NEXUS_UI_CAPTURE_ACTION"){
            if matches!(view.as_str(),"social-profile"|"friend-profile"|"new-chat"|"chat"|"backend-diagnostics"|"achievements"|"gallery"|"notifications"){
                let weak=ui.as_weak();let fired=std::rc::Rc::new(std::cell::Cell::new(false));let watcher=Timer::default();
                watcher.start(TimerMode::Repeated,Duration::from_millis(100),move||{
                    use slint::Model;
                    let Some(ui)=weak.upgrade()else{return};if fired.get()||ui.get_booting(){return;}
                    if view=="social-profile"{
                        if !ui.get_social_open()||!ui.get_social_signed_in(){return;}
                        let tabs=ui.get_social_tabs();let Some((index,_))=tabs.iter().enumerate().find(|(_,tab)|tab.key.as_str()=="profile")else{return};
                        let size=ui.window().size();let scale=ui.window().scale_factor();if (size.width as f32/scale).round()!=1440.0||(size.height as f32/scale).round()!=900.0{return;}
                        // Pinned1440x900 fixture, derived from the source440px shelf,
                        // 60px tabs/16px gaps/header64. Do not claim registry coverage.
                        let count=tabs.row_count() as f32;let total=count*60.0+(count-1.0)*16.0;
                        use slint::platform::{WindowEvent,PointerEventButton};
                        let position=slint::LogicalPosition::new(1000.0+(440.0-total)/2.0+index as f32*76.0+30.0,162.0);fired.set(true);
                        ui.window().dispatch_event(WindowEvent::PointerMoved{position});ui.window().dispatch_event(WindowEvent::PointerPressed{position,button:PointerEventButton::Left});ui.window().dispatch_event(WindowEvent::PointerReleased{position,button:PointerEventButton::Left});
                        eprintln!("[nexus-view-capture] social-profile-native-click=true profile-selected={}",ui.get_social_tab().as_str()=="profile");
                        let weak=ui.as_weak();Timer::single_shot(Duration::from_millis(150),move||{
                            let Some(ui)=weak.upgrade()else{return};let size=ui.window().size();let position=slint::LogicalPosition::new(size.width as f32/ui.window().scale_factor()-90.0,118.0);
                            ui.window().dispatch_event(WindowEvent::PointerMoved{position});ui.window().dispatch_event(WindowEvent::PointerPressed{position,button:PointerEventButton::Left});ui.window().dispatch_event(WindowEvent::PointerReleased{position,button:PointerEventButton::Left});
                            eprintln!("[nexus-view-capture] blank-shelf-click-kept-open={}",ui.get_social_open());
                        });
                    }else if view=="gallery"{
                        use slint::platform::{WindowEvent,PointerEventButton};
                        if ui.get_detail_metadata_loading()||ui.get_detail_activity_loading()||ui.get_detail_achievements().row_count()==0||ui.get_detail_gallery_count()<2{return;}
                        let size=ui.window().size();let scale=ui.window().scale_factor();
                        if (size.width as f32/scale).round()!=1600.0||ui.get_detail_title().as_str()!="Age of Empires II: Definitive Edition"{return;}
                        if (size.height as f32/scale).round()!=1200.0{fired.set(true);ui.invoke_intent("detail-gallery-open".into(),"1".into(),"".into());eprintln!("[nexus-view-capture] gallery-semantic-open=true gallery-open={} selected-index={}",ui.get_gallery_open(),ui.get_gallery_index());return;}
                        // Exact read-only AoE fixture already rendered at this viewport:
                        // second thumbnail bounds537..783 x966..1124. The sparse
                        // registry did not retain its geometry, so stop that probe route.
                        let position=slint::LogicalPosition::new(660.0,1045.0);fired.set(true);
                        ui.window().dispatch_event(WindowEvent::PointerMoved{position});ui.window().dispatch_event(WindowEvent::PointerPressed{position,button:PointerEventButton::Left});ui.window().dispatch_event(WindowEvent::PointerReleased{position,button:PointerEventButton::Left});
                        eprintln!("[nexus-view-capture] gallery-second-thumbnail-pointer-dispatched=true gallery-open={} selected-index={}",ui.get_gallery_open(),ui.get_gallery_index());
                    }else{
                        if view=="achievements"&&ui.get_detail_achievements().row_count()==0{return;}
                        if matches!(view.as_str(),"social-profile"|"friend-profile"|"new-chat"|"chat")&&(!ui.get_social_open()||!ui.get_social_signed_in()){return;}
                        let target=if matches!(view.as_str(),"friend-profile"|"chat"){
                            let Some(person)=ui.get_social_people().row_data(0)else{return};person.xuid.to_string()
                        }else if view=="social-profile"{"profile".into()}else{String::new()};
                        let action=match view.as_str(){"social-profile"=>"social-tab","friend-profile"=>"social-person-menu","new-chat"=>"social-new-chat","chat"=>"social-open-chat","backend-diagnostics"=>"settings-backend-diagnostics","achievements"=>"detail-achievements-open",_=>"notifications-toggle"};
                        fired.set(true);ui.invoke_intent(action.into(),target.into(),"".into());
                        eprintln!("[nexus-view-capture] requested={view} read-only-ui-action=true dialog-open={} achievements-open={}",ui.get_dialog_open(),ui.get_achievements_dialog_open());
                    }
                });std::mem::forget(watcher);
            }
        }
        if let Ok(amount)=std::env::var("NEXUS_UI_CAPTURE_SCROLL") {
            if matches!(amount.as_str(),"1"|"2"){
                let weak=ui.as_weak();Timer::single_shot(Duration::from_millis(2200),move||{
                    let Some(ui)=weak.upgrade()else{return};if ui.get_booting()||!matches!(ui.get_page().as_str(),"settings"|"library"|"store"|"downloads"|"queue"){return;}
                    let size=ui.window().size();let scale=ui.window().scale_factor();let position=slint::LogicalPosition::new(size.width as f32/scale*0.65,size.height as f32/scale*0.65);
                    ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved{position});
                    ui.window().dispatch_event(slint::platform::WindowEvent::PointerScrolled{position,delta_x:0.0,delta_y:if amount=="2"{-1900.0}else{-950.0}});
                    eprintln!("[nexus-scroll-capture] native-wheel-dispatched=true");
                });
            }
        }
        // Observe the actual shared loading widget while its real catalog RPC is pending.
        // A static icon or a blocked UI thread must not pass as animation coverage.
        if std::env::var("NEXUS_UI_CAPTURE_MOTION").as_deref()==Ok("1") {
            let weak=ui.as_weak();let base=path.clone();let captured=std::rc::Rc::new(std::cell::Cell::new(0u8));
            let motion=Timer::default();
            motion.start(TimerMode::Repeated,Duration::from_millis(125),move||{
                let Some(ui)=weak.upgrade()else{return};let frame=captured.get();
                if frame>=4||!ui.get_home_picks_busy()||ui.get_booting(){return;}
                let name=format!("{}-motion-{frame}.png",base.file_stem().and_then(|s|s.to_str()).unwrap_or("capture"));
                save_snapshot(&ui,&base.with_file_name(name));
                eprintln!("[nexus-motion] frame={frame} actual-catalog-pending=true");captured.set(frame+1);
            });
            std::mem::forget(motion);
        }
        if std::env::var("NEXUS_UI_CAPTURE_RUNTIME_BUSY").as_deref()==Ok("1"){
            let weak=ui.as_weak();let busy_path=path.with_file_name(format!("{}-busy.png",path.file_stem().and_then(|s|s.to_str()).unwrap_or("capture")));
            Timer::single_shot(Duration::from_millis(2500),move||{
                let Some(ui)=weak.upgrade()else{return};if ui.get_page().as_str()!="settings"||ui.get_booting(){return;}
                ui.invoke_intent("settings-runtime-scan".into(),"".into(),"".into());
                eprintln!("[nexus-layout-capture] actual-runtime-rpc-pending={}",ui.get_settings_runtime_scan_busy());
                if ui.get_settings_runtime_scan_busy(){save_snapshot(&ui,&busy_path);}
            });
        }
        let weak = ui.as_weak();
        let close_host=host.clone();
        let delay = options.screenshot_delay_ms;
        let shot = Timer::default();
        shot.start(TimerMode::SingleShot, Duration::from_millis(delay), move || {
            if let Some(ui) = weak.upgrade() {
                use slint::Model;
                if std::env::var("NEXUS_UI_CAPTURE_ACTION").as_deref()==Ok("search-typing"){eprintln!("[nexus-search-capture] actual-results={:?}",ui.get_search_results().iter().map(|row|row.title.to_string()).collect::<Vec<_>>());}
                if std::env::var("NEXUS_UI_CAPTURE_ACTION").as_deref()==Ok("auto-page"){let count=if ui.get_page().as_str()=="library"{ui.get_library_rows().iter().map(|row|row.cards.row_count()).sum::<usize>()}else{ui.get_store_rows().iter().map(|row|row.cards.row_count()).sum::<usize>()};eprintln!("[nexus-autopage-capture] page={} after={count}",ui.get_page());}
                if ui.get_page().as_str()=="settings"{eprintln!("[nexus-runtime-capture] scan-busy={} folder-enabled={}",ui.get_settings_runtime_scan_busy(),ui.get_settings_runtime_open_enabled());}
                save_snapshot(&ui, &path);
                if std::env::var("NEXUS_UI_CAPTURE_CLOSE_CHECK").as_deref()==Ok("1"){
                    use slint::platform::{WindowEvent,PointerEventButton};
                    let size=ui.window().size();let scale=ui.window().scale_factor();
                    let viewport=((size.width as f32/scale).round() as u32,(size.height as f32/scale).round() as u32);
                    let target=if ui.get_gallery_open()&&viewport.0==1600{let top=(viewport.1 as f32-(viewport.1 as f32-40.0).min(850.0))/2.0;Some(("gallery",slint::LogicalPosition::new(1367.0,top+22.0)))}else if ui.get_social_open()&&ui.get_social_tab().as_str()=="profile"&&viewport==(1440,900){Some(("social",slint::LogicalPosition::new(1408.0,94.0)))}else{None};
                    if let Some((view,position))=target{
                        ui.window().dispatch_event(WindowEvent::PointerMoved{position});ui.window().dispatch_event(WindowEvent::PointerPressed{position,button:PointerEventButton::Left});ui.window().dispatch_event(WindowEvent::PointerReleased{position,button:PointerEventButton::Left});
                        eprintln!("[nexus-close-capture] view={view} closed={}",if view=="gallery"{!ui.get_gallery_open()}else{!ui.get_social_open()});
                        save_snapshot(&ui,&path.with_file_name(format!("{}-after-close.png",path.file_stem().and_then(|s|s.to_str()).unwrap_or("capture"))));
                    }
                }
                close_host.request_close(&ui);
            }
        });
        std::mem::forget(shot);
    }
    if let Some(ms) = options.quit_after_ms {
        let quit = Timer::default();
        let close_host=host.clone();
        let weak=ui.as_weak();
        quit.start(TimerMode::SingleShot, Duration::from_millis(ms.max(200)), move || {
            if let Some(ui)=weak.upgrade(){close_host.request_close(&ui);}
        });
        std::mem::forget(quit);
    }

    // Persistent app lifecycle: hiding the window (close-to-tray) must NOT end
    // the program. Every genuine close path calls `quit_event_loop` explicitly:
    //  * a settled runtime close after the OS-confirmed child exit (tick),
    //  * the explicit force-exit control,
    //  * a close when this host owns no child at all (no work to finalize).
    //
    // `ui.run()` used to perform the initial show; the persistent loop does not,
    // so the window must be shown explicitly first (otherwise the program runs
    // with no visible window and no timer dispatch).
    ui.show()?;
    let result = slint::run_event_loop_until_quit().map(|()| ());
    host.keyboard.borrow_mut().finish();
    // Any remaining companion must settle after the event loop returns.
    // Neither a closed pipe nor a timer counts as process settlement.
    host.close_and_wait();
    if let Some(instance)=&instance{instance.stop();}
    drop(instance);
    if result.is_ok() && host.component_restart.get() && host.lifecycle.borrow().clean_exit()==Some(true) {
        use std::os::unix::process::CommandExt;
        let current=std::env::current_exe()?;
        let binary=match crate::core_launcher_release::install_on_restart(&options.profile) {
            Ok(Some(next))=>next,
            Ok(None)=>current.clone(),
            Err(error)=>{
                eprintln!("[nexus] The launcher update could not be installed: {error}");
                // Reopen the current executable; the pending update can be
                // reviewed again and the previous file was not discarded.
                current
            }
        };
        let mut restart=std::process::Command::new(binary);
        // The new UI reads its saved setting again, even if the running UI
        // had a different override and the user has restored System default.
        if scale_override.is_some() {
            if let Some(value) = &inherited_scale { restart.env("SLINT_SCALE_FACTOR",value); }
            else { restart.env_remove("SLINT_SCALE_FACTOR"); }
        }
        let error=restart.arg("--profile").arg(&options.profile).arg("--page").arg("settings").exec();
        return Err(Box::new(error));
    }
    result.map_err(|error| Box::new(error) as Box<dyn std::error::Error>)
}

fn save_snapshot(ui: &App, path: &Path) {
    match ui.window().take_snapshot() {
        Ok(buffer) => {
            let image = image::RgbaImage::from_raw(buffer.width(), buffer.height(), buffer.as_bytes().to_vec());
            match image {
                Some(image) => match image.save(path) {
                    Ok(()) => eprintln!("[nexus] screenshot {}x{} saved to {}", buffer.width(), buffer.height(), path.display()),
                    Err(error) => eprintln!("[nexus] screenshot write failed: {error}"),
                },
                None => eprintln!("[nexus] screenshot buffer has an unexpected size"),
            }
        }
        Err(error) => eprintln!("[nexus] take_snapshot failed: {error}"),
    }
}

fn system_languages() -> Vec<String> {
    // navigator.languages equivalent: the locale environment, primary first.
    let mut out = Vec::new();
    for key in ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(key) {
            for part in value.split(':') {
                let code = part.split(['.', '@']).next().unwrap_or("").replace('_', "-");
                if !code.is_empty() && !out.contains(&code) {
                    out.push(code);
                }
            }
        }
    }
    out
}

fn wire_host_callbacks(ui: &App, host: &Rc<Host>) {
    {
        let host = host.clone();
        let weak = ui.as_weak();
        ui.on_intent(move |action, target, value| {
            if let Some(ui) = weak.upgrade() {
                if action=="focus-activate"{if let Ok(id)=target.parse::<i32>(){let generation=value.parse().unwrap_or_else(|_|host.controller.borrow().paint_generation);host.apply_input(&ui,Some(crate::controller::UiInput::Activate(id,generation)));}return;}
                if action == "_native-tray-wake" {
                    host.poll_tray(&ui);
                    host.tick(&ui);
                    return;
                }
                if !crate::scene_input::intent_allowed(){return;}
                if action == "settings-quit" {
                    if ui.get_page() == "settings" && !ui.get_shutdown_pending() && !ui.get_detail_open()
                        && !ui.get_dialog_open() && !ui.get_picker_open() {
                        host.request_close(&ui);
                    }
                    return;
                }
                if action=="dialog-confirm" && host.confirm_download_close(&ui) {return;}
                host.controller.borrow_mut().intent(&ui, &host.wire, &host.expected_profile, &host.connection.borrow().clone(), &action, &target, &value);
                #[cfg(debug_assertions)]
                INSTALL_PROBE.with(|slot| {
                    if let Some(probe) = slot.borrow_mut().as_mut() {
                        if (action == "library-install" && target.as_str() == probe.product) || action == "dialog-confirm" {
                            eprintln!("NX-INSTALL-PROBE {}", serde_json::json!({"kind":"intent","action":action.as_str(),"dialog":ui.get_dialog_open()}));
                        }
                    }
                });
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_window_resized(move |width, height| {
            if let Some(ui) = weak.upgrade() {
                ui.set_narrow_sidebar(width < 1100.0);
                ui.set_narrow_page(width < 820.0);
                ui.set_compact_height(height < 650.0);
            }
        });
    }
    {
        let host = host.clone();
        let weak = ui.as_weak();
        ui.on_detail_hero_layout(move || {
            // Geometry notifications must not repaint inside a paint borrow.
            let (host, weak) = (host.clone(), weak.clone());
            Timer::single_shot(Duration::ZERO, move || {
                if let Some(ui) = weak.upgrade().filter(|ui| ui.get_detail_open()) {
                    host.controller.borrow_mut().paint(&ui);
                }
            });
        });
    }
    {
        let host = host.clone();
        let weak = ui.as_weak();
        ui.on_key_pressed(move |text, control, shift, alt, meta| {
            if let Some(ui) = weak.upgrade() {
                let effect=host.controller.borrow_mut().key(&ui,&host.wire,&text,control,shift,alt,meta);
                if text==slint::SharedString::from(slint::platform::Key::Tab){ui.invoke_focus_navigation();}
                host.apply_input(&ui,effect);
            }
        });
    }
    {
        // Geometry publication from the UI: queued into an independent buffer;
        // the host flushes it after paint, never during a paint borrow.
        let queue = Arc::new(Mutex::new(Vec::<crate::controller::FocusRectDto>::new()));
        let queue_for_callback = queue.clone();
        ui.global::<crate::generated::Focus>().on_publish(move |generation,id, layer, x, y, width, height, enabled| {
            if let Ok(mut pending) = queue_for_callback.lock() {
                pending.push(crate::controller::FocusRectDto {
                    generation,
                    id,
                    layer,
                    x: x,
                    y: y,
                    width,
                    height,
                    enabled,
                });
            }
        });
        GEOMETRY_QUEUE.with(|slot| *slot.borrow_mut() = Some(queue));
    }
    {
        let host=host.clone();let weak=ui.as_weak();ui.global::<crate::generated::Focus>().on_request(move|id,kind|{if !crate::scene_input::focus_requested(id){return;}if let Some(ui)=weak.upgrade(){let field=kind==crate::generated::Kind::Field;{let mut c=host.controller.borrow_mut();c.text_entry_active=field;c.focus_moved(&ui,id);}ui.global::<crate::generated::Focus>().set_text_entry(field);}});
    }
    {
        use crate::platform::steam_keyboard::Field;
        let host=host.clone();let weak=ui.as_weak();
        ui.global::<crate::generated::Focus>().on_keyboard_offer(move|token,id,x,y,w,h,mode|{
            if let Some(ui)=weak.upgrade() {
                let field=Field{id,rect:crate::input::Rect::new(x,y,w,h),mode};
                if host.keyboard_window(&ui) && host.controller.borrow().keyboard_field_allowed(&ui,id)
                    && host.keyboard.borrow_mut().offer(token,field,Instant::now()) {
                    ui.set_text_entry_active(true);
                }
            }
        });
    }
    {
        let host=host.clone();let weak=ui.as_weak();
        ui.global::<crate::generated::Focus>().on_keyboard_left(move|id|{
            if let Some(ui)=weak.upgrade() {
                if host.keyboard_window(&ui)&&host.keyboard.borrow_mut().leave_field(id) {host.clear_keyboard_gate(&ui);}
            }
        });
    }
    {
        let host = host.clone();
        let weak = ui.as_weak();
        ui.on_focus_moved(move |id| {
            if let Some(ui) = weak.upgrade() {
                host.controller.borrow_mut().focus_moved(&ui, id);
            }
        });
    }
    {
        let host = host.clone();
        let weak = ui.as_weak();
        ui.on_text_edited(move |id, text| {
            if let Some(ui) = weak.upgrade() {
                host.controller.borrow_mut().text_edited(&ui, id, &text);
            }
        });
    }
    {
        // Real OS close request. While a companion channel is open the host owns
        // admitted work, so the close is deferred: the window stays up with the
        // pending cleanup surface, `shutdown` is requested once, and the host
        // exits when the companion closes (or the user force-exits). No timer
        // kill, no restart, no replay.
        let host = host.clone();
        let weak = ui.as_weak();
        let handle = ui.as_weak();
        if let Some(window) = handle.upgrade() {
            window.window().on_close_requested(move || {
                let Some(ui) = weak.upgrade() else { return slint::CloseRequestResponse::HideWindow };
                host.request_window_close(&ui)
            });
        }
    }
    {
        // Explicit force-exit: the only path allowed to signal the child.
        let host = host.clone();
        let weak = ui.as_weak();
        ui.on_force_exit(move || {
            let Some(ui)=weak.upgrade() else{return;};
            // No force action while the companion may still be awaiting explicit
            // download consent or settling an owned download.
            if !ui.get_shutdown_pending() || !ui.get_shutdown_can_force(){return;}
            if let Some(force) = host.force_tx.as_ref() {
                let _ = force.send(crate::lifecycle::ForceCommand::Kill);
            }
            host.lifecycle.borrow_mut().apply(crate::lifecycle::Event::ForceRequested);
            ui.set_shutdown_pending(false);
            let _ = ui.hide();
            let _ = slint::quit_event_loop();
        });
    }
}

// Unlike pad polling, read actual compositor/window state even when no input
// device has produced a frame. A missing native window cannot prove focus.
fn notification_window_state(ui: &App) -> (bool, bool) {
    use slint::winit_030::WinitWindowAccessor as _;
    if !ui.window().is_visible() || !VISIBILITY.with(|slot|slot.borrow().as_ref().is_none_or(|value|value.get())) {
        return (false, false);
    }
    ui.window().with_winit_window(|window| {
        let visible = window.is_minimized()!=Some(true);
        (visible, visible && window.has_focus())
    }).unwrap_or((true, false))
}

impl Host {
    fn show_launcher(&self,ui:&App){
        if ui.show().is_ok(){self.hidden_to_tray.set(false);self.window_visible.set(true);}
        use slint::winit_030::WinitWindowAccessor as _;
        ui.window().with_winit_window(|window|{window.set_minimized(false);window.focus_window();});
        let _=ui.window().request_redraw();
    }
    fn request_window_close(&self, ui: &App) -> slint::CloseRequestResponse {
        let minimize = {
            let ctrl = self.controller.borrow();
            crate::domain::snapshot::SettingsVm::from_json(ctrl.snapshot()).close_to_tray
        };
        if minimize && self.can_hide_to_tray() {
            self.hidden_to_tray.set(true);
            self.window_visible.set(false);
            eprintln!("[nexus-tray] window close hidden to tray");
            return slint::CloseRequestResponse::HideWindow;
        }
        self.request_close(ui)
    }

    fn can_hide_to_tray(&self) -> bool {
        !self.close_requested.get()
            && self.controller.borrow().tray_capability == crate::platform::tray::TrayCapability::Published
    }

    fn request_close(&self, ui: &App) -> slint::CloseRequestResponse {
        if self.controller.borrow().dialog.as_ref().is_some_and(|d|d.kind=="quit-active-download") {
            self.show_launcher(ui);
            return slint::CloseRequestResponse::KeepWindowShown;
        }
        self.request_confirmed_close(ui,None)
    }

    fn show_download_close_warning(&self,ui:&App,id:&str) {
        self.close_requested.set(false);
        self.component_restart.set(false);
        ui.set_shutdown_pending(false);
        self.show_launcher(ui);
        let mut controller=self.controller.borrow_mut();
        let lang=controller.lang();
        controller.dialog=Some(crate::controller::DialogState{
            kind:"quit-active-download".into(),target:id.into(),
            title:lang.text_cs("Unfinished download","Nedokončené stahování"),
            detail:lang.text_cs("Nexus will stop resumable downloads and keep their files. Operations that cannot be interrupted safely will finish first.","Nexus zastaví stahování, u kterých lze později pokračovat, a ponechá jejich soubory. Operace, které nelze bezpečně přerušit, nejprve dokončí."),
            cancel:lang.text_cs("Keep Nexus open","Nechat Nexus otevřený"),
            confirm:Some(lang.text_cs("Quit Nexus","Ukončit Nexus")),danger:None,busy:false,
        });
        controller.paint(ui);
    }

    fn confirm_download_close(&self,ui:&App)->bool {
        let id={
            let mut controller=self.controller.borrow_mut();
            if !controller.dialog.as_ref().is_some_and(|d|d.kind=="quit-active-download"){return false;}
            let id=controller.dialog.take().unwrap().target;
            controller.paint(ui);
            id
        };
        self.request_confirmed_close(ui,Some(&id));
        true
    }

    fn request_confirmed_close(&self, ui:&App, download:Option<&str>) -> slint::CloseRequestResponse {
        self.close_requested.set(true);
        { let mut controller = self.controller.borrow_mut(); controller.guide_shortcut.stop(); controller.stop_guide(); controller.advance_game_notices(false, true); controller.close_pop_chats(); }
        // Only actual child ownership decides whether settlement is needed.
        // Defer loop quit until after the current window/tray callback returns.
        if !self.has_child.get() {
            slint::Timer::single_shot(Duration::ZERO, || {
                let _ = slint::quit_event_loop();
            });
            return slint::CloseRequestResponse::HideWindow;
        }
        if !ui.get_shutdown_pending() {
            let controller = self.controller.borrow();
            ui.set_shutdown_label(controller.lang().text("Waiting for launcher operations to finish…").into());
            ui.set_force_exit_label(controller.lang().text("Force quit launcher").into());
            ui.set_shutdown_can_force(*self.connection.borrow()!=Connection::Ready);
            ui.set_shutdown_pending(true);
        }
        self.lifecycle.borrow_mut().request_shutdown_for_download(&self.wire,download);
        slint::CloseRequestResponse::KeepWindowShown
    }

    fn tick(&self, ui: &App) {
        if std::mem::take(&mut self.controller.borrow_mut().component_restart_requested) && self.component_restart_allowed
            && self.has_child.get() && !self.close_requested.get() {
            self.component_restart.set(true);
            self.request_close(ui);
        }
        // Drain acknowledgements to free worker capacity. Delivery is optional
        // and cannot alter or retry an already completed install.
        let _=crate::platform::poll_notifications();
        let keyboard_failed=self.keyboard.borrow_mut().poll();
        if keyboard_failed {self.clear_keyboard_gate(ui);}
        let keyboard_field=self.keyboard.borrow().field();
        if keyboard_field.is_some_and(|id|!self.controller.borrow().keyboard_field_allowed(ui,id)) {self.end_keyboard(ui);}
        // Actual process exit is the only settlement: EOF alone keeps waiting.
        let mut settled = None;
        while let Ok((success, code)) = self.exit_rx.borrow().try_recv() {
            self.lifecycle.borrow_mut().apply(crate::lifecycle::Event::ProcessExited { success });
            // A later WM close must see that ownership already ended, even
            // when this notification arrived before any close was requested.
            self.has_child.set(false);
            settled = Some((success, code));
        }
        if let Some((success, code)) = settled {
            eprintln!("[nexus] companion exit success={success} code={code:?} (OS-confirmed)");
            // The OS confirmed the process ended. Report it truthfully, then
            // settle a requested close by hiding the window and quitting the
            // event loop normally (no force, no timer).
            self.controller.borrow_mut().companion_exit(ui, success, code);
            let requested = matches!(
                self.lifecycle.borrow().phase(),
                crate::lifecycle::Phase::Exited
            ) && self.close_requested.get();
            if requested {
                ui.set_shutdown_pending(false);
                let _ = ui.hide();
                let _ = slint::quit_event_loop();
            }
        }
        for message in self.wire.poll(64) {
            match message {
                WireMessage::Ready(ready) => {
                    let check = connection::verify_handshake(
                        true,
                        &ready.source_commit,
                        &ready.profile,
                        &ready.mode,
                        &self.expected_profile,
                        ready.implemented_methods.clone(),
                        ready.events.clone(),
                    );
                    eprintln!(
            "[nexus] ready: mode={} implemented={} events={} problem={:?}",
            ready.mode,
            ready.implemented_methods.len(),
            ready.events.len(),
            check.problem
        );
                    match check.problem {
                        None => {
                            self.set_connection(ui, Connection::Ready);
                            self.wire.set_ready(ready.clone());
                            self.controller.borrow_mut().companion_ready(ui, ready);
                            self.controller.borrow_mut().request_snapshot(ui, &self.wire);
                        }
                        Some(problem) => {
                            eprintln!("[nexus] handshake rejected: {problem}");
                            self.set_connection(ui, Connection::Rejected);
                            self.controller.borrow_mut().companion_rejected(ui, &problem);
                        }
                    }
                }
                WireMessage::Response { id, ok, result, error } => {
                    self.wire.complete_request(&id);
                    // Only the companion's own shutdown answer may advance the
                    // pending shutdown; a snapshot or read reply never does.
                    if id == "shutdown" {
                        let code=error.as_ref().and_then(|e|e["code"].as_str());
                        let download=error.as_ref().and_then(|e|e["downloadId"].as_str()).filter(|id|!id.is_empty()&&id.len()<=128&&id.bytes().all(|c|c.is_ascii_alphanumeric()||matches!(c,b'-'|b'_')));
                        if let Some(download)=download.filter(|_|!ok&&code==Some("ACTIVE_DOWNLOAD_CONFIRMATION")) {
                            if self.lifecycle.borrow_mut().shutdown_needs_review(&self.wire){
                                self.show_download_close_warning(ui,download);
                                continue;
                            }
                        }
                        let review=!ok&&code==Some("CLOUD_SAVE_WARNING");
                        if review&&self.lifecycle.borrow_mut().shutdown_needs_review(&self.wire){
                            self.close_requested.set(false);self.hidden_to_tray.set(false);ui.set_shutdown_pending(false);let _=ui.show();
                            ui.invoke_intent("cloud-warning-open".into(),"".into(),"".into());
                            continue;
                        }
                        self.lifecycle.borrow_mut().shutdown_answered();
                        ui.set_shutdown_can_force(true);
                        if !ok {
                            let reason = error.as_ref().and_then(|value| value.get("message"))
                                .and_then(serde_json::Value::as_str).unwrap_or("Launcher shutdown is not complete.");
                            let message = self.controller.borrow().lang().text(reason);
                            ui.set_shutdown_label(message.into());
                        }
                        continue;
                    }
                    self.controller.borrow_mut().response(ui, &self.wire, &id, ok, &result, error.as_ref());
                }
                WireMessage::Event { target, name, data, seq } => {
                    if target == "main" && *self.connection.borrow()==Connection::Ready {
                        if name==crate::download_notices::EVENT {
                            if let Some((title,body))=self.download_notices.borrow_mut().format(&data,self.controller.borrow().lang()) {
                                let _=crate::platform::notify_desktop(&title,&body);
                            }
                        } else {
                            self.controller.borrow_mut().event(ui, &name, &data, seq);
                        }
                    }
                }
                WireMessage::PlatformRequest { id, window, action, params } => {
                    if window != "main" {
                        let _ = self.wire.reply_platform(&id, Err(serde_json::json!({
                            "code": "UNKNOWN_WINDOW",
                            "message": "Only the main window is registered.",
                            "retryable": false,
                        })));
                        continue;
                    }
                    let reply = crate::platform::handle(ui, &self.wire, &action, &params);
                    let _ = self.wire.reply_platform(&id, reply);
                }
                WireMessage::Fault(problem) => {
                    eprintln!("[nexus] protocol fault: {problem}");
                    // A protocol fault ends the control channel exactly like EOF:
                    // mark the transport dead and WAIT for the real process exit.
                    self.wire.mark_closed();
                    self.lifecycle.borrow_mut().apply(crate::lifecycle::Event::ChannelEnded);
                    ui.set_shutdown_can_force(true);
                    self.set_connection(ui, Connection::Closed);
                    self.controller.borrow_mut().companion_closed(ui, &problem);
                }
                WireMessage::Closed => {
                    // EOF is NOT settlement: the companion may still be
                    // finalizing admitted work after the channel ended. Mark
                    // the transport dead (never used as an exit predicate) and
                    // wait for the OS exit.
                    self.wire.mark_closed();
                    self.lifecycle.borrow_mut().apply(crate::lifecycle::Event::ChannelEnded);
                    ui.set_shutdown_can_force(true);
                    self.set_connection(ui, Connection::Closed);
                    let _ = self.started;
                    self.controller.borrow_mut().companion_closed(ui, "");
                }
            }
        }
        if *self.connection.borrow()==Connection::Ready {
            let controller=self.controller.borrow();
            if let Some((title,body))=self.cloud_notice.borrow_mut().observe(controller.snapshot(),controller.lang()) {
                let _=crate::platform::notify_cloud_warning(&title,&body);
            }
            drop(controller);

        }
    }

    fn frame(&self, ui: &App) {
        {
            let mut controller = self.controller.borrow_mut();
            controller.poll_artwork(ui);
            controller.frame(ui, &self.wire);
        }
        self.controller.borrow_mut().repaint_if_artwork_changed(ui);
        // Geometry flush happens AFTER paint, from an independent queue, so it
        // never re-enters a borrowed controller.
        let pending: Vec<crate::controller::FocusRectDto> = GEOMETRY_QUEUE
            .with(|slot| slot.borrow().as_ref().map(|queue| queue.lock().map(|mut pending| pending.drain(..).collect()).unwrap_or_default()))
            .unwrap_or_default();
        #[cfg(debug_assertions)]
        INSTALL_PROBE.with(|slot| {
            if let Some(probe) = slot.borrow_mut().as_mut() { probe.inspect(ui, &pending); }
        });
        {
            let mut controller = self.controller.borrow_mut();
            for rect in pending {
                controller.publish_geometry(rect);
            }
            controller.flush_geometry();
            ui.global::<crate::generated::Focus>().set_focused(controller.focused);
        }
        let reveal=self.controller.borrow_mut().take_focus_reveal(ui);
        self.apply_input_from(ui,reveal,true);
        // Real pad frames: polled from the platform pad backend; no synthetic
        // input, no fake device.
        self.poll_pad(ui);
    }

    /// Applies the OS menu to the existing window, never a second launcher.
    fn poll_tray(&self, ui: &App) {
        let intents = TRAY.with(|slot| slot.borrow().as_ref().map(|tray| tray.poll())).unwrap_or_default();
        for intent in intents {
            eprintln!("[nexus-tray] applied={intent:?}");
            self.apply_tray_intent(ui, intent);
        }
    }

    fn apply_tray_intent(&self, ui: &App, intent: crate::platform::tray::TrayIntent) {
        use crate::platform::tray::TrayIntent;
        match intent {
            TrayIntent::Open(page) if !self.close_requested.get() => {
                self.shortcut_promoted.set(true);
                self.show_launcher(ui);
                let mut controller = self.controller.borrow_mut();
                if *self.connection.borrow() == Connection::Ready && controller.has_snapshot() {
                    controller.navigate_live(ui, &self.wire, page.key());
                } else {
                    // Bootstrap reads the selected page when the first snapshot arrives.
                    controller.navigate(ui, page.key());
                }
            }
            TrayIntent::Show if !self.close_requested.get() => {
                self.shortcut_promoted.set(true);
                self.show_launcher(ui);
            }
            TrayIntent::Open(_) | TrayIntent::Show => (),
            TrayIntent::Hide => {
                if self.can_hide_to_tray() && ui.hide().is_ok() {
                    self.hidden_to_tray.set(true);
                    self.window_visible.set(false);
                }
            }
            TrayIntent::WatcherOffline => {
                if self.hidden_to_tray.get() && !self.close_requested.get() && ui.show().is_ok() {
                    self.hidden_to_tray.set(false);
                    self.window_visible.set(true);
                }
                let mut ctrl = self.controller.borrow_mut();
                ctrl.set_tray_capability(crate::platform::tray::TrayCapability::NoWatcher);
                ctrl.paint(ui);
            }
            TrayIntent::WatcherOnline => {
                let mut ctrl = self.controller.borrow_mut();
                ctrl.set_tray_capability(crate::platform::tray::TrayCapability::Published);
                ctrl.paint(ui);
            }
            // Quit goes through the same ownership-aware close path as the
            // window button; never a kill.
            TrayIntent::Quit => {
                // Keep the existing finalization view/tick visible until the
                // owned child actually exits; never hide/force-exit pending work.
                if matches!(self.request_close(ui), slint::CloseRequestResponse::HideWindow) {
                    let _ = ui.hide();
                } else {
                    let _ = ui.show();
                }
            }
        }
    }

    /// Correlates finished dialogs to their requests and records the real
    /// outcome for the UI (selection or cancel — never a fake empty success).
    fn poll_chooser(&self, ui: &App) {
        for (id, outcome) in crate::platform::poll_chooser() {
            if !self.close_requested.get() {
                let connected = *self.connection.borrow() == Connection::Ready;
                self.controller.borrow_mut().chooser_result(ui, &self.wire, id, outcome, connected);
            }
        }
    }

    /// Reads real connected pads (standard mapping) and applies decoded actions.
    fn poll_pad(&self, ui: &App) {
        // Open the real pads once (bounded hot-plug refresh inside `Pads`); a
        // permission/absence result is reported as a capability, never a fake
        // device.
        let existing = PADS.with(|slot| slot.borrow_mut().take());
        let mut owned = match existing {
            Some(state) => state,
            None => {
                let pads = crate::platform::pad::Pads::open();
                self.controller.borrow_mut().set_pad_capability(pads.capability());
                (pads, crate::platform::pad::PadState::default())
            }
        };
        let (pads, state) = (&mut owned.0, &mut owned.1);
        if state.pad_mode&&!ui.get_pad(){
            state.pad_mode=false;self.controller.borrow_mut().pad_mode=false;
            state.reset();
        }
        // Read actual window focus/visibility *before* using any raw evdev frame.
        let active=ACTIVITY.with(|slot|slot.borrow().as_ref().map(|v|v.get())).unwrap_or_else(||self.window_active.get());
        let visible=VISIBILITY.with(|slot|slot.borrow().as_ref().map(|v|v.get())).unwrap_or_else(||self.window_visible.get());
        self.window_active.set(active);self.window_visible.set(visible);
        let interactive=active&&visible&&!self.close_requested.get();
        let text_entry=self.controller.borrow().text_entry_active(ui);
        let now=Instant::now();
        let elapsed=state.last_poll.replace(now).map(|before|now.saturating_duration_since(before).as_secs_f32().min(0.040)).unwrap_or(0.);
        let frames=pads.poll();
        self.controller.borrow_mut().set_pad_capability(pads.capability());
        if frames.is_empty() && state.pad_mode {
            // Only the device backend knows an unplug; idle pads still have a frame.
            state.pad_mode=false;self.controller.borrow_mut().input_mode_changed(ui,false);
        }
        let selected=state.decode(frames,now,interactive,text_entry);
        let use_pad=selected.is_some();
        if use_pad{state.pad_mode=true;}
        PADS.with(|slot|slot.borrow_mut().replace(owned));
        let Some((action,stick))=selected else{return;};
        // Back exits the search editor even before a query has suggestions.
        // Other keyboard sessions still consume Back without closing a layer.
        if text_entry {
            if action!=Some(crate::input::PadAction::Back){return;}
            let search=self.keyboard.borrow().field()==Some(1010) && ui.get_editing_search();
            self.end_keyboard(ui);
            if !search{return;}
        }
        let effect={let mut c=self.controller.borrow_mut();if !ui.get_pad(){c.input_mode_changed(ui,true);}action.and_then(|action|c.pad_action(ui,&self.wire,action))};
        self.apply_input_from(ui,effect,true);
        if stick!=0. && elapsed>0. {self.controller.borrow().scroll_pad_view(ui,stick*elapsed*750.);}
    }

    fn keyboard_window(&self,ui:&App)->bool {
        use slint::winit_030::WinitWindowAccessor as _;
        let visible=VISIBILITY.with(|slot|slot.borrow().as_ref().is_some_and(|visible|visible.get()));
        visible && !self.close_requested.get() && !self.hidden_to_tray.get()
            && ui.window().with_winit_window(|window|window.has_focus() && window.is_minimized()!=Some(true))==Some(true)
    }
    fn probe_keyboard(&self,ui:&App,gesture:crate::platform::steam_keyboard::Gesture) {
        if !self.keyboard_window(ui) {return;}
        let token=self.keyboard.borrow_mut().begin(gesture,Instant::now());
        if let Some(token)=token {ui.global::<crate::generated::Focus>().set_keyboard_probe(token);}
    }
    fn clear_keyboard_gate(&self,ui:&App) {
        ui.set_text_entry_active(false);
        PADS.with(|slot|{if let Some((_,state))=slot.borrow_mut().as_mut(){state.reset();}});
    }
    fn end_keyboard(&self,ui:&App) {
        if self.keyboard.borrow_mut().end() {self.clear_keyboard_gate(ui);}
    }
    fn apply_input(&self,ui:&App,effect:Option<crate::controller::UiInput>){self.apply_input_from(ui,effect,false);}
    fn apply_input_from(&self,ui:&App,effect:Option<crate::controller::UiInput>,pad:bool){use crate::controller::UiInput;match effect{
        Some(UiInput::Scroll(distance))=>{ self.controller.borrow().scroll_pad_view(ui,distance); },
        Some(UiInput::Activate(id,generation))=>{let rect=self.controller.borrow().activation_rect(id,generation,ui);if let Some(rect)=rect{activate_scene_control(ui,id,rect);
            if pad {self.probe_keyboard(ui,crate::platform::steam_keyboard::Gesture{id:Some(id),x:(rect.left+rect.right)/2.,y:(rect.top+rect.bottom)/2.});}
        }},
        Some(UiInput::Reveal(from,to))=>{let size=ui.window().size().to_logical(ui.window().scale_factor());let margin=if ui.get_pad(){ui.get_pad_bottom_inset()+10.}else{20.};let edge=if ui.get_narrow_sidebar(){82.}else{242.};let overlay=ui.get_dialog_open()||ui.get_menu_open()||ui.get_content_open()||ui.get_gallery_open();let sidebar=!overlay&&to.right<=edge;let left=if overlay||sidebar{0.}else{edge};let right=if sidebar{edge}else{size.width};let dx=if to.left<left+8.{left+8.-to.left}else if to.right>right-8.{right-8.-to.right}else{0.};let upper=if pad&&!overlay&&!sidebar&&(ui.get_page()!="home"||ui.get_detail_open()){72.}else{10.};let dy=if to.top<upper{upper-to.top}else if to.bottom>size.height-margin{size.height-margin-to.bottom}else{0.};let mut dy=dy;
          if pad&&dy!=0.&&(overlay||!sidebar){self.controller.borrow().scroll_pad_view(ui,-dy);dy=0.;}
          if (!pad||!overlay)&&(dx!=0.||dy!=0.){let position=slint::LogicalPosition::new(((from.left+from.right)/2.).clamp(left+8.,(right-8.).max(left+8.)),((from.top+from.bottom)/2.).clamp(12.,(size.height-margin).max(12.)));let _=ui.window().dispatch_event_with_result(slint::platform::WindowEvent::PointerScrolled{position,delta_x:dx,delta_y:dy});}},None=>(),}}

    fn set_connection(&self, ui: &App, next: Connection) {
        if *self.connection.borrow() != next {
            *self.connection.borrow_mut() = next;
            self.controller.borrow_mut().set_connection(ui, next);
        }
    }

    /// Normal quit already used the consent flow. If the event loop returns
    /// unexpectedly, close the pipe so Core can settle owned work without a UI.
    /// Never auto-confirm the current download or kill on a timer.
    fn close_and_wait(&self) {
        if !self.has_child.get() {
            return;
        }
        self.wire.close_input_after_window_exit();
        // The cached OS exit record is the single truth: if the tick already
        // observed the exit there is nothing left to wait for.
        if let Some(record) = self.lifecycle.borrow().exit() {
            eprintln!("[nexus] companion exit already observed: success={}", record.success);
            return;
        }
        // Otherwise wait for the watcher's ACTUAL exit status. EOF never
        // settles: the companion may still be finalizing admitted work.
        let mut waited = std::time::Duration::ZERO;
        loop {
            match self.exit_rx.borrow().recv_timeout(std::time::Duration::from_millis(200)) {
                Ok((success, code)) => {
                    self.lifecycle.borrow_mut().apply(crate::lifecycle::Event::ProcessExited { success });
                    eprintln!("[nexus] companion exit success={success} code={code:?} after {waited:?} of wait (no timeout signal)");
                    return;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    waited += std::time::Duration::from_millis(200);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

/// Forward controller activation only into this window's actual scene. There
/// are no global desktop clicks and no alternate per-control business table.
pub(crate) fn activate_scene_control(ui:&App,id:i32,rect:crate::input::Rect){crate::scene_input::activate(ui,id,rect);}

#[cfg(test)]
mod tray_tests {
    use super::*;
    use crate::platform::tray::{TrayCapability, TrayIntent, TrayPage};
    use slint::platform::{software_renderer::{MinimalSoftwareWindow, RepaintBufferType}, Platform, PlatformError, WindowAdapter};
    use std::cell::Cell;

    struct FixturePlatform(Rc<MinimalSoftwareWindow>, Rc<Cell<Duration>>);
    impl Platform for FixturePlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> { Ok(self.0.clone()) }
        fn duration_since_start(&self) -> Duration { self.1.get() }
    }

    fn fixture_host(connection: Connection) -> (Rc<Host>, std::sync::mpsc::Receiver<Vec<u8>>) {
        let (wire, requests) = Wire::capturing_for_tests();
        let (_exited, exit_rx) = std::sync::mpsc::channel();
        let controller = Controller::new(Lang::new("en"));
        let host = Host {
            wire, controller: RefCell::new(controller), exit_rx: RefCell::new(exit_rx),
            lifecycle: RefCell::new(crate::lifecycle::Lifecycle::new()),
            force_tx: None, has_child: Cell::new(true), close_requested: Cell::new(false),
            component_restart: Cell::new(false), component_restart_allowed: false,
            hidden_to_tray: Cell::new(false), shortcut_promoted: Cell::new(false), window_active: Cell::new(false), window_visible: Cell::new(true),
            connection: RefCell::new(connection), expected_profile: "inert".into(),
            keyboard: RefCell::default(), download_notices: RefCell::default(), cloud_notice: RefCell::default(), started: Instant::now(),
        };
        (Rc::new(host), requests)
    }

    #[test]
    fn interface_card_saves_desktop_language_and_controller_scale_together() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(FixturePlatform(window, Rc::new(Cell::new(Duration::ZERO))))).unwrap();
        let ui = App::new().unwrap();
        ui.show().unwrap();
        let (host, requests) = fixture_host(Connection::Ready);
        let mut controller = host.controller.borrow_mut();
        use serde_json::json;
        let snapshot=json!({"settings":{"firstRunCompleted":true,"interfaceLanguage":"en","interfaceScalePercent":0},
            "editableSettings":["interfaceLanguage","interfaceScalePercent"]});
        controller.implemented.push("update-settings".into());
        controller.apply_snapshot(&ui,&snapshot);
        controller.intent(&ui,&host.wire,"inert",&Connection::Ready,"navigate","settings","");
        assert_eq!(ui.get_page(),"settings");
        assert_eq!(ui.get_settings_interface_title(),"Interface settings");
        assert_eq!(ui.get_settings_save_language(),"Save");
        assert_eq!(ui.get_settings_scale_value(),"System default");
        let language = crate::domain::json::language_display_name("de");
        controller.intent(&ui,&host.wire,"inert",&Connection::Ready,"settings-language-select","",&language);
        controller.intent(&ui,&host.wire,"inert",&Connection::Ready,"settings-scale-menu","","");
        controller.intent(&ui,&host.wire,"inert",&Connection::Ready,"picker-pick","150","");
        assert_eq!(ui.get_settings_scale_value(),"150%");
        controller.apply_snapshot(&ui,&snapshot);
        assert_eq!(ui.get_settings_scale_value(),"150%");
        assert!(requests.try_recv().is_err());
        controller.intent(&ui,&host.wire,"inert",&Connection::Ready,"settings-save-interface","","");
        let frame:serde_json::Value=serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap();
        assert_eq!(frame["method"],"update-settings");
        assert_eq!(frame["args"],json!([{"interfaceLanguage":"de","interfaceScalePercent":150}]));
        assert!(ui.get_settings_interface_saving());
        controller.intent(&ui,&host.wire,"inert",&Connection::Ready,"settings-save-interface","","");
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn tray_pages_restore_existing_window_use_live_routes_and_respect_pending_quit() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(FixturePlatform(window, Rc::new(Cell::new(Duration::ZERO))))).unwrap();
        let ui = App::new().unwrap();
        ui.show().unwrap();
        // A visible software fixture has no native focus, and Hide must not
        // rely on a compositor event or on the presence of a controller.
        assert_eq!(notification_window_state(&ui), (true, false));
        let (host, requests) = fixture_host(Connection::Connecting);
        host.controller.borrow_mut().set_tray_capability(TrayCapability::Published);
        host.apply_tray_intent(&ui, TrayIntent::Hide);
        assert!(host.hidden_to_tray.get());
        assert_eq!(notification_window_state(&ui), (false, false));
        host.apply_tray_intent(&ui, TrayIntent::Open(TrayPage::Library));
        assert_eq!(ui.get_page(), "library");
        assert!(host.window_visible.get() && !host.hidden_to_tray.get() && host.shortcut_promoted.get());
        assert!(requests.try_recv().is_err());
        {
            let mut ctrl = host.controller.borrow_mut();
            ctrl.implemented.push("catalog-featured".into());
            ctrl.apply_snapshot(&ui, &serde_json::json!({"settings":{"firstRunCompleted":true}}));
        }
        *host.connection.borrow_mut() = Connection::Ready;
        host.apply_tray_intent(&ui, TrayIntent::Open(TrayPage::Store));
        assert_eq!(ui.get_page(), "store");
        let next = || -> serde_json::Value { serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap() };
        assert_eq!(next()["method"], "catalog-featured");
        host.apply_tray_intent(&ui, TrayIntent::Open(TrayPage::Home));
        assert_eq!(ui.get_page(), "home");
        host.apply_tray_intent(&ui, TrayIntent::Open(TrayPage::Settings));
        host.apply_tray_intent(&ui, TrayIntent::Hide);
        host.apply_tray_intent(&ui, TrayIntent::Show);
        assert_eq!(ui.get_page(), "settings");
        assert!(host.window_visible.get());
        assert!(requests.try_recv().is_err());
        host.apply_tray_intent(&ui, TrayIntent::Quit);
        assert!(ui.get_shutdown_pending() && host.close_requested.get() && host.has_child.get());
        let request=next();
        assert_eq!(request["method"], "shutdown");
        assert_eq!(request["args"],serde_json::json!([]));
        assert!(!ui.get_shutdown_can_force());
        assert!(host.lifecycle.borrow_mut().shutdown_needs_review(&host.wire));
        host.show_download_close_warning(&ui,"test-download");
        assert!(ui.get_dialog_open() && !host.close_requested.get());
        host.apply_tray_intent(&ui,TrayIntent::Quit);
        assert!(requests.try_recv().is_err(),"A second Quit isn't confirmation");
        assert!(host.confirm_download_close(&ui));
        let request=next();
        assert_eq!(request["method"], "shutdown");
        assert_eq!(request["args"],serde_json::json!(["test-download"]));
        assert!(host.close_requested.get() && !ui.get_shutdown_can_force());
        host.apply_tray_intent(&ui, TrayIntent::Open(TrayPage::Home));
        assert_eq!(ui.get_page(), "settings");
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn settings_quit_is_controller_reachable_and_reuses_safe_download_confirmation() {
        use crate::input::{Direction, PadAction};
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(FixturePlatform(window.clone(), clock.clone()))).unwrap();
        let ui = App::new().unwrap();
        let (host, requests) = fixture_host(Connection::Ready);
        wire_host_callbacks(&ui, &host);
        window.set_size(slint::PhysicalSize::new(1280, 800));
        ui.show().unwrap();
        {
            let mut c = host.controller.borrow_mut();
            c.page = "settings".into();
            c.implemented.extend(["prepare-steam-shortcut", "add-to-steam"].map(str::to_owned));
            c.set_tray_capability(TrayCapability::Published);
            c.input_mode_changed(&ui, true);
            c.apply_snapshot(&ui, &serde_json::json!({"settings":{"firstRunCompleted":true,"closeToTray":true}}));
        }
        let mut pixels = vec![slint::Rgb8Pixel::default(); 1280 * 800];
        let mut draw = || {
            for _ in 0..5 {
                clock.set(clock.get() + Duration::from_millis(40));
                slint::platform::update_timers_and_animations();
                window.draw_if_needed(|r| { r.render(&mut pixels, 1280); });
                let mut c = host.controller.borrow_mut();
                GEOMETRY_QUEUE.with(|slot| {
                    for rect in slot.borrow().as_ref().unwrap().lock().unwrap().drain(..) {
                        c.publish_geometry(rect);
                    }
                });
                c.flush_geometry();
                ui.global::<crate::generated::Focus>().set_focused(c.focused);
            }
        };
        let press = |action| {
            let effect = host.controller.borrow_mut().pad_action(&ui, &host.wire, action);
            host.apply_input(&ui, effect);
        };
        let next = || -> serde_json::Value { serde_json::from_slice(&requests.try_recv().unwrap()[4..]).unwrap() };
        draw();
        assert_eq!(ui.get_settings_launcher_quit_label(), "Quit Nexus");
        {
            let mut c = host.controller.borrow_mut();
            let steam = c.registry.rect(6121).unwrap();
            let quit = c.registry.rect(6125).unwrap();
            assert_eq!(steam.top, quit.top);
            assert!(steam.right < quit.left);
            c.focus_moved(&ui, 6121);
        }
        press(PadAction::Direction(Direction::Right));
        assert_eq!(host.controller.borrow().focused, 6125);
        press(PadAction::Accept);
        assert!(host.close_requested.get() && ui.get_shutdown_pending());
        assert!(!host.hidden_to_tray.get());
        let request = next();
        assert_eq!(request["method"], "shutdown");
        assert_eq!(request["args"], serde_json::json!([]));

        let warning = || {
            assert!(host.lifecycle.borrow_mut().shutdown_needs_review(&host.wire));
            host.show_download_close_warning(&ui, "owned-download");
        };
        warning();
        draw();
        assert_eq!(host.controller.borrow().focused, 8800, "default to Keep Nexus open");
        press(PadAction::Accept);
        draw();
        assert!(!ui.get_dialog_open() && !host.close_requested.get());
        assert!(requests.try_recv().is_err());

        assert_eq!(host.controller.borrow().focused, 6125);
        press(PadAction::Accept);
        assert_eq!(next()["args"], serde_json::json!([]));
        warning();
        draw();
        press(PadAction::Direction(Direction::Right));
        assert_eq!(host.controller.borrow().focused, 8830);
        press(PadAction::Accept);
        let request = next();
        assert_eq!(request["method"], "shutdown");
        assert_eq!(request["args"], serde_json::json!(["owned-download"]));
        assert!(ui.get_shutdown_pending() && !ui.get_shutdown_can_force());
    }
}
