//! Fire-and-forget subagent: one read-only child, one headless turn, the
//! final text comes back as the tool result.
//!
//! Behavior (contract):
//! - `tool_spec`: `spawn_agent {task (required), context?}`, one-sentence
//!   description.
//! - `run` parses args (`task` required -> `BadArgs`), allocates the child
//!   id, emits `SubagentStarted`, builds the child via
//!   `spawner.child(id, depth + 1)` (depth violations surface as
//!   `DepthExceeded`), narrows it to 12 turns and a read-only posture,
//!   forwards the child's events through `events.nested(child_id)`, drives
//!   it with `run_to_completion`, emits `SubagentFinished` with a 200-char
//!   preview, shuts the child down, and returns the final text + usage.
//!   An empty final text becomes "subagent returned no text" so the parent
//!   model still gets something actionable.
//!
//! Read-only narrowing note: `AgentSpawner` pre-loads the parent's full
//! toolset and exposes no accessor for it, so the subset is enforced through
//! the mode system instead — [`ReadOnlyHelperMode`] filters the advertised
//! tools to `ReadOnly` each hop and gates the rest. Model-visible behavior
//! is identical to registering a filtered registry.

use std::sync::Arc;

use crate::config::AgentConfig;
use crate::mode::{GateDecision, Mode, ModeCtx, ModeRegistry};
use crate::protocol::AgentEvent;
use crate::subagent::{
    SubagentCtx, SubagentError, SubagentOutcome, SubagentStrategy, forward_events,
};
use crate::tool::{ToolEffect, ToolRegistry, ToolSpec};
use crate::types::{TokenUsage, ToolCall};

pub struct OneShotSubagent;

#[async_trait::async_trait]
impl SubagentStrategy for OneShotSubagent {
    fn name(&self) -> &str {
        "one_shot"
    }

    fn tool_spec(&self) -> ToolSpec {
        ToolSpec {
            name: "spawn_agent".to_string(),
            description:
                "Delegate a self-contained task to a helper agent and get its findings back."
                    .to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "What the helper should find out or do."},
                    "context": {"type": "string", "description": "Optional background the helper needs."}
                },
                "required": ["task"]
            }),
        }
    }

    async fn run(
        &self,
        args: serde_json::Value,
        ctx: &SubagentCtx,
    ) -> Result<SubagentOutcome, SubagentError> {
        let task = required_str(&args, "task")?;
        let input = match args.get("context").and_then(|v| v.as_str()) {
            Some(c) if !c.trim().is_empty() => format!("{task}\nContext: {c}"),
            _ => task.to_string(),
        };
        let (result, usage) = run_child(
            ctx,
            ChildSpec {
                task_label: task.to_string(),
                input,
                read_only: true,
                max_turns: 12,
            },
        )
        .await?;
        Ok(SubagentOutcome { result: non_empty(result), usage })
    }
}

/// Extract a required non-empty string arg, with a corrective `BadArgs`.
pub(crate) fn required_str<'a>(
    args: &'a serde_json::Value,
    key: &str,
) -> Result<&'a str, SubagentError> {
    match args.get(key).and_then(|v| v.as_str()) {
        Some(s) if !s.trim().is_empty() => Ok(s),
        _ => Err(SubagentError::BadArgs(format!("missing required '{key}' (string)"))),
    }
}

/// "Nothing" is not an actionable tool result for the parent model.
pub(crate) fn non_empty(result: String) -> String {
    if result.trim().is_empty() { "subagent returned no text".to_string() } else { result }
}

/// How to configure one child agent run.
pub(crate) struct ChildSpec {
    /// Shown in `SubagentStarted.task`.
    pub task_label: String,
    /// The user message driving the child's single headless turn.
    pub input: String,
    pub read_only: bool,
    pub max_turns: u32,
}

pub(crate) const READ_ONLY_MODE: &str = "read_only";

/// The read-only posture for helper children: advertised tools narrow to
/// `ReadOnly` each hop, and the gate denies anything else with a corrective
/// message (a stray mutating call never reaches the permission layer).
pub(crate) struct ReadOnlyHelperMode;

#[async_trait::async_trait]
impl Mode for ReadOnlyHelperMode {
    fn name(&self) -> &str {
        READ_ONLY_MODE
    }

    fn prompt_fragment(&self) -> Option<String> {
        Some(
            "You are a read-only helper: gather information and report back. Do not modify anything."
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
                    "{} is not available to this read-only helper; report your findings instead.",
                    call.name
                ),
            }
        }
    }
}

/// Run one child agent to completion: Started/Finished bracketing on the
/// parent sink, full event forwarding through `events.nested(child_id)`,
/// guaranteed shutdown. Shared by every built-in strategy.
pub(crate) async fn run_child(
    ctx: &SubagentCtx,
    spec: ChildSpec,
) -> Result<(String, TokenUsage), SubagentError> {
    let child_id = ctx.next_child_id();
    let depth = ctx.depth + 1;
    ctx.events.emit(AgentEvent::SubagentStarted {
        agent: child_id.clone(),
        task: spec.task_label.clone(),
        depth,
    });

    // Close the Started bracket even when setup fails, so frontends never
    // render a permanently-open subagent node.
    let finish_failed = |e: &SubagentError| {
        ctx.events.emit(AgentEvent::SubagentFinished {
            agent: child_id.clone(),
            result_preview: format!("[failed: {e}]"),
        });
    };

    let mut builder = match ctx.spawner.child(child_id.clone(), depth) {
        Ok(b) => b,
        Err(e) => {
            finish_failed(&e);
            return Err(e);
        }
    };
    if spec.read_only {
        let mut modes = ModeRegistry::new();
        modes.register(Arc::new(ReadOnlyHelperMode));
        builder = builder.modes(modes);
    }
    let (max_turns, read_only) = (spec.max_turns, spec.read_only);
    builder = builder.config_patch(move |c: &mut AgentConfig| {
        c.max_tool_turns = max_turns;
        // The parent's system prompt template is already inherited via the
        // spawner's base config; only the mode posture changes here.
        c.initial_mode = if read_only { READ_ONLY_MODE } else { "build" }.to_string();
    });
    // Permissions intentionally stay at the builder's AutoApprove default:
    // the parent's approval of spawn_agent is the consent boundary.
    let agent = match builder.build() {
        Ok(a) => a,
        Err(e) => {
            let e = SubagentError::Build(e);
            finish_failed(&e);
            return Err(e);
        }
    };

    let handle = agent.spawn();
    let forwarder = forward_events(&handle, ctx.events.nested(child_id.clone()));
    let run = handle.run_to_completion(spec.input, ctx.cancel.child_token()).await;
    // Shutdown drops every event sender; the forwarder then drains and ends.
    let _ = handle.shutdown().await;
    let _ = forwarder.await;

    match run {
        Ok(outcome) => {
            ctx.events.emit(AgentEvent::SubagentFinished {
                agent: child_id,
                result_preview: outcome.final_text.chars().take(200).collect(),
            });
            Ok((outcome.final_text, outcome.usage))
        }
        Err(e) => {
            let e = SubagentError::Agent(e.to_string());
            finish_failed(&e);
            Err(e)
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;

    use serde_json::json;
    use tokio::sync::broadcast;
    use tokio_util::sync::CancellationToken;

    use crate::agent::handle::{EVENT_CAPACITY, EventSink, Shared};
    use crate::config::AgentConfig;
    use crate::protocol::{AgentId, SessionEvent};
    use crate::subagent::AgentSpawner;
    use crate::testing::{PassthroughExtractor, StubProvider, test_profile};
    use crate::tool::ToolRegistry;

    /// A SubagentCtx over a StubProvider — enough for everything that does
    /// not need a live agent loop (run.rs is implemented in parallel).
    pub(crate) fn sub_ctx(
        depth: u8,
        max_depth: u8,
    ) -> (SubagentCtx, broadcast::Receiver<SessionEvent>) {
        let spawner = AgentSpawner::new(
            Arc::new(StubProvider::new()),
            ToolRegistry::new(),
            vec![Arc::new(PassthroughExtractor)],
            AgentConfig::new(test_profile(), PathBuf::from(".")),
            max_depth,
        );
        let shared = Arc::new(Shared::new());
        let (tx, rx) = broadcast::channel(EVENT_CAPACITY);
        let sink = EventSink::new(shared, tx);
        (
            SubagentCtx {
                spawner,
                events: sink,
                cancel: CancellationToken::new(),
                depth,
                parent: AgentId::main(),
            },
            rx,
        )
    }

    #[test]
    fn spec_is_flat_and_compact() {
        let spec = OneShotSubagent.tool_spec();
        assert_eq!(spec.name, "spawn_agent");
        assert!(!spec.description.contains('\n'), "one sentence only");
        assert!(spec.description.ends_with('.'));
        assert_eq!(spec.parameters["required"], json!(["task"]));
        let props = spec.parameters["properties"].as_object().expect("properties");
        assert!(props.len() <= 4, "flat schema, <=4 params");
        for (_, p) in props {
            assert!(
                matches!(p["type"].as_str(), Some("string" | "integer" | "boolean")),
                "scalar params only"
            );
        }
    }

    #[tokio::test]
    async fn missing_task_is_bad_args() {
        let (ctx, _rx) = sub_ctx(0, 2);
        let err = OneShotSubagent.run(json!({}), &ctx).await.unwrap_err();
        match err {
            SubagentError::BadArgs(msg) => assert!(msg.contains("task"), "{msg}"),
            other => panic!("expected BadArgs, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn blank_task_is_bad_args() {
        let (ctx, _rx) = sub_ctx(0, 2);
        let err = OneShotSubagent.run(json!({"task": "  "}), &ctx).await.unwrap_err();
        assert!(matches!(err, SubagentError::BadArgs(_)));
    }

    #[tokio::test]
    async fn depth_exceeded_propagates() {
        // Caller already at max depth: the child would be one too deep.
        let (ctx, mut rx) = sub_ctx(2, 2);
        let err = OneShotSubagent.run(json!({"task": "look around"}), &ctx).await.unwrap_err();
        assert!(matches!(err, SubagentError::DepthExceeded(2)), "{err}");
        // The Started bracket is closed by a failure Finished.
        let mut started = false;
        let mut finished = false;
        while let Ok(ev) = rx.try_recv() {
            match ev.event {
                AgentEvent::SubagentStarted { depth, .. } => {
                    assert_eq!(depth, 3);
                    started = true;
                }
                AgentEvent::SubagentFinished { result_preview, .. } => {
                    assert!(result_preview.contains("failed"), "{result_preview}");
                    finished = true;
                }
                _ => {}
            }
        }
        assert!(started && finished);
    }

    #[test]
    fn read_only_helper_mode_filters_to_read_only() {
        use crate::testing::FnTool;
        use crate::tool::{ToolEffect, ToolOutput};
        let mut reg = ToolRegistry::new();
        let schema = json!({"type": "object", "properties": {}});
        reg.register(FnTool::new("reader", "Read.", ToolEffect::ReadOnly, schema.clone(), |_| {
            Ok(ToolOutput::ok("r"))
        }));
        reg.register(FnTool::new("writer", "Write.", ToolEffect::Mutating, schema, |_| {
            Ok(ToolOutput::ok("w"))
        }));
        let filtered = ReadOnlyHelperMode.filter_tools(&reg);
        assert_eq!(filtered.names(), vec!["reader".to_string()]);
    }
}
