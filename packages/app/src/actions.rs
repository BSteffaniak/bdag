//! The write path shared by the UI's keys and the assistant's tools:
//! preview → confirm → execute → toast.
//!
//! [`preview`] validates an [`AppAction`] against what the app knows (env
//! read-only, the asset graph, loaded runs and sensors) and describes it.
//! Every write then waits in a confirm modal; protected envs (prod) need the
//! env name typed. Nothing here talks to the network.

use bdag_assistant_models::AppAction;
use bdag_client::models::{AssetKey, InstigationStatus, Instigator};
use bdag_theme::Tone;
use bmux_tui_runtime::Update;

use crate::field::TextField;
use crate::msg::{Msg, Reply};
use crate::state::{App, Confirm, Modal};

/// What a confirm modal shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    /// Title (`Materialize 3 assets`).
    pub title: String,
    /// Details, one per line.
    pub lines: Vec<String>,
}

/// Find a sensor or schedule by name (and location when ambiguous).
///
/// # Errors
///
/// * A message when nothing or more than one instigator matches
pub fn find_instigator<'a>(
    all: &'a [Instigator],
    name: &str,
    location: Option<&str>,
) -> Result<&'a Instigator, String> {
    let matches: Vec<&Instigator> = all
        .iter()
        .filter(|i| i.name == name && location.is_none_or(|l| i.address.location == l))
        .collect();
    match matches.as_slice() {
        [one] => Ok(one),
        [] => Err(format!("no sensor or schedule named `{name}` is loaded")),
        many => Err(format!(
            "`{name}` exists in {} locations; say which ({})",
            many.len(),
            many.iter()
                .map(|i| i.address.location.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// The job named `name` (in `location`, when given).
///
/// # Errors
///
/// A message when no job, or more than one, matches.
pub fn find_job<'a>(
    all: &'a [bdag_client::models::JobInfo],
    name: &str,
    location: Option<&str>,
) -> Result<&'a bdag_client::models::JobInfo, String> {
    let matches: Vec<_> = all
        .iter()
        .filter(|j| j.name == name && location.is_none_or(|l| j.address.location == l))
        .collect();
    match matches.as_slice() {
        [one] => Ok(one),
        [] => Err(format!("no job named `{name}` is loaded")),
        many => Err(format!(
            "`{name}` exists in {} locations; say which ({})",
            many.len(),
            many.iter()
                .map(|j| j.address.location.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Validate and describe a write.
///
/// # Errors
///
/// * A message explaining why the action cannot run (read-only env,
///   unknown asset, run already finished, …)
#[allow(clippy::too_many_lines)] // one arm per action keeps every check visible
pub fn preview(app: &App, action: &AppAction) -> Result<Preview, String> {
    if app.read_only() {
        return Err(format!(
            "{} is read-only (env.{}.read_only or --read-only)",
            app.env_name, app.env_name
        ));
    }
    let env_line = format!(
        "env: {}{}",
        app.env_name,
        if app.env.protected {
            "  (PROTECTED)"
        } else {
            ""
        }
    );
    match action {
        AppAction::Materialize {
            assets,
            partition,
            tags,
            config,
        } => {
            let graph = app.graph().ok_or("the asset graph is still loading")?;
            if assets.is_empty() {
                return Err("no assets given".to_owned());
            }
            let mut nodes = Vec::new();
            for key in assets {
                let node = graph
                    .get(&AssetKey::parse(key))
                    .ok_or_else(|| format!("unknown asset `{key}`"))?;
                if !node.is_materializable {
                    return Err(format!(
                        "`{key}` is not materializable (observable/external)"
                    ));
                }
                nodes.push(node.clone());
            }
            let groups = bdag_client::asset_job_groups(&nodes).map_err(|e| e.to_string())?;
            let partitioned = nodes.iter().any(|n| n.is_partitioned);
            if partitioned && partition.is_none() {
                return Err(
                    "these assets are partitioned: give one partition, or launch a backfill"
                        .to_owned(),
                );
            }
            let mut lines = vec![env_line];
            match groups.as_slice() {
                [(address, job, _)] => {
                    lines.push(format!("location: {}  job: {job}", address.location));
                }
                many => {
                    lines.push(format!(
                        "{} (one per code location and job):",
                        bdag_client::models::format::plural(many.len(), "run", "runs")
                    ));
                    for (address, job, nodes) in many {
                        lines.push(format!(
                            "  {} · {job}: {}",
                            address.location,
                            bdag_client::models::format::plural(nodes.len(), "asset", "assets")
                        ));
                    }
                }
            }
            if let Some(p) = partition {
                lines.push(format!("partition: {p}"));
            }
            extras(&mut lines, tags, None, config.as_deref());
            lines.extend(assets.iter().take(12).map(|a| format!("  • {a}")));
            if assets.len() > 12 {
                lines.push(format!("  … and {} more", assets.len() - 12));
            }
            Ok(Preview {
                title: format!(
                    "Materialize {}",
                    bdag_client::models::format::plural(assets.len(), "asset", "assets")
                ),
                lines,
            })
        }
        AppAction::Backfill {
            assets,
            partitions,
            ranges,
            tags,
            title,
            config,
        } => {
            let graph = app.graph().ok_or("the asset graph is still loading")?;
            if assets.is_empty() {
                return Err("no assets given".to_owned());
            }
            let mut unpartitioned = 0;
            for key in assets {
                let node = graph
                    .get(&AssetKey::parse(key))
                    .ok_or_else(|| format!("unknown asset `{key}`"))?;
                if !node.is_materializable {
                    return Err(format!(
                        "`{key}` is not materializable (observable/external)"
                    ));
                }
                unpartitioned += usize::from(!node.is_partitioned);
            }
            if unpartitioned == assets.len() {
                return Err(
                    "none of these assets is partitioned; materialize them instead".to_owned(),
                );
            }
            let plural = bdag_client::models::format::plural;
            let what = if !ranges.is_empty() {
                plural(ranges.len(), "range", "ranges")
            } else if partitions.is_empty() {
                "ALL partitions".to_owned()
            } else {
                plural(partitions.len(), "partition", "partitions")
            };
            let mut lines = vec![env_line, format!("partitions: {what}")];
            let shown: Vec<String> = if ranges.is_empty() {
                partitions.clone()
            } else {
                ranges
                    .iter()
                    .map(|r| {
                        if r.start == r.end {
                            r.start.clone()
                        } else {
                            format!("{} … {}", r.start, r.end)
                        }
                    })
                    .collect()
            };
            lines.extend(shown.iter().take(8).map(|p| format!("  {p}")));
            if shown.len() > 8 {
                lines.push(format!("  … and {} more", shown.len() - 8));
            }
            if unpartitioned > 0 {
                lines.push(format!(
                    "{} once (unpartitioned)",
                    plural(unpartitioned, "asset runs", "assets run")
                ));
            }
            extras(&mut lines, tags, title.as_deref(), config.as_deref());
            lines.extend(assets.iter().take(8).map(|a| format!("  • {a}")));
            if assets.len() > 8 {
                lines.push(format!("  … and {} more", assets.len() - 8));
            }
            Ok(Preview {
                title: format!(
                    "Backfill {}",
                    bdag_client::models::format::plural(assets.len(), "asset", "assets")
                ),
                lines,
            })
        }
        AppAction::Batch { title, actions } => {
            if actions.is_empty() {
                return Err("nothing to launch".to_owned());
            }
            let mut lines = vec![env_line.clone()];
            for (i, child) in actions.iter().enumerate() {
                if matches!(child, AppAction::Batch { .. }) {
                    return Err("batches do not nest".to_owned());
                }
                let p = preview(app, child)?;
                lines.push(format!("{}. {}", i + 1, p.title));
                lines.extend(
                    p.lines
                        .into_iter()
                        .filter(|l| *l != env_line)
                        .map(|l| format!("   {l}")),
                );
            }
            Ok(Preview {
                title: title.clone(),
                lines,
            })
        }
        AppAction::AddDynamicPartition { asset, set, key } => {
            let graph = app.graph().ok_or("the asset graph is still loading")?;
            let node = graph
                .get(&AssetKey::parse(asset))
                .ok_or_else(|| format!("unknown asset `{asset}`"))?;
            Ok(Preview {
                title: format!("Add partition {key}"),
                lines: vec![
                    env_line,
                    format!("dynamic partitions: {set}"),
                    format!("location: {}", node.repository.location.name),
                    format!("new key: {key}"),
                ],
            })
        }
        AppAction::Reexecute { run_id, all_steps } => {
            let mut lines = vec![env_line, format!("run: {run_id}")];
            if let Some(run) = known_run(app, run_id) {
                if run.status.is_active() {
                    return Err(format!("run {run_id} is still {}", run.status.label()));
                }
                lines.push(format!("target: {}", run.target()));
            }
            lines.push(if *all_steps {
                "strategy: all steps".to_owned()
            } else {
                "strategy: from failure".to_owned()
            });
            Ok(Preview {
                title: "Re-execute run".to_owned(),
                lines,
            })
        }
        AppAction::Terminate { run_id } => {
            if let Some(run) = known_run(app, run_id)
                && run.status.is_finished()
            {
                return Err(format!(
                    "run {run_id} already finished ({})",
                    run.status.label()
                ));
            }
            Ok(Preview {
                title: "Terminate run".to_owned(),
                lines: vec![env_line, format!("run: {run_id}")],
            })
        }
        AppAction::RetryBackfill { id } => Ok(Preview {
            title: "Re-run failed partitions".to_owned(),
            lines: vec![env_line, format!("backfill: {id}")],
        }),
        AppAction::CancelBackfill { id } => Ok(Preview {
            title: "Cancel backfill".to_owned(),
            lines: vec![env_line, format!("backfill: {id}")],
        }),
        AppAction::SetInstigator {
            name,
            location,
            running,
        } => {
            let all = app
                .automation
                .list
                .data
                .as_deref()
                .ok_or("sensors and schedules are still loading")?;
            let instigator = find_instigator(all, name, location.as_deref())?;
            let now_running = instigator.status == InstigationStatus::Running;
            if now_running == *running {
                return Err(format!(
                    "`{name}` is already {}",
                    if *running { "running" } else { "stopped" }
                ));
            }
            let kind = match instigator.kind {
                bdag_client::models::InstigationType::Schedule => "schedule",
                _ => "sensor",
            };
            Ok(Preview {
                title: format!("{} {kind}", if *running { "Start" } else { "Stop" }),
                lines: vec![
                    env_line,
                    format!("{}  ({})", name, instigator.address.location),
                ],
            })
        }
        AppAction::LaunchJob {
            job,
            location,
            preset,
            config,
        } => {
            let all = app.jobs.data.as_deref().ok_or("jobs are still loading")?;
            let found = find_job(all, job, location.as_deref())?;
            if let Some(p) = preset
                && !found.presets.iter().any(|x| &x.name == p)
            {
                return Err(format!("`{job}` has no preset `{p}`"));
            }
            let mut lines = vec![
                env_line,
                format!("job: {job}  ({})", found.address.location),
            ];
            match (preset, config) {
                (Some(p), _) => lines.push(format!("config: preset {p}")),
                (None, Some(c)) => {
                    lines.push(format!(
                        "config: {}",
                        bdag_client::models::format::plural(c.lines().count(), "line", "lines")
                    ));
                    lines.extend(c.lines().take(8).map(|l| format!("  {l}")));
                }
                (None, None) => lines.push("config: the job's default".to_owned()),
            }
            Ok(Preview {
                title: "Launch job".to_owned(),
                lines,
            })
        }
        AppAction::SetSensorCursor {
            name,
            location,
            cursor,
        } => {
            let all = app
                .automation
                .list
                .data
                .as_deref()
                .ok_or("sensors and schedules are still loading")?;
            let sensor = find_instigator(all, name, location.as_deref())?;
            if sensor.kind == bdag_client::models::InstigationType::Schedule {
                return Err(format!(
                    "`{name}` is a schedule; only sensors have a cursor"
                ));
            }
            let show = |c: Option<&str>| c.map_or_else(|| "(none)".to_owned(), str::to_owned);
            Ok(Preview {
                title: if cursor.is_some() {
                    "Set sensor cursor".to_owned()
                } else {
                    "Clear sensor cursor".to_owned()
                },
                lines: vec![
                    env_line,
                    format!("{name}  ({})", sensor.address.location),
                    format!("from: {}", show(sensor.cursor.as_deref())),
                    format!("to:   {}", show(cursor.as_deref())),
                ],
            })
        }
        AppAction::ReloadLocation { name } => Ok(Preview {
            title: "Reload code location".to_owned(),
            lines: vec![
                env_line,
                format!("location: {name}"),
                "In-flight backfills in this location may be interrupted.".to_owned(),
            ],
        }),
    }
}

fn known_run<'a>(app: &'a App, run_id: &str) -> Option<&'a bdag_client::models::RunSummary> {
    app.runs
        .list
        .data
        .as_ref()
        .and_then(|runs| runs.iter().find(|r| r.run_id == run_id))
        .or_else(|| {
            app.runs
                .page
                .as_ref()
                .and_then(|p| p.detail.data.as_ref())
                .map(|d| &d.summary)
                .filter(|s| s.run_id == run_id)
        })
}

impl App {
    /// Preview an action and open its confirm modal (or explain why not).
    pub fn request_action(&mut self, action: AppAction, reply: Option<Reply>) -> Update<Msg> {
        // The assistant's launches arriving together share one confirmation.
        let joinable = matches!(
            &self.modal,
            Some(Modal::Confirm(open))
                if !open.replies.is_empty() && !open.busy && launches(&open.action)
        );
        if joinable
            && launches(&action)
            && let Some(reply) = reply
        {
            return self.merge_launch(action, reply);
        }
        let refusal = match preview(self, &action) {
            Ok(_) if self.modal.is_some() => Some("another dialog is open; try again".to_owned()),
            Ok(preview) => {
                let typed = self
                    .env
                    .protected
                    .then(|| TextField::new(format!("type {} to confirm", self.env_name)));
                self.modal = Some(Modal::Confirm(Confirm {
                    action,
                    title: preview.title,
                    lines: preview.lines,
                    typed,
                    replies: reply.into_iter().collect(),
                    busy: false,
                }));
                return Update::redraw();
            }
            Err(reason) => Some(reason),
        };
        if let Some(reason) = refusal {
            if let Some(reply) = reply {
                let _ = reply.send(Err(reason));
            } else {
                self.toast(Tone::Warning, reason);
            }
        }
        Update::redraw()
    }

    /// Add an assistant launch to the open confirmation of its others: one
    /// batch, one answer to every call.
    fn merge_launch(&mut self, action: AppAction, reply: Reply) -> Update<Msg> {
        let Some(Modal::Confirm(open)) = &self.modal else {
            return Update::none();
        };
        let mut actions = flatten(open.action.clone());
        actions.extend(flatten(action));
        let merged = AppAction::Batch {
            title: format!(
                "Launch {} together",
                bdag_client::models::format::plural(actions.len(), "request", "requests")
            ),
            actions,
        };
        match preview(self, &merged) {
            Ok(p) => {
                if let Some(Modal::Confirm(open)) = self.modal.as_mut() {
                    open.action = merged;
                    open.title = p.title;
                    open.lines = p.lines;
                    open.replies.push(reply);
                }
            }
            Err(reason) => {
                let _ = reply.send(Err(reason));
            }
        }
        Update::redraw()
    }

    /// The confirm modal's "yes": run the action if the typed name matches.
    pub fn confirm_action(&mut self) -> Update<Msg> {
        let env_name = self.env_name.clone();
        let Some(Modal::Confirm(confirm)) = self.modal.as_mut() else {
            return Update::none();
        };
        if confirm.busy {
            return Update::none();
        }
        if let Some(typed) = &confirm.typed
            && typed.value().trim() != env_name
        {
            self.toast(Tone::Warning, format!("type `{env_name}` to confirm"));
            return Update::redraw();
        }
        let Some(client) = self.client.clone() else {
            return Update::none();
        };
        let Some(Modal::Confirm(confirm)) = self.modal.take() else {
            return Update::none();
        };
        self.toast(Tone::Info, format!("{}…", confirm.title));
        let known = crate::tasks::Known {
            instigators: self.automation.list.data.clone().unwrap_or_default(),
            jobs: self.jobs.data.clone().unwrap_or_default(),
        };
        Update::redraw().with_command(crate::tasks::execute(
            &client,
            self.graph().cloned(),
            known,
            confirm.action,
            confirm.replies,
        ))
    }

    /// The confirm modal's "no" (back to the launch dialog it came from).
    pub fn cancel_action(&mut self) -> Update<Msg> {
        if let Some(Modal::Confirm(confirm)) = self.modal.take() {
            self.note_activity(format!("declined: {}", action_label(&confirm.action)));
            for reply in confirm.replies {
                let _ = reply.send(Err("the user declined".to_owned()));
            }
        }
        self.restore_launch();
        Update::redraw()
    }

    /// A write finished.
    pub fn action_done(
        &mut self,
        action: &AppAction,
        result: &Result<String, String>,
        replies: Vec<Reply>,
    ) -> Update<Msg> {
        match result {
            Ok(message) if message.contains("failed: ") => {
                self.toast(Tone::Warning, capitalize(message));
            }
            Ok(message) => self.toast(Tone::Success, capitalize(message)),
            Err(e) => self.toast(Tone::Error, format!("Failed: {e}")),
        }
        self.note_activity(match result {
            Ok(message) => format!("{} → {message}", action_label(action)),
            Err(e) => format!("{} failed: {e}", action_label(action)),
        });
        for reply in replies {
            let _ = reply.send(
                result
                    .as_ref()
                    .map(|m| serde_json::json!({ "ok": true, "result": m }))
                    .map_err(Clone::clone),
            );
        }
        // A new dynamic key: back to the launch dialog, reloaded with it.
        if matches!(action, AppAction::AddDynamicPartition { .. }) {
            return if result.is_ok() {
                self.reload_launch()
            } else {
                self.restore_launch();
                Update::redraw()
            };
        }
        if matches!(
            action,
            AppAction::Materialize { .. } | AppAction::Backfill { .. } | AppAction::Batch { .. }
        ) {
            if result.is_ok() {
                self.launch_stash = None;
            } else {
                // Failed: back to the dialog to adjust and retry.
                self.restore_launch();
            }
        }
        // Refresh what the write affects; jump to a launched run.
        // Every launched run is followed (announced when it finishes); one
        // launch opens its run or backfill.
        let mut update = Update::redraw();
        if let Ok(message) = result {
            let parts: Vec<&str> = message.split("; ").collect();
            for part in &parts {
                if let Some(run_id) = part.strip_prefix("run ") {
                    self.watched.insert(run_id.to_owned(), true);
                }
            }
            if let [one] = parts.as_slice()
                && self.modal.is_none()
            {
                if let Some(id) = one.strip_prefix("backfill ") {
                    update =
                        update.merge(self.open_target(bdag_assistant_models::Target::Backfill {
                            id: id.to_owned(),
                        }));
                } else if let Some(run_id) = one.strip_prefix("run ") {
                    update = update.merge(self.open_target(bdag_assistant_models::Target::Run {
                        run_id: run_id.to_owned(),
                    }));
                }
            }
        }
        update = update.merge(match action {
            AppAction::SetInstigator { .. } | AppAction::SetSensorCursor { .. } => {
                self.reload_instigators()
            }
            AppAction::Backfill { .. }
            | AppAction::Batch { .. }
            | AppAction::RetryBackfill { .. }
            | AppAction::CancelBackfill { .. } => self.reload_backfills(),
            AppAction::ReloadLocation { .. } => self.reload_locations(),
            _ => self.reload_runs(),
        });
        update
    }
}

impl App {
    /// A watched run's latest status: announce it when it finishes after
    /// having been seen active (a toast, and a desktop notification when
    /// the terminal is in the background).
    pub fn observe_run(&mut self, run: &bdag_client::models::RunSummary) -> Update<Msg> {
        let Some(seen_active) = self.watched.get_mut(&run.run_id) else {
            return Update::none();
        };
        if run.status.is_active() {
            *seen_active = true;
            return Update::none();
        }
        let announce = *seen_active && run.status.is_finished();
        self.watched.remove(&run.run_id);
        if !announce {
            return Update::none();
        }
        let tone = match run.status {
            bdag_client::models::RunStatus::Success => Tone::Success,
            bdag_client::models::RunStatus::Failure => Tone::Error,
            _ => Tone::Warning,
        };
        let took = run
            .duration(bdag_client::models::format::now())
            .map_or_default(|d| format!(" · {}", bdag_client::models::format::duration(d)));
        let text = format!(
            "Run {} {} · {}{took}",
            &run.run_id[..8.min(run.run_id.len())],
            run.status.label(),
            run.target()
        );
        self.toast(tone, text.clone());
        if self.terminal_focused || !self.config.ui.notify {
            return Update::redraw();
        }
        Update::redraw().with_command(bmux_tui_runtime::Command::concurrent(async move {
            crate::outside::notify(&format!("bdag: {text}"));
            None
        }))
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

/// Preview lines for a launch's title, tags and run config.
fn extras(
    lines: &mut Vec<String>,
    tags: &std::collections::BTreeMap<String, String>,
    title: Option<&str>,
    config: Option<&str>,
) {
    if let Some(title) = title {
        lines.push(format!("title: {title}"));
    }
    if !tags.is_empty() {
        let tags: Vec<String> = tags.iter().map(|(k, v)| format!("{k}={v}")).collect();
        lines.push(format!("tags: {}", tags.join(", ")));
    }
    if let Some(config) = config {
        lines.push(format!(
            "config: {}",
            bdag_client::models::format::plural(config.lines().count(), "line", "lines")
        ));
    }
}

/// Recent things done, kept for the assistant.
const ACTIVITY: usize = 10;

impl App {
    /// Remember something the user did (for the assistant's context).
    pub fn note_activity(&mut self, text: String) {
        self.activity
            .push_front((bdag_client::models::format::now(), text));
        self.activity.truncate(ACTIVITY);
    }
}

/// Whether an action launches runs (and so may join others in a batch).
const fn launches(action: &AppAction) -> bool {
    matches!(
        action,
        AppAction::Materialize { .. } | AppAction::Backfill { .. } | AppAction::Batch { .. }
    )
}

/// A batch's launches, or the one launch.
fn flatten(action: AppAction) -> Vec<AppAction> {
    match action {
        AppAction::Batch { actions, .. } => actions,
        other => vec![other],
    }
}

/// A short description of a write (`Materialize 3 assets at 2026-11-05`).
#[must_use]
pub fn action_label(action: &AppAction) -> String {
    let plural = bdag_client::models::format::plural;
    let assets = |a: &[String]| match a {
        [one] => one.clone(),
        many => plural(many.len(), "asset", "assets"),
    };
    match action {
        AppAction::Materialize {
            assets: a,
            partition,
            ..
        } => format!(
            "Materialize {}{}",
            assets(a),
            partition.as_ref().map_or_default(|p| format!(" at {p}"))
        ),
        AppAction::Backfill {
            assets: a,
            partitions,
            ranges,
            ..
        } => format!(
            "Backfill {} ({})",
            assets(a),
            if !ranges.is_empty() {
                plural(ranges.len(), "range", "ranges")
            } else if partitions.is_empty() {
                "all partitions".to_owned()
            } else {
                plural(partitions.len(), "partition", "partitions")
            }
        ),
        AppAction::Batch { title, .. } => title.clone(),
        AppAction::AddDynamicPartition { set, key, .. } => format!("Add partition {key} to {set}"),
        AppAction::Reexecute { run_id, all_steps } => format!(
            "Re-execute run {run_id}{}",
            if *all_steps { " (all steps)" } else { "" }
        ),
        AppAction::Terminate { run_id } => format!("Terminate run {run_id}"),
        AppAction::RetryBackfill { id } => format!("Retry backfill {id}"),
        AppAction::CancelBackfill { id } => format!("Cancel backfill {id}"),
        AppAction::SetInstigator { name, running, .. } => {
            format!("{} {name}", if *running { "Start" } else { "Stop" })
        }
        AppAction::ReloadLocation { name } => format!("Reload location {name}"),
        AppAction::LaunchJob { job, .. } => format!("Launch job {job}"),
        AppAction::SetSensorCursor { name, cursor, .. } => match cursor {
            Some(_) => format!("Set the cursor of {name}"),
            None => format!("Clear the cursor of {name}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capitalizes() {
        assert_eq!(capitalize("run abc"), "Run abc");
        assert_eq!(capitalize(""), "");
    }
}
