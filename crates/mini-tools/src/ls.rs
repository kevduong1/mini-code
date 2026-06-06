//! ls. (WP5)
//!
//! Contract:
//! - spec: `ls` / "List the entries of a directory." / `{path?: string}`.
//! - effect: ReadOnly.
//! - run: default ".", resolve against cwd. One entry per line, dirs
//!   suffixed "/", sorted dirs-first then alpha, hidden files included but
//!   `.git`/`node_modules`/`target` annotated " (ignored)". Cap at 200
//!   entries with "… and N more". Nonexistent/not-a-dir -> error output.

use async_trait::async_trait;
use mini_core::tool::{Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolSpec};

pub struct LsTool;

#[async_trait]
impl Tool for LsTool {
    fn spec(&self) -> ToolSpec {
        unimplemented!("WP5: ls")
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }

    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        let _ = (args, ctx);
        unimplemented!("WP5: ls")
    }
}
