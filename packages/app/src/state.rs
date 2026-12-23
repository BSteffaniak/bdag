//! Application state. Pure data: no terminal access, no I/O.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

pub use bdag_assistant_models::{AppAction, Screen, Target};
use bdag_client::feeds::Attention;
use bdag_client::models::{
    AssetKey, AssetLatestInfo, AssetStatus, Backfill, CapturedLogs, Instigator, LocationStatus,
    LogLevel, PartitionStatus, RunDetail, RunEvent, RunStatus, RunSummary, Tick,
};
use bdag_client::{AssetDetail, Client};
use bdag_config::{Config, EnvProfile};
use bdag_graph::{AssetGraph, Direction};
use bdag_theme::{Theme, Tone};
use bmux_tui::geometry::Rect;
use bmux_tui_components::uniform_list::UniformListState;
use bmux_tui_runtime::RuntimeHandle;
use tokio::sync::oneshot;

use crate::field::TextField;
use crate::msg::Msg;

/// A late-bound handle to the runtime, for background producers.
pub type Hub = Arc<OnceLock<RuntimeHandle<Msg>>>;

/// Tabs in display order.
pub const TABS: [Screen; 5] = [
    Screen::Assets,
    Screen::Runs,
    Screen::Automation,
    Screen::Backfills,
    Screen::Locations,
];

/// Display label of a tab.
#[must_use]
pub const fn tab_label(screen: Screen) -> &'static str {
    match screen {
        Screen::Assets => "Assets",
        Screen::Runs => "Runs",
        Screen::Automation => "Automation",
        Screen::Backfills => "Backfills",
        Screen::Locations => "Locations",
    }
}

/// Glyph of a tab.
#[must_use]
pub const fn tab_icon(screen: Screen) -> &'static str {
    match screen {
        Screen::Assets => "◇",
        Screen::Runs => "▶",
        Screen::Automation => "⟳",
        Screen::Backfills => "▤",
        Screen::Locations => "⌂",
    }
}

/// Which pane has the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The assets tab's location/group sidebar.
    Sidebar,
    /// The main list.
    List,
    /// The detail pane (or run page).
    Detail,
    /// The assistant panel.
    Assistant,
}

/// Something fetched from the server.
#[derive(Debug)]
pub struct Loadable<T> {
    /// The latest data.
    pub data: Option<T>,
    /// A request is in flight.
    pub loading: bool,
    /// The last error.
    pub error: Option<String>,
    /// When the data arrived.
    pub fetched: Option<Instant>,
}

impl<T> Default for Loadable<T> {
    fn default() -> Self {
        Self {
            data: None,
            loading: false,
            error: None,
            fetched: None,
        }
    }
}

impl<T> Loadable<T> {
    /// Mark a request as started.
    pub const fn start(&mut self) {
        self.loading = true;
    }

    /// Store a result.
    pub fn finish(&mut self, result: Result<T, String>) {
        self.loading = false;
        match result {
            Ok(data) => {
                self.data = Some(data);
                self.error = None;
                self.fetched = Some(Instant::now());
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Seconds since the data arrived.
    #[must_use]
    pub fn age_secs(&self) -> Option<u64> {
        self.fetched.map(|t| t.elapsed().as_secs())
    }
}

/// The asset browser's scope (sidebar choice).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Every asset.
    All,
    /// One code location.
    Location(String),
    /// One group in a location.
    Group {
        /// Code location.
        location: String,
        /// Group.
        name: String,
    },
}

/// Asset detail tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetTab {
    /// Definition and status.
    Overview,
    /// Upstream/downstream tree.
    Lineage,
    /// Partition grid.
    Partitions,
    /// Runs that materialized it (or failed to), and active ones.
    Runs,
    /// Materializations and observations.
    Events,
    /// Automation condition evaluations.
    Automation,
}

impl AssetTab {
    /// Every tab in order.
    pub const ALL: [Self; 6] = [
        Self::Overview,
        Self::Lineage,
        Self::Partitions,
        Self::Runs,
        Self::Events,
        Self::Automation,
    ];

    /// Label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Lineage => "Lineage",
            Self::Partitions => "Partitions",
            Self::Runs => "Runs",
            Self::Events => "Events",
            Self::Automation => "Automation",
        }
    }

    /// A shorter label, for narrow panes.
    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Overview => "Info",
            Self::Lineage => "Lineage",
            Self::Partitions => "Parts",
            Self::Runs => "Runs",
            Self::Events => "Events",
            Self::Automation => "Auto",
        }
    }
}

/// How the assets tab shows the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AssetView {
    /// A list with a detail pane.
    #[default]
    List,
    /// The zoomable lineage graph.
    Graph,
}

/// One row of the lineage tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineageRow {
    /// Depth (1 = direct neighbor; 0 = section header or the asset itself).
    pub depth: usize,
    /// The asset (None for section headers).
    pub key: Option<AssetKey>,
    /// Direction of this branch.
    pub direction: Direction,
    /// Has further neighbors in this direction.
    pub has_children: bool,
    /// Expanded.
    pub expanded: bool,
    /// Header text for section rows.
    pub label: Option<String>,
}

/// The assets tab.
#[derive(Debug)]
pub struct AssetsState {
    /// Selection filter.
    pub filter: TextField,
    /// Typing into the filter.
    pub filter_editing: bool,
    /// Sidebar scope.
    pub scope: Scope,
    /// Sidebar list state.
    pub sidebar: UniformListState,
    /// Indices into the graph matching scope + filter.
    pub visible: Vec<usize>,
    /// List state.
    pub rows: UniformListState,
    /// Detail tab.
    pub tab: AssetTab,
    /// The asset the detail pane shows.
    pub detail_key: Option<AssetKey>,
    /// Its stats and events.
    pub detail: Loadable<AssetDetail>,
    /// Its partitions.
    pub partitions: Loadable<Vec<PartitionStatus>>,
    /// Partition grid cursor.
    pub partition_cursor: usize,
    /// Partition grid columns (layout write-back).
    pub partition_cols: usize,
    /// Expanded lineage branches.
    pub lineage_expanded: BTreeSet<(Direction, AssetKey)>,
    /// Lineage cursor.
    pub lineage_cursor: usize,
    /// Events cursor.
    pub events_cursor: usize,
    /// The runs that touched it, newest first.
    pub asset_runs: Loadable<Vec<RunSummary>>,
    /// The run highlighted there.
    pub asset_runs_cursor: usize,
    /// Its automation condition evaluations, newest first.
    pub evaluations: Loadable<Vec<bdag_client::models::ConditionEvaluation>>,
    /// The evaluation shown.
    pub evaluation_cursor: usize,
    /// Rows the detail pane can show (layout write-back).
    pub detail_rows: usize,
    /// List or graph.
    pub view: AssetView,
    /// Assets in the multi-selection (graph indices), apart from the cursor.
    pub marked: BTreeSet<usize>,
    /// Where range selections start (graph index): the last asset toggled
    /// or clicked.
    pub anchor: Option<usize>,
    /// A ctrl+drag over list rows: the row it started on.
    pub list_drag: Option<usize>,
    /// The graph canvas.
    pub graph: crate::graph_view::GraphView,
}

impl Default for AssetsState {
    fn default() -> Self {
        Self {
            filter: TextField::new(r#"key:"*orders*"  group:x  +key:y  status:failed"#),
            filter_editing: false,
            scope: Scope::All,
            sidebar: UniformListState::default(),
            visible: Vec::new(),
            rows: UniformListState::default(),
            tab: AssetTab::Overview,
            detail_key: None,
            detail: Loadable::default(),
            partitions: Loadable::default(),
            partition_cursor: 0,
            partition_cols: 1,
            lineage_expanded: BTreeSet::new(),
            lineage_cursor: 0,
            events_cursor: 0,
            asset_runs: Loadable::default(),
            asset_runs_cursor: 0,
            evaluations: Loadable::default(),
            evaluation_cursor: 0,
            detail_rows: 10,
            view: AssetView::List,
            marked: BTreeSet::new(),
            anchor: None,
            list_drag: None,
            graph: crate::graph_view::GraphView::default(),
        }
    }
}

/// Which part of the run page has the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunPane {
    /// Step list.
    Steps,
    /// Event log.
    Logs,
}

/// Captured output stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    /// stdout.
    Stdout,
    /// stderr.
    Stderr,
}

/// A run opened full-screen.
#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)] // independent toggles of one view
pub struct RunPage {
    /// Run id.
    pub run_id: String,
    /// Run with step stats.
    pub detail: Loadable<RunDetail>,
    /// Events so far.
    pub events: Vec<RunEvent>,
    /// A log page is in flight.
    pub logs_loading: bool,
    /// Log error.
    pub logs_error: Option<String>,
    /// Keep the view at the bottom as events arrive.
    pub follow: bool,
    /// Minimum level shown.
    pub level: LogLevel,
    /// Only failures.
    pub errors_only: bool,
    /// Search text.
    pub search: TextField,
    /// Typing into search.
    pub search_editing: bool,
    /// Selected step (filters the log).
    pub step: Option<String>,
    /// Step list cursor (0 = all steps).
    pub step_cursor: usize,
    /// Log line cursor (index into the filtered list).
    pub log_cursor: usize,
    /// Log rows visible (layout write-back).
    pub log_rows: usize,
    /// Events whose error stack is expanded (indices into `events`).
    pub expanded: BTreeSet<usize>,
    /// Captured stdout/stderr for the selected step.
    pub compute: Option<(String, Loadable<CapturedLogs>)>,
    /// Which stream the compute view shows.
    pub stream: Stream,
    /// Compute log scroll (lines from the bottom).
    pub compute_scroll: usize,
    /// The filtered rows, extended as events arrive (big logs filter once).
    filter_cache: std::cell::RefCell<FilterCache>,
}

/// What the log is filtered by.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FilterKey {
    level: LogLevel,
    errors_only: bool,
    step: Option<String>,
    search: String,
}

/// Filtered rows for one [`FilterKey`], covering `events[..seen]`.
#[derive(Debug, Default)]
struct FilterCache {
    key: Option<FilterKey>,
    seen: usize,
    rows: std::sync::Arc<Vec<usize>>,
}

impl FilterKey {
    fn passes(&self, e: &RunEvent) -> bool {
        (e.level >= self.level || e.is_failure())
            && (!self.errors_only || e.is_failure())
            && self
                .step
                .as_ref()
                .is_none_or(|s| e.step_key.as_deref() == Some(s.as_str()))
            && (self.search.is_empty()
                || e.message.to_ascii_lowercase().contains(&self.search)
                || e.step_key
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_lowercase().contains(&self.search)))
    }
}

impl RunPage {
    /// A page for `run_id` (nothing loaded yet).
    #[must_use]
    pub fn new(run_id: String) -> Self {
        Self {
            run_id,
            detail: Loadable::default(),
            events: Vec::new(),
            logs_loading: false,
            logs_error: None,
            follow: true,
            level: LogLevel::Debug,
            errors_only: false,
            search: TextField::new("search the log"),
            search_editing: false,
            step: None,
            step_cursor: 0,
            log_cursor: 0,
            log_rows: 20,
            expanded: BTreeSet::new(),
            compute: None,
            stream: Stream::Stderr,
            compute_scroll: 0,
            filter_cache: std::cell::RefCell::default(),
        }
    }

    /// Indices of events passing the filters.
    #[must_use]
    ///
    /// Cached: while the filters stay the same, only events that arrived
    /// since the last call are checked.
    pub fn filtered(&self) -> std::sync::Arc<Vec<usize>> {
        let key = FilterKey {
            level: self.level,
            errors_only: self.errors_only,
            step: self.step.clone(),
            search: self.search.value().to_ascii_lowercase(),
        };
        let mut cache = self.filter_cache.borrow_mut();
        if cache.key.as_ref() != Some(&key) || cache.seen > self.events.len() {
            *cache = FilterCache {
                key: Some(key.clone()),
                seen: 0,
                rows: std::sync::Arc::default(),
            };
        }
        let start = cache.seen;
        if start < self.events.len() {
            let fresh: Vec<usize> = self.events[start..]
                .iter()
                .enumerate()
                .filter(|(_, e)| key.passes(e))
                .map(|(i, _)| start + i)
                .collect();
            std::sync::Arc::make_mut(&mut cache.rows).extend(fresh);
            cache.seen = self.events.len();
        }
        std::sync::Arc::clone(&cache.rows)
    }

    /// The next (or previous) error in the filtered log: a failure event
    /// or an error-level message. From the cursor, or while following
    /// (no cursor), from the top going forward and the end going back.
    #[must_use]
    pub fn next_error(&self, forward: bool) -> Option<usize> {
        let rows = self.filtered();
        let is_error = |row: &usize| {
            let e = &self.events[rows[*row]];
            e.is_failure() || e.level >= LogLevel::Error
        };
        match (forward, self.follow) {
            (true, true) => (0..rows.len()).find(is_error),
            (true, false) => (self.log_cursor + 1..rows.len()).find(is_error),
            (false, true) => (0..rows.len()).rev().find(is_error),
            (false, false) => (0..self.log_cursor.min(rows.len())).rev().find(is_error),
        }
    }

    /// The run's status, when loaded.
    #[must_use]
    pub fn status(&self) -> Option<RunStatus> {
        self.detail.data.as_ref().map(|d| d.summary.status)
    }

    /// The compute-log file key for a step: from `LogsCapturedEvent`s,
    /// else the step key itself.
    #[must_use]
    pub fn file_key_for(&self, step: &str) -> String {
        self.events
            .iter()
            .find(|e| {
                e.file_key.is_some()
                    && e.step_keys
                        .as_ref()
                        .is_some_and(|keys| keys.iter().any(|k| k == step))
            })
            .and_then(|e| e.file_key.clone())
            .unwrap_or_else(|| step.to_owned())
    }
}

/// The runs tab.
#[derive(Debug)]
pub struct RunsState {
    /// Runs, newest first.
    pub list: Loadable<Vec<RunSummary>>,
    /// Filter: statuses and/or `job:x`, `tag:k=v`, free text.
    pub filter: TextField,
    /// Typing into the filter.
    pub filter_editing: bool,
    /// List state.
    pub rows: UniformListState,
    /// The selected run's detail (preview pane).
    pub preview: Option<(String, Loadable<RunDetail>)>,
    /// A run opened full-screen.
    pub page: Option<RunPage>,
}

impl Default for RunsState {
    fn default() -> Self {
        Self {
            list: Loadable::default(),
            filter: TextField::new("failure  running  job:name  tag:dagster/partition=AR"),
            filter_editing: false,
            rows: UniformListState::default(),
            preview: None,
            page: None,
        }
    }
}

/// The automation tab.
#[derive(Debug)]
pub struct AutomationState {
    /// Sensors and schedules.
    pub list: Loadable<Vec<Instigator>>,
    /// Name filter.
    pub filter: TextField,
    /// Typing into the filter.
    pub filter_editing: bool,
    /// List state.
    pub rows: UniformListState,
    /// More ticks per instigator (`location/name`).
    pub ticks: BTreeMap<String, Loadable<Vec<Tick>>>,
    /// Tick cursor in the detail pane.
    pub tick_cursor: usize,
}

impl Default for AutomationState {
    fn default() -> Self {
        Self {
            list: Loadable::default(),
            filter: TextField::new("name, on, off, sensor, schedule, failing"),
            filter_editing: false,
            rows: UniformListState::default(),
            ticks: BTreeMap::new(),
            tick_cursor: 0,
        }
    }
}

/// The backfills tab.
#[derive(Debug, Default)]
pub struct BackfillsState {
    /// Backfills, newest first.
    pub list: Loadable<Vec<Backfill>>,
    /// List state.
    pub rows: UniformListState,
}

/// The locations tab.
#[derive(Debug, Default)]
pub struct LocationsState {
    /// List state.
    pub rows: UniformListState,
}

/// A palette entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteItem {
    /// What it opens.
    pub target: PaletteTarget,
    /// Main text.
    pub label: String,
    /// Dim text after the label.
    pub hint: String,
    /// The key bound to the same action (commands).
    pub key: Option<String>,
}

impl PaletteItem {
    /// A navigation entry.
    #[must_use]
    pub const fn open(target: PaletteTarget, label: String, hint: String) -> Self {
        Self {
            target,
            label,
            hint,
            key: None,
        }
    }
}

/// What a palette entry does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteTarget {
    /// Run an action.
    Command(crate::keymap::Action),
    /// Navigate.
    Open(Target),
    /// Switch environment.
    Env(String),
    /// Go to an asset on screen (graph index).
    Find(usize),
    /// Launch a job (asks for its config first).
    LaunchJob {
        /// The job.
        job: String,
        /// Its code location.
        location: String,
    },
    /// Use an assistant model (`None`: Bcode's default).
    Model(Option<usize>),
    /// Open a saved assistant conversation (session id).
    Conversation(String),
    /// Start a new assistant conversation.
    NewConversation,
    /// Apply a saved filter.
    Favorite {
        /// Which filter.
        screen: bdag_config::FilterScreen,
        /// Its label.
        label: String,
    },
}

/// What a palette lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteMode {
    /// Commands and everything to jump to.
    Commands,
    /// The assets on screen, to go to one.
    Find,
    /// The assistant's models.
    Models,
    /// The assistant's saved conversations.
    Conversations,
}

/// What a one-line prompt's answer is for (each leads to a confirmed write).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptFor {
    /// Launch a job: empty for its default config, a preset name, or
    /// `@file.yaml`.
    LaunchJob {
        /// The job.
        job: String,
        /// Its code location.
        location: String,
    },
    /// Set a sensor's cursor (empty clears it).
    SensorCursor {
        /// The sensor.
        name: String,
        /// Its code location.
        location: String,
    },
}

/// A write waiting for confirmation.
#[derive(Debug)]
pub struct Confirm {
    /// The action.
    pub action: AppAction,
    /// Title.
    pub title: String,
    /// What will happen.
    pub lines: Vec<String>,
    /// Typed confirmation for protected envs.
    pub typed: Option<TextField>,
    /// Assistant calls waiting for the outcome (several when their
    /// launches were merged into one confirmation).
    pub replies: Vec<oneshot::Sender<Result<serde_json::Value, String>>>,
    /// Running.
    pub busy: bool,
}

/// A modal overlay.
#[derive(Debug)]
pub enum Modal {
    /// Every command and key.
    Help {
        /// Scroll offset.
        scroll: usize,
    },
    /// Jump anywhere, or pick from one kind of thing.
    Palette {
        /// What it lists.
        mode: PaletteMode,
        /// Query.
        query: TextField,
        /// Matching items.
        items: Vec<PaletteItem>,
        /// Selection.
        rows: UniformListState,
    },
    /// Pick an environment.
    Env {
        /// Selection.
        rows: UniformListState,
    },
    /// Confirm a write.
    Confirm(Confirm),
    /// The appearance picker.
    Appearance(Box<crate::appearance::Picker>),
    /// The partition to materialize a selection of partitioned assets at.
    Prompt {
        /// The answer.
        field: TextField,
        /// What it is for.
        purpose: PromptFor,
    },
    /// Panes of this screen: reopen closed ones, reset the layout.
    Layout {
        /// Selection.
        rows: UniformListState,
    },
    /// What can be done with the thing under the pointer (right click).
    Context(crate::context::ContextMenu),
    /// The saved filters of a screen.
    Favorites(crate::favorites_ui::Panel),
    /// Editing one saved filter.
    FilterEditor(Box<crate::favorites_ui::Editor>),
    /// Materialize or backfill: partitions, tags, config, preview.
    Launch(Box<crate::launch::Launch>),
    /// A scrollable text (stack traces, run config, tick errors).
    Text {
        /// Title.
        title: String,
        /// Lines.
        lines: Vec<String>,
        /// Scroll offset.
        scroll: usize,
    },
}

/// A list the mouse can pick rows from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    /// Assets sidebar (locations and groups).
    Sidebar,
    /// Assets list.
    Assets,
    /// Asset lineage tree.
    Lineage,
    /// Asset events.
    Events,
    /// An asset's runs.
    AssetRuns,
    /// Automation condition evaluations.
    Evaluations,
    /// Asset partition grid (cells).
    Partitions,
    /// Runs list.
    Runs,
    /// Run page steps (row 0 is "all steps").
    RunSteps,
    /// Run page log lines.
    RunLogs,
    /// Sensors and schedules.
    Instigators,
    /// An instigator's ticks.
    Ticks,
    /// Backfills.
    Backfills,
    /// Code locations.
    Locations,
    /// Palette results.
    Palette,
    /// Environment picker.
    Envs,
    /// Appearance picker rows.
    Appearance,
    /// Appearance picker contrast rows (item = index in `ContrastRow::ALL`).
    Contrast,
    /// The layout menu.
    Layout,
    /// A context menu.
    Context,
}

/// Rows of a list as drawn: row `i` of `rect` is item `first + i`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListRegion {
    /// Which list.
    pub kind: ListKind,
    /// Its rows.
    pub rect: Rect,
    /// The item in the top row.
    pub first: usize,
    /// Items in the list.
    pub len: usize,
}

/// What the last frame drew where, for mouse routing (layout write-back).
#[derive(Debug, Default, Clone)]
pub struct Regions {
    /// Top-level tabs.
    pub tabs: Vec<(Screen, Rect)>,
    /// Buttons that run an action (key hints, header buttons, confirm).
    pub keys: Vec<(crate::keymap::Action, Rect)>,
    /// Focusable panes.
    pub panes: Vec<(Focus, Rect)>,
    /// Lists with one item per row.
    pub lists: Vec<ListRegion>,
    /// Items drawn at arbitrary rectangles (partition cells).
    pub cells: Vec<(ListKind, usize, Rect)>,
    /// The asset detail's tabs.
    pub asset_tabs: Vec<(AssetTab, Rect)>,
    /// The open modal's frame (a press outside closes it).
    pub modal: Option<Rect>,
    /// Pane titles, as each pane's body painted them (the panes component
    /// draws them on the title rows).
    pub pane_titles: Vec<(crate::panes::PaneId, bmux_tui::text::Line)>,
    /// Jobs listed in a location's detail (a click launches one).
    pub jobs: Vec<(String, String, Rect)>,
    /// The text box with the keyboard (a click moves its cursor).
    pub field: Option<FieldRegion>,
    /// The saved filters panel and editor.
    pub favorites: Vec<(crate::favorites_ui::Hit, Rect)>,
    /// The filter helper (clicks there keep the filter typing).
    pub filter_help: Option<Rect>,
    /// Its suggestions.
    pub suggestions: Vec<(usize, Rect)>,
    /// Assistant reasoning blocks' fold rows (transcript item index).
    pub reasoning: Vec<(usize, Rect)>,
    /// The launch dialog's clickable parts.
    pub launch: Vec<(crate::launch::Hit, Rect)>,
}

/// Where a text box's text was drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldRegion {
    /// The first cell of the text.
    pub x: u16,
    /// Its row.
    pub y: u16,
    /// Cells it may take.
    pub width: u16,
    /// Cells of text before the cursor bar (`None`: no bar drawn).
    pub bar: Option<u16>,
}

/// A transient message.
#[derive(Debug, Clone)]
pub struct Toast {
    /// Tone.
    pub tone: Tone,
    /// Text.
    pub text: String,
    /// Tick at which it disappears.
    pub expires_at: u64,
}

/// What the TUI was started with.
#[derive(Debug, Clone)]
pub struct Launch {
    /// Merged config.
    pub config: Config,
    /// Env name.
    pub env_name: String,
    /// Env profile.
    pub env: EnvProfile,
    /// Open this target (from `bdag open <url>`).
    pub open: Option<Target>,
    /// Selection filter to apply on start (from a link).
    pub filter: Option<(Screen, String)>,
    /// An installed Bcode named on the command line.
    pub bcode: Option<String>,
    /// Config warnings to show once.
    pub warnings: Vec<String>,
    /// bcode's appearance for bdag (`None`: bdag's default theme).
    pub appearance: Option<crate::appearance::Appearance>,
    /// Saved window state (`None`: defaults, not saved).
    pub panes: Option<crate::panes::Panes>,
    /// Where the config came from, to reload it when it changes (`None`:
    /// not watched).
    pub config_source: Option<bdag_config::LoadOptions>,
}

/// The feeds of an environment, subscribed to as they are first needed and
/// dropped with it.
#[derive(Debug, Default)]
pub struct Feeds {
    /// Code locations.
    pub locations: Option<Attention>,
    /// The runs list, and the filter it is of.
    pub runs: Option<(String, Attention)>,
    /// The instance.
    pub instance: Option<Attention>,
    /// Sensors and schedules.
    pub instigators: Option<Attention>,
    /// Backfills.
    pub backfills: Option<Attention>,
    /// Assets.
    pub assets: Option<Attention>,
    /// The open run.
    pub run: Option<Attention>,
    /// The captured output shown.
    pub output: Option<Attention>,
}

/// The whole application.
#[derive(Debug)]
pub struct App {
    /// What is being listened to.
    pub feeds: Feeds,
    /// Config.
    pub config: Config,
    /// Env name.
    pub env_name: String,
    /// Env profile.
    pub env: EnvProfile,
    /// The client for the env.
    pub client: Option<Client>,
    /// Client setup error.
    pub client_error: Option<String>,
    /// Colors.
    pub theme: Theme,
    /// The instance: daemons, the run queue, concurrency pools.
    pub instance: Loadable<bdag_client::models::InstanceInfo>,
    /// Every job that can be launched.
    pub jobs: Loadable<Vec<bdag_client::models::JobInfo>>,
    /// How the terminal shows frames (colors, glyphs).
    pub output: crate::output::Output,
    /// Where the config came from (watched for changes).
    pub config_source: Option<bdag_config::LoadOptions>,
    /// Runs to announce when they finish (launched here, or opened while
    /// active): run id → seen active.
    pub watched: BTreeMap<String, bool>,
    /// Active tab.
    pub tab: Screen,
    /// Keyboard focus.
    pub focus: Focus,
    /// Animation ticks.
    pub tick: u64,
    /// The terminal window has focus (polling pauses while it does not).
    pub terminal_focused: bool,
    /// The server was unreachable at the last check, and the tick of the
    /// next retry.
    pub offline: Option<u64>,
    /// Server version.
    pub version: Loadable<String>,
    /// Code locations.
    pub locations: Loadable<Vec<LocationStatus>>,
    /// The asset graph.
    pub graph: Loadable<Arc<AssetGraph>>,
    /// Latest status per asset.
    pub latest: BTreeMap<AssetKey, AssetLatestInfo>,
    /// When latest status was requested per asset.
    pub latest_requested: BTreeMap<AssetKey, Instant>,
    /// A latest-status request is in flight.
    pub latest_loading: bool,
    /// Table names and columns, fetched when a filter first needs them
    /// (`column:`, `table_name:`); dropped with the graph.
    pub schemas: Option<Arc<BTreeMap<AssetKey, bdag_client::models::AssetSchema>>>,
    /// A schema request is in flight.
    pub schemas_loading: bool,
    /// Suggestions for the filter being typed.
    pub filter_help: crate::suggest::Help,
    /// The highlighted suggestion.
    pub filter_pick: usize,
    /// Asset filters used lately, newest first.
    pub recent_asset_filters: Vec<String>,
    /// Runs filters used lately, newest first.
    pub recent_run_filters: Vec<String>,
    /// Filters saved from the app (every environment's).
    pub saved_filters: Vec<crate::saved_filters::StoredFilter>,
    /// Assets tab.
    pub assets: AssetsState,
    /// Runs tab.
    pub runs: RunsState,
    /// Automation tab.
    pub automation: AutomationState,
    /// Backfills tab.
    pub backfills: BackfillsState,
    /// Locations tab.
    pub locations_view: LocationsState,
    /// Open modal.
    pub modal: Option<Modal>,
    /// Toasts, oldest first.
    pub toasts: VecDeque<Toast>,
    /// Back stack.
    pub back: Vec<Target>,
    /// Forward stack.
    pub forward: Vec<Target>,
    /// List rows visible (layout write-back).
    pub viewport_rows: usize,
    /// Sidebar rows visible (layout write-back).
    pub sidebar_rows: usize,
    /// Late-bound runtime handle.
    pub hub: Hub,
    /// Start-up target.
    pub pending_open: Option<Target>,
    /// The session as last written (saved again only when it changes).
    pub saved_session: Option<crate::session::Session>,
    /// Launch dialog loads started (to ignore stale answers).
    pub launch_requests: u64,
    /// What the user did this session, newest first (epoch seconds, what),
    /// for the assistant.
    pub activity: VecDeque<(f64, String)>,
    /// The launch dialog while its write is being confirmed.
    pub launch_stash: Option<Box<crate::launch::Launch>>,
    /// Assistant panel state.
    pub assistant: crate::assistant::Panel,
    /// Launch options (for the assistant).
    pub launch_bcode: Option<String>,
    /// Clickable areas from the last frame.
    pub regions: std::cell::RefCell<Regions>,
    /// The last left click (time and cell), for double clicks.
    pub last_click: Option<(Instant, u16, u16)>,
    /// bcode's appearance for bdag.
    pub appearance: Option<crate::appearance::Appearance>,
    /// Pane layout and window state.
    pub panes: crate::panes::Panes,
    /// Key bindings (defaults under the `[keys]` table).
    pub keymap: crate::keymap::Keymap,
}

impl App {
    /// A new app for `launch` (no network yet; `Msg::Start` connects).
    #[must_use]
    #[allow(clippy::too_many_lines)] // one line per field of the app's state
    pub fn new(launch: Launch) -> Self {
        let theme = launch.appearance.as_ref().map_or_else(
            || {
                launch
                    .config
                    .theme
                    .as_deref()
                    .map_or_else(Theme::default, Theme::by_name)
            },
            crate::appearance::Appearance::theme,
        );
        let (client, client_error) = match Client::for_env(&launch.env) {
            Ok(client) => (Some(client), None),
            Err(e) => (None, Some(e.to_string())),
        };
        let mut app = Self {
            assistant: crate::assistant::Panel::new(&launch.config),
            config: launch.config,
            env_name: launch.env_name,
            env: launch.env,
            client,
            client_error,
            theme,
            instance: Loadable::default(),
            jobs: Loadable::default(),
            output: crate::output::Output::default(),
            config_source: launch.config_source,
            watched: BTreeMap::new(),
            tab: Screen::Assets,
            focus: Focus::List,
            tick: 0,
            terminal_focused: true,
            offline: None,
            version: Loadable::default(),
            locations: Loadable::default(),
            graph: Loadable::default(),
            latest: BTreeMap::new(),
            feeds: Feeds::default(),
            latest_requested: BTreeMap::new(),
            latest_loading: false,
            schemas: None,
            schemas_loading: false,
            filter_help: crate::suggest::Help::default(),
            filter_pick: 0,
            recent_asset_filters: Vec::new(),
            recent_run_filters: Vec::new(),
            saved_filters: Vec::new(),
            assets: AssetsState::default(),
            runs: RunsState::default(),
            automation: AutomationState::default(),
            backfills: BackfillsState::default(),
            locations_view: LocationsState::default(),
            modal: None,
            toasts: VecDeque::new(),
            back: Vec::new(),
            forward: Vec::new(),
            viewport_rows: 20,
            sidebar_rows: 20,
            hub: Arc::new(OnceLock::new()),
            pending_open: launch.open,
            saved_session: None,
            launch_requests: 0,
            activity: VecDeque::new(),
            launch_stash: None,
            launch_bcode: launch.bcode,
            regions: std::cell::RefCell::new(Regions::default()),
            last_click: None,
            appearance: None,
            panes: launch.panes.unwrap_or_default(),
            keymap: crate::keymap::Keymap::default(),
        };
        match crate::keymap::Keymap::new(&app.config.keys) {
            Ok(keymap) => app.keymap = keymap,
            Err(error) => app.toast(
                Tone::Warning,
                format!("Key bindings: {error} (using the defaults)"),
            ),
        }
        // Back where this environment was left (the command line wins).
        if let Some(path) = app.panes.state_file.clone() {
            let file = crate::session::read(&path);
            if launch.filter.is_none()
                && app.pending_open.is_none()
                && let Some(session) = file.sessions.get(&app.env_name)
            {
                app.restore_session(session);
            }
            app.first_run_tip(file.tip_shown);
            app.saved_filters.clone_from(&file.filters);
            app.assistant.remembered = file.assistant.clone();
        }
        if let Some((screen, filter)) = launch.filter {
            app.tab = screen;
            match screen {
                Screen::Assets => app.assets.filter.set(&filter),
                Screen::Runs => app.runs.filter.set(&filter),
                Screen::Automation => app.automation.filter.set(&filter),
                _ => {}
            }
        }
        for warning in launch.warnings {
            app.toast(Tone::Warning, warning);
        }
        if let Some(appearance) = launch.appearance {
            for problem in &appearance.diagnostics {
                app.toast(Tone::Warning, problem.clone());
            }
            app.appearance = Some(appearance);
        }
        app
    }

    /// Show a toast for a few seconds.
    pub fn toast(&mut self, tone: Tone, text: impl Into<String>) {
        let secs = if tone == Tone::Error { 8 } else { 4 };
        self.toasts.push_back(Toast {
            tone,
            text: text.into(),
            expires_at: self.tick + secs * crate::update::TICKS_PER_SEC,
        });
        while self.toasts.len() > 4 {
            self.toasts.pop_front();
        }
    }

    /// The asset graph, when loaded.
    #[must_use]
    pub const fn graph(&self) -> Option<&Arc<AssetGraph>> {
        self.graph.data.as_ref()
    }

    /// The coarse status of an asset from latest info.
    #[must_use]
    pub fn asset_status(&self, key: &AssetKey) -> AssetStatus {
        self.latest
            .get(key)
            .map_or(AssetStatus::Unknown, AssetLatestInfo::status)
    }

    /// Dagster's health rollup for an asset, when known.
    #[must_use]
    pub fn asset_health(&self, key: &AssetKey) -> Option<&bdag_client::models::AssetHealth> {
        self.latest.get(key).and_then(|l| l.health.as_ref())
    }

    /// Which part of the open run page has the keyboard: the steps pane
    /// (list focus) or the log.
    #[must_use]
    pub fn run_pane(&self) -> RunPane {
        if self.focus == Focus::List {
            RunPane::Steps
        } else {
            RunPane::Logs
        }
    }

    /// The selected asset key.
    #[must_use]
    pub fn selected_asset(&self) -> Option<&AssetKey> {
        // The graph can have nothing selected; the list always has a row.
        if self.assets.view == AssetView::Graph && self.assets.graph.deselected {
            return None;
        }
        let graph = self.graph()?;
        let index = *self.assets.visible.get(self.assets.rows.selected)?;
        graph.nodes().get(index).map(|n| &n.asset_key)
    }

    /// Runs passing the filter (indices).
    #[must_use]
    pub fn visible_runs(&self) -> Vec<usize> {
        let Some(runs) = &self.runs.list.data else {
            return Vec::new();
        };
        let words = self.runs_parsed().words;
        runs.iter()
            .enumerate()
            .filter(|(_, r)| {
                words.iter().all(|w| {
                    r.run_id.starts_with(w.as_str())
                        || r.target().to_ascii_lowercase().contains(w.as_str())
                        || r.launched_by().to_ascii_lowercase().contains(w.as_str())
                        || r.partition().is_some_and(|p| p.to_ascii_lowercase() == *w)
                })
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// The selected run.
    #[must_use]
    pub fn selected_run(&self) -> Option<&RunSummary> {
        let visible = self.visible_runs();
        let index = *visible.get(self.runs.rows.selected)?;
        self.runs.list.data.as_ref()?.get(index)
    }

    /// Instigators passing the filter (indices).
    #[must_use]
    pub fn visible_instigators(&self) -> Vec<usize> {
        let Some(all) = &self.automation.list.data else {
            return Vec::new();
        };
        let words: Vec<String> = self
            .automation
            .filter
            .value()
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .collect();
        all.iter()
            .enumerate()
            .filter(|(_, i)| {
                words.iter().all(|w| match w.as_str() {
                    "on" | "running" => i.status == bdag_client::models::InstigationStatus::Running,
                    "off" | "stopped" => {
                        i.status == bdag_client::models::InstigationStatus::Stopped
                    }
                    "sensor" | "sensors" => {
                        i.kind != bdag_client::models::InstigationType::Schedule
                    }
                    "schedule" | "schedules" => {
                        i.kind == bdag_client::models::InstigationType::Schedule
                    }
                    "failing" | "failed" => i
                        .last_tick()
                        .is_some_and(|t| t.status == bdag_client::models::TickStatus::Failure),
                    _ => {
                        i.name.to_ascii_lowercase().contains(w.as_str())
                            || i.address.location.to_ascii_lowercase().contains(w.as_str())
                    }
                })
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// The selected instigator.
    #[must_use]
    pub fn selected_instigator(&self) -> Option<&Instigator> {
        let visible = self.visible_instigators();
        let index = *visible.get(self.automation.rows.selected)?;
        self.automation.list.data.as_ref()?.get(index)
    }

    /// The selected backfill.
    #[must_use]
    pub fn selected_backfill(&self) -> Option<&Backfill> {
        self.backfills
            .list
            .data
            .as_ref()?
            .get(self.backfills.rows.selected)
    }

    /// The selected location.
    #[must_use]
    pub fn selected_location(&self) -> Option<&LocationStatus> {
        self.locations
            .data
            .as_ref()?
            .get(self.locations_view.rows.selected)
    }

    /// Runs queued or in progress (from the loaded list).
    #[must_use]
    pub fn active_runs(&self) -> usize {
        self.runs.list.data.as_ref().map_or(0, |runs| {
            runs.iter().filter(|r| r.status.is_active()).count()
        })
    }

    /// Whether anything is loading (for the header spinner).
    #[must_use]
    pub fn busy(&self) -> bool {
        self.graph.loading
            || self.locations.loading
            || self.version.loading
            || self.runs.list.loading
            || self.automation.list.loading
            || self.backfills.list.loading
            || self.assets.detail.loading
            || self.assets.partitions.loading
            || self.latest_loading
            || self
                .runs
                .page
                .as_ref()
                .is_some_and(|p| p.logs_loading || p.detail.loading)
    }

    /// The current target (for history and the assistant).
    #[must_use]
    pub fn current_target(&self) -> Option<Target> {
        match self.tab {
            Screen::Assets => self
                .selected_asset()
                .map(|k| Target::Asset { key: k.to_slash() }),
            Screen::Runs => self
                .runs
                .page
                .as_ref()
                .map(|p| p.run_id.clone())
                .or_else(|| self.selected_run().map(|r| r.run_id.clone()))
                .map(|run_id| Target::Run { run_id }),
            Screen::Automation => self.selected_instigator().map(|i| Target::Instigator {
                name: i.name.clone(),
                location: Some(i.address.location.clone()),
            }),
            Screen::Backfills => self
                .selected_backfill()
                .map(|b| Target::Backfill { id: b.id.clone() }),
            Screen::Locations => self.selected_location().map(|l| Target::Location {
                name: l.name.clone(),
            }),
        }
    }

    /// Writes are refused in this env.
    #[must_use]
    pub const fn read_only(&self) -> bool {
        self.env.read_only
    }
}
