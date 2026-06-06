//! bash. (WP5)
//!
//! Contract:
//! - spec: `bash` / "Run a shell command and return its output." /
//!   `{cmd: string (required), timeout_secs?: integer}`.
//! - effect: Execute.
//! - run: `tokio::process::Command::new("bash").arg("-lc").arg(cmd)`,
//!   cwd = ctx.cwd, OWN PROCESS GROUP (`process_group(0)`), kill_on_drop.
//!   Merge stdout+stderr in arrival order. Stream the live tail via
//!   `ctx.events` ToolCallProgress (throttle: flush every ~100ms or 1KB).
//!   Timeout = args.timeout_secs or ctx.limits.bash_timeout; on timeout or
//!   `ctx.cancel`: kill the WHOLE process group (negative pid), reap, then
//!   error output "command timed out after Ns" / "cancelled" plus the tail
//!   captured so far.
//!   Exit code != 0 -> is_error=true, content keeps output + "exit code N".
//!   Output shaping: truncate::shape TAIL-biased (errors are at the end).
//!   After package-manager-looking commands (npm/pnpm/yarn/cargo
//!   add/pip/uv), best-effort `SearchIndex::refresh()` if one was provided
//!   (watcher-overflow recovery, MAX_OVERFLOW_FILES=1024).

use async_trait::async_trait;
use mini_core::tool::{Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolSpec};

pub struct BashTool;

#[async_trait]
impl Tool for BashTool {
    fn spec(&self) -> ToolSpec {
        unimplemented!("WP5: bash")
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::Execute
    }

    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        let _ = (args, ctx);
        unimplemented!("WP5: bash")
    }
}
