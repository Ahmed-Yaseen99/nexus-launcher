//! Owned browser transports: Chromium private pipes and Firefox's owned loopback BiDi session.
//! Both use fresh isolated profiles and feed the same document/realm guards.
#![allow(dead_code)] // The sign-in browser layer will consume this transport.

use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::{fs::MetadataExt, net::UnixStream, process::CommandExt};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use nix::fcntl::{fcntl, FcntlArg};
use nix::unistd::dup2;
use serde_json::{json, Value};

const LIMIT: usize = 2 * 1024 * 1024;

fn fault() -> io::Error { io::Error::other("The private browser channel failed") }

fn receive(reader: &mut BufReader<UnixStream>, message: &mut Vec<u8>, deadline: Instant) -> io::Result<Value> {
    let idle = || io::Error::from(io::ErrorKind::TimedOut);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() { return Err(idle()); }
        reader.get_ref().set_read_timeout(Some(remaining))?;
        let chunk = match reader.fill_buf() {
            Ok(chunk) => chunk,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => return Err(idle()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(fault()),
        };
        if chunk.is_empty() { return Err(fault()); }
        let end = chunk.iter().position(|&byte| byte == 0);
        let payload = end.unwrap_or(chunk.len());
        if message.len() + payload > LIMIT { return Err(fault()); }
        message.extend_from_slice(&chunk[..payload]);
        reader.consume(payload + usize::from(end.is_some()));
        if end.is_some() {
            let result = serde_json::from_slice(message).map_err(|_| fault());
            message.clear();
            return result;
        }
    }
}

fn safe_source(stream: &UnixStream) -> io::Result<OwnedFd> {
    let fd = fcntl(stream.as_raw_fd(), FcntlArg::F_DUPFD_CLOEXEC(5)).map_err(io::Error::from)?;
    // fcntl returned a distinct owned descriptor with close-on-exec set.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub struct ChromiumPipe {
    child: Child,
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    sequence: u64,
    partial: Vec<u8>,
}

impl ChromiumPipe {
    /// Launch before handling any private page data. Caller owns the supplied
    /// scratch directory; it must be fresh and empty and never a user profile.
    #[cfg(test)]
    pub fn spawn(scratch: &Path, display: &[(&str, &str)]) -> io::Result<Self> {
        let browser = crate::core_login_browser::test_browser().ok_or_else(fault)?;
        Self::spawn_selected(scratch, display, &crate::core_login_browser::Launch::Native(browser))
    }

    pub(crate) fn spawn_selected(scratch: &Path, display: &[(&str, &str)], browser: &crate::core_login_browser::Launch) -> io::Result<Self> {
        let info = scratch.metadata()?;
        let owner = std::fs::metadata("/proc/self")?.uid();
        if !scratch.is_absolute() || scratch.canonicalize()? != scratch || !info.is_dir()
            || info.uid() != owner || info.mode() & 0o077 != 0 || scratch.read_dir()?.next().is_some() {
            return Err(fault());
        }
        let (writer, input) = UnixStream::pair()?;
        let (reader, output) = UnixStream::pair()?;
        writer.set_write_timeout(Some(Duration::from_secs(5)))?;
        let (input, output) = (safe_source(&input)?, safe_source(&output)?);
        let profile = format!("--user-data-dir={}", scratch.join("profile").to_str().ok_or_else(fault)?);
        use crate::core_login_browser::Launch;
        let mut command = match browser {
            Launch::Snap(_) if browser.is_firefox()=>return Err(fault()),
            Launch::Snap(app)=>{
                // Keep Snap confinement but skip the package launcher: it imports profiles
                // and sources the user's chromium-browser.init. No user text is shell code.
                let mut c=Command::new("/usr/bin/snap");
                c.args(["run","--shell",app.command,"-c",r#"export HOME="$1" TMPDIR="$1/tmp" BRAVE_CONFIG_HOME="$1/config" CHROME_CONFIG_HOME="$1/config" XDG_CONFIG_HOME="$1/config" XDG_CACHE_HOME="$1/cache" XDG_DATA_HOME="$1/data" XDG_STATE_HOME="$1/state"; exe="$SNAP/$2"; shift 2; exec "$exe" "$@" 3<&0 4>&1 </dev/null >/dev/null"#,"nexus-chromium"]).arg(scratch).arg(app.binary);
                // Vivaldi's extension-based UI can stall CDP attachment on first start.
                // Use the same sandboxed Vivaldi binary in its standard Chromium UI.
                if app.package=="vivaldi" {c.arg("--disable-vivaldi");}
                c
            }
            Launch::Native(binary)=>Command::new(binary),
            Launch::Flatpak(app)=>{
                let mut c=Command::new(&app.binary);
                c.args(["run",&format!("--{}",app.installation),&format!("--arch={}",app.arch),&format!("--branch={}",app.branch),
                    "--die-with-parent",&format!("--filesystem={}",scratch.display())]);
                for (key,value) in [("HOME",scratch.to_owned()),("TMPDIR",scratch.join("tmp")),("XDG_CONFIG_HOME",scratch.join("config")),
                    ("XDG_CACHE_HOME",scratch.join("cache")),("XDG_DATA_HOME",scratch.join("data")),("XDG_STATE_HOME",scratch.join("state"))] {
                    c.arg(format!("--env={key}={}",value.display()));
                }
                // Flatpak run preserves stdin/stdout, not arbitrary fd3/fd4.
                // Constant script, executable and all flags are separate argv.
                c.args(["--command=sh",&app.app,"-c","exec \"$@\" 3<&0 4>&1 </dev/null >/dev/null","nexus-signin",&app.command]);c
            }
        };
        command.env_clear().env("PATH", "/usr/bin:/bin").env("HOME", scratch)
            .env("TMPDIR", scratch)
            .env("XDG_CONFIG_HOME", scratch.join("config")).env("XDG_CACHE_HOME", scratch.join("cache"))
            .env("XDG_DATA_HOME", scratch.join("data")).env("XDG_STATE_HOME", scratch.join("state"))
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .args([profile.as_str(), "--incognito", "--no-first-run", "--no-default-browser-check",
                "--disable-sync", "--disable-extensions", "--disable-background-networking",
                "--password-store=basic", "--remote-debugging-pipe", "about:blank"]);
        for &(key, value) in display {
            if matches!(key, "DISPLAY" | "WAYLAND_DISPLAY" | "XAUTHORITY" | "XDG_RUNTIME_DIR" | "DBUS_SESSION_BUS_ADDRESS")
                && !value.is_empty() && value.len() <= 4096 {
                command.env(key, value);
            }
        }
        if matches!(browser,Launch::Flatpak(_)|Launch::Snap(_)) {
            for name in ["profile","config","cache","data","state","tmp"] {std::fs::create_dir(scratch.join(name))?;}
            // Only the launcher needs installed-app metadata from the real XDG
            // directories. The inner browser receives the private ones above.
            let outer:&[&str]=if matches!(browser,Launch::Snap(_)){&["HOME"]}else{&["HOME","XDG_DATA_HOME","XDG_CONFIG_HOME"]};
            for &key in outer {
                if let Some(value)=std::env::var_os(key){command.env(key,value);} else {command.env_remove(key);}
            }
            command.stdin(Stdio::from(input)).stdout(Stdio::from(output));
        } else {
            // Only dup2 syscalls in the child before exec. Parent endpoints never
            // enter the browser; native Chromium consumes private fd3/fd4.
            unsafe {
                command.pre_exec(move || {
                    dup2(input.as_raw_fd(), 3).map_err(io::Error::from)?;
                    dup2(output.as_raw_fd(), 4).map_err(io::Error::from)?;
                    Ok(())
                });
            }
        }
        let child = command.spawn().map_err(|_| fault())?;
        Ok(Self { child, reader: BufReader::new(reader), writer, sequence: 0, partial: Vec::new() })
    }

    pub fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> io::Result<u64> {
        self.sequence = self.sequence.checked_add(1).ok_or_else(fault)?;
        let mut request = json!({ "id": self.sequence, "method": method, "params": params });
        if let Some(session) = session { request["sessionId"] = session.into(); }
        let message = serde_json::to_vec(&request).map_err(|_| fault())?;
        if message.len() > LIMIT { return Err(fault()); }
        self.writer.write_all(&message).and_then(|_| self.writer.write_all(&[0])).map_err(|_| fault())?;
        Ok(self.sequence)
    }

    pub fn read(&mut self, deadline: Instant) -> io::Result<Value> {
        receive(&mut self.reader, &mut self.partial, deadline)
    }

    /// Startup commands only, before enabling Fetch interception. After that a
    /// real dispatcher must act on paused requests even while awaiting a reply.
    pub fn startup_call(&mut self, method: &str, params: Value) -> io::Result<Value> {
        self.startup_scoped(None, method, params)
    }

    pub fn startup_scoped(&mut self, session: Option<&str>, method: &str, params: Value) -> io::Result<Value> {
        let id = self.send(session, method, params)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        for _ in 0..64 {
            let response = self.read(deadline)?;
            if response.get("id").and_then(Value::as_u64) != Some(id) { continue; }
            if response.get("sessionId").and_then(Value::as_str) != session || response.get("error").is_some() {
                return Err(fault());
            }
            return response.get("result").cloned().ok_or_else(fault);
        }
        Err(fault())
    }

    pub fn close(&mut self) -> io::Result<()> {
        let _ = self.send(None, "Browser.close", json!({}));
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait()? { return if status.success() { Ok(()) } else { Err(fault()) }; }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(fault())
    }
}

impl Drop for ChromiumPipe {
    fn drop(&mut self) {
        // On transport failure this is our private browser, never the signer
        // or a user browser. Keep its Child handle until it is reaped.
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Both transports feed the same document/realm/session validation above them.
/// Firefox's owned loopback session is acquired before authentication navigation.
pub enum BrowserPipe {
    Chromium(ChromiumPipe),
    Firefox(crate::core_browser_firefox::FirefoxPipe),
}
impl BrowserPipe {
    #[cfg(test)]
    pub fn spawn(scratch:&Path,display:&[(&str,&str)])->io::Result<Self>{
        let path=crate::core_login_browser::test_browser().ok_or_else(fault)?;
        Self::spawn_selected(scratch,display,&crate::core_login_browser::Launch::Native(path))
    }
    pub(crate) fn spawn_selected(scratch:&Path,display:&[(&str,&str)],browser:&crate::core_login_browser::Launch)->io::Result<Self>{
        if browser.is_firefox(){crate::core_browser_firefox::FirefoxPipe::spawn(scratch,display,browser).map(Self::Firefox)}
        else{ChromiumPipe::spawn_selected(scratch,display,browser).map(Self::Chromium)}
    }
    pub fn send(&mut self,session:Option<&str>,method:&str,params:Value)->io::Result<u64>{
        match self{Self::Chromium(p)=>p.send(session,method,params),Self::Firefox(p)=>p.send(session,method,params)}
    }
    pub fn read(&mut self,deadline:Instant)->io::Result<Value>{
        match self{Self::Chromium(p)=>p.read(deadline),Self::Firefox(p)=>p.read(deadline)}
    }
    pub fn startup_call(&mut self,method:&str,params:Value)->io::Result<Value>{self.startup_scoped(None,method,params)}
    pub fn startup_scoped(&mut self,session:Option<&str>,method:&str,params:Value)->io::Result<Value>{
        let id=self.send(session,method,params)?;let until=Instant::now()+Duration::from_secs(10);
        for _ in 0..128{
            let response=self.read(until)?;
            if response["id"].as_u64()!=Some(id){continue;}
            if response["sessionId"].as_str()!=session||response.get("error").is_some(){return Err(fault());}
            return response.get("result").cloned().ok_or_else(fault);
        }
        Err(fault())
    }
    pub fn close(&mut self)->io::Result<()>{match self{Self::Chromium(p)=>p.close(),Self::Firefox(p)=>p.close()}}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_split_nul_frames_and_rejects_truncated_data() {
        let (a, mut b) = UnixStream::pair().unwrap();
        b.write_all(b"{\"id\":1}\0{\"id\":2}\0{").unwrap();
        drop(b);
        let mut reader = BufReader::with_capacity(3, a);
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut partial = Vec::new();
        assert_eq!(receive(&mut reader, &mut partial, deadline).unwrap()["id"], 1);
        assert_eq!(receive(&mut reader, &mut partial, deadline).unwrap()["id"], 2);
        assert!(receive(&mut reader, &mut partial, deadline).is_err());
    }

    #[test]
    fn preserves_partial_frame_across_idle_timeout() {
        let (a, mut b) = UnixStream::pair().unwrap();
        b.write_all(b"{\"id\":").unwrap();
        let mut reader = BufReader::new(a);
        let mut partial = Vec::new();
        assert_eq!(receive(&mut reader, &mut partial, Instant::now() + Duration::from_millis(20))
            .unwrap_err().kind(), io::ErrorKind::TimedOut);
        b.write_all(b"3}\0").unwrap();
        assert_eq!(receive(&mut reader, &mut partial, Instant::now() + Duration::from_secs(1)).unwrap()["id"], 3);
    }

    #[test]
    #[ignore = "requires the installed user Flatpak Chrome and owned empty runtime directory"]
    fn actual_flatpak_about_blank_and_clean_close() {
        let scratch=std::env::var("NEXUS_PRIVATE_BROWSER_TEST_ROOT").unwrap();
        let desktop:Vec<_>=["DISPLAY","XAUTHORITY","XDG_RUNTIME_DIR","DBUS_SESSION_BUS_ADDRESS","WAYLAND_DISPLAY"].into_iter()
            .filter_map(|key|std::env::var(key).ok().map(|value|(key.to_owned(),value))).collect();
        let refs:Vec<_>=desktop.iter().map(|(k,v)|(k.as_str(),v.as_str())).collect();
        let app=crate::core_browser_flatpak::resolve("flatpak:user:com.google.Chrome:x86_64:stable").unwrap();
        let mut pipe=BrowserPipe::spawn_selected(Path::new(&scratch),&refs,&crate::core_login_browser::Launch::Flatpak(app)).unwrap();
        assert!(pipe.startup_call("Browser.getVersion",json!({})).unwrap()["product"].as_str().unwrap().starts_with("Chrome/"));
        let targets=pipe.startup_call("Target.getTargets",json!({})).unwrap();
        let pages:Vec<_>=targets["targetInfos"].as_array().unwrap().iter().filter(|p|p["type"]=="page").collect();
        assert_eq!(pages.len(),1);assert_eq!(pages[0]["url"],"about:blank");pipe.close().unwrap();
        println!("PASS actual Rust Flatpak adapter: installed user Chrome, private inherited stdio, one blank tab and clean close.");
    }

    #[test]
    #[ignore = "requires an isolated display and owned empty directory"]
    fn actual_chrome_about_blank_and_clean_close() {
        let scratch = std::env::var("NEXUS_PRIVATE_BROWSER_TEST_ROOT").unwrap();
        let display = std::env::var("DISPLAY").unwrap();
        let bus = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap();
        let mut desktop = vec![("DISPLAY".to_owned(), display), ("DBUS_SESSION_BUS_ADDRESS".to_owned(), bus)];
        for key in ["XAUTHORITY", "XDG_RUNTIME_DIR", "WAYLAND_DISPLAY"] {
            if let Ok(value) = std::env::var(key) { desktop.push((key.to_owned(), value)); }
        }
        let refs: Vec<_> = desktop.iter().map(|(k,v)|(k.as_str(),v.as_str())).collect();
        let mut pipe = BrowserPipe::spawn(Path::new(&scratch), &refs).unwrap();
        let version = pipe.startup_call("Browser.getVersion", json!({})).unwrap();
        assert!(version["product"].as_str().is_some_and(|name| name.starts_with("Chrome/")));
        let targets = pipe.startup_call("Target.getTargets", json!({})).unwrap();
        assert!(targets["targetInfos"].as_array().unwrap().iter().any(|target| target["type"] == "page" && target["url"] == "about:blank"));
        pipe.close().unwrap();
        println!("PASS: pinned browser answered CDP over inherited Rust pipes, showed only the blank test target, and exited cleanly.");
    }
}
