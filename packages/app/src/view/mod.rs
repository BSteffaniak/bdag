//! Rendering. Pure functions of [`App`] onto a bmux [`PaintCx`]; the only
//! writes back are layout facts (visible row counts).

mod appearance;
pub mod assets;
mod assistant;
mod automation;
mod backfills;
mod chrome;
mod favorites;
mod graph;
mod launch;
mod locations;
pub mod modals;
pub mod panes;
pub mod pointer;
mod runs;

use bdag_client::models::{AssetStatus, BackfillStatus, PartitionState, RunStatus, TickStatus};
use bdag_theme::{Theme, Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Color, Modifier, Style};

use crate::state::{App, Focus, ListKind, ListRegion};
use crate::ui;

/// Render the whole UI.
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>) {
    *app.regions.borrow_mut() = crate::state::Regions::default();
    let retry = app
        .keymap
        .key(crate::keymap::Action::Refresh)
        .map_or_default(|k| format!("press {k} to retry"));
    RETRY.with(|r| *r.borrow_mut() = retry);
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
    let body = Rect::new(
        full.x,
        full.y + 3,
        full.width,
        full.height.saturating_sub(5),
    );

    panes::render(app, cx, body);
    chrome::status(app, cx, ui::row(full, full.height - 2));
    chrome::hints(app, cx, ui::row(full, full.height - 1));
    if app.filter_help_open() {
        chrome::filter_help(app, cx, full);
    }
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

/// A mark for an unhealthy asset (failing checks, overdue, failing
/// materializations), or `None` when healthy or unknown.
#[must_use]
pub fn health_mark(
    health: Option<&bdag_client::models::AssetHealth>,
) -> Option<(&'static str, Tone)> {
    use bdag_client::models::HealthStatus;
    match health.map(|h| h.asset_health)? {
        HealthStatus::Degraded => Some(("!", Tone::Error)),
        HealthStatus::Warning => Some(("!", Tone::Warning)),
        _ => None,
    }
}

/// Glyph and tone for a check execution (or a check that never ran).
#[must_use]
pub fn check_mark(execution: Option<&bdag_client::models::CheckExecution>) -> (&'static str, Tone) {
    use bdag_client::models::CheckStatus;
    match execution {
        None => ("○", Tone::Muted),
        Some(e) if e.is_warning() => ("✗", Tone::Warning),
        Some(e) => match e.status {
            CheckStatus::Succeeded => ("✓", Tone::Success),
            CheckStatus::Failed | CheckStatus::ExecutionFailed => ("✗", Tone::Error),
            CheckStatus::InProgress => ("●", Tone::Info),
            CheckStatus::Skipped | CheckStatus::Unknown => ("·", Tone::Muted),
        },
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

thread_local! {
    /// "press r to retry" with the refresh key as bound, set each frame (the
    /// placeholder is drawn by views that only have the theme).
    static RETRY: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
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
        let retry = RETRY.with(|r| r.borrow().clone());
        if !retry.is_empty() {
            lines.push((retry, theme.muted().bg(bg).add_modifier(Modifier::ITALIC)));
        }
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
