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
    if let Some(down) = app
        .instance
        .data
        .as_ref()
        .map(bdag_client::models::InstanceInfo::unhealthy_daemons)
        .filter(|d| !d.is_empty())
    {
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
    let right = Line::from_spans(right);
    let rw = ui::line_width(&right);
    if rw + buttons_w + x < top.right() {
        ui::put(cx, top.right() - rw - buttons_w, top.y, rw, &right);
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
        Some(field) if editing || !field.is_empty() => {
            let value = field.value();
            let shown = if value.is_empty() && editing {
                Span::styled(format!(" {}", field.placeholder), theme.muted().bg(raised))
            } else {
                Span::styled(format!(" {value}"), theme.text().bg(raised))
            };
            Line::from_spans(vec![
                Span::styled(
                    app.keymap
                        .key(crate::keymap::Action::Filter)
                        .map_or_default(|k| format!(" {k} ")),
                    theme.key(),
                ),
                shown,
                Span::styled(
                    if editing { "▏" } else { "" }.to_owned(),
                    theme.accent().bg(raised),
                ),
            ])
        }
        _ => Line::from_spans(vec![Span::styled(
            app.current_target()
                .map_or_default(|t| format!(" {}", crate::assistant::describe(&t))),
            theme.muted().bg(raised),
        )]),
    };
    ui::put(cx, area.x, area.y, area.width, &left);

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
fn press(app: &App, cx: &mut PaintCx<'_, '_>, action: crate::keymap::Action, rect: Rect) {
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
    let actions: Vec<(A, &str)> = if app.modal.is_some() {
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
                        (A::BackfillFailed, "backfill failed"),
                        (A::BackfillMissing, "backfill missing"),
                        (A::AssetRuns, "runs"),
                        (A::Escape, "back"),
                    ],
                    AssetTab::Events | AssetTab::Automation => vec![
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
