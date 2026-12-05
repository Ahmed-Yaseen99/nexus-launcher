//! Opens one Core-validated directory through the desktop portal, not
//! through a shell or a launcher-selected MIME command.
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};

struct Request {
    folder: String,
    expected: Option<(u64, u64)>,
    reply: Sender<Result<(), String>>,
}

type Queue = tokio::sync::mpsc::Sender<Request>;
thread_local! {
    static WORKER: std::cell::RefCell<Option<Queue>> = const { std::cell::RefCell::new(None) };
}

pub fn request(folder: String, expected: Option<(u64, u64)>) -> Result<Receiver<Result<(), String>>, String> {
    if !super::chooser::valid_path(&folder) {
        return Err("The companion returned an invalid folder.".into());
    }
    let (reply, receive) = mpsc::channel();
    WORKER.with(|worker| {
        let mut worker = worker.borrow_mut();
        if worker.is_none() { *worker = Some(start_worker()?); }
        worker.as_ref().unwrap().try_send(Request { folder, expected, reply })
            .map_err(|_| "The folder opener is unavailable or busy.".to_owned())?;
        Ok(receive)
    })
}

fn start_worker() -> Result<Queue, String> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()
        .map_err(|_| "The folder opener could not start.".to_owned())?;
    let (send, mut receive) = tokio::sync::mpsc::channel::<Request>(1);
    // ashpd caches its session connection. Keep the runtime driving that
    // connection alive between operations, including while the queue is idle.
    std::thread::Builder::new().name("nexus-game-folder".into()).spawn(move || {
        runtime.block_on(async {
            while let Some(request) = receive.recv().await {
                let result = open(Path::new(&request.folder), request.expected).await;
                let _ = request.reply.send(result);
            }
        });
    }).map_err(|_| "The folder opener could not start.".to_owned())?;
    Ok(send)
}

async fn open(path: &Path, expected: Option<(u64, u64)>) -> Result<(), String> {
    // The Core resolved a saved game or receipt directory. Recheck canonical
    // spelling and its captured identity, including imported external folders.
    // Pass the opened directory itself, not a string for the portal to parse.
    if path.canonicalize().ok().as_deref() != Some(path) {
        return Err("The folder changed before it could be opened.".into());
    }
    use nix::fcntl::OFlag;
    let folder = std::fs::OpenOptions::new().read(true)
        .custom_flags((OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(path).map_err(|_| "The folder is no longer available.".to_owned())?;
    if let Some((device, inode)) = expected {
        let info = folder.metadata().map_err(|_| "The folder could not be verified.".to_owned())?;
        if (info.dev(), info.ino()) != (device, inode) {
            return Err("The folder changed before it could be opened.".into());
        }
    }
    use ashpd::desktop::open_uri::OpenDirectoryRequest;
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        OpenDirectoryRequest::default().send(&folder).await?.response()
    }).await.map_err(|_| "The desktop did not answer the folder request.".to_owned())?
        .map_err(|_| "The desktop could not open the folder.".to_owned())
}
