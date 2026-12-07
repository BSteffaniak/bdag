//! Read-only Postgres queries for the assistant.
//!
//! * [`resolve`] reads connection settings from a [`PostgresSource`].
//! * [`check`] is the statement guard: one statement, starting with a read
//!   keyword, without known side-effecting functions.
//! * [`run_query`] runs it inside `BEGIN READ ONLY` with a statement
//!   timeout, through a cursor where possible so only the capped rows are
//!   fetched, and always rolls back.

use std::collections::BTreeSet;
use std::str::FromStr as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bdag_config_models::PostgresSource;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde::Serialize;
use tokio_postgres::SimpleQueryMessage;

use crate::OpsError;
use crate::text::truncate_chars;

/// Most rows returned by default.
pub const DEFAULT_MAX_ROWS: usize = 200;
/// Longest cell text by default (characters).
pub const DEFAULT_MAX_CELL_CHARS: usize = 500;
/// Default statement timeout.
pub const DEFAULT_STATEMENT_TIMEOUT: Duration = Duration::from_secs(30);
/// How long connecting may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// The cursor name used for capped fetches.
const CURSOR: &str = "bdag_ro_cursor";

/// How to use TLS (libpq's `sslmode` names).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SslMode {
    /// Plain TCP.
    Disable,
    /// TLS when the server offers it (no certificate verification), else
    /// plain. libpq's default.
    Prefer,
    /// TLS required, certificate not verified (libpq's `require`).
    Require,
    /// TLS required, certificate verified against the system roots.
    VerifyFull,
}

impl SslMode {
    /// Parse a libpq `sslmode` value.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "disable" | "allow" => Some(Self::Disable),
            "prefer" => Some(Self::Prefer),
            "require" => Some(Self::Require),
            "verify-ca" | "verify-full" | "verify_ca" | "verify_full" => Some(Self::VerifyFull),
            _ => None,
        }
    }
}

/// Resolved connection settings.
#[derive(Clone, PartialEq, Eq)]
pub struct PgCredentials {
    /// Host.
    pub host: String,
    /// Port.
    pub port: u16,
    /// User.
    pub user: String,
    /// Password, if any.
    pub password: Option<String>,
    /// Database.
    pub database: String,
    /// Schema put first on the `search_path`.
    pub schema: Option<String>,
    /// TLS mode.
    pub ssl: SslMode,
}

impl std::fmt::Debug for PgCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgCredentials")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "••••"))
            .field("database", &self.database)
            .field("schema", &self.schema)
            .field("ssl", &self.ssl)
            .finish()
    }
}

impl PgCredentials {
    /// `user@host:port/database`, for messages (no password).
    #[must_use]
    pub fn describe(&self) -> String {
        format!(
            "{}@{}:{}/{}",
            self.user, self.host, self.port, self.database
        )
    }
}

/// Resolve connection settings from `source`, reading variables through
/// `lookup` (the process environment, then the source checkout's `.env`).
///
/// For [`PostgresSource::Env`], each setting is `{prefix}{NAME}{suffix}`,
/// falling back to `{prefix}{NAME}`, for `HOST`, `USER`, `PASSWORD`,
/// `DATABASE` (or `NAME`), `PORT`, `SCHEMA` and `SSLMODE`; `PGSSLMODE` is the
/// last fallback for the TLS mode.
///
/// # Errors
///
/// * [`OpsError::Config`] when a required setting (host, user, database) or
///   the URL variable is missing, or a value does not parse
pub fn resolve(
    source: &PostgresSource,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<PgCredentials, OpsError> {
    match source {
        PostgresSource::Env { prefix, suffix } => resolve_env(prefix, suffix, lookup),
        PostgresSource::UrlEnv { var } => {
            let url = lookup(var).ok_or_else(|| {
                OpsError::Config(format!(
                    "{var} is not set (in the environment or the source checkout's .env)"
                ))
            })?;
            resolve_url(&url, lookup)
        }
    }
}

fn resolve_env(
    prefix: &str,
    suffix: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<PgCredentials, OpsError> {
    let get = |name: &str| {
        lookup(&format!("{prefix}{name}{suffix}")).or_else(|| lookup(&format!("{prefix}{name}")))
    };
    let missing = |name: &str| {
        OpsError::Config(format!(
            "{prefix}{name}{suffix} (or {prefix}{name}) is not set in the environment or \
             the source checkout's .env"
        ))
    };
    let port = match get("PORT") {
        Some(port) => port
            .trim()
            .parse()
            .map_err(|_| OpsError::Config(format!("{prefix}PORT{suffix} is not a port: {port}")))?,
        None => 5432,
    };
    let host = get("HOST").ok_or_else(|| missing("HOST"))?;
    let ssl = get("SSLMODE").or_else(|| lookup("PGSSLMODE")).map_or_else(
        || Ok(default_ssl(&host)),
        |mode| {
            SslMode::parse(&mode)
                .ok_or_else(|| OpsError::Config(format!("unknown sslmode `{mode}`")))
        },
    )?;
    Ok(PgCredentials {
        user: get("USER").ok_or_else(|| missing("USER"))?,
        password: get("PASSWORD"),
        database: get("DATABASE")
            .or_else(|| get("NAME"))
            .ok_or_else(|| missing("DATABASE"))?,
        schema: get("SCHEMA").filter(|schema| !schema.trim().is_empty()),
        port,
        host,
        ssl,
    })
}

/// Local servers rarely have TLS; everything else gets `prefer`.
fn default_ssl(host: &str) -> SslMode {
    if matches!(host, "localhost" | "127.0.0.1" | "::1") {
        SslMode::Disable
    } else {
        SslMode::Prefer
    }
}

fn resolve_url(
    url: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<PgCredentials, OpsError> {
    // Take `sslmode` out ourselves: tokio-postgres knows fewer modes.
    let (base, query) = url.split_once('?').unwrap_or((url, ""));
    let mut ssl = None;
    let mut kept = Vec::new();
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        match pair.split_once('=') {
            Some(("sslmode", value)) => {
                ssl = Some(
                    SslMode::parse(value)
                        .ok_or_else(|| OpsError::Config(format!("unknown sslmode `{value}`")))?,
                );
            }
            Some(("sslrootcert" | "sslcert" | "sslkey", _)) => {}
            _ => kept.push(pair),
        }
    }
    let cleaned = if kept.is_empty() {
        base.to_owned()
    } else {
        format!("{base}?{}", kept.join("&"))
    };
    let config = tokio_postgres::Config::from_str(&cleaned)
        .map_err(|e| OpsError::Config(format!("invalid Postgres URL: {e}")))?;
    let host = config
        .get_hosts()
        .iter()
        .find_map(|host| match host {
            tokio_postgres::config::Host::Tcp(name) => Some(name.clone()),
            #[cfg(unix)]
            tokio_postgres::config::Host::Unix(_) => None,
        })
        .ok_or_else(|| OpsError::Config("the Postgres URL has no TCP host".to_owned()))?;
    let ssl = ssl.unwrap_or_else(|| {
        lookup("PGSSLMODE")
            .and_then(|mode| SslMode::parse(&mode))
            .unwrap_or_else(|| default_ssl(&host))
    });
    Ok(PgCredentials {
        port: config.get_ports().first().copied().unwrap_or(5432),
        user: config
            .get_user()
            .map(str::to_owned)
            .ok_or_else(|| OpsError::Config("the Postgres URL has no user".to_owned()))?,
        password: config
            .get_password()
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned()),
        database: config
            .get_dbname()
            .map(str::to_owned)
            .ok_or_else(|| OpsError::Config("the Postgres URL has no database".to_owned()))?,
        schema: None,
        host,
        ssl,
    })
}

/// Environment variable names that hold Postgres secrets for `source`.
///
/// `PGPASSWORD`, the source's own password variables, every name among
/// `names` (the process's variable names) that contains `PASSWORD`, and a
/// URL variable (which embeds its password).
#[must_use]
pub fn secret_env_names<'a>(
    source: Option<&PostgresSource>,
    names: impl IntoIterator<Item = &'a str>,
) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = BTreeSet::from(["PGPASSWORD".to_owned()]);
    match source {
        Some(PostgresSource::Env { prefix, suffix }) => {
            out.insert(format!("{prefix}PASSWORD{suffix}"));
            out.insert(format!("{prefix}PASSWORD"));
        }
        Some(PostgresSource::UrlEnv { var }) => {
            out.insert(var.clone());
        }
        None => {}
    }
    for name in names {
        if name.to_ascii_uppercase().contains("PASSWORD") {
            out.insert(name.to_owned());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Statement guard
// ---------------------------------------------------------------------------

/// A statement that passed [`check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// The statement without trailing `;`, whitespace or comments.
    pub sql: String,
    /// Whether it can run through a cursor (`SELECT`, `WITH`, `VALUES`,
    /// `TABLE`); `SHOW` and `EXPLAIN` run directly.
    pub cursor: bool,
}

/// Functions refused even in a read-only transaction: they affect other
/// sessions or the server, or read its files.
const DENIED_FUNCTIONS: [&str; 12] = [
    "pg_terminate_backend",
    "pg_cancel_backend",
    "pg_reload_conf",
    "pg_rotate_logfile",
    "pg_promote",
    "set_config",
    "dblink",
    "dblink_exec",
    "lo_import",
    "lo_export",
    "pg_read_file",
    "pg_read_binary_file",
];

/// Check that `sql` is one read statement.
///
/// # Errors
///
/// * [`OpsError::Refused`] when it is empty, holds more than one statement,
///   has an unterminated quote or comment, does not start with `SELECT`,
///   `WITH`, `VALUES`, `TABLE`, `SHOW` or `EXPLAIN`, or calls a denied
///   function
pub fn check(sql: &str) -> Result<Checked, OpsError> {
    let code = mask(sql)?;
    // `code` has the same byte length as `sql`, with literals and comments
    // blanked; find the end of the last real token.
    let bytes = code.as_bytes();
    let mut end = 0;
    let mut seen_semicolon_after = false;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b';' {
            seen_semicolon_after = true;
        } else if !b.is_ascii_whitespace() {
            if seen_semicolon_after && end > 0 {
                return Err(OpsError::Refused(
                    "only one statement per call (found `;` between statements)".to_owned(),
                ));
            }
            seen_semicolon_after = false;
            end = i + 1;
        }
    }
    if end == 0 {
        return Err(OpsError::Refused("no statement".to_owned()));
    }
    while !sql.is_char_boundary(end) || !code.is_char_boundary(end) {
        end += 1;
    }
    let code = &code[..end];
    let words: Vec<String> = code
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let first = words.first().map_or("", String::as_str);
    let cursor = match first {
        "select" | "with" | "values" | "table" => true,
        "show" | "explain" => false,
        other => {
            return Err(OpsError::Refused(format!(
                "only read statements are allowed (SELECT, WITH, VALUES, TABLE, SHOW, \
                 EXPLAIN), not `{}`",
                other.to_ascii_uppercase()
            )));
        }
    };
    if let Some(denied) = words
        .iter()
        .find(|w| DENIED_FUNCTIONS.contains(&w.as_str()))
    {
        return Err(OpsError::Refused(format!("`{denied}` is not allowed")));
    }
    Ok(Checked {
        sql: sql[..end].to_owned(),
        cursor,
    })
}

/// `sql` with string literals, quoted identifiers' contents, dollar-quoted
/// bodies and comments replaced by spaces (byte length preserved).
fn mask(sql: &str) -> Result<String, OpsError> {
    let bytes = sql.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    while i < bytes.len() {
        let (from, to, keep_quotes) = match bytes[i] {
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                let end = bytes[i..]
                    .iter()
                    .position(|&b| b == b'\n')
                    .map_or(bytes.len(), |p| i + p);
                (i, end, false)
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => (i, block_comment_end(bytes, i)?, false),
            b'\'' => {
                let escapes = i > 0
                    && matches!(bytes[i - 1], b'e' | b'E')
                    && (i < 2 || !is_ident(bytes[i - 2]));
                (i, quoted_end(bytes, i, b'\'', escapes)?, true)
            }
            b'"' => {
                let end = quoted_end(bytes, i, b'"', false)?;
                // Keep the identifier visible as a neutral word.
                blank(&mut out, i, end);
                out[i] = b'x';
                i = end;
                continue;
            }
            b'$' if i == 0 || !is_ident(bytes[i - 1]) => {
                let Some(tag_end) = dollar_tag(bytes, i) else {
                    i += 1;
                    continue;
                };
                let tag = &sql[i..=tag_end];
                let body = tag_end + 1;
                let close = sql[body..]
                    .find(tag)
                    .ok_or_else(|| unterminated("dollar-quoted string"))?;
                (i, body + close + tag.len(), false)
            }
            _ => {
                i += 1;
                continue;
            }
        };
        if keep_quotes {
            blank(&mut out, from + 1, to - 1);
        } else {
            blank(&mut out, from, to);
        }
        i = to;
    }
    // Blanked ranges always cover whole characters, so this stays UTF-8; if
    // it somehow does not, an ASCII view of the same length is as good.
    Ok(String::from_utf8(out).unwrap_or_else(|error| {
        error
            .into_bytes()
            .iter()
            .map(|&b| if b.is_ascii() { b as char } else { 'x' })
            .collect()
    }))
    .inspect(|code: &String| debug_assert_eq!(code.len(), sql.len()))
}

fn unterminated(what: &str) -> OpsError {
    OpsError::Refused(format!("unterminated {what}"))
}

/// Replace `out[from..to]` with spaces.
fn blank(out: &mut [u8], from: usize, to: usize) {
    for b in &mut out[from..to] {
        *b = b' ';
    }
}

/// The end of the (nested) block comment starting at `start`.
fn block_comment_end(bytes: &[u8], start: usize) -> Result<usize, OpsError> {
    let mut i = start;
    let mut depth = 0usize;
    loop {
        if i + 1 >= bytes.len() {
            return Err(unterminated("comment"));
        }
        if bytes[i] == b'/' && bytes[i + 1] == b'*' {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return Ok(i);
            }
        } else {
            i += 1;
        }
    }
}

/// The end (after the closing quote) of the `quote`-quoted text starting at
/// `start`; doubled quotes (and backslashes when `escapes`) escape.
fn quoted_end(bytes: &[u8], start: usize, quote: u8, escapes: bool) -> Result<usize, OpsError> {
    let mut i = start + 1;
    loop {
        match bytes.get(i) {
            None => {
                return Err(unterminated(if quote == b'"' {
                    "quoted identifier"
                } else {
                    "string"
                }));
            }
            Some(b'\\') if escapes => i += 2,
            Some(&b) if b == quote && bytes.get(i + 1) == Some(&quote) => i += 2,
            Some(&b) if b == quote => return Ok(i + 1),
            Some(_) => i += 1,
        }
    }
}

/// The index of the closing `$` of a dollar-quote tag starting at `start`
/// (`$$`, `$tag$`; not a `$1` parameter).
fn dollar_tag(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start + 1).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let end = bytes[start + 1..]
        .iter()
        .position(|&b| !is_ident(b))
        .map(|p| start + 1 + p)?;
    (bytes[end] == b'$').then_some(end)
}

const fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

// ---------------------------------------------------------------------------
// Running
// ---------------------------------------------------------------------------

/// Limits for [`run_query`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryLimits {
    /// Most rows returned.
    pub max_rows: usize,
    /// Longest cell (characters).
    pub max_cell_chars: usize,
    /// Statement timeout.
    pub timeout: Duration,
}

impl Default for QueryLimits {
    fn default() -> Self {
        Self {
            max_rows: DEFAULT_MAX_ROWS,
            max_cell_chars: DEFAULT_MAX_CELL_CHARS,
            timeout: DEFAULT_STATEMENT_TIMEOUT,
        }
    }
}

/// A query's result as text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct QueryResult {
    /// Column names.
    pub columns: Vec<String>,
    /// Rows as text (`None` for NULL), capped.
    pub rows: Vec<Vec<Option<String>>>,
    /// More rows existed than were returned.
    pub truncated: bool,
    /// Wall time in milliseconds.
    pub elapsed_ms: u64,
}

/// Run one read-only statement.
///
/// # Errors
///
/// * [`OpsError::Refused`] when the statement fails [`check`]
/// * [`OpsError::Postgres`] when connecting or the query fails
/// * [`OpsError::Timeout`] when it takes longer than the limits allow
pub async fn run_query(
    credentials: &PgCredentials,
    sql: &str,
    limits: QueryLimits,
) -> Result<QueryResult, OpsError> {
    let checked = check(sql)?;
    let started = Instant::now();
    let client = connect(credentials).await?;
    let budget = limits.timeout + CONNECT_TIMEOUT;
    let result = tokio::time::timeout(budget, run_checked(&client, credentials, &checked, limits))
        .await
        .map_err(|_| OpsError::Timeout(budget.as_secs()))?;
    // Read-only either way; end the transaction before the connection goes.
    let _ = client.batch_execute("ROLLBACK").await;
    let mut result = result?;
    result.elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    Ok(result)
}

async fn run_checked(
    client: &tokio_postgres::Client,
    credentials: &PgCredentials,
    checked: &Checked,
    limits: QueryLimits,
) -> Result<QueryResult, OpsError> {
    let timeout_ms = limits.timeout.as_millis();
    let mut setup = format!(
        "BEGIN READ ONLY; SET LOCAL statement_timeout = {timeout_ms}; \
         SET LOCAL lock_timeout = 5000; \
         SET LOCAL idle_in_transaction_session_timeout = {};",
        timeout_ms * 2
    );
    if let Some(schema) = &credentials.schema {
        setup.push_str(" SET LOCAL search_path TO ");
        setup.push_str(&quote_ident(schema));
        setup.push_str(", public;");
    }
    client.batch_execute(&setup).await.map_err(pg_error)?;
    let messages = if checked.cursor {
        client
            .batch_execute(&format!(
                "DECLARE {CURSOR} NO SCROLL CURSOR FOR {}",
                checked.sql
            ))
            .await
            .map_err(pg_error)?;
        client
            .simple_query(&format!(
                "FETCH FORWARD {} FROM {CURSOR}",
                limits.max_rows + 1
            ))
            .await
            .map_err(pg_error)?
    } else {
        client.simple_query(&checked.sql).await.map_err(pg_error)?
    };
    Ok(collect(messages, limits))
}

fn collect(messages: Vec<SimpleQueryMessage>, limits: QueryLimits) -> QueryResult {
    let mut result = QueryResult::default();
    for message in messages {
        match message {
            SimpleQueryMessage::RowDescription(columns) => {
                if result.columns.is_empty() {
                    result.columns = columns.iter().map(|c| c.name().to_owned()).collect();
                }
            }
            SimpleQueryMessage::Row(row) => {
                if result.columns.is_empty() {
                    result.columns = row.columns().iter().map(|c| c.name().to_owned()).collect();
                }
                if result.rows.len() >= limits.max_rows {
                    result.truncated = true;
                    continue;
                }
                result.rows.push(
                    (0..row.len())
                        .map(|i| {
                            row.get(i)
                                .map(|text| truncate_chars(text, limits.max_cell_chars))
                        })
                        .collect(),
                );
            }
            _ => {}
        }
    }
    result
}

/// Connect with `credentials`' TLS mode.
///
/// # Errors
///
/// * [`OpsError::Postgres`] when the connection fails
/// * [`OpsError::Timeout`] when connecting takes too long
pub async fn connect(credentials: &PgCredentials) -> Result<tokio_postgres::Client, OpsError> {
    let mut config = tokio_postgres::Config::new();
    config
        .host(&credentials.host)
        .port(credentials.port)
        .user(&credentials.user)
        .dbname(&credentials.database)
        .application_name("bdag")
        .connect_timeout(CONNECT_TIMEOUT);
    if let Some(password) = &credentials.password {
        config.password(password);
    }
    let connecting = async {
        match credentials.ssl {
            SslMode::Disable => {
                config.ssl_mode(tokio_postgres::config::SslMode::Disable);
                let (client, connection) = config
                    .connect(tokio_postgres::NoTls)
                    .await
                    .map_err(pg_error)?;
                spawn_connection(connection);
                Ok(client)
            }
            mode => {
                config.ssl_mode(if mode == SslMode::Prefer {
                    tokio_postgres::config::SslMode::Prefer
                } else {
                    tokio_postgres::config::SslMode::Require
                });
                let tls = tokio_postgres_rustls::MakeRustlsConnect::new(tls_config(mode)?);
                let (client, connection) = config.connect(tls).await.map_err(pg_error)?;
                spawn_connection(connection);
                Ok(client)
            }
        }
    };
    tokio::time::timeout(CONNECT_TIMEOUT + Duration::from_secs(1), connecting)
        .await
        .map_err(|_| OpsError::Timeout(CONNECT_TIMEOUT.as_secs()))?
}

fn spawn_connection<S, T>(connection: tokio_postgres::Connection<S, T>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            log::debug!("postgres connection ended: {e}");
        }
    });
}

fn tls_config(mode: SslMode) -> Result<rustls::ClientConfig, OpsError> {
    if mode == SslMode::VerifyFull {
        return bdag_client::tls::client_config(None)
            .map_err(|e| OpsError::Config(format!("TLS setup failed: {e}")));
    }
    let provider = bdag_client::tls::provider();
    let config = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| OpsError::Config(format!("TLS setup failed: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(NoVerification { provider }))
        .with_no_client_auth();
    Ok(config)
}

/// libpq's `sslmode=require`/`prefer`: encrypt without verifying the
/// certificate (RDS's CA is not in the system roots). Signatures are still
/// checked so the handshake is well-formed.
#[derive(Debug)]
struct NoVerification {
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for NoVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[allow(clippy::needless_pass_by_value)] // Used as `map_err(pg_error)`.
fn pg_error(error: tokio_postgres::Error) -> OpsError {
    error.as_db_error().map_or_else(
        || OpsError::Postgres(error.to_string()),
        |db| {
            let mut text = format!("{}: {}", db.code().code(), db.message());
            if let Some(detail) = db.detail() {
                text.push_str(" (");
                text.push_str(detail);
                text.push(')');
            }
            if let Some(hint) = db.hint() {
                text.push_str(" hint: ");
                text.push_str(hint);
            }
            OpsError::Postgres(text)
        },
    )
}

/// Quote a Postgres identifier.
#[must_use]
pub fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn lookup(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: BTreeMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn env_source(suffix: &str) -> PostgresSource {
        PostgresSource::Env {
            prefix: "APP_DB_".to_owned(),
            suffix: suffix.to_owned(),
        }
    }

    #[test]
    fn suffixed_variables_win_and_unsuffixed_fill_gaps() {
        let vars = lookup(&[
            ("APP_DB_HOST_STAGING", "db.staging.example.com"),
            ("APP_DB_HOST", "db.example.com"),
            ("APP_DB_USER", "reader"),
            ("APP_DB_PASSWORD_STAGING", "stagingpass"),
            ("APP_DB_DATABASE", "warehouse"),
            ("APP_DB_PORT_STAGING", "6543"),
            ("APP_DB_SCHEMA", "reporting"),
        ]);
        let creds = resolve(&env_source("_STAGING"), &vars).unwrap();
        assert_eq!(creds.host, "db.staging.example.com");
        assert_eq!(creds.user, "reader");
        assert_eq!(creds.password.as_deref(), Some("stagingpass"));
        assert_eq!(creds.database, "warehouse");
        assert_eq!(creds.port, 6543);
        assert_eq!(creds.schema.as_deref(), Some("reporting"));
        assert_eq!(creds.ssl, SslMode::Prefer);
        assert!(!format!("{creds:?}").contains("stagingpass"));
        assert_eq!(
            creds.describe(),
            "reader@db.staging.example.com:6543/warehouse"
        );

        let prod = resolve(&env_source(""), &vars).unwrap();
        assert_eq!(prod.host, "db.example.com");
        assert_eq!(prod.port, 5432);
        assert_eq!(prod.password, None);
    }

    #[test]
    fn missing_and_bad_settings_say_which() {
        let error = resolve(&env_source("_STAGING"), &lookup(&[("APP_DB_USER", "u")])).unwrap_err();
        assert!(error.to_string().contains("APP_DB_HOST_STAGING"), "{error}");
        let error = resolve(
            &env_source(""),
            &lookup(&[
                ("APP_DB_HOST", "h"),
                ("APP_DB_USER", "u"),
                ("APP_DB_DATABASE", "d"),
                ("APP_DB_PORT", "abc"),
            ]),
        )
        .unwrap_err();
        assert!(error.to_string().contains("not a port"), "{error}");
    }

    #[test]
    fn sslmode_and_local_defaults() {
        let base = [
            ("APP_DB_HOST", "localhost"),
            ("APP_DB_USER", "u"),
            ("APP_DB_NAME", "d"),
        ];
        let creds = resolve(&env_source(""), &lookup(&base)).unwrap();
        assert_eq!(creds.ssl, SslMode::Disable);
        assert_eq!(creds.database, "d");
        let mut vars = base.to_vec();
        vars.push(("PGSSLMODE", "verify-full"));
        let creds = resolve(&env_source(""), &lookup(&vars)).unwrap();
        assert_eq!(creds.ssl, SslMode::VerifyFull);
        vars.push(("APP_DB_SSLMODE", "require"));
        let creds = resolve(&env_source(""), &lookup(&vars)).unwrap();
        assert_eq!(creds.ssl, SslMode::Require);
    }

    #[test]
    fn url_sources_parse_and_keep_sslmode() {
        let source = PostgresSource::UrlEnv {
            var: "PG_URL".to_owned(),
        };
        let creds = resolve(
            &source,
            &lookup(&[(
                "PG_URL",
                "postgres://reader:s3cret@db.example.com:5433/warehouse?sslmode=verify-full&application_name=x",
            )]),
        )
        .unwrap();
        assert_eq!(creds.host, "db.example.com");
        assert_eq!(creds.port, 5433);
        assert_eq!(creds.user, "reader");
        assert_eq!(creds.password.as_deref(), Some("s3cret"));
        assert_eq!(creds.database, "warehouse");
        assert_eq!(creds.ssl, SslMode::VerifyFull);
        assert!(resolve(&source, &lookup(&[])).is_err());
    }

    #[test]
    fn secret_names_cover_password_variables() {
        let names = secret_env_names(
            Some(&env_source("_STAGING")),
            [
                "OTHER_DB_PASSWORD_PROD",
                "HOME",
                "MY_PASSWORD_THING",
                "PGPASSFILE",
            ],
        );
        for name in [
            "APP_DB_PASSWORD",
            "APP_DB_PASSWORD_STAGING",
            "PGPASSWORD",
            "OTHER_DB_PASSWORD_PROD",
            "MY_PASSWORD_THING",
        ] {
            assert!(names.contains(name), "{name}: {names:?}");
        }
        assert!(!names.contains("HOME"));
        assert!(!names.contains("PGPASSFILE"));
        let names = secret_env_names(
            Some(&PostgresSource::UrlEnv {
                var: "DATABASE_URL".to_owned(),
            }),
            [],
        );
        assert!(names.contains("DATABASE_URL"));
    }

    #[test]
    fn guard_accepts_single_reads() {
        let checked = check("  SELECT 1;  -- trailing\n").unwrap();
        assert_eq!(checked.sql, "  SELECT 1");
        assert!(checked.cursor);
        assert!(
            check("with x as (select 1) select * from x")
                .unwrap()
                .cursor
        );
        assert!(check("(select 1)").unwrap().cursor);
        assert!(!check("EXPLAIN SELECT 1").unwrap().cursor);
        assert!(!check("show search_path").unwrap().cursor);
        // Semicolons inside literals, identifiers, comments and dollar
        // quotes don't split statements.
        check("select ';' as a, \"we;ird\" from t /* ; */ where b = $$;$$").unwrap();
        check("select E'it\\'s; ok'").unwrap();
        check("select $tag$ ; $tag$, $1").unwrap();
        check("select 'ünïcode;' -- ;\n").unwrap();
    }

    #[test]
    fn guard_refuses_writes_and_multiple_statements() {
        for sql in [
            "",
            "  ;  ",
            "-- only a comment",
            "select 1; select 2",
            "select 1; delete from t",
            "delete from t",
            "INSERT INTO t VALUES (1)",
            "update t set a = 1",
            "drop table t",
            "create table t (a int)",
            "set role admin",
            "copy t to '/tmp/x'",
            "select pg_terminate_backend(123)",
            "select set_config('x', 'y', false)",
            "select 'unterminated",
            "select /* unterminated",
            "select $$ unterminated",
        ] {
            assert!(check(sql).is_err(), "{sql:?} was accepted");
        }
        // Denied names inside literals are fine.
        check("select 'pg_terminate_backend'").unwrap();
    }

    #[test]
    fn rows_and_cells_are_capped() {
        let limits = QueryLimits {
            max_rows: 2,
            max_cell_chars: 3,
            timeout: Duration::from_secs(1),
        };
        // `SimpleQueryRow` cannot be built outside tokio-postgres; check the
        // empty case and the cell helper instead.
        let result = collect(Vec::new(), limits);
        assert_eq!(result.rows.len(), 0);
        assert!(!result.truncated);
        assert_eq!(truncate_chars("abcdef", limits.max_cell_chars), "abc…");
    }

    #[test]
    fn identifiers_are_quoted() {
        assert_eq!(quote_ident("silver"), "\"silver\"");
        assert_eq!(quote_ident("we\"ird"), "\"we\"\"ird\"");
    }
}
