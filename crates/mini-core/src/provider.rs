//! The LLM provider abstraction. `mini-provider-openai` is the first
//! implementation; anything that can produce a `StreamDelta` stream plugs in.

use futures::stream::BoxStream;
use tokio_util::sync::CancellationToken;

use crate::config::ModelProfile;
use crate::tool::ToolSpec;
use crate::types::{FinishReason, Message, TokenUsage};

#[derive(Debug, Clone)]
pub struct CompletionRequest {
    /// Rendered system prompt (sent as the first `system` message).
    pub system: String,
    /// Conversation so far, excluding the system message.
    pub messages: Vec<Message>,
    /// Tool specs to advertise. Empty, or `profile.native_tools == false`,
    /// means the provider omits the `tools` field from the payload entirely.
    pub tools: Vec<ToolSpec>,
    pub profile: ModelProfile,
}

/// One unit of streamed model output, normalized across server quirks.
#[derive(Debug, Clone)]
pub enum StreamDelta {
    /// Visible assistant text.
    Text(String),
    /// Reasoning text (`reasoning_content`, `reasoning`, or inline `<think>`).
    /// Displayed, never echoed back to the model.
    Reasoning(String),
    /// A fragment of a (possibly multi-) tool call. Fed to the assembler.
    ToolCallDelta(ToolCallDelta),
    /// Usage chunk (may arrive with empty `choices`, near stream end).
    Usage(TokenUsage),
    /// Stream end. `finish_reason` may be absent (some servers omit it,
    /// or close without `[DONE]`) — that is NOT an error.
    Done { finish_reason: Option<FinishReason> },
}

#[derive(Debug, Clone)]
pub struct ToolCallDelta {
    /// `tool_calls[i].index` from the wire. NOTE (Ollama #15457): some
    /// servers send ALL calls at index 0 — the assembler must also start a
    /// new call when a delta carries a new `id` or `function.name`.
    pub index: u32,
    pub id: Option<String>,
    pub name: Option<String>,
    /// Fragment of the JSON arguments string (already stringified if the
    /// server sent an object — llama.cpp #20198).
    pub arguments_fragment: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    /// Could not connect / request failed before any token arrived. Retryable.
    #[error("connection failed: {0}")]
    Connect(String),
    #[error("HTTP {status}: {body}")]
    Http { status: u16, body: String },
    /// Server reported an error object mid-stream over HTTP 200 (OpenRouter).
    #[error("mid-stream error: {0}")]
    MidStream(String),
    #[error("could not decode response: {0}")]
    Decode(String),
    #[error("cancelled")]
    Cancelled,
}

impl ProviderError {
    /// Safe to retry only when no tokens have been consumed yet.
    pub fn retryable(&self) -> bool {
        match self {
            ProviderError::Connect(_) => true,
            ProviderError::Http { status, .. } => *status >= 500 || *status == 429,
            _ => false,
        }
    }
}

pub type DeltaStream = BoxStream<'static, Result<StreamDelta, ProviderError>>;

/// Dyn-dispatched, hence `#[async_trait]` (AFIT is stable but not
/// dyn-compatible on Rust 1.91).
#[async_trait::async_trait]
pub trait Provider: Send + Sync {
    fn name(&self) -> &str;

    /// Open a streaming completion. Implementations should return quickly
    /// (connection errors) and surface everything else through the stream.
    /// `cancel` must abort the underlying request when fired.
    async fn complete(
        &self,
        req: CompletionRequest,
        cancel: CancellationToken,
    ) -> Result<DeltaStream, ProviderError>;
}
