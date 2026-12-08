//! General read tools: any GraphQL query against Dagster (read-only,
//! checked against the pinned schema), and the schema itself.
//!
//! The curated tools answer common questions compactly; these reach
//! everything else Dagster's API exposes.

use bdag_client::graphql::{check_read_only, fit, search_schema};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{ToolEnv, ToolError, ToolSpec, dagster_error, limit, run, schema, tool_error};

pub(super) const SPECS: [ToolSpec; 2] = [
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
}
