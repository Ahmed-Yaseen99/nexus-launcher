use super::*;
use crate::{
    core_auth_protocol::{trusted_url, Frame, Session},
    core_browser_pipe::BrowserPipe,
    core_browser_realm::RealmGuard,
};
use std::{net::TcpListener, sync::mpsc};

fn fixture() -> (FirefoxPipe, TcpStream) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (peer, _) = listener.accept().unwrap();
    let child = Command::new("/usr/bin/true")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    (
        FirefoxPipe {
            process: Process {
                child,
                stderr: None,
            },
            socket: WebSocket::from_raw_socket(client, tungstenite::protocol::Role::Client, None),
            context: "main".into(),
            public: 0,
            wire: 0,
            pending: HashMap::new(),
            queue: VecDeque::new(),
            realms: HashMap::new(),
            realm_sequence: 0,
            binding: Some("binding".into()),
            version: "fixture".into(),
            main_realm: None,
        },
        peer,
    )
}
fn realm(id: &str, context: &str, sandbox: bool) -> Value {
    let mut p =
        json!({"realm":id,"context":context,"type":"window","origin":"https://login.live.com"});
    if sandbox {
        p["sandbox"] = "isolated".into();
    }
    json!({"method":"script.realmCreated","params":p})
}
fn notify(id: &str, context: &str) -> Value {
    json!({"method":"script.message","params":{"channel":"binding","data":{"type":"string","value":"inert"},"source":{"realm":id,"context":context}}})
}
#[test]
fn translated_realms_keep_the_existing_main_default_and_navigation_guards() {
    let (mut pipe, _peer) = fixture();
    let mut signer = Session::default();
    signer.receive(&Frame::Ready).unwrap();
    signer
        .receive(&Frame::Open {
            session: 1,
            url: trusted_url("https://login.live.com/").unwrap(),
            headers: Default::default(),
        })
        .unwrap();
    let mut guard = RealmGuard::new("main", "main", "binding");
    guard.select(Some(1));
    for event in [
        realm("R", "main", false),
        realm("FRAME", "frame", false),
        realm("WORLD", "main", true),
    ] {
        pipe.handle(event).unwrap();
        while let Some(event) = pipe.queue.pop_front() {
            assert!(guard.observe(&event).unwrap().is_none());
        }
    }
    pipe.handle(notify("R", "wrong-context")).unwrap();
    assert!(pipe.queue.is_empty());
    for id in ["FRAME", "WORLD"] {
        pipe.handle(notify(id, if id == "FRAME" { "frame" } else { "main" }))
            .unwrap();
        while let Some(event) = pipe.queue.pop_front() {
            assert!(guard.observe(&event).unwrap().is_none());
        }
    }
    pipe.handle(notify("R", "main")).unwrap();
    let proof = guard
        .observe(&pipe.queue.pop_front().unwrap())
        .unwrap()
        .unwrap();
    let id = pipe
        .send(Some("main"), "Runtime.evaluate", proof.origin_query())
        .unwrap();
    let wire = pipe.wire;
    pipe.handle(json!({"method":"browsingContext.navigationStarted","params":{"context":"main"}}))
        .unwrap();
    pipe.handle(json!({"type":"success","id":wire,"result":{"type":"success","realm":"R","result":{"type":"string","value":"https://login.live.com"}}})).unwrap();
    guard.observe(&pipe.queue.pop_front().unwrap()).unwrap();
    let response = pipe.queue.pop_front().unwrap();
    assert_eq!(response["id"], id);
    assert!(guard
        .confirm(proof, &response["result"], &signer)
        .unwrap()
        .is_none());
    assert!(pipe
        .send(
            Some("foreign"),
            "Page.navigate",
            json!({"url":"https://login.live.com/"})
        )
        .is_err());
}
#[test]
fn fragment_never_reactivates_an_older_bfcache_realm() {
    let (mut pipe, _peer) = fixture();
    pipe.handle(realm("OLD", "main", false)).unwrap();
    pipe.handle(realm("CURRENT", "main", false)).unwrap();
    pipe.queue.clear();
    pipe.handle(json!({"method":"browsingContext.fragmentNavigated","params":{"context":"main"}}))
        .unwrap();
    assert_eq!(
        pipe.queue.back().unwrap()["params"]["context"]["uniqueId"],
        "CURRENT"
    );
    pipe.handle(json!({"method":"script.realmDestroyed","params":{"realm":"CURRENT"}}))
        .unwrap();
    pipe.queue.clear();
    pipe.handle(json!({"method":"browsingContext.fragmentNavigated","params":{"context":"main"}}))
        .unwrap();
    assert!(pipe.queue.is_empty());
}
#[test]
fn translated_headers_preserve_cookie_parts_and_redirect_attribution() {
    let (mut pipe, _peer) = fixture();
    pipe.handle(json!({"method":"network.beforeRequestSent","params":{"context":"main","isBlocked":true,"navigation":"N","redirectCount":1,
        "request":{"request":"Q","url":"https://login.live.com/","destination":"document","headers":[
            {"name":"Cookie","value":{"type":"string","value":"one=1"}},
            {"name":"cookie","value":{"type":"base64","value":"dHdvPTI="}}
        ]}}})).unwrap();
    let event = pipe.queue.pop_front().unwrap();
    assert_eq!(event["method"], "Fetch.requestPaused");
    assert_eq!(
        event["params"]["request"]["headers"]["Cookie"],
        "one=1; two=2"
    );
    assert!(event["params"].get("redirectedRequestId").is_some());
}

#[test]
#[ignore = "requires installed Firefox; local document only, no account or Microsoft"]
fn actual_rust_firefox_preload_headers_unique_realm_and_clean_close() {
    real_firefox_round_trip(crate::core_login_browser::test_native_firefox());
}

#[test]
#[ignore = "requires installed Firefox Snap and snapd; local document only, no account"]
fn actual_firefox_snap_private_profile_and_clean_close() {
    assert!(crate::core_login_browser::picker_options().iter().any(|(_,id)|id==crate::core_login_browser::SNAP_FIREFOX));
    real_firefox_round_trip(crate::core_login_browser::test_snap("snap:firefox"));
}

fn real_firefox_round_trip(launch:Launch) {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").unwrap();
    let scratch = crate::core_login::scratch_for_browser(Path::new(&runtime),&launch).unwrap();
    let firefox = FirefoxPipe::headless(scratch.path(), &launch).unwrap();
    assert!(scratch.path().join("profile/.parentlock").is_file());
    let mut pipe = BrowserPipe::Firefox(firefox);
    assert!(
        pipe.startup_call("Browser.getVersion", json!({})).unwrap()["product"]
            .as_str()
            .unwrap()
            .starts_with("Firefox/")
    );
    let targets = pipe.startup_call("Target.getTargets", json!({})).unwrap();
    let target = targets["targetInfos"][0]["targetId"].as_str().unwrap();
    let session = pipe
        .startup_call(
            "Target.attachToTarget",
            json!({"targetId":target,"flatten":true}),
        )
        .unwrap()["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    pipe.startup_scoped(
        Some(&session),
        "Browser.setDownloadBehavior",
        json!({"behavior":"deny"}),
    )
    .unwrap();
    pipe.startup_scoped(
        Some(&session),
        "Runtime.addBinding",
        json!({"name":"probeBinding"}),
    )
    .unwrap();
    pipe.startup_scoped(Some(&session),"Page.addScriptToEvaluateOnNewDocument",json!({"source":"addEventListener('DOMContentLoaded',()=>globalThis.probeBinding('safe-marker'),{once:true});"})).unwrap();
    pipe.startup_scoped(Some(&session), "Fetch.enable", json!({}))
        .unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let (tx, rx) = mpsc::channel();
    let server = thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(15);
        while Instant::now() < until {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut data = Vec::new();
                    let mut buf = [0; 4096];
                    while data.len() < 16384 && !data.windows(4).any(|s| s == b"\r\n\r\n") {
                        let n = stream.read(&mut buf).unwrap();
                        if n == 0 {
                            break;
                        }
                        data.extend_from_slice(&buf[..n]);
                    }
                    let header = String::from_utf8(data)
                        .unwrap()
                        .to_ascii_lowercase()
                        .contains("x-nexus-probe: true");
                    let body=b"<!doctype html><title>Local Rust browser adapter</title><p>No account</p>";
                    write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).unwrap();
                    stream.write_all(body).unwrap();
                    let _ = tx.send(header);
                    return;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10))
                }
                Err(_) => break,
            }
        }
        let _ = tx.send(false);
    });
    let url = format!("http://{address}/");
    pipe.send(Some(&session), "Page.navigate", json!({"url":url}))
        .unwrap();
    let until = Instant::now() + Duration::from_secs(15);
    let mut main_realm = None;
    let mut binding = false;
    while Instant::now() < until {
        let event = pipe.read(until).unwrap();
        match event["method"].as_str() {
            Some("Fetch.requestPaused") => {
                let p = &event["params"];
                let mut headers: Vec<_> = p["request"]["headers"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(name, v)| json!({"name":name,"value":v}))
                    .collect();
                headers.push(json!({"name":"X-Nexus-Probe","value":"true"}));
                pipe.send(
                    Some(&session),
                    "Fetch.continueRequest",
                    json!({"requestId":p["requestId"],"headers":headers}),
                )
                .unwrap();
            }
            Some("Runtime.executionContextCreated")
                if event["params"]["context"]["auxData"]["isDefault"] == true
                    && event["params"]["context"]["auxData"]["frameId"] == session =>
            {
                main_realm = Some((
                    event["params"]["context"]["id"].clone(),
                    event["params"]["context"]["uniqueId"].clone(),
                ));
            }
            Some("Runtime.bindingCalled") => {
                assert_eq!(event["params"]["name"], "probeBinding");
                assert_eq!(event["params"]["payload"], "safe-marker");
                assert_eq!(
                    event["params"]["executionContextId"],
                    main_realm.as_ref().unwrap().0
                );
                binding = true;
                break;
            }
            _ => {}
        }
    }
    assert!(binding && rx.recv_timeout(Duration::from_secs(3)).unwrap());
    let id=pipe.send(Some(&session),"Runtime.evaluate",json!({"uniqueContextId":main_realm.unwrap().1,"expression":"location.origin","returnByValue":true})).unwrap();
    loop {
        let event = pipe.read(until).unwrap();
        if event["id"].as_u64() == Some(id) {
            assert_eq!(
                event["result"]["result"]["value"],
                format!("http://{address}")
            );
            break;
        }
    }
    pipe.close().unwrap();
    server.join().unwrap();
    scratch.close().unwrap();
    println!("PASS actual Rust Firefox adapter: fresh owned process, preload channel, initial headers, exact unique-realm origin and clean close. No Microsoft/account used.");
}
