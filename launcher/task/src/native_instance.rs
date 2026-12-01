//! Profile-bound native activation. A Steam secondary stays alive on its owned
//! connection until the primary explicitly completes the game/cloud lifetime.
use crate::{core::invalid, steam_context::Steam};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    net::Shutdown,
    os::{
        fd::AsRawFd,
        unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
const LIMIT: usize = 524288;
#[derive(Clone)]
pub(crate) struct Request {
    pub game: Option<String>,
    pub launch: bool,
    pub product: Option<String>,
    pub page: Option<String>,
    pub steam: Option<Steam>,
}
impl Request {
    fn value(&self) -> Value {
        json!({"game":self.game,"launch":self.launch,"product":self.product,"page":self.page,"steam":self.steam.as_ref().map(Steam::value)})
    }
    fn parse(value: &Value) -> io::Result<Self> {
        let object = value
            .as_object()
            .filter(|v| {
                v.len() == 5
                    && v.keys().all(|k| {
                        matches!(k.as_str(), "game" | "launch" | "product" | "page" | "steam")
                    })
            })
            .ok_or_else(|| invalid("Invalid activation request"))?;
        let _ = object;
        let optional = |name: &str| -> io::Result<Option<String>> {
            if value[name].is_null() {
                Ok(None)
            } else {
                value[name]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
                    .map(|s| Some(s.to_owned()))
                    .ok_or_else(|| invalid("Invalid activation input"))
            }
        };
        let game = optional("game")?;
        let launch = value["launch"]
            .as_bool()
            .ok_or_else(|| invalid("Invalid launch request"))?;
        let product = optional("product")?;
        let page = optional("page")?;
        if game.as_ref().is_some_and(|s| {
            s.starts_with('-')
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        }) || launch && game.is_none()
            || game.is_some() && product.is_some()
            || product
                .as_ref()
                .is_some_and(|s| !crate::core_entitlements::product_id(s))
            || page.as_ref().is_some_and(|s| {
                !matches!(
                    s.as_str(),
                    "home" | "library" | "store" | "downloads" | "queue" | "settings" | "social"
                )
            })
        {
            return Err(invalid("Invalid activation target"));
        }
        let steam = if value["steam"].is_null() {
            None
        } else {
            Some(Steam::from_value(&value["steam"])?)
        };
        Ok(Self {
            game,
            launch,
            product,
            page,
            steam,
        })
    }
}
pub(crate) struct Activation {
    pub request: Request,
    pub alive: Arc<AtomicBool>,
    completion: Option<SyncSender<bool>>,
}
impl Activation {
    pub fn complete(&mut self, success: bool) {
        if let Some(done) = self.completion.take() {
            let _ = done.try_send(success);
        }
    }
}
impl Drop for Activation {
    fn drop(&mut self) {
        self.complete(false);
    }
}
pub(crate) enum Instance {
    Primary(Arc<Primary>),
    Secondary,
}
pub(crate) struct Primary {
    events: Mutex<Receiver<Activation>>,
    closing: Arc<AtomicBool>,
    clients: Arc<Mutex<HashMap<u64, UnixStream>>>,
    job: Mutex<Option<JoinHandle<()>>>,
    directory: Mutex<Option<tempfile::TempDir>>,
    _directory_fd: File,
    _lock: File,
    info: PathBuf,
    key: String,
}
fn private_directory(path: &Path, owner: u32) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    let info = fs::symlink_metadata(path)?;
    if !info.is_dir() || info.uid() != owner || info.mode() & 0o077 != 0 {
        return Err(invalid("Unsafe native activation directory"));
    }
    Ok(())
}
fn write_frame(stream: &mut UnixStream, value: &Value) -> io::Result<()> {
    let data = serde_json::to_vec(value)?;
    if data.len() > LIMIT {
        return Err(invalid("Activation exceeds its limit"));
    }
    stream.write_all(&(data.len() as u32).to_be_bytes())?;
    stream.write_all(&data)
}
fn read_frame(stream: &mut UnixStream) -> io::Result<Value> {
    let mut header = [0; 4];
    stream.read_exact(&mut header)?;
    let n = u32::from_be_bytes(header) as usize;
    if n > LIMIT {
        return Err(invalid("Activation exceeds its limit"));
    }
    let mut data = vec![0; n];
    stream.read_exact(&mut data)?;
    serde_json::from_slice(&data).map_err(io::Error::from)
}
fn close_clients(clients: &Arc<Mutex<HashMap<u64, UnixStream>>>) {
    if let Ok(clients) = clients.lock() {
        for stream in clients.values() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}
impl Instance {
    pub fn acquire(profile: &Path, request: Request) -> io::Result<Self> {
        let owner = fs::metadata("/proc/self")?.uid();
        crate::app_paths::admit_profile(profile)?;
        crate::app_paths::prepare_instance(owner)?;
        let parent = crate::app_paths::instance_data_directory()?;
        // This is IPC data, never a new account/game profile. Do not create or
        // migrate the requested profile merely to activate a launcher window.
        let parent_info = fs::symlink_metadata(&parent)?;
        if !parent_info.is_dir() || parent_info.uid() != owner || parent_info.mode() & 0o022 != 0 {
            return Err(invalid("Unsafe native data directory"));
        }
        let base = parent.join("instances");
        private_directory(&base, owner)?;
        let identity = profile
            .canonicalize()
            .unwrap_or_else(|_| profile.to_owned());
        let hash = format!(
            "{:x}",
            Sha256::digest(identity.as_os_str().as_encoded_bytes())
        );
        let name = &hash[..32];
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(base.join(format!("{name}.lock")))?;
        let metadata = lock.metadata()?;
        if !metadata.is_file()
            || metadata.uid() != owner
            || metadata.mode() & 0o077 != 0
            || metadata.nlink() != 1
        {
            return Err(invalid("Unsafe native instance lock"));
        }
        let info = base.join(format!("{name}.json"));
        match lock.try_lock() {
            Ok(()) => (),
            Err(std::fs::TryLockError::WouldBlock) => {
                let until = Instant::now() + Duration::from_secs(3);
                loop {
                    match secondary(&info, owner, &request) {
                        Ok(()) => return Ok(Self::Secondary),
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                            ) && Instant::now() < until =>
                        {
                            thread::sleep(Duration::from_millis(20))
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
        let directory = tempfile::Builder::new()
            .prefix("session-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&base)?;
        let directory_fd = File::open(directory.path())?;
        let socket = PathBuf::from(format!(
            "/proc/{}/fd/{}/activate.sock",
            std::process::id(),
            directory_fd.as_raw_fd()
        ));
        let listener = UnixListener::bind(&socket)?;
        listener.set_nonblocking(true)?;
        let mut random = [0; 32];
        File::open("/dev/urandom")?.read_exact(&mut random)?;
        let key: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let mut published = tempfile::NamedTempFile::new_in(&base)?;
        use std::os::unix::fs::PermissionsExt;
        published
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        published.write_all(&serde_json::to_vec(
            &json!({"schema":1,"socket":socket,"key":key}),
        )?)?;
        published.as_file().sync_all()?;
        published.persist(&info).map_err(|e| e.error)?;
        let (sender, events) = mpsc::sync_channel(8);
        let closing = Arc::new(AtomicBool::new(false));
        let clients = Arc::new(Mutex::new(HashMap::new()));
        let stop = closing.clone();
        let live = clients.clone();
        let expected = key.clone();
        let job = thread::spawn(move || {
            let mut jobs: Vec<JoinHandle<()>> = Vec::new();
            let mut next = 0u64;
            while !stop.load(Ordering::Acquire) {
                for i in (0..jobs.len()).rev() {
                    if jobs[i].is_finished() {
                        let _ = jobs.swap_remove(i).join();
                    }
                }
                match listener.accept() {
                    Ok((stream, _)) => {
                        let Ok(mut connections) = live.lock() else {
                            break;
                        };
                        if connections.len() >= 8 {
                            continue;
                        }
                        let Ok(copy) = stream.try_clone() else {
                            continue;
                        };
                        next += 1;
                        let id = next;
                        connections.insert(id, copy);
                        drop(connections);
                        let live = live.clone();
                        let expected = expected.clone();
                        let stop = stop.clone();
                        let sender = sender.clone();
                        jobs.push(thread::spawn(move || {
                            let _ = peer(stream, &expected, &stop, &sender);
                            if let Ok(mut connections) = live.lock() {
                                connections.remove(&id);
                            }
                        }));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(20))
                    }
                    Err(_) => break,
                }
            }
            close_clients(&live);
            for job in jobs {
                let _ = job.join();
            }
        });
        Ok(Self::Primary(Arc::new(Primary {
            events: Mutex::new(events),
            closing,
            clients,
            job: Mutex::new(Some(job)),
            directory: Mutex::new(Some(directory)),
            _directory_fd: directory_fd,
            _lock: lock,
            info,
            key,
        })))
    }
}
fn peer(
    mut stream: UnixStream,
    key: &str,
    stop: &AtomicBool,
    sender: &SyncSender<Activation>,
) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut supplied = [0; 64];
    stream.read_exact(&mut supplied)?;
    if supplied
        .iter()
        .zip(key.bytes())
        .fold(0u8, |a, (x, y)| a | (x ^ y))
        != 0
    {
        return Err(invalid("Native activation refused"));
    }
    let request = Request::parse(&read_frame(&mut stream)?)?;
    let alive = Arc::new(AtomicBool::new(true));
    let (done, complete) = mpsc::sync_channel(1);
    sender
        .try_send(Activation {
            request,
            alive: alive.clone(),
            completion: Some(done),
        })
        .map_err(|_| invalid("The launcher activation queue is full"))?;
    stream.set_read_timeout(Some(Duration::from_millis(100)))?;
    loop {
        if stop.load(Ordering::Acquire) {
            alive.store(false, Ordering::Release);
            return Ok(());
        }
        match complete.try_recv() {
            Ok(success) => {
                write_frame(&mut stream, &json!({"ok":success}))?;
                return Ok(());
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err(invalid("Activation owner closed"))
            }
            Err(mpsc::TryRecvError::Empty) => (),
        }
        let mut byte = [0; 1];
        match stream.read(&mut byte) {
            Ok(0) => {
                alive.store(false, Ordering::Release);
                return Ok(());
            }
            Ok(_) => {
                alive.store(false, Ordering::Release);
                return Err(invalid("Unexpected activation data"));
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
                ) =>
            {
                ()
            }
            Err(e) => {
                alive.store(false, Ordering::Release);
                return Err(e);
            }
        }
        // Ordinary desktop activations are completed by the UI immediately;
        // Steam activations intentionally hold this same connection much longer.
    }
}
fn secondary(info: &Path, owner: u32, request: &Request) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let value = loop {
        match OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(info)
        {
            Ok(mut file) => {
                let metadata = file.metadata()?;
                if !metadata.is_file()
                    || metadata.uid() != owner
                    || metadata.mode() & 0o077 != 0
                    || metadata.nlink() != 1
                    || metadata.len() > 4096
                {
                    return Err(invalid("Unsafe native activation address"));
                }
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)?;
                if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                    break value;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        if Instant::now() >= deadline {
            return Err(invalid(
                "The primary launcher did not publish its activation address",
            ));
        }
        thread::sleep(Duration::from_millis(20));
    };
    if value["schema"] != 1 {
        return Err(invalid("Unsupported native activation protocol"));
    }
    let socket = value["socket"]
        .as_str()
        .filter(|s| s.len() < 108 && s.starts_with("/proc/") && s.ends_with("/activate.sock"))
        .ok_or_else(|| invalid("Invalid native activation address"))?;
    let key = value["key"]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| invalid("Invalid native activation key"))?;
    let parent = fs::metadata(Path::new(socket).parent().unwrap())?;
    if !parent.is_dir() || parent.uid() != owner || parent.mode() & 0o077 != 0 {
        return Err(invalid("Unsafe native activation endpoint"));
    }
    let mut stream = UnixStream::connect(socket)?;
    stream.write_all(key.as_bytes())?;
    write_frame(&mut stream, &request.value())?;
    stream.set_read_timeout(Some(Duration::from_millis(100)))?;
    // Read the completion frame without losing a partially received header when
    // checking Steam Stop. Timeout before any byte is an ordinary keepalive.
    let mut header = [0; 4];
    let mut received = 0;
    loop {
        if crate::process_signals::take_close_request() {
            return Ok(());
        }
        match stream.read(&mut header[received..]) {
            Ok(0) => {
                return Err(invalid(
                    "The primary launcher closed before completing activation",
                ))
            }
            Ok(n) => {
                received += n;
                if received == 4 {
                    break;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
                ) =>
            {
                ()
            }
            Err(e) => return Err(e),
        }
    }
    let n = u32::from_be_bytes(header) as usize;
    if n > 4096 {
        return Err(invalid("Invalid native activation completion"));
    }
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut data = vec![0; n];
    stream.read_exact(&mut data)?;
    let result: Value = serde_json::from_slice(&data)?;
    if result["ok"] != true {
        return Err(invalid(
            "The primary launcher could not complete the request",
        ));
    }
    Ok(())
}
impl Primary {
    pub fn next(&self) -> Option<Activation> {
        self.events.lock().ok()?.try_recv().ok()
    }
    pub fn stop(&self) {
        self.closing.store(true, Ordering::Release);
        close_clients(&self.clients);
        if let Ok(mut job) = self.job.lock() {
            if let Some(job) = job.take() {
                let _ = job.join();
            }
        }
        if let Ok(mut directory) = self.directory.lock() {
            directory.take();
        }
        // Only this locked generation can remove its published address.
        if let Ok(mut file) = File::open(&self.info) {
            let mut bytes = Vec::new();
            if file.take(4096).read_to_end(&mut bytes).is_ok() {
                if serde_json::from_slice::<Value>(&bytes).is_ok_and(|v| v["key"] == self.key) {
                    let _ = fs::remove_file(&self.info);
                }
            }
        }
    }
}
impl Drop for Primary {
    fn drop(&mut self) {
        self.stop();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn secondary_waits_for_explicit_primary_completion_without_a_new_profile() {
        let slot = tempfile::Builder::new()
            .prefix("activation-check-")
            .tempdir_in(crate::core::profiles_root())
            .unwrap();
        let profile = slot.path().join("nonexistent/service");
        let request = Request {
            game: None,
            launch: false,
            product: None,
            page: Some("library".into()),
            steam: Some(
                Steam::from_value(
                    &json!({"environment":{"SteamGameId":"456"},"overlayFiltered":false}),
                )
                .unwrap(),
            ),
        };
        let Instance::Primary(primary) = Instance::acquire(&profile, request.clone()).unwrap()
        else {
            panic!("fixture must own its primary");
        };
        assert_eq!(
            fs::metadata(primary.info.parent().unwrap()).unwrap().mode() & 0o077,
            0
        );
        assert_eq!(fs::metadata(&primary.info).unwrap().mode() & 0o077, 0);
        let secondary_profile = profile.clone();
        let secondary = thread::spawn(move || {
            Instance::acquire(&secondary_profile, request)
                .map(|result| matches!(result, Instance::Secondary))
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut event = loop {
            if let Some(event) = primary.next() {
                break event;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(event.request.page.as_deref(), Some("library"));
        assert!(event.alive.load(Ordering::Acquire));
        assert!(!secondary.is_finished());
        assert!(!profile.exists());
        event.complete(true);
        assert!(secondary.join().unwrap().unwrap());
        primary.stop();
        assert!(!profile.exists());
    }
}
