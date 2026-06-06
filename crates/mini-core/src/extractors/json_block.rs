//! Fenced/bare JSON tool-call extractor. (WP7)
//!
//! Contract — claims the output iff it finds a call (only consulted when
//! earlier links didn't claim):
//! - fenced ```json blocks containing `{"name": ..., "arguments": ...}` —
//!   Qwen2.5-Coder's actual no-native-tools format;
//! - a BARE top-level JSON object of that shape (the whole text, or the text
//!   after a short prose prefix);
//! - accepted shapes: `{"name", "arguments"}`, `{"tool", "parameters"}`,
//!   `{"function": {"name", "arguments"}}`; args key missing -> `{}`.
//! - Parse via `repair_json`. Names not in `known_tools` -> drop; if every
//!   candidate drops, return None.
//! - Plain prose JSON that is NOT call-shaped (no recognized name key) must
//!   NOT be claimed — answers legitimately contain JSON.
//! - `cleaned_text` = text with the matched block removed, trimmed.

use crate::extract::{Extracted, RawAssistantOutput, ToolCallExtractor};
use crate::tool::ToolSpec;

pub struct JsonBlockExtractor;

impl ToolCallExtractor for JsonBlockExtractor {
    fn name(&self) -> &'static str {
        "json_block"
    }

    fn extract(&self, raw: &RawAssistantOutput, known_tools: &[ToolSpec]) -> Option<Extracted> {
        let _ = (raw, known_tools);
        unimplemented!("WP7: json_block extractor")
    }
}
