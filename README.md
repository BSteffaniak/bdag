# bdag

[![CI](https://github.com/BSteffaniak/bdag/actions/workflows/ci.yml/badge.svg)](https://github.com/BSteffaniak/bdag/actions/workflows/ci.yml)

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

## Install

```
nix run github:BSteffaniak/bdag                  # try it without installing
nix profile install github:BSteffaniak/bdag      # install with Nix
cargo install --path packages/bdag               # from a checkout (inside `nix develop`)
```

## Configuration

The only built-in env is `local` (`http://localhost:3000/graphql`). Everything
else comes from layered TOML, lowest first:

1. `~/.config/bdag/config.toml` (or `$BDAG_CONFIG`); `bdag config init`
   writes a commented starter
2. `~/.config/bdag/config.d/*.toml`, in filename order
3. `./bdag.toml` in the current directory, limited to UI settings
   (`default_env`, `theme`, `ui`, `source`) so a repository can't redirect
   requests
4. `--config FILE`, repeatable

Tables merge recursively and scalars replace, so a fragment can add one env
or change one field. `bdag config show` prints the merged result and the files
it came from. The TUI watches these files and applies changes as you save
them (key bindings, `[ui]`, an env's address).

```toml
default_env = "staging"

[env.staging]
url = "https://dagster.staging.example.com/graphql"
web_url = "https://dagster.staging.example.com"
kube_context = "staging"
postgres = { source = "env", prefix = "APP_DB_", suffix = "_STAGING" }

# More databases the assistant's SQL tool can query by name.
[env.staging.databases.dagster]
description = "Dagster's run and event storage"
postgres = { source = "url_env", var = "DAGSTER_PG_URL_STAGING" }

[env.prod]
url = "https://dagster.example.com/graphql"
protected = true          # writes need the env name typed

[source]
path = "~/src/my-dagster-project"   # the assistant's working directory

[assistant]
instructions_file = "~/.config/bdag/assistant.md"   # what your groups and locations mean

# Bcode's own tools the assistant may use beside bdag's (all on by default;
# Bcode still asks before anything its permission rules don't allow).
[assistant.tools]
file_reads = true    # read and search the source checkout
file_writes = true   # edit files
shell = true         # run commands
web = true           # search and fetch the web
extra = []           # any other Bcode tool by name, e.g. "git.clone"
```

Database credentials are read from bdag's own environment, then from `.env`
in the source checkout; when they're missing, the assistant's SQL tool says
which variable and where it looked.

A server reached by a private name whose certificate is issued for another
domain can set `tls_server_name`: bdag then verifies the full chain against
that name instead of the URL host. Nothing is skipped.

## The TUI

| Tab | What |
|---|---|
| 1 Assets | location/group sidebar, Dagster's asset selection syntax (`key:"*orders*"`, `group:x`, `tag:k=v`, `owner:x`, `column:x`, `+key:y+`, `roots(…)`, `sinks(…)`, `(a or b) and not c`) plus bdag's live terms (`status:failed`, `health:unhealthy`, `materialized:>20h`), lineage tree, partition grid, the runs that materialized it (or failed to, plus any in progress; `n`), materialization events, checks, staleness and freshness |
| 2 Runs | Dagster's run filters as terms (`running` or `status:queued,running`, `job:x`, `tag:k=v`, `partition:p`, `backfill:id`, `sensor:x`, `schedule:x`, `launched_by:email`, `created:<2h`, `created:>2026-12-01`), searched across the whole history; other words match the job, run id or launcher; run page with step timeline, searchable live log, stdout/stderr |
| 3 Automation | sensors and schedules, ticks with skip reasons and errors, start/stop |
| 4 Backfills | progress per asset, retry failed partitions, cancel |
| 5 Locations | load status and errors, reload |

While you type a filter (`/`), a helper above it shows how many items match,
anything it can't use, and suggestions for the word at the cursor: fields,
then values from your deployment with their counts (your groups, kinds,
tags, owners, jobs, sensors, users), and with an empty box your recent
filters and examples built from your own names. The first row is the filter
as typed; `↓`/`↑` move through the rows (so does the pointer), `enter` uses
the highlighted suggestion (on the first row it finishes), `tab` completes
with the highlighted or first suggestion, and a click uses one. Clicking anywhere else leaves the filter
(keeping it), so keys act on what you clicked. Every term must match (`and`
is optional); a term bdag doesn't understand is flagged with ⚠ instead of
being ignored.

**Saved filters.** `ctrl+s` saves the asset or runs filter under a label
(★), in an editor with the label, the filter and an optional description,
showing what the filter selects as you type; its filter field has the
same suggestions as the filter box (`tab` completes a word you've started,
or moves to the next field). The filter row shows ★ and the
label whenever the filter is a saved one, or ☆ to save it. `alt+f` (or a
click on the ★) opens the screen's saved filters: `enter` applies one, `e`
(or ✎) edits it, `n` makes a new one, `d` twice (or ×) deletes it. Renaming
one updates the `@label` references in your other saved filters. Saved
filters head the filter helper when the box is empty, and the command
palette applies any of them from anywhere. `@label` inside a filter
means that saved filter, so they combine: `@stale-silver and kind:dbt`,
`@team-a or @team-b`. Filters saved in bdag are kept in its state file and
shared by every environment. To declare them instead (to keep in dotfiles
or check into a repository), write `filters.toml` next to `config.toml`, or
`[filters]` in any config file, the project's `bdag.toml` included:

```toml
# ~/.config/bdag/filters.toml
[assets.stale-silver]
filter = '*key:"silver/*" materialized:>20h'
description = "silver tables behind by a day"

[runs.prod-failures]
filter = "failure created:<24h"
envs = ["prod"]              # only in these environments
```

Declared filters are read-only in bdag and reload as you save the file.
`bdag filters` lists every saved filter, `bdag assets @stale-silver` uses
one, and the assistant knows them by label.

`:` (or the header's ☰ button) opens the command palette: type what you want
to do ("materialize", "assistant", "terminate", "next theme") and it runs, no
key needed; the same box jumps to assets, runs, sensors, backfills, envs, or a
pasted web UI link. Only commands that work on the current screen are
offered, with their keys alongside. `?` lists every key. `^K` opens the
assistant.

**Keys.** Every key is configurable and nothing is hard-wired: the hints,
the help screen and the palette all show what is bound. `bdag config keys`
prints every scope and action with its keys. In `config.toml`:

```toml
[keys.assets]
x = "materialize"          # x materializes; m no longer does
V = ""                     # unbind V (uppercase means shift)

[keys.global]
"ctrl+w m" = "pane-maximize"
```

**Selecting several assets.** In the list or the graph: ctrl+click adds or
removes an asset, ctrl+drag toggles everything in a region (rows in the list,
a box in the graph), alt+click selects a range from the last asset you
clicked (rows in the list; in the graph, every asset on the dependency paths
between the two). From the keyboard: `space` toggles, `S` extends a range,
`{` / `}` add everything upstream / downstream. With a selection, `m`
materializes it, `y` copies the keys, `O` shows only the selection, `esc`
clears it.

**Materializing partitions.** `m` on a partitioned asset or selection opens
the launch dialog (so do `f`, `B` and `b` on the Partitions tab, and the
right-click menus). Pick partitions with a preset (all, failed, missing,
failed and missing), on the status strip, in the key lists (`space` toggles,
`shift`+arrows or shift+click choose a range; two-dimensional assets get a
list per dimension), or by typing `2026-11-01..2026-11-30`, `last 7`, a
prefix such as `2026-11`, or keys. Dynamic partitions take new keys (`+`).
Add tags, a run config (`@file.yaml` or YAML) and a title; `p` previews what
each asset gets and how many runs that is. One partition launches a run;
anything else an asset backfill. When the assets are partitioned
differently, you choose for the most upstream ones and Dagster derives the
rest; unpartitioned assets run once. Declining the confirmation returns to
the dialog.

**Appearance.** bdag uses bcode's themes: its 40-odd palettes and profiles,
your own theme files, and bdag's four (vault, midnight, aurora, paper, as
`bdag-*` palettes). `T` (or "appearance" in `:`) opens a live picker: the
whole UI restyles as you move, `enter` saves bdag's own choice, `esc`
restores, `tab` reaches bcode's contrast and color controls. Until you
choose, bdag follows bcode's choice; `theme = "…"` in bdag's config pins a
palette. Themes that use the terminal's own colors (`terminal-native`) are
drawn in them: its background, foreground and ANSI palette.

**Terminals.** bdag draws in as many colors as the terminal reports
(`COLORTERM`, `TERM`), honors `NO_COLOR` (highlights become reverse video),
and draws plain ASCII when the locale is not UTF-8 or on the Linux console.
`[ui] color = "auto" | "truecolor" | "256" | "16" | "none"` and
`glyphs = "auto" | "unicode" | "ascii"` override the detection.

**Panes.** Every panel is a window: drag the border between two to resize,
use the title-row controls (`┤ ▾ ⤢ × ├`: minimize to a strip, maximize,
close), or double-click a title to maximize. The keys are bcode's:
`ctrl+w o` maximize, `z` minimize, `c` close, `<`/`>` resize, `h`/`l` move
focus, `=` reset, `r` opens the layout menu to bring closed panes back. The
lists can only be minimized or maximized; the sidebar, details, run preview
and assistant can close. Sizes and window state are saved in
`~/.local/state/bdag/state.toml`.

The mouse works everywhere: click tabs, rows (double-click opens), detail
tabs, partition cells, run steps and log lines, palette entries, confirm
buttons, the env badge, and any key hint at the bottom; the wheel scrolls
whatever is under the pointer; a click outside a dialog closes it.

**The lineage graph.** `V` on the Assets tab swaps the list for a graph of
whatever the scope and filter select (so `+key:revenue+` or `group:sales`
shape it). Zoom is continuous: scroll (around the pointer) or `+`/`-`, and
nodes change form with their size, from a density map of dots to one-row
pills to cards that show status, kinds, partitions, owners, and the
description. Drag or `HJKL` to pan; `hjkl` moves to the nearest asset in that
direction; `0` fits everything, `.` focuses the selection (with nothing
selected, it fits the marked assets, or everything), `F` fits its
lineage, `t` dims everything outside it. Click selects, a second click (or
`enter`) opens the detail pane, and every asset action (`m`, `n`, …) works
on the selection. A minimap appears when the graph does not fit. `z` folds
the selection's group into one node (`alt+z` its code location, `Z` every
group), `ctrl+f` finds an asset and flies to it, and running assets pulse
while edges out of failures are tinted.

bdag starts each environment where you left it (screen, graph or list,
filters, folded groups, the selected asset). A run you launch, or open
while it runs, is announced when it finishes, with a desktop notification
when the terminal is in the background (`[ui] notify = false` turns that
off). `?` opens help at the section for what is on screen.

What is on screen keeps itself up to date. An open run, its captured output
and code locations are pushed by Dagster; the rest is checked every
`[ui] refresh_secs` while you are looking at it.

Writes (materialize, backfill, re-execute, terminate, start/stop, reload)
always show what will happen and ask first. `--read-only` or
`env.<name>.read_only = true` refuses them.

## The assistant

`ctrl+k` opens a bcode assistant docked beside the screen. It sees what you are
looking at and can read the whole deployment:

- **Bulk questions in one call:** assets matching a selection with the columns
  it needs (last materialized, last run status, partition counts…), runs by any
  filter including time windows (grouped by job, status, asset, partition, day
  or tag), and materialization and failure history with metadata.
- **Anything else Dagster exposes:** read-only GraphQL, checked against the
  schema bdag pins, plus a lookup of that schema.
- **Your databases:** read-only SQL on the env's Postgres and any named
  databases, with a lookup of their tables and columns.
- **The cluster and the code:** pods, logs and events in the Dagster
  namespace, and the project's source checkout.
- **Bcode's own tools:** reading and editing files, the shell and the web
  (`[assistant.tools]`), each call subject to Bcode's permission prompts. It
  never changes Dagster through the shell; that goes through bdag.

So "find the payment assets feeding silver that haven't materialized in 20
hours and run them" is one query (`*key:"silver/*/payments/*"
materialized:>20h`), shown on your screen, then one confirmation that
launches a run per code location. To launch several separate runs (one
per asset, say), the assistant proposes them as one batch: a single
confirmation lists every run, they all launch at once and run in parallel,
one failing doesn't stop the rest, and bdag follows each to completion.
Launches it requests at the same moment join the same confirmation. Every
write goes through bdag's confirmation (partitioned launches that name no
partition go through the launch dialog, pre-filled);
`alt+m` picks the model, `alt+h` past conversations.

## Scriptable commands

`bdag assets <selection>` (`@label` works), `bdag filters`, `bdag runs -s failure`, `bdag logs <run> --errors
-f`, `bdag automation <filter>`, `bdag backfills`, `bdag query file.graphql`.
All take `--json`.

## Development

See `AGENTS.md` and `docs/PLAN.md`. `nix develop`, then `cargo test
--workspace`. The asset graph, runs, and logs can be previewed headlessly
against a configured env:

```
BDAG_PREVIEW_ENV=<env> cargo test -p bdag_app live_preview -- --ignored --nocapture
```
