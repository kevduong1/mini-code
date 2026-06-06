//! SSE chunk stream -> `StreamDelta` normalization.
//!
//! [`deltas_from_bytes`] is a pure function over any byte stream, so the
//! whole pipeline is testable without HTTP. Quirk handling (ARCHITECTURE §5):
//!
//! - `[DONE]`, EOF without `[DONE]`, and a missing `finish_reason` all end
//!   the stream with `Done` — never an error.
//! - `finish_reason` is remembered rather than emitted immediately: usage
//!   chunks (possibly with empty `choices`) may still follow before `[DONE]`.
//! - Unparseable data lines are skipped with a warning; they do not kill the
//!   stream. SSE comment lines (`: OPENROUTER PROCESSING`) are dropped by
//!   eventsource-stream per the SSE spec.
//! - A top-level `error` object over HTTP 200 (OpenRouter) becomes
//!   `ProviderError::MidStream` and terminates the stream.
//! - `finish_reason` mapping: `"tool_calls"`/`"tool"` -> `ToolCalls`,
//!   `"stop"` -> `Stop`, `"length"` -> `Length`, anything else -> `Other`.
//!   "stop with accumulated tool calls is still a tool turn" is the LOOP's
//!   decision — the provider reports faithfully.
//! - Tool-call deltas pass through faithfully, repeated indexes included
//!   (Ollama #15457) — assembly is core's job.
//! - Inline `<think>...</think>` leaked into `content` is routed to
//!   `StreamDelta::Reasoning` by a stateful splitter that survives tags split
//!   across chunk boundaries and a leading `<think>` with no closing tag.

use std::collections::VecDeque;
use std::fmt;

use eventsource_stream::Eventsource;
use futures::stream::{Stream, StreamExt};
use mini_core::provider::{ProviderError, StreamDelta, ToolCallDelta};
use mini_core::types::{FinishReason, TokenUsage};

use crate::wire;

/// Map a raw wire `finish_reason` onto the normalized enum.
pub(crate) fn map_finish_reason(raw: &str) -> FinishReason {
    match raw {
        "stop" => FinishReason::Stop,
        // llama.cpp's docs show "tool" — accept both spellings.
        "tool_calls" | "tool" => FinishReason::ToolCalls,
        "length" => FinishReason::Length,
        other => FinishReason::Other(other.to_string()),
    }
}

/// Turn a raw SSE byte stream into normalized [`StreamDelta`]s.
///
/// Pure over its input: feed it `reqwest::Response::bytes_stream()` in
/// production or an in-memory `futures::stream::iter` in tests.
pub(crate) fn deltas_from_bytes<S, B, E>(
    bytes: S,
) -> impl Stream<Item = Result<StreamDelta, ProviderError>> + Send + 'static
where
    S: Stream<Item = Result<B, E>> + Send + 'static,
    B: AsRef<[u8]> + Send + 'static,
    E: fmt::Display + Send + 'static,
{
    // Box::pin because reqwest's byte stream is not Unpin.
    let events = Box::pin(bytes.eventsource());
    futures::stream::unfold((events, Pipeline::new()), |(mut events, mut p)| async move {
        loop {
            if let Some(item) = p.queue.pop_front() {
                return Some((item, (events, p)));
            }
            if p.finished {
                return None;
            }
            match events.next().await {
                Some(Ok(event)) => p.handle_data(&event.data),
                Some(Err(e)) => {
                    // Transport/decoding failure after tokens started flowing:
                    // not retryable, surfaced once and the stream ends.
                    p.finished = true;
                    p.queue
                        .push_back(Err(ProviderError::Decode(format!("SSE stream error: {e}"))));
                }
                // EOF without [DONE] is a normal end on several servers.
                None => {
                    p.finished = true;
                    p.handle_eof();
                }
            }
        }
    })
}

/// Accumulated per-stream state: the think splitter, the queue of deltas not
/// yet handed downstream, and the finish reason seen so far.
struct Pipeline {
    splitter: ThinkSplitter,
    queue: VecDeque<Result<StreamDelta, ProviderError>>,
    pending_finish: Option<FinishReason>,
    finished: bool,
    /// Set once the server uses a dedicated reasoning channel
    /// (`reasoning_content`/`reasoning`). After that we stop scanning
    /// `content` for inline `<think>` tags — that heuristic is a last resort
    /// for servers WITHOUT a reasoning channel, and running it unconditionally
    /// would eat legitimate literal `<think>` text the model writes in prose.
    saw_reasoning_channel: bool,
}

impl Pipeline {
    fn new() -> Self {
        Self {
            splitter: ThinkSplitter::default(),
            queue: VecDeque::new(),
            saw_reasoning_channel: false,
            pending_finish: None,
            finished: false,
        }
    }

    /// Process one SSE `data:` payload.
    fn handle_data(&mut self, data: &str) {
        if data.trim() == "[DONE]" {
            self.end(true);
            return;
        }
        let chunk: wire::ChatChunk = match serde_json::from_str(data) {
            Ok(c) => c,
            Err(e) => {
                // A garbled line must not kill the stream — skip it.
                let preview: String = data.chars().take(200).collect();
                tracing::warn!(error = %e, data = %preview, "skipping unparseable SSE data line");
                return;
            }
        };

        if let Some(err) = chunk.error {
            // Mid-stream error object over HTTP 200 (OpenRouter). Flush any
            // held-back text first so the loop can salvage it.
            self.flush_splitter();
            self.queue.push_back(Err(ProviderError::MidStream(err.render())));
            self.finished = true;
            return;
        }

        for choice in chunk.choices {
            if let Some(delta) = choice.delta {
                if let Some(r) = delta.reasoning_content.filter(|r| !r.is_empty()) {
                    if !self.saw_reasoning_channel {
                        // First reasoning chunk: trust the server's channel from
                        // here on. Flush anything the inline splitter was
                        // holding back as visible text.
                        self.saw_reasoning_channel = true;
                        self.flush_splitter();
                    }
                    self.queue.push_back(Ok(StreamDelta::Reasoning(r)));
                }
                if let Some(content) = delta.content {
                    if self.saw_reasoning_channel {
                        // Dedicated reasoning channel in use: don't second-guess
                        // the visible text (a literal `<think>` here is content).
                        if !content.is_empty() {
                            self.queue.push_back(Ok(StreamDelta::Text(content)));
                        }
                    } else {
                        let mut out = Vec::new();
                        self.splitter.feed(&content, &mut out);
                        self.queue.extend(out.into_iter().map(Ok));
                    }
                }
                for tc in delta.tool_calls.unwrap_or_default() {
                    let (name, fragment) = match tc.function {
                        Some(f) => (
                            f.name,
                            f.arguments
                                .map(wire::StringOrObject::into_arguments_string)
                                .unwrap_or_default(),
                        ),
                        None => (None, String::new()),
                    };
                    self.queue.push_back(Ok(StreamDelta::ToolCallDelta(ToolCallDelta {
                        index: tc.index.unwrap_or(0),
                        id: tc.id,
                        name,
                        arguments_fragment: fragment,
                    })));
                }
            }
            if let Some(reason) = choice.finish_reason {
                // Remember, don't emit: usage chunks may still follow.
                self.pending_finish = Some(map_finish_reason(&reason));
            }
        }

        if let Some(u) = chunk.usage {
            self.queue.push_back(Ok(StreamDelta::Usage(TokenUsage {
                prompt_tokens: u.prompt_tokens,
                completion_tokens: u.completion_tokens,
            })));
        }
    }

    fn handle_eof(&mut self) {
        self.end(false);
    }

    fn end(&mut self, mark_finished: bool) {
        self.flush_splitter();
        self.queue
            .push_back(Ok(StreamDelta::Done { finish_reason: self.pending_finish.take() }));
        if mark_finished {
            self.finished = true;
        }
    }

    fn flush_splitter(&mut self) {
        let mut out = Vec::new();
        self.splitter.flush(&mut out);
        self.queue.extend(out.into_iter().map(Ok));
    }
}

// ---------------------------------------------------------------------------
// Inline <think> splitter
// ---------------------------------------------------------------------------

const THINK_OPEN: &str = "<think>";
const THINK_CLOSE: &str = "</think>";

/// Stateful splitter for think tags leaked into `content` by small models.
///
/// Text inside `<think>...</think>` becomes `Reasoning`, the tags themselves
/// are consumed. A tag split across chunk boundaries is handled by holding
/// back only the suffix that could still be a tag prefix (the carry buffer);
/// a leading `<think>` with no closing tag routes everything to `Reasoning`
/// until stream end.
#[derive(Default)]
struct ThinkSplitter {
    in_think: bool,
    carry: String,
}

impl ThinkSplitter {
    fn feed(&mut self, chunk: &str, out: &mut Vec<StreamDelta>) {
        let mut buf = std::mem::take(&mut self.carry);
        buf.push_str(chunk);
        loop {
            let tag = if self.in_think { THINK_CLOSE } else { THINK_OPEN };
            match buf.find(tag) {
                Some(pos) => {
                    self.emit(&buf[..pos], out);
                    buf.drain(..pos + tag.len());
                    self.in_think = !self.in_think;
                }
                None => {
                    let hold = partial_tag_suffix(&buf, tag);
                    let emit_to = buf.len() - hold;
                    self.emit(&buf[..emit_to], out);
                    buf.drain(..emit_to);
                    self.carry = buf;
                    return;
                }
            }
        }
    }

    /// Stream ended: a held-back partial tag never completed, so it is
    /// literal text in whatever mode we were in.
    fn flush(&mut self, out: &mut Vec<StreamDelta>) {
        let rest = std::mem::take(&mut self.carry);
        self.emit(&rest, out);
    }

    fn emit(&self, text: &str, out: &mut Vec<StreamDelta>) {
        if text.is_empty() {
            return;
        }
        out.push(if self.in_think {
            StreamDelta::Reasoning(text.to_string())
        } else {
            StreamDelta::Text(text.to_string())
        });
    }
}

/// Length of the longest suffix of `buf` that is a prefix of `tag` — the
/// only text worth holding back across a chunk boundary.
fn partial_tag_suffix(buf: &str, tag: &str) -> usize {
    let max = tag.len().min(buf.len());
    for len in (1..=max).rev() {
        let start = buf.len() - len;
        if buf.is_char_boundary(start) && tag.starts_with(&buf[start..]) {
            return len;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use futures::StreamExt;

    use super::*;

    /// Run the pipeline over in-memory byte chunks and collect everything.
    fn run_chunks(parts: Vec<&'static str>) -> Vec<Result<StreamDelta, ProviderError>> {
        let bytes = futures::stream::iter(
            parts.into_iter().map(|p| Ok::<&[u8], Infallible>(p.as_bytes())),
        );
        futures::executor::block_on(deltas_from_bytes(bytes).collect())
    }

    pub(super) fn run(input: &'static str) -> Vec<Result<StreamDelta, ProviderError>> {
        run_chunks(vec![input])
    }

    /// Compact render for whole-stream assertions.
    fn show(r: &Result<StreamDelta, ProviderError>) -> String {
        match r {
            Ok(StreamDelta::Text(t)) => format!("T:{t}"),
            Ok(StreamDelta::Reasoning(t)) => format!("R:{t}"),
            Ok(StreamDelta::ToolCallDelta(d)) => format!(
                "TC[{}] id={:?} name={:?} args={}",
                d.index, d.id, d.name, d.arguments_fragment
            ),
            Ok(StreamDelta::Usage(u)) => format!("U:{}/{}", u.prompt_tokens, u.completion_tokens),
            Ok(StreamDelta::Done { finish_reason }) => format!("D:{finish_reason:?}"),
            Err(e) => format!("E:{e}"),
        }
    }

    pub(super) fn assert_stream(out: &[Result<StreamDelta, ProviderError>], expected: &[&str]) {
        let rendered: Vec<String> = out.iter().map(show).collect();
        assert_eq!(rendered, expected);
    }

    #[test]
    fn text_then_done_stop() {
        let out = run(concat!(
            r#"data: {"choices":[{"delta":{"content":"Hi"}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ));
        assert_stream(&out, &["T:Hi", "D:Some(Stop)"]);
    }

    #[test]
    fn multi_tool_call_index_accumulation() {
        // Interleaved fragments across two indexes — passed through in order,
        // assembly is core's job.
        let out = run(concat!(
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"read_file","arguments":""}}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":"}},{"index":1,"id":"call_b","type":"function","function":{"name":"grep","arguments":"{\"pattern\":\"x\"}"}}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.txt\"}"}}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ));
        assert_stream(
            &out,
            &[
                "TC[0] id=Some(\"call_a\") name=Some(\"read_file\") args=",
                "TC[0] id=None name=None args={\"path\":",
                "TC[1] id=Some(\"call_b\") name=Some(\"grep\") args={\"pattern\":\"x\"}",
                "TC[0] id=None name=None args=\"a.txt\"}",
                "D:Some(ToolCalls)",
            ],
        );
    }

    #[test]
    fn repeated_index_zero_passes_through_faithfully() {
        // Ollama #15457: two distinct calls both at index 0. The provider
        // forwards both untouched; the assembler keys off the new id/name.
        let out = run(concat!(
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","function":{"name":"ls","arguments":"{}"}}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_b","function":{"name":"grep","arguments":"{\"pattern\":\"q\"}"}}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ));
        // finish_reason "stop" despite accumulated calls: reported as-is,
        // the loop decides it is still a tool turn.
        assert_stream(
            &out,
            &[
                "TC[0] id=Some(\"call_a\") name=Some(\"ls\") args={}",
                "TC[0] id=Some(\"call_b\") name=Some(\"grep\") args={\"pattern\":\"q\"}",
                "D:Some(Stop)",
            ],
        );
    }

    #[test]
    fn arguments_arriving_as_object_are_stringified() {
        let out = run(concat!(
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"read_file","arguments":{"path":"a.txt"}}}]}}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ));
        assert_stream(
            &out,
            &["TC[0] id=Some(\"call_1\") name=Some(\"read_file\") args={\"path\":\"a.txt\"}", "D:None"],
        );
    }

    #[test]
    fn reasoning_content_chunks() {
        let out = run(concat!(
            r#"data: {"choices":[{"delta":{"reasoning_content":"thinking..."}}],"usage":null}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{"content":"answer"}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ));
        assert_stream(&out, &["R:thinking...", "T:answer", "D:Some(Stop)"]);
    }

    #[test]
    fn reasoning_alias_field() {
        // vLLM/OpenRouter renamed reasoning_content -> reasoning.
        let out = run(concat!(
            r#"data: {"choices":[{"delta":{"reasoning":"hmm"}}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ));
        assert_stream(&out, &["R:hmm", "D:None"]);
    }

    #[test]
    fn inline_think_split_across_chunks_mid_tag() {
        // The opening tag is split "<thi" / "nk>" across two SSE events.
        let out = run(concat!(
            r#"data: {"choices":[{"delta":{"content":"Hello <thi"}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{"content":"nk>I should read the file</think>Okay."}}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ));
        assert_stream(&out, &["T:Hello ", "R:I should read the file", "T:Okay.", "D:None"]);
    }

    #[test]
    fn leading_think_without_closing_tag() {
        // Everything after a leading <think> is reasoning until stream end.
        let out = run(concat!(
            r#"data: {"choices":[{"delta":{"content":"<think>all of"}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{"content":" this is reasoning"}}]}"#,
            "\n\n",
        ));
        assert_stream(&out, &["R:all of", "R: this is reasoning", "D:None"]);
    }

    #[test]
    fn finish_reason_tool_maps_to_tool_calls() {
        let out = run(concat!(
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"ls","arguments":"{}"}}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{},"finish_reason":"tool"}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ));
        assert_stream(
            &out,
            &["TC[0] id=Some(\"call_1\") name=Some(\"ls\") args={}", "D:Some(ToolCalls)"],
        );
    }

    #[test]
    fn eof_without_done_and_missing_finish_reason() {
        let out = run(concat!(r#"data: {"choices":[{"delta":{"content":"partial"}}]}"#, "\n\n"));
        assert_stream(&out, &["T:partial", "D:None"]);
    }

    #[test]
    fn usage_chunk_with_empty_choices() {
        let out = run(concat!(
            r#"data: {"choices":[{"delta":{"content":"x"}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            "\n\n",
            r#"data: {"choices":[],"usage":{"prompt_tokens":11,"completion_tokens":3,"total_tokens":14}}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ));
        // finish_reason arrived before the usage chunk and is still reported.
        assert_stream(&out, &["T:x", "U:11/3", "D:Some(Stop)"]);
    }

    #[test]
    fn mid_stream_error_object_over_200() {
        let out = run(concat!(
            r#"data: {"choices":[{"delta":{"content":"par"}}]}"#,
            "\n\n",
            r#"data: {"error":{"message":"upstream overloaded","code":502}}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ));
        // Salvageable text first, then the error; nothing after (no Done).
        assert_stream(&out, &["T:par", "E:mid-stream error: upstream overloaded (code 502)"]);
    }

    #[test]
    fn sse_comment_lines_are_ignored() {
        let out = run(concat!(
            ": OPENROUTER PROCESSING\n\n",
            r#"data: {"choices":[{"delta":{"content":"hi"}}]}"#,
            "\n\n",
            ": OPENROUTER PROCESSING\n\n",
            "data: [DONE]\n\n",
        ));
        assert_stream(&out, &["T:hi", "D:None"]);
    }

    #[test]
    fn unparseable_data_line_is_skipped() {
        let out = run(concat!(
            "data: {not json at all\n\n",
            r#"data: {"choices":[{"delta":{"content":"ok"}}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ));
        assert_stream(&out, &["T:ok", "D:None"]);
    }

    #[test]
    fn finish_reason_length_and_unknown() {
        let out = run(concat!(
            r#"data: {"choices":[{"delta":{},"finish_reason":"length"}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ));
        assert_stream(&out, &["D:Some(Length)"]);

        let out = run(concat!(
            r#"data: {"choices":[{"delta":{},"finish_reason":"content_filter"}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ));
        assert_stream(&out, &["D:Some(Other(\"content_filter\"))"]);
    }

    #[test]
    fn sse_event_split_across_byte_chunks() {
        // The JSON itself is split mid-key across two byte chunks; the SSE
        // layer reassembles lines before we ever see them.
        let out = run_chunks(vec![
            "data: {\"choices\":[{\"delta\":{\"con",
            "tent\":\"AB\"}}]}\n\ndata: [DONE]\n\n",
        ]);
        assert_stream(&out, &["T:AB", "D:None"]);
    }

    #[test]
    fn splitter_handles_tags_split_at_every_boundary() {
        let mut s = ThinkSplitter::default();
        let mut out = Vec::new();
        s.feed("Hello <thi", &mut out);
        s.feed("nk>secret", &mut out);
        s.feed(" stuff</thi", &mut out);
        s.feed("nk> world", &mut out);
        s.flush(&mut out);
        let rendered: Vec<String> = out.iter().map(|d| show(&Ok(d.clone()))).collect();
        assert_eq!(rendered, ["T:Hello ", "R:secret", "R: stuff", "T: world"]);
    }

    #[test]
    fn splitter_releases_false_tag_prefixes() {
        let mut s = ThinkSplitter::default();
        let mut out = Vec::new();
        s.feed("a <", &mut out); // "<" could start a tag: held back
        s.feed("b 2", &mut out); // it could not: released as text
        s.flush(&mut out);
        let rendered: Vec<String> = out.iter().map(|d| show(&Ok(d.clone()))).collect();
        assert_eq!(rendered, ["T:a ", "T:<b 2"]);
    }

    #[test]
    fn splitter_flushes_unclosed_partial_tag_as_text() {
        let mut s = ThinkSplitter::default();
        let mut out = Vec::new();
        s.feed("done <thin", &mut out);
        s.flush(&mut out); // stream ended before the tag completed
        let rendered: Vec<String> = out.iter().map(|d| show(&Ok(d.clone()))).collect();
        assert_eq!(rendered, ["T:done ", "T:<thin"]);
    }

    #[test]
    fn map_finish_reason_table() {
        assert_eq!(map_finish_reason("stop"), FinishReason::Stop);
        assert_eq!(map_finish_reason("tool_calls"), FinishReason::ToolCalls);
        assert_eq!(map_finish_reason("tool"), FinishReason::ToolCalls);
        assert_eq!(map_finish_reason("length"), FinishReason::Length);
        assert_eq!(map_finish_reason("error"), FinishReason::Other("error".into()));
    }
}

#[cfg(test)]
mod think_gating_regressions {
    use super::tests::*;

    /// #7: when the server uses a dedicated reasoning channel, a literal
    /// `<think>` the model writes in VISIBLE content must NOT be stripped.
    #[test]
    fn literal_think_in_content_survives_when_reasoning_channel_present() {
        let out = run(concat!(
            r#"data: {"choices":[{"delta":{"reasoning_content":"hmm"}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{"content":"Use the <think> tag like <think>X</think>."}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ));
        assert_stream(
            &out,
            &[
                "R:hmm",
                "T:Use the <think> tag like <think>X</think>.",
                "D:Some(Stop)",
            ],
        );
    }

    /// #7 control: with NO reasoning channel, inline `<think>` is still split
    /// out (the last-resort path for R1-distill-style leakage).
    #[test]
    fn inline_think_still_split_without_reasoning_channel() {
        let out = run(concat!(
            r#"data: {"choices":[{"delta":{"content":"<think>planning</think>Answer."}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ));
        assert_stream(&out, &["R:planning", "T:Answer.", "D:Some(Stop)"]);
    }
}
