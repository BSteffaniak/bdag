//! Loading, selection follow-up, navigation, and history.

use std::time::{Duration, Instant};

use bdag_assistant_models::{Screen, Target};
use bdag_client::Client;
use bdag_client::feeds::Attention;
use bdag_client::models::{AssetKey, AssetLatestInfo, AssetLive, RunStatus};
use bdag_theme::Tone;
use bmux_tui_runtime::{Subscription, Update};

use crate::msg::Msg;
use crate::state::{App, AssetTab, Feeds, Focus, Loadable, RunPage, Scope};
use crate::tasks;

/// Latest status older than this is fetched again when visible.
const LATEST_TTL: Duration = Duration::from_secs(30);

/// How soon changes on a screen should be known, from `ui.refresh_secs`.
fn within(refresh_secs: u64) -> Duration {
    Duration::from_secs(refresh_secs.max(5))
}

impl App {
    pub(crate) fn with_client(
        &self,
        f: impl FnOnce(&Client) -> bmux_tui_runtime::Command<Msg>,
    ) -> Update<Msg> {
        self.client
            .as_ref()
            .map_or_else(Update::redraw, |c| Update::redraw().with_command(f(c)))
    }

    /// Initial loads.
    pub fn start(&mut self) -> Update<Msg> {
        if self.client.is_none() {
            if let Some(e) = self.client_error.clone() {
                self.toast(Tone::Error, e);
            }
            return Update::redraw();
        }
        self.version.start();
        // Those of another environment end here.
        self.feeds = Feeds::default();
        let mut update = self.with_client(tasks::version);
        update = update.merge(self.reload_graph()).merge(self.listen());
        update.merge(self.start_assistant())
    }

    /// Subscribe to everything the environment tells (or have it all check
    /// for changes now).
    pub fn listen(&mut self) -> Update<Msg> {
        self.reload_locations()
            .merge(self.reload_runs())
            .merge(self.reload_instigators())
            .merge(self.reload_backfills())
            .merge(self.listen_to_assets())
    }

    /// Have one of the feeds check for changes now, subscribing to it first if
    /// need be.
    fn check(
        &mut self,
        feed: impl FnOnce(&mut Feeds) -> &mut Option<Attention>,
        subscribe: impl FnOnce(&Client, &Attention) -> Subscription<Msg>,
    ) -> Update<Msg> {
        let Some(client) = &self.client else {
            return Update::redraw();
        };
        let feed = feed(&mut self.feeds);
        if let Some(attention) = feed {
            attention.check();
            return Update::redraw();
        }
        let attention = Attention::new(within(self.config.ui.refresh_secs));
        let subscription = subscribe(client, &attention);
        *feed = Some(attention);
        Update::redraw().with_subscription(subscription)
    }

    /// Tell the feeds what anyone is looking at, and how fresh it should be.
    /// Cheap when nothing changed; called after every event.
    pub fn pay_attention(&mut self) {
        // A closed page needs nothing more.
        if self.runs.page.is_none() {
            self.feeds.run = None;
        }
        let page = self.runs.page.as_ref();
        if page.is_none_or(|p| p.compute.is_none()) {
            self.feeds.output = None;
        }
        let running = page.is_some_and(|p| p.status().is_none_or(RunStatus::is_active));
        // Unreachable, only the reconnection attempts ask anything. Lists do
        // not change under an open dialog.
        let here = self.terminal_focused && self.offline.is_none();
        let lists = here && self.modal.is_none();
        let ui = &self.config.ui;
        let (list, log) = (
            within(ui.refresh_secs),
            Duration::from_secs(ui.log_poll_secs.max(1)),
        );
        let feeds = &self.feeds;
        let runs = feeds.runs.as_ref().map(|(_, attention)| attention);
        for (feed, looking, within) in [
            // The header shows runs and the queue everywhere; a changed
            // location (a deploy) reloads the asset graph.
            (feeds.locations.as_ref(), lists, list),
            (runs, lists, list),
            (feeds.instance.as_ref(), lists, list),
            (
                feeds.instigators.as_ref(),
                lists && self.tab == Screen::Automation,
                list,
            ),
            (
                feeds.backfills.as_ref(),
                lists && self.tab == Screen::Backfills,
                list,
            ),
            (
                feeds.assets.as_ref(),
                lists && self.tab == Screen::Assets,
                list,
            ),
            (feeds.run.as_ref(), here, log),
            (feeds.output.as_ref(), here && running, log),
        ] {
            if let Some(attention) = feed {
                attention.set_within(within);
                attention.set_looking(looking);
            }
        }
    }

    /// Reload the code locations.
    pub fn reload_locations(&mut self) -> Update<Msg> {
        self.locations.start();
        self.check(|f| &mut f.locations, tasks::locations)
    }

    /// Hear when assets may have changed.
    fn listen_to_assets(&mut self) -> Update<Msg> {
        self.check(|f| &mut f.assets, tasks::assets)
    }

    /// Reload the asset graph.
    pub fn reload_graph(&mut self) -> Update<Msg> {
        self.graph.start();
        self.with_client(tasks::graph)
    }

    /// Reload runs with the filter's server-side parts.
    pub fn reload_runs(&mut self) -> Update<Msg> {
        self.runs.list.start();
        let filter = self.runs_filter_text();
        // Another filter is another list.
        if self.feeds.runs.as_ref().is_some_and(|(f, _)| *f != filter) {
            self.feeds.runs = None;
        }
        let update = match (&self.feeds.runs, &self.client) {
            (Some((_, attention)), _) => {
                attention.check();
                Update::redraw()
            }
            (None, Some(client)) => {
                let attention = Attention::new(within(self.config.ui.refresh_secs));
                let runs = tasks::runs(client, filter.clone(), &attention);
                self.feeds.runs = Some((filter, attention));
                Update::redraw().with_subscription(runs)
            }
            (None, None) => Update::redraw(),
        };
        // The queue and daemons refresh with the runs (the header shows both).
        update.merge(self.check(|f| &mut f.instance, tasks::instance))
    }

    /// Reload sensors and schedules.
    pub fn reload_instigators(&mut self) -> Update<Msg> {
        self.automation.list.start();
        self.check(|f| &mut f.instigators, tasks::instigators)
    }

    /// Reload backfills.
    pub fn reload_backfills(&mut self) -> Update<Msg> {
        self.backfills.list.start();
        self.check(|f| &mut f.backfills, tasks::backfills)
    }

    /// Refresh what the current tab shows.
    pub fn reload_current(&mut self) -> Update<Msg> {
        match self.tab {
            Screen::Assets => {
                // Statuses refresh as they age (LATEST_TTL), not all at once;
                // new or removed assets come with the graph.
                let mut update = self.request_latest_window();
                if let Some(key) = self.assets.detail_key.clone() {
                    update = update.merge(self.load_asset_detail(key));
                }
                update
            }
            Screen::Runs => {
                if let Some(run) = &self.feeds.run {
                    run.check();
                }
                self.reload_runs()
            }
            Screen::Automation => self.reload_instigators(),
            Screen::Backfills => self.reload_backfills(),
            Screen::Locations => self.reload_locations(),
        }
    }

    // -- Assets -----------------------------------------------------------

    /// Recompute visible assets from scope + filter, keeping the selection.
    pub fn recompute_assets(&mut self) -> Update<Msg> {
        let Some(graph) = self.graph().cloned() else {
            self.assets.visible.clear();
            return Update::redraw();
        };
        let keep = self.selected_asset().cloned();
        let (selection, _) = self.asset_selection();
        let latest = &self.latest;
        let status = |k: &AssetKey| {
            latest
                .get(k)
                .map_or_else(AssetLive::default, AssetLatestInfo::live)
        };
        let scope = self.assets.scope.clone();
        let no_schemas = std::collections::BTreeMap::new();
        let facts = bdag_graph::Facts {
            live: &status,
            schemas: self.schemas.as_deref().unwrap_or(&no_schemas),
        };
        self.assets.visible = graph
            .select_with(&selection, &facts)
            .into_iter()
            .filter(|i| {
                let node = &graph.nodes()[*i];
                match &scope {
                    Scope::All => true,
                    Scope::Location(l) => node.repository.location.name == *l,
                    Scope::Group { location, name } => {
                        node.repository.location.name == *location && node.group_name == *name
                    }
                }
            })
            .collect();
        let selected = keep
            .and_then(|k| graph.index(&k))
            .and_then(|i| self.assets.visible.iter().position(|v| *v == i))
            .unwrap_or(0);
        self.assets.rows.selected = selected;
        self.assets
            .rows
            .clamp(self.assets.visible.len(), self.viewport_rows);
        let mut update = self.sync_graph().merge(self.after_asset_selection());
        if selection.needs_schema() && self.schemas.is_none() && !self.schemas_loading {
            self.schemas_loading = true;
            update = update.merge(self.with_client(tasks::schemas));
        }
        if selection.needs_status() {
            // Status filters need status for every candidate, not just the window.
            let keys: Vec<AssetKey> = graph
                .select(&selection.without_live(), &|_| AssetLive::default())
                .into_iter()
                .map(|i| graph.nodes()[i].asset_key.clone())
                .filter(|k| self.needs_latest(k))
                .collect();
            update = update.merge(self.fetch_latest(keys));
        }
        update
    }

    fn needs_latest(&self, key: &AssetKey) -> bool {
        self.latest_requested
            .get(key)
            .is_none_or(|t| t.elapsed() > LATEST_TTL)
    }

    fn fetch_latest(&mut self, keys: Vec<AssetKey>) -> Update<Msg> {
        if keys.is_empty() {
            return Update::none();
        }
        let now = Instant::now();
        for key in &keys {
            self.latest_requested.insert(key.clone(), now);
        }
        self.latest_loading = true;
        self.with_client(|c| tasks::latest(c, keys))
    }

    /// Fetch latest status for the visible window (plus a margin).
    pub fn request_latest_window(&mut self) -> Update<Msg> {
        let Some(graph) = self.graph().cloned() else {
            return Update::none();
        };
        let mut keys: Vec<AssetKey> = if self.graph_active() {
            self.graph_status_keys()
                .into_iter()
                .filter(|k| self.needs_latest(k))
                .collect()
        } else {
            let start = self.assets.rows.offset();
            let end = (start + self.viewport_rows + 40).min(self.assets.visible.len());
            self.assets.visible[start.min(end)..end]
                .iter()
                .map(|i| graph.nodes()[*i].asset_key.clone())
                .filter(|k| self.needs_latest(k))
                .collect()
        };
        // The detail pane's lineage neighbors too.
        if let Some(key) = &self.assets.detail_key {
            for direction in [
                bdag_graph::Direction::Upstream,
                bdag_graph::Direction::Downstream,
            ] {
                for k in graph.neighbors(key, direction) {
                    if self.needs_latest(k) && !keys.contains(k) {
                        keys.push(k.clone());
                    }
                }
            }
        }
        self.fetch_latest(keys)
    }

    /// After the asset selection moves: load its detail.
    pub fn after_asset_selection(&mut self) -> Update<Msg> {
        let selected = self.selected_asset().cloned();
        let mut update = self
            .request_latest_window()
            .merge(self.graph_follow_selection());
        if selected == self.assets.detail_key {
            return update.merge(Update::redraw());
        }
        self.assets.detail_key.clone_from(&selected);
        self.assets.detail = Loadable::default();
        self.assets.partitions = Loadable::default();
        self.assets.partition_cursor = 0;
        self.assets.lineage_expanded.clear();
        self.assets.lineage_cursor = 0;
        self.assets.events_cursor = 0;
        self.assets.evaluations = Loadable::default();
        self.assets.evaluation_cursor = 0;
        self.assets.asset_runs = Loadable::default();
        self.assets.asset_runs_cursor = 0;
        if let Some(key) = selected {
            update = update.merge(self.load_asset_detail(key));
        }
        update.merge(Update::redraw())
    }

    /// Load stats/events (and partitions or evaluations when that tab is open).
    pub fn load_asset_detail(&mut self, key: AssetKey) -> Update<Msg> {
        self.assets.detail.start();
        let mut update = self.with_client(|c| tasks::asset_detail(c, key.clone()));
        if self.assets.tab == AssetTab::Automation {
            update = update.merge(self.load_evaluations(key.clone()));
        }
        if self.assets.tab == AssetTab::Partitions {
            update = update.merge(self.load_partitions(key.clone()));
        }
        if self.assets.tab == AssetTab::Runs {
            update = update.merge(self.load_asset_runs(key));
        }
        update
    }

    /// Load the runs that touched an asset.
    pub fn load_asset_runs(&mut self, key: AssetKey) -> Update<Msg> {
        let known = self
            .latest
            .get(&key)
            .map_or_else(Vec::new, AssetLatestInfo::run_ids);
        self.assets.asset_runs.start();
        self.with_client(|c| tasks::asset_runs(c, key, known))
    }

    /// Load partitions for an asset (if partitioned).
    pub fn load_evaluations(&mut self, key: AssetKey) -> Update<Msg> {
        self.assets.evaluations.start();
        self.with_client(|c| tasks::condition_evaluations(c, key))
    }

    /// Load the partitions of a partitioned asset.
    pub fn load_partitions(&mut self, key: AssetKey) -> Update<Msg> {
        let partitioned = self
            .graph()
            .and_then(|g| g.get(&key))
            .is_some_and(|n| n.is_partitioned);
        if !partitioned {
            return Update::redraw();
        }
        self.assets.partitions.start();
        self.with_client(|c| tasks::asset_partitions(c, key))
    }

    // -- Runs -------------------------------------------------------------

    /// After the run selection moves: load its preview.
    pub fn after_run_selection(&mut self) -> Update<Msg> {
        let Some(run_id) = self.selected_run().map(|r| r.run_id.clone()) else {
            self.runs.preview = None;
            return Update::redraw();
        };
        if self
            .runs
            .preview
            .as_ref()
            .is_some_and(|(id, _)| *id == run_id)
        {
            return Update::redraw();
        }
        let mut detail = Loadable::default();
        detail.start();
        self.runs.preview = Some((run_id.clone(), detail));
        self.with_client(|c| tasks::run_detail(c, run_id, "run-preview"))
    }

    /// Open a run full-screen.
    pub fn open_run_page(&mut self, run_id: String) -> Update<Msg> {
        self.tab = Screen::Runs;
        self.focus = Focus::Detail;
        self.watched.entry(run_id.clone()).or_insert(false);
        let mut page = RunPage::new(run_id.clone());
        page.detail.start();
        page.logs_loading = true;
        self.runs.page = Some(page);
        // The page before it, if any, is not listened to any more.
        self.feeds.run = None;
        self.feeds.output = None;
        self.check(
            |f| &mut f.run,
            |client, attention| tasks::run(client, run_id, attention),
        )
    }

    /// Load captured output for the selected step.
    pub fn load_compute(&mut self) -> Update<Msg> {
        let Some(page) = self.runs.page.as_mut() else {
            return Update::none();
        };
        let step = page.step.clone().or_else(|| {
            page.detail
                .data
                .as_ref()
                .and_then(|d| d.step_stats.first())
                .map(|s| s.step_key.clone())
        });
        let Some(step) = step else {
            self.toast(Tone::Info, "No steps yet");
            return Update::redraw();
        };
        let file_key = page.file_key_for(&step);
        let mut loading = Loadable::default();
        loading.start();
        page.compute = Some((step.clone(), loading));
        page.compute_scroll = 0;
        let run_id = page.run_id.clone();
        self.feeds.output = None;
        self.check(
            |f| &mut f.output,
            |client, attention| tasks::output(client, run_id, step, file_key, attention),
        )
    }

    // -- Automation -------------------------------------------------------

    /// After the instigator selection moves: load more ticks.
    pub fn after_instigator_selection(&mut self) -> Update<Msg> {
        self.automation.tick_cursor = 0;
        let Some(i) = self.selected_instigator() else {
            return Update::redraw();
        };
        let key = format!("{}/{}", i.address.location, i.name);
        if self
            .automation
            .ticks
            .get(&key)
            .is_some_and(|t| t.loading || t.age_secs().is_some_and(|a| a < 30))
        {
            return Update::redraw();
        }
        let (address, name) = (i.address.clone(), i.name.clone());
        self.automation.ticks.entry(key).or_default().start();
        self.with_client(|c| tasks::ticks(c, address, name))
    }

    // -- Navigation -------------------------------------------------------

    /// Go to a target, remembering where we were.
    pub fn open_target(&mut self, target: Target) -> Update<Msg> {
        if let Some(current) = self.current_target()
            && current != target
        {
            self.back.push(current);
            if self.back.len() > 100 {
                self.back.remove(0);
            }
            self.forward.clear();
        }
        self.go(target)
    }

    /// Go to a target without touching history.
    #[allow(clippy::too_many_lines)] // one arm per target kind
    pub fn go(&mut self, target: Target) -> Update<Msg> {
        self.modal = None;
        match target {
            Target::Asset { key } => {
                self.tab = Screen::Assets;
                self.assets.graph.deselected = false;
                self.runs.page = None;
                let key = AssetKey::parse(&key);
                let Some(index) = self.graph().and_then(|g| g.index(&key)) else {
                    if self.graph.data.is_none() {
                        self.pending_open = Some(Target::Asset {
                            key: key.to_slash(),
                        });
                    } else {
                        self.toast(Tone::Warning, format!("Unknown asset {key}"));
                    }
                    return Update::redraw();
                };
                if !self.assets.visible.contains(&index) {
                    self.assets.scope = Scope::All;
                    self.assets.filter.clear();
                    let _ = self.recompute_assets();
                }
                if let Some(pos) = self.assets.visible.iter().position(|v| *v == index) {
                    self.assets
                        .rows
                        .select(pos, self.assets.visible.len(), self.viewport_rows);
                }
                self.focus = Focus::List;
                self.after_asset_selection()
            }
            Target::Run { run_id } => self.open_run_page(run_id),
            Target::Instigator { name, location } => {
                self.tab = Screen::Automation;
                self.focus = Focus::List;
                let Some(all) = self.automation.list.data.as_ref() else {
                    self.pending_open = Some(Target::Instigator { name, location });
                    return Update::redraw();
                };
                let found = all.iter().position(|i| {
                    i.name == name && location.as_ref().is_none_or(|l| i.address.location == *l)
                });
                if let Some(index) = found {
                    if !self.visible_instigators().contains(&index) {
                        self.automation.filter.clear();
                    }
                    if let Some(pos) = self.visible_instigators().iter().position(|v| *v == index) {
                        let len = self.visible_instigators().len();
                        self.automation.rows.select(pos, len, self.viewport_rows);
                    }
                    self.after_instigator_selection()
                } else {
                    self.toast(Tone::Warning, format!("No sensor or schedule named {name}"));
                    Update::redraw()
                }
            }
            Target::Backfill { id } => {
                self.tab = Screen::Backfills;
                self.focus = Focus::List;
                let Some(all) = self.backfills.list.data.as_ref() else {
                    self.pending_open = Some(Target::Backfill { id });
                    return Update::redraw();
                };
                if let Some(pos) = all.iter().position(|b| b.id == id) {
                    let len = all.len();
                    self.backfills.rows.select(pos, len, self.viewport_rows);
                } else {
                    self.toast(
                        Tone::Warning,
                        format!("Backfill {id} is not in the recent list"),
                    );
                }
                Update::redraw()
            }
            Target::Location { name } => {
                self.tab = Screen::Locations;
                self.focus = Focus::List;
                if let Some(all) = self.locations.data.as_ref()
                    && let Some(pos) = all.iter().position(|l| l.name == name)
                {
                    let len = all.len();
                    self.locations_view
                        .rows
                        .select(pos, len, self.viewport_rows);
                }
                Update::redraw()
            }
            Target::Screen { screen, filter } => {
                self.tab = screen;
                self.focus = Focus::List;
                if screen != Screen::Runs {
                    self.runs.page = None;
                }
                match (screen, filter) {
                    (Screen::Assets, Some(f)) => {
                        self.assets.filter.set(&f);
                        self.recompute_assets()
                    }
                    (Screen::Runs, Some(f)) => {
                        self.runs.page = None;
                        self.runs.filter.set(&f);
                        self.reload_runs()
                    }
                    (Screen::Automation, Some(f)) => {
                        self.automation.filter.set(&f);
                        self.automation.rows.selected = 0;
                        self.after_instigator_selection()
                    }
                    _ => Update::redraw(),
                }
            }
        }
    }

    /// Back in history.
    pub fn go_back(&mut self) -> Update<Msg> {
        let Some(target) = self.back.pop() else {
            return Update::none();
        };
        if let Some(current) = self.current_target() {
            self.forward.push(current);
        }
        self.go(target)
    }

    /// Forward in history.
    pub fn go_forward(&mut self) -> Update<Msg> {
        let Some(target) = self.forward.pop() else {
            return Update::none();
        };
        if let Some(current) = self.current_target() {
            self.back.push(current);
        }
        self.go(target)
    }

    /// Switch to another environment: new client, everything reloads.
    pub fn switch_env(&mut self, name: &str) -> Update<Msg> {
        self.note_activity(format!("switched to env {name}"));
        let Some(env) = self.config.env.get(name).cloned() else {
            self.toast(Tone::Error, format!("Unknown env {name}"));
            return Update::redraw();
        };
        let read_only = self.env.read_only && !env.read_only;
        match Client::for_env(&env) {
            Ok(client) => {
                self.client = Some(client);
                self.client_error = None;
            }
            Err(e) => {
                self.toast(Tone::Error, e.to_string());
                return Update::redraw();
            }
        }
        self.save_session();
        name.clone_into(&mut self.env_name);
        self.env = env;
        if read_only {
            // --read-only applies to the whole session.
            self.env.read_only = true;
        }
        self.version = Loadable::default();
        self.locations = Loadable::default();
        self.graph = Loadable::default();
        self.latest.clear();
        self.latest_requested.clear();
        self.assets.visible.clear();
        self.assets.detail_key = None;
        self.runs = crate::state::RunsState::default();
        self.automation.list = Loadable::default();
        self.automation.ticks.clear();
        self.backfills = crate::state::BackfillsState::default();
        self.back.clear();
        self.forward.clear();
        self.toast(Tone::Info, format!("Switched to {name}"));
        self.assistant_env_changed();
        self.start()
    }
}

pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// What the filter on the current screen could not use, one line each.
#[must_use]
pub fn filter_problems(app: &App) -> Vec<String> {
    match app.tab {
        Screen::Assets => app.asset_selection().1,
        Screen::Runs if app.runs.page.is_none() => app.runs_parsed().problems,
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_terms_and_and_read_as_written() {
        let text = "lobby and status:running";
        assert_eq!(
            crate::runs_filter::parse_filter(text).statuses,
            vec![RunStatus::Started]
        );
        assert_eq!(crate::runs_filter::parse_words(text), ["lobby"]);
        assert_eq!(
            crate::runs_filter::parse_filter("status:queued,running AND orders").statuses,
            vec![RunStatus::Queued, RunStatus::Started]
        );
        assert_eq!(
            crate::runs_filter::parse_words("status:queued,running AND orders"),
            ["orders"]
        );
    }

    #[test]
    fn runs_filter_parts() {
        let f =
            crate::runs_filter::parse_filter("failure running job:x tag:a=b partition:eu orders");
        assert_eq!(f.statuses, vec![RunStatus::Failure, RunStatus::Started]);
        assert_eq!(f.job_name.as_deref(), Some("x"));
        assert_eq!(
            f.tags,
            vec![
                ("a".to_owned(), "b".to_owned()),
                ("dagster/partition".to_owned(), "eu".to_owned())
            ]
        );
    }
}
