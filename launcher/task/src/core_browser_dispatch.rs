//! Dispatch one owned sign-in tab without dropping interleaved CDP events.
#![allow(dead_code)] // Not exposed as a login method until signer integration.

use std::{collections::HashMap, io, time::Instant};

use serde_json::{json, Value};
use url::Url;

use crate::{
    core_auth_protocol::Session,
    core_browser_navigation::DocumentGuard,
    core_browser_pipe::BrowserPipe,
    core_browser_realm::{PageReply, RealmGuard},
};

const MAX_PENDING: usize = 32;

fn failed() -> io::Error { io::Error::other("The private sign-in browser could not continue") }

enum Pending {
    Navigate,
    Fetch,
    Context,
    Origin(PageReply),
}

pub enum Outcome {
    Idle,
    Navigation { blocked: bool },
    Reply(Value),
}

pub struct Dispatcher {
    document: DocumentGuard,
    realm: RealmGuard,
    pending: HashMap<u64, Pending>,
    #[cfg(test)]
    context_returned: bool,
}

impl Dispatcher {
    /// Caller configures the private binding in the attached tab before launch.
    /// One dispatcher belongs to one signer leg; do not reuse pending CDP work.
    pub fn new(document: DocumentGuard, binding: &str, signer_leg: u64) -> Self {
        let mut realm = RealmGuard::new(document.session(), document.main_frame(), binding);
        realm.select(Some(signer_leg));
        Self { document, realm, pending: HashMap::new(), #[cfg(test)] context_returned: false }
    }

    fn issue(&mut self, item: Pending, method: &str, args: Value,
        mut write: impl FnMut(&str, &str, Value) -> io::Result<u64>) -> io::Result<()> {
        if self.pending.len() >= MAX_PENDING { return Err(failed()); }
        let id = write(self.document.session(), method, args)?;
        if self.pending.insert(id, item).is_some() { return Err(failed()); }
        Ok(())
    }

    pub fn navigate(&mut self, pipe: &mut BrowserPipe, url: &Url) -> io::Result<()> {
        if !self.document.is_initial(url) || !self.pending.is_empty() { return Err(failed()); }
        self.issue(Pending::Navigate, "Page.navigate", json!({"url":url.as_str()}),
            |session, method, args| pipe.send(Some(session), method, args))
    }

    #[cfg(test)]
    pub(crate) fn context_was_returned(&self)->bool {self.context_returned}
    pub(crate) fn has_trusted_document(&self) -> bool { self.realm.has_trusted_document() }
    pub(crate) fn document(&self) -> &DocumentGuard { &self.document }
    pub(crate) fn context(&mut self, pipe: &mut BrowserPipe, context: &str) -> io::Result<()> {
        let query = self.realm.context_query(context).ok_or_else(failed)?;
        self.issue(Pending::Context, "Runtime.evaluate", query,
            |session, method, args| pipe.send(Some(session), method, args))
    }

    pub fn step(&mut self, pipe: &mut BrowserPipe, signer: &Session, deadline: Instant) -> io::Result<Outcome> {
        let message = pipe.read(deadline)?;
        self.handle(message, signer, |session, method, args| pipe.send(Some(session), method, args))
    }

    fn handle(&mut self, message: Value, signer: &Session,
        write: impl FnMut(&str, &str, Value) -> io::Result<u64>) -> io::Result<Outcome> {
        if let Some(id) = message["id"].as_u64() {
            let Some(work) = self.pending.remove(&id) else { return Ok(Outcome::Idle) };
            if message["sessionId"].as_str() != Some(self.document.session()) { return Err(failed()); }
            if message.get("error").is_some() {
                // A navigation can destroy an origin-check realm before Chrome
                // evaluates it. Treat this exactly as an unverified reply.
                return if matches!(work, Pending::Origin(_) | Pending::Context) { Ok(Outcome::Idle) } else { Err(failed()) };
            }
            let result = message.get("result").filter(|value| value.is_object()).ok_or_else(failed)?;
            return match work {
                Pending::Navigate => Ok(Outcome::Navigation { blocked: result.get("errorText").is_some() }),
                Pending::Fetch => Ok(Outcome::Idle),
                Pending::Context => {
                    #[cfg(test)]
                    if result.get("exceptionDetails").is_none(){self.context_returned=true;}
                    eprintln!("NEXUS_SIGNIN_STAGE {}", if result.get("exceptionDetails").is_some() { "context-callback-exception" } else { "context-callback-returned" });
                    Ok(Outcome::Idle)
                },
                Pending::Origin(proof) => Ok(self.realm.confirm(proof, result, signer)?.map_or(Outcome::Idle, Outcome::Reply)),
            };
        }
        // Fixed milestone names only: never print event parameters, URLs,
        // payloads, context identifiers, exceptions or account information.
        match message["method"].as_str() {
            Some("Page.frameNavigated") if message["params"]["frame"].get("parentId").is_none() => {
                let landing = message["params"]["frame"]["url"].as_str().and_then(|s| Url::parse(s).ok())
                    .is_some_and(|u| u.host_str() == Some("login.live.com") && u.path().eq_ignore_ascii_case("/ppsecure/post.srf"));
                eprintln!("NEXUS_SIGNIN_STAGE {}", if landing { "landing-committed" } else { "document-committed" });
            }
            Some("Runtime.executionContextCreated") if message["params"]["context"]["auxData"]["isDefault"] == true
                && message["params"]["context"]["auxData"]["frameId"].as_str() == Some(self.document.main_frame()) =>
                eprintln!("NEXUS_SIGNIN_STAGE main-context-created"),
            Some("Runtime.executionContextsCleared") => eprintln!("NEXUS_SIGNIN_STAGE contexts-cleared"),
            Some("Runtime.bindingCalled") => eprintln!("NEXUS_SIGNIN_STAGE host-binding-called"),
            Some("Runtime.exceptionThrown") => eprintln!("NEXUS_SIGNIN_STAGE page-exception"),
            _ => (),
        }
        if let Some(proof) = self.realm.observe(&message)? {
            eprintln!("NEXUS_SIGNIN_STAGE binding-realm-accepted");
            let query = proof.origin_query();
            self.issue(Pending::Origin(proof), "Runtime.evaluate", query, write)?;
        } else if let Some((method, args)) = self.document.action(&message)? {
            self.issue(Pending::Fetch, method, args, write)?;
        }
        Ok(Outcome::Idle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_auth_protocol::{trusted_url, Frame};
    use std::{collections::BTreeMap, time::Duration};

    const ORIGIN: &str = "https://login.live.com";
    fn signer() -> Session {
        let mut signer = Session::default();
        signer.receive(&Frame::Ready).unwrap();
        signer.receive(&Frame::Open { session: 1, url: trusted_url(ORIGIN).unwrap(), headers: BTreeMap::new() }).unwrap();
        signer
    }
    fn event(method: &str, args: Value) -> Value { json!({"method":method,"sessionId":"tab","params":args}) }
    fn response(id: u64, origin: &str) -> Value { json!({"id":id,"sessionId":"tab","result":{"result":{"value":origin}}}) }

    #[test]
    fn handles_document_while_origin_pending_and_discards_retired_origin() {
        let signer = signer();
        let mut dispatcher = Dispatcher::new(DocumentGuard::fixture(trusted_url(ORIGIN).unwrap()), "binding", 1);
        let mut next = 0u64;
        let mut commands = Vec::new();
        let mut write = |session: &str, method: &str, args: Value| {
            assert_eq!(session, "tab");
            next += 1;
            commands.push((method.to_owned(),args));
            Ok(next)
        };
        let navigate = || event("Page.frameNavigated", json!({"frame":{"id":"main","url":ORIGIN}}));
        let context = |unique: &str| event("Runtime.executionContextCreated", json!({"context":{
            "id":1,"uniqueId":unique,"origin":ORIGIN,"auxData":{"isDefault":true,"frameId":"main"}}}));
        let binding = || event("Runtime.bindingCalled", json!({"executionContextId":1,"name":"binding","payload":"inert"}));
        for message in [navigate(),context("old"),binding(),event("Fetch.requestPaused",json!({"requestId":"x",
            "resourceType":"Document","request":{"url":"http://127.0.0.1/foreign"}})),navigate(),context("new"),binding()] {
            assert!(matches!(dispatcher.handle(message,&signer,&mut write).unwrap(),Outcome::Idle));
        }
        assert!(matches!(dispatcher.handle(response(1,ORIGIN),&signer,&mut write).unwrap(),Outcome::Idle));
        assert!(matches!(dispatcher.handle(json!({"id":2,"sessionId":"tab","result":{}}),&signer,&mut write).unwrap(),Outcome::Idle));
        let fresh = dispatcher.handle(response(3,ORIGIN),&signer,&mut write).unwrap();
        assert!(matches!(fresh,Outcome::Reply(reply) if reply == json!({"type":"ipc","session":1,"payload":"inert"})));
        assert_eq!(commands.iter().map(|(method,_)| method.as_str()).collect::<Vec<_>>(),
            ["Runtime.evaluate","Fetch.failRequest","Runtime.evaluate"]);
        assert_eq!(commands[0].1["uniqueContextId"],"old");
        assert_eq!(commands[2].1["uniqueContextId"],"new");
        assert!(dispatcher.pending.is_empty());
    }

    #[test]
    #[ignore = "requires private Xvfb and a fresh browser directory"]
    fn real_chrome_dispatches_fetch_during_navigation() {
        use std::io::Read;
        let scratch = std::env::var("NEXUS_PRIVATE_BROWSER_TEST_ROOT").unwrap();
        let display = std::env::var("DISPLAY").unwrap();
        let bus = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap();
        let mut pipe = BrowserPipe::spawn(std::path::Path::new(&scratch), &[("DISPLAY", &display), ("DBUS_SESSION_BUS_ADDRESS", &bus)]).unwrap();
        let document = DocumentGuard::attach(&mut pipe, trusted_url(ORIGIN).unwrap(), BTreeMap::new()).unwrap();
        let mut dispatcher = Dispatcher::new(document,"unusedFixtureBinding",1);
        let signer = signer();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/blocked",listener.local_addr().unwrap());
        assert!(dispatcher.navigate(&mut pipe,&Url::parse(&url).unwrap()).is_err());
        // Exercise the event pump on an unsolicited navigation, not a URL the
        // Rust launcher would accept as its initial sign-in request.
        dispatcher.issue(Pending::Navigate,"Page.navigate",json!({"url":url}),
            |session,method,args| pipe.send(Some(session),method,args)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        // Disable the synthetic signer leg before the intentional blocked page
        // commits Chrome's internal error document.
        dispatcher.realm.select(None);
        let mut blocked = false;
        for _ in 0..64 {
            match dispatcher.step(&mut pipe,&signer,deadline).unwrap() {
                Outcome::Idle => {},
                Outcome::Navigation { blocked: true } => blocked = true,
                _ => panic!("Unexpected sign-in browser outcome"),
            }
            if dispatcher.pending.is_empty() { break; }
        }
        assert!(blocked && dispatcher.pending.is_empty());
        pipe.close().unwrap();
        loop {
            match listener.accept() {
                Ok((mut socket,_)) => {
                    socket.set_nonblocking(false).unwrap();
                    socket.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
                    assert_eq!(socket.read(&mut [0]).unwrap(),0);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("Test listener failed: {e}"),
            }
        }
        println!("PASS: the combined Rust dispatcher unblocked Chrome's pending navigation by denying the foreign document; no HTTP bytes were sent.");
    }
}
