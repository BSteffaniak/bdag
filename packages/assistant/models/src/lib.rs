#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The contract between the `bdag` TUI (`bdag_app`) and its assistant
//! (`bdag_assistant`).
//!
//! * The assistant's tools ask the app for what only the app knows (what is
//!   on screen, what is selected) and ask it to act (navigate, or run a
//!   write through the app's confirm modal) with [`HostRequest`]s.
//! * The app renders conversations from [`Transcript`]s, a display-friendly
//!   projection of Bcode's session snapshots, so the UI never depends on
//!   Bcode's wire types.

use std::collections::BTreeMap;

use bdag_client_models::AssetKey;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

/// The app's tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Screen {
    /// Asset browser.
    Assets,
    /// Runs.
    Runs,
    /// Sensors and schedules.
    Automation,
    /// Backfills.
    Backfills,
    /// Code locations.
    Locations,
}

/// Something the user can select or navigate to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Target {
    /// An asset.
    Asset {
        /// Slash-joined key.
        key: String,
    },
    /// A run.
    Run {
        /// Run id.
        run_id: String,
    },
    /// A sensor or schedule.
    Instigator {
        /// Name.
        name: String,
        /// Code location (optional when the name is unique).
        #[serde(default)]
        location: Option<String>,
    },
    /// A backfill.
    Backfill {
        /// Backfill id.
        id: String,
    },
    /// A code location.
    Location {
        /// Name.
        name: String,
    },
    /// A tab, optionally with a filter typed into it.
    Screen {
        /// The tab.
        screen: Screen,
        /// Filter text (asset selection on Assets, status/job on Runs…).
        #[serde(default)]
        filter: Option<String>,
    },
}

impl Target {
    /// The asset key, for [`Target::Asset`].
    #[must_use]
    pub fn asset_key(&self) -> Option<AssetKey> {
        match self {
            Self::Asset { key } => Some(AssetKey::parse(key)),
            _ => None,
        }
    }
}

/// What the user is looking at, for the assistant's context and its
/// `read_screen` tool.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenSummary {
    /// Environment name.
    pub env: String,
    /// Whether writes in this env need typed confirmation.
    pub protected: bool,
    /// Whether writes are refused.
    pub read_only: bool,
    /// The active tab.
    pub screen: Option<Screen>,
    /// The tab's filter text.
    pub filter: String,
    /// The selected thing.
    pub selected: Option<Target>,
    /// The detail tab shown for the selection (`lineage`, `logs`, …).
    pub detail: Option<String>,
    /// A few visible rows, one line each (for orientation, not data).
    pub visible: Vec<String>,
    /// Extra facts about the selection (status, error excerpt…), one per line.
    pub facts: Vec<String>,
    /// The multi-selected assets (slash keys, capped; `marked_total` says
    /// how many there are).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marked: Vec<String>,
    /// How many assets are multi-selected.
    #[serde(default)]
    pub marked_total: usize,
    /// What the user did in bdag this session, newest first (`3m ago:
    /// Materialize 3 assets → run abc`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<String>,
}

/// An inclusive partition key range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyRange {
    /// First key.
    pub start: String,
    /// Last key.
    pub end: String,
}

/// A write the assistant asks the app to perform. The app previews it,
/// shows its confirm modal, and runs it through the same code path as its
/// own keys; the user can always decline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum AppAction {
    /// Materialize assets (one partition, or none for unpartitioned assets).
    Materialize {
        /// Slash-joined keys (same code location).
        assets: Vec<String>,
        /// One partition key.
        #[serde(default)]
        partition: Option<String>,
        /// Tags on the run.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        tags: BTreeMap<String, String>,
        /// Run config YAML.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config: Option<String>,
    },
    /// Launch an asset backfill. With `ranges`, every partitioned asset
    /// gets those inclusive key ranges; with `partitions`, the most
    /// upstream partitioned assets get those keys and Dagster derives the
    /// rest; with neither, every partition. Unpartitioned assets run once.
    Backfill {
        /// Slash-joined keys.
        assets: Vec<String>,
        /// Partition keys.
        #[serde(default)]
        partitions: Vec<String>,
        /// Inclusive key ranges (one scheme of time windows).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ranges: Vec<KeyRange>,
        /// Tags on every run.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        tags: BTreeMap<String, String>,
        /// Shown on the Backfills page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        /// Run config YAML.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config: Option<String>,
    },
    /// Several launches, confirmed together (a backfill per partition
    /// scheme). Each runs in turn; batches do not nest.
    Batch {
        /// What the batch does, for the confirmation.
        title: String,
        /// The launches.
        actions: Vec<Self>,
    },
    /// Add a key to a dynamic partitions set.
    AddDynamicPartition {
        /// An asset partitioned by the set (slash key; locates its code
        /// location).
        asset: String,
        /// The dynamic partitions set.
        set: String,
        /// The new key.
        key: String,
    },
    /// Re-execute a run.
    Reexecute {
        /// Run id.
        run_id: String,
        /// Only failed steps (default) or everything.
        #[serde(default)]
        all_steps: bool,
    },
    /// Terminate a run.
    Terminate {
        /// Run id.
        run_id: String,
    },
    /// Re-run a backfill's failed partitions.
    RetryBackfill {
        /// Backfill id.
        id: String,
    },
    /// Cancel a backfill.
    CancelBackfill {
        /// Backfill id.
        id: String,
    },
    /// Start or stop a sensor or schedule.
    SetInstigator {
        /// Name.
        name: String,
        /// Code location (optional when unique).
        #[serde(default)]
        location: Option<String>,
        /// Start (true) or stop (false).
        running: bool,
    },
    /// Reload a code location.
    ReloadLocation {
        /// Name.
        name: String,
    },
    /// Launch a job: with a run config (YAML), a preset, or its default.
    LaunchJob {
        /// The job.
        job: String,
        /// Code location (optional when unique).
        #[serde(default)]
        location: Option<String>,
        /// A preset of the job.
        #[serde(default)]
        preset: Option<String>,
        /// A run config, as YAML.
        #[serde(default)]
        config: Option<String>,
    },
    /// Set a sensor's cursor, or clear it.
    SetSensorCursor {
        /// The sensor.
        name: String,
        /// Code location (optional when unique).
        #[serde(default)]
        location: Option<String>,
        /// The new cursor; `None` clears it.
        #[serde(default)]
        cursor: Option<String>,
    },
}

impl AppAction {
    /// Materialize `assets` at `partition`, with no tags or config.
    #[must_use]
    pub const fn materialize(assets: Vec<String>, partition: Option<String>) -> Self {
        Self::Materialize {
            assets,
            partition,
            tags: BTreeMap::new(),
            config: None,
        }
    }

    /// Backfill `partitions` of `assets` (empty: every partition), with no
    /// ranges, tags, title or config.
    #[must_use]
    pub const fn backfill(assets: Vec<String>, partitions: Vec<String>) -> Self {
        Self::Backfill {
            assets,
            partitions,
            ranges: Vec::new(),
            tags: BTreeMap::new(),
            title: None,
            config: None,
        }
    }
}

/// A question an assistant tool asks the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostQuery {
    /// What is on screen.
    Screen,
    /// Navigate to a target (no confirmation; read-only).
    Open(Target),
    /// Preview a write without doing it: `Ok(description)` or `Err(reason)`.
    Preview(AppAction),
    /// Perform a write after the user confirms in the app.
    Act(AppAction),
    /// Open the launch dialog pre-filled for the user to adjust and launch
    /// (unpartitioned assets go straight to the confirmation).
    Launch(LaunchRequest),
}

/// A materialization or backfill the assistant proposes in the launch
/// dialog.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchRequest {
    /// Slash-joined keys.
    pub assets: Vec<String>,
    /// `all`, `failed`, `missing` or `failed_or_missing` (else a custom
    /// choice of `partitions` and `ranges`).
    #[serde(default)]
    pub preset: Option<String>,
    /// Partition keys (of the first dimension).
    #[serde(default)]
    pub partitions: Vec<String>,
    /// Inclusive key ranges (of the first dimension).
    #[serde(default)]
    pub ranges: Vec<KeyRange>,
    /// Tags on every run.
    #[serde(default)]
    pub tags: BTreeMap<String, String>,
    /// A backfill title.
    #[serde(default)]
    pub title: Option<String>,
    /// Run config YAML.
    #[serde(default)]
    pub config: Option<String>,
    /// Launch a backfill even for one partition.
    #[serde(default)]
    pub force_backfill: bool,
}

/// A [`HostQuery`] with its reply channel. The app always replies, with
/// JSON on success or a message the model can act on.
#[derive(Debug)]
pub struct HostRequest {
    /// The question.
    pub query: HostQuery,
    /// Where to send the answer.
    pub reply: oneshot::Sender<Result<serde_json::Value, String>>,
}

/// One display item of a conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TranscriptItem {
    /// The user's message.
    User {
        /// Text.
        text: String,
    },
    /// The assistant's reply (Markdown).
    Assistant {
        /// Text.
        text: String,
        /// Still streaming.
        streaming: bool,
    },
    /// Model reasoning (shown dimmed, collapsible).
    Reasoning {
        /// Text.
        text: String,
    },
    /// A tool call.
    Tool {
        /// Tool name (`bdag.get_run`, `read`, `bash`…).
        name: String,
        /// `running`, `done`, `error`, `denied`, `waiting`.
        status: String,
        /// One-line summary of the arguments.
        summary: String,
        /// Result excerpt (bounded).
        result: Option<String>,
    },
    /// A permission prompt waiting for the user.
    Permission {
        /// The request id to answer.
        request_id: String,
        /// Tool asking.
        tool: String,
        /// What it wants to do.
        summary: String,
    },
    /// A status note or error.
    Notice {
        /// Text.
        text: String,
        /// Whether it reports an error.
        error: bool,
    },
}

/// A conversation as the panel shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transcript {
    /// Session id.
    pub session_id: String,
    /// Title.
    pub title: Option<String>,
    /// Items, oldest first.
    pub items: Vec<TranscriptItem>,
    /// A turn is running.
    pub turn_active: bool,
    /// Reasoning streaming right now.
    pub thinking: Option<String>,
    /// Model in use.
    pub model: Option<String>,
    /// Pending permission request ids (also present as items).
    pub pending_permissions: Vec<String>,
    /// Cost so far, formatted (`$0.12`), when known.
    pub cost: Option<String>,
    /// Session-level error.
    pub error: Option<String>,
}

/// A saved conversation for the history picker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConversationSummary {
    /// Session id.
    pub session_id: String,
    /// Title.
    pub title: String,
    /// Last update (epoch seconds).
    pub updated: f64,
}

/// A model the user can pick.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelChoice {
    /// Provider id.
    pub provider: String,
    /// Model id.
    pub model: String,
    /// Display label.
    pub label: String,
    /// Reasoning efforts it accepts (`low`, `medium`, `high`, …), if any.
    #[serde(default)]
    pub efforts: Vec<String>,
    /// US dollars per million input tokens, when priced.
    #[serde(default)]
    pub input_usd_per_million: Option<f64>,
    /// US dollars per million output tokens, when priced.
    #[serde(default)]
    pub output_usd_per_million: Option<f64>,
}

impl ModelChoice {
    /// `provider/model`, how a choice is remembered.
    #[must_use]
    pub fn id(&self) -> String {
        if self.provider.is_empty() {
            self.model.clone()
        } else {
            format!("{}/{}", self.provider, self.model)
        }
    }
}

/// What the assistant reports to the app.
#[derive(Debug)]
pub enum AssistantEvent {
    /// Connected to Bcode (installed or embedded); models available.
    Ready {
        /// `installed` or `embedded`, with the version when known.
        runtime: String,
        /// Models to choose from.
        models: Vec<ModelChoice>,
    },
    /// Attaching failed; the panel shows why.
    Unavailable(String),
    /// A conversation changed (full snapshot; replaces the previous one).
    Transcript(Transcript),
    /// Saved conversations.
    Conversations(Vec<ConversationSummary>),
    /// A tool needs the app.
    Host(HostRequest),
    /// Another bdag instance took the conversation.
    ClaimLost(String),
    /// A non-fatal error (submit failed, …).
    Error(String),
}

/// Context the app attaches to each turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnContext {
    /// The screen (stored with the message).
    pub screen: ScreenSummary,
    /// Focused text for this turn only: the visible log excerpt or error
    /// (bounded by the app to a few KiB).
    pub focus: Option<String>,
}
