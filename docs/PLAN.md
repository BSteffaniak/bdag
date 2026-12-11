# bdag: design

A terminal client for Dagster deployments, built on the bmux TUI stack, with an
embedded bcode agent that can inspect and operate pipelines.

## Goals

- Do the daily Dagster work without the web UI: find assets, follow lineage,
  check partitions, watch runs and logs, check sensors and schedules, manage
  backfills.
- Ops actions, always confirmed: materialize and re-execute, launch and cancel
  backfills, terminate runs, start and stop sensors and schedules, reload code
  locations.
- Several environments (staging, prod, local `dg dev`), switchable at runtime,
  all defined in configuration.
- An agent that can investigate across the stack: the Dagster API, the
  project's source, Postgres (read-only), and Kubernetes pods.

Not in scope: editing definitions or deploys, Dagster+ Cloud APIs, wiping
assets or deleting partitions.

## Reaching Dagster

The webserver exposes the full Dagster GraphQL API at `/graphql`; the web UI is
a client of that API, so everything the UI does, bdag can do. Each environment
is a named profile in configuration with its GraphQL URL.

**Private names and certificates.** A webserver reached by a private name may
present a certificate issued for another domain. A profile's optional
`tls_server_name` makes bdag verify the certificate against that name instead
of the URL host. Verification is otherwise complete (chain, expiry): a
certificate for any other name, or one that does not chain to a trusted root,
still fails.

**Connection preflight** (`bdag doctor`): DNS, TLS, the `{ version }` query
(compared with the pinned schema version), and code-location load status.

**Live updates.** v1 polls with cursors (`logsForRun(afterCursor)`, plus runs,
ticks and backfills on an interval while visible). Dagster's GraphQL
subscriptions over WebSocket are a later option.

## Workspace layout

```
packages/
  bdag/                bin: main() only
  cli/                 bdag_cli: clap, subcommands, runtime bootstrap
  config/              bdag_config: layered config loading
  config/models/       bdag_config_models: EnvProfile, assistant, UI settings
  client/              bdag_client: GraphQL transport, TLS, typed operations
  client/models/       bdag_client_models: AssetKey, AssetNode, Run, RunEvent, Tick, Backfill, …
  graph/               bdag_graph: in-memory asset graph index (search, lineage, groups)
  app/                 bdag_app: Program, state, update, view, tasks
  theme/               bdag_theme: semantic colours
  assistant/           bdag_assistant: bcode bridge, tool specs, invocation
  assistant/models/    bdag_assistant_models: the app ↔ assistant contract
  ops/                 bdag_ops: read-only Postgres and kubectl adapters
```

**The GraphQL client.** `client/graphql/schema.graphql` is an SDL dump of the
Dagster version in use (`scripts/refresh-schema.sh`). Operations live in
`client/src/ops.rs`; a test validates every operation against the pinned
schema.

**The asset graph.** On connect, fetch `assetNodes` once and index them in
`bdag_graph` (pure, no I/O). Search, the group tree and lineage walks run
locally. Live status (latest materialization, partition counts) is fetched
lazily for what is visible.

**The graph view.** `bdag_graph::layout` lays out the selected assets with
`bmux_arrange` (layered: cycle breaking, longest-path layering with sources
pulled toward their dependents, dummy points on long edges, crossing
reduction, then least-squares placement across the flow, components packed
onto shelves). bdag supplies the policy: the assets and dependencies shown,
code locations and groups as nested zones kept contiguous, (location, group,
key) order, folded clusters, and each node's shortest unique key suffix as a
label. Large graphs are laid out on a blocking task.

The canvas is a BMUX plane (`bmux_tui_components::plane`): `PlaneState` is
the camera (a continuous zoom animated toward a target, scroll zoom anchored
under the pointer, framing, reveal and spatial navigation) over a
`PlaneIndex` of the nodes, and `PlaneController` turns pointer gestures into
outcomes that `graph_input` applies with bdag's policy (select, toggle,
lineage range, open or unfold, box select, context menu); keys reach it only
through keymap actions. The canvas is drawn by the plane's composed paint
(`Plane::paint_with_scratch`): code locations and groups as zones, edges as
Bézier curves on a braille raster, then dots, pills and cards (whose content
grows with them), point labels, the overview and the zoom slider.
`view::graph` supplies bdag's side: the nodes as plane items (role, status
tone, names, card content), the edges as a `ConnectorSource` whose colors
are asked for only near the viewport, the theme's colors and the chips over
the canvas. The edges' bounds, the zones and the plane's paint buffers are
kept in `GraphView::paint` (built once per layout, reused every frame), so a
frame costs what is near the viewport. The parity baseline
(`packages/app/src/parity`, the layout snapshots and `tests/graph_perf.rs`)
guards all of it.

## Configuration

Layered TOML (see `bdag_config`). The only built-in environment is `local`
(`http://localhost:3000/graphql`); everything else comes from configuration
files. Tables merge recursively, so a later layer can add one environment or
override one field. A project file (`./bdag.toml`) is restricted to UI
settings so a checked-out repository cannot redirect requests.

## UX

- Header: env badge (protected envs in red), connection and location health,
  active runs, the assistant toggle.
- Tabs (`1`-`5`): Assets, Runs, Automation, Backfills, Locations.
- Right dock: the assistant panel (`ctrl+k`).
- Command palette (`:` / `ctrl+p`): jump to any asset, run, sensor, backfill,
  location or env; pasting a web UI link opens what it shows.
- History: `[` / `]`.

**Writes.** Every mutation, from a key or from the assistant, goes through one
path: preview (what will run, which env), a confirm modal, execution, a toast.
Protected environments require typing the env name. `read_only` refuses
writes.

## Assistant

- bcode session bridge: an installed bcode or one embedded in-process.
- Agent profile `bdag.ops` (based on `build`): generic Dagster guidance plus
  site-specific instructions from configuration.
- Session working directory: the configured project source checkout.
- Client tools `bdag.*`: screen and navigation, asset search and lineage,
  partitions, runs and logs, sensors and ticks, backfills, locations, source
  lookup, read-only SQL, pod tools; mutating tools only via the app's confirm
  path.
- Credentials for SQL stay out of the bridge's environment.

## Testing

- Client: canned GraphQL responses behind a transport trait; operation/schema
  validation.
- Graph: unit tests on synthetic graphs.
- App: headless rendering and interaction tests; an opt-in live preview
  against a configured env.
- Assistant: a scripted bridge covering attach, submit, transcripts and tool
  round-trips.
