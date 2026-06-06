//! bash: run a shell command with live progress and group-wide teardown.
//!
//! Runs `bash -lc {cmd}` in `ctx.cwd`, in its OWN process group
//! (`process_group(0)`) with `kill_on_drop`. stdout and stderr are merged in
//! chunk-arrival order (two pump tasks into one mpsc). The live tail streams
//! out as `ToolCallProgress` events, throttled to ~100ms or 1KB — whichever
//! comes first. On timeout (`timeout_secs` arg, else `ctx.limits.bash_timeout`)
//! or `ctx.cancel`, the WHOLE process group gets SIGKILL (`libc::kill(-pid)`)
//! — bash's children and grandchildren share the pgid — and the partial tail
//! comes back with a corrective message. Exit code != 0 → `is_error` with
//! the output preserved. Output shaping is TAIL-biased: errors live at the
//! end of command output.
//!
//! After a package-manager command that likely changed the file tree
//! (install/add/remove/new — NOT read-only ones like `cargo build`/`npm
//! test`) the optional `refresh_hook` fires best-effort — the integrator
//! wires it to `SearchIndex::refresh()` for watcher-overflow recovery.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use mini_core::protocol::AgentEvent;
use mini_core::tool::{Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolSpec};
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::truncate::{Bias, shape};

/// Progress throttle: flush the pending tail at this size or age.
const FLUSH_BYTES: usize = 1024;
const FLUSH_INTERVAL: Duration = Duration::from_millis(100);
/// After killing the group, how long to wait for pipe EOF + reap before
/// giving up (a detached holdout can keep the pipe open forever).
const KILL_GRACE: Duration = Duration::from_secs(2);
/// In-memory bound for raw output: first 64KB + last 256KB; the middle is
/// dropped so a runaway command can't balloon the harness.
const HEAD_KEEP: usize = 64 * 1024;
const TAIL_KEEP: usize = 256 * 1024;

/// Package managers that can churn thousands of files and overflow the
/// search watcher (MAX_OVERFLOW_FILES = 1024).
const PACKAGE_MANAGERS: &[&str] =
    &["npm", "pnpm", "yarn", "bun", "pip", "pip3", "uv", "cargo", "composer", "bundle"];

#[derive(Default)]
pub struct BashTool {
    /// Best-effort post-command hook (integrator: `SearchIndex::refresh`).
    refresh_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl BashTool {
    /// A BashTool that fires `hook` after package-manager commands.
    pub fn with_refresh(hook: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { refresh_hook: Some(hook) }
    }
}

#[async_trait]
impl Tool for BashTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "bash".to_string(),
            description: "Run a shell command and return its output.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "cmd": {"type": "string", "description": "the shell command to run"},
                    "timeout_secs": {"type": "integer", "description": "kill after this many seconds (default 120)"}
                },
                "required": ["cmd"]
            }),
        }
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::Execute
    }

    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        let Some(cmd) = args.get("cmd").and_then(|v| v.as_str()) else {
            return Ok(ToolOutput::error("bash needs a 'cmd' string argument"));
        };
        let timeout = args
            .get("timeout_secs")
            .and_then(|v| v.as_u64())
            .map(|s| Duration::from_secs(s.max(1)))
            .unwrap_or(ctx.limits.bash_timeout);

        let mut command = tokio::process::Command::new("bash");
        command
            .arg("-lc")
            .arg(cmd)
            .current_dir(&ctx.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0); // own pgid == child pid: group-killable

        let mut child = command.spawn()?;
        let pid = child.id();

        // Merge stdout+stderr in arrival order: two pumps, one channel.
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
        if let Some(stdout) = child.stdout.take() {
            tokio::spawn(pump(stdout, tx.clone()));
        }
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(pump(stderr, tx));
        } else {
            drop(tx);
        }

        let mut buf = BoundedBuf::default();
        let mut pending = String::new();
        // Backdated so the FIRST chunk flushes immediately (snappy UI).
        let mut last_flush =
            Instant::now().checked_sub(FLUSH_INTERVAL).unwrap_or_else(Instant::now);
        let mut deadline = Instant::now() + timeout;
        let mut killed: Option<String> = None; // corrective tail message
        let mut cancel_seen = false;
        let mut eof = false;
        let mut status: Option<std::process::ExitStatus> = None;

        while !(eof && status.is_some()) {
            tokio::select! {
                biased;
                _ = ctx.cancel.cancelled(), if !cancel_seen => {
                    cancel_seen = true;
                    if killed.is_none() {
                        tracing::debug!(?pid, "bash cancelled; killing process group");
                        kill_group(pid);
                        killed = Some("command cancelled; the process group was killed. \
                                       Partial output above.".to_string());
                        deadline = Instant::now() + KILL_GRACE;
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    if killed.is_none() {
                        tracing::debug!(?pid, ?timeout, "bash timed out; killing process group");
                        kill_group(pid);
                        killed = Some(format!(
                            "command timed out after {}s; the process group was killed. \
                             Partial output above. Pass a larger timeout_secs if it needs \
                             more time.", timeout.as_secs()));
                        deadline = Instant::now() + KILL_GRACE;
                    } else {
                        // Grace expired (something detached still holds the
                        // pipe); kill_on_drop reaps the direct child.
                        break;
                    }
                }
                st = child.wait(), if status.is_none() => {
                    status = Some(st?);
                }
                chunk = rx.recv(), if !eof => match chunk {
                    Some(c) => {
                        pending.push_str(&String::from_utf8_lossy(&c));
                        buf.push(&c);
                        if pending.len() >= FLUSH_BYTES || last_flush.elapsed() >= FLUSH_INTERVAL {
                            ctx.events.emit(AgentEvent::ToolCallProgress {
                                call_id: ctx.call_id.clone(),
                                chunk: std::mem::take(&mut pending),
                            });
                            last_flush = Instant::now();
                        }
                    }
                    None => eof = true,
                },
            }
        }
        if !pending.is_empty() {
            ctx.events.emit(AgentEvent::ToolCallProgress {
                call_id: ctx.call_id.clone(),
                chunk: std::mem::take(&mut pending),
            });
        }

        // Watcher-overflow recovery: package managers churn whole trees.
        if let Some(hook) = &self.refresh_hook
            && is_package_manager(cmd)
        {
            tracing::debug!("package-manager command finished; firing refresh hook");
            hook();
        }

        let (text, pre_truncated) = buf.into_text();
        let (shaped, shape_truncated) = shape(&text, &ctx.limits, Bias::Tail);
        let truncated = pre_truncated || shape_truncated;

        let (content, is_error) = match (killed, status) {
            (Some(msg), _) => (join_tail(shaped, &msg), true),
            (None, Some(st)) if st.success() => {
                let content = if shaped.is_empty() { "(no output)".to_string() } else { shaped };
                (content, false)
            }
            (None, Some(st)) => {
                let what = match st.code() {
                    Some(code) => format!("exit code {code}"),
                    None => signal_description(&st),
                };
                (join_tail(shaped, &what), true)
            }
            // Unreachable: the loop only ends with status set or killed set.
            (None, None) => (join_tail(shaped, "command ended unexpectedly"), true),
        };
        Ok(ToolOutput { content, is_error, truncated })
    }
}

/// Read one pipe in chunks into the merge channel until EOF.
async fn pump(mut r: impl tokio::io::AsyncRead + Unpin, tx: mpsc::Sender<Vec<u8>>) {
    let mut chunk = [0u8; 4096];
    loop {
        match r.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if tx.send(chunk[..n].to_vec()).await.is_err() {
                    break;
                }
            }
        }
    }
}

/// SIGKILL the whole process group. `process_group(0)` made the child a
/// group leader, so `-pid` addresses bash AND everything it spawned.
fn kill_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        // Best-effort: ESRCH just means everything already exited.
        unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// Subcommands that don't change the indexed source tree — a full rescan
/// after them is pure waste (`cargo build`, `npm test`, `cargo clippy`...).
const NON_MUTATING_SUBCOMMANDS: &[&str] = &[
    "build", "b", "test", "t", "check", "c", "run", "r", "clippy", "fmt",
    "doc", "bench", "clean", "tree", "fix", "lint", "audit", "outdated",
    "list", "ls", "start", "dev", "exec", "version", "--version", "help",
];

/// True when a finished command likely changed the file tree (or churned the
/// watcher) enough to warrant a search-index rescan. Requires a known package
/// manager AND a subcommand that isn't obviously read-only/build-only.
fn is_package_manager(cmd: &str) -> bool {
    let mut tokens = cmd.split_whitespace();
    let first = tokens.next().unwrap_or("");
    let base = first.rsplit('/').next().unwrap_or(first);
    if !PACKAGE_MANAGERS.contains(&base) {
        return false;
    }
    match tokens.next() {
        // install/add/remove/new/... change the tree or flood the watcher.
        Some(sub) => !NON_MUTATING_SUBCOMMANDS.contains(&sub),
        // Bare invocation (e.g. `yarn` == `yarn install`): refresh.
        None => true,
    }
}

/// Append a status/corrective line after the (tail-biased) output.
fn join_tail(shaped: String, msg: &str) -> String {
    if shaped.is_empty() { msg.to_string() } else { format!("{shaped}\n{msg}") }
}

#[cfg(unix)]
fn signal_description(st: &std::process::ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match st.signal() {
        Some(sig) => format!("killed by signal {sig}"),
        None => "exited abnormally".to_string(),
    }
}

#[cfg(not(unix))]
fn signal_description(_st: &std::process::ExitStatus) -> String {
    "exited abnormally".to_string()
}

/// Raw output buffer bounded to first HEAD_KEEP + last TAIL_KEEP bytes.
#[derive(Default)]
struct BoundedBuf {
    buf: Vec<u8>,
    elided: usize,
}

impl BoundedBuf {
    fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
        // Slack amortizes the drain's memmove cost over ~64KB of input.
        const SLACK: usize = 64 * 1024;
        if self.buf.len() > HEAD_KEEP + TAIL_KEEP + SLACK {
            let cut = self.buf.len() - TAIL_KEEP;
            self.elided += cut - HEAD_KEEP;
            self.buf.drain(HEAD_KEEP..cut);
        }
    }

    /// Lossy-decode; when the middle was dropped, mark the seam (the cut is
    /// at a byte offset — from_utf8_lossy absorbs any split codepoint).
    fn into_text(self) -> (String, bool) {
        if self.elided == 0 {
            return (String::from_utf8_lossy(&self.buf).into_owned(), false);
        }
        let head = String::from_utf8_lossy(&self.buf[..HEAD_KEEP]);
        let tail = String::from_utf8_lossy(&self.buf[HEAD_KEEP..]);
        (format!("{head}\n… [{} bytes elided] …\n{tail}", self.elided), true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mini_core::testing::tool_ctx;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn progress_chunks(rx: &mut tokio::sync::broadcast::Receiver<mini_core::protocol::SessionEvent>) -> Vec<String> {
        let mut chunks = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let AgentEvent::ToolCallProgress { chunk, .. } = ev.event {
                chunks.push(chunk);
            }
        }
        chunks
    }

    #[tokio::test]
    async fn echo_roundtrip_with_progress() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, mut rx) = tool_ctx(dir.path());
        let out = BashTool::default().run(json!({"cmd": "echo hello"}), &ctx).await.unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("hello"), "{}", out.content);
        let chunks = progress_chunks(&mut rx);
        assert!(chunks.iter().any(|c| c.contains("hello")), "no progress event: {chunks:?}");
    }

    #[tokio::test]
    async fn stderr_merged_into_output() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = BashTool::default()
            .run(json!({"cmd": "echo to-out; echo to-err 1>&2"}), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error);
        assert!(out.content.contains("to-out"), "{}", out.content);
        assert!(out.content.contains("to-err"), "{}", out.content);
    }

    #[tokio::test]
    async fn nonzero_exit_is_error_with_output_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = BashTool::default()
            .run(json!({"cmd": "echo boom; exit 3"}), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("boom"), "{}", out.content);
        assert!(out.content.contains("exit code 3"), "{}", out.content);
    }

    #[tokio::test]
    async fn timeout_kills_whole_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let started = std::time::Instant::now();
        // $$ is bash's pid == the pgid (process_group(0)). The background
        // sleep is a grandchild that must die with the group. timeout_secs=2
        // leaves slack for slow login-shell startup before the echo runs.
        let out = BashTool::default()
            .run(json!({"cmd": "echo PGID:$$; sleep 30 & sleep 30", "timeout_secs": 2}), &ctx)
            .await
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(8), "took {:?}", started.elapsed());
        assert!(out.is_error);
        assert!(out.content.contains("timed out after 2s"), "{}", out.content);

        let pgid: i32 = out
            .content
            .lines()
            .find_map(|l| l.strip_prefix("PGID:"))
            .expect("pgid line in output")
            .trim()
            .parse()
            .unwrap();
        // The group must be gone: kill -0 should fail with ESRCH. Poll
        // briefly — killed members can linger as zombies until reaped.
        let mut gone = false;
        for _ in 0..40 {
            let rc = unsafe { libc::kill(-pgid, 0) };
            if rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(gone, "process group {pgid} still alive");
    }

    #[tokio::test]
    async fn cancel_mid_run_returns_partial_output() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, mut rx) = tool_ctx(dir.path());
        let cancel = ctx.cancel.clone();
        let run_ctx = ctx.clone();
        let handle = tokio::spawn(async move {
            BashTool::default()
                .run(json!({"cmd": "echo before-cancel; sleep 30"}), &run_ctx)
                .await
        });
        // Cancel only once the echo provably ran (login-shell startup can be
        // slow), so the partial-output assertion is race-free.
        loop {
            let ev = tokio::time::timeout(Duration::from_secs(10), rx.recv())
                .await
                .expect("progress before timeout")
                .expect("event channel open");
            if let AgentEvent::ToolCallProgress { chunk, .. } = ev.event
                && chunk.contains("before-cancel")
            {
                break;
            }
        }
        let cancelled_at = std::time::Instant::now();
        cancel.cancel();
        let out = handle.await.unwrap().unwrap();
        assert!(cancelled_at.elapsed() < Duration::from_secs(3), "took {:?}", cancelled_at.elapsed());
        assert!(out.is_error);
        assert!(out.content.contains("cancelled"), "{}", out.content);
        assert!(out.content.contains("before-cancel"), "{}", out.content);
    }

    #[tokio::test]
    async fn refresh_hook_fires_for_package_managers_only() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let fired = Arc::new(AtomicBool::new(false));
        let flag = fired.clone();
        let tool = BashTool::with_refresh(Arc::new(move || flag.store(true, Ordering::SeqCst)));

        // First word is not a package manager: no hook.
        tool.run(json!({"cmd": "echo npm install"}), &ctx).await.unwrap();
        assert!(!fired.load(Ordering::SeqCst));

        // First word IS a package manager — the command may fail (pip may
        // not exist); the hook fires regardless, best-effort.
        tool.run(json!({"cmd": "pip --definitely-not-a-flag", "timeout_secs": 10}), &ctx)
            .await
            .unwrap();
        assert!(fired.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn runs_in_ctx_cwd() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("marker.txt"), "x").unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = BashTool::default().run(json!({"cmd": "ls"}), &ctx).await.unwrap();
        assert!(out.content.contains("marker.txt"), "{}", out.content);
    }

    #[tokio::test]
    async fn empty_output_is_explicit() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, _rx) = tool_ctx(dir.path());
        let out = BashTool::default().run(json!({"cmd": "true"}), &ctx).await.unwrap();
        assert!(!out.is_error);
        assert_eq!(out.content, "(no output)");
    }

    #[test]
    fn package_manager_detection() {
        assert!(is_package_manager("npm install"));
        assert!(is_package_manager("/usr/local/bin/cargo add serde"));
        assert!(is_package_manager("uv pip install requests"));
        assert!(is_package_manager("yarn")); // bare == install
        assert!(!is_package_manager("echo npm"));
        assert!(!is_package_manager(""));
        // Build/test/check don't touch the indexed tree: no rescan.
        assert!(!is_package_manager("cargo build"));
        assert!(!is_package_manager("cargo test"));
        assert!(!is_package_manager("cargo clippy --all-targets"));
        assert!(!is_package_manager("npm test"));
    }
}
