//! The Runs tab's filter: Dagster's run filters, typed as terms.
//!
//! | Term | Filters on |
//! |---|---|
//! | `running`, `status:queued,running` | status |
//! | `job:name` | job |
//! | `tag:key=value` | a run tag |
//! | `partition:p`, `backfill:id`, `sensor:name`, `schedule:name` | the tags Dagster sets for them |
//! | `launched_by:email` (`user:`) | the user who launched it |
//! | `created:<2h`, `created:>2d` | created within / more than that long ago |
//! | `created:2026-12-01`, `created:>2026-12-01`, `created:2026-12-01..2026-12-05` | created on, after, before (`<`) or between dates |
//! | any other word | run id prefix, job or asset target, launcher, partition (among the runs loaded) |
//!
//! Every term must match (`and` may be written). Everything but the plain
//! words goes to the server, so it covers the whole run history.

use bdag_client::RunsFilter;
use bdag_client::models::RunStatus;
use bdag_client::models::format::parse_when;

/// A parsed runs filter.
#[derive(Debug, Clone, Default)]
pub struct Parsed {
    /// The server-side part.
    pub filter: RunsFilter,
    /// Plain words, lowercased, matched against the runs loaded.
    pub words: Vec<String>,
    /// What could not be used, one line each.
    pub problems: Vec<String>,
}

const TERMS: &str = "status, job, tag, partition, backfill, sensor, schedule, launched_by, created";

const DAY: f64 = 86_400.0;

/// Parse `text`, reading times relative to `now` (epoch seconds).
#[must_use]
pub fn parse(text: &str, now: f64) -> Parsed {
    let mut out = Parsed::default();
    for word in words(text) {
        let lower = word.to_ascii_lowercase();
        if lower == "and" || lower == "&" {
            continue;
        }
        if matches!(lower.as_str(), "or" | "|" | "not" | "!") || word.starts_with('(') {
            out.problems.push(format!(
                "`{word}` isn't available for runs: every term must match"
            ));
            continue;
        }
        if let Some(status) = RunStatus::parse(&word) {
            out.filter.statuses.push(status);
            continue;
        }
        let Some((field, value)) = word.split_once(':') else {
            out.words.push(lower);
            continue;
        };
        let value = unquote(value);
        let tags = &mut out.filter.tags;
        let mut tag = |key: &str, value: String| tags.push((key.to_owned(), value));
        match field.to_ascii_lowercase().as_str() {
            "status" => {
                for s in value.split(',').filter(|s| !s.is_empty()) {
                    match RunStatus::parse(s) {
                        Some(status) => out.filter.statuses.push(status),
                        None => out.problems.push(format!(
                            "unknown status `{s}` (queued, starting, running, success, \
                             failure, canceling, canceled)"
                        )),
                    }
                }
            }
            "job" => out.filter.job_name = Some(value),
            "tag" => match value.split_once('=') {
                Some((k, v)) => tag(&unquote(k), unquote(v)),
                None => out
                    .problems
                    .push(format!("`tag:{value}` needs a value: tag:key=value")),
            },
            "partition" => tag("dagster/partition", value),
            "backfill" => tag("dagster/backfill", value),
            "sensor" => tag("dagster/sensor_name", value),
            "schedule" => tag("dagster/schedule_name", value),
            "launched_by" | "user" => tag("user", value),
            "created" => {
                if let Some((after, before)) = created(&value, now) {
                    out.filter.created_after = after.or(out.filter.created_after);
                    out.filter.created_before = before.or(out.filter.created_before);
                } else {
                    out.problems.push(format!(
                        "`created:{value}`: use <2h (within), >2d (longer ago), a date \
                         (2026-12-01, >2026-12-01, <2026-12-01) or a range (a..b)"
                    ));
                }
            }
            other => out
                .problems
                .push(format!("unknown filter `{other}:` (try {TERMS})")),
        }
    }
    out
}

/// The server-side part of `text` (for tests).
#[cfg(test)]
pub fn parse_filter(text: &str) -> RunsFilter {
    parse(text, 0.0).filter
}

/// The plain words of `text` (for tests).
#[cfg(test)]
pub fn parse_words(text: &str) -> Vec<String> {
    parse(text, 0.0).words
}

/// `created:` bounds `(after, before)` in epoch seconds.
///
/// Durations read as "ago": `<2h` within the last two hours, `>2d` more than
/// two days ago. Dates read as written: `>2026-12-01` after it, `<…` before
/// it, a bare date that whole (local) day, `a..b` from a to the end of b.
#[allow(clippy::cast_possible_truncation)] // epoch seconds fit i64
fn created(value: &str, now: f64) -> Option<(Option<i64>, Option<i64>)> {
    let secs = |t: f64| Some(t.floor() as i64);
    let is_date =
        |s: &str| s.trim().chars().next().is_some_and(|c| c.is_ascii_digit()) && s.contains('-');
    // The end of a date-only bound is the end of that day.
    let end_of = |s: &str| {
        let t = parse_when(s, now)?;
        Some(if s.trim().len() <= 10 { t + DAY } else { t })
    };
    if let Some((a, b)) = value.split_once("..") {
        let after = if a.is_empty() {
            None
        } else {
            secs(parse_when(a, now)?)
        };
        let before = if b.is_empty() { None } else { secs(end_of(b)?) };
        return Some((after, before));
    }
    let (op, rest) = match value.chars().next()? {
        c @ ('<' | '>') => (Some(c), value[1..].trim_start_matches('=')),
        _ => (None, value),
    };
    if is_date(rest) {
        let start = parse_when(rest, now)?;
        return Some(match op {
            Some('>') => (secs(start), None),
            Some('<') => (None, secs(start)),
            _ => (secs(start), secs(end_of(rest)?)),
        });
    }
    // A duration: `<2h` / `>2d` (a bare one means within).
    let at = parse_when(rest, now)?;
    Some(match op {
        Some('>') => (None, secs(at)),
        _ => (secs(at), None),
    })
}

/// Whitespace-separated words, keeping quoted text together.
fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in text.chars() {
        if c == '"' {
            quoted = !quoted;
            current.push(c);
        } else if c.is_whitespace() && !quoted {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
        } else {
            current.push(c);
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn unquote(value: &str) -> String {
    value.trim().trim_matches('"').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 1_800_000_000.0;

    fn tags(p: &Parsed) -> Vec<(&str, &str)> {
        p.filter
            .tags
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect()
    }

    #[test]
    fn dagster_run_filters_as_terms() {
        let p = parse(
            "lobby and status:running,queued job:etl backfill:abc sensor:s schedule:daily \
             launched_by:a@example.com tag:team=data partition:2026-12-01",
            NOW,
        );
        assert_eq!(p.problems, Vec::<String>::new());
        assert_eq!(p.words, ["lobby"]);
        assert_eq!(p.filter.statuses, [RunStatus::Started, RunStatus::Queued]);
        assert_eq!(p.filter.job_name.as_deref(), Some("etl"));
        assert_eq!(
            tags(&p),
            [
                ("dagster/backfill", "abc"),
                ("dagster/sensor_name", "s"),
                ("dagster/schedule_name", "daily"),
                ("user", "a@example.com"),
                ("team", "data"),
                ("dagster/partition", "2026-12-01"),
            ]
        );
    }

    #[test]
    #[allow(clippy::cast_possible_truncation)] // test epochs fit i64
    fn created_reads_durations_as_ago_and_dates_as_written() {
        let now = NOW as i64;
        let within = parse("created:<2h", NOW).filter;
        assert_eq!(
            (within.created_after, within.created_before),
            (Some(now - 7200), None)
        );
        let older = parse("created:>2d", NOW).filter;
        assert_eq!(
            (older.created_after, older.created_before),
            (None, Some(now - 2 * 86_400))
        );
        let day = parse("created:2026-12-01", NOW).filter;
        let start = day.created_after.unwrap();
        assert_eq!(day.created_before, Some(start + 86_400));
        let after = parse("created:>2026-12-01", NOW).filter;
        assert_eq!(
            (after.created_after, after.created_before),
            (Some(start), None)
        );
        let range = parse("created:2026-12-01..2026-12-03", NOW).filter;
        assert_eq!(
            (range.created_after, range.created_before),
            (Some(start), Some(start + 3 * 86_400))
        );
    }

    #[test]
    fn what_cannot_be_used_is_reported() {
        let problems = |q: &str| parse(q, NOW).problems;
        assert!(problems("colour:red")[0].contains("unknown filter `colour:`"));
        assert!(problems("status:sleepy")[0].contains("unknown status `sleepy`"));
        assert!(problems("tag:team")[0].contains("needs a value"));
        assert!(problems("created:soon")[0].contains("created:soon"));
        assert!(problems("failure or success")[0].contains("every term must match"));
        assert_eq!(problems("failure and job:x"), Vec::<String>::new());
    }
}
