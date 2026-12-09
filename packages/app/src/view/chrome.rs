//! Header, tabs, status bar, key hints, and toasts.

use bdag_assistant_models::Screen;
use bdag_theme::{Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};

use crate::state::{App, AssetTab, Focus, RunPane, TABS, tab_icon, tab_label};
use crate::ui;
use crate::view::pointer;

#[allow(clippy::too_many_lines)] // one top-to-bottom layout reads best in one place
pub fn header(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let raised = color(theme.raised);
    let top = ui::row(area, 0);
    ui::fill(cx, top, theme.raised());

    let mark = theme.gradient_text(
        " ◆ bdag ",
        Style::new().bg(raised).add_modifier(Modifier::BOLD),
    );
    ui::put(cx, top.x, top.y, top.width, &mark);
    let mut x = top.x + ui::line_width(&mark);

    // Env badge: red for protected envs.
    let tone = if app.env.protected {
        Tone::Error
    } else if app.env_name == "local" {
        Tone::Special
    } else {
        Tone::Info
    };
    let mut badge = format!(" {} ", app.env_name.to_uppercase());
    if app.read_only() {
        badge.push_str("· READ-ONLY ");
    }
    let badge_line = Line::from_spans(vec![ui::badge(badge.trim(), theme.badge(tone))]);
    ui::put(
        cx,
        x + 1,
        top.y,
        top.width.saturating_sub(x + 1),
        &badge_line,
    );
    if app.config.env.len() > 1 {
        let rect = Rect::new(x + 1, top.y, ui::line_width(&badge_line), 1);
        press(app, cx, crate::keymap::Action::Env, rect);
    }
    x += ui::line_width(&badge_line) + 2;

    let mut right: Vec<Span> = Vec::new();
    if app.busy() {
        right.push(Span::styled(
            format!("{} ", ui::spinner(app.tick)),
            theme.accent().bg(raised),
        ));
    }
    // The daemon warning opens the instance view.
    let mut daemons: Option<usize> = None;
    if let Some(down) = app
        .instance
        .data
        .as_ref()
        .map(bdag_client::models::InstanceInfo::unhealthy_daemons)
        .filter(|d| !d.is_empty())
    {
        daemons = Some(right.len());
        right.push(Span::styled(
            format!(
                "⚠ {} down  ",
                bdag_client::models::format::plural(down.len(), "daemon", "daemons")
            ),
            theme.tone_text(Tone::Error).bg(raised),
        ));
    }
    let active = app.active_runs();
    if active > 0 {
        right.push(Span::styled(
            format!("● {active} active  "),
            theme.tone_text(Tone::Info).bg(raised),
        ));
    }
    if let Some(locations) = &app.locations.data {
        let failed = locations.iter().filter(|l| l.error.is_some()).count();
        let loading = locations.iter().filter(|l| l.loading).count();
        let (text, tone) = if failed > 0 {
            (format!("⌂ {failed} failed  "), Tone::Error)
        } else if loading > 0 {
            (format!("⌂ {loading} reloading  "), Tone::Warning)
        } else {
            (format!("⌂ {} ok  ", locations.len()), Tone::Success)
        };
        right.push(Span::styled(text, theme.tone_text(tone).bg(raised)));
    }
    match (&app.version.data, &app.version.error) {
        (Some(v), _) => right.push(Span::styled(
            format!("dagster {v}  "),
            theme.muted().bg(raised),
        )),
        (None, Some(_)) => right.push(Span::styled(
            "✗ unreachable  ",
            theme.tone_text(Tone::Error).bg(raised),
        )),
        _ => {}
    }
    let host = app
        .env
        .url
        .split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or_default()
        .to_owned();
    right.push(Span::styled(format!("{host} "), theme.muted().bg(raised)));
    // Buttons at the far right: the palette, then the assistant.
    let mut buttons: Vec<(crate::keymap::Action, String)> =
        vec![(crate::keymap::Action::Palette, " ☰ commands ".to_owned())];
    if !matches!(app.assistant.status, crate::assistant::Status::Off(_)) {
        let key = app
            .keymap
            .key(crate::keymap::Action::Assistant)
            .filter(|_| !app.assistant.open)
            .map_or_default(|k| format!("{k} "));
        buttons.push((crate::keymap::Action::Assistant, format!(" ✦ ask {key}")));
    }
    let buttons_w: u16 = buttons.iter().map(|(_, t)| ui::width_of(t) + 1).sum();
    let daemons_at: Option<(u16, u16)> = daemons.map(|i| {
        let before: u16 = right[..i].iter().map(|s| ui::width_of(&s.content)).sum();
        (before, ui::width_of(right[i].content.trim_end()))
    });
    let right = Line::from_spans(right);
    let rw = ui::line_width(&right);
    if rw + buttons_w + x < top.right() {
        let rx = top.right() - rw - buttons_w;
        ui::put(cx, rx, top.y, rw, &right);
        if let Some((before, w)) = daemons_at {
            press(
                app,
                cx,
                crate::keymap::Action::Instance,
                Rect::new(rx + before, top.y, w, 1),
            );
        }
    }
    if buttons_w + x < top.right() {
        let mut bx = top.right() - buttons_w;
        for (action, text) in &buttons {
            let w = ui::width_of(text);
            ui::put_str(cx, bx, top.y, w, text, theme.key());
            press(app, cx, *action, Rect::new(bx, top.y, w, 1));
            bx += w + 1;
        }
    }

    // Tabs.
    let tabs_row = ui::row(area, 1);
    let rule_row = ui::row(area, 2);
    ui::fill(cx, tabs_row, theme.base());
    ui::put_str(
        cx,
        rule_row.x,
        rule_row.y,
        rule_row.width,
        &"─".repeat(usize::from(rule_row.width)),
        theme.border(),
    );
    let mut x = tabs_row.x + 1;
    for tab in &TABS {
        let count = match tab {
            Screen::Assets => app.graph().map(|g| {
                if app.assets.visible.len() == g.len() {
                    g.len().to_string()
                } else {
                    format!("{}/{}", app.assets.visible.len(), g.len())
                }
            }),
            Screen::Runs => (active > 0).then(|| active.to_string()),
            Screen::Automation => app.automation.list.data.as_ref().map(|all| {
                all.iter()
                    .filter(|i| i.status == bdag_client::models::InstigationStatus::Running)
                    .count()
                    .to_string()
            }),
            Screen::Backfills => app.backfills.list.data.as_ref().and_then(|all| {
                let n = all.iter().filter(|b| b.status.is_active()).count();
                (n > 0).then(|| n.to_string())
            }),
            Screen::Locations => None,
        };
        let is_active = *tab == app.tab;
        let label = format!(" {} {} ", tab_icon(*tab), tab_label(*tab));
        let mut spans = vec![Span::styled(
            app.keymap.key(tab_action(*tab)).unwrap_or_default(),
            if is_active {
                theme.accent()
            } else {
                theme.muted()
            }
            .add_modifier(Modifier::DIM),
        )];
        if is_active {
            spans.extend(
                theme
                    .gradient_text(&label, Style::new().add_modifier(Modifier::BOLD))
                    .spans
                    .iter()
                    .cloned(),
            );
        } else {
            spans.push(Span::styled(label, theme.muted()));
        }
        if let Some(count) = &count {
            spans.push(Span::styled(
                format!("{count} "),
                if is_active {
                    theme.badge(Tone::Info)
                } else {
                    theme.muted().add_modifier(Modifier::BOLD)
                },
            ));
        }
        let line = Line::from_spans(spans);
        let w = ui::line_width(&line);
        if x + w >= tabs_row.right() {
            break;
        }
        ui::put(cx, x, tabs_row.y, w, &line);
        let rect = Rect::new(x, tabs_row.y, w, 1);
        app.regions.borrow_mut().tabs.push((*tab, rect));
        pointer::action(cx, rect);
        if is_active {
            for j in 0..w {
                ui::put_str(
                    cx,
                    x + j,
                    rule_row.y,
                    1,
                    "━",
                    Style::new().fg(theme.gradient_at(u64::from(j), u64::from(w))),
                );
            }
        }
        x += w + 2;
    }
}

pub fn status(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    if let Some(seconds) = app.retry_in() {
        let health = app
            .client
            .as_ref()
            .map_or_default(bdag_client::Client::health);
        let line = Line::from_spans(vec![
            Span::styled(" ⚠ DISCONNECTED ", app.theme.badge(Tone::Error)),
            Span::styled(
                format!(
                    "  {} unreachable · retrying in {seconds}s · {}",
                    app.env_name, health.error
                ),
                app.theme.tone_text(Tone::Error).bg(color(app.theme.raised)),
            ),
        ]);
        ui::fill(cx, area, app.theme.raised());
        ui::put(cx, area.x, area.y, area.width, &line);
        return;
    }
    let theme = app.theme;
    let raised = color(theme.raised);
    ui::fill(cx, area, theme.raised());
    let (field, editing) = match app.tab {
        Screen::Assets => (Some(&app.assets.filter), app.assets.filter_editing),
        Screen::Runs => app
            .runs
            .page
            .as_ref()
            .map_or((Some(&app.runs.filter), app.runs.filter_editing), |page| {
                (Some(&page.search), page.search_editing)
            }),
        Screen::Automation => (Some(&app.automation.filter), app.automation.filter_editing),
        _ => (None, false),
    };
    let left = match field {
        Some(field) if editing || !field.is_empty() => filter_line(app, area, field, editing),
        _ => Line::from_spans(vec![Span::styled(
            app.current_target()
                .map_or_default(|t| format!(" {}", crate::assistant::describe(&t))),
            theme.muted().bg(raised),
        )]),
    };
    ui::put(cx, area.x, area.y, area.width, &left);
    // A kept filter: ★ its saved label (the saved filters), or ☆ to save it.
    if !editing
        && let Some(screen) = crate::saved_filters::filter_screen(app.tab)
        && (app.tab != Screen::Runs || app.runs.page.is_none())
        && field.is_some_and(|f| !f.is_empty())
    {
        let text = field.map_or_default(|f| f.value().to_owned());
        let (label, action) = app.favorite_matching(screen, &text).map_or_else(
            || (" ☆ save ".to_owned(), crate::keymap::Action::SaveFilter),
            |f| {
                (
                    format!(" ★ {} ", f.label),
                    crate::keymap::Action::SavedFilters,
                )
            },
        );
        let x = area.x + ui::line_width(&left) + 2;
        let w = ui::width_of(&label);
        if x + w < area.right() {
            ui::put_str(cx, x, area.y, w, &label, theme.accent().bg(raised));
            press(app, cx, action, Rect::new(x, area.y, w, 1));
        }
    }

    let mut right = Vec::new();
    if !app.back.is_empty() {
        let key = app
            .keymap
            .key(crate::keymap::Action::HistoryBack)
            .map_or_default(|k| format!("{k} "));
        right.push(Span::styled(
            format!("{key}back ({})  ", app.back.len()),
            theme.muted().bg(raised),
        ));
    }
    right.push(Span::styled(
        format!("theme {} ", theme.name),
        theme.muted().bg(raised).add_modifier(Modifier::DIM),
    ));
    let right = Line::from_spans(right);
    let rw = ui::line_width(&right);
    if rw + ui::line_width(&left) + 2 < area.width {
        ui::put(cx, area.right() - rw, area.y, rw, &right);
        if !app.back.is_empty() {
            let key = app
                .keymap
                .key(crate::keymap::Action::HistoryBack)
                .map_or_default(|k| format!("{k} "));
            let back_w = ui::width_of(&format!("{key}back ({})", app.back.len()));
            press(
                app,
                cx,
                crate::keymap::Action::HistoryBack,
                Rect::new(area.right() - rw, area.y, back_w, 1),
            );
        }
    }
}

/// The filter being edited (or kept) in the status row; a click edits
/// it with the cursor where clicked.
fn filter_line(app: &App, area: Rect, field: &crate::field::TextField, editing: bool) -> Line {
    let theme = app.theme;
    let raised = color(theme.raised);
    let key = app
        .keymap
        .key(crate::keymap::Action::Filter)
        .map_or_default(|k| format!(" {k} "));
    let (spans, bar) = if editing {
        ui::field_or_placeholder(
            field,
            theme.text().bg(raised),
            theme.muted().bg(raised),
            theme.accent().bg(raised),
        )
    } else {
        ui::field_spans(field, theme.text().bg(raised), None)
    };
    // A click on the filter edits it, with the cursor where clicked.
    let at = area.x + ui::width_of(&key) + 1;
    ui::field_region(
        &app.regions,
        at,
        area.y,
        area.right().saturating_sub(at).min(60),
        bar,
    );
    let mut all = vec![
        Span::styled(key, theme.key()),
        Span::styled(" ", theme.text().bg(raised)),
    ];
    all.extend(spans);
    if !editing || !field.is_empty() {
        if app.tab == Screen::Assets && app.schemas_loading {
            all.push(Span::styled(
                "   loading table schemas…",
                theme.muted().bg(raised),
            ));
        }
        let problems = crate::nav::filter_problems(app);
        if let Some(first) = problems.first() {
            let more = match problems.len() {
                1 => String::new(),
                n => format!(" (+{} more)", n - 1),
            };
            all.push(Span::styled(
                format!("   ⚠ {first}{more}"),
                theme.tone_text(Tone::Warning).bg(raised),
            ));
        }
    }
    Line::from_spans(all)
}

/// The filter helper, above the filter row: what the filter selects, its
/// problems, and suggestions to complete with.
#[allow(clippy::too_many_lines)] // one panel, top to bottom
pub fn filter_help(app: &App, cx: &mut PaintCx<'_, '_>, full: Rect) {
    if app.modal.is_some() {
        return;
    }
    let problems = crate::nav::filter_problems(app);
    let summary = match app.tab {
        Screen::Assets => app.graph().map_or_else(String::new, |g| {
            format!(
                "{} of {}",
                app.assets.visible.len(),
                bdag_client::models::format::plural(g.len(), "asset", "assets")
            )
        }),
        _ => bdag_client::models::format::plural(app.visible_runs().len(), "run", "runs"),
    };
    let typed = match app.tab {
        Screen::Assets => app.assets.filter.value(),
        _ => app.runs.filter.value(),
    };
    let bottom = full.y + full.height.saturating_sub(2);
    help_panel(
        app,
        cx,
        HelpPlace::Above {
            x: full.x + 1,
            width: full.width.saturating_sub(2).min(96),
            bottom,
            top: full.y + 3,
        },
        typed,
        &summary,
        &problems,
        ("done", "clear"),
    );
}

/// Where the filter helper goes.
#[derive(Debug, Clone, Copy)]
pub enum HelpPlace {
    /// Above the filter row, its bottom at `bottom`, no higher than `top`.
    Above {
        /// Left edge.
        x: u16,
        /// Width.
        width: u16,
        /// The row below it.
        bottom: u16,
        /// The highest row it may use.
        top: u16,
    },
    /// Below a field, from `top`, no lower than `bottom`.
    Below {
        /// Left edge.
        x: u16,
        /// Width.
        width: u16,
        /// Its first row.
        top: u16,
        /// The row below the last one it may use.
        bottom: u16,
    },
}

/// The filter helper: problems, the filter as typed (row 0), suggestions,
/// and key hints. `keys` names what enter does on row 0 and what escape
/// does.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)] // one panel, top to bottom
pub fn help_panel(
    app: &App,
    cx: &mut PaintCx<'_, '_>,
    place: HelpPlace,
    typed: &str,
    summary: &str,
    problems: &[String],
    keys: (&str, &str),
) {
    use crate::keymap::Action;
    let (done, cancel) = keys;
    let theme = app.theme;
    let bg = super::panel_bg(&theme);
    let help = &app.filter_help;
    let shown_problems = problems.len().min(2);
    // Problems, the filter as typed, a title, the suggestions, the hints.
    let rows = shown_problems + 1 + usize::from(!help.items.is_empty()) + help.items.len() + 1;
    let wanted = u16::try_from(rows + 2).unwrap_or(u16::MAX);
    let area = match place {
        HelpPlace::Above {
            x,
            width,
            bottom,
            top,
        } => {
            if bottom < top + 4 {
                return;
            }
            let height = wanted.min(bottom - top);
            Rect::new(x, bottom - height, width, height)
        }
        HelpPlace::Below {
            x,
            width,
            top,
            bottom,
        } => {
            if bottom < top + 4 {
                return;
            }
            Rect::new(x, top, width, wanted.min(bottom - top))
        }
    };
    app.regions.borrow_mut().filter_help = Some(area);
    ui::fill(cx, area, theme.base());
    let title = Line::from_spans(vec![Span::styled(" Filter help ", theme.title().bg(bg))]);
    let inner = ui::panel(cx, area, &theme, Some(&title), true, bg);
    if inner.height < 2 {
        return;
    }
    let w = inner.width.saturating_sub(2);
    let mut y = inner.y;
    let last = inner.y + inner.height - 1;
    for problem in problems.iter().take(shown_problems) {
        if y >= last {
            return;
        }
        let text = ui::ellipsize(&format!("⚠ {problem}"), usize::from(w));
        ui::put_str(
            cx,
            inner.x + 1,
            y,
            w,
            &text,
            theme.tone_text(Tone::Warning).bg(bg),
        );
        y += 1;
    }
    let typed = if typed.trim().is_empty() {
        "everything (no filter)".to_owned()
    } else {
        typed.trim().to_owned()
    };
    let label_w = help
        .items
        .iter()
        .map(|s| ui::width_of(&s.label))
        .chain([ui::width_of(&typed)])
        .max()
        .unwrap_or(0)
        .min(inner.width.saturating_sub(5) * 3 / 5);
    let row = |cx: &mut PaintCx<'_, '_>, y: u16, index: usize, label: &str, detail: &str| {
        let rect = Rect::new(inner.x, y, inner.width, 1);
        let picked = index == app.filter_pick;
        let plain = theme.text().bg(bg);
        ui::fill(cx, rect, if picked { theme.selected() } else { plain });
        let marker = if picked { "▸" } else { " " };
        ui::put_str(
            cx,
            inner.x,
            y,
            1,
            marker,
            if picked {
                theme.selected()
            } else {
                theme.accent().bg(bg)
            },
        );
        let label_style = match (picked, index) {
            (true, _) => theme.selected(),
            (false, 0) => plain,
            _ => theme.accent().bg(bg),
        };
        ui::put_str(
            cx,
            inner.x + 2,
            y,
            label_w,
            &ui::ellipsize(label, usize::from(label_w)),
            label_style,
        );
        let dx = inner.x + 2 + label_w + 2;
        let room = inner.right().saturating_sub(dx + 1);
        ui::put_str(
            cx,
            dx,
            y,
            room,
            &ui::ellipsize(detail, usize::from(room)),
            if picked {
                theme.selected()
            } else {
                theme.muted().bg(bg)
            },
        );
        app.regions.borrow_mut().suggestions.push((index, rect));
        super::pointer::action(cx, rect);
    };
    if y < last {
        let detail = if summary.is_empty() {
            "as typed".to_owned()
        } else {
            format!("as typed · {summary}")
        };
        row(cx, y, 0, &typed, &detail);
        y += 1;
    }
    if !help.items.is_empty() && y < last {
        ui::put_str(
            cx,
            inner.x + 1,
            y,
            w,
            &help.title,
            theme.muted().bg(bg).add_modifier(Modifier::BOLD),
        );
        y += 1;
    }
    for (i, item) in help.items.iter().enumerate() {
        if y >= last {
            break;
        }
        row(cx, y, i + 1, &item.label, &item.detail);
        y += 1;
    }
    let mut hints_row = Rect::new(inner.x + 1, last, w, 1);
    let enter = if app.filter_pick > 0 { "use" } else { done };
    let mut hints = vec![(Action::InputSubmit, enter), (Action::InputCancel, cancel)];
    if !help.items.is_empty() {
        // Both directions as one hint: `↓↑ choose`.
        let keys: String = [
            Action::FilterNextSuggestion,
            Action::FilterPreviousSuggestion,
        ]
        .iter()
        .filter_map(|a| app.keymap.plain_key(*a))
        .collect();
        if !keys.is_empty() {
            let rects = ui::key_hints(cx, hints_row, &[(keys.as_str(), "choose")], &theme, bg);
            if let Some(rect) = rects.first() {
                let used = rect.right().saturating_sub(hints_row.x) + 1;
                hints_row = Rect::new(hints_row.x + used, last, w.saturating_sub(used), 1);
            }
        }
        hints.insert(0, (Action::FilterComplete, "complete"));
    }
    action_hints(app, cx, hints_row, &hints, bg);
}

/// The action that switches to a tab.
const fn tab_action(screen: Screen) -> crate::keymap::Action {
    use crate::keymap::Action;
    match screen {
        Screen::Assets => Action::TabAssets,
        Screen::Runs => Action::TabRuns,
        Screen::Automation => Action::TabAutomation,
        Screen::Backfills => Action::TabBackfills,
        Screen::Locations => Action::TabLocations,
    }
}

/// Register a button that runs `action`.
pub(super) fn press(
    app: &App,
    cx: &mut PaintCx<'_, '_>,
    action: crate::keymap::Action,
    rect: Rect,
) {
    app.regions.borrow_mut().keys.push((action, rect));
    pointer::action(cx, rect);
}

#[allow(clippy::too_many_lines)] // the hint table for every screen
pub fn hints(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    use crate::keymap::Action as A;
    let theme = app.theme;
    let bg = color(theme.bg);
    // While a sequence (ctrl+w …) waits, show how it can continue.
    if app.keymap.is_pending() {
        let continuations = app.keymap.continuations(&app.scopes());
        let hints: Vec<(&str, &str)> = continuations
            .iter()
            .map(|(key, action)| (key.as_str(), action.hint()))
            .collect();
        ui::key_hints(cx, area, &hints, &theme, bg);
        return;
    }
    let mut actions: Vec<(A, &str)> = if app.modal.is_some() {
        Vec::new()
    } else if app.focus == Focus::Assistant && app.assistant.open {
        if app.assistant.pending_permission().is_some() {
            vec![
                (A::PermissionAllow, "allow"),
                (A::PermissionAlways, "always"),
                (A::PermissionDeny, "deny"),
                (A::PermissionNever, "never"),
                (A::NextPane, "focus"),
            ]
        } else {
            vec![
                (A::AssistantSend, "send"),
                (
                    A::AssistantEscape,
                    if app.assistant.busy() {
                        "stop"
                    } else {
                        "leave"
                    },
                ),
                (A::AssistantNew, "new"),
                (A::AssistantHistory, "history"),
                (A::AssistantModel, "model"),
                (A::AssistantScrollUp, "scroll"),
                (A::Assistant, "close"),
            ]
        }
    } else if app.editing() {
        vec![(A::InputSubmit, "done"), (A::InputCancel, "clear")]
    } else {
        match app.tab {
            Screen::Assets => match app.focus {
                Focus::Sidebar => vec![
                    (A::Open, "scope"),
                    (A::SidebarClear, "all"),
                    (A::NextPane, "focus"),
                    (A::Palette, "commands"),
                    (A::Help, "help"),
                ],
                Focus::Detail => match app.assets.tab {
                    AssetTab::Lineage => vec![
                        (A::Open, "go"),
                        (A::LineageFold, "fold"),
                        (A::NextDetailTab, "tabs"),
                        (A::Materialize, "materialize"),
                        (A::Escape, "back"),
                    ],
                    AssetTab::Partitions => vec![
                        (A::Materialize, "materialize"),
                        (A::BackfillRange, "backfill range"),
                        (A::BackfillFailed, "backfill failed"),
                        (A::BackfillMissing, "backfill missing"),
                        (A::AssetRuns, "runs"),
                        (A::Escape, "back"),
                    ],
                    AssetTab::Runs | AssetTab::Events | AssetTab::Automation => vec![
                        (A::Open, "run"),
                        (A::NextDetailTab, "tabs"),
                        (A::Escape, "back"),
                    ],
                    AssetTab::Overview => vec![
                        (A::Open, "latest run"),
                        (A::NextDetailTab, "tabs"),
                        (A::Materialize, "materialize"),
                        (A::AssetRuns, "runs"),
                        (A::Escape, "back"),
                    ],
                },
                _ if !app.assets.marked.is_empty() => vec![
                    (A::Materialize, "materialize selection"),
                    (A::MarkToggle, "toggle"),
                    (A::MarkRange, "range"),
                    (A::ShowMarked, "only these"),
                    (A::Copy, "copy keys"),
                    (A::Escape, "clear"),
                    (A::Palette, "commands"),
                ],
                _ if app.graph_active() => vec![
                    (A::GraphFit, "fit"),
                    (A::GraphFocus, "focus"),
                    (A::GraphLineage, "lineage"),
                    (A::GraphTrace, "trace"),
                    (A::GraphDetails, "detail"),
                    (A::GraphFold, "fold"),
                    (A::FindAsset, "find"),
                    (A::Materialize, "materialize"),
                    (A::ToggleGraph, "list"),
                    (A::Palette, "commands"),
                ],
                _ => vec![
                    (A::Filter, "filter"),
                    (A::Open, "detail"),
                    (A::ToggleGraph, "graph"),
                    (A::Materialize, "materialize"),
                    (A::AssetLineage, "lineage"),
                    (A::AssetPartitions, "partitions"),
                    (A::Palette, "commands"),
                    (A::Assistant, "ask"),
                    (A::Help, "help"),
                ],
            },
            Screen::Runs => match &app.runs.page {
                Some(_) if app.run_pane() == RunPane::Steps => vec![
                    (A::Open, "logs"),
                    (A::Compute, "stdout/err"),
                    (A::Reexecute, "re-execute"),
                    (A::Terminate, "terminate"),
                    (A::CompareRuns, "compare"),
                    (A::Escape, "back"),
                ],
                Some(_) => vec![
                    (A::Filter, "search"),
                    (A::NextError, "next error"),
                    (A::ErrorsOnly, "errors"),
                    (A::LogLevel, "level"),
                    (A::Follow, "follow"),
                    (A::Open, "detail"),
                    (A::Compute, "compute"),
                    (A::Reexecute, "re-exec"),
                    (A::Escape, "back"),
                    // Last, so a narrow row drops these before "back".
                    (A::PreviousError, "previous error"),
                    (A::CompareRuns, "compare"),
                ],
                None => vec![
                    (A::Filter, "filter"),
                    (A::RunFailures, "failures"),
                    (A::Open, "open"),
                    (A::Reexecute, "re-execute"),
                    (A::Terminate, "terminate"),
                    (A::Palette, "commands"),
                    (A::Help, "help"),
                ],
            },
            Screen::Automation => vec![
                (A::Filter, "filter"),
                (A::ToggleInstigator, "start/stop"),
                (A::Open, "ticks"),
                (A::InstigatorRuns, "runs"),
                (A::SensorCursor, "cursor"),
                (A::Help, "help"),
            ],
            Screen::Backfills => vec![
                (A::Open, "runs"),
                (A::RetryBackfill, "retry failed"),
                (A::CancelBackfill, "cancel"),
                (A::Help, "help"),
            ],
            Screen::Locations => vec![
                (A::Open, "assets/error"),
                (A::ReloadLocation, "reload"),
                (A::Help, "help"),
            ],
        }
    };
    // Buttons that only sometimes apply are left out when they do not.
    actions.retain(|(action, _)| {
        !matches!(action, A::SensorCursor | A::FindAsset) || action.available(app)
    });
    action_hints(app, cx, area, &actions, bg);
}

/// Key hints for `actions` with the keys bound to them (unbound actions are
/// left out); each hint runs its action when clicked.
pub fn action_hints(
    app: &App,
    cx: &mut PaintCx<'_, '_>,
    area: Rect,
    actions: &[(crate::keymap::Action, &str)],
    bg: bmux_tui::style::Color,
) {
    let bound: Vec<(String, &str, crate::keymap::Action)> = actions
        .iter()
        .filter_map(|(action, label)| app.keymap.key(*action).map(|key| (key, *label, *action)))
        .collect();
    let hints: Vec<(&str, &str)> = bound.iter().map(|(k, l, _)| (k.as_str(), *l)).collect();
    let rects = ui::key_hints(cx, area, &hints, &app.theme, bg);
    let mut regions = app.regions.borrow_mut();
    for ((_, _, action), rect) in bound.iter().zip(rects) {
        regions.keys.push((*action, rect));
        pointer::action(cx, rect);
    }
}

pub fn toasts(app: &App, cx: &mut PaintCx<'_, '_>, full: Rect) {
    let theme = app.theme;
    let mut y = full.bottom().saturating_sub(3);
    for toast in app.toasts.iter().rev() {
        let icon = match toast.tone {
            Tone::Success => "✓",
            Tone::Error => "✗",
            Tone::Warning => "!",
            _ => "•",
        };
        let max = usize::from(full.width.saturating_sub(8)).min(90);
        let text = ui::ellipsize(&format!(" {icon} {} ", toast.text), max);
        let w = ui::width_of(&text);
        if y <= full.y + 3 {
            break;
        }
        let x = full.right().saturating_sub(w + 2);
        ui::put_str(
            cx,
            x,
            y,
            w,
            &text,
            theme
                .tone_text(toast.tone)
                .bg(color(theme.overlay))
                .add_modifier(Modifier::BOLD),
        );
        y -= 1;
    }
}
