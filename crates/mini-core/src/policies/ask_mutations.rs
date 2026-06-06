//! The default interactive policy: read-only runs free, everything else
//! asks the human — once per learned signature.
//!
//! Behavior (contract):
//! - `check`: `ReadOnly` -> Allow. `Mutating`/`Execute` -> Ask, with a
//!   reason naming the effect ("wants to run a shell command", "wants to
//!   modify <path>").
//! - Session learning via `record`: an `ApproveSession` decision adds the
//!   call's signature to an interior allowlist; later calls with the same
//!   signature Allow without asking. Signature granularity: tool name plus,
//!   for bash, the first word of `cmd`; for path-arg tools, the `path` arg;
//!   otherwise the tool name alone.

use std::collections::HashSet;
use std::sync::Mutex;

use crate::permission::{PermissionDecision, PermissionPolicy, PolicyCtx};
use crate::protocol::ApprovalDecision;
use crate::tool::ToolEffect;
use crate::types::ToolCall;

#[derive(Default)]
pub struct AskForMutations {
    /// Signatures the human blessed for the rest of the session.
    session_allow: Mutex<HashSet<String>>,
}

impl AskForMutations {
    pub fn new() -> Self {
        Self::default()
    }
}

/// The session-learning granularity, shared with `AllowlistPolicy`:
/// `bash:<first word of cmd>`, `<tool>:<path>`, or the bare tool name.
pub(crate) fn call_signature(call: &ToolCall) -> String {
    if call.name == "bash" {
        let first = call
            .arguments
            .get("cmd")
            .and_then(|v| v.as_str())
            .and_then(|c| c.split_whitespace().next())
            .unwrap_or("");
        return format!("bash:{first}");
    }
    if let Some(path) = call.arguments.get("path").and_then(|v| v.as_str()) {
        return format!("{}:{path}", call.name);
    }
    call.name.clone()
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
        _ctx: &PolicyCtx,
    ) -> PermissionDecision {
        if effect == ToolEffect::ReadOnly {
            return PermissionDecision::Allow;
        }
        if self
            .session_allow
            .lock()
            .expect("session allowlist lock")
            .contains(&call_signature(call))
        {
            return PermissionDecision::Allow;
        }
        let reason = match effect {
            ToolEffect::Mutating => match call.arguments.get("path").and_then(|v| v.as_str()) {
                Some(path) => format!("wants to modify {path}"),
                None => format!("wants to modify files ({})", call.name),
            },
            // Execute (bash, spawn_agent, ...).
            _ if call.name == "bash" => "wants to run a shell command".to_string(),
            _ => format!("wants to run {}", call.name),
        };
        PermissionDecision::Ask { reason }
    }

    fn record(&self, call: &ToolCall, decision: &ApprovalDecision) {
        if matches!(decision, ApprovalDecision::ApproveSession) {
            self.session_allow
                .lock()
                .expect("session allowlist lock")
                .insert(call_signature(call));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn ctx() -> PolicyCtx {
        PolicyCtx { cwd: PathBuf::from("."), mode: "build".into() }
    }

    fn call(name: &str, args: serde_json::Value) -> ToolCall {
        ToolCall { id: "c1".into(), name: name.into(), arguments: args }
    }

    #[tokio::test]
    async fn read_only_allows() {
        let p = AskForMutations::new();
        let d = p.check(&call("read_file", json!({"path": "a.rs"})), ToolEffect::ReadOnly, &ctx())
            .await;
        assert!(matches!(d, PermissionDecision::Allow));
    }

    #[tokio::test]
    async fn mutating_asks_naming_the_path() {
        let p = AskForMutations::new();
        let d = p
            .check(&call("edit_file", json!({"path": "src/a.rs"})), ToolEffect::Mutating, &ctx())
            .await;
        match d {
            PermissionDecision::Ask { reason } => {
                assert!(reason.contains("src/a.rs"), "{reason}")
            }
            other => panic!("expected Ask, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn execute_bash_asks() {
        let p = AskForMutations::new();
        let d = p
            .check(&call("bash", json!({"cmd": "rm -rf /tmp/x"})), ToolEffect::Execute, &ctx())
            .await;
        match d {
            PermissionDecision::Ask { reason } => {
                assert!(reason.contains("shell command"), "{reason}")
            }
            other => panic!("expected Ask, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn approve_session_learns_the_signature() {
        let p = AskForMutations::new();
        let c = call("bash", json!({"cmd": "git status --short"}));
        assert!(matches!(
            p.check(&c, ToolEffect::Execute, &ctx()).await,
            PermissionDecision::Ask { .. }
        ));
        p.record(&c, &ApprovalDecision::ApproveSession);
        // Same first word ("git") -> allowed without asking.
        let again = call("bash", json!({"cmd": "git log -1"}));
        assert!(matches!(
            p.check(&again, ToolEffect::Execute, &ctx()).await,
            PermissionDecision::Allow
        ));
        // Different first word -> still asks.
        let other = call("bash", json!({"cmd": "cargo build"}));
        assert!(matches!(
            p.check(&other, ToolEffect::Execute, &ctx()).await,
            PermissionDecision::Ask { .. }
        ));
    }

    #[tokio::test]
    async fn plain_approve_does_not_learn() {
        let p = AskForMutations::new();
        let c = call("write_file", json!({"path": "a.rs", "content": "x"}));
        p.record(&c, &ApprovalDecision::Approve);
        assert!(matches!(
            p.check(&c, ToolEffect::Mutating, &ctx()).await,
            PermissionDecision::Ask { .. }
        ));
    }

    #[tokio::test]
    async fn path_signature_is_per_path() {
        let p = AskForMutations::new();
        let a = call("write_file", json!({"path": "a.rs", "content": "x"}));
        p.record(&a, &ApprovalDecision::ApproveSession);
        assert!(matches!(
            p.check(&a, ToolEffect::Mutating, &ctx()).await,
            PermissionDecision::Allow
        ));
        let b = call("write_file", json!({"path": "b.rs", "content": "x"}));
        assert!(matches!(
            p.check(&b, ToolEffect::Mutating, &ctx()).await,
            PermissionDecision::Ask { .. }
        ));
    }
}
