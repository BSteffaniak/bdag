//! Dagster's asset selection syntax, parsed into an expression and evaluated
//! against an [`AssetGraph`].
//!
//! Precedence follows Dagster: `not` binds tightest, then `and` (also
//! implied between neighbouring terms), then `or`; parentheses group, and
//! lineage operators apply to a term, a group or a function call
//! (`+(group:a or group:b)+`). Nothing is fatal: a term bdag does not
//! understand selects nothing and is reported by [`Selection::problems`].

use std::collections::{BTreeMap, BTreeSet};

use bdag_client_models::{AssetKey, AssetLive, AssetNode, AssetSchema, AssetStatus, HealthStatus};

use crate::{AssetGraph, Direction, glob};

/// The fields bdag understands, for problem messages.
const FIELDS: &str = "key, key_substring, group, code_location, kind, owner, tag, job, status, \
                      health, materialized, column, column_tag, table_name, changed_in_branch";

/// What a selection may need besides the graph: live status per asset and
/// table schemas (absent ones match nothing).
pub struct Facts<'a> {
    /// Live status of an asset.
    pub live: &'a (dyn Fn(&AssetKey) -> AssetLive + Sync),
    /// Table names and columns, by asset.
    pub schemas: &'a BTreeMap<AssetKey, AssetSchema>,
}

/// No schemas.
static NO_SCHEMAS: BTreeMap<AssetKey, AssetSchema> = BTreeMap::new();

/// A parsed selection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    /// `None`: nothing typed, which selects everything.
    expr: Option<Expr>,
    problems: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Expr {
    All,
    Nothing,
    Term(Matcher),
    Not(Box<Self>),
    And(Vec<Self>),
    Or(Vec<Self>),
    Lineage {
        inner: Box<Self>,
        upstream: Option<Hops>,
        downstream: Option<Hops>,
    },
    /// Members with nothing upstream inside the set.
    Roots(Box<Self>),
    /// Members with nothing downstream inside the set.
    Sinks(Box<Self>),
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
enum Matcher {
    Key(String),
    Group(String),
    Location(String),
    Kind(String),
    Owner(String),
    Job(String),
    /// A definition tag; without a value, any value.
    Tag(String, Option<String>),
    Status(AssetStatus),
    /// One health status; `None` means any problem (warning or degraded).
    Health(Option<HealthStatus>),
    /// How long ago the latest materialization was.
    Materialized(Age),
    Column(String),
    ColumnTag(String, Option<String>),
    TableName(String),
    /// A change reason in a branch deployment; `None` means any.
    Changed(Option<String>),
    Partitioned,
    Substring(String),
}

impl Matcher {
    /// Needs live status.
    const fn live(&self) -> bool {
        matches!(
            self,
            Self::Status(_) | Self::Health(_) | Self::Materialized(_)
        )
    }

    /// Needs table schemas.
    const fn schema(&self) -> bool {
        matches!(
            self,
            Self::Column(_) | Self::ColumnTag(..) | Self::TableName(_)
        )
    }

    fn matches(&self, node: &AssetNode, facts: &Facts<'_>) -> bool {
        let tag_matches = |tags: &[bdag_client_models::Tag], key: &str, value: &Option<String>| {
            tags.iter()
                .any(|t| glob(key, &t.key) && value.as_deref().is_none_or(|v| glob(v, &t.value)))
        };
        match self {
            Self::Key(pattern) => glob(pattern, &node.asset_key.to_slash()),
            Self::Group(pattern) => glob(pattern, &node.group_name),
            Self::Location(pattern) => glob(pattern, &node.repository.location.name),
            Self::Kind(kind) => node.kinds.iter().any(|k| glob(kind, k)),
            Self::Owner(owner) => node
                .owners
                .iter()
                .any(|o| o.display().to_ascii_lowercase().contains(owner.as_str())),
            Self::Job(pattern) => node.job_names.iter().any(|j| glob(pattern, j)),
            Self::Tag(key, value) => tag_matches(&node.tags, key, value),
            Self::Status(wanted) => (facts.live)(&node.asset_key).status == *wanted,
            Self::Health(Some(wanted)) => (facts.live)(&node.asset_key).health == *wanted,
            Self::Health(None) => (facts.live)(&node.asset_key).health.is_problem(),
            Self::Materialized(age) => {
                let live = (facts.live)(&node.asset_key);
                // Without data the answer is unknown: match nothing.
                live.status != AssetStatus::Unknown
                    && match age {
                        Age::Never => live.age.is_none(),
                        Age::OlderThan(secs) => live.age.is_none_or(|a| a > *secs),
                        Age::Within(secs) => live.age.is_some_and(|a| a <= *secs),
                    }
            }
            Self::Column(pattern) => facts
                .schemas
                .get(&node.asset_key)
                .is_some_and(|s| s.columns.iter().any(|c| glob(pattern, &c.name))),
            Self::ColumnTag(key, value) => facts
                .schemas
                .get(&node.asset_key)
                .is_some_and(|s| s.columns.iter().any(|c| tag_matches(&c.tags, key, value))),
            Self::TableName(pattern) => facts
                .schemas
                .get(&node.asset_key)
                .and_then(|s| s.table_name.as_deref())
                .is_some_and(|t| glob(pattern, t)),
            Self::Changed(None) => !node.changed_reasons.is_empty(),
            Self::Changed(Some(reason)) => node
                .changed_reasons
                .iter()
                .any(|r| r.eq_ignore_ascii_case(reason)),
            Self::Partitioned => node.is_partitioned,
            Self::Substring(needle) => node
                .asset_key
                .to_slash()
                .to_ascii_lowercase()
                .contains(needle.as_str()),
        }
    }
}

impl Expr {
    fn any_term(&self, wanted: &dyn Fn(&Matcher) -> bool) -> bool {
        match self {
            Self::All | Self::Nothing => false,
            Self::Term(m) => wanted(m),
            Self::Not(e) | Self::Roots(e) | Self::Sinks(e) => e.any_term(wanted),
            Self::Lineage { inner, .. } => inner.any_term(wanted),
            Self::And(v) | Self::Or(v) => v.iter().any(|e| e.any_term(wanted)),
        }
    }

    fn deferred(&self) -> bool {
        self.any_term(&|m| m.live() || m.schema())
    }

    /// A superset of this expression without terms that need live data or
    /// schemas: each becomes "everything" where more is more, "nothing"
    /// under a negation. `roots()`/`sinks()` are not monotone, so one with
    /// such a term inside is relaxed whole.
    fn relax(&self, positive: bool) -> Self {
        let open = || if positive { Self::All } else { Self::Nothing };
        match self {
            Self::Term(m) if m.live() || m.schema() => open(),
            Self::Not(e) => not(e.relax(!positive)),
            Self::And(v) => and(v.iter().map(|e| e.relax(positive)).collect()),
            Self::Or(v) => or(v.iter().map(|e| e.relax(positive)).collect()),
            Self::Lineage {
                inner,
                upstream,
                downstream,
            } => lineage(inner.relax(positive), *upstream, *downstream),
            Self::Roots(e) | Self::Sinks(e) if e.deferred() => open(),
            other => other.clone(),
        }
    }
}

fn not(e: Expr) -> Expr {
    match e {
        Expr::All => Expr::Nothing,
        Expr::Nothing => Expr::All,
        Expr::Not(inner) => *inner,
        other => Expr::Not(Box::new(other)),
    }
}

fn and(items: Vec<Expr>) -> Expr {
    if items.contains(&Expr::Nothing) {
        return Expr::Nothing;
    }
    let mut items: Vec<Expr> = items.into_iter().filter(|e| *e != Expr::All).collect();
    match items.len() {
        0 => Expr::All,
        1 => items.remove(0),
        _ => Expr::And(items),
    }
}

fn or(items: Vec<Expr>) -> Expr {
    if items.contains(&Expr::All) {
        return Expr::All;
    }
    let mut items: Vec<Expr> = items.into_iter().filter(|e| *e != Expr::Nothing).collect();
    match items.len() {
        0 => Expr::Nothing,
        1 => items.remove(0),
        _ => Expr::Or(items),
    }
}

fn lineage(inner: Expr, upstream: Option<Hops>, downstream: Option<Hops>) -> Expr {
    if matches!(inner, Expr::All | Expr::Nothing) || (upstream.is_none() && downstream.is_none()) {
        return inner;
    }
    Expr::Lineage {
        inner: Box::new(inner),
        upstream,
        downstream,
    }
}

impl Selection {
    /// Parse a selection. Never fails: what bdag does not understand selects
    /// nothing and is listed in [`Self::problems`].
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let mut parser = Parser {
            tokens: tokenize(text),
            pos: 0,
            problems: Vec::new(),
        };
        if parser.tokens.is_empty() {
            return Self::default();
        }
        let mut parts = vec![parser.or()];
        while parser.pos < parser.tokens.len() {
            // Only a stray `)` stops the top level early.
            parser.problems.push("unmatched `)`".to_owned());
            parser.pos += 1;
            parts.push(parser.or());
        }
        Self {
            expr: Some(and(parts)),
            problems: parser.problems,
        }
    }

    /// What bdag could not understand, one line each (empty when all is
    /// well).
    #[must_use]
    pub fn problems(&self) -> &[String] {
        &self.problems
    }

    /// Whether nothing was given (selects everything).
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.expr.is_none()
    }

    /// Whether any term needs live status (`status:`, `health:`,
    /// `materialized:`).
    #[must_use]
    pub fn needs_status(&self) -> bool {
        self.expr
            .as_ref()
            .is_some_and(|e| e.any_term(&Matcher::live))
    }

    /// Whether any term needs table schemas (`column:`, `column_tag:`,
    /// `table_name:`).
    #[must_use]
    pub fn needs_schema(&self) -> bool {
        self.expr
            .as_ref()
            .is_some_and(|e| e.any_term(&Matcher::schema))
    }

    /// A superset of the selection without the terms that need live status
    /// or schemas, for choosing what to fetch that data for.
    #[must_use]
    pub fn without_live(&self) -> Self {
        Self {
            expr: self.expr.as_ref().map(|e| e.relax(true)),
            problems: self.problems.clone(),
        }
    }
}

impl AssetGraph {
    /// Evaluate a selection with live status (and no schemas); returns
    /// matching indices in key order.
    #[must_use]
    pub fn select(
        &self,
        selection: &Selection,
        status: &(dyn Fn(&AssetKey) -> AssetLive + Sync),
    ) -> Vec<usize> {
        self.select_with(
            selection,
            &Facts {
                live: status,
                schemas: &NO_SCHEMAS,
            },
        )
    }

    /// Evaluate a selection with everything it may need; returns matching
    /// indices in key order.
    #[must_use]
    pub fn select_with(&self, selection: &Selection, facts: &Facts<'_>) -> Vec<usize> {
        selection.expr.as_ref().map_or_else(
            || (0..self.nodes.len()).collect(),
            |expr| self.eval(expr, facts).into_iter().collect(),
        )
    }

    fn eval(&self, expr: &Expr, facts: &Facts<'_>) -> BTreeSet<usize> {
        let all = || (0..self.nodes.len()).collect::<BTreeSet<usize>>();
        match expr {
            Expr::All => all(),
            Expr::Nothing => BTreeSet::new(),
            Expr::Term(m) => self
                .nodes
                .iter()
                .enumerate()
                .filter(|(_, n)| m.matches(n, facts))
                .map(|(i, _)| i)
                .collect(),
            Expr::Not(e) => {
                let inner = self.eval(e, facts);
                all().difference(&inner).copied().collect()
            }
            Expr::And(items) => {
                let mut acc: Option<BTreeSet<usize>> = None;
                for e in items {
                    let set = self.eval(e, facts);
                    let next = match acc {
                        None => set,
                        Some(prev) => prev.intersection(&set).copied().collect(),
                    };
                    if next.is_empty() {
                        return next;
                    }
                    acc = Some(next);
                }
                acc.unwrap_or_else(all)
            }
            Expr::Or(items) => items.iter().flat_map(|e| self.eval(e, facts)).collect(),
            Expr::Lineage {
                inner,
                upstream,
                downstream,
            } => {
                let base = self.eval(inner, facts);
                let mut out = base.clone();
                for i in base {
                    let key = &self.nodes[i].asset_key;
                    for (direction, hops) in [
                        (Direction::Upstream, upstream),
                        (Direction::Downstream, downstream),
                    ] {
                        let Some(hops) = hops else { continue };
                        for (_, k) in self.walk(key, direction, hops.limit()) {
                            if let Some(j) = self.index(&k) {
                                out.insert(j);
                            }
                        }
                    }
                }
                out
            }
            Expr::Roots(e) | Expr::Sinks(e) => {
                let set = self.eval(e, facts);
                let direction = if matches!(expr, Expr::Roots(_)) {
                    Direction::Upstream
                } else {
                    Direction::Downstream
                };
                set.iter()
                    .copied()
                    .filter(|i| {
                        self.neighbors(&self.nodes[*i].asset_key, direction)
                            .into_iter()
                            .filter_map(|k| self.index(k))
                            .all(|j| !set.contains(&j))
                    })
                    .collect()
            }
        }
    }
}

// -- Tokens ----------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Open,
    Close,
    Word(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Token {
    tok: Tok,
    /// Written right after the previous token, with no space between.
    glued: bool,
}

/// Words and parentheses; quoted text stays in its word (quotes kept).
fn tokenize(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut spaced = true;
    let flush = |current: &mut String, out: &mut Vec<Token>, spaced: &mut bool| {
        if !current.is_empty() {
            out.push(Token {
                tok: Tok::Word(std::mem::take(current)),
                glued: !*spaced,
            });
            *spaced = false;
        }
    };
    for c in text.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                current.push(c);
            }
            c if quoted => current.push(c),
            c if c.is_whitespace() => {
                flush(&mut current, &mut out, &mut spaced);
                spaced = true;
            }
            '(' | ')' => {
                flush(&mut current, &mut out, &mut spaced);
                out.push(Token {
                    tok: if c == '(' { Tok::Open } else { Tok::Close },
                    glued: !spaced,
                });
                spaced = false;
            }
            c => current.push(c),
        }
    }
    flush(&mut current, &mut out, &mut spaced);
    out
}

// -- Parser ----------------------------------------------------------------

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    problems: Vec<String>,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn peek_word(&self) -> Option<String> {
        match self.peek() {
            Some(Token {
                tok: Tok::Word(w), ..
            }) => Some(w.to_ascii_lowercase()),
            _ => None,
        }
    }

    /// `a or b or …`
    fn or(&mut self) -> Expr {
        let mut alternatives = vec![self.and()];
        while matches!(self.peek_word().as_deref(), Some("or" | "|")) {
            self.pos += 1;
            let next = self.and();
            if next.is_none() || alternatives.last().is_some_and(Option::is_none) {
                self.problems
                    .push("`or` needs a selection on both sides".to_owned());
            }
            alternatives.push(next);
        }
        or(alternatives
            .into_iter()
            .map(|a| a.unwrap_or(Expr::Nothing))
            .collect())
    }

    /// `a and b`, `a b`; `None` when there is nothing before the next
    /// `or` or `)`.
    fn and(&mut self) -> Option<Expr> {
        let mut items = Vec::new();
        loop {
            match self.peek() {
                None
                | Some(Token {
                    tok: Tok::Close, ..
                }) => break,
                _ => {}
            }
            match self.peek_word().as_deref() {
                Some("or" | "|") => break,
                Some("and" | "&") => {
                    self.pos += 1;
                    continue;
                }
                _ => {}
            }
            items.push(self.unary());
        }
        (!items.is_empty()).then(|| and(items))
    }

    /// `not a`
    fn unary(&mut self) -> Expr {
        if matches!(self.peek_word().as_deref(), Some("not" | "!")) {
            self.pos += 1;
            if matches!(
                self.peek(),
                None | Some(Token {
                    tok: Tok::Close,
                    ..
                })
            ) {
                self.problems
                    .push("`not` needs a selection after it".to_owned());
                return Expr::Nothing;
            }
            return not(self.unary());
        }
        self.primary()
    }

    /// A term, `( … )`, `roots( … )` / `sinks( … )`, with lineage
    /// operators around groups and calls.
    fn primary(&mut self) -> Expr {
        let Some(token) = self.peek().cloned() else {
            return Expr::Nothing;
        };
        let next_is_glued_open = matches!(
            self.tokens.get(self.pos + 1),
            Some(Token {
                tok: Tok::Open,
                glued: true
            })
        );
        match token.tok {
            Tok::Open => {
                self.pos += 1;
                let inner = self.group_body();
                self.with_suffix(inner)
            }
            Tok::Close => Expr::Nothing,
            Tok::Word(word) if next_is_glued_open => {
                // `+(`, `2+(`, `*(`, `-(`, `roots(`, `+sinks(`, …
                let (negated, rest) = word
                    .strip_prefix('-')
                    .map_or((false, word.as_str()), |r| (true, r));
                let (upstream, name) = graph_prefix(rest);
                let name = name.trim_start_matches('+');
                if !name.is_empty() && !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    // A term written against a parenthesis: keep it a term.
                    self.pos += 1;
                    return self.term(&word);
                }
                self.pos += 2;
                let body = self.group_body();
                let inner = match name.to_ascii_lowercase().as_str() {
                    "" => body,
                    "roots" => Expr::Roots(Box::new(body)),
                    "sinks" => Expr::Sinks(Box::new(body)),
                    other => {
                        self.problems
                            .push(format!("unknown function `{other}()` (roots, sinks)"));
                        Expr::Nothing
                    }
                };
                let expr = self.with_suffix(lineage(inner, upstream, None));
                if negated { not(expr) } else { expr }
            }
            Tok::Word(word) => {
                self.pos += 1;
                self.term(&word)
            }
        }
    }

    /// After `(`: the expression and its `)`.
    fn group_body(&mut self) -> Expr {
        let inner = self.or();
        if matches!(
            self.peek(),
            Some(Token {
                tok: Tok::Close,
                ..
            })
        ) {
            self.pos += 1;
        } else {
            self.problems.push("missing `)`".to_owned());
        }
        inner
    }

    /// `)+`, `)+2`, `)+*`, `)*` right after a group or call.
    fn with_suffix(&mut self, expr: Expr) -> Expr {
        if let Some(Token {
            tok: Tok::Word(w),
            glued: true,
        }) = self.peek()
            && let Some(hops) = suffix_only(w)
        {
            self.pos += 1;
            return match expr {
                Expr::Lineage {
                    inner, upstream, ..
                } => lineage(*inner, upstream, Some(hops)),
                other => lineage(other, None, Some(hops)),
            };
        }
        expr
    }

    fn term(&mut self, word: &str) -> Expr {
        let (negated, rest) = word
            .strip_prefix('-')
            .filter(|r| !r.is_empty())
            .map_or((false, word), |r| (true, r));
        if rest == "*" {
            return if negated { Expr::Nothing } else { Expr::All };
        }
        let (upstream, rest) = graph_prefix(rest);
        let (rest, downstream) = graph_suffix(rest);
        let inner = self.matcher(rest).map_or(Expr::Nothing, Expr::Term);
        let expr = lineage(inner, upstream, downstream);
        if negated { not(expr) } else { expr }
    }

    fn matcher(&mut self, text: &str) -> Option<Matcher> {
        let Some((field, raw)) = text.split_once(':') else {
            return Some(if text.eq_ignore_ascii_case("partitioned") {
                Matcher::Partitioned
            } else {
                Matcher::Substring(unquote(text).to_ascii_lowercase())
            });
        };
        let value = unquote(raw);
        let tag = |raw: &str| {
            raw.split_once('=').map_or_else(
                || (unquote(raw), None),
                |(k, v)| (unquote(k), Some(unquote(v))),
            )
        };
        let field = field.to_ascii_lowercase();
        Some(match field.as_str() {
            "key" | "asset" => Matcher::Key(value),
            "key_substring" => Matcher::Substring(value.to_ascii_lowercase()),
            "group" => Matcher::Group(value),
            "code_location" | "location" | "loc" => Matcher::Location(value),
            "kind" | "compute_kind" => Matcher::Kind(value),
            "owner" => Matcher::Owner(value.to_ascii_lowercase()),
            "job" => Matcher::Job(value),
            "tag" | "column_tag" => {
                let (k, v) = tag(raw);
                // A tag key never holds a colon: `tag:a:b` is a typo for `tag:a=b`.
                if let Some((key, value)) = k.split_once(':') {
                    self.problems
                        .push(format!("`{field}:{k}`: write it {field}:{key}={value}"));
                    return None;
                }
                if field == "tag" {
                    Matcher::Tag(k, v)
                } else {
                    Matcher::ColumnTag(k, v)
                }
            }
            "column" => Matcher::Column(value),
            "table_name" | "table" => Matcher::TableName(value),
            "changed_in_branch" => Matcher::Changed(
                (!value.eq_ignore_ascii_case("any") && !value.is_empty())
                    .then(|| value.to_ascii_uppercase()),
            ),
            "status" => match value.to_ascii_lowercase().as_str() {
                "failed" | "failure" | "error" => Matcher::Status(AssetStatus::Failed),
                "running" | "in_progress" | "materializing" => {
                    Matcher::Status(AssetStatus::Running)
                }
                "queued" => Matcher::Status(AssetStatus::Queued),
                "materialized" | "success" | "ok" => Matcher::Status(AssetStatus::Materialized),
                "never" | "missing" | "unmaterialized" => Matcher::Status(AssetStatus::Never),
                other => {
                    self.problems.push(format!(
                        "unknown status `{other}` (failed, running, queued, materialized, never)"
                    ));
                    return None;
                }
            },
            "materialized" | "materialised" | "last_materialized" => {
                if let Some(age) = parse_age(&value) {
                    Matcher::Materialized(age)
                } else {
                    self.problems.push(format!(
                        "`materialized:{value}`: use >20h (older), <1d (within) or never"
                    ));
                    return None;
                }
            }
            "health" => match value.to_ascii_lowercase().as_str() {
                "degraded" | "bad" => Matcher::Health(Some(HealthStatus::Degraded)),
                "warning" | "warn" => Matcher::Health(Some(HealthStatus::Warning)),
                "healthy" | "ok" | "good" => Matcher::Health(Some(HealthStatus::Healthy)),
                "unhealthy" | "problem" | "problems" => Matcher::Health(None),
                "unknown" => Matcher::Health(Some(HealthStatus::Unknown)),
                other => {
                    self.problems.push(format!(
                        "unknown health `{other}` (healthy, warning, degraded, unhealthy, unknown)"
                    ));
                    return None;
                }
            },
            _ => {
                self.problems
                    .push(format!("unknown filter `{field}:` (try {FIELDS})"));
                return None;
            }
        })
    }
}

/// `+`, `++`, `+2`, `+*`, `*`: a lineage suffix written on its own.
fn suffix_only(word: &str) -> Option<Hops> {
    if word == "*" || word == "+*" {
        return Some(Hops::Unlimited);
    }
    if !word.is_empty() && word.chars().all(|c| c == '+') {
        return Some(Hops::Limited(word.len()));
    }
    word.strip_prefix('+')
        .filter(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
        .and_then(|d| d.parse().ok())
        .map(Hops::Limited)
}

/// `+x` → 1 hop, `++x` → 2, `3+x` → 3, `*x` → unlimited.
fn graph_prefix(token: &str) -> (Option<Hops>, &str) {
    if let Some(rest) = token.strip_prefix('*')
        && !rest.starts_with('"')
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
    if pluses > 0 {
        return (Some(Hops::Limited(pluses)), &token[pluses..]);
    }
    (None, token)
}

/// `x+` → 1 hop, `x++` → 2, `x+3` → 3, `x+*` → unlimited (a bare
/// trailing `*` would be part of a glob).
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
    let rest = value[1..].trim_start_matches('=').trim();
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
