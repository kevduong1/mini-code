//! The agent: builder, spawn wiring, and the public face of a session.
//!
//! `agent/run.rs` holds the turn loop (the heart); `agent/handle.rs` holds
//! the router + plumbing. Everything here is wiring.

pub mod assemble;
pub(crate) mod compact;
pub mod context;
pub mod handle;
pub(crate) mod run;
pub mod transcript;

use std::sync::{Arc, Mutex};

use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

use crate::config::AgentConfig;
use crate::extract::ToolCallExtractor;
use crate::mode::ModeRegistry;
use crate::modes::BuildMode;
use crate::permission::PermissionPolicy;
use crate::policies::AutoApprove;
use crate::provider::Provider;
use crate::tool::ToolRegistry;

pub use handle::{AgentError, AgentHandle, EventSink, TurnOutcome};

#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error("an Agent needs a provider")]
    MissingProvider,
    #[error("an Agent needs a config (AgentConfig::new(profile, cwd))")]
    MissingConfig,
    #[error("an Agent needs at least one tool-call extractor (e.g. NativeExtractor)")]
    NoExtractors,
    #[error("initial mode '{0}' is not registered")]
    UnknownMode(String),
}

#[derive(Default)]
pub struct AgentBuilder {
    provider: Option<Arc<dyn Provider>>,
    tools: ToolRegistry,
    modes: ModeRegistry,
    permissions: Option<Arc<dyn PermissionPolicy>>,
    extractors: Vec<Arc<dyn ToolCallExtractor>>,
    config: Option<AgentConfig>,
}

impl AgentBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn provider(mut self, p: Arc<dyn Provider>) -> Self {
        self.provider = Some(p);
        self
    }

    pub fn tools(mut self, reg: ToolRegistry) -> Self {
        self.tools = reg;
        self
    }

    pub fn modes(mut self, reg: ModeRegistry) -> Self {
        self.modes = reg;
        self
    }

    pub fn permissions(mut self, p: Arc<dyn PermissionPolicy>) -> Self {
        self.permissions = Some(p);
        self
    }

    /// Extractor chain; order = priority (first claimant wins).
    pub fn extractors(mut self, chain: Vec<Arc<dyn ToolCallExtractor>>) -> Self {
        self.extractors = chain;
        self
    }

    pub fn config(mut self, cfg: AgentConfig) -> Self {
        self.config = Some(cfg);
        self
    }

    /// Tweak the config in place — subagent ergonomics
    /// (`builder.config_patch(|c| c.max_tool_turns = 12)`).
    pub fn config_patch(mut self, f: impl FnOnce(&mut AgentConfig)) -> Self {
        if let Some(cfg) = &mut self.config {
            f(cfg);
        }
        self
    }

    pub fn build(self) -> Result<Agent, BuildError> {
        let provider = self.provider.ok_or(BuildError::MissingProvider)?;
        let config = self.config.ok_or(BuildError::MissingConfig)?;
        if self.extractors.is_empty() {
            return Err(BuildError::NoExtractors);
        }
        let mut modes = self.modes;
        if modes.is_empty() {
            modes.register(Arc::new(BuildMode));
        }
        if modes.get(&config.initial_mode).is_none() {
            return Err(BuildError::UnknownMode(config.initial_mode.clone()));
        }
        // Default to auto-approve: the right default for embedded/subagent
        // use. The CLI always sets an explicit interactive policy.
        let permissions = self.permissions.unwrap_or_else(|| Arc::new(AutoApprove));
        Ok(Agent {
            provider,
            tools: self.tools,
            modes,
            permissions,
            extractors: self.extractors,
            config,
        })
    }
}

/// A fully built, not-yet-running agent.
pub struct Agent {
    provider: Arc<dyn Provider>,
    tools: ToolRegistry,
    modes: ModeRegistry,
    permissions: Arc<dyn PermissionPolicy>,
    extractors: Vec<Arc<dyn ToolCallExtractor>>,
    config: AgentConfig,
}

/// Everything the runner task needs (handed to `run::runner_task`).
pub(crate) struct RunnerParts {
    pub provider: Arc<dyn Provider>,
    pub tools: ToolRegistry,
    pub modes: ModeRegistry,
    pub permissions: Arc<dyn PermissionPolicy>,
    pub extractors: Vec<Arc<dyn ToolCallExtractor>>,
    pub config: AgentConfig,
    pub shared: Arc<handle::Shared>,
    pub sink: EventSink,
    pub rx: mpsc::UnboundedReceiver<handle::RunnerMsg>,
    pub session_cancel: CancellationToken,
}

impl Agent {
    pub fn builder() -> AgentBuilder {
        AgentBuilder::new()
    }

    /// Start the session tasks (router + runner) and return the handle.
    pub fn spawn(self) -> AgentHandle {
        let (cmd_tx, cmd_rx) = mpsc::channel(handle::COMMAND_CAPACITY);
        // Unbounded on purpose: the router forwards user messages / mode
        // switches here and MUST NOT block on a full queue — if it did, it
        // could no longer process Cancel/Approve/Answer, wedging a turn that
        // is parked on an approval or a long tool. User-paced input can't
        // realistically flood this.
        let (runner_tx, runner_rx) = mpsc::unbounded_channel();
        let (events_tx, _) = broadcast::channel(handle::EVENT_CAPACITY);
        let shared = Arc::new(handle::Shared::new());
        let sink = EventSink::new(shared.clone(), events_tx.clone());
        let session_cancel = CancellationToken::new();

        let router = tokio::spawn(handle::router_task(
            cmd_rx,
            shared.clone(),
            sink.clone(),
            runner_tx,
            session_cancel.clone(),
        ));
        let runner = tokio::spawn(run::runner_task(RunnerParts {
            provider: self.provider,
            tools: self.tools,
            modes: self.modes,
            permissions: self.permissions,
            extractors: self.extractors,
            config: self.config,
            shared: shared.clone(),
            sink,
            rx: runner_rx,
            session_cancel,
        }));

        AgentHandle {
            commands: cmd_tx,
            shared,
            events_tx,
            tasks: Arc::new(Mutex::new(vec![router, runner])),
        }
    }
}
