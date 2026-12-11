//! The asset graph canvas, drawn as a BMUX plane.
//!
//! The plane ([`Plane`]) draws the canvas: code locations and groups as
//! tinted zones, edges as smooth curves on a braille raster (so they move by
//! sub-cell amounts while the camera glides), each node at the level of
//! detail its on-screen size allows, labels where they do not collide, the
//! overview and the zoom slider. This module is bdag's side of it: what each
//! node says and how it relates to the selection, the edges' colors, the
//! colors (from `bdag_theme`), and the chips drawn over the canvas.
//!
//! Every node's level of detail follows its on-screen size, so zooming is
//! continuous rather than stepped:
//!
//! * **Cards** (≥ 3 rows tall): a rounded box whose content grows with it:
//!   name, status, path and group, kinds, partitions, automation, owners,
//!   then the description ([`card_lines`]).
//! * **Pills** (≥ 1 row): one row with a status mark and as much of the name
//!   as fits.
//! * **Dots** (smaller): filled braille sub-cell rectangles, down to a single
//!   dot, so the whole graph becomes a density map; the most important
//!   labels are placed where they do not collide.
//!
//! A frame asks only for what is near the viewport: the nodes the plane
//! index reports as visible, and the colors of the edges whose bounds
//! (kept with the layout in [`GraphPaint`]) touch it. The plane's buffers
//! are kept in [`GraphPaint`] too and reused frame after frame.
//!
//! [`GraphPaint`]: crate::graph_view::GraphPaint

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use bdag_client::models::format::{ago, now};
use bdag_client::models::{AssetNode, AssetStatus, MaterializationSummary};
use bdag_graph::Layout;
use bdag_theme::{Rgb, Theme, color};
use bmux_tui::chrome::BorderSet;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::{LocalRect, PaintCx};
use bmux_tui::style::{Color, Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui::text_width::display_width;
use bmux_tui_components::plane::{
    CardInterior, ConnectorInk, ConnectorRoute, ConnectorSource, DetailLevel, ExpandedItem,
    ItemBounds, ItemEmphasis, ItemId, ItemRole, OverviewEmphasis, OverviewStyles, Plane, PlaneCues,
    PlaneItem, PlaneItems, PlaneOptions, PlanePalette, PlaneState, PlaneStyles, WorldBounds,
    WorldRect, ZoneConfig, ZoomControlStyles, blend,
};

use super::{asset_dot, health_mark, panel_bg, placeholder};
use crate::graph_view::{Lineage, item, node};
use crate::keymap::Action;
use crate::state::{App, Focus, Scope};
use crate::ui;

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

/// Everything a frame needs, computed once.
struct Scene<'a> {
    app: &'a App,
    theme: Theme,
    layout: &'a Layout,
    nodes: &'a [AssetNode],
    selected: Option<usize>,
    /// The node under the pointer.
    hover: Option<usize>,
    trace: bool,
    /// What is upstream and downstream of the selection.
    lineage: &'a Lineage,
    canvas_bg: Rgb,
    card_bg: Rgb,
    /// Status by layout position.
    status: Vec<AssetStatus>,
    /// The multi-selection, by layout position.
    marked: BTreeSet<usize>,
    /// Whether each position's health (or, folded, any member's) needs
    /// attention.
    unhealthy: Vec<bool>,
    /// Where running assets are in their pulse, 0 (dim) to 1 (bright).
    pulse: f64,
    /// The edges' colors.
    edge_colors: EdgeColors,
}

/// The colors edges take ([`edge_ink`]), worked out once per frame.
struct EdgeColors {
    upstream: Rgb,
    downstream: Rgb,
    hovered: Rgb,
    /// Ordinary, into a running asset, out of a failed one and out of an
    /// unhealthy one: as drawn, then faded.
    base: [Rgb; 2],
    running: [Rgb; 2],
    failed: [Rgb; 2],
    unhealthy: [Rgb; 2],
}

impl EdgeColors {
    fn new(t: &Theme, pulse: f64, fade: impl Fn(Rgb) -> Rgb) -> Self {
        let base = mix(t.border, t.muted, 0.35);
        let both = |rgb: Rgb| [rgb, fade(rgb)];
        Self {
            upstream: mix(t.accent, t.text, 0.1),
            downstream: t.accent2,
            hovered: t.text,
            base: both(base),
            running: both(mix(base, t.info, pulse.mul_add(0.4, 0.35))),
            failed: both(mix(base, t.error, 0.55)),
            unhealthy: both(mix(base, t.warning, 0.45)),
        }
    }
}

impl Scene<'_> {
    fn role(&self, i: usize) -> ItemRole {
        if Some(i) == self.selected {
            ItemRole::Selected
        } else if Some(i) == self.hover {
            ItemRole::Hovered
        } else if self.marked.contains(&i) {
            ItemRole::Marked
        } else if self.lineage.is_upstream(i) {
            ItemRole::Upstream
        } else if self.lineage.is_downstream(i) {
            ItemRole::Downstream
        } else {
            ItemRole::Other
        }
    }

    /// Faded when tracing and outside the lineage.
    fn faded(&self, i: usize) -> bool {
        self.trace && self.selected.is_some() && self.role(i) == ItemRole::Other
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

    /// A folded cluster's name and size.
    fn fold_name(fold: &bdag_graph::Fold) -> String {
        format!("▣ {} ({})", fold.cluster.name(), fold.members.len())
    }

    /// A node's name: the whole key when it expands, else the layout's
    /// label; folded clusters name the cluster and its size.
    fn name(&self, i: usize) -> String {
        if let Some(fold) = self.layout.folds.get(&i) {
            return Self::fold_name(fold);
        }
        if self.expands(i) {
            self.nodes[self.layout.nodes[i].index].asset_key.to_slash()
        } else {
            self.layout.labels[i].clone()
        }
    }

    fn fade(&self, rgb: Rgb, faded: bool) -> Rgb {
        if faded {
            mix(rgb, self.canvas_bg, 0.7)
        } else {
            rgb
        }
    }

    /// A node's box in world coordinates.
    fn bounds(&self, i: usize) -> ItemBounds {
        let o = self.layout.options;
        let n = &self.layout.nodes[i];
        ItemBounds::new(n.x, n.y, o.node_width, o.node_height)
    }
}

/// The nodes as plane items: item ids are layout positions.
impl PlaneItems for Scene<'_> {
    fn item(&self, id: ItemId) -> Option<PlaneItem<'_>> {
        let i = node(id);
        let n = self.layout.nodes.get(i)?;
        let o = self.layout.options;
        let fold = self.layout.folds.get(&i);
        let hovered = self.expands(i);
        let label = self.layout.labels[i].as_str();
        let rect = WorldRect::new(n.x, n.y, o.node_width, o.node_height);
        let mut item = PlaneItem::new(
            id,
            rect,
            fold.map_or(Cow::Borrowed(label), |f| Cow::Owned(Self::fold_name(f))),
        );
        if fold.is_some() {
            // Beside a dot, a folded cluster is just its name.
            item.point_label = Some(Cow::Borrowed(label));
        } else if hovered {
            item.expanded_label = Some(Cow::Owned(self.nodes[n.index].asset_key.to_slash()));
        }
        item.tone = color(self.status_ink(i));
        item.degree = self.layout.incoming[i].len() + self.layout.outgoing[i].len();
        item.emphasis = ItemEmphasis {
            role: self.role(i),
            hovered,
            faded: self.faded(i),
            folded: fold.is_some(),
            tone_border: self.status[i] == AssetStatus::Running,
        };
        Some(item)
    }

    fn card_lines(&self, id: ItemId, interior: &CardInterior) -> Vec<Line> {
        let bg = match interior.background {
            Color::Rgb(r, g, b) => Rgb::new(r, g, b),
            _ => self.card_bg,
        };
        card_lines(self, node(id), usize::from(interior.width), bg)
    }

    fn overview_emphasis(&self, id: ItemId) -> OverviewEmphasis {
        self.role(node(id)).overview_emphasis()
    }
}

/// The layout's edges as plane connectors: routes and bounds kept with the
/// layout, colors asked for only for the edges near the viewport.
struct Edges<'s, 'a> {
    scene: &'s Scene<'a>,
    /// World bounds by edge
    /// ([`GraphPaint::edge_bounds`](crate::graph_view::GraphPaint::edge_bounds)).
    bounds: &'s [WorldBounds],
}

impl ConnectorSource for Edges<'_, '_> {
    fn connector_count(&self) -> usize {
        self.scene.layout.edges.len()
    }

    fn bounds(&self, index: usize) -> WorldBounds {
        self.bounds[index]
    }

    fn route(&self, index: usize) -> ConnectorRoute<'_> {
        let edge = &self.scene.layout.edges[index];
        ConnectorRoute {
            points: &edge.points,
            source: self.scene.bounds(edge.from),
            target: self.scene.bounds(edge.to),
        }
    }

    fn target(&self, index: usize) -> ItemBounds {
        self.scene.bounds(self.scene.layout.edges[index].to)
    }

    fn ink(&self, index: usize) -> ConnectorInk {
        let edge = &self.scene.layout.edges[index];
        let (priority, rgb) = edge_ink(self.scene, edge.from, edge.to);
        ConnectorInk::new(priority, rgb)
    }
}

/// The plane's colors, from the theme.
fn plane_styles(t: &Theme) -> PlaneStyles {
    let canvas = color(t.surface);
    let bg = color(t.bg);
    let fg = |rgb: Rgb| Style::new().fg(color(rgb));
    let on_canvas = |c: Color| Style::new().fg(c).bg(canvas);
    PlaneStyles {
        palette: PlanePalette {
            canvas,
            surface: color(t.raised),
            text: color(t.text),
            muted: color(t.muted),
            border: color(t.border),
            on_selected: bg,
            selected: color(t.accent),
            marked: color(t.special),
            upstream: color(t.accent),
            downstream: color(t.accent2),
            // The hue of each code location.
            zone_hues: [
                color(t.accent),
                color(t.accent2),
                color(t.info),
                color(t.special),
                color(t.success),
                color(t.warning),
            ],
            fade: 0.7,
            cues: PlaneCues::DEFAULT,
        },
        overview: OverviewStyles {
            background: Style::new().bg(bg),
            border: Style::new().fg(color(t.border)).bg(bg),
            border_set: BorderSet::ROUNDED,
            item: Style::new().fg(blend(color(t.muted), bg, 0.2)),
            related: Style::new().fg(blend(color(t.text), color(t.accent), 0.4)),
            marked: fg(t.special),
            selected: fg(t.accent),
            viewport: fg(t.accent2),
        },
        zoom_control: ZoomControlStyles {
            buttons: on_canvas(color(t.muted)),
            filled: on_canvas(blend(color(t.accent), color(t.border), 0.35)),
            knob: on_canvas(color(t.accent)),
            marker: on_canvas(color(t.border)),
            track: on_canvas(color(t.border)),
            label: on_canvas(color(t.text)),
        },
    }
}

/// Whether `level` is drawn as a card (the plane's cards).
const fn is_card(level: DetailLevel) -> bool {
    matches!(
        level,
        DetailLevel::Live | DetailLevel::Reflowed | DetailLevel::Thumbnail
    )
}

/// Round to the nearest cell (half up), as `i64`.
#[allow(clippy::cast_possible_truncation)] // screen coordinates are small
fn cell(v: f64) -> i64 {
    (v + 0.5).floor() as i64
}

/// The cells `from..to` (exclusive corners) inside `canvas`, if any.
fn on_canvas(canvas: Rect, from: (i64, i64), to: (i64, i64)) -> Option<Rect> {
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

/// The cells the plane draws node `i` over when it is not widened, inside
/// the canvas: its card, or its pill's row; none when it is a dot, off
/// screen or too small to draw.
fn drawn_cells(scene: &Scene<'_>, plane: &PlaneState, i: usize) -> Option<Rect> {
    let o = scene.layout.options;
    let n = &scene.layout.nodes[i];
    let rect = WorldRect::new(n.x, n.y, o.node_width, o.node_height);
    if !rect.intersects(&plane.visible_world()) {
        return None;
    }
    let canvas = plane.viewport();
    let zoom = plane.camera().zoom;
    let level = plane.config.detail.level(rect.width, rect.height, zoom);
    if is_card(level) {
        let (sx, sy) = plane.to_screen(n.x, n.y);
        let (ex, ey) = plane.to_screen(n.x + o.node_width, n.y + o.node_height);
        let (x0, y0, x1, y1) = (cell(sx), cell(sy), cell(ex), cell(ey));
        if x1 - x0 < 4 || y1 - y0 < 3 {
            return None;
        }
        on_canvas(canvas, (x0, y0), (x1, y1))
    } else if level == DetailLevel::Label {
        let (sx, sy) = plane.to_screen(n.x, n.y + o.node_height / 2.0);
        let (ex, _) = plane.to_screen(n.x + o.node_width, n.y);
        #[allow(clippy::cast_possible_truncation)] // screen coordinates are small
        let y = sy.floor() as i64;
        let (x0, x1) = (cell(sx), cell(ex));
        on_canvas(canvas, (x0, y), (x0 + (x1 - x0).max(1), y + 1))
    } else {
        None
    }
}

/// What the pointer tests before the index, in paint order: the node drawn
/// wider than its box, then the selection when it is drawn over that
/// widening (it is painted after every other node, so it is on top there).
fn expanded_items(
    scene: &Scene<'_>,
    plane: &PlaneState,
    widened: Option<ExpandedItem>,
) -> Vec<ExpandedItem> {
    let Some(widened) = widened else {
        return Vec::new();
    };
    let mut expanded = vec![widened];
    if let Some(s) = scene.selected.filter(|s| item(*s) != widened.id)
        && let Some(rect) = drawn_cells(scene, plane, s)
        && !widened.rect.intersection(rect).is_empty()
    {
        expanded.push(ExpandedItem::new(item(s), rect));
    }
    expanded
}

/// Render the graph canvas into `area` (a panel).
#[allow(clippy::too_many_lines)] // title, write-back, scene, plane, chips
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

    // Layout write-back (the canvas size and the first framing) happens in
    // the plane's paint, on the camera and buffers taken out of the view
    // for the frame.
    let framing = std::mem::take(&mut app.assets.graph.needs_framing);
    let mut plane = std::mem::take(&mut app.assets.graph.plane);
    let mut paint = std::mem::take(&mut app.assets.graph.paint);
    // Where the camera was when bdag last quit, else the opening shot.
    let saved = if framing {
        app.assets.graph.saved_camera.take()
    } else {
        None
    };
    if let Some(camera) = saved {
        plane.set_camera(camera);
    }
    paint.trace(&layout, selected);
    let view = &app.assets.graph;
    let pulse = pulse(app.tick);
    let scene = Scene {
        app,
        theme,
        layout: &layout,
        nodes: graph.nodes(),
        selected,
        hover: view.hover(),
        trace: view.trace,
        lineage: &paint.lineage,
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
            .map(|(i, n)| {
                let members = layout
                    .folds
                    .get(&i)
                    .map_or_else(|| std::slice::from_ref(&n.index), |f| f.members.as_slice());
                members.iter().any(|m| {
                    super::health_mark(app.asset_health(&graph.nodes()[*m].asset_key)).is_some()
                })
            })
            .collect(),
        pulse,
        edge_colors: EdgeColors::new(&theme, pulse, |rgb| mix(rgb, theme.surface, 0.7)),
    };

    let edges = Edges {
        scene: &scene,
        bounds: &paint.edge_bounds,
    };
    let b = layout.bounds;
    let pressed = view.input.is_pressed();
    let mut canvas_plane = Plane::new(&scene, &view.index, plane_styles(&theme))
        .connector_source(&edges)
        .zones(&paint.zones)
        .options(PlaneOptions {
            zones: ZoneConfig {
                bridge_gap: layout.options.layer_gap,
                ..ZoneConfig::DEFAULT
            },
            ..PlaneOptions::DEFAULT
        })
        .bounds(WorldBounds::new(b.min_x, b.min_y, b.max_x, b.max_y))
        .hit_prefix("bdag.graph")
        // Nodes take a hand pointer, not while the canvas is pressed; the
        // canvas a closed hand while it pans (a ctrl+drag draws a box).
        .dragging(pressed)
        .grabbing(
            view.input
                .gesture()
                .is_some_and(|g| !g.modifiers.ctrl && g.item.is_none()),
        );
    canvas_plane = if framing && saved.is_none() {
        canvas_plane.frame_initially(selected.map(item))
    } else if framing {
        canvas_plane
    } else {
        // A resize keeps the selection in view only if it was in view:
        // after panning away from it, the camera stays where it was put.
        canvas_plane.keep_in_view(selected.map(item))
    };
    let painted = canvas_plane.paint_with_scratch(cx, &mut plane, canvas, &mut paint.scratch);
    let expanded = expanded_items(&scene, &plane, painted.expanded);
    cx.with_child(0, 0, LocalRect::terminal(canvas), |cx| {
        // A widened name selects its node, so its cells take the node's
        // pointer (the plane gives a widened pill's only to its box).
        if let Some(widened) = expanded.first().filter(|_| !pressed) {
            super::pointer::action(cx, widened.rect);
        }
        // The ctrl+drag selection box.
        view.input
            .paint_box(cx, canvas, Style::new().fg(color(theme.special)));
        draw_marked_chip(scene.app, &scene, cx, canvas, scene.app.assets.marked.len());
        if !view.detail_open {
            draw_chip(scene.app, &scene, cx, canvas);
        }
    });
    drop(scene);
    let view = &mut app.assets.graph;
    view.plane = plane;
    view.paint = paint;
    view.overview = painted.overview;
    view.expanded = expanded;
}

/// The color an edge between two nodes takes, with its draw priority.
fn edge_ink(scene: &Scene<'_>, from: usize, to: usize) -> (u8, Rgb) {
    let c = &scene.edge_colors;
    let lineage = scene.lineage;
    let sel = scene.selected;
    let hov = scene.hover;
    if sel == Some(to) || (lineage.is_upstream(from) && lineage.is_upstream(to)) {
        let direct = sel == Some(to);
        return (if direct { 9 } else { 6 }, c.upstream);
    }
    if sel == Some(from) || (lineage.is_downstream(from) && lineage.is_downstream(to)) {
        let direct = sel == Some(from);
        return (if direct { 9 } else { 6 }, c.downstream);
    }
    if hov == Some(from) || hov == Some(to) {
        return (5, c.hovered);
    }
    let faded = usize::from(scene.trace && sel.is_some());
    // Live state: data flowing into a running asset, and what a failed or
    // unhealthy asset feeds.
    if scene.status[to] == AssetStatus::Running {
        return (4, c.running[faded]);
    }
    if scene.status[from] == AssetStatus::Failed {
        return (3, c.failed[faded]);
    }
    if scene.unhealthy[from] {
        return (2, c.unhealthy[faded]);
    }
    (1, c.base[faded])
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
        let status = scene.app.asset_status(key);
        counts.entry(urgency(status)).or_insert((status, 0)).1 += 1;
        unhealthy += usize::from(super::health_mark(scene.app.asset_health(key)).is_some());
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

/// Rows of content for a card, most important first.
#[allow(clippy::too_many_lines)] // a linear stack of optional rows
fn card_lines(scene: &Scene<'_>, i: usize, width: usize, bg: Rgb) -> Vec<Line> {
    let app = scene.app;
    if let Some(fold) = scene.layout.folds.get(&i) {
        return fold_lines(scene, i, fold, width, bg);
    }
    let t = &scene.theme;
    let node = &scene.nodes[scene.layout.nodes[i].index];
    let faded = scene.faded(i);
    let ink = |rgb: Rgb| Style::new().fg(color(scene.fade(rgb, faded))).bg(color(bg));
    let status = scene.status[i];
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
    let status = scene.status[s];
    let (dot, tone) = asset_dot(status);
    let bg = color(t.raised);
    let up = scene.lineage.upstream.len();
    let down = scene.lineage.downstream.len();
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
