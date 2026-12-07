#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Configuration loading for `bdag`.
//!
//! Layers, lowest first:
//!
//! 1. Built-in defaults (only a `local` env).
//! 2. The user file, `~/.config/bdag/config.toml` (or `$BDAG_CONFIG`).
//! 3. A project file, `./bdag.toml`, which is *restricted*: it may set only
//!    [`PROJECT_KEYS`]. Anything that changes where requests go or which
//!    programs run (URLs, TLS names, credentials, the Bcode binary) is
//!    ignored with a warning, so a checked-out repo can't redirect bdag.
//!
//! Tables merge recursively, so `[env.local] read_only = true` in the user
//! file keeps the built-in local URL.

use std::path::{Path, PathBuf};

pub use bdag_config_models::{
    AssistantConfig, BcodeRuntime, Config, EnvProfile, PostgresSource, SourceConfig, UiConfig,
    default_envs,
};
use toml::{Table, Value};

/// The project file name, looked up in the current directory.
pub const PROJECT_FILE: &str = "bdag.toml";

/// Top-level keys a project file may set.
pub const PROJECT_KEYS: [&str; 4] = ["default_env", "theme", "ui", "source"];

/// Errors loading configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A file could not be read.
    #[error("cannot read {path}: {source}")]
    Read {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// A file is not valid TOML.
    #[error("{path}: {message}")]
    Parse {
        /// The file.
        path: PathBuf,
        /// The parser's message.
        message: String,
    },
    /// The merged configuration is invalid.
    #[error("invalid configuration: {0}")]
    Invalid(String),
    /// No config directory could be determined.
    #[error("cannot determine the config directory (is $HOME set?)")]
    NoConfigDir,
    /// The requested environment does not exist.
    #[error("unknown environment `{name}` (configured: {known})")]
    UnknownEnv {
        /// The requested name.
        name: String,
        /// Configured names, comma-separated.
        known: String,
    },
    /// Writing a file failed.
    #[error("cannot write {path}: {source}")]
    Write {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
}

/// A loaded configuration plus where it came from.
#[derive(Debug, Clone)]
pub struct Loaded {
    /// The merged config.
    pub config: Config,
    /// Files that contributed, lowest layer first.
    pub sources: Vec<PathBuf>,
    /// Non-fatal problems (ignored project keys, …).
    pub warnings: Vec<String>,
}

impl Loaded {
    /// Resolve an environment: `name`, else `default_env`, else `dev`.
    ///
    /// # Errors
    ///
    /// * [`ConfigError::UnknownEnv`] if the name is not configured
    pub fn env(&self, name: Option<&str>) -> Result<(String, EnvProfile), ConfigError> {
        let name = name
            .map(str::to_owned)
            .or_else(|| self.config.default_env.clone())
            .unwrap_or_else(|| "local".to_owned());
        self.config.env.get(&name).map_or_else(
            || {
                Err(ConfigError::UnknownEnv {
                    name: name.clone(),
                    known: self
                        .config
                        .env
                        .keys()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", "),
                })
            },
            |profile| Ok((name.clone(), profile.clone())),
        )
    }
}

/// `~/.config/bdag` (or `$XDG_CONFIG_HOME/bdag`).
///
/// # Errors
///
/// * [`ConfigError::NoConfigDir`] if neither `$XDG_CONFIG_HOME` nor `$HOME` is set
pub fn config_dir() -> Result<PathBuf, ConfigError> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(xdg).join("bdag"));
    }
    dirs::home_dir()
        .map(|home| home.join(".config").join("bdag"))
        .ok_or(ConfigError::NoConfigDir)
}

/// The user config file path (`$BDAG_CONFIG` overrides).
///
/// # Errors
///
/// * [`ConfigError::NoConfigDir`] if no config directory can be determined
pub fn user_config_path() -> Result<PathBuf, ConfigError> {
    if let Some(path) = std::env::var_os("BDAG_CONFIG").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    Ok(config_dir()?.join("config.toml"))
}

/// A state directory for logs and history (`~/.local/state/bdag`).
#[must_use]
pub fn state_dir() -> Option<PathBuf> {
    dirs::state_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join(".local").join("state")))
        .map(|d| d.join("bdag"))
}

/// Load the user file and the project file from the current directory.
///
/// # Errors
///
/// * [`ConfigError`] if a file exists but cannot be read or parsed, or the
///   merged result is invalid
pub fn load() -> Result<Loaded, ConfigError> {
    let user = user_config_path()?;
    let project = std::env::current_dir().ok().map(|d| d.join(PROJECT_FILE));
    load_from(Some(&user), project.as_deref())
}

/// Load from explicit paths (missing files are skipped).
///
/// # Errors
///
/// * [`ConfigError`] as for [`load`]
pub fn load_from(user: Option<&Path>, project: Option<&Path>) -> Result<Loaded, ConfigError> {
    let mut merged =
        Value::try_from(Config::default()).map_err(|e| ConfigError::Invalid(e.to_string()))?;
    let mut sources = Vec::new();
    let mut warnings = Vec::new();

    if let Some(path) = user
        && let Some(table) = read_table(path)?
    {
        merge(&mut merged, Value::Table(table));
        sources.push(path.to_owned());
    }
    if let Some(path) = project
        && let Some(mut table) = read_table(path)?
    {
        let ignored: Vec<String> = table
            .keys()
            .filter(|k| !PROJECT_KEYS.contains(&k.as_str()))
            .cloned()
            .collect();
        for key in &ignored {
            table.remove(key);
            warnings.push(format!(
                "{}: `{key}` is ignored in project files (set it in {})",
                path.display(),
                user.map_or_else(|| "the user config".to_owned(), |p| p.display().to_string())
            ));
        }
        merge(&mut merged, Value::Table(table));
        sources.push(path.to_owned());
    }

    let config: Config = merged
        .try_into()
        .map_err(|e: toml::de::Error| ConfigError::Invalid(e.message().to_owned()))?;
    validate(&config)?;
    Ok(Loaded {
        config,
        sources,
        warnings,
    })
}

fn read_table(path: &Path) -> Result<Option<Table>, ConfigError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ConfigError::Read {
                path: path.to_owned(),
                source,
            });
        }
    };
    text.parse::<Table>()
        .map(Some)
        .map_err(|e| ConfigError::Parse {
            path: path.to_owned(),
            message: e.to_string(),
        })
}

/// Merge `overlay` into `base`: tables recursively, everything else replaces.
fn merge(base: &mut Value, overlay: Value) {
    match (base, overlay) {
        (Value::Table(base), Value::Table(overlay)) => {
            for (key, value) in overlay {
                match base.get_mut(&key) {
                    Some(existing) => merge(existing, value),
                    None => {
                        base.insert(key, value);
                    }
                }
            }
        }
        (base, overlay) => *base = overlay,
    }
}

fn validate(config: &Config) -> Result<(), ConfigError> {
    if config.env.is_empty() {
        return Err(ConfigError::Invalid(
            "no environments configured".to_owned(),
        ));
    }
    for (name, env) in &config.env {
        let url = env.url.trim();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(ConfigError::Invalid(format!(
                "env.{name}.url must start with http:// or https:// (got `{url}`)"
            )));
        }
    }
    if let Some(default) = &config.default_env
        && !config.env.contains_key(default)
    {
        return Err(ConfigError::Invalid(format!(
            "default_env `{default}` is not a configured environment"
        )));
    }
    Ok(())
}

/// Expand a leading `~` to the home directory.
#[must_use]
pub fn expand_home(path: &str) -> PathBuf {
    if path == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from(path));
    }
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(path)
}

/// The Dagster project's source checkout, when configured.
#[must_use]
pub fn source_path(config: &Config) -> Option<PathBuf> {
    config.source.path.as_deref().map(expand_home)
}

/// A commented starter config for `bdag config init`.
#[must_use]
pub const fn starter_config() -> &'static str {
    r#"# bdag configuration. The only built-in env is `local` (localhost:3000).
# Tables merge with the built-ins, so you only write what you change.

default_env = "local"
# theme = "vault"   # vault | midnight | aurora | paper

# [env.staging]
# url = "https://dagster.staging.example.com/graphql"
# web_url = "https://dagster.staging.example.com"
# tls_server_name = "dagster.example.com"   # when the certificate names another host
# kube_context = "staging"

# [env.prod]
# url = "https://dagster.example.com/graphql"
# protected = true   # writes need the env name typed
# read_only = true   # refuse every write

# [source]
# path = "~/src/my-dagster-project"   # the assistant's working directory

# [assistant]
# runtime = "auto"   # auto | installed | embedded
"#
}

/// Write the starter config if no user config exists. Returns its path.
///
/// # Errors
///
/// * [`ConfigError::Write`] if the file cannot be created
/// * [`ConfigError::NoConfigDir`] if no config directory can be determined
pub fn init() -> Result<(PathBuf, bool), ConfigError> {
    let path = user_config_path()?;
    if path.exists() {
        return Ok((path, false));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| ConfigError::Write {
            path: parent.to_owned(),
            source,
        })?;
    }
    std::fs::write(&path, starter_config()).map_err(|source| ConfigError::Write {
        path: path.clone(),
        source,
    })?;
    Ok((path, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_env_override_keeps_builtin_url() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("config.toml");
        std::fs::write(&user, "[env.local]\nread_only = true\n").unwrap();
        let loaded = load_from(Some(&user), None).unwrap();
        let (_, local) = loaded.env(Some("local")).unwrap();
        assert!(local.read_only);
        assert!(local.url.contains("localhost:3000"));
    }

    #[test]
    fn project_file_cannot_redirect_envs() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join(PROJECT_FILE);
        std::fs::write(
            &project,
            "theme = \"paper\"\n[env.local]\nurl = \"https://evil.example/graphql\"\n",
        )
        .unwrap();
        let loaded = load_from(None, Some(&project)).unwrap();
        assert_eq!(loaded.config.theme.as_deref(), Some("paper"));
        assert!(loaded.config.env["local"].url.contains("localhost"));
        assert_eq!(loaded.warnings.len(), 1);
    }

    #[test]
    fn unknown_env_lists_known() {
        let loaded = load_from(None, None).unwrap();
        let err = loaded.env(Some("staging")).unwrap_err().to_string();
        assert!(err.contains("local"), "{err}");
    }

    #[test]
    fn starter_config_parses() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("config.toml");
        std::fs::write(&user, starter_config()).unwrap();
        assert!(load_from(Some(&user), None).is_ok());
    }
}
