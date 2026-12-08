//! The assistant panel: transcript, permission prompts, composer.

use bdag_assistant_models::TranscriptItem;
use bdag_theme::{Theme, Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};

use super::panel_bg;
use crate::assistant::Status;
use crate::state::{App, Focus};
use crate::ui;

/// Render the panel into `area`.
pub fn render(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    super::pane_region(app, crate::state::Focus::Assistant, area);
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let focused = app.focus == Focus::Assistant;
    let panel = &app.assistant;
    let mut title = vec![Span::styled("✦ Assistant", theme.title().bg(bg))];
    if let Some(model) = panel
        .model_choice()
        .map(|m| m.label)
        .or_else(|| panel.transcript.as_ref().and_then(|t| t.model.clone()))
    {
        title.push(Span::styled(format!("  {model}"), theme.muted().bg(bg)));
    }
    if let Some(cost) = panel.transcript.as_ref().and_then(|t| t.cost.clone()) {
        title.push(Span::styled(format!("  {cost}"), theme.muted().bg(bg)));
    }
    let inner = ui::panel(
        cx,
        area,
        &theme,
        Some(&Line::from_spans(title)),
        focused,
        bg,
    );
    if inner.height < 4 {
        return;
    }
    let composer_h: u16 = 3;
    let body = Rect::new(
        inner.x,
        inner.y,
        inner.width,
        inner.height.saturating_sub(composer_h),
    );
    match &panel.status {
        Status::Off(reason) => {
            super::placeholder(cx, body, &theme, app.tick, false, None, reason);
            return;
        }
        Status::Unavailable(reason) => {
            super::placeholder(cx, body, &theme, app.tick, false, Some(reason), "");
            return;
        }
        Status::Idle | Status::Connecting if panel.transcript.is_none() => {
            super::placeholder(cx, body, &theme, app.tick, true, None, "");
            composer(
                app,
                cx,
                Rect::new(inner.x, body.bottom(), inner.width, composer_h),
            );
            return;
        }
        _ => {}
    }
    let lines = transcript_lines(app, &theme, usize::from(body.width));
    if lines.is_empty() {
        let hint = format!(
            "Ask about what you see. The assistant reads the Dagster API, the project source, Postgres (read-only) and pods; writes always ask you first.\n\nenv: {}{}",
            app.env_name,
            if app.env.protected {
                " (protected)"
            } else {
                ""
            }
        );
        for (y, line) in (body.y + 1..body.bottom()).zip(ui::wrap(&hint, usize::from(body.width))) {
            ui::put_str(cx, body.x, y, body.width, &line, theme.muted().bg(bg));
        }
    } else {
        let height = usize::from(body.height);
        let max_scroll = lines.len().saturating_sub(height);
        let scroll = panel.scroll.min(max_scroll);
        let end = lines.len() - scroll;
        let start = end.saturating_sub(height);
        for (i, line) in lines[start..end].iter().enumerate() {
            ui::put(
                cx,
                body.x,
                body.y + u16::try_from(i).unwrap_or(0),
                body.width,
                line,
            );
        }
    }
    composer(
        app,
        cx,
        Rect::new(inner.x, body.bottom(), inner.width, composer_h),
    );
}

fn composer(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let raised = color(theme.raised);
    let panel = &app.assistant;
    let focused = app.focus == Focus::Assistant;
    ui::put_str(
        cx,
        area.x,
        area.y,
        area.width,
        &"─".repeat(usize::from(area.width)),
        theme.border().bg(panel_bg(&theme)),
    );
    let row = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    ui::fill(cx, row, Style::new().bg(raised));
    let status = if panel.busy() {
        format!("{} working… esc stops", ui::spinner(app.tick))
    } else if let Status::Ready(runtime) = &panel.status {
        runtime.clone()
    } else if matches!(panel.status, Status::Connecting | Status::Idle) {
        format!("{} connecting…", ui::spinner(app.tick))
    } else {
        String::new()
    };
    let text = panel.composer.value();
    let shown = if text.is_empty() {
        Span::styled(panel.composer.placeholder.clone(), theme.muted().bg(raised))
    } else {
        // Show the tail of long input.
        let w = usize::from(area.width.saturating_sub(4));
        let chars: Vec<char> = text.chars().collect();
        let tail: String = chars[chars.len().saturating_sub(w)..].iter().collect();
        Span::styled(tail, theme.text().bg(raised))
    };
    ui::put(
        cx,
        row.x,
        row.y,
        row.width,
        &Line::from_spans(vec![
            Span::styled("› ", theme.accent().bg(raised)),
            shown,
            Span::styled(if focused { "▏" } else { "" }, theme.accent().bg(raised)),
        ]),
    );
    if row.height > 1 {
        ui::put_str(
            cx,
            row.x,
            row.y + 1,
            row.width,
            &ui::ellipsize(&status, usize::from(row.width)),
            theme.muted().bg(raised).add_modifier(Modifier::ITALIC),
        );
    }
}

/// The transcript as display lines.
#[allow(clippy::too_many_lines)] // one arm per transcript item kind
fn transcript_lines(app: &App, theme: &Theme, width: usize) -> Vec<Line> {
    let bg = panel_bg(theme);
    let mut out: Vec<Line> = Vec::new();
    let Some(t) = &app.assistant.transcript else {
        return out;
    };
    let push_wrapped = |out: &mut Vec<Line>, prefix: &str, text: &str, style: Style| {
        let w = width.saturating_sub(ui::width_of(prefix).into()).max(8);
        let mut in_code = false;
        for raw in text.lines() {
            if raw.trim_start().starts_with("```") {
                in_code = !in_code;
                continue;
            }
            let line_style = if in_code {
                theme.tone_text(Tone::Special).bg(bg)
            } else if raw.starts_with('#') {
                style.add_modifier(Modifier::BOLD)
            } else {
                style
            };
            let raw = if in_code {
                raw.to_owned()
            } else {
                raw.trim_start_matches('#').trim_start().replace("**", "")
            };
            for (i, piece) in ui::wrap(&raw, w).into_iter().enumerate() {
                out.push(Line::from_spans(vec![
                    Span::styled(
                        if i == 0 {
                            prefix.to_owned()
                        } else {
                            " ".repeat(ui::width_of(prefix).into())
                        },
                        theme.muted().bg(bg),
                    ),
                    Span::styled(piece, line_style),
                ]));
            }
        }
    };
    for item in &t.items {
        match item {
            TranscriptItem::User { text } => {
                out.push(Line::from_spans(Vec::new()));
                push_wrapped(
                    &mut out,
                    "› ",
                    text,
                    theme.accent().bg(bg).add_modifier(Modifier::BOLD),
                );
            }
            TranscriptItem::Assistant { text, .. } => {
                out.push(Line::from_spans(Vec::new()));
                push_wrapped(&mut out, "", text, theme.text().bg(bg));
            }
            TranscriptItem::Reasoning { text } => {
                let first = text.lines().next().unwrap_or_default();
                push_wrapped(
                    &mut out,
                    "  ",
                    &format!("thinking: {first}"),
                    theme.muted().bg(bg).add_modifier(Modifier::ITALIC),
                );
            }
            TranscriptItem::Tool {
                name,
                status,
                summary,
                result,
            } => {
                let (glyph, tone) = match status.as_str() {
                    "done" => ("✓", Tone::Success),
                    "error" => ("✗", Tone::Error),
                    "denied" => ("⊘", Tone::Warning),
                    "waiting" => ("?", Tone::Warning),
                    _ => ("●", Tone::Info),
                };
                out.push(Line::from_spans(vec![
                    Span::styled(format!("  {glyph} "), theme.tone_text(tone).bg(bg)),
                    Span::styled(name.clone(), theme.tone_text(Tone::Special).bg(bg)),
                    Span::styled(
                        format!(
                            " {}",
                            ui::ellipsize(summary, width.saturating_sub(name.len() + 6))
                        ),
                        theme.muted().bg(bg),
                    ),
                ]));
                if status == "error"
                    && let Some(result) = result
                {
                    push_wrapped(
                        &mut out,
                        "    ",
                        result.lines().next().unwrap_or_default(),
                        theme.tone_text(Tone::Error).bg(bg),
                    );
                }
            }
            TranscriptItem::Permission { tool, summary, .. } => {
                out.push(Line::from_spans(Vec::new()));
                out.push(Line::from_spans(vec![Span::styled(
                    format!(" ? {tool} wants to run "),
                    theme.badge(Tone::Warning),
                )]));
                push_wrapped(&mut out, "   ", summary, theme.text().bg(bg));
                out.push(Line::from_spans(vec![
                    Span::styled("   ", Style::new().bg(bg)),
                    Span::styled(" y ", theme.key()),
                    Span::styled(" allow  ", theme.muted().bg(bg)),
                    Span::styled(" a ", theme.key()),
                    Span::styled(" always  ", theme.muted().bg(bg)),
                    Span::styled(" n ", theme.key()),
                    Span::styled(" deny  ", theme.muted().bg(bg)),
                    Span::styled(" d ", theme.key()),
                    Span::styled(" never", theme.muted().bg(bg)),
                ]));
            }
            TranscriptItem::Notice { text, error } => {
                let style = if *error {
                    theme.tone_text(Tone::Error).bg(bg)
                } else {
                    theme.muted().bg(bg)
                };
                push_wrapped(&mut out, "  ", text, style);
            }
        }
    }
    if let Some(thinking) = &t.thinking
        && t.turn_active
    {
        let last = thinking.lines().last().unwrap_or_default();
        push_wrapped(
            &mut out,
            "  ",
            &format!("{} {last}", ui::spinner(app.tick)),
            theme.muted().bg(bg).add_modifier(Modifier::ITALIC),
        );
    }
    if let Some(error) = &t.error {
        push_wrapped(&mut out, "  ", error, theme.tone_text(Tone::Error).bg(bg));
    }
    out
}
