//! Panics, recorded instead of lost.
//!
//! The TUI owns the terminal, so a panic's message printed by Rust's default
//! hook is wiped when the screen is restored, and bdag just exits with 101.
//! [`install`] replaces the hook: every panic (including ones in background
//! tasks, which bdag survives) is appended to `crash.log` in bdag's state
//! directory with its location, thread and backtrace. When the panic ends the
//! program, [`report`] prints a short note after the terminal is back.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;

/// The last panic, in one line, for the note printed at exit.
static LAST: Mutex<Option<String>> = Mutex::new(None);

/// Keep the log from growing without end: past this, it starts over.
const MAX_LOG_BYTES: u64 = 1024 * 1024;

/// Where panics are recorded.
#[must_use]
pub fn log_path() -> Option<PathBuf> {
    bdag_config::state_dir().map(|dir| dir.join("crash.log"))
}

/// Record every panic in [`log_path`] (and keep the last one for
/// [`report`]).
pub fn install() {
    std::panic::set_hook(Box::new(|info| {
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(no message)".to_owned());
        let location = info.location().map_or_else(String::new, |l| {
            format!("{}:{}:{}", l.file(), l.line(), l.column())
        });
        let thread = std::thread::current()
            .name()
            .map_or_else(|| "unnamed".to_owned(), str::to_owned);
        if let Ok(mut last) = LAST.lock() {
            *last = Some(format!("{message} (at {location}, thread {thread})"));
        }
        let mut entry = String::new();
        let _ = writeln!(
            entry,
            "=== bdag {} panicked at {} ===",
            env!("CARGO_PKG_VERSION"),
            timestamp()
        );
        let _ = writeln!(entry, "thread: {thread}");
        let _ = writeln!(entry, "location: {location}");
        let _ = writeln!(entry, "message: {message}");
        let _ = writeln!(
            entry,
            "backtrace:\n{}\n",
            std::backtrace::Backtrace::force_capture()
        );
        if let Some(path) = log_path() {
            append(&path, &entry);
        }
    }));
}

/// Append `entry` to `path`, starting over when the file is large.
fn append(path: &std::path::Path, entry: &str) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let large = std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_LOG_BYTES);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(!large)
        .write(true)
        .truncate(large)
        .open(path);
    if let Ok(mut file) = file {
        let _ = file.write_all(entry.as_bytes());
    }
}

fn timestamp() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// The note printed when a panic ended bdag (the terminal is restored by
/// then): what panicked, where, and where the full report is.
#[must_use]
pub fn report() -> String {
    let last = LAST
        .lock()
        .ok()
        .and_then(|l| l.clone())
        .unwrap_or_else(|| "an unknown panic".to_owned());
    let log = log_path().map_or_else(
        || "(no state directory to write it to)".to_owned(),
        |p| p.display().to_string(),
    );
    format!("bdag crashed: {last}\nThe full report is in {log}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn panics_are_recorded_and_summarized() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crash.log");
        super::append(&path, "first\n");
        super::append(&path, "second\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\nsecond\n");
        assert!(super::report().starts_with("bdag crashed:"));
    }
}
