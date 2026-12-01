//! Wayland Guide preflight and optional compositor-selected monitor hint.
//! No window titles, pixels, global input, desktop configuration, or game IPC.
use super::{
    poll, Connection, Dispatch, EventQueue, PollFd, PollFlags, Proxy, QueueHandle, Result,
};
use std::{
    collections::BTreeMap,
    io,
    os::unix::net::UnixStream,
    path::PathBuf,
    thread::JoinHandle,
    time::{Duration, Instant},
};
use wayland_client::protocol::{wl_callback, wl_output, wl_registry};

const LIMIT: Duration = Duration::from_millis(900);
const GLOBAL_LIMIT: usize = 4096;
const OUTPUT_LIMIT: usize = 64;
const SHELL: &str = "zwlr_layer_shell_v1";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Capability {
    NoWayland,
    #[default]
    Checking,
    MissingLayerShell,
    Unavailable,
    Ready,
    X11Ready,
    X11Unavailable,
}
impl Capability {
    pub(crate) fn supported(self) -> bool {
        matches!(self, Self::Ready | Self::X11Ready)
    }
}

#[derive(Default)]
pub(crate) struct Probe {
    pub(crate) status: Capability,
    done: bool,
    worker: Option<JoinHandle<Capability>>,
}
impl Probe {
    pub(crate) fn poll(&mut self) -> bool {
        let previous = self.status;
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            self.status = self
                .worker
                .take()
                .unwrap()
                .join()
                .unwrap_or(Capability::Unavailable);
            self.done = true;
        }
        if !self.done && self.worker.is_none() {
            let x11_session =
                std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v.eq_ignore_ascii_case("x11"));
            let wayland = (!x11_session).then(socket_path).flatten();
            let x11 = if wayland.is_none() {
                super::x11::display_name()
            } else {
                None
            };
            if wayland.is_some() || x11.is_some() {
                self.worker = std::thread::Builder::new()
                    .name("nexus-guide-preflight".into())
                    .spawn(move || match wayland {
                        Some(socket) => probe(socket),
                        None => {
                            if super::x11::probe(x11.as_deref().unwrap()) {
                                Capability::X11Ready
                            } else {
                                Capability::X11Unavailable
                            }
                        }
                    })
                    .ok();
                if self.worker.is_none() {
                    self.status = Capability::Unavailable;
                    self.done = true;
                }
            } else {
                self.status = Capability::NoWayland;
                self.done = true;
            }
        }
        self.status != previous
    }
}

fn socket_path() -> Option<PathBuf> {
    // A second client must not consume a one-shot inherited WAYLAND_SOCKET
    // intended for the main GUI, nor change the environment of other threads.
    let name = PathBuf::from(std::env::var_os("WAYLAND_DISPLAY")?);
    if name.as_os_str().is_empty() {
        return None;
    }
    if name.is_absolute() {
        return Some(name);
    }
    if name.components().count() != 1 || name.file_name() != Some(name.as_os_str()) {
        return None;
    }
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    runtime.is_absolute().then(|| runtime.join(name))
}
fn probe(socket: PathBuf) -> Capability {
    Registry::open(socket)
        .map(|registry| registry.status())
        .unwrap_or(Capability::Unavailable)
}

#[derive(Default)]
struct Globals {
    entries: BTreeMap<u32, (String, u32)>,
    output_names: BTreeMap<u32, String>,
    output_sizes: BTreeMap<u32, OutputSize>,
    synced: bool,
    invalid: bool,
}
#[derive(Default)]
struct OutputSize {
    pixels: Option<(u32, u32)>,
    rotated: bool,
    scale: u32,
}
impl OutputSize {
    fn logical(&self) -> Option<(u32, u32)> {
        let (w, h) = self.pixels?;
        let scale = self.scale.max(1);
        let size = if self.rotated {
            (h / scale, w / scale)
        } else {
            (w / scale, h / scale)
        };
        (size.0 > 0 && size.1 > 0).then_some(size)
    }
}
impl Dispatch<wl_registry::WlRegistry, ()> for Globals {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                if state.entries.len() >= GLOBAL_LIMIT
                    || interface.len() > 128
                    || version == 0
                    || state.entries.insert(name, (interface, version)).is_some()
                {
                    state.invalid = true;
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.entries.remove(&name);
                state.output_names.remove(&name);
                state.output_sizes.remove(&name);
            }
            _ => (),
        }
    }
}
impl Dispatch<wl_callback::WlCallback, ()> for Globals {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.synced = true;
    }
}
impl Dispatch<wl_output::WlOutput, u32> for Globals {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wayland_client::WEnum::Value;
        if !state.entries.contains_key(id) {
            return;
        }
        let size = state.output_sizes.entry(*id).or_default();
        match event {
            wl_output::Event::Name { name } if valid_name(&name) => {
                state.output_names.insert(*id, name);
            }
            wl_output::Event::Mode {
                flags: Value(flags),
                width,
                height,
                ..
            } if flags.contains(wl_output::Mode::Current)
                && (1..=32768).contains(&width)
                && (1..=32768).contains(&height) =>
            {
                size.pixels = Some((width as u32, height as u32));
            }
            wl_output::Event::Scale { factor } if (1..=16).contains(&factor) => {
                size.scale = factor as u32
            }
            wl_output::Event::Geometry {
                transform: Value(transform),
                ..
            } => {
                size.rotated = matches!(
                    transform,
                    wl_output::Transform::_90
                        | wl_output::Transform::_270
                        | wl_output::Transform::Flipped90
                        | wl_output::Transform::Flipped270
                )
            }
            _ => (),
        }
    }
}
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
fn choose_output(
    outputs: &[u32],
    names: &BTreeMap<u32, String>,
    preferred: Option<&str>,
) -> Option<u32> {
    if outputs.len() == 1 {
        return Some(outputs[0]);
    }
    let preferred = preferred.filter(|name| valid_name(name))?;
    let mut matching = outputs
        .iter()
        .filter(|id| names.get(id).is_some_and(|name| name == preferred));
    let unique = matching.next().copied()?;
    matching.next().is_none().then_some(unique)
}

pub(super) struct Registry {
    connection: Connection,
    proxy: wl_registry::WlRegistry,
    queue: EventQueue<Globals>,
    state: Globals,
}
impl Registry {
    fn open(socket: PathBuf) -> Result<Self> {
        let connection = Connection::from_socket(UnixStream::connect(socket)?)?;
        let queue = connection.new_event_queue();
        let proxy = connection.display().get_registry(&queue.handle(), ());
        let mut this = Self {
            connection,
            proxy,
            queue,
            state: Globals::default(),
        };
        this.sync()?;
        Ok(this)
    }
    pub(super) fn current() -> Result<Self> {
        Self::open(socket_path().ok_or("No named Wayland display is available for the Guide")?)
    }
    pub(super) fn queue<State>(&self) -> EventQueue<State> {
        self.connection.new_event_queue()
    }
    fn sync(&mut self) -> Result<()> {
        self.state.synced = false;
        let _callback = self.connection.display().sync(&self.queue.handle(), ());
        self.queue.flush()?;
        let deadline = Instant::now() + LIMIT;
        loop {
            self.dispatch_pending()?;
            if self.state.synced {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Wayland did not answer the Guide display probe",
                )
                .into());
            }
            if let Some(guard) = self.queue.prepare_read() {
                let mut fds = [PollFd::new(guard.connection_fd(), PollFlags::POLLIN)];
                match poll(&mut fds, remaining.as_millis().clamp(1, 900) as u16) {
                    Ok(0) | Err(nix::errno::Errno::EINTR) => (),
                    Ok(_) => {
                        guard.read()?;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }
    pub(super) fn dispatch_pending(&mut self) -> Result<()> {
        self.queue.dispatch_pending(&mut self.state)?;
        if self.state.invalid {
            return Err("Invalid Wayland display registry".into());
        }
        Ok(())
    }
    fn global(&self, interface: &str) -> Option<(u32, u32)> {
        self.state
            .entries
            .iter()
            .find_map(|(id, (name, version))| (name == interface).then_some((*id, *version)))
    }
    fn status(&self) -> Capability {
        if self.global(SHELL).is_none() {
            Capability::MissingLayerShell
        } else if self.global("wl_compositor").is_none() || self.global("wl_shm").is_none() {
            Capability::Unavailable
        } else {
            Capability::Ready
        }
    }
    pub(super) fn bind<P, State>(&self, qh: &QueueHandle<State>, max: u32) -> Result<P>
    where
        P: Proxy + 'static,
        State: Dispatch<P, ()> + 'static,
    {
        let (id, version) = self
            .global(P::interface().name)
            .ok_or("The Wayland display lacks a required Guide interface")?;
        Ok(self.proxy.bind(id, version.min(max), qh, ()))
    }
    pub(super) fn output(
        &mut self,
        preferred: Option<&str>,
    ) -> Result<Option<(u32, wl_output::WlOutput)>> {
        let advertised: Vec<_> = self
            .state
            .entries
            .iter()
            .filter_map(|(id, (name, version))| (name == "wl_output").then_some((*id, *version)))
            .take(OUTPUT_LIMIT + 1)
            .collect();
        if advertised.len() > OUTPUT_LIMIT {
            return Ok(None);
        }
        let ids: Vec<_> = advertised.iter().map(|(id, _)| *id).collect();
        let outputs: BTreeMap<u32, wl_output::WlOutput> = advertised
            .into_iter()
            .map(|(id, version)| {
                (
                    id,
                    self.proxy
                        .bind(id, version.min(4), &self.queue.handle(), id),
                )
            })
            .collect();
        self.sync()?;
        let selected = choose_output(&ids, &self.state.output_names, preferred)
            .filter(|id| self.has_output(*id));
        for (id, output) in &outputs {
            if Some(*id) != selected && output.version() >= 3 {
                output.release();
            }
        }
        Ok(selected.and_then(|id| outputs.get(&id).cloned().map(|output| (id, output))))
    }
    pub(super) fn bounds(&self, preferred: Option<u32>) -> Option<(u32, u32)> {
        if let Some(id) = preferred {
            return self.state.output_sizes.get(&id)?.logical();
        }
        // If the compositor chooses the display, use the smallest safe bounds.
        let mut bounds: Option<(u32, u32)> = None;
        for (id, (name, _)) in &self.state.entries {
            if name != "wl_output" {
                continue;
            }
            let next = self.state.output_sizes.get(id)?.logical()?;
            bounds = Some(bounds.map_or(next, |(w, h)| (w.min(next.0), h.min(next.1))));
        }
        bounds
    }
    pub(super) fn multiple_outputs(&self) -> bool {
        self.state
            .entries
            .values()
            .filter(|(name, _)| name == "wl_output")
            .nth(1)
            .is_some()
    }
    pub(super) fn has_output(&self, id: u32) -> bool {
        self.state
            .entries
            .get(&id)
            .is_some_and(|(name, _)| name == "wl_output")
    }
}

pub(super) fn active_output_hint() -> Option<String> {
    if !std::env::var("XDG_CURRENT_DESKTOP")
        .ok()?
        .split(':')
        .any(|part| part.eq_ignore_ascii_case("KDE"))
    {
        return None;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?
        .block_on(async {
            tokio::time::timeout(Duration::from_millis(300), async {
                let bus = zbus::Connection::session().await.ok()?;
                let proxy = zbus::Proxy::new(&bus, "org.kde.KWin", "/KWin", "org.kde.KWin")
                    .await
                    .ok()?;
                let name: String = proxy
                    .call_with_flags(
                        "activeOutputName",
                        zbus::proxy::MethodFlags::NoAutoStart.into(),
                        &(),
                    )
                    .await
                    .ok()
                    .flatten()?;
                valid_name(&name).then_some(name)
            })
            .await
            .ok()
            .flatten()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guide_display_selection_only_pins_a_unique_named_or_single_output() {
        let mut names = BTreeMap::from([(1, "DP-1".into()), (2, "HDMI-A-1".into())]);
        assert_eq!(choose_output(&[1, 2], &names, Some("HDMI-A-1")), Some(2));
        assert_eq!(choose_output(&[1, 2], &names, None), None);
        assert_eq!(choose_output(&[1, 2], &names, Some("unknown")), None);
        names.insert(1, "HDMI-A-1".into());
        assert_eq!(choose_output(&[1, 2], &names, Some("HDMI-A-1")), None);
        assert_eq!(choose_output(&[5], &BTreeMap::new(), None), Some(5));
        assert!(!valid_name("name\nforged"));
    }
    #[test]
    #[ignore = "requires an isolated virtual Wayland compositor, no game or account"]
    fn guide_display_real_wayland_pins_active_output_and_renders_a_frame() {
        let mut registry = Registry::current().unwrap();
        assert_eq!(registry.status(), Capability::Ready);
        let advertised = registry
            .state
            .entries
            .values()
            .filter(|(name, _)| name == "wl_output")
            .count();
        assert!(advertised >= 2, "Use a private compositor with two outputs");
        let preferred =
            active_output_hint().expect("KWin should provide a bounded active output hint");
        let (id, _) = registry
            .output(Some(&preferred))
            .unwrap()
            .expect("The hint must be a unique Wayland output");
        assert_eq!(registry.state.output_names.get(&id), Some(&preferred));
        let worker =
            super::super::Worker::start(super::super::Panel::default(), super::super::Side::Left)
                .unwrap();
        super::super::wait_frame(&worker, 1).unwrap();
        worker.stop();
        worker.reap().unwrap();
        eprintln!("[guide-display-fixture] two Wayland outputs, compositor active name matched, rendered and closed one real layer surface");
    }
    #[test]
    fn guide_display_registry_probe_is_bounded_without_a_compositor_reply() {
        use std::os::unix::net::UnixListener;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("wayland-inert");
        let _server = UnixListener::bind(&path).unwrap();
        let before = Instant::now();
        assert_eq!(probe(path), Capability::Unavailable);
        assert!(before.elapsed() < Duration::from_secs(2));
    }
}
