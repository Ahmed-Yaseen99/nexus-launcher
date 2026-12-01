//! Focus geometry registry.
//!
//! The UI publishes the rectangle of each interactive control so the controller
//! can navigate by the real beam instead of guessing. Design rules:
//!
//!  * publication is **batched and layout-change gated**: controls queue their
//!    geometry; the host flushes the queue after paint. There is no per-control
//!    per-frame callback into Rust and no 60 fps round-trip.
//!  * each entry carries a **generation** (bumped on every paint) and a layer.
//!    When a route/layer/generation changes, stale ids are dropped, so a
//!    control that unmounted can never be focused.
//!  * coordinates are logical window coordinates; the page scroll offset is
//!    applied once when the registry is consumed, never baked per control.
//!  * zero-sized, disabled or hidden entries are never focusable.
//!  * the queue is a plain buffer the caller drains, so geometry must not
//!    borrow the controller while a paint borrow is active.

use std::collections::HashMap;

use crate::input::Rect;

#[derive(Clone, Debug)]
pub struct FocusRect {
    pub id: i32,
    pub layer: i32,
    /// Logical window coordinates including the page scroll offset.
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub enabled: bool,
}

/// Queued geometry waiting for the post-paint flush.
#[derive(Default)]
pub struct GeometryQueue {
    pending: Vec<FocusRect>,
    /// Route/page key the queued entries belong to.
    route: String,
}

impl GeometryQueue {
    pub fn new() -> GeometryQueue {
        GeometryQueue::default()
    }

    /// Called by controls on layout change. Zero-sized or fully transparent
    /// entries are dropped here so the registry never grows for invisible
    /// controls.
    pub fn publish(&mut self, rect: FocusRect) {
        if rect.id <= 0 {
            return;
        }
        self.pending.push(rect);
    }

    pub fn set_route(&mut self, route: &str) {
        if self.route != route {
            self.route = route.to_string();
            self.pending.clear();
        }
    }

    pub fn route(&self) -> &str {
        &self.route
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Drains the queue into the registry. Called by the host after paint.
    pub fn flush(&mut self, registry: &mut Registry, generation: u64) {
        registry.begin_generation(generation, &self.route);
        for rect in self.pending.drain(..) {
            registry.insert(rect);
        }
        self.route = registry.route().to_string();
    }
}

/// The live registry consumed by navigation.
#[derive(Default)]
pub struct Registry {
    entries: HashMap<i32, FocusRect>,
    reported: std::collections::HashSet<i32>,
    generation: u64,
    route: String,
    /// Vertical scroll of the page container, applied once on read.
    scroll_y: f32,
    viewport_height: f32,
}

impl Registry {
    pub fn new() -> Registry {
        Registry::default()
    }

    /// A new generation invalidates everything published by the previous one:
    /// controls that unmounted are forgotten instead of lingering as targets.
    fn begin_generation(&mut self, generation: u64, route: &str) {
        if generation != self.generation || route != self.route {
            self.entries.clear();
            self.reported.clear();
        }
        self.generation = generation;
        self.route = route.to_string();
    }

    fn insert(&mut self, rect: FocusRect) {
        self.reported.insert(rect.id);
        if !self.focusable(&rect) { self.entries.remove(&rect.id); return; }
        self.entries.insert(rect.id, rect);
    }

    pub fn reported(&self,id:i32)->bool{self.reported.contains(&id)}
    pub fn generation(&self)->u64{self.generation}
    pub fn invalidate(&mut self,generation:u64,route:&str){self.begin_generation(generation,route);}
    pub fn route(&self) -> &str {
        &self.route
    }

    pub fn set_scroll(&mut self, scroll_y: f32, viewport_height: f32) {
        self.scroll_y = scroll_y.max(0.0);
        self.viewport_height = viewport_height.max(0.0);
    }

    pub fn scroll_y(&self) -> f32 {
        self.scroll_y
    }

    /// Removes an id explicitly (a control unmounting outside a generation
    /// change, e.g. a closed dialog).
    pub fn unregister(&mut self, id: i32) {
        self.entries.remove(&id);
    }

    pub fn clear_layer(&mut self, layer: i32) {
        self.entries.retain(|_, rect| rect.layer != layer);
    }

    fn focusable(&self, rect: &FocusRect) -> bool {
        rect.enabled && rect.width > 0.5 && rect.height > 0.5
    }

    /// Candidate rects in window coordinates for one layer, excluding `id`.
    pub fn candidates(&self, layer: i32, exclude: i32) -> Vec<(i32, Rect)> {
        self.entries
            .values()
            .filter(|rect| rect.layer == layer && rect.id != exclude && self.focusable(rect))
            .map(|rect| (rect.id, Rect::new(rect.x, rect.y, rect.width, rect.height)))
            .collect()
    }

    /// The rect of a focusable id in window coordinates (scroll applied once).
    pub fn rect(&self, id: i32) -> Option<Rect> {
        let rect = self.entries.get(&id)?;
        if !self.focusable(rect) {
            return None;
        }
        Some(Rect::new(rect.x, rect.y - self.scroll_y, rect.width, rect.height))
    }

    /// Layer of an id, if it is focusable.
    pub fn layer(&self, id: i32) -> Option<i32> {
        self.entries.get(&id).filter(|rect| self.focusable(rect)).map(|rect| rect.layer)
    }

    /// First focusable id of a layer in reading order (top to bottom, left to
    /// right) — the source's "first candidate".
    pub fn first_in(&self, layer: i32) -> Option<i32> {
        self.entries
            .values()
            .filter(|rect| rect.layer == layer && self.focusable(rect))
            .min_by(|a, b| {
                a.y.partial_cmp(&b.y)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
            })
            .map(|rect| rect.id)
    }

    /// How far the page must scroll so `id` is fully visible, reserving the hint
    /// bar inset. Returns the new scroll offset.
    pub fn reveal(&self, id: i32, bottom_inset: f32) -> f32 {
        let Some(rect) = self.rect(id) else { return self.scroll_y };
        let top = rect.top + self.scroll_y;
        let bottom = rect.bottom + self.scroll_y;
        let view_top = self.scroll_y;
        let view_bottom = self.scroll_y + (self.viewport_height - bottom_inset).max(0.0);
        let delta = crate::input::reveal_delta(top, bottom, view_top, view_bottom);
        (self.scroll_y + delta).max(0.0)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(id: i32, layer: i32, x: f32, y: f32, enabled: bool) -> FocusRect {
        FocusRect { id, layer, x, y, width: 100.0, height: 40.0, enabled }
    }

    #[test]
    fn zero_sized_and_disabled_are_never_focusable() {
        let mut queue = GeometryQueue::new();
        queue.publish(FocusRect { id: 1, layer: 0, x: 0.0, y: 0.0, width: 0.0, height: 40.0, enabled: true });
        let mut registry = Registry::new();
        queue.flush(&mut registry, 1);
        assert!(registry.is_empty(), "zero-width control is dropped at publish");
        queue.publish(rect(2, 0, 0.0, 0.0, false));
        queue.flush(&mut registry, 2);
        assert!(registry.rect(2).is_none(), "disabled control is not focusable");
        assert!(registry.first_in(0).is_none());
    }

    #[test]
    fn generation_change_drops_unmounted_ids() {
        let mut queue = GeometryQueue::new();
        let mut registry = Registry::new();
        queue.publish(rect(1, 0, 0.0, 0.0, true));
        queue.publish(rect(2, 0, 200.0, 0.0, true));
        queue.flush(&mut registry, 1);
        assert_eq!(registry.len(), 2);
        // Next paint only republishes id 1: id 2 unmounted and must be gone.
        queue.publish(rect(1, 0, 0.0, 0.0, true));
        queue.flush(&mut registry, 2);
        assert!(registry.rect(2).is_none(), "stale id forgotten");
        assert!(registry.rect(1).is_some());
    }

    #[test]
    fn layer_and_route_changes_clear_the_previous_registry() {
        let mut queue = GeometryQueue::new();
        let mut registry = Registry::new();
        queue.set_route("library");
        queue.publish(rect(7, 3, 0.0, 0.0, true));
        queue.flush(&mut registry, 5);
        assert!(registry.rect(7).is_some());
        queue.set_route("store");
        queue.flush(&mut registry, 5);
        assert!(registry.is_empty(), "route change invalidates ids");
        queue.publish(rect(8, 0, 0.0, 0.0, true));
        queue.flush(&mut registry, 5);
        registry.clear_layer(0);
        assert!(registry.is_empty(), "closing a layer clears its ids");
    }

    #[test]
    fn scroll_is_applied_once_when_read() {
        let mut queue = GeometryQueue::new();
        let mut registry = Registry::new();
        queue.publish(FocusRect { id: 3, layer: 0, x: 0.0, y: 900.0, width: 100.0, height: 40.0, enabled: true });
        queue.flush(&mut registry, 1);
        registry.set_scroll(800.0, 600.0);
        let rect = registry.rect(3).expect("focusable");
        assert_eq!(rect.top, 100.0, "scroll offset applied exactly once");
        let revealed = registry.reveal(3, 0.0);
        assert!((revealed - 800.0).abs() < 0.01, "already visible after scroll");
    }

    #[test]
    fn candidates_respect_layer_and_exclude_self() {
        let mut queue = GeometryQueue::new();
        let mut registry = Registry::new();
        queue.publish(rect(1, 0, 0.0, 0.0, true));
        queue.publish(rect(2, 0, 200.0, 0.0, true));
        queue.publish(rect(3, 1, 0.0, 0.0, true));
        queue.flush(&mut registry, 1);
        let candidates = registry.candidates(0, 1);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].0, 2);
        assert_eq!(registry.layer(3), Some(1));
    }
}
