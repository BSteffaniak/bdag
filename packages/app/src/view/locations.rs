//! Code locations and their load state.

use bdag_client::models::format::{ago, now};
use bdag_theme::Tone;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::Style;
use bmux_tui::text::{Line, Span};
use bmux_tui_components::uniform_list::UniformList;

use super::{panel_bg, placeholder, row_bg, strong};
use crate::state::{App, Focus, ListKind};
use crate::ui;

pub(super) fn list(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    super::pane_region(app, Focus::List, area);
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let focused = app.focus != Focus::Assistant;
    let title = Line::from_spans(vec![Span::styled("⌂ Code locations", theme.title().bg(bg))]);
    let Some(inner) =
        super::panes::body(app, cx, crate::panes::PaneId::Locations, area, Some(&title))
    else {
        return;
    };
    app.viewport_rows = usize::from(inner.height.max(1));
    let Some(all) = app.locations.data.clone() else {
        placeholder(
            cx,
            inner,
            &theme,
            app.tick,
            app.locations.loading || app.locations.error.is_none(),
            app.locations.error.as_deref(),
            "",
        );
        return;
    };
    let assets = app.graph().cloned();
    let now = now();
    let mut rows = app.locations_view.rows;
    UniformList::new("locations", all.len()).paint(inner, &mut rows, cx, |i, r, selected, cx| {
        let l = &all[i];
        let bg = row_bg(&theme, selected, focused);
        ui::fill(cx, r, Style::new().bg(bg));
        let (glyph, tone, state) = if l.error.is_some() {
            ("✗", Tone::Error, "failed")
        } else if l.loading {
            ("◌", Tone::Warning, "loading")
        } else {
            ("●", Tone::Success, "loaded")
        };
        let count = assets.as_ref().map_or(0, |g| {
            g.groups()
                .iter()
                .filter(|grp| grp.location == l.name)
                .map(|grp| grp.assets.len())
                .sum::<usize>()
        });
        let w = usize::from(r.width);
        let name_w = w.saturating_sub(2 + 2 + 9 + 12 + 10);
        ui::put(
            cx,
            r.x,
            r.y,
            r.width,
            &Line::from_spans(vec![
                Span::styled(if selected { "▌" } else { " " }, theme.accent().bg(bg)),
                Span::styled(format!("{glyph} "), theme.tone_text(tone).bg(bg)),
                Span::styled(
                    ui::pad(&l.name, name_w),
                    if selected {
                        strong(&theme).bg(bg)
                    } else {
                        theme.text().bg(bg)
                    },
                ),
                Span::styled(format!("{state:<9}"), theme.tone_text(tone).bg(bg)),
                Span::styled(format!("{count:>6} assets"), theme.muted().bg(bg)),
                Span::styled(format!("{:>10}", ago(l.updated, now)), theme.muted().bg(bg)),
            ]),
        );
    });
    app.locations_view.rows = rows;
    super::list_region(app, ListKind::Locations, inner, rows.offset(), all.len());
}

pub(super) fn detail(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let Some(inner) = super::panes::body(app, cx, crate::panes::PaneId::LocationDetail, area, None)
    else {
        return;
    };
    let Some(l) = app.selected_location() else {
        placeholder(
            cx,
            inner,
            &theme,
            app.tick,
            false,
            None,
            "Select a location",
        );
        return;
    };
    let mut y = inner.y;
    let w = inner.width;
    let bottom = inner.bottom();
    let put = |cx: &mut PaintCx<'_, '_>, y: &mut u16, text: String, style: Style| {
        if *y < bottom {
            ui::put_str(cx, inner.x, *y, w, &text, style);
            *y += 1;
        }
    };
    put(cx, &mut y, l.name.clone(), theme.title().bg(bg));
    put(
        cx,
        &mut y,
        format!("repositories: {}", l.repositories.join(", ")),
        theme.text().bg(bg),
    );
    put(
        cx,
        &mut y,
        format!("version key: {}", l.version_key),
        theme.muted().bg(bg),
    );
    for (name, version) in l.libraries.iter().take(6) {
        put(
            cx,
            &mut y,
            format!("  {name} {version}"),
            theme.muted().bg(bg),
        );
    }
    // Jobs defined here: a click (or the palette) launches one.
    let jobs: Vec<&bdag_client::models::JobInfo> = app
        .jobs
        .data
        .iter()
        .flatten()
        .filter(|j| j.address.location == l.name)
        .collect();
    if !jobs.is_empty() {
        y += 1;
        put(
            cx,
            &mut y,
            format!("jobs ({})", jobs.len()),
            theme.muted().bg(bg),
        );
        for job in jobs {
            let about = job
                .description
                .as_deref()
                .and_then(|d| d.lines().next())
                .map_or_default(|d| format!("  {d}"));
            if y < bottom {
                job_button(
                    app,
                    cx,
                    job,
                    Rect::new(inner.x + 2, y, w.saturating_sub(2), 1),
                );
            }
            put(
                cx,
                &mut y,
                format!("  ▶ {}{about}", job.name),
                theme.text().bg(bg),
            );
        }
    }
    if let Some(error) = &l.error {
        y += 1;
        for line in ui::wrap(&error.full_message(), usize::from(w)) {
            put(cx, &mut y, line, theme.tone_text(Tone::Error).bg(bg));
        }
        if let Some(key) = app.keymap.key(crate::keymap::Action::Open) {
            put(
                cx,
                &mut y,
                format!("{key} shows the stack trace"),
                theme.muted().bg(bg),
            );
        }
    }
}

/// Register a job's name in `row` as a button that launches it.
fn job_button(app: &App, cx: &mut PaintCx<'_, '_>, job: &bdag_client::models::JobInfo, row: Rect) {
    let rect = Rect::new(
        row.x,
        row.y,
        ui::width_of(&job.name).saturating_add(2).min(row.width),
        1,
    );
    app.regions
        .borrow_mut()
        .jobs
        .push((job.name.clone(), job.address.location.clone(), rect));
    crate::view::pointer::action(cx, rect);
}
