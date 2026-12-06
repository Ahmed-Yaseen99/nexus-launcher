//! Hosted Xodus authentication in an owned Chromium, using the Electron reference protocol.
use std::{collections::BTreeMap, io::{self, Read}, path::PathBuf, time::{Duration, Instant}};
use serde_json::{json, Value};
use url::Url;
use crate::{core_auth_attempt::AuthView, core_auth_protocol::Session,
    core_browser_dispatch::{Dispatcher, Outcome}, core_browser_navigation::DocumentGuard,
    core_browser_pipe::BrowserPipe};

fn unavailable() -> io::Error { io::Error::other("The private sign-in page could not continue") }

// This is the same narrow host bridge as the Electron reference, not application
// business logic or a WebAuthn shim. Passwords, cookies and passkey material never
// cross the channel. Only the provider's hosted result and getContext invocation do.
const BRIDGE: &str = r#"((name) => {
 if(window !== window.top || location.protocol !== 'https:' || location.port ||
 !['login.live.com','account.live.com','login.microsoftonline.com','login.microsoft.com','account.microsoft.com','sisu.xboxlive.com'].includes(location.hostname)) return;
 const channel=globalThis[name];
 const notify=payload=>{if(typeof payload==='string' && payload.length<=65536)channel(payload);};
 if(window.external) Object.defineProperty(window.external,'notify',{value:notify,configurable:false,writable:false});
 else Object.defineProperty(window,'external',{value:Object.freeze({notify}),configurable:false,writable:false});
 window.addEventListener('DOMContentLoaded',()=>{
   if(location.hostname!=='login.live.com' || location.pathname!=='/ppsecure/post.srf')return;
   const data=globalThis.ServerData, result={};
   if(!data || typeof data.sDAToken!=='string' || !data.sDAToken)return;
   for(const field of ['sDAToken','sDASessionKey','sDAStartTime','sDAExpires','sSTSInlineFlowToken','sSigninName','K']){
     if(typeof data[field]!=='string')return;result[field]=data[field];
   }
   notify(JSON.stringify(result));
 },{once:true});
})(__NAME__);"#;

struct Leg { id:u64, dispatcher:Dispatcher, opened:bool }
pub(crate) struct BrowserView {
    scratch:PathBuf, browser:crate::core_login_browser::Launch, display:Vec<(String,String)>, pipe:Option<BrowserPipe>,
    leg:Option<Leg>, retired:Option<DocumentGuard>, script:Option<String>, binding:Option<String>,
}
impl BrowserView {
    pub(crate) fn new(scratch:PathBuf,display:Vec<(String,String)>,browser:impl Into<crate::core_login_browser::Launch>)->Self {
        Self {scratch,browser:browser.into(),display,pipe:None,leg:None,retired:None,script:None,binding:None}
    }
    #[cfg(test)]
    fn has_opened(&self)->bool {
        self.leg.as_ref().is_some_and(|leg|leg.opened&&leg.dispatcher.has_trusted_document())
    }
}
impl AuthView for BrowserView {
    fn open(&mut self,id:u64,url:Url,headers:BTreeMap<String,String>)->io::Result<()> {
        if self.leg.is_some() {return Err(unavailable());}
        let document=if let Some(old)=self.retired.take() { old.next_leg(url.clone(),headers)? } else {
            if self.pipe.is_some() {return Err(unavailable());}
            let display:Vec<_>=self.display.iter().map(|(k,v)|(k.as_str(),v.as_str())).collect();
            let mut pipe=BrowserPipe::spawn_selected(&self.scratch,&display,&self.browser)?;
            let document=DocumentGuard::attach(&mut pipe,url.clone(),headers)?;
            pipe.startup_scoped(Some(document.session()),"Runtime.enable",json!({}))?;
            self.pipe=Some(pipe);document
        };
        let pipe=self.pipe.as_mut().ok_or_else(unavailable)?;
        let session=Some(document.session());
        if let Some(script)=self.script.take() {pipe.startup_scoped(session,"Page.removeScriptToEvaluateOnNewDocument",json!({"identifier":script}))?;}
        if let Some(name)=self.binding.take() {pipe.startup_scoped(session,"Runtime.removeBinding",json!({"name":name}))?;}
        let mut random=[0;24];std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
        let name=format!("nexusAuth{}",random.iter().map(|b|format!("{b:02x}")).collect::<String>());
        pipe.startup_scoped(session,"Runtime.addBinding",json!({"name":name}))?;
        let source=BRIDGE.replace("__NAME__",&serde_json::to_string(&name).map_err(io::Error::other)?);
        let script=pipe.startup_scoped(session,"Page.addScriptToEvaluateOnNewDocument",json!({"source":source}))?;
        self.script=Some(script["identifier"].as_str().ok_or_else(unavailable)?.into());self.binding=Some(name.clone());
        let mut dispatcher=Dispatcher::new(document,&name,id);
        dispatcher.navigate(pipe,&url)?;
        self.leg=Some(Leg{id,dispatcher,opened:false});Ok(())
    }
    fn context(&mut self,id:u64,context:String)->io::Result<()> {
        let leg=self.leg.as_mut().filter(|l|l.id==id).ok_or_else(unavailable)?;
        leg.dispatcher.context(self.pipe.as_mut().ok_or_else(unavailable)?,&context)
    }
    fn close_leg(&mut self,id:u64)->io::Result<()> {
        let leg=self.leg.take().filter(|l|l.id==id).ok_or_else(unavailable)?;
        // Preserve this attempt's ephemeral browser session between the two
        // provider legs. Each leg installs a distinct binding; old replies cannot
        // be attributed to the next one, even while navigation is in flight.
        self.retired=Some(leg.dispatcher.document().next_leg(Url::parse("https://login.live.com/").unwrap(),BTreeMap::new())?);
        Ok(())
    }
    fn poll_reply(&mut self,signer:&Session)->io::Result<Option<Value>> {
        let Some(leg)=self.leg.as_mut() else {return Ok(None)};
        match leg.dispatcher.step(self.pipe.as_mut().ok_or_else(unavailable)?,signer,Instant::now()+Duration::from_millis(20)) {
            Ok(Outcome::Idle)=>Ok(None),
            Ok(Outcome::Navigation{blocked:false})=>{leg.opened=true;Ok(None)},
            Ok(Outcome::Navigation{blocked:true})=>Err(unavailable()),
            Ok(Outcome::Reply(reply))=>Ok(Some(reply)),
            Err(e) if e.kind()==io::ErrorKind::TimedOut=>Ok(None),
            Err(e)=>Err(e),
        }
    }
    fn dispose(&mut self)->io::Result<()> {
        self.leg.take();self.retired.take();
        self.pipe.take().map_or(Ok(()),|mut pipe|pipe.close())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{core_auth_attempt::{Attempt, Settlement}, core_signer::Signer};
    use std::path::Path;

    #[test]
    #[ignore = "real installed Firefox and anonymous Microsoft/Xodus window, provisions only a test device"]
    fn actual_xodus_firefox_host_context_then_cancel_without_account(){
        hosted_context_cancel(crate::core_login_browser::test_native_firefox(),"Firefox");
    }
    #[test]
    #[ignore = "installed Firefox Snap and anonymous Microsoft/Xodus window; no user login"]
    fn actual_xodus_snap_firefox_context_then_cancel_without_account(){
        hosted_context_cancel(crate::core_login_browser::test_snap("snap:firefox"),"Firefox (Snap)");
    }
    #[test]
    #[ignore = "installed Chromium Snap and anonymous Microsoft/Xodus window; no user login"]
    fn actual_xodus_snap_chromium_context_then_cancel_without_account(){
        hosted_context_cancel(crate::core_login_browser::test_snap("snap:chromium"),"Chromium (Snap)");
    }
    #[test]
    #[ignore = "installed Brave Snap and anonymous Microsoft/Xodus window; no user login"]
    fn actual_xodus_snap_brave_context_then_cancel_without_account(){hosted_context_cancel(crate::core_login_browser::test_snap("snap:brave"),"Brave (Snap)");}
    #[test]
    #[ignore = "installed Vivaldi Snap and anonymous Microsoft/Xodus window; no user login"]
    fn actual_xodus_snap_vivaldi_context_then_cancel_without_account(){hosted_context_cancel(crate::core_login_browser::test_snap("snap:vivaldi"),"Vivaldi (Snap)");}
    #[test]
    #[ignore = "installed Opera Snap and anonymous Microsoft/Xodus window; no user login"]
    fn actual_xodus_snap_opera_context_then_cancel_without_account(){hosted_context_cancel(crate::core_login_browser::test_snap("snap:opera"),"Opera (Snap)");}
    #[test]
    #[ignore = "real installed user Flatpak Chrome and anonymous Microsoft/Xodus window"]
    fn actual_xodus_flatpak_chrome_host_context_then_cancel_without_account(){
        let app=crate::core_browser_flatpak::resolve("flatpak:user:com.google.Chrome:x86_64:stable").unwrap();
        hosted_context_cancel(crate::core_login_browser::Launch::Flatpak(app),"Flatpak Chrome");
    }
    fn hosted_context_cancel(browser:crate::core_login_browser::Launch,label:&str){
        let slot=tempfile::Builder::new().prefix("firefox-ms-").tempdir_in(crate::core::profiles_root()).unwrap();
        let root=slot.path().join("service");
        // Use a separate disposable preference profile so the signer's fresh profile
        // path remains absent. Exercise the same picker/save/resolve path as the GUI.
        let browser=if matches!(browser,crate::core_login_browser::Launch::Snap(_)) {
            let pref_slot=tempfile::Builder::new().prefix("snap-picker-").tempdir_in(crate::core::profiles_root()).unwrap();
            let pref=pref_slot.path().join("service");
            let (_,key)=crate::core_login_browser::picker_options().into_iter().find(|(name,_)|name==label).expect("Snap missing from picker");
            crate::core_login_browser::save(&pref,&key).unwrap();
            let saved=crate::core_login_browser::resolve(&pref).unwrap();assert_eq!(saved,browser);saved
        }else{browser};
        let runtime=std::env::var_os("XDG_RUNTIME_DIR").unwrap();
        let scratch=crate::core_login::scratch_for_browser(Path::new(&runtime),&browser).unwrap();
        let display=["DISPLAY","WAYLAND_DISPLAY","XAUTHORITY","XDG_RUNTIME_DIR","DBUS_SESSION_BUS_ADDRESS"].into_iter()
            .filter_map(|key|std::env::var(key).ok().map(|value|(key.to_owned(),value))).collect();
        let signer=Signer::start(&root).unwrap();
        let mut attempt=Attempt::new(signer,BrowserView::new(scratch.path().to_owned(),display,browser));
        let started=Instant::now();let mut context=false;
        while started.elapsed()<Duration::from_secs(35){
            if attempt.poll().is_some(){break;}
            if attempt.view().is_some_and(|v|v.leg.as_ref().is_some_and(|leg|leg.dispatcher.context_was_returned())){context=true;break;}
            std::thread::sleep(Duration::from_millis(5));
        }
        attempt.cancel();let until=Instant::now()+Duration::from_secs(10);let mut settlement=None;
        while Instant::now()<until {if let Some(result)=attempt.poll(){settlement=Some(result);break;}std::thread::sleep(Duration::from_millis(5));}
        if settlement.is_none(){attempt.reap_disposable_test_signer().unwrap();}
        let stored=crate::core_account::status(&root).ok().and_then(|v|v["stored"].as_bool());
        if stored!=Some(false){let _preserved=slot.keep();panic!("Unexpected account state; test profile preserved, never deleted");}
        assert!(context,"Real Microsoft host context callback was not completed");
        assert_eq!(settlement,Some(Settlement::Cancelled));
        println!("PASS actual Rust {label} + pinned Xodus: Microsoft main-realm getContext callback completed, explicit cancellation reaped owned browser/signer, stored=false. No user login.");
    }

    #[test]
    #[ignore = "requires isolated Xvfb, new scratch/profile, and provisions a test device over the network"]
    fn actual_xodus_and_chrome_open_then_cancel_without_account() {
        let root = std::env::var_os("NEXUS_SIGNER_LIVE_PROBE_ROOT").unwrap();
        let root = Path::new(&root);
        assert!(root.read_dir().unwrap().next().is_none(), "probe requires a fresh disposable profile");
        let scratch = PathBuf::from(std::env::var_os("NEXUS_PRIVATE_BROWSER_TEST_ROOT").unwrap());
        let display = ["DISPLAY", "DBUS_SESSION_BUS_ADDRESS"].into_iter()
            .map(|key| (key.to_owned(), std::env::var(key).unwrap())).collect();
        let signer = Signer::start(root).unwrap();
        let mut attempt = Attempt::new(signer, BrowserView::new(scratch, display, crate::core_login_browser::test_browser().unwrap()));
        let started = Instant::now();
        let mut committed = false;
        while started.elapsed() < Duration::from_secs(35) {
            if attempt.poll().is_some() { break; }
            if attempt.view().is_some_and(BrowserView::has_opened) { committed = true; break; }
            std::thread::sleep(Duration::from_millis(5));
        }
        let elapsed = started.elapsed();
        attempt.cancel();
        let deadline = Instant::now() + Duration::from_secs(8);
        let settlement = loop {
            if let Some(result) = attempt.poll() { break Some(result); }
            if Instant::now() >= deadline { break None; }
            std::thread::sleep(Duration::from_millis(5));
        };
        if settlement.is_none() { attempt.reap_disposable_test_signer().unwrap(); }
        assert!(committed, "no trusted main-frame commit and successful navigation observed");
        assert_eq!(settlement, Some(Settlement::Cancelled));
        assert_eq!(crate::core_account::status(root).unwrap()["stored"], false);
        println!("PASS: actual Xodus requested a page, real Chrome committed a trusted Microsoft main document in {:.2}s, and Rust cancelled and reaped both processes. No account stored.", elapsed.as_secs_f64());
    }
}
