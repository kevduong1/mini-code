//! ls: compact directory listing.
//!
//! One entry per line, directories suffixed `/`, sorted dirs-first then
//! alphabetically. Hidden files are included; `.git`/`node_modules`/`target`
//! are annotated " (ignored)" so the model knows not to dig in. Capped at
//! 200 entries with an "… and N more" line. Missing path / not-a-directory
//! come back as corrective error text. Read-only: may list anywhere.

use async_trait::async_trait;
use mini_core::tool::{Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolSpec};

use crate::truncate::{Bias, shape};
use crate::write_file::resolve_path;

const MAX_ENTRIES: usize = 200;
/// Directories that exist in most repos but are never worth exploring.
const IGNORED: &[&str] = &[".git", "node_modules", "target"];

pub struct LsTool;

#[async_trait]
impl Tool for LsTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ls".to_string(),
            description: "List the entries of a directory.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "directory path (default \".\")"}
                },
                "required": []
            }),
        }
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }

    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let resolved = resolve_path(&ctx.cwd, path);

        match tokio::fs::metadata(&resolved).await {
            Ok(meta) if !meta.is_dir() => {
                return Ok(ToolOutput::error(format!(
                    "{path} is not a directory — use read_file for files"
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ToolOutput::error(format!(
                    "no such directory: {path}. Check the path or run ls on its parent."
                )));
            }
            Err(e) => return Ok(ToolOutput::error(format!("cannot access {path}: {e}"))),
            Ok(_) => {}
        }

        let mut entries: Vec<(String, bool)> = Vec::new();
        let mut rd = match tokio::fs::read_dir(&resolved).await {
            Ok(rd) => rd,
            Err(e) => return Ok(ToolOutput::error(format!("cannot list {path}: {e}"))),
        };
        while let Ok(Some(entry)) = rd.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_dir = entry.file_type().await.map(|t| t.is_dir()).unwrap_or(false);
            entries.push((name, is_dir));
        }
        if entries.is_empty() {
            return Ok(ToolOutput::ok("(empty directory)"));
        }

        // Dirs first, then alphabetical within each group.
        entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let shown = entries.len().min(MAX_ENTRIES);
        let mut out = String::new();
        for (name, is_dir) in &entries[..shown] {
            out.push_str(name);
            if *is_dir {
                out.push('/');
            }
            if IGNORED.contains(&name.as_str()) {
                out.push_str(" (ignored)");
            }
            out.push('\n');
        }
        let capped = entries.len() > MAX_ENTRIES;
        if capped {
            out.push_str(&format!("… and {} more", entries.len() - MAX_ENTRIES));
        } else {
            out.pop();
        }

        let (shaped, shape_trunc) = shape(&out, &ctx.limits, Bias::Head);
        Ok(ToolOutput { content: shaped, is_error: false, truncated: shape_trunc || capped })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mini_core::testing::tool_ctx;
    use serde_json::json;

    #[tokio::test]
    async fn dirs_first_then_alpha() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("zdir")).unwrap();
        std::fs::create_dir(dir.path().join("adir")).unwrap();
        std::fs::write(dir.path().join("zz.txt"), "").unwrap();
        std::fs::write(dir.path().join("aa.txt"), "").unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = LsTool.run(json!({}), &ctx).await.unwrap();
        assert!(!out.is_error);
        let lines: Vec<&str> = out.content.lines().collect();
        assert_eq!(lines, vec!["adir/", "zdir/", "aa.txt", "zz.txt"]);
    }

    #[tokio::test]
    async fn caps_at_200_entries() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..250 {
            std::fs::write(dir.path().join(format!("f{i:03}.txt")), "").unwrap();
        }
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = LsTool.run(json!({}), &ctx).await.unwrap();
        assert!(out.truncated);
        assert_eq!(out.content.lines().count(), 201); // 200 entries + cap line
        assert!(out.content.ends_with("… and 50 more"), "{}", out.content);
    }

    #[tokio::test]
    async fn not_a_directory_is_corrective() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file.txt"), "x").unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = LsTool.run(json!({"path": "file.txt"}), &ctx).await.unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("not a directory"), "{}", out.content);
        assert!(out.content.contains("read_file"), "{}", out.content);
    }

    #[tokio::test]
    async fn missing_directory_named() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = LsTool.run(json!({"path": "ghost"}), &ctx).await.unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("no such directory: ghost"), "{}", out.content);
    }

    #[tokio::test]
    async fn ignored_dirs_annotated() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("node_modules")).unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = LsTool.run(json!({}), &ctx).await.unwrap();
        assert!(out.content.contains("node_modules/ (ignored)"), "{}", out.content);
        assert!(out.content.contains("src/"), "{}", out.content);
    }

    #[tokio::test]
    async fn empty_directory_reported() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = LsTool.run(json!({}), &ctx).await.unwrap();
        assert!(!out.is_error);
        assert_eq!(out.content, "(empty directory)");
    }
}
