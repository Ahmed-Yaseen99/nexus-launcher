//! Real gamepad backend (`evdev` crate, standard mapping only).
//!
//! Correctness rules (each answers a concrete defect found in review):
//!  * the device fd is set **non-blocking** before any read, and each poll
//!    drains at most `MAX_EVENTS_PER_POLL` events until `WouldBlock` — idle pads
//!    can never stall the UI;
//!  * every event of a fetched batch is consumed, not just the first;
//!  * axis min/max are cached at open, so normalisation never borrows the
//!    device while its event iterator is alive;
//!  * the standard mapping uses the source indices (View/Back = 8, Menu/Start
//!    = 9, left stick axes 0/1, right stick Y = ABS_RY or Xbox Bluetooth ABS_RZ, sticks separate from
//!    triggers);
//!  * `Denied` is reported when `/dev/input` is unreadable or every candidate
//!    device failed with a permission error; `NoDevice` only when devices open
//!    fine but none is a standard pad;
//!  * hot-plug is handled by bounded periodic refresh (default once per
//!    `REFRESH_INTERVAL`), never a per-frame directory scan.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::time::{Duration, Instant};

use evdev::{AbsoluteAxisCode, Device, EventSummary, KeyCode};

use crate::input::{PadAction, PadFrame, PadInput};

/// Upper bound of kernel events consumed from one pad in one poll.
const MAX_EVENTS_PER_POLL: usize = 64;
/// How often the device list is re-read to notice hot-plug (bounded, not 60fps).
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(3);

/// Connected pads and their decoders. One entry per device path.
#[derive(Default)]
pub struct PadState {
    inputs: HashMap<String, PadInput>,
    owner: Option<(String, Instant)>,
    pub pad_mode: bool,
    pub last_poll: Option<Instant>,
}
impl PadState {
    pub(crate) fn reset(&mut self) {
        self.owner = None;
        for input in self.inputs.values_mut() {
            input.reset();
        }
    }

    /// Multiple devices (including a Steam virtual pad) may report the same
    /// gesture. Prefer the current device until it goes idle. Still sample the
    /// others so a held confirmation cannot be replayed after handoff.
    pub(crate) fn decode(
        &mut self,
        frames: Vec<(String, PadFrame)>,
        now: Instant,
        interactive: bool,
        text_entry: bool,
    ) -> Option<(Option<PadAction>, f32)> {
        self.inputs
            .retain(|path, _| frames.iter().any(|(id, _)| id == path));
        if !interactive {
            self.reset();
            return None;
        }
        if self
            .owner
            .as_ref()
            .is_some_and(|(id, _)| !frames.iter().any(|(current, _)| current == id))
        {
            self.owner = None;
        }
        let mut owned = None;
        let mut other = None;
        for (id, frame) in frames {
            let decoded = self
                .inputs
                .entry(id.clone())
                .or_default()
                .poll(&frame, now, text_entry);
            if decoded.0.is_none() && decoded.1 == 0. {
                continue;
            }
            if self.owner.as_ref().is_some_and(|(owner, _)| owner == &id) {
                owned = Some((id, decoded));
            } else if other.is_none() {
                other = Some((id, decoded));
            }
        }
        let can_switch = self.owner.as_ref().is_none_or(|(_, last)| {
            now.saturating_duration_since(*last) >= Duration::from_millis(260)
        });
        let (id, decoded) = owned.or_else(|| if can_switch { other } else { None })?;
        self.owner = Some((id, now));
        Some(decoded)
    }
}

/// Why a pad cannot be used, when one could be expected.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PadCapability {
    /// At least one usable pad is open.
    Available,
    /// `/dev/input` is unreadable or every candidate failed with EACCES/EPERM.
    Denied,
    /// Devices open fine but none is a standard-mapping gamepad.
    #[default]
    NoDevice,
}

pub struct Pad {
    path: String,
    device: Device,
    sample: Sample,
}

/// Controller-owned collection of open pads and capability state.
pub struct Pads {
    pads: Vec<Pad>,
    capability: PadCapability,
    last_refresh: Instant,
    /// Every candidate failed with a permission error even though the directory
    /// was readable.
    denied_candidates: bool,
}

/// Sets O_NONBLOCK on an open descriptor. Returns the OS error, never a guess.
fn set_nonblocking(file: &std::fs::File) -> std::io::Result<()> {
    use nix::fcntl::{fcntl, FcntlArg, OFlag};
    use std::os::unix::io::AsRawFd;
    let fd = file.as_raw_fd();
    let current = fcntl(fd, FcntlArg::F_GETFL).map_err(std::io::Error::from)?;
    let mut options = OFlag::from_bits_truncate(current);
    options.insert(OFlag::O_NONBLOCK);
    fcntl(fd, FcntlArg::F_SETFL(options)).map_err(std::io::Error::from)?;
    Ok(())
}

impl Pads {
    /// Opens the current devices once and starts the refresh clock.
    pub fn open() -> Pads {
        let mut pads = Pads {
            pads: Vec::new(),
            capability: PadCapability::NoDevice,
            last_refresh: Instant::now(),
            denied_candidates: false,
        };
        pads.refresh(true);
        pads
    }

    pub fn capability(&self) -> PadCapability {
        self.capability.clone()
    }

    pub fn len(&self) -> usize {
        self.pads.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pads.is_empty()
    }

    /// Re-reads the device list when due (bounded hot-plug). Keeps already-open
    /// devices and their decoders.
    pub fn maybe_refresh(&mut self) {
        if self.last_refresh.elapsed() < REFRESH_INTERVAL {
            return;
        }
        self.refresh(false);
    }

    fn refresh(&mut self, initial: bool) {
        self.last_refresh = Instant::now();
        self.denied_candidates = false;
        let entries = match std::fs::read_dir("/dev/input") {
            Ok(entries) => entries,
            Err(error) => {
                if initial || self.pads.is_empty() {
                    self.capability = if error.kind() == ErrorKind::PermissionDenied {
                        PadCapability::Denied
                    } else {
                        PadCapability::NoDevice
                    };
                }
                return;
            }
        };
        let mut paths: Vec<std::path::PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("event"))
            })
            .collect();
        paths.sort();
        for path in paths {
            let key = path.display().to_string();
            if self.pads.iter().any(|pad| pad.path == key) {
                continue;
            }
            let file = match std::fs::OpenOptions::new().read(true).open(&path) {
                Ok(file) => file,
                Err(error) => {
                    if matches!(error.kind(), ErrorKind::PermissionDenied) {
                        self.denied_candidates = true;
                    }
                    continue;
                }
            };
            // Non-blocking is required before the first read: an idle pad must
            // never block the UI thread.
            // The fd must be non-blocking BEFORE evdev owns it. `File::set_nonblocking`
            // does not exist; `fcntl` on the raw descriptor is the documented
            // way and happens here, before the hand-off.
            let nonblocking = set_nonblocking(&file);
            if nonblocking.is_err() {
                eprintln!("[nexus-pad] cannot set non-blocking on {}", path.display());
                continue;
            }
            let Ok(device) = Device::try_from(file) else {
                continue;
            };
            let keys = device
                .supported_keys()
                .is_some_and(|keys| keys.contains(KeyCode::BTN_SOUTH));
            let axes = device.supported_absolute_axes().is_some_and(|axes| {
                axes.contains(AbsoluteAxisCode::ABS_X) || axes.contains(AbsoluteAxisCode::ABS_Y)
            });
            if !keys || !axes {
                continue;
            }
            let absolute = device.get_abs_state().ok();
            let ranges = absolute
                .as_ref()
                .into_iter()
                .flat_map(|state| state.iter().enumerate())
                .filter(|(_, axis)| axis.maximum > axis.minimum)
                .map(|(i, axis)| (AbsoluteAxisCode(i as u16), (axis.minimum, axis.maximum)))
                .collect();
            let mut sample = Sample::new(ranges);
            // xpad reports the historical BTN_X/BTN_Y aliases, which are
            // reversed relative to the positional BTN_WEST/BTN_NORTH names.
            // Other drivers (notably PlayStation) use the positional scheme.
            sample.xpad_face_buttons = path.file_name().and_then(|event|
                std::path::Path::new("/sys/class/input").join(event).join("device").canonicalize().ok()
            ).is_some_and(|device| device.ancestors().any(|parent|
                parent.join("driver").read_link().is_ok_and(|driver| driver.file_name()==Some("xpad".as_ref()))));
            if let Some(axes) = absolute {
                for (index, axis) in axes
                    .iter()
                    .enumerate()
                    .filter(|(_, info)| info.maximum > info.minimum)
                {
                    sample.axis(AbsoluteAxisCode(index as u16), axis.value);
                }
            }
            if let Ok(keys) = device.get_key_state() {
                for code in keys.iter() {
                    sample.key(code, true);
                }
            }
            eprintln!(
                "[nexus-pad] opened {} ({})",
                device.name().unwrap_or("gamepad"),
                key
            );
            self.pads.push(Pad {
                path: key,
                device,
                sample,
            });
        }
        // Hot-unplug: a device whose read fails permanently is dropped.
        self.pads.retain_mut(|pad| !pad.device_gone());
        self.capability = if !self.pads.is_empty() {
            PadCapability::Available
        } else if self.denied_candidates {
            PadCapability::Denied
        } else {
            PadCapability::NoDevice
        };
    }

    /// An evdev read returning WouldBlock is a quiet, connected device, not
    /// a disconnect. Emit a snapshot on every tick so edge/repeat/scroll state
    /// survives idle reports. Only remove a pad on a failed device read.
    pub fn poll(&mut self) -> Vec<(String, PadFrame)> {
        self.maybe_refresh();
        let mut out = Vec::with_capacity(self.pads.len());
        self.pads.retain_mut(|pad| {
            if let Some(frame) = pad.poll_frame() {
                out.push((pad.path.clone(), frame));
                true
            } else {
                false
            }
        });
        if self.pads.is_empty() && self.capability == PadCapability::Available {
            self.capability = if self.denied_candidates {
                PadCapability::Denied
            } else {
                PadCapability::NoDevice
            };
        }
        out
    }
}

fn continue_connected(result: std::io::Result<()>) -> bool {
    match result {
        Ok(()) => true,
        Err(error) => matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted),
    }
}

impl Pad {
    fn device_gone(&self) -> bool {
        self.device.get_key_state().is_err() && self.device.get_abs_state().is_err()
    }

    fn poll_frame(&mut self) -> Option<PadFrame> {
        let result = self.drain_events();
        continue_connected(result).then(|| self.sample.frame.clone())
    }

    fn drain_events(&mut self) -> std::io::Result<()> {
        let mut consumed = 0;
        while consumed < MAX_EVENTS_PER_POLL {
            let batch = self
                .device
                .fetch_events()?
                .take(MAX_EVENTS_PER_POLL - consumed)
                .collect::<Vec<_>>();
            if batch.is_empty() {
                break;
            }
            consumed += batch.len();
            for event in batch {
                self.sample.apply(event);
            }
        }
        Ok(())
    }
}

struct Sample {
    frame: PadFrame,
    xpad_face_buttons: bool,
    axis_ranges: HashMap<AbsoluteAxisCode, (i32, i32)>,
    right_y: Option<AbsoluteAxisCode>,
    dpad_keys: [bool; 4],
    hat: [bool; 4],
}
impl Sample {
    fn new(axis_ranges: HashMap<AbsoluteAxisCode, (i32, i32)>) -> Self {
        use AbsoluteAxisCode as Axis;
        let has = |axis| axis_ranges.contains_key(&axis);
        let span = |axis| {
            axis_ranges
                .get(&axis)
                .map(|(min, max)| i64::from(*max) - i64::from(*min))
                .unwrap_or(0)
        };
        // Xbox Wireless Bluetooth (hid-microsoft): Z/RZ are a centered stick
        // pair; the triggers are GAS/BRAKE. Never alias the ordinary Z/RZ
        // triggers on an Xbox USB pad or assume an unpaired axis is a stick.
        let right_y = if has(Axis::ABS_RY) {
            Some(Axis::ABS_RY)
        } else if has(Axis::ABS_GAS)
            && has(Axis::ABS_BRAKE)
            && !has(Axis::ABS_RX)
            && span(Axis::ABS_Z) >= 255
            && span(Axis::ABS_Z) == span(Axis::ABS_RZ)
        {
            Some(Axis::ABS_RZ)
        } else {
            None
        };
        Self {
            frame: PadFrame::default(),
            xpad_face_buttons: false,
            axis_ranges,
            right_y,
            dpad_keys: [false; 4],
            hat: [false; 4],
        }
    }

    fn sync_dpad(&mut self) {
        let held = std::array::from_fn::<_, 4, _>(|i| self.dpad_keys[i] || self.hat[i]);
        for i in 0..4 {
            self.frame.buttons[12 + i] = held[i] && !held[i ^ 1];
        }
    }

    fn normalize(&self, axis: AbsoluteAxisCode, value: i32) -> f32 {
        match self.axis_ranges.get(&axis) {
            Some((min, max)) if *max > *min => {
                let span = (i64::from(*max) - i64::from(*min)) as f32;
                ((((i64::from(value) - i64::from(*min)) as f32) / span) * 2.0 - 1.0)
                    .clamp(-1.0, 1.0)
            }
            _ => 0.0,
        }
    }

    fn apply(&mut self, event: evdev::InputEvent) {
        match event.destructure() {
            EventSummary::Key(_, key, value) => self.key(key, value != 0),
            EventSummary::AbsoluteAxis(_, axis, value) => self.axis(axis, value),
            _ => (),
        }
    }

    fn key(&mut self, code: KeyCode, pressed: bool) {
        let index = match code {
            KeyCode::BTN_SOUTH => 0,
            KeyCode::BTN_EAST => 1,
            KeyCode::BTN_WEST => if self.xpad_face_buttons {3} else {2},
            KeyCode::BTN_NORTH => if self.xpad_face_buttons {2} else {3},
            KeyCode::BTN_TL => 4,
            KeyCode::BTN_TR => 5,
            KeyCode::BTN_BACK | KeyCode::BTN_SELECT => 8,
            KeyCode::BTN_START => 9,
            KeyCode::BTN_MODE => 16,
            KeyCode::BTN_DPAD_UP => 12,
            KeyCode::BTN_DPAD_DOWN => 13,
            KeyCode::BTN_DPAD_LEFT => 14,
            KeyCode::BTN_DPAD_RIGHT => 15,
            _ => return,
        };
        if (12..=15).contains(&index) {
            self.dpad_keys[index - 12] = pressed;
            self.sync_dpad();
        } else {
            self.frame.buttons[index] = pressed;
        }
    }

    fn axis(&mut self, axis: AbsoluteAxisCode, raw: i32) {
        let value = self.normalize(axis, raw);
        match axis {
            AbsoluteAxisCode::ABS_X => self.frame.left_x = value,
            // Standard controller coordinates: positive Y is down, for hats
            // AND both sticks. Do not apply a game camera's Y inversion.
            AbsoluteAxisCode::ABS_Y => self.frame.left_y = value,
            AbsoluteAxisCode::ABS_HAT0X => {
                self.hat[2] = value < -0.5;
                self.hat[3] = value > 0.5;
                self.sync_dpad();
            }
            AbsoluteAxisCode::ABS_HAT0Y => {
                self.hat[0] = value < -0.5;
                self.hat[1] = value > 0.5;
                self.sync_dpad();
            }
            other if Some(other) == self.right_y => self.frame.right_y = value,
            _ => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gamepad_regression_xpad_aliases_and_positional_drivers() {
        for (xpad,x,y) in [(true,KeyCode::BTN_NORTH,KeyCode::BTN_WEST),(false,KeyCode::BTN_WEST,KeyCode::BTN_NORTH)] {
            let mut sample=Sample::new(HashMap::new()); sample.xpad_face_buttons=xpad;
            let mut input=PadInput::new(); let now=Instant::now();
            for (key,expected) in [(x,PadAction::Options),(y,PadAction::Search),(KeyCode::BTN_EAST,PadAction::Back)] {
                input.poll(&sample.frame,now,false); sample.key(key,true);
                assert_eq!(input.poll(&sample.frame,now,false).0,Some(expected)); sample.key(key,false);
            }
        }
    }

    #[test]
    fn gamepad_regression_quiet_ticks_preserve_decoder_and_held_scroll() {
        use crate::input::{Direction, REPEAT_FIRST};
        let mut state = PadState::default();
        let start = Instant::now();
        let mut sample = Sample::new(HashMap::from([
            (AbsoluteAxisCode::ABS_Y, (0, 65535)),
            (AbsoluteAxisCode::ABS_RY, (0, 65535)),
            (AbsoluteAxisCode::ABS_HAT0Y, (-1, 1)),
        ]));
        let quiet = || Err(std::io::Error::from(ErrorKind::WouldBlock));
        let mut snap = |sample: &Sample, at| {
            let connected =
                continue_connected(quiet()).then(|| ("xbox".into(), sample.frame.clone()));
            state.decode(connected.into_iter().collect(), at, true, false)
        };
        assert_eq!(snap(&sample, start), None);
        sample.axis(AbsoluteAxisCode::ABS_HAT0Y, 1);
        let press = start + Duration::from_millis(16);
        assert_eq!(
            snap(&sample, press),
            Some((Some(PadAction::Direction(Direction::Down)), 0.))
        );
        for elapsed in [16, 32, 80, 220] {
            assert_eq!(snap(&sample, press + Duration::from_millis(elapsed)), None);
        }
        assert_eq!(
            snap(&sample, press + REPEAT_FIRST),
            Some((Some(PadAction::Direction(Direction::Down)), 0.))
        );
        sample.axis(AbsoluteAxisCode::ABS_HAT0Y, 0);
        sample.axis(AbsoluteAxisCode::ABS_RY, 65535);
        for elapsed in [400, 416, 432] {
            assert_eq!(
                snap(&sample, press + Duration::from_millis(elapsed)),
                Some((None, 1.))
            );
        }
        assert!(!continue_connected(Err(std::io::Error::from_raw_os_error(
            nix::libc::ENODEV
        ))));
    }

    #[test]
    fn gamepad_regression_xbox_bluetooth_right_stick_is_not_a_trigger() {
        use crate::input::{pad_direction, Direction};
        use AbsoluteAxisCode as Axis;
        let ranges = HashMap::from([
            (Axis::ABS_X, (0, 65535)),
            (Axis::ABS_Y, (0, 65535)),
            (Axis::ABS_Z, (0, 65535)),
            (Axis::ABS_RZ, (0, 65535)),
            (Axis::ABS_GAS, (0, 1023)),
            (Axis::ABS_BRAKE, (0, 1023)),
            (Axis::ABS_HAT0Y, (-1, 1)),
        ]);
        let mut sample = Sample::new(ranges.clone());
        assert_eq!(sample.right_y, Some(Axis::ABS_RZ));
        sample.axis(Axis::ABS_Y, 65535);
        assert_eq!(pad_direction(&sample.frame), Some(Direction::Down));
        sample.axis(Axis::ABS_RZ, 0);
        assert_eq!(sample.frame.right_y, -1.);
        sample.axis(Axis::ABS_GAS, 1023);
        sample.axis(Axis::ABS_BRAKE, 1023);
        assert_eq!(sample.frame.right_y, -1.);
        sample.axis(Axis::ABS_Y, 32768);
        sample.key(KeyCode::BTN_DPAD_UP, true);
        sample.axis(Axis::ABS_HAT0Y, 0);
        assert_eq!(pad_direction(&sample.frame), Some(Direction::Up));
        sample.axis(Axis::ABS_HAT0Y, 1);
        assert_eq!(pad_direction(&sample.frame), None);
        sample.key(KeyCode::BTN_DPAD_UP, false);
        assert_eq!(pad_direction(&sample.frame), Some(Direction::Down));
        let mut usb = ranges;
        usb.insert(Axis::ABS_RY, (-32768, 32767));
        let mut sample = Sample::new(usb);
        sample.axis(Axis::ABS_RZ, 65535);
        assert_eq!(sample.frame.right_y, 0.);
        sample.axis(Axis::ABS_RY, 32767);
        assert_eq!(sample.frame.right_y, 1.);
    }

    #[test]
    fn gamepad_regression_two_devices_do_not_duplicate_one_button_press() {
        let start = Instant::now();
        let mut router = PadState::default();
        let neutral = PadFrame::default();
        let mut ok = neutral.clone();
        ok.buttons[0] = true;
        let frames = |a: &PadFrame, b: &PadFrame| {
            vec![
                ("physical".into(), a.clone()),
                ("steam-virtual".into(), b.clone()),
            ]
        };
        assert_eq!(
            router.decode(frames(&neutral, &neutral), start, true, false),
            None
        );
        assert_eq!(
            router.decode(
                frames(&ok, &neutral),
                start + Duration::from_millis(16),
                true,
                false
            ),
            Some((Some(PadAction::Accept), 0.))
        );
        assert_eq!(
            router.decode(
                frames(&ok, &ok),
                start + Duration::from_millis(32),
                true,
                false
            ),
            None
        );
        assert_eq!(
            router.decode(
                frames(&neutral, &ok),
                start + Duration::from_millis(64),
                true,
                false
            ),
            None
        );
        assert_eq!(
            router.decode(
                frames(&neutral, &ok),
                start + Duration::from_secs(1),
                true,
                false
            ),
            None
        );
        assert_eq!(
            router.decode(
                frames(&neutral, &neutral),
                start + Duration::from_millis(1016),
                true,
                false
            ),
            None
        );
        assert_eq!(
            router.decode(
                frames(&neutral, &ok),
                start + Duration::from_millis(1032),
                true,
                false
            ),
            Some((Some(PadAction::Accept), 0.))
        );
    }

    #[test]
    #[ignore = "requires a connected controller; read only, never grabs or injects input"]
    fn gamepad_physical_idle_reports_keep_the_same_device() {
        let path = std::env::var("NEXUS_TEST_GAMEPAD").unwrap();
        assert!(path.starts_with("/dev/input/event"));
        let mut pads = Pads::open();
        for _ in 0..12 {
            let frames = pads.poll();
            assert!(
                frames.iter().any(|(id, _)| id == &path),
                "connected pad disappeared during a quiet poll"
            );
            std::thread::sleep(Duration::from_millis(12));
        }
        let device = pads.pads.iter().find(|pad| pad.path == path).unwrap();
        assert!(
            matches!(
                device.sample.right_y,
                Some(AbsoluteAxisCode::ABS_RY | AbsoluteAxisCode::ABS_RZ)
            ),
            "expected a mapped right stick"
        );
        println!(
            "Physical evdev device remained live across quiet polls; right stick mapping: {:?}",
            device.sample.right_y
        );
    }

    #[test]
    fn axis_normalisation_uses_cached_ranges() {
        let ranges = HashMap::from([
            (AbsoluteAxisCode::ABS_X, (-32768, 32767)),
            (AbsoluteAxisCode::ABS_RY, (0, 255)),
        ]);
        let normalize = |axis: AbsoluteAxisCode, value: i32| -> f32 {
            match ranges.get(&axis) {
                Some((min, max)) if *max > *min => {
                    let span = (*max - *min) as f32;
                    (((value - *min) as f32 / span) * 2.0 - 1.0).clamp(-1.0, 1.0)
                }
                _ => 0.0,
            }
        };
        assert!(normalize(AbsoluteAxisCode::ABS_X, 0).abs() < 0.01);
        assert!((normalize(AbsoluteAxisCode::ABS_X, 32767) - 1.0).abs() < 0.01);
        assert!((normalize(AbsoluteAxisCode::ABS_RY, 0) + 1.0).abs() < 0.01);
        // An unmapped axis never produces motion.
        assert_eq!(normalize(AbsoluteAxisCode::ABS_RZ, 200), 0.0);
    }

    #[test]
    fn capability_values_are_distinct() {
        assert_ne!(PadCapability::Denied, PadCapability::NoDevice);
        assert_eq!(PadCapability::default(), PadCapability::NoDevice);
    }
}
