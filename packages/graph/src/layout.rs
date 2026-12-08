//! Layered (Sugiyama-style) layout of a subset of the asset graph.
//!
//! Data flows left to right: every asset sits in a column (its *layer*) one
//! step right of its furthest upstream dependency, and edges are routed
//! through intermediate *dummy* points so a long edge never crosses a node.
//!
//! Steps, per connected component:
//!
//! 1. Break cycles (asset graphs are DAGs, but a malformed one must not hang).
//! 2. Assign layers by longest path, then pull sources right next to their
//!    first dependent so they do not dangle on the far left.
//! 3. Split long edges into chains of dummy points.
//! 4. Order each layer to reduce crossings: groups first (so related assets
//!    start together), then alternating barycenter sweeps, keeping the best
//!    ordering seen.
//! 5. Place nodes vertically: repeated sweeps pull each node toward the mean
//!    position of its neighbors, then an isotonic regression keeps the layer
//!    order and minimum spacing while moving nodes as little as possible.
//!
//! Components are then packed onto shelves, largest first, aiming for a
//! wide overall shape that suits a terminal. Coordinates are abstract
//! "world" units; the renderer decides how big a unit is.

use std::collections::{BTreeMap, BTreeSet};

use crate::AssetGraph;

/// Sizes and gaps, in world units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutOptions {
    /// Node width.
    pub node_width: f64,
    /// Node height.
    pub node_height: f64,
    /// Horizontal gap between layers.
    pub layer_gap: f64,
    /// Vertical gap between nodes in a layer.
    pub node_gap: f64,
    /// Vertical gap between edges routed through the same layer.
    pub edge_gap: f64,
    /// Gap between packed components.
    pub component_gap: f64,
    /// Keep each code location, and each group within it, contiguous in
    /// every layer so they read as regions.
    pub cluster: bool,
}

impl Default for LayoutOptions {
    fn default() -> Self {
        Self {
            node_width: 30.0,
            node_height: 4.0,
            layer_gap: 14.0,
            node_gap: 2.0,
            edge_gap: 1.0,
            component_gap: 6.0,
            cluster: true,
        }
    }
}

/// A placed asset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LaidNode {
    /// Index into [`AssetGraph::nodes`].
    pub index: usize,
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Layer within its component.
    pub layer: usize,
}

/// A routed edge between two placed assets (indices into [`Layout::nodes`]).
#[derive(Debug, Clone, PartialEq)]
pub struct LaidEdge {
    /// Upstream node.
    pub from: usize,
    /// Downstream node.
    pub to: usize,
    /// Polyline from the upstream node's right side to the downstream
    /// node's left side. Consecutive pairs alternate between gaps (draw a
    /// curve) and layer columns (draw straight).
    pub points: Vec<(f64, f64)>,
}

/// A code location or a group within one, as something that can be folded
/// into a single node.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cluster {
    /// Every asset in a code location.
    Location(String),
    /// Every asset in one group of a code location.
    Group {
        /// The code location.
        location: String,
        /// The group.
        name: String,
    },
}

impl Cluster {
    /// The group an asset belongs to.
    #[must_use]
    pub fn group_of(node: &bdag_client_models::AssetNode) -> Self {
        Self::Group {
            location: node.repository.location.name.clone(),
            name: node.group_name.clone(),
        }
    }

    /// The display name (a group's name without its location).
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Location(name) | Self::Group { name, .. } => name,
        }
    }

    /// Which folded cluster an asset is drawn in, if any: its location when
    /// that is folded, else its group when that is.
    #[must_use]
    pub fn folded(node: &bdag_client_models::AssetNode, folded: &BTreeSet<Self>) -> Option<Self> {
        if folded.is_empty() {
            return None;
        }
        let location = Self::Location(node.repository.location.name.clone());
        if folded.contains(&location) {
            return Some(location);
        }
        let group = Self::group_of(node);
        folded.contains(&group).then_some(group)
    }
}

/// A node standing for a folded cluster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fold {
    /// What it stands for.
    pub cluster: Cluster,
    /// The assets inside (graph indices, ascending).
    pub members: Vec<usize>,
}

/// Which kind of region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RegionLevel {
    /// A code location.
    Location,
    /// A group within a location.
    Group,
}

/// A code location or group, as the column spans its assets cover.
#[derive(Debug, Clone, PartialEq)]
pub struct Region {
    /// Location or group.
    pub level: RegionLevel,
    /// Its name (a group's name without the location).
    pub name: String,
    /// Index of its code location among the placed locations (for colors).
    pub location: usize,
    /// One rectangle per column the region has assets in, left to right.
    pub spans: Vec<Bounds>,
    /// Assets in the region.
    pub count: usize,
}

impl Region {
    /// The tallest span (where a label reads best).
    #[must_use]
    pub fn main_span(&self) -> Bounds {
        self.spans
            .iter()
            .copied()
            .max_by(|a, b| a.height().total_cmp(&b.height()))
            .unwrap_or_default()
    }
}

/// An axis-aligned rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Bounds {
    /// Left.
    pub min_x: f64,
    /// Top.
    pub min_y: f64,
    /// Right.
    pub max_x: f64,
    /// Bottom.
    pub max_y: f64,
}

impl Bounds {
    /// Width.
    #[must_use]
    pub fn width(&self) -> f64 {
        self.max_x - self.min_x
    }

    /// Height.
    #[must_use]
    pub fn height(&self) -> f64 {
        self.max_y - self.min_y
    }
}

/// The result of [`layout`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layout {
    /// Placed assets.
    pub nodes: Vec<LaidNode>,
    /// Routed edges.
    pub edges: Vec<LaidEdge>,
    /// Edges into each node (indices into `edges`).
    pub incoming: Vec<Vec<usize>>,
    /// Edges out of each node (indices into `edges`).
    pub outgoing: Vec<Vec<usize>>,
    /// Everything placed.
    pub bounds: Bounds,
    /// The options used.
    pub options: LayoutOptions,
    /// A short display name per node: the fewest trailing key segments
    /// that tell it apart from every other placed asset
    /// (`eu/customers` when `us/customers` is also shown).
    pub labels: Vec<String>,
    /// Code locations and groups, locations first.
    pub regions: Vec<Region>,
    /// Nodes that stand for a folded cluster, by position in [`Self::nodes`].
    pub folds: BTreeMap<usize, Fold>,
    by_index: BTreeMap<usize, usize>,
}

impl Layout {
    /// The position in [`Self::nodes`] of a graph index (for an asset in a
    /// folded cluster, the cluster's node).
    #[must_use]
    pub fn position(&self, graph_index: usize) -> Option<usize> {
        self.by_index.get(&graph_index).copied()
    }

    /// The center of a node.
    #[must_use]
    pub fn center(&self, node: usize) -> (f64, f64) {
        let n = &self.nodes[node];
        (
            n.x + self.options.node_width / 2.0,
            n.y + self.options.node_height / 2.0,
        )
    }

    /// Direct upstream neighbors of a node (positions in [`Self::nodes`]).
    #[must_use]
    pub fn parents(&self, node: usize) -> Vec<usize> {
        self.incoming[node]
            .iter()
            .map(|e| self.edges[*e].from)
            .collect()
    }

    /// Direct downstream neighbors of a node.
    #[must_use]
    pub fn children(&self, node: usize) -> Vec<usize> {
        self.outgoing[node]
            .iter()
            .map(|e| self.edges[*e].to)
            .collect()
    }

    /// Every node reachable from `node` following edges in one direction
    /// (upstream when `upstream`), excluding `node` itself.
    #[must_use]
    pub fn reachable(&self, node: usize, upstream: bool) -> BTreeSet<usize> {
        let mut seen = BTreeSet::new();
        let mut stack = vec![node];
        while let Some(n) = stack.pop() {
            let next = if upstream {
                self.parents(n)
            } else {
                self.children(n)
            };
            for m in next {
                if m != node && seen.insert(m) {
                    stack.push(m);
                }
            }
        }
        seen
    }
}

/// A vertex in a component's layered graph: a real node or a dummy point.
#[derive(Debug, Clone)]
struct Vertex {
    /// Local node id for real vertices.
    real: Option<usize>,
    layer: usize,
    preds: Vec<usize>,
    succs: Vec<usize>,
    y: f64,
}

/// Lay out the assets at `subset` (indices into `graph.nodes()`). Edges are
/// the dependencies between assets that are both in the subset.
#[must_use]
pub fn layout(graph: &AssetGraph, subset: &[usize], options: LayoutOptions) -> Layout {
    layout_folded(graph, subset, &BTreeSet::new(), options)
}

/// Like [`layout`], with each cluster in `folded` drawn as one node (see
/// [`Layout::folds`]). An edge joins two nodes when any asset behind one
/// depends on any asset behind the other.
#[must_use]
#[allow(clippy::too_many_lines)] // index, split, lay out, pack: one pipeline
pub fn layout_folded(
    graph: &AssetGraph,
    members: &[usize],
    folded: &BTreeSet<Cluster>,
    options: LayoutOptions,
) -> Layout {
    let mut members: Vec<usize> = members.to_vec();
    members.sort_unstable();
    members.dedup();
    // Each asset's node: itself, or the first asset of its folded cluster.
    let mut node_of: BTreeMap<usize, usize> = BTreeMap::new();
    let mut first: BTreeMap<Cluster, usize> = BTreeMap::new();
    let mut folds: BTreeMap<usize, Fold> = BTreeMap::new();
    for g in &members {
        let rep = Cluster::folded(&graph.nodes()[*g], folded).map_or(*g, |cluster| {
            let rep = *first.entry(cluster.clone()).or_insert(*g);
            folds
                .entry(rep)
                .or_insert_with(|| Fold {
                    cluster,
                    members: Vec::new(),
                })
                .members
                .push(*g);
            rep
        });
        node_of.insert(*g, rep);
    }
    let subset: Vec<usize> = members
        .iter()
        .copied()
        .filter(|g| node_of[g] == *g)
        .collect();
    let local: BTreeMap<usize, usize> = subset.iter().enumerate().map(|(l, g)| (*g, l)).collect();
    let n = subset.len();

    // Local edges (upstream → downstream), deduplicated.
    let mut edge_set: BTreeSet<(usize, usize)> = BTreeSet::new();
    for g in &members {
        let to = local[&node_of[g]];
        for dep in &graph.nodes()[*g].dependency_keys {
            if let Some(from) = graph
                .index(dep)
                .and_then(|i| node_of.get(&i))
                .map(|rep| local[rep])
                && from != to
            {
                edge_set.insert((from, to));
            }
        }
    }
    let edges: Vec<(usize, usize)> = edge_set.into_iter().collect();

    // Connected components.
    let mut parent: Vec<usize> = (0..n).collect();
    for (a, b) in &edges {
        union(&mut parent, *a, *b);
    }
    let mut components: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for v in 0..n {
        let root = find(&mut parent, v);
        components.entry(root).or_default().push(v);
    }

    // Cluster ids: (location, group), dense and in name order.
    let mut location_ids: BTreeMap<&str, usize> = BTreeMap::new();
    let mut group_ids: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    for g in &subset {
        let node = &graph.nodes()[*g];
        location_ids.insert(node.repository.location.name.as_str(), 0);
        group_ids.insert(
            (
                node.repository.location.name.as_str(),
                node.group_name.as_str(),
            ),
            0,
        );
    }
    for (i, v) in location_ids.values_mut().enumerate() {
        *v = i;
    }
    for (i, v) in group_ids.values_mut().enumerate() {
        *v = i;
    }
    let clusters: Vec<(usize, usize)> = subset
        .iter()
        .map(|g| {
            let node = &graph.nodes()[*g];
            let location = node.repository.location.name.as_str();
            (
                location_ids[location],
                group_ids[&(location, node.group_name.as_str())],
            )
        })
        .collect();
    let cluster_of = |l: usize| {
        if options.cluster { clusters[l] } else { (0, 0) }
    };

    let sort_key = |l: usize| {
        let node = &graph.nodes()[subset[l]];
        (
            node.repository.location.name.clone(),
            node.group_name.clone(),
            node.asset_key.clone(),
        )
    };

    let mut placed: Vec<Option<(f64, f64, usize)>> = vec![None; n];
    let mut routes: BTreeMap<(usize, usize), Vec<(f64, f64)>> = BTreeMap::new();
    let mut blocks: Vec<Block> = Vec::new();
    let mut singletons: Vec<usize> = Vec::new();

    for members in components.values() {
        if members.len() == 1 {
            singletons.push(members[0]);
            continue;
        }
        let member_set: BTreeSet<usize> = members.iter().copied().collect();
        let comp_edges: Vec<(usize, usize)> = edges
            .iter()
            .filter(|(a, _)| member_set.contains(a))
            .copied()
            .collect();
        blocks.push(layout_component(
            members,
            &comp_edges,
            &sort_key,
            &cluster_of,
            options,
        ));
    }

    // Isolated assets form one grid block, ordered by group then key.
    if !singletons.is_empty() {
        singletons.sort_by_key(|l| sort_key(*l));
        blocks.push(grid_block(&singletons, options, blocks.is_empty()));
    }

    // Pack blocks onto shelves; within a shelf, short blocks stack into
    // columns so small pipelines fill the space beside a tall one instead
    // of trailing off in a single row.
    let area: f64 = blocks.iter().map(|b| b.width * b.height).sum();
    let widest = blocks.iter().map(|b| b.width).fold(0.0, f64::max);
    let tallest = blocks.iter().map(|b| b.height).fold(0.0, f64::max);
    // Terminal cells are about twice as tall as wide, so a world aspect of
    // ~4:1 fills a typical screen.
    let target_h = (area / 4.0).sqrt().max(options.node_height);
    let target_w = widest.max(target_h * 4.0);
    let mut order: Vec<usize> = (0..blocks.len()).collect();
    // Big components first, tallest first; the small ones by location and
    // group so related pipelines sit together; isolated assets last.
    order.sort_by(|a, b| {
        let (a, b) = (&blocks[*a], &blocks[*b]);
        let big = |x: &Block| !x.grid && x.height >= tallest * 0.25;
        big(b).cmp(&big(a)).then(a.grid.cmp(&b.grid)).then_with(|| {
            if big(a) {
                b.height.total_cmp(&a.height)
            } else {
                (a.cluster, a.first).cmp(&(b.cluster, b.first))
            }
        })
    });
    let gap = options.component_gap;
    let (mut shelf_y, mut shelf_h) = (0.0_f64, 0.0_f64);
    let (mut col_x, mut col_y, mut col_w) = (0.0_f64, 0.0_f64, 0.0_f64);
    for bi in order {
        let block = &blocks[bi];
        if shelf_h == 0.0 {
            shelf_h = block.height.max(target_h);
        } else if col_y > 0.0 && col_y + block.height > shelf_h {
            col_x += gap.mul_add(2.0, col_w);
            col_y = 0.0;
            col_w = 0.0;
        }
        if col_x > 0.0 && col_y == 0.0 && col_x + block.width > target_w {
            shelf_y += gap.mul_add(2.0, shelf_h);
            shelf_h = block.height.max(target_h);
            col_x = 0.0;
            col_w = 0.0;
        }
        let (x, y) = (col_x, shelf_y + col_y);
        for (l, (bx, by, layer)) in &block.nodes {
            placed[*l] = Some((x + bx, y + by, *layer));
        }
        for (key, points) in &block.routes {
            routes.insert(
                *key,
                points.iter().map(|(px, py)| (x + px, y + py)).collect(),
            );
        }
        col_y += block.height + gap;
        col_w = col_w.max(block.width);
    }

    let mut out = Layout {
        options,
        ..Layout::default()
    };
    for (l, g) in subset.iter().enumerate() {
        let (x, y, layer) = placed[l].unwrap_or((0.0, 0.0, 0));
        out.by_index.insert(*g, out.nodes.len());
        out.nodes.push(LaidNode {
            index: *g,
            x,
            y,
            layer,
        });
    }
    out.incoming = vec![Vec::new(); n];
    out.outgoing = vec![Vec::new(); n];
    for (from, to) in edges {
        let points = routes.remove(&(from, to)).unwrap_or_default();
        let e = out.edges.len();
        out.outgoing[from].push(e);
        out.incoming[to].push(e);
        out.edges.push(LaidEdge { from, to, points });
    }
    out.bounds = bounds_of(&out.nodes, options);
    out.labels = short_labels(graph, &subset);
    for (rep, fold) in folds {
        let position = local[&rep];
        fold.cluster.name().clone_into(&mut out.labels[position]);
        for member in &fold.members {
            out.by_index.insert(*member, position);
        }
        out.folds.insert(position, fold);
    }
    out.regions = regions(&out, &clusters, &location_ids, &group_ids);
    out
}

/// Column spans of every location and group.
fn regions(
    layout: &Layout,
    clusters: &[(usize, usize)],
    location_ids: &BTreeMap<&str, usize>,
    group_ids: &BTreeMap<(&str, &str), usize>,
) -> Vec<Region> {
    let o = layout.options;
    // (level, id) → column x (as bits, exact) → (min y, max y, count).
    let mut spans: BTreeMap<(RegionLevel, usize), BTreeMap<u64, (f64, f64)>> = BTreeMap::new();
    let mut counts: BTreeMap<(RegionLevel, usize), usize> = BTreeMap::new();
    for (i, n) in layout.nodes.iter().enumerate() {
        let (location, group) = clusters[i];
        // A folded node already names its cluster; it adds to no group region.
        let keys: &[(RegionLevel, usize)] = if layout.folds.contains_key(&i) {
            &[(RegionLevel::Location, location)]
        } else {
            &[
                (RegionLevel::Location, location),
                (RegionLevel::Group, group),
            ]
        };
        for &key in keys {
            let column = spans.entry(key).or_default();
            let span = column
                .entry(n.x.to_bits())
                .or_insert((f64::INFINITY, f64::NEG_INFINITY));
            span.0 = span.0.min(n.y);
            span.1 = span.1.max(n.y + o.node_height);
            *counts.entry(key).or_default() += layout.folds.get(&i).map_or(1, |f| f.members.len());
        }
    }
    let location_names: BTreeMap<usize, &str> =
        location_ids.iter().map(|(name, id)| (*id, *name)).collect();
    let group_names: BTreeMap<usize, (&str, &str)> =
        group_ids.iter().map(|(key, id)| (*id, *key)).collect();
    spans
        .into_iter()
        .map(|((level, id), columns)| {
            let (name, location) = match level {
                RegionLevel::Location => (location_names[&id].to_owned(), id),
                RegionLevel::Group => {
                    let (location, group) = group_names[&id];
                    (group.to_owned(), location_ids[location])
                }
            };
            let mut spans: Vec<Bounds> = columns
                .into_iter()
                .map(|(x, (y0, y1))| {
                    let x = f64::from_bits(x);
                    Bounds {
                        min_x: x,
                        min_y: y0,
                        max_x: x + o.node_width,
                        max_y: y1,
                    }
                })
                .collect();
            spans.sort_by(|a, b| a.min_x.total_cmp(&b.min_x));
            Region {
                level,
                name,
                location,
                spans,
                count: counts[&(level, id)],
            }
        })
        .collect()
}

/// The shortest unique key suffix of each asset in `subset`.
fn short_labels(graph: &AssetGraph, subset: &[usize]) -> Vec<String> {
    let paths: Vec<&[String]> = subset
        .iter()
        .map(|g| graph.nodes()[*g].asset_key.path.as_slice())
        .collect();
    let suffix = |p: &[String], k: usize| p[p.len().saturating_sub(k)..].join("/");
    let mut depth = vec![1usize; paths.len()];
    loop {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for (p, k) in paths.iter().zip(&depth) {
            *counts.entry(suffix(p, *k)).or_default() += 1;
        }
        let mut changed = false;
        for (p, k) in paths.iter().zip(depth.iter_mut()) {
            if counts[&suffix(p, *k)] > 1 && *k < p.len() {
                *k += 1;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    paths
        .iter()
        .zip(&depth)
        .map(|(p, k)| suffix(p, *k))
        .collect()
}

/// A laid-out component (or the singleton grid) at its own origin.
struct Block {
    /// (local id, x, y, layer).
    nodes: Vec<(usize, (f64, f64, usize))>,
    routes: BTreeMap<(usize, usize), Vec<(f64, f64)>>,
    width: f64,
    height: f64,
    grid: bool,
    /// The (location, group) of its first asset, for ordering.
    cluster: (usize, usize),
    /// Its first asset (local id; local ids follow key order).
    first: usize,
}

fn grid_block(members: &[usize], options: LayoutOptions, alone: bool) -> Block {
    let pitch_x = options.node_width + options.layer_gap;
    let pitch_y = options.node_height + options.node_gap;
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )] // a node count, far below 2^52
    let cols = if alone {
        // Only isolated assets: a wide grid.
        ((members.len() as f64 * 2.0).sqrt().ceil() as usize).max(1)
    } else {
        (members.len() as f64).sqrt().ceil().clamp(1.0, 6.0) as usize
    };
    let mut nodes = Vec::new();
    for (i, l) in members.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)] // small grid coordinates
        let (cx, cy) = ((i % cols) as f64, (i / cols) as f64);
        nodes.push((*l, (cx * pitch_x, cy * pitch_y, 0)));
    }
    let rows = members.len().div_ceil(cols);
    #[allow(clippy::cast_precision_loss)] // small grid sizes
    let (width, height) = (
        (cols.min(members.len()) as f64).mul_add(pitch_x, -options.layer_gap),
        (rows as f64).mul_add(pitch_y, -options.node_gap),
    );
    Block {
        nodes,
        routes: BTreeMap::new(),
        width,
        height,
        grid: true,
        cluster: (usize::MAX, usize::MAX),
        first: members.first().copied().unwrap_or(0),
    }
}

const fn find(parent: &mut [usize], mut v: usize) -> usize {
    while parent[v] != v {
        parent[v] = parent[parent[v]];
        v = parent[v];
    }
    v
}

fn union(parent: &mut [usize], a: usize, b: usize) {
    let (ra, rb) = (find(parent, a), find(parent, b));
    if ra != rb {
        parent[ra.max(rb)] = ra.min(rb);
    }
}

#[allow(clippy::too_many_lines)] // the layering pipeline reads best as one sequence
fn layout_component<K: Ord>(
    members: &[usize],
    edges: &[(usize, usize)],
    sort_key: &dyn Fn(usize) -> K,
    cluster_of: &dyn Fn(usize) -> (usize, usize),
    options: LayoutOptions,
) -> Block {
    // Re-index members 0..m.
    let idx: BTreeMap<usize, usize> = members.iter().enumerate().map(|(i, l)| (*l, i)).collect();
    let m = members.len();
    let mut succ: Vec<Vec<usize>> = vec![Vec::new(); m];
    for (a, b) in edges {
        succ[idx[a]].push(idx[b]);
    }

    // 1. Break cycles: reverse edges that close a cycle in a DFS.
    let mut state = vec![0u8; m]; // 0 new, 1 on stack, 2 done
    let mut dag: Vec<(usize, usize, bool)> = Vec::new(); // (from, to, reversed)
    let mut roots: Vec<usize> = (0..m).collect();
    roots.sort_by_key(|v| sort_key(members[*v]));
    for root in roots {
        if state[root] != 0 {
            continue;
        }
        let mut stack: Vec<(usize, usize)> = vec![(root, 0)];
        state[root] = 1;
        while let Some(&mut (v, ref mut next)) = stack.last_mut() {
            if *next < succ[v].len() {
                let w = succ[v][*next];
                *next += 1;
                match state[w] {
                    0 => {
                        dag.push((v, w, false));
                        state[w] = 1;
                        stack.push((w, 0));
                    }
                    1 => dag.push((w, v, true)),
                    _ => dag.push((v, w, false)),
                }
            } else {
                state[v] = 2;
                stack.pop();
            }
        }
    }
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); m];
    let mut succs: Vec<Vec<usize>> = vec![Vec::new(); m];
    for (a, b, _) in &dag {
        if !succs[*a].contains(b) {
            succs[*a].push(*b);
            preds[*b].push(*a);
        }
    }

    // 2. Longest-path layering in topological order.
    let mut indeg: Vec<usize> = preds.iter().map(Vec::len).collect();
    let mut queue: Vec<usize> = (0..m).filter(|v| indeg[*v] == 0).collect();
    let mut topo = Vec::with_capacity(m);
    while let Some(v) = queue.pop() {
        topo.push(v);
        for w in &succs[v] {
            indeg[*w] -= 1;
            if indeg[*w] == 0 {
                queue.push(*w);
            }
        }
    }
    let mut layer = vec![0usize; m];
    for v in &topo {
        for w in &succs[*v] {
            layer[*w] = layer[*w].max(layer[*v] + 1);
        }
    }
    // Pull sources (and chains of single-parent ancestors) toward their
    // dependents: walk in reverse topological order.
    for v in topo.iter().rev() {
        if preds[*v].is_empty()
            && let Some(min_child) = succs[*v].iter().map(|w| layer[*w]).min()
        {
            layer[*v] = min_child.saturating_sub(1);
        }
    }

    // 3. Vertices: real nodes, then dummies along long edges.
    let mut verts: Vec<Vertex> = (0..m)
        .map(|v| Vertex {
            real: Some(v),
            layer: layer[v],
            preds: Vec::new(),
            succs: Vec::new(),
            y: 0.0,
        })
        .collect();
    // For each original edge, the vertex chain from upstream to downstream.
    let mut chains: Vec<((usize, usize), Vec<usize>)> = Vec::new();
    for (a, b, reversed) in &dag {
        let (a, b) = (*a, *b);
        let mut chain = vec![a];
        let mut prev = a;
        for l in (layer[a] + 1)..layer[b] {
            let d = verts.len();
            verts.push(Vertex {
                real: None,
                layer: l,
                preds: vec![prev],
                succs: Vec::new(),
                y: 0.0,
            });
            verts[prev].succs.push(d);
            chain.push(d);
            prev = d;
        }
        verts[prev].succs.push(b);
        verts[b].preds.push(prev);
        chain.push(b);
        let key = if *reversed {
            chain.reverse();
            (members[b], members[a])
        } else {
            (members[a], members[b])
        };
        // A reversed edge's chain now runs downstream → upstream in layer
        // order; keep it as drawn (it is rare and only in malformed graphs).
        chains.push((key, chain));
    }

    // Each vertex's cluster; a dummy takes its edge's upstream end's.
    let mut cluster: Vec<(usize, usize)> = Vec::with_capacity(verts.len());
    for vert in &verts {
        let c = vert
            .real
            .map_or_else(|| cluster[vert.preds[0]], |r| cluster_of(members[r]));
        cluster.push(c);
    }

    // 4. Order layers.
    let layers_n = verts.iter().map(|v| v.layer).max().unwrap_or(0) + 1;
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); layers_n];
    // Initial order: real nodes by group/key; dummies follow their source.
    let mut initial: Vec<usize> = (0..m).collect();
    initial.sort_by_key(|v| sort_key(members[*v]));
    let mut rank_of = vec![0.0_f64; verts.len()];
    for (r, v) in initial.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)] // rank of a node count
        {
            rank_of[*v] = r as f64;
        }
    }
    for v in m..verts.len() {
        rank_of[v] = rank_of[verts[v].preds[0]] + 0.5;
    }
    for (v, vert) in verts.iter().enumerate() {
        layers[vert.layer].push(v);
    }
    for layer in &mut layers {
        layer.sort_by(|a, b| rank_of[*a].total_cmp(&rank_of[*b]));
    }
    let mut pos = vec![0usize; verts.len()];
    let set_pos = |layers: &Vec<Vec<usize>>, pos: &mut Vec<usize>| {
        for layer in layers {
            for (i, v) in layer.iter().enumerate() {
                pos[*v] = i;
            }
        }
    };
    set_pos(&layers, &mut pos);
    let mut best = layers.clone();
    let mut best_crossings = crossings(&layers, &verts, &pos);
    for iteration in 0..24 {
        if best_crossings == 0 {
            break;
        }
        let down = iteration % 2 == 0;
        let range: Vec<usize> = if down {
            (1..layers_n).collect()
        } else {
            (0..layers_n.saturating_sub(1)).rev().collect()
        };
        for l in range {
            let mut keyed: Vec<(f64, usize)> = layers[l]
                .iter()
                .map(|v| {
                    let nbrs = if down {
                        &verts[*v].preds
                    } else {
                        &verts[*v].succs
                    };
                    #[allow(clippy::cast_precision_loss)] // positions are small
                    let bary = if nbrs.is_empty() {
                        pos[*v] as f64
                    } else {
                        median(nbrs.iter().map(|w| pos[*w] as f64).collect())
                    };
                    (bary, *v)
                })
                .collect();
            sort_clustered(&mut keyed, &cluster, &pos);
            layers[l] = keyed.into_iter().map(|(_, v)| v).collect();
            for (i, v) in layers[l].iter().enumerate() {
                pos[*v] = i;
            }
        }
        let c = crossings(&layers, &verts, &pos);
        if c < best_crossings {
            best_crossings = c;
            best.clone_from(&layers);
        }
    }
    let layers = best;
    set_pos(&layers, &mut pos);

    // 5. Vertical placement.
    let height_of = |v: usize, verts: &Vec<Vertex>| {
        if verts[v].real.is_some() {
            options.node_height
        } else {
            0.0
        }
    };
    let sep = |a: usize, b: usize, verts: &Vec<Vertex>| {
        let both_dummy = verts[a].real.is_none() && verts[b].real.is_none();
        let gap = if both_dummy {
            options.edge_gap
        } else {
            options.node_gap
        };
        f64::midpoint(height_of(a, verts), height_of(b, verts)) + gap
    };
    // Initial: packed in order.
    for layer in &layers {
        let mut y = 0.0;
        for (i, v) in layer.iter().enumerate() {
            if i > 0 {
                y += sep(layer[i - 1], *v, &verts);
            }
            verts[*v].y = y;
        }
    }
    for iteration in 0..16 {
        let pass = iteration % 3; // 0 down, 1 up, 2 both
        let range: Vec<usize> = if pass == 1 {
            (0..layers_n).rev().collect()
        } else {
            (0..layers_n).collect()
        };
        for l in range {
            let layer = &layers[l];
            let desired: Vec<(f64, f64)> = layer
                .iter()
                .map(|v| {
                    let vert = &verts[*v];
                    let nbrs: Vec<usize> = match pass {
                        0 => vert.preds.clone(),
                        1 => vert.succs.clone(),
                        _ => vert.preds.iter().chain(&vert.succs).copied().collect(),
                    };
                    // Dummies weigh more so long edges straighten.
                    let weight = if vert.real.is_some() { 1.0 } else { 2.0 };
                    if nbrs.is_empty() {
                        (vert.y, weight * 0.25)
                    } else {
                        #[allow(clippy::cast_precision_loss)] // neighbor counts
                        let mean =
                            nbrs.iter().map(|w| verts[*w].y).sum::<f64>() / nbrs.len() as f64;
                        (mean, weight)
                    }
                })
                .collect();
            let gaps: Vec<f64> = (1..layer.len())
                .map(|i| sep(layer[i - 1], layer[i], &verts))
                .collect();
            let placed = place_ordered(&desired, &gaps);
            for (v, y) in layer.iter().zip(placed) {
                verts[*v].y = y;
            }
        }
    }

    // Normalize: top of the highest node at 0.
    let min_y = verts
        .iter()
        .map(|v| v.y - height_of_vertex(v, options) / 2.0)
        .fold(f64::INFINITY, f64::min);
    let pitch_x = options.node_width + options.layer_gap;
    let mut nodes = Vec::new();
    let mut max_y = 0.0_f64;
    for v in &verts {
        if let Some(r) = v.real {
            #[allow(clippy::cast_precision_loss)] // layer index
            let x = v.layer as f64 * pitch_x;
            let y = v.y - options.node_height / 2.0 - min_y;
            max_y = max_y.max(y + options.node_height);
            nodes.push((members[r], (x, y, v.layer)));
        }
    }
    let mut routes = BTreeMap::new();
    for (key, chain) in chains {
        let mut points = Vec::new();
        let last = chain.len() - 1;
        for (i, v) in chain.iter().enumerate() {
            let vert = &verts[*v];
            #[allow(clippy::cast_precision_loss)] // layer index
            let x = vert.layer as f64 * pitch_x;
            let y = vert.y - min_y;
            if i == 0 {
                points.push((x + options.node_width, y));
            } else if i == last {
                points.push((x, y));
            } else {
                points.push((x, y));
                points.push((x + options.node_width, y));
            }
        }
        routes.insert(key, points);
    }
    #[allow(clippy::cast_precision_loss)] // layer count
    let width = (layers_n as f64).mul_add(pitch_x, -options.layer_gap);
    let first = members.iter().copied().min().unwrap_or(0);
    Block {
        nodes,
        routes,
        width,
        height: max_y,
        grid: false,
        cluster: cluster_of(first),
        first,
    }
}

/// Sort a layer by barycenter, keeping locations and groups contiguous:
/// blocks are ordered by their members' mean barycenter.
fn sort_clustered(keyed: &mut [(f64, usize)], cluster: &[(usize, usize)], pos: &[usize]) {
    let mut location_mean: BTreeMap<usize, (f64, f64)> = BTreeMap::new();
    let mut group_mean: BTreeMap<usize, (f64, f64)> = BTreeMap::new();
    for (bary, v) in keyed.iter() {
        let (location, group) = cluster[*v];
        let l = location_mean.entry(location).or_insert((0.0, 0.0));
        *l = (l.0 + bary, l.1 + 1.0);
        let g = group_mean.entry(group).or_insert((0.0, 0.0));
        *g = (g.0 + bary, g.1 + 1.0);
    }
    let mean = |m: &BTreeMap<usize, (f64, f64)>, k: usize| {
        let (sum, n) = m[&k];
        sum / n
    };
    keyed.sort_by(|a, b| {
        let (la, ga) = cluster[a.1];
        let (lb, gb) = cluster[b.1];
        mean(&location_mean, la)
            .total_cmp(&mean(&location_mean, lb))
            .then(la.cmp(&lb))
            .then(mean(&group_mean, ga).total_cmp(&mean(&group_mean, gb)))
            .then(ga.cmp(&gb))
            .then(a.0.total_cmp(&b.0))
            .then(pos[a.1].cmp(&pos[b.1]))
    });
}

const fn height_of_vertex(v: &Vertex, options: LayoutOptions) -> f64 {
    if v.real.is_some() {
        options.node_height
    } else {
        0.0
    }
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    let n = values.len();
    if n % 2 == 1 {
        values[n / 2]
    } else {
        f64::midpoint(values[n / 2 - 1], values[n / 2])
    }
}

/// Edge crossings between adjacent layers (counting inversions).
fn crossings(layers: &[Vec<usize>], verts: &[Vertex], pos: &[usize]) -> usize {
    let mut total = 0;
    for layer in layers {
        let mut ends: Vec<(usize, usize)> = Vec::new();
        for v in layer {
            for w in &verts[*v].succs {
                ends.push((pos[*v], pos[*w]));
            }
        }
        ends.sort_unstable();
        let targets: Vec<usize> = ends.into_iter().map(|(_, t)| t).collect();
        total += inversions(&targets);
    }
    total
}

/// Inversions in a sequence (merge sort).
fn inversions(values: &[usize]) -> usize {
    if values.len() < 2 {
        return 0;
    }
    let mid = values.len() / 2;
    let (left, right) = values.split_at(mid);
    let mut count = inversions(left) + inversions(right);
    let (mut l, mut r): (Vec<usize>, Vec<usize>) = (left.to_vec(), right.to_vec());
    l.sort_unstable();
    r.sort_unstable();
    let mut j = 0;
    for x in &l {
        while j < r.len() && r[j] < *x {
            j += 1;
        }
        count += j;
    }
    count
}

/// Weighted least-squares placement of an ordered sequence: positions as
/// close as possible to `desired` (value, weight) while keeping
/// `y[i+1] - y[i] >= gaps[i]`. Pool-adjacent-violators on shifted values.
fn place_ordered(desired: &[(f64, f64)], gaps: &[f64]) -> Vec<f64> {
    let n = desired.len();
    let mut offset = vec![0.0; n];
    for i in 1..n {
        offset[i] = offset[i - 1] + gaps[i - 1];
    }
    // Blocks of (weighted sum, weight, count).
    let mut blocks: Vec<(f64, f64, usize)> = Vec::new();
    for i in 0..n {
        let (value, weight) = desired[i];
        blocks.push(((value - offset[i]) * weight, weight, 1));
        while blocks.len() > 1 {
            let (s2, w2, c2) = blocks[blocks.len() - 1];
            let (s1, w1, c1) = blocks[blocks.len() - 2];
            if s1 / w1 <= s2 / w2 {
                break;
            }
            blocks.pop();
            let last = blocks.len() - 1;
            blocks[last] = (s1 + s2, w1 + w2, c1 + c2);
        }
    }
    let mut out = Vec::with_capacity(n);
    for (s, w, c) in blocks {
        let z = s / w;
        for _ in 0..c {
            let i = out.len();
            out.push(z + offset[i]);
        }
    }
    out
}

fn bounds_of(nodes: &[LaidNode], options: LayoutOptions) -> Bounds {
    if nodes.is_empty() {
        return Bounds::default();
    }
    let mut b = Bounds {
        min_x: f64::INFINITY,
        min_y: f64::INFINITY,
        max_x: f64::NEG_INFINITY,
        max_y: f64::NEG_INFINITY,
    };
    for n in nodes {
        b.min_x = b.min_x.min(n.x);
        b.min_y = b.min_y.min(n.y);
        b.max_x = b.max_x.max(n.x + options.node_width);
        b.max_y = b.max_y.max(n.y + options.node_height);
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdag_client_models::{AssetKey, AssetNode, NameRef, RepositoryRef};

    fn node(key: &str, group: &str, deps: &[&str]) -> AssetNode {
        AssetNode {
            id: key.to_owned(),
            asset_key: AssetKey::parse(key),
            group_name: group.to_owned(),
            description: None,
            kinds: Vec::new(),
            op_name: None,
            job_names: Vec::new(),
            is_partitioned: false,
            is_materializable: true,
            is_observable: false,
            dependency_keys: deps.iter().map(|d| AssetKey::parse(d)).collect(),
            depended_by_keys: Vec::new(),
            partition_definition: None,
            automation_condition: None,
            owners: Vec::new(),
            tags: Vec::new(),
            changed_reasons: Vec::new(),
            repository: RepositoryRef {
                name: "__repository__".to_owned(),
                location: NameRef {
                    name: "here".to_owned(),
                },
            },
        }
    }

    fn graph(nodes: Vec<AssetNode>) -> AssetGraph {
        AssetGraph::new(nodes)
    }

    fn laid<'a>(g: &AssetGraph, l: &'a Layout, key: &str) -> &'a LaidNode {
        &l.nodes[l.position(g.index(&AssetKey::parse(key)).unwrap()).unwrap()]
    }

    #[test]
    fn layers_follow_dependencies() {
        let g = graph(vec![
            node("a", "x", &[]),
            node("b", "x", &["a"]),
            node("c", "x", &["b"]),
            node("d", "x", &["a", "c"]),
        ]);
        let all: Vec<usize> = (0..g.len()).collect();
        let l = layout(&g, &all, LayoutOptions::default());
        assert_eq!(laid(&g, &l, "a").layer, 0);
        assert_eq!(laid(&g, &l, "b").layer, 1);
        assert_eq!(laid(&g, &l, "c").layer, 2);
        assert_eq!(laid(&g, &l, "d").layer, 3);
        // a → d spans three layers: start, two dummies (two points each), end.
        let e = l
            .edges
            .iter()
            .find(|e| l.nodes[e.from].layer == 0 && l.nodes[e.to].layer == 3)
            .unwrap();
        assert_eq!(e.points.len(), 6);
        assert_eq!(l.edges.len(), 4);
        assert_eq!(l.parents(l.position(3).unwrap()).len(), 2);
    }

    #[test]
    fn sources_sit_next_to_their_dependents() {
        let g = graph(vec![
            node("a", "x", &[]),
            node("b", "x", &["a"]),
            node("c", "x", &["b", "late"]),
            node("late", "x", &[]),
        ]);
        let all: Vec<usize> = (0..g.len()).collect();
        let l = layout(&g, &all, LayoutOptions::default());
        assert_eq!(laid(&g, &l, "late").layer, 1);
    }

    #[test]
    fn nodes_in_a_layer_never_overlap() {
        let mut nodes = vec![node("root", "x", &[])];
        for i in 0..12 {
            nodes.push(node(&format!("mid{i}"), "x", &["root"]));
            nodes.push(node(&format!("leaf{i}"), "y", &[&format!("mid{}", i % 5)]));
        }
        let g = graph(nodes);
        let all: Vec<usize> = (0..g.len()).collect();
        let opts = LayoutOptions::default();
        let l = layout(&g, &all, opts);
        let mut by_layer: BTreeMap<usize, Vec<f64>> = BTreeMap::new();
        for n in &l.nodes {
            by_layer.entry(n.layer).or_default().push(n.y);
        }
        for ys in by_layer.values_mut() {
            ys.sort_by(f64::total_cmp);
            for w in ys.windows(2) {
                assert!(w[1] - w[0] >= opts.node_height + opts.node_gap - 1e-9);
            }
        }
    }

    #[test]
    fn crossing_reduction_untangles_a_simple_swap() {
        // a1→b2, a2→b1 would cross if kept in key order.
        let g = graph(vec![
            node("a1", "x", &[]),
            node("a2", "x", &[]),
            node("b1", "x", &["a2"]),
            node("b2", "x", &["a1"]),
            node("c", "x", &["b1", "b2"]),
        ]);
        let all: Vec<usize> = (0..g.len()).collect();
        let l = layout(&g, &all, LayoutOptions::default());
        let a1 = laid(&g, &l, "a1").y;
        let a2 = laid(&g, &l, "a2").y;
        let b1 = laid(&g, &l, "b1").y;
        let b2 = laid(&g, &l, "b2").y;
        assert_eq!(a1 < a2, b2 < b1);
    }

    #[test]
    fn cycles_and_isolated_nodes_are_placed() {
        let g = graph(vec![
            node("a", "x", &["b"]),
            node("b", "x", &["a"]),
            node("lonely", "x", &[]),
            node("lonely2", "y", &[]),
        ]);
        let all: Vec<usize> = (0..g.len()).collect();
        let l = layout(&g, &all, LayoutOptions::default());
        assert_eq!(l.nodes.len(), 4);
        assert_eq!(l.edges.len(), 2);
        assert!(l.bounds.width() > 0.0 && l.bounds.height() > 0.0);
        // No two nodes share a spot.
        for (i, a) in l.nodes.iter().enumerate() {
            for b in &l.nodes[i + 1..] {
                assert!((a.x - b.x).abs() > 1e-9 || (a.y - b.y).abs() > 1e-9);
            }
        }
    }

    #[test]
    fn subsets_drop_outside_edges() {
        let g = graph(vec![
            node("a", "x", &[]),
            node("b", "x", &["a"]),
            node("c", "x", &["b"]),
        ]);
        let b = g.index(&AssetKey::parse("b")).unwrap();
        let c = g.index(&AssetKey::parse("c")).unwrap();
        let l = layout(&g, &[b, c], LayoutOptions::default());
        assert_eq!(l.nodes.len(), 2);
        assert_eq!(l.edges.len(), 1);
        assert_eq!(l.reachable(l.position(c).unwrap(), true).len(), 1);
    }

    #[test]
    fn groups_stay_contiguous_in_each_layer() {
        // Two groups whose members interleave by key and by barycenter.
        let mut nodes = vec![node("src", "a", &[])];
        for i in 0..8 {
            let group = if i % 2 == 0 { "a" } else { "b" };
            nodes.push(node(&format!("n{i}"), group, &["src"]));
        }
        let g = graph(nodes);
        let all: Vec<usize> = (0..g.len()).collect();
        let l = layout(&g, &all, LayoutOptions::default());
        let mut column: Vec<(f64, &str)> = l
            .nodes
            .iter()
            .filter(|n| n.layer == 1)
            .map(|n| (n.y, g.nodes()[n.index].group_name.as_str()))
            .collect();
        column.sort_by(|a, b| a.0.total_cmp(&b.0));
        let switches = column.windows(2).filter(|w| w[0].1 != w[1].1).count();
        assert_eq!(switches, 1, "{column:?}");
        let groups: Vec<&Region> = l
            .regions
            .iter()
            .filter(|r| r.level == RegionLevel::Group)
            .collect();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups.iter().map(|r| r.count).sum::<usize>(), 9);
    }

    #[test]
    fn labels_are_the_shortest_unique_suffix() {
        let g = graph(vec![
            node("silver/eu/customers", "x", &[]),
            node("silver/us/customers", "x", &[]),
            node("gold/revenue", "x", &[]),
        ]);
        let all: Vec<usize> = (0..g.len()).collect();
        let l = layout(&g, &all, LayoutOptions::default());
        let mut labels = l.labels;
        labels.sort();
        assert_eq!(labels, ["eu/customers", "revenue", "us/customers"]);
    }

    #[test]
    fn placement_respects_gaps() {
        let y = place_ordered(&[(5.0, 1.0), (5.0, 1.0), (5.0, 1.0)], &[2.0, 2.0]);
        assert!((y[0] - 3.0).abs() < 1e-9 && (y[2] - 7.0).abs() < 1e-9);
        let y = place_ordered(&[(0.0, 1.0), (10.0, 1.0)], &[2.0]);
        assert!((y[0]).abs() < 1e-9 && (y[1] - 10.0).abs() < 1e-9);
    }

    #[test]
    fn folded_groups_become_one_node_with_merged_edges() {
        let g = graph(vec![
            node("raw", "ingest", &[]),
            node("a", "mid", &["raw"]),
            node("b", "mid", &["a"]),
            node("c", "mid", &["raw"]),
            node("out", "serve", &["b", "c"]),
        ]);
        let all: Vec<usize> = (0..g.len()).collect();
        let location = g.nodes()[0].repository.location.name.clone();
        let folded = BTreeSet::from([Cluster::Group {
            location,
            name: "mid".to_owned(),
        }]);
        let l = layout_folded(&g, &all, &folded, LayoutOptions::default());
        assert_eq!(l.nodes.len(), 3, "raw, the mid group, out");
        let mid = l.position(g.index(&AssetKey::parse("b")).unwrap()).unwrap();
        assert_eq!(
            l.position(g.index(&AssetKey::parse("a")).unwrap()),
            Some(mid)
        );
        assert_eq!(l.folds[&mid].members.len(), 3);
        assert_eq!(l.labels[mid], "mid");
        // raw → mid → out, each once, and no self edge for a → b.
        assert_eq!(l.edges.len(), 2);
        assert_eq!(l.parents(mid).len(), 1);
        assert_eq!(l.children(mid).len(), 1);
        // The fold names its group; the location still counts every asset.
        assert!(
            !l.regions
                .iter()
                .any(|r| r.level == RegionLevel::Group && r.name == "mid")
        );
        let location = l
            .regions
            .iter()
            .find(|r| r.level == RegionLevel::Location)
            .unwrap();
        assert_eq!(location.count, 5);
    }
}
