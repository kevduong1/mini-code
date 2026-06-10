//! The turn loop — the heart of the harness (docs/ARCHITECTURE.md §4).
//!
//! `runner_task` consumes `RunnerMsg`s. Between turns it blocks on the
//! queue: `User(text)` runs one full turn, `SetMode` switches the current
//! mode (validated against the registry; unknown -> `Notice`), `Shutdown`
//! (or channel close) returns. At every hop boundary *inside* a turn the
//! queue is drained non-blockingly: `SetMode` applies immediately, `User`
//! messages buffer locally and run as new turns after the current one ends,
//! `Shutdown` cancels the current turn through the cancel path and returns.
//!
//! On startup it emits `SessionReady { model, mode, cwd }`.
//!
//! ## One turn
//! A fresh `CancellationToken` (child of the session token) is created per
//! turn and stored in `shared.turn_cancel` so the router's `Cancel` reaches
//! it; it is cleared when the turn ends. Each hop:
//!
//! 1. resolve the current mode; `tools = mode.filter_tools(&registry)`;
//!    render the system prompt with `{cwd}`, `{os}`, `{mode_fragment}`
//!    (when `!profile.native_tools` a generated tool list + call format is
//!    appended instead of advertising native tools); fit the transcript to
//!    the context window.
//! 2. open the stream. A retryable failure before any token (`complete()`
//!    error or an `Err` as the FIRST stream item) retries up to 3 times
//!    with 1s/2s/4s backoff; final failure -> `Error{recoverable:false}` +
//!    `TurnFinished(Error)`.
//! 3. drain the stream `select!`-ed (biased) against the turn token.
//!    Text accumulates (+`AssistantDelta`); Reasoning is display-only
//!    (`ReasoningDelta`, NEVER into the transcript); tool-call fragments
//!    feed the assembler; a `Usage` delta is forwarded verbatim — if none
//!    arrives the hop emits a chars/4 estimate as `Usage{estimated:true}`.
//!    A mid-stream error salvages whatever arrived (`Error{recoverable:
//!    true}`); if nothing arrived the turn ends with `TurnFinished(Error)`.
//! 4. the extractor chain runs over the raw output (first `Some` claims;
//!    no claimant -> plain text, no calls); the assistant message is pushed
//!    and `AssistantMessage` emitted.
//! 5. no calls -> `mode.on_turn_end`: `Stay` ends the turn `Completed`;
//!    `SwitchTo{mode, handoff}` emits `ModeChanged`, pushes the handoff (if
//!    any) as a user message, and continues the hop loop in the new mode.
//! 6. calls run SEQUENTIALLY (small models assume ordering): loop guard ->
//!    mode gate (bounded rewrite chain) -> permission check (`Ask` waits on
//!    a `PendingReply::Approval` oneshot raced against the turn token) ->
//!    dispatch through the MODE-FILTERED registry, raced against the turn
//!    token. Every refusal becomes corrective tool-result text.
//!
//! Hops exhausted -> `TurnFinished(MaxTurns)`.
//!
//! ## Cancellation invariant (NON-NEGOTIABLE)
//! Every cancel path funnels through `finish_cancelled` exactly once: it
//! backfills a synthetic `Message::Tool { content: "[cancelled by user]" }`
//! for every entry in `transcript.open_tool_calls()`, emits
//! `TurnFinished(Cancelled)` and clears `shared.turn_cancel`. The
//! transcript therefore ALWAYS remains a valid OpenAI conversation.
//!
//! ## Error doctrine
//! Unknown tool, bad args, gate/permission denials, tool timeouts -> tool-
//! result text (the model self-corrects). Only transport-level failures
//! become `Error` events.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TryRecvError;
use tokio_util::sync::CancellationToken;

use super::RunnerParts;
use super::assemble::ToolCallAssembler;
use crate::agent::compact;
use crate::agent::handle::{EventSink, PendingReply, RunnerMsg, Shared};
use crate::agent::transcript::Transcript;
use crate::config::AgentConfig;
use crate::extract::{Extracted, RawAssistantOutput, ToolCallExtractor};
use crate::mode::{Asker, GateDecision, Mode, ModeCtx, ModeRegistry, ModeTransition};
use crate::permission::{PermissionDecision, PermissionPolicy, PolicyCtx};
use crate::protocol::{AgentEvent, ApprovalDecision, ApprovalId, TurnEndReason, TurnId};
use crate::provider::{CompletionRequest, DeltaStream, Provider, ProviderError, StreamDelta};
use crate::session_store::{self, SavedSession, SessionMeta};
use crate::tool::{ToolCtx, ToolEffect, ToolRegistry, ToolSpec};
use crate::types::{FinishReason, Message, TokenUsage, ToolCall};

/// Pre-token retries after the initial attempt (1s/2s/4s backoff).
const MAX_RETRIES: u32 = 3;
/// `mode.gate` may rewrite a call and the rewrite is re-gated; cap the
/// chain so a confused mode cannot loop forever.
const MAX_GATE_REWRITES: u32 = 4;
/// On cancel, how long to let an in-flight tool observe its own cancel token
/// and tear down (kill a process group, forward Cancel to a subagent) before
/// the turn stops waiting for it.
const KILL_GRACE: Duration = Duration::from_secs(3);

/// The runner task: executes turns; the router (handle.rs) feeds it.
pub(crate) async fn runner_task(parts: RunnerParts) {
    let RunnerParts {
        provider,
        tools,
        modes,
        permissions,
        extractors,
        config,
        shared,
        sink,
        rx,
        session_cancel,
    } = parts;
    let mut runner = Runner {
        provider,
        tools,
        modes,
        permissions,
        extractors,
        mode_name: config.initial_mode.clone(),
        config,
        shared,
        sink,
        rx,
        session_cancel,
        transcript: Transcript::new(),
        next_turn: 1,
        queued: VecDeque::new(),
        last_prompt_tokens: 0,
        compact_pending: false,
        session_id: None,
        session_created_unix: now_unix(),
        persist_warned: false,
    };
    // Persistence is the MAIN agent's concern: subagents share the dir via
    // the cloned AgentConfig but must never write session files.
    if runner.config.depth == 0 {
        runner.session_id =
            runner.config.sessions_dir.as_deref().map(session_store::generate_id);
    }

    runner.sink.emit(AgentEvent::SessionReady {
        model: runner.config.profile.model.clone(),
        mode: runner.mode_name.clone(),
        cwd: runner.config.cwd.display().to_string(),
    });

    loop {
        // Turns buffered at hop boundaries run before new channel messages
        // (they arrived earlier).
        let msg = match runner.queued.pop_front() {
            Some(text) => RunnerMsg::User(text),
            None => match runner.rx.recv().await {
                Some(msg) => msg,
                None => return, // router gone: session over
            },
        };
        match msg {
            RunnerMsg::User(text) => {
                let flow = runner.run_turn(text).await;
                // Belt and braces: every turn-end path must leave no stale
                // turn token behind (finish_cancelled also clears it).
                *runner.shared.turn_cancel.lock().expect("turn_cancel lock") = None;
                // Autosave at every turn end (Completed/Cancelled/MaxTurns/
                // Error alike) — failures Notice, never brick the session.
                runner.persist();
                if matches!(flow, TurnFlow::Shutdown) {
                    return;
                }
            }
            RunnerMsg::SetMode(name) => runner.apply_set_mode(name),
            RunnerMsg::NewSession => runner.apply_new_session(),
            RunnerMsg::Compact => {
                // Idle compaction: register a cancel token so the router's
                // Cancel (Esc in the TUI) reaches the in-flight summary call.
                let cancel = runner.session_cancel.child_token();
                *runner.shared.turn_cancel.lock().expect("turn_cancel lock") =
                    Some(cancel.clone());
                if runner.compact(&cancel, true).await {
                    // The model transcript changed without a turn ending.
                    runner.persist();
                }
                *runner.shared.turn_cancel.lock().expect("turn_cancel lock") = None;
            }
            RunnerMsg::ResumeSession(id) => runner.apply_resume(id),
            RunnerMsg::Shutdown => return,
        }
    }
}

/// How a finished turn affects the session loop.
enum TurnFlow {
    Continue,
    Shutdown,
}

/// How one executed call affects the rest of the turn.
enum CallFlow {
    Continue,
    Cancelled,
}

/// Result of opening one model hop's stream (after retries).
enum StreamOpen {
    /// First item (already consumed for retry classification) + the rest.
    Ready(Option<Result<StreamDelta, ProviderError>>, DeltaStream),
    Fatal(ProviderError),
    Cancelled,
}

struct Runner {
    provider: Arc<dyn Provider>,
    tools: ToolRegistry,
    modes: ModeRegistry,
    permissions: Arc<dyn PermissionPolicy>,
    extractors: Vec<Arc<dyn ToolCallExtractor>>,
    config: AgentConfig,
    shared: Arc<Shared>,
    sink: EventSink,
    rx: mpsc::UnboundedReceiver<RunnerMsg>,
    session_cancel: CancellationToken,
    transcript: Transcript,
    /// Current mode, tracked by name (registry lookup per hop so `SetMode`
    /// and `SwitchTo` apply at hop boundaries).
    mode_name: String,
    next_turn: u64,
    /// User messages that arrived mid-turn; run as turns once this one ends.
    queued: VecDeque<String>,
    /// Last REAL prompt token count the server reported (0 when unknown or
    /// just compacted). Auto-compaction triggers on the max of this and the
    /// chars/4 estimate.
    last_prompt_tokens: u32,
    /// A /compact arrived mid-turn; apply at the next hop boundary.
    compact_pending: bool,
    /// Some when session persistence is on (sessions_dir set AND depth 0).
    session_id: Option<String>,
    /// Stable across autosaves; adopted from the file on resume.
    session_created_unix: u64,
    /// First save failure emitted a Notice; later ones only tracing::warn.
    persist_warned: bool,
}

impl Runner {
    async fn run_turn(&mut self, text: String) -> TurnFlow {
        let turn = TurnId(self.next_turn);
        self.next_turn += 1;
        let cancel = self.session_cancel.child_token();
        *self.shared.turn_cancel.lock().expect("turn_cancel lock") = Some(cancel.clone());

        self.transcript.push(Message::User { content: text.clone() });
        self.sink.emit(AgentEvent::TurnStarted { turn });
        self.sink.emit(AgentEvent::UserMessage { turn, text });

        // One assembler per turn: synthesized call ids stay unique across hops.
        let mut assembler = ToolCallAssembler::new();
        // Loop guard: executions per normalized (name, serialized args).
        let mut executed: HashMap<(String, String), u32> = HashMap::new();

        for hop in 0..self.config.max_tool_turns {
            // ---- hop boundary: apply queued commands without blocking ----
            if self.drain_commands() {
                self.finish_cancelled(turn);
                return TurnFlow::Shutdown;
            }
            if cancel.is_cancelled() {
                self.finish_cancelled(turn);
                return TurnFlow::Continue;
            }

            let Some(mode) = self.modes.get(&self.mode_name) else {
                // Unreachable in practice: the builder validated the initial
                // mode and every switch is validated against the registry.
                self.sink.emit(AgentEvent::Error {
                    message: format!("mode '{}' is not registered", self.mode_name),
                    recoverable: false,
                });
                self.sink.emit(AgentEvent::TurnFinished { turn, reason: TurnEndReason::Error });
                return TurnFlow::Continue;
            };
            let tools = mode.filter_tools(&self.tools);
            let system = self.render_system(mode.as_ref(), &tools);

            // Auto-compaction: summarize older messages when the prompt
            // nears the window (or a /compact arrived mid-turn). Best-effort
            // — the fit() below remains the backstop when it fails. The
            // summary call bypasses this loop, so it cannot recurse.
            let compact_at = self.config.context.compact_at;
            let threshold =
                (self.config.profile.context_window as f32 * compact_at) as u32;
            let pressure = self.transcript.estimate_tokens().max(self.last_prompt_tokens);
            if self.compact_pending || (compact_at > 0.0 && pressure > threshold) {
                self.compact_pending = false;
                self.compact(&cancel, false).await;
            }

            self.config.context.fit(&mut self.transcript, &self.config.profile);
            let request = CompletionRequest {
                system,
                messages: self.transcript.messages().to_vec(),
                // native_tools=false advertises via the system prompt instead.
                tools: if self.config.profile.native_tools { tools.specs() } else { Vec::new() },
                profile: self.config.profile.clone(),
            };
            tracing::debug!(%turn, hop, mode = %self.mode_name, "model hop");

            // ---- model hop ----------------------------------------------
            let (first, mut stream) = match self.open_stream(request, &cancel).await {
                StreamOpen::Ready(first, stream) => (first, stream),
                StreamOpen::Cancelled => {
                    self.finish_cancelled(turn);
                    return TurnFlow::Continue;
                }
                StreamOpen::Fatal(e) => {
                    self.sink
                        .emit(AgentEvent::Error { message: e.to_string(), recoverable: false });
                    self.sink
                        .emit(AgentEvent::TurnFinished { turn, reason: TurnEndReason::Error });
                    return TurnFlow::Continue;
                }
            };

            let mut text_acc = String::new();
            let mut finish_reason = None;
            let mut usage_seen = false;
            let mut stream_failed = false;
            let mut item = first;
            loop {
                match item {
                    // EOF without [DONE] is a normal end (research B1).
                    None => break,
                    Some(Ok(StreamDelta::Text(t))) => {
                        text_acc.push_str(&t);
                        self.sink.emit(AgentEvent::AssistantDelta { turn, text: t });
                    }
                    Some(Ok(StreamDelta::Reasoning(t))) => {
                        // Display only — reasoning must never be echoed back
                        // to the model (research B4), so it never reaches the
                        // transcript.
                        self.sink.emit(AgentEvent::ReasoningDelta { turn, text: t });
                    }
                    Some(Ok(StreamDelta::ToolCallDelta(d))) => assembler.feed(d),
                    Some(Ok(StreamDelta::Usage(usage))) => {
                        usage_seen = true;
                        self.last_prompt_tokens = usage.prompt_tokens;
                        self.sink.emit(AgentEvent::Usage { turn, usage, estimated: false });
                    }
                    Some(Ok(StreamDelta::Done { finish_reason: fr })) => {
                        finish_reason = fr;
                        break;
                    }
                    Some(Err(e)) => {
                        // Mid-stream failure: salvage whatever arrived; the
                        // hop continues to extraction with the partial output.
                        tracing::warn!(error = %e, "stream failed mid-hop; salvaging");
                        self.sink
                            .emit(AgentEvent::Error { message: e.to_string(), recoverable: true });
                        stream_failed = true;
                        break;
                    }
                }
                item = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        self.finish_cancelled(turn);
                        return TurnFlow::Continue;
                    }
                    next = stream.next() => next,
                };
            }
            drop(stream);

            if stream_failed && text_acc.is_empty() && assembler.is_empty() {
                // Nothing salvageable arrived: the turn cannot proceed.
                self.sink.emit(AgentEvent::TurnFinished { turn, reason: TurnEndReason::Error });
                return TurnFlow::Continue;
            }
            if !usage_seen {
                // Servers like LM Studio omit usage when streaming: estimate
                // chars/4 so the frontend's token pressure gauge still moves.
                let usage = TokenUsage {
                    prompt_tokens: self.transcript.estimate_tokens(),
                    completion_tokens: (text_acc.len() / 4) as u32,
                };
                self.sink.emit(AgentEvent::Usage { turn, usage, estimated: true });
            }

            // ---- extraction ----------------------------------------------
            let raw = RawAssistantOutput {
                text: text_acc,
                native_calls: assembler.take(),
                finish_reason,
            };
            let known = tools.specs();
            let (extracted, via) = self.extract(&raw, &known);
            self.transcript.push(Message::Assistant {
                content: extracted.cleaned_text.clone(),
                tool_calls: extracted.calls.clone(),
            });
            self.sink
                .emit(AgentEvent::AssistantMessage { turn, text: extracted.cleaned_text.clone() });

            // A `Length` finish means the server cut the model off at its token
            // cap — the reply (or a tool call's arguments) may be truncated.
            // Surface it rather than ending the turn as if it were complete.
            if matches!(raw.finish_reason, Some(FinishReason::Length)) {
                self.sink.emit(AgentEvent::Notice {
                    text: "the model hit its max output length; the reply may be truncated \
                           (raise max_tokens or context_window)"
                        .to_string(),
                });
            }

            let mode_ctx = self.mode_ctx(&cancel);

            // ---- no calls: the mode decides whether the turn is over ------
            if extracted.calls.is_empty() {
                match mode.on_turn_end(&self.transcript, &mode_ctx).await {
                    ModeTransition::Stay => {
                        self.sink.emit(AgentEvent::TurnFinished {
                            turn,
                            reason: TurnEndReason::Completed,
                        });
                        return TurnFlow::Continue;
                    }
                    ModeTransition::SwitchTo { mode: to, handoff } => {
                        // The mode may have waited on the human (Asker);
                        // honour a cancel that fired during that wait.
                        if cancel.is_cancelled() {
                            self.finish_cancelled(turn);
                            return TurnFlow::Continue;
                        }
                        if self.modes.get(&to).is_none() {
                            self.sink.emit(AgentEvent::Notice {
                                text: format!(
                                    "mode '{to}' is not registered; staying in '{}'",
                                    self.mode_name
                                ),
                            });
                            self.sink.emit(AgentEvent::TurnFinished {
                                turn,
                                reason: TurnEndReason::Completed,
                            });
                            return TurnFlow::Continue;
                        }
                        let from = std::mem::replace(&mut self.mode_name, to.clone());
                        self.sink.emit(AgentEvent::ModeChanged { from, to });
                        if let Some(handoff) = handoff {
                            self.transcript.push(Message::User { content: handoff.clone() });
                            self.sink.emit(AgentEvent::UserMessage { turn, text: handoff });
                        }
                        continue; // next hop runs in the new mode
                    }
                }
            }

            // ---- sequential tool execution -------------------------------
            for call in extracted.calls {
                if cancel.is_cancelled() {
                    self.finish_cancelled(turn);
                    return TurnFlow::Continue;
                }
                let flow = self
                    .execute_call(turn, call, via, &tools, mode.as_ref(), &mode_ctx, &cancel, &mut executed)
                    .await;
                if matches!(flow, CallFlow::Cancelled) {
                    self.finish_cancelled(turn);
                    return TurnFlow::Continue;
                }
            }
        }

        self.sink.emit(AgentEvent::TurnFinished { turn, reason: TurnEndReason::MaxTurns });
        TurnFlow::Continue
    }

    /// Gate -> permission -> dispatch for ONE call. Every refusal becomes a
    /// corrective tool-result message so the model can self-correct.
    #[allow(clippy::too_many_arguments)] // plumbing for one call site
    async fn execute_call(
        &mut self,
        turn: TurnId,
        mut call: ToolCall,
        via: &str,
        tools: &ToolRegistry,
        mode: &dyn Mode,
        mode_ctx: &ModeCtx,
        cancel: &CancellationToken,
        executed: &mut HashMap<(String, String), u32>,
    ) -> CallFlow {
        let mut effect = effect_of(tools, &call);
        self.sink.emit(AgentEvent::ToolCallPending {
            turn,
            call: call.clone(),
            effect,
            via: via.to_string(),
        });

        // Loop guard: an identical (name, args) pair already EXECUTED twice
        // this turn is skipped with a corrective nudge.
        let key = (call.name.clone(), call.arguments.to_string());
        // .max(1): a 0 in config must not block every call.
        if executed.get(&key).copied().unwrap_or(0) >= self.config.profile.loop_guard_limit.max(1)
        {
            let reason = format!(
                "You already ran {} with these arguments; do something different.",
                call.name
            );
            self.reject_call(&call, reason);
            return CallFlow::Continue;
        }

        // Mode gate, with a bounded rewrite chain (a rewrite is re-gated).
        let mut rewrites = 0u32;
        loop {
            match mode.gate(&call, effect, mode_ctx).await {
                GateDecision::Allow => break,
                GateDecision::Deny { reason_for_model } => {
                    self.reject_call(&call, reason_for_model);
                    return CallFlow::Continue;
                }
                GateDecision::Rewrite(new_call) => {
                    rewrites += 1;
                    if rewrites > MAX_GATE_REWRITES {
                        tracing::warn!(name = %call.name, "gate rewrite cap hit; denying");
                        self.reject_call(
                            &call,
                            "this call was rewritten too many times; try something else"
                                .to_string(),
                        );
                        return CallFlow::Continue;
                    }
                    // Keep the ORIGINAL id: the assistant message already
                    // advertised this tool_call by id, and the UI cell + the
                    // eventual Tool result are keyed on it. A new id would
                    // orphan the result (invalid OpenAI transcript) and leave
                    // the snapshot cell forever unfinished.
                    call = ToolCall { id: call.id.clone(), ..new_call };
                    effect = effect_of(tools, &call);
                }
            }
        }
        // The gate may have waited on the human (e.g. plan approval).
        if cancel.is_cancelled() {
            return CallFlow::Cancelled;
        }

        // Permission check; `Ask` owns the human round-trip.
        let policy_ctx = PolicyCtx { cwd: self.config.cwd.clone(), mode: self.mode_name.clone() };
        match self.permissions.check(&call, effect, &policy_ctx).await {
            PermissionDecision::Allow => {}
            PermissionDecision::Deny { reason } => {
                self.reject_call(&call, reason);
                return CallFlow::Continue;
            }
            PermissionDecision::Ask { reason } => {
                let id = self.shared.next_interaction_id();
                let (tx, rx) = tokio::sync::oneshot::channel();
                self.shared
                    .pending
                    .lock()
                    .expect("pending lock")
                    .insert(id, PendingReply::Approval(tx));
                self.sink.emit(AgentEvent::ApprovalRequested {
                    id: ApprovalId(id),
                    call: call.clone(),
                    effect,
                    reason,
                });
                let decision = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        // Nobody will resolve this interaction anymore.
                        self.shared.pending.lock().expect("pending lock").remove(&id);
                        return CallFlow::Cancelled;
                    }
                    // A dropped sender (session teardown) counts as a denial.
                    decision = rx => decision.unwrap_or(ApprovalDecision::Deny),
                };
                self.permissions.record(&call, &decision);
                match decision {
                    ApprovalDecision::Approve | ApprovalDecision::ApproveSession => {}
                    ApprovalDecision::Deny => {
                        // The router already emitted ApprovalResolved; the
                        // transcript message is what the model sees.
                        self.transcript.push(Message::Tool {
                            tool_call_id: call.id.clone(),
                            content: "user denied this call".to_string(),
                        });
                        return CallFlow::Continue;
                    }
                    ApprovalDecision::DenyWithMessage(m) => {
                        self.transcript.push(Message::Tool {
                            tool_call_id: call.id.clone(),
                            content: format!("user denied: {m}"),
                        });
                        return CallFlow::Continue;
                    }
                }
            }
        }

        // Approved: dispatch through the MODE-FILTERED registry (synthetic
        // tools like present_plan live only there), raced against the turn
        // token. The tool gets its own child token so subagents/bash can
        // observe cancellation themselves.
        self.sink.emit(AgentEvent::ToolCallStarted { call_id: call.id.clone() });
        let ctx = ToolCtx {
            cwd: self.config.cwd.clone(),
            call_id: call.id.clone(),
            cancel: cancel.child_token(),
            events: self.sink.clone(),
            depth: self.config.depth,
            limits: self.config.limits,
        };
        let started = tokio::time::Instant::now();
        let dispatch = tools.dispatch(&call, &ctx);
        tokio::pin!(dispatch);
        let out = tokio::select! {
            biased;
            out = &mut dispatch => out,
            _ = cancel.cancelled() => {
                // Do NOT drop the future: the tool's own `ctx.cancel` (a child
                // of this token) has just fired, and it needs to be polled so
                // it can tear itself down — bash kills its whole process group
                // (kill_on_drop only reaps the direct child), a subagent
                // forwards Cancel to its child. Give it a bounded grace, then
                // end the turn via the cancel path regardless.
                let _ = tokio::time::timeout(KILL_GRACE, &mut dispatch).await;
                return CallFlow::Cancelled;
            }
        };
        self.sink.emit(AgentEvent::ToolCallFinished {
            call_id: call.id.clone(),
            output: out.content.clone(),
            is_error: out.is_error,
            truncated: out.truncated,
            duration_ms: started.elapsed().as_millis() as u64,
        });
        self.transcript
            .push(Message::Tool { tool_call_id: call.id.clone(), content: out.content });
        *executed.entry(key).or_insert(0) += 1;
        CallFlow::Continue
    }

    /// Open one hop's stream, retrying retryable failures that happen before
    /// any token arrived (connect errors, 5xx/429, or an `Err` as the very
    /// first stream item). Uses `tokio::time::sleep` so paused-clock tests
    /// are instant.
    async fn open_stream(&self, request: CompletionRequest, cancel: &CancellationToken) -> StreamOpen {
        let mut retries: u32 = 0;
        loop {
            let attempt = async {
                match self.provider.complete(request.clone(), cancel.clone()).await {
                    Ok(mut stream) => {
                        let first = stream.next().await;
                        Ok((first, stream))
                    }
                    Err(e) => Err(e),
                }
            };
            let outcome = tokio::select! {
                biased;
                _ = cancel.cancelled() => return StreamOpen::Cancelled,
                outcome = attempt => outcome,
            };
            let err = match outcome {
                Ok((Some(Err(e)), _)) if e.retryable() && retries < MAX_RETRIES => e,
                Ok((first, stream)) => return StreamOpen::Ready(first, stream),
                Err(e) if e.retryable() && retries < MAX_RETRIES => e,
                Err(e) => return StreamOpen::Fatal(e),
            };
            retries += 1;
            let delay = Duration::from_secs(1u64 << (retries - 1)); // 1s, 2s, 4s
            tracing::warn!(error = %err, attempt = retries, "retrying provider after pre-token failure");
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return StreamOpen::Cancelled,
                _ = tokio::time::sleep(delay) => {}
            }
        }
    }

    /// First extractor to claim wins; no claimant means plain text, no calls.
    fn extract(&self, raw: &RawAssistantOutput, known: &[ToolSpec]) -> (Extracted, &'static str) {
        for extractor in &self.extractors {
            if let Some(extracted) = extractor.extract(raw, known) {
                return (extracted, extractor.name());
            }
        }
        (Extracted { calls: Vec::new(), cleaned_text: raw.text.clone() }, "none")
    }

    /// Refuse a pending call: close its UI cell and push the corrective
    /// tool-result message the model sees next hop.
    fn reject_call(&mut self, call: &ToolCall, reason: String) {
        self.sink.emit(AgentEvent::ToolCallFinished {
            call_id: call.id.clone(),
            output: reason.clone(),
            is_error: true,
            truncated: false,
            duration_ms: 0,
        });
        self.transcript.push(Message::Tool { tool_call_id: call.id.clone(), content: reason });
    }

    /// Backfill results for open tool calls so the transcript stays a valid
    /// OpenAI conversation, then close the turn. Every cancel path goes
    /// through here exactly once.
    fn finish_cancelled(&mut self, turn: TurnId) {
        for open in self.transcript.open_tool_calls() {
            self.transcript.push(Message::Tool {
                tool_call_id: open.id,
                content: "[cancelled by user]".to_string(),
            });
        }
        self.sink.emit(AgentEvent::TurnFinished { turn, reason: TurnEndReason::Cancelled });
        *self.shared.turn_cancel.lock().expect("turn_cancel lock") = None;
    }

    /// Drain the runner queue without blocking (hop boundary). Returns true
    /// when the session should shut down.
    fn drain_commands(&mut self) -> bool {
        loop {
            match self.rx.try_recv() {
                Ok(RunnerMsg::User(text)) => self.queued.push_back(text),
                Ok(RunnerMsg::SetMode(name)) => self.apply_set_mode(name),
                Ok(RunnerMsg::NewSession) => self.sink.emit(AgentEvent::Notice {
                    text: "a turn is running; cancel it first (Esc), then /new".to_string(),
                }),
                Ok(RunnerMsg::Compact) => self.compact_pending = true,
                Ok(RunnerMsg::ResumeSession(_)) => self.sink.emit(AgentEvent::Notice {
                    text: "a turn is running; cancel it first (Esc), then /resume".to_string(),
                }),
                Ok(RunnerMsg::Shutdown) => return true,
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => return true,
            }
        }
    }

    /// Reset the model-facing transcript (idle only — the caller guarantees
    /// no turn is running). TurnIds stay monotonic across the reset.
    fn apply_new_session(&mut self) {
        self.transcript = Transcript::new();
        self.last_prompt_tokens = 0;
        self.compact_pending = false;
        self.sink.emit(AgentEvent::SessionCleared);
        // /new starts a NEW saved session; the old one keeps its last
        // autosave. No file is written until the new session's first turn.
        if self.session_id.is_some() {
            let dir = self.config.sessions_dir.as_deref().expect("session_id implies dir");
            self.session_id = Some(session_store::generate_id(dir));
            self.session_created_unix = now_unix();
        }
    }

    /// Autosave the session (both transcript halves + metadata). Failures
    /// Notice once, then only tracing::warn — persistence must never brick
    /// the session.
    fn persist(&mut self) {
        let Some(id) = self.session_id.clone() else { return };
        let Some(dir) = self.config.sessions_dir.clone() else { return };
        if self.transcript.is_empty() {
            return; // never write empty husks (fresh /new, startup)
        }
        let snapshot = self.shared.snap.lock().expect("snap lock").clone();
        // Preview from the RENDER transcript: it keeps the real first user
        // message even after compaction rewrites the model transcript.
        let preview = snapshot
            .transcript
            .iter()
            .find_map(|c| match c {
                crate::protocol::TranscriptCell::User { text } => {
                    Some(session_store::preview_of(text))
                }
                _ => None,
            })
            .unwrap_or_default();
        let saved = SavedSession {
            version: session_store::FORMAT_VERSION,
            meta: SessionMeta {
                id,
                created_unix: self.session_created_unix,
                updated_unix: now_unix(),
                cwd: self.config.cwd.display().to_string(),
                model: self.config.profile.model.clone(),
                mode: self.mode_name.clone(),
                preview,
                message_count: self.transcript.len(),
                usage_total: snapshot.usage_total,
            },
            messages: self.transcript.messages().to_vec(),
            snapshot,
        };
        if let Err(e) = session_store::save(&dir, &saved) {
            if self.persist_warned {
                tracing::warn!(error = %e, "session autosave failed");
            } else {
                self.persist_warned = true;
                self.sink.emit(AgentEvent::Notice {
                    text: format!("failed to save session: {e}; continuing without persistence"),
                });
            }
        }
    }

    /// Replace the session with a saved one (idle only, like /new). Every
    /// failure leaves the current session untouched and Notices.
    fn apply_resume(&mut self, id: String) {
        let dir = match (&self.config.sessions_dir, self.config.depth) {
            (Some(dir), 0) => dir.clone(),
            _ => {
                self.sink.emit(AgentEvent::Notice {
                    text: "session persistence is disabled".to_string(),
                });
                return;
            }
        };
        let saved = match session_store::resolve(&dir, &id)
            .and_then(|full| session_store::load(&dir, &full))
        {
            Ok(saved) => saved,
            Err(e) => {
                self.sink.emit(AgentEvent::Notice { text: e.to_string() });
                return;
            }
        };
        // Last save of the session we're switching away from.
        self.persist();
        *self.transcript.messages_mut() = saved.messages;
        self.last_prompt_tokens = 0;
        self.compact_pending = false;
        self.session_id = Some(saved.meta.id.clone());
        self.session_created_unix = saved.meta.created_unix;
        if saved.meta.mode != self.mode_name {
            // Registry-validated; unknown modes Notice and keep the current.
            self.apply_set_mode(saved.meta.mode.clone());
        }
        self.sink.emit(AgentEvent::SessionResumed {
            id: saved.meta.id,
            transcript: saved.snapshot.transcript,
            usage_total: saved.snapshot.usage_total,
        });
        // Bump updated_unix so the resumed session sorts to the top.
        self.persist();
    }

    /// Replace older transcript messages with a model-written summary.
    /// `manual` controls whether a no-op emits a Notice (auto-compaction
    /// skips silently). Failures never brick the session: the transcript is
    /// left untouched and `ContextPolicy::fit` stays the backstop.
    async fn compact(&mut self, cancel: &CancellationToken, manual: bool) -> bool {
        let protect = self.config.context.protect_last_messages;
        let Some(cut) = compact::cut_index(self.transcript.messages(), protect) else {
            if manual {
                self.sink
                    .emit(AgentEvent::Notice { text: "nothing to compact yet".to_string() });
            }
            return false;
        };
        let tokens_before = self.transcript.estimate_tokens();
        let head = self.transcript.messages()[..cut].to_vec();
        let summary = compact::summarize(
            &self.provider,
            &self.config.profile,
            &self.config.context,
            &head,
            cancel,
        )
        .await;
        match summary {
            Ok(summary) => {
                let tail = self.transcript.messages()[cut..].to_vec();
                let messages = self.transcript.messages_mut();
                messages.clear();
                messages.push(Message::User {
                    content: format!("{}\n{summary}", compact::SUMMARY_HEADER),
                });
                messages.extend(tail);
                self.last_prompt_tokens = 0;
                let tokens_after = self.transcript.estimate_tokens();
                self.sink.emit(AgentEvent::Compacted { tokens_before, tokens_after });
                true
            }
            Err(e) => {
                self.sink.emit(AgentEvent::Notice {
                    text: format!(
                        "compaction failed: {e}; keeping the full transcript \
                         (old tool outputs will be elided instead)"
                    ),
                });
                false
            }
        }
    }

    /// Validate + switch the current mode; unknown names get a `Notice`
    /// (corrective, not fatal).
    fn apply_set_mode(&mut self, name: String) {
        if self.modes.get(&name).is_none() {
            self.sink.emit(AgentEvent::Notice {
                text: format!("unknown mode '{name}' (available: {})", self.modes.names().join(", ")),
            });
            return;
        }
        if name != self.mode_name {
            let from = std::mem::replace(&mut self.mode_name, name.clone());
            self.sink.emit(AgentEvent::ModeChanged { from, to: name });
        }
    }

    fn mode_ctx(&self, cancel: &CancellationToken) -> ModeCtx {
        ModeCtx {
            events: self.sink.clone(),
            asker: Asker {
                shared: self.shared.clone(),
                sink: self.sink.clone(),
                cancel: cancel.clone(),
            },
            cancel: cancel.clone(),
        }
    }

    /// Render the system prompt; with `native_tools=false` the tool list and
    /// call format are appended (the payload then advertises no tools and
    /// the text extractors carry the load).
    fn render_system(&self, mode: &dyn Mode, tools: &ToolRegistry) -> String {
        let fragment = mode.prompt_fragment().unwrap_or_default();
        let cwd = self.config.cwd.display().to_string();
        let mut system = self.config.system_prompt.render(&[
            ("cwd", cwd.as_str()),
            ("os", std::env::consts::OS),
            ("mode_fragment", fragment.as_str()),
        ]);
        if !self.config.profile.native_tools && !tools.is_empty() {
            system.push_str("\n\n");
            system.push_str(&prompt_tool_list(tools));
        }
        system
    }
}

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn effect_of(tools: &ToolRegistry, call: &ToolCall) -> ToolEffect {
    // Unknown tools default to ReadOnly: they never execute anyway (dispatch
    // answers with a corrective "Unknown tool" message).
    tools.get(&call.name).map(|t| t.effect()).unwrap_or(ToolEffect::ReadOnly)
}

/// Generated tool list for `native_tools=false` profiles. Exactly
/// `tools + 3` lines: a header, one `- name {param, param?}: description`
/// line per tool, and two lines of call-format instruction.
fn prompt_tool_list(tools: &ToolRegistry) -> String {
    let mut out = String::from("Tools:\n");
    for spec in tools.specs() {
        let required: Vec<&str> = spec
            .parameters
            .get("required")
            .and_then(|r| r.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
            .unwrap_or_default();
        let params = spec
            .parameters
            .get("properties")
            .and_then(|p| p.as_object())
            .map(|props| {
                props
                    .keys()
                    .map(|k| {
                        if required.contains(&k.as_str()) {
                            k.clone()
                        } else {
                            format!("{k}?") // optional marker
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        // Braces, not parens: a `name(arg, arg)` signature reads as a callable
        // and nudges weak models toward pythonic `name(arg=...)` calls that no
        // extractor parses; `name {arg, arg}` reads as the JSON arg-set instead.
        out.push_str(&format!("- {} {{{}}}: {}\n", spec.name, params, spec.description));
    }
    out.push_str(
        "To call a tool reply with exactly: <tool_call>{\"name\":\"tool_name\",\"arguments\":{...}}</tool_call>\n",
    );
    out.push_str("Call one tool at a time and wait for its result.");
    out
}
