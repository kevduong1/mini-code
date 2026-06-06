//! Stable identifiers used across the protocol.

use serde::{Deserialize, Serialize};

/// Monotonic id for one user-initiated turn (one user message and everything
/// that happens until `TurnFinished`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TurnId(pub u64);

/// Id for one pending human interaction (tool approval or mode question).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ApprovalId(pub u64);

/// Human-readable agent identity: `"main"`, `"sub-1"`, `"sub-1.2"`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AgentId(pub String);

impl AgentId {
    pub fn main() -> Self {
        AgentId("main".to_string())
    }

    /// Child id: `"main"` -> `"sub-1"`, `"sub-1"` -> `"sub-1.2"`.
    pub fn child(&self, n: u64) -> Self {
        if self.0 == "main" {
            AgentId(format!("sub-{n}"))
        } else {
            AgentId(format!("{}.{n}", self.0))
        }
    }
}

impl std::fmt::Display for AgentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::fmt::Display for TurnId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "turn-{}", self.0)
    }
}
