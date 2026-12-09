#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! An in-memory index of the Dagster asset graph. Pure: no I/O.
//!
//! * [`AssetGraph`] indexes every [`AssetNode`] by key, groups them by code
//!   location and group, and walks lineage in either direction.
//! * [`Selection`] parses Dagster's asset selection syntax, so filters typed
//!   in the web UI work here too, plus a few of bdag's own:
//!
//!   | Term | Matches |
//!   |---|---|
//!   | `key:"*orders*"`, `key:silver/eu/*` | key glob (slash-joined) |
//!   | `key_substring:orders`, any other word | case-insensitive part of the key |
//!   | `group:sales`, `code_location:analytics` (`location:`) | group / location glob |
//!   | `kind:postgres`, `owner:x`, `job:name` | kind, owner email or team, job |
//!   | `tag:tier=gold`, `tag:pii` | definition tag (with any value) |
//!   | `column:customer_id`, `column_tag:pii`, `table_name:sales.*` | table schema metadata |
//!   | `changed_in_branch:code_version` (`any`) | branch deployment changes |
//!   | `status:failed`, `health:degraded`, `materialized:>20h` | live state (bdag) |
//!   | `partitioned` | partitioned assets (bdag) |
//!   | `+term`, `term+`, `2+term`, `term+3`, `*term` | add ancestors / descendants |
//!   | `roots(…)`, `sinks(…)` | members with nothing upstream / downstream in the set |
//!   | `( … )`, `+( … )+` | grouping, with lineage |
//!   | `not`, `-term`, `and` (or a space), `or` | in that order of precedence |
//! * [`fuzzy_score`] ranks palette matches.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use bdag_client_models::{AssetKey, AssetNode};

pub mod layout;
mod selection;

pub use selection::{Facts, Selection};

pub use layout::{
    Bounds, Cluster, Fold, LaidEdge, LaidNode, Layout, LayoutOptions, Region, RegionLevel, layout,
    layout_folded,
};

/// Lineage direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Direction {
    /// Toward dependencies.
    Upstream,
    /// Toward dependents.
    Downstream,
}

/// A `(location, group)` with its assets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// Code location.
    pub location: String,
    /// Group name.
    pub name: String,
    /// Indices into [`AssetGraph::nodes`], sorted by key.
    pub assets: Vec<usize>,
}

/// The indexed asset graph.
#[derive(Debug, Clone, Default)]
pub struct AssetGraph {
    nodes: Vec<AssetNode>,
    by_key: BTreeMap<AssetKey, usize>,
    groups: Vec<Group>,
}

impl AssetGraph {
    /// Index `nodes` (sorted by key; duplicate keys keep the first).
    #[must_use]
    pub fn new(mut nodes: Vec<AssetNode>) -> Self {
        nodes.sort_by(|a, b| a.asset_key.cmp(&b.asset_key));
        nodes.dedup_by(|a, b| a.asset_key == b.asset_key);
        let by_key = nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.asset_key.clone(), i))
            .collect();
        let mut grouped: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
        for (i, node) in nodes.iter().enumerate() {
            grouped
                .entry((
                    node.repository.location.name.clone(),
                    node.group_name.clone(),
                ))
                .or_default()
                .push(i);
        }
        let groups = grouped
            .into_iter()
            .map(|((location, name), assets)| Group {
                location,
                name,
                assets,
            })
            .collect();
        Self {
            nodes,
            by_key,
            groups,
        }
    }

    /// Every node, sorted by key.
    #[must_use]
    pub fn nodes(&self) -> &[AssetNode] {
        &self.nodes
    }

    /// Number of assets.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether the graph is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Groups, sorted by location then name.
    #[must_use]
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    /// Code locations, sorted.
    #[must_use]
    pub fn locations(&self) -> Vec<&str> {
        let mut out: Vec<&str> = self.groups.iter().map(|g| g.location.as_str()).collect();
        out.dedup();
        out
    }

    /// The index of `key`.
    #[must_use]
    pub fn index(&self, key: &AssetKey) -> Option<usize> {
        self.by_key.get(key).copied()
    }

    /// The node for `key`.
    #[must_use]
    pub fn get(&self, key: &AssetKey) -> Option<&AssetNode> {
        self.index(key).map(|i| &self.nodes[i])
    }

    /// Direct neighbors of `key` that exist in the graph.
    #[must_use]
    pub fn neighbors(&self, key: &AssetKey, direction: Direction) -> Vec<&AssetKey> {
        let Some(node) = self.get(key) else {
            return Vec::new();
        };
        let keys = match direction {
            Direction::Upstream => &node.dependency_keys,
            Direction::Downstream => &node.depended_by_keys,
        };
        let mut out: Vec<&AssetKey> = keys.iter().collect();
        out.sort();
        out
    }

    /// Everything reachable from `start` within `depth` hops (`None` = no
    /// limit), with its distance. Excludes `start`. Breadth-first, so each
    /// key gets its shortest distance.
    #[must_use]
    pub fn walk(
        &self,
        start: &AssetKey,
        direction: Direction,
        depth: Option<usize>,
    ) -> Vec<(usize, AssetKey)> {
        let mut seen: BTreeSet<AssetKey> = BTreeSet::from([start.clone()]);
        let mut queue: VecDeque<(usize, AssetKey)> = VecDeque::from([(0, start.clone())]);
        let mut out = Vec::new();
        while let Some((d, key)) = queue.pop_front() {
            if depth.is_some_and(|max| d >= max) {
                continue;
            }
            for next in self.neighbors(&key, direction) {
                if seen.insert(next.clone()) {
                    out.push((d + 1, next.clone()));
                    queue.push_back((d + 1, next.clone()));
                }
            }
        }
        out
    }
}

/// Case-insensitive glob with `*` (any run) and `?` (one char). A pattern
/// without wildcards must match exactly.
#[must_use]
pub fn glob(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// A subsequence match score (higher is better), or `None` if `query` is
/// not a subsequence of `text`. Rewards consecutive runs and matches at
/// word starts (after `/`, `_`, `-`, `.`, space).
#[must_use]
pub fn fuzzy_score(query: &str, text: &str) -> Option<i64> {
    let query: Vec<char> = query
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if query.is_empty() {
        return Some(0);
    }
    let chars: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let mut score = 0i64;
    let mut qi = 0;
    let mut run = 0i64;
    let mut prev_match: Option<usize> = None;
    for (i, c) in chars.iter().enumerate() {
        if qi < query.len() && *c == query[qi] {
            let boundary = i == 0 || matches!(chars[i - 1], '/' | '_' | '-' | '.' | ' ');
            run = if prev_match == Some(i.wrapping_sub(1)) {
                run + 1
            } else {
                0
            };
            score += 10 + run * 5 + if boundary { 8 } else { 0 };
            prev_match = Some(i);
            qi += 1;
        }
    }
    (qi == query.len()).then(|| {
        // Prefer shorter texts for equal matches.
        score - i64::try_from(chars.len()).unwrap_or(i64::MAX) / 4
    })
}

#[cfg(test)]
mod tests {
    use bdag_client_models::{
        AssetLive, AssetSchema, AssetStatus, HealthStatus, NameRef, RepositoryRef, SchemaColumn,
        Tag,
    };

    use super::*;

    fn node(key: &str, group: &str, location: &str, deps: &[&str], kinds: &[&str]) -> AssetNode {
        AssetNode {
            id: key.to_owned(),
            asset_key: AssetKey::parse(key),
            group_name: group.to_owned(),
            description: None,
            kinds: kinds.iter().map(|k| (*k).to_owned()).collect(),
            op_name: None,
            job_names: vec!["__ASSET_JOB".to_owned()],
            is_partitioned: key.contains("silver"),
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

    /// bronze/eu/orders → silver/eu/orders → gold/orders ← silver/us/orders
    fn graph() -> AssetGraph {
        let mut nodes = vec![
            node("bronze/eu/orders", "sales", "ingest_eu", &[], &["python"]),
            node(
                "silver/eu/orders",
                "sales",
                "ingest_eu",
                &["bronze/eu/orders"],
                &["postgres"],
            ),
            node(
                "silver/us/orders",
                "us_sales",
                "ingest_us",
                &[],
                &["postgres"],
            ),
            node(
                "gold/orders",
                "sales",
                "analytics",
                &["silver/eu/orders", "silver/us/orders"],
                &[],
            ),
            node("silver/eu/invoices", "billing", "ingest_eu", &[], &[]),
        ];
        // Fill reverse edges like the server does.
        let edges: Vec<(AssetKey, AssetKey)> = nodes
            .iter()
            .flat_map(|n| {
                n.dependency_keys
                    .iter()
                    .map(|d| (d.clone(), n.asset_key.clone()))
                    .collect::<Vec<_>>()
            })
            .collect();
        for (up, down) in edges {
            if let Some(n) = nodes.iter_mut().find(|n| n.asset_key == up) {
                n.depended_by_keys.push(down);
            }
        }
        AssetGraph::new(nodes)
    }

    fn keys(g: &AssetGraph, query: &str) -> Vec<String> {
        g.select(&Selection::parse(query), &|_| AssetLive::default())
            .into_iter()
            .map(|i| g.nodes()[i].asset_key.to_slash())
            .collect()
    }

    #[test]
    fn globs() {
        assert!(glob("*orders*", "silver/eu/orders/x"));
        assert!(glob("silver/*/orders", "silver/eu/orders"));
        assert!(!glob("silver", "silver/ar"));
        assert!(glob("s?lver", "SILVER"));
    }

    #[test]
    fn key_glob_like_the_web_ui() {
        assert_eq!(
            keys(&graph(), r#"key:"*orders*""#),
            vec![
                "bronze/eu/orders",
                "gold/orders",
                "silver/eu/orders",
                "silver/us/orders"
            ]
        );
    }

    #[test]
    fn materialized_terms_compare_ages() {
        let g = graph();
        // gold/orders: 2 days ago; silver/eu/orders: never; the rest: 1 hour
        // ago; silver/us/orders: no data yet.
        let live = |k: &AssetKey| match k.to_slash().as_str() {
            "gold/orders" => AssetLive {
                status: AssetStatus::Materialized,
                health: HealthStatus::Healthy,
                age: Some(2 * 86_400),
            },
            "silver/eu/orders" => AssetLive {
                status: AssetStatus::Never,
                health: HealthStatus::Unknown,
                age: None,
            },
            "silver/us/orders" => AssetLive::default(),
            _ => AssetLive {
                status: AssetStatus::Materialized,
                health: HealthStatus::Healthy,
                age: Some(3600),
            },
        };
        let pick = |q: &str| -> Vec<String> {
            g.select(&Selection::parse(q), &live)
                .into_iter()
                .map(|i| g.nodes()[i].asset_key.to_slash())
                .collect()
        };
        assert_eq!(
            pick("materialized:>20h"),
            ["gold/orders", "silver/eu/orders"]
        );
        assert_eq!(pick("materialized:never"), ["silver/eu/orders"]);
        let recent = pick("materialized:<1d");
        assert!(!recent.contains(&"gold/orders".to_owned()));
        assert!(
            !recent.contains(&"silver/us/orders".to_owned()),
            "no data: no match"
        );
        assert!(recent.contains(&"bronze/eu/orders".to_owned()));
        assert_eq!(pick("materialized:>1d key:gold/*"), ["gold/orders"]);
        assert!(
            pick("materialized:soon").is_empty(),
            "nonsense matches nothing"
        );
        assert!(Selection::parse("materialized:>2h").needs_status());
        assert_ne!(
            Selection::parse("materialized:>2h key:x").without_live(),
            Selection::parse("materialized:>2h key:x")
        );
    }

    #[test]
    fn fields_and_conjunction() {
        assert_eq!(
            keys(&graph(), "group:sales location:ingest_eu"),
            vec!["bronze/eu/orders", "silver/eu/orders"]
        );
        assert_eq!(
            keys(&graph(), "kind:postgres -us"),
            vec!["silver/eu/orders"]
        );
        assert_eq!(
            keys(&graph(), "group:billing or group:us_*"),
            vec!["silver/eu/invoices", "silver/us/orders"]
        );
        assert_eq!(
            keys(&graph(), "partitioned not orders"),
            vec!["silver/eu/invoices"]
        );
    }

    #[test]
    fn lineage_operators() {
        let g = graph();
        assert_eq!(
            keys(&g, "+key:gold/orders"),
            vec!["gold/orders", "silver/eu/orders", "silver/us/orders"]
        );
        assert_eq!(
            keys(&g, "*key:gold/orders"),
            vec![
                "bronze/eu/orders",
                "gold/orders",
                "silver/eu/orders",
                "silver/us/orders"
            ]
        );
        assert_eq!(
            keys(&g, "key:bronze/eu/orders+2"),
            vec!["bronze/eu/orders", "gold/orders", "silver/eu/orders"]
        );
    }

    #[test]
    fn walk_reports_shortest_depth() {
        let g = graph();
        let up = g.walk(&AssetKey::parse("gold/orders"), Direction::Upstream, None);
        assert!(up.contains(&(2, AssetKey::parse("bronze/eu/orders"))));
        assert_eq!(up.len(), 3);
    }

    #[test]
    fn status_terms_use_the_callback() {
        let g = graph();
        let failed = AssetKey::parse("gold/orders");
        let live = |k: &AssetKey| AssetLive {
            status: if *k == failed {
                AssetStatus::Failed
            } else {
                AssetStatus::Materialized
            },
            health: if *k == failed {
                HealthStatus::Degraded
            } else {
                HealthStatus::Healthy
            },
            age: Some(60),
        };
        let selected = g.select(&Selection::parse("status:failed"), &live);
        assert_eq!(
            selected,
            g.select(&Selection::parse("health:unhealthy"), &live)
        );
        assert_eq!(
            g.select(&Selection::parse("status:failed").without_live(), &live)
                .len(),
            g.nodes().len()
        );
        assert_eq!(
            g.select(
                &Selection::parse("orders health:degraded").without_live(),
                &live
            ),
            g.select(&Selection::parse("orders"), &live)
        );
        assert_eq!(selected.len(), 1);
        assert!(Selection::parse("status:failed orders").needs_status());
    }

    fn problems(query: &str) -> Vec<String> {
        Selection::parse(query).problems().to_vec()
    }

    #[test]
    fn parentheses_group_and_precedence_follows_dagster() {
        let g = graph();
        assert_eq!(
            keys(&g, "(group:billing or group:us_*) and kind:postgres"),
            vec!["silver/us/orders"]
        );
        // Without parentheses `and` binds tighter.
        assert_eq!(
            keys(&g, "group:billing or group:us_* and kind:postgres"),
            vec!["silver/eu/invoices", "silver/us/orders"]
        );
        assert_eq!(
            keys(&g, "not (group:sales or group:billing)"),
            vec!["silver/us/orders"]
        );
        assert_eq!(keys(&g, "-(group:sales)"), keys(&g, "not group:sales"));
        assert_eq!(
            problems("(group:sales or kind:postgres) key:x"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn lineage_applies_to_groups_and_calls() {
        let g = graph();
        assert_eq!(
            keys(&g, "+(key:silver/eu/orders or key:silver/us/orders)"),
            vec!["bronze/eu/orders", "silver/eu/orders", "silver/us/orders"]
        );
        assert_eq!(
            keys(&g, "(key:bronze/eu/orders)+2"),
            vec!["bronze/eu/orders", "gold/orders", "silver/eu/orders"]
        );
        assert_eq!(keys(&g, "*(key:gold/orders)"), keys(&g, "*key:gold/orders"));
    }

    #[test]
    fn roots_and_sinks() {
        let g = graph();
        assert_eq!(
            keys(&g, "roots(*key:gold/orders)"),
            vec!["bronze/eu/orders", "silver/us/orders"]
        );
        assert_eq!(keys(&g, "sinks(group:sales)"), vec!["gold/orders"]);
        assert_eq!(
            keys(&g, "roots(group:sales)+"),
            vec!["bronze/eu/orders", "silver/eu/orders"]
        );
        assert_eq!(
            keys(&g, "sinks(*)"),
            vec!["gold/orders", "silver/eu/invoices"]
        );
    }

    #[test]
    fn tags_and_branch_changes() {
        let mut nodes: Vec<AssetNode> = graph().nodes().to_vec();
        for n in &mut nodes {
            if n.asset_key.to_slash() == "gold/orders" {
                n.tags = vec![Tag {
                    key: "tier".to_owned(),
                    value: "gold".to_owned(),
                }];
                n.changed_reasons = vec!["CODE_VERSION".to_owned()];
            }
        }
        let g = AssetGraph::new(nodes);
        assert_eq!(keys(&g, "tag:tier=gold"), vec!["gold/orders"]);
        // A colon is a typo for `=`: flagged, matching nothing.
        assert_eq!(keys(&g, "tag:tier:gold"), Vec::<String>::new());
        assert_eq!(
            problems("tag:tier:gold"),
            ["`tag:tier:gold`: write it tag:tier=gold"]
        );
        assert_eq!(keys(&g, r#"tag:"tier"="gold""#), vec!["gold/orders"]);
        assert_eq!(keys(&g, "tag:tier"), vec!["gold/orders"]);
        assert_eq!(keys(&g, "tag:tier=silver"), Vec::<String>::new());
        assert_eq!(
            keys(&g, "changed_in_branch:code_version"),
            vec!["gold/orders"]
        );
        assert_eq!(keys(&g, "changed_in_branch:any"), vec!["gold/orders"]);
    }

    #[test]
    fn schema_terms_use_schemas() {
        let g = graph();
        let schemas = BTreeMap::from([(
            AssetKey::parse("gold/orders"),
            AssetSchema {
                table_name: Some("analytics.orders".to_owned()),
                columns: vec![SchemaColumn {
                    name: "customer_id".to_owned(),
                    tags: vec![Tag {
                        key: "pii".to_owned(),
                        value: String::new(),
                    }],
                }],
            },
        )]);
        let pick = |q: &str| -> Vec<String> {
            g.select_with(
                &Selection::parse(q),
                &Facts {
                    live: &|_| AssetLive::default(),
                    schemas: &schemas,
                },
            )
            .into_iter()
            .map(|i| g.nodes()[i].asset_key.to_slash())
            .collect()
        };
        assert_eq!(pick("column:customer_*"), ["gold/orders"]);
        assert_eq!(pick("column_tag:pii"), ["gold/orders"]);
        assert_eq!(pick("table_name:analytics.*"), ["gold/orders"]);
        assert!(Selection::parse("column:x").needs_schema());
        assert!(!Selection::parse("column:x").needs_status());
        // Without schemas they match nothing, and the relaxed selection
        // (for deciding what to fetch) keeps everything.
        assert_eq!(keys(&g, "column:customer_id"), Vec::<String>::new());
        assert_eq!(
            keys_of(&g, &Selection::parse("column:customer_id").without_live()).len(),
            g.len()
        );
        // Under a negation, a deferred term relaxes to nothing.
        assert_eq!(
            keys_of(
                &g,
                &Selection::parse("group:sales -column:x").without_live()
            ),
            keys(&g, "group:sales")
        );
    }

    fn keys_of(g: &AssetGraph, s: &Selection) -> Vec<String> {
        g.select(s, &|_| AssetLive::default())
            .into_iter()
            .map(|i| g.nodes()[i].asset_key.to_slash())
            .collect()
    }

    #[test]
    fn what_is_not_understood_is_reported_and_selects_nothing() {
        let g = graph();
        assert_eq!(keys(&g, "colour:red"), Vec::<String>::new());
        assert!(problems("colour:red")[0].contains("unknown filter `colour:`"));
        assert!(problems("status:sleepy")[0].contains("unknown status"));
        assert!(problems("materialized:soon")[0].contains("materialized:soon"));
        assert!(problems("(group:sales")[0].contains("missing `)`"));
        assert!(problems("group:sales)")[0].contains("unmatched `)`"));
        assert!(problems("group:sales or")[0].contains("both sides"));
        assert!(problems("upstream(group:sales)")[0].contains("unknown function"));
        // A bad term only spoils itself.
        assert_eq!(
            keys(&g, "group:billing or colour:red"),
            vec!["silver/eu/invoices"]
        );
        assert_eq!(
            problems("+key:x+ (group:a or not kind:b) roots(*)"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn groups_index() {
        let g = graph();
        assert_eq!(g.locations(), vec!["analytics", "ingest_eu", "ingest_us"]);
        assert_eq!(g.groups().len(), 4);
    }

    #[test]
    fn fuzzy_prefers_boundaries_and_runs() {
        let a = fuzzy_score("lss", "load_sales_summary").unwrap();
        let b = fuzzy_score("lss", "glasses").unwrap();
        assert!(a > b, "{a} {b}");
        assert!(fuzzy_score("xyz", "orders").is_none());
    }
}
