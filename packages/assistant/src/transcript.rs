//! Bcode session snapshots as [`Transcript`]s for the panel.
//!
//! Snapshots are complete, so a transcript is a function of the latest one.

use bcode_session_bridge::models::{
    SessionView, ToolCallStatus, ToolCallView, TurnOutcome, ViewItem, ViewItemKind,
};
use bdag_assistant_models::{Transcript, TranscriptItem};

/// Longest one-line summary.
const SUMMARY_CHARS: usize = 120;
/// Longest result excerpt (bytes).
const MAX_EXCERPT: usize = 2048;

/// The transcript for `view`.
#[must_use]
pub fn project(view: &SessionView) -> Transcript {
    let mut items: Vec<TranscriptItem> = view.items.iter().filter_map(item).collect();
    if !view.turn_active
        && let Some(turn) = &view.last_turn
    {
        let message = turn.message.clone().filter(|text| !text.trim().is_empty());
        let notice = |text: String, error: bool| TranscriptItem::Notice { text, error };
        let ended = match turn.outcome {
            TurnOutcome::Completed => None,
            TurnOutcome::Cancelled => Some(notice("Stopped.".to_owned(), false)),
            TurnOutcome::ProviderUnavailable => Some(notice(
                message.unwrap_or_else(|| {
                    "No model could answer. Check the model Bcode uses (`bcode tui`, or \
                     `bcode.toml`) and its sign-in (`bcode auth login`)."
                        .to_owned()
                }),
                true,
            )),
            TurnOutcome::ToolRoundLimit => Some(notice(
                message.unwrap_or_else(|| {
                    "Stopped at Bcode's limit of tool rounds. Ask the assistant to continue."
                        .to_owned()
                }),
                true,
            )),
            TurnOutcome::TimedOut => Some(notice(
                message.unwrap_or_else(|| "The model stopped answering.".to_owned()),
                true,
            )),
            TurnOutcome::Failed | TurnOutcome::Other => Some(notice(
                message.unwrap_or_else(|| "The answer failed.".to_owned()),
                true,
            )),
        };
        items.extend(ended);
    }
    let mut pending_permissions = Vec::new();
    for permission in &view.pending_permissions {
        pending_permissions.push(permission.permission_id.clone());
        let arguments =
            serde_json::from_str(&permission.arguments).unwrap_or(serde_json::Value::Null);
        items.push(TranscriptItem::Permission {
            request_id: permission.permission_id.clone(),
            tool: permission.tool_name.clone(),
            summary: permission
                .title
                .clone()
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| call_summary(&permission.tool_name, &arguments)),
        });
    }
    Transcript {
        session_id: view.session_id.clone(),
        title: view.title.clone(),
        items,
        turn_active: view.turn_active,
        thinking: view
            .thinking
            .clone()
            .filter(|text| view.turn_active && !text.is_empty()),
        model: view.model.clone(),
        pending_permissions,
        cost: view.usage.cost_usd.map(|cost| format!("${cost:.2}")),
        error: view.error.clone(),
    }
}

fn item(item: &ViewItem) -> Option<TranscriptItem> {
    let blank = item.text.trim().is_empty();
    match item.kind {
        ViewItemKind::User => Some(TranscriptItem::User {
            text: item.text.clone(),
        }),
        // Pending prompts come from the snapshot's permission list.
        ViewItemKind::Permission | ViewItemKind::Interaction => None,
        ViewItemKind::Assistant
        | ViewItemKind::Reasoning
        | ViewItemKind::Notice
        | ViewItemKind::Other
            if blank =>
        {
            None
        }
        ViewItemKind::Assistant => Some(TranscriptItem::Assistant {
            text: item.text.clone(),
            streaming: item.streaming,
        }),
        ViewItemKind::Reasoning => Some(TranscriptItem::Reasoning {
            text: item.text.clone(),
        }),
        ViewItemKind::Tool => item.tool.as_ref().map(tool),
        ViewItemKind::Notice | ViewItemKind::Other => Some(TranscriptItem::Notice {
            text: item.text.clone(),
            error: false,
        }),
    }
}

fn tool(call: &ToolCallView) -> TranscriptItem {
    let arguments = call
        .arguments
        .as_deref()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(serde_json::Value::Null);
    let text = call.result.as_deref().unwrap_or("");
    let failed = call.is_error || call.status == ToolCallStatus::Failed;
    let (status, result) = match call.status {
        ToolCallStatus::Requested | ToolCallStatus::Running => ("running", None),
        ToolCallStatus::Waiting => ("waiting", None),
        ToolCallStatus::Cancelled => ("error", Some("cancelled".to_owned())),
        ToolCallStatus::Finished | ToolCallStatus::Failed | ToolCallStatus::Other => {
            let status = if failed && text.to_ascii_lowercase().contains("denied") {
                "denied"
            } else if failed {
                "error"
            } else {
                "done"
            };
            (status, Some(excerpt(text)))
        }
    };
    TranscriptItem::Tool {
        name: call.name.clone(),
        status: status.to_owned(),
        summary: call_summary(&call.name, &arguments),
        result: result.filter(|text| !text.is_empty()),
    }
}

/// A tool result for the panel: a one-line summary, then a bounded excerpt
/// (the tail of shell output, the head of anything else).
#[must_use]
pub fn excerpt(output: &str) -> String {
    let summary = result_summary(output);
    let body = serde_json::from_str::<serde_json::Value>(output)
        .ok()
        .and_then(|value| value.get("output")?.as_str().map(str::to_owned))
        .map_or_else(
            || bdag_ops::head_bytes(output.trim(), MAX_EXCERPT).0,
            |text| bdag_ops::tail_bytes(text.trim_end(), MAX_EXCERPT).0,
        );
    if body.is_empty() || body.trim() == summary {
        summary
    } else {
        format!("{summary}\n{body}")
    }
}

/// A one-line description of a tool call's arguments.
#[must_use]
pub fn call_summary(name: &str, arguments: &serde_json::Value) -> String {
    let field = |key: &str| arguments.get(key).and_then(serde_json::Value::as_str);
    let short = name.strip_prefix(crate::tools::TOOL_PREFIX).unwrap_or(name);
    let text = match short {
        "open" => [
            field("kind"),
            ["key", "run_id", "name", "id"]
                .iter()
                .find_map(|k| field(k)),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" "),
        "materialize" | "launch_backfill" => arguments
            .get("assets")
            .and_then(serde_json::Value::as_array)
            .map_or_default(|assets| {
                let keys: Vec<&str> = assets
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .collect();
                let partition = field("partition").map_or_else(String::new, |p| format!(" [{p}]"));
                format!("{}{partition}", keys.join(", "))
            }),
        _ => [
            "sql",
            "query",
            "key",
            "run_id",
            "pod",
            "name",
            "id",
            "url",
            "path",
            "file_path",
            "pattern",
            "command",
        ]
        .iter()
        .find_map(|key| field(key))
        .map_or_else(|| compact_arguments(arguments), str::to_owned),
    };
    first_line(&text, SUMMARY_CHARS)
}

/// A one-line description of a tool's output: a count for JSON lists (or
/// objects holding one), the first line of anything else.
#[must_use]
pub fn result_summary(output: &str) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(output) else {
        return first_line(output, SUMMARY_CHARS);
    };
    let count = |items: &[serde_json::Value], noun: &str| match items.len() {
        1 => format!("1 {noun}"),
        count => format!("{count} {noun}s"),
    };
    match &value {
        serde_json::Value::Array(items) => count(items, "item"),
        serde_json::Value::Object(map) if map.contains_key("exit_code") => map
            .get("exit_code")
            .and_then(serde_json::Value::as_i64)
            .map_or_else(|| "no exit code".to_owned(), |code| format!("exit {code}")),
        serde_json::Value::Object(map) => {
            for (key, noun) in [
                ("assets", "asset"),
                ("runs", "run"),
                ("events", "event"),
                ("steps", "step"),
                ("rows", "row"),
                ("pods", "pod"),
                ("instigators", "instigator"),
                ("ticks", "tick"),
                ("backfills", "backfill"),
                ("locations", "location"),
                ("candidates", "candidate"),
                ("results", "result"),
                ("matches", "match"),
                ("files", "file"),
            ] {
                if let Some(serde_json::Value::Array(items)) = map.get(key) {
                    return count(items, noun);
                }
            }
            for key in [
                "error", "message", "status", "result", "preview", "path", "title",
            ] {
                if let Some(serde_json::Value::String(text)) = map.get(key) {
                    return first_line(&format!("{key}: {text}"), SUMMARY_CHARS);
                }
            }
            first_line(&compact_arguments(&value), SUMMARY_CHARS)
        }
        other => first_line(&other.to_string(), SUMMARY_CHARS),
    }
}

/// Arguments as compact `key=value` pairs.
fn compact_arguments(arguments: &serde_json::Value) -> String {
    arguments.as_object().map_or_else(String::new, |map| {
        map.iter()
            .map(|(key, value)| match value {
                serde_json::Value::String(text) => format!("{key}={text}"),
                other => format!("{key}={other}"),
            })
            .collect::<Vec<_>>()
            .join(" ")
    })
}

/// The first line of `text`, cut to `max` characters.
#[must_use]
pub fn first_line(text: &str, max: usize) -> String {
    let line = text.trim().lines().next().unwrap_or("").trim();
    if line.chars().count() > max {
        let mut cut: String = line.chars().take(max).collect();
        cut.push('…');
        cut
    } else {
        line.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use bcode_session_bridge::models::{LastTurn, PendingPermission, Usage};

    use super::*;

    fn item(id: &str, kind: ViewItemKind, text: &str) -> ViewItem {
        ViewItem {
            id: id.to_owned(),
            kind,
            text: text.to_owned(),
            sequence: None,
            streaming: false,
            tool: None,
            request_id: None,
        }
    }

    fn call(
        id: &str,
        name: &str,
        status: ToolCallStatus,
        arguments: &str,
        result: &str,
    ) -> ViewItem {
        ViewItem {
            tool: Some(ToolCallView {
                tool_call_id: id.to_owned(),
                name: name.to_owned(),
                status,
                arguments: Some(arguments.to_owned()),
                result: Some(result.to_owned()),
                is_error: false,
            }),
            ..item(id, ViewItemKind::Tool, "")
        }
    }

    fn view(items: Vec<ViewItem>) -> SessionView {
        SessionView {
            session_id: "s".to_owned(),
            title: Some("Orders failure".to_owned()),
            items,
            has_older: false,
            pending_permissions: Vec::new(),
            turn_active: false,
            cancelling: false,
            thinking: None,
            agent: None,
            model: Some("gpt-x".to_owned()),
            client_count: 1,
            usage: Usage {
                tokens: 10,
                cost_usd: Some(0.123),
            },
            error: None,
            last_turn: None,
        }
    }

    #[test]
    fn messages_answers_and_tools_come_through() {
        let v = view(vec![
            item("1", ViewItemKind::User, "why did it fail?"),
            call(
                "c1",
                "bdag.get_run",
                ToolCallStatus::Finished,
                r#"{"run_id": "abc"}"#,
                r#"{"status": "FAILURE", "steps": []}"#,
            ),
            call(
                "c2",
                "bdag.run_logs",
                ToolCallStatus::Running,
                r#"{"run_id": "abc"}"#,
                "",
            ),
            item("2", ViewItemKind::Assistant, "The step failed."),
            item("3", ViewItemKind::Permission, "Allow?"),
            item("4", ViewItemKind::Assistant, "   "),
        ]);
        let t = project(&v);
        assert_eq!(t.title.as_deref(), Some("Orders failure"));
        assert_eq!(t.cost.as_deref(), Some("$0.12"));
        assert_eq!(t.model.as_deref(), Some("gpt-x"));
        assert_eq!(
            t.items[0],
            TranscriptItem::User {
                text: "why did it fail?".to_owned()
            }
        );
        let TranscriptItem::Tool {
            name,
            status,
            summary,
            result,
        } = &t.items[1]
        else {
            panic!("{:?}", t.items[1]);
        };
        assert_eq!(name, "bdag.get_run");
        assert_eq!(status, "done");
        assert_eq!(summary, "abc");
        assert!(
            result.as_deref().unwrap().starts_with("0 steps"),
            "{result:?}"
        );
        assert!(
            matches!(&t.items[2], TranscriptItem::Tool { status, result: None, .. } if status == "running")
        );
        assert_eq!(t.items.len(), 4);
    }

    #[test]
    fn pending_permissions_and_failed_turns_show() {
        let mut v = view(vec![item("1", ViewItemKind::User, "hi")]);
        v.pending_permissions.push(PendingPermission {
            permission_id: "p1".to_owned(),
            session_id: None,
            tool_name: "bdag.sql".to_owned(),
            arguments: r#"{"sql": "select 1"}"#.to_owned(),
            title: None,
        });
        v.last_turn = Some(LastTurn {
            outcome: TurnOutcome::ProviderUnavailable,
            message: Some("no model is configured".to_owned()),
        });
        let t = project(&v);
        assert_eq!(t.pending_permissions, ["p1"]);
        assert_eq!(
            t.items[1],
            TranscriptItem::Notice {
                text: "no model is configured".to_owned(),
                error: true
            }
        );
        assert_eq!(
            t.items[2],
            TranscriptItem::Permission {
                request_id: "p1".to_owned(),
                tool: "bdag.sql".to_owned(),
                summary: "select 1".to_owned()
            }
        );
        // While a turn runs, the previous outcome is not shown, and live
        // thinking is.
        v.turn_active = true;
        v.thinking = Some("hmm".to_owned());
        let t = project(&v);
        assert_eq!(t.thinking.as_deref(), Some("hmm"));
        assert!(
            !t.items
                .iter()
                .any(|i| matches!(i, TranscriptItem::Notice { .. }))
        );
    }

    #[test]
    fn excerpts_are_bounded() {
        let long = format!(
            "{{\"output\": \"{}\", \"exit_code\": 0}}",
            "line\\n".repeat(5000)
        );
        let text = excerpt(&long);
        assert!(text.starts_with("exit 0\n"), "{}", &text[..20]);
        assert!(text.len() <= MAX_EXCERPT + 20);
        assert_eq!(excerpt("plain"), "plain");
    }

    #[test]
    fn summaries_pick_the_interesting_argument() {
        assert_eq!(
            call_summary(
                "bdag.materialize",
                &serde_json::json!({"assets": ["a/b"], "partition": "2026-01-01"})
            ),
            "a/b [2026-01-01]"
        );
        assert_eq!(
            call_summary(
                "bdag.open",
                &serde_json::json!({"kind": "run", "run_id": "abc"})
            ),
            "run abc"
        );
        assert_eq!(
            call_summary("read", &serde_json::json!({"path": "/x"})),
            "/x"
        );
        assert_eq!(result_summary(r#"{"runs": [1, 2]}"#), "2 runs");
    }
}
