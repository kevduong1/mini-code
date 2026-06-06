//! Tool-call extraction: turning raw assistant output into validated calls.
//!
//! Native tool calls are just the first link of a chain — small models often
//! emit calls as text (`<tool_call>` tags, fenced JSON, bare objects). Each
//! extractor inspects the raw output and the first one to claim it wins; the
//! chain order is configured per model profile.

use crate::tool::ToolSpec;
use crate::types::{FinishReason, ToolCall};

/// Everything one model hop produced, before extraction.
#[derive(Debug, Clone, Default)]
pub struct RawAssistantOutput {
    /// Accumulated `Text` deltas (reasoning already stripped by the provider).
    pub text: String,
    /// Assembled native tool calls; arguments may still be malformed JSON.
    pub native_calls: Vec<RawToolCall>,
    pub finish_reason: Option<FinishReason>,
}

/// A native call as assembled from stream fragments.
#[derive(Debug, Clone, Default)]
pub struct RawToolCall {
    pub id: Option<String>,
    pub name: String,
    /// Raw accumulated arguments string (possibly broken JSON).
    pub arguments: String,
}

#[derive(Debug, Clone)]
pub struct Extracted {
    pub calls: Vec<ToolCall>,
    /// Assistant text with any extracted call markup removed.
    pub cleaned_text: String,
}

/// Sync on purpose: pure string work, no async tax.
pub trait ToolCallExtractor: Send + Sync {
    fn name(&self) -> &'static str;

    /// Return `Some` to claim this output (chain stops). `known_tools` is the
    /// anti-hallucination guard: never emit a call whose name isn't listed.
    fn extract(&self, raw: &RawAssistantOutput, known_tools: &[ToolSpec]) -> Option<Extracted>;
}

/// Best-effort repair of model-mangled JSON. Each pass is attempted only if
/// plain parsing fails; the result is a parsed `Value` or the original error.
///
/// Handles: surrounding prose/code fences, trailing commas, single-quoted
/// strings/keys, unquoted keys, unbalanced braces (appends closers), and
/// trailing garbage after the object.
pub fn repair_json(input: &str) -> Result<serde_json::Value, serde_json::Error> {
    let trimmed = input.trim();
    if let Ok(v) = serde_json::from_str(trimmed) {
        return Ok(v);
    }

    // Pull out the first {...} or [...] region (drops fences/prose around it).
    let candidate = extract_json_region(trimmed).unwrap_or_else(|| trimmed.to_string());
    if let Ok(v) = serde_json::from_str(&candidate) {
        return Ok(v);
    }

    let repaired = repair_tokens(&candidate);
    serde_json::from_str(&repaired)
}

/// From the first `{` or `[`, take the balanced region (string-aware).
/// If the input ends mid-object, return what we have (closers appended later).
fn extract_json_region(s: &str) -> Option<String> {
    let start = s.find(['{', '['])?;
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escape = false;
    for (i, &b) in bytes.iter().enumerate().skip(start) {
        if escape {
            escape = false;
            continue;
        }
        match b {
            b'\\' if in_str => escape = true,
            b'"' => in_str = !in_str,
            b'{' | b'[' if !in_str => depth += 1,
            b'}' | b']' if !in_str => {
                depth -= 1;
                if depth == 0 {
                    return Some(s[start..=i].to_string());
                }
            }
            _ => {}
        }
    }
    Some(s[start..].to_string())
}

/// Token-level repairs: single quotes -> double, unquoted keys, trailing
/// commas, missing closers.
fn repair_tokens(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    let mut chars = s.chars().peekable();
    let mut in_str = false;
    let mut str_delim = '"';
    let mut escape = false;
    let mut stack: Vec<char> = Vec::new();

    while let Some(c) = chars.next() {
        if in_str {
            if escape {
                escape = false;
                out.push(c);
                continue;
            }
            match c {
                '\\' => {
                    escape = true;
                    out.push(c);
                }
                _ if c == str_delim => {
                    in_str = false;
                    out.push('"');
                }
                '"' if str_delim == '\'' => {
                    // Double quote inside a single-quoted string: escape it.
                    out.push('\\');
                    out.push('"');
                }
                _ => out.push(c),
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                in_str = true;
                str_delim = c;
                out.push('"');
            }
            '{' | '[' => {
                stack.push(if c == '{' { '}' } else { ']' });
                out.push(c);
            }
            '}' | ']' => {
                stack.pop();
                // Drop a trailing comma before the closer.
                while out.ends_with([' ', '\n', '\t', '\r']) {
                    out.pop();
                }
                if out.ends_with(',') {
                    out.pop();
                }
                out.push(c);
            }
            c if c.is_alphabetic() || c == '_' => {
                // Possible unquoted key or bare word (true/false/null pass through).
                let mut word = String::from(c);
                while let Some(&n) = chars.peek() {
                    if n.is_alphanumeric() || n == '_' {
                        word.push(n);
                        chars.next();
                    } else {
                        break;
                    }
                }
                let mut rest = chars.clone();
                let next_meaningful = loop {
                    match rest.next() {
                        Some(w) if w.is_whitespace() => continue,
                        other => break other,
                    }
                };
                let is_key = next_meaningful == Some(':');
                if is_key && !matches!(word.as_str(), "true" | "false" | "null") {
                    out.push('"');
                    out.push_str(&word);
                    out.push('"');
                } else {
                    out.push_str(&word);
                }
            }
            _ => out.push(c),
        }
    }
    if in_str {
        out.push('"');
    }
    while let Some(closer) = stack.pop() {
        // Drop a trailing comma before synthetic closers too.
        while out.ends_with([' ', '\n', '\t', '\r']) {
            out.pop();
        }
        if out.ends_with(',') {
            out.pop();
        }
        out.push(closer);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_clean_json() {
        assert_eq!(repair_json(r#"{"a": 1}"#).unwrap(), json!({"a": 1}));
    }

    #[test]
    fn strips_code_fences_and_prose() {
        let input = "Here you go:\n```json\n{\"path\": \"src/main.rs\"}\n```\nDone!";
        assert_eq!(repair_json(input).unwrap(), json!({"path": "src/main.rs"}));
    }

    #[test]
    fn repairs_single_quotes_and_trailing_comma() {
        let input = "{'path': 'a.rs', 'limit': 5,}";
        assert_eq!(repair_json(input).unwrap(), json!({"path": "a.rs", "limit": 5}));
    }

    #[test]
    fn repairs_unquoted_keys() {
        let input = r#"{path: "a.rs", limit: 5}"#;
        assert_eq!(repair_json(input).unwrap(), json!({"path": "a.rs", "limit": 5}));
    }

    #[test]
    fn closes_truncated_object() {
        let input = r#"{"path": "a.rs", "content": "fn main() {}""#;
        assert_eq!(
            repair_json(input).unwrap(),
            json!({"path": "a.rs", "content": "fn main() {}"})
        );
    }

    #[test]
    fn keeps_bools_and_null_bare() {
        let input = "{enabled: true, parent: null,}";
        assert_eq!(repair_json(input).unwrap(), json!({"enabled": true, "parent": null}));
    }

    #[test]
    fn nested_braces_in_strings_survive() {
        let input = r#"{"old": "if x { y }", "new": "if x { z }"}"#;
        assert_eq!(
            repair_json(input).unwrap(),
            json!({"old": "if x { y }", "new": "if x { z }"})
        );
    }
}
