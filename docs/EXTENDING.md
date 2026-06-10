# Extending mini-code

Every extension follows the same shape: **implement one trait, register it in `crates/mini-cli/src/wiring.rs`** (or your own embedding code). No plugin system, no service locator — constructor injection and one registration site.

Ground rule from the anti-indirection ledger: *no new trait until the second implementation exists.* If you're adding infrastructure rather than an implementation, reconsider.

## A new tool

```rust
use async_trait::async_trait;
use mini_core::tool::{Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolSpec};

pub struct CountLinesTool;

#[async_trait]
impl Tool for CountLinesTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "count_lines".into(),
            // ONE sentence. This lands in model context on every request.
            description: "Count the lines of a file.".into(),
            // Flat: string/integer/boolean, ≤4 params.
            parameters: serde_json::json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }),
        }
    }

    fn effect(&self) -> ToolEffect { ToolEffect::ReadOnly }

    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        let path = ctx.cwd.join(args["path"].as_str().unwrap_or_default());
        match tokio::fs::read_to_string(&path).await {
            Ok(s) => Ok(ToolOutput::ok(format!("{} lines", s.lines().count()))),
            // Corrective text, not Err: the model reads this and self-corrects.
            Err(e) => Ok(ToolOutput::error(format!("cannot read {}: {e}", path.display()))),
        }
    }
}
```

Register: `tools.register(Arc::new(CountLinesTool));`

Conventions that keep small models effective:
- args arrive **coerced** (the registry parses `"42"` → `42` against your schema) and required-checked;
- return `ToolOutput::error(...)` with text that tells the model *what to do instead*;
- shape big outputs with `mini-tools`' `truncate::shape` (head-bias for content, tail-bias for command output).

## A new plan mode (`Mode`)

A mode can narrow/extend the tool set, inject ≤3 prompt lines, gate calls, ask the human questions, and switch modes at turn end. The two built-ins are deliberately different designs — read them first:

- `mini-core/src/modes/plan_classic.rs` — read-only filter; the final *text* is the plan; `asker.ask()` confirms; `SwitchTo { "build", handoff: plan }`.
- `mini-core/src/modes/plan_toolgated.rs` — injects a synthetic `present_plan` tool and intercepts it in `gate`; a tool call is a far more reliable transition signal from a small model than a text heuristic.

Minimal third experiment, an *interview* mode that asks the user before planning:

```rust
pub struct InterviewPlanMode;

#[async_trait]
impl Mode for InterviewPlanMode {
    fn name(&self) -> &str { "plan_interview" }

    fn prompt_fragment(&self) -> Option<String> {
        Some("Plan mode: explore read-only, then present a step-by-step plan.".into())
    }

    fn filter_tools(&self, tools: &ToolRegistry) -> ToolRegistry {
        tools.filter(|t| t.effect() == ToolEffect::ReadOnly)
    }

    async fn on_turn_end(&self, t: &Transcript, ctx: &ModeCtx) -> ModeTransition {
        let plan = t.last_assistant_text().unwrap_or_default().to_string();
        ctx.events.emit(AgentEvent::PlanProduced { plan_markdown: plan.clone() });
        match ctx.asker.ask("Execute, refine, or abandon?", &["execute", "refine", "abandon"]).await {
            Ok(a) if a == "execute" =>
                ModeTransition::SwitchTo { mode: "build".into(), handoff: Some(plan) },
            _ => ModeTransition::Stay,
        }
    }
}
```

Register: `modes.register(Arc::new(InterviewPlanMode));` — switch live with `Shift+Tab` or `--mode plan_interview`.

## A new subagent strategy (`SubagentStrategy`)

The strategy **owns the `spawn_agent` schema the parent model sees** — you can change the model-facing interface without touching the loop or the tool. Compare `subagents/one_shot.rs` (single read-only child) with `subagents/supervised.rs` (worker + critic + retry, different schema): that delta is the extension recipe.

The machinery you compose: `ctx.spawner.child(id, depth)?` → a pre-loaded `AgentBuilder` you narrow — tool subsets via `builder.tools(ctx.spawner.base_tools().subset(&["read_file", "grep"]))`, turn budgets via `config_patch`; then `forward_events(&handle, ctx.events.nested(child_id))` so a frontend consuming the live `SubagentEvent` stream can show the child's progress as a tree; `handle.run_to_completion(task, ctx.cancel.child_token())`.

> Note on event nesting: child events are wrapped as `SubagentEvent` and carried on the parent's stream with full fidelity. The *snapshot* reducer summarises a subagent as a single cell (start → result) rather than folding its interior; a frontend wanting the full tree keeps a per-child sub-snapshot fed by the live `SubagentEvent`s. The bundled TUI shows the summary line.

Register: swap the strategy in `wiring.rs` or `--strategy my_strategy`.

## A new tool-call extractor (`ToolCallExtractor`)

For models with bespoke call formats. Sync trait, pure string work:

```rust
impl ToolCallExtractor for MyFormat {
    fn name(&self) -> &'static str { "my_format" }
    fn extract(&self, raw: &RawAssistantOutput, known: &[ToolSpec]) -> Option<Extracted> {
        // Return Some to CLAIM the output (chain stops). Validate every name
        // against `known` — that's the anti-hallucination guard. Use
        // mini_core::repair_json for model-mangled JSON.
        ...
    }
}
```

Wire the chain order per model profile: `extractors = ["native", "my_format", "json_block"]`. The TUI shows which extractor produced each call (`via`), so misattribution is visible.

## A new permission policy (`PermissionPolicy`)

Return `Allow` / `Deny{reason}` / `Ask{reason}` — never touch UI; the loop owns the human round-trip. Implement `record()` to learn from `ApproveSession` decisions. See `policies/allowlist.rs` for glob-rule matching.

## A new provider (`Provider`)

Implement `complete(req, cancel) -> stream of StreamDelta`. Normalize quirks *inside* the provider (see `mini-provider-openai/src/stream.rs` for the full table — reasoning splitting, index collisions, object-arguments). The loop never sees raw wire data.

## A new frontend (the embedding path)

Implement **nothing**. Subscribe + send + resync:

```rust
let mut events = handle.subscribe();
loop {
    tokio::select! {
        ev = events.recv() => match ev {
            Ok(ev) => ws.send(serde_json::to_string(&ev)?).await?,
            Err(RecvError::Lagged(_)) => {
                let snap = handle.snapshot().await;   // full replayable state
                ws.send(serde_json::to_string(&snap)?).await?;
            }
            Err(RecvError::Closed) => break,
        },
        Some(msg) = ws.next() => {
            let cmd: AgentCommand = serde_json::from_str(msg.to_text()?)?;
            handle.commands.send(cmd).await?;
        }
    }
}
```

State reconstruction is the same fold the core and TUI use: `SessionSnapshot::apply(seq, &event)`. The JSON shapes are frozen by `crates/mini-core/tests/protocol_shapes.rs` — additive changes only.

Session persistence comes for free: set `AgentConfig::sessions_dir` and the runner autosaves every turn into `mini_core::session_store` files (subagents never persist). To resume, query the store yourself (`session_store::list` / `latest` / `resolve`) and send `AgentCommand::ResumeSession { id }`; the `SessionResumed` event carries the full render transcript, so the same fold restores your view. Bare `/resume` parses to `SlashOutcome::PickSession` — show a picker like the TUI's, or answer with a usage hint.

## Testing your extension

`mini_core::testing` ships the doubles the in-tree tests use: `StubProvider` (scripted `StreamDelta`s, records requests), `FnTool` (closure tool), `PassthroughExtractor`, `tool_ctx()` (standalone `ToolCtx` + event receiver). A full headless harness run is three lines: build an `Agent` with a `StubProvider`, `spawn()`, `run_to_completion(...)`.
