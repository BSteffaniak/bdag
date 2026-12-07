//! A minimal `.env` reader: `KEY=VALUE` lines, `#` comments, optional
//! `export `, and single or double quotes. No interpolation.

use std::collections::BTreeMap;
use std::path::Path;

/// Parse `.env` text.
#[must_use]
pub fn parse(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        out.insert(key.to_owned(), unquote(value.trim()));
    }
    out
}

fn unquote(value: &str) -> String {
    for quote in ['"', '\''] {
        if let Some(rest) = value.strip_prefix(quote) {
            return rest.find(quote).map_or(rest, |end| &rest[..end]).to_owned();
        }
    }
    // Unquoted: an inline comment starts at ` #`.
    value
        .find(" #")
        .map_or(value, |at| &value[..at])
        .trim()
        .to_owned()
}

/// Read and parse `dir/.env`; empty when it is missing or unreadable.
#[must_use]
pub fn load(dir: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(dir.join(".env")).map_or_default(|text| parse(&text))
}

/// Variable lookup: the process environment first, then a `.env` file's
/// values.
#[derive(Debug, Clone, Default)]
pub struct EnvLookup {
    file: BTreeMap<String, String>,
}

impl EnvLookup {
    /// The process environment plus `dir/.env` (when `dir` is given).
    #[must_use]
    pub fn load(dir: Option<&Path>) -> Self {
        Self {
            file: dir.map_or_default(load),
        }
    }

    /// A lookup over the process environment plus `file`.
    #[must_use]
    pub const fn with_file(file: BTreeMap<String, String>) -> Self {
        Self { file }
    }

    /// The value of `name`: a non-empty process variable, else the file's.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<String> {
        std::env::var(name)
            .ok()
            .filter(|value| !value.is_empty())
            .or_else(|| self.file.get(name).filter(|v| !v.is_empty()).cloned())
    }

    /// Names defined in the file.
    pub fn file_names(&self) -> impl Iterator<Item = &str> {
        self.file.keys().map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_forms() {
        let vars = parse(
            "# comment\n\
             DB_HOST=db.example.com\n\
             export DB_USER = reader\n\
             DB_PASSWORD=\"p@ss # not a comment\"\n\
             DB_PORT=5433 # inline\n\
             SINGLE='x y'\n\
             bad line\n\
             =nokey\n",
        );
        assert_eq!(vars["DB_HOST"], "db.example.com");
        assert_eq!(vars["DB_USER"], "reader");
        assert_eq!(vars["DB_PASSWORD"], "p@ss # not a comment");
        assert_eq!(vars["DB_PORT"], "5433");
        assert_eq!(vars["SINGLE"], "x y");
        assert_eq!(vars.len(), 5);
    }

    #[test]
    fn loads_from_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".env"), "BDAG_OPS_TEST_ONLY_VAR=1\n").unwrap();
        let lookup = EnvLookup::load(Some(dir.path()));
        assert_eq!(lookup.get("BDAG_OPS_TEST_ONLY_VAR").as_deref(), Some("1"));
        assert!(
            EnvLookup::load(None)
                .get("BDAG_OPS_TEST_ONLY_VAR")
                .is_none()
        );
    }
}
