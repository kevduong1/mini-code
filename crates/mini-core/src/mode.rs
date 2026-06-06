//! Modes: the pluggable layer for plan-mode experiments.
//!
//! A mode can narrow the advertised tool set, inject a short prompt fragment,
//! gate individual tool calls (deny with a corrective message the model sees,
//! or rewrite the call), ask the human questions, and decide transitions when
//! a turn ends. Implement [`Mode`], register it, switch with
//! `AgentCommand::SetMode` — that's the whole experiment loop.

use std::sync::Arc;

use indexmap::IndexMap;
use tokio_util::sync::CancellationToken;

use crate::agent::handle::{EventSink, PendingReply, Shared};
use crate::agent::transcript::Transcript;
use crate::protocol::{AgentEvent, ApprovalId};
use crate::tool::{ToolEffect, ToolRegistry};
use crate::types::ToolCall;

#[derive(Debug, Clone)]
pub enum GateDecision {
    Allow,
    /// Refuse the call; `reason_for_model` becomes the tool result text so
    /// the model can self-correct.
    Deny { reason_for_model: String },
    /// Replace the call with another one (e.g. `present_plan` -> transition).
    Rewrite(ToolCall),
}

#[derive(Debug, Clone)]
pub enum ModeTransition {
    Stay,
    /// Switch to `mode`; `handoff` (if any) is pushed as a user message in
    /// the new mode (e.g. the approved plan).
    SwitchTo { mode: String, handoff: Option<String> },
}

/// Context handed to mode hooks.
pub struct ModeCtx {
    pub events: EventSink,
    pub asker: Asker,
    pub cancel: CancellationToken,
}

#[async_trait::async_trait]
pub trait Mode: Send + Sync {
    fn name(&self) -> &str;

    /// ≤3 lines appended to the system prompt while this mode is active.
    fn prompt_fragment(&self) -> Option<String> {
        None
    }

    /// Narrow (or extend — modes may insert synthetic tools) the advertised
    /// tool set. Default: everything.
    fn filter_tools(&self, tools: &ToolRegistry) -> ToolRegistry {
        tools.clone()
    }

    /// Gate one tool call before permission checks run.
    async fn gate(&self, _call: &ToolCall, _effect: ToolEffect, _ctx: &ModeCtx) -> GateDecision {
        GateDecision::Allow
    }

    /// Called when the model produced a final message with no tool calls.
    async fn on_turn_end(&self, _transcript: &Transcript, _ctx: &ModeCtx) -> ModeTransition {
        ModeTransition::Stay
    }
}

#[derive(Default, Clone)]
pub struct ModeRegistry {
    modes: IndexMap<String, Arc<dyn Mode>>,
}

impl ModeRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, mode: Arc<dyn Mode>) -> &mut Self {
        self.modes.insert(mode.name().to_string(), mode);
        self
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Mode>> {
        self.modes.get(name).cloned()
    }

    pub fn names(&self) -> Vec<String> {
        self.modes.keys().cloned().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.modes.is_empty()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AskError {
    #[error("cancelled")]
    Cancelled,
    #[error("session shut down")]
    Shutdown,
}

/// Human round-trip for modes, built on the same pending-interaction
/// machinery as tool approvals: emits `AgentEvent::Question`, resolves on
/// `AgentCommand::Answer`.
#[derive(Clone)]
pub struct Asker {
    pub(crate) shared: Arc<Shared>,
    pub(crate) sink: EventSink,
    pub(crate) cancel: CancellationToken,
}

impl Asker {
    pub async fn ask(&self, prompt: &str, options: &[&str]) -> Result<String, AskError> {
        let id = self.shared.next_interaction_id();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.shared
            .pending
            .lock()
            .expect("pending lock")
            .insert(id, PendingReply::Answer(tx));
        self.sink.emit(AgentEvent::Question {
            id: ApprovalId(id),
            prompt: prompt.to_string(),
            options: options.iter().map(|s| s.to_string()).collect(),
        });
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => {
                self.shared.pending.lock().expect("pending lock").remove(&id);
                Err(AskError::Cancelled)
            }
            answer = rx => answer.map_err(|_| AskError::Shutdown),
        }
    }
}
