//! Tool-call cell rendering: a one-line header
//! `⚒ name(args preview) status` followed by an indented output preview —
//! the last 3 lines by default, everything when expanded (Ctrl+O).

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use super::truncate_chars;

/// Output lines shown while collapsed.
const PREVIEW_LINES: usize = 3;
/// Header args preview budget, chars.
const ARGS_PREVIEW: usize = 60;

#[allow(clippy::too_many_arguments)] // mirrors the TranscriptCell fields
pub fn cell_lines(
    name: &str,
    args: &serde_json::Value,
    output: &str,
    is_error: bool,
    truncated: bool,
    done: bool,
    expanded: bool,
    out: &mut Vec<Line<'static>>,
) {
    let status = if !done {
        Span::styled("…", Style::new().fg(Color::Yellow))
    } else if is_error {
        Span::styled("✗", Style::new().fg(Color::Red).bold())
    } else {
        Span::styled("✓", Style::new().fg(Color::Green))
    };
    out.push(Line::from(vec![
        Span::styled("⚒ ", Style::new().fg(Color::Yellow)),
        Span::styled(name.to_string(), Style::new().bold()),
        Span::raw(format!("({}) ", args_preview(args))),
        status,
    ]));

    let body = Style::new().fg(Color::DarkGray);
    let lines: Vec<&str> = output.lines().collect();
    let (skipped, shown) = if expanded || lines.len() <= PREVIEW_LINES {
        (0, &lines[..])
    } else {
        let n = lines.len() - PREVIEW_LINES;
        (n, &lines[n..])
    };
    if skipped > 0 {
        out.push(Line::from(Span::styled(
            format!("  │ … {skipped} more lines (ctrl+o to expand)"),
            body,
        )));
    }
    for l in shown {
        out.push(Line::from(Span::styled(format!("  │ {l}"), body)));
    }
    if truncated {
        out.push(Line::from(Span::styled(
            "  │ (output truncated)".to_string(),
            body,
        )));
    }
}

/// One-line `key: value, …` preview of the call arguments.
pub fn args_preview(args: &serde_json::Value) -> String {
    let flat = match args {
        serde_json::Value::Object(map) => map
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    };
    // Newlines inside string args would break the one-line header.
    let flat = flat.replace('\n', "\\n");
    truncate_chars(&flat, ARGS_PREVIEW)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_preview_is_flat_and_bounded() {
        // serde_json orders object keys alphabetically; don't assume more.
        let args = serde_json::json!({"path": "src/main.rs", "limit": 5});
        let preview = args_preview(&args);
        assert!(preview.contains(r#"path: "src/main.rs""#), "{preview}");
        assert!(preview.contains("limit: 5"), "{preview}");

        let long = serde_json::json!({"content": "x".repeat(200)});
        assert!(args_preview(&long).chars().count() <= 60);

        let multiline = serde_json::json!({"cmd": "a\nb"});
        assert!(!args_preview(&multiline).contains('\n'));
    }

    #[test]
    fn collapsed_output_shows_last_three_lines() {
        let mut out = Vec::new();
        cell_lines(
            "bash",
            &serde_json::json!({"cmd": "ls"}),
            "l1\nl2\nl3\nl4\nl5",
            false,
            false,
            true,
            false,
            &mut out,
        );
        let text: Vec<String> = out
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert!(text[0].contains("⚒ bash"));
        assert!(text[1].contains("2 more lines"));
        assert!(text.iter().any(|l| l.contains("l5")));
        assert!(!text.iter().any(|l| l.contains("l2")));
    }

    #[test]
    fn expanded_output_shows_everything() {
        let mut out = Vec::new();
        cell_lines(
            "bash",
            &serde_json::json!({"cmd": "ls"}),
            "l1\nl2\nl3\nl4",
            false,
            true,
            true,
            true,
            &mut out,
        );
        let text: Vec<String> = out
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert!(text.iter().any(|l| l.contains("l1")));
        assert!(text.iter().any(|l| l.contains("(output truncated)")));
    }
}
