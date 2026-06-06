//! write_file: create or overwrite a file. Also home of the path-resolution
//! helpers shared by the fs tools.
//!
//! Mutating ops (write_file/edit_file) refuse paths that escape `ctx.cwd`:
//! the candidate is lexically normalized, then its deepest EXISTING ancestor
//! is canonicalized so neither `..` nor symlinks can route a write outside
//! the project. Read-only tools deliberately skip this check (reading
//! /etc/hosts is legitimate; clobbering it is not).

use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;
use mini_core::tool::{Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolSpec};

/// Resolve `path` against `cwd` when relative. No escape check — for
/// read-only tools (read_file, ls).
pub(crate) fn resolve_path(cwd: &Path, path: &str) -> PathBuf {
    let p = Path::new(path);
    if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) }
}

/// Lexically drop `.` components and resolve `..` against the stack.
/// `..` at the root is dropped (the path cannot go above `/`).
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Resolve `path` for a MUTATING op, refusing results outside `cwd`.
/// Canonicalizes the deepest existing ancestor (the target itself may not
/// exist yet) so `..` and symlink tricks both fail the containment check.
/// The Err is corrective text destined for the model.
pub(crate) async fn resolve_mutating(cwd: &Path, path: &str) -> Result<PathBuf, String> {
    let normalized = normalize(&resolve_path(cwd, path));
    let canon_cwd = tokio::fs::canonicalize(cwd)
        .await
        .map_err(|e| format!("cannot resolve the working directory {}: {e}", cwd.display()))?;

    let mut existing = normalized.clone();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match tokio::fs::canonicalize(&existing).await {
            Ok(canon) => {
                let mut target = canon;
                for part in rest.iter().rev() {
                    target.push(part);
                }
                if target.starts_with(&canon_cwd) {
                    return Ok(normalized);
                }
                return Err(format!(
                    "refused: {path} resolves outside the working directory {}. \
                     Use a path inside the project.",
                    cwd.display()
                ));
            }
            Err(_) => match existing.file_name() {
                Some(name) => {
                    rest.push(name.to_os_string());
                    existing.pop();
                }
                // Walked all the way past the root without finding anything
                // that exists — nothing sane to anchor the check on.
                None => return Err(format!("cannot resolve {path}: no existing ancestor")),
            },
        }
    }
}

pub struct WriteFileTool;

#[async_trait]
impl Tool for WriteFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "write_file".to_string(),
            description: "Create or overwrite a file with the given content.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "file path (relative to cwd)"},
                    "content": {"type": "string", "description": "full file content"}
                },
                "required": ["path", "content"]
            }),
        }
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::Mutating
    }

    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::error("write_file needs a 'path' string argument"));
        };
        let Some(content) = args.get("content").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::error(
                "write_file needs a 'content' string argument (use \"\" for an empty file)",
            ));
        };

        let resolved = match resolve_mutating(&ctx.cwd, path).await {
            Ok(p) => p,
            Err(msg) => return Ok(ToolOutput::error(msg)),
        };

        if let Some(parent) = resolved.parent()
            && let Err(e) = tokio::fs::create_dir_all(parent).await
        {
            return Ok(ToolOutput::error(format!(
                "cannot create parent directories for {path}: {e}"
            )));
        }

        let existed = tokio::fs::metadata(&resolved).await.is_ok();
        if let Err(e) = tokio::fs::write(&resolved, content).await {
            return Ok(ToolOutput::error(format!("cannot write {path}: {e}")));
        }

        let note = if existed { " (replaced existing file)" } else { "" };
        Ok(ToolOutput::ok(format!("wrote {} bytes to {path}{note}", content.len())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mini_core::testing::tool_ctx;
    use serde_json::json;

    #[tokio::test]
    async fn writes_and_creates_parent_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = WriteFileTool
            .run(json!({"path": "a/b/c.txt", "content": "hello"}), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("wrote 5 bytes to a/b/c.txt"), "{}", out.content);
        let written = std::fs::read_to_string(dir.path().join("a/b/c.txt")).unwrap();
        assert_eq!(written, "hello");
    }

    #[tokio::test]
    async fn replace_notice_on_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let args = json!({"path": "f.txt", "content": "v1"});
        let first = WriteFileTool.run(args.clone(), &ctx).await.unwrap();
        assert!(!first.content.contains("replaced"), "{}", first.content);
        let second = WriteFileTool
            .run(json!({"path": "f.txt", "content": "v2"}), &ctx)
            .await
            .unwrap();
        assert!(second.content.contains("(replaced existing file)"), "{}", second.content);
        assert_eq!(std::fs::read_to_string(dir.path().join("f.txt")).unwrap(), "v2");
    }

    #[tokio::test]
    async fn refuses_escape_above_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = WriteFileTool
            .run(json!({"path": "../escape.txt", "content": "nope"}), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("outside the working directory"), "{}", out.content);
        assert!(!dir.path().parent().unwrap().join("escape.txt").exists());
    }

    #[tokio::test]
    async fn refuses_sneaky_escape_through_missing_dir() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        // "missing" does not exist, so a lazy lexical check could miss this.
        let out = WriteFileTool
            .run(json!({"path": "missing/../../escape.txt", "content": "nope"}), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("outside the working directory"), "{}", out.content);
    }

    #[tokio::test]
    async fn missing_args_are_corrective() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = WriteFileTool.run(json!({"path": "x.txt"}), &ctx).await.unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("'content'"), "{}", out.content);
    }
}
