//! spawn_agent: a thin adapter over the configured `SubagentStrategy`.
//! The strategy owns the schema and the behavior; this adapter owns nothing
//! but plumbing. (It lands in mini-tools because of the crate's position in
//! the dependency graph, not because it's tool logic.)
//!
//! Behavior (contract):
//! - `spec()` is `strategy.tool_spec()`, verbatim — swapping strategies
//!   swaps the model-facing schema with zero tool changes.
//! - `effect()` is Execute.
//! - `run` builds a `SubagentCtx` (cloned spawner, the calling agent's event
//!   sink, a child cancellation token, `ctx.depth`) and delegates to
//!   `strategy.run`. Success returns the outcome text; every strategy error
//!   (BadArgs, DepthExceeded, ...) becomes corrective error-output text the
//!   model can act on — never a `ToolError`.
//!
//! Parent-id note: `ToolCtx` does not carry the calling agent's id and
//! `AgentSpawner` exposes no accessor for its base config, so `parent` is
//! `AgentId::main()`. That is locally correct: every agent session has its
//! own event space (child ids "sub-1", "sub-2", ... are scoped to it), and
//! real tree nesting comes from `EventSink::nested`, not from the id text.

use std::sync::Arc;

use async_trait::async_trait;
use mini_core::protocol::AgentId;
use mini_core::subagent::{AgentSpawner, SubagentCtx, SubagentStrategy};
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
        let sub_ctx = SubagentCtx {
            spawner: self.spawner.clone(),
            events: ctx.events.clone(),
            // Child token: cancelling the tool call tears the subagent down
            // without the strategy holding the parent's token.
            cancel: ctx.cancel.child_token(),
            depth: ctx.depth,
            parent: AgentId::main(),
        };
        match self.strategy.run(args, &sub_ctx).await {
            Ok(outcome) => Ok(ToolOutput::ok(outcome.result)),
            // DepthExceeded, BadArgs etc. are corrective signals the model
            // can react to, not infrastructure failures.
            Err(e) => Ok(ToolOutput::error(e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use serde_json::json;

    use mini_core::config::AgentConfig;
    use mini_core::subagents::{OneShotSubagent, SupervisedSubagent};
    use mini_core::testing::{PassthroughExtractor, StubProvider, test_profile, tool_ctx};
    use mini_core::tool::ToolRegistry;

    fn spawner(max_depth: u8) -> AgentSpawner {
        AgentSpawner::new(
            Arc::new(StubProvider::new()),
            ToolRegistry::new(),
            vec![Arc::new(PassthroughExtractor)],
            AgentConfig::new(test_profile(), PathBuf::from(".")),
            max_depth,
        )
    }

    #[test]
    fn spec_passes_through_from_the_strategy() {
        let tool = SpawnAgentTool::new(Arc::new(OneShotSubagent), spawner(2));
        let spec = tool.spec();
        assert_eq!(spec.name, "spawn_agent");
        assert_eq!(spec.parameters["required"], json!(["task"]));
        assert_eq!(tool.effect(), ToolEffect::Execute);

        // Swapping the strategy swaps the schema, nothing else.
        let tool = SpawnAgentTool::new(Arc::new(SupervisedSubagent), spawner(2));
        assert_eq!(tool.spec().parameters["required"], json!(["task", "acceptance"]));
    }

    #[tokio::test]
    async fn bad_args_become_corrective_error_output() {
        let tool = SpawnAgentTool::new(Arc::new(OneShotSubagent), spawner(2));
        let (ctx, _rx) = tool_ctx(".");
        let out = tool.run(json!({}), &ctx).await.expect("never a ToolError");
        assert!(out.is_error);
        assert!(out.content.contains("task"), "{}", out.content);
    }

    #[tokio::test]
    async fn depth_exceeded_surfaces_as_error_output() {
        // max_depth 0: any child (depth 1) is one too deep.
        let tool = SpawnAgentTool::new(Arc::new(OneShotSubagent), spawner(0));
        let (ctx, _rx) = tool_ctx(".");
        let out = tool.run(json!({"task": "look around"}), &ctx).await.expect("no ToolError");
        assert!(out.is_error);
        assert!(out.content.contains("depth limit"), "{}", out.content);
    }
}
