//! Input handling and message application.

use bdag_assistant_models::{AppAction, Screen, Target};
use bdag_client::models::{InstigationStatus, PartitionState, RunStatus};
use bdag_graph::{AssetGraph, fuzzy_score};
use bdag_theme::{Theme, Tone};
use bmux_keyboard::{KeyCode, KeyStroke};
use bmux_tui::event::Event;
use bmux_tui_runtime::Update;

use crate::commands::Command;
use crate::field::FieldOutcome;
use crate::msg::Msg;
use crate::state::{
    App, AssetTab, Focus, Modal, PaletteItem, PaletteTarget, RunPane, Scope, Stream, TABS,
};
use crate::view;

/// Ticks per second (the ticker runs every 125 ms).
pub const TICKS_PER_SEC: u64 = 8;

fn ctrl(key: KeyStroke, c: char) -> bool {
    key.modifiers.ctrl && key.key == KeyCode::Char(c)
}

/// The stroke with Shift+letter as the uppercase character (Ctrl and Alt
/// chords stay canonical).
const fn typed(key: KeyStroke) -> KeyStroke {
    match key.key {
        KeyCode::Char(c)
            if key.modifiers.shift
                && !key.modifiers.ctrl
                && !key.modifiers.alt
                && c.is_ascii_lowercase() =>
        {
            KeyStroke {
                key: KeyCode::Char(c.to_ascii_uppercase()),
                ..key
            }
        }
        _ => key,
    }
}

fn plain(key: KeyStroke, c: char) -> bool {
    !key.modifiers.ctrl && !key.modifiers.alt && key.key == KeyCode::Char(c)
}

/// Movement keys → row delta (`None` for non-movement keys).
fn movement(key: KeyStroke, page: usize) -> Option<isize> {
    let page = isize::try_from(page.max(1)).unwrap_or(10);
    match key.key {
        KeyCode::Down => Some(1),
        KeyCode::Up => Some(-1),
        KeyCode::Char('j') if !key.modifiers.ctrl && !key.modifiers.alt => Some(1),
        KeyCode::Char('k') if !key.modifiers.ctrl && !key.modifiers.alt => Some(-1),
        KeyCode::PageDown => Some(page),
        KeyCode::PageUp => Some(-page),
        KeyCode::Char('d') if key.modifiers.ctrl => Some(page / 2),
        KeyCode::Char('u') if key.modifiers.ctrl => Some(-page / 2),
        KeyCode::Char('g') if !key.modifiers.ctrl && !key.modifiers.alt => Some(isize::MIN / 2),
        KeyCode::Home => Some(isize::MIN / 2),
        KeyCode::End | KeyCode::Char('G') => Some(isize::MAX / 2),
        _ => None,
    }
}

/// Move a plain cursor within `len`.
fn step_cursor(cursor: &mut usize, delta: isize, len: usize) {
    if len == 0 {
        *cursor = 0;
        return;
    }
    let max = isize::try_from(len - 1).unwrap_or(isize::MAX);
    let next = isize::try_from(*cursor).unwrap_or(0).saturating_add(delta);
    *cursor = usize::try_from(next.clamp(0, max)).unwrap_or(0);
}

impl App {
    /// Handle a runtime message.
    #[allow(clippy::too_many_lines)] // one match over every message kind
    pub fn on_message(&mut self, msg: Msg) -> Update<Msg> {
        match msg {
            Msg::Start => self.start(),
            Msg::Appearance => self.appearance_changed(),
            Msg::Tick => self.on_tick(),
            Msg::InputError(_) => Update::none(),
            Msg::Version(result) => {
                if let Err(e) = &result {
                    self.toast(Tone::Error, format!("Cannot reach {}: {e}", self.env_name));
                }
                self.version.finish(result);
                Update::redraw()
            }
            Msg::Locations(result) => {
                self.locations.finish(result);
                Update::redraw()
            }
            Msg::GraphLayout(visible, layout) => self.graph_layout_done(visible, layout),
            Msg::Graph(result) => {
                match result {
                    Ok(nodes) => {
                        self.graph
                            .finish(Ok(std::sync::Arc::new(AssetGraph::new(nodes))));
                    }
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
            Msg::AssetPartitions(key, result) => {
                if self.assets.detail_key.as_ref() == Some(&key) {
                    self.assets.partitions.finish(result);
                    let len = self.assets.partitions.data.as_ref().map_or(0, Vec::len);
                    self.assets.partition_cursor =
                        self.assets.partition_cursor.min(len.saturating_sub(1));
                }
                Update::redraw()
            }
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
                if let Some(target @ Target::Run { .. }) = self.pending_open.take() {
                    return self.go(target);
                }
                self.after_run_selection()
            }
            Msg::RunDetail(run_id, result) => {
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
                Update::redraw()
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
                reply,
            } => self.action_done(&action, &result, reply),
            Msg::Assistant(event) => self.on_assistant_event(event),
            #[cfg(feature = "assistant")]
            Msg::AssistantAttached(result) => self.assistant_attached(result),
        }
    }

    /// Advance animations and periodic refreshes.
    pub fn on_tick(&mut self) -> Update<Msg> {
        self.tick += 1;
        self.since_refresh += 1;
        self.since_log_poll += 1;
        let before = self.toasts.len();
        let tick = self.tick;
        self.toasts.retain(|t| t.expires_at > tick);
        let mut update = if before != self.toasts.len() || self.busy() || self.assistant.busy() {
            Update::redraw()
        } else {
            Update::none()
        };
        update = update.merge(self.graph_tick());
        if self.since_log_poll >= self.config.ui.log_poll_secs.max(1) * TICKS_PER_SEC {
            self.since_log_poll = 0;
            update = update.merge(self.poll_run_logs());
        }
        if self.since_refresh >= self.config.ui.refresh_secs.max(5) * TICKS_PER_SEC {
            self.since_refresh = 0;
            if self.modal.is_none() {
                update = update.merge(self.reload_current());
                if self.tab != Screen::Runs {
                    // The header's active-run count stays fresh everywhere.
                    update = update.merge(self.reload_runs());
                }
            }
        }
        update
    }

    /// Handle a terminal event. Returns `None` to quit.
    pub fn on_event(&mut self, event: &Event) -> Option<Update<Msg>> {
        match event {
            Event::Key(key) => self.on_key(*key),
            Event::Paste(text) => Some(self.on_paste(text)),
            Event::Mouse(mouse) => {
                let (consumed, hover) = self.on_pane_mouse(mouse);
                Some(consumed.unwrap_or_else(|| {
                    self.on_graph_mouse(mouse)
                        .unwrap_or_else(|| self.on_mouse(mouse))
                        .merge(hover)
                }))
            }
            Event::Resize(_) => Some(Update::redraw()),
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

    fn active_field(&mut self) -> Option<&mut crate::field::TextField> {
        match &mut self.modal {
            Some(Modal::Palette { query, .. }) => return Some(query),
            Some(Modal::Confirm(confirm)) => return confirm.typed.as_mut(),
            Some(Modal::Partition { field, .. }) => return Some(field),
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
    fn after_field_change(&mut self) -> Update<Msg> {
        if matches!(self.modal, Some(Modal::Palette { .. })) {
            self.refresh_palette();
            return Update::redraw();
        }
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

    /// Handle a key as if typed (commands, clicks on key hints).
    pub fn dispatch_key(&mut self, stroke: KeyStroke) -> Update<Msg> {
        self.on_key(stroke).unwrap_or_else(Update::exit)
    }

    #[allow(clippy::too_many_lines)] // the global dispatch table reads best in one place
    fn on_key(&mut self, stroke: KeyStroke) -> Option<Update<Msg>> {
        // bmux reports Shift+letter as the lowercase letter with Shift; the
        // bindings and text fields here want the character typed. The
        // assistant gets the canonical stroke, which Bcode expects.
        let key = typed(stroke);
        if ctrl(key, 'c') {
            return None;
        }
        if self.modal.is_some() {
            return Some(self.on_modal_key(key));
        }
        if ctrl(key, 'k') {
            return Some(self.toggle_assistant());
        }
        if self.focus == Focus::Assistant
            && self.assistant.open
            && let Some(update) = self.on_assistant_key(stroke)
        {
            return Some(update);
        }
        if let Some(update) = self.on_editing_key(key) {
            return Some(update);
        }
        // `ctrl+w` chords: window commands on the focused pane.
        if self.panes.chord {
            return Some(self.window_chord(key));
        }
        if ctrl(key, 'w') {
            self.panes.chord = true;
            return Some(Update::redraw());
        }

        // Global keys.
        match key.key {
            KeyCode::Char('q') if !key.modifiers.ctrl => return None,
            KeyCode::Char(c @ '1'..='5') if !key.modifiers.ctrl && !key.modifiers.alt => {
                let index = (c as usize) - ('1' as usize);
                let screen = TABS[index];
                return Some(self.switch_tab(screen));
            }
            KeyCode::Char(':') => return Some(self.open_palette()),
            KeyCode::Char('p') if key.modifiers.ctrl => return Some(self.open_palette()),
            KeyCode::Char('?') => {
                self.modal = Some(Modal::Help { scroll: 0 });
                return Some(Update::redraw());
            }
            KeyCode::Char('E') => {
                let current = self
                    .config
                    .env
                    .keys()
                    .position(|k| *k == self.env_name)
                    .unwrap_or(0);
                let rows = bmux_tui_components::uniform_list::UniformListState {
                    selected: current,
                    ..Default::default()
                };
                self.modal = Some(Modal::Env { rows });
                return Some(Update::redraw());
            }
            KeyCode::Char('T') => return Some(self.open_appearance()),
            KeyCode::Char('r') if !key.modifiers.ctrl => {
                self.toast(Tone::Info, "Refreshing…");
                return Some(self.reload_current());
            }
            KeyCode::Char('R') if self.tab == Screen::Assets => {
                self.toast(Tone::Info, "Reloading the asset graph…");
                return Some(self.reload_graph().merge(self.reload_locations()));
            }
            KeyCode::Char('o') if key.modifiers.ctrl => return Some(self.go_back()),
            KeyCode::Char('[') => return Some(self.go_back()),
            KeyCode::Char(']') => return Some(self.go_forward()),
            KeyCode::Char('o') if !key.modifiers.alt => return Some(self.open_in_browser()),
            KeyCode::Char('y') => return Some(self.yank()),
            KeyCode::Tab => return Some(self.cycle_focus(!key.modifiers.shift)),
            _ => {}
        }

        Some(match self.tab {
            Screen::Assets => self.on_assets_key(key),
            Screen::Runs => self.on_runs_key(key),
            Screen::Automation => self.on_automation_key(key),
            Screen::Backfills => self.on_backfills_key(key),
            Screen::Locations => self.on_locations_key(key),
        })
    }

    /// Keys while a filter or search field is focused.
    fn on_editing_key(&mut self, key: KeyStroke) -> Option<Update<Msg>> {
        if !self.editing() || self.focus == Focus::Assistant {
            return None;
        }
        match key.key {
            KeyCode::Escape => {
                if let Some(field) = self.active_field() {
                    field.clear();
                }
                let update = self.after_field_change();
                self.stop_editing();
                Some(update.merge(Update::redraw()))
            }
            KeyCode::Enter | KeyCode::Down => {
                self.stop_editing();
                Some(Update::redraw())
            }
            _ => {
                let field = self.active_field()?;
                match field.handle_key(key) {
                    FieldOutcome::Changed => Some(self.after_field_change()),
                    FieldOutcome::Ignored => Some(Update::none()),
                }
            }
        }
    }

    const fn stop_editing(&mut self) {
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

    fn cycle_focus(&mut self, forward: bool) -> Update<Msg> {
        let mut order = Vec::new();
        if self.tab == Screen::Assets && self.layout_has_sidebar() {
            order.push(Focus::Sidebar);
        }
        if !(self.tab == Screen::Runs && self.runs.page.is_some()) {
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
        if self.tab == Screen::Runs
            && let Some(page) = self.runs.page.as_mut()
            && self.focus == Focus::Detail
        {
            page.pane = match page.pane {
                RunPane::Steps => RunPane::Logs,
                RunPane::Logs => RunPane::Steps,
            };
        }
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

    fn on_assets_key(&mut self, key: KeyStroke) -> Update<Msg> {
        if plain(key, 'V') {
            return self.toggle_graph();
        }
        // The multi-selection, from the list or the graph.
        if self.focus != Focus::Detail && self.focus != Focus::Sidebar {
            match key.key {
                KeyCode::Char(' ') => return self.toggle_mark_cursor(),
                KeyCode::Char('S') => return self.mark_range_cursor(),
                KeyCode::Char('{') => return self.mark_lineage(true),
                KeyCode::Char('}') => return self.mark_lineage(false),
                KeyCode::Char('O') if !self.assets.marked.is_empty() => {
                    return self.show_only_marked();
                }
                KeyCode::Escape
                    if !self.assets.marked.is_empty() && !self.assets.graph.detail_open =>
                {
                    return self.clear_marks();
                }
                _ => {}
            }
        }
        if let Some(update) = self.on_graph_key(key) {
            return update;
        }
        if let Some(delta) = movement(key, self.viewport_rows) {
            return self.move_focused(delta);
        }
        if plain(key, '/') {
            self.assets.filter_editing = true;
            self.focus = Focus::List;
            return Update::redraw();
        }
        match self.focus {
            Focus::Sidebar => match key.key {
                KeyCode::Enter | KeyCode::Char(' ' | 'l') | KeyCode::Right => {
                    let entries = view::assets::sidebar_entries(self);
                    if let Some(entry) = entries.get(self.assets.sidebar.selected) {
                        self.assets.scope = entry.scope.clone();
                        self.assets.rows.selected = 0;
                        if key.key == KeyCode::Enter || key.key == KeyCode::Right {
                            self.focus = Focus::List;
                        }
                        return self.recompute_assets();
                    }
                    Update::none()
                }
                KeyCode::Escape => {
                    self.assets.scope = Scope::All;
                    self.recompute_assets()
                }
                _ => Update::none(),
            },
            Focus::List | Focus::Assistant => match key.key {
                KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                    self.focus = Focus::Detail;
                    Update::redraw()
                }
                KeyCode::Left | KeyCode::Char('h') if self.layout_has_sidebar() => {
                    self.focus = Focus::Sidebar;
                    Update::redraw()
                }
                KeyCode::Escape => {
                    if !self.assets.filter.is_empty() || self.assets.scope != Scope::All {
                        self.assets.filter.clear();
                        self.assets.scope = Scope::All;
                        return self.recompute_assets();
                    }
                    Update::none()
                }
                _ => self.asset_action_key(key),
            },
            Focus::Detail => match key.key {
                KeyCode::Escape => {
                    self.focus = Focus::List;
                    Update::redraw()
                }
                KeyCode::Left | KeyCode::Char('h') if self.assets.tab != AssetTab::Partitions => {
                    if self.assets.tab == AssetTab::Lineage && key.key == KeyCode::Char('h') {
                        return self.lineage_collapse();
                    }
                    self.cycle_asset_tab(false)
                }
                KeyCode::Right | KeyCode::Char('l') if self.assets.tab != AssetTab::Partitions => {
                    if self.assets.tab == AssetTab::Lineage && key.key == KeyCode::Char('l') {
                        return self.lineage_expand();
                    }
                    self.cycle_asset_tab(true)
                }
                KeyCode::Char('<') => self.cycle_asset_tab(false),
                KeyCode::Char('>') => self.cycle_asset_tab(true),
                KeyCode::Left | KeyCode::Char('h') if self.assets.tab == AssetTab::Partitions => {
                    self.move_partition(-1)
                }
                KeyCode::Right | KeyCode::Char('l') if self.assets.tab == AssetTab::Partitions => {
                    self.move_partition(1)
                }
                KeyCode::Enter => self.asset_detail_enter(),
                KeyCode::Char(' ') if self.assets.tab == AssetTab::Lineage => self.lineage_toggle(),
                _ => self.asset_action_key(key),
            },
        }
    }

    fn cycle_asset_tab(&mut self, forward: bool) -> Update<Msg> {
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
        if tab == AssetTab::Partitions
            && self.assets.partitions.data.is_none()
            && !self.assets.partitions.loading
            && let Some(key) = self.assets.detail_key.clone()
        {
            return self.load_partitions(key);
        }
        Update::redraw()
    }

    /// Keys that act on the selected asset from list or detail.
    fn asset_action_key(&mut self, key: KeyStroke) -> Update<Msg> {
        match key.key {
            KeyCode::Char('i') => self.set_asset_tab(AssetTab::Overview),
            KeyCode::Char('L') => self.set_asset_tab(AssetTab::Lineage),
            KeyCode::Char('P') => self.set_asset_tab(AssetTab::Partitions),
            KeyCode::Char('v') => self.set_asset_tab(AssetTab::Events),
            KeyCode::Char('m') if !self.assets.marked.is_empty() => self.materialize_marked(),
            KeyCode::Char('m') => self.materialize_selected(),
            KeyCode::Char('f') if self.assets.tab == AssetTab::Partitions => {
                self.backfill_partitions(&[PartitionState::Failed])
            }
            KeyCode::Char('B') if self.assets.tab == AssetTab::Partitions => {
                self.backfill_partitions(&[PartitionState::Failed, PartitionState::Missing])
            }
            KeyCode::Char('u') => {
                // Upstream-of selection.
                self.selected_asset()
                    .cloned()
                    .map_or_else(Update::none, |k| {
                        self.go(Target::Screen {
                            screen: Screen::Assets,
                            filter: Some(format!("*key:{}", k.to_slash())),
                        })
                    })
            }
            KeyCode::Char('D') => self
                .selected_asset()
                .cloned()
                .map_or_else(Update::none, |k| {
                    self.go(Target::Screen {
                        screen: Screen::Assets,
                        filter: Some(format!("key:{}+*", k.to_slash())),
                    })
                }),
            KeyCode::Char('n') => self.asset_runs(),
            _ => Update::none(),
        }
    }

    /// Runs that materialized the selected asset.
    fn asset_runs(&mut self) -> Update<Msg> {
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

    fn materialize_selected(&mut self) -> Update<Msg> {
        let Some(key) = self.selected_asset().cloned() else {
            return Update::none();
        };
        let partitioned = self
            .graph()
            .and_then(|g| g.get(&key))
            .is_some_and(|n| n.is_partitioned);
        let partition = if partitioned {
            if self.assets.tab != AssetTab::Partitions || self.assets.partitions.data.is_none() {
                self.toast(
                    Tone::Info,
                    "Partitioned: pick a partition on the Partitions tab, then press m",
                );
                self.focus = Focus::Detail;
                return self.set_asset_tab(AssetTab::Partitions);
            }
            self.assets
                .partitions
                .data
                .as_ref()
                .and_then(|p| p.get(self.assets.partition_cursor))
                .map(|p| p.key.clone())
        } else {
            None
        };
        self.request_action(
            AppAction::Materialize {
                assets: vec![key.to_slash()],
                partition,
            },
            None,
        )
    }

    fn backfill_partitions(&mut self, states: &[PartitionState]) -> Update<Msg> {
        let Some(key) = self.selected_asset().cloned() else {
            return Update::none();
        };
        let Some(parts) = &self.assets.partitions.data else {
            return Update::none();
        };
        let keys: Vec<String> = parts
            .iter()
            .filter(|p| states.contains(&p.state))
            .map(|p| p.key.clone())
            .collect();
        if keys.is_empty() {
            self.toast(Tone::Info, "No partitions in that state");
            return Update::redraw();
        }
        self.request_action(
            AppAction::Backfill {
                assets: vec![key.to_slash()],
                partitions: keys,
            },
            None,
        )
    }

    fn move_asset_detail(&mut self, delta: isize) -> Update<Msg> {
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
        }
    }

    fn move_partition(&mut self, delta: isize) -> Update<Msg> {
        let len = self.assets.partitions.data.as_ref().map_or(0, Vec::len);
        step_cursor(&mut self.assets.partition_cursor, delta, len);
        Update::redraw()
    }

    fn asset_detail_enter(&mut self) -> Update<Msg> {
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

    fn lineage_toggle(&mut self) -> Update<Msg> {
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

    fn lineage_expand(&mut self) -> Update<Msg> {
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

    fn lineage_collapse(&mut self) -> Update<Msg> {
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

    fn on_runs_key(&mut self, key: KeyStroke) -> Update<Msg> {
        if self.runs.page.is_some() {
            return self.on_run_page_key(key);
        }
        if let Some(delta) = movement(key, self.viewport_rows) {
            return self.move_focused(delta);
        }
        match key.key {
            KeyCode::Char('/') => {
                self.runs.filter_editing = true;
                Update::redraw()
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self
                .selected_run()
                .map(|r| r.run_id.clone())
                .map_or_else(Update::none, |run_id| {
                    self.open_target(Target::Run { run_id })
                }),
            KeyCode::Char('f') => {
                let text = self.runs.filter.value().to_owned();
                let next = if text.split_whitespace().any(|w| w == "failure") {
                    text.split_whitespace()
                        .filter(|w| *w != "failure")
                        .collect::<Vec<_>>()
                        .join(" ")
                } else {
                    format!("{text} failure").trim().to_owned()
                };
                self.runs.filter.set(&next);
                self.runs.rows.selected = 0;
                self.reload_runs()
            }
            KeyCode::Escape if !self.runs.filter.is_empty() => {
                self.runs.filter.clear();
                self.runs.rows.selected = 0;
                self.reload_runs()
            }
            _ => self.run_action_key(key, self.selected_run().map(|r| r.run_id.clone())),
        }
    }

    fn run_action_key(&mut self, key: KeyStroke, run_id: Option<String>) -> Update<Msg> {
        let Some(run_id) = run_id else {
            return Update::none();
        };
        match key.key {
            KeyCode::Char('R') => self.request_action(
                AppAction::Reexecute {
                    run_id,
                    all_steps: false,
                },
                None,
            ),
            KeyCode::Char('A') => self.request_action(
                AppAction::Reexecute {
                    run_id,
                    all_steps: true,
                },
                None,
            ),
            KeyCode::Char('X') => self.request_action(AppAction::Terminate { run_id }, None),
            _ => Update::none(),
        }
    }

    fn move_run_page(&mut self, delta: isize) {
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
        match page.pane {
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

    #[allow(clippy::too_many_lines)] // the run page's key table reads best in one place
    fn on_run_page_key(&mut self, key: KeyStroke) -> Update<Msg> {
        if let Some(delta) = movement(key, self.runs.page.as_ref().map_or(10, |p| p.log_rows)) {
            self.move_run_page(delta);
            return Update::redraw();
        }
        let run_id = self.runs.page.as_ref().map(|p| p.run_id.clone());
        let Some(page) = self.runs.page.as_mut() else {
            return Update::none();
        };
        match key.key {
            KeyCode::Escape => {
                if page.compute.is_some() {
                    page.compute = None;
                    return Update::redraw();
                }
                if !page.search.is_empty() {
                    page.search.clear();
                    return Update::redraw();
                }
                self.runs.page = None;
                self.focus = Focus::List;
                self.after_run_selection()
            }
            KeyCode::Char('/') => {
                page.search_editing = true;
                Update::redraw()
            }
            KeyCode::Char('F') => {
                page.follow = !page.follow;
                if page.follow {
                    page.log_cursor = page.filtered().len().saturating_sub(1);
                }
                Update::redraw()
            }
            KeyCode::Char('e') => {
                page.errors_only = !page.errors_only;
                page.log_cursor = 0;
                Update::redraw()
            }
            KeyCode::Char('-') => {
                use bdag_client::models::LogLevel;
                page.level = match page.level {
                    LogLevel::Debug => LogLevel::Info,
                    LogLevel::Info => LogLevel::Warning,
                    LogLevel::Warning => LogLevel::Error,
                    _ => LogLevel::Debug,
                };
                page.log_cursor = 0;
                Update::redraw()
            }
            KeyCode::Char('s') => {
                page.stream = match page.stream {
                    Stream::Stdout => Stream::Stderr,
                    Stream::Stderr => Stream::Stdout,
                };
                page.compute_scroll = 0;
                Update::redraw()
            }
            KeyCode::Char('c') => self.load_compute(),
            KeyCode::Char('h') | KeyCode::Left => {
                page.pane = RunPane::Steps;
                Update::redraw()
            }
            KeyCode::Char('l') | KeyCode::Right => {
                page.pane = RunPane::Logs;
                Update::redraw()
            }
            KeyCode::Enter => {
                if page.pane == RunPane::Steps {
                    page.pane = RunPane::Logs;
                    return Update::redraw();
                }
                let filtered = page.filtered();
                let Some(index) = filtered.get(page.log_cursor).copied() else {
                    return Update::none();
                };
                let event = page.events[index].clone();
                let mut lines: Vec<String> = event.message.lines().map(str::to_owned).collect();
                if let Some(error) = &event.error {
                    lines.push(String::new());
                    lines.extend(error.message.lines().map(str::to_owned));
                    for frame in &error.stack {
                        lines.extend(frame.trim_end().lines().map(str::to_owned));
                    }
                    for link in &error.error_chain {
                        lines.push(String::new());
                        lines.push("The above exception was caused by:".to_owned());
                        lines.extend(link.error.message.lines().map(str::to_owned));
                        for frame in &link.error.stack {
                            lines.extend(frame.trim_end().lines().map(str::to_owned));
                        }
                    }
                }
                self.modal = Some(Modal::Text {
                    title: format!(
                        "{} · {}",
                        event.kind(),
                        event.step_key.as_deref().unwrap_or("run")
                    ),
                    lines,
                    scroll: 0,
                });
                Update::redraw()
            }
            KeyCode::Char('C') => {
                let yaml = page
                    .detail
                    .data
                    .as_ref()
                    .map_or_default(|d| d.run_config_yaml.clone());
                self.modal = Some(Modal::Text {
                    title: "Run config".to_owned(),
                    lines: yaml.lines().map(str::to_owned).collect(),
                    scroll: 0,
                });
                Update::redraw()
            }
            KeyCode::Char('p') => {
                // Parent run.
                let parent = page
                    .detail
                    .data
                    .as_ref()
                    .and_then(|d| d.summary.parent_run_id.clone());
                parent.map_or_else(Update::none, |run_id| {
                    self.open_target(Target::Run { run_id })
                })
            }
            _ => self.run_action_key(key, run_id),
        }
    }

    // -- Automation, backfills, locations ---------------------------------

    fn on_automation_key(&mut self, key: KeyStroke) -> Update<Msg> {
        if let Some(delta) = movement(key, self.viewport_rows) {
            return self.move_focused(delta);
        }
        match key.key {
            KeyCode::Char('/') => {
                self.automation.filter_editing = true;
                self.focus = Focus::List;
                Update::redraw()
            }
            KeyCode::Escape | KeyCode::Left | KeyCode::Char('h') if self.focus == Focus::Detail => {
                self.focus = Focus::List;
                Update::redraw()
            }
            KeyCode::Escape if !self.automation.filter.is_empty() => {
                self.automation.filter.clear();
                self.after_instigator_selection()
            }
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Enter if self.focus == Focus::List => {
                self.focus = Focus::Detail;
                Update::redraw()
            }
            KeyCode::Enter => self.open_tick(),
            KeyCode::Char(' ') => {
                let Some(i) = self.selected_instigator() else {
                    return Update::none();
                };
                let action = AppAction::SetInstigator {
                    name: i.name.clone(),
                    location: Some(i.address.location.clone()),
                    running: i.status != InstigationStatus::Running,
                };
                self.request_action(action, None)
            }
            KeyCode::Char('n') => {
                // Runs launched by this instigator.
                let Some(i) = self.selected_instigator() else {
                    return Update::none();
                };
                let tag = match i.kind {
                    bdag_client::models::InstigationType::Schedule => "dagster/schedule_name",
                    _ => "dagster/sensor_name",
                };
                let filter = format!("tag:{tag}={}", i.name);
                self.go(Target::Screen {
                    screen: Screen::Runs,
                    filter: Some(filter),
                })
            }
            _ => Update::none(),
        }
    }

    fn open_tick(&mut self) -> Update<Msg> {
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

    fn on_backfills_key(&mut self, key: KeyStroke) -> Update<Msg> {
        if let Some(delta) = movement(key, self.viewport_rows) {
            return self.move_focused(delta);
        }
        let Some(id) = self.selected_backfill().map(|b| b.id.clone()) else {
            return Update::none();
        };
        match key.key {
            KeyCode::Enter => self.go(Target::Screen {
                screen: Screen::Runs,
                filter: Some(format!("tag:dagster/backfill={id}")),
            }),
            KeyCode::Char('R') => self.request_action(AppAction::RetryBackfill { id }, None),
            KeyCode::Char('X') => self.request_action(AppAction::CancelBackfill { id }, None),
            _ => Update::none(),
        }
    }

    fn on_locations_key(&mut self, key: KeyStroke) -> Update<Msg> {
        if let Some(delta) = movement(key, self.viewport_rows) {
            return self.move_focused(delta);
        }
        let Some(location) = self.selected_location().cloned() else {
            return Update::none();
        };
        match key.key {
            KeyCode::Enter => {
                if let Some(error) = &location.error {
                    let mut lines: Vec<String> =
                        error.full_message().lines().map(str::to_owned).collect();
                    for frame in &error.stack {
                        lines.extend(frame.trim_end().lines().map(str::to_owned));
                    }
                    self.modal = Some(Modal::Text {
                        title: format!("{} failed to load", location.name),
                        lines,
                        scroll: 0,
                    });
                    return Update::redraw();
                }
                self.go(Target::Screen {
                    screen: Screen::Assets,
                    filter: Some(format!("code_location:{}", location.name)),
                })
            }
            KeyCode::Char('L') => self.request_action(
                AppAction::ReloadLocation {
                    name: location.name,
                },
                None,
            ),
            _ => Update::none(),
        }
    }

    // -- Modals -----------------------------------------------------------

    #[allow(clippy::too_many_lines)] // one table for every modal
    fn on_modal_key(&mut self, key: KeyStroke) -> Update<Msg> {
        let layout_items = if matches!(self.modal, Some(Modal::Layout { .. })) {
            self.layout_rows()
        } else {
            Vec::new()
        };
        let Some(modal) = self.modal.as_mut() else {
            return Update::none();
        };
        match modal {
            Modal::Appearance(_) => self.appearance_key(key),
            Modal::Partition { .. } => self.partition_key(key),
            Modal::Layout { rows } => {
                let items = layout_items;
                if let Some(delta) = movement(key, 10) {
                    rows.move_by(delta, items.len(), 10);
                    return Update::redraw();
                }
                match key.key {
                    KeyCode::Enter | KeyCode::Char(' ') => {
                        let row = items.get(rows.selected).copied();
                        row.map_or_else(Update::none, |row| self.layout_row(row))
                    }
                    _ => {
                        self.modal = None;
                        Update::redraw()
                    }
                }
            }
            Modal::Help { scroll } => {
                if let Some(delta) = movement(key, 20) {
                    step_cursor(scroll, delta, view::modals::help_lines().len());
                    return Update::redraw();
                }
                self.modal = None;
                Update::redraw()
            }
            Modal::Text { lines, scroll, .. } => {
                let len = lines.len();
                if let Some(delta) = movement(key, 20) {
                    step_cursor(scroll, delta, len);
                    return Update::redraw();
                }
                if plain(key, 'y') {
                    let text = lines.join("\n");
                    match bmux_clipboard::copy_text(&text) {
                        Ok(()) => self.toast(Tone::Success, "Copied"),
                        Err(e) => self.toast(Tone::Error, format!("Clipboard: {e}")),
                    }
                    return Update::redraw();
                }
                self.modal = None;
                Update::redraw()
            }
            Modal::Env { rows } => {
                let len = self.config.env.len();
                if let Some(delta) = movement(key, 10) {
                    rows.move_by(delta, len, 10);
                    return Update::redraw();
                }
                if key.key == KeyCode::Enter {
                    let name = self.config.env.keys().nth(rows.selected).cloned();
                    self.modal = None;
                    name.map_or_else(Update::redraw, |n| {
                        if n == self.env_name {
                            Update::redraw()
                        } else {
                            self.switch_env(&n)
                        }
                    })
                } else {
                    self.modal = None;
                    Update::redraw()
                }
            }
            Modal::Palette { query, items, rows } => match key.key {
                KeyCode::Escape => {
                    self.modal = None;
                    Update::redraw()
                }
                KeyCode::Up => {
                    rows.move_by(-1, items.len(), 12);
                    Update::redraw()
                }
                KeyCode::Down => {
                    rows.move_by(1, items.len(), 12);
                    Update::redraw()
                }
                KeyCode::Char('p' | 'k') if key.modifiers.ctrl => {
                    rows.move_by(-1, items.len(), 12);
                    Update::redraw()
                }
                KeyCode::Char('n' | 'j') if key.modifiers.ctrl => {
                    rows.move_by(1, items.len(), 12);
                    Update::redraw()
                }
                KeyCode::Enter => {
                    let item = items.get(rows.selected).cloned();
                    self.modal = None;
                    match item.map(|i| i.target) {
                        Some(PaletteTarget::Command(command)) => self.run_command(command),
                        Some(PaletteTarget::Open(target)) => self.open_target(target),
                        Some(PaletteTarget::Env(name)) => self.switch_env(&name),
                        None => Update::redraw(),
                    }
                }
                _ => {
                    if query.handle_key(key) == FieldOutcome::Changed {
                        self.refresh_palette();
                    }
                    Update::redraw()
                }
            },
            Modal::Confirm(confirm) => {
                if let Some(typed) = confirm.typed.as_mut() {
                    return match key.key {
                        KeyCode::Escape => self.cancel_action(),
                        KeyCode::Enter => self.confirm_action(),
                        _ => {
                            typed.handle_key(key);
                            Update::redraw()
                        }
                    };
                }
                match key.key {
                    KeyCode::Char('y' | 'Y') | KeyCode::Enter => self.confirm_action(),
                    KeyCode::Char('n' | 'N' | 'q') | KeyCode::Escape => self.cancel_action(),
                    _ => Update::none(),
                }
            }
        }
    }

    fn open_palette(&mut self) -> Update<Msg> {
        self.modal = Some(Modal::Palette {
            query: crate::field::TextField::new(
                "run a command, or jump to an asset, run, sensor, backfill…",
            ),
            items: Vec::new(),
            rows: bmux_tui_components::uniform_list::UniformListState::default(),
        });
        self.refresh_palette();
        Update::redraw()
    }

    /// Rebuild palette matches for the current query.
    pub fn refresh_palette(&mut self) {
        let query = match &self.modal {
            Some(Modal::Palette { query, .. }) => query.value().to_owned(),
            _ => return,
        };
        let items = palette_items(self, &query);
        if let Some(Modal::Palette {
            items: slot, rows, ..
        }) = self.modal.as_mut()
        {
            *slot = items;
            rows.selected = 0;
        }
    }

    fn open_in_browser(&mut self) -> Update<Msg> {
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
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        match std::process::Command::new(opener)
            .arg(&url)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(_) => self.toast(Tone::Info, format!("Opened {url}")),
            Err(e) => self.toast(Tone::Error, format!("Cannot open a browser: {e}")),
        }
        Update::redraw()
    }

    fn yank(&mut self) -> Update<Msg> {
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
        match bmux_clipboard::copy_text(&text) {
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

    // Commands: what works here, matched on label, keywords, and id; the
    // current screen's first.
    for command in Command::ALL {
        if !command.available(app) {
            continue;
        }
        let contextual = command.contextual(app);
        let score = if q.is_empty() {
            Some(if contextual { 2_000 } else { 1_000 })
        } else {
            // The label decides; keywords and the id only catch synonyms.
            [
                fuzzy_score(q, command.label()).map(|s| s + 40),
                fuzzy_score(q, command.id()).map(|s| s + 15),
                fuzzy_score(q, command.keywords()).map(|s| s - 20),
            ]
            .into_iter()
            .flatten()
            .max()
            .map(|s| s + if contextual { 10 } else { 0 })
        };
        push(
            score,
            PaletteItem {
                target: PaletteTarget::Command(*command),
                label: command.label().to_owned(),
                hint: command.scope().label().to_lowercase(),
                key: Some(command.key()),
            },
        );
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
