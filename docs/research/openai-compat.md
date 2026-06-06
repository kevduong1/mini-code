# Rust Ecosystem + OpenAI-Compat Research for a Terminal Coding-Agent Harness (June 2026)

## Part A — Crate versions and fit (verified via crates.io API, 2026-06-05)

| Crate | Latest stable | Last release | Fit (one line) |
|---|---|---|---|
| ratatui | **0.30.1** | 2026-06-05 (0.30.0: 2025-12-26) | The TUI framework; 0.30 is a large breaking release — start on 0.30, not 0.29. |
| crossterm | **0.29.0** | 2025-04-05 | Default ratatui backend; slow cadence but stable; ratatui 0.30 supports it via `crossterm_0_29` feature. |
| tokio | **1.52.3** | 2026-05-08 | Standard async runtime; no surprises; use `rt-multi-thread, macros, sync, time, process, fs, signal, io-util`. |
| reqwest | **0.13.4** | 2026-05-25 | HTTP client of choice; 0.13 changed TLS defaults and feature names vs 0.12 (see below). |
| serde | **1.0.228** | 2025-09-27 | Bedrock; no notable changes. |
| serde_json | **1.0.150** | 2026-05-21 | Bedrock; no notable changes. |
| clap | **4.6.1** | 2026-04-15 | Derive API stable; 4.6.0 (2026-03-12) only bumped MSRV to 1.85; clap 5 exists only behind `unstable-v5`. |
| toml | **1.1.2** | 2026-04-01 | Now post-1.0 — API differs from old 0.8-era examples (see below); fine for config files. |
| async-trait | **0.1.89** | 2025-08-14 | **Still needed for `dyn` async traits** (see below); use it for `dyn Provider`-style traits. |
| eventsource-stream | **0.2.3** | 2022-02-17 | Frozen-but-done; transport-agnostic SSE parser; the safer of the two SSE crates. |
| reqwest-eventsource | **0.6.0** | 2024-03-29 | **Avoid** — pins `reqwest ^0.12`, incompatible with reqwest 0.13; effectively unmaintained. |
| futures | **0.3.32** | 2026-02-15 | Maintenance mode, stable; you mainly need `StreamExt`. |
| thiserror | **2.0.18** | 2026-01-18 | v2 line is current; use in library crates. |
| anyhow | **1.0.102** | 2026-02-20 | Use at app/binary level. |
| dirs / directories | **6.0.0** both | 2025-01-12 | Both stable; `directories::ProjectDirs` is the more ergonomic pick for config/cache dirs. |
| tracing | **0.1.44** | 2025-12-18 | Standard; log to a file since the TUI owns the terminal. |
| tracing-subscriber | **0.3.23** | 2026-03-13 | Pair with `EnvFilter` + file writer; 0.2 still unreleased. |
| tui-textarea | **0.7.0** | 2024-10-22 | **Stale — pins ratatui 0.29 / crossterm 0.28; does not work with ratatui 0.30.** Use a fork (below). |
| arboard | **3.6.1** | 2025-08-23 | Maintained (1Password); good optional clipboard; crossterm 0.29's OSC52 copy is a zero-dep alternative. |

### Notable API changes you must design around

**ratatui 0.30** ([highlights](https://ratatui.rs/highlights/v030/), [releases](https://github.com/ratatui/ratatui/releases)):
- Workspace split: `ratatui-core` (traits/types), `ratatui-widgets`, `ratatui-crossterm`/`-termion`/`-termwiz`, `ratatui-macros`. Apps keep using the facade `ratatui` crate; custom widgets should depend on `ratatui-core` for stability.
- MSRV 1.86, Rust 2024 edition.
- `Backend` trait now requires an associated `Error` type and `clear_region()`; backend conversions via `FromCrossterm`/`IntoCrossterm` instead of generic `From`.
- Supports both crossterm 0.28 and 0.29 via `crossterm_0_28`/`crossterm_0_29` features.
- New `ratatui::run(closure)` entry point handles terminal setup/teardown — ideal for a quick harness skeleton.
- Renames/behavior: `Alignment` → `HorizontalAlignment`, `Flex::SpaceAround` semantics changed (old behavior is now `Flex::SpaceEvenly`), `Block::title` API changed.

**crossterm 0.29** ([changelog](https://github.com/crossterm-rs/crossterm/blob/master/CHANGELOG.md)): OSC52 copy-to-clipboard, `query_keyboard_enhancement_flags`, `is_*`/`as_*` helpers on event enums, rustix 1.0; breaking change to `KeyModifiers` `Display`.

**reqwest 0.13** ([changelog](https://github.com/seanmonstar/reqwest/blob/master/CHANGELOG.md)): rustls is now the default TLS backend (aws-lc provider, `rustls-platform-verifier` for roots); `rustls-tls` feature renamed to `rustls`; **`query` and `form` are now opt-in features (disabled by default!)**; `trust-dns` → `hickory-dns`; many TLS builder methods renamed (`tls_backend_rustls()` etc., old names soft-deprecated). For SSE you need the `stream` feature + `json`.

**toml 1.x** ([changelog](https://github.com/toml-rs/toml/blob/main/crates/toml/CHANGELOG.md)): 1.0.0 (2026-02-11) made serde and std default-on *features*; `from_str`/`Deserializer` no longer preserve key order unless the `preserve_order` feature is on; `Serializer` now writes to `&mut Buffer` not `&mut String`. 0.9 (2025-07) was a full parser rewrite; TOML 1.1 spec features (multi-line inline tables, trailing commas) landed in 0.9.10+. Old 0.8-era snippets mostly still compile but check features.

**async-trait vs native AFIT**: Native `async fn` in traits (Rust 1.75+) covers **static dispatch only**. As of mid-2026 `dyn Trait` with async methods is still not dyn-compatible in stable Rust ([async fundamentals initiative](https://rust-lang.github.io/async-fundamentals-initiative/explainer/async_fn_in_dyn_trait.html)); workarounds are `async-trait` (boxed futures, simplest), manual `Pin<Box<dyn Future>>` returns, or the `dynosaur`/`dyner` proc-macro approach. **Verdict: for a `dyn LlmProvider` trait, `#[async_trait]` is still the pragmatic standard in 2026.** If you use an enum of providers instead of `dyn`, you don't need it at all.

**SSE crate situation**: `reqwest-eventsource` 0.6.0 requires `reqwest ^0.12` and hasn't shipped since March 2024 — it will not coexist with reqwest 0.13. `eventsource-stream` 0.2.3 is frozen (2022) but its runtime deps are only `futures-core`/`nom`/`pin-project-lite` (reqwest appears only as a dev-dep), and it layers over any `Stream<Item = Bytes>` including `reqwest::Response::bytes_stream()` — so it still works fine. Given OpenAI-style SSE is trivially simple (`data:` lines + `[DONE]`), many harnesses hand-roll a ~50-line parser over `bytes_stream()`; either approach is sound. Recommendation: `eventsource-stream` or hand-rolled; do not take `reqwest-eventsource`.

**Multiline input for ratatui 0.30** (the original `tui-textarea` is incompatible):
- **`ratatui-textarea` 0.9.1** (2026-04-16) — the official ratatui-org fork of tui-textarea; verified deps `ratatui-core ^0.1` / `ratatui-widgets ^0.3` / `ratatui-crossterm ^0.1` (= ratatui 0.30). **Recommended.** ([repo](https://github.com/ratatui/ratatui-textarea))
- `tui-textarea-2` 0.11.0 (2026-05-03) — community-maintained fork with 0.30 support.
- Alternatives: `edtui` 0.11.3 (vim-style editor widget), `tui-input` 0.15.3 (single-line only), `rat-text` 3.1.0.

---

## Part B — OpenAI Chat Completions compatibility across small-model servers

### B1. Streaming tool calls (`delta.tool_calls`)

**The OpenAI contract** your accumulator must implement: each chunk's `choices[0].delta.tool_calls[]` entries carry an `index`; the first delta for a given index has `id`, `type: "function"`, and `function.name`; subsequent deltas for that index carry `function.arguments` string fragments to be concatenated. Final chunk has `finish_reason: "tool_calls"`.

Per-server reality:

- **Ollama `/v1`**: Long history of breakage — `stream: true` + `tools` used to silently drop tool calls or collapse to a single non-streamed response ([#9084](https://github.com/ollama/ollama/issues/9084), [#9632](https://github.com/ollama/ollama/issues/9632)). Streaming+tools landed properly in the **native** `/api/chat` in May 2025 ([blog](https://ollama.com/blog/streaming-tool)). On `/v1`, tool calls now arrive as **one chunk containing the complete tool call** (name + full arguments string), not incremental fragments ([#12557](https://github.com/ollama/ollama/issues/12557)). `finish_reason: "tool_calls"` on streamed tool calls was fixed back in [PR #7963](https://github.com/ollama/ollama/pull/7963), but downstream projects still report streams ending in `"stop"` after tool_call deltas in some paths ([open-webui #21768](https://github.com/open-webui/open-webui/issues/21768)). **Active bug: with multiple tool calls in one response, every delta has `index: 0`** ([#15457](https://github.com/ollama/ollama/issues/15457)) — naive index-keyed accumulation will concatenate two different calls' arguments.
- **llama.cpp server**: streaming of tool calls (and thoughts) requires `--jinja` and works since [PR #12379](https://github.com/ggml-org/llama.cpp/pull/12379) (mid-2025); it deliberately chunks `function.arguments` so the concatenation of deltas equals the full JSON string. Before that, the server errored "Cannot use tools with stream" ([discussion #12601](https://github.com/ggml-org/llama.cpp/discussions/12601)). Quirks: the [function-calling docs](https://github.com/ggml-org/llama.cpp/blob/master/docs/function-calling.md) show `finish_reason: "tool"` in examples (non-standard — accept both `"tool_calls"` and `"tool"`); a recent regression returns `function.arguments` as a **parsed JSON object instead of a string** in some builds ([#20198](https://github.com/ggml-org/llama.cpp/issues/20198)) — your deserializer should accept string-or-object for arguments.
- **vLLM**: true incremental streaming via per-format parsers (`extract_tool_calls_streaming`); requires `--enable-auto-tool-choice --tool-call-parser <hermes|mistral|llama3_json|qwen3_xml|deepseek_v3|pythonic|...>` ([docs](https://docs.vllm.ai/en/latest/features/tool_calling.html)). Historical streaming bugs (e.g. `arguments=None` under stream, [#9693](https://github.com/vllm-project/vllm/issues/9693)) largely fixed ([PR #10782](https://github.com/vllm-project/vllm/pull/10782)); in `tool_choice: "auto"` mode there is **no schema enforcement** — malformed arguments JSON is possible and must be handled.
- **LM Studio**: streams `function.name`/`function.arguments` fragments per the OpenAI shape; 2025 fixes per the [API changelog](https://lmstudio.ai/docs/developer/api-changelog): chunked responses now correctly set `finish_reason: "tool_calls"`, argument tokens stream incrementally, and a bug dropping parallel tool calls split across chunks was fixed. Earlier versions produced broken streamed function calls ([bug #649](https://github.com/lmstudio-ai/lmstudio-bug-tracker/issues/649)).
- **OpenRouter**: passes through OpenAI-shaped deltas and **normalizes `finish_reason` to `{tool_calls, stop, length, content_filter, error}`** with the provider's original value in `native_finish_reason` ([announcement](https://openrouter.ai/announcements/standardized-finish-reasons), [API overview](https://openrouter.ai/docs/api/reference/overview)). SSE stream includes keep-alive comment lines `: OPENROUTER PROCESSING` (must be ignored per SSE spec) and ends with `data: [DONE]`; **mid-stream errors arrive as an SSE event with a top-level `error` object and `finish_reason: "error"` while HTTP stays 200** ([streaming docs](https://openrouter.ai/docs/api/reference/streaming)).

**Harness rules derived**: (1) accumulate by `index`, but start a new call whenever a delta carries a new `id` or a `function.name` even if `index` repeats (Ollama #15457); (2) accept `arguments` as string or object; (3) treat `finish_reason` ∈ {`tool_calls`,`tool`} as tool-call turns, and **also treat `stop` as a tool-call turn if any tool_calls were accumulated**; (4) ignore SSE comment lines; (5) handle top-level `error` objects inside stream events.

### B2. Parallel tool calls, tools+stream matrix, plain-text tool-call leakage

| Server | `tools` + `stream` | `parallel_tool_calls` | Notes |
|---|---|---|---|
| Ollama `/v1` | Works (whole-call chunks), historically flaky | **Not supported** (field listed unsupported; `tool_choice` also unsupported) ([docs](https://docs.ollama.com/api/openai-compatibility)) | Multiple calls can still occur but indexes are broken (#15457) |
| llama.cpp | Works with `--jinja` (since PR #12379) | Supported on some models, **off by default** — pass `"parallel_tool_calls": true` ([docs](https://github.com/ggml-org/llama.cpp/blob/master/docs/function-calling.md)) | Generic fallback parser for unknown templates; KV-cache quantization degrades tool calling |
| vLLM | Works | **Parser-dependent**: hermes/pythonic/llama4/xlam yes; `llama3_json` no; Mistral 7B unreliable ([docs](https://docs.vllm.ai/en/latest/features/tool_calling.html)) | `strict` accepted but ignored |
| LM Studio | Works (post-2025 fixes) | Works; split-across-chunks drop bug fixed ([changelog](https://lmstudio.ai/docs/developer/api-changelog)) | "Native" vs "default" tool use below |
| OpenRouter | Works | Depends on the underlying model/provider | finish_reason normalized |

**LM Studio native vs default tool use** ([docs](https://lmstudio.ai/docs/developer/openai-compat/tools)): models with native tool-template support get the model's own format (Qwen `<tools>` XML, Llama JSON, etc.); for models **without** native support, LM Studio prompt-injects a "default format" (subject to change) and converts `tool` role messages to `user` role so templates without a tool role still work. Native-support models perform markedly better.

**Plain-text tool-call leakage** — the single most common small-model failure: the tool call appears in `delta.content` instead of `tool_calls` because the server's parser didn't match the model's emission format. Formats seen in the wild:
- **Hermes/Qwen style**: `<tool_call>{"name": "...", "arguments": {...}}</tool_call>` tags in content (when `--jinja` is off in llama.cpp, or the parser is mismatched).
- **Qwen2.5-Coder**: emits ```` ```json ```` fenced `{"name", "arguments"}` blocks and does **not** use the Hermes format despite being a Qwen model — vLLM's `hermes` parser fails silently on it ([community parser](https://github.com/hanXen/vllm-qwen2.5-coder-tool-parser)).
- **Qwen3-Coder**: XML-ish `<tool_call><function=name><parameter=key>value...` format requiring a dedicated parser ([llama.cpp #15012](https://github.com/ggml-org/llama.cpp/issues/15012)); LM Studio had streaming bugs with these XML-tagged calls ([bug #1071](https://github.com/lmstudio-ai/lmstudio-bug-tracker/issues/1071)).
- **Raw JSON in content**: `{"name": "...", "arguments": {...}}` as the entire message (seen via Ollama with qwen2.5-coder; [hermes-agent #5867](https://github.com/NousResearch/hermes-agent/issues/5867)).
- **Pythonic**: `[func_name(arg=value)]` (Llama-4-style and `pythonic`-parser models; these models can't mix text + calls).

**Harness rule**: implement a content-fallback parser — if `finish_reason != "tool_calls"` and no structured tool_calls arrived, scan accumulated content for `<tool_call>...</tool_call>`, fenced/raw `{"name":...,"arguments":...}` JSON, and optionally pythonic calls; promote matches to tool calls. This is exactly the fallback hermes-agent and others converged on.

### B3. Token usage reporting in streams (`stream_options: {"include_usage": true}`)

OpenAI convention: all chunks get `usage: null`; one final chunk before `[DONE]` carries `usage` with an empty `choices` array.

- **Ollama**: supported — docs explicitly list `stream_options` (`include_usage`) for `/v1/chat/completions` and `/v1/completions` ([docs](https://docs.ollama.com/api/openai-compatibility)).
- **llama.cpp**: supported; minor spec deviation — usage is attached to a slightly different chunk than OpenAI does ([#15443](https://github.com/ggml-org/llama.cpp/issues/15443)); also returns extra `timings` data.
- **vLLM**: supported (broken pre-0.6, fixed via [#6371](https://github.com/vllm-project/vllm/issues/6371)/[PR #9475](https://github.com/vllm-project/vllm/pull/9475)); can be configured to emit usage on every chunk; past bug with wrong `completion_tokens` in streaming ([#8625](https://github.com/vllm-project/vllm/issues/8625)).
- **LM Studio**: historically **did not return usage when streaming** ([lmstudio-js #184](https://github.com/lmstudio-ai/lmstudio-js/issues/184)); treat as may-be-absent and verify against your installed version.
- **OpenRouter**: `stream_options.include_usage` and `usage: {include: true}` are now **deprecated no-ops — usage is always included** in the final chunk, with prompt/completion/reasoning/cached token breakdowns ([usage accounting](https://openrouter.ai/docs/use-cases/usage-accounting)).

**Harness rule**: always send `stream_options: {"include_usage": true}` when streaming (harmless where ignored), accept a usage-bearing chunk with empty or non-empty `choices` at any position near stream end, and fall back to client-side estimation when absent (LM Studio).

### B4. `reasoning_content` / thinking fields in deltas

- **The de-facto convention is DeepSeek's**: `delta.reasoning_content` (string) streams before `delta.content`. Critical: **never echo reasoning back** into subsequent request `messages` — DeepSeek-style APIs reject it, and it wastes context everywhere else.
- **llama.cpp**: `--reasoning-format` controls extraction — `deepseek` (default with `--jinja`) puts thoughts in `message.reasoning_content` / `delta.reasoning_content`; `none` leaves raw `<think>` tags inline in `content`; `deepseek-legacy` does both ([server README](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md), [PR #11607](https://app.semanticdiff.com/gh/ggml-org/llama.cpp/pull/11607/overview)). Streaming of thoughts works since PR #12379.
- **vLLM**: enable with `--reasoning-parser {deepseek_r1, qwen3, ...}` (the old `--enable-reasoning` flag is gone/deprecated). **Breaking rename: recent vLLM renamed the field `reasoning_content` → `reasoning`** — the docs state: "`reasoning` used to be called `reasoning_content`. To migrate, directly replace `reasoning_content` with `reasoning`" ([reasoning outputs docs](https://docs.vllm.ai/en/latest/features/reasoning_outputs/)). Reasoning and tool calling compose: tool calls are parsed only from `content`, reasoning from `reasoning`.
- **Ollama**: `/v1` accepts `reasoning_effort` as a request field; the native API separates thinking into its own field, but `/v1` reasoning surfacing is under-documented — with some models/templates `<think>` tags leak into `content`. Verify per model at runtime.
- **LM Studio**: has an app-level setting that splits `<think>` blocks into a `reasoning_content` field in OpenAI-compat responses (DeepSeek-R1-style); default behavior varies by version — treat as optional. (Low confidence; verify against your installed version.)
- **OpenRouter**: uses its own `delta.reasoning` (string) plus a structured `choices[].delta.reasoning_details` array; reasoning is included by default when models emit it, controllable via the `reasoning` request param, and billed as output tokens ([reasoning tokens docs](https://openrouter.ai/docs/use-cases/reasoning-tokens)).

**Harness rule**: in your delta struct, capture `reasoning_content` **and** `reasoning` (serde alias) **and** tolerate inline `<think>...</think>` in content as a last resort; render to a "thinking" pane; strip from history sent back to the server.

---

## Key sources
- crates.io API (versions/dates, queried 2026-06-05): `https://crates.io/api/v1/crates/<name>`
- [Ratatui 0.30 highlights](https://ratatui.rs/highlights/v030/) · [ratatui releases](https://github.com/ratatui/ratatui/releases) · [ratatui-textarea](https://github.com/ratatui/ratatui-textarea)
- [reqwest CHANGELOG](https://github.com/seanmonstar/reqwest/blob/master/CHANGELOG.md) · [toml CHANGELOG](https://github.com/toml-rs/toml/blob/main/crates/toml/CHANGELOG.md) · [clap CHANGELOG](https://github.com/clap-rs/clap/blob/master/CHANGELOG.md) · [crossterm CHANGELOG](https://github.com/crossterm-rs/crossterm/blob/master/CHANGELOG.md) · [tokio releases](https://github.com/tokio-rs/tokio/releases)
- [async fn in dyn trait — async fundamentals initiative](https://rust-lang.github.io/async-fundamentals-initiative/explainer/async_fn_in_dyn_trait.html) · [async-trait](https://crates.io/crates/async-trait)
- Ollama: [OpenAI compatibility docs](https://docs.ollama.com/api/openai-compatibility) · [streaming tool calling blog](https://ollama.com/blog/streaming-tool) · issues [#9084](https://github.com/ollama/ollama/issues/9084), [#9632](https://github.com/ollama/ollama/issues/9632), [#12557](https://github.com/ollama/ollama/issues/12557), [#15457](https://github.com/ollama/ollama/issues/15457) · [PR #7963](https://github.com/ollama/ollama/pull/7963)
- llama.cpp: [function-calling.md](https://github.com/ggml-org/llama.cpp/blob/master/docs/function-calling.md) · [server README](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md) · [PR #12379 (streaming tool calls/thoughts)](https://github.com/ggml-org/llama.cpp/pull/12379) · issues [#20198](https://github.com/ggml-org/llama.cpp/issues/20198), [#15443](https://github.com/ggml-org/llama.cpp/issues/15443), [#15012](https://github.com/ggml-org/llama.cpp/issues/15012) · [discussion #12601](https://github.com/ggml-org/llama.cpp/discussions/12601)
- vLLM: [tool calling docs](https://docs.vllm.ai/en/latest/features/tool_calling.html) · [reasoning outputs docs](https://docs.vllm.ai/en/latest/features/reasoning_outputs/) · issues [#9693](https://github.com/vllm-project/vllm/issues/9693), [#6371](https://github.com/vllm-project/vllm/issues/6371), [#8625](https://github.com/vllm-project/vllm/issues/8625) · [PR #10782](https://github.com/vllm-project/vllm/pull/10782)
- LM Studio: [OpenAI compat](https://lmstudio.ai/docs/developer/openai-compat) · [tool use](https://lmstudio.ai/docs/developer/openai-compat/tools) · [API changelog](https://lmstudio.ai/docs/developer/api-changelog) · bugs [#649](https://github.com/lmstudio-ai/lmstudio-bug-tracker/issues/649), [#1071](https://github.com/lmstudio-ai/lmstudio-bug-tracker/issues/1071) · [lmstudio-js #184](https://github.com/lmstudio-ai/lmstudio-js/issues/184)
- OpenRouter: [streaming](https://openrouter.ai/docs/api/reference/streaming) · [usage accounting](https://openrouter.ai/docs/use-cases/usage-accounting) · [reasoning tokens](https://openrouter.ai/docs/use-cases/reasoning-tokens) · [standardized finish reasons](https://openrouter.ai/announcements/standardized-finish-reasons)
- Plain-text tool calls: [hermes-agent #5867](https://github.com/NousResearch/hermes-agent/issues/5867) · [Qwen2.5-Coder vLLM parser](https://github.com/hanXen/vllm-qwen2.5-coder-tool-parser) · [Qwen function calling docs](https://qwen.readthedocs.io/en/latest/framework/function_call.html)