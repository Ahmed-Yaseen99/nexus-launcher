//! Native Steam shortcut preparation, explicit choice and owned async import.
//! Preparing touches only Nexus-owned launcher assets. Steam owns live writes;
//! offline edits retain the exact existing VDF and never stop a Steam process.
use crate::{
    core::invalid,
    game_shortcuts::{Launch, Shortcuts},
    steam_install::{self, Artwork, Profile},
};
use serde_json::{json, Value};
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
pub(crate) const AUTO_EVENT: &str = "auto-steam-shortcut";
pub(crate) const AUTO_REQUEST: &str = "internal-auto-steam-shortcut";
pub(crate) const METHODS: &[&str] = &[
    "prepare-steam-shortcut",
    "add-to-steam",
    "cancel-steam-shortcut",
];
#[derive(Clone, Copy)]
enum Mode {
    Offline(usize),
    Reuse(usize),
    Live,
}
struct Choice {
    key: String,
    label: String,
    mode: Mode,
}
struct Prepared {
    token: String,
    expires: Instant,
    profile: PathBuf,
    game: Option<Value>,
    profiles: Vec<Profile>,
    launch: Launch,
    desktop: PathBuf,
    art: Artwork,
    choices: Vec<Choice>,
}
fn cancelled(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(io::Error::new(io::ErrorKind::Interrupted,"Steam shortcut operation cancelled. An already sent Steam request may still finish; check Steam before retrying."))
    } else {
        Ok(())
    }
}
fn nonce() -> io::Result<String> {
    let mut b = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut b)?;
    b[6] = (b[6] & 15) | 64;
    b[8] = (b[8] & 63) | 128;
    let h = b.iter().map(|v| format!("{v:02x}")).collect::<String>();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}
fn saved_game(profile: &Path, id: Option<&str>) -> io::Result<Option<Value>> {
    let Some(id) = id else {
        return Ok(None);
    };
    let data = crate::core::snapshot(profile)?;
    let mut rows = data["games"]
        .as_array()
        .ok_or_else(|| invalid("Saved library is unavailable"))?
        .iter()
        .filter(|g| g["id"] == id);
    let game = rows
        .next()
        .ok_or_else(|| invalid("Game not found in this profile"))?;
    if rows.next().is_some() {
        return Err(invalid("The saved game identity is ambiguous"));
    }
    crate::core_play::game_path(profile, game)?;
    Ok(Some(game.clone()))
}
fn choices(profiles: &[Profile], existing: &[bool], live: bool) -> Vec<Choice> {
    let mut choices = Vec::new();
    for (index, profile) in profiles.iter().enumerate() {
        if existing[index] {
            choices.push(Choice {
                key: format!("reuse-{}", profile.key),
                label: format!("Use existing {}", profile.label),
                mode: Mode::Reuse(index),
            });
        } else if !live {
            choices.push(Choice {
                key: format!("offline-{}", profile.key),
                label: format!("Add to {}", profile.label),
                mode: Mode::Offline(index),
            });
        }
    }
    if live {
        choices.push(Choice {
            key: "live".into(),
            label: "Add for the currently signed-in Steam account".into(),
            mode: Mode::Live,
        });
    }
    choices
}
fn prepare(profile: &Path, id: Option<&str>, cancel: &AtomicBool) -> io::Result<Prepared> {
    cancelled(cancel)?;
    let game = saved_game(profile, id)?;
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| invalid("Desktop HOME is unavailable"))?;
    let profiles = steam_install::profiles(&home)?;
    let live = steam_install::running()?;
    let (launch, desktop) = Shortcuts::installed(profile)?.steam_desktop(game.as_ref(), None)?;
    let mut existing = Vec::new();
    for profile in &profiles {
        cancelled(cancel)?;
        existing.push(!steam_install::matches(profile, &launch)?.is_empty());
    }
    let choices = choices(&profiles, &existing, live);
    if choices.is_empty() {
        return Err(invalid("No Steam shortcut destination is available"));
    }
    cancelled(cancel)?;
    let fallback = steam_install::read(Path::new(&launch.icon))?.unwrap_or_default();
    let art = crate::steam_artwork::prepare(game.as_ref(), &fallback, cancel);
    cancelled(cancel)?;
    Ok(Prepared {
        token: nonce()?,
        expires: Instant::now() + Duration::from_secs(300),
        profile: profile.to_owned(),
        game,
        profiles,
        launch,
        desktop,
        art,
        choices,
    })
}
fn view(prepared: &Prepared) -> Value {
    json!({"ticket":prepared.token,"choices":prepared.choices.iter().map(|c|json!({"key":c.key,"label":c.label})).collect::<Vec<_>>()})
}
fn import(prepared: Prepared, mode: Mode, cancel: &AtomicBool) -> io::Result<String> {
    cancelled(cancel)?;
    if let Some(old) = &prepared.game {
        let fresh = saved_game(&prepared.profile, old["id"].as_str())?
            .ok_or_else(|| invalid("The selected game disappeared"))?;
        if [
            "id",
            "path",
            "origin",
            "importIdentity",
            "library",
            "installedVersion",
            "executable",
        ]
        .iter()
        .any(|k| fresh[*k] != old[*k])
        {
            return Err(invalid(
                "The selected game changed. Choose Add to Steam again.",
            ));
        }
    }
    // The offered transport is captured. Never turn an offline choice into an
    // external live Steam command merely because process state changed.
    match mode {
        Mode::Offline(index) => steam_install::offline(
            &prepared.profiles[index],
            &prepared.launch,
            &prepared.art,
            cancel,
        ),
        Mode::Reuse(index) => steam_install::reuse(
            &prepared.profiles[index],
            &prepared.launch,
            &prepared.art,
            cancel,
        ),
        Mode::Live => {
            if !steam_install::running()? {
                return Err(invalid(
                    "Steam stopped before the import. Choose Add to Steam again.",
                ));
            }
            steam_install::live(
                &prepared.profiles,
                &prepared.launch,
                &prepared.desktop,
                &prepared.art,
                cancel,
            )
        }
    }
}
enum Outcome {
    Prepared(Prepared),
    Imported(String),
}
struct Operation {
    request: String,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<io::Result<Outcome>>>,
}
impl Drop for Operation {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
#[derive(Default)]
pub(crate) struct Service {
    prepared: Option<Prepared>,
    job: Option<Operation>,
}
impl Service {
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }
    pub fn cancel_owned(&self) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Release);
        }
    }
    pub fn cancel(&self, request: &str) -> io::Result<Value> {
        let job = self
            .job
            .as_ref()
            .filter(|j| j.request == request)
            .ok_or_else(|| invalid("That Steam shortcut request is no longer running"))?;
        job.cancel.store(true, Ordering::Release);
        Ok(json!({"cancelling":true}))
    }
    fn start(
        &mut self,
        request: &str,
        run: impl FnOnce(&AtomicBool) -> io::Result<Outcome> + Send + 'static,
    ) -> io::Result<()> {
        if self.busy() {
            return Err(invalid("Finish the current Steam shortcut operation first"));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let worker = std::thread::Builder::new()
            .name("nexus-steam-shortcut".into())
            .spawn(move || run(&signal))?;
        self.job = Some(Operation {
            request: request.into(),
            cancel,
            worker: Some(worker),
        });
        Ok(())
    }
    pub(crate) fn auto_ready(&self) -> bool { !self.busy() && self.prepared.is_none() }
    pub(crate) fn automatic(&mut self, profile:&Path, game:&str) -> io::Result<()> {
        if !self.auto_ready(){return Err(invalid("Finish choosing a Steam destination first"));}
        self.add(profile,AUTO_REQUEST,&[json!(game)])
    }
    pub fn prepare(&mut self, profile: &Path, request: &str, id: Option<&str>) -> io::Result<()> {
        if self.busy() {
            return Err(invalid("Finish the current Steam shortcut operation first"));
        }
        self.prepared = None;
        let profile = profile.to_owned();
        let id = id.map(str::to_owned);
        self.start(request, move |cancel| {
            prepare(&profile, id.as_deref(), cancel).map(Outcome::Prepared)
        })
    }
    pub fn add(&mut self, profile: &Path, request: &str, args: &[Value]) -> io::Result<()> {
        if self.busy() {
            return Err(invalid("Finish the current Steam shortcut operation first"));
        }
        if args.len() == 1 && args[0].is_object() {
            let value = args[0]
                .as_object()
                .filter(|v| v.len() == 2)
                .ok_or_else(|| invalid("Invalid Steam choice"))?;
            let ticket = value
                .get("ticket")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("Choose a prepared Steam shortcut"))?;
            let choice = value
                .get("choice")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("Choose a Steam destination"))?;
            let prepared = self
                .prepared
                .as_ref()
                .filter(|p| p.token == ticket && p.expires > Instant::now() && p.profile == profile)
                .ok_or_else(|| invalid("The Steam shortcut choice expired. Prepare it again."))?;
            let mode = prepared
                .choices
                .iter()
                .find(|c| c.key == choice)
                .ok_or_else(|| invalid("Unknown Steam destination"))?
                .mode;
            let prepared = self.prepared.take().unwrap();
            self.start(request, move |cancel| {
                import(prepared, mode, cancel).map(Outcome::Imported)
            })
        } else {
            // Original optional game-id form remains accepted for an unambiguous
            // destination. The native UI prepares explicitly for profile choice.
            let id = match args {
                [] => None,
                [Value::String(id)] if crate::game_shortcuts::valid_id(id) => Some(id.clone()),
                _ => return Err(invalid("Invalid Steam shortcut arguments")),
            };
            self.prepared = None;
            let profile = profile.to_owned();
            self.start(request, move |cancel| {
                let prepared = prepare(&profile, id.as_deref(), cancel)?;
                if prepared.choices.len() != 1 {
                    return Err(invalid(
                        "Choose the Steam profile through Nexus before adding this shortcut",
                    ));
                }
                let mode = prepared.choices[0].mode;
                import(prepared, mode, cancel).map(Outcome::Imported)
            })
        }
    }
    pub fn poll(&mut self) -> Option<(String, io::Result<Value>)> {
        if self
            .prepared
            .as_ref()
            .is_some_and(|p| p.expires <= Instant::now())
        {
            self.prepared = None;
        }
        if !self
            .job
            .as_ref()
            .and_then(|j| j.worker.as_ref())
            .is_some_and(|w| w.is_finished())
        {
            return None;
        }
        let mut job = self.job.take().unwrap();
        let result = job
            .worker
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| Err(invalid("Steam shortcut worker failed")));
        let result = match result {
            Ok(Outcome::Prepared(prepared)) => {
                if job.cancel.load(Ordering::Acquire) {
                    Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "Steam shortcut preparation cancelled. No Steam import request was sent.",
                    ))
                } else {
                    let value = view(&prepared);
                    self.prepared = Some(prepared);
                    Ok(value)
                }
            }
            Ok(Outcome::Imported(uri)) => Ok(json!(uri)),
            Err(error) => Err(error),
        };
        Some((job.request.clone(), result))
    }
}
#[cfg(test)]
#[path = "core_steam_tests.rs"]
mod tests;
