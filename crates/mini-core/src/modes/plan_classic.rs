//! Classic plan mode. (WP7)
//!
//! Contract:
//! - `filter_tools`: read-only tools only (`effect() == ToolEffect::ReadOnly`).
//! - `prompt_fragment`: ≤3 lines telling the model it is in plan mode —
//!   explore, then reply with a concrete step-by-step plan in markdown,
//!   no edits.
//! - `gate`: belt-and-braces — deny non-ReadOnly calls with a corrective
//!   reason ("you are in plan mode; finish the plan first").
//! - `on_turn_end`: treat the final assistant text as the plan. Emit
//!   `PlanProduced { plan_markdown }`, then `ctx.asker.ask("Execute this
//!   plan?", ["yes", "no"])`. "yes" -> `SwitchTo { mode: "build", handoff:
//!   Some(plan) }`; otherwise `Stay` (the user can refine).
//!   `AskError::Cancelled` -> `Stay`.

use crate::mode::{Mode, ModeCtx, ModeTransition};
use crate::agent::transcript::Transcript;
use crate::tool::ToolRegistry;

pub struct ClassicPlanMode;

#[async_trait::async_trait]
impl Mode for ClassicPlanMode {
    fn name(&self) -> &str {
        "plan"
    }

    fn prompt_fragment(&self) -> Option<String> {
        unimplemented!("WP7: classic plan mode")
    }

    fn filter_tools(&self, tools: &ToolRegistry) -> ToolRegistry {
        let _ = tools;
        unimplemented!("WP7: classic plan mode")
    }

    async fn on_turn_end(&self, transcript: &Transcript, ctx: &ModeCtx) -> ModeTransition {
        let _ = (transcript, ctx);
        unimplemented!("WP7: classic plan mode")
    }
}
