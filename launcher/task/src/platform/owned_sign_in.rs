//! A Nexus-owned, out-of-process Chromium window. This is a browser surface,
//! not a Store account provider. Window exit is never proof of authorization.
#![allow(dead_code)]
use std::{
    env, fs, io,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};
use tempfile::TempDir;
use url::Url;

fn unavailable() -> io::Error {
    io::Error::other("Bundled sign-in window unavailable")
}

pub(crate) struct Window {
    child: Child,
    _scratch: TempDir,
}

impl Window {
    /// A provider must already own an authorization-code return or pollable grant.
    /// In particular the private hosted v1 signer URL is not such a grant.
    pub(crate) fn open(authorization: &str) -> io::Result<Self> {
        let url =
            super::sign_in_browser::microsoft_authorization_url(authorization).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Expected a browser authorization request",
                )
            })?;
        Self::spawn(&url)
    }

    fn spawn(url: &Url) -> io::Result<Self> {
        let bundle = env::current_exe()?
            .parent()
            .ok_or_else(unavailable)?
            .join("libexec/nexus-chromium");
        let executable = bundle.join("chromium");
        if fs::canonicalize(&executable)? != executable || !executable.is_file() {
            return Err(unavailable());
        }
        let run = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or_else(unavailable)?);
        let meta = fs::metadata(&run)?;
        if !meta.is_dir()
            || run.canonicalize()? != run
            || meta.uid() != fs::metadata("/proc/self")?.uid()
            || meta.permissions().mode() & 0o077 != 0
        {
            return Err(unavailable());
        }
        let scratch = tempfile::Builder::new()
            .prefix("nexus-signin-")
            .tempdir_in(run)?;
        let home = scratch.path();
        let profile = home.join("profile");
        fs::create_dir(&profile)?;
        fs::write(profile.join("First Run"), [])?;
        // Only a private local file URL goes in argv. Its static link is HTML
        // attribute escaped; neither this document nor Nexus runs a page script.
        let start = home.join("start.html");
        let escaped = url
            .as_str()
            .replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        fs::write(&start, format!("<!doctype html><meta name=referrer content=no-referrer><meta http-equiv=refresh content=\"0;url={escaped}\"><title>Nexus sign-in</title>"))?;
        let path_arg = |prefix: &str, path: &Path| {
            let mut a = std::ffi::OsString::from(prefix);
            a.push(path);
            a
        };
        let mut cmd = Command::new(executable);
        cmd.env_clear()
            .env("HOME", home)
            .env("PATH", "/usr/bin:/bin")
            .env("TMPDIR", home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_CACHE_HOME", home.join("cache"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("LD_LIBRARY_PATH", &bundle)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--incognito",
                "--disable-sync",
                "--disable-extensions",
                "--disable-background-networking",
                "--disable-background-mode",
                "--password-store=basic",
            ])
            .arg(path_arg("--user-data-dir=", &profile))
            .arg(format!(
                "--app={}",
                Url::from_file_path(start).map_err(|_| unavailable())?
            ));
        for key in [
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "XDG_SESSION_TYPE",
            "XDG_RUNTIME_DIR",
            "XAUTHORITY",
            "LANG",
            "LC_MESSAGES",
            "DBUS_SESSION_BUS_ADDRESS",
        ] {
            if let Some(value) = env::var_os(key) {
                cmd.env(key, value);
            }
        }
        Ok(Self {
            child: cmd.spawn().map_err(|_| unavailable())?,
            _scratch: scratch,
        })
    }

    pub(crate) fn closed(&mut self) -> io::Result<bool> {
        Ok(self.child.try_wait()?.is_some())
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hosted_signer_request_is_not_a_browser_grant() {
        assert!(
            matches!(Window::open("https://login.live.com/ppsecure/InlineLogin.srf"), Err(e) if e.kind() == io::ErrorKind::InvalidInput)
        );
    }

    #[test]
    #[ignore = "isolated packaged Chromium, private display, loopback-only namespace"]
    fn bundled_window_navigates_and_closes() {
        use std::{
            io::{BufRead, Write},
            net::TcpListener,
            thread,
            time::{Duration, Instant},
        };
        assert_eq!(env::var("DISPLAY").as_deref(), Ok(":88"));
        let net = fs::read_to_string("/proc/self/net/dev").unwrap();
        assert_eq!(
            net.lines()
                .filter_map(|l| l.split_once(':').map(|(n, _)| n.trim()))
                .collect::<Vec<_>>(),
            ["lo"]
        );
        let listen = TcpListener::bind("127.0.0.1:0").unwrap();
        listen.set_nonblocking(true).unwrap();
        let here = listen.local_addr().unwrap();
        let url = Url::parse(&format!("http://{here}/first?one=1&two=2")).unwrap();
        let mut window = Window::spawn(&url).unwrap();
        let scratch = window._scratch.path().to_owned();
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut returned = false;
        while !returned && Instant::now() < deadline {
            assert!(
                !window.closed().unwrap(),
                "browser exited before the fixture return"
            );
            let Ok((mut s, _)) = listen.accept() else {
                thread::sleep(Duration::from_millis(15));
                continue;
            };
            s.set_read_timeout(Some(Duration::from_millis(300)))
                .unwrap();
            let mut line = String::new();
            if io::BufReader::new(&s).read_line(&mut line).is_err() {
                continue;
            }
            if line.starts_with("GET /first?one=1&two=2 HTTP/") {
                write!(s,"HTTP/1.1 302 Found\r\nLocation: http://{here}/return\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").unwrap();
            } else if line.starts_with("GET /return HTTP/") {
                s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<title>Nexus offline fixture</title>").unwrap();
                returned = true;
            }
        }
        assert!(returned, "browser did not navigate back to Rust");
        // The external X11 fixture closes the actual mapped window, not the process.
        let limit = Instant::now() + Duration::from_secs(8);
        while !window.closed().unwrap() && Instant::now() < limit {
            thread::sleep(Duration::from_millis(25));
        }
        assert!(window.closed().unwrap(), "no user window close observed");
        drop(window);
        assert!(!scratch.exists());
        println!("PASS: packaged Chromium followed a synthetic redirect, returned to Rust, closed, and removed its temporary profile; no account asserted.");
    }
}
