//! Supervised subagent: worker + critic retry loop. (WP7)
//!
//! The point of this strategy is to be STRUCTURALLY different from one-shot
//! (different schema, multi-child orchestration) — proving the abstraction.
//!
//! Contract:
//! - `tool_spec`: name "spawn_agent" (same tool name — strategies swap, the
//!   parent model's world stays stable), schema
//!   `{task: string (required), acceptance: string (required)}` where
//!   `acceptance` is the checkable success criterion.
//! - `run`:
//!   1. WORKER child (like one-shot, but full parent toolset — supervised
//!      work may mutate) runs the task.
//!   2. CRITIC child (read-only tools, max 6 turns) gets: the task, the
//!      acceptance criterion, the worker's answer; must reply starting with
//!      "PASS" or "FAIL: <why>".
//!   3. FAIL -> one retry: worker re-runs with the critic's objection
//!      appended ("A reviewer rejected your previous attempt: ...").
//!      Then return the second answer regardless (with the critic verdict
//!      prefixed if still failing: "[unverified: <why>] <answer>").
//!   4. Both children's events forward via nested sinks; emit
//!      Started/Finished per child; usage = sum of all children.

use crate::subagent::{SubagentCtx, SubagentError, SubagentOutcome, SubagentStrategy};
use crate::tool::ToolSpec;

pub struct SupervisedSubagent;

#[async_trait::async_trait]
impl SubagentStrategy for SupervisedSubagent {
    fn name(&self) -> &str {
        "supervised"
    }

    fn tool_spec(&self) -> ToolSpec {
        unimplemented!("WP7: supervised subagent strategy")
    }

    async fn run(
        &self,
        args: serde_json::Value,
        ctx: &SubagentCtx,
    ) -> Result<SubagentOutcome, SubagentError> {
        let _ = (args, ctx);
        unimplemented!("WP7: supervised subagent strategy")
    }
}
