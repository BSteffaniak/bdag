//! Keys, mouse, and animation frames for the asset graph canvas.
//!
//! Gestures go through the plane's [`PlaneController`]; this module is
//! bdag's policy on what they mean ([`PlaneOutcome`]): a click selects an
//! asset alone, ctrl+click toggles it in the multi-selection, alt+click adds
//! the range along its lineage, a click on the selected asset opens its
//! details (or unfolds a folded cluster), ctrl+drag toggles every asset in
//! the box, and a click on empty canvas clears the selection. Keys reach
//! the plane only through actions of [`crate::keymap`].
//!
//! [`PlaneController`]: bmux_tui_components::plane::PlaneController

use std::collections::BTreeSet;
use std::time::Instant;

use crate::keymap::Action;
use bdag_assistant_models::Screen;
use bdag_client::models::{AssetKey, AssetStatus};
use bmux_tui::event::{MouseButton, MouseEvent, MouseEventKind};
use bmux_tui::geometry::Point;
use bmux_tui_components::plane::{ExpandedItem, Heading, PlaneOutcome};
use bmux_tui_runtime::{TimerId, Update};

use crate::graph_view::{input_context, item, node};
use crate::msg::Msg;
use crate::state::{App, AssetView, Focus};

/// The animation frame timer.
pub const FRAME_TIMER: &str = "graph-frame";
/// Ticks of quiet in the filter before the graph lays out again.
const SYNC_DELAY: u64 = 2;
/// Largest graph laid out on the UI thread (bigger ones go to a task).
const INLINE_LAYOUT: usize = 400;
/// Most statuses requested for what is on screen at once.
const STATUS_BATCH: usize = 250;

impl App {
    /// Whether the graph canvas is showing.
    #[must_use]
    pub fn graph_active(&self) -> bool {
        self.tab == Screen::Assets && self.assets.view == AssetView::Graph
    }

    /// Switch the assets tab between list and graph.
    pub fn toggle_graph(&mut self) -> Update<Msg> {
        self.assets.view = match self.assets.view {
            AssetView::List => AssetView::Graph,
            AssetView::Graph => AssetView::List,
        };
        self.focus = Focus::List;
        if self.assets.view == AssetView::List {
            self.assets.graph.left_with = Some(self.graph_selected());
            return Update::redraw();
        }
        self.assets.graph.detail_open = false;
        let left_with = self.assets.graph.left_with.take();
        let same_layout = !self.assets.graph.stale(&self.assets.visible);
        match left_with {
            // Back to the same graph: the camera stays where it was, and
            // moves only to show an asset picked in the list meanwhile.
            Some(before) if same_layout => {
                let now = self.graph_selected();
                if now != before
                    && let Some(node) = now
                {
                    self.assets.graph.reveal(node);
                }
            }
            _ => self.assets.graph.needs_framing = true,
        }
        self.sync_graph()
            .merge(self.request_latest_window())
            .merge(Update::redraw())
    }

    /// Rebuild the layout when the visible assets changed: inline for small
    /// graphs, in the background for large ones (the old layout stays on
    /// screen meanwhile).
    pub fn sync_graph(&mut self) -> Update<Msg> {
        if self.assets.view != AssetView::Graph {
            return Update::none();
        }
        // While the filter is being typed, a large selection waits for a
        // pause (the title says it is laying out); a small one lays out at
        // once, so the graph never shows what the filter no longer selects.
        if self.assets.filter_editing
            && self.assets.graph.layout.is_some()
            && self.assets.visible.len() > INLINE_LAYOUT
        {
            self.assets.graph.sync_at = Some(self.tick + SYNC_DELAY);
            return Update::none();
        }
        self.assets.graph.sync_at = None;
        let anchor = self.graph_anchor();
        let Some(graph) = self.graph().cloned() else {
            return Update::none();
        };
        let view = &mut self.assets.graph;
        let key = view.key(&self.assets.visible);
        if !view.stale(&key.visible) || view.pending.as_ref() == Some(&key) {
            return Update::none();
        }
        if key.visible.len() <= INLINE_LAYOUT || self.hub.get().is_none() {
            view.build(&graph, key);
            self.restore_anchor(anchor);
            return Update::redraw();
        }
        view.pending = Some(key.clone());
        view.anchor_after = anchor;
        Update::redraw().with_command(crate::tasks::graph_layout(graph, key))
    }

    /// A background layout finished.
    pub fn graph_layout_done(
        &mut self,
        key: crate::graph_view::LayoutKey,
        layout: std::sync::Arc<bdag_graph::Layout>,
    ) -> Update<Msg> {
        // Ignore layouts for a filter or folds the user has since changed.
        if key != self.assets.graph.key(&self.assets.visible) {
            return Update::none();
        }
        self.assets.graph.install(key, layout);
        let anchor = self.assets.graph.anchor_after.take();
        self.restore_anchor(anchor);
        self.request_latest_window().merge(Update::redraw())
    }

    /// The selected asset (graph index) and where it is on screen, to keep
    /// it in place across a new layout.
    fn graph_anchor(&self) -> Option<(usize, (f64, f64))> {
        let view = &self.assets.graph;
        let layout = view.layout.as_ref()?;
        let index = self.graph()?.index(self.selected_asset()?)?;
        let (x, y) = layout.center(layout.position(index)?);
        Some((index, view.plane.to_screen(x, y)))
    }

    /// Put the anchored asset back where it was on screen (when it is still
    /// laid out), instead of framing the new layout.
    fn restore_anchor(&mut self, anchor: Option<(usize, (f64, f64))>) {
        let Some((index, screen)) = anchor else {
            return;
        };
        let view = &mut self.assets.graph;
        let Some(world) = view
            .layout
            .as_ref()
            .and_then(|l| l.position(index).map(|p| l.center(p)))
        else {
            return;
        };
        view.plane.place(world, screen);
        view.needs_framing = false;
    }

    /// The selected asset's position in the layout.
    pub(crate) fn graph_selected(&self) -> Option<usize> {
        let layout = self.assets.graph.layout.as_ref()?;
        let index = self.graph()?.index(self.selected_asset()?)?;
        layout.position(index)
    }

    /// The graph index of the asset at a layout position (a folded
    /// cluster's first asset).
    fn graph_index(&self, node: usize) -> Option<usize> {
        self.assets
            .graph
            .layout
            .as_ref()
            .and_then(|l| l.nodes.get(node))
            .map(|n| n.index)
    }

    /// Select the asset at a layout position.
    fn graph_select(&mut self, node: usize) -> Update<Msg> {
        let Some(index) = self.graph_index(node) else {
            return Update::none();
        };
        let Some(row) = self.assets.visible.iter().position(|v| *v == index) else {
            return Update::none();
        };
        self.assets.graph.deselected = false;
        self.assets.rows.selected = row;
        self.assets
            .rows
            .clamp(self.assets.visible.len(), self.viewport_rows);
        self.assets.graph.reveal(node);
        self.after_asset_selection().merge(self.kick())
    }

    /// After the selection moved elsewhere (palette, history, lineage
    /// "go"): bring it into view.
    pub fn graph_follow_selection(&mut self) -> Update<Msg> {
        if !self.graph_active() {
            return Update::none();
        }
        let Some(node) = self.graph_selected() else {
            return Update::none();
        };
        self.assets.graph.reveal(node);
        self.kick()
    }

    /// Start (or keep) the frame timer while the camera moves.
    fn kick(&mut self) -> Update<Msg> {
        let view = &mut self.assets.graph;
        let next = view.input.kick(&view.plane, Instant::now());
        self.schedule_frame(next)
    }

    /// Schedule the frame a camera motion asked for. Headless (tests),
    /// there is no runtime, so the camera arrives at once.
    fn schedule_frame(&mut self, next: Option<Instant>) -> Update<Msg> {
        let view = &mut self.assets.graph;
        if let Some(hub) = self.hub.get() {
            if next.is_some() {
                hub.schedule_timer_after(
                    TimerId::new(FRAME_TIMER),
                    view.input.config.frame_interval,
                );
            }
        } else {
            if view.plane.is_animating() {
                view.plane.settle();
            }
            // Nothing will fire: forget any frame the motion asked for.
            let _ = view.input.frame(&mut view.plane, Instant::now());
        }
        Update::redraw()
    }

    /// Advance the camera one frame.
    pub fn on_graph_frame(&mut self) -> Update<Msg> {
        let view = &mut self.assets.graph;
        let next = view.input.frame(&mut view.plane, Instant::now());
        let update = if next.is_some() {
            self.schedule_frame(next)
        } else {
            self.request_latest_window().merge(Update::redraw())
        };
        update.merge(Update::redraw())
    }

    /// Housekeeping on the regular tick: start pending animations (such as
    /// the opening glide) and fetch status for what came into view.
    pub fn graph_tick(&mut self) -> Update<Msg> {
        if !self.graph_active() {
            return Update::none();
        }
        let view = &self.assets.graph;
        let mut update = if view.plane.is_animating() && !view.input.frame_scheduled() {
            self.kick()
        } else {
            Update::none()
        };
        if self.assets.graph.sync_at.is_some_and(|at| self.tick >= at) {
            // The filter paused: lay out what it selects now.
            let editing = std::mem::replace(&mut self.assets.filter_editing, false);
            update = update.merge(self.sync_graph());
            self.assets.filter_editing = editing;
        }
        update.merge(self.request_latest_window())
    }

    /// Keys whose status should be fetched: what is on screen, nearest the
    /// center first.
    #[must_use]
    pub fn graph_status_keys(&self) -> Vec<AssetKey> {
        let (Some(layout), Some(graph)) = (self.assets.graph.layout.as_ref(), self.graph()) else {
            return Vec::new();
        };
        let view = &self.assets.graph;
        view.plane
            .visible_by_distance(&view.index)
            .into_iter()
            .map(node)
            .flat_map(|i| {
                layout
                    .folds
                    .get(&i)
                    .map_or_else(|| vec![layout.nodes[i].index], |f| f.members.clone())
            })
            .take(STATUS_BATCH)
            .map(|i| graph.nodes()[i].asset_key.clone())
            .collect()
    }

    /// Camera and graph actions (pan, zoom, fit, focus, trace, details).
    pub(crate) fn graph_action(&mut self, action: Action) -> Update<Msg> {
        if !self.graph_active() {
            return Update::none();
        }
        let selected = self.graph_selected().map(item);
        let now = Instant::now();
        let view = &mut self.assets.graph;
        // Before the first layout there is nothing to fit or focus.
        if view.layout.is_none() {
            match action {
                Action::GraphFit => return Update::redraw(),
                Action::GraphFocus | Action::GraphLineage => return Update::none(),
                _ => {}
            }
        }
        let (plane, input, index) = (&mut view.plane, &mut view.input, &view.index);
        let response = match action {
            Action::PanLeft => input.pan(plane, Heading::Left, now),
            Action::PanRight => input.pan(plane, Heading::Right, now),
            Action::PanUp => input.pan(plane, Heading::Up, now),
            Action::PanDown => input.pan(plane, Heading::Down, now),
            Action::ZoomIn => input.zoom_in(plane, index, selected, now),
            Action::ZoomOut => input.zoom_out(plane, index, selected, now),
            Action::GraphFit => input.fit(plane, index, now),
            Action::GraphFocus => {
                let marked: Vec<_> = view.layout.as_ref().map_or_else(Vec::new, |layout| {
                    self.assets
                        .marked
                        .iter()
                        .filter_map(|i| layout.position(*i))
                        .map(item)
                        .collect()
                });
                input.focus(plane, index, selected, marked, now)
            }
            Action::GraphLineage => {
                let (Some(s), Some(layout)) = (selected, view.layout.as_ref()) else {
                    return Update::none();
                };
                let s = node(s);
                let mut members = layout.reachable(s, true);
                members.extend(layout.reachable(s, false));
                members.insert(s);
                input.frame_items(plane, index, members.into_iter().map(item), now)
            }
            Action::GraphTrace => {
                view.trace = !view.trace;
                return Update::redraw();
            }
            Action::GraphDetails => {
                if self.selected_asset().is_none() {
                    return Update::none();
                }
                if self.cursor_folded().is_some() {
                    return self.toggle_fold(false);
                }
                self.focus_asset_detail();
                return Update::redraw();
            }
            _ => return Update::none(),
        };
        self.schedule_frame(response.next_frame)
    }

    /// Whether a running asset is on the graph canvas (it pulses, so the
    /// canvas redraws a few times a second while the terminal has focus).
    #[must_use]
    pub fn graph_pulsing(&self) -> bool {
        if !self.graph_active() || !self.terminal_focused || self.modal.is_some() {
            return false;
        }
        let (Some(layout), Some(graph)) = (self.assets.graph.layout.as_ref(), self.graph()) else {
            return false;
        };
        self.assets.graph.visible_nodes().into_iter().any(|i| {
            let running =
                |g: usize| self.asset_status(&graph.nodes()[g].asset_key) == AssetStatus::Running;
            layout.folds.get(&i).map_or_else(
                || running(layout.nodes[i].index),
                |f| f.members.iter().any(|m| running(*m)),
            )
        })
    }

    /// The folded cluster the cursor's asset is drawn in, if any.
    #[must_use]
    pub fn cursor_folded(&self) -> Option<bdag_graph::Cluster> {
        let node = self.graph()?.get(self.selected_asset()?)?;
        bdag_graph::Cluster::folded(node, &self.assets.graph.folded)
    }

    /// Unfold the cluster the cursor is in, or fold the cursor's group (or
    /// its code location).
    pub(crate) fn toggle_fold(&mut self, location: bool) -> Update<Msg> {
        let Some(node) = self
            .selected_asset()
            .and_then(|k| self.graph()?.get(k))
            .cloned()
        else {
            return Update::none();
        };
        let folded = &mut self.assets.graph.folded;
        if let Some(cluster) = bdag_graph::Cluster::folded(&node, folded) {
            folded.remove(&cluster);
        } else if location {
            // Folding a location replaces folds of its groups.
            let name = node.repository.location.name;
            folded.retain(
                |c| !matches!(c, bdag_graph::Cluster::Group { location, .. } if *location == name),
            );
            folded.insert(bdag_graph::Cluster::Location(name));
        } else {
            folded.insert(bdag_graph::Cluster::group_of(&node));
        }
        self.sync_graph().merge(self.request_latest_window())
    }

    /// Fold every group shown, or unfold everything when anything is folded.
    pub(crate) fn toggle_fold_all(&mut self) -> Update<Msg> {
        if self.assets.graph.folded.is_empty() {
            let Some(graph) = self.graph().cloned() else {
                return Update::none();
            };
            self.assets.graph.folded = self
                .assets
                .visible
                .iter()
                .map(|i| bdag_graph::Cluster::group_of(&graph.nodes()[*i]))
                .collect();
        } else {
            self.assets.graph.folded.clear();
        }
        self.assets.graph.needs_framing = true;
        let update = self.sync_graph();
        // Show the new shape whole rather than wherever the cursor was.
        self.assets.graph.needs_framing = true;
        update.merge(self.request_latest_window())
    }

    /// Move the selection toward `heading`, preferring direct neighbors
    /// along the flow; with nothing selected, start nearest the middle of
    /// the screen.
    pub(crate) fn graph_move(&mut self, heading: Heading) -> Update<Msg> {
        let selected = self.graph_selected();
        let view = &self.assets.graph;
        let linked: BTreeSet<_> = match (selected, view.layout.as_ref(), heading) {
            (Some(s), Some(layout), Heading::Left) => layout.parents(s),
            (Some(s), Some(layout), Heading::Right) => layout.children(s),
            _ => Vec::new(),
        }
        .into_iter()
        .map(item)
        .collect();
        let next = view.input.move_selection(
            &view.plane,
            &view.index,
            selected.map(item),
            heading,
            &linked,
        );
        next.map_or_else(Update::none, |n| self.graph_select(node(n)))
    }

    /// Mouse on the graph canvas. `None` when the pointer is elsewhere.
    pub fn on_graph_mouse(&mut self, mouse: &MouseEvent) -> Option<Update<Msg>> {
        if !self.graph_active() || self.modal.is_some() {
            return None;
        }
        let selected = self.graph_selected();
        let view = &mut self.assets.graph;
        let expanded: Vec<ExpandedItem> = view.expanded.into_iter().collect();
        let context = input_context(&view.index, view.overview.as_ref(), &expanded, selected);
        let response = view
            .input
            .handle_mouse(mouse, &mut view.plane, &context, Instant::now());
        Some(match response.outcome {
            PlaneOutcome::Ignored => return None,
            // A release with no press in progress still settles the view.
            PlaneOutcome::Redraw if matches!(mouse.kind, MouseEventKind::Up(_)) => {
                self.request_latest_window().merge(Update::redraw())
            }
            PlaneOutcome::Redraw | PlaneOutcome::Hover(_) | PlaneOutcome::BoxSelecting { .. } => {
                Update::redraw()
            }
            PlaneOutcome::Handled | PlaneOutcome::ContextAt { .. } => Update::none(),
            PlaneOutcome::Pressed { .. } | PlaneOutcome::OverviewJump => {
                self.focus = Focus::List;
                Update::redraw()
            }
            PlaneOutcome::CameraMoved => self.schedule_frame(response.next_frame),
            PlaneOutcome::Click { item, modifiers } => {
                let node = node(item);
                let index = self.graph_index(node);
                if modifiers.ctrl {
                    index.map_or_else(Update::none, |i| self.toggle_mark(i))
                } else if modifiers.alt {
                    index.map_or_else(Update::none, |i| self.mark_range(i))
                } else {
                    // A plain click selects just this asset.
                    self.assets.marked.clear();
                    self.assets.anchor = index;
                    self.graph_select(node)
                }
            }
            PlaneOutcome::Activate(_) if self.cursor_folded().is_some() => {
                // Clicking a selected folded cluster opens it.
                self.toggle_fold(false)
            }
            PlaneOutcome::Activate(_) => {
                self.assets.marked.clear();
                self.focus_asset_detail();
                Update::redraw()
            }
            // A click on empty canvas clears the selection.
            PlaneOutcome::EmptyClick => self.graph_deselect(),
            PlaneOutcome::BoxSelect { items, .. } => {
                let indices: Vec<usize> = items
                    .into_iter()
                    .filter_map(|i| self.graph_index(node(i)))
                    .collect();
                self.toggle_marks(indices)
            }
            PlaneOutcome::DragEnded => self.request_latest_window().merge(Update::redraw()),
        })
    }

    /// Select nothing: no asset, no multi-selection, no detail.
    pub(crate) fn graph_deselect(&mut self) -> Update<Msg> {
        self.assets.marked.clear();
        self.assets.anchor = None;
        self.assets.graph.deselected = true;
        self.assets.graph.detail_open = false;
        self.assets.graph.trace = false;
        self.focus = Focus::List;
        self.after_asset_selection()
    }

    /// For a right click on the canvas: select the node under the pointer
    /// (keeping the selection if it is in it). `None` off the canvas.
    pub(crate) fn graph_select_at(
        &mut self,
        x: u16,
        y: u16,
    ) -> Option<(crate::context::Place, Update<Msg>)> {
        use crate::context::Place;
        if !self.graph_active() {
            return None;
        }
        let selected = self.graph_selected();
        let view = &mut self.assets.graph;
        let expanded: Vec<ExpandedItem> = view.expanded.into_iter().collect();
        let press = MouseEvent::new(MouseEventKind::Down(MouseButton::Right), Point::new(x, y));
        let context = input_context(&view.index, view.overview.as_ref(), &expanded, selected);
        let outcome = view
            .input
            .handle_mouse(&press, &mut view.plane, &context, Instant::now())
            .outcome;
        let PlaneOutcome::ContextAt { item, .. } = outcome else {
            return None;
        };
        self.focus = Focus::List;
        let Some(node) = item.map(node) else {
            return Some((Place::GraphCanvas, Update::redraw()));
        };
        let index = self.graph_index(node);
        if index.is_some_and(|i| !self.assets.marked.contains(&i)) {
            self.assets.marked.clear();
            self.assets.anchor = index;
        }
        let update = if selected == Some(node) {
            Update::redraw()
        } else {
            self.graph_select(node)
        };
        Some((Place::GraphNode, update))
    }

    /// The screen cell at the middle of the selected node, if on screen.
    pub(crate) fn graph_selection_point(&self) -> Option<(u16, u16)> {
        let node = self.graph_selected()?;
        let view = &self.assets.graph;
        let (cx, cy) = view.rect(node)?.center();
        let (sx, sy) = view.plane.to_screen(cx, cy);
        let v = view.plane.viewport();
        let (x, y) = (sx.floor(), sy.floor());
        (x >= f64::from(v.x)
            && x < f64::from(v.right())
            && y >= f64::from(v.y)
            && y < f64::from(v.bottom()))
        .then(|| {
            // In range, checked above.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let point = (x as u16, y as u16);
            point
        })
    }
}
