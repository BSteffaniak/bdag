#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The `bdag` full-screen terminal UI, built on bmux's TUI kit and runtime.
//!
//! Architecture:
//!
//! * [`state`]: pure application state ([`App`]).
//! * `update`: keys, paste, mouse, and messages → `Update<Msg>`.
//! * `nav`: loading, selection follow-up, navigation, history.
//! * `actions`: the confirm-before-write path shared with the assistant.
//! * `tasks`: background work as runtime commands; the UI never awaits
//!   the network directly.
//! * `view`: pure rendering onto a bmux `PaintCx`.
//! * `assistant` / `assistant_backend`: the docked assistant panel.
//! * `program`: the runtime loop, terminal guard, input, ticker.

mod actions;
pub mod appearance;
mod assistant;
mod assistant_backend;
pub mod assistant_pick;
pub mod commands;
mod compare;
pub mod context;
pub mod deeplink;
mod dispatch;
mod favorites_ui;
mod field;
mod filter_help;
mod graph_input;
pub mod graph_view;
pub mod keymap;
pub mod launch;
mod mouse;
pub mod msg;
mod nav;
pub mod output;
mod outside;
pub mod panes;
mod program;
mod prompt;
mod runs_filter;
pub mod saved_filters;
mod selection;
pub mod session;
pub mod state;
mod suggest;
mod tasks;
mod ui;
mod update;
mod view;

pub use program::{TuiError, run};
pub use state::{App, Launch};

/// Stop the in-process Bcode daemon, if one was started (call after the TUI exits).
#[cfg(feature = "assistant")]
pub async fn shutdown() {
    bdag_assistant::shutdown_embedded(std::time::Duration::from_secs(3)).await;
}

/// Nothing to stop without the assistant.
#[cfg(not(feature = "assistant"))]
#[allow(clippy::unused_async)] // same signature as the assistant build
pub async fn shutdown() {}

/// Whether the asset filter has `status:` terms (they depend on live data).
fn nav_needs_status(app: &App) -> bool {
    app.asset_selection().0.needs_status()
}

/// Render the app into a plain-text frame (headless; for tests and snapshots).
#[must_use]
pub fn render_to_text(app: &mut App, width: u16, height: u16) -> Vec<String> {
    use bmux_tui::buffer::Buffer;
    use bmux_tui::frame::Frame;
    use bmux_tui::geometry::Rect;
    use bmux_tui::paint::PaintCx;

    let mut buffer = Buffer::empty(Rect::new(0, 0, width, height));
    {
        let mut frame = Frame::new(&mut buffer);
        let mut cx = PaintCx::new(&mut frame);
        view::render(app, &mut cx);
    }
    if app.output.adapts(&app.theme) {
        app.output.adapt(&mut buffer, &app.theme);
    }
    (0..height)
        .map(|y| buffer.row_symbols(y).unwrap_or_default())
        .collect()
}

/// The pointer shape the frame asks for at `(x, y)` (tests).
#[cfg(test)]
fn pointer_at(
    app: &mut App,
    width: u16,
    height: u16,
    x: u16,
    y: u16,
) -> bmux_tui::pointer::PointerIntent {
    use bmux_tui::buffer::Buffer;
    use bmux_tui::frame::Frame;
    use bmux_tui::geometry::{Point, Rect};
    use bmux_tui::paint::PaintCx;

    let mut buffer = Buffer::empty(Rect::new(0, 0, width, height));
    let mut frame = Frame::new(&mut buffer);
    {
        let mut cx = PaintCx::new(&mut frame);
        view::render(app, &mut cx);
    }
    bmux_tui::pointer::resolve_pointer_intent(frame.hits(), Some(Point::new(x, y)), None, None)
}

#[cfg(test)]
mod parity;
#[cfg(test)]
mod snapshots;
#[cfg(test)]
mod tests;
