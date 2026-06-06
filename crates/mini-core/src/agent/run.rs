//! The turn loop — the heart of the harness. (WP4)
//!
//! # Contract (see docs/ARCHITECTURE.md §4 for the full lifecycle)
//!
//! `runner_task` consumes `RunnerMsg`s:
//! - `User(text)`: run one full turn (below). Messages arriving mid-turn
//!   stay queued in the channel until the turn ends.
//! - `SetMode(name)`: switch the current mode (validate against the
//!   registry; unknown -> `Notice`). Mid-turn requests apply at the next
//!   hop boundary. Emit `ModeChanged`.
//! - `Shutdown` (or channel close): return.
//!
//! On startup, emit `SessionReady { model, mode, cwd }`.
//!
//! ## One turn (per `User` message)
//! 1. allocate `TurnId`, create the turn `CancellationToken` as a child of
//!    `session_cancel`, store it in `shared.turn_cancel` (clear at turn end),
//!    push `Message::User`, emit `TurnStarted` then `UserMessage`.
//! 2. for hop in 0..config.max_tool_turns:
//!    a. resolve current mode; `tools = mode.filter_tools(&registry)`;
//!       render system prompt with {cwd}, {os}, {mode_fragment};
//!       when `!profile.native_tools`, append the generated tool list
//!       (≤8 lines: name(params): description, one per tool, plus the
//!       expected `<tool_call>{json}</tool_call>` format);
//!       `config.context.fit(&mut transcript, &profile)`.
//!    b. `provider.complete(req, turn_token)`; on retryable error
//!       (ProviderError::retryable, only before any token) retry ×3 with
//!       1s/2s/4s backoff; on final failure emit `Error{recoverable:false}`
//!       + `TurnFinished(Error)` and end the turn.
//!    c. drain the stream, `select!`-ed (biased) against the turn token:
//!       Text -> accumulate + `AssistantDelta`; Reasoning -> `ReasoningDelta`
//!       (display only, NEVER into the transcript); ToolCallDelta -> feed
//!       `ToolCallAssembler`; Usage -> emit `Usage{estimated:false}`
//!       (if none arrives this hop, estimate chars/4 and emit
//!       `Usage{estimated:true}`); Done/stream end -> break (missing
//!       finish_reason and missing [DONE] are normal); mid-stream error ->
//!       salvage accumulated text, emit `Error{recoverable:true}`, break.
//!    d. build `RawAssistantOutput`; run the extractor chain (first `Some`
//!       wins); push `Message::Assistant { cleaned_text, calls }`; emit
//!       `AssistantMessage`.
//!    e. no calls -> `mode.on_turn_end(&transcript, &mode_ctx)`:
//!       `Stay` -> emit `TurnFinished(Completed)`, turn over;
//!       `SwitchTo{mode, handoff}` -> emit `ModeChanged`, push handoff (if
//!       any) as a `Message::User`, continue the hop loop.
//!    f. for each call IN ORDER (small models assume sequential execution):
//!       - emit `ToolCallPending { via }`
//!       - loop guard: same (name, normalized args) as an already-executed
//!         call in THIS turn, seen twice -> skip execution, push a
//!         `Message::Tool` "You already ran {name} with these arguments;
//!         do something different." and continue
//!       - `mode.gate(...)`: `Deny{reason}` -> `Message::Tool` with reason,
//!         continue; `Rewrite(call)` -> re-gate the rewritten call (cap the
//!         rewrite depth at 4 to stay safe)
//!       - `permissions.check(...)`: `Deny` -> corrective `Message::Tool`;
//!         `Ask` -> insert a `PendingReply::Approval` oneshot into
//!         `shared.pending`, emit `ApprovalRequested`, await the oneshot
//!         `select!`-ed against the turn token (cancel -> treat as Deny and
//!         finish via the cancel path); afterwards `permissions.record(...)`.
//!         `ApproveSession` counts as approval (the policy's `record` learns
//!         it). `DenyWithMessage(m)` -> `Message::Tool` "user denied: {m}".
//!       - approved -> emit `ToolCallStarted`, `registry.dispatch(call, ctx)`
//!         with a `ToolCtx` carrying the turn token + sink + limits, emit
//!         `ToolCallFinished`, push `Message::Tool`.
//!    g. hops exhausted -> `TurnFinished(MaxTurns)`.
//!
//! ## Cancellation invariant (NON-NEGOTIABLE)
//! Whenever the turn ends through the cancel path, call
//! `finish_cancelled`: backfill a synthetic
//! `Message::Tool { content: "[cancelled by user]" }` for every entry in
//! `transcript.open_tool_calls()`, then emit `TurnFinished(Cancelled)`.
//! The transcript must ALWAYS remain a valid OpenAI conversation.
//!
//! ## Error doctrine
//! Unknown tool, bad args, gate/permission denials, tool timeouts -> tool
//! -result text (the model self-corrects). Only transport-level failures
//! become `Error` events.

use super::RunnerParts;

/// The runner task. WP4 replaces this stub with the real loop.
pub(crate) async fn runner_task(parts: RunnerParts) {
    let _ = parts;
    unimplemented!("WP4: agent turn loop")
}
