//! `<tool_call>` tag extractor (Hermes/Qwen format). (WP7)
//!
//! Contract — claims the output iff it finds at least one well-enough-formed
//! call in `raw.text` (only consulted when earlier links didn't claim):
//! - `<tool_call>{"name": "...", "arguments": {...}}</tool_call>` — the
//!   Hermes/Qwen family format, JSON parsed leniently via `repair_json`.
//!   Tolerate an UNCLOSED final tag (truncated generations).
//! - `<function=name>{json args}</function>` variant (some llama.cpp
//!   templates).
//! - Accept `"arguments"` or `"parameters"` as the args key; missing args ->
//!   `{}`.
//! - Names not in `known_tools` are dropped; if every parsed call is
//!   dropped, do NOT claim (return None) so later links can try.
//! - `cleaned_text` = text with the matched markup removed, trimmed.

use crate::extract::{Extracted, RawAssistantOutput, ToolCallExtractor};
use crate::tool::ToolSpec;

pub struct XmlTagExtractor;

impl ToolCallExtractor for XmlTagExtractor {
    fn name(&self) -> &'static str {
        "xml_tag"
    }

    fn extract(&self, raw: &RawAssistantOutput, known_tools: &[ToolSpec]) -> Option<Extracted> {
        let _ = (raw, known_tools);
        unimplemented!("WP7: xml_tag extractor")
    }
}
