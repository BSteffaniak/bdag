//! Runs: the list with a preview, and the full run page (steps timeline,
//! event log, captured output).

use bdag_client::models::format::{ago, clock, duration, now, timestamp};
use bdag_client::models::{LogLevel, RunDetail, StepStatus};
use bdag_theme::{Theme, Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Color, Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui_components::uniform_list::UniformList;

use super::{panel_bg, placeholder, row_bg, run_glyph, run_tone, strong};
use crate::state::{App, Focus, ListKind, RunPage, Stream};
use crate::ui;

/// The run queue for the list's title: running against the limit, queued.
fn queue_spans(app: &App, bg: Color) -> Vec<Span> {
    let theme = app.theme;
    let Some(i) = app
        .instance
        .data
        .as_ref()
        .filter(|i| i.run_queuing_supported)
    else {
        return Vec::new();
    };
    let limit = i
        .run_queue_config
        .as_ref()
        .map(|c| c.max_concurrent_runs)
        .filter(|m| *m >= 0)
        .map_or_default(|m| format!("/{m}"));
    let mut spans = vec![Span::styled(
        format!("  ·  {} running{limit}", i.in_progress),
        theme.tone_text(Tone::Info).bg(bg),
    )];
    if i.queued > 0 {
        spans.push(Span::styled(
            format!("  {} queued", i.queued),
            theme.tone_text(Tone::Special).bg(bg),
        ));
    }
    spans
}

pub(super) fn list(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    super::pane_region(app, Focus::List, area);
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let focused = app.focus != Focus::Assistant;
    let visible = app.visible_runs();
    let mut title = vec![
        Span::styled("▶ Runs", theme.title().bg(bg)),
        Span::styled(format!("  {}", visible.len()), theme.muted().bg(bg)),
    ];
    title.extend(queue_spans(app, bg));
    let title = Line::from_spans(title);
    let Some(inner) = super::panes::body(app, cx, crate::panes::PaneId::Runs, area, Some(&title))
    else {
        return;
    };
    app.viewport_rows = usize::from(inner.height.max(1));
    let Some(runs) = app.runs.list.data.clone() else {
        placeholder(
            cx,
            inner,
            &theme,
            app.tick,
            app.runs.list.loading || app.runs.list.error.is_none(),
            app.runs.list.error.as_deref(),
            "",
        );
        return;
    };
    if visible.is_empty() {
        placeholder(
            cx,
            inner,
            &theme,
            app.tick,
            false,
            None,
            "No runs match the filter",
        );
        return;
    }
    let now = now();
    let mut rows = app.runs.rows;
    UniformList::new("runs", visible.len()).paint(inner, &mut rows, cx, |i, r, selected, cx| {
        let run = &runs[visible[i]];
        let bg = row_bg(&theme, selected, focused);
        ui::fill(cx, r, Style::new().bg(bg));
        let w = usize::from(r.width);
        let tone = run_tone(run.status);
        let by_w = if w > 100 { 26 } else { 0 };
        let target_w = w.saturating_sub(2 + 9 + 10 + 9 + 9 + by_w + 2);
        let mut spans = vec![
            Span::styled(if selected { "▌" } else { " " }, theme.accent().bg(bg)),
            Span::styled(
                format!("{} ", run_glyph(run.status)),
                theme.tone_text(tone).bg(bg),
            ),
            Span::styled(
                format!("{} ", &run.run_id[..8.min(run.run_id.len())]),
                theme.muted().bg(bg),
            ),
            Span::styled(
                format!("{:<9} ", run.status.label()),
                theme.tone_text(tone).bg(bg),
            ),
            Span::styled(
                ui::pad(&ui::ellipsize_middle(&run.target(), target_w), target_w),
                if selected {
                    strong(&theme).bg(bg)
                } else {
                    theme.text().bg(bg)
                },
            ),
            Span::styled(
                format!(" {:>8}", ago(run.creation_time, now)),
                theme.muted().bg(bg),
            ),
            Span::styled(
                format!(" {:>8}", run.duration(now).map_or_default(duration)),
                theme.muted().bg(bg),
            ),
        ];
        if by_w > 0 {
            spans.push(Span::styled(
                format!("  {}", ui::ellipsize(&run.launched_by(), by_w - 2)),
                theme.muted().bg(bg),
            ));
        }
        ui::put(cx, r.x, r.y, r.width, &Line::from_spans(spans));
    });
    app.runs.rows = rows;
    super::list_region(app, ListKind::Runs, inner, rows.offset(), visible.len());
}

fn summary_lines(theme: &Theme, detail: &RunDetail, width: u16) -> Vec<Line> {
    let bg = panel_bg(theme);
    let s = &detail.summary;
    let now = now();
    let kv = |label: &str, value: String| {
        Line::from_spans(vec![
            Span::styled(format!("{label:<11} "), theme.muted().bg(bg)),
            Span::styled(value, theme.text().bg(bg)),
        ])
    };
    let mut lines = vec![
        Line::from_spans(vec![
            Span::styled(
                format!(
                    " {} {} ",
                    run_glyph(s.status),
                    s.status.label().to_uppercase()
                ),
                theme.badge(run_tone(s.status)),
            ),
            Span::styled(format!("  {}", s.run_id), theme.muted().bg(bg)),
        ]),
        Line::from_spans(Vec::new()),
        kv(
            "target",
            ui::ellipsize_middle(&s.target(), usize::from(width.saturating_sub(13))),
        ),
        kv("job", s.job_name.clone()),
        kv(
            "launched",
            format!("{} · {}", s.launched_by(), ago(s.creation_time, now)),
        ),
    ];
    if let Some(start) = s.start_time {
        lines.push(kv("started", timestamp(start)));
    }
    if let Some(d) = s.duration(now) {
        lines.push(kv("duration", duration(d)));
    }
    if let Some(p) = s.partition() {
        lines.push(kv("partition", p.to_owned()));
    }
    if let Some(origin) = &s.repository_origin {
        lines.push(kv("location", origin.repository_location_name.clone()));
    }
    if let Some(parent) = &s.parent_run_id {
        lines.push(kv("parent", parent.clone()));
    }
    lines
}

pub(super) fn preview(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let Some(inner) = super::panes::body(app, cx, crate::panes::PaneId::RunPreview, area, None)
    else {
        return;
    };
    let Some((_, detail)) = &app.runs.preview else {
        placeholder(cx, inner, &theme, app.tick, false, None, "Select a run");
        return;
    };
    let Some(detail) = &detail.data else {
        placeholder(
            cx,
            inner,
            &theme,
            app.tick,
            detail.loading,
            detail.error.as_deref(),
            "",
        );
        return;
    };
    let mut y = inner.y;
    for line in summary_lines(&theme, detail, inner.width) {
        if y >= inner.bottom() {
            return;
        }
        ui::put(cx, inner.x, y, inner.width, &line);
        y += 1;
    }
    y += 1;
    if y < inner.bottom() {
        ui::section(
            cx,
            inner.x,
            y,
            inner.width,
            &format!("STEPS ({})", detail.step_stats.len()),
            &theme,
            bg,
        );
        y += 1;
    }
    let area = Rect::new(inner.x, y, inner.width, inner.bottom().saturating_sub(y));
    timeline(cx, area, &theme, detail, None, false);
    if area.height > 0 {
        use crate::keymap::Action;
        let hint = [
            (Action::Open, "opens logs"),
            (Action::Reexecute, "re-execute"),
            (Action::Terminate, "terminate"),
        ]
        .into_iter()
        .filter_map(|(action, what)| app.keymap.key(action).map(|k| format!("{k} {what}")))
        .collect::<Vec<_>>()
        .join(" · ");
        ui::put_str(
            cx,
            inner.x,
            inner.bottom() - 1,
            inner.width,
            &hint,
            theme.muted().bg(bg).add_modifier(Modifier::ITALIC),
        );
    }
}

/// Step rows with Gantt bars.
#[allow(clippy::many_single_char_names)] // bar math reads clearest with short names
/// `0s`, the midpoint and the span, spread over `width` cells.
fn time_axis(width: usize, span: Option<f64>) -> String {
    let mut axis = vec![' '; width];
    let mut put = |at: usize, text: &str| {
        for (i, c) in text.chars().enumerate() {
            if let Some(slot) = axis.get_mut(at + i) {
                *slot = c;
            }
        }
    };
    put(0, "0s");
    if let Some(span) = span {
        if width > 20 {
            let mid = duration(span / 2.0);
            put((width / 2).saturating_sub(mid.chars().count() / 2), &mid);
        }
        let end = duration(span);
        put(width.saturating_sub(end.chars().count()), &end);
    }
    axis.into_iter().collect()
}

#[allow(clippy::too_many_lines, clippy::many_single_char_names)] // axis row, then one row per step
fn timeline(
    cx: &mut PaintCx<'_, '_>,
    area: Rect,
    theme: &Theme,
    detail: &RunDetail,
    cursor: Option<usize>,
    focused: bool,
) {
    let now = now();
    let steps = &detail.step_stats;
    let start = steps
        .iter()
        .filter_map(|s| s.start_time)
        .fold(f64::INFINITY, f64::min);
    let end = steps
        .iter()
        .map(|s| {
            s.end_time
                .or_else(|| s.start_time.map(|_| now))
                .unwrap_or(start)
        })
        .fold(f64::NEG_INFINITY, f64::max);
    let span = (end - start).max(1.0);
    let w = usize::from(area.width);
    let name_w = (w * 45 / 100).clamp(10, 48);
    let bar_w = w.saturating_sub(name_w + 10).max(4);
    // Row 0 is "all steps" when a cursor is shown.
    let offset = usize::from(cursor.is_some());
    let height = usize::from(area.height);
    let selected = cursor.unwrap_or(0);
    let first = selected.saturating_sub(height.saturating_sub(1));
    for row in first..(steps.len() + offset).min(first + height) {
        let y = area.y + u16::try_from(row - first).unwrap_or(0);
        let is_sel = cursor == Some(row);
        let bg = row_bg(theme, is_sel, focused);
        let r = Rect::new(area.x, y, area.width, 1);
        ui::fill(cx, r, Style::new().bg(bg));
        if offset == 1 && row == 0 {
            // "all steps", with the time axis over the bars.
            let axis = time_axis(bar_w, start.is_finite().then_some(span));
            ui::put(
                cx,
                r.x,
                y,
                r.width,
                &Line::from_spans(vec![
                    Span::styled(
                        ui::pad("  all steps", name_w + 2),
                        theme.accent().bg(bg).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(axis, theme.muted().bg(bg)),
                ]),
            );
            continue;
        }
        let step = &steps[row - offset];
        let (glyph, tone) = match step.status {
            Some(StepStatus::Success) => ("✓", Tone::Success),
            Some(StepStatus::Failure) => ("✗", Tone::Error),
            Some(StepStatus::InProgress) => ("●", Tone::Info),
            Some(StepStatus::Skipped) => ("↷", Tone::Muted),
            None => ("·", Tone::Muted),
        };
        let mut bar = vec![' '; bar_w];
        if let Some(s) = step.start_time
            && start.is_finite()
        {
            let e = step.end_time.unwrap_or(now);
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss
            )] // bounded by bar_w
            let (a, b) = (
                (((s - start) / span) * bar_w as f64) as usize,
                ((((e - start) / span) * bar_w as f64).ceil() as usize).max(1),
            );
            for c in bar.iter_mut().take(b.min(bar_w)).skip(a.min(bar_w - 1)) {
                *c = '━';
            }
        }
        let took = step
            .start_time
            .map_or_default(|s| duration(step.end_time.unwrap_or(now) - s));
        let retries = if step.attempts.len() > 1 {
            format!(" ×{}", step.attempts.len())
        } else {
            String::new()
        };
        ui::put(
            cx,
            r.x,
            y,
            r.width,
            &Line::from_spans(vec![
                Span::styled(format!("{glyph} "), theme.tone_text(tone).bg(bg)),
                Span::styled(
                    ui::pad(&format!("{}{retries}", step.step_key), name_w),
                    if is_sel {
                        strong(theme).bg(bg)
                    } else {
                        theme.text().bg(bg)
                    },
                ),
                Span::styled(
                    bar.into_iter().collect::<String>(),
                    theme.tone_text(tone).bg(bg),
                ),
                Span::styled(format!(" {took:>7}"), theme.muted().bg(bg)),
            ]),
        );
    }
}

const fn level_style(theme: &Theme, level: LogLevel, failure: bool) -> Style {
    if failure {
        return theme.tone_text(Tone::Error).add_modifier(Modifier::BOLD);
    }
    match level {
        LogLevel::Debug => theme.muted(),
        LogLevel::Info => theme.tone_text(Tone::Info),
        LogLevel::Warning => theme.tone_text(Tone::Warning),
        LogLevel::Error | LogLevel::Critical => theme.tone_text(Tone::Error),
    }
}

/// The run's summary and its steps as a timeline (row 0 is "all steps").
pub(super) fn steps(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    super::pane_region(app, Focus::List, area);
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let tick = app.tick;
    let focused = app.focus == Focus::List;
    let Some(page) = app.runs.page.as_ref() else {
        return;
    };
    let title = Line::from_spans(vec![
        Span::styled(
            format!("▶ Run {}", &page.run_id[..8.min(page.run_id.len())]),
            theme.title().bg(bg),
        ),
        Span::styled(
            page.detail
                .data
                .as_ref()
                .map_or_default(|d| format!("  {}", d.summary.target())),
            theme.muted().bg(bg),
        ),
    ]);
    let Some(inner) =
        super::panes::body(app, cx, crate::panes::PaneId::RunSteps, area, Some(&title))
    else {
        return;
    };
    let Some(detail) = page.detail.data.clone() else {
        placeholder(
            cx,
            inner,
            &theme,
            tick,
            page.detail.loading,
            page.detail.error.as_deref(),
            "",
        );
        return;
    };
    let step_cursor = page.step_cursor;
    // Summary on top (at most half the pane), then the steps.
    let summary = summary_lines(&theme, &detail, inner.width);
    let summary_h = u16::try_from(summary.len())
        .unwrap_or(u16::MAX)
        .min(inner.height / 2);
    for (i, line) in summary.iter().take(usize::from(summary_h)).enumerate() {
        ui::put(
            cx,
            inner.x,
            inner.y + u16::try_from(i).unwrap_or(0),
            inner.width,
            line,
        );
    }
    let top = inner.y + summary_h + 1;
    let steps_area = Rect::new(
        inner.x,
        top,
        inner.width,
        inner.bottom().saturating_sub(top),
    );
    if steps_area.height == 0 {
        return;
    }
    timeline(cx, steps_area, &theme, &detail, Some(step_cursor), focused);
    // Mirrors `timeline`'s scrolling: row 0 is "all steps".
    let height = usize::from(steps_area.height);
    let first = step_cursor.saturating_sub(height.saturating_sub(1));
    app.regions
        .borrow_mut()
        .lists
        .push(crate::state::ListRegion {
            kind: ListKind::RunSteps,
            rect: steps_area,
            first,
            len: detail.step_stats.len() + 1,
        });
}

/// The run's event log (or a step's captured output).
#[allow(clippy::too_many_lines)] // header, then the rows
pub(super) fn log(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    super::pane_region(app, Focus::Detail, area);
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let tick = app.tick;
    let focused = app.focus == Focus::Detail;
    let steps_shown = app.panes.shows(crate::panes::PaneId::RunSteps);
    let compute_help = {
        use crate::keymap::Action;
        let key = |a| app.keymap.key(a);
        [
            key(Action::Stream).map(|k| format!("{k} switches stream")),
            key(Action::Escape).map(|k| format!("{k} closes")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
    };
    let Some(page) = app.runs.page.as_ref() else {
        return;
    };
    // Without the steps pane beside it, the log names the run.
    let mut title = vec![Span::styled("≡ Log", theme.title().bg(bg))];
    if !steps_shown {
        title.push(Span::styled(
            format!("  run {}", &page.run_id[..8.min(page.run_id.len())]),
            theme.muted().bg(bg),
        ));
        if let Some(status) = page.status() {
            title.push(Span::styled(
                format!("  {} {}", run_glyph(status), status.label()),
                theme.tone_text(run_tone(status)).bg(bg),
            ));
        }
    }
    let title = Line::from_spans(title);
    let Some(log_area) =
        super::panes::body(app, cx, crate::panes::PaneId::RunPage, area, Some(&title))
    else {
        return;
    };
    if log_area.height < 2 {
        return;
    }
    let Some(page) = app.runs.page.as_mut() else {
        return;
    };
    let filtered = page.filtered();
    let mut header = vec![Span::styled(
        format!("{}/{}  ", filtered.len(), page.events.len()),
        theme.muted().bg(bg),
    )];
    if let Some(step) = &page.step {
        header.push(Span::styled(
            format!(" step:{step} "),
            theme.badge(Tone::Special),
        ));
        header.push(Span::styled(" ", Style::new().bg(bg)));
    }
    if page.level > LogLevel::Debug {
        header.push(Span::styled(
            format!(" ≥{} ", page.level.label()),
            theme.badge(Tone::Info),
        ));
        header.push(Span::styled(" ", Style::new().bg(bg)));
    }
    if page.errors_only {
        header.push(Span::styled(" errors ", theme.badge(Tone::Error)));
        header.push(Span::styled(" ", Style::new().bg(bg)));
    }
    if page.follow {
        header.push(Span::styled(" follow ", theme.badge(Tone::Success)));
        header.push(Span::styled(" ", Style::new().bg(bg)));
    }
    if page.logs_loading {
        header.push(Span::styled(
            format!("{} ", ui::spinner(tick)),
            theme.accent().bg(bg),
        ));
    }
    if let Some(e) = &page.logs_error {
        header.push(Span::styled(
            format!("⚠ {e}"),
            theme.tone_text(Tone::Error).bg(bg),
        ));
    }
    ui::put(
        cx,
        log_area.x,
        log_area.y,
        log_area.width,
        &Line::from_spans(header),
    );
    let lines_area = Rect::new(
        log_area.x,
        log_area.y + 1,
        log_area.width,
        log_area.height - 1,
    );

    if page.compute.is_some() {
        compute(cx, lines_area, &theme, tick, page, &compute_help);
        return;
    }
    page.log_rows = usize::from(lines_area.height.max(1));
    if filtered.is_empty() {
        placeholder(
            cx,
            lines_area,
            &theme,
            tick,
            page.logs_loading,
            None,
            "No events match",
        );
        return;
    }
    page.log_cursor = page.log_cursor.min(filtered.len() - 1);
    let height = page.log_rows;
    let first = if page.follow {
        filtered.len().saturating_sub(height)
    } else {
        page.log_cursor
            .saturating_sub(height / 2)
            .min(filtered.len().saturating_sub(height))
    };
    {
        let mut regions = app.regions.borrow_mut();
        regions.lists.push(crate::state::ListRegion {
            kind: ListKind::RunLogs,
            rect: lines_area,
            first,
            len: filtered.len(),
        });
    }
    let msg_x = 9 + 6 + 1;
    for (row, index) in filtered.iter().enumerate().skip(first).take(height) {
        let event = &page.events[*index];
        let y = lines_area.y + u16::try_from(row - first).unwrap_or(0);
        let selected = row == page.log_cursor && !page.follow;
        let rbg = row_bg(&theme, selected, focused);
        let r = Rect::new(lines_area.x, y, lines_area.width, 1);
        ui::fill(cx, r, Style::new().bg(rbg));
        let when = event.epoch_secs().map_or_default(clock);
        let failure = event.is_failure();
        let step = event.step_key.as_deref().unwrap_or("");
        let step_w = if r.width > 120 { 24 } else { 0 };
        let mut message = event.message.lines().next().unwrap_or_default().to_owned();
        if message.is_empty() {
            event.kind().clone_into(&mut message);
        }
        if let Some(error) = &event.error {
            message = format!(
                "{message} — {}",
                error.message.lines().next().unwrap_or_default()
            );
        }
        // A taste of the metadata (enter shows all of it).
        if !event.metadata_entries.is_empty() {
            let taste = event
                .metadata_entries
                .iter()
                .take(3)
                .map(|m| {
                    format!(
                        "{}={}",
                        m.label,
                        m.value().lines().next().unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            message = format!("{message} · {taste}");
        }
        let mut spans = vec![
            Span::styled(format!("{when:<9}"), theme.muted().bg(rbg)),
            Span::styled(
                format!("{:<6}", event.level.label()),
                level_style(&theme, event.level, failure).bg(rbg),
            ),
        ];
        if step_w > 0 {
            spans.push(Span::styled(ui::pad(step, step_w), theme.muted().bg(rbg)));
            spans.push(Span::styled(" ", Style::new().bg(rbg)));
        }
        let msg_w = usize::from(r.width).saturating_sub(msg_x + step_w + 1);
        spans.push(Span::styled(
            ui::ellipsize(&message, msg_w),
            if failure {
                theme.tone_text(Tone::Error).bg(rbg)
            } else {
                theme.text().bg(rbg)
            },
        ));
        ui::put(cx, r.x, y, r.width, &Line::from_spans(spans));
    }
}

fn compute(
    cx: &mut PaintCx<'_, '_>,
    area: Rect,
    theme: &Theme,
    tick: u64,
    page: &RunPage,
    help: &str,
) {
    let bg = panel_bg(theme);
    let Some((step, logs)) = &page.compute else {
        return;
    };
    let label = match page.stream {
        Stream::Stdout => "stdout",
        Stream::Stderr => "stderr",
    };
    ui::put(
        cx,
        area.x,
        area.y,
        area.width,
        &Line::from_spans(vec![
            Span::styled(format!(" {label} "), theme.badge(Tone::Special)),
            Span::styled(format!("  {step}   {help}"), theme.muted().bg(bg)),
        ]),
    );
    let body = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    let Some(data) = &logs.data else {
        placeholder(
            cx,
            body,
            theme,
            tick,
            logs.loading,
            logs.error.as_deref(),
            "",
        );
        return;
    };
    let text = match page.stream {
        Stream::Stdout => data.stdout.as_deref(),
        Stream::Stderr => data.stderr.as_deref(),
    }
    .unwrap_or("");
    if text.trim().is_empty() {
        placeholder(
            cx,
            body,
            theme,
            tick,
            false,
            None,
            &format!("No {label} captured (try s)"),
        );
        return;
    }
    let mut decoder = bmux_tui::ansi::AnsiLog::new(20_000, 2_000);
    decoder.push(text.as_bytes());
    decoder.finish();
    let lines = decoder.lines();
    let height = usize::from(body.height);
    let end = lines.len().saturating_sub(page.compute_scroll);
    let start = end.saturating_sub(height);
    for (i, line) in lines[start..end].iter().enumerate() {
        let y = body.y + u16::try_from(i).unwrap_or(0);
        ui::fill(
            cx,
            Rect::new(body.x, y, body.width, 1),
            Style::new().bg(color(theme.bg)),
        );
        ui::put(cx, body.x, y, body.width, line);
    }
}
