//! Every user-invocable command, for the palette, the help screen, and
//! clickable key hints.
//!
//! A command names the key that performs it in its scope. Running a command
//! (from the palette, a click) dispatches that key through the same handlers
//! the keyboard uses, so what the palette does and what the key does cannot
//! drift apart; [`Command::available`] mirrors each handler's conditions so
//! the palette only offers what works right now.

use bdag_assistant_models::Screen;
use bmux_keyboard::{KeyCode, KeyStroke, Modifiers};
use bmux_tui_runtime::Update;

use crate::msg::Msg;
use crate::state::{App, AssetTab, AssetView, Focus, Scope as AssetScope};

/// Where a command applies (also its help section).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    /// Everywhere.
    Global,
    /// The assets tab (list or graph).
    Assets,
    /// The lineage graph.
    Graph,
    /// The runs list and run page.
    Runs,
    /// The run page.
    RunPage,
    /// Sensors and schedules.
    Automation,
    /// Backfills.
    Backfills,
    /// Code locations.
    Locations,
}

impl Scope {
    /// Section title.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Global => "Global",
            Self::Assets => "Assets",
            Self::Graph => "Graph",
            Self::Runs => "Runs",
            Self::RunPage => "Run page",
            Self::Automation => "Automation",
            Self::Backfills => "Backfills",
            Self::Locations => "Locations",
        }
    }
}

macro_rules! commands {
    ($($variant:ident => $id:literal, $scope:ident, $key:literal, $label:literal, $keywords:literal;)*) => {
        /// A user-invocable command.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Command {
            $(
                #[doc = $label]
                $variant,
            )*
        }

        impl Command {
            /// Every command, in help order.
            pub const ALL: &'static [Self] = &[$(Self::$variant),*];

            /// Stable id (`assets.materialize`).
            #[must_use]
            pub const fn id(self) -> &'static str {
                match self { $(Self::$variant => $id,)* }
            }

            /// What it does.
            #[must_use]
            pub const fn label(self) -> &'static str {
                match self { $(Self::$variant => $label,)* }
            }

            /// Extra words the palette matches.
            #[must_use]
            pub const fn keywords(self) -> &'static str {
                match self { $(Self::$variant => $keywords,)* }
            }

            /// Where it applies.
            #[must_use]
            pub const fn scope(self) -> Scope {
                match self { $(Self::$variant => Scope::$scope,)* }
            }

            /// The key that performs it (as shown and as dispatched).
            #[must_use]
            pub const fn key(self) -> &'static str {
                match self { $(Self::$variant => $key,)* }
            }
        }
    };
}

commands! {
    Help => "help", Global, "?", "Show every key", "keys shortcuts bindings";
    Assistant => "assistant", Global, "^K", "Toggle the assistant", "ask chat ai agent bcode";
    Env => "env", Global, "E", "Switch environment", "prod staging deployment profile";
    Theme => "appearance", Global, "T", "Choose the appearance", "theme colors palette profile contrast";
    Refresh => "refresh", Global, "r", "Refresh this screen", "reload update";
    Back => "back", Global, "[", "Go back", "history previous";
    Forward => "forward", Global, "]", "Go forward", "history next";
    OpenWeb => "open-web", Global, "o", "Open in the Dagster web UI", "browser link";
    Copy => "copy", Global, "y", "Copy the key or id", "yank clipboard";
    NextPane => "next-pane", Global, "tab", "Focus the next pane", "switch panel";
    TabAssets => "tab.assets", Global, "1", "Go to Assets", "tab screen";
    TabRuns => "tab.runs", Global, "2", "Go to Runs", "tab screen";
    TabAutomation => "tab.automation", Global, "3", "Go to Automation", "tab screen sensors schedules";
    TabBackfills => "tab.backfills", Global, "4", "Go to Backfills", "tab screen";
    TabLocations => "tab.locations", Global, "5", "Go to Locations", "tab screen code locations";
    Filter => "filter", Global, "/", "Filter the list", "search find";
    Quit => "quit", Global, "q", "Quit bdag", "exit close";

    ToggleGraph => "assets.graph", Assets, "V", "Toggle the list and the lineage graph", "view dag map lineage";
    Materialize => "assets.materialize", Assets, "m", "Materialize the asset, or the selection", "run launch execute";
    MarkToggle => "assets.select", Assets, "space", "Add the asset to the selection, or remove it", "multi select mark toggle ctrl+click";
    MarkRange => "assets.select-range", Assets, "S", "Select from the anchor to here", "range span alt+click paths";
    MarkUpstream => "assets.select-upstream", Assets, "{", "Select the asset and everything upstream", "ancestors lineage multi";
    MarkDownstream => "assets.select-downstream", Assets, "}", "Select the asset and everything downstream", "descendants lineage multi";
    ShowMarked => "assets.show-selection", Assets, "O", "Show only the selection", "filter narrow only";
    ClearMarks => "assets.clear-selection", Assets, "esc", "Clear the selection", "deselect none";
    AssetOverview => "assets.overview", Assets, "i", "Show the asset's overview", "detail info";
    AssetLineage => "assets.lineage", Assets, "L", "Show the asset's lineage tree", "upstream downstream deps";
    AssetPartitions => "assets.partitions", Assets, "P", "Show the asset's partitions", "partition grid";
    AssetEvents => "assets.events", Assets, "v", "Show materialization events", "history observations";
    ShowUpstream => "assets.upstream", Assets, "u", "List everything upstream", "ancestors filter";
    ShowDownstream => "assets.downstream", Assets, "D", "List everything downstream", "descendants filter";
    AssetRuns => "assets.runs", Assets, "n", "Runs of the selected asset", "history";
    BackfillFailed => "assets.backfill-failed", Assets, "f", "Backfill failed partitions", "retry";
    BackfillMissing => "assets.backfill-missing", Assets, "B", "Backfill failed and missing partitions", "fill";
    ReloadGraph => "assets.reload", Assets, "R", "Reload the asset graph", "refresh definitions";
    ClearFilter => "assets.clear", Assets, "esc", "Clear the filter and scope", "reset all";

    GraphFit => "graph.fit", Graph, "0", "Fit the whole graph", "zoom out overview";
    GraphFocus => "graph.focus", Graph, ".", "Focus the selection", "zoom in center";
    GraphLineage => "graph.lineage", Graph, "F", "Fit the selection's lineage", "upstream downstream frame";
    GraphTrace => "graph.trace", Graph, "t", "Dim everything outside the lineage", "highlight trace";
    GraphZoomIn => "graph.zoom-in", Graph, "+", "Zoom in", "closer";
    GraphZoomOut => "graph.zoom-out", Graph, "-", "Zoom out", "farther";
    GraphDetails => "graph.details", Graph, "enter", "Open the detail pane", "inspect";

    OpenRun => "runs.open", Runs, "enter", "Open the selected run", "logs steps";
    RunFailures => "runs.failures", Runs, "f", "Toggle the failures filter", "failed errors";
    Reexecute => "runs.reexecute", Runs, "R", "Re-execute from failure", "retry rerun";
    ReexecuteAll => "runs.reexecute-all", Runs, "A", "Re-execute all steps", "retry rerun";
    Terminate => "runs.terminate", Runs, "X", "Terminate the run", "cancel stop kill";

    SearchLog => "run.search", RunPage, "/", "Search the log", "find filter";
    Follow => "run.follow", RunPage, "F", "Follow the log", "tail live";
    ErrorsOnly => "run.errors", RunPage, "e", "Show only errors", "failures";
    LogLevel => "run.level", RunPage, "-", "Cycle the minimum log level", "debug info warning";
    Compute => "run.compute", RunPage, "c", "Show the step's stdout and stderr", "output compute logs";
    Stream => "run.stream", RunPage, "s", "Switch between stdout and stderr", "output";
    RunConfig => "run.config", RunPage, "C", "Show the run config", "yaml";
    ParentRun => "run.parent", RunPage, "p", "Open the parent run", "retry original";

    ToggleInstigator => "automation.toggle", Automation, "space", "Start or stop the sensor or schedule", "enable disable on off";
    InstigatorRuns => "automation.runs", Automation, "n", "Runs launched by the sensor or schedule", "history";

    BackfillRuns => "backfills.runs", Backfills, "enter", "Runs of the selected backfill", "history";
    RetryBackfill => "backfills.retry", Backfills, "R", "Retry the backfill's failed partitions", "rerun";
    CancelBackfill => "backfills.cancel", Backfills, "X", "Cancel the backfill", "stop";

    LocationAssets => "locations.assets", Locations, "enter", "Assets of the location (or its error)", "open";

    PaneMaximize => "pane.maximize", Global, "^W o", "Maximize or restore the focused pane", "zoom fullscreen window panel";
    PaneMinimize => "pane.minimize", Global, "^W z", "Minimize or restore the focused pane", "collapse window panel";
    PaneClose => "pane.close", Global, "^W c", "Close the focused pane", "hide window panel";
    PaneLayout => "pane.layout", Global, "^W r", "Layout: show or hide panes", "reopen closed windows panels";
    PaneReset => "pane.reset", Global, "^W =", "Reset the pane layout", "default sizes windows";
    PaneWider => "pane.wider", Global, "^W >", "Widen the focused pane", "resize grow";
    PaneNarrower => "pane.narrower", Global, "^W <", "Narrow the focused pane", "resize shrink";
    PaneTaller => "pane.taller", Global, "^W +", "Make the focused pane taller", "resize grow";
    PaneShorter => "pane.shorter", Global, "^W -", "Make the focused pane shorter", "resize shrink";
    PaneLeft => "pane.left", Global, "^W h", "Focus the pane to the left", "window move";
    PaneRight => "pane.right", Global, "^W l", "Focus the pane to the right", "window move";
    ReloadLocation => "locations.reload", Locations, "L", "Reload the code location", "redeploy refresh";
}

/// Parse a displayed key or chord (`m`, `^W o`) into the strokes key
/// handling expects, in order.
#[must_use]
pub fn parse_keys(text: &str) -> Option<Vec<KeyStroke>> {
    match text.split_once(' ') {
        Some((first, second)) if first.starts_with('^') && !second.is_empty() => {
            Some(vec![parse_key(first)?, parse_key(second)?])
        }
        _ => parse_key(text).map(|stroke| vec![stroke]),
    }
}

/// Parse a displayed key (`m`, `V`, `^K`, `enter`, `alt+n`) into the stroke
/// key handling expects; `None` for descriptions like `hjkl` or `drag`.
#[must_use]
pub fn parse_key(text: &str) -> Option<KeyStroke> {
    let stroke = |key: KeyCode, modifiers: Modifiers| Some(KeyStroke { key, modifiers });
    let none = Modifiers::NONE;
    if let Some(rest) = text.strip_prefix('^')
        && let [c] = rest.chars().collect::<Vec<_>>().as_slice()
    {
        return stroke(
            KeyCode::Char(c.to_ascii_lowercase()),
            Modifiers { ctrl: true, ..none },
        );
    }
    if let Some(rest) = text.strip_prefix("alt+")
        && let [c] = rest.chars().collect::<Vec<_>>().as_slice()
    {
        return stroke(KeyCode::Char(*c), Modifiers { alt: true, ..none });
    }
    match text {
        "enter" => stroke(KeyCode::Enter, none),
        "esc" => stroke(KeyCode::Escape, none),
        "tab" => stroke(KeyCode::Tab, none),
        "space" => stroke(KeyCode::Char(' '), none),
        "pgup" => stroke(KeyCode::PageUp, none),
        "pgdn" => stroke(KeyCode::PageDown, none),
        _ => match text.chars().collect::<Vec<_>>().as_slice() {
            [c] => stroke(KeyCode::Char(*c), none),
            _ => None,
        },
    }
}

impl Command {
    /// Whether the command does something right now.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one condition per command
    pub fn available(self, app: &App) -> bool {
        let assets = app.tab == Screen::Assets;
        let graph = app.graph_active();
        let detail = app.focus == Focus::Detail;
        let run_page = app.tab == Screen::Runs && app.runs.page.is_some();
        let runs_list = app.tab == Screen::Runs && app.runs.page.is_none();
        let asset = app.selected_asset().is_some();
        let run = app.selected_run().is_some() || run_page;
        let page = app.runs.page.as_ref();
        match self {
            Self::Help
            | Self::Theme
            | Self::Refresh
            | Self::OpenWeb
            | Self::NextPane
            | Self::Quit
            | Self::PaneLayout
            | Self::PaneReset => true,
            Self::Assistant => !matches!(app.assistant.status, crate::assistant::Status::Off(_)),
            Self::Env => app.config.env.len() > 1,
            Self::Back => !app.back.is_empty(),
            Self::Forward => !app.forward.is_empty(),
            Self::Copy => app.current_target().is_some(),
            Self::TabAssets => app.tab != Screen::Assets,
            Self::TabRuns => app.tab != Screen::Runs || run_page,
            Self::TabAutomation => app.tab != Screen::Automation,
            Self::TabBackfills => app.tab != Screen::Backfills,
            Self::TabLocations => app.tab != Screen::Locations,
            Self::Filter => matches!(app.tab, Screen::Assets | Screen::Automation) || runs_list,

            Self::ToggleGraph | Self::ReloadGraph => assets,
            Self::Materialize
            | Self::AssetOverview
            | Self::AssetPartitions
            | Self::AssetEvents
            | Self::ShowUpstream
            | Self::ShowDownstream
            | Self::AssetRuns => assets && asset,
            // In the graph, L pans.
            Self::AssetLineage => assets && asset && (!graph || detail),
            Self::BackfillFailed | Self::BackfillMissing => {
                assets && detail && app.assets.tab == AssetTab::Partitions
            }
            Self::MarkToggle | Self::MarkRange | Self::MarkUpstream | Self::MarkDownstream => {
                assets && asset && !detail && app.focus != Focus::Sidebar
            }
            Self::ShowMarked => assets && !app.assets.marked.is_empty(),
            Self::ClearMarks => {
                assets && !detail && !app.assets.marked.is_empty() && !app.assets.graph.detail_open
            }
            Self::ClearFilter => {
                assets
                    && app.assets.marked.is_empty()
                    && !detail
                    && !(graph && app.assets.graph.detail_open)
                    && (!app.assets.filter.is_empty() || app.assets.scope != AssetScope::All)
            }

            Self::GraphFit | Self::GraphZoomIn | Self::GraphZoomOut | Self::GraphTrace => {
                graph && !detail
            }
            Self::GraphFocus | Self::GraphLineage | Self::GraphDetails => graph && !detail && asset,

            Self::OpenRun | Self::RunFailures => runs_list && (self == Self::RunFailures || run),
            Self::Reexecute | Self::ReexecuteAll | Self::Terminate => {
                app.tab == Screen::Runs && run
            }

            Self::SearchLog
            | Self::Follow
            | Self::ErrorsOnly
            | Self::LogLevel
            | Self::Compute
            | Self::RunConfig => run_page,
            Self::Stream => run_page && page.is_some_and(|p| p.compute.is_some()),
            Self::ParentRun => page
                .and_then(|p| p.detail.data.as_ref())
                .is_some_and(|d| d.summary.parent_run_id.is_some()),

            Self::ToggleInstigator | Self::InstigatorRuns => {
                app.tab == Screen::Automation && app.selected_instigator().is_some()
            }
            Self::BackfillRuns | Self::RetryBackfill | Self::CancelBackfill => {
                app.tab == Screen::Backfills && app.selected_backfill().is_some()
            }
            Self::LocationAssets | Self::ReloadLocation => {
                app.tab == Screen::Locations && app.selected_location().is_some()
            }
            Self::PaneMaximize
            | Self::PaneMinimize
            | Self::PaneWider
            | Self::PaneNarrower
            | Self::PaneLeft
            | Self::PaneRight => {
                app.panes.frames.iter().filter(|f| f.rect.width > 0).count() > 1
                    || app
                        .panes
                        .frames
                        .iter()
                        .any(|f| f.shape != bmux_tui_components::panel_window::PanelShape::Normal)
            }
            Self::PaneClose => app
                .focused_pane()
                .is_some_and(crate::panes::PaneId::closable),
            // Every arrangement is side by side.
            Self::PaneTaller | Self::PaneShorter => false,
        }
    }

    /// Whether the command belongs to what is on screen (ranked first).
    #[must_use]
    pub fn contextual(self, app: &App) -> bool {
        match self.scope() {
            Scope::Global => false,
            Scope::Assets => app.tab == Screen::Assets,
            Scope::Graph => app.graph_active(),
            Scope::Runs | Scope::RunPage => app.tab == Screen::Runs,
            Scope::Automation => app.tab == Screen::Automation,
            Scope::Backfills => app.tab == Screen::Backfills,
            Scope::Locations => app.tab == Screen::Locations,
        }
    }
}

impl App {
    /// Run a command as if its key were pressed where it applies.
    pub fn run_command(&mut self, command: Command) -> Update<Msg> {
        let Some(strokes) = parse_keys(command.key()) else {
            return Update::none();
        };
        // Screen commands act on the main panes, not a text box or sidebar.
        if command.scope() != Scope::Global
            && matches!(self.focus, Focus::Assistant | Focus::Sidebar)
        {
            self.focus = if self.tab == Screen::Runs && self.runs.page.is_some() {
                Focus::Detail
            } else {
                Focus::List
            };
        }
        if command.scope() == Scope::Graph && self.assets.view == AssetView::Graph {
            self.focus = Focus::List;
        }
        let mut update = Update::none();
        for stroke in strokes {
            update = update.merge(self.dispatch_key(stroke));
        }
        update
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_has_a_dispatchable_key_and_unique_id() {
        let mut ids = std::collections::BTreeSet::new();
        for command in Command::ALL {
            assert!(
                parse_keys(command.key()).is_some(),
                "{} has key {:?}",
                command.id(),
                command.key()
            );
            assert!(ids.insert(command.id()), "duplicate id {}", command.id());
        }
    }

    #[test]
    fn keys_parse() {
        assert_eq!(
            parse_key("^K"),
            Some(KeyStroke {
                key: KeyCode::Char('k'),
                modifiers: Modifiers {
                    ctrl: true,
                    ..Modifiers::NONE
                }
            })
        );
        assert_eq!(parse_key("V").map(|s| s.key), Some(KeyCode::Char('V')));
        assert_eq!(parse_key("enter").map(|s| s.key), Some(KeyCode::Enter));
        assert!(parse_key("hjkl").is_none());
        assert!(parse_key("scroll ±").is_none());
    }
}
