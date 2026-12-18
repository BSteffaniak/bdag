//! Backfills with per-asset progress.

use bdag_client::models::format::{ago, duration, now, timestamp};
use bdag_theme::Tone;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::Style;
use bmux_tui::text::{Line, Span};
use bmux_tui_components::uniform_list::UniformList;

use super::{backfill_tone, panel_bg, placeholder, row_bg, strong};
use crate::state::{App, Focus, ListKind};
use crate::ui;

/// A compact `▰▰▰▱▱` bar: done, failed, running, rest.
fn bar(done: u64, failed: u64, running: u64, total: u64, width: usize) -> [(String, Tone); 4] {
    let total = total.max(1);
    let cells =
        |n: u64| -> usize { usize::try_from(n.saturating_mul(width as u64) / total).unwrap_or(0) };
    let (d, f, r) = (cells(done), cells(failed), cells(running));
    let rest = width.saturating_sub(d + f + r);
    [
        ("▰".repeat(d), Tone::Success),
        ("▰".repeat(f), Tone::Error),
        ("▰".repeat(r), Tone::Info),
        ("▱".repeat(rest), Tone::Muted),
    ]
}

pub(super) fn list(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    super::pane_region(app, Focus::List, area);
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let focused = app.focus != Focus::Assistant;
    let count = app.backfills.list.data.as_ref().map_or(0, Vec::len);
    let title = Line::from_spans(vec![
        Span::styled("▤ Backfills", theme.title().bg(bg)),
        Span::styled(format!("  {count}"), theme.muted().bg(bg)),
    ]);
    let Some(inner) =
        super::panes::body(app, cx, crate::panes::PaneId::Backfills, area, Some(&title))
    else {
        return;
    };
    app.viewport_rows = usize::from(inner.height.max(1));
    let Some(all) = app.backfills.list.data.clone() else {
        placeholder(
            cx,
            inner,
            &theme,
            app.tick,
            app.backfills.list.loading || app.backfills.list.error.is_none(),
            app.backfills.list.error.as_deref(),
            "",
        );
        return;
    };
    if all.is_empty() {
        placeholder(cx, inner, &theme, app.tick, false, None, "No backfills");
        return;
    }
    let now = now();
    let mut rows = app.backfills.rows;
    UniformList::new("backfills", all.len()).paint(inner, &mut rows, cx, |i, r, selected, cx| {
        let b = &all[i];
        let bg = row_bg(&theme, selected, focused);
        ui::fill(cx, r, Style::new().bg(bg));
        let (done, failed, running, total) = b.progress();
        let w = usize::from(r.width);
        let bar_w = 12;
        let target_w = w.saturating_sub(2 + 14 + bar_w + 10 + 9);
        let mut spans = vec![
            Span::styled(if selected { "▌" } else { " " }, theme.accent().bg(bg)),
            Span::styled(
                format!("{:<13} ", ui::ellipsize(b.status.label(), 13)),
                theme.tone_text(backfill_tone(b.status)).bg(bg),
            ),
            Span::styled(
                ui::pad(&ui::ellipsize_middle(&b.target(), target_w), target_w),
                if selected {
                    strong(&theme).bg(bg)
                } else {
                    theme.text().bg(bg)
                },
            ),
            Span::styled(" ", Style::new().bg(bg)),
        ];
        for (text, tone) in bar(done, failed, running, total, bar_w) {
            spans.push(Span::styled(text, theme.tone_text(tone).bg(bg)));
        }
        spans.push(Span::styled(
            format!(" {done:>4}/{total:<4}"),
            theme.muted().bg(bg),
        ));
        spans.push(Span::styled(
            format!("{:>8}", ago(b.timestamp, now)),
            theme.muted().bg(bg),
        ));
        ui::put(cx, r.x, r.y, r.width, &Line::from_spans(spans));
    });
    app.backfills.rows = rows;
    super::list_region(app, ListKind::Backfills, inner, rows.offset(), all.len());
}

#[allow(clippy::too_many_lines)] // a linear stack of fields
#[allow(clippy::many_single_char_names)] // (d, f, r, t) mirror done/failed/running/total
pub(super) fn detail(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let Some(b) = app.selected_backfill() else {
        let Some(inner) =
            super::panes::body(app, cx, crate::panes::PaneId::BackfillDetail, area, None)
        else {
            return;
        };
        placeholder(
            cx,
            inner,
            &theme,
            app.tick,
            false,
            None,
            "Select a backfill",
        );
        return;
    };
    let title = Line::from_spans(vec![Span::styled(
        format!("Backfill {}", b.id),
        theme.title().bg(bg),
    )]);
    let Some(inner) = super::panes::body(
        app,
        cx,
        crate::panes::PaneId::BackfillDetail,
        area,
        Some(&title),
    ) else {
        return;
    };
    let now = now();
    let mut y = inner.y;
    let w = inner.width;
    let mut kv = |cx: &mut PaintCx<'_, '_>, label: &str, value: String, tone: Option<Tone>| {
        if y < inner.bottom() {
            let style = tone.map_or_else(|| theme.text().bg(bg), |t| theme.tone_text(t).bg(bg));
            ui::put(
                cx,
                inner.x,
                y,
                w,
                &Line::from_spans(vec![
                    Span::styled(format!("{label:<11} "), theme.muted().bg(bg)),
                    Span::styled(value, style),
                ]),
            );
            y += 1;
        }
    };
    let (done, failed, running, total) = b.progress();
    kv(
        cx,
        "status",
        b.status.label().to_owned(),
        Some(backfill_tone(b.status)),
    );
    kv(
        cx,
        "progress",
        format!("{done} done · {failed} failed · {running} running · {total} total"),
        None,
    );
    kv(
        cx,
        "created",
        format!("{} ({})", ago(b.timestamp, now), timestamp(b.timestamp)),
        None,
    );
    if let Some(end) = b.end_timestamp {
        kv(cx, "took", duration(end - b.timestamp), None);
    }
    if let Some(user) = &b.user {
        kv(cx, "user", user.clone(), None);
    }
    if b.from_failure {
        kv(cx, "retry of", "failed partitions".to_owned(), None);
    }
    if let Some(e) = &b.error {
        kv(
            cx,
            "error",
            e.message.lines().next().unwrap_or_default().to_owned(),
            Some(Tone::Error),
        );
    }
    y += 1;
    let statuses = b
        .asset_backfill_data
        .as_ref()
        .map_or_default(|d| d.asset_backfill_statuses.as_slice());
    if y < inner.bottom() {
        ui::section(
            cx,
            inner.x,
            y,
            w,
            &format!("ASSETS ({})", statuses.len()),
            &theme,
            bg,
        );
        y += 1;
    }
    for s in statuses {
        if y >= inner.bottom() {
            break;
        }
        let (d, f, r, t) = s.counts();
        let bar_w = 10;
        let key_w = usize::from(w).saturating_sub(bar_w + 12);
        let mut spans = vec![Span::styled(
            ui::pad(
                &ui::ellipsize_middle(&s.asset_key().to_slash(), key_w),
                key_w,
            ),
            theme.text().bg(bg),
        )];
        spans.push(Span::styled(" ", Style::new().bg(bg)));
        for (text, tone) in bar(d, f, r, t, bar_w) {
            spans.push(Span::styled(text, theme.tone_text(tone).bg(bg)));
        }
        spans.push(Span::styled(format!(" {d}/{t}"), theme.muted().bg(bg)));
        ui::put(cx, inner.x, y, w, &Line::from_spans(spans));
        y += 1;
    }
    if statuses.is_empty() && !b.partition_status_counts.is_empty() {
        for c in &b.partition_status_counts {
            if y >= inner.bottom() {
                break;
            }
            ui::put_str(
                cx,
                inner.x,
                y,
                w,
                &format!("{:<12} {}", c.run_status.label(), c.count),
                theme.tone_text(super::run_tone(c.run_status)).bg(bg),
            );
            y += 1;
        }
    }
}
