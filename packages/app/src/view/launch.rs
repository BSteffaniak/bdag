//! The launch dialog (see `crate::launch`): presets, a status strip, the
//! dimensions' key lists, the typed choice, tags, config, options, and the
//! per-asset preview. Everything clickable records a [`Hit`].

use bdag_client::models::PartitionState;
use bdag_client::models::format::plural;
use bdag_client::models::partition_pick::{PartitionKind, PartitionSpace, Preset};
use bdag_theme::{Theme, Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui_components::uniform_list::UniformList;

use super::strong;
use crate::keymap::Action;
use crate::launch::{Button, Hit, Launch, Outcome, Section, state_word};
use crate::state::{App, Modal};
use crate::ui;
use crate::view::pointer;

/// Rows below the lists without notes: choice, chosen, tags, config,
/// title, options, a gap, buttons.
const FOOTER_ROWS: u16 = 8;

/// The notes under the options: derived and unpartitioned assets.
fn notes(launch: &Launch) -> Vec<String> {
    let Some(plan) = launch.plan() else {
        return Vec::new();
    };
    let mut notes = Vec::new();
    if !plan.others.is_empty() {
        notes.push(format!(
            "ⓘ partitioned {} ways: presets apply to each scheme's own partitions, one backfill \
             per scheme",
            plan.others.len() + 1
        ));
    }
    if !plan.derived.is_empty() {
        notes.push(format!(
            "ⓘ {} partitioned differently: Dagster derives their partitions from upstream",
            plural(plan.derived.len(), "asset is", "assets are")
        ));
    }
    if !plan.unpartitioned.is_empty() {
        notes.push(format!(
            "ⓘ {} unpartitioned: {} once",
            plural(plan.unpartitioned.len(), "asset is", "assets are"),
            if plan.unpartitioned.len() == 1 {
                "it runs"
            } else {
                "they run"
            }
        ));
    }
    notes
}

const fn tone(state: PartitionState) -> Tone {
    match state {
        PartitionState::Materialized => Tone::Success,
        PartitionState::Failed => Tone::Error,
        PartitionState::Missing => Tone::Muted,
        PartitionState::Materializing => Tone::Info,
    }
}

fn hit(app: &App, cx: &mut PaintCx<'_, '_>, what: Hit, rect: Rect) {
    if rect.width > 0 && rect.height > 0 {
        app.regions.borrow_mut().launch.push((what, rect));
        pointer::action(cx, rect);
    }
}

/// Render the dialog.
#[allow(clippy::too_many_lines)] // one block per part, top to bottom
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>, stage: Rect) {
    let theme = app.theme;
    let overlay = color(theme.overlay);
    let Some(Modal::Launch(launch)) = app.modal.as_ref() else {
        return;
    };
    let area = ui::center(
        stage,
        stage.width.saturating_sub(4).min(116),
        stage.height.saturating_sub(2).min(38),
    );
    pointer::backdrop(cx, stage);
    app.regions.borrow_mut().modal = Some(area);
    ui::shadow(cx, area, &theme);
    let title = format!(
        " Materialize {} ",
        plural(launch.assets.len(), "asset", "assets")
    );
    let inner = super::modals::frame(cx, area, &theme, &title);
    if inner.height < 12 || inner.width < 40 {
        ui::put_str(
            cx,
            inner.x,
            inner.y,
            inner.width,
            "Make the terminal larger to launch",
            theme.muted().bg(overlay),
        );
        return;
    }
    let mut y = inner.y;

    // Summary: the scheme, and how it will launch.
    let outcome = launch.outcome(app);
    let scheme = match &launch.plan {
        None => format!("{} loading partitions…", ui::spinner(app.tick)),
        Some(Err(e)) => e.clone(),
        Some(Ok(plan)) => format!(
            "{} · {}",
            plan.anchor
                .description
                .lines()
                .next()
                .unwrap_or_default()
                .trim(),
            plural(plan.anchor.partitions.len(), "partition", "partitions")
        ),
    };
    let (verdict, verdict_style) = match &outcome {
        Ok(Outcome::Run(key)) => (format!("→ 1 run of {key}"), theme.accent().bg(overlay)),
        Ok(Outcome::Backfill { partitions, runs }) => (
            format!(
                "→ backfill · {} · {}",
                plural(*partitions, "partition", "partitions"),
                plural(*runs, "run", "runs")
            ),
            theme.accent().bg(overlay),
        ),
        Err(e) => (e.clone(), theme.tone_text(Tone::Warning).bg(overlay)),
    };
    let vw = ui::width_of(&verdict).min(inner.width / 2);
    let scheme_style = if matches!(launch.plan, Some(Err(_))) {
        theme.tone_text(Tone::Error).bg(overlay)
    } else {
        theme.muted().bg(overlay)
    };
    // After a failed load: the error, and a way to try again.
    let retry = matches!(launch.plan, Some(Err(_))).then(|| {
        app.keymap
            .key(Action::LaunchRetry)
            .map_or_else(|| " retry ".to_owned(), |k| format!(" retry ({k}) "))
    });
    let retry_w = retry.as_deref().map_or(0, |r| ui::width_of(r) + 1);
    let room = inner.width.saturating_sub(vw + 2 + retry_w);
    ui::put_str(
        cx,
        inner.x,
        y,
        room,
        &ui::ellipsize(&scheme, usize::from(room)),
        scheme_style,
    );
    if let Some(retry) = &retry {
        let rx = inner.x + room.min(ui::width_of(&scheme)) + 1;
        let rw = ui::width_of(retry);
        ui::put_str(cx, rx, y, rw, retry, theme.key());
        hit(app, cx, Hit::Retry, Rect::new(rx, y, rw, 1));
    }
    ui::put_str(
        cx,
        inner.right() - vw,
        y,
        vw,
        &ui::ellipsize(&verdict, usize::from(vw)),
        verdict_style.add_modifier(Modifier::BOLD),
    );
    y += 2;

    // Presets.
    let mut x = inner.x;
    marker(cx, &theme, inner.x, y, launch.focus == Section::Presets);
    x += 2;
    for (i, preset) in Preset::ALL.iter().enumerate() {
        // Across every scheme when there are several.
        let n = launch.plan().map(|plan| match preset {
            Preset::Custom => usize::MAX,
            preset => plan.preset_count(&bdag_client::models::partition_pick::Pick {
                preset: *preset,
                ..bdag_client::models::partition_pick::Pick::default()
            }),
        });
        let label = match n {
            Some(n) if n != usize::MAX => format!(" {} {n} ", preset.label()),
            _ => format!(" {} ", preset.label()),
        };
        let active = launch.pick.preset == *preset;
        let cursor = launch.focus == Section::Presets && launch.preset_cursor == i;
        let style = if active {
            Style::new()
                .fg(color(theme.bg))
                .bg(color(theme.accent))
                .add_modifier(Modifier::BOLD)
        } else if cursor {
            theme.text().bg(color(theme.selection))
        } else {
            theme.text().bg(color(theme.raised))
        };
        let cw = ui::width_of(&label);
        if x + cw > inner.right() {
            break;
        }
        ui::put_str(cx, x, y, cw, &label, style);
        hit(app, cx, Hit::Preset(*preset), Rect::new(x, y, cw, 1));
        x += cw + 1;
    }
    y += 2;

    let reserved = FOOTER_ROWS + u16::try_from(notes(launch).len()).unwrap_or(0);
    let Some(plan) = launch.plan() else {
        footer(app, cx, inner, inner.bottom().saturating_sub(reserved));
        return;
    };
    let space = &plan.anchor;
    let lists_bottom = inner.bottom().saturating_sub(reserved);

    if launch.preview {
        preview(
            app,
            cx,
            Rect::new(inner.x, y, inner.width, lists_bottom.saturating_sub(y)),
        );
    } else {
        // The status strip (one dimension).
        if space.dimensions.len() == 1 && y + 3 < lists_bottom {
            strip(
                app,
                cx,
                launch,
                space,
                Rect::new(inner.x + 2, y, inner.width - 2, 1),
            );
            y += 2;
        }
        let height = lists_bottom.saturating_sub(y);
        if space.dimensions.len() == 2 {
            let half = inner.width / 2;
            list(app, cx, 0, Rect::new(inner.x, y, half - 1, height));
            list(
                app,
                cx,
                1,
                Rect::new(inner.x + half + 1, y, inner.width - half - 1, height),
            );
        } else {
            list(app, cx, 0, Rect::new(inner.x, y, inner.width, height));
        }
    }
    footer(app, cx, inner, lists_bottom);
}

/// `▌` beside the focused part.
fn marker(cx: &mut PaintCx<'_, '_>, theme: &Theme, x: u16, y: u16, on: bool) {
    let overlay = color(theme.overlay);
    ui::put_str(
        cx,
        x,
        y,
        1,
        if on { "▌" } else { " " },
        theme.accent().bg(overlay),
    );
}

/// One cell per partition, or per bucket of them when there are more than
/// fit: the worst status shows, chosen cells are full blocks, the cursor's
/// cell is underlined.
fn strip(app: &App, cx: &mut PaintCx<'_, '_>, launch: &Launch, space: &PartitionSpace, row: Rect) {
    let theme = app.theme;
    let overlay = color(theme.overlay);
    let n = space.partitions.len();
    if n == 0 || row.width == 0 {
        return;
    }
    let cells = usize::from(row.width).min(n);
    let per = n.div_ceil(cells);
    // Few partitions get wider cells (up to four columns each).
    let cell_w = (usize::from(row.width) / cells).clamp(1, 4);
    let chosen: std::collections::BTreeSet<usize> = launch.positions().into_iter().collect();
    let cursor = launch.lists[0].selected;
    for c in 0..cells {
        let first = c * per;
        if first >= n {
            break;
        }
        let last = (first + per).min(n);
        let worst = space.partitions[first..last]
            .iter()
            .map(|p| p.state)
            .max_by_key(|s| match s {
                PartitionState::Materialized => 0,
                PartitionState::Materializing => 1,
                PartitionState::Missing => 2,
                PartitionState::Failed => 3,
            })
            .unwrap_or(PartitionState::Missing);
        let any = (first..last).any(|i| chosen.contains(&i));
        let mut style = Style::new()
            .fg(theme.tone_text(tone(worst)).fg.unwrap_or_default())
            .bg(overlay);
        if (first..last).contains(&cursor) && launch.focus == Section::List(0) {
            style = style.add_modifier(Modifier::UNDERLINE);
        }
        let x = row.x + u16::try_from(c * cell_w).unwrap_or(0);
        let w = u16::try_from(cell_w).unwrap_or(1);
        // A gap between wide cells keeps them countable.
        let glyph = if any { "█" } else { "▁" };
        let text = if cell_w > 1 {
            format!("{} ", glyph.repeat(cell_w - 1))
        } else {
            glyph.to_owned()
        };
        ui::put_str(cx, x, row.y, w, &text, style);
        hit(
            app,
            cx,
            Hit::Strip(first, last - first),
            Rect::new(x, row.y, w, 1),
        );
    }
    // Ends of the strip under it.
    let (Some(a), Some(b)) = (space.partitions.first(), space.partitions.last()) else {
        return;
    };
    let ends = Line::from_spans(vec![Span::styled(a.key.clone(), theme.muted().bg(overlay))]);
    ui::put(cx, row.x, row.y + 1, row.width, &ends);
    let bw = ui::width_of(&b.key);
    if row.width > bw + ui::width_of(&a.key) + 2 {
        ui::put_str(
            cx,
            row.right() - bw,
            row.y + 1,
            bw,
            &b.key,
            theme.muted().bg(overlay),
        );
    }
}

/// A dimension's keys with checkboxes and status.
#[allow(clippy::too_many_lines)] // header, then the list's rows
fn list(app: &mut App, cx: &mut PaintCx<'_, '_>, dim: usize, area: Rect) {
    let theme = app.theme;
    let overlay = color(theme.overlay);
    let Some(Modal::Launch(launch)) = app.modal.as_ref() else {
        return;
    };
    let Some(plan) = launch.plan() else { return };
    let space = &plan.anchor;
    let Some(dimension) = space.dimensions.get(dim) else {
        return;
    };
    if area.height < 2 {
        return;
    }
    let focused = launch.focus == Section::List(dim);
    marker(cx, &theme, area.x, area.y, focused);
    // Header: the dimension, and "add a partition" for dynamic ones.
    let mut header = format!(
        "{} · {}",
        if space.dimensions.len() == 2 {
            dimension.name.clone()
        } else {
            match dimension.kind {
                PartitionKind::TimeWindow => "time windows".to_owned(),
                PartitionKind::Dynamic => "dynamic".to_owned(),
                _ => "partitions".to_owned(),
            }
        },
        dimension.keys.len()
    );
    if dimension.keys.is_empty() {
        header.push_str(" (none yet)");
    }
    ui::put_str(
        cx,
        area.x + 2,
        area.y,
        area.width.saturating_sub(2),
        &header,
        theme.muted().bg(overlay),
    );
    if dimension.kind == PartitionKind::Dynamic {
        let add = app
            .keymap
            .key(Action::LaunchAddKey)
            .map_or_else(|| " ＋ add ".to_owned(), |k| format!(" ＋ add ({k}) "));
        let aw = ui::width_of(&add);
        if area.width > aw + ui::width_of(&header) + 4 {
            let x = area.right() - aw;
            ui::put_str(cx, x, area.y, aw, &add, theme.key());
            hit(app, cx, Hit::AddKey, Rect::new(x, area.y, aw, 1));
        }
    }
    let rows = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
    let checks = launch.checks(dim);
    let states: Vec<Option<PartitionState>> = if space.dimensions.len() == 1 {
        space.partitions.iter().map(|p| Some(p.state)).collect()
    } else {
        vec![None; dimension.keys.len()]
    };
    let keys = dimension.keys.clone();
    let mut hits: Vec<(Hit, Rect)> = Vec::new();
    let Some(Modal::Launch(launch)) = app.modal.as_mut() else {
        return;
    };
    let state = &mut launch.lists[dim];
    UniformList::new(if dim == 0 { "launch-0" } else { "launch-1" }, keys.len()).paint(
        rows,
        state,
        cx,
        |i, r, selected, cx| {
            let bg = if selected && focused {
                color(theme.selection)
            } else {
                overlay
            };
            ui::fill(cx, r, Style::new().bg(bg));
            let (box_, box_style) = match checks.get(i).copied().flatten() {
                Some(true) => ("[x] ", theme.accent().bg(bg)),
                Some(false) => ("[-] ", theme.accent().bg(bg)),
                None => ("[ ] ", theme.muted().bg(bg)),
            };
            let mut spans = vec![
                Span::styled("  ", Style::new().bg(bg)),
                Span::styled(box_, box_style),
                Span::styled(
                    keys[i].clone(),
                    if selected && focused {
                        strong(&theme).bg(bg)
                    } else {
                        theme.text().bg(bg)
                    },
                ),
            ];
            if let Some(Some(s)) = states.get(i) {
                spans.push(Span::styled(
                    format!("  {}", state_word(*s)),
                    theme.tone_text(tone(*s)).bg(bg),
                ));
            }
            ui::put(cx, r.x, r.y, r.width, &Line::from_spans(spans));
            hits.push((Hit::Row(dim, i), r));
        },
    );
    for (what, rect) in hits {
        hit(app, cx, what, rect);
    }
}

/// What each asset gets, instead of the lists.
fn preview(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let overlay = color(theme.overlay);
    let Some(Modal::Launch(launch)) = app.modal.as_ref() else {
        return;
    };
    let Some(plan) = launch.plan() else { return };
    let chosen = launch.positions();
    let mut lines: Vec<Line> = vec![Line::from_spans(vec![Span::styled(
        format!(
            "{:<44} {:>10} {:>8} {:>8} {:>6}",
            "asset", "partitions", "failed", "missing", "runs"
        ),
        theme.muted().bg(overlay).add_modifier(Modifier::BOLD),
    )])];
    for space in &plan.spaces {
        let name = space.asset.to_slash();
        if plan.anchored.contains(&name) {
            let counts = space.counts(&chosen);
            lines.push(Line::from_spans(vec![Span::styled(
                format!(
                    "{:<44} {:>10} {:>8} {:>8} {:>6}",
                    ui::ellipsize(&name, 44),
                    chosen.len(),
                    counts.failed,
                    counts.missing,
                    space.runs(chosen.len())
                ),
                theme.text().bg(overlay),
            )]));
        } else {
            lines.push(Line::from_spans(vec![
                Span::styled(
                    format!("{:<44} ", ui::ellipsize(&name, 44)),
                    theme.text().bg(overlay),
                ),
                Span::styled(
                    "partitions derived from upstream",
                    theme.muted().bg(overlay).add_modifier(Modifier::ITALIC),
                ),
            ]));
        }
    }
    for name in &plan.unpartitioned {
        lines.push(Line::from_spans(vec![
            Span::styled(
                format!("{:<44} ", ui::ellipsize(name, 44)),
                theme.text().bg(overlay),
            ),
            Span::styled("unpartitioned: runs once", theme.muted().bg(overlay)),
        ]));
    }
    for (line, y) in lines.iter().zip(area.y..area.bottom()) {
        ui::put(cx, area.x + 2, y, area.width.saturating_sub(2), line);
    }
}

/// The typed choice, chosen counts, tags, config, title, options, notes,
/// and buttons, from `top` down.
#[allow(clippy::too_many_lines)] // one row after another
fn footer(app: &App, cx: &mut PaintCx<'_, '_>, inner: Rect, top: u16) {
    let theme = app.theme;
    let overlay = color(theme.overlay);
    let Some(Modal::Launch(launch)) = app.modal.as_ref() else {
        return;
    };
    let mut y = top;
    let label_w: u16 = 9;
    let field_row = |cx: &mut PaintCx<'_, '_>,
                     y: u16,
                     section: Section,
                     label: &str,
                     field: &crate::field::TextField| {
        let focused = launch.focus == section;
        marker(cx, &theme, inner.x, y, focused);
        ui::put_str(
            cx,
            inner.x + 2,
            y,
            label_w,
            label,
            theme.muted().bg(overlay),
        );
        let x = inner.x + 2 + label_w;
        let width = inner.right().saturating_sub(x);
        let (spans, bar) = if focused {
            ui::field_or_placeholder(
                field,
                theme.text().bg(overlay),
                theme.muted().bg(overlay),
                theme.accent().bg(overlay),
            )
        } else if field.is_empty() {
            (
                vec![Span::styled(
                    field.placeholder.clone(),
                    theme.muted().bg(overlay),
                )],
                None,
            )
        } else {
            ui::field_spans(field, theme.text().bg(overlay), None)
        };
        ui::put(cx, x, y, width, &Line::from_spans(spans));
        if focused {
            ui::field_region(&app.regions, x, y, width, bar);
        }
        (x, width)
    };

    if launch.plan().is_some() {
        // The typed choice, with suggestions or why it did not apply.
        let label = if launch.adding {
            "new key"
        } else if launch.choice_dim == 1 {
            "type (2)"
        } else {
            "type"
        };
        let (x, width) = field_row(cx, y, Section::Choice, label, &launch.choice);
        hit(
            app,
            cx,
            Hit::Section(Section::Choice),
            Rect::new(inner.x, y, x - inner.x, 1),
        );
        let note = launch.error.as_ref().map_or_else(
            || {
                let s = launch.suggestions();
                (!s.is_empty()).then(|| (s.join("  "), theme.muted().bg(overlay)))
            },
            |e| Some((e.clone(), theme.tone_text(Tone::Error).bg(overlay))),
        );
        if let Some((text, style)) = note {
            let used = ui::width_of(launch.choice.value())
                .max(ui::width_of(&launch.choice.placeholder))
                + 4;
            if width > used + 10 {
                ui::put_str(
                    cx,
                    x + used,
                    y,
                    width - used,
                    &ui::ellipsize(&text, usize::from(width - used)),
                    style,
                );
            }
        }
        y += 1;
        let c = launch.counts();
        let chosen = launch.positions().len();
        ui::put_str(
            cx,
            inner.x + 2 + label_w,
            y,
            inner.width.saturating_sub(2 + label_w),
            &format!(
                "{} chosen · {} failed · {} missing · {} materialized",
                chosen, c.failed, c.missing, c.materialized
            ),
            theme.muted().bg(overlay),
        );
    }
    y += 1;
    for (section, label, field) in [
        (Section::Tags, "tags", &launch.tags),
        (Section::Config, "config", &launch.config),
        (Section::Title, "title", &launch.title),
    ] {
        let (x, _) = field_row(cx, y, section, label, field);
        hit(
            app,
            cx,
            Hit::Section(section),
            Rect::new(inner.x, y, inner.right() - inner.x, 1),
        );
        let _ = x;
        y += 1;
    }
    // Options.
    let mut x = inner.x;
    for (section, on, label) in [
        (
            Section::OnlyFailedOrMissing,
            launch.pick.only_failed_or_missing,
            "only failed and missing within the choice",
        ),
        (
            Section::ForceBackfill,
            launch.force_backfill,
            "always launch a backfill",
        ),
    ] {
        marker(cx, &theme, x, y, launch.focus == section);
        let text = format!("{} {label}", if on { "[x]" } else { "[ ]" });
        let tw = ui::width_of(&text);
        ui::put_str(cx, x + 2, y, tw, &text, theme.text().bg(overlay));
        hit(app, cx, Hit::Section(section), Rect::new(x, y, tw + 2, 1));
        x += tw + 5;
    }
    y += 1;
    // Notes: derived and unpartitioned assets.
    {
        for note in &notes(launch) {
            ui::put_str(
                cx,
                inner.x + 2,
                y,
                inner.width.saturating_sub(2),
                &ui::ellipsize(note, usize::from(inner.width.saturating_sub(2))),
                theme.tone_text(Tone::Info).bg(overlay),
            );
            y += 1;
        }
    }
    // Buttons on the last row, key hints beside them.
    let row = inner.bottom() - 1;
    let buttons: Vec<(Button, String)> = Button::ALL
        .iter()
        .map(|b| {
            let label = match b {
                Button::Preview if launch.preview => "Lists",
                Button::Preview => "Preview",
                Button::Cancel => "Cancel",
                Button::Launch => "Launch",
            };
            (*b, format!(" {label} "))
        })
        .collect();
    let bw: u16 = buttons.iter().map(|(_, t)| ui::width_of(t) + 1).sum();
    let mut bx = inner.right().saturating_sub(bw);
    for (button, text) in &buttons {
        let tw = ui::width_of(text);
        let style = match button {
            Button::Launch if launch.outcome(app).is_ok() => Style::new()
                .fg(color(theme.bg))
                .bg(color(theme.accent))
                .add_modifier(Modifier::BOLD),
            _ if launch.focus == Section::Buttons => theme.text().bg(color(theme.selection)),
            _ => theme.text().bg(color(theme.raised)),
        };
        ui::put_str(cx, bx, row, tw, text, style);
        hit(app, cx, Hit::Button(*button), Rect::new(bx, row, tw, 1));
        bx += tw + 1;
    }
    super::chrome::action_hints(
        app,
        cx,
        Rect::new(inner.x, row, inner.width.saturating_sub(bw + 1), 1),
        &[
            (Action::LaunchNext, "next"),
            (Action::LaunchToggle, "choose"),
            (Action::LaunchType, "type"),
            (Action::LaunchPreview, "preview"),
            (Action::LaunchGo, "launch"),
        ],
        overlay,
    );
}
