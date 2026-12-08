//! The assistant panel: state, answering tool requests, and screen context.
//!
//! The Bcode side lives in `bdag_assistant` (behind the `assistant`
//! feature). This module owns what only the app knows: what is on screen,
//! navigation, and the confirm-before-write path for the assistant's
//! mutating tools.

use std::fmt::Write as _;

use bdag_assistant_models::{
    AssistantEvent, HostQuery, HostRequest, ModelChoice, Screen, ScreenSummary, Target, Transcript,
    TurnContext,
};
use bdag_client::models::format::{ago, now};
use bdag_config::Config;
use bdag_theme::Tone;
use bmux_tui_runtime::Update;

use crate::actions::preview;
use crate::field::TextField;
use crate::msg::Msg;
use crate::state::{App, AssetTab, Focus};

/// Where the assistant connection stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Turned off in config or not built in.
    Off(String),
    /// Not started yet (starts when the panel first opens).
    Idle,
    /// Attaching to Bcode.
    Connecting,
    /// Ready, with the runtime description.
    Ready(String),
    /// Attaching failed.
    Unavailable(String),
}

/// Panel state.
#[derive(Debug)]
pub struct Panel {
    /// Shown.
    pub open: bool,
    /// Width in columns.
    pub width: u16,
    /// Connection.
    pub status: Status,
    /// The current conversation.
    pub transcript: Option<Transcript>,
    /// The message being typed.
    pub composer: TextField,
    /// Lines scrolled up from the bottom.
    pub scroll: usize,
    /// Models offered.
    pub models: Vec<ModelChoice>,
    /// Chosen model (None = Bcode's default).
    pub model: Option<usize>,
    /// Chosen reasoning effort (None = the model's default).
    pub effort: Option<String>,
    /// The model and effort remembered from earlier runs.
    pub remembered: crate::assistant_pick::Remembered,
    /// Saved conversations, as last listed.
    pub conversations: Vec<bdag_assistant_models::ConversationSummary>,
    /// The conversation a second delete press removes.
    pub delete_armed: Option<String>,
    /// Reasoning blocks unfolded (transcript item index).
    pub reasoning_open: std::collections::BTreeSet<usize>,
    /// Every reasoning block unfolded.
    pub show_reasoning: bool,
    /// The Bcode backend.
    #[cfg(feature = "assistant")]
    pub backend: Option<bdag_assistant::Assistant>,
}

impl Panel {
    /// A closed panel; `Off` when disabled in config or not built in.
    #[must_use]
    pub fn new(config: &Config) -> Self {
        let status = if config.assistant.disabled {
            Status::Off("disabled in config ([assistant] disabled = true)".to_owned())
        } else if cfg!(feature = "assistant") {
            Status::Idle
        } else {
            Status::Off("this build has no assistant (feature `assistant`)".to_owned())
        };
        Self {
            open: false,
            width: 64,
            status,
            transcript: None,
            composer: TextField::new("ask about what you see…"),
            scroll: 0,
            models: Vec::new(),
            model: None,
            effort: None,
            remembered: crate::assistant_pick::Remembered::default(),
            conversations: Vec::new(),
            delete_armed: None,
            reasoning_open: std::collections::BTreeSet::new(),
            show_reasoning: false,
            #[cfg(feature = "assistant")]
            backend: None,
        }
    }

    /// The chosen model.
    #[must_use]
    pub fn model_choice(&self) -> Option<ModelChoice> {
        self.model.and_then(|i| self.models.get(i)).cloned()
    }

    /// Whether a turn is running.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.transcript.as_ref().is_some_and(|t| t.turn_active)
    }

    /// The first pending permission request.
    #[must_use]
    pub fn pending_permission(&self) -> Option<String> {
        self.transcript
            .as_ref()
            .and_then(|t| t.pending_permissions.first().cloned())
    }
}

/// Bound a string to `max` bytes on a char boundary.
fn bounded(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

impl App {
    /// What is on screen, for the assistant.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one summary per tab reads best together
    pub fn screen_summary(&self) -> ScreenSummary {
        let now = now();
        let marked = self.marked_keys();
        let mut summary = ScreenSummary {
            env: self.env_name.clone(),
            protected: self.env.protected,
            read_only: self.read_only(),
            screen: Some(self.tab),
            selected: self.current_target(),
            marked_total: marked.len(),
            marked: marked.into_iter().take(30).collect(),
            recent: self
                .activity
                .iter()
                .map(|(at, what)| format!("{}: {what}", ago(*at, now)))
                .collect(),
            ..ScreenSummary::default()
        };
        match self.tab {
            Screen::Assets => {
                self.assets.filter.value().clone_into(&mut summary.filter);
                summary.detail = Some(self.assets.tab.label().to_lowercase());
                if let Some(graph) = self.graph() {
                    summary.visible = self
                        .assets
                        .visible
                        .iter()
                        .skip(self.assets.rows.offset())
                        .take(12)
                        .map(|i| {
                            let n = &graph.nodes()[*i];
                            format!("{} [{:?}]", n.asset_key, self.asset_status(&n.asset_key))
                        })
                        .collect();
                    if let Some(key) = &self.assets.detail_key
                        && let Some(node) = graph.get(key)
                    {
                        summary.facts.push(format!(
                            "group {} · location {} · partitioned {}",
                            node.group_name, node.repository.location.name, node.is_partitioned
                        ));
                        if let Some(info) = self.latest.get(key) {
                            summary.facts.push(format!("status {:?}", info.status()));
                            if let Some(m) = &info.latest_materialization {
                                summary.facts.push(format!(
                                    "last materialized {} (run {})",
                                    m.epoch_secs().map_or_default(|t| ago(t, now)),
                                    m.run_id
                                ));
                            }
                        }
                        if let Some(detail) = &self.assets.detail.data
                            && let Some(stats) = &detail.partition_stats
                        {
                            summary.facts.push(format!(
                                "partitions: {} materialized, {} failed, {} missing of {}",
                                stats.num_materialized,
                                stats.num_failed,
                                stats.num_missing(),
                                stats.num_partitions
                            ));
                        }
                        if self.assets.tab == AssetTab::Partitions
                            && let Some(parts) = &self.assets.partitions.data
                            && let Some(p) = parts.get(self.assets.partition_cursor)
                        {
                            summary
                                .facts
                                .push(format!("cursor on partition {} ({:?})", p.key, p.state));
                        }
                    }
                }
            }
            Screen::Runs => {
                self.runs.filter.value().clone_into(&mut summary.filter);
                if let Some(page) = &self.runs.page {
                    summary.detail = Some("run".to_owned());
                    if let Some(detail) = &page.detail.data {
                        let s = &detail.summary;
                        summary.facts.push(format!(
                            "run {} {} target {} launched by {}",
                            s.run_id,
                            s.status.label(),
                            s.target(),
                            s.launched_by()
                        ));
                        for step in detail
                            .step_stats
                            .iter()
                            .filter(|s| s.status == Some(bdag_client::models::StepStatus::Failure))
                        {
                            summary.facts.push(format!("failed step {}", step.step_key));
                        }
                    }
                    if let Some(step) = &page.step {
                        summary.facts.push(format!("log filtered to step {step}"));
                    }
                } else if let Some(runs) = &self.runs.list.data {
                    summary.visible = self
                        .visible_runs()
                        .into_iter()
                        .skip(self.runs.rows.offset())
                        .take(12)
                        .filter_map(|i| runs.get(i))
                        .map(|r| {
                            format!(
                                "{} {} {} {}",
                                &r.run_id[..8.min(r.run_id.len())],
                                r.status.label(),
                                r.target(),
                                ago(r.creation_time, now)
                            )
                        })
                        .collect();
                }
            }
            Screen::Automation => {
                self.automation
                    .filter
                    .value()
                    .clone_into(&mut summary.filter);
                if let Some(i) = self.selected_instigator() {
                    summary.facts.push(format!(
                        "{:?} {} in {} is {:?}",
                        i.kind, i.name, i.address.location, i.status
                    ));
                    if let Some(t) = i.last_tick() {
                        summary.facts.push(format!(
                            "last tick {:?} {}{}",
                            t.status,
                            ago(t.timestamp, now),
                            t.skip_reason.as_ref().map_or_default(|r| format!(": {r}"))
                        ));
                    }
                }
            }
            Screen::Backfills => {
                if let Some(b) = self.selected_backfill() {
                    let (done, failed, running, total) = b.progress();
                    summary.facts.push(format!(
                        "backfill {} {} — {done}/{total} done, {failed} failed, {running} running",
                        b.id,
                        b.status.label()
                    ));
                }
            }
            Screen::Locations => {
                if let Some(l) = self.selected_location() {
                    summary.facts.push(format!(
                        "location {} {}",
                        l.name,
                        if l.loading {
                            "loading"
                        } else if l.error.is_some() {
                            "failed to load"
                        } else {
                            "loaded"
                        }
                    ));
                }
            }
        }
        summary
    }

    /// Focused text for this turn: the error or log lines in view.
    #[must_use]
    pub fn focus_text(&self) -> Option<String> {
        if self.tab != Screen::Runs {
            return None;
        }
        let page = self.runs.page.as_ref()?;
        let filtered = page.filtered();
        let start = page.log_cursor.saturating_sub(page.log_rows / 2);
        let mut out = String::new();
        for i in filtered.iter().skip(start).take(page.log_rows.max(10)) {
            let e = &page.events[*i];
            let _ = writeln!(
                out,
                "{} {} {}",
                e.level.label(),
                e.step_key.as_deref().unwrap_or("-"),
                e.message
            );
            if let Some(error) = &e.error {
                out.push_str(&error.full_message());
                out.push('\n');
            }
        }
        (!out.is_empty()).then(|| bounded(&out, 6 * 1024))
    }

    /// Context for a turn.
    #[must_use]
    pub fn turn_context(&self) -> TurnContext {
        TurnContext {
            screen: self.screen_summary(),
            focus: self.focus_text(),
        }
    }

    /// Answer a tool's request.
    pub fn answer_host(&mut self, request: HostRequest) -> Update<Msg> {
        let HostRequest { query, reply } = request;
        match query {
            HostQuery::Screen => {
                let value = serde_json::to_value(self.screen_summary()).map_err(|e| e.to_string());
                let _ = reply.send(value);
                Update::none()
            }
            HostQuery::Open(target) => {
                let described = describe(&target);
                let update = self.open_target(target);
                let _ = reply.send(Ok(serde_json::json!({ "opened": described })));
                update
            }
            HostQuery::Preview(action) => {
                let _ = reply.send(
                    preview(self, &action)
                        .map(|p| serde_json::json!({ "title": p.title, "details": p.lines })),
                );
                Update::none()
            }
            HostQuery::Act(action) => {
                // Make sure the user sees the confirm modal.
                self.assistant.open = true;
                self.request_action(action, Some(reply))
            }
            HostQuery::Launch(request) => self.launch_for_assistant(request, reply),
        }
    }

    /// Toggle the panel (starting the assistant on first open).
    pub fn toggle_assistant(&mut self) -> Update<Msg> {
        self.assistant.open = !self.assistant.open;
        if self.assistant.open {
            self.focus = Focus::Assistant;
            self.start_assistant()
        } else {
            if self.focus == Focus::Assistant {
                self.focus = Focus::List;
            }
            Update::redraw()
        }
    }

    /// Handle an assistant event.
    pub fn on_assistant_event(&mut self, event: AssistantEvent) -> Update<Msg> {
        match event {
            AssistantEvent::Ready { runtime, models } => {
                self.assistant.status = Status::Ready(runtime);
                self.assistant.models = models;
                self.restore_model();
                Update::redraw()
            }
            AssistantEvent::Unavailable(reason) => {
                self.assistant.status = Status::Unavailable(reason);
                Update::redraw()
            }
            AssistantEvent::Transcript(transcript) => {
                let became_pending =
                    !transcript.pending_permissions.is_empty()
                        && self.assistant.transcript.as_ref().is_none_or(|t| {
                            t.pending_permissions != transcript.pending_permissions
                        });
                // Folds belong to one conversation.
                if self
                    .assistant
                    .transcript
                    .as_ref()
                    .is_none_or(|t| t.session_id != transcript.session_id)
                {
                    self.assistant.reasoning_open.clear();
                }
                self.assistant.transcript = Some(transcript);
                if became_pending {
                    self.assistant.open = true;
                    self.focus = Focus::Assistant;
                }
                Update::redraw()
            }
            AssistantEvent::Conversations(list) => self.conversations_arrived(list),
            AssistantEvent::Host(request) => self.answer_host(request),
            AssistantEvent::ClaimLost(id) => {
                self.toast(
                    Tone::Warning,
                    format!("Conversation {id} was taken by another window"),
                );
                Update::redraw()
            }
            AssistantEvent::Error(e) => {
                self.toast(Tone::Error, format!("Assistant: {e}"));
                Update::redraw()
            }
        }
    }
}

/// A short description of a target.
#[must_use]
pub fn describe(target: &Target) -> String {
    match target {
        Target::Asset { key } => format!("asset {key}"),
        Target::Run { run_id } => format!("run {run_id}"),
        Target::Instigator { name, .. } => format!("instigator {name}"),
        Target::Backfill { id } => format!("backfill {id}"),
        Target::Location { name } => format!("location {name}"),
        Target::Screen { screen, filter } => format!(
            "{screen:?} tab{}",
            filter
                .as_ref()
                .map_or_default(|f| format!(" filtered to {f}"))
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_respects_char_boundaries() {
        assert_eq!(bounded("héllo", 2), "h…");
        assert_eq!(bounded("abc", 10), "abc");
    }
}
