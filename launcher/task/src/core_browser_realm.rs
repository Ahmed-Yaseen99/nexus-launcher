//! Bind page replies to a live default realm of the owned sign-in tab.
#![allow(dead_code)] // Consumed by the Rust sign-in driver once wired.

use std::io;

use serde_json::{json, Value};

use crate::core_auth_protocol::{trusted_url, Session};

fn invalid() -> io::Error { io::Error::other("The sign-in page is no longer available") }

struct Realm {
    numeric_id: u64,
    unique_id: String,
    origin: String,
}

pub struct PageReply {
    generation: u64,
    signer_session: u64,
    unique_id: String,
    origin: String,
    payload: String,
}

impl PageReply {
    /// Evaluate only a fixed expression in the same unique realm. Do not use
    /// its numeric ID, which Chromium can reuse across process navigations.
    pub fn origin_query(&self) -> Value {
        json!({"expression":"location.origin","uniqueContextId":self.unique_id,"returnByValue":true})
    }
}

pub struct RealmGuard {
    cdp_session: String,
    main_frame: String,
    binding: String,
    generation: u64,
    signer_session: Option<u64>,
    document_origin: Option<String>,
    realm: Option<Realm>,
}

impl RealmGuard {
    pub fn new(cdp_session: &str, main_frame: &str, binding: &str) -> Self {
        Self { cdp_session: cdp_session.into(), main_frame: main_frame.into(), binding: binding.into(),
            generation: 0, signer_session: None, document_origin: None, realm: None }
    }

    /// `None` on close. Starting or closing a signer leg always retires any
    /// browser proof that was captured for the previous leg.
    pub fn select(&mut self, signer_session: Option<u64>) {
        self.signer_session = signer_session;
        self.document_origin = None;
        self.invalidate();
    }

    pub(crate) fn has_trusted_document(&self) -> bool { self.document_origin.is_some() }

    pub(crate) fn context_query(&self, context: &str) -> Option<Value> {
        let realm = self.realm.as_ref()?;
        self.signer_session?;
        let message = json!({"type":"callback","value":{"name":"CloudExperienceHost.getContext",
            "args":["CloudExperienceHost","TokenBroker","TokenBroker", "{\"PrivatePropertyBag\":1,\"PasswordlessConnect\":1,\"PreferAssociate\":1,\"ChromelessUI\":0}"], "context":context}}).to_string();
        let expression = format!("if (window === window.top && location.origin === {}) {{ globalThis[\"CloudExperienceHost.Bridge.dispatchMessage\"]({}); }}",
            serde_json::to_string(&realm.origin).ok()?, serde_json::to_string(&message).ok()?);
        Some(json!({"expression":expression,"uniqueContextId":realm.unique_id,"returnByValue":true}))
    }

    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.realm = None;
    }

    pub fn observe(&mut self, event: &Value) -> io::Result<Option<PageReply>> {
        let method = event["method"].as_str().unwrap_or_default();
        let p = &event["params"];
        if method == "Target.detachedFromTarget" && p["sessionId"].as_str() == Some(&self.cdp_session) {
            self.select(None);
            return Err(invalid());
        }
        if event["sessionId"].as_str() != Some(&self.cdp_session) { return Ok(None); }
        match method {
            "Page.windowOpen" | "Inspector.detached" | "Inspector.targetCrashed" => {
                self.select(None);
                return Err(invalid());
            }
            "Page.frameStartedNavigating" if p["frameId"].as_str() == Some(&self.main_frame) => {
                self.document_origin = None;
                self.invalidate();
            }
            "Page.frameNavigated" if p["frame"].get("parentId").is_none() => {
                self.invalidate();
                self.main_frame = p["frame"]["id"].as_str().filter(|s| !s.is_empty()).ok_or_else(invalid)?.into();
                let url = p["frame"]["url"].as_str().ok_or_else(invalid)?;
                self.document_origin = trusted_url(url).map(|url| url.origin().ascii_serialization());
                if self.signer_session.is_some() && self.document_origin.is_none() && url != "about:blank" {
                    self.select(None);
                    return Err(invalid());
                }
            }
            "Runtime.executionContextsCleared" => self.invalidate(),
            "Runtime.executionContextDestroyed" if self.realm.as_ref().is_some_and(|realm| {
                p["executionContextId"].as_u64() == Some(realm.numeric_id)
                    || p["executionContextUniqueId"].as_str() == Some(&realm.unique_id)
            }) => self.invalidate(),
            "Runtime.executionContextCreated" => {
                let context = &p["context"];
                let aux = &context["auxData"];
                if self.signer_session.is_none() || aux["isDefault"] != true || aux["frameId"].as_str() != Some(&self.main_frame) {
                    return Ok(None);
                }
                self.invalidate();
                let Some(origin) = self.document_origin.as_deref().filter(|origin| context["origin"].as_str() == Some(origin)) else { return Ok(None) };
                let numeric_id = context["id"].as_u64().filter(|id| *id > 0).ok_or_else(invalid)?;
                let unique_id = context["uniqueId"].as_str().filter(|id| !id.is_empty() && id.len() <= 256).ok_or_else(invalid)?;
                self.realm = Some(Realm { numeric_id, unique_id: unique_id.into(), origin: origin.into() });
            }
            "Runtime.bindingCalled" => {
                let (Some(signer_session), Some(realm)) = (self.signer_session, &self.realm) else { return Ok(None) };
                if p["name"].as_str() != Some(&self.binding) || p["executionContextId"].as_u64() != Some(realm.numeric_id) {
                    return Ok(None);
                }
                let Some(payload) = p["payload"].as_str().filter(|value| value.len() <= 65_536) else { return Ok(None) };
                return Ok(Some(PageReply { generation: self.generation, signer_session, unique_id: realm.unique_id.clone(),
                    origin: realm.origin.clone(), payload: payload.into() }));
            }
            _ => {}
        }
        Ok(None)
    }

    /// Caller must dispatch any interleaved CDP events before using this reply.
    /// Passing the origin check never overrides the signer's own session guard.
    pub fn confirm(&self, reply: PageReply, origin_result: &Value, signer: &Session) -> io::Result<Option<Value>> {
        let same_realm = self.realm.as_ref().is_some_and(|realm| realm.unique_id == reply.unique_id && realm.origin == reply.origin);
        if self.generation != reply.generation || self.signer_session != Some(reply.signer_session) || !same_realm
            || origin_result.get("exceptionDetails").is_some() || origin_result["result"]["value"].as_str() != Some(&reply.origin) {
            return Ok(None);
        }
        signer.ipc(reply.signer_session, &reply.payload).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_auth_protocol::Frame;
    use std::collections::BTreeMap;

    const ORIGIN: &str = "https://login.live.com";
    fn event(method: &str, params: Value) -> Value { json!({"sessionId":"tab","method":method,"params":params}) }
    fn frame(url: &str) -> Value { event("Page.frameNavigated", json!({"frame":{"id":"main","url":url}})) }
    fn context(number: u64, unique: &str, owner: &str, origin: &str, default: bool) -> Value {
        event("Runtime.executionContextCreated", json!({"context":{"id":number,"uniqueId":unique,"origin":origin,"auxData":{"frameId":owner,"isDefault":default}}}))
    }
    fn binding(number: u64) -> Value { event("Runtime.bindingCalled", json!({"name":"privateBinding","executionContextId":number,"payload":"inert sample"})) }
    fn evaluation(origin: &str) -> Value { json!({"result":{"value":origin}}) }
    fn signer() -> Session {
        let mut signer = Session::default();signer.receive(&Frame::Ready).unwrap();
        signer.receive(&Frame::Open { session: 1, url: trusted_url(ORIGIN).unwrap(), headers: BTreeMap::new() }).unwrap();
        signer
    }
    fn trusted(guard: &mut RealmGuard, id: &str) {
        guard.observe(&frame(ORIGIN)).unwrap();
        guard.observe(&context(5,id,"main",ORIGIN,true)).unwrap();
    }

    #[test]
    fn only_current_default_main_realm_and_rechecked_origin_can_forward() {
        let mut guard = RealmGuard::new("tab","main","privateBinding");guard.select(Some(1));
        guard.observe(&frame("about:blank")).unwrap();
        guard.observe(&context(5,"blank","main",ORIGIN,true)).unwrap();
        assert!(guard.observe(&binding(5)).unwrap().is_none());
        trusted(&mut guard,"first");
        guard.observe(&context(6,"iframe","iframe",ORIGIN,true)).unwrap();
        guard.observe(&context(7,"world","main",ORIGIN,false)).unwrap();
        assert!(guard.observe(&binding(6)).unwrap().is_none() && guard.observe(&binding(7)).unwrap().is_none());
        let mut foreign = binding(5);foreign["sessionId"] = "other".into();
        assert!(guard.observe(&foreign).unwrap().is_none());
        let reply = guard.observe(&binding(5)).unwrap().unwrap();
        assert_eq!(reply.origin_query()["uniqueContextId"],"first");
        assert!(guard.confirm(reply,&evaluation("https://unrelated.invalid"),&signer()).unwrap().is_none());
        let reply = guard.observe(&binding(5)).unwrap().unwrap();
        assert_eq!(guard.confirm(reply,&evaluation(ORIGIN),&signer()).unwrap(),Some(json!({"type":"ipc","session":1,"payload":"inert sample"})));
    }

    #[test]
    #[ignore = "requires private Xvfb and a fresh browser directory"]
    fn actual_chrome_blank_page_cannot_forward_binding() {
        use crate::{core_browser_navigation::DocumentGuard, core_browser_pipe::BrowserPipe};
        use std::time::{Duration, Instant};
        let scratch = std::env::var("NEXUS_PRIVATE_BROWSER_TEST_ROOT").unwrap();
        let display = std::env::var("DISPLAY").unwrap();
        let bus = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap();
        let mut pipe = BrowserPipe::spawn(std::path::Path::new(&scratch), &[("DISPLAY", &display), ("DBUS_SESSION_BUS_ADDRESS", &bus)]).unwrap();
        let document = DocumentGuard::attach(&mut pipe, trusted_url(ORIGIN).unwrap(), BTreeMap::new()).unwrap();
        let session = Some(document.session());
        let mut guard = RealmGuard::new(document.session(), document.main_frame(), "nexusInertFixture");
        guard.select(Some(1));
        let enable = pipe.send(session, "Runtime.enable", json!({})).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut saw_context = false;
        loop {
            let message = pipe.read(deadline).unwrap();
            if message["method"] == "Runtime.executionContextCreated"
                && message["params"]["context"]["auxData"]["isDefault"] == true {
                saw_context = true;
            }
            assert!(guard.observe(&message).unwrap().is_none());
            if message["id"].as_u64() == Some(enable) {
                assert!(message.get("result").is_some());
                break;
            }
        }
        assert!(saw_context);
        pipe.startup_scoped(session, "Runtime.addBinding", json!({"name":"nexusInertFixture"})).unwrap();
        let evaluate = pipe.send(session, "Runtime.evaluate", json!({"expression":"nexusInertFixture('inert test')"})).unwrap();
        let mut saw_binding = false;
        loop {
            let message = pipe.read(deadline).unwrap();
            if message["method"] == "Runtime.bindingCalled" {
                assert_eq!(message["params"]["payload"], "inert test");
                saw_binding = true;
            }
            assert!(guard.observe(&message).unwrap().is_none());
            if message["id"].as_u64() == Some(evaluate) {
                assert!(message.get("result").is_some());
                assert!(message["result"].get("exceptionDetails").is_none());
                break;
            }
        }
        assert!(saw_binding);
        pipe.close().unwrap();
        println!("PASS: real Chrome emitted the inert binding from about:blank; Rust did not authorize forwarding it.");
    }

    #[test]
    fn replacement_and_signer_close_retire_pending_proofs() {
        let mut guard = RealmGuard::new("tab","main","privateBinding");guard.select(Some(1));trusted(&mut guard,"first");
        let old = guard.observe(&binding(5)).unwrap().unwrap();
        guard.observe(&event("Page.frameStartedNavigating",json!({"frameId":"main"}))).unwrap();
        trusted(&mut guard,"replacement");
        assert!(guard.confirm(old,&evaluation(ORIGIN),&signer()).unwrap().is_none());
        let pending = guard.observe(&binding(5)).unwrap().unwrap();
        let mut signer = signer();signer.receive(&Frame::Close{session:1}).unwrap();
        assert!(guard.confirm(pending,&evaluation(ORIGIN),&signer).is_err());
        let pending = guard.observe(&binding(5)).unwrap().unwrap();
        guard.select(Some(2));
        assert!(guard.confirm(pending,&evaluation(ORIGIN),&signer).unwrap().is_none());
        assert!(guard.observe(&event("Page.windowOpen",json!({}))).is_err());
    }
}
