//! Rendering. Pure functions of [`App`] onto a bmux [`PaintCx`]; the only
//! writes back are layout facts (visible row counts).

mod appearance;
pub mod assets;
mod assistant;
mod automation;
mod backfills;
mod chrome;
mod graph;
mod locations;
pub mod modals;
pub mod pointer;
mod runs;

use bdag_assistant_models::Screen;
use bdag_client::models::{AssetStatus, BackfillStatus, PartitionState, RunStatus, TickStatus};
use bdag_theme::{Theme, Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Color, Modifier, Style};

use crate::state::{App, Focus, ListKind, ListRegion};
use crate::ui;

/// Minimum width at which a detail pane docks beside a list.
pub const DOCK_WIDTH: u16 = 96;

/// Render the whole UI.
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>) {
    *app.regions.borrow_mut() = crate::state::Regions::default();
    let full = cx.clip();
    let theme = app.theme;
    ui::fill(cx, full, theme.base());
    if full.width < 60 || full.height < 14 {
        ui::put_str(
            cx,
            full.x + 1,
            full.y,
            full.width.saturating_sub(1),
            "bdag needs at least 60×14",
            theme.muted(),
        );
        return;
    }
    chrome::header(app, cx, Rect::new(full.x, full.y, full.width, 3));
    let mut body = Rect::new(
        full.x,
        full.y + 3,
        full.width,
        full.height.saturating_sub(5),
    );

    if app.assistant.open {
        let max = body.width.saturating_mul(55) / 100;
        let width = app
            .assistant
            .width
            .clamp(36, max.max(36))
            .min(body.width.saturating_sub(40));
        if width >= 30 {
            let panel = Rect::new(body.right() - width, body.y, width, body.height);
            body.width -= width;
            assistant::render(app, cx, panel);
        }
    }

    match app.tab {
        Screen::Assets => assets::render(app, cx, body),
        Screen::Runs => runs::render(app, cx, body),
        Screen::Automation => automation::render(app, cx, body),
        Screen::Backfills => backfills::render(app, cx, body),
        Screen::Locations => locations::render(app, cx, body),
    }
    chrome::status(app, cx, ui::row(full, full.height - 2));
    chrome::hints(app, cx, ui::row(full, full.height - 1));
    if app.modal.is_some() {
        let stage = Rect::new(
            full.x,
            full.y + 1,
            full.width,
            full.height.saturating_sub(3),
        );
        modals::render(app, cx, stage);
    }
    chrome::toasts(app, cx, full);
}

/// Record a list's rows for the mouse.
pub fn list_region(app: &App, kind: ListKind, rect: Rect, first: usize, len: usize) {
    app.regions.borrow_mut().lists.push(ListRegion {
        kind,
        rect,
        first,
        len,
    });
}

/// Record a pane a click focuses.
pub fn pane_region(app: &App, focus: Focus, rect: Rect) {
    app.regions.borrow_mut().panes.push((focus, rect));
}

/// Bold text in the theme color.
pub const fn strong(theme: &Theme) -> Style {
    theme.text().add_modifier(Modifier::BOLD)
}

/// The panel background color.
pub const fn panel_bg(theme: &Theme) -> Color {
    color(theme.surface)
}

/// The tone of a run status.
#[must_use]
pub const fn run_tone(status: RunStatus) -> Tone {
    match status {
        RunStatus::Success => Tone::Success,
        RunStatus::Failure => Tone::Error,
        RunStatus::Canceled | RunStatus::Canceling => Tone::Warning,
        RunStatus::Started | RunStatus::Starting => Tone::Info,
        RunStatus::Queued | RunStatus::NotStarted => Tone::Special,
        RunStatus::Managed | RunStatus::Suspended => Tone::Muted,
    }
}

/// Glyph for a run status.
#[must_use]
pub const fn run_glyph(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Success => "✓",
        RunStatus::Failure => "✗",
        RunStatus::Canceled | RunStatus::Canceling => "⊘",
        RunStatus::Started | RunStatus::Starting => "●",
        RunStatus::Queued | RunStatus::NotStarted => "◌",
        RunStatus::Managed | RunStatus::Suspended => "○",
    }
}

/// Dot and tone for an asset status.
#[must_use]
pub const fn asset_dot(status: AssetStatus) -> (&'static str, Tone) {
    match status {
        AssetStatus::Running => ("●", Tone::Info),
        AssetStatus::Queued => ("◌", Tone::Special),
        AssetStatus::Failed => ("●", Tone::Error),
        AssetStatus::Materialized => ("●", Tone::Success),
        AssetStatus::Never => ("○", Tone::Muted),
        AssetStatus::Unknown => ("·", Tone::Muted),
    }
}

/// Tone for a partition state.
#[must_use]
pub const fn partition_tone(state: PartitionState) -> Tone {
    match state {
        PartitionState::Materialized => Tone::Success,
        PartitionState::Failed => Tone::Error,
        PartitionState::Materializing => Tone::Info,
        PartitionState::Missing => Tone::Muted,
    }
}

/// Tone for a tick status.
#[must_use]
pub const fn tick_tone(status: TickStatus) -> Tone {
    match status {
        TickStatus::Success => Tone::Success,
        TickStatus::Failure => Tone::Error,
        TickStatus::Skipped => Tone::Muted,
        TickStatus::Started => Tone::Info,
    }
}

/// Tone for a backfill status.
#[must_use]
pub const fn backfill_tone(status: BackfillStatus) -> Tone {
    match status {
        BackfillStatus::Completed | BackfillStatus::CompletedSuccess => Tone::Success,
        BackfillStatus::Failed | BackfillStatus::CompletedFailed | BackfillStatus::Failing => {
            Tone::Error
        }
        BackfillStatus::Canceled | BackfillStatus::Canceling => Tone::Warning,
        BackfillStatus::Requested => Tone::Info,
    }
}

/// The background of a list row.
#[must_use]
pub const fn row_bg(theme: &Theme, selected: bool, focused: bool) -> Color {
    if selected {
        if focused {
            color(theme.selection)
        } else {
            color(theme.raised)
        }
    } else {
        panel_bg(theme)
    }
}

/// A centered loading / empty / error message inside a panel.
pub fn placeholder(
    cx: &mut PaintCx<'_, '_>,
    area: Rect,
    theme: &Theme,
    tick: u64,
    loading: bool,
    error: Option<&str>,
    empty: &str,
) {
    let bg = panel_bg(theme);
    if loading {
        let msg = format!("{}  Loading…", ui::spinner(tick));
        let r = ui::center(area, ui::width_of(&msg), 1);
        ui::put_str(cx, r.x, r.y, r.width, &msg, theme.accent().bg(bg));
        return;
    }
    let mut lines: Vec<(String, Style)> = Vec::new();
    if let Some(error) = error {
        lines.push(("⚠  Could not load".to_owned(), strong(theme).bg(bg)));
        for line in ui::wrap(error, usize::from(area.width.saturating_sub(4))) {
            lines.push((line, theme.tone_text(Tone::Error).bg(bg)));
        }
        lines.push((
            "press r to retry".to_owned(),
            theme.muted().bg(bg).add_modifier(Modifier::ITALIC),
        ));
    } else {
        lines.push((empty.to_owned(), theme.muted().bg(bg)));
    }
    let h = u16::try_from(lines.len()).unwrap_or(1);
    let top = area.y + area.height.saturating_sub(h) / 2;
    for (i, (text, style)) in lines.iter().enumerate() {
        let w = ui::width_of(text).min(area.width);
        let y = top + u16::try_from(i).unwrap_or(0);
        if y >= area.bottom() {
            break;
        }
        ui::put_str(cx, area.x + (area.width - w) / 2, y, w, text, *style);
    }
}

/// Split `area` into list and detail when wide enough.
#[must_use]
pub const fn dock(area: Rect, list_percent: u16) -> (Rect, Option<Rect>) {
    if area.width < DOCK_WIDTH {
        return (area, None);
    }
    let list_w = area.width * list_percent / 100;
    (
        Rect::new(area.x, area.y, list_w, area.height),
        Some(Rect::new(
            area.x + list_w,
            area.y,
            area.width - list_w,
            area.height,
        )),
    )
}
