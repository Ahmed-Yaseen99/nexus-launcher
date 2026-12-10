//! Own the native sign-in child until OS exit. No signal is sent to the signer.
#![allow(dead_code)] // The browser and Core login driver will consume this.

use std::fs::{self, DirBuilder, File};
use std::io::{self, BufReader, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use nix::fcntl::{fcntl, FcntlArg, OFlag};
use serde_json::Value;

use crate::core::{beneath, directory, invalid, profile_directory};
use crate::core_account::portable_command;
#[cfg(test)]
use crate::core_account::cli;
use crate::core_auth_protocol::{self, Frame, Reader, Session};

fn private_directory(mut current: File, owner: u32) -> io::Result<File> {
    for name in ["portable-sdk", "sdk", "tmp"] {
        let path = beneath(&current).join(name);
        match DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error),
        }
        current = directory(&path)?;
        let info = current.metadata()?;
        if info.uid() != owner || info.mode() & 0o077 != 0 { return Err(invalid("Unsafe private signer directory")); }
    }
    Ok(current)
}

pub enum Progress {
    Pending,
    Browser(Frame),
    Exited { complete: bool },
}

pub struct Signer {
    child: Child,
    input: Option<ChildStdin>,
    output: Option<BufReader<ChildStdout>>,
    reader: Reader,
    pub session: Session,
    draining: bool,
    // Keep the lock after reaping so the caller can settle the browser and
    // confirm the local account before dropping the attempt.
    profile_lock: Option<File>,
    fresh_profile: Option<PathBuf>,
    player_store: Option<File>,
    player_vault_backend:Option<File>,
}

fn signin_args(reauthenticate:bool,player:bool)->Vec<&'static str> {
    let mut args=vec!["--external-webview-stdio","login"];
    if player {args.push("--player");}
    if reauthenticate {args.push("--reauth");}
    args
}

fn admit(stored:Option<bool>,reauthenticate:bool)->io::Result<()> {
    match (stored,reauthenticate) {
        (Some(false),false)|(Some(true),true)=>Ok(()),
        (Some(true),false)=>Err(io::Error::new(io::ErrorKind::AlreadyExists,"This profile already has a Store account; explicit reauthentication is required")),
        (Some(false),true)=>Err(io::Error::new(io::ErrorKind::NotFound,"The account changed before reauthentication")),
        (None,_)=>Err(invalid("Could not verify the existing account state")),
    }
}
impl Signer {
    /// Requires an explicit login admission by the Rust Core and a verified
    /// browser transport. Call and settle on a worker, not the UI thread.
    pub fn start(profile: &Path) -> io::Result<Self> { Self::start_kind(profile, false,None) }

    pub(crate) fn start_reauthentication(profile: &Path) -> io::Result<Self> { Self::start_kind(profile, true,None) }

    pub(crate) fn start_player(profile:&Path,expected:&crate::core_logout::Roles,cancel:&AtomicBool)->io::Result<Self> {
        Self::start_kind(profile,false,Some((expected,cancel)))
    }
    fn start_kind(profile:&Path, reauthenticate:bool, player:Option<(&crate::core_logout::Roles,&AtomicBool)>) -> io::Result<Self> {
        let component=|owner|if reauthenticate {crate::core_account::reauth_cli(owner)}else{crate::core_account::sign_in_cli(owner)};
        let owner = fs::metadata("/proc/self")?.uid();
        let (lock, verified) = match profile_directory(profile, owner) {
            Ok(lock) => (lock, None),
            Err(e) if e.kind() == io::ErrorKind::NotFound && !reauthenticate && player.is_none() => {
                // The default wizard has not completed setup yet. Verify the
                // component before creating anything, then use the same empty-slot
                // check under the lock as for a pre-existing private profile.
                let verified = component(owner)?;
                (crate::core::ensure_profile_directory(profile, owner)?, Some(verified))
            }
            Err(e) => return Err(e),
        };
        let info = lock.metadata()?;
        if info.mode() & 0o077 != 0 { return Err(invalid("Unsafe private sign-in profile")); }
        lock.try_lock().map_err(|_| invalid("The private sign-in profile is busy"))?;
        // Fresh login must never occupy an existing role. Only an explicit
        // reauthentication intent admits it, using the identity-bound component.
        // Check under the held profile lease before any native signer starts.
        let current=crate::core_account::status(profile)?;
        let player_store=if let Some((expected,_))=player {
            if crate::core_logout::Roles::observed(&current).as_ref()!=Some(expected) || !expected.active() {
                return Err(invalid("The active accounts changed before player sign-in."));
            }
            Some(crate::core_account::existing_store(profile,owner)?.ok_or_else(||invalid("No private account store is available"))?)
        } else {admit(current["stored"].as_bool(), reauthenticate)?;None};
        let bin = match verified { Some(bin) => bin, None => component(owner)? };
        private_directory(lock.try_clone()?, owner)?;
        let mut vault=false;
        if let (Some((roles,cancel)),Some(store))=(player,player_store.as_ref()) {
            let check=||->io::Result<()> {
                if cancel.load(Ordering::Acquire) {return Err(io::Error::new(io::ErrorKind::Interrupted,"Sign-in cancelled."));}
                crate::core_entitlements::lease_owner(profile,&lock).map_err(|_|invalid("The sign-in profile changed."))?;
                crate::core_saved_accounts::same_store(profile,owner,store)?;
                if crate::core_logout::Roles::observed(&crate::core_account::status(profile)?).as_ref()!=Some(roles) {
                    return Err(invalid("The active accounts changed before player sign-in."));
                }
                Ok(())
            };
            check()?;
            let prepare=||->io::Result<bool> {
                let available=crate::core_saved_players::player_vault_available(profile,&bin,owner)?;
                // Preserve an existing player before a possible role switch.
                // A first sign-in needs no vault mutation until it succeeds,
                // and can materialize legacy account state in the process.
                if available&&roles.player().is_some() {
                    crate::core_saved_players::ensure_player_vault(profile,&bin,owner,roles,cancel,check)?;
                }
                check()?;
                Ok(available)
            };
            vault=prepare().map_err(|error| {
                if error.kind()==io::ErrorKind::Interrupted {error}else{invalid("Could not prepare automatic Xbox player saving.")}
            })?;
        }
        let mut command = portable_command(profile, &bin);
        // This fixed CLI needs no helpers for login. An explicit non-directory
        // PATH prevents its optional SMBIOS probe from launching pkexec or
        // waiting for a desktop elevation prompt before the protocol starts.
        command.env("PATH", "/dev/null").args(signin_args(reauthenticate,player.is_some()));
        if let Some((_,cancel))=player{crate::core_saved_players::check_cancel(cancel)?;}
        let mut signer = Self::spawn(&mut command, Some(lock))?;
        signer.fresh_profile = Some(profile.to_owned());
        signer.player_store=player_store;
        signer.player_vault_backend=vault.then_some(bin);
        Ok(signer)
    }

    pub(crate) fn player_status(&self,expected:&crate::core_logout::Roles,cancel:&AtomicBool)->io::Result<Value> {
        let unavailable=||invalid("The Xbox player sign-in could not be verified.");
        let profile=self.fresh_profile.as_deref().ok_or_else(unavailable)?;
        let lease=self.profile_lock.as_ref().ok_or_else(unavailable)?;
        let captured=self.player_store.as_ref().ok_or_else(unavailable)?.metadata()?;
        let owner=crate::core_entitlements::lease_owner(profile,lease).map_err(|_|unavailable())?;
        let mut auth=crate::core_account::status(profile)?;
        let actual=crate::core_account::existing_store(profile,owner)?.ok_or_else(unavailable)?.metadata()?;
        if (captured.dev(),captured.ino())!=(actual.dev(),actual.ino()) || !expected.verifies_player_signin(&auth) {
            return Err(unavailable());
        }
        if let Some(backend)=&self.player_vault_backend {
            let roles=crate::core_logout::Roles::observed(&auth).ok_or_else(unavailable)?;
            let check=||->io::Result<()> {
                crate::core_entitlements::lease_owner(profile,lease).map_err(|_|unavailable())?;
                crate::core_saved_accounts::same_store(profile,owner,self.player_store.as_ref().ok_or_else(unavailable)?)?;
                if crate::core_logout::Roles::observed(&crate::core_account::status(profile)?).as_ref()!=Some(&roles){return Err(unavailable());}
                Ok(())
            };
            let saved=crate::core_saved_players::ensure_player_vault(profile,backend,owner,&roles,cancel,check).ok();
            check()?;
            // Report the browser login as successful even when its active
            // credentials could not be copied to the reusable saved list.
            let retained=saved.as_ref().and_then(|v|v["accounts"].as_array()).is_some_and(|rows|
                roles.player().is_some_and(|player|rows.iter().any(|row|row.as_str()==Some(player))));
            if let Some(saved)=saved {auth["savedPlayers"]=saved;}
            auth["playerSaved"]=retained.into();
        }
        Ok(auth)
    }

    pub(crate) fn first_library_page(&self, market: &str, library: &mut crate::core_library::Library) -> Result<Value, crate::core_library::Error> {
        let unavailable = || crate::core_library::Error::Verify(crate::core_entitlements::VerifyError::Unavailable);
        let profile = self.fresh_profile.as_ref().ok_or_else(unavailable)?;
        let lease = self.profile_lock.as_ref().ok_or_else(unavailable)?;
        library.after_login(profile, market, lease)
    }

    fn spawn(command: &mut Command, lock: Option<File>) -> io::Result<Self> {
        let child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let mut this = Self { child, input: None, output: None, reader: Reader::default(), session: Session::default(),
            draining: false, profile_lock: lock, fresh_profile: None, player_store:None, player_vault_backend:None };
        this.input = this.child.stdin.take();
        this.output = this.child.stdout.take().map(BufReader::new);
        let fd = this.output.as_ref().ok_or_else(|| invalid("Missing signer pipe"))?.get_ref().as_raw_fd();
        fcntl(fd, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).map_err(io::Error::from)?;
        Ok(this)
    }

    fn write(&mut self, value: &Value) -> io::Result<()> {
        core_auth_protocol::send(self.input.as_mut().ok_or_else(|| invalid("The signer input is closed"))?, value)
    }

    /// Accept only the dispatcher’s verified IPC result for the active leg.
    pub(crate) fn forward(&mut self, reply: &Value) -> io::Result<()> {
        if reply["type"] != "ipc" { return Err(invalid("Invalid sign-in reply")); }
        let session = reply["session"].as_u64().ok_or_else(|| invalid("Invalid sign-in reply"))?;
        let payload = reply["payload"].as_str().ok_or_else(|| invalid("Invalid sign-in reply"))?;
        let kind = serde_json::from_str::<Value>(payload).ok().map(|p| {
            if p.get("sDAToken").is_some() { "provider-result-forwarded" }
            else if p["type"] == "invoke" { "host-context-forwarded" } else { "other-host-message-forwarded" }
        }).unwrap_or("unrecognized-host-message-forwarded");
        eprintln!("NEXUS_SIGNIN_STAGE {kind}");
        self.write(&self.session.ipc(session, payload)?)
    }

    #[cfg(test)]
    pub(crate) fn test_child(command: &mut Command) -> io::Result<Self> {
        Self::spawn(command, None)
    }

    #[cfg(test)]
    pub(crate) fn reap_disposable_test_child(&mut self) -> io::Result<()> {
        if self.child.try_wait()?.is_none() { self.child.kill()?; self.child.wait()?; }
        Ok(())
    }

    pub fn cancel(&mut self) -> io::Result<()> {
        let result = self.session.cancel().map_or(Ok(()), |command| self.write(&command));
        self.input.take();
        self.draining = true;
        result
    }

    pub fn poll(&mut self) -> io::Result<Progress> {
        if let Some(output) = self.output.as_mut() {
            if self.draining {
                // Discard a bounded amount per tick without retaining account data.
                let mut scratch = [0; 8192];
                match output.read(&mut scratch) {
                    Ok(0) => { self.output.take(); }
                    Ok(_) => (),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted => (),
                    Err(e) => return Err(e),
                }
            } else {
                match self.reader.next(output) {
                    Ok(Some(frame)) => {
                        eprintln!("NEXUS_SIGNIN_STAGE {}", match &frame {
                            Frame::Ready => "signer-ready", Frame::Open { .. } => "signer-open-leg",
                            Frame::Context { .. } => "signer-context", Frame::Close { .. } => "signer-close-leg",
                        });
                        let result = self.session.receive(&frame)
                            .and_then(|reply| reply.map_or(Ok(()), |reply| self.write(&reply)));
                        if let Err(error) = result { let _ = self.cancel(); return Err(error); }
                        return Ok(Progress::Browser(frame));
                    }
                    Ok(None) => { self.output.take(); self.input.take(); }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted => (),
                    Err(e) => { let _ = self.cancel(); return Err(e); }
                }
            }
        }
        if self.output.is_none() {
            if let Some(status) = self.child.try_wait()? {
                self.input.take();
                return Ok(Progress::Exited { complete: self.session.completed(status.success()) });
            }
        }
        Ok(Progress::Pending)
    }
}

impl Drop for Signer {
    fn drop(&mut self) {
        let _ = self.cancel();
        // Closing output allows a child with nobody left to read to unwind.
        // Never signal-kill a signer that might be committing credentials.
        self.output.take();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn player_signer_uses_explicit_role_and_never_creates_an_unsigned_profile() {
        assert_eq!(signin_args(false,true),["--external-webview-stdio","login","--player"]);
        assert_eq!(signin_args(false,false),["--external-webview-stdio","login"]);
        assert_eq!(signin_args(true,false),["--external-webview-stdio","login","--reauth"]);
        let slot=tempfile::Builder::new().prefix("player-signin-admission-").tempdir_in(crate::core::profiles_root()).unwrap();
        let profile=slot.path().join("service");
        let roles=crate::core_logout::Roles::request(&[Value::String("inert store".into()),Value::Null]).unwrap();
        assert!(Signer::start_player(&profile,&roles,&AtomicBool::new(false)).is_err());assert!(!profile.exists());
        let owner=fs::metadata("/proc/self").unwrap().uid();
        drop(crate::core::ensure_profile_directory(&profile,owner).unwrap());
        assert!(Signer::start_player(&profile,&roles,&AtomicBool::new(false)).is_err());assert_eq!(fs::read_dir(&profile).unwrap().count(),0);
        let binary=crate::core_account::sign_in_cli(owner).unwrap();
        let mut command=portable_command(&profile,&binary);command.args(["login","--help"]);
        let bytes=crate::core_account::read_bounded(&mut command,4096,Duration::from_secs(6)).unwrap();
        assert!(std::str::from_utf8(&bytes).unwrap().contains("--player"));assert_eq!(fs::read_dir(&profile).unwrap().count(),0);
    }
    #[test]
    fn reauthentication_never_creates_a_missing_profile_or_uses_an_unpinned_component(){
        let slot=tempfile::Builder::new().prefix("reauth-admission-").tempdir_in(crate::core::profiles_root()).unwrap();
        let missing=slot.path().join("service");
        assert_eq!(Signer::start_reauthentication(&missing).err().unwrap().kind(),io::ErrorKind::NotFound);
        assert!(!missing.exists());
        let owner=fs::metadata("/proc/self").unwrap().uid();
        let binary=crate::core_account::reauth_cli(owner).unwrap();
        let mut command=portable_command(&missing,&binary);command.args(["login","--help"]);
        let bytes=crate::core_account::read_bounded(&mut command,4096,Duration::from_secs(6)).unwrap();
        assert!(std::str::from_utf8(&bytes).unwrap().contains("--reauth"));assert!(!missing.exists());
    }
    #[test]
    fn reauthentication_admission_never_changes_an_implicit_first_login_intent(){
        assert!(admit(Some(false),false).is_ok());assert!(admit(Some(true),true).is_ok());
        assert_eq!(admit(Some(true),false).unwrap_err().kind(),io::ErrorKind::AlreadyExists);
        assert_eq!(admit(Some(false),true).unwrap_err().kind(),io::ErrorKind::NotFound);
        assert!(admit(None,false).is_err()&&admit(None,true).is_err());
    }
    #[test]
    #[ignore = "requires the private offline synthetic saved-account fixture"]
    fn fresh_login_refuses_an_existing_license_account_before_starting() {
        assert!(Path::new("/offline-signer-fixture").is_file());
        let net = fs::read_to_string("/proc/self/net/dev").unwrap();
        assert_eq!(net.lines().filter_map(|s| s.split_once(':').map(|(name, _)| name.trim())).collect::<Vec<_>>(), ["lo"]);
        let profile = crate::core::profiles_root().join("offline-signer-fixture/service");
        let state = crate::core_account::status(&profile).unwrap();
        assert!(state["stored"] == true && state["username"] == "offline-fixture.invalid");
        let tmp = profile.join("portable-sdk/sdk/tmp");
        assert!(!tmp.exists());
        assert!(matches!(Signer::start(&profile), Err(e) if e.kind() == io::ErrorKind::AlreadyExists));
        assert!(!tmp.exists(), "must return before creating the signer workspace");
        assert!(crate::core_account::status(&profile).unwrap() == state);
        profile_directory(&profile, fs::metadata("/proc/self").unwrap().uid()).unwrap().try_lock().unwrap();

        // Positive control: the same pinned CLI and parent admit a genuinely empty
        // slot. Do not give this child a browser or any account data.
        let clean = tempfile::Builder::new().prefix("empty-").tempdir_in(profile.parent().unwrap()).unwrap();
        assert!(crate::core_account::status(clean.path()).unwrap()["stored"] == false);
        let mut signer = Signer::start(clean.path()).unwrap();
        assert_eq!(signer.fresh_profile.as_deref(), Some(clean.path()));
        signer.cancel().unwrap();
        drop(signer);
        assert!(crate::core_account::status(&profile).unwrap() == state);
    }

    #[test]
    #[ignore = "requires a private mount namespace with no profile or external network"]
    fn explicit_first_login_starts_in_an_absent_default_profile() {
        use std::os::unix::fs::symlink;
        let fixture = fs::read_to_string("/first-login-mount").unwrap();
        let net = fs::read_to_string("/proc/self/net/dev").unwrap();
        assert_eq!(net.lines().filter_map(|s| s.split_once(':').map(|(n, _)| n.trim())).collect::<Vec<_>>(), ["lo"]);
        let root = crate::core::profiles_root();
        let profile = root.join("default/service");
        assert_eq!(crate::core_account::status(&profile).unwrap()["stored"], false);
        assert!(!profile.parent().unwrap().exists());
        if fixture.trim() == "missing-component" {
            assert!(Signer::start(&profile).is_err());
            assert!(!profile.parent().unwrap().exists());
            return;
        }
        assert_eq!(fixture.trim(), "verified");
        let owner = fs::metadata("/proc/self").unwrap().uid();
        let expected = crate::core_account::sign_in_cli(owner).unwrap().metadata().unwrap();
        let mut signer = Signer::start(&profile).expect("explicit login must start on a never-created default profile");
        let executing = fs::metadata(format!("/proc/{}/exe", signer.child.id())).unwrap();
        assert_eq!((executing.dev(), executing.ino()), (expected.dev(), expected.ino()));
        for path in [root.join("default"), profile.clone(), profile.join("portable-sdk/sdk/tmp")] {
            let m = fs::metadata(path).unwrap(); assert!(m.is_dir() && m.uid() == owner && m.mode() & 0o777 == 0o700);
        }
        assert!(profile_directory(&profile, owner).unwrap().try_lock().is_err());
        assert!(!profile.join(".nexus-setup-v1").exists());
        signer.cancel().unwrap(); drop(signer);
        assert_eq!(crate::core_account::status(&profile).unwrap()["stored"], false);
        profile_directory(&profile, owner).unwrap().try_lock().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), root.join("foreign")).unwrap();
        assert!(Signer::start(&root.join("foreign/service")).is_err());
        assert!(Signer::start(&root.join("typo/extra/service")).is_err());
        assert!(!root.join("typo").exists());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    #[ignore = "requires the networkless signer package integration fixture"]
    fn packaged_signer_uses_corrected_executable_or_refuses_to_start() {
        let mode = fs::read_to_string("/signer-package-fixture").unwrap();
        let net = fs::read_to_string("/proc/self/net/dev").unwrap();
        assert_eq!(net.lines().filter_map(|s| s.split_once(':').map(|(n, _)| n.trim())).collect::<Vec<_>>(), ["lo"]);
        let profile = crate::core::profiles_root().join("package-fixture/service");
        let owner = fs::metadata("/proc/self").unwrap().uid();
        let ordinary = cli(owner).unwrap().metadata().unwrap();
        assert_eq!(crate::core_account::status(&profile).unwrap()["stored"], false);
        assert!(!profile.join("portable-sdk/sdk/tmp").exists());
        match mode.trim() {
            "missing" | "wrong-binary" | "wrong-receipt" => {
                let expected = if mode.trim() == "missing" { io::ErrorKind::NotFound } else { io::ErrorKind::InvalidData };
                assert!(matches!(Signer::start(&profile), Err(e) if e.kind() == expected));
                assert!(!profile.join("portable-sdk/sdk/tmp").exists());
                return;
            }
            "valid" => (),
            _ => panic!("Unexpected fixture mode"),
        }
        let candidate = crate::core_account::sign_in_cli(owner).unwrap().metadata().unwrap();
        let identity = |meta: &fs::Metadata| (meta.dev(), meta.ino());
        assert_ne!(identity(&ordinary), identity(&candidate));
        let mut signer = Signer::start(&profile).unwrap();
        let running = fs::metadata(format!("/proc/{}/exe", signer.child.id())).unwrap();
        assert_eq!(identity(&running), identity(&candidate));
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut ready = false;
        let mut opened = false;
        loop {
            assert!(Instant::now() < deadline, "signer did not settle");
            match signer.poll().unwrap() {
                Progress::Pending => std::thread::sleep(Duration::from_millis(5)),
                Progress::Browser(Frame::Ready) if !ready => ready = true,
                Progress::Browser(Frame::Open { .. }) if ready && !opened => { opened = true; signer.cancel().unwrap(); }
                Progress::Exited { complete: false } if opened => break,
                _ => panic!("Unexpected sign-in phase"),
            }
        }
        assert_eq!(signer.child.try_wait().unwrap().unwrap().code(), Some(1));
        drop(signer);
        assert_eq!(crate::core_account::status(&profile).unwrap()["stored"], false);
    }

    #[test]
    #[ignore = "requires an owned disposable Rust profile"]
    fn cancel_writes_closed_and_holds_lock_until_real_exit() {
        let root = std::env::var("NEXUS_SIGNER_TEST_PROFILE").unwrap();
        let root = Path::new(&root);
        let owner = fs::metadata("/proc/self").unwrap().uid();
        let lock = profile_directory(root, owner).unwrap();
        lock.try_lock().unwrap();
        let marker = root.join("cancel-seen");
        let release = root.join("allow-exit");
        let mut fixture = Command::new("/bin/sh");
        fixture.env_clear().args(["-c", r#"
            printf '%s\n' 'NEXUS_AUTH_V1 {"type":"ready","version":1}'
            IFS= read -r line && [ "$line" = '{"type":"hello","version":1}' ] || exit 1
            printf '%s\n' 'NEXUS_AUTH_V1 {"type":"open","session":1,"url":"https://login.live.com/","headers":{}}'
            IFS= read -r line && [ "$line" = '{"session":1,"type":"closed"}' ] || exit 2
            : > "$1"
            for t in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
                [ -f "$2" ] && exit 0
                /usr/bin/sleep 0.1
            done
            exit 3
        "#, "signer-fixture"]).arg(&marker).arg(&release);
        let mut signer = Signer::spawn(&mut fixture, Some(lock)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline);
            match signer.poll().unwrap() {
                Progress::Browser(Frame::Open { session: 1, .. }) => break,
                Progress::Pending | Progress::Browser(Frame::Ready) => std::thread::sleep(Duration::from_millis(5)),
                _ => panic!("Unexpected signer fixture frame"),
            }
        }
        signer.cancel().unwrap();
        while !marker.exists() { assert!(Instant::now() < deadline); std::thread::sleep(Duration::from_millis(5)); }
        let other = profile_directory(root, owner).unwrap();
        assert!(other.try_lock().is_err());
        assert!(matches!(signer.poll().unwrap(), Progress::Pending));
        File::create(release).unwrap();
        loop {
            assert!(Instant::now() < deadline);
            match signer.poll().unwrap() {
                Progress::Exited { complete: false } => break,
                Progress::Pending => std::thread::sleep(Duration::from_millis(5)),
                _ => panic!("Cancelled signer was not reported correctly"),
            }
        }
        assert!(other.try_lock().is_err(), "hold the profile through account confirmation");
        drop(signer);
        other.try_lock().unwrap();
    }

    #[test]
    #[ignore = "provisions a disposable Xodus device over the network; never enters account credentials"]
    fn actual_signer_opens_and_cancels_without_elevation() {
        let profile = std::env::var_os("NEXUS_SIGNER_LIVE_PROBE_ROOT").unwrap();
        let profile = Path::new(&profile);
        let owner = fs::metadata("/proc/self").unwrap().uid();
        assert!(fs::read_dir(beneath(&profile_directory(profile, owner).unwrap())).unwrap().next().is_none(),
            "native probe requires a fresh empty profile");
        let start = Instant::now();
        let mut signer = Signer::start(profile).unwrap();
        let result = (|| -> io::Result<()> {
            let mut ready = false;
            let mut opened = false;
            while start.elapsed() < Duration::from_secs(30) {
                match signer.poll()? {
                    Progress::Browser(Frame::Ready) if !ready => ready = true,
                    Progress::Browser(Frame::Open { .. }) if ready && !opened => {
                        opened = true;
                        signer.cancel()?;
                    }
                    Progress::Exited { complete: false } if opened => {
                        if signer.child.try_wait()?.and_then(|status| status.code()) != Some(1) {
                            return Err(invalid("Native cancellation did not exit with its expected status"));
                        }
                        println!("PASS: pinned Xodus reached Ready and Open, received cancellation and exited 1 after {:.2}s. No browser or account supplied.", start.elapsed().as_secs_f64());
                        return Ok(());
                    }
                    Progress::Pending => (),
                    _ => return Err(invalid("Unexpected phase in the disposable native login probe")),
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(invalid("Disposable Xodus probe did not settle in time"))
        })();
        if result.is_err() && signer.child.try_wait().unwrap().is_none() {
            // Test-only cleanup of the exact owned child. The isolated probe
            // never launches a page or supplies a user token.
            signer.child.kill().unwrap();
            signer.child.wait().unwrap();
        }
        result.unwrap();
        let account = crate::core_account::read_status(portable_command(profile, &cli(owner).unwrap())
            .args(["account", "--json"])).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&account).unwrap()["stored"], false);
    }

    #[test]
    #[ignore = "requires the pinned Xodus artifact and a disposable Rust profile"]
    fn pinned_provider_probe_does_not_create_sdk_state() {
        use serde_json::json;
        let root = std::env::var("NEXUS_SIGNER_TEST_PROFILE").unwrap();
        let root = Path::new(&root);
        let owner = fs::metadata("/proc/self").unwrap().uid();
        let profile = profile_directory(root, owner).unwrap();
        let sdk = beneath(&profile).join("portable-sdk");
        assert!(!sdk.exists());
        let cli = cli(owner).unwrap();
        let result = crate::core_account::read_status(portable_command(root, &cli).arg("--provider-status")).unwrap();
        let value: Value = serde_json::from_slice(&result).unwrap();
        assert_eq!(value["provider"], json!("portable"));
        assert_eq!(value["state"], json!("ready"));
        assert!(!sdk.exists());
    }
}
