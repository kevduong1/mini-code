//! Commands flowing into an agent session — from the TUI today, from an
//! embedding frontend (websocket/JSON-RPC) tomorrow.

use serde::{Deserialize, Serialize};

use super::ids::ApprovalId;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AgentCommand {
    /// Send a user message. If a turn is running it queues until the turn ends.
    UserMessage { text: String },
    /// Resolve a pending `ApprovalRequested`.
    Approve {
        id: ApprovalId,
        decision: ApprovalDecision,
    },
    /// Resolve a pending `Question`.
    Answer { id: ApprovalId, text: String },
    /// Cancel the current turn (and its tool calls / subagents).
    Cancel,
    /// Switch mode by name. Mid-turn requests apply at the next safe point.
    SetMode { mode: String },
    /// Clear the model-facing transcript and start fresh. Only valid when no
    /// turn is active (otherwise a corrective `Notice` is emitted).
    NewSession,
    /// Summarize older transcript messages to reclaim context. Mid-turn it
    /// applies at the next hop boundary.
    Compact,
    /// Replace the session with a saved one (`id` may be a unique prefix).
    /// Only valid when no turn is active (otherwise a corrective `Notice`).
    ResumeSession { id: String },
    /// Graceful shutdown of the session tasks.
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approve,
    /// Approve and let the policy remember it for the rest of the session.
    ApproveSession,
    Deny,
    /// Deny with a correction the model will see as the tool result.
    DenyWithMessage(String),
}
