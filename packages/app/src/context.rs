//! Context menus: a right click (or the context-menu key) selects what is
//! under the pointer, the way a left click would, then offers what can be
//! done with it.
//!
//! Every entry is an [`Action`] that works right now ([`Action::available`]),
//! so a menu never offers what its key would refuse, and shows the key bound
//! to it. Choosing an entry runs the action exactly as the key does.

use bdag_assistant_models::Screen;
use bdag_client::models::InstigationStatus;
use bmux_tui::geometry::Rect;
use bmux_tui_components::uniform_list::UniformListState;
use bmux_tui_runtime::Update;

use crate::keymap::Action;
use crate::msg::Msg;
use crate::state::{App, AssetTab, Focus, ListKind, Modal};

/// An open context menu.
#[derive(Debug, Clone)]
pub struct ContextMenu {
    /// What it is for (the frame's title).
    pub title: String,
    /// Its entries.
    pub items: Vec<ContextItem>,
    /// The highlighted entry.
    pub rows: UniformListState,
    /// Where it was opened (its top-left corner, when it fits).
    pub at: (u16, u16),
}

/// One entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextItem {
    /// What it says.
    pub label: String,
    /// What it does.
    pub run: ContextRun,
}

/// What an entry does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextRun {
    /// Run an action, as its key does.
    Action(Action),
    /// Ask how to launch a job.
    LaunchJob {
        /// The job.
        job: String,
        /// Its code location.
        location: String,
    },
    /// Apply a saved filter.
    ApplyFilter {
        /// Which filter.
        screen: bdag_config::FilterScreen,
        /// Its label.
        label: String,
    },
    /// Delete a filter saved from the app.
    DeleteFilter {
        /// Which filter.
        screen: bdag_config::FilterScreen,
        /// Its label.
        label: String,
    },
}

/// What was under the pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Place {
    /// A graph node (selected now).
    GraphNode,
    /// Empty graph canvas.
    GraphCanvas,
    /// A row or cell of a list (selected now).
    Row(ListKind),
    /// The asset detail's tabs.
    AssetTabs,
    /// A pane's title row or window controls.
    PaneTitle,
    /// A pane, but no row in it.
    Pane,
    /// A job in a location's detail.
    Job { job: String, location: String },
    /// The header, tabs, or anything else.
    Anywhere,
}

const fn contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

impl App {
    /// Open the context menu for what is at `(x, y)`.
    pub fn open_context_menu(&mut self, x: u16, y: u16) -> Update<Msg> {
        self.modal = None;
        let (place, update) = self.select_at(x, y);
        let items = self.context_items(&place);
        if items.is_empty() {
            return update.merge(Update::redraw());
        }
        let title = match &place {
            Place::GraphNode | Place::Row(_) | Place::AssetTabs => self
                .current_target()
                .map(|t| crate::assistant::describe(&t)),
            Place::Job { job, .. } => Some(format!("job {job}")),
            Place::PaneTitle | Place::Pane => self.focused_pane().map(|p| p.name().to_owned()),
            Place::GraphCanvas => Some("graph".to_owned()),
            Place::Anywhere => None,
        };
        self.modal = Some(Modal::Context(ContextMenu {
            title: title.unwrap_or_else(|| "bdag".to_owned()),
            items,
            rows: UniformListState::default(),
            at: (x, y),
        }));
        update.merge(Update::redraw())
    }

    /// Open the context menu for the selection, at the selected row.
    pub(crate) fn open_context_menu_here(&mut self) -> Update<Msg> {
        let (x, y) = self.selection_point();
        self.open_context_menu(x, y)
    }

    /// Where the selection is drawn: its row in the focused list, the
    /// selected graph node, or the focused pane's corner.
    fn selection_point(&self) -> (u16, u16) {
        if self.graph_active()
            && self.focus == Focus::List
            && let Some(point) = self.graph_selection_point()
        {
            return point;
        }
        let regions = self.regions.borrow();
        let focused = regions
            .lists
            .iter()
            .rev()
            .find(|l| crate::mouse::focus_of(l.kind) == self.focus);
        if let Some(list) = focused
            && let Some(cursor) = Some(self.cursor(list.kind))
            && cursor >= list.first
            && cursor - list.first < usize::from(list.rect.height)
        {
            let row = u16::try_from(cursor - list.first).unwrap_or(0);
            return (list.rect.x + 2, list.rect.y + row);
        }
        if let Some((_, r)) = regions.panes.iter().find(|(f, _)| *f == self.focus) {
            return (r.x + 2, r.y + 1);
        }
        (2, 3)
    }

    /// Select what is at `(x, y)` as a left click would, without opening it.
    fn select_at(&mut self, x: u16, y: u16) -> (Place, Update<Msg>) {
        if let Some(place) = self.graph_select_at(x, y) {
            return place;
        }
        let regions = self.regions.borrow().clone();
        if let Some((job, location, _)) = regions.jobs.iter().find(|(_, _, r)| contains(*r, x, y)) {
            self.focus = Focus::Detail;
            return (
                Place::Job {
                    job: job.clone(),
                    location: location.clone(),
                },
                Update::none(),
            );
        }
        let title = regions
            .window_controls
            .iter()
            .map(|(pane, _, r)| (*pane, *r))
            .chain(regions.titles.iter().copied())
            .chain(regions.strips.iter().copied())
            .find(|(_, r)| contains(*r, x, y));
        if let Some((pane, _)) = title {
            self.focus = pane.focus();
            return (Place::PaneTitle, Update::none());
        }
        if regions.asset_tabs.iter().any(|(_, r)| contains(*r, x, y)) {
            self.focus = Focus::Detail;
            return (Place::AssetTabs, Update::none());
        }
        if let Some((kind, index, _)) = regions.cells.iter().find(|(_, _, r)| contains(*r, x, y)) {
            let update = self.select_row(*kind, *index);
            return (Place::Row(*kind), update);
        }
        if let Some(list) = regions.lists.iter().rev().find(|l| contains(l.rect, x, y)) {
            let row = list.first + usize::from(y - list.rect.y);
            if row < list.len {
                let update = self.select_row(list.kind, row);
                return (Place::Row(list.kind), update);
            }
            self.focus = crate::mouse::focus_of(list.kind);
            return (Place::Pane, Update::none());
        }
        if let Some((focus, _)) = regions.panes.iter().rev().find(|(_, r)| contains(*r, x, y)) {
            self.focus = *focus;
            return (Place::Pane, Update::none());
        }
        (Place::Anywhere, Update::none())
    }

    /// Select row `index` of a list.
    fn select_row(&mut self, kind: ListKind, index: usize) -> Update<Msg> {
        match kind {
            // A left click scopes the list; a right click only points.
            ListKind::Sidebar => {
                self.focus = Focus::Sidebar;
                self.assets.sidebar.selected = index;
                Update::redraw()
            }
            ListKind::Assets => {
                // Pointing outside the selection starts over, as a click does.
                let asset = self.assets.visible.get(index).copied();
                if asset.is_some_and(|a| !self.assets.marked.contains(&a)) {
                    self.assets.marked.clear();
                    self.assets.anchor = asset;
                }
                self.pick(kind, index, false)
            }
            _ => self.pick(kind, index, false),
        }
    }

    /// The menu's entries for a place, leaving out what does not apply now.
    fn context_items(&self, place: &Place) -> Vec<ContextItem> {
        use Action as A;
        if let Place::Job { job, location } = place {
            let mut items = vec![ContextItem {
                label: format!("Launch {job}…"),
                run: ContextRun::LaunchJob {
                    job: job.clone(),
                    location: location.clone(),
                },
            }];
            items.extend(self.entries(&[A::ReloadLocation, A::OpenWeb]));
            return items;
        }
        let actions: &[Action] = match place {
            Place::GraphNode => &[
                A::GraphDetails,
                A::Materialize,
                A::GraphFocus,
                A::GraphLineage,
                A::GraphTrace,
                A::GraphFold,
                A::GraphFoldLocation,
                A::ShowUpstream,
                A::ShowDownstream,
                A::AssetRuns,
                A::MarkToggle,
                A::MarkUpstream,
                A::MarkDownstream,
                A::Copy,
                A::OpenWeb,
            ],
            Place::GraphCanvas => &[
                A::GraphFit,
                A::ZoomIn,
                A::ZoomOut,
                A::GraphFoldAll,
                A::FindAsset,
                A::ShowMarked,
                A::ToggleGraph,
                A::ReloadGraph,
            ],
            Place::Row(kind) => row_actions(*kind),
            Place::AssetTabs => &[
                A::AssetOverview,
                A::AssetLineage,
                A::AssetPartitions,
                A::AssetEvents,
                A::AssetAutomation,
                A::Materialize,
                A::AssetRuns,
                A::Copy,
                A::OpenWeb,
            ],
            Place::PaneTitle => &[
                A::PaneMaximize,
                A::PaneMinimize,
                A::PaneClose,
                A::PaneLayout,
                A::PaneReset,
            ],
            Place::Pane => &[
                A::Filter,
                A::Refresh,
                A::PaneMaximize,
                A::PaneClose,
                A::PaneLayout,
                A::Palette,
            ],
            Place::Anywhere | Place::Job { .. } => &[
                A::Refresh,
                A::Palette,
                A::HistoryBack,
                A::HistoryForward,
                A::Instance,
                A::Env,
                A::Appearance,
                A::PaneLayout,
                A::Help,
            ],
        };
        let mut items = self.entries(actions);
        // A location's jobs can be launched from its row too.
        if *place == Place::Row(ListKind::Locations)
            && let Some(location) = self.selected_location()
        {
            items.extend(
                self.jobs
                    .data
                    .iter()
                    .flatten()
                    .filter(|j| j.address.location == location.name)
                    .map(|j| ContextItem {
                        label: format!("Launch {}…", j.name),
                        run: ContextRun::LaunchJob {
                            job: j.name.clone(),
                            location: j.address.location.clone(),
                        },
                    }),
            );
        }
        items
    }

    /// Entries for the actions that work now.
    fn entries(&self, actions: &[Action]) -> Vec<ContextItem> {
        actions
            .iter()
            .filter(|a| self.offers(**a))
            .filter_map(|a| {
                self.context_label(*a).map(|label| ContextItem {
                    label,
                    run: ContextRun::Action(*a),
                })
            })
            .collect()
    }

    /// Whether a context menu offers an action now.
    fn offers(&self, action: Action) -> bool {
        match action {
            // Not palette commands, but always meaningful on a row.
            Action::Open | Action::SidebarApply | Action::SidebarClear | Action::Palette => true,
            other => other.available(self),
        }
    }

    /// What an entry says: the action's description, made specific to the
    /// current state where that reads better (`None` hides it).
    fn context_label(&self, action: Action) -> Option<String> {
        let folded = self.cursor_folded().is_some();
        let label = match action {
            Action::Open => match self.focus {
                Focus::Sidebar => "Show the location or group",
                _ => match (self.tab, self.runs.page.is_some()) {
                    (Screen::Assets, _) if self.focus == Focus::Detail => match self.assets.tab {
                        AssetTab::Lineage => "Go to the asset",
                        AssetTab::Events | AssetTab::Automation => "Open the run",
                        _ => "Open",
                    },
                    (Screen::Assets, _) => "Open the detail",
                    (Screen::Runs, false) => "Open the run",
                    (Screen::Runs, true) if self.focus == Focus::List => "Show the step's log",
                    (Screen::Runs, true) => "Show the event",
                    (Screen::Automation, _) if self.focus == Focus::Detail => "Show the tick",
                    (Screen::Automation, _) => "Show the ticks",
                    (Screen::Backfills, _) => "Show the backfill's runs",
                    (Screen::Locations, _) => "Show the assets, or the error",
                },
            },
            Action::GraphDetails if folded => "Unfold the group",
            Action::GraphDetails => "Open the detail",
            // Unfolding is the details entry.
            Action::GraphFold | Action::GraphFoldLocation if folded => return None,
            Action::GraphFold => "Fold the group",
            Action::GraphFoldLocation => "Fold the code location",
            Action::GraphFoldAll if self.assets.graph.folded.is_empty() => "Fold every group",
            Action::GraphFoldAll => "Unfold everything",
            Action::MarkToggle => match self.cursor_index() {
                Some(i) if self.assets.marked.contains(&i) => "Remove from the selection",
                _ => "Add to the selection",
            },
            Action::Materialize if !self.assets.marked.is_empty() => "Materialize the selection",
            Action::Materialize => "Materialize",
            Action::ToggleInstigator => match self.selected_instigator().map(|i| i.status) {
                Some(InstigationStatus::Running) => "Stop",
                _ => "Start",
            },
            Action::Follow => "Follow the log",
            Action::AssetOverview => "Overview",
            Action::AssetLineage => "Lineage",
            Action::AssetPartitions => "Partitions",
            Action::AssetEvents => "Events",
            Action::AssetAutomation => "Automation evaluations",
            Action::AssetRuns | Action::InstigatorRuns => "Runs",
            Action::ShowUpstream => "List upstream",
            Action::ShowDownstream => "List downstream",
            Action::MarkUpstream => "Select with upstream",
            Action::MarkDownstream => "Select with downstream",
            Action::Copy if !self.assets.marked.is_empty() => "Copy the selection's keys",
            Action::Copy => match self.tab {
                Screen::Assets => "Copy the key",
                _ => "Copy the id",
            },
            Action::OpenWeb => "Open in the web UI",
            other => other.label(),
        };
        Some(label.to_owned())
    }

    /// Run the highlighted entry.
    pub(crate) fn run_context_item(&mut self) -> Update<Msg> {
        let Some(Modal::Context(menu)) = self.modal.take() else {
            return Update::none();
        };
        match menu.items.get(menu.rows.selected).map(|i| i.run.clone()) {
            Some(ContextRun::Action(action)) => self.dispatch_action(action),
            Some(ContextRun::LaunchJob { job, location }) => self.prompt_launch_job(job, location),
            Some(ContextRun::ApplyFilter { screen, label }) => self.apply_favorite(screen, &label),
            Some(ContextRun::DeleteFilter { screen, label }) => {
                self.modal = None;
                self.delete_filter(screen, &label)
            }
            None => Update::redraw(),
        }
    }

    /// Highlight an entry (hover, wheel, arrows).
    pub(crate) fn highlight_context_item(&mut self, index: usize) -> Update<Msg> {
        let Some(Modal::Context(menu)) = self.modal.as_mut() else {
            return Update::none();
        };
        let index = index.min(menu.items.len().saturating_sub(1));
        if menu.rows.selected == index {
            return Update::none();
        }
        menu.rows.selected = index;
        Update::redraw()
    }
}

/// What can be done with a row of each list.
const fn row_actions(kind: ListKind) -> &'static [Action] {
    use Action as A;
    match kind {
        ListKind::Sidebar => &[A::SidebarApply, A::SidebarClear],
        ListKind::Assets => &[
            A::Open,
            A::Materialize,
            A::AssetLineage,
            A::AssetPartitions,
            A::AssetEvents,
            A::AssetAutomation,
            A::AssetRuns,
            A::ShowUpstream,
            A::ShowDownstream,
            A::MarkToggle,
            A::MarkUpstream,
            A::MarkDownstream,
            A::Copy,
            A::OpenWeb,
        ],
        ListKind::Lineage => &[A::Open, A::LineageFold, A::Materialize, A::Copy],
        ListKind::Events | ListKind::Evaluations | ListKind::Ticks => {
            &[A::Open, A::Copy, A::OpenWeb]
        }
        ListKind::Partitions => &[
            A::Materialize,
            A::BackfillRange,
            A::BackfillFailed,
            A::BackfillMissing,
            A::AssetRuns,
            A::Copy,
        ],
        ListKind::Runs => &[
            A::Open,
            A::Reexecute,
            A::ReexecuteAll,
            A::Terminate,
            A::RunFailures,
            A::Copy,
            A::OpenWeb,
        ],
        ListKind::RunSteps => &[
            A::Open,
            A::Compute,
            A::Reexecute,
            A::ReexecuteAll,
            A::Terminate,
            A::CompareRuns,
            A::RunConfig,
            A::ParentRun,
            A::Copy,
            A::OpenWeb,
        ],
        ListKind::RunLogs => &[
            A::Open,
            A::Compute,
            A::NextError,
            A::PreviousError,
            A::ErrorsOnly,
            A::LogLevel,
            A::Follow,
            A::CompareRuns,
            A::RunConfig,
            A::Copy,
        ],
        ListKind::Instigators => &[
            A::ToggleInstigator,
            A::Open,
            A::InstigatorRuns,
            A::SensorCursor,
            A::Copy,
            A::OpenWeb,
        ],
        ListKind::Backfills => &[
            A::Open,
            A::RetryBackfill,
            A::CancelBackfill,
            A::Copy,
            A::OpenWeb,
        ],
        ListKind::Locations => &[A::Open, A::ReloadLocation, A::Copy, A::OpenWeb],
        ListKind::Palette
        | ListKind::Envs
        | ListKind::Appearance
        | ListKind::Contrast
        | ListKind::Layout
        | ListKind::Context => &[],
    }
}
