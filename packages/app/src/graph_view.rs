//! The asset graph canvas: the layout, the plane index over its nodes, and
//! the plane's camera and input state. Pure state; rendering is in
//! `view::graph`, gestures and keys in `graph_input`.
//!
//! The canvas is a BMUX plane: [`PlaneState`] is the camera (world ↔
//! screen, eased motion, continuous zoom, framing and spatial navigation)
//! and [`PlaneController`] the pointer gestures (drag capture, hover, box
//! select). Each laid-out node is a plane item whose [`ItemId`] is its
//! position in [`Layout::nodes`]. World coordinates are terminal cells at
//! zoom 1 (a node is [`LayoutOptions::node_width`] ×
//! [`LayoutOptions::node_height`] cells).
//!
//! [`LayoutOptions::node_width`]: bdag_graph::LayoutOptions::node_width
//! [`LayoutOptions::node_height`]: bdag_graph::LayoutOptions::node_height

use std::collections::BTreeSet;
use std::sync::Arc;

use bdag_graph::{AssetGraph, Cluster, Layout, LayoutOptions, RegionLevel};
use bmux_tui::geometry::Rect;
use bmux_tui_components::plane::{
    ConnectorRoute, ExpandedItem, ItemBounds, ItemId, OverviewLayout, PlaneCamera, PlaneController,
    PlaneIndex, PlaneInputConfig, PlaneInputContext, PlaneScratch, PlaneState, WorldBounds,
    WorldRect, Zone,
};

/// A comfortable reading zoom for "focus".
pub const READ_ZOOM: f64 = PlaneInputConfig::DEFAULT.focus_zoom;

/// The plane item of a layout position.
#[must_use]
pub fn item(node: usize) -> ItemId {
    ItemId(u64::try_from(node).unwrap_or(u64::MAX))
}

/// The layout position of a plane item.
#[must_use]
pub fn node(item: ItemId) -> usize {
    usize::try_from(item.0).unwrap_or(usize::MAX)
}

/// What the pointer reads besides the camera: the nodes, the overview and
/// the expanded node as last drawn, and the selection (a layout position).
#[must_use]
pub fn input_context<'a>(
    index: &'a PlaneIndex,
    overview: Option<&'a OverviewLayout>,
    expanded: &'a [ExpandedItem],
    selected: Option<usize>,
) -> PlaneInputContext<'a> {
    PlaneInputContext::new(index)
        .overview(overview)
        .selected(selected.map(item))
        .expanded(expanded)
}

/// The graph canvas.
#[derive(Debug, Default)]
#[allow(clippy::struct_excessive_bools)] // independent toggles of one canvas
pub struct GraphView {
    /// The current layout.
    pub layout: Option<Arc<Layout>>,
    /// The plane index over the layout's nodes (item ids are positions).
    pub index: PlaneIndex,
    /// What it was built from.
    pub built_for: LayoutKey,
    /// Locations and groups drawn as one node each.
    pub folded: BTreeSet<Cluster>,
    /// The camera.
    pub plane: PlaneState,
    /// Pointer gestures, the hovered node and the frame timer.
    pub input: PlaneController,
    /// The overview, when drawn (layout write-back).
    pub overview: Option<OverviewLayout>,
    /// The node drawn wider than its box (the hovered one, showing its
    /// whole name), then any node drawn over that widening, in paint order
    /// (layout write-back).
    pub expanded: Vec<ExpandedItem>,
    /// Dim everything outside the selection's lineage.
    pub trace: bool,
    /// Frame the graph on the next draw (after a new layout or on entry).
    pub needs_framing: bool,
    /// The detail pane is docked beside the canvas.
    pub detail_open: bool,
    /// Lay out again at this tick (the filter is being typed).
    pub sync_at: Option<u64>,
    /// Where to keep the selection when a background layout arrives.
    pub anchor_after: Option<(usize, (f64, f64))>,
    /// The layout being computed in the background.
    pub pending: Option<LayoutKey>,
    /// When the list replaced the graph: the selected node then, so coming
    /// back keeps the camera where it was (moving only to a new selection).
    pub left_with: Option<Option<usize>>,
    /// Nothing is selected (a click on empty canvas cleared it).
    pub deselected: bool,
    /// Where the camera was when bdag last quit, used instead of framing
    /// the first layout.
    pub saved_camera: Option<PlaneCamera>,
    /// What drawing the canvas keeps between frames.
    pub paint: GraphPaint,
}

/// What drawing the canvas keeps between frames: the layout's edge bounds
/// and regions as the plane draws them, built once per layout, and the
/// plane's paint buffers, reused frame after frame.
#[derive(Debug, Default)]
pub struct GraphPaint {
    /// World bounds of each edge (its route and both nodes), by edge.
    pub edge_bounds: Vec<WorldBounds>,
    /// Code locations, and groups within them, as plane zones.
    pub zones: Vec<Zone<'static>>,
    /// The selection's lineage, kept while the selection and layout are.
    pub lineage: Lineage,
    /// The plane's paint buffers.
    pub scratch: PlaneScratch,
}

/// What is upstream and downstream of a node (the selection), as sets and
/// as one flag per layout position for quick lookups while drawing.
#[derive(Debug, Default)]
pub struct Lineage {
    /// The node it is the lineage of.
    pub of: Option<usize>,
    /// Positions upstream of it.
    pub upstream: BTreeSet<usize>,
    /// Positions downstream of it.
    pub downstream: BTreeSet<usize>,
    /// [`Lineage::UPSTREAM`] and [`Lineage::DOWNSTREAM`] by position.
    flags: Vec<u8>,
}

impl Lineage {
    /// Flag of a position upstream of the node.
    pub const UPSTREAM: u8 = 1;
    /// Flag of a position downstream of the node.
    pub const DOWNSTREAM: u8 = 2;

    /// The lineage of `of` in `layout` (none for `None`).
    #[must_use]
    pub fn new(layout: &Layout, of: Option<usize>) -> Self {
        let (upstream, downstream) = of.map_or_else(Default::default, |s| {
            (layout.reachable(s, true), layout.reachable(s, false))
        });
        let mut flags = Vec::new();
        if of.is_some() {
            flags.resize(layout.nodes.len(), 0);
            for &i in &upstream {
                flags[i] |= Self::UPSTREAM;
            }
            for &i in &downstream {
                flags[i] |= Self::DOWNSTREAM;
            }
        }
        Self {
            of,
            upstream,
            downstream,
            flags,
        }
    }

    /// Whether position `i` is upstream of the node.
    #[must_use]
    pub fn is_upstream(&self, i: usize) -> bool {
        self.flags.get(i).is_some_and(|f| f & Self::UPSTREAM != 0)
    }

    /// Whether position `i` is downstream of the node.
    #[must_use]
    pub fn is_downstream(&self, i: usize) -> bool {
        self.flags.get(i).is_some_and(|f| f & Self::DOWNSTREAM != 0)
    }
}

impl GraphPaint {
    /// Draw `layout` from now on (the paint buffers are kept).
    pub fn rebuild(&mut self, layout: &Layout) {
        let o = layout.options;
        let bounds = |i: usize| {
            let n = &layout.nodes[i];
            ItemBounds::new(n.x, n.y, o.node_width, o.node_height)
        };
        let edge_bounds = layout
            .edges
            .iter()
            .map(|e| {
                ConnectorRoute {
                    points: &e.points,
                    source: bounds(e.from),
                    target: bounds(e.to),
                }
                .bounds()
            })
            .collect();
        let zones = layout
            .regions
            .iter()
            .map(|r| {
                let depth = match r.level {
                    RegionLevel::Location => 0,
                    RegionLevel::Group => 1,
                };
                let spans = r
                    .spans
                    .iter()
                    .map(|s| WorldBounds::new(s.min_x, s.min_y, s.max_x, s.max_y))
                    .collect();
                Zone::new(depth, r.location, r.name.clone(), spans, r.count)
            })
            .collect();
        self.edge_bounds = edge_bounds;
        self.zones = zones;
        self.lineage = Lineage::default();
    }

    /// Keep the lineage of `selected` in `layout` (the layout drawn since
    /// the last [`Self::rebuild`]).
    pub fn trace(&mut self, layout: &Layout, selected: Option<usize>) {
        if self.lineage.of != selected {
            self.lineage = Lineage::new(layout, selected);
        }
    }
}

/// What a layout is built from: the assets shown and the folded clusters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LayoutKey {
    /// Graph indices of the assets shown.
    pub visible: Vec<usize>,
    /// Clusters drawn as one node.
    pub folded: BTreeSet<Cluster>,
}

impl LayoutKey {
    /// Lay it out.
    #[must_use]
    pub fn layout(&self, graph: &AssetGraph) -> Layout {
        bdag_graph::layout_folded(graph, &self.visible, &self.folded, LayoutOptions::default())
    }
}

impl GraphView {
    /// The layout `visible` needs with the current folds.
    #[must_use]
    pub fn key(&self, visible: &[usize]) -> LayoutKey {
        LayoutKey {
            visible: visible.to_vec(),
            folded: self.folded.clone(),
        }
    }

    /// Whether the layout is missing or was built for other assets or folds.
    #[must_use]
    pub fn stale(&self, visible: &[usize]) -> bool {
        self.layout.is_none() || self.built_for != self.key(visible)
    }

    /// Lay out now (small graphs; large ones go to a background task).
    pub fn build(&mut self, graph: &AssetGraph, key: LayoutKey) {
        let layout = key.layout(graph);
        self.install(key, Arc::new(layout));
    }

    /// Forget the layout of an asset graph that was replaced (its node
    /// indices mean nothing in the new one); the camera stays where it was
    /// for the new layout.
    pub fn forget_layout(&mut self) {
        if self.layout.is_some() && self.saved_camera.is_none() {
            self.saved_camera = Some(self.plane.target());
        }
        self.layout = None;
        self.index = PlaneIndex::default();
        self.paint.edge_bounds.clear();
        self.paint.zones.clear();
        self.paint.lineage = Lineage::default();
        self.built_for = LayoutKey::default();
        self.pending = None;
        self.anchor_after = None;
        self.input.reset();
        self.expanded.clear();
    }

    /// Use a finished layout. Keeps the camera when the selection survives
    /// (the caller frames again otherwise).
    pub fn install(&mut self, key: LayoutKey, layout: Arc<Layout>) {
        if self.pending.as_ref() == Some(&key) {
            self.pending = None;
        }
        let (w, h) = (layout.options.node_width, layout.options.node_height);
        self.index = PlaneIndex::from_items(
            layout
                .nodes
                .iter()
                .enumerate()
                .map(|(i, n)| (item(i), WorldRect::new(n.x, n.y, w, h))),
        );
        self.built_for = key;
        self.paint.rebuild(&layout);
        self.layout = Some(layout);
        self.input.reset();
        self.expanded.clear();
        self.needs_framing = true;
    }

    /// A node's box in world coordinates.
    #[must_use]
    pub fn rect(&self, node: usize) -> Option<WorldRect> {
        self.index.rect(item(node))
    }

    /// The node the pointer hits at a screen cell (topmost first; the
    /// expanded node where it is drawn), none off the canvas or on the
    /// overview.
    #[must_use]
    pub fn node_at(&self, sx: u16, sy: u16) -> Option<usize> {
        self.input
            .item_at(
                &self.plane,
                &input_context(&self.index, self.overview.as_ref(), &self.expanded, None),
                sx,
                sy,
            )
            .map(node)
    }

    /// The node under the pointer.
    #[must_use]
    pub fn hover(&self) -> Option<usize> {
        self.input.hover().map(node)
    }

    /// The overview's rectangle, when drawn.
    #[must_use]
    pub fn minimap(&self) -> Option<Rect> {
        self.overview.as_ref().map(OverviewLayout::rect)
    }

    /// Head for a camera centered on a node at `zoom` (or the target zoom).
    pub fn focus(&mut self, node: usize, zoom: Option<f64>) {
        if let Some(rect) = self.rect(node) {
            self.plane.focus(&rect, zoom);
        }
    }

    /// Pan the target just enough to keep a node inside the viewport
    /// (with a margin).
    pub fn reveal(&mut self, node: usize) {
        if let Some(rect) = self.rect(node) {
            self.plane.reveal(&rect);
        }
    }

    /// Nodes whose boxes touch the viewport (drawn camera), in layout order:
    /// what [`PlaneState::visible`] reports, found by scanning the layout,
    /// which is cheaper for a canvas showing most of its nodes (the plane
    /// index collects candidates in a set first).
    #[must_use]
    pub fn visible_nodes(&self) -> Vec<usize> {
        let Some(layout) = &self.layout else {
            return Vec::new();
        };
        let o = layout.options;
        let v = self.plane.visible_world();
        (0..layout.nodes.len())
            .filter(|i| {
                let n = &layout.nodes[*i];
                n.x + o.node_width >= v.min_x
                    && n.x <= v.max_x
                    && n.y + o.node_height >= v.min_y
                    && n.y <= v.max_y
            })
            .collect()
    }
}
