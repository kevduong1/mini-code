//! Shared output shaping for every built-in tool.
//!
//! `shape(text, limits, bias)` enforces BOTH `limits.max_bytes` and
//! `limits.max_lines` and returns the shaped text plus a `truncated` flag.
//!
//! - `Bias::Head`: keep the head, then `… [truncated: N more lines]` —
//!   right for file reads and listings where the model asked for the start.
//! - `Bias::Tail` (bash): keep the FIRST ~10 lines AND the tail, with
//!   `… [truncated: N lines elided] …` between — errors live at the end of
//!   command output, context at the start.
//!
//! Individual lines are clipped at 2000 chars (`…` suffix); cuts always land
//! on UTF-8 char boundaries, so multibyte text can never cause a panic.

use mini_core::tool::OutputLimits;

/// Max chars per line before clipping with a `…` suffix.
const LINE_CLIP_CHARS: usize = 2000;
/// Bytes held back from `max_bytes` so the elision marker itself never
/// pushes the output over the cap.
const MARKER_RESERVE: usize = 64;
/// Tail bias: how many leading lines of context to preserve.
const TAIL_HEAD_LINES: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bias {
    Head,
    Tail,
}

/// Shape `text` to fit `limits`. Returns `(shaped, truncated)`; `truncated`
/// is true whenever any content was dropped (line clipping or elision).
pub fn shape(text: &str, limits: &OutputLimits, bias: Bias) -> (String, bool) {
    let mut clipped_any = false;
    let lines: Vec<String> = text
        .lines()
        .map(|l| match clip_chars(l, LINE_CLIP_CHARS) {
            Some(c) => {
                clipped_any = true;
                c
            }
            None => l.to_string(),
        })
        .collect();

    // +1 per line for the joining '\n'; the final line has none.
    let total_bytes: usize = lines.iter().map(|l| l.len() + 1).sum::<usize>().saturating_sub(1);
    if lines.len() <= limits.max_lines && total_bytes <= limits.max_bytes {
        return (lines.join("\n"), clipped_any);
    }

    let (out, elided) = match bias {
        Bias::Head => shape_head(&lines, limits),
        Bias::Tail => shape_tail(&lines, limits),
    };
    (out, elided || clipped_any)
}

fn shape_head(lines: &[String], limits: &OutputLimits) -> (String, bool) {
    // The marker takes one line and ~MARKER_RESERVE bytes of the budget.
    let budget_lines = limits.max_lines.saturating_sub(1).max(1);
    let budget_bytes = limits.max_bytes.saturating_sub(MARKER_RESERVE);

    let mut kept: Vec<&str> = Vec::new();
    let mut used = 0usize;
    for l in lines {
        let cost = l.len() + 1;
        if kept.len() >= budget_lines || used + cost > budget_bytes {
            break;
        }
        used += cost;
        kept.push(l);
    }

    let mut out = String::new();
    if kept.is_empty() && !lines.is_empty() {
        // Degenerate case: the very first line exceeds the whole byte
        // budget. Keep a char-safe prefix so SOME content survives.
        let cut = floor_boundary(&lines[0], budget_bytes.max(1));
        out.push_str(&lines[0][..cut]);
        out.push('…');
        let omitted = lines.len().saturating_sub(1);
        out.push_str(&format!("\n… [truncated: {omitted} more lines]"));
        return (out, true);
    }

    let omitted = lines.len() - kept.len();
    out.push_str(&kept.join("\n"));
    out.push_str(&format!("\n… [truncated: {omitted} more lines]"));
    (out, true)
}

fn shape_tail(lines: &[String], limits: &OutputLimits) -> (String, bool) {
    let budget_lines = limits.max_lines.saturating_sub(1).max(2);
    let budget_bytes = limits.max_bytes.saturating_sub(MARKER_RESERVE);

    // Head: up to TAIL_HEAD_LINES lines, capped at half the byte budget so
    // a verbose preamble can never starve the (more important) tail.
    let mut head_end = 0usize;
    let mut head_used = 0usize;
    while head_end < lines.len()
        && head_end < TAIL_HEAD_LINES
        && head_end + 1 < budget_lines
        // `+1` newline cost folded into the strict `<` (a+1 <= b == a < b).
        && head_used + lines[head_end].len() < budget_bytes / 2
    {
        head_used += lines[head_end].len() + 1;
        head_end += 1;
    }

    // Tail: fill the remaining line/byte budget scanning backwards, never
    // crossing into the head region.
    let mut tail_start = lines.len();
    let mut tail_used = 0usize;
    while tail_start > head_end
        && head_end + (lines.len() - tail_start) < budget_lines
        && head_used + tail_used + lines[tail_start - 1].len() < budget_bytes
    {
        tail_used += lines[tail_start - 1].len() + 1;
        tail_start -= 1;
    }

    if head_end == 0 && tail_start == lines.len() {
        // Degenerate case: a single line larger than the whole budget.
        // Tail bias → keep a char-safe SUFFIX of the last line.
        let last = lines.last().map(String::as_str).unwrap_or("");
        let cut = ceil_boundary(last, last.len().saturating_sub(budget_bytes.max(1)));
        let omitted = lines.len();
        return (format!("… [truncated: {omitted} lines elided] …\n…{}", &last[cut..]), true);
    }

    let elided = tail_start - head_end;
    if elided == 0 {
        // Everything fit once the byte costs were tallied (can happen when
        // only the line count tripped and budgets were generous).
        return (lines.join("\n"), false);
    }

    let mut out = lines[..head_end].join("\n");
    if head_end > 0 {
        out.push('\n');
    }
    out.push_str(&format!("… [truncated: {elided} lines elided] …"));
    if tail_start < lines.len() {
        out.push('\n');
        out.push_str(&lines[tail_start..].join("\n"));
    }
    (out, true)
}

/// Clip a line to `max` CHARS (not bytes), appending `…`. Returns `None`
/// when the line already fits.
pub(crate) fn clip_chars(line: &str, max: usize) -> Option<String> {
    line.char_indices().nth(max).map(|(i, _)| format!("{}…", &line[..i]))
}

/// Largest byte index `<= i` that is a char boundary of `s`.
fn floor_boundary(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Smallest byte index `>= i` that is a char boundary of `s`.
fn ceil_boundary(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn limits(max_bytes: usize, max_lines: usize) -> OutputLimits {
        OutputLimits { max_bytes, max_lines, bash_timeout: Duration::from_secs(1) }
    }

    fn numbered(n: usize) -> String {
        (1..=n).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn within_limits_passthrough() {
        let text = numbered(5);
        let (out, truncated) = shape(&text, &limits(16384, 400), Bias::Head);
        assert_eq!(out, text);
        assert!(!truncated);
    }

    #[test]
    fn head_bias_keeps_head() {
        let (out, truncated) = shape(&numbered(100), &limits(16384, 20), Bias::Head);
        assert!(truncated);
        assert!(out.starts_with("line 1\n"), "{out}");
        assert!(out.contains("line 19"));
        assert!(!out.contains("line 50"));
        assert!(out.ends_with("… [truncated: 81 more lines]"), "{out}");
        assert!(out.lines().count() <= 20);
    }

    #[test]
    fn tail_bias_keeps_first_10_and_tail() {
        let (out, truncated) = shape(&numbered(100), &limits(16384, 30), Bias::Tail);
        assert!(truncated);
        // First 10 lines preserved.
        assert!(out.starts_with("line 1\n"), "{out}");
        assert!(out.contains("line 10\n"));
        // Middle elided with a count, tail preserved through the last line.
        assert!(out.contains("… [truncated: 71 lines elided] …"), "{out}");
        assert!(!out.contains("line 50\n"));
        assert!(out.ends_with("line 100"), "{out}");
        assert!(out.lines().count() <= 30);
    }

    #[test]
    fn byte_cap_enforced_head_and_tail() {
        let line = "x".repeat(100);
        let text = std::iter::repeat_n(line, 200).collect::<Vec<_>>().join("\n");
        for bias in [Bias::Head, Bias::Tail] {
            let (out, truncated) = shape(&text, &limits(1000, 10_000), bias);
            assert!(truncated, "{bias:?}");
            assert!(out.len() <= 1000, "{bias:?}: {} bytes", out.len());
        }
    }

    #[test]
    fn line_cap_enforced() {
        let (out, truncated) = shape(&numbered(500), &limits(usize::MAX, 100), Bias::Head);
        assert!(truncated);
        assert!(out.lines().count() <= 100);
    }

    #[test]
    fn long_line_clipped_at_2000_chars() {
        let text = "a".repeat(3000);
        let (out, truncated) = shape(&text, &limits(16384, 400), Bias::Head);
        assert!(truncated);
        assert_eq!(out.chars().count(), 2001); // 2000 kept + '…'
        assert!(out.ends_with('…'));
    }

    #[test]
    fn utf8_multibyte_never_panics() {
        // 'é' is 2 bytes, '🦀' is 4 — every cut point risks a non-boundary.
        let big_line = "é🦀".repeat(5000);
        let multi: String =
            std::iter::repeat_n("é🦀é🦀", 100).collect::<Vec<_>>().join("\n");
        for mb in 1..=128usize {
            for bias in [Bias::Head, Bias::Tail] {
                // Tiny byte caps: the elision marker itself (≤ ~100 bytes)
                // may dominate, but content never exceeds the budget by more.
                let (out, _) = shape(&big_line, &limits(mb, 3), bias);
                assert!(out.len() <= mb + 100, "single-line {bias:?} mb={mb}: {}", out.len());
                let _ = shape(&multi, &limits(mb, 7), bias);
            }
        }
    }

    #[test]
    fn tail_bias_single_huge_line_keeps_suffix() {
        // 1507 chars: under the 2000-char line clip, over the byte budget.
        let text = format!("{}THE_END", "x".repeat(1500));
        let (out, truncated) = shape(&text, &limits(200, 400), Bias::Tail);
        assert!(truncated);
        assert!(out.contains("THE_END"), "{out}");
        assert!(out.len() <= 200);
    }

    #[test]
    fn head_bias_single_huge_line_keeps_prefix() {
        let text = format!("BEGIN{}", "x".repeat(5000));
        let (out, truncated) = shape(&text, &limits(200, 400), Bias::Head);
        assert!(truncated);
        assert!(out.starts_with("BEGIN"), "{out}");
        assert!(out.len() <= 200);
    }
}
