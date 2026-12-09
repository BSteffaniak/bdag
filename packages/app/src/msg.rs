//! Runtime messages: results of background work, ticks, and assistant events.

use bdag_assistant_models::{AppAction, AssistantEvent};
use bdag_client::AssetDetail;
use bdag_client::models::{
    AssetKey, AssetLatestInfo, AssetNode, Backfill, CapturedLogs, Instigator, LocationStatus,
    LogsPage, PartitionStatus, RunDetail, RunSummary, Tick,
};
use tokio::sync::oneshot;

/// The assistant's reply channel for a write it requested.
pub type Reply = oneshot::Sender<Result<serde_json::Value, String>>;

/// A message delivered to the program.
#[derive(Debug)]
pub enum Msg {
    /// Kick off initial loads.
    Start,
    /// Animation / housekeeping tick.
    Tick,
    /// The appearance watcher has a new appearance.
    Appearance,
    /// Terminal input failed.
    InputError(std::io::Error),
    /// The server version.
    Version(Result<String, String>),
    /// Code locations.
    Locations(Result<Vec<LocationStatus>, String>),
    /// The asset graph.
    Graph(Result<Vec<AssetNode>, String>),
    /// A background graph layout for these asset indices.
    GraphLayout(
        crate::graph_view::LayoutKey,
        std::sync::Arc<bdag_graph::Layout>,
    ),
    /// Every asset's table name and columns.
    Schemas(Result<std::collections::BTreeMap<AssetKey, bdag_client::models::AssetSchema>, String>),
    /// The runs that touched an asset.
    AssetRuns(AssetKey, Result<Vec<RunSummary>, String>),
    /// Latest status for some assets.
    Latest(Vec<AssetKey>, Result<Vec<AssetLatestInfo>, String>),
    /// One asset's stats and events.
    AssetDetail(AssetKey, Result<AssetDetail, String>),
    /// One asset's partitions.
    AssetPartitions(AssetKey, Result<Vec<PartitionStatus>, String>),
    /// An asset's automation condition evaluations.
    ConditionEvaluations(
        AssetKey,
        Result<Vec<bdag_client::models::ConditionEvaluation>, String>,
    ),
    /// The runs list.
    Runs(Result<Vec<RunSummary>, String>),
    /// A run's detail (preview or page).
    RunDetail(String, Result<RunDetail, String>),
    /// The run before this one (same job and target), to compare with.
    PreviousRun(String, Result<Option<RunDetail>, String>),
    /// The launch dialog's partition data (request id).
    PartitionSpaces(
        u64,
        Result<Vec<bdag_client::models::partition_pick::PartitionSpace>, String>,
    ),
    /// A page of a run's log.
    RunLogs(String, Result<LogsPage, String>),
    /// The live log stream of a run ended (polling takes over).
    RunLiveEnded(String),
    /// A code location changed state.
    LocationChanged(bdag_client::LocationEvent),
    /// The code location stream ended.
    LocationsLiveEnded,
    /// The config files changed and were loaded again.
    ConfigReloaded(Result<bdag_config::Loaded, String>),
    /// Captured output for (run, step).
    Compute(String, String, Result<CapturedLogs, String>),
    /// Sensors and schedules.
    Instigators(Result<Vec<Instigator>, String>),
    /// More ticks for one instigator (`location/name`).
    Ticks(String, Result<Vec<Tick>, String>),
    /// Backfills.
    Backfills(Result<Vec<Backfill>, String>),
    /// Every job.
    Jobs(Result<Vec<bdag_client::models::JobInfo>, String>),
    /// The instance's daemons, queue and pools.
    Instance(Result<bdag_client::models::InstanceInfo, String>),
    /// A write finished: `Ok(id or message)`.
    ActionDone {
        /// What ran.
        action: AppAction,
        /// Outcome.
        result: Result<String, String>,
        /// The assistant calls that asked.
        replies: Vec<Reply>,
    },
    /// Something from the assistant.
    Assistant(AssistantEvent),
    /// Attaching to Bcode finished.
    #[cfg(feature = "assistant")]
    AssistantAttached(Result<bdag_assistant::Assistant, String>),
}
