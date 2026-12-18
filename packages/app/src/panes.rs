//! Panes: every panel of a screen with window behavior.
//!
//! Every screen shares one BMUX [`PanelLayout`] keyed by [`PaneId`]: a row
//! of all the panes, of which each screen makes its own present (the assets
//! sidebar, the list or graph, the detail, the docked assistant). The layout
//! keeps sizes, which panes are minimized, maximized or closed, and moves;
//! width rules hide the sidebar and the assistant when narrow, and narrow
//! terminals show only the focused pane. The whole layout is saved as a
//! [`PanelSnapshot`].
//!
//! Views paint each pane's body into the rectangle [`App::layout_panes`]
//! gives it; `PanelLayoutComponent` then paints the borders, titles, window
//! controls (`┤ ▾ ⤢ × ├`) and minimized strips over them, and handles the
//! pointer on that chrome (see `view::panes`).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use bdag_assistant_models::Screen;
use bmux_tui::geometry::Rect;
use bmux_tui_components::panel_chrome::PanelShape;
use bmux_tui_components::panel_group::{PanelDividerMode, PanelGroupAxis};
use bmux_tui_components::panel_layout::{
    CloseBehavior, Member, PanelCommand, PanelEvent, PanelLayout, PanelLayoutOptions, PanelRefusal,
    PanelSnapshot, PanelSpec, Size, panel, row,
};
use bmux_tui_runtime::Update;
use serde::{Deserialize, Serialize};

use crate::msg::Msg;
use crate::state::{App, AssetView, Focus};

/// Below this width a screen shows only its focused pane.
pub const NARROW: u16 = 96;
/// Below this width the assets sidebar is left out.
pub const SIDEBAR_WIDTH: u16 = 130;
/// Below this width the assistant is left out.
const ASSISTANT_HIDE_BELOW: u16 = 70;
/// Default assistant width.
const ASSISTANT_WIDTH: u16 = 64;
/// Cells a resize key moves a divider.
pub const RESIZE_STEP: u16 = 4;

/// A pane. (`Default` only because deserializing a `PanelSnapshot` asks
/// for it.)
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum PaneId {
    /// Locations and groups.
    Sidebar,
    /// The asset list or graph.
    #[default]
    Assets,
    /// The asset detail.
    AssetDetail,
    /// The runs list.
    Runs,
    /// The selected run's preview.
    RunPreview,
    /// An open run's summary and steps.
    RunSteps,
    /// An open run's event log.
    RunPage,
    /// Sensors and schedules.
    Automation,
    /// A sensor's or schedule's ticks.
    AutomationDetail,
    /// Backfills.
    Backfills,
    /// A backfill's detail.
    BackfillDetail,
    /// Code locations.
    Locations,
    /// A location's detail.
    LocationDetail,
    /// The assistant.
    Assistant,
}

impl PaneId {
    /// Every pane, left to right in the default layout.
    pub const ALL: [Self; 14] = [
        Self::Sidebar,
        Self::Assets,
        Self::AssetDetail,
        Self::Runs,
        Self::RunPreview,
        Self::RunSteps,
        Self::RunPage,
        Self::Automation,
        Self::AutomationDetail,
        Self::Backfills,
        Self::BackfillDetail,
        Self::Locations,
        Self::LocationDetail,
        Self::Assistant,
    ];

    /// Name (strips, the layout menu).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Sidebar => "Locations",
            Self::Assets => "Assets",
            Self::AssetDetail => "Asset detail",
            Self::Runs => "Runs",
            Self::RunPreview => "Run preview",
            Self::RunSteps => "Run steps",
            Self::RunPage => "Run log",
            Self::Automation => "Automation",
            Self::AutomationDetail => "Ticks",
            Self::Backfills => "Backfills",
            Self::BackfillDetail => "Backfill detail",
            Self::Locations => "Code locations",
            Self::LocationDetail => "Location detail",
            Self::Assistant => "Assistant",
        }
    }

    /// The keyboard focus that means this pane.
    #[must_use]
    pub const fn focus(self) -> Focus {
        match self {
            Self::Sidebar => Focus::Sidebar,
            Self::Assets
            | Self::Runs
            | Self::RunSteps
            | Self::Automation
            | Self::Backfills
            | Self::Locations => Focus::List,
            Self::AssetDetail
            | Self::RunPreview
            | Self::RunPage
            | Self::AutomationDetail
            | Self::BackfillDetail
            | Self::LocationDetail => Focus::Detail,
            Self::Assistant => Focus::Assistant,
        }
    }

    /// Whether the pane can be closed (the main panes cannot).
    #[must_use]
    pub const fn closable(self) -> bool {
        !self.main()
    }

    /// Whether this is a screen's main pane (it takes the room left over).
    const fn main(self) -> bool {
        matches!(
            self,
            Self::Assets
                | Self::Runs
                | Self::RunPage
                | Self::Automation
                | Self::Backfills
                | Self::Locations
        )
    }

    /// Fewest cells the pane is resized to.
    const fn min_cells(self) -> u16 {
        match self {
            Self::Sidebar => 18,
            Self::Assistant => 32,
            _ => 28,
        }
    }

    /// Its default size: cells for the sidebar and the assistant, a weight
    /// (a share of what they leave) for the rest.
    const fn default_size(self) -> Size {
        match self {
            Self::Sidebar => Size::cells(30),
            Self::Assistant => Size::cells(ASSISTANT_WIDTH),
            Self::Runs | Self::RunPage => Size::weight(58),
            Self::RunPreview | Self::RunSteps => Size::weight(42),
            Self::Automation | Self::Backfills => Size::weight(55),
            Self::AutomationDetail | Self::BackfillDetail => Size::weight(45),
            _ => Size::weight(1),
        }
    }

    /// What the layout allows of the pane.
    fn spec(self) -> PanelSpec {
        let spec = PanelSpec::new()
            .closable(self.closable())
            .min_width(self.min_cells());
        match self {
            Self::Sidebar => spec.hide_below(SIDEBAR_WIDTH),
            // Closing the assistant turns it off (see `App::close_pane`).
            Self::Assistant => spec
                .hide_below(ASSISTANT_HIDE_BELOW)
                .on_close(CloseBehavior::Request),
            _ => spec,
        }
    }
}

/// The default layout: every pane side by side, with `sizes` replacing the
/// default sizes.
fn default_root(sizes: &BTreeMap<PaneId, Size>) -> Member<PaneId> {
    row(PaneId::ALL.map(|pane| {
        let member = panel(pane).size(
            sizes
                .get(&pane)
                .copied()
                .unwrap_or_else(|| pane.default_size()),
        );
        if pane.main() { member.fill() } else { member }
    }))
    .keep_one_expanded()
}

/// A new layout of every pane at its default size.
fn new_layout() -> PanelLayout<PaneId> {
    let mut layout =
        PanelLayout::new(default_root(&BTreeMap::new())).with_options(PanelLayoutOptions {
            divider_mode: PanelDividerMode::Overlay {
                before: 1,
                after: 1,
            },
            focus_only_below: Some(NARROW),
            ..PanelLayoutOptions::default()
        });
    for pane in PaneId::ALL {
        layout.set_spec(&pane, pane.spec());
    }
    let _ = layout.drain_events();
    layout
}

/// Window state as saved by earlier versions (`[panes]`): read, converted
/// to a layout, and not written again.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LegacyPanes {
    /// Closed panes.
    pub closed: BTreeSet<PaneId>,
    /// Minimized panes.
    pub minimized: BTreeSet<PaneId>,
    /// Member lengths per arrangement (`sidebar|assets|asset_detail`).
    pub lengths: BTreeMap<String, Vec<u16>>,
}

impl LegacyPanes {
    /// Whether nothing was saved.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// The layout this window state describes: its closed and minimized
    /// panes, and its lengths as each pane's size (cells for the sidebar and
    /// the assistant, weights for the rest).
    #[must_use]
    pub fn to_snapshot(&self) -> PanelSnapshot<PaneId> {
        let mut sizes = BTreeMap::new();
        for (key, lengths) in &self.lengths {
            let panes: Vec<PaneId> = key
                .split('|')
                .filter_map(|name| serde_json::from_value(serde_json::json!(name)).ok())
                .collect();
            if panes.len() != lengths.len() {
                continue;
            }
            for (pane, length) in panes.into_iter().zip(lengths) {
                let size = match pane.default_size() {
                    Size::Cells(_) => Size::cells(*length),
                    Size::Share(_) | Size::Weight(_) => Size::weight(u32::from(*length).max(1)),
                };
                sizes.insert(pane, size);
            }
        }
        PanelSnapshot {
            root: default_root(&sizes).node().clone(),
            minimized: self.minimized.iter().copied().collect(),
            closed: self.closed.iter().copied().collect(),
            maximized: None,
            focus: None,
        }
    }
}

/// A pane as laid out this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneFrame {
    /// Which pane.
    pub id: PaneId,
    /// Where (terminal cells).
    pub rect: Rect,
    /// How it is shown.
    pub shape: PanelShape,
}

/// The panes of every screen.
#[derive(Debug, Clone)]
pub struct Panes {
    /// The layout (borrowed by the component that draws and drives it).
    pub layout: RefCell<PanelLayout<PaneId>>,
    /// The body the panes fill (layout write-back).
    pub body: Rect,
    /// A press on pane chrome (a title, a divider, a strip) is followed
    /// until the button is released.
    pub gesture: bool,
    /// Views are only gathering pane titles (see `view::panes`).
    pub titling: std::cell::Cell<bool>,
    /// Where window state is saved (`None`: not saved, as in tests).
    pub state_file: Option<PathBuf>,
}

impl Default for Panes {
    fn default() -> Self {
        Self::new(None)
    }
}

impl Panes {
    /// Panes at their defaults, saving to `state_file`.
    #[must_use]
    pub fn new(state_file: Option<PathBuf>) -> Self {
        Self {
            layout: RefCell::new(new_layout()),
            body: Rect::new(0, 0, 0, 0),
            gesture: false,
            titling: std::cell::Cell::new(false),
            state_file,
        }
    }

    /// Panes restored from a state file's layout (or from the window state
    /// an earlier version saved), saving to `state_file`.
    #[must_use]
    pub fn restored(file: &crate::session::StateFile, state_file: Option<PathBuf>) -> Self {
        let panes = Self::new(state_file);
        let snapshot = file
            .layout
            .clone()
            .or_else(|| (!file.panes.is_empty()).then(|| file.panes.to_snapshot()));
        if let Some(snapshot) = snapshot {
            let mut layout = panes.layout.borrow_mut();
            layout.restore(snapshot);
            let _ = layout.drain_events();
        }
        panes
    }

    /// Load saved window state from `$XDG_STATE_HOME/bdag/state.toml`.
    #[must_use]
    pub fn load() -> Self {
        let path = bdag_config::state_dir().map(|dir| dir.join("state.toml"));
        let file = path
            .as_ref()
            .map_or_default(|path| crate::session::read(path));
        Self::restored(&file, path)
    }

    /// Write the layout (best effort), replacing what an earlier version
    /// saved.
    pub fn save(&self) {
        let Some(path) = &self.state_file else {
            return;
        };
        let snapshot = self.layout.borrow().snapshot();
        crate::session::update(path, |file| {
            file.layout = Some(snapshot);
            file.panes = LegacyPanes::default();
        });
    }

    /// The panes laid out this frame, in terminal cells.
    #[must_use]
    pub fn frames(&self) -> Vec<PaneFrame> {
        let (x, y) = (self.body.x, self.body.y);
        self.layout
            .borrow()
            .arrangement()
            .map_or_default(|arrangement| {
                arrangement
                    .panels
                    .iter()
                    .map(|placed| PaneFrame {
                        id: placed.key,
                        rect: Rect::new(
                            placed.rect.x + x,
                            placed.rect.y + y,
                            placed.rect.width,
                            placed.rect.height,
                        ),
                        shape: placed.shape,
                    })
                    .collect()
            })
    }

    /// The pane's frame this frame.
    #[must_use]
    pub fn frame(&self, pane: PaneId) -> Option<PaneFrame> {
        self.frames().into_iter().find(|f| f.id == pane)
    }

    /// Whether the pane is shown this frame.
    #[must_use]
    pub fn shows(&self, pane: PaneId) -> bool {
        self.frame(pane).is_some()
    }

    /// Whether the pane is closed.
    #[must_use]
    pub fn is_closed(&self, pane: PaneId) -> bool {
        self.layout.borrow().is_closed(&pane)
    }

    /// The resizable dividers laid out this frame (their handles), in
    /// terminal cells.
    #[must_use]
    pub fn dividers(&self) -> Vec<Rect> {
        let (x, y) = (self.body.x, self.body.y);
        self.layout
            .borrow()
            .arrangement()
            .map_or_default(|arrangement| {
                arrangement
                    .dividers
                    .iter()
                    .filter(|d| d.resizable)
                    .map(|d| Rect::new(d.rect.x + x, d.rect.y + y, d.rect.width, d.rect.height))
                    .collect()
            })
    }

    /// The pane whose title row (or minimized strip) is at a cell.
    #[must_use]
    pub fn title_at(&self, x: u16, y: u16) -> Option<PaneId> {
        self.frames()
            .into_iter()
            .find(|f| {
                let r = f.rect;
                let bottom = if f.shape.minimized() {
                    r.bottom()
                } else {
                    r.y + 1
                };
                x >= r.x && x < r.right() && y >= r.y && y < bottom
            })
            .map(|f| f.id)
    }
}

/// A row of the layout menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutRow {
    /// Show or hide a pane.
    Pane(PaneId),
    /// Every pane open at its default size.
    Reset,
}

impl App {
    /// The panes the current screen has, left to right, and its main one.
    fn screen_panes(&self) -> (Vec<PaneId>, PaneId) {
        let mut panes = Vec::new();
        let main = match self.tab {
            Screen::Assets => {
                let graph = self.assets.view == AssetView::Graph;
                if !graph {
                    panes.push(PaneId::Sidebar);
                }
                panes.push(PaneId::Assets);
                if !graph || self.assets.graph.detail_open {
                    panes.push(PaneId::AssetDetail);
                }
                PaneId::Assets
            }
            Screen::Runs if self.runs.page.is_some() => {
                panes.extend([PaneId::RunSteps, PaneId::RunPage]);
                PaneId::RunPage
            }
            Screen::Runs => {
                panes.extend([PaneId::Runs, PaneId::RunPreview]);
                PaneId::Runs
            }
            Screen::Automation => {
                panes.extend([PaneId::Automation, PaneId::AutomationDetail]);
                PaneId::Automation
            }
            Screen::Backfills => {
                panes.extend([PaneId::Backfills, PaneId::BackfillDetail]);
                PaneId::Backfills
            }
            Screen::Locations => {
                panes.extend([PaneId::Locations, PaneId::LocationDetail]);
                PaneId::Locations
            }
        };
        if self.assistant.open {
            panes.push(PaneId::Assistant);
        }
        (panes, main)
    }

    /// Make the current screen's panes present, and have closing the
    /// graph's detail hide it the graph's way.
    fn sync_panes(&mut self) {
        let (panes, _) = self.screen_panes();
        let graph = self.assets.view == AssetView::Graph;
        let layout = self.panes.layout.get_mut();
        layout.retain_present(&panes);
        let close = if graph {
            CloseBehavior::Request
        } else {
            CloseBehavior::Hide
        };
        if layout.spec(&PaneId::AssetDetail).close != close {
            let spec = PaneId::AssetDetail.spec().on_close(close);
            layout.set_spec(&PaneId::AssetDetail, spec);
        }
    }

    /// The focused pane on this screen.
    #[must_use]
    pub fn focused_pane(&self) -> Option<PaneId> {
        self.panes
            .frames()
            .into_iter()
            .map(|f| f.id)
            .find(|id| id.focus() == self.focus)
    }

    /// The pane the keyboard focus means, if the screen can show it in
    /// `area`.
    fn focus_pane_in(&self, area: Rect) -> Option<PaneId> {
        let layout = self.panes.layout.borrow();
        let pushed = layout.arrange(area).pushed_out;
        self.screen_panes()
            .0
            .into_iter()
            .find(|p| p.focus() == self.focus && layout.is_open(p) && !pushed.contains(p))
    }

    /// Lay out the current screen's panes in `body` (layout write-back:
    /// the arrangement painting and the mouse use).
    pub fn layout_panes(&mut self, body: Rect) -> Vec<PaneFrame> {
        self.panes.body = body;
        let area = Rect::new(0, 0, body.width, body.height);
        self.sync_panes();
        let (_, main) = self.screen_panes();
        // Focus follows what is shown: a closed or missing pane gives it to
        // the main one; asking for a closed detail opens it.
        if self.focus == Focus::Detail
            && self.focus_pane_in(area).is_none()
            && self.tab != Screen::Runs
        {
            let detail = match self.tab {
                Screen::Assets if self.assets.view == AssetView::List => Some(PaneId::AssetDetail),
                Screen::Automation => Some(PaneId::AutomationDetail),
                _ => None,
            };
            if let Some(detail) = detail {
                let _ = self.panes.layout.get_mut().reopen(&detail);
            }
        }
        let pane = self.focus_pane_in(area).unwrap_or_else(|| {
            self.focus = main.focus();
            main
        });
        let layout = self.panes.layout.get_mut();
        let _ = layout.focus(&pane);
        let _ = layout.arrange_in(area);
        let _ = self.settle_layout(false);
        self.panes.frames()
    }

    /// React to what changed in the layout: keyboard focus follows the
    /// layout's (unless `follow_focus` is off, while the screen decides it),
    /// closing the assistant or the graph's detail turns it off, refusals
    /// are shown, and changes are saved.
    pub(crate) fn settle_layout(&mut self, follow_focus: bool) -> Update<Msg> {
        let layout = self.panes.layout.get_mut();
        let changed = layout.has_layout_changes();
        let events = layout.drain_events();
        let refusal = layout.take_refusal();
        let mut update = Update::redraw();
        for event in events {
            match event {
                PanelEvent::Focused(Some(pane)) if follow_focus => self.focus = pane.focus(),
                PanelEvent::Minimized(pane, true) if self.focus == pane.focus() => {
                    // Focus moves to the main pane while this one is a strip.
                    let (_, main) = self.screen_panes();
                    self.focus = main.focus();
                    let _ = self.panes.layout.get_mut().focus(&main);
                }
                PanelEvent::CloseRequested(pane) => update = update.merge(self.close_pane(pane)),
                _ => {}
            }
        }
        let _ = self.panes.layout.get_mut().drain_events();
        if let Some(refusal) = refusal {
            self.refused(refusal);
        }
        if changed {
            self.panes.save();
        }
        update
    }

    /// Say why a layout operation did nothing.
    fn refused(&mut self, refusal: PanelRefusal) {
        let name = self.focused_pane().map_or("This pane", PaneId::name);
        let text = match refusal {
            PanelRefusal::Hidden | PanelRefusal::Unchanged | PanelRefusal::NoNeighbor => return,
            PanelRefusal::NotClosable => format!("{name} can't be closed"),
            PanelRefusal::KeepOneExpanded => {
                format!("{name} stays open while nothing takes its room")
            }
            PanelRefusal::NotResizable => "Nothing to resize against".to_owned(),
            other => other.message().to_owned(),
        };
        self.toast(bdag_theme::Tone::Info, text);
    }

    /// Run a layout command on the focused pane.
    pub fn pane_command(&mut self, command: PanelCommand) -> Update<Msg> {
        let focused = self.focused_pane();
        let layout = self.panes.layout.get_mut();
        if let Some(pane) = focused {
            let _ = layout.focus(&pane);
        }
        let _ = layout.drain_events();
        if let Err(refusal) = layout.command(command) {
            self.refused(refusal);
        }
        self.settle_layout(true)
    }

    /// Widen (positive `delta`) or narrow the assistant.
    pub fn resize_assistant(&mut self, delta: i32) -> Update<Msg> {
        let layout = self.panes.layout.get_mut();
        let _ = layout.resize(&PaneId::Assistant, Some(PanelGroupAxis::Horizontal), delta);
        self.settle_layout(false)
    }

    /// Hide a pane.
    fn close_pane(&mut self, pane: PaneId) -> Update<Msg> {
        match pane {
            PaneId::Assistant => return self.toggle_assistant(),
            PaneId::AssetDetail if self.assets.view == AssetView::Graph => {
                self.assets.graph.detail_open = false;
            }
            _ => {
                let layout = self.panes.layout.get_mut();
                let _ = layout.close(&pane);
                let _ = layout.drain_events();
                self.panes.save();
            }
        }
        if self.focus == pane.focus() {
            self.focus = Focus::List;
        }
        Update::redraw()
    }

    /// Go to the asset detail, showing it if it is closed or minimized, or
    /// hidden behind another pane that is maximized.
    pub fn focus_asset_detail(&mut self) {
        self.focus = Focus::Detail;
        if self.assets.view == AssetView::Graph {
            self.assets.graph.detail_open = true;
        }
        self.sync_panes();
        let _ = self.panes.layout.get_mut().reveal(&PaneId::AssetDetail);
        let _ = self.settle_layout(false);
    }

    /// Show a closed pane again.
    pub fn reopen_pane(&mut self, pane: PaneId) -> Update<Msg> {
        match pane {
            PaneId::Assistant if !self.assistant.open => return self.toggle_assistant(),
            PaneId::AssetDetail if self.assets.view == AssetView::Graph => {
                self.assets.graph.detail_open = true;
            }
            _ => {
                let layout = self.panes.layout.get_mut();
                let _ = layout.reopen(&pane);
                let _ = layout.set_minimized(&pane, false);
            }
        }
        self.settle_layout(false)
    }

    /// Reset the layout: every pane open at its default size.
    pub fn reset_panes(&mut self) -> Update<Msg> {
        let layout = self.panes.layout.get_mut();
        layout.reset();
        for pane in PaneId::ALL {
            let _ = layout.reopen(&pane);
        }
        let update = self.settle_layout(false);
        self.toast(bdag_theme::Tone::Info, "Layout reset");
        update
    }

    /// The layout menu's rows for this screen.
    #[must_use]
    pub fn layout_rows(&self) -> Vec<LayoutRow> {
        let mut panes = match self.tab {
            Screen::Assets if self.assets.view == AssetView::Graph => vec![PaneId::AssetDetail],
            Screen::Assets => vec![PaneId::Sidebar, PaneId::AssetDetail],
            Screen::Runs => vec![PaneId::RunPreview],
            Screen::Automation => vec![PaneId::AutomationDetail],
            Screen::Backfills => vec![PaneId::BackfillDetail],
            Screen::Locations => vec![PaneId::LocationDetail],
        };
        if !matches!(self.assistant.status, crate::assistant::Status::Off(_)) {
            panes.push(PaneId::Assistant);
        }
        let mut rows: Vec<LayoutRow> = panes.into_iter().map(LayoutRow::Pane).collect();
        rows.push(LayoutRow::Reset);
        rows
    }

    /// Whether a closable pane is open (it may still be left out when narrow).
    #[must_use]
    pub fn pane_open(&self, pane: PaneId) -> bool {
        match pane {
            PaneId::Assistant => self.assistant.open,
            PaneId::AssetDetail if self.assets.view == AssetView::Graph => {
                self.assets.graph.detail_open
            }
            _ => !self.panes.is_closed(pane),
        }
    }

    /// Run a layout menu row: toggle a pane, or reset.
    pub fn layout_row(&mut self, row: LayoutRow) -> Update<Msg> {
        match row {
            LayoutRow::Reset => self.reset_panes(),
            LayoutRow::Pane(pane) if self.pane_open(pane) => self.close_pane(pane),
            LayoutRow::Pane(pane) => self.reopen_pane(pane),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_save_with_pane_names() {
        let mut layout = new_layout();
        let _ = layout.close(&PaneId::Sidebar);
        let file = crate::session::StateFile {
            layout: Some(layout.snapshot()),
            ..crate::session::StateFile::default()
        };
        let text = toml::to_string(&file).unwrap();
        assert!(text.contains("\"sidebar\""), "{text}");
        assert!(!text.contains("[panes]"), "{text}");
        let back: crate::session::StateFile = toml::from_str(&text).unwrap();
        assert_eq!(back.layout, file.layout);
        assert!(Panes::restored(&back, None).is_closed(PaneId::Sidebar));
    }

    #[test]
    fn window_state_from_earlier_versions_still_loads() {
        let text = r#"
            [panes]
            closed = ["sidebar"]
            minimized = ["run_preview"]
            lengths = { "sidebar|assets|asset_detail" = [30, 50, 80] }
        "#;
        let file: crate::session::StateFile = toml::from_str(text).unwrap();
        let panes = Panes::restored(&file, None);
        let mut layout = panes.layout.borrow_mut();
        assert!(layout.is_closed(&PaneId::Sidebar));
        assert!(layout.is_minimized(&PaneId::RunPreview));
        layout.retain_present(&[PaneId::Assets, PaneId::AssetDetail]);
        let arrangement = layout.arrange(Rect::new(0, 0, 130, 40));
        let width = |pane| arrangement.panel(&pane).map_or(0, |p| p.rect.width);
        assert_eq!(width(PaneId::Assets), 50);
        assert_eq!(width(PaneId::AssetDetail), 80);
    }
}
