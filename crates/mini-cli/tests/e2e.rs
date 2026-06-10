//! End-to-end: the REAL stack — stock wiring, OpenAI provider over HTTP,
//! agent loop, real tools, real subagent strategy — against a canned SSE
//! server. This is the test no isolated work package could write.

use std::sync::{Arc, Mutex};

use mini_cli::wiring::{self, WiringOptions};
use mini_core::config::{Config, ModelProfile};
use mini_core::protocol::{AgentEvent, SessionEvent};
use mini_core::TurnEndReason;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

/// Serve one canned SSE body per incoming request (last one repeats),
/// capturing request bodies. Connection: close per request, so reqwest
/// reconnects and request ordering is deterministic.
async fn sse_server(responses: Vec<String>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let bodies = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured = bodies.clone();
    tokio::spawn(async move {
        let mut served = 0usize;
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let body = responses
                .get(served)
                .or_else(|| responses.last())
                .cloned()
                .unwrap_or_default();
            served += 1;

            // Read headers + Content-Length body.
            let mut buf = Vec::new();
            let mut tmp = [0u8; 8192];
            let (header_end, content_len) = loop {
                let n = match sock.read(&mut tmp).await {
                    Ok(0) | Err(_) => break (0, 0),
                    Ok(n) => n,
                };
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                    let len = headers
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    break (pos + 4, len);
                }
            };
            while buf.len() < header_end + content_len {
                let n = match sock.read(&mut tmp).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                buf.extend_from_slice(&tmp[..n]);
            }
            captured
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(&buf[header_end..]).into_owned());

            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    (base_url, bodies)
}

fn sse(chunks: &[serde_json::Value]) -> String {
    let mut out = String::new();
    for c in chunks {
        out.push_str(&format!("data: {c}\n\n"));
    }
    out.push_str("data: [DONE]\n\n");
    out
}

fn tool_call_chunk(id: &str, name: &str, args: &str) -> serde_json::Value {
    serde_json::json!({"choices":[{"index":0,"delta":{"tool_calls":[
        {"index":0,"id":id,"function":{"name":name,"arguments":args}}
    ]},"finish_reason":null}]})
}

fn text_chunk(text: &str) -> serde_json::Value {
    serde_json::json!({"choices":[{"index":0,"delta":{"content":text},"finish_reason":null}]})
}

fn finish_chunk(reason: &str) -> serde_json::Value {
    serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}],
        "usage":{"prompt_tokens":10,"completion_tokens":5}})
}

fn profile(base_url: &str) -> ModelProfile {
    serde_json::from_value(serde_json::json!({
        "base_url": base_url,
        "model": "e2e-test",
    }))
    .unwrap()
}

fn opts(cwd: &std::path::Path) -> WiringOptions {
    WiringOptions {
        initial_mode: "build".into(),
        strategy: "one_shot".into(),
        yolo: true,
        no_index: true, // walkdir fallback: keep e2e fast and hermetic
        cache_dir: None,
        cwd: Some(cwd.to_path_buf()),
        sessions_dir: None,
    }
}

/// Model calls read_file on a real file, then answers using its content.
#[tokio::test]
async fn tool_roundtrip_through_real_stack() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hello.txt"), "salutations from disk\n").unwrap();

    let (base_url, bodies) = sse_server(vec![
        sse(&[
            tool_call_chunk("call_1", "read_file", r#"{"path":"hello.txt"}"#),
            finish_chunk("tool_calls"),
        ]),
        sse(&[text_chunk("The file says: salutations"), finish_chunk("stop")]),
    ])
    .await;

    let session =
        wiring::build_session(&Config::default(), profile(&base_url), opts(dir.path())).unwrap();
    let outcome = session
        .handle
        .run_to_completion("what does hello.txt say?".into(), CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(outcome.reason, TurnEndReason::Completed);
    assert_eq!(outcome.final_text, "The file says: salutations");
    assert!(outcome.usage.total() > 0);

    // The second request's transcript must carry the REAL tool result.
    {
        let captured = bodies.lock().unwrap();
        assert_eq!(captured.len(), 2);
        assert!(
            captured[1].contains("salutations from disk"),
            "tool result missing from follow-up request: {}",
            captured[1]
        );
        // And the wire format must be OpenAI-shaped: arguments as a string.
        assert!(captured[1].contains(r#""role":"tool""#), "{}", captured[1]);
    }

    session.handle.shutdown().await.unwrap();
}

/// Parent spawns a subagent (one_shot strategy); the child runs its own
/// turn against the same server; the parent answers using the child's
/// result. Exercises AgentSpawner, forward_events nesting, and
/// run_to_completion plumbing — the paths WP7 could not test in isolation.
#[tokio::test]
async fn subagent_chain_through_real_stack() {
    let dir = tempfile::tempdir().unwrap();

    let (base_url, bodies) = sse_server(vec![
        // 1: parent decides to delegate.
        sse(&[
            tool_call_chunk("call_1", "spawn_agent", r#"{"task":"scout the repo"}"#),
            finish_chunk("tool_calls"),
        ]),
        // 2: the CHILD's turn — answers directly.
        sse(&[text_chunk("child says: two files, both rust"), finish_chunk("stop")]),
        // 3: parent's follow-up using the child's answer.
        sse(&[text_chunk("Done. Scout found two rust files."), finish_chunk("stop")]),
    ])
    .await;

    let session =
        wiring::build_session(&Config::default(), profile(&base_url), opts(dir.path())).unwrap();

    // Watch for subagent lifecycle events while the turn runs.
    let mut events = session.handle.subscribe();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen2 = seen.clone();
    let watcher = tokio::spawn(async move {
        while let Ok(SessionEvent { event, .. }) = events.recv().await {
            let mut s = seen2.lock().unwrap();
            match &event {
                AgentEvent::SubagentStarted { agent, .. } => s.push(format!("started:{agent}")),
                AgentEvent::SubagentEvent { agent, .. } => s.push(format!("nested:{agent}")),
                AgentEvent::SubagentFinished { agent, result_preview } => {
                    s.push(format!("finished:{agent}:{result_preview}"))
                }
                AgentEvent::TurnFinished { .. } => break,
                _ => {}
            }
        }
    });

    let outcome = session
        .handle
        .run_to_completion("delegate a scouting task".into(), CancellationToken::new())
        .await
        .unwrap();
    let _ = watcher.await;

    assert_eq!(outcome.reason, TurnEndReason::Completed);
    assert_eq!(outcome.final_text, "Done. Scout found two rust files.");

    // Three model requests: parent, child, parent.
    assert_eq!(bodies.lock().unwrap().len(), 3);
    // Parent's follow-up carries the child's answer as the tool result.
    assert!(
        bodies.lock().unwrap()[2].contains("child says: two files, both rust"),
        "{}",
        bodies.lock().unwrap()[2]
    );

    // Subagent lifecycle: started -> nested events -> finished with preview.
    {
        let seen = seen.lock().unwrap();
        assert!(seen.iter().any(|e| e.starts_with("started:sub-")), "{seen:?}");
        assert!(seen.iter().any(|e| e.starts_with("nested:sub-")), "{seen:?}");
        assert!(
            seen.iter().any(|e| e.starts_with("finished:sub-") && e.contains("child says")),
            "{seen:?}"
        );
    }

    session.handle.shutdown().await.unwrap();
}

/// Lenient extraction e2e: the model emits a Qwen-style <tool_call> tag as
/// plain text (no native tool_calls); the xml_tag extractor must still
/// drive a real tool execution.
#[tokio::test]
async fn text_tool_call_extraction_through_real_stack() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("x.txt"), "lenient parsing works\n").unwrap();

    let (base_url, bodies) = sse_server(vec![
        sse(&[
            text_chunk(r#"<tool_call>{"name": "read_file", "arguments": {"path": "x.txt"}}</tool_call>"#),
            finish_chunk("stop"),
        ]),
        sse(&[text_chunk("got it"), finish_chunk("stop")]),
    ])
    .await;

    let session =
        wiring::build_session(&Config::default(), profile(&base_url), opts(dir.path())).unwrap();
    let outcome = session
        .handle
        .run_to_completion("read x.txt".into(), CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(outcome.final_text, "got it");
    assert!(
        bodies.lock().unwrap()[1].contains("lenient parsing works"),
        "{}",
        bodies.lock().unwrap()[1]
    );
    session.handle.shutdown().await.unwrap();
}

/// Auto-compaction over the wire: turn 1 blows the (tiny) context budget,
/// so turn 2 first runs a summary request and then threads the summary
/// head into its own hop.
#[tokio::test]
async fn auto_compact_through_real_stack() {
    let dir = tempfile::tempdir().unwrap();
    let big = "z".repeat(2000);

    let (base_url, bodies) = sse_server(vec![
        sse(&[text_chunk(&big), finish_chunk("stop")]), // turn 1 reply
        sse(&[text_chunk("- compacted summary -"), finish_chunk("stop")]), // summary
        sse(&[text_chunk("post-compact answer"), finish_chunk("stop")]), // turn 2 reply
    ])
    .await;

    let mut config = Config::default();
    config.context.compact_at = 0.5;
    config.context.protect_last_messages = 1;
    config.context.reserve_tokens = 100;
    let mut profile = profile(&base_url);
    profile.context_window = 600; // threshold: 300 tokens

    let session = wiring::build_session(&config, profile, opts(dir.path())).unwrap();
    let mut events = session.handle.subscribe();

    session
        .handle
        .run_to_completion("turn one".into(), CancellationToken::new())
        .await
        .unwrap();
    let outcome = session
        .handle
        .run_to_completion("turn two".into(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(outcome.reason, TurnEndReason::Completed);
    assert_eq!(outcome.final_text, "post-compact answer");

    {
        let captured = bodies.lock().unwrap();
        assert_eq!(captured.len(), 3, "turn1, summary, turn2");
        assert!(
            captured[1].contains("Summarize this coding session"),
            "summary request missing its prompt: {}",
            captured[1]
        );
        assert!(
            captured[2].contains("[Conversation summary]"),
            "compacted head missing from turn 2: {}",
            captured[2]
        );
        assert!(
            !captured[2].contains(&big),
            "the original oversized reply must be gone from turn 2"
        );
    }

    let mut saw_compacted = false;
    while let Ok(SessionEvent { event, .. }) = events.try_recv() {
        if matches!(event, AgentEvent::Compacted { .. }) {
            saw_compacted = true;
        }
    }
    assert!(saw_compacted, "no Compacted event observed");

    session.handle.shutdown().await.unwrap();
}

/// /new over the wire: after NewSession the next request carries only the
/// system prompt and the fresh user message.
#[tokio::test]
async fn new_session_through_real_stack() {
    let dir = tempfile::tempdir().unwrap();

    let (base_url, bodies) = sse_server(vec![
        sse(&[text_chunk("first answer"), finish_chunk("stop")]),
        sse(&[text_chunk("fresh answer"), finish_chunk("stop")]),
    ])
    .await;

    let session =
        wiring::build_session(&Config::default(), profile(&base_url), opts(dir.path())).unwrap();
    session
        .handle
        .run_to_completion("remember me".into(), CancellationToken::new())
        .await
        .unwrap();
    session.handle.commands.send(mini_core::AgentCommand::NewSession).await.unwrap();
    let outcome = session
        .handle
        .run_to_completion("fresh start".into(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(outcome.final_text, "fresh answer");

    {
        let captured = bodies.lock().unwrap();
        assert_eq!(captured.len(), 2);
        let body: serde_json::Value = serde_json::from_str(&captured[1]).unwrap();
        let msgs = body["messages"].as_array().unwrap();
        // system + the new user message only — no trace of the first turn.
        assert_eq!(msgs.len(), 2, "{msgs:?}");
        assert!(!captured[1].contains("remember me"), "{}", captured[1]);
    }

    session.handle.shutdown().await.unwrap();
}

/// Session persistence over the wire: a session saved by one process-worth
/// of wiring is resumed by a second, and the follow-up request replays the
/// restored conversation. Also proves the wiring plumb (sessions_dir set
/// AFTER the spawner, so only the depth-0 agent persists).
#[tokio::test]
async fn save_and_resume_through_real_stack() {
    let dir = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    let with_store = |cwd: &std::path::Path| WiringOptions {
        sessions_dir: Some(store.path().to_path_buf()),
        ..opts(cwd)
    };

    let (base_url, bodies) = sse_server(vec![
        sse(&[text_chunk("first answer"), finish_chunk("stop")]),
        sse(&[text_chunk("resumed answer"), finish_chunk("stop")]),
    ])
    .await;

    // "Process" A: one turn, then a clean shutdown (which awaits the runner,
    // so the autosave is on disk before B looks).
    let session_a =
        wiring::build_session(&Config::default(), profile(&base_url), with_store(dir.path()))
            .unwrap();
    session_a
        .handle
        .run_to_completion("remember me".into(), CancellationToken::new())
        .await
        .unwrap();
    session_a.handle.shutdown().await.unwrap();

    let saved = mini_core::session_store::latest(store.path()).expect("autosaved session");
    assert_eq!(saved.preview, "remember me");

    // "Process" B: resume by id, then ask a follow-up.
    let session_b =
        wiring::build_session(&Config::default(), profile(&base_url), with_store(dir.path()))
            .unwrap();
    session_b
        .handle
        .commands
        .send(mini_core::AgentCommand::ResumeSession { id: saved.id.clone() })
        .await
        .unwrap();
    let outcome = session_b
        .handle
        .run_to_completion("do you remember?".into(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(outcome.final_text, "resumed answer");

    {
        let captured = bodies.lock().unwrap();
        assert_eq!(captured.len(), 2);
        let body: serde_json::Value = serde_json::from_str(&captured[1]).unwrap();
        let msgs = body["messages"].as_array().unwrap();
        // system + restored user/assistant + the follow-up user message.
        assert_eq!(msgs.len(), 4, "{msgs:?}");
        assert!(captured[1].contains("remember me"), "{}", captured[1]);
        assert!(captured[1].contains("first answer"), "{}", captured[1]);
    }

    // The render state was restored too, and B kept the SAME session id.
    let snap = session_b.handle.snapshot().await;
    assert!(
        snap.transcript.iter().any(|c| matches!(
            c,
            mini_core::TranscriptCell::User { text } if text == "remember me"
        )),
        "{:?}",
        snap.transcript
    );
    session_b.handle.shutdown().await.unwrap();
    let sessions = mini_core::session_store::list(store.path());
    assert_eq!(sessions.len(), 1, "resume must continue the same session file");
}
