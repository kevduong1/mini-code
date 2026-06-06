//! HTTP client + `Provider` impl for OpenAI-compatible chat completions.
//!
//! `POST {base_url}/chat/completions` with `stream: true`. The payload, auth
//! header, endpoint, and quirk knobs all come from the request's
//! `ModelProfile` (the loop passes the active profile per request); the
//! profile held by the struct is the construction-time default exposed via
//! [`OpenAiProvider::profile`].
//!
//! Retry policy: by default this client is SINGLE-SHOT — the agent loop's
//! `open_stream` owns pre-token retry (connect errors and 5xx/429 alike), so
//! retrying here too would compound (N×M attempts). The internal
//! connect-retry loop remains available via [`OpenAiProvider::with_backoff`]
//! (used by tests and embedders that drive the provider without the loop).
//! A `connect_timeout` bounds how long an unreachable host can hang.

use std::time::Duration;

use futures::StreamExt;
use mini_core::config::ModelProfile;
use mini_core::provider::{CompletionRequest, DeltaStream, Provider, ProviderError};
use tokio_util::sync::CancellationToken;

use crate::{stream, wire};

/// OpenAI-compatible chat completions provider.
pub struct OpenAiProvider {
    profile: ModelProfile,
    http: reqwest::Client,
    /// Connect-phase retry delays, one retry per entry. Empty by default
    /// (single-shot — the agent loop owns retry). Tests/embedders that drive
    /// the provider directly set this via [`OpenAiProvider::with_backoff`].
    backoff: Vec<Duration>,
}

/// Bound on how long a single connect attempt may hang before failing — keeps
/// an unreachable `base_url` (typo'd host, server down) from stalling instead
/// of surfacing a prompt error the loop can retry/report.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

impl OpenAiProvider {
    pub fn new(profile: ModelProfile) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { profile, http, backoff: Vec::new() }
    }

    /// Override the connect-retry backoff schedule (mainly for tests).
    pub fn with_backoff(mut self, schedule: Vec<Duration>) -> Self {
        self.backoff = schedule;
        self
    }

    pub fn profile(&self) -> &ModelProfile {
        &self.profile
    }
}

#[async_trait::async_trait]
impl Provider for OpenAiProvider {
    fn name(&self) -> &str {
        "openai-compat"
    }

    async fn complete(
        &self,
        req: CompletionRequest,
        cancel: CancellationToken,
    ) -> Result<DeltaStream, ProviderError> {
        let payload = wire::build_request(&req);
        let url = format!("{}/chat/completions", req.profile.base_url.trim_end_matches('/'));
        let api_key = req.profile.resolve_api_key();

        let mut attempt = 0usize;
        let resp = loop {
            let mut builder = self.http.post(&url).json(&payload);
            if let Some(key) = &api_key {
                builder = builder.bearer_auth(key);
            }
            let sent = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                r = builder.send() => r,
            };
            match sent {
                Ok(resp) => break resp,
                // Connect-phase only: the server never saw the request, so a
                // retry cannot duplicate work or replay tokens.
                Err(e) if e.is_connect() && attempt < self.backoff.len() => {
                    let delay = self.backoff[attempt];
                    attempt += 1;
                    tracing::warn!(
                        error = %e,
                        attempt,
                        delay_ms = delay.as_millis() as u64,
                        "connect failed; retrying"
                    );
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
                Err(e) => return Err(ProviderError::Connect(e.to_string())),
            }
        };

        let status = resp.status();
        if !status.is_success() {
            let body = match resp.text().await {
                Ok(b) => truncate_body(b, 2048),
                Err(e) => format!("<unreadable body: {e}>"),
            };
            return Err(ProviderError::Http { status: status.as_u16(), body });
        }

        // Cancel ends the stream promptly; the caller dropping the stream
        // then aborts the underlying connection.
        let deltas = stream::deltas_from_bytes(resp.bytes_stream());
        Ok(deltas.take_until(cancel.cancelled_owned()).boxed())
    }
}

/// Clip an error body to `max` bytes on a char boundary — enough to diagnose,
/// small enough to relay as corrective text.
fn truncate_body(mut body: String, max: usize) -> String {
    if body.len() <= max {
        return body;
    }
    let mut cut = max;
    while cut > 0 && !body.is_char_boundary(cut) {
        cut -= 1;
    }
    body.truncate(cut);
    body.push_str("…[truncated]");
    body
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;
    use mini_core::provider::StreamDelta;
    use mini_core::tool::ToolSpec;
    use mini_core::types::{FinishReason, Message};
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    fn profile(base_url: &str) -> ModelProfile {
        serde_json::from_value(json!({ "base_url": base_url, "model": "test-model" }))
            .expect("valid profile")
    }

    fn simple_req(profile: ModelProfile) -> CompletionRequest {
        CompletionRequest {
            system: "sys".into(),
            messages: vec![Message::User { content: "hi".into() }],
            tools: vec![ToolSpec {
                name: "ls".into(),
                description: "List files.".into(),
                parameters: json!({"type":"object","properties":{}}),
            }],
            profile,
        }
    }

    fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|w| w == needle)
    }

    /// Accept one connection, read the full HTTP request (headers +
    /// content-length body), reply with canned bytes, close.
    async fn serve_one(
        listener: tokio::net::TcpListener,
        response: &'static str,
    ) -> (String, String) {
        let (mut sock, _) = listener.accept().await.expect("accept");
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            let n = sock.read(&mut tmp).await.expect("read");
            assert!(n > 0, "client closed before sending a full request");
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = find(&buf, b"\r\n\r\n") {
                break pos;
            }
        };
        let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let content_length: usize = headers
            .lines()
            .find_map(|l| {
                let (name, value) = l.split_once(':')?;
                if name.trim().eq_ignore_ascii_case("content-length") {
                    value.trim().parse().ok()
                } else {
                    None
                }
            })
            .expect("request must carry content-length");
        while buf.len() < header_end + 4 + content_length {
            let n = sock.read(&mut tmp).await.expect("read body");
            assert!(n > 0, "client closed mid-body");
            buf.extend_from_slice(&tmp[..n]);
        }
        let body =
            String::from_utf8_lossy(&buf[header_end + 4..header_end + 4 + content_length])
                .to_string();
        sock.write_all(response.as_bytes()).await.expect("write response");
        sock.shutdown().await.ok();
        (headers, body)
    }

    #[tokio::test]
    async fn live_roundtrip_headers_payload_and_deltas() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        const RESPONSE: &str = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Content-Type: text/event-stream\r\n",
            "Connection: close\r\n",
            "\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":2}}\n\n",
            "data: [DONE]\n\n",
        );
        let server = tokio::spawn(serve_one(listener, RESPONSE));

        let mut prof = profile(&format!("http://{addr}/v1"));
        prof.api_key = Some("sk-test".into());
        let provider = OpenAiProvider::new(prof.clone());
        let stream = provider
            .complete(simple_req(prof), CancellationToken::new())
            .await
            .expect("complete");
        let deltas: Vec<_> = stream.collect().await;
        let (headers, body) = server.await.expect("server task");

        let lower = headers.to_lowercase();
        assert!(
            lower.starts_with("post /v1/chat/completions http/1.1"),
            "unexpected request line: {headers}"
        );
        assert!(lower.contains("authorization: bearer sk-test"), "missing auth: {headers}");
        assert!(lower.contains("content-type: application/json"));

        let payload: serde_json::Value = serde_json::from_str(&body).expect("json body");
        assert_eq!(payload["model"], "test-model");
        assert_eq!(payload["stream"], json!(true));
        assert_eq!(payload["stream_options"], json!({"include_usage": true}));
        assert_eq!(payload["messages"][0], json!({"role": "system", "content": "sys"}));
        assert_eq!(payload["messages"][1], json!({"role": "user", "content": "hi"}));
        assert_eq!(payload["tools"][0]["function"]["name"], "ls");

        assert_eq!(deltas.len(), 3, "deltas: {deltas:?}");
        assert!(matches!(&deltas[0], Ok(StreamDelta::Text(t)) if t == "Hello"));
        assert!(matches!(
            &deltas[1],
            Ok(StreamDelta::Usage(u)) if u.prompt_tokens == 7 && u.completion_tokens == 2
        ));
        assert!(matches!(
            &deltas[2],
            Ok(StreamDelta::Done { finish_reason: Some(FinishReason::Stop) })
        ));
    }

    #[tokio::test]
    async fn cancel_mid_stream_ends_promptly() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        const HEAD: &str = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Content-Type: text/event-stream\r\n",
            "\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"tick\"}}]}\n\n",
        );
        // Send one chunk, then hold the connection open without closing.
        let _server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut tmp = [0u8; 8192];
            let _ = sock.read(&mut tmp).await;
            sock.write_all(HEAD.as_bytes()).await.expect("write head");
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let prof = profile(&format!("http://{addr}/v1"));
        let provider = OpenAiProvider::new(prof.clone());
        let cancel = CancellationToken::new();
        let mut stream = provider
            .complete(simple_req(prof), cancel.clone())
            .await
            .expect("complete");

        let first = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("first delta should arrive in time");
        assert!(matches!(first, Some(Ok(StreamDelta::Text(t))) if t == "tick"));

        cancel.cancel();
        let end = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .expect("stream should end promptly after cancel");
        assert!(end.is_none(), "expected stream end, got {end:?}");
    }

    #[tokio::test]
    async fn http_error_status_surfaces_truncated_body() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        const RESPONSE: &str = concat!(
            "HTTP/1.1 401 Unauthorized\r\n",
            "Content-Type: text/plain\r\n",
            "Content-Length: 9\r\n",
            "Connection: close\r\n",
            "\r\n",
            "bad token",
        );
        let server = tokio::spawn(serve_one(listener, RESPONSE));

        let prof = profile(&format!("http://{addr}/v1"));
        let provider = OpenAiProvider::new(prof.clone());
        let err = provider
            .complete(simple_req(prof), CancellationToken::new())
            .await
            .err()
            .expect("http error");
        match err {
            ProviderError::Http { status, body } => {
                assert_eq!(status, 401);
                assert_eq!(body, "bad token");
            }
            other => panic!("expected Http error, got {other}"),
        }
        let _ = server.await;
    }

    #[tokio::test]
    async fn connect_failure_exhausts_zeroed_backoff_quickly() {
        // Grab a free port and close it again — connects will be refused.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        drop(listener);

        let prof = profile(&format!("http://{addr}/v1"));
        let provider =
            OpenAiProvider::new(prof.clone()).with_backoff(vec![Duration::ZERO; 3]);
        let err = tokio::time::timeout(
            Duration::from_secs(10),
            provider.complete(simple_req(prof), CancellationToken::new()),
        )
        .await
        .expect("retries with zero backoff should finish quickly")
        .err()
        .expect("connect error");
        assert!(matches!(err, ProviderError::Connect(_)), "got {err}");
    }

    #[test]
    fn api_key_env_resolution_feeds_the_auth_header() {
        // The client sends `Authorization: Bearer {key}` exactly when
        // resolve_api_key() yields one: env var name -> value, literal wins.
        let mut prof = profile("http://localhost/v1");
        assert_eq!(prof.resolve_api_key(), None);

        prof.api_key_env = Some("MINI_PROVIDER_OPENAI_TEST_KEY".into());
        // SAFETY: test-local var name nothing else in this process reads.
        unsafe { std::env::set_var("MINI_PROVIDER_OPENAI_TEST_KEY", "sk-from-env") };
        assert_eq!(prof.resolve_api_key().as_deref(), Some("sk-from-env"));

        prof.api_key = Some("sk-literal".into());
        assert_eq!(prof.resolve_api_key().as_deref(), Some("sk-literal"));
    }

    #[test]
    fn truncate_body_respects_char_boundaries() {
        let body = "é".repeat(2000); // 4000 bytes of 2-byte chars
        let out = truncate_body(body, 2048);
        assert!(out.starts_with("é"));
        assert!(out.ends_with("…[truncated]"));
        assert!(out.len() <= 2048 + "…[truncated]".len());
    }
}
