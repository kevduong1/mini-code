//! Wire types for the OpenAI chat completions API.
//!
//! Request side: typed `Serialize` structs built from a
//! [`CompletionRequest`]. Assistant `tool_calls` serialize their `arguments`
//! as a JSON *string* (the OpenAI contract), `tools` is omitted entirely when
//! empty or when the profile disables native tools, and `stream_options` is
//! sent unless the profile opts out.
//!
//! Response side: every field is `Option` + `#[serde(default)]` and nothing
//! is `deny_unknown_fields` — small-model servers add, drop, and null fields
//! freely. `function.arguments` accepts string OR object (llama.cpp #20198),
//! `reasoning_content` carries the `reasoning` alias (vLLM rename), and a
//! top-level `error` object can arrive mid-stream over HTTP 200 (OpenRouter).

use serde::{Deserialize, Serialize};

use mini_core::provider::CompletionRequest;
use mini_core::types::Message;

// ---------------------------------------------------------------------------
// Request payload
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub(crate) struct ChatRequest {
    pub model: String,
    pub messages: Vec<WireMessage>,
    /// `None` => key omitted: empty `tools: []` confuses several servers and
    /// wastes context on models that cannot use them anyway.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<WireTool>>,
    pub stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_options: Option<StreamOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub(crate) enum WireMessage {
    System {
        content: String,
    },
    User {
        content: String,
    },
    Assistant {
        content: String,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<WireToolCall>,
    },
    Tool {
        tool_call_id: String,
        content: String,
    },
}

#[derive(Debug, Serialize)]
pub(crate) struct WireToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub function: WireFunctionCall,
}

#[derive(Debug, Serialize)]
pub(crate) struct WireFunctionCall {
    pub name: String,
    /// JSON-encoded arguments object — a STRING on the wire, never an object.
    pub arguments: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct WireTool {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub function: WireToolDef,
}

#[derive(Debug, Serialize)]
pub(crate) struct WireToolDef {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

#[derive(Debug, Serialize)]
pub(crate) struct StreamOptions {
    pub include_usage: bool,
}

/// Build the chat-completions payload from a [`CompletionRequest`]: rendered
/// system prompt first, then the transcript, with all profile quirk knobs
/// applied.
pub(crate) fn build_request(req: &CompletionRequest) -> ChatRequest {
    let mut messages = Vec::with_capacity(req.messages.len() + 1);
    messages.push(WireMessage::System { content: req.system.clone() });
    for m in &req.messages {
        messages.push(match m {
            Message::System { content } => WireMessage::System { content: content.clone() },
            Message::User { content } => WireMessage::User { content: content.clone() },
            Message::Assistant { content, tool_calls } => WireMessage::Assistant {
                content: content.clone(),
                tool_calls: tool_calls
                    .iter()
                    .map(|c| WireToolCall {
                        id: c.id.clone(),
                        kind: "function",
                        function: WireFunctionCall {
                            name: c.name.clone(),
                            arguments: c.arguments.to_string(),
                        },
                    })
                    .collect(),
            },
            Message::Tool { tool_call_id, content } => WireMessage::Tool {
                tool_call_id: tool_call_id.clone(),
                content: content.clone(),
            },
        });
    }

    // No native tools => the tools key disappears entirely; the system prompt
    // lists tools and the text extractors carry the load (ARCHITECTURE §5).
    let tools = if req.profile.native_tools && !req.tools.is_empty() {
        Some(
            req.tools
                .iter()
                .map(|t| WireTool {
                    kind: "function",
                    function: WireToolDef {
                        name: t.name.clone(),
                        description: t.description.clone(),
                        parameters: t.parameters.clone(),
                    },
                })
                .collect(),
        )
    } else {
        None
    };

    ChatRequest {
        model: req.profile.model.clone(),
        messages,
        tools,
        stream: true,
        stream_options: req
            .profile
            .send_stream_options
            .then_some(StreamOptions { include_usage: true }),
        temperature: req.profile.temperature,
        max_tokens: req.profile.max_tokens,
    }
}

// ---------------------------------------------------------------------------
// Response chunks
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct ChatChunk {
    /// May be empty or missing — usage-only chunks do this (OpenAI spec).
    #[serde(default)]
    pub choices: Vec<ChunkChoice>,
    #[serde(default)]
    pub usage: Option<WireUsage>,
    /// Top-level error object delivered mid-stream over HTTP 200 (OpenRouter).
    #[serde(default)]
    pub error: Option<WireError>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ChunkChoice {
    #[serde(default)]
    pub delta: Option<ChunkDelta>,
    /// Raw string — mapped to `FinishReason` in `stream.rs` so non-standard
    /// values ("tool", "error", ...) survive as `Other`.
    #[serde(default)]
    pub finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ChunkDelta {
    #[serde(default)]
    pub content: Option<String>,
    /// DeepSeek convention; vLLM renamed the field to `reasoning` and
    /// OpenRouter uses `reasoning` too — the alias catches both.
    #[serde(default, alias = "reasoning")]
    pub reasoning_content: Option<String>,
    #[serde(default)]
    pub tool_calls: Option<Vec<WireToolCallDelta>>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct WireToolCallDelta {
    #[serde(default)]
    pub index: Option<u32>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub function: Option<WireFunctionDelta>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct WireFunctionDelta {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arguments: Option<StringOrObject>,
}

/// `function.arguments` per spec is a string fragment, but some llama.cpp
/// builds send a parsed JSON object (#20198). Objects are re-stringified so
/// downstream assembly always concatenates strings.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum StringOrObject {
    Str(String),
    Obj(serde_json::Value),
}

impl StringOrObject {
    pub(crate) fn into_arguments_string(self) -> String {
        match self {
            StringOrObject::Str(s) => s,
            StringOrObject::Obj(v) => v.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub(crate) struct WireUsage {
    #[serde(default)]
    pub prompt_tokens: u32,
    #[serde(default)]
    pub completion_tokens: u32,
}

#[derive(Debug, Deserialize)]
pub(crate) struct WireError {
    #[serde(default)]
    pub message: Option<String>,
    /// Number or string depending on the server; kept loose.
    #[serde(default)]
    pub code: Option<serde_json::Value>,
}

impl WireError {
    pub(crate) fn render(&self) -> String {
        let msg = self.message.as_deref().unwrap_or("unknown error");
        match &self.code {
            Some(code) => format!("{msg} (code {code})"),
            None => msg.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use mini_core::config::ModelProfile;
    use mini_core::tool::ToolSpec;
    use mini_core::types::ToolCall;
    use serde_json::json;

    use super::*;

    fn profile(overrides: serde_json::Value) -> ModelProfile {
        let mut base = json!({ "base_url": "http://localhost:1234/v1", "model": "qwen" });
        if let (Some(b), Some(o)) = (base.as_object_mut(), overrides.as_object()) {
            for (k, v) in o {
                b.insert(k.clone(), v.clone());
            }
        }
        serde_json::from_value(base).expect("valid profile")
    }

    fn request(profile: ModelProfile) -> CompletionRequest {
        CompletionRequest {
            system: "You are mini-code.".into(),
            messages: vec![
                Message::User { content: "hi".into() },
                Message::Assistant {
                    content: "calling".into(),
                    tool_calls: vec![ToolCall {
                        id: "call_0".into(),
                        name: "read_file".into(),
                        arguments: json!({"path": "a.txt"}),
                    }],
                },
                Message::Tool { tool_call_id: "call_0".into(), content: "ok".into() },
            ],
            tools: vec![ToolSpec {
                name: "read_file".into(),
                description: "Read a file.".into(),
                parameters: json!({"type":"object","properties":{"path":{"type":"string"}}}),
            }],
            profile,
        }
    }

    #[test]
    fn full_payload_native_tools_on() {
        let prof = profile(json!({ "temperature": 0.5, "max_tokens": 256 }));
        let payload = serde_json::to_value(build_request(&request(prof))).expect("serialize");
        assert_eq!(
            payload,
            json!({
                "model": "qwen",
                "messages": [
                    {"role": "system", "content": "You are mini-code."},
                    {"role": "user", "content": "hi"},
                    {"role": "assistant", "content": "calling", "tool_calls": [
                        {"id": "call_0", "type": "function",
                         "function": {"name": "read_file", "arguments": "{\"path\":\"a.txt\"}"}}
                    ]},
                    {"role": "tool", "tool_call_id": "call_0", "content": "ok"}
                ],
                "tools": [
                    {"type": "function", "function": {
                        "name": "read_file",
                        "description": "Read a file.",
                        "parameters": {"type":"object","properties":{"path":{"type":"string"}}}
                    }}
                ],
                "stream": true,
                "stream_options": {"include_usage": true},
                "temperature": 0.5,
                "max_tokens": 256
            })
        );
    }

    #[test]
    fn native_tools_off_omits_tools_key() {
        let prof = profile(json!({ "native_tools": false }));
        let payload = serde_json::to_value(build_request(&request(prof))).expect("serialize");
        assert!(payload.get("tools").is_none(), "tools key must be absent");
    }

    #[test]
    fn empty_tools_omits_tools_key() {
        let mut req = request(profile(json!({})));
        req.tools.clear();
        let payload = serde_json::to_value(build_request(&req)).expect("serialize");
        assert!(payload.get("tools").is_none(), "tools key must be absent");
    }

    #[test]
    fn send_stream_options_false_omits_stream_options() {
        let prof = profile(json!({ "send_stream_options": false }));
        let payload = serde_json::to_value(build_request(&request(prof))).expect("serialize");
        assert!(payload.get("stream_options").is_none());
        assert_eq!(payload["stream"], json!(true));
    }

    #[test]
    fn unset_sampling_knobs_are_omitted() {
        let payload =
            serde_json::to_value(build_request(&request(profile(json!({}))))).expect("serialize");
        assert!(payload.get("temperature").is_none());
        assert!(payload.get("max_tokens").is_none());
    }

    #[test]
    fn chunk_tolerates_unknown_fields_and_alias() {
        let chunk: ChatChunk = serde_json::from_str(
            r#"{"id":"x","object":"chat.completion.chunk","created":1,"model":"m",
                "system_fingerprint":"f","timings":{"ms":1},
                "choices":[{"index":0,"delta":{"role":"assistant","reasoning":"hmm",
                "tool_calls":[{"index":0,"id":"call_1","type":"function",
                "function":{"name":"ls","arguments":{"path":"."}}}]},"logprobs":null,
                "finish_reason":null}]}"#,
        )
        .expect("deserialize");
        let delta = chunk.choices[0].delta.as_ref().expect("delta");
        assert_eq!(delta.reasoning_content.as_deref(), Some("hmm"));
        let args = delta.tool_calls.as_ref().expect("tool_calls")[0]
            .function
            .as_ref()
            .expect("function")
            .arguments
            .as_ref()
            .expect("arguments");
        assert!(matches!(args, StringOrObject::Obj(_)));
    }
}
