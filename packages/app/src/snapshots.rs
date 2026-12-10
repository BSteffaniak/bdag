//! Golden frames: each screen rendered headless at a fixed size and
//! compared with `snapshots/<name>.txt`.
//!
//! Times that depend on when or where the tests run (`3d ago`, clock
//! times, dates) are normalized first. After an intended change, run with
//! `BDAG_UPDATE_SNAPSHOTS=1` to rewrite the files, and review the diff.

use std::fmt::Write as _;
use std::path::PathBuf;

use bdag_assistant_models::Target;
use bmux_keyboard::{KeyCode, KeyStroke, Modifiers};
use bmux_tui::event::Event;

use crate::state::App;
use crate::tests::{app_with_big_graph, app_with_data, ch, open_sample_run, screen};

const W: u16 = 140;
const H: u16 = 36;

fn path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("snapshots")
        .join(format!("{name}.txt"))
}

/// Replace what changes with the clock: `12d ago`, `20:46:40`, `2026-12-01`.
pub fn normalize(frame: &str) -> String {
    frame
        .lines()
        .map(|line| {
            let chars: Vec<char> = line.chars().collect();
            let mut out = String::with_capacity(line.len());
            let mut i = 0;
            while i < chars.len() {
                let rest = &chars[i..];
                let digits =
                    |n: usize| rest.len() >= n && rest[..n].iter().all(char::is_ascii_digit);
                let at = |k: usize, c: char| rest.get(k) == Some(&c);
                // hh:mm:ss
                if digits(2)
                    && at(2, ':')
                    && rest[3..].len() >= 5
                    && rest[3..5].iter().all(char::is_ascii_digit)
                    && at(5, ':')
                    && rest[6..].len() >= 2
                    && rest[6..8].iter().all(char::is_ascii_digit)
                {
                    out.push_str("hh:mm:ss");
                    i += 8;
                    continue;
                }
                // yyyy-mm-dd
                if digits(4)
                    && at(4, '-')
                    && rest.len() >= 10
                    && rest[5..7].iter().all(char::is_ascii_digit)
                    && at(7, '-')
                    && rest[8..10].iter().all(char::is_ascii_digit)
                {
                    out.push_str("yyyy-mm-dd");
                    i += 10;
                    continue;
                }
                // <n><unit> ago
                if rest.first().is_some_and(char::is_ascii_digit) {
                    let n = rest.iter().take_while(|c| c.is_ascii_digit()).count();
                    let unit = rest[n..]
                        .iter()
                        .take_while(|c| c.is_ascii_alphabetic())
                        .count();
                    let tail: String = rest[n + unit..].iter().take(4).collect();
                    if unit > 0 && tail == " ago" {
                        // Same width, so the columns after it stay put.
                        let width = n + unit + 4;
                        let _ = write!(out, "{:<width$}", "N ago");
                        i += width;
                        continue;
                    }
                }
                out.push(chars[i]);
                i += 1;
            }
            out.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

fn check(name: &str, app: &mut App) {
    // The same frame with or without the assistant built in.
    app.assistant.status = crate::assistant::Status::Off("snapshot".to_owned());
    let frame = normalize(&screen(app, W, H));
    let file = path(name);
    if std::env::var_os("BDAG_UPDATE_SNAPSHOTS").is_some() {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, &frame).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&file).unwrap_or_else(|_| {
        panic!(
            "no snapshot {}: run with BDAG_UPDATE_SNAPSHOTS=1 to create it\n{frame}",
            file.display()
        )
    });
    if expected != frame {
        let diff: Vec<String> = expected
            .lines()
            .zip(frame.lines())
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .take(6)
            .map(|(i, (a, b))| format!("line {}:\n  - {a}\n  + {b}", i + 1))
            .collect();
        panic!(
            "{name} changed (BDAG_UPDATE_SNAPSHOTS=1 rewrites it):\n{}\n\nnow:\n{frame}",
            diff.join("\n")
        );
    }
}

fn key(code: KeyCode) -> Event {
    Event::Key(KeyStroke {
        key: code,
        modifiers: Modifiers::NONE,
    })
}

#[test]
fn normalizing_hides_the_clock() {
    assert_eq!(
        normalize("at 20:46:40 on 2026-12-01, 12d ago · 3m ago  \nnext"),
        "at hh:mm:ss on yyyy-mm-dd, N ago   · N ago\nnext\n"
    );
    assert_eq!(normalize("30s · ×2"), "30s · ×2\n");
}

#[test]
fn snapshot_assets() {
    let mut app = app_with_data("staging");
    check("assets", &mut app);
}

#[test]
fn snapshot_graph() {
    let mut app = app_with_big_graph();
    let _ = app.on_event(&ch('V'));
    let _ = app.go(Target::Asset {
        key: "silver/us/payments".to_owned(),
    });
    check("graph", &mut app);
    let _ = app.on_event(&ch('Z'));
    check("graph_folded", &mut app);
}

#[test]
fn snapshot_runs_and_run_page() {
    let mut app = app_with_data("staging");
    let _ = app.on_event(&ch('2'));
    check("runs", &mut app);
    open_sample_run(&mut app);
    check("run_page", &mut app);
}

#[test]
fn snapshot_other_screens() {
    let mut app = app_with_data("staging");
    let _ = app.on_event(&ch('3'));
    check("automation", &mut app);
    let _ = app.on_event(&ch('4'));
    check("backfills", &mut app);
    let _ = app.on_event(&ch('5'));
    check("locations", &mut app);
    let _ = app.on_event(&ch('1'));
    let _ = app.on_event(&ch(':'));
    check("palette", &mut app);
    let _ = app.on_event(&key(KeyCode::Escape));
    let _ = app.on_event(&ch('?'));
    check("help", &mut app);
}

#[test]
fn snapshot_ascii() {
    let mut app = app_with_data("staging");
    app.output.ascii = true;
    check("assets_ascii", &mut app);
}

#[test]
fn snapshot_context_menu() {
    let mut app = app_with_data("staging");
    let _ = screen(&mut app, W, H);
    let list = app
        .regions
        .borrow()
        .lists
        .iter()
        .find(|l| l.kind == crate::state::ListKind::Assets)
        .unwrap()
        .rect;
    let _ = app.on_event(&Event::Mouse(bmux_tui::event::MouseEvent::new(
        bmux_tui::event::MouseEventKind::Down(bmux_tui::event::MouseButton::Right),
        bmux_tui::geometry::Point::new(list.x + 6, list.y + 1),
    )));
    check("context_menu", &mut app);
}

#[test]
fn snapshot_model_picker() {
    let mut app = app_with_data("staging");
    app.assistant.models = crate::tests::sample_models();
    app.assistant.model = Some(1);
    app.assistant.effort = Some("high".to_owned());
    let _ = app.open_model_picker();
    check("model_picker", &mut app);
}

#[test]
fn snapshot_launch_dialog() {
    use bdag_client::models::PartitionState::{Failed as F, Materialized as M, Missing as X};
    let mut app = app_with_data("staging");
    let _ = app.go(Target::Asset {
        key: "silver/eu/orders/orders_daily".to_owned(),
    });
    let _ = app.on_event(&ch('m'));
    let states: Vec<_> = (0..28)
        .map(|i| match i % 9 {
            3 => F,
            5 | 6 => X,
            _ => M,
        })
        .collect();
    let request = app.launch_requests;
    let _ = app.partition_spaces_loaded(
        request,
        Ok(vec![crate::tests::daily_space(
            "silver/eu/orders/orders_daily",
            &states,
        )]),
    );
    let _ = app.on_event(&ch('b'));
    check("launch_dialog", &mut app);
}
