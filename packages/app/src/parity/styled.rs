//! Styled frame snapshots of the asset graph canvas: every level of detail
//! and either side of each threshold, hover, selection, marks, folds,
//! regions, the minimap and zoom control, edges at sub-cell camera
//! offsets, trace mode, sizes, themes and output modes.
//!
//! Each scene is a whole frame (the canvas and the chrome around it), so
//! anything a rewrite of the canvas moves shows up.

use bmux_tui::event::{MouseButton, MouseEventKind};

use super::{
    CTRL, NONE, check_file, encode, frame, graph_app, hit_cell, look_at, look_at_middle, mouse,
    node_cell, position, select,
};
use crate::state::App;
use crate::tests::ch;

const W: u16 = 160;
const H: u16 = 44;

/// Where the level-of-detail series looks.
const MIDDLE: &str = "gold/revenue";

/// Snapshot the frame at `w`×`h`.
fn shot_at(name: &str, app: &mut App, w: u16, h: u16) {
    let text = encode(&frame(app, w, h));
    check_file("styled", name, &text);
}

fn shot(name: &str, app: &mut App) {
    shot_at(name, app, W, H);
}

/// The graph with nothing selected.
fn unselected() -> App {
    let mut app = graph_app(W, H);
    let _ = app.graph_deselect();
    app
}

#[test]
fn levels_of_detail_and_their_thresholds() {
    // Node height is 4 world units: pills from 0.8 rows (zoom 0.2), cards
    // from 3 rows (zoom 0.75). Unselected dots get labels from zoom 0.06,
    // group lanes and labels appear from 0.1, location labels show below
    // 0.35.
    for (name, zoom) in [
        ("lod_dots_far", 0.02),
        ("lod_dots_labels_below", 0.055),
        ("lod_dots_labels_above", 0.065),
        ("lod_dots", 0.08),
        ("lod_groups_below", 0.095),
        ("lod_groups_above", 0.105),
        ("lod_pill_below", 0.195),
        ("lod_pill_above", 0.205),
        ("lod_location_labels_below", 0.345),
        ("lod_location_labels_above", 0.355),
        ("lod_pills", 0.5),
        ("lod_card_below", 0.745),
        ("lod_card_above", 0.755),
        ("lod_cards", 1.0),
        ("lod_cards_close", 2.2),
        (
            "lod_cards_max",
            bmux_tui_components::plane::ZoomLimits::DEFAULT.max,
        ),
    ] {
        let mut app = unselected();
        look_at(&mut app, MIDDLE, zoom, (0.0, 0.0));
        shot(name, &mut app);
    }
}

#[test]
fn regions_with_several_locations() {
    for (name, zoom) in [
        ("regions_far", 0.06),
        ("regions_groups", 0.15),
        ("regions_close", 0.3),
    ] {
        let mut app = unselected();
        look_at_middle(&mut app, zoom);
        shot(name, &mut app);
    }
}

#[test]
fn selection_in_each_form() {
    for (name, zoom) in [
        ("selected_dots", 0.08),
        ("selected_pills", 0.4),
        ("selected_cards", 1.0),
    ] {
        let mut app = graph_app(W, H);
        select(&mut app, "silver/eu/orders");
        look_at(&mut app, "silver/eu/orders", zoom, (0.0, 0.0));
        shot(name, &mut app);
    }
}

#[test]
fn hover_expands_the_name_in_each_form() {
    let key = "bronze/apac/shipments_raw";
    // Far out, small nodes' hit areas overlap and the later one wins: hover
    // the one laid out last, which is on top.
    let dot = {
        let app = unselected();
        let layout = app.assets.graph.layout.clone().unwrap();
        let last = layout.nodes.last().unwrap().index;
        app.graph().unwrap().nodes()[last].asset_key.to_slash()
    };
    let dot = dot.as_str();
    for (name, key, zoom, edge) in [
        ("hover_dots", dot, 0.08, false),
        ("hover_pills", key, 0.4, false),
        ("hover_cards", key, 1.0, false),
        // At the canvas's right edge the name grows leftward.
        ("hover_pills_edge", key, 0.4, true),
        ("hover_dots_edge", dot, 0.08, true),
    ] {
        let mut app = unselected();
        // The node's middle a few cells inside the canvas's right edge.
        let shift = if edge {
            -(f64::from(app.assets.graph.plane.viewport().width) / 2.0 - 6.0)
        } else {
            0.0
        };
        look_at(&mut app, key, zoom, (shift, 0.0));
        let _ = frame(&mut app, W, H);
        let (x, y) = hit_cell(&app, key);
        let _ = app.on_event(&mouse(MouseEventKind::Move, x, y, NONE));
        assert_eq!(
            app.assets.graph.hover(),
            Some(position(&app, key)),
            "{name}"
        );
        shot(name, &mut app);
    }
    // Hovering the selected node.
    let mut app = graph_app(W, H);
    select(&mut app, key);
    look_at(&mut app, key, 0.4, (0.0, 0.0));
    let _ = frame(&mut app, W, H);
    let (x, y) = hit_cell(&app, key);
    let _ = app.on_event(&mouse(MouseEventKind::Move, x, y, NONE));
    shot("hover_selected_pills", &mut app);
}

#[test]
fn marked_multi_selection_and_chips() {
    for (name, zoom) in [
        ("marked_dots", 0.08),
        ("marked_pills", 0.4),
        ("marked_cards", 1.0),
    ] {
        let mut app = graph_app(W, H);
        select(&mut app, "gold/revenue");
        for key in ["gold/orders_global", "silver/us/orders", "dims/calendar"] {
            let index = app
                .graph()
                .unwrap()
                .index(&bdag_client::models::AssetKey::parse(key))
                .unwrap();
            let _ = app.toggle_mark(index);
        }
        look_at(&mut app, "gold/revenue", zoom, (0.0, 0.0));
        shot(name, &mut app);
    }
}

#[test]
fn folded_groups_and_locations() {
    let key = "silver/us/payments";
    for (name, zoom, fold) in [
        ("folded_group_pills", 0.4, 'z'),
        ("folded_group_cards", 1.0, 'z'),
        ("folded_location_pills", 0.4, 'L'),
        ("folded_location_cards", 1.0, 'L'),
    ] {
        let mut app = graph_app(W, H);
        select(&mut app, key);
        let fold_key = if fold == 'L' {
            bmux_tui::event::Event::Key(bmux_keyboard::KeyStroke {
                key: bmux_keyboard::KeyCode::Char('z'),
                modifiers: bmux_keyboard::Modifiers {
                    alt: true,
                    ..bmux_keyboard::Modifiers::NONE
                },
            })
        } else {
            ch(fold)
        };
        let _ = app.on_event(&fold_key);
        assert!(app.cursor_folded().is_some(), "{name}");
        let _ = frame(&mut app, W, H);
        look_at(&mut app, key, zoom, (0.0, 0.0));
        shot(name, &mut app);
    }
    // Every group folded, framed whole.
    let mut app = graph_app(W, H);
    select(&mut app, key);
    let _ = app.on_event(&ch('Z'));
    shot("folded_all", &mut app);
}

#[test]
fn edges_and_arrowheads_at_sub_cell_offsets() {
    for (zoom, form) in [(0.4, "pills"), (1.0, "cards")] {
        for (i, shift) in [
            (0.0, 0.0),
            (0.25, 0.0),
            (0.5, 0.25),
            (0.75, 0.5),
            (3.4, 0.75),
        ]
        .into_iter()
        .enumerate()
        {
            let mut app = graph_app(W, H);
            select(&mut app, "gold/revenue");
            look_at(&mut app, "gold/orders_global", zoom, shift);
            shot(&format!("edges_{form}_{i}"), &mut app);
        }
    }
    // Dots: edges without arrowheads.
    let mut app = unselected();
    look_at(&mut app, MIDDLE, 0.12, (0.5, 0.25));
    shot("edges_dots", &mut app);
}

#[test]
fn trace_dims_outside_the_lineage() {
    for (name, zoom) in [
        ("trace_dots", 0.08),
        ("trace_pills", 0.4),
        ("trace_cards", 1.0),
    ] {
        let mut app = graph_app(W, H);
        select(&mut app, "silver/eu/orders");
        let _ = app.on_event(&ch('t'));
        assert!(app.assets.graph.trace);
        look_at(&mut app, "silver/eu/orders", zoom, (0.0, 0.0));
        shot(name, &mut app);
    }
}

#[test]
fn minimap_zoom_control_and_region_box() {
    // The camera in a corner: the minimap's viewport outline at its edge.
    let mut app = graph_app(W, H);
    select(&mut app, "bronze/eu/orders_raw");
    look_at(&mut app, "bronze/eu/orders_raw", 0.5, (0.0, 0.0));
    shot("minimap_corner", &mut app);
    // A ctrl+drag selection box being drawn.
    let mut app = graph_app(W, H);
    select(&mut app, "gold/revenue");
    look_at(&mut app, "gold/revenue", 0.4, (0.0, 0.0));
    let _ = frame(&mut app, W, H);
    let (x, y) = node_cell(&app, "gold/revenue");
    let _ = app.on_event(&mouse(
        MouseEventKind::Down(MouseButton::Left),
        x - 20,
        y - 3,
        CTRL,
    ));
    let _ = app.on_event(&mouse(
        MouseEventKind::Drag(MouseButton::Left),
        x + 12,
        y + 4,
        CTRL,
    ));
    shot("region_box", &mut app);
    // The detail pane docked beside the canvas (no selection chip).
    let mut app = graph_app(W, H);
    select(&mut app, "gold/revenue");
    let _ = app.on_event(&bmux_tui::event::Event::Key(bmux_keyboard::KeyStroke {
        key: bmux_keyboard::KeyCode::Enter,
        modifiers: bmux_keyboard::Modifiers::NONE,
    }));
    assert!(app.assets.graph.detail_open);
    let _ = frame(&mut app, W, H);
    look_at(&mut app, "gold/revenue", 0.4, (0.0, 0.0));
    shot("detail_open", &mut app);
}

#[test]
fn opening_frames_and_sizes() {
    // The first frame of the graph (framed whole, gliding to the selection).
    let mut app = crate::tests::app_with_big_graph();
    select(&mut app, "gold/revenue");
    let _ = app.on_event(&ch('V'));
    shot("opening", &mut app);
    // The small sample graph fits: no minimap.
    let mut app = crate::tests::app_with_data("staging");
    let _ = app.on_event(&ch('V'));
    shot("small_fit", &mut app);
    for (name, w, h, zoom) in [
        ("narrow_opening", 80, 24, None),
        ("narrow_pills", 80, 24, Some(0.4)),
        ("narrow_cards", 80, 24, Some(1.0)),
        ("wide_opening", 200, 60, None),
        ("wide_dots", 200, 60, Some(0.08)),
        ("wide_pills", 200, 60, Some(0.4)),
    ] {
        let mut app = graph_app(w, h);
        select(&mut app, "gold/revenue");
        let _ = frame(&mut app, w, h);
        if let Some(zoom) = zoom {
            look_at(&mut app, "gold/revenue", zoom, (0.0, 0.0));
        }
        shot_at(name, &mut app, w, h);
    }
}

#[test]
fn themes_and_output_modes() {
    for (theme, label) in [
        (bdag_theme::Theme::PAPER, "light"),
        (bdag_theme::Theme::MIDNIGHT, "dark"),
    ] {
        for (form, zoom) in [("dots", 0.08), ("pills", 0.4), ("cards", 1.0)] {
            let mut app = graph_app(W, H);
            app.theme = theme;
            select(&mut app, "gold/revenue");
            let index = app
                .graph()
                .unwrap()
                .index(&bdag_client::models::AssetKey::parse("silver/us/orders"))
                .unwrap();
            let _ = app.toggle_mark(index);
            look_at(&mut app, "gold/revenue", zoom, (0.0, 0.0));
            shot(&format!("theme_{label}_{form}"), &mut app);
        }
    }
    let mut app = graph_app(W, H);
    app.output.ascii = true;
    select(&mut app, "gold/revenue");
    look_at(&mut app, "gold/revenue", 0.4, (0.0, 0.0));
    shot("ascii_pills", &mut app);
    let mut app = graph_app(W, H);
    app.output.depth = bmux_tui::capabilities::TerminalColorDepth::Monochrome;
    select(&mut app, "gold/revenue");
    look_at(&mut app, "gold/revenue", 0.4, (0.0, 0.0));
    shot("monochrome_pills", &mut app);
}
