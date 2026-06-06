//! Streaming tool-call assembly.
//!
//! Accumulates `ToolCallDelta` fragments into `RawToolCall`s, hardened
//! against real server quirks (docs/research/openai-compat.md):
//!
//! - Standard servers: calls keyed by `index`; `id`/`name` arrive on the
//!   first fragment, `arguments` accumulate across fragments.
//! - Ollama #15457: EVERY call arrives with `index: 0` — a delta carrying a
//!   new `id` OR a new `function.name` at an already-seen index STARTS A NEW
//!   CALL instead of appending.
//! - Missing `id`: synthesize `call_{n}` (stable per call; the counter lives
//!   for the assembler's lifetime — one per turn — so synthesized ids never
//!   collide within a transcript window that matters).
//! - `arguments` may arrive as a complete JSON object instead of string
//!   fragments (llama.cpp #20198) — the provider already stringifies; the
//!   assembler just appends.
//! - Out-of-order/echoed `name` fragments: a repeated identical `name` on a
//!   later delta for the same call is NOT a new call.
//!
//! `take()` drains assembled calls in arrival order and resets the per-hop
//! index mapping (each model hop streams its own index space).

use std::collections::HashMap;

use crate::extract::RawToolCall;
use crate::provider::ToolCallDelta;

/// One call being accumulated from stream fragments.
#[derive(Debug)]
struct Partial {
    /// Server-assigned id, possibly adopted late (id-only delta on a call
    /// that started without one).
    id: Option<String>,
    /// Synthesized fallback id, allocated at creation when the first
    /// fragment carried no id.
    synth: Option<String>,
    name: String,
    arguments: String,
}

#[derive(Debug, Default)]
pub struct ToolCallAssembler {
    /// Calls in arrival order (drained by `take`).
    calls: Vec<Partial>,
    /// Wire `index` -> position in `calls` currently accumulating for it.
    by_index: HashMap<u32, usize>,
    /// Counter behind synthesized `call_{n}` ids; never reset so ids stay
    /// unique across hops within one assembler lifetime.
    synthesized: u64,
}

impl ToolCallAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, delta: ToolCallDelta) {
        let ToolCallDelta { index, id, name, arguments_fragment } = delta;
        let pos = match self.by_index.get(&index).copied() {
            None => self.start_call(index, id, name),
            Some(pos) => {
                let (new_id, new_name) = {
                    let cur = &self.calls[pos];
                    // Ollama #15457: a different id at a repeated index is a
                    // new call. An id arriving on a call that started without
                    // one is only a new call when it brings a name too (the
                    // OpenAI shape puts id+name on each call's first
                    // fragment); a bare late id is adopted instead.
                    let new_id = match (&id, &cur.id) {
                        (Some(i), Some(c)) => i != c,
                        (Some(_), None) => name.is_some(),
                        _ => false,
                    };
                    // A different function name restarts too; an identical
                    // echoed name does not.
                    let new_name =
                        matches!(&name, Some(n) if !cur.name.is_empty() && *n != cur.name);
                    (new_id, new_name)
                };
                if new_id || new_name {
                    self.start_call(index, id, name)
                } else {
                    let cur = &mut self.calls[pos];
                    if let Some(i) = id
                        && cur.id.is_none()
                    {
                        cur.id = Some(i);
                    }
                    if let Some(n) = name
                        && cur.name.is_empty()
                    {
                        cur.name = n;
                    }
                    pos
                }
            }
        };
        self.calls[pos].arguments.push_str(&arguments_fragment);
    }

    pub fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }

    /// Drain assembled calls in arrival order. The index map resets (the
    /// next hop's stream has a fresh index space); the synthesized-id
    /// counter does not.
    pub fn take(&mut self) -> Vec<RawToolCall> {
        self.by_index.clear();
        self.calls
            .drain(..)
            .map(|p| RawToolCall { id: p.id.or(p.synth), name: p.name, arguments: p.arguments })
            .collect()
    }

    fn start_call(&mut self, index: u32, id: Option<String>, name: Option<String>) -> usize {
        let synth = if id.is_none() {
            let s = format!("call_{}", self.synthesized);
            self.synthesized += 1;
            Some(s)
        } else {
            None
        };
        self.calls.push(Partial {
            id,
            synth,
            name: name.unwrap_or_default(),
            arguments: String::new(),
        });
        let pos = self.calls.len() - 1;
        self.by_index.insert(index, pos);
        pos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(index: u32, id: Option<&str>, name: Option<&str>, args: &str) -> ToolCallDelta {
        ToolCallDelta {
            index,
            id: id.map(str::to_string),
            name: name.map(str::to_string),
            arguments_fragment: args.to_string(),
        }
    }

    #[test]
    fn standard_indexed_accumulation() {
        let mut a = ToolCallAssembler::new();
        a.feed(d(0, Some("call_a"), Some("read_file"), "{\"pa"));
        a.feed(d(0, None, None, "th\":\"x\"}"));
        a.feed(d(1, Some("call_b"), Some("ls"), "{}"));
        let calls = a.take();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].id.as_deref(), Some("call_a"));
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].arguments, "{\"path\":\"x\"}");
        assert_eq!(calls[1].id.as_deref(), Some("call_b"));
        assert_eq!(calls[1].name, "ls");
    }

    #[test]
    fn ollama_all_index_zero_new_ids_start_new_calls() {
        // Ollama #15457: multiple calls, every delta at index 0.
        let mut a = ToolCallAssembler::new();
        a.feed(d(0, Some("a"), Some("echo"), "{\"text\":\"1\"}"));
        a.feed(d(0, Some("b"), Some("echo"), "{\"text\":\"2\"}"));
        let calls = a.take();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].arguments, "{\"text\":\"1\"}");
        assert_eq!(calls[1].arguments, "{\"text\":\"2\"}");
    }

    #[test]
    fn new_function_name_at_same_index_starts_new_call() {
        let mut a = ToolCallAssembler::new();
        a.feed(d(0, None, Some("ls"), "{}"));
        a.feed(d(0, None, Some("read_file"), "{\"path\":\"x\"}"));
        let calls = a.take();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "ls");
        assert_eq!(calls[1].name, "read_file");
    }

    #[test]
    fn missing_ids_are_synthesized_stably() {
        let mut a = ToolCallAssembler::new();
        a.feed(d(0, None, Some("ls"), "{"));
        a.feed(d(0, None, None, "}"));
        a.feed(d(1, None, Some("echo"), "{}"));
        let calls = a.take();
        assert_eq!(calls[0].id.as_deref(), Some("call_0"));
        assert_eq!(calls[0].arguments, "{}");
        assert_eq!(calls[1].id.as_deref(), Some("call_1"));
        // The counter survives take(): no collisions on the next hop.
        a.feed(d(0, None, Some("ls"), "{}"));
        assert_eq!(a.take()[0].id.as_deref(), Some("call_2"));
    }

    #[test]
    fn repeated_identical_name_is_not_a_new_call() {
        // Some servers echo the function name on every fragment.
        let mut a = ToolCallAssembler::new();
        a.feed(d(0, None, Some("echo"), "{\"text\":"));
        a.feed(d(0, None, Some("echo"), "\"hi\"}"));
        let calls = a.take();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].arguments, "{\"text\":\"hi\"}");
    }

    #[test]
    fn bare_late_id_is_adopted_not_split() {
        let mut a = ToolCallAssembler::new();
        a.feed(d(0, None, Some("echo"), "{\"text\":"));
        a.feed(d(0, Some("call_x"), None, "\"hi\"}"));
        let calls = a.take();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id.as_deref(), Some("call_x"));
        assert_eq!(calls[0].arguments, "{\"text\":\"hi\"}");
    }

    #[test]
    fn take_resets_index_space() {
        let mut a = ToolCallAssembler::new();
        a.feed(d(0, Some("a"), Some("ls"), "{}"));
        assert_eq!(a.take().len(), 1);
        assert!(a.is_empty());
        // Same wire index next hop is a different call.
        a.feed(d(0, Some("b"), Some("echo"), "{}"));
        let calls = a.take();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id.as_deref(), Some("b"));
    }
}
