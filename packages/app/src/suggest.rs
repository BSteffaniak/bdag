//! Filter help: completions for the word at the cursor, drawn from the
//! deployment (groups, kinds, tags, jobs, sensors, …), plus examples and
//! recent filters when the box is empty. Pure: the caller passes what is
//! loaded.

use std::collections::BTreeMap;

use bdag_client::models::{AssetKey, AssetSchema, RunSummary};
use bdag_graph::{AssetGraph, fuzzy_score};

/// Most suggestions shown.
pub const MAX: usize = 8;

/// One suggestion: what to show and the edit that applies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// What is shown (usually the text inserted).
    pub label: String,
    /// What it means or how many it matches.
    pub detail: String,
    /// The characters it replaces, `[start, end)`.
    pub start: usize,
    /// End of the replaced characters.
    pub end: usize,
    /// The replacement.
    pub text: String,
    /// Where the cursor ends: this many characters before the end of
    /// `text` (inside `roots()`).
    pub back: usize,
}

/// The help for the filter as typed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Help {
    /// What the list is (`Fields`, `Groups`, `Recent and examples`).
    pub title: String,
    /// The suggestions, best first.
    pub items: Vec<Suggestion>,
}

/// Apply `s` to `text`: the new text and cursor (characters).
#[must_use]
pub fn apply(text: &str, s: &Suggestion) -> (String, usize) {
    let chars: Vec<char> = text.chars().collect();
    let start = s.start.min(chars.len());
    let end = s.end.clamp(start, chars.len());
    let mut out: String = chars[..start].iter().collect();
    out.push_str(&s.text);
    let cursor = out.chars().count() - s.back.min(s.text.chars().count());
    out.extend(&chars[end..]);
    (out, cursor)
}

/// The word around the cursor: `(start, cursor, end)` in characters. Words
/// end at spaces and parentheses outside quotes.
fn word_at(text: &str, cursor: usize) -> (usize, usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    let cursor = cursor.min(chars.len());
    let mut quoted = false;
    let mut start = 0;
    for (i, c) in chars[..cursor].iter().enumerate() {
        match c {
            '"' => quoted = !quoted,
            c if !quoted && (c.is_whitespace() || *c == '(' || *c == ')') => start = i + 1,
            _ => {}
        }
    }
    let mut end = cursor;
    while end < chars.len() {
        let c = chars[end];
        if c == '"' {
            quoted = !quoted;
        } else if !quoted && (c.is_whitespace() || c == '(' || c == ')') {
            break;
        }
        end += 1;
    }
    (start, cursor, end)
}

/// Split a word into its operator prefix (`-`, `+`, `2+`, `*`) and the rest.
fn split_prefix(word: &str) -> (&str, &str) {
    let mut at = 0;
    let bytes = word.as_bytes();
    if bytes.first() == Some(&b'-') {
        at = 1;
    }
    let rest = &word[at..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let ops = if digits > 0 && rest.as_bytes().get(digits) == Some(&b'+') {
        digits + 1
    } else {
        rest.bytes()
            .take_while(|b| *b == b'+' || *b == b'*')
            .count()
    };
    word.split_at(at + ops)
}

/// Quote a value that would not survive as one word.
fn quote(value: &str) -> String {
    if value.is_empty()
        || value
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '(' | ')' | '"' | ':'))
    {
        format!("\"{}\"", value.replace('"', ""))
    } else {
        value.to_owned()
    }
}

/// Values ranked against a partial: fuzzy score, then how often they occur.
fn rank<'a>(values: &'a BTreeMap<String, usize>, partial: &str) -> Vec<(&'a str, usize)> {
    let partial = partial.trim_matches('"');
    let mut scored: Vec<(i64, &str, usize)> = values
        .iter()
        .filter_map(|(v, n)| fuzzy_score(partial, v).map(|s| (s, v.as_str(), *n)))
        .collect();
    if partial.is_empty() {
        scored.sort_by(|a, b| b.2.cmp(&a.2).then(a.1.cmp(b.1)));
    } else {
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.2.cmp(&a.2)));
    }
    scored.into_iter().map(|(_, v, n)| (v, n)).collect()
}

fn count(n: usize, one: &str, many: &str) -> String {
    bdag_client::models::format::plural(n, one, many)
}

// -- Assets -------------------------------------------------------------------

/// What asset suggestions are drawn from.
pub struct AssetSources<'a> {
    /// The asset graph.
    pub graph: &'a AssetGraph,
    /// Table schemas, when loaded.
    pub schemas: Option<&'a BTreeMap<AssetKey, AssetSchema>>,
    /// Recent filters, newest first.
    pub recent: &'a [String],
    /// Saved filters: `(label, filter)`.
    pub favorites: &'a [(String, String)],
}

const ASSET_FIELDS: &[(&str, &str)] = &[
    ("key:", "asset key; * matches anything"),
    ("group:", "asset group"),
    ("code_location:", "code location"),
    ("kind:", "kind (dbt, python, …)"),
    ("owner:", "owner email or team"),
    ("tag:", "definition tag (key=value or key)"),
    ("job:", "a job that includes it"),
    ("status:", "latest run status"),
    ("health:", "Dagster asset health"),
    ("materialized:", "time since the last materialization"),
    ("partitioned", "partitioned assets"),
    ("roots(", "the ones with nothing upstream in the set"),
    ("sinks(", "the ones with nothing downstream in the set"),
    ("column:", "column name (table schema)"),
    ("column_tag:", "column tag (table schema)"),
    ("table_name:", "table it is stored in"),
    ("changed_in_branch:", "changed in a branch deployment"),
    ("key_substring:", "part of the asset key"),
];

const KEYWORDS: &[(&str, &str)] = &[
    ("and", "both (a space works too)"),
    ("or", "either"),
    ("not", "everything but"),
];

const STATUSES: &[(&str, &str)] = &[
    ("failed", "the latest run failed"),
    ("running", "materializing now"),
    ("queued", "waiting to run"),
    ("materialized", "materialized successfully"),
    ("never", "never materialized"),
];

const HEALTH: &[(&str, &str)] = &[
    ("unhealthy", "warning or degraded"),
    ("degraded", "failing checks or materializations"),
    ("warning", "warnings"),
    ("healthy", "all good"),
    ("unknown", "no health data"),
];

const AGES: &[(&str, &str)] = &[
    (">20h", "not in 20 hours (or never)"),
    (">1d", "not in a day (or never)"),
    (">7d", "not in a week (or never)"),
    ("<1h", "in the last hour"),
    ("<1d", "in the last day"),
    ("never", "never materialized"),
];

const CHANGES: &[(&str, &str)] = &[
    ("any", "changed in any way"),
    ("new", "added in the branch"),
    ("code_version", "code version changed"),
    ("dependencies", "dependencies changed"),
    ("partitions_definition", "partitions changed"),
    ("tags", "tags changed"),
    ("metadata", "metadata changed"),
    ("removed", "removed in the branch"),
];

/// Values per field, with how many assets have each.
fn asset_values(src: &AssetSources<'_>, field: &str) -> BTreeMap<String, usize> {
    let mut out: BTreeMap<String, usize> = BTreeMap::new();
    let mut add = |v: &str| *out.entry(v.to_owned()).or_default() += 1;
    let nodes = src.graph.nodes();
    match field {
        "group" => nodes.iter().for_each(|n| add(&n.group_name)),
        "code_location" | "location" => nodes.iter().for_each(|n| add(&n.repository.location.name)),
        "kind" => nodes.iter().flat_map(|n| &n.kinds).for_each(|k| add(k)),
        "owner" => nodes
            .iter()
            .flat_map(|n| &n.owners)
            .for_each(|o| add(&o.display())),
        "tag" => {
            for t in nodes.iter().flat_map(|n| &n.tags) {
                if t.value.is_empty() {
                    add(&t.key);
                } else {
                    add(&format!("{}={}", t.key, t.value));
                }
            }
        }
        "job" => nodes
            .iter()
            .flat_map(|n| &n.job_names)
            .filter(|j| !j.starts_with("__"))
            .for_each(|j| add(j)),
        "column" => src
            .schemas
            .into_iter()
            .flat_map(BTreeMap::values)
            .flat_map(|s| &s.columns)
            .for_each(|c| add(&c.name)),
        "column_tag" => src
            .schemas
            .into_iter()
            .flat_map(BTreeMap::values)
            .flat_map(|s| &s.columns)
            .flat_map(|c| &c.tags)
            .for_each(|t| add(&t.key)),
        "table_name" | "table" => src
            .schemas
            .into_iter()
            .flat_map(BTreeMap::values)
            .filter_map(|s| s.table_name.as_deref())
            .for_each(&mut add),
        _ => {}
    }
    out
}

/// Help for an asset selection with the cursor at `cursor` (characters).
#[must_use]
#[allow(clippy::too_many_lines)] // one table of what each kind of word completes to
pub fn assets(text: &str, cursor: usize, src: &AssetSources<'_>) -> Help {
    if text.trim().is_empty() {
        return empty_help(
            text,
            src.favorites,
            recent(src.recent).chain(asset_examples(src)).collect(),
        );
    }
    let (start, cursor, end) = word_at(text, cursor);
    let word: String = text.chars().skip(start).take(cursor - start).collect();
    let (prefix, rest) = split_prefix(&word);
    let at = start + prefix.chars().count();
    let item = |label: String, detail: String, insert: String, back: usize| Suggestion {
        label,
        detail,
        start: at,
        end,
        text: insert,
        back,
    };
    if rest.starts_with('@') {
        return Help {
            title: "Saved filters".to_owned(),
            items: favorite_items(src.favorites, text, at, end, rest),
        };
    }
    // A field's values.
    if let Some((field, partial)) = rest.split_once(':') {
        let field_lc = field.to_ascii_lowercase();
        let fixed = |list: &[(&str, &str)]| -> Vec<Suggestion> {
            list.iter()
                .filter(|(v, _)| fuzzy_score(partial, v).is_some())
                .map(|(v, d)| {
                    item(
                        format!("{field}:{v}"),
                        (*d).to_owned(),
                        format!("{field}:{v} "),
                        0,
                    )
                })
                .collect()
        };
        let (title, items) = match field_lc.as_str() {
            "status" => ("Statuses", fixed(STATUSES)),
            "health" => ("Health", fixed(HEALTH)),
            "materialized" | "materialised" | "last_materialized" => {
                ("Last materialized", fixed(AGES))
            }
            "changed_in_branch" => ("Branch changes", fixed(CHANGES)),
            "key" | "asset" | "key_substring" => ("Asset keys", key_items(src, partial, &item)),
            _ => {
                let values = asset_values(src, &field_lc);
                let items = rank(&values, partial)
                    .into_iter()
                    .take(MAX)
                    .map(|(v, n)| {
                        let v = if field_lc == "tag" || field_lc == "column_tag" {
                            v.split_once('=').map_or_else(
                                || quote(v),
                                |(k, val)| format!("{}={}", quote(k), quote(val)),
                            )
                        } else {
                            quote(v)
                        };
                        item(
                            format!("{field}:{v}"),
                            count(n, "asset", "assets"),
                            format!("{field}:{v} "),
                            0,
                        )
                    })
                    .collect();
                let title = match field_lc.as_str() {
                    "column" | "column_tag" | "table_name" | "table" if src.schemas.is_none() => {
                        "Table schemas are loading…"
                    }
                    _ => "Values",
                };
                (title, items)
            }
        };
        return Help {
            title: title.to_owned(),
            items: items.into_iter().take(MAX).collect(),
        };
    }
    // A plain word: fields and keywords it starts, then values and keys
    // that contain it.
    let lower = rest.to_ascii_lowercase();
    let mut items: Vec<Suggestion> = favorite_items(src.favorites, text, at, end, rest);
    items.extend(
        ASSET_FIELDS
            .iter()
            .chain(if prefix.is_empty() { KEYWORDS } else { &[] })
            .filter(|(name, _)| name.starts_with(&lower) && **name != lower)
            .map(|(name, detail)| {
                let (insert, back) = if name.ends_with('(') {
                    (format!("{name})"), 1)
                } else if name.ends_with(':') {
                    ((*name).to_owned(), 0)
                } else {
                    (format!("{name} "), 0)
                };
                item((*name).to_owned(), (*detail).to_owned(), insert, back)
            }),
    );
    if !lower.is_empty() {
        for field in ["group", "code_location", "kind", "tag", "owner"] {
            let values = asset_values(src, field);
            for (v, n) in values
                .iter()
                .filter(|(v, _)| v.to_ascii_lowercase().contains(&lower))
                .take(3)
            {
                let v = if field == "tag" {
                    v.split_once('=').map_or_else(
                        || quote(v),
                        |(k, val)| format!("{}={}", quote(k), quote(val)),
                    )
                } else {
                    quote(v)
                };
                items.push(item(
                    format!("{field}:{v}"),
                    count(*n, "asset", "assets"),
                    format!("{field}:{v} "),
                    0,
                ));
            }
        }
        items.extend(key_items(src, rest, &item).into_iter().take(3));
    }
    items.truncate(MAX);
    Help {
        title: if lower.is_empty() {
            "Fields".to_owned()
        } else {
            format!("Matching “{rest}”")
        },
        items,
    }
}

fn key_items(
    src: &AssetSources<'_>,
    partial: &str,
    item: &dyn Fn(String, String, String, usize) -> Suggestion,
) -> Vec<Suggestion> {
    let needle = partial
        .trim_matches('"')
        .trim_matches('*')
        .to_ascii_lowercase();
    let mut out = Vec::new();
    if !needle.is_empty() {
        let glob = format!("key:\"*{needle}*\"");
        let n = src
            .graph
            .nodes()
            .iter()
            .filter(|n| {
                n.asset_key
                    .to_slash()
                    .to_ascii_lowercase()
                    .contains(&needle)
            })
            .count();
        out.push(item(
            glob.clone(),
            format!(
                "keys containing “{needle}” ({})",
                count(n, "asset", "assets")
            ),
            format!("{glob} "),
            0,
        ));
    }
    let mut keys: Vec<(i64, String)> = src
        .graph
        .nodes()
        .iter()
        .filter_map(|n| {
            let key = n.asset_key.to_slash();
            fuzzy_score(&needle, &key).map(|s| (s, key))
        })
        .collect();
    keys.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    out.extend(keys.into_iter().take(MAX).map(|(_, key)| {
        let label = format!("key:{}", quote(&key));
        item(label.clone(), "asset".to_owned(), format!("{label} "), 0)
    }));
    out
}

/// Examples made from the deployment's own names.
fn asset_examples(src: &AssetSources<'_>) -> impl Iterator<Item = (String, String)> {
    let top = |field: &str| {
        let values = asset_values(src, field);
        let mut v: Vec<(String, usize)> = values.into_iter().collect();
        v.sort_by_key(|a| std::cmp::Reverse(a.1));
        v.into_iter().map(|(name, _)| name).collect::<Vec<_>>()
    };
    let groups = top("group");
    let kinds = top("kind");
    let tags = top("tag");
    let mut out: Vec<(String, String)> = Vec::new();
    if let Some(g) = groups.first() {
        out.push((
            format!("group:{}", quote(g)),
            "everything in a group".to_owned(),
        ));
    }
    out.push((
        "materialized:>20h".to_owned(),
        "not materialized in 20 hours (or never)".to_owned(),
    ));
    out.push((
        "status:failed".to_owned(),
        "the latest run failed".to_owned(),
    ));
    if let Some(word) = src
        .graph
        .nodes()
        .first()
        .and_then(|n| n.asset_key.path.last())
    {
        out.push((
            format!("+key:\"*{word}*\"+"),
            "matching keys, one step up- and downstream".to_owned(),
        ));
    }
    if let Some(g) = groups.first() {
        out.push((
            format!("roots(group:{})", quote(g)),
            "where data enters a group".to_owned(),
        ));
    }
    match (kinds.first(), kinds.get(1)) {
        (Some(a), Some(b)) => out.push((
            format!(
                "(kind:{} or kind:{}) and not status:materialized",
                quote(a),
                quote(b)
            ),
            "either kind, not yet materialized successfully".to_owned(),
        )),
        (Some(a), None) => out.push((format!("kind:{}", quote(a)), "one kind".to_owned())),
        _ => {}
    }
    if let Some(t) = tags.first() {
        out.push((format!("tag:{t}"), "a definition tag".to_owned()));
    }
    out.push((
        "health:unhealthy".to_owned(),
        "failing checks or overdue".to_owned(),
    ));
    out.into_iter()
}

fn recent(recent: &[String]) -> impl Iterator<Item = (String, String)> + '_ {
    recent
        .iter()
        .take(4)
        .map(|r| (r.clone(), "recent".to_owned()))
}

/// With an empty box: saved filters, then recent ones and examples.
fn empty_help(text: &str, favorites: &[(String, String)], rest: Vec<(String, String)>) -> Help {
    let len = text.chars().count();
    let mut items: Vec<Suggestion> = favorites
        .iter()
        .map(|(label, filter)| Suggestion {
            label: format!("★ {label}"),
            detail: filter.clone(),
            start: 0,
            end: len,
            text: filter.clone(),
            back: 0,
        })
        .collect();
    let saved: Vec<&str> = favorites.iter().map(|(_, f)| f.as_str()).collect();
    items.extend(whole(
        text,
        rest.into_iter()
            .filter(|(t, _)| !saved.contains(&t.as_str()))
            .collect(),
    ));
    items.truncate(MAX);
    Help {
        title: if favorites.is_empty() {
            "Recent and examples".to_owned()
        } else {
            "Saved, recent and examples".to_owned()
        },
        items,
    }
}

/// Saved filters whose label matches `word`: as the whole filter when the
/// word is all there is, else as an `@label` reference.
fn favorite_items(
    favorites: &[(String, String)],
    text: &str,
    start: usize,
    end: usize,
    word: &str,
) -> Vec<Suggestion> {
    let reference_only = word.starts_with('@');
    let needle = word.trim_start_matches('@').trim_matches('"');
    if needle.is_empty() && !reference_only {
        return Vec::new();
    }
    let alone = !reference_only && text.trim() == word;
    let len = text.chars().count();
    let mut scored: Vec<(i64, &(String, String))> = favorites
        .iter()
        .filter_map(|f| fuzzy_score(needle, &f.0).map(|s| (s, f)))
        .collect();
    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    scored
        .into_iter()
        .map(|(_, (label, filter))| {
            if alone {
                Suggestion {
                    label: format!("★ {label}"),
                    detail: filter.clone(),
                    start: 0,
                    end: len,
                    text: filter.clone(),
                    back: 0,
                }
            } else {
                let r = bdag_config::filters::reference(label);
                Suggestion {
                    label: r.clone(),
                    detail: format!("★ {filter}"),
                    start,
                    end,
                    text: format!("{r} "),
                    back: 0,
                }
            }
        })
        .collect()
}

/// Suggestions that replace the whole text.
fn whole(text: &str, items: Vec<(String, String)>) -> Vec<Suggestion> {
    let len = text.chars().count();
    let mut seen = std::collections::BTreeSet::new();
    items
        .into_iter()
        .filter(|(t, _)| seen.insert(t.clone()))
        .take(MAX)
        .map(|(t, detail)| Suggestion {
            label: t.clone(),
            detail,
            start: 0,
            end: len,
            text: t,
            back: 0,
        })
        .collect()
}

// -- Runs ---------------------------------------------------------------------

/// What run suggestions are drawn from.
pub struct RunSources<'a> {
    /// Job names.
    pub jobs: &'a [String],
    /// Sensor names.
    pub sensors: &'a [String],
    /// Schedule names.
    pub schedules: &'a [String],
    /// Backfill ids, newest first.
    pub backfills: &'a [String],
    /// The runs loaded.
    pub runs: &'a [RunSummary],
    /// Today, local (`2026-12-08`).
    pub today: &'a str,
    /// Recent filters, newest first.
    pub recent: &'a [String],
    /// Saved filters: `(label, filter)`.
    pub favorites: &'a [(String, String)],
}

const RUN_FIELDS: &[(&str, &str)] = &[
    ("status:", "run status (a,b for either)"),
    ("job:", "job"),
    ("created:", "when it was created (<2h, >7d, a date)"),
    ("sensor:", "launched by a sensor"),
    ("schedule:", "launched by a schedule"),
    ("backfill:", "part of a backfill"),
    ("launched_by:", "the user who launched it"),
    ("partition:", "partition"),
    ("tag:", "run tag (key=value)"),
];

const RUN_STATUSES: &[(&str, &str)] = &[
    ("running", "started and not finished"),
    ("queued", "waiting for a slot"),
    ("starting", "starting up"),
    ("failure", "failed"),
    ("success", "succeeded"),
    ("canceling", "being canceled"),
    ("canceled", "canceled"),
];

fn run_values(src: &RunSources<'_>, field: &str) -> BTreeMap<String, usize> {
    let mut out: BTreeMap<String, usize> = BTreeMap::new();
    let mut add = |v: &str| *out.entry(v.to_owned()).or_default() += 1;
    let runs = src.runs;
    let tag = |key: &'static str| runs.iter().filter_map(move |r| r.tag(key));
    match field {
        "job" => src
            .jobs
            .iter()
            .filter(|j| !j.starts_with("__"))
            .for_each(|j| add(j)),
        "sensor" => src.sensors.iter().for_each(|s| add(s)),
        "schedule" => src.schedules.iter().for_each(|s| add(s)),
        "backfill" => src.backfills.iter().take(20).for_each(|b| add(b)),
        "launched_by" | "user" => tag("user").for_each(&mut add),
        "partition" => tag("dagster/partition").for_each(&mut add),
        "tag" => src
            .runs
            .iter()
            .flat_map(|r| &r.tags)
            .filter(|t| !t.key.starts_with(".dagster"))
            .for_each(|t| add(&format!("{}={}", t.key, t.value))),
        _ => {}
    }
    out
}

/// Help for a runs filter with the cursor at `cursor` (characters).
#[must_use]
#[allow(clippy::too_many_lines)] // one table of what each kind of word completes to
pub fn runs(text: &str, cursor: usize, src: &RunSources<'_>) -> Help {
    if text.trim().is_empty() {
        return empty_help(
            text,
            src.favorites,
            recent(src.recent).chain(run_examples(src)).collect(),
        );
    }
    let (start, cursor, end) = word_at(text, cursor);
    let word: String = text.chars().skip(start).take(cursor - start).collect();
    let item = |label: String, detail: String, s: usize, insert: String| Suggestion {
        label,
        detail,
        start: s,
        end,
        text: insert,
        back: 0,
    };
    if word.starts_with('@') {
        return Help {
            title: "Saved filters".to_owned(),
            items: favorite_items(src.favorites, text, start, end, &word),
        };
    }
    if let Some((field, partial)) = word.split_once(':') {
        let field_lc = field.to_ascii_lowercase();
        let items: Vec<Suggestion> = match field_lc.as_str() {
            "status" => {
                // After a comma, complete the last status only.
                let done = partial.rsplit_once(',').map_or("", |(d, _)| d);
                let last = partial.rsplit_once(',').map_or(partial, |(_, l)| l);
                RUN_STATUSES
                    .iter()
                    .filter(|(s, _)| fuzzy_score(last, s).is_some())
                    .map(|(s, d)| {
                        let value = if done.is_empty() {
                            (*s).to_owned()
                        } else {
                            format!("{done},{s}")
                        };
                        item(
                            format!("status:{value}"),
                            (*d).to_owned(),
                            start,
                            format!("status:{value} "),
                        )
                    })
                    .collect()
            }
            "created" => [
                ("<1h", "in the last hour"),
                ("<24h", "in the last day"),
                ("<7d", "in the last week"),
                (">7d", "more than a week ago"),
            ]
            .iter()
            .map(|(v, d)| ((*v).to_owned(), (*d).to_owned()))
            .chain([
                (src.today.to_owned(), "today".to_owned()),
                (
                    format!(">{}", src.today),
                    "after the start of today".to_owned(),
                ),
            ])
            .filter(|(v, _)| fuzzy_score(partial, v).is_some())
            .map(|(v, d)| item(format!("created:{v}"), d, start, format!("created:{v} ")))
            .collect(),
            _ => {
                let values = run_values(src, &field_lc);
                rank(&values, partial)
                    .into_iter()
                    .take(MAX)
                    .map(|(v, n)| {
                        let v = quote(v);
                        let detail = match field_lc.as_str() {
                            "launched_by" | "user" | "partition" | "tag" => {
                                count(n, "run loaded", "runs loaded")
                            }
                            _ => String::new(),
                        };
                        item(
                            format!("{field}:{v}"),
                            detail,
                            start,
                            format!("{field}:{v} "),
                        )
                    })
                    .collect()
            }
        };
        return Help {
            title: "Values".to_owned(),
            items: items.into_iter().take(MAX).collect(),
        };
    }
    let lower = word.to_ascii_lowercase();
    let mut items: Vec<Suggestion> = favorite_items(src.favorites, text, start, end, &word);
    items.extend(
        RUN_STATUSES
            .iter()
            .filter(|(s, _)| !lower.is_empty() && s.starts_with(&lower) && **s != lower)
            .map(|(s, d)| item((*s).to_owned(), (*d).to_owned(), start, format!("{s} ")))
            .chain(
                RUN_FIELDS
                    .iter()
                    .filter(|(f, _)| f.starts_with(&lower))
                    .map(|(f, d)| item((*f).to_owned(), (*d).to_owned(), start, (*f).to_owned())),
            ),
    );
    if !lower.is_empty() {
        for field in ["job", "sensor", "schedule"] {
            let values = run_values(src, field);
            for v in values
                .keys()
                .filter(|v| v.to_ascii_lowercase().contains(&lower))
                .take(3)
            {
                let v = quote(v);
                items.push(item(
                    format!("{field}:{v}"),
                    String::new(),
                    start,
                    format!("{field}:{v} "),
                ));
            }
        }
    }
    items.truncate(MAX);
    Help {
        title: if lower.is_empty() {
            "Filters".to_owned()
        } else {
            format!("Matching “{word}”")
        },
        items,
    }
}

fn run_examples(src: &RunSources<'_>) -> impl Iterator<Item = (String, String)> {
    let mut out = vec![
        ("running".to_owned(), "started and not finished".to_owned()),
        (
            "failure created:<24h".to_owned(),
            "failed in the last day".to_owned(),
        ),
        (
            "status:queued,running".to_owned(),
            "waiting or running".to_owned(),
        ),
    ];
    if let Some(j) = src.jobs.iter().find(|j| !j.starts_with("__")) {
        out.push((format!("job:{}", quote(j)), "one job's runs".to_owned()));
    }
    if let Some(s) = src.sensors.first() {
        out.push((
            format!("sensor:{} failure", quote(s)),
            "a sensor's failed runs".to_owned(),
        ));
    }
    if let Some(u) = src.runs.iter().find_map(|r| r.tag("user")) {
        out.push((
            format!("launched_by:{}", quote(u)),
            "runs a user launched".to_owned(),
        ));
    }
    out.push((format!("created:{}", src.today), "created today".to_owned()));
    out.into_iter()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_and_prefixes() {
        assert_eq!(word_at("group:a kin", 11), (8, 11, 11));
        assert_eq!(word_at("(group:sa or x)", 9), (1, 9, 9));
        assert_eq!(word_at(r#"key:"a b" gr"#, 6), (0, 6, 9));
        assert_eq!(split_prefix("+key:x"), ("+", "key:x"));
        assert_eq!(split_prefix("2+key:x"), ("2+", "key:x"));
        assert_eq!(split_prefix("-*group:x"), ("-*", "group:x"));
        assert_eq!(split_prefix("group"), ("", "group"));
    }

    #[test]
    fn applying_replaces_the_word_and_places_the_cursor() {
        let s = Suggestion {
            label: String::new(),
            detail: String::new(),
            start: 8,
            end: 11,
            text: "roots()".to_owned(),
            back: 1,
        };
        assert_eq!(
            apply("group:a roo x", &s),
            ("group:a roots() x".to_owned(), 14)
        );
    }
}
