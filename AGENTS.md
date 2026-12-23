# AGENTS.md

Required workflow and conventions for coding agents in this repo.

## User Overrides

These are default conventions. A direct, explicit user instruction may change
or waive them within the scope the user authorizes.

## Toolchain (REQUIRED)

`flake.lock` owns the Rust version. Run commands inside `nix develop` (or the
direnv shell). Flakes only see git-tracked files: `git add` new files before
building.

## Upstream Crates (REQUIRED)

- `bmux_*`, `bcode_*`, `switchy_*`, and `sshenv_*` follow their git `master`
  branches (`Cargo.lock` pins revisions; `cargo update -p <crate>` moves them).
- `[patch.crates-io]` holds the entries from bcode's own section that bdag's
  build uses, because bcode resolves bmux, switchy and sshenv from crates.io
  and patches do not propagate. Leave out the rest (cargo warns "patch ... was
  not used" for each). When bcode starts using another of those crates, the
  build fails with "no matching package named ..."; copy that entry from
  bcode's section.
- To try unpushed upstream changes, add a temporary local `[patch]` pointing at
  the sibling checkout; never commit it.
- Generic improvements belong upstream (TUI primitives in bmux, the HTTP
  client in switchy, the agent in bcode), not as local workarounds.
- NEVER commit, stash, or reset in upstream repositories; leave edits
  uncommitted for the maintainer.

## Architecture Boundaries (REQUIRED)

| Crate | Owns | Must not |
|---|---|---|
| `bdag_config_models` | config types | do I/O |
| `bdag_config` | layered loading (`bmux_config_composition`), project-file restrictions | talk to Dagster |
| `bdag_client_models` | Dagster data types, formatting helpers | do I/O |
| `bdag_client` | GraphQL operations, transport, TLS | render anything |
| `bdag_graph` | asset index, lineage, selection syntax, what the graph lays out (through `bmux_arrange`) | do I/O, draw anything |
| `bdag_theme` | palettes and styles | depend on app state |
| `bdag_assistant_models` | the app ↔ assistant contract | depend on Bcode |
| `bdag_assistant` | the assistant's Dagster tools and instructions, on `bcode_session_bridge_assistant` | call Dagster mutations directly (writes go through the app) |
| `bdag_ops` | read-only Postgres and kubectl adapters | write anything |
| `bdag_app` | TUI state, update, views, runtime loop | await network work in `update` (use runtime commands) |
| `bdag_cli` | clap, dispatch, scriptable output | contain logic the TUI also needs |
| `bdag` | `main()` only | anything else |

- NEVER hardcode a key binding or a key hint. Every key is an `Action` in
  `bdag_app::keymap` (scope, name, hint, description, defaults), dispatched
  by `dispatch::run_action`; hints use `chrome::action_hints` and any other
  key text uses `app.keymap.key(action)`, so `[keys]` in `config.toml`
  rebinds everything. Palette availability lives in `commands.rs`.
- Anything clickable records its rectangle in `Regions` while drawing
  (`view::list_region`, `view::pane_region`, `pointer::action`); key hints
  and buttons record the action they run.
- Panels are panes (`bdag_app::panes`): a screen's panes come from
  `screen_panes`, are laid out by one BMUX `PanelLayout`, and are painted by
  `view::panes` (bodies by the views, chrome by `PanelLayoutComponent`); a
  view paints only inside the rectangle it gets.
- What changes on the server reaches the app as a feed
  (`bdag_client::feeds`): subscribe, hold its `Attention`, react to what it
  says. Whether a feed is pushed or asks again now and then is decided there
  and nowhere else; the app has no refresh timers. When Dagster starts
  pushing something, change the feed's one method.
- Every write (UI key or assistant tool) goes through `bdag_app::actions`:
  preview → confirm modal → execute. Protected envs need the env name typed.
- Views are pure functions of `App`; layout facts written back (visible row
  counts) are the only exception.
- Operations live in `packages/client/src/ops.rs`; the test
  `every_operation_validates_against_the_pinned_schema` must pass. Refresh
  the schema with `scripts/refresh-schema.sh` when Dagster is upgraded.
- Every theme must pass the contrast test in `bdag_theme`.
- Nothing deployment-specific belongs in this repository: environments,
  hostnames, credentials conventions and assistant notes come from the user's
  configuration. Tests and examples use neutral names (`example.com`,
  `silver/sales/orders`).

## Code Conventions (REQUIRED)

Every crate root starts with:

```rust
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
```

- `fail-on-warnings` propagates to internal and upstream dependencies.
- No crate-level allows; item-level `#[allow]` needs a comment.
- `BTreeMap`/`BTreeSet` only. `thiserror` in libraries, `anyhow` in the CLI.
- All dependencies in root `[workspace.dependencies]` with
  `default-features = false`; packages use `workspace = true`.

## Required Checks

1. `cargo clippy --workspace --all-targets -- -D warnings`
2. `cargo nextest run --no-fail-fast` (or `cargo test --workspace`)
3. `clippier fmt`
4. `bash scripts/check-workspace-dependencies.sh`

Report as `command - PASS/FAIL`. For UI changes, also run the live preview
(`BDAG_PREVIEW_ENV=<env> cargo test -p bdag_app live_preview -- --ignored
--nocapture`, needs a reachable env in your config) or the headless tests, and look at the frames.
