//! Every key binding, configurable.
//!
//! Each bindable behavior is an [`Action`] in a [`Scope`], with a short hint
//! label, a description, words the command palette matches, and default
//! keys. They are registered in a [`bcode_keymap`] registry with the user's
//! `[keys]` table from `config.toml`, so dispatch, key hints, the help
//! screen and the palette all read the same resolved bindings; nothing else
//! in bdag names a key.
//!
//! ```toml
//! [keys.assets]
//! x = "materialize"   # x materializes (and m no longer does)
//! d = ""              # unbind d
//!
//! [keys.global]
//! "ctrl+w m" = "pane-maximize"
//! ```
//!
//! A scope's name is `global`, `navigation`, `assets`, …; an action is its
//! short name (or its full id, `bdag.assets.materialize`). A key bound to an
//! action replaces that action's default keys. Sequences (`ctrl+w o`) are
//! keys separated by spaces; a lone uppercase letter means it with shift
//! (`G` is `shift+g`). `bdag config keys` lists everything.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use bcode_keymap::{KeymapAction, KeymapError, KeymapRegistry, SequenceMatch};
use bmux_keyboard::{KeyCode, KeyStroke};

/// Where an action applies. Input is resolved against a stack of scopes,
/// most specific first (see `App::scopes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    /// Everywhere outside text fields and dialogs.
    Global,
    /// Moving through lists and panes.
    Navigation,
    /// The assets tab (list or graph).
    Assets,
    /// The lineage graph.
    Graph,
    /// The asset detail pane.
    AssetDetail,
    /// The assets sidebar (locations and groups).
    Sidebar,
    /// Runs, from the list or a run page.
    Run,
    /// The runs list.
    Runs,
    /// An open run.
    RunPage,
    /// Sensors and schedules.
    Automation,
    /// Backfills.
    Backfills,
    /// Code locations.
    Locations,
    /// Pickers and menus (the palette, environments, layout, appearance).
    Menu,
    /// Menus without a text box (j/k move).
    ListMenu,
    /// Yes/no confirmations.
    Confirm,
    /// Scrollable text (help, stack traces, run config).
    Pager,
    /// The appearance picker.
    Appearance,
    /// The launch dialog (materialize and backfill).
    Launch,
    /// Text boxes (filters, the palette, prompts, the assistant).
    Input,
    /// Filter and search boxes.
    Filter,
    /// The saved filters panel.
    SavedFilters,
    /// The saved filter editor.
    FilterEditor,
    /// The assistant panel.
    Assistant,
    /// A permission the assistant asks for.
    Permission,
    /// Always active, even in text boxes and dialogs.
    Always,
}

impl Scope {
    /// Every scope, in help order.
    pub const ALL: [Self; 25] = [
        Self::Global,
        Self::Navigation,
        Self::Assets,
        Self::Graph,
        Self::AssetDetail,
        Self::Sidebar,
        Self::Run,
        Self::Runs,
        Self::RunPage,
        Self::Automation,
        Self::Backfills,
        Self::Locations,
        Self::Menu,
        Self::ListMenu,
        Self::Confirm,
        Self::Pager,
        Self::Appearance,
        Self::Launch,
        Self::Input,
        Self::Filter,
        Self::SavedFilters,
        Self::FilterEditor,
        Self::Assistant,
        Self::Permission,
        Self::Always,
    ];

    /// The scope's name in `[keys.<name>]`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Navigation => "navigation",
            Self::Assets => "assets",
            Self::Graph => "graph",
            Self::AssetDetail => "asset-detail",
            Self::Sidebar => "sidebar",
            Self::Run => "run",
            Self::Runs => "runs",
            Self::RunPage => "run-page",
            Self::Automation => "automation",
            Self::Backfills => "backfills",
            Self::Locations => "locations",
            Self::Menu => "menu",
            Self::ListMenu => "list-menu",
            Self::Confirm => "confirm",
            Self::Pager => "pager",
            Self::Appearance => "appearance",
            Self::Launch => "launch",
            Self::Input => "input",
            Self::Filter => "filter",
            Self::SavedFilters => "saved-filters",
            Self::FilterEditor => "filter-editor",
            Self::Assistant => "assistant",
            Self::Permission => "permission",
            Self::Always => "always",
        }
    }

    /// Help section title.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Global => "Global",
            Self::Navigation => "Moving around",
            Self::Assets => "Assets",
            Self::Graph => "Graph",
            Self::AssetDetail => "Asset detail",
            Self::Sidebar => "Sidebar",
            Self::Run => "A run",
            Self::Runs => "Runs",
            Self::RunPage => "Run page",
            Self::Automation => "Automation",
            Self::Backfills => "Backfills",
            Self::Locations => "Locations",
            Self::Menu => "Menus and pickers",
            Self::ListMenu => "Menus without a text box",
            Self::Confirm => "Confirmations",
            Self::Pager => "Scrollable text",
            Self::Appearance => "Appearance picker",
            Self::Launch => "Launch dialog",
            Self::Input => "Text boxes",
            Self::Filter => "Filters",
            Self::SavedFilters => "Saved filters",
            Self::FilterEditor => "Saved filter editor",
            Self::Assistant => "Assistant",
            Self::Permission => "Assistant permissions",
            Self::Always => "Always",
        }
    }

    /// The registry's scope id.
    fn id(self) -> String {
        format!("bdag.{}", self.name())
    }

    /// The scope named `name` (`assets` or `bdag.assets`).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        let name = name.strip_prefix("bdag.").unwrap_or(name);
        Self::ALL.into_iter().find(|scope| scope.name() == name)
    }
}

macro_rules! actions {
    ($($variant:ident => $scope:ident, $name:literal, $hint:literal, $description:literal,
        $keywords:literal, $palette:literal, [$($key:literal),*];)*) => {
        /// A bindable behavior.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Action {
            $(
                #[doc = $description]
                $variant,
            )*
        }

        impl Action {
            /// Every action, in help order.
            pub const ALL: &'static [Self] = &[$(Self::$variant),*];

            /// Where the action applies.
            #[must_use]
            pub const fn scope(self) -> Scope {
                match self { $(Self::$variant => Scope::$scope,)* }
            }

            /// Short name, unique within its scope (`materialize`).
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self { $(Self::$variant => $name,)* }
            }

            /// A label for key hints (`materialize`).
            #[must_use]
            pub const fn hint(self) -> &'static str {
                match self { $(Self::$variant => $hint,)* }
            }

            /// What it does (help and the palette).
            #[must_use]
            pub const fn label(self) -> &'static str {
                match self { $(Self::$variant => $description,)* }
            }

            /// Extra words the palette matches.
            #[must_use]
            pub const fn keywords(self) -> &'static str {
                match self { $(Self::$variant => $keywords,)* }
            }

            /// Whether the palette offers it (commands, not movement or editing).
            #[must_use]
            pub const fn in_palette(self) -> bool {
                match self { $(Self::$variant => $palette,)* }
            }

            /// Default keys.
            #[must_use]
            pub const fn defaults(self) -> &'static [&'static str] {
                match self { $(Self::$variant => &[$($key),*],)* }
            }
        }
    };
}

actions! {
    // Always
    Interrupt => Always, "quit-now", "quit", "Quit bdag (even while typing)", "exit", false, ["ctrl+c"];

    // Global
    Quit => Global, "quit", "quit", "Quit bdag", "exit close", true, ["q"];
    TabAssets => Global, "tab-assets", "assets", "Go to Assets", "tab screen", true, ["1"];
    TabRuns => Global, "tab-runs", "runs", "Go to Runs", "tab screen", true, ["2"];
    TabAutomation => Global, "tab-automation", "automation", "Go to Automation", "tab screen sensors schedules", true, ["3"];
    TabBackfills => Global, "tab-backfills", "backfills", "Go to Backfills", "tab screen", true, ["4"];
    TabLocations => Global, "tab-locations", "locations", "Go to Locations", "tab screen code locations", true, ["5"];
    Palette => Global, "palette", "commands", "Open the command palette", "jump search actions", false, [":", "ctrl+p"];
    Help => Global, "help", "help", "Show every key", "keys shortcuts bindings", true, ["?"];
    Assistant => Global, "assistant", "ask", "Toggle the assistant", "ask chat ai agent bcode", true, ["ctrl+k"];
    Env => Global, "env", "env", "Switch environment", "prod staging deployment profile", true, ["shift+e"];
    Appearance => Global, "appearance", "appearance", "Choose the appearance", "theme colors palette profile contrast", true, ["shift+t"];
    Refresh => Global, "refresh", "refresh", "Refresh this screen", "reload update", true, ["r"];
    HistoryBack => Global, "back", "back", "Go back", "history previous", true, ["[", "ctrl+o"];
    HistoryForward => Global, "forward", "forward", "Go forward", "history next", true, ["]"];
    OpenWeb => Global, "open-web", "web", "Open in the Dagster web UI", "browser link", true, ["o"];
    Copy => Global, "copy", "copy", "Copy the key or id (or the selection's keys)", "yank clipboard", true, ["y"];
    Instance => Global, "instance", "instance", "Instance: daemons, run queue, concurrency pools", "daemon health queue limits pools", true, ["shift+i"];
    ContextMenu => Global, "context-menu", "menu", "What can be done with the selection (right click)", "actions context right click", false, ["shift+f10"];
    NextPane => Global, "next-pane", "focus", "Focus the next pane", "switch panel", true, ["tab"];
    PreviousPane => Global, "previous-pane", "focus back", "Focus the previous pane", "switch panel", true, ["shift+tab"];
    Filter => Global, "filter", "filter", "Filter the list (search the log on a run)", "search find", true, ["/"];
    PaneMaximize => Global, "pane-maximize", "maximize", "Maximize or restore the focused pane", "zoom fullscreen window panel", true, ["ctrl+w o"];
    PaneMinimize => Global, "pane-minimize", "minimize", "Minimize or restore the focused pane", "collapse window panel", true, ["ctrl+w z"];
    PaneClose => Global, "pane-close", "close", "Close the focused pane", "hide window panel", true, ["ctrl+w c"];
    PaneLayout => Global, "pane-layout", "layout", "Layout: show or hide panes", "reopen closed windows panels", true, ["ctrl+w r"];
    PaneReset => Global, "pane-reset", "reset", "Reset the pane layout", "default sizes windows", true, ["ctrl+w ="];
    PaneWider => Global, "pane-wider", "wider", "Widen the focused pane", "resize grow", true, ["ctrl+w >"];
    PaneNarrower => Global, "pane-narrower", "narrower", "Narrow the focused pane", "resize shrink", true, ["ctrl+w <"];
    PaneTaller => Global, "pane-taller", "taller", "Make the focused pane taller", "resize grow", true, ["ctrl+w +"];
    PaneShorter => Global, "pane-shorter", "shorter", "Make the focused pane shorter", "resize shrink", true, ["ctrl+w -"];
    PaneLeft => Global, "pane-left", "focus left", "Focus the pane to the left", "window move", true, ["ctrl+w h"];
    PaneRight => Global, "pane-right", "focus right", "Focus the pane to the right", "window move", true, ["ctrl+w l"];

    // Navigation
    Up => Navigation, "up", "up", "Move up", "", false, ["k", "up"];
    Down => Navigation, "down", "down", "Move down", "", false, ["j", "down"];
    PageUp => Navigation, "page-up", "page up", "Move up a page", "", false, ["pageup"];
    PageDown => Navigation, "page-down", "page down", "Move down a page", "", false, ["pagedown"];
    HalfPageUp => Navigation, "half-page-up", "½ page up", "Move up half a page", "", false, ["ctrl+u"];
    HalfPageDown => Navigation, "half-page-down", "½ page down", "Move down half a page", "", false, ["ctrl+d"];
    Top => Navigation, "top", "top", "Go to the top", "", false, ["g", "home"];
    Bottom => Navigation, "bottom", "bottom", "Go to the bottom", "", false, ["shift+g", "end"];
    Left => Navigation, "left", "left", "Left: the previous pane or tab, or fold", "", false, ["h", "left"];
    Right => Navigation, "right", "right", "Right: the next pane or tab, or unfold", "", false, ["l", "right"];
    Open => Navigation, "open", "open", "Open the selected item", "", false, ["enter"];
    Escape => Navigation, "escape", "back", "Back out: clear the selection or filter, close a pane", "", false, ["escape"];

    // Assets
    ToggleGraph => Assets, "graph", "graph", "Switch between the list and the lineage graph", "view dag map lineage", true, ["shift+v"];
    Materialize => Assets, "materialize", "materialize", "Materialize the asset, or the selection", "run launch execute", true, ["m"];
    AssetOverview => Assets, "overview", "overview", "Show the asset's overview", "detail info", true, ["i"];
    AssetLineage => Assets, "lineage", "lineage", "Show the asset's lineage tree", "upstream downstream deps", true, ["shift+l"];
    AssetPartitions => Assets, "partitions", "partitions", "Show the asset's partitions", "partition grid", true, ["shift+p"];
    AssetEvents => Assets, "events", "events", "Show materialization events", "history observations", true, ["v"];
    AssetAutomation => Assets, "automation", "automation", "Show automation condition evaluations", "declarative condition why requested", true, ["a"];
    PreviousDetailTab => Assets, "previous-tab", "tab", "The detail's previous tab", "", false, ["<"];
    NextDetailTab => Assets, "next-tab", "tab", "The detail's next tab", "", false, [">"];
    ShowUpstream => Assets, "list-upstream", "upstream", "List everything upstream", "ancestors filter", true, ["u"];
    ShowDownstream => Assets, "list-downstream", "downstream", "List everything downstream", "descendants filter", true, ["shift+d"];
    AssetRuns => Assets, "runs", "runs", "The runs that materialized the selected asset (its Runs tab)", "history", true, ["n"];
    ReloadGraph => Assets, "reload", "reload", "Reload the asset graph", "refresh definitions", true, ["shift+r"];
    MarkToggle => Assets, "select", "select", "Add the asset to the selection, or remove it", "multi select mark toggle ctrl+click", true, ["space"];
    MarkRange => Assets, "select-range", "range", "Select from the anchor to here", "range span alt+click paths", true, ["shift+s"];
    MarkUpstream => Assets, "select-upstream", "+upstream", "Select the asset and everything upstream", "ancestors lineage multi", true, ["{"];
    MarkDownstream => Assets, "select-downstream", "+downstream", "Select the asset and everything downstream", "descendants lineage multi", true, ["}"];
    FindAsset => Assets, "find", "find", "Find an asset and go to it", "search jump fly locate", true, ["ctrl+f"];
    ShowMarked => Assets, "show-selection", "only these", "Show only the selection", "filter narrow only", true, ["shift+o"];

    // Asset detail
    LineageFold => AssetDetail, "fold", "fold", "Fold or unfold a lineage branch", "expand collapse", false, ["space"];
    BackfillFailed => AssetDetail, "backfill-failed", "backfill failed", "Backfill failed partitions", "retry", true, ["f"];
    BackfillMissing => AssetDetail, "backfill-missing", "backfill missing", "Backfill failed and missing partitions", "fill", true, ["shift+b"];
    BackfillRange => AssetDetail, "backfill-range", "backfill range", "Backfill a range or list of partitions", "partitions from to", true, ["b"];

    // Graph
    GraphLeft => Graph, "left", "move", "Move to the nearest asset to the left", "", false, ["h", "left"];
    GraphRight => Graph, "right", "move", "Move to the nearest asset to the right", "", false, ["l", "right"];
    GraphUp => Graph, "up", "move", "Move to the nearest asset above", "", false, ["k", "up"];
    GraphDown => Graph, "down", "move", "Move to the nearest asset below", "", false, ["j", "down"];
    PanLeft => Graph, "pan-left", "pan", "Pan left", "", false, ["shift+h", "shift+left"];
    PanRight => Graph, "pan-right", "pan", "Pan right", "", false, ["shift+l", "shift+right"];
    PanUp => Graph, "pan-up", "pan", "Pan up", "", false, ["shift+k", "shift+up", "pageup"];
    PanDown => Graph, "pan-down", "pan", "Pan down", "", false, ["shift+j", "shift+down", "pagedown"];
    ZoomIn => Graph, "zoom-in", "zoom in", "Zoom in", "closer", true, ["+", "="];
    ZoomOut => Graph, "zoom-out", "zoom out", "Zoom out", "farther", true, ["-", "_"];
    GraphFit => Graph, "fit", "fit", "Fit the whole graph", "zoom out overview", true, ["0"];
    GraphFocus => Graph, "focus", "focus", "Focus the selection (again for full detail); with none, fit the marked assets or everything", "zoom in center fit", true, ["."];
    GraphLineage => Graph, "fit-lineage", "lineage", "Fit the selection's lineage", "upstream downstream frame", true, ["shift+f"];
    GraphTrace => Graph, "trace", "trace", "Dim everything outside the lineage", "highlight trace", true, ["t"];
    GraphDetails => Graph, "details", "details", "Open the detail pane (unfold a folded group)", "inspect", true, ["enter"];
    GraphFold => Graph, "fold", "fold", "Fold the asset's group into one node, or unfold it", "collapse expand group cluster", true, ["z"];
    GraphFoldLocation => Graph, "fold-location", "fold location", "Fold the asset's code location into one node, or unfold it", "collapse expand location cluster", true, ["alt+z"];
    GraphFoldAll => Graph, "fold-all", "fold all", "Fold every group, or unfold everything", "collapse expand groups overview", true, ["shift+z"];

    // Sidebar
    SidebarApply => Sidebar, "scope", "scope", "Show the location or group", "", false, ["space"];
    SidebarClear => Sidebar, "all", "all", "Show every asset", "", false, ["escape"];

    // A run (list or page)
    Reexecute => Run, "reexecute", "re-execute", "Re-execute from failure", "retry rerun", true, ["shift+r"];
    ReexecuteAll => Run, "reexecute-all", "re-execute all", "Re-execute all steps", "retry rerun", true, ["shift+a"];
    Terminate => Run, "terminate", "terminate", "Terminate the run", "cancel stop kill", true, ["shift+x"];

    // Runs list
    RunFailures => Runs, "failures", "failures", "Toggle the failures filter", "failed errors", true, ["f"];

    // Run page
    Follow => RunPage, "follow", "follow", "Follow the log", "tail live", true, ["shift+f"];
    ErrorsOnly => RunPage, "errors", "errors", "Show only errors", "failures", true, ["e"];
    NextError => RunPage, "next-error", "next error", "Jump to the next error in the log", "failure jump", true, ["]"];
    PreviousError => RunPage, "previous-error", "previous error", "Jump to the previous error in the log", "failure jump back", true, ["["];
    LogLevel => RunPage, "level", "level", "Cycle the minimum log level", "debug info warning", true, ["-"];
    Compute => RunPage, "compute", "stdout/err", "Show the step's stdout and stderr", "output compute logs", true, ["c"];
    Stream => RunPage, "stream", "stream", "Switch between stdout and stderr", "output", true, ["s"];
    RunConfig => RunPage, "config", "config", "Show the run config", "yaml", true, ["shift+c"];
    ParentRun => RunPage, "parent", "parent", "Open the parent run", "retry original", true, ["p"];
    CompareRuns => RunPage, "compare", "compare", "Compare with the previous run of the same job", "diff slower regression", true, ["="];

    // Automation
    ToggleInstigator => Automation, "toggle", "start/stop", "Start or stop the sensor or schedule", "enable disable on off", true, ["space"];
    InstigatorRuns => Automation, "runs", "runs", "Runs launched by the sensor or schedule", "history", true, ["n"];
    SensorCursor => Automation, "cursor", "cursor", "Set or clear the sensor's cursor", "reset rewind", true, ["c"];

    // Backfills
    RetryBackfill => Backfills, "retry", "retry failed", "Retry the backfill's failed partitions", "rerun", true, ["shift+r"];
    CancelBackfill => Backfills, "cancel", "cancel", "Cancel the backfill", "stop", true, ["shift+x"];

    // Locations
    ReloadLocation => Locations, "reload", "reload", "Reload the code location", "redeploy refresh", true, ["shift+l"];

    // Menus
    MenuUp => Menu, "up", "up", "Previous entry", "", false, ["up", "ctrl+p"];
    MenuDown => Menu, "down", "down", "Next entry", "", false, ["down", "ctrl+n"];
    MenuPageUp => Menu, "page-up", "page up", "Up a page", "", false, ["pageup"];
    MenuPageDown => Menu, "page-down", "page down", "Down a page", "", false, ["pagedown"];
    MenuConfirm => Menu, "confirm", "choose", "Choose the entry", "", false, ["enter"];
    MenuClose => Menu, "close", "close", "Close", "", false, ["escape"];
    MenuEffort => Menu, "effort", "effort", "Next reasoning effort (the model picker)", "", false, ["tab"];
    MenuDelete => Menu, "delete", "delete", "Delete the entry (an assistant conversation)", "", false, ["alt+d"];
    ListMenuUp => ListMenu, "up", "up", "Previous entry", "", false, ["k"];
    ListMenuDown => ListMenu, "down", "down", "Next entry", "", false, ["j"];
    ListMenuToggle => ListMenu, "toggle", "toggle", "Toggle the entry", "", false, ["space"];

    // Confirmations
    ConfirmYes => Confirm, "yes", "confirm", "Confirm", "", false, ["y", "enter"];
    ConfirmNo => Confirm, "no", "cancel", "Cancel", "", false, ["n", "escape", "q"];

    // Scrollable text
    ScrollUp => Pager, "up", "scroll", "Scroll up", "", false, ["k", "up"];
    ScrollDown => Pager, "down", "scroll", "Scroll down", "", false, ["j", "down"];
    ScrollPageUp => Pager, "page-up", "page up", "Scroll up a page", "", false, ["pageup", "ctrl+u"];
    ScrollPageDown => Pager, "page-down", "page down", "Scroll down a page", "", false, ["pagedown", "ctrl+d", "space"];
    ScrollTop => Pager, "top", "top", "Scroll to the top", "", false, ["g", "home"];
    ScrollBottom => Pager, "bottom", "bottom", "Scroll to the bottom", "", false, ["shift+g", "end"];
    PagerCopy => Pager, "copy", "copy", "Copy the text", "", false, ["y"];
    PagerClose => Pager, "close", "close", "Close", "", false, ["escape", "q"];

    // Appearance picker
    FollowBcode => Appearance, "follow-bcode", "follow Bcode", "Follow Bcode's appearance", "", false, ["f"];
    ContrastNext => Appearance, "next-control", "contrast & color", "The next contrast and color control", "", false, ["tab"];
    ContrastPrevious => Appearance, "previous-control", "previous control", "The previous contrast and color control", "", false, ["shift+tab"];
    ContrastLower => Appearance, "lower", "adjust", "Lower the focused control", "", false, ["left", "h"];
    ContrastRaise => Appearance, "raise", "adjust", "Raise the focused control", "", false, ["right", "l"];
    ContrastReset => Appearance, "reset", "reset", "Reset the focused control", "", false, ["0"];

    // Launch dialog
    LaunchNext => Launch, "next", "next", "The next part of the dialog", "", false, ["tab"];
    LaunchPrevious => Launch, "previous", "previous", "The previous part of the dialog", "", false, ["shift+tab"];
    LaunchUp => Launch, "up", "up", "Up (a list, or the previous part)", "", false, ["up", "k"];
    LaunchDown => Launch, "down", "down", "Down (a list, or the next part)", "", false, ["down", "j"];
    LaunchLeft => Launch, "left", "left", "Left (presets, or the other list)", "", false, ["left", "h"];
    LaunchRight => Launch, "right", "right", "Right (presets, or the other list)", "", false, ["right", "l"];
    LaunchExtendUp => Launch, "extend-up", "range", "Choose a range upward", "", false, ["shift+up", "shift+k"];
    LaunchExtendDown => Launch, "extend-down", "range", "Choose a range downward", "", false, ["shift+down", "shift+j"];
    LaunchToggle => Launch, "toggle", "toggle", "Choose or unchoose (a preset, a partition, an option)", "", false, ["space"];
    LaunchAll => Launch, "all", "all", "Every partition", "", false, ["a"];
    LaunchFailed => Launch, "failed", "failed", "Failed partitions", "", false, ["f"];
    LaunchMissing => Launch, "missing", "missing", "Missing partitions", "", false, ["m"];
    LaunchFailedOrMissing => Launch, "failed-or-missing", "failed+missing", "Failed and missing partitions", "", false, ["b"];
    LaunchType => Launch, "type", "type", "Type partitions (a..b, last 7, a prefix)", "", false, ["/"];
    LaunchAddKey => Launch, "add", "add partition", "Add a dynamic partition", "", false, ["+"];
    LaunchRetry => Launch, "retry", "retry", "Load the partitions again (after an error)", "", false, ["r"];
    LaunchPreview => Launch, "preview", "preview", "Show what each asset gets", "", false, ["p"];
    LaunchGo => Launch, "launch", "launch", "Launch", "", false, ["enter"];
    LaunchClose => Launch, "cancel", "cancel", "Close the dialog", "", false, ["escape"];

    // Text boxes
    InputSubmit => Input, "submit", "done", "Submit", "", false, ["enter"];
    InputCancel => Input, "cancel", "clear", "Cancel (a filter clears)", "", false, ["escape"];
    InputLeft => Input, "left", "left", "Cursor left", "", false, ["left"];
    InputRight => Input, "right", "right", "Cursor right", "", false, ["right"];
    InputStart => Input, "start", "start", "Cursor to the start", "", false, ["ctrl+a", "home"];
    InputEnd => Input, "end", "end", "Cursor to the end", "", false, ["ctrl+e", "end"];
    InputBackspace => Input, "delete-back", "delete", "Delete before the cursor", "", false, ["backspace"];
    InputDelete => Input, "delete-forward", "delete", "Delete after the cursor", "", false, ["delete"];
    InputDeleteWord => Input, "delete-word", "delete word", "Delete the word before the cursor", "", false, ["ctrl+w", "alt+backspace"];
    InputDeleteToStart => Input, "delete-to-start", "delete to start", "Delete to the start", "", false, ["ctrl+u"];
    InputDeleteToEnd => Input, "delete-to-end", "delete to end", "Delete to the end", "", false, ["ctrl+k"];
    SaveFilter => Global, "save-filter", "save filter", "Save the filter under a label (★)", "favorite bookmark star", true, ["ctrl+s"];
    SavedFilters => Global, "saved-filters", "saved filters", "Apply a saved filter (or save, or delete)", "favorites bookmarks stars", true, ["alt+f"];
    SavedFilterEdit => SavedFilters, "edit", "edit", "Edit the saved filter (label, filter, description)", "", false, ["e"];
    SavedFilterNew => SavedFilters, "new", "new", "A new saved filter (from the current filter)", "", false, ["n"];
    SavedFilterDelete => SavedFilters, "delete", "delete", "Delete the saved filter (press twice)", "", false, ["d"];
    EditorNextField => FilterEditor, "next-field", "next field", "The next field", "", false, ["tab"];
    EditorPreviousField => FilterEditor, "previous-field", "previous field", "The previous field", "", false, ["shift+tab"];
    EditorDelete => FilterEditor, "delete", "delete", "Delete this saved filter", "", false, ["alt+d"];
    FilterComplete => Filter, "complete", "complete", "Complete with the highlighted suggestion (or the first)", "", false, ["tab"];
    FilterNextSuggestion => Filter, "next-suggestion", "choose", "Highlight the next suggestion (without any, leave the filter)", "", false, ["down", "ctrl+n"];
    FilterPreviousSuggestion => Filter, "previous-suggestion", "choose", "Highlight the previous suggestion", "", false, ["up", "ctrl+p", "shift+tab"];

    // Assistant
    AssistantSend => Assistant, "send", "send", "Send the message", "", false, ["enter"];
    AssistantEscape => Assistant, "escape", "stop / leave", "Stop the answer, or leave the panel", "", false, ["escape"];
    AssistantNew => Assistant, "new", "new", "Start a new conversation", "", false, ["alt+n"];
    AssistantHistory => Assistant, "history", "conversations", "Open or delete a past conversation", "", false, ["alt+h"];
    AssistantModel => Assistant, "model", "model", "Choose the model", "", false, ["alt+m"];
    AssistantThinking => Assistant, "thinking", "thinking", "Show or hide the model's reasoning", "", false, ["alt+t"];
    AssistantEffort => Assistant, "effort", "effort", "Next reasoning effort for the model", "", false, ["shift+tab"];
    AssistantOpen => Assistant, "open", "open", "Open the conversation whose id is typed", "", false, ["alt+o"];
    AssistantWider => Assistant, "wider", "wider", "Widen the panel", "", false, ["alt+left"];
    AssistantNarrower => Assistant, "narrower", "narrower", "Narrow the panel", "", false, ["alt+right"];
    AssistantScrollUp => Assistant, "scroll-up", "scroll", "Scroll the conversation up", "", false, ["pageup"];
    AssistantScrollDown => Assistant, "scroll-down", "scroll", "Scroll the conversation down", "", false, ["pagedown"];
    PermissionAllow => Permission, "allow", "allow", "Allow once", "", false, ["y", "enter"];
    PermissionAlways => Permission, "always", "always", "Always allow", "", false, ["a"];
    PermissionDeny => Permission, "deny", "deny", "Deny once", "", false, ["n", "escape"];
    PermissionNever => Permission, "never", "never", "Never allow", "", false, ["d"];
}

impl Action {
    /// Stable id (`bdag.assets.materialize`).
    #[must_use]
    pub fn id(self) -> String {
        format!("{}.{}", self.scope().id(), self.name())
    }

    /// The registry declaration.
    fn definition(self) -> KeymapAction {
        KeymapAction {
            id: self.id(),
            scope: self.scope().id(),
            description: self.label().to_owned(),
            defaults: self.defaults().iter().map(|k| (*k).to_owned()).collect(),
        }
    }

    /// The action with id `id`.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|a| a.id() == id)
    }
}

/// What input resolved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolved {
    /// An action.
    Action(Action),
    /// The start of a sequence: more keys are needed.
    Pending,
    /// Nothing is bound (text boxes take printable keys).
    Unbound,
}

/// The effective key bindings.
#[derive(Debug, Clone)]
pub struct Keymap {
    registry: KeymapRegistry,
    pending: Vec<KeyStroke>,
    pending_scopes: Vec<Scope>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::new(&BTreeMap::new()).unwrap_or_else(|_| Self::defaults_only())
    }
}

impl Keymap {
    /// Bindings from bdag's `[keys]` table over the defaults.
    ///
    /// # Errors
    ///
    /// * [`KeymapError`] for an unknown scope or action, a malformed key, or
    ///   conflicting bindings
    pub fn new(config: &BTreeMap<String, BTreeMap<String, String>>) -> Result<Self, KeymapError> {
        let mut overrides: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for (scope_name, bindings) in config {
            let scope = Scope::from_name(scope_name)
                .ok_or_else(|| KeymapError(format!("[keys.{scope_name}]: no such scope")))?;
            let table = overrides.entry(scope.id()).or_default();
            for (key, action) in bindings {
                let id = if action.is_empty() {
                    String::new()
                } else {
                    let id = if action.starts_with("bdag.") {
                        action.clone()
                    } else {
                        format!("{}.{action}", scope.id())
                    };
                    if Action::from_id(&id).is_none_or(|a| a.scope() != scope) {
                        return Err(KeymapError(format!(
                            "[keys.{scope_name}] {key} = \"{action}\": no such action in {scope_name}"
                        )));
                    }
                    id
                };
                table.insert(spelling(key), id);
            }
        }
        let registry =
            bcode_keymap::resolve_registry(Action::ALL.iter().map(|a| a.definition()), overrides)?;
        Ok(Self {
            registry,
            pending: Vec::new(),
            pending_scopes: Vec::new(),
        })
    }

    /// The defaults alone (when the defaults themselves fail, which a test
    /// rules out).
    fn defaults_only() -> Self {
        let mut registry = KeymapRegistry::default();
        let _ = registry.register_all(Action::ALL.iter().map(|a| a.definition()));
        Self {
            registry,
            pending: Vec::new(),
            pending_scopes: Vec::new(),
        }
    }

    /// Resolve a stroke against `scopes` (most specific first), continuing
    /// any pending sequence. A stroke that breaks a sequence is retried alone.
    pub fn feed(&mut self, scopes: &[Scope], stroke: KeyStroke) -> Resolved {
        let stroke = terminal_stroke(stroke);
        if self.pending_scopes.as_slice() != scopes {
            self.pending.clear();
            self.pending_scopes = scopes.to_vec();
        }
        self.pending.push(stroke);
        let mut waiting = false;
        for scope in scopes {
            match self.registry.resolve_sequence(&scope.id(), &self.pending) {
                SequenceMatch::Complete(id) => {
                    let action = Action::from_id(id);
                    self.pending.clear();
                    return action.map_or(Resolved::Unbound, Resolved::Action);
                }
                SequenceMatch::Pending => waiting = true,
                SequenceMatch::NoMatch => {}
            }
        }
        if waiting {
            return Resolved::Pending;
        }
        let interrupted = self.pending.len() > 1;
        self.pending.clear();
        if interrupted {
            return self.feed(scopes, stroke);
        }
        Resolved::Unbound
    }

    /// Whether a sequence is waiting for more keys.
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Abandon a pending sequence.
    pub fn reset(&mut self) {
        self.pending.clear();
    }

    /// The actions that complete the pending sequence, with the rest of
    /// their keys (for the hint bar).
    #[must_use]
    pub fn continuations(&self, scopes: &[Scope]) -> Vec<(String, Action)> {
        let prefix = self.pending.as_slice();
        let mut out = Vec::new();
        for scope in scopes {
            for binding in self.registry.continuations(&scope.id(), prefix) {
                if let Some(action) = Action::from_id(&binding.action) {
                    let rest: Vec<&str> =
                        binding.key.split_whitespace().skip(prefix.len()).collect();
                    out.push((display_key(&rest.join(" ")), action));
                }
            }
        }
        out
    }

    /// The keys bound to an action, as written in configuration.
    #[must_use]
    pub fn keys(&self, action: Action) -> Vec<String> {
        self.registry
            .keys_for_action(&action.scope().id(), &action.id())
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// The first key bound to an action, for display (`None` when unbound).
    #[must_use]
    pub fn key(&self, action: Action) -> Option<String> {
        self.keys(action).first().map(|k| display_key(k))
    }

    /// The action's key, preferring one without modifiers (an arrow over
    /// `ctrl+n`), for hints.
    #[must_use]
    pub fn plain_key(&self, action: Action) -> Option<String> {
        let keys = self.keys(action);
        keys.iter()
            .find(|k| !k.contains('+'))
            .or_else(|| keys.first())
            .map(|k| display_key(k))
    }

    /// Whether configuration claims a stroke in a scope (so it must not be
    /// typed as text).
    #[must_use]
    pub fn is_overridden(&self, scope: Scope, stroke: KeyStroke) -> bool {
        self.registry
            .is_overridden_key(&scope.id(), terminal_stroke(stroke))
    }

    /// A reference of every scope, action and binding (`bdag config keys`).
    #[must_use]
    pub fn reference(&self) -> String {
        let mut out = String::new();
        for scope in Scope::ALL {
            let _ = writeln!(out, "[keys.{}]  # {}", scope.name(), scope.label());
            for action in Action::ALL.iter().filter(|a| a.scope() == scope) {
                let keys = self.keys(*action);
                let keys = if keys.is_empty() {
                    "(unbound)".to_owned()
                } else {
                    keys.join(", ")
                };
                let _ = writeln!(
                    out,
                    "  {:<20} {:<24} {}",
                    action.name(),
                    keys,
                    action.label()
                );
            }
            out.push('\n');
        }
        out
    }
}

/// A key as configured, with a lone uppercase letter meaning that letter
/// with shift (`G` → `shift+g`), as terminals report it.
fn spelling(key: &str) -> String {
    key.split_whitespace()
        .map(|stroke| {
            let mut chars = stroke.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_uppercase() => {
                    format!("shift+{}", c.to_ascii_lowercase())
                }
                _ => stroke.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Terminals report the space bar as `' '`; bindings spell it `space`.
const fn terminal_stroke(mut stroke: KeyStroke) -> KeyStroke {
    if matches!(stroke.key, KeyCode::Char(' ')) {
        stroke.key = KeyCode::Space;
    }
    stroke
}

/// A configured key spelling for display (`shift+a` → `A`, `ctrl+k` → `^K`).
#[must_use]
pub fn display_key(key: &str) -> String {
    key.split_whitespace()
        .map(|stroke| {
            if let Some(letter) = stroke.strip_prefix("shift+")
                && letter.len() == 1
                && letter.chars().all(|c| c.is_ascii_lowercase())
            {
                return letter.to_ascii_uppercase();
            }
            if let Some(rest) = stroke.strip_prefix("ctrl+")
                && rest.len() == 1
            {
                return format!("^{}", rest.to_ascii_uppercase());
            }
            match stroke {
                "escape" => "esc".to_owned(),
                "space" => "space".to_owned(),
                "pageup" => "pgup".to_owned(),
                "pagedown" => "pgdn".to_owned(),
                "up" => "↑".to_owned(),
                "down" => "↓".to_owned(),
                "left" => "←".to_owned(),
                "right" => "→".to_owned(),
                "backspace" => "⌫".to_owned(),
                other => other.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(key: &str) -> KeyStroke {
        bmux_keyboard::parse_key_stroke(key).unwrap()
    }

    #[test]
    fn defaults_register_and_ids_round_trip() {
        let keymap = Keymap::new(&BTreeMap::new()).expect("defaults are valid");
        for action in Action::ALL {
            assert_eq!(Action::from_id(&action.id()), Some(*action));
            assert!(
                !keymap.keys(*action).is_empty(),
                "{} has no default key",
                action.id()
            );
        }
        assert_eq!(keymap.key(Action::Materialize).as_deref(), Some("m"));
        assert_eq!(keymap.key(Action::ToggleGraph).as_deref(), Some("V"));
        assert_eq!(keymap.key(Action::Assistant).as_deref(), Some("^K"));
    }

    #[test]
    fn scopes_resolve_most_specific_first_and_sequences_wait() {
        let mut keymap = Keymap::default();
        let assets = [
            Scope::Graph,
            Scope::Assets,
            Scope::Navigation,
            Scope::Global,
        ];
        assert_eq!(
            keymap.feed(&assets, stroke("shift+l")),
            Resolved::Action(Action::PanRight),
            "the graph's L pans"
        );
        let list = [Scope::Assets, Scope::Navigation, Scope::Global];
        assert_eq!(
            keymap.feed(&list, stroke("shift+l")),
            Resolved::Action(Action::AssetLineage)
        );
        assert_eq!(keymap.feed(&list, stroke("ctrl+w")), Resolved::Pending);
        assert_eq!(
            keymap.feed(&list, stroke("o")),
            Resolved::Action(Action::PaneMaximize)
        );
        assert_eq!(keymap.feed(&list, stroke("ctrl+w")), Resolved::Pending);
        // An interrupted sequence retries the key alone.
        assert_eq!(
            keymap.feed(&list, stroke("m")),
            Resolved::Action(Action::Materialize)
        );
        assert_eq!(
            keymap.feed(
                &list,
                KeyStroke {
                    key: KeyCode::Char(' '),
                    modifiers: bmux_keyboard::Modifiers::NONE
                }
            ),
            Resolved::Action(Action::MarkToggle)
        );
    }

    #[test]
    fn configuration_rebinds_and_unbinds() {
        let config: BTreeMap<String, BTreeMap<String, String>> = toml::from_str(
            r#"
            [assets]
            x = "materialize"
            v = ""
            [global]
            "ctrl+w m" = "bdag.global.pane-maximize"
            "#,
        )
        .unwrap();
        let mut keymap = Keymap::new(&config).unwrap();
        let list = [Scope::Assets, Scope::Navigation, Scope::Global];
        assert_eq!(
            keymap.feed(&list, stroke("x")),
            Resolved::Action(Action::Materialize)
        );
        assert_eq!(
            keymap.feed(&list, stroke("m")),
            Resolved::Unbound,
            "replaced"
        );
        assert_eq!(
            keymap.feed(&list, stroke("v")),
            Resolved::Unbound,
            "unbound"
        );
        assert_eq!(keymap.key(Action::Materialize).as_deref(), Some("x"));
        let _ = keymap.feed(&list, stroke("ctrl+w"));
        assert_eq!(
            keymap.feed(&list, stroke("m")),
            Resolved::Action(Action::PaneMaximize)
        );
    }

    #[test]
    fn configuration_errors_name_the_problem() {
        let bad = |text: &str| {
            let config: BTreeMap<String, BTreeMap<String, String>> = toml::from_str(text).unwrap();
            Keymap::new(&config).unwrap_err().0
        };
        assert!(bad("[nope]\nx = \"materialize\"").contains("no such scope"));
        assert!(bad("[assets]\nx = \"fly\"").contains("no such action"));
    }

    #[test]
    fn uppercase_letters_in_configuration_mean_shift() {
        assert_eq!(spelling("G"), "shift+g");
        assert_eq!(spelling("ctrl+w G"), "ctrl+w shift+g");
        assert_eq!(spelling("g g"), "g g");
        let config: BTreeMap<String, BTreeMap<String, String>> =
            toml::from_str("[assets]\nV = \"\"\n").unwrap();
        let mut keymap = Keymap::new(&config).unwrap();
        let list = [Scope::Assets, Scope::Navigation, Scope::Global];
        assert_eq!(keymap.feed(&list, stroke("shift+v")), Resolved::Unbound);
        assert_eq!(
            keymap.feed(&list, stroke("v")),
            Resolved::Action(Action::AssetEvents)
        );
    }

    #[test]
    fn keys_display_compactly() {
        assert_eq!(display_key("shift+g"), "G");
        assert_eq!(display_key("ctrl+w o"), "^W o");
        assert_eq!(display_key("escape"), "esc");
    }
}
