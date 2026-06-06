//! Classic plan mode: explore read-only, end the turn with a markdown plan,
//! ask the human, hand the approved plan to build mode.
//!
//! Behavior (contract):
//! - `filter_tools` narrows to read-only tools (`effect() == ReadOnly`).
//! - `prompt_fragment` (<=3 lines) tells the model to explore then reply
//!   with a concrete step-by-step plan, no edits.
//! - `gate` is belt-and-braces: non-ReadOnly calls are denied with a
//!   corrective reason the model sees as the tool result.
//! - `on_turn_end` treats the final assistant text as the plan: emits
//!   `PlanProduced { plan_markdown }`, then asks the human "Execute this
//!   plan?". "yes" -> `SwitchTo { mode: "build", handoff: Some(plan) }`;
//!   any other answer (or a cancelled ask) -> `Stay`, so the user can refine
//!   the plan with another message. An empty/missing final text stays put
//!   without asking.

use crate::agent::transcript::Transcript;
use crate::mode::{GateDecision, Mode, ModeCtx, ModeTransition};
use crate::protocol::AgentEvent;
use crate::tool::{ToolEffect, ToolRegistry};
use crate::types::ToolCall;

pub struct ClassicPlanMode;

/// Approval answers we read as consent ("yes"/"y", any case).
pub(crate) fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "yes" | "y")
}

#[async_trait::async_trait]
impl Mode for ClassicPlanMode {
    fn name(&self) -> &str {
        "plan"
    }

    fn prompt_fragment(&self) -> Option<String> {
        Some(
            "You are in plan mode: investigate with read-only tools, change nothing.\n\
             When you know enough, reply with a short step-by-step plan in markdown."
                .to_string(),
        )
    }

    fn filter_tools(&self, tools: &ToolRegistry) -> ToolRegistry {
        tools.filter(|t| t.effect() == ToolEffect::ReadOnly)
    }

    async fn gate(&self, call: &ToolCall, effect: ToolEffect, _ctx: &ModeCtx) -> GateDecision {
        if effect == ToolEffect::ReadOnly {
            GateDecision::Allow
        } else {
            GateDecision::Deny {
                reason_for_model: format!(
                    "You are in plan mode; finish the plan first. {} is not available now.",
                    call.name
                ),
            }
        }
    }

    async fn on_turn_end(&self, transcript: &Transcript, ctx: &ModeCtx) -> ModeTransition {
        let plan = match transcript.last_assistant_text() {
            Some(t) if !t.trim().is_empty() => t.to_string(),
            // Nothing to present (e.g. the model replied with whitespace):
            // stay in plan mode and let the user nudge it.
            _ => return ModeTransition::Stay,
        };
        ctx.events.emit(AgentEvent::PlanProduced { plan_markdown: plan.clone() });
        match ctx.asker.ask("Execute this plan?", &["yes", "no"]).await {
            Ok(answer) if is_yes(&answer) => {
                ModeTransition::SwitchTo { mode: "build".to_string(), handoff: Some(plan) }
            }
            // "no" (or cancelled): the user keeps refining in plan mode.
            _ => ModeTransition::Stay,
        }
    }
}

// pub(crate): the harness helpers (mode_ctx, question answering, the
// mixed-effect registry) are shared with plan_toolgated's tests.
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Arc;

    use serde_json::json;
    use tokio::sync::broadcast;
    use tokio_util::sync::CancellationToken;

    use crate::agent::handle::{EVENT_CAPACITY, EventSink, PendingReply, Shared};
    use crate::mode::Asker;
    use crate::protocol::SessionEvent;
    use crate::testing::FnTool;
    use crate::tool::{ToolEffect, ToolOutput, ToolRegistry};
    use crate::types::Message;

    /// In-crate test harness: a ModeCtx wired to a real Shared + broadcast,
    /// plus an extra receiver for assertions.
    pub(crate) fn mode_ctx() -> (ModeCtx, broadcast::Receiver<SessionEvent>, Arc<Shared>) {
        let shared = Arc::new(Shared::new());
        let (tx, rx) = broadcast::channel(EVENT_CAPACITY);
        let sink = EventSink::new(shared.clone(), tx);
        let cancel = CancellationToken::new();
        let asker = Asker { shared: shared.clone(), sink: sink.clone(), cancel: cancel.clone() };
        (ModeCtx { events: sink, asker, cancel }, rx, shared)
    }

    /// Watch the broadcast for the next `Question` event and answer it —
    /// the same dance the router task does for `AgentCommand::Answer`.
    pub(crate) fn answer_next_question(
        mut rx: broadcast::Receiver<SessionEvent>,
        shared: Arc<Shared>,
        answer: &'static str,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            while let Ok(ev) = rx.recv().await {
                if let AgentEvent::Question { id, .. } = ev.event
                    && let Some(PendingReply::Answer(tx)) = shared.take_pending(id.0)
                {
                    let _ = tx.send(answer.to_string());
                    return;
                }
            }
        })
    }

    pub(crate) fn registry_with_all_effects() -> ToolRegistry {
        let mut reg = ToolRegistry::new();
        let schema = json!({"type": "object", "properties": {}});
        reg.register(FnTool::new("reader", "Read.", ToolEffect::ReadOnly, schema.clone(), |_| {
            Ok(ToolOutput::ok("r"))
        }));
        reg.register(FnTool::new("writer", "Write.", ToolEffect::Mutating, schema.clone(), |_| {
            Ok(ToolOutput::ok("w"))
        }));
        reg.register(FnTool::new("runner", "Run.", ToolEffect::Execute, schema, |_| {
            Ok(ToolOutput::ok("x"))
        }));
        reg
    }

    fn plan_transcript(plan: &str) -> Transcript {
        let mut t = Transcript::new();
        t.push(Message::User { content: "do the thing".into() });
        t.push(Message::Assistant { content: plan.into(), tool_calls: vec![] });
        t
    }

    #[test]
    fn filter_strips_mutating_and_execute() {
        let filtered = ClassicPlanMode.filter_tools(&registry_with_all_effects());
        assert_eq!(filtered.names(), vec!["reader".to_string()]);
    }

    #[tokio::test]
    async fn gate_denies_mutating_with_corrective_text() {
        let (ctx, _rx, _shared) = mode_ctx();
        let call = ToolCall { id: "c1".into(), name: "writer".into(), arguments: json!({}) };
        match ClassicPlanMode.gate(&call, ToolEffect::Mutating, &ctx).await {
            GateDecision::Deny { reason_for_model } => {
                assert!(reason_for_model.contains("plan mode"), "{reason_for_model}");
                assert!(reason_for_model.contains("writer"));
            }
            other => panic!("expected Deny, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn gate_allows_read_only() {
        let (ctx, _rx, _shared) = mode_ctx();
        let call = ToolCall { id: "c1".into(), name: "reader".into(), arguments: json!({}) };
        assert!(matches!(
            ClassicPlanMode.gate(&call, ToolEffect::ReadOnly, &ctx).await,
            GateDecision::Allow
        ));
    }

    #[tokio::test]
    async fn approved_plan_switches_to_build_with_handoff() {
        let (ctx, mut rx, shared) = mode_ctx();
        let watcher = answer_next_question(rx.resubscribe(), shared, "yes");
        let plan = "1. read a.rs\n2. edit a.rs";
        let transition = ClassicPlanMode.on_turn_end(&plan_transcript(plan), &ctx).await;
        match transition {
            ModeTransition::SwitchTo { mode, handoff } => {
                assert_eq!(mode, "build");
                assert_eq!(handoff.as_deref(), Some(plan));
            }
            other => panic!("expected SwitchTo, got {other:?}"),
        }
        // PlanProduced must have been emitted before the question.
        let mut saw_plan = false;
        while let Ok(ev) = rx.try_recv() {
            if let AgentEvent::PlanProduced { plan_markdown } = ev.event {
                assert_eq!(plan_markdown, plan);
                saw_plan = true;
            }
        }
        assert!(saw_plan, "PlanProduced not emitted");
        watcher.await.expect("watcher");
    }

    #[tokio::test]
    async fn rejected_plan_stays() {
        let (ctx, rx, shared) = mode_ctx();
        let watcher = answer_next_question(rx.resubscribe(), shared, "no");
        let transition = ClassicPlanMode.on_turn_end(&plan_transcript("a plan"), &ctx).await;
        assert!(matches!(transition, ModeTransition::Stay));
        watcher.await.expect("watcher");
        drop(rx);
    }

    #[tokio::test]
    async fn empty_assistant_text_stays_without_asking() {
        let (ctx, mut rx, _shared) = mode_ctx();
        let transition = ClassicPlanMode.on_turn_end(&Transcript::new(), &ctx).await;
        assert!(matches!(transition, ModeTransition::Stay));
        // No PlanProduced, no Question.
        assert!(rx.try_recv().is_err());
    }
}
