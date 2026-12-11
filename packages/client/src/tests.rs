use std::sync::Arc;

use serde_json::json;

use crate::testing::{Canned, operation_name};
use crate::{Client, ClientError, PartitionSelection, RunsFilter};
use bdag_client_models::{AssetKey, AssetNode, InstigationStatus, RunStatus};

fn node(key: &str, location: &str, jobs: &[&str]) -> AssetNode {
    serde_json::from_value(json!({
        "id": key,
        "assetKey": {"path": key.split('/').collect::<Vec<_>>()},
        "groupName": "g",
        "jobNames": jobs,
        "repository": {"name": "__repository__", "location": {"name": location}},
    }))
    .unwrap()
}

#[test]
fn operation_names() {
    assert_eq!(operation_name("query Version { version }"), "Version");
    assert_eq!(
        operation_name("\nmutation LaunchRun($p: X) {}"),
        "LaunchRun"
    );
}

#[tokio::test]
async fn runs_decode_and_send_filter() {
    let canned = Canned::new().with(
        "Runs",
        json!({"runsOrError": {"__typename": "Runs", "results": [{
            "runId": "r1", "status": "STARTED", "jobName": "j", "creationTime": 1.0,
            "tags": [], "canTerminate": true
        }]}}),
    );
    let client = Client::new(Arc::new(canned.clone()));
    let filter = RunsFilter {
        statuses: vec![RunStatus::Started],
        ..RunsFilter::default()
    };
    let runs = client.runs(&filter, None, 10).await.unwrap();
    assert_eq!(runs[0].run_id, "r1");
    let (_, vars) = &canned.requests()[0];
    assert_eq!(vars["filter"]["statuses"], json!(["STARTED"]));
}

#[tokio::test]
async fn python_errors_surface_with_causes() {
    let canned = Canned::new().with(
        "Run",
        json!({"runOrError": {"__typename": "PythonError", "message": "boom",
            "stack": [], "errorChain": [{"isExplicitLink": true,
                "error": {"message": "root cause", "stack": []}}]}}),
    );
    let err = Client::new(Arc::new(canned))
        .run_detail("x")
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ClientError::Python(m) if m.contains("root cause")),
        "{err}"
    );
}

#[tokio::test]
async fn not_found_maps() {
    let canned = Canned::new().with(
        "Run",
        json!({"runOrError": {"__typename": "RunNotFoundError", "message": "Run x not found"}}),
    );
    let err = Client::new(Arc::new(canned))
        .run_detail("x")
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::NotFound(_)));
}

#[tokio::test]
async fn materialize_uses_shared_asset_job_and_partition_tag() {
    let canned = Canned::new().with(
        "LaunchRun",
        json!({"launchRun": {"__typename": "LaunchRunSuccess", "run": {"runId": "new"}}}),
    );
    let client = Client::new(Arc::new(canned.clone()));
    let assets = [
        node("a/x", "loc", &["__ASSET_JOB_1", "__ASSET_JOB_0"]),
        node("a/y", "loc", &["__ASSET_JOB_0"]),
    ];
    let id = client
        .materialize(&assets, Some("AR"), &[], None)
        .await
        .unwrap();
    assert_eq!(id, "new");
    let (_, vars) = &canned.requests()[0];
    assert_eq!(vars["params"]["selector"]["jobName"], "__ASSET_JOB_0");
    assert_eq!(
        vars["params"]["executionMetadata"]["tags"][0]["value"],
        "AR"
    );
}

#[tokio::test]
async fn materialize_refuses_mixed_locations() {
    let client = Client::new(Arc::new(Canned::new()));
    let assets = [
        node("a/x", "one", &["__ASSET_JOB"]),
        node("a/y", "two", &["__ASSET_JOB"]),
    ];
    let err = client
        .materialize(&assets, None, &[], None)
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::Refused { .. }));
}

#[tokio::test]
async fn launch_refusal_carries_message() {
    let canned = Canned::new().with(
        "LaunchBackfill",
        json!({"launchPartitionBackfill": {"__typename": "PartitionKeysNotFoundError",
            "message": "Partition keys XX not found"}}),
    );
    let err = Client::new(Arc::new(canned))
        .launch_backfill(
            &[AssetKey::parse("a/x")],
            &PartitionSelection::Keys(vec!["XX".into()]),
            None,
            &[],
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("XX not found"), "{err}");
}

#[tokio::test]
async fn instigators_flatten_repositories() {
    let canned = Canned::new().with(
        "Instigators",
        json!({"repositoriesOrError": {"__typename": "RepositoryConnection", "nodes": [{
            "name": "__repository__", "location": {"name": "analytics"},
            "sensors": [{"name": "s", "sensorType": "STANDARD", "minIntervalSeconds": 30,
                "description": "", "targets": [{"pipelineName": "job"}],
                "nextTick": {"timestamp": 5.0},
                "sensorState": {"id": "i", "selectorId": "sel", "status": "RUNNING",
                    "typeSpecificData": {"lastCursor": "c"}, "ticks": [
                        {"tickId": "1", "status": "SKIPPED", "timestamp": 1.0,
                         "runIds": [], "skipReason": "nothing new",
                         "requestedAssetMaterializationCount": 0}]}}],
            "schedules": [{"name": "daily", "cronSchedule": "0 0 * * *",
                "executionTimezone": "UTC", "pipelineName": "job", "description": null,
                "scheduleState": {"id": "j", "selectorId": "sel2", "status": "STOPPED",
                    "typeSpecificData": {}, "ticks": []},
                "futureTicks": {"results": [{"timestamp": 9.0}]}}]
        }]}}),
    );
    let all = Client::new(Arc::new(canned)).instigators(5).await.unwrap();
    assert_eq!(all.len(), 2);
    let sensor = all.iter().find(|i| i.name == "s").unwrap();
    assert_eq!(sensor.status, InstigationStatus::Running);
    assert_eq!(sensor.cursor.as_deref(), Some("c"));
    assert_eq!(
        sensor.last_tick().unwrap().skip_reason.as_deref(),
        Some("nothing new")
    );
    let schedule = all.iter().find(|i| i.name == "daily").unwrap();
    assert_eq!(schedule.next_tick, Some(9.0));
}

#[tokio::test]
async fn logs_tolerate_unknown_event_shapes() {
    let canned = Canned::new().with(
        "RunLogs",
        json!({"logsForRun": {"__typename": "EventConnection", "cursor": "c2", "hasMore": false,
        "events": [
            {"__typename": "ExecutionStepFailureEvent", "message": "failed",
             "timestamp": "1700000000000", "level": "ERROR", "stepKey": "s",
             "error": {"message": "KeyError", "stack": ["  line 1\n"], "errorChain": []}},
            {"__typename": "SomeFutureEvent"}
        ]}}),
    );
    let page = Client::new(Arc::new(canned))
        .run_logs("r", None, 100)
        .await
        .unwrap();
    assert_eq!(page.events.len(), 2);
    assert!(page.events[0].is_failure());
    assert_eq!(page.cursor, "c2");
}

#[tokio::test]
async fn health_follows_network_failures_and_recovers() {
    use crate::testing::Canned;
    let canned = Canned::new();
    let client = Client::new(std::sync::Arc::new(canned.clone()));
    assert_eq!(client.health(), crate::Health::default());
    canned.set(
        "Version",
        Err(ClientError::Network("connection refused".into())),
    );
    assert!(client.version().await.is_err());
    assert!(client.version().await.is_err());
    let health = client.health();
    assert!(health.down_since.is_some());
    assert_eq!(health.failures, 2);
    assert_eq!(health.error, "connection refused");
    // Any answer, even a GraphQL error, means the server is reachable.
    canned.set("Version", Err(ClientError::GraphQl("boom".into())));
    assert!(client.version().await.is_err());
    assert_eq!(client.health(), crate::Health::default());
}

#[tokio::test]
async fn latest_info_carries_health_and_detail_carries_checks() {
    let canned = Canned::new()
        .with(
            "AssetsLatest",
            json!({
                "assetsLatestInfo": [
                    {"assetKey": {"path": ["silver", "sales", "orders"]}, "unstartedRunIds": [], "inProgressRunIds": []},
                    {"assetKey": {"path": ["gold", "revenue"]}, "unstartedRunIds": [], "inProgressRunIds": []}
                ],
                "assetsOrError": {"__typename": "AssetConnection", "nodes": [
                    {"key": {"path": ["silver", "sales", "orders"]}, "assetHealth": {
                        "assetHealth": "DEGRADED", "materializationStatus": "HEALTHY",
                        "assetChecksStatus": "DEGRADED", "freshnessStatus": "NOT_APPLICABLE",
                        "assetChecksStatusMetadata": {"__typename": "AssetHealthCheckDegradedMeta",
                            "numFailedChecks": 1, "numWarningChecks": 1, "totalNumChecks": 4}
                    }},
                    {"key": {"path": ["gold", "revenue"]}, "assetHealth": null}
                ]}
            }),
        )
        .with(
            "AssetDetail",
            json!({"assetNodeOrError": {
                "__typename": "AssetNode",
                "partitionStats": null,
                "staleStatus": "STALE",
                "staleCauses": [{"category": "CODE", "reason": "has a new code version", "dependency": null}],
                "freshnessInfo": {"currentMinutesLate": 90.0},
                "freshnessPolicy": null,
                "internalFreshnessPolicy": {"__typename": "TimeWindowFreshnessPolicy", "failWindowSeconds": 7200, "warnWindowSeconds": null},
                "assetChecksOrError": {"__typename": "AssetChecks", "checks": [
                    {"name": "not_empty", "description": null, "blocking": true,
                     "executionForLatestMaterialization": {"runId": "r1", "status": "FAILED", "timestamp": 1.0,
                        "evaluation": {"severity": "WARN", "description": "0 rows"}}}
                ]},
                "assetMaterializations": [],
                "assetObservations": []
            }}),
        );
    let client = Client::new(Arc::new(canned));
    let keys = [
        AssetKey::parse("silver/sales/orders"),
        AssetKey::parse("gold/revenue"),
    ];
    let latest = client.assets_latest(&keys).await.unwrap();
    let health = latest[0].health.as_ref().unwrap();
    assert_eq!(health.problems(), vec!["checks 2/4 failing".to_owned()]);
    assert_eq!(
        latest[0].live().health,
        crate::models::HealthStatus::Degraded
    );
    assert!(latest[1].health.is_none());

    let detail = client.asset_detail(&keys[0], 5).await.unwrap();
    assert_eq!(detail.stale, Some(crate::models::StaleStatus::Stale));
    assert_eq!(detail.stale_causes[0].reason, "has a new code version");
    assert_eq!(detail.freshness.policy.as_deref(), Some("within 2h 00m"));
    assert_eq!(detail.freshness.minutes_late, Some(90.0));
    assert!(
        detail.checks[0]
            .execution_for_latest_materialization
            .as_ref()
            .unwrap()
            .is_warning()
    );
}

#[tokio::test]
async fn partition_spaces_decode_and_backfills_send_ranges() {
    use crate::{BackfillPartitions, BackfillRequest};
    use bdag_client_models::partition_pick::{BackfillPolicy, PartitionKind};
    let canned = Canned::new()
        .with(
            "PartitionSpaces",
            json!({"assetNodes": [
                {
                    "assetKey": {"path": ["gold", "revenue"]},
                    "isPartitioned": true,
                    "partitionDefinition": {
                        "type": "MULTIPARTITIONED",
                        "description": "Multi",
                        "dimensionTypes": [
                            {"name": "date", "type": "TIME_WINDOW", "dynamicPartitionsDefinitionName": null},
                            {"name": "region", "type": "DYNAMIC", "dynamicPartitionsDefinitionName": "regions"}
                        ]
                    },
                    "backfillPolicy": {"policyType": "MULTI_RUN", "maxPartitionsPerRun": 5},
                    "partitionKeysByDimension": [
                        {"name": "date", "partitionKeys": ["2026-11-01", "2026-11-02"]},
                        {"name": "region", "partitionKeys": ["eu", "us"]}
                    ],
                    "assetPartitionStatuses": {
                        "__typename": "MultiPartitionStatuses",
                        "primaryDimensionName": "region",
                        "ranges": []
                    }
                },
                {"assetKey": {"path": ["dims", "calendar"]}, "isPartitioned": false}
            ]}),
        )
        .with(
            "LaunchBackfill",
            json!({"launchPartitionBackfill": {"__typename": "LaunchBackfillSuccess", "backfillId": "b1"}}),
        );
    let client = Client::new(Arc::new(canned.clone()));
    let spaces = client
        .partition_spaces(&[
            AssetKey::parse("gold/revenue"),
            AssetKey::parse("dims/calendar"),
        ])
        .await
        .unwrap();
    assert_eq!(spaces.len(), 1, "unpartitioned assets have no space");
    let space = &spaces[0];
    assert_eq!(space.kind, PartitionKind::Multi);
    assert_eq!(
        space.dimensions[0].name, "region",
        "the primary dimension first"
    );
    assert_eq!(space.dimensions[0].dynamic_set.as_deref(), Some("regions"));
    assert_eq!(space.partitions.len(), 4);
    assert_eq!(space.policy, Some(BackfillPolicy::MultiRun(Some(5))));

    let id = client
        .launch_asset_backfill(&BackfillRequest {
            assets: vec![AssetKey::parse("silver/sales/orders")],
            partitions: BackfillPartitions::Ranges(vec![
                (
                    AssetKey::parse("silver/sales/orders"),
                    Some(vec![("2026-11-01".to_owned(), "2026-11-07".to_owned())]),
                ),
                (AssetKey::parse("dims/calendar"), None),
            ]),
            title: Some("November".to_owned()),
            tags: vec![("team".to_owned(), "data".to_owned())],
            run_config: None,
        })
        .await
        .unwrap();
    assert_eq!(id, "b1");
    let (_, vars) = canned
        .requests()
        .into_iter()
        .find(|(op, _)| op == "LaunchBackfill")
        .unwrap();
    let params = &vars["params"];
    assert_eq!(
        params["partitionsByAssets"][0]["partitions"]["ranges"][0],
        json!({"start": "2026-11-01", "end": "2026-11-07"})
    );
    assert_eq!(params["partitionsByAssets"][1]["partitions"], json!(null));
    assert_eq!(params["title"], "November");
    assert_eq!(params["tags"][0]["key"], "team");
}

#[test]
fn materializations_split_by_location_and_job() {
    let mut a = node("a/x", "one", &["__ASSET_JOB"]);
    let b = node("b/x", "one", &["__ASSET_JOB"]);
    let c = node("c/x", "two", &["__ASSET_JOB_0"]);
    a.job_names.push("__ASSET_JOB_1".to_owned());
    let d = node("d/x", "one", &["__ASSET_JOB_1"]);
    let groups = crate::asset_job_groups(&[a, b, c, d]).unwrap();
    let summary: Vec<(String, String, usize)> = groups
        .iter()
        .map(|(addr, job, nodes)| (addr.location.clone(), job.clone(), nodes.len()))
        .collect();
    assert_eq!(
        summary,
        [
            ("one".to_owned(), "__ASSET_JOB".to_owned(), 2),
            ("one".to_owned(), "__ASSET_JOB_1".to_owned(), 1),
            ("two".to_owned(), "__ASSET_JOB_0".to_owned(), 1),
        ]
    );
    let orphan = node("e/x", "one", &["my_job"]);
    assert!(crate::asset_job_groups(&[orphan]).is_err());
}

#[tokio::test]
async fn reads_retry_gateway_hiccups_and_writes_never_do() {
    let canned = Canned::new();
    let gateway = || ClientError::Http {
        status: 504,
        body: "gateway timeout: Dagster took too long to answer".to_owned(),
    };
    // Two 504s, then an answer: the read succeeds.
    canned.set("Version", Err(gateway()));
    let client = Client::new(Arc::new(canned.clone()));
    let pending = tokio::spawn({
        let client = client.clone();
        async move { client.version().await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    canned.set("Version", Ok(json!({"version": "1.9.0"})));
    assert_eq!(pending.await.unwrap().unwrap(), "1.9.0");
    // A write fails at once, sent once.
    canned.set("LaunchRun", Err(gateway()));
    let before = canned.requests().len();
    let err = client
        .raw(
            "mutation LaunchRun { launchRun(executionParams: {}) { __typename } }",
            json!({}),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("gateway timeout"), "{err}");
    assert_eq!(canned.requests().len(), before + 1, "no retry for writes");
}

#[test]
fn http_errors_read_well() {
    let html = "<html>\r\n<head><title>504 Gateway Time-out</title></head>\r\n<body>…";
    assert_eq!(
        crate::http_body_summary(504, html),
        "gateway timeout: Dagster took too long to answer"
    );
    assert_eq!(
        crate::http_body_summary(418, "<html><title>I'm a teapot</title></html>"),
        "I'm a teapot"
    );
    assert_eq!(
        crate::http_body_summary(500, "  boom\n  again "),
        "boom again"
    );
}

#[tokio::test]
async fn asset_runs_read_the_runs_its_events_name_newest_first() {
    let canned = Canned::new()
        .with(
            "AssetEvents",
            json!({"assetsOrError": {"__typename": "AssetConnection", "nodes": [{
                "key": {"path": ["gold", "revenue"]},
                "assetEventHistory": {"results": [
                    {"__typename": "MaterializationEvent", "timestamp": "2000", "runId": "r2",
                     "partition": null, "metadataEntries": []},
                    {"__typename": "FailedToMaterializeEvent", "timestamp": "1000", "runId": "r1",
                     "partition": null, "metadataEntries": []},
                    {"__typename": "MaterializationEvent", "timestamp": "500", "runId": "r2",
                     "partition": null, "metadataEntries": []}
                ]}
            }]}}),
        )
        .with(
            "Runs",
            json!({"runsOrError": {"__typename": "Runs", "results": [
                {"runId": "r1", "status": "FAILURE", "jobName": "j", "creationTime": 1.0,
                 "tags": [], "canTerminate": false},
                {"runId": "r3", "status": "STARTED", "jobName": "j", "creationTime": 3.0,
                 "tags": [], "canTerminate": true},
                {"runId": "r2", "status": "SUCCESS", "jobName": "j", "creationTime": 2.0,
                 "tags": [], "canTerminate": false}
            ]}}),
        );
    let client = Client::new(Arc::new(canned.clone()));
    let runs = client
        .asset_runs(
            &AssetKey::parse("gold/revenue"),
            &["r3".to_owned()],
            &RunsFilter::default(),
            50,
        )
        .await
        .unwrap();
    let ids: Vec<&str> = runs.iter().map(|r| r.run_id.as_str()).collect();
    assert_eq!(ids, ["r3", "r2", "r1"], "newest first");
    let (_, vars) = canned
        .requests()
        .into_iter()
        .find(|(op, _)| op == "Runs")
        .unwrap();
    assert_eq!(
        vars["filter"]["runIds"],
        json!(["r3", "r2", "r1"]),
        "each once, active first"
    );
}

#[tokio::test]
async fn asset_runs_include_a_known_run_that_left_no_asset_event() {
    // The latest run failed before the asset's step ran: no events name it.
    let canned = Canned::new()
        .with(
            "AssetEvents",
            json!({"assetsOrError": {"__typename": "AssetConnection", "nodes": [{
                "key": {"path": ["silver", "sales", "orders"]},
                "assetEventHistory": {"results": []}
            }]}}),
        )
        .with(
            "Runs",
            json!({"runsOrError": {"__typename": "Runs", "results": [
                {"runId": "f1", "status": "FAILURE", "jobName": "j", "creationTime": 1.0,
                 "tags": [], "canTerminate": false}
            ]}}),
        );
    let client = Client::new(Arc::new(canned.clone()));
    let runs = client
        .asset_runs(
            &AssetKey::parse("silver/sales/orders"),
            &["f1".to_owned()],
            &RunsFilter {
                statuses: vec![RunStatus::Failure],
                ..RunsFilter::default()
            },
            50,
        )
        .await
        .unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].run_id, "f1");
    let (_, vars) = canned
        .requests()
        .into_iter()
        .find(|(op, _)| op == "Runs")
        .unwrap();
    assert_eq!(vars["filter"]["runIds"], json!(["f1"]));
    assert_eq!(
        vars["filter"]["statuses"],
        json!(["FAILURE"]),
        "the caller's filter narrows the ids"
    );
}
