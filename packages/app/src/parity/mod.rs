//! The graph view's parity baseline: what the asset graph canvas draws
//! (every cell's symbol *and* style) and how it responds (camera,
//! selection, marks, folds, focus, detail pane) are recorded in committed
//! files, so a rewrite of the canvas can prove it changes nothing.
//!
//! * [`styled`]: styled frame snapshots (`snapshots/styled/*.txt`).
//! * [`interaction`]: scripted gestures and keys, each step's resulting
//!   state recorded in a transcript (`snapshots/interaction/*.txt`) and the
//!   important facts asserted directly.
//!
//! Layout snapshots live with the layout (`bdag_graph`'s
//! `tests/layout_snapshots.rs`), and the performance baseline in
//! `tests/graph_perf.rs`.
//!
//! After an intended change, run with `BDAG_UPDATE_SNAPSHOTS=1` to rewrite
//! the files, and review the diff.

mod interaction;
mod styled;

use std::fmt::Write as _;
use std::path::PathBuf;

use bdag_assistant_models::Target;
use bdag_client::models::{AssetKey, AssetLatestInfo};
use bmux_tui::buffer::Buffer;
use bmux_tui::event::{Event, MouseButton, MouseEvent, MouseEventKind, MouseModifiers};
use bmux_tui::geometry::{Point, Rect};
use bmux_tui::style::{Color, Modifier, Style};
use serde_json::json;

use crate::msg::Msg;
use crate::state::App;
use crate::tests::{app_with_big_graph, ch};

/// Compare `text` with the committed `snapshots/<dir>/<name>.txt`, or
/// rewrite it when `BDAG_UPDATE_SNAPSHOTS` is set.
pub fn check_file(dir: &str, name: &str, text: &str) {
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("snapshots")
        .join(dir)
        .join(format!("{name}.txt"));
    if std::env::var_os("BDAG_UPDATE_SNAPSHOTS").is_some() {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&file).unwrap_or_else(|_| {
        panic!(
            "no snapshot {}: run with BDAG_UPDATE_SNAPSHOTS=1 to create it\n{text}",
            file.display()
        )
    });
    if expected != text {
        let (old, new): (Vec<&str>, Vec<&str>) =
            (expected.lines().collect(), text.lines().collect());
        let mut diff: Vec<String> = (0..old.len().max(new.len()))
            .filter(|i| old.get(*i) != new.get(*i))
            .take(8)
            .map(|i| {
                format!(
                    "line {}:\n  - {}\n  + {}",
                    i + 1,
                    old.get(i).unwrap_or(&"<none>"),
                    new.get(i).unwrap_or(&"<none>")
                )
            })
            .collect();
        if old.len() != new.len() {
            diff.push(format!("{} lines, now {}", old.len(), new.len()));
        }
        panic!(
            "{dir}/{name} changed (BDAG_UPDATE_SNAPSHOTS=1 rewrites it):\n{}",
            diff.join("\n")
        );
    }
}

/// Paint a frame and adapt it to the output, as the terminal would get it.
pub fn frame(app: &mut App, width: u16, height: u16) -> Buffer {
    use bmux_tui::frame::Frame;
    use bmux_tui::paint::PaintCx;
    // The same frame with or without the assistant built in.
    app.assistant.status = crate::assistant::Status::Off("snapshot".to_owned());
    let mut buffer = Buffer::empty(Rect::new(0, 0, width, height));
    {
        let mut frame = Frame::new(&mut buffer);
        let mut cx = PaintCx::new(&mut frame);
        crate::view::render(app, &mut cx);
    }
    if app.output.adapts(&app.theme) {
        app.output.adapt(&mut buffer, &app.theme);
    }
    buffer
}

/// A color, compactly: `#rrggbb`, an ANSI name, `i<n>`, or `default`.
fn color_code(color: Option<Color>) -> String {
    let Some(color) = color else {
        return "-".to_owned();
    };
    match color {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::Indexed(n) => format!("i{n}"),
        other => format!("{other:?}").to_ascii_lowercase(),
    }
}

/// Modifier letters: `b`old `d`im `i`talic `u`nderline `k` blink
/// `r`eversed `h`idden `x` crossed out, then any other bits in hex.
fn modifier_code(modifiers: Modifier) -> String {
    const LETTERS: [(Modifier, char); 8] = [
        (Modifier::BOLD, 'b'),
        (Modifier::DIM, 'd'),
        (Modifier::ITALIC, 'i'),
        (Modifier::UNDERLINE, 'u'),
        (Modifier::SLOW_BLINK, 'k'),
        (Modifier::REVERSED, 'r'),
        (Modifier::HIDDEN, 'h'),
        (Modifier::CROSSED_OUT, 'x'),
    ];
    let mut out = String::new();
    let mut rest = modifiers.bits();
    for (m, c) in LETTERS {
        if modifiers.contains(m) {
            out.push(c);
            rest &= !m.bits();
        }
    }
    if rest != 0 {
        let _ = write!(out, "+{rest:x}");
    }
    out
}

/// A style as `fg/bg[/mods][/ul<color>][/link]`.
fn style_code(style: &Style) -> String {
    let mut out = format!("{}/{}", color_code(style.fg), color_code(style.bg));
    let mods = modifier_code(style.modifiers);
    if !mods.is_empty() {
        let _ = write!(out, "/{mods}");
    }
    if style.underline_color.is_some() {
        let _ = write!(out, "/ul{}", color_code(style.underline_color));
    }
    if style.link.is_some() {
        out.push_str("/link");
    }
    out
}

/// A styled frame as text: per row, its symbols (clock times normalized,
/// as in the plain snapshots) and its style runs, `column:style` where
/// each run lasts until the next. Changing one cell's look changes one
/// row's run line, so diffs point at what moved.
pub fn encode(buffer: &Buffer) -> String {
    let area = buffer.area();
    let rows: Vec<String> = (area.y..area.bottom())
        .map(|y| buffer.row_symbols(y).unwrap_or_default())
        .collect();
    let text = crate::snapshots::normalize(&rows.join("\n"));
    let mut out = format!(
        "# {}x{} · runs are column:fg/bg[/mods] (b bold, d dim, i italic, u underline, r reversed)\n",
        area.width, area.height
    );
    for (row, (y, line)) in (area.y..area.bottom()).zip(text.lines()).enumerate() {
        let _ = writeln!(out, "{row:3} |{line}");
        let mut runs = Vec::new();
        let mut last: Option<Style> = None;
        for x in area.x..area.right() {
            let style = buffer
                .get(Point::new(x, y))
                .map_or_else(Style::default, |c| c.style);
            if last != Some(style) {
                runs.push(format!("{}:{}", x - area.x, style_code(&style)));
                last = Some(style);
            }
        }
        let _ = writeln!(out, "    ={}", runs.join(" "));
    }
    out
}

/// The big sample graph with a few live statuses (running, queued,
/// failed, unhealthy), on the graph canvas, drawn once at `w`×`h`.
pub fn graph_app(w: u16, h: u16) -> App {
    let mut app = app_with_big_graph();
    add_statuses(&mut app);
    let _ = app.on_event(&ch('V'));
    let _ = frame(&mut app, w, h);
    app
}

/// Statuses without times (so frames never depend on the clock).
fn add_statuses(app: &mut App) {
    use bdag_client::models::{AssetHealth, HealthStatus};
    let info = |key: &AssetKey, extra: serde_json::Value| -> AssetLatestInfo {
        let mut value = json!({
            "assetKey": {"path": key.path}, "unstartedRunIds": [], "inProgressRunIds": []
        });
        if let (Some(base), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
            for (k, v) in extra {
                base.insert(k.clone(), v.clone());
            }
        }
        serde_json::from_value(value).unwrap()
    };
    let mut keys = Vec::new();
    let mut infos = Vec::new();
    for (key, extra) in [
        ("silver/us/payments", json!({"inProgressRunIds": ["r1"]})),
        ("gold/payments_global", json!({"unstartedRunIds": ["r2"]})),
        (
            "silver/eu/orders",
            json!({"latestRun": {"id": "r3", "status": "FAILURE"}}),
        ),
        ("dims/calendar", json!({})),
    ] {
        let key = AssetKey::parse(key);
        let mut latest = info(&key, extra);
        if key.to_slash() == "dims/calendar" {
            latest.health = Some(AssetHealth {
                asset_health: HealthStatus::Degraded,
                ..AssetHealth::default()
            });
        }
        keys.push(key);
        infos.push(latest);
    }
    let _ = app.on_message(Msg::Latest(keys, Ok(infos)));
}

/// The layout position of an asset.
pub fn position(app: &App, key: &str) -> usize {
    let index = app.graph().unwrap().index(&AssetKey::parse(key)).unwrap();
    app.assets
        .graph
        .layout
        .as_ref()
        .unwrap()
        .position(index)
        .unwrap()
}

/// Select an asset (as the palette would).
pub fn select(app: &mut App, key: &str) {
    let _ = app.go(Target::Asset {
        key: key.to_owned(),
    });
}

/// Center the camera on an asset at `zoom`, then shift it by a number of
/// screen cells, and arrive at once.
pub fn look_at(app: &mut App, key: &str, zoom: f64, shift: (f64, f64)) {
    let pos = position(app, key);
    let view = &mut app.assets.graph;
    view.focus(pos, Some(zoom));
    {
        let mut t = view.plane.target();
        t.x += shift.0 / zoom;
        view.plane.set_target(t);
    }
    {
        let mut t = view.plane.target();
        t.y += shift.1 / zoom;
        view.plane.set_target(t);
    }
    view.plane.settle();
}

/// Center the camera on the middle of the whole layout at `zoom`.
pub fn look_at_middle(app: &mut App, zoom: f64) {
    let b = app.assets.graph.layout.as_ref().unwrap().bounds;
    let view = &mut app.assets.graph;
    view.plane
        .set_target(bmux_tui_components::plane::PlaneCamera {
            x: f64::midpoint(b.min_x, b.max_x),
            y: f64::midpoint(b.min_y, b.max_y),
            zoom,
        });
    view.plane.settle();
}

/// The screen cell at the middle of an asset's node (drawn camera).
pub fn node_cell(app: &App, key: &str) -> (u16, u16) {
    let pos = position(app, key);
    let layout = app.assets.graph.layout.as_ref().unwrap();
    let (x, y) = layout.center(pos);
    let (sx, sy) = app.assets.graph.plane.to_screen(x, y);
    // On screen in every script that uses it.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let cell = (sx.floor() as u16, sy.floor() as u16);
    cell
}

/// A mouse event with modifiers.
pub fn mouse(kind: MouseEventKind, x: u16, y: u16, mods: MouseModifiers) -> Event {
    Event::Mouse(MouseEvent::new(kind, Point::new(x, y)).with_modifiers(mods))
}

/// No modifiers.
pub const NONE: MouseModifiers = MouseModifiers {
    shift: false,
    alt: false,
    ctrl: false,
};
/// Ctrl held.
pub const CTRL: MouseModifiers = MouseModifiers {
    shift: false,
    alt: false,
    ctrl: true,
};
/// Alt held.
pub const ALT: MouseModifiers = MouseModifiers {
    shift: false,
    alt: true,
    ctrl: false,
};
/// Shift held.
pub const SHIFT: MouseModifiers = MouseModifiers {
    shift: true,
    alt: false,
    ctrl: false,
};

/// Press and release the left button at a cell.
pub fn click(app: &mut App, (x, y): (u16, u16), mods: MouseModifiers) {
    let _ = app.on_event(&mouse(MouseEventKind::Down(MouseButton::Left), x, y, mods));
    let _ = app.on_event(&mouse(MouseEventKind::Up(MouseButton::Left), x, y, mods));
}

/// Press at `from`, drag through `to`, release there.
pub fn drag(app: &mut App, from: (u16, u16), to: (u16, u16), mods: MouseModifiers) {
    let _ = app.on_event(&mouse(
        MouseEventKind::Down(MouseButton::Left),
        from.0,
        from.1,
        mods,
    ));
    let _ = app.on_event(&mouse(
        MouseEventKind::Drag(MouseButton::Left),
        to.0,
        to.1,
        mods,
    ));
    let _ = app.on_event(&mouse(
        MouseEventKind::Up(MouseButton::Left),
        to.0,
        to.1,
        mods,
    ));
}

/// A canvas cell with no node under it and off the minimap, nearest the
/// canvas's top-left corner.
pub fn empty_cell(app: &App) -> (u16, u16) {
    let view = &app.assets.graph;
    let v = view.plane.viewport();
    let on_minimap = |x: u16, y: u16| {
        view.minimap()
            .is_some_and(|r| x >= r.x && x < r.right() && y >= r.y && y < r.bottom())
    };
    (v.y + 1..v.bottom())
        .flat_map(|y| (v.x + 1..v.right()).map(move |x| (x, y)))
        .find(|(x, y)| view.node_at(*x, *y).is_none() && !on_minimap(*x, *y))
        .expect("an empty cell")
}

/// A screen cell where the pointer hits an asset's node: its middle, or
/// the nearest cell that is (small nodes' hit areas overlap).
pub fn hit_cell(app: &App, key: &str) -> (u16, u16) {
    let pos = position(app, key);
    let (cx, cy) = node_cell(app, key);
    let view = &app.assets.graph;
    let mut cells: Vec<(u16, u16)> = (cy.saturating_sub(3)..=cy + 3)
        .flat_map(|y| (cx.saturating_sub(6)..=cx + 6).map(move |x| (x, y)))
        .collect();
    cells.sort_by_key(|(x, y)| x.abs_diff(cx) + y.abs_diff(cy) * 2);
    cells
        .into_iter()
        .find(|(x, y)| view.node_at(*x, *y) == Some(pos))
        .expect("a cell over the node")
}
