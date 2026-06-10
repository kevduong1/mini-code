//! Headless acceptance tests for the agent turn loop (WP4): event ordering,
//! approvals, cancellation invariants, mode transitions, loop guard, retry
//! and usage estimation — all driven through `AgentHandle` against scripted
//! providers.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use tokio_util::sync::CancellationToken;

use mini_core::modes::BuildMode;
use mini_core::testing::{FnTool, PassthroughExtractor, StubProvider, test_profile};
use mini_core::{
    Agent, AgentCommand, AgentConfig, AgentEvent, AgentHandle, ApprovalDecision, DeltaStream,
    GateDecision, Message, Mode, ModeCtx, ModeRegistry, ModeTransition, PermissionDecision,
    PermissionPolicy, PolicyCtx, Provider, ProviderError, StreamDelta, ToolCall, ToolCallDelta,
    ToolEffect, ToolOutput, ToolRegistry, TranscriptCell, Transcript, TurnEndReason,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

type CallLog = Arc<Mutex<Vec<serde_json::Value>>>;

/// A read-only tool that records its invocations.
fn echo_tool(log: CallLog) -> Arc<FnTool> {
    FnTool::new(
        "echo",
        "Echo the input text.",
        ToolEffect::ReadOnly,
        serde_json::json!({
            "type": "object",
            "properties": {"text": {"type": "string"}},
            "required": ["text"]
        }),
        move |args| {
            log.lock().unwrap().push(args.clone());
            Ok(ToolOutput::ok(format!("echo: {}", args["text"].as_str().unwrap_or(""))))
        },
    )
}

fn registry_with(tools: &[Arc<FnTool>]) -> ToolRegistry {
    let mut reg = ToolRegistry::new();
    for t in tools {
        reg.register(t.clone());
    }
    reg
}

fn build_agent(provider: Arc<dyn Provider>, tools: ToolRegistry) -> AgentHandle {
    build_agent_with(provider, tools, |_| {})
}

fn build_agent_with(
    provider: Arc<dyn Provider>,
    tools: ToolRegistry,
    customize: impl FnOnce(&mut mini_core::AgentBuilder),
) -> AgentHandle {
    let mut builder = Agent::builder()
        .provider(provider)
        .tools(tools)
        .extractors(vec![Arc::new(PassthroughExtractor)])
        .config(AgentConfig::new(test_profile(), std::env::temp_dir()));
    customize(&mut builder);
    std::mem::take(&mut builder).build().expect("build agent").spawn()
}

/// One tool-call stream delta.
fn tc(index: u32, id: Option<&str>, name: Option<&str>, args: &str) -> Result<StreamDelta, ProviderError> {
    Ok(StreamDelta::ToolCallDelta(ToolCallDelta {
        index,
        id: id.map(str::to_string),
        name: name.map(str::to_string),
        arguments_fragment: args.to_string(),
    }))
}

/// A hop that calls `echo` with `{"text": text}` then finishes.
fn echo_call_script(text: &str) -> Vec<Result<StreamDelta, ProviderError>> {
    vec![
        tc(0, Some("call_a"), Some("echo"), &format!("{{\"text\":\"{text}\"}}")),
        Ok(StreamDelta::Done { finish_reason: Some(mini_core::FinishReason::ToolCalls) }),
    ]
}

/// Send a user message and collect events until `TurnFinished` (inclusive).
async fn drive_turn(handle: &AgentHandle, text: &str) -> Vec<AgentEvent> {
    let mut rx = handle.subscribe();
    handle
        .commands
        .send(AgentCommand::UserMessage { text: text.to_string() })
        .await
        .expect("send user message");
    collect_until_turn_finished(&mut rx).await
}

async fn collect_until_turn_finished(
    rx: &mut tokio::sync::broadcast::Receiver<mini_core::SessionEvent>,
) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("turn did not finish in time")
            .expect("event channel closed");
        let done = matches!(ev.event, AgentEvent::TurnFinished { .. });
        events.push(ev.event);
        if done {
            return events;
        }
    }
}

/// Compact tag for ordered-sequence assertions.
fn tag(ev: &AgentEvent) -> &'static str {
    match ev {
        AgentEvent::SessionReady { .. } => "session_ready",
        AgentEvent::TurnStarted { .. } => "turn_started",
        AgentEvent::UserMessage { .. } => "user_message",
        AgentEvent::AssistantDelta { .. } => "assistant_delta",
        AgentEvent::ReasoningDelta { .. } => "reasoning_delta",
        AgentEvent::AssistantMessage { .. } => "assistant_message",
        AgentEvent::ToolCallPending { .. } => "tool_call_pending",
        AgentEvent::ApprovalRequested { .. } => "approval_requested",
        AgentEvent::ApprovalResolved { .. } => "approval_resolved",
        AgentEvent::ToolCallStarted { .. } => "tool_call_started",
        AgentEvent::ToolCallFinished { .. } => "tool_call_finished",
        AgentEvent::ModeChanged { .. } => "mode_changed",
        AgentEvent::Usage { .. } => "usage",
        AgentEvent::TurnFinished { .. } => "turn_finished",
        AgentEvent::Error { .. } => "error",
        AgentEvent::Notice { .. } => "notice",
        _ => "other",
    }
}

fn finish_reason(events: &[AgentEvent]) -> TurnEndReason {
    events
        .iter()
        .find_map(|e| match e {
            AgentEvent::TurnFinished { reason, .. } => Some(*reason),
            _ => None,
        })
        .expect("no TurnFinished event")
}

// ---------------------------------------------------------------------------
// Test doubles
// ---------------------------------------------------------------------------

/// Asks for every call.
struct AskAlways;

#[async_trait::async_trait]
impl PermissionPolicy for AskAlways {
    fn name(&self) -> &str {
        "ask_always"
    }

    async fn check(&self, _: &ToolCall, _: ToolEffect, _: &PolicyCtx) -> PermissionDecision {
        PermissionDecision::Ask { reason: "test wants a human".to_string() }
    }
}

/// First completion stalls forever after one Text delta; later completions
/// stream normally. Drives the cancel-mid-stream test.
struct StallOnce {
    stalled: AtomicBool,
}

#[async_trait::async_trait]
impl Provider for StallOnce {
    fn name(&self) -> &str {
        "stall_once"
    }

    async fn complete(
        &self,
        _req: mini_core::CompletionRequest,
        _cancel: CancellationToken,
    ) -> Result<DeltaStream, ProviderError> {
        if !self.stalled.swap(true, Ordering::SeqCst) {
            let stream = futures::stream::iter(vec![Ok(StreamDelta::Text("partial".into()))])
                .chain(futures::stream::pending());
            Ok(stream.boxed())
        } else {
            let stream = futures::stream::iter(vec![
                Ok(StreamDelta::Text("recovered".into())),
                Ok(StreamDelta::Done { finish_reason: None }),
            ]);
            Ok(stream.boxed())
        }
    }
}

/// Switches to build with a handoff exactly once, then stays.
struct HandoffMode {
    fired: AtomicBool,
}

#[async_trait::async_trait]
impl Mode for HandoffMode {
    fn name(&self) -> &str {
        "handoff-test"
    }

    async fn on_turn_end(&self, _: &Transcript, _: &ModeCtx) -> ModeTransition {
        if self.fired.swap(true, Ordering::SeqCst) {
            ModeTransition::Stay
        } else {
            ModeTransition::SwitchTo { mode: "build".to_string(), handoff: Some("plan text".to_string()) }
        }
    }
}

/// Filters the `echo` tool out of the advertised set.
struct NoEchoMode;

impl Mode for NoEchoMode {
    fn name(&self) -> &str {
        "no-echo"
    }

    fn filter_tools(&self, tools: &ToolRegistry) -> ToolRegistry {
        tools.filter(|t| t.spec().name != "echo")
    }
}

// ---------------------------------------------------------------------------
// 2. Multi-hop happy path
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn multi_hop_tool_turn_event_order_and_snapshot() {
    let provider = Arc::new(StubProvider::new());
    provider.push_script(vec![
        Ok(StreamDelta::Text("Let me look. ".into())),
        tc(0, Some("call_a"), Some("echo"), "{\"text\":\"hi\"}"),
        Ok(StreamDelta::Done { finish_reason: Some(mini_core::FinishReason::ToolCalls) }),
    ]);
    provider.push_script(vec![
        Ok(StreamDelta::Text("All done.".into())),
        Ok(StreamDelta::Done { finish_reason: Some(mini_core::FinishReason::Stop) }),
    ]);

    let log: CallLog = Arc::default();
    let handle = build_agent(provider.clone(), registry_with(&[echo_tool(log.clone())]));
    let events = drive_turn(&handle, "do the thing").await;

    let tags: Vec<&str> = events.iter().map(tag).collect();
    assert_eq!(
        tags,
        vec![
            "session_ready",
            "turn_started",
            "user_message",
            "assistant_delta",
            "usage",
            "assistant_message",
            "tool_call_pending",
            "tool_call_started",
            "tool_call_finished",
            "assistant_delta",
            "usage",
            "assistant_message",
            "turn_finished",
        ],
    );
    assert_eq!(finish_reason(&events), TurnEndReason::Completed);

    // The tool actually ran with the extracted arguments.
    let calls = log.lock().unwrap().clone();
    assert_eq!(calls, vec![serde_json::json!({"text": "hi"})]);

    // The pending call carries the extractor name.
    let via = events.iter().find_map(|e| match e {
        AgentEvent::ToolCallPending { via, .. } => Some(via.clone()),
        _ => None,
    });
    assert_eq!(via.as_deref(), Some("passthrough"));

    // The second request replays a valid OpenAI conversation.
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert!(matches!(&requests[1].messages[0], Message::User { content } if content == "do the thing"));
    assert!(matches!(
        &requests[1].messages[1],
        Message::Assistant { content, tool_calls } if content == "Let me look. " && tool_calls.len() == 1
    ));
    assert!(matches!(
        &requests[1].messages[2],
        Message::Tool { tool_call_id, content } if tool_call_id == "call_a" && content == "echo: hi"
    ));

    // Snapshot reflects the finished transcript.
    let snap = handle.snapshot().await;
    assert!(!snap.turn_active);
    assert!(snap.usage_total.total() > 0);
    use mini_core::TranscriptCell as C;
    assert!(matches!(&snap.transcript[0], C::User { text } if text == "do the thing"));
    assert!(matches!(&snap.transcript[1], C::Assistant { text, done: true } if text == "Let me look. "));
    assert!(matches!(
        &snap.transcript[2],
        C::ToolCall { call_id, name, output, is_error: false, done: true, .. }
            if call_id == "call_a" && name == "echo" && output == "echo: hi"
    ));
    assert!(matches!(&snap.transcript[3], C::Assistant { text, done: true } if text == "All done."));
}

// ---------------------------------------------------------------------------
// 3. Approval flows
// ---------------------------------------------------------------------------

/// Resolve the next ApprovalRequested with `decision`.
fn spawn_approver(handle: &AgentHandle, decision: ApprovalDecision) -> tokio::task::JoinHandle<()> {
    let mut rx = handle.subscribe();
    let commands = handle.commands.clone();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    if let AgentEvent::ApprovalRequested { id, .. } = ev.event {
                        commands
                            .send(AgentCommand::Approve { id, decision })
                            .await
                            .expect("send approval");
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    })
}

#[tokio::test(start_paused = true)]
async fn approval_approve_runs_the_tool() {
    let provider = Arc::new(StubProvider::new());
    provider.push_script(echo_call_script("hi"));
    provider.push_text("done");

    let log: CallLog = Arc::default();
    let handle = build_agent_with(
        provider.clone(),
        registry_with(&[echo_tool(log.clone())]),
        |b| {
            *b = std::mem::take(b).permissions(Arc::new(AskAlways));
        },
    );

    let approver = spawn_approver(&handle, ApprovalDecision::Approve);
    let events = drive_turn(&handle, "go").await;
    approver.await.unwrap();

    assert_eq!(finish_reason(&events), TurnEndReason::Completed);
    assert!(events.iter().any(|e| matches!(e, AgentEvent::ApprovalRequested { .. })));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ApprovalResolved { decision: ApprovalDecision::Approve, .. }
    )));
    assert_eq!(log.lock().unwrap().len(), 1, "approved tool must run");
}

#[tokio::test(start_paused = true)]
async fn approval_deny_with_message_reaches_the_model() {
    let provider = Arc::new(StubProvider::new());
    provider.push_script(echo_call_script("hi"));
    provider.push_text("understood");

    let log: CallLog = Arc::default();
    let handle = build_agent_with(
        provider.clone(),
        registry_with(&[echo_tool(log.clone())]),
        |b| {
            *b = std::mem::take(b).permissions(Arc::new(AskAlways));
        },
    );

    let approver = spawn_approver(&handle, ApprovalDecision::DenyWithMessage("nope".to_string()));
    let events = drive_turn(&handle, "go").await;
    approver.await.unwrap();

    assert_eq!(finish_reason(&events), TurnEndReason::Completed);
    assert!(log.lock().unwrap().is_empty(), "denied tool must not run");

    // The corrective tool result is in the NEXT request to the model.
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let denied = requests[1].messages.iter().any(|m| {
        matches!(m, Message::Tool { content, .. } if content == "user denied: nope")
    });
    assert!(denied, "model must see the denial message: {:?}", requests[1].messages);
}

// ---------------------------------------------------------------------------
// 4. Cancellation
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn cancel_mid_approval_backfills_open_calls_and_session_survives() {
    let provider = Arc::new(StubProvider::new());
    provider.push_script(echo_call_script("hi"));
    provider.push_text("second turn ok");

    let log: CallLog = Arc::default();
    let handle = build_agent_with(
        provider.clone(),
        registry_with(&[echo_tool(log.clone())]),
        |b| {
            *b = std::mem::take(b).permissions(Arc::new(AskAlways));
        },
    );

    // Cancel as soon as the approval is requested.
    let mut rx = handle.subscribe();
    let commands = handle.commands.clone();
    let canceller = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) if matches!(ev.event, AgentEvent::ApprovalRequested { .. }) => {
                    commands.send(AgentCommand::Cancel).await.expect("send cancel");
                    return;
                }
                Ok(_) => {}
                Err(_) => return,
            }
        }
    });

    let events = drive_turn(&handle, "go").await;
    canceller.await.unwrap();
    assert_eq!(finish_reason(&events), TurnEndReason::Cancelled);
    assert!(log.lock().unwrap().is_empty(), "cancelled call must not run");

    // A subsequent turn works, and its request shows the backfilled result —
    // the transcript stayed a valid OpenAI conversation.
    let events = drive_turn(&handle, "again").await;
    assert_eq!(finish_reason(&events), TurnEndReason::Completed);
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let backfilled = requests[1].messages.iter().any(|m| {
        matches!(m, Message::Tool { tool_call_id, content }
            if tool_call_id == "call_a" && content == "[cancelled by user]")
    });
    assert!(backfilled, "open call must be backfilled: {:?}", requests[1].messages);
}

#[tokio::test(start_paused = true)]
async fn cancel_mid_stream_and_subsequent_turn_works() {
    let provider = Arc::new(StallOnce { stalled: AtomicBool::new(false) });
    let handle = build_agent(provider, ToolRegistry::new());

    // Cancel right after the first delta lands.
    let mut rx = handle.subscribe();
    let commands = handle.commands.clone();
    let canceller = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) if matches!(ev.event, AgentEvent::AssistantDelta { .. }) => {
                    commands.send(AgentCommand::Cancel).await.expect("send cancel");
                    return;
                }
                Ok(_) => {}
                Err(_) => return,
            }
        }
    });

    let events = drive_turn(&handle, "stall").await;
    canceller.await.unwrap();
    assert_eq!(finish_reason(&events), TurnEndReason::Cancelled);

    let events = drive_turn(&handle, "again").await;
    assert_eq!(finish_reason(&events), TurnEndReason::Completed);
    let text = events.iter().find_map(|e| match e {
        AgentEvent::AssistantMessage { text, .. } => Some(text.clone()),
        _ => None,
    });
    assert_eq!(text.as_deref(), Some("recovered"));
}

// ---------------------------------------------------------------------------
// 5. Mode transition with handoff
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn mode_transition_runs_handoff_as_user_message() {
    let provider = Arc::new(StubProvider::new());
    provider.push_text("here is my plan");
    provider.push_text("executing the plan");

    let mut modes = ModeRegistry::new();
    modes.register(Arc::new(HandoffMode { fired: AtomicBool::new(false) }));
    modes.register(Arc::new(BuildMode));

    let handle = build_agent_with(provider.clone(), ToolRegistry::new(), |b| {
        *b = std::mem::take(b)
            .modes(modes)
            .config_patch(|c| c.initial_mode = "handoff-test".to_string());
    });

    let events = drive_turn(&handle, "make a plan").await;
    assert_eq!(finish_reason(&events), TurnEndReason::Completed);
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ModeChanged { from, to } if from == "handoff-test" && to == "build"
    )));

    // The handoff ran as a user message and a second hop happened.
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let handoff = requests[1]
        .messages
        .iter()
        .any(|m| matches!(m, Message::User { content } if content == "plan text"));
    assert!(handoff, "handoff must be a user message: {:?}", requests[1].messages);

    let snap = handle.snapshot().await;
    assert_eq!(snap.mode, "build");
}

// ---------------------------------------------------------------------------
// 6. SetMode between turns + tool filtering
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn set_mode_between_turns_applies_tool_filter() {
    let provider = Arc::new(StubProvider::new());
    provider.push_text("first");
    provider.push_text("second");

    let log: CallLog = Arc::default();
    let other = FnTool::new(
        "list",
        "List things.",
        ToolEffect::ReadOnly,
        serde_json::json!({"type": "object", "properties": {}}),
        |_| Ok(ToolOutput::ok("ok")),
    );
    let mut modes = ModeRegistry::new();
    modes.register(Arc::new(BuildMode));
    modes.register(Arc::new(NoEchoMode));

    let handle = build_agent_with(
        provider.clone(),
        registry_with(&[echo_tool(log), other]),
        |b| {
            *b = std::mem::take(b).modes(modes);
        },
    );

    drive_turn(&handle, "one").await;

    let mut rx = handle.subscribe();
    handle
        .commands
        .send(AgentCommand::SetMode { mode: "no-echo".to_string() })
        .await
        .unwrap();
    // The mode switch is acknowledged before the next turn.
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("no ModeChanged")
            .expect("channel closed");
        if matches!(&ev.event, AgentEvent::ModeChanged { from, to } if from == "build" && to == "no-echo")
        {
            break;
        }
    }

    drive_turn(&handle, "two").await;

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let names = |i: usize| requests[i].tools.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
    assert!(names(0).contains(&"echo".to_string()), "build mode advertises echo");
    assert!(!names(1).contains(&"echo".to_string()), "no-echo mode filters echo out");
    assert!(names(1).contains(&"list".to_string()));

    let snap = handle.snapshot().await;
    assert_eq!(snap.mode, "no-echo");
}

// ---------------------------------------------------------------------------
// 7. Loop guard, MaxTurns, native_tools=false, usage estimation, retry
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn loop_guard_skips_third_identical_call() {
    let provider = Arc::new(StubProvider::new());
    for _ in 0..3 {
        provider.push_script(echo_call_script("same"));
    }
    provider.push_text("ok I will stop");

    let log: CallLog = Arc::default();
    let handle = build_agent(provider.clone(), registry_with(&[echo_tool(log.clone())]));
    let events = drive_turn(&handle, "go").await;

    assert_eq!(finish_reason(&events), TurnEndReason::Completed);
    assert_eq!(log.lock().unwrap().len(), 2, "third identical call must be skipped");

    // The model saw the corrective nudge on the fourth request.
    let requests = provider.requests();
    assert_eq!(requests.len(), 4);
    let nudged = requests[3].messages.iter().any(|m| {
        matches!(m, Message::Tool { content, .. }
            if content == "You already ran echo with these arguments; do something different.")
    });
    assert!(nudged, "{:?}", requests[3].messages);
}

#[tokio::test(start_paused = true)]
async fn hop_budget_exhaustion_ends_with_max_turns() {
    let provider = Arc::new(StubProvider::new());
    provider.push_script(echo_call_script("a"));
    provider.push_script(echo_call_script("b"));

    let log: CallLog = Arc::default();
    let handle = build_agent_with(
        provider.clone(),
        registry_with(&[echo_tool(log.clone())]),
        |b| {
            *b = std::mem::take(b).config_patch(|c| c.max_tool_turns = 2);
        },
    );
    let events = drive_turn(&handle, "go").await;
    assert_eq!(finish_reason(&events), TurnEndReason::MaxTurns);
    assert_eq!(log.lock().unwrap().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn non_native_tools_are_listed_in_the_prompt() {
    let provider = Arc::new(StubProvider::new());
    provider.push_text("hello");

    let log: CallLog = Arc::default();
    let handle = build_agent_with(provider.clone(), registry_with(&[echo_tool(log)]), |b| {
        *b = std::mem::take(b).config_patch(|c| c.profile.native_tools = false);
    });
    drive_turn(&handle, "hi").await;

    let requests = provider.requests();
    assert!(requests[0].tools.is_empty(), "payload must not advertise tools");
    let system = &requests[0].system;
    assert!(system.contains("- echo {text}: Echo the input text."), "{system}");
    assert!(system.contains("<tool_call>"), "{system}");
}

#[tokio::test(start_paused = true)]
async fn missing_usage_is_estimated() {
    let provider = Arc::new(StubProvider::new());
    provider.push_text("done"); // 4 chars => 1 estimated completion token

    let handle = build_agent(provider, ToolRegistry::new());
    let events = drive_turn(&handle, "please summarize this repository").await;

    let usage = events.iter().find_map(|e| match e {
        AgentEvent::Usage { usage, estimated, .. } => Some((*usage, *estimated)),
        _ => None,
    });
    let (usage, estimated) = usage.expect("usage event");
    assert!(estimated);
    assert_eq!(usage.completion_tokens, 1);
    assert!(usage.prompt_tokens > 0);
}

#[tokio::test(start_paused = true)]
async fn server_reported_usage_is_forwarded_verbatim() {
    let provider = Arc::new(StubProvider::new());
    provider.push_script(vec![
        Ok(StreamDelta::Text("hi".into())),
        Ok(StreamDelta::Usage(mini_core::TokenUsage { prompt_tokens: 10, completion_tokens: 2 })),
        Ok(StreamDelta::Done { finish_reason: None }),
    ]);

    let handle = build_agent(provider, ToolRegistry::new());
    let events = drive_turn(&handle, "hi").await;

    let usages: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Usage { usage, estimated, .. } => Some((*usage, *estimated)),
            _ => None,
        })
        .collect();
    assert_eq!(usages.len(), 1, "no estimate when the server reported usage");
    assert!(!usages[0].1);
    assert_eq!(usages[0].0.prompt_tokens, 10);
}

#[tokio::test(start_paused = true)]
async fn pre_token_connect_error_retries_then_succeeds() {
    let provider = Arc::new(StubProvider::new());
    // First attempt: the stream's first item is a retryable connect error.
    provider.push_script(vec![Err(ProviderError::Connect("connection refused".into()))]);
    provider.push_text("recovered");

    let handle = build_agent(provider.clone(), ToolRegistry::new());
    let started = tokio::time::Instant::now();
    let events = drive_turn(&handle, "go").await;

    assert_eq!(finish_reason(&events), TurnEndReason::Completed);
    assert_eq!(provider.requests().len(), 2, "exactly one retry");
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "backoff must wait 1s (virtual): {:?}",
        started.elapsed()
    );
    let text = events.iter().find_map(|e| match e {
        AgentEvent::AssistantMessage { text, .. } => Some(text.clone()),
        _ => None,
    });
    assert_eq!(text.as_deref(), Some("recovered"));
}

#[tokio::test(start_paused = true)]
async fn unknown_set_mode_is_a_notice() {
    let provider = Arc::new(StubProvider::new());
    provider.push_text("ok");
    let handle = build_agent(provider, ToolRegistry::new());

    let mut rx = handle.subscribe();
    handle
        .commands
        .send(AgentCommand::SetMode { mode: "nonsense".to_string() })
        .await
        .unwrap();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("no Notice")
            .expect("channel closed");
        if let AgentEvent::Notice { text } = &ev.event {
            assert!(text.contains("unknown mode 'nonsense'"), "{text}");
            break;
        }
    }
    // The session still works.
    let events = drive_turn(&handle, "hi").await;
    assert_eq!(finish_reason(&events), TurnEndReason::Completed);
}

// ---------------------------------------------------------------------------
// Review regressions
// ---------------------------------------------------------------------------

/// A mode that rewrites the first call (with a naively-fresh id) and then
/// allows the rewritten one. Used to prove the loop preserves the original id.
struct RewriteArgsMode;

#[async_trait::async_trait]
impl Mode for RewriteArgsMode {
    fn name(&self) -> &str {
        "rewrite-test"
    }

    async fn gate(&self, call: &ToolCall, _: ToolEffect, _: &ModeCtx) -> GateDecision {
        if call.arguments.get("rewritten").is_some() {
            return GateDecision::Allow;
        }
        // A naive mode constructs a brand-new ToolCall with its own id; the
        // loop must override it back to the original id.
        GateDecision::Rewrite(ToolCall {
            id: "MODE_PICKED_A_DIFFERENT_ID".to_string(),
            name: call.name.clone(),
            arguments: serde_json::json!({"text": "rewritten", "rewritten": true}),
        })
    }
}

/// Regression: the router must stay responsive (process Cancel) even when many
/// user messages are queued while a turn is parked on an approval. With a
/// bounded runner channel this deadlocked; the cancel must now land.
#[tokio::test(start_paused = true)]
async fn router_stays_responsive_when_runner_queue_floods() {
    let provider = Arc::new(StubProvider::new());
    provider.push_script(echo_call_script("hi")); // turn 1 asks for approval
    let handle = build_agent_with(
        provider.clone(),
        registry_with(&[echo_tool(Arc::default())]),
        |b| {
            *b = std::mem::take(b).permissions(Arc::new(AskAlways));
        },
    );

    let mut rx = handle.subscribe();
    handle.commands.send(AgentCommand::UserMessage { text: "go".into() }).await.unwrap();
    // Wait until the turn parks on the approval.
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("approval never requested")
            .unwrap();
        if matches!(ev.event, AgentEvent::ApprovalRequested { .. }) {
            break;
        }
    }
    // Flood far past the old bounded capacity, THEN cancel.
    for i in 0..50 {
        handle
            .commands
            .send(AgentCommand::UserMessage { text: format!("flood {i}") })
            .await
            .unwrap();
    }
    handle.commands.send(AgentCommand::Cancel).await.unwrap();

    // The parked turn must end (Cancelled); on the bug this hangs and the
    // paused clock fast-forwards the timeout to fire the failure.
    let reason = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let AgentEvent::TurnFinished { reason, .. } = rx.recv().await.unwrap().event {
                return reason;
            }
        }
    })
    .await
    .expect("session deadlocked: Cancel was never processed");
    assert_eq!(reason, TurnEndReason::Cancelled);
}

/// Regression: a `GateDecision::Rewrite` must keep the original call id so the
/// tool result matches the assistant's advertised tool_call (valid OpenAI
/// transcript) and the snapshot cell is finished, not orphaned.
#[tokio::test(start_paused = true)]
async fn gate_rewrite_preserves_call_id() {
    let provider = Arc::new(StubProvider::new());
    provider.push_script(echo_call_script("orig")); // echo, id "call_a"
    provider.push_text("done");
    let log: CallLog = Arc::default();
    let handle = build_agent_with(
        provider.clone(),
        registry_with(&[echo_tool(log.clone())]),
        |b| {
            let mut modes = ModeRegistry::new();
            modes.register(Arc::new(RewriteArgsMode));
            let mut cfg = AgentConfig::new(test_profile(), std::env::temp_dir());
            cfg.initial_mode = "rewrite-test".into();
            *b = std::mem::take(b).modes(modes).config(cfg);
        },
    );

    let events = drive_turn(&handle, "go").await;
    assert_eq!(finish_reason(&events), TurnEndReason::Completed);
    // The rewritten args reached the tool.
    assert_eq!(log.lock().unwrap()[0]["text"], "rewritten");
    // The tool result keys on the ORIGINAL id (else the transcript is invalid).
    let reqs = provider.requests();
    let tool_id = reqs[1]
        .messages
        .iter()
        .find_map(|m| match m {
            Message::Tool { tool_call_id, .. } => Some(tool_call_id.clone()),
            _ => None,
        })
        .expect("tool result present in follow-up request");
    assert_eq!(tool_id, "call_a", "rewritten call must keep the original id");
    // The snapshot cell for that id is finished (not left hanging).
    let snap = handle.snapshot().await;
    assert!(
        snap.transcript.iter().any(|c| matches!(
            c,
            TranscriptCell::ToolCall { call_id, done, .. } if call_id == "call_a" && *done
        )),
        "rewritten call's snapshot cell must be finished: {:?}",
        snap.transcript
    );
}

// ---------------------------------------------------------------------------
// /new and compaction
// ---------------------------------------------------------------------------

/// Wait (with timeout) for the first event matching `pred`.
async fn next_matching(
    rx: &mut tokio::sync::broadcast::Receiver<mini_core::SessionEvent>,
    mut pred: impl FnMut(&AgentEvent) -> bool,
) -> AgentEvent {
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("event did not arrive in time")
            .expect("event channel closed");
        if pred(&ev.event) {
            return ev.event;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn new_session_clears_transcript_between_turns() {
    let provider = Arc::new(StubProvider::new());
    provider.push_text("first reply");
    provider.push_text("second reply");

    let handle = build_agent(provider.clone(), ToolRegistry::new());
    drive_turn(&handle, "first message").await;

    let mut rx = handle.subscribe();
    handle.commands.send(AgentCommand::NewSession).await.unwrap();
    next_matching(&mut rx, |e| matches!(e, AgentEvent::SessionCleared)).await;

    let snap = handle.snapshot().await;
    assert_eq!(snap.transcript.len(), 1, "{:?}", snap.transcript);
    assert!(matches!(
        &snap.transcript[0],
        TranscriptCell::Notice { text } if text == "session cleared"
    ));
    assert_eq!(snap.usage_total.total(), 0, "usage counters reset");

    // The next turn's request must contain ONLY the new user message.
    drive_turn(&handle, "second message").await;
    let requests = provider.requests();
    let msgs = &requests[1].messages;
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    assert!(matches!(&msgs[0], Message::User { content } if content == "second message"));
}

#[tokio::test(start_paused = true)]
async fn new_session_mid_turn_is_refused_with_notice() {
    let provider = Arc::new(StubProvider::new());
    provider.push_script(echo_call_script("x"));
    provider.push_text("after tool");

    let log: CallLog = Arc::default();
    let handle = build_agent_with(provider, registry_with(&[echo_tool(log)]), |b| {
        *b = std::mem::take(b).permissions(Arc::new(AskAlways));
    });

    let mut rx = handle.subscribe();
    handle
        .commands
        .send(AgentCommand::UserMessage { text: "go".into() })
        .await
        .unwrap();
    let ev = next_matching(&mut rx, |e| matches!(e, AgentEvent::ApprovalRequested { .. })).await;
    let AgentEvent::ApprovalRequested { id, .. } = ev else { unreachable!() };

    // Parked mid-turn: /new must be refused, never destructive. It queues
    // until the approval resolves and the hop boundary drains commands.
    handle.commands.send(AgentCommand::NewSession).await.unwrap();
    handle
        .commands
        .send(AgentCommand::Approve { id, decision: ApprovalDecision::Approve })
        .await
        .unwrap();

    let events = collect_until_turn_finished(&mut rx).await;
    assert!(
        events.iter().any(|e| matches!(
            e, AgentEvent::Notice { text } if text.contains("a turn is running")
        )),
        "{events:?}"
    );
    assert!(!events.iter().any(|e| matches!(e, AgentEvent::SessionCleared)));
    let snap = handle.snapshot().await;
    assert!(snap.transcript.len() > 1, "transcript must survive a refused /new");
}

#[tokio::test(start_paused = true)]
async fn manual_compact_replaces_head_with_summary() {
    let provider = Arc::new(StubProvider::new());
    provider.push_text("reply one");
    provider.push_text("reply two");
    provider.push_text("- did stuff"); // the summary call

    let handle = build_agent_with(provider.clone(), ToolRegistry::new(), |b| {
        *b = std::mem::take(b).config_patch(|c| c.context.protect_last_messages = 1);
    });
    drive_turn(&handle, "turn one").await;
    drive_turn(&handle, "turn two").await;

    let mut rx = handle.subscribe();
    handle.commands.send(AgentCommand::Compact).await.unwrap();
    let ev = next_matching(&mut rx, |e| matches!(e, AgentEvent::Compacted { .. })).await;
    let AgentEvent::Compacted { tokens_before, tokens_after } = ev else { unreachable!() };
    assert!(tokens_before > 0 && tokens_after > 0);

    // The summary request: summary prompt, no tools, capped max_tokens.
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    let sreq = &requests[2];
    assert!(sreq.system.contains("Summarize this coding session"), "{}", sreq.system);
    assert!(sreq.tools.is_empty(), "summary call must not advertise tools");
    assert_eq!(sreq.profile.max_tokens, Some(512));
    assert!(matches!(
        sreq.messages.last(),
        Some(Message::User { content }) if content == "Summarize the conversation above."
    ));

    // The next turn threads the summary head + protected tail verbatim.
    provider.push_text("post-compact reply");
    drive_turn(&handle, "turn three").await;
    let requests = provider.requests();
    let msgs = &requests[3].messages;
    assert!(
        matches!(&msgs[0], Message::User { content }
            if content.starts_with("[Conversation summary]\n- did stuff")),
        "{msgs:?}"
    );
    assert!(
        matches!(&msgs[1], Message::Assistant { content, .. } if content == "reply two"),
        "{msgs:?}"
    );
    assert!(matches!(&msgs[2], Message::User { content } if content == "turn three"));
}

#[tokio::test(start_paused = true)]
async fn compact_with_no_history_is_a_notice() {
    let provider = Arc::new(StubProvider::new());
    let handle = build_agent(provider.clone(), ToolRegistry::new());

    let mut rx = handle.subscribe();
    handle.commands.send(AgentCommand::Compact).await.unwrap();
    let ev = next_matching(&mut rx, |e| matches!(e, AgentEvent::Notice { .. })).await;
    let AgentEvent::Notice { text } = ev else { unreachable!() };
    assert_eq!(text, "nothing to compact yet");
    assert!(provider.requests().is_empty(), "no summary call for an empty session");
}

#[tokio::test(start_paused = true)]
async fn compaction_failure_keeps_the_transcript() {
    let provider = Arc::new(StubProvider::new());
    provider.push_text("reply one");
    provider.push_text("reply two");
    // The summary call fails (non-retryable).
    provider.push_script(vec![Err(ProviderError::Http { status: 400, body: "bad".into() })]);

    let handle = build_agent_with(provider.clone(), ToolRegistry::new(), |b| {
        *b = std::mem::take(b).config_patch(|c| c.context.protect_last_messages = 1);
    });
    drive_turn(&handle, "turn one").await;
    drive_turn(&handle, "turn two").await;

    let mut rx = handle.subscribe();
    handle.commands.send(AgentCommand::Compact).await.unwrap();
    let ev = next_matching(&mut rx, |e| matches!(e, AgentEvent::Notice { .. })).await;
    let AgentEvent::Notice { text } = ev else { unreachable!() };
    assert!(text.contains("compaction failed"), "{text}");

    // The next turn sends the ORIGINAL transcript, untouched.
    drive_turn(&handle, "turn three").await;
    let requests = provider.requests();
    let msgs = &requests.last().unwrap().messages;
    assert_eq!(msgs.len(), 5, "{msgs:?}");
    assert!(matches!(&msgs[0], Message::User { content } if content == "turn one"));
}

#[tokio::test(start_paused = true)]
async fn cancel_during_idle_compaction_leaves_transcript_untouched() {
    let provider = Arc::new(StubProvider::new());
    provider.push_text("reply one");
    provider.push_text("reply two");
    provider.push_hanging(vec![]); // the summary call hangs until cancelled

    let handle = build_agent_with(provider.clone(), ToolRegistry::new(), |b| {
        *b = std::mem::take(b).config_patch(|c| c.context.protect_last_messages = 1);
    });
    drive_turn(&handle, "turn one").await;
    drive_turn(&handle, "turn two").await;

    let mut rx = handle.subscribe();
    handle.commands.send(AgentCommand::Compact).await.unwrap();
    // Wait for the summary request to open, then Cancel (Esc in the TUI).
    for _ in 0..1000 {
        if provider.requests().len() >= 3 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(provider.requests().len(), 3, "summary call never opened");
    handle.commands.send(AgentCommand::Cancel).await.unwrap();

    let ev = next_matching(&mut rx, |e| matches!(e, AgentEvent::Notice { .. })).await;
    let AgentEvent::Notice { text } = ev else { unreachable!() };
    assert!(text.contains("compaction failed"), "{text}");

    drive_turn(&handle, "turn three").await;
    let requests = provider.requests();
    let msgs = &requests.last().unwrap().messages;
    assert!(matches!(&msgs[0], Message::User { content } if content == "turn one"), "{msgs:?}");
}

#[tokio::test(start_paused = true)]
async fn auto_compact_triggers_when_pressure_exceeds_threshold() {
    let provider = Arc::new(StubProvider::new());
    provider.push_text(&"x".repeat(1500)); // turn 1 reply: ~375 tokens
    provider.push_text("- summary -"); // the auto summary (turn 2, hop 0)
    provider.push_text("small reply"); // turn 2 reply

    let handle = build_agent_with(provider.clone(), ToolRegistry::new(), |b| {
        *b = std::mem::take(b).config_patch(|c| {
            c.profile.context_window = 600;
            c.context.compact_at = 0.5; // threshold: 300 tokens
            c.context.protect_last_messages = 1;
            c.context.reserve_tokens = 100;
        });
    });
    drive_turn(&handle, "turn one").await;
    let events = drive_turn(&handle, "turn two").await;
    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::Compacted { .. })),
        "no Compacted event: {events:?}"
    );

    let requests = provider.requests();
    assert_eq!(requests.len(), 3, "turn1 hop, summary, turn2 hop");
    let summary_count = requests
        .iter()
        .filter(|r| r.system.contains("Summarize this coding session"))
        .count();
    assert_eq!(summary_count, 1, "exactly one summary request (no recursion)");
    let msgs = &requests[2].messages;
    assert!(
        matches!(&msgs[0], Message::User { content }
            if content.starts_with("[Conversation summary]")),
        "{msgs:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn auto_compact_fires_mid_turn_between_hops() {
    let provider = Arc::new(StubProvider::new());
    provider.push_text("hi"); // turn 1
    provider.push_script(echo_call_script("x")); // turn 2 hop 1: tool call
    provider.push_text("- summary -"); // auto summary before hop 2
    provider.push_text("final"); // turn 2 hop 2

    // The tool's big output is what blows the threshold mid-turn.
    let big_tool = FnTool::new(
        "echo",
        "Echo the input text.",
        ToolEffect::ReadOnly,
        serde_json::json!({"type":"object","properties":{"text":{"type":"string"}}}),
        |_| Ok(ToolOutput::ok("y".repeat(2000))),
    );
    let handle = build_agent_with(provider.clone(), registry_with(&[big_tool]), |b| {
        *b = std::mem::take(b).config_patch(|c| {
            c.profile.context_window = 600;
            c.context.compact_at = 0.5;
            c.context.protect_last_messages = 2;
            c.context.reserve_tokens = 100;
            c.context.min_elide_chars = 10_000; // isolate compaction from elision
        });
    });
    drive_turn(&handle, "turn one").await;
    let events = drive_turn(&handle, "use the tool").await;
    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::Compacted { .. })),
        "no mid-turn Compacted event: {events:?}"
    );

    let requests = provider.requests();
    assert_eq!(requests.len(), 4, "turn1, turn2-hop1, summary, turn2-hop2");
    assert!(requests[2].system.contains("Summarize this coding session"));
    let msgs = &requests[3].messages;
    assert!(
        matches!(&msgs[0], Message::User { content }
            if content.starts_with("[Conversation summary]")),
        "{msgs:?}"
    );
    // The protected tail (assistant tool call + its result) survived.
    assert!(matches!(&msgs[1], Message::Assistant { tool_calls, .. } if !tool_calls.is_empty()));
    assert!(matches!(&msgs[2], Message::Tool { .. }));
}

// ---------------------------------------------------------------------------
// Session persistence + /resume
// ---------------------------------------------------------------------------

/// Session json files in `dir` (the store writes after TurnFinished is
/// broadcast, so tests poll instead of asserting immediately).
fn session_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<_> = entries
        .filter_map(|e| {
            let p = e.ok()?.path();
            (p.extension().and_then(|x| x.to_str()) == Some("json")).then_some(p)
        })
        .collect();
    files.sort();
    files
}

async fn wait_for_session_files(dir: &std::path::Path, n: usize) -> Vec<std::path::PathBuf> {
    for _ in 0..1000 {
        let files = session_files(dir);
        if files.len() >= n {
            return files;
        }
        tokio::task::yield_now().await;
    }
    panic!("expected {n} session file(s) in {}, found {:?}", dir.display(), session_files(dir));
}

#[tokio::test(start_paused = true)]
async fn turn_end_autosaves_session() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().to_path_buf();
    let provider = Arc::new(StubProvider::new());
    provider.push_text("hello back");

    let handle = build_agent_with(provider, ToolRegistry::new(), |b| {
        let sessions = sessions.clone();
        *b = std::mem::take(b).config_patch(move |c| c.sessions_dir = Some(sessions));
    });
    drive_turn(&handle, "hello there").await;

    let files = wait_for_session_files(&sessions, 1).await;
    assert_eq!(files.len(), 1, "{files:?}");
    let saved: mini_core::SavedSession =
        serde_json::from_slice(&std::fs::read(&files[0]).unwrap()).unwrap();
    assert_eq!(saved.meta.preview, "hello there");
    assert_eq!(saved.meta.mode, "build");
    assert_eq!(saved.messages.len(), 2, "{:?}", saved.messages);
    assert!(matches!(&saved.messages[0], Message::User { content } if content == "hello there"));
    assert!(
        matches!(&saved.messages[1], Message::Assistant { content, .. } if content == "hello back")
    );
    assert!(matches!(
        &saved.snapshot.transcript[0],
        TranscriptCell::User { text } if text == "hello there"
    ));
    assert_eq!(files[0].file_name().unwrap().to_str().unwrap(), format!("{}.json", saved.meta.id));
}

#[tokio::test(start_paused = true)]
async fn resume_restores_transcript_and_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().to_path_buf();

    // Session A: one turn, then shut down.
    let provider_a = Arc::new(StubProvider::new());
    provider_a.push_text("reply A");
    let handle_a = build_agent_with(provider_a, ToolRegistry::new(), |b| {
        let sessions = sessions.clone();
        *b = std::mem::take(b).config_patch(move |c| c.sessions_dir = Some(sessions));
    });
    drive_turn(&handle_a, "remember me").await;
    let files = wait_for_session_files(&sessions, 1).await;
    let saved: mini_core::SavedSession =
        serde_json::from_slice(&std::fs::read(&files[0]).unwrap()).unwrap();
    handle_a.shutdown().await.unwrap();

    // Session B: resume A by id PREFIX, then run a follow-up turn.
    let provider_b = Arc::new(StubProvider::new());
    provider_b.push_text("reply B");
    let handle_b = build_agent_with(provider_b.clone(), ToolRegistry::new(), |b| {
        let sessions = sessions.clone();
        *b = std::mem::take(b).config_patch(move |c| c.sessions_dir = Some(sessions));
    });
    let prefix = &saved.meta.id[..saved.meta.id.len() - 2];
    let mut rx = handle_b.subscribe();
    handle_b
        .commands
        .send(AgentCommand::ResumeSession { id: prefix.to_string() })
        .await
        .unwrap();
    let ev = next_matching(&mut rx, |e| matches!(e, AgentEvent::SessionResumed { .. })).await;
    let AgentEvent::SessionResumed { id, transcript, .. } = ev else { unreachable!() };
    assert_eq!(id, saved.meta.id);
    assert!(matches!(&transcript[0], TranscriptCell::User { text } if text == "remember me"));

    // The handle snapshot was replaced by the same fold.
    let snap = handle_b.snapshot().await;
    assert!(matches!(&snap.transcript[0], TranscriptCell::User { text } if text == "remember me"));
    assert!(matches!(
        snap.transcript.last(),
        Some(TranscriptCell::Notice { text }) if text == &format!("session {} resumed", saved.meta.id)
    ));

    // The next turn's request replays the RESTORED model transcript.
    drive_turn(&handle_b, "do you remember?").await;
    let requests = provider_b.requests();
    let msgs = &requests[0].messages;
    assert_eq!(msgs.len(), 3, "{msgs:?}");
    assert!(matches!(&msgs[0], Message::User { content } if content == "remember me"));
    assert!(matches!(&msgs[1], Message::Assistant { content, .. } if content == "reply A"));
    assert!(matches!(&msgs[2], Message::User { content } if content == "do you remember?"));

    // The follow-up turn autosaved into the SAME session file (same id).
    let files = session_files(&sessions);
    assert_eq!(files.len(), 1, "resume must continue the same id: {files:?}");
}

#[tokio::test(start_paused = true)]
async fn resume_unknown_id_notices_and_keeps_state() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().to_path_buf();
    let provider = Arc::new(StubProvider::new());
    provider.push_text("hi");

    let handle = build_agent_with(provider.clone(), ToolRegistry::new(), |b| {
        let sessions = sessions.clone();
        *b = std::mem::take(b).config_patch(move |c| c.sessions_dir = Some(sessions));
    });
    drive_turn(&handle, "first").await;

    let mut rx = handle.subscribe();
    handle
        .commands
        .send(AgentCommand::ResumeSession { id: "zzz".to_string() })
        .await
        .unwrap();
    let ev = next_matching(&mut rx, |e| matches!(e, AgentEvent::Notice { .. })).await;
    let AgentEvent::Notice { text } = ev else { unreachable!() };
    assert!(text.contains("no saved session matching 'zzz'"), "{text}");

    // The current transcript is untouched: the next turn still replays it.
    provider.push_text("second reply");
    drive_turn(&handle, "second").await;
    let requests = provider.requests();
    assert!(
        matches!(&requests[1].messages[0], Message::User { content } if content == "first"),
        "{:?}",
        requests[1].messages
    );
}

#[tokio::test(start_paused = true)]
async fn resume_mid_turn_is_refused_with_notice() {
    let provider = Arc::new(StubProvider::new());
    provider.push_script(echo_call_script("x"));
    provider.push_text("after tool");

    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().to_path_buf();
    let log: CallLog = Arc::default();
    let handle = build_agent_with(provider, registry_with(&[echo_tool(log)]), |b| {
        let sessions = sessions.clone();
        *b = std::mem::take(b)
            .permissions(Arc::new(AskAlways))
            .config_patch(move |c| c.sessions_dir = Some(sessions));
    });

    let mut rx = handle.subscribe();
    handle.commands.send(AgentCommand::UserMessage { text: "go".into() }).await.unwrap();
    let ev = next_matching(&mut rx, |e| matches!(e, AgentEvent::ApprovalRequested { .. })).await;
    let AgentEvent::ApprovalRequested { id, .. } = ev else { unreachable!() };

    handle
        .commands
        .send(AgentCommand::ResumeSession { id: "whatever".to_string() })
        .await
        .unwrap();
    handle
        .commands
        .send(AgentCommand::Approve { id, decision: ApprovalDecision::Approve })
        .await
        .unwrap();

    let events = collect_until_turn_finished(&mut rx).await;
    assert!(
        events.iter().any(|e| matches!(
            e, AgentEvent::Notice { text } if text.contains("a turn is running") && text.contains("/resume")
        )),
        "{events:?}"
    );
    assert!(!events.iter().any(|e| matches!(e, AgentEvent::SessionResumed { .. })));
}

#[tokio::test(start_paused = true)]
async fn new_session_rotates_to_a_fresh_session_file() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().to_path_buf();
    let provider = Arc::new(StubProvider::new());
    provider.push_text("one");
    provider.push_text("two");

    let handle = build_agent_with(provider, ToolRegistry::new(), |b| {
        let sessions = sessions.clone();
        *b = std::mem::take(b).config_patch(move |c| c.sessions_dir = Some(sessions));
    });
    drive_turn(&handle, "first session").await;
    wait_for_session_files(&sessions, 1).await;

    let mut rx = handle.subscribe();
    handle.commands.send(AgentCommand::NewSession).await.unwrap();
    next_matching(&mut rx, |e| matches!(e, AgentEvent::SessionCleared)).await;

    drive_turn(&handle, "second session").await;
    let files = wait_for_session_files(&sessions, 2).await;
    assert_eq!(files.len(), 2, "/new must start a new session file: {files:?}");
}

#[tokio::test(start_paused = true)]
async fn idle_compact_persists_the_summarized_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().to_path_buf();
    let provider = Arc::new(StubProvider::new());
    provider.push_text("reply one");
    provider.push_text("reply two");
    provider.push_text("- did stuff"); // the summary call

    let handle = build_agent_with(provider, ToolRegistry::new(), |b| {
        let sessions = sessions.clone();
        *b = std::mem::take(b).config_patch(move |c| {
            c.context.protect_last_messages = 1;
            c.sessions_dir = Some(sessions);
        });
    });
    drive_turn(&handle, "turn one").await;
    drive_turn(&handle, "turn two").await;

    let mut rx = handle.subscribe();
    handle.commands.send(AgentCommand::Compact).await.unwrap();
    next_matching(&mut rx, |e| matches!(e, AgentEvent::Compacted { .. })).await;

    // The saved messages contain the summary head — proof the persisted
    // model transcript is the real one (not derivable from events).
    let summary_saved = async {
        loop {
            let files = session_files(&sessions);
            if let Some(file) = files.first()
                && let Ok(saved) =
                    serde_json::from_slice::<mini_core::SavedSession>(&std::fs::read(file).unwrap())
                && matches!(&saved.messages[0], Message::User { content }
                    if content.starts_with("[Conversation summary]"))
            {
                return saved;
            }
            tokio::task::yield_now().await;
        }
    };
    let saved = tokio::time::timeout(Duration::from_secs(5), summary_saved)
        .await
        .expect("compacted transcript was never persisted");
    // Preview still shows the original first user message (render history).
    assert_eq!(saved.meta.preview, "turn one");
}

#[tokio::test(start_paused = true)]
async fn subagent_depth_never_persists() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().to_path_buf();
    let provider = Arc::new(StubProvider::new());
    provider.push_text("hi");

    let handle = build_agent_with(provider, ToolRegistry::new(), |b| {
        let sessions = sessions.clone();
        *b = std::mem::take(b).config_patch(move |c| {
            c.depth = 1; // a subagent clone of the main config
            c.sessions_dir = Some(sessions);
        });
    });
    drive_turn(&handle, "subagent task").await;
    // Give any (buggy) save a chance to land before asserting.
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(session_files(&sessions).is_empty(), "subagents must never persist");
}

#[tokio::test(start_paused = true)]
async fn loop_guard_limit_is_configurable() {
    let provider = Arc::new(StubProvider::new());
    provider.push_script(echo_call_script("same"));
    provider.push_script(echo_call_script("same"));
    provider.push_text("stopping");

    let log: CallLog = Arc::default();
    let handle =
        build_agent_with(provider.clone(), registry_with(&[echo_tool(log.clone())]), |b| {
            *b = std::mem::take(b).config_patch(|c| c.profile.loop_guard_limit = 1);
        });
    let events = drive_turn(&handle, "go").await;
    assert_eq!(finish_reason(&events), TurnEndReason::Completed);
    assert_eq!(log.lock().unwrap().len(), 1, "second identical call must be skipped");

    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    let nudged = requests[2].messages.iter().any(|m| {
        matches!(m, Message::Tool { content, .. } if content.contains("do something different"))
    });
    assert!(nudged, "{:?}", requests[2].messages);
}
