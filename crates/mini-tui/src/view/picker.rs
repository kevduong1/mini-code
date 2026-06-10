//! Centered modal for the /resume session picker: one row per saved
//! session (time, first-message preview, dim id), newest first.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, Paragraph};

use super::{approval::centered, truncate_chars};
use crate::app::SessionPicker;

pub fn draw(frame: &mut Frame, screen: Rect, picker: &SessionPicker) {
    let width = screen.width.saturating_sub(6).clamp(20, 72);
    let inner_w = width.saturating_sub(2) as usize;

    let mut lines: Vec<Line<'static>> = Vec::with_capacity(picker.sessions.len() + 1);
    for (i, meta) in picker.sessions.iter().enumerate() {
        let time = mini_core::session_store::format_unix(meta.updated_unix);
        // " " + time(16) + "  " + preview + "  " + id(20) == inner_w.
        let preview_w = inner_w.saturating_sub(1 + 16 + 2 + 2 + 20).max(8);
        let mut spans = vec![
            Span::styled(format!(" {time}  "), Style::new().fg(Color::Cyan)),
            Span::raw(format!(
                "{:<preview_w$}",
                truncate_chars(&meta.preview, preview_w),
            )),
            Span::styled(format!("  {}", meta.id), Style::new().fg(Color::DarkGray)),
        ];
        if i == picker.selected {
            for s in &mut spans {
                s.style = s.style.add_modifier(Modifier::REVERSED);
            }
        }
        lines.push(Line::from(spans));
    }
    lines.push(Line::from(Span::styled(
        " ↑/↓ select · enter resume · esc cancel",
        Style::new().fg(Color::DarkGray),
    )));

    let height = (lines.len() as u16 + 2).min(screen.height.saturating_sub(2));
    let area = centered(screen, width, height);
    let block = Block::bordered()
        .title(Span::styled(" resume session ", Style::new().bold()))
        .border_style(Style::new().fg(Color::Cyan));
    frame.render_widget(Clear, area);
    frame.render_widget(Paragraph::new(Text::from(lines)).block(block), area);
}
