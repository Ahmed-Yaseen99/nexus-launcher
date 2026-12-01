//! Owned native account/cloud service and the runtime's existing authenticated
//! TCP-to-UDS bridge. The wire payload is opaque, not reimplemented HTTP/JSON.
use crate::{core::invalid, core_account};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileTypeExt, MetadataExt},
            net::UnixStream,
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
type Connections = Arc<Mutex<HashMap<u64, (TcpStream, Option<UnixStream>)>>>;
struct ConnectionGuard {
    id: u64,
    connections: Connections,
}
impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        if let Ok(mut connections) = self.connections.lock() {
            connections.remove(&self.id);
        }
    }
}
struct Bridge {
    port: u16,
    key: String,
    closing: Arc<AtomicBool>,
    connections: Connections,
    thread: Option<JoinHandle<io::Result<()>>>,
}
impl Bridge {
    fn start(path: PathBuf) -> io::Result<Self> {
        let mut secret = [0; 32];
        File::open("/dev/urandom")?.read_exact(&mut secret)?;
        let key: String = secret.iter().map(|b| format!("{b:02x}")).collect();
        let expected = key.as_bytes().to_vec();
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let closing = Arc::new(AtomicBool::new(false));
        let connections: Connections = Arc::new(Mutex::new(HashMap::new()));
        let stop = closing.clone();
        let live = connections.clone();
        let job = thread::spawn(move || {
            let mut jobs: Vec<JoinHandle<()>> = Vec::new();
            let mut next = 0u64;
            let result = (|| -> io::Result<()> {
                while !stop.load(Ordering::Acquire) {
                    for i in (0..jobs.len()).rev() {
                        if jobs[i].is_finished() {
                            let _ = jobs.swap_remove(i).join();
                        }
                    }
                    match listener.accept() {
                        Ok((client, _)) => {
                            if live
                                .lock()
                                .map_err(|_| invalid("Cloud bridge state unavailable"))?
                                .len()
                                >= 64
                            {
                                let _ = client.shutdown(Shutdown::Both);
                                continue;
                            }
                            next = next.wrapping_add(1);
                            let id = next;
                            live.lock()
                                .map_err(|_| invalid("Cloud bridge state unavailable"))?
                                .insert(id, (client.try_clone()?, None));
                            let connections = live.clone();
                            let target = path.clone();
                            let expected = expected.clone();
                            let stop = stop.clone();
                            jobs.push(thread::spawn(move || {
                                let _guard = ConnectionGuard {
                                    id,
                                    connections: connections.clone(),
                                };
                                let _ = relay(client, &target, &expected, &stop, &connections, id);
                            }));
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(20))
                        }
                        Err(e) => return Err(e),
                    }
                }
                Ok(())
            })();
            close_connections(&live);
            for job in jobs {
                let _ = job.join();
            }
            result
        });
        Ok(Self {
            port,
            key,
            closing,
            connections,
            thread: Some(job),
        })
    }
    fn stop(&mut self) -> io::Result<()> {
        self.closing.store(true, Ordering::Release);
        close_connections(&self.connections);
        if let Some(job) = self.thread.take() {
            job.join()
                .map_err(|_| invalid("Cloud bridge could not stop"))??;
        }
        Ok(())
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
fn close_connections(connections: &Connections) {
    if let Ok(connections) = connections.lock() {
        for (tcp, unix) in connections.values() {
            let _ = tcp.shutdown(Shutdown::Both);
            if let Some(unix) = unix {
                let _ = unix.shutdown(Shutdown::Both);
            }
        }
    }
}
fn relay(
    mut tcp: TcpStream,
    path: &Path,
    expected: &[u8],
    stop: &AtomicBool,
    connections: &Connections,
    id: u64,
) -> io::Result<()> {
    tcp.set_read_timeout(Some(Duration::from_secs(10)))?;
    tcp.set_nodelay(true)?;
    let mut supplied = [0; 64];
    tcp.read_exact(&mut supplied)?;
    let difference = supplied
        .iter()
        .zip(expected)
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    if expected.len() != 64 || difference != 0 || stop.load(Ordering::Acquire) {
        return Err(invalid("Cloud bridge authentication refused"));
    }
    tcp.set_read_timeout(None)?;
    let mut unix = UnixStream::connect(path)?;
    {
        let mut live = connections
            .lock()
            .map_err(|_| invalid("Cloud bridge state unavailable"))?;
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        let pair = live
            .get_mut(&id)
            .ok_or_else(|| invalid("Cloud bridge closed"))?;
        pair.1 = Some(unix.try_clone()?);
    }
    let mut remote = unix.try_clone()?;
    let mut local = tcp.try_clone()?;
    thread::scope(|scope| -> io::Result<()> {
        let response = scope.spawn(move || {
            let result = io::copy(&mut remote, &mut local);
            let _ = local.shutdown(Shutdown::Write);
            if result.is_err() {
                let _ = local.shutdown(Shutdown::Both);
                let _ = remote.shutdown(Shutdown::Both);
            }
            result
        });
        let request = io::copy(&mut tcp, &mut unix);
        let _ = unix.shutdown(Shutdown::Write);
        if request.is_err() {
            let _ = tcp.shutdown(Shutdown::Both);
            let _ = unix.shutdown(Shutdown::Both);
        }
        let response = response
            .join()
            .map_err(|_| invalid("Cloud bridge stream failed"))?;
        request?;
        response?;
        Ok(())
    })
}
pub(crate) struct GameService {
    child: Child,
    bridge: Option<Bridge>,
    pub socket_path: PathBuf,
    _binary: File,
    _directory: tempfile::TempDir,
    _directory_fd: File,
    stopping: Option<(Instant, bool)>,
    check_only: bool,
    finished: Option<bool>,
}
impl GameService {
    pub fn start(
        profile: &Path,
        parent: &Path,
        cancel: &AtomicBool,
        log: &File,
    ) -> io::Result<Self> {
        Self::start_mode(profile, parent, cancel, log, false)
    }
    pub(crate) fn start_update_check(
        profile: &Path,
        parent: &Path,
        cancel: &AtomicBool,
        log: &File,
    ) -> io::Result<Self> {
        Self::start_mode(profile, parent, cancel, log, true)
    }
    fn start_mode(
        profile: &Path,
        parent: &Path,
        cancel: &AtomicBool,
        log: &File,
        check_only: bool,
    ) -> io::Result<Self> {
        if cancel.load(Ordering::Acquire) {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        let owner = fs::metadata("/proc/self")?.uid();
        core_account::existing_store(profile, owner)?
            .ok_or_else(|| invalid("The stored portable account is unavailable"))?;
        let binary = core_account::game_service(owner)?;
        let directory = tempfile::Builder::new()
            .prefix("service-")
            .tempdir_in(parent)?;
        let directory_fd = File::open(directory.path())?;
        // Keep development/session files on HDD while using a short, captured
        // proc-fd alias for the 108-byte Linux Unix-domain socket address limit.
        let short = PathBuf::from(format!(
            "/proc/{}/fd/{}",
            std::process::id(),
            directory_fd.as_raw_fd()
        ));
        let socket_path = short.join("xodus.sock");
        if socket_path.as_os_str().len() >= 108 {
            return Err(invalid("The account service socket path is too long"));
        }
        let mut command = core_account::game_service_command(profile, &binary);
        command
            .env("XDG_RUNTIME_DIR", &short)
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log.try_clone()?))
            .process_group(0);
        let child = command.spawn()?;
        let mut service = Self {
            child,
            bridge: None,
            socket_path,
            _binary: binary,
            _directory: directory,
            _directory_fd: directory_fd,
            stopping: None,
            check_only,
            finished: None,
        };
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Account service preparation cancelled",
                ));
            }
            if service.child.try_wait()?.is_some() {
                return Err(invalid("The captured account service exited before it was ready. Existing credentials were not replaced."));
            }
            if let Ok(info) = fs::symlink_metadata(&service.socket_path) {
                if !info.file_type().is_socket() || info.uid() != owner || info.mode() & 0o077 != 0
                {
                    return Err(invalid("The account service endpoint is unsafe"));
                }
                if UnixStream::connect(&service.socket_path).is_ok() {
                    if !check_only {
                        service.bridge = Some(Bridge::start(service.socket_path.clone())?);
                    }
                    return Ok(service);
                }
            }
            if Instant::now() >= deadline {
                return Err(invalid("The captured account service did not become ready"));
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    pub fn environment(&self, command: &mut std::process::Command) -> io::Result<()> {
        let bridge = self
            .bridge
            .as_ref()
            .ok_or_else(|| invalid("Cloud bridge is unavailable"))?;
        command
            .env("XODUS_SOCKET", &self.socket_path)
            .env("XODUS_BRIDGE_PORT", bridge.port.to_string())
            .env("XODUS_BRIDGE_KEY", &bridge.key)
            .env("XODUS_SAVE_SYNC", "auto");
        Ok(())
    }
    pub fn begin_finish(&mut self) -> io::Result<()> {
        if self.stopping.is_some() {
            return Ok(());
        }
        if let Some(mut bridge) = self.bridge.take() {
            bridge.stop()?;
        }
        if let Some(status) = self.child.try_wait()? {
            self.finished = Some(status.success());
            return Ok(());
        }
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(self.child.id() as i32),
            nix::sys::signal::Signal::SIGINT,
        )
        .map_err(io::Error::from)?;
        self.stopping = Some((
            Instant::now()
                + if self.check_only {
                    Duration::from_millis(250)
                } else {
                    Duration::from_secs(4)
                },
            false,
        ));
        Ok(())
    }
    /// Some(true) means only graceful service cleanup, not a fabricated global
    /// cloud-save acknowledgement. Runtime/provider diagnostics remain separate.
    pub fn poll_finish(&mut self) -> io::Result<Option<bool>> {
        if let Some(result) = self.finished {
            return Ok(Some(result));
        }
        let Some((deadline, escalated)) = self.stopping else {
            return Ok(None);
        };
        if let Some(status) = self.child.try_wait()? {
            let clean = status.success() && !escalated;
            self.finished = Some(clean);
            return Ok(Some(clean));
        }
        if Instant::now() >= deadline {
            let signal = if escalated {
                nix::sys::signal::Signal::SIGKILL
            } else {
                nix::sys::signal::Signal::SIGTERM
            };
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(self.child.id() as i32),
                signal,
            );
            self.stopping = Some((
                Instant::now()
                    + if self.check_only {
                        Duration::from_millis(250)
                    } else {
                        Duration::from_secs(2)
                    },
                true,
            ));
        }
        Ok(None)
    }
}
impl Drop for GameService {
    fn drop(&mut self) {
        let _ = self.begin_finish();
        let deadline = Instant::now()
            + if self.check_only {
                Duration::from_millis(550)
            } else {
                Duration::from_secs(7)
            };
        loop {
            match self.poll_finish() {
                Ok(Some(_)) => break,
                _ if Instant::now() >= deadline => {
                    if self.child.try_wait().ok().flatten().is_none() {
                        let _ = nix::sys::signal::killpg(
                            nix::unistd::Pid::from_raw(self.child.id() as i32),
                            nix::sys::signal::Signal::SIGKILL,
                        );
                        let _ = self.child.kill();
                        let _ = self.child.wait();
                    }
                    break;
                }
                _ => thread::sleep(Duration::from_millis(20)),
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    #[test]
    fn native_bridge_authenticates_and_relays_opaque_streams_then_joins() {
        let directory = tempfile::Builder::new()
            .prefix("bridge-check-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let fd = File::open(directory.path()).unwrap();
        let path = PathBuf::from(format!(
            "/proc/{}/fd/{}/echo.sock",
            std::process::id(),
            fd.as_raw_fd()
        ));
        let server = UnixListener::bind(&path).unwrap();
        server.set_nonblocking(true).unwrap();
        let remote = thread::spawn(move || -> io::Result<()> {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut peer = loop {
                match server.accept() {
                    Ok((peer, _)) => break peer,
                    Err(e)
                        if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) => return Err(e),
                }
            };
            peer.set_read_timeout(Some(Duration::from_secs(3)))?;
            let mut bytes = [0; 6];
            peer.read_exact(&mut bytes)?;
            peer.write_all(&bytes)?;
            Ok(())
        });
        let mut bridge = Bridge::start(path).unwrap();
        let mut refused = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, bridge.port)).unwrap();
        refused
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        refused.write_all(&[b'0'; 64]).unwrap();
        assert_eq!(refused.read(&mut [0; 1]).unwrap(), 0);
        let mut client = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, bridge.port)).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        client.write_all(bridge.key.as_bytes()).unwrap();
        client.write_all(&[0, 255, 17, 0, 55, 88]).unwrap();
        let mut bytes = [0; 6];
        client.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, [0, 255, 17, 0, 55, 88]);
        client.shutdown(Shutdown::Both).unwrap();
        drop(client);
        remote.join().unwrap().unwrap();
        bridge.stop().unwrap();
        assert!(bridge.connections.lock().unwrap().is_empty());
    }
}
