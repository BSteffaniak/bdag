# bdag

A terminal client for Dagster, built on the bmux TUI stack, with an embedded
bcode assistant. It talks to the Dagster webserver's GraphQL API (the same
API the web UI uses), so it works against any deployment you can reach and
against a local `dg dev`.

```
bdag                 # the TUI (default env from your config)
bdag -e prod         # another env; protected envs need the name typed for writes
bdag open '<dagster web URL>'   # jump straight to what a link shows
bdag doctor          # check DNS, TLS, version, code locations
```

## Environments

The only built-in env is `local` (`http://localhost:3000/graphql`). Add your
deployments in `~/.config/bdag/config.toml` (`bdag config init` writes a
commented starter):

```toml
default_env = "staging"

[env.staging]
url = "https://dagster.staging.example.com/graphql"

[env.prod]
url = "https://dagster.example.com/graphql"
protected = true
```

A server reached by a private name whose certificate is issued for another
domain can set `tls_server_name`: bdag then verifies the full chain against
that name instead of the URL host. Nothing is skipped.

## The TUI

| Tab | What |
|---|---|
| 1 Assets | location/group sidebar, Dagster selection filter (`key:"*orders*"`, `group:x`, `+key:y`, `status:failed`, …), lineage tree, partition grid, materialization events |
| 2 Runs | filters (`failure`, `job:x`, `tag:k=v`, `partition:eu`), run page with step timeline, searchable live log, stdout/stderr |
| 3 Automation | sensors and schedules, ticks with skip reasons and errors, start/stop |
| 4 Backfills | progress per asset, retry failed partitions, cancel |
| 5 Locations | load status and errors, reload |

`:` jumps to anything (assets, runs, sensors, backfills, envs; paste a web
UI link). `?` shows every key. `^K` opens the assistant.

Writes (materialize, backfill, re-execute, terminate, start/stop, reload)
always show what will happen and ask first. `--read-only` or
`env.<name>.read_only = true` refuses them.

## Scriptable commands

`bdag assets <selection>`, `bdag runs -s failure`, `bdag logs <run> --errors
-f`, `bdag automation <filter>`, `bdag backfills`, `bdag query file.graphql`.
All take `--json`.

## Development

See `AGENTS.md` and `docs/PLAN.md`. `nix develop`, then `cargo test
--workspace`. The asset graph, runs, and logs can be previewed headlessly
against a configured env:

```
BDAG_PREVIEW_ENV=<env> cargo test -p bdag_app live_preview -- --ignored --nocapture
```
