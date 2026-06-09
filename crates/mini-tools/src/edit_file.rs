//! edit_file: exact string replacement with corrective failure modes.
//!
//! The match must be exact and unique:
//! - 0 matches → second chance with CRLF/LF-normalized matching (small models
//!   routinely supply `\n` for files that use `\r\n`); a unique normalized
//!   match is applied, preserving the file's dominant line ending;
//! - still 0 → "old text not found…", and when a region differing only in
//!   per-line leading/trailing whitespace exists, the error includes that
//!   region's EXACT file text so the model can copy it verbatim;
//! - N>1 matches → ask for more surrounding context;
//! - old == new → rejected ("old and new are identical");
//! - 1 match → replace, write, and report `-A/+B lines` with a ±3-line
//!   diff-style preview of the changed region.
//!
//! Mutating: refuses paths escaping `ctx.cwd` (see write_file's helpers).

use async_trait::async_trait;
use mini_core::tool::{Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolSpec};

use crate::truncate::{Bias, shape};
use crate::write_file::resolve_mutating;

pub struct EditFileTool;

#[async_trait]
impl Tool for EditFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit_file".to_string(),
            description: "Replace an exact text snippet in a file.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "file path (relative to cwd)"},
                    "old": {"type": "string", "description": "exact text to replace (must be unique)"},
                    "new": {"type": "string", "description": "replacement text"}
                },
                "required": ["path", "old", "new"]
            }),
        }
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::Mutating
    }

    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::error("edit_file needs a 'path' string argument"));
        };
        let Some(old) = args.get("old").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::error("edit_file needs an 'old' string argument"));
        };
        let Some(new) = args.get("new").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::error("edit_file needs a 'new' string argument"));
        };
        if old.is_empty() {
            return Ok(ToolOutput::error(
                "'old' must not be empty; provide the exact text to replace \
                 (use write_file to create or overwrite a file)",
            ));
        }
        if old == new {
            return Ok(ToolOutput::error(
                "old and new are identical — nothing would change. \
                 Provide a different 'new' text.",
            ));
        }

        let resolved = match resolve_mutating(&ctx.cwd, path).await {
            Ok(p) => p,
            Err(msg) => return Ok(ToolOutput::error(msg)),
        };
        let bytes = match tokio::fs::read(&resolved).await {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ToolOutput::error(format!(
                    "file not found: {path}. Check the path, or use ls/find_files to locate it."
                )));
            }
            Err(e) => return Ok(ToolOutput::error(format!("cannot read {path}: {e}"))),
        };
        // Strict UTF-8: a lossy round-trip on write would silently corrupt
        // non-text files.
        let text = match String::from_utf8(bytes) {
            Ok(t) => t,
            Err(_) => {
                return Ok(ToolOutput::error(format!(
                    "{path} is not valid UTF-8 (binary file?); edit_file only works on text"
                )));
            }
        };

        match text.match_indices(old).count() {
            0 => {
                if (text.contains('\r') || old.contains('\r'))
                    && let Some(out) = edit_normalized(path, &resolved, &text, old, new, ctx).await
                {
                    return Ok(out);
                }
                Ok(ToolOutput::error(not_found_message(path, &text, old)))
            }
            1 => {
                let pos = text.find(old).expect("count was 1");
                let new_text = text.replacen(old, new, 1);
                if let Err(e) = tokio::fs::write(&resolved, &new_text).await {
                    return Ok(ToolOutput::error(format!("cannot write {path}: {e}")));
                }
                let removed = old.lines().count();
                let added = new.lines().count();
                let preview = diff_preview(&text, pos, old.len(), old, new);
                let report = format!("edited {path}: -{removed}/+{added} lines\n{preview}");
                let (shaped, truncated) = shape(&report, &ctx.limits, Bias::Head);
                Ok(ToolOutput { content: shaped, is_error: false, truncated })
            }
            n => Ok(ToolOutput::error(format!(
                "old text found {n} times in {path}; include more surrounding lines \
                 to make it unique"
            ))),
        }
    }
}

/// Second-chance edit when exact matching failed but the mismatch could be
/// CRLF-vs-LF line endings. Returns None when normalized matching finds
/// nothing either (the caller falls through to the not-found message).
async fn edit_normalized(
    path: &str,
    resolved: &std::path::Path,
    text: &str,
    old: &str,
    new: &str,
    ctx: &ToolCtx,
) -> Option<ToolOutput> {
    let (norm_text, orig_of_norm) = normalize_crlf(text);
    let norm_old = old.replace("\r\n", "\n");
    let mut hits = norm_text.match_indices(norm_old.as_str());
    let (start, _) = hits.next()?;
    if hits.next().is_some() {
        let n = 2 + hits.count();
        return Some(ToolOutput::error(format!(
            "old text found {n} times in {path} (matching with normalized line endings); \
             include more surrounding lines to make it unique"
        )));
    }
    let orig_start = orig_of_norm[start];
    let orig_end = orig_of_norm[start + norm_old.len()];

    let norm_new = new.replace("\r\n", "\n");
    let crlf = text.matches("\r\n").count();
    let lf_only = text.matches('\n').count() - crlf;
    let file_uses_crlf = crlf > lf_only;
    let replacement =
        if file_uses_crlf { norm_new.replace('\n', "\r\n") } else { norm_new.clone() };

    let new_text = format!("{}{}{}", &text[..orig_start], replacement, &text[orig_end..]);
    if let Err(e) = tokio::fs::write(resolved, &new_text).await {
        return Some(ToolOutput::error(format!("cannot write {path}: {e}")));
    }
    let removed = old.lines().count();
    let added = new.lines().count();
    let preview = diff_preview(text, orig_start, orig_end - orig_start, &norm_old, &norm_new);
    let ending = if file_uses_crlf { "CRLF" } else { "LF" };
    let report = format!(
        "edited {path}: -{removed}/+{added} lines\n{preview}\n\
         note: matched after normalizing line endings (file uses {ending})"
    );
    let (shaped, truncated) = shape(&report, &ctx.limits, Bias::Head);
    Some(ToolOutput { content: shaped, is_error: false, truncated })
}

/// Normalize CRLF -> LF, returning the normalized text plus a byte-offset
/// map: `map[i]` is the original byte offset where normalized byte `i`
/// begins (a '\n' that stood for "\r\n" maps to the '\r'). A sentinel entry
/// `text.len()` is appended so exclusive span ends map cleanly.
fn normalize_crlf(text: &str) -> (String, Vec<usize>) {
    let mut norm = String::with_capacity(text.len());
    let mut map = Vec::with_capacity(text.len() + 1);
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '\r' && matches!(chars.peek(), Some(&(_, '\n'))) {
            chars.next();
            norm.push('\n');
            map.push(i);
        } else {
            norm.push(c);
            for k in 0..c.len_utf8() {
                map.push(i + k);
            }
        }
    }
    map.push(text.len());
    (norm, map)
}

/// The 0-match error: base corrective text, plus the exact file text of a
/// whitespace-insensitively matching region when one exists.
fn not_found_message(path: &str, text: &str, old: &str) -> String {
    let mut msg = format!(
        "old text not found in {path}. Read the file again — the text must match \
         exactly, including whitespace."
    );
    if let Some((start, end)) = ws_insensitive_candidate(text, old) {
        let lines: Vec<&str> = text.lines().collect();
        let region = lines[start..end].join("\n");
        msg.push_str(&format!(
            "\nFound a close match at lines {}-{} differing only in whitespace; \
             use this EXACT text as 'old':\n{region}",
            start + 1,
            end
        ));
    }
    msg
}

/// Find the first run of file lines that equals `old`'s lines after trimming
/// per-line leading/trailing whitespace. Returns a 0-based `[start, end)`
/// line range into `text`.
fn ws_insensitive_candidate(text: &str, old: &str) -> Option<(usize, usize)> {
    let needle: Vec<&str> = old.lines().map(str::trim).collect();
    if needle.is_empty() || needle.iter().all(|l| l.is_empty()) {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    if needle.len() > lines.len() {
        return None;
    }
    (0..=lines.len() - needle.len())
        .find(|&s| (0..needle.len()).all(|k| lines[s + k].trim() == needle[k]))
        .map(|s| (s, s + needle.len()))
}

/// A compact diff-style preview: ±3 lines of context around the replaced
/// region, `-` lines from the original, `+` lines from the result.
/// `old_len` is the matched span's byte length in `text`; `old`/`new` are the
/// replacen needle/replacement (CR-free, since `lines()` strips `\r`).
fn diff_preview(text: &str, pos: usize, old_len: usize, old: &str, new: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    // 0-based index of the first line touched by the match.
    let start_line = text[..pos].matches('\n').count();
    // 0-based index of the last line touched: when the match ends exactly
    // after a '\n' the following line is NOT touched.
    let end_pos = pos + old_len;
    let mut last_line = text[..end_pos].matches('\n').count();
    if end_pos > 0 && text.as_bytes()[end_pos - 1] == b'\n' {
        last_line = last_line.saturating_sub(1);
    }
    let last_line = last_line.max(start_line).min(lines.len().saturating_sub(1));

    // The '+' block is the touched region with the same single replacement
    // applied — exactly what those lines look like after the edit.
    let region_old = lines[start_line..=last_line].join("\n");
    let region_new = region_old.replacen(old, new, 1);

    let mut out = String::new();
    for l in &lines[start_line.saturating_sub(3)..start_line] {
        out.push_str(&format!(" {l}\n"));
    }
    for l in region_old.lines() {
        out.push_str(&format!("-{l}\n"));
    }
    for l in region_new.lines() {
        out.push_str(&format!("+{l}\n"));
    }
    let after = last_line + 1;
    for l in &lines[after.min(lines.len())..(after + 3).min(lines.len())] {
        out.push_str(&format!(" {l}\n"));
    }
    out.pop();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use mini_core::testing::tool_ctx;
    use serde_json::json;

    fn setup(content: &str) -> (tempfile::TempDir, ToolCtx) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f.rs"), content).unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        (dir, ctx)
    }

    #[tokio::test]
    async fn single_match_replaces_with_diff_preview() {
        let (dir, ctx) = setup("fn main() {\n    let x = 1;\n    println!(\"{x}\");\n}\n");
        let out = EditFileTool
            .run(json!({"path": "f.rs", "old": "let x = 1;", "new": "let x = 2;"}), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.starts_with("edited f.rs: -1/+1 lines"), "{}", out.content);
        assert!(out.content.contains("-    let x = 1;"), "{}", out.content);
        assert!(out.content.contains("+    let x = 2;"), "{}", out.content);
        // Context lines around the change.
        assert!(out.content.contains(" fn main() {"), "{}", out.content);
        let written = std::fs::read_to_string(dir.path().join("f.rs")).unwrap();
        assert_eq!(written, "fn main() {\n    let x = 2;\n    println!(\"{x}\");\n}\n");
    }

    #[tokio::test]
    async fn zero_match_without_candidate() {
        let (_dir, ctx) = setup("alpha\nbeta\n");
        let out = EditFileTool
            .run(json!({"path": "f.rs", "old": "gamma", "new": "delta"}), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("old text not found in f.rs"), "{}", out.content);
        assert!(!out.content.contains("close match"), "{}", out.content);
    }

    #[tokio::test]
    async fn zero_match_with_whitespace_candidate_shows_exact_text() {
        let (_dir, ctx) = setup("fn f() {\n    let value = compute();\n    use_it(value);\n}\n");
        // The model forgot the indentation: whitespace-insensitive hit.
        let out = EditFileTool
            .run(
                json!({"path": "f.rs", "old": "let value = compute();\nuse_it(value);", "new": "x"}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("differing only in whitespace"), "{}", out.content);
        // The EXACT indented file text, verbatim-copyable.
        assert!(
            out.content.contains("    let value = compute();\n    use_it(value);"),
            "{}",
            out.content
        );
        assert!(out.content.contains("lines 2-3"), "{}", out.content);
    }

    #[tokio::test]
    async fn multiple_matches_ask_for_context() {
        let (_dir, ctx) = setup("x = 0;\nx = 0;\nx = 0;\n");
        let out = EditFileTool
            .run(json!({"path": "f.rs", "old": "x = 0;", "new": "x = 1;"}), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("found 3 times"), "{}", out.content);
        assert!(out.content.contains("unique"), "{}", out.content);
    }

    #[tokio::test]
    async fn identical_old_and_new_rejected() {
        let (_dir, ctx) = setup("alpha\n");
        let out = EditFileTool
            .run(json!({"path": "f.rs", "old": "alpha", "new": "alpha"}), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("old and new are identical"), "{}", out.content);
    }

    #[tokio::test]
    async fn missing_file_names_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = EditFileTool
            .run(json!({"path": "ghost.rs", "old": "a", "new": "b"}), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("ghost.rs"), "{}", out.content);
    }

    #[tokio::test]
    async fn refuses_escape_above_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = EditFileTool
            .run(json!({"path": "../somewhere.txt", "old": "a", "new": "b"}), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("outside the working directory"), "{}", out.content);
    }

    #[tokio::test]
    async fn crlf_file_with_lf_old_matches_and_preserves_crlf() {
        let (dir, ctx) = setup("fn main() {\r\n    let x = 1;\r\n    go(x);\r\n}\r\n");
        let out = EditFileTool
            .run(
                json!({"path": "f.rs", "old": "let x = 1;\n    go(x);", "new": "let x = 2;\n    go(x);"}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("normalizing line endings"), "{}", out.content);
        assert!(out.content.contains("file uses CRLF"), "{}", out.content);
        assert!(out.content.contains("-    let x = 1;"), "{}", out.content);
        assert!(out.content.contains("+    let x = 2;"), "{}", out.content);
        let written = std::fs::read_to_string(dir.path().join("f.rs")).unwrap();
        assert_eq!(written, "fn main() {\r\n    let x = 2;\r\n    go(x);\r\n}\r\n");
    }

    #[tokio::test]
    async fn lf_file_with_crlf_old_matches() {
        let (dir, ctx) = setup("one\ntwo\nthree\n");
        let out = EditFileTool
            .run(json!({"path": "f.rs", "old": "one\r\ntwo", "new": "uno\r\ndos"}), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("file uses LF"), "{}", out.content);
        let written = std::fs::read_to_string(dir.path().join("f.rs")).unwrap();
        assert_eq!(written, "uno\ndos\nthree\n");
    }

    #[tokio::test]
    async fn crlf_file_converts_lf_replacement_to_crlf() {
        let (dir, ctx) = setup("a\r\nb\r\nc\r\n");
        let out = EditFileTool
            .run(json!({"path": "f.rs", "old": "b\n", "new": "b1\nb2\n"}), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let written = std::fs::read_to_string(dir.path().join("f.rs")).unwrap();
        assert_eq!(written, "a\r\nb1\r\nb2\r\nc\r\n");
    }

    #[tokio::test]
    async fn ambiguous_normalized_match_asks_for_context() {
        let (dir, ctx) = setup("x = 0;\r\nx = 0;\r\n");
        let out = EditFileTool
            .run(json!({"path": "f.rs", "old": "x = 0;\n", "new": "x = 1;\n"}), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("found 2 times"), "{}", out.content);
        assert!(out.content.contains("unique"), "{}", out.content);
        // Nothing written.
        let written = std::fs::read_to_string(dir.path().join("f.rs")).unwrap();
        assert_eq!(written, "x = 0;\r\nx = 0;\r\n");
    }

    #[tokio::test]
    async fn mixed_endings_follow_dominant_convention() {
        // Mostly LF with one stray CRLF: replacement stays LF.
        let (dir, ctx) = setup("a\nb\r\nc\nd\n");
        let out = EditFileTool
            .run(json!({"path": "f.rs", "old": "b\nc", "new": "B\nC"}), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let written = std::fs::read_to_string(dir.path().join("f.rs")).unwrap();
        assert_eq!(written, "a\nB\nC\nd\n");
    }

    #[tokio::test]
    async fn multiline_replacement_reports_line_delta() {
        let (dir, ctx) = setup("one\ntwo\nthree\n");
        let out = EditFileTool
            .run(json!({"path": "f.rs", "old": "two", "new": "two\ntwo-and-a-half"}), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.starts_with("edited f.rs: -1/+2 lines"), "{}", out.content);
        let written = std::fs::read_to_string(dir.path().join("f.rs")).unwrap();
        assert_eq!(written, "one\ntwo\ntwo-and-a-half\nthree\n");
    }
}
