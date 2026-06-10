# mini-code — Final Architecture (synthesis)

**Base: Design 2.** Grafts: D3's seq/snapshot protocol discipline, unified extractor chain, loop guard, and arg coercion; D1's reasoning handling, tool-gated plan mode, and truncation discipline. All fff-search and provider-quirk surfaces corrected against the research ground truth.

---

## 0. Contradictions in the candidate designs vs. research (all corrected below)

1. **D1's fff code is wrong**: `FFFQuery::parse(query, FFFMode::Ai)` and `GrepSearchOptions::from(AiGrepConfig)` don't exist. Real API: `QueryParser::default().parse(q)` for files, `QueryParser::new(AiGrepConfig).parse(q)` for grep; `FFFMode::Ai` is a `FilePickerOptions` field (and the default is `Neovim` — must be set explicitly). D1 also wrote `FilePickerOptions { root: cwd }` — the field is `base_path: String`.
2. **All three designs** use reqwest feature `rustls-tls` — renamed to **`rustls`** in reqwest 0.13.
3. **D2 and D3 omit reasoning handling entirely.** Research B4: capture `delta.reasoning_content` AND `delta.reasoning` (vLLM renamed it) AND inline `<think>` tags; render separately; **never** send reasoning back in history.
4. **D3 pins fff-search at "0.9"** — must be `=0.9.1` (177 versions, fast nightly cadence).
5. **D1 uses tokio 1.45** — current is 1.52.
6. **D1's claim that some llama.cpp builds 400 on `stream_options`** is unsupported; research says always send `stream_options: {"include_usage": true}` (harmless where ignored; OpenRouter treats it as a deprecated no-op). We keep a per-profile escape hatch but default **on**.
7. **No design solved multiline input**: `tui-textarea` 0.7 pins ratatui 0.29 and will not build against ratatui 0.30. Use **`ratatui-textarea` 0.9.1** (official ratatui-org fork).
8. **D3's minijinja** is unnecessary weight; `{var}` substitution (≈30 lines) covers the templating requirement.
9. **None handle the fff watcher-overflow edge** (`MAX_OVERFLOW_FILES = 1024` — `npm install` can exhaust it): the facade exposes `refresh()` → `trigger_full_rescan_async`, and the bash tool triggers it after package-manager-looking commands (cheap heuristic, best effort).
10. **Assembler rules from research B1 missing in all designs to varying degrees**: Ollama #15457 (all deltas `index: 0` for multiple calls — a new `id`/`function.name` at a repeated index starts a NEW call); llama.cpp #20198 (`arguments` may arrive as a JSON object, not string); `finish_reason: "tool"` (llama.cpp docs) must be accepted; `"stop"` with accumulated tool calls is still a tool-call turn; EOF without `[DONE]` is a normal end.

---

## 1. Workspace layout

```
mini-code/
├── Cargo.toml                  # [workspace] resolver = "3", edition 2024, rust-version 1.91
└── crates/
    ├── mini-core/              # THE embeddable library: protocol, traits, agent loop, built-in
    │                           #   modes/policies/extractors/strategies. Deps: tokio, serde,
    │                           #   futures, tokio-util, async-trait, thiserror, indexmap.
    │                           #   NO reqwest, NO fff-search, NO ratatui.
    ├── mini-provider-openai/   # reqwest + eventsource-stream + quirk-hardened delta assembly.
    ├── mini-tools/             # builtin tools: fs, bash, fff-search facade, spawn_agent.
    ├── mini-tui/               # lib: ratatui frontend. Depends ONLY on mini-core.
    └── mini-cli/               # bin `mini-code`: clap + figment + wiring.rs + runs the TUI.
```

**Dependency direction (Cargo-enforced):**

```
mini-cli ─→ mini-tui ─────────────┐
   │  ├──→ mini-tools ────────────┼──→ mini-core ──→ (tokio, serde, futures, tokio-util)
   │  └──→ mini-provider-openai ──┘
future: mini-server (ws/JSON-RPC) ──→ mini-core (+tools +provider), NOT mini-tui
```

`mini-tui` never sees a `Tool` or `Provider` — it renders `SessionEvent`s and sends `AgentCommand`s. That dependency edge is the permanent, compiler-checked proof that a websocket frontend can replace it. The protocol lives in `mini-core::protocol` (a serde-only module with D3's discipline — `#[non_exhaustive]`, snake_case tags, additive-only, JSON snapshot tests in CI) rather than a sixth crate: the future frontend embeds the harness, so it needs `mini-core` anyway.

### Module map

```
mini-core/src/
  lib.rs                 # public API re-exports
  protocol/              # serde-only; NO logic (CI snapshot tests freeze the JSON shapes)
    ids.rs               #   TurnId(u64), ApprovalId(u64), AgentId(String)
    event.rs             #   SessionEvent{seq}, AgentEvent, TurnEndReason
    command.rs           #   AgentCommand, ApprovalDecision
    snapshot.rs          #   SessionSnapshot, TranscriptCell
  types.rs               # Message, ToolCall, TokenUsage, FinishReason
  provider.rs            # Provider trait, CompletionRequest, StreamDelta, ProviderError
  tool.rs                # Tool trait, ToolSpec, ToolEffect, ToolCtx, ToolOutput, ToolRegistry
  extract.rs             # ToolCallExtractor trait, RawAssistantOutput, repair_json()
  extractors/            #   native.rs, json_block.rs, xml_tag.rs
  mode.rs                # Mode trait, GateDecision, ModeTransition, ModeCtx, Asker, ModeRegistry
  modes/                 #   build.rs, plan_classic.rs, plan_toolgated.rs (D1's present_plan)
  permission.rs          # PermissionPolicy trait, PermissionDecision, PolicyCtx
  policies/              #   auto.rs, ask_mutations.rs, allowlist.rs
  subagent.rs            # SubagentStrategy trait, SubagentCtx, AgentSpawner
  subagents/             #   one_shot.rs, supervised.rs
  prompt.rs              # PromptTemplate ({var} substitution only)
  config.rs              # Config/ModelProfile/... serde structs ONLY (loading lives in mini-cli)
  agent/
    mod.rs               # Agent, AgentBuilder
    handle.rs            # AgentHandle, EventSink (seq assignment, subagent nesting), router task
    run.rs               # turn loop (~300 lines, the heart)
    assemble.rs          # ToolCallAssembler (research-B1 rules)
    transcript.rs        # Transcript (Vec<Message> + estimates + snapshot())
    context.rs           # ContextPolicy (plain struct — auto-compact threshold + elide oldest tool outputs; NOT a trait)
    compact.rs           # compaction: cut_index + one-shot summary via Provider::complete (no hop-loop recursion)
  slash.rs               # shared slash-command parsing (/new /compact /resume /help /quit) for frontends
  session_store.rs       # session persistence: one {id}.json per session (meta + model messages + snapshot)

mini-provider-openai/src/
  lib.rs  client.rs      # POST {base_url}/chat/completions, retry/backoff (3x, pre-token only)
  wire.rs                # serde request/chunk structs — every field Option + #[serde(default)]
  stream.rs              # bytes_stream → eventsource-stream → StreamDelta (quirk table §5)

mini-tools/src/
  lib.rs                 # pub fn builtin_tools(cfg, search, strategy, spawner) -> Vec<Arc<dyn Tool>>
  read_file.rs write_file.rs edit_file.rs bash.rs ls.rs
  search/
    mod.rs               # SearchIndex facade — the ONLY module touching fff-search (churn firewall)
    find_files.rs grep.rs
  spawn_agent.rs         # 20-line adapter over Arc<dyn SubagentStrategy>
  truncate.rs            # shared output shaping (head+tail, elision marker, tail-biased for bash)

mini-tui/src/
  lib.rs                 # pub async fn run(handle: AgentHandle, opts: TuiOptions) -> Result<()>
  app.rs                 # AppState rebuilt purely from SessionEvent + snapshot()
  input.rs               # ratatui-textarea multiline editor + keymap → AgentCommand
  view/                  # chat.rs, toolcall.rs, approval.rs, picker.rs, status.rs, thinking.rs

mini-cli/src/
  main.rs cli.rs config_load.rs   # figment layering
  wiring.rs              # THE registration site — every "register it" line lives here
  logging.rs             # tracing → file (TUI owns the terminal)
```

---

## 2. Protocol — the frontend contract

```rust
// mini-core/src/protocol/ids.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TurnId(pub u64);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ApprovalId(pub u64);
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AgentId(pub String);            // "main", "sub-1", "sub-1.2" — readable in logs/UI
```

```rust
// mini-core/src/protocol/event.rs
#[derive(Debug, Clone, Serialize)]
pub struct SessionEvent { pub seq: u64, pub event: AgentEvent }   // seq: gap detect → snapshot()

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AgentEvent {
    SessionReady      { model: String, mode: String, cwd: String },
    TurnStarted       { turn: TurnId },
    AssistantDelta    { turn: TurnId, text: String },
    ReasoningDelta    { turn: TurnId, text: String },              // <think>/reasoning_content; dim pane
    AssistantMessage  { turn: TurnId, text: String },              // finalized, extractor-stripped
    ToolCallPending   { turn: TurnId, call: ToolCall, effect: ToolEffect, via: String }, // via = extractor name
    ApprovalRequested { id: ApprovalId, call: ToolCall, effect: ToolEffect, reason: String },
    ApprovalResolved  { id: ApprovalId, decision: ApprovalDecision },
    Question          { id: ApprovalId, prompt: String, options: Vec<String> }, // modes ask the human
    ToolCallStarted   { call_id: String },
    ToolCallProgress  { call_id: String, chunk: String },          // live bash tail
    ToolCallFinished  { call_id: String, output: String, is_error: bool, truncated: bool, duration_ms: u64 },
    ModeChanged       { from: String, to: String },
    PlanProduced      { plan_markdown: String },
    SubagentStarted   { agent: AgentId, task: String, depth: u8 },
    SubagentEvent     { agent: AgentId, event: Box<AgentEvent> },  // full nested fidelity
    SubagentFinished  { agent: AgentId, result_preview: String },
    Usage             { turn: TurnId, usage: TokenUsage, estimated: bool },
    TurnFinished      { turn: TurnId, reason: TurnEndReason },
    Error             { message: String, recoverable: bool },
    Notice            { text: String },
}

#[derive(Debug, Clone, Copy, Serialize)] #[serde(rename_all = "snake_case")]
pub enum TurnEndReason { Completed, Cancelled, MaxTurns, Error }
```

```rust
// mini-core/src/protocol/command.rs — what flows back in, from TUI today, JSON-RPC tomorrow
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AgentCommand {
    UserMessage { text: String },
    Approve     { id: ApprovalId, decision: ApprovalDecision },
    Answer      { id: ApprovalId, text: String },                  // reply to Question
    Cancel,
    SetMode     { mode: String },
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)] #[serde(rename_all = "snake_case")]
pub enum ApprovalDecision { Approve, ApproveSession, Deny, DenyWithMessage(String) }
```

```rust
// mini-core/src/protocol/snapshot.rs — lag/late-join recovery (D3 graft)
#[derive(Debug, Clone, Serialize)]
pub struct SessionSnapshot {
    pub seq: u64,                              // resume point
    pub model: String,
    pub mode: String,
    pub transcript: Vec<TranscriptCell>,       // replayable render model
    pub pending_approval: Option<(ApprovalId, ToolCall)>,
    pub usage_total: TokenUsage,
}
```

**Channel topology.** Events out: `tokio::sync::broadcast::Sender<SessionEvent>` (capacity 2048); the `EventSink` assigns `seq` from an `AtomicU64` and nests subagent events. Commands in: `mpsc::Sender<AgentCommand>` (capacity 64) into the router task. The documented contract for any consumer: on `RecvError::Lagged`, call `handle.snapshot()`, rebuild, resume at `seq`. A future websocket frontend is exactly:

```rust
let mut events = handle.subscribe();
loop { tokio::select! {
    Ok(ev) = events.recv()    => ws.send(serde_json::to_string(&ev)?).await?,  // Lagged → snapshot()
    Some(Ok(m)) = ws.next()   => handle.commands.send(serde_json::from_str(&m.to_text()?)?).await?,
}}
```

```rust
// mini-core/src/agent/handle.rs
#[derive(Clone)]
pub struct EventSink { tx: broadcast::Sender<SessionEvent>, seq: Arc<AtomicU64>, wrap: Vec<AgentId> }
impl EventSink {
    pub fn emit(&self, ev: AgentEvent);                 // wraps through `wrap`, stamps seq, ignores no-receiver
    pub fn nested(&self, agent: AgentId) -> EventSink;  // subagent events nest for free
}
```

---

## 3. Core types

```rust
// mini-core/src/types.rs
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum Message {
    System    { content: String },
    User      { content: String },
    Assistant { content: String, #[serde(default)] tool_calls: Vec<ToolCall> },
    Tool      { tool_call_id: String, content: String },
}
// NOTE: reasoning is deliberately NOT representable in Message — it can never be echoed back (research B4).

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,                       // synthesized "call_{n}" when the server omits it
    pub name: String,
    pub arguments: serde_json::Value,     // post-repair/coercion: always a JSON object
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct TokenUsage { pub prompt_tokens: u32, pub completion_tokens: u32 }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FinishReason { Stop, ToolCalls, Length, Other(String) }
```

---

## 4. Agent API & turn lifecycle

```rust
// mini-core/src/agent/mod.rs
pub struct AgentBuilder { /* slots below */ }
impl AgentBuilder {
    pub fn provider(self, p: Arc<dyn Provider>) -> Self;
    pub fn tools(self, reg: ToolRegistry) -> Self;
    pub fn modes(self, reg: ModeRegistry) -> Self;
    pub fn permissions(self, p: Arc<dyn PermissionPolicy>) -> Self;
    pub fn extractors(self, chain: Vec<Arc<dyn ToolCallExtractor>>) -> Self;  // order = priority
    pub fn config(self, cfg: AgentConfig) -> Self;
    pub fn config_patch(self, f: impl FnOnce(&mut AgentConfig)) -> Self;      // subagent ergonomics
    pub fn build(self) -> Result<Agent, BuildError>;                          // validates names/refs
}

pub struct AgentConfig {
    pub profile: ModelProfile,
    pub system_prompt: PromptTemplate,
    pub max_tool_turns: u32,              // default 24
    pub context: ContextPolicy,           // plain struct: { reserve_tokens, elide_tool_outputs }
    pub cwd: PathBuf,
}

impl Agent { pub fn builder() -> AgentBuilder; pub fn spawn(self) -> AgentHandle; }

pub struct AgentHandle { pub commands: mpsc::Sender<AgentCommand>, /* shared */ }
impl AgentHandle {
    pub fn subscribe(&self) -> broadcast::Receiver<SessionEvent>;
    pub async fn snapshot(&self) -> SessionSnapshot;
    /// Headless drive (subagents, eval scripts, the smoke test): send text, await TurnFinished.
    pub async fn run_to_completion(&self, text: String, cancel: CancellationToken)
        -> Result<TurnOutcome, AgentError>;                 // { final_text, usage, reason }
    pub async fn shutdown(self) -> Result<(), AgentError>;
}
```

**Concurrency: two tasks, one shared map (D2).**

1. **Router task** owns the command receiver and stays responsive mid-turn: `Approve`/`Answer` resolve oneshots in `PendingApprovals: Mutex<HashMap<ApprovalId, oneshot::Sender<ApprovalDecision | String>>>`; `Cancel` → `turn_token.cancel()`; `UserMessage`/`SetMode` forward to the runner over an internal `mpsc(8)` (mid-turn messages queue until the turn ends — documented, no interleaving).
2. **Runner task** executes turns.

**Turn lifecycle** (`agent/run.rs`):

```
UserMessage → transcript.push(User) → emit TurnStarted
for hop in 0..max_tool_turns:
  1. mode = modes.current(); tools = mode.filter_tools(&registry)
     system = prompt.render({cwd, os, mode_fragment});  context.fit(&mut transcript, &profile)
  2. stream = provider.complete(req, cancel).await
       retryable err (connect/5xx, pre-token) → backoff ×3 → else Error{recoverable:false} + TurnFinished(Error)
     select! { biased;
       _ = cancel.cancelled() => finish_cancelled(),
       delta => match {
         Text       → accumulate + emit AssistantDelta
         Reasoning  → emit ReasoningDelta (accumulated separately, NEVER pushed to transcript)
         ToolCallDelta → assembler.feed(d)
         Usage      → emit Usage{estimated:false}     // absent (LM Studio) → chars/4, estimated:true
         Done | EOF → break                            // missing finish_reason tolerated
         Err mid-stream → salvage text, Error{recoverable:true}, break
       }}
  3. raw = RawAssistantOutput { text, native_calls: assembler.take(), finish_reason }
     extracted = profile.extractors chain → first Some wins (default ["native","xml_tag","json_block"])
     transcript.push(Assistant { cleaned_text, calls });  emit AssistantMessage
  4. calls empty → mode.on_turn_end(&transcript, &mode_ctx).await:
       Stay                  → emit TurnFinished(Completed); return
       SwitchTo{mode,handoff}→ switch + emit ModeChanged; push handoff as User msg; continue
  5. per call, SEQUENTIALLY (small models assume ordering):
       emit ToolCallPending{via}
       loop-guard (D3): identical (name,args) as previous hop twice → tool-result
         "You already ran this with the same arguments; do something different." ; continue
       a. mode.gate(call, effect, ctx).await:
            Deny{reason_for_model} → Tool message with reason (model self-corrects); continue
            Rewrite(new_call)      → recurse (Box::pin)
       b. policy.check(call, effect, ctx).await:
            Deny{reason} → Tool message; continue
            Ask{reason}  → pending.insert(id, tx); emit ApprovalRequested;
                           select!{ rx, cancel } → emit ApprovalResolved; policy.record(call, &d)
            Deny / DenyWithMessage(m) from human → Tool message "user denied: {m}"; continue
       c. registry coerces args against schema ("42"→42, "true"→true); validation failure →
          Tool message "Invalid args for read_file: missing 'path'. Schema: {...}"   (D3 graft)
       d. emit ToolCallStarted → tool.run(args, ctx) raced against cancel/timeout
          → emit ToolCallFinished → transcript.push(Tool{...})
TurnFinished(MaxTurns) when hops exhausted.
```

**Cancellation invariant (D2, kept verbatim):** `finish_cancelled` backfills a synthetic `Message::Tool { content: "[cancelled by user]" }` for every assistant `tool_call` lacking a result — the transcript is always a valid OpenAI conversation; the next request never 400s. Token hierarchy `session → turn → tool-call → subagent` via `CancellationToken::child_token()`; one `Cancel` tears down the whole tree (bash children die via `kill_on_drop` + process-group kill).

**Error doctrine:** unknown tool, bad args, edit_file mismatch, tool timeout → *tool-result text* (corrective signal, model retries). Only transport failures surface as `Error` events.

**Session persistence & resume (`session_store.rs`, added 2026-06-10).** When `AgentConfig::sessions_dir` is set AND `depth == 0` (subagents never persist), the runner autosaves the session after every turn end (all reasons), after idle `/compact`, and twice around a resume. Files live at `{sessions_dir}/{id}.json` (the CLI uses `~/.mini-code/project/{encoded-cwd}/sessions/`); ids are sortable `YYYYMMDD-HHMMSS-xxxx` (UTC + hash suffix, no uuid/chrono deps); writes are temp-file + rename. Each file is self-contained (`version` field, no index.json): metadata for the picker plus **both transcript halves** — the model-facing `Vec<Message>` is NOT derivable from events (compaction rewrites it silently), so it is saved alongside the render `SessionSnapshot`. Resume (`AgentCommand::ResumeSession { id }`, prefix-resolved; idle-only like `/new`, mid-turn → corrective Notice) restores the model transcript directly and emits `AgentEvent::SessionResumed { id, transcript, usage_total }` carrying the full render state, so the snapshot fold invariant holds for every live frontend; a resumed session continues the SAME id, while `/new` rotates to a fresh one. Persistence failures Notice once and never brick the session; bare `/resume` is `SlashOutcome::PickSession` (the TUI opens a picker over `session_store::list`), and `--resume [id]` does the same from the command line (latest when bare).

---

## 5. Provider & quirk handling

```rust
// mini-core/src/provider.rs
pub struct CompletionRequest {
    pub system: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,             // empty or profile.native_tools=false → omitted from payload
    pub profile: ModelProfile,
}

#[derive(Debug, Clone)]
pub enum StreamDelta {
    Text(String),
    Reasoning(String),                    // reasoning_content | reasoning | inline <think> scan (D1 graft)
    ToolCallDelta(ToolCallDelta),
    Usage(TokenUsage),
    Done { finish_reason: Option<FinishReason> },
}
#[derive(Debug, Clone)]
pub struct ToolCallDelta { pub index: u32, pub id: Option<String>,
                           pub name: Option<String>, pub arguments_fragment: String }

/// dyn-dispatched → #[async_trait] (AFIT is stable on 1.91 but still not dyn-compatible).
#[async_trait::async_trait]
pub trait Provider: Send + Sync {
    fn name(&self) -> &str;
    async fn complete(&self, req: CompletionRequest, cancel: CancellationToken)
        -> Result<BoxStream<'static, Result<StreamDelta, ProviderError>>, ProviderError>;
}
```

`mini-provider-openai`: reqwest 0.13 (`rustls` feature — renamed from `rustls-tls`) → `resp.bytes_stream().eventsource()` (eventsource-stream 0.2.3; **not** reqwest-eventsource, which pins reqwest 0.12). Quirk table, each rule sourced from research B1–B4:

| Quirk | Handling (in `wire.rs`/`stream.rs`/`assemble.rs`) |
|---|---|
| Missing/null `finish_reason`; EOF without `[DONE]` | `Done { finish_reason: None }`; never an error |
| `finish_reason: "tool"` (llama.cpp) | mapped to `FinishReason::ToolCalls` |
| `"stop"` but tool calls were accumulated | treated as a tool-call turn |
| Ollama #15457: multiple calls all at `index: 0` | assembler starts a **new** call when a delta carries a new `id` or `function.name`, even at a repeated index |
| `function.arguments` as JSON **object** not string (llama.cpp #20198) | wire type `StringOrObject` untagged enum; object → `to_string()` |
| Missing `tool_call.id` | synthesize `call_{n}` |
| Truncated/trailing-comma/single-quote JSON args | `repair_json()` (shared with text extractors) before `serde_json` |
| SSE comment lines (`: OPENROUTER PROCESSING`) | ignored per SSE spec (eventsource-stream does this) |
| Mid-stream top-level `error` object, HTTP 200 (OpenRouter) | wire chunk has `error: Option<ErrorObj>` → `ProviderError::MidStream` |
| Reasoning field divergence | serde: `reasoning_content` + alias `reasoning`; fallback inline `<think>…</think>` splitter on content |
| Usage reporting | always send `stream_options: {"include_usage": true}` (profile escape hatch `send_stream_options=false`); accept usage chunk with empty choices anywhere near end; absent → chars/4 estimate, `Usage{estimated:true}` |
| Unknown/extra fields, role re-sent per chunk | all wire fields `Option` + `#[serde(default)]`; no `deny_unknown_fields` |
| Model can't do native tools | `profile.native_tools=false` → omit `tools` from payload; core appends a 6-line tool list + call format to the system prompt; text extractors carry the load |

---

## 6. Tools

```rust
// mini-core/src/tool.rs
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,              // ONE sentence — these land in model context
    pub parameters: serde_json::Value,    // flat: string/int/bool only, ≤4 params
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)] #[serde(rename_all = "snake_case")]
pub enum ToolEffect { ReadOnly, Mutating, Execute }

pub struct ToolCtx {
    pub cwd: PathBuf,
    pub call_id: String,
    pub cancel: CancellationToken,
    pub events: EventSink,                // ToolCallProgress streaming
    pub depth: u8,                        // subagent nesting depth
    pub limits: OutputLimits,             // { max_bytes: 16384, max_lines: 400, bash_timeout: 120s }
}

pub struct ToolOutput { pub content: String, pub is_error: bool, pub truncated: bool }

#[async_trait::async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;
    fn effect(&self) -> ToolEffect { ToolEffect::ReadOnly }
    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError>;
}

#[derive(Default, Clone)]
pub struct ToolRegistry { tools: indexmap::IndexMap<String, Arc<dyn Tool>> }  // insertion order = prompt order
impl ToolRegistry {
    pub fn register(&mut self, t: Arc<dyn Tool>) -> &mut Self;
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>>;
    pub fn specs(&self) -> Vec<ToolSpec>;
    pub fn names(&self) -> Vec<String>;
    pub fn subset(&self, names: &[&str]) -> ToolRegistry;
    pub fn filter(&self, f: impl Fn(&dyn Tool) -> bool) -> ToolRegistry;
    /// Coerce args against the schema, then run; validation failure → ToolOutput{is_error}.
    pub async fn dispatch(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolOutput;
}
```

**No service locator** — constructor injection: `FindFilesTool::new(Arc<SearchIndex>)`, `SpawnAgentTool::new(Arc<dyn SubagentStrategy>, AgentSpawner)`.

Builtins (all outputs through `truncate.rs`; bash truncation is **tail-biased** — errors are at the end, D1 graft):

| Tool | Effect | Schema |
|---|---|---|
| `read_file` | ReadOnly | `{path, offset?, limit?}` → numbered lines, default 200, lines clipped at 500 chars |
| `write_file` | Mutating | `{path, content}` — creates parent dirs |
| `edit_file` | Mutating | `{path, old, new}` — exact replace; "old text not found" / "found N times, add surrounding context to make it unique" |
| `bash` | Execute | `{cmd, timeout_secs?}` — tokio::process, process-group kill on cancel, live `ToolCallProgress` |
| `ls` | ReadOnly | `{path?}` — one entry/line, dirs suffixed `/`, cap 200 |
| `find_files` | ReadOnly | `{query, limit?}` |
| `grep` | ReadOnly | `{pattern, mode?, limit?}` mode ∈ regex\|plain\|fuzzy |
| `spawn_agent` | Execute | **schema owned by the SubagentStrategy** (§7b) |

### 6a. fff-search facade — corrected against 0.9.1 ground truth

`mini-tools/src/search/mod.rs` is the ONLY fff touchpoint. Pin `fff-search = "=0.9.1"`. Real signatures:

```rust
use fff_search::{FilePicker, FilePickerOptions, FFFMode, SharedFilePicker, SharedFrecency,
                 QueryParser, AiGrepConfig, FuzzySearchOptions};
use fff_search::frecency::FrecencyTracker;
use fff_search::grep::{GrepMode, GrepSearchOptions};
use fff_search::types::PaginationArgs;

pub struct SearchIndex { picker: SharedFilePicker, frecency: SharedFrecency }
pub struct FileHit  { pub path: String, pub score: i32, pub git_status: Option<String> }
pub struct GrepHit  { pub path: String, pub line: u64, pub text: String }

impl SearchIndex {
    /// Spawns background scan + notify watcher; returns immediately. Search works mid-scan (partial).
    pub fn start(root: &Path, frecency_dir: Option<&Path>) -> Result<Self, SearchError> {
        let picker = SharedFilePicker::default();
        let frecency = match frecency_dir {
            Some(dir) => {
                std::fs::create_dir_all(dir)?;                     // LMDB env dir, caller-chosen
                let f = SharedFrecency::default();
                if let Ok(t) = FrecencyTracker::open(dir) { let _ = f.init(t); }
                f
            }
            None => SharedFrecency::noop(),                        // silently ignores writes
        };
        FilePicker::new_with_shared_state(picker.clone(), frecency.clone(), FilePickerOptions {
            base_path: root.to_string_lossy().into_owned(),        // field is base_path: String
            mode: FFFMode::Ai,                                     // DEFAULT IS Neovim — must set
            enable_content_indexing: true,
            enable_mmap_cache: true,
            watch: true,
            cache_budget: None,                                    // auto from repo size
            ..Default::default()
        })?;
        Ok(Self { picker, frecency })
    }

    /// All fff calls are sync + CPU-bound (rayon) and results BORROW the picker arena
    /// → spawn_blocking, materialize Strings inside the closure, before the guard drops.
    pub async fn fuzzy(&self, query: String, limit: usize) -> Result<Vec<FileHit>, SearchError> {
        let picker = self.picker.clone();
        tokio::task::spawn_blocking(move || {
            let guard = picker.read().map_err(|e| SearchError::Lock(e.to_string()))?;
            let p = guard.as_ref().ok_or(SearchError::NotReady)?;
            let parsed = QueryParser::default().parse(&query);     // file-search parser
            let res = p.fuzzy_search(&parsed, None, FuzzySearchOptions {
                max_threads: 0,
                project_path: Some(p.base_path()),
                combo_boost_score_multiplier: 100, min_combo_count: 3,
                pagination: PaginationArgs { offset: 0, limit },
                ..Default::default()
            });
            Ok(res.items.iter().zip(&res.scores)
                .map(|(it, sc)| FileHit { path: it.relative_path(p), score: sc.total,
                                          git_status: it.git_status.map(|s| format!("{s:?}")) })
                .collect())
        }).await?
    }

    pub async fn grep(&self, query: String, mode: GrepMode, page_limit: usize)
        -> Result<(Vec<GrepHit>, Option<String>), SearchError> {   // .1 = regex_fallback_error → surfaced to model
        let picker = self.picker.clone();
        tokio::task::spawn_blocking(move || {
            let guard = picker.read().map_err(|e| SearchError::Lock(e.to_string()))?;
            let p = guard.as_ref().ok_or(SearchError::NotReady)?;
            let parsed = QueryParser::new(AiGrepConfig).parse(&query);   // bare-filename auto-constraints
            let r = p.grep(&parsed, &GrepSearchOptions {
                max_file_size: 10 * 1024 * 1024, max_matches_per_file: 10,
                smart_case: true, file_offset: 0, page_limit,
                mode, time_budget_ms: 2_000,
                before_context: 0, after_context: 0,
                classify_definitions: true, trim_whitespace: true,  // "Useful for AI/MCP consumers"
                abort_signal: None,
            });
            let hits = r.matches.iter().map(|m| GrepHit {
                path: r.files[m.file_index].relative_path(p),
                line: m.line_number, text: m.line_content.clone(),
            }).collect();
            Ok((hits, r.regex_fallback_error.clone()))              // invalid regex is silent-ish otherwise
        }).await?
    }

    pub fn refresh(&self) { let _ = self.picker.trigger_full_rescan_async(&self.frecency); } // watcher-overflow recovery
    pub fn refresh_git(&self) { let _ = self.picker.refresh_git_status(&self.frecency); }
    pub fn shutdown(&self) {
        if let Ok(mut g) = self.picker.write() {
            if let Some(p) = g.as_mut() { p.stop_background_monitor(); }   // non-blocking; do this on exit
        }
    }
}
```

Mode-string mapping in the grep tool: omitted `mode` → `has_regex_metacharacters(&pattern)` picks `Regex` vs `PlainText` (the fff-mcp heuristic). If `start()` fails, `find_files`/`grep` degrade to a `walkdir + regex` implementation — the tool never disappears.

---

## 7. Extension points (each: trait → file → one register line)

### 7a. Modes (plan-mode experiments)

```rust
// mini-core/src/mode.rs
pub enum GateDecision  { Allow, Deny { reason_for_model: String }, Rewrite(ToolCall) }
pub enum ModeTransition { Stay, SwitchTo { mode: String, handoff: Option<String> } }

pub struct ModeCtx { pub events: EventSink, pub asker: Asker, pub cancel: CancellationToken }
impl Asker {
    /// Human round-trip via the SAME pending-approval machinery (Event::Question ↔ Command::Answer).
    pub async fn ask(&self, prompt: &str, options: &[&str]) -> Result<String, AskError>;
}

#[async_trait::async_trait]
pub trait Mode: Send + Sync {
    fn name(&self) -> &str;
    fn prompt_fragment(&self) -> Option<String> { None }            // ≤3 lines; small models
    fn filter_tools(&self, tools: &ToolRegistry) -> ToolRegistry { tools.clone() }
    async fn gate(&self, _call: &ToolCall, _effect: ToolEffect, _ctx: &ModeCtx) -> GateDecision {
        GateDecision::Allow
    }
    async fn on_turn_end(&self, _t: &Transcript, _ctx: &ModeCtx) -> ModeTransition {
        ModeTransition::Stay
    }
}
```

Built-ins: `BuildMode` (all defaults); `ClassicPlanMode` (D2 — read-only filter + gate, `PlanProduced`, `asker.ask("Execute this plan?")` → `SwitchTo{build, handoff: plan}`); **`ToolGatedPlanMode`** (D1 graft — registers a synthetic `present_plan {plan: string}` tool, `filter_tools` = ReadOnly + present_plan, `gate(present_plan)` emits `PlanProduced` then `Rewrite`/transition; a tool call is a far more reliable transition signal for a 7B model than a text prefix heuristic).
**Experiment** = one file impl + `modes.register(Arc::new(MyMode))` in `wiring.rs`; switch live via `AgentCommand::SetMode` or `--mode`.

### 7b. Subagent strategies

```rust
// mini-core/src/subagent.rs — the strategy OWNS the spawn_agent schema (D2's key move):
// experiments change the model-facing interface without touching the tool or loop.
#[async_trait::async_trait]
pub trait SubagentStrategy: Send + Sync {
    fn name(&self) -> &str;
    fn tool_spec(&self) -> ToolSpec;                  // what the PARENT model sees
    async fn run(&self, args: serde_json::Value, ctx: &SubagentCtx)
        -> Result<SubagentOutcome, SubagentError>;
}
pub struct SubagentOutcome { pub result: String, pub usage: TokenUsage }

pub struct SubagentCtx {
    pub spawner: AgentSpawner,            // cheap-clone factory over Arc'd provider/tools/config
    pub events: EventSink,                // already nested via EventSink::nested(agent_id)
    pub cancel: CancellationToken,
    pub depth: u8,                        // spawner refuses depth > max (default 2)
}

#[derive(Clone)] pub struct AgentSpawner { /* Arc<SpawnerInner> */ }
impl AgentSpawner {
    /// Child AgentBuilder pre-loaded with parent provider+profile; caller narrows tools/prompt.
    pub fn child(&self, id: AgentId) -> AgentBuilder;
    pub fn max_depth(&self) -> u8;
}
```

Built-ins: `OneShotSubagent` (read-only subset, 12 turns, headless `run_to_completion`, AutoApprove — the parent's approval of `spawn_agent` is the consent boundary) and `SupervisedSubagent` (critic pass + retry). Children's events nest via `EventSink::nested` → frontends render trees with zero special-casing. **Experiment** = impl `run` (+ optionally a new schema) + `SpawnAgentTool::new(Arc::new(MyStrategy), spawner)`.

### 7c. Lenient tool-call extraction — unified chain (D3 graft)

```rust
// mini-core/src/extract.rs — SYNC trait (pure string work, no async tax)
pub struct RawAssistantOutput {
    pub text: String,                     // accumulated Text deltas
    pub native_calls: Vec<RawToolCall>,   // assembled fragments; args possibly malformed
    pub finish_reason: Option<FinishReason>,
}
pub struct Extracted { pub calls: Vec<ToolCall>, pub cleaned_text: String }

pub trait ToolCallExtractor: Send + Sync {
    fn name(&self) -> &'static str;
    /// Some(_) claims the output; chain stops at first claimant (profile order = priority).
    fn extract(&self, raw: &RawAssistantOutput, known_tools: &[ToolSpec]) -> Option<Extracted>;
}
```

Native is just the first link — per profile reorderable/droppable: `NativeExtractor` (repair_json + id synthesis over `native_calls`), `XmlTagExtractor` (`<tool_call>{json}</tool_call>` Hermes/Qwen, plus `<function=name>` variant, tolerates unclosed final tag), `JsonBlockExtractor` (fenced ```json blocks — Qwen2.5-Coder's actual format — and bare `{"name":…,"arguments":…}` / `{"tool":…,"parameters":…}` objects). Opt-in (not in the default chain): `PythonicExtractor` (`tool(arg="…")` keyword-call syntax some models emit when tools are advertised as `name(param)` signatures; requires a known name + ≥1 `key=value`, so example code naming a tool isn't executed). `known_tools` is the anti-hallucination guard: no registered name match → no execution. The winning extractor's name flows into `ToolCallPending.via` (debuggability, D3). **Experiment** = impl + push into the chain + profile `extractors = ["native","my_parser","json_block"]`.

### 7d. Permission policies

```rust
// mini-core/src/permission.rs
pub enum PermissionDecision { Allow, Deny { reason: String }, Ask { reason: String } }
pub struct PolicyCtx { pub cwd: PathBuf, pub mode: String }

#[async_trait::async_trait]
pub trait PermissionPolicy: Send + Sync {
    fn name(&self) -> &str;
    async fn check(&self, call: &ToolCall, effect: ToolEffect, ctx: &PolicyCtx) -> PermissionDecision;
    fn record(&self, _call: &ToolCall, _decision: &ApprovalDecision) {}   // ApproveSession learning
}
```

Policies never touch UI — they return `Ask`; the loop owns the human round-trip. Built-ins: `AutoApprove` (`--yolo`), `AskForMutations` (default: ReadOnly→Allow, else Ask; session allowlist via `record`), `AllowlistPolicy` (globset rules like `"bash(git status*)"`, `"edit_file(src/**)"`).

### Summary

| Experiment | Implement | Register (one line in `wiring.rs`) |
|---|---|---|
| Plan mode | `impl Mode` (3 of 5 defaulted) | `modes.register(Arc::new(X))` |
| Subagent invocation | `impl SubagentStrategy` | `SpawnAgentTool::new(Arc::new(X), spawner)` |
| Lenient parser | `impl ToolCallExtractor` (sync) | push into chain / profile `extractors` order |
| Permission policy | `impl PermissionPolicy` | `.permissions(Arc::new(X))` |
| Tool | `impl Tool` | `tools.register(Arc::new(X::new(deps)))` |
| Provider | `impl Provider` | `.provider(Arc::new(X::new(profile)))` |
| Frontend | nothing — `subscribe()` + `commands.send()` (+ `snapshot()` on Lagged) | — |

**Anti-indirection ledger (D2, kept as policy):** `ContextPolicy` is a struct, `Transcript` is `Vec<Message>` + helpers, one event enum, no plugin loading, no service locator, no template engine. Rule: no new trait until the second implementation exists; every shipped trait has two in-tree impls as living conformance tests.

---

## 8. Config & prompt

```rust
// mini-core/src/config.rs — serde structs only; figment layering lives in mini-cli
#[derive(Debug, Default, Deserialize)]
pub struct Config {
    pub default_profile: Option<String>,
    #[serde(default)] pub profiles: HashMap<String, ModelProfile>,
    #[serde(default)] pub permissions: PermissionConfig,   // policy = "auto"|"ask"|"allowlist", allow = [...]
    pub mode: Option<String>,                              // initial, default "build"
    pub subagent_strategy: Option<String>,                 // default "one_shot"
    #[serde(default)] pub prompt: PromptConfig,            // inline template or path
    #[serde(default)] pub tools: ToolsConfig,              // output caps, bash timeout, max_subagent_depth
}

#[derive(Debug, Clone, Deserialize)]
pub struct ModelProfile {
    pub base_url: String,                                  // "http://localhost:11434/v1"
    pub model: String,
    #[serde(default)] pub api_key: Option<String>,         // literal, or
    #[serde(default)] pub api_key_env: Option<String>,     // env var NAME (preferred; D1 graft)
    #[serde(default)] pub temperature: Option<f32>,
    #[serde(default)] pub max_tokens: Option<u32>,
    #[serde(default = "d8192")] pub context_window: u32,   // pessimistic default; drives ContextPolicy
    #[serde(default = "dtrue")] pub native_tools: bool,    // false → prompt-listed tools + text extractors
    #[serde(default = "dext")]  pub extractors: Vec<String>, // ["native","xml_tag","json_block"]
    #[serde(default = "dtrue")] pub send_stream_options: bool, // research: always-on is safe; escape hatch only
    #[serde(default = "d24")]   pub max_tool_turns: u32,
}
```

Layering (`mini-cli/src/config_load.rs`, figment): built-in defaults → `~/.config/mini-code/config.toml` → `<project>/.mini-code.toml` → `Env::prefixed("MINI_CODE_").split("__")` → `Serialized::defaults(clap_flags)`.

**Default system prompt** (entire thing — `PromptTemplate` does `{var}` substitution only):

```
You are mini-code, a coding agent working in {cwd} ({os}).
Use the available tools to inspect and change files. Call ONE tool at a time and wait for its result.
Read a file before editing it. Never invent file contents or paths.
When the task is complete, reply with a short summary and no tool calls.
Be concise.
{mode_fragment}
```

(+ when `native_tools=false`: a generated ≤8-line tool list with the expected call format.)

---

## 9. TUI

`mini-tui` consumes `mini-core` only. `AppState` is rebuilt purely from `SessionEvent` (+ `snapshot()` on `Lagged` — exercised by the TUI itself, proving the contract before any network frontend exists). Event loop: `tokio::select! { events.recv(), crossterm::event::EventStream::next() }`, redraw per iteration. Input: **`ratatui-textarea` 0.9.1** (the ratatui-org fork; original tui-textarea is incompatible with ratatui 0.30). Views: streaming chat cell (AssistantDelta appends in place), dimmed collapsible thinking pane (ReasoningDelta), collapsible tool blocks (`⚒ name(args)` → status + preview, live `ToolCallProgress` for bash), approval modal (`y` Approve / `a` ApproveSession / `n` Deny / `Esc` Cancel; doubles as the `Question` renderer), status bar (model · mode · tokens ↑↓ (~ when estimated) · state), Esc/Ctrl+C → `Cancel`, Shift+Tab → `SetMode` toggle, PgUp/PgDn scrollback over the cell vec. `mini-cli` also ships `-p/--prompt` headless one-shot mode (prints final text, exits) — this is the smoke test for embeddability.

---

## 10. Dependencies (verified against research, 2026-06)

```toml
[workspace]
resolver = "3"
members = ["crates/*"]

[workspace.package]
edition = "2024"          # fff-search requires ≥1.85; toolchain is 1.91.1
rust-version = "1.91"

[workspace.dependencies]
tokio        = { version = "1.52", features = ["rt-multi-thread","macros","sync","time","process","fs","io-util","signal"] }
tokio-util   = { version = "0.7", features = ["rt"] }      # CancellationToken
futures      = "0.3"                                       # StreamExt, BoxStream, join_all
async-trait  = "0.1"                                       # 0.1.89 — dyn async traits (AFIT still not dyn-compatible)
serde        = { version = "1", features = ["derive"] }    # 1.0.228
serde_json   = "1"                                         # 1.0.150
thiserror    = "2"                                         # 2.0.18 — library crates
anyhow       = "1"                                         # 1.0.102 — binaries only
indexmap     = "2"
reqwest      = { version = "0.13", default-features = false, features = ["json","stream","rustls"] }
                                                           # NOTE: feature renamed rustls-tls→rustls in 0.13
eventsource-stream = "0.2"                                 # 0.2.3, frozen-but-done; NOT reqwest-eventsource (pins reqwest 0.12)
figment      = { version = "0.10", features = ["toml","env"] }
clap         = { version = "4.6", features = ["derive","env"] }
ratatui      = "0.30"                                      # 0.30.1; workspace-split release, MSRV 1.86
crossterm    = { version = "0.29", features = ["event-stream"] }   # matches ratatui's crossterm_0_29 feature
ratatui-textarea = "0.9"                                   # 0.9.1 official fork; tui-textarea 0.7 is ratatui-0.29-only
fff-search   = "=0.9.1"                                    # PIN EXACT: 177 versions, nightly cadence; edition 2024
globset      = "0.4"                                       # allowlist rules
regex        = "1"                                         # extractors
walkdir      = "2"                                         # search degradation path
directories  = "6"                                         # ProjectDirs for config/cache (frecency LMDB dir)
tracing      = "0.1"                                       # 0.1.44
tracing-subscriber = { version = "0.3", features = ["env-filter"] }  # 0.3.23; file writer — TUI owns stdout
```

Per-crate: `mini-core` = tokio/tokio-util/futures/async-trait/serde/serde_json/thiserror/indexmap/tracing. `mini-provider-openai` += reqwest/eventsource-stream. `mini-tools` += fff-search/regex/walkdir/globset. `mini-tui` = mini-core + ratatui/crossterm/ratatui-textarea. `mini-cli` = everything + clap/figment/anyhow/directories/tracing-subscriber.

---

## 11. Build plan — 9 work packages with interface contracts

**WP1 — Workspace + protocol + types** (no deps). Scaffold the workspace; implement `mini-core::protocol` (ids, `SessionEvent`/`AgentEvent`, `AgentCommand`, `ApprovalDecision`, `SessionSnapshot`) and `types.rs`. *Contract out:* the serde JSON shapes, frozen by snapshot tests (`insta` or golden files) — every later WP and every future frontend codes against these.

**WP2 — Core traits + registries + builder** (after WP1). `Provider`, `Tool`/`ToolRegistry`, `ToolCallExtractor`, `Mode`/`ModeRegistry`, `PermissionPolicy`, `SubagentStrategy`/`AgentSpawner` signatures exactly as §§5–7; `AgentBuilder` validates and compiles against a `StubProvider` (scripted `Vec<StreamDelta>`). *Contract out:* the six trait signatures — frozen after this WP.

**WP3 — OpenAI provider** (after WP2; parallel with WP4–WP6). `wire.rs` (all-Option structs, `StringOrObject` args), `stream.rs` (SSE → `StreamDelta`), retry. *Contract in:* `Provider` + `StreamDelta`. *Acceptance:* fixture tests replaying recorded SSE transcripts from ollama / llama.cpp(--jinja) / vLLM / LM Studio / OpenRouter, covering every row of the §5 quirk table (incl. Ollama #15457 index collision and a reasoning_content stream).

**WP4 — Agent loop** (after WP2; uses StubProvider, stub tools). Router+runner tasks, `PendingApprovals` oneshot map, `ToolCallAssembler`, extractor-chain invocation, sequential execution, loop guard, `Asker`, `finish_cancelled` backfill invariant, `ContextPolicy.fit`, seq-stamping `EventSink`, `snapshot()`, `run_to_completion`. *Contract out:* `AgentHandle { commands, subscribe(), snapshot(), run_to_completion() }`. *Acceptance:* headless tests — multi-hop tool turn; deny path; cancel mid-stream and mid-approval (transcript stays OpenAI-valid); mode transition; Lagged→snapshot recovery.

**WP5 — fs/bash tools + truncation** (after WP2; parallel with WP3/WP4). `read_file`/`write_file`/`edit_file`/`ls`/`bash` + `truncate.rs` (head+tail, tail-biased for bash) + registry arg coercion. *Contract in:* `Tool`/`ToolCtx`. *Acceptance:* unit tests incl. edit_file 0/N-match messages, bash timeout + process-group kill on cancel.

**WP6 — Search tools** (after WP5). `SearchIndex` facade exactly as §6a (pinned `=0.9.1`, `FFFMode::Ai`, spawn_blocking, materialize-before-guard-drop, `regex_fallback_error` surfaced, `refresh()`, `shutdown()`), `find_files`, `grep`, walkdir fallback. Frecency LMDB dir under `ProjectDirs` cache. *Acceptance:* integration test over a fixture repo; degradation test with fff init forced to fail.

**WP7 — Built-in extension impls** (after WP4; parallel with WP6). Three extractors (+ shared `repair_json`); `BuildMode` + `ClassicPlanMode` + `ToolGatedPlanMode`; three policies; `OneShotSubagent` + `SupervisedSubagent` + `SpawnAgentTool` (uses `run_to_completion` + `EventSink::nested`). *Acceptance:* extractor table-driven tests over real captured small-model outputs (Qwen `<tool_call>`, Qwen2.5-Coder fenced JSON, bare JSON); plan-mode flow test via headless handle.

**WP8 — TUI** (after WP1+WP4 contracts; only needs `AgentHandle` + protocol). App state from events only, views, ratatui-textarea input, keymap, Lagged→snapshot handling. *Acceptance:* drive a StubProvider session end-to-end incl. approval modal and subagent nesting render.

**WP9 — CLI wiring + config + e2e** (after all). clap flags → figment layering → `wiring.rs` (the registration site) → TUI or `--prompt` headless mode; `logging.rs` to file; `SearchIndex::shutdown()` + agent shutdown on exit. *Acceptance:* live smoke against a local ollama qwen2.5-coder profile; `--prompt "list the files here"` exits 0 with sane output.

Critical path: WP1 → WP2 → WP4 → WP9; WP3, WP5+WP6, WP7, WP8 parallelize after WP2.

---

## 12. Top 5 risks & mitigations

1. **Small models botch tool calling** (prose calls, malformed JSON, hallucinated names, wrong arg types). Defense in depth: assembler with research-B1 rules → `repair_json` → per-profile extractor chain validated against `known_tools` → registry type-coercion → `native_tools=false` prompt fallback → every failure becomes corrective tool-result text. `ToolCallPending.via` + SSE fixture corpus make regressions observable.
2. **fff-search churn** (pre-1.0, 177 versions, LMDB, borrowed-result API). Pinned `=0.9.1`; all usage behind `SearchIndex` in one module via `spawn_blocking`; walkdir fallback keeps the tools alive; `refresh()` handles the 1024-file watcher overflow; `shutdown()` stops background threads.
3. **Tiny context windows.** Source-level truncation, `ContextPolicy.fit` elision, 6-line prompt, one-sentence tool descriptions, `Usage{estimated}` pressure visible in the status bar, `max_tool_turns` stops runaways (plus the duplicate-call guard).
4. **Cancellation/approval races corrupting the transcript.** Router task + oneshot map; every human-wait `select!`-ed against the turn token; `finish_cancelled` backfill keeps the conversation API-valid; CancellationToken hierarchy tears down subagent trees and bash process groups.
5. **Protocol drift breaking the future frontend.** Serde-only protocol module, `#[non_exhaustive]` additive-only enums, JSON snapshot tests in CI, `seq` + `SessionSnapshot` reconnect semantics implemented and exercised by the TUI itself from day one; `mini-tui → mini-core`-only dependency is Cargo-enforced forever.