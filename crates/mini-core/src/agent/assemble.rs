//! Streaming tool-call assembly. (WP4)
//!
//! Accumulates `ToolCallDelta` fragments into `RawToolCall`s, hardened
//! against real server quirks (docs/research/openai-compat.md):
//!
//! - Standard servers: calls keyed by `index`; `id`/`name` arrive on the
//!   first fragment, `arguments` accumulate across fragments.
//! - Ollama #15457: EVERY call arrives with `index: 0` — a delta carrying a
//!   new `id` OR a new `function.name` at an already-seen index STARTS A NEW
//!   CALL instead of appending.
//! - Missing `id`: synthesize `call_{n}` (stable per call, n session-local).
//! - `arguments` may arrive as a complete JSON object instead of string
//!   fragments (llama.cpp #20198) — the provider already stringifies; the
//!   assembler just appends.
//! - Out-of-order/echoed `name` fragments: a repeated identical `name` on a
//!   later delta for the same call is NOT a new call.
//!
//! `take()` drains assembled calls in arrival order.

use crate::extract::RawToolCall;
use crate::provider::ToolCallDelta;

#[derive(Debug, Default)]
pub struct ToolCallAssembler {
    // WP4: implementation state.
}

impl ToolCallAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, delta: ToolCallDelta) {
        let _ = delta;
        unimplemented!("WP4: tool-call assembly")
    }

    pub fn is_empty(&self) -> bool {
        unimplemented!("WP4: tool-call assembly")
    }

    /// Drain assembled calls in arrival order.
    pub fn take(&mut self) -> Vec<RawToolCall> {
        unimplemented!("WP4: tool-call assembly")
    }
}
