//! Background work as runtime commands.
//!
//! The UI never awaits the network: each request is a [`Command`] whose
//! future reports back with a [`Msg`]. Keyed `replace` commands cancel stale
//! work (details for a row the user already scrolled past).

use std::future::Future;
use std::sync::{Arc, OnceLock};

use bdag_assistant_models::AppAction;
use bdag_client::models::AssetKey;
use bdag_client::{BackfillPartitions, BackfillRequest, Client, ReexecuteStrategy, RunsFilter};
use bdag_graph::AssetGraph;
use bmux_tui_runtime::{Command, CommandKey, Subscription, SubscriptionKey};

use crate::msg::{Msg, Reply};

/// Turn a request's error into a message (the client records reachability).
fn tracked<T>(result: Result<T, bdag_client::ClientError>) -> Result<T, String> {
    result.map_err(|e| e.to_string())
}

/// Record a failed request (writes, multi-step reads) and turn the error
/// into a message.
fn failed(e: bdag_client::ClientError) -> String {
    tracked::<()>(Err(e)).unwrap_err()
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// The Tokio runtime the HTTP client and Bcode bridge need. bmux polls
/// commands on switchy's executor, which has no Tokio reactor, so network
/// futures are spawned here and awaited from the command.
static TOKIO: OnceLock<tokio::runtime::Handle> = OnceLock::new();

/// Remember the current Tokio runtime (call from inside it).
pub fn capture_tokio() {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let _ = TOKIO.set(handle);
    }
}

/// Run `future` on the captured Tokio runtime (inline when none, as in tests).
pub fn on_tokio<F>(future: F) -> impl Future<Output = Option<F::Output>> + Send
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let handle = TOKIO.get().cloned();
    async move {
        match handle {
            Some(handle) => handle.spawn(future).await.ok(),
            None => Some(future.await),
        }
    }
}

/// Run `future` on the captured Tokio runtime and forward what it sends to
/// a runtime subscription, until either side goes away. Without a runtime
/// (tests) nothing runs.
fn live<F>(
    key: &str,
    run: impl FnOnce(tokio::sync::mpsc::Sender<Msg>) -> F + Send + 'static,
) -> Subscription<Msg>
where
    F: Future<Output = ()> + Send + 'static,
{
    Subscription::new(SubscriptionKey::new(key), move |sender| async move {
        let Some(handle) = TOKIO.get().cloned() else {
            return;
        };
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let task = handle.spawn(run(tx));
        while let Some(msg) = rx.recv().await {
            if sender.send(msg).await.is_err() {
                break;
            }
        }
        task.abort();
    })
}

/// Stream a run's events from `cursor`; ends with [`Msg::RunLiveEnded`].
pub fn run_logs_live(client: &Client, run_id: String, cursor: Option<String>) -> Subscription<Msg> {
    let client = client.clone();
    live(RUN_LOGS_LIVE, move |tx| async move {
        if let Ok(mut stream) = client.run_logs_live(&run_id, cursor.as_deref()).await {
            while let Some(item) = stream.next().await {
                let failed = item.is_err();
                let msg = Msg::RunLogs(run_id.clone(), item.map_err(|e| e.to_string()));
                if tx.send(msg).await.is_err() || failed {
                    break;
                }
            }
        }
        let _ = tx.send(Msg::RunLiveEnded(run_id)).await;
    })
}

/// The live run-log subscription's key (one at a time: the open run page).
pub const RUN_LOGS_LIVE: &str = "run-logs-live";

/// Code location state changes; ends with [`Msg::LocationsLiveEnded`].
pub fn locations_live(client: &Client) -> Subscription<Msg> {
    let client = client.clone();
    live("locations-live", move |tx| async move {
        if let Ok(mut stream) = client.locations_live().await {
            while let Some(Ok(event)) = stream.next().await {
                if tx.send(Msg::LocationChanged(event)).await.is_err() {
                    return;
                }
            }
        }
        let _ = tx.send(Msg::LocationsLiveEnded).await;
    })
}

/// How often the config files are checked for changes.
const CONFIG_POLL: std::time::Duration = std::time::Duration::from_secs(2);

/// Watch the config files `options` names; when any changes (or appears,
/// or goes), load them again and send [`Msg::ConfigReloaded`].
pub fn watch_config(options: bdag_config::LoadOptions) -> Subscription<Msg> {
    live("config-watch", move |tx| async move {
        let mut last = config_fingerprint(&options);
        let mut ticks = tokio::time::interval(CONFIG_POLL);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            let options = options.clone();
            let Ok((now, loaded)) = tokio::task::spawn_blocking(move || {
                let now = config_fingerprint(&options);
                (now, options)
            })
            .await
            else {
                return;
            };
            if now == last {
                continue;
            }
            last = now;
            let result = tokio::task::spawn_blocking(move || {
                bdag_config::load_with(&loaded).map_err(|e| e.to_string())
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            if tx.send(Msg::ConfigReloaded(result)).await.is_err() {
                return;
            }
        }
    })
}

/// Modification times of every config file (and fragment) that exists.
fn config_fingerprint(
    options: &bdag_config::LoadOptions,
) -> Vec<(std::path::PathBuf, Option<std::time::SystemTime>)> {
    let stamp = |path: &std::path::Path| {
        (
            path.to_owned(),
            std::fs::metadata(path).and_then(|m| m.modified()).ok(),
        )
    };
    let mut out: Vec<_> = options
        .user
        .iter()
        .chain(options.filters.iter())
        .chain(options.project.iter())
        .chain(options.explicit.iter())
        .map(|p| stamp(p))
        .collect();
    if let Some(dir) = &options.fragments {
        let mut fragments: Vec<_> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| stamp(&entry.path()))
            .collect();
        fragments.sort();
        out.extend(fragments);
    }
    out
}

/// Server version.
pub fn version(client: &Client) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new("version"), async move {
        on_tokio(async move { Some(Msg::Version(tracked(client.version().await))) })
            .await
            .flatten()
    })
}

/// Code locations.
pub fn locations(client: &Client) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new("locations"), async move {
        on_tokio(async move { Some(Msg::Locations(tracked(client.locations().await))) })
            .await
            .flatten()
    })
}

/// The asset graph.
pub fn graph(client: &Client) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new("graph"), async move {
        on_tokio(async move { Some(Msg::Graph(tracked(client.asset_graph().await))) })
            .await
            .flatten()
    })
}

/// Every asset's table name and columns.
pub fn schemas(client: &Client) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new("schemas"), async move {
        on_tokio(async move { Some(Msg::Schemas(client.asset_schemas().await.map_err(err))) })
            .await
            .flatten()
    })
}

/// Lay out a large graph off the UI thread.
pub fn graph_layout(graph: Arc<AssetGraph>, key: crate::graph_view::LayoutKey) -> Command<Msg> {
    Command::replace(CommandKey::new("graph-layout"), async move {
        on_tokio(async move {
            tokio::task::spawn_blocking(move || {
                let layout = key.layout(&graph);
                Msg::GraphLayout(key, Arc::new(layout))
            })
            .await
            .ok()
        })
        .await
        .flatten()
    })
}

/// Latest status for `keys`.
pub fn latest(client: &Client, keys: Vec<AssetKey>) -> Command<Msg> {
    let client = client.clone();
    Command::queue_latest(CommandKey::new("latest"), async move {
        on_tokio(async move {
            let mut all = Vec::new();
            for chunk in keys.chunks(150) {
                match client.assets_latest(chunk).await {
                    Ok(infos) => all.extend(infos),
                    Err(e) => return Some(Msg::Latest(keys, Err(err(e)))),
                }
            }
            Some(Msg::Latest(keys, Ok(all)))
        })
        .await
        .flatten()
    })
}

/// One asset's stats and events.
pub fn asset_detail(client: &Client, key: AssetKey) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new("asset-detail"), async move {
        on_tokio(async move {
            let result = tracked(client.asset_detail(&key, 25).await);
            Some(Msg::AssetDetail(key, result))
        })
        .await
        .flatten()
    })
}

/// One asset's partitions.
pub fn asset_partitions(client: &Client, key: AssetKey) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new("asset-partitions"), async move {
        on_tokio(async move {
            let result = tracked(client.asset_partitions(&key).await);
            Some(Msg::AssetPartitions(key, result))
        })
        .await
        .flatten()
    })
}

/// An asset's automation condition evaluations.
pub fn condition_evaluations(client: &Client, key: AssetKey) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new("condition-evaluations"), async move {
        on_tokio(async move {
            let result = tracked(client.condition_evaluations(&key, 25).await);
            Some(Msg::ConditionEvaluations(key, result))
        })
        .await
        .flatten()
    })
}

/// The runs that touched an asset (`known`: the ones its latest info names).
pub fn asset_runs(client: &Client, key: AssetKey, known: Vec<String>) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new("asset-runs"), async move {
        on_tokio(async move {
            let result = tracked(
                client
                    .asset_runs(&key, &known, &RunsFilter::default(), 50)
                    .await,
            );
            Some(Msg::AssetRuns(key, result))
        })
        .await
        .flatten()
    })
}

/// The runs list.
pub fn runs(client: &Client, filter: RunsFilter) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new("runs"), async move {
        on_tokio(async move { Some(Msg::Runs(tracked(client.runs(&filter, None, 200).await))) })
            .await
            .flatten()
    })
}

/// A run's detail.
pub fn run_detail(client: &Client, run_id: String, key: &str) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new(key.to_owned()), async move {
        on_tokio(async move {
            let result = tracked(client.run_detail(&run_id).await);
            Some(Msg::RunDetail(run_id, result))
        })
        .await
        .flatten()
    })
}

/// The run before `run` of the same job and target (finished), with its
/// steps; `None` when there is none among the job's recent runs.
pub fn previous_run(client: &Client, run: bdag_client::models::RunSummary) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new("previous-run"), async move {
        on_tokio(async move {
            let filter = RunsFilter {
                job_name: Some(run.job_name.clone()),
                ..RunsFilter::default()
            };
            let result = async {
                let recent = client.runs(&filter, None, 50).await?;
                let previous = recent.into_iter().find(|r| {
                    r.run_id != run.run_id
                        && r.creation_time < run.creation_time
                        && r.target() == run.target()
                        && r.status.is_finished()
                });
                match previous {
                    Some(p) => client.run_detail(&p.run_id).await.map(Some),
                    None => Ok(None),
                }
            }
            .await;
            Some(Msg::PreviousRun(run.run_id, tracked(result)))
        })
        .await
        .flatten()
    })
}

/// The next page of a run's log.
pub fn run_logs(client: &Client, run_id: String, cursor: Option<String>) -> Command<Msg> {
    let client = client.clone();
    Command::start_if_idle(CommandKey::new("run-logs"), async move {
        on_tokio(async move {
            let result = client
                .run_logs(&run_id, cursor.as_deref(), 2000)
                .await
                .map_err(failed);
            Some(Msg::RunLogs(run_id, result))
        })
        .await
        .flatten()
    })
}

/// Captured stdout/stderr for a step.
pub fn compute(client: &Client, run_id: String, step: String, file_key: String) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new("compute"), async move {
        on_tokio(async move {
            let result = tracked(client.captured_logs(&run_id, &file_key).await);
            Some(Msg::Compute(run_id, step, result))
        })
        .await
        .flatten()
    })
}

/// Sensors and schedules.
pub fn instigators(client: &Client) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new("instigators"), async move {
        on_tokio(async move { Some(Msg::Instigators(tracked(client.instigators(5).await))) })
            .await
            .flatten()
    })
}

/// More ticks for one instigator.
pub fn ticks(
    client: &Client,
    address: bdag_client::models::RepoAddress,
    name: String,
) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new("ticks"), async move {
        on_tokio(async move {
            let key = format!("{}/{name}", address.location);
            let result = client
                .instigator_ticks(&address, &name, 50)
                .await
                .map_err(failed);
            Some(Msg::Ticks(key, result))
        })
        .await
        .flatten()
    })
}

/// Backfills.
pub fn backfills(client: &Client) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new("backfills"), async move {
        on_tokio(async move { Some(Msg::Backfills(tracked(client.backfills(None, 100).await))) })
            .await
            .flatten()
    })
}

/// Every job.
pub fn jobs(client: &Client) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new("jobs"), async move {
        on_tokio(async move { Some(Msg::Jobs(tracked(client.jobs().await))) })
            .await
            .flatten()
    })
}

/// The instance: daemons, the run queue, concurrency pools.
pub fn instance(client: &Client) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new("instance"), async move {
        on_tokio(async move { Some(Msg::Instance(tracked(client.instance().await))) })
            .await
            .flatten()
    })
}

/// Tags every write from bdag carries, so runs are traceable.
fn tags(source: &str) -> Vec<(String, String)> {
    let user = std::env::var("USER").unwrap_or_else(|_| "unknown".to_owned());
    vec![
        ("bdag/launched_by".to_owned(), user),
        ("bdag/source".to_owned(), source.to_owned()),
    ]
}

/// Run a confirmed write.
pub fn execute(
    client: &Client,
    graph: Option<Arc<AssetGraph>>,
    known: Known,
    action: AppAction,
    replies: Vec<Reply>,
) -> Command<Msg> {
    let client = client.clone();
    let source = if replies.is_empty() {
        "tui"
    } else {
        "assistant"
    };
    Command::concurrent(async move {
        on_tokio(async move {
            let result = run_action(&client, graph.as_deref(), &known, &action, source).await;
            Some(Msg::ActionDone {
                action,
                result,
                replies,
            })
        })
        .await
        .flatten()
    })
}

/// Several launches' outcomes as one: each success (`run …`, `backfill
/// …`) and each failure (`failed: …`), joined by `; `. A failure only when
/// nothing launched.
fn report(outcomes: Vec<Result<String, String>>) -> Result<String, String> {
    let launched = outcomes.iter().any(Result::is_ok);
    let parts: Vec<String> = outcomes
        .into_iter()
        .map(|r| r.unwrap_or_else(|e| format!("failed: {e}")))
        .collect();
    if launched {
        Ok(parts.join("; "))
    } else {
        Err(parts
            .iter()
            .map(|p| p.trim_start_matches("failed: "))
            .collect::<Vec<_>>()
            .join("; "))
    }
}

/// What a write may need to look up: sensors and schedules, jobs.
#[derive(Debug, Clone, Default)]
pub struct Known {
    /// Sensors and schedules.
    pub instigators: Vec<bdag_client::models::Instigator>,
    /// Jobs.
    pub jobs: Vec<bdag_client::models::JobInfo>,
}

#[allow(clippy::too_many_lines)] // one arm per write
async fn run_action(
    client: &Client,
    graph: Option<&AssetGraph>,
    known: &Known,
    action: &AppAction,
    source: &str,
) -> Result<String, String> {
    let instigators = known.instigators.as_slice();
    let tags = tags(source);
    match action {
        AppAction::Materialize {
            assets,
            partition,
            tags: extra,
            config,
        } => {
            let graph = graph.ok_or("the asset graph is not loaded")?;
            let nodes = assets
                .iter()
                .map(|k| {
                    graph
                        .get(&AssetKey::parse(k))
                        .cloned()
                        .ok_or_else(|| format!("unknown asset {k}"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            let tags: Vec<(String, String)> = tags
                .into_iter()
                .chain(extra.iter().map(|(k, v)| (k.clone(), v.clone())))
                .collect();
            // One run per code location and job.
            let groups = bdag_client::asset_job_groups(&nodes).map_err(failed)?;
            // Every group launches, whatever happens to the others.
            let launches = groups.iter().map(|(_, _, group)| {
                client.materialize(group, partition.as_deref(), &tags, config.as_deref())
            });
            let outcomes: Vec<Result<String, String>> = futures_util::future::join_all(launches)
                .await
                .into_iter()
                .map(|r| r.map(|id| format!("run {id}")).map_err(failed))
                .collect();
            report(outcomes)
        }
        AppAction::Backfill {
            assets,
            partitions,
            ranges,
            tags: extra,
            title,
            config,
        } => {
            let keys: Vec<AssetKey> = assets.iter().map(|k| AssetKey::parse(k)).collect();
            let partitions = if !ranges.is_empty() {
                let graph = graph.ok_or("the asset graph is not loaded")?;
                let spans: Vec<bdag_client::KeyRange> = ranges
                    .iter()
                    .map(|r| (r.start.clone(), r.end.clone()))
                    .collect();
                BackfillPartitions::Ranges(
                    keys.iter()
                        .map(|k| {
                            let partitioned = graph.get(k).is_some_and(|n| n.is_partitioned);
                            (k.clone(), partitioned.then(|| spans.clone()))
                        })
                        .collect(),
                )
            } else if partitions.is_empty() {
                BackfillPartitions::All
            } else {
                BackfillPartitions::Keys(partitions.clone())
            };
            let request = BackfillRequest {
                assets: keys,
                partitions,
                title: title.clone(),
                tags: tags
                    .into_iter()
                    .chain(extra.iter().map(|(k, v)| (k.clone(), v.clone())))
                    .collect(),
                run_config: config.clone(),
            };
            client
                .launch_asset_backfill(&request)
                .await
                .map(|id| format!("backfill {id}"))
                .map_err(failed)
        }
        AppAction::Batch { actions, .. } => {
            // Every launch at once; one failing doesn't stop the others.
            // Boxed: the future recurses (one level; batches do not nest).
            let launches = actions
                .iter()
                .map(|child| Box::pin(run_action(client, graph, known, child, source)));
            let outcomes: Vec<Result<String, String>> = futures_util::future::join_all(launches)
                .await
                .into_iter()
                .zip(actions)
                .map(|(r, child)| {
                    r.map_err(|e| format!("{}: {e}", crate::actions::action_label(child)))
                })
                .collect();
            report(outcomes)
        }
        AppAction::AddDynamicPartition { asset, set, key } => {
            let graph = graph.ok_or("the asset graph is not loaded")?;
            let node = graph
                .get(&AssetKey::parse(asset))
                .ok_or_else(|| format!("unknown asset {asset}"))?;
            let address = bdag_client::models::RepoAddress {
                location: node.repository.location.name.clone(),
                repository: node.repository.name.clone(),
            };
            client
                .add_dynamic_partition(&address, set, key)
                .await
                .map(|()| format!("added partition {key}"))
                .map_err(failed)
        }
        AppAction::Reexecute { run_id, all_steps } => {
            let strategy = if *all_steps {
                ReexecuteStrategy::AllSteps
            } else {
                ReexecuteStrategy::FromFailure
            };
            client
                .reexecute(run_id, strategy)
                .await
                .map(|id| format!("run {id}"))
                .map_err(failed)
        }
        AppAction::Terminate { run_id } => client
            .terminate(run_id, false)
            .await
            .map(|()| format!("terminating {run_id}"))
            .map_err(failed),
        AppAction::RetryBackfill { id } => client
            .reexecute_backfill(id)
            .await
            .map(|new| format!("backfill {new}"))
            .map_err(failed),
        AppAction::CancelBackfill { id } => client
            .cancel_backfill(id)
            .await
            .map(|()| format!("canceling backfill {id}"))
            .map_err(failed),
        AppAction::SetInstigator {
            name,
            location,
            running,
        } => {
            let instigator =
                crate::actions::find_instigator(instigators, name, location.as_deref())?;
            client
                .set_instigator(instigator, *running)
                .await
                .map(|()| format!("{} {name}", if *running { "started" } else { "stopped" }))
                .map_err(failed)
        }
        AppAction::LaunchJob {
            job,
            location,
            preset,
            config,
        } => {
            let job = crate::actions::find_job(&known.jobs, job, location.as_deref())?;
            client
                .launch_job(job, config.as_deref(), preset.as_deref(), &tags)
                .await
                .map(|run| format!("run {run}"))
                .map_err(failed)
        }
        AppAction::SetSensorCursor {
            name,
            location,
            cursor,
        } => {
            let sensor = crate::actions::find_instigator(instigators, name, location.as_deref())?;
            client
                .set_sensor_cursor(sensor, cursor.as_deref())
                .await
                .map(|()| {
                    if cursor.is_some() {
                        format!("cursor of {name} set")
                    } else {
                        format!("cursor of {name} cleared")
                    }
                })
                .map_err(failed)
        }
        AppAction::ReloadLocation { name } => client
            .reload_location(name)
            .await
            .map(|()| format!("reloading {name}"))
            .map_err(failed),
    }
}

/// The launch dialog's partition data for `keys`.
pub fn partition_spaces(client: &Client, request: u64, keys: Vec<AssetKey>) -> Command<Msg> {
    let client = client.clone();
    Command::replace(CommandKey::new("partition-spaces"), async move {
        on_tokio(async move {
            Some(Msg::PartitionSpaces(
                request,
                tracked(client.partition_spaces(&keys).await),
            ))
        })
        .await
        .flatten()
    })
}

#[cfg(test)]
mod report_tests {
    #[test]
    fn launches_report_each_and_fail_only_when_none_launched() {
        let ok = |s: &str| Ok(s.to_owned());
        let err = |s: &str| Err(s.to_owned());
        assert_eq!(
            super::report(vec![ok("run a"), err("x: boom"), ok("run b")]),
            Ok("run a; failed: x: boom; run b".to_owned())
        );
        assert_eq!(
            super::report(vec![err("x: boom"), err("y: bust")]),
            Err("x: boom; y: bust".to_owned())
        );
    }
}
