//! Write tools. Each asks the app to preview the [`AppAction`] (refusing
//! with a reason when it does not apply), then to perform it, which shows
//! bdag's confirmation dialog: the same path as the UI's own keys. The
//! assistant never calls a Dagster mutation itself.

use std::collections::BTreeMap;

use bdag_assistant_models::{AppAction, HostQuery, KeyRange, LaunchRequest};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{ToolEnv, ToolError, ToolSpec, run, schema, tool_error};

pub(super) const SPECS: [ToolSpec; 11] = [
    ToolSpec {
        name: "materialize",
        description: "Materialize assets. Unpartitioned assets go to bdag's confirmation; \
                      partitioned ones open bdag's launch dialog on `partition` (or the \
                      latest), where the user can adjust the choice and launch. bdag makes \
                      as few runs as it can (one per code location and job); for separate \
                      runs approved together, use launch_runs.",
        read_only: false,
        schema: schema::<MaterializeInput>,
    },
    ToolSpec {
        name: "launch_runs",
        description: "Launch several separate runs or backfills that the user reviews and \
                      approves together in one confirmation; they all launch at once and \
                      run in parallel (as Dagster's run queue allows), and one failing \
                      doesn't stop the others. Each entry is its own launch: `assets`, and \
                      for partitioned assets `partition` (one run), or `partitions` / \
                      `ranges` (a backfill); optional `tags`, `config`, `title`. Entries for \
                      partitioned assets must name their partitions. The result lists each \
                      launch: `run <id>`, `backfill <id>` or `failed: <why>`.",
        read_only: false,
        schema: schema::<LaunchRunsInput>,
    },
    ToolSpec {
        name: "launch_backfill",
        description: "Propose a backfill in bdag's launch dialog, pre-filled for the user to \
                      review and launch: a `preset` (all, failed, missing, failed_or_missing), \
                      `partitions` keys, or inclusive `ranges`; optional `tags`, `title`, \
                      `config` (YAML). Statuses are resolved by bdag, so prefer presets to \
                      listing failed keys yourself.",
        read_only: false,
        schema: schema::<BackfillInput>,
    },
    ToolSpec {
        name: "reexecute_run",
        description: "Re-execute a run (from failure by default, or all steps) after the user \
                      confirms in bdag.",
        read_only: false,
        schema: schema::<ReexecuteInput>,
    },
    ToolSpec {
        name: "terminate_run",
        description: "Terminate a queued or running run after the user confirms in bdag.",
        read_only: false,
        schema: schema::<RunIdInput>,
    },
    ToolSpec {
        name: "retry_backfill",
        description: "Re-run a backfill's failed partitions after the user confirms in bdag.",
        read_only: false,
        schema: schema::<BackfillIdInput>,
    },
    ToolSpec {
        name: "cancel_backfill",
        description: "Cancel a backfill after the user confirms in bdag.",
        read_only: false,
        schema: schema::<BackfillIdInput>,
    },
    ToolSpec {
        name: "set_instigator",
        description: "Start or stop a sensor or schedule after the user confirms in bdag.",
        read_only: false,
        schema: schema::<SetInstigatorInput>,
    },
    ToolSpec {
        name: "launch_job",
        description: "Launch a job after the user confirms in bdag: with its default config, \
                      one of its presets, or a run config given as YAML.",
        read_only: false,
        schema: schema::<LaunchJobInput>,
    },
    ToolSpec {
        name: "set_sensor_cursor",
        description: "Set a sensor's cursor (or clear it, to start over) after the user \
                      confirms in bdag.",
        read_only: false,
        schema: schema::<SensorCursorInput>,
    },
    ToolSpec {
        name: "reload_location",
        description: "Reload a code location after the user confirms in bdag.",
        read_only: false,
        schema: schema::<LocationNameInput>,
    },
];

pub(super) async fn call(
    env: &ToolEnv,
    name: &str,
    arguments: Value,
) -> Option<Result<Value, ToolError>> {
    let action = |action: Result<AppAction, ToolError>| async move { perform(env, action?).await };
    Some(match name {
        "materialize" => {
            run(arguments, |input: MaterializeInput| {
                launch(
                    env,
                    LaunchRequest {
                        assets: input.assets,
                        partitions: input.partition.into_iter().collect(),
                        tags: tag_map(input.tags),
                        config: input.config,
                        ..LaunchRequest::default()
                    },
                )
            })
            .await
        }
        "launch_runs" => {
            run(arguments, |input: LaunchRunsInput| {
                action(launch_runs(input))
            })
            .await
        }
        "launch_backfill" => {
            run(arguments, |input: BackfillInput| async move {
                launch(env, backfill_request(input)?).await
            })
            .await
        }
        "reexecute_run" => {
            run(arguments, |input: ReexecuteInput| {
                action(Ok(AppAction::Reexecute {
                    run_id: input.run_id,
                    all_steps: input.all_steps.unwrap_or(false),
                }))
            })
            .await
        }
        "terminate_run" => {
            run(arguments, |input: RunIdInput| {
                action(Ok(AppAction::Terminate {
                    run_id: input.run_id,
                }))
            })
            .await
        }
        "retry_backfill" => {
            run(arguments, |input: BackfillIdInput| {
                action(Ok(AppAction::RetryBackfill { id: input.id }))
            })
            .await
        }
        "cancel_backfill" => {
            run(arguments, |input: BackfillIdInput| {
                action(Ok(AppAction::CancelBackfill { id: input.id }))
            })
            .await
        }
        "set_instigator" => {
            run(arguments, |input: SetInstigatorInput| {
                action(Ok(AppAction::SetInstigator {
                    name: input.name,
                    location: input.location,
                    running: input.running,
                }))
            })
            .await
        }
        "launch_job" => {
            run(arguments, |input: LaunchJobInput| {
                action(Ok(AppAction::LaunchJob {
                    job: input.job,
                    location: input.location,
                    preset: input.preset,
                    config: input.config,
                }))
            })
            .await
        }
        "set_sensor_cursor" => {
            run(arguments, |input: SensorCursorInput| {
                action(Ok(AppAction::SetSensorCursor {
                    name: input.name,
                    location: input.location,
                    cursor: input.cursor,
                }))
            })
            .await
        }
        "reload_location" => {
            run(arguments, |input: LocationNameInput| {
                action(Ok(AppAction::ReloadLocation { name: input.name }))
            })
            .await
        }
        _ => return None,
    })
}

/// A backfill proposal from the tool's input.
fn backfill_request(input: BackfillInput) -> Result<LaunchRequest, ToolError> {
    let partitions = input.partitions.unwrap_or_default();
    let ranges: Vec<KeyRange> = input
        .ranges
        .unwrap_or_default()
        .into_iter()
        .map(|r| KeyRange {
            start: r.start,
            end: r.end,
        })
        .collect();
    let preset = input.preset.or_else(|| {
        input
            .all_partitions
            .unwrap_or(false)
            .then(|| "all".to_owned())
    });
    if let Some(p) = &preset
        && !matches!(
            p.as_str(),
            "all" | "failed" | "missing" | "failed_or_missing"
        )
    {
        return Err(tool_error(
            "INVALID_ARGUMENTS",
            "`preset` is one of all, failed, missing, failed_or_missing",
        ));
    }
    if preset.is_none() && partitions.is_empty() && ranges.is_empty() {
        return Err(tool_error(
            "INVALID_ARGUMENTS",
            "give a `preset`, `partitions` or `ranges`",
        ));
    }
    Ok(LaunchRequest {
        assets: input.assets,
        preset,
        partitions,
        ranges,
        tags: tag_map(input.tags),
        title: input.title,
        config: input.config,
        force_backfill: true,
    })
}

/// Open bdag's launch dialog pre-filled; the reply comes once the user
/// launches (and confirms) or closes it.
async fn launch(env: &ToolEnv, request: LaunchRequest) -> Result<Value, ToolError> {
    let environment = env.env();
    let result = env
        .host(HostQuery::Launch(request))
        .await
        .map_err(|error| match error.code.as_str() {
            "HOST" => tool_error("DECLINED_OR_FAILED", error.message),
            _ => error,
        })?;
    Ok(json!({
        "env": environment.name,
        "protected": environment.profile.protected,
        "result": result,
    }))
}

/// Preview, then perform through the app's confirmation.
async fn perform(env: &ToolEnv, action: AppAction) -> Result<Value, ToolError> {
    let environment = env.env();
    let preview =
        env.host(HostQuery::Preview(action.clone()))
            .await
            .map_err(|error| match error.code.as_str() {
                "HOST" => tool_error("NOT_APPLICABLE", error.message),
                _ => error,
            })?;
    let result =
        env.host(HostQuery::Act(action))
            .await
            .map_err(|error| match error.code.as_str() {
                "HOST" => tool_error("DECLINED_OR_FAILED", error.message),
                _ => error,
            })?;
    Ok(json!({
        "env": environment.name,
        "protected": environment.profile.protected,
        "preview": preview,
        "result": result,
    }))
}

#[derive(Debug, Deserialize, JsonSchema)]
struct MaterializeInput {
    /// Asset keys, slash-joined (same code location).
    assets: Vec<String>,
    /// One partition key, for partitioned assets (default: the latest).
    partition: Option<String>,
    /// Tags on the run.
    tags: Option<Vec<TagInput>>,
    /// Run config YAML.
    config: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct LaunchRunsInput {
    /// What the launches are for, shown in the confirmation.
    title: Option<String>,
    /// The launches, each its own run or backfill.
    runs: Vec<RunInput>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RunInput {
    /// Asset keys, slash-joined.
    assets: Vec<String>,
    /// One partition key: one run.
    partition: Option<String>,
    /// Partition keys: a backfill.
    partitions: Option<Vec<String>>,
    /// Inclusive partition key ranges: a backfill.
    ranges: Option<Vec<RangeInput>>,
    /// Tags on the run(s).
    tags: Option<Vec<TagInput>>,
    /// Run config YAML.
    config: Option<String>,
    /// A backfill's title.
    title: Option<String>,
}

/// Most launches in one batch.
const MAX_LAUNCHES: usize = 50;

/// The launches as one batch for one confirmation.
fn launch_runs(input: LaunchRunsInput) -> Result<AppAction, ToolError> {
    if input.runs.is_empty() {
        return Err(tool_error("BAD_INPUT", "no runs given"));
    }
    if input.runs.len() > MAX_LAUNCHES {
        return Err(tool_error(
            "BAD_INPUT",
            format!(
                "at most {MAX_LAUNCHES} launches at once (got {})",
                input.runs.len()
            ),
        ));
    }
    let n = input.runs.len();
    let actions: Vec<AppAction> = input
        .runs
        .into_iter()
        .map(|run| {
            let partitions = run.partitions.unwrap_or_default();
            let ranges: Vec<KeyRange> = run
                .ranges
                .unwrap_or_default()
                .into_iter()
                .map(|r| KeyRange {
                    start: r.start,
                    end: r.end,
                })
                .collect();
            if partitions.is_empty() && ranges.is_empty() {
                AppAction::Materialize {
                    assets: run.assets,
                    partition: run.partition,
                    tags: tag_map(run.tags),
                    config: run.config,
                }
            } else {
                AppAction::Backfill {
                    assets: run.assets,
                    partitions,
                    ranges,
                    tags: tag_map(run.tags),
                    title: run.title,
                    config: run.config,
                }
            }
        })
        .collect();
    Ok(AppAction::Batch {
        title: input
            .title
            .unwrap_or_else(|| format!("Launch {n} {}", if n == 1 { "run" } else { "runs" })),
        actions,
    })
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TagInput {
    /// Tag key.
    key: String,
    /// Tag value.
    value: String,
}

/// Tags as a map.
fn tag_map(tags: Option<Vec<TagInput>>) -> BTreeMap<String, String> {
    tags.into_iter()
        .flatten()
        .map(|t| (t.key, t.value))
        .collect()
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RangeInput {
    /// First partition key.
    start: String,
    /// Last partition key (inclusive).
    end: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct BackfillInput {
    /// Asset keys, slash-joined.
    assets: Vec<String>,
    /// `all`, `failed`, `missing` or `failed_or_missing`.
    preset: Option<String>,
    /// Partition keys.
    partitions: Option<Vec<String>>,
    /// Inclusive partition key ranges.
    ranges: Option<Vec<RangeInput>>,
    /// Same as `preset: all`.
    all_partitions: Option<bool>,
    /// Tags on every run.
    tags: Option<Vec<TagInput>>,
    /// Shown on the Backfills page.
    title: Option<String>,
    /// Run config YAML.
    config: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ReexecuteInput {
    /// Run id.
    run_id: String,
    /// Re-run every step instead of only the failed ones.
    all_steps: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RunIdInput {
    /// Run id.
    run_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct BackfillIdInput {
    /// Backfill id.
    id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SetInstigatorInput {
    /// Sensor or schedule name.
    name: String,
    /// Its code location (when the name is not unique).
    location: Option<String>,
    /// Start (true) or stop (false).
    running: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct LaunchJobInput {
    /// Job name.
    job: String,
    /// Its code location (when the name is not unique).
    location: Option<String>,
    /// One of the job's presets.
    preset: Option<String>,
    /// A run config, as YAML (omit for the default or a preset).
    config: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SensorCursorInput {
    /// Sensor name.
    name: String,
    /// Its code location (when the name is not unique).
    location: Option<String>,
    /// The new cursor; omit to clear it.
    cursor: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct LocationNameInput {
    /// Code location name.
    name: String,
}

#[cfg(test)]
mod tests {
    use bdag_assistant_models::{AppAction, AssistantEvent, HostQuery};

    use super::super::invoke;
    use super::super::tests::{completed, env_with, failed, graph_canned};

    /// An app that answers previews with `preview` and acts with `act`,
    /// recording every query.
    fn app(
        mut rx: tokio::sync::mpsc::UnboundedReceiver<AssistantEvent>,
        preview: Result<&'static str, &'static str>,
        act: Result<&'static str, &'static str>,
    ) -> tokio::task::JoinHandle<Vec<HostQuery>> {
        tokio::spawn(async move {
            let mut seen = Vec::new();
            while let Some(AssistantEvent::Host(request)) = rx.recv().await {
                let answer = match &request.query {
                    HostQuery::Preview(_) => preview,
                    _ => act,
                };
                seen.push(request.query);
                let _ = request.reply.send(
                    answer
                        .map(|text| serde_json::json!(text))
                        .map_err(str::to_owned),
                );
            }
            seen
        })
    }

    #[tokio::test]
    async fn writes_preview_then_act_through_the_app() {
        let (env, rx) = env_with(&graph_canned(), None);
        let app = app(
            rx,
            Ok("Re-execute run abc from failure"),
            Ok("launched run def"),
        );
        let out = completed(invoke(&env, "bdag.reexecute_run", r#"{"run_id": "abc"}"#).await);
        assert_eq!(out["preview"], "Re-execute run abc from failure");
        assert_eq!(out["result"], "launched run def");
        assert_eq!(out["env"], "dev");
        drop(env);
        let seen = app.await.unwrap();
        let action = AppAction::Reexecute {
            run_id: "abc".to_owned(),
            all_steps: false,
        };
        assert_eq!(
            seen,
            [HostQuery::Preview(action.clone()), HostQuery::Act(action)]
        );
    }

    #[tokio::test]
    async fn refused_previews_never_act_and_declines_are_reported() {
        let (env, rx) = env_with(&graph_canned(), None);
        let app1 = app(rx, Err("run abc is not failed"), Ok("unused"));
        let (code, message) =
            failed(invoke(&env, "bdag.terminate_run", r#"{"run_id": "abc"}"#).await);
        assert_eq!(code, "NOT_APPLICABLE");
        assert!(message.contains("not failed"));
        drop(env);
        assert_eq!(
            app1.await.unwrap().len(),
            1,
            "no Act after a refused preview"
        );

        let (env, rx) = env_with(&graph_canned(), None);
        let app2 = app(rx, Ok("Stop sensor x"), Err("the user declined"));
        let (code, _) = failed(
            invoke(
                &env,
                "bdag.set_instigator",
                r#"{"name": "x", "running": false}"#,
            )
            .await,
        );
        assert_eq!(code, "DECLINED_OR_FAILED");
        drop(env);
        app2.await.unwrap();
    }

    #[tokio::test]
    async fn backfills_need_partitions_or_an_explicit_all() {
        let (env, _rx) = env_with(&graph_canned(), None);
        let (code, _) =
            failed(invoke(&env, "bdag.launch_backfill", r#"{"assets": ["a/b"]}"#).await);
        assert_eq!(code, "INVALID_ARGUMENTS");
        let (code, _) = failed(
            invoke(
                &env,
                "bdag.launch_backfill",
                r#"{"assets": ["a/b"], "preset": "sometimes"}"#,
            )
            .await,
        );
        assert_eq!(code, "INVALID_ARGUMENTS");
    }

    #[tokio::test]
    async fn materializing_and_backfills_open_the_launch_dialog_prefilled() {
        let (env, rx) = env_with(&graph_canned(), None);
        let app = app(rx, Ok("unused"), Ok("launched backfill b1"));
        let out = completed(
            invoke(
                &env,
                "bdag.launch_backfill",
                r#"{"assets": ["a/b"], "preset": "failed", "tags": [{"key": "why", "value": "retry"}],
                    "ranges": [{"start": "2026-11-01", "end": "2026-11-07"}]}"#,
            )
            .await,
        );
        assert_eq!(out["result"], "launched backfill b1");
        let _ = completed(
            invoke(
                &env,
                "bdag.materialize",
                r#"{"assets": ["a/b"], "partition": "2026-11-03"}"#,
            )
            .await,
        );
        drop(env);
        let seen = app.await.unwrap();
        let [HostQuery::Launch(backfill), HostQuery::Launch(materialize)] = seen.as_slice() else {
            panic!("expected two launch requests, got {seen:?}");
        };
        assert_eq!(backfill.preset.as_deref(), Some("failed"));
        assert_eq!(backfill.ranges[0].end, "2026-11-07");
        assert_eq!(backfill.tags["why"], "retry");
        assert!(backfill.force_backfill);
        assert_eq!(materialize.partitions, ["2026-11-03"]);
        assert!(!materialize.force_backfill);
    }
}

#[cfg(test)]
mod launch_runs_tests {
    use bdag_assistant_models::AppAction;

    #[test]
    fn launch_runs_become_one_batch() {
        let input: super::LaunchRunsInput = serde_json::from_value(serde_json::json!({
            "runs": [
                {"assets": ["a/x"]},
                {"assets": ["a/y"], "partition": "2026-12-01"},
                {"assets": ["a/z"], "ranges": [{"start": "2026-12-01", "end": "2026-12-03"}]},
            ]
        }))
        .unwrap();
        let AppAction::Batch { title, actions } = super::launch_runs(input).unwrap() else {
            panic!()
        };
        assert_eq!(title, "Launch 3 runs");
        assert!(matches!(
            &actions[0],
            AppAction::Materialize {
                partition: None,
                ..
            }
        ));
        assert!(
            matches!(&actions[1], AppAction::Materialize { partition: Some(p), .. } if p == "2026-12-01")
        );
        assert!(matches!(&actions[2], AppAction::Backfill { ranges, .. } if ranges.len() == 1));
        let empty: super::LaunchRunsInput =
            serde_json::from_value(serde_json::json!({"runs": []})).unwrap();
        assert!(super::launch_runs(empty).is_err());
    }
}
