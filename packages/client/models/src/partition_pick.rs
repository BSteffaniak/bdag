//! Choosing partitions to materialize, independent of any UI.
//!
//! A [`PartitionSpace`] is an asset's partitions with their status, in key
//! order (two-dimensional ones primary-major). A [`Pick`] (a preset, or a
//! custom choice per dimension) resolves to positions in that list, and
//! [`Wire`] turns them into what Dagster's backfill API takes: all
//! partitions, start–end ranges (contiguous time windows), or keys.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{AssetKey, PartitionState, PartitionStatus};

/// How a dimension is partitioned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PartitionKind {
    /// Time windows (daily, hourly, …), in time order.
    TimeWindow,
    /// A fixed list.
    Static,
    /// Keys added at runtime (by sensors, or by hand).
    Dynamic,
    /// Two dimensions.
    Multi,
}

impl PartitionKind {
    /// From Dagster's `PartitionDefinitionType`.
    #[must_use]
    pub fn from_graphql(value: &str) -> Self {
        match value {
            "TIME_WINDOW" => Self::TimeWindow,
            "DYNAMIC" => Self::Dynamic,
            "MULTIPARTITIONED" => Self::Multi,
            _ => Self::Static,
        }
    }
}

/// One dimension's keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dimension {
    /// Name (`default` for one-dimensional assets).
    pub name: String,
    /// How it is partitioned.
    pub kind: PartitionKind,
    /// The dynamic partitions set a new key is added to.
    pub dynamic_set: Option<String>,
    /// Keys, in order.
    pub keys: Vec<String>,
}

/// How a backfill splits an asset's partitions into runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackfillPolicy {
    /// Every partition in one run.
    SingleRun,
    /// Up to this many partitions per run (`None`: one each).
    MultiRun(Option<u32>),
}

/// An asset's partitions and their status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionSpace {
    /// The asset.
    pub asset: AssetKey,
    /// How it is partitioned.
    pub kind: PartitionKind,
    /// Dagster's description (`Daily, starting 2024-01-01 UTC.`).
    pub description: String,
    /// One dimension, or two (primary first) for multi-partitions.
    pub dimensions: Vec<Dimension>,
    /// Every partition, in key order (primary-major for two dimensions).
    pub partitions: Vec<PartitionStatus>,
    /// How backfills split it into runs (`None`: one run per partition).
    pub policy: Option<BackfillPolicy>,
}

impl PartitionSpace {
    /// What assets must share to take the same partition keys.
    #[must_use]
    pub fn scheme(&self) -> String {
        let dims: Vec<String> = self
            .dimensions
            .iter()
            .map(|d| format!("{}:{:?}:{}", d.name, d.kind, d.keys.len()))
            .collect();
        format!("{}|{}", self.description, dims.join(","))
    }

    /// The same partitions with each key's worst state across `others` of
    /// the same scheme (failed, then missing, then materializing).
    #[must_use]
    pub fn merged<'a>(&self, others: impl IntoIterator<Item = &'a Self>) -> Self {
        let mut merged = self.clone();
        for other in others {
            if other.scheme() != self.scheme() {
                continue;
            }
            for (mine, theirs) in merged.partitions.iter_mut().zip(&other.partitions) {
                if severity(theirs.state) > severity(mine.state) {
                    mine.state = theirs.state;
                }
            }
        }
        merged
    }

    /// Positions in each state.
    #[must_use]
    pub fn counts(&self, positions: &[usize]) -> StateCounts {
        let mut counts = StateCounts::default();
        for p in positions {
            match self.partitions.get(*p).map(|s| s.state) {
                Some(PartitionState::Materialized) => counts.materialized += 1,
                Some(PartitionState::Failed) => counts.failed += 1,
                Some(PartitionState::Materializing) => counts.materializing += 1,
                Some(PartitionState::Missing) => counts.missing += 1,
                None => {}
            }
        }
        counts
    }

    /// How many runs a backfill of `n` partitions takes.
    #[must_use]
    pub const fn runs(&self, n: usize) -> usize {
        if n == 0 {
            return 0;
        }
        match self.policy {
            Some(BackfillPolicy::SingleRun) => 1,
            Some(BackfillPolicy::MultiRun(Some(max))) if max > 0 => n.div_ceil(max as usize),
            _ => n,
        }
    }

    /// Secondary keys per primary key (1 for one dimension).
    fn width(&self) -> usize {
        if self.dimensions.len() == 2 {
            self.dimensions[1].keys.len().max(1)
        } else {
            1
        }
    }
}

/// How bad a state is, for merging.
const fn severity(state: PartitionState) -> u8 {
    match state {
        PartitionState::Materialized => 0,
        PartitionState::Materializing => 1,
        PartitionState::Missing => 2,
        PartitionState::Failed => 3,
    }
}

/// Partitions in each state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StateCounts {
    /// Materialized.
    pub materialized: usize,
    /// Failed.
    pub failed: usize,
    /// Missing.
    pub missing: usize,
    /// In progress.
    pub materializing: usize,
}

/// A starting point for the choice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Preset {
    /// Every partition.
    #[default]
    All,
    /// Whose latest attempt failed.
    Failed,
    /// Never materialized.
    Missing,
    /// Failed or never materialized.
    FailedOrMissing,
    /// Chosen by hand.
    Custom,
}

impl Preset {
    /// Every preset, in display order.
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Failed,
        Self::Missing,
        Self::FailedOrMissing,
        Self::Custom,
    ];

    /// The label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Failed => "Failed",
            Self::Missing => "Missing",
            Self::FailedOrMissing => "Failed and missing",
            Self::Custom => "Custom",
        }
    }

    fn takes(self, state: PartitionState) -> bool {
        match self {
            Self::All | Self::Custom => true,
            Self::Failed => state == PartitionState::Failed,
            Self::Missing => state == PartitionState::Missing,
            Self::FailedOrMissing => {
                matches!(state, PartitionState::Failed | PartitionState::Missing)
            }
        }
    }
}

/// Which partitions to materialize.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pick {
    /// The preset.
    pub preset: Preset,
    /// Custom: chosen keys of the first (primary) dimension, by position.
    pub primary: BTreeSet<usize>,
    /// Custom, two dimensions: chosen secondary keys (empty: all of them).
    pub secondary: BTreeSet<usize>,
    /// Keep only failed and missing partitions of the choice.
    pub only_failed_or_missing: bool,
}

impl Pick {
    /// The chosen partitions, as positions in `space.partitions`.
    #[must_use]
    pub fn positions(&self, space: &PartitionSpace) -> Vec<usize> {
        let width = space.width();
        space
            .partitions
            .iter()
            .enumerate()
            .filter(|(i, p)| {
                let chosen = match self.preset {
                    Preset::Custom => {
                        self.primary.contains(&(i / width))
                            && (width == 1
                                || self.secondary.is_empty()
                                || self.secondary.contains(&(i % width)))
                    }
                    preset => preset.takes(p.state),
                };
                chosen && (!self.only_failed_or_missing || Preset::FailedOrMissing.takes(p.state))
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Whether this is every partition, untouched (sent as "all").
    #[must_use]
    pub const fn is_everything(&self) -> bool {
        matches!(self.preset, Preset::All) && !self.only_failed_or_missing
    }
}

/// What the backfill API is sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Wire {
    /// Every partition.
    All,
    /// Inclusive start–end key ranges (contiguous time windows).
    Ranges(Vec<(String, String)>),
    /// Keys.
    Keys(Vec<String>),
}

impl Wire {
    /// The smallest form of `positions` in `space` (`everything`: the
    /// choice was "all", untouched).
    #[must_use]
    pub fn of(space: &PartitionSpace, positions: &[usize], everything: bool) -> Self {
        if everything && positions.len() == space.partitions.len() {
            return Self::All;
        }
        let key = |p: usize| space.partitions[p].key.clone();
        if space.kind == PartitionKind::TimeWindow {
            let mut ranges: Vec<(usize, usize)> = Vec::new();
            for &p in positions {
                match ranges.last_mut() {
                    Some((_, end)) if *end + 1 == p => *end = p,
                    _ => ranges.push((p, p)),
                }
            }
            return Self::Ranges(ranges.into_iter().map(|(a, b)| (key(a), key(b))).collect());
        }
        Self::Keys(positions.iter().map(|p| key(*p)).collect())
    }

    /// Every key it names, given the space's order.
    #[must_use]
    pub fn keys(&self, space: &PartitionSpace) -> Vec<String> {
        match self {
            Self::All => space.partitions.iter().map(|p| p.key.clone()).collect(),
            Self::Keys(keys) => keys.clone(),
            Self::Ranges(ranges) => {
                let position = |k: &str| space.partitions.iter().position(|p| p.key == k);
                ranges
                    .iter()
                    .filter_map(|(a, b)| Some((position(a)?, position(b)?)))
                    .flat_map(|(a, b)| a..=b)
                    .map(|p| space.partitions[p].key.clone())
                    .collect()
            }
        }
    }
}

/// Positions in `keys` a typed choice names.
///
/// Comma-separated parts, each one of: a key; `a..b`, `a..` or `..b`
/// (inclusive); `last N` or `first N`; `all` or `*`; or a prefix every
/// matching key starts with (`2026-11` is November).
///
/// # Errors
///
/// A message naming the part that matches nothing, or a reversed range.
pub fn parse_choice(text: &str, keys: &[String]) -> Result<BTreeSet<usize>, String> {
    let mut out = BTreeSet::new();
    let position = |key: &str| {
        keys.iter()
            .position(|k| k == key)
            .ok_or_else(|| format!("no partition `{key}`"))
    };
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let lower = part.to_ascii_lowercase();
        if lower == "all" || part == "*" {
            out.extend(0..keys.len());
            continue;
        }
        let count = |rest: &str| {
            rest.trim()
                .parse::<usize>()
                .map_err(|_| format!("`{part}`: expected a number"))
        };
        if let Some(rest) = lower.strip_prefix("last ") {
            let n = count(rest)?;
            out.extend(keys.len().saturating_sub(n)..keys.len());
            continue;
        }
        if let Some(rest) = lower.strip_prefix("first ") {
            let n = count(rest)?;
            out.extend(0..n.min(keys.len()));
            continue;
        }
        if let Some((from, to)) = part.split_once("..") {
            let (from, to) = (from.trim(), to.trim());
            let start = if from.is_empty() { 0 } else { position(from)? };
            let end = if to.is_empty() {
                keys.len()
                    .checked_sub(1)
                    .ok_or_else(|| "no partitions".to_owned())?
            } else {
                position(to)?
            };
            if start > end {
                return Err(format!("`{from}` comes after `{to}`"));
            }
            out.extend(start..=end);
            continue;
        }
        if let Ok(p) = position(part) {
            out.insert(p);
            continue;
        }
        let prefixed: Vec<usize> = keys
            .iter()
            .enumerate()
            .filter(|(_, k)| k.starts_with(part))
            .map(|(i, _)| i)
            .collect();
        if prefixed.is_empty() {
            return Err(format!("no partition `{part}`"));
        }
        out.extend(prefixed);
    }
    if out.is_empty() {
        return Err("name partitions: a key, a..b, last 7, or a prefix".to_owned());
    }
    Ok(out)
}

/// Keys that complete the last part of a typed choice (for suggestions).
#[must_use]
pub fn suggest(text: &str, keys: &[String], limit: usize) -> Vec<String> {
    let last = text.rsplit([',', '.']).next().unwrap_or_default().trim();
    if last.is_empty() {
        return Vec::new();
    }
    let lower = last.to_ascii_lowercase();
    keys.iter()
        .filter(|k| k.to_ascii_lowercase().contains(&lower) && k.as_str() != last)
        .take(limit)
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn daily(states: &[PartitionState]) -> PartitionSpace {
        let keys: Vec<String> = (1..=states.len())
            .map(|d| format!("2026-11-{d:02}"))
            .collect();
        PartitionSpace {
            asset: AssetKey::parse("silver/sales/orders"),
            kind: PartitionKind::TimeWindow,
            description: "Daily".to_owned(),
            dimensions: vec![Dimension {
                name: "default".to_owned(),
                kind: PartitionKind::TimeWindow,
                dynamic_set: None,
                keys: keys.clone(),
            }],
            partitions: keys
                .into_iter()
                .zip(states)
                .map(|(key, state)| PartitionStatus { key, state: *state })
                .collect(),
            policy: Some(BackfillPolicy::MultiRun(Some(2))),
        }
    }

    use PartitionState::{Failed as F, Materialized as M, Missing as X};

    #[test]
    fn presets_resolve_by_status() {
        let space = daily(&[M, F, X, M, X]);
        let pick = |preset| Pick {
            preset,
            ..Pick::default()
        };
        assert_eq!(pick(Preset::All).positions(&space), [0, 1, 2, 3, 4]);
        assert_eq!(pick(Preset::Failed).positions(&space), [1]);
        assert_eq!(pick(Preset::Missing).positions(&space), [2, 4]);
        assert_eq!(pick(Preset::FailedOrMissing).positions(&space), [1, 2, 4]);
        let narrowed = Pick {
            preset: Preset::Custom,
            primary: (0..4).collect(),
            only_failed_or_missing: true,
            ..Pick::default()
        };
        assert_eq!(narrowed.positions(&space), [1, 2]);
        assert_eq!(space.counts(&[0, 1, 2]).failed, 1);
        assert_eq!(space.runs(5), 3, "two per run");
    }

    #[test]
    fn time_windows_go_as_ranges_and_others_as_keys() {
        let space = daily(&[M, M, M, M, M]);
        assert_eq!(Wire::of(&space, &[0, 1, 2, 3, 4], true), Wire::All);
        let wire = Wire::of(&space, &[0, 1, 3], false);
        assert_eq!(
            wire,
            Wire::Ranges(vec![
                ("2026-11-01".to_owned(), "2026-11-02".to_owned()),
                ("2026-11-04".to_owned(), "2026-11-04".to_owned()),
            ])
        );
        assert_eq!(wire.keys(&space).len(), 3);
        let mut statics = space;
        statics.kind = PartitionKind::Static;
        assert_eq!(
            Wire::of(&statics, &[2], false),
            Wire::Keys(vec!["2026-11-03".to_owned()])
        );
    }

    #[test]
    fn two_dimensions_cross_their_choices() {
        let dates = ["2026-11-01", "2026-11-02"];
        let regions = ["eu", "us", "apac"];
        let space = PartitionSpace {
            asset: AssetKey::parse("gold/revenue"),
            kind: PartitionKind::Multi,
            description: "Multi".to_owned(),
            dimensions: vec![
                Dimension {
                    name: "date".to_owned(),
                    kind: PartitionKind::TimeWindow,
                    dynamic_set: None,
                    keys: dates.iter().map(|d| (*d).to_owned()).collect(),
                },
                Dimension {
                    name: "region".to_owned(),
                    kind: PartitionKind::Static,
                    dynamic_set: None,
                    keys: regions.iter().map(|r| (*r).to_owned()).collect(),
                },
            ],
            partitions: dates
                .iter()
                .flat_map(|d| regions.iter().map(move |r| format!("{d}|{r}")))
                .map(|key| PartitionStatus { key, state: M })
                .collect(),
            policy: None,
        };
        let pick = Pick {
            preset: Preset::Custom,
            primary: [1].into(),
            secondary: [0, 2].into(),
            ..Pick::default()
        };
        let keys = Wire::of(&space, &pick.positions(&space), false).keys(&space);
        assert_eq!(keys, ["2026-11-02|eu", "2026-11-02|apac"]);
    }

    #[test]
    fn merging_keeps_the_worst_state() {
        let a = daily(&[M, M, X]);
        let mut b = daily(&[F, M, M]);
        b.asset = AssetKey::parse("silver/sales/returns");
        let merged = a.merged([&b]);
        let states: Vec<PartitionState> = merged.partitions.iter().map(|p| p.state).collect();
        assert_eq!(states, [F, M, X]);
    }

    #[test]
    fn typed_choices_take_ranges_lists_counts_and_prefixes() {
        let keys: Vec<String> = ["2026-10-30", "2026-10-31", "2026-11-01", "2026-11-02"]
            .iter()
            .map(|k| (*k).to_owned())
            .collect();
        let parse = |t: &str| parse_choice(t, &keys).map(|s| s.into_iter().collect::<Vec<_>>());
        assert_eq!(parse("2026-10-31..2026-11-01").unwrap(), [1, 2]);
        assert_eq!(parse("2026-11-01..").unwrap(), [2, 3]);
        assert_eq!(parse("..2026-10-30").unwrap(), [0]);
        assert_eq!(parse("last 2").unwrap(), [2, 3]);
        assert_eq!(parse("first 1, 2026-11-02").unwrap(), [0, 3]);
        assert_eq!(parse("2026-11").unwrap(), [2, 3], "a month by prefix");
        assert_eq!(parse("all").unwrap().len(), 4);
        assert!(parse("2026-11-02..2026-10-30").is_err());
        assert!(parse("2027").is_err());
        assert!(parse("").is_err());
        assert_eq!(
            suggest("2026-10-31..11-0", &keys, 5),
            ["2026-11-01", "2026-11-02"]
        );
    }
}
