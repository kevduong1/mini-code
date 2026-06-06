//! OpenAI-compatible provider: reqwest + eventsource-stream + the
//! quirk-hardened normalization from docs/ARCHITECTURE.md §5 and
//! docs/research/openai-compat.md.
//!
//! - `wire.rs`: serde request/chunk structs. Every response field is
//!   `Option` + `#[serde(default)]`, `arguments` is accepted as string OR
//!   object, `reasoning_content` carries the `reasoning` alias, and a
//!   top-level `error` object can arrive mid-stream over HTTP 200.
//! - `stream.rs`: bytes stream -> eventsource-stream -> `StreamDelta`.
//!   Stateful inline `<think>` splitting, `[DONE]`/EOF tolerance,
//!   finish_reason mapping ("tool" -> ToolCalls; "stop" with accumulated
//!   calls is still a tool turn — the LOOP decides, the provider just
//!   reports), usage chunks with empty choices.
//! - `client.rs`: POST {base_url}/chat/completions, bearer auth when the
//!   profile resolves a key, `stream_options: {"include_usage": true}`
//!   unless the profile opts out, connect-phase-only retry with a
//!   configurable backoff schedule (the loop owns retry for HTTP errors).

mod client;
mod stream;
mod wire;

pub use client::OpenAiProvider;
