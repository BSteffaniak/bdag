//! The filter helper beside the filter box: suggestions to complete,
//! examples and recent filters, and leaving the box when the pointer goes
//! elsewhere.

use bdag_assistant_models::Screen;
use bdag_config::FilterScreen;
use bmux_tui::event::{MouseButton, MouseEvent, MouseEventKind};
use bmux_tui_runtime::Update;

use crate::msg::Msg;
use crate::state::App;
use crate::suggest::{self, AssetSources, Help, RunSources};

/// Recent filters kept per screen.
const RECENT: usize = 8;

impl App {
    /// The filter being typed that the helper serves: an asset or runs
    /// filter, or the saved filter editor's filter field.
    #[must_use]
    pub fn help_target(&self) -> Option<(FilterScreen, &crate::field::TextField)> {
        match &self.modal {
            Some(crate::state::Modal::FilterEditor(editor))
                if editor.focus == Some(crate::favorites_ui::EditorField::Filter)
                    && !editor.read_only =>
            {
                Some((editor.screen, &editor.filter))
            }
            Some(_) => None,
            None => match self.tab {
                Screen::Assets if self.assets.filter_editing => {
                    Some((FilterScreen::Assets, &self.assets.filter))
                }
                Screen::Runs if self.runs.page.is_none() && self.runs.filter_editing => {
                    Some((FilterScreen::Runs, &self.runs.filter))
                }
                _ => None,
            },
        }
    }

    /// Whether the helper applies.
    #[must_use]
    pub fn filter_help_open(&self) -> bool {
        self.help_target().is_some()
    }

    /// Whether the helper serves the saved filter editor.
    #[must_use]
    pub const fn help_in_editor(&self) -> bool {
        matches!(self.modal, Some(crate::state::Modal::FilterEditor(_)))
    }

    /// Whether tab would change the filter (the highlighted or first
    /// suggestion is more than what is typed).
    #[must_use]
    pub fn completion_changes(&self) -> bool {
        let Some((_, field)) = self.help_target() else {
            return false;
        };
        // With nothing chosen, only a word being typed completes.
        let before = field.value().chars().take(field.cursor()).last();
        if self.filter_pick == 0 && before.is_none_or(char::is_whitespace) {
            return false;
        }
        let index = self.filter_pick.saturating_sub(1);
        self.filter_help.items.get(index).is_some_and(|item| {
            let (after, _) = suggest::apply(field.value(), item);
            after.trim_end() != field.value().trim_end()
        })
    }

    /// Recompute the suggestions for the filter as typed.
    pub fn refresh_filter_help(&mut self) {
        self.filter_pick = 0;
        self.filter_help = match self.help_target() {
            None => Help::default(),
            Some((screen, field)) => {
                let (text, cursor) = (field.value().to_owned(), field.cursor());
                match screen {
                    FilterScreen::Assets => self.asset_help(&text, cursor),
                    FilterScreen::Runs => self.run_help(&text, cursor),
                }
            }
        };
    }

    fn asset_help(&self, text: &str, cursor: usize) -> Help {
        let Some(graph) = self.graph().cloned() else {
            return Help::default();
        };
        let favorites = self.favorite_pairs(bdag_config::FilterScreen::Assets);
        let src = AssetSources {
            graph: &graph,
            schemas: self.schemas.as_deref(),
            recent: &self.recent_asset_filters,
            favorites: &favorites,
        };
        suggest::assets(text, cursor, &src)
    }

    fn run_help(&self, text: &str, cursor: usize) -> Help {
        use bdag_client::models::InstigationType;
        let names = |kind: InstigationType| -> Vec<String> {
            self.automation
                .list
                .data
                .iter()
                .flatten()
                .filter(|i| i.kind == kind)
                .map(|i| i.name.clone())
                .collect()
        };
        let jobs: Vec<String> = self
            .jobs
            .data
            .iter()
            .flatten()
            .map(|j| j.name.clone())
            .collect();
        let sensors = names(InstigationType::Sensor);
        let schedules = names(InstigationType::Schedule);
        let backfills: Vec<String> = self
            .backfills
            .list
            .data
            .iter()
            .flatten()
            .map(|b| b.id.clone())
            .collect();
        let today: String =
            bdag_client::models::format::timestamp(bdag_client::models::format::now())
                .chars()
                .take(10)
                .collect();
        let src = RunSources {
            jobs: &jobs,
            sensors: &sensors,
            schedules: &schedules,
            backfills: &backfills,
            runs: self.runs.list.data.as_deref().unwrap_or_default(),
            today: &today,
            recent: &self.recent_run_filters,
            favorites: &self.favorite_pairs(bdag_config::FilterScreen::Runs),
        };
        suggest::runs(text, cursor, &src)
    }

    fn favorite_pairs(&self, screen: bdag_config::FilterScreen) -> Vec<(String, String)> {
        self.favorites(screen)
            .into_iter()
            .map(|f| (f.label, f.filter))
            .collect()
    }

    /// Move the highlight over the rows: the filter as typed (0), then
    /// each suggestion.
    pub fn move_suggestion(&mut self, delta: isize) -> Update<Msg> {
        let last = isize::try_from(self.filter_help.items.len()).unwrap_or(0);
        let at = isize::try_from(self.filter_pick).unwrap_or(0);
        let next = usize::try_from((at + delta).clamp(0, last)).unwrap_or(0);
        if next == self.filter_pick {
            return Update::none();
        }
        self.filter_pick = next;
        Update::redraw()
    }

    /// Apply suggestion `index` and keep typing.
    pub fn accept_suggestion(&mut self, index: Option<usize>) -> Update<Msg> {
        let Some(item) = index.and_then(|i| self.filter_help.items.get(i)).cloned() else {
            return Update::none();
        };
        let Some(field) = self.active_field() else {
            return Update::none();
        };
        let (text, cursor) = suggest::apply(field.value(), &item);
        field.set(&text);
        field.set_cursor(cursor);
        self.after_field_change()
    }

    /// Keep a filter that was used among the recent ones.
    pub(crate) fn remember_filter(&mut self) {
        let (text, problems, list) = match self.tab {
            Screen::Assets if self.assets.filter_editing => (
                self.assets.filter.value().trim().to_owned(),
                !self.asset_selection().1.is_empty(),
                &mut self.recent_asset_filters,
            ),
            Screen::Runs if self.runs.filter_editing && self.runs.page.is_none() => (
                self.runs.filter.value().trim().to_owned(),
                !self.runs_parsed().problems.is_empty(),
                &mut self.recent_run_filters,
            ),
            _ => return,
        };
        if text.is_empty() || problems {
            return;
        }
        list.retain(|r| *r != text);
        list.insert(0, text);
        list.truncate(RECENT);
    }

    /// A press outside the filter (and its helper) while typing leaves the
    /// filter, keeping its text, so the press acts on what it hit.
    pub(crate) fn blur_filter(&mut self, mouse: &MouseEvent) -> Update<Msg> {
        if !matches!(
            mouse.kind,
            MouseEventKind::Down(MouseButton::Left | MouseButton::Right | MouseButton::Middle)
        ) || self.modal.is_some()
            || !self.filtering()
        {
            return Update::none();
        }
        let (x, y) = (mouse.position.x, mouse.position.y);
        let regions = self.regions.borrow();
        let on_field = regions
            .field
            .is_some_and(|f| y == f.y && x >= f.x.saturating_sub(4) && x < f.x + f.width);
        let on_help = regions
            .filter_help
            .is_some_and(|r| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height);
        drop(regions);
        if on_field || on_help {
            return Update::none();
        }
        self.remember_filter();
        self.stop_editing();
        self.filter_help = Help::default();
        // The graph waited for typing to pause; lay out what it selects.
        self.sync_graph().merge(Update::redraw())
    }

    /// The pointer over the helper: a click on a suggestion uses it, one on
    /// a key hint runs it; nothing there reaches what is drawn beneath.
    pub(crate) fn filter_help_mouse(&mut self, mouse: &MouseEvent) -> Option<Update<Msg>> {
        if !self.filter_help_open() {
            return None;
        }
        let (x, y) = (mouse.position.x, mouse.position.y);
        let inside = |r: bmux_tui::geometry::Rect| {
            x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
        };
        let regions = self.regions.borrow();
        if !regions.filter_help.is_some_and(inside) {
            return None;
        }
        // Row 0 is the filter as typed; suggestion i is row i + 1.
        let pick = regions
            .suggestions
            .iter()
            .find(|(_, r)| inside(*r))
            .map(|(i, _)| *i);
        let key = regions
            .keys
            .iter()
            .find(|(_, r)| inside(*r))
            .map(|(a, _)| *a);
        drop(regions);
        Some(match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => match (pick, key) {
                (Some(0), _) => self.submit_field(crate::keymap::Action::InputSubmit),
                (Some(row), _) => self.accept_suggestion(Some(row - 1)),
                (None, Some(action)) => self.dispatch_action(action),
                _ => Update::none(),
            },
            MouseEventKind::Move => match pick {
                Some(i) if i != self.filter_pick => {
                    self.filter_pick = i;
                    Update::redraw()
                }
                _ => Update::none(),
            },
            _ => Update::none(),
        })
    }

    /// Whether a screen filter (not the assistant's composer) is being typed.
    fn filtering(&self) -> bool {
        match self.tab {
            Screen::Assets => self.assets.filter_editing,
            Screen::Runs => {
                self.runs.filter_editing
                    || self.runs.page.as_ref().is_some_and(|p| p.search_editing)
            }
            Screen::Automation => self.automation.filter_editing,
            _ => false,
        }
    }
}
