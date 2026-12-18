//! Keys to actions to behavior.
//!
//! Every key goes through the [`Keymap`](crate::keymap::Keymap): the
//! current state picks a stack of scopes ([`App::scopes`], most specific
//! first), the keymap resolves the key (or a sequence such as `ctrl+w o`)
//! to an [`Action`], and [`App::run_action`] performs it. Keys nothing is
//! bound to are typed into the text box that has the keyboard, if any;
//! printable keys always type there, even ones bound to global actions.

use bdag_assistant_models::{AppAction, Screen, Target};
use bdag_client::models::InstigationStatus;
use bdag_client::models::partition_pick::Preset;
use bdag_theme::Tone;
use bmux_keyboard::{KeyCode, KeyStroke};
use bmux_tui_components::panel_group::PanelGroupAxis;
use bmux_tui_components::panel_layout::{Direction, PanelCommand};
use bmux_tui_components::uniform_list::UniformListState;
use bmux_tui_runtime::Update;

use crate::field::FieldOutcome;
use crate::keymap::{Action, Resolved, Scope};
use crate::msg::Msg;
use crate::state::{App, AssetTab, AssetView, Focus, Modal, PaletteTarget, Stream};
use bmux_tui_components::plane::Heading;

/// Whether a stroke types a character (no ctrl or alt).
const fn printable(stroke: KeyStroke) -> Option<char> {
    match stroke.key {
        KeyCode::Char(c) if !stroke.modifiers.ctrl && !stroke.modifiers.alt => {
            // bmux reports Shift+letter as the lowercase letter with Shift.
            Some(if stroke.modifiers.shift {
                c.to_ascii_uppercase()
            } else {
                c
            })
        }
        KeyCode::Space if !stroke.modifiers.ctrl && !stroke.modifiers.alt => Some(' '),
        _ => None,
    }
}

impl App {
    /// The scopes keys resolve in now, most specific first.
    #[must_use]
    pub fn scopes(&self) -> Vec<Scope> {
        let mut scopes = vec![Scope::Always];
        match &self.modal {
            Some(Modal::Confirm(confirm)) if confirm.typed.is_some() => {
                scopes.push(Scope::Input);
            }
            Some(Modal::Confirm(_)) => scopes.push(Scope::Confirm),
            Some(Modal::Palette { .. }) => scopes.extend([Scope::Menu, Scope::Input]),
            Some(Modal::Env { .. } | Modal::Layout { .. } | Modal::Context(_)) => {
                scopes.extend([Scope::ListMenu, Scope::Menu]);
            }
            Some(Modal::Appearance(_)) => {
                scopes.extend([Scope::Appearance, Scope::ListMenu, Scope::Menu]);
            }
            Some(Modal::Help { .. } | Modal::Text { .. }) => scopes.push(Scope::Pager),
            Some(Modal::Prompt { .. }) => scopes.push(Scope::Input),
            Some(Modal::Favorites(_)) => {
                scopes.extend([Scope::SavedFilters, Scope::ListMenu, Scope::Menu]);
            }
            // Typing the filter: the filter helper's keys first.
            Some(Modal::FilterEditor(_)) if self.filter_help_open() => {
                scopes.extend([Scope::Filter, Scope::FilterEditor, Scope::Input]);
            }
            Some(Modal::FilterEditor(_)) => scopes.extend([Scope::FilterEditor, Scope::Input]),
            Some(Modal::Launch(launch)) if launch.typing() => {
                scopes.extend([Scope::Input, Scope::Launch]);
            }
            Some(Modal::Launch(_)) => scopes.push(Scope::Launch),
            None if self.focus == Focus::Assistant && self.assistant.open => {
                if self.assistant.pending_permission().is_some() {
                    scopes.extend([Scope::Permission, Scope::Global]);
                } else {
                    scopes.extend([Scope::Assistant, Scope::Input, Scope::Global]);
                }
            }
            None if self.editing() => scopes.extend([Scope::Filter, Scope::Input, Scope::Global]),
            None => scopes.extend(self.screen_scopes()),
        }
        scopes
    }

    fn screen_scopes(&self) -> Vec<Scope> {
        let mut scopes = match self.tab {
            Screen::Assets => match self.focus {
                Focus::Sidebar => vec![Scope::Sidebar],
                Focus::Detail => vec![Scope::AssetDetail, Scope::Assets],
                _ if self.assets.view == AssetView::Graph => vec![Scope::Graph, Scope::Assets],
                _ => vec![Scope::Assets],
            },
            Screen::Runs if self.runs.page.is_some() => vec![Scope::RunPage, Scope::Run],
            Screen::Runs => vec![Scope::Runs, Scope::Run],
            Screen::Automation => vec![Scope::Automation],
            Screen::Backfills => vec![Scope::Backfills],
            Screen::Locations => vec![Scope::Locations],
        };
        scopes.extend([Scope::Navigation, Scope::Global]);
        scopes
    }

    /// Whether a text box has the keyboard (printable keys type into it).
    fn typing(&self) -> bool {
        match &self.modal {
            Some(Modal::Palette { .. } | Modal::Prompt { .. } | Modal::FilterEditor(_)) => true,
            Some(Modal::Launch(launch)) => launch.typing(),
            Some(Modal::Confirm(confirm)) => confirm.typed.is_some(),
            Some(_) => false,
            None => self.editing(),
        }
    }

    /// Handle a key: `None` quits.
    pub fn on_key(&mut self, stroke: KeyStroke) -> Option<Update<Msg>> {
        let scopes = self.scopes();
        let resolved = self.keymap.feed(&scopes, stroke);
        let resolved = match resolved {
            // A printable key in a text box types, even if a global action
            // has it (unless configuration bound it in the text box).
            Resolved::Action(action)
                if self.typing()
                    && matches!(action.scope(), Scope::Global | Scope::Launch)
                    && printable(stroke).is_some()
                    && !self.keymap.is_overridden(Scope::Input, stroke) =>
            {
                Resolved::Unbound
            }
            other => other,
        };
        match resolved {
            Resolved::Action(Action::Interrupt | Action::Quit) => {
                self.save_session();
                None
            }
            Resolved::Action(action) => Some(self.run_action(action)),
            Resolved::Pending => Some(Update::redraw()),
            Resolved::Unbound => Some(self.unbound(stroke)),
        }
    }

    /// Run an action as from the keyboard (palette, clicks).
    pub fn dispatch_action(&mut self, action: Action) -> Update<Msg> {
        match action {
            Action::Interrupt | Action::Quit => {
                self.save_session();
                Update::exit()
            }
            other => self.run_action(other),
        }
    }

    /// A key no action has: type it, or (in scrollable text) close.
    fn unbound(&mut self, stroke: KeyStroke) -> Update<Msg> {
        if matches!(self.modal, Some(Modal::Help { .. } | Modal::Text { .. })) {
            self.modal = None;
            return Update::redraw();
        }
        let Some(c) = printable(stroke) else {
            return Update::none();
        };
        if self.focus == Focus::Assistant && self.assistant.open && self.modal.is_none() {
            self.assistant.composer.type_char(c);
            return Update::redraw();
        }
        if let Some(field) = self.active_field() {
            field.type_char(c);
            return self.after_field_change();
        }
        Update::none()
    }

    /// Apply an editing action to the text box with the keyboard.
    fn edit_field(&mut self, action: Action) -> Update<Msg> {
        if self.focus == Focus::Assistant && self.assistant.open && self.modal.is_none() {
            return match self.assistant.composer.edit(action) {
                FieldOutcome::Changed => Update::redraw(),
                FieldOutcome::Ignored => Update::none(),
            };
        }
        let Some(field) = self.active_field() else {
            return Update::none();
        };
        match field.edit(action) {
            FieldOutcome::Changed => self.after_field_change(),
            FieldOutcome::Ignored => Update::none(),
        }
    }

    /// Close the open dialog the way its cancel action would.
    pub fn close_modal(&mut self) -> Update<Msg> {
        let action = match &self.modal {
            Some(Modal::Confirm(confirm)) if confirm.typed.is_some() => Action::InputCancel,
            Some(Modal::Confirm(_)) => Action::ConfirmNo,
            Some(Modal::Help { .. } | Modal::Text { .. }) => Action::PagerClose,
            Some(Modal::Prompt { .. }) => Action::InputCancel,
            Some(Modal::Launch(_)) => Action::LaunchClose,
            Some(_) => Action::MenuClose,
            None => return Update::none(),
        };
        self.run_action(action)
    }

    /// Lines a movement action moves by in the focused list.
    fn movement(&self, action: Action) -> Option<isize> {
        let page = self
            .runs
            .page
            .as_ref()
            .filter(|_| self.tab == Screen::Runs)
            .map_or(self.viewport_rows, |p| p.log_rows);
        let page = isize::try_from(page.max(1)).unwrap_or(10);
        Some(match action {
            Action::Up => -1,
            Action::Down => 1,
            Action::PageUp => -page,
            Action::PageDown => page,
            Action::HalfPageUp => -page / 2,
            Action::HalfPageDown => page / 2,
            Action::Top => isize::MIN / 2,
            Action::Bottom => isize::MAX / 2,
            _ => return None,
        })
    }

    /// Perform an action.
    #[allow(clippy::too_many_lines)] // one table for every action
    pub fn run_action(&mut self, action: Action) -> Update<Msg> {
        if let Some(delta) = self.movement(action) {
            if self.tab == Screen::Runs && self.runs.page.is_some() {
                self.move_run_page(delta);
                return Update::redraw();
            }
            return self.move_focused(delta);
        }
        match action {
            Action::Interrupt | Action::Quit => {
                self.save_session();
                Update::exit()
            }
            Action::TabAssets => self.switch_tab(Screen::Assets),
            Action::TabRuns => self.switch_tab(Screen::Runs),
            Action::TabAutomation => self.switch_tab(Screen::Automation),
            Action::TabBackfills => self.switch_tab(Screen::Backfills),
            Action::TabLocations => self.switch_tab(Screen::Locations),
            Action::Palette => self.open_palette(),
            Action::Help => {
                // Open at what is on screen.
                let section = self.help_scope().label();
                let scroll = crate::view::modals::help_lines(&self.keymap)
                    .iter()
                    .position(
                        |l| matches!(l, crate::view::modals::HelpLine::Section(s) if *s == section),
                    )
                    .unwrap_or(0);
                self.modal = Some(Modal::Help { scroll });
                Update::redraw()
            }
            Action::Assistant => self.toggle_assistant(),
            Action::Env => {
                let current = self
                    .config
                    .env
                    .keys()
                    .position(|k| *k == self.env_name)
                    .unwrap_or(0);
                self.modal = Some(Modal::Env {
                    rows: UniformListState {
                        selected: current,
                        ..Default::default()
                    },
                });
                Update::redraw()
            }
            Action::Appearance => self.open_appearance(),
            Action::Refresh => {
                self.toast(Tone::Info, "Refreshing…");
                // An explicit refresh fetches every status again, and on the
                // Assets screen the asset graph too (new or removed assets).
                self.latest_requested.clear();
                let mut update = self.reload_current().merge(self.reload_locations());
                if self.tab == Screen::Assets {
                    update = update.merge(self.reload_graph());
                }
                update
            }
            Action::HistoryBack => self.go_back(),
            Action::HistoryForward => self.go_forward(),
            Action::OpenWeb => self.open_in_browser(),
            Action::Copy => self.yank(),
            Action::Instance => self.show_instance(),
            Action::NextPane => self.cycle_focus(true),
            Action::PreviousPane => self.cycle_focus(false),
            Action::Filter => self.start_filter(),
            Action::PaneMaximize => self.pane_command(PanelCommand::ToggleMaximize),
            Action::PaneMinimize => self.pane_command(PanelCommand::ToggleMinimize),
            Action::PaneClose => self.pane_command(PanelCommand::Close),
            Action::PaneWider => self.pane_command(PanelCommand::Grow(
                Some(PanelGroupAxis::Horizontal),
                crate::panes::RESIZE_STEP,
            )),
            Action::PaneNarrower => self.pane_command(PanelCommand::Shrink(
                Some(PanelGroupAxis::Horizontal),
                crate::panes::RESIZE_STEP,
            )),
            Action::ContextMenu => self.open_context_menu_here(),
            Action::PaneLayout => {
                self.modal = Some(Modal::Layout {
                    rows: UniformListState::default(),
                });
                Update::redraw()
            }
            Action::PaneReset => self.reset_panes(),
            Action::PaneTaller => self.pane_command(PanelCommand::Grow(
                Some(PanelGroupAxis::Vertical),
                crate::panes::RESIZE_STEP / 2,
            )),
            Action::PaneShorter => self.pane_command(PanelCommand::Shrink(
                Some(PanelGroupAxis::Vertical),
                crate::panes::RESIZE_STEP / 2,
            )),
            Action::PaneLeft => self.pane_command(PanelCommand::Focus(Direction::Left)),
            Action::PaneRight => self.pane_command(PanelCommand::Focus(Direction::Right)),

            Action::Left => self.navigate_side(false),
            Action::Right => self.navigate_side(true),
            Action::Open => self.open_focused(),
            Action::Escape => self.escape(),

            // Assets
            Action::ToggleGraph => self.toggle_graph(),
            Action::Materialize if !self.assets.marked.is_empty() => self.materialize_marked(),
            Action::Materialize => self.materialize_selected(),
            Action::AssetOverview => self.set_asset_tab(AssetTab::Overview),
            Action::AssetLineage => self.set_asset_tab(AssetTab::Lineage),
            Action::AssetPartitions => self.set_asset_tab(AssetTab::Partitions),
            Action::AssetEvents => self.set_asset_tab(AssetTab::Events),
            Action::AssetAutomation => self.set_asset_tab(AssetTab::Automation),
            Action::PreviousDetailTab => self.cycle_asset_tab(false),
            Action::NextDetailTab => self.cycle_asset_tab(true),
            Action::ShowUpstream | Action::ShowDownstream => {
                let Some(key) = self.selected_asset().cloned() else {
                    return Update::none();
                };
                let filter = if action == Action::ShowUpstream {
                    format!("*key:{}", key.to_slash())
                } else {
                    format!("key:{}+*", key.to_slash())
                };
                self.go(Target::Screen {
                    screen: Screen::Assets,
                    filter: Some(filter),
                })
            }
            Action::AssetRuns => {
                self.focus_asset_detail();
                self.set_asset_tab(AssetTab::Runs)
            }
            Action::ReloadGraph => {
                self.toast(Tone::Info, "Reloading the asset graph…");
                self.reload_graph().merge(self.reload_locations())
            }
            Action::MarkToggle => self.toggle_mark_cursor(),
            Action::MarkRange => self.mark_range_cursor(),
            Action::MarkUpstream => self.mark_lineage(true),
            Action::MarkDownstream => self.mark_lineage(false),
            Action::ShowMarked => self.show_only_marked(),
            Action::LineageFold if self.assets.tab == AssetTab::Lineage => self.lineage_toggle(),
            Action::BackfillFailed if self.assets.tab == AssetTab::Partitions => {
                self.launch_for_selected(Preset::Failed)
            }
            Action::BackfillMissing if self.assets.tab == AssetTab::Partitions => {
                self.launch_for_selected(Preset::FailedOrMissing)
            }
            Action::BackfillRange if self.assets.tab == AssetTab::Partitions => {
                let update = self.launch_for_selected(Preset::Custom);
                if let Some(Modal::Launch(launch)) = self.modal.as_mut() {
                    launch.focus = crate::launch::Section::Choice;
                }
                update
            }

            // Graph
            Action::GraphLeft => self.graph_move(Heading::Left),
            Action::GraphRight => self.graph_move(Heading::Right),
            Action::GraphUp => self.graph_move(Heading::Up),
            Action::GraphDown => self.graph_move(Heading::Down),
            Action::PanLeft
            | Action::PanRight
            | Action::PanUp
            | Action::PanDown
            | Action::ZoomIn
            | Action::ZoomOut
            | Action::GraphFit
            | Action::GraphFocus
            | Action::GraphLineage
            | Action::GraphTrace
            | Action::GraphDetails => self.graph_action(action),
            Action::GraphFold => self.toggle_fold(false),
            Action::GraphFoldLocation => self.toggle_fold(true),
            Action::GraphFoldAll => self.toggle_fold_all(),
            Action::FindAsset => self.open_find(),

            // Sidebar
            Action::SidebarApply => self.apply_sidebar(false),
            Action::SidebarClear => {
                self.assets.scope = crate::state::Scope::All;
                self.recompute_assets()
            }

            // Runs
            Action::Reexecute | Action::ReexecuteAll | Action::Terminate => self.run_write(action),
            Action::RunFailures => self.toggle_failures(),
            Action::Follow
            | Action::ErrorsOnly
            | Action::LogLevel
            | Action::Compute
            | Action::Stream
            | Action::RunConfig
            | Action::ParentRun => self.run_page_action(action),
            Action::CompareRuns => self.compare_with_previous(),
            Action::NextError => self.jump_to_error(true),
            Action::PreviousError => self.jump_to_error(false),

            // Automation, backfills, locations
            Action::ToggleInstigator => self.toggle_instigator(),
            Action::SensorCursor => self.prompt_sensor_cursor(),
            Action::InstigatorRuns => self.instigator_runs(),
            Action::RetryBackfill | Action::CancelBackfill => {
                let Some(id) = self.selected_backfill().map(|b| b.id.clone()) else {
                    return Update::none();
                };
                let write = if action == Action::RetryBackfill {
                    AppAction::RetryBackfill { id }
                } else {
                    AppAction::CancelBackfill { id }
                };
                self.request_action(write, None)
            }
            Action::ReloadLocation => {
                let Some(location) = self.selected_location().cloned() else {
                    return Update::none();
                };
                self.request_action(
                    AppAction::ReloadLocation {
                        name: location.name,
                    },
                    None,
                )
            }

            // Dialogs
            Action::MenuUp
            | Action::MenuDown
            | Action::MenuPageUp
            | Action::MenuPageDown
            | Action::ListMenuUp
            | Action::ListMenuDown
            | Action::ListMenuToggle
            | Action::MenuConfirm
            | Action::MenuClose => self.menu_action(action),
            Action::MenuDelete => self.delete_highlighted_conversation(),
            Action::LaunchNext
            | Action::LaunchPrevious
            | Action::LaunchUp
            | Action::LaunchDown
            | Action::LaunchLeft
            | Action::LaunchRight
            | Action::LaunchExtendUp
            | Action::LaunchExtendDown
            | Action::LaunchToggle
            | Action::LaunchAll
            | Action::LaunchFailed
            | Action::LaunchMissing
            | Action::LaunchFailedOrMissing
            | Action::LaunchType
            | Action::LaunchAddKey
            | Action::LaunchPreview
            | Action::LaunchRetry
            | Action::LaunchGo
            | Action::LaunchClose => self.launch_action(action),
            Action::MenuEffort => self.picker_effort(),
            Action::ConfirmYes => self.confirm_action(),
            Action::ConfirmNo => self.cancel_action(),
            Action::ScrollUp
            | Action::ScrollDown
            | Action::ScrollPageUp
            | Action::ScrollPageDown
            | Action::ScrollTop
            | Action::ScrollBottom
            | Action::PagerCopy
            | Action::PagerClose => self.pager_action(action),
            Action::FollowBcode
            | Action::ContrastNext
            | Action::ContrastPrevious
            | Action::ContrastLower
            | Action::ContrastRaise
            | Action::ContrastReset => self.appearance_action(action),

            // Text boxes
            // Enter on a highlighted suggestion uses it; on the filter as
            // typed, it is done.
            Action::InputSubmit if self.filter_help_open() && self.filter_pick > 0 => {
                self.accept_suggestion(Some(self.filter_pick - 1))
            }
            Action::InputSubmit => self.submit_field(action),
            Action::SaveFilter => self.prompt_save_filter(),
            Action::SavedFilterEdit | Action::SavedFilterNew | Action::SavedFilterDelete => {
                self.panel_action(action)
            }
            Action::EditorNextField => self.editor_step(1),
            Action::EditorPreviousField => self.editor_step(-1),
            Action::EditorDelete => self.editor_delete(),
            Action::SavedFilters => {
                self.stop_editing();
                self.open_saved_filters()
            }
            // In the editor, the helper's keys move between fields when
            // there is nothing to complete or choose.
            Action::FilterNextSuggestion
                if self.help_in_editor() && self.filter_help.items.is_empty() =>
            {
                self.editor_step(1)
            }
            Action::FilterComplete if self.help_in_editor() && !self.completion_changes() => {
                self.editor_step(1)
            }
            Action::FilterPreviousSuggestion if self.help_in_editor() && self.filter_pick == 0 => {
                self.editor_step(-1)
            }
            Action::FilterComplete => {
                let index = self.filter_pick.saturating_sub(1);
                self.accept_suggestion(Some(index))
            }
            Action::FilterNextSuggestion
                if !self.filter_help_open() || self.filter_help.items.is_empty() =>
            {
                self.submit_field(Action::InputSubmit)
            }
            Action::FilterNextSuggestion => self.move_suggestion(1),
            Action::FilterPreviousSuggestion => self.move_suggestion(-1),
            Action::InputCancel => self.cancel_field(),
            Action::InputLeft
            | Action::InputRight
            | Action::InputStart
            | Action::InputEnd
            | Action::InputBackspace
            | Action::InputDelete
            | Action::InputDeleteWord
            | Action::InputDeleteToStart
            | Action::InputDeleteToEnd => self.edit_field(action),

            // Assistant
            Action::AssistantSend
            | Action::AssistantEscape
            | Action::AssistantNew
            | Action::AssistantHistory
            | Action::AssistantModel
            | Action::AssistantEffort
            | Action::AssistantThinking
            | Action::AssistantOpen
            | Action::AssistantWider
            | Action::AssistantNarrower
            | Action::AssistantScrollUp
            | Action::AssistantScrollDown
            | Action::PermissionAllow
            | Action::PermissionAlways
            | Action::PermissionDeny
            | Action::PermissionNever => self.assistant_action(action),

            Action::Up
            | Action::Down
            | Action::PageUp
            | Action::PageDown
            | Action::HalfPageUp
            | Action::HalfPageDown
            | Action::Top
            | Action::Bottom
            // Detail actions on another detail tab.
            | Action::LineageFold
            | Action::BackfillFailed
            | Action::BackfillMissing
            | Action::BackfillRange => Update::none(),
        }
    }

    /// Start typing into the current screen's filter (or the run's search).
    fn start_filter(&mut self) -> Update<Msg> {
        let update = self.start_filter_box();
        self.refresh_filter_help();
        update
    }

    const fn start_filter_box(&mut self) -> Update<Msg> {
        match self.tab {
            Screen::Assets => {
                self.assets.filter_editing = true;
                self.focus = Focus::List;
            }
            Screen::Runs => match self.runs.page.as_mut() {
                Some(page) => page.search_editing = true,
                None => self.runs.filter_editing = true,
            },
            Screen::Automation => {
                self.automation.filter_editing = true;
                self.focus = Focus::List;
            }
            _ => return Update::none(),
        }
        Update::redraw()
    }

    /// Leave a text box: submit a prompt, or keep a filter.
    pub(crate) fn submit_field(&mut self, action: Action) -> Update<Msg> {
        match &self.modal {
            Some(Modal::Prompt { .. }) if action == Action::InputSubmit => self.submit_prompt(),
            Some(Modal::Launch(_)) if action == Action::InputSubmit => self.launch_submit_field(),
            Some(Modal::Confirm(_)) if action == Action::InputSubmit => self.confirm_action(),
            Some(Modal::FilterEditor(_)) if action == Action::InputSubmit => self.editor_save(),
            Some(_) => Update::none(),
            None => {
                self.remember_filter();
                self.stop_editing();
                self.refresh_filter_help();
                Update::redraw()
            }
        }
    }

    /// Cancel a text box: a filter clears, a prompt closes.
    fn cancel_field(&mut self) -> Update<Msg> {
        match &self.modal {
            Some(Modal::Prompt { .. }) => {
                self.modal = None;
                Update::redraw()
            }
            Some(Modal::Launch(_)) => self.launch_cancel_field(),
            Some(Modal::Confirm(_)) => self.cancel_action(),
            Some(Modal::FilterEditor(_)) => self.editor_escape(),
            Some(_) => Update::none(),
            None => {
                if let Some(field) = self.active_field() {
                    field.clear();
                }
                let update = self.after_field_change();
                self.stop_editing();
                update.merge(Update::redraw())
            }
        }
    }

    /// Left/right in the focused pane.
    fn navigate_side(&mut self, right: bool) -> Update<Msg> {
        match (self.tab, self.focus) {
            (Screen::Assets, Focus::Sidebar) if right => self.apply_sidebar(true),
            (Screen::Assets, Focus::Sidebar) => Update::none(),
            (Screen::Assets, Focus::Detail) => match self.assets.tab {
                AssetTab::Lineage if right => self.lineage_expand(),
                AssetTab::Lineage => self.lineage_collapse(),
                AssetTab::Partitions => self.move_partition(if right { 1 } else { -1 }),
                _ => self.cycle_asset_tab(right),
            },
            (Screen::Assets, _) if right => {
                self.focus_asset_detail();
                Update::redraw()
            }
            (Screen::Automation, Focus::List) if right => {
                self.focus = Focus::Detail;
                Update::redraw()
            }
            (Screen::Assets, _) if self.layout_has_sidebar() => {
                self.focus = Focus::Sidebar;
                Update::redraw()
            }
            (Screen::Runs, _) if self.runs.page.is_some() => {
                self.focus = if right || self.panes.is_closed(crate::panes::PaneId::RunSteps) {
                    Focus::Detail
                } else {
                    Focus::List
                };
                Update::redraw()
            }
            (Screen::Runs, _) if right => self.open_focused(),
            (Screen::Automation, Focus::Detail) if !right => {
                self.focus = Focus::List;
                Update::redraw()
            }
            _ => Update::none(),
        }
    }

    /// Apply the sidebar's scope (and, when asked, move to the list).
    fn apply_sidebar(&mut self, focus_list: bool) -> Update<Msg> {
        let entries = crate::view::assets::sidebar_entries(self);
        let Some(entry) = entries.get(self.assets.sidebar.selected) else {
            return Update::none();
        };
        self.assets.scope = entry.scope.clone();
        self.assets.rows.selected = 0;
        if focus_list {
            self.focus = Focus::List;
        }
        self.recompute_assets()
    }

    /// Open what the focused pane has selected.
    #[allow(clippy::too_many_lines)] // one arm per screen
    fn open_focused(&mut self) -> Update<Msg> {
        match self.tab {
            Screen::Assets => match self.focus {
                Focus::Sidebar => self.apply_sidebar(true),
                Focus::Detail => self.asset_detail_enter(),
                _ => {
                    self.focus_asset_detail();
                    Update::redraw()
                }
            },
            Screen::Runs => {
                let Some(page) = self.runs.page.as_mut() else {
                    return self
                        .selected_run()
                        .map(|r| r.run_id.clone())
                        .map_or_else(Update::none, |run_id| {
                            self.open_target(Target::Run { run_id })
                        });
                };
                if self.focus == Focus::List {
                    self.focus = Focus::Detail;
                    return Update::redraw();
                }
                let filtered = page.filtered();
                let Some(index) = filtered.get(page.log_cursor).copied() else {
                    return Update::none();
                };
                let event = page.events[index].clone();
                let mut lines: Vec<String> = event.message.lines().map(str::to_owned).collect();
                if let Some(asset) = &event.asset_key {
                    lines.push(String::new());
                    lines.push(format!("asset      {}", asset.to_slash()));
                    if let Some(partition) = &event.partition {
                        lines.push(format!("partition  {partition}"));
                    }
                }
                if !event.metadata_entries.is_empty() {
                    lines.push(String::new());
                    lines.push("Metadata".to_owned());
                    let width = event
                        .metadata_entries
                        .iter()
                        .map(|m| m.label.chars().count())
                        .max()
                        .unwrap_or(0)
                        .min(32);
                    for m in &event.metadata_entries {
                        let value = m.value();
                        let mut value_lines = value.lines();
                        lines.push(format!(
                            "  {:<width$}  {}",
                            m.label,
                            value_lines.next().unwrap_or_default()
                        ));
                        for more in value_lines {
                            lines.push(format!("  {:<width$}  {more}", ""));
                        }
                    }
                }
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
            Screen::Automation if self.focus == Focus::List => {
                self.focus = Focus::Detail;
                Update::redraw()
            }
            Screen::Automation => self.open_tick(),
            Screen::Backfills => {
                let Some(id) = self.selected_backfill().map(|b| b.id.clone()) else {
                    return Update::none();
                };
                self.go(Target::Screen {
                    screen: Screen::Runs,
                    filter: Some(format!("tag:dagster/backfill={id}")),
                })
            }
            Screen::Locations => {
                let Some(location) = self.selected_location().cloned() else {
                    return Update::none();
                };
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
        }
    }

    /// Back out of whatever is most specific: a selection, a docked
    /// detail, a filter, a pane, a run page.
    fn escape(&mut self) -> Update<Msg> {
        match self.tab {
            Screen::Assets => match self.focus {
                Focus::Detail => {
                    if self.assets.view == AssetView::Graph {
                        self.assets.graph.detail_open = false;
                    }
                    self.focus = Focus::List;
                    Update::redraw()
                }
                _ if !self.assets.marked.is_empty() => self.clear_marks(),
                _ if self.assets.view == AssetView::Graph && self.assets.graph.detail_open => {
                    self.assets.graph.detail_open = false;
                    Update::redraw()
                }
                _ if !self.assets.filter.is_empty()
                    || self.assets.scope != crate::state::Scope::All =>
                {
                    self.assets.filter.clear();
                    self.assets.scope = crate::state::Scope::All;
                    self.recompute_assets()
                }
                _ => Update::none(),
            },
            Screen::Runs => {
                if let Some(page) = self.runs.page.as_mut() {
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
                    return self.after_run_selection().cancel_subscription(
                        bmux_tui_runtime::SubscriptionKey::new(crate::tasks::RUN_LOGS_LIVE),
                    );
                }
                if self.runs.filter.is_empty() {
                    return Update::none();
                }
                self.runs.filter.clear();
                self.runs.rows.selected = 0;
                self.reload_runs()
            }
            Screen::Automation if self.focus == Focus::Detail => {
                self.focus = Focus::List;
                Update::redraw()
            }
            Screen::Automation if !self.automation.filter.is_empty() => {
                self.automation.filter.clear();
                self.after_instigator_selection()
            }
            _ => Update::none(),
        }
    }

    /// Re-execute or terminate the open or selected run.
    fn run_write(&mut self, action: Action) -> Update<Msg> {
        let run_id = self
            .runs
            .page
            .as_ref()
            .map(|p| p.run_id.clone())
            .or_else(|| self.selected_run().map(|r| r.run_id.clone()));
        let Some(run_id) = run_id else {
            return Update::none();
        };
        let write = match action {
            Action::Reexecute => AppAction::Reexecute {
                run_id,
                all_steps: false,
            },
            Action::ReexecuteAll => AppAction::Reexecute {
                run_id,
                all_steps: true,
            },
            _ => AppAction::Terminate { run_id },
        };
        self.request_action(write, None)
    }

    fn toggle_failures(&mut self) -> Update<Msg> {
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

    /// Move the log cursor to the next (or previous) error.
    fn jump_to_error(&mut self, forward: bool) -> Update<Msg> {
        let Some(page) = self.runs.page.as_mut() else {
            return Update::none();
        };
        if let Some(row) = page.next_error(forward) {
            page.follow = false;
            page.log_cursor = row;
            page.compute = None;
            self.focus = Focus::Detail;
        } else {
            self.toast(
                Tone::Info,
                if forward {
                    "No more errors below"
                } else {
                    "No more errors above"
                },
            );
        }
        Update::redraw()
    }

    fn run_page_action(&mut self, action: Action) -> Update<Msg> {
        if action == Action::Compute {
            return self.load_compute();
        }
        let Some(page) = self.runs.page.as_mut() else {
            return Update::none();
        };
        match action {
            Action::Follow => {
                page.follow = !page.follow;
                if page.follow {
                    page.log_cursor = page.filtered().len().saturating_sub(1);
                }
            }
            Action::ErrorsOnly => {
                page.errors_only = !page.errors_only;
                page.log_cursor = 0;
            }
            Action::LogLevel => {
                use bdag_client::models::LogLevel;
                page.level = match page.level {
                    LogLevel::Debug => LogLevel::Info,
                    LogLevel::Info => LogLevel::Warning,
                    LogLevel::Warning => LogLevel::Error,
                    _ => LogLevel::Debug,
                };
                page.log_cursor = 0;
            }
            Action::Stream => {
                page.stream = match page.stream {
                    Stream::Stdout => Stream::Stderr,
                    Stream::Stderr => Stream::Stdout,
                };
                page.compute_scroll = 0;
            }
            Action::RunConfig => {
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
            }
            Action::ParentRun => {
                let parent = page
                    .detail
                    .data
                    .as_ref()
                    .and_then(|d| d.summary.parent_run_id.clone());
                return parent.map_or_else(Update::none, |run_id| {
                    self.open_target(Target::Run { run_id })
                });
            }
            _ => {}
        }
        Update::redraw()
    }

    fn toggle_instigator(&mut self) -> Update<Msg> {
        let Some(i) = self.selected_instigator() else {
            return Update::none();
        };
        let write = AppAction::SetInstigator {
            name: i.name.clone(),
            location: Some(i.address.location.clone()),
            running: i.status != InstigationStatus::Running,
        };
        self.request_action(write, None)
    }

    fn instigator_runs(&mut self) -> Update<Msg> {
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

    /// Menus: the palette, environments, the layout menu, the appearance
    /// picker.
    #[allow(clippy::too_many_lines)] // one arm per menu
    fn menu_action(&mut self, action: Action) -> Update<Msg> {
        let step: Option<isize> = match action {
            Action::MenuUp | Action::ListMenuUp => Some(-1),
            Action::MenuDown | Action::ListMenuDown => Some(1),
            Action::MenuPageUp => Some(-10),
            Action::MenuPageDown => Some(10),
            _ => None,
        };
        if matches!(self.modal, Some(Modal::Favorites(_))) {
            return self.panel_menu(action, step);
        }
        if matches!(self.modal, Some(Modal::Appearance(_))) {
            return match (action, step) {
                (_, Some(delta)) => self.appearance_menu_step(delta),
                (Action::MenuConfirm | Action::ListMenuToggle, _) => self.apply_appearance(),
                (Action::MenuClose, _) => self.cancel_appearance(),
                _ => Update::none(),
            };
        }
        let layout_rows = self.layout_rows();
        let envs = self.config.env.len();
        match self.modal.as_mut() {
            Some(Modal::Palette { items, rows, .. }) => {
                if let Some(delta) = step {
                    rows.move_by(delta, items.len(), 12);
                    return Update::redraw();
                }
                match action {
                    Action::MenuConfirm => {
                        let item = items.get(rows.selected).cloned();
                        self.modal = None;
                        match item.map(|i| i.target) {
                            Some(PaletteTarget::Command(command)) => self.dispatch_action(command),
                            Some(PaletteTarget::Open(target)) => self.open_target(target),
                            Some(PaletteTarget::Env(name)) => self.switch_env(&name),
                            Some(PaletteTarget::Favorite { screen, label }) => {
                                self.apply_favorite(screen, &label)
                            }
                            Some(PaletteTarget::Find(index)) => self.go_to_asset(index),
                            Some(PaletteTarget::LaunchJob { job, location }) => {
                                self.prompt_launch_job(job, location)
                            }
                            Some(PaletteTarget::Model(index)) => self.choose_model(index),
                            Some(PaletteTarget::Conversation(id)) => self.assistant_open(id),
                            Some(PaletteTarget::NewConversation) => self.assistant_new(),
                            None => Update::redraw(),
                        }
                    }
                    Action::MenuClose => {
                        self.modal = None;
                        Update::redraw()
                    }
                    _ => Update::none(),
                }
            }
            Some(Modal::Env { rows }) => {
                if let Some(delta) = step {
                    rows.move_by(delta, envs, 10);
                    return Update::redraw();
                }
                match action {
                    Action::MenuConfirm | Action::ListMenuToggle => {
                        let name = self.config.env.keys().nth(rows.selected).cloned();
                        self.modal = None;
                        name.map_or_else(Update::redraw, |n| {
                            if n == self.env_name {
                                Update::redraw()
                            } else {
                                self.switch_env(&n)
                            }
                        })
                    }
                    Action::MenuClose => {
                        self.modal = None;
                        Update::redraw()
                    }
                    _ => Update::none(),
                }
            }
            Some(Modal::Context(menu)) => {
                if let Some(delta) = step {
                    menu.rows.move_by(delta, menu.items.len(), 10);
                    return Update::redraw();
                }
                match action {
                    Action::MenuConfirm | Action::ListMenuToggle => self.run_context_item(),
                    Action::MenuClose => {
                        self.modal = None;
                        Update::redraw()
                    }
                    _ => Update::none(),
                }
            }
            Some(Modal::Layout { rows }) => {
                if let Some(delta) = step {
                    rows.move_by(delta, layout_rows.len(), 10);
                    return Update::redraw();
                }
                match action {
                    Action::MenuConfirm | Action::ListMenuToggle => {
                        let row = layout_rows.get(rows.selected).copied();
                        row.map_or_else(Update::none, |row| self.layout_row(row))
                    }
                    Action::MenuClose => {
                        self.modal = None;
                        Update::redraw()
                    }
                    _ => Update::none(),
                }
            }
            _ => Update::none(),
        }
    }

    /// Help and other scrollable text.
    fn pager_action(&mut self, action: Action) -> Update<Msg> {
        let help_len = crate::view::modals::help_lines(&self.keymap).len();
        let (scroll, len, text) = match self.modal.as_mut() {
            Some(Modal::Help { scroll }) => (scroll, help_len, None),
            Some(Modal::Text { scroll, lines, .. }) => {
                let len = lines.len();
                (scroll, len, Some(lines.join("\n")))
            }
            _ => return Update::none(),
        };
        let delta = match action {
            Action::ScrollUp => -1,
            Action::ScrollDown => 1,
            Action::ScrollPageUp => -20,
            Action::ScrollPageDown => 20,
            Action::ScrollTop => isize::MIN / 2,
            Action::ScrollBottom => isize::MAX / 2,
            Action::PagerCopy => {
                if let Some(text) = text {
                    match crate::outside::copy(&text) {
                        Ok(()) => self.toast(Tone::Success, "Copied"),
                        Err(e) => self.toast(Tone::Error, format!("Clipboard: {e}")),
                    }
                }
                return Update::redraw();
            }
            _ => {
                self.modal = None;
                return Update::redraw();
            }
        };
        crate::update::step_cursor(scroll, delta, len);
        Update::redraw()
    }

    /// Assistant panel actions.
    fn assistant_action(&mut self, action: Action) -> Update<Msg> {
        if let Some(request_id) = self.assistant.pending_permission() {
            let answer = match action {
                Action::PermissionAllow => Some((true, false)),
                Action::PermissionAlways => Some((true, true)),
                Action::PermissionDeny => Some((false, false)),
                Action::PermissionNever => Some((false, true)),
                _ => None,
            };
            return answer.map_or_else(Update::none, |(approve, remember)| {
                self.assistant_resolve(request_id, approve, remember)
            });
        }
        match action {
            Action::AssistantSend => {
                let text = self.assistant.composer.value().trim().to_owned();
                if text.is_empty() {
                    return Update::none();
                }
                self.assistant.composer.clear();
                self.assistant.scroll = 0;
                self.assistant_submit(text)
            }
            Action::AssistantEscape => {
                if self.assistant.busy() && self.assistant.composer.is_empty() {
                    return self.assistant_cancel();
                }
                self.focus = Focus::List;
                Update::redraw()
            }
            Action::AssistantNew => self.assistant_new(),
            Action::AssistantHistory => self.assistant_history(),
            Action::AssistantModel => self.open_model_picker(),
            Action::AssistantEffort => self.cycle_effort(),
            Action::AssistantThinking => {
                self.assistant.show_reasoning = !self.assistant.show_reasoning;
                self.assistant.reasoning_open.clear();
                Update::redraw()
            }
            Action::AssistantOpen => {
                let id = self.assistant.composer.take();
                self.assistant_open(id.trim().to_owned())
            }
            Action::AssistantWider => self.resize_assistant(i32::from(crate::panes::RESIZE_STEP)),
            Action::AssistantNarrower => {
                self.resize_assistant(-i32::from(crate::panes::RESIZE_STEP))
            }
            Action::AssistantScrollUp => {
                self.assistant.scroll += 10;
                Update::redraw()
            }
            Action::AssistantScrollDown => {
                self.assistant.scroll = self.assistant.scroll.saturating_sub(10);
                Update::redraw()
            }
            _ => Update::none(),
        }
    }
}
