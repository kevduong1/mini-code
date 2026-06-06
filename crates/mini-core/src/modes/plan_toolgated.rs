//! Tool-gated plan mode. (WP7)
//!
//! The experiment: a synthetic `present_plan` TOOL is the transition signal
//! — a tool call is a far more reliable signal from a 7B model than a text
//! heuristic.
//!
//! Contract:
//! - `filter_tools`: read-only tools + a synthetic `present_plan` tool
//!   (`{plan: string}`, one-sentence description: "Present your finished
//!   plan to the user for approval."). The mode inserts the tool into the
//!   returned registry itself (a private `PresentPlanTool` whose `run`
//!   returns a plain acknowledgement — it should never actually run because
//!   `gate` intercepts it, but if it does the result is harmless).
//! - `prompt_fragment`: ≤3 lines — "You are in plan mode. Explore the code
//!   with read-only tools, then call present_plan with your full plan."
//! - `gate(present_plan)`: extract `plan` from the args, emit
//!   `PlanProduced`, then `ctx.asker.ask("Execute this plan?",
//!   ["yes","no"])`. Gate decisions can't switch modes directly, so on
//!   "yes" the mode stores the approved plan in an interior `Mutex` and
//!   returns `Deny { reason_for_model: "Plan approved. Stop calling tools
//!   and reply DONE." }`; the next `on_turn_end` sees the stored plan and
//!   returns `SwitchTo { "build", handoff: Some(plan) }`. On "no": deny
//!   with "The user rejected the plan: refine it and present again." and
//!   keep planning.
//! - `gate(other mutating tool)`: deny — read-only discipline.
//! - `on_turn_end` with no approved plan: `Stay` (nudge via the denial
//!   messages keeps the model planning).

use crate::agent::transcript::Transcript;
use crate::mode::{GateDecision, Mode, ModeCtx, ModeTransition};
use crate::tool::{ToolEffect, ToolRegistry};
use crate::types::ToolCall;

pub struct ToolGatedPlanMode;

#[async_trait::async_trait]
impl Mode for ToolGatedPlanMode {
    fn name(&self) -> &str {
        "plan_toolgated"
    }

    fn prompt_fragment(&self) -> Option<String> {
        unimplemented!("WP7: tool-gated plan mode")
    }

    fn filter_tools(&self, tools: &ToolRegistry) -> ToolRegistry {
        let _ = tools;
        unimplemented!("WP7: tool-gated plan mode")
    }

    async fn gate(&self, call: &ToolCall, effect: ToolEffect, ctx: &ModeCtx) -> GateDecision {
        let _ = (call, effect, ctx);
        unimplemented!("WP7: tool-gated plan mode")
    }

    async fn on_turn_end(&self, transcript: &Transcript, ctx: &ModeCtx) -> ModeTransition {
        let _ = (transcript, ctx);
        unimplemented!("WP7: tool-gated plan mode")
    }
}
