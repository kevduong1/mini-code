//! Frame composition: transcript on top, multiline input bar, one status
//! line, and a centered modal over everything while an interaction is
//! pending. All drawing reads `AppState` — there is no retained widget
//! state, so render tests can drive [`draw`] against a `TestBackend`.

pub mod approval;
pub mod chat;
pub mod picker;
pub mod status;
pub mod toolcall;

use mini_core::slash;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::AppState;

pub fn draw(frame: &mut Frame, app: &mut AppState) {
    let area = frame.area();
    // The input bar grows with its content (1..=5 text rows + border).
    let input_rows = (app.editor.line_count() as u16).clamp(1, 5);
    let banner = banner_lines(app);
    let [chat_area, banner_area, input_area, status_area] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(banner.len() as u16),
        Constraint::Length(input_rows + 2),
        Constraint::Length(1),
    ])
    .areas(area);

    chat::draw(frame, chat_area, app);
    if !banner.is_empty() {
        frame.render_widget(Paragraph::new(banner), banner_area);
    }
    draw_input(frame, input_area, app);
    status::draw(frame, status_area, app);

    if let Some(pending) = app.snapshot.pending.clone() {
        approval::draw_modal(frame, area, app, &pending);
    }
    // The /resume picker wins visually (it also owns the keyboard).
    if let Some(picker) = &app.picker {
        picker::draw(frame, area, picker);
    }
}

/// The dim strip above the input bar: a live command hint while the input
/// is a single `/`-prefixed token, else any pending local flash (the /help
/// listing, unknown-command errors). Empty = no strip.
fn banner_lines(app: &AppState) -> Vec<Line<'static>> {
    let dim = Style::new().fg(Color::DarkGray);
    let text = app.editor.text();
    if let Some(token) = text.strip_prefix('/')
        && !token.contains(char::is_whitespace)
        && !token.contains('/')
    {
        let hits = slash::matching(token);
        if !hits.is_empty() {
            return hits
                .iter()
                .map(|c| Line::styled(format!(" {} {}", c.usage, c.describe), dim))
                .collect();
        }
    }
    match &app.flash {
        Some(msg) => {
            msg.lines().take(6).map(|l| Line::styled(format!(" {l}"), dim)).collect()
        }
        None => Vec::new(),
    }
}

fn draw_input(frame: &mut Frame, area: ratatui::layout::Rect, app: &AppState) {
    let block = ratatui::widgets::Block::bordered();
    let inner = block.inner(area);
    frame.render_widget(block, area);
    frame.render_widget(app.editor.widget(), inner);
}

/// Hard-wrap one styled line at `width` characters, splitting spans as
/// needed. Char-count based (not terminal cell width): scroll math stays
/// exact and the rare wide glyph merely truncates a cell early.
pub fn wrap_line(line: &Line<'_>, width: usize) -> Vec<Line<'static>> {
    if width == 0 {
        return vec![Line::default()];
    }
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut cur: Vec<Span<'static>> = Vec::new();
    let mut cur_len = 0usize;
    for span in &line.spans {
        let mut rest: &str = span.content.as_ref();
        while !rest.is_empty() {
            let avail = width - cur_len;
            if avail == 0 {
                out.push(Line::from(std::mem::take(&mut cur)));
                cur_len = 0;
                continue;
            }
            let chars = rest.chars().count();
            if chars <= avail {
                cur.push(Span::styled(rest.to_string(), span.style));
                cur_len += chars;
                break;
            }
            // Split point: byte offset of the (avail+1)-th char.
            let split = rest
                .char_indices()
                .nth(avail)
                .map(|(i, _)| i)
                .unwrap_or(rest.len());
            let (head, tail) = rest.split_at(split);
            cur.push(Span::styled(head.to_string(), span.style));
            out.push(Line::from(std::mem::take(&mut cur)));
            cur_len = 0;
            rest = tail;
        }
    }
    out.push(Line::from(cur));
    out
}

/// Single-line truncation with an ellipsis, char-count based.
pub(crate) fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let keep = max.saturating_sub(1);
    let mut out: String = s.chars().take(keep).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use ratatui::style::Style;

    use super::*;

    fn flat(lines: &[Line<'_>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
            .collect()
    }

    #[test]
    fn wrap_splits_long_spans_and_keeps_style() {
        let line = Line::from(vec![
            Span::styled("abcde", Style::new().bold()),
            Span::raw("fghij"),
        ]);
        let wrapped = wrap_line(&line, 4);
        assert_eq!(flat(&wrapped), vec!["abcd", "efgh", "ij"]);
        assert_eq!(wrapped[0].spans[0].style, Style::new().bold());
        // "e" came from the bold span, "fgh" from the raw one.
        assert_eq!(wrapped[1].spans[0].content.as_ref(), "e");
        assert_eq!(wrapped[1].spans[0].style, Style::new().bold());
    }

    #[test]
    fn wrap_short_line_is_identity() {
        let line = Line::from("hi");
        assert_eq!(flat(&wrap_line(&line, 80)), vec!["hi"]);
    }

    #[test]
    fn wrap_empty_line_survives() {
        assert_eq!(flat(&wrap_line(&Line::default(), 10)), vec![""]);
    }

    #[test]
    fn truncate_adds_ellipsis() {
        assert_eq!(truncate_chars("hello world", 5), "hell…");
        assert_eq!(truncate_chars("hi", 5), "hi");
    }
}
