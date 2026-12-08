//! General read tools: any GraphQL query against Dagster (read-only,
//! checked against the pinned schema), and the schema itself.
//!
//! The curated tools answer common questions compactly; these reach
//! everything else Dagster's API exposes.

use std::collections::BTreeMap;

use bdag_assistant_models::{HostQuery, Screen, Target};
use bdag_client::RunsFilter;
use bdag_client::graphql::{check_read_only, fit, search_schema};
use bdag_client::models::format::{now, parse_when};
use bdag_client::models::{
    AssetKey, AssetLatestInfo, AssetLive, AssetNode, MaterializationSummary, PartitionStats,
};
use bdag_client::models::{RunStatus, RunSummary};
use bdag_graph::{Direction, Selection};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::dagster::{fetch_latest, when};
use super::{ToolEnv, ToolError, ToolSpec, dagster_error, limit, run, schema, tool_error};

pub(super) const SPECS: [ToolSpec; 5] = [
    ToolSpec {
        name: "run_query",
        description: "Runs matching any Dagster run filter: statuses, job, tags, an asset they \
                      targeted, a partition, and created/updated after/before (`20h`, `3d`, \
                      `2026-12-07`, `2026-12-07 14:00`). Returns a table of runs, or with \
                      `group_by` (job, status, asset, partition, day, tag) one row per group \
                      with run counts by status and median duration. Scans up to `max_runs` \
                      (default 1000).",
        read_only: true,
        schema: schema::<RunQueryInput>,
    },
    ToolSpec {
        name: "asset_events",
        description: "What happened to the assets a selection matches in a time window: \
                      materializations, failures to materialize and observations, with run, \
                      partition and metadata (row counts and the like; pick labels with \
                      `metadata`). One request for up to 200 assets.",
        read_only: true,
        schema: schema::<AssetEventsInput>,
    },
    ToolSpec {
        name: "asset_query",
        description: "A table of assets: a selection (bdag.search_assets syntax, including \
                      `materialized:>20h`, `status:failed`, `*key:...` lineage) with the \
                      columns you ask for: key, group, location, kinds, owners, jobs, \
                      partitioned, status, last_materialized, hours_since_materialized, \
                      last_run, last_run_status, runs_in_progress, health, partitions \
                      (materialized/failed/missing of total), upstream, downstream. Sort by \
                      any column. Set `show` to put the same selection on the user's \
                      screen. One or two requests however many assets match.",
        read_only: true,
        schema: schema::<AssetQueryInput>,
    },
    ToolSpec {
        name: "graphql",
        description: "Run any read-only GraphQL query against the env's Dagster (queries only; \
                      writes go through the action tools). Checked against bdag's pinned \
                      Dagster schema first, with suggestions for misspelled fields; set \
                      `validate` false only if the server is newer than the pin. Use \
                      bdag.graphql_schema to find types, fields and arguments. Results over \
                      the size budget keep the first items of long lists and say what was \
                      cut. Prefer the curated tools when they answer the question.",
        read_only: true,
        schema: schema::<GraphqlInput>,
    },
    ToolSpec {
        name: "graphql_schema",
        description: "Look up Dagster's GraphQL schema (bdag's pinned copy): give a type name \
                      (`AssetNode`, `RunsFilter`) for its full definition, or words \
                      (`latest materialization`, `runs created after`) for every type and \
                      field that mentions them, with argument and return types.",
        read_only: true,
        schema: schema::<SchemaInput>,
    },
];

pub(super) async fn call(
    env: &ToolEnv,
    name: &str,
    arguments: Value,
) -> Option<Result<Value, ToolError>> {
    Some(match name {
        "graphql" => run(arguments, |input| graphql(env, input)).await,
        "asset_query" => run(arguments, |input| asset_query(env, input)).await,
        "run_query" => run(arguments, |input| run_query(env, input)).await,
        "asset_events" => run(arguments, |input| asset_events(env, input)).await,
        "graphql_schema" => {
            run(arguments, |input: SchemaInput| async move {
                let lines = search_schema(&input.query, limit(input.limit, 60, 300));
                if lines.is_empty() {
                    return Err(tool_error(
                        "NOT_FOUND",
                        format!(
                            "nothing in the schema matches `{}`; try fewer or other words, or a \
                         type name",
                            input.query
                        ),
                    ));
                }
                Ok(json!({ "schema": lines }))
            })
            .await
        }
        _ => return None,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
struct GraphqlInput {
    /// One GraphQL document with one query operation.
    query: String,
    /// Variables as a JSON object, written as a string (`{"limit": 10}`).
    variables: Option<String>,
    /// Check against the pinned schema first (default true).
    validate: Option<bool>,
    /// Most bytes of JSON returned (default 24000, at most 80000).
    max_bytes: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SchemaInput {
    /// A type name, or words to search for.
    query: String,
    /// Most lines returned (default 60, at most 300).
    limit: Option<u32>,
}

async fn graphql(env: &ToolEnv, input: GraphqlInput) -> Result<Value, ToolError> {
    check_read_only(&input.query, input.validate.unwrap_or(true))
        .map_err(|e| tool_error("INVALID_QUERY", e))?;
    let variables = match input.variables.as_deref().map(str::trim) {
        None | Some("") => json!({}),
        Some(text) => serde_json::from_str::<Value>(text)
            .map_err(|e| tool_error("INVALID_ARGUMENTS", format!("`variables`: {e}")))?,
    };
    if !variables.is_object() {
        return Err(tool_error(
            "INVALID_ARGUMENTS",
            "`variables` must be a JSON object",
        ));
    }
    let mut data = env
        .env()
        .client
        .raw(&input.query, variables)
        .await
        .map_err(dagster_error)?;
    let budget = limit(input.max_bytes, 24_000, 80_000);
    let truncated = fit(&mut data, budget);
    Ok(json!({ "data": data, "truncated": truncated }))
}

/// A column of `bdag.asset_query`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Column {
    Key,
    Group,
    Location,
    Kinds,
    Owners,
    Jobs,
    Partitioned,
    Status,
    LastMaterialized,
    HoursSinceMaterialized,
    LastRun,
    LastRunStatus,
    RunsInProgress,
    Health,
    Partitions,
    Upstream,
    Downstream,
}

impl Column {
    const fn name(self) -> &'static str {
        match self {
            Self::Key => "key",
            Self::Group => "group",
            Self::Location => "location",
            Self::Kinds => "kinds",
            Self::Owners => "owners",
            Self::Jobs => "jobs",
            Self::Partitioned => "partitioned",
            Self::Status => "status",
            Self::LastMaterialized => "last_materialized",
            Self::HoursSinceMaterialized => "hours_since_materialized",
            Self::LastRun => "last_run",
            Self::LastRunStatus => "last_run_status",
            Self::RunsInProgress => "runs_in_progress",
            Self::Health => "health",
            Self::Partitions => "partitions",
            Self::Upstream => "upstream",
            Self::Downstream => "downstream",
        }
    }

    /// Needs the assets' latest info.
    const fn live(self) -> bool {
        matches!(
            self,
            Self::Status
                | Self::LastMaterialized
                | Self::HoursSinceMaterialized
                | Self::LastRun
                | Self::LastRunStatus
                | Self::RunsInProgress
                | Self::Health
        )
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
struct AssetQueryInput {
    /// The selection (empty: every asset).
    selection: String,
    /// Columns, in order (default: `key`, `location`, `partitioned`,
    /// `status`, `last_materialized`).
    columns: Option<Vec<Column>>,
    /// Sort by this column (default: key).
    sort: Option<Column>,
    /// Sort descending.
    descending: Option<bool>,
    /// Most rows (default 100, at most 500).
    limit: Option<u32>,
    /// Also show this selection on the user's Assets screen.
    show: Option<bool>,
}

/// Assets one query looks at, at most (narrow the selection beyond it).
const MAX_MATCHED: usize = 3000;

#[allow(clippy::too_many_lines)] // select, fetch, one arm per column, sort
async fn asset_query(env: &ToolEnv, input: AssetQueryInput) -> Result<Value, ToolError> {
    let graph = env.graph(false).await?;
    let client = env.env().client.clone();
    let selection = Selection::parse(&input.selection);
    let columns = input.columns.unwrap_or_else(|| {
        vec![
            Column::Key,
            Column::Location,
            Column::Partitioned,
            Column::Status,
            Column::LastMaterialized,
        ]
    });
    let sort = input.sort.unwrap_or(Column::Key);
    let candidates: Vec<usize> = graph.select(&selection.without_live(), &|_| AssetLive::default());
    if candidates.len() > MAX_MATCHED {
        return Err(tool_error(
            "TOO_MANY",
            format!(
                "{} assets match before live filters; narrow the selection (a key prefix, \
                 group or location) to at most {MAX_MATCHED}",
                candidates.len()
            ),
        ));
    }
    let wants_live = selection.needs_status() || columns.iter().chain([&sort]).any(|c| c.live());
    let latest: BTreeMap<AssetKey, AssetLatestInfo> = if wants_live {
        let keys: Vec<AssetKey> = candidates
            .iter()
            .map(|i| graph.nodes()[*i].asset_key.clone())
            .collect();
        fetch_latest(&client, &keys).await?
    } else {
        BTreeMap::new()
    };
    let live_of = |key: &AssetKey| latest.get(key).map_or_default(AssetLatestInfo::live);
    let matched: Vec<&AssetNode> = graph
        .select(&selection, &live_of)
        .into_iter()
        .map(|i| &graph.nodes()[i])
        .collect();
    let stats: BTreeMap<AssetKey, PartitionStats> = if columns
        .iter()
        .chain([&sort])
        .any(|c| *c == Column::Partitions)
    {
        let keys: Vec<AssetKey> = matched
            .iter()
            .filter(|n| n.is_partitioned)
            .map(|n| n.asset_key.clone())
            .collect();
        let mut out = BTreeMap::new();
        for chunk in keys.chunks(200) {
            out.extend(client.partition_stats(chunk).await.map_err(dagster_error)?);
        }
        out
    } else {
        BTreeMap::new()
    };
    let now = now();
    let cell = |node: &AssetNode, column: Column| -> Value {
        let info = latest.get(&node.asset_key);
        let materialized = info
            .and_then(|i| i.latest_materialization.as_ref())
            .and_then(MaterializationSummary::epoch_secs);
        match column {
            Column::Key => json!(node.asset_key.to_slash()),
            Column::Group => json!(node.group_name),
            Column::Location => json!(node.repository.location.name),
            Column::Kinds => json!(node.kinds.join(",")),
            Column::Owners => json!(
                node.owners
                    .iter()
                    .map(bdag_client::models::Owner::display)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            Column::Jobs => json!(
                node.job_names
                    .iter()
                    .filter(|j| !j.starts_with("__"))
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            Column::Partitioned => json!(node.is_partitioned),
            Column::Status => json!(info.map(|i| format!("{:?}", i.status()).to_lowercase())),
            Column::LastMaterialized => json!(materialized.map(when)),
            Column::HoursSinceMaterialized => {
                json!(materialized.map(|t| ((now - t) / 360.0).round() / 10.0))
            }
            Column::LastRun => json!(
                info.and_then(|i| i.latest_run.as_ref())
                    .map(|r| r.id.clone())
            ),
            Column::LastRunStatus => json!(
                info.and_then(|i| i.latest_run.as_ref())
                    .map(|r| r.status.label().to_owned())
            ),
            Column::RunsInProgress => {
                json!(info.map(|i| i.in_progress_run_ids.len() + i.unstarted_run_ids.len()))
            }
            Column::Health => json!(info.map(|i| format!("{:?}", i.live().health).to_lowercase())),
            Column::Partitions => json!(stats.get(&node.asset_key).map(|s| format!(
                "{}/{}/{} of {}",
                s.num_materialized,
                s.num_failed,
                s.num_missing(),
                s.num_partitions
            ))),
            Column::Upstream => json!(graph.neighbors(&node.asset_key, Direction::Upstream).len()),
            Column::Downstream => {
                json!(
                    graph
                        .neighbors(&node.asset_key, Direction::Downstream)
                        .len()
                )
            }
        }
    };
    let mut rows: Vec<(Value, Vec<Value>)> = matched
        .iter()
        .map(|n| (cell(n, sort), columns.iter().map(|c| cell(n, *c)).collect()))
        .collect();
    // Sort: numbers as numbers, strings as strings, nulls last.
    rows.sort_by(|(a, _), (b, _)| {
        use std::cmp::Ordering;
        match (a, b) {
            (Value::Null, Value::Null) => Ordering::Equal,
            (Value::Null, _) => Ordering::Greater,
            (_, Value::Null) => Ordering::Less,
            (Value::Number(x), Value::Number(y)) => x
                .as_f64()
                .unwrap_or(0.0)
                .total_cmp(&y.as_f64().unwrap_or(0.0)),
            _ => a.to_string().cmp(&b.to_string()),
        }
    });
    if input.descending.unwrap_or(false) {
        // Keep nulls last when descending too.
        let (mut values, nulls): (Vec<_>, Vec<_>) =
            rows.into_iter().partition(|(k, _)| !k.is_null());
        values.reverse();
        rows = values.into_iter().chain(nulls).collect();
    }
    let total = rows.len();
    let cap = limit(input.limit, 100, 500);
    let rows: Vec<Vec<Value>> = rows.into_iter().take(cap).map(|(_, r)| r).collect();
    let shown = if input.show.unwrap_or(false) {
        env.host(HostQuery::Open(Target::Screen {
            screen: Screen::Assets,
            filter: Some(input.selection.clone()),
        }))
        .await
        .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    Ok(json!({
        "env": env.env().name,
        "selection": input.selection,
        "total": total,
        "truncated": total > rows.len(),
        "columns": columns.iter().map(|c| c.name()).collect::<Vec<_>>(),
        "rows": rows,
        "shown": shown,
    }))
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RunTag {
    /// Tag key (`dagster/partition`, `dagster/backfill`…).
    key: String,
    /// Tag value.
    value: String,
}

/// What `bdag.run_query` groups by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum GroupBy {
    Job,
    Status,
    Asset,
    Partition,
    Day,
    Tag,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RunQueryInput {
    /// Only these statuses (`failure`, `success`, `started`, `queued`, `canceled`…).
    statuses: Option<Vec<String>>,
    /// Only this job.
    job: Option<String>,
    /// Only runs with all these tags.
    tags: Option<Vec<RunTag>>,
    /// Only runs that targeted this asset (slash-joined key).
    asset: Option<String>,
    /// Only runs of this partition.
    partition: Option<String>,
    /// Created at or after (`20h`, `3d`, `2026-12-07`, `2026-12-07 14:00`).
    created_after: Option<String>,
    /// Created before.
    created_before: Option<String>,
    /// Updated at or after.
    updated_after: Option<String>,
    /// Updated before.
    updated_before: Option<String>,
    /// Group the runs instead of listing them.
    group_by: Option<GroupBy>,
    /// The tag key for `group_by: tag`.
    tag_key: Option<String>,
    /// Most rows (default 50, at most 500).
    limit: Option<u32>,
    /// Most runs scanned (default 1000, at most 5000).
    max_runs: Option<u32>,
}

/// A time argument as epoch seconds.
fn time_arg(name: &str, value: Option<&str>) -> Result<Option<i64>, ToolError> {
    value
        .map(|text| {
            parse_when(text, now())
                .map(|t| {
                    // Whole seconds suit Dagster's filters.
                    #[allow(clippy::cast_possible_truncation)]
                    let secs = t.floor() as i64;
                    secs
                })
                .ok_or_else(|| {
                    tool_error(
                        "INVALID_ARGUMENTS",
                        format!(
                            "`{name}`: `{text}` is not a time; use `20h`, `3d`, `2026-12-07` or \
                             `2026-12-07 14:00`"
                        ),
                    )
                })
        })
        .transpose()
}

#[allow(clippy::too_many_lines)] // filter, page, then list or group
async fn run_query(env: &ToolEnv, input: RunQueryInput) -> Result<Value, ToolError> {
    let mut statuses = Vec::new();
    for text in input.statuses.unwrap_or_default() {
        statuses.push(RunStatus::parse(&text).ok_or_else(|| {
            tool_error(
                "INVALID_ARGUMENTS",
                format!(
                    "unknown run status `{text}`; use one of {}",
                    RunStatus::ALL.map(RunStatus::label).join(", ")
                ),
            )
        })?);
    }
    let mut tags: Vec<(String, String)> = input
        .tags
        .unwrap_or_default()
        .into_iter()
        .map(|t| (t.key, t.value))
        .collect();
    if let Some(partition) = &input.partition {
        tags.push(("dagster/partition".to_owned(), partition.clone()));
    }
    if input.group_by == Some(GroupBy::Tag) && input.tag_key.is_none() {
        return Err(tool_error(
            "INVALID_ARGUMENTS",
            "`group_by: tag` needs `tag_key`",
        ));
    }
    let filter = RunsFilter {
        statuses,
        job_name: input.job.clone(),
        tags,
        created_after: time_arg("created_after", input.created_after.as_deref())?,
        created_before: time_arg("created_before", input.created_before.as_deref())?,
        updated_after: time_arg("updated_after", input.updated_after.as_deref())?,
        updated_before: time_arg("updated_before", input.updated_before.as_deref())?,
        ..RunsFilter::default()
    };
    let asset = input.asset.as_deref().map(AssetKey::parse);
    let max = limit(input.max_runs, 1000, 5000);
    let client = env.env().client.clone();
    let mut runs: Vec<RunSummary> = Vec::new();
    let mut cursor: Option<String> = None;
    let mut exhausted = false;
    while runs.len() < max {
        let page = client
            .runs(&filter, cursor.as_deref(), 500)
            .await
            .map_err(dagster_error)?;
        let done = page.len() < 500;
        cursor = page.last().map(|r| r.run_id.clone());
        runs.extend(page);
        if done || cursor.is_none() {
            exhausted = true;
            break;
        }
    }
    runs.truncate(max);
    if let Some(key) = &asset {
        runs.retain(|r| r.asset_selection.as_ref().is_some_and(|s| s.contains(key)));
    }
    let scanned = runs.len();
    let now = now();
    let cap = limit(input.limit, 50, 500);
    let Some(group_by) = input.group_by else {
        let rows: Vec<Value> = runs
            .iter()
            .take(cap)
            .map(|r| {
                json!([
                    r.run_id,
                    r.status.label(),
                    r.job_name,
                    when(r.creation_time),
                    r.duration(now).map(f64::round),
                    r.partition(),
                    r.asset_selection.as_ref().map_or(0, Vec::len),
                ])
            })
            .collect();
        return Ok(json!({
            "env": env.env().name,
            "scanned": scanned,
            "complete": exhausted,
            "columns": ["run_id", "status", "job", "created", "duration_secs", "partition", "assets"],
            "rows": rows,
            "truncated": scanned > rows.len(),
        }));
    };
    // Group: one row per key, with counts by status and the median duration.
    let mut groups: BTreeMap<String, Vec<&RunSummary>> = BTreeMap::new();
    for run in &runs {
        let keys: Vec<String> = match group_by {
            GroupBy::Job => vec![run.job_name.clone()],
            GroupBy::Status => vec![run.status.label().to_owned()],
            GroupBy::Partition => vec![run.partition().unwrap_or("—").to_owned()],
            GroupBy::Day => vec![
                bdag_client::models::format::timestamp(run.creation_time)
                    .chars()
                    .take(10)
                    .collect(),
            ],
            GroupBy::Tag => vec![
                input
                    .tag_key
                    .as_deref()
                    .and_then(|k| run.tag(k))
                    .unwrap_or("—")
                    .to_owned(),
            ],
            GroupBy::Asset => run.asset_selection.as_ref().map_or_else(
                || vec!["—".to_owned()],
                |s| s.iter().map(AssetKey::to_slash).collect(),
            ),
        };
        for key in keys {
            groups.entry(key).or_default().push(run);
        }
    }
    let mut rows: Vec<(usize, Value)> = groups
        .into_iter()
        .map(|(key, runs)| {
            let mut by_status: BTreeMap<String, usize> = BTreeMap::new();
            for r in &runs {
                *by_status.entry(r.status.label().to_owned()).or_default() += 1;
            }
            let mut durations: Vec<f64> = runs.iter().filter_map(|r| r.duration(now)).collect();
            durations.sort_by(f64::total_cmp);
            let median = durations.get(durations.len() / 2).map(|d| d.round());
            let latest = runs
                .iter()
                .map(|r| r.creation_time)
                .fold(f64::MIN, f64::max);
            (
                runs.len(),
                json!([key, runs.len(), by_status, median, when(latest)]),
            )
        })
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    let total = rows.len();
    let rows: Vec<Value> = rows.into_iter().take(cap).map(|(_, r)| r).collect();
    Ok(json!({
        "env": env.env().name,
        "scanned": scanned,
        "complete": exhausted,
        "columns": ["group", "runs", "by_status", "median_duration_secs", "latest"],
        "rows": rows,
        "groups": total,
        "truncated": total > rows.len(),
    }))
}

/// Kinds of `bdag.asset_events`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum EventKind {
    Materialization,
    Failure,
    Observation,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct AssetEventsInput {
    /// The assets (selection syntax, as `bdag.search_assets`; at most 200).
    selection: String,
    /// Which kinds (default: materializations and failures).
    kinds: Option<Vec<EventKind>>,
    /// At or after (`20h`, `3d`, `2026-12-07`, `2026-12-07 14:00`).
    after: Option<String>,
    /// Before.
    before: Option<String>,
    /// Most events per asset (default 20, at most 200).
    per_asset: Option<u32>,
    /// Only these metadata labels (default: all, cut to a few per event).
    metadata: Option<Vec<String>>,
    /// Most rows (default 200, at most 1000).
    limit: Option<u32>,
}

async fn asset_events(env: &ToolEnv, input: AssetEventsInput) -> Result<Value, ToolError> {
    let graph = env.graph(false).await?;
    let selection = Selection::parse(&input.selection);
    let client = env.env().client.clone();
    let candidates: Vec<AssetKey> = graph
        .select(&selection.without_live(), &|_| AssetLive::default())
        .into_iter()
        .map(|i| graph.nodes()[i].asset_key.clone())
        .collect();
    let keys: Vec<AssetKey> = if selection.needs_status() {
        let latest = fetch_latest(&client, &candidates).await?;
        let live_of = |k: &AssetKey| latest.get(k).map_or_default(AssetLatestInfo::live);
        graph
            .select(&selection, &live_of)
            .into_iter()
            .map(|i| graph.nodes()[i].asset_key.clone())
            .collect()
    } else {
        candidates
    };
    if keys.len() > 200 {
        return Err(tool_error(
            "TOO_MANY",
            format!(
                "{} assets match; narrow the selection to at most 200",
                keys.len()
            ),
        ));
    }
    let kinds = input
        .kinds
        .unwrap_or_else(|| vec![EventKind::Materialization, EventKind::Failure]);
    let selectors: Vec<&str> = kinds
        .iter()
        .map(|k| match k {
            EventKind::Materialization => "MATERIALIZATION",
            EventKind::Failure => "FAILED_TO_MATERIALIZE",
            EventKind::Observation => "OBSERVATION",
        })
        .collect();
    let at = |name: &str, v: Option<&str>| -> Result<Option<f64>, ToolError> {
        #[allow(clippy::cast_precision_loss)] // epoch seconds
        Ok(time_arg(name, v)?.map(|t| t as f64))
    };
    let per_asset = u32::try_from(limit(input.per_asset, 20, 200)).unwrap_or(20);
    let mut events = client
        .asset_events(
            &keys,
            at("after", input.after.as_deref())?,
            at("before", input.before.as_deref())?,
            per_asset,
            &selectors,
        )
        .await
        .map_err(dagster_error)?;
    events.sort_by(|a, b| b.timestamp.total_cmp(&a.timestamp));
    let total = events.len();
    let cap = limit(input.limit, 200, 1000);
    let wanted = input.metadata;
    let rows: Vec<Value> = events
        .into_iter()
        .take(cap)
        .map(|e| {
            let metadata: serde_json::Map<String, Value> = e
                .metadata
                .into_iter()
                .filter(|(label, _)| {
                    wanted
                        .as_ref()
                        .is_none_or(|w| w.iter().any(|l| l.eq_ignore_ascii_case(label)))
                })
                .take(if wanted.is_some() { usize::MAX } else { 6 })
                .map(|(label, value)| (label, json!(super::cut(&value, 200))))
                .collect();
            json!([
                e.asset.to_slash(),
                e.kind,
                when(e.timestamp),
                e.run_id,
                e.partition,
                metadata,
            ])
        })
        .collect();
    Ok(json!({
        "env": env.env().name,
        "assets": keys.len(),
        "columns": ["asset", "kind", "time", "run_id", "partition", "metadata"],
        "rows": rows,
        "total": total,
        "truncated": total > rows.len(),
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::invoke;
    use super::super::tests::{completed, env_with, failed, graph_canned};

    #[tokio::test]
    async fn queries_run_and_writes_never_leave() {
        let canned = graph_canned().with("Version", json!({"version": "1.9.0"}));
        let (env, _rx) = env_with(&canned, None);
        let out = completed(
            invoke(
                &env,
                "bdag.graphql",
                r#"{"query": "query Version { version }"}"#,
            )
            .await,
        );
        assert_eq!(out["data"]["version"], "1.9.0");
        assert_eq!(out["truncated"], false);
        let (code, message) = failed(
            invoke(
                &env,
                "bdag.graphql",
                r#"{"query": "mutation { terminateRun(runId: \"x\") { __typename } }"}"#,
            )
            .await,
        );
        assert_eq!(code, "INVALID_QUERY");
        assert!(message.contains("mutations are not allowed"), "{message}");
        assert_eq!(canned.requests().len(), 1, "the mutation was never sent");
        let (code, message) =
            failed(invoke(&env, "bdag.graphql", r#"{"query": "{ versoin }"}"#).await);
        assert_eq!(code, "INVALID_QUERY");
        assert!(message.contains("version"), "{message}");
    }

    #[tokio::test]
    async fn the_schema_is_searchable() {
        let (env, _rx) = env_with(&graph_canned(), None);
        let out = completed(
            invoke(
                &env,
                "bdag.graphql_schema",
                r#"{"query": "AssetLatestInfo"}"#,
            )
            .await,
        );
        let lines: Vec<String> = serde_json::from_value(out["schema"].clone()).unwrap();
        assert!(lines[0].contains("AssetLatestInfo"), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.contains("latestMaterialization")),
            "{lines:?}"
        );
    }

    #[tokio::test]
    async fn asset_queries_filter_by_age_and_sort() {
        let now_ms = bdag_client::models::format::now() * 1000.0;
        let ms = |hours: f64| format!("{:.0}", hours.mul_add(-3_600_000.0, now_ms));
        let canned = graph_canned().with(
            "AssetsLatest",
            json!({
                "assetsLatestInfo": [
                    {
                        "assetKey": {"path": ["bronze", "eu", "orders", "orders_raw"]},
                        "latestMaterialization": {"timestamp": ms(30.0), "runId": "r1"},
                        "unstartedRunIds": [], "inProgressRunIds": [],
                        "latestRun": {"id": "r1", "status": "SUCCESS"}
                    },
                    {
                        "assetKey": {"path": ["silver", "eu", "orders", "orders_daily"]},
                        "latestMaterialization": {"timestamp": ms(2.0), "runId": "r2"},
                        "unstartedRunIds": [], "inProgressRunIds": [],
                        "latestRun": {"id": "r2", "status": "SUCCESS"}
                    },
                    {
                        "assetKey": {"path": ["gold", "sales", "orders_all"]},
                        "latestMaterialization": null,
                        "unstartedRunIds": [], "inProgressRunIds": [],
                        "latestRun": null
                    }
                ],
                "assetsOrError": {"__typename": "AssetConnection", "nodes": []}
            }),
        );
        let (env, _rx) = env_with(&canned, None);
        let out = completed(
            invoke(
                &env,
                "bdag.asset_query",
                r#"{"selection": "materialized:>20h",
                    "columns": ["key", "hours_since_materialized", "last_run_status"],
                    "sort": "hours_since_materialized", "descending": true}"#,
            )
            .await,
        );
        assert_eq!(out["total"], 2, "{out}");
        assert_eq!(
            out["columns"],
            json!(["key", "hours_since_materialized", "last_run_status"])
        );
        // 30 hours ago first; never materialized (null) last.
        assert_eq!(out["rows"][0][0], "bronze/eu/orders/orders_raw");
        assert_eq!(out["rows"][0][1], 30.0);
        assert_eq!(out["rows"][0][2], "success");
        assert_eq!(out["rows"][1][0], "gold/sales/orders_all");
        assert_eq!(out["rows"][1][1], json!(null));
    }

    #[tokio::test]
    async fn run_queries_filter_by_time_and_group() {
        let run = |id: &str, status: &str, job: &str| {
            json!({
                "runId": id, "status": status, "jobName": job, "creationTime": 1.8e9,
                "startTime": 1.8e9, "endTime": 1.8e9 + 60.0, "tags": [], "canTerminate": false
            })
        };
        let canned = graph_canned().with(
            "Runs",
            json!({"runsOrError": {"__typename": "Runs", "results": [
                run("r1", "SUCCESS", "nightly"),
                run("r2", "FAILURE", "nightly"),
                run("r3", "SUCCESS", "bills"),
            ]}}),
        );
        let (env, _rx) = env_with(&canned, None);
        let out = completed(
            invoke(
                &env,
                "bdag.run_query",
                r#"{"created_after": "20h", "group_by": "job"}"#,
            )
            .await,
        );
        assert_eq!(out["rows"][0][0], "nightly");
        assert_eq!(out["rows"][0][1], 2);
        assert_eq!(out["rows"][0][2]["failure"], 1);
        assert_eq!(out["rows"][0][3], 60.0);
        let (_, vars) = canned
            .requests()
            .into_iter()
            .find(|(op, _)| op == "Runs")
            .unwrap();
        let after = vars["filter"]["createdAfter"].as_f64().unwrap();
        let expected = bdag_client::models::format::now() - 72_000.0;
        assert!((after - expected).abs() < 5.0, "{after} vs {expected}");
        let (code, _) =
            failed(invoke(&env, "bdag.run_query", r#"{"created_after": "whenever"}"#).await);
        assert_eq!(code, "INVALID_ARGUMENTS");
    }

    #[tokio::test]
    async fn asset_events_list_what_happened_with_metadata() {
        let canned = graph_canned().with(
            "AssetEvents",
            json!({"assetsOrError": {"__typename": "AssetConnection", "nodes": [{
                "key": {"path": ["gold", "sales", "orders_all"]},
                "assetEventHistory": {"results": [
                    {"__typename": "MaterializationEvent", "timestamp": "1800000000000",
                     "runId": "r1", "partition": null, "metadataEntries": [
                        {"__typename": "IntMetadataEntry", "label": "rows", "intValue": 42}
                     ]},
                    {"__typename": "FailedToMaterializeEvent", "timestamp": "1799990000000",
                     "runId": "r0", "partition": null}
                ]}
            }]}}),
        );
        let (env, _rx) = env_with(&canned, None);
        let out = completed(
            invoke(
                &env,
                "bdag.asset_events",
                r#"{"selection": "key:gold/*", "after": "2d"}"#,
            )
            .await,
        );
        assert_eq!(out["rows"][0][1], "materialization");
        assert_eq!(out["rows"][0][5]["rows"], "42");
        assert_eq!(out["rows"][1][1], "failure");
        let (_, vars) = canned
            .requests()
            .into_iter()
            .find(|(op, _)| op == "AssetEvents")
            .unwrap();
        assert_eq!(
            vars["types"],
            json!(["MATERIALIZATION", "FAILED_TO_MATERIALIZE"])
        );
        assert!(vars["after"].is_string());
    }

    /// The stale-assets example: find what feeds the silver payments assets and
    /// has not materialized in 20 hours, show it, and launch it, as the
    /// model's tool calls would go.
    #[tokio::test]
    async fn stale_sources_are_found_shown_and_launched() {
        use super::super::tests::node;
        use bdag_assistant_models::{AssistantEvent, HostQuery, Screen, Target};
        let now_ms = bdag_client::models::format::now() * 1000.0;
        let ago = |hours: f64| json!({"timestamp": format!("{:.0}", hours.mul_add(-3_600_000.0, now_ms)), "runId": "r"});
        let latest = |key: &str, at: serde_json::Value| {
            json!({
                "assetKey": {"path": key.split('/').collect::<Vec<_>>()},
                "latestMaterialization": at,
                "unstartedRunIds": [], "inProgressRunIds": [], "latestRun": null
            })
        };
        let canned = bdag_client::testing::Canned::new()
            .with(
                "AssetGraph",
                json!({"assetNodes": [
                    node("source/eu/payments/raw", "analytics", &[], false),
                    node("silver/eu/payments/snapshot", "analytics", &["source/eu/payments/raw"], false),
                    node("source/us/payments/raw", "ingest_us", &[], false),
                    node("silver/us/payments/snapshot", "ingest_us", &["source/us/payments/raw"], false),
                    node("source/apac/payments/raw", "analytics", &[], false),
                    node("silver/apac/payments/snapshot", "analytics", &["source/apac/payments/raw"], false),
                    node("source/apac/refunds/raw", "analytics", &[], false),
                ]}),
            )
            .with(
                "AssetsLatest",
                json!({
                    "assetsLatestInfo": [
                        latest("source/eu/payments/raw", ago(30.0)),
                        latest("silver/eu/payments/snapshot", ago(25.0)),
                        latest("source/us/payments/raw", serde_json::Value::Null),
                        latest("silver/us/payments/snapshot", ago(1.0)),
                        latest("source/apac/payments/raw", ago(2.0)),
                        latest("silver/apac/payments/snapshot", ago(3.0)),
                        latest("source/apac/refunds/raw", ago(90.0)),
                    ],
                    "assetsOrError": {"__typename": "AssetConnection", "nodes": []}
                }),
            );
        let (env, mut rx) = env_with(&canned, None);
        // The app: navigation succeeds, the launch is confirmed.
        let host = tokio::spawn(async move {
            let mut seen = Vec::new();
            while let Some(AssistantEvent::Host(request)) = rx.recv().await {
                let answer = match &request.query {
                    HostQuery::Open(_) => json!({"opened": "Assets tab"}),
                    HostQuery::Launch(_) => json!({"ok": true, "result": "runs a1, b2"}),
                    _ => json!(null),
                };
                seen.push(request.query);
                let _ = request.reply.send(Ok(answer));
            }
            seen
        });
        // 1. Find and show them.
        let selection = r#"*key:\"silver/*/payments/*\" materialized:>20h"#;
        let found = completed(
            invoke(
                &env,
                "bdag.asset_query",
                &format!(
                    r#"{{"selection": "{selection}", "columns": ["key", "location", "hours_since_materialized"],
                        "sort": "key", "show": true}}"#
                ),
            )
            .await,
        );
        let keys: Vec<String> = found["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r[0].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            keys,
            [
                "silver/eu/payments/snapshot",
                "source/eu/payments/raw",
                "source/us/payments/raw"
            ],
            "{found}"
        );
        assert_eq!(found["rows"][2][1], "ingest_us");
        assert_eq!(found["rows"][2][2], json!(null), "never materialized");
        // 2. Launch them (two code locations: the app makes one run each).
        let launched = completed(
            invoke(
                &env,
                "bdag.materialize",
                &json!({ "assets": keys }).to_string(),
            )
            .await,
        );
        assert_eq!(launched["result"]["result"], "runs a1, b2");
        drop(env);
        let seen = host.await.unwrap();
        let [
            HostQuery::Open(Target::Screen { screen, filter }),
            HostQuery::Launch(request),
        ] = seen.as_slice()
        else {
            panic!("expected show then launch, got {seen:?}");
        };
        assert_eq!(*screen, Screen::Assets);
        assert_eq!(
            filter.as_deref(),
            Some(r#"*key:"silver/*/payments/*" materialized:>20h"#)
        );
        assert_eq!(request.assets.len(), 3);
    }

    /// The stale-assets example's queries against a real env:
    /// `BDAG_PREVIEW_ENV=<env> cargo test -p bdag_assistant live_stale_asset_queries -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs network access to a Dagster env"]
    async fn live_stale_asset_queries() {
        let loaded = bdag_config::load().expect("config");
        let name = std::env::var("BDAG_PREVIEW_ENV").ok();
        let (env_name, profile) = loaded.env(name.as_deref()).expect("env");
        let client = bdag_client::Client::for_env(&profile).expect("client");
        let (events, _rx) = tokio::sync::mpsc::unbounded_channel();
        let env = super::super::ToolEnv::new(
            crate::EnvContext {
                name: env_name,
                profile,
                client,
                source: bdag_config::source_path(&loaded.config),
            },
            events,
        );
        let found = completed(
            invoke(
                &env,
                "bdag.asset_query",
                r#"{"selection": "*key:\"silver/*/payments/*\" materialized:>20h",
                    "columns": ["key", "location", "hours_since_materialized", "last_run_status"],
                    "sort": "hours_since_materialized", "descending": true, "limit": 8}"#,
            )
            .await,
        );
        println!(
            "stale assets: {} (of the selection)",
            found["total"]
        );
        for row in found["rows"].as_array().unwrap() {
            println!("  {row}");
        }
        let runs = completed(
            invoke(
                &env,
                "bdag.run_query",
                r#"{"created_after": "20h", "group_by": "status"}"#,
            )
            .await,
        );
        println!("runs in 20h by status: {}", runs["rows"]);
        let schema = completed(
            invoke(
                &env,
                "bdag.graphql_schema",
                r#"{"query": "freshness", "limit": 5}"#,
            )
            .await,
        );
        println!("schema lines about freshness: {}", schema["schema"]);
    }
}
