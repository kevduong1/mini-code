//! Approve everything (`--yolo`, subagents, evals).

use crate::permission::{PermissionDecision, PermissionPolicy, PolicyCtx};
use crate::tool::ToolEffect;
use crate::types::ToolCall;

pub struct AutoApprove;

#[async_trait::async_trait]
impl PermissionPolicy for AutoApprove {
    fn name(&self) -> &str {
        "auto"
    }

    async fn check(
        &self,
        _call: &ToolCall,
        _effect: ToolEffect,
        _ctx: &PolicyCtx,
    ) -> PermissionDecision {
        PermissionDecision::Allow
    }
}
