#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The `bdag` command line.
//!
//! `bdag` with no command opens the TUI; subcommands are scriptable, print
//! decoration to stderr, and keep stdout for tables and JSON.

mod args;
mod commands;
mod crash;

use std::process::ExitCode;

use anyhow::{Context as _, Result};
use clap::Parser as _;

pub use args::{Cli, Command};

/// Parse arguments and run. Returns the process exit code.
pub fn run() -> ExitCode {
    let cli = Cli::parse();
    let tui = matches!(cli.command, None | Some(Command::Open { .. }));
    if !tui {
        let level = match cli.verbose {
            0 => "warn",
            1 => "info",
            _ => "debug",
        };
        let _ = pretty_env_logger::formatted_builder()
            .parse_filters(&std::env::var("RUST_LOG").unwrap_or_else(|_| level.to_owned()))
            .try_init();
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("bdag")
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("error: cannot start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    if tui {
        // A panic in the TUI would otherwise vanish with the screen.
        crash::install();
    }
    let outcome =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.block_on(main(cli))));
    // Background work (the assistant's Bcode bridge) ends before exit.
    drop(runtime);
    let Ok(result) = outcome else {
        // The terminal was restored as the panic unwound: say what happened.
        eprintln!("\x1b[31m{}\x1b[0m", crash::report());
        return ExitCode::from(101);
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("\x1b[31merror:\x1b[0m {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn main(cli: Cli) -> Result<()> {
    let options = bdag_config::LoadOptions::standard(cli.config.clone())?;
    let loaded = bdag_config::load_with(&options).context("loading configuration")?;
    let (env_name, mut env) = loaded.env(cli.env.as_deref())?;
    if cli.read_only {
        env.read_only = true;
    }
    let ctx = commands::Ctx {
        loaded,
        env_name,
        env,
        json: cli.json,
        options,
    };
    match &cli.command {
        None => tui(&cli, ctx, None).await,
        Some(Command::Open { url }) => tui(&cli, ctx, Some(url.clone())).await,
        Some(command) => commands::dispatch(command, ctx).await,
    }
}

async fn tui(cli: &Cli, ctx: commands::Ctx, link: Option<String>) -> Result<()> {
    init_tui_logging(cli.verbose);
    let link = link.as_deref().map_or_default(bdag_app::deeplink::parse);
    let appearance = Some(bdag_app::appearance::Appearance::load(
        ctx.loaded.config.theme.as_deref(),
    ));
    let launch = bdag_app::Launch {
        config: ctx.loaded.config,
        env_name: ctx.env_name,
        env: ctx.env,
        open: link.target,
        filter: link.filter,
        bcode: cli.bcode.clone(),
        warnings: ctx.loaded.warnings,
        appearance,
        panes: Some(bdag_app::panes::Panes::load()),
        config_source: Some(ctx.options),
    };
    let app = bdag_app::App::new(launch);
    let result = Box::pin(bdag_app::run(app)).await;
    bdag_app::shutdown().await;
    result?;
    Ok(())
}

/// The TUI owns the terminal, so logs go to a file
/// (`~/.local/state/bdag/bdag.log`), and only with `-v`.
fn init_tui_logging(verbose: u8) {
    if verbose == 0 && std::env::var_os("RUST_LOG").is_none() {
        return;
    }
    let Some(dir) = bdag_config::state_dir() else {
        return;
    };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("bdag.log"))
    else {
        return;
    };
    let level = if verbose > 1 { "debug" } else { "info" };
    let _ = pretty_env_logger::formatted_builder()
        .parse_filters(&std::env::var("RUST_LOG").unwrap_or_else(|_| level.to_owned()))
        .target(pretty_env_logger::env_logger::Target::Pipe(Box::new(file)))
        .try_init();
}
