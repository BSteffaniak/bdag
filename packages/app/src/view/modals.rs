//! Modal overlays.

use bdag_theme::{Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui_components::uniform_list::UniformList;

use super::strong;
use crate::state::{App, Modal};
use crate::ui;

/// Help: `(section, [(keys, what)])`.
const HELP: &[(&str, &[(&str, &str)])] = &[
    (
        "Everywhere",
        &[
            (
                "1-5",
                "tabs: assets, runs, automation, backfills, locations",
            ),
            (": / ^P", "jump to anything (paste a Dagster link too)"),
            ("/", "filter the current list"),
            ("tab", "next pane"),
            ("[ ]  ^O", "back / forward"),
            ("r", "refresh"),
            ("o", "open in the web UI"),
            ("y", "copy key / id"),
            ("E", "switch environment"),
            ("^K", "assistant"),
            ("T", "cycle theme"),
            ("q  ^C", "quit"),
        ],
    ),
    (
        "Assets",
        &[
            ("i L P v", "overview, lineage, partitions, events"),
            ("m", "materialize (a partition on the partitions tab)"),
            ("f / B", "backfill failed / failed+missing partitions"),
            ("u / D", "show everything upstream / downstream"),
            ("n", "runs for the asset (and partition)"),
            ("R", "reload the asset graph"),
            ("V", "switch between the list and the lineage graph"),
            (
                "filter",
                "key:\"*orders*\" group:x location:y kind:z +key:a key:b+2 status:failed not x",
            ),
        ],
    ),
    (
        "Graph",
        &[
            ("h j k l", "move to the nearest asset that way (arrows too)"),
            (
                "scroll  + -",
                "zoom smoothly (around the pointer or the selection)",
            ),
            ("drag  H J K L", "pan"),
            (
                "0 / . / F",
                "fit everything / focus the selection / fit its lineage",
            ),
            ("click", "select; click again for details"),
            ("t", "trace: dim everything outside the selection's lineage"),
            ("enter / esc", "open / close the detail pane"),
        ],
    ),
    (
        "Runs",
        &[
            ("enter", "open a run (steps, logs)"),
            ("f", "toggle failures filter"),
            (
                "filter",
                "failure running job:x tag:k=v partition:AR <text>",
            ),
            (
                "R / A / X",
                "re-execute from failure / all steps, terminate",
            ),
            (
                "run page",
                "/ search · e errors · - level · F follow · c stdout/stderr · C config · p parent",
            ),
        ],
    ),
    (
        "Automation, backfills, locations",
        &[
            ("space", "start / stop a sensor or schedule"),
            ("enter", "ticks; on a tick: its run or details"),
            ("n", "runs launched by the sensor/schedule"),
            ("R / X", "retry failed partitions / cancel a backfill"),
            ("L", "reload a code location"),
        ],
    ),
];

/// Render the open modal.
#[allow(clippy::too_many_lines)] // one arm per modal
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>, stage: Rect) {
    let theme = app.theme;
    let overlay = color(theme.overlay);
    let env_name = app.env_name.clone();
    let envs: Vec<(String, String, bool)> = app
        .config
        .env
        .iter()
        .map(|(n, e)| (n.clone(), e.url.clone(), e.protected))
        .collect();
    let Some(modal) = app.modal.as_mut() else {
        return;
    };
    match modal {
        Modal::Help => {
            let lines: usize = HELP.iter().map(|(_, rows)| rows.len() + 2).sum();
            let h = u16::try_from(lines + 2).unwrap_or(40).min(stage.height);
            let w = 96.min(stage.width.saturating_sub(4));
            let area = ui::center(stage, w, h);
            let inner = frame(cx, area, &theme, " Keys ");
            let mut y = inner.y;
            for (section, rows) in HELP {
                if y >= inner.bottom() {
                    break;
                }
                ui::section(cx, inner.x, y, inner.width, section, &theme, overlay);
                y += 1;
                for (keys, what) in *rows {
                    if y >= inner.bottom() {
                        break;
                    }
                    ui::put(
                        cx,
                        inner.x,
                        y,
                        inner.width,
                        &Line::from_spans(vec![
                            Span::styled(format!(" {keys:<10} "), theme.key()),
                            Span::styled(format!(" {what}"), theme.text().bg(overlay)),
                        ]),
                    );
                    y += 1;
                }
                y += 1;
            }
        }
        Modal::Text {
            title,
            lines,
            scroll,
        } => {
            let w = stage.width.saturating_sub(8).min(140);
            let h = stage.height.saturating_sub(2);
            let area = ui::center(stage, w, h);
            let inner = frame(cx, area, &theme, &format!(" {title} "));
            let height = usize::from(inner.height.saturating_sub(1));
            let mut wrapped: Vec<String> = Vec::new();
            for line in lines.iter() {
                wrapped.extend(ui::wrap(line, usize::from(inner.width)));
            }
            *scroll = (*scroll).min(wrapped.len().saturating_sub(height));
            for (i, line) in wrapped.iter().skip(*scroll).take(height).enumerate() {
                let y = inner.y + u16::try_from(i).unwrap_or(0);
                ui::put_str(cx, inner.x, y, inner.width, line, theme.text().bg(overlay));
            }
            ui::put_str(
                cx,
                inner.x,
                inner.bottom() - 1,
                inner.width,
                &format!(
                    "j/k scroll · y copy · esc close   {}/{}",
                    (*scroll + height).min(wrapped.len()),
                    wrapped.len()
                ),
                theme.muted().bg(overlay).add_modifier(Modifier::ITALIC),
            );
        }
        Modal::Env { rows } => {
            let h = u16::try_from(envs.len() + 4)
                .unwrap_or(10)
                .min(stage.height);
            let area = ui::center(stage, 76.min(stage.width), h);
            let inner = frame(cx, area, &theme, " Environment ");
            let list_area = Rect::new(inner.x, inner.y, inner.width, inner.height);
            UniformList::new("envs", envs.len()).paint(
                list_area,
                rows,
                cx,
                |i, r, selected, cx| {
                    let (name, url, protected) = &envs[i];
                    let bg = if selected {
                        color(theme.selection)
                    } else {
                        overlay
                    };
                    ui::fill(cx, r, Style::new().bg(bg));
                    let current = if *name == env_name { "●" } else { " " };
                    ui::put(
                        cx,
                        r.x,
                        r.y,
                        r.width,
                        &Line::from_spans(vec![
                            Span::styled(format!("{current} "), theme.accent().bg(bg)),
                            Span::styled(format!("{name:<10}"), strong(&theme).bg(bg)),
                            Span::styled(
                                ui::ellipsize(url, usize::from(r.width.saturating_sub(24))),
                                theme.muted().bg(bg),
                            ),
                            Span::styled(
                                if *protected { "  protected" } else { "" },
                                theme.tone_text(Tone::Error).bg(bg),
                            ),
                        ]),
                    );
                },
            );
        }
        Modal::Palette { query, items, rows } => {
            let w = 100.min(stage.width.saturating_sub(4));
            let h = 18.min(stage.height);
            let area = Rect::new(stage.x + (stage.width - w) / 2, stage.y + 1, w, h);
            let inner = frame(cx, area, &theme, " Jump ");
            let shown = if query.is_empty() {
                Span::styled(query.placeholder.clone(), theme.muted().bg(overlay))
            } else {
                Span::styled(query.value().to_owned(), theme.text().bg(overlay))
            };
            ui::put(
                cx,
                inner.x,
                inner.y,
                inner.width,
                &Line::from_spans(vec![
                    Span::styled("› ", theme.accent().bg(overlay)),
                    shown,
                    Span::styled("▏", theme.accent().bg(overlay)),
                ]),
            );
            let list_area = Rect::new(
                inner.x,
                inner.y + 2,
                inner.width,
                inner.height.saturating_sub(2),
            );
            let items = items.clone();
            UniformList::new("palette", items.len()).paint(
                list_area,
                rows,
                cx,
                |i, r, selected, cx| {
                    let item = &items[i];
                    let bg = if selected {
                        color(theme.selection)
                    } else {
                        overlay
                    };
                    ui::fill(cx, r, Style::new().bg(bg));
                    let hint_w = ui::width_of(&item.hint) + 1;
                    let label_w = usize::from(r.width.saturating_sub(hint_w + 2));
                    ui::put(
                        cx,
                        r.x,
                        r.y,
                        r.width,
                        &Line::from_spans(vec![
                            Span::styled(
                                ui::pad(&ui::ellipsize_middle(&item.label, label_w), label_w),
                                if selected {
                                    strong(&theme).bg(bg)
                                } else {
                                    theme.text().bg(bg)
                                },
                            ),
                            Span::styled(format!("  {}", item.hint), theme.muted().bg(bg)),
                        ]),
                    );
                },
            );
        }
        Modal::Confirm(confirm) => {
            let protected = confirm.typed.is_some();
            let h = u16::try_from(confirm.lines.len() + 6 + usize::from(protected) * 2)
                .unwrap_or(12)
                .min(stage.height);
            let area = ui::center(stage, 72.min(stage.width.saturating_sub(4)), h);
            ui::shadow(cx, area, &theme);
            let title = format!(" {} ", confirm.title);
            let inner = frame(cx, area, &theme, &title);
            let mut y = inner.y;
            for line in &confirm.lines {
                let style = if line.contains("PROTECTED") {
                    theme
                        .tone_text(Tone::Error)
                        .bg(overlay)
                        .add_modifier(Modifier::BOLD)
                } else {
                    theme.text().bg(overlay)
                };
                ui::put_str(cx, inner.x, y, inner.width, line, style);
                y += 1;
            }
            y += 1;
            if let Some(typed) = &confirm.typed {
                ui::put_str(
                    cx,
                    inner.x,
                    y,
                    inner.width,
                    &typed.placeholder,
                    theme.tone_text(Tone::Warning).bg(overlay),
                );
                y += 1;
                ui::put(
                    cx,
                    inner.x,
                    y,
                    inner.width,
                    &Line::from_spans(vec![
                        Span::styled("› ", theme.accent().bg(overlay)),
                        Span::styled(typed.value().to_owned(), strong(&theme).bg(overlay)),
                        Span::styled("▏", theme.accent().bg(overlay)),
                    ]),
                );
                y += 2;
            }
            let from = if confirm.reply.is_some() {
                "  (requested by the assistant)"
            } else {
                ""
            };
            ui::put(
                cx,
                inner.x,
                y.min(inner.bottom().saturating_sub(1)),
                inner.width,
                &Line::from_spans(vec![
                    Span::styled(if protected { " enter " } else { " y " }, theme.key()),
                    Span::styled(" confirm   ", theme.muted().bg(overlay)),
                    Span::styled(if protected { " esc " } else { " n " }, theme.key()),
                    Span::styled(" cancel", theme.muted().bg(overlay)),
                    Span::styled(from, theme.tone_text(Tone::Special).bg(overlay)),
                ]),
            );
        }
    }
}

/// A modal frame with a title; returns the inner area.
fn frame(cx: &mut PaintCx<'_, '_>, area: Rect, theme: &bdag_theme::Theme, title: &str) -> Rect {
    let overlay = color(theme.overlay);
    let title = Line::from_spans(vec![Span::styled(
        title.to_owned(),
        theme.title().bg(overlay),
    )]);
    ui::panel(cx, area, theme, Some(&title), true, overlay)
}
