//! Session snapshot: a replayable render model derived purely from events.
//!
//! The core maintains a `SessionSnapshot` by folding every emitted
//! [`AgentEvent`] through [`SessionSnapshot::apply`] *under the same lock that
//! stamps `seq`*, so the invariant holds exactly:
//!
//! > `snapshot(seq = n)` + all events with `seq > n` == current state.
//!
//! Frontends use the same reducer: build initial state from `snapshot()`,
//! then `apply()` live events. On `RecvError::Lagged`, re-snapshot.

use serde::{Deserialize, Serialize};

use super::command::ApprovalDecision;
use super::event::{AgentEvent, TurnEndReason};
use super::ids::{AgentId, ApprovalId};
use crate::tool::ToolEffect;
use crate::types::{TokenUsage, ToolCall};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionSnapshot {
    /// Sequence number of the last event folded into this snapshot.
    pub seq: u64,
    pub model: String,
    pub mode: String,
    pub cwd: String,
    /// Replayable render model of everything that happened.
    pub transcript: Vec<TranscriptCell>,
    /// Set while the loop waits on a human (approval modal / question).
    pub pending: Option<PendingInteraction>,
    pub usage_total: TokenUsage,
    /// true while a turn is in flight.
    pub turn_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum TranscriptCell {
    User {
        text: String,
    },
    Assistant {
        text: String,
        /// false while deltas are still streaming into this cell.
        done: bool,
    },
    Reasoning {
        text: String,
        done: bool,
    },
    ToolCall {
        call_id: String,
        name: String,
        args: serde_json::Value,
        effect: ToolEffect,
        via: String,
        /// Live progress + final output preview.
        output: String,
        is_error: bool,
        truncated: bool,
        done: bool,
    },
    Plan {
        markdown: String,
    },
    Subagent {
        agent: AgentId,
        task: String,
        depth: u8,
        result_preview: String,
        done: bool,
    },
    Notice {
        text: String,
    },
    Error {
        text: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PendingInteraction {
    Approval {
        id: ApprovalId,
        call: ToolCall,
        effect: ToolEffect,
        reason: String,
    },
    Question {
        id: ApprovalId,
        prompt: String,
        options: Vec<String>,
    },
}

impl SessionSnapshot {
    /// Fold one event into the snapshot. `seq` must be the event's stamp.
    pub fn apply(&mut self, seq: u64, event: &AgentEvent) {
        self.seq = seq;
        // The wildcard arm is unreachable today but required tomorrow:
        // AgentEvent is #[non_exhaustive] and gains variants additively.
        #[allow(unreachable_patterns)]
        match event {
            AgentEvent::SessionReady { model, mode, cwd } => {
                self.model = model.clone();
                self.mode = mode.clone();
                self.cwd = cwd.clone();
            }
            AgentEvent::TurnStarted { .. } => {
                self.turn_active = true;
            }
            AgentEvent::UserMessage { text, .. } => {
                self.transcript.push(TranscriptCell::User { text: text.clone() });
            }
            AgentEvent::AssistantDelta { text, .. } => match self.transcript.last_mut() {
                Some(TranscriptCell::Assistant { text: t, done: false }) => t.push_str(text),
                _ => self.transcript.push(TranscriptCell::Assistant {
                    text: text.clone(),
                    done: false,
                }),
            },
            AgentEvent::ReasoningDelta { text, .. } => match self.transcript.last_mut() {
                Some(TranscriptCell::Reasoning { text: t, done: false }) => t.push_str(text),
                _ => self.transcript.push(TranscriptCell::Reasoning {
                    text: text.clone(),
                    done: false,
                }),
            },
            AgentEvent::AssistantMessage { text, .. } => {
                // Close the streaming reasoning cell, if any.
                if let Some(TranscriptCell::Reasoning { done, .. }) = self.transcript.last_mut() {
                    *done = true;
                }
                match self.transcript.last_mut() {
                    Some(TranscriptCell::Assistant { text: t, done: done @ false }) => {
                        *t = text.clone();
                        *done = true;
                    }
                    _ if !text.is_empty() => self.transcript.push(TranscriptCell::Assistant {
                        text: text.clone(),
                        done: true,
                    }),
                    _ => {}
                }
            }
            AgentEvent::ToolCallPending { call, effect, via, .. } => {
                self.transcript.push(TranscriptCell::ToolCall {
                    call_id: call.id.clone(),
                    name: call.name.clone(),
                    args: call.arguments.clone(),
                    effect: *effect,
                    via: via.clone(),
                    output: String::new(),
                    is_error: false,
                    truncated: false,
                    done: false,
                });
            }
            AgentEvent::ApprovalRequested { id, call, effect, reason } => {
                self.pending = Some(PendingInteraction::Approval {
                    id: *id,
                    call: call.clone(),
                    effect: *effect,
                    reason: reason.clone(),
                });
            }
            AgentEvent::ApprovalResolved { id, decision } => {
                if matches!(self.pending, Some(PendingInteraction::Approval { id: p, .. }) if p == *id)
                {
                    self.pending = None;
                }
                if matches!(decision, ApprovalDecision::Deny | ApprovalDecision::DenyWithMessage(_))
                {
                    // Mark the open call cell as denied.
                    if let Some(TranscriptCell::ToolCall { output, is_error, done, .. }) =
                        self.open_tool_cell_last()
                    {
                        *output = "[denied by user]".to_string();
                        *is_error = true;
                        *done = true;
                    }
                }
            }
            AgentEvent::Question { id, prompt, options } => {
                self.pending = Some(PendingInteraction::Question {
                    id: *id,
                    prompt: prompt.clone(),
                    options: options.clone(),
                });
            }
            AgentEvent::Answered { id, .. } => {
                if matches!(self.pending, Some(PendingInteraction::Question { id: p, .. }) if p == *id)
                {
                    self.pending = None;
                }
            }
            AgentEvent::ToolCallStarted { .. } => {}
            AgentEvent::ToolCallProgress { call_id, chunk } => {
                if let Some(TranscriptCell::ToolCall { output, .. }) = self.tool_cell(call_id) {
                    output.push_str(chunk);
                }
            }
            AgentEvent::ToolCallFinished { call_id, output, is_error, truncated, .. } => {
                if let Some(TranscriptCell::ToolCall {
                    output: o,
                    is_error: e,
                    truncated: tr,
                    done,
                    ..
                }) = self.tool_cell(call_id)
                {
                    *o = output.clone();
                    *e = *is_error;
                    *tr = *truncated;
                    *done = true;
                }
            }
            AgentEvent::ModeChanged { to, .. } => {
                self.mode = to.clone();
            }
            AgentEvent::PlanProduced { plan_markdown } => {
                self.transcript.push(TranscriptCell::Plan {
                    markdown: plan_markdown.clone(),
                });
            }
            AgentEvent::SubagentStarted { agent, task, depth } => {
                self.transcript.push(TranscriptCell::Subagent {
                    agent: agent.clone(),
                    task: task.clone(),
                    depth: *depth,
                    result_preview: String::new(),
                    done: false,
                });
            }
            AgentEvent::SubagentEvent { .. } => {
                // Nested events are not folded into the parent snapshot;
                // frontends that want full trees consume them live.
            }
            AgentEvent::SubagentFinished { agent, result_preview } => {
                for cell in self.transcript.iter_mut().rev() {
                    if let TranscriptCell::Subagent { agent: a, result_preview: r, done, .. } = cell
                        && a == agent
                        && !*done
                    {
                        *r = result_preview.clone();
                        *done = true;
                        break;
                    }
                }
            }
            AgentEvent::Usage { usage, .. } => {
                self.usage_total.prompt_tokens += usage.prompt_tokens;
                self.usage_total.completion_tokens += usage.completion_tokens;
            }
            AgentEvent::TurnFinished { reason, .. } => {
                self.turn_active = false;
                self.pending = None;
                // Close any still-open streaming cells.
                for cell in self.transcript.iter_mut().rev() {
                    match cell {
                        TranscriptCell::Assistant { done, .. }
                        | TranscriptCell::Reasoning { done, .. }
                        | TranscriptCell::ToolCall { done, .. }
                            if !*done =>
                        {
                            *done = true;
                        }
                        TranscriptCell::User { .. } => break,
                        _ => {}
                    }
                }
                if *reason == TurnEndReason::Cancelled {
                    self.transcript.push(TranscriptCell::Notice {
                        text: "turn cancelled".to_string(),
                    });
                }
            }
            AgentEvent::Error { message, .. } => {
                self.transcript.push(TranscriptCell::Error {
                    text: message.clone(),
                });
            }
            AgentEvent::Notice { text } => {
                self.transcript.push(TranscriptCell::Notice { text: text.clone() });
            }
            AgentEvent::SessionCleared => {
                self.transcript.clear();
                self.usage_total = TokenUsage::default();
                self.pending = None;
                self.turn_active = false;
                self.transcript.push(TranscriptCell::Notice {
                    text: "session cleared".to_string(),
                });
            }
            AgentEvent::SessionResumed { id, transcript, usage_total } => {
                // Wholesale replacement travels in the event, so the fold
                // invariant holds for every live consumer; the live `seq`
                // stamp is kept (the saved snapshot's seq is meaningless).
                self.transcript = transcript.clone();
                self.usage_total = *usage_total;
                self.pending = None;
                self.turn_active = false;
                self.transcript.push(TranscriptCell::Notice {
                    text: format!("session {id} resumed"),
                });
            }
            AgentEvent::Compacted { tokens_before, tokens_after } => {
                self.transcript.push(TranscriptCell::Notice {
                    text: format!(
                        "context compacted: ~{tokens_before} -> ~{tokens_after} tokens"
                    ),
                });
            }
            // `#[non_exhaustive]` future variants.
            _ => {}
        }
    }

    fn tool_cell(&mut self, call_id: &str) -> Option<&mut TranscriptCell> {
        self.transcript.iter_mut().rev().find(|c| {
            matches!(c, TranscriptCell::ToolCall { call_id: id, .. } if id == call_id)
        })
    }

    fn open_tool_cell_last(&mut self) -> Option<&mut TranscriptCell> {
        match self.transcript.last_mut() {
            Some(c @ TranscriptCell::ToolCall { .. }) => Some(c),
            _ => None,
        }
    }
}
