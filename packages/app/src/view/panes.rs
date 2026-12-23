//! Painting panes: the layout's chrome (borders, titles, window controls,
//! minimized strips) drawn by BMUX `PanelLayoutComponent`, then each pane's
//! body inside its border.
//!
//! A pane's title is worked out by its view, so views run twice: first only
//! up to their title ([`body`] records it and stops them), then for real.

use bdag_theme::{Theme, Tone, color};
use bmux_tui::chrome::BorderSet;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui_components::pane::PaneStyles;
use bmux_tui_components::panel_layout::{
    PanelChrome, PanelContent, PanelKeymap, PanelLayoutComponent,
};
use bmux_tui_components::theme::ComponentChrome;

use super::{assets, assistant, automation, backfills, graph, locations, panel_bg, runs};
use crate::panes::{PaneFrame, PaneId};
use crate::state::{App, AssetView};
use crate::ui;

/// The id of the panes component (its hit regions start with it).
pub const ID: &str = "bdag.panes";

/// Lay out and paint every pane of the current screen in `body`.
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>, body: Rect) {
    let frames = app.layout_panes(body);
    if !frames.iter().any(|f| f.id == PaneId::Sidebar) {
        app.sidebar_rows = 0;
    }
    let bodies: Vec<PaneFrame> = frames
        .into_iter()
        .filter(|f| f.rect.width > 0 && f.rect.height > 0 && !f.shape.minimized())
        .collect();
    app.panes.titling.set(true);
    for frame in &bodies {
        paint(app, cx, *frame);
    }
    app.panes.titling.set(false);
    component(app).paint_at(cx, body);
    for frame in &bodies {
        paint(app, cx, *frame);
    }
    // Over the bodies: the divider being dragged, where a pane would go.
    component(app).paint_overlays_at(cx, body);
}

/// The panes component: the layout with each pane's title (as its body
/// painted it), the app's styles, and no keys of its own (the app's keymap
/// runs layout commands).
#[must_use]
pub fn component(app: &App) -> PanelLayoutComponent<'_, PaneId> {
    let titles = app.regions.borrow().pane_titles.clone();
    PanelLayoutComponent::new(ID, &app.panes.layout)
        .contents(|pane| {
            let title = titles
                .iter()
                .find(|(p, _)| p == pane)
                .map_or_else(|| Line::from(pane.name()), |(_, title)| title.clone());
            // A cell of room on each side, as the other frames have.
            let mut spans = vec![Span::raw(" ")];
            spans.extend(title.spans);
            spans.push(Span::raw(" "));
            PanelContent::painted_by_app(Line::from_spans(spans)).tab(pane.name())
        })
        .chrome(chrome(&app.theme))
        .keymap(PanelKeymap::empty())
}

/// Pane chrome in the theme's colors.
fn chrome(theme: &Theme) -> PanelChrome {
    let bg = panel_bg(theme);
    PanelChrome {
        pane: PaneStyles {
            background: Some(Style::new().bg(bg).fg(color(theme.text))),
            border: Style::new().fg(color(theme.border)).bg(bg),
            focused_border: theme.accent().bg(bg),
            title: Style::new().bg(bg),
            focused_title: Style::new().bg(bg),
        },
        control: theme.muted().bg(bg),
        control_hover: theme.accent().bg(bg).add_modifier(Modifier::BOLD),
        close_hover: theme.tone_text(Tone::Error).bg(bg),
        tab: theme.muted().bg(bg),
        active_tab: theme.title().bg(bg),
        divider: Style::new().fg(color(theme.border)),
        divider_hover: theme.accent(),
        divider_active: theme.accent().add_modifier(Modifier::BOLD),
        drop: Style::new().bg(color(theme.selection)),
        minimized_name: theme.muted().bg(bg).add_modifier(Modifier::BOLD),
        borders: ComponentChrome {
            border_set: Some(BorderSet::ROUNDED),
            focus_gradient: Some(theme.gradient()),
        },
        ..PanelChrome::default()
    }
}

/// Where a pane's view paints its body in `area` (its whole rectangle):
/// inside the border. While titles are gathered, records `title` instead
/// and returns `None`, so the view stops there.
pub fn body(
    app: &App,
    _cx: &mut PaintCx<'_, '_>,
    pane: PaneId,
    area: Rect,
    title: Option<&Line>,
) -> Option<Rect> {
    if app.panes.titling.get() {
        if let Some(title) = title {
            app.regions
                .borrow_mut()
                .pane_titles
                .push((pane, title.clone()));
        }
        return None;
    }
    if area.width < 2 || area.height < 2 {
        return Some(Rect::new(area.x, area.y, 0, 0));
    }
    Some(ui::inset(area, 2, 1))
}

fn paint(app: &mut App, cx: &mut PaintCx<'_, '_>, frame: PaneFrame) {
    let rect = frame.rect;
    match frame.id {
        PaneId::Sidebar => assets::sidebar(app, cx, rect),
        PaneId::Assets if app.assets.view == AssetView::Graph => graph::render(app, cx, rect),
        PaneId::Assets => assets::list(app, cx, rect),
        PaneId::AssetDetail => assets::detail(app, cx, rect),
        PaneId::Runs => runs::list(app, cx, rect),
        PaneId::RunPreview => runs::preview(app, cx, rect),
        PaneId::RunSteps => runs::steps(app, cx, rect),
        PaneId::RunPage => runs::log(app, cx, rect),
        PaneId::Automation => automation::list(app, cx, rect),
        PaneId::AutomationDetail => automation::detail(app, cx, rect),
        PaneId::Backfills => backfills::list(app, cx, rect),
        PaneId::BackfillDetail => backfills::detail(app, cx, rect),
        PaneId::Locations => locations::list(app, cx, rect),
        PaneId::LocationDetail => locations::detail(app, cx, rect),
        PaneId::Assistant => assistant::render(app, cx, rect),
    }
}
