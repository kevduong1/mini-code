//! Fenced/bare JSON tool-call extractor (Qwen2.5-Coder's actual
//! no-native-tools format, plus assorted bare-object emitters).
//!
//! Behavior (contract) — claims the output iff it finds a call (only
//! consulted when earlier links didn't claim):
//! - fenced ``` blocks (info string "json" or empty) whose body parses to a
//!   call-shaped object; every such fence in the text is collected;
//! - failing that, ONE bare top-level JSON object: the whole text, or the
//!   text after a short prose prefix (heuristic: <=240 chars and <=3 lines
//!   before the first `{`) — deeper JSON is treated as quoted material;
//! - accepted shapes: `{"name", "arguments"}`, `{"tool", "parameters"}`,
//!   `{"function": {"name", "arguments"}}` (args/params keys interchangeable).
//!   An `arguments`/`parameters` key must be PRESENT: bare JSON is a weak
//!   signal, and requiring the args key keeps prose JSON (config dumps,
//!   explanations) that merely contains a tool-like `name` from executing.
//! - JSON parses via [`repair_json`] (single quotes, trailing commas,
//!   truncation). Names not in `known_tools` drop; if every candidate drops,
//!   `None` — so prose JSON naming nothing real is never executed.
//! - Plain prose JSON that is NOT call-shaped (no recognized name key, or no
//!   args key) is never claimed: answers legitimately contain JSON.
//! - `cleaned_text` is the text with the matched block(s) removed, trimmed.

use std::collections::HashSet;
use std::ops::Range;

use super::xml_tag::{json_object_span, normalize_args, remove_spans};
use crate::extract::{Extracted, RawAssistantOutput, ToolCallExtractor, repair_json};
use crate::tool::ToolSpec;
use crate::types::ToolCall;

/// Longest prose prefix allowed before a bare call object.
const MAX_BARE_PREFIX_CHARS: usize = 240;
const MAX_BARE_PREFIX_LINES: usize = 3;

pub struct JsonBlockExtractor;

impl ToolCallExtractor for JsonBlockExtractor {
    fn name(&self) -> &'static str {
        "json_block"
    }

    fn extract(&self, raw: &RawAssistantOutput, known_tools: &[ToolSpec]) -> Option<Extracted> {
        let text = raw.text.as_str();
        let mut candidates = fenced_candidates(text);
        if candidates.is_empty()
            && let Some(c) = bare_candidate(text)
        {
            candidates.push(c);
        }
        if candidates.is_empty() {
            return None;
        }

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
                tracing::debug!(name = %name, "dropping json-block call to unknown tool");
            }
        }
        // No real tool named: this was prose JSON, not a call. Don't claim.
        if calls.is_empty() {
            return None;
        }

        let spans: Vec<Range<usize>> = candidates.into_iter().map(|(s, ..)| s).collect();
        Some(Extracted { calls, cleaned_text: remove_spans(text, &spans) })
    }
}

/// All ```/```json fences whose body is call-shaped. Span covers the fence
/// markers. An unclosed final fence (truncated generation) runs to the end.
fn fenced_candidates(text: &str) -> Vec<(Range<usize>, String, serde_json::Value)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = text[from..].find("```") {
        let fence_at = from + rel;
        let info_start = fence_at + 3;
        let Some(nl) = text[info_start..].find('\n') else { break };
        let info = text[info_start..info_start + nl].trim();
        let body_start = info_start + nl + 1;

        if info.is_empty() || info.eq_ignore_ascii_case("json") {
            // Find the JSON object string-aware so a code fence INSIDE a
            // string argument (e.g. write_file content that is itself
            // markdown) can't truncate the call at the wrong ```.
            if let Some((obj_start, obj_end)) = json_object_span(text, body_start) {
                let span_end = match text[obj_end..].find("```") {
                    Some(p) => obj_end + p + 3,
                    None => text.len(),
                };
                if let Some((name, args)) = parse_call_shape(&text[obj_start..obj_end]) {
                    out.push((fence_at..span_end, name, args));
                }
                if span_end >= text.len() {
                    break;
                }
                from = span_end;
                continue;
            }
        }

        // Not a JSON fence (or no object): skip past its closing fence.
        match text[body_start..].find("```") {
            Some(p) => from = body_start + p + 3,
            None => break,
        }
    }
    out
}

/// A single bare call object, allowed only at the start of the text or after
/// a short prose prefix.
fn bare_candidate(text: &str) -> Option<(Range<usize>, String, serde_json::Value)> {
    let start = text.find('{')?;
    let prefix = &text[..start];
    if prefix.len() > MAX_BARE_PREFIX_CHARS || prefix.matches('\n').count() > MAX_BARE_PREFIX_LINES
    {
        return None;
    }
    let (_, end) = json_object_span(text, start)?;
    let (name, args) = parse_call_shape(&text[start..end])?;
    Some((start..end, name, args))
}

/// Recognize the accepted call shapes; anything else is prose JSON.
///
/// Unlike the explicit `<tool_call>` tag, bare/fenced JSON is a WEAK signal:
/// a registered tool name (`ls`, `bash`, `grep`) can appear by coincidence in
/// a config dump or an explanation. To avoid executing prose, we require an
/// `arguments`/`parameters` key to be PRESENT — every documented call format
/// carries one, and prose JSON essentially never does. Missing it is treated
/// as a miss (the model simply retries), which is far safer than a false
/// tool execution.
fn parse_call_shape(s: &str) -> Option<(String, serde_json::Value)> {
    let v = repair_json(s).ok()?;
    let obj = v.as_object()?;
    if let Some(fo) = obj.get("function").and_then(|f| f.as_object()) {
        let name = fo.get("name")?.as_str()?.to_string();
        let args = fo.get("arguments").or_else(|| fo.get("parameters"))?;
        return Some((name, normalize_args(Some(args.clone()))));
    }
    let name = obj.get("name").or_else(|| obj.get("tool"))?.as_str()?.to_string();
    let args = obj.get("arguments").or_else(|| obj.get("parameters"))?;
    Some((name, normalize_args(Some(args.clone()))))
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
    fn fenced_json_block() {
        let r = raw(
            "I'll check the file:\n```json\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"src/main.rs\"}}\n```",
        );
        let out = JsonBlockExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls.len(), 1);
        assert_eq!(out.calls[0].name, "read_file");
        assert_eq!(out.calls[0].arguments, json!({"path": "src/main.rs"}));
        assert_eq!(out.cleaned_text, "I'll check the file:");
    }

    #[test]
    fn multiple_fenced_blocks() {
        let r = raw(
            "```json\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"a.rs\"}}\n```\nand then\n```json\n{\"name\": \"ls\", \"arguments\": {}}\n```",
        );
        let out = JsonBlockExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls.len(), 2);
        assert_eq!(out.calls[1].name, "ls");
        assert_eq!(out.cleaned_text, "and then");
    }

    #[test]
    fn bare_object_name_arguments() {
        let r = raw("{\"name\": \"ls\", \"arguments\": {\"path\": \".\"}}");
        let out = JsonBlockExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls[0].name, "ls");
        assert_eq!(out.calls[0].arguments, json!({"path": "."}));
        assert_eq!(out.cleaned_text, "");
    }

    #[test]
    fn bare_object_after_short_prose_prefix() {
        let r = raw("Let me list the files.\n{\"name\": \"ls\", \"arguments\": {}}");
        let out = JsonBlockExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls.len(), 1);
        assert_eq!(out.cleaned_text, "Let me list the files.");
    }

    #[test]
    fn tool_parameters_shape() {
        let r = raw("{\"tool\": \"bash\", \"parameters\": {\"cmd\": \"git status\"}}");
        let out = JsonBlockExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls[0].name, "bash");
        assert_eq!(out.calls[0].arguments, json!({"cmd": "git status"}));
    }

    #[test]
    fn nested_function_shape() {
        let r = raw("{\"function\": {\"name\": \"read_file\", \"arguments\": {\"path\": \"x\"}}}");
        let out = JsonBlockExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls[0].name, "read_file");
        assert_eq!(out.calls[0].arguments, json!({"path": "x"}));
    }

    #[test]
    fn sloppy_json_repaired() {
        let r = raw("{'name': 'read_file', 'arguments': {'path': 'a.rs',}}");
        let out = JsonBlockExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls[0].arguments, json!({"path": "a.rs"}));
    }

    #[test]
    fn truncated_bare_object_repaired() {
        let r = raw("{\"name\": \"read_file\", \"arguments\": {\"path\": \"a.rs\"");
        let out = JsonBlockExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls[0].arguments, json!({"path": "a.rs"}));
    }

    #[test]
    fn unknown_tool_name_returns_none() {
        let r = raw("{\"name\": \"made_up\", \"arguments\": {}}");
        assert!(JsonBlockExtractor.extract(&r, &known()).is_none());
    }

    #[test]
    fn non_call_json_in_prose_not_claimed() {
        let r = raw(
            "The server config looks like this:\n```json\n{\"port\": 8080, \"host\": \"localhost\"}\n```\nAdjust as needed.",
        );
        assert!(JsonBlockExtractor.extract(&r, &known()).is_none());
    }

    #[test]
    fn name_keyed_prose_json_with_unknown_name_not_claimed() {
        // Looks call-shaped ({"name": ...}) but names no registered tool.
        let r = raw("{\"name\": \"Alice\", \"age\": 30}");
        assert!(JsonBlockExtractor.extract(&r, &known()).is_none());
    }

    #[test]
    fn deep_json_in_long_prose_not_claimed() {
        let long_prefix = "word ".repeat(60); // > 240 chars of prose
        let r = raw(&format!("{long_prefix}{{\"name\": \"ls\", \"arguments\": {{}}}}"));
        assert!(JsonBlockExtractor.extract(&r, &known()).is_none());
    }

    #[test]
    fn plain_prose_returns_none() {
        let r = raw("All done. The function returns 42.");
        assert!(JsonBlockExtractor.extract(&r, &known()).is_none());
    }
}

#[cfg(test)]
mod review_regressions {
    use super::*;
    use serde_json::json;

    fn known() -> Vec<ToolSpec> {
        ["read_file", "write_file", "ls", "bash", "grep"]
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

    /// #4: a fenced write_file whose `content` is itself markdown with a code
    /// fence must not be truncated at the inner ```.
    #[test]
    fn fenced_call_with_inner_code_fence_in_content_is_not_truncated() {
        let text = "```json\n{\"name\": \"write_file\", \"arguments\": {\"path\": \"README.md\", \"content\": \"# Title\\n```rust\\nfn main() {}\\n```\\ndone\"}}\n```";
        let out = JsonBlockExtractor.extract(&raw(text), &known()).expect("claim");
        assert_eq!(out.calls.len(), 1);
        assert_eq!(out.calls[0].name, "write_file");
        let content = out.calls[0].arguments["content"].as_str().unwrap();
        assert!(content.contains("fn main()"), "content truncated: {content:?}");
        assert!(content.contains("done"), "content truncated: {content:?}");
    }

    /// #5: prose JSON that merely contains a `name` matching a tool — but no
    /// arguments key — must NOT be executed.
    #[test]
    fn prose_json_without_args_key_is_not_a_call() {
        // A config-dump / explanation the model might write in its answer.
        let text = "Here is the manifest:\n```json\n{\"name\": \"grep\", \"version\": \"1.2\", \"description\": \"fast search\"}\n```";
        assert!(
            JsonBlockExtractor.extract(&raw(text), &known()).is_none(),
            "prose JSON with a tool-like name but no args must not be claimed"
        );
    }

    /// #5 control: a real call (with an args key) is still claimed.
    #[test]
    fn real_call_with_args_key_is_still_claimed() {
        let text = "```json\n{\"name\": \"ls\", \"arguments\": {\"path\": \".\"}}\n```";
        let out = JsonBlockExtractor.extract(&raw(text), &known()).expect("claim");
        assert_eq!(out.calls[0].name, "ls");
        assert_eq!(out.calls[0].arguments, json!({"path": "."}));
    }
}
