//! spawn_agent: a ~40-line adapter over the configured SubagentStrategy.
//! The strategy owns the schema and the behavior; this adapter owns nothing
//! but plumbing. (WP7 — lands here because it depends on mini-tools' crate
//! position in the graph, not because it's tool logic.)
//!
//! Contract:
//! - spec: `strategy.tool_spec()`, verbatim.
//! - effect: Execute.
//! - run: build `SubagentCtx { spawner, events: ctx.events.clone(), cancel:
//!   ctx.cancel.child_token(), depth: ctx.depth, parent: agent id }` — the
//!   parent agent id comes from the spawner's base config; depth from
//!   `ctx.depth`. Call `strategy.run(args, &subagent_ctx)`:
//!   Ok(outcome) -> ToolOutput::ok(outcome.result);
//!   Err(e) -> error output `e.to_string()` (DepthExceeded etc. are
//!   corrective signals for the model).

use std::sync::Arc;

use async_trait::async_trait;
use mini_core::subagent::{AgentSpawner, SubagentStrategy};
use mini_core::tool::{Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolSpec};

pub struct SpawnAgentTool {
    strategy: Arc<dyn SubagentStrategy>,
    spawner: AgentSpawner,
}

impl SpawnAgentTool {
    pub fn new(strategy: Arc<dyn SubagentStrategy>, spawner: AgentSpawner) -> Self {
        Self { strategy, spawner }
    }
}

#[async_trait]
impl Tool for SpawnAgentTool {
    fn spec(&self) -> ToolSpec {
        self.strategy.tool_spec()
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::Execute
    }

    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        let _ = (args, ctx, &self.strategy, &self.spawner);
        unimplemented!("WP7: spawn_agent adapter")
    }
}
