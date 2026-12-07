#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The `bdag` command line.
//!
//! `bdag` with no command opens the TUI; subcommands are scriptable, print
//! decoration to stderr, and keep stdout for tables and JSON.

mod args;
mod commands;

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
    let result = runtime.block_on(main(cli));
    // Background work (the assistant's Bcode bridge) ends before exit.
    drop(runtime);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("\x1b[31merror:\x1b[0m {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn main(cli: Cli) -> Result<()> {
    let loaded = bdag_config::load().context("loading configuration")?;
    let (env_name, mut env) = loaded.env(cli.env.as_deref())?;
    if cli.read_only {
        env.read_only = true;
    }
    let ctx = commands::Ctx {
        loaded,
        env_name,
        env,
        json: cli.json,
    };
    match &cli.command {
        None => tui(&cli, ctx, None).await,
        Some(Command::Open { url }) => tui(&cli, ctx, Some(url.clone())).await,
        Some(command) => commands::dispatch(command, ctx).await,
    }
}

#[allow(clippy::unused_async)] // Replaced by the TUI launcher.
async fn tui(_cli: &Cli, _ctx: commands::Ctx, _link: Option<String>) -> Result<()> {
    anyhow::bail!("the TUI is not built yet; try `bdag doctor`")
}
