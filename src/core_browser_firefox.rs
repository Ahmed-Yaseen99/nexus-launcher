//! Firefox BiDi transport normalized to the existing, guarded browser messages.
//! The agent belongs to a fresh private process/profile. Never inspect a personal
//! browser, log protocol data, enable system access, or spoof WebAuthn/automation.
use crate::core_login_browser::Launch;
use base64::Engine;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use tungstenite::{protocol::WebSocketConfig, Message, WebSocket};
const LIMIT: usize = 2 * 1024 * 1024;
fn fault() -> io::Error {
    io::Error::other("The private Firefox channel could not continue")
}
fn text(value: &Value) -> io::Result<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or_else(fault)
}

struct Process {
    child: Child,
    stderr: Option<thread::JoinHandle<()>>,
}
impl Drop for Process {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
        if let Some(reader) = self.stderr.take() {
            let _ = reader.join();
        }
    }
}
#[derive(Clone, Copy)]
enum Kind {
    Empty,
    Targets,
    Script,
    Evaluate,
    Ignore,
}
struct Pending {
    id: u64,
    session: Option<String>,
    kind: Kind,
}
struct Realm {
    numeric: u64,
    context: String,
    origin: String,
    default: bool,
}

pub(crate) struct FirefoxPipe {
    process: Process,
    socket: WebSocket<TcpStream>,
    context: String,
    public: u64,
    wire: u64,
    pending: HashMap<u64, Pending>,
    queue: VecDeque<Value>,
    realms: HashMap<String, Realm>,
    realm_sequence: u64,
    binding: Option<String>,
    version: String,
    main_realm: Option<String>,
}
impl FirefoxPipe {
    pub(crate) fn spawn(
        scratch: &Path,
        desktop: &[(&str, &str)],
        launch: &Launch,
    ) -> io::Result<Self> {
        Self::spawn_impl(scratch, desktop, launch, false)
    }
    #[cfg(test)]
    fn headless(scratch: &Path, launch: &Launch) -> io::Result<Self> {
        Self::spawn_impl(scratch, &[], launch, true)
    }
    fn spawn_impl(
        scratch: &Path,
        desktop: &[(&str, &str)],
        launch: &Launch,
        headless: bool,
    ) -> io::Result<Self> {
        let m = fs::symlink_metadata(scratch)?;
        if !scratch.is_absolute()
            || scratch.canonicalize()? != scratch
            || !m.is_dir()
            || m.uid() != fs::metadata("/proc/self")?.uid()
            || m.mode() & 0o077 != 0
            || scratch.read_dir()?.next().is_some()
        {
            return Err(fault());
        }
        for name in ["profile", "config", "cache", "data", "state", "tmp"] {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(scratch.join(name))?;
        }
        let mut prefs = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(scratch.join("profile/user.js"))?;
        prefs.write_all(
            br#"user_pref("browser.shell.checkDefaultBrowser",false);
user_pref("browser.aboutwelcome.enabled",false);
user_pref("browser.startup.homepage","about:blank");
user_pref("browser.startup.page",0);
user_pref("browser.newtabpage.enabled",false);
user_pref("browser.sessionstore.resume_from_crash",false);
user_pref("browser.tabs.warnOnClose",false);
user_pref("browser.download.manager.addToRecentDocs",false);
"#,
        )?;
        let mut command = match launch {
            Launch::Snap(_) if !launch.is_firefox() => return Err(fault()),
            Launch::Native(binary) => Command::new(binary),
            Launch::Snap(_) => {
                // Use the Firefox snap's own confinement and desktop command-chain,
                // but not its first-run launcher (which imports personal profiles).
                // The script is constant. Paths and browser flags are separate argv.
                let mut c = Command::new("/usr/bin/snap");
                c.args(["run", "--shell", "firefox", "-c", r#"export HOME="$1" TMPDIR="$1/tmp" XDG_CONFIG_HOME="$1/config" XDG_CACHE_HOME="$1/cache" XDG_DATA_HOME="$1/data" XDG_STATE_HOME="$1/state"; shift; exec "$SNAP/usr/lib/firefox/firefox" "$@""#, "nexus-firefox"]).arg(scratch);
                c
            }
            Launch::Flatpak(app) => {
                let mut c = Command::new(&app.binary);
                c.args([
                    "run",
                    &format!("--{}", app.installation),
                    &format!("--arch={}", app.arch),
                    &format!("--branch={}", app.branch),
                    "--die-with-parent",
                    &format!("--filesystem={}", scratch.display()),
                ]);
                for (key, path) in [
                    ("HOME", scratch.to_owned()),
                    ("TMPDIR", scratch.join("tmp")),
                    ("XDG_CONFIG_HOME", scratch.join("config")),
                    ("XDG_CACHE_HOME", scratch.join("cache")),
                    ("XDG_DATA_HOME", scratch.join("data")),
                    ("XDG_STATE_HOME", scratch.join("state")),
                ] {
                    c.arg(format!("--env={key}={}", path.display()));
                }
                c.arg(format!("--command={}", app.command)).arg(&app.app);
                c
            }
        };
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", scratch)
            .env("TMPDIR", scratch.join("tmp"))
            .env("XDG_CONFIG_HOME", scratch.join("config"))
            .env("XDG_CACHE_HOME", scratch.join("cache"))
            .env("XDG_DATA_HOME", scratch.join("data"))
            .env("XDG_STATE_HOME", scratch.join("state"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        for &(key, value) in desktop {
            if matches!(
                key,
                "DISPLAY"
                    | "WAYLAND_DISPLAY"
                    | "XAUTHORITY"
                    | "XDG_RUNTIME_DIR"
                    | "DBUS_SESSION_BUS_ADDRESS"
            ) && !value.is_empty()
                && value.len() <= 4096
            {
                command.env(key, value);
            }
        }
        if matches!(launch, Launch::Flatpak(_)) {
            for key in ["HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME"] {
                if let Some(v) = std::env::var_os(key) {
                    command.env(key, v);
                } else {
                    command.env_remove(key);
                }
            }
        }
        if matches!(launch, Launch::Snap(_)) {
            // snapd sets up the real user's namespace; the inner command above
            // restores the private HOME before the browser itself starts.
            command.env("HOME", std::env::var_os("HOME").ok_or_else(fault)?);
        }
        if headless {
            command.arg("--headless");
        }
        command
            .args(["--new-instance", "--no-remote", "--profile"])
            .arg(scratch.join("profile"))
            .args(["--remote-debugging-port", "0", "about:blank"]);
        let mut process = Process {
            child: command.spawn()?,
            stderr: None,
        };
        let stderr = process.child.stderr.take().ok_or_else(fault)?;
        let (sender, receiver) = mpsc::channel();
        process.stderr = Some(
            thread::Builder::new()
                .name("firefox-agent-start".into())
                .spawn(move || {
                    let mut reader = BufReader::new(stderr);
                    let answer = (|| -> Option<u16> {
                        let mut bounded = (&mut reader).take(32768);
                        let mut line = Vec::new();
                        while bounded.read_until(b'\n', &mut line).ok()? > 0 {
                            let prefix = b"WebDriver BiDi listening on ws://127.0.0.1:";
                            if let Some(index) =
                                line.windows(prefix.len()).position(|s| s == prefix)
                            {
                                let digits: Vec<_> = line[index + prefix.len()..]
                                    .iter()
                                    .copied()
                                    .take_while(u8::is_ascii_digit)
                                    .collect();
                                return std::str::from_utf8(&digits)
                                    .ok()?
                                    .parse::<u16>()
                                    .ok()
                                    .filter(|p| *p > 0);
                            }
                            line.clear();
                        }
                        None
                    })();
                    let _ = sender.send(answer);
                    let _ = io::copy(&mut reader, &mut io::sink());
                })?,
        );
        let port = receiver
            .recv_timeout(Duration::from_secs(12))
            .ok()
            .flatten()
            .ok_or_else(fault)?;
        let stream = TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            Duration::from_secs(3),
        )?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(LIMIT))
            .max_frame_size(Some(LIMIT))
            .max_write_buffer_size(LIMIT * 2);
        let (socket, _) = tungstenite::client::client_with_config(
            format!("ws://127.0.0.1:{port}/session"),
            stream,
            Some(config),
        )
        .map_err(|_| fault())?;
        let mut this = Self {
            process,
            socket,
            context: String::new(),
            public: 0,
            wire: 0,
            pending: HashMap::new(),
            queue: VecDeque::new(),
            realms: HashMap::new(),
            realm_sequence: 0,
            binding: None,
            version: String::new(),
            main_realm: None,
        };
        // Acquire the single owned session before ANY authentication navigation.
        let session = this.direct("session.new", json!({"capabilities":{}}))?;
        this.version = session["capabilities"]["browserVersion"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let tree = this.direct("browsingContext.getTree", json!({"maxDepth":0}))?;
        let roots = tree["contexts"].as_array().ok_or_else(fault)?;
        if roots.len() != 1 || roots[0]["url"] != "about:blank" {
            return Err(fault());
        }
        this.context = text(&roots[0]["context"])?.into();
        this.direct("session.subscribe",json!({"events":["script.message","script.realmCreated","script.realmDestroyed",
            "browsingContext.navigationStarted","browsingContext.fragmentNavigated","browsingContext.domContentLoaded",
            "browsingContext.contextCreated","browsingContext.contextDestroyed","network.beforeRequestSent"]}))?;
        Ok(this)
    }
    fn write(&mut self, message: Value) -> io::Result<()> {
        let raw = serde_json::to_string(&message).map_err(|_| fault())?;
        if raw.len() > LIMIT {
            return Err(fault());
        }
        self.socket
            .send(Message::Text(raw.into()))
            .map_err(|_| fault())
    }
    fn wire_read(&mut self, deadline: Instant) -> io::Result<Value> {
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.socket.get_mut().set_read_timeout(Some(remaining))?;
            match self.socket.read() {
                Ok(Message::Text(raw)) => {
                    return serde_json::from_str(raw.as_str()).map_err(|_| fault())
                }
                Ok(Message::Ping(_) | Message::Pong(_)) => continue,
                Err(tungstenite::Error::Io(e))
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    return Err(io::ErrorKind::TimedOut.into())
                }
                _ => return Err(fault()),
            }
        }
    }
    fn direct(&mut self, method: &str, params: Value) -> io::Result<Value> {
        self.wire = self.wire.checked_add(1).ok_or_else(fault)?;
        let id = self.wire;
        self.write(json!({"id":id,"method":method,"params":params}))?;
        let until = Instant::now() + Duration::from_secs(10);
        for _ in 0..256 {
            let reply = self.wire_read(until)?;
            if reply["id"].as_u64() == Some(id) {
                return if reply["type"] == "success" {
                    Ok(reply["result"].clone())
                } else {
                    // This method is an internal constant, never log parameters.
                    Err(io::Error::other(format!(
                        "Firefox setup request refused: {method}"
                    )))
                };
            }
            // Only used before subscription/authentication. No live page events lost.
        }
        Err(fault())
    }
    fn response(&mut self, id: u64, session: Option<&str>, result: Value) {
        let mut reply = json!({"id":id,"result":result});
        if let Some(s) = session {
            reply["sessionId"] = s.into();
        }
        self.queue.push_back(reply);
    }
    fn request(
        &mut self,
        id: u64,
        session: Option<&str>,
        kind: Kind,
        method: &str,
        params: Value,
    ) -> io::Result<()> {
        if self.pending.len() >= 256 {
            return Err(fault());
        }
        self.wire = self.wire.checked_add(1).ok_or_else(fault)?;
        let wire = self.wire;
        self.pending.insert(
            wire,
            Pending {
                id,
                session: session.map(str::to_owned),
                kind,
            },
        );
        self.write(json!({"id":wire,"method":method,"params":params}))
    }
    pub(crate) fn send(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> io::Result<u64> {
        if session.is_some_and(|s| s != self.context) {
            return Err(fault());
        }
        self.public = self.public.checked_add(1).ok_or_else(fault)?;
        let id = self.public;
        match method {
            "Browser.getVersion" => self.response(
                id,
                session,
                json!({"product":format!("Firefox/{}",self.version),"protocolVersion":"BiDi"}),
            ),
            "Target.getTargets" => self.request(
                id,
                session,
                Kind::Targets,
                "browsingContext.getTree",
                json!({"maxDepth":0}),
            )?,
            "Target.attachToTarget" => {
                if params["targetId"].as_str() != Some(&self.context) {
                    return Err(fault());
                }
                self.response(id, session, json!({"sessionId":self.context}));
            }
            "Page.getFrameTree" => self.response(
                id,
                session,
                json!({"frameTree":{"frame":{"id":self.context}}}),
            ),
            "Page.enable" | "Runtime.enable" => self.response(id, session, json!({})),
            "Runtime.addBinding" => {
                self.binding = Some(text(&params["name"])?.into());
                self.response(id, session, json!({}));
            }
            "Runtime.removeBinding" => {
                self.binding = None;
                self.response(id, session, json!({}));
            }
            "Browser.setDownloadBehavior" => self.request(
                id,
                session,
                Kind::Empty,
                "browser.setDownloadBehavior",
                json!({"downloadBehavior":{"type":"denied"}}),
            )?,
            "Fetch.enable" => self.request(
                id,
                session,
                Kind::Empty,
                "network.addIntercept",
                json!({"phases":["beforeRequestSent"],"contexts":[self.context]}),
            )?,
            "Page.addScriptToEvaluateOnNewDocument" => {
                let binding = self.binding.as_ref().ok_or_else(fault)?;
                let source = params["source"]
                    .as_str()
                    .filter(|s| s.len() <= 65536)
                    .ok_or_else(fault)?;
                let declaration=format!("(channel)=>{{Object.defineProperty(globalThis,{},{{value:channel,configurable:false}});\n{}\n}}",serde_json::to_string(binding).map_err(|_|fault())?,source);
                self.request(id,session,Kind::Script,"script.addPreloadScript",json!({"functionDeclaration":declaration,"contexts":[self.context],
                    "arguments":[{"type":"channel","value":{"channel":binding,"ownership":"none"}}]}))?;
            }
            "Page.removeScriptToEvaluateOnNewDocument" => self.request(
                id,
                session,
                Kind::Empty,
                "script.removePreloadScript",
                json!({"script":text(&params["identifier"])?}),
            )?,
            "Page.navigate" => self.request(
                id,
                session,
                Kind::Empty,
                "browsingContext.navigate",
                json!({"context":self.context,"url":params["url"],"wait":"none"}),
            )?,
            "Runtime.evaluate" => {
                let realm = text(&params["uniqueContextId"])?;
                if !self.realms.contains_key(realm) {
                    let mut reply = json!({"id":id,"error":{}});
                    if let Some(s) = session {
                        reply["sessionId"] = s.into();
                    }
                    self.queue.push_back(reply);
                } else {
                    self.request(id,session,Kind::Evaluate,"script.evaluate",json!({"target":{"realm":realm},"expression":params["expression"],"awaitPromise":false,"resultOwnership":"none"}))?;
                }
            }
            "Fetch.failRequest" => self.request(
                id,
                session,
                Kind::Empty,
                "network.failRequest",
                json!({"request":text(&params["requestId"])?}),
            )?,
            "Fetch.continueRequest" => {
                let mut p = json!({"request":text(&params["requestId"])?});
                if let Some(headers) = params["headers"].as_array() {
                    p["headers"]=headers.iter().map(|h|json!({"name":h["name"],"value":{"type":"string","value":h["value"]}})).collect::<Vec<_>>().into();
                }
                self.request(id, session, Kind::Empty, "network.continueRequest", p)?;
            }
            "Browser.close" => {
                self.request(id, session, Kind::Empty, "browser.close", json!({}))?
            }
            _ => return Err(fault()),
        }
        Ok(id)
    }
    fn event(&mut self, method: &str, params: Value) {
        self.queue
            .push_back(json!({"sessionId":self.context,"method":method,"params":params}));
    }
    fn realm_event(&mut self, id: &str) -> io::Result<()> {
        let realm = self.realms.get(id).ok_or_else(fault)?;
        let (numeric, context, origin, default) = (
            realm.numeric,
            realm.context.clone(),
            realm.origin.clone(),
            realm.default,
        );
        if context == self.context && default {
            // A default realm's origin is browser-issued document authority, not
            // a page claim. Existing RealmGuard STILL rechecks location.origin in
            // the exact unique realm before any provider notification is forwarded.
            let url = if origin == "null" {
                "about:blank".into()
            } else {
                format!("{origin}/")
            };
            self.event(
                "Page.frameNavigated",
                json!({"frame":{"id":context,"url":url}}),
            );
        }
        self.event(
            "Runtime.executionContextCreated",
            json!({"context":{"id":numeric,"uniqueId":id,"origin":origin,
            "auxData":{"isDefault":default,"frameId":context}}}),
        );
        Ok(())
    }
    fn handle(&mut self, message: Value) -> io::Result<()> {
        if let Some(id) = message["id"].as_u64() {
            let Some(pending) = self.pending.remove(&id) else {
                return Ok(());
            };
            if matches!(pending.kind, Kind::Ignore) {
                return Ok(());
            }
            if message["type"] != "success" {
                let mut reply = json!({"id":pending.id,"error":{}});
                if let Some(s) = pending.session {
                    reply["sessionId"] = s.into();
                }
                self.queue.push_back(reply);
                return Ok(());
            }
            let r = &message["result"];
            let out = match pending.kind {
                Kind::Targets => {
                    let roots = r["contexts"].as_array().ok_or_else(fault)?;
                    json!({"targetInfos":roots.iter().map(|c|json!({"type":"page","targetId":c["context"],"url":c["url"]})).collect::<Vec<_>>()})
                }
                Kind::Script => json!({"identifier":text(&r["script"])?}),
                Kind::Evaluate if r["type"] == "exception" => json!({"exceptionDetails":{}}),
                Kind::Evaluate => {
                    json!({"result":{"type":r["result"]["type"],"value":r["result"]["value"]}})
                }
                _ => json!({}),
            };
            self.response(pending.id, pending.session.as_deref(), out);
            return Ok(());
        }
        let p = &message["params"];
        match message["method"].as_str() {
            Some("script.realmCreated") if p["type"] == "window" => {
                if self.realms.len() >= 512 {
                    return Err(fault());
                }
                let id = text(&p["realm"])?;
                self.realm_sequence = self.realm_sequence.checked_add(1).ok_or_else(fault)?;
                self.realms.insert(
                    id.into(),
                    Realm {
                        numeric: self.realm_sequence,
                        context: text(&p["context"])?.into(),
                        origin: p["origin"].as_str().ok_or_else(fault)?.into(),
                        default: p.get("sandbox").is_none(),
                    },
                );
                if p["context"].as_str() == Some(&self.context) && p.get("sandbox").is_none() {
                    self.main_realm = Some(id.into());
                }
                self.realm_event(id)?;
            }
            Some("script.realmDestroyed") => {
                if p["realm"].as_str() == self.main_realm.as_deref() {
                    self.main_realm = None;
                }
                if let Some(realm) = p["realm"].as_str().and_then(|s| self.realms.remove(s)) {
                    self.event("Runtime.executionContextDestroyed",json!({"executionContextId":realm.numeric,"executionContextUniqueId":p["realm"]}));
                }
            }
            Some("browsingContext.navigationStarted")
                if p["context"].as_str() == Some(&self.context) =>
            {
                self.event(
                    "Page.frameStartedNavigating",
                    json!({"frameId":self.context}),
                )
            }
            Some("browsingContext.fragmentNavigated")
                if p["context"].as_str() == Some(&self.context) =>
            {
                // BFCache may retain older default realms for this same context.
                // Only the latest browser-issued main realm can be reactivated.
                let id = self.main_realm.clone();
                if let Some(id) = id {
                    self.realm_event(&id)?;
                }
            }
            Some("browsingContext.contextDestroyed")
                if p["context"].as_str() == Some(&self.context) =>
            {
                self.event("Inspector.detached", json!({}))
            }
            Some("browsingContext.contextCreated")
                if p["context"].as_str() != Some(&self.context) && p["parent"].is_null() =>
            {
                self.event("Page.windowOpen", json!({}))
            }
            Some("script.message") => {
                if p["data"]["type"] != "string" {
                    return Ok(());
                }
                let Some(realm) = p["source"]["realm"]
                    .as_str()
                    .and_then(|id| self.realms.get(id))
                else {
                    return Ok(());
                };
                if p["source"]["context"].as_str() != Some(&realm.context) {
                    return Ok(());
                }
                let numeric = realm.numeric;
                if let Some(payload) = p["data"]["value"].as_str().filter(|s| s.len() <= 65536) {
                    self.event(
                        "Runtime.bindingCalled",
                        json!({"name":p["channel"],"executionContextId":numeric,"payload":payload}),
                    );
                }
            }
            Some("network.beforeRequestSent") if p["isBlocked"] == true => {
                let request = &p["request"];
                let id = text(&request["request"])?;
                let document = p["navigation"].is_string()
                    || matches!(
                        request["destination"].as_str(),
                        Some("document" | "iframe" | "frame")
                    );
                if !document {
                    self.request(
                        0,
                        None,
                        Kind::Ignore,
                        "network.continueRequest",
                        json!({"request":id}),
                    )?;
                } else {
                    let raw = request["headers"]
                        .as_array()
                        .filter(|a| a.len() <= 256)
                        .ok_or_else(fault)?;
                    let mut headers = serde_json::Map::<String, Value>::new();
                    for header in raw {
                        let name = text(&header["name"])?;
                        let value = match header["value"]["type"].as_str() {
                            Some("string") => header["value"]["value"]
                                .as_str()
                                .ok_or_else(fault)?
                                .to_owned(),
                            Some("base64") => String::from_utf8(
                                base64::engine::general_purpose::STANDARD
                                    .decode(header["value"]["value"].as_str().ok_or_else(fault)?)
                                    .map_err(|_| fault())?,
                            )
                            .map_err(|_| fault())?,
                            _ => return Err(fault()),
                        };
                        let key = headers
                            .keys()
                            .find(|old| old.eq_ignore_ascii_case(name))
                            .cloned()
                            .unwrap_or_else(|| name.into());
                        if let Some(old) = headers.get_mut(&key) {
                            let joined = format!(
                                "{}{}{}",
                                old.as_str().ok_or_else(fault)?,
                                if name.eq_ignore_ascii_case("cookie") {
                                    "; "
                                } else {
                                    ", "
                                },
                                value
                            );
                            *old = joined.into();
                        } else {
                            headers.insert(key, value.into());
                        }
                    }
                    let mut args = json!({"requestId":id,"resourceType":"Document","frameId":p["context"],"request":{"url":request["url"],"headers":headers}});
                    if p["redirectCount"].as_u64().unwrap_or(0) > 0 {
                        args["redirectedRequestId"] = true.into();
                    }
                    self.event("Fetch.requestPaused", args);
                }
            }
            _ => (),
        }
        if self.queue.len() > 512 {
            return Err(fault());
        }
        Ok(())
    }
    pub(crate) fn read(&mut self, deadline: Instant) -> io::Result<Value> {
        loop {
            if let Some(value) = self.queue.pop_front() {
                return Ok(value);
            }
            let message = self.wire_read(deadline)?;
            self.handle(message)?;
        }
    }
    pub(crate) fn close(&mut self) -> io::Result<()> {
        let _ = self.send(None, "Browser.close", json!({}));
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if let Some(status) = self.process.child.try_wait()? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(fault())
                };
            }
            if Instant::now() >= deadline {
                return Err(fault());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(test)]
#[path = "core_browser_firefox_tests.rs"]
mod tests;
