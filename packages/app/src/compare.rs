//! Comparing a run with the one before it (same job and target): status,
//! duration, and each step's duration with the change, so a slowdown or a
//! new failure stands out.

use bdag_client::models::format::{duration, now, timestamp};
use bdag_client::models::{RunDetail, StepStatus};
use bdag_theme::Tone;
use bmux_tui_runtime::Update;

use crate::msg::Msg;
use crate::state::{App, Modal};

impl App {
    /// Find the previous run of the open run's job and target.
    pub(crate) fn compare_with_previous(&mut self) -> Update<Msg> {
        let Some(run) = self
            .runs
            .page
            .as_ref()
            .and_then(|p| p.detail.data.as_ref())
            .map(|d| d.summary.clone())
        else {
            return Update::none();
        };
        self.toast(Tone::Info, "Finding the previous run…");
        self.with_client(|c| crate::tasks::previous_run(c, run))
    }

    /// Show the comparison (when the run is still open).
    pub(crate) fn show_comparison(
        &mut self,
        run_id: &str,
        result: Result<Option<RunDetail>, String>,
    ) -> Update<Msg> {
        let Some(current) = self
            .runs
            .page
            .as_ref()
            .filter(|p| p.run_id == run_id)
            .and_then(|p| p.detail.data.clone())
        else {
            return Update::none();
        };
        match result {
            Err(e) => self.toast(Tone::Error, format!("Previous run: {e}")),
            Ok(None) => self.toast(Tone::Info, "No earlier finished run of this job and target"),
            Ok(Some(previous)) => {
                self.modal = Some(Modal::Text {
                    title: format!(
                        "Run {} vs {}",
                        short(&current.summary.run_id),
                        short(&previous.summary.run_id)
                    ),
                    lines: comparison(&current, &previous),
                    scroll: 0,
                });
            }
        }
        Update::redraw()
    }
}

fn short(id: &str) -> &str {
    &id[..8.min(id.len())]
}

/// `+12s` / `-3m 04s` / `±0s`.
fn delta(a: f64, b: f64) -> String {
    let d = a - b;
    if d.abs() < 0.5 {
        "±0s".to_owned()
    } else if d > 0.0 {
        format!("+{}", duration(d))
    } else {
        format!("-{}", duration(-d))
    }
}

/// The comparison, one line per fact and per step.
#[must_use]
pub fn comparison(current: &RunDetail, previous: &RunDetail) -> Vec<String> {
    let now = now();
    let (this, before) = (&current.summary, &previous.summary);
    let row = |label: &str, x: String, y: String, extra: String| {
        format!("{label:<22} {x:<24} {y:<24} {extra}")
    };
    let mut lines = vec![
        row(
            "",
            format!("this ({})", short(&this.run_id)),
            format!("previous ({})", short(&before.run_id)),
            String::new(),
        ),
        row(
            "status",
            this.status.label().to_owned(),
            before.status.label().to_owned(),
            String::new(),
        ),
        row(
            "started",
            this.start_time.map_or_default(timestamp),
            before.start_time.map_or_default(timestamp),
            String::new(),
        ),
    ];
    let (da, db) = (this.duration(now), before.duration(now));
    lines.push(row(
        "duration",
        da.map_or_default(duration),
        db.map_or_default(duration),
        da.zip(db).map_or_default(|(x, y)| delta(x, y)),
    ));
    lines.push(String::new());
    lines.push("steps".to_owned());
    let step_time = |s: &bdag_client::models::StepStats| {
        s.start_time.map(|start| s.end_time.unwrap_or(now) - start)
    };
    let mark = |s: Option<StepStatus>| match s {
        Some(StepStatus::Success) => "✓",
        Some(StepStatus::Failure) => "✗",
        Some(StepStatus::InProgress) => "●",
        Some(StepStatus::Skipped) => "↷",
        None => "·",
    };
    let cell = |s: Option<&bdag_client::models::StepStats>| {
        s.map_or_else(
            || "—".to_owned(),
            |s| {
                format!(
                    "{} {}",
                    mark(s.status),
                    step_time(s).map_or_default(duration)
                )
            },
        )
    };
    let mut keys: Vec<&str> = current
        .step_stats
        .iter()
        .map(|s| s.step_key.as_str())
        .collect();
    for s in &previous.step_stats {
        if !keys.contains(&s.step_key.as_str()) {
            keys.push(&s.step_key);
        }
    }
    for key in keys {
        let mine = current.step_stats.iter().find(|s| s.step_key == key);
        let theirs = previous.step_stats.iter().find(|s| s.step_key == key);
        let change = match (mine.and_then(step_time), theirs.and_then(step_time)) {
            (Some(p), Some(q)) => delta(p, q),
            _ => String::new(),
        };
        let name: String = if key.chars().count() > 20 {
            format!("{}…", key.chars().take(19).collect::<String>())
        } else {
            key.to_owned()
        };
        lines.push(row(&format!("  {name}"), cell(mine), cell(theirs), change));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detail(id: &str, status: &str, steps: &serde_json::Value) -> RunDetail {
        serde_json::from_value(serde_json::json!({
            "runId": id, "status": status, "jobName": "j", "creationTime": 1.0e9,
            "startTime": 1.0e9, "endTime": 1.0e9 + 100.0, "tags": [], "canTerminate": false,
            "stepStats": steps.clone()
        }))
        .unwrap()
    }

    #[test]
    fn steps_line_up_with_their_change() {
        let now = detail(
            "aaaaaaaa1",
            "FAILURE",
            &serde_json::json!([
                {"stepKey": "extract", "status": "SUCCESS", "startTime": 0.0, "endTime": 15.0, "attempts": []},
                {"stepKey": "load", "status": "FAILURE", "startTime": 15.0, "endTime": 20.0, "attempts": []}
            ]),
        );
        let before = detail(
            "bbbbbbbb2",
            "SUCCESS",
            &serde_json::json!([
                {"stepKey": "extract", "status": "SUCCESS", "startTime": 0.0, "endTime": 10.0, "attempts": []},
                {"stepKey": "old_step", "status": "SUCCESS", "startTime": 10.0, "endTime": 11.0, "attempts": []}
            ]),
        );
        let lines = comparison(&now, &before);
        let all = lines.join("\n");
        assert!(all.contains("failure") && all.contains("success"), "{all}");
        let extract = lines.iter().find(|l| l.contains("extract")).unwrap();
        assert!(
            extract.contains("✓ 15s") && extract.contains("✓ 10s") && extract.ends_with("+5s"),
            "{extract}"
        );
        let load = lines.iter().find(|l| l.contains("load")).unwrap();
        assert!(load.contains("✗ 5s") && load.contains('—'), "{load}");
        assert!(
            lines.iter().any(|l| l.contains("old_step")),
            "steps only the previous run had"
        );
    }
}
