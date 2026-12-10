//! Store and Xbox player sign-in worker: Xodus + the explicitly chosen installed browser.
//! Only non-sensitive status and the account/Library projections reach Slint.
use std::{io, path::{Path,PathBuf}, process::Command, sync::{Arc,atomic::{AtomicBool,Ordering},mpsc}, thread, time::{Duration,Instant}};
use serde_json::{json,Value};
use crate::{core_auth_attempt::{Attempt,Settlement},core_browser_view::BrowserView,core_signer::Signer};

pub(crate) fn forward_display(command:&mut Command) {
    for key in ["DISPLAY","WAYLAND_DISPLAY","XAUTHORITY","XDG_RUNTIME_DIR","DBUS_SESSION_BUS_ADDRESS","HOME","XDG_DATA_HOME","XDG_CONFIG_HOME"] {
        if let Ok(value)=std::env::var(key) { if !value.is_empty()&&value.len()<=4096 {command.env(key,value);} }
    }
}
pub(crate) fn can_offer()->bool {
    (std::env::var_os("DISPLAY").is_some()||std::env::var_os("WAYLAND_DISPLAY").is_some())
        && crate::core_login_browser::any_supported()
}
pub(crate) fn available(profile:&Path)->bool {
    can_offer() && backend_available() && crate::core_login_browser::resolve(profile).is_ok()
}
pub(crate) fn backend_available()->bool {
    !crate::app_paths::APPIMAGE || crate::core_managed_backend::versions().is_ok_and(|v|v.is_some())
}

pub(crate) fn reauthentication(args:&[Value])->Option<bool> {
    match args {
        []=>Some(false),
        [Value::Object(options)] if options.len()==1=>options.get("reauthenticate")?.as_bool(),
        _=>None,
    }
}

pub(crate) enum Intent {
    Store(bool),
    Player(crate::core_logout::Roles),
}
impl Intent {
    pub(crate) fn parse(args:&[Value])->Option<Self> {
        if let [Value::Bool(true),store,player]=args {
            return crate::core_logout::Roles::request(&[store.clone(),player.clone()]).map(Self::Player);
        }
        reauthentication(args).map(Self::Store)
    }
    pub(crate) fn player(&self)->bool {matches!(self,Self::Player(_))}
    pub(crate) fn admits(&self,current:&Value)->bool {
        match self {
            Self::Store(renew)=>current["stored"].as_bool()==Some(*renew),
            Self::Player(expected)=>crate::core_logout::Roles::observed(current).as_ref()==Some(expected),
        }
    }
}

struct Completed {library:Option<crate::core_library::Library>, payload:Value, account:Option<Value>}

pub(crate) enum Event {
    Note(&'static str),
    Finished { account:Value, library:Option<crate::core_library::Library>, result:Result<Value,&'static str> },
    SignedOut { account:Value, result:io::Result<()> },
    SavedAccounts { mode:crate::core_saved_accounts::Mode, result:io::Result<crate::core_saved_accounts::Updated> },
    SavedPlayers(io::Result<crate::core_saved_players::Updated>),
}
pub(crate) struct Login {
    pub id:String,
    local_account_job:bool,
    cancel:Arc<AtomicBool>,
    receiver:mpsc::Receiver<Event>,
    worker:Option<thread::JoinHandle<()>>,
}
impl Login {
    pub(crate) fn start(profile:&Path,market:&str,id:&str,intent:Intent)->io::Result<Self> {
        if !available(profile) {return Err(io::Error::other("Choose an installed supported sign-in browser"));}
        let profile=profile.to_owned();let market=market.to_owned();
        let cancel=Arc::new(AtomicBool::new(false));let stop=cancel.clone();
        let (tx,receiver)=mpsc::channel();
        let worker=thread::Builder::new().name("store-signin".into()).spawn(move||{
            let result=run(&profile,&market,&stop,&tx,&intent);
            let (library,result,account)=match result {
                Ok(done)=>(done.library,Ok(done.payload),done.account),
                Err(note)=>(None,Err(note),None),
            };
            let account=account.unwrap_or_else(||crate::core_account::status(&profile).unwrap_or_else(|_|json!({"stored":null,"running":false})));
            let _=tx.send(Event::Finished{account,library,result});
        })?;
        Ok(Self{id:id.into(),local_account_job:false,cancel,receiver,worker:Some(worker)})
    }
    pub(crate) fn sign_out(profile:&Path,id:&str,mode:crate::core_logout::Mode,expected:crate::core_logout::Roles)->io::Result<Self> {
        let profile=profile.to_owned();
        let (tx, receiver)=mpsc::channel();
        let worker=thread::Builder::new().name("store-signout".into()).spawn(move||{
            let (account,result)=crate::core_logout::run(&profile,mode,&expected);
            let _=tx.send(Event::SignedOut{account,result});
        })?;
        Ok(Self{id:id.into(),local_account_job:true,cancel:Arc::new(AtomicBool::new(false)),receiver,worker:Some(worker)})
    }
    pub(crate) fn saved_accounts(profile:&Path,id:&str,mode:crate::core_saved_accounts::Mode,expected:Option<crate::core_logout::Roles>,target:Option<String>)->io::Result<Self> {
        let profile=profile.to_owned();
        let (tx,receiver)=mpsc::channel();
        let worker=thread::Builder::new().name("saved-store-accounts".into()).spawn(move||{
            let result=crate::core_saved_accounts::run(&profile,mode,expected.as_ref(),target.as_deref());
            let _=tx.send(Event::SavedAccounts{mode,result});
        })?;
        Ok(Self{id:id.into(),local_account_job:true,cancel:Arc::new(AtomicBool::new(false)),receiver,worker:Some(worker)})
    }
    pub(crate) fn saved_players(profile:&Path,id:&str,mode:crate::core_saved_players::Mode,expected:crate::core_logout::Roles,target:Option<String>,scope:Option<String>)->io::Result<Self> {
        let profile=profile.to_owned();
        let (tx,receiver)=mpsc::channel();
        let worker=thread::Builder::new().name("saved-xbox-players".into()).spawn(move||{
            let result=crate::core_saved_players::run(&profile,mode,&expected,target.as_deref(),scope.as_deref());
            let _=tx.send(Event::SavedPlayers(result));
        })?;
        Ok(Self{id:id.into(),local_account_job:true,cancel:Arc::new(AtomicBool::new(false)),receiver,worker:Some(worker)})
    }
    pub(crate) fn local_account_job(&self)->bool {self.local_account_job}
    pub(crate) fn cancel(&self) {if !self.local_account_job {self.cancel.store(true,Ordering::Relaxed);}}
    pub(crate) fn poll(&self)->Option<Event> {self.receiver.try_recv().ok()}
}
impl Drop for Login {
    fn drop(&mut self) {self.cancel();if let Some(worker)=self.worker.take(){let _=worker.join();}}
}
pub(crate) fn browser_scratch(runtime:&Path)->io::Result<tempfile::TempDir>{
    use std::os::unix::fs::PermissionsExt;
    tempfile::Builder::new().prefix("nxs-auth-")
        .permissions(std::fs::Permissions::from_mode(0o700)).tempdir_in(runtime)
}
pub(crate) fn scratch_for_browser(runtime:&Path,browser:&crate::core_login_browser::Launch)->io::Result<tempfile::TempDir>{
    use std::os::unix::fs::{DirBuilderExt,MetadataExt};
    let uid=std::fs::metadata("/proc/self")?.uid();
    let check=|p:&Path|->io::Result<()> {
        let m=std::fs::symlink_metadata(p)?;
        if !p.is_absolute()||p.canonicalize()?!=p||!m.is_dir()||m.uid()!=uid||m.mode()&0o077!=0{return Err(crate::core::invalid("The desktop runtime directory is not private."));} Ok(())
    };
    check(runtime)?;
    use crate::core_login_browser::Launch;
    let app=match browser {Launch::Snap(app)=>format!("snap.{}",app.package),_=>return browser_scratch(runtime)};
    {
        // snap-confine gives each browser access to its own XDG runtime directory.
        // Do not put an authentication profile in the user's persistent snap data.
        let app=runtime.join(app);
        match std::fs::DirBuilder::new().mode(0o700).create(&app){Ok(())=>(),Err(e) if e.kind()==io::ErrorKind::AlreadyExists=>(),Err(e)=>return Err(e)}
        check(&app)?;
        // Keep Chromium's socket path short even with a ten-digit system UID.
        use std::os::unix::fs::PermissionsExt;
        tempfile::Builder::new().prefix("nx-").permissions(std::fs::Permissions::from_mode(0o700)).tempdir_in(app)
    }
}
fn run(profile:&PathBuf,market:&str,cancel:&AtomicBool,tx:&mpsc::Sender<Event>,intent:&Intent)->Result<Completed,&'static str> {
    let browser=crate::core_login_browser::resolve(profile).map_err(|_|"The selected sign-in browser is unavailable.")?;
    // Chromium's process-singleton socket is AF_UNIX and must fit sun_path.
    // The isolated source/profile paths are too long, including for TMPDIR.
    // Use the owner's short runtime directory; this is not persistent storage.
    let runtime=std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)
        .ok_or("The desktop runtime directory is unavailable.")?;
    let scratch=scratch_for_browser(&runtime,&browser)
        .map_err(|_|"The private browser profile could not be created.")?;
    {
        use std::os::unix::ffi::OsStrExt;
        if !browser.is_firefox()&&scratch.path().as_os_str().as_bytes().len()>48 {return Err("The browser runtime path is too long.");}
    }
    if cancel.load(Ordering::Acquire){return Err("Sign-in cancelled.");}
    let signer=match intent {
        Intent::Player(expected)=>Signer::start_player(profile,expected,cancel),
        Intent::Store(true)=>Signer::start_reauthentication(profile),
        Intent::Store(false)=>Signer::start(profile),
    }.map_err(|e|if e.kind()==io::ErrorKind::AlreadyExists {
        "This profile already has a Store account. Use Refresh status."
    }else if e.kind()==io::ErrorKind::Interrupted {"Sign-in cancelled."}
    else if intent.player() && e.to_string()=="Could not prepare automatic Xbox player saving." {
        "Could not prepare automatic Xbox player saving. The Store and active Xbox accounts were not switched."
    }else{"The native Xodus sign-in could not start."})?;
    let display=["DISPLAY","WAYLAND_DISPLAY","XAUTHORITY","XDG_RUNTIME_DIR","DBUS_SESSION_BUS_ADDRESS"].into_iter()
        .filter_map(|key|std::env::var(key).ok().map(|value|(key.to_owned(),value))).collect();
    let view=BrowserView::new(scratch.path().to_owned(),display,browser);
    let mut attempt=Attempt::new(signer,view);
    let _=tx.send(Event::Note("Waiting for Microsoft. Complete sign-in in the Nexus browser window."));
    let deadline=Instant::now()+Duration::from_secs(600);
    let mut timed_out=false;
    loop {
        if cancel.load(Ordering::Relaxed)||Instant::now()>=deadline {
            timed_out=Instant::now()>=deadline;attempt.cancel();
        }
        if let Some(settled)=attempt.poll() {
            match settled {
                Settlement::Cancelled=>return Err(if timed_out{"Microsoft sign-in timed out."}else{"Sign-in cancelled."}),
                Settlement::Failed(stage)=>{
                    use crate::core_auth_attempt::Failure;
                    return Err(match stage {
                        Failure::BrowserOpen=>"Nexus could not open the private sign-in window in the selected browser. [browser-open]",
                        Failure::BrowserProtocol=>"The private browser connection ended during Microsoft sign-in. [browser-connection]",
                        Failure::BackendProtocol=>"Nexus Backend did not complete the sign-in exchange. [backend-connection]",
                        Failure::BackendExit=>"Nexus Backend exited before Microsoft sign-in was confirmed. [backend-exit]",
                        Failure::Cleanup=>"Nexus could not confirm that the sign-in attempt closed cleanly. [sign-in-cleanup]",
                    });
                }
                Settlement::TransportComplete=>break,
            }
        }
        thread::sleep(Duration::from_millis(4));
    }
    if let Intent::Player(expected)=intent {
        let account=attempt.player_status(expected,cancel).map_err(|_|"The Xbox player sign-in could not be verified. Refresh account status.")?;
        let mut payload=json!({"stored":account["stored"],"player":account["player"]});
        if let Some(saved)=account["playerSaved"].as_bool(){payload["playerSaved"]=saved.into();}
        return Ok(Completed{library:None,payload,account:Some(account)});
    }
    let _=tx.send(Event::Note("Sign-in returned. Verifying your Microsoft Store Library..."));
    let mut library=crate::core_library::Library::default();
    let first=attempt.first_library_page(market,&mut library)
        .map_err(|_|"The account was saved, but Microsoft Store Library access could not be verified. Choose a Store region and Refresh status.")?;
    Ok(Completed{library:Some(library),payload:json!({"stored":true,"libraryVerified":true,"firstPage":first}),account:None})
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn browser_scratch_is_private_even_with_ordinary_desktop_umask() {
        use std::os::unix::fs::PermissionsExt;
        let base=tempfile::tempdir().unwrap();
        let scratch=browser_scratch(base.path()).unwrap();
        assert_eq!(scratch.path().metadata().unwrap().permissions().mode() & 0o777,0o700);
        assert!(scratch.path().read_dir().unwrap().next().is_none());
    }
    #[test]
    fn snap_scratch_is_ephemeral_and_rejects_redirected_or_shared_root(){
        use std::os::unix::fs::{PermissionsExt,symlink};
        let base=tempfile::tempdir().unwrap();let outside=tempfile::tempdir().unwrap();
        std::fs::set_permissions(base.path(),std::fs::Permissions::from_mode(0o700)).unwrap();
        let app=base.path().join("snap.firefox");let open=||scratch_for_browser(base.path(),&crate::core_login_browser::test_snap("snap:firefox"));
        symlink(outside.path(),&app).unwrap();assert!(open().is_err());assert!(outside.path().read_dir().unwrap().next().is_none());std::fs::remove_file(&app).unwrap();
        let scratch=open().unwrap();let path=scratch.path().to_owned();assert_eq!(path.parent(),Some(app.as_path()));drop(scratch);assert!(!path.exists());
        std::fs::set_permissions(&app,std::fs::Permissions::from_mode(0o770)).unwrap();assert!(open().is_err());
    }
    #[test]
    fn player_login_admits_only_the_captured_roles_and_verifies_an_unchanged_store() {
        let state=|store:Option<&str>,player:Option<&str>|json!({"stored":store.is_some(),"username":store,"player":player,"running":false});
        let with_store=state(Some("inert store"),None);
        let first=Intent::parse(&[json!(true),json!("inert store"),Value::Null]).unwrap();
        assert!(first.player() && first.admits(&with_store));
        assert!(!first.admits(&state(Some("other store"),None)));
        assert!(!first.admits(&state(Some("inert store"),Some("other player"))));
        assert!(!first.admits(&state(None,None)));
        let replacement=Intent::parse(&[json!(true),json!("inert store"),json!("old player")]).unwrap();
        assert!(replacement.admits(&state(Some("inert store"),Some("old player"))));
        let Intent::Player(roles)=replacement else {panic!("Expected player role")};
        assert!(roles.verifies_player_signin(&state(Some("inert store"),Some("new player"))));
        assert!(!roles.verifies_player_signin(&state(Some("other store"),Some("new player"))));
        assert!(!roles.verifies_player_signin(&with_store));
        let player_only=Intent::parse(&[json!(true),Value::Null,json!("old player")]).unwrap();
        assert!(player_only.admits(&state(None,Some("old player"))));
        for invalid in [vec![json!(true)],vec![json!(true),Value::Null,Value::Null],vec![json!(false),json!("inert store"),Value::Null],
            vec![json!(true),json!("inert store"),Value::Null,json!("/foreign/profile")],vec![json!({"player":true,"reauthenticate":true})]] {
            assert!(Intent::parse(&invalid).is_none());
        }
        assert!(matches!(Intent::parse(&[]),Some(Intent::Store(false))));
        assert!(matches!(Intent::parse(&[json!({"reauthenticate":true})]),Some(Intent::Store(true))));
    }
    #[test]
    fn reauthentication_requires_an_explicit_typed_intent(){
        assert_eq!(reauthentication(&[]),Some(false));
        assert_eq!(reauthentication(&[json!({"reauthenticate":true})]),Some(true));
        assert_eq!(reauthentication(&[json!({"reauthenticate":false})]),Some(false));
        for args in [vec![json!(true)],vec![json!({"reauthenticate":"true"})],vec![json!({"reauthenticate":true,"command":"sh"})],vec![json!({})],vec![json!(null)],vec![json!({"reauthenticate":true}),json!(true)]] {
            assert!(reauthentication(&args).is_none());
        }
    }
}
