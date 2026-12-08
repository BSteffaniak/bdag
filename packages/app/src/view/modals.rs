//! Modal overlays.

use bdag_theme::{Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui_components::uniform_list::UniformList;

use super::strong;
use crate::commands::{Command, Scope};
use crate::state::{App, ListKind, ListRegion, Modal, PaletteTarget};
use crate::ui;
use crate::view::pointer;

/// Help notes for keys that are not commands (movement, mouse, syntax),
/// appended to their scope's section.
const NOTES: &[(Scope, &str, &str)] = &[
    (
        Scope::Global,
        "j k ↑ ↓",
        "move · g G top / bottom · ^D ^U half a page",
    ),
    (Scope::Global, "enter  esc", "open · back or clear"),
    (
        Scope::Global,
        "click",
        "select · double-click opens · wheel scrolls the pane under it",
    ),
    (
        Scope::Global,
        ": / ^P",
        "this palette: commands, assets, runs, sensors, links",
    ),
    (
        Scope::Global,
        "panes",
        "drag a divider to resize · ┤ ▾ ⤢ × ├ on a title · double-click a title",
    ),
    (
        Scope::Assets,
        "filter",
        "key:\"*orders*\" group:x location:y kind:z +key:a key:b+2 status:failed not x",
    ),
    (
        Scope::Assets,
        "ctrl+click",
        "add or remove an asset · ctrl+drag a region · alt+click a range",
    ),
    (
        Scope::Graph,
        "h j k l",
        "move to the nearest asset that way",
    ),
    (
        Scope::Graph,
        "scroll",
        "zoom around the pointer (shift: pan sideways)",
    ),
    (
        Scope::Graph,
        "drag  HJKL",
        "pan · click selects, again opens details",
    ),
    (
        Scope::Runs,
        "filter",
        "failure running job:x tag:k=v partition:AR <text>",
    ),
    (
        Scope::RunPage,
        "h l",
        "steps / log · enter on an event shows it whole",
    ),
];

/// One line of the help screen: a section title, or keys and a description.
pub enum HelpLine {
    /// A section title.
    Section(&'static str),
    /// Keys and what they do.
    Row(&'static str, &'static str),
    /// Space between sections.
    Gap,
}

/// The help screen, generated from the command registry.
#[must_use]
pub fn help_lines() -> Vec<HelpLine> {
    let mut lines = Vec::new();
    let mut scopes: Vec<Scope> = Command::ALL.iter().map(|c| c.scope()).collect();
    scopes.dedup();
    for scope in scopes {
        if !lines.is_empty() {
            lines.push(HelpLine::Gap);
        }
        lines.push(HelpLine::Section(scope.label()));
        for (_, keys, what) in NOTES.iter().filter(|(s, _, _)| *s == scope) {
            lines.push(HelpLine::Row(keys, what));
        }
        for command in Command::ALL.iter().filter(|c| c.scope() == scope) {
            lines.push(HelpLine::Row(command.key(), command.label()));
        }
    }
    lines
}

/// Render the open modal.
#[allow(clippy::too_many_lines)] // one arm per modal
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>, stage: Rect) {
    if matches!(app.modal, Some(Modal::Appearance(_))) {
        super::appearance::render(app, cx, stage);
        return;
    }
    if matches!(app.modal, Some(Modal::Layout { .. })) {
        layout(app, cx, stage);
        return;
    }
    if matches!(app.modal, Some(Modal::Partition { .. })) {
        partition(app, cx, stage);
        return;
    }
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
    pointer::backdrop(cx, stage);
    match modal {
        Modal::Appearance(_) | Modal::Layout { .. } | Modal::Partition { .. } => {}
        Modal::Help { scroll } => {
            let lines = help_lines();
            let h = u16::try_from(lines.len() + 3)
                .unwrap_or(40)
                .min(stage.height);
            let w = 96.min(stage.width.saturating_sub(4));
            let area = ui::center(stage, w, h);
            let inner = frame(cx, area, &theme, " Keys · : runs any of these by name ");
            app.regions.borrow_mut().modal = Some(area);
            let height = usize::from(inner.height.saturating_sub(1));
            *scroll = (*scroll).min(lines.len().saturating_sub(height));
            for (i, line) in lines.iter().skip(*scroll).take(height).enumerate() {
                let y = inner.y + u16::try_from(i).unwrap_or(0);
                match line {
                    HelpLine::Section(title) => {
                        ui::section(cx, inner.x, y, inner.width, title, &theme, overlay);
                    }
                    HelpLine::Row(keys, what) => ui::put(
                        cx,
                        inner.x,
                        y,
                        inner.width,
                        &Line::from_spans(vec![
                            Span::styled(format!(" {keys:<11} "), theme.key()),
                            Span::styled(format!(" {what}"), theme.text().bg(overlay)),
                        ]),
                    ),
                    HelpLine::Gap => {}
                }
            }
            if lines.len() > height {
                ui::put_str(
                    cx,
                    inner.x,
                    inner.bottom() - 1,
                    inner.width,
                    &format!(
                        "j/k or wheel to scroll · any other key closes   {}/{}",
                        (*scroll + height).min(lines.len()),
                        lines.len()
                    ),
                    theme.muted().bg(overlay).add_modifier(Modifier::ITALIC),
                );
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
            app.regions.borrow_mut().modal = Some(area);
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
            app.regions.borrow_mut().modal = Some(area);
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
            app.regions.borrow_mut().lists.push(ListRegion {
                kind: ListKind::Envs,
                rect: list_area,
                first: rows.offset(),
                len: envs.len(),
            });
        }
        Modal::Palette { query, items, rows } => {
            let w = 100.min(stage.width.saturating_sub(4));
            let h = 18.min(stage.height);
            let area = Rect::new(stage.x + (stage.width - w) / 2, stage.y + 1, w, h);
            let inner = frame(cx, area, &theme, " Commands ");
            app.regions.borrow_mut().modal = Some(area);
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
                    let key = item.key.map_or_else(String::new, |k| format!(" {k} "));
                    let key_w = ui::width_of(&key);
                    let hint_w = usize::from(ui::width_of(&item.hint)) + 2;
                    let label_w =
                        usize::from(r.width).saturating_sub(hint_w + usize::from(key_w) + 3);
                    let icon = match item.target {
                        PaletteTarget::Command(_) => "› ",
                        PaletteTarget::Env(_) => "⇄ ",
                        PaletteTarget::Open(_) => "◇ ",
                    };
                    ui::put(
                        cx,
                        r.x,
                        r.y,
                        r.width,
                        &Line::from_spans(vec![
                            Span::styled(icon, theme.accent().bg(bg)),
                            Span::styled(
                                ui::pad(&ui::ellipsize_middle(&item.label, label_w), label_w),
                                if selected {
                                    strong(&theme).bg(bg)
                                } else {
                                    theme.text().bg(bg)
                                },
                            ),
                            Span::styled(format!("{:>hint_w$}", item.hint), theme.muted().bg(bg)),
                            Span::styled(" ", Style::new().bg(bg)),
                        ]),
                    );
                    if key_w > 0 {
                        ui::put_str(cx, r.right() - key_w, r.y, key_w, &key, theme.key());
                    }
                },
            );
            app.regions.borrow_mut().lists.push(ListRegion {
                kind: ListKind::Palette,
                rect: list_area,
                first: rows.offset(),
                len: items.len(),
            });
        }
        Modal::Confirm(confirm) => {
            let protected = confirm.typed.is_some();
            let h = u16::try_from(confirm.lines.len() + 6 + usize::from(protected) * 2)
                .unwrap_or(12)
                .min(stage.height);
            let area = ui::center(stage, 72.min(stage.width.saturating_sub(4)), h);
            ui::shadow(cx, area, &theme);
            let title = format!(" {} ", confirm.title);
            app.regions.borrow_mut().modal = Some(area);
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
            let (yes, no) = if protected {
                ("enter", "esc")
            } else {
                ("y", "n")
            };
            let by = y.min(inner.bottom().saturating_sub(1));
            let rects = ui::key_hints(
                cx,
                Rect::new(inner.x.saturating_sub(1), by, inner.width, 1),
                &[(yes, "confirm"), (no, "cancel")],
                &theme,
                overlay,
            );
            {
                let mut regions = app.regions.borrow_mut();
                for (key, rect) in [yes, no].iter().zip(rects) {
                    if let Some(stroke) = crate::commands::parse_key(key) {
                        regions.keys.push((stroke, rect));
                        pointer::action(cx, rect);
                    }
                }
            }
            let used = ui::width_of(&format!(" {yes}  confirm    {no}  cancel  "));
            ui::put_str(
                cx,
                inner.x + used,
                by,
                inner.width.saturating_sub(used),
                from,
                theme.tone_text(Tone::Special).bg(overlay),
            );
        }
    }
}

/// The layout menu: show or hide this screen's panes, or reset the layout.
fn layout(app: &mut App, cx: &mut PaintCx<'_, '_>, stage: Rect) {
    let theme = app.theme;
    let overlay = color(theme.overlay);
    let rows = app.layout_rows();
    let open: Vec<bool> = rows
        .iter()
        .map(|row| match row {
            crate::panes::LayoutRow::Pane(pane) => app.pane_open(*pane),
            crate::panes::LayoutRow::Reset => false,
        })
        .collect();
    let h = u16::try_from(rows.len() + 4)
        .unwrap_or(10)
        .min(stage.height);
    let area = ui::center(stage, 52.min(stage.width), h);
    pointer::backdrop(cx, stage);
    app.regions.borrow_mut().modal = Some(area);
    ui::shadow(cx, area, &theme);
    let inner = frame(cx, area, &theme, " Layout ");
    let Some(Modal::Layout { rows: list }) = app.modal.as_mut() else {
        return;
    };
    let list_area = Rect::new(
        inner.x,
        inner.y,
        inner.width,
        inner.height.saturating_sub(1),
    );
    UniformList::new("layout", rows.len()).paint(list_area, list, cx, |i, r, selected, cx| {
        let bg = if selected {
            color(theme.selection)
        } else {
            overlay
        };
        ui::fill(cx, r, Style::new().bg(bg));
        let line = match rows[i] {
            crate::panes::LayoutRow::Pane(pane) => Line::from_spans(vec![
                Span::styled(if open[i] { " ● " } else { " ○ " }, theme.accent().bg(bg)),
                Span::styled(pane.name().to_owned(), theme.text().bg(bg)),
                Span::styled(
                    if open[i] { "  shown" } else { "  closed" },
                    theme.muted().bg(bg),
                ),
            ]),
            crate::panes::LayoutRow::Reset => Line::from_spans(vec![
                Span::styled(" ↺ ", theme.accent().bg(bg)),
                Span::styled("Reset the layout", theme.text().bg(bg)),
            ]),
        };
        ui::put(cx, r.x, r.y, r.width, &line);
    });
    let first = list.offset();
    app.regions.borrow_mut().lists.push(ListRegion {
        kind: ListKind::Layout,
        rect: list_area,
        first,
        len: rows.len(),
    });
    ui::put_str(
        cx,
        inner.x,
        inner.bottom().saturating_sub(1),
        inner.width,
        "enter show / hide · esc close",
        theme.muted().bg(overlay).add_modifier(Modifier::ITALIC),
    );
}

/// The partition prompt for materializing a selection with partitioned assets.
fn partition(app: &App, cx: &mut PaintCx<'_, '_>, stage: Rect) {
    let Some(Modal::Partition { field, assets }) = &app.modal else {
        return;
    };
    let theme = app.theme;
    let overlay = color(theme.overlay);
    let area = ui::center(stage, 72.min(stage.width.saturating_sub(4)), 9);
    pointer::backdrop(cx, stage);
    app.regions.borrow_mut().modal = Some(area);
    ui::shadow(cx, area, &theme);
    let inner = frame(
        cx,
        area,
        &theme,
        &format!(
            " Materialize {} ",
            bdag_client::models::format::plural(assets.len(), "asset", "assets")
        ),
    );
    ui::put_str(
        cx,
        inner.x,
        inner.y,
        inner.width,
        "Some are partitioned; one run materializes one partition.",
        theme.muted().bg(overlay),
    );
    let shown = if field.is_empty() {
        Span::styled(field.placeholder.clone(), theme.muted().bg(overlay))
    } else {
        Span::styled(field.value().to_owned(), strong(&theme).bg(overlay))
    };
    ui::put(
        cx,
        inner.x,
        inner.y + 2,
        inner.width,
        &Line::from_spans(vec![
            Span::styled("partition › ", theme.accent().bg(overlay)),
            shown,
            Span::styled("▏", theme.accent().bg(overlay)),
        ]),
    );
    let rects = ui::key_hints(
        cx,
        Rect::new(
            inner.x.saturating_sub(1),
            inner.bottom() - 1,
            inner.width,
            1,
        ),
        &[("enter", "review"), ("esc", "cancel")],
        &theme,
        overlay,
    );
    let mut regions = app.regions.borrow_mut();
    for (key, rect) in ["enter", "esc"].iter().zip(rects) {
        if let Some(stroke) = crate::commands::parse_key(key) {
            regions.keys.push((stroke, rect));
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
