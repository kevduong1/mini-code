//! Render tests: drive `view::draw` against a ratatui `TestBackend` and
//! assert the buffer contains the expected substrings. No real terminal,
//! no wall clock (spinner frames derive from the deterministic tick).

use mini_core::ToolEffect;
use mini_core::protocol::{
    AgentEvent, ApprovalId, SessionEvent, SessionSnapshot, TurnId,
};
use mini_core::types::{TokenUsage, ToolCall};
use mini_tui::app::AppState;
use mini_tui::{TuiOptions, view};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn app_with(events: Vec<AgentEvent>) -> AppState {
    let mut app = AppState::new(SessionSnapshot::default(), TuiOptions::default());
    for (i, event) in events.into_iter().enumerate() {
        app.handle_event(SessionEvent { seq: i as u64 + 1, event });
    }
    app
}

fn render(app: &mut AppState, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("test terminal");
    terminal.draw(|frame| view::draw(frame, app)).expect("draw");
    let buf = terminal.backend().buffer();
    let mut s = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            s.push_str(buf.cell((x, y)).map(|c| c.symbol()).unwrap_or(" "));
        }
        s.push('\n');
    }
    s
}

fn ready() -> AgentEvent {
    AgentEvent::SessionReady {
        model: "qwen2.5-coder".into(),
        mode: "build".into(),
        cwd: "/work".into(),
    }
}

fn read_file_call() -> ToolCall {
    ToolCall {
        id: "c1".into(),
        name: "read_file".into(),
        arguments: serde_json::json!({"path": "src/main.rs"}),
    }
}

#[test]
fn renders_user_message_tool_call_and_status_bar() {
    let turn = TurnId(1);
    let mut app = app_with(vec![
        ready(),
        AgentEvent::TurnStarted { turn },
        AgentEvent::UserMessage { turn, text: "hello world".into() },
        AgentEvent::ToolCallPending {
            turn,
            call: read_file_call(),
            effect: ToolEffect::ReadOnly,
            via: "native".into(),
        },
        AgentEvent::ToolCallFinished {
            call_id: "c1".into(),
            output: "1 fn main() {}".into(),
            is_error: false,
            truncated: false,
            duration_ms: 2,
        },
    ]);
    let screen = render(&mut app, 80, 24);

    assert!(screen.contains("you ❯"), "user prefix missing:\n{screen}");
    assert!(screen.contains("hello world"), "user text missing:\n{screen}");
    assert!(screen.contains("⚒ read_file"), "tool header missing:\n{screen}");
    assert!(screen.contains("fn main() {}"), "tool output missing:\n{screen}");
    // Status bar: model and mode.
    assert!(screen.contains("qwen2.5-coder"), "model missing:\n{screen}");
    assert!(screen.contains("build"), "mode missing:\n{screen}");
}

#[test]
fn streaming_assistant_cell_shows_cursor() {
    let turn = TurnId(1);
    let mut app = app_with(vec![
        ready(),
        AgentEvent::TurnStarted { turn },
        AgentEvent::AssistantDelta { turn, text: "Working on".into() },
    ]);
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("Working on▌"), "streaming cursor missing:\n{screen}");

    // Finalize: cursor gone, cleaned text shown.
    app.handle_event(SessionEvent {
        seq: app.snapshot.seq + 1,
        event: AgentEvent::AssistantMessage { turn, text: "Working on it.".into() },
    });
    let screen = render(&mut app, 80, 24);
    assert!(!screen.contains('▌'), "cursor should clear when done:\n{screen}");
    assert!(screen.contains("Working on it."));
}

#[test]
fn reasoning_collapses_to_one_line_and_expands() {
    let turn = TurnId(1);
    let mut app = app_with(vec![
        ready(),
        AgentEvent::ReasoningDelta { turn, text: "let me think about pointers".into() },
        AgentEvent::AssistantMessage { turn, text: "done".into() },
    ]);
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("✻ thinking"), "collapsed marker missing:\n{screen}");
    assert!(
        !screen.contains("pointers"),
        "reasoning text must be hidden while collapsed:\n{screen}"
    );

    app.thinking_expanded = true;
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("pointers"), "expanded reasoning missing:\n{screen}");
}

#[test]
fn approval_modal_renders_over_transcript() {
    let mut app = app_with(vec![
        ready(),
        AgentEvent::ApprovalRequested {
            id: ApprovalId(1),
            call: ToolCall {
                id: "c9".into(),
                name: "bash".into(),
                arguments: serde_json::json!({"cmd": "cargo test"}),
            },
            effect: ToolEffect::Execute,
            reason: "execute command".into(),
        },
    ]);
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("approval required"), "modal title missing:\n{screen}");
    assert!(screen.contains("bash"), "tool name missing:\n{screen}");
    assert!(screen.contains("[execute]"), "effect badge missing:\n{screen}");
    assert!(screen.contains("[y] approve"), "key hints missing:\n{screen}");

    // 'm' switches the modal footer to the inline deny-message input.
    app.deny_input = Some("try a dry run".into());
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("deny message"), "deny input missing:\n{screen}");
    assert!(screen.contains("try a dry run"), "deny text missing:\n{screen}");
}

#[test]
fn question_modal_numbers_options() {
    let mut app = app_with(vec![
        ready(),
        AgentEvent::Question {
            id: ApprovalId(2),
            prompt: "Execute this plan?".into(),
            options: vec!["yes".into(), "revise".into()],
        },
    ]);
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("Execute this plan?"), "prompt missing:\n{screen}");
    assert!(screen.contains("1. yes"), "option 1 missing:\n{screen}");
    assert!(screen.contains("2. revise"), "option 2 missing:\n{screen}");
}

#[test]
fn status_bar_marks_estimated_usage_and_spinner() {
    let turn = TurnId(1);
    let mut app = app_with(vec![
        ready(),
        AgentEvent::TurnStarted { turn },
        AgentEvent::Usage {
            turn,
            usage: TokenUsage { prompt_tokens: 120, completion_tokens: 30 },
            estimated: true,
        },
    ]);
    app.tick = 0; // deterministic spinner frame
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("↑120t ↓30t~"), "estimated tilde missing:\n{screen}");
    assert!(screen.contains("⠋"), "spinner missing while turn active:\n{screen}");

    app.handle_event(SessionEvent {
        seq: app.snapshot.seq + 1,
        event: AgentEvent::TurnFinished {
            turn,
            reason: mini_core::protocol::TurnEndReason::Completed,
        },
    });
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("idle"), "idle state missing after turn:\n{screen}");
}

#[test]
fn plan_subagent_notice_and_error_cells_render() {
    let mut app = app_with(vec![
        ready(),
        AgentEvent::PlanProduced { plan_markdown: "1. read\n2. edit".into() },
        AgentEvent::SubagentStarted {
            agent: mini_core::protocol::AgentId("sub-1".into()),
            task: "summarize tests".into(),
            depth: 1,
        },
        AgentEvent::Notice { text: "mode changed".into() },
        AgentEvent::Error { message: "connection refused".into(), recoverable: true },
    ]);
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("┌─ plan"), "plan box missing:\n{screen}");
    assert!(screen.contains("│ 1. read"), "plan body missing:\n{screen}");
    assert!(screen.contains("↳ sub-1: summarize tests — running…"), "subagent line:\n{screen}");
    assert!(screen.contains("• mode changed"), "notice missing:\n{screen}");
    assert!(screen.contains("✖ connection refused"), "error missing:\n{screen}");

    app.handle_event(SessionEvent {
        seq: app.snapshot.seq + 1,
        event: AgentEvent::SubagentFinished {
            agent: mini_core::protocol::AgentId("sub-1".into()),
            result_preview: "12 tests pass".into(),
        },
    });
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("↳ sub-1: summarize tests — 12 tests pass"), "{screen}");
}

#[test]
fn scrollback_sticks_to_bottom_then_scrolls_up() {
    let mut events = vec![ready()];
    let turn = TurnId(1);
    for i in 0..40 {
        events.push(AgentEvent::UserMessage { turn, text: format!("message {i}") });
    }
    let mut app = app_with(events);

    // Stuck to bottom by default: latest message visible, first not.
    let screen = render(&mut app, 80, 12);
    assert!(screen.contains("message 39"), "latest missing at bottom:\n{screen}");
    assert!(!screen.contains("message 0\n"), "oldest should be scrolled out");

    // Scroll all the way up (clamped to content).
    app.scroll_up = usize::MAX / 2;
    let screen = render(&mut app, 80, 12);
    assert!(screen.contains("message 0"), "oldest missing after scroll up:\n{screen}");
    assert!(!screen.contains("message 39"), "latest should be off-screen");

    // Page back down to the bottom.
    while app.scroll_up > 0 {
        app.scroll_page_down();
    }
    let screen = render(&mut app, 80, 12);
    assert!(screen.contains("message 39"));
}

#[test]
fn long_lines_wrap_instead_of_truncating() {
    let turn = TurnId(1);
    let long = format!("start {} end-marker", "x".repeat(120));
    let mut app = app_with(vec![
        ready(),
        AgentEvent::AssistantDelta { turn, text: long },
        AgentEvent::AssistantMessage {
            turn,
            text: format!("start {} end-marker", "x".repeat(120)),
        },
    ]);
    let screen = render(&mut app, 60, 24);
    assert!(screen.contains("end-marker"), "wrapped tail missing:\n{screen}");
}

#[test]
fn input_editor_text_is_rendered() {
    let mut app = app_with(vec![ready()]);
    app.editor.set_text("draft message");
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("draft message"), "editor content missing:\n{screen}");
}

#[test]
fn slash_prefix_shows_command_hint_row() {
    let mut app = app_with(vec![ready()]);
    app.editor.set_text("/c");
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("/compact"), "hint row missing:\n{screen}");
    assert!(
        screen.contains("summarize older context"),
        "hint description missing:\n{screen}"
    );
    // A path is not a command: no hint.
    app.editor.set_text("/usr/bin/ls");
    let screen = render(&mut app, 80, 24);
    assert!(!screen.contains("summarize older context"), "hint should hide:\n{screen}");
}

#[test]
fn flash_renders_above_input_bar() {
    let mut app = app_with(vec![ready()]);
    app.flash = Some("unknown command '/typo' — try /help".into());
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("unknown command '/typo'"), "flash missing:\n{screen}");
}

#[test]
fn session_cleared_empties_rendered_transcript() {
    let turn = TurnId(1);
    let mut app = app_with(vec![
        ready(),
        AgentEvent::TurnStarted { turn },
        AgentEvent::UserMessage { turn, text: "old talk".into() },
        AgentEvent::AssistantMessage { turn, text: "old reply".into() },
        AgentEvent::TurnFinished { turn, reason: mini_core::protocol::TurnEndReason::Completed },
        AgentEvent::SessionCleared,
    ]);
    let screen = render(&mut app, 80, 24);
    assert!(!screen.contains("old talk"), "cleared text still rendered:\n{screen}");
    assert!(screen.contains("session cleared"), "notice missing:\n{screen}");
}

#[test]
fn resume_picker_modal_renders_sessions_with_selection() {
    let mut app = app_with(vec![ready()]);
    let meta = |id: &str, preview: &str| mini_core::SessionMeta {
        id: id.to_string(),
        created_unix: 1_780_963_200, // 2026-06-09 00:00 UTC
        updated_unix: 1_780_963_200,
        cwd: "/work".into(),
        model: "qwen2.5-coder".into(),
        mode: "build".into(),
        preview: preview.to_string(),
        message_count: 2,
        usage_total: TokenUsage::default(),
    };
    app.picker = Some(mini_tui::app::SessionPicker {
        sessions: vec![
            meta("20260609-090000-aaaa", "fix the login bug"),
            meta("20260608-100000-bbbb", "refactor the parser"),
        ],
        selected: 1,
    });
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("resume session"), "picker title missing:\n{screen}");
    assert!(screen.contains("2026-06-09 00:00"), "timestamp missing:\n{screen}");
    assert!(screen.contains("fix the login bug"), "preview missing:\n{screen}");
    assert!(screen.contains("refactor the parser"), "second row missing:\n{screen}");
    assert!(screen.contains("20260609-090000-aaaa"), "id missing:\n{screen}");
    assert!(screen.contains("enter resume"), "footer missing:\n{screen}");
}

#[test]
fn session_resumed_replaces_rendered_transcript() {
    let mut app = app_with(vec![
        ready(),
        AgentEvent::Notice { text: "before resume".into() },
        AgentEvent::SessionResumed {
            id: "20260609-090000-aaaa".into(),
            transcript: vec![mini_core::TranscriptCell::User { text: "restored talk".into() }],
            usage_total: TokenUsage::default(),
        },
    ]);
    let screen = render(&mut app, 80, 24);
    assert!(!screen.contains("before resume"), "old transcript still rendered:\n{screen}");
    assert!(screen.contains("restored talk"), "restored cell missing:\n{screen}");
    assert!(screen.contains("session 20260609-090000-aaaa resumed"), "notice missing:\n{screen}");
}
