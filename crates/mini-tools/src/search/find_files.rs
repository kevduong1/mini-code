//! `find_files` — fuzzy file lookup by name or path fragment.
//!
//! Contract:
//! - spec: `find_files` / "Fuzzily find files by name or path fragment." /
//!   `{query: string (required), limit?: integer}` (default limit 20).
//! - effect: ReadOnly.
//! - output: one relative path per line, git status appended as
//!   " (modified)" etc. when known. Empty -> "no files matched '{query}'".
//! - index `None` (start() failed) or persistently NotReady -> degrades
//!   transparently to the walkdir fallback; the model needn't know.
//!   Mid-scan partial results from the index are fine.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use mini_core::tool::{Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolSpec};

use super::{FileHit, SearchError, SearchIndex, fallback};

const DEFAULT_LIMIT: u64 = 20;
const MAX_LIMIT: u64 = 100;
/// How long to poll an index that reports NotReady before falling back.
const NOT_READY_WINDOW: Duration = Duration::from_millis(1500);
const NOT_READY_POLL: Duration = Duration::from_millis(150);

pub struct FindFilesTool {
    index: Option<Arc<SearchIndex>>,
}

impl FindFilesTool {
    pub fn new(index: Option<Arc<SearchIndex>>) -> Self {
        Self { index }
    }
}

#[async_trait]
impl Tool for FindFilesTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "find_files".to_string(),
            description: "Find files by name or path fragment (fuzzy match).".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "file name or path fragment"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "max results, default 20"
                    }
                },
                "required": ["query"]
            }),
        }
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }

    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        let query =
            args.get("query").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if query.is_empty() {
            return Ok(ToolOutput::error(
                "Missing 'query'. Example: {\"query\": \"main.rs\"}",
            ));
        }
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_LIMIT)
            .clamp(1, MAX_LIMIT) as usize;

        if let Some(index) = &self.index {
            match fuzzy_with_retry(index, &query, limit).await {
                Ok(hits) => return Ok(render(&query, &hits)),
                // Index unusable (init still racing, lock failure, ...):
                // degrade — the tool must answer regardless.
                Err(e) => {
                    tracing::warn!("find_files: index unavailable ({e}); using walkdir fallback");
                }
            }
        }
        let paths = fallback::find(&ctx.cwd, &query, limit).await;
        if paths.is_empty() {
            return Ok(ToolOutput::ok(format!("no files matched '{query}'")));
        }
        Ok(ToolOutput::ok(paths.join("\n")))
    }
}

/// One attempt, then poll while the index reports NotReady (`start()`
/// returns before the picker slot is populated), giving up after ~1.5s so
/// the walkdir fallback answers instead of stalling the turn.
async fn fuzzy_with_retry(
    index: &SearchIndex,
    query: &str,
    limit: usize,
) -> Result<Vec<FileHit>, SearchError> {
    let deadline = tokio::time::Instant::now() + NOT_READY_WINDOW;
    loop {
        match index.fuzzy(query.to_string(), limit).await {
            Err(SearchError::NotReady) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(NOT_READY_POLL).await;
            }
            other => return other,
        }
    }
}

fn render(query: &str, hits: &[FileHit]) -> ToolOutput {
    if hits.is_empty() {
        return ToolOutput::ok(format!("no files matched '{query}'"));
    }
    let mut out = String::new();
    for h in hits {
        out.push_str(&h.path);
        if let Some(status) = &h.git_status {
            out.push_str(" (");
            out.push_str(status);
            out.push(')');
        }
        out.push('\n');
    }
    ToolOutput::ok(out.trim_end().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mini_core::testing::tool_ctx;
    use serde_json::json;

    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(root.join("src/lib.rs"), "pub mod x;\n").unwrap();
        std::fs::write(root.join("README.md"), "readme\n").unwrap();
        dir
    }

    #[tokio::test]
    async fn no_index_uses_fallback() {
        let dir = fixture();
        let (ctx, _rx) = tool_ctx(dir.path());
        let tool = FindFilesTool::new(None);
        let out = tool.run(json!({"query": "main"}), &ctx).await.unwrap();
        assert!(!out.is_error);
        assert!(out.content.contains("src/main.rs"), "{}", out.content);
    }

    #[tokio::test]
    async fn missing_query_is_corrective() {
        let dir = fixture();
        let (ctx, _rx) = tool_ctx(dir.path());
        let tool = FindFilesTool::new(None);
        let out = tool.run(json!({}), &ctx).await.unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("query"), "{}", out.content);
    }

    #[tokio::test]
    async fn no_match_reports_query() {
        let dir = fixture();
        let (ctx, _rx) = tool_ctx(dir.path());
        let tool = FindFilesTool::new(None);
        let out = tool.run(json!({"query": "zz_nothing_zz"}), &ctx).await.unwrap();
        assert!(!out.is_error);
        assert_eq!(out.content, "no files matched 'zz_nothing_zz'");
    }

    #[test]
    fn render_appends_git_status() {
        let hits = [
            FileHit { path: "src/a.rs".into(), score: 10, git_status: Some("modified".into()) },
            FileHit { path: "src/b.rs".into(), score: 5, git_status: None },
        ];
        let out = render("a", &hits);
        assert_eq!(out.content, "src/a.rs (modified)\nsrc/b.rs");
    }
}
