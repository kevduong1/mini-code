//! Wire types for the chat completions API. (WP3)
//!
//! Every response field `Option` + `#[serde(default)]`; never
//! `deny_unknown_fields`. `tool_calls[].function.arguments` must accept
//! string OR object (llama.cpp #20198) — model it as an untagged enum and
//! stringify objects. Delta must capture `reasoning_content` with serde
//! alias `reasoning` (vLLM rename).
