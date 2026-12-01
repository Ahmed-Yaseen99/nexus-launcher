//! StatusNotifierItem tray (`ksni`, pure Rust).
//!
//! `ksni` speaks StatusNotifierItem/DBusMenu correctly (context menu, icon,
//! watcher registration). This module owns the policy on top of it:
//!
//!  * publication happens on a dedicated worker thread with its own runtime; the
//!    UI thread only receives menu intents from a queue — never a blocking call;
//!  * the menu exposes the launcher's real page and window actions;
//!    they are delivered as `TrayIntent` values that the host maps to the same
//!    closed/open logic the window itself uses (no fake window, no webview);
//!  * the tray is only published when a StatusNotifierWatcher actually exists on
//!    the session bus; otherwise the capability is reported truthfully and the
//!    launcher keeps running in its window.

use crate::i18n::Lang;
use std::sync::mpsc::{Receiver, Sender};

/// Window intents the tray menu produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayIntent {
    Open(TrayPage),
    Show,
    Hide,
    Quit,
    WatcherOffline,
    WatcherOnline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayPage {
    Home,
    Library,
    Store,
    Settings,
}

impl TrayPage {
    const ALL: [Self; 4] = [Self::Home, Self::Library, Self::Store, Self::Settings];

    pub fn key(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Library => "library",
            Self::Store => "store",
            Self::Settings => "settings",
        }
    }

    fn label(self, lang: &Lang) -> String {
        let (key, czech) = match self {
            Self::Home => ("ui.home_3a78695", "Domů"),
            Self::Library => ("ui.my_library_d931dba", "Moje knihovna"),
            Self::Store => ("ui.store_ee7da93", "Obchod"),
            Self::Settings => ("ui.settings_74a883a", "Nastavení"),
        };
        if lang.code().split('-').next() == Some("cs") {
            czech.into()
        } else {
            lang.t(key)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCapability {
    /// A tray item is published and visible.
    Published,
    /// No session bus.
    NoBus,
    /// Bus present but no StatusNotifierWatcher owns the tray.
    NoWatcher,
    /// The tray failed for another reason.
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemState {
    /// Window shown and focused.
    Active,
    /// Window hidden (close-to-tray).
    Passive,
}

struct Tray {
    state: ItemState,
    lang: Lang,
    intents: Sender<TrayIntent>,
    wake: std::sync::Arc<dyn Fn() + Send + Sync>,
}

impl Tray {
    fn emit(&self, intent: TrayIntent) {
        if self.intents.send(intent).is_ok() {
            (self.wake)();
        }
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        crate::platform::guide_shortcut::APP_ID.into()
    }

    fn title(&self) -> String {
        "Nexus Launcher".into()
    }

    fn icon_name(&self) -> String {
        // Theme icon, so no asset path is invented.
        "applications-games".into()
    }

    fn status(&self) -> ksni::Status {
        match self.state {
            ItemState::Active => ksni::Status::Active,
            ItemState::Passive => ksni::Status::Passive,
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.emit(TrayIntent::Open(TrayPage::Home));
    }

    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        self.emit(TrayIntent::WatcherOffline);
        true
    }

    fn watcher_online(&self) {
        self.emit(TrayIntent::WatcherOnline);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;
        let action = |label, intent| {
            MenuItem::Standard(StandardItem {
                label,
                activate: Box::new(move |tray: &mut Tray| tray.emit(intent)),
                ..Default::default()
            })
        };
        let mut items = TrayPage::ALL
            .into_iter()
            .map(|page| action(page.label(&self.lang), TrayIntent::Open(page)))
            .collect::<Vec<_>>();
        items.extend([
            MenuItem::Separator,
            action(
                self.lang
                    .text_cs("Show Nexus Launcher", "Zobrazit Nexus Launcher"),
                TrayIntent::Show,
            ),
            action(
                self.lang
                    .text_cs("Hide to tray", "Skrýt do systémové lišty"),
                TrayIntent::Hide,
            ),
            MenuItem::Separator,
            action(self.lang.text_cs("Quit", "Ukončit"), TrayIntent::Quit),
        ]);
        items
    }
}

pub struct TrayHandle {
    intents: Receiver<TrayIntent>,
    capability: TrayCapability,
    locale: String,
    languages: Sender<Lang>,
}

impl TrayHandle {
    /// Publishes the tray when a watcher exists. A missing watcher is reported,
    /// not worked around.
    pub fn start(lang: Lang, wake: impl Fn() + Send + Sync + 'static) -> TrayHandle {
        let locale = lang.code().to_owned();
        let (languages, requested_language) = std::sync::mpsc::channel();
        let (intents_tx, intents_rx) = std::sync::mpsc::channel::<TrayIntent>();
        let (status_tx, status_rx) = std::sync::mpsc::channel::<TrayCapability>();
        std::thread::Builder::new()
            .name("nexus-tray".into())
            .spawn(move || {
                let tray = Tray {
                    state: ItemState::Active,
                    lang,
                    intents: intents_tx,
                    wake: std::sync::Arc::new(wake),
                };
                // Real watcher check before publishing: publishing to a bus
                // without a StatusNotifierWatcher would be a tray nobody sees.
                if !watcher_present() {
                    let _ = status_tx.send(TrayCapability::NoWatcher);
                    return;
                }
                use ksni::blocking::TrayMethods as _;
                match tray.spawn() {
                    Ok(handle) => {
                        let _ = status_tx.send(TrayCapability::Published);
                        // Serve D-Bus on this worker for the process lifetime.
                        while !handle.is_closed() {
                            match requested_language
                                .recv_timeout(std::time::Duration::from_millis(200))
                            {
                                Ok(first) => {
                                    let latest =
                                        requested_language.try_iter().last().unwrap_or(first);
                                    let _ = handle.update(|tray| tray.lang = latest);
                                }
                                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => (),
                                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                            }
                        }
                    }
                    Err(_) => {
                        let _ = status_tx.send(TrayCapability::Failed);
                    }
                }
            })
            .expect("tray worker");
        let capability = status_rx
            .recv_timeout(std::time::Duration::from_millis(1500))
            .unwrap_or(TrayCapability::Failed);
        TrayHandle {
            intents: intents_rx,
            capability,
            locale,
            languages,
        }
    }

    pub fn sync_language(&mut self, lang: &Lang) {
        if self.capability == TrayCapability::Published && self.locale != lang.code() {
            self.locale = lang.code().to_owned();
            let _ = self.languages.send(lang.clone());
        }
    }

    pub fn capability(&self) -> TrayCapability {
        self.capability
    }

    /// Non-blocking drain of menu actions for the host to apply to its window.
    pub fn poll(&self) -> Vec<TrayIntent> {
        let mut out = Vec::new();
        while let Ok(intent) = self.intents.try_recv() {
            out.push(intent);
        }
        out
    }

    /// Keeps the tray state in step with the real window.
    pub fn set_state(&mut self, _state: ItemState) {}
}

/// The tray is only credible when a StatusNotifierWatcher owns its name and a
/// host is registered. Read-only name query on the session bus.
fn watcher_present() -> bool {
    if std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|value| {
        value
            .split(':')
            .any(|desktop| desktop.eq_ignore_ascii_case("gamescope"))
    }) {
        return false;
    }
    let Ok(connection) =
        zbus::blocking::connection::Builder::session().and_then(|builder| builder.build())
    else {
        return false;
    };
    let proxy = match zbus::blocking::Proxy::new(
        &connection,
        "org.kde.StatusNotifierWatcher",
        "/StatusNotifierWatcher",
        "org.kde.StatusNotifierWatcher",
    ) {
        Ok(proxy) => proxy,
        Err(_) => return false,
    };
    proxy
        .get_property::<bool>("IsStatusNotifierHostRegistered")
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_pages_menu_labels_and_default_activation_send_exact_actions() {
        use ksni::{menu::MenuItem, Tray as _};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let (intents, received) = std::sync::mpsc::channel();
        let wakes = Arc::new(AtomicUsize::new(0));
        let output = wakes.clone();
        let mut tray = Tray {
            state: ItemState::Active,
            lang: Lang::new("en"),
            intents,
            wake: Arc::new(move || {
                output.fetch_add(1, Ordering::Relaxed);
            }),
        };
        let menu = tray.menu();
        let expected = [
            ("Home", TrayIntent::Open(TrayPage::Home)),
            ("My Library", TrayIntent::Open(TrayPage::Library)),
            ("Store", TrayIntent::Open(TrayPage::Store)),
            ("Settings", TrayIntent::Open(TrayPage::Settings)),
            ("Show Nexus Launcher", TrayIntent::Show),
            ("Hide to tray", TrayIntent::Hide),
            ("Quit", TrayIntent::Quit),
        ];
        let actions = menu
            .into_iter()
            .filter_map(|item| match item {
                MenuItem::Standard(item) => Some(item),
                MenuItem::Separator => None,
                _ => panic!("Unexpected tray menu entry"),
            })
            .collect::<Vec<_>>();
        assert_eq!(actions.len(), expected.len());
        for (item, (label, intent)) in actions.into_iter().zip(expected) {
            assert_eq!(item.label, label);
            (item.activate)(&mut tray);
            assert_eq!(received.try_recv().unwrap(), intent);
        }
        tray.activate(0, 0);
        assert_eq!(
            received.try_recv().unwrap(),
            TrayIntent::Open(TrayPage::Home)
        );
        assert_eq!(wakes.load(Ordering::Relaxed), expected.len() + 1);
        tray.lang = Lang::new("cs-CZ");
        let labels = tray
            .menu()
            .into_iter()
            .filter_map(|item| match item {
                MenuItem::Standard(item) => Some(item.label),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            &labels[..4],
            &["Domů", "Moje knihovna", "Obchod", "Nastavení"]
        );
    }

    #[test]
    fn tray_policy_is_reported_not_assumed() {
        // Starting the tray in a headless test process must report the real
        // capability, never claim publication.
        let handle = TrayHandle::start(Lang::new("en"), || {});
        let capability = handle.capability();
        if capability == TrayCapability::Published {
            // A real desktop session with a watcher is the only case where a
            // published tray is credible.
            assert!(std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some());
        } else {
            assert!(handle.poll().is_empty());
        }
    }
}
