//! Owner of one explicit text-entry request. The helper's successful exit
//! cannot confirm that Steam made its keyboard visible.
use crate::input::Rect;
use std::{
    io,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const COOLDOWN: Duration = Duration::from_millis(500);
const PROBE_TTL: Duration = Duration::from_millis(300);

#[derive(Clone, Copy)]
pub(crate) struct Gesture {
    pub id: Option<i32>, // Pad activation must focus exactly this control.
    pub x: f32,
    pub y: f32,
}
#[derive(Clone, Copy)]
pub(crate) struct Field {
    pub id: i32,
    pub rect: Rect,
    pub mode: i32,
}
impl Field {
    fn url(self) -> Option<String> {
        let rect = self.rect;
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        let x = rect.left.max(0.);
        let y = rect.top.max(0.);
        if self.id <= 0
            || !(0..=3).contains(&self.mode)
            || w <= 0.
            || h <= 0.
            || ![rect.left, rect.top, rect.right, rect.bottom]
                .iter()
                .all(|v| v.is_finite())
            || ![x, y, w, h]
                .iter()
                .all(|value| (0. ..=100_000.).contains(value))
        {
            return None;
        }
        Some(format!(
            "steam://open/keyboard?XPosition={}&YPosition={}&Width={}&Height={}&Mode={}",
            x.round() as u32,
            y.round() as u32,
            w.round().max(1.) as u32,
            h.round().max(1.) as u32,
            self.mode
        ))
    }
    fn accepts(self, gesture: Gesture) -> bool {
        gesture.id.is_none_or(|id| id == self.id)
            && gesture.x >= self.rect.left
            && gesture.x < self.rect.right
            && gesture.y >= self.rect.top
            && gesture.y < self.rect.bottom
    }
}

#[derive(Default)]
pub(crate) struct Owner {
    serial: i32,
    probe: Option<(Gesture, Instant)>,
    active: Option<(i32, i32)>, // Request and exact field.
    worker: Option<(i32, JoinHandle<io::Result<()>>)>,
    last: Option<Instant>,
}
impl Owner {
    pub(crate) fn begin(&mut self, gesture: Gesture, now: Instant) -> Option<i32> {
        if self.worker.is_some()
            || self
                .last
                .is_some_and(|last| now.saturating_duration_since(last) < COOLDOWN)
        {
            return None;
        }
        self.serial = self.serial % 1_000_000_000 + 1;
        self.probe = Some((gesture, now));
        Some(self.serial)
    }
    pub(crate) fn take_offer(&mut self, token: i32, field: Field, now: Instant) -> Option<String> {
        let (gesture, at) = self.probe?;
        if self.serial != token
            || now.saturating_duration_since(at) > PROBE_TTL
            || !field.accepts(gesture)
        {
            return None;
        }
        let url = field.url()?;
        self.probe.take();
        Some(url)
    }
    pub(crate) fn offer(&mut self, token: i32, field: Field, now: Instant) -> bool {
        self.offer_with(token, field, now, request)
    }
    fn offer_with(
        &mut self,
        token: i32,
        field: Field,
        now: Instant,
        send: impl FnOnce(String) -> io::Result<()> + Send + 'static,
    ) -> bool {
        let Some(url) = self.take_offer(token, field, now) else {
            return false;
        };
        self.last = Some(now);
        let Ok(worker) = thread::Builder::new()
            .name("steam-keyboard".into())
            .spawn(move || send(url))
        else {
            return false;
        };
        self.worker = Some((token, worker));
        self.active = Some((token, field.id));
        true
    }
    pub(crate) fn field(&self) -> Option<i32> {
        self.active.map(|(_, field)| field)
    }
    pub(crate) fn end(&mut self) -> bool {
        self.probe.take();
        self.active.take().is_some()
    }
    pub(crate) fn leave_field(&mut self, id: i32) -> bool {
        if self.active.is_some_and(|(_, field)| field == id) {
            self.end()
        } else {
            false
        }
    }
    pub(crate) fn finish(&mut self) {
        self.end();
        if let Some((_, worker)) = self.worker.take() {
            let _ = worker.join();
        }
    }
    pub(crate) fn poll(&mut self) -> bool {
        if !self
            .worker
            .as_ref()
            .is_some_and(|(_, worker)| worker.is_finished())
        {
            return false;
        }
        let (token, worker) = self.worker.take().unwrap();
        if !matches!(worker.join(), Ok(Ok(())))
            && self.active.is_some_and(|(active, _)| active == token)
        {
            return self.end();
        }
        false
    }
}

fn request(url: String) -> io::Result<()> {
    if !crate::steam_install::running()? {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "Steam is not running",
        ));
    }
    run_command(Path::new("/usr/bin/steam"), &url, Duration::from_secs(2))
}
fn run_command(executable: &Path, url: &str, timeout: Duration) -> io::Result<()> {
    let mut command = Command::new(executable);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args(["-ifrunning", url])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    crate::core_login::forward_display(&mut command);
    let mut child = command.spawn()?;
    let end = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Ok(())
                } else {
                    Err(io::Error::other("Steam declined the keyboard request"))
                }
            }
            Ok(None) if Instant::now() < end => thread::sleep(Duration::from_millis(20)),
            result => {
                // Only the owned helper group, never the existing Steam client.
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(child.id() as i32),
                    nix::sys::signal::Signal::SIGKILL,
                );
                let _ = child.wait();
                return Err(result.err().unwrap_or_else(|| {
                    io::Error::new(io::ErrorKind::TimedOut, "Steam keyboard request timed out")
                }));
            }
        }
    }
}

#[cfg(test)]
#[path = "steam_keyboard_tests.rs"]
mod tests;
