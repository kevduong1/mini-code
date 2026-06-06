//! One-line status bar:
//! `{model} · {mode} · ↑{prompt}t ↓{completion}t{~} · {spinner|idle}`,
//! with a right-aligned quit-confirm hint after the first Ctrl+C.
//!
//! The spinner frame derives from `app.tick` (advanced by the event-loop
//! interval), never from the wall clock — render tests stay deterministic.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::AppState;

const SPINNER: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];

pub fn draw(frame: &mut Frame, area: Rect, app: &AppState) {
    let model = if app.snapshot.model.is_empty() {
        "(starting)"
    } else {
        &app.snapshot.model
    };
    let usage = app.snapshot.usage_total;
    let est = if app.usage_estimated { "~" } else { "" };
    let state = if app.snapshot.turn_active {
        SPINNER[app.tick as usize % SPINNER.len()]
    } else {
        "idle"
    };
    let left = format!(
        " {model} · {} · ↑{}t ↓{}t{est} · {state}",
        app.snapshot.mode, usage.prompt_tokens, usage.completion_tokens,
    );

    let right = if app.quit_armed.is_some() {
        "ctrl+c again to quit ".to_string()
    } else {
        "pgup/pgdn scroll · shift+tab mode ".to_string()
    };

    // Left text, padding, right-aligned hint — single styled line.
    let width = area.width as usize;
    let pad = width
        .saturating_sub(left.chars().count())
        .saturating_sub(right.chars().count());
    let bar = Line::from(vec![
        Span::raw(left),
        Span::raw(" ".repeat(pad)),
        Span::styled(
            right,
            if app.quit_armed.is_some() {
                Style::new().fg(Color::Yellow).bold()
            } else {
                Style::new().fg(Color::DarkGray)
            },
        ),
    ])
    .style(Style::new().bg(Color::Black).fg(Color::White));
    frame.render_widget(Paragraph::new(bar), area);
}
