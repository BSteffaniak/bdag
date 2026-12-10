#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Layout snapshots: every node position, edge route, region, fold and the
//! bounds, serialized canonically and compared with
//! `snapshots/layout/<name>.txt`, for the test graphs, folded variants and
//! a large deterministic synthetic graph. Numbers are written exactly
//! (shortest round-trip form), so any change to the layout shows. The
//! large graphs' edge routes (most of their size) are written as their
//! end points, point count and a 64-bit FNV-1a digest of every point's
//! exact bits, so a changed route still names its edge.
//!
//! After an intended change, run with `BDAG_UPDATE_SNAPSHOTS=1` to rewrite
//! the files, and review the diff.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::PathBuf;

use bdag_client_models::{AssetKey, AssetNode, NameRef, RepositoryRef};
use bdag_graph::{AssetGraph, Cluster, Layout, LayoutOptions, layout_folded};

fn node(key: &str, group: &str, location: &str, deps: &[&str]) -> AssetNode {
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
                name: location.to_owned(),
            },
        },
    }
}

/// Exactly, in the shortest form that reads back to the same number.
fn num(v: f64) -> String {
    format!("{v:?}")
}

fn point((x, y): (f64, f64)) -> String {
    format!("({},{})", num(x), num(y))
}

fn bounds(b: &bdag_graph::Bounds) -> String {
    format!(
        "[{} {} {} {}]",
        num(b.min_x),
        num(b.min_y),
        num(b.max_x),
        num(b.max_y)
    )
}

fn cluster(c: &Cluster) -> String {
    match c {
        Cluster::Location(name) => format!("location {name}"),
        Cluster::Group { location, name } => format!("group {location}/{name}"),
    }
}

/// FNV-1a over the exact bits of a route's points.
fn digest(points: &[(f64, f64)]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (x, y) in points {
        for byte in x
            .to_bits()
            .to_le_bytes()
            .into_iter()
            .chain(y.to_bits().to_le_bytes())
        {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

/// How edge routes are written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Routes {
    /// Every point.
    Full,
    /// End points, count and digest.
    Digest,
}

/// The canonical text form of a layout.
fn serialize(graph: &AssetGraph, layout: &Layout, routes: Routes) -> String {
    let key = |index: usize| graph.nodes()[index].asset_key.to_slash();
    let o = layout.options;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "options node {}x{} layer_gap {} node_gap {} edge_gap {} component_gap {} cluster {}",
        num(o.node_width),
        num(o.node_height),
        num(o.layer_gap),
        num(o.node_gap),
        num(o.edge_gap),
        num(o.component_gap),
        o.cluster
    );
    let _ = writeln!(out, "bounds {}", bounds(&layout.bounds));
    let _ = writeln!(out, "nodes {}", layout.nodes.len());
    for (i, n) in layout.nodes.iter().enumerate() {
        let _ = writeln!(
            out,
            "  {i} {} label={} x={} y={} layer={}",
            key(n.index),
            layout.labels[i],
            num(n.x),
            num(n.y),
            n.layer
        );
    }
    let _ = writeln!(out, "edges {}", layout.edges.len());
    for (i, e) in layout.edges.iter().enumerate() {
        if routes == Routes::Full || e.points.len() <= 2 {
            let points: Vec<String> = e.points.iter().copied().map(point).collect();
            let _ = writeln!(out, "  {i} {}->{} {}", e.from, e.to, points.join(" "));
        } else {
            let _ = writeln!(
                out,
                "  {i} {}->{} {} … {} n={} fnv={:016x}",
                e.from,
                e.to,
                point(e.points[0]),
                point(e.points[e.points.len() - 1]),
                e.points.len(),
                digest(&e.points)
            );
        }
    }
    let _ = writeln!(out, "adjacency");
    for i in 0..layout.nodes.len() {
        let _ = writeln!(
            out,
            "  {i} in {:?} out {:?}",
            layout.incoming[i], layout.outgoing[i]
        );
    }
    let _ = writeln!(out, "regions {}", layout.regions.len());
    for r in &layout.regions {
        let spans: Vec<String> = r.spans.iter().map(bounds).collect();
        let _ = writeln!(
            out,
            "  {:?} {} location={} count={} spans {}",
            r.level,
            r.name,
            r.location,
            r.count,
            spans.join(" ")
        );
    }
    let _ = writeln!(out, "folds {}", layout.folds.len());
    for (pos, fold) in &layout.folds {
        let members: Vec<String> = fold.members.iter().map(|m| key(*m)).collect();
        let _ = writeln!(
            out,
            "  {pos} {} members {}",
            cluster(&fold.cluster),
            members.join(" ")
        );
    }
    let _ = writeln!(out, "positions");
    for g in 0..graph.len() {
        let _ = writeln!(
            out,
            "  {} -> {}",
            key(g),
            layout
                .position(g)
                .map_or_else(|| "-".to_owned(), |p| p.to_string())
        );
    }
    out
}

fn check(name: &str, text: &str) {
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("snapshots")
        .join("layout")
        .join(format!("{name}.txt"));
    if std::env::var_os("BDAG_UPDATE_SNAPSHOTS").is_some() {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&file).unwrap_or_else(|_| {
        panic!(
            "no snapshot {}: run with BDAG_UPDATE_SNAPSHOTS=1 to create it",
            file.display()
        )
    });
    if expected != text {
        let (old, new): (Vec<&str>, Vec<&str>) =
            (expected.lines().collect(), text.lines().collect());
        let diff: Vec<String> = (0..old.len().max(new.len()))
            .filter(|i| old.get(*i) != new.get(*i))
            .take(8)
            .map(|i| {
                format!(
                    "line {}:\n  - {}\n  + {}",
                    i + 1,
                    old.get(i).unwrap_or(&"<none>"),
                    new.get(i).unwrap_or(&"<none>")
                )
            })
            .collect();
        panic!(
            "layout/{name} changed (BDAG_UPDATE_SNAPSHOTS=1 rewrites it):\n{}",
            diff.join("\n")
        );
    }
}

/// Lay out every asset with `folded` and check it.
fn snapshot(name: &str, graph: &AssetGraph, folded: &BTreeSet<Cluster>) {
    snapshot_with(name, graph, folded, Routes::Full);
}

fn snapshot_with(name: &str, graph: &AssetGraph, folded: &BTreeSet<Cluster>, routes: Routes) {
    let all: Vec<usize> = (0..graph.len()).collect();
    let layout = layout_folded(graph, &all, folded, LayoutOptions::default());
    // Laying out is deterministic (checked on the small graphs; the large
    // ones take seconds in a debug build).
    if graph.len() < 200 {
        let again = layout_folded(graph, &all, folded, LayoutOptions::default());
        assert_eq!(layout, again, "{name}");
    }
    check(name, &serialize(graph, &layout, routes));
}

fn group(location: &str, name: &str) -> Cluster {
    Cluster::Group {
        location: location.to_owned(),
        name: name.to_owned(),
    }
}

/// The app tests' medallion graph: regions × tables through bronze →
/// silver → gold, shared dimensions and a few isolated assets.
fn medallion() -> AssetGraph {
    let mut nodes = Vec::new();
    let tables = ["orders", "customers", "invoices", "payments", "shipments"];
    for region in ["eu", "us", "apac"] {
        for t in tables {
            nodes.push(node(
                &format!("bronze/{region}/{t}_raw"),
                "ingest",
                region,
                &[],
            ));
            nodes.push(node(
                &format!("silver/{region}/{t}"),
                "clean",
                region,
                &[&format!("bronze/{region}/{t}_raw"), "dims/calendar"],
            ));
        }
    }
    nodes.push(node("dims/calendar", "dims", "analytics", &[]));
    for t in tables {
        let deps: Vec<String> = ["eu", "us", "apac"]
            .iter()
            .map(|r| format!("silver/{r}/{t}"))
            .collect();
        let deps: Vec<&str> = deps.iter().map(String::as_str).collect();
        nodes.push(node(
            &format!("gold/{t}_global"),
            "marts",
            "analytics",
            &deps,
        ));
    }
    nodes.push(node(
        "gold/revenue",
        "marts",
        "analytics",
        &[
            "gold/orders_global",
            "gold/payments_global",
            "dims/calendar",
        ],
    ));
    nodes.push(node(
        "reports/board_pack",
        "reports",
        "analytics",
        &[
            "gold/revenue",
            "gold/customers_global",
            "bronze/eu/orders_raw",
        ],
    ));
    for i in 0..4 {
        nodes.push(node(&format!("misc/scratch_{i}"), "misc", "analytics", &[]));
    }
    AssetGraph::new(nodes)
}

/// The app tests' small sample graph.
fn sample() -> AssetGraph {
    AssetGraph::new(vec![
        node("bronze/eu/orders/orders_raw", "sales", "ingest_eu", &[]),
        node(
            "silver/eu/orders/orders_daily",
            "sales",
            "ingest_eu",
            &["bronze/eu/orders/orders_raw"],
        ),
        node(
            "gold/sales/revenue",
            "sales",
            "analytics",
            &["silver/eu/orders/orders_daily"],
        ),
        node("silver/eu/billing/invoices", "billing", "ingest_eu", &[]),
    ])
}

/// A large deterministic graph: four locations of six groups, about 1500
/// assets in layers, edges spanning up to a dozen layers back, a few
/// cycles, and isolated assets.
fn synthetic(n: usize) -> AssetGraph {
    let mut seed: u64 = 0x5eed;
    let mut rand = move |m: usize| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(seed >> 33).unwrap() % m.max(1)
    };
    let locations = ["ingest", "warehouse", "analytics", "ml"];
    let name = |i: usize| {
        format!(
            "{}/g{}/asset_{i}",
            locations[(i / 7) % locations.len()],
            (i / 3) % 6
        )
    };
    let mut nodes = Vec::with_capacity(n);
    for i in 0..n {
        let location = locations[(i / 7) % locations.len()];
        let group = format!("g{}", (i / 3) % 6);
        let mut deps: Vec<String> = Vec::new();
        // Every 37th asset stands alone; the first tenth are sources.
        if i % 37 != 5 && i >= n / 10 {
            for _ in 0..=rand(3) {
                // Mostly recent assets, sometimes far back (long edges).
                let back = if rand(8) == 0 {
                    1 + rand(i)
                } else {
                    1 + rand(40.min(i))
                };
                let up = i - back.min(i);
                if up % 37 != 5 && up != i {
                    deps.push(name(up));
                }
            }
        }
        // A few cycles: an early asset depends on a later one.
        if i % 211 == 17 && i + 9 < n {
            deps.push(name(i + 9));
        }
        deps.sort();
        deps.dedup();
        let deps: Vec<&str> = deps.iter().map(String::as_str).collect();
        nodes.push(node(&name(i), &group, location, &deps));
    }
    AssetGraph::new(nodes)
}

#[test]
fn medallion_layouts() {
    let g = medallion();
    snapshot("medallion", &g, &BTreeSet::new());
    snapshot(
        "medallion_folded_group",
        &g,
        &BTreeSet::from([group("us", "clean")]),
    );
    snapshot(
        "medallion_folded_location",
        &g,
        &BTreeSet::from([Cluster::Location("us".to_owned())]),
    );
    let every_group: BTreeSet<Cluster> = g.nodes().iter().map(Cluster::group_of).collect();
    snapshot("medallion_folded_all", &g, &every_group);
    // A subset (as a filter selects): the gold layer and what it reads.
    let subset: Vec<usize> = (0..g.len())
        .filter(|i| {
            let key = g.nodes()[*i].asset_key.to_slash();
            key.starts_with("gold/") || key.starts_with("silver/eu/")
        })
        .collect();
    let layout = layout_folded(&g, &subset, &BTreeSet::new(), LayoutOptions::default());
    check("medallion_subset", &serialize(&g, &layout, Routes::Full));
}

#[test]
fn sample_layouts() {
    let g = sample();
    snapshot("sample", &g, &BTreeSet::new());
    snapshot(
        "sample_folded_location",
        &g,
        &BTreeSet::from([Cluster::Location("ingest_eu".to_owned())]),
    );
}

#[test]
fn unit_test_graph_layouts() {
    let here = |key: &str, group: &str, deps: &[&str]| node(key, group, "here", deps);
    snapshot(
        "chain_with_long_edge",
        &AssetGraph::new(vec![
            here("a", "x", &[]),
            here("b", "x", &["a"]),
            here("c", "x", &["b"]),
            here("d", "x", &["a", "c"]),
        ]),
        &BTreeSet::new(),
    );
    let mut fan = vec![here("root", "x", &[])];
    for i in 0..12 {
        fan.push(here(&format!("mid{i}"), "x", &["root"]));
        fan.push(here(&format!("leaf{i}"), "y", &[&format!("mid{}", i % 5)]));
    }
    snapshot("fan_out", &AssetGraph::new(fan), &BTreeSet::new());
    snapshot(
        "cycle_and_isolated",
        &AssetGraph::new(vec![
            here("a", "x", &["b"]),
            here("b", "x", &["a"]),
            here("lonely", "x", &[]),
            here("lonely2", "y", &[]),
        ]),
        &BTreeSet::new(),
    );
    let mut interleaved = vec![here("src", "a", &[])];
    for i in 0..8 {
        let group = if i % 2 == 0 { "a" } else { "b" };
        interleaved.push(here(&format!("n{i}"), group, &["src"]));
    }
    snapshot(
        "interleaved_groups",
        &AssetGraph::new(interleaved),
        &BTreeSet::new(),
    );
    let folded = AssetGraph::new(vec![
        here("raw", "ingest", &[]),
        here("a", "mid", &["raw"]),
        here("b", "mid", &["a"]),
        here("c", "mid", &["raw"]),
        here("out", "serve", &["b", "c"]),
    ]);
    snapshot("fold_source", &folded, &BTreeSet::new());
    snapshot(
        "fold_source_folded",
        &folded,
        &BTreeSet::from([group("here", "mid")]),
    );
}

#[test]
fn large_synthetic_layouts() {
    let g = synthetic(1500);
    assert_eq!(g.len(), 1500);
    // Long edges, cycles and isolated assets are all there.
    let all: Vec<usize> = (0..g.len()).collect();
    let layout = layout_folded(&g, &all, &BTreeSet::new(), LayoutOptions::default());
    let isolated = (0..layout.nodes.len())
        .filter(|i| layout.incoming[*i].is_empty() && layout.outgoing[*i].is_empty())
        .count();
    assert!(isolated >= 30, "{isolated} isolated");
    let longest = layout.edges.iter().map(|e| e.points.len()).max().unwrap();
    assert!(longest > 20, "the longest route has {longest} points");
    check("synthetic_1500", &serialize(&g, &layout, Routes::Digest));
    snapshot_with(
        "synthetic_1500_folded",
        &g,
        &BTreeSet::from([
            group("warehouse", "g2"),
            group("analytics", "g0"),
            Cluster::Location("ml".to_owned()),
        ]),
        Routes::Digest,
    );
}
