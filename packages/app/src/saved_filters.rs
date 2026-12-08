//! Saved filters in the app.
//!
//! The ones saved here are kept in the state file and shared by every
//! environment; the ones declared in configuration are read-only here.
//! Also `@label` expansion for the asset and runs filters, and saving,
//! applying and deleting.

use bdag_assistant_models::Screen;
use bdag_config::FilterScreen;
use bdag_config::filters::{check_label, expand_references, reference};
use bdag_graph::Selection;
use bdag_theme::Tone;
use bmux_tui_components::uniform_list::UniformListState;
use bmux_tui_runtime::Update;
use serde::{Deserialize, Serialize};

use crate::context::{ContextItem, ContextMenu, ContextRun};
use crate::field::TextField;
use crate::keymap::Action;
use crate::msg::Msg;
use crate::state::{App, Modal, PromptFor};

/// A filter saved from the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredFilter {
    /// Which filter it is for.
    pub screen: FilterScreen,
    /// Its label.
    pub label: String,
    /// The filter text.
    pub filter: String,
}

/// Where a saved filter comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Saved from the app.
    Saved,
    /// Declared in configuration (read-only here).
    Declared,
}

/// A saved filter, from either place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Favorite {
    /// Its label.
    pub label: String,
    /// The filter text.
    pub filter: String,
    /// What it is for (declared ones).
    pub description: Option<String>,
    /// Where it comes from.
    pub origin: Origin,
}

/// The saved-filter screen of a tab.
#[must_use]
pub const fn filter_screen(tab: Screen) -> Option<FilterScreen> {
    match tab {
        Screen::Assets => Some(FilterScreen::Assets),
        Screen::Runs => Some(FilterScreen::Runs),
        _ => None,
    }
}

/// The saved filters for `screen` in `env`: declared ones (alphabetical),
/// then the ones saved from the app (in the order saved). A declared label
/// hides a saved one with the same label.
#[must_use]
pub fn favorites_of(
    config: &bdag_config::Config,
    saved: &[StoredFilter],
    env: &str,
    screen: FilterScreen,
) -> Vec<Favorite> {
    let declared = config.filters.of(screen);
    let mut out: Vec<Favorite> = declared
        .iter()
        .filter(|(_, f)| f.applies_to(env))
        .map(|(label, f)| Favorite {
            label: label.clone(),
            filter: f.filter.clone(),
            description: f.description.clone(),
            origin: Origin::Declared,
        })
        .collect();
    out.extend(
        saved
            .iter()
            .filter(|s| s.screen == screen && !declared.contains_key(&s.label))
            .map(|s| Favorite {
                label: s.label.clone(),
                filter: s.filter.clone(),
                description: None,
                origin: Origin::Saved,
            }),
    );
    out
}

/// The filters saved from the app, read from the state file.
#[must_use]
pub fn read_saved() -> Vec<StoredFilter> {
    bdag_config::state_dir().map_or_else(Vec::new, |dir| {
        crate::session::read(&dir.join("state.toml")).filters
    })
}

impl App {
    /// The saved filters for `screen` in this environment (see
    /// [`favorites_of`]).
    #[must_use]
    pub fn favorites(&self, screen: FilterScreen) -> Vec<Favorite> {
        favorites_of(&self.config, &self.saved_filters, &self.env_name, screen)
    }

    /// The saved filter labelled `label`.
    #[must_use]
    pub fn favorite(&self, screen: FilterScreen, label: &str) -> Option<Favorite> {
        self.favorites(screen)
            .into_iter()
            .find(|f| f.label == label)
    }

    /// The saved filter whose text is exactly `text`.
    #[must_use]
    pub fn favorite_matching(&self, screen: FilterScreen, text: &str) -> Option<Favorite> {
        let text = text.trim();
        (!text.is_empty())
            .then(|| {
                self.favorites(screen)
                    .into_iter()
                    .find(|f| f.filter.trim() == text)
            })
            .flatten()
    }

    /// `text` with its `@label` references expanded, and their problems.
    #[must_use]
    pub fn expand_filter(&self, screen: FilterScreen, text: &str) -> (String, Vec<String>) {
        let favorites = self.favorites(screen);
        let lookup = |label: &str| {
            favorites
                .iter()
                .find(|f| f.label == label)
                .map(|f| f.filter.clone())
        };
        expand_references(text, &lookup, screen == FilterScreen::Assets)
    }

    /// The asset filter as a selection, with every problem (references and
    /// terms).
    #[must_use]
    pub fn asset_selection(&self) -> (Selection, Vec<String>) {
        let (text, mut problems) =
            self.expand_filter(FilterScreen::Assets, self.assets.filter.value());
        let selection = Selection::parse(&text);
        problems.extend(selection.problems().iter().cloned());
        (selection, problems)
    }

    /// The runs filter, parsed, with every problem.
    #[must_use]
    pub fn runs_parsed(&self) -> crate::runs_filter::Parsed {
        let (text, problems) = self.expand_filter(FilterScreen::Runs, self.runs.filter.value());
        let mut parsed = crate::runs_filter::parse(&text, crate::nav::now());
        let mut all = problems;
        all.append(&mut parsed.problems);
        parsed.problems = all;
        parsed
    }

    /// Ask for a label to save the current screen's filter under.
    pub(crate) fn prompt_save_filter(&mut self) -> Update<Msg> {
        let Some(screen) = filter_screen(self.tab) else {
            return Update::none();
        };
        let filter = self.screen_filter_text(screen);
        if filter.trim().is_empty() {
            self.toast(Tone::Info, "Type a filter first, then save it");
            return Update::redraw();
        }
        let label = self
            .favorite_matching(screen, &filter)
            .map_or_else(String::new, |f| f.label);
        self.modal = Some(Modal::Prompt {
            field: TextField::new("a label, like stale-silver").with_value(&label),
            purpose: PromptFor::SaveFilter {
                screen,
                filter: filter.trim().to_owned(),
            },
        });
        Update::redraw()
    }

    fn screen_filter_text(&self, screen: FilterScreen) -> String {
        match screen {
            FilterScreen::Assets => self.assets.filter.value().to_owned(),
            FilterScreen::Runs => self.runs.filter.value().to_owned(),
        }
    }

    /// Save `filter` under `label` (replacing a saved one with that label).
    pub(crate) fn save_filter(
        &mut self,
        screen: FilterScreen,
        label: &str,
        filter: &str,
    ) -> Update<Msg> {
        if let Err(problem) = check_label(label) {
            self.toast(Tone::Error, problem);
            return Update::redraw();
        }
        if self.config.filters.of(screen).contains_key(label) {
            self.toast(
                Tone::Error,
                format!("“{label}” is declared in your configuration; pick another label"),
            );
            return Update::redraw();
        }
        self.modal = None;
        let entry = StoredFilter {
            screen,
            label: label.to_owned(),
            filter: filter.to_owned(),
        };
        let replaced = if let Some(existing) = self
            .saved_filters
            .iter_mut()
            .find(|s| s.screen == screen && s.label == label)
        {
            *existing = entry;
            true
        } else {
            self.saved_filters.push(entry);
            false
        };
        self.store_saved_filters();
        self.assistant_filters_changed();
        self.toast(
            Tone::Success,
            format!(
                "{} ★ {label} · use {} in any {} filter",
                if replaced { "Updated" } else { "Saved" },
                reference(label),
                screen.name()
            ),
        );
        self.refresh_filter_help();
        Update::redraw()
    }

    /// Forget a filter saved here.
    pub(crate) fn delete_filter(&mut self, screen: FilterScreen, label: &str) -> Update<Msg> {
        let before = self.saved_filters.len();
        self.saved_filters
            .retain(|s| !(s.screen == screen && s.label == label));
        if self.saved_filters.len() != before {
            self.store_saved_filters();
            self.assistant_filters_changed();
            self.toast(Tone::Info, format!("Deleted ★ {label}"));
        }
        self.refresh_filter_help();
        Update::redraw()
    }

    /// Use a saved filter: its screen, its text.
    pub(crate) fn apply_favorite(&mut self, screen: FilterScreen, label: &str) -> Update<Msg> {
        let Some(favorite) = self.favorite(screen, label) else {
            return Update::none();
        };
        self.modal = None;
        let tab = match screen {
            FilterScreen::Assets => Screen::Assets,
            FilterScreen::Runs => Screen::Runs,
        };
        let mut update = if self.tab == tab {
            Update::redraw()
        } else {
            self.switch_tab(tab)
        };
        self.stop_editing();
        match screen {
            FilterScreen::Assets => {
                self.assets.filter.set(&favorite.filter);
                update = update.merge(self.recompute_assets());
            }
            FilterScreen::Runs => {
                self.runs.page = None;
                self.runs.filter.set(&favorite.filter);
                self.runs.rows.selected = 0;
                update = update.merge(self.reload_runs());
            }
        }
        update
    }

    /// The saved filters of this screen, to apply one (or save or delete).
    pub(crate) fn open_saved_filters(&mut self) -> Update<Msg> {
        let Some(screen) = filter_screen(self.tab) else {
            return Update::none();
        };
        let current = self.screen_filter_text(screen);
        let matching = self.favorite_matching(screen, &current);
        let mut items: Vec<ContextItem> = self
            .favorites(screen)
            .into_iter()
            .map(|f| ContextItem {
                label: format!(
                    "{} {}  {}",
                    if matching.as_ref().is_some_and(|m| m.label == f.label) {
                        "★"
                    } else {
                        "☆"
                    },
                    f.label,
                    f.description.clone().unwrap_or(f.filter)
                ),
                run: ContextRun::ApplyFilter {
                    screen,
                    label: f.label,
                },
            })
            .collect();
        if !current.trim().is_empty() && matching.is_none() {
            items.push(ContextItem {
                label: "Save this filter…".to_owned(),
                run: ContextRun::Action(Action::SaveFilter),
            });
        }
        if let Some(m) = matching.filter(|m| m.origin == Origin::Saved) {
            items.push(ContextItem {
                label: format!("Delete ★ {}", m.label),
                run: ContextRun::DeleteFilter {
                    screen,
                    label: m.label,
                },
            });
        }
        if items.is_empty() {
            self.toast(
                Tone::Info,
                "No saved filters yet: type a filter, then save it",
            );
            return Update::redraw();
        }
        let (x, y) = self
            .regions
            .borrow()
            .field
            .map_or((2, 4), |f| (f.x, f.y.saturating_sub(1)));
        self.modal = Some(Modal::Context(ContextMenu {
            title: format!("saved {} filters", screen.name()),
            items,
            rows: UniformListState::default(),
            at: (x, y),
        }));
        Update::redraw()
    }

    /// Write the filters saved here to the state file.
    fn store_saved_filters(&self) {
        if let Some(path) = &self.panes.state_file {
            let filters = self.saved_filters.clone();
            crate::session::update(path, |file| file.filters = filters);
        }
    }
}
