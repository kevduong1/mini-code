//! grep tool. (WP6)
//!
//! Contract:
//! - spec: `grep` / "Search file contents." /
//!   `{pattern: string (required), mode?: string, limit?: integer}`
//!   (mode ∈ "plain"|"regex"|"fuzzy"; default: auto — regex when the
//!   pattern contains regex metacharacters, else plain; limit default 30).
//! - effect: ReadOnly.
//! - run: `index.grep(...)`; output `{path}:{line}: {text}` per hit,
//!   grouped by file (path printed once, hits indented under it saves
//!   tokens). Surface `regex_fallback_error` as a leading "note: ...".
//!   Empty -> "no matches for '{pattern}'" + hint to try mode=fuzzy.
//!   Index None/NotReady -> fallback::grep (walkdir+regex crate).

use std::sync::Arc;

use async_trait::async_trait;
use mini_core::tool::{Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolSpec};

use super::SearchIndex;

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
        unimplemented!("WP6: grep")
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }

    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        let _ = (args, ctx, &self.index);
        unimplemented!("WP6: grep")
    }
}
