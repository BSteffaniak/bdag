//! Modal overlays.

use bdag_theme::{Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui_components::uniform_list::UniformList;

use super::strong;
use crate::keymap::{Action, Keymap, Scope, display_key};
use crate::state::{App, ListKind, ListRegion, Modal, PaletteTarget};
use crate::ui;
use crate::view::pointer;

/// Help notes for what is not a key binding (the mouse, filter syntax),
/// shown at the top of their scope's section.
const NOTES: &[(Scope, &str, &str)] = &[
    (
        Scope::Global,
        "click",
        "select · double-click opens · right-click for actions · wheel scrolls the pane under it",
    ),
    (
        Scope::Global,
        "panes",
        "drag a divider to resize · ┤ ▾ ⤢ × ├ on a title · double-click a title",
    ),
    (
        Scope::Global,
        "config",
        "rebind any key in config.toml under [keys.<scope>]; `bdag config keys` lists them",
    ),
    (
        Scope::Assets,
        "filter",
        "key:\"*orders*\" group:x location:y kind:z +key:a key:b+2 status:failed health:unhealthy not x",
    ),
    (
        Scope::Assets,
        "age",
        "materialized:>20h (not in 20 hours, or never) · materialized:<1d · materialized:never",
    ),
    (
        Scope::Assets,
        "ctrl+click",
        "add or remove an asset · ctrl+drag a region · alt+click a range",
    ),
    (
        Scope::Graph,
        "scroll",
        "zoom around the pointer (shift: pan sideways)",
    ),
    (
        Scope::Graph,
        "drag",
        "pan · click selects, again opens details · click empty space to select nothing",
    ),
    (
        Scope::Runs,
        "filter",
        "failure running job:x tag:k=v partition:AR <text>",
    ),
];

/// One line of the help screen: a section title, or keys and a description.
pub enum HelpLine {
    /// A section title.
    Section(&'static str),
    /// Keys (as bound) and what they do.
    Row(String, &'static str),
    /// Space between sections.
    Gap,
}

/// The help screen: every scope's actions with the keys bound to them.
#[must_use]
pub fn help_lines(keymap: &Keymap) -> Vec<HelpLine> {
    let mut lines = Vec::new();
    for scope in Scope::ALL {
        if !lines.is_empty() {
            lines.push(HelpLine::Gap);
        }
        lines.push(HelpLine::Section(scope.label()));
        for (_, what, note) in NOTES.iter().filter(|(s, _, _)| *s == scope) {
            let _ = what;
            lines.push(HelpLine::Row((*what).to_owned(), note));
        }
        for action in Action::ALL.iter().filter(|a| a.scope() == scope) {
            let keys: Vec<String> = keymap
                .keys(*action)
                .iter()
                .map(|k| display_key(k))
                .collect();
            let keys = if keys.is_empty() {
                "—".to_owned()
            } else {
                keys.join("  ")
            };
            lines.push(HelpLine::Row(keys, action.label()));
        }
    }
    lines
}

/// A footer row: action hints and, at the right, a note.
struct Footer {
    area: Rect,
    actions: Vec<(Action, &'static str)>,
    note: String,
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
    if matches!(app.modal, Some(Modal::Prompt { .. })) {
        prompt(app, cx, stage);
        return;
    }
    if matches!(app.modal, Some(Modal::Context(_))) {
        context(app, cx, stage);
        return;
    }
    if matches!(app.modal, Some(Modal::Launch(_))) {
        super::launch::render(app, cx, stage);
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
    let help = help_lines(&app.keymap);
    let mut footer: Option<Footer> = None;
    let Some(modal) = app.modal.as_mut() else {
        return;
    };
    pointer::backdrop(cx, stage);
    match modal {
        Modal::Appearance(_)
        | Modal::Layout { .. }
        | Modal::Prompt { .. }
        | Modal::Context(_)
        | Modal::Launch(_) => {}
        Modal::Help { scroll } => {
            let lines = &help;
            let h = u16::try_from(lines.len() + 3)
                .unwrap_or(40)
                .min(stage.height);
            let w = 96.min(stage.width.saturating_sub(4));
            let area = ui::center(stage, w, h);
            let inner = frame(cx, area, &theme, " Keys ");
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
                            Span::styled(format!(" {:<11} ", ui::ellipsize(keys, 11)), theme.key()),
                            Span::styled(format!(" {what}"), theme.text().bg(overlay)),
                        ]),
                    ),
                    HelpLine::Gap => {}
                }
            }
            footer = Some(Footer {
                area: ui::row(inner, inner.height - 1),
                actions: vec![
                    (Action::ScrollDown, "scroll"),
                    (Action::ScrollPageDown, "page"),
                    (Action::PagerClose, "close"),
                ],
                note: format!("{}/{}", (*scroll + height).min(lines.len()), lines.len()),
            });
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
            footer = Some(Footer {
                area: ui::row(inner, inner.height - 1),
                actions: vec![
                    (Action::ScrollDown, "scroll"),
                    (Action::PagerCopy, "copy"),
                    (Action::PagerClose, "close"),
                ],
                note: format!(
                    "{}/{}",
                    (*scroll + height).min(wrapped.len()),
                    wrapped.len()
                ),
            });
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
        Modal::Palette {
            mode,
            query,
            items,
            rows,
        } => {
            use crate::state::PaletteMode;
            let w = 100.min(stage.width.saturating_sub(4));
            let h = 18.min(stage.height);
            let area = Rect::new(stage.x + (stage.width - w) / 2, stage.y + 1, w, h);
            let inner = frame(
                cx,
                area,
                &theme,
                match mode {
                    PaletteMode::Commands => " Commands ",
                    PaletteMode::Find => " Find asset ",
                    PaletteMode::Models => " Assistant model ",
                    PaletteMode::Conversations => " Assistant conversations ",
                },
            );
            app.regions.borrow_mut().modal = Some(area);
            let (mut spans, bar) = ui::field_or_placeholder(
                query,
                theme.text().bg(overlay),
                theme.muted().bg(overlay),
                theme.accent().bg(overlay),
            );
            spans.insert(0, Span::styled("› ", theme.accent().bg(overlay)));
            ui::put(cx, inner.x, inner.y, inner.width, &Line::from_spans(spans));
            ui::field_region(
                &app.regions,
                inner.x + 2,
                inner.y,
                inner.width.saturating_sub(2),
                bar,
            );
            // Pickers name their keys on the last row.
            let footer_actions: Vec<(Action, &'static str)> = match mode {
                PaletteMode::Models => vec![
                    (Action::MenuConfirm, "use"),
                    (Action::MenuEffort, "effort"),
                    (Action::MenuClose, "close"),
                ],
                PaletteMode::Conversations => vec![
                    (Action::MenuConfirm, "open"),
                    (Action::MenuDelete, "delete"),
                    (Action::MenuClose, "close"),
                ],
                PaletteMode::Commands | PaletteMode::Find => Vec::new(),
            };
            let footer_h = u16::from(!footer_actions.is_empty());
            let list_area = Rect::new(
                inner.x,
                inner.y + 2,
                inner.width,
                inner.height.saturating_sub(2 + footer_h),
            );
            if footer_h > 0 {
                let note = match mode {
                    PaletteMode::Models => app.assistant.effort.as_ref().map_or_else(
                        || "effort: model default".to_owned(),
                        |e| format!("effort: {e}"),
                    ),
                    _ => format!("{}", items.len().saturating_sub(1)),
                };
                footer = Some(Footer {
                    area: ui::row(inner, inner.height.saturating_sub(1)),
                    actions: footer_actions,
                    note,
                });
            }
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
                    let key = item
                        .key
                        .as_ref()
                        .map_or_else(String::new, |k| format!(" {k} "));
                    let key_w = ui::width_of(&key);
                    let hint_w = usize::from(ui::width_of(&item.hint)) + 2;
                    let label_w =
                        usize::from(r.width).saturating_sub(hint_w + usize::from(key_w) + 3);
                    let icon = match item.target {
                        PaletteTarget::Command(_) => "› ",
                        PaletteTarget::Env(_) => "⇄ ",
                        PaletteTarget::Open(_) | PaletteTarget::Find(_) => "◇ ",
                        PaletteTarget::LaunchJob { .. } => "▶ ",
                        PaletteTarget::Favorite { .. } => "★ ",
                        PaletteTarget::Model(_)
                        | PaletteTarget::Conversation(_)
                        | PaletteTarget::NewConversation => "",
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
                let (mut spans, bar) = ui::field_spans(
                    typed,
                    strong(&theme).bg(overlay),
                    Some(theme.accent().bg(overlay)),
                );
                spans.insert(0, Span::styled("› ", theme.accent().bg(overlay)));
                ui::put(cx, inner.x, y, inner.width, &Line::from_spans(spans));
                ui::field_region(
                    &app.regions,
                    inner.x + 2,
                    y,
                    inner.width.saturating_sub(2),
                    bar,
                );
                y += 2;
            }
            let from = if confirm.reply.is_some() {
                "  (requested by the assistant)"
            } else {
                ""
            };
            let (yes, no) = if protected {
                (Action::InputSubmit, Action::InputCancel)
            } else {
                (Action::ConfirmYes, Action::ConfirmNo)
            };
            let by = y.min(inner.bottom().saturating_sub(1));
            let row = Rect::new(inner.x.saturating_sub(1), by, inner.width, 1);
            footer = Some(Footer {
                area: row,
                actions: vec![(yes, "confirm"), (no, "cancel")],
                note: String::new(),
            });
            let used = inner.width / 2;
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
    if let Some(footer) = footer {
        let overlay = color(app.theme.overlay);
        ui::fill(cx, footer.area, Style::new().bg(overlay));
        super::chrome::action_hints(app, cx, footer.area, &footer.actions, overlay);
        let w = ui::width_of(&footer.note);
        if w > 0 && footer.area.width > w {
            ui::put_str(
                cx,
                footer.area.right() - w,
                footer.area.y,
                w,
                &footer.note,
                app.theme.muted().bg(overlay).add_modifier(Modifier::ITALIC),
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
    super::chrome::action_hints(
        app,
        cx,
        Rect::new(
            inner.x.saturating_sub(1),
            inner.bottom().saturating_sub(1),
            inner.width,
            1,
        ),
        &[
            (Action::MenuConfirm, "show / hide"),
            (Action::MenuClose, "close"),
        ],
        overlay,
    );
}

/// A context menu, at the pointer where it fits (flipped left or up
/// where it does not).
fn context(app: &mut App, cx: &mut PaintCx<'_, '_>, stage: Rect) {
    let theme = app.theme;
    let overlay = color(theme.overlay);
    let Some(Modal::Context(menu)) = app.modal.as_ref() else {
        return;
    };
    let keys: Vec<String> = menu
        .items
        .iter()
        .map(|item| match item.run {
            crate::context::ContextRun::Action(action) => {
                app.keymap.key(action).unwrap_or_default()
            }
            crate::context::ContextRun::LaunchJob { .. }
            | crate::context::ContextRun::ApplyFilter { .. }
            | crate::context::ContextRun::DeleteFilter { .. } => String::new(),
        })
        .collect();
    let label_w = menu
        .items
        .iter()
        .map(|i| ui::width_of(&i.label))
        .max()
        .unwrap_or(0);
    let key_w = keys.iter().map(|k| ui::width_of(k)).max().unwrap_or(0);
    let title = format!(" {} ", menu.title);
    // Borders, a cell of padding each side, and a gap before the keys.
    let w = (label_w + key_w + if key_w > 0 { 3 } else { 0 } + 4)
        .max(ui::width_of(&title) + 4)
        .min(stage.width.saturating_sub(2).max(20))
        .min(stage.width);
    let h = u16::try_from(menu.items.len() + 2)
        .unwrap_or(u16::MAX)
        .min(stage.height);
    let (px, py) = menu.at;
    let x = if px + w <= stage.right() {
        px
    } else {
        px.saturating_sub(w).max(stage.x)
    };
    let y = if py + h <= stage.bottom() {
        py
    } else {
        py.saturating_sub(h.saturating_sub(1))
            .max(stage.y)
            .min(stage.bottom().saturating_sub(h))
    };
    let area = Rect::new(x, y, w, h);
    pointer::backdrop(cx, stage);
    app.regions.borrow_mut().modal = Some(area);
    ui::shadow(cx, area, &theme);
    let title = ui::ellipsize(&title, usize::from(w.saturating_sub(4)));
    let inner = frame(cx, area, &theme, &title);
    let Some(Modal::Context(menu)) = app.modal.as_mut() else {
        return;
    };
    let labels: Vec<String> = menu.items.iter().map(|i| i.label.clone()).collect();
    UniformList::new("context", labels.len()).paint(
        inner,
        &mut menu.rows,
        cx,
        |i, r, selected, cx| {
            let bg = if selected {
                color(theme.selection)
            } else {
                overlay
            };
            ui::fill(cx, r, Style::new().bg(bg));
            let key = &keys[i];
            let kw = ui::width_of(key);
            let room = usize::from(r.width.saturating_sub(kw + 3));
            ui::put_str(
                cx,
                r.x + 1,
                r.y,
                r.width.saturating_sub(1),
                &ui::ellipsize(&labels[i], room),
                theme.text().bg(bg),
            );
            if kw > 0 && r.width > kw + 1 {
                ui::put_str(cx, r.right() - kw - 1, r.y, kw, key, theme.muted().bg(bg));
            }
            pointer::action(cx, r);
        },
    );
    let first = menu.rows.offset();
    let len = menu.items.len();
    app.regions.borrow_mut().lists.push(ListRegion {
        kind: ListKind::Context,
        rect: inner,
        first,
        len,
    });
}

/// The partition prompt for materializing a selection with partitioned assets.
fn prompt(app: &App, cx: &mut PaintCx<'_, '_>, stage: Rect) {
    use crate::state::PromptFor;
    let Some(Modal::Prompt { field, purpose }) = &app.modal else {
        return;
    };
    let (title, note, label) = match purpose {
        PromptFor::LaunchJob { job, location } => {
            let presets: Vec<String> = app
                .jobs
                .data
                .iter()
                .flatten()
                .filter(|j| &j.name == job && &j.address.location == location)
                .flat_map(|j| j.presets.iter().map(|p| p.name.clone()))
                .collect();
            let note = if presets.is_empty() {
                "Empty for the default config, or @path/to/config.yaml.".to_owned()
            } else {
                format!(
                    "Empty for the default, @config.yaml, or a preset: {}",
                    presets.join(", ")
                )
            };
            (format!(" Launch {job} "), note, "config")
        }
        PromptFor::SensorCursor { name, .. } => (
            format!(" Cursor of {name} "),
            "The sensor resumes from this cursor; leave it empty to clear it.".to_owned(),
            "cursor",
        ),
        PromptFor::SaveFilter { filter, .. } => (
            " Save filter ".to_owned(),
            format!("{filter}  ·  apply it later from the saved filters, or as @label"),
            "label",
        ),
    };
    let theme = app.theme;
    let overlay = color(theme.overlay);
    let area = ui::center(stage, 72.min(stage.width.saturating_sub(4)), 9);
    pointer::backdrop(cx, stage);
    app.regions.borrow_mut().modal = Some(area);
    ui::shadow(cx, area, &theme);
    let inner = frame(cx, area, &theme, &title);
    ui::put_str(
        cx,
        inner.x,
        inner.y,
        inner.width,
        &note,
        theme.muted().bg(overlay),
    );
    let prefix = format!("{label} › ");
    let (mut spans, bar) = ui::field_or_placeholder(
        field,
        strong(&theme).bg(overlay),
        theme.muted().bg(overlay),
        theme.accent().bg(overlay),
    );
    spans.insert(0, Span::styled(prefix.clone(), theme.accent().bg(overlay)));
    ui::put(
        cx,
        inner.x,
        inner.y + 2,
        inner.width,
        &Line::from_spans(spans),
    );
    let pw = ui::width_of(&prefix);
    ui::field_region(
        &app.regions,
        inner.x + pw,
        inner.y + 2,
        inner.width.saturating_sub(pw),
        bar,
    );
    super::chrome::action_hints(
        app,
        cx,
        Rect::new(
            inner.x.saturating_sub(1),
            inner.bottom() - 1,
            inner.width,
            1,
        ),
        &[
            (Action::InputSubmit, "review"),
            (Action::InputCancel, "cancel"),
        ],
        overlay,
    );
}

/// A modal frame with a title; returns the inner area.
pub(super) fn frame(
    cx: &mut PaintCx<'_, '_>,
    area: Rect,
    theme: &bdag_theme::Theme,
    title: &str,
) -> Rect {
    let overlay = color(theme.overlay);
    let title = Line::from_spans(vec![Span::styled(
        title.to_owned(),
        theme.title().bg(overlay),
    )]);
    ui::panel(cx, area, theme, Some(&title), true, overlay)
}
