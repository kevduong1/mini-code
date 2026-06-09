//! Compaction: replace older transcript messages with a model-written
//! summary. Plain functions (anti-indirection ledger). The auto-trigger
//! lives in the hop loop, but the summary request itself goes straight
//! through `Provider::complete` — compaction can never recurse into itself.

use std::sync::Arc;

use futures::StreamExt;
use tokio_util::sync::CancellationToken;

use crate::agent::context::ContextPolicy;
use crate::agent::transcript::Transcript;
use crate::config::ModelProfile;
use crate::provider::{CompletionRequest, Provider, ProviderError, StreamDelta};
use crate::types::Message;

/// Short and structured: small models summarize better with a fixed shape.
pub(crate) const SUMMARY_PROMPT: &str = "Summarize this coding session. List briefly:\n\
1. The task the user asked for.\n\
2. Decisions made.\n\
3. Files read or changed (paths).\n\
4. Current state and the next step.\n\
Use short bullet points. Do not call tools.";

/// First line of the summary message injected into the transcript.
pub const SUMMARY_HEADER: &str = "[Conversation summary]";

/// Index where the transcript is cut: `messages[..cut]` are summarized,
/// `messages[cut..]` survive verbatim. Starts `protect_last` from the end,
/// then walks back past `Tool` results so a result is never orphaned from
/// the assistant message carrying its call (execution is sequential, so the
/// walk always lands on that assistant message or earlier). `None` when
/// there is nothing worth compacting.
pub(crate) fn cut_index(messages: &[Message], protect_last: usize) -> Option<usize> {
    let mut cut = messages.len().saturating_sub(protect_last);
    while cut > 0 && cut < messages.len() && matches!(messages[cut], Message::Tool { .. }) {
        cut -= 1;
    }
    if cut < 2 { None } else { Some(cut) }
}

/// One-shot summary of `head` through the provider. No tools are advertised
/// and the reply is capped at `policy.summary_max_tokens`. The head is
/// `fit()` first so the summary request itself stays inside the window.
pub(crate) async fn summarize(
    provider: &Arc<dyn Provider>,
    profile: &ModelProfile,
    policy: &ContextPolicy,
    head: &[Message],
    cancel: &CancellationToken,
) -> Result<String, ProviderError> {
    let mut fitted = Transcript::new();
    for m in head {
        fitted.push(m.clone());
    }
    policy.fit(&mut fitted, profile);
    let mut messages = std::mem::take(fitted.messages_mut());
    messages.push(Message::User { content: "Summarize the conversation above.".to_string() });

    let mut req_profile = profile.clone();
    req_profile.max_tokens = Some(match req_profile.max_tokens {
        Some(m) => m.min(policy.summary_max_tokens),
        None => policy.summary_max_tokens,
    });
    let req = CompletionRequest {
        system: SUMMARY_PROMPT.to_string(),
        messages,
        tools: Vec::new(),
        profile: req_profile,
    };

    let mut stream = provider.complete(req, cancel.child_token()).await?;
    let mut acc = String::new();
    loop {
        let item = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
            item = stream.next() => item,
        };
        match item {
            None | Some(Ok(StreamDelta::Done { .. })) => break,
            Some(Ok(StreamDelta::Text(t))) => acc.push_str(&t),
            // Reasoning / stray tool deltas / usage chunks: not summary text.
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(e),
        }
    }
    let acc = acc.trim();
    if acc.is_empty() {
        return Err(ProviderError::Decode("summary came back empty".to_string()));
    }
    Ok(acc.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn user(s: &str) -> Message {
        Message::User { content: s.into() }
    }
    fn assistant_with_call(id: &str) -> Message {
        Message::Assistant {
            content: String::new(),
            tool_calls: vec![crate::types::ToolCall {
                id: id.into(),
                name: "ls".into(),
                arguments: json!({}),
            }],
        }
    }
    fn tool(id: &str) -> Message {
        Message::Tool { tool_call_id: id.into(), content: "out".into() }
    }

    #[test]
    fn cut_never_lands_on_a_tool_result() {
        // [user, assistant(call), tool, tool, user, assistant] protect 3
        // -> raw cut = 3 (a Tool) -> walks back to the assistant at 1...
        let messages = vec![
            user("task"),
            assistant_with_call("c1"),
            tool("c1"),
            tool("c1b"),
            user("next"),
            Message::Assistant { content: "done".into(), tool_calls: vec![] },
        ];
        let cut = cut_index(&messages, 3);
        // raw cut 3 is Tool, 2 is Tool, 1 is Assistant -> cut=1 -> < 2 -> None
        assert_eq!(cut, None);
    }

    #[test]
    fn cut_keeps_protected_tail() {
        let messages = vec![
            user("task"),
            Message::Assistant { content: "a1".into(), tool_calls: vec![] },
            user("more"),
            Message::Assistant { content: "a2".into(), tool_calls: vec![] },
            user("again"),
            Message::Assistant { content: "a3".into(), tool_calls: vec![] },
        ];
        assert_eq!(cut_index(&messages, 2), Some(4));
    }

    #[test]
    fn tiny_transcripts_are_not_compacted() {
        assert_eq!(cut_index(&[], 6), None);
        assert_eq!(cut_index(&[user("hi")], 0), None);
        let two = vec![user("hi"), Message::Assistant { content: "yo".into(), tool_calls: vec![] }];
        assert_eq!(cut_index(&two, 0), Some(2));
        assert_eq!(cut_index(&two, 2), None);
    }

    #[test]
    fn cut_after_complete_tool_pair_is_kept() {
        // Cutting right after a completed assistant+tool pair is fine.
        let messages = vec![
            user("task"),
            assistant_with_call("c1"),
            tool("c1"),
            user("next"),
            Message::Assistant { content: "done".into(), tool_calls: vec![] },
        ];
        // raw cut = 3 (user "next"): not a Tool, stays.
        assert_eq!(cut_index(&messages, 2), Some(3));
    }
}
