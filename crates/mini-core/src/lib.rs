//! # mini-core
//!
//! The embeddable heart of **mini-code**, a coding-agent harness tuned for
//! small models. No HTTP, no terminal, no filesystem opinions — those live
//! in `mini-provider-openai`, `mini-tui`/embedding frontends, and
//! `mini-tools` respectively.
//!
//! ## Shape
//! - [`protocol`]: the serde-only event/command/snapshot contract every
//!   frontend consumes (additive-only, snapshot-tested).
//! - [`agent`]: the session — builder, router/runner tasks, turn loop.
//! - Extension traits, each "implement + register one line":
//!   [`tool::Tool`], [`provider::Provider`], [`mode::Mode`],
//!   [`permission::PermissionPolicy`], [`subagent::SubagentStrategy`],
//!   [`extract::ToolCallExtractor`].
//! - Built-ins under [`modes`], [`policies`], [`subagents`], [`extractors`].
//!
//! ## Embedding (what the TUI does, and your frontend will do)
//! ```ignore
//! let agent = Agent::builder()
//!     .provider(provider).tools(tools).extractors(chain)
//!     .config(AgentConfig::new(profile, cwd))
//!     .build()?;
//! let handle = agent.spawn();
//! let mut events = handle.subscribe();          // render these
//! handle.commands.send(AgentCommand::UserMessage { text }).await?;
//! // on RecvError::Lagged: handle.snapshot() and resume from snapshot.seq
//! ```

pub mod agent;
pub mod config;
pub mod extract;
pub mod extractors;
pub mod mode;
pub mod modes;
pub mod permission;
pub mod policies;
pub mod prompt;
pub mod protocol;
pub mod provider;
pub mod session_store;
pub mod slash;
pub mod subagent;
pub mod subagents;
pub mod testing;
pub mod tool;
pub mod types;

pub use agent::context::ContextPolicy;
pub use agent::transcript::Transcript;
pub use agent::{Agent, AgentBuilder, AgentError, AgentHandle, BuildError, EventSink, TurnOutcome};
pub use config::{AgentConfig, Config, ModelProfile};
pub use extract::{Extracted, RawAssistantOutput, RawToolCall, ToolCallExtractor, repair_json};
pub use mode::{Asker, GateDecision, Mode, ModeCtx, ModeRegistry, ModeTransition};
pub use permission::{PermissionDecision, PermissionPolicy, PolicyCtx};
pub use prompt::{DEFAULT_SYSTEM_PROMPT, PromptTemplate};
pub use protocol::{
    AgentCommand, AgentEvent, AgentId, ApprovalDecision, ApprovalId, SessionEvent,
    SessionSnapshot, TranscriptCell, TurnEndReason, TurnId,
};
pub use provider::{
    CompletionRequest, DeltaStream, Provider, ProviderError, StreamDelta, ToolCallDelta,
};
pub use session_store::{SavedSession, SessionMeta, StoreError};
pub use subagent::{
    AgentSpawner, SubagentCtx, SubagentError, SubagentOutcome, SubagentStrategy, forward_events,
};
pub use tool::{
    OutputLimits, Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolRegistry, ToolSpec,
};
pub use types::{FinishReason, Message, TokenUsage, ToolCall};
