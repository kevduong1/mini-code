//! Pythonic function-call extractor (`tool_name(key="value", ...)`).
//!
//! Some small models — especially when tools are advertised in the prompt as
//! `name(param, param)` signatures rather than via native tool-calling — emit
//! calls as Python keyword-argument syntax: `edit_file(path="a.rs", old="x",
//! new="y")`. None of the JSON/XML extractors parse that, so the call is
//! silently dropped and the model spirals. This link recovers it.
//!
//! NOT in the default chain: a coding agent's prose can legitimately contain
//! `read_file(path="x")` as example code, and executing that would be a
//! regression. Enable it per profile (`extractors = [..., "pythonic"]`) only
//! for models that actually emit this format.
//!
//! Behavior (contract) — claims the output iff it finds at least one
//! `KNOWN_TOOL(kwargs)` where the name is a registered tool and `kwargs` is a
//! non-empty list of `key=value` pairs (only consulted when earlier links
//! didn't claim):
//! - the name must be a whole identifier (not a substring of a longer one) and
//!   followed by `(`, optional whitespace allowed;
//! - the `(...)` span is matched string-aware (`'` and `"`, escapes, nested
//!   brackets) so commas/parens inside string values don't terminate it early;
//!   an unbalanced `(` is rejected outright (we don't repair truncated calls);
//! - args are `key=value`, comma-separated; each `key` must be an identifier;
//!   `True`/`False`/`None` map to JSON `true`/`false`/`null`, everything else
//!   is handed to [`repair_json`] (single quotes, etc.) as a JSON object;
//! - a bare positional arg (no `=`) or empty `()` is a miss — too ambiguous to
//!   execute safely; the model simply retries;
//! - calls nested inside another matched call's span (a tool name appearing in
//!   an argument string) are dropped;
//! - `cleaned_text` is the text with the matched call(s) removed, trimmed.

use std::ops::Range;

use super::xml_tag::remove_spans;
use crate::extract::{Extracted, RawAssistantOutput, ToolCallExtractor, repair_json};
use crate::tool::ToolSpec;
use crate::types::ToolCall;

pub struct PythonicExtractor;

impl ToolCallExtractor for PythonicExtractor {
    fn name(&self) -> &'static str {
        "pythonic"
    }

    fn extract(&self, raw: &RawAssistantOutput, known_tools: &[ToolSpec]) -> Option<Extracted> {
        let text = raw.text.as_str();
        let mut candidates: Vec<(Range<usize>, String, serde_json::Value)> = Vec::new();

        // Only known tool names are ever matched (anti-hallucination is
        // structural here: we never search for an unregistered name).
        for spec in known_tools {
            let name = spec.name.as_str();
            let mut from = 0;
            while let Some(rel) = text[from..].find(name) {
                let at = from + rel;
                from = at + name.len();
                // Whole-identifier boundary before the name (so `read` doesn't
                // match inside `read_file`, and `ls` not inside `tools`).
                if at > 0 {
                    let prev = text[..at].chars().next_back().unwrap();
                    if prev.is_alphanumeric() || prev == '_' {
                        continue;
                    }
                }
                // Optional whitespace, then `(`.
                let after = &text[from..];
                let ws = after.len() - after.trim_start().len();
                if !after[ws..].starts_with('(') {
                    continue;
                }
                let open = from + ws;
                let Some(close) = matching_paren(text, open) else { continue };
                let Some(args) = parse_kwargs(&text[open + 1..close]) else { continue };
                candidates.push((at..close + 1, name.to_string(), args));
            }
        }

        if candidates.is_empty() {
            return None;
        }
        candidates.sort_by_key(|(span, ..)| span.start);

        // Drop calls nested in (or overlapping) an earlier-starting call — e.g.
        // a tool name that appears inside another call's argument string.
        let mut calls = Vec::new();
        let mut spans: Vec<Range<usize>> = Vec::new();
        let mut last_end = 0;
        for (span, name, args) in candidates {
            if span.start < last_end {
                continue;
            }
            last_end = span.end;
            calls.push(ToolCall { id: format!("call_{}", calls.len()), name, arguments: args });
            spans.push(span);
        }

        Some(Extracted { calls, cleaned_text: remove_spans(text, &spans) })
    }
}

/// Byte index of the `)` that closes the `(` at `open`, string-aware over `'`
/// and `"` (Python allows both) with nested `()[]{}`. `None` if unbalanced —
/// unlike JSON we do not repair a truncated call.
fn matching_paren(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut delim = b'"';
    let mut escape = false;
    for (i, &b) in bytes.iter().enumerate().skip(open) {
        if in_str {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == delim {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => {
                in_str = true;
                delim = b;
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Parse `key=value, key=value` into a JSON object. Returns `None` on an empty
/// arg list, a positional (no `=`) arg, or args that don't form an object.
fn parse_kwargs(inner: &str) -> Option<serde_json::Value> {
    let mut obj = String::from("{");
    let mut n = 0;
    for part in split_top_level(inner) {
        let p = part.trim();
        if p.is_empty() {
            continue; // trailing/empty comma slot
        }
        let (key, val) = split_kwarg(p)?;
        if n > 0 {
            obj.push(',');
        }
        obj.push('"');
        obj.push_str(key);
        obj.push_str("\":");
        obj.push_str(map_py_literal(val));
        n += 1;
    }
    if n == 0 {
        return None;
    }
    obj.push('}');
    match repair_json(&obj) {
        Ok(v) if v.is_object() => Some(v),
        _ => None,
    }
}

/// Split on top-level commas, string- and bracket-aware.
fn split_top_level(inner: &str) -> Vec<&str> {
    let bytes = inner.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut depth = 0i32;
    let mut in_str = false;
    let mut delim = b'"';
    let mut escape = false;
    for (i, &b) in bytes.iter().enumerate() {
        if in_str {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == delim {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => {
                in_str = true;
                delim = b;
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                parts.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&inner[start..]);
    parts
}

/// Split a trimmed `key=value` part: a leading identifier, then a single `=`
/// (not `==`), then a non-empty value. `None` for positional args / expressions.
fn split_kwarg(p: &str) -> Option<(&str, &str)> {
    let bytes = p.as_bytes();
    if !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') {
        return None;
    }
    let mut i = 1;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    let key = &p[..i];
    let rest = p[i..].trim_start().strip_prefix('=')?;
    if rest.starts_with('=') {
        return None; // `==`, a comparison — not a kwarg
    }
    let val = rest.trim();
    if val.is_empty() {
        return None;
    }
    Some((key, val))
}

/// Map a Python literal token to its JSON form. Only the three Python keyword
/// constants differ; strings/numbers/lists/dicts are left for `repair_json`.
fn map_py_literal(val: &str) -> &str {
    match val {
        "True" => "true",
        "False" => "false",
        "None" => "null",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn known() -> Vec<ToolSpec> {
        ["read_file", "edit_file", "ls", "bash"]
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
    fn double_quoted_kwargs() {
        let r = raw("read_file(path=\"src/main.rs\")");
        let out = PythonicExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls.len(), 1);
        assert_eq!(out.calls[0].name, "read_file");
        assert_eq!(out.calls[0].arguments, json!({"path": "src/main.rs"}));
        assert_eq!(out.cleaned_text, "");
    }

    #[test]
    fn single_quoted_kwargs_with_prose() {
        let r = raw("Let me edit it.\nedit_file(path='a.rs', old='x', new='y')\nDone.");
        let out = PythonicExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls[0].name, "edit_file");
        assert_eq!(out.calls[0].arguments, json!({"path": "a.rs", "old": "x", "new": "y"}));
        assert!(out.cleaned_text.contains("Let me edit it."));
        assert!(out.cleaned_text.contains("Done."));
        assert!(!out.cleaned_text.contains("edit_file"));
    }

    #[test]
    fn commas_and_parens_inside_string_values_survive() {
        let r = raw("edit_file(path=\"a.rs\", old=\"foo(a, b)\", new=\"bar(c, d)\")");
        let out = PythonicExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls.len(), 1);
        assert_eq!(out.calls[0].arguments["old"], json!("foo(a, b)"));
        assert_eq!(out.calls[0].arguments["new"], json!("bar(c, d)"));
    }

    #[test]
    fn newlines_in_string_values() {
        let r = raw("edit_file(path=\"a.rs\", old=\"line1\\nline2\", new=\"l1\\nl2\\nl3\")");
        let out = PythonicExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls[0].arguments["old"], json!("line1\nline2"));
    }

    #[test]
    fn python_constants_mapped() {
        let r = raw("bash(cmd=\"ls\", quiet=True, fail=False, env=None)");
        let out = PythonicExtractor.extract(&r, &known()).unwrap();
        assert_eq!(
            out.calls[0].arguments,
            json!({"cmd": "ls", "quiet": true, "fail": false, "env": null})
        );
    }

    #[test]
    fn numbers_pass_through() {
        let r = raw("read_file(path=\"a.rs\", limit=200, offset=-5)");
        let out = PythonicExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls[0].arguments, json!({"path": "a.rs", "limit": 200, "offset": -5}));
    }

    #[test]
    fn trailing_comma_tolerated() {
        let r = raw("ls(path=\".\",)");
        let out = PythonicExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls[0].arguments, json!({"path": "."}));
    }

    #[test]
    fn empty_parens_is_not_a_call() {
        // No kwargs => too weak a signal; `ls()` could be incidental prose.
        assert!(PythonicExtractor.extract(&raw("Use ls() to list."), &known()).is_none());
    }

    #[test]
    fn positional_arg_is_not_a_call() {
        assert!(PythonicExtractor.extract(&raw("read_file(\"a.rs\")"), &known()).is_none());
    }

    #[test]
    fn unknown_name_is_ignored() {
        assert!(PythonicExtractor.extract(&raw("made_up(x=1)"), &known()).is_none());
    }

    #[test]
    fn tool_name_as_substring_is_not_matched() {
        // `read_file` contains `read`-like fragments; `ls` inside `tools`.
        assert!(PythonicExtractor.extract(&raw("the tools(x=1) are ready"), &known()).is_none());
    }

    #[test]
    fn tool_name_inside_argument_string_does_not_double_match() {
        // `ls(...)` appears inside edit_file's `new=` string; only one call.
        let r = raw("edit_file(path=\"a.rs\", old=\"x\", new=\"ls(path='.')\")");
        let out = PythonicExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls.len(), 1);
        assert_eq!(out.calls[0].name, "edit_file");
    }

    #[test]
    fn unbalanced_parens_rejected() {
        assert!(PythonicExtractor.extract(&raw("read_file(path=\"a.rs\""), &known()).is_none());
    }

    #[test]
    fn fenced_pythonic_call_is_caught() {
        // The exact shape that motivated this: a call inside a code fence.
        let r = raw("```python\nedit_file(path=\"a.rs\", old=\"x\", new=\"y\")\n```");
        let out = PythonicExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls.len(), 1);
        assert_eq!(out.calls[0].name, "edit_file");
    }

    #[test]
    fn multiple_distinct_calls_all_extracted() {
        let r = raw("read_file(path=\"a.rs\")\nedit_file(path=\"a.rs\", old=\"x\", new=\"y\")");
        let out = PythonicExtractor.extract(&r, &known()).unwrap();
        assert_eq!(out.calls.len(), 2);
        assert_eq!(out.calls[0].id, "call_0");
        assert_eq!(out.calls[1].id, "call_1");
    }

    #[test]
    fn plain_prose_returns_none() {
        assert!(PythonicExtractor.extract(&raw("All done; nothing to call."), &known()).is_none());
    }
}
