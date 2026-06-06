//! find_files tool. (WP6)
//!
//! Contract:
//! - spec: `find_files` / "Fuzzily find files by name or path fragment." /
//!   `{query: string (required), limit?: integer}` (default limit 20).
//! - effect: ReadOnly.
//! - run: `index.fuzzy(query, limit)`; output one relative path per line
//!   (append " (modified)" etc. when git status is present). Empty ->
//!   "no files matched '{query}'". Index None/NotReady -> fallback::find
//!   (walkdir substring match), prefixed with nothing — the model needn't
//!   know. Index mid-scan partial results are fine.

use std::sync::Arc;

use async_trait::async_trait;
use mini_core::tool::{Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolSpec};

use super::SearchIndex;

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
        unimplemented!("WP6: find_files")
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }

    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        let _ = (args, ctx, &self.index);
        unimplemented!("WP6: find_files")
    }
}
