//! Command-line arguments.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// A terminal client for Dagster.
///
/// Run without a command to open the full-screen interface.
#[derive(Debug, Parser)]
#[command(name = "bdag", version, about, long_about = None)]
pub struct Cli {
    /// Environment to use (dev, prod, local, or one from your config).
    #[arg(short, long, global = true, env = "BDAG_ENV")]
    pub env: Option<String>,
    /// Refuse every write for this session.
    #[arg(long, global = true)]
    pub read_only: bool,
    /// Increase log verbosity (-v, -vv). Logs go to stderr (or the log file
    /// while the TUI runs).
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,
    /// Print JSON instead of tables (scriptable commands).
    #[arg(long, global = true)]
    pub json: bool,
    /// Apply this config file after the user file and `config.d/`
    /// (repeatable; later files win).
    #[arg(short = 'c', long = "config", value_name = "FILE", global = true)]
    pub config: Vec<PathBuf>,
    /// An installed Bcode for the assistant (over `BCODE_BIN` and config).
    #[arg(long, value_name = "PATH", global = true)]
    pub bcode: Option<String>,
    /// The command (none opens the TUI).
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// `bdag` commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Check that the environment is reachable and healthy.
    Doctor,
    /// Open the TUI at a Dagster web UI link (asset, run, sensor, backfill…).
    Open {
        /// A Dagster web UI URL.
        url: String,
    },
    /// List configured environments.
    Envs,
    /// List saved filters (declared in configuration and saved in the TUI);
    /// `@label` uses one in `bdag assets`.
    Filters,
    /// Run a GraphQL document and print the `data` as JSON.
    Query {
        /// A `.graphql` file, or `-` for stdin.
        file: PathBuf,
        /// Variables as a JSON object.
        #[arg(long, default_value = "{}")]
        vars: String,
    },
    /// List assets matching a selection (`key:"*orders*"`, `group:x`, `+key:y`…).
    Assets {
        /// Selection terms.
        selection: Vec<String>,
    },
    /// List recent runs.
    Runs {
        /// Only these statuses (failure, running, success, queued, canceled…).
        #[arg(short, long, value_delimiter = ',')]
        status: Vec<String>,
        /// Only this job.
        #[arg(long)]
        job: Option<String>,
        /// Only runs with this tag (`key=value`), repeatable.
        #[arg(long)]
        tag: Vec<String>,
        /// How many.
        #[arg(short = 'n', long, default_value_t = 25)]
        limit: u32,
    },
    /// Print a run's event log.
    Logs {
        /// Run id (a unique prefix of a recent run works).
        run: String,
        /// Only errors and failures.
        #[arg(long)]
        errors: bool,
        /// Keep printing events until the run finishes.
        #[arg(short, long)]
        follow: bool,
    },
    /// List sensors and schedules.
    Automation {
        /// Only names containing this.
        filter: Option<String>,
    },
    /// List recent backfills.
    Backfills {
        /// How many.
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: u32,
    },
    /// Configuration helpers.
    #[command(subcommand)]
    Config(ConfigCommand),
}

/// `bdag config …`.
#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Print the config file and fragments directory paths.
    Path,
    /// Write a commented starter config if none exists.
    Init,
    /// Print the merged configuration and the files it came from.
    Show,
    /// Print every key binding: scopes, actions, and the keys bound to them
    /// (with your `[keys]` table applied).
    Keys,
}
