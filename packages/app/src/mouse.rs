//! Mouse routing for everything but the graph canvas (see `graph_input`).
//!
//! Views record what they drew where in [`Regions`] each frame; a click is
//! matched against those rectangles, most specific first, and turned into
//! the same state changes the keyboard makes: a row click moves the cursor
//! the way the arrow keys do, a double click presses enter, buttons and key
//! hints press their key. The wheel scrolls whatever is under the pointer.
//!
//! [`Regions`]: crate::state::Regions

use std::time::{Duration, Instant};

use crate::keymap::Action;
use bmux_tui::event::{MouseButton, MouseEvent, MouseEventKind};
use bmux_tui::geometry::Rect;
use bmux_tui_runtime::Update;

use crate::msg::Msg;
use crate::state::{App, Focus, ListKind, ListRegion, Modal};

/// Two clicks on one cell within this make a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// Rows per wheel notch.
const WHEEL_ROWS: isize = 3;

const fn contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

impl App {
    /// Pane chrome: window controls, title rows (double-click maximizes),
    /// minimized strips, and divider drags. Returns the update when the event
    /// was consumed, and a redraw to merge when only the hover changed.
    pub fn on_pane_mouse(&mut self, mouse: &MouseEvent) -> (Option<Update<Msg>>, Update<Msg>) {
        let (x, y) = (mouse.position.x, mouse.position.y);
        if self.modal.is_some() {
            return (None, Update::none());
        }
        match mouse.kind {
            MouseEventKind::Drag(MouseButton::Left) if self.panes.drag.is_some() => {
                return (Some(self.drag_divider(x)), Update::none());
            }
            MouseEventKind::Up(_) if self.panes.drag.is_some() => {
                return (Some(self.end_divider_drag()), Update::none());
            }
            MouseEventKind::Down(MouseButton::Left) => {}
            MouseEventKind::Move => {
                let regions = self.regions.borrow().clone();
                let control = regions
                    .window_controls
                    .iter()
                    .find(|(_, _, r)| contains(*r, x, y))
                    .map(|(pane, control, _)| (*pane, *control));
                let hover = control.map_or_else(
                    || self.panes.pane_at(x, y).map(|f| (f.id, None)),
                    |(pane, control)| Some((pane, Some(control))),
                );
                if hover == self.panes.hover {
                    return (None, Update::none());
                }
                self.panes.hover = hover;
                return (None, Update::redraw());
            }
            _ => return (None, Update::none()),
        }
        let regions = self.regions.borrow().clone();
        if let Some(divider) = self.panes.dividers.iter().find(|d| contains(d.rect, x, y)) {
            let index = divider.index;
            self.start_divider_drag(index, x);
            return (Some(Update::redraw()), Update::none());
        }
        if let Some((pane, control, _)) = regions
            .window_controls
            .iter()
            .find(|(_, _, r)| contains(*r, x, y))
        {
            return (
                Some(self.window_command(*pane, control.command())),
                Update::none(),
            );
        }
        if let Some((pane, _)) = regions.strips.iter().find(|(_, r)| contains(*r, x, y)) {
            let pane = *pane;
            return (
                Some(self.window_command(
                    pane,
                    bmux_tui_components::panel_window::WindowCommand::Minimize,
                )),
                Update::none(),
            );
        }
        if let Some((pane, _)) = regions.titles.iter().find(|(_, r)| contains(*r, x, y)) {
            let pane = *pane;
            self.focus = pane.focus();
            if self.panes.title_clicks.press(pane) {
                return (
                    Some(self.window_command(
                        pane,
                        bmux_tui_components::panel_window::WindowCommand::Maximize,
                    )),
                    Update::none(),
                );
            }
            return (Some(Update::redraw()), Update::none());
        }
        (None, Update::none())
    }

    /// Handle a mouse event outside the graph canvas.
    pub fn on_mouse(&mut self, mouse: &MouseEvent) -> Update<Msg> {
        let (x, y) = (mouse.position.x, mouse.position.y);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let now = Instant::now();
                let double = self
                    .last_click
                    .is_some_and(|(t, cx, cy)| cx == x && cy == y && now - t < DOUBLE_CLICK);
                // A double click is consumed; a third click starts over.
                self.last_click = if double { None } else { Some((now, x, y)) };
                if self.modal.is_some() {
                    if mouse.modifiers.shift
                        && let Some(update) = self.launch_shift_click(x, y)
                    {
                        return update;
                    }
                    self.modal_click(x, y, double)
                } else if let Some(update) = self.select_click(mouse) {
                    update
                } else {
                    self.click(x, y, double)
                }
            }
            MouseEventKind::Up(MouseButton::Left) if self.assets.list_drag.is_some() => {
                let start = self.assets.list_drag.take().unwrap_or(0);
                let list = self
                    .regions
                    .borrow()
                    .lists
                    .iter()
                    .find(|l| l.kind == ListKind::Assets)
                    .copied();
                let end = list.map_or(start, |l| {
                    let y = y.clamp(l.rect.y, l.rect.y + l.rect.height.saturating_sub(1));
                    row_at(&l, y).unwrap_or_else(|| l.len.saturating_sub(1))
                });
                self.toggle_rows(start, end)
            }
            MouseEventKind::Move if matches!(self.modal, Some(Modal::Context(_))) => {
                let row = self
                    .regions
                    .borrow()
                    .lists
                    .iter()
                    .find(|l| l.kind == ListKind::Context && contains(l.rect, x, y))
                    .and_then(|l| row_at(l, y));
                row.map_or_else(Update::none, |i| self.highlight_context_item(i))
            }
            MouseEventKind::ScrollUp => self.wheel(x, y, -WHEEL_ROWS),
            MouseEventKind::ScrollDown => self.wheel(x, y, WHEEL_ROWS),
            _ => Update::none(),
        }
    }

    /// Selection gestures on the asset list: ctrl+press starts a row range
    /// (released on the same row, it toggles that row), alt+click adds the
    /// rows from the anchor, a plain click starts over.
    fn select_click(&mut self, mouse: &MouseEvent) -> Option<Update<Msg>> {
        let (x, y) = (mouse.position.x, mouse.position.y);
        let list = self
            .regions
            .borrow()
            .lists
            .iter()
            .find(|l| l.kind == ListKind::Assets && contains(l.rect, x, y))
            .copied()?;
        let row = row_at(&list, y)?;
        let index = *self.assets.visible.get(row)?;
        if mouse.modifiers.ctrl {
            self.assets.list_drag = Some(row);
            self.focus = Focus::List;
            return Some(Update::redraw());
        }
        if mouse.modifiers.alt {
            let update = self.pick(ListKind::Assets, row, false);
            return Some(update.merge(self.mark_range(index)));
        }
        self.assets.marked.clear();
        self.assets.anchor = Some(index);
        None
    }

    fn click(&mut self, x: u16, y: u16, double: bool) -> Update<Msg> {
        let regions = self.regions.borrow().clone();
        // Buttons first: some sit inside the filter's clickable stretch (☆).
        if let Some((action, _)) = regions.keys.iter().find(|(_, r)| contains(*r, x, y)) {
            return self.dispatch_action(*action);
        }
        if let Some(update) = self.field_click(regions.field, x, y) {
            return update;
        }
        if let Some((screen, _)) = regions.tabs.iter().find(|(_, r)| contains(*r, x, y)) {
            return self.switch_tab(*screen);
        }
        if let Some((item, _)) = regions.reasoning.iter().find(|(_, r)| contains(*r, x, y)) {
            let item = *item;
            if !self.assistant.reasoning_open.remove(&item) {
                self.assistant.reasoning_open.insert(item);
            }
            self.focus = crate::state::Focus::Assistant;
            return Update::redraw();
        }
        if let Some((job, location, _)) = regions.jobs.iter().find(|(_, _, r)| contains(*r, x, y)) {
            return self.prompt_launch_job(job.clone(), location.clone());
        }
        if let Some((tab, _)) = regions.asset_tabs.iter().find(|(_, r)| contains(*r, x, y)) {
            self.focus = Focus::Detail;
            return self.set_asset_tab(*tab);
        }
        if let Some((kind, index, _)) = regions.cells.iter().find(|(_, _, r)| contains(*r, x, y)) {
            return self.pick(*kind, *index, double);
        }
        // Later lists are drawn on top (detail panes over lists).
        if let Some(list) = regions.lists.iter().rev().find(|l| contains(l.rect, x, y)) {
            if let Some(index) = row_at(list, y) {
                return self.pick(list.kind, index, double);
            }
            self.focus = focus_of(list.kind);
            return Update::redraw();
        }
        if let Some((focus, _)) = regions.panes.iter().rev().find(|(_, r)| contains(*r, x, y)) {
            self.focus = *focus;
            return Update::redraw();
        }
        Update::none()
    }

    fn modal_click(&mut self, x: u16, y: u16, double: bool) -> Update<Msg> {
        let regions = self.regions.borrow().clone();
        if !regions.modal.is_some_and(|r| contains(r, x, y)) {
            return self.close_modal();
        }
        if let Some(update) = self.field_click(regions.field, x, y) {
            return update;
        }
        if let Some((hit, _)) = regions.favorites.iter().find(|(_, r)| contains(*r, x, y)) {
            return self.favorites_click(*hit);
        }
        if let Some((hit, _)) = regions.launch.iter().find(|(_, r)| contains(*r, x, y)) {
            return self.launch_click(*hit, double);
        }
        if let Some((action, _)) = regions.keys.iter().find(|(_, r)| contains(*r, x, y)) {
            return self.dispatch_action(*action);
        }
        if let Some(list) = regions.lists.iter().rev().find(|l| contains(l.rect, x, y))
            && let Some(index) = row_at(list, y)
        {
            return self.pick(list.kind, index, double);
        }
        Update::none()
    }

    /// A shift+click on the launch dialog's strip or first list chooses
    /// the range from the last toggled partition.
    fn launch_shift_click(&mut self, x: u16, y: u16) -> Option<Update<Msg>> {
        let hit = self
            .regions
            .borrow()
            .launch
            .iter()
            .find(|(_, r)| contains(*r, x, y))
            .map(|(h, _)| *h)?;
        let (crate::launch::Hit::Row(0, index) | crate::launch::Hit::Strip(index, _)) = hit else {
            return None;
        };
        Some(self.launch_extend_to(index))
    }

    /// A click in a text box moves its cursor there (a filter that is not
    /// being edited starts editing first).
    fn field_click(
        &mut self,
        field: Option<crate::state::FieldRegion>,
        x: u16,
        y: u16,
    ) -> Option<Update<Msg>> {
        let field = field.filter(|f| y == f.y && x >= f.x && x < f.x + f.width)?;
        let mut column = x - field.x;
        if field.bar.is_some_and(|bar| column > bar) {
            column -= 1;
        }
        let mut update = Update::redraw();
        if self.modal.is_none() && !self.editing() {
            update = update.merge(self.run_action(Action::Filter));
        }
        let text = self.active_field()?;
        text.place_cursor(column);
        Some(update)
    }

    fn wheel(&mut self, x: u16, y: u16, delta: isize) -> Update<Msg> {
        if let Some(Modal::Appearance(_)) = self.modal.as_ref() {
            let contrast = self
                .regions
                .borrow()
                .lists
                .iter()
                .find(|l| l.kind == ListKind::Contrast && contains(l.rect, x, y))
                .and_then(|l| row_at(l, y));
            return match contrast.and_then(|i| {
                bcode_tui_theme::picker::contrast::ContrastRow::ALL
                    .get(i)
                    .copied()
            }) {
                Some(row) => self.appearance_contrast(row, Some(delta < 0)),
                None => self.appearance_step(delta.signum()),
            };
        }
        if matches!(self.modal, Some(Modal::Launch(_))) {
            let action = if delta < 0 {
                Action::LaunchUp
            } else {
                Action::LaunchDown
            };
            // The wheel scrolls the list under the pointer.
            let over = self
                .regions
                .borrow()
                .launch
                .iter()
                .find(|(_, r)| contains(*r, x, y))
                .map(|(h, _)| *h);
            if let (Some(crate::launch::Hit::Row(dim, _)), Some(Modal::Launch(launch))) =
                (over, self.modal.as_mut())
            {
                launch.focus = crate::launch::Section::List(dim);
            }
            let mut update = Update::none();
            for _ in 0..delta.unsigned_abs() {
                update = update.merge(self.launch_action(action));
            }
            return update;
        }
        if let Some(modal) = self.modal.as_ref() {
            return match modal {
                Modal::Palette { .. }
                | Modal::Env { .. }
                | Modal::Layout { .. }
                | Modal::Context(_) => {
                    let list = self.regions.borrow().lists.iter().rev().copied().next();
                    list.map_or_else(Update::none, |l| {
                        let index = shift(self.cursor(l.kind), delta, l.len);
                        self.pick(l.kind, index, false)
                    })
                }
                _ => {
                    let action = if delta < 0 {
                        Action::ScrollUp
                    } else {
                        Action::ScrollDown
                    };
                    let mut update = Update::none();
                    for _ in 0..delta.unsigned_abs() {
                        update = update.merge(self.run_action(action));
                    }
                    update
                }
            };
        }
        let regions = self.regions.borrow().clone();
        if let Some(list) = regions.lists.iter().rev().find(|l| contains(l.rect, x, y)) {
            let index = shift(self.cursor(list.kind), delta, list.len);
            return self.pick(list.kind, index, false);
        }
        if let Some((focus, _)) = regions.panes.iter().rev().find(|(_, r)| contains(*r, x, y)) {
            self.focus = *focus;
        }
        self.move_focused(delta)
    }

    /// The cursor of a list.
    pub(crate) fn cursor(&self, kind: ListKind) -> usize {
        let page = self.runs.page.as_ref();
        match kind {
            ListKind::Sidebar => self.assets.sidebar.selected,
            ListKind::Assets => self.assets.rows.selected,
            ListKind::Lineage => self.assets.lineage_cursor,
            ListKind::Events => self.assets.events_cursor,
            ListKind::AssetRuns => self.assets.asset_runs_cursor,
            ListKind::Evaluations => self.assets.evaluation_cursor,
            ListKind::Partitions => self.assets.partition_cursor,
            ListKind::Runs => self.runs.rows.selected,
            ListKind::RunSteps => page.map_or(0, |p| p.step_cursor),
            ListKind::RunLogs => page.map_or(0, |p| p.log_cursor),
            ListKind::Instigators => self.automation.rows.selected,
            ListKind::Ticks => self.automation.tick_cursor,
            ListKind::Backfills => self.backfills.rows.selected,
            ListKind::Locations => self.locations_view.rows.selected,
            ListKind::Palette | ListKind::Envs => match &self.modal {
                Some(Modal::Palette { rows, .. } | Modal::Env { rows }) => rows.selected,
                _ => 0,
            },
            ListKind::Appearance => match &self.modal {
                Some(Modal::Appearance(picker)) => picker.model.cursor(),
                _ => 0,
            },
            ListKind::Contrast => 0,
            ListKind::Layout => match &self.modal {
                Some(Modal::Layout { rows }) => rows.selected,
                _ => 0,
            },
            ListKind::Context => match &self.modal {
                Some(Modal::Context(menu)) => menu.rows.selected,
                _ => 0,
            },
        }
    }

    /// Move a list's cursor to `index` (as the arrow keys would), then press
    /// enter on a double click.
    pub(crate) fn pick(&mut self, kind: ListKind, index: usize, activate: bool) -> Update<Msg> {
        let mut update = match kind {
            // Context menus run an entry on a single click.
            ListKind::Context => {
                let _ = self.highlight_context_item(index);
                return self.run_context_item();
            }
            ListKind::Appearance => return self.appearance_pick(index, activate),
            ListKind::Contrast => {
                let row = bcode_tui_theme::picker::contrast::ContrastRow::ALL
                    .get(index)
                    .copied();
                return row.map_or_else(Update::none, |row| self.appearance_contrast(row, None));
            }
            ListKind::Palette | ListKind::Envs | ListKind::Layout => {
                if let Some(
                    Modal::Palette { rows, .. } | Modal::Env { rows } | Modal::Layout { rows },
                ) = self.modal.as_mut()
                {
                    rows.selected = index;
                }
                Update::redraw()
            }
            ListKind::Partitions => {
                self.focus = Focus::Detail;
                self.assets.partition_cursor = index;
                Update::redraw()
            }
            _ => {
                self.focus = focus_of(kind);
                if kind == ListKind::RunLogs
                    && let Some(page) = self.runs.page.as_mut()
                {
                    page.follow = false;
                }
                let current = isize::try_from(self.cursor(kind)).unwrap_or(0);
                let target = isize::try_from(index).unwrap_or(0);
                if target == current {
                    Update::redraw()
                } else {
                    self.move_focused(target - current)
                }
            }
        };
        if activate {
            let open = if matches!(kind, ListKind::Palette | ListKind::Envs | ListKind::Layout) {
                Action::MenuConfirm
            } else {
                Action::Open
            };
            update = update.merge(self.run_action(open));
        } else if kind == ListKind::Sidebar {
            // A click on a location or group scopes the list to it.
            update = update.merge(self.run_action(Action::SidebarApply));
        }
        update
    }
}

/// The item under row `y` of a list, if any.
fn row_at(list: &ListRegion, y: u16) -> Option<usize> {
    let index = list.first + usize::from(y - list.rect.y);
    (index < list.len).then_some(index)
}

/// `cursor + delta`, clamped to the list.
fn shift(cursor: usize, delta: isize, len: usize) -> usize {
    let max = isize::try_from(len.saturating_sub(1)).unwrap_or(0);
    usize::try_from(
        isize::try_from(cursor)
            .unwrap_or(0)
            .saturating_add(delta)
            .clamp(0, max),
    )
    .unwrap_or(0)
}

/// The pane that owns a list.
pub const fn focus_of(kind: ListKind) -> Focus {
    match kind {
        ListKind::Sidebar => Focus::Sidebar,
        ListKind::Assets
        | ListKind::Runs
        | ListKind::Instigators
        | ListKind::Backfills
        | ListKind::Locations
        | ListKind::RunSteps
        | ListKind::Palette
        | ListKind::Envs
        | ListKind::Appearance
        | ListKind::Contrast
        | ListKind::Layout
        | ListKind::Context => Focus::List,
        ListKind::Lineage
        | ListKind::Events
        | ListKind::AssetRuns
        | ListKind::Evaluations
        | ListKind::Partitions
        | ListKind::RunLogs
        | ListKind::Ticks => Focus::Detail,
    }
}
