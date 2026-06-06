//! `<tool_call>` tag extractor (Hermes/Qwen format).
//!
//! Behavior (contract) — claims the output iff it finds at least one
//! well-enough-formed call in `raw.text` (only consulted when earlier links
//! didn't claim):
//! - `<tool_call>{"name": "...", "arguments": {...}}</tool_call>` — the
//!   Hermes/Qwen family format. JSON is parsed leniently via [`repair_json`]
//!   (single quotes, trailing commas, truncation). An UNCLOSED final tag
//!   (truncated generation) is tolerated: the body runs to end-of-text.
//! - `<function=name>{json args}</function>` variant (some llama.cpp chat
//!   templates); the body is the args object directly.
//! - `"arguments"` or `"parameters"` are both accepted as the args key;
//!   missing or non-object args become `{}`.
//! - Names not in `known_tools` are dropped (anti-hallucination); if EVERY
//!   parsed call is dropped, the extractor returns `None` so later chain
//!   links can try.
//! - `cleaned_text` is the surrounding prose with all matched call markup
//!   removed (including dropped-name markup), trimmed.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

use crate::extract::{Extracted, RawAssistantOutput, ToolCallExtractor, repair_json};
use crate::tool::ToolSpec;
use crate::types::ToolCall;

const OPEN_TAG: &str = "<tool_call>";
const CLOSE_TAG: &str = "</tool_call>";
const FN_CLOSE_TAG: &str = "</function>";

static FN_OPEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<function=([\w.\-]+)>").expect("static regex"));

pub struct XmlTagExtractor;

impl ToolCallExtractor for XmlTagExtractor {
    fn name(&self) -> &'static str {
        "xml_tag"
    }

    fn extract(&self, raw: &RawAssistantOutput, known_tools: &[ToolSpec]) -> Option<Extracted> {
        let text = raw.text.as_str();
        let mut candidates: Vec<(Range<usize>, String, serde_json::Value)> = Vec::new();

        // <tool_call>{...}</tool_call>, tolerating an unclosed final tag.
        let mut from = 0;
        while let Some(rel) = text[from..].find(OPEN_TAG) {
            let open_at = from + rel;
            let body_start = open_at + OPEN_TAG.len();
            let (body_end, span_end) = match text[body_start..].find(CLOSE_TAG) {
                Some(p) => (body_start + p, body_start + p + CLOSE_TAG.len()),
                None => (text.len(), text.len()),
            };
            if let Some((name, args)) = parse_call_body(&text[body_start..body_end]) {
                candidates.push((open_at..span_end, name, args));
            }
            if span_end >= text.len() {
                break;
            }
            from = span_end;
        }

        // <function=name>{args}</function>, same unclosed tolerance.
        for cap in FN_OPEN.captures_iter(text) {
            let whole = cap.get(0).expect("regex group 0");
            let name = cap[1].to_string();
            let body_start = whole.end();
            let (body_end, span_end) = match text[body_start..].find(FN_CLOSE_TAG) {
                Some(p) => (body_start + p, body_start + p + FN_CLOSE_TAG.len()),
                None => (text.len(), text.len()),
            };
            let body = text[body_start..body_end].trim();
            let args = if body.is_empty() {
                serde_json::json!({})
            } else {
                match repair_json(body) {
                    Ok(v) if v.is_object() => v,
                    _ => serde_json::json!({}),
                }
            };
            candidates.push((whole.start()..span_end, name, args));
        }

        if candidates.is_empty() {
            return None;
        }
        candidates.sort_by_key(|(span, ..)| span.start);

        let known: HashSet<&str> = known_tools.iter().map(|t| t.name.as_str()).collect();
        let mut calls = Vec::new();
        for (_, name, args) in &candidates {
            if known.contains(name.as_str()) {
                calls.push(ToolCall {
                    id: format!("call_{}", calls.len()),
                    name: name.clone(),
                    arguments: args.clone(),
                });
            } else {
                tracing::debug!(name = %name, "dropping <tool_call> to unknown tool");
            }
        }
        // Every candidate was a hallucinated name: don't claim, let the next
        // link (e.g. json_block) have a look at the raw text.
        if calls.is_empty() {
            return None;
        }

        let spans: Vec<Range<usize>> = candidates.into_iter().map(|(s, ..)| s).collect();
        Some(Extracted { calls, cleaned_text: remove_spans(text, &spans) })
    }
}

/// Parse a `<tool_call>` body: a JSON object with a `name` and optional
/// `arguments`/`parameters`.
fn parse_call_body(body: &str) -> Option<(String, serde_json::Value)> {
    let v = repair_json(body).ok()?;
    let obj = v.as_object()?;
    let name = obj.get("name")?.as_str()?.to_string();
    let args = obj.get("arguments").or_else(|| obj.get("parameters")).cloned();
    Some((name, normalize_args(args)))
}

/// Args must end up a JSON object: objects pass through, stringified JSON is
/// re-parsed (models double-encode), everything else degrades to `{}`.
pub(crate) fn normalize_args(args: Option<serde_json::Value>) -> serde_json::Value {
    match args {
        Some(v @ serde_json::Value::Object(_)) => v,
        Some(serde_json::Value::String(s)) => match repair_json(&s) {
            Ok(v) if v.is_object() => v,
            _ => serde_json::json!({}),
        },
        _ => serde_json::json!({}),
    }
}

/// Remove (sorted, non-overlapping) byte ranges from `text`, trim the result.
pub(crate) fn remove_spans(text: &str, spans: &[Range<usize>]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    for span in spans {
        if span.start < pos {
            continue; // overlapping (shouldn't happen); skip defensively
        }
        out.push_str(&text[pos..span.start]);
        pos = span.end;
    }
    out.push_str(&text[pos..]);
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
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

    fn raw(text: &str) -> RawAssistantOutput {
        RawAssistantOutput { text: text.to_string(), native_calls: vec![], finish_reason: None }
    }

    #[test]
    fn single_tool_call_with_prose_around() {
        let r = raw(
            "Let me look at that file.\n<tool_call>\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"src/main.rs\"}}\n</tool_call>\nI'll report back.",
        );
        let out = XmlTagExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls.len(), 1);
        assert_eq!(out.calls[0].name, "read_file");
        assert_eq!(out.calls[0].arguments, json!({"path": "src/main.rs"}));
        assert!(out.cleaned_text.contains("Let me look at that file."));
        assert!(out.cleaned_text.contains("I'll report back."));
        assert!(!out.cleaned_text.contains("tool_call"));
    }

    #[test]
    fn multiple_tool_calls() {
        let r = raw(
            "<tool_call>{\"name\": \"read_file\", \"arguments\": {\"path\": \"a.rs\"}}</tool_call>\n<tool_call>{\"name\": \"read_file\", \"arguments\": {\"path\": \"b.rs\"}}</tool_call>",
        );
        let out = XmlTagExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls.len(), 2);
        assert_eq!(out.calls[0].id, "call_0");
        assert_eq!(out.calls[1].id, "call_1");
        assert_eq!(out.calls[1].arguments, json!({"path": "b.rs"}));
        assert_eq!(out.cleaned_text, "");
    }

    #[test]
    fn unclosed_final_tag_tolerated() {
        let r = raw("Checking.\n<tool_call>{\"name\": \"ls\", \"arguments\": {\"path\": \".\"");
        let out = XmlTagExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls.len(), 1);
        assert_eq!(out.calls[0].name, "ls");
        assert_eq!(out.calls[0].arguments, json!({"path": "."}));
        assert_eq!(out.cleaned_text, "Checking.");
    }

    #[test]
    fn function_equals_variant() {
        let r = raw("<function=read_file>{\"path\": \"a.rs\"}</function>");
        let out = XmlTagExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls.len(), 1);
        assert_eq!(out.calls[0].name, "read_file");
        assert_eq!(out.calls[0].arguments, json!({"path": "a.rs"}));
    }

    #[test]
    fn sloppy_json_repaired_and_parameters_key_accepted() {
        let r = raw("<tool_call>{'name': 'bash', 'parameters': {'cmd': 'ls -la',}}</tool_call>");
        let out = XmlTagExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls[0].name, "bash");
        assert_eq!(out.calls[0].arguments, json!({"cmd": "ls -la"}));
    }

    #[test]
    fn stringified_arguments_reparsed() {
        let r = raw(
            "<tool_call>{\"name\": \"read_file\", \"arguments\": \"{\\\"path\\\": \\\"a.rs\\\"}\"}</tool_call>",
        );
        let out = XmlTagExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls[0].arguments, json!({"path": "a.rs"}));
    }

    #[test]
    fn unknown_name_among_known_is_dropped() {
        let r = raw(
            "<tool_call>{\"name\": \"made_up\", \"arguments\": {}}</tool_call><tool_call>{\"name\": \"ls\", \"arguments\": {}}</tool_call>",
        );
        let out = XmlTagExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls.len(), 1);
        assert_eq!(out.calls[0].name, "ls");
        // Dropped markup is removed from the cleaned text too.
        assert!(!out.cleaned_text.contains("made_up"));
    }

    #[test]
    fn all_unknown_returns_none() {
        let r = raw("<tool_call>{\"name\": \"made_up\", \"arguments\": {}}</tool_call>");
        assert!(XmlTagExtractor.extract(&r, &known()).is_none());
    }

    #[test]
    fn no_tags_returns_none() {
        let r = raw("Just a normal reply with no calls in it.");
        assert!(XmlTagExtractor.extract(&r, &known()).is_none());
    }

    #[test]
    fn unparseable_body_returns_none() {
        let r = raw("<tool_call>this is not json</tool_call>");
        assert!(XmlTagExtractor.extract(&r, &known()).is_none());
    }
}
