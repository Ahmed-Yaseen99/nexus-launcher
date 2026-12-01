//! Own the native WebKit child for a first-leg sign-in attempt.
#![allow(dead_code)] // Not yet exposed by Core; second leg and packaging are pending.

use std::{collections::BTreeMap, io::{self, BufRead, BufReader, Read, Write}, path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio}, sync::mpsc, time::{Duration, Instant}};
use serde_json::{json, Value};
use url::Url;

use crate::{core_auth_attempt::AuthView, core_auth_landing::{LandingGate, FIELD_BYTES, FIELDS}, core_auth_protocol::Session};

const EVENT_LIMIT:usize = 2 * FIELD_BYTES + 128;

fn decode_fields(raw:&str)->io::Result<Vec<String>> {
    let nibble=|byte:u8| match byte { b'0'..=b'9'=>Some(byte-b'0'), b'a'..=b'f'=>Some(byte-b'a'+10), _=>None };
    let mut budget=FIELD_BYTES;
    let mut result=Vec::with_capacity(FIELDS.len());
    for part in raw.split(' ') {
        if result.len()==FIELDS.len() || part.len()%2!=0 { return Err(invalid()); }
        budget=budget.checked_sub(part.len()/2).ok_or_else(invalid)?;
        let mut field=Vec::with_capacity(part.len()/2);
        for pair in part.as_bytes().chunks_exact(2) {
            field.push(nibble(pair[0]).ok_or_else(invalid)?*16+nibble(pair[1]).ok_or_else(invalid)?);
        }
        result.push(String::from_utf8(field).map_err(|_|invalid())?);
    }
    if result.len()!=FIELDS.len() {return Err(invalid());}
    Ok(result)
}

const HEADERS: [&str;9]=["cxh-capabilities","cxh-correlationid","cxh-msabinaryversion","cxh-identityclientbinaryversion",
    "cxh-osversioninfo","cxh-platform","cxh-protocol","cxh-source","hostapp"];
fn invalid()->io::Error { io::Error::other("The private WebKit sign-in view could not continue") }

struct Leg {
    session:u64,
    child:Child,
    input:Option<ChildStdin>,
    events:mpsc::Receiver<io::Result<String>>,
    context:Option<String>,
    answered:bool,
    visible:bool,
    document:Option<(u64,String)>,
    gate:LandingGate,
    active:bool,
    awaiting_activation:bool,
}

impl Leg {
    fn landing_event(&mut self,raw:&str,signer:&Session)->io::Result<Option<Value>> {
        if let Some(nav)=raw.strip_prefix("NAV ") {
            let (generation,uri)=nav.split_once(' ').ok_or_else(invalid)?;
            let generation=generation.parse::<u64>().map_err(|_|invalid())?;
            if uri.len()>4096 || !uri.bytes().all(|b|b.is_ascii_graphic()) { return Err(invalid()); }
            self.gate.document(self.session,generation,uri)?;
            self.document=Some((generation,uri.to_owned()));
        } else if let Some(land)=raw.strip_prefix("LAND ") {
            let (generation,fields)=land.split_once(' ').ok_or_else(invalid)?;
            let generation=generation.parse::<u64>().map_err(|_|invalid())?;
            if let Some((current,uri))=self.document.as_ref().filter(|(current,_)|*current==generation) {
                return self.gate.reply(self.session,*current,uri,decode_fields(fields)?,signer);
            }
        } else { return Err(invalid()); }
        Ok(None)
    }
}
impl Leg {
    fn write(&mut self,data:&[u8])->io::Result<()> {
        let writer=self.input.as_mut().ok_or_else(invalid)?;
        writer.write_all(data)?;
        writer.flush()
    }

    fn close(&mut self)->io::Result<()> {
        // The native helper monitors stdin EOF independently of the GTK loop.
        self.input.take();
        let deadline=Instant::now()+Duration::from_secs(3);
        loop {
            if let Some(status)=self.child.try_wait()? {
                return if status.success() { Ok(()) } else { Err(invalid()) };
            }
            if Instant::now()>=deadline {
                self.child.kill()?;
                self.child.wait()?;
                return Err(invalid());
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }
}

pub(crate) struct WebkitView {
    executable:PathBuf,
    extensions:PathBuf,
    environment:Vec<(&'static str,std::ffi::OsString)>,
    leg:Option<Leg>,
    opened:bool,
}

impl WebkitView {
    /// Paths are provided by the trusted caller, never by the signer or IPC.
    /// The live test supplies locally built, isolated artifacts. Runtime
    /// artifact verification is required before this is advertised in Core.
    pub(crate) fn new(executable:PathBuf,extensions:PathBuf)->Self {
        let keys=["DISPLAY","WAYLAND_DISPLAY","XAUTHORITY","XDG_RUNTIME_DIR","HOME","TMPDIR","LANG","GDK_BACKEND","LIBGL_ALWAYS_SOFTWARE"];
        let environment=keys.into_iter().filter_map(|key|std::env::var_os(key).filter(|value|value.len()<=4096).map(|value|(key,value))).collect();
        Self {executable,extensions,environment,leg:None,opened:false}
    }

    #[cfg(test)]
    pub(crate) fn form_visible(&self)->bool { self.leg.as_ref().is_some_and(|leg|leg.visible) }
}

impl AuthView for WebkitView {
    fn open(&mut self,id:u64,url:Url,headers:BTreeMap<String,String>)->io::Result<()> {
        let initial=!self.opened;
        if (initial && (id!=1 || url.path()!="/ppsecure/InlineLogin.srf" || url.query().is_none()))
            || (!initial && (id!=2 || self.leg.as_ref().is_none_or(|leg|leg.active || leg.session!=1)))
            || url.host_str()!=Some("login.live.com") || url.scheme()!="https" || url.fragment().is_some()
            || !url.username().is_empty() || url.password().is_some() || url.port().is_some()
            || url.as_str().len()>4096 { return Err(invalid()); }
        let mut configuration=Vec::from(url.as_str().as_bytes()); configuration.push(b'\n');
        for key in HEADERS {
            let value=headers.get(key).filter(|value|value.len()<=4096&&value.bytes().all(|b|(0x20..=0x7e).contains(&b))).ok_or_else(invalid)?;
            configuration.extend_from_slice(value.as_bytes()); configuration.push(b'\n');
        }
        if !initial {
            let leg=self.leg.as_mut().ok_or_else(invalid)?;
            leg.gate.open(id)?;
            leg.session=id;
            leg.active=true;
            leg.awaiting_activation=true;
            let mut command=b"OPEN 2\n".to_vec();
            command.extend_from_slice(&configuration);
            return leg.write(&command);
        }
        let mut child=Command::new(&self.executable).arg(&self.extensions).env_clear()
            .envs(self.environment.iter().map(|(key,value)|(*key,value))).env("PATH","/usr/bin:/bin")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let input=child.stdin.take();
        let output=child.stdout.take();
        let (sender,events)=mpsc::sync_channel(2);
        let mut gate=LandingGate::default();
        gate.open(id)?;
        self.leg=Some(Leg{session:id,child,input,events,context:None,answered:false,visible:false,document:None,gate,active:true,awaiting_activation:false});
        self.opened=true;
        let mut reader=BufReader::new(output.ok_or_else(invalid)?);
        std::thread::Builder::new().name("webkit-private-read".into()).spawn(move|| {
            // Bounded records and queue; EOF or malformed data ends the reader.
            loop {
                let mut frame=Vec::new();
                let record=Read::take(&mut reader,(EVENT_LIMIT+2) as u64).read_until(b'\n',&mut frame).and_then(|size| {
                    if !(1..=EVENT_LIMIT+1).contains(&size) || frame.pop()!=Some(b'\n') { return Err(invalid()); }
                    String::from_utf8(frame).map_err(|_|invalid())
                });
                let failed=record.is_err();
                if sender.send(record).is_err() || failed { break; }
            }
        })?;
        self.leg.as_mut().ok_or_else(invalid)?.write(&configuration)
    }

    fn context(&mut self,id:u64,context:String)->io::Result<()> {
        let leg=self.leg.as_mut().filter(|leg|leg.session==id && !leg.answered && leg.context.as_deref()==Some(&context)).ok_or_else(invalid)?;
        let reply=json!({"type":"callback","value":{"name":"CloudExperienceHost.getContext",
            "args":["CloudExperienceHost","TokenBroker","TokenBroker",r#"{"PrivatePropertyBag":1,"PasswordlessConnect":1,"PreferAssociate":1,"ChromelessUI":0}"#],
            "context":context}});
        let mut line=serde_json::to_vec(&reply).map_err(|_|invalid())?;
        if line.len()>2048 { return Err(invalid()); }
        line.push(b'\n');
        leg.write(&line)?;
        leg.answered=true;
        Ok(())
    }

    fn close_leg(&mut self,id:u64)->io::Result<()> {
        let leg=self.leg.as_mut().filter(|leg|leg.session==id&&leg.active&&!leg.awaiting_activation).ok_or_else(invalid)?;
        leg.gate.close(id)?;
        leg.active=false;
        leg.document=None;
        leg.write(b"RETIRE\n")
    }

    fn poll_reply(&mut self,signer:&Session)->io::Result<Option<Value>> {
        let Some(leg)=self.leg.as_mut() else { return Ok(None) };
        if leg.child.try_wait()?.is_some() { return Err(invalid()); }
        match leg.events.try_recv() {
            Err(mpsc::TryRecvError::Empty)=>Ok(None),
            Err(mpsc::TryRecvError::Disconnected)=>Err(invalid()),
            Ok(record)=>{
                let raw=record?;
                if !leg.active {return Ok(None);}
                if leg.awaiting_activation {
                    if raw=="ACTIVE 2" {leg.awaiting_activation=false;}
                    return Ok(None);
                }
                if raw=="FORM-VISIBLE" && leg.answered && !leg.visible { leg.visible=true; return Ok(None); }
                if raw.starts_with("NAV ") || raw.starts_with("LAND ") { return leg.landing_event(&raw,signer); }
                if leg.context.is_some() || raw.len()>1024 { return Err(invalid()); }
                let value:Value=serde_json::from_str(&raw).map_err(|_|invalid())?;
                if value["type"]!="invoke" || value["value"]["name"]!="CloudExperienceHost.getContext" { return Err(invalid()); }
                let context=value["value"]["context"].as_str().filter(|s|(1..=512).contains(&s.len())&&!s.chars().any(char::is_control)).ok_or_else(invalid)?;
                let payload=json!({"type":"invoke","value":{"name":"CloudExperienceHost.getContext","context":context}}).to_string();
                let reply=signer.ipc(leg.session,&payload)?;
                leg.context=Some(context.to_owned());
                Ok(Some(reply))
            }
        }
    }

    fn dispose(&mut self)->io::Result<()> { self.leg.take().map_or(Ok(()),|mut leg|leg.close()) }
}

impl Drop for WebkitView { fn drop(&mut self) { let _=self.dispose(); } }
