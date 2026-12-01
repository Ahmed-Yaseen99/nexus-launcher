//! A short, passive layer. Unlike the Guide it never binds a seat or takes input.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) const NOTICE_HEIGHT: u32 = 100;
pub(super) const NOTICE_WIDTH: u32 = 380;
pub(super) const NOTICE_MARGIN: u32 = 8;
const LIFETIME: Duration = Duration::from_secs(5);
const MAP_LIMIT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoticeKind {
    Message,
    Invitation,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Notice {
    pub kind: NoticeKind,
    pub title: String,
    pub body: String,
    pub avatar: Option<AvatarPixels>,
}

#[derive(Default)]
pub(super) struct NoticeControl {
    stopped: AtomicBool,
    shown: AtomicBool,
}
impl NoticeControl {
    pub(super) fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }
    pub(super) fn shown(&self) {
        self.shown.store(true, Ordering::Release);
    }
}
pub(crate) struct NoticeWorker {
    control: Arc<NoticeControl>,
    task: Option<JoinHandle<std::result::Result<(), String>>>,
}
impl NoticeWorker {
    pub(crate) fn start(
        row: Notice,
        backend: DisplayCapability,
        process: Option<GuideProcess>,
    ) -> io::Result<Self> {
        let control = Arc::new(NoticeControl::default());
        let owned = control.clone();
        let task = thread::Builder::new()
            .name("nexus-game-notice".into())
            .spawn(move || {
                match backend {
                    DisplayCapability::Ready => run_wayland(&owned, &row, process),
                    DisplayCapability::X11Ready => x11::run_notice(&owned, &row, process),
                    _ => Err("No supported display for game notifications".into()),
                }
                .map_err(|error| error.to_string())
            })?;
        Ok(Self {
            control,
            task: Some(task),
        })
    }
    pub(crate) fn finished(&self) -> bool {
        self.task.as_ref().is_none_or(JoinHandle::is_finished)
    }
    pub(crate) fn presented(&self) -> bool {
        self.control.shown.load(Ordering::Acquire)
    }
    pub(crate) fn stop(&self) {
        self.control.stopped.store(true, Ordering::Release);
    }
    pub(crate) fn reap(mut self) -> std::result::Result<(), String> {
        self.task
            .take()
            .unwrap()
            .join()
            .map_err(|_| "Game notification worker stopped unexpectedly".to_owned())?
    }
}
impl Drop for NoticeWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

slint::slint! {
    export component NoticeView inherits Window {
        background: transparent;
        in property <bool> invitation;
        in property <string> notice-title;
        in property <string> body;
        in property <image> picture;
        in property <bool> picture-loaded;
        in property <string> initials;
        Rectangle {
            x: 4px; y: 4px; width: parent.width - 8px; height: parent.height - 8px;
            background: #191e1c; border-width: 1px; border-color: #657068; border-radius: 10px;
            Rectangle {
                x: 13px; y: 17px; width: 52px; height: 52px; border-radius: 26px; clip: true;
                background: root.invitation ? #28431d : #283e4a;
                if root.picture-loaded: Image { x: 0px; y: 0px; width: parent.width; height: parent.height; source: root.picture; image-fit: cover; }
                if !root.picture-loaded: Text { text: root.initials; color: #f3f7f1; font-size: 19px; font-weight: 650;
                       horizontal-alignment: center; vertical-alignment: center; }
            }
            Text { x: 78px; y: 10px; width: parent.width - 91px; height: 24px;
                   text: root.notice-title; font-size: 17px; font-weight: 700; color: #f1f5ee; overflow: elide; }
            Text { x: 78px; y: 38px; width: parent.width - 91px; height: 48px;
                   text: root.body; font-size: 15px; color: #e0e8df; wrap: word-wrap; overflow: elide; }
        }
    }
}

pub(super) fn notice_scene(row: &Notice) -> Result<(Rc<MinimalSoftwareWindow>, NoticeView)> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(SoftwarePlatform(window.clone())))?;
    let view = NoticeView::new()?;
    view.set_notice_title(row.title.as_str().into());
    view.set_body(row.body.as_str().into());
    view.set_invitation(row.kind == NoticeKind::Invitation);
    view.set_picture(row.avatar.as_ref().map(AvatarPixels::image).unwrap_or_default());
    view.set_picture_loaded(row.avatar.is_some());
    let initials = row.title.split_whitespace().filter_map(|word| word.chars().find(|c| c.is_alphanumeric()))
        .take(2).flat_map(char::to_uppercase).take(2).collect::<String>();
    view.set_initials(if initials.is_empty() { "X".into() } else { initials.into() });
    view.show()?;
    Ok((window, view))
}

pub(super) fn notice_deadline() -> Instant {
    Instant::now() + LIFETIME
}

fn run_wayland(control: &NoticeControl, row: &Notice, process: Option<GuideProcess>) -> Result<()> {
    let mut registry = display::Registry::current()?;
    let mut queue = registry.queue::<Host>();
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = registry.bind(&qh, 4)?;
    let shell: zwlr_layer_shell_v1::ZwlrLayerShellV1 = registry.bind(&qh, 4)?;
    let shm: wl_shm::WlShm = registry.bind(&qh, 1)?;
    let selected = wayland_output(&mut registry, process)?;
    if control.stopped() {
        return Ok(());
    }
    let (window, view) = notice_scene(row)?;
    let surface = compositor.create_surface(&qh, ());
    let role = shell.get_layer_surface(
        &surface,
        selected.as_ref().map(|(_, output)| output),
        zwlr_layer_shell_v1::Layer::Overlay,
        "nexus-game-notification".into(),
        &qh,
        (),
    );
    use zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity};
    role.set_size(NOTICE_WIDTH, NOTICE_HEIGHT);
    role.set_anchor(Anchor::Bottom | Anchor::Right);
    role.set_margin(0, NOTICE_MARGIN as i32, NOTICE_MARGIN as i32, 0);
    // These passive game notices belong to the physical monitor corner, not
    // to the desktop work area. They do not reserve space or capture input.
    role.set_exclusive_zone(-1);
    role.set_keyboard_interactivity(KeyboardInteractivity::None);
    // Set an empty region even for the initial commit, before we draw pixels.
    let region = compositor.create_region(&qh, ());
    surface.set_input_region(Some(&region));
    region.destroy();
    surface.commit();
    let mut host = Host {
        layer: Some(Layer {
            surface,
            role,
            size: None,
            requested_width: NOTICE_WIDTH,
            requested_height: NOTICE_HEIGHT,
            buffers: Vec::new(),
            resized: false,
            frame_pending: false,
            frames: 0,
        }),
        window,
        pointer: None,
        pointer_position: None,
        drag_anchor: None,
        drag_delta: None,
        movable: false,
        keyboard: None,
        keymap: None,
        keyboard_focused: false,
        wants_keyboard: false,
        cursor: None,
        closed: false,
        dismiss: false,
        keyboard_entered: false,
        escape_close: None,
        left_pressed: false,
    };
    let map_deadline = Instant::now() + MAP_LIMIT;
    let mut expires = None;
    while !control.stopped() && !host.closed && expires.is_none_or(|t| Instant::now() < t) {
        registry.dispatch_pending()?;
        if selected
            .as_ref()
            .is_some_and(|(id, _)| !registry.has_output(*id))
        {
            break;
        }
        if host.layer.as_ref().is_some_and(|layer| layer.frames > 0) && expires.is_none() {
            control.shown();
            expires = Some(notice_deadline());
        }
        if expires.is_none() && Instant::now() >= map_deadline {
            return Err("Notification surface was not mapped".into());
        }
        slint::platform::update_timers_and_animations();
        draw(&mut host, &shm, &compositor, &qh, Side::Right, false)?;
        dispatch(&mut queue, &mut host)?;
    }
    drop(host.layer.take());
    queue.flush()?;
    view.hide()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_notice_scene_uses_avatar_and_plain_text() {
        let pixels = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(2, 2);
        let avatar = AvatarPixels::from_image(&slint::Image::from_rgba8(pixels)).unwrap();
        let (window, view) = notice_scene(&Notice {
            kind: NoticeKind::Message, title: "Xbox Friend".into(), body: "Readable message".into(), avatar: Some(avatar),
        }).unwrap();
        window.set_size(slint::PhysicalSize::new(NOTICE_WIDTH, NOTICE_HEIGHT));
        assert!(view.get_picture_loaded());
        assert_eq!(view.get_picture().size().width, 2);
        assert_eq!(view.get_initials(), "XF");
        assert_eq!(view.get_body(), "Readable message");
        view.hide().unwrap();
    }
}
