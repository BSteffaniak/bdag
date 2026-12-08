//! General read tools: any GraphQL query against Dagster (read-only,
//! checked against the pinned schema), and the schema itself.
//!
//! The curated tools answer common questions compactly; these reach
//! everything else Dagster's API exposes.

use std::collections::BTreeMap;

use bdag_assistant_models::{HostQuery, Screen, Target};
use bdag_client::graphql::{check_read_only, fit, search_schema};
use bdag_client::models::format::now;
use bdag_client::models::{
    AssetKey, AssetLatestInfo, AssetLive, AssetNode, MaterializationSummary, PartitionStats,
};
use bdag_graph::{Direction, Selection};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::dagster::{fetch_latest, when};
use super::{ToolEnv, ToolError, ToolSpec, dagster_error, limit, run, schema, tool_error};

pub(super) const SPECS: [ToolSpec; 3] = [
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
}
