//! read_file. (WP5)
//!
//! Contract:
//! - spec: `read_file` / "Read a file with line numbers." /
//!   `{path: string (required), offset?: integer, limit?: integer}`.
//! - effect: ReadOnly.
//! - run: resolve `path` against `ctx.cwd` when relative. Default
//!   `limit` 200 lines, 1-based `offset`. Output: `{line:>5}|{text}` per
//!   line, each line clipped at 500 chars (`…` suffix). Binary file ->
//!   error output "binary file (N bytes)". Nonexistent -> error output
//!   naming the path (model self-corrects with find_files). When clipped
//!   by limit, append "… file has N lines, showing {a}-{b}; rerun with
//!   offset={b+1}". All output through truncate::shape (head-biased).

use async_trait::async_trait;
use mini_core::tool::{Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolSpec};

pub struct ReadFileTool;

#[async_trait]
impl Tool for ReadFileTool {
    fn spec(&self) -> ToolSpec {
        unimplemented!("WP5: read_file")
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }

    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        let _ = (args, ctx);
        unimplemented!("WP5: read_file")
    }
}
