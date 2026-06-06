//! Subagent strategies: the pluggable layer for subagent experiments.
//!
//! The strategy OWNS the `spawn_agent` tool schema — experimenting with a
//! different model-facing interface (different params, supervision styles,
//! parallel fan-out) never touches the tool plumbing or the agent loop.
//!
//! Event nesting convention: `SubagentCtx::events` is the PARENT agent's
//! sink. A strategy should
//!   1. emit `SubagentStarted` on the parent sink,
//!   2. forward the child's events through `events.nested(child_id)`
//!      (see [`forward_events`]) so frontends render full trees,
//!   3. emit `SubagentFinished` on the parent sink.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio_util::sync::CancellationToken;

use crate::agent::handle::{AgentHandle, EventSink};
use crate::agent::{AgentBuilder, BuildError};
use crate::config::AgentConfig;
use crate::extract::ToolCallExtractor;
use crate::protocol::AgentId;
use crate::provider::Provider;
use crate::tool::{ToolRegistry, ToolSpec};
use crate::types::TokenUsage;

#[derive(Debug, Clone)]
pub struct SubagentOutcome {
    /// Final answer returned to the parent as the tool result.
    pub result: String,
    pub usage: TokenUsage,
}

#[derive(Debug, thiserror::Error)]
pub enum SubagentError {
    #[error("subagent depth limit ({0}) exceeded")]
    DepthExceeded(u8),
    #[error("bad spawn_agent arguments: {0}")]
    BadArgs(String),
    #[error("failed to build subagent: {0}")]
    Build(#[from] BuildError),
    #[error("subagent failed: {0}")]
    Agent(String),
}

/// Context handed to a strategy invocation.
pub struct SubagentCtx {
    pub spawner: AgentSpawner,
    /// The PARENT agent's event sink (see module docs for nesting).
    pub events: EventSink,
    pub cancel: CancellationToken,
    /// Nesting depth of the CALLING agent (0 = main).
    pub depth: u8,
    /// Id of the calling agent (children derive ids from it).
    pub parent: AgentId,
}

impl SubagentCtx {
    /// Allocate the next child id under `parent`.
    pub fn next_child_id(&self) -> AgentId {
        self.parent.child(self.spawner.next_child_ordinal())
    }
}

#[async_trait::async_trait]
pub trait SubagentStrategy: Send + Sync {
    fn name(&self) -> &str;

    /// The `spawn_agent` spec the PARENT model sees. Strategies own this.
    fn tool_spec(&self) -> ToolSpec;

    async fn run(
        &self,
        args: serde_json::Value,
        ctx: &SubagentCtx,
    ) -> Result<SubagentOutcome, SubagentError>;
}

/// Cheap-clone factory for child agents, pre-loaded with the parent's
/// provider, base tools, extractors and config. Strategies narrow from there
/// (tool subsets, different prompts, lower turn budgets).
#[derive(Clone)]
pub struct AgentSpawner {
    inner: Arc<SpawnerInner>,
}

struct SpawnerInner {
    provider: Arc<dyn Provider>,
    tools: ToolRegistry,
    extractors: Vec<Arc<dyn ToolCallExtractor>>,
    base_config: AgentConfig,
    max_depth: u8,
    counter: AtomicU64,
}

impl AgentSpawner {
    pub fn new(
        provider: Arc<dyn Provider>,
        tools: ToolRegistry,
        extractors: Vec<Arc<dyn ToolCallExtractor>>,
        base_config: AgentConfig,
        max_depth: u8,
    ) -> Self {
        Self {
            inner: Arc::new(SpawnerInner {
                provider,
                tools,
                extractors,
                base_config,
                max_depth,
                counter: AtomicU64::new(0),
            }),
        }
    }

    /// A child `AgentBuilder` for agent `id` at `depth`. Fails when `depth`
    /// exceeds the configured maximum. Defaults: parent provider/profile,
    /// parent base tools, auto-approve permissions (the parent's approval of
    /// `spawn_agent` is the consent boundary) — narrow as needed.
    pub fn child(&self, id: AgentId, depth: u8) -> Result<AgentBuilder, SubagentError> {
        if depth > self.inner.max_depth {
            return Err(SubagentError::DepthExceeded(self.inner.max_depth));
        }
        let mut config = self.inner.base_config.clone();
        config.agent_id = id;
        config.depth = depth;
        Ok(AgentBuilder::new()
            .provider(self.inner.provider.clone())
            .tools(self.inner.tools.clone())
            .extractors(self.inner.extractors.clone())
            .config(config))
    }

    pub fn max_depth(&self) -> u8 {
        self.inner.max_depth
    }

    /// The parent's base tool registry, so a strategy can narrow a child's
    /// toolset with `spawner.base_tools().subset(&["read_file", "grep"])` and
    /// pass it to `builder.tools(...)`. (`spawn_agent` itself is never in this
    /// set — subagents can't recurse past `max_depth`.)
    pub fn base_tools(&self) -> &ToolRegistry {
        &self.inner.tools
    }

    pub(crate) fn next_child_ordinal(&self) -> u64 {
        self.inner.counter.fetch_add(1, Ordering::Relaxed) + 1
    }
}

/// Forward every event from a child agent into `sink` (which should already
/// be `parent_sink.nested(child_id)`). Returns when the child's event stream
/// closes. Spawn it alongside `run_to_completion`.
pub fn forward_events(handle: &AgentHandle, sink: EventSink) -> tokio::task::JoinHandle<()> {
    let mut rx = handle.subscribe();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => sink.emit(ev.event),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}
