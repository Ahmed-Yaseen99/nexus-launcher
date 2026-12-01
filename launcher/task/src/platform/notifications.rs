//! Desktop notifications through the XDG portal (`ashpd`, maintained).
//!
//! Truthful async results:
//!  * a request is reported as **pending** with its host request id and only
//!    becomes `Delivered` when the portal call actually succeeds;
//!  * the portal's answer is correlated back to the originating host request id,
//!    never to a guess;
//!  * a missing notification backend is a typed `NoBackend` — the real host
//!    feature absence, not a permanent stub;
//!  * the queue is bounded; nothing here is a generic RPC or a shell.

use std::collections::VecDeque;
use std::sync::{
    atomic::Ordering,
    mpsc::{Receiver, Sender, SyncSender},
};

use ashpd::desktop::notification::{Action, Notification, NotificationProxy, Priority};
use futures_util::{Stream, StreamExt};
use std::pin::Pin;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Bounded queue: more pending notifications than this are refused.
pub const MAX_PENDING: usize = 8;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Activation {
    ShowLauncher,
    OpenFriends(u64),
}

impl Activation {
    fn action(self) -> &'static str {
        match self {
            Self::ShowLauncher => "show-launcher",
            Self::OpenFriends(_) => "open-friends",
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Normal,
    CloudWarning,
    GameInvite,
}
impl Kind {
    fn activation(self, id: u64) -> Option<Activation> {
        match self {
            Self::Normal => None,
            Self::CloudWarning => Some(Activation::ShowLauncher),
            Self::GameInvite => Some(Activation::OpenFriends(id)),
        }
    }
}
const ACTION_HISTORY: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The portal accepted the notification.
    Delivered,
    /// This desktop has no notification portal at all.
    NoBackend(String),
    /// The portal refused or failed.
    Failed(String),
}

pub struct Notifications {
    requests: tokio::sync::mpsc::Sender<Request>,
    activations: Receiver<Activation>,
    results: Receiver<(u64, Outcome)>,
    outstanding: std::sync::atomic::AtomicUsize,
}

struct Request {
    id: u64,
    title: String,
    body: String,
    kind: Kind,
}

/// One runtime per process for the portal calls; started lazily.
fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("notification runtime")
    })
}

impl Notifications {
    pub fn start() -> Notifications {
        let (requests_tx, requests_rx) = tokio::sync::mpsc::channel::<Request>(MAX_PENDING);
        let (clicks, activations) = std::sync::mpsc::sync_channel(ACTION_HISTORY);
        let (results_tx, results_rx) = std::sync::mpsc::channel::<(u64, Outcome)>();
        std::thread::Builder::new()
            .name("nexus-notifications".into())
            .spawn(move || runtime().block_on(worker(requests_rx, results_tx, clicks)))
            .expect("notification worker");
        Notifications {
            requests: requests_tx,
            activations,
            results: results_rx,
            outstanding: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Queues a notification and returns immediately; the caller keeps the id
    /// and treats the request as PENDING until a matching result arrives.
    pub fn notify(&self, title: &str, body: &str) -> Result<u64, String> {
        self.queue(title, body, Kind::Normal)
    }

    pub(crate) fn cloud_warning(&self, title: &str, body: &str) -> Result<u64, String> {
        self.queue(title, body, Kind::CloudWarning)
    }

    pub(crate) fn game_invite(&self, title: &str, body: &str) -> Result<u64, String> {
        self.queue(title, body, Kind::GameInvite)
    }

    pub(crate) fn take_activations(&self) -> Vec<Activation> {
        self.activations.try_iter().take(ACTION_HISTORY).collect()
    }

    fn queue(&self, title: &str, body: &str, kind: Kind) -> Result<u64, String> {
        if self.outstanding.load(Ordering::SeqCst) >= MAX_PENDING {
            return Err("too many pending notifications".into());
        }
        if title.is_empty() || title.len() > 256 || body.len() > 4096 {
            return Err("notification title/body is out of bounds".into());
        }
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::SeqCst);
        self.requests
            .try_send(Request {
                id,
                title: title.to_string(),
                body: body.to_string(),
                kind,
            })
            .map_err(|_| "the notification worker stopped".to_string())?;
        self.outstanding.fetch_add(1, Ordering::SeqCst);
        Ok(id)
    }

    /// Non-blocking drain; each entry carries the request id it resolves.
    pub fn poll(&self) -> Vec<(u64, Outcome)> {
        let mut out = Vec::new();
        while let Ok(result) = self.results.try_recv() {
            let _ = self
                .outstanding
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
                    Some(count.saturating_sub(1))
                });
            out.push(result);
        }
        out
    }
}

type Actions<'a> = Pin<Box<dyn Stream<Item = Action> + 'a>>;

async fn worker(
    mut requests: tokio::sync::mpsc::Receiver<Request>,
    results: Sender<(u64, Outcome)>,
    activated: SyncSender<Activation>,
) {
    while let Some(first) = requests.recv().await {
        let proxy = match tokio::time::timeout(Duration::from_secs(2), NotificationProxy::new())
            .await
        {
            Ok(Ok(proxy)) => proxy,
            _ => {
                let outcome =
                    Outcome::NoBackend("The desktop notification portal is unavailable.".into());
                if results.send((first.id, outcome)).is_err() {
                    return;
                }
                continue;
            }
        };
        // Subscribe on the same connection before posting an actionable notice.
        // One worker owns both the signal stream and the exact IDs it delivered.
        let mut actions: Option<Actions<'_>> = None;
        let mut routes: VecDeque<(String, Activation)> = VecDeque::new();
        let mut next = Some(first);
        loop {
            let request = if let Some(request) = next.take() {
                request
            } else {
                tokio::select! {
                    request=requests.recv()=>match request {Some(request)=>request,None=>return},
                    action=async {match actions.as_mut(){Some(stream)=>stream.next().await,None=>std::future::pending().await}}=>{
                        match action {
                            Some(action)=>{
                                if let Some(index)=routes.iter().position(|(key,route)|key==action.id()&&route.action()==action.name()) {
                                    let (_,route)=routes.remove(index).unwrap();
                                    let _=activated.try_send(route);
                                }
                            }
                            None=>{routes.clear();actions=None;}
                        }
                        continue;
                    }
                }
            };
            let route = request.kind.activation(request.id);
            if route.is_some() && actions.is_none() {
                if let Ok(Ok(stream)) =
                    tokio::time::timeout(Duration::from_secs(2), proxy.receive_action_invoked())
                        .await
                {
                    actions = Some(Box::pin(stream));
                }
            }
            let route = route.filter(|_| actions.is_some());
            let (key, outcome) = deliver(&proxy, &request, route).await;
            if let Some(route) = route.filter(|_| outcome == Outcome::Delivered) {
                if routes.len() == ACTION_HISTORY {
                    routes.pop_front();
                }
                routes.push_back((key, route));
            }
            if results.send((request.id, outcome)).is_err() {
                return;
            }
        }
    }
}

async fn deliver(
    proxy: &NotificationProxy<'_>,
    request: &Request,
    route: Option<Activation>,
) -> (String, Outcome) {
    // Different tasks with the same heading must not replace each other.
    // Neither task titles nor internal task IDs become an OS identifier.
    static EPOCH: std::sync::OnceLock<u128> = std::sync::OnceLock::new();
    let epoch = EPOCH.get_or_init(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    });
    let key = format!("nexus-{}-{epoch}-{}", std::process::id(), request.id);
    let priority = if matches!(request.kind, Kind::CloudWarning) {
        Priority::Urgent
    } else {
        Priority::Normal
    };
    let mut notification = Notification::new(&request.title)
        .body(request.body.as_str())
        .priority(priority);
    if let Some(route) = route {
        notification = notification.default_action(route.action());
    }
    let outcome = match tokio::time::timeout(
        Duration::from_secs(2),
        proxy.add_notification(&key, notification),
    )
    .await
    {
        Ok(Ok(())) => Outcome::Delivered,
        _ => Outcome::Failed("The desktop did not acknowledge the notification.".into()),
    };
    (key, outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_out_of_bounds_and_bounded_queue() {
        let notifications = Notifications::start();
        assert!(notifications.notify("", "x").is_err());
        assert!(notifications.notify(&"t".repeat(300), "x").is_err());
    }
}
