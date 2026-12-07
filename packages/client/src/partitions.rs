//! Expanding `assetPartitionStatuses` into one status per partition key.
//!
//! Dagster returns three shapes: explicit key lists (static and dynamic
//! partitions), key ranges (time windows), and per-primary-range secondary
//! statuses (two-dimensional partitions). The keys themselves come from
//! `partitionKeysByDimension`. Multi-partition keys are joined with `|` in
//! dimension-name order, matching Dagster's `MultiPartitionKey`.

use std::collections::BTreeMap;

use bdag_client_models::{PartitionState, PartitionStatus};
use serde_json::Value;

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map_or_default(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
}

fn range_state(status: &Value) -> PartitionState {
    match status.as_str() {
        Some("MATERIALIZED") => PartitionState::Materialized,
        Some("FAILED") => PartitionState::Failed,
        Some("MATERIALIZING") => PartitionState::Materializing,
        _ => PartitionState::Missing,
    }
}

/// Resolve a one-dimensional status object over `keys`.
fn one_dimension(keys: &[String], statuses: &Value) -> BTreeMap<String, PartitionState> {
    let mut out: BTreeMap<String, PartitionState> = keys
        .iter()
        .map(|k| (k.clone(), PartitionState::Missing))
        .collect();
    match statuses["__typename"].as_str() {
        Some("DefaultPartitionStatuses") => {
            for (field, state) in [
                ("materializedPartitions", PartitionState::Materialized),
                ("failedPartitions", PartitionState::Failed),
                ("materializingPartitions", PartitionState::Materializing),
                ("unmaterializedPartitions", PartitionState::Missing),
            ] {
                for key in strings(&statuses[field]) {
                    out.insert(key, state);
                }
            }
        }
        Some("TimePartitionStatuses") => {
            let index: BTreeMap<&str, usize> = keys
                .iter()
                .enumerate()
                .map(|(i, k)| (k.as_str(), i))
                .collect();
            for range in statuses["ranges"].as_array().into_iter().flatten() {
                let (Some(start), Some(end)) = (
                    range["startKey"].as_str().and_then(|k| index.get(k)),
                    range["endKey"].as_str().and_then(|k| index.get(k)),
                ) else {
                    continue;
                };
                let state = range_state(&range["status"]);
                for key in keys.iter().take(*end + 1).skip(*start) {
                    out.insert(key.clone(), state);
                }
            }
        }
        _ => {}
    }
    out
}

/// Every partition key with its status, in key order.
///
/// `dimensions` is `partitionKeysByDimension`; `statuses` is
/// `assetPartitionStatuses`.
#[must_use]
pub fn resolve_partition_statuses(dimensions: &Value, statuses: &Value) -> Vec<PartitionStatus> {
    let dims: Vec<(String, Vec<String>)> = dimensions
        .as_array()
        .map_or_default(|dims| {
            dims.iter()
                .map(|d| {
                    (
                        d["name"].as_str().unwrap_or_default().to_owned(),
                        strings(&d["partitionKeys"]),
                    )
                })
                .collect()
        });

    if statuses["__typename"] == "MultiPartitionStatuses" && dims.len() == 2 {
        let primary_name = statuses["primaryDimensionName"].as_str().unwrap_or_default();
        let (primary, secondary) = if dims[1].0 == primary_name {
            (&dims[1], &dims[0])
        } else {
            (&dims[0], &dims[1])
        };
        let primary_first_in_key = primary.0 <= secondary.0;
        let join = |p: &str, s: &str| {
            if primary_first_in_key {
                format!("{p}|{s}")
            } else {
                format!("{s}|{p}")
            }
        };
        let mut grid: BTreeMap<(usize, usize), PartitionState> = BTreeMap::new();
        let primary_index: BTreeMap<&str, usize> = primary
            .1
            .iter()
            .enumerate()
            .map(|(i, k)| (k.as_str(), i))
            .collect();
        for range in statuses["ranges"].as_array().into_iter().flatten() {
            let (Some(start), Some(end)) = (
                range["primaryDimStartKey"]
                    .as_str()
                    .and_then(|k| primary_index.get(k)),
                range["primaryDimEndKey"]
                    .as_str()
                    .and_then(|k| primary_index.get(k)),
            ) else {
                continue;
            };
            let secondary_states = one_dimension(&secondary.1, &range["secondaryDim"]);
            for p in *start..=*end {
                for (s, key) in secondary.1.iter().enumerate() {
                    if let Some(state) = secondary_states.get(key)
                        && *state != PartitionState::Missing
                    {
                        grid.insert((p, s), *state);
                    }
                }
            }
        }
        let mut out = Vec::with_capacity(primary.1.len() * secondary.1.len());
        for (p, pk) in primary.1.iter().enumerate() {
            for (s, sk) in secondary.1.iter().enumerate() {
                out.push(PartitionStatus {
                    key: join(pk, sk),
                    state: grid
                        .get(&(p, s))
                        .copied()
                        .unwrap_or(PartitionState::Missing),
                });
            }
        }
        return out;
    }

    let keys: Vec<String> = dims.first().map_or_else(|| {
        // No dimension info: fall back to whatever keys the status lists.
        let mut all: Vec<String> = [
            "materializedPartitions",
            "failedPartitions",
            "materializingPartitions",
            "unmaterializedPartitions",
        ]
        .iter()
        .flat_map(|f| strings(&statuses[*f]))
        .collect();
        all.sort();
        all.dedup();
        all
    }, |d| d.1.clone());
    let states = one_dimension(&keys, statuses);
    keys.into_iter()
        .map(|key| PartitionStatus {
            state: states
                .get(&key)
                .copied()
                .unwrap_or(PartitionState::Missing),
            key,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn states(out: &[PartitionStatus]) -> Vec<(&str, PartitionState)> {
        out.iter().map(|p| (p.key.as_str(), p.state)).collect()
    }

    #[test]
    fn default_statuses() {
        let out = resolve_partition_statuses(
            &json!([{"name": "region", "partitionKeys": ["eu", "us", "apac"]}]),
            &json!({"__typename": "DefaultPartitionStatuses",
                    "materializedPartitions": ["eu"], "failedPartitions": ["apac"],
                    "unmaterializedPartitions": ["us"], "materializingPartitions": []}),
        );
        assert_eq!(
            states(&out),
            vec![
                ("eu", PartitionState::Materialized),
                ("us", PartitionState::Missing),
                ("apac", PartitionState::Failed),
            ]
        );
    }

    #[test]
    fn time_ranges() {
        let out = resolve_partition_statuses(
            &json!([{"name": "day", "partitionKeys": ["d1", "d2", "d3", "d4"]}]),
            &json!({"__typename": "TimePartitionStatuses", "ranges": [
                {"startKey": "d1", "endKey": "d2", "status": "MATERIALIZED"},
                {"startKey": "d4", "endKey": "d4", "status": "FAILED"}]}),
        );
        assert_eq!(
            states(&out),
            vec![
                ("d1", PartitionState::Materialized),
                ("d2", PartitionState::Materialized),
                ("d3", PartitionState::Missing),
                ("d4", PartitionState::Failed),
            ]
        );
    }

    #[test]
    fn multi_partitions_join_in_name_order() {
        let out = resolve_partition_statuses(
            &json!([
                {"name": "region", "partitionKeys": ["eu", "us"]},
                {"name": "date", "partitionKeys": ["d1", "d2"]}
            ]),
            &json!({"__typename": "MultiPartitionStatuses", "primaryDimensionName": "date",
                "ranges": [{"primaryDimStartKey": "d2", "primaryDimEndKey": "d2",
                    "secondaryDim": {"__typename": "DefaultPartitionStatuses",
                        "materializedPartitions": ["us"], "failedPartitions": ["eu"],
                        "unmaterializedPartitions": [], "materializingPartitions": []}}]}),
        );
        assert_eq!(
            states(&out),
            vec![
                ("d1|eu", PartitionState::Missing),
                ("d1|us", PartitionState::Missing),
                ("d2|eu", PartitionState::Failed),
                ("d2|us", PartitionState::Materialized),
            ]
        );
    }
}
