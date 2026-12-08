//! Panes: every panel of a screen with window behavior.
//!
//! Each screen lays its panes out side by side in one BMUX panel group
//! (`panel_group`, `panel_window`): the assets sidebar, the list or graph,
//! the detail, the docked assistant. [`PanelWindows`] keeps which panes are
//! minimized (to a strip) and which is maximized; closed panes leave the
//! layout until reopened. Sizes are the user's (drag a divider, or
//! `ctrl+w <` / `>`), saved per arrangement of panes, as is the rest of the
//! window state.
//!
//! Views paint each pane into the rectangle [`App::layout_panes`] gives it;
//! the window controls (`┤ ▾ ⤢ × ├`) are painted on the focused and hovered
//! panes' title rows afterwards.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use bdag_assistant_models::Screen;
use bmux_tui::geometry::Rect;
use bmux_tui_components::panel_group::{
    PanelDividerMode, PanelGroup, PanelGroupAxis, PanelGroupConstraints,
};
use bmux_tui_components::panel_window::{
    PanelMember, PanelShape, PanelTree, PanelTreeGroup, PanelWindows, TitleClicks, WindowCommand,
    WindowCommandOutcome, WindowControl,
};
use bmux_tui_runtime::Update;
use serde::{Deserialize, Serialize};

use crate::msg::Msg;
use crate::state::{App, AssetView, Focus};

/// Below this width a screen shows only its focused pane.
pub const NARROW: u16 = 96;
/// Below this width the assets sidebar is left out.
pub const SIDEBAR_WIDTH: u16 = 130;
/// Cells a resize key moves a divider.
const RESIZE_STEP: i32 = 4;

/// A pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneId {
    /// Locations and groups.
    Sidebar,
    /// The asset list or graph.
    Assets,
    /// The asset detail.
    AssetDetail,
    /// The runs list.
    Runs,
    /// The selected run's preview.
    RunPreview,
    /// An open run.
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
    /// Name (strips, the layout menu).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Sidebar => "Locations",
            Self::Assets => "Assets",
            Self::AssetDetail => "Asset detail",
            Self::Runs => "Runs",
            Self::RunPreview => "Run preview",
            Self::RunPage => "Run",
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
            Self::Assets | Self::Runs | Self::Automation | Self::Backfills | Self::Locations => {
                Focus::List
            }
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
        !matches!(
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

    /// Every closable pane.
    pub const CLOSABLE: [Self; 7] = [
        Self::Sidebar,
        Self::AssetDetail,
        Self::RunPreview,
        Self::AutomationDetail,
        Self::BackfillDetail,
        Self::LocationDetail,
        Self::Assistant,
    ];
}

/// A pane as laid out this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneFrame {
    /// Which pane.
    pub id: PaneId,
    /// Where.
    pub rect: Rect,
    /// How it is shown.
    pub shape: PanelShape,
}

/// A divider between two panes, as laid out this frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DividerFrame {
    /// The divider (between member `index` and `index + 1`).
    pub index: usize,
    /// Its handle (the two borders it sits on).
    pub rect: Rect,
}

/// A divider being dragged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DividerDrag {
    /// The divider.
    pub index: usize,
    /// Where the press was (column).
    pub start: u16,
    /// Member lengths then.
    pub lengths: Vec<u16>,
}

/// Window state saved between sessions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedPanes {
    /// Closed panes.
    pub closed: BTreeSet<PaneId>,
    /// Minimized panes.
    pub minimized: BTreeSet<PaneId>,
    /// Member lengths per arrangement (`sidebar|assets|asset_detail`).
    pub lengths: BTreeMap<String, Vec<u16>>,
}

/// The panes of every screen.
#[derive(Debug, Clone)]
pub struct Panes {
    windows: PanelWindows<PaneId>,
    /// Closed panes.
    pub closed: BTreeSet<PaneId>,
    /// Member lengths per arrangement.
    lengths: BTreeMap<String, Vec<u16>>,
    /// This frame's arrangement key and members.
    members: Vec<PaneId>,
    /// This frame's panes (layout write-back).
    pub frames: Vec<PaneFrame>,
    /// This frame's dividers (layout write-back).
    pub dividers: Vec<DividerFrame>,
    /// The body the panes fill (layout write-back).
    pub body: Rect,
    /// The control under the pointer.
    pub hover: Option<(PaneId, Option<WindowControl>)>,
    /// Title-row double clicks.
    pub title_clicks: TitleClicks<PaneId>,
    /// A divider drag in progress.
    pub drag: Option<DividerDrag>,
    /// Waiting for the second key of a `ctrl+w` chord.
    pub chord: bool,
    /// Where window state is saved (`None`: not saved, as in tests).
    pub state_file: Option<PathBuf>,
}

impl Default for Panes {
    fn default() -> Self {
        Self::new(SavedPanes::default(), None)
    }
}

impl Panes {
    /// Panes restored from `saved`, saving to `state_file`.
    #[must_use]
    pub fn new(saved: SavedPanes, state_file: Option<PathBuf>) -> Self {
        let mut windows = PanelWindows::new().with_minimized(saved.minimized.iter().copied());
        for pane in [
            PaneId::Assets,
            PaneId::Runs,
            PaneId::RunPage,
            PaneId::Automation,
            PaneId::Backfills,
            PaneId::Locations,
        ] {
            windows = windows.with_closable(pane, false);
        }
        Self {
            windows,
            closed: saved.closed,
            lengths: saved.lengths,
            members: Vec::new(),
            frames: Vec::new(),
            dividers: Vec::new(),
            body: Rect::new(0, 0, 0, 0),
            hover: None,
            title_clicks: TitleClicks::default(),
            drag: None,
            chord: false,
            state_file,
        }
    }

    /// Load saved window state from `$XDG_STATE_HOME/bdag/state.toml`.
    #[must_use]
    pub fn load() -> Self {
        let path = bdag_config::state_dir().map(|dir| dir.join("state.toml"));
        let saved = path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| toml::from_str::<StateFile>(&text).ok())
            .map_or_default(|file| file.panes);
        Self::new(saved, path)
    }

    /// The window state to save.
    #[must_use]
    pub fn saved(&self) -> SavedPanes {
        SavedPanes {
            closed: self.closed.clone(),
            minimized: self.windows.minimized_panels().collect(),
            lengths: self.lengths.clone(),
        }
    }

    /// Write the window state (best effort).
    pub fn save(&self) {
        let Some(path) = &self.state_file else {
            return;
        };
        let file = StateFile {
            panes: self.saved(),
        };
        if let Ok(text) = toml::to_string(&file) {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(path, text);
        }
    }

    /// How `pane` is shown.
    #[must_use]
    pub fn shape(&self, pane: PaneId) -> PanelShape {
        self.windows.shape(pane)
    }

    /// The window controls of `pane` as shown.
    #[must_use]
    pub fn controls(&self, pane: PaneId) -> bmux_tui_components::panel_window::WindowControls {
        self.windows.controls(pane)
    }

    /// The pane laid out at a cell.
    #[must_use]
    pub fn pane_at(&self, x: u16, y: u16) -> Option<PaneFrame> {
        self.frames
            .iter()
            .copied()
            .find(|f| f.rect.width > 0 && contains(f.rect, x, y))
    }

    /// The pane's frame this frame.
    #[must_use]
    pub fn frame(&self, pane: PaneId) -> Option<PaneFrame> {
        self.frames.iter().copied().find(|f| f.id == pane)
    }

    fn key(&self) -> String {
        self.members
            .iter()
            .map(|m| {
                serde_json::to_value(m)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join("|")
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

/// The state file (`[panes]`).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct StateFile {
    panes: SavedPanes,
}

const fn contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

impl App {
    /// The panes the current screen shows, left to right, and its main one.
    fn screen_panes(&self, body: Rect) -> (Vec<PaneId>, PaneId) {
        let closed = &self.panes.closed;
        let open = |pane: PaneId| !closed.contains(&pane);
        let mut panes = Vec::new();
        let main = match self.tab {
            Screen::Assets => {
                let graph = self.assets.view == AssetView::Graph;
                if !graph && open(PaneId::Sidebar) && body.width >= SIDEBAR_WIDTH {
                    panes.push(PaneId::Sidebar);
                }
                panes.push(PaneId::Assets);
                let detail = if graph {
                    self.assets.graph.detail_open
                } else {
                    open(PaneId::AssetDetail)
                };
                if detail {
                    panes.push(PaneId::AssetDetail);
                }
                PaneId::Assets
            }
            Screen::Runs if self.runs.page.is_some() => {
                panes.push(PaneId::RunPage);
                PaneId::RunPage
            }
            Screen::Runs => {
                panes.push(PaneId::Runs);
                if open(PaneId::RunPreview) {
                    panes.push(PaneId::RunPreview);
                }
                PaneId::Runs
            }
            Screen::Automation => {
                panes.push(PaneId::Automation);
                if open(PaneId::AutomationDetail) {
                    panes.push(PaneId::AutomationDetail);
                }
                PaneId::Automation
            }
            Screen::Backfills => {
                panes.push(PaneId::Backfills);
                if open(PaneId::BackfillDetail) {
                    panes.push(PaneId::BackfillDetail);
                }
                PaneId::Backfills
            }
            Screen::Locations => {
                panes.push(PaneId::Locations);
                if open(PaneId::LocationDetail) {
                    panes.push(PaneId::LocationDetail);
                }
                PaneId::Locations
            }
        };
        if self.assistant.open && body.width >= 70 {
            panes.push(PaneId::Assistant);
        }
        (panes, main)
    }

    /// The focused pane on this screen.
    #[must_use]
    pub fn focused_pane(&self) -> Option<PaneId> {
        self.panes
            .frames
            .iter()
            .map(|f| f.id)
            .find(|id| id.focus() == self.focus)
    }

    /// Default lengths for `panes` filling `width`.
    fn default_lengths(&self, panes: &[PaneId], main: PaneId, width: u16) -> Vec<u16> {
        let assistant = panes.contains(&PaneId::Assistant).then(|| {
            let max = width.saturating_mul(55) / 100;
            self.assistant.width.clamp(36, max.max(36))
        });
        let rest = width.saturating_sub(assistant.unwrap_or(0));
        let sidebar = if panes.contains(&PaneId::Sidebar) {
            30
        } else {
            0
        };
        let share = match self.tab {
            Screen::Runs => 42,
            Screen::Automation | Screen::Backfills => 45,
            _ => 50,
        };
        let detail_w = (rest - sidebar) * share / 100;
        panes
            .iter()
            .map(|pane| match pane {
                PaneId::Assistant => assistant.unwrap_or(0),
                PaneId::Sidebar => sidebar,
                p if *p == main => 0,
                _ => detail_w,
            })
            .collect::<Vec<_>>()
            .into_iter()
            .zip(panes)
            .map(|(len, pane)| {
                if *pane == main {
                    let others: u16 = panes
                        .iter()
                        .filter(|p| **p != main)
                        .map(|p| match p {
                            PaneId::Assistant => assistant.unwrap_or(0),
                            PaneId::Sidebar => sidebar,
                            _ => detail_w,
                        })
                        .sum();
                    width.saturating_sub(others)
                } else {
                    len
                }
            })
            .collect()
    }

    /// Lay out the current screen's panes in `body` (layout write-back:
    /// frames and dividers for painting and the mouse).
    pub fn layout_panes(&mut self, body: Rect) -> Vec<PaneFrame> {
        let (panes, main) = self.screen_panes(body);
        // Focus follows what is shown: a closed or missing pane gives it to
        // the main one; asking for a closed detail opens it.
        if self.focus == Focus::Detail
            && !panes.iter().any(|p| p.focus() == Focus::Detail)
            && self.tab != Screen::Runs
        {
            let detail = match self.tab {
                Screen::Assets if self.assets.view == AssetView::List => Some(PaneId::AssetDetail),
                Screen::Automation => Some(PaneId::AutomationDetail),
                _ => None,
            };
            if detail.is_some_and(|d| self.panes.closed.remove(&d)) {
                self.panes.save();
                return self.layout_panes(body);
            }
        }
        if !panes.iter().any(|p| p.focus() == self.focus) {
            self.focus = main.focus();
        }
        let main_index = panes.iter().position(|p| *p == main).unwrap_or(0);
        let tree = PanelTree::new(vec![
            PanelTreeGroup::new(
                PanelGroupAxis::Horizontal,
                panes.iter().map(|p| PanelMember::Panel(*p)).collect(),
            )
            .fill(main_index)
            .keep_one_expanded(true),
        ]);
        let _ = self.panes.windows.set_tree(tree);
        self.panes.members.clone_from(&panes);
        let key = self.panes.key();
        let lengths = match self.panes.lengths.get(&key) {
            Some(saved) if saved.len() == panes.len() => fit(saved, body.width),
            _ => self.default_lengths(&panes, main, body.width),
        };
        let constraints: Vec<PanelGroupConstraints> = panes
            .iter()
            .map(|p| PanelGroupConstraints::new(p.min_cells().min(body.width / 3).max(4), None))
            .collect();
        let mut state = self.panes.windows.group_state(0, lengths, constraints);
        // Narrow terminals show only the focused pane (unless one is maximized).
        if body.width < NARROW && self.panes.windows.maximized().is_none() && panes.len() > 1 {
            let focused = panes
                .iter()
                .position(|p| p.focus() == self.focus)
                .unwrap_or(main_index);
            let _ = state.set_maximized(Some(focused));
        }
        let group =
            PanelGroup::new(PanelGroupAxis::Horizontal).divider_mode(PanelDividerMode::Overlay {
                before: 1,
                after: 1,
            });
        let layout = group.layout(body, &state);
        let frames: Vec<PaneFrame> = panes
            .iter()
            .zip(layout.panels.iter())
            .map(|(id, rect)| PaneFrame {
                id: *id,
                rect: *rect,
                shape: if body.width < NARROW && rect.width == body.width {
                    PanelShape::Normal
                } else {
                    self.panes.windows.shape(*id)
                },
            })
            .collect();
        let mut dividers = Vec::new();
        for (index, pair) in frames.windows(2).enumerate() {
            let (a, b) = (pair[0], pair[1]);
            if a.rect.width == 0 || b.rect.width == 0 || a.shape.minimized() || b.shape.minimized()
            {
                continue;
            }
            dividers.push(DividerFrame {
                index,
                rect: Rect::new(a.rect.right().saturating_sub(1), body.y, 2, body.height),
            });
        }
        self.panes.body = body;
        self.panes.frames.clone_from(&frames);
        self.panes.dividers = dividers;
        frames
    }

    /// The member lengths laid out this frame.
    fn current_lengths(&self) -> Vec<u16> {
        self.panes
            .members
            .iter()
            .map(|id| self.panes.frame(*id).map_or(0, |f| f.rect.width))
            .collect()
    }

    /// Store member lengths for this arrangement.
    fn set_lengths(&mut self, lengths: Vec<u16>) {
        let key = self.panes.key();
        self.panes.lengths.insert(key, lengths);
    }

    /// Move divider `index` by `delta` cells from `lengths`, within minimums.
    fn move_divider(&mut self, index: usize, delta: i32, mut lengths: Vec<u16>) -> Update<Msg> {
        let (Some(a), Some(b)) = (
            self.panes.members.get(index).copied(),
            self.panes.members.get(index + 1).copied(),
        ) else {
            return Update::none();
        };
        let (la, lb) = (i32::from(lengths[index]), i32::from(lengths[index + 1]));
        let delta = delta.clamp(i32::from(a.min_cells()) - la, lb - i32::from(b.min_cells()));
        if delta == 0 {
            return Update::none();
        }
        lengths[index] = u16::try_from(la + delta).unwrap_or(lengths[index]);
        lengths[index + 1] = u16::try_from(lb - delta).unwrap_or(lengths[index + 1]);
        self.set_lengths(lengths);
        Update::redraw()
    }

    /// Run a window command on a pane.
    pub fn window_command(&mut self, pane: PaneId, command: WindowCommand) -> Update<Msg> {
        let outcome = self
            .panes
            .windows
            .command(pane, command, command.delta(None, RESIZE_STEP));
        let update = match outcome {
            WindowCommandOutcome::Maximized(_) | WindowCommandOutcome::Minimized(_) => {
                if command == WindowCommand::Minimize && self.focused_pane() == Some(pane) {
                    // Focus moves to the main pane while this one is a strip.
                    if let Some(main) = self.panes.members.iter().find(|p| !p.closable()) {
                        self.focus = main.focus();
                    }
                }
                Update::redraw()
            }
            WindowCommandOutcome::CloseRequested => self.close_pane(pane),
            WindowCommandOutcome::Resize(resize) => {
                let lengths = self.current_lengths();
                self.move_divider(resize.divider, resize.delta, lengths)
            }
            WindowCommandOutcome::ResetSizeRequested => {
                let key = self.panes.key();
                self.panes.lengths.remove(&key);
                Update::redraw()
            }
            WindowCommandOutcome::Refused(reason) => {
                use bmux_tui_components::panel_window::WindowRefusal;
                let text = match reason {
                    WindowRefusal::NotClosable => format!("{} can't be closed", pane.name()),
                    WindowRefusal::KeepExpanded => {
                        format!("{} stays open while nothing takes its room", pane.name())
                    }
                    WindowRefusal::NotResizable => "Nothing to resize against".to_owned(),
                    WindowRefusal::NotShown => return Update::none(),
                };
                self.toast(bdag_theme::Tone::Info, text);
                Update::redraw()
            }
        };
        self.panes.save();
        update
    }

    /// Hide a pane.
    fn close_pane(&mut self, pane: PaneId) -> Update<Msg> {
        match pane {
            PaneId::Assistant => return self.toggle_assistant(),
            PaneId::AssetDetail if self.assets.view == AssetView::Graph => {
                self.assets.graph.detail_open = false;
            }
            _ => {
                self.panes.closed.insert(pane);
            }
        }
        if self.focus == pane.focus() {
            self.focus = Focus::List;
        }
        Update::redraw()
    }

    /// Show a closed pane again.
    pub fn reopen_pane(&mut self, pane: PaneId) -> Update<Msg> {
        match pane {
            PaneId::Assistant if !self.assistant.open => return self.toggle_assistant(),
            PaneId::AssetDetail if self.assets.view == AssetView::Graph => {
                self.assets.graph.detail_open = true;
            }
            _ => {
                self.panes.closed.remove(&pane);
                self.panes.windows.forget(pane);
            }
        }
        self.panes.save();
        Update::redraw()
    }

    /// Reset the layout: every pane open at its default size.
    pub fn reset_panes(&mut self) -> Update<Msg> {
        let file = self.panes.state_file.take();
        self.panes = Panes::new(SavedPanes::default(), file);
        self.panes.save();
        self.toast(bdag_theme::Tone::Info, "Layout reset");
        Update::redraw()
    }

    /// Focus the pane left (`-1`) or right (`1`) of the focused one.
    pub fn focus_pane(&mut self, step: isize) -> Update<Msg> {
        let shown: Vec<PaneId> = self
            .panes
            .frames
            .iter()
            .filter(|f| f.rect.width > 0 && !f.shape.minimized())
            .map(|f| f.id)
            .collect();
        let Some(i) = shown.iter().position(|p| p.focus() == self.focus) else {
            return Update::none();
        };
        let next = isize::try_from(i).unwrap_or(0) + step;
        if let Some(pane) = usize::try_from(next).ok().and_then(|n| shown.get(n)) {
            self.focus = pane.focus();
        }
        Update::redraw()
    }

    /// The layout menu's rows for this screen.
    #[must_use]
    pub fn layout_rows(&self) -> Vec<LayoutRow> {
        let mut panes = match self.tab {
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
            _ => !self.panes.closed.contains(&pane),
        }
    }

    /// Run a layout menu row: toggle a pane, or reset.
    pub fn layout_row(&mut self, row: LayoutRow) -> Update<Msg> {
        match row {
            LayoutRow::Reset => self.reset_panes(),
            LayoutRow::Pane(pane) if self.pane_open(pane) => {
                let update = self.close_pane(pane);
                self.panes.save();
                update
            }
            LayoutRow::Pane(pane) => self.reopen_pane(pane),
        }
    }

    /// The second key of a `ctrl+w` chord.
    pub fn window_chord(&mut self, key: bmux_keyboard::KeyStroke) -> Update<Msg> {
        use bmux_keyboard::KeyCode;
        self.panes.chord = false;
        let Some(pane) = self.focused_pane() else {
            return Update::redraw();
        };
        match key.key {
            KeyCode::Char('o') => self.window_command(pane, WindowCommand::Maximize),
            KeyCode::Char('z') => self.window_command(pane, WindowCommand::Minimize),
            KeyCode::Char('c') => self.window_command(pane, WindowCommand::Close),
            KeyCode::Char('=') => self.reset_panes(),
            KeyCode::Char('r') => {
                self.modal = Some(crate::state::Modal::Layout {
                    rows: bmux_tui_components::uniform_list::UniformListState::default(),
                });
                Update::redraw()
            }
            KeyCode::Char('>') => self.window_command(pane, WindowCommand::Grow),
            KeyCode::Char('<') => self.window_command(pane, WindowCommand::Shrink),
            KeyCode::Char('+' | '-') => {
                self.toast(bdag_theme::Tone::Info, "No stacked panes here");
                Update::redraw()
            }
            KeyCode::Char('h') | KeyCode::Left => self.focus_pane(-1),
            KeyCode::Char('l') | KeyCode::Right => self.focus_pane(1),
            _ => Update::redraw(),
        }
    }

    /// Start dragging divider `index` from column `x`.
    pub fn start_divider_drag(&mut self, index: usize, x: u16) {
        self.panes.drag = Some(DividerDrag {
            index,
            start: x,
            lengths: self.current_lengths(),
        });
    }

    /// Continue a divider drag at column `x`.
    pub fn drag_divider(&mut self, x: u16) -> Update<Msg> {
        let Some(drag) = self.panes.drag.clone() else {
            return Update::none();
        };
        let delta = i32::from(x) - i32::from(drag.start);
        self.move_divider(drag.index, delta, drag.lengths)
    }

    /// End a divider drag.
    pub fn end_divider_drag(&mut self) -> Update<Msg> {
        if self.panes.drag.take().is_some() {
            self.panes.save();
        }
        Update::redraw()
    }
}

/// `saved` lengths scaled to fill `width`.
fn fit(saved: &[u16], width: u16) -> Vec<u16> {
    let total: u32 = saved.iter().map(|l| u32::from(*l)).sum::<u32>().max(1);
    let mut out: Vec<u16> = saved
        .iter()
        .map(|l| u16::try_from(u32::from(*l) * u32::from(width) / total).unwrap_or(*l))
        .collect();
    let used: u16 = out.iter().sum();
    if let Some(last) = out.iter_mut().max() {
        *last = last.saturating_add(width.saturating_sub(used));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_lengths_scale_to_the_width() {
        assert_eq!(fit(&[30, 70], 200), vec![60, 140]);
        assert_eq!(fit(&[1, 1, 1], 10).iter().sum::<u16>(), 10);
    }

    #[test]
    fn pane_ids_serialize_as_names() {
        let saved = SavedPanes {
            closed: BTreeSet::from([PaneId::Sidebar]),
            ..SavedPanes::default()
        };
        let text = toml::to_string(&StateFile {
            panes: saved.clone(),
        })
        .unwrap();
        assert!(text.contains("sidebar"), "{text}");
        let back: StateFile = toml::from_str(&text).unwrap();
        assert_eq!(back.panes, saved);
    }
}
