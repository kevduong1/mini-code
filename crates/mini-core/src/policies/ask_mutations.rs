//! The default interactive policy. (WP7)
//!
//! Contract:
//! - `check`: `ReadOnly` -> Allow. `Mutating`/`Execute` -> Ask, with a
//!   reason naming the effect ("wants to run a shell command", "wants to
//!   modify <path>").
//! - Session learning via `record`: an `ApproveSession` decision adds the
//!   call's signature to an interior allowlist (Mutex<HashSet>); subsequent
//!   identical signatures Allow without asking. Signature: tool name plus,
//!   for bash, the first word of `cmd`; for file tools, the `path` arg.

use crate::permission::{PermissionDecision, PermissionPolicy, PolicyCtx};
use crate::protocol::ApprovalDecision;
use crate::tool::ToolEffect;
use crate::types::ToolCall;

#[derive(Default)]
pub struct AskForMutations {
    // WP7: interior session allowlist.
}

impl AskForMutations {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait::async_trait]
impl PermissionPolicy for AskForMutations {
    fn name(&self) -> &str {
        "ask"
    }

    async fn check(
        &self,
        call: &ToolCall,
        effect: ToolEffect,
        ctx: &PolicyCtx,
    ) -> PermissionDecision {
        let _ = (call, effect, ctx);
        unimplemented!("WP7: ask-for-mutations policy")
    }

    fn record(&self, call: &ToolCall, decision: &ApprovalDecision) {
        let _ = (call, decision);
        unimplemented!("WP7: ask-for-mutations policy")
    }
}
