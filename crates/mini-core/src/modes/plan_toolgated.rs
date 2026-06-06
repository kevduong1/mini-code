//! Tool-gated plan mode: a synthetic `present_plan` TOOL is the transition
//! signal — a tool call is a far more reliable signal from a 7B model than a
//! text heuristic.
//!
//! Behavior (contract):
//! - `filter_tools`: read-only tools plus the synthetic `present_plan` tool
//!   (`{plan: string}`); the mode inserts the tool itself. Its `run` returns
//!   a plain acknowledgement — it should never actually execute because
//!   `gate` intercepts it, but if it does the result is harmless.
//! - `gate(present_plan)`: extracts `plan`, emits `PlanProduced`, asks the
//!   human "Execute this plan?". Gate decisions can't switch modes directly,
//!   so on "yes" the approved plan lands in an interior `Mutex` and the gate
//!   returns `Deny { "Plan approved. Stop calling tools and reply DONE." }`;
//!   the NEXT `on_turn_end` takes the stored plan and returns
//!   `SwitchTo { "build", handoff: Some(plan) }`. On "no" the denial asks
//!   the model to refine and present again.
//! - `gate(anything non-ReadOnly)`: denied — read-only discipline.
//! - `on_turn_end` with no approved plan: `Stay` (the denial messages keep
//!   the model planning).

use std::sync::{Arc, Mutex};

use super::plan_classic::is_yes;
use crate::agent::transcript::Transcript;
use crate::mode::{GateDecision, Mode, ModeCtx, ModeTransition};
use crate::protocol::AgentEvent;
use crate::tool::{Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolRegistry, ToolSpec};
use crate::types::ToolCall;

const PRESENT_PLAN: &str = "present_plan";

#[derive(Default)]
pub struct ToolGatedPlanMode {
    /// Plan the human approved mid-turn; consumed by the next `on_turn_end`.
    approved: Mutex<Option<String>>,
}

impl ToolGatedPlanMode {
    pub fn new() -> Self {
        Self::default()
    }
}

/// The synthetic tool the model calls to hand over its plan. `gate`
/// intercepts the call, so `run` only fires if a custom loop skips gating —
/// in which case acknowledging is the harmless thing to do.
struct PresentPlanTool;

#[async_trait::async_trait]
impl Tool for PresentPlanTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: PRESENT_PLAN.to_string(),
            description: "Present your finished plan to the user for approval.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "plan": {"type": "string", "description": "The full plan, in markdown."}
                },
                "required": ["plan"]
            }),
        }
    }

    async fn run(&self, _args: serde_json::Value, _ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::ok("Plan received."))
    }
}

#[async_trait::async_trait]
impl Mode for ToolGatedPlanMode {
    fn name(&self) -> &str {
        "plan_toolgated"
    }

    fn prompt_fragment(&self) -> Option<String> {
        Some(
            "You are in plan mode. Explore the code with read-only tools, change nothing.\n\
             When your plan is ready, call present_plan with the full plan."
                .to_string(),
        )
    }

    fn filter_tools(&self, tools: &ToolRegistry) -> ToolRegistry {
        let mut out = tools.filter(|t| t.effect() == ToolEffect::ReadOnly);
        out.register(Arc::new(PresentPlanTool));
        out
    }

    async fn gate(&self, call: &ToolCall, effect: ToolEffect, ctx: &ModeCtx) -> GateDecision {
        if call.name == PRESENT_PLAN {
            let plan = call
                .arguments
                .get("plan")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if plan.is_empty() {
                return GateDecision::Deny {
                    reason_for_model:
                        "Call present_plan with a non-empty 'plan' string containing your full plan."
                            .to_string(),
                };
            }
            ctx.events.emit(AgentEvent::PlanProduced { plan_markdown: plan.to_string() });
            return match ctx.asker.ask("Execute this plan?", &["yes", "no"]).await {
                Ok(answer) if is_yes(&answer) => {
                    *self.approved.lock().expect("approved plan lock") = Some(plan.to_string());
                    GateDecision::Deny {
                        reason_for_model: "Plan approved. Stop calling tools and reply DONE."
                            .to_string(),
                    }
                }
                Ok(_) => GateDecision::Deny {
                    reason_for_model:
                        "The user rejected the plan: refine it and present again.".to_string(),
                },
                // Cancelled/shutdown: the turn is ending anyway; the denial
                // text is never sent.
                Err(_) => GateDecision::Deny {
                    reason_for_model: "Plan review was interrupted; continue planning.".to_string(),
                },
            };
        }
        if effect == ToolEffect::ReadOnly {
            GateDecision::Allow
        } else {
            GateDecision::Deny {
                reason_for_model: format!(
                    "You are in plan mode; {} is not available. Use read-only tools, then call present_plan.",
                    call.name
                ),
            }
        }
    }

    async fn on_turn_end(&self, _transcript: &Transcript, _ctx: &ModeCtx) -> ModeTransition {
        match self.approved.lock().expect("approved plan lock").take() {
            Some(plan) => {
                ModeTransition::SwitchTo { mode: "build".to_string(), handoff: Some(plan) }
            }
            None => ModeTransition::Stay,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use crate::modes::plan_classic::tests::{
        answer_next_question, mode_ctx, registry_with_all_effects,
    };
    use crate::protocol::AgentEvent;

    fn present_plan_call(plan: &str) -> ToolCall {
        ToolCall {
            id: "c1".into(),
            name: PRESENT_PLAN.into(),
            arguments: json!({ "plan": plan }),
        }
    }

    #[test]
    fn filter_injects_present_plan_and_strips_mutating() {
        let mode = ToolGatedPlanMode::new();
        let filtered = mode.filter_tools(&registry_with_all_effects());
        assert_eq!(filtered.names(), vec!["reader".to_string(), PRESENT_PLAN.to_string()]);
        // The synthetic tool's spec stays flat and required.
        let spec = filtered.get(PRESENT_PLAN).expect("present_plan registered").spec();
        assert_eq!(spec.parameters["required"], json!(["plan"]));
        assert_eq!(spec.parameters["properties"]["plan"]["type"], "string");
    }

    #[tokio::test]
    async fn approved_plan_flows_to_switch_with_handoff() {
        let (ctx, mut rx, shared) = mode_ctx();
        let watcher = answer_next_question(rx.resubscribe(), shared, "yes");
        let mode = ToolGatedPlanMode::new();
        let plan = "1. read main.rs\n2. add the flag";

        let decision = mode.gate(&present_plan_call(plan), ToolEffect::ReadOnly, &ctx).await;
        match decision {
            GateDecision::Deny { reason_for_model } => {
                assert!(reason_for_model.contains("Plan approved"), "{reason_for_model}");
            }
            other => panic!("expected Deny, got {other:?}"),
        }
        watcher.await.expect("watcher");

        // PlanProduced was emitted before the question.
        let mut saw_plan = false;
        while let Ok(ev) = rx.try_recv() {
            if let AgentEvent::PlanProduced { plan_markdown } = ev.event {
                assert_eq!(plan_markdown, plan);
                saw_plan = true;
            }
        }
        assert!(saw_plan, "PlanProduced not emitted");

        // The NEXT turn end consumes the stored plan and switches.
        match mode.on_turn_end(&Transcript::new(), &ctx).await {
            ModeTransition::SwitchTo { mode: m, handoff } => {
                assert_eq!(m, "build");
                assert_eq!(handoff.as_deref(), Some(plan));
            }
            other => panic!("expected SwitchTo, got {other:?}"),
        }
        // The plan is consumed: a later turn end stays.
        assert!(matches!(mode.on_turn_end(&Transcript::new(), &ctx).await, ModeTransition::Stay));
    }

    #[tokio::test]
    async fn rejected_plan_keeps_planning() {
        let (ctx, rx, shared) = mode_ctx();
        let watcher = answer_next_question(rx.resubscribe(), shared, "no");
        let mode = ToolGatedPlanMode::new();

        let decision = mode.gate(&present_plan_call("a plan"), ToolEffect::ReadOnly, &ctx).await;
        match decision {
            GateDecision::Deny { reason_for_model } => {
                assert!(reason_for_model.contains("rejected"), "{reason_for_model}");
            }
            other => panic!("expected Deny, got {other:?}"),
        }
        watcher.await.expect("watcher");
        assert!(matches!(mode.on_turn_end(&Transcript::new(), &ctx).await, ModeTransition::Stay));
        drop(rx);
    }

    #[tokio::test]
    async fn empty_plan_argument_denied_with_corrective_text() {
        let (ctx, mut rx, _shared) = mode_ctx();
        let mode = ToolGatedPlanMode::new();
        let call = ToolCall { id: "c1".into(), name: PRESENT_PLAN.into(), arguments: json!({}) };
        match mode.gate(&call, ToolEffect::ReadOnly, &ctx).await {
            GateDecision::Deny { reason_for_model } => {
                assert!(reason_for_model.contains("plan"), "{reason_for_model}");
            }
            other => panic!("expected Deny, got {other:?}"),
        }
        // No question was asked.
        while let Ok(ev) = rx.try_recv() {
            assert!(!matches!(ev.event, AgentEvent::Question { .. }));
        }
    }

    #[tokio::test]
    async fn mutating_call_denied() {
        let (ctx, _rx, _shared) = mode_ctx();
        let mode = ToolGatedPlanMode::new();
        let call = ToolCall { id: "c1".into(), name: "writer".into(), arguments: json!({}) };
        match mode.gate(&call, ToolEffect::Mutating, &ctx).await {
            GateDecision::Deny { reason_for_model } => {
                assert!(reason_for_model.contains("plan mode"), "{reason_for_model}");
            }
            other => panic!("expected Deny, got {other:?}"),
        }
    }
}
