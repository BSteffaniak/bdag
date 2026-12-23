#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Configuration types for `bdag`. Pure data: no I/O.
//!
//! A config names one or more Dagster environments ([`EnvProfile`]) plus
//! settings for the theme, the Dagster project source, and the assistant.

pub mod filters;

pub use filters::{DeclaredFilters, FilterScreen, SavedFilter};
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The whole configuration (after merging every source).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// The environment opened when none is given.
    pub default_env: Option<String>,
    /// Named Dagster environments.
    pub env: BTreeMap<String, EnvProfile>,
    /// Color theme name.
    pub theme: Option<String>,
    /// The Dagster project's source checkout (assistant working directory).
    pub source: SourceConfig,
    /// Assistant settings.
    pub assistant: AssistantConfig,
    /// UI behavior.
    pub ui: UiConfig,
    /// Key bindings by scope: `[keys.assets] x = "materialize"` binds `x`
    /// to the assets scope's `materialize` action; `""` unbinds a key. A
    /// key bound here replaces that action's default keys. `bdag config
    /// keys` lists every scope, action and default.
    pub keys: BTreeMap<String, BTreeMap<String, String>>,
    /// Saved filters declared here (`[filters.assets.<label>]`); bdag also
    /// reads them from `filters.toml` next to the config file.
    pub filters: DeclaredFilters,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            default_env: Some("local".to_owned()),
            env: default_envs(),
            theme: None,
            source: SourceConfig::default(),
            assistant: AssistantConfig::default(),
            ui: UiConfig::default(),
            keys: BTreeMap::new(),
            filters: DeclaredFilters::default(),
        }
    }
}

/// The built-in environment: a local `dg dev` on port 3000. Everything else
/// comes from config files.
#[must_use]
pub fn default_envs() -> BTreeMap<String, EnvProfile> {
    let mut envs = BTreeMap::new();
    envs.insert(
        "local".to_owned(),
        EnvProfile {
            url: "http://localhost:3000/graphql".to_owned(),
            tls_server_name: None,
            web_url: Some("http://localhost:3000".to_owned()),
            protected: false,
            read_only: false,
            kube_context: None,
            kube_namespace: None,
            postgres: None,
            databases: BTreeMap::new(),
        },
    );
    envs
}

/// One Dagster deployment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvProfile {
    /// The GraphQL endpoint, e.g. `https://host/graphql`.
    pub url: String,
    /// Verify the server certificate against this name instead of the URL
    /// host, for servers reached by a private name whose certificate is issued
    /// for another domain. The chain is still fully verified.
    #[serde(default)]
    pub tls_server_name: Option<String>,
    /// The web UI base URL, for "open in browser".
    #[serde(default)]
    pub web_url: Option<String>,
    /// Writes need the env name typed to confirm, and the header is red.
    #[serde(default)]
    pub protected: bool,
    /// Refuse every write in this env.
    #[serde(default)]
    pub read_only: bool,
    /// `kubectl` context for pod tools.
    #[serde(default)]
    pub kube_context: Option<String>,
    /// Kubernetes namespace of the Dagster release (default `dagster`).
    #[serde(default)]
    pub kube_namespace: Option<String>,
    /// Where the env's Postgres credentials come from (the default
    /// database of the assistant's SQL tool).
    #[serde(default)]
    pub postgres: Option<PostgresSource>,
    /// More databases the assistant's SQL tool can query by name (Dagster's
    /// own storage, a warehouse…).
    #[serde(default)]
    pub databases: BTreeMap<String, NamedDatabase>,
}

/// A database the assistant can query by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedDatabase {
    /// What it holds, for the assistant (`Dagster's run storage`).
    #[serde(default)]
    pub description: Option<String>,
    /// Where its credentials come from.
    pub postgres: PostgresSource,
}

impl EnvProfile {
    /// The databases the SQL tool can use: `default` (from `postgres`)
    /// first, then the named ones, each with its description.
    #[must_use]
    pub fn sql_databases(&self) -> Vec<(String, Option<String>, PostgresSource)> {
        let mut out: Vec<(String, Option<String>, PostgresSource)> = self
            .postgres
            .iter()
            .map(|p| {
                (
                    "default".to_owned(),
                    Some("the env's Postgres (`postgres` in bdag's config)".to_owned()),
                    p.clone(),
                )
            })
            .collect();
        out.extend(
            self.databases
                .iter()
                .map(|(name, db)| (name.clone(), db.description.clone(), db.postgres.clone())),
        );
        out
    }
}

impl EnvProfile {
    /// The web UI base: `web_url`, or the GraphQL URL without `/graphql`.
    #[must_use]
    pub fn web_base(&self) -> String {
        self.web_url.clone().unwrap_or_else(|| {
            self.url
                .trim_end_matches('/')
                .trim_end_matches("/graphql")
                .to_owned()
        })
    }

    /// The Kubernetes namespace (default `dagster`).
    #[must_use]
    pub fn namespace(&self) -> &str {
        self.kube_namespace.as_deref().unwrap_or("dagster")
    }
}

/// Where to read Postgres connection settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum PostgresSource {
    /// Prefixed variables: `{prefix}HOST{suffix}`, `{prefix}USER{suffix}`,
    /// `{prefix}PASSWORD{suffix}`, `{prefix}DATABASE{suffix}`, `{prefix}PORT{suffix}`.
    /// Unsuffixed variables fill in anything the suffixed ones lack.
    Env {
        /// Variable prefix, e.g. `APP_DB_`.
        prefix: String,
        /// Variable suffix, e.g. `_STAGING`.
        #[serde(default)]
        suffix: String,
    },
    /// A connection URL read from an environment variable.
    UrlEnv {
        /// The variable holding `postgres://...`.
        var: String,
    },
}

/// The Dagster project's source checkout.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SourceConfig {
    /// Path to the checkout (`~` allowed).
    pub path: Option<String>,
}

/// How the assistant reaches Bcode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BcodeRuntime {
    /// The installed Bcode when one is configured or on `PATH`, else embedded.
    #[default]
    Auto,
    /// Always the installed Bcode.
    Installed,
    /// Always the in-process Bcode.
    Embedded,
}

/// Assistant settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AssistantConfig {
    /// Turn the assistant off entirely.
    pub disabled: bool,
    /// Which Bcode to use.
    pub runtime: BcodeRuntime,
    /// An installed Bcode executable (`~` allowed).
    pub bcode: Option<String>,
    /// Notes about this deployment for the assistant (what assets, groups
    /// and code locations mean; conventions; what to watch out for).
    pub instructions: Option<String>,
    /// A file with more notes (`~` allowed), appended after `instructions`.
    pub instructions_file: Option<String>,
    /// Which of Bcode's own tools the assistant may use beside bdag's.
    pub tools: AssistantTools,
}

/// Groups of Bcode's tools the assistant may use (`[assistant.tools]`).
/// Every call is still subject to Bcode's permission policy: Bcode asks in
/// the panel before anything its rules don't allow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)] // independent switches, one config key each
pub struct AssistantTools {
    /// Read, list, find and grep files (the source checkout).
    pub file_reads: bool,
    /// Write and edit files.
    pub file_writes: bool,
    /// Run shell commands.
    pub shell: bool,
    /// Fetch and search the web.
    pub web: bool,
    /// Other Bcode tools by exact name (`git.clone`).
    pub extra: Vec<String>,
}

impl Default for AssistantTools {
    fn default() -> Self {
        Self {
            file_reads: true,
            file_writes: true,
            shell: true,
            web: true,
            extra: Vec::new(),
        }
    }
}

impl AssistantTools {
    /// The Bcode tool names these groups and `extra` select, sorted.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        let mut out: Vec<String> = [
            (
                self.file_reads,
                &[
                    "filesystem.read",
                    "filesystem.list",
                    "filesystem.find",
                    "filesystem.grep",
                    "filesystem.stat",
                    "filesystem.exists",
                ][..],
            ),
            (
                self.file_writes,
                &[
                    "filesystem.write",
                    "filesystem.edit",
                    "filesystem.multi_edit",
                ][..],
            ),
            (self.shell, &["shell.run"][..]),
            (
                self.web,
                &["web.fetch", "web.search", "web.inspect", "web.status"][..],
            ),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .flat_map(|(_, names)| names.iter().map(|n| (*n).to_owned()))
        .chain(self.extra.iter().cloned())
        .collect();
        out.sort();
        out.dedup();
        out
    }
}

/// UI behavior.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiConfig {
    /// How soon, in seconds, changes on the visible screen should show.
    pub refresh_secs: u64,
    /// The same for an open run, when the server does not push its events.
    pub log_poll_secs: u64,
    /// Colors the terminal shows: detected from `NO_COLOR`, `COLORTERM`
    /// and `TERM` by default.
    pub color: ColorMode,
    /// Box drawing, dots and arrows, or plain ASCII: detected from the
    /// locale by default.
    pub glyphs: GlyphMode,
    /// A desktop notification (OSC 9) when a run you launched or opened
    /// finishes while the terminal is in the background.
    pub notify: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            refresh_secs: 15,
            log_poll_secs: 2,
            color: ColorMode::Auto,
            glyphs: GlyphMode::Auto,
            notify: true,
        }
    }
}

/// How many colors to use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorMode {
    /// Whatever the terminal says it supports.
    #[default]
    Auto,
    /// 24-bit color.
    #[serde(alias = "24bit")]
    Truecolor,
    /// The 256-color palette.
    #[serde(rename = "256")]
    Ansi256,
    /// The 16 ANSI colors.
    #[serde(rename = "16")]
    Ansi16,
    /// No color (emphasis by reverse video and bold).
    #[serde(alias = "mono", alias = "monochrome")]
    None,
}

/// Which characters to draw with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GlyphMode {
    /// Unicode unless the locale is not UTF-8 (or the Linux console).
    #[default]
    Auto,
    /// Box drawing, dots, arrows, Braille.
    Unicode,
    /// Plain ASCII only.
    Ascii,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_have_only_local() {
        let config = Config::default();
        assert_eq!(config.default_env.as_deref(), Some("local"));
        assert_eq!(config.env.len(), 1);
        assert_eq!(config.env["local"].web_base(), "http://localhost:3000");
    }

    #[test]
    fn parses_toml() {
        let config: Config = toml::from_str(
            r#"
            default_env = "local"
            [env.local]
            url = "http://localhost:3002/graphql"
            [env.staging]
            url = "https://dagster.staging.example.net/graphql"
            tls_server_name = "dagster.example.com"
            postgres = { source = "env", prefix = "APP_DB_", suffix = "_STAGING" }
            [env.staging.databases.dagster]
            description = "Dagster's run storage"
            postgres = { source = "url_env", var = "DAGSTER_PG_URL" }
            [source]
            path = "~/src/pipelines"
            [assistant]
            runtime = "embedded"
            "#,
        )
        .unwrap();
        assert_eq!(config.env["local"].web_base(), "http://localhost:3002");
        assert_eq!(config.assistant.runtime, BcodeRuntime::Embedded);
        assert!(matches!(
            config.env["staging"].postgres,
            Some(PostgresSource::Env { .. })
        ));
        assert!(
            config
                .assistant
                .tools
                .names()
                .contains(&"shell.run".to_owned())
        );
        let databases = config.env["staging"].sql_databases();
        let names: Vec<&str> = databases.iter().map(|d| d.0.as_str()).collect();
        assert_eq!(names, ["default", "dagster"]);
        assert_eq!(databases[1].1.as_deref(), Some("Dagster's run storage"));
    }
}
