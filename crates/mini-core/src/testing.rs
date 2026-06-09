//! Test doubles for harness development: a scripted provider, a closure
//! tool, and a passthrough extractor. Public because every crate's tests
//! (and downstream embedders' tests) use them.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use futures::StreamExt;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::agent::handle::{EVENT_CAPACITY, EventSink, Shared};
use crate::config::ModelProfile;
use crate::extract::{Extracted, RawAssistantOutput, ToolCallExtractor, repair_json};
use crate::protocol::SessionEvent;
use crate::provider::{CompletionRequest, DeltaStream, Provider, ProviderError, StreamDelta};
use crate::tool::{OutputLimits, Tool, ToolCtx, ToolEffect, ToolError, ToolOutput, ToolSpec};
use crate::types::ToolCall;

/// A standalone `ToolCtx` + event receiver for testing tools outside a
/// running agent (mini-tools' tests, embedder test suites). Events the tool
/// emits (`ToolCallProgress`...) arrive on the receiver.
pub fn tool_ctx(cwd: impl Into<PathBuf>) -> (ToolCtx, broadcast::Receiver<SessionEvent>) {
    let shared = Arc::new(Shared::new());
    let (tx, rx) = broadcast::channel(EVENT_CAPACITY);
    let sink = EventSink::new(shared, tx);
    (
        ToolCtx {
            cwd: cwd.into(),
            call_id: "call_test".to_string(),
            cancel: CancellationToken::new(),
            events: sink,
            depth: 0,
            limits: OutputLimits::default(),
        },
        rx,
    )
}

/// A profile pointing nowhere, for tests.
pub fn test_profile() -> ModelProfile {
    serde_json::from_value(serde_json::json!({
        "base_url": "http://localhost:0/v1",
        "model": "stub-model",
    }))
    .expect("test profile")
}

/// Scripted provider: each `complete()` call pops the next script and
/// streams its deltas. When scripts run out it streams
/// `[Text("done"), Done]`. Records every request for assertions.
#[derive(Default)]
pub struct StubProvider {
    scripts: Mutex<VecDeque<Script>>,
    requests: Mutex<Vec<CompletionRequest>>,
}

struct Script {
    deltas: Vec<Result<StreamDelta, ProviderError>>,
    /// After the deltas the stream hangs forever instead of ending —
    /// drives cancel-mid-stream tests.
    hang: bool,
}

impl StubProvider {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue one model "hop" worth of deltas.
    pub fn push_script(&self, deltas: Vec<Result<StreamDelta, ProviderError>>) {
        self.scripts.lock().expect("scripts lock").push_back(Script { deltas, hang: false });
    }

    /// Queue a hop that streams the deltas then hangs until cancelled.
    pub fn push_hanging(&self, deltas: Vec<Result<StreamDelta, ProviderError>>) {
        self.scripts.lock().expect("scripts lock").push_back(Script { deltas, hang: true });
    }

    /// Convenience: a hop that streams text then finishes.
    pub fn push_text(&self, text: &str) {
        self.push_script(vec![
            Ok(StreamDelta::Text(text.to_string())),
            Ok(StreamDelta::Done { finish_reason: None }),
        ]);
    }

    /// Requests seen so far (clone of the log).
    pub fn requests(&self) -> Vec<CompletionRequest> {
        self.requests.lock().expect("requests lock").clone()
    }
}

#[async_trait::async_trait]
impl Provider for StubProvider {
    fn name(&self) -> &str {
        "stub"
    }

    async fn complete(
        &self,
        req: CompletionRequest,
        _cancel: CancellationToken,
    ) -> Result<DeltaStream, ProviderError> {
        self.requests.lock().expect("requests lock").push(req);
        let script =
            self.scripts.lock().expect("scripts lock").pop_front().unwrap_or_else(|| Script {
                deltas: vec![
                    Ok(StreamDelta::Text("done".to_string())),
                    Ok(StreamDelta::Done { finish_reason: None }),
                ],
                hang: false,
            });
        if script.hang {
            Ok(futures::stream::iter(script.deltas).chain(futures::stream::pending()).boxed())
        } else {
            Ok(futures::stream::iter(script.deltas).boxed())
        }
    }
}

/// A tool built from a closure — the fastest way to a custom test tool.
///
/// ```ignore
/// FnTool::new("echo", "Echo the input.", ToolEffect::ReadOnly,
///     serde_json::json!({"type":"object","properties":{"text":{"type":"string"}}}),
///     |args| Ok(ToolOutput::ok(args["text"].as_str().unwrap_or("").to_string())))
/// ```
pub struct FnTool {
    spec: ToolSpec,
    effect: ToolEffect,
    f: Box<dyn Fn(serde_json::Value) -> Result<ToolOutput, ToolError> + Send + Sync>,
}

impl FnTool {
    pub fn new(
        name: &str,
        description: &str,
        effect: ToolEffect,
        parameters: serde_json::Value,
        f: impl Fn(serde_json::Value) -> Result<ToolOutput, ToolError> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            spec: ToolSpec {
                name: name.to_string(),
                description: description.to_string(),
                parameters,
            },
            effect,
            f: Box::new(f),
        })
    }
}

#[async_trait::async_trait]
impl Tool for FnTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn effect(&self) -> ToolEffect {
        self.effect
    }

    async fn run(&self, args: serde_json::Value, _ctx: &ToolCtx) -> Result<ToolOutput, ToolError> {
        (self.f)(args)
    }
}

/// Minimal extractor: converts native calls via `repair_json`, otherwise
/// claims with no calls (always claims — put it last in test chains).
pub struct PassthroughExtractor;

impl ToolCallExtractor for PassthroughExtractor {
    fn name(&self) -> &'static str {
        "passthrough"
    }

    fn extract(&self, raw: &RawAssistantOutput, _known_tools: &[ToolSpec]) -> Option<Extracted> {
        let mut calls = Vec::new();
        for (i, rc) in raw.native_calls.iter().enumerate() {
            let arguments = if rc.arguments.trim().is_empty() {
                serde_json::json!({})
            } else {
                repair_json(&rc.arguments).unwrap_or_else(|_| serde_json::json!({}))
            };
            calls.push(ToolCall {
                id: rc.id.clone().unwrap_or_else(|| format!("call_{i}")),
                name: rc.name.clone(),
                arguments,
            });
        }
        Some(Extracted { calls, cleaned_text: raw.text.clone() })
    }
}
