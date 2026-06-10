//! Input editor and keymap: terminal key events -> `Option<AgentCommand>`.
//!
//! [`handle_key`] is the single entry point. Precedence, highest first:
//! 1. Ctrl+C — arm quit / confirm quit (always wins, even over modals)
//! 2. PgUp/PgDn — transcript scrollback
//! 3. Ctrl+T / Ctrl+O — expand thinking / tool output
//! 4. the /resume session picker (Up/Down/Enter/Esc, other keys swallowed)
//! 5. a pending modal (approval keys y/a/n/m, question digits/free text)
//! 6. Shift+Tab — cycle modes via `SetMode`
//! 7. Esc — cancel the running turn; idle with no modal: clear the input
//! 8. Enter — submit (Alt+Enter / Shift+Enter insert a newline); slash
//!    commands (`/new`, `/compact`, `/resume`, `/help`, `/quit`) parse via
//!    `mini_core::slash` instead of becoming user messages
//! 9. Up/Down at the buffer edge — input history
//! 10. everything else — the multiline editor (ratatui-textarea)
//!
//! UI-only keys mutate `AppState` and return `None`; protocol actions return
//! the `AgentCommand` for the event loop to send.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use mini_core::protocol::{AgentCommand, ApprovalDecision, ApprovalId, PendingInteraction};
use mini_core::slash;
use ratatui::style::Style;
use ratatui_textarea::{CursorMove, TextArea};

use crate::app::{AppState, QUIT_CONFIRM_WINDOW, SessionPicker};

/// Sessions shown in the /resume picker (newest first).
const PICKER_MAX: usize = 20;

/// Thin wrapper over `ratatui_textarea::TextArea` so the rest of the crate
/// deals in plain strings and the editor dependency stays in one place.
pub struct InputEditor {
    ta: TextArea<'static>,
}

impl InputEditor {
    pub fn new() -> Self {
        Self { ta: Self::styled(Vec::new()) }
    }

    fn styled(lines: Vec<String>) -> TextArea<'static> {
        let mut ta = TextArea::new(lines);
        // Default underlines the cursor line; noise in a one-shot prompt bar.
        ta.set_cursor_line_style(Style::default());
        ta.set_placeholder_text("message (enter sends · alt+enter newline)");
        ta
    }

    pub fn text(&self) -> String {
        self.ta.lines().join("\n")
    }

    pub fn is_empty(&self) -> bool {
        self.ta.lines().iter().all(|l| l.is_empty())
    }

    /// Replace the buffer (history recall), cursor at the end.
    pub fn set_text(&mut self, text: &str) {
        let mut ta = Self::styled(text.split('\n').map(str::to_string).collect());
        ta.move_cursor(CursorMove::Bottom);
        ta.move_cursor(CursorMove::End);
        self.ta = ta;
    }

    pub fn clear(&mut self) {
        self.ta = Self::styled(Vec::new());
    }

    pub fn insert_newline(&mut self) {
        self.ta.insert_newline();
    }

    /// Forward a key to the editor (insert, move, delete, ...).
    pub fn key(&mut self, key: KeyEvent) {
        self.ta.input(key);
    }

    pub fn cursor_row(&self) -> usize {
        self.ta.cursor().0
    }

    pub fn line_count(&self) -> usize {
        self.ta.lines().len()
    }

    /// The renderable widget (`&TextArea` implements `Widget`).
    pub fn widget(&self) -> &TextArea<'static> {
        &self.ta
    }
}

impl Default for InputEditor {
    fn default() -> Self {
        Self::new()
    }
}

/// Apply one key event; returns the command to send to the agent, if any.
pub fn handle_key(app: &mut AppState, key: KeyEvent) -> Option<AgentCommand> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

    // Quit confirm: first Ctrl+C arms (status bar hints), second within the
    // window quits. Never sent to the agent — Esc is "cancel turn".
    if ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
        match app.quit_armed {
            Some(t) if t.elapsed() <= QUIT_CONFIRM_WINDOW => app.should_quit = true,
            _ => app.quit_armed = Some(std::time::Instant::now()),
        }
        return None;
    }

    match key.code {
        KeyCode::PageUp => {
            app.scroll_page_up();
            return None;
        }
        KeyCode::PageDown => {
            app.scroll_page_down();
            return None;
        }
        _ => {}
    }

    // Bare letters belong to the editor, so the expand toggles take Ctrl.
    if ctrl {
        match key.code {
            KeyCode::Char('t') | KeyCode::Char('T') => {
                app.thinking_expanded = !app.thinking_expanded;
                return None;
            }
            KeyCode::Char('o') | KeyCode::Char('O') => {
                app.tools_expanded = !app.tools_expanded;
                return None;
            }
            _ => {}
        }
    }

    // The /resume picker owns the keyboard while open (it is purely local,
    // so it outranks the pending modal — Esc just closes it).
    if app.picker.is_some() {
        return picker_key(app, key);
    }

    // A pending interaction owns the keyboard until resolved.
    if let Some(pending) = app.snapshot.pending.clone() {
        return modal_key(app, &pending, key);
    }

    if key.code == KeyCode::BackTab {
        return app.next_mode().map(|mode| AgentCommand::SetMode { mode });
    }

    if key.code == KeyCode::Esc {
        if app.snapshot.turn_active {
            return Some(AgentCommand::Cancel);
        }
        app.editor.clear();
        app.flash = None;
        return None;
    }

    if key.code == KeyCode::Enter {
        if key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) {
            app.editor.insert_newline();
            return None;
        }
        let text = app.editor.text().trim().to_string();
        if text.is_empty() {
            return None;
        }
        app.history.push(text.clone());
        app.history_pos = None;
        app.history_stash.clear();
        app.editor.clear();
        app.scroll_up = 0; // submitting re-sticks the view to the bottom
        app.flash = None;
        // Slash commands (mini_core::slash) — shared parsing, so any
        // frontend behaves identically. The core stays authoritative for
        // agent-side validity (e.g. /new mid-turn gets a corrective Notice).
        return match slash::parse(&text) {
            slash::SlashOutcome::Text => Some(AgentCommand::UserMessage { text }),
            slash::SlashOutcome::Command(cmd) => Some(cmd),
            slash::SlashOutcome::Local(msg) => {
                app.flash = Some(msg);
                None
            }
            slash::SlashOutcome::PickSession => {
                open_picker(app);
                None
            }
            slash::SlashOutcome::Quit => {
                app.should_quit = true;
                None
            }
        };
    }

    // Up/Down at the buffer edge recall history; inside a multiline buffer
    // they move the cursor as usual.
    match key.code {
        KeyCode::Up if app.editor.cursor_row() == 0 => {
            app.history_prev();
            return None;
        }
        KeyCode::Down if app.editor.cursor_row() + 1 >= app.editor.line_count() => {
            app.history_next();
            return None;
        }
        _ => {}
    }

    app.editor.key(key);
    None
}

/// Bare /resume: load the session list and open the picker overlay (or
/// flash why there is nothing to pick).
fn open_picker(app: &mut AppState) {
    let Some(dir) = app.sessions_dir.clone() else {
        app.flash = Some("session persistence is disabled".to_string());
        return;
    };
    let mut sessions = mini_core::session_store::list(&dir);
    if sessions.is_empty() {
        app.flash = Some("no saved sessions for this project".to_string());
        return;
    }
    sessions.truncate(PICKER_MAX);
    app.picker = Some(SessionPicker { sessions, selected: 0 });
}

/// Keys while the /resume picker is open. Everything not bound is swallowed
/// so typing can't leak into the editor underneath.
fn picker_key(app: &mut AppState, key: KeyEvent) -> Option<AgentCommand> {
    let picker = app.picker.as_mut().expect("caller checked picker.is_some()");
    match key.code {
        KeyCode::Up => {
            picker.selected = picker.selected.saturating_sub(1);
            None
        }
        KeyCode::Down => {
            picker.selected = (picker.selected + 1).min(picker.sessions.len() - 1);
            None
        }
        KeyCode::Enter => {
            let id = picker.sessions[picker.selected].id.clone();
            app.picker = None;
            Some(AgentCommand::ResumeSession { id })
        }
        KeyCode::Esc => {
            app.picker = None;
            None
        }
        _ => None,
    }
}

/// Keys while an approval or question modal is showing.
fn modal_key(
    app: &mut AppState,
    pending: &PendingInteraction,
    key: KeyEvent,
) -> Option<AgentCommand> {
    match pending {
        PendingInteraction::Approval { id, .. } => approval_key(app, *id, key),
        PendingInteraction::Question { id, options, .. } => question_key(app, *id, options, key),
    }
}

fn approval_key(app: &mut AppState, id: ApprovalId, key: KeyEvent) -> Option<AgentCommand> {
    // Inline deny-message input ('m' opened it).
    if let Some(buf) = app.deny_input.as_mut() {
        match key.code {
            KeyCode::Esc => app.deny_input = None, // back to the y/a/n/m keys
            KeyCode::Enter => {
                let msg = buf.trim().to_string();
                app.deny_input = None;
                // Empty message degrades to a plain deny.
                let decision = if msg.is_empty() {
                    ApprovalDecision::Deny
                } else {
                    ApprovalDecision::DenyWithMessage(msg)
                };
                return Some(AgentCommand::Approve { id, decision });
            }
            KeyCode::Backspace => {
                buf.pop();
            }
            KeyCode::Char(c) => buf.push(c),
            _ => {}
        }
        return None;
    }

    match key.code {
        KeyCode::Char('y') | KeyCode::Char('Y') => {
            Some(AgentCommand::Approve { id, decision: ApprovalDecision::Approve })
        }
        KeyCode::Char('a') | KeyCode::Char('A') => {
            Some(AgentCommand::Approve { id, decision: ApprovalDecision::ApproveSession })
        }
        KeyCode::Char('n') | KeyCode::Char('N') => {
            Some(AgentCommand::Approve { id, decision: ApprovalDecision::Deny })
        }
        KeyCode::Char('m') | KeyCode::Char('M') => {
            app.deny_input = Some(String::new());
            None
        }
        // The modal belongs to the running turn; Esc cancels the turn (the
        // core resolves the dangling approval and backfills the transcript).
        KeyCode::Esc => Some(AgentCommand::Cancel),
        _ => None,
    }
}

fn question_key(
    app: &mut AppState,
    id: ApprovalId,
    options: &[String],
    key: KeyEvent,
) -> Option<AgentCommand> {
    match key.code {
        // Digits pick an option, but only while the free-text buffer is
        // empty — otherwise "option 2 looks wrong" couldn't be typed.
        KeyCode::Char(c @ '1'..='9') if app.question_input.is_empty() => {
            let i = c as usize - '1' as usize;
            match options.get(i) {
                Some(opt) => Some(AgentCommand::Answer { id, text: opt.clone() }),
                None => {
                    app.question_input.push(c);
                    None
                }
            }
        }
        KeyCode::Enter => {
            let text = app.question_input.trim().to_string();
            if text.is_empty() {
                return None;
            }
            app.question_input.clear();
            Some(AgentCommand::Answer { id, text })
        }
        KeyCode::Backspace => {
            app.question_input.pop();
            None
        }
        KeyCode::Char(c) => {
            app.question_input.push(c);
            None
        }
        KeyCode::Esc => Some(AgentCommand::Cancel),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use mini_core::ToolEffect;
    use mini_core::protocol::SessionSnapshot;
    use mini_core::types::ToolCall;

    use super::*;
    use crate::TuiOptions;

    fn app() -> AppState {
        AppState::new(SessionSnapshot::default(), TuiOptions::default())
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn keym(code: KeyCode, m: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, m)
    }

    fn type_str(app: &mut AppState, s: &str) {
        for c in s.chars() {
            assert!(handle_key(app, key(KeyCode::Char(c))).is_none());
        }
    }

    fn pending_approval(app: &mut AppState) {
        app.snapshot.pending = Some(PendingInteraction::Approval {
            id: ApprovalId(7),
            call: ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                arguments: serde_json::json!({"cmd": "rm -rf /tmp/x"}),
            },
            effect: ToolEffect::Execute,
            reason: "execute command".into(),
        });
    }

    #[test]
    fn enter_submits_trimmed_user_message() {
        let mut app = app();
        type_str(&mut app, "  hi there  ");
        let cmd = handle_key(&mut app, key(KeyCode::Enter));
        assert!(matches!(cmd, Some(AgentCommand::UserMessage { text }) if text == "hi there"));
        assert!(app.editor.is_empty(), "buffer clears after submit");
        assert_eq!(app.history, vec!["hi there".to_string()]);
    }

    #[test]
    fn enter_on_empty_buffer_is_ignored() {
        let mut app = app();
        assert!(handle_key(&mut app, key(KeyCode::Enter)).is_none());
        type_str(&mut app, "   ");
        assert!(handle_key(&mut app, key(KeyCode::Enter)).is_none());
        assert!(app.history.is_empty());
    }

    #[test]
    fn alt_enter_and_shift_enter_insert_newline() {
        let mut app = app();
        type_str(&mut app, "a");
        assert!(handle_key(&mut app, keym(KeyCode::Enter, KeyModifiers::ALT)).is_none());
        type_str(&mut app, "b");
        assert!(handle_key(&mut app, keym(KeyCode::Enter, KeyModifiers::SHIFT)).is_none());
        type_str(&mut app, "c");
        assert_eq!(app.editor.text(), "a\nb\nc");
    }

    #[test]
    fn approval_modal_y_approves() {
        let mut app = app();
        pending_approval(&mut app);
        let cmd = handle_key(&mut app, key(KeyCode::Char('y')));
        assert!(matches!(
            cmd,
            Some(AgentCommand::Approve { id: ApprovalId(7), decision: ApprovalDecision::Approve })
        ));
    }

    #[test]
    fn approval_modal_a_and_n() {
        let mut app = app();
        pending_approval(&mut app);
        assert!(matches!(
            handle_key(&mut app, key(KeyCode::Char('a'))),
            Some(AgentCommand::Approve { decision: ApprovalDecision::ApproveSession, .. })
        ));
        assert!(matches!(
            handle_key(&mut app, key(KeyCode::Char('n'))),
            Some(AgentCommand::Approve { decision: ApprovalDecision::Deny, .. })
        ));
    }

    #[test]
    fn approval_modal_m_collects_deny_message() {
        let mut app = app();
        pending_approval(&mut app);
        assert!(handle_key(&mut app, key(KeyCode::Char('m'))).is_none());
        assert!(app.deny_input.is_some());
        type_str(&mut app, "use a tempdir");
        let cmd = handle_key(&mut app, key(KeyCode::Enter));
        match cmd {
            Some(AgentCommand::Approve {
                id: ApprovalId(7),
                decision: ApprovalDecision::DenyWithMessage(m),
            }) => assert_eq!(m, "use a tempdir"),
            other => panic!("expected DenyWithMessage, got {other:?}"),
        }
        assert!(app.deny_input.is_none());
    }

    #[test]
    fn approval_modal_swallows_typing() {
        let mut app = app();
        pending_approval(&mut app);
        // 'x' is not a modal key: must not leak into the editor.
        assert!(handle_key(&mut app, key(KeyCode::Char('x'))).is_none());
        assert!(app.editor.is_empty());
    }

    #[test]
    fn question_modal_digit_picks_option() {
        let mut app = app();
        app.snapshot.pending = Some(PendingInteraction::Question {
            id: ApprovalId(3),
            prompt: "Execute this plan?".into(),
            options: vec!["yes".into(), "no".into()],
        });
        let cmd = handle_key(&mut app, key(KeyCode::Char('2')));
        assert!(matches!(
            cmd,
            Some(AgentCommand::Answer { id: ApprovalId(3), text }) if text == "no"
        ));
    }

    #[test]
    fn question_modal_free_text_answer() {
        let mut app = app();
        app.snapshot.pending = Some(PendingInteraction::Question {
            id: ApprovalId(3),
            prompt: "Which file?".into(),
            options: vec![],
        });
        type_str(&mut app, "src/lib.rs");
        let cmd = handle_key(&mut app, key(KeyCode::Enter));
        assert!(matches!(
            cmd,
            Some(AgentCommand::Answer { text, .. }) if text == "src/lib.rs"
        ));
    }

    #[test]
    fn slash_new_submits_new_session_command() {
        let mut app = app();
        type_str(&mut app, "/new");
        let cmd = handle_key(&mut app, key(KeyCode::Enter));
        assert_eq!(cmd, Some(AgentCommand::NewSession));
        assert!(app.editor.is_empty());
        assert_eq!(app.history, vec!["/new".to_string()], "commands are recallable");
    }

    #[test]
    fn slash_compact_submits_compact_command() {
        let mut app = app();
        type_str(&mut app, "/compact");
        assert_eq!(handle_key(&mut app, key(KeyCode::Enter)), Some(AgentCommand::Compact));
    }

    #[test]
    fn slash_help_sets_flash_and_sends_nothing() {
        let mut app = app();
        type_str(&mut app, "/help");
        assert!(handle_key(&mut app, key(KeyCode::Enter)).is_none());
        let flash = app.flash.as_deref().expect("flash set");
        assert!(flash.contains("/new"), "{flash}");
        assert!(flash.contains("/compact"), "{flash}");
        // Esc clears the flash.
        assert!(handle_key(&mut app, key(KeyCode::Esc)).is_none());
        assert!(app.flash.is_none());
    }

    #[test]
    fn slash_quit_sets_should_quit() {
        let mut app = app();
        type_str(&mut app, "/quit");
        assert!(handle_key(&mut app, key(KeyCode::Enter)).is_none());
        assert!(app.should_quit);
    }

    #[test]
    fn slash_unknown_is_local_error_not_a_message() {
        let mut app = app();
        type_str(&mut app, "/typo");
        assert!(handle_key(&mut app, key(KeyCode::Enter)).is_none());
        assert!(app.flash.as_deref().unwrap_or("").contains("'/typo'"));
    }

    #[test]
    fn path_like_input_is_a_normal_message() {
        let mut app = app();
        type_str(&mut app, "/usr/bin/ls is missing");
        let cmd = handle_key(&mut app, key(KeyCode::Enter));
        assert!(matches!(
            cmd,
            Some(AgentCommand::UserMessage { text }) if text == "/usr/bin/ls is missing"
        ));
    }

    fn meta(id: &str) -> mini_core::SessionMeta {
        mini_core::SessionMeta {
            id: id.to_string(),
            created_unix: 1,
            updated_unix: 1,
            cwd: "/tmp".into(),
            model: "m".into(),
            mode: "build".into(),
            preview: "hello".into(),
            message_count: 2,
            usage_total: mini_core::TokenUsage::default(),
        }
    }

    #[test]
    fn bare_resume_without_store_flashes() {
        let mut app = app(); // sessions_dir: None
        type_str(&mut app, "/resume");
        assert!(handle_key(&mut app, key(KeyCode::Enter)).is_none());
        assert_eq!(app.flash.as_deref(), Some("session persistence is disabled"));
        assert!(app.picker.is_none());
    }

    #[test]
    fn bare_resume_with_empty_store_flashes() {
        let dir = std::env::temp_dir().join("mini-tui-empty-session-store-test");
        let _ = std::fs::create_dir_all(&dir);
        let mut app = app();
        app.sessions_dir = Some(dir);
        type_str(&mut app, "/resume");
        assert!(handle_key(&mut app, key(KeyCode::Enter)).is_none());
        assert_eq!(app.flash.as_deref(), Some("no saved sessions for this project"));
        assert!(app.picker.is_none());
    }

    #[test]
    fn resume_with_id_sends_resume_command() {
        let mut app = app();
        type_str(&mut app, "/resume 20260609-1200");
        let cmd = handle_key(&mut app, key(KeyCode::Enter));
        assert!(matches!(
            cmd,
            Some(AgentCommand::ResumeSession { id }) if id == "20260609-1200"
        ));
    }

    #[test]
    fn picker_keys_navigate_select_and_close() {
        let mut app = app();
        app.picker = Some(SessionPicker {
            sessions: vec![meta("id-aaa"), meta("id-bbb")],
            selected: 0,
        });

        // Up clamps at the top; Down clamps at the bottom.
        assert!(handle_key(&mut app, key(KeyCode::Up)).is_none());
        assert_eq!(app.picker.as_ref().unwrap().selected, 0);
        assert!(handle_key(&mut app, key(KeyCode::Down)).is_none());
        assert!(handle_key(&mut app, key(KeyCode::Down)).is_none());
        assert_eq!(app.picker.as_ref().unwrap().selected, 1);

        // Typing is swallowed, never leaks into the editor.
        assert!(handle_key(&mut app, key(KeyCode::Char('x'))).is_none());
        assert!(app.editor.is_empty());

        // Enter resumes the selected session and closes the picker.
        let cmd = handle_key(&mut app, key(KeyCode::Enter));
        assert!(matches!(cmd, Some(AgentCommand::ResumeSession { id }) if id == "id-bbb"));
        assert!(app.picker.is_none());
    }

    #[test]
    fn picker_esc_closes_without_sending() {
        let mut app = app();
        app.snapshot.turn_active = true; // Esc must NOT cancel the turn here
        app.picker = Some(SessionPicker { sessions: vec![meta("id-aaa")], selected: 0 });
        assert!(handle_key(&mut app, key(KeyCode::Esc)).is_none());
        assert!(app.picker.is_none());
    }

    #[test]
    fn double_ctrl_c_quits() {
        let mut app = app();
        let ctrl_c = keym(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(handle_key(&mut app, ctrl_c).is_none());
        assert!(!app.should_quit);
        assert!(app.quit_armed.is_some(), "first ctrl+c arms the quit confirm");
        assert!(handle_key(&mut app, ctrl_c).is_none());
        assert!(app.should_quit, "second ctrl+c inside the window quits");
    }

    #[test]
    fn esc_cancels_running_turn() {
        let mut app = app();
        app.snapshot.turn_active = true;
        assert!(matches!(handle_key(&mut app, key(KeyCode::Esc)), Some(AgentCommand::Cancel)));
    }

    #[test]
    fn esc_clears_input_when_idle() {
        let mut app = app();
        type_str(&mut app, "oops");
        assert!(handle_key(&mut app, key(KeyCode::Esc)).is_none());
        assert!(app.editor.is_empty());
    }

    #[test]
    fn shift_tab_cycles_mode() {
        let mut app = AppState::new(
            SessionSnapshot::default(),
            TuiOptions { modes: vec!["build".into(), "plan".into()], ..Default::default() },
        );
        app.snapshot.mode = "build".into();
        let cmd = handle_key(&mut app, key(KeyCode::BackTab));
        assert!(matches!(cmd, Some(AgentCommand::SetMode { mode }) if mode == "plan"));
    }

    #[test]
    fn up_down_navigate_history() {
        let mut app = app();
        app.history = vec!["one".into(), "two".into()];
        assert!(handle_key(&mut app, key(KeyCode::Up)).is_none());
        assert_eq!(app.editor.text(), "two");
        assert!(handle_key(&mut app, key(KeyCode::Up)).is_none());
        assert_eq!(app.editor.text(), "one");
        assert!(handle_key(&mut app, key(KeyCode::Down)).is_none());
        assert_eq!(app.editor.text(), "two");
        assert!(handle_key(&mut app, key(KeyCode::Down)).is_none());
        assert_eq!(app.editor.text(), "", "past newest restores the (empty) draft");
    }

    #[test]
    fn page_keys_scroll() {
        let mut app = app();
        app.last_view_height = 11;
        assert!(handle_key(&mut app, key(KeyCode::PageUp)).is_none());
        assert_eq!(app.scroll_up, 10);
        assert!(handle_key(&mut app, key(KeyCode::PageDown)).is_none());
        assert_eq!(app.scroll_up, 0);
    }

    #[test]
    fn ctrl_t_and_ctrl_o_toggle_expansion() {
        let mut app = app();
        assert!(handle_key(&mut app, keym(KeyCode::Char('t'), KeyModifiers::CONTROL)).is_none());
        assert!(app.thinking_expanded);
        assert!(handle_key(&mut app, keym(KeyCode::Char('o'), KeyModifiers::CONTROL)).is_none());
        assert!(app.tools_expanded);
    }
}
