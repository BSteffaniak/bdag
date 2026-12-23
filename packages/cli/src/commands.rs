//! Scriptable commands. Tables go to stdout; decoration and errors to
//! stderr; `--json` prints machine-readable output.

use std::io::Read as _;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use bdag_client::feeds::{Attention, RunChange};
use bdag_client::models::format::{ago, duration, now};
use bdag_client::models::{AssetLive, RunEvent, RunStatus, RunSummary};
use bdag_client::{Client, ClientError, RunsFilter, SCHEMA_VERSION};
use bdag_config::{EnvProfile, Loaded};
use bdag_graph::{AssetGraph, Selection};
use futures_util::StreamExt as _;
use serde_json::Value;

use crate::args::{Command, ConfigCommand};

/// Everything a command needs.
pub struct Ctx {
    /// The loaded config.
    pub loaded: Loaded,
    /// The selected env name.
    pub env_name: String,
    /// The selected env.
    pub env: EnvProfile,
    /// Print JSON.
    pub json: bool,
    /// Where the config came from (the TUI reloads it on change).
    pub options: bdag_config::LoadOptions,
}

impl Ctx {
    fn client(&self) -> Result<Client> {
        Client::for_env(&self.env).context("building the HTTP client")
    }
}

const GREEN: &str = "\x1b[32m";
const RED: &str = "\x1b[31m";
const YELLOW: &str = "\x1b[33m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";

/// Run a scriptable command.
///
/// # Errors
///
/// * Any failure, already formatted for the user
pub async fn dispatch(command: &Command, ctx: Ctx) -> Result<()> {
    match command {
        Command::Doctor => doctor(&ctx).await,
        Command::Envs => {
            envs(&ctx);
            Ok(())
        }
        Command::Filters => {
            filters(&ctx)?;
            Ok(())
        }
        Command::Query { file, vars } => query(&ctx, file, vars).await,
        Command::Assets { selection } => assets(&ctx, &selection.join(" ")).await,
        Command::Runs {
            status,
            job,
            tag,
            limit,
        } => runs(&ctx, status, job.as_deref(), tag, *limit).await,
        Command::Logs {
            run,
            errors,
            follow,
        } => logs(&ctx, run, *errors, *follow).await,
        Command::Automation { filter } => automation(&ctx, filter.as_deref()).await,
        Command::Backfills { limit } => backfills(&ctx, *limit).await,
        Command::Config(config) => config_command(&ctx, config),
        Command::Open { .. } => bail!("`open` starts the TUI"),
    }
}

fn mark(ok: bool) -> String {
    if ok {
        format!("{GREEN}✓{RESET}")
    } else {
        format!("{RED}✗{RESET}")
    }
}

fn host_port(url: &str) -> Option<(String, u16)> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split('/').next()?;
    let default = if scheme == "https" { 443 } else { 80 };
    match authority.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => {
            Some((host.to_owned(), port.parse().ok()?))
        }
        _ => Some((authority.to_owned(), default)),
    }
}

#[allow(clippy::too_many_lines)] // one linear checklist reads best top to bottom
async fn doctor(ctx: &Ctx) -> Result<()> {
    let env = &ctx.env;
    eprintln!(
        "{BOLD}env {}{RESET}  {}{}",
        ctx.env_name,
        env.url,
        if env.protected {
            format!("  {RED}(protected){RESET}")
        } else {
            String::new()
        }
    );
    let sources = if ctx.loaded.sources.is_empty() {
        "built-in defaults".to_owned()
    } else {
        ctx.loaded
            .sources
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    eprintln!("{} config     {sources}", mark(true));
    for warning in &ctx.loaded.warnings {
        eprintln!("  {YELLOW}!{RESET} {warning}");
    }

    let mut healthy = true;
    let Some((host, port)) = host_port(&env.url) else {
        bail!("env.{}.url is not a valid URL", ctx.env_name);
    };
    match tokio::net::lookup_host((host.as_str(), port)).await {
        Ok(addrs) => {
            let addrs: Vec<String> = addrs.map(|a| a.ip().to_string()).collect();
            eprintln!("{} dns        {host} → {}", mark(true), addrs.join(", "));
        }
        Err(e) => {
            let private_tld = host
                .rsplit_once('.')
                .is_none_or(|(_, tld)| matches!(tld, "internal" | "local" | "lan" | "corp"));
            let hint = if private_tld {
                format!(
                    "\n  {DIM}private names usually resolve only on their network: is your VPN connected?{RESET}"
                )
            } else {
                String::new()
            };
            eprintln!("{} dns        {host}: {e}{hint}", mark(false));
            bail!("cannot resolve {host}");
        }
    }

    let client = ctx.client()?;
    match client.version().await {
        Ok(version) => {
            let tls = if env.url.starts_with("https://") {
                format!(
                    "verified{}",
                    env.tls_server_name
                        .as_ref()
                        .map_or_default(|n| format!(" as {n}"))
                )
            } else {
                "plain HTTP".to_owned()
            };
            eprintln!("{} tls        {tls}", mark(true));
            let pinned_minor = SCHEMA_VERSION.rsplit_once('.').map(|p| p.0);
            let same_minor = version.rsplit_once('.').map(|p| p.0) == pinned_minor;
            eprintln!(
                "{} graphql    Dagster {version}{}",
                mark(true),
                if version == SCHEMA_VERSION {
                    format!(" {DIM}(matches the pinned schema){RESET}")
                } else if same_minor {
                    format!(" {DIM}(pinned schema {SCHEMA_VERSION}; same minor){RESET}")
                } else {
                    format!(
                        " {YELLOW}(pinned schema is {SCHEMA_VERSION}; some screens may break — refresh with scripts/refresh-schema.sh){RESET}"
                    )
                }
            );
        }
        Err(e) => {
            let stage = match &e {
                ClientError::Network(m) if m.starts_with("TLS") => "tls",
                ClientError::Network(_) => "connect",
                _ => "graphql",
            };
            eprintln!("{} {stage:<10} {e}", mark(false));
            if stage == "tls" && env.tls_server_name.is_none() {
                eprintln!(
                    "  {DIM}If the server presents a certificate for another name, set env.{}.tls_server_name{RESET}",
                    ctx.env_name
                );
            }
            bail!("{} is not healthy", ctx.env_name);
        }
    }

    match client.locations().await {
        Ok(locations) => {
            let loading: Vec<&str> = locations
                .iter()
                .filter(|l| l.loading)
                .map(|l| l.name.as_str())
                .collect();
            let failed: Vec<_> = locations.iter().filter(|l| l.error.is_some()).collect();
            let ok = failed.is_empty();
            healthy &= ok;
            eprintln!(
                "{} locations  {} ({} loaded{}{})",
                mark(ok),
                locations
                    .iter()
                    .map(|l| l.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                locations.len() - loading.len() - failed.len(),
                if loading.is_empty() {
                    String::new()
                } else {
                    format!(", {YELLOW}{} reloading{RESET}", loading.len())
                },
                if failed.is_empty() {
                    String::new()
                } else {
                    format!(", {RED}{} failed{RESET}", failed.len())
                },
            );
            for location in failed {
                if let Some(error) = &location.error {
                    eprintln!(
                        "  {RED}{}{RESET}: {}",
                        location.name,
                        error.message.lines().next().unwrap_or_default()
                    );
                }
            }
        }
        Err(e) => {
            healthy = false;
            eprintln!("{} locations  {e}", mark(false));
        }
    }
    if !healthy {
        bail!("{} has problems (see above)", ctx.env_name);
    }
    eprintln!("{GREEN}{} is healthy{RESET}", ctx.env_name);
    Ok(())
}

fn filters(ctx: &Ctx) -> Result<()> {
    use bdag_app::saved_filters::{Origin, favorites_of, read_saved};
    let saved = read_saved();
    let mut rows = Vec::new();
    for screen in [
        bdag_config::FilterScreen::Assets,
        bdag_config::FilterScreen::Runs,
    ] {
        for f in favorites_of(&ctx.loaded.config, &saved, &ctx.env_name, screen) {
            rows.push((screen, f));
        }
    }
    if ctx.json {
        let list: Vec<Value> = rows
            .iter()
            .map(|(screen, f)| {
                serde_json::json!({
                    "screen": screen.name(),
                    "label": f.label,
                    "filter": f.filter,
                    "description": f.description,
                    "declared": f.origin == Origin::Declared,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&list)?);
        return Ok(());
    }
    if rows.is_empty() {
        println!("No saved filters. Save one in the TUI (ctrl+s) or declare them in filters.toml.");
    }
    for (screen, f) in rows {
        let origin = if f.origin == Origin::Declared {
            " (declared)"
        } else {
            ""
        };
        println!(
            "{BOLD}{}{RESET} {DIM}{}{origin}{RESET}  {}",
            bdag_config::filters::reference(&f.label),
            screen.name(),
            f.filter
        );
    }
    Ok(())
}

fn envs(ctx: &Ctx) {
    for (name, env) in &ctx.loaded.config.env {
        let current = if *name == ctx.env_name { "*" } else { " " };
        let mut flags = Vec::new();
        if env.protected {
            flags.push("protected");
        }
        if env.read_only {
            flags.push("read-only");
        }
        println!(
            "{current} {name:<10} {}{}",
            env.url,
            if flags.is_empty() {
                String::new()
            } else {
                format!("  ({})", flags.join(", "))
            }
        );
    }
}

async fn query(ctx: &Ctx, file: &std::path::Path, vars: &str) -> Result<()> {
    let document = if file.as_os_str() == "-" {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        text
    } else {
        std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?
    };
    let variables: Value = serde_json::from_str(vars).context("--vars must be a JSON object")?;
    let data = ctx.client()?.raw(&document, variables).await?;
    println!("{}", serde_json::to_string_pretty(&data)?);
    Ok(())
}

async fn assets(ctx: &Ctx, selection: &str) -> Result<()> {
    let client = ctx.client()?;
    let graph = AssetGraph::new(client.asset_graph().await?);
    let favorites = bdag_app::saved_filters::favorites_of(
        &ctx.loaded.config,
        &bdag_app::saved_filters::read_saved(),
        &ctx.env_name,
        bdag_config::FilterScreen::Assets,
    );
    let lookup = |label: &str| {
        favorites
            .iter()
            .find(|f| f.label == label)
            .map(|f| f.filter.clone())
    };
    let (expanded, mut problems) =
        bdag_config::filters::expand_references(selection, &lookup, true);
    let parsed = Selection::parse(&expanded);
    problems.extend(parsed.problems().iter().cloned());
    if !problems.is_empty() {
        bail!("{}", problems.join("\n"));
    }
    let schemas = if parsed.needs_schema() {
        client.asset_schemas().await?
    } else {
        std::collections::BTreeMap::new()
    };
    let candidates = graph.select_with(
        &parsed,
        &bdag_graph::Facts {
            live: &|_| AssetLive::default(),
            schemas: &schemas,
        },
    );
    // Status terms need live data; fetch it for the candidates only.
    let selected: Vec<usize> = if parsed.needs_status() {
        let pre = graph.select(&parsed.without_live(), &|_| AssetLive::default());
        let keys: Vec<_> = pre
            .iter()
            .map(|i| graph.nodes()[*i].asset_key.clone())
            .collect();
        let mut statuses = std::collections::BTreeMap::new();
        for chunk in keys.chunks(200) {
            for info in client.assets_latest(chunk).await? {
                statuses.insert(info.asset_key.clone(), info.live());
            }
        }
        graph.select_with(
            &parsed,
            &bdag_graph::Facts {
                live: &|k| statuses.get(k).copied().unwrap_or_default(),
                schemas: &schemas,
            },
        )
    } else {
        candidates
    };
    if ctx.json {
        let nodes: Vec<_> = selected.iter().map(|i| &graph.nodes()[*i]).collect();
        println!("{}", serde_json::to_string_pretty(&nodes)?);
        return Ok(());
    }
    for i in &selected {
        let node = &graph.nodes()[*i];
        println!(
            "{:<60} {DIM}{:<22} {}{RESET}{}",
            node.asset_key.to_slash(),
            node.group_name,
            node.repository.location.name,
            if node.is_partitioned {
                format!(" {DIM}[partitioned]{RESET}")
            } else {
                String::new()
            }
        );
    }
    eprintln!("{DIM}{} of {} assets{RESET}", selected.len(), graph.len());
    Ok(())
}

const fn status_color(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Success => GREEN,
        RunStatus::Failure | RunStatus::Canceled => RED,
        RunStatus::Started | RunStatus::Starting | RunStatus::Canceling => YELLOW,
        _ => DIM,
    }
}

async fn runs(
    ctx: &Ctx,
    status: &[String],
    job: Option<&str>,
    tags: &[String],
    limit: u32,
) -> Result<()> {
    let mut filter = RunsFilter {
        job_name: job.map(str::to_owned),
        ..RunsFilter::default()
    };
    for s in status {
        filter
            .statuses
            .push(RunStatus::parse(s).with_context(|| format!("unknown run status `{s}`"))?);
    }
    for tag in tags {
        let (k, v) = tag.split_once('=').context("--tag must be key=value")?;
        filter.tags.push((k.to_owned(), v.to_owned()));
    }
    let runs = ctx.client()?.runs(&filter, None, limit).await?;
    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&runs)?);
        return Ok(());
    }
    let now = now();
    for run in &runs {
        println!(
            "{} {}{:<10}{RESET} {:<48} {DIM}{:>10} {:>9}  {}{RESET}",
            &run.run_id[..8.min(run.run_id.len())],
            status_color(run.status),
            run.status.label(),
            run.target(),
            ago(run.creation_time, now),
            run.duration(now).map_or_default(duration),
            run.launched_by(),
        );
    }
    Ok(())
}

/// Resolve a run id or a unique prefix of a recent run's id.
async fn resolve_run(client: &Client, reference: &str) -> Result<RunSummary> {
    if reference.len() >= 36 {
        return Ok(client.run_detail(reference).await?.summary);
    }
    let recent = client.runs(&RunsFilter::default(), None, 500).await?;
    let matches: Vec<_> = recent
        .into_iter()
        .filter(|r| r.run_id.starts_with(reference))
        .collect();
    match matches.as_slice() {
        [one] => Ok(one.clone()),
        [] => bail!("no recent run starts with `{reference}`"),
        many => bail!(
            "`{reference}` matches {} runs; use more characters",
            many.len()
        ),
    }
}

async fn logs(ctx: &Ctx, reference: &str, errors: bool, follow: bool) -> Result<()> {
    let client = ctx.client()?;
    let run = resolve_run(&client, reference).await?;
    eprintln!(
        "{BOLD}{}{RESET} {}{}{RESET} {}",
        run.run_id,
        status_color(run.status),
        run.status.label(),
        run.target()
    );
    if follow {
        // Events as they happen, however they are found out about.
        let within = Duration::from_secs(ctx.loaded.config.ui.log_poll_secs.max(1));
        let attention = Attention::new(within);
        let mut changes = client.run_feed(run.run_id.clone(), &attention);
        let mut status = run.status;
        while let Some(change) = changes.next().await {
            match change {
                RunChange::Events(page) => print_events(ctx, &page?.events, errors)?,
                RunChange::Detail(detail) => status = (*detail)?.summary.status,
            }
        }
        eprintln!("{}{}{RESET}", status_color(status), status.label());
        return Ok(());
    }
    let mut cursor: Option<String> = None;
    loop {
        let page = client
            .run_logs(&run.run_id, cursor.as_deref(), 1000)
            .await?;
        print_events(ctx, &page.events, errors)?;
        cursor = Some(page.cursor);
        if !page.has_more {
            return Ok(());
        }
    }
}

fn print_events(ctx: &Ctx, events: &[RunEvent], errors: bool) -> Result<()> {
    for event in events {
        if errors && !event.is_failure() {
            continue;
        }
        if ctx.json {
            println!("{}", serde_json::to_string(event)?);
            continue;
        }
        let when = event
            .epoch_secs()
            .map_or_default(bdag_client::models::format::clock);
        let color = if event.is_failure() { RED } else { "" };
        println!(
            "{DIM}{when}{RESET} {color}{:<5}{RESET} {DIM}{:<28}{RESET} {}",
            event.level.label(),
            event.step_key.as_deref().unwrap_or("-"),
            event.message
        );
        if let Some(error) = &event.error {
            println!("{RED}{}{RESET}", error.full_message());
            for frame in &error.stack {
                print!("{DIM}{frame}{RESET}");
            }
        }
    }
    Ok(())
}

async fn automation(ctx: &Ctx, filter: Option<&str>) -> Result<()> {
    let all = ctx.client()?.instigators(1).await?;
    let filter = filter.map(str::to_ascii_lowercase);
    let shown: Vec<_> = all
        .iter()
        .filter(|i| {
            filter
                .as_ref()
                .is_none_or(|f| i.name.to_ascii_lowercase().contains(f))
        })
        .collect();
    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&shown)?);
        return Ok(());
    }
    let now = now();
    for i in shown {
        let on = matches!(i.status, bdag_client::models::InstigationStatus::Running);
        let last = i.last_tick().map_or_else(String::new, |t| {
            format!(
                "{:?} {}{}",
                t.status,
                ago(t.timestamp, now),
                t.skip_reason
                    .as_ref()
                    .map_or_default(|r| format!(" — {}", r.lines().next().unwrap_or_default()))
            )
        });
        println!(
            "{}{}{RESET} {:<8} {:<50} {DIM}{:<16} {last}{RESET}",
            if on { GREEN } else { DIM },
            if on { "● on " } else { "○ off" },
            format!("{:?}", i.kind).to_lowercase(),
            i.name,
            i.address.location,
        );
    }
    Ok(())
}

async fn backfills(ctx: &Ctx, limit: u32) -> Result<()> {
    let all = ctx.client()?.backfills(None, limit).await?;
    if ctx.json {
        println!("{}", serde_json::to_string_pretty(&all)?);
        return Ok(());
    }
    let now = now();
    for b in &all {
        let (done, failed, running, total) = b.progress();
        println!(
            "{:<10} {:<22} {:<46} {GREEN}{done}{RESET}/{total} {RED}{failed}✗{RESET} {YELLOW}{running}…{RESET} {DIM}{}{RESET}",
            b.id,
            b.status.label(),
            b.target(),
            ago(b.timestamp, now),
        );
    }
    Ok(())
}

fn config_command(ctx: &Ctx, command: &ConfigCommand) -> Result<()> {
    match command {
        ConfigCommand::Path => {
            let user = bdag_config::user_config_path()?;
            println!("{}", user.display());
            if let Some(dir) = user.parent() {
                println!("{}", dir.join(bdag_config::FRAGMENTS_DIR).display());
            }
        }
        ConfigCommand::Init => {
            let (path, created) = bdag_config::init()?;
            if created {
                eprintln!("wrote {}", path.display());
            } else {
                eprintln!("{} already exists", path.display());
            }
        }
        ConfigCommand::Show => {
            for source in &ctx.loaded.sources {
                eprintln!("{DIM}# from {}{RESET}", source.display());
            }
            println!("{}", serde_json::to_string_pretty(&ctx.loaded.config)?);
        }
        ConfigCommand::Keys => {
            let keymap = bdag_app::keymap::Keymap::new(&ctx.loaded.config.keys)
                .map_err(|e| anyhow::anyhow!("key bindings: {e}"))?;
            print!("{}", keymap.reference());
        }
    }
    Ok(())
}
