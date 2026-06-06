//! Transcript rendering: every `TranscriptCell` variant becomes styled
//! lines, hard-wrapped to the viewport, with PgUp/PgDn scrollback that
//! sticks to the bottom while `scroll_up == 0`.
//!
//! Cell shapes:
//! - User: `you ❯ text` (continuation lines indented)
//! - Assistant: plain text; a `▌` cursor marks a still-streaming cell
//! - Reasoning: dim italic; collapsed to `✻ thinking…` unless expanded
//! - ToolCall: rendered by [`super::toolcall`]
//! - Plan: a left-bordered box (`┌─ plan` / `│ …` / `└─`)
//! - Subagent: `↳ id: task — status`, indented by nesting depth
//! - Notice / Error: single styled lines

use mini_core::protocol::TranscriptCell;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;

use super::{toolcall, wrap_line};
use crate::app::AppState;

/// Streaming-cell cursor glyph.
pub const CURSOR: &str = "▌";

pub fn draw(frame: &mut Frame, area: Rect, app: &mut AppState) {
    // Remember the viewport height as the PgUp/PgDn stride.
    app.last_view_height = area.height;
    let width = area.width.max(1) as usize;

    let mut lines: Vec<Line<'static>> = Vec::new();
    for (i, cell) in app.snapshot.transcript.iter().enumerate() {
        if i > 0 {
            lines.push(Line::default()); // breathing room between cells
        }
        cell_lines(cell, app, &mut lines);
    }
    let wrapped: Vec<Line<'static>> =
        lines.iter().flat_map(|l| wrap_line(l, width)).collect();

    // scroll_up counts lines from the bottom: 0 sticks to the latest output
    // and naturally follows new content.
    let height = area.height as usize;
    let max_up = wrapped.len().saturating_sub(height);
    if app.scroll_up > max_up {
        app.scroll_up = max_up;
    }
    let top = max_up - app.scroll_up;
    let visible: Vec<Line<'static>> = wrapped.into_iter().skip(top).take(height).collect();
    frame.render_widget(Paragraph::new(Text::from(visible)), area);
}

fn cell_lines(cell: &TranscriptCell, app: &AppState, out: &mut Vec<Line<'static>>) {
    match cell {
        TranscriptCell::User { text } => {
            let prefix = Span::styled("you ❯ ", Style::new().fg(Color::Cyan).bold());
            push_prefixed(out, prefix, "      ", text, Style::default());
        }
        TranscriptCell::Assistant { text, done } => {
            for l in text.lines() {
                out.push(Line::from(l.to_string()));
            }
            if text.is_empty() && !done {
                out.push(Line::default());
            }
            if !done {
                // Streaming: cursor at the end of the last line.
                if let Some(last) = out.last_mut() {
                    last.push_span(Span::styled(CURSOR, Style::new().fg(Color::Cyan)));
                }
            }
        }
        TranscriptCell::Reasoning { text, done } => {
            let dim = Style::new()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::ITALIC);
            if app.thinking_expanded {
                out.push(Line::from(Span::styled("✻ thinking", dim)));
                for l in text.lines() {
                    out.push(Line::from(Span::styled(format!("  {l}"), dim)));
                }
                if !done {
                    out.push(Line::from(Span::styled(format!("  {CURSOR}"), dim)));
                }
            } else {
                let label = if *done {
                    "✻ thinking… (ctrl+t to expand)"
                } else {
                    "✻ thinking…"
                };
                out.push(Line::from(Span::styled(label, dim)));
            }
        }
        TranscriptCell::ToolCall {
            name,
            args,
            output,
            is_error,
            truncated,
            done,
            ..
        } => {
            toolcall::cell_lines(
                name,
                args,
                output,
                *is_error,
                *truncated,
                *done,
                app.tools_expanded,
                out,
            );
        }
        TranscriptCell::Plan { markdown } => {
            let style = Style::new().fg(Color::Blue);
            out.push(Line::from(Span::styled("┌─ plan", style.bold())));
            for l in markdown.lines() {
                out.push(Line::from(vec![
                    Span::styled("│ ", style),
                    Span::raw(l.to_string()),
                ]));
            }
            out.push(Line::from(Span::styled("└─", style)));
        }
        TranscriptCell::Subagent { agent, task, depth, result_preview, done } => {
            let indent = "  ".repeat(*depth as usize);
            let style = Style::new().fg(Color::Magenta);
            let status = if !done {
                "running…".to_string()
            } else if result_preview.is_empty() {
                "done".to_string()
            } else {
                // Previews can be multi-line; the header shows the first.
                result_preview.lines().next().unwrap_or("done").to_string()
            };
            out.push(Line::from(vec![
                Span::styled(format!("{indent}↳ {agent}: "), style.bold()),
                Span::raw(task.clone()),
                Span::styled(format!(" — {status}"), style),
            ]));
        }
        TranscriptCell::Notice { text } => {
            out.push(Line::from(Span::styled(
                format!("• {text}"),
                Style::new().fg(Color::DarkGray),
            )));
        }
        TranscriptCell::Error { text } => {
            out.push(Line::from(Span::styled(
                format!("✖ {text}"),
                Style::new().fg(Color::Red),
            )));
        }
        // `TranscriptCell` is #[non_exhaustive]: render future variants as
        // their debug name rather than dropping them silently.
        other => {
            out.push(Line::from(Span::styled(
                format!("[unrenderable cell: {other:?}]"),
                Style::new().fg(Color::DarkGray),
            )));
        }
    }
}

/// `prefix` on the first line, `cont_indent` on the rest.
fn push_prefixed(
    out: &mut Vec<Line<'static>>,
    prefix: Span<'static>,
    cont_indent: &str,
    text: &str,
    body: Style,
) {
    let mut lines = text.lines();
    let first = lines.next().unwrap_or("");
    out.push(Line::from(vec![prefix, Span::styled(first.to_string(), body)]));
    for l in lines {
        out.push(Line::from(Span::styled(format!("{cont_indent}{l}"), body)));
    }
}
