//! write_file. (WP5)
//!
//! Contract:
//! - spec: `write_file` / "Create or overwrite a file with the given
//!   content." / `{path: string (required), content: string (required)}`.
//! - effect: Mutating.
//! - run: resolve against cwd; create parent dirs; report
//!   "wrote N bytes to {path}" (+ " (replaced existing file)" when it
//!   existed). Refuse paths escaping cwd via `..` after normalization
//!   (error output, not Err).

use async_trait::async_trait;
use mini_core::tool::{Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolSpec};

pub struct WriteFileTool;

#[async_trait]
impl Tool for WriteFileTool {
    fn spec(&self) -> ToolSpec {
        unimplemented!("WP5: write_file")
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::Mutating
    }

    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        let _ = (args, ctx);
        unimplemented!("WP5: write_file")
    }
}
