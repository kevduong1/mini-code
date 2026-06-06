//! Fire-and-forget subagent. (WP7)
//!
//! Contract:
//! - `tool_spec`: name "spawn_agent", ONE-sentence description ("Delegate a
//!   self-contained task to a helper agent and get its findings back."),
//!   schema `{task: string (required), context?: string}`.
//! - `run`:
//!   1. parse args (`task` required -> `SubagentError::BadArgs`).
//!   2. `child_id = ctx.next_child_id()`; emit `SubagentStarted` on
//!      `ctx.events` (the parent sink).
//!   3. `ctx.spawner.child(child_id, ctx.depth + 1)?` then narrow:
//!      `config_patch`: max_tool_turns = 12, prompt = parent template,
//!      initial_mode = "build"; tools: read-only subset of the parent's
//!      base tools (`filter(|t| t.effect() == ReadOnly)`); permissions:
//!      AutoApprove (the parent's approval of spawn_agent is the consent
//!      boundary). Build + spawn.
//!   4. forward child events through `ctx.events.nested(child_id)` (use
//!      `crate::subagent::forward_events`).
//!   5. `handle.run_to_completion(task_text, ctx.cancel.child_token())`;
//!      task_text = task + ("\nContext: " + context if given).
//!   6. emit `SubagentFinished { result_preview: first 200 chars }`;
//!      `shutdown()` the child; return `SubagentOutcome { result:
//!      final_text, usage }`. Empty final_text -> "subagent returned no
//!      text" as an error-ish result string (the parent model still gets
//!      something actionable).

use crate::subagent::{SubagentCtx, SubagentError, SubagentOutcome, SubagentStrategy};
use crate::tool::ToolSpec;

pub struct OneShotSubagent;

#[async_trait::async_trait]
impl SubagentStrategy for OneShotSubagent {
    fn name(&self) -> &str {
        "one_shot"
    }

    fn tool_spec(&self) -> ToolSpec {
        unimplemented!("WP7: one-shot subagent strategy")
    }

    async fn run(
        &self,
        args: serde_json::Value,
        ctx: &SubagentCtx,
    ) -> Result<SubagentOutcome, SubagentError> {
        let _ = (args, ctx);
        unimplemented!("WP7: one-shot subagent strategy")
    }
}
