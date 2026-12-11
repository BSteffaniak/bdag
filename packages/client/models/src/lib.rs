#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Dagster data types for `bdag`.
//!
//! These deserialize straight from the GraphQL responses of the operations
//! in `bdag_client` (field names are the schema's camelCase), so each query
//! selects exactly the fields a type declares. They are also what the TUI
//! and the assistant tools work with.

use std::fmt;

use serde::{Deserialize, Serialize};

/// An asset key: `["silver", "sales", "orders"]`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AssetKey {
    /// Path components.
    pub path: Vec<String>,
}

impl AssetKey {
    /// Build from a slash-separated string (`silver/sales/orders`).
    #[must_use]
    pub fn parse(text: &str) -> Self {
        Self {
            path: text
                .trim()
                .trim_matches('/')
                .split('/')
                .filter(|p| !p.is_empty())
                .map(str::to_owned)
                .collect(),
        }
    }

    /// The last path component.
    #[must_use]
    pub fn name(&self) -> &str {
        self.path.last().map_or("", String::as_str)
    }

    /// Slash-joined form, as the web UI shows it.
    #[must_use]
    pub fn to_slash(&self) -> String {
        self.path.join("/")
    }
}

impl fmt::Display for AssetKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_slash())
    }
}

/// Where a definition lives: code location + repository.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoAddress {
    /// Code location name (`analytics`).
    pub location: String,
    /// Repository name (usually `__repository__`).
    pub repository: String,
}

/// A Python exception from the server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PythonError {
    /// The message.
    pub message: String,
    /// Exception class.
    pub class_name: Option<String>,
    /// Stack frames.
    pub stack: Vec<String>,
    /// Chained causes (`raise … from …` and implicit context).
    pub error_chain: Vec<ErrorChainLink>,
}

impl PythonError {
    /// The message plus every chained cause's message.
    #[must_use]
    pub fn full_message(&self) -> String {
        let mut out = self.message.trim().to_owned();
        for link in &self.error_chain {
            out.push_str("\n  caused by: ");
            out.push_str(link.error.message.trim());
        }
        out
    }
}

/// One link of a [`PythonError`] chain.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ErrorChainLink {
    /// Whether the link was explicit (`raise … from …`).
    pub is_explicit_link: bool,
    /// The cause.
    pub error: ChainedError,
}

/// A chained cause (no further nesting, to keep queries bounded).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChainedError {
    /// The message.
    pub message: String,
    /// Stack frames.
    pub stack: Vec<String>,
}

/// A metadata entry, flattened to a display value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MetadataEntry {
    /// The entry's GraphQL type (`TextMetadataEntry`, …).
    #[serde(rename = "__typename")]
    pub typename: String,
    /// Label.
    pub label: String,
    /// Description.
    pub description: Option<String>,
    /// Text value.
    pub text: Option<String>,
    /// Integer value.
    pub int_value: Option<i64>,
    /// Float value.
    pub float_value: Option<f64>,
    /// Boolean value.
    pub bool_value: Option<bool>,
    /// JSON value.
    pub json_string: Option<String>,
    /// Markdown value.
    pub md_str: Option<String>,
    /// Path value.
    pub path: Option<String>,
    /// URL value.
    pub url: Option<String>,
    /// Timestamp value (seconds).
    pub timestamp: Option<f64>,
}

impl MetadataEntry {
    /// A one-line display value.
    #[must_use]
    pub fn value(&self) -> String {
        if let Some(v) = &self.text {
            return v.clone();
        }
        if let Some(v) = self.int_value {
            return v.to_string();
        }
        if let Some(v) = self.float_value {
            return format!("{v}");
        }
        if let Some(v) = self.bool_value {
            return v.to_string();
        }
        if let Some(v) = self.timestamp {
            return format!("{v:.0}");
        }
        if let Some(v) = [&self.url, &self.path, &self.md_str, &self.json_string]
            .into_iter()
            .flatten()
            .next()
        {
            return v.clone();
        }
        format!("({})", self.typename.trim_end_matches("MetadataEntry"))
    }
}

// ---------------------------------------------------------------------------
// Assets
// ---------------------------------------------------------------------------

/// A partitions definition summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PartitionDefinition {
    /// Human description (`Daily, starting 2024-01-01 UTC.`).
    pub description: String,
    /// `TIME_WINDOW`, `STATIC`, `DYNAMIC`, or `MULTIPARTITIONED`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Dynamic partitions definition name, if dynamic.
    pub name: Option<String>,
}

/// An asset definition from the graph (static facts; no run state).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetNode {
    /// GraphQL node id.
    pub id: String,
    /// The key.
    pub asset_key: AssetKey,
    /// Asset group.
    pub group_name: String,
    /// Description.
    #[serde(default)]
    pub description: Option<String>,
    /// Kinds (`python`, `postgres`, …).
    #[serde(default)]
    pub kinds: Vec<String>,
    /// Op name.
    #[serde(default)]
    pub op_name: Option<String>,
    /// Jobs that include the asset.
    #[serde(default)]
    pub job_names: Vec<String>,
    /// Partitioned.
    #[serde(default)]
    pub is_partitioned: bool,
    /// Can be materialized.
    #[serde(default)]
    pub is_materializable: bool,
    /// Can be observed.
    #[serde(default)]
    pub is_observable: bool,
    /// Upstream keys.
    #[serde(default)]
    pub dependency_keys: Vec<AssetKey>,
    /// Downstream keys.
    #[serde(default)]
    pub depended_by_keys: Vec<AssetKey>,
    /// Partitions definition.
    #[serde(default)]
    pub partition_definition: Option<PartitionDefinition>,
    /// Automation condition label, if any.
    #[serde(default)]
    pub automation_condition: Option<AutomationCondition>,
    /// Owners.
    #[serde(default)]
    pub owners: Vec<Owner>,
    /// Definition tags.
    #[serde(default)]
    pub tags: Vec<Tag>,
    /// How the asset differs from the base deployment, in a branch
    /// deployment (`NEW`, `CODE_VERSION`, `DEPENDENCIES`, …).
    #[serde(default)]
    pub changed_reasons: Vec<String>,
    /// Where it is defined.
    pub repository: RepositoryRef,
}

/// An asset's table facts, from its definition metadata
/// (`dagster/table_name`, `dagster/column_schema`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetSchema {
    /// The table it is stored in.
    pub table_name: Option<String>,
    /// Its columns.
    pub columns: Vec<SchemaColumn>,
}

/// A column of an [`AssetSchema`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaColumn {
    /// Name.
    pub name: String,
    /// Column tags.
    pub tags: Vec<Tag>,
}

impl AssetNode {
    /// The code location + repository.
    #[must_use]
    pub fn address(&self) -> RepoAddress {
        RepoAddress {
            location: self.repository.location.name.clone(),
            repository: self.repository.name.clone(),
        }
    }
}

/// An automation condition summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AutomationCondition {
    /// Label (`eager`, `on_cron(...)`).
    pub label: Option<String>,
    /// Expanded label parts.
    pub expanded_label: Vec<String>,
}

/// An owner (user email or team).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Owner {
    /// User email.
    pub email: Option<String>,
    /// Team name.
    pub team: Option<String>,
}

impl Owner {
    /// Display form.
    #[must_use]
    pub fn display(&self) -> String {
        self.email
            .clone()
            .or_else(|| self.team.as_ref().map(|t| format!("team:{t}")))
            .unwrap_or_default()
    }
}

/// `repository { name location { name } }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositoryRef {
    /// Repository name.
    pub name: String,
    /// Its location.
    pub location: NameRef,
}

/// `{ name }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameRef {
    /// The name.
    pub name: String,
}

/// Live status for one asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetLatestInfo {
    /// The key.
    pub asset_key: AssetKey,
    /// Latest materialization.
    #[serde(default)]
    pub latest_materialization: Option<MaterializationSummary>,
    /// Runs queued but not started.
    #[serde(default)]
    pub unstarted_run_ids: Vec<String>,
    /// Runs in progress.
    #[serde(default)]
    pub in_progress_run_ids: Vec<String>,
    /// The latest run that targeted the asset.
    #[serde(default)]
    pub latest_run: Option<RunRef>,
    /// Dagster's health rollup (materialization, checks, freshness), when
    /// the instance computes it.
    #[serde(default)]
    pub health: Option<AssetHealth>,
}

/// A job that can be launched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobInfo {
    /// The job.
    pub name: String,
    /// Description.
    pub description: Option<String>,
    /// Where it is defined.
    pub address: RepoAddress,
    /// It is an asset job (`define_asset_job`).
    pub is_asset_job: bool,
    /// Named run configs.
    pub presets: Vec<JobPreset>,
}

/// A named run config of a job.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobPreset {
    /// Its name.
    pub name: String,
    /// The run config.
    pub run_config_yaml: String,
}

/// One evaluation of an asset's automation condition.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConditionEvaluation {
    /// The evaluation (tick) id.
    pub evaluation_id: String,
    /// When it ran (epoch seconds).
    pub timestamp: f64,
    /// Runs requested (partitions, for partitioned assets).
    #[serde(default)]
    pub num_requested: Option<i64>,
    /// Runs it launched.
    #[serde(default)]
    pub run_ids: Vec<String>,
    /// The top of the condition tree.
    pub root_unique_id: String,
    /// Every node of the condition tree.
    #[serde(default)]
    pub evaluation_nodes: Vec<ConditionNode>,
}

/// One sub-condition of an evaluation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConditionNode {
    /// Its id within the evaluation.
    pub unique_id: String,
    /// A label the code gave it.
    #[serde(default)]
    pub user_label: Option<String>,
    /// The condition, spelled out.
    #[serde(default)]
    pub expanded_label: Vec<String>,
    /// Partitions (or 1/0) for which it was true.
    #[serde(default)]
    pub num_true: Option<i64>,
    /// Partitions it considered.
    #[serde(default)]
    pub num_candidates: Option<i64>,
    /// It counts partitions.
    #[serde(default)]
    pub is_partitioned: bool,
    /// Its sub-conditions.
    #[serde(default)]
    pub child_unique_ids: Vec<String>,
}

impl ConditionNode {
    /// How it reads: the code's label, else the condition spelled out.
    #[must_use]
    pub fn label(&self) -> String {
        self.user_label
            .clone()
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| self.expanded_label.join(" "))
    }

    /// Whether it was true for anything.
    #[must_use]
    pub fn is_true(&self) -> bool {
        self.num_true.unwrap_or_default() > 0
    }
}

impl ConditionEvaluation {
    /// The condition tree, depth first from the root: `(depth, node)`.
    #[must_use]
    pub fn tree(&self) -> Vec<(usize, &ConditionNode)> {
        let by_id: std::collections::BTreeMap<&str, &ConditionNode> = self
            .evaluation_nodes
            .iter()
            .map(|n| (n.unique_id.as_str(), n))
            .collect();
        let mut out = Vec::new();
        let mut stack = vec![(0, self.root_unique_id.as_str())];
        while let Some((depth, id)) = stack.pop() {
            let Some(node) = by_id.get(id) else {
                continue;
            };
            out.push((depth, *node));
            if out.len() > by_id.len() {
                break; // a malformed tree must not loop
            }
            for child in node.child_unique_ids.iter().rev() {
                stack.push((depth + 1, child.as_str()));
            }
        }
        out
    }
}

/// The Dagster instance: daemons, the run queue, concurrency pools.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceInfo {
    /// The instance queues runs.
    #[serde(default)]
    pub run_queuing_supported: bool,
    /// How many runs may run at once, and per-tag limits.
    #[serde(default)]
    pub run_queue_config: Option<RunQueueConfig>,
    /// Declarative automation is paused.
    #[serde(default)]
    pub auto_materialize_paused: bool,
    /// Op/asset concurrency pools are supported.
    #[serde(default)]
    pub supports_concurrency_limits: bool,
    /// Concurrency pools.
    #[serde(default)]
    pub concurrency_limits: Vec<ConcurrencyPool>,
    /// Every daemon.
    #[serde(default)]
    pub daemons: Vec<DaemonStatus>,
    /// Runs waiting in the queue.
    #[serde(default)]
    pub queued: u64,
    /// Runs starting, running or canceling.
    #[serde(default)]
    pub in_progress: u64,
}

impl InstanceInfo {
    /// Required daemons that are not healthy.
    #[must_use]
    pub fn unhealthy_daemons(&self) -> Vec<&DaemonStatus> {
        self.daemons
            .iter()
            .filter(|d| d.required && d.healthy == Some(false))
            .collect()
    }
}

/// The run queue's limits.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunQueueConfig {
    /// Runs at once (`-1`: unlimited).
    pub max_concurrent_runs: i64,
    /// Per-tag limits, as YAML.
    #[serde(default)]
    pub tag_concurrency_limits_yaml: Option<String>,
}

/// One concurrency pool.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConcurrencyPool {
    /// The pool (concurrency key).
    pub concurrency_key: String,
    /// Slots.
    pub slot_count: i64,
    /// The limit, when set.
    #[serde(default)]
    pub limit: Option<i64>,
    /// Slots in use.
    pub active_slot_count: i64,
    /// Steps waiting for a slot.
    pub pending_step_count: i64,
}

/// One daemon's health.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStatus {
    /// `SCHEDULER`, `SENSOR`, `QUEUED_RUN_COORDINATOR`, …
    pub daemon_type: String,
    /// The instance needs it.
    #[serde(default)]
    pub required: bool,
    /// Heartbeating recently (`None`: unknown).
    #[serde(default)]
    pub healthy: Option<bool>,
    /// Last heartbeat (epoch seconds).
    #[serde(default)]
    pub last_heartbeat_time: Option<f64>,
    /// The latest heartbeat's error, if any.
    #[serde(default)]
    pub error: Option<String>,
}

/// What live data says about an asset, for selection filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssetLive {
    /// The coarse run/materialization status.
    pub status: AssetStatus,
    /// Dagster's overall health.
    pub health: HealthStatus,
    /// Seconds since the latest materialization (`None`: never, or not
    /// known; `status` is `Unknown` when not known).
    pub age: Option<u64>,
}

impl Default for AssetLive {
    fn default() -> Self {
        Self {
            status: AssetStatus::Unknown,
            health: HealthStatus::Unknown,
            age: None,
        }
    }
}

impl AssetLatestInfo {
    /// Status and health together.
    #[must_use]
    pub fn live(&self) -> AssetLive {
        AssetLive {
            status: self.status(),
            health: self
                .health
                .as_ref()
                .map_or(HealthStatus::Unknown, |h| h.asset_health),
            age: self
                .latest_materialization
                .as_ref()
                .and_then(MaterializationSummary::epoch_secs)
                .map(|t| {
                    // Whole seconds are plenty for age filters.
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let age = (format::now() - t).max(0.0) as u64;
                    age
                }),
        }
    }
}

/// One dimension of asset health.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HealthStatus {
    /// Fine.
    Healthy,
    /// Needs attention soon.
    Warning,
    /// Broken.
    Degraded,
    /// Does not apply (no checks, no freshness policy).
    NotApplicable,
    /// Not known yet.
    #[default]
    #[serde(other)]
    Unknown,
}

impl HealthStatus {
    /// Whether this needs attention.
    #[must_use]
    pub const fn is_problem(self) -> bool {
        matches!(self, Self::Warning | Self::Degraded)
    }

    /// Lowercase label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Warning => "warning",
            Self::Degraded => "degraded",
            Self::NotApplicable => "n/a",
            Self::Unknown => "unknown",
        }
    }
}

/// Dagster's health rollup for an asset.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetHealth {
    /// The overall status (the worst of the others).
    #[serde(default)]
    pub asset_health: HealthStatus,
    /// Whether materializations succeed.
    #[serde(default)]
    pub materialization_status: HealthStatus,
    /// Whether checks pass.
    #[serde(default)]
    pub asset_checks_status: HealthStatus,
    /// Whether the asset is fresh.
    #[serde(default)]
    pub freshness_status: HealthStatus,
    /// Check counts behind `asset_checks_status`.
    #[serde(default)]
    pub asset_checks_status_metadata: Option<CheckCounts>,
}

/// How many checks failed, warn or never ran.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckCounts {
    /// Failed with error severity.
    #[serde(default)]
    pub num_failed_checks: u32,
    /// Failed with warning severity.
    #[serde(default)]
    pub num_warning_checks: u32,
    /// Not executed for the latest materialization.
    #[serde(default)]
    pub num_not_executed_checks: u32,
    /// All checks.
    #[serde(default)]
    pub total_num_checks: u32,
}

impl AssetHealth {
    /// Short phrases for what is wrong, worst first: `checks 2/5 failed`,
    /// `overdue`, `materialization failing`.
    #[must_use]
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.materialization_status == HealthStatus::Degraded {
            out.push("materialization failing".to_owned());
        }
        if self.asset_checks_status.is_problem() {
            let counts = self.asset_checks_status_metadata.unwrap_or_default();
            let bad = counts.num_failed_checks + counts.num_warning_checks;
            out.push(if counts.total_num_checks > 0 {
                format!("checks {bad}/{} failing", counts.total_num_checks)
            } else {
                "checks failing".to_owned()
            });
        }
        match self.freshness_status {
            HealthStatus::Degraded => out.push("overdue".to_owned()),
            HealthStatus::Warning => out.push("freshness warning".to_owned()),
            _ => {}
        }
        if self.materialization_status == HealthStatus::Warning {
            out.push("some partitions failed".to_owned());
        }
        out
    }
}

/// Whether an asset is up to date with its code and upstream data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StaleStatus {
    /// Never materialized.
    Missing,
    /// Code or upstream data changed since.
    Stale,
    /// Up to date.
    Fresh,
}

/// Why an asset is stale.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StaleCause {
    /// `CODE`, `DATA` or `DEPENDENCIES`.
    pub category: String,
    /// What changed.
    pub reason: String,
    /// The upstream asset involved, if any.
    #[serde(default)]
    pub dependency: Option<AssetKey>,
}

/// An asset check and its result for the latest materialization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetCheck {
    /// Check name.
    pub name: String,
    /// Description.
    #[serde(default)]
    pub description: Option<String>,
    /// Whether a failure blocks downstream materialization.
    #[serde(default)]
    pub blocking: bool,
    /// The execution for the latest materialization.
    #[serde(default)]
    pub execution_for_latest_materialization: Option<CheckExecution>,
}

/// One execution of an asset check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckExecution {
    /// The run it executed in.
    pub run_id: String,
    /// Outcome.
    pub status: CheckStatus,
    /// When the check run started (epoch seconds).
    pub timestamp: f64,
    /// The evaluation (severity, description), when it ran.
    #[serde(default)]
    pub evaluation: Option<CheckEvaluation>,
}

/// What a check reported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckEvaluation {
    /// `WARN` or `ERROR`.
    pub severity: String,
    /// The check's message.
    #[serde(default)]
    pub description: Option<String>,
}

/// The outcome of a check execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CheckStatus {
    /// Running.
    InProgress,
    /// Passed.
    Succeeded,
    /// Failed.
    Failed,
    /// The check itself errored.
    ExecutionFailed,
    /// Skipped.
    Skipped,
    /// A status this version does not know.
    #[serde(other)]
    Unknown,
}

impl CheckExecution {
    /// Whether this execution failed only with warning severity.
    #[must_use]
    pub fn is_warning(&self) -> bool {
        self.status == CheckStatus::Failed
            && self
                .evaluation
                .as_ref()
                .is_some_and(|e| e.severity == "WARN")
    }
}

/// An asset's freshness: its policy and how late it is.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Freshness {
    /// The policy, described (`within 2h`, `by 0 9 * * * UTC`).
    pub policy: Option<String>,
    /// Minutes past the deadline (legacy policies), when late.
    pub minutes_late: Option<f64>,
}

impl AssetLatestInfo {
    /// A coarse status for list dots.
    #[must_use]
    pub fn status(&self) -> AssetStatus {
        if !self.in_progress_run_ids.is_empty() {
            return AssetStatus::Running;
        }
        if !self.unstarted_run_ids.is_empty() {
            return AssetStatus::Queued;
        }
        match (&self.latest_run, &self.latest_materialization) {
            (Some(run), materialization)
                if run.status == RunStatus::Failure
                    && materialization.as_ref().is_none_or(|m| m.run_id != run.id) =>
            {
                AssetStatus::Failed
            }
            (_, Some(_)) => AssetStatus::Materialized,
            _ => AssetStatus::Never,
        }
    }

    /// The runs this info names: in progress, queued, then the latest one
    /// (which may have failed before the asset emitted any event), each once.
    #[must_use]
    pub fn run_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        let latest = self.latest_run.as_ref().map(|r| &r.id);
        for id in self
            .in_progress_run_ids
            .iter()
            .chain(&self.unstarted_run_ids)
            .chain(latest)
        {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
        ids
    }
}

/// A coarse asset status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AssetStatus {
    /// A run is in progress.
    Running,
    /// A run is queued.
    Queued,
    /// The latest run failed.
    Failed,
    /// Materialized at least once and the latest run did not fail.
    Materialized,
    /// Never materialized.
    Never,
    /// Not loaded yet.
    Unknown,
}

/// `{ id status }` of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRef {
    /// Run id.
    pub id: String,
    /// Status.
    pub status: RunStatus,
}

/// A materialization, minimal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterializationSummary {
    /// Epoch milliseconds as a string.
    pub timestamp: String,
    /// The run.
    pub run_id: String,
    /// Partition, if partitioned.
    #[serde(default)]
    pub partition: Option<String>,
}

impl MaterializationSummary {
    /// Timestamp in epoch seconds.
    #[must_use]
    pub fn epoch_secs(&self) -> Option<f64> {
        millis_to_secs(&self.timestamp)
    }
}

/// A materialization or observation event with metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetEvent {
    /// `MaterializationEvent` or `ObservationEvent`.
    #[serde(rename = "__typename")]
    pub typename: String,
    /// Epoch milliseconds as a string.
    pub timestamp: String,
    /// The run.
    pub run_id: String,
    /// Partition.
    #[serde(default)]
    pub partition: Option<String>,
    /// Step key.
    #[serde(default)]
    pub step_key: Option<String>,
    /// Description.
    #[serde(default)]
    pub description: Option<String>,
    /// Metadata.
    #[serde(default)]
    pub metadata_entries: Vec<MetadataEntry>,
}

impl AssetEvent {
    /// Timestamp in epoch seconds.
    #[must_use]
    pub fn epoch_secs(&self) -> Option<f64> {
        millis_to_secs(&self.timestamp)
    }
}

/// Partition counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PartitionStats {
    /// Materialized.
    pub num_materialized: u64,
    /// Total.
    pub num_partitions: u64,
    /// Failed.
    pub num_failed: u64,
    /// In progress.
    pub num_materializing: u64,
}

impl PartitionStats {
    /// Partitions never materialized.
    #[must_use]
    pub const fn num_missing(&self) -> u64 {
        self.num_partitions
            .saturating_sub(self.num_materialized)
            .saturating_sub(self.num_failed)
            .saturating_sub(self.num_materializing)
    }
}

/// The status of one partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PartitionState {
    /// Materialized.
    Materialized,
    /// Latest attempt failed.
    Failed,
    /// In progress.
    Materializing,
    /// Never materialized.
    Missing,
}

/// One partition key with its status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionStatus {
    /// The key (for multi-partitions, `primary|secondary`).
    pub key: String,
    /// Its state.
    pub state: PartitionState,
}

// ---------------------------------------------------------------------------
// Runs
// ---------------------------------------------------------------------------

/// A run's status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RunStatus {
    /// Queued.
    Queued,
    /// Not started.
    NotStarted,
    /// Managed externally.
    Managed,
    /// Starting.
    Starting,
    /// Started.
    Started,
    /// Suspended.
    Suspended,
    /// Succeeded.
    Success,
    /// Failed.
    Failure,
    /// Being canceled.
    Canceling,
    /// Canceled.
    Canceled,
}

impl RunStatus {
    /// Every status, for filters.
    pub const ALL: [Self; 10] = [
        Self::Queued,
        Self::NotStarted,
        Self::Managed,
        Self::Starting,
        Self::Started,
        Self::Suspended,
        Self::Success,
        Self::Failure,
        Self::Canceling,
        Self::Canceled,
    ];

    /// Whether the run has finished.
    #[must_use]
    pub const fn is_finished(self) -> bool {
        matches!(self, Self::Success | Self::Failure | Self::Canceled)
    }

    /// Whether the run is queued or executing.
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::NotStarted | Self::Starting | Self::Started | Self::Canceling
        )
    }

    /// The GraphQL enum name.
    #[must_use]
    pub const fn as_graphql(self) -> &'static str {
        match self {
            Self::Queued => "QUEUED",
            Self::NotStarted => "NOT_STARTED",
            Self::Managed => "MANAGED",
            Self::Starting => "STARTING",
            Self::Started => "STARTED",
            Self::Suspended => "SUSPENDED",
            Self::Success => "SUCCESS",
            Self::Failure => "FAILURE",
            Self::Canceling => "CANCELING",
            Self::Canceled => "CANCELED",
        }
    }

    /// Short display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::NotStarted => "not started",
            Self::Managed => "managed",
            Self::Starting => "starting",
            Self::Started => "running",
            Self::Suspended => "suspended",
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Canceling => "canceling",
            Self::Canceled => "canceled",
        }
    }

    /// Parse a label or GraphQL name (case-insensitive).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let t = text.trim().to_ascii_uppercase().replace([' ', '-'], "_");
        let t = match t.as_str() {
            "RUNNING" => "STARTED",
            "FAILED" | "FAIL" => "FAILURE",
            "SUCCEEDED" | "OK" => "SUCCESS",
            "CANCELLED" => "CANCELED",
            other => other,
        };
        Self::ALL.into_iter().find(|s| s.as_graphql() == t)
    }
}

/// A run tag.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Tag {
    /// Key.
    pub key: String,
    /// Value.
    pub value: String,
}

/// A run in a list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunSummary {
    /// Run id.
    pub run_id: String,
    /// Status.
    pub status: RunStatus,
    /// Job name (`__ASSET_JOB` for ad-hoc materializations).
    pub job_name: String,
    /// Created (epoch seconds).
    pub creation_time: f64,
    /// Started (epoch seconds).
    #[serde(default)]
    pub start_time: Option<f64>,
    /// Ended (epoch seconds).
    #[serde(default)]
    pub end_time: Option<f64>,
    /// Tags.
    #[serde(default)]
    pub tags: Vec<Tag>,
    /// Asset selection.
    #[serde(default)]
    pub asset_selection: Option<Vec<AssetKey>>,
    /// Whether it can be terminated.
    #[serde(default)]
    pub can_terminate: bool,
    /// Root of a re-execution group.
    #[serde(default)]
    pub root_run_id: Option<String>,
    /// Parent run (re-executions).
    #[serde(default)]
    pub parent_run_id: Option<String>,
    /// Where the job is defined.
    #[serde(default)]
    pub repository_origin: Option<RepositoryOrigin>,
}

impl RunSummary {
    /// A tag's value.
    #[must_use]
    pub fn tag(&self, key: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|t| t.key == key)
            .map(|t| t.value.as_str())
    }

    /// The partition this run targeted, if any.
    #[must_use]
    pub fn partition(&self) -> Option<&str> {
        self.tag("dagster/partition")
    }

    /// Who or what launched the run.
    #[must_use]
    pub fn launched_by(&self) -> String {
        if let Some(s) = self.tag("dagster/sensor_name") {
            return format!("sensor:{s}");
        }
        if let Some(s) = self.tag("dagster/schedule_name") {
            return format!("schedule:{s}");
        }
        if let Some(b) = self.tag("dagster/backfill") {
            return format!("backfill:{b}");
        }
        if self.tag("dagster/auto_materialize").is_some()
            || self.tag("dagster/from_automation_condition").is_some()
        {
            return "automation".to_owned();
        }
        if let Some(u) = self.tag("user") {
            return u.to_owned();
        }
        if self.parent_run_id.is_some() {
            return "re-execution".to_owned();
        }
        "manual".to_owned()
    }

    /// A display target: the job, or the asset selection for asset jobs.
    #[must_use]
    pub fn target(&self) -> String {
        match &self.asset_selection {
            Some(keys) if self.job_name.starts_with("__ASSET_JOB") || !keys.is_empty() => {
                match keys.as_slice() {
                    [] => self.job_name.clone(),
                    [one] => one.to_slash(),
                    [first, rest @ ..] => format!("{} +{}", first.to_slash(), rest.len()),
                }
            }
            _ => self.job_name.clone(),
        }
    }

    /// Duration in seconds (to now for running runs).
    #[must_use]
    pub fn duration(&self, now: f64) -> Option<f64> {
        let start = self.start_time?;
        Some(self.end_time.unwrap_or(now) - start)
    }
}

/// `repositoryOrigin { repositoryName repositoryLocationName }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryOrigin {
    /// Repository.
    pub repository_name: String,
    /// Location.
    pub repository_location_name: String,
}

impl RepositoryOrigin {
    /// As an address.
    #[must_use]
    pub fn address(&self) -> RepoAddress {
        RepoAddress {
            location: self.repository_location_name.clone(),
            repository: self.repository_name.clone(),
        }
    }
}

/// A step's status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StepStatus {
    /// Skipped.
    Skipped,
    /// Succeeded.
    Success,
    /// Failed.
    Failure,
    /// Running.
    InProgress,
}

/// Per-step stats.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepStats {
    /// Step key.
    pub step_key: String,
    /// Status (absent before the step starts).
    #[serde(default)]
    pub status: Option<StepStatus>,
    /// Started (epoch seconds).
    #[serde(default)]
    pub start_time: Option<f64>,
    /// Ended (epoch seconds).
    #[serde(default)]
    pub end_time: Option<f64>,
    /// Attempts (retries add more).
    #[serde(default)]
    pub attempts: Vec<serde_json::Value>,
}

/// A run with step stats.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunDetail {
    /// The summary fields.
    #[serde(flatten)]
    pub summary: RunSummary,
    /// Step stats.
    #[serde(default)]
    pub step_stats: Vec<StepStats>,
    /// Run config YAML.
    #[serde(default)]
    pub run_config_yaml: String,
}

/// A log level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LogLevel {
    /// Debug.
    Debug,
    /// Info.
    Info,
    /// Warning.
    Warning,
    /// Error.
    Error,
    /// Critical.
    Critical,
}

impl LogLevel {
    /// Short label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warning => "WARN",
            Self::Error => "ERROR",
            Self::Critical => "CRIT",
        }
    }
}

/// One run event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunEvent {
    /// The event's GraphQL type (`ExecutionStepFailureEvent`, …).
    #[serde(rename = "__typename")]
    pub typename: String,
    /// Message.
    #[serde(default)]
    pub message: String,
    /// Epoch milliseconds as a string.
    #[serde(default)]
    pub timestamp: String,
    /// Level.
    #[serde(default = "default_level")]
    pub level: LogLevel,
    /// Step key.
    #[serde(default)]
    pub step_key: Option<String>,
    /// Dagster event type (`STEP_FAILURE`, …).
    #[serde(default)]
    pub event_type: Option<String>,
    /// Error, for failure events.
    #[serde(default)]
    pub error: Option<PythonError>,
    /// Asset key, for materialization events.
    #[serde(default)]
    pub asset_key: Option<AssetKey>,
    /// Partition, for materialization events.
    #[serde(default)]
    pub partition: Option<String>,
    /// Compute-log file key, for `LogsCapturedEvent`.
    #[serde(default)]
    pub file_key: Option<String>,
    /// Steps whose output the file captures, for `LogsCapturedEvent`.
    #[serde(default)]
    pub step_keys: Option<Vec<String>>,
    /// Metadata, for materialization and observation events.
    #[serde(default)]
    pub metadata_entries: Vec<MetadataEntry>,
}

const fn default_level() -> LogLevel {
    LogLevel::Info
}

impl RunEvent {
    /// Timestamp in epoch seconds.
    #[must_use]
    pub fn epoch_secs(&self) -> Option<f64> {
        millis_to_secs(&self.timestamp)
    }

    /// The event kind without the `Event` suffix (`ExecutionStepFailure`).
    #[must_use]
    pub fn kind(&self) -> &str {
        self.typename.trim_end_matches("Event")
    }

    /// Whether the event reports a failure.
    #[must_use]
    pub fn is_failure(&self) -> bool {
        self.error.is_some()
            || matches!(self.level, LogLevel::Error | LogLevel::Critical)
            || self.typename.contains("Failure")
    }
}

/// A page of run events.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogsPage {
    /// Events in order.
    pub events: Vec<RunEvent>,
    /// Cursor for the next page.
    pub cursor: String,
    /// More events are available now.
    pub has_more: bool,
}

/// Captured stdout/stderr for a step (or run).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CapturedLogs {
    /// stdout chunk.
    pub stdout: Option<String>,
    /// stderr chunk.
    pub stderr: Option<String>,
    /// Cursor for the next chunk.
    pub cursor: Option<String>,
}

// ---------------------------------------------------------------------------
// Automation
// ---------------------------------------------------------------------------

/// Sensor or schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InstigationType {
    /// A schedule.
    Schedule,
    /// A sensor.
    Sensor,
    /// An automation tick (declarative automation).
    AutoMaterialize,
}

/// On or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InstigationStatus {
    /// Running.
    Running,
    /// Stopped.
    Stopped,
}

/// A tick outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TickStatus {
    /// Evaluating.
    Started,
    /// Nothing requested.
    Skipped,
    /// Requested runs.
    Success,
    /// Raised.
    Failure,
}

/// One sensor or schedule tick.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tick {
    /// Tick id.
    pub tick_id: String,
    /// Outcome.
    pub status: TickStatus,
    /// Started (epoch seconds).
    pub timestamp: f64,
    /// Ended (epoch seconds).
    #[serde(default)]
    pub end_timestamp: Option<f64>,
    /// Runs requested.
    #[serde(default)]
    pub run_ids: Vec<String>,
    /// Why nothing was requested.
    #[serde(default)]
    pub skip_reason: Option<String>,
    /// The error, if it failed.
    #[serde(default)]
    pub error: Option<PythonError>,
    /// The cursor after the tick.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Asset materializations requested.
    #[serde(default)]
    pub requested_asset_materialization_count: u64,
}

/// A sensor or schedule with its state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Instigator {
    /// Name.
    pub name: String,
    /// Sensor or schedule.
    pub kind: InstigationType,
    /// On or off.
    pub status: InstigationStatus,
    /// Where it is defined.
    pub address: RepoAddress,
    /// The instigation state id (for stopping).
    pub state_id: String,
    /// The selector id (for stopping).
    pub selector_id: String,
    /// Cron expression (schedules).
    pub cron: Option<String>,
    /// Timezone (schedules).
    pub timezone: Option<String>,
    /// Sensor type (`STANDARD`, `ASSET`, `AUTO_MATERIALIZE`, …).
    pub sensor_type: Option<String>,
    /// Minimum interval (sensors).
    pub min_interval_secs: Option<u64>,
    /// Description.
    pub description: Option<String>,
    /// Next tick (epoch seconds).
    pub next_tick: Option<f64>,
    /// The next few ticks (schedules; epoch seconds).
    #[serde(default)]
    pub upcoming: Vec<f64>,
    /// Current cursor (sensors).
    pub cursor: Option<String>,
    /// Recent ticks, newest first.
    pub ticks: Vec<Tick>,
    /// Jobs or assets targeted.
    pub targets: Vec<String>,
}

impl Instigator {
    /// The most recent tick.
    #[must_use]
    pub fn last_tick(&self) -> Option<&Tick> {
        self.ticks.first()
    }
}

// ---------------------------------------------------------------------------
// Backfills
// ---------------------------------------------------------------------------

/// A backfill's status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BackfillStatus {
    /// Running.
    Requested,
    /// Done (legacy).
    Completed,
    /// Failed (legacy).
    Failed,
    /// Canceled.
    Canceled,
    /// Canceling.
    Canceling,
    /// Done, every partition succeeded.
    CompletedSuccess,
    /// Done, some partitions failed.
    CompletedFailed,
    /// Failing.
    Failing,
}

impl BackfillStatus {
    /// Short label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Requested => "in progress",
            Self::Completed | Self::CompletedSuccess => "completed",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
            Self::Canceling => "canceling",
            Self::CompletedFailed => "completed (failures)",
            Self::Failing => "failing",
        }
    }

    /// Whether it is still running.
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Requested | Self::Canceling | Self::Failing)
    }
}

/// Per-status partition counts in a job backfill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartitionStatusCount {
    /// Run status.
    pub run_status: RunStatus,
    /// Count.
    pub count: u64,
}

/// Per-asset progress in an asset backfill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "__typename")]
pub enum AssetBackfillStatus {
    /// A partitioned asset.
    #[serde(rename = "AssetPartitionsStatusCounts", rename_all = "camelCase")]
    Partitioned {
        /// The asset.
        asset_key: AssetKey,
        /// Targeted.
        num_partitions_targeted: u64,
        /// In progress.
        num_partitions_in_progress: u64,
        /// Materialized.
        num_partitions_materialized: u64,
        /// Failed.
        num_partitions_failed: u64,
    },
    /// An unpartitioned asset.
    #[serde(rename = "UnpartitionedAssetStatus", rename_all = "camelCase")]
    Unpartitioned {
        /// The asset.
        asset_key: AssetKey,
        /// In progress.
        in_progress: bool,
        /// Materialized.
        materialized: bool,
        /// Failed.
        failed: bool,
    },
}

impl AssetBackfillStatus {
    /// The asset.
    #[must_use]
    pub const fn asset_key(&self) -> &AssetKey {
        match self {
            Self::Partitioned { asset_key, .. } | Self::Unpartitioned { asset_key, .. } => {
                asset_key
            }
        }
    }

    /// `(done, failed, in_progress, targeted)`.
    #[must_use]
    pub const fn counts(&self) -> (u64, u64, u64, u64) {
        match self {
            Self::Partitioned {
                num_partitions_targeted,
                num_partitions_in_progress,
                num_partitions_materialized,
                num_partitions_failed,
                ..
            } => (
                *num_partitions_materialized,
                *num_partitions_failed,
                *num_partitions_in_progress,
                *num_partitions_targeted,
            ),
            Self::Unpartitioned {
                in_progress,
                materialized,
                failed,
                ..
            } => (*materialized as u64, *failed as u64, *in_progress as u64, 1),
        }
    }
}

/// `assetBackfillData { assetBackfillStatuses }`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AssetBackfillData {
    /// Per-asset statuses.
    pub asset_backfill_statuses: Vec<AssetBackfillStatus>,
}

/// A backfill.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Backfill {
    /// Backfill id.
    pub id: String,
    /// Status.
    pub status: BackfillStatus,
    /// Created (epoch seconds).
    pub timestamp: f64,
    /// Ended (epoch seconds).
    #[serde(default)]
    pub end_timestamp: Option<f64>,
    /// Partitions targeted.
    #[serde(default)]
    pub num_partitions: Option<u64>,
    /// Asset backfill (vs job backfill).
    #[serde(default)]
    pub is_asset_backfill: bool,
    /// Assets targeted.
    #[serde(default)]
    pub asset_selection: Option<Vec<AssetKey>>,
    /// Job (job backfills).
    #[serde(default)]
    pub job_name: Option<String>,
    /// Partition set (job backfills).
    #[serde(default)]
    pub partition_set_name: Option<String>,
    /// Retrying failures of a previous backfill.
    #[serde(default)]
    pub from_failure: bool,
    /// Title.
    #[serde(default)]
    pub title: Option<String>,
    /// Who launched it.
    #[serde(default)]
    pub user: Option<String>,
    /// Tags.
    #[serde(default)]
    pub tags: Vec<Tag>,
    /// Error.
    #[serde(default)]
    pub error: Option<PythonError>,
    /// Job backfill counts.
    #[serde(default)]
    pub partition_status_counts: Vec<PartitionStatusCount>,
    /// Asset backfill progress.
    #[serde(default)]
    pub asset_backfill_data: Option<AssetBackfillData>,
}

impl Backfill {
    /// A display target.
    #[must_use]
    pub fn target(&self) -> String {
        if let Some(title) = self.title.as_ref().filter(|t| !t.is_empty()) {
            return title.clone();
        }
        match (&self.asset_selection, &self.job_name) {
            (Some(keys), _) if !keys.is_empty() => match keys.as_slice() {
                [one] => one.to_slash(),
                [first, rest @ ..] => format!("{} +{}", first.to_slash(), rest.len()),
                [] => String::new(),
            },
            (_, Some(job)) => job.clone(),
            _ => self.partition_set_name.clone().unwrap_or_default(),
        }
    }

    /// `(done, failed, in_progress, targeted)` summed over assets.
    #[must_use]
    pub fn progress(&self) -> (u64, u64, u64, u64) {
        if let Some(data) = &self.asset_backfill_data
            && !data.asset_backfill_statuses.is_empty()
        {
            return data
                .asset_backfill_statuses
                .iter()
                .map(AssetBackfillStatus::counts)
                .fold((0, 0, 0, 0), |a, b| {
                    (a.0 + b.0, a.1 + b.1, a.2 + b.2, a.3 + b.3)
                });
        }
        let count = |pred: fn(RunStatus) -> bool| -> u64 {
            self.partition_status_counts
                .iter()
                .filter(|c| pred(c.run_status))
                .map(|c| c.count)
                .sum()
        };
        let done = count(|s| s == RunStatus::Success);
        let failed = count(|s| matches!(s, RunStatus::Failure | RunStatus::Canceled));
        let running = count(RunStatus::is_active);
        (
            done,
            failed,
            running,
            self.num_partitions.unwrap_or(done + failed + running),
        )
    }
}

// ---------------------------------------------------------------------------
// Workspace
// ---------------------------------------------------------------------------

/// A code location's load state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocationStatus {
    /// Location name.
    pub name: String,
    /// Still loading (after a deploy).
    pub loading: bool,
    /// Load error.
    pub error: Option<PythonError>,
    /// Last update (epoch seconds).
    pub updated: f64,
    /// Version key (changes on every load).
    pub version_key: String,
    /// Repositories in the location.
    pub repositories: Vec<String>,
    /// Dagster library versions reported by the location.
    pub libraries: Vec<(String, String)>,
}

/// The server's versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    /// `version` from GraphQL.
    pub version: String,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Dagster event timestamps are epoch milliseconds as strings.
#[must_use]
pub fn millis_to_secs(millis: &str) -> Option<f64> {
    millis.trim().parse::<f64>().ok().map(|ms| ms / 1000.0)
}

#[cfg(test)]
mod tests {

    #[test]
    fn latest_info_names_active_runs_then_the_latest_each_once() {
        use super::{AssetKey, AssetLatestInfo, RunRef, RunStatus};
        let mut info = AssetLatestInfo {
            asset_key: AssetKey::parse("silver/sales/orders"),
            latest_materialization: None,
            unstarted_run_ids: vec!["q1".to_owned()],
            in_progress_run_ids: vec!["p1".to_owned()],
            latest_run: Some(RunRef {
                id: "p1".to_owned(),
                status: RunStatus::Started,
            }),
            health: None,
        };
        assert_eq!(info.run_ids(), ["p1", "q1"]);
        // A finished failure with nothing active still names its run.
        info.unstarted_run_ids.clear();
        info.in_progress_run_ids.clear();
        info.latest_run = Some(RunRef {
            id: "f1".to_owned(),
            status: RunStatus::Failure,
        });
        assert_eq!(info.run_ids(), ["f1"]);
    }

    #[test]
    fn times_parse_relative_dated_and_raw() {
        use super::format::parse_when;
        let now = 1_800_000_000.0;
        assert_eq!(parse_when("20h", now), Some(now - 72_000.0));
        assert_eq!(parse_when("20h ago", now), Some(now - 72_000.0));
        assert_eq!(parse_when("-2d", now), Some(now - 172_800.0));
        assert_eq!(parse_when("1700000000", now), Some(1_700_000_000.0));
        assert_eq!(parse_when("1700000000000", now), Some(1_700_000_000.0));
        let day = parse_when("2026-12-07", now).unwrap();
        assert_eq!(parse_when("2026-12-07 06:00", now), Some(day + 21_600.0));
        assert_eq!(parse_when("2026-12-07T06:00:30", now), Some(day + 21_630.0));
        assert_eq!(parse_when("soon", now), None);
        assert_eq!(parse_when("2026-13-01", now), None);
    }
    use super::*;

    #[test]
    fn asset_key_parse_and_display() {
        let key = AssetKey::parse("/silver/sales/eu/orders_daily/");
        assert_eq!(key.path.len(), 4);
        assert_eq!(key.name(), "orders_daily");
        assert_eq!(key.to_string(), "silver/sales/eu/orders_daily");
    }

    #[test]
    fn run_status_parse() {
        assert_eq!(RunStatus::parse("running"), Some(RunStatus::Started));
        assert_eq!(RunStatus::parse("failed"), Some(RunStatus::Failure));
        assert_eq!(RunStatus::parse("NOT_STARTED"), Some(RunStatus::NotStarted));
        assert_eq!(RunStatus::parse("bogus"), None);
    }

    #[test]
    fn run_summary_from_json() {
        let run: RunSummary = serde_json::from_value(serde_json::json!({
            "runId": "abc",
            "status": "FAILURE",
            "jobName": "__ASSET_JOB",
            "creationTime": 10.0,
            "startTime": 11.0,
            "endTime": 20.0,
            "tags": [{"key": "dagster/partition", "value": "AR"},
                     {"key": "dagster/sensor_name", "value": "s"}],
            "assetSelection": [{"path": ["a", "b"]}],
            "canTerminate": false
        }))
        .unwrap();
        assert_eq!(run.partition(), Some("AR"));
        assert_eq!(run.launched_by(), "sensor:s");
        assert_eq!(run.target(), "a/b");
        assert_eq!(run.duration(0.0), Some(9.0));
    }

    #[test]
    fn backfill_progress_sums_assets() {
        let b: Backfill = serde_json::from_value(serde_json::json!({
            "id": "x", "status": "REQUESTED", "timestamp": 1.0,
            "isAssetBackfill": true,
            "assetBackfillData": {"assetBackfillStatuses": [
                {"__typename": "AssetPartitionsStatusCounts", "assetKey": {"path": ["a"]},
                 "numPartitionsTargeted": 10, "numPartitionsInProgress": 2,
                 "numPartitionsMaterialized": 5, "numPartitionsFailed": 1},
                {"__typename": "UnpartitionedAssetStatus", "assetKey": {"path": ["b"]},
                 "inProgress": false, "materialized": true, "failed": false}
            ]}
        }))
        .unwrap();
        assert_eq!(b.progress(), (6, 1, 2, 11));
    }

    #[test]
    fn metadata_value_picks_populated_field() {
        let m: MetadataEntry = serde_json::from_value(serde_json::json!({
            "__typename": "IntMetadataEntry", "label": "rows", "intValue": 42
        }))
        .unwrap();
        assert_eq!(m.value(), "42");
    }

    #[test]
    fn latest_info_status() {
        let info: AssetLatestInfo = serde_json::from_value(serde_json::json!({
            "assetKey": {"path": ["a"]},
            "latestMaterialization": {"timestamp": "1000", "runId": "r1"},
            "unstartedRunIds": [], "inProgressRunIds": [],
            "latestRun": {"id": "r2", "status": "FAILURE"}
        }))
        .unwrap();
        assert_eq!(info.status(), AssetStatus::Failed);
    }
}

/// Human formatting shared by the CLI, the TUI, and the assistant tools.
pub mod partition_pick;

pub mod format {
    /// Seconds since the Unix epoch, now.
    #[must_use]
    pub fn now() -> f64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64())
    }

    /// A compact duration: `850ms`, `42s`, `3m 05s`, `2h 14m`, `3d 4h`.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped, rounded seconds
    pub fn duration(secs: f64) -> String {
        if !secs.is_finite() || secs < 0.0 {
            return "—".to_owned();
        }
        if secs < 1.0 {
            return format!("{}ms", (secs * 1000.0).round() as u64);
        }
        let s = secs.round() as u64;
        match s {
            0..60 => format!("{s}s"),
            60..3600 => format!("{}m {:02}s", s / 60, s % 60),
            3600..86_400 => format!("{}h {:02}m", s / 3600, (s % 3600) / 60),
            _ => format!("{}d {}h", s / 86_400, (s % 86_400) / 3600),
        }
    }

    /// Relative time: `just now`, `5m ago`, `3h ago`, `2d ago`, or `in 4m`.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped, rounded seconds
    pub fn ago(then: f64, now: f64) -> String {
        let delta = now - then;
        if delta.abs() < 10.0 {
            return "just now".to_owned();
        }
        let (future, d) = if delta < 0.0 {
            (true, (-delta) as u64)
        } else {
            (false, delta as u64)
        };
        let text = match d {
            0..60 => format!("{d}s"),
            60..3600 => format!("{}m", d / 60),
            3600..86_400 => format!("{}h", d / 3600),
            _ => format!("{}d", d / 86_400),
        };
        if future {
            format!("in {text}")
        } else {
            format!("{text} ago")
        }
    }

    /// Local date and time: `2026-12-07 14:03:22`.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)] // epoch seconds fit i64
    pub fn timestamp(secs: f64) -> String {
        let Ok(utc) = time::OffsetDateTime::from_unix_timestamp(secs.floor() as i64) else {
            return "—".to_owned();
        };
        let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
        let local = utc.to_offset(offset);
        let format =
            time::macros::format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
        local.format(&format).unwrap_or_else(|_| "—".to_owned())
    }

    /// A point in time from text, relative to `now` (epoch seconds).
    ///
    /// Takes `20h`, `20h ago` or `-20h` (units s, m, h, d, w), a local date
    /// `2026-12-07` (midnight) or date and time `2026-12-07 14:00[:30]`
    /// (`T` works too), or epoch seconds (milliseconds when that large).
    #[must_use]
    pub fn parse_when(text: &str, now: f64) -> Option<f64> {
        let text = text.trim().to_ascii_lowercase();
        let relative = text
            .strip_suffix(" ago")
            .or_else(|| text.strip_prefix('-'))
            .unwrap_or(&text)
            .trim();
        if let Some(unit_at) = relative.find(|c: char| !c.is_ascii_digit() && c != '.')
            && unit_at > 0
        {
            let (n, unit) = relative.split_at(unit_at);
            let scale = match unit.trim() {
                "s" | "sec" | "secs" | "second" | "seconds" => Some(1.0),
                "m" | "min" | "mins" | "minute" | "minutes" => Some(60.0),
                "h" | "hr" | "hrs" | "hour" | "hours" => Some(3600.0),
                "d" | "day" | "days" => Some(86_400.0),
                "w" | "week" | "weeks" => Some(604_800.0),
                _ => None,
            };
            if let (Some(scale), Ok(n)) = (scale, n.parse::<f64>()) {
                return Some(n.mul_add(-scale, now));
            }
        }
        if let Ok(n) = text.parse::<f64>() {
            return Some(if n > 1e11 { n / 1000.0 } else { n });
        }
        let (date, clock) = text
            .split_once(['t', ' '])
            .map_or((text.as_str(), ""), |(d, c)| (d, c.trim()));
        let mut d = date.split('-').map(str::parse::<i32>);
        let (Some(Ok(year)), Some(Ok(month)), Some(Ok(day)), None) =
            (d.next(), d.next(), d.next(), d.next())
        else {
            return None;
        };
        let mut c = clock
            .split(':')
            .filter(|p| !p.is_empty())
            .map(str::parse::<u8>);
        let hour = c.next().transpose().ok()?.unwrap_or(0);
        let minute = c.next().transpose().ok()?.unwrap_or(0);
        let second = c.next().transpose().ok()?.unwrap_or(0);
        let month = time::Month::try_from(u8::try_from(month).ok()?).ok()?;
        let date = time::Date::from_calendar_date(year, month, u8::try_from(day).ok()?).ok()?;
        let at = date.with_hms(hour, minute, second).ok()?;
        let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
        #[allow(clippy::cast_precision_loss)] // epoch seconds fit an f64 exactly
        let secs = at.assume_offset(offset).unix_timestamp() as f64;
        Some(secs)
    }

    /// Local time of day: `14:03:22`.
    #[must_use]
    pub fn clock(secs: f64) -> String {
        let full = timestamp(secs);
        full.split_once(' ')
            .map_or_else(|| full.clone(), |(_, t)| t.to_owned())
    }

    /// `1 run` / `3 runs`.
    #[must_use]
    pub fn plural(n: usize, one: &str, many: &str) -> String {
        format!("{n} {}", if n == 1 { one } else { many })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn durations_and_ago() {
            assert_eq!(duration(0.25), "250ms");
            assert_eq!(duration(185.0), "3m 05s");
            assert_eq!(duration(7300.0), "2h 01m");
            assert_eq!(ago(0.0, 7200.0), "2h ago");
            assert_eq!(ago(300.0, 0.0), "in 5m");
            assert_eq!(plural(1, "run", "runs"), "1 run");
        }
    }
}
