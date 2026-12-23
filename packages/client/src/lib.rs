#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! A typed client for the Dagster webserver's GraphQL API.
//!
//! * [`Transport`] sends one GraphQL request and returns the `data` object.
//!   [`HttpTransport`] is the real one (`switchy_http` + rustls, with the
//!   `tls_server_name` override from [`tls`]); [`testing::Canned`] serves
//!   fixtures in tests.
//! * [`Client`] wraps a transport with one method per operation in [`ops`],
//!   decoding into `bdag_client_models` types and turning GraphQL error union
//!   members (`PythonError`, `RunNotFoundError`, …) into [`ClientError`]s.
//! * [`feeds`] tells a consumer when things change, however it finds out.

// For its `tokio` feature: bmux_feeds keeps time with switchy_async, which then
// uses the Tokio runtime the requests run on.
use switchy_async as _;

pub mod feeds;
pub mod graphql;
pub mod live;
pub mod ops;
mod partitions;
pub mod testing;
pub mod tls;

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

pub use bdag_client_models as models;
use bdag_client_models::{
    AssetCheck, AssetEvent, AssetHealth, AssetKey, AssetLatestInfo, AssetNode, Backfill,
    CapturedLogs, Freshness, InstigationStatus, InstigationType, Instigator, LocationStatus,
    LogsPage, PartitionStats, PartitionStatus, PythonError, RepoAddress, RunDetail, RunStatus,
    RunSummary, StaleCause, StaleStatus, Tick,
};
use bdag_config_models::EnvProfile;
pub use partitions::resolve_partition_statuses;

/// The Dagster version `graphql/schema.graphql` was dumped from.
pub const SCHEMA_VERSION: &str = "1.13.26";
use serde::Deserialize;
use serde_json::{Value, json};

/// Errors from the client.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ClientError {
    /// The request never got a response (DNS, TCP, TLS, timeout).
    #[error("{0}")]
    Network(String),
    /// The server answered with an HTTP error.
    #[error("HTTP {status}: {body}")]
    Http {
        /// Status code.
        status: u16,
        /// Start of the body.
        body: String,
    },
    /// GraphQL-level errors (bad query, server exception).
    #[error("GraphQL error: {0}")]
    GraphQl(String),
    /// The server returned a Python exception.
    #[error("{0}")]
    Python(String),
    /// The thing does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// A mutation was refused (unauthorized, invalid, conflict…).
    #[error("{kind}: {message}")]
    Refused {
        /// The result type (`UnauthorizedError`, …).
        kind: String,
        /// Its message.
        message: String,
    },
    /// The response did not have the expected shape.
    #[error("unexpected response: {0}")]
    Decode(String),
    /// Client setup failed.
    #[error("{0}")]
    Setup(String),
}

impl ClientError {
    /// Whether the error means the server could not be reached at all.
    #[must_use]
    pub const fn is_network(&self) -> bool {
        matches!(self, Self::Network(_))
    }
}

/// A boxed, sendable future.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Sends one GraphQL request and returns the response's `data` object.
pub trait Transport: Send + Sync + std::fmt::Debug {
    /// Execute `document` with `variables`.
    fn execute(
        &self,
        document: String,
        variables: Value,
    ) -> BoxFuture<'_, Result<Value, ClientError>>;
}

/// The real transport over HTTP(S).
#[derive(Debug, Clone)]
pub struct HttpTransport {
    url: String,
    http: switchy_http::native::Client,
}

/// Response bodies above this are refused (asset graphs are a few MiB).
const BODY_LIMIT: u64 = 256 * 1024 * 1024;

impl HttpTransport {
    /// Build a transport for an environment.
    ///
    /// # Errors
    ///
    /// * [`ClientError::Setup`] if TLS or the HTTP client cannot be set up
    pub fn new(env: &EnvProfile) -> Result<Self, ClientError> {
        let tls = tls::client_config(env.tls_server_name.as_deref())
            .map_err(|e| ClientError::Setup(format!("TLS setup failed: {e}")))?;
        let http = switchy_http::native::Client::builder()
            .timeout(Duration::from_secs(120))
            .connect_timeout(Duration::from_secs(10))
            .user_agent(concat!("bdag/", env!("CARGO_PKG_VERSION")))
            .tls_config(Arc::new(tls))
            .build()
            .map_err(|e| ClientError::Setup(e.to_string()))?;
        Ok(Self {
            url: env.url.trim().to_owned(),
            http,
        })
    }
}

impl Transport for HttpTransport {
    fn execute(
        &self,
        document: String,
        variables: Value,
    ) -> BoxFuture<'_, Result<Value, ClientError>> {
        Box::pin(async move {
            let body = json!({ "query": document, "variables": variables });
            let response = self
                .http
                .post(&self.url)
                .header("accept", "application/json")
                .json(&body)
                .send()
                .await
                .map_err(|e| network_error(&e))?;
            let status = response.status();
            let bytes = response
                .bytes_limited(BODY_LIMIT)
                .await
                .map_err(|e| network_error(&e))?;
            if !(200..300).contains(&status) {
                let text = String::from_utf8_lossy(&bytes);
                // GraphQL servers may send errors with 400; surface them.
                if let Ok(value) = serde_json::from_slice::<Value>(&bytes)
                    && let Some(errors) = graphql_errors(&value)
                {
                    return Err(ClientError::GraphQl(errors));
                }
                return Err(ClientError::Http {
                    status,
                    body: http_body_summary(status, &text),
                });
            }
            let value: Value = serde_json::from_slice(&bytes)
                .map_err(|e| ClientError::Decode(format!("response is not JSON: {e}")))?;
            if let Some(errors) = graphql_errors(&value) {
                return Err(ClientError::GraphQl(errors));
            }
            value
                .get("data")
                .cloned()
                .filter(|d| !d.is_null())
                .ok_or_else(|| ClientError::Decode("response has no data".to_owned()))
        })
    }
}

/// A readable line for a failed HTTP response: proxies answer with an HTML
/// page, which says less than the status does.
fn http_body_summary(status: u16, text: &str) -> String {
    let trimmed = text.trim();
    let html = trimmed.starts_with('<');
    let known = match status {
        502 => Some("bad gateway: Dagster's webserver did not answer the proxy"),
        503 => Some("service unavailable: Dagster's webserver is restarting or overloaded"),
        504 => Some("gateway timeout: Dagster took too long to answer"),
        _ => None,
    };
    if let Some(known) = known
        && (html || trimmed.is_empty())
    {
        return known.to_owned();
    }
    if html {
        // The page's title, else its text without tags.
        let title = trimmed
            .split_once("<title>")
            .and_then(|(_, rest)| rest.split_once("</title>"))
            .map(|(t, _)| t.trim().to_owned());
        if let Some(title) = title.filter(|t| !t.is_empty()) {
            return title;
        }
    }
    let flat: String = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(200).collect()
}

/// Whether a failed request may succeed if sent again: a proxy or webserver
/// hiccup, or a timeout.
const fn transient(error: &ClientError) -> bool {
    match error {
        ClientError::Http { status, .. } => matches!(*status, 502..=504),
        ClientError::Network(_) => true,
        _ => false,
    }
}

/// Pauses before retrying a read that failed transiently.
const READ_RETRIES: [u64; 2] = [500, 1500];

/// [`Client::asset_schemas`]'s decoding: `dagster/table_name` and
/// `dagster/column_schema` entries of each asset.
fn decode_schemas(nodes: &Value) -> BTreeMap<AssetKey, bdag_client_models::AssetSchema> {
    use bdag_client_models::{AssetSchema, SchemaColumn, Tag};
    let mut out = BTreeMap::new();
    for node in nodes.as_array().into_iter().flatten() {
        let Some(path) = node["assetKey"]["path"].as_array() else {
            continue;
        };
        let key = AssetKey {
            path: path
                .iter()
                .filter_map(|p| p.as_str().map(str::to_owned))
                .collect(),
        };
        let mut schema = AssetSchema::default();
        for entry in node["metadataEntries"].as_array().into_iter().flatten() {
            match entry["label"].as_str() {
                Some("dagster/table_name") => {
                    schema.table_name = entry["text"].as_str().map(str::to_owned);
                }
                Some("dagster/column_schema") => {
                    let columns = entry["schema"]["columns"].as_array().into_iter().flatten();
                    schema.columns = columns
                        .map(|c| SchemaColumn {
                            name: c["name"].as_str().unwrap_or_default().to_owned(),
                            tags: c["tags"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .map(|t| Tag {
                                    key: t["key"].as_str().unwrap_or_default().to_owned(),
                                    value: t["value"].as_str().unwrap_or_default().to_owned(),
                                })
                                .collect(),
                        })
                        .collect();
                }
                _ => {}
            }
        }
        if schema.table_name.is_some() || !schema.columns.is_empty() {
            out.insert(key, schema);
        }
    }
    out
}

fn network_error(e: &switchy_http::native::Error) -> ClientError {
    use switchy_http::native::Error;
    ClientError::Network(match e {
        Error::Tls(inner) => format!("TLS: {inner}"),
        Error::Timeout => "timed out".to_owned(),
        Error::Connect(inner) => format!("cannot connect: {inner}"),
        other => other.to_string(),
    })
}

fn graphql_errors(value: &Value) -> Option<String> {
    let errors = value.get("errors")?.as_array()?;
    if errors.is_empty() {
        return None;
    }
    Some(
        errors
            .iter()
            .map(|e| {
                e.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("(no message)")
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// Filters for [`Client::runs`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunsFilter {
    /// Only these statuses.
    pub statuses: Vec<RunStatus>,
    /// Only this job.
    pub job_name: Option<String>,
    /// Only runs with these tags (`key`, `value`).
    pub tags: Vec<(String, String)>,
    /// Only these run ids.
    pub run_ids: Vec<String>,
    /// Created at or after (epoch seconds).
    pub created_after: Option<i64>,
    /// Created before (epoch seconds).
    pub created_before: Option<i64>,
    /// Updated at or after (epoch seconds).
    pub updated_after: Option<i64>,
    /// Updated before (epoch seconds).
    pub updated_before: Option<i64>,
}

impl RunsFilter {
    fn to_json(&self) -> Value {
        let mut filter = serde_json::Map::new();
        if !self.statuses.is_empty() {
            filter.insert(
                "statuses".into(),
                self.statuses.iter().map(|s| s.as_graphql()).collect(),
            );
        }
        if let Some(job) = &self.job_name {
            filter.insert("pipelineName".into(), json!(job));
        }
        if !self.tags.is_empty() {
            filter.insert(
                "tags".into(),
                self.tags
                    .iter()
                    .map(|(k, v)| json!({"key": k, "value": v}))
                    .collect(),
            );
        }
        if !self.run_ids.is_empty() {
            filter.insert("runIds".into(), json!(self.run_ids));
        }
        for (name, value) in [
            ("createdAfter", self.created_after),
            ("createdBefore", self.created_before),
            ("updatedAfter", self.updated_after),
            ("updatedBefore", self.updated_before),
        ] {
            if let Some(secs) = value {
                filter.insert(name.into(), json!(secs));
            }
        }
        Value::Object(filter)
    }
}

/// One asset's partition stats and recent events.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AssetDetail {
    /// Partition counts (partitioned assets).
    pub partition_stats: Option<PartitionStats>,
    /// Materializations and observations, newest first.
    pub events: Vec<AssetEvent>,
    /// Whether it is up to date with code and upstream data.
    pub stale: Option<StaleStatus>,
    /// Why it is stale.
    pub stale_causes: Vec<StaleCause>,
    /// Its checks, with results for the latest materialization.
    pub checks: Vec<AssetCheck>,
    /// Its freshness policy and lateness.
    pub freshness: Freshness,
}

/// What to re-execute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReexecuteStrategy {
    /// Only failed steps (and what depends on them).
    FromFailure,
    /// Only failed assets.
    FromAssetFailure,
    /// Everything.
    AllSteps,
}

impl ReexecuteStrategy {
    const fn as_graphql(self) -> &'static str {
        match self {
            Self::FromFailure => "FROM_FAILURE",
            Self::FromAssetFailure => "FROM_ASSET_FAILURE",
            Self::AllSteps => "ALL_STEPS",
        }
    }
}

/// The partitions a launch targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PartitionSelection {
    /// Unpartitioned (or the latest partition is not wanted).
    None,
    /// Exactly these keys.
    Keys(Vec<String>),
    /// Every partition.
    All,
}

/// What happened to an asset at one moment (`bdag.asset_events`).
#[derive(Debug, Clone, PartialEq)]
pub struct AssetEventRecord {
    /// The asset.
    pub asset: AssetKey,
    /// `materialization`, `failure` or `observation`.
    pub kind: &'static str,
    /// When (epoch seconds).
    pub timestamp: f64,
    /// The run.
    pub run_id: Option<String>,
    /// The partition.
    pub partition: Option<String>,
    /// Metadata `(label, value)` pairs.
    pub metadata: Vec<(String, String)>,
}

/// What an asset backfill launched from the launch dialog targets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackfillRequest {
    /// Every asset in it (partitioned or not).
    pub assets: Vec<AssetKey>,
    /// Its partitions.
    pub partitions: BackfillPartitions,
    /// Shown on the Backfills page.
    pub title: Option<String>,
    /// Tags on every run.
    pub tags: Vec<(String, String)>,
    /// Run config YAML.
    pub run_config: Option<String>,
}

/// An inclusive `(start, end)` partition key range.
pub type KeyRange = (String, String);

/// The partitions of a [`BackfillRequest`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum BackfillPartitions {
    /// Every partition of every asset.
    #[default]
    All,
    /// These keys of the selection's most upstream partitioned assets;
    /// Dagster derives the downstream ones through partition mappings.
    Keys(Vec<String>),
    /// Inclusive key ranges per asset (`None`: an unpartitioned asset).
    Ranges(Vec<(AssetKey, Option<Vec<KeyRange>>)>),
}

/// A Dagster GraphQL client.
#[derive(Debug, Clone)]
pub struct Client {
    transport: Arc<dyn Transport>,
    health: Arc<std::sync::Mutex<Health>>,
    live: Option<live::Live>,
}

/// A live subscription's results, decoded.
#[derive(Debug)]
pub struct LiveStream<T> {
    receiver: tokio::sync::mpsc::Receiver<Result<Value, ClientError>>,
    decode: fn(&Value) -> Result<T, ClientError>,
}

impl<T> LiveStream<T> {
    /// The next result; `None` when the subscription ended.
    pub async fn next(&mut self) -> Option<Result<T, ClientError>> {
        let item = self.receiver.recv().await?;
        Some(item.and_then(|data| (self.decode)(&data)))
    }
}

impl<T> futures_util::Stream for LiveStream<T> {
    type Item = Result<T, ClientError>;

    fn poll_next(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let this = self.get_mut();
        this.receiver
            .poll_recv(cx)
            .map(|item| item.map(|item| item.and_then(|data| (this.decode)(&data))))
    }
}

/// A code location changed state (loading, loaded, error).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocationEvent {
    /// `LOCATION_UPDATED`, `LOCATION_ERROR`, `LOCATION_RECONNECTED`, …
    pub kind: String,
    /// The location.
    pub location: String,
    /// What happened.
    pub message: String,
}

/// Whether the server is reachable, from the outcome of every request: a
/// network failure (DNS, TCP, TLS, timeout) marks it down, any response
/// (even an error) marks it up. Shared by a client's clones.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Health {
    /// When requests started failing at the network level.
    pub down_since: Option<std::time::Instant>,
    /// Network failures in a row.
    pub failures: u32,
    /// The latest network error.
    pub error: String,
}

impl Client {
    /// A client over `transport`.
    #[must_use]
    pub fn new(transport: Arc<dyn Transport>) -> Self {
        Self {
            transport,
            health: Arc::default(),
            live: None,
        }
    }

    /// Whether live subscriptions are available (over HTTP environments).
    #[must_use]
    pub const fn has_live(&self) -> bool {
        self.live.is_some()
    }

    /// A run's events as they happen, from `cursor` (or the start).
    ///
    /// # Errors
    ///
    /// * [`ClientError::Setup`] if this client has no live transport
    /// * [`ClientError::Network`] if the connection fails
    pub async fn run_logs_live(
        &self,
        run_id: &str,
        cursor: Option<&str>,
    ) -> Result<LiveStream<LogsPage>, ClientError> {
        let live = self
            .live
            .as_ref()
            .ok_or_else(|| ClientError::Setup("no live transport".to_owned()))?;
        let receiver = live
            .subscribe(
                ops::document(ops::SUBSCRIBE_RUN_LOGS),
                json!({ "runId": run_id, "cursor": cursor }),
            )
            .await?;
        Ok(LiveStream {
            receiver,
            decode: |data| {
                let payload = union_ok(
                    &data["pipelineRunLogs"],
                    "PipelineRunLogsSubscriptionSuccess",
                )?;
                Ok(LogsPage {
                    events: decode_events(&payload["messages"]),
                    cursor: payload["cursor"].as_str().unwrap_or_default().to_owned(),
                    has_more: false,
                })
            },
        })
    }

    /// Code locations changing state.
    ///
    /// # Errors
    ///
    /// * [`ClientError::Setup`] if this client has no live transport
    /// * [`ClientError::Network`] if the connection fails
    pub async fn locations_live(&self) -> Result<LiveStream<LocationEvent>, ClientError> {
        let live = self
            .live
            .as_ref()
            .ok_or_else(|| ClientError::Setup("no live transport".to_owned()))?;
        let receiver = live
            .subscribe(ops::document(ops::SUBSCRIBE_LOCATIONS), json!({}))
            .await?;
        Ok(LiveStream {
            receiver,
            decode: |data| {
                let event = &data["locationStateChangeEvents"]["event"];
                Ok(LocationEvent {
                    kind: event["eventType"].as_str().unwrap_or_default().to_owned(),
                    location: event["locationName"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    message: event["message"].as_str().unwrap_or_default().to_owned(),
                })
            },
        })
    }

    /// A step's captured output growing. Each item only says that it did;
    /// [`Self::captured_logs`] has the text.
    ///
    /// # Errors
    ///
    /// * [`ClientError::Setup`] if this client has no live transport
    /// * [`ClientError::Network`] if the connection fails
    pub async fn captured_logs_live(
        &self,
        run_id: &str,
        file_key: &str,
    ) -> Result<LiveStream<()>, ClientError> {
        let live = self
            .live
            .as_ref()
            .ok_or_else(|| ClientError::Setup("no live transport".to_owned()))?;
        // How Dagster names the captured output of a run.
        let log_key = [run_id, "compute_logs", file_key];
        let receiver = live
            .subscribe(
                ops::document(ops::SUBSCRIBE_CAPTURED_LOGS),
                json!({ "logKey": log_key }),
            )
            .await?;
        Ok(LiveStream {
            receiver,
            decode: |_| Ok(()),
        })
    }

    /// The server's reachability, from recent requests.
    #[must_use]
    pub fn health(&self) -> Health {
        self.health
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Run a document, recording whether the server answered.
    async fn send(&self, document: String, variables: Value) -> Result<Value, ClientError> {
        // Reads are retried after transient failures; writes never are (a
        // retried launch could run twice).
        let read = !document
            .lines()
            .any(|line| line.trim_start().starts_with("mutation"));
        let mut result = self
            .transport
            .execute(document.clone(), variables.clone())
            .await;
        if read {
            for pause in READ_RETRIES {
                match &result {
                    Err(e) if transient(e) => {
                        tokio::time::sleep(std::time::Duration::from_millis(pause)).await;
                        result = self
                            .transport
                            .execute(document.clone(), variables.clone())
                            .await;
                    }
                    _ => break,
                }
            }
        }
        let mut health = self
            .health
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &result {
            Err(ClientError::Network(message)) => {
                health
                    .down_since
                    .get_or_insert_with(std::time::Instant::now);
                health.failures = health.failures.saturating_add(1);
                health.error.clone_from(message);
            }
            _ => *health = Health::default(),
        }
        drop(health);
        result
    }

    /// A client over HTTP for an environment.
    ///
    /// # Errors
    ///
    /// * [`ClientError::Setup`] if the HTTP client cannot be built
    pub fn for_env(env: &EnvProfile) -> Result<Self, ClientError> {
        let mut client = Self::new(Arc::new(HttpTransport::new(env)?));
        let tls = tls::client_config(env.tls_server_name.as_deref())
            .map_err(|e| ClientError::Setup(format!("TLS setup failed: {e}")))?;
        client.live = Some(live::Live::new(&env.url, Arc::new(tls)));
        Ok(client)
    }

    async fn run(&self, operation: &str, variables: Value) -> Result<Value, ClientError> {
        self.send(ops::document(operation), variables).await
    }

    /// Run an arbitrary document (for `bdag query`); returns `data`.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn raw(&self, document: &str, variables: Value) -> Result<Value, ClientError> {
        self.send(document.to_owned(), variables).await
    }

    /// The server's Dagster version.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn version(&self) -> Result<String, ClientError> {
        let data = self.run(ops::VERSION, json!({})).await?;
        data.get("version")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| ClientError::Decode("no version".to_owned()))
    }

    /// Code locations and their load state.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn locations(&self) -> Result<Vec<LocationStatus>, ClientError> {
        let data = self.run(ops::LOCATIONS, json!({})).await?;
        let workspace = union_ok(&data["workspaceOrError"], "Workspace")?;
        let entries = workspace["locationEntries"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut out = Vec::with_capacity(entries.len());
        for entry in entries {
            let inner = &entry["locationOrLoadError"];
            let error = (inner["__typename"] == "PythonError")
                .then(|| decode::<PythonError>(inner.clone()))
                .transpose()?;
            let repositories = inner["repositories"].as_array().map_or_default(|r| {
                r.iter()
                    .filter_map(|r| r["name"].as_str().map(str::to_owned))
                    .collect()
            });
            let libraries = inner["dagsterLibraryVersions"]
                .as_array()
                .map_or_default(|libs| {
                    libs.iter()
                        .filter_map(|l| {
                            Some((
                                l["name"].as_str()?.to_owned(),
                                l["version"].as_str()?.to_owned(),
                            ))
                        })
                        .collect()
                });
            out.push(LocationStatus {
                name: entry["name"].as_str().unwrap_or_default().to_owned(),
                loading: entry["loadStatus"] == "LOADING",
                error,
                updated: entry["updatedTimestamp"].as_f64().unwrap_or_default(),
                version_key: entry["versionKey"].as_str().unwrap_or_default().to_owned(),
                repositories,
                libraries,
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// Every asset definition.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn asset_graph(&self) -> Result<Vec<AssetNode>, ClientError> {
        let data = self.run(ops::ASSET_GRAPH, json!({})).await?;
        decode(data["assetNodes"].clone())
    }

    /// Every asset's table name and columns (from definition metadata), for
    /// the selection terms that need them. Assets without either are left
    /// out.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn asset_schemas(
        &self,
    ) -> Result<BTreeMap<AssetKey, bdag_client_models::AssetSchema>, ClientError> {
        let data = self.run(ops::ASSET_SCHEMAS, json!({})).await?;
        Ok(decode_schemas(&data["assetNodes"]))
    }

    /// Latest status for `keys` (batched by the caller; ~200 per call is fine).
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn assets_latest(
        &self,
        keys: &[AssetKey],
    ) -> Result<Vec<AssetLatestInfo>, ClientError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let data = self
            .run(ops::ASSETS_LATEST, json!({ "keys": key_inputs(keys) }))
            .await?;
        let mut latest: Vec<AssetLatestInfo> = decode(data["assetsLatestInfo"].clone())?;
        // Health comes from `assetsOrError`; an instance without it (or an
        // error there) just leaves health unknown.
        let mut health: BTreeMap<Vec<String>, AssetHealth> = BTreeMap::new();
        if let Some(nodes) = data["assetsOrError"]["nodes"].as_array() {
            for node in nodes {
                let Ok(key) = serde_json::from_value::<AssetKey>(node["key"].clone()) else {
                    continue;
                };
                if let Ok(h) = serde_json::from_value::<AssetHealth>(node["assetHealth"].clone()) {
                    health.insert(key.path, h);
                }
            }
        }
        for info in &mut latest {
            info.health = health.remove(&info.asset_key.path);
        }
        Ok(latest)
    }

    /// Partition stats and the latest `limit` materializations/observations.
    ///
    /// # Errors
    ///
    /// * [`ClientError::NotFound`] for an unknown asset
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn asset_detail(
        &self,
        key: &AssetKey,
        limit: u32,
    ) -> Result<AssetDetail, ClientError> {
        let data = self
            .run(
                ops::ASSET_DETAIL,
                json!({ "key": {"path": key.path}, "limit": limit }),
            )
            .await?;
        let node = union_ok(&data["assetNodeOrError"], "AssetNode")?;
        let partition_stats = (!node["partitionStats"].is_null())
            .then(|| decode::<PartitionStats>(node["partitionStats"].clone()))
            .transpose()?;
        let mut events: Vec<AssetEvent> = decode(node["assetMaterializations"].clone())?;
        events.extend(decode::<Vec<AssetEvent>>(
            node["assetObservations"].clone(),
        )?);
        events.sort_by(|a, b| {
            b.epoch_secs()
                .unwrap_or_default()
                .total_cmp(&a.epoch_secs().unwrap_or_default())
        });
        events.truncate(limit as usize);
        let mut checks: Vec<AssetCheck> =
            if node["assetChecksOrError"]["__typename"] == "AssetChecks" {
                decode(node["assetChecksOrError"]["checks"].clone())?
            } else {
                Vec::new()
            };
        self.fill_check_executions(key, &mut checks).await;
        Ok(AssetDetail {
            partition_stats,
            events,
            stale: serde_json::from_value(node["staleStatus"].clone()).ok(),
            stale_causes: serde_json::from_value(node["staleCauses"].clone()).unwrap_or_default(),
            checks,
            freshness: freshness(node),
        })
    }

    /// Checks that ran apart from the latest materialization show their
    /// latest execution instead of none (the first few, concurrently; a
    /// failure leaves the check as it was).
    async fn fill_check_executions(&self, key: &AssetKey, checks: &mut [AssetCheck]) {
        const MAX: usize = 10;
        let missing: Vec<usize> = (0..checks.len())
            .filter(|i| checks[*i].execution_for_latest_materialization.is_none())
            .take(MAX)
            .collect();
        let fetches = missing.iter().map(|i| {
            self.run(
                ops::ASSET_CHECK_LATEST,
                json!({ "key": {"path": key.path}, "name": checks[*i].name }),
            )
        });
        let results = futures_util::future::join_all(fetches).await;
        for (i, result) in missing.into_iter().zip(results) {
            if let Ok(data) = result
                && let Some(latest) = data["assetCheckExecutions"].get(0)
            {
                checks[i].execution_for_latest_materialization =
                    serde_json::from_value(latest.clone()).ok();
            }
        }
    }

    /// Every partition of an asset with its status, in key order.
    ///
    /// # Errors
    ///
    /// * [`ClientError::NotFound`] for an unknown asset
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn asset_partitions(
        &self,
        key: &AssetKey,
    ) -> Result<Vec<PartitionStatus>, ClientError> {
        let data = self
            .run(ops::ASSET_PARTITIONS, json!({ "key": {"path": key.path} }))
            .await?;
        let node = union_ok(&data["assetNodeOrError"], "AssetNode")?;
        Ok(resolve_partition_statuses(
            &node["partitionKeysByDimension"],
            &node["assetPartitionStatuses"],
        ))
    }

    /// The partition spaces of `keys` that are partitioned (one request).
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn partition_spaces(
        &self,
        keys: &[AssetKey],
    ) -> Result<Vec<models::partition_pick::PartitionSpace>, ClientError> {
        let data = self
            .run(ops::PARTITION_SPACES, json!({ "keys": key_inputs(keys) }))
            .await?;
        Ok(data["assetNodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(partitions::partition_space)
            .collect())
    }

    /// Events of `keys` between `after` and `before` (epoch seconds), up
    /// to `limit` per asset, of the given kinds (`MATERIALIZATION`,
    /// `FAILED_TO_MATERIALIZE`, `OBSERVATION`), newest first per asset.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn asset_events(
        &self,
        keys: &[AssetKey],
        after: Option<f64>,
        before: Option<f64>,
        limit: u32,
        kinds: &[&str],
    ) -> Result<Vec<AssetEventRecord>, ClientError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let millis = |t: Option<f64>| t.map(|t| format!("{:.0}", t * 1000.0));
        let data = self
            .run(
                ops::ASSET_EVENTS,
                json!({
                    "keys": key_inputs(keys),
                    "after": millis(after),
                    "before": millis(before),
                    "limit": limit,
                    "types": kinds,
                }),
            )
            .await?;
        let connection = union_ok(&data["assetsOrError"], "AssetConnection")?;
        let mut out = Vec::new();
        for node in connection["nodes"].as_array().into_iter().flatten() {
            let Ok(asset) = serde_json::from_value::<AssetKey>(node["key"].clone()) else {
                continue;
            };
            for event in node["assetEventHistory"]["results"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let kind = match event["__typename"].as_str() {
                    Some("MaterializationEvent") => "materialization",
                    Some("FailedToMaterializeEvent") => "failure",
                    Some("ObservationEvent") => "observation",
                    _ => continue,
                };
                let metadata = event["metadataEntries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|m| serde_json::from_value::<models::MetadataEntry>(m.clone()).ok())
                    .map(|m| (m.label.clone(), m.value()))
                    .collect();
                out.push(AssetEventRecord {
                    asset: asset.clone(),
                    kind,
                    timestamp: event["timestamp"]
                        .as_str()
                        .and_then(|t| t.parse::<f64>().ok())
                        .map_or(0.0, |ms| ms / 1000.0),
                    run_id: event["runId"].as_str().map(str::to_owned),
                    partition: event["partition"].as_str().map(str::to_owned),
                    metadata,
                });
            }
        }
        Ok(out)
    }

    /// Partition counts of the partitioned assets among `keys` (one request).
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn partition_stats(
        &self,
        keys: &[AssetKey],
    ) -> Result<Vec<(AssetKey, PartitionStats)>, ClientError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let data = self
            .run(ops::PARTITION_STATS, json!({ "keys": key_inputs(keys) }))
            .await?;
        Ok(data["assetNodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|node| {
                let key = serde_json::from_value(node["assetKey"].clone()).ok()?;
                let stats = serde_json::from_value(node["partitionStats"].clone()).ok()?;
                Some((key, stats))
            })
            .collect())
    }

    /// Add `key` to the dynamic partitions set `set` of the code location
    /// at `address`.
    ///
    /// # Errors
    ///
    /// * [`ClientError::Refused`] if Dagster rejects the key (duplicate,
    ///   unauthorized)
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn add_dynamic_partition(
        &self,
        address: &RepoAddress,
        set: &str,
        key: &str,
    ) -> Result<(), ClientError> {
        let data = self
            .run(
                ops::ADD_DYNAMIC_PARTITION,
                json!({
                    "partitionKey": key,
                    "partitionsDefName": set,
                    "repositorySelector": {
                        "repositoryName": address.repository,
                        "repositoryLocationName": address.location,
                    },
                }),
            )
            .await?;
        union_ok(&data["addDynamicPartition"], "AddDynamicPartitionSuccess").map(|_| ())
    }

    /// Launch an asset backfill. Returns the backfill id.
    ///
    /// # Errors
    ///
    /// * [`ClientError::Refused`] if Dagster rejects the backfill
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn launch_asset_backfill(
        &self,
        request: &BackfillRequest,
    ) -> Result<String, ClientError> {
        let data = self
            .run(
                ops::LAUNCH_BACKFILL,
                json!({ "params": backfill_params(request) }),
            )
            .await?;
        backfill_id_from(&data["launchPartitionBackfill"])
    }

    /// The runs that touched an asset, newest first: those that
    /// materialized it or failed to (from its last `limit` such events) and
    /// the `known` ones its latest info names
    /// ([`AssetLatestInfo::run_ids`]: in progress, queued, and the latest,
    /// which may have failed before emitting any event). Dagster can't
    /// filter runs by asset, so this reads them by id; the rest of `filter`
    /// (statuses, job, tags) narrows them server-side and its `run_ids` is
    /// replaced.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn asset_runs(
        &self,
        key: &AssetKey,
        known: &[String],
        filter: &RunsFilter,
        limit: u32,
    ) -> Result<Vec<RunSummary>, ClientError> {
        let events = self
            .asset_events(
                std::slice::from_ref(key),
                None,
                None,
                limit,
                &["MATERIALIZATION", "FAILED_TO_MATERIALIZE"],
            )
            .await?;
        let mut ids: Vec<String> = known.to_vec();
        for id in events.into_iter().filter_map(|e| e.run_id) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let count = u32::try_from(ids.len()).unwrap_or(u32::MAX);
        let filter = RunsFilter {
            run_ids: ids,
            ..filter.clone()
        };
        let mut runs = self.runs(&filter, None, count).await?;
        runs.sort_by(|a, b| b.creation_time.total_cmp(&a.creation_time));
        Ok(runs)
    }

    /// A page of runs, newest first. Pass the last run id as `cursor` for
    /// the next page.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn runs(
        &self,
        filter: &RunsFilter,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<Vec<RunSummary>, ClientError> {
        let data = self
            .run(
                ops::RUNS,
                json!({ "filter": filter.to_json(), "cursor": cursor, "limit": limit }),
            )
            .await?;
        let runs = union_ok(&data["runsOrError"], "Runs")?;
        decode(runs["results"].clone())
    }

    /// One run with step stats.
    ///
    /// # Errors
    ///
    /// * [`ClientError::NotFound`] for an unknown run
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn run_detail(&self, run_id: &str) -> Result<RunDetail, ClientError> {
        let data = self.run(ops::RUN, json!({ "runId": run_id })).await?;
        decode(union_ok(&data["runOrError"], "Run")?.clone())
    }

    /// A page of a run's event log after `cursor`.
    ///
    /// # Errors
    ///
    /// * [`ClientError::NotFound`] for an unknown run
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn run_logs(
        &self,
        run_id: &str,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<LogsPage, ClientError> {
        let data = self
            .run(
                ops::RUN_LOGS,
                json!({ "runId": run_id, "cursor": cursor, "limit": limit }),
            )
            .await?;
        let page = union_ok(&data["logsForRun"], "EventConnection")?;
        Ok(LogsPage {
            events: decode_events(&page["events"]),
            cursor: page["cursor"].as_str().unwrap_or_default().to_owned(),
            has_more: page["hasMore"].as_bool().unwrap_or(false),
        })
    }

    /// Captured stdout/stderr for a compute-log file (`fileKey` from a
    /// `LogsCapturedEvent`, usually the step key).
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn captured_logs(
        &self,
        run_id: &str,
        file_key: &str,
    ) -> Result<CapturedLogs, ClientError> {
        let data = self
            .run(
                ops::CAPTURED_LOGS,
                json!({ "runId": run_id, "fileKey": file_key }),
            )
            .await?;
        let run = union_ok(&data["runOrError"], "Run")?;
        decode(run["capturedLogs"].clone())
    }

    /// Every sensor and schedule with its last `tick_limit` ticks.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn instigators(&self, tick_limit: u32) -> Result<Vec<Instigator>, ClientError> {
        let data = self
            .run(ops::INSTIGATORS, json!({ "tickLimit": tick_limit }))
            .await?;
        let repos = union_ok(&data["repositoriesOrError"], "RepositoryConnection")?;
        let mut out = Vec::new();
        for repo in repos["nodes"].as_array().into_iter().flatten() {
            let address = RepoAddress {
                location: repo["location"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                repository: repo["name"].as_str().unwrap_or_default().to_owned(),
            };
            for sensor in repo["sensors"].as_array().into_iter().flatten() {
                out.push(instigator_from(
                    sensor,
                    &sensor["sensorState"],
                    InstigationType::Sensor,
                    &address,
                )?);
            }
            for schedule in repo["schedules"].as_array().into_iter().flatten() {
                out.push(instigator_from(
                    schedule,
                    &schedule["scheduleState"],
                    InstigationType::Schedule,
                    &address,
                )?);
            }
        }
        out.sort_by(|a, b| (&a.address.location, &a.name).cmp(&(&b.address.location, &b.name)));
        Ok(out)
    }

    /// The last `limit` ticks of one sensor or schedule.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn instigator_ticks(
        &self,
        address: &RepoAddress,
        name: &str,
        limit: u32,
    ) -> Result<Vec<Tick>, ClientError> {
        let data = self
            .run(
                ops::INSTIGATOR_TICKS,
                json!({
                    "selector": {
                        "repositoryName": address.repository,
                        "repositoryLocationName": address.location,
                        "name": name,
                    },
                    "tickLimit": limit,
                }),
            )
            .await?;
        let state = union_ok(&data["instigationStateOrError"], "InstigationState")?;
        decode(state["ticks"].clone())
    }

    /// A page of backfills, newest first (cursor: the last backfill id).
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn backfills(
        &self,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<Vec<Backfill>, ClientError> {
        let data = self
            .run(ops::BACKFILLS, json!({ "cursor": cursor, "limit": limit }))
            .await?;
        let page = union_ok(&data["partitionBackfillsOrError"], "PartitionBackfills")?;
        decode(page["results"].clone())
    }

    /// One backfill.
    ///
    /// # Errors
    ///
    /// * [`ClientError::NotFound`] for an unknown backfill
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn backfill(&self, id: &str) -> Result<Backfill, ClientError> {
        let data = self.run(ops::BACKFILL, json!({ "id": id })).await?;
        decode(union_ok(&data["partitionBackfillOrError"], "PartitionBackfill")?.clone())
    }

    // -- Mutations --------------------------------------------------------

    /// Materialize assets that share one code location, in one run through
    /// their implicit asset job (as the UI's "Materialize" does). With one
    /// partition key, the run targets that partition; several keys or all
    /// partitions launch a backfill instead (see [`Client::launch_backfill`]).
    ///
    /// Returns the run id.
    ///
    /// # Errors
    ///
    /// * [`ClientError::Refused`] if the assets span locations, no asset job
    ///   covers them, or Dagster rejects the run
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn materialize(
        &self,
        assets: &[AssetNode],
        partition: Option<&str>,
        extra_tags: &[(String, String)],
        run_config: Option<&str>,
    ) -> Result<String, ClientError> {
        let (address, job) = asset_job(assets)?;
        let mut tags: Vec<Value> = extra_tags
            .iter()
            .map(|(k, v)| json!({"key": k, "value": v}))
            .collect();
        if let Some(partition) = partition {
            tags.push(json!({"key": "dagster/partition", "value": partition}));
        }
        let keys: Vec<AssetKey> = assets.iter().map(|a| a.asset_key.clone()).collect();
        let mut params = json!({
            "selector": {
                "jobName": job,
                "repositoryName": address.repository,
                "repositoryLocationName": address.location,
                "assetSelection": key_inputs(&keys),
            },
            "executionMetadata": { "tags": tags },
        });
        if let Some(config) = run_config {
            params["runConfigData"] = json!(config);
        }
        let data = self
            .run(ops::LAUNCH_RUN, json!({ "params": params }))
            .await?;
        run_id_from(&data["launchRun"])
    }

    /// Launch an asset backfill over `selection` for `assets`. Returns the
    /// backfill id.
    ///
    /// # Errors
    ///
    /// * [`ClientError::Refused`] if Dagster rejects the backfill
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn launch_backfill(
        &self,
        assets: &[AssetKey],
        selection: &PartitionSelection,
        title: Option<&str>,
        extra_tags: &[(String, String)],
    ) -> Result<String, ClientError> {
        let mut params = serde_json::Map::new();
        params.insert("assetSelection".into(), key_inputs(assets));
        match selection {
            PartitionSelection::All => {
                params.insert("allPartitions".into(), json!(true));
            }
            PartitionSelection::Keys(keys) => {
                params.insert("partitionNames".into(), json!(keys));
            }
            PartitionSelection::None => {}
        }
        if let Some(title) = title {
            params.insert("title".into(), json!(title));
        }
        if !extra_tags.is_empty() {
            params.insert(
                "tags".into(),
                extra_tags
                    .iter()
                    .map(|(k, v)| json!({"key": k, "value": v}))
                    .collect(),
            );
        }
        let data = self
            .run(
                ops::LAUNCH_BACKFILL,
                json!({ "params": Value::Object(params) }),
            )
            .await?;
        backfill_id_from(&data["launchPartitionBackfill"])
    }

    /// Re-execute a run. Returns the new run id.
    ///
    /// # Errors
    ///
    /// * [`ClientError::Refused`] if Dagster rejects the re-execution
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn reexecute(
        &self,
        run_id: &str,
        strategy: ReexecuteStrategy,
    ) -> Result<String, ClientError> {
        let data = self
            .run(
                ops::REEXECUTE_RUN,
                json!({ "params": { "parentRunId": run_id, "strategy": strategy.as_graphql() } }),
            )
            .await?;
        run_id_from(&data["launchRunReexecution"])
    }

    /// Terminate a run (`force` marks it canceled immediately).
    ///
    /// # Errors
    ///
    /// * [`ClientError::Refused`] if the run cannot be terminated
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn terminate(&self, run_id: &str, force: bool) -> Result<(), ClientError> {
        let policy = if force {
            "MARK_AS_CANCELED_IMMEDIATELY"
        } else {
            "SAFE_TERMINATE"
        };
        let data = self
            .run(
                ops::TERMINATE_RUN,
                json!({ "runId": run_id, "policy": policy }),
            )
            .await?;
        expect_type(&data["terminateRun"], "TerminateRunSuccess")
    }

    /// Re-run a backfill's failed partitions. Returns the new backfill id.
    ///
    /// # Errors
    ///
    /// * [`ClientError::Refused`] if Dagster rejects it
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn reexecute_backfill(&self, backfill_id: &str) -> Result<String, ClientError> {
        let data = self
            .run(
                ops::REEXECUTE_BACKFILL,
                json!({ "params": { "parentRunId": backfill_id, "strategy": "FROM_FAILURE" } }),
            )
            .await?;
        backfill_id_from(&data["reexecutePartitionBackfill"])
    }

    /// Cancel a backfill.
    ///
    /// # Errors
    ///
    /// * [`ClientError::Refused`] if it cannot be canceled
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn cancel_backfill(&self, backfill_id: &str) -> Result<(), ClientError> {
        let data = self
            .run(ops::CANCEL_BACKFILL, json!({ "id": backfill_id }))
            .await?;
        expect_type(&data["cancelPartitionBackfill"], "CancelBackfillSuccess")
    }

    /// Start or stop a sensor or schedule.
    ///
    /// # Errors
    ///
    /// * [`ClientError::Refused`] if Dagster refuses
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn set_instigator(
        &self,
        instigator: &Instigator,
        running: bool,
    ) -> Result<(), ClientError> {
        let address = &instigator.address;
        let (op, field, ok, variables) = match (instigator.kind, running) {
            (InstigationType::Schedule, true) => (
                ops::START_SCHEDULE,
                "startSchedule",
                "ScheduleStateResult",
                json!({ "selector": {
                    "repositoryName": address.repository,
                    "repositoryLocationName": address.location,
                    "scheduleName": instigator.name,
                }}),
            ),
            (InstigationType::Schedule, false) => (
                ops::STOP_SCHEDULE,
                "stopRunningSchedule",
                "ScheduleStateResult",
                json!({ "id": instigator.state_id, "selectorId": instigator.selector_id }),
            ),
            (_, true) => (
                ops::START_SENSOR,
                "startSensor",
                "Sensor",
                json!({ "selector": {
                    "repositoryName": address.repository,
                    "repositoryLocationName": address.location,
                    "sensorName": instigator.name,
                }}),
            ),
            (_, false) => (
                ops::STOP_SENSOR,
                "stopSensor",
                "StopSensorMutationResult",
                json!({ "id": instigator.state_id, "selectorId": instigator.selector_id }),
            ),
        };
        let data = self.run(op, variables).await?;
        expect_type(&data[field], ok)
    }

    /// Every job but the implicit asset jobs, by location then name.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn jobs(&self) -> Result<Vec<models::JobInfo>, ClientError> {
        let data = self.run(ops::JOBS, json!({})).await?;
        let repos = union_ok(&data["repositoriesOrError"], "RepositoryConnection")?;
        let mut jobs = Vec::new();
        for repo in repos["nodes"].as_array().into_iter().flatten() {
            let address = RepoAddress {
                location: repo["location"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                repository: repo["name"].as_str().unwrap_or_default().to_owned(),
            };
            for job in repo["jobs"].as_array().into_iter().flatten() {
                let Some(name) = job["name"].as_str().filter(|n| !n.starts_with("__")) else {
                    continue;
                };
                jobs.push(models::JobInfo {
                    name: name.to_owned(),
                    description: job["description"]
                        .as_str()
                        .filter(|d| !d.is_empty())
                        .map(str::to_owned),
                    address: address.clone(),
                    is_asset_job: job["isAssetJob"].as_bool().unwrap_or_default(),
                    presets: job["presets"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|p| {
                            Some(models::JobPreset {
                                name: p["name"].as_str()?.to_owned(),
                                run_config_yaml: p["runConfigYaml"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_owned(),
                            })
                        })
                        .collect(),
                });
            }
        }
        jobs.sort_by(|a, b| (&a.address.location, &a.name).cmp(&(&b.address.location, &b.name)));
        Ok(jobs)
    }

    /// Launch `job` with a run config (YAML) or a preset, else its default
    /// config. Returns the run id.
    ///
    /// # Errors
    ///
    /// * [`ClientError::Refused`] if Dagster rejects the run (an invalid
    ///   config, among others)
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn launch_job(
        &self,
        job: &models::JobInfo,
        run_config: Option<&str>,
        preset: Option<&str>,
        tags: &[(String, String)],
    ) -> Result<String, ClientError> {
        let tags: Vec<Value> = tags
            .iter()
            .map(|(k, v)| json!({"key": k, "value": v}))
            .collect();
        let mut params = json!({
            "selector": {
                "jobName": job.name,
                "repositoryName": job.address.repository,
                "repositoryLocationName": job.address.location,
            },
            "executionMetadata": { "tags": tags },
        });
        if let Some(config) = run_config {
            params["runConfigData"] = json!(config);
        }
        if let Some(preset) = preset {
            params["preset"] = json!(preset);
        }
        let data = self
            .run(ops::LAUNCH_RUN, json!({ "params": params }))
            .await?;
        run_id_from(&data["launchRun"])
    }

    /// An asset's latest `limit` automation condition evaluations, newest
    /// first (empty when the instance has none or needs a migration).
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn condition_evaluations(
        &self,
        key: &AssetKey,
        limit: u32,
    ) -> Result<Vec<models::ConditionEvaluation>, ClientError> {
        let data = self
            .run(
                ops::CONDITION_EVALUATIONS,
                json!({ "key": {"path": key.path}, "limit": limit }),
            )
            .await?;
        let records = &data["assetConditionEvaluationRecordsOrError"];
        if records["__typename"] != "AssetConditionEvaluationRecords" {
            return Ok(Vec::new());
        }
        decode(records["records"].clone())
    }

    /// The instance: daemons, the run queue and concurrency pools, with the
    /// number of queued and in-progress runs.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn instance(&self) -> Result<models::InstanceInfo, ClientError> {
        let data = self.run(ops::INSTANCE, json!({})).await?;
        let instance = &data["instance"];
        let mut info: models::InstanceInfo = decode(instance.clone())?;
        if let Some(daemons) = instance["daemonHealth"]["allDaemonStatuses"].as_array() {
            info.daemons = daemons
                .iter()
                .filter_map(|d| {
                    let mut status: models::DaemonStatus =
                        serde_json::from_value(d.clone()).ok()?;
                    status.error = d["lastHeartbeatErrors"][0]["message"]
                        .as_str()
                        .map(str::to_owned);
                    Some(status)
                })
                .collect();
        }
        info.queued = data["queued"]["count"].as_u64().unwrap_or_default();
        info.in_progress = data["inProgress"]["count"].as_u64().unwrap_or_default();
        Ok(info)
    }

    /// Set a sensor's cursor (`None` clears it).
    ///
    /// # Errors
    ///
    /// * [`ClientError::Refused`] if the server refuses
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn set_sensor_cursor(
        &self,
        sensor: &Instigator,
        cursor: Option<&str>,
    ) -> Result<(), ClientError> {
        let address = &sensor.address;
        let data = self
            .run(
                ops::SET_SENSOR_CURSOR,
                json!({
                    "selector": {
                        "repositoryName": address.repository,
                        "repositoryLocationName": address.location,
                        "sensorName": sensor.name,
                    },
                    "cursor": cursor,
                }),
            )
            .await?;
        expect_type(&data["setSensorCursor"], "Sensor")
    }

    /// Reload a code location.
    ///
    /// # Errors
    ///
    /// * [`ClientError::Refused`] if reload is not supported or not allowed
    /// * [`ClientError`] on transport or GraphQL errors
    pub async fn reload_location(&self, name: &str) -> Result<(), ClientError> {
        let data = self
            .run(ops::RELOAD_LOCATION, json!({ "name": name }))
            .await?;
        expect_type(&data["reloadRepositoryLocation"], "WorkspaceLocationEntry")
    }
}

/// The location and implicit asset job shared by `assets`.
///
/// # Errors
///
/// * [`ClientError::Refused`] if the assets span code locations or no
///   implicit asset job covers them all
pub fn asset_job(assets: &[AssetNode]) -> Result<(RepoAddress, String), ClientError> {
    let refused = |message: String| ClientError::Refused {
        kind: "InvalidSelection".to_owned(),
        message,
    };
    let Some(first) = assets.first() else {
        return Err(refused("no assets selected".to_owned()));
    };
    let address = first.address();
    if let Some(other) = assets.iter().find(|a| a.address() != address) {
        return Err(refused(format!(
            "assets span code locations ({} and {}); materialize them separately",
            address.location,
            other.address().location
        )));
    }
    let mut shared: Vec<&String> = first
        .job_names
        .iter()
        .filter(|j| j.starts_with("__ASSET_JOB"))
        .filter(|j| assets.iter().all(|a| a.job_names.contains(j)))
        .collect();
    shared.sort();
    shared.first().map_or_else(
        || {
            Err(refused(
                "no implicit asset job covers all of these assets (different partitions definitions?)"
                    .to_owned(),
            ))
        },
        |job| Ok((address.clone(), (*job).clone())),
    )
}

/// One run per group of `assets` that a single implicit asset job can
/// materialize: split by code location, then greedily by the job covering
/// the most remaining assets. Groups come in a stable order.
///
/// # Errors
///
/// * [`ClientError::Refused`] if some asset is in no implicit asset job
pub fn asset_job_groups(
    assets: &[AssetNode],
) -> Result<Vec<(RepoAddress, String, Vec<AssetNode>)>, ClientError> {
    let mut by_address: BTreeMap<(String, String), Vec<&AssetNode>> = BTreeMap::new();
    for asset in assets {
        let address = asset.address();
        by_address
            .entry((address.location, address.repository))
            .or_default()
            .push(asset);
    }
    let mut out = Vec::new();
    for ((location, repository), mut remaining) in by_address {
        while !remaining.is_empty() {
            // The job that covers the most of what is left (ties: by name).
            let mut counts: BTreeMap<&String, usize> = BTreeMap::new();
            for asset in &remaining {
                for job in asset
                    .job_names
                    .iter()
                    .filter(|j| j.starts_with("__ASSET_JOB"))
                {
                    *counts.entry(job).or_default() += 1;
                }
            }
            let Some((job, _)) = counts.iter().max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
            else {
                return Err(ClientError::Refused {
                    kind: "InvalidSelection".to_owned(),
                    message: format!(
                        "{} is in no implicit asset job; it cannot be materialized from here",
                        remaining[0].asset_key
                    ),
                });
            };
            let job = (*job).clone();
            let (covered, rest): (Vec<&AssetNode>, Vec<&AssetNode>) = remaining
                .into_iter()
                .partition(|a| a.job_names.contains(&job));
            out.push((
                RepoAddress {
                    location: location.clone(),
                    repository: repository.clone(),
                },
                job,
                covered.into_iter().cloned().collect(),
            ));
            remaining = rest;
        }
    }
    Ok(out)
}

fn instigator_from(
    def: &Value,
    state: &Value,
    kind: InstigationType,
    address: &RepoAddress,
) -> Result<Instigator, ClientError> {
    let ticks: Vec<Tick> = decode(state["ticks"].clone()).unwrap_or_default();
    let status = if state["status"] == "RUNNING" {
        InstigationStatus::Running
    } else {
        InstigationStatus::Stopped
    };
    let next_tick = def["nextTick"]["timestamp"]
        .as_f64()
        .or_else(|| def["futureTicks"]["results"][0]["timestamp"].as_f64());
    let targets = match kind {
        InstigationType::Schedule => def["pipelineName"]
            .as_str()
            .map_or_default(|p| vec![p.to_owned()]),
        _ => def["targets"].as_array().map_or_default(|t| {
            t.iter()
                .filter_map(|t| t["pipelineName"].as_str().map(str::to_owned))
                .collect()
        }),
    };
    Ok(Instigator {
        name: def["name"]
            .as_str()
            .ok_or_else(|| ClientError::Decode("instigator without a name".to_owned()))?
            .to_owned(),
        kind,
        status,
        address: address.clone(),
        state_id: state["id"].as_str().unwrap_or_default().to_owned(),
        selector_id: state["selectorId"].as_str().unwrap_or_default().to_owned(),
        cron: def["cronSchedule"].as_str().map(str::to_owned),
        timezone: def["executionTimezone"].as_str().map(str::to_owned),
        sensor_type: def["sensorType"].as_str().map(str::to_owned),
        min_interval_secs: def["minIntervalSeconds"].as_u64(),
        description: def["description"]
            .as_str()
            .filter(|d| !d.is_empty())
            .map(str::to_owned),
        next_tick,
        upcoming: def["futureTicks"]["results"]
            .as_array()
            .map_or_default(|r| r.iter().filter_map(|t| t["timestamp"].as_f64()).collect()),
        cursor: state["typeSpecificData"]["lastCursor"]
            .as_str()
            .map(str::to_owned),
        ticks,
        targets,
    })
}

fn key_inputs(keys: &[AssetKey]) -> Value {
    keys.iter().map(|k| json!({ "path": k.path })).collect()
}

/// `LaunchBackfillParams` for a request.
fn backfill_params(request: &BackfillRequest) -> Value {
    let mut params = serde_json::Map::new();
    match &request.partitions {
        BackfillPartitions::All => {
            params.insert("assetSelection".into(), key_inputs(&request.assets));
            params.insert("allPartitions".into(), json!(true));
        }
        BackfillPartitions::Keys(keys) => {
            params.insert("assetSelection".into(), key_inputs(&request.assets));
            params.insert("partitionNames".into(), json!(keys));
        }
        BackfillPartitions::Ranges(by_asset) => {
            let selectors: Vec<Value> = by_asset
                .iter()
                .map(|(key, ranges)| {
                    json!({
                        "assetKey": { "path": key.path },
                        "partitions": ranges.as_ref().map(|ranges| json!({
                            "ranges": ranges
                                .iter()
                                .map(|(start, end)| json!({ "start": start, "end": end }))
                                .collect::<Vec<_>>(),
                        })),
                    })
                })
                .collect();
            params.insert("partitionsByAssets".into(), Value::Array(selectors));
        }
    }
    if let Some(title) = &request.title {
        params.insert("title".into(), json!(title));
    }
    if !request.tags.is_empty() {
        params.insert(
            "tags".into(),
            request
                .tags
                .iter()
                .map(|(k, v)| json!({"key": k, "value": v}))
                .collect(),
        );
    }
    if let Some(config) = &request.run_config {
        params.insert("runConfigData".into(), json!(config));
    }
    Value::Object(params)
}

fn decode<T: for<'de> Deserialize<'de>>(value: Value) -> Result<T, ClientError> {
    serde_json::from_value(value).map_err(|e| ClientError::Decode(e.to_string()))
}

/// Run events from a GraphQL list. Unknown event types decode with
/// defaults; entries that are not objects are dropped.
fn decode_events(list: &Value) -> Vec<bdag_client_models::RunEvent> {
    list.as_array().map_or_default(|events| {
        events
            .iter()
            .filter_map(|e| serde_json::from_value(e.clone()).ok())
            .collect()
    })
}

/// The value of a `…OrError` union when it is `expected`, else the error.
/// An asset node's freshness policy, described, and how late it is.
fn freshness(node: &Value) -> Freshness {
    let internal = &node["internalFreshnessPolicy"];
    let legacy = &node["freshnessPolicy"];
    let hours = |secs: f64| models::format::duration(secs);
    let policy = match internal["__typename"].as_str() {
        Some("TimeWindowFreshnessPolicy") => internal["failWindowSeconds"].as_f64().map(|fail| {
            internal["warnWindowSeconds"].as_f64().map_or_else(
                || format!("within {}", hours(fail)),
                |warn| format!("within {} (warn after {})", hours(fail), hours(warn)),
            )
        }),
        Some("CronFreshnessPolicy") => internal["deadlineCron"].as_str().map(|cron| {
            format!(
                "by {cron} {} (window {})",
                internal["timezone"].as_str().unwrap_or("UTC"),
                hours(
                    internal["lowerBoundDeltaSeconds"]
                        .as_f64()
                        .unwrap_or_default()
                )
            )
        }),
        _ => legacy["maximumLagMinutes"].as_f64().map(|lag| {
            let base = format!("lag under {}", hours(lag * 60.0));
            legacy["cronSchedule"].as_str().map_or_else(
                || base.clone(),
                |cron| {
                    format!(
                        "{base} by {cron} {}",
                        legacy["cronScheduleTimezone"].as_str().unwrap_or("UTC")
                    )
                },
            )
        }),
    };
    Freshness {
        policy,
        minutes_late: node["freshnessInfo"]["currentMinutesLate"]
            .as_f64()
            .filter(|m| *m > 0.0),
    }
}

fn union_ok<'a>(value: &'a Value, expected: &str) -> Result<&'a Value, ClientError> {
    match value["__typename"].as_str() {
        Some(t) if t == expected => Ok(value),
        Some(_) => Err(union_error(value)),
        None if value.is_object() => Ok(value),
        None => Err(ClientError::Decode(format!("missing {expected}"))),
    }
}

fn union_error(value: &Value) -> ClientError {
    let kind = value["__typename"].as_str().unwrap_or("Error").to_owned();
    let message = value["message"]
        .as_str()
        .unwrap_or("(no message)")
        .trim()
        .to_owned();
    if kind == "PythonError" {
        let full = decode::<PythonError>(value.clone())
            .map_or_else(|_| message.clone(), |e| e.full_message());
        return ClientError::Python(full);
    }
    if kind.ends_with("NotFoundError") || kind.ends_with("NotFound") {
        return ClientError::NotFound(message);
    }
    ClientError::Refused { kind, message }
}

fn expect_type(value: &Value, ok: &str) -> Result<(), ClientError> {
    if value["__typename"].as_str() == Some(ok) {
        Ok(())
    } else {
        Err(union_error(value))
    }
}

fn run_id_from(value: &Value) -> Result<String, ClientError> {
    expect_type(value, "LaunchRunSuccess")?;
    value["run"]["runId"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| ClientError::Decode("launch succeeded without a run id".to_owned()))
}

fn backfill_id_from(value: &Value) -> Result<String, ClientError> {
    expect_type(value, "LaunchBackfillSuccess")?;
    value["backfillId"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| ClientError::Decode("launch succeeded without a backfill id".to_owned()))
}

#[cfg(test)]
mod tests;
