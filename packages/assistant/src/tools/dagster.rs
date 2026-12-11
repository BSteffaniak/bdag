//! Read tools over the Dagster GraphQL API and the app's screen.

use std::collections::BTreeMap;

use bdag_assistant_models::{HostQuery, Screen, Target};
use bdag_client::RunsFilter;
use bdag_client::models::format::{ago, clock, duration, now, timestamp};
use bdag_client::models::{
    AssetKey, AssetLatestInfo, AssetLive, AssetNode, InstigationStatus, InstigationType,
    Instigator, LogLevel, MaterializationSummary, PartitionState, RunEvent, RunStatus, RunSummary,
    StepStatus, TickStatus,
};
use bdag_graph::{AssetGraph, Direction, Selection, fuzzy_score};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    NoInput, ToolEnv, ToolError, ToolSpec, cut, dagster_error, limit, run, schema, tool_error,
};

pub(super) const SPECS: [ToolSpec; 16] = [
    ToolSpec {
        name: "read_screen",
        description: "What the user is looking at in bdag: env (and whether it is protected), \
                      tab, filter, selected asset/run/sensor/backfill, detail view, a few \
                      visible rows and facts about the selection.",
        read_only: true,
        schema: schema::<NoInput>,
    },
    ToolSpec {
        name: "open",
        description: "Navigate the user's bdag screen to an asset, run, sensor/schedule, \
                      backfill, code location, or a tab with a filter. Only moves the view.",
        read_only: true,
        schema: schema::<OpenInput>,
    },
    ToolSpec {
        name: "search_assets",
        description: "Find assets with Dagster's selection syntax (`key:*orders*`, \
                      `group:x`, `code_location:analytics`, `kind:dbt`, `status:failed`, \
                      `health:unhealthy` (failing checks or overdue), \
                      `materialized:>20h` (not materialized in 20 hours, or never), \
                      `materialized:<1d`, `materialized:never`, \
                      `partitioned`, `tag:k=v`, `owner:x`, `column:name`, `column_tag:k`, \
                      `table_name:x`, `changed_in_branch:any`, `+key` upstream, `key+` \
                      downstream, `roots(...)`, `sinks(...)`, `(a or b) and not c`) or \
                      plain words (fuzzy-matched against keys), and `@label` for one of \
                      the user's saved filters (bdag.saved_filters lists them). A term \
                      bdag does not understand is refused with the reason. Returns key, group, code \
                      location, whether each is partitioned, its status and when it was last \
                      materialized.",
        read_only: true,
        schema: schema::<SearchInput>,
    },
    ToolSpec {
        name: "saved_filters",
        description: "The user's saved asset filters: label and selection. `@label` in any \
                      selection means that filter, so \"run my stale-silver assets\" is \
                      `@stale-silver`.",
        read_only: true,
        schema: schema::<NoInput>,
    },
    ToolSpec {
        name: "get_asset",
        description: "One asset: definition (group, location, op, jobs, partitions, \
                      upstream/downstream keys, owners, automation condition), live status \
                      (latest materialization, latest run, runs in progress), partition counts \
                      and recent materialization/observation events.",
        read_only: true,
        schema: schema::<KeyInput>,
    },
    ToolSpec {
        name: "asset_lineage",
        description: "Assets upstream and/or downstream of an asset, with their distance, up \
                      to a depth (default 2).",
        read_only: true,
        schema: schema::<LineageInput>,
    },
    ToolSpec {
        name: "partition_status",
        description: "A partitioned asset's partitions: counts by state (materialized, failed, \
                      materializing, missing) and the failed, materializing and missing keys \
                      (capped).",
        read_only: true,
        schema: schema::<PartitionInput>,
    },
    ToolSpec {
        name: "list_runs",
        description: "Recent runs, newest first, filtered by status (failure, success, \
                      started, queued, canceled…), job, tags, asset, and partition. \
                      With an asset, runs come from its recent materialization and \
                      failure events plus its in-progress, queued and latest runs.",
        read_only: true,
        schema: schema::<ListRunsInput>,
    },
    ToolSpec {
        name: "get_run",
        description: "One run: status, job, timing, tags, partition, and every step's status \
                      and duration (failed steps first). Optionally its run config.",
        read_only: true,
        schema: schema::<RunInput>,
    },
    ToolSpec {
        name: "run_logs",
        description: "A run's event log, errors first: every failure with its error and \
                      cause, then events filtered by minimum level, step, errors only, and \
                      text. Pages with `cursor`.",
        read_only: true,
        schema: schema::<RunLogsInput>,
    },
    ToolSpec {
        name: "compute_logs",
        description: "Captured stdout/stderr of a run step (the tail). Give the step key; the \
                      compute-log file key is found from the run's events.",
        read_only: true,
        schema: schema::<ComputeLogsInput>,
    },
    ToolSpec {
        name: "list_instigators",
        description: "Sensors and schedules: status, code location, last tick (with skip \
                      reason or error), next tick and cron.",
        read_only: true,
        schema: schema::<ListInstigatorsInput>,
    },
    ToolSpec {
        name: "instigator_ticks",
        description: "Recent ticks of one sensor or schedule: status, time, runs requested, \
                      skip reason and error.",
        read_only: true,
        schema: schema::<TicksInput>,
    },
    ToolSpec {
        name: "list_backfills",
        description: "Recent backfills: status, target, partition progress (done, failed, in \
                      progress, targeted) and who launched them.",
        read_only: true,
        schema: schema::<ListBackfillsInput>,
    },
    ToolSpec {
        name: "backfill_status",
        description: "One backfill: status, progress per asset, partition counts by run \
                      status, error, and tags.",
        read_only: true,
        schema: schema::<IdInput>,
    },
    ToolSpec {
        name: "location_status",
        description: "Code locations: loading state, load errors, last update, repositories \
                      and Dagster library versions.",
        read_only: true,
        schema: schema::<LocationInput>,
    },
];

pub(super) async fn call(
    env: &ToolEnv,
    name: &str,
    arguments: Value,
) -> Option<Result<Value, ToolError>> {
    Some(match name {
        "read_screen" => run(arguments, |_: NoInput| env.host(HostQuery::Screen)).await,
        "open" => run(arguments, |input| open(env, input)).await,
        "search_assets" => run(arguments, |input| search_assets(env, input)).await,
        "saved_filters" => {
            run(arguments, |_: NoInput| async {
                Ok::<_, ToolError>(env.saved_filters())
            })
            .await
        }
        "get_asset" => run(arguments, |input| get_asset(env, input)).await,
        "asset_lineage" => run(arguments, |input| asset_lineage(env, input)).await,
        "partition_status" => run(arguments, |input| partition_status(env, input)).await,
        "list_runs" => run(arguments, |input| list_runs(env, input)).await,
        "get_run" => run(arguments, |input| get_run(env, input)).await,
        "run_logs" => run(arguments, |input| run_logs(env, input)).await,
        "compute_logs" => run(arguments, |input| compute_logs(env, input)).await,
        "list_instigators" => run(arguments, |input| list_instigators(env, input)).await,
        "instigator_ticks" => run(arguments, |input| instigator_ticks(env, input)).await,
        "list_backfills" => run(arguments, |input| list_backfills(env, input)).await,
        "backfill_status" => run(arguments, |input| backfill_status(env, input)).await,
        "location_status" => run(arguments, |input| location_status(env, input)).await,
        _ => return None,
    })
}

/// `2026-12-07 14:03:22 (5m ago)`.
pub(super) fn when(secs: f64) -> String {
    format!("{} ({})", timestamp(secs), ago(secs, now()))
}

// --- Screen -----------------------------------------------------------------

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum TargetKind {
    Asset,
    Run,
    Instigator,
    Backfill,
    Location,
    Screen,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ScreenInput {
    Assets,
    Runs,
    Automation,
    Backfills,
    Locations,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct OpenInput {
    /// What to open.
    kind: TargetKind,
    /// Asset key (slash-joined), for `asset`.
    key: Option<String>,
    /// Run id, for `run`.
    run_id: Option<String>,
    /// Sensor/schedule or code location name, for `instigator` and `location`.
    name: Option<String>,
    /// Code location of a sensor/schedule (when the name is not unique).
    location: Option<String>,
    /// Backfill id, for `backfill`.
    id: Option<String>,
    /// The tab, for `screen`.
    screen: Option<ScreenInput>,
    /// Filter text typed into the tab, for `screen`.
    filter: Option<String>,
}

fn required(value: Option<String>, field: &str, kind: &str) -> Result<String, ToolError> {
    value.filter(|v| !v.trim().is_empty()).ok_or_else(|| {
        tool_error(
            "INVALID_ARGUMENTS",
            format!("`{field}` is required for {kind}"),
        )
    })
}

async fn open(env: &ToolEnv, input: OpenInput) -> Result<Value, ToolError> {
    let target = match input.kind {
        TargetKind::Asset => Target::Asset {
            key: required(input.key, "key", "asset")?,
        },
        TargetKind::Run => Target::Run {
            run_id: required(input.run_id, "run_id", "run")?,
        },
        TargetKind::Instigator => Target::Instigator {
            name: required(input.name, "name", "instigator")?,
            location: input.location,
        },
        TargetKind::Backfill => Target::Backfill {
            id: required(input.id, "id", "backfill")?,
        },
        TargetKind::Location => Target::Location {
            name: required(input.name, "name", "location")?,
        },
        TargetKind::Screen => Target::Screen {
            screen: match input.screen {
                Some(ScreenInput::Assets) | None => Screen::Assets,
                Some(ScreenInput::Runs) => Screen::Runs,
                Some(ScreenInput::Automation) => Screen::Automation,
                Some(ScreenInput::Backfills) => Screen::Backfills,
                Some(ScreenInput::Locations) => Screen::Locations,
            },
            filter: input.filter,
        },
    };
    env.host(HostQuery::Open(target)).await
}

// --- Assets -------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
struct SearchInput {
    /// Selection syntax or plain words.
    query: String,
    /// Include each result's status and last materialization (default
    /// true).
    include_status: Option<bool>,
    /// Most assets returned (default 50, at most 200).
    limit: Option<u32>,
    /// Reload the asset graph first (after a deploy).
    refresh: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct KeyInput {
    /// Asset key, slash-joined (`silver/eu/orders/orders_daily`).
    key: String,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum LineageDirection {
    Upstream,
    Downstream,
    Both,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct LineageInput {
    /// Asset key, slash-joined.
    key: String,
    /// Which way (default both).
    direction: Option<LineageDirection>,
    /// Hops (default 2, at most 10).
    depth: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct PartitionInput {
    /// Asset key, slash-joined.
    key: String,
    /// Most keys listed per state (default 100, at most 1000).
    max_keys: Option<u32>,
}

fn asset_entry(node: &AssetNode) -> Value {
    let mut entry = json!({
        "key": node.asset_key.to_slash(),
        "group": node.group_name,
        "location": node.repository.location.name,
        "partitioned": node.is_partitioned,
    });
    if !node.kinds.is_empty() {
        entry["kinds"] = json!(node.kinds);
    }
    entry
}

/// The closest keys to `query`, for "did you mean".
fn suggestions(graph: &AssetGraph, query: &str, count: usize) -> Vec<String> {
    let mut scored: Vec<(i64, &AssetNode)> = graph
        .nodes()
        .iter()
        .filter_map(|node| fuzzy_score(query, &node.asset_key.to_slash()).map(|s| (s, node)))
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.asset_key.cmp(&b.1.asset_key))
    });
    scored
        .into_iter()
        .take(count)
        .map(|(_, node)| node.asset_key.to_slash())
        .collect()
}

async fn find_asset(
    env: &ToolEnv,
    key: &str,
) -> Result<(std::sync::Arc<AssetGraph>, AssetKey), ToolError> {
    let graph = env.graph(false).await?;
    let key = AssetKey::parse(key);
    if graph.get(&key).is_some() {
        return Ok((graph, key));
    }
    let close = suggestions(&graph, &key.to_slash(), 5);
    Err(tool_error(
        "NOT_FOUND",
        if close.is_empty() {
            format!("no asset `{key}` in env {}", env.env().name)
        } else {
            format!(
                "no asset `{key}` in env {}; did you mean: {}",
                env.env().name,
                close.join(", ")
            )
        },
    ))
}

async fn search_assets(env: &ToolEnv, input: SearchInput) -> Result<Value, ToolError> {
    let graph = env.graph(input.refresh.unwrap_or(false)).await?;
    let selection = parse_selection(env, &input.query)?;
    let client = env.env().client.clone();
    let schemas = schemas_for(&client, &selection).await?;
    // Live data for what could match (the selection without its live terms).
    let mut latest: BTreeMap<AssetKey, AssetLatestInfo> = if selection.needs_status() {
        let candidates: Vec<AssetKey> = graph
            .select(&selection.without_live(), &|_| AssetLive::default())
            .into_iter()
            .map(|i| graph.nodes()[i].asset_key.clone())
            .collect();
        fetch_latest(&client, &candidates).await?
    } else {
        BTreeMap::new()
    };
    let status = |key: &AssetKey| latest.get(key).map_or_default(AssetLatestInfo::live);
    let facts = bdag_graph::Facts {
        live: &status,
        schemas: &schemas,
    };
    let mut matched: Vec<&AssetNode> = graph
        .select_with(&selection, &facts)
        .into_iter()
        .map(|i| &graph.nodes()[i])
        .collect();
    let mut mode = "selection";
    if matched.is_empty()
        && !input.query.trim().is_empty()
        && !selection.needs_status()
        && !selection.needs_schema()
    {
        mode = "fuzzy";
        let keys = suggestions(&graph, &input.query, 200);
        matched = keys
            .iter()
            .filter_map(|key| graph.get(&AssetKey::parse(key)))
            .collect();
    }
    let total = matched.len();
    let cap = limit(input.limit, 50, 200);
    let page: Vec<&AssetNode> = matched.into_iter().take(cap).collect();
    // Status and last materialization for the page, when not fetched yet.
    if input.include_status.unwrap_or(true) {
        let missing: Vec<AssetKey> = page
            .iter()
            .filter(|n| !latest.contains_key(&n.asset_key))
            .map(|n| n.asset_key.clone())
            .collect();
        // Best effort: the results stand without it.
        if let Ok(more) = fetch_latest(&client, &missing).await {
            latest.extend(more);
        }
    }
    let assets: Vec<Value> = page
        .into_iter()
        .map(|node| {
            let mut entry = asset_entry(node);
            if let Some(info) = latest.get(&node.asset_key) {
                entry["status"] = json!(format!("{:?}", info.status()).to_lowercase());
                entry["last_materialized"] = json!(
                    info.latest_materialization
                        .as_ref()
                        .and_then(MaterializationSummary::epoch_secs)
                        .map(when)
                );
            }
            entry
        })
        .collect();
    Ok(json!({
        "env": env.env().name,
        "match": mode,
        "total": total,
        "truncated": total > assets.len(),
        "assets": assets,
    }))
}

/// Latest info for `keys`, in batches the server handles comfortably.
pub(super) async fn fetch_latest(
    client: &bdag_client::Client,
    keys: &[AssetKey],
) -> Result<BTreeMap<AssetKey, AssetLatestInfo>, ToolError> {
    let mut out = BTreeMap::new();
    for chunk in keys.chunks(LATEST_BATCH) {
        for info in client.assets_latest(chunk).await.map_err(dagster_error)? {
            out.insert(info.asset_key.clone(), info);
        }
    }
    Ok(out)
}

/// Assets per latest-info request.
const LATEST_BATCH: usize = 400;

/// Parse a selection, refusing one with terms bdag does not understand
/// (they would silently select nothing).
pub(super) fn parse_selection(env: &ToolEnv, text: &str) -> Result<Selection, ToolError> {
    let filters = env.saved_filters();
    let lookup = |label: &str| filters.get(label).cloned();
    let (expanded, mut problems) =
        bdag_config_models::filters::expand_references(text, &lookup, true);
    let selection = Selection::parse(&expanded);
    problems.extend(selection.problems().iter().cloned());
    if problems.is_empty() {
        Ok(selection)
    } else {
        Err(tool_error(
            "BAD_SELECTION",
            format!("in `{text}`: {}", problems.join("; ")),
        ))
    }
}

/// The keys a selection picks, fetching the live status (for the
/// candidates) and schemas it needs.
pub(super) async fn selected_keys(
    client: &bdag_client::Client,
    graph: &AssetGraph,
    selection: &Selection,
) -> Result<Vec<AssetKey>, ToolError> {
    let candidates: Vec<AssetKey> = graph
        .select(&selection.without_live(), &|_| AssetLive::default())
        .into_iter()
        .map(|i| graph.nodes()[i].asset_key.clone())
        .collect();
    if !selection.needs_status() && !selection.needs_schema() {
        return Ok(candidates);
    }
    let latest = if selection.needs_status() {
        fetch_latest(client, &candidates).await?
    } else {
        BTreeMap::new()
    };
    let schemas = schemas_for(client, selection).await?;
    let live_of = |k: &AssetKey| latest.get(k).map_or_default(AssetLatestInfo::live);
    let facts = bdag_graph::Facts {
        live: &live_of,
        schemas: &schemas,
    };
    Ok(graph
        .select_with(selection, &facts)
        .into_iter()
        .map(|i| graph.nodes()[i].asset_key.clone())
        .collect())
}

/// Table schemas when the selection has `column:`, `column_tag:` or
/// `table_name:` terms (none otherwise).
pub(super) async fn schemas_for(
    client: &bdag_client::Client,
    selection: &Selection,
) -> Result<BTreeMap<AssetKey, bdag_client::models::AssetSchema>, ToolError> {
    if selection.needs_schema() {
        client.asset_schemas().await.map_err(dagster_error)
    } else {
        Ok(BTreeMap::new())
    }
}

async fn get_asset(env: &ToolEnv, input: KeyInput) -> Result<Value, ToolError> {
    let (graph, key) = find_asset(env, &input.key).await?;
    let node = graph
        .get(&key)
        .cloned()
        .ok_or_else(|| tool_error("NOT_FOUND", "asset vanished"))?;
    let client = env.env().client.clone();
    let mut out = asset_entry(&node);
    out["env"] = json!(env.env().name);
    out["repository"] = json!(node.repository.name);
    out["op_name"] = json!(node.op_name);
    out["description"] = json!(node.description.as_deref().map(|d| cut(d, 1000)));
    out["jobs"] = json!(node.job_names);
    out["materializable"] = json!(node.is_materializable);
    out["observable"] = json!(node.is_observable);
    out["partitions"] = json!(node.partition_definition.as_ref().map(|p| json!({
        "type": p.kind, "description": p.description, "dynamic_name": p.name,
    })));
    let keys = |keys: &[AssetKey]| -> Value {
        json!({
            "count": keys.len(),
            "keys": keys.iter().take(50).map(AssetKey::to_slash).collect::<Vec<_>>(),
        })
    };
    out["upstream"] = keys(&node.dependency_keys);
    out["downstream"] = keys(&node.depended_by_keys);
    out["owners"] = json!(
        node.owners
            .iter()
            .map(bdag_client::models::Owner::display)
            .collect::<Vec<_>>()
    );
    out["automation_condition"] = json!(
        node.automation_condition
            .as_ref()
            .and_then(|a| a.label.clone())
    );
    match client.assets_latest(std::slice::from_ref(&key)).await {
        Ok(latest) => {
            if let Some(info) = latest.first() {
                out["status"] = json!(format!("{:?}", info.status()).to_lowercase());
                out["latest_materialization"] =
                    json!(info.latest_materialization.as_ref().map(|m| json!({
                        "time": m.epoch_secs().map(when),
                        "run_id": m.run_id,
                        "partition": m.partition,
                    })));
                out["latest_run"] = json!(info.latest_run.as_ref().map(|r| json!({
                    "run_id": r.id, "status": r.status.label(),
                })));
                out["in_progress_run_ids"] = json!(info.in_progress_run_ids);
                out["queued_run_ids"] = json!(info.unstarted_run_ids);
                if let Some(h) = &info.health {
                    out["health"] = json!({
                        "overall": h.asset_health.label(),
                        "materialization": h.materialization_status.label(),
                        "checks": h.asset_checks_status.label(),
                        "freshness": h.freshness_status.label(),
                        "problems": h.problems(),
                    });
                }
            }
        }
        Err(error) => out["status_error"] = json!(error.to_string()),
    }
    match client.asset_detail(&key, 10).await {
        Ok(detail) => {
            out["partition_stats"] = json!(detail.partition_stats.map(|s| json!({
                "partitions": s.num_partitions,
                "materialized": s.num_materialized,
                "failed": s.num_failed,
                "materializing": s.num_materializing,
                "missing": s.num_missing(),
            })));
            health_facts(&detail, &mut out);
            out["recent_events"] = json!(
                detail
                    .events
                    .iter()
                    .map(|e| json!({
                        "type": e.typename.trim_start_matches("Asset").to_lowercase(),
                        "time": e.epoch_secs().map(when),
                        "run_id": e.run_id,
                        "partition": e.partition,
                        "step": e.step_key,
                        "description": e.description.as_deref().map(|d| cut(d, 300)),
                        "metadata": e.metadata_entries.iter().take(10)
                            .map(|m| (m.label.clone(), cut(&m.value(), 200)))
                            .collect::<BTreeMap<_, _>>(),
                    }))
                    .collect::<Vec<_>>()
            );
        }
        Err(error) => out["events_error"] = json!(error.to_string()),
    }
    Ok(out)
}

/// Staleness, freshness and checks from an asset's detail, into `out`.
fn health_facts(detail: &bdag_client::AssetDetail, out: &mut Value) {
    out["stale_status"] = json!(detail.stale.map(|s| format!("{s:?}").to_lowercase()));
    out["stale_causes"] = json!(
        detail
            .stale_causes
            .iter()
            .take(10)
            .map(|c| json!({
                "category": c.category,
                "reason": c.reason,
                "dependency": c.dependency.as_ref().map(AssetKey::to_slash),
            }))
            .collect::<Vec<_>>()
    );
    out["freshness"] = json!({
        "policy": detail.freshness.policy,
        "minutes_late": detail.freshness.minutes_late,
    });
    out["checks"] = json!(
        detail
            .checks
            .iter()
            .map(|c| {
                let e = c.execution_for_latest_materialization.as_ref();
                json!({
                    "name": c.name,
                    "blocking": c.blocking,
                    "status": e.map(|e| format!("{:?}", e.status).to_lowercase()),
                    "severity": e.and_then(|e| e.evaluation.as_ref()).map(|v| v.severity.clone()),
                    "message": e
                        .and_then(|e| e.evaluation.as_ref())
                        .and_then(|v| v.description.as_deref())
                        .map(|d| cut(d, 300)),
                    "run_id": e.map(|e| e.run_id.clone()),
                    "time": e.map(|e| when(e.timestamp)),
                })
            })
            .collect::<Vec<_>>()
    );
}

async fn asset_lineage(env: &ToolEnv, input: LineageInput) -> Result<Value, ToolError> {
    let (graph, key) = find_asset(env, &input.key).await?;
    let depth = limit(input.depth, 2, 10);
    let direction = input.direction.unwrap_or(LineageDirection::Both);
    let walk = |direction: Direction| -> Value {
        let found = graph.walk(&key, direction, Some(depth));
        let total = found.len();
        let assets: Vec<Value> = found
            .iter()
            .take(200)
            .map(|(distance, key)| {
                graph.get(key).map_or_else(
                    || json!({"key": key.to_slash(), "distance": distance, "external": true}),
                    |node| {
                        let mut entry = asset_entry(node);
                        entry["distance"] = json!(distance);
                        entry
                    },
                )
            })
            .collect();
        json!({"total": total, "truncated": total > assets.len(), "assets": assets})
    };
    let mut out = json!({"key": key.to_slash(), "depth": depth});
    if matches!(
        direction,
        LineageDirection::Upstream | LineageDirection::Both
    ) {
        out["upstream"] = walk(Direction::Upstream);
    }
    if matches!(
        direction,
        LineageDirection::Downstream | LineageDirection::Both
    ) {
        out["downstream"] = walk(Direction::Downstream);
    }
    Ok(out)
}

async fn partition_status(env: &ToolEnv, input: PartitionInput) -> Result<Value, ToolError> {
    let key = AssetKey::parse(&input.key);
    let statuses = env
        .env()
        .client
        .asset_partitions(&key)
        .await
        .map_err(dagster_error)?;
    let cap = limit(input.max_keys, 100, 1000);
    let mut by_state: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for status in &statuses {
        let state = match status.state {
            PartitionState::Materialized => "materialized",
            PartitionState::Failed => "failed",
            PartitionState::Materializing => "materializing",
            PartitionState::Missing => "missing",
        };
        by_state.entry(state).or_default().push(&status.key);
    }
    let counts: BTreeMap<&str, usize> = by_state.iter().map(|(k, v)| (*k, v.len())).collect();
    let keys = |state: &str| -> Value {
        let list = by_state.get(state).cloned().unwrap_or_default();
        json!({
            "count": list.len(),
            "keys": list.iter().take(cap).collect::<Vec<_>>(),
            "truncated": list.len() > cap,
        })
    };
    Ok(json!({
        "key": key.to_slash(),
        "total": statuses.len(),
        "counts": counts,
        "failed": keys("failed"),
        "materializing": keys("materializing"),
        "missing": keys("missing"),
    }))
}

// --- Runs ---------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
struct TagInput {
    /// Tag key (`dagster/partition`, `dagster/backfill`…).
    key: String,
    /// Tag value.
    value: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ListRunsInput {
    /// Only these statuses (`failure`, `success`, `started`, `queued`, `canceled`…).
    statuses: Option<Vec<String>>,
    /// Only this job.
    job: Option<String>,
    /// Only runs with all these tags.
    tags: Option<Vec<TagInput>>,
    /// Only runs that touched this asset key (slash-joined): found through
    /// its recent materialization/failure events and latest info, not by
    /// scanning all runs.
    asset: Option<String>,
    /// Only runs of this partition (the `dagster/partition` tag).
    partition: Option<String>,
    /// Most runs (default 20, at most 100).
    limit: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RunInput {
    /// Run id.
    run_id: String,
    /// Include the run config YAML (capped).
    include_config: Option<bool>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum LevelInput {
    Debug,
    Info,
    Warning,
    Error,
    Critical,
}

impl From<LevelInput> for LogLevel {
    fn from(level: LevelInput) -> Self {
        match level {
            LevelInput::Debug => Self::Debug,
            LevelInput::Info => Self::Info,
            LevelInput::Warning => Self::Warning,
            LevelInput::Error => Self::Error,
            LevelInput::Critical => Self::Critical,
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RunLogsInput {
    /// Run id.
    run_id: String,
    /// Continue after this cursor (from a previous call's `next_cursor`).
    cursor: Option<String>,
    /// Only events at or above this level.
    min_level: Option<LevelInput>,
    /// Only events of steps whose key contains this.
    step: Option<String>,
    /// Only failures and errors.
    errors_only: Option<bool>,
    /// Only events whose message or error contains this (case-insensitive).
    search: Option<String>,
    /// Most events listed (default 200, at most 1000).
    limit: Option<u32>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum StreamInput {
    Stdout,
    Stderr,
    Both,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ComputeLogsInput {
    /// Run id.
    run_id: String,
    /// Step key.
    step: Option<String>,
    /// Compute-log file key, when known (else found from the step).
    file_key: Option<String>,
    /// Which stream (default both).
    stream: Option<StreamInput>,
    /// Most bytes per stream, from the end (default 16384, at most 65536).
    max_bytes: Option<u32>,
}

fn run_entry(run: &RunSummary, now: f64) -> Value {
    let mut entry = json!({
        "run_id": run.run_id,
        "status": run.status.label(),
        "job": run.job_name,
        "created": when(run.creation_time),
        "duration": run.duration(now).map(duration),
        "partition": run.partition(),
        "launched_by": run.launched_by(),
        "target": cut(&run.target(), 200),
    });
    if let Some(root) = run.root_run_id.as_ref().filter(|root| **root != run.run_id) {
        entry["root_run_id"] = json!(root);
    }
    if let Some(origin) = &run.repository_origin {
        entry["location"] = json!(origin.repository_location_name);
    }
    entry
}

async fn list_runs(env: &ToolEnv, input: ListRunsInput) -> Result<Value, ToolError> {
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
    if let Some(partition) = input.partition {
        tags.push(("dagster/partition".to_owned(), partition));
    }
    let filter = RunsFilter {
        statuses,
        job_name: input.job,
        tags,
        ..RunsFilter::default()
    };
    let cap = limit(input.limit, 20, 100);
    let client = &env.env().client;
    let runs = if let Some(key) = input.asset.as_deref().map(AssetKey::parse) {
        // Dagster can't filter runs by asset: read the ones the asset's
        // events and latest info name. Extra events leave room for the
        // other filters to narrow them.
        let known = client
            .assets_latest(std::slice::from_ref(&key))
            .await
            .map_err(dagster_error)?
            .first()
            .map_or_else(Vec::new, AssetLatestInfo::run_ids);
        let events = u32::try_from((cap * 5).min(500)).unwrap_or(500);
        client
            .asset_runs(&key, &known, &filter, events)
            .await
            .map_err(dagster_error)?
    } else {
        client
            .runs(&filter, None, u32::try_from(cap).unwrap_or(100))
            .await
            .map_err(dagster_error)?
    };
    let now = now();
    let listed: Vec<Value> = runs
        .iter()
        .take(cap)
        .map(|run| run_entry(run, now))
        .collect();
    Ok(json!({"env": env.env().name, "runs": listed}))
}

async fn get_run(env: &ToolEnv, input: RunInput) -> Result<Value, ToolError> {
    let detail = env
        .env()
        .client
        .run_detail(&input.run_id)
        .await
        .map_err(dagster_error)?;
    let now = now();
    let mut steps = detail.step_stats.clone();
    let rank = |status: Option<StepStatus>| match status {
        Some(StepStatus::Failure) => 0,
        Some(StepStatus::InProgress) => 1,
        None => 2,
        Some(StepStatus::Success) => 3,
        Some(StepStatus::Skipped) => 4,
    };
    steps.sort_by(|a, b| {
        rank(a.status).cmp(&rank(b.status)).then_with(|| {
            a.start_time
                .unwrap_or(f64::MAX)
                .total_cmp(&b.start_time.unwrap_or(f64::MAX))
        })
    });
    let mut out = run_entry(&detail.summary, now);
    out["can_terminate"] = json!(detail.summary.can_terminate);
    out["tags"] = json!(
        detail
            .summary
            .tags
            .iter()
            .map(|t| (t.key.clone(), cut(&t.value, 200)))
            .collect::<BTreeMap<_, _>>()
    );
    out["steps"] = json!(steps
        .iter()
        .take(300)
        .map(|s| json!({
            "step": s.step_key,
            "status": s.status.map_or_else(|| "not started".to_owned(), |st| format!("{st:?}").to_lowercase()),
            "duration": s.start_time.map(|start| duration(s.end_time.unwrap_or(now) - start)),
            "attempts": s.attempts.len().max(1),
        }))
        .collect::<Vec<_>>());
    if input.include_config.unwrap_or(false) {
        out["run_config"] = json!(bdag_ops::head_bytes(&detail.run_config_yaml, 8 * 1024).0);
    }
    Ok(out)
}

/// Run events per page.
const LOG_PAGE: u32 = 1000;
/// Most events scanned per `run_logs` call.
const MAX_SCAN: usize = 20_000;
/// Most failures listed first.
const MAX_ERRORS: usize = 10;

fn event_entry(event: &RunEvent) -> Value {
    let mut entry = json!({
        "time": event.epoch_secs().map(clock),
        "level": event.level.label(),
        "kind": event.kind(),
        "message": cut(event.message.trim(), 500),
    });
    if let Some(step) = &event.step_key {
        entry["step"] = json!(step);
    }
    if let Some(error) = &event.error {
        entry["error"] = json!(cut(&error.full_message(), 300));
    }
    entry
}

fn error_entry(event: &RunEvent) -> Value {
    let mut entry = json!({
        "time": event.epoch_secs().map(clock),
        "kind": event.kind(),
        "step": event.step_key,
        "message": cut(event.message.trim(), 1000),
    });
    if let Some(error) = &event.error {
        entry["error"] = json!(cut(&error.full_message(), 3000));
        if let Some(class) = &error.class_name {
            entry["error_class"] = json!(class);
        }
        // The innermost frames say where it broke.
        let frames: Vec<&str> = error.stack.iter().rev().take(6).map(|f| f.trim()).collect();
        if !frames.is_empty() {
            entry["stack_tail"] = json!(frames.into_iter().rev().collect::<Vec<_>>());
        }
    }
    entry
}

async fn run_logs(env: &ToolEnv, input: RunLogsInput) -> Result<Value, ToolError> {
    let client = env.env().client.clone();
    let cap = limit(input.limit, 200, 1000);
    let min_level = input.min_level.map(LogLevel::from);
    let errors_only = input.errors_only.unwrap_or(false);
    let search = input.search.as_deref().map(str::to_lowercase);
    let matches = |e: &RunEvent| {
        min_level.is_none_or(|min| e.level >= min)
            && (!errors_only || e.is_failure())
            && input
                .step
                .as_deref()
                .is_none_or(|step| e.step_key.as_deref().is_some_and(|k| k.contains(step)))
            && search.as_deref().is_none_or(|needle| {
                e.message.to_lowercase().contains(needle)
                    || e.error
                        .as_ref()
                        .is_some_and(|err| err.full_message().to_lowercase().contains(needle))
            })
    };
    let mut cursor = input.cursor.clone();
    let mut errors = Vec::new();
    let mut events = Vec::new();
    let mut omitted = 0usize;
    let mut scanned = 0usize;
    let mut more;
    loop {
        let page = client
            .run_logs(&input.run_id, cursor.as_deref(), LOG_PAGE)
            .await
            .map_err(dagster_error)?;
        for event in &page.events {
            scanned += 1;
            if event.is_failure() && errors.len() < MAX_ERRORS {
                errors.push(error_entry(event));
            }
            if matches(event) {
                if events.len() < cap {
                    events.push(event_entry(event));
                } else {
                    omitted += 1;
                }
            }
        }
        if !page.cursor.is_empty() {
            cursor = Some(page.cursor.clone());
        }
        more = page.has_more;
        if !page.has_more || events.len() >= cap || scanned >= MAX_SCAN || page.events.is_empty() {
            break;
        }
    }
    let mut note = Vec::new();
    if omitted > 0 {
        note.push(format!(
            "{omitted} more matching events on the last page were not listed; raise `limit` or \
             narrow the filters"
        ));
    }
    if more {
        note.push("More events follow; call again with `cursor` = next_cursor.".to_owned());
    }
    Ok(json!({
        "run_id": input.run_id,
        "errors": errors,
        "events": events,
        "scanned": scanned,
        "more": more,
        "next_cursor": cursor,
        "note": (!note.is_empty()).then(|| note.join(" ")),
    }))
}

async fn compute_logs(env: &ToolEnv, input: ComputeLogsInput) -> Result<Value, ToolError> {
    let client = env.env().client.clone();
    let file_key = match (input.file_key, input.step.as_deref()) {
        (Some(file_key), _) => file_key,
        (None, Some(step)) => find_file_key(env, &input.run_id, step)
            .await?
            .unwrap_or_else(|| step.to_owned()),
        (None, None) => {
            return Err(tool_error(
                "INVALID_ARGUMENTS",
                "give `step` (a step key from get_run) or `file_key`",
            ));
        }
    };
    let logs = client
        .captured_logs(&input.run_id, &file_key)
        .await
        .map_err(dagster_error)?;
    let max = limit(input.max_bytes, 16 * 1024, 64 * 1024);
    let stream = input.stream.unwrap_or(StreamInput::Both);
    let tail = |text: Option<&String>| -> Value {
        text.map_or(Value::Null, |text| {
            let (tail, truncated) = bdag_ops::tail_bytes(text, max);
            json!({"text": tail, "truncated": truncated, "bytes": text.len()})
        })
    };
    let mut out = json!({"run_id": input.run_id, "file_key": file_key});
    if matches!(stream, StreamInput::Stdout | StreamInput::Both) {
        out["stdout"] = tail(logs.stdout.as_ref());
    }
    if matches!(stream, StreamInput::Stderr | StreamInput::Both) {
        out["stderr"] = tail(logs.stderr.as_ref());
    }
    Ok(out)
}

/// The compute-log file key that captured `step`, from the run's
/// `LogsCapturedEvent`s.
async fn find_file_key(
    env: &ToolEnv,
    run_id: &str,
    step: &str,
) -> Result<Option<String>, ToolError> {
    let client = env.env().client.clone();
    let mut cursor: Option<String> = None;
    for _ in 0..5 {
        let page = client
            .run_logs(run_id, cursor.as_deref(), LOG_PAGE)
            .await
            .map_err(dagster_error)?;
        for event in &page.events {
            let captured = event
                .step_keys
                .as_ref()
                .is_some_and(|keys| keys.iter().any(|k| k == step))
                || event.step_key.as_deref() == Some(step);
            if captured && let Some(file_key) = &event.file_key {
                return Ok(Some(file_key.clone()));
            }
        }
        if !page.has_more || page.events.is_empty() {
            break;
        }
        cursor = Some(page.cursor);
    }
    Ok(None)
}

// --- Automation -------------------------------------------------------------

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum KindInput {
    Sensor,
    Schedule,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum StatusInput {
    Running,
    Stopped,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ListInstigatorsInput {
    /// Only names containing this (case-insensitive).
    name_contains: Option<String>,
    /// Only this code location.
    location: Option<String>,
    /// Only sensors or only schedules.
    kind: Option<KindInput>,
    /// Only running or only stopped.
    status: Option<StatusInput>,
    /// Most listed (default 100, at most 500).
    limit: Option<u32>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum TickStatusInput {
    Started,
    Skipped,
    Success,
    Failure,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TicksInput {
    /// Sensor or schedule name.
    name: String,
    /// Its code location (when the name is not unique).
    location: Option<String>,
    /// Only ticks with this status.
    status: Option<TickStatusInput>,
    /// Most ticks (default 20, at most 100).
    limit: Option<u32>,
}

fn tick_entry(tick: &bdag_client::models::Tick) -> Value {
    json!({
        "tick_id": tick.tick_id,
        "status": format!("{:?}", tick.status).to_lowercase(),
        "time": when(tick.timestamp),
        "runs": tick.run_ids,
        "assets_requested": tick.requested_asset_materialization_count,
        "skip_reason": tick.skip_reason.as_deref().map(|r| cut(r, 500)),
        "error": tick.error.as_ref().map(|e| cut(&e.full_message(), 1500)),
    })
}

fn instigator_entry(instigator: &Instigator) -> Value {
    json!({
        "name": instigator.name,
        "kind": match instigator.kind {
            InstigationType::Sensor => "sensor",
            InstigationType::Schedule => "schedule",
            InstigationType::AutoMaterialize => "automation",
        },
        "status": match instigator.status {
            InstigationStatus::Running => "running",
            InstigationStatus::Stopped => "stopped",
        },
        "location": instigator.address.location,
        "cron": instigator.cron,
        "sensor_type": instigator.sensor_type,
        "next_tick": instigator.next_tick.map(when),
        "last_tick": instigator.last_tick().map(tick_entry),
        "targets": instigator.targets.iter().take(10).collect::<Vec<_>>(),
    })
}

async fn list_instigators(env: &ToolEnv, input: ListInstigatorsInput) -> Result<Value, ToolError> {
    let all = env
        .env()
        .client
        .instigators(1)
        .await
        .map_err(dagster_error)?;
    let needle = input.name_contains.as_deref().map(str::to_lowercase);
    let matched: Vec<&Instigator> = all
        .iter()
        .filter(|i| {
            needle
                .as_deref()
                .is_none_or(|n| i.name.to_lowercase().contains(n))
        })
        .filter(|i| {
            input
                .location
                .as_deref()
                .is_none_or(|l| i.address.location == l)
        })
        .filter(|i| match input.kind {
            None => true,
            Some(KindInput::Sensor) => i.kind == InstigationType::Sensor,
            Some(KindInput::Schedule) => i.kind == InstigationType::Schedule,
        })
        .filter(|i| match input.status {
            None => true,
            Some(StatusInput::Running) => i.status == InstigationStatus::Running,
            Some(StatusInput::Stopped) => i.status == InstigationStatus::Stopped,
        })
        .collect();
    let cap = limit(input.limit, 100, 500);
    Ok(json!({
        "env": env.env().name,
        "total": matched.len(),
        "instigators": matched.iter().take(cap).map(|i| instigator_entry(i)).collect::<Vec<_>>(),
    }))
}

async fn instigator_ticks(env: &ToolEnv, input: TicksInput) -> Result<Value, ToolError> {
    let client = env.env().client.clone();
    let all = client.instigators(1).await.map_err(dagster_error)?;
    let found: Vec<&Instigator> = all
        .iter()
        .filter(|i| i.name == input.name)
        .filter(|i| {
            input
                .location
                .as_deref()
                .is_none_or(|l| i.address.location == l)
        })
        .collect();
    let instigator = match found.as_slice() {
        [one] => *one,
        [] => {
            let mut close: Vec<(i64, &str)> = all
                .iter()
                .filter_map(|i| fuzzy_score(&input.name, &i.name).map(|s| (s, i.name.as_str())))
                .collect();
            close.sort_by_key(|c| std::cmp::Reverse(c.0));
            return Err(tool_error(
                "NOT_FOUND",
                format!(
                    "no sensor or schedule `{}`; close: {}",
                    input.name,
                    close
                        .iter()
                        .take(5)
                        .map(|c| c.1)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
        many => {
            return Err(tool_error(
                "AMBIGUOUS",
                format!(
                    "`{}` exists in several locations ({}); pass `location`",
                    input.name,
                    many.iter()
                        .map(|i| i.address.location.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
    };
    let cap = limit(input.limit, 20, 100);
    let fetch = if input.status.is_some() {
        (cap * 5).min(200)
    } else {
        cap
    };
    let ticks = client
        .instigator_ticks(
            &instigator.address,
            &instigator.name,
            u32::try_from(fetch).unwrap_or(200),
        )
        .await
        .map_err(dagster_error)?;
    let wanted = input.status.map(|s| match s {
        TickStatusInput::Started => TickStatus::Started,
        TickStatusInput::Skipped => TickStatus::Skipped,
        TickStatusInput::Success => TickStatus::Success,
        TickStatusInput::Failure => TickStatus::Failure,
    });
    Ok(json!({
        "instigator": instigator_entry(instigator),
        "ticks": ticks
            .iter()
            .filter(|t| wanted.is_none_or(|w| t.status == w))
            .take(cap)
            .map(tick_entry)
            .collect::<Vec<_>>(),
    }))
}

// --- Backfills & locations --------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema)]
struct ListBackfillsInput {
    /// Most backfills (default 20, at most 100).
    limit: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct IdInput {
    /// Backfill id.
    id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct LocationInput {
    /// Only this code location.
    name: Option<String>,
}

fn backfill_entry(backfill: &bdag_client::models::Backfill) -> Value {
    let (done, failed, in_progress, targeted) = backfill.progress();
    json!({
        "id": backfill.id,
        "status": backfill.status.label(),
        "created": when(backfill.timestamp),
        "ended": backfill.end_timestamp.map(when),
        "target": cut(&backfill.target(), 300),
        "progress": {"done": done, "failed": failed, "in_progress": in_progress, "targeted": targeted},
        "partitions": backfill.num_partitions,
        "from_failure": backfill.from_failure,
        "title": backfill.title,
        "user": backfill.user,
        "error": backfill.error.as_ref().map(|e| cut(&e.full_message(), 1500)),
    })
}

async fn list_backfills(env: &ToolEnv, input: ListBackfillsInput) -> Result<Value, ToolError> {
    let cap = limit(input.limit, 20, 100);
    let backfills = env
        .env()
        .client
        .backfills(None, u32::try_from(cap).unwrap_or(100))
        .await
        .map_err(dagster_error)?;
    Ok(json!({
        "env": env.env().name,
        "backfills": backfills.iter().map(backfill_entry).collect::<Vec<_>>(),
    }))
}

async fn backfill_status(env: &ToolEnv, input: IdInput) -> Result<Value, ToolError> {
    let backfill = env
        .env()
        .client
        .backfill(&input.id)
        .await
        .map_err(dagster_error)?;
    let mut out = backfill_entry(&backfill);
    out["tags"] = json!(
        backfill
            .tags
            .iter()
            .map(|t| (t.key.clone(), cut(&t.value, 200)))
            .collect::<BTreeMap<_, _>>()
    );
    out["by_run_status"] = json!(
        backfill
            .partition_status_counts
            .iter()
            .map(|c| (c.run_status.label().to_owned(), c.count))
            .collect::<BTreeMap<_, _>>()
    );
    if let Some(data) = &backfill.asset_backfill_data {
        let mut assets: Vec<Value> = data
            .asset_backfill_statuses
            .iter()
            .map(|status| {
                let (done, failed, in_progress, targeted) = status.counts();
                json!({
                    "key": status.asset_key().to_slash(),
                    "done": done, "failed": failed, "in_progress": in_progress, "targeted": targeted,
                })
            })
            .collect();
        // Failures first.
        assets.sort_by_key(|a| std::cmp::Reverse(a["failed"].as_u64().unwrap_or(0)));
        out["assets_total"] = json!(assets.len());
        assets.truncate(200);
        out["assets"] = json!(assets);
    }
    Ok(out)
}

async fn location_status(env: &ToolEnv, input: LocationInput) -> Result<Value, ToolError> {
    let locations = env.env().client.locations().await.map_err(dagster_error)?;
    let listed: Vec<Value> = locations
        .iter()
        .filter(|l| input.name.as_deref().is_none_or(|n| l.name == n))
        .map(|l| {
            json!({
                "name": l.name,
                "loading": l.loading,
                "error": l.error.as_ref().map(|e| cut(&e.full_message(), 2000)),
                "updated": (l.updated > 0.0).then(|| when(l.updated)),
                "repositories": l.repositories,
                "dagster": l.libraries.iter().find(|(name, _)| name == "dagster").map(|(_, v)| v),
            })
        })
        .collect();
    if listed.is_empty()
        && let Some(name) = input.name
    {
        return Err(tool_error(
            "NOT_FOUND",
            format!(
                "no code location `{name}`; locations: {}",
                locations
                    .iter()
                    .map(|l| l.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    Ok(json!({"env": env.env().name, "locations": listed}))
}

#[cfg(test)]
mod tests {
    use super::super::invoke;
    use super::super::tests::{completed, env_with, failed, graph_canned};
    use bdag_assistant_models::AssistantEvent;

    #[tokio::test]
    async fn saved_filters_answer_to_at_labels() {
        let (env, _rx) = env_with(&graph_canned(), None);
        env.set_filters(std::collections::BTreeMap::from([(
            "silver".to_owned(),
            "key:silver/*".to_owned(),
        )]));
        let out = completed(invoke(&env, "bdag.search_assets", r#"{"query": "@silver"}"#).await);
        assert_eq!(out["total"], 1);
        assert_eq!(out["assets"][0]["key"], "silver/eu/orders/orders_daily");
        let listed = completed(invoke(&env, "bdag.saved_filters", "{}").await);
        assert_eq!(listed["silver"], "key:silver/*");
        let (code, message) =
            failed(invoke(&env, "bdag.search_assets", r#"{"query": "@nope"}"#).await);
        assert_eq!(code, "BAD_SELECTION");
        assert!(message.contains("no saved filter `@nope`"), "{message}");
    }

    #[tokio::test]
    async fn search_uses_selection_syntax_then_fuzzy() {
        let (env, _rx) = env_with(&graph_canned(), None);
        let out =
            completed(invoke(&env, "bdag.search_assets", r#"{"query": "key:silver/*"}"#).await);
        assert_eq!(out["match"], "selection");
        assert_eq!(out["total"], 1);
        assert_eq!(out["assets"][0]["key"], "silver/eu/orders/orders_daily");
        assert_eq!(out["assets"][0]["partitioned"], true);
        assert_eq!(out["assets"][0]["location"], "ingest");
        let out = completed(
            invoke(
                &env,
                "bdag.search_assets",
                r#"{"query": "code_location:analytics"}"#,
            )
            .await,
        );
        assert_eq!(out["assets"][0]["key"], "gold/sales/orders_all");
        let out = completed(invoke(&env, "bdag.search_assets", r#"{"query": "ordly"}"#).await);
        assert_eq!(out["match"], "fuzzy");
        assert_eq!(out["assets"][0]["key"], "silver/eu/orders/orders_daily");
    }

    #[tokio::test]
    async fn lineage_walks_both_ways_and_unknown_keys_suggest() {
        let (env, _rx) = env_with(&graph_canned(), None);
        let out = completed(
            invoke(
                &env,
                "bdag.asset_lineage",
                r#"{"key": "gold/sales/orders_all", "direction": "upstream", "depth": 5}"#,
            )
            .await,
        );
        assert_eq!(out["upstream"]["total"], 2);
        assert_eq!(out["upstream"]["assets"][1]["distance"], 2);
        assert!(out.get("downstream").is_none());
        let (code, message) = failed(
            invoke(
                &env,
                "bdag.get_asset",
                r#"{"key": "silver/eu/orders/orders_dail"}"#,
            )
            .await,
        );
        assert_eq!(code, "NOT_FOUND");
        assert!(message.contains("orders_daily"), "{message}");
    }

    #[tokio::test]
    async fn get_asset_tolerates_missing_live_data() {
        let (env, _rx) = env_with(&graph_canned(), None);
        let out = completed(
            invoke(
                &env,
                "bdag.get_asset",
                r#"{"key": "silver/eu/orders/orders_daily"}"#,
            )
            .await,
        );
        assert_eq!(out["upstream"]["keys"][0], "bronze/eu/orders/orders_raw");
        assert_eq!(out["env"], "dev");
        // No canned AssetsLatest/AssetDetail: errors are reported, not fatal.
        assert!(out["status_error"].is_string());
        assert!(out["events_error"].is_string());
    }

    #[tokio::test]
    async fn runs_filter_by_status_and_partition() {
        let canned = graph_canned().with(
            "Runs",
            serde_json::json!({"runsOrError": {"__typename": "Runs", "results": [
                {"runId": "r1", "status": "FAILURE", "jobName": "__ASSET_JOB", "creationTime": 1.0,
                 "tags": [{"key": "dagster/partition", "value": "2026-01-01"}], "canTerminate": false}
            ]}}),
        );
        let (env, _rx) = env_with(&canned, None);
        let out = completed(
            invoke(
                &env,
                "bdag.list_runs",
                r#"{"statuses": ["failed"], "partition": "2026-01-01"}"#,
            )
            .await,
        );
        assert_eq!(out["runs"][0]["run_id"], "r1");
        assert_eq!(out["runs"][0]["partition"], "2026-01-01");
        let (_, vars) = canned
            .requests()
            .into_iter()
            .find(|(op, _)| op == "Runs")
            .unwrap();
        assert_eq!(vars["filter"]["statuses"], serde_json::json!(["FAILURE"]));
        assert_eq!(vars["filter"]["tags"][0]["key"], "dagster/partition");
        let (code, _) =
            failed(invoke(&env, "bdag.list_runs", r#"{"statuses": ["exploded"]}"#).await);
        assert_eq!(code, "INVALID_ARGUMENTS");
    }

    #[tokio::test]
    async fn runs_of_an_asset_come_from_its_events_and_latest_info() {
        // `e1` materialized it in a whole-job run (no asset selection); `f1`,
        // the latest, failed before the asset emitted anything.
        let canned = graph_canned()
            .with(
                "AssetsLatest",
                serde_json::json!({"assetsLatestInfo": [{
                    "assetKey": {"path": ["silver", "eu", "orders", "orders_daily"]},
                    "unstartedRunIds": [], "inProgressRunIds": [],
                    "latestRun": {"id": "f1", "status": "FAILURE"}
                }]}),
            )
            .with(
                "AssetEvents",
                serde_json::json!({"assetsOrError": {"__typename": "AssetConnection", "nodes": [{
                    "key": {"path": ["silver", "eu", "orders", "orders_daily"]},
                    "assetEventHistory": {"results": [
                        {"__typename": "MaterializationEvent", "timestamp": "1000", "runId": "e1",
                         "partition": null, "metadataEntries": []}
                    ]}
                }]}}),
            )
            .with(
                "Runs",
                serde_json::json!({"runsOrError": {"__typename": "Runs", "results": [
                    {"runId": "e1", "status": "SUCCESS", "jobName": "daily", "creationTime": 1.0,
                     "tags": [], "canTerminate": false},
                    {"runId": "f1", "status": "FAILURE", "jobName": "daily", "creationTime": 2.0,
                     "tags": [], "canTerminate": false}
                ]}}),
            );
        let (env, _rx) = env_with(&canned, None);
        let out = completed(
            invoke(
                &env,
                "bdag.list_runs",
                r#"{"statuses": ["failed"], "asset": "silver/eu/orders/orders_daily"}"#,
            )
            .await,
        );
        let ids: Vec<&str> = out["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["run_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["f1", "e1"], "newest first");
        let (_, vars) = canned
            .requests()
            .into_iter()
            .find(|(op, _)| op == "Runs")
            .unwrap();
        assert_eq!(vars["filter"]["runIds"], serde_json::json!(["f1", "e1"]));
        assert_eq!(
            vars["filter"]["statuses"],
            serde_json::json!(["FAILURE"]),
            "the other filters still apply server-side"
        );
    }

    #[tokio::test]
    async fn run_logs_put_errors_first_and_filter() {
        let canned = graph_canned().with(
            "RunLogs",
            serde_json::json!({"logsForRun": {"__typename": "EventConnection", "cursor": "c2", "hasMore": false, "events": [
                {"__typename": "RunStartEvent", "message": "Started", "timestamp": "1000", "level": "DEBUG"},
                {"__typename": "LogMessageEvent", "message": "loading rows", "timestamp": "2000", "level": "INFO", "stepKey": "orders_daily"},
                {"__typename": "ExecutionStepFailureEvent", "message": "Step failed", "timestamp": "3000", "level": "ERROR",
                 "stepKey": "orders_daily",
                 "error": {"message": "KeyError: 'state'", "stack": ["  File x.py, line 3"], "errorChain": []}}
            ]}}),
        );
        let (env, _rx) = env_with(&canned, None);
        let out = completed(
            invoke(
                &env,
                "bdag.run_logs",
                r#"{"run_id": "r1", "min_level": "info"}"#,
            )
            .await,
        );
        assert_eq!(out["errors"].as_array().unwrap().len(), 1);
        assert!(
            out["errors"][0]["error"]
                .as_str()
                .unwrap()
                .contains("KeyError")
        );
        assert_eq!(out["events"].as_array().unwrap().len(), 2);
        assert_eq!(out["next_cursor"], "c2");
        let out = completed(
            invoke(
                &env,
                "bdag.run_logs",
                r#"{"run_id": "r1", "search": "LOADING"}"#,
            )
            .await,
        );
        assert_eq!(out["events"].as_array().unwrap().len(), 1);
        let out = completed(
            invoke(
                &env,
                "bdag.run_logs",
                r#"{"run_id": "r1", "errors_only": true, "limit": 1}"#,
            )
            .await,
        );
        assert_eq!(out["events"][0]["kind"], "ExecutionStepFailure");
    }

    #[tokio::test]
    async fn screen_and_open_ask_the_app() {
        let (env, mut rx) = env_with(&graph_canned(), None);
        let app = tokio::spawn(async move {
            let mut seen = Vec::new();
            while let Some(AssistantEvent::Host(request)) = rx.recv().await {
                seen.push(format!("{:?}", request.query));
                let _ = request.reply.send(Ok(serde_json::json!({"ok": true})));
            }
            seen
        });
        completed(invoke(&env, "bdag.read_screen", "").await);
        completed(invoke(&env, "bdag.open", r#"{"kind": "run", "run_id": "abc"}"#).await);
        let (code, _) = failed(invoke(&env, "bdag.open", r#"{"kind": "run"}"#).await);
        assert_eq!(code, "INVALID_ARGUMENTS");
        drop(env);
        let seen = app.await.unwrap();
        assert_eq!(seen.len(), 2);
        assert!(seen[1].contains("abc"), "{seen:?}");
    }
}
