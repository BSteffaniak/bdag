//! Read-only Postgres and Kubernetes tools (from `bdag_ops`).

use bdag_ops::env_file::EnvLookup;
use bdag_ops::kube::Kube;
use bdag_ops::postgres::{QueryLimits, resolve, run_query};
use bdag_ops::{OpsError, kube};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{ToolEnv, ToolError, ToolSpec, limit, run, schema, tool_error};

pub(super) const SPECS: [ToolSpec; 5] = [
    ToolSpec {
        name: "sql",
        description: "Run one read-only SQL statement (SELECT, WITH, VALUES, TABLE, SHOW, \
                      EXPLAIN) on the environment's Postgres, in a read-only transaction with a \
                      30s timeout. Returns at most a few hundred rows with long cells cut.",
        read_only: true,
        schema: schema::<SqlInput>,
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
        "list_pods" => run(arguments, |input| list_pods(env, input)).await,
        "pod_logs" => run(arguments, |input| pod_logs(env, input)).await,
        "describe_pod" => run(arguments, |input| describe_pod(env, input)).await,
        "k8s_events" => run(arguments, |input| k8s_events(env, input)).await,
        _ => return None,
    })
}

fn ops_error(error: &OpsError) -> ToolError {
    tool_error(error.code(), error.to_string())
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SqlInput {
    /// One read-only SQL statement.
    sql: String,
    /// Most rows (default 200, at most 500).
    max_rows: Option<u32>,
}

async fn sql(env: &ToolEnv, input: SqlInput) -> Result<Value, ToolError> {
    // Refuse writes before looking for credentials.
    bdag_ops::postgres::check(&input.sql).map_err(|e| ops_error(&e))?;
    let context = env.env();
    let source = context.profile.postgres.clone().ok_or_else(|| {
        tool_error(
            "CONFIG",
            format!(
                "env `{}` has no Postgres configured (`postgres` under [env.{}] in bdag's \
                 config)",
                context.name, context.name
            ),
        )
    })?;
    let checkout = context.source.clone();
    let lookup = tokio::task::spawn_blocking(move || EnvLookup::load(checkout.as_deref()))
        .await
        .map_err(|e| tool_error("INTERNAL", e.to_string()))?;
    let credentials = resolve(&source, &|name| lookup.get(name)).map_err(|e| ops_error(&e))?;
    let limits = QueryLimits {
        max_rows: limit(input.max_rows, 200, 500),
        ..QueryLimits::default()
    };
    let result = run_query(&credentials, &input.sql, limits)
        .await
        .map_err(|e| ops_error(&e))?;
    Ok(json!({
        "env": context.name,
        "database": credentials.describe(),
        "columns": result.columns,
        "row_count": result.rows.len(),
        "rows": result.rows,
        "truncated": result.truncated,
        "elapsed_ms": result.elapsed_ms,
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
    serde_json::to_value(list).map_err(|e| tool_error("OUTPUT", e.to_string()))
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
    serde_json::to_value(text).map_err(|e| tool_error("OUTPUT", e.to_string()))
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
    serde_json::to_value(text).map_err(|e| tool_error("OUTPUT", e.to_string()))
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
    serde_json::to_value(text).map_err(|e| tool_error("OUTPUT", e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::super::invoke;
    use super::super::tests::{env_with, failed, graph_canned};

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
}
