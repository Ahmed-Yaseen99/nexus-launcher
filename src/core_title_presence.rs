//! Presence for one owned online title. Only the runtime signs the fixed Xbox
//! request. Credentials stay in memory, outside the launcher UI and its wire.
use std::{
    fs::File,
    io::{self, Write},
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use ureq::http::{header, HeaderValue, Method, Request};

const ACTIVE: &[u8] = br#"{"state":"active"}"#;
const REFRESH: Duration = Duration::from_secs(30);
const EXPIRE: Duration = Duration::from_secs(90);
const TIMEOUT: Duration = Duration::from_secs(8);

pub(super) struct Proof {
    pub(super) xuid: String,
    authorization: HeaderValue,
    publish: HeaderValue,
    remove: HeaderValue,
}
impl Proof {
    pub(super) fn parse(xuid: &str, auth: &str, publish: &str, remove: &str) -> Option<Self> {
        let (uhs, token) = auth.strip_prefix("XBL3.0 x=")?.split_once(';')?;
        if !crate::core_social::xuid(xuid)
            || uhs.is_empty()
            || uhs.len() > 128
            || !uhs
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            || token.is_empty()
            || token.len() > 8000
            || auth.len() > 8192
            || !token.bytes().all(|b| (0x21..=0x7e).contains(&b))
        {
            return None;
        }
        let signature = |s: &str| {
            (s.len() == 104
                && s.strip_suffix("==").is_some_and(|body| {
                    body.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"+/".contains(&b))
                }))
            .then(|| sensitive(s))
            .flatten()
        };
        Some(Self {
            xuid: xuid.into(),
            authorization: sensitive(auth)?,
            publish: signature(publish)?,
            remove: signature(remove)?,
        })
    }

    fn request(&self, action: Action) -> ureq::http::Result<Request<&'static [u8]>> {
        let (method, signature, body) = match action {
            Action::Publish => (Method::POST, &self.publish, ACTIVE),
            Action::Remove => (Method::DELETE, &self.remove, &[][..]),
        };
        Request::builder()
            .method(method)
            .uri(format!(
                "https://userpresence.xboxlive.com/users/xuid({})/devices/current/titles/current",
                self.xuid
            ))
            .header(header::AUTHORIZATION, self.authorization.clone())
            .header("signature", signature.clone())
            .header("x-xbl-contract-version", "3")
            .header(header::CONTENT_TYPE, "application/json")
            .body(body)
    }
}

fn sensitive(value: &str) -> Option<HeaderValue> {
    let mut value = HeaderValue::from_str(value).ok()?;
    value.set_sensitive(true);
    Some(value)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    Publish,
    Remove,
}
struct Reply {
    status: u16,
    retry: Option<Duration>,
}
fn retry_after(value: &str) -> Option<Duration> {
    if value.is_empty() || value.len() > 64 {
        return None;
    }
    if value.len() <= 6 && value.bytes().all(|b| b.is_ascii_digit()) {
        return value.parse().ok().map(Duration::from_secs);
    }
    use chrono::{DateTime, Utc};
    (DateTime::parse_from_rfc2822(value)
        .ok()?
        .with_timezone(&Utc)
        - Utc::now())
    .to_std()
    .ok()
}
fn send(agent: &ureq::Agent, action: Action, proof: &Proof) -> Option<Reply> {
    let response = agent.run(proof.request(action).ok()?).ok()?;
    Some(Reply {
        status: response.status().as_u16(),
        retry: response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(retry_after),
    })
}

#[derive(Default)]
struct Mailbox {
    stopped: bool,
    epoch: u64,
    latest: Option<(Instant, Arc<Proof>)>,
}
type Shared = Arc<(Mutex<Mailbox>, Condvar)>;

pub(super) struct Publisher {
    shared: Shared,
    worker: Option<JoinHandle<()>>,
}
impl Publisher {
    pub(super) fn start(mut log: Option<File>) -> io::Result<Self> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .https_only(true)
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .max_idle_connections(0)
            .timeout_global(Some(TIMEOUT))
            .build()
            .into();
        Self::with_transport(move |action, proof| {
            let response = send(&agent, action, proof);
            let label = if action == Action::Publish {
                "update"
            } else {
                "cleanup"
            };
            let line = if let Some(response) = &response {
                let confirmed = match action {
                    Action::Publish => matches!(response.status, 200 | 201),
                    Action::Remove => matches!(response.status, 200 | 204 | 404),
                };
                format!(
                    "[nexus-presence] {label}: HTTP {}{}\n",
                    response.status,
                    if confirmed { "" } else { " (not confirmed)" }
                )
            } else {
                format!("[nexus-presence] {label} was not confirmed.\n")
            };
            if log.as_mut().is_none_or(|file| file.write_all(line.as_bytes()).is_err()) {
                eprint!("{line}");
            }
            response
        })
    }
    #[cfg(test)]
    pub(super) fn fixture() -> (Self, std::sync::mpsc::Receiver<bool>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let publisher = Self::with_transport(move |action, _| {
            let _ = tx.send(action == Action::Publish);
            None
        })
        .unwrap();
        (publisher, rx)
    }
    fn with_transport(
        transport: impl FnMut(Action, &Proof) -> Option<Reply> + Send + 'static,
    ) -> io::Result<Self> {
        let shared = Arc::new((Mutex::new(Mailbox::default()), Condvar::new()));
        let receiver = shared.clone();
        let worker = thread::Builder::new()
            .name("nexus-title-presence".into())
            .spawn(move || run(&receiver, transport))?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }
    pub(super) fn offer(&self, proof: Proof, now: Instant) -> bool {
        let Ok(mut state) = self.shared.0.lock() else {
            return false;
        };
        if state.stopped {
            return false;
        }
        state.latest = Some((now, Arc::new(proof)));
        self.shared.1.notify_one();
        true
    }
    pub(super) fn revoke(&self) {
        if let Ok(mut state) = self.shared.0.lock() {
            state.epoch = state.epoch.wrapping_add(1);
            state.latest = None;
            self.shared.1.notify_one();
        }
    }
}
impl Drop for Publisher {
    fn drop(&mut self) {
        let mut state = self.shared.0.lock().unwrap_or_else(|err| err.into_inner());
        state.stopped = true;
        self.shared.1.notify_one();
        drop(state);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run(shared: &Shared, mut send: impl FnMut(Action, &Proof) -> Option<Reply>) {
    let (lock, changed) = &**shared;
    let mut active: Option<(u64, Arc<Proof>)> = None;
    let mut next = Instant::now();
    let mut published = None;
    loop {
        let Ok(mut state) = lock.lock() else {
            break;
        };
        let now = Instant::now();
        if state
            .latest
            .as_ref()
            .is_some_and(|(seen, _)| now >= *seen + EXPIRE)
        {
            state.latest = None;
        }
        if let Some((_, proof)) = active
            .take_if(|(epoch, _)| state.stopped || state.epoch != *epoch || state.latest.is_none())
        {
            // Even a failed or timed-out POST may have reached Xbox. Finish it
            // before sending the one matching DELETE, never a later title's.
            drop(state);
            send(Action::Remove, &proof);
            continue;
        }
        if state.stopped {
            break;
        }
        let Some((seen, proof)) = state.latest.as_ref() else {
            drop(changed.wait(state));
            continue;
        };
        let expires = *seen + EXPIRE;
        if now >= next && published != Some((state.epoch, *seen)) {
            let proof = proof.clone();
            let epoch = state.epoch;
            // Consume each runtime heartbeat at most once; no unattended retry
            // with a reused signed request, including after an uncertain reply.
            published = Some((epoch, *seen));
            active = Some((epoch, proof.clone()));
            drop(state);
            let reply = send(Action::Publish, &proof);
            let delay = match reply {
                Some(Reply { status: 429, retry }) => retry
                    .unwrap_or_default()
                    .clamp(Duration::from_secs(300), Duration::from_secs(86400)),
                Some(Reply {
                    status: 500..=599, ..
                }) => Duration::from_secs(60),
                _ => REFRESH,
            };
            next = Instant::now() + delay;
        } else {
            let deadline = if published == Some((state.epoch, *seen)) {
                expires
            } else {
                next.min(expires)
            };
            drop(changed.wait_timeout(state, deadline.saturating_duration_since(now)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signature(c: char) -> String {
        format!("{}==", c.to_string().repeat(102))
    }
    #[test]
    fn title_presence_request_is_fixed_and_never_formats_credential_headers() {
        let proof = Proof::parse(
            "42",
            "XBL3.0 x=hash;test-secret",
            &signature('A'),
            &signature('B'),
        )
        .unwrap();
        let post = proof.request(Action::Publish).unwrap();
        assert_eq!(post.uri().host(), Some("userpresence.xboxlive.com"));
        assert_eq!(
            post.uri().path(),
            "/users/xuid(42)/devices/current/titles/current"
        );
        assert_eq!(post.method(), Method::POST);
        assert_eq!(*post.body(), br#"{"state":"active"}"#);
        assert!(
            post.headers()[header::AUTHORIZATION].is_sensitive()
                && post.headers()["signature"].is_sensitive()
        );
        assert!(!format!("{post:?}").contains("test-secret"));
        let remove = proof.request(Action::Remove).unwrap();
        assert_eq!(remove.method(), Method::DELETE);
        assert!(remove.body().is_empty());
        assert_eq!(remove.headers()["signature"], signature('B'));
        assert!(Proof::parse(
            "42",
            "XBL3.0 x=hash;test\r\nsecret",
            &signature('A'),
            &signature('B')
        )
        .is_none());
        assert!(Proof::parse(
            "not-an-id",
            "XBL3.0 x=hash;token",
            &signature('A'),
            &signature('B')
        )
        .is_none());
        assert!(Proof::parse(
            "42",
            "XBL3.0 x=hash;token",
            "not-a-signature",
            &signature('B')
        )
        .is_none());
    }

    #[test]
    fn title_presence_revoke_serializes_cleanup_after_unconfirmed_publication() {
        let (events, observed) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let publisher = Publisher::with_transport(move |action, proof| {
            events.send((action, proof.xuid.clone())).unwrap();
            if action == Action::Publish {
                blocked.recv_timeout(Duration::from_secs(2)).unwrap();
            }
            None
        })
        .unwrap();
        let now = Instant::now();
        let proof =
            Proof::parse("42", "XBL3.0 x=h;token", &signature('A'), &signature('B')).unwrap();
        assert!(publisher.offer(proof, now));
        assert_eq!(
            observed.recv_timeout(Duration::from_secs(1)).unwrap(),
            (Action::Publish, "42".into())
        );
        publisher.revoke();
        release.send(()).unwrap();
        assert_eq!(
            observed.recv_timeout(Duration::from_secs(1)).unwrap(),
            (Action::Remove, "42".into())
        );
        drop(publisher);
        assert!(observed.try_recv().is_err());
    }
}
