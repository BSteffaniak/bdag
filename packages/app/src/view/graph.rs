//! The asset graph canvas.
//!
//! Every node's level of detail follows its on-screen size, so zooming is
//! continuous rather than stepped:
//!
//! * **Cards** (≥ 3 rows tall): a rounded box whose content grows with it:
//!   name, status, path and group, kinds, partitions, automation, owners,
//!   then the description.
//! * **Pills** (≥ 1 row): one row with a status mark and as much of the name
//!   as fits.
//! * **Dots** (smaller): filled braille sub-cell rectangles, down to a single
//!   dot, so the whole graph becomes a density map; the most important
//!   labels are placed where they do not collide.
//!
//! Edges are smooth curves drawn on a braille canvas (2×4 dots per cell) at
//! every zoom, so they move by sub-cell amounts while the camera glides.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use bdag_client::models::format::{ago, now};
use bdag_client::models::{AssetNode, AssetStatus, MaterializationSummary};
use bdag_graph::{Layout, Region, RegionLevel};
use bdag_theme::{Rgb, Theme, color};
use bmux_tui::chrome::BorderSet;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::{LocalRect, PaintCx};
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui::text_width::display_width;
use bmux_tui_components::plane::{
    Claim, ExpandedItem, InitialFraming, ItemRole, Occupancy, OverviewConfig, OverviewItem,
    OverviewLayout, OverviewStyles, WorldBounds, ZoomControl, ZoomControlStyles, blend,
};

use super::{asset_dot, health_mark, panel_bg, placeholder};
use crate::graph_view::{GraphView, item, node};
use crate::keymap::Action;
use crate::state::{App, Focus, Scope};
use crate::ui;

/// On-screen node height (rows) from which nodes become one-row pills.
const PILL_HEIGHT: f64 = 0.8;

/// Braille dot bits by (column, row) within a cell.
const DOTS: [[u8; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];

/// Blend `a` toward `b` by `t` (0 = a, 1 = b).
fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to 0..=255
    let ch = |x: u8, y: u8| -> u8 {
        (f64::from(y) - f64::from(x))
            .mul_add(t, f64::from(x))
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Rgb::new(ch(a.r, b.r), ch(a.g, b.g), ch(a.b, b.b))
}

/// Round to the nearest cell (half up), as `i64`.
#[allow(clippy::cast_possible_truncation)] // screen coordinates are small
fn cell(v: f64) -> i64 {
    (v + 0.5).floor() as i64
}

/// A braille canvas over a viewport; each cell keeps the color of its most
/// important dot.
struct Braille {
    w: i64,
    h: i64,
    bits: Vec<u8>,
    ink: Vec<(u8, Rgb)>,
}

impl Braille {
    fn new(w: u16, h: u16) -> Self {
        let n = usize::from(w) * usize::from(h);
        Self {
            w: i64::from(w),
            h: i64::from(h),
            bits: vec![0; n],
            ink: vec![(0, Rgb::new(0, 0, 0)); n],
        }
    }

    /// Set the dot at sub-cell `(px, py)` (2 per column, 4 per row).
    fn dot(&mut self, px: i64, py: i64, priority: u8, rgb: Rgb) {
        if px < 0 || py < 0 || px >= self.w * 2 || py >= self.h * 4 {
            return;
        }
        let (cx, cy) = (px / 2, py / 4);
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)] // bounds-checked above
        let i = (cy * self.w + cx) as usize;
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)] // 0..2 and 0..4
        let bit = DOTS[(px % 2) as usize][(py % 4) as usize];
        self.bits[i] |= bit;
        if priority >= self.ink[i].0 {
            self.ink[i] = (priority, rgb);
        }
    }

    /// An arrowhead filling cell `(cx, cy)`: three dots tall on the left,
    /// its tip on dot row 1 on the right, so it points along an edge that
    /// arrives on dot row 1 (see `edge_end_y`). Drawn with dots rather than
    /// a `▸` glyph, it shares the edge's grid and lines up with it exactly.
    fn arrow(&mut self, cx: i64, cy: i64, rgb: Rgb) {
        if cx < 0 || cy < 0 || cx >= self.w || cy >= self.h {
            return;
        }
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)] // bounds-checked above
        let i = (cy * self.w + cx) as usize;
        self.bits[i] = DOTS[0][0] | DOTS[0][1] | DOTS[0][2] | DOTS[1][1];
        self.ink[i] = (u8::MAX, rgb);
    }

    /// A straight line in sub-cell coordinates, clipped to the canvas first
    /// so a line mostly off screen costs only its visible part.
    #[allow(clippy::many_single_char_names)] // a, b, w, h: line-clipping geometry
    fn line(&mut self, a: (f64, f64), b: (f64, f64), priority: u8, rgb: Rgb) {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let (mut t0, mut t1) = (0.0_f64, 1.0_f64);
        #[allow(clippy::cast_precision_loss)] // canvas sizes are small
        let (w, h) = ((self.w * 2) as f64, (self.h * 4) as f64);
        // Liang–Barsky against [-1, w+1] × [-1, h+1].
        for (p, q) in [
            (-dx, a.0 + 1.0),
            (dx, w + 1.0 - a.0),
            (-dy, a.1 + 1.0),
            (dy, h + 1.0 - a.1),
        ] {
            if p == 0.0 {
                if q < 0.0 {
                    return;
                }
            } else {
                let r = q / p;
                if p < 0.0 {
                    t0 = t0.max(r);
                } else {
                    t1 = t1.min(r);
                }
            }
        }
        if t0 > t1 {
            return;
        }
        let length = (t1 - t0) * dx.abs().max(dy.abs());
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clipped, small
        let steps = (length * 1.2).ceil().max(1.0) as usize;
        #[allow(clippy::cast_precision_loss)] // steps are screen-sized
        for s in 0..=steps {
            let t = (t1 - t0).mul_add(s as f64 / steps as f64, t0);
            #[allow(clippy::cast_possible_truncation)] // clipped to the canvas
            self.dot(
                dx.mul_add(t, a.0).floor() as i64,
                dy.mul_add(t, a.1).floor() as i64,
                priority,
                rgb,
            );
        }
    }

    /// A cubic Bézier, subdivided until each piece is nearly straight; pieces
    /// whose control hull is off the canvas are dropped early.
    fn bezier(&mut self, p: [(f64, f64); 4], priority: u8, rgb: Rgb, depth: u8) {
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for (x, y) in p {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
        #[allow(clippy::cast_precision_loss)] // canvas sizes are small
        let (w, h) = ((self.w * 2) as f64, (self.h * 4) as f64);
        if x1 < -1.0 || y1 < -1.0 || x0 > w + 1.0 || y0 > h + 1.0 {
            return;
        }
        // Flat when the inner control points sit close to the chord.
        let dist = |c: (f64, f64)| {
            let (vx, vy) = (p[3].0 - p[0].0, p[3].1 - p[0].1);
            let len = vx.hypot(vy).max(1e-9);
            vx.mul_add(c.1 - p[0].1, -(vy * (c.0 - p[0].0))).abs() / len
        };
        if depth >= 14 || dist(p[1]).max(dist(p[2])) < 0.35 {
            self.line(p[0], p[3], priority, rgb);
            return;
        }
        let mid = |a: (f64, f64), b: (f64, f64)| (f64::midpoint(a.0, b.0), f64::midpoint(a.1, b.1));
        // de Casteljau at t = ½.
        let (ab, bc, cd) = (mid(p[0], p[1]), mid(p[1], p[2]), mid(p[2], p[3]));
        let (left, right) = (mid(ab, bc), mid(bc, cd));
        let m = mid(left, right);
        self.bezier([p[0], ab, left, m], priority, rgb, depth + 1);
        self.bezier([m, right, cd, p[3]], priority, rgb, depth + 1);
    }

    fn fill(&mut self, x0: i64, y0: i64, x1: i64, y1: i64, priority: u8, rgb: Rgb) {
        let (x0, x1) = (x0.max(0), x1.min(self.w * 2));
        let (y0, y1) = (y0.max(0), y1.min(self.h * 4));
        for py in y0..y1 {
            for px in x0..x1 {
                self.dot(px, py, priority, rgb);
            }
        }
    }

    fn blit(&self, cx: &mut PaintCx<'_, '_>, origin: (u16, u16)) {
        for y in 0..self.h {
            for x in 0..self.w {
                #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)] // in bounds
                let i = (y * self.w + x) as usize;
                let bits = self.bits[i];
                if bits == 0 {
                    continue;
                }
                let symbol = char::from_u32(0x2800 + u32::from(bits)).unwrap_or(' ');
                #[allow(clippy::cast_possible_truncation)] // within the viewport
                cx.set_cell(
                    i32::from(origin.0) + x as i32,
                    i64::from(origin.1) + y,
                    symbol.encode_utf8(&mut [0; 4]),
                    Style::new().fg(color(self.ink[i].1)),
                );
            }
        }
    }
}

/// Everything a frame needs, computed once.
struct Scene<'a> {
    theme: Theme,
    layout: &'a Layout,
    nodes: &'a [AssetNode],
    view: &'a GraphView,
    /// The node under the pointer.
    hover: Option<usize>,
    selected: Option<usize>,
    upstream: BTreeSet<usize>,
    downstream: BTreeSet<usize>,
    canvas_bg: Rgb,
    card_bg: Rgb,
    /// Status by layout position.
    status: Vec<AssetStatus>,
    /// The multi-selection, by layout position.
    marked: BTreeSet<usize>,
    /// Positions whose health (or, folded, any member's) needs attention.
    unhealthy: BTreeSet<usize>,
    /// Where running assets are in their pulse, 0 (dim) to 1 (bright).
    pulse: f64,
    /// What the pointer tests before the index, in paint order: the node
    /// drawn wider than its box, then any node drawn over that widening
    /// (layout write-back).
    expanded: RefCell<Vec<ExpandedItem>>,
}

impl Scene<'_> {
    fn role(&self, i: usize) -> ItemRole {
        if Some(i) == self.selected {
            ItemRole::Selected
        } else if Some(i) == self.hover {
            ItemRole::Hovered
        } else if self.marked.contains(&i) {
            ItemRole::Marked
        } else if self.upstream.contains(&i) {
            ItemRole::Upstream
        } else if self.downstream.contains(&i) {
            ItemRole::Downstream
        } else {
            ItemRole::Other
        }
    }

    /// Faded when tracing and outside the lineage.
    fn faded(&self, i: usize) -> bool {
        self.view.trace && self.selected.is_some() && self.role(i) == ItemRole::Other
    }

    /// A node's status color; running ones breathe.
    fn status_ink(&self, i: usize) -> Rgb {
        let rgb = status_rgb(&self.theme, self.status[i]);
        if self.status[i] == AssetStatus::Running {
            mix(self.card_bg, rgb, self.pulse.mul_add(0.6, 0.4))
        } else {
            rgb
        }
    }

    /// Whether a node shows its whole name, growing past its box if it
    /// must: the one under the pointer (selected or not).
    fn expands(&self, i: usize) -> bool {
        self.hover == Some(i)
    }

    /// A node's name: the whole key when it expands, else the layout's
    /// label; folded clusters name the cluster and its size.
    fn name(&self, i: usize) -> String {
        if let Some(fold) = self.layout.folds.get(&i) {
            return format!("▣ {} ({})", fold.cluster.name(), fold.members.len());
        }
        if self.expands(i) {
            self.nodes[self.layout.nodes[i].index].asset_key.to_slash()
        } else {
            self.layout.labels[i].clone()
        }
    }

    /// A node's columns `x0..x0 + w`, widened to `needed` when it expands,
    /// kept on the canvas (shifted left at its right edge).
    fn span(&self, i: usize, x0: i32, w: i32, needed: i32) -> (i32, i32) {
        if !self.expands(i) || needed <= w {
            return (x0, w);
        }
        let v = self.view.plane.viewport();
        let (left, right) = (i32::from(v.x), i32::from(v.right()));
        let w = needed.min(right - left);
        (x0.min(right - w).max(left), w)
    }

    /// The screen cells from `from` to `to` (exclusive corners) that are on
    /// the canvas, if any.
    fn on_canvas(&self, from: (i64, i64), to: (i64, i64)) -> Option<Rect> {
        let canvas = self.view.plane.viewport();
        let (left, top) = (
            from.0.max(i64::from(canvas.x)),
            from.1.max(i64::from(canvas.y)),
        );
        let (right, bottom) = (
            to.0.min(i64::from(canvas.right())),
            to.1.min(i64::from(canvas.bottom())),
        );
        match (
            u16::try_from(left),
            u16::try_from(top),
            u16::try_from(right - left),
            u16::try_from(bottom - top),
        ) {
            (Ok(x), Ok(y), Ok(width), Ok(height)) if width > 0 && height > 0 => {
                Some(Rect::new(x, y, width, height))
            }
            _ => None,
        }
    }

    /// Note that node `i` was drawn widened over `from..to`, so the pointer
    /// hits it wherever it is drawn.
    fn note_expanded(&self, i: usize, from: (i64, i64), to: (i64, i64)) {
        if let Some(rect) = self.on_canvas(from, to) {
            self.expanded
                .borrow_mut()
                .push(ExpandedItem::new(item(i), rect));
        }
    }

    /// Note that node `i` was drawn over `from..to` at its own size. When
    /// that covers part of an earlier widened node, the pointer must hit
    /// `i` there, as it is on top; the last expanded item containing a
    /// cell wins.
    fn note_drawn(&self, i: usize, from: (i64, i64), to: (i64, i64)) {
        let Some(rect) = self.on_canvas(from, to) else {
            return;
        };
        let mut expanded = self.expanded.borrow_mut();
        let covers = expanded
            .iter()
            .any(|e| e.id != item(i) && !e.rect.intersection(rect).is_empty());
        if covers {
            expanded.push(ExpandedItem::new(item(i), rect));
        }
    }

    fn fade(&self, rgb: Rgb, faded: bool) -> Rgb {
        if faded {
            mix(rgb, self.canvas_bg, 0.7)
        } else {
            rgb
        }
    }
}

/// Render the graph canvas into `area` (a panel).
#[allow(clippy::too_many_lines)] // write-back, scene, then layered passes
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let focused = matches!(app.focus, Focus::List);
    let scope = match &app.assets.scope {
        Scope::All => String::new(),
        Scope::Location(l) => format!(" · {l}"),
        Scope::Group { location, name } => format!(" · {location}/{name}"),
    };
    let (n_folds, n_edges) = app
        .assets
        .graph
        .layout
        .as_ref()
        .map_or((0, 0), |l| (l.folds.len(), l.edges.len()));
    let n_assets = app.assets.visible.len();
    let folds = if n_folds > 0 {
        format!(" · {n_folds} folded")
    } else {
        String::new()
    };
    let title = Line::from_spans(vec![
        Span::styled(format!("◇ Asset graph{scope}"), theme.title().bg(bg)),
        Span::styled(
            format!("  {n_assets} assets · {n_edges} links{folds}"),
            theme.muted().bg(bg),
        ),
        Span::styled(
            // Laying out in the background, or waiting for typing to pause.
            if app.assets.graph.pending.is_some() || app.assets.graph.sync_at.is_some() {
                format!("  {} laying out…", ui::spinner(app.tick))
            } else {
                String::new()
            },
            theme.accent().bg(bg),
        ),
    ]);
    let inner = ui::panel(cx, area, &theme, Some(&title), focused, bg);
    let canvas = ui::inset(area, 1, 1);
    app.viewport_rows = usize::from(inner.height.max(1));
    if canvas.width < 10 || canvas.height < 4 {
        return;
    }
    let Some(graph) = app.graph().cloned() else {
        placeholder(
            cx,
            inner,
            &theme,
            app.tick,
            app.graph.loading || app.graph.error.is_none(),
            app.graph.error.as_deref(),
            "",
        );
        return;
    };
    let Some(layout) = app.assets.graph.layout.clone() else {
        placeholder(cx, inner, &theme, app.tick, true, None, "");
        return;
    };
    // A layout of an older asset graph (being replaced) can point past this
    // one's assets: never draw it.
    if layout.nodes.iter().any(|n| n.index >= graph.nodes().len())
        || layout
            .folds
            .values()
            .flat_map(|f| f.members.iter())
            .any(|m| *m >= graph.nodes().len())
    {
        placeholder(cx, inner, &theme, app.tick, true, None, "");
        return;
    }
    if layout.nodes.is_empty() {
        placeholder(
            cx,
            inner,
            &theme,
            app.tick,
            false,
            None,
            &app.keymap.key(crate::keymap::Action::Escape).map_or_else(
                || "No assets match".to_owned(),
                |k| format!("No assets match — {k} clears the filter"),
            ),
        );
        return;
    }

    let selected = app
        .selected_asset()
        .and_then(|k| graph.index(k))
        .and_then(|g| layout.position(g));

    // Layout write-back: the canvas size, and the first framing.
    let resized = app.assets.graph.plane.viewport() != canvas;
    // A resize keeps the selection in view only if it was in view: after
    // panning away from it, the camera stays where it was put.
    // (Asked only after a resize, the one time it matters.)
    let selection_shown =
        resized && selected.is_some_and(|s| app.assets.graph.visible_nodes().contains(&s));
    app.assets.graph.plane.set_viewport(canvas);
    // The canvas pans by dragging (a ctrl+drag draws a selection box);
    // nodes, drawn later, take a hand pointer over it.
    super::pointer::grab(
        cx,
        canvas,
        app.assets
            .graph
            .input
            .gesture()
            .is_some_and(|g| !g.modifiers.ctrl && g.item.is_none()),
    );
    if app.assets.graph.needs_framing {
        frame_initial(&mut app.assets.graph, &layout, selected);
    } else if resized
        && selection_shown
        && let Some(s) = selected
    {
        app.assets.graph.reveal(s);
        app.assets.graph.plane.settle();
    }

    let view = &app.assets.graph;
    let hover = view.hover();
    let (upstream, downstream) = selected.map_or_else(Default::default, |s| {
        (layout.reachable(s, true), layout.reachable(s, false))
    });
    let scene = Scene {
        theme,
        layout: &layout,
        nodes: graph.nodes(),
        view,
        hover,
        selected,
        upstream,
        downstream,
        canvas_bg: theme.surface,
        card_bg: theme.raised,
        status: layout
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| {
                layout.folds.get(&i).map_or_else(
                    || app.asset_status(&graph.nodes()[n.index].asset_key),
                    |fold| fold_status(app, graph.nodes(), fold),
                )
            })
            .collect(),
        marked: app
            .assets
            .marked
            .iter()
            .filter_map(|i| layout.position(*i))
            .collect(),
        unhealthy: layout
            .nodes
            .iter()
            .enumerate()
            .filter(|(i, n)| {
                let members = layout
                    .folds
                    .get(i)
                    .map_or_else(|| vec![n.index], |f| f.members.clone());
                members.iter().any(|m| {
                    super::health_mark(app.asset_health(&graph.nodes()[*m].asset_key)).is_some()
                })
            })
            .map(|(i, _)| i)
            .collect(),
        pulse: pulse(app.tick),
        expanded: RefCell::new(Vec::new()),
    };

    let mut overview = None;
    cx.with_child(0, 0, LocalRect::terminal(canvas), |cx| {
        draw_regions(&scene, cx, canvas);
        let mut braille = Braille::new(canvas.width, canvas.height);
        let zoom = view.plane.camera().zoom;
        let o = layout.options;
        let node_h = o.node_height * zoom;
        draw_edges(&scene, &mut braille, canvas, node_h >= PILL_HEIGHT);
        let visible = view.visible_nodes();
        // Dots go on the braille layer under labels; pills and cards on top.
        if node_h < PILL_HEIGHT {
            for i in &visible {
                draw_dot(&scene, &mut braille, canvas, *i);
            }
        } else {
            draw_arrowheads(&scene, &mut braille, canvas);
        }
        braille.blit(cx, (canvas.x, canvas.y));
        if node_h >= PILL_HEIGHT {
            // Paint the selection last so it sits on top.
            let mut order = visible.clone();
            order.sort_by_key(|i| std::cmp::Reverse(scene.role(*i)));
            for i in order {
                if node_h >= 3.0 && o.node_width * zoom >= 10.0 {
                    draw_card(app, &scene, cx, i);
                } else {
                    draw_pill(&scene, cx, i);
                }
            }
        }
        let mut occupancy = Occupancy::new(canvas);
        for i in &visible {
            let n = &layout.nodes[*i];
            let (sx, sy) = view.plane.to_screen(n.x, n.y);
            let (ex, ey) = view
                .plane
                .to_screen(n.x + o.node_width, n.y + o.node_height);
            // Pills are one row, centered.
            let (sy, ey) = if (PILL_HEIGHT..3.0).contains(&node_h) {
                let mid = f64::midpoint(sy, ey).floor();
                (mid, mid + 1.0)
            } else {
                (sy, ey)
            };
            occupancy.block(sx, sy, ex, ey);
        }
        draw_region_labels(&scene, cx, canvas, &mut occupancy);
        if node_h < PILL_HEIGHT {
            draw_labels(&scene, cx, canvas, &visible, &mut occupancy);
        }
        overview = draw_overview(&scene, cx, canvas);
        let _ = ZoomControl::DEFAULT.paint(cx, canvas, zoom, &zoom_styles(&theme));
        // The ctrl+drag selection box.
        view.input
            .paint_box(cx, canvas, Style::new().fg(color(theme.special)));
        draw_marked_chip(app, &scene, cx, canvas, app.assets.marked.len());
        if !view.detail_open {
            draw_chip(app, &scene, cx, canvas);
        }
    });
    let expanded = scene.expanded.take();
    app.assets.graph.overview = overview;
    app.assets.graph.expanded = expanded;
}

/// The opening shot: the whole graph, then glide toward the selection when
/// the graph is too big to read whole; or where the camera was when bdag
/// last quit.
fn frame_initial(view: &mut GraphView, layout: &Layout, selected: Option<usize>) {
    view.needs_framing = false;
    if let Some(camera) = view.saved_camera.take() {
        view.plane.set_camera(camera);
        return;
    }
    let b = layout.bounds;
    let focus = selected.and_then(|s| view.rect(s));
    view.plane.frame_initial(
        WorldBounds::new(b.min_x, b.min_y, b.max_x, b.max_y),
        focus.as_ref(),
        &InitialFraming::DEFAULT,
    );
}

/// The color an edge between two nodes takes, with its draw priority.
fn edge_ink(scene: &Scene<'_>, from: usize, to: usize) -> (u8, Rgb) {
    let t = &scene.theme;
    let sel = scene.selected;
    let hov = scene.hover;
    if sel == Some(to) || (scene.upstream.contains(&from) && scene.upstream.contains(&to)) {
        let direct = sel == Some(to);
        return (if direct { 9 } else { 6 }, mix(t.accent, t.text, 0.1));
    }
    if sel == Some(from) || (scene.downstream.contains(&from) && scene.downstream.contains(&to)) {
        let direct = sel == Some(from);
        return (if direct { 9 } else { 6 }, t.accent2);
    }
    if hov == Some(from) || hov == Some(to) {
        return (5, t.text);
    }
    let base = mix(t.border, t.muted, 0.35);
    let faded = scene.view.trace && sel.is_some();
    // Live state: data flowing into a running asset, and what a failed or
    // unhealthy asset feeds.
    if scene.status[to] == AssetStatus::Running {
        return (
            4,
            scene.fade(mix(base, t.info, scene.pulse.mul_add(0.4, 0.35)), faded),
        );
    }
    if scene.status[from] == AssetStatus::Failed {
        return (3, scene.fade(mix(base, t.error, 0.55), faded));
    }
    if scene.unhealthy.contains(&from) {
        return (2, scene.fade(mix(base, t.warning, 0.45), faded));
    }
    (1, scene.fade(base, faded))
}

/// The text row a node's arrowhead and one-row pill sit on: the row
/// holding its vertical middle.
fn mid_row(scene: &Scene<'_>, node: usize) -> i64 {
    let o = scene.layout.options;
    let n = &scene.layout.nodes[node];
    let (_, sy) = scene.view.plane.to_screen(n.x, n.y + o.node_height / 2.0);
    #[allow(clippy::cast_possible_truncation)] // screen coordinates are small
    let row = sy.floor() as i64;
    row
}

/// Where an edge meets its nodes, in braille dots: dot row 1 of the node's
/// middle text row, the dot row nearest the middle of the `▸` drawn there.
/// Without this an edge ends wherever the exact middle falls within the
/// row (any of its four dot rows), so lines and arrowheads drift apart as
/// the camera moves.
fn edge_end_y(scene: &Scene<'_>, node: usize, canvas: Rect) -> f64 {
    #[allow(clippy::cast_precision_loss)] // screen coordinates are small
    let row = (mid_row(scene, node) - i64::from(canvas.y)) as f64;
    row.mul_add(4.0, 1.5)
}

/// `snap`: end edges on their nodes' arrowhead rows (when arrowheads are
/// drawn).
fn draw_edges(scene: &Scene<'_>, braille: &mut Braille, canvas: Rect, snap: bool) {
    let view = scene.view;
    let (ox, oy) = (f64::from(canvas.x), f64::from(canvas.y));
    let (w, h) = (f64::from(canvas.width), f64::from(canvas.height));
    // Draw low-priority edges first so highlights win shared cells.
    let mut order: Vec<(u8, usize)> = scene
        .layout
        .edges
        .iter()
        .enumerate()
        .map(|(i, e)| (edge_ink(scene, e.from, e.to).0, i))
        .collect();
    order.sort_unstable();
    for (_, ei) in order {
        let edge = &scene.layout.edges[ei];
        if edge.points.len() < 2 {
            continue;
        }
        let mut pts: Vec<(f64, f64)> = edge
            .points
            .iter()
            .map(|(x, y)| {
                let (sx, sy) = view.plane.to_screen(*x, *y);
                ((sx - ox) * 2.0, (sy - oy) * 4.0)
            })
            .collect();
        if snap {
            let last = pts.len() - 1;
            pts[0].1 = edge_end_y(scene, edge.from, canvas);
            pts[last].1 = edge_end_y(scene, edge.to, canvas);
        }
        // Cull edges entirely outside the canvas.
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for (x, y) in &pts {
            x0 = x0.min(*x);
            y0 = y0.min(*y);
            x1 = x1.max(*x);
            y1 = y1.max(*y);
        }
        if x1 < 0.0 || y1 < 0.0 || x0 > w * 2.0 || y0 > h * 4.0 {
            continue;
        }
        let (priority, rgb) = edge_ink(scene, edge.from, edge.to);
        for (s, pair) in pts.windows(2).enumerate() {
            let ((ax, ay), (bx, by)) = (pair[0], pair[1]);
            if s % 2 == 0 {
                // A gap between layers: an S-curve with horizontal ends.
                let dx = (bx - ax) * 0.5;
                braille.bezier(
                    [(ax, ay), (ax + dx, ay), (bx - dx, by), (bx, by)],
                    priority,
                    rgb,
                    0,
                );
            } else {
                // Through a layer column: straight.
                braille.line((ax, ay), (bx, by), priority, rgb);
            }
        }
    }
}

/// Ticks per pulse of a running asset.
const PULSE_TICKS: u64 = 16;

/// The pulse at `tick`: 0 (dim) to 1 (bright), smoothly.
fn pulse(tick: u64) -> f64 {
    #[allow(clippy::cast_precision_loss)] // small numbers
    let phase = (tick % PULSE_TICKS) as f64 / PULSE_TICKS as f64;
    0.5f64.mul_add(-(phase * std::f64::consts::TAU).cos(), 0.5)
}

/// How urgent a status is for a folded cluster's color (lower first).
const fn urgency(status: AssetStatus) -> u8 {
    match status {
        AssetStatus::Failed => 0,
        AssetStatus::Running => 1,
        AssetStatus::Queued => 2,
        AssetStatus::Materialized => 3,
        AssetStatus::Never => 4,
        AssetStatus::Unknown => 5,
    }
}

/// The most urgent status inside a folded cluster.
fn fold_status(app: &App, nodes: &[AssetNode], fold: &bdag_graph::Fold) -> AssetStatus {
    fold.members
        .iter()
        .map(|m| app.asset_status(&nodes[*m].asset_key))
        .min_by_key(|s| urgency(*s))
        .unwrap_or(AssetStatus::Unknown)
}

/// Rows of a folded cluster's card: name and size, status counts, kind.
fn fold_lines(
    app: &App,
    scene: &Scene<'_>,
    i: usize,
    fold: &bdag_graph::Fold,
    width: usize,
    bg: Rgb,
) -> Vec<Line> {
    let t = &scene.theme;
    let faded = scene.faded(i);
    let ink = |rgb: Rgb| Style::new().fg(color(scene.fade(rgb, faded))).bg(color(bg));
    let mut counts: BTreeMap<u8, (AssetStatus, usize)> = BTreeMap::new();
    let mut unhealthy = 0;
    for m in &fold.members {
        let key = &scene.nodes[*m].asset_key;
        let status = app.asset_status(key);
        counts.entry(urgency(status)).or_insert((status, 0)).1 += 1;
        unhealthy += usize::from(super::health_mark(app.asset_health(key)).is_some());
    }
    let size = bdag_client::models::format::plural(fold.members.len(), "asset", "assets");
    let name = fold.cluster.name();
    let name_w = width.saturating_sub(display_width(&size) + 3);
    let mut lines = vec![Line::from_spans(vec![
        Span::styled("▣ ", ink(t.accent)),
        Span::styled(
            ui::pad(&ui::ellipsize(name, name_w), name_w),
            ink(t.text).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {size}"), ink(t.muted)),
    ])];
    let mut spans = Vec::new();
    for &(status, n) in counts.values() {
        let word = match status {
            AssetStatus::Failed => "failed",
            AssetStatus::Running => "running",
            AssetStatus::Queued => "queued",
            AssetStatus::Materialized => "ok",
            AssetStatus::Never => "never",
            AssetStatus::Unknown => continue,
        };
        if !spans.is_empty() {
            spans.push(Span::styled(" · ", ink(t.muted)));
        }
        spans.push(Span::styled(
            format!("{n} {word}"),
            ink(t.tone(asset_dot(status).1)),
        ));
    }
    if unhealthy > 0 {
        if !spans.is_empty() {
            spans.push(Span::styled(" · ", ink(t.muted)));
        }
        spans.push(Span::styled(
            format!("{unhealthy} unhealthy"),
            ink(t.tone(bdag_theme::Tone::Warning)),
        ));
    }
    if spans.is_empty() {
        spans.push(Span::styled("loading status…", ink(t.muted)));
    }
    lines.push(Line::from_spans(spans));
    let kind = match &fold.cluster {
        bdag_graph::Cluster::Location(_) => "code location".to_owned(),
        bdag_graph::Cluster::Group { location, .. } => format!("group in {location}"),
    };
    lines.push(Line::from_spans(vec![Span::styled(
        ui::ellipsize(&kind, width),
        ink(t.muted),
    )]));
    lines
}

/// A node's color by status.
fn status_rgb(theme: &Theme, status: AssetStatus) -> Rgb {
    match status {
        AssetStatus::Unknown => mix(theme.text, theme.surface, 0.45),
        other => theme.tone(asset_dot(other).1),
    }
}

fn status_of(_app: &App, scene: &Scene<'_>, i: usize) -> AssetStatus {
    scene.status[i]
}

fn draw_dot(scene: &Scene<'_>, braille: &mut Braille, canvas: Rect, i: usize) {
    let o = scene.layout.options;
    let n = &scene.layout.nodes[i];
    let view = scene.view;
    let (sx, sy) = view.plane.to_screen(n.x, n.y);
    let (ex, ey) = view
        .plane
        .to_screen(n.x + o.node_width, n.y + o.node_height);
    let (ox, oy) = (f64::from(canvas.x), f64::from(canvas.y));
    #[allow(clippy::cast_possible_truncation)] // screen-sized
    let (px0, py0, px1, py1) = (
        ((sx - ox) * 2.0).floor() as i64,
        ((sy - oy) * 4.0).floor() as i64,
        ((ex - ox) * 2.0).floor() as i64,
        ((ey - oy) * 4.0).floor() as i64,
    );
    let role = scene.role(i);
    let t = &scene.theme;
    let (priority, rgb) = match role {
        ItemRole::Selected => (20, t.accent),
        ItemRole::Hovered => (19, t.text),
        ItemRole::Marked => (18, t.special),
        _ => (12, scene.fade(scene.status_ink(i), scene.faded(i))),
    };
    let (px1, py1) = (px1.max(px0 + 1), py1.max(py0 + 1));
    braille.fill(px0, py0, px1, py1, priority, rgb);
    if role == ItemRole::Selected {
        // A ring so the selection stands out in a dense map.
        for d in [-2, -1, px1 - px0, px1 - px0 + 1] {
            braille.fill(px0 + d, py0 - 1, px0 + d + 1, py1 + 1, priority, rgb);
        }
        braille.fill(px0 - 2, py0 - 2, px1 + 2, py0 - 1, priority, rgb);
        braille.fill(px0 - 2, py1 + 1, px1 + 2, py1 + 2, priority, rgb);
    }
}

fn draw_arrowheads(scene: &Scene<'_>, braille: &mut Braille, canvas: Rect) {
    let o = scene.layout.options;
    for edge in &scene.layout.edges {
        let n = &scene.layout.nodes[edge.to];
        let (sx, _) = scene.view.plane.to_screen(n.x, n.y + o.node_height / 2.0);
        let (_, rgb) = edge_ink(scene, edge.from, edge.to);
        braille.arrow(
            cell(sx) - 1 - i64::from(canvas.x),
            mid_row(scene, edge.to) - i64::from(canvas.y),
            rgb,
        );
    }
}

/// Rows of content for a card, most important first.
#[allow(clippy::too_many_lines)] // a linear stack of optional rows
fn card_lines(app: &App, scene: &Scene<'_>, i: usize, width: usize, bg: Rgb) -> Vec<Line> {
    if let Some(fold) = scene.layout.folds.get(&i) {
        return fold_lines(app, scene, i, fold, width, bg);
    }
    let t = &scene.theme;
    let node = &scene.nodes[scene.layout.nodes[i].index];
    let faded = scene.faded(i);
    let ink = |rgb: Rgb| Style::new().fg(color(scene.fade(rgb, faded))).bg(color(bg));
    let status = status_of(app, scene, i);
    let (dot, tone) = asset_dot(status);
    let mut lines = Vec::new();

    // Name.
    let name = scene.name(i);
    let name = name.as_str();
    let health = health_mark(app.asset_health(&node.asset_key));
    let marks = if node.is_partitioned { " ▦" } else { "" };
    let name_w = width.saturating_sub(2 + display_width(marks) + usize::from(health.is_some()) * 2);
    let check = scene.marked.contains(&i);
    lines.push(Line::from_spans(vec![
        if check {
            Span::styled("✓ ", ink(t.special).add_modifier(Modifier::BOLD))
        } else {
            Span::styled(format!("{dot} "), ink(t.tone(tone)))
        },
        Span::styled(
            ui::pad(&ui::ellipsize(name, name_w), name_w),
            ink(t.text).add_modifier(Modifier::BOLD),
        ),
        Span::styled(marks, ink(t.muted)),
        health.map_or_else(
            || Span::styled("", ink(t.muted)),
            |(mark, tone)| {
                Span::styled(
                    format!(" {mark}"),
                    ink(t.tone(tone)).add_modifier(Modifier::BOLD),
                )
            },
        ),
    ]));

    // Status.
    let latest = app.latest.get(&node.asset_key);
    let when = latest
        .and_then(|l| l.latest_materialization.as_ref())
        .and_then(MaterializationSummary::epoch_secs)
        .map(|s| ago(s, now()));
    let status_text = match status {
        AssetStatus::Running => "running now".to_owned(),
        AssetStatus::Queued => "queued".to_owned(),
        AssetStatus::Failed => {
            when.map_or_else(|| "failed".to_owned(), |w| format!("failed · last ok {w}"))
        }
        AssetStatus::Materialized => {
            format!("materialized {}", when.unwrap_or_default())
        }
        AssetStatus::Never => "never materialized".to_owned(),
        AssetStatus::Unknown => "loading status…".to_owned(),
    };
    lines.push(Line::from_spans(vec![Span::styled(
        ui::ellipsize(&status_text, width),
        ink(if status == AssetStatus::Unknown {
            t.muted
        } else {
            t.tone(tone)
        }),
    )]));
    // What is wrong, when Dagster's health says something is.
    if let Some((problems, (_, tone))) = app
        .asset_health(&node.asset_key)
        .map(bdag_client::models::AssetHealth::problems)
        .filter(|p| !p.is_empty())
        .zip(health)
    {
        lines.push(Line::from_spans(vec![Span::styled(
            ui::ellipsize(&problems.join(" · "), width),
            ink(t.tone(tone)),
        )]));
    }

    // Path and group.
    let path = &node.asset_key.path;
    let prefix = if path.len() > 1 {
        format!("{}/", path[..path.len() - 1].join("/"))
    } else {
        String::new()
    };
    lines.push(Line::from_spans(vec![
        Span::styled(ui::ellipsize_middle(&prefix, width / 2), ink(t.muted)),
        Span::styled(
            ui::ellipsize(
                &format!(
                    "{}{}",
                    if prefix.is_empty() { "" } else { " · " },
                    node.group_name
                ),
                width.saturating_sub(display_width(&prefix).min(width / 2)),
            ),
            ink(t.muted).add_modifier(Modifier::ITALIC),
        ),
    ]));

    if !node.kinds.is_empty() {
        let mut spans = Vec::new();
        let mut used = 0;
        for kind in &node.kinds {
            let w = display_width(kind) + 3;
            if used + w > width {
                break;
            }
            used += w;
            spans.push(Span::styled(
                format!(" {kind} "),
                Style::new()
                    .fg(color(scene.fade(t.text, faded)))
                    .bg(color(mix(bg, t.accent, 0.22))),
            ));
            spans.push(Span::styled(" ", ink(t.muted)));
        }
        lines.push(Line::from_spans(spans));
    }
    if let Some(p) = &node.partition_definition {
        lines.push(Line::from_spans(vec![Span::styled(
            ui::ellipsize(&format!("▦ {}", p.description.trim_end_matches('.')), width),
            ink(t.muted),
        )]));
    }
    if let Some(label) = node
        .automation_condition
        .as_ref()
        .and_then(|a| a.label.clone())
    {
        lines.push(Line::from_spans(vec![Span::styled(
            ui::ellipsize(&format!("⟳ {label}"), width),
            ink(t.muted),
        )]));
    }
    if !node.owners.is_empty() {
        let owners: Vec<String> = node
            .owners
            .iter()
            .map(bdag_client::models::Owner::display)
            .collect();
        lines.push(Line::from_spans(vec![Span::styled(
            ui::ellipsize(&format!("@ {}", owners.join(", ")), width),
            ink(t.muted),
        )]));
    }
    let upstream = scene.layout.incoming[i].len();
    let downstream = scene.layout.outgoing[i].len();
    lines.push(Line::from_spans(vec![Span::styled(
        ui::ellipsize(
            &format!("↑ {upstream} upstream   ↓ {downstream} downstream"),
            width,
        ),
        ink(t.muted),
    )]));
    if let Some(description) = node
        .description
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
    {
        lines.push(Line::default());
        for line in ui::wrap(description, width) {
            lines.push(Line::from_spans(vec![Span::styled(
                line,
                ink(mix(t.text, bg, 0.25)).add_modifier(Modifier::ITALIC),
            )]));
        }
    }
    lines
}

/// A drawn node takes a hand pointer (a click selects it), clipped to the
/// canvas; not while the canvas is being dragged.
fn node_pointer(scene: &Scene<'_>, cx: &mut PaintCx<'_, '_>, from: (i64, i64), to: (i64, i64)) {
    if scene.view.input.is_pressed() {
        return;
    }
    if let Some(rect) = scene.on_canvas(from, to) {
        super::pointer::action(cx, rect);
    }
}

#[allow(clippy::many_single_char_names)] // geometry: x/y/w/h, node, options
fn draw_card(app: &App, scene: &Scene<'_>, cx: &mut PaintCx<'_, '_>, i: usize) {
    let o = scene.layout.options;
    let n = &scene.layout.nodes[i];
    let view = scene.view;
    let t = &scene.theme;
    let (sx, sy) = view.plane.to_screen(n.x, n.y);
    let (ex, ey) = view
        .plane
        .to_screen(n.x + o.node_width, n.y + o.node_height);
    let (x0, y0, x1, y1) = (cell(sx), cell(sy), cell(ex), cell(ey));
    let (w, h) = (x1 - x0, y1 - y0);
    if w < 4 || h < 3 {
        return;
    }
    // An expanding card grows to fit its whole name (with its marks).
    let (x0, x1, w) = {
        #[allow(clippy::cast_possible_truncation)] // screen coordinates
        let (x0i, wi) = (x0 as i32, w as i32);
        let needed = i32::try_from(display_width(&scene.name(i))).unwrap_or(i32::MAX - 12) + 11;
        let (x0w, ww) = scene.span(i, x0i, wi, needed);
        if ww > wi {
            scene.note_expanded(i, (i64::from(x0w), y0), (i64::from(x0w + ww), y1));
        } else {
            scene.note_drawn(i, (i64::from(x0w), y0), (i64::from(x0w + ww), y1));
        }
        (i64::from(x0w), i64::from(x0w + ww), i64::from(ww))
    };
    node_pointer(scene, cx, (x0, y0), (x1, y1));
    let role = scene.role(i);
    let faded = scene.faded(i);
    let status = status_of(app, scene, i);
    let bg = match role {
        ItemRole::Selected => mix(scene.card_bg, t.accent, 0.10),
        ItemRole::Hovered => mix(scene.card_bg, t.text, 0.05),
        ItemRole::Marked => mix(scene.card_bg, t.special, 0.14),
        _ => scene.card_bg,
    };
    let bg = scene.fade(bg, faded);
    let border = match role {
        ItemRole::Selected => t.accent,
        ItemRole::Hovered => t.text,
        ItemRole::Marked => t.special,
        ItemRole::Upstream => mix(t.accent, t.border, 0.45),
        ItemRole::Downstream => mix(t.accent2, t.border, 0.45),
        ItemRole::Other if status == AssetStatus::Running => scene.status_ink(i),
        ItemRole::Other => t.border,
    };
    let border = scene.fade(border, faded);
    #[allow(clippy::cast_possible_truncation)] // screen coordinates
    let (x0i, x1i) = (x0 as i32, x1 as i32);
    let style_bg = Style::new().bg(color(bg));
    for y in y0..y1 {
        for x in x0i..x1i {
            cx.replace_cell(x, y, " ", style_bg);
        }
    }
    let line = Style::new().fg(color(border)).bg(color(bg));
    let heavy = role == ItemRole::Selected;
    // Folded clusters get a double border, so they read as "more inside".
    let (h_, v_, tl, tr, bl, br) = if heavy {
        ("━", "┃", "┏", "┓", "┗", "┛")
    } else if scene.layout.folds.contains_key(&i) {
        ("═", "║", "╔", "╗", "╚", "╝")
    } else {
        ("─", "│", "╭", "╮", "╰", "╯")
    };
    for x in (x0i + 1)..(x1i - 1) {
        cx.set_cell(x, y0, h_, line);
        cx.set_cell(x, y1 - 1, h_, line);
    }
    for y in (y0 + 1)..(y1 - 1) {
        cx.set_cell(x0i, y, v_, line);
        cx.set_cell(x1i - 1, y, v_, line);
    }
    cx.set_cell(x0i, y0, tl, line);
    cx.set_cell(x1i - 1, y0, tr, line);
    cx.set_cell(x0i, y1 - 1, bl, line);
    cx.set_cell(x1i - 1, y1 - 1, br, line);
    // A status stripe down the left edge inside the border.
    let stripe = scene.fade(scene.status_ink(i), faded);
    for y in (y0 + 1)..(y1 - 1) {
        cx.set_cell(
            x0i + 1,
            y,
            "▎",
            Style::new().fg(color(stripe)).bg(color(bg)),
        );
    }
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)] // w ≥ 4
    let inner_w = (w - 5).max(1) as usize;
    let rows = h - 2;
    let lines = card_lines(app, scene, i, inner_w, bg);
    for (r, l) in lines
        .iter()
        .take(usize::try_from(rows).unwrap_or(0))
        .enumerate()
    {
        let y = y0 + 1 + i64::try_from(r).unwrap_or(0);
        #[allow(clippy::cast_possible_truncation)] // screen coordinates
        cx.write_line(
            LocalRect::new(x0i + 3, y, u16::try_from(inner_w).unwrap_or(0), 1),
            l,
        );
    }
}

#[allow(clippy::many_single_char_names)] // geometry: x/y/w, node, options
fn draw_pill(scene: &Scene<'_>, cx: &mut PaintCx<'_, '_>, i: usize) {
    let o = scene.layout.options;
    let n = &scene.layout.nodes[i];
    let view = scene.view;
    let t = &scene.theme;
    let (sx, sy) = view.plane.to_screen(n.x, n.y + o.node_height / 2.0);
    let (ex, _) = view.plane.to_screen(n.x + o.node_width, n.y);
    #[allow(clippy::cast_possible_truncation)] // screen coordinates
    let (x0, x1, y) = (cell(sx) as i32, cell(ex) as i32, sy.floor() as i64);
    let w = (x1 - x0).max(1);
    let role = scene.role(i);
    let faded = scene.faded(i);
    let tone_rgb = scene.status_ink(i);
    let (bg, fg, name_fg) = match role {
        ItemRole::Selected => (t.accent, t.bg, t.bg),
        ItemRole::Hovered => (mix(scene.card_bg, t.text, 0.18), tone_rgb, t.text),
        ItemRole::Marked => (mix(scene.card_bg, t.special, 0.42), t.special, t.text),
        ItemRole::Upstream => (mix(scene.card_bg, t.accent, 0.18), tone_rgb, t.text),
        ItemRole::Downstream => (mix(scene.card_bg, t.accent2, 0.18), tone_rgb, t.text),
        ItemRole::Other => (scene.card_bg, tone_rgb, t.text),
    };
    let (bg, fg, name_fg) = (
        scene.fade(bg, faded),
        scene.fade(fg, faded),
        scene.fade(name_fg, faded),
    );
    if w < 4 {
        node_pointer(scene, cx, (i64::from(x0), y), (i64::from(x0 + w), y + 1));
        scene.note_drawn(i, (i64::from(x0), y), (i64::from(x0 + w), y + 1));
        for x in x0..x0 + w {
            cx.set_cell(x, y, "▬", Style::new().fg(color(fg)));
        }
        return;
    }
    let name = scene.name(i);
    let (x0w, ww) = scene.span(
        i,
        x0,
        w,
        i32::try_from(display_width(&name)).unwrap_or(i32::MAX - 2) + 2,
    );
    if ww > w {
        scene.note_expanded(i, (i64::from(x0w), y), (i64::from(x0w + ww), y + 1));
    } else {
        scene.note_drawn(i, (i64::from(x0w), y), (i64::from(x0w + ww), y + 1));
    }
    let (x0, w) = (x0w, ww);
    // The widened cells select it too, so they take its pointer.
    node_pointer(scene, cx, (i64::from(x0), y), (i64::from(x0 + w), y + 1));
    // A status stripe on the left, the name, and a soft cap on the right.
    let stripe = if role == ItemRole::Selected { t.bg } else { fg };
    cx.replace_cell(x0, y, "▎", Style::new().fg(color(stripe)).bg(color(bg)));
    cx.set_cell(x0 + w - 1, y, "▌", Style::new().fg(color(bg)));
    let text_w = usize::try_from(w - 2).unwrap_or(0);
    let name = name.as_str();
    let mut name_style = Style::new().fg(color(name_fg)).bg(color(bg));
    if role == ItemRole::Selected {
        name_style = name_style.add_modifier(Modifier::BOLD);
    }
    cx.write_line(
        LocalRect::new(x0 + 1, y, u16::try_from(text_w).unwrap_or(0), 1),
        &Line::from_spans(vec![Span::styled(
            ui::pad(&ui::ellipsize(name, text_w), text_w),
            name_style,
        )]),
    );
}

/// Labels beside dots, most important first, never overlapping.
#[allow(clippy::many_single_char_names)] // grid geometry
fn draw_labels(
    scene: &Scene<'_>,
    cx: &mut PaintCx<'_, '_>,
    canvas: Rect,
    visible: &[usize],
    occupancy: &mut Occupancy,
) {
    let o = scene.layout.options;
    let view = scene.view;
    let t = &scene.theme;
    let zoom = view.plane.camera().zoom;
    let mut candidates: Vec<(ItemRole, usize, usize)> = visible
        .iter()
        .map(|i| {
            let degree = scene.layout.incoming[*i].len() + scene.layout.outgoing[*i].len();
            (scene.role(*i), usize::MAX - degree, *i)
        })
        .filter(|(role, _, _)| *role != ItemRole::Other || zoom >= 0.06)
        .collect();
    candidates.sort_unstable();
    let mut placed = 0;
    for (role, _, i) in candidates {
        if placed >= 80 && role == ItemRole::Other {
            break;
        }
        let n = &scene.layout.nodes[i];
        let (sx, _) = view.plane.to_screen(n.x, n.y);
        let (ex, cy) = view
            .plane
            .to_screen(n.x + o.node_width, n.y + o.node_height / 2.0);
        let expands = scene.expands(i);
        let text = if expands {
            ui::ellipsize(&scene.name(i), usize::from(canvas.width.saturating_sub(3)))
        } else {
            ui::ellipsize(&scene.layout.labels[i], 28)
        };
        let len = display_width(&text) + 1;
        #[allow(clippy::cast_possible_truncation)] // screen coordinates
        let (right_of, left_of, ly) = (
            ex.ceil() as i64 - i64::from(canvas.x),
            sx.floor() as i64 - i64::from(canvas.x),
            cy.floor() as i64 - i64::from(canvas.y),
        );
        // The label starts one cell right of the node. The selected and the
        // hovered node's labels always show: over anything in the way, and
        // left of the node (or as far right as fits) at the canvas's edge.
        #[allow(clippy::cast_possible_wrap)] // canvas widths are small
        let (room, len_i) = (i64::from(canvas.width), (len + 1) as i64);
        let lx = if expands && right_of + len_i > room {
            if left_of - len_i >= 0 {
                left_of - len_i
            } else {
                (room - len_i).max(0)
            }
        } else {
            right_of
        };
        let claim = if expands { Claim::Force } else { Claim::Free };
        if !occupancy.claim(lx, ly, len + 1, claim) {
            continue;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // claimed: on canvas
        let (lx, ly) = (lx as usize, ly as usize);
        placed += 1;
        let style = match role {
            ItemRole::Selected => Style::new()
                .fg(color(t.bg))
                .bg(color(t.accent))
                .add_modifier(Modifier::BOLD),
            ItemRole::Hovered => Style::new().fg(color(t.text)).bg(color(scene.card_bg)),
            ItemRole::Marked => Style::new()
                .fg(color(t.special))
                .add_modifier(Modifier::BOLD),
            ItemRole::Upstream | ItemRole::Downstream => Style::new().fg(color(t.text)),
            ItemRole::Other => Style::new().fg(color(scene.fade(t.muted, scene.faded(i)))),
        };
        let (x, y) = (
            canvas.x + u16::try_from(lx).unwrap_or(0),
            canvas.y + u16::try_from(ly).unwrap_or(0),
        );
        ui::put_str(
            cx,
            x,
            y,
            u16::try_from(len + 1).unwrap_or(0),
            &format!(" {text}"),
            style,
        );
    }
}

/// The hue of a code location.
const fn location_hue(theme: &Theme, location: usize) -> Rgb {
    let palette = [
        theme.accent,
        theme.accent2,
        theme.info,
        theme.special,
        theme.success,
        theme.warning,
    ];
    palette[location % palette.len()]
}

/// Zoom from which group lanes and labels appear.
const GROUP_ZOOM: f64 = 0.1;

/// Tinted bands behind code locations (when there are several) and, closer
/// in, behind groups. Spans in neighboring columns are bridged so a region
/// reads as one shape.
fn draw_regions(scene: &Scene<'_>, cx: &mut PaintCx<'_, '_>, canvas: Rect) {
    let view = scene.view;
    let zoom = view.plane.camera().zoom;
    let o = scene.layout.options;
    let locations = scene
        .layout
        .regions
        .iter()
        .filter(|r| r.level == RegionLevel::Location)
        .count();
    let mut group_index = 0usize;
    for region in &scene.layout.regions {
        let (alpha, pad) = match region.level {
            RegionLevel::Location if locations > 1 => (0.07, 1.5),
            RegionLevel::Location => continue,
            RegionLevel::Group => {
                group_index += 1;
                if zoom < GROUP_ZOOM {
                    continue;
                }
                // Neighboring groups alternate so their edges show.
                (
                    if group_index.is_multiple_of(2) {
                        0.11
                    } else {
                        0.16
                    },
                    0.7,
                )
            }
        };
        // Fade group lanes in over a small zoom range.
        let alpha = if region.level == RegionLevel::Group {
            alpha * ((zoom - GROUP_ZOOM) / GROUP_ZOOM).clamp(0.0, 1.0).max(0.35)
        } else {
            alpha
        };
        let hue = location_hue(&scene.theme, region.location);
        let fill_rgb = mix(scene.canvas_bg, hue, alpha);
        let style = Style::new().bg(color(fill_rgb));
        let mut fill = |x0: f64, y0: f64, x1: f64, y1: f64| {
            let (sx0, sy0) = view.plane.to_screen(x0, y0);
            let (sx1, sy1) = view.plane.to_screen(x1, y1);
            let (cx0, cy0, cx1, cy1) = (
                cell(sx0).max(i64::from(canvas.x)),
                cell(sy0).max(i64::from(canvas.y)),
                cell(sx1).min(i64::from(canvas.right())),
                cell(sy1).min(i64::from(canvas.bottom())),
            );
            for y in cy0..cy1 {
                for x in cx0..cx1 {
                    #[allow(clippy::cast_possible_truncation)] // clipped to the canvas
                    cx.set_cell(x as i32, y, " ", style);
                }
            }
        };
        for (k, span) in region.spans.iter().enumerate() {
            fill(
                span.min_x - pad,
                span.min_y - pad,
                span.max_x + pad,
                span.max_y + pad,
            );
            if let Some(next) = region.spans.get(k + 1) {
                let adjacent = next.min_x - span.max_x <= o.layer_gap + 1e-6;
                let (top, bottom) = (span.min_y.max(next.min_y), span.max_y.min(next.max_y));
                if adjacent && top < bottom {
                    fill(span.max_x + pad, top, next.min_x - pad, bottom);
                }
            }
        }
    }
}

/// Region names, like a map: code locations when far out, groups closer in.
fn draw_region_labels(
    scene: &Scene<'_>,
    cx: &mut PaintCx<'_, '_>,
    canvas: Rect,
    occupancy: &mut Occupancy,
) {
    let view = scene.view;
    let zoom = view.plane.camera().zoom;
    let t = &scene.theme;
    let locations = scene
        .layout
        .regions
        .iter()
        .filter(|r| r.level == RegionLevel::Location)
        .count();
    let mut regions: Vec<&Region> = scene
        .layout
        .regions
        .iter()
        .filter(|r| match r.level {
            RegionLevel::Location => locations > 1 && zoom < 0.35,
            RegionLevel::Group => zoom >= GROUP_ZOOM,
        })
        .collect();
    // Locations first, then bigger groups.
    regions.sort_by_key(|r| (r.level, std::cmp::Reverse(r.count)));
    for region in regions {
        let span = match region.level {
            RegionLevel::Location => region.main_span(),
            // Groups label their first column, just above it.
            RegionLevel::Group => region.spans[0],
        };
        let (sx0, sy0) = view.plane.to_screen(span.min_x, span.min_y);
        let (sx1, sy1) = view.plane.to_screen(span.max_x, span.max_y);
        let hue = location_hue(t, region.location);
        let (texts, style, x, y, claim) = match region.level {
            RegionLevel::Location => {
                if sy1 - sy0 < 2.0 {
                    continue;
                }
                let text = format!(" {} ", region.name);
                let width = ui::width_of(&text);
                (
                    vec![text],
                    Style::new()
                        .fg(color(mix(hue, t.text, 0.15)))
                        .bg(color(mix(scene.canvas_bg, hue, 0.22)))
                        .add_modifier(Modifier::BOLD),
                    f64::midpoint(sx0, sx1) - f64::from(width) / 2.0,
                    sy0.max(f64::from(canvas.y)) + 0.5,
                    Claim::OverItems,
                )
            }
            RegionLevel::Group => (
                // The whole name if it fits, else shorter.
                [40, 20, 12]
                    .iter()
                    .map(|w| ui::ellipsize(&region.name, *w))
                    .collect(),
                Style::new()
                    .fg(color(mix(hue, t.muted, 0.35)))
                    .add_modifier(Modifier::ITALIC),
                sx0,
                sy0 - view.plane.camera().zoom.mul_add(0.7, 1.0),
                Claim::Free,
            ),
        };
        #[allow(clippy::cast_possible_truncation)] // screen coordinates
        let (lx, ly) = (
            x.floor() as i64 - i64::from(canvas.x),
            y.floor() as i64 - i64::from(canvas.y),
        );
        let mut texts = texts;
        texts.dedup();
        let Some(text) = texts
            .into_iter()
            .find(|text| occupancy.claim(lx, ly, display_width(text), claim))
        else {
            continue;
        };
        let (px, py) = (
            canvas.x + u16::try_from(lx).unwrap_or(0),
            canvas.y + u16::try_from(ly).unwrap_or(0),
        );
        ui::put_str(cx, px, py, ui::width_of(&text), &text, style);
    }
}

/// The overview of the whole graph with the viewport outlined, when the
/// graph does not fit on screen.
fn draw_overview(
    scene: &Scene<'_>,
    cx: &mut PaintCx<'_, '_>,
    canvas: Rect,
) -> Option<OverviewLayout> {
    let view = scene.view;
    let b = scene.layout.bounds;
    let visible = view.plane.visible_world();
    let overview = OverviewLayout::compute(
        WorldBounds::new(b.min_x, b.min_y, b.max_x, b.max_y),
        visible,
        canvas,
        &OverviewConfig::DEFAULT,
    )?;
    let items = view
        .index
        .iter()
        .map(|(id, rect)| OverviewItem::new(rect, scene.role(node(id)).overview_emphasis()));
    overview.paint(cx, items, visible, &overview_styles(&scene.theme));
    Some(overview)
}

/// The overview's colors.
fn overview_styles(t: &Theme) -> OverviewStyles {
    let bg = color(t.bg);
    OverviewStyles {
        background: Style::new().bg(bg),
        border: Style::new().fg(color(t.border)).bg(bg),
        border_set: BorderSet::ROUNDED,
        item: Style::new().fg(blend(color(t.muted), bg, 0.2)),
        related: Style::new().fg(blend(color(t.text), color(t.accent), 0.4)),
        marked: Style::new().fg(color(t.special)),
        selected: Style::new().fg(color(t.accent)),
        viewport: Style::new().fg(color(t.accent2)),
    }
}

/// The zoom slider's colors.
fn zoom_styles(t: &Theme) -> ZoomControlStyles {
    let on_canvas = |rgb: Rgb| Style::new().fg(color(rgb)).bg(color(t.surface));
    ZoomControlStyles {
        buttons: on_canvas(t.muted),
        filled: Style::new()
            .fg(blend(color(t.accent), color(t.border), 0.35))
            .bg(color(t.surface)),
        knob: on_canvas(t.accent),
        marker: on_canvas(t.border),
        track: on_canvas(t.border),
        label: on_canvas(t.text),
    }
}

/// The selected asset, summarized in the bottom-left corner.
/// The selection's count and its actions, above the cursor's chip.
fn draw_marked_chip(
    app: &App,
    scene: &Scene<'_>,
    cx: &mut PaintCx<'_, '_>,
    canvas: Rect,
    total: usize,
) {
    if total == 0 {
        return;
    }
    let t = &scene.theme;
    let bg = color(t.raised);
    let shown = scene.marked.len();
    let mut spans = vec![
        Span::styled("▌", Style::new().fg(color(t.special)).bg(bg)),
        Span::styled(
            format!("✓ {total} selected"),
            Style::new()
                .fg(color(t.special))
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if shown < total {
        spans.push(Span::styled(
            format!(" ({} hidden by the filter)", total - shown),
            Style::new().fg(color(t.muted)).bg(bg),
        ));
    }
    let actions = [
        (Action::Materialize, "materialize"),
        (Action::ShowMarked, "only these"),
        (Action::Copy, "copy"),
        (Action::Escape, "clear"),
    ];
    for (key, label) in actions
        .iter()
        .filter_map(|(a, label)| app.keymap.key(*a).map(|k| (k, *label)))
    {
        spans.push(Span::styled("  ", Style::new().bg(bg)));
        spans.push(Span::styled(format!(" {key} "), t.key()));
        spans.push(Span::styled(
            format!(" {label}"),
            Style::new().fg(color(t.muted)).bg(bg),
        ));
    }
    spans.push(Span::styled(" ", Style::new().bg(bg)));
    let line = Line::from_spans(spans);
    let w = ui::line_width(&line).min(canvas.width.saturating_sub(2));
    if canvas.height > 3 {
        ui::put(cx, canvas.x + 1, canvas.bottom() - 2, w, &line);
    }
}

fn draw_chip(app: &App, scene: &Scene<'_>, cx: &mut PaintCx<'_, '_>, canvas: Rect) {
    let Some(s) = scene.selected else { return };
    let t = &scene.theme;
    let node = &scene.nodes[scene.layout.nodes[s].index];
    let status = status_of(app, scene, s);
    let (dot, tone) = asset_dot(status);
    let bg = color(t.raised);
    let up = scene.upstream.len();
    let down = scene.downstream.len();
    let fold = scene.layout.folds.get(&s);
    let name = fold.map_or_else(
        || node.asset_key.to_slash(),
        |f| {
            format!(
                "▣ {} · {}",
                f.cluster.name(),
                bdag_client::models::format::plural(f.members.len(), "asset", "assets")
            )
        },
    );
    let line = Line::from_spans(vec![
        Span::styled("▌", Style::new().fg(color(t.accent)).bg(bg)),
        Span::styled(
            format!("{dot} "),
            Style::new().fg(color(t.tone(tone))).bg(bg),
        ),
        Span::styled(
            ui::ellipsize_middle(&name, usize::from(canvas.width / 2)),
            Style::new()
                .fg(color(t.text))
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  ↑{up} ↓{down}  "),
            Style::new().fg(color(t.muted)).bg(bg),
        ),
    ]);
    let mut line = line;
    if let Some(key) = app.keymap.key(Action::GraphDetails) {
        line.spans.push(Span::styled(format!(" {key} "), t.key()));
        line.spans.push(Span::styled(
            if fold.is_some() {
                " unfold "
            } else {
                " details "
            },
            Style::new().fg(color(t.muted)).bg(bg),
        ));
    }
    let w = ui::line_width(&line).min(canvas.width.saturating_sub(30));
    ui::put(cx, canvas.x + 1, canvas.bottom() - 1, w, &line);
}
