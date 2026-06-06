//! Native tool-call extractor: the first link of the chain, covering models
//! that emit real OpenAI-style tool calls.
//!
//! Behavior (contract):
//! - Claims the output iff `raw.native_calls` is non-empty — the server
//!   said these are tool calls, so no later (text-scraping) link gets a say.
//! - Arguments parse via [`repair_json`] (empty string -> `{}`). A repair
//!   failure or non-object result degrades to `{}` rather than dropping the
//!   call: registry validation then sends the schema back to the model as a
//!   corrective tool result, which beats silently losing the call.
//! - Ids are synthesized as `call_{i}` (position in `native_calls`) when the
//!   server omitted them.
//! - Names not in `known_tools` are filtered out (anti-hallucination) but
//!   the output is STILL claimed — even when every call is filtered the turn
//!   then ends cleanly on the remaining text.
//! - `cleaned_text` is `raw.text` unchanged: native calls never appear in
//!   the visible text.

use std::collections::HashSet;

use crate::extract::{Extracted, RawAssistantOutput, ToolCallExtractor, repair_json};
use crate::tool::ToolSpec;
use crate::types::ToolCall;

pub struct NativeExtractor;

impl ToolCallExtractor for NativeExtractor {
    fn name(&self) -> &'static str {
        "native"
    }

    fn extract(&self, raw: &RawAssistantOutput, known_tools: &[ToolSpec]) -> Option<Extracted> {
        if raw.native_calls.is_empty() {
            return None;
        }
        let known: HashSet<&str> = known_tools.iter().map(|t| t.name.as_str()).collect();
        let mut calls = Vec::with_capacity(raw.native_calls.len());
        for (i, rc) in raw.native_calls.iter().enumerate() {
            if !known.contains(rc.name.as_str()) {
                tracing::debug!(name = %rc.name, "dropping native call to unknown tool");
                continue;
            }
            let trimmed = rc.arguments.trim();
            let arguments = if trimmed.is_empty() {
                serde_json::json!({})
            } else {
                match repair_json(trimmed) {
                    Ok(v) if v.is_object() => v,
                    // Unrepairable / non-object args: run with `{}` so the
                    // registry's validation error teaches the model.
                    _ => {
                        tracing::debug!(name = %rc.name, "native call args unrepairable; using {{}}");
                        serde_json::json!({})
                    }
                }
            };
            calls.push(ToolCall {
                id: rc.id.clone().unwrap_or_else(|| format!("call_{i}")),
                name: rc.name.clone(),
                arguments,
            });
        }
        Some(Extracted { calls, cleaned_text: raw.text.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::RawToolCall;
    use serde_json::json;

    fn known() -> Vec<ToolSpec> {
        ["read_file", "ls", "bash"]
            .iter()
            .map(|n| ToolSpec {
                name: n.to_string(),
                description: "x.".into(),
                parameters: json!({"type": "object", "properties": {}}),
            })
            .collect()
    }

    fn raw(calls: Vec<RawToolCall>, text: &str) -> RawAssistantOutput {
        RawAssistantOutput { text: text.to_string(), native_calls: calls, finish_reason: None }
    }

    #[test]
    fn does_not_claim_without_native_calls() {
        let r = raw(vec![], "just some prose");
        assert!(NativeExtractor.extract(&r, &known()).is_none());
    }

    #[test]
    fn parses_clean_args_and_keeps_text() {
        let r = raw(
            vec![RawToolCall {
                id: Some("abc".into()),
                name: "read_file".into(),
                arguments: r#"{"path": "src/main.rs"}"#.into(),
            }],
            "Reading the file now.",
        );
        let out = NativeExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls.len(), 1);
        assert_eq!(out.calls[0].id, "abc");
        assert_eq!(out.calls[0].arguments, json!({"path": "src/main.rs"}));
        assert_eq!(out.cleaned_text, "Reading the file now.");
    }

    #[test]
    fn repairs_sloppy_args_and_synthesizes_ids() {
        let r = raw(
            vec![
                RawToolCall {
                    id: None,
                    name: "read_file".into(),
                    arguments: "{'path': 'a.rs',}".into(),
                },
                RawToolCall { id: None, name: "ls".into(), arguments: "".into() },
            ],
            "",
        );
        let out = NativeExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls[0].id, "call_0");
        assert_eq!(out.calls[0].arguments, json!({"path": "a.rs"}));
        assert_eq!(out.calls[1].id, "call_1");
        assert_eq!(out.calls[1].arguments, json!({}));
    }

    #[test]
    fn unrepairable_args_degrade_to_empty_object() {
        let r = raw(
            vec![RawToolCall { id: None, name: "bash".into(), arguments: "not json at all".into() }],
            "",
        );
        let out = NativeExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls[0].arguments, json!({}));
    }

    #[test]
    fn unknown_names_filtered_but_output_still_claimed() {
        let r = raw(
            vec![
                RawToolCall { id: None, name: "hallucinated".into(), arguments: "{}".into() },
                RawToolCall { id: None, name: "ls".into(), arguments: "{}".into() },
            ],
            "",
        );
        let out = NativeExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls.len(), 1);
        assert_eq!(out.calls[0].name, "ls");
    }

    #[test]
    fn all_filtered_still_claims_with_empty_calls() {
        let r = raw(
            vec![RawToolCall { id: None, name: "made_up".into(), arguments: "{}".into() }],
            "",
        );
        let out = NativeExtractor.extract(&r, &known()).unwrap();
        assert!(out.calls.is_empty());
        assert_eq!(out.cleaned_text, "");
    }
}
