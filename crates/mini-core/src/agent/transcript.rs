//! The model-facing conversation. Deliberately a thin wrapper over
//! `Vec<Message>` (anti-indirection ledger) with the helpers the loop and
//! modes need.

use crate::types::{Message, ToolCall};

#[derive(Debug, Default, Clone)]
pub struct Transcript {
    messages: Vec<Message>,
}

impl Transcript {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, msg: Message) {
        self.messages.push(msg);
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    pub fn messages_mut(&mut self) -> &mut Vec<Message> {
        &mut self.messages
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    /// Rough token estimate of the whole conversation (chars/4).
    pub fn estimate_tokens(&self) -> u32 {
        self.messages.iter().map(Message::estimate_tokens).sum()
    }

    /// Last finalized assistant text (what a plan mode inspects).
    pub fn last_assistant_text(&self) -> Option<&str> {
        self.messages.iter().rev().find_map(|m| match m {
            Message::Assistant { content, .. } => Some(content.as_str()),
            _ => None,
        })
    }

    /// Last user message (e.g. the original task, for handoffs).
    pub fn last_user_text(&self) -> Option<&str> {
        self.messages.iter().rev().find_map(|m| match m {
            Message::User { content } => Some(content.as_str()),
            _ => None,
        })
    }

    /// Tool calls in assistant messages that have no matching `Tool` result
    /// yet. The cancellation path MUST backfill these (synthetic
    /// "[cancelled by user]" results) so the transcript stays a valid
    /// OpenAI conversation and the next request never 400s.
    pub fn open_tool_calls(&self) -> Vec<ToolCall> {
        let mut open: Vec<ToolCall> = Vec::new();
        for msg in &self.messages {
            match msg {
                Message::Assistant { tool_calls, .. } => {
                    open.extend(tool_calls.iter().cloned());
                }
                Message::Tool { tool_call_id, .. } => {
                    open.retain(|c| c.id != *tool_call_id);
                }
                _ => {}
            }
        }
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn open_tool_calls_tracks_unanswered() {
        let mut t = Transcript::new();
        t.push(Message::User { content: "hi".into() });
        t.push(Message::Assistant {
            content: String::new(),
            tool_calls: vec![
                ToolCall { id: "call_1".into(), name: "ls".into(), arguments: json!({}) },
                ToolCall { id: "call_2".into(), name: "read_file".into(), arguments: json!({"path": "a"}) },
            ],
        });
        t.push(Message::Tool { tool_call_id: "call_1".into(), content: "ok".into() });
        let open = t.open_tool_calls();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].id, "call_2");
    }
}
