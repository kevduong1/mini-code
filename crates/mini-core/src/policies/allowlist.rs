//! Rule-based allowlist policy.
//!
//! Behavior (contract):
//! - Rules look like `"bash(git status*)"`, `"edit_file(src/**)"`, or a bare
//!   tool name (`"read_file"` = allow every call to it). The parenthesized
//!   pattern is a glob (globset) matched against: bash -> the `cmd` arg;
//!   path-arg tools -> the `path` arg; otherwise the JSON-serialized args.
//! - A matching rule -> Allow. No match -> Ask, never Deny — the human can
//!   still approve interactively, and `ApproveSession` learns the call's
//!   signature exactly like `AskForMutations`.
//! - [`AllowlistPolicy::parse`] reports bad globs naming the offending rule.

use std::collections::HashSet;
use std::sync::Mutex;

use globset::{Glob, GlobMatcher};

use super::ask_mutations::call_signature;
use crate::permission::{PermissionDecision, PermissionPolicy, PolicyCtx};
use crate::protocol::ApprovalDecision;
use crate::tool::ToolEffect;
use crate::types::ToolCall;

struct Rule {
    tool: String,
    /// `None` = bare tool name: every call to `tool` is allowed.
    pattern: Option<GlobMatcher>,
}

pub struct AllowlistPolicy {
    rules: Vec<Rule>,
    /// Signatures learned from `ApproveSession` decisions.
    session_allow: Mutex<HashSet<String>>,
}

impl AllowlistPolicy {
    /// Compile `rules`; the error names the rule that failed so the user can
    /// fix their config.
    pub fn parse(rules: &[String]) -> Result<Self, String> {
        let mut compiled = Vec::with_capacity(rules.len());
        for raw in rules {
            let raw = raw.trim();
            if raw.is_empty() {
                continue;
            }
            let rule = match raw.split_once('(') {
                Some((tool, rest)) => {
                    let pattern = rest.strip_suffix(')').ok_or_else(|| {
                        format!("bad allowlist rule '{raw}': missing closing ')'")
                    })?;
                    let matcher = Glob::new(pattern)
                        .map_err(|e| format!("bad glob in allowlist rule '{raw}': {e}"))?
                        .compile_matcher();
                    Rule { tool: tool.trim().to_string(), pattern: Some(matcher) }
                }
                None => Rule { tool: raw.to_string(), pattern: None },
            };
            compiled.push(rule);
        }
        Ok(Self { rules: compiled, session_allow: Mutex::new(HashSet::new()) })
    }
}

/// What rule patterns match against, per tool family.
fn match_target(call: &ToolCall) -> String {
    if call.name == "bash" {
        if let Some(cmd) = call.arguments.get("cmd").and_then(|v| v.as_str()) {
            return cmd.to_string();
        }
    } else if let Some(path) = call.arguments.get("path").and_then(|v| v.as_str()) {
        return path.to_string();
    }
    call.arguments.to_string()
}

#[async_trait::async_trait]
impl PermissionPolicy for AllowlistPolicy {
    fn name(&self) -> &str {
        "allowlist"
    }

    async fn check(
        &self,
        call: &ToolCall,
        _effect: ToolEffect,
        _ctx: &PolicyCtx,
    ) -> PermissionDecision {
        let target = match_target(call);
        for rule in self.rules.iter().filter(|r| r.tool == call.name) {
            match &rule.pattern {
                None => return PermissionDecision::Allow,
                Some(m) if m.is_match(&target) => return PermissionDecision::Allow,
                _ => {}
            }
        }
        if self
            .session_allow
            .lock()
            .expect("session allowlist lock")
            .contains(&call_signature(call))
        {
            return PermissionDecision::Allow;
        }
        // Compact preview so the approval prompt stays readable.
        let preview: String = target.chars().take(80).collect();
        PermissionDecision::Ask {
            reason: format!("no allowlist rule covers {}({preview})", call.name),
        }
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

    fn policy(rules: &[&str]) -> AllowlistPolicy {
        let rules: Vec<String> = rules.iter().map(|s| s.to_string()).collect();
        AllowlistPolicy::parse(&rules).expect("valid rules")
    }

    #[tokio::test]
    async fn bash_glob_matches_command_prefix() {
        let p = policy(&["bash(git status*)"]);
        let allowed = call("bash", json!({"cmd": "git status --short"}));
        assert!(matches!(
            p.check(&allowed, ToolEffect::Execute, &ctx()).await,
            PermissionDecision::Allow
        ));
        let exact = call("bash", json!({"cmd": "git status"}));
        assert!(matches!(
            p.check(&exact, ToolEffect::Execute, &ctx()).await,
            PermissionDecision::Allow
        ));
        let denied = call("bash", json!({"cmd": "git push"}));
        assert!(matches!(
            p.check(&denied, ToolEffect::Execute, &ctx()).await,
            PermissionDecision::Ask { .. }
        ));
    }

    #[tokio::test]
    async fn path_glob_matches_file_tools() {
        let p = policy(&["edit_file(src/**)"]);
        let inside = call("edit_file", json!({"path": "src/agent/run.rs"}));
        assert!(matches!(
            p.check(&inside, ToolEffect::Mutating, &ctx()).await,
            PermissionDecision::Allow
        ));
        let outside = call("edit_file", json!({"path": "tests/x.rs"}));
        assert!(matches!(
            p.check(&outside, ToolEffect::Mutating, &ctx()).await,
            PermissionDecision::Ask { .. }
        ));
    }

    #[tokio::test]
    async fn bare_tool_name_allows_all_calls() {
        let p = policy(&["read_file"]);
        let c = call("read_file", json!({"path": "anything/at/all.rs"}));
        assert!(matches!(
            p.check(&c, ToolEffect::ReadOnly, &ctx()).await,
            PermissionDecision::Allow
        ));
    }

    #[tokio::test]
    async fn rule_only_applies_to_its_tool() {
        let p = policy(&["bash(git*)"]);
        let c = call("write_file", json!({"path": "git", "content": ""}));
        assert!(matches!(
            p.check(&c, ToolEffect::Mutating, &ctx()).await,
            PermissionDecision::Ask { .. }
        ));
    }

    #[tokio::test]
    async fn no_match_asks_never_denies() {
        let p = policy(&[]);
        let c = call("bash", json!({"cmd": "rm -rf /"}));
        match p.check(&c, ToolEffect::Execute, &ctx()).await {
            PermissionDecision::Ask { reason } => assert!(reason.contains("bash"), "{reason}"),
            other => panic!("expected Ask, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn approve_session_learns() {
        let p = policy(&[]);
        let c = call("bash", json!({"cmd": "cargo test"}));
        assert!(matches!(
            p.check(&c, ToolEffect::Execute, &ctx()).await,
            PermissionDecision::Ask { .. }
        ));
        p.record(&c, &ApprovalDecision::ApproveSession);
        let again = call("bash", json!({"cmd": "cargo check"}));
        assert!(matches!(
            p.check(&again, ToolEffect::Execute, &ctx()).await,
            PermissionDecision::Allow
        ));
    }

    #[test]
    fn bad_glob_reports_the_rule() {
        let err = AllowlistPolicy::parse(&["bash([)".to_string()]).map(|_| ()).unwrap_err();
        assert!(err.contains("bash([)"), "{err}");
    }

    #[test]
    fn missing_close_paren_reports_the_rule() {
        let err =
            AllowlistPolicy::parse(&["bash(git status*".to_string()]).map(|_| ()).unwrap_err();
        assert!(err.contains("bash(git status*"), "{err}");
        assert!(err.contains(')'), "{err}");
    }

    #[test]
    fn empty_rules_are_skipped() {
        let p = AllowlistPolicy::parse(&["  ".to_string(), "ls".to_string()]).expect("parses");
        assert_eq!(p.rules.len(), 1);
    }
}
