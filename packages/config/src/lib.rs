#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Configuration loading for `bdag`, composed with `bmux_config_composition`.
//!
//! Layers, lowest first:
//!
//! 1. Built-in defaults (only a `local` env).
//! 2. The user file, `~/.config/bdag/config.toml` (or `$BDAG_CONFIG`).
//! 3. Fragments: every `*.toml` in `config.d/` next to the user file, in
//!    filename order. Generated or shared settings (an organization's envs,
//!    assistant notes) can live in their own files.
//! 4. A project file, `./bdag.toml`, which is *restricted*: it may set only
//!    [`PROJECT_KEYS`]. Anything that changes where requests go or which
//!    programs run (URLs, TLS names, credentials, the Bcode binary) is
//!    ignored with a warning, so a checked-out repo can't redirect bdag.
//! 5. Explicit files (`--config`, repeatable), in order.
//!
//! `filters.toml` next to the user file declares saved filters
//! (`[assets.<label>]`, `[runs.<label>]`); it is read as the `[filters]`
//! table of a layer right after `config.d/`. Filters may also be declared
//! under `[filters]` in any config file, the project file included.
//!
//! Tables merge recursively and scalars and arrays replace, so
//! `[env.local] read_only = true` in any later layer keeps the built-in local
//! URL.

use std::path::{Path, PathBuf};

pub use bdag_config_models::{
    AssistantConfig, BcodeRuntime, ColorMode, Config, DeclaredFilters, EnvProfile, FilterScreen,
    GlyphMode, PostgresSource, SavedFilter, SourceConfig, UiConfig, default_envs, filters,
};
use bmux_config_composition::{
    DecodeDetail, Layer, LoadContext, Loader, PathSegment, Requirement, TomlCodec,
};
use toml::Table;

/// The user config file's environment override.
pub const CONFIG_ENV: &str = "BDAG_CONFIG";

/// The fragments directory, next to the user config file.
pub const FRAGMENTS_DIR: &str = "config.d";

/// The project file name, looked up in the current directory.
pub const PROJECT_FILE: &str = "bdag.toml";

/// Top-level keys a project file may set.
pub const PROJECT_KEYS: [&str; 5] = ["default_env", "theme", "ui", "source", "filters"];

/// Declared saved filters, next to the user config file.
pub const FILTERS_FILE: &str = "filters.toml";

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
    /// A layer could not be read or parsed.
    #[error("{origin}: {kind}{location}")]
    Layer {
        /// The file or layer.
        origin: String,
        /// What went wrong.
        kind: String,
        /// ` at line L, column C` for syntax errors.
        location: String,
    },
    /// A value has the wrong shape.
    #[error("{origin}: invalid value at `{key}`: {detail}")]
    Decode {
        /// The file or layer that set it.
        origin: String,
        /// Dotted key path.
        key: String,
        /// What is wrong.
        detail: String,
    },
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
    /// Resolve an environment: `name`, else `default_env`, else `local`.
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

/// Which layers to load.
#[derive(Debug, Clone, Default)]
pub struct LoadOptions {
    /// The user file (`None` skips it).
    pub user: Option<PathBuf>,
    /// The fragments directory (`None` skips it).
    pub fragments: Option<PathBuf>,
    /// Declared saved filters (`None` skips it).
    pub filters: Option<PathBuf>,
    /// The project file (`None` skips it).
    pub project: Option<PathBuf>,
    /// Explicit files, applied last in order; each must exist.
    pub explicit: Vec<PathBuf>,
}

impl LoadOptions {
    /// The standard layers: user file, its `config.d/`, `./bdag.toml`, and
    /// `explicit`.
    ///
    /// # Errors
    ///
    /// * [`ConfigError::NoConfigDir`] if no config directory can be determined
    pub fn standard(explicit: Vec<PathBuf>) -> Result<Self, ConfigError> {
        let user = user_config_path()?;
        let fragments = user.parent().map(|dir| dir.join(FRAGMENTS_DIR));
        let filters = user.parent().map(|dir| dir.join(FILTERS_FILE));
        Ok(Self {
            user: Some(user),
            fragments,
            filters,
            project: std::env::current_dir().ok().map(|d| d.join(PROJECT_FILE)),
            explicit,
        })
    }
}

/// Load the standard layers.
///
/// # Errors
///
/// * [`ConfigError`] if a file exists but cannot be read or parsed, or the
///   merged result is invalid
pub fn load() -> Result<Loaded, ConfigError> {
    load_with(&LoadOptions::standard(Vec::new())?)
}

/// Load a user file and a project file (missing files are skipped).
///
/// # Errors
///
/// * [`ConfigError`] as for [`load`]
pub fn load_from(user: Option<&Path>, project: Option<&Path>) -> Result<Loaded, ConfigError> {
    load_with(&LoadOptions {
        user: user.map(Path::to_owned),
        fragments: None,
        filters: None,
        project: project.map(Path::to_owned),
        explicit: Vec::new(),
    })
}

/// Load the layers `options` names.
///
/// # Errors
///
/// * [`ConfigError`] if a file cannot be read or parsed, an explicit file
///   is missing, or the merged result is invalid
#[allow(clippy::too_many_lines)] // every layer, in order, in one place
pub fn load_with(options: &LoadOptions) -> Result<Loaded, ConfigError> {
    let defaults =
        toml::to_string(&Config::default()).map_err(|e| ConfigError::Invalid(e.to_string()))?;
    let mut builder = Loader::builder().layer("built-in defaults", Layer::Text(defaults));
    let mut warnings = Vec::new();

    if let Some(user) = &options.user {
        let requirement = if std::env::var_os(CONFIG_ENV).is_some() {
            Requirement::Required
        } else {
            Requirement::Optional
        };
        builder = builder.layer(
            "user config",
            Layer::File {
                path: user.clone(),
                requirement,
            },
        );
    }
    if let Some(fragments) = &options.fragments {
        builder = builder.layer(
            "config.d",
            Layer::Fragments {
                directory: fragments.clone(),
                extension: "toml".to_owned(),
                requirement: Requirement::Optional,
            },
        );
    }
    let mut extra_sources = Vec::new();
    if let Some(path) = &options.filters
        && let Some(text) = filters_layer(path)?
    {
        builder = builder.layer(path.display().to_string(), Layer::Text(text));
        extra_sources.push(path.clone());
    }
    if let Some(project) = &options.project
        && let Some(text) = restricted_project(project, options.user.as_deref(), &mut warnings)?
    {
        builder = builder.layer(project.display().to_string(), Layer::Text(text));
    }
    for (i, path) in options.explicit.iter().enumerate() {
        if !path.is_file() {
            return Err(ConfigError::Read {
                path: path.clone(),
                source: std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"),
            });
        }
        builder = builder.layer(
            format!("--config #{}", i + 1),
            Layer::File {
                path: path.clone(),
                requirement: Requirement::Required,
            },
        );
    }

    let names = |sources: &[bmux_config_composition::Source],
                 id: Option<bmux_config_composition::SourceId>| {
        id.and_then(|id| sources.iter().find(|s| s.id == id))
            .map_or_else(
                || "configuration".to_owned(),
                |s| {
                    s.path
                        .as_ref()
                        .map_or_else(|| s.layer.clone(), |p| p.display().to_string())
                },
            )
    };
    let layer_error = |e: bmux_config_composition::Error,
                       sources: &[bmux_config_composition::Source]| {
        ConfigError::Layer {
            origin: names(sources, e.source),
            kind: format!("{:?}", e.kind),
            location: e
                .location
                .map_or_default(|l| format!(" at line {}, column {}", l.line, l.column)),
        }
    };
    let loader = builder.build().map_err(|e| layer_error(e, &[]))?;
    let cwd = std::env::current_dir().map_err(|source| ConfigError::Read {
        path: PathBuf::from("."),
        source,
    })?;
    let context =
        LoadContext::new(cwd, std::env::vars().collect()).map_err(|e| layer_error(e, &[]))?;
    let captured = loader.capture(&context).map_err(|e| layer_error(e, &[]))?;
    let sources = captured.sources().to_vec();
    let resolved = captured
        .resolve(&TomlCodec)
        .map_err(|e| layer_error(e, &sources))?;
    let config: Config = resolved
        .decode_located()
        .map_err(|failure| ConfigError::Decode {
            origin: names(&sources, failure.error.source),
            key: dotted(&failure.path),
            detail: describe(&failure.detail),
        })?;
    validate(&config)?;
    let mut sources: Vec<PathBuf> = sources.iter().filter_map(|s| s.path.clone()).collect();
    sources.extend(extra_sources);
    Ok(Loaded {
        config,
        sources,
        warnings,
    })
}

/// `filters.toml` as a layer: its tables become the `[filters]` table.
fn filters_layer(path: &Path) -> Result<Option<String>, ConfigError> {
    let Some(table) = read_table(path)? else {
        return Ok(None);
    };
    let mut wrapped = Table::new();
    wrapped.insert("filters".to_owned(), toml::Value::Table(table));
    toml::to_string(&wrapped)
        .map(Some)
        .map_err(|e| ConfigError::Invalid(e.to_string()))
}

/// The project file's text with keys outside [`PROJECT_KEYS`] removed.
fn restricted_project(
    path: &Path,
    user: Option<&Path>,
    warnings: &mut Vec<String>,
) -> Result<Option<String>, ConfigError> {
    let Some(mut table) = read_table(path)? else {
        return Ok(None);
    };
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
    toml::to_string(&table)
        .map(Some)
        .map_err(|e| ConfigError::Invalid(e.to_string()))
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

fn dotted(path: &[PathSegment]) -> String {
    let mut out = String::new();
    for segment in path {
        match segment {
            PathSegment::Key(key) => {
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(key);
            }
            PathSegment::Index(i) => {
                out.push('[');
                out.push_str(&i.to_string());
                out.push(']');
            }
        }
    }
    if out.is_empty() {
        out.push_str("<root>");
    }
    out
}

fn describe(detail: &DecodeDetail) -> String {
    match detail {
        DecodeDetail::UnknownField { field, expected } => {
            format!("unknown field `{field}`, expected one of {expected:?}")
        }
        DecodeDetail::MissingField { field } => format!("missing field `{field}`"),
        DecodeDetail::InvalidType { expected } => format!("invalid type, expected {expected}"),
        DecodeDetail::InvalidValue { expected } => format!("invalid value, expected {expected}"),
        DecodeDetail::UnknownVariant { expected } => {
            format!("unknown variant, expected one of {expected:?}")
        }
        _ => "invalid value".to_owned(),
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
    if let Some(problem) = config.filters.invalid_labels().first() {
        return Err(ConfigError::Invalid(format!("saved filter {problem}")));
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
# Every *.toml in config.d/ next to this file is applied after it, in
# filename order, and `bdag --config FILE` after those.

default_env = "local"
# theme = "nord"   # pins a palette; otherwise bdag follows bcode's (`T` picks)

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
# instructions = "What this deployment's groups and code locations mean."
# instructions_file = "~/.config/bdag/assistant.md"

# Every key is rebindable: `bdag config keys` lists the scopes, actions and
# defaults. A key bound to an action replaces its defaults; "" unbinds.
# [keys.assets]
# x = "materialize"
# [keys.global]
# "ctrl+w m" = "pane-maximize"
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
    fn fragments_and_explicit_files_compose_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("config.toml");
        std::fs::write(&user, "default_env = \"staging\"\n").unwrap();
        let fragments = dir.path().join(FRAGMENTS_DIR);
        std::fs::create_dir_all(&fragments).unwrap();
        std::fs::write(
            fragments.join("10-envs.toml"),
            "[env.staging]\nurl = \"https://dagster.staging.example.com/graphql\"\n\
             [env.prod]\nurl = \"https://dagster.example.com/graphql\"\n",
        )
        .unwrap();
        std::fs::write(
            fragments.join("20-prod.toml"),
            "[env.prod]\nprotected = true\n",
        )
        .unwrap();
        std::fs::write(fragments.join("notes.txt"), "not toml").unwrap();
        let explicit = dir.path().join("extra.toml");
        std::fs::write(&explicit, "[env.staging]\nread_only = true\n").unwrap();
        let loaded = load_with(&LoadOptions {
            user: Some(user),
            fragments: Some(fragments),
            filters: None,
            project: None,
            explicit: vec![explicit],
        })
        .unwrap();
        let (name, staging) = loaded.env(None).unwrap();
        assert_eq!(name, "staging");
        assert!(staging.read_only);
        assert!(staging.url.contains("staging.example.com"));
        let (_, prod) = loaded.env(Some("prod")).unwrap();
        assert!(prod.protected);
        assert!(prod.url.contains("dagster.example.com"));
        assert!(loaded.config.env.contains_key("local"));
    }

    #[test]
    fn decode_errors_name_the_file_and_key() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("config.toml");
        std::fs::write(&user, "[env.local]\nprotected = \"yes\"\n").unwrap();
        let err = load_from(Some(&user), None).unwrap_err().to_string();
        assert!(err.contains("env.local.protected"), "{err}");
        assert!(err.contains("config.toml"), "{err}");
    }

    #[test]
    fn missing_explicit_file_is_an_error() {
        let err = load_with(&LoadOptions {
            explicit: vec![PathBuf::from("/nonexistent/bdag.toml")],
            ..LoadOptions::default()
        })
        .unwrap_err();
        assert!(matches!(err, ConfigError::Read { .. }));
    }

    #[test]
    fn filters_come_from_filters_toml_and_any_layer() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("config.toml");
        std::fs::write(&user, "[filters.runs.mine]\nfilter = \"failure\"\n").unwrap();
        let filters = dir.path().join("filters.toml");
        std::fs::write(
            &filters,
            "[assets.stale]\nfilter = \"materialized:>20h\"\ndescription = \"behind\"\n",
        )
        .unwrap();
        let project = dir.path().join("bdag.toml");
        std::fs::write(
            &project,
            "[filters.assets.team]\nfilter = \"owner:team\"\nenvs = [\"prod\"]\n",
        )
        .unwrap();
        let loaded = load_with(&LoadOptions {
            user: Some(user),
            fragments: None,
            filters: Some(filters.clone()),
            project: Some(project),
            explicit: Vec::new(),
        })
        .unwrap();
        let f = &loaded.config.filters;
        assert_eq!(f.assets["stale"].filter, "materialized:>20h");
        assert_eq!(f.assets["stale"].description.as_deref(), Some("behind"));
        assert!(!f.assets["team"].applies_to("dev"));
        assert_eq!(f.runs["mine"].filter, "failure");
        assert!(loaded.sources.contains(&filters), "watched");
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    }

    #[test]
    fn bad_filter_labels_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("config.toml");
        std::fs::write(&user, "[filters.assets.\" x\"]\nfilter = \"a\"\n").unwrap();
        let err = load_from(Some(&user), None).unwrap_err().to_string();
        assert!(err.contains("saved filter"), "{err}");
    }

    #[test]
    fn starter_config_parses() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("config.toml");
        std::fs::write(&user, starter_config()).unwrap();
        assert!(load_from(Some(&user), None).is_ok());
    }
}
