//! The asset browser: scope sidebar, asset list, and detail tabs.

use bdag_client::models::format::{ago, now, timestamp};
use bdag_client::models::{AssetKey, PartitionState};
use bdag_graph::Direction;
use bdag_theme::{Theme, Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui_components::uniform_list::UniformList;

use super::{
    asset_dot, check_mark, health_mark, panel_bg, partition_tone, placeholder, row_bg, strong,
};
use crate::state::{App, AssetTab, Focus, LineageRow, ListKind, Scope};
use crate::ui;

/// One sidebar entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarEntry {
    /// What choosing it selects.
    pub scope: Scope,
    /// Label.
    pub label: String,
    /// Assets inside.
    pub count: usize,
    /// Indentation.
    pub depth: u16,
}

/// Sidebar entries: all, then each location with its groups.
#[must_use]
pub fn sidebar_entries(app: &App) -> Vec<SidebarEntry> {
    let Some(graph) = app.graph() else {
        return Vec::new();
    };
    let mut out = vec![SidebarEntry {
        scope: Scope::All,
        label: "All assets".to_owned(),
        count: graph.len(),
        depth: 0,
    }];
    let mut current: Option<&str> = None;
    for group in graph.groups() {
        if current != Some(group.location.as_str()) {
            current = Some(group.location.as_str());
            let count = graph
                .groups()
                .iter()
                .filter(|g| g.location == group.location)
                .map(|g| g.assets.len())
                .sum();
            out.push(SidebarEntry {
                scope: Scope::Location(group.location.clone()),
                label: group.location.clone(),
                count,
                depth: 0,
            });
        }
        out.push(SidebarEntry {
            scope: Scope::Group {
                location: group.location.clone(),
                name: group.name.clone(),
            },
            label: group.name.clone(),
            count: group.assets.len(),
            depth: 1,
        });
    }
    out
}

/// The lineage tree rows for the detail asset.
#[must_use]
pub fn lineage_rows(app: &App) -> Vec<LineageRow> {
    let (Some(graph), Some(key)) = (app.graph(), app.assets.detail_key.as_ref()) else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for (direction, label) in [
        (Direction::Upstream, "Upstream"),
        (Direction::Downstream, "Downstream"),
    ] {
        let neighbors = graph.neighbors(key, direction);
        rows.push(LineageRow {
            depth: 0,
            key: None,
            direction,
            has_children: !neighbors.is_empty(),
            expanded: true,
            label: Some(format!("{label} ({})", neighbors.len())),
        });
        let mut path = vec![key.clone()];
        push_children(app, graph, key, direction, 1, &mut path, &mut rows);
    }
    rows
}

fn push_children(
    app: &App,
    graph: &bdag_graph::AssetGraph,
    key: &AssetKey,
    direction: Direction,
    depth: usize,
    path: &mut Vec<AssetKey>,
    rows: &mut Vec<LineageRow>,
) {
    for child in graph.neighbors(key, direction) {
        let has_children = !graph.neighbors(child, direction).is_empty();
        let expanded = app
            .assets
            .lineage_expanded
            .contains(&(direction, child.clone()));
        rows.push(LineageRow {
            depth,
            key: Some(child.clone()),
            direction,
            has_children,
            expanded,
            label: None,
        });
        if expanded && !path.contains(child) && rows.len() < 2000 {
            path.push(child.clone());
            push_children(app, graph, child, direction, depth + 1, path, rows);
            path.pop();
        }
    }
}

pub(super) fn sidebar(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    super::pane_region(app, Focus::Sidebar, area);
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let focused = app.focus == Focus::Sidebar;
    let title = Line::from_spans(vec![Span::styled("Locations", theme.title().bg(bg))]);
    let Some(inner) =
        super::panes::body(app, cx, crate::panes::PaneId::Sidebar, area, Some(&title))
    else {
        return;
    };
    app.sidebar_rows = usize::from(inner.height);
    let entries = sidebar_entries(app);
    if entries.is_empty() {
        placeholder(
            cx,
            inner,
            &theme,
            app.tick,
            app.graph.loading,
            app.graph.error.as_deref(),
            "No assets",
        );
        return;
    }
    let scope = app.assets.scope.clone();
    let mut rows = app.assets.sidebar;
    UniformList::new("sidebar", entries.len()).paint(inner, &mut rows, cx, |i, r, selected, cx| {
        let e = &entries[i];
        let bg = row_bg(&theme, selected, focused);
        ui::fill(cx, r, Style::new().bg(bg));
        let active = e.scope == scope;
        let indent = usize::from(e.depth) * 2;
        let marker = if active { "▸" } else { " " };
        let count = e.count.to_string();
        let w = usize::from(r.width);
        let label_w = w.saturating_sub(indent + 2 + count.len() + 2);
        let style = if e.depth == 0 {
            strong(&theme).bg(bg)
        } else {
            theme.text().bg(bg)
        };
        ui::put(
            cx,
            r.x,
            r.y,
            r.width,
            &Line::from_spans(vec![
                Span::styled(marker, theme.accent().bg(bg)),
                Span::styled(" ".repeat(indent + 1), Style::new().bg(bg)),
                Span::styled(ui::pad(&e.label, label_w), style),
                Span::styled(
                    format!("{count:>width$}", width = count.len() + 1),
                    theme.muted().bg(bg),
                ),
            ]),
        );
    });
    app.assets.sidebar = rows;
    super::list_region(app, ListKind::Sidebar, inner, rows.offset(), entries.len());
}

#[allow(clippy::too_many_lines)] // one list painter, rows inline
pub(super) fn list(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    super::pane_region(app, Focus::List, area);
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let focused = matches!(app.focus, Focus::List);
    let total = app.graph().map_or(0, |g| g.len());
    let scope = match &app.assets.scope {
        Scope::All => String::new(),
        Scope::Location(l) => format!(" · {l}"),
        Scope::Group { location, name } => format!(" · {location}/{name}"),
    };
    let title = Line::from_spans(vec![
        Span::styled(format!("◇ Assets{scope}"), theme.title().bg(bg)),
        Span::styled(
            format!("  {}/{total}", app.assets.visible.len()),
            theme.muted().bg(bg),
        ),
        Span::styled(
            if app.assets.marked.is_empty() {
                String::new()
            } else {
                format!("  ✓ {} selected", app.assets.marked.len())
            },
            theme
                .tone_text(Tone::Special)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ),
    ]);
    let Some(inner) = super::panes::body(app, cx, crate::panes::PaneId::Assets, area, Some(&title))
    else {
        return;
    };
    app.viewport_rows = usize::from(inner.height.max(1));
    let Some(graph) = app.graph().cloned() else {
        placeholder(
            cx,
            inner,
            &theme,
            app.tick,
            app.graph.loading || app.graph.error.is_none(),
            app.graph.error.as_deref(),
            "",
        );
        return;
    };
    if app.assets.visible.is_empty() {
        placeholder(
            cx,
            inner,
            &theme,
            app.tick,
            false,
            None,
            &app.keymap.key(crate::keymap::Action::Escape).map_or_else(
                || "No assets match".to_owned(),
                |k| format!("No assets match — {k} clears the filter"),
            ),
        );
        return;
    }
    let now = now();
    let visible = app.assets.visible.clone();
    let mut rows = app.assets.rows;
    let app_ref = &*app;
    UniformList::new("assets", visible.len()).paint(inner, &mut rows, cx, |i, r, selected, cx| {
        let node = &graph.nodes()[visible[i]];
        let marked = app_ref.assets.marked.contains(&visible[i]);
        let bg = if marked && !selected {
            color(bdag_theme::bcode::mix(theme.surface, theme.special, 0.16))
        } else {
            row_bg(&theme, selected, focused)
        };
        ui::fill(cx, r, Style::new().bg(bg));
        let (dot, tone) = asset_dot(app_ref.asset_status(&node.asset_key));
        let when = app_ref
            .latest
            .get(&node.asset_key)
            .and_then(|i| i.latest_materialization.as_ref())
            .and_then(bdag_client::models::MaterializationSummary::epoch_secs)
            .map_or_default(|t| ago(t, now));
        let w = usize::from(r.width);
        let group_w = if w > 90 { 20 } else { 0 };
        let when_w = 9;
        let key_w = w.saturating_sub(3 + group_w + when_w + 3);
        let health = health_mark(app_ref.asset_health(&node.asset_key));
        let key_style = if selected {
            strong(&theme).bg(bg)
        } else {
            theme.text().bg(bg)
        };
        let key = node.asset_key.to_slash();
        let mut spans = vec![
            if marked {
                Span::styled(
                    "✓",
                    theme
                        .tone_text(Tone::Special)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                Span::styled(if selected { "▌" } else { " " }, theme.accent().bg(bg))
            },
            Span::styled(dot, theme.tone_text(tone).bg(bg)),
            health.map_or_else(
                || Span::styled(" ", Style::new().bg(bg)),
                |(mark, tone)| {
                    Span::styled(
                        mark,
                        theme.tone_text(tone).bg(bg).add_modifier(Modifier::BOLD),
                    )
                },
            ),
            Span::styled(
                ui::pad(&ui::ellipsize_middle(&key, key_w), key_w),
                key_style,
            ),
            Span::styled(
                if node.is_partitioned { "▦" } else { " " },
                theme.muted().bg(bg),
            ),
            Span::styled(" ", Style::new().bg(bg)),
        ];
        if group_w > 0 {
            spans.push(Span::styled(
                ui::pad(&node.group_name, group_w),
                theme.muted().bg(bg),
            ));
        }
        spans.push(Span::styled(
            format!("{when:>when_w$}"),
            theme.muted().bg(bg),
        ));
        ui::put(cx, r.x, r.y, r.width, &Line::from_spans(spans));
    });
    app.assets.rows = rows;
    super::list_region(app, ListKind::Assets, inner, rows.offset(), visible.len());
}

pub(super) fn detail(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    super::pane_region(app, Focus::Detail, area);
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let focused = app.focus == Focus::Detail;
    let Some(key) = app.assets.detail_key.clone() else {
        let Some(inner) =
            super::panes::body(app, cx, crate::panes::PaneId::AssetDetail, area, None)
        else {
            return;
        };
        placeholder(cx, inner, &theme, app.tick, false, None, "Select an asset");
        return;
    };
    let title = Line::from_spans(vec![Span::styled(
        ui::ellipsize_middle(&key.to_slash(), usize::from(area.width.saturating_sub(6))),
        theme.title().bg(bg),
    )]);
    let Some(inner) = super::panes::body(
        app,
        cx,
        crate::panes::PaneId::AssetDetail,
        area,
        Some(&title),
    ) else {
        return;
    };
    if inner.height < 3 {
        return;
    }
    // Detail tabs.
    let mut spans = Vec::new();
    let mut tab_x = inner.x;
    // Full labels where they fit: shorten only as many as needed, those
    // that save the most first.
    let width_of = |t: AssetTab, short: bool| {
        let label = if short { t.short_label() } else { t.label() };
        label.len() + 3
    };
    let mut short = [false; AssetTab::ALL.len()];
    let mut by_saving: Vec<usize> = (0..AssetTab::ALL.len()).collect();
    by_saving.sort_by_key(|&i| {
        let t = AssetTab::ALL[i];
        std::cmp::Reverse(width_of(t, false) - width_of(t, true))
    });
    for i in by_saving {
        let total: usize = AssetTab::ALL
            .iter()
            .zip(short)
            .map(|(t, s)| width_of(*t, s))
            .sum();
        if total <= usize::from(inner.width) {
            break;
        }
        short[i] = true;
    }
    for (tab, short) in AssetTab::ALL.into_iter().zip(short) {
        let active = tab == app.assets.tab;
        let style = if active {
            theme.badge(Tone::Info)
        } else {
            theme.muted().bg(bg)
        };
        let label = format!(
            " {} ",
            if short {
                tab.short_label()
            } else {
                tab.label()
            }
        );
        let w = ui::width_of(&label);
        let rect = Rect::new(tab_x, inner.y, w, 1);
        app.regions.borrow_mut().asset_tabs.push((tab, rect));
        crate::view::pointer::action(cx, rect);
        tab_x += w + 1;
        spans.push(Span::styled(label, style));
        spans.push(Span::styled(" ", Style::new().bg(bg)));
    }
    ui::put(cx, inner.x, inner.y, inner.width, &Line::from_spans(spans));
    let body = Rect::new(
        inner.x,
        inner.y + 2,
        inner.width,
        inner.height.saturating_sub(2),
    );
    app.assets.detail_rows = usize::from(body.height);
    match app.assets.tab {
        AssetTab::Overview => overview(app, cx, body, &key),
        AssetTab::Lineage => lineage(app, cx, body, focused),
        AssetTab::Partitions => partitions(app, cx, body, focused),
        AssetTab::Runs => asset_runs(app, cx, body, focused),
        AssetTab::Events => events(app, cx, body, focused),
        AssetTab::Automation => automation(app, cx, body, focused),
    }
}

fn kv(cx: &mut PaintCx<'_, '_>, x: u16, y: u16, w: u16, theme: &Theme, label: &str, value: &Line) {
    let bg = panel_bg(theme);
    ui::put_str(cx, x, y, 12, &format!("{label:<11}"), theme.muted().bg(bg));
    ui::put(cx, x + 12, y, w.saturating_sub(12), value);
}

#[allow(clippy::too_many_lines)] // a linear stack of fields
fn overview(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect, key: &AssetKey) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let Some(node) = app.graph().and_then(|g| g.get(key)).cloned() else {
        return;
    };
    let now = now();
    let mut y = area.y;
    let w = area.width;
    let text = |s: String| Line::from_spans(vec![Span::styled(s, theme.text().bg(bg))]);
    let muted = |s: String| Line::from_spans(vec![Span::styled(s, theme.muted().bg(bg))]);
    let bottom = area.bottom();
    let put = |cx: &mut PaintCx<'_, '_>, y: &mut u16, label: &str, value: Line| {
        if *y < bottom {
            kv(cx, area.x, *y, w, &theme, label, &value);
            *y += 1;
        }
    };
    let status = app.asset_status(key);
    let (dot, tone) = asset_dot(status);
    put(
        cx,
        &mut y,
        "status",
        Line::from_spans(vec![Span::styled(
            format!("{dot} {status:?}"),
            theme.tone_text(tone).bg(bg).add_modifier(Modifier::BOLD),
        )]),
    );
    if let Some(info) = app.latest.get(key) {
        if let Some(m) = &info.latest_materialization {
            let when = m
                .epoch_secs()
                .map_or_default(|t| format!("{} ({})", ago(t, now), timestamp(t)));
            put(cx, &mut y, "last mat.", text(when));
            put(
                cx,
                &mut y,
                "",
                muted(format!(
                    "run {}{}",
                    &m.run_id[..8.min(m.run_id.len())],
                    m.partition
                        .as_ref()
                        .map_or_default(|p| format!(" · partition {p}"))
                )),
            );
        } else {
            put(cx, &mut y, "last mat.", muted("never".to_owned()));
        }
        if let Some(run) = &info.latest_run {
            put(
                cx,
                &mut y,
                "latest run",
                Line::from_spans(vec![
                    Span::styled(
                        format!("{} {}", super::run_glyph(run.status), run.status.label()),
                        theme.tone_text(super::run_tone(run.status)).bg(bg),
                    ),
                    Span::styled(
                        format!("  {}", &run.id[..8.min(run.id.len())]),
                        theme.muted().bg(bg),
                    ),
                ]),
            );
        }
        if !info.in_progress_run_ids.is_empty() || !info.unstarted_run_ids.is_empty() {
            put(
                cx,
                &mut y,
                "active",
                text(format!(
                    "{} running, {} queued",
                    info.in_progress_run_ids.len(),
                    info.unstarted_run_ids.len()
                )),
            );
        }
    }
    let detail = app.assets.detail.data.as_ref();
    let health = app.asset_health(key);
    if let Some(h) = health.filter(|h| h.asset_health != bdag_client::models::HealthStatus::Unknown)
    {
        let tone = match h.asset_health {
            bdag_client::models::HealthStatus::Healthy => Tone::Success,
            bdag_client::models::HealthStatus::Warning => Tone::Warning,
            bdag_client::models::HealthStatus::Degraded => Tone::Error,
            _ => Tone::Muted,
        };
        let problems = h.problems();
        let mut spans = vec![Span::styled(
            h.asset_health.label().to_owned(),
            theme.tone_text(tone).bg(bg).add_modifier(Modifier::BOLD),
        )];
        if !problems.is_empty() {
            spans.push(Span::styled(
                format!(" · {}", problems.join(" · ")),
                theme.tone_text(tone).bg(bg),
            ));
        }
        put(cx, &mut y, "health", Line::from_spans(spans));
    }
    if let Some(stale) = detail.and_then(|d| d.stale) {
        use bdag_client::models::StaleStatus;
        let (label, tone) = match stale {
            StaleStatus::Fresh => ("up to date", Tone::Success),
            StaleStatus::Stale => ("stale", Tone::Warning),
            StaleStatus::Missing => ("missing", Tone::Muted),
        };
        put(
            cx,
            &mut y,
            "data",
            Line::from_spans(vec![Span::styled(label, theme.tone_text(tone).bg(bg))]),
        );
        for cause in detail
            .map_or(&[][..], |d| d.stale_causes.as_slice())
            .iter()
            .take(3)
        {
            let dep = cause
                .dependency
                .as_ref()
                .map_or_default(|d| format!(" ({})", d.to_slash()));
            put(cx, &mut y, "", muted(format!("{}{dep}", cause.reason)));
        }
    }
    if let Some(f) = detail
        .map(|d| &d.freshness)
        .filter(|f| f.policy.is_some() || f.minutes_late.is_some())
    {
        let mut spans = Vec::new();
        if let Some(late) = f.minutes_late {
            spans.push(Span::styled(
                format!(
                    "{} late ",
                    bdag_client::models::format::duration(late * 60.0)
                ),
                theme
                    .tone_text(Tone::Error)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        if let Some(policy) = &f.policy {
            spans.push(Span::styled(policy.clone(), theme.text().bg(bg)));
        }
        put(cx, &mut y, "freshness", Line::from_spans(spans));
    }
    if let Some(checks) = detail.map(|d| &d.checks).filter(|c| !c.is_empty()) {
        let passed = checks
            .iter()
            .filter(|c| {
                c.execution_for_latest_materialization
                    .as_ref()
                    .is_some_and(|e| e.status == bdag_client::models::CheckStatus::Succeeded)
            })
            .count();
        put(
            cx,
            &mut y,
            "checks",
            muted(format!("{passed}/{} passing", checks.len())),
        );
        for check in checks {
            let execution = check.execution_for_latest_materialization.as_ref();
            let (mark, tone) = check_mark(execution);
            let mut spans = vec![
                Span::styled(format!("{mark} "), theme.tone_text(tone).bg(bg)),
                Span::styled(check.name.clone(), theme.text().bg(bg)),
            ];
            if check.blocking {
                spans.push(Span::styled(" blocking", theme.muted().bg(bg)));
            }
            if let Some(message) = execution
                .and_then(|e| e.evaluation.as_ref())
                .and_then(|e| e.description.as_deref())
                .filter(|_| tone != Tone::Success)
            {
                spans.push(Span::styled(
                    format!(" · {}", message.lines().next().unwrap_or_default()),
                    theme.tone_text(tone).bg(bg),
                ));
            }
            put(cx, &mut y, "", Line::from_spans(spans));
        }
    }
    y += 1;
    put(cx, &mut y, "group", text(node.group_name.clone()));
    put(
        cx,
        &mut y,
        "location",
        text(node.repository.location.name.clone()),
    );
    if !node.kinds.is_empty() {
        put(cx, &mut y, "kinds", text(node.kinds.join(", ")));
    }
    if let Some(op) = &node.op_name {
        put(cx, &mut y, "op", text(op.clone()));
    }
    if let Some(def) = &node.partition_definition {
        put(
            cx,
            &mut y,
            "partitions",
            text(
                def.description
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
            ),
        );
    }
    if let Some(stats) = app
        .assets
        .detail
        .data
        .as_ref()
        .and_then(|d| d.partition_stats)
    {
        put(
            cx,
            &mut y,
            "",
            Line::from_spans(vec![
                Span::styled(
                    format!("{} ✓ ", stats.num_materialized),
                    theme.tone_text(Tone::Success).bg(bg),
                ),
                Span::styled(
                    format!("{} ✗ ", stats.num_failed),
                    theme.tone_text(Tone::Error).bg(bg),
                ),
                Span::styled(
                    format!("{} … ", stats.num_materializing),
                    theme.tone_text(Tone::Info).bg(bg),
                ),
                Span::styled(
                    format!(
                        "{} missing  of {}",
                        stats.num_missing(),
                        stats.num_partitions
                    ),
                    theme.muted().bg(bg),
                ),
            ]),
        );
        if y < area.bottom() && stats.num_partitions > 0 {
            #[allow(clippy::cast_precision_loss)] // counts are small
            let fraction = stats.num_materialized as f64 / stats.num_partitions as f64;
            ui::gradient_bar(
                cx,
                Rect::new(area.x + 12, y, w.saturating_sub(14).min(40), 1),
                fraction,
                &theme,
                bg,
            );
            y += 1;
        }
    }
    if let Some(auto) = node
        .automation_condition
        .as_ref()
        .and_then(|a| a.label.clone())
    {
        put(cx, &mut y, "automation", text(auto));
    }
    let owners: Vec<String> = node
        .owners
        .iter()
        .map(bdag_client::models::Owner::display)
        .collect();
    if !owners.is_empty() {
        put(cx, &mut y, "owners", text(owners.join(", ")));
    }
    let jobs: Vec<&String> = node
        .job_names
        .iter()
        .filter(|j| !j.starts_with("__ASSET_JOB"))
        .collect();
    if !jobs.is_empty() {
        put(
            cx,
            &mut y,
            "jobs",
            text(
                jobs.iter()
                    .map(|j| j.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
        );
    }
    put(
        cx,
        &mut y,
        "lineage",
        muted(format!(
            "{} upstream · {} downstream",
            node.dependency_keys.len(),
            node.depended_by_keys.len()
        )),
    );
    if let Some(description) = &node.description {
        y += 1;
        for line in ui::wrap(description.trim(), usize::from(w)) {
            if y >= area.bottom() {
                break;
            }
            ui::put_str(cx, area.x, y, w, &line, theme.text().bg(bg));
            y += 1;
        }
    }
    if app.assets.detail.loading && y < area.bottom() {
        ui::put_str(
            cx,
            area.x,
            area.bottom() - 1,
            w,
            &format!("{} loading…", ui::spinner(app.tick)),
            theme.accent().bg(bg),
        );
    }
}

fn lineage(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect, focused: bool) {
    let theme = app.theme;
    let rows = lineage_rows(app);
    if rows.is_empty() {
        return;
    }
    app.assets.lineage_cursor = app.assets.lineage_cursor.min(rows.len() - 1);
    let height = usize::from(area.height);
    let cursor = app.assets.lineage_cursor;
    let start = cursor.saturating_sub(height.saturating_sub(1).min(height / 2));
    let start = start.min(rows.len().saturating_sub(height));
    super::list_region(app, ListKind::Lineage, area, start, rows.len());
    for (row_i, row) in rows.iter().enumerate().skip(start).take(height) {
        let y = area.y + u16::try_from(row_i - start).unwrap_or(0);
        let selected = row_i == cursor;
        let bg = row_bg(&theme, selected, focused);
        let r = Rect::new(area.x, y, area.width, 1);
        ui::fill(cx, r, Style::new().bg(bg));
        if let Some(label) = &row.label {
            let arrow = if row.direction == Direction::Upstream {
                "↑"
            } else {
                "↓"
            };
            ui::put_str(
                cx,
                r.x,
                y,
                r.width,
                &format!("{arrow} {label}"),
                theme.title().bg(bg),
            );
            continue;
        }
        let Some(key) = &row.key else { continue };
        let (dot, tone) = asset_dot(app.asset_status(key));
        let fold = match (row.has_children, row.expanded) {
            (false, _) => "  ",
            (true, false) => "▸ ",
            (true, true) => "▾ ",
        };
        let indent = "  ".repeat(row.depth);
        let used = indent.len() + 4;
        let key_w = usize::from(r.width).saturating_sub(used);
        ui::put(
            cx,
            r.x,
            y,
            r.width,
            &Line::from_spans(vec![
                Span::styled(indent, Style::new().bg(bg)),
                Span::styled(fold, theme.muted().bg(bg)),
                Span::styled(format!("{dot} "), theme.tone_text(tone).bg(bg)),
                Span::styled(
                    ui::ellipsize_middle(&key.to_slash(), key_w),
                    if selected {
                        strong(&theme).bg(bg)
                    } else {
                        theme.text().bg(bg)
                    },
                ),
            ]),
        );
    }
}

#[allow(clippy::too_many_lines)] // summary, cursor line, and grid in one layout
fn partitions(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect, focused: bool) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let partitioned = app
        .assets
        .detail_key
        .as_ref()
        .and_then(|k| app.graph().and_then(|g| g.get(k)))
        .is_some_and(|n| n.is_partitioned);
    if !partitioned {
        placeholder(
            cx,
            area,
            &theme,
            app.tick,
            false,
            None,
            &app.keymap
                .key(crate::keymap::Action::Materialize)
                .map_or_else(
                    || "Not partitioned".to_owned(),
                    |k| format!("Not partitioned — press {k} to materialize"),
                ),
        );
        return;
    }
    let Some(parts) = app.assets.partitions.data.as_ref() else {
        placeholder(
            cx,
            area,
            &theme,
            app.tick,
            app.assets.partitions.loading || app.assets.partitions.error.is_none(),
            app.assets.partitions.error.as_deref(),
            "",
        );
        return;
    };
    if parts.is_empty() {
        placeholder(
            cx,
            area,
            &theme,
            app.tick,
            false,
            None,
            "No partitions defined",
        );
        return;
    }
    let count = |s: PartitionState| parts.iter().filter(|p| p.state == s).count();
    let summary = Line::from_spans(vec![
        Span::styled(
            format!("{} ✓  ", count(PartitionState::Materialized)),
            theme.tone_text(Tone::Success).bg(bg),
        ),
        Span::styled(
            format!("{} ✗  ", count(PartitionState::Failed)),
            theme.tone_text(Tone::Error).bg(bg),
        ),
        Span::styled(
            format!("{} …  ", count(PartitionState::Materializing)),
            theme.tone_text(Tone::Info).bg(bg),
        ),
        Span::styled(
            format!("{} missing", count(PartitionState::Missing)),
            theme.muted().bg(bg),
        ),
    ]);
    ui::put(cx, area.x, area.y, area.width, &summary);
    let cursor = app.assets.partition_cursor.min(parts.len() - 1);
    let selected = &parts[cursor];
    ui::put(
        cx,
        area.x,
        area.y + 1,
        area.width,
        &Line::from_spans(vec![
            Span::styled("▸ ", theme.accent().bg(bg)),
            Span::styled(selected.key.clone(), strong(&theme).bg(bg)),
            Span::styled(
                format!("  {:?}", selected.state),
                theme.tone_text(partition_tone(selected.state)).bg(bg),
            ),
        ]),
    );
    // Grid: keys short enough get labeled cells; otherwise square cells.
    let grid = Rect::new(
        area.x,
        area.y + 3,
        area.width,
        area.height.saturating_sub(3),
    );
    if let Some(shape) = matrix_shape(parts) {
        partition_matrix(app, cx, grid, &shape, cursor, focused);
        return;
    }
    let max_key = parts
        .iter()
        .map(|p| ui::width_of(&p.key))
        .max()
        .unwrap_or(1);
    let cell_w: u16 = if max_key <= 10 { max_key + 2 } else { 2 };
    let cols = usize::from((grid.width / cell_w).max(1));
    let rows_visible = usize::from(grid.height.max(1));
    let cursor_row = cursor / cols;
    let first_row = cursor_row.saturating_sub(rows_visible.saturating_sub(1));
    for (i, p) in parts
        .iter()
        .enumerate()
        .skip(first_row * cols)
        .take(rows_visible * cols)
    {
        let row = i / cols - first_row;
        let col = i % cols;
        let x = grid.x + u16::try_from(col).unwrap_or(0) * cell_w;
        let y = grid.y + u16::try_from(row).unwrap_or(0);
        app.regions.borrow_mut().cells.push((
            ListKind::Partitions,
            i,
            Rect::new(x, y, cell_w.min(grid.right().saturating_sub(x)), 1),
        ));
        let tone = partition_tone(p.state);
        let is_cursor = i == cursor;
        let style = if is_cursor && focused {
            Style::new()
                .fg(color(theme.bg))
                .bg(color(theme.accent))
                .add_modifier(Modifier::BOLD)
        } else if p.state == PartitionState::Missing {
            Style::new().fg(color(theme.muted)).bg(color(theme.raised))
        } else {
            Style::new().fg(color(theme.bg)).bg(color(theme.tone(tone)))
        };
        let text = if cell_w > 2 {
            format!("{} ", ui::pad(&p.key, usize::from(cell_w - 1)))
        } else if is_cursor {
            "◆ ".to_owned()
        } else {
            "  ".to_owned()
        };
        ui::put_str(
            cx,
            x,
            y,
            cell_w.saturating_sub(u16::from(cell_w <= 2)).max(1),
            &text,
            style,
        );
    }
    // Remember the column count for up/down movement.
    app.assets.partition_cols = cols;
}

/// A two-dimensional partitioning as rows and columns: keys are
/// `a|b`, ordered by the primary dimension, then the secondary.
struct MatrixShape {
    /// Primary keys (rows), in order.
    rows: Vec<String>,
    /// Secondary keys (columns), in order.
    cols: Vec<String>,
    /// Partition states, row-major.
    states: Vec<PartitionState>,
}

fn matrix_shape(parts: &[bdag_client::models::PartitionStatus]) -> Option<MatrixShape> {
    let split: Vec<(&str, &str)> = parts
        .iter()
        .map(|p| p.key.split_once('|'))
        .collect::<Option<_>>()?;
    let first = *split.first()?;
    // The primary part is the one the leading run of keys shares.
    let primary_left = split.get(1).is_none_or(|second| second.0 == first.0);
    let pairs: Vec<(&str, &str)> = split
        .iter()
        .map(|&(a, b)| if primary_left { (a, b) } else { (b, a) })
        .collect();
    let n_cols = pairs.iter().take_while(|k| k.0 == pairs[0].0).count();
    if n_cols == 0 || !pairs.len().is_multiple_of(n_cols) {
        return None;
    }
    let cols: Vec<String> = pairs[..n_cols].iter().map(|k| k.1.to_owned()).collect();
    let rows: Vec<String> = pairs
        .chunks(n_cols)
        .map(|chunk| chunk[0].0.to_owned())
        .collect();
    Some(MatrixShape {
        rows,
        cols,
        states: parts.iter().map(|p| p.state).collect(),
    })
}

/// Multi-partitions as a matrix: primary keys down, secondary keys across.
fn partition_matrix(
    app: &mut App,
    cx: &mut PaintCx<'_, '_>,
    grid: Rect,
    shape: &MatrixShape,
    cursor: usize,
    focused: bool,
) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let label_w = shape
        .rows
        .iter()
        .map(|r| ui::width_of(r))
        .max()
        .unwrap_or(1)
        .min(16);
    let col_label = shape
        .cols
        .iter()
        .map(|c| ui::width_of(c))
        .max()
        .unwrap_or(1);
    // Labeled columns when they are short, else square cells.
    let cell_w: u16 = if col_label <= 8 { col_label + 1 } else { 2 };
    let n_cols = shape.cols.len();
    let x0 = grid.x + label_w + 1;
    // Header: the secondary keys.
    if cell_w > 2 {
        for (c, name) in shape.cols.iter().enumerate() {
            let x = x0 + u16::try_from(c).unwrap_or(0) * cell_w;
            if x + cell_w <= grid.right() {
                ui::put_str(cx, x, grid.y, cell_w, name, theme.muted().bg(bg));
            }
        }
    }
    let body_y = grid.y + 1;
    let rows_visible = usize::from(grid.height.saturating_sub(1).max(1));
    let cursor_row = cursor / n_cols;
    let first_row = cursor_row.saturating_sub(rows_visible.saturating_sub(1));
    for (r, name) in shape
        .rows
        .iter()
        .enumerate()
        .skip(first_row)
        .take(rows_visible)
    {
        let y = body_y + u16::try_from(r - first_row).unwrap_or(0);
        ui::put_str(
            cx,
            grid.x,
            y,
            label_w,
            &ui::ellipsize(name, usize::from(label_w)),
            theme.muted().bg(bg),
        );
        for c in 0..n_cols {
            let i = r * n_cols + c;
            let x = x0 + u16::try_from(c).unwrap_or(0) * cell_w;
            if x + cell_w > grid.right() {
                break;
            }
            let state = shape.states[i];
            app.regions.borrow_mut().cells.push((
                ListKind::Partitions,
                i,
                Rect::new(x, y, cell_w, 1),
            ));
            let style = if i == cursor && focused {
                Style::new().fg(color(theme.bg)).bg(color(theme.accent))
            } else if state == PartitionState::Missing {
                Style::new().fg(color(theme.muted)).bg(color(theme.raised))
            } else {
                Style::new()
                    .fg(color(theme.bg))
                    .bg(color(theme.tone(partition_tone(state))))
            };
            let text = if i == cursor { "◆" } else { " " };
            ui::put_str(cx, x, y, cell_w.saturating_sub(1).max(1), text, style);
        }
    }
    // Up/down move a row of the matrix.
    app.assets.partition_cols = n_cols;
}

/// Automation condition evaluations: the recent ones, then the selected
/// one's condition tree with what was true.
#[allow(clippy::too_many_lines)] // the list, then the tree
fn automation(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect, focused: bool) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let evaluations = match &app.assets.evaluations.data {
        Some(e) if !e.is_empty() => e,
        Some(_) => {
            let note = app
                .assets
                .detail_key
                .as_ref()
                .and_then(|k| app.graph()?.get(k))
                .and_then(|n| n.automation_condition.as_ref())
                .map_or(
                    "This asset has no automation condition",
                    |_| "No evaluations yet",
                );
            placeholder(cx, area, &theme, app.tick, false, None, note);
            return;
        }
        None => {
            placeholder(
                cx,
                area,
                &theme,
                app.tick,
                app.assets.evaluations.loading,
                app.assets.evaluations.error.as_deref(),
                "",
            );
            return;
        }
    };
    let now = now();
    let list_h = (area.height / 3)
        .max(3)
        .min(u16::try_from(evaluations.len()).unwrap_or(3));
    let cursor = app.assets.evaluation_cursor.min(evaluations.len() - 1);
    let start = cursor.saturating_sub(usize::from(list_h).saturating_sub(1));
    super::list_region(
        app,
        ListKind::Evaluations,
        Rect::new(area.x, area.y, area.width, list_h),
        start,
        evaluations.len(),
    );
    for (i, e) in evaluations
        .iter()
        .enumerate()
        .skip(start)
        .take(usize::from(list_h))
    {
        let y = area.y + u16::try_from(i - start).unwrap_or(0);
        let rbg = row_bg(&theme, i == cursor, focused);
        let r = Rect::new(area.x, y, area.width, 1);
        ui::fill(cx, r, Style::new().bg(rbg));
        let requested = e.num_requested.unwrap_or_default();
        let (mark, tone) = if requested > 0 {
            ("▶", Tone::Success)
        } else {
            ("·", Tone::Muted)
        };
        let what = if requested > 0 {
            let runs = if e.run_ids.is_empty() {
                String::new()
            } else {
                format!(
                    " · {}",
                    bdag_client::models::format::plural(e.run_ids.len(), "run", "runs")
                )
            };
            format!("requested {requested}{runs}")
        } else {
            "nothing requested".to_owned()
        };
        ui::put(
            cx,
            r.x,
            y,
            r.width,
            &Line::from_spans(vec![
                Span::styled(format!("{mark} "), theme.tone_text(tone).bg(rbg)),
                Span::styled(
                    format!("{:>9}  ", ago(e.timestamp, now)),
                    theme.muted().bg(rbg),
                ),
                Span::styled(what, theme.text().bg(rbg)),
            ]),
        );
    }
    // The selected evaluation's condition tree.
    let Some(selected) = evaluations.get(cursor) else {
        return;
    };
    let top = area.y + list_h + 1;
    if top >= area.bottom() {
        return;
    }
    ui::section(cx, area.x, top, area.width, "CONDITION", &theme, bg);
    for (row, (depth, node)) in selected
        .tree()
        .into_iter()
        .take(usize::from(area.bottom().saturating_sub(top + 1)))
        .enumerate()
    {
        let y = top + 1 + u16::try_from(row).unwrap_or(0);
        let (mark, tone) = if node.is_true() {
            ("✓", Tone::Success)
        } else {
            ("✗", Tone::Muted)
        };
        let count = match (node.is_partitioned, node.num_true, node.num_candidates) {
            (true, Some(t), Some(c)) => format!("  {t}/{c}"),
            (true, Some(t), None) => format!("  {t}"),
            _ => String::new(),
        };
        let indent = "  ".repeat(depth.min(12));
        let label_w =
            usize::from(area.width).saturating_sub(indent.len() + 2 + count.chars().count());
        ui::put(
            cx,
            area.x,
            y,
            area.width,
            &Line::from_spans(vec![
                Span::styled(indent, Style::new().bg(bg)),
                Span::styled(format!("{mark} "), theme.tone_text(tone).bg(bg)),
                Span::styled(
                    ui::ellipsize(&node.label(), label_w),
                    if node.is_true() {
                        theme.text().bg(bg)
                    } else {
                        theme.muted().bg(bg)
                    },
                ),
                Span::styled(count, theme.muted().bg(bg)),
            ]),
        );
    }
}

/// The runs that touched the asset: status, id, when, how long, partition
/// and who launched it.
fn asset_runs(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect, focused: bool) {
    let theme = app.theme;
    let runs = match &app.assets.asset_runs.data {
        Some(r) if !r.is_empty() => r,
        Some(_) => {
            placeholder(
                cx,
                area,
                &theme,
                app.tick,
                false,
                None,
                "No runs have materialized this asset yet",
            );
            return;
        }
        None => {
            placeholder(
                cx,
                area,
                &theme,
                app.tick,
                app.assets.asset_runs.loading,
                app.assets.asset_runs.error.as_deref(),
                "",
            );
            return;
        }
    };
    let now = now();
    let cursor = app.assets.asset_runs_cursor.min(runs.len() - 1);
    let rows = usize::from(area.height);
    let start = cursor.saturating_sub(rows.saturating_sub(1));
    super::list_region(app, ListKind::AssetRuns, area, start, runs.len());
    for (i, run) in runs.iter().enumerate().skip(start).take(rows) {
        let y = area.y + u16::try_from(i - start).unwrap_or(0);
        let selected = i == cursor;
        let rbg = row_bg(&theme, selected, focused);
        let r = Rect::new(area.x, y, area.width, 1);
        ui::fill(cx, r, Style::new().bg(rbg));
        let tone = super::run_tone(run.status);
        let mut spans = vec![
            Span::styled(
                format!("{} ", super::run_glyph(run.status)),
                theme.tone_text(tone).bg(rbg),
            ),
            Span::styled(
                format!("{:<9} ", run.status.label()),
                theme.tone_text(tone).bg(rbg),
            ),
            Span::styled(
                format!("{} ", &run.run_id[..8.min(run.run_id.len())]),
                theme.text().bg(rbg),
            ),
            Span::styled(
                format!("{:>9} ", ago(run.creation_time, now)),
                theme.muted().bg(rbg),
            ),
            Span::styled(
                format!(
                    "{:>8} ",
                    run.duration(now)
                        .map_or_default(bdag_client::models::format::duration)
                ),
                theme.muted().bg(rbg),
            ),
        ];
        if let Some(partition) = run.partition() {
            spans.push(Span::styled(
                format!("{partition} "),
                theme.accent().bg(rbg),
            ));
        }
        spans.push(Span::styled(run.launched_by(), theme.muted().bg(rbg)));
        ui::put(cx, r.x, y, r.width, &Line::from_spans(spans));
    }
}

#[allow(clippy::too_many_lines)] // list then metadata in one layout
fn events(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect, focused: bool) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let Some(detail) = &app.assets.detail.data else {
        placeholder(
            cx,
            area,
            &theme,
            app.tick,
            app.assets.detail.loading,
            app.assets.detail.error.as_deref(),
            "",
        );
        return;
    };
    if detail.events.is_empty() {
        placeholder(
            cx,
            area,
            &theme,
            app.tick,
            false,
            None,
            "No materializations or observations yet",
        );
        return;
    }
    let now = now();
    let list_h = (area.height / 2)
        .max(3)
        .min(u16::try_from(detail.events.len()).unwrap_or(3));
    let cursor = app.assets.events_cursor.min(detail.events.len() - 1);
    let start = cursor.saturating_sub(usize::from(list_h).saturating_sub(1));
    super::list_region(
        app,
        ListKind::Events,
        Rect::new(area.x, area.y, area.width, list_h),
        start,
        detail.events.len(),
    );
    for (i, e) in detail
        .events
        .iter()
        .enumerate()
        .skip(start)
        .take(usize::from(list_h))
    {
        let y = area.y + u16::try_from(i - start).unwrap_or(0);
        let selected = i == cursor;
        let rbg = row_bg(&theme, selected, focused);
        let r = Rect::new(area.x, y, area.width, 1);
        ui::fill(cx, r, Style::new().bg(rbg));
        let kind = if e.typename.starts_with("Observation") {
            "obs"
        } else {
            "mat"
        };
        ui::put(
            cx,
            r.x,
            y,
            r.width,
            &Line::from_spans(vec![
                Span::styled(format!("{kind} "), theme.accent().bg(rbg)),
                Span::styled(
                    format!("{:>9} ", e.epoch_secs().map_or_default(|t| ago(t, now))),
                    theme.muted().bg(rbg),
                ),
                Span::styled(
                    format!("{} ", &e.run_id[..8.min(e.run_id.len())]),
                    theme.text().bg(rbg),
                ),
                Span::styled(
                    e.partition.clone().unwrap_or_default(),
                    theme.muted().bg(rbg),
                ),
            ]),
        );
    }
    let e = &detail.events[cursor];
    let mut y = area.y + list_h + 1;
    if y < area.bottom() {
        ui::section(
            cx,
            area.x,
            y,
            area.width,
            &format!("METADATA ({})", e.metadata_entries.len()),
            &theme,
            bg,
        );
        y += 1;
    }
    if let Some(description) = &e.description {
        for line in ui::wrap(description, usize::from(area.width)) {
            if y >= area.bottom() {
                return;
            }
            ui::put_str(cx, area.x, y, area.width, &line, theme.text().bg(bg));
            y += 1;
        }
    }
    for m in &e.metadata_entries {
        if y >= area.bottom() {
            break;
        }
        let label_w = 18usize.min(usize::from(area.width / 3));
        ui::put(
            cx,
            area.x,
            y,
            area.width,
            &Line::from_spans(vec![
                Span::styled(ui::pad(&m.label, label_w), theme.muted().bg(bg)),
                Span::styled(" ", Style::new().bg(bg)),
                Span::styled(
                    m.value().lines().next().unwrap_or_default().to_owned(),
                    theme.text().bg(bg),
                ),
            ]),
        );
        y += 1;
    }
}
