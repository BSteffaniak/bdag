//! Read-only Postgres and Kubernetes tools (from `bdag_ops`).

use bdag_ops::env_file::EnvLookup;
use bdag_ops::kube::Kube;
use bdag_ops::postgres::{QueryLimits, resolve, run_query};
use bdag_ops::{OpsError, kube};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{ToolEnv, ToolError, ToolSpec, limit, run, schema};

pub(super) const SPECS: [ToolSpec; 6] = [
    ToolSpec {
        name: "sql",
        description: "Run one read-only SQL statement (SELECT, WITH, VALUES, TABLE, SHOW, \
                      EXPLAIN) on one of the env's databases (`database`, default the env's \
                      Postgres), in a read-only transaction with a 30s timeout. Returns at most \
                      a few hundred rows with long cells cut. bdag.sql_schema lists the \
                      databases and their tables.",
        read_only: true,
        schema: schema::<SqlInput>,
    },
    ToolSpec {
        name: "sql_schema",
        description: "The env's databases (name and what each holds), and one database's \
                      tables (filter by `schema` or a `search` word) or a `table`'s columns \
                      with their types.",
        read_only: true,
        schema: schema::<SqlSchemaInput>,
    },
    ToolSpec {
        name: "list_pods",
        description: "Pods in the env's Dagster namespace, newest first: phase, readiness, \
                      restarts, dagster/* labels and container problems (OOMKilled, \
                      CrashLoopBackOff, exit codes). Filter by run id, label selector or name.",
        read_only: true,
        schema: schema::<ListPodsInput>,
    },
    ToolSpec {
        name: "pod_logs",
        description: "The last lines of a pod's logs (optionally one container, or the \
                      previous crashed instance).",
        read_only: true,
        schema: schema::<PodLogsInput>,
    },
    ToolSpec {
        name: "describe_pod",
        description: "`kubectl describe pod` for one pod in the env's Dagster namespace.",
        read_only: true,
        schema: schema::<PodInput>,
    },
    ToolSpec {
        name: "k8s_events",
        description: "Recent Kubernetes events in the env's Dagster namespace (evictions, OOM \
                      kills, scheduling failures), optionally for one pod.",
        read_only: true,
        schema: schema::<EventsInput>,
    },
];

pub(super) async fn call(
    env: &ToolEnv,
    name: &str,
    arguments: Value,
) -> Option<Result<Value, ToolError>> {
    Some(match name {
        "sql" => run(arguments, |input| sql(env, input)).await,
        "sql_schema" => run(arguments, |input| sql_schema(env, input)).await,
        "list_pods" => run(arguments, |input| list_pods(env, input)).await,
        "pod_logs" => run(arguments, |input| pod_logs(env, input)).await,
        "describe_pod" => run(arguments, |input| describe_pod(env, input)).await,
        "k8s_events" => run(arguments, |input| k8s_events(env, input)).await,
        _ => return None,
    })
}

fn ops_error(error: &OpsError) -> ToolError {
    ToolError::new(error.code(), error.to_string())
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SqlInput {
    /// One read-only SQL statement.
    sql: String,
    /// Which database (default `default`, the env's `postgres`; see
    /// `bdag.sql_schema`).
    database: Option<String>,
    /// Most rows (default 200, at most 500).
    max_rows: Option<u32>,
}

/// The credentials of database `name` (default: the env's `postgres`),
/// with an error that says what is missing and where bdag looked.
async fn connect(
    env: &ToolEnv,
    name: Option<&str>,
) -> Result<(String, bdag_ops::postgres::PgCredentials), ToolError> {
    let context = env.env();
    let databases = context.profile.sql_databases();
    let names: Vec<&str> = databases.iter().map(|d| d.0.as_str()).collect();
    let wanted = name.unwrap_or("default");
    let Some((db_name, _, source)) = databases.iter().find(|d| d.0 == wanted) else {
        return Err(ToolError::new(
            "CONFIG",
            if databases.is_empty() {
                format!(
                    "env `{}` has no database configured (`postgres`, or \
                     [env.{}.databases.<name>], in bdag's config)",
                    context.name, context.name
                )
            } else {
                format!("no database `{wanted}`; this env has: {}", names.join(", "))
            },
        ));
    };
    let checkout = context.source.clone();
    let lookup = {
        let checkout = checkout.clone();
        tokio::task::spawn_blocking(move || EnvLookup::load(checkout.as_deref()))
            .await
            .map_err(|e| ToolError::new("INTERNAL", e.to_string()))?
    };
    let credentials = resolve(source, &|n| lookup.get(n)).map_err(|e| {
        let looked = checkout.as_ref().map_or_else(
            || "bdag's own environment (no source checkout is configured)".to_owned(),
            |dir| {
                let file = dir.join(".env");
                format!(
                    "bdag's own environment and {} ({})",
                    file.display(),
                    if file.is_file() { "present" } else { "missing" }
                )
            },
        );
        ToolError::new(
            "CONFIG",
            format!(
                "database `{db_name}`: {e}. Looked in {looked}. Start bdag from a shell that \
                 has the variables, or put them in that .env."
            ),
        )
    })?;
    Ok((db_name.clone(), credentials))
}

async fn sql(env: &ToolEnv, input: SqlInput) -> Result<Value, ToolError> {
    // Refuse writes before looking for credentials.
    bdag_ops::postgres::check(&input.sql).map_err(|e| ops_error(&e))?;
    let (name, credentials) = connect(env, input.database.as_deref()).await?;
    let limits = QueryLimits {
        max_rows: limit(input.max_rows, 200, 500),
        ..QueryLimits::default()
    };
    let result = run_query(&credentials, &input.sql, limits)
        .await
        .map_err(|e| ops_error(&e))?;
    Ok(json!({
        "env": env.env().name,
        "database": name,
        "connection": credentials.describe(),
        "columns": result.columns,
        "row_count": result.rows.len(),
        "rows": result.rows,
        "truncated": result.truncated,
        "elapsed_ms": result.elapsed_ms,
    }))
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SqlSchemaInput {
    /// The database (default `default`, the env's `postgres`).
    database: Option<String>,
    /// Only this schema.
    schema: Option<String>,
    /// A table (`schema.table` or `table`): list its columns.
    table: Option<String>,
    /// Only tables whose name contains this.
    search: Option<String>,
}

/// The configured databases, and one database's tables or a table's
/// columns.
async fn sql_schema(env: &ToolEnv, input: SqlSchemaInput) -> Result<Value, ToolError> {
    let databases: Vec<Value> = env
        .env()
        .profile
        .sql_databases()
        .into_iter()
        .map(|(name, description, _)| json!({"name": name, "description": description}))
        .collect();
    let (name, credentials) = connect(env, input.database.as_deref()).await?;
    // Identifiers go in as literals: escape quotes.
    let lit = |s: &str| format!("'{}'", s.replace('\'', "''"));
    let sql = if let Some(table) = &input.table {
        let (schema, table) = table.split_once('.').map_or_else(
            || (input.schema.clone(), table.as_str()),
            |(s, t)| (Some(s.to_owned()), t),
        );
        format!(
            "select table_schema, column_name, data_type, is_nullable from \
             information_schema.columns where table_name = {}{} order by table_schema, \
             ordinal_position",
            lit(table),
            schema.map_or_default(|s| format!(" and table_schema = {}", lit(&s)))
        )
    } else {
        format!(
            "select table_schema, table_name, table_type from information_schema.tables where \
             table_schema not in ('pg_catalog', 'information_schema'){}{} order by 1, 2",
            input
                .schema
                .as_deref()
                .map_or_default(|s| format!(" and table_schema = {}", lit(s))),
            input
                .search
                .as_deref()
                .map_or_default(|s| format!(" and table_name ilike {}", lit(&format!("%{s}%"))))
        )
    };
    let result = run_query(
        &credentials,
        &sql,
        QueryLimits {
            max_rows: 500,
            ..QueryLimits::default()
        },
    )
    .await
    .map_err(|e| ops_error(&e))?;
    Ok(json!({
        "env": env.env().name,
        "databases": databases,
        "database": name,
        "columns": result.columns,
        "rows": result.rows,
        "truncated": result.truncated,
    }))
}

fn kube_for(env: &ToolEnv) -> Kube {
    let context = env.env();
    Kube::for_env(&context.name, &context.profile)
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ListPodsInput {
    /// Only pods of this Dagster run (the `dagster/run-id` label).
    run_id: Option<String>,
    /// A label selector (`dagster/job=x`), instead of `run_id`.
    label_selector: Option<String>,
    /// Only pods whose name contains this.
    name_contains: Option<String>,
    /// Most pods (default 50, at most 200).
    limit: Option<u32>,
}

async fn list_pods(env: &ToolEnv, input: ListPodsInput) -> Result<Value, ToolError> {
    let selector = match (input.run_id, input.label_selector) {
        (Some(run_id), _) => Some(format!("dagster/run-id={run_id}")),
        (None, selector) => selector,
    };
    let list = kube_for(env)
        .list_pods(
            selector.as_deref(),
            input.name_contains.as_deref(),
            limit(
                input.limit,
                50,
                u32::try_from(kube::MAX_PODS).unwrap_or(200),
            ),
        )
        .await
        .map_err(|e| ops_error(&e))?;
    serde_json::to_value(list).map_err(|e| ToolError::new("OUTPUT", e.to_string()))
}

#[derive(Debug, Deserialize, JsonSchema)]
struct PodLogsInput {
    /// Pod name.
    pod: String,
    /// Container name (when the pod has several).
    container: Option<String>,
    /// Lines from the end (default 200, at most 2000).
    tail_lines: Option<u32>,
    /// Logs of the previous (crashed) container instance.
    previous: Option<bool>,
}

async fn pod_logs(env: &ToolEnv, input: PodLogsInput) -> Result<Value, ToolError> {
    let text = kube_for(env)
        .pod_logs(
            &input.pod,
            input.container.as_deref(),
            input.tail_lines.unwrap_or(200),
            input.previous.unwrap_or(false),
        )
        .await
        .map_err(|e| ops_error(&e))?;
    serde_json::to_value(text).map_err(|e| ToolError::new("OUTPUT", e.to_string()))
}

#[derive(Debug, Deserialize, JsonSchema)]
struct PodInput {
    /// Pod name.
    pod: String,
}

async fn describe_pod(env: &ToolEnv, input: PodInput) -> Result<Value, ToolError> {
    let text = kube_for(env)
        .describe_pod(&input.pod)
        .await
        .map_err(|e| ops_error(&e))?;
    serde_json::to_value(text).map_err(|e| ToolError::new("OUTPUT", e.to_string()))
}

#[derive(Debug, Deserialize, JsonSchema)]
struct EventsInput {
    /// Only events about this pod.
    pod: Option<String>,
}

async fn k8s_events(env: &ToolEnv, input: EventsInput) -> Result<Value, ToolError> {
    let text = kube_for(env)
        .events(input.pod.as_deref())
        .await
        .map_err(|e| ops_error(&e))?;
    serde_json::to_value(text).map_err(|e| ToolError::new("OUTPUT", e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{env_with, failed, graph_canned, invoke};

    #[tokio::test]
    async fn ops_tools_explain_missing_settings() {
        // The default dev profile has no kube context.
        let (env, _rx) = env_with(&graph_canned(), None);
        let (code, message) = failed(invoke(&env, "bdag.list_pods", "{}").await);
        assert_eq!(code, "CONFIG");
        assert!(message.contains("kube_context"), "{message}");
        let (code, _) = failed(invoke(&env, "bdag.pod_logs", r#"{"pod": "Bad Name"}"#).await);
        assert_eq!(code, "INVALID_NAME");
        // Writes are refused before any connection is attempted.
        let (code, _) = failed(invoke(&env, "bdag.sql", r#"{"sql": "delete from t"}"#).await);
        assert_eq!(code, "REFUSED");
    }

    #[tokio::test]
    async fn named_databases_say_what_is_missing_and_where_bdag_looked() {
        use std::sync::Arc;
        let checkout = tempfile::tempdir().unwrap();
        let mut profile = bdag_config_models::default_envs()["local"].clone();
        profile.databases.insert(
            "dagster".to_owned(),
            bdag_config_models::NamedDatabase {
                description: Some("Dagster's run storage".to_owned()),
                postgres: bdag_config_models::PostgresSource::UrlEnv {
                    var: "BDAG_TEST_UNSET_DAGSTER_URL".to_owned(),
                },
            },
        );
        let (events, _rx) = tokio::sync::mpsc::unbounded_channel();
        let env = super::super::ToolEnv::new(
            crate::EnvContext {
                name: "dev".to_owned(),
                profile,
                client: bdag_client::Client::new(Arc::new(graph_canned())),
                source: Some(checkout.path().to_path_buf()),
            },
            bcode_session_bridge_assistant::Host::new(events),
        );
        let (code, message) = failed(
            invoke(
                &env,
                "bdag.sql",
                r#"{"sql": "select 1", "database": "warehouse"}"#,
            )
            .await,
        );
        assert_eq!(code, "CONFIG");
        assert!(message.contains("this env has: dagster"), "{message}");
        let (code, message) = failed(
            invoke(
                &env,
                "bdag.sql",
                r#"{"sql": "select 1", "database": "dagster"}"#,
            )
            .await,
        );
        assert_eq!(code, "CONFIG");
        assert!(message.contains("BDAG_TEST_UNSET_DAGSTER_URL"), "{message}");
        assert!(message.contains(".env (missing)"), "{message}");
    }

    /// What the env's Postgres holds (warehouse tables, Dagster's storage):
    /// `BDAG_PREVIEW_ENV=<env> cargo test -p bdag_assistant live_postgres_tables -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "needs a real env's Postgres"]
    async fn live_postgres_tables() {
        use bdag_ops::env_file::EnvLookup;
        use bdag_ops::postgres::{QueryLimits, resolve, run_query};
        let loaded = bdag_config::load().expect("config");
        let name = std::env::var("BDAG_PREVIEW_ENV").ok();
        let (env_name, env) = loaded.env(name.as_deref()).expect("env");
        let source = env.postgres.clone().expect("a Postgres for the env");
        let lookup = EnvLookup::load(bdag_config::source_path(&loaded.config).as_deref());
        let credentials = resolve(&source, &|n| lookup.get(n)).expect("credentials");
        println!("{env_name}: {}", credentials.describe());
        for sql in [
            "select table_schema, count(*) as tables from information_schema.tables \
             where table_schema not in ('pg_catalog', 'information_schema') \
             group by 1 order by 2 desc limit 25",
            "select table_schema, table_name from information_schema.tables \
             where table_name in ('runs', 'event_logs', 'asset_keys', 'run_tags', \
             'instance_info', 'asset_event_tags') order by 1, 2",
        ] {
            let result = run_query(&credentials, sql, QueryLimits::default())
                .await
                .expect("query");
            println!("{:?}", result.columns);
            for row in &result.rows {
                println!("{row:?}");
            }
        }
    }
}
