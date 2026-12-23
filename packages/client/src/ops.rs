//! GraphQL operation documents.
//!
//! Each constant is one operation; [`document`] appends the fragments it uses
//! (transitively) from `graphql/fragments.graphql`. A test validates every
//! assembled document against the pinned `graphql/schema.graphql`.

/// Shared fragments.
pub const FRAGMENTS: &str = include_str!("../graphql/fragments.graphql");

/// The server version.
pub const VERSION: &str = "query Version { version }";

/// Code locations and their load state.
pub const LOCATIONS: &str = r"
query Locations {
  workspaceOrError {
    __typename
    ... on Workspace {
      locationEntries {
        name
        loadStatus
        updatedTimestamp
        versionKey
        locationOrLoadError {
          __typename
          ... on RepositoryLocation {
            repositories {
              name
            }
            dagsterLibraryVersions {
              name
              version
            }
          }
          ... on PythonError {
            ...PythonErrorFields
          }
        }
      }
    }
    ... on PythonError {
      ...PythonErrorFields
    }
  }
}
";

/// Every asset definition.
pub const ASSET_GRAPH: &str = r"
query AssetGraph {
  assetNodes {
    ...AssetNodeFields
  }
}
";

/// Every asset's table name and column schema (definition metadata), for
/// `table_name:`, `column:` and `column_tag:` selections.
pub const ASSET_SCHEMAS: &str = r"
query AssetSchemas {
  assetNodes {
    assetKey {
      path
    }
    metadataEntries {
      __typename
      label
      ... on TextMetadataEntry {
        text
      }
      ... on TableSchemaMetadataEntry {
        schema {
          columns {
            name
            tags {
              key
              value
            }
          }
        }
      }
    }
  }
}
";

/// Latest status for some assets.
pub const ASSETS_LATEST: &str = r"
query AssetsLatest($keys: [AssetKeyInput!]!) {
  assetsLatestInfo(assetKeys: $keys) {
    assetKey {
      path
    }
    latestMaterialization {
      timestamp
      runId
      partition
    }
    unstartedRunIds
    inProgressRunIds
    latestRun {
      id
      status
    }
  }
  assetsOrError(assetKeys: $keys) {
    __typename
    ... on AssetConnection {
      nodes {
        key {
          path
        }
        assetHealth {
          assetHealth
          materializationStatus
          assetChecksStatus
          freshnessStatus
          assetChecksStatusMetadata {
            __typename
            ... on AssetHealthCheckDegradedMeta {
              numFailedChecks
              numWarningChecks
              totalNumChecks
            }
            ... on AssetHealthCheckWarningMeta {
              numWarningChecks
              totalNumChecks
            }
            ... on AssetHealthCheckUnknownMeta {
              numNotExecutedChecks
              totalNumChecks
            }
          }
        }
      }
    }
  }
}
";

/// One asset's partition stats and recent events.
pub const ASSET_DETAIL: &str = r"
query AssetDetail($key: AssetKeyInput!, $limit: Int!) {
  assetNodeOrError(assetKey: $key) {
    __typename
    ... on AssetNode {
      partitionStats {
        numMaterialized
        numPartitions
        numFailed
        numMaterializing
      }
      staleStatus
      staleCauses {
        category
        reason
        dependency {
          path
        }
      }
      freshnessInfo {
        currentMinutesLate
      }
      freshnessPolicy {
        maximumLagMinutes
        cronSchedule
        cronScheduleTimezone
      }
      internalFreshnessPolicy {
        __typename
        ... on TimeWindowFreshnessPolicy {
          failWindowSeconds
          warnWindowSeconds
        }
        ... on CronFreshnessPolicy {
          deadlineCron
          lowerBoundDeltaSeconds
          timezone
        }
      }
      assetChecksOrError {
        __typename
        ... on AssetChecks {
          checks {
            name
            description
            blocking
            executionForLatestMaterialization {
              runId
              status
              timestamp
              evaluation {
                severity
                description
              }
            }
          }
        }
      }
      assetMaterializations(limit: $limit) {
        __typename
        timestamp
        runId
        partition
        stepKey
        description
        metadataEntries {
          ...MetadataEntryFields
        }
      }
      assetObservations(limit: $limit) {
        __typename
        timestamp
        runId
        partition
        stepKey
        description
        metadataEntries {
          ...MetadataEntryFields
        }
      }
    }
    ... on AssetNotFoundError {
      message
    }
  }
}
";

/// The latest execution of one asset check (when none targeted the latest
/// materialization).
pub const ASSET_CHECK_LATEST: &str = r"
query AssetCheckLatest($key: AssetKeyInput!, $name: String!) {
  assetCheckExecutions(assetKey: $key, checkName: $name, limit: 1) {
    runId
    status
    timestamp
    evaluation {
      severity
      description
    }
  }
}
";

/// One asset's partition keys and statuses.
pub const ASSET_PARTITIONS: &str = r"
query AssetPartitions($key: AssetKeyInput!) {
  assetNodeOrError(assetKey: $key) {
    __typename
    ... on AssetNode {
      partitionKeysByDimension {
        name
        partitionKeys
      }
      assetPartitionStatuses {
        __typename
        ... on DefaultPartitionStatuses {
          materializedPartitions
          failedPartitions
          unmaterializedPartitions
          materializingPartitions
        }
        ... on TimePartitionStatuses {
          ranges {
            startKey
            endKey
            status
          }
        }
        ... on MultiPartitionStatuses {
          primaryDimensionName
          ranges {
            primaryDimStartKey
            primaryDimEndKey
            secondaryDim {
              __typename
              ... on DefaultPartitionStatuses {
                materializedPartitions
                failedPartitions
                unmaterializedPartitions
                materializingPartitions
              }
              ... on TimePartitionStatuses {
                ranges {
                  startKey
                  endKey
                  status
                }
              }
            }
          }
        }
      }
    }
    ... on AssetNotFoundError {
      message
    }
  }
}
";

/// Partition schemes, keys, statuses and backfill policies of several
/// assets (the launch dialog).
pub const PARTITION_SPACES: &str = r"
query PartitionSpaces($keys: [AssetKeyInput!]) {
  assetNodes(assetKeys: $keys) {
    assetKey {
      path
    }
    isPartitioned
    partitionDefinition {
      type
      description
      dimensionTypes {
        name
        type
        dynamicPartitionsDefinitionName
      }
    }
    backfillPolicy {
      policyType
      maxPartitionsPerRun
    }
    partitionKeysByDimension {
      name
      partitionKeys
    }
    assetPartitionStatuses {
      __typename
      ... on DefaultPartitionStatuses {
        materializedPartitions
        failedPartitions
        unmaterializedPartitions
        materializingPartitions
      }
      ... on TimePartitionStatuses {
        ranges {
          startKey
          endKey
          status
        }
      }
      ... on MultiPartitionStatuses {
        primaryDimensionName
        ranges {
          primaryDimStartKey
          primaryDimEndKey
          secondaryDim {
            __typename
            ... on DefaultPartitionStatuses {
              materializedPartitions
              failedPartitions
              unmaterializedPartitions
              materializingPartitions
            }
            ... on TimePartitionStatuses {
              ranges {
                startKey
                endKey
                status
              }
            }
          }
        }
      }
    }
  }
}
";

/// Partition counts of several assets.
pub const PARTITION_STATS: &str = r"
query PartitionStats($keys: [AssetKeyInput!]) {
  assetNodes(assetKeys: $keys) {
    assetKey {
      path
    }
    partitionStats {
      numMaterialized
      numPartitions
      numFailed
      numMaterializing
    }
  }
}
";

/// Materializations, failures and observations of several assets in a
/// time window.
pub const ASSET_EVENTS: &str = r"
query AssetEvents(
  $keys: [AssetKeyInput!]
  $after: String
  $before: String
  $limit: Int!
  $types: [AssetEventHistoryEventTypeSelector!]!
) {
  assetsOrError(assetKeys: $keys) {
    __typename
    ... on AssetConnection {
      nodes {
        key {
          path
        }
        assetEventHistory(
          afterTimestampMillis: $after
          beforeTimestampMillis: $before
          limit: $limit
          eventTypeSelectors: $types
        ) {
          results {
            __typename
            ... on MaterializationEvent {
              timestamp
              runId
              partition
              metadataEntries {
                ...MetadataEntryFields
              }
            }
            ... on FailedToMaterializeEvent {
              timestamp
              runId
              partition
            }
            ... on ObservationEvent {
              timestamp
              runId
              partition
              metadataEntries {
                ...MetadataEntryFields
              }
            }
          }
        }
      }
    }
    ... on PythonError {
      message
    }
  }
}
";

/// Add a key to a dynamic partitions set.
pub const ADD_DYNAMIC_PARTITION: &str = r"
mutation AddDynamicPartition(
  $partitionKey: String!
  $partitionsDefName: String!
  $repositorySelector: RepositorySelector!
) {
  addDynamicPartition(
    partitionKey: $partitionKey
    partitionsDefName: $partitionsDefName
    repositorySelector: $repositorySelector
  ) {
    __typename
    ... on AddDynamicPartitionSuccess {
      partitionKey
    }
    ... on Error {
      message
    }
  }
}
";

/// A page of runs.
pub const RUNS: &str = r"
query Runs($filter: RunsFilter, $cursor: String, $limit: Int!) {
  runsOrError(filter: $filter, cursor: $cursor, limit: $limit) {
    __typename
    ... on Runs {
      results {
        ...RunSummaryFields
      }
    }
    ... on InvalidPipelineRunsFilterError {
      message
    }
    ... on PythonError {
      ...PythonErrorFields
    }
  }
}
";

/// One run with step stats.
pub const RUN: &str = r"
query Run($runId: ID!) {
  runOrError(runId: $runId) {
    __typename
    ... on Run {
      ...RunSummaryFields
      runConfigYaml
      stepStats {
        stepKey
        status
        startTime
        endTime
        attempts {
          startTime
        }
      }
    }
    ... on RunNotFoundError {
      message
    }
    ... on PythonError {
      ...PythonErrorFields
    }
  }
}
";

/// A page of a run's event log.
pub const RUN_LOGS: &str = r"
query RunLogs($runId: ID!, $cursor: String, $limit: Int!) {
  logsForRun(runId: $runId, afterCursor: $cursor, limit: $limit) {
    __typename
    ... on EventConnection {
      cursor
      hasMore
      events {
        ...RunEventFields
      }
    }
    ... on RunNotFoundError {
      message
    }
    ... on PythonError {
      ...PythonErrorFields
    }
  }
}
";

/// A run's events as they happen (WebSocket subscription), from `cursor`.
pub const SUBSCRIBE_RUN_LOGS: &str = r"
subscription RunLogsLive($runId: ID!, $cursor: String) {
  pipelineRunLogs(runId: $runId, cursor: $cursor) {
    __typename
    ... on PipelineRunLogsSubscriptionSuccess {
      cursor
      hasMorePastEvents
      messages {
        ...RunEventFields
      }
    }
    ... on PipelineRunLogsSubscriptionFailure {
      message
    }
  }
}
";

/// Code locations loading, reloading or failing (WebSocket subscription).
pub const SUBSCRIBE_LOCATIONS: &str = r"
subscription LocationsLive {
  locationStateChangeEvents {
    event {
      eventType
      locationName
      message
    }
  }
}
";

/// Captured stdout/stderr growing (WebSocket subscription). Only says that it
/// did: [`CAPTURED_LOGS`] has the text.
pub const SUBSCRIBE_CAPTURED_LOGS: &str = r"
subscription CapturedLogsLive($logKey: [String!]!) {
  capturedLogs(logKey: $logKey) {
    cursor
  }
}
";

/// Captured stdout/stderr for one compute-log file of a run.
pub const CAPTURED_LOGS: &str = r"
query CapturedLogs($runId: ID!, $fileKey: String!) {
  runOrError(runId: $runId) {
    __typename
    ... on Run {
      capturedLogs(fileKey: $fileKey) {
        stdout
        stderr
        cursor
      }
    }
    ... on RunNotFoundError {
      message
    }
    ... on PythonError {
      ...PythonErrorFields
    }
  }
}
";

/// Every sensor and schedule with recent ticks.
pub const INSTIGATORS: &str = r"
query Instigators($tickLimit: Int!) {
  repositoriesOrError {
    __typename
    ... on RepositoryConnection {
      nodes {
        name
        location {
          name
        }
        sensors {
          name
          sensorType
          minIntervalSeconds
          description
          targets {
            pipelineName
          }
          nextTick {
            timestamp
          }
          sensorState {
            ...InstigationStateFields
          }
        }
        schedules {
          name
          cronSchedule
          executionTimezone
          pipelineName
          description
          scheduleState {
            ...InstigationStateFields
          }
          futureTicks(limit: 5) {
            results {
              timestamp
            }
          }
        }
      }
    }
    ... on PythonError {
      ...PythonErrorFields
    }
  }
}
";

/// More ticks for one sensor or schedule.
pub const INSTIGATOR_TICKS: &str = r"
query InstigatorTicks($selector: InstigationSelector!, $tickLimit: Int!) {
  instigationStateOrError(instigationSelector: $selector) {
    __typename
    ... on InstigationState {
      ...InstigationStateFields
    }
    ... on InstigationStateNotFoundError {
      message
    }
    ... on PythonError {
      ...PythonErrorFields
    }
  }
}
";

/// A page of backfills.
pub const BACKFILLS: &str = r"
query Backfills($cursor: String, $limit: Int!) {
  partitionBackfillsOrError(cursor: $cursor, limit: $limit) {
    __typename
    ... on PartitionBackfills {
      results {
        ...BackfillFields
      }
    }
    ... on PythonError {
      ...PythonErrorFields
    }
  }
}
";

/// One backfill.
pub const BACKFILL: &str = r"
query Backfill($id: String!) {
  partitionBackfillOrError(backfillId: $id) {
    __typename
    ... on PartitionBackfill {
      ...BackfillFields
    }
    ... on BackfillNotFoundError {
      message
    }
    ... on PythonError {
      ...PythonErrorFields
    }
  }
}
";

/// Launch a run (asset materialization or job).
pub const LAUNCH_RUN: &str = r"
mutation LaunchRun($params: ExecutionParams!) {
  launchRun(executionParams: $params) {
    __typename
    ... on LaunchRunSuccess {
      run {
        runId
      }
    }
    ... on Error {
      message
    }
  }
}
";

/// Re-execute a run.
pub const REEXECUTE_RUN: &str = r"
mutation ReexecuteRun($params: ReexecutionParams!) {
  launchRunReexecution(reexecutionParams: $params) {
    __typename
    ... on LaunchRunSuccess {
      run {
        runId
      }
    }
    ... on Error {
      message
    }
  }
}
";

/// Terminate a run.
pub const TERMINATE_RUN: &str = r"
mutation TerminateRun($runId: String!, $policy: TerminateRunPolicy) {
  terminateRun(runId: $runId, terminatePolicy: $policy) {
    __typename
    ... on TerminateRunFailure {
      message
    }
    ... on Error {
      message
    }
  }
}
";

/// Launch a partition backfill.
pub const LAUNCH_BACKFILL: &str = r"
mutation LaunchBackfill($params: LaunchBackfillParams!) {
  launchPartitionBackfill(backfillParams: $params) {
    __typename
    ... on LaunchBackfillSuccess {
      backfillId
    }
    ... on Error {
      message
    }
  }
}
";

/// Re-execute a backfill's failed partitions.
pub const REEXECUTE_BACKFILL: &str = r"
mutation ReexecuteBackfill($params: ReexecutionParams!) {
  reexecutePartitionBackfill(reexecutionParams: $params) {
    __typename
    ... on LaunchBackfillSuccess {
      backfillId
    }
    ... on Error {
      message
    }
  }
}
";

/// Cancel a backfill.
pub const CANCEL_BACKFILL: &str = r"
mutation CancelBackfill($id: String!) {
  cancelPartitionBackfill(backfillId: $id) {
    __typename
    ... on Error {
      message
    }
  }
}
";

/// Start a sensor.
pub const START_SENSOR: &str = r"
mutation StartSensor($selector: SensorSelector!) {
  startSensor(sensorSelector: $selector) {
    __typename
    ... on Error {
      message
    }
  }
}
";

/// Every job, with its presets.
pub const JOBS: &str = r"
query Jobs {
  repositoriesOrError {
    __typename
    ... on RepositoryConnection {
      nodes {
        name
        location {
          name
        }
        jobs {
          name
          description
          isAssetJob
          presets {
            name
            runConfigYaml
          }
        }
      }
    }
    ... on PythonError {
      ...PythonErrorFields
    }
  }
}
";

/// An asset's recent automation condition evaluations.
pub const CONDITION_EVALUATIONS: &str = r"
query ConditionEvaluations($key: AssetKeyInput!, $limit: Int!) {
  assetConditionEvaluationRecordsOrError(assetKey: $key, limit: $limit) {
    __typename
    ... on AssetConditionEvaluationRecords {
      records {
        evaluationId
        timestamp
        numRequested
        runIds
        rootUniqueId
        evaluationNodes {
          uniqueId
          userLabel
          expandedLabel
          numTrue
          numCandidates
          isPartitioned
          childUniqueIds
        }
      }
    }
  }
}
";

/// The instance: daemons, the run queue, concurrency pools.
pub const INSTANCE: &str = r"
query Instance {
  instance {
    runQueuingSupported
    runQueueConfig {
      maxConcurrentRuns
      tagConcurrencyLimitsYaml
    }
    autoMaterializePaused
    supportsConcurrencyLimits
    concurrencyLimits {
      concurrencyKey
      slotCount
      limit
      activeSlotCount
      pendingStepCount
    }
    daemonHealth {
      allDaemonStatuses {
        daemonType
        required
        healthy
        lastHeartbeatTime
        lastHeartbeatErrors {
          message
        }
      }
    }
  }
  queued: runsOrError(filter: { statuses: [QUEUED] }) {
    __typename
    ... on Runs {
      count
    }
  }
  inProgress: runsOrError(filter: { statuses: [STARTING, STARTED, CANCELING] }) {
    __typename
    ... on Runs {
      count
    }
  }
}
";

/// Set (or clear) a sensor's cursor.
pub const SET_SENSOR_CURSOR: &str = r"
mutation SetSensorCursor($selector: SensorSelector!, $cursor: String) {
  setSensorCursor(sensorSelector: $selector, cursor: $cursor) {
    __typename
    ... on Error {
      message
    }
  }
}
";

/// Stop a sensor.
pub const STOP_SENSOR: &str = r"
mutation StopSensor($id: String!, $selectorId: String!) {
  stopSensor(id: $id, jobSelectorId: $selectorId) {
    __typename
    ... on Error {
      message
    }
  }
}
";

/// Start a schedule.
pub const START_SCHEDULE: &str = r"
mutation StartSchedule($selector: ScheduleSelector!) {
  startSchedule(scheduleSelector: $selector) {
    __typename
    ... on Error {
      message
    }
  }
}
";

/// Stop a schedule.
pub const STOP_SCHEDULE: &str = r"
mutation StopSchedule($id: String!, $selectorId: String!) {
  stopRunningSchedule(id: $id, scheduleSelectorId: $selectorId) {
    __typename
    ... on Error {
      message
    }
  }
}
";

/// Reload a code location.
pub const RELOAD_LOCATION: &str = r"
mutation ReloadLocation($name: String!) {
  reloadRepositoryLocation(repositoryLocationName: $name) {
    __typename
    ... on Error {
      message
    }
  }
}
";

/// Every operation, for validation.
pub const ALL: [&str; 38] = [
    ASSET_SCHEMAS,
    JOBS,
    CONDITION_EVALUATIONS,
    INSTANCE,
    SET_SENSOR_CURSOR,
    ASSET_CHECK_LATEST,
    SUBSCRIBE_RUN_LOGS,
    SUBSCRIBE_LOCATIONS,
    SUBSCRIBE_CAPTURED_LOGS,
    VERSION,
    LOCATIONS,
    ASSET_GRAPH,
    ASSETS_LATEST,
    ASSET_DETAIL,
    ASSET_PARTITIONS,
    PARTITION_SPACES,
    PARTITION_STATS,
    ASSET_EVENTS,
    ADD_DYNAMIC_PARTITION,
    RUNS,
    RUN,
    RUN_LOGS,
    CAPTURED_LOGS,
    INSTIGATORS,
    INSTIGATOR_TICKS,
    BACKFILLS,
    BACKFILL,
    LAUNCH_RUN,
    REEXECUTE_RUN,
    TERMINATE_RUN,
    LAUNCH_BACKFILL,
    REEXECUTE_BACKFILL,
    CANCEL_BACKFILL,
    START_SENSOR,
    STOP_SENSOR,
    START_SCHEDULE,
    STOP_SCHEDULE,
    RELOAD_LOCATION,
];

/// `fragment Name on …` blocks of [`FRAGMENTS`], by name.
fn fragments() -> Vec<(&'static str, &'static str)> {
    let mut out = Vec::new();
    let mut rest = FRAGMENTS;
    while let Some(start) = rest.find("fragment ") {
        let after = &rest[start..];
        let end = after.find("\n}").map_or(after.len(), |i| i + 2);
        let block = &after[..end];
        let name = block["fragment ".len()..]
            .split_whitespace()
            .next()
            .unwrap_or_default();
        out.push((name, block));
        rest = &after[end..];
    }
    out
}

fn spreads(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices("...").filter_map(|(i, _)| {
        let tail = &text[i + 3..];
        let name: &str = tail
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .next()
            .unwrap_or_default();
        (!name.is_empty() && name != "on").then_some(name)
    })
}

/// An operation plus every fragment it needs.
#[must_use]
pub fn document(operation: &str) -> String {
    let all = fragments();
    let mut needed: Vec<&str> = Vec::new();
    let mut queue: Vec<&str> = spreads(operation).collect();
    while let Some(name) = queue.pop() {
        if needed.contains(&name) {
            continue;
        }
        if let Some((_, block)) = all.iter().find(|(n, _)| *n == name) {
            needed.push(name);
            queue.extend(spreads(block));
        }
    }
    let mut doc = operation.trim().to_owned();
    for (name, block) in &all {
        if needed.contains(name) {
            doc.push_str("\n\n");
            doc.push_str(block);
        }
    }
    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_includes_transitive_fragments_only() {
        let doc = document(INSTIGATOR_TICKS);
        assert!(doc.contains("fragment InstigationStateFields"));
        assert!(doc.contains("fragment TickFields"));
        assert!(doc.contains("fragment PythonErrorFields"));
        assert!(!doc.contains("fragment AssetNodeFields"));
    }

    #[test]
    fn every_operation_validates_against_the_pinned_schema() {
        let schema_text = include_str!("../graphql/schema.graphql");
        let schema = apollo_compiler::Schema::parse_and_validate(schema_text, "schema.graphql")
            .expect("pinned schema is valid");
        for op in ALL {
            let doc = document(op);
            if let Err(errors) =
                apollo_compiler::ExecutableDocument::parse_and_validate(&schema, &doc, "op.graphql")
            {
                panic!("{doc}\n\n{errors}");
            }
        }
    }
}
