//! Turn one verified WebKit main-document result into a signer-scoped reply.
#![allow(dead_code)] // Consumed by the native WebKit adapter once wired to login.

use std::io;
use serde_json::{Map, Value};
use url::Url;

use crate::core_auth_protocol::{trusted_url, Session};

pub(crate) const FIELDS: [&str; 7] = ["sDAToken", "sDASessionKey", "sDAStartTime", "sDAExpires", "sSTSInlineFlowToken", "sSigninName", "K"];
pub(crate) const FIELD_BYTES: usize = 48 * 1024;
const WIRE_BYTES: usize = 64 * 1024;

fn invalid() -> io::Error { io::Error::new(io::ErrorKind::InvalidData,"Invalid sign-in landing data") }

fn landing(uri:&str) -> Option<Url> {
    let suffix=uri.strip_prefix("https://login.live.com/ppsecure/post.srf")?;
    if uri.len()>4096 || uri.contains('#') || !(suffix.is_empty() || suffix.starts_with('?')) { return None; }
    trusted_url(uri)
}

struct Leg { id:u64, generation:u64, landing:Option<Url>, sent:bool }

#[derive(Default)]
pub(crate) struct LandingGate {
    latest:u64,
    leg:Option<Leg>,
}

impl LandingGate {
    pub(crate) fn open(&mut self,id:u64)->io::Result<()> {
        if self.leg.is_some() || id<=self.latest { return Err(invalid()); }
        self.latest=id;
        self.leg=Some(Leg{id,generation:0,landing:None,sent:false});
        Ok(())
    }

    pub(crate) fn close(&mut self,id:u64)->io::Result<()> {
        if !self.leg.as_ref().is_some_and(|leg|leg.id==id) { return Err(invalid()); }
        self.leg.take();
        Ok(())
    }

    /// The adapter calls this on every main-document change, including an
    /// off-scope navigation. Metadata must come from the owned native view.
    pub(crate) fn document(&mut self,id:u64,generation:u64,uri:&str)->io::Result<()> {
        let leg=self.leg.as_mut().filter(|leg|leg.id==id&&generation>leg.generation).ok_or_else(invalid)?;
        leg.generation=generation;
        leg.landing=landing(uri);
        Ok(())
    }

    pub(crate) fn reply(&mut self,id:u64,generation:u64,uri:&str,fields:Vec<String>,signer:&Session)->io::Result<Option<Value>> {
        let Some(leg)=self.leg.as_mut().filter(|leg|leg.id==id&&!leg.sent&&leg.generation==generation) else { return Ok(None) };
        let Some(uri)=landing(uri) else { return Ok(None) };
        if leg.landing.as_ref()!=Some(&uri) { return Ok(None); }
        if fields.len()!=FIELDS.len() || fields[0].is_empty() { return Err(invalid()); }
        let mut budget=FIELD_BYTES;
        let mut object=Map::new();
        for (key,value) in FIELDS.into_iter().zip(fields) {
            budget=budget.checked_sub(value.len()).ok_or_else(invalid)?;
            if value.contains('\0') { return Err(invalid()); }
            object.insert(key.into(),Value::String(value));
        }
        let payload=serde_json::to_string(&object).map_err(|_|invalid())?;
        if payload.len()>WIRE_BYTES { return Err(invalid()); }
        let reply=signer.ipc(id,&payload)?;
        leg.sent=true;
        Ok(Some(reply))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_auth_protocol::Frame;
    use std::collections::BTreeMap;

    const LANDING:&str="https://login.live.com/ppsecure/post.srf?fixture=1";
    fn fixture()->Vec<String> { ["dummy-token","dummy-key","dummy-start","dummy-expiry","","fixture@example.invalid","dummy-id"].map(str::to_owned).into() }
    fn start(signer:&mut Session,gate:&mut LandingGate,id:u64) {
        signer.receive(&Frame::Open{session:id,url:trusted_url("https://login.live.com/ppsecure/InlineLogin.srf").unwrap(),headers:BTreeMap::new()}).unwrap();
        gate.open(id).unwrap();
    }

    #[test]
    fn reply_is_single_use_and_bound_to_exact_document_and_signer_leg() {
        let mut signer=Session::default(); signer.receive(&Frame::Ready).unwrap();
        let mut gate=LandingGate::default(); start(&mut signer,&mut gate,1);
        assert!(gate.open(2).is_err());
        gate.document(1,1,LANDING).unwrap();
        gate.document(1,2,"https://login.live.com/ppsecure/post.srf-extra").unwrap();
        assert!(gate.reply(1,1,LANDING,fixture(),&signer).unwrap().is_none());
        assert!(gate.reply(1,2,LANDING,fixture(),&signer).unwrap().is_none());
        gate.document(1,3,LANDING).unwrap();
        let mut escape=fixture(); escape[0]="\"".repeat(40_000);
        assert!(gate.reply(1,3,LANDING,escape,&signer).is_err(),"escaped JSON is bounded independently");
        let first=gate.reply(1,3,LANDING,fixture(),&signer).unwrap().unwrap();
        let prop:Value=serde_json::from_str(first["payload"].as_str().unwrap()).unwrap();
        assert_eq!(prop["K"],"dummy-id"); assert_eq!(prop["sSTSInlineFlowToken"],"");
        assert!(gate.reply(1,3,LANDING,fixture(),&signer).unwrap().is_none());
        assert!(gate.close(2).is_err());
        signer.receive(&Frame::Close{session:1}).unwrap(); gate.close(1).unwrap();
        start(&mut signer,&mut gate,2); gate.document(2,1,LANDING).unwrap();
        assert!(gate.reply(1,3,LANDING,fixture(),&signer).unwrap().is_none());
        signer.cancel();
        assert!(gate.reply(2,1,LANDING,fixture(),&signer).is_err());
    }

    #[test]
    #[ignore = "subprocess fixture; only the parent test opts in"]
    fn fixture_signer() {
        use serde_json::json;
        use std::io::{BufRead,Write};
        if std::env::var("NEXUS_AUTH_FIXTURE_CHILD").as_deref()!=Ok("1") { return; }
        let mut input=std::io::stdin().lock();
        let mut out=std::io::stdout().lock();
        let send=|out:&mut std::io::StdoutLock<'_>,v:Value| {
            writeln!(out,"\nNEXUS_AUTH_V1 {v}").unwrap(); out.flush().unwrap();
        };
        let read=|source:&mut std::io::StdinLock<'_>| -> Value {
            let mut line=String::new(); source.read_line(&mut line).unwrap(); serde_json::from_str(&line).unwrap()
        };
        send(&mut out,json!({"type":"ready","version":1}));
        assert_eq!(read(&mut input),json!({"type":"hello","version":1}));
        for id in [1,2] {
            send(&mut out,json!({"type":"open","session":id,"url":format!("https://login.live.com/fixture?leg={id}"),"headers":{}}));
            let answer=read(&mut input);
            assert_eq!(answer["type"],"ipc"); assert_eq!(answer["session"],id);
            let body:Value=serde_json::from_str(answer["payload"].as_str().unwrap()).unwrap();
            assert_eq!(body.as_object().unwrap().len(),FIELDS.len());
            assert_eq!(body["sDAToken"],"fixture-da-ž");
            assert_eq!(body["sSTSInlineFlowToken"],""); assert_eq!(body["K"],"dummy-k");
            send(&mut out,json!({"type":"close","session":id}));
        }
    }

    #[test]
    #[ignore = "requires hermetic Xvfb and the compiled synthetic WebKit landing probe"]
    fn two_real_webkit_documents_replace_scoped_fixture_signer_legs() {
        use crate::core_auth_attempt::{Attempt,AuthView,Settlement};
        use crate::core_signer::Signer;
        use std::process::{Command,Stdio};
        use std::time::{Instant,Duration};
        #[derive(Default)]
        struct View { gate:LandingGate, pending:Option<(u64,Vec<String>)>, retired:Option<Vec<String>> }
        impl AuthView for View {
            fn open(&mut self,id:u64,url:Url,_:BTreeMap<String,String>)->io::Result<()> {
                assert_eq!(url.as_str(),format!("https://login.live.com/fixture?leg={id}"));
                self.gate.open(id)?;
                let output=Command::new(std::env::var_os("NEXUS_WEBKIT_PROBE").unwrap())
                    .arg(std::env::var_os("NEXUS_WEBKIT_EXTENSIONS").unwrap()).arg("--emit-synthetic-fields")
                    .stdin(Stdio::null()).stderr(Stdio::null()).output()?;
                if !output.status.success() || output.stdout.len()>FIELD_BYTES+FIELDS.len() { return Err(invalid()); }
                let raw=output.stdout.strip_suffix(b"\0").ok_or_else(invalid)?;
                let fields=raw.split(|b|*b==0).map(|v|std::str::from_utf8(v).map(str::to_owned).map_err(|_|invalid())).collect::<io::Result<Vec<_>>>()?;
                // The private helper proves the mapped synthetic main route.
                // Runtime views will use committed HTTPS metadata, not a fixture alias.
                self.gate.document(id,1,LANDING)?;
                self.pending=Some((id,fields)); Ok(())
            }
            fn close_leg(&mut self,id:u64)->io::Result<()> { self.gate.close(id) }
            fn context(&mut self,_:u64,_:String)->io::Result<()> { Err(invalid()) }
            fn poll_reply(&mut self,signer:&Session)->io::Result<Option<Value>> {
                let Some((id,fields))=self.pending.take() else {return Ok(None)};
                if id==1 {self.retired=Some(fields.clone());}
                if id==2 {
                    let old=self.retired.take().ok_or_else(invalid)?;
                    assert!(self.gate.reply(1,1,LANDING,old,signer)?.is_none());
                }
                self.gate.reply(id,1,LANDING,fields,signer)
            }
            fn dispose(&mut self)->io::Result<()> { self.pending.take(); self.retired.take(); Ok(()) }
        }
        let mut command=Command::new(std::env::current_exe().unwrap());
        command.env_clear().env("NEXUS_AUTH_FIXTURE_CHILD","1")
            .args(["core_auth_landing::tests::fixture_signer","--exact","--ignored","--nocapture"]);
        let signer=Signer::test_child(&mut command).unwrap();
        let mut attempt=Attempt::new(signer,View::default());
        let deadline=Instant::now()+Duration::from_secs(35);
        loop {
            if let Some(state)=attempt.poll() {assert_eq!(state,Settlement::TransportComplete); break;}
            if Instant::now()>=deadline {attempt.cancel(); attempt.reap_disposable_test_signer().unwrap(); panic!("Fixture attempt did not settle");}
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut library = crate::core_library::Library::default();
        assert_eq!(attempt.first_library_page("US", &mut library), Err(crate::core_library::Error::Verify(crate::core_entitlements::VerifyError::Unavailable)));
        println!("PASS: two hermetic WebKit documents delivered typed fixture fields to two scoped Rust signer legs; retired data was refused. The transport-only result did not confirm a Store account.");
    }
}
