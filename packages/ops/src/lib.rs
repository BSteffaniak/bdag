#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Narrow, read-only operations tools for `bdag`'s assistant.
//!
//! * [`postgres`]: one read-only SQL statement against an environment's
//!   Postgres. Credentials come from the env profile's
//!   [`PostgresSource`](bdag_config_models::PostgresSource) (prefixed
//!   variables or a URL variable, with the source checkout's `.env` as a
//!   fallback);
//!   every query runs in `BEGIN READ ONLY` with a statement timeout, behind a
//!   single-statement guard, with capped rows and cells.
//! * [`kube`]: fixed `kubectl` verbs (list pods, pod logs, describe pod,
//!   events) in the env's context and namespace, with validated names,
//!   timeouts and capped output.
//! * [`env_file`]: a minimal `KEY=VALUE` `.env` reader.

pub mod env_file;
pub mod kube;
pub mod postgres;
mod text;

pub use text::{head_bytes, tail_bytes};

/// Errors from the ops tools. Each message says what to do.
#[derive(Debug, thiserror::Error)]
pub enum OpsError {
    /// Settings are missing (credentials, kube context…).
    #[error("{0}")]
    Config(String),
    /// The statement or request is not allowed.
    #[error("refused: {0}")]
    Refused(String),
    /// A name failed validation.
    #[error("invalid {kind} `{value}`: expected lowercase letters, digits, `-` and `.`")]
    InvalidName {
        /// What was named (`pod`, `container`).
        kind: &'static str,
        /// The value given.
        value: String,
    },
    /// The database reported an error.
    #[error("postgres: {0}")]
    Postgres(String),
    /// The operation took too long.
    #[error("timed out after {0}s")]
    Timeout(u64),
    /// `kubectl` is not installed.
    #[error("kubectl is not installed or not on PATH")]
    KubectlMissing,
    /// `kubectl` failed.
    #[error("kubectl: {0}")]
    Kubectl(String),
}

impl OpsError {
    /// A stable code for tool results (`CONFIG`, `REFUSED`, …).
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Config(_) => "CONFIG",
            Self::Refused(_) => "REFUSED",
            Self::InvalidName { .. } => "INVALID_NAME",
            Self::Postgres(_) => "DATABASE",
            Self::Timeout(_) => "TIMEOUT",
            Self::KubectlMissing => "KUBECTL_MISSING",
            Self::Kubectl(_) => "KUBECTL",
        }
    }
}
