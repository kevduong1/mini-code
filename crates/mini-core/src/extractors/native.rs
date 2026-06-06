//! Native tool-call extractor. (WP7)
//!
//! Contract:
//! - Claims the output iff `raw.native_calls` is non-empty.
//! - For each `RawToolCall`: parse arguments via `crate::extract::repair_json`
//!   (empty string -> `{}`). If repair yields a non-object or fails entirely,
//!   produce the call with `{}` arguments — registry validation then sends
//!   the schema back to the model as a corrective tool result, which beats
//!   silently dropping the call.
//! - Synthesize ids `call_{n}` for calls lacking one.
//! - Filter calls whose name is not in `known_tools` (anti-hallucination);
//!   if ALL calls are filtered out and there is no text, still claim with
//!   empty calls (ends the turn cleanly).
//! - `cleaned_text` = `raw.text` unchanged (native calls aren't in the text).

use crate::extract::{Extracted, RawAssistantOutput, ToolCallExtractor};
use crate::tool::ToolSpec;

pub struct NativeExtractor;

impl ToolCallExtractor for NativeExtractor {
    fn name(&self) -> &'static str {
        "native"
    }

    fn extract(&self, raw: &RawAssistantOutput, known_tools: &[ToolSpec]) -> Option<Extracted> {
        let _ = (raw, known_tools);
        unimplemented!("WP7: native extractor")
    }
}
