//! read_file: numbered-line file reads with offset/limit windowing.
//!
//! Output format is `{line:>5}|{text}` per line, default window 200 lines,
//! 1-based `offset`. Individual lines are clipped at 500 chars (`…` suffix).
//! When the window stops short of the file end, a continuation hint tells
//! the model the exact `offset` to rerun with. Binary files and missing
//! paths come back as corrective error text (never `Err`) so the model can
//! self-correct with `find_files`/`ls`. Reading anywhere is allowed — only
//! mutating tools enforce cwd containment.

use async_trait::async_trait;
use mini_core::tool::{Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolSpec};

use crate::truncate::{Bias, clip_chars, shape};
use crate::write_file::resolve_path;

/// Per-line clip for file reads (tighter than the global 2000-char clip:
/// minified bundles would otherwise eat the whole window).
const READ_LINE_CLIP: usize = 500;
const DEFAULT_LIMIT: usize = 200;

pub struct ReadFileTool;

#[async_trait]
impl Tool for ReadFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read_file".to_string(),
            description: "Read a file with line numbers.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "file path (relative to cwd)"},
                    "offset": {"type": "integer", "description": "1-based first line (default 1)"},
                    "limit": {"type": "integer", "description": "max lines to show (default 200)"}
                },
                "required": ["path"]
            }),
        }
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }

    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::error("read_file needs a 'path' string argument"));
        };
        let resolved = resolve_path(&ctx.cwd, path);

        let bytes = match tokio::fs::read(&resolved).await {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ToolOutput::error(format!(
                    "file not found: {path}. Check the path, or use ls/find_files to locate it."
                )));
            }
            Err(e) => return Ok(ToolOutput::error(format!("cannot read {path}: {e}"))),
        };

        // NUL bytes near the start are the cheap, reliable binary tell.
        if bytes.iter().take(8192).any(|&b| b == 0) {
            return Ok(ToolOutput::error(format!("binary file ({} bytes)", bytes.len())));
        }
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        let total = lines.len();
        if total == 0 {
            return Ok(ToolOutput::ok("(empty file)"));
        }

        let offset = args
            .get("offset")
            .and_then(|v| v.as_u64())
            .map(|v| (v as usize).max(1))
            .unwrap_or(1);
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|v| (v as usize).max(1))
            .unwrap_or(DEFAULT_LIMIT);
        if offset > total {
            return Ok(ToolOutput::error(format!(
                "{path} has only {total} lines; offset {offset} is past the end"
            )));
        }

        let end = (offset - 1 + limit).min(total); // 1-based inclusive last line shown
        let mut out = String::new();
        for (i, raw) in lines[offset - 1..end].iter().enumerate() {
            let n = offset + i;
            match clip_chars(raw, READ_LINE_CLIP) {
                Some(clipped) => out.push_str(&format!("{n:>5}|{clipped}\n")),
                None => out.push_str(&format!("{n:>5}|{raw}\n")),
            }
        }
        let windowed = end < total;
        if windowed {
            out.push_str(&format!(
                "… file has {total} lines, showing {offset}-{end}; rerun with offset={}",
                end + 1
            ));
        } else {
            out.pop(); // drop the trailing newline
        }

        let (shaped, shape_trunc) = shape(&out, &ctx.limits, Bias::Head);
        Ok(ToolOutput { content: shaped, is_error: false, truncated: shape_trunc || windowed })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mini_core::testing::tool_ctx;
    use serde_json::json;

    fn write_lines(dir: &std::path::Path, name: &str, n: usize) {
        let body: String = (1..=n).map(|i| format!("content {i}\n")).collect();
        std::fs::write(dir.join(name), body).unwrap();
    }

    #[tokio::test]
    async fn numbered_lines_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        write_lines(dir.path(), "f.txt", 3);
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = ReadFileTool.run(json!({"path": "f.txt"}), &ctx).await.unwrap();
        assert!(!out.is_error);
        assert!(!out.truncated);
        assert_eq!(out.content, "    1|content 1\n    2|content 2\n    3|content 3");
    }

    #[tokio::test]
    async fn offset_limit_window_with_continuation_hint() {
        let dir = tempfile::tempdir().unwrap();
        write_lines(dir.path(), "f.txt", 300);
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = ReadFileTool
            .run(json!({"path": "f.txt", "offset": 50, "limit": 10}), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error);
        assert!(out.truncated);
        assert!(out.content.starts_with("   50|content 50\n"), "{}", out.content);
        assert!(out.content.contains("   59|content 59"));
        assert!(!out.content.contains("content 60\n"));
        assert!(
            out.content.ends_with("file has 300 lines, showing 50-59; rerun with offset=60"),
            "{}",
            out.content
        );
    }

    #[tokio::test]
    async fn default_limit_is_200() {
        let dir = tempfile::tempdir().unwrap();
        write_lines(dir.path(), "f.txt", 250);
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = ReadFileTool.run(json!({"path": "f.txt"}), &ctx).await.unwrap();
        assert!(out.content.contains("  200|content 200"));
        assert!(out.content.contains("rerun with offset=201"), "{}", out.content);
    }

    #[tokio::test]
    async fn long_lines_are_clipped_at_500_chars() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f.txt"), format!("{}\n", "x".repeat(600))).unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = ReadFileTool.run(json!({"path": "f.txt"}), &ctx).await.unwrap();
        let line = out.content.lines().next().unwrap();
        assert!(line.ends_with('…'), "{line}");
        // "    1|" + 500 chars + '…'
        assert_eq!(line.chars().count(), 6 + 500 + 1);
    }

    #[tokio::test]
    async fn binary_file_detected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("blob"), [0u8, 159, 146, 150, 0, 1]).unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = ReadFileTool.run(json!({"path": "blob"}), &ctx).await.unwrap();
        assert!(out.is_error);
        assert_eq!(out.content, "binary file (6 bytes)");
    }

    #[tokio::test]
    async fn missing_file_names_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = ReadFileTool.run(json!({"path": "nope/missing.rs"}), &ctx).await.unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("nope/missing.rs"), "{}", out.content);
        assert!(out.content.contains("find_files"), "{}", out.content);
    }

    #[tokio::test]
    async fn offset_past_end_is_corrective() {
        let dir = tempfile::tempdir().unwrap();
        write_lines(dir.path(), "f.txt", 5);
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = ReadFileTool.run(json!({"path": "f.txt", "offset": 99}), &ctx).await.unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("only 5 lines"), "{}", out.content);
    }

    #[tokio::test]
    async fn empty_file_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("e.txt"), "").unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = ReadFileTool.run(json!({"path": "e.txt"}), &ctx).await.unwrap();
        assert!(!out.is_error);
        assert_eq!(out.content, "(empty file)");
    }
}
