# mini-code

A coding-agent harness **tuned for small models** (7B–70B, local or hosted), written in Rust. CLI with a TUI, OpenAI-compatible, built to be torn apart and experimented on.

```
┌─ mini-code · qwen2.5-coder:7b · build ─────────────────────────┐
│ you ❯ add a --verbose flag to the cli                          │
│ ✻ thinking… (t to expand)                                      │
│ ⚒ grep("--verbose")                       ✓ 3 hits             │
│ ⚒ read_file(src/cli.rs)                   ✓ 88 lines           │
│ ⚒ edit_file(src/cli.rs)                   ⏳ approve? [y/a/n/m] │
│ …                                                              │
└─ ↑1.2k ↓340 · esc cancel · shift+tab mode ─────────────────────┘
```

## Why another harness?

Big-model harnesses assume the model can cope with huge prompts, deep tool schemas, and loose conventions. Small models can't. mini-code is built around small-model discipline:

- **~70-token system prompt.** The entire default prompt is six lines.
- **Flat tool schemas.** ≤4 params, string/int/bool only, one-sentence descriptions.
- **Lenient tool-call extraction.** Native `tool_calls` is just the *first* parser in a per-model chain. `<tool_call>` tags (Qwen/Hermes), fenced JSON blocks (Qwen2.5-Coder), bare JSON objects, single quotes, trailing commas, truncated braces — all repaired and validated against the registered tool list before execution.
- **Quirk-hardened streaming.** Handles servers that send every tool call at `index: 0` (Ollama), arguments as objects instead of strings (llama.cpp), `finish_reason: "tool"`, missing `[DONE]`, usage chunks with empty choices, `reasoning_content`/`reasoning`/inline `<think>` leakage — reasoning is shown dimmed and *never* echoed back into context.
- **Corrective failures.** Bad args, unknown tools, failed edits, denials — every failure becomes tool-result text the model can react to, not a dead turn.
- **Tiny-window context policy.** Auto-compaction summarizes older messages through the same model when the prompt nears the window (subagents inherit it); oldest tool outputs elide as the fallback; truncation is tail-biased for bash (errors live at the end) and head-biased for reads. `/compact` triggers it manually, `/new` starts a fresh session.
- **[fff-search](https://github.com/dmtrKovalenko/fff)-backed search.** A resident in-memory index (frecency fuzzy file finding + 3-mode grep) instead of forking ripgrep per call; falls back to walkdir if unavailable.

## Install / run

```sh
cargo install --path crates/mini-cli   # or: cargo run -p mini-cli
mini-code --model qwen2.5-coder:7b     # defaults to http://localhost:11434/v1 (ollama)
mini-code -p "explain src/main.rs"     # headless one-shot (prints answer, exits)
mini-code --resume                     # pick up the latest session for this project (--resume <id> for a specific one)
```

Sessions autosave to `~/.mini-code/project/{folder}/sessions/{id}.json` after every turn; `/resume` inside the TUI opens a picker (or takes an id prefix).

Anything with an OpenAI-compatible `/chat/completions` works: ollama, llama.cpp server, vLLM, LM Studio, OpenRouter…

### Config

`~/.config/mini-code/config.toml`, overridden by `./.mini-code.toml`, `MINI_CODE_*` env vars, then flags:

```toml
default_profile = "local"

[profiles.local]
base_url = "http://localhost:11434/v1"
model = "qwen2.5-coder:7b"
context_window = 32768
# extractors = ["native", "xml_tag", "json_block"]   # per-model parser chain
# native_tools = false   # model can't do native tool calls? prompt-listed tools instead

[profiles.router]
base_url = "https://openrouter.ai/api/v1"
model = "qwen/qwen-2.5-coder-32b-instruct"
api_key_env = "OPENROUTER_API_KEY"

[permissions]
policy = "ask"            # auto | ask | allowlist
# allow = ["bash(git status*)", "read_file", "edit_file(src/**)"]

[context]
# compact_at = 0.7           # auto-compact at this fraction of context_window (<= 0 disables)
# summary_max_tokens = 512   # cap on the summarization reply
# reserve_tokens = 2048      # head-room for system prompt + reply
# protect_last_messages = 6  # never compacted or elided
```

### Keys (TUI)

`Enter` send · `Alt+Enter` newline · `Esc` cancel turn · `Shift+Tab` cycle mode · approval modal `y`/`a`(session)/`n`/`m`(deny with message) · `t` expand thinking · `PgUp/PgDn` scroll · `Ctrl+C` twice quits

Slash commands: `/new` (clear session) · `/compact` (summarize older context) · `/resume [id]` (resume a saved session; bare opens a picker) · `/help` · `/quit`

## Tools

`read_file` · `write_file` · `edit_file` (exact-match replace with corrective hints) · `bash` (process-group kill, live tail) · `ls` · `find_files` (fuzzy, frecency-ranked) · `grep` (plain/regex/fuzzy) · `spawn_agent` (subagents — schema owned by the active strategy)

## Built to experiment on

Every axis the harness takes a position on is a trait with at least two in-tree implementations. Implement the trait, register it in one place (`crates/mini-cli/src/wiring.rs`), done:

| Experiment | Trait | In-tree implementations |
|---|---|---|
| Plan modes | `Mode` | `ClassicPlanMode` (text-based), `ToolGatedPlanMode` (`present_plan` synthetic tool — a tool call is a far more reliable transition signal from a 7B than a text heuristic) |
| Subagent invocation | `SubagentStrategy` | `OneShotSubagent`, `SupervisedSubagent` (worker + critic retry) |
| Tool-call parsing | `ToolCallExtractor` | `native`, `xml_tag`, `json_block` (chain order is per-profile config) |
| Permissions | `PermissionPolicy` | `AutoApprove`, `AskForMutations`, `AllowlistPolicy` |
| Tools | `Tool` | the eight built-ins |
| Backends | `Provider` | `OpenAiProvider` |

See [docs/EXTENDING.md](docs/EXTENDING.md) for walkthroughs and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the full design.

## Embedding (the part where this isn't just a CLI)

The TUI is a *client*. `mini-core` is an embeddable library exposing a session as **events out, commands in, snapshot for resync**:

```rust
let handle = Agent::builder()
    .provider(provider).tools(tools).extractors(chain)
    .config(AgentConfig::new(profile, cwd))
    .build()?.spawn();

let mut events = handle.subscribe();                  // serde-ready SessionEvents
handle.commands.send(AgentCommand::UserMessage { text }).await?;
// fell behind? handle.snapshot() -> full replayable state, resume at .seq
```

Everything the TUI renders — streaming deltas, tool lifecycles, approval round-trips, subagent events — arrives on that one event stream, JSON-stable (`#[non_exhaustive]`, additive-only, snapshot-tested). Subagent activity is carried with full fidelity as nested `SubagentEvent`s for frontends that want to draw the whole tree; the resync snapshot summarises each subagent as one cell (the bundled TUI shows the summary). A websocket frontend is a ~10-line `select!` loop; the TUI ↔ core boundary is Cargo-enforced (`mini-tui` depends on `mini-core` alone), so the proof it's sufficient never rots.

## Workspace

```
crates/
  mini-core/             the embeddable harness: protocol, traits, agent loop
  mini-provider-openai/  SSE streaming client, quirk table implemented
  mini-tools/            fs/bash tools + fff-search facade
  mini-tui/              ratatui frontend (depends on mini-core ONLY)
  mini-cli/              the `mini-code` binary: config + wiring + TUI
```

## License

MIT
