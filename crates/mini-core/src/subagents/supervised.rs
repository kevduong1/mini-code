//! Supervised subagent: a worker child does the task, a read-only critic
//! child checks it against the caller's acceptance criterion, and a failing
//! verdict buys exactly one retry.
//!
//! Deliberately STRUCTURALLY different from one-shot (different schema,
//! multi-child orchestration) — living proof the `SubagentStrategy`
//! abstraction carries experimentation.
//!
//! Behavior (contract):
//! - `tool_spec`: still named "spawn_agent" (strategies swap, the parent
//!   model's world stays stable); schema `{task (required), acceptance
//!   (required)}` where `acceptance` is the checkable success criterion.
//! - `run`:
//!   1. WORKER child (full parent toolset — supervised work may mutate,
//!      12 turns) runs the task.
//!   2. CRITIC child (read-only, 6 turns) gets the task, the criterion and
//!      the worker's answer; must reply starting with `PASS` or
//!      `FAIL: <why>`. A verdict that is neither counts as a pass (a
//!      confused critic should not burn the retry).
//!   3. FAIL -> one retry: the worker re-runs with the critic's objection
//!      appended, then a second critic pass; the second answer is returned
//!      regardless, prefixed `[unverified: <why>]` if it still fails.
//!   4. Each child brackets with Started/Finished and forwards its events
//!      through a nested sink (see `run_child`); usage sums all children.

use super::one_shot::{ChildSpec, non_empty, required_str, run_child};
use crate::subagent::{SubagentCtx, SubagentError, SubagentOutcome, SubagentStrategy};
use crate::tool::ToolSpec;
use crate::types::TokenUsage;

pub struct SupervisedSubagent;

const WORKER_TURNS: u32 = 12;
const CRITIC_TURNS: u32 = 6;

#[async_trait::async_trait]
impl SubagentStrategy for SupervisedSubagent {
    fn name(&self) -> &str {
        "supervised"
    }

    fn tool_spec(&self) -> ToolSpec {
        ToolSpec {
            name: "spawn_agent".to_string(),
            description:
                "Delegate a task to a helper agent whose work is checked against your acceptance criterion."
                    .to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "What the helper should do."},
                    "acceptance": {"type": "string", "description": "How to check the work succeeded."}
                },
                "required": ["task", "acceptance"]
            }),
        }
    }

    async fn run(
        &self,
        args: serde_json::Value,
        ctx: &SubagentCtx,
    ) -> Result<SubagentOutcome, SubagentError> {
        let task = required_str(&args, "task")?;
        let acceptance = required_str(&args, "acceptance")?;
        let mut usage = TokenUsage::default();

        // Worker pass 1: full toolset, the work may mutate.
        let (answer, u) = run_child(
            ctx,
            ChildSpec {
                task_label: task.to_string(),
                input: task.to_string(),
                read_only: false,
                max_turns: WORKER_TURNS,
            },
        )
        .await?;
        usage.add(u);
        let answer = non_empty(answer);

        // Critic pass 1: read-only verification.
        let (verdict, u) = run_critic(ctx, task, acceptance, &answer).await?;
        usage.add(u);

        let why = match parse_verdict(&verdict) {
            Verdict::Fail(why) => why,
            // PASS — or critic noise; either way the answer stands.
            _ => return Ok(SubagentOutcome { result: answer, usage }),
        };

        // One retry with the objection appended, then a final verdict.
        let retry_input = format!("{task}\n\nA reviewer rejected your previous attempt: {why}");
        let (answer2, u) = run_child(
            ctx,
            ChildSpec {
                task_label: format!("retry: {}", preview(task)),
                input: retry_input,
                read_only: false,
                max_turns: WORKER_TURNS,
            },
        )
        .await?;
        usage.add(u);
        let answer2 = non_empty(answer2);

        let (verdict2, u) = run_critic(ctx, task, acceptance, &answer2).await?;
        usage.add(u);

        // Second answer returns regardless; an unresolved objection is
        // surfaced so the parent model knows the result is unvetted.
        let result = match parse_verdict(&verdict2) {
            Verdict::Fail(why2) => format!("[unverified: {why2}] {answer2}"),
            _ => answer2,
        };
        Ok(SubagentOutcome { result, usage })
    }
}

async fn run_critic(
    ctx: &SubagentCtx,
    task: &str,
    acceptance: &str,
    answer: &str,
) -> Result<(String, TokenUsage), SubagentError> {
    let input = format!(
        "You are reviewing another agent's work. Verify it with read-only tools.\n\
         Task: {task}\n\
         Acceptance criterion: {acceptance}\n\
         The agent's answer:\n{answer}\n\n\
         Reply starting with PASS if the work meets the criterion, or FAIL: <reason> if it does not."
    );
    run_child(
        ctx,
        ChildSpec {
            task_label: format!("review: {}", preview(task)),
            input,
            read_only: true,
            max_turns: CRITIC_TURNS,
        },
    )
    .await
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Pass,
    Fail(String),
    /// The critic ignored the format; treated as a pass upstream.
    Unknown,
}

fn parse_verdict(text: &str) -> Verdict {
    let t = text.trim();
    let starts = |word: &str| t.get(..word.len()).is_some_and(|s| s.eq_ignore_ascii_case(word));
    if starts("pass") {
        Verdict::Pass
    } else if starts("fail") {
        let why = t[4..].trim_start_matches([':', ' ', '-']).trim();
        let why = if why.is_empty() { "no reason given" } else { why };
        Verdict::Fail(why.chars().take(300).collect())
    } else {
        tracing::debug!(verdict = %preview(t), "critic ignored PASS/FAIL format");
        Verdict::Unknown
    }
}

/// First 80 chars, for labels and logs.
fn preview(s: &str) -> String {
    s.chars().take(80).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use crate::subagents::one_shot::tests::sub_ctx;

    #[test]
    fn spec_is_flat_with_both_required() {
        let spec = SupervisedSubagent.tool_spec();
        assert_eq!(spec.name, "spawn_agent");
        assert!(!spec.description.contains('\n'));
        assert!(spec.description.ends_with('.'));
        assert_eq!(spec.parameters["required"], json!(["task", "acceptance"]));
        let props = spec.parameters["properties"].as_object().expect("properties");
        assert!(props.len() <= 4);
        for (_, p) in props {
            assert_eq!(p["type"], "string");
        }
    }

    #[tokio::test]
    async fn missing_task_is_bad_args() {
        let (ctx, _rx) = sub_ctx(0, 2);
        let err = SupervisedSubagent
            .run(json!({"acceptance": "tests pass"}), &ctx)
            .await
            .unwrap_err();
        match err {
            SubagentError::BadArgs(msg) => assert!(msg.contains("task"), "{msg}"),
            other => panic!("expected BadArgs, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn missing_acceptance_is_bad_args() {
        let (ctx, _rx) = sub_ctx(0, 2);
        let err = SupervisedSubagent.run(json!({"task": "fix it"}), &ctx).await.unwrap_err();
        match err {
            SubagentError::BadArgs(msg) => assert!(msg.contains("acceptance"), "{msg}"),
            other => panic!("expected BadArgs, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn depth_exceeded_propagates() {
        let (ctx, _rx) = sub_ctx(2, 2);
        let err = SupervisedSubagent
            .run(json!({"task": "fix it", "acceptance": "it works"}), &ctx)
            .await
            .unwrap_err();
        assert!(matches!(err, SubagentError::DepthExceeded(2)), "{err}");
    }

    #[test]
    fn verdict_parsing() {
        assert_eq!(parse_verdict("PASS — looks good"), Verdict::Pass);
        assert_eq!(parse_verdict("  pass"), Verdict::Pass);
        assert_eq!(
            parse_verdict("FAIL: the test still panics"),
            Verdict::Fail("the test still panics".into())
        );
        assert_eq!(parse_verdict("fail - wrong file"), Verdict::Fail("wrong file".into()));
        assert_eq!(parse_verdict("FAIL"), Verdict::Fail("no reason given".into()));
        assert_eq!(parse_verdict("I think it's fine"), Verdict::Unknown);
        assert_eq!(parse_verdict(""), Verdict::Unknown);
    }
}
