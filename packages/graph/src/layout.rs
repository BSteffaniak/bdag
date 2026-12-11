//! Layered layout of a subset of the asset graph, through
//! [`bmux_arrange`].
//!
//! Data flows left to right: every asset sits in a column (its *layer*) one
//! step right of its furthest upstream dependency, edges are routed through
//! intermediate points so a long edge never crosses a node, and each code
//! location, and each group within it, stays contiguous in every column (a
//! two-level zone path: location, then group). See [`bmux_arrange`] for the
//! pipeline (cycle breaking, layering, crossing reduction, placement and
//! component packing).
//!
//! This module keeps bdag's side of it: which assets and dependencies are
//! laid out, how assets sort (location, group, key), folding a code location
//! or a group into one node ([`Cluster`]), and short labels. Coordinates are
//! abstract "world" units; the renderer decides how big a unit is.

use std::collections::{BTreeMap, BTreeSet};

use bdag_client_models::AssetKey;
use bmux_arrange::{Arrangement, Input, Item, Options, arrange, unique_suffix_labels};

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

/// Lay out the assets at `subset` (indices into `graph.nodes()`). Edges are
/// the dependencies between assets that are both in the subset.
#[must_use]
pub fn layout(graph: &AssetGraph, subset: &[usize], options: LayoutOptions) -> Layout {
    layout_folded(graph, subset, &BTreeSet::new(), options)
}

/// How assets sort where nothing else decides: location, group, key.
type SortKey<'g> = (&'g str, &'g str, &'g AssetKey);

/// Like [`layout`], with each cluster in `folded` drawn as one node (see
/// [`Layout::folds`]). An edge joins two nodes when any asset behind one
/// depends on any asset behind the other.
///
/// Assets are [`bmux_arrange`] items identified by graph index, in the zones
/// `[location, group]`, sorted by (location, group, key); a folded location
/// is the zone `[location]` and a folded group `[location, group]`.
#[must_use]
pub fn layout_folded(
    graph: &AssetGraph,
    members: &[usize],
    folded: &BTreeSet<Cluster>,
    options: LayoutOptions,
) -> Layout {
    let nodes = graph.nodes();
    let mut input: Input<usize, &str, SortKey<'_>> = Input {
        options: Options {
            layer_gap: options.layer_gap,
            item_gap: options.node_gap,
            connector_gap: options.edge_gap,
            component_gap: options.component_gap,
            contiguous_zones: options.cluster,
            ..Options::default()
        },
        ..Input::default()
    };
    input.items.reserve(members.len());
    for &g in members {
        let node = &nodes[g];
        let (location, group) = (
            node.repository.location.name.as_str(),
            node.group_name.as_str(),
        );
        input.items.push(
            Item::new(g, options.node_width, options.node_height)
                .in_zones(vec![location, group])
                .sorted_by((location, group, &node.asset_key)),
        );
        for dep in &node.dependency_keys {
            if let Some(from) = graph.index(dep) {
                input.links.push((from, g));
            }
        }
    }
    input.folded = folded
        .iter()
        .map(|cluster| match cluster {
            Cluster::Location(location) => vec![location.as_str()],
            Cluster::Group { location, name } => vec![location.as_str(), name.as_str()],
        })
        .collect();
    from_arrangement(graph, arrange(&input), options)
}

/// bdag's [`Layout`] of an arrangement (moving its routes and adjacency).
fn from_arrangement(
    graph: &AssetGraph,
    arrangement: Arrangement<usize, &str>,
    options: LayoutOptions,
) -> Layout {
    let rect = |r: bmux_arrange::Rect| Bounds {
        min_x: r.min_x,
        min_y: r.min_y,
        max_x: r.max_x,
        max_y: r.max_y,
    };
    let mut out = Layout {
        options,
        bounds: rect(arrangement.bounds),
        ..Layout::default()
    };
    out.nodes = arrangement
        .items
        .iter()
        .map(|p| LaidNode {
            index: p.id,
            x: p.x,
            y: p.y,
            layer: p.layer,
        })
        .collect();
    out.edges = arrangement
        .connectors
        .into_iter()
        .map(|c| LaidEdge {
            from: c.from,
            to: c.to,
            points: c.points,
        })
        .collect();
    out.incoming = arrangement.incoming;
    out.outgoing = arrangement.outgoing;
    let paths: Vec<&[String]> = out
        .nodes
        .iter()
        .map(|n| graph.nodes()[n.index].asset_key.path.as_slice())
        .collect();
    out.labels = unique_suffix_labels(&paths, "/");
    for (position, n) in out.nodes.iter().enumerate() {
        out.by_index.insert(n.index, position);
    }
    for (position, fold) in arrangement.folds {
        let cluster = match fold.zone.as_slice() {
            [location] => Cluster::Location((*location).to_owned()),
            [location, name, ..] => Cluster::Group {
                location: (*location).to_owned(),
                name: (*name).to_owned(),
            },
            [] => continue,
        };
        cluster.name().clone_into(&mut out.labels[position]);
        for member in &fold.members {
            out.by_index.insert(*member, position);
        }
        out.folds.insert(
            position,
            Fold {
                cluster,
                members: fold.members,
            },
        );
    }
    out.regions = arrangement
        .regions
        .into_iter()
        .map(|r| Region {
            level: if r.depth == 0 {
                RegionLevel::Location
            } else {
                RegionLevel::Group
            },
            name: r.zone.last().map_or_else(String::new, |z| (*z).to_owned()),
            location: r.outermost,
            spans: r.spans.into_iter().map(rect).collect(),
            count: r.count,
        })
        .collect();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdag_client_models::{AssetNode, NameRef, RepositoryRef};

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
