//! Protocol JSON snapshot tests. These shapes are the contract a future
//! embedding frontend codes against — they may gain fields/variants but an
//! existing assertion changing is a BREAKING change. Don't "fix" a failing
//! test here by editing the expectation; fix the code (or bump the protocol
//! version deliberately).

use mini_core::protocol::*;
use mini_core::tool::ToolEffect;
use mini_core::types::{TokenUsage, ToolCall};
use serde_json::json;

fn shape(ev: AgentEvent) -> serde_json::Value {
    serde_json::to_value(SessionEvent { seq: 7, event: ev }).unwrap()
}

#[test]
fn session_ready_shape() {
    assert_eq!(
        shape(AgentEvent::SessionReady {
            model: "qwen2.5-coder:7b".into(),
            mode: "build".into(),
            cwd: "/work".into(),
        }),
        json!({"seq": 7, "type": "session_ready", "model": "qwen2.5-coder:7b",
               "mode": "build", "cwd": "/work"})
    );
}

#[test]
fn assistant_delta_shape() {
    assert_eq!(
        shape(AgentEvent::AssistantDelta { turn: TurnId(3), text: "hi".into() }),
        json!({"seq": 7, "type": "assistant_delta", "turn": 3, "text": "hi"})
    );
}

#[test]
fn tool_call_pending_shape() {
    assert_eq!(
        shape(AgentEvent::ToolCallPending {
            turn: TurnId(1),
            call: ToolCall {
                id: "call_0".into(),
                name: "read_file".into(),
                arguments: json!({"path": "src/main.rs"}),
            },
            effect: ToolEffect::ReadOnly,
            via: "native".into(),
        }),
        json!({"seq": 7, "type": "tool_call_pending", "turn": 1,
               "call": {"id": "call_0", "name": "read_file",
                        "arguments": {"path": "src/main.rs"}},
               "effect": "read_only", "via": "native"})
    );
}

#[test]
fn approval_roundtrip_shapes() {
    assert_eq!(
        shape(AgentEvent::ApprovalResolved {
            id: ApprovalId(2),
            decision: ApprovalDecision::DenyWithMessage("use rg instead".into()),
        }),
        json!({"seq": 7, "type": "approval_resolved", "id": 2,
               "decision": {"deny_with_message": "use rg instead"}})
    );
    let cmd: AgentCommand = serde_json::from_value(json!({
        "type": "approve", "id": 2, "decision": "approve_session"
    }))
    .unwrap();
    assert!(matches!(
        cmd,
        AgentCommand::Approve { id: ApprovalId(2), decision: ApprovalDecision::ApproveSession }
    ));
}

#[test]
fn subagent_nesting_shape() {
    assert_eq!(
        shape(AgentEvent::SubagentEvent {
            agent: AgentId("sub-1".into()),
            event: Box::new(AgentEvent::AssistantDelta { turn: TurnId(0), text: "x".into() }),
        }),
        json!({"seq": 7, "type": "subagent_event", "agent": "sub-1",
               "event": {"type": "assistant_delta", "turn": 0, "text": "x"}})
    );
}

#[test]
fn turn_finished_and_usage_shapes() {
    assert_eq!(
        shape(AgentEvent::TurnFinished { turn: TurnId(4), reason: TurnEndReason::Completed }),
        json!({"seq": 7, "type": "turn_finished", "turn": 4, "reason": "completed"})
    );
    assert_eq!(
        shape(AgentEvent::Usage {
            turn: TurnId(4),
            usage: TokenUsage { prompt_tokens: 100, completion_tokens: 20 },
            estimated: true,
        }),
        json!({"seq": 7, "type": "usage", "turn": 4,
               "usage": {"prompt_tokens": 100, "completion_tokens": 20}, "estimated": true})
    );
}

#[test]
fn user_command_deserializes_from_frontend_json() {
    let cmd: AgentCommand =
        serde_json::from_str(r#"{"type": "user_message", "text": "fix the bug"}"#).unwrap();
    assert!(matches!(cmd, AgentCommand::UserMessage { text } if text == "fix the bug"));
}

#[test]
fn session_cleared_and_compacted_shapes() {
    assert_eq!(shape(AgentEvent::SessionCleared), json!({"seq": 7, "type": "session_cleared"}));
    assert_eq!(
        shape(AgentEvent::Compacted { tokens_before: 9000, tokens_after: 1200 }),
        json!({"seq": 7, "type": "compacted", "tokens_before": 9000, "tokens_after": 1200})
    );
    let cmd: AgentCommand = serde_json::from_str(r#"{"type": "new_session"}"#).unwrap();
    assert!(matches!(cmd, AgentCommand::NewSession));
    let cmd: AgentCommand = serde_json::from_str(r#"{"type": "compact"}"#).unwrap();
    assert!(matches!(cmd, AgentCommand::Compact));
}

#[test]
fn resume_session_command_and_session_resumed_shapes() {
    let cmd: AgentCommand =
        serde_json::from_str(r#"{"type": "resume_session", "id": "20260609-120000-abcd"}"#)
            .unwrap();
    assert!(matches!(cmd, AgentCommand::ResumeSession { id } if id == "20260609-120000-abcd"));
    assert_eq!(
        shape(AgentEvent::SessionResumed {
            id: "20260609-120000-abcd".into(),
            transcript: vec![TranscriptCell::User { text: "hello".into() }],
            usage_total: TokenUsage { prompt_tokens: 100, completion_tokens: 20 },
        }),
        json!({"seq": 7, "type": "session_resumed", "id": "20260609-120000-abcd",
               "transcript": [{"kind": "user", "text": "hello"}],
               "usage_total": {"prompt_tokens": 100, "completion_tokens": 20}})
    );
}

#[test]
fn session_resumed_replaces_snapshot_transcript() {
    let mut snap = SessionSnapshot::default();
    snap.apply(1, &AgentEvent::UserMessage { turn: TurnId(1), text: "old".into() });
    snap.apply(2, &AgentEvent::Usage {
        turn: TurnId(1),
        usage: TokenUsage { prompt_tokens: 5, completion_tokens: 1 },
        estimated: false,
    });
    snap.apply(3, &AgentEvent::SessionResumed {
        id: "20260609-120000-abcd".into(),
        transcript: vec![
            TranscriptCell::User { text: "restored".into() },
            TranscriptCell::Assistant { text: "hi again".into(), done: true },
        ],
        usage_total: TokenUsage { prompt_tokens: 42, completion_tokens: 7 },
    });
    assert_eq!(snap.seq, 3); // live seq kept, not the saved one
    // Restored cells + the resumed notice; the old transcript is gone.
    assert_eq!(snap.transcript.len(), 3);
    assert!(matches!(&snap.transcript[0], TranscriptCell::User { text } if text == "restored"));
    assert!(matches!(
        &snap.transcript[2],
        TranscriptCell::Notice { text } if text == "session 20260609-120000-abcd resumed"
    ));
    assert_eq!(snap.usage_total, TokenUsage { prompt_tokens: 42, completion_tokens: 7 });
    assert!(!snap.turn_active);
    assert!(snap.pending.is_none());
}

#[test]
fn session_cleared_resets_snapshot_state() {
    let mut snap = SessionSnapshot::default();
    let events = [
        AgentEvent::SessionReady { model: "m".into(), mode: "build".into(), cwd: "/w".into() },
        AgentEvent::TurnStarted { turn: TurnId(1) },
        AgentEvent::UserMessage { turn: TurnId(1), text: "hello".into() },
        AgentEvent::AssistantMessage { turn: TurnId(1), text: "hi".into() },
        AgentEvent::Usage {
            turn: TurnId(1),
            usage: TokenUsage { prompt_tokens: 50, completion_tokens: 5 },
            estimated: false,
        },
        AgentEvent::TurnFinished { turn: TurnId(1), reason: TurnEndReason::Completed },
        AgentEvent::SessionCleared,
    ];
    for (i, ev) in events.iter().enumerate() {
        snap.apply(i as u64 + 1, ev);
    }
    // Exactly one Notice cell remains; usage and pending are reset.
    assert_eq!(snap.transcript.len(), 1);
    assert!(matches!(&snap.transcript[0], TranscriptCell::Notice { text } if text == "session cleared"));
    assert_eq!(snap.usage_total, TokenUsage::default());
    assert!(snap.pending.is_none());
    assert!(!snap.turn_active);
    // Model/mode/cwd survive: the session identity is unchanged.
    assert_eq!(snap.model, "m");
}

#[test]
fn compacted_appends_notice_keeping_history() {
    let mut snap = SessionSnapshot::default();
    snap.apply(1, &AgentEvent::UserMessage { turn: TurnId(1), text: "hello".into() });
    snap.apply(2, &AgentEvent::Compacted { tokens_before: 9000, tokens_after: 1200 });
    assert_eq!(snap.transcript.len(), 2);
    assert!(matches!(&snap.transcript[0], TranscriptCell::User { .. }));
    assert!(matches!(
        &snap.transcript[1],
        TranscriptCell::Notice { text } if text == "context compacted: ~9000 -> ~1200 tokens"
    ));
}

#[test]
fn snapshot_reducer_reproduces_stream() {
    // The reducer invariant: fold(events) == state, including mid-stream cells.
    let mut snap = SessionSnapshot::default();
    let events = [
        AgentEvent::SessionReady { model: "m".into(), mode: "build".into(), cwd: "/w".into() },
        AgentEvent::TurnStarted { turn: TurnId(1) },
        AgentEvent::UserMessage { turn: TurnId(1), text: "list files".into() },
        AgentEvent::AssistantDelta { turn: TurnId(1), text: "Sure, ".into() },
        AgentEvent::AssistantDelta { turn: TurnId(1), text: "listing.".into() },
        AgentEvent::AssistantMessage { turn: TurnId(1), text: "Sure, listing.".into() },
        AgentEvent::ToolCallPending {
            turn: TurnId(1),
            call: ToolCall { id: "c1".into(), name: "ls".into(), arguments: json!({}) },
            effect: ToolEffect::ReadOnly,
            via: "native".into(),
        },
        AgentEvent::ToolCallStarted { call_id: "c1".into() },
        AgentEvent::ToolCallFinished {
            call_id: "c1".into(),
            output: "a.rs\nb.rs".into(),
            is_error: false,
            truncated: false,
            duration_ms: 3,
        },
        AgentEvent::TurnFinished { turn: TurnId(1), reason: TurnEndReason::Completed },
    ];
    for (i, ev) in events.iter().enumerate() {
        snap.apply(i as u64 + 1, ev);
    }
    assert_eq!(snap.seq, 10);
    assert!(!snap.turn_active);
    assert_eq!(snap.transcript.len(), 3); // user, assistant, tool call
    match &snap.transcript[1] {
        TranscriptCell::Assistant { text, done } => {
            assert_eq!(text, "Sure, listing.");
            assert!(done);
        }
        other => panic!("unexpected cell {other:?}"),
    }
    match &snap.transcript[2] {
        TranscriptCell::ToolCall { output, done, is_error, .. } => {
            assert_eq!(output, "a.rs\nb.rs");
            assert!(done);
            assert!(!is_error);
        }
        other => panic!("unexpected cell {other:?}"),
    }
}
