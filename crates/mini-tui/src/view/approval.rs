//! Centered modal for pending interactions: tool approvals (y/a/n/m keys)
//! and mode questions (numbered options + free text). The modal floats over
//! the transcript; `Clear` erases what is underneath.

use mini_core::ToolEffect;
use mini_core::protocol::PendingInteraction;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, Paragraph};

use super::{chat::CURSOR, truncate_chars, wrap_line};
use crate::app::AppState;

/// Pretty-printed args budget inside the modal.
const MAX_ARG_LINES: usize = 8;

pub fn draw_modal(frame: &mut Frame, screen: Rect, app: &AppState, pending: &PendingInteraction) {
    let (title, lines) = match pending {
        PendingInteraction::Approval { call, effect, reason, .. } => {
            (" approval required ", approval_lines(app, call, *effect, reason))
        }
        PendingInteraction::Question { prompt, options, .. } => {
            (" question ", question_lines(app, prompt, options))
        }
    };

    let width = screen.width.saturating_sub(6).clamp(20, 72);
    let inner_w = width.saturating_sub(2) as usize;
    let wrapped: Vec<Line<'static>> =
        lines.iter().flat_map(|l| wrap_line(l, inner_w)).collect();
    let height = (wrapped.len() as u16 + 2).min(screen.height.saturating_sub(2));
    let area = centered(screen, width, height);

    let block = Block::bordered()
        .title(Span::styled(title, Style::new().bold()))
        .border_style(Style::new().fg(Color::Yellow));
    frame.render_widget(Clear, area);
    frame.render_widget(Paragraph::new(Text::from(wrapped)).block(block), area);
}

fn approval_lines(
    app: &AppState,
    call: &mini_core::ToolCall,
    effect: ToolEffect,
    reason: &str,
) -> Vec<Line<'static>> {
    let badge = match effect {
        ToolEffect::ReadOnly => Span::styled("[read-only]", Style::new().fg(Color::Green)),
        ToolEffect::Mutating => Span::styled("[mutating]", Style::new().fg(Color::Yellow)),
        ToolEffect::Execute => Span::styled("[execute]", Style::new().fg(Color::Red)),
    };
    let mut lines = vec![Line::from(vec![
        Span::styled("⚒ ", Style::new().fg(Color::Yellow)),
        Span::styled(call.name.clone(), Style::new().bold()),
        Span::raw(" "),
        badge,
    ])];

    // Pretty-printed args, truncated: enough to judge, never a wall.
    let pretty = serde_json::to_string_pretty(&call.arguments)
        .unwrap_or_else(|_| call.arguments.to_string());
    let arg_lines: Vec<&str> = pretty.lines().collect();
    for l in arg_lines.iter().take(MAX_ARG_LINES) {
        lines.push(Line::from(Span::styled(
            format!("  {}", truncate_chars(l, 64)),
            Style::new().fg(Color::Gray),
        )));
    }
    if arg_lines.len() > MAX_ARG_LINES {
        lines.push(Line::from(Span::styled(
            format!("  … {} more lines", arg_lines.len() - MAX_ARG_LINES),
            Style::new().fg(Color::DarkGray),
        )));
    }

    lines.push(Line::from(Span::styled(
        format!("reason: {reason}"),
        Style::new().fg(Color::DarkGray),
    )));
    lines.push(Line::default());

    match &app.deny_input {
        Some(buf) => {
            // 'm' opened the inline deny-message input.
            lines.push(Line::from(vec![
                Span::styled("deny message ❯ ", Style::new().fg(Color::Red).bold()),
                Span::raw(buf.clone()),
                Span::styled(CURSOR, Style::new().fg(Color::Red)),
            ]));
            lines.push(Line::from(Span::styled(
                "enter send · esc back",
                Style::new().fg(Color::DarkGray),
            )));
        }
        None => lines.push(Line::from(Span::styled(
            "[y] approve  [a] always  [n] deny  [m] deny w/ message  [esc] cancel turn",
            Style::new().fg(Color::DarkGray),
        ))),
    }
    lines
}

fn question_lines(app: &AppState, prompt: &str, options: &[String]) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = prompt
        .lines()
        .map(|l| Line::from(Span::styled(l.to_string(), Style::new().bold())))
        .collect();
    lines.push(Line::default());
    // The keymap only binds digits 1..=9; anything past that is unreachable,
    // so don't pretend otherwise.
    for (i, opt) in options.iter().take(9).enumerate() {
        lines.push(Line::from(vec![
            Span::styled(format!("  {}. ", i + 1), Style::new().fg(Color::Cyan).bold()),
            Span::raw(opt.clone()),
        ]));
    }
    lines.push(Line::default());
    lines.push(Line::from(vec![
        Span::styled("❯ ", Style::new().fg(Color::Cyan).bold()),
        Span::raw(app.question_input.clone()),
        Span::styled(CURSOR, Style::new().fg(Color::Cyan)),
    ]));
    let hint = if options.is_empty() {
        "type an answer · enter send · esc cancel turn"
    } else {
        "[1-9] choose · or type an answer · enter send · esc cancel turn"
    };
    lines.push(Line::from(Span::styled(hint, Style::new().fg(Color::DarkGray))));
    lines
}

pub(super) fn centered(screen: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(screen.width);
    let h = height.min(screen.height);
    Rect {
        x: screen.x + (screen.width.saturating_sub(w)) / 2,
        y: screen.y + (screen.height.saturating_sub(h)) / 2,
        width: w,
        height: h,
    }
}
