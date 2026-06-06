//! edit_file: exact string replacement. (WP5)
//!
//! Contract:
//! - spec: `edit_file` / "Replace an exact text snippet in a file." /
//!   `{path: string (required), old: string (required), new: string
//!   (required)}`.
//! - effect: Mutating.
//! - run: exact match of `old` in the file:
//!   - 0 matches -> error output "old text not found in {path}. Read the
//!     file again — the text must match exactly, including whitespace."
//!     PLUS, when a whitespace-insensitive match exists, append the actual
//!     candidate region so the model can copy it verbatim.
//!   - N>1 matches -> error output "found N occurrences; include more
//!     surrounding context to make it unique".
//!   - 1 match -> replace, write, report "edited {path}: -A/+B lines"
//!     with a ±3-line diff-style preview of the changed region.

use async_trait::async_trait;
use mini_core::tool::{Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolSpec};

pub struct EditFileTool;

#[async_trait]
impl Tool for EditFileTool {
    fn spec(&self) -> ToolSpec {
        unimplemented!("WP5: edit_file")
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::Mutating
    }

    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        let _ = (args, ctx);
        unimplemented!("WP5: edit_file")
    }
}
