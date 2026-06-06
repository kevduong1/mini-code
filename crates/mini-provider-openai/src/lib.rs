//! OpenAI-compatible provider. (WP3)
//!
//! See docs/ARCHITECTURE.md §5 and docs/research/openai-compat.md for the
//! quirk table this crate must implement:
//! - `wire.rs`: serde request/chunk structs, every field `Option` +
//!   `#[serde(default)]`, `arguments` as string-or-object, mid-stream
//!   `error` objects, `reasoning_content` + `reasoning` alias.
//! - `stream.rs`: reqwest bytes stream -> eventsource-stream ->
//!   `StreamDelta`, inline `<think>` splitting, `[DONE]`/EOF handling,
//!   finish_reason mapping ("tool" -> ToolCalls; "stop" with accumulated
//!   calls is still a tool turn — the LOOP decides, the provider just
//!   reports), usage chunks with empty choices.
//! - `client.rs`: POST {base_url}/chat/completions, auth header when a key
//!   resolves, `stream_options: {"include_usage": true}` unless the profile
//!   opts out, 3x retry with backoff on pre-token failures (the loop also
//!   retries; client-level retry covers connect-phase only).

mod client;
mod stream;
mod wire;

pub use client::OpenAiProvider;
