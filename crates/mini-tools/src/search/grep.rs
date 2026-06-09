//! `grep` — content search over the workspace.
//!
//! Contract:
//! - spec: `grep` / "Search file contents." /
//!   `{pattern: string (required), mode?: string, limit?: integer}`
//!   (mode ∈ "plain"|"regex"|"fuzzy"; default auto — regex when the pattern
//!   contains regex metacharacters, else plain; limit default 30).
//! - effect: ReadOnly.
//! - output grouped by file: path printed once, hits indented as
//!   `  {line}: {text}` under it (saves tokens vs path-per-hit).
//!   `regex_fallback_error` surfaces as a leading "note: ..." so the model
//!   learns its regex was broken. Empty -> "no matches for '{pattern}'"
//!   plus a hint to try mode=fuzzy.
//! - index `None` or persistently NotReady -> walkdir+regex fallback
//!   (fuzzy degrades to a literal search there).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use mini_core::tool::{Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolSpec};

use super::{GrepHit, GrepMode, SearchError, SearchIndex, fallback, has_regex_metacharacters};

const DEFAULT_LIMIT: u64 = 30;
const MAX_LIMIT: u64 = 200;
/// How long to poll an index that reports NotReady before falling back.
const NOT_READY_WINDOW: Duration = Duration::from_millis(1500);
const NOT_READY_POLL: Duration = Duration::from_millis(150);

pub struct GrepTool {
    index: Option<Arc<SearchIndex>>,
}

impl GrepTool {
    pub fn new(index: Option<Arc<SearchIndex>>) -> Self {
        Self { index }
    }
}

#[async_trait]
impl Tool for GrepTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "grep".to_string(),
            description: "Search file contents.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "text or regex to find"
                    },
                    "mode": {
                        "type": "string",
                        "description": "plain | regex | fuzzy; omit for auto"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "max matches, default 30"
                    }
                },
                "required": ["pattern"]
            }),
        }
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }

    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        let pattern =
            args.get("pattern").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if pattern.is_empty() {
            return Ok(ToolOutput::error(
                "Missing 'pattern'. Example: {\"pattern\": \"fn main\"}",
            ));
        }
        let mode = match args.get("mode").and_then(|v| v.as_str()).map(str::trim) {
            // Auto: the fff-mcp heuristic — metacharacters mean regex intent.
            None | Some("") | Some("auto") => {
                if has_regex_metacharacters(&pattern) {
                    GrepMode::Regex
                } else {
                    GrepMode::Plain
                }
            }
            Some("plain") | Some("text") | Some("literal") => GrepMode::Plain,
            Some("regex") => GrepMode::Regex,
            Some("fuzzy") => GrepMode::Fuzzy,
            Some(other) => {
                return Ok(ToolOutput::error(format!(
                    "Unknown mode '{other}'. Use \"plain\", \"regex\", or \"fuzzy\"."
                )));
            }
        };
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_LIMIT)
            .clamp(1, MAX_LIMIT) as usize;

        if let Some(index) = &self.index {
            match grep_with_retry(index, &pattern, mode, limit).await {
                Ok((hits, regex_err)) => return Ok(render(&pattern, &hits, regex_err)),
                // Index unusable: degrade — the tool must answer regardless.
                Err(e) => {
                    tracing::warn!("grep: index unavailable ({e}); using walkdir fallback");
                }
            }
        }

        // Fallback path: the regex crate does the matching. Plain and fuzzy
        // degrade to a literal (escaped) search; regex syntax is validated
        // up front so the model gets a corrective error, not silence.
        let regex_pattern = match mode {
            GrepMode::Regex => {
                if let Err(e) = regex::Regex::new(&pattern) {
                    return Ok(ToolOutput::error(format!(
                        "Invalid regex: {}. Fix the pattern or use mode=plain for a literal search.",
                        compact_regex_error(&e.to_string())
                    )));
                }
                pattern.clone()
            }
            GrepMode::Plain | GrepMode::Fuzzy => regex::escape(&pattern),
        };
        let hits: Vec<GrepHit> = fallback::grep(&ctx.cwd, &regex_pattern, limit)
            .await
            .into_iter()
            .map(|(path, line, text)| GrepHit { path, line, text })
            .collect();
        Ok(render(&pattern, &hits, None))
    }
}

/// One attempt, then poll while the index reports NotReady, giving up after
/// ~1.5s so the walkdir fallback answers instead of stalling the turn.
async fn grep_with_retry(
    index: &SearchIndex,
    pattern: &str,
    mode: GrepMode,
    limit: usize,
) -> Result<(Vec<GrepHit>, Option<String>), SearchError> {
    let deadline = tokio::time::Instant::now() + NOT_READY_WINDOW;
    loop {
        match index.grep(pattern.to_string(), mode, limit).await {
            Err(SearchError::NotReady) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(NOT_READY_POLL).await;
            }
            other => return other,
        }
    }
}

fn render(pattern: &str, hits: &[GrepHit], regex_err: Option<String>) -> ToolOutput {
    let mut out = String::new();
    if let Some(err) = regex_err {
        // fff fell back to a literal search on a regex compile error; tell
        // the model so it can correct the pattern.
        out.push_str("note: invalid regex, searched literally instead: ");
        out.push_str(&compact_regex_error(&err));
        out.push('\n');
    }
    if hits.is_empty() {
        out.push_str(&format!(
            "no matches for '{pattern}'. Try mode=fuzzy or a broader pattern."
        ));
        return ToolOutput::ok(out);
    }
    // Group by file: print the path once, indent its hits under it.
    let mut last_path: Option<&str> = None;
    for h in hits {
        if last_path != Some(h.path.as_str()) {
            out.push_str(&h.path);
            out.push('\n');
            last_path = Some(&h.path);
        }
        out.push_str(&format!("  {}: {}\n", h.line, h.text.trim_end()));
    }
    ToolOutput::ok(out.trim_end().to_string())
}

/// The regex crate's parse errors are multi-line (pattern + caret diagram);
/// the final "error: ..." line is the part the model can act on.
fn compact_regex_error(err: &str) -> String {
    err.lines().last().unwrap_or(err).trim().to_string()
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
        std::fs::write(root.join("src/main.rs"), "fn main() {\n    alpha_token_needle();\n}\n")
            .unwrap();
        std::fs::write(root.join("src/lib.rs"), "// alpha_token_needle here too\n").unwrap();
        dir
    }

    #[tokio::test]
    async fn no_index_uses_fallback_grouped_output() {
        let dir = fixture();
        let (ctx, _rx) = tool_ctx(dir.path());
        let tool = GrepTool::new(None);
        let out = tool.run(json!({"pattern": "alpha_token_needle"}), &ctx).await.unwrap();
        assert!(!out.is_error);
        assert!(out.content.contains("src/main.rs"), "{}", out.content);
        assert!(out.content.contains("  2: "), "{}", out.content);
    }

    #[tokio::test]
    async fn regex_mode_matches_via_fallback() {
        let dir = fixture();
        let (ctx, _rx) = tool_ctx(dir.path());
        let tool = GrepTool::new(None);
        let out = tool
            .run(json!({"pattern": r"alpha_\w+_needle", "mode": "regex"}), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error);
        assert!(out.content.contains("src/main.rs"), "{}", out.content);
    }

    #[tokio::test]
    async fn invalid_regex_is_corrective() {
        let dir = fixture();
        let (ctx, _rx) = tool_ctx(dir.path());
        let tool = GrepTool::new(None);
        let out =
            tool.run(json!({"pattern": "([unclosed", "mode": "regex"}), &ctx).await.unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("Invalid regex"), "{}", out.content);
        assert!(out.content.contains("mode=plain"), "{}", out.content);
    }

    #[tokio::test]
    async fn unknown_mode_is_corrective() {
        let dir = fixture();
        let (ctx, _rx) = tool_ctx(dir.path());
        let tool = GrepTool::new(None);
        let out = tool.run(json!({"pattern": "x", "mode": "glob"}), &ctx).await.unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("plain"), "{}", out.content);
    }

    #[tokio::test]
    async fn missing_pattern_is_corrective() {
        let dir = fixture();
        let (ctx, _rx) = tool_ctx(dir.path());
        let tool = GrepTool::new(None);
        let out = tool.run(json!({}), &ctx).await.unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("pattern"), "{}", out.content);
    }

    #[tokio::test]
    async fn no_match_hints_fuzzy() {
        let dir = fixture();
        let (ctx, _rx) = tool_ctx(dir.path());
        let tool = GrepTool::new(None);
        let out = tool.run(json!({"pattern": "zz_nothing_zz"}), &ctx).await.unwrap();
        assert!(!out.is_error);
        assert!(out.content.contains("no matches for 'zz_nothing_zz'"), "{}", out.content);
        assert!(out.content.contains("mode=fuzzy"), "{}", out.content);
    }

    #[test]
    fn render_groups_hits_and_surfaces_note() {
        let hits = [
            GrepHit { path: "a.rs".into(), line: 1, text: "one".into() },
            GrepHit { path: "a.rs".into(), line: 4, text: "two".into() },
            GrepHit { path: "b.rs".into(), line: 9, text: "three".into() },
        ];
        let out = render("x", &hits, Some("error: oops".into()));
        assert_eq!(
            out.content,
            "note: invalid regex, searched literally instead: error: oops\n\
             a.rs\n  1: one\n  4: two\nb.rs\n  9: three"
        );
    }
}
