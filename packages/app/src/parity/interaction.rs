//! Scripted interactions with the asset graph canvas. Each script drives
//! the app with real events (mouse gestures, keys), redraws after every
//! step as the runtime would, and records the resulting state: the drawn
//! and target camera (x, y, zoom), the selection, marks, folds, focus, the
//! detail pane, trace, hover and the view. The transcript is compared with
//! `snapshots/interaction/<script>.txt`; the facts that matter most are
//! also asserted directly.
//!
//! Camera numbers are written to six decimals: exact enough to catch any
//! real change, loose enough to survive reordered floating-point math.
//! Headless, camera moves arrive at once (no frame timer), so the drawn
//! camera equals the target after every step.

use std::fmt::Write as _;

use bmux_keyboard::{KeyCode, KeyStroke, Modifiers};
use bmux_tui::event::{Event, MouseButton, MouseEventKind};

use super::{
    ALT, CTRL, NONE, SHIFT, check_file, click, drag, empty_cell, frame, graph_app, hit_cell,
    look_at, mouse, position, select,
};
use crate::graph_view::READ_ZOOM;
use crate::state::{App, AssetView, Focus};
use crate::tests::ch;
use bmux_tui_components::plane::PlaneCamera as Camera;

const W: u16 = 160;
const H: u16 = 44;

/// Floating-point slack for direct assertions.
const EPS: f64 = 1e-9;

fn key(code: KeyCode) -> Event {
    Event::Key(KeyStroke {
        key: code,
        modifiers: Modifiers::NONE,
    })
}

fn alt(c: char) -> Event {
    Event::Key(KeyStroke {
        key: KeyCode::Char(c),
        modifiers: Modifiers {
            alt: true,
            ..Modifiers::NONE
        },
    })
}

fn ctrl(c: char) -> Event {
    Event::Key(KeyStroke {
        key: KeyCode::Char(c),
        modifiers: Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        },
    })
}

fn camera_line(c: Camera) -> String {
    format!("x={:.6} y={:.6} zoom={:.6}", c.x, c.y, c.zoom)
}

/// Everything about the canvas a gesture can change.
fn state(app: &App) -> String {
    let v = &app.assets.graph;
    let graph = app.graph();
    let key_of = |pos: Option<usize>| {
        pos.and_then(|p| {
            let layout = v.layout.as_ref()?;
            let index = layout.nodes.get(p)?.index;
            Some(graph?.nodes()[index].asset_key.to_slash())
        })
        .unwrap_or_else(|| "-".to_owned())
    };
    let mut marked = app.marked_keys();
    marked.sort();
    let folded: Vec<String> = v.folded.iter().map(|c| format!("{c:?}")).collect();
    let mut out = String::new();
    let _ = writeln!(out, "  camera   {}", camera_line(v.plane.camera()));
    let _ = writeln!(out, "  target   {}", camera_line(v.plane.target()));
    let _ = writeln!(
        out,
        "  selected {}  (row {})",
        app.selected_asset()
            .map_or_else(|| "-".to_owned(), bdag_client::models::AssetKey::to_slash),
        app.assets.rows.selected
    );
    let _ = writeln!(out, "  marked   [{}]", marked.join(", "));
    let _ = writeln!(out, "  folded   [{}]", folded.join(", "));
    let _ = writeln!(
        out,
        "  view {:?} · focus {:?} · detail_open {} · trace {} · deselected {}",
        app.assets.view, app.focus, v.detail_open, v.trace, v.deselected
    );
    let _ = writeln!(
        out,
        "  hover {} · layout nodes {} · viewport {:?} · minimap {:?}",
        key_of(v.hover()),
        v.layout.as_ref().map_or(0, |l| l.nodes.len()),
        (
            v.plane.viewport().x,
            v.plane.viewport().y,
            v.plane.viewport().width,
            v.plane.viewport().height
        ),
        v.minimap().map(|r| (r.x, r.y, r.width, r.height)),
    );
    out
}

/// A script: steps and their recorded state.
struct Script {
    name: &'static str,
    app: App,
    out: String,
}

impl Script {
    fn new(name: &'static str, app: App) -> Self {
        let mut script = Self {
            name,
            app,
            out: String::new(),
        };
        script.step("start");
        script
    }

    /// Redraw, then record the state after `what`.
    fn step(&mut self, what: &str) {
        let _ = frame(&mut self.app, W, H);
        let _ = writeln!(self.out, "## {what}\n{}", state(&self.app));
    }

    fn event(&mut self, what: &str, event: &Event) {
        let _ = self.app.on_event(event);
        self.step(what);
    }

    fn selected(&self) -> Option<String> {
        self.app
            .selected_asset()
            .map(bdag_client::models::AssetKey::to_slash)
    }

    fn marked(&self) -> Vec<String> {
        let mut keys = self.app.marked_keys();
        keys.sort();
        keys
    }

    const fn camera(&self) -> Camera {
        self.app.assets.graph.plane.camera()
    }

    fn finish(self) {
        check_file("interaction", self.name, &self.out);
    }
}

/// The canvas with nothing selected, looking at `key` at `zoom`.
fn start(key: &str, zoom: f64) -> App {
    let mut app = graph_app(W, H);
    let _ = app.graph_deselect();
    look_at(&mut app, key, zoom, (0.0, 0.0));
    let _ = frame(&mut app, W, H);
    app
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < EPS
}

#[test]
fn clicks_select_open_and_clear() {
    let mut s = Script::new("clicks", start("gold/revenue", 0.4));
    let at = hit_cell(&s.app, "gold/orders_global");
    let camera = s.camera();
    click(&mut s.app, at, NONE);
    s.step("click selects");
    assert_eq!(s.selected().as_deref(), Some("gold/orders_global"));
    assert!(!s.app.assets.graph.detail_open);
    assert_eq!(s.app.focus, Focus::List);
    assert_eq!(s.camera(), camera, "a node on screen is not panned to");
    click(&mut s.app, at, NONE);
    s.step("click on the selection opens the detail");
    assert!(s.app.assets.graph.detail_open);
    assert_eq!(s.app.focus, Focus::Detail);
    let empty = empty_cell(&s.app);
    click(&mut s.app, empty, NONE);
    s.step("click on empty canvas clears everything");
    assert_eq!(s.selected(), None);
    assert!(s.app.assets.graph.deselected && !s.app.assets.graph.detail_open);
    assert_eq!(s.app.focus, Focus::List);
    // A double click on another node: selected, then its detail opens.
    let at = hit_cell(&s.app, "silver/us/orders");
    click(&mut s.app, at, NONE);
    click(&mut s.app, at, NONE);
    s.step("double click selects and opens");
    assert_eq!(s.selected().as_deref(), Some("silver/us/orders"));
    assert!(s.app.assets.graph.detail_open);
    s.finish();
}

#[test]
fn modified_clicks_build_a_multi_selection() {
    let mut s = Script::new("modified_clicks", start("gold/revenue", 0.3));
    let revenue = hit_cell(&s.app, "gold/revenue");
    click(&mut s.app, revenue, CTRL);
    s.step("ctrl+click marks");
    assert_eq!(s.marked(), ["gold/revenue"]);
    let orders = hit_cell(&s.app, "gold/orders_global");
    click(&mut s.app, orders, CTRL);
    s.step("ctrl+click marks another");
    assert_eq!(s.marked(), ["gold/orders_global", "gold/revenue"]);
    click(&mut s.app, orders, CTRL);
    s.step("ctrl+click again unmarks");
    assert_eq!(s.marked(), ["gold/revenue"]);
    let raw = hit_cell(&s.app, "silver/eu/orders");
    click(&mut s.app, raw, ALT);
    s.step("alt+click marks the paths from the anchor");
    assert_eq!(
        s.marked(),
        ["gold/orders_global", "gold/revenue", "silver/eu/orders"]
    );
    let board = hit_cell(&s.app, "reports/board_pack");
    click(&mut s.app, board, NONE);
    s.step("a plain click selects one and clears the marks");
    assert_eq!(s.marked(), Vec::<String>::new());
    assert_eq!(s.selected().as_deref(), Some("reports/board_pack"));
    s.finish();
}

#[test]
fn ctrl_drag_box_selects_without_panning() {
    let mut s = Script::new("box_select", start("gold/orders_global", 0.4));
    let camera = s.camera();
    let (x, y) = hit_cell(&s.app, "gold/orders_global");
    let _ = s.app.on_event(&mouse(
        MouseEventKind::Down(MouseButton::Left),
        x - 18,
        y - 4,
        CTRL,
    ));
    s.event(
        "ctrl+drag draws a box",
        &mouse(MouseEventKind::Drag(MouseButton::Left), x + 18, y + 4, CTRL),
    );
    assert!(s.app.assets.graph.input.box_rect().is_some());
    s.event(
        "release toggles what it covers",
        &mouse(MouseEventKind::Up(MouseButton::Left), x + 18, y + 4, CTRL),
    );
    assert!(s.app.assets.graph.input.box_rect().is_none());
    assert!(s.marked().contains(&"gold/orders_global".to_owned()));
    assert_eq!(s.camera(), camera, "a box never pans");
    // The same box again toggles them back.
    drag(&mut s.app, (x - 18, y - 4), (x + 18, y + 4), CTRL);
    s.step("the same box again unmarks");
    assert_eq!(s.marked(), Vec::<String>::new());
    s.finish();
}

#[test]
fn dragging_pans_and_keeps_the_selection() {
    let mut app = start("gold/revenue", 0.5);
    select(&mut app, "gold/revenue");
    let mut s = Script::new("drag_pan", app);
    let zoom = s.camera().zoom;
    let before = s.camera();
    let (x, y) = empty_cell(&s.app);
    drag(&mut s.app, (x, y), (x + 10, y + 5), NONE);
    s.step("drag on empty canvas pans");
    let after = s.camera();
    assert!(close(after.x, 10.0f64.mul_add(-1.0 / zoom, before.x)));
    assert!(close(after.y, 5.0f64.mul_add(-1.0 / zoom, before.y)));
    assert_eq!(s.app.assets.graph.plane.target(), after);
    assert_eq!(
        s.selected().as_deref(),
        Some("gold/revenue"),
        "a drag is not a click"
    );
    // Dragging from a node pans too and selects nothing.
    let (x, y) = hit_cell(&s.app, "gold/orders_global");
    drag(&mut s.app, (x, y), (x - 7, y - 3), NONE);
    s.step("drag starting on a node pans");
    assert!(close(s.camera().x, 7.0f64.mul_add(1.0 / zoom, after.x)));
    assert_eq!(s.selected().as_deref(), Some("gold/revenue"));
    // The middle button pans as well.
    let (x, y) = empty_cell(&s.app);
    let _ = s.app.on_event(&mouse(
        MouseEventKind::Down(MouseButton::Middle),
        x,
        y,
        NONE,
    ));
    let _ = s.app.on_event(&mouse(
        MouseEventKind::Drag(MouseButton::Middle),
        x + 4,
        y,
        NONE,
    ));
    let _ = s.app.on_event(&mouse(
        MouseEventKind::Up(MouseButton::Middle),
        x + 4,
        y,
        NONE,
    ));
    s.step("middle drag pans");
    s.finish();
}

#[test]
fn the_wheel_zooms_around_the_pointer_and_shift_pans() {
    let mut s = Script::new("wheel", start("gold/revenue", 0.5));
    let at = (100u16, 12u16);
    let point = (f64::from(at.0) + 0.5, f64::from(at.1) + 0.5);
    let world = s.app.assets.graph.plane.to_world(point.0, point.1);
    let zoom = s.camera().zoom;
    s.event(
        "wheel up zooms in around the pointer",
        &mouse(MouseEventKind::ScrollUp, at.0, at.1, NONE),
    );
    assert!(close(s.camera().zoom, zoom * 1.1));
    let now = s.app.assets.graph.plane.to_world(point.0, point.1);
    assert!(close(now.0, world.0) && close(now.1, world.1));
    s.event(
        "wheel down zooms back out",
        &mouse(MouseEventKind::ScrollDown, at.0, at.1, NONE),
    );
    assert!(close(s.camera().zoom, zoom));
    let now = s.app.assets.graph.plane.to_world(point.0, point.1);
    assert!(close(now.0, world.0) && close(now.1, world.1));
    let before = s.camera();
    s.event(
        "shift+wheel up pans left",
        &mouse(MouseEventKind::ScrollUp, at.0, at.1, SHIFT),
    );
    assert!(close(s.camera().x, 8.0f64.mul_add(-1.0 / zoom, before.x)));
    assert!(close(s.camera().zoom, zoom));
    s.event(
        "shift+wheel down pans right",
        &mouse(MouseEventKind::ScrollDown, at.0, at.1, SHIFT),
    );
    assert!(close(s.camera().x, before.x));
    s.event(
        "wheel left pans left",
        &mouse(MouseEventKind::ScrollLeft, at.0, at.1, NONE),
    );
    assert!(close(s.camera().x, 6.0f64.mul_add(-1.0 / zoom, before.x)));
    s.event(
        "wheel right pans right",
        &mouse(MouseEventKind::ScrollRight, at.0, at.1, NONE),
    );
    // Many notches stop at the zoom limits.
    for _ in 0..80 {
        let _ = s
            .app
            .on_event(&mouse(MouseEventKind::ScrollUp, at.0, at.1, NONE));
    }
    s.step("wheel up to the closest zoom");
    assert!(close(
        s.camera().zoom,
        bmux_tui_components::plane::ZoomLimits::DEFAULT.max
    ));
    for _ in 0..120 {
        let _ = s
            .app
            .on_event(&mouse(MouseEventKind::ScrollDown, at.0, at.1, NONE));
    }
    s.step("wheel down to the farthest zoom");
    assert!(close(
        s.camera().zoom,
        bmux_tui_components::plane::ZoomLimits::DEFAULT.min
    ));
    s.finish();
}

#[test]
fn keys_pan_zoom_and_move() {
    let mut app = start("silver/us/orders", 0.5);
    select(&mut app, "silver/us/orders");
    look_at(&mut app, "silver/us/orders", 0.5, (0.0, 0.0));
    let mut s = Script::new("keys", app);
    let (vw, vh) = (
        f64::from(s.app.assets.graph.plane.viewport().width),
        f64::from(s.app.assets.graph.plane.viewport().height),
    );
    let before = s.camera();
    s.event("shift+h pans left a third", &ch('H'));
    assert!(close(
        s.camera().x,
        (vw / 3.0).mul_add(-1.0 / 0.5, before.x)
    ));
    s.event("shift+l pans back", &ch('L'));
    assert!(close(s.camera().x, before.x));
    s.event("shift+k pans up half", &ch('K'));
    assert!(close(
        s.camera().y,
        (vh / 2.0).mul_add(-1.0 / 0.5, before.y)
    ));
    s.event("shift+j pans back", &ch('J'));
    assert!(close(s.camera().y, before.y));
    let sel = s.app.graph_selection_point().unwrap();
    s.event("+ zooms in around the selection", &ch('+'));
    assert!(close(s.camera().zoom, 0.5 * 1.6));
    assert_eq!(
        s.app.graph_selection_point(),
        Some(sel),
        "the selection stays put"
    );
    s.event("- zooms back out", &ch('-'));
    assert!(close(s.camera().zoom, 0.5));
    for (what, c) in [
        ("l moves right (downstream)", 'l'),
        ("j moves down", 'j'),
        ("h moves left (upstream)", 'h'),
        ("k moves up", 'k'),
        ("k moves up again", 'k'),
    ] {
        s.event(what, &ch(c));
    }
    s.event("arrow right moves right", &key(KeyCode::Right));
    s.event("arrow down moves down", &key(KeyCode::Down));
    s.event("arrow left moves left", &key(KeyCode::Left));
    s.event("arrow up moves up", &key(KeyCode::Up));
    // With nothing selected, a move starts nearest the middle.
    let _ = s.app.graph_deselect();
    s.step("deselected");
    s.event("l with nothing selected picks the middle", &ch('l'));
    assert!(s.selected().is_some());
    s.finish();
}

#[test]
fn the_minimap_jumps_and_drags() {
    let mut app = start("bronze/eu/orders_raw", 0.6);
    select(&mut app, "bronze/eu/orders_raw");
    look_at(&mut app, "bronze/eu/orders_raw", 0.6, (0.0, 0.0));
    let mut s = Script::new("minimap", app);
    let r = s.app.assets.graph.minimap().expect("a minimap");
    let bounds = s.app.assets.graph.layout.as_ref().unwrap().bounds;
    let inner = (r.x + 1, r.y + 1, r.width - 2, r.height - 2);
    let at = (inner.0 + inner.2 * 3 / 4, inner.1 + inner.3 / 2);
    let _ = s.app.on_event(&mouse(
        MouseEventKind::Down(MouseButton::Left),
        at.0,
        at.1,
        NONE,
    ));
    s.step("pressing the minimap centers there");
    let fx = (f64::from(at.0) + 0.5 - f64::from(inner.0)) / f64::from(inner.2);
    let fy = (f64::from(at.1) + 0.5 - f64::from(inner.1)) / f64::from(inner.3);
    assert!(close(
        s.camera().x,
        bounds.width().mul_add(fx, bounds.min_x)
    ));
    assert!(close(
        s.camera().y,
        bounds.height().mul_add(fy, bounds.min_y)
    ));
    assert!(close(s.camera().zoom, 0.6), "the zoom stays");
    s.event(
        "dragging across it follows",
        &mouse(
            MouseEventKind::Drag(MouseButton::Left),
            inner.0 + 1,
            inner.1 + 1,
            NONE,
        ),
    );
    s.event(
        "dragging past its edge clamps",
        &mouse(
            MouseEventKind::Drag(MouseButton::Left),
            inner.0.saturating_sub(5),
            inner.1 + inner.3 + 3,
            NONE,
        ),
    );
    assert!(close(s.camera().x, bounds.min_x));
    assert!(close(s.camera().y, bounds.max_y));
    s.event(
        "release",
        &mouse(
            MouseEventKind::Up(MouseButton::Left),
            inner.0.saturating_sub(5),
            inner.1 + inner.3 + 3,
            NONE,
        ),
    );
    assert_eq!(
        s.selected().as_deref(),
        Some("bronze/eu/orders_raw"),
        "the minimap never selects"
    );
    s.finish();
}

#[test]
fn focus_fit_lineage_and_trace() {
    let mut app = start("gold/revenue", 0.3);
    select(&mut app, "gold/revenue");
    let mut s = Script::new("camera_keys", app);
    s.event(". focuses at reading zoom", &ch('.'));
    let center = s
        .app
        .assets
        .graph
        .layout
        .as_ref()
        .unwrap()
        .center(position(&s.app, "gold/revenue"));
    assert!(close(s.camera().x, center.0) && close(s.camera().y, center.1));
    assert!(close(s.camera().zoom, READ_ZOOM));
    s.event(". again for full detail", &ch('.'));
    assert!(close(s.camera().zoom, 2.2));
    s.event("0 fits everything", &ch('0'));
    let b = s.app.assets.graph.layout.as_ref().unwrap().bounds;
    assert!(close(s.camera().x, f64::midpoint(b.min_x, b.max_x)));
    s.event("shift+f fits the lineage", &ch('F'));
    s.event("t traces", &ch('t'));
    assert!(s.app.assets.graph.trace);
    s.event("t again stops", &ch('t'));
    assert!(!s.app.assets.graph.trace);
    s.event("t traces again", &ch('t'));
    // Clearing the selection ends the trace.
    let empty = empty_cell(&s.app);
    click(&mut s.app, empty, NONE);
    s.step("clearing the selection ends the trace");
    assert!(!s.app.assets.graph.trace);
    s.event(". with nothing selected fits everything", &ch('.'));
    let fitted = s.camera();
    assert!(close(fitted.x, f64::midpoint(b.min_x, b.max_x)));
    look_at(&mut s.app, "gold/revenue", 0.3, (0.0, 0.0));
    s.step("look again");
    for key in ["gold/orders_global", "silver/us/orders"] {
        let at = hit_cell(&s.app, key);
        click(&mut s.app, at, CTRL);
    }
    s.step("two marked, nothing selected");
    assert_eq!(s.selected(), None);
    s.event(". fits the marked assets", &ch('.'));
    assert_ne!(s.camera(), fitted);
    s.event("shift+f with nothing selected does nothing", &ch('F'));
    s.finish();
}

#[test]
fn folds_and_unfolds() {
    let mut app = start("silver/us/payments", 0.4);
    select(&mut app, "silver/us/payments");
    let mut s = Script::new("folds", app);
    let all = s.app.assets.graph.layout.as_ref().unwrap().nodes.len();
    s.event("z folds the group", &ch('z'));
    assert_eq!(s.app.assets.graph.folded.len(), 1);
    assert_eq!(
        s.app.assets.graph.layout.as_ref().unwrap().nodes.len(),
        all - 4
    );
    s.event("z again unfolds it", &ch('z'));
    assert!(s.app.assets.graph.folded.is_empty());
    s.event("alt+z folds the location", &alt('z'));
    assert!(matches!(
        s.app.assets.graph.folded.first(),
        Some(bdag_graph::Cluster::Location(_))
    ));
    s.event("alt+z again unfolds it", &alt('z'));
    assert!(s.app.assets.graph.folded.is_empty());
    s.event("z folds the group again", &ch('z'));
    s.event("enter on a fold unfolds it", &key(KeyCode::Enter));
    assert!(s.app.assets.graph.folded.is_empty());
    assert!(!s.app.assets.graph.detail_open);
    s.event("z folds once more", &ch('z'));
    let at = hit_cell(&s.app, "silver/us/payments");
    click(&mut s.app, at, NONE);
    s.step("clicking the selected fold opens it");
    assert!(s.app.assets.graph.folded.is_empty());
    s.event("shift+z folds every group", &ch('Z'));
    assert!(s.app.assets.graph.folded.len() > 1);
    s.event("shift+z again unfolds everything", &ch('Z'));
    assert!(s.app.assets.graph.folded.is_empty());
    s.finish();
}

#[test]
fn find_flies_to_an_asset_and_unfolds_it() {
    let mut app = start("gold/revenue", 0.4);
    select(&mut app, "gold/revenue");
    let mut s = Script::new("find", app);
    s.event("shift+z folds every group", &ch('Z'));
    let groups = s.app.assets.graph.folded.len();
    s.event("ctrl+f opens find", &ctrl('f'));
    assert!(s.app.modal.is_some());
    for c in "apacinvoicesraw".chars() {
        let _ = s.app.on_event(&ch(c));
    }
    s.step("typed");
    s.event("enter goes there", &key(KeyCode::Enter));
    assert!(s.app.modal.is_none());
    assert_eq!(s.selected().as_deref(), Some("bronze/apac/invoices_raw"));
    assert_eq!(s.app.assets.graph.folded.len(), groups - 1);
    s.event("ctrl+f again", &ctrl('f'));
    for c in "boardpack".chars() {
        let _ = s.app.on_event(&ch(c));
    }
    s.event("enter goes to another", &key(KeyCode::Enter));
    assert_eq!(s.selected().as_deref(), Some("reports/board_pack"));
    s.finish();
}

#[test]
fn the_camera_survives_the_list_and_a_relaunch() {
    let mut app = start("gold/revenue", 0.45);
    select(&mut app, "gold/revenue");
    look_at(&mut app, "gold/revenue", 0.45, (3.0, -2.0));
    let mut s = Script::new("camera_restore", app);
    let camera = s.camera();
    s.event("shift+v shows the list", &ch('V'));
    assert_eq!(s.app.assets.view, AssetView::List);
    s.event("shift+v back to the graph", &ch('V'));
    assert_eq!(s.app.assets.view, AssetView::Graph);
    assert_eq!(s.camera(), camera, "the camera stays where it was");
    // Picking another asset in the list moves only enough to show it.
    s.event("to the list again", &ch('V'));
    for _ in 0..3 {
        let _ = s.app.on_event(&key(KeyCode::Down));
    }
    s.step("moved in the list");
    let picked = s.selected();
    s.event("back to the graph, revealing the new pick", &ch('V'));
    assert_eq!(s.selected(), picked);
    s.finish();

    // Quit and come back: the camera is where it was left.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.toml");
    let with_state = || {
        let mut launch = crate::tests::launch("staging");
        launch.panes = Some(crate::panes::Panes::new(
            crate::panes::SavedPanes::default(),
            Some(path.clone()),
        ));
        let mut app = App::new(launch);
        app.client = None;
        let _ = app.on_message(crate::msg::Msg::Graph(Ok(crate::tests::big_graph_nodes())));
        app
    };
    let mut first = with_state();
    let _ = first.on_event(&ch('V'));
    let _ = frame(&mut first, W, H);
    select(&mut first, "silver/eu/payments");
    look_at(&mut first, "silver/eu/payments", 0.37, (5.0, 1.0));
    let _ = frame(&mut first, W, H);
    let left = first.assets.graph.plane.target();
    assert!(first.on_event(&ch('q')).is_none(), "q quits, saving first");
    let mut second = with_state();
    let _ = frame(&mut second, W, H);
    assert_eq!(second.assets.view, AssetView::Graph);
    assert_eq!(
        second.assets.graph.plane.camera(),
        left,
        "the camera comes back"
    );
    assert_eq!(
        second
            .selected_asset()
            .map(bdag_client::models::AssetKey::to_slash)
            .as_deref(),
        Some("silver/eu/payments")
    );
    let mut s = Script::new("camera_relaunch", second);
    s.event("shift+v leaves", &ch('V'));
    s.event("shift+v returns", &ch('V'));
    assert_eq!(s.camera(), left);
    s.finish();
}
