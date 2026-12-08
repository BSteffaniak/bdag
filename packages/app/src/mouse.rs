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

use bmux_keyboard::{KeyCode, KeyStroke, Modifiers};
use bmux_tui::event::{MouseButton, MouseEvent, MouseEventKind};
use bmux_tui::geometry::Rect;
use bmux_tui_runtime::Update;

use crate::msg::Msg;
use crate::state::{App, Focus, ListKind, ListRegion, Modal, RunPane};

/// Two clicks on one cell within this make a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// Rows per wheel notch.
const WHEEL_ROWS: isize = 3;

const fn contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

const fn key(code: KeyCode) -> KeyStroke {
    KeyStroke {
        key: code,
        modifiers: Modifiers::NONE,
    }
}

impl App {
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
                    self.modal_click(x, y, double)
                } else {
                    self.click(x, y, double)
                }
            }
            MouseEventKind::ScrollUp => self.wheel(x, y, -WHEEL_ROWS),
            MouseEventKind::ScrollDown => self.wheel(x, y, WHEEL_ROWS),
            _ => Update::none(),
        }
    }

    fn click(&mut self, x: u16, y: u16, double: bool) -> Update<Msg> {
        let regions = self.regions.borrow().clone();
        if let Some((screen, _)) = regions.tabs.iter().find(|(_, r)| contains(*r, x, y)) {
            return self.switch_tab(*screen);
        }
        if let Some((stroke, _)) = regions.keys.iter().find(|(_, r)| contains(*r, x, y)) {
            return self.dispatch_key(*stroke);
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
        if let Some((pane, _)) = regions.run_panes.iter().find(|(_, r)| contains(*r, x, y))
            && let Some(page) = self.runs.page.as_mut()
        {
            page.pane = *pane;
            self.focus = Focus::Detail;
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
            return self.dispatch_key(key(KeyCode::Escape));
        }
        if let Some((stroke, _)) = regions.keys.iter().find(|(_, r)| contains(*r, x, y)) {
            return self.dispatch_key(*stroke);
        }
        if let Some(list) = regions.lists.iter().rev().find(|l| contains(l.rect, x, y))
            && let Some(index) = row_at(list, y)
        {
            return self.pick(list.kind, index, double);
        }
        Update::none()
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
        if let Some(modal) = self.modal.as_ref() {
            return match modal {
                Modal::Palette { .. } | Modal::Env { .. } => {
                    let list = self.regions.borrow().lists.iter().rev().copied().next();
                    list.map_or_else(Update::none, |l| {
                        let index = shift(self.cursor(l.kind), delta, l.len);
                        self.pick(l.kind, index, false)
                    })
                }
                _ => {
                    let code = if delta < 0 { 'k' } else { 'j' };
                    let mut update = Update::none();
                    for _ in 0..delta.unsigned_abs() {
                        update = update.merge(self.dispatch_key(key(KeyCode::Char(code))));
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
    fn cursor(&self, kind: ListKind) -> usize {
        let page = self.runs.page.as_ref();
        match kind {
            ListKind::Sidebar => self.assets.sidebar.selected,
            ListKind::Assets => self.assets.rows.selected,
            ListKind::Lineage => self.assets.lineage_cursor,
            ListKind::Events => self.assets.events_cursor,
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
        }
    }

    /// Move a list's cursor to `index` (as the arrow keys would), then press
    /// enter on a double click.
    fn pick(&mut self, kind: ListKind, index: usize, activate: bool) -> Update<Msg> {
        let mut update = match kind {
            ListKind::Appearance => return self.appearance_pick(index, activate),
            ListKind::Contrast => {
                let row = bcode_tui_theme::picker::contrast::ContrastRow::ALL
                    .get(index)
                    .copied();
                return row.map_or_else(Update::none, |row| self.appearance_contrast(row, None));
            }
            ListKind::Palette | ListKind::Envs => {
                if let Some(Modal::Palette { rows, .. } | Modal::Env { rows }) = self.modal.as_mut()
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
                if let Some(page) = self.runs.page.as_mut() {
                    match kind {
                        ListKind::RunSteps => page.pane = RunPane::Steps,
                        ListKind::RunLogs => {
                            page.pane = RunPane::Logs;
                            page.follow = false;
                        }
                        _ => {}
                    }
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
            update = update.merge(self.dispatch_key(key(KeyCode::Enter)));
        } else if kind == ListKind::Sidebar {
            // A click on a location or group scopes the list to it.
            update = update.merge(self.dispatch_key(key(KeyCode::Char(' '))));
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
const fn focus_of(kind: ListKind) -> Focus {
    match kind {
        ListKind::Sidebar => Focus::Sidebar,
        ListKind::Assets
        | ListKind::Runs
        | ListKind::Instigators
        | ListKind::Backfills
        | ListKind::Locations
        | ListKind::Palette
        | ListKind::Envs
        | ListKind::Appearance
        | ListKind::Contrast => Focus::List,
        ListKind::Lineage
        | ListKind::Events
        | ListKind::Partitions
        | ListKind::RunSteps
        | ListKind::RunLogs
        | ListKind::Ticks => Focus::Detail,
    }
}
