//! The asset multi-selection: a set of marked assets apart from the cursor,
//! shared by the list and the graph.
//!
//! * Toggle one asset: ctrl+click, or `space` on the cursor.
//! * A range from the anchor (the last asset toggled or clicked): alt+click,
//!   or `S` on the cursor. In the graph a range is every asset on the
//!   dependency paths between the two (either direction); when no path joins
//!   them, the assets inside the rectangle they span. In the list it is the
//!   rows between them.
//! * A region: ctrl+drag toggles every asset it covers.
//! * Lineage: `{` / `}` add the cursor's upstream / downstream.
//!
//! Actions use the selection when there is one: `m` materializes it (asking
//! for a partition when some are partitioned), `y` copies the keys, `O`
//! narrows the view to it, and `esc` clears it.

use std::collections::BTreeSet;

use bdag_assistant_models::AppAction;
use bdag_theme::Tone;
use bmux_tui_runtime::Update;

use crate::msg::Msg;
use crate::state::{App, AssetTab, Modal};

impl App {
    /// The graph index of the cursor's asset.
    fn cursor_index(&self) -> Option<usize> {
        self.assets.visible.get(self.assets.rows.selected).copied()
    }

    /// The selection's keys, in key order.
    #[must_use]
    pub fn marked_keys(&self) -> Vec<String> {
        let Some(graph) = self.graph() else {
            return Vec::new();
        };
        self.assets
            .marked
            .iter()
            .filter_map(|i| graph.nodes().get(*i))
            .map(|n| n.asset_key.to_slash())
            .collect()
    }

    /// Add or remove an asset (graph index); it becomes the anchor.
    pub fn toggle_mark(&mut self, index: usize) -> Update<Msg> {
        if !self.assets.marked.remove(&index) {
            self.assets.marked.insert(index);
        }
        self.assets.anchor = Some(index);
        Update::redraw()
    }

    /// Toggle the cursor's asset.
    pub fn toggle_mark_cursor(&mut self) -> Update<Msg> {
        self.cursor_index()
            .map_or_else(Update::none, |i| self.toggle_mark(i))
    }

    /// Clear the selection.
    pub fn clear_marks(&mut self) -> Update<Msg> {
        self.assets.marked.clear();
        Update::redraw()
    }

    /// Add the range from the anchor to `target` (graph index).
    pub fn mark_range(&mut self, target: usize) -> Update<Msg> {
        let Some(anchor) = self.assets.anchor else {
            return self.toggle_mark(target);
        };
        let range = if self.graph_active() {
            self.graph_range(anchor, target)
        } else {
            self.list_range(anchor, target)
        };
        self.assets.marked.extend(range);
        Update::redraw()
    }

    /// The range from the anchor to the cursor.
    pub fn mark_range_cursor(&mut self) -> Update<Msg> {
        self.cursor_index()
            .map_or_else(Update::none, |i| self.mark_range(i))
    }

    /// Rows between `a` and `b` in the list.
    fn list_range(&self, a: usize, b: usize) -> Vec<usize> {
        let visible = &self.assets.visible;
        let (Some(ra), Some(rb)) = (
            visible.iter().position(|v| *v == a),
            visible.iter().position(|v| *v == b),
        ) else {
            return vec![b];
        };
        visible[ra.min(rb)..=ra.max(rb)].to_vec()
    }

    /// Assets on the dependency paths between `a` and `b`, else inside the
    /// rectangle they span in the layout.
    fn graph_range(&self, a: usize, b: usize) -> Vec<usize> {
        let Some(layout) = self.assets.graph.layout.as_ref() else {
            return vec![b];
        };
        let (Some(pa), Some(pb)) = (layout.position(a), layout.position(b)) else {
            return vec![b];
        };
        let between = |from: usize, to: usize| -> BTreeSet<usize> {
            let down = layout.reachable(from, false);
            if !down.contains(&to) {
                return BTreeSet::new();
            }
            let up = layout.reachable(to, true);
            let mut set: BTreeSet<usize> = down.intersection(&up).copied().collect();
            set.insert(from);
            set.insert(to);
            set
        };
        let mut positions = between(pa, pb);
        if positions.is_empty() {
            positions = between(pb, pa);
        }
        if positions.is_empty() {
            let (ax, ay) = layout.center(pa);
            let (bx, by) = layout.center(pb);
            let (x0, x1) = (ax.min(bx), ax.max(bx));
            let (y0, y1) = (ay.min(by), ay.max(by));
            positions = (0..layout.nodes.len())
                .filter(|i| {
                    let (x, y) = layout.center(*i);
                    x >= x0 && x <= x1 && y >= y0 && y <= y1
                })
                .collect();
        }
        positions
            .into_iter()
            .map(|p| layout.nodes[p].index)
            .collect()
    }

    /// Toggle every asset whose node meets the screen rectangle between two
    /// corners (a ctrl+drag region in the graph).
    pub fn toggle_region(&mut self, a: (u16, u16), b: (u16, u16)) -> Update<Msg> {
        let view = &self.assets.graph;
        let Some(layout) = view.layout.as_ref() else {
            return Update::none();
        };
        let o = layout.options;
        let (x0, y0) = view.to_world(f64::from(a.0.min(b.0)), f64::from(a.1.min(b.1)));
        let (x1, y1) = view.to_world(f64::from(a.0.max(b.0)) + 1.0, f64::from(a.1.max(b.1)) + 1.0);
        let hit: Vec<usize> = layout
            .nodes
            .iter()
            .filter(|n| {
                n.x + o.node_width >= x0 && n.x <= x1 && n.y + o.node_height >= y0 && n.y <= y1
            })
            .map(|n| n.index)
            .collect();
        for index in hit {
            if !self.assets.marked.remove(&index) {
                self.assets.marked.insert(index);
            }
        }
        Update::redraw()
    }

    /// Toggle list rows `a..=b` (a ctrl+drag over the list).
    pub fn toggle_rows(&mut self, a: usize, b: usize) -> Update<Msg> {
        let rows: Vec<usize> = self
            .assets
            .visible
            .get(a.min(b)..=a.max(b).min(self.assets.visible.len().saturating_sub(1)))
            .map_or_default(<[usize]>::to_vec);
        for index in rows {
            if !self.assets.marked.remove(&index) {
                self.assets.marked.insert(index);
            }
        }
        if let Some(index) = self.assets.visible.get(b) {
            self.assets.anchor = Some(*index);
        }
        Update::redraw()
    }

    /// Add the cursor and everything upstream (or downstream) of it.
    pub fn mark_lineage(&mut self, upstream: bool) -> Update<Msg> {
        let (Some(graph), Some(cursor)) = (self.graph().cloned(), self.cursor_index()) else {
            return Update::none();
        };
        let key = graph.nodes()[cursor].asset_key.clone();
        let direction = if upstream {
            bdag_graph::Direction::Upstream
        } else {
            bdag_graph::Direction::Downstream
        };
        self.assets.marked.insert(cursor);
        for (_, k) in graph.walk(&key, direction, None) {
            if let Some(i) = graph.index(&k) {
                self.assets.marked.insert(i);
            }
        }
        self.assets.anchor = Some(cursor);
        self.toast(Tone::Info, format!("{} selected", self.assets.marked.len()));
        Update::redraw()
    }

    /// Narrow the view to the selection (as a filter).
    pub fn show_only_marked(&mut self) -> Update<Msg> {
        let keys = self.marked_keys();
        if keys.is_empty() {
            return Update::none();
        }
        let filter = keys
            .iter()
            .map(|k| format!("key:\"{k}\""))
            .collect::<Vec<_>>()
            .join(" or ");
        self.assets.filter.set(&filter);
        self.recompute_assets()
    }

    /// Copy the selection's keys, one per line.
    pub fn copy_marked(&mut self) -> Update<Msg> {
        let keys = self.marked_keys();
        match bmux_clipboard::copy_text(&keys.join("\n")) {
            Ok(()) => self.toast(
                Tone::Success,
                format!(
                    "Copied {}",
                    bdag_client::models::format::plural(keys.len(), "key", "keys")
                ),
            ),
            Err(e) => self.toast(Tone::Error, format!("Clipboard: {e}")),
        }
        Update::redraw()
    }

    /// Materialize the selection: one run, after confirming. Partitioned
    /// assets need one partition, asked for first.
    pub fn materialize_marked(&mut self) -> Update<Msg> {
        let keys = self.marked_keys();
        let partitioned = self.graph().is_some_and(|g| {
            self.assets
                .marked
                .iter()
                .filter_map(|i| g.nodes().get(*i))
                .any(|n| n.is_partitioned)
        });
        if !partitioned {
            return self.request_action(
                AppAction::Materialize {
                    assets: keys,
                    partition: None,
                },
                None,
            );
        }
        let mut field = crate::field::TextField::new("partition key, e.g. 2026-12-01");
        // Start from the partition picked on the Partitions tab, if any.
        if self.assets.tab == AssetTab::Partitions
            && let Some(p) = self
                .assets
                .partitions
                .data
                .as_ref()
                .and_then(|p| p.get(self.assets.partition_cursor))
        {
            field.set(&p.key);
        }
        self.modal = Some(Modal::Partition {
            field,
            assets: keys,
        });
        Update::redraw()
    }

    /// The partition prompt's keys.
    pub fn partition_key(&mut self, key: bmux_keyboard::KeyStroke) -> Update<Msg> {
        use bmux_keyboard::KeyCode;
        let Some(Modal::Partition { field, assets }) = self.modal.as_mut() else {
            return Update::none();
        };
        match key.key {
            KeyCode::Escape => {
                self.modal = None;
                Update::redraw()
            }
            KeyCode::Enter => {
                let partition = field.value().trim().to_owned();
                if partition.is_empty() {
                    return Update::none();
                }
                let assets = std::mem::take(assets);
                self.modal = None;
                self.request_action(
                    AppAction::Materialize {
                        assets,
                        partition: Some(partition),
                    },
                    None,
                )
            }
            _ => {
                field.handle_key(key);
                Update::redraw()
            }
        }
    }
}
