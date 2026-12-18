//! Sensors and schedules with their ticks.

use bdag_client::models::format::{ago, duration, now};
use bdag_client::models::{InstigationStatus, InstigationType};
use bdag_theme::Tone;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::Style;
use bmux_tui::text::{Line, Span};
use bmux_tui_components::uniform_list::UniformList;

use super::{panel_bg, placeholder, row_bg, strong, tick_tone};
use crate::state::{App, Focus, ListKind};
use crate::ui;

const fn kind_label(kind: InstigationType) -> &'static str {
    match kind {
        InstigationType::Schedule => "schedule",
        InstigationType::Sensor => "sensor",
        InstigationType::AutoMaterialize => "automation",
    }
}

#[allow(clippy::too_many_lines)] // one list painter, rows inline
pub(super) fn list(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    super::pane_region(app, Focus::List, area);
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let focused = app.focus == Focus::List;
    let visible = app.visible_instigators();
    let running = app.automation.list.data.as_ref().map_or(0, |all| {
        all.iter()
            .filter(|i| i.status == InstigationStatus::Running)
            .count()
    });
    let title = Line::from_spans(vec![
        Span::styled("⟳ Automation", theme.title().bg(bg)),
        Span::styled(
            format!("  {} shown · {running} on", visible.len()),
            theme.muted().bg(bg),
        ),
    ]);
    let Some(inner) = super::panes::body(
        app,
        cx,
        crate::panes::PaneId::Automation,
        area,
        Some(&title),
    ) else {
        return;
    };
    app.viewport_rows = usize::from(inner.height.max(1));
    let Some(all) = app.automation.list.data.clone() else {
        placeholder(
            cx,
            inner,
            &theme,
            app.tick,
            app.automation.list.loading || app.automation.list.error.is_none(),
            app.automation.list.error.as_deref(),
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
            "Nothing matches the filter",
        );
        return;
    }
    let now = now();
    let mut rows = app.automation.rows;
    UniformList::new("instigators", visible.len()).paint(
        inner,
        &mut rows,
        cx,
        |i, r, selected, cx| {
            let it = &all[visible[i]];
            let bg = row_bg(&theme, selected, focused);
            ui::fill(cx, r, Style::new().bg(bg));
            let on = it.status == InstigationStatus::Running;
            let w = usize::from(r.width);
            let tick = it.last_tick();
            let tick_text = tick.map_or_else(String::new, |t| ago(t.timestamp, now));
            let tick_tone = tick.map_or(Tone::Muted, |t| tick_tone(t.status));
            let loc_w = if w > 90 { 16 } else { 0 };
            let name_w = w.saturating_sub(2 + 6 + 10 + loc_w + 10);
            let mut spans = vec![
                Span::styled(if selected { "▌" } else { " " }, theme.accent().bg(bg)),
                Span::styled(
                    if on { "● on  " } else { "○ off " },
                    if on {
                        theme.tone_text(Tone::Success).bg(bg)
                    } else {
                        theme.muted().bg(bg)
                    },
                ),
                Span::styled(format!("{:<10}", kind_label(it.kind)), theme.muted().bg(bg)),
                Span::styled(
                    ui::pad(&it.name, name_w),
                    if selected {
                        strong(&theme).bg(bg)
                    } else {
                        theme.text().bg(bg)
                    },
                ),
            ];
            if loc_w > 0 {
                spans.push(Span::styled(
                    ui::pad(&it.address.location, loc_w),
                    theme.muted().bg(bg),
                ));
            }
            let dot = if tick.is_some() { "●" } else { " " };
            spans.push(Span::styled(
                format!("{dot} {tick_text:>7}"),
                theme.tone_text(tick_tone).bg(bg),
            ));
            ui::put(cx, r.x, r.y, r.width, &Line::from_spans(spans));
        },
    );
    app.automation.rows = rows;
    super::list_region(
        app,
        ListKind::Instigators,
        inner,
        rows.offset(),
        visible.len(),
    );
}

#[allow(clippy::too_many_lines)] // definition facts then the tick list
pub(super) fn detail(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    super::pane_region(app, Focus::Detail, area);
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let focused = app.focus == Focus::Detail;
    let Some(it) = app.selected_instigator() else {
        let Some(inner) =
            super::panes::body(app, cx, crate::panes::PaneId::AutomationDetail, area, None)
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
            "Select a sensor or schedule",
        );
        return;
    };
    let title = Line::from_spans(vec![Span::styled(it.name.clone(), theme.title().bg(bg))]);
    let Some(inner) = super::panes::body(
        app,
        cx,
        crate::panes::PaneId::AutomationDetail,
        area,
        Some(&title),
    ) else {
        return;
    };
    let now = now();
    let mut y = inner.y;
    let w = inner.width;
    let mut kv = |cx: &mut PaintCx<'_, '_>, label: &str, value: String| {
        if y < inner.bottom() {
            ui::put(
                cx,
                inner.x,
                y,
                w,
                &Line::from_spans(vec![
                    Span::styled(format!("{label:<11} "), theme.muted().bg(bg)),
                    Span::styled(value, theme.text().bg(bg)),
                ]),
            );
            y += 1;
        }
    };
    let on = it.status == InstigationStatus::Running;
    kv(
        cx,
        "state",
        if on {
            "running".to_owned()
        } else {
            "stopped".to_owned()
        },
    );
    kv(
        cx,
        "kind",
        it.sensor_type.clone().map_or_else(
            || kind_label(it.kind).to_owned(),
            |t| format!("{} ({})", kind_label(it.kind), t.to_lowercase()),
        ),
    );
    kv(cx, "location", it.address.location.clone());
    if let Some(cron) = &it.cron {
        kv(
            cx,
            "cron",
            format!("{cron}  {}", it.timezone.clone().unwrap_or_default()),
        );
    }
    if let Some(interval) = it.min_interval_secs {
        kv(
            cx,
            "interval",
            duration(f64::from(u32::try_from(interval).unwrap_or(u32::MAX))),
        );
    }
    if it.upcoming.len() > 1 {
        // The next few, with their local time.
        for (i, at) in it.upcoming.iter().enumerate() {
            kv(
                cx,
                if i == 0 { "next ticks" } else { "" },
                format!(
                    "{}  {}",
                    ago(*at, now),
                    bdag_client::models::format::timestamp(*at)
                ),
            );
        }
    } else if let Some(next) = it.next_tick {
        kv(cx, "next tick", ago(next, now));
    }
    if !it.targets.is_empty() {
        kv(cx, "targets", it.targets.join(", "));
    }
    if let Some(cursor) = &it.cursor {
        kv(
            cx,
            "cursor",
            ui::ellipsize(cursor, usize::from(w.saturating_sub(13))),
        );
    }
    if let Some(d) = &it.description {
        kv(cx, "about", d.lines().next().unwrap_or_default().to_owned());
    }
    y += 1;
    let key = format!("{}/{}", it.address.location, it.name);
    let more = app.automation.ticks.get(&key);
    let ticks = more.and_then(|t| t.data.as_ref()).unwrap_or(&it.ticks);
    if y < inner.bottom() {
        ui::section(
            cx,
            inner.x,
            y,
            w,
            &format!("TICKS ({})", ticks.len()),
            &theme,
            bg,
        );
        y += 1;
    }
    let area = Rect::new(inner.x, y, w, inner.bottom().saturating_sub(y));
    if ticks.is_empty() {
        placeholder(
            cx,
            area,
            &theme,
            app.tick,
            more.is_some_and(|m| m.loading),
            None,
            "No ticks recorded",
        );
        return;
    }
    let height = usize::from(area.height);
    let cursor = app.automation.tick_cursor.min(ticks.len() - 1);
    let first = cursor.saturating_sub(height.saturating_sub(1));
    super::list_region(app, ListKind::Ticks, area, first, ticks.len());
    for (i, t) in ticks.iter().enumerate().skip(first).take(height) {
        let ty = area.y + u16::try_from(i - first).unwrap_or(0);
        let selected = i == cursor;
        let rbg = row_bg(&theme, selected, focused);
        let r = Rect::new(area.x, ty, area.width, 1);
        ui::fill(cx, r, Style::new().bg(rbg));
        let tone = tick_tone(t.status);
        let what = tick_summary(t);
        let what_w = usize::from(r.width).saturating_sub(20);
        ui::put(
            cx,
            r.x,
            ty,
            r.width,
            &Line::from_spans(vec![
                Span::styled(
                    format!("{:<9}", format!("{:?}", t.status).to_lowercase()),
                    theme.tone_text(tone).bg(rbg),
                ),
                Span::styled(
                    format!("{:>9}  ", ago(t.timestamp, now)),
                    theme.muted().bg(rbg),
                ),
                Span::styled(ui::ellipsize(&what, what_w), theme.text().bg(rbg)),
            ]),
        );
    }
}

/// One line describing a tick's outcome.
fn tick_summary(t: &bdag_client::models::Tick) -> String {
    if let Some(e) = &t.error {
        return e.message.lines().next().unwrap_or_default().to_owned();
    }
    if let Some(s) = &t.skip_reason {
        return s.lines().next().unwrap_or_default().to_owned();
    }
    if !t.run_ids.is_empty() {
        return format!("{} run(s) requested", t.run_ids.len());
    }
    if t.requested_asset_materialization_count > 0 {
        return format!(
            "{} materializations requested",
            t.requested_asset_materialization_count
        );
    }
    String::new()
}
