//! `locate_source`: from an asset to where its code lives in the source checkout.

use std::path::{Path, PathBuf};

use bdag_client::models::AssetKey;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{ToolEnv, ToolError, ToolSpec, cut, run, schema, tool_error};

pub(super) const SPECS: [ToolSpec; 1] = [ToolSpec {
    name: "locate_source",
    description: "Where an asset's code lives: its code location, op name and group, and the \
                  best-guess files and lines in the project's source checkout (searching for \
                  the op or asset name). Read the files with your own tools afterwards.",
    read_only: true,
    schema: schema::<LocateInput>,
}];

/// Most files scanned.
const MAX_FILES: usize = 30_000;
/// Largest file read.
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Most candidates returned.
const MAX_CANDIDATES: usize = 20;
/// Directories never searched.
const SKIP_DIRS: [&str; 9] = [
    ".git",
    ".venv",
    "venv",
    "node_modules",
    "__pycache__",
    ".mypy_cache",
    ".pytest_cache",
    "target",
    ".tox",
];
/// File types searched.
const EXTENSIONS: [&str; 5] = ["py", "sql", "yaml", "yml", "toml"];

pub(super) async fn call(
    env: &ToolEnv,
    name: &str,
    arguments: Value,
) -> Option<Result<Value, ToolError>> {
    match name {
        "locate_source" => Some(run(arguments, |input| locate_source(env, input)).await),
        _ => None,
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
struct LocateInput {
    /// Asset key, slash-joined.
    key: String,
}

/// One place a name appears.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Path relative to the checkout.
    pub path: String,
    /// 1-based line.
    pub line: usize,
    /// The line, trimmed and cut.
    pub text: String,
    /// Lower is better.
    pub rank: u8,
}

async fn locate_source(env: &ToolEnv, input: LocateInput) -> Result<Value, ToolError> {
    let graph = env.graph(false).await?;
    let key = AssetKey::parse(&input.key);
    let node = graph
        .get(&key)
        .ok_or_else(|| tool_error("NOT_FOUND", format!("no asset `{key}`")))?;
    let op = node.op_name.clone();
    let asset = key.name().to_owned();
    let location = node.repository.location.name.clone();
    let mut out = json!({
        "key": key.to_slash(),
        "location": location,
        "repository": node.repository.name,
        "group": node.group_name,
        "op_name": op,
    });
    let Some(root) = env.env().source.clone() else {
        out["note"] =
            json!("no source checkout is configured (`[source] path` in bdag's config)");
        return Ok(out);
    };
    let names: Vec<String> = [op.clone(), Some(asset.clone())]
        .into_iter()
        .flatten()
        .filter(|n| !n.is_empty())
        .collect();
    let location_hint = location.clone();
    let searched = tokio::task::spawn_blocking(move || search(&root, &names, &location_hint))
        .await
        .map_err(|e| tool_error("INTERNAL", e.to_string()))?;
    out["source"] = json!(searched.root.display().to_string());
    out["files_scanned"] = json!(searched.scanned);
    out["candidates"] = json!(
        searched
            .candidates
            .iter()
            .map(|c| json!({"path": c.path, "line": c.line, "text": c.text}))
            .collect::<Vec<_>>()
    );
    if searched.candidates.is_empty() {
        out["note"] = json!(format!(
            "no file under {} mentions {}; search the checkout yourself",
            searched.root.display(),
            op.as_deref().unwrap_or(&asset)
        ));
    }
    Ok(out)
}

/// What [`search`] found.
pub struct Searched {
    /// The directory searched.
    pub root: PathBuf,
    /// Files read.
    pub scanned: usize,
    /// Best candidates first.
    pub candidates: Vec<Candidate>,
}

/// Search `checkout` for `names`: definitions
/// (`def name(`), then quoted names, then any mention; files under a
/// directory named like `location` rank first.
#[must_use]
pub fn search(checkout: &Path, names: &[String], location: &str) -> Searched {
    let root = checkout.to_path_buf();
    let mut candidates = Vec::new();
    let mut scanned = 0usize;
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                let name = entry.file_name();
                if !SKIP_DIRS.iter().any(|skip| name == *skip) {
                    stack.push(path);
                }
                continue;
            }
            if !kind.is_file()
                || !path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| EXTENSIONS.contains(&e))
                || path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(".env"))
            {
                continue;
            }
            if entry.metadata().map_or(true, |m| m.len() > MAX_FILE_BYTES) {
                continue;
            }
            scanned += 1;
            if scanned > MAX_FILES {
                break;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let relative = path
                .strip_prefix(checkout)
                .unwrap_or(&path)
                .display()
                .to_string();
            let in_location = relative.contains(location);
            for (number, line) in text.lines().enumerate() {
                if let Some(rank) = rank_line(line, names) {
                    candidates.push(Candidate {
                        path: relative.clone(),
                        line: number + 1,
                        text: cut(line.trim(), 200),
                        rank: rank * 2 + u8::from(!in_location),
                    });
                }
            }
        }
    }
    candidates.sort_by(|a, b| (a.rank, &a.path, a.line).cmp(&(b.rank, &b.path, b.line)));
    candidates.truncate(MAX_CANDIDATES);
    Searched {
        root,
        scanned: scanned.min(MAX_FILES),
        candidates,
    }
}

/// How well `line` points at one of `names` (0 best), if at all.
fn rank_line(line: &str, names: &[String]) -> Option<u8> {
    names
        .iter()
        .filter_map(|name| {
            if line.contains(&format!("def {name}(")) {
                Some(0)
            } else if line.contains(&format!("\"{name}\"")) || line.contains(&format!("'{name}'")) {
                Some(1)
            } else if contains_word(line, name) {
                Some(2)
            } else {
                None
            }
        })
        .min()
}

/// Whether `name` appears in `line` as a whole identifier.
fn contains_word(line: &str, name: &str) -> bool {
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    line.match_indices(name).any(|(at, _)| {
        let before = line[..at].chars().next_back();
        let after = line[at + name.len()..].chars().next();
        !before.is_some_and(is_ident) && !after.is_some_and(is_ident)
    })
}

#[cfg(test)]
mod tests {
    use super::super::invoke;
    use super::super::tests::{completed, env_with, graph_canned};
    use super::*;

    #[test]
    fn definitions_rank_first_and_locations_break_ties() {
        let dir = tempfile::tempdir().unwrap();
        let dags = dir.path().join("pipelines");
        std::fs::create_dir_all(dags.join("ingest/orders")).unwrap();
        std::fs::create_dir_all(dags.join("analytics")).unwrap();
        std::fs::create_dir_all(dags.join(".venv")).unwrap();
        std::fs::write(
            dags.join("ingest/orders/assets.py"),
            "import x\n\n@asset\ndef orders_daily(context):\n    pass\n",
        )
        .unwrap();
        std::fs::write(
            dags.join("analytics/refs.py"),
            "deps = ['orders_daily']\n# orders_daily_old is different\n",
        )
        .unwrap();
        std::fs::write(
            dags.join(".venv/x.py"),
            "def orders_daily(): pass\n",
        )
        .unwrap();
        std::fs::write(dags.join(".env"), "orders_daily=1\n").unwrap();
        let found = search(
            dir.path(),
            &["orders_daily".to_owned()],
            "ingest",
        );
        assert_eq!(found.candidates.len(), 2, "{:?}", found.candidates);
        assert_eq!(
            found.candidates[0].path,
            "pipelines/ingest/orders/assets.py"
        );
        assert_eq!(found.candidates[0].line, 4);
        assert_eq!(found.candidates[1].path, "pipelines/analytics/refs.py");
        assert_eq!(found.candidates[1].line, 1);
    }

    #[tokio::test]
    async fn the_tool_reports_location_and_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("pipelines")).unwrap();
        std::fs::write(
            dir.path().join("pipelines/orders.py"),
            "def orders_daily():\n    ...\n",
        )
        .unwrap();
        let (env, _rx) = env_with(&graph_canned(), Some(dir.path().to_path_buf()));
        let out = completed(
            invoke(
                &env,
                "bdag.locate_source",
                r#"{"key": "silver/eu/orders/orders_daily"}"#,
            )
            .await,
        );
        assert_eq!(out["location"], "ingest");
        assert_eq!(out["op_name"], "orders_daily");
        assert_eq!(out["candidates"][0]["path"], "pipelines/orders.py");
        let (env, _rx) = env_with(&graph_canned(), None);
        let out = completed(
            invoke(
                &env,
                "bdag.locate_source",
                r#"{"key": "silver/eu/orders/orders_daily"}"#,
            )
            .await,
        );
        assert!(out["note"].as_str().unwrap().contains("source"));
    }
}
