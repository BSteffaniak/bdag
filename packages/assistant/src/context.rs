//! What the model is told: the `bdag.ops` profile's standing instructions,
//! and the context blocks sent with each message.

use std::fmt::Write as _;

use bcode_session_bridge::models::{ContextBlock, bounded_text};
use bdag_assistant_models::{Screen, ScreenSummary, Target, TurnContext};

/// Label of the context block describing the screen (stored with the
/// message, so later turns see it too).
pub const SCREEN_BLOCK: &str = "bdag screen";
/// Label of the context block holding focused text (this turn only).
pub const FOCUS_BLOCK: &str = "bdag focus";
/// Bytes of the screen block.
const MAX_SCREEN_BLOCK: usize = 4 * 1024;
/// Bytes of the focus block. Both blocks and their labels stay within
/// Bcode's 16 KiB of context per message.
const MAX_FOCUS_BLOCK: usize = 11 * 1024;
/// Most visible rows quoted in the screen block.
const MAX_VISIBLE: usize = 20;

/// The `bdag.ops` agent's standing instructions, plus `site` notes from the
/// user's configuration (what this deployment's assets and locations mean).
#[must_use]
pub fn instructions(site: Option<&str>) -> String {
    let mut text = base_instructions();
    if let Some(site) = site.map(str::trim).filter(|s| !s.is_empty()) {
        text.push_str("\nNotes about this deployment (from the user's bdag configuration):\n");
        text.push_str(site);
        text.push('\n');
    }
    text
}

fn base_instructions() -> String {
    "You are the assistant inside bdag, a terminal client for Dagster. You help the user \
     understand and operate their data pipelines: why an asset is stale or failing, what a \
     run did, why a sensor skipped, how a backfill is going, and what to do about it.\n\n\
     How to read a Dagster deployment:\n\
     * Asset keys are slash-joined paths (`raw/orders`, `analytics/daily_revenue`); groups \
     and code locations organize them. bdag.location_status lists the code locations.\n\
     * Many assets are partitioned (by date, by a static set of keys, or a multi-partition \
     such as `date|region`); a run for one partition carries the `dagster/partition` tag.\n\
     * Your working directory is the project's source checkout when one is configured. Use \
     your own read and search tools on it to read asset code (bdag.locate_source points you \
     at the file). Never read `.env` files or print credentials.\n\n\
     Rules:\n\
     * Investigate before acting. Prefer the read tools: bdag.get_asset, bdag.list_runs, \
     bdag.get_run, bdag.run_logs (errors first), bdag.compute_logs, bdag.partition_status, \
     bdag.asset_lineage, bdag.instigator_ticks, bdag.backfill_status, bdag.location_status. \
     Use bdag.search_assets (Dagster selection syntax such as `key:*orders*`, \
     `group:x`, `code_location:y`, `+key` for upstream) instead of guessing keys.\n\
     * bdag.read_screen tells you what the user is looking at; each message also carries a \
     short summary of the screen. bdag.open navigates the user's screen to something you \
     found.\n\
     * Writes (bdag.materialize, bdag.launch_backfill, bdag.reexecute_run, \
     bdag.terminate_run, bdag.retry_backfill, bdag.cancel_backfill, bdag.set_instigator, \
     bdag.reload_location) always go through bdag's confirmation dialog; the user may \
     decline, and a refusal is final for that request. Propose a write only after explaining \
     why, and never chain several writes without asking. For partitioned assets, \
     bdag.materialize and bdag.launch_backfill open bdag's launch dialog pre-filled (a preset \
     such as failed_or_missing, keys, or ranges), where the user adjusts and launches.\n\
     * Always say which environment you are looking at. When the environment is protected \
     (production), say so plainly before proposing any write.\n\
     * bdag.sql runs one read-only SQL statement on the environment's Postgres (row-capped); \
     use it to check what tables actually hold. bdag.list_pods, bdag.pod_logs, \
     bdag.describe_pod and bdag.k8s_events read the Dagster namespace in Kubernetes (for \
     OOMs, evictions and crash loops).\n\
     * Keep answers short and concrete: name the failing step, the error, and the fix.\n"
        .to_owned()
}

/// The context blocks for a message: the screen (durable, ≤ 4 KiB) and the
/// focused text (this turn only, ≤ 11 KiB).
#[must_use]
pub fn blocks(context: &TurnContext) -> Vec<ContextBlock> {
    let screen = screen_text(&context.screen);
    let mut blocks = vec![ContextBlock {
        label: SCREEN_BLOCK.to_owned(),
        text: bounded_text(screen.trim_end(), MAX_SCREEN_BLOCK),
        request_only: false,
    }];
    if let Some(focus) = context
        .focus
        .as_deref()
        .map(str::trim)
        .filter(|focus| !focus.is_empty())
    {
        blocks.push(ContextBlock {
            label: FOCUS_BLOCK.to_owned(),
            text: bounded_text(focus, MAX_FOCUS_BLOCK),
            request_only: true,
        });
    }
    blocks
}

/// The screen as a few lines.
#[must_use]
pub fn screen_text(screen: &ScreenSummary) -> String {
    let mut out = String::new();
    let env = if screen.env.is_empty() {
        "(none)"
    } else {
        screen.env.as_str()
    };
    let _ = write!(out, "Environment: {env}");
    if screen.protected {
        out.push_str(" (PROTECTED: production; writes need typed confirmation)");
    }
    if screen.read_only {
        out.push_str(" (read-only: writes are refused)");
    }
    out.push('\n');
    if let Some(tab) = screen.screen {
        let _ = writeln!(out, "Tab: {}", screen_name(tab));
    }
    if !screen.filter.trim().is_empty() {
        let _ = writeln!(out, "Filter: {}", screen.filter.trim());
    }
    if let Some(selected) = &screen.selected {
        let _ = writeln!(out, "Selected: {}", target_text(selected));
    }
    if let Some(detail) = &screen.detail {
        let _ = writeln!(out, "Detail view: {detail}");
    }
    for fact in &screen.facts {
        let _ = writeln!(out, "- {fact}");
    }
    if !screen.visible.is_empty() {
        out.push_str("Visible rows:\n");
        for row in screen.visible.iter().take(MAX_VISIBLE) {
            let _ = writeln!(out, "  {row}");
        }
        if screen.visible.len() > MAX_VISIBLE {
            let _ = writeln!(out, "  … {} more", screen.visible.len() - MAX_VISIBLE);
        }
    }
    out
}

/// A tab's name.
#[must_use]
pub const fn screen_name(screen: Screen) -> &'static str {
    match screen {
        Screen::Assets => "assets",
        Screen::Runs => "runs",
        Screen::Automation => "automation",
        Screen::Backfills => "backfills",
        Screen::Locations => "locations",
    }
}

/// A target as one line.
#[must_use]
pub fn target_text(target: &Target) -> String {
    match target {
        Target::Asset { key } => format!("asset {key}"),
        Target::Run { run_id } => format!("run {run_id}"),
        Target::Instigator { name, location } => location.as_ref().map_or_else(
            || format!("sensor/schedule {name}"),
            |location| format!("sensor/schedule {name} in {location}"),
        ),
        Target::Backfill { id } => format!("backfill {id}"),
        Target::Location { name } => format!("code location {name}"),
        Target::Screen { screen, filter } => filter.as_ref().map_or_else(
            || format!("{} tab", screen_name(*screen)),
            |filter| format!("{} tab filtered by {filter}", screen_name(*screen)),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screen_is_durable_and_the_focus_is_for_one_turn() {
        let context = TurnContext {
            screen: ScreenSummary {
                env: "prod".to_owned(),
                protected: true,
                screen: Some(Screen::Runs),
                selected: Some(Target::Run {
                    run_id: "abc".to_owned(),
                }),
                facts: vec!["status: failure".to_owned()],
                ..ScreenSummary::default()
            },
            focus: Some("Traceback: KeyError 'state'".to_owned()),
        };
        let blocks = blocks(&context);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].label, SCREEN_BLOCK);
        assert!(!blocks[0].request_only);
        assert!(blocks[0].text.contains("PROTECTED"), "{}", blocks[0].text);
        assert!(blocks[0].text.contains("Selected: run abc"));
        assert!(blocks[0].text.contains("- status: failure"));
        assert_eq!(blocks[1].label, FOCUS_BLOCK);
        assert!(blocks[1].request_only);
        assert_eq!(
            super::blocks(&TurnContext::default()).len(),
            1,
            "no focus, no block"
        );
    }

    #[test]
    fn blocks_fit_bcodes_bounds() {
        let context = TurnContext {
            screen: ScreenSummary {
                env: "dev".to_owned(),
                filter: "x".repeat(10_000),
                visible: (0..1000)
                    .map(|n| format!("row {n} {}", "y".repeat(50)))
                    .collect(),
                facts: (0..1000).map(|n| format!("fact {n}")).collect(),
                ..ScreenSummary::default()
            },
            focus: Some("z".repeat(100 * 1024)),
        };
        let blocks = blocks(&context);
        let total: usize = blocks
            .iter()
            .map(|block| block.label.len() + block.text.len())
            .sum();
        assert!(total <= 16 * 1024, "{total}");
    }

    #[test]
    fn instructions_cover_the_essentials() {
        let text = instructions(None);
        assert!(!text.contains("Notes about this deployment"));
        assert!(instructions(Some("x")).ends_with("x\n"));
        for needle in [
            "Investigate before acting",
            "confirmation",
            "protected",
            "source checkout",
            "dagster/partition",
        ] {
            assert!(text.contains(needle), "{needle}");
        }
    }
}
