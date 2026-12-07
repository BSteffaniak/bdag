#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! `bdag`: a terminal client for Dagster.

fn main() -> std::process::ExitCode {
    bdag_cli::run()
}
