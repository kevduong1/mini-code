//! Context fitting for tiny windows. A plain struct, not a trait
//! (anti-indirection ledger): elide the oldest large tool outputs until the
//! estimated conversation fits `context_window - reserve`.

use crate::agent::transcript::Transcript;
use crate::config::ModelProfile;
use crate::types::Message;

#[derive(Debug, Clone)]
pub struct ContextPolicy {
    /// Tokens to keep free for the system prompt + the model's reply.
    pub reserve_tokens: u32,
    /// Never elide anything in the last N messages.
    pub protect_last_messages: usize,
    /// Don't bother eliding tool outputs smaller than this (chars).
    pub min_elide_chars: usize,
}

impl Default for ContextPolicy {
    fn default() -> Self {
        Self {
            reserve_tokens: 2048,
            protect_last_messages: 6,
            min_elide_chars: 200,
        }
    }
}

pub const ELIDED_MARKER: &str = "[old output elided to save context]";

impl ContextPolicy {
    /// Shrink the transcript in place until it fits the profile's window.
    /// Returns the number of messages elided.
    pub fn fit(&self, transcript: &mut Transcript, profile: &ModelProfile) -> usize {
        let budget = profile.context_window.saturating_sub(self.reserve_tokens);
        let mut elided = 0;
        while transcript.estimate_tokens() > budget {
            let len = transcript.len();
            let protect_from = len.saturating_sub(self.protect_last_messages);
            let target = transcript
                .messages_mut()
                .iter_mut()
                .take(protect_from)
                .find(|m| match m {
                    Message::Tool { content, .. } => {
                        content.len() >= self.min_elide_chars && content != ELIDED_MARKER
                    }
                    _ => false,
                });
            match target {
                Some(Message::Tool { content, .. }) => {
                    *content = ELIDED_MARKER.to_string();
                    elided += 1;
                }
                _ => break, // nothing left to elide; send as-is
            }
        }
        elided
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Message;

    fn profile(window: u32) -> ModelProfile {
        serde_json::from_value(serde_json::json!({
            "base_url": "http://localhost/v1",
            "model": "test",
            "context_window": window,
        }))
        .unwrap()
    }

    #[test]
    fn elides_oldest_large_tool_output_first() {
        let mut t = Transcript::new();
        t.push(Message::User { content: "task".into() });
        t.push(Message::Tool { tool_call_id: "c1".into(), content: "x".repeat(4000) });
        t.push(Message::Tool { tool_call_id: "c2".into(), content: "y".repeat(4000) });
        // Window 2500 tokens, reserve 2048 -> budget ~452 tokens (~1800 chars).
        let policy = ContextPolicy { protect_last_messages: 1, ..Default::default() };
        let elided = policy.fit(&mut t, &profile(2500));
        assert!(elided >= 1);
        match &t.messages()[1] {
            Message::Tool { content, .. } => assert_eq!(content, ELIDED_MARKER),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn fits_within_budget_without_eliding() {
        let mut t = Transcript::new();
        t.push(Message::User { content: "task".into() });
        let policy = ContextPolicy::default();
        assert_eq!(policy.fit(&mut t, &profile(8192)), 0);
    }
}
