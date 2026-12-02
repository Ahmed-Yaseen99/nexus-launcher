//! The same Guide view on a local X11 display. All input is selected on the
//! Guide window only; the existing desktop portal still owns global shortcuts.
use super::{
    apply_panel, drag_zone, input_rects, layout, poll, scene, GuideView, Mailbox, Panel, Placement,
    PollFd, PollFlags, Result, Scene, Side, CHAT_WIDTH, HEIGHT, WIDTH,
};
use slint::platform::software_renderer::PremultipliedRgbaColor;
use slint::{
    platform::{Key, PointerEventButton, WindowAdapter, WindowEvent},
    ComponentHandle, LogicalPosition, PhysicalSize, SharedString,
};
use std::{
    os::fd::AsFd,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    protocol::{
        randr::ConnectionExt as _,
        shape::{self, ConnectionExt as _},
        xproto::{self, ConnectionExt as _},
        Event,
    },
    rust_connection::RustConnection,
    COPY_FROM_PARENT, CURRENT_TIME,
};

use super::GuideProcess;

#[path = "native_overlay_game_output.rs"]
mod game_output;

type X = RustConnection;

#[cfg(test)]
#[path = "native_overlay_x11_tests.rs"]
mod tests;

fn local_name(name: &str) -> bool {
    let Some(display) = name
        .strip_prefix(':')
        .or_else(|| name.strip_prefix("unix:"))
    else {
        return false;
    };
    let valid = |n: &str| !n.is_empty() && n.len() < 6 && n.bytes().all(|b| b.is_ascii_digit());
    match display.split_once('.') {
        Some((n, s)) => valid(n) && valid(s),
        None => valid(display),
    }
}
pub(super) fn display_name() -> Option<String> {
    std::env::var("DISPLAY")
        .ok()
        .filter(|name| local_name(name))
}
fn screen_check(connection: &X, index: usize) -> Result<()> {
    let screen = connection
        .setup()
        .roots
        .get(index)
        .ok_or("The local X11 screen is unavailable")?;
    let visual = screen
        .allowed_depths
        .iter()
        .filter(|d| d.depth == screen.root_depth)
        .flat_map(|d| &d.visuals)
        .find(|v| v.visual_id == screen.root_visual);
    if !matches!(screen.root_depth, 24 | 32)
        || !connection
            .setup()
            .pixmap_formats
            .iter()
            .any(|f| f.depth == screen.root_depth && f.bits_per_pixel == 32 && f.scanline_pad == 32)
        || !visual.is_some_and(|v| {
            v.class == xproto::VisualClass::TRUE_COLOR
                && (v.red_mask, v.green_mask, v.blue_mask) == (0xff0000, 0xff00, 0xff)
        })
    {
        return Err("The X11 screen does not have a supported TrueColor visual".into());
    }
    let shape = connection.shape_query_version()?.reply()?;
    if (shape.major_version, shape.minor_version) < (1, 1) {
        return Err("The X11 screen lacks shaped input regions".into());
    }
    Ok(())
}
pub(super) fn probe(name: &str) -> bool {
    x11rb::connect(Some(name))
        .is_ok_and(|(connection, index)| screen_check(&connection, index).is_ok())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Monitor {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
}
impl Monitor {
    fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w as i32 && y < self.y + self.h as i32
    }
    fn box_for(self, side: Side, chat: bool) -> (i16, i16, u16, u16) {
        self.box_at(side, chat, Placement::default())
    }
    fn box_at(self, side: Side, chat: bool, desired: Placement) -> (i16, i16, u16, u16) {
        let outer_w = (self.w.saturating_sub(48)).max(1);
        let outer_h = (self.h.saturating_sub(48)).max(1);
        let w = outer_w.min(if chat { CHAT_WIDTH } else { WIDTH }) as i32;
        let h = outer_h.min(HEIGHT) as i32;
        let p = desired.clamped((self.w, self.h), (w as u32, h as u32));
        let x = if side == Side::Left {
            self.x + p.edge
        } else {
            self.x + self.w as i32 - w - p.edge
        };
        let y = self.y + p.top;
        (
            x.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
            y.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
            w as u16,
            h as u16,
        )
    }
}
struct Output {
    atom: u32,
    primary: bool,
    bounds: Monitor,
}
fn outputs(connection: &X, root: u32) -> Vec<Output> {
    let Some(reply) = connection
        .randr_get_monitors(root, true)
        .ok()
        .and_then(|r| r.reply().ok())
    else {
        return vec![];
    };
    if reply.monitors.len() > 64 {
        return vec![];
    }
    reply
        .monitors
        .into_iter()
        .filter(|m| m.width > 0 && m.height > 0)
        .map(|m| Output {
            atom: m.name,
            primary: m.primary,
            bounds: Monitor {
                x: m.x.into(),
                y: m.y.into(),
                w: m.width.into(),
                h: m.height.into(),
            },
        })
        .collect()
}
fn monitor(connection: &X, screen: &xproto::Screen, process: Option<GuideProcess>) -> Monitor {
    let fallback = Monitor {
        x: 0,
        y: 0,
        w: screen.width_in_pixels.into(),
        h: screen.height_in_pixels.into(),
    };
    let monitors = outputs(connection, screen.root);
    if let Some(output) =
        process.and_then(|p| game_output::locate(connection, screen.root, &monitors, p))
    {
        return output.bounds;
    }
    let coords = connection
        .query_pointer(screen.root)
        .ok()
        .and_then(|r| r.reply().ok())
        .filter(|r| r.same_screen)
        .map(|r| (i32::from(r.root_x), i32::from(r.root_y)));
    coords
        .and_then(|(x, y)| monitors.iter().find(|m| m.bounds.contains(x, y)))
        .or_else(|| monitors.iter().find(|m| m.primary))
        .or_else(|| monitors.first())
        .map_or(fallback, |m| m.bounds)
}
pub(super) fn game_output_name(process: GuideProcess) -> Option<String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    // Optional under Wayland: a hung local X server must not prevent mapping.
    // At most one resolver can remain behind after a timeout.
    static BUSY: AtomicBool = AtomicBool::new(false);
    let display = display_name()?;
    if BUSY.swap(true, Ordering::AcqRel) {
        return None;
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            BUSY.store(false, Ordering::Release);
        }
    }
    let guard = Guard;
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("nexus-guide-x11-output".into())
        .spawn(move || {
            let _guard = guard;
            let _ = send.send(resolve_output_name(process, &display));
        })
        .ok()?;
    receive
        .recv_timeout(Duration::from_millis(250))
        .ok()
        .flatten()
}
fn resolve_output_name(process: GuideProcess, display: &str) -> Option<String> {
    if !process.live() {
        return None;
    }
    let (connection, index) = x11rb::connect(Some(display)).ok()?;
    let root = connection.setup().roots.get(index)?.root;
    let monitors = outputs(&connection, root);
    let output = game_output::locate(&connection, root, &monitors, process)?;
    let reply = connection.get_atom_name(output.atom).ok()?.reply().ok()?;
    String::from_utf8(reply.name).ok()
}
struct Keymap {
    first: u8,
    stride: usize,
    symbols: Vec<u32>,
}
impl Keymap {
    fn load(c: &X) -> Option<Self> {
        let (first, last) = (c.setup().min_keycode, c.setup().max_keycode);
        let count = last.checked_sub(first)?.checked_add(1)?;
        let reply = c.get_keyboard_mapping(first, count).ok()?.reply().ok()?;
        let stride = usize::from(reply.keysyms_per_keycode);
        (stride > 0 && stride <= 32 && reply.keysyms.len() == usize::from(count) * stride)
            .then_some(Self {
                first,
                stride,
                symbols: reply.keysyms,
            })
    }
    fn symbol(&self, key: u8, state: xproto::KeyButMask) -> Option<u32> {
        let offset = usize::from(key.checked_sub(self.first)?) * self.stride;
        let row = self.symbols.get(offset..offset + self.stride)?;
        let shift = state.contains(xproto::KeyButMask::SHIFT);
        let group = if state.contains(xproto::KeyButMask::MOD5) && row.len() > 2 && row[2] != 0 {
            2
        } else {
            0
        };
        let mut symbol = row
            .get(group + usize::from(shift))
            .copied()
            .filter(|s| *s != 0)
            .unwrap_or(row[group]);
        if state.contains(xproto::KeyButMask::LOCK) && matches!(symbol,0x41..=0x5a|0x61..=0x7a) {
            symbol ^= 0x20;
        }
        Some(symbol)
    }
}
fn key_text(sym: u32) -> Option<SharedString> {
    use xkbcommon_dl::keysyms as x;
    let special = match sym {
        x::BackSpace => Some(Key::Backspace),
        x::Delete | x::KP_Delete => Some(Key::Delete),
        x::Return | x::KP_Enter => Some(Key::Return),
        x::Left | x::KP_Left => Some(Key::LeftArrow),
        x::Right | x::KP_Right => Some(Key::RightArrow),
        x::Home | x::KP_Home => Some(Key::Home),
        x::End | x::KP_End => Some(Key::End),
        _ => None,
    };
    if let Some(key) = special {
        return Some(key.into());
    }
    let library = xkbcommon_dl::xkbcommon_option()?;
    // The library translates a server keysym, not an event from another window.
    char::from_u32(unsafe { (library.xkb_keysym_to_utf32)(sym) })
        .filter(|c| *c != '\0' && !c.is_control())
        .map(|c| c.to_string().into())
}

struct Host<'a> {
    c: &'a X,
    id: u32,
    gc: u32,
    previous_focus: u32,
    depth: u8,
    little_endian: bool,
}
impl Host<'_> {
    fn shape(&self, w: u16, h: u16, side: Side, chat: bool) -> Result<()> {
        let rects: Vec<_> = input_rects(w.into(), h.into(), side, chat)
            .into_iter()
            .map(|(x, y, w, h)| xproto::Rectangle {
                x: x as i16,
                y: y as i16,
                width: w as u16,
                height: h as u16,
            })
            .collect();
        for kind in [shape::SK::BOUNDING, shape::SK::INPUT] {
            self.c
                .shape_rectangles(
                    shape::SO::SET,
                    kind,
                    xproto::ClipOrdering::UNSORTED,
                    self.id,
                    0,
                    0,
                    &rects,
                )?
                .check()?;
        }
        Ok(())
    }
    fn draw(&self, pixels: &[PremultipliedRgbaColor], w: u16, h: u16) -> Result<()> {
        let rows = 16usize;
        for (index, tile) in pixels.chunks(rows * w as usize).enumerate() {
            let data: Vec<_> = tile
                .iter()
                .flat_map(|pixel| {
                    let pixel =
                        u32::from_be_bytes([pixel.alpha, pixel.red, pixel.green, pixel.blue]);
                    if self.little_endian {
                        pixel.to_le_bytes()
                    } else {
                        pixel.to_be_bytes()
                    }
                })
                .collect();
            let y = index * rows;
            self.c.put_image(
                xproto::ImageFormat::Z_PIXMAP,
                self.id,
                self.gc,
                w,
                (usize::from(h) - y).min(rows) as u16,
                0,
                y as i16,
                0,
                self.depth,
                &data,
            )?;
        }
        self.c.flush()?;
        Ok(())
    }
}
impl Drop for Host<'_> {
    fn drop(&mut self) {
        // Restore the former focus only if this Guide still has it. No forced
        // activation of another window after the user has switched away.
        if self
            .c
            .get_input_focus()
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.focus == self.id)
            && self.previous_focus > 1
            && self
                .c
                .get_window_attributes(self.previous_focus)
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some_and(|r| r.map_state == xproto::MapState::VIEWABLE)
        {
            let _ = self.c.set_input_focus(
                xproto::InputFocus::PARENT,
                self.previous_focus,
                CURRENT_TIME,
            );
        }
        let _ = self.c.destroy_window(self.id);
        let _ = self.c.free_gc(self.gc);
        let _ = self.c.flush();
    }
}

pub(super) fn run_notice(
    control: &super::notice::NoticeControl,
    notice: &super::Notice,
    process: Option<GuideProcess>,
) -> Result<()> {
    let name = display_name().ok_or("No local X11 display for notifications")?;
    let (connection, index) = x11rb::connect(Some(&name))?;
    screen_check(&connection, index)?;
    let c = &connection;
    let screen = &c.setup().roots[index];
    // Same confirmed game monitor as the Guide and the Wayland notice path.
    let output = monitor(c, screen, process);
    if control.stopped() {
        return Ok(());
    }
    let (window, view, shape, background) = match notice.kind {
        super::NoticeKind::Achievement { score, czech } => {
            let (window, view) = super::notice::achievement_scene(notice, score, czech)?;
            (window, super::notice::SlideView::Pulse(view), Shape::Pulse, 0x107c10u32)
        }
        super::NoticeKind::Message | super::NoticeKind::Invitation => {
            let (window, view) = super::notice::notice_scene(notice)?;
            (window, super::notice::SlideView::Card(view), Shape::Card, 0x107c10u32)
        }
    };
    let (w, h) = match shape {
        Shape::Card => (
            super::notice::NOTICE_WIDTH.min(output.w),
            super::notice::NOTICE_HEIGHT.min(output.h),
        ),
        Shape::Pulse => (
            super::notice::PULSE_WIDTH.min(output.w),
            super::notice::PULSE_HEIGHT.min(output.h),
        ),
    };
    let (x, y) = match shape {
        // Existing Message/Invitation corner, unchanged.
        Shape::Card => {
            let margin = super::notice::NOTICE_MARGIN;
            (
                output.x + i32::try_from(output.w - w - (output.w - w).min(margin))?,
                output.y + i32::try_from(output.h - h - (output.h - h).min(margin))?,
            )
        }
        // Bottom center of the owned monitor; the gap lives inside the
        // viewport, so the window abuts the monitor edge.
        Shape::Pulse => (
            output.x + i32::try_from(output.w.saturating_sub(w) / 2)?,
            output.y + i32::try_from(output.h.saturating_sub(h))?,
        ),
    };
    let previous_focus = c.get_input_focus()?.reply()?.focus;
    let id = c.generate_id()?;
    let gc = c.generate_id()?;
    c.create_window(
        COPY_FROM_PARENT as u8,
        id,
        screen.root,
        i16::try_from(x)?,
        i16::try_from(y)?,
        w as u16,
        h as u16,
        0,
        xproto::WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &xproto::CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(background)
            .event_mask(xproto::EventMask::EXPOSURE),
    )?
    .check()?;
    let host = Host {
        c,
        id,
        gc,
        previous_focus,
        depth: screen.root_depth,
        little_endian: c.setup().image_byte_order == xproto::ImageOrder::LSB_FIRST,
    };
    c.create_gc(gc, id, &xproto::CreateGCAux::new().graphics_exposures(0))?
        .check()?;
    let (name, name_len) = match shape {
        Shape::Card => (&b"Nexus Game Notification"[..], 23),
        Shape::Pulse => (&b"Nexus Achievement Notification"[..], 30),
    };
    c.change_property(
        xproto::PropMode::REPLACE,
        id,
        xproto::AtomEnum::WM_NAME,
        xproto::AtomEnum::STRING,
        8,
        name_len,
        name,
    )?
    .check()?;
    // The Bounding shape is the visible card; Input is explicitly empty.
    c.shape_rectangles(
        shape::SO::SET,
        shape::SK::INPUT,
        xproto::ClipOrdering::UNSORTED,
        id,
        0,
        0,
        &[],
    )?
    .check()?;
    window.set_size(PhysicalSize::new(w, h));
    match shape {
        Shape::Card => {
            let pixels = render(&window, w, h)?;
            if control.stopped() {
                return Ok(());
            }
            c.map_window(id)?.check()?;
            host.draw(&pixels, w as u16, h as u16)?;
            c.get_window_attributes(id)?.reply()?;
            control.shown();
            let expiry = super::notice::notice_deadline();
            while !control.stopped() && Instant::now() < expiry {
                while let Some(event) = c.poll_for_event()? {
                    if matches!(event,Event::Expose(e) if e.window==id && e.count==0) {
                        host.draw(&pixels, w as u16, h as u16)?;
                    }
                }
                std::thread::sleep(Duration::from_millis(30));
            }
        }
        Shape::Pulse => {
            // Prepare the hidden first frame before mapping, so the compositor
            // already has the card entirely below the visible edge.
            let mut pixels = render(&window, w, h)?;
            bound_to_pulse(c, id, w as u16, h as u16, 0.)?;
            if control.stopped() {
                return Ok(());
            }
            c.map_window(id)?.check()?;
            host.draw(&pixels, w as u16, h as u16)?;
            c.get_window_attributes(id)?.reply()?;
            let start = Instant::now();
            // Kept in scope for the whole visible notice and released on an early
            // stop, so the player never outlives the card.
            let mut _audio: Option<super::achievement_audio::Playback> = None;
            let total = super::notice::notice_window(true);
            let mut next_frame = start;
            while !control.stopped() && Instant::now() < start + total {
                let now = Instant::now();
                if now >= next_frame {
                    next_frame = now + Duration::from_millis(33);
                    let lift =
                        super::notice::slide_lift(now.saturating_duration_since(start));
                    view.set_lift(lift);
                    bound_to_pulse(c, id, w as u16, h as u16, lift)?;
                    window.window().request_redraw();
                    slint::platform::update_timers_and_animations();
                    if let Some(fresh) = render_if_needed(&window, w, h)? {
                        pixels = fresh;
                        host.draw(&pixels, w as u16, h as u16)?;
                        if !control.presented() && super::notice::pulse_card_top(lift).ceil()<f64::from(h) && w>8 {
                            // The initial empty shape isn't a visible frame.
                            // Wait until the first nonempty draw is processed.
                            c.get_window_attributes(id)?.reply()?;
                            if control.stopped() {break;}
                            control.shown();
                            if control.claim_audio() {_audio=super::achievement_audio::play();}
                        }
                    }
                }
                while let Some(event) = c.poll_for_event()? {
                    if matches!(event,Event::Expose(e) if e.window==id && e.count==0) {
                        host.draw(&pixels, w as u16, h as u16)?;
                    }
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            // The handle is dropped after the loop, so it lives exactly as long
            // as the visible notice and is freed on an early stop too.
            drop(_audio);
        }
    }
    view.hide()?;
    Ok(())
}

enum Shape {
    Card,
    Pulse,
}
// The root visual is normally 24-bit XRGB, where transparent pixels are
// written as opaque black. The Bounding shape therefore clips the window to
// the card that is actually visible; INPUT stays empty (passive).
fn bound_to_pulse(c: &X, id: u32, w: u16, h: u16, lift: f32) -> Result<()> {
    // Clip exactly to the card the scene draws: x 4, width w-8, vertical
    // [card top, min(card top + 142, viewport height)]. Everything else on the
    // 24-bit root visual would otherwise be opaque black.
    let top = super::notice::pulse_card_top(lift).ceil();
    let bottom = (top + super::notice::PULSE_CARD).min(f64::from(h));
    let mut rects = Vec::new();
    if bottom > top && w > 8 {
        rects.push(xproto::Rectangle {
            x: 4,
            y: top as i16,
            width: w - 8,
            height: (bottom - top) as u16,
        });
    }
    c.shape_rectangles(
        shape::SO::SET,
        shape::SK::BOUNDING,
        xproto::ClipOrdering::UNSORTED,
        id,
        0,
        0,
        &rects,
    )?
    .check()?;
    Ok(())
}

// Renders the current Slint scene into the shared pixel buffer and uploads it.
fn render(
    window: &std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
    w: u32,
    h: u32,
) -> Result<Vec<slint::platform::software_renderer::PremultipliedRgbaColor>> {
    let mut pixels = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
    if !window.draw_if_needed(|r| {
        r.render(&mut pixels, w as usize);
    }) {
        return Err("No X11 notification pixels".into());
    }
    Ok(pixels)
}

fn render_if_needed(
    window: &std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
    w: u32,
    h: u32,
) -> Result<Option<Vec<slint::platform::software_renderer::PremultipliedRgbaColor>>> {
    let mut fresh = None;
    window.draw_if_needed(|r| {
        let mut pixels = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        r.render(&mut pixels, w as usize);
        fresh = Some(pixels);
    });
    Ok(fresh)
}

pub(super) fn run(
    mail: &Arc<Mutex<Mailbox>>,
    side: Side,
    process: Option<GuideProcess>,
) -> Result<()> {
    let name = display_name().ok_or("No local X11 display for Guide")?;
    let (connection, index) = x11rb::connect(Some(&name))?;
    screen_check(&connection, index)?;
    let c = &connection;
    let screen = &c.setup().roots[index];
    let output = monitor(c, screen, process);
    let Scene {
        window,
        view,
        close,
        compose,
    } = scene(mail, side)?;
    if mail
        .lock()
        .map_err(|_| "Overlay owner unavailable")?
        .stopped
    {
        return Ok(());
    }
    let (x, y, w, h) = output.box_for(side, false);
    let id = c.generate_id()?;
    let gc = c.generate_id()?;
    let previous_focus = c.get_input_focus()?.reply()?.focus;
    c.create_window(
        COPY_FROM_PARENT as u8,
        id,
        screen.root,
        x,
        y,
        w,
        h,
        0,
        xproto::WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &xproto::CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(0x191b19)
            .event_mask(
                xproto::EventMask::EXPOSURE
                    | xproto::EventMask::STRUCTURE_NOTIFY
                    | xproto::EventMask::FOCUS_CHANGE
                    | xproto::EventMask::POINTER_MOTION
                    | xproto::EventMask::LEAVE_WINDOW
                    | xproto::EventMask::BUTTON_PRESS
                    | xproto::EventMask::BUTTON_RELEASE
                    | xproto::EventMask::KEY_PRESS
                    | xproto::EventMask::KEY_RELEASE,
            ),
    )?
    .check()?;
    let host = Host {
        c,
        id,
        gc,
        previous_focus,
        depth: screen.root_depth,
        little_endian: c.setup().image_byte_order == xproto::ImageOrder::LSB_FIRST,
    };
    c.create_gc(gc, id, &xproto::CreateGCAux::new().graphics_exposures(0))?
        .check()?;
    c.change_property(
        xproto::PropMode::REPLACE,
        id,
        xproto::AtomEnum::WM_NAME,
        xproto::AtomEnum::STRING,
        8,
        13,
        b"Nexus Overlay",
    )?;
    host.shape(w, h, side, false)?;
    window.set_size(PhysicalSize::new(w.into(), h.into()));
    c.map_window(id)?.check()?;
    c.set_input_focus(xproto::InputFocus::PARENT, id, CURRENT_TIME)?
        .check()?;
    let mut keymap = Keymap::load(c);
    let mut mapped = false;
    let mut focused = false;
    let mut typing = false;
    let mut previous: Option<Panel> = None;
    let mut size = (w, h);
    let mut placement = Placement::default();
    let mut drag: Option<(i32, i32, Placement)> = None;
    let mut was_chat = false;
    let mut frames = 0usize;
    let mut escape = None;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let update = {
            let mut state = mail.lock().map_err(|_| "Overlay owner unavailable")?;
            if state.stopped || close.get() {
                state.stopped = true;
                state.actions.clear();
                state.update = None;
                break;
            }
            state.frames = frames;
            state.update.take()
        };
        if frames == 0 && Instant::now() >= deadline {
            return Err("No X11 Guide frame".into());
        }
        if let Some(panel) = update.filter(|panel| previous.as_ref() != Some(panel)) {
            if panel.chat.as_ref().map(|chat| chat.token)
                != previous
                    .as_ref()
                    .and_then(|p| p.chat.as_ref())
                    .map(|chat| chat.token)
                || panel.recipient.visit != previous.as_ref().map_or(0, |p| p.recipient.visit)
            {
                compose.set(false);
                typing = false;
            }
            apply_panel(&view, &panel, previous.as_ref());
            previous = Some(panel);
        }
        let chat = previous
            .as_ref()
            .is_some_and(|p| p.chat.is_some() && !p.party.open && p.profile.is_none());
        let recipient = previous.as_ref().is_some_and(|p| p.recipient.visit > 0);
        let can_compose = (chat || recipient) && focused && keymap.is_some();
        if !can_compose {
            typing = false;
            compose.set(false);
        } else if compose.replace(false) {
            typing = true;
        }
        view.set_can_compose(can_compose);
        if view.get_typing() != typing {
            view.set_typing(typing);
            if typing {
                view.invoke_focus_compose();
            }
        }
        if chat != was_chat {
            was_chat = chat;
            let (x, y, w, h) = output.box_at(side, chat, placement);
            c.configure_window(
                id,
                &xproto::ConfigureWindowAux::new()
                    .x(i32::from(x))
                    .y(i32::from(y))
                    .width(u32::from(w))
                    .height(u32::from(h)),
            )?
            .check()?;
            host.shape(w, h, side, chat)?;
            window.set_size(PhysicalSize::new(w.into(), h.into()));
            size = (w, h);
            window.window().request_redraw();
        }
        slint::platform::update_timers_and_animations();
        if mapped {
            let (len, _) = layout(size.0.into(), size.1.into())?;
            let mut data = None;
            window.draw_if_needed(|renderer| {
                let mut pixels = vec![PremultipliedRgbaColor::default(); len];
                renderer.render(&mut pixels, usize::from(size.0));
                data = Some(pixels);
            });
            if let Some(pixels) = data {
                host.draw(&pixels, size.0, size.1)?;
                frames = frames.saturating_add(1);
            }
        }
        let mut surface_removed = false;
        for _ in 0..64 {
            let Some(event) = c.poll_for_event()? else {
                break;
            };
            match event {
                Event::MapNotify(e) if e.window == id => {
                    mapped = true;
                    window.window().request_redraw();
                }
                Event::Expose(e) if e.window == id => window.window().request_redraw(),
                Event::UnmapNotify(e) if e.window == id => surface_removed = true,
                Event::DestroyNotify(e) if e.window == id => surface_removed = true,
                Event::FocusIn(e) if e.event == id => {
                    focused = true;
                    view.window()
                        .dispatch_event(WindowEvent::WindowActiveChanged(true));
                }
                Event::FocusOut(e) if e.event == id && e.mode == xproto::NotifyMode::NORMAL => {
                    if focused {
                        close.set(true);
                    }
                    focused = false;
                    typing = false;
                    escape = None;
                    view.window()
                        .dispatch_event(WindowEvent::WindowActiveChanged(false));
                }
                Event::MappingNotify(_) => keymap = Keymap::load(c),
                Event::MotionNotify(e) if e.event == id && e.response_type & 0x80 == 0 => {
                    if let Some((sx, sy, origin)) = drag {
                        let next = origin
                            .moved(side, i32::from(e.root_x) - sx, i32::from(e.root_y) - sy)
                            .clamped((output.w, output.h), (size.0.into(), size.1.into()));
                        if next != placement {
                            placement = next;
                            let (x, y, _, _) = output.box_at(side, chat, placement);
                            c.configure_window(
                                id,
                                &xproto::ConfigureWindowAux::new()
                                    .x(i32::from(x))
                                    .y(i32::from(y)),
                            )?
                            .check()?;
                        }
                    } else {
                        view.window().dispatch_event(WindowEvent::PointerMoved {
                            position: LogicalPosition::new(e.event_x as f32, e.event_y as f32),
                        });
                    }
                }
                Event::LeaveNotify(e) if e.event == id => {
                    view.window().dispatch_event(WindowEvent::PointerExited)
                }
                Event::ButtonPress(e) if e.event == id && e.response_type & 0x80 == 0 => {
                    let pos = LogicalPosition::new(e.event_x as f32, e.event_y as f32);
                    if e.detail == 1 && drag_zone(u32::from(size.0), pos) {
                        drag = Some((
                            e.root_x.into(),
                            e.root_y.into(),
                            placement.clamped((output.w, output.h), (size.0.into(), size.1.into())),
                        ));
                    } else if drag.is_none() {
                        pointer(&view, e, true);
                    }
                }
                Event::ButtonRelease(e) if e.event == id && e.response_type & 0x80 == 0 => {
                    if e.detail != 1 || drag.take().is_none() {
                        pointer(&view, e, false);
                    }
                }
                Event::KeyPress(e) if e.event == id && e.response_type & 0x80 == 0 && focused => {
                    if let Some(sym) = keymap.as_ref().and_then(|k| k.symbol(e.detail, e.state)) {
                        if sym == xkbcommon_dl::keysyms::Escape {
                            escape = Some(e.detail);
                        } else if typing
                            && !e.state.intersects(
                                xproto::KeyButMask::CONTROL
                                    | xproto::KeyButMask::MOD1
                                    | xproto::KeyButMask::MOD4,
                            )
                        {
                            if let Some(text) = key_text(sym) {
                                view.window()
                                    .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                                view.window()
                                    .dispatch_event(WindowEvent::KeyReleased { text });
                            }
                        }
                    }
                }
                Event::KeyRelease(e)
                    if e.event == id
                        && e.response_type & 0x80 == 0
                        && focused
                        && escape == Some(e.detail) =>
                {
                    close.set(true)
                }
                _ => (),
            }
        }
        if surface_removed && !close.get() {
            let mut state = mail.lock().map_err(|_| "Overlay owner unavailable")?;
            if !state.stopped {
                state.frames = frames;
                return Err("The X11 Guide window was removed".into());
            }
        }
        c.flush()?;
        let mut fds = [PollFd::new(c.stream().as_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, 25u16) {
            Ok(_) | Err(nix::errno::Errno::EINTR) => (),
            Err(e) => return Err(e.into()),
        }
    }
    view.hide()?;
    Ok(())
}

fn point(x: i16, y: i16) -> LogicalPosition {
    LogicalPosition::new(x.into(), y.into())
}
fn pointer(view: &GuideView, e: xproto::ButtonPressEvent, press: bool) {
    let position = point(e.event_x, e.event_y);
    let button = match e.detail {
        1 => PointerEventButton::Left,
        2 => PointerEventButton::Middle,
        3 => PointerEventButton::Right,
        4..=7 if press => {
            let (dx, dy) = match e.detail {
                4 => (0., 48.),
                5 => (0., -48.),
                6 => (48., 0.),
                _ => (-48., 0.),
            };
            view.window().dispatch_event(WindowEvent::PointerScrolled {
                position,
                delta_x: dx,
                delta_y: dy,
            });
            return;
        }
        _ => return,
    };
    view.window().dispatch_event(if press {
        WindowEvent::PointerPressed { position, button }
    } else {
        WindowEvent::PointerReleased { position, button }
    });
}
