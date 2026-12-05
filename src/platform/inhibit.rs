//! One desktop Idle inhibitor owned by a running game, not by the UI or IPC.
use std::{collections::HashMap, io, thread, time::Duration};
use tokio::{sync::oneshot, time::timeout};
use zbus::connection::{Builder, Connection};
use zbus::zvariant::{OwnedObjectPath, Value};

const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const ROOT: &str = "/org/freedesktop/portal/desktop";
const INHIBIT: &str = "org.freedesktop.portal.Inhibit";
const REQUEST: &str = "org.freedesktop.portal.Request";
const TOKEN: &str = "nexus_game_idle";
const REASON: &str = "Nexus Launcher is running a game";
const IDLE: u32 = 8;

pub(crate) struct GameDisplay {
    release: Option<oneshot::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl GameDisplay {
    pub(crate) fn start() -> Option<Self> {
        // A headless Core without any session bus must not try to start one.
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none()
            && std::env::var_os("XDG_RUNTIME_DIR").is_none()
        {
            return None;
        }
        Self::spawn(Builder::session().ok()?).ok()
    }

    fn spawn(builder: Builder<'static>) -> io::Result<Self> {
        let (tx, rx) = oneshot::channel();
        let worker = thread::Builder::new()
            .name("nexus-game-display".into())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                runtime.block_on(run(builder, rx));
            })?;
        Ok(Self {
            release: Some(tx),
            worker: Some(worker),
        })
    }

    #[cfg(test)]
    pub(crate) fn fixture(address: &str) -> Self {
        Self::spawn(Builder::address(address).unwrap()).unwrap()
    }

    pub(crate) fn release(&mut self) {
        if let Some(release) = self.release.take() {
            let _ = release.send(());
        }
    }
}

impl Drop for GameDisplay {
    fn drop(&mut self) {
        self.release();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn predicted_path(connection: &Connection) -> Option<String> {
    let sender = connection
        .unique_name()?
        .as_str()
        .strip_prefix(':')?
        .replace('.', "_");
    Some(format!("{ROOT}/request/{sender}/{TOKEN}"))
}

async fn run(builder: Builder<'static>, mut stop: oneshot::Receiver<()>) {
    let connection = tokio::select! {
        biased;
        _ = &mut stop => return,
        result = timeout(Duration::from_secs(1), builder.build()) => match result {
            Ok(Ok(connection)) => connection,
            _ => { eprintln!("[nexus] Could not connect to the desktop display inhibitor."); return; }
        },
    };
    if !matches!(stop.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
        return;
    }

    // The Inhibit method returns the Request handle directly. It need not send
    // a Response signal; waiting for one can prevent cancellation/teardown.
    // One dedicated connection owns one handle and is disconnected on every exit.
    let options = HashMap::from([
        ("handle_token", Value::from(TOKEN)),
        ("reason", Value::from(REASON)),
    ]);
    let outcome = timeout(
        Duration::from_secs(2),
        connection.call_method(
            Some(DESKTOP),
            ROOT,
            Some(INHIBIT),
            "Inhibit",
            &("", IDLE, options),
        ),
    )
    .await;
    let handle = match outcome {
        Ok(Ok(message)) => message
            .body()
            .deserialize::<OwnedObjectPath>()
            .ok()
            .and_then(|handle| {
                handle
                    .as_str()
                    .starts_with(&format!("{ROOT}/request/"))
                    .then(|| handle.to_string())
            }),
        _ => None,
    };
    if handle.is_some() {
        let _ = stop.await;
    } else {
        eprintln!("[nexus] Could not inhibit display sleep for the running game.");
    }
    // A timeout may happen after the portal received the request. Its scoped
    // predictable handle (Request API) is the only permissible fallback.
    let cleanup = handle.clone().or_else(|| predicted_path(&connection));
    if let Some(path) = cleanup {
        let result = timeout(
            Duration::from_secs(1),
            connection.call_method(Some(DESKTOP), path.as_str(), Some(REQUEST), "Close", &()),
        )
        .await;
        if handle.is_some() && !matches!(result, Ok(Ok(_))) {
            eprintln!("[nexus] Could not confirm release of the game display inhibitor.");
        }
    }
    let _ = timeout(Duration::from_millis(250), connection.close()).await;
}

#[cfg(test)]
#[path = "inhibit_tests.rs"]
pub(crate) mod tests;
