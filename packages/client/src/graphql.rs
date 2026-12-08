//! Arbitrary read-only GraphQL, for the assistant's general-purpose tool.
//!
//! [`check_read_only`] refuses anything but queries (mutations and
//! subscriptions never reach the server), validates against the Dagster
//! schema bdag pins, and turns validation errors into messages with
//! suggestions. [`search_schema`] lets a caller find the types and fields it
//! needs, and [`fit`] shrinks a large result to a size budget, saying what
//! it cut.

use std::sync::OnceLock;

use apollo_compiler::ast::{self, OperationType};
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::validation::Valid;
use apollo_compiler::{ExecutableDocument, Schema};
use serde_json::Value;

/// The schema bdag pins (`graphql/schema.graphql`).
///
/// # Panics
///
/// Never in practice: the pinned schema is checked by the client's tests.
#[must_use]
pub fn pinned_schema() -> &'static Valid<Schema> {
    static SCHEMA: OnceLock<Valid<Schema>> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        Schema::parse_and_validate(include_str!("../graphql/schema.graphql"), "schema.graphql")
            .unwrap_or_else(|e| panic!("the pinned schema is invalid: {e}"))
    })
}

/// Check that `document` only reads: every operation must be a query.
/// With `validate`, it must also be valid against the pinned schema (a
/// newer server may know fields the pin does not; pass `false` then).
///
/// # Errors
///
/// Why it was refused: a write, a parse error, or validation errors with
/// suggestions for misspelled fields and types.
pub fn check_read_only(document: &str, validate: bool) -> Result<(), String> {
    let parsed = ast::Document::parse(document, "query.graphql")
        .map_err(|e| format!("the document does not parse:\n{}", e.errors))?;
    let mut operations = 0;
    for definition in &parsed.definitions {
        if let ast::Definition::OperationDefinition(op) = definition {
            operations += 1;
            match op.operation_type {
                OperationType::Query => {}
                OperationType::Mutation => {
                    return Err("mutations are not allowed here: writes go through bdag's \
                                confirmation (use the action tools)"
                        .to_owned());
                }
                OperationType::Subscription => {
                    return Err("subscriptions are not allowed here".to_owned());
                }
            }
        }
    }
    if operations == 0 {
        return Err("the document has no query".to_owned());
    }
    if operations > 1 {
        return Err("send one query operation per document".to_owned());
    }
    if !validate {
        return Ok(());
    }
    let schema = pinned_schema();
    ExecutableDocument::parse_and_validate(schema, document, "query.graphql")
        .map(|_| ())
        .map_err(|e| {
            let mut out = Vec::new();
            for diagnostic in e.errors.iter() {
                let message = diagnostic.error.to_string();
                out.push(match suggestion(&message) {
                    Some(hint) => format!("{message} ({hint})"),
                    None => message,
                });
            }
            out.join("\n")
        })
}

/// "did you mean" for a missing field or type in a validation message.
fn suggestion(message: &str) -> Option<String> {
    let schema = pinned_schema();
    let quoted: Vec<&str> = message.split('`').skip(1).step_by(2).collect();
    // "type `AssetNode` does not have a field `lastRun`"
    if message.contains("does not have a field")
        && let [ty, field, ..] = quoted.as_slice()
    {
        let fields = field_names(schema, ty);
        let close = closest(field, &fields);
        return (!close.is_empty()).then(|| format!("did you mean {}?", close.join(", ")));
    }
    // "cannot find type `AssetNod` in this document"
    if message.contains("type")
        && let Some(name) = quoted.first()
        && !schema.types.contains_key(*name)
    {
        let names: Vec<String> = schema.types.keys().map(ToString::to_string).collect();
        let close = closest(name, &names);
        return (!close.is_empty()).then(|| format!("did you mean {}?", close.join(", ")));
    }
    None
}

fn field_names(schema: &Schema, ty: &str) -> Vec<String> {
    match schema.types.get(ty) {
        Some(ExtendedType::Object(o)) => o.fields.keys().map(ToString::to_string).collect(),
        Some(ExtendedType::Interface(i)) => i.fields.keys().map(ToString::to_string).collect(),
        Some(ExtendedType::InputObject(i)) => i.fields.keys().map(ToString::to_string).collect(),
        _ => Vec::new(),
    }
}

/// Up to three names near `target` (shared lowercase words or a small edit
/// distance).
fn closest(target: &str, names: &[String]) -> Vec<String> {
    let t = target.to_ascii_lowercase();
    let mut scored: Vec<(usize, &String)> = names
        .iter()
        .filter_map(|n| {
            let l = n.to_ascii_lowercase();
            let d = distance(&t, &l);
            let near = d <= t.len().max(3) / 3 || l.contains(&t) || t.contains(&l);
            near.then_some((d, n))
        })
        .collect();
    scored.sort();
    scored
        .into_iter()
        .take(3)
        .map(|(_, n)| format!("`{n}`"))
        .collect()
}

/// Levenshtein distance.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = if ca == *cb {
                prev
            } else {
                1 + prev.min(row[j]).min(row[j + 1])
            };
            prev = cur;
        }
    }
    row[b.len()]
}

/// The schema around `query`: a type's full definition when `query` names
/// one, else the types and fields whose names or descriptions mention every
/// word of it, one line each.
#[must_use]
pub fn search_schema(query: &str, limit: usize) -> Vec<String> {
    let schema = pinned_schema();
    let query = query.trim();
    if let Some(ty) = schema.types.get(query) {
        return describe_type(query, ty);
    }
    let words: Vec<String> = query
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect();
    let matches = |text: &str| {
        let text = text.to_ascii_lowercase();
        !words.is_empty() && words.iter().all(|w| text.contains(w))
    };
    let mut out = Vec::new();
    for (name, ty) in &schema.types {
        if name.starts_with("__") {
            continue;
        }
        let description = type_description(ty).unwrap_or_default();
        if matches(&format!("{name} {description}")) {
            out.push(format!("type {name}{}", short(&description)));
        }
        for (field, line) in field_lines(ty) {
            if matches(&format!("{name}.{field} {line}")) {
                out.push(format!("{name}.{line}"));
            }
        }
        if out.len() >= limit {
            break;
        }
    }
    out.truncate(limit);
    out
}

fn type_description(ty: &ExtendedType) -> Option<String> {
    let d = match ty {
        ExtendedType::Scalar(t) => t.description.as_ref(),
        ExtendedType::Object(t) => t.description.as_ref(),
        ExtendedType::Interface(t) => t.description.as_ref(),
        ExtendedType::Union(t) => t.description.as_ref(),
        ExtendedType::Enum(t) => t.description.as_ref(),
        ExtendedType::InputObject(t) => t.description.as_ref(),
    };
    d.map(ToString::to_string)
}

/// ` — first line of a description`.
fn short(description: &str) -> String {
    let first = description.lines().map(str::trim).find(|l| !l.is_empty());
    first.map_or_default(|l| {
        let l: String = l.chars().take(140).collect();
        format!(" — {l}")
    })
}

/// `(field name, "field(args): Type — description")` for a type's fields,
/// input fields or enum values.
fn field_lines(ty: &ExtendedType) -> Vec<(String, String)> {
    let field = |f: &ast::FieldDefinition| {
        let args: Vec<String> = f
            .arguments
            .iter()
            .map(|a| format!("{}: {}", a.name, a.ty))
            .collect();
        let args = if args.is_empty() {
            String::new()
        } else {
            format!("({})", args.join(", "))
        };
        (
            f.name.to_string(),
            format!(
                "{}{args}: {}{}",
                f.name,
                f.ty,
                short(f.description.as_deref().unwrap_or_default())
            ),
        )
    };
    match ty {
        ExtendedType::Object(o) => o.fields.values().map(|f| field(f)).collect(),
        ExtendedType::Interface(i) => i.fields.values().map(|f| field(f)).collect(),
        ExtendedType::InputObject(i) => i
            .fields
            .values()
            .map(|f| {
                (
                    f.name.to_string(),
                    format!(
                        "{}: {}{}",
                        f.name,
                        f.ty,
                        short(f.description.as_deref().unwrap_or_default())
                    ),
                )
            })
            .collect(),
        ExtendedType::Enum(e) => e
            .values
            .values()
            .map(|v| (v.value.to_string(), v.value.to_string()))
            .collect(),
        _ => Vec::new(),
    }
}

/// A type in full: kind, description, and every field (or value, member).
fn describe_type(name: &str, ty: &ExtendedType) -> Vec<String> {
    let kind = match ty {
        ExtendedType::Scalar(_) => "scalar",
        ExtendedType::Object(_) => "type",
        ExtendedType::Interface(_) => "interface",
        ExtendedType::Union(_) => "union",
        ExtendedType::Enum(_) => "enum",
        ExtendedType::InputObject(_) => "input",
    };
    let mut out = vec![format!(
        "{kind} {name}{}",
        short(&type_description(ty).unwrap_or_default())
    )];
    match ty {
        ExtendedType::Union(u) => {
            let members: Vec<String> = u.members.iter().map(|m| m.name.to_string()).collect();
            out.push(format!("  = {}", members.join(" | ")));
        }
        ExtendedType::Object(o) if !o.implements_interfaces.is_empty() => {
            let interfaces: Vec<String> = o
                .implements_interfaces
                .iter()
                .map(|i| i.name.to_string())
                .collect();
            out.push(format!("  implements {}", interfaces.join(", ")));
        }
        _ => {}
    }
    out.extend(
        field_lines(ty)
            .into_iter()
            .map(|(_, line)| format!("  {line}")),
    );
    out
}

/// Shrink `value` until its JSON fits `budget` bytes: long arrays keep their
/// first items and gain a note of how many were cut, long strings are cut.
/// Returns whether anything was cut.
pub fn fit(value: &mut Value, budget: usize) -> bool {
    let size = |v: &Value| serde_json::to_string(v).map_or(usize::MAX, |s| s.len());
    if size(value) <= budget {
        return false;
    }
    // Halve the longest arrays (and shorten strings) until it fits.
    for keep in [200, 100, 50, 25, 12, 6, 3, 1] {
        shrink(value, keep, keep * 40);
        if size(value) <= budget {
            return true;
        }
    }
    true
}

fn shrink(value: &mut Value, keep: usize, max_string: usize) {
    match value {
        Value::Array(items) => {
            if items.len() > keep {
                let cut = items.len() - keep;
                items.truncate(keep);
                items.push(Value::String(format!(
                    "… {cut} more (narrow the query or page with a cursor)"
                )));
            }
            for item in items {
                shrink(item, keep, max_string);
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                shrink(item, keep, max_string);
            }
        }
        Value::String(s) if s.len() > max_string => {
            let mut end = max_string;
            while !s.is_char_boundary(end) {
                end -= 1;
            }
            s.truncate(end);
            s.push('…');
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_queries_pass_and_mistakes_get_suggestions() {
        assert!(check_read_only("{ version }", true).is_ok());
        assert!(
            check_read_only(
                "query Q($k: [AssetKeyInput!]!) { assetsLatestInfo(assetKeys: $k) { assetKey { path } } }",
                true
            )
            .is_ok()
        );
        let refused = check_read_only(
            "mutation { launchRun(executionParams: {}) { __typename } }",
            true,
        )
        .unwrap_err();
        assert!(refused.contains("mutations are not allowed"), "{refused}");
        assert!(check_read_only("subscription { x }", false).is_err());
        let typo =
            check_read_only("{ assetNodes { assetKey { path } isPartitiond } }", true).unwrap_err();
        assert!(typo.contains("isPartitioned"), "{typo}");
        // Without validation, unknown fields pass (a newer server may know them).
        assert!(check_read_only("{ assetNodes { someNewField } }", false).is_ok());
    }

    #[test]
    fn the_schema_answers_by_type_and_by_words() {
        let ty = search_schema("RunsFilter", 50);
        assert!(ty[0].starts_with("input RunsFilter"), "{ty:?}");
        assert!(
            ty.iter().any(|l| l.contains("createdAfter: Float")),
            "{ty:?}"
        );
        let found = search_schema("latest materialization", 50);
        assert!(
            found.iter().any(|l| l.contains("AssetLatestInfo")),
            "{found:?}"
        );
    }

    #[test]
    fn big_results_shrink_with_a_note() {
        let mut v = serde_json::json!({ "items": (0..1000).collect::<Vec<_>>() });
        assert!(fit(&mut v, 400));
        let s = serde_json::to_string(&v).unwrap();
        assert!(s.len() <= 400, "{s}");
        assert!(s.contains("more (narrow"), "{s}");
        let mut small = serde_json::json!({ "a": 1 });
        assert!(!fit(&mut small, 400));
    }
}
