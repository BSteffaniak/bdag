//! Input handling and message application.

use bdag_assistant_models::{AppAction, Screen, Target};
use bdag_client::models::RunStatus;
use bdag_client::models::partition_pick::Preset;
use bdag_graph::{AssetGraph, fuzzy_score};
use bdag_theme::{Theme, Tone};
use bmux_tui::event::{Event, MouseButton, MouseEventKind};
use bmux_tui_runtime::Update;

use crate::keymap::Action;
use crate::msg::Msg;
use crate::state::{App, AssetTab, Focus, Modal, PaletteItem, PaletteTarget, RunPane};
use crate::view;

/// Ticks per second (the ticker runs every 125 ms).
pub const TICKS_PER_SEC: u64 = 8;

/// Move a plain cursor within `len`.
pub fn step_cursor(cursor: &mut usize, delta: isize, len: usize) {
    if len == 0 {
        *cursor = 0;
        return;
    }
    let max = isize::try_from(len - 1).unwrap_or(isize::MAX);
    let next = isize::try_from(*cursor).unwrap_or(0).saturating_add(delta);
    *cursor = usize::try_from(next.clamp(0, max)).unwrap_or(0);
}

impl App {
    /// The instance overview: daemons, the run queue, concurrency pools.
    pub(crate) fn show_instance(&mut self) -> Update<Msg> {
        use bdag_client::models::format::{ago, now};
        let Some(i) = self.instance.data.clone() else {
            return Update::none();
        };
        let now = now();
        let mut lines = vec!["Daemons".to_owned()];
        for d in &i.daemons {
            let state = match (d.healthy, d.required) {
                (Some(true), _) => "✓ healthy",
                (Some(false), true) => "✗ not running",
                (Some(false), false) => "· off (not required)",
                (None, _) => "? unknown",
            };
            let beat = d
                .last_heartbeat_time
                .map_or_default(|t| format!("  heartbeat {}", ago(t, now)));
            lines.push(format!("  {:<28} {state}{beat}", d.daemon_type));
            if let Some(e) = &d.error {
                lines.push(format!("    {}", e.lines().next().unwrap_or_default()));
            }
        }
        lines.push(String::new());
        lines.push("Run queue".to_owned());
        if i.run_queuing_supported {
            let limit = i
                .run_queue_config
                .as_ref()
                .map(|c| c.max_concurrent_runs)
                .map_or_else(
                    || "?".to_owned(),
                    |m| {
                        if m < 0 {
                            "no limit".to_owned()
                        } else {
                            m.to_string()
                        }
                    },
                );
            lines.push(format!(
                "  {} running (limit {limit}), {} queued",
                i.in_progress, i.queued
            ));
            if let Some(yaml) = i
                .run_queue_config
                .as_ref()
                .and_then(|c| c.tag_concurrency_limits_yaml.as_deref())
                .filter(|y| !y.trim().is_empty())
            {
                lines.push("  tag limits:".to_owned());
                lines.extend(yaml.lines().map(|l| format!("    {l}")));
            }
        } else {
            lines.push(format!("  not queued · {} running", i.in_progress));
        }
        if i.auto_materialize_paused {
            lines.push("  declarative automation is paused".to_owned());
        }
        if i.supports_concurrency_limits {
            lines.push(String::new());
            lines.push("Concurrency pools".to_owned());
            if i.concurrency_limits.is_empty() {
                lines.push("  none".to_owned());
            }
            for p in &i.concurrency_limits {
                let limit = p.limit.unwrap_or(p.slot_count);
                lines.push(format!(
                    "  {:<28} {}/{limit} in use, {} waiting",
                    p.concurrency_key, p.active_slot_count, p.pending_step_count
                ));
            }
        }
        self.modal = Some(crate::state::Modal::Text {
            title: format!("Instance · {}", self.env_name),
            lines,
            scroll: 0,
        });
        Update::redraw()
    }

    /// The config files changed: apply what can change while running (key
    /// bindings, UI settings, environments, assistant notes).
    pub fn config_reloaded(&mut self, result: Result<bdag_config::Loaded, String>) -> Update<Msg> {
        let loaded = match result {
            Ok(loaded) => loaded,
            Err(e) => {
                self.toast(Tone::Error, format!("Config not reloaded: {e}"));
                return Update::redraw();
            }
        };
        let config = loaded.config;
        let mut notes = Vec::new();
        match crate::keymap::Keymap::new(&config.keys) {
            Ok(keymap) => self.keymap = keymap,
            Err(e) => notes.push(format!("key bindings: {e}")),
        }
        if config.ui != self.config.ui {
            let depth = self.output.depth;
            self.output = crate::output::Output::detect(&config.ui);
            // The encoder's color depth is fixed for the session.
            self.output.depth = if config.ui.color == bdag_config::ColorMode::None {
                bmux_tui::capabilities::TerminalColorDepth::Monochrome
            } else {
                depth
            };
        }
        let mut update = Update::redraw();
        match config.env.get(&self.env_name) {
            Some(profile) if *profile != self.env => {
                let read_only = self.env.read_only;
                let mut profile = profile.clone();
                profile.read_only |= read_only;
                match bdag_client::Client::for_env(&profile) {
                    Ok(client) => {
                        self.client = Some(client);
                        self.env = profile;
                        update = update.merge(self.reload_current());
                    }
                    Err(e) => notes.push(format!("{}: {e}", self.env_name)),
                }
            }
            Some(_) => {}
            None => notes.push(format!("{} is no longer configured", self.env_name)),
        }
        let filters_changed = config.filters != self.config.filters;
        self.config = config;
        if filters_changed {
            // Declared filters changed: references, the helper, the tools.
            self.assistant_filters_changed();
            self.refresh_filter_help();
            let _ = self.recompute_assets();
        }
        for warning in loaded.warnings {
            notes.push(warning);
        }
        if notes.is_empty() {
            self.toast(Tone::Success, "Config reloaded");
        } else {
            self.toast(
                Tone::Warning,
                format!("Config reloaded · {}", notes.join(" · ")),
            );
        }
        update
    }
}

/// Whether a polled result changes nothing on screen: the same data, or the
/// same error again (no new toast). Marks the load finished either way.
fn unchanged<T: PartialEq>(
    loadable: &mut crate::state::Loadable<T>,
    result: &Result<T, String>,
) -> bool {
    let same = match result {
        Ok(new) => loadable.error.is_none() && loadable.data.as_ref() == Some(new),
        Err(e) => loadable.error.as_deref() == Some(e.as_str()),
    };
    if same {
        loadable.loading = false;
        if result.is_ok() {
            loadable.fetched = Some(std::time::Instant::now());
        }
    }
    same
}

impl App {
    /// Handle a runtime message.
    #[allow(clippy::too_many_lines)] // one match over every message kind
    pub fn on_message(&mut self, msg: Msg) -> Update<Msg> {
        match msg {
            Msg::Start => {
                let watch = self.config_source.clone().map(crate::tasks::watch_config);
                let update = self.start();
                match watch {
                    Some(watch) => update.with_subscription(watch),
                    None => update,
                }
            }
            Msg::ConfigReloaded(result) => self.config_reloaded(result),
            Msg::Appearance => self.appearance_changed(),
            Msg::Tick => self.on_tick(),
            Msg::InputError(_) => Update::none(),
            Msg::Version(result) => {
                if let Err(e) = &result
                    && self.offline.is_none()
                {
                    self.toast(Tone::Error, format!("Cannot reach {}: {e}", self.env_name));
                }
                self.version.finish(result);
                Update::redraw()
            }
            Msg::Locations(result) if unchanged(&mut self.locations, &result) => Update::none(),
            Msg::Jobs(result) if unchanged(&mut self.jobs, &result) => Update::none(),
            Msg::Jobs(result) => {
                // Errors just leave jobs out of the palette.
                if result.is_ok() {
                    self.jobs.finish(result);
                } else {
                    self.jobs.loading = false;
                }
                Update::redraw()
            }
            Msg::Instance(result) if unchanged(&mut self.instance, &result) => Update::none(),
            Msg::Instance(result) => {
                // Errors (an older server, no permission) just leave it out.
                if result.is_ok() {
                    self.instance.finish(result);
                } else {
                    self.instance.loading = false;
                }
                Update::redraw()
            }
            Msg::Locations(result) => {
                let deployed = self.deployed_locations(&result);
                self.locations.finish(result);
                if deployed.is_empty() || self.graph.loading {
                    return Update::redraw();
                }
                self.toast(
                    Tone::Info,
                    format!("{} changed: reloading the assets", deployed.join(", ")),
                );
                self.reload_graph().merge(Update::redraw())
            }
            Msg::GraphLayout(visible, layout) => self.graph_layout_done(visible, layout),
            Msg::RunLiveEnded(run_id) => {
                if let Some(page) = self.runs.page.as_mut()
                    && page.run_id == run_id
                {
                    page.live = false;
                    page.logs_loading = false;
                }
                Update::redraw()
            }
            Msg::LocationChanged(event) => {
                let tone = if event.kind.contains("ERROR") {
                    Tone::Error
                } else {
                    Tone::Info
                };
                let what = if event.message.is_empty() {
                    event.kind.to_lowercase().replace('_', " ")
                } else {
                    event.message.clone()
                };
                self.toast(tone, format!("{}: {what}", event.location));
                let mut update = self.reload_locations();
                if event.kind == "LOCATION_UPDATED" {
                    update = update.merge(self.reload_graph());
                }
                update
            }
            Msg::LocationsLiveEnded => Update::none(),
            Msg::Graph(result) => {
                match result {
                    Ok(nodes) => self.replace_graph(AssetGraph::new(nodes)),
                    Err(e) => {
                        self.toast(Tone::Error, format!("Asset graph: {e}"));
                        self.graph.finish(Err(e));
                    }
                }
                let mut update = self.recompute_assets();
                if let Some(target @ Target::Asset { .. }) = self.pending_open.take() {
                    update = update.merge(self.go(target));
                }
                update
            }
            Msg::Schemas(result) => {
                self.schemas_loading = false;
                let schemas = result.unwrap_or_else(|e| {
                    self.toast(Tone::Error, format!("Table schemas: {e}"));
                    std::collections::BTreeMap::new()
                });
                self.schemas = Some(std::sync::Arc::new(schemas));
                let update = self.recompute_assets();
                if self.filter_help_open() {
                    self.refresh_filter_help();
                }
                update
            }
            Msg::Latest(keys, result) => {
                self.latest_loading = false;
                match result {
                    Ok(infos) => {
                        for info in infos {
                            self.latest.insert(info.asset_key.clone(), info);
                        }
                        if crate::nav_needs_status(self) {
                            let _ = self.recompute_assets();
                        }
                    }
                    Err(e) => {
                        for key in keys {
                            self.latest_requested.remove(&key);
                        }
                        log::warn!("latest status: {e}");
                    }
                }
                Update::redraw()
            }
            Msg::AssetDetail(key, result) => {
                if self.assets.detail_key.as_ref() == Some(&key) {
                    if let Err(e) = &result {
                        log::warn!("asset detail {key}: {e}");
                    }
                    self.assets.detail.finish(result);
                }
                Update::redraw()
            }
            Msg::AssetRuns(key, result) => {
                if self.assets.detail_key.as_ref() == Some(&key) {
                    self.assets.asset_runs.finish(result);
                    let len = self.assets.asset_runs.data.as_ref().map_or(0, Vec::len);
                    self.assets.asset_runs_cursor =
                        self.assets.asset_runs_cursor.min(len.saturating_sub(1));
                }
                Update::redraw()
            }
            Msg::ConditionEvaluations(key, result) => {
                if self.assets.detail_key.as_ref() == Some(&key) {
                    self.assets.evaluations.finish(result);
                }
                Update::redraw()
            }
            Msg::AssetPartitions(key, result) => {
                if self.assets.detail_key.as_ref() == Some(&key) {
                    self.assets.partitions.finish(result);
                    let len = self.assets.partitions.data.as_ref().map_or(0, Vec::len);
                    self.assets.partition_cursor =
                        self.assets.partition_cursor.min(len.saturating_sub(1));
                }
                Update::redraw()
            }
            Msg::Runs(result) if unchanged(&mut self.runs.list, &result) => Update::none(),
            Msg::Runs(result) => {
                if let Err(e) = &result {
                    self.toast(Tone::Error, format!("Runs: {e}"));
                }
                let keep = self.selected_run().map(|r| r.run_id.clone());
                self.runs.list.finish(result);
                if let Some(keep) = keep {
                    let visible = self.visible_runs();
                    if let Some(runs) = &self.runs.list.data
                        && let Some(pos) = visible.iter().position(|i| runs[*i].run_id == keep)
                    {
                        self.runs.rows.selected = pos;
                    }
                }
                let len = self.visible_runs().len();
                self.runs.rows.clamp(len, self.viewport_rows);
                let watched: Vec<_> = self
                    .runs
                    .list
                    .data
                    .iter()
                    .flatten()
                    .filter(|r| self.watched.contains_key(&r.run_id))
                    .cloned()
                    .collect();
                let mut update = Update::none();
                for run in &watched {
                    update = update.merge(self.observe_run(run));
                }
                if let Some(target @ Target::Run { .. }) = self.pending_open.take() {
                    return update.merge(self.go(target));
                }
                update.merge(self.after_run_selection())
            }
            Msg::RunDetail(run_id, result) => {
                let announce = result.as_ref().map_or_else(
                    |_| Update::none(),
                    |detail| self.observe_run(&detail.summary),
                );
                let mut failed_first = None;
                if let Some(page) = self.runs.page.as_mut()
                    && page.run_id == run_id
                {
                    let first = page.detail.data.is_none();
                    if first && let Err(e) = &result {
                        failed_first = Some(format!("Run {run_id}: {e}"));
                    }
                    page.detail.finish(result.clone());
                    if first && page.status().is_some_and(RunStatus::is_finished) {
                        page.follow = false;
                        // Start at the first failure, if any.
                        let filtered = page.filtered();
                        if let Some(pos) =
                            filtered.iter().position(|i| page.events[*i].is_failure())
                        {
                            page.log_cursor = pos;
                        }
                    }
                }
                if let Some(message) = failed_first {
                    self.toast(Tone::Error, message);
                }
                if let Some((id, preview)) = self.runs.preview.as_mut()
                    && *id == run_id
                {
                    preview.finish(result);
                }
                announce.merge(Update::redraw())
            }
            Msg::PreviousRun(run_id, result) => self.show_comparison(&run_id, result),
            Msg::PartitionSpaces(request, result) => self.partition_spaces_loaded(request, result),
            Msg::RunLogs(run_id, _)
                if self.runs.page.as_ref().is_none_or(|p| p.run_id != run_id) =>
            {
                // A page that is no longer open: stop its live stream.
                Update::none().cancel_subscription(bmux_tui_runtime::SubscriptionKey::new(
                    crate::tasks::RUN_LOGS_LIVE,
                ))
            }
            Msg::RunLogs(run_id, result) => {
                let mut more = false;
                if let Some(page) = self.runs.page.as_mut()
                    && page.run_id == run_id
                {
                    page.logs_loading = false;
                    match result {
                        Ok(logs) => {
                            page.events.extend(logs.events);
                            page.cursor = Some(logs.cursor);
                            page.has_more = logs.has_more;
                            page.logs_error = None;
                            more = logs.has_more;
                            if page.follow {
                                page.log_cursor = page.filtered().len().saturating_sub(1);
                            } else if page.status().is_some_and(RunStatus::is_finished)
                                && page.log_cursor == 0
                            {
                                let filtered = page.filtered();
                                if let Some(pos) =
                                    filtered.iter().position(|i| page.events[*i].is_failure())
                                {
                                    page.log_cursor = pos;
                                }
                            }
                        }
                        Err(e) => page.logs_error = Some(e),
                    }
                }
                // Caught up on an active run: stream the rest live.
                if !more
                    && let Some(client) = self.client.clone().filter(bdag_client::Client::has_live)
                    && let Some(page) = self.runs.page.as_mut()
                    && page.run_id == run_id
                    && !page.live
                    && page.logs_error.is_none()
                    && page.status().is_none_or(RunStatus::is_active)
                {
                    page.live = true;
                    let cursor = page.cursor.clone();
                    return Update::redraw()
                        .with_subscription(crate::tasks::run_logs_live(&client, run_id, cursor));
                }
                if more {
                    return self.poll_run_logs();
                }
                Update::redraw()
            }
            Msg::Compute(run_id, step, result) => {
                if let Some(page) = self.runs.page.as_mut()
                    && page.run_id == run_id
                    && let Some((s, compute)) = page.compute.as_mut()
                    && *s == step
                {
                    compute.finish(result);
                }
                Update::redraw()
            }
            Msg::Instigators(result)
                if self.pending_open.is_none() && unchanged(&mut self.automation.list, &result) =>
            {
                Update::none()
            }
            Msg::Instigators(result) => {
                if let Err(e) = &result {
                    self.toast(Tone::Error, format!("Automation: {e}"));
                }
                self.automation.list.finish(result);
                let len = self.visible_instigators().len();
                self.automation.rows.clamp(len, self.viewport_rows);
                if let Some(target @ Target::Instigator { .. }) = self.pending_open.take() {
                    return self.go(target);
                }
                if self.tab == Screen::Automation {
                    return self.after_instigator_selection();
                }
                Update::redraw()
            }
            Msg::Ticks(key, result) => {
                self.automation.ticks.entry(key).or_default().finish(result);
                Update::redraw()
            }
            Msg::Backfills(result)
                if self.pending_open.is_none() && unchanged(&mut self.backfills.list, &result) =>
            {
                Update::none()
            }
            Msg::Backfills(result) => {
                if let Err(e) = &result {
                    self.toast(Tone::Error, format!("Backfills: {e}"));
                }
                self.backfills.list.finish(result);
                let len = self.backfills.list.data.as_ref().map_or(0, Vec::len);
                self.backfills.rows.clamp(len, self.viewport_rows);
                if let Some(target @ Target::Backfill { .. }) = self.pending_open.take() {
                    return self.go(target);
                }
                Update::redraw()
            }
            Msg::ActionDone {
                action,
                result,
                replies,
            } => self.action_done(&action, &result, replies),
            Msg::Assistant(event) => self.on_assistant_event(event),
            #[cfg(feature = "assistant")]
            Msg::AssistantAttached(result) => self.assistant_attached(result),
        }
    }

    /// Advance animations and periodic refreshes.
    /// Use a new asset graph. Graph indices (the layout, the selection, the
    /// range anchor) refer to the old one, so when its assets changed the
    /// layout is dropped (the camera stays) and the selection follows its
    /// keys.
    fn replace_graph(&mut self, graph: AssetGraph) {
        if let Some(old) = self.graph.data.clone() {
            let same = old.nodes().len() == graph.nodes().len()
                && old
                    .nodes()
                    .iter()
                    .zip(graph.nodes())
                    .all(|(a, b)| a.asset_key == b.asset_key);
            if !same {
                let remap = |i: usize| old.nodes().get(i).and_then(|n| graph.index(&n.asset_key));
                self.assets.marked = self
                    .assets
                    .marked
                    .iter()
                    .filter_map(|i| remap(*i))
                    .collect();
                self.assets.anchor = self.assets.anchor.and_then(remap);
                self.assets.list_drag = None;
                self.assets.graph.forget_layout();
            }
        }
        // Schemas are fetched again when a filter next needs them.
        self.schemas = None;
        self.graph.finish(Ok(std::sync::Arc::new(graph)));
    }

    /// Code locations whose code changed since the last poll (a new version
    /// key or load time, or a location added or removed), when the asset
    /// graph was already loaded from the old ones.
    fn deployed_locations(
        &self,
        result: &Result<Vec<bdag_client::models::LocationStatus>, String>,
    ) -> Vec<String> {
        let (Some(old), Ok(new)) = (&self.locations.data, result) else {
            return Vec::new();
        };
        if self.graph.data.is_none() {
            return Vec::new();
        }
        let version =
            |l: &bdag_client::models::LocationStatus| (l.version_key.clone(), l.updated.to_bits());
        let before: std::collections::BTreeMap<&str, _> =
            old.iter().map(|l| (l.name.as_str(), version(l))).collect();
        let after: std::collections::BTreeMap<&str, _> = new
            .iter()
            .filter(|l| !l.loading)
            .map(|l| (l.name.as_str(), version(l)))
            .collect();
        let mut changed: Vec<String> = after
            .iter()
            .filter(|(name, v)| before.get(*name) != Some(*v))
            .map(|(name, _)| (*name).to_owned())
            .collect();
        changed.extend(
            before
                .keys()
                .filter(|name| !new.iter().any(|l| l.name == **name))
                .map(|name| (*name).to_owned()),
        );
        changed
    }

    pub fn on_tick(&mut self) -> Update<Msg> {
        self.tick += 1;
        self.since_refresh += 1;
        self.since_log_poll += 1;
        let before = self.toasts.len();
        let tick = self.tick;
        self.toasts.retain(|t| t.expires_at > tick);
        let pulsing = tick.is_multiple_of(2) && self.graph_pulsing();
        // Save where things are now and then, so a closed terminal keeps it.
        if tick.is_multiple_of(5 * TICKS_PER_SEC) {
            self.save_session_if_changed();
        }
        let mut update =
            if before != self.toasts.len() || self.busy() || self.assistant.busy() || pulsing {
                Update::redraw()
            } else {
                Update::none()
            };
        // Unreachable: one banner, retries with backoff, no other polling.
        let health = self
            .client
            .as_ref()
            .map_or_default(bdag_client::Client::health);
        if health.down_since.is_some() {
            let backoff = 1u64 << health.failures.clamp(1, 6);
            let due = *self
                .offline
                .get_or_insert(self.tick + backoff * TICKS_PER_SEC);
            if self.tick >= due {
                self.offline = Some(self.tick + backoff * TICKS_PER_SEC);
                update = update.merge(self.retry_connection());
            }
            return update.merge(Update::redraw());
        }
        if self.offline.take().is_some() {
            self.toast(Tone::Success, format!("Reconnected to {}", self.env_name));
            self.since_refresh = 0;
            return update
                .merge(self.reload_current())
                .merge(self.reload_runs())
                .merge(self.reload_locations());
        }
        // In the background: keep animations, skip polling.
        if !self.terminal_focused {
            return update;
        }
        update = update.merge(self.graph_tick());
        if self.since_log_poll >= self.config.ui.log_poll_secs.max(1) * TICKS_PER_SEC {
            self.since_log_poll = 0;
            update = update.merge(self.poll_run_logs());
        }
        if self.since_refresh >= self.config.ui.refresh_secs.max(5) * TICKS_PER_SEC {
            self.since_refresh = 0;
            if self.modal.is_none() {
                // Code locations too: a changed version (a deploy) reloads
                // the asset graph (see `Msg::Locations`).
                update = update
                    .merge(self.reload_current())
                    .merge(self.reload_locations());
                if self.tab != Screen::Runs {
                    // The header's active-run count stays fresh everywhere.
                    update = update.merge(self.reload_runs());
                }
            }
        }
        update
    }

    /// Probe the server while it is unreachable.
    fn retry_connection(&self) -> Update<Msg> {
        self.with_client(crate::tasks::version)
    }

    /// Seconds until the next reconnection attempt, while unreachable.
    #[must_use]
    pub fn retry_in(&self) -> Option<u64> {
        self.offline
            .map(|due| due.saturating_sub(self.tick).div_ceil(TICKS_PER_SEC))
    }

    /// Handle a terminal event. Returns `None` to quit.
    pub fn on_event(&mut self, event: &Event) -> Option<Update<Msg>> {
        match event {
            Event::Key(key) => self.on_key(*key),
            Event::Paste(text) => Some(self.on_paste(text)),
            // A right click opens a context menu (again, at a new spot).
            Event::Mouse(mouse)
                if mouse.kind == MouseEventKind::Down(MouseButton::Right)
                    && matches!(self.modal, None | Some(Modal::Context(_))) =>
            {
                Some(self.open_context_menu(mouse.position.x, mouse.position.y))
            }
            Event::Mouse(mouse) => {
                if let Some(update) = self.filter_help_mouse(mouse) {
                    return Some(update);
                }
                let blur = self.blur_filter(mouse);
                let (mut update, consumed) = self.on_pane_mouse(mouse);
                if !consumed {
                    let inside = self
                        .on_graph_mouse(mouse)
                        .unwrap_or_else(|| self.on_mouse(mouse));
                    update = update.merge(inside);
                }
                Some(update.merge(blur))
            }
            Event::Resize(_) => Some(Update::redraw()),
            Event::Focus(bmux_tui::event::FocusEvent::Lost) => {
                self.terminal_focused = false;
                Some(Update::none())
            }
            Event::Focus(bmux_tui::event::FocusEvent::Gained) => {
                self.terminal_focused = true;
                // Catch up on what changed while away.
                self.since_refresh = 0;
                Some(self.reload_current().merge(Update::redraw()))
            }
            _ => Some(Update::none()),
        }
    }

    fn on_paste(&mut self, text: &str) -> Update<Msg> {
        let text = text.trim();
        // A pasted Dagster link anywhere opens it.
        if self.modal.is_none()
            && !self.editing()
            && (text.starts_with("http://") || text.starts_with("https://"))
        {
            let link = crate::deeplink::parse(text);
            let mut update = Update::redraw();
            if let Some((screen, filter)) = link.filter {
                update = update.merge(self.go(Target::Screen {
                    screen,
                    filter: Some(filter),
                }));
            }
            if let Some(target) = link.target {
                update = update.merge(self.open_target(target));
            }
            return update;
        }
        if let Some(field) = self.active_field() {
            field.insert_str(text);
            return self.after_field_change();
        }
        Update::none()
    }

    /// Whether a text field has the keyboard.
    #[must_use]
    pub fn editing(&self) -> bool {
        match self.tab {
            _ if self.focus == Focus::Assistant && self.assistant.open => true,
            Screen::Assets => self.assets.filter_editing,
            Screen::Runs => {
                self.runs.filter_editing
                    || self.runs.page.as_ref().is_some_and(|p| p.search_editing)
            }
            Screen::Automation => self.automation.filter_editing,
            _ => false,
        }
    }

    pub(crate) fn active_field(&mut self) -> Option<&mut crate::field::TextField> {
        match &mut self.modal {
            Some(Modal::Palette { query, .. }) => return Some(query),
            Some(Modal::Launch(launch)) => return launch.field(),
            Some(Modal::Confirm(confirm)) => return confirm.typed.as_mut(),
            Some(Modal::Prompt { field, .. }) => return Some(field),
            Some(Modal::FilterEditor(editor)) => return editor.field(),
            Some(_) => return None,
            None => {}
        }
        if self.focus == Focus::Assistant && self.assistant.open {
            return Some(&mut self.assistant.composer);
        }
        match self.tab {
            Screen::Assets if self.assets.filter_editing => Some(&mut self.assets.filter),
            Screen::Runs => match self.runs.page.as_mut() {
                Some(page) if page.search_editing => Some(&mut page.search),
                _ if self.runs.filter_editing => Some(&mut self.runs.filter),
                _ => None,
            },
            Screen::Automation if self.automation.filter_editing => {
                Some(&mut self.automation.filter)
            }
            _ => None,
        }
    }

    /// React to a filter or search edit.
    pub(crate) fn after_field_change(&mut self) -> Update<Msg> {
        if matches!(self.modal, Some(Modal::Palette { .. })) {
            self.refresh_palette();
            return Update::redraw();
        }
        if let Some(Modal::Launch(launch)) = self.modal.as_mut() {
            launch.error = None;
            return Update::redraw();
        }
        if let Some(Modal::FilterEditor(editor)) = self.modal.as_mut() {
            editor.error = None;
            self.refresh_editor_preview();
            self.refresh_filter_help();
            return Update::redraw();
        }
        let update = self.after_screen_filter_change();
        self.refresh_filter_help();
        update
    }

    fn after_screen_filter_change(&mut self) -> Update<Msg> {
        match self.tab {
            Screen::Assets if self.assets.filter_editing => self.recompute_assets(),
            Screen::Runs => {
                if let Some(page) = self.runs.page.as_mut() {
                    page.log_cursor = 0;
                    page.follow = false;
                }
                self.runs.rows.selected = 0;
                self.after_run_selection()
            }
            Screen::Automation => {
                self.automation.rows.selected = 0;
                self.after_instigator_selection()
            }
            _ => Update::redraw(),
        }
    }

    pub(crate) const fn stop_editing(&mut self) {
        self.assets.filter_editing = false;
        self.runs.filter_editing = false;
        self.automation.filter_editing = false;
        if let Some(page) = self.runs.page.as_mut() {
            page.search_editing = false;
        }
    }

    pub(crate) fn switch_tab(&mut self, screen: Screen) -> Update<Msg> {
        if self.tab == screen {
            if screen == Screen::Runs && self.runs.page.is_some() {
                self.runs.page = None;
                self.focus = Focus::List;
                return Update::redraw();
            }
            return Update::none();
        }
        self.tab = screen;
        self.stop_editing();
        if self.focus != Focus::Assistant {
            self.focus = if screen == Screen::Runs && self.runs.page.is_some() {
                Focus::Detail
            } else {
                Focus::List
            };
        }
        match screen {
            Screen::Assets => self.after_asset_selection(),
            Screen::Runs => self.after_run_selection(),
            Screen::Automation => self.after_instigator_selection(),
            _ => Update::redraw(),
        }
    }

    pub(crate) fn cycle_focus(&mut self, forward: bool) -> Update<Msg> {
        let mut order = Vec::new();
        if self.tab == Screen::Assets && self.layout_has_sidebar() {
            order.push(Focus::Sidebar);
        }
        if !(self.tab == Screen::Runs
            && self.runs.page.is_some()
            && self.panes.is_closed(crate::panes::PaneId::RunSteps))
        {
            order.push(Focus::List);
        }
        order.push(Focus::Detail);
        if self.assistant.open {
            order.push(Focus::Assistant);
        }
        let i = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        let next = if forward {
            (i + 1) % order.len()
        } else {
            (i + order.len() - 1) % order.len()
        };
        self.focus = order[next];
        Update::redraw()
    }

    /// Whether the assets sidebar is visible at the last drawn width.
    #[must_use]
    pub const fn layout_has_sidebar(&self) -> bool {
        self.sidebar_rows > 0
    }

    pub(crate) fn move_focused(&mut self, delta: isize) -> Update<Msg> {
        match (self.tab, self.focus) {
            (_, Focus::Assistant) => {
                let up = delta < 0;
                let amount = delta.unsigned_abs();
                if up {
                    self.assistant.scroll += amount;
                } else {
                    self.assistant.scroll = self.assistant.scroll.saturating_sub(amount);
                }
                Update::redraw()
            }
            (Screen::Assets, Focus::Sidebar) => {
                let len = view::assets::sidebar_entries(self).len();
                self.assets.sidebar.move_by(delta, len, self.sidebar_rows);
                Update::redraw()
            }
            (Screen::Assets, Focus::Detail) => self.move_asset_detail(delta),
            (Screen::Assets, _) => {
                self.assets
                    .rows
                    .move_by(delta, self.assets.visible.len(), self.viewport_rows);
                self.after_asset_selection()
            }
            (Screen::Runs, _) if self.runs.page.is_some() => {
                self.move_run_page(delta);
                Update::redraw()
            }
            (Screen::Runs, _) => {
                let len = self.visible_runs().len();
                self.runs.rows.move_by(delta, len, self.viewport_rows);
                self.after_run_selection()
            }
            (Screen::Automation, Focus::Detail) => {
                let len = self.selected_instigator().map_or(0, |i| {
                    let key = format!("{}/{}", i.address.location, i.name);
                    self.automation
                        .ticks
                        .get(&key)
                        .and_then(|t| t.data.as_ref())
                        .map_or(i.ticks.len(), Vec::len)
                });
                step_cursor(&mut self.automation.tick_cursor, delta, len);
                Update::redraw()
            }
            (Screen::Automation, _) => {
                let len = self.visible_instigators().len();
                self.automation.rows.move_by(delta, len, self.viewport_rows);
                self.after_instigator_selection()
            }
            (Screen::Backfills, _) => {
                let len = self.backfills.list.data.as_ref().map_or(0, Vec::len);
                self.backfills.rows.move_by(delta, len, self.viewport_rows);
                Update::redraw()
            }
            (Screen::Locations, _) => {
                let len = self.locations.data.as_ref().map_or(0, Vec::len);
                self.locations_view
                    .rows
                    .move_by(delta, len, self.viewport_rows);
                Update::redraw()
            }
        }
    }

    // -- Assets -----------------------------------------------------------

    pub(crate) fn cycle_asset_tab(&mut self, forward: bool) -> Update<Msg> {
        let i = AssetTab::ALL
            .iter()
            .position(|t| *t == self.assets.tab)
            .unwrap_or(0);
        let n = AssetTab::ALL.len();
        let next = if forward {
            (i + 1) % n
        } else {
            (i + n - 1) % n
        };
        self.set_asset_tab(AssetTab::ALL[next])
    }

    pub(crate) fn set_asset_tab(&mut self, tab: AssetTab) -> Update<Msg> {
        self.assets.tab = tab;
        if tab == AssetTab::Automation
            && self.assets.evaluations.data.is_none()
            && !self.assets.evaluations.loading
            && let Some(key) = self.assets.detail_key.clone()
        {
            return self.load_evaluations(key);
        }
        if tab == AssetTab::Runs
            && self.assets.asset_runs.data.is_none()
            && !self.assets.asset_runs.loading
            && let Some(key) = self.assets.detail_key.clone()
        {
            return self.load_asset_runs(key);
        }
        if tab == AssetTab::Partitions
            && self.assets.partitions.data.is_none()
            && !self.assets.partitions.loading
            && let Some(key) = self.assets.detail_key.clone()
        {
            return self.load_partitions(key);
        }
        Update::redraw()
    }

    /// Runs that materialized the selected asset.
    pub(crate) fn asset_runs(&mut self) -> Update<Msg> {
        let Some(key) = self.selected_asset().cloned() else {
            return Update::none();
        };
        let partition = if self.assets.tab == AssetTab::Partitions {
            self.assets
                .partitions
                .data
                .as_ref()
                .and_then(|p| p.get(self.assets.partition_cursor))
                .map(|p| p.key.clone())
        } else {
            None
        };
        let filter = partition.map_or_else(
            || key.name().to_owned(),
            |p| format!("partition:{p} {}", key.name()),
        );
        let update = self.go(Target::Screen {
            screen: Screen::Runs,
            filter: Some(filter),
        });
        self.runs.page = None;
        update
    }

    pub(crate) fn materialize_selected(&mut self) -> Update<Msg> {
        let Some(key) = self.selected_asset().cloned() else {
            return Update::none();
        };
        let partitioned = self
            .graph()
            .and_then(|g| g.get(&key))
            .is_some_and(|n| n.is_partitioned);
        if partitioned {
            return self.launch_for_selected(Preset::Custom);
        }
        self.request_action(AppAction::materialize(vec![key.to_slash()], None), None)
    }

    /// The launch dialog for the selected asset, starting from `preset`; a
    /// custom choice starts on the partition under the cursor (on the
    /// Partitions tab) or else the latest one.
    pub(crate) fn launch_for_selected(&mut self, preset: Preset) -> Update<Msg> {
        let Some(key) = self
            .selected_asset()
            .map(bdag_client::models::AssetKey::to_slash)
        else {
            return Update::none();
        };
        let cursor = (self.assets.tab == AssetTab::Partitions)
            .then(|| {
                self.assets
                    .partitions
                    .data
                    .as_ref()
                    .and_then(|p| p.get(self.assets.partition_cursor))
                    .map(|p| p.key.clone())
            })
            .flatten();
        self.open_launch(vec![key], preset, cursor.into_iter().collect())
    }

    pub(crate) fn move_asset_detail(&mut self, delta: isize) -> Update<Msg> {
        match self.assets.tab {
            AssetTab::Overview => Update::none(),
            AssetTab::Lineage => {
                let len = view::assets::lineage_rows(self).len();
                step_cursor(&mut self.assets.lineage_cursor, delta, len);
                Update::redraw()
            }
            AssetTab::Partitions => {
                // Vertical movement moves a grid row.
                let cols = isize::try_from(self.assets.partition_cols.max(1)).unwrap_or(1);
                self.move_partition(delta.saturating_mul(cols))
            }
            AssetTab::Runs => {
                let len = self.assets.asset_runs.data.as_ref().map_or(0, Vec::len);
                step_cursor(&mut self.assets.asset_runs_cursor, delta, len);
                Update::redraw()
            }
            AssetTab::Events => {
                let len = self
                    .assets
                    .detail
                    .data
                    .as_ref()
                    .map_or(0, |d| d.events.len());
                step_cursor(&mut self.assets.events_cursor, delta, len);
                Update::redraw()
            }
            AssetTab::Automation => {
                let len = self.assets.evaluations.data.as_ref().map_or(0, Vec::len);
                step_cursor(&mut self.assets.evaluation_cursor, delta, len);
                Update::redraw()
            }
        }
    }

    pub(crate) fn move_partition(&mut self, delta: isize) -> Update<Msg> {
        let len = self.assets.partitions.data.as_ref().map_or(0, Vec::len);
        step_cursor(&mut self.assets.partition_cursor, delta, len);
        Update::redraw()
    }

    pub(crate) fn asset_detail_enter(&mut self) -> Update<Msg> {
        match self.assets.tab {
            AssetTab::Lineage => {
                let rows = view::assets::lineage_rows(self);
                rows.get(self.assets.lineage_cursor)
                    .and_then(|r| r.key.clone())
                    .map_or_else(Update::none, |key| {
                        self.open_target(Target::Asset {
                            key: key.to_slash(),
                        })
                    })
            }
            AssetTab::Events => {
                let run = self
                    .assets
                    .detail
                    .data
                    .as_ref()
                    .and_then(|d| d.events.get(self.assets.events_cursor))
                    .map(|e| e.run_id.clone());
                run.map_or_else(Update::none, |run_id| {
                    self.open_target(Target::Run { run_id })
                })
            }
            AssetTab::Partitions => self.asset_runs(),
            AssetTab::Runs => {
                let run = self
                    .assets
                    .asset_runs
                    .data
                    .as_ref()
                    .and_then(|r| r.get(self.assets.asset_runs_cursor))
                    .map(|r| r.run_id.clone());
                run.map_or_else(Update::none, |run_id| {
                    self.open_target(Target::Run { run_id })
                })
            }
            AssetTab::Automation => {
                // The first run the evaluation launched.
                let run = self
                    .assets
                    .evaluations
                    .data
                    .as_ref()
                    .and_then(|e| e.get(self.assets.evaluation_cursor))
                    .and_then(|e| e.run_ids.first().cloned());
                run.map_or_else(Update::none, |run_id| {
                    self.open_target(Target::Run { run_id })
                })
            }
            AssetTab::Overview => {
                let run =
                    self.selected_asset()
                        .and_then(|k| self.latest.get(k))
                        .and_then(|i| {
                            i.latest_run.as_ref().map(|r| r.id.clone()).or_else(|| {
                                i.latest_materialization.as_ref().map(|m| m.run_id.clone())
                            })
                        });
                run.map_or_else(Update::none, |run_id| {
                    self.open_target(Target::Run { run_id })
                })
            }
        }
    }

    pub(crate) fn lineage_toggle(&mut self) -> Update<Msg> {
        let rows = view::assets::lineage_rows(self);
        let Some(row) = rows.get(self.assets.lineage_cursor) else {
            return Update::none();
        };
        if let Some(key) = &row.key
            && row.has_children
        {
            let entry = (row.direction, key.clone());
            if !self.assets.lineage_expanded.remove(&entry) {
                self.assets.lineage_expanded.insert(entry);
            }
        }
        self.request_latest_window().merge(Update::redraw())
    }

    pub(crate) fn lineage_expand(&mut self) -> Update<Msg> {
        let rows = view::assets::lineage_rows(self);
        if let Some(row) = rows.get(self.assets.lineage_cursor)
            && let Some(key) = &row.key
            && row.has_children
        {
            self.assets
                .lineage_expanded
                .insert((row.direction, key.clone()));
        }
        self.request_latest_window().merge(Update::redraw())
    }

    pub(crate) fn lineage_collapse(&mut self) -> Update<Msg> {
        let rows = view::assets::lineage_rows(self);
        let Some(row) = rows.get(self.assets.lineage_cursor) else {
            return Update::none();
        };
        if let Some(key) = &row.key {
            let entry = (row.direction, key.clone());
            if !self.assets.lineage_expanded.remove(&entry) {
                // Collapse the parent instead: move to it.
                if let Some(parent) = rows[..self.assets.lineage_cursor]
                    .iter()
                    .rposition(|r| r.depth + 1 == row.depth && r.direction == row.direction)
                {
                    self.assets.lineage_cursor = parent;
                }
            }
        }
        Update::redraw()
    }

    // -- Runs -------------------------------------------------------------

    pub(crate) fn move_run_page(&mut self, delta: isize) {
        let focused = self.run_pane();
        let Some(page) = self.runs.page.as_mut() else {
            return;
        };
        if let Some((_, compute)) = &page.compute
            && compute.data.is_some()
        {
            if delta < 0 {
                page.compute_scroll += delta.unsigned_abs();
            } else {
                page.compute_scroll = page.compute_scroll.saturating_sub(delta.unsigned_abs());
            }
            return;
        }
        match focused {
            RunPane::Steps => {
                let len = page.detail.data.as_ref().map_or(0, |d| d.step_stats.len()) + 1;
                step_cursor(&mut page.step_cursor, delta, len);
                page.step = (page.step_cursor > 0)
                    .then(|| {
                        page.detail
                            .data
                            .as_ref()
                            .and_then(|d| d.step_stats.get(page.step_cursor - 1))
                            .map(|s| s.step_key.clone())
                    })
                    .flatten();
                page.log_cursor = 0;
            }
            RunPane::Logs => {
                let len = page.filtered().len();
                step_cursor(&mut page.log_cursor, delta, len);
                page.follow = page.log_cursor + 1 >= len && delta > 0;
            }
        }
    }

    // -- Automation, backfills, locations ---------------------------------

    pub(crate) fn open_tick(&mut self) -> Update<Msg> {
        let Some(i) = self.selected_instigator() else {
            return Update::none();
        };
        let key = format!("{}/{}", i.address.location, i.name);
        let ticks = self
            .automation
            .ticks
            .get(&key)
            .and_then(|t| t.data.clone())
            .unwrap_or_else(|| i.ticks.clone());
        let Some(tick) = ticks.get(self.automation.tick_cursor).cloned() else {
            return Update::none();
        };
        if let [run_id] = tick.run_ids.as_slice() {
            return self.open_target(Target::Run {
                run_id: run_id.clone(),
            });
        }
        let mut lines = vec![
            format!("status: {:?}", tick.status),
            format!(
                "at: {}",
                bdag_client::models::format::timestamp(tick.timestamp)
            ),
        ];
        if let Some(end) = tick.end_timestamp {
            lines.push(format!(
                "took: {}",
                bdag_client::models::format::duration(end - tick.timestamp)
            ));
        }
        if !tick.run_ids.is_empty() {
            lines.push(format!("runs: {}", tick.run_ids.join(", ")));
        }
        if let Some(reason) = &tick.skip_reason {
            lines.push(String::new());
            lines.extend(reason.lines().map(str::to_owned));
        }
        if let Some(error) = &tick.error {
            lines.push(String::new());
            lines.extend(error.full_message().lines().map(str::to_owned));
            for frame in &error.stack {
                lines.extend(frame.trim_end().lines().map(str::to_owned));
            }
        }
        if let Some(cursor) = &tick.cursor {
            lines.push(String::new());
            lines.push(format!("cursor: {cursor}"));
        }
        self.modal = Some(Modal::Text {
            title: format!("Tick {}", tick.tick_id),
            lines,
            scroll: 0,
        });
        Update::redraw()
    }

    // -- Modals -----------------------------------------------------------

    pub(crate) fn open_palette(&mut self) -> Update<Msg> {
        self.modal = Some(Modal::Palette {
            mode: crate::state::PaletteMode::Commands,
            query: crate::field::TextField::new(
                "run a command, or jump to an asset, run, sensor, backfill…",
            ),
            items: Vec::new(),
            rows: bmux_tui_components::uniform_list::UniformListState::default(),
        });
        self.refresh_palette();
        Update::redraw()
    }

    /// Find an asset on screen and go to it.
    pub(crate) fn open_find(&mut self) -> Update<Msg> {
        self.modal = Some(Modal::Palette {
            mode: crate::state::PaletteMode::Find,
            query: crate::field::TextField::new("find an asset on screen"),
            items: Vec::new(),
            rows: bmux_tui_components::uniform_list::UniformListState::default(),
        });
        self.refresh_palette();
        Update::redraw()
    }

    /// Put the cursor on an asset (graph index) and bring it into view,
    /// unfolding the cluster it is folded into.
    pub(crate) fn go_to_asset(&mut self, index: usize) -> Update<Msg> {
        let Some(row) = self.assets.visible.iter().position(|v| *v == index) else {
            return Update::redraw();
        };
        if let Some(cluster) = self
            .graph()
            .and_then(|g| g.nodes().get(index))
            .and_then(|n| bdag_graph::Cluster::folded(n, &self.assets.graph.folded))
        {
            self.assets.graph.folded.remove(&cluster);
        }
        self.focus = Focus::List;
        self.assets.graph.deselected = false;
        self.assets.rows.selected = row;
        self.assets
            .rows
            .clamp(self.assets.visible.len(), self.viewport_rows);
        self.sync_graph()
            .merge(self.after_asset_selection())
            .merge(self.graph_follow_selection())
    }

    /// Rebuild palette matches for the current query.
    pub fn refresh_palette(&mut self) {
        let (query, mode) = match &self.modal {
            Some(Modal::Palette { query, mode, .. }) => (query.value().to_owned(), *mode),
            _ => return,
        };
        let items = match mode {
            crate::state::PaletteMode::Commands => palette_items(self, &query),
            crate::state::PaletteMode::Find => find_items(self, &query),
            crate::state::PaletteMode::Models => self.model_items(&query),
            crate::state::PaletteMode::Conversations => self.conversation_items(&query),
        };
        if let Some(Modal::Palette {
            items: slot, rows, ..
        }) = self.modal.as_mut()
        {
            *slot = items;
            rows.selected = 0;
        }
    }

    pub(crate) fn open_in_browser(&mut self) -> Update<Msg> {
        let base = self.env.web_base();
        let path = match self.current_target() {
            Some(Target::Asset { key }) => format!("/assets/{key}"),
            Some(Target::Run { run_id }) => format!("/runs/{run_id}"),
            Some(Target::Backfill { id }) => format!("/runs/b/{id}"),
            Some(Target::Instigator { name, location }) => {
                let kind = self
                    .selected_instigator()
                    .map_or("sensors", |i| match i.kind {
                        bdag_client::models::InstigationType::Schedule => "schedules",
                        _ => "sensors",
                    });
                format!(
                    "/locations/__repository__@{}/{kind}/{name}",
                    location.unwrap_or_default()
                )
            }
            Some(Target::Location { .. }) => "/deployment/locations".to_owned(),
            _ => String::new(),
        };
        let url = format!("{base}{path}");
        match crate::outside::open_url(&url) {
            Ok(()) => self.toast(Tone::Info, format!("Opened {url}")),
            Err(e) => self.toast(Tone::Error, format!("Cannot open a browser: {e}")),
        }
        Update::redraw()
    }

    pub(crate) fn yank(&mut self) -> Update<Msg> {
        if self.tab == Screen::Assets && !self.assets.marked.is_empty() {
            return self.copy_marked();
        }
        let text = match self.current_target() {
            Some(Target::Asset { key }) => key,
            Some(Target::Run { run_id }) => run_id,
            Some(Target::Backfill { id }) => id,
            Some(Target::Instigator { name, .. } | Target::Location { name }) => name,
            _ => return Update::none(),
        };
        match crate::outside::copy(&text) {
            Ok(()) => self.toast(Tone::Success, format!("Copied {text}")),
            Err(e) => self.toast(Tone::Error, format!("Clipboard: {e}")),
        }
        Update::redraw()
    }

    /// Cycle themes (for tests and the `T` key).
    pub const fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }
}

/// Find: the assets on screen matching `query`, best first (key order
/// when empty).
fn find_items(app: &App, query: &str) -> Vec<PaletteItem> {
    const MAX: usize = 300;
    let Some(graph) = app.graph() else {
        return Vec::new();
    };
    let q = query.trim();
    let mut scored: Vec<(i64, usize)> = app
        .assets
        .visible
        .iter()
        .filter_map(|i| {
            let key = graph.nodes()[*i].asset_key.to_slash();
            if q.is_empty() {
                Some((0, *i))
            } else {
                fuzzy_score(q, &key).map(|s| (s, *i))
            }
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(MAX)
        .map(|(_, i)| {
            let node = &graph.nodes()[i];
            let folded = bdag_graph::Cluster::folded(node, &app.assets.graph.folded)
                .map_or_default(|c| format!(" · in folded {}", c.name()));
            PaletteItem::open(
                PaletteTarget::Find(i),
                node.asset_key.to_slash(),
                format!("{}{folded}", node.group_name),
            )
        })
        .collect()
}

/// Palette matches for `query`, best first.
#[allow(clippy::too_many_lines)] // one source of matches after another
fn palette_items(app: &App, query: &str) -> Vec<PaletteItem> {
    let mut scored: Vec<(i64, PaletteItem)> = Vec::new();
    let mut push = |score: Option<i64>, item: PaletteItem| {
        if let Some(s) = score {
            scored.push((s, item));
        }
    };
    let q = query.trim();

    // Actions: what works here, matched on label, keywords, and name; the
    // current screen's first.
    for action in Action::ALL {
        if !action.in_palette() || !action.available(app) {
            continue;
        }
        let contextual = action.contextual(app);
        let score = if q.is_empty() {
            Some(if contextual { 2_000 } else { 1_000 })
        } else {
            // The label decides; keywords and the name only catch synonyms.
            [
                fuzzy_score(q, action.label()).map(|s| s + 40),
                fuzzy_score(q, action.name()).map(|s| s + 15),
                fuzzy_score(q, action.keywords()).map(|s| s - 20),
            ]
            .into_iter()
            .flatten()
            .max()
            // A nudge only: a better label match wins across screens.
            .map(|s| s + i64::from(contextual) * 3)
        };
        push(
            score,
            PaletteItem {
                target: PaletteTarget::Command(*action),
                label: action.label().to_owned(),
                hint: action.scope().label().to_lowercase(),
                key: app.keymap.key(*action),
            },
        );
    }
    // Saved filters, from either screen.
    for screen in [
        bdag_config::FilterScreen::Assets,
        bdag_config::FilterScreen::Runs,
    ] {
        for favorite in app.favorites(screen) {
            let what = format!("{} filter", screen.name());
            push(
                if q.is_empty() {
                    Some(600)
                } else {
                    [
                        fuzzy_score(q, &favorite.label).map(|s| s + 30),
                        fuzzy_score(q, &format!("filter {}", favorite.label)),
                    ]
                    .into_iter()
                    .flatten()
                    .max()
                },
                PaletteItem::open(
                    PaletteTarget::Favorite {
                        screen,
                        label: favorite.label.clone(),
                    },
                    favorite.label,
                    what,
                ),
            );
        }
    }
    for name in app.config.env.keys() {
        if *name == app.env_name {
            continue;
        }
        let label = format!("Switch to {name}");
        push(
            if q.is_empty() {
                Some(500)
            } else {
                fuzzy_score(q, &format!("env {name}"))
            },
            PaletteItem::open(PaletteTarget::Env(name.clone()), label, "env".to_owned()),
        );
    }
    if !q.is_empty() {
        if let Some(graph) = app.graph() {
            for node in graph.nodes() {
                let key = node.asset_key.to_slash();
                push(
                    fuzzy_score(q, &key),
                    PaletteItem::open(
                        PaletteTarget::Open(Target::Asset { key: key.clone() }),
                        key,
                        format!("asset · {}", node.group_name),
                    ),
                );
            }
        }
        for job in app.jobs.data.iter().flatten() {
            push(
                fuzzy_score(q, &format!("launch {}", job.name)),
                PaletteItem::open(
                    PaletteTarget::LaunchJob {
                        job: job.name.clone(),
                        location: job.address.location.clone(),
                    },
                    format!("Launch job {}", job.name),
                    format!("job · {}", job.address.location),
                ),
            );
        }
        for i in app.automation.list.data.iter().flatten() {
            push(
                fuzzy_score(q, &i.name),
                PaletteItem::open(
                    PaletteTarget::Open(Target::Instigator {
                        name: i.name.clone(),
                        location: Some(i.address.location.clone()),
                    }),
                    i.name.clone(),
                    format!("{:?} · {}", i.kind, i.address.location).to_lowercase(),
                ),
            );
        }
        for r in app.runs.list.data.iter().flatten() {
            let label = format!("{} {}", &r.run_id[..8.min(r.run_id.len())], r.target());
            let score = if r.run_id.starts_with(q) {
                Some(1000)
            } else {
                fuzzy_score(q, &label).map(|s| s - 20)
            };
            push(
                score,
                PaletteItem::open(
                    PaletteTarget::Open(Target::Run {
                        run_id: r.run_id.clone(),
                    }),
                    label,
                    format!("run · {}", r.status.label()),
                ),
            );
        }
        for b in app.backfills.list.data.iter().flatten() {
            let label = format!("{} {}", b.id, b.target());
            push(
                fuzzy_score(q, &label).map(|s| s - 20),
                PaletteItem::open(
                    PaletteTarget::Open(Target::Backfill { id: b.id.clone() }),
                    label,
                    format!("backfill · {}", b.status.label()),
                ),
            );
        }
        for l in app.locations.data.iter().flatten() {
            push(
                fuzzy_score(q, &l.name),
                PaletteItem::open(
                    PaletteTarget::Open(Target::Location {
                        name: l.name.clone(),
                    }),
                    l.name.clone(),
                    "code location".to_owned(),
                ),
            );
        }
        // A pasted link or run id.
        if q.starts_with("http") {
            let link = crate::deeplink::parse(q);
            if let Some(target) = link.target {
                scored.push((
                    10_000,
                    PaletteItem::open(
                        PaletteTarget::Open(target.clone()),
                        crate::assistant::describe(&target),
                        "link".to_owned(),
                    ),
                ));
            }
        } else if q.len() >= 8 && q.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            scored.push((
                900,
                PaletteItem::open(
                    PaletteTarget::Open(Target::Run {
                        run_id: q.to_owned(),
                    }),
                    format!("run {q}"),
                    "open by id".to_owned(),
                ),
            ));
        }
    }
    // Stable: equal scores keep command order (help order).
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.truncate(200);
    scored.into_iter().map(|(_, item)| item).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_steps_clamp() {
        let mut c = 0;
        step_cursor(&mut c, 5, 3);
        assert_eq!(c, 2);
        step_cursor(&mut c, isize::MIN / 2, 3);
        assert_eq!(c, 0);
        step_cursor(&mut c, 1, 0);
        assert_eq!(c, 0);
    }
}
