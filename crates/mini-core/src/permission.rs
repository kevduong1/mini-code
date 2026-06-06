//! Permission policies: who may run what, and when to ask the human.
//!
//! Policies never touch UI — they return `Ask` and the agent loop owns the
//! human round-trip (`ApprovalRequested` event ↔ `Approve` command).

use std::path::PathBuf;

use crate::protocol::ApprovalDecision;
use crate::tool::ToolEffect;
use crate::types::ToolCall;

#[derive(Debug, Clone)]
pub enum PermissionDecision {
    Allow,
    /// Refuse; `reason` becomes the tool result text the model sees.
    Deny { reason: String },
    /// Ask the human; `reason` is shown in the approval prompt.
    Ask { reason: String },
}

#[derive(Debug, Clone)]
pub struct PolicyCtx {
    pub cwd: PathBuf,
    /// Active mode name.
    pub mode: String,
}

#[async_trait::async_trait]
pub trait PermissionPolicy: Send + Sync {
    fn name(&self) -> &str;

    async fn check(
        &self,
        call: &ToolCall,
        effect: ToolEffect,
        ctx: &PolicyCtx,
    ) -> PermissionDecision;

    /// Observe the human's decision (e.g. learn `ApproveSession` allowlist
    /// entries). Called after every resolved approval.
    fn record(&self, _call: &ToolCall, _decision: &ApprovalDecision) {}
}
