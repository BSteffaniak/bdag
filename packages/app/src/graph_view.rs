//! The asset graph canvas: layout cache, an animated camera with continuous
//! zoom, and spatial navigation. Pure state; rendering is in `view::graph`.
//!
//! World coordinates are terminal cells at zoom 1 (a node is
//! [`LayoutOptions::node_width`] × [`LayoutOptions::node_height`] cells).
//! The camera names the world point at the viewport's center and a zoom
//! factor; any zoom between [`MIN_ZOOM`] and [`MAX_ZOOM`] is valid, and the
//! renderer picks each node's level of detail from its on-screen size.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use bdag_graph::{AssetGraph, Bounds, Cluster, Layout, LayoutOptions};
use bmux_tui::geometry::Rect;

/// The smallest zoom (very large graphs as a density map).
pub const MIN_ZOOM: f64 = 0.004;
/// The largest zoom (a single card with every detail).
pub const MAX_ZOOM: f64 = 3.0;
/// Zoom at which a node becomes a full card.
pub const CARD_ZOOM: f64 = 0.75;
/// A comfortable reading zoom for "focus".
pub const READ_ZOOM: f64 = 1.0;

/// Where the camera looks.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Camera {
    /// World x at the viewport center.
    pub x: f64,
    /// World y at the viewport center.
    pub y: f64,
    /// Cells per world unit.
    pub zoom: f64,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            zoom: 1.0,
        }
    }
}

/// A zoom that keeps one world point under one screen point.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Anchor {
    world: (f64, f64),
    /// Screen offset from the viewport center, in cells.
    offset: (f64, f64),
}

/// A mouse drag in progress.
#[derive(Debug, Clone, Copy, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // independent facts of one press
pub struct Drag {
    /// Where the button went down (cells).
    pub start: (u16, u16),
    /// The camera then.
    pub camera: Camera,
    /// Travelled beyond a click.
    pub moved: bool,
    /// The node under the press.
    pub node: Option<usize>,
    /// Ctrl was held (toggle a node, or draw a region).
    pub ctrl: bool,
    /// Alt was held (select a range).
    pub alt: bool,
    /// The press landed on the minimap.
    pub minimap: bool,
}

/// A compass direction for spatial navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heading {
    /// Toward upstream (left).
    Left,
    /// Toward downstream (right).
    Right,
    /// Up.
    Up,
    /// Down.
    Down,
}

/// The graph canvas.
#[derive(Debug, Default)]
#[allow(clippy::struct_excessive_bools)] // independent toggles of one canvas
pub struct GraphView {
    /// The current layout.
    pub layout: Option<Arc<Layout>>,
    /// What it was built from.
    pub built_for: LayoutKey,
    /// Locations and groups drawn as one node each.
    pub folded: BTreeSet<Cluster>,
    /// The camera as drawn.
    pub camera: Camera,
    /// Where the camera is heading.
    pub target: Camera,
    anchor: Option<Anchor>,
    /// When the animation last advanced.
    pub last_step: Option<Instant>,
    /// The canvas area (layout write-back).
    pub viewport: Rect,
    /// The minimap area, when drawn (layout write-back).
    pub minimap: Option<Rect>,
    /// A drag in progress.
    pub drag: Option<Drag>,
    /// The node under the pointer.
    pub hover: Option<usize>,
    /// Dim everything outside the selection's lineage.
    pub trace: bool,
    /// Frame the graph on the next draw (after a new layout or on entry).
    pub needs_framing: bool,
    /// A frame timer is pending.
    pub frame_scheduled: bool,
    /// The detail pane is docked beside the canvas.
    pub detail_open: bool,
    /// A ctrl+drag region being drawn: its corners in screen cells.
    pub region: Option<((u16, u16), (u16, u16))>,
    /// Lay out again at this tick (the filter is being typed).
    pub sync_at: Option<u64>,
    /// Where to keep the selection when a background layout arrives.
    pub anchor_after: Option<(usize, (f64, f64))>,
    /// The layout being computed in the background.
    pub pending: Option<LayoutKey>,
    /// When the list replaced the graph: the selected node then, so coming
    /// back keeps the camera where it was (moving only to a new selection).
    pub left_with: Option<Option<usize>>,
    /// Nothing is selected (a click on empty canvas cleared it).
    pub deselected: bool,
    /// Where the camera was when bdag last quit, used instead of framing
    /// the first layout.
    pub saved_camera: Option<Camera>,
}

/// What a layout is built from: the assets shown and the folded clusters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LayoutKey {
    /// Graph indices of the assets shown.
    pub visible: Vec<usize>,
    /// Clusters drawn as one node.
    pub folded: BTreeSet<Cluster>,
}

impl LayoutKey {
    /// Lay it out.
    #[must_use]
    pub fn layout(&self, graph: &AssetGraph) -> Layout {
        bdag_graph::layout_folded(graph, &self.visible, &self.folded, LayoutOptions::default())
    }
}

impl GraphView {
    /// The layout `visible` needs with the current folds.
    #[must_use]
    pub fn key(&self, visible: &[usize]) -> LayoutKey {
        LayoutKey {
            visible: visible.to_vec(),
            folded: self.folded.clone(),
        }
    }

    /// Whether the layout is missing or was built for other assets or folds.
    #[must_use]
    pub fn stale(&self, visible: &[usize]) -> bool {
        self.layout.is_none() || self.built_for != self.key(visible)
    }

    /// Lay out now (small graphs; large ones go to a background task).
    pub fn build(&mut self, graph: &AssetGraph, key: LayoutKey) {
        let layout = key.layout(graph);
        self.install(key, Arc::new(layout));
    }

    /// Forget the layout of an asset graph that was replaced (its node
    /// indices mean nothing in the new one); the camera stays where it was
    /// for the new layout.
    pub fn forget_layout(&mut self) {
        if self.layout.is_some() && self.saved_camera.is_none() {
            self.saved_camera = Some(self.target);
        }
        self.layout = None;
        self.built_for = LayoutKey::default();
        self.pending = None;
        self.anchor_after = None;
        self.hover = None;
        self.drag = None;
    }

    /// Use a finished layout. Keeps the camera when the selection survives
    /// (the caller frames again otherwise).
    pub fn install(&mut self, key: LayoutKey, layout: Arc<Layout>) {
        if self.pending.as_ref() == Some(&key) {
            self.pending = None;
        }
        self.built_for = key;
        self.layout = Some(layout);
        self.hover = None;
        self.drag = None;
        self.needs_framing = true;
    }

    /// Viewport center in cells.
    fn center(&self) -> (f64, f64) {
        let v = self.viewport;
        (
            f64::from(v.x) + f64::from(v.width) / 2.0,
            f64::from(v.y) + f64::from(v.height) / 2.0,
        )
    }

    /// World → screen (cells, fractional) with the drawn camera.
    #[must_use]
    pub fn to_screen(&self, wx: f64, wy: f64) -> (f64, f64) {
        let (cx, cy) = self.center();
        (
            (wx - self.camera.x).mul_add(self.camera.zoom, cx),
            (wy - self.camera.y).mul_add(self.camera.zoom, cy),
        )
    }

    /// Screen → world with the drawn camera.
    #[must_use]
    pub fn to_world(&self, sx: f64, sy: f64) -> (f64, f64) {
        let (cx, cy) = self.center();
        (
            (sx - cx) / self.camera.zoom + self.camera.x,
            (sy - cy) / self.camera.zoom + self.camera.y,
        )
    }

    /// The node at a screen cell, topmost first.
    #[must_use]
    pub fn node_at(&self, sx: u16, sy: u16) -> Option<usize> {
        let layout = self.layout.as_ref()?;
        let o = layout.options;
        let (px, py) = (f64::from(sx) + 0.5, f64::from(sy) + 0.5);
        // Small nodes get a generous hit area of at least one cell.
        let pad = (0.5 / self.camera.zoom).max(0.0);
        let (wx, wy) = self.to_world(px, py);
        let hit = |i: usize| {
            let n = &layout.nodes[i];
            let pad_y = if self.camera.zoom * o.node_height < 1.0 {
                pad
            } else {
                0.0
            };
            wx >= n.x - pad
                && wx <= n.x + o.node_width + pad
                && wy >= n.y - pad_y
                && wy <= n.y + o.node_height + pad_y
        };
        (0..layout.nodes.len()).rev().find(|i| hit(*i))
    }

    /// Whether the camera is still moving.
    #[must_use]
    pub fn animating(&self) -> bool {
        self.camera != self.target
    }

    /// Advance the animation to `now`. Returns whether it is still moving.
    pub fn step(&mut self, now: Instant) -> bool {
        let dt = self
            .last_step
            .map_or(1.0 / 60.0, |t| now.duration_since(t).as_secs_f64())
            .clamp(0.0, 0.1);
        self.last_step = Some(now);
        if !self.animating() {
            self.last_step = None;
            return false;
        }
        // Critically damped feel: ~90% of the way in 160 ms.
        let k = 1.0 - (-dt * 14.0).exp();
        let (lz, ltz) = (self.camera.zoom.ln(), self.target.zoom.ln());
        let zoom = (ltz - lz).mul_add(k, lz).exp();
        self.camera.zoom = zoom;
        if let Some(anchor) = self.anchor {
            self.camera.x = anchor.world.0 - anchor.offset.0 / zoom;
            self.camera.y = anchor.world.1 - anchor.offset.1 / zoom;
        } else {
            self.camera.x = (self.target.x - self.camera.x).mul_add(k, self.camera.x);
            self.camera.y = (self.target.y - self.camera.y).mul_add(k, self.camera.y);
        }
        let close = (lz - ltz).abs() < 0.002
            && ((self.camera.x - self.target.x) * zoom).abs() < 0.05
            && ((self.camera.y - self.target.y) * zoom).abs() < 0.05;
        if close {
            self.camera = self.target;
            self.anchor = None;
            self.last_step = None;
            return false;
        }
        true
    }

    /// Move the camera (at its zoom) so `world` is drawn at `screen`.
    pub fn place(&mut self, world: (f64, f64), screen: (f64, f64)) {
        let (cx, cy) = self.center();
        let zoom = self.camera.zoom;
        self.camera = Camera {
            x: world.0 - (screen.0 - cx) / zoom,
            y: world.1 - (screen.1 - cy) / zoom,
            zoom,
        };
        self.target = self.camera;
        self.anchor = None;
    }

    /// Jump straight to the target.
    pub const fn settle(&mut self) {
        self.camera = self.target;
        self.anchor = None;
        self.last_step = None;
    }

    /// Zoom by `factor`, keeping the world point under `at` (screen cells)
    /// fixed, or the viewport center when `None`.
    pub fn zoom_by(&mut self, factor: f64, at: Option<(f64, f64)>) {
        let zoom = (self.target.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let (cx, cy) = self.center();
        let (sx, sy) = at.unwrap_or((cx, cy));
        let offset = (sx - cx, sy - cy);
        // The world point under `at` as the *target* camera sees it, so
        // repeated scrolls compose even mid-animation.
        let world = (
            offset.0 / self.target.zoom + self.target.x,
            offset.1 / self.target.zoom + self.target.y,
        );
        self.target = Camera {
            x: world.0 - offset.0 / zoom,
            y: world.1 - offset.1 / zoom,
            zoom,
        };
        // Keep the drawn camera on the same anchor so the motion is pure zoom.
        let drawn_world = (
            offset.0 / self.camera.zoom + self.camera.x,
            offset.1 / self.camera.zoom + self.camera.y,
        );
        if (drawn_world.0 - world.0).abs() * zoom < 0.5
            && (drawn_world.1 - world.1).abs() * zoom < 0.5
        {
            self.anchor = Some(Anchor { world, offset });
        } else {
            self.anchor = None;
        }
    }

    /// Pan by screen cells.
    pub fn pan_by(&mut self, dx: f64, dy: f64) {
        self.anchor = None;
        self.target.x += dx / self.target.zoom;
        self.target.y += dy / self.target.zoom;
    }

    /// Pan immediately (dragging): the drawn camera follows the pointer.
    pub const fn drag_to(&mut self, from: Camera, dx: f64, dy: f64) {
        self.anchor = None;
        self.camera.x = from.x - dx / from.zoom;
        self.camera.y = from.y - dy / from.zoom;
        self.camera.zoom = from.zoom;
        self.target = self.camera;
    }

    /// The zoom that fits `bounds` in the viewport (with a margin).
    #[must_use]
    pub fn fit_zoom(&self, bounds: Bounds) -> f64 {
        let w = f64::from(self.viewport.width.saturating_sub(4)).max(1.0);
        let h = f64::from(self.viewport.height.saturating_sub(2)).max(1.0);
        (w / bounds.width().max(1.0))
            .min(h / bounds.height().max(1.0))
            .clamp(MIN_ZOOM, READ_ZOOM * 1.25)
    }

    /// Head for a camera that shows `bounds`.
    pub fn frame(&mut self, bounds: Bounds) {
        self.anchor = None;
        self.target = Camera {
            x: f64::midpoint(bounds.min_x, bounds.max_x),
            y: f64::midpoint(bounds.min_y, bounds.max_y),
            zoom: self.fit_zoom(bounds),
        };
    }

    /// Head for a camera centered on a node at `zoom` (or the current zoom).
    pub fn focus(&mut self, node: usize, zoom: Option<f64>) {
        let Some(layout) = &self.layout else { return };
        let (x, y) = layout.center(node);
        self.anchor = None;
        self.target = Camera {
            x,
            y,
            zoom: zoom.unwrap_or(self.target.zoom).clamp(MIN_ZOOM, MAX_ZOOM),
        };
    }

    /// Pan the target just enough to keep a node inside the viewport
    /// (with a margin).
    pub fn reveal(&mut self, node: usize) {
        let Some(layout) = self.layout.clone() else {
            return;
        };
        let o = layout.options;
        let n = &layout.nodes[node];
        let z = self.target.zoom;
        let (vw, vh) = (
            f64::from(self.viewport.width) / z,
            f64::from(self.viewport.height) / z,
        );
        let margin_x = (6.0 / z).min(vw / 4.0);
        let margin_y = (2.0 / z).min(vh / 4.0);
        let (left, right) = (self.target.x - vw / 2.0, self.target.x + vw / 2.0);
        let (top, bottom) = (self.target.y - vh / 2.0, self.target.y + vh / 2.0);
        let mut dx = 0.0;
        if n.x - margin_x < left {
            dx = n.x - margin_x - left;
        } else if n.x + o.node_width + margin_x > right {
            dx = (n.x + o.node_width + margin_x - right).min(n.x - margin_x - left);
        }
        let mut dy = 0.0;
        if n.y - margin_y < top {
            dy = n.y - margin_y - top;
        } else if n.y + o.node_height + margin_y > bottom {
            dy = (n.y + o.node_height + margin_y - bottom).min(n.y - margin_y - top);
        }
        if dx != 0.0 || dy != 0.0 {
            self.anchor = None;
            self.target.x += dx;
            self.target.y += dy;
        }
    }

    /// The best node to move to from `from` in a direction: nearest along the
    /// heading, penalizing sideways distance; direct neighbors in the
    /// direction of flow are preferred.
    #[must_use]
    pub fn neighbor(&self, from: usize, heading: Heading) -> Option<usize> {
        let layout = self.layout.as_ref()?;
        let (fx, fy) = layout.center(from);
        let linked: Vec<usize> = match heading {
            Heading::Left => layout.parents(from),
            Heading::Right => layout.children(from),
            _ => Vec::new(),
        };
        let mut best: Option<(f64, usize)> = None;
        for i in 0..layout.nodes.len() {
            if i == from {
                continue;
            }
            let (x, y) = layout.center(i);
            // Rows are about twice as tall as columns are wide.
            let (dx, dy) = (x - fx, (y - fy) * 2.0);
            let (along, across) = match heading {
                Heading::Left => (-dx, dy.abs()),
                Heading::Right => (dx, dy.abs()),
                Heading::Up => (-dy, dx.abs()),
                Heading::Down => (dy, dx.abs()),
            };
            if along <= 0.5 {
                continue;
            }
            let mut score = across.mul_add(2.5, along);
            if linked.contains(&i) {
                score *= 0.35;
            }
            if best.is_none_or(|(s, _)| score < s) {
                best = Some((score, i));
            }
        }
        best.map(|(_, i)| i)
    }

    /// Nodes whose boxes intersect the viewport (drawn camera).
    #[must_use]
    pub fn visible_nodes(&self) -> Vec<usize> {
        let Some(layout) = &self.layout else {
            return Vec::new();
        };
        let o = layout.options;
        let (x0, y0) = self.to_world(f64::from(self.viewport.x), f64::from(self.viewport.y));
        let (x1, y1) = self.to_world(
            f64::from(self.viewport.right()),
            f64::from(self.viewport.bottom()),
        );
        (0..layout.nodes.len())
            .filter(|i| {
                let n = &layout.nodes[*i];
                n.x + o.node_width >= x0 && n.x <= x1 && n.y + o.node_height >= y0 && n.y <= y1
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view() -> GraphView {
        GraphView {
            viewport: Rect::new(0, 0, 100, 40),
            ..GraphView::default()
        }
    }

    #[test]
    fn screen_world_round_trip() {
        let mut v = view();
        v.camera = Camera {
            x: 10.0,
            y: 5.0,
            zoom: 0.5,
        };
        let (sx, sy) = v.to_screen(30.0, 9.0);
        let (wx, wy) = v.to_world(sx, sy);
        assert!((wx - 30.0).abs() < 1e-9 && (wy - 9.0).abs() < 1e-9);
        assert!((sx - 60.0).abs() < 1e-9 && (sy - 22.0).abs() < 1e-9);
    }

    #[test]
    fn anchored_zoom_keeps_the_point_under_the_pointer() {
        let mut v = view();
        let at = (80.0, 10.0);
        let before = v.to_world(at.0, at.1);
        v.zoom_by(2.0, Some(at));
        let mut now = Instant::now();
        while v.step(now) {
            now += std::time::Duration::from_millis(16);
            // Mid-animation, the anchor holds.
            let mid = v.to_world(at.0, at.1);
            assert!((mid.0 - before.0).abs() < 1e-6 && (mid.1 - before.1).abs() < 1e-6);
        }
        assert!((v.camera.zoom - 2.0).abs() < 1e-9);
        let after = v.to_world(at.0, at.1);
        assert!((after.0 - before.0).abs() < 1e-6);
    }

    #[test]
    fn zoom_is_continuous_and_clamped() {
        let mut v = view();
        for _ in 0..200 {
            v.zoom_by(1.07, None);
        }
        assert!((v.target.zoom - MAX_ZOOM).abs() < 1e-9);
        for _ in 0..400 {
            v.zoom_by(1.0 / 1.07, None);
        }
        assert!((v.target.zoom - MIN_ZOOM).abs() < 1e-9);
        v.target.zoom = 0.5;
        v.zoom_by(1.01, None);
        assert!((v.target.zoom - 0.505).abs() < 1e-9);
    }

    #[test]
    fn animation_converges() {
        let mut v = view();
        v.pan_by(50.0, -20.0);
        let mut now = Instant::now();
        let mut frames = 0;
        while v.step(now) {
            now += std::time::Duration::from_millis(16);
            frames += 1;
            assert!(frames < 200);
        }
        assert_eq!(v.camera, v.target);
        assert!(frames > 5, "it should glide, not jump");
    }
}
