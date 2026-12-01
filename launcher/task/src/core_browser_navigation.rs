//! Scope Chromium document interception to the attached sign-in target.
#![allow(dead_code)] // The auth driver will consume this before loading a page.

use std::collections::BTreeMap;
use std::io;

use serde_json::{json, Value};
use url::Url;

use crate::{core_auth_protocol::trusted_url, core_browser_pipe::BrowserPipe};

fn invalid() -> io::Error { io::Error::other("The browser navigation event is not valid for sign-in") }

pub struct DocumentGuard {
    session: String,
    main_frame: String,
    initial: Url,
    headers: BTreeMap<String, String>,
    initial_headers_sent: bool,
}

impl DocumentGuard {
    /// Attach only to the dedicated blank tab. No navigation occurs here.
    pub fn attach(pipe: &mut BrowserPipe, initial: Url, headers: BTreeMap<String, String>) -> io::Result<Self> {
        if trusted_url(initial.as_str()).is_none() { return Err(invalid()); }
        let targets = pipe.startup_call("Target.getTargets", json!({}))?;
        let mut pages = targets["targetInfos"].as_array().ok_or_else(invalid)?.iter().filter(|item| item["type"] == "page");
        let blank = pages.next().filter(|item| item["url"] == "about:blank").ok_or_else(invalid)?;
        if pages.next().is_some() { return Err(invalid()); }
        let target = blank["targetId"].as_str().ok_or_else(invalid)?;
        let attachment = pipe.startup_call("Target.attachToTarget", json!({"targetId":target,"flatten":true}))?;
        let session = attachment["sessionId"].as_str().filter(|id| !id.is_empty()).ok_or_else(invalid)?.to_owned();
        pipe.startup_scoped(Some(&session), "Page.enable", json!({}))?;
        let tree = pipe.startup_scoped(Some(&session), "Page.getFrameTree", json!({}))?;
        let main_frame = tree["frameTree"]["frame"]["id"].as_str().filter(|id| !id.is_empty()).ok_or_else(invalid)?.to_owned();
        pipe.startup_call("Browser.setDownloadBehavior", json!({"behavior":"deny"}))?;
        pipe.startup_scoped(Some(&session), "Fetch.enable", json!({"patterns":[{"urlPattern":"*","resourceType":"Document","requestStage":"Request"}]}))?;
        Ok(Self { session, main_frame, initial, headers, initial_headers_sent: false })
    }

    pub(crate) fn next_leg(&self, initial: Url, headers: BTreeMap<String, String>) -> io::Result<Self> {
        if trusted_url(initial.as_str()).is_none() { return Err(invalid()); }
        Ok(Self { session: self.session.clone(), main_frame: self.main_frame.clone(), initial, headers, initial_headers_sent: false })
    }

    pub fn session(&self) -> &str { &self.session }

    pub(crate) fn main_frame(&self) -> &str { &self.main_frame }

    pub(crate) fn is_initial(&self, url: &Url) -> bool { self.initial == *url }

    #[cfg(test)]
    pub(crate) fn fixture(initial: Url) -> Self {
        Self { session: "tab".into(), main_frame: "main".into(), initial, headers: BTreeMap::new(), initial_headers_sent: false }
    }

    /// Decide before a document is requested. The caller dispatches this even
    /// while awaiting Page.navigate, which otherwise waits on Fetch itself.
    pub fn action(&mut self, event: &Value) -> io::Result<Option<(&'static str, Value)>> {
        if event["method"] != "Fetch.requestPaused" { return Ok(None); }
        if event["sessionId"].as_str() != Some(&self.session) { return Err(invalid()); }
        let p = &event["params"];
        let id = p["requestId"].as_str().filter(|id| !id.is_empty() && id.len() <= 256).ok_or_else(invalid)?;
        let request = &p["request"];
        let url = request["url"].as_str().ok_or_else(invalid)?;
        if p["resourceType"] != "Document" || trusted_url(url).is_none() {
            return Ok(Some(("Fetch.failRequest", json!({"requestId":id,"errorReason":"BlockedByClient"}))));
        }
        let mut params = json!({"requestId":id});
        if !self.initial_headers_sent && p["frameId"].as_str() == Some(&self.main_frame)
            && p.get("redirectedRequestId").is_none() && url == self.initial.as_str() {
            let existing = request["headers"].as_object().ok_or_else(invalid)?;
            if existing.len() > 256 { return Err(invalid()); }
            let mut headers = Vec::new();
            for (name, value) in existing {
                if !self.headers.contains_key(&name.to_ascii_lowercase()) {
                    headers.push(json!({"name":name,"value":value.as_str().ok_or_else(invalid)?}));
                }
            }
            headers.extend(self.headers.iter().map(|(name,value)| json!({"name":name,"value":value})));
            params["headers"] = headers.into();
            self.initial_headers_sent = true;
        }
        Ok(Some(("Fetch.continueRequest", params)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn trusted_headers_only_on_first_exact_main_request() {
        let initial = trusted_url("https://login.live.com/test?step=1").unwrap();
        let mut guard = DocumentGuard { session:"S".into(), main_frame:"MAIN".into(), initial,
            headers:BTreeMap::from([("hostapp".into(),"fixture".into())]), initial_headers_sent:false };
        let origin = guard.initial.as_str().to_owned();
        let event = |url:&str, session:&str, frame:&str| json!({"sessionId":session,"method":"Fetch.requestPaused","params":{
            "frameId":frame,"requestId":"R","resourceType":"Document", "request":{"url":url,"headers":{"HostApp":"replace", "Accept":"text/html"}}}});
        assert!(guard.action(&event(&origin,"different","MAIN")).is_err());
        assert_eq!(guard.action(&event("https://foreign.invalid/","S","MAIN")).unwrap().unwrap().0,"Fetch.failRequest");
        assert!(guard.action(&event(&origin,"S","FRAME")).unwrap().unwrap().1.get("headers").is_none());
        let mut redirected = event(&origin,"S","MAIN");redirected["params"]["redirectedRequestId"] = "OTHER".into();
        assert!(guard.action(&redirected).unwrap().unwrap().1.get("headers").is_none());
        let params = guard.action(&event(&origin,"S","MAIN")).unwrap().unwrap().1;
        assert_eq!(params["headers"],json!([{"name":"Accept","value":"text/html"},{"name":"hostapp","value":"fixture"}]));
        assert!(guard.action(&event(&origin,"S","MAIN")).unwrap().unwrap().1.get("headers").is_none());
    }

    #[test]
    #[ignore = "requires private Xvfb and a fresh browser directory"]
    fn actual_chrome_blocks_foreign_http_request() {
        let scratch = std::env::var("NEXUS_PRIVATE_BROWSER_TEST_ROOT").unwrap();
        let display = std::env::var("DISPLAY").unwrap();
        let bus = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap();
        let mut pipe = BrowserPipe::spawn(std::path::Path::new(&scratch), &[("DISPLAY",&display),("DBUS_SESSION_BUS_ADDRESS",&bus)]).unwrap();
        let mut guard = DocumentGuard::attach(&mut pipe, trusted_url("https://login.live.com/test").unwrap(), BTreeMap::new()).unwrap();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        server.set_nonblocking(true).unwrap();
        let target = format!("http://{}/must-not-arrive",server.local_addr().unwrap());
        let navigation = pipe.send(Some(guard.session()),"Page.navigate",json!({"url":target})).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let (mut blocked, mut denied) = (None,false);
        for _ in 0..64 {
            let message = pipe.read(deadline).unwrap();
            if let Some((method, params)) = guard.action(&message).unwrap() {
                assert_eq!(method, "Fetch.failRequest");
                blocked = Some(pipe.send(Some(guard.session()),method,params).unwrap());
            } else if let Some(id) = message["id"].as_u64() {
                assert_eq!(message["sessionId"].as_str(),Some(guard.session()));
                if id == navigation {
                    assert_eq!(message["result"]["errorText"], "net::ERR_BLOCKED_BY_CLIENT");
                    denied = true;
                }
                if Some(id) == blocked { assert!(message.get("error").is_none()); blocked = Some(0); }
                if denied && blocked == Some(0) { break; }
            }
        }
        assert!(denied && blocked==Some(0));
        pipe.close().unwrap();
        // Chrome may establish a speculative TCP connection before Fetch
        // pauses the document. After browser exit, prove it sent no HTTP bytes.
        use std::io::Read;
        let mut connections = 0;
        loop {
            match server.accept() {
                Ok((mut socket, _)) => {
                    connections += 1;
                    socket.set_nonblocking(false).unwrap();
                    socket.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
                    assert_eq!(socket.read(&mut [0]).unwrap(), 0, "Chrome sent data on the blocked connection");
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("Test socket failed: {e}"),
            }
        }
        println!("PASS: real Chrome returned ERR_BLOCKED_BY_CLIENT and sent zero HTTP bytes ({connections} TCP connections).");
    }
}
