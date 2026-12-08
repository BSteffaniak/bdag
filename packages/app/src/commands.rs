//! The command palette's view of the keymap: which actions it offers now,
//! and running one.
//!
//! The palette lists the actions marked for it ([`Action::in_palette`]) that
//! work in the current state ([`Action::available`] mirrors each handler's
//! conditions), with whatever key is bound to them.

use bdag_assistant_models::Screen;
use bmux_tui_runtime::Update;

use crate::keymap::{Action, Scope};
use crate::msg::Msg;
use crate::state::{App, AssetTab, AssetView, Focus};

impl Action {
    /// Whether the action does something right now.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one condition per action
    pub fn available(self, app: &App) -> bool {
        let assets = app.tab == Screen::Assets;
        let graph = app.graph_active();
        let detail = app.focus == Focus::Detail;
        let run_page = app.tab == Screen::Runs && app.runs.page.is_some();
        let runs_list = app.tab == Screen::Runs && app.runs.page.is_none();
        let asset = app.selected_asset().is_some();
        let run = app.selected_run().is_some() || run_page;
        let page = app.runs.page.as_ref();
        let panes = app.panes.frames.iter().filter(|f| f.rect.width > 0).count() > 1
            || app
                .panes
                .frames
                .iter()
                .any(|f| f.shape != bmux_tui_components::panel_window::PanelShape::Normal);
        match self {
            Self::Help
            | Self::Appearance
            | Self::Refresh
            | Self::OpenWeb
            | Self::NextPane
            | Self::PreviousPane
            | Self::Quit
            | Self::PaneLayout
            | Self::PaneReset => true,
            Self::Instance => app.instance.data.is_some(),
            Self::Assistant => !matches!(app.assistant.status, crate::assistant::Status::Off(_)),
            Self::Env => app.config.env.len() > 1,
            Self::HistoryBack => !app.back.is_empty(),
            Self::HistoryForward => !app.forward.is_empty(),
            Self::Copy => app.current_target().is_some() || !app.assets.marked.is_empty(),
            Self::TabAssets => app.tab != Screen::Assets,
            Self::TabRuns => app.tab != Screen::Runs || run_page,
            Self::TabAutomation => app.tab != Screen::Automation,
            Self::TabBackfills => app.tab != Screen::Backfills,
            Self::TabLocations => app.tab != Screen::Locations,
            Self::Filter => matches!(app.tab, Screen::Assets | Screen::Automation | Screen::Runs),
            Self::SaveFilter => {
                (assets && !app.assets.filter.is_empty())
                    || (runs_list && !app.runs.filter.is_empty())
            }
            Self::SavedFilters => assets || runs_list,

            Self::ToggleGraph | Self::ReloadGraph => assets,
            Self::Materialize => assets && (asset || !app.assets.marked.is_empty()),
            Self::AssetOverview
            | Self::AssetPartitions
            | Self::AssetEvents
            | Self::AssetAutomation
            | Self::ShowUpstream
            | Self::ShowDownstream
            | Self::AssetRuns => assets && asset,
            // In the graph, the lineage key pans unless the detail has focus.
            Self::AssetLineage => assets && asset && (!graph || detail),
            Self::BackfillFailed | Self::BackfillMissing | Self::BackfillRange => {
                assets && detail && app.assets.tab == AssetTab::Partitions
            }
            Self::MarkToggle | Self::MarkRange | Self::MarkUpstream | Self::MarkDownstream => {
                assets && asset && !detail && app.focus != Focus::Sidebar
            }
            Self::ShowMarked => assets && !app.assets.marked.is_empty(),

            Self::ZoomIn
            | Self::ZoomOut
            | Self::GraphFit
            | Self::GraphTrace
            | Self::GraphFoldAll => graph && !detail,
            Self::GraphFocus
            | Self::GraphLineage
            | Self::GraphDetails
            | Self::GraphFold
            | Self::GraphFoldLocation => graph && !detail && asset,
            Self::FindAsset => assets && !app.assets.visible.is_empty(),

            Self::RunFailures => runs_list,
            Self::Reexecute | Self::ReexecuteAll | Self::Terminate => {
                app.tab == Screen::Runs && run
            }
            Self::Follow
            | Self::ErrorsOnly
            | Self::LogLevel
            | Self::Compute
            | Self::RunConfig
            | Self::NextError
            | Self::PreviousError
            | Self::CompareRuns => run_page,
            Self::Stream => run_page && page.is_some_and(|p| p.compute.is_some()),
            Self::ParentRun => page
                .and_then(|p| p.detail.data.as_ref())
                .is_some_and(|d| d.summary.parent_run_id.is_some()),

            Self::ToggleInstigator | Self::InstigatorRuns => {
                app.tab == Screen::Automation && app.selected_instigator().is_some()
            }
            Self::SensorCursor => {
                app.tab == Screen::Automation
                    && app
                        .selected_instigator()
                        .is_some_and(|i| i.kind != bdag_client::models::InstigationType::Schedule)
            }
            Self::RetryBackfill | Self::CancelBackfill => {
                app.tab == Screen::Backfills && app.selected_backfill().is_some()
            }
            Self::ReloadLocation => {
                app.tab == Screen::Locations && app.selected_location().is_some()
            }
            Self::PaneMaximize
            | Self::PaneMinimize
            | Self::PaneWider
            | Self::PaneNarrower
            | Self::PaneLeft
            | Self::PaneRight => panes,
            Self::PaneClose => app
                .focused_pane()
                .is_some_and(crate::panes::PaneId::closable),
            // Every arrangement is side by side, so taller and shorter never
            // apply; movement, menus and editing are not palette commands.
            _ => false,
        }
    }

    /// Whether the action belongs to what is on screen (ranked first).
    #[must_use]
    pub fn contextual(self, app: &App) -> bool {
        match self.scope() {
            Scope::Assets | Scope::AssetDetail => app.tab == Screen::Assets,
            Scope::Graph => app.graph_active(),
            Scope::Run | Scope::Runs | Scope::RunPage => app.tab == Screen::Runs,
            Scope::Automation => app.tab == Screen::Automation,
            Scope::Backfills => app.tab == Screen::Backfills,
            Scope::Locations => app.tab == Screen::Locations,
            _ => false,
        }
    }
}

impl App {
    /// The keymap scope that describes what is on screen (where help opens).
    #[must_use]
    pub fn help_scope(&self) -> Scope {
        match self.tab {
            Screen::Assets if self.focus == Focus::Detail => Scope::AssetDetail,
            Screen::Assets if self.graph_active() => Scope::Graph,
            Screen::Assets => Scope::Assets,
            Screen::Runs if self.runs.page.is_some() => Scope::RunPage,
            Screen::Runs => Scope::Runs,
            Screen::Automation => Scope::Automation,
            Screen::Backfills => Scope::Backfills,
            Screen::Locations => Scope::Locations,
        }
    }

    /// Run an action chosen in the palette, from the pane it acts on.
    pub fn run_command(&mut self, action: Action) -> Update<Msg> {
        let screen = !matches!(action.scope(), Scope::Global | Scope::Always);
        // Screen actions act on the main panes, not a text box or sidebar.
        if screen && matches!(self.focus, Focus::Assistant | Focus::Sidebar) {
            self.focus = if self.tab == Screen::Runs && self.runs.page.is_some() {
                Focus::Detail
            } else {
                Focus::List
            };
        }
        if action.scope() == Scope::Graph && self.assets.view == AssetView::Graph {
            self.focus = Focus::List;
        }
        if action.scope() == Scope::AssetDetail {
            self.focus = Focus::Detail;
        }
        self.dispatch_action(action)
    }
}
