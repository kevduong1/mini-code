//! Rule-based allowlist policy. (WP7)
//!
//! Contract:
//! - Rules like `"bash(git status*)"`, `"edit_file(src/**)"`, `"read_file"`
//!   (bare tool name = allow all calls to it). The parenthesized pattern is
//!   a glob (globset) matched against: bash -> the `cmd` arg; file tools ->
//!   the `path` arg; otherwise the JSON-serialized args.
//! - Matching rule -> Allow; no match -> Ask (NOT Deny — the human can still
//!   approve interactively); `ApproveSession` learns like AskForMutations.
//! - `AllowlistPolicy::parse(rules: &[String]) -> Result<Self, String>`
//!   reports bad globs by rule text.

use crate::permission::{PermissionDecision, PermissionPolicy, PolicyCtx};
use crate::protocol::ApprovalDecision;
use crate::tool::ToolEffect;
use crate::types::ToolCall;

pub struct AllowlistPolicy {
    // WP7: compiled rules + session allowlist.
}

impl AllowlistPolicy {
    pub fn parse(rules: &[String]) -> Result<Self, String> {
        let _ = rules;
        unimplemented!("WP7: allowlist policy")
    }
}

#[async_trait::async_trait]
impl PermissionPolicy for AllowlistPolicy {
    fn name(&self) -> &str {
        "allowlist"
    }

    async fn check(
        &self,
        call: &ToolCall,
        effect: ToolEffect,
        ctx: &PolicyCtx,
    ) -> PermissionDecision {
        let _ = (call, effect, ctx);
        unimplemented!("WP7: allowlist policy")
    }

    fn record(&self, call: &ToolCall, decision: &ApprovalDecision) {
        let _ = (call, decision);
        unimplemented!("WP7: allowlist policy")
    }
}
