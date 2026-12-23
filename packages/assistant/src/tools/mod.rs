//! bdag's tools for Bcode sessions (`bdag.<tool>`).
//!
//! One table describes each tool once ([`specs`]), and [`ToolEnv`] answers
//! their calls. Reads call the Dagster GraphQL client directly; writes go through the app ([`HostQuery::Preview`]
//! then [`HostQuery::Act`]), so they share the UI's confirmation and code
//! path and the assistant has no route around either.

mod actions;
mod dagster;
mod ops;
mod query;
mod source;

use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use bcode_session_bridge_assistant::tools::{run, schema};
use bcode_session_bridge_assistant::{Host, ToolError, ToolSpec, Tools};
use bdag_assistant_models::HostQuery;
use bdag_client::Client;
use bdag_config_models::EnvProfile;
use bdag_graph::AssetGraph;
use schemars::JsonSchema;

/// How long a loaded asset graph is reused.
const GRAPH_TTL: Duration = Duration::from_mins(10);

/// The environment tools run against. Swapped whole when the user switches
/// env in the app.
#[derive(Debug, Clone)]
pub struct EnvContext {
    /// Env name (`dev`, `prod`…).
    pub name: String,
    /// Its profile.
    pub profile: EnvProfile,
    /// Its GraphQL client.
    pub client: Client,
    /// The project's source checkout, when configured.
    pub source: Option<PathBuf>,
}

struct GraphCache {
    generation: u64,
    loaded: Instant,
    graph: Arc<AssetGraph>,
}

struct Shared {
    env: RwLock<(u64, Arc<EnvContext>)>,
    /// The user's saved asset filters, label to selection (for `@label`).
    filters: RwLock<std::collections::BTreeMap<String, String>>,
    graph: tokio::sync::Mutex<Option<GraphCache>>,
    host: Host<HostQuery>,
}

/// What every tool needs: the current env (swappable at runtime), a cached
/// asset graph, and a line to the app. Cloning shares it.
#[derive(Clone)]
pub struct ToolEnv {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for ToolEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolEnv")
            .field("env", &self.env().name)
            .finish_non_exhaustive()
    }
}

impl ToolEnv {
    /// Tools for `env`, asking the app through `host`.
    #[must_use]
    pub fn new(env: EnvContext, host: Host<HostQuery>) -> Self {
        Self {
            shared: Arc::new(Shared {
                env: RwLock::new((0, Arc::new(env))),
                filters: RwLock::new(std::collections::BTreeMap::new()),
                graph: tokio::sync::Mutex::new(None),
                host,
            }),
        }
    }

    /// The current env.
    #[must_use]
    pub fn env(&self) -> Arc<EnvContext> {
        Arc::clone(
            &self
                .shared
                .env
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .1,
        )
    }

    /// Replace the user's saved asset filters (label to selection).
    pub fn set_filters(&self, filters: std::collections::BTreeMap<String, String>) {
        *self
            .shared
            .filters
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = filters;
    }

    /// The user's saved asset filters, label to selection.
    #[must_use]
    pub fn saved_filters(&self) -> std::collections::BTreeMap<String, String> {
        self.shared
            .filters
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Point the tools at another env; the asset graph is reloaded on next use.
    pub fn set_env(&self, env: EnvContext) {
        let mut slot = self
            .shared
            .env
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = (slot.0 + 1, Arc::new(env));
    }

    fn generation(&self) -> u64 {
        self.shared
            .env
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0
    }

    /// The asset graph of the current env, loaded at most every few minutes
    /// (`refresh` forces a reload).
    ///
    /// # Errors
    ///
    /// * [`ToolError`] `DAGSTER` when the graph cannot be loaded
    pub async fn graph(&self, refresh: bool) -> Result<Arc<AssetGraph>, ToolError> {
        let generation = self.generation();
        let cache = self.shared.graph.lock().await;
        if !refresh
            && let Some(cached) = cache.as_ref()
            && cached.generation == generation
            && cached.loaded.elapsed() < GRAPH_TTL
        {
            return Ok(Arc::clone(&cached.graph));
        }
        drop(cache);
        let nodes = self
            .env()
            .client
            .asset_graph()
            .await
            .map_err(dagster_error)?;
        let graph = Arc::new(AssetGraph::new(nodes));
        *self.shared.graph.lock().await = Some(GraphCache {
            generation,
            loaded: Instant::now(),
            graph: Arc::clone(&graph),
        });
        Ok(graph)
    }

    /// Ask the app and wait for its answer.
    ///
    /// # Errors
    ///
    /// * [`ToolError`] `UNAVAILABLE` when the app is gone or did not answer
    /// * [`ToolError`] `HOST` with the app's message when it refused
    pub async fn host(&self, query: HostQuery) -> Result<serde_json::Value, ToolError> {
        self.shared.host.ask(query).await
    }
}

/// A client error as a [`ToolError`].
#[must_use]
#[allow(clippy::needless_pass_by_value)] // Used as `map_err(dagster_error)`.
pub fn dagster_error(error: bdag_client::ClientError) -> ToolError {
    let code = match &error {
        bdag_client::ClientError::NotFound(_) => "NOT_FOUND",
        bdag_client::ClientError::Network(_) => "UNREACHABLE",
        _ => "DAGSTER",
    };
    ToolError::new(code, error.to_string())
}

/// Every tool.
pub fn specs() -> impl Iterator<Item = ToolSpec> {
    dagster::SPECS
        .into_iter()
        .chain(source::SPECS)
        .chain(actions::SPECS)
        .chain(ops::SPECS)
        .chain(query::SPECS)
}

impl Tools for ToolEnv {
    type Query = HostQuery;

    fn specs(&self) -> Vec<ToolSpec> {
        specs().collect()
    }

    async fn call(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, ToolError> {
        call(self, name, arguments).await
    }

    fn context(&self) -> Option<String> {
        Some(self.env().name.clone())
    }

    /// The part of a call's arguments that tells it from others.
    fn summarize(&self, name: &str, arguments: &serde_json::Value) -> Option<String> {
        let field = |key: &str| arguments.get(key).and_then(serde_json::Value::as_str);
        match name {
            "open" => Some(
                [
                    field("kind"),
                    ["key", "run_id", "name", "id"]
                        .iter()
                        .find_map(|k| field(k)),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" "),
            ),
            "materialize" | "launch_backfill" => Some(
                arguments
                    .get("assets")
                    .and_then(serde_json::Value::as_array)
                    .map_or_default(|assets| {
                        let keys: Vec<&str> = assets
                            .iter()
                            .filter_map(serde_json::Value::as_str)
                            .collect();
                        let partition =
                            field("partition").map_or_else(String::new, |p| format!(" [{p}]"));
                        format!("{}{partition}", keys.join(", "))
                    }),
            ),
            _ => [
                "sql",
                "query",
                "key",
                "run_id",
                "pod",
                "name",
                "id",
                "url",
                "path",
                "file_path",
                "pattern",
                "command",
            ]
            .iter()
            .find_map(|key| field(key))
            .map(str::to_owned),
        }
    }
}

async fn call(
    env: &ToolEnv,
    name: &str,
    arguments: serde_json::Value,
) -> Result<serde_json::Value, ToolError> {
    if let Some(result) = dagster::call(env, name, arguments.clone()).await {
        return result;
    }
    if let Some(result) = source::call(env, name, arguments.clone()).await {
        return result;
    }
    if let Some(result) = actions::call(env, name, arguments.clone()).await {
        return result;
    }
    if let Some(result) = ops::call(env, name, arguments.clone()).await {
        return result;
    }
    if let Some(result) = query::call(env, name, arguments).await {
        return result;
    }
    Err(ToolError::new(
        "UNKNOWN_TOOL",
        format!("bdag.{name} is not a bdag tool"),
    ))
}

/// Arguments of a tool that takes none.
#[derive(Debug, serde::Deserialize, JsonSchema)]
pub struct NoInput {}

/// `text` cut to `max` characters with an ellipsis.
#[must_use]
pub fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

/// A clamp of an optional limit to `1..=max`, defaulting to `default`.
#[must_use]
pub fn limit(asked: Option<u32>, default: u32, max: u32) -> usize {
    asked.unwrap_or(default).clamp(1, max) as usize
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bdag_assistant_models::AssistantEvent;
    use bdag_client::testing::Canned;

    use bcode_session_bridge::models::ToolPolicy;
    use bcode_session_bridge_assistant::tools::descriptors;
    use tokio::sync::mpsc;

    use super::*;
    use crate::APP_ID;

    fn offered(version: u32) -> Vec<bcode_session_bridge::models::ToolDescriptor> {
        descriptors(APP_ID, &specs().collect::<Vec<_>>(), version)
    }

    /// A tool env over canned GraphQL answers, with the app's side.
    pub fn env_with(
        canned: &Canned,
        source: Option<PathBuf>,
    ) -> (ToolEnv, mpsc::UnboundedReceiver<AssistantEvent>) {
        let (events, rx) = mpsc::unbounded_channel();
        let profile = bdag_config_models::default_envs()["local"].clone();
        let env = ToolEnv::new(
            EnvContext {
                name: "dev".to_owned(),
                profile,
                client: Client::new(Arc::new(canned.clone())),
                source,
            },
            Host::new(events),
        );
        (env, rx)
    }

    /// Call a tool as Bcode does.
    pub async fn invoke(
        env: &ToolEnv,
        tool: &str,
        arguments: &str,
    ) -> Result<serde_json::Value, ToolError> {
        let name = tool.strip_prefix("bdag.").unwrap();
        let arguments = if arguments.is_empty() {
            "{}"
        } else {
            arguments
        };
        env.call(name, serde_json::from_str(arguments).unwrap())
            .await
    }

    pub fn completed(outcome: Result<serde_json::Value, ToolError>) -> serde_json::Value {
        outcome.unwrap_or_else(|error| panic!("{}: {error}", error.code))
    }

    pub fn failed(outcome: Result<serde_json::Value, ToolError>) -> (String, String) {
        let error = outcome.unwrap_err();
        (error.code, error.message)
    }

    pub fn node(key: &str, location: &str, deps: &[&str], partitioned: bool) -> serde_json::Value {
        serde_json::json!({
            "id": key,
            "assetKey": {"path": key.split('/').collect::<Vec<_>>()},
            "groupName": "sales",
            "opName": key.rsplit('/').next().unwrap(),
            "jobNames": ["__ASSET_JOB"],
            "isPartitioned": partitioned,
            "isMaterializable": true,
            "dependencyKeys": deps.iter().map(|d| serde_json::json!({"path": d.split('/').collect::<Vec<_>>()})).collect::<Vec<_>>(),
            "dependedByKeys": [],
            "repository": {"name": "__repository__", "location": {"name": location}},
        })
    }

    pub fn graph_canned() -> Canned {
        Canned::new().with(
            "AssetGraph",
            serde_json::json!({"assetNodes": [
                node("bronze/eu/orders/orders_raw", "ingest", &[], false),
                node("silver/eu/orders/orders_daily", "ingest", &["bronze/eu/orders/orders_raw"], true),
                node("gold/sales/orders_all", "analytics", &["silver/eu/orders/orders_daily"], false),
            ]}),
        )
    }

    #[test]
    fn every_tool_is_namespaced_and_classed() {
        let descriptors = offered(0);
        let class = |name: &str| {
            descriptors
                .iter()
                .find(|tool| tool.name == name)
                .map(|tool| tool.policy)
        };
        let mut names: Vec<&str> = descriptors.iter().map(|d| d.name.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), descriptors.len(), "duplicate tool names");
        for read in [
            "bdag.read_screen",
            "bdag.open",
            "bdag.search_assets",
            "bdag.get_asset",
            "bdag.asset_lineage",
            "bdag.partition_status",
            "bdag.list_runs",
            "bdag.get_run",
            "bdag.run_logs",
            "bdag.compute_logs",
            "bdag.list_instigators",
            "bdag.instigator_ticks",
            "bdag.list_backfills",
            "bdag.backfill_status",
            "bdag.location_status",
            "bdag.locate_source",
            "bdag.sql",
            "bdag.list_pods",
            "bdag.pod_logs",
            "bdag.describe_pod",
            "bdag.k8s_events",
            "bdag.graphql",
            "bdag.graphql_schema",
            "bdag.asset_query",
            "bdag.run_query",
            "bdag.asset_events",
            "bdag.sql_schema",
            "bdag.saved_filters",
        ] {
            assert_eq!(class(read), Some(ToolPolicy::ReadOnly), "{read}");
        }
        for write in [
            "bdag.materialize",
            "bdag.launch_runs",
            "bdag.launch_backfill",
            "bdag.reexecute_run",
            "bdag.terminate_run",
            "bdag.retry_backfill",
            "bdag.cancel_backfill",
            "bdag.set_instigator",
            "bdag.set_sensor_cursor",
            "bdag.launch_job",
            "bdag.reload_location",
        ] {
            assert_eq!(class(write), Some(ToolPolicy::Mutating), "{write}");
        }
        assert_eq!(descriptors.len(), 39);
    }

    /// bdag confirms every write itself, so a bridge that knows the policy
    /// doesn't prompt for them first; an older one still treats them as
    /// writes.
    #[test]
    fn writes_are_host_confirmed_where_the_bridge_knows_it() {
        let current = bcode_session_bridge::models::HOST_CONFIRMED_PROTOCOL_VERSION;
        let policy = |version: u32, name: &str| {
            offered(version)
                .into_iter()
                .find(|d| d.name == name)
                .map(|d| d.policy)
        };
        assert_eq!(
            policy(current, "bdag.launch_runs"),
            Some(ToolPolicy::HostConfirmed)
        );
        assert_eq!(
            policy(current, "bdag.search_assets"),
            Some(ToolPolicy::ReadOnly)
        );
        assert_eq!(
            policy(current - 1, "bdag.launch_runs"),
            Some(ToolPolicy::Mutating)
        );
    }

    /// Strict providers (`OpenAI`'s structured outputs) reject a turn whose
    /// tools have schemas Bcode can't make strict, such as `oneOf` unions of
    /// objects.
    #[test]
    fn every_tool_schema_passes_strict_providers() {
        let mut failures = Vec::new();
        for tool in offered(u32::MAX) {
            match bcode_openai_responses::strict_schema(&tool.input_schema) {
                Ok(strict) => open_objects(&strict, "", &tool.name, &mut failures),
                Err(error) => failures.push(format!("{}: {error}", tool.name)),
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// Object schemas in `schema` that a strict provider refuses: every one
    /// must list its properties and allow no others.
    fn open_objects(schema: &serde_json::Value, path: &str, tool: &str, out: &mut Vec<String>) {
        match schema {
            serde_json::Value::Object(object) => {
                let is_object = match object.get("type") {
                    Some(serde_json::Value::String(kind)) => kind == "object",
                    Some(serde_json::Value::Array(kinds)) => {
                        kinds.iter().any(|kind| kind == "object")
                    }
                    _ => false,
                };
                if is_object
                    && (!object
                        .get("properties")
                        .is_some_and(serde_json::Value::is_object)
                        || object.get("additionalProperties")
                            != Some(&serde_json::Value::Bool(false)))
                {
                    out.push(format!("{tool}: open object at {path}"));
                }
                for (key, value) in object {
                    open_objects(value, &format!("{path}/{key}"), tool, out);
                }
            }
            serde_json::Value::Array(items) => {
                for (index, value) in items.iter().enumerate() {
                    open_objects(value, &format!("{path}/{index}"), tool, out);
                }
            }
            _ => {}
        }
    }

    #[tokio::test]
    async fn bad_calls_fail_with_a_code_the_model_reads() {
        let (env, _rx) = env_with(&graph_canned(), None);
        assert_eq!(
            failed(invoke(&env, "bdag.get_run", r#"{"nope": 1}"#).await).0,
            "INVALID_ARGUMENTS"
        );
        assert_eq!(
            failed(invoke(&env, "bdag.no_such_tool", "{}").await).0,
            "UNKNOWN_TOOL"
        );
    }

    #[tokio::test]
    async fn the_graph_is_cached_per_env() {
        let canned = graph_canned();
        let (env, _rx) = env_with(&canned, None);
        env.graph(false).await.unwrap();
        env.graph(false).await.unwrap();
        assert_eq!(canned.requests().len(), 1);
        env.set_env(env.env().as_ref().clone());
        env.graph(false).await.unwrap();
        assert_eq!(canned.requests().len(), 2);
        env.graph(true).await.unwrap();
        assert_eq!(canned.requests().len(), 3);
    }
}
