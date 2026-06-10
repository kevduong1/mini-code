//! Events emitted by an agent session. This is the contract every frontend
//! (the bundled TUI today, an embedding app tomorrow) consumes.
//!
//! Rules (enforced by snapshot tests):
//! - additive-only: variants/fields may be added, never removed or renamed
//! - `#[non_exhaustive]`: consumers must tolerate unknown variants
//! - snake_case `type` tags, serde-stable shapes

use serde::{Deserialize, Serialize};

use super::ids::{AgentId, ApprovalId, TurnId};
use crate::types::{TokenUsage, ToolCall};
use crate::tool::ToolEffect;

/// An [`AgentEvent`] stamped with a session-monotonic sequence number.
///
/// Consumers detect gaps (e.g. after `broadcast::error::RecvError::Lagged`)
/// by watching `seq`; on a gap, call `AgentHandle::snapshot()` and resume
/// from `SessionSnapshot::seq`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionEvent {
    pub seq: u64,
    #[serde(flatten)]
    pub event: AgentEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AgentEvent {
    /// First event of a session.
    SessionReady {
        model: String,
        mode: String,
        cwd: String,
    },
    TurnStarted {
        turn: TurnId,
    },
    /// Echo of the user message the runner picked up for this turn.
    /// Emitted when the turn actually starts (queued messages echo late),
    /// so folding events always reproduces the transcript.
    UserMessage {
        turn: TurnId,
        text: String,
    },
    /// Streaming assistant text. Append to the current assistant cell.
    AssistantDelta {
        turn: TurnId,
        text: String,
    },
    /// Streaming reasoning/`<think>` text. Render dimmed/collapsible.
    /// Never part of the transcript sent back to the model.
    ReasoningDelta {
        turn: TurnId,
        text: String,
    },
    /// Finalized assistant text for this hop, extractor-cleaned.
    /// Replaces the accumulated deltas of the current cell.
    AssistantMessage {
        turn: TurnId,
        text: String,
    },
    /// A tool call has been extracted and is about to be gated/executed.
    /// `via` names the extractor that produced it (debuggability).
    ToolCallPending {
        turn: TurnId,
        call: ToolCall,
        effect: ToolEffect,
        via: String,
    },
    /// The loop is waiting on a human decision for this call.
    ApprovalRequested {
        id: ApprovalId,
        call: ToolCall,
        effect: ToolEffect,
        reason: String,
    },
    ApprovalResolved {
        id: ApprovalId,
        decision: super::command::ApprovalDecision,
    },
    /// A mode is asking the human a free-form/option question
    /// (answered with `AgentCommand::Answer`).
    Question {
        id: ApprovalId,
        prompt: String,
        options: Vec<String>,
    },
    /// The human answered a `Question`.
    Answered {
        id: ApprovalId,
        text: String,
    },
    ToolCallStarted {
        call_id: String,
    },
    /// Live output chunk (e.g. bash tail). Append to the call's preview.
    ToolCallProgress {
        call_id: String,
        chunk: String,
    },
    ToolCallFinished {
        call_id: String,
        output: String,
        is_error: bool,
        truncated: bool,
        duration_ms: u64,
    },
    ModeChanged {
        from: String,
        to: String,
    },
    /// A plan-mode produced a plan document.
    PlanProduced {
        plan_markdown: String,
    },
    SubagentStarted {
        agent: AgentId,
        task: String,
        depth: u8,
    },
    /// Full-fidelity nested event from a subagent.
    SubagentEvent {
        agent: AgentId,
        event: Box<AgentEvent>,
    },
    SubagentFinished {
        agent: AgentId,
        result_preview: String,
    },
    Usage {
        turn: TurnId,
        usage: TokenUsage,
        /// true when the server did not report usage and we estimated.
        estimated: bool,
    },
    TurnFinished {
        turn: TurnId,
        reason: TurnEndReason,
    },
    /// The model-facing transcript and usage counters were reset (/new).
    SessionCleared,
    /// Older messages were replaced by a summary (manual /compact or the
    /// auto-compaction threshold). Token counts are chars/4 estimates.
    Compacted {
        tokens_before: u32,
        tokens_after: u32,
    },
    /// A saved session was restored (/resume). Carries the full render
    /// state so folding stays self-contained: the snapshot reducer (and any
    /// live frontend) replaces its transcript wholesale.
    SessionResumed {
        id: String,
        transcript: Vec<super::snapshot::TranscriptCell>,
        usage_total: TokenUsage,
    },
    Error {
        message: String,
        recoverable: bool,
    },
    Notice {
        text: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEndReason {
    Completed,
    Cancelled,
    MaxTurns,
    Error,
}
