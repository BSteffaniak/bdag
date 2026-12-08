#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! An in-memory index of the Dagster asset graph. Pure: no I/O.
//!
//! * [`AssetGraph`] indexes every [`AssetNode`] by key, groups them by code
//!   location and group, and walks lineage in either direction.
//! * [`Selection`] parses a subset of Dagster's asset selection syntax, so
//!   filters typed in the web UI work here too:
//!
//!   | Term | Matches |
//!   |---|---|
//!   | `key:"*orders*"`, `key:silver/eu/*` | key glob (slash-joined) |
//!   | `group:sales` | group glob |
//!   | `code_location:analytics` (`location:`) | location glob |
//!   | `kind:postgres` | kind |
//!   | `owner:x` | owner email or team |
//!   | `status:failed` (`running`, `queued`, `materialized`, `never`) | live status |
//!   | `health:degraded` (`warning`, `healthy`, `unhealthy`) | Dagster asset health |
//!   | `partitioned`, `job:name` | partitioned assets, job membership |
//!   | `+term`, `term+`, `2+term`, `term+3` | add ancestors / descendants |
//!   | `not term`, `-term` | negation |
//!   | `a b` / `a and b` / `a or b` | conjunction / disjunction |
//!   | any other word | case-insensitive substring of the key |
//! * [`fuzzy_score`] ranks palette matches.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use bdag_client_models::{AssetKey, AssetLive, AssetNode, AssetStatus, HealthStatus};

pub mod layout;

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

    /// Evaluate a selection; returns matching indices in key order.
    #[must_use]
    pub fn select(
        &self,
        selection: &Selection,
        status: &dyn Fn(&AssetKey) -> AssetLive,
    ) -> Vec<usize> {
        if selection.is_empty() {
            return (0..self.nodes.len()).collect();
        }
        let mut out: BTreeSet<usize> = BTreeSet::new();
        for alternative in &selection.alternatives {
            let mut acc: Option<BTreeSet<usize>> = None;
            for term in alternative {
                let set = self.eval_term(term, status);
                acc = Some(match acc {
                    None => set,
                    Some(prev) => prev.intersection(&set).copied().collect(),
                });
            }
            // An alternative left empty by `without_live` matches everything.
            out.extend(acc.unwrap_or_else(|| (0..self.nodes.len()).collect()));
        }
        out.into_iter().collect()
    }

    fn eval_term(&self, term: &Term, status: &dyn Fn(&AssetKey) -> AssetLive) -> BTreeSet<usize> {
        let mut base: BTreeSet<usize> = self
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| term.matcher.matches(n, status))
            .map(|(i, _)| i)
            .collect();
        if term.upstream.is_some() || term.downstream.is_some() {
            let seeds: Vec<usize> = base.iter().copied().collect();
            for i in seeds {
                let key = self.nodes[i].asset_key.clone();
                for (direction, depth) in [
                    (Direction::Upstream, term.upstream),
                    (Direction::Downstream, term.downstream),
                ] {
                    let Some(hops) = depth else { continue };
                    for (_, k) in self.walk(&key, direction, hops.limit()) {
                        if let Some(j) = self.index(&k) {
                            base.insert(j);
                        }
                    }
                }
            }
        }
        if term.negated {
            (0..self.nodes.len())
                .filter(|i| !base.contains(i))
                .collect()
        } else {
            base
        }
    }
}

/// A parsed selection: OR of ANDs of terms.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    alternatives: Vec<Vec<Term>>,
}

impl Selection {
    /// Parse a selection string. Never fails: unknown words become key
    /// substring matches.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let tokens = tokenize(text);
        let mut alternatives: Vec<Vec<Term>> = Vec::new();
        let mut current: Vec<Term> = Vec::new();
        let mut negate = false;
        for token in tokens {
            match token.to_ascii_lowercase().as_str() {
                "or" | "|" => {
                    if !current.is_empty() {
                        alternatives.push(std::mem::take(&mut current));
                    }
                    continue;
                }
                "and" | "&" => continue,
                "not" | "!" => {
                    negate = !negate;
                    continue;
                }
                _ => {}
            }
            let (inner, dash) = token
                .strip_prefix('-')
                .filter(|rest| !rest.is_empty())
                .map_or((token.as_str(), false), |rest| (rest, true));
            let mut term = Term::parse(inner);
            term.negated = negate ^ dash;
            negate = false;
            current.push(term);
        }
        if !current.is_empty() {
            alternatives.push(current);
        }
        Self { alternatives }
    }

    /// Whether nothing was given (selects everything).
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.alternatives.is_empty()
    }

    /// Whether any term needs live status.
    #[must_use]
    pub fn needs_status(&self) -> bool {
        self.alternatives.iter().flatten().any(|t| {
            matches!(
                t.matcher,
                Matcher::Status(_) | Matcher::Health(_) | Matcher::Materialized(_)
            )
        })
    }

    /// The selection without its live terms (`status:`, `health:`): a
    /// superset of the full selection, for choosing what to fetch live data for.
    #[must_use]
    pub fn without_live(&self) -> Self {
        Self {
            alternatives: self
                .alternatives
                .iter()
                .map(|terms| {
                    terms
                        .iter()
                        .filter(|t| {
                            !matches!(
                                t.matcher,
                                Matcher::Status(_) | Matcher::Health(_) | Matcher::Materialized(_)
                            )
                        })
                        .cloned()
                        .collect()
                })
                .collect(),
        }
    }
}

/// Split on whitespace, keeping quoted strings together (quotes kept).
fn tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                current.push(c);
            }
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// How far a lineage operator reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hops {
    /// At most n hops.
    Limited(usize),
    /// Everything reachable (`*`).
    Unlimited,
}

impl Hops {
    const fn limit(self) -> Option<usize> {
        match self {
            Self::Limited(n) => Some(n),
            Self::Unlimited => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Term {
    matcher: Matcher,
    upstream: Option<Hops>,
    downstream: Option<Hops>,
    negated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Matcher {
    Key(String),
    Group(String),
    Location(String),
    Kind(String),
    Owner(String),
    Job(String),
    Status(AssetStatus),
    /// One health status; `None` means any problem (warning or degraded).
    Health(Option<HealthStatus>),
    /// How long ago the latest materialization was.
    Materialized(Age),
    Partitioned,
    Substring(String),
    Nothing,
}

impl Term {
    fn parse(token: &str) -> Self {
        let (upstream, rest) = graph_prefix(token);
        let (rest, downstream) = graph_suffix(rest);
        let matcher = parse_matcher(rest);
        Self {
            matcher,
            upstream,
            downstream,
            negated: false,
        }
    }
}

/// `+x` → 1 hop, `++x` → 2, `3+x` → 3, `*x` → unlimited.
fn graph_prefix(token: &str) -> (Option<Hops>, &str) {
    if let Some(rest) = token.strip_prefix('*')
        && !rest.starts_with('"')
        && !rest.is_empty()
    {
        return (Some(Hops::Unlimited), rest);
    }
    let digits: String = token.chars().take_while(char::is_ascii_digit).collect();
    let after_digits = &token[digits.len()..];
    if !digits.is_empty()
        && let Some(rest) = after_digits.strip_prefix('+')
    {
        return (digits.parse().ok().map(Hops::Limited), rest);
    }
    let pluses = token.chars().take_while(|c| *c == '+').count();
    if pluses > 0 && pluses < token.len() {
        return (Some(Hops::Limited(pluses)), &token[pluses..]);
    }
    (None, token)
}

/// `x+` → 1 hop, `x++` → 2, `x+3` → 3, `x*` (unquoted, after a `:`
/// value it would be a glob, so only `x+*`) → unlimited.
fn graph_suffix(token: &str) -> (&str, Option<Hops>) {
    if let Some(rest) = token.strip_suffix("+*") {
        return (rest, Some(Hops::Unlimited));
    }
    let digits: String = token
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect();
    let before_digits = &token[..token.len() - digits.len()];
    if !digits.is_empty()
        && let Some(rest) = before_digits.strip_suffix('+')
        && !rest.is_empty()
    {
        let n: String = digits.chars().rev().collect();
        return (rest, n.parse().ok().map(Hops::Limited));
    }
    let pluses = token.chars().rev().take_while(|c| *c == '+').count();
    if pluses > 0 && pluses < token.len() {
        return (&token[..token.len() - pluses], Some(Hops::Limited(pluses)));
    }
    (token, None)
}

fn unquote(value: &str) -> String {
    value.trim().trim_matches('"').to_owned()
}

/// How long ago an asset was last materialized, for `materialized:`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Age {
    /// Never materialized.
    Never,
    /// Not within this many seconds (or never): `materialized:>20h`.
    OlderThan(u64),
    /// Within this many seconds: `materialized:<1d`.
    Within(u64),
}

/// `>20h`, `<1d`, `never` (units: s, m, h, d, w).
fn parse_age(value: &str) -> Option<Age> {
    let value = value.trim().to_ascii_lowercase();
    if value == "never" {
        return Some(Age::Never);
    }
    let older = match value.chars().next()? {
        '>' => true,
        '<' => false,
        _ => return None,
    };
    let rest = &value[1..];
    let rest = rest.trim_start_matches('=').trim();
    let unit_at = rest.find(|c: char| !c.is_ascii_digit())?;
    let (n, unit) = rest.split_at(unit_at);
    let n: u64 = n.parse().ok()?;
    let secs = n * match unit {
        "s" | "sec" | "secs" => 1,
        "m" | "min" | "mins" => 60,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
        "d" | "day" | "days" => 86_400,
        "w" | "week" | "weeks" => 604_800,
        _ => return None,
    };
    Some(if older {
        Age::OlderThan(secs)
    } else {
        Age::Within(secs)
    })
}

fn parse_matcher(text: &str) -> Matcher {
    let Some((field, value)) = text.split_once(':') else {
        return match text.to_ascii_lowercase().as_str() {
            "" => Matcher::Nothing,
            "partitioned" => Matcher::Partitioned,
            _ => Matcher::Substring(unquote(text).to_ascii_lowercase()),
        };
    };
    let value = unquote(value);
    match field.to_ascii_lowercase().as_str() {
        "key" | "asset" => Matcher::Key(value),
        "group" => Matcher::Group(value),
        "code_location" | "location" | "loc" => Matcher::Location(value),
        "kind" | "compute_kind" => Matcher::Kind(value.to_ascii_lowercase()),
        "owner" => Matcher::Owner(value.to_ascii_lowercase()),
        "job" => Matcher::Job(value),
        "status" => match value.to_ascii_lowercase().as_str() {
            "failed" | "failure" | "error" => Matcher::Status(AssetStatus::Failed),
            "running" | "in_progress" | "materializing" => Matcher::Status(AssetStatus::Running),
            "queued" => Matcher::Status(AssetStatus::Queued),
            "materialized" | "success" | "ok" => Matcher::Status(AssetStatus::Materialized),
            "never" | "missing" | "unmaterialized" => Matcher::Status(AssetStatus::Never),
            _ => Matcher::Nothing,
        },
        "materialized" | "materialised" | "last_materialized" => {
            parse_age(&value).map_or(Matcher::Nothing, Matcher::Materialized)
        }
        "health" => match value.to_ascii_lowercase().as_str() {
            "degraded" | "bad" => Matcher::Health(Some(HealthStatus::Degraded)),
            "warning" | "warn" => Matcher::Health(Some(HealthStatus::Warning)),
            "healthy" | "ok" | "good" => Matcher::Health(Some(HealthStatus::Healthy)),
            "unhealthy" | "problem" | "problems" => Matcher::Health(None),
            "unknown" => Matcher::Health(Some(HealthStatus::Unknown)),
            _ => Matcher::Nothing,
        },
        _ => Matcher::Substring(text.to_ascii_lowercase()),
    }
}

impl Matcher {
    fn matches(&self, node: &AssetNode, status: &dyn Fn(&AssetKey) -> AssetLive) -> bool {
        match self {
            Self::Key(pattern) => glob(pattern, &node.asset_key.to_slash()),
            Self::Group(pattern) => glob(pattern, &node.group_name),
            Self::Location(pattern) => glob(pattern, &node.repository.location.name),
            Self::Kind(kind) => node.kinds.iter().any(|k| k.eq_ignore_ascii_case(kind)),
            Self::Owner(owner) => node
                .owners
                .iter()
                .any(|o| o.display().to_ascii_lowercase().contains(owner.as_str())),
            Self::Job(pattern) => node.job_names.iter().any(|j| glob(pattern, j)),
            Self::Status(wanted) => status(&node.asset_key).status == *wanted,
            Self::Health(Some(wanted)) => status(&node.asset_key).health == *wanted,
            Self::Health(None) => status(&node.asset_key).health.is_problem(),
            Self::Materialized(age) => {
                let live = status(&node.asset_key);
                // Without data the answer is unknown: match nothing.
                live.status != AssetStatus::Unknown
                    && match age {
                        Age::Never => live.age.is_none(),
                        Age::OlderThan(secs) => live.age.is_none_or(|a| a > *secs),
                        Age::Within(secs) => live.age.is_some_and(|a| a <= *secs),
                    }
            }
            Self::Partitioned => node.is_partitioned,
            Self::Substring(needle) => node
                .asset_key
                .to_slash()
                .to_ascii_lowercase()
                .contains(needle.as_str()),
            Self::Nothing => false,
        }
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
    use bdag_client_models::{NameRef, RepositoryRef};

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
