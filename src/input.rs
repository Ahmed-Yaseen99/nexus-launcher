//! Controller (gamepad) model: pure input decoding, spatial navigation and
//! focus-layer rules, ported from `renderer/gamepad-navigation.ts`.
//!
//! The UI never moves "whichever control happens to be focused"; navigation is a
//! real state machine over focus candidates supplied by the Rust focus registry:
//!
//!  * standard-mapping pads only; D-pad 12–15 or the left stick with a 0.55
//!    deadzone, dominant axis wins;
//!  * buttons 1 B back, 0 A accept, 2 X options, 3 Y search, 8 View social,
//!    4/5 LB/RB paging; 16 is the Steam Guide chord, which resets input and is
//!    never emulated;
//!  * edge triggering, first direction repeat after 380 ms then every 120 ms;
//!  * a neutral frame is required after connect, focus change or pointer handoff;
//!  * strict beam scoring with region exits, and grid movement following the
//!    adjacent row;
//!  * one active text-entry session: while it is open the pad does not navigate
//!    and B only ends the session.

use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PadAction {
    Back,
    Accept,
    Options,
    Search,
    Social,
    PreviousPage,
    NextPage,
    Direction(Direction),
}

/// A rectangular focus target in window coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Rect {
    pub fn new(left: f32, top: f32, width: f32, height: f32) -> Rect {
        Rect { left, top, right: left + width, bottom: top + height }
    }
    fn center_x(&self) -> f32 {
        (self.left + self.right) / 2.0
    }
    fn center_y(&self) -> f32 {
        (self.top + self.bottom) / 2.0
    }
}

/// One poll of a connected pad. `None` values mean "not pressed / centred".
#[derive(Clone, Debug, Default)]
pub struct PadFrame {
    pub buttons: [bool; 17],
    pub left_x: f32,
    pub left_y: f32,
    pub right_y: f32,
}

pub const DEADZONE: f32 = 0.55;
pub const REPEAT_FIRST: Duration = Duration::from_millis(380);
pub const REPEAT_NEXT: Duration = Duration::from_millis(120);
/// Right stick scroll below this is ignored (0.3).
pub const SCROLL_DEADZONE: f32 = 0.3;

pub fn pad_direction(pad: &PadFrame) -> Option<Direction> {
    if pad.buttons[12] {
        return Some(Direction::Up);
    }
    if pad.buttons[13] {
        return Some(Direction::Down);
    }
    if pad.buttons[14] {
        return Some(Direction::Left);
    }
    if pad.buttons[15] {
        return Some(Direction::Right);
    }
    let (x, y) = (pad.left_x.clamp(-1.0, 1.0), pad.left_y.clamp(-1.0, 1.0));
    if x.abs().max(y.abs()) < DEADZONE {
        return None;
    }
    Some(if y.abs() >= x.abs() {
        if y < 0.0 { Direction::Up } else { Direction::Down }
    } else if x < 0.0 {
        Direction::Left
    } else {
        Direction::Right
    })
}

#[derive(Debug, Default)]
pub struct PadInput {
    armed: bool,
    previous: [bool; 7],
    direction: Option<Direction>,
    repeat_at: Option<Instant>,
}

/// Button indices in the order the source maps them to actions.
const BUTTON_ORDER: [(usize, PadAction); 7] = [
    (1, PadAction::Back),
    (0, PadAction::Accept),
    (2, PadAction::Options),
    (3, PadAction::Search),
    (8, PadAction::Social),
    (4, PadAction::PreviousPage),
    (5, PadAction::NextPage),
];

impl PadInput {
    pub fn new() -> PadInput {
        PadInput::default()
    }

    /// Disarms until the pad returns to neutral (connect, focus change, pointer
    /// handoff, or a Guide chord).
    pub fn reset(&mut self) {
        *self = PadInput::default();
    }

    pub fn armed(&self) -> bool {
        self.armed
    }

    /// One frame. `text_entry` suppresses all navigation while a keyboard
    /// session owns input; `scroll` is the right-stick amount.
    pub fn poll(&mut self, pad: &PadFrame, now: Instant, text_entry: bool) -> (Option<PadAction>, f32) {
        let scroll = if pad.right_y.abs() >= SCROLL_DEADZONE { pad.right_y.clamp(-1.0, 1.0) } else { 0.0 };
        // The Guide chord belongs to Steam: reset and ignore the frame entirely.
        if pad.buttons[16] {
            self.reset();
            return (None, 0.0);
        }
        if text_entry {
            // While a text-entry session is open the pad must not navigate.
            let mut pressed = [false; 7];
            for (slot, (index, _)) in BUTTON_ORDER.iter().enumerate() {
                pressed[slot] = pad.buttons[*index];
            }
            let back=self.armed && pressed[0] && !self.previous[0];
            if !self.armed && !pressed.iter().any(|pressed|*pressed) && pad_direction(pad).is_none() {self.armed=true;}
            self.previous = pressed;
            return (back.then_some(PadAction::Back), 0.0);
        }
        let direction = pad_direction(pad);
        let mut buttons = [false; 7];
        for (slot, (index, _)) in BUTTON_ORDER.iter().enumerate() {
            buttons[slot] = pad.buttons[*index];
        }
        if !self.armed {
            self.armed = direction.is_none() && scroll == 0.0 && !buttons.iter().any(|pressed| *pressed);
            self.previous = buttons;
            return (None, 0.0);
        }
        let edge = buttons.iter().zip(self.previous.iter()).position(|(now, before)| *now && !*before);
        self.previous = buttons;
        let mut action = edge.map(|slot| BUTTON_ORDER[slot].1);
        if direction != self.direction {
            self.direction = direction;
            self.repeat_at = direction.map(|_| now + REPEAT_FIRST);
            if action.is_none() {
                action = direction.map(PadAction::Direction);
            }
        } else if let Some(direction) = direction {
            if self.repeat_at.is_some_and(|at| now >= at) {
                self.repeat_at = Some(now + REPEAT_NEXT);
                if action.is_none() {
                    action = Some(PadAction::Direction(direction));
                }
            }
        }
        (action, scroll)
    }
}

/// Strict beam: forward only, overlapping cross axis, cross-centre distance at
/// most half of the larger cross size, score = forward + 0.35 * cross distance.
pub fn navigation_target<T: Copy>(from: Rect, targets: &[(T, Rect)], direction: Direction) -> Option<T> {
    navigation_beam(from,targets,direction,false)
}

pub(crate) fn navigation_beam<T: Copy>(from:Rect,targets:&[(T,Rect)],direction:Direction,allow_corner_overlap:bool)->Option<T> {
    let horizontal = matches!(direction, Direction::Left | Direction::Right);
    let sign = if matches!(direction, Direction::Up | Direction::Left) { -1.0 } else { 1.0 };
    let center = |rect: &Rect| if horizontal { rect.center_x() } else { rect.center_y() };
    let cross = |rect: &Rect| if horizontal { rect.center_y() } else { rect.center_x() };
    let cross_size = |rect: &Rect| if horizontal { rect.bottom - rect.top } else { rect.right - rect.left };
    let mut best = None;
    let mut score = f32::INFINITY;
    for (value, rect) in targets {
        let forward = (center(rect) - center(&from)) * sign;
        if forward < 1.0 {
            continue;
        }
        let overlap = if horizontal {
            rect.bottom.min(from.bottom) - rect.top.max(from.top)
        } else {
            rect.right.min(from.right) - rect.left.max(from.left)
        };
        let cross_distance = (cross(rect) - cross(&from)).abs();
        if overlap <= 1.0 || (!allow_corner_overlap && cross_distance > cross_size(&from).max(cross_size(rect)) / 2.0) {
            continue;
        }
        let distance = forward + cross_distance * 0.35;
        if distance < score {
            best = Some(*value);
            score = distance;
        }
    }
    best
}

/// Grid movement follows the adjacent row even when its last columns are empty;
/// other directions keep the strict beam.
pub fn grid_navigation_target<T: Copy>(from: Rect, targets: &[(T, Rect)], direction: Direction) -> Option<T> {
    if !matches!(direction, Direction::Up | Direction::Down) {
        return navigation_target(from, targets, direction);
    }
    let mut rows: Vec<&(T, Rect)> = targets
        .iter()
        .filter(|(_, rect)| if direction == Direction::Down { rect.top >= from.bottom - 1.0 } else { rect.bottom <= from.top + 1.0 })
        .collect();
    let gap = |rect: &Rect| if direction == Direction::Down { rect.top - from.bottom } else { from.top - rect.bottom };
    rows.sort_by(|a, b| gap(&a.1).partial_cmp(&gap(&b.1)).unwrap_or(std::cmp::Ordering::Equal));
    let first = rows.first()?;
    let x = from.center_x();
    rows.iter()
        .filter(|(_, rect)| rect.bottom.min(first.1.bottom) > rect.top.max(first.1.top))
        .min_by(|a, b| {
            let da = (a.1.center_x() - x).abs();
            let db = (b.1.center_x() - x).abs();
            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(value, _)| *value)
}

/// `revealDelta`: how far a scroll parent must move so the focused control is
/// fully visible, reserving room for the hint bar on the page scroller.
pub fn reveal_delta(top: f32, bottom: f32, view_top: f32, view_bottom: f32) -> f32 {
    if bottom - top > view_bottom - view_top || top < view_top {
        return top - view_top;
    }
    if bottom > view_bottom {
        bottom - view_bottom
    } else {
        0.0
    }
}

/// Action ordering for B (back): closes the topmost thing first. The controller
/// feeds the current layer stack and gets back what B should do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackTarget {
    Picker,
    Menu,
    Layer,
    SearchBox,
    Detail,
    Page,
}

pub fn back_target(stack: &[BackTarget]) -> BackTarget {
    stack.last().copied().unwrap_or(BackTarget::Page)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(pressed: &[usize]) -> PadFrame {
        let mut pad = PadFrame::default();
        for index in pressed {
            pad.buttons[*index] = true;
        }
        pad
    }

    #[test]
    fn deadzone_and_dominant_axis() {
        let mut pad = PadFrame { left_x: 0.5, left_y: 0.4, ..PadFrame::default() };
        assert_eq!(pad_direction(&pad), None, "below 0.55 deadzone");
        pad.left_x = 0.9;
        pad.left_y = 0.3;
        assert_eq!(pad_direction(&pad), Some(Direction::Right));
        pad.left_x = 0.2;
        pad.left_y = -0.8;
        assert_eq!(pad_direction(&pad), Some(Direction::Up));
        let dpad = frame(&[13]);
        assert_eq!(pad_direction(&dpad), Some(Direction::Down));
    }

    #[test]
    fn guide_chord_resets_and_is_ignored() {
        let mut input = PadInput::new();
        let start = Instant::now();
        input.poll(&frame(&[]), start, false);
        input.poll(&frame(&[0]), start + Duration::from_millis(20), false);
        assert_eq!(input.poll(&frame(&[16]), start + Duration::from_millis(40), false).0, None);
        assert!(!input.armed(), "Guide resets the armed state");
    }

    #[test]
    fn edge_trigger_and_repeat_timing() {
        let mut input = PadInput::new();
        let t0 = Instant::now();
        assert_eq!(input.poll(&frame(&[]), t0, false).0, None, "neutral arms");
        assert!(input.armed());
        assert_eq!(input.poll(&frame(&[0]), t0 + Duration::from_millis(16), false).0, Some(PadAction::Accept));
        // Held accept never repeats.
        assert_eq!(input.poll(&frame(&[0]), t0 + Duration::from_millis(500), false).0, None);
        input.reset();
        input.poll(&frame(&[]), t0, false);
        let dir = frame(&[13]);
        assert_eq!(input.poll(&dir, t0 + Duration::from_millis(16), false).0, Some(PadAction::Direction(Direction::Down)));
        assert_eq!(input.poll(&dir, t0 + Duration::from_millis(200), false).0, None, "no repeat before 380 ms");
        assert_eq!(input.poll(&dir, t0 + Duration::from_millis(400), false).0, Some(PadAction::Direction(Direction::Down)));
        assert_eq!(input.poll(&dir, t0 + Duration::from_millis(540), false).0, Some(PadAction::Direction(Direction::Down)));
        assert_eq!(input.poll(&dir, t0 + Duration::from_millis(600), false).0, None, "120 ms cadence");
    }

    #[test]
    fn text_entry_session_gates_the_pad() {
        let mut input = PadInput::new();
        let t0 = Instant::now();
        input.poll(&frame(&[]), t0, true);
        assert_eq!(input.poll(&frame(&[0, 13]), t0 + Duration::from_millis(16), true).0, None);
        assert_eq!(input.poll(&frame(&[1]), t0 + Duration::from_millis(32), true).0, Some(PadAction::Back));
        assert_eq!(input.poll(&frame(&[1]), t0 + Duration::from_millis(48), true).0, None);
        input.reset();
        assert_eq!(input.poll(&frame(&[1]), t0 + Duration::from_millis(64), false).0, None);
    }

    #[test]
    fn beam_prefers_same_row_and_blocks_corners() {
        let from = Rect::new(0.0, 100.0, 100.0, 40.0);
        let targets = [
            (1, Rect::new(200.0, 20.0, 100.0, 40.0)),  // diagonal above
            (2, Rect::new(200.0, 100.0, 100.0, 40.0)), // same row
        ];
        assert_eq!(navigation_target(from, &targets, Direction::Right), Some(2));
        assert_eq!(navigation_target(from, &targets, Direction::Down), None);
    }

    #[test]
    fn grid_movement_follows_the_adjacent_row() {
        let from = Rect::new(500.0, 100.0, 100.0, 180.0);
        let targets = [
            (1, Rect::new(0.0, 320.0, 100.0, 180.0)),
            (2, Rect::new(500.0, 320.0, 100.0, 180.0)),
            (3, Rect::new(0.0, 540.0, 100.0, 180.0)),
        ];
        assert_eq!(grid_navigation_target(from, &targets, Direction::Down), Some(2));
    }

    #[test]
    fn reveal_and_back_order() {
        assert_eq!(reveal_delta(400.0, 480.0, 0.0, 500.0), 0.0);
        assert_eq!(reveal_delta(520.0, 560.0, 0.0, 500.0), 60.0);
        assert_eq!(back_target(&[BackTarget::Menu, BackTarget::Picker]), BackTarget::Picker);
        assert_eq!(back_target(&[]), BackTarget::Page);
    }
}
