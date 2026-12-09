//! Keys, mouse, and animation frames for the asset graph canvas.

use std::time::{Duration, Instant};

use crate::keymap::Action;
use bdag_assistant_models::Screen;
use bdag_client::models::{AssetKey, AssetStatus};
use bdag_graph::Bounds;
use bmux_tui::event::{MouseButton, MouseEvent, MouseEventKind};
use bmux_tui_runtime::{TimerId, Update};

use crate::graph_view::{Drag, Heading, READ_ZOOM};
use crate::msg::Msg;
use crate::state::{App, AssetView, Focus};

/// The animation frame timer.
pub const FRAME_TIMER: &str = "graph-frame";
/// Frame spacing while the camera moves.
const FRAME: Duration = Duration::from_millis(16);
/// Zoom per scroll notch (trackpads send many small notches).
const SCROLL_ZOOM: f64 = 1.1;
/// Zoom per key press.
const KEY_ZOOM: f64 = 1.6;
/// Ticks of quiet in the filter before the graph lays out again.
const SYNC_DELAY: u64 = 2;
/// Largest graph laid out on the UI thread (bigger ones go to a task).
const INLINE_LAYOUT: usize = 400;
/// Most statuses requested for what is on screen at once.
const STATUS_BATCH: usize = 250;

/// Squared visual distance from `(cx, cy)` (rows count double).
fn d(p: (f64, f64), cx: f64, cy: f64) -> f64 {
    let (dx, dy) = (p.0 - cx, (p.1 - cy) * 2.0);
    dx.mul_add(dx, dy * dy)
}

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
        Some((index, view.to_screen(x, y)))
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
        view.place(world, screen);
        view.needs_framing = false;
    }

    /// The selected asset's position in the layout.
    pub(crate) fn graph_selected(&self) -> Option<usize> {
        let layout = self.assets.graph.layout.as_ref()?;
        let index = self.graph()?.index(self.selected_asset()?)?;
        layout.position(index)
    }

    /// Select the asset at a layout position.
    fn graph_select(&mut self, node: usize) -> Update<Msg> {
        let Some(index) = self
            .assets
            .graph
            .layout
            .as_ref()
            .and_then(|l| l.nodes.get(node))
            .map(|n| n.index)
        else {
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
        if view.animating() && !view.frame_scheduled {
            match self.hub.get() {
                Some(hub) => {
                    view.frame_scheduled = true;
                    hub.schedule_timer_after(TimerId::new(FRAME_TIMER), FRAME);
                }
                // Headless (tests): no runtime, so arrive at once.
                None => view.settle(),
            }
        }
        Update::redraw()
    }

    /// Advance the camera one frame.
    pub fn on_graph_frame(&mut self) -> Update<Msg> {
        self.assets.graph.frame_scheduled = false;
        let moving = self.assets.graph.step(Instant::now());
        let update = if moving {
            self.kick()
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
        let mut update = if self.assets.graph.animating() && !self.assets.graph.frame_scheduled {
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
        let mut visible = view.visible_nodes();
        let (cx, cy) = (view.camera.x, view.camera.y);
        visible.sort_by(|a, b| {
            let da = layout.center(*a);
            let db = layout.center(*b);
            d(da, cx, cy).total_cmp(&d(db, cx, cy))
        });
        visible
            .into_iter()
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
        let view = &self.assets.graph;
        let (vw, vh) = (
            f64::from(view.viewport.width),
            f64::from(view.viewport.height),
        );
        match action {
            Action::PanLeft => self.graph_pan(-vw / 3.0, 0.0),
            Action::PanRight => self.graph_pan(vw / 3.0, 0.0),
            Action::PanUp => self.graph_pan(0.0, -vh / 2.0),
            Action::PanDown => self.graph_pan(0.0, vh / 2.0),
            Action::ZoomIn => self.graph_zoom_key(KEY_ZOOM),
            Action::ZoomOut => self.graph_zoom_key(1.0 / KEY_ZOOM),
            Action::GraphFit => {
                if let Some(bounds) = self.assets.graph.layout.as_ref().map(|l| l.bounds) {
                    self.assets.graph.frame(bounds);
                }
                self.kick()
            }
            Action::GraphFocus => self.graph_focus_selected(),
            Action::GraphLineage => self.graph_frame_lineage(),
            Action::GraphTrace => {
                self.assets.graph.trace = !self.assets.graph.trace;
                Update::redraw()
            }
            Action::GraphDetails => {
                if self.selected_asset().is_none() {
                    return Update::none();
                }
                if self.cursor_folded().is_some() {
                    return self.toggle_fold(false);
                }
                self.assets.graph.detail_open = true;
                self.focus = Focus::Detail;
                Update::redraw()
            }
            _ => Update::none(),
        }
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

    pub(crate) fn graph_move(&mut self, heading: Heading) -> Update<Msg> {
        let view = &self.assets.graph;
        let next = self.graph_selected().map_or_else(
            // Nothing selected yet: start nearest the middle of the screen.
            || {
                let layout = view.layout.as_ref();
                let (cx, cy) = (view.camera.x, view.camera.y);
                view.visible_nodes().into_iter().min_by(|a, b| {
                    let p = |i: usize| layout.map_or((0.0, 0.0), |l| l.center(i));
                    d(p(*a), cx, cy).total_cmp(&d(p(*b), cx, cy))
                })
            },
            |from| view.neighbor(from, heading),
        );
        next.map_or_else(Update::none, |n| self.graph_select(n))
    }

    fn graph_pan(&mut self, dx: f64, dy: f64) -> Update<Msg> {
        self.assets.graph.pan_by(dx, dy);
        self.kick()
    }

    /// Zoom around the selection when it is on screen, else the center.
    fn graph_zoom_key(&mut self, factor: f64) -> Update<Msg> {
        let at = self.graph_selected().and_then(|s| {
            let view = &self.assets.graph;
            let (x, y) = view.layout.as_ref()?.center(s);
            let (sx, sy) = view.to_screen(x, y);
            let v = view.viewport;
            let inside = sx >= f64::from(v.x)
                && sx < f64::from(v.right())
                && sy >= f64::from(v.y)
                && sy < f64::from(v.bottom());
            inside.then_some((sx, sy))
        });
        self.assets.graph.zoom_by(factor, at);
        self.kick()
    }

    /// Center on the selection at reading zoom; again for full detail.
    /// Focus the selected asset; with none, fit the marked assets, or with
    /// none of those either, everything.
    fn graph_focus_selected(&mut self) -> Update<Msg> {
        let Some(s) = self.graph_selected() else {
            let Some(layout) = self.assets.graph.layout.clone() else {
                return Update::none();
            };
            let marked: Vec<usize> = self
                .assets
                .marked
                .iter()
                .filter_map(|i| layout.position(*i))
                .collect();
            if marked.is_empty() {
                self.assets.graph.frame(layout.bounds);
                return self.kick();
            }
            return self.frame_positions(&layout, marked);
        };
        let view = &mut self.assets.graph;
        let zoom = if (view.target.zoom - READ_ZOOM).abs() < 0.05 {
            2.2
        } else {
            READ_ZOOM
        };
        view.focus(s, Some(zoom));
        self.kick()
    }

    /// Fit the selection and everything up- and downstream of it.
    fn graph_frame_lineage(&mut self) -> Update<Msg> {
        let Some(s) = self.graph_selected() else {
            return Update::none();
        };
        let Some(layout) = self.assets.graph.layout.clone() else {
            return Update::none();
        };
        let mut members = layout.reachable(s, true);
        members.extend(layout.reachable(s, false));
        members.insert(s);
        self.frame_positions(&layout, members)
    }

    /// Fit these laid-out nodes (layout positions).
    fn frame_positions(
        &mut self,
        layout: &bdag_graph::Layout,
        positions: impl IntoIterator<Item = usize>,
    ) -> Update<Msg> {
        let o = layout.options;
        let mut b = Bounds {
            min_x: f64::INFINITY,
            min_y: f64::INFINITY,
            max_x: f64::NEG_INFINITY,
            max_y: f64::NEG_INFINITY,
        };
        for i in positions {
            let n = &layout.nodes[i];
            b.min_x = b.min_x.min(n.x);
            b.min_y = b.min_y.min(n.y);
            b.max_x = b.max_x.max(n.x + o.node_width);
            b.max_y = b.max_y.max(n.y + o.node_height);
        }
        self.assets.graph.frame(b);
        self.kick()
    }

    /// Mouse on the graph canvas. `None` when the pointer is elsewhere.
    #[allow(clippy::too_many_lines)] // one match over every mouse gesture
    pub fn on_graph_mouse(&mut self, mouse: &MouseEvent) -> Option<Update<Msg>> {
        if !self.graph_active() || self.modal.is_some() {
            return None;
        }
        let (px, py) = (mouse.position.x, mouse.position.y);
        let view = &self.assets.graph;
        let v = view.viewport;
        let inside = px >= v.x && px < v.right() && py >= v.y && py < v.bottom();
        let dragging = view.drag.is_some();
        if !inside && !dragging {
            return None;
        }
        let at = (f64::from(px) + 0.5, f64::from(py) + 0.5);
        let on_minimap = view
            .minimap
            .is_some_and(|r| px >= r.x && px < r.right() && py >= r.y && py < r.bottom());
        Some(match mouse.kind {
            MouseEventKind::ScrollUp if mouse.modifiers.shift => self.graph_pan(-8.0, 0.0),
            MouseEventKind::ScrollDown if mouse.modifiers.shift => self.graph_pan(8.0, 0.0),
            MouseEventKind::ScrollUp => {
                self.assets.graph.zoom_by(SCROLL_ZOOM, Some(at));
                self.kick()
            }
            MouseEventKind::ScrollDown => {
                self.assets.graph.zoom_by(1.0 / SCROLL_ZOOM, Some(at));
                self.kick()
            }
            MouseEventKind::ScrollLeft => self.graph_pan(-6.0, 0.0),
            MouseEventKind::ScrollRight => self.graph_pan(6.0, 0.0),
            MouseEventKind::Down(MouseButton::Left | MouseButton::Middle) => {
                if self.focus != Focus::List {
                    self.focus = Focus::List;
                }
                let node = if on_minimap {
                    None
                } else {
                    self.assets.graph.node_at(px, py)
                };
                let camera = self.assets.graph.camera;
                self.assets.graph.drag = Some(Drag {
                    start: (px, py),
                    camera,
                    moved: false,
                    node,
                    minimap: on_minimap,
                    ctrl: mouse.modifiers.ctrl,
                    alt: mouse.modifiers.alt,
                });
                if on_minimap {
                    self.minimap_jump(px, py);
                }
                Update::redraw()
            }
            MouseEventKind::Drag(MouseButton::Left | MouseButton::Middle) => {
                let Some(mut drag) = self.assets.graph.drag else {
                    return Some(Update::none());
                };
                if drag.minimap {
                    self.minimap_jump(px, py);
                    return Some(Update::redraw());
                }
                let dx = f64::from(px) - f64::from(drag.start.0);
                let dy = f64::from(py) - f64::from(drag.start.1);
                if drag.moved || dx.abs() >= 1.0 || dy.abs() >= 1.0 {
                    drag.moved = true;
                    if drag.ctrl {
                        // ctrl+drag draws a selection region instead of panning.
                        self.assets.graph.region = Some((drag.start, (px, py)));
                    } else {
                        self.assets.graph.drag_to(drag.camera, dx, dy);
                    }
                    self.assets.graph.drag = Some(drag);
                }
                Update::redraw()
            }
            MouseEventKind::Up(_) => {
                let drag = self.assets.graph.drag.take();
                let region = self.assets.graph.region.take();
                let index_of = |app: &Self, node: usize| {
                    app.assets
                        .graph
                        .layout
                        .as_ref()
                        .and_then(|l| l.nodes.get(node))
                        .map(|n| n.index)
                };
                match drag {
                    Some(Drag {
                        moved: true,
                        ctrl: true,
                        ..
                    }) => region.map_or_else(Update::redraw, |(a, b)| self.toggle_region(a, b)),
                    Some(Drag {
                        moved: false,
                        node: Some(node),
                        minimap: false,
                        ctrl,
                        alt,
                        ..
                    }) => {
                        let index = index_of(self, node);
                        if ctrl {
                            index.map_or_else(Update::none, |i| self.toggle_mark(i))
                        } else if alt {
                            index.map_or_else(Update::none, |i| self.mark_range(i))
                        } else if self.graph_selected() == Some(node)
                            && self.cursor_folded().is_some()
                        {
                            // Clicking a selected folded cluster opens it.
                            self.toggle_fold(false)
                        } else if self.graph_selected() == Some(node) {
                            self.assets.marked.clear();
                            self.assets.graph.detail_open = true;
                            self.focus = Focus::Detail;
                            Update::redraw()
                        } else {
                            // A plain click selects just this asset.
                            self.assets.marked.clear();
                            self.assets.anchor = index;
                            self.graph_select(node)
                        }
                    }
                    // A click on empty canvas clears the selection.
                    Some(Drag {
                        moved: false,
                        node: None,
                        minimap: false,
                        ..
                    }) => self.graph_deselect(),
                    _ => self.request_latest_window().merge(Update::redraw()),
                }
            }
            MouseEventKind::Move => {
                let hover = if on_minimap {
                    None
                } else {
                    self.assets.graph.node_at(px, py)
                };
                if hover == self.assets.graph.hover {
                    Update::none()
                } else {
                    self.assets.graph.hover = hover;
                    Update::redraw()
                }
            }
            _ => Update::none(),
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
        let view = &self.assets.graph;
        let v = view.viewport;
        let inside = x >= v.x && x < v.right() && y >= v.y && y < v.bottom();
        let on_minimap = view
            .minimap
            .is_some_and(|r| x >= r.x && x < r.right() && y >= r.y && y < r.bottom());
        if !inside || on_minimap {
            return None;
        }
        self.focus = Focus::List;
        let Some(node) = self.assets.graph.node_at(x, y) else {
            return Some((Place::GraphCanvas, Update::redraw()));
        };
        let index = self
            .assets
            .graph
            .layout
            .as_ref()
            .and_then(|l| l.nodes.get(node))
            .map(|n| n.index);
        if index.is_some_and(|i| !self.assets.marked.contains(&i)) {
            self.assets.marked.clear();
            self.assets.anchor = index;
        }
        let update = if self.graph_selected() == Some(node) {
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
        let layout = view.layout.as_ref()?;
        let options = layout.options;
        let node = layout.nodes.get(node)?;
        let (sx, sy) = view.to_screen(
            node.x + options.node_width / 2.0,
            node.y + options.node_height / 2.0,
        );
        let v = view.viewport;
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

    /// Center the camera on the world point under a minimap cell.
    fn minimap_jump(&mut self, px: u16, py: u16) {
        let view = &mut self.assets.graph;
        let (Some(r), Some(layout)) = (view.minimap, view.layout.as_ref()) else {
            return;
        };
        let b = layout.bounds;
        let (iw, ih) = (
            f64::from(r.width.saturating_sub(2)),
            f64::from(r.height.saturating_sub(2)),
        );
        let fx = ((f64::from(px) + 0.5 - f64::from(r.x + 1)) / iw).clamp(0.0, 1.0);
        let fy = ((f64::from(py) + 0.5 - f64::from(r.y + 1)) / ih).clamp(0.0, 1.0);
        view.target.x = b.width().mul_add(fx, b.min_x);
        view.target.y = b.height().mul_add(fy, b.min_y);
        view.settle();
    }
}
