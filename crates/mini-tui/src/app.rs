//! TUI application state.
//!
//! `AppState` owns a [`SessionSnapshot`] and folds live [`SessionEvent`]s
//! through `SessionSnapshot::apply` — the SAME reducer the core uses to
//! maintain its own snapshot, so the rendered state can never drift from
//! what `handle.snapshot()` would return. Everything else here is UI-local:
//! scroll position, the input editor, expand/collapse toggles, the
//! quit-confirm timer, and seq-gap detection.
//!
//! Resync contract: an event whose `seq` is not exactly `snapshot.seq + 1`
//! sets `needs_resync`; the event loop then calls `handle.snapshot().await`
//! and hands the result to [`AppState::apply_snapshot`]. Events with
//! `seq <= snapshot.seq` are dropped silently (normal overlap right after a
//! resync, since the TUI subscribes before snapshotting).

use std::time::{Duration, Instant};

use mini_core::protocol::{AgentEvent, SessionEvent, SessionSnapshot};
use mini_core::session_store::SessionMeta;

use crate::TuiOptions;
use crate::input::InputEditor;

/// Second Ctrl+C within this window quits; the first only arms + hints.
pub const QUIT_CONFIRM_WINDOW: Duration = Duration::from_millis(1500);

/// State of the /resume session-picker overlay (UI-local).
pub struct SessionPicker {
    /// Newest first (the store's `list` order), capped by the opener.
    pub sessions: Vec<SessionMeta>,
    pub selected: usize,
}

pub struct AppState {
    /// The render model. Mutated ONLY via `SessionSnapshot::apply` and
    /// [`AppState::apply_snapshot`].
    pub snapshot: SessionSnapshot,
    /// Set on seq gap or broadcast lag; the event loop resolves it.
    pub needs_resync: bool,
    /// Set by the keymap (double Ctrl+C); the event loop exits on it.
    pub should_quit: bool,

    /// Bottom multiline input editor.
    pub editor: InputEditor,
    /// Submitted messages, oldest first (Up/Down recall).
    pub history: Vec<String>,
    pub(crate) history_pos: Option<usize>,
    /// Draft stashed while browsing history, restored on Down past the end.
    pub(crate) history_stash: String,

    /// Lines scrolled up from the bottom of the transcript. 0 = stuck to
    /// bottom (auto-follows new output); clamped to content during render.
    pub scroll_up: usize,
    /// Chat viewport height from the last draw; used as the page stride.
    pub last_view_height: u16,

    /// Ctrl+T: show full reasoning text instead of the one-line summary.
    pub thinking_expanded: bool,
    /// Ctrl+O: show full tool output instead of the last 3 lines.
    pub tools_expanded: bool,

    /// Armed by the first Ctrl+C; expired by `on_tick`.
    pub quit_armed: Option<Instant>,
    /// Sticky: true once any `Usage { estimated: true }` was seen. The
    /// snapshot only carries totals, so this flag is UI-local by contract.
    pub usage_estimated: bool,

    /// Mode names Shift+Tab cycles through (from `TuiOptions`).
    pub modes: Vec<String>,

    /// `Some` while typing a deny message inside the approval modal.
    pub deny_input: Option<String>,
    /// Free-text answer buffer for the question modal.
    pub question_input: String,

    /// One-line local notice (slash command output like /help, never sent
    /// to the agent). Cleared on the next submit or Esc.
    pub flash: Option<String>,

    /// `Some` while the /resume picker overlay is open.
    pub picker: Option<SessionPicker>,
    /// Session store directory (from `TuiOptions`), for the picker.
    pub sessions_dir: Option<std::path::PathBuf>,

    /// Spinner frame counter, advanced by the event-loop tick — never wall
    /// clock, so render tests are deterministic.
    pub tick: u64,
}

impl AppState {
    pub fn new(snapshot: SessionSnapshot, opts: TuiOptions) -> Self {
        Self {
            snapshot,
            needs_resync: false,
            should_quit: false,
            editor: InputEditor::new(),
            history: Vec::new(),
            history_pos: None,
            history_stash: String::new(),
            scroll_up: 0,
            last_view_height: 20,
            thinking_expanded: false,
            tools_expanded: false,
            quit_armed: None,
            usage_estimated: false,
            modes: opts.modes,
            deny_input: None,
            question_input: String::new(),
            flash: None,
            picker: None,
            sessions_dir: opts.sessions_dir,
            tick: 0,
        }
    }

    /// Fold one live event. Gap -> `needs_resync` (event NOT applied);
    /// already-seen seq -> dropped.
    pub fn handle_event(&mut self, ev: SessionEvent) {
        if ev.seq <= self.snapshot.seq {
            return; // already folded into the snapshot we started from
        }
        if ev.seq != self.snapshot.seq + 1 {
            tracing::warn!(
                have = self.snapshot.seq,
                got = ev.seq,
                "seq gap in event stream; requesting resync"
            );
            self.needs_resync = true;
            return;
        }
        if let AgentEvent::Usage { estimated: true, .. } = &ev.event {
            self.usage_estimated = true;
        }
        if let AgentEvent::SessionCleared = &ev.event {
            // The reducer empties the transcript; re-stick the viewport.
            self.scroll_up = 0;
        }
        if let AgentEvent::SessionResumed { .. } = &ev.event {
            // The reducer replaces the transcript; re-stick the viewport and
            // close the picker (the resume may have come from elsewhere).
            self.scroll_up = 0;
            self.picker = None;
        }
        self.snapshot.apply(ev.seq, &ev.event);
        self.after_state_change();
    }

    /// Replace the render model wholesale (lag/gap recovery). UI-local state
    /// (editor, history, toggles) survives.
    pub fn apply_snapshot(&mut self, snapshot: SessionSnapshot) {
        self.snapshot = snapshot;
        self.needs_resync = false;
        self.after_state_change();
    }

    /// Drop stale modal input buffers when the pending interaction is gone
    /// (resolved by us, by another frontend, or by turn end/cancel).
    fn after_state_change(&mut self) {
        if self.snapshot.pending.is_none() {
            self.deny_input = None;
            self.question_input.clear();
        }
    }

    /// Advance the spinner and expire a stale quit-confirm arm.
    pub fn on_tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        if let Some(t) = self.quit_armed
            && t.elapsed() > QUIT_CONFIRM_WINDOW
        {
            self.quit_armed = None;
        }
    }

    pub fn scroll_page_up(&mut self) {
        // scroll_up is clamped to the content height at render time, so
        // over-shooting here is harmless.
        self.scroll_up += self.page_stride();
    }

    pub fn scroll_page_down(&mut self) {
        self.scroll_up = self.scroll_up.saturating_sub(self.page_stride());
    }

    fn page_stride(&self) -> usize {
        (self.last_view_height as usize).saturating_sub(1).max(1)
    }

    /// Next mode for Shift+Tab, or `None` when there is nowhere to go.
    /// The local mode string is NOT updated here — the `ModeChanged` event
    /// is the source of truth.
    pub fn next_mode(&self) -> Option<String> {
        if self.modes.is_empty() {
            return None;
        }
        let next = match self.modes.iter().position(|m| *m == self.snapshot.mode) {
            Some(i) => (i + 1) % self.modes.len(),
            None => 0,
        };
        let mode = self.modes[next].clone();
        if mode == self.snapshot.mode { None } else { Some(mode) }
    }

    /// Up arrow at the editor's first row: recall older history.
    pub fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let next = match self.history_pos {
            None => {
                self.history_stash = self.editor.text();
                self.history.len() - 1
            }
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_pos = Some(next);
        self.editor.set_text(&self.history[next]);
    }

    /// Down arrow at the editor's last row: recall newer history, then the
    /// stashed draft.
    pub fn history_next(&mut self) {
        let Some(i) = self.history_pos else { return };
        if i + 1 < self.history.len() {
            self.history_pos = Some(i + 1);
            self.editor.set_text(&self.history[i + 1]);
        } else {
            self.history_pos = None;
            let stash = std::mem::take(&mut self.history_stash);
            self.editor.set_text(&stash);
        }
    }
}

#[cfg(test)]
mod tests {
    use mini_core::protocol::{
        AgentEvent, ApprovalDecision, ApprovalId, PendingInteraction, SessionEvent,
        SessionSnapshot, TranscriptCell, TurnEndReason, TurnId,
    };
    use mini_core::{TokenUsage, ToolCall, ToolEffect};

    use super::*;

    fn app() -> AppState {
        AppState::new(SessionSnapshot::default(), TuiOptions::default())
    }

    fn sev(seq: u64, event: AgentEvent) -> SessionEvent {
        SessionEvent { seq, event }
    }

    fn call(id: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            name: "read_file".to_string(),
            arguments: serde_json::json!({"path": "src/main.rs"}),
        }
    }

    /// The acceptance script: deltas, tool lifecycle, approval
    /// pending -> resolved, usage, turn end.
    #[test]
    fn folds_scripted_session() {
        let mut app = app();
        let turn = TurnId(1);
        let events = vec![
            sev(1, AgentEvent::SessionReady {
                model: "qwen2.5-coder".into(),
                mode: "build".into(),
                cwd: "/tmp".into(),
            }),
            sev(2, AgentEvent::TurnStarted { turn }),
            sev(3, AgentEvent::UserMessage { turn, text: "hi".into() }),
            sev(4, AgentEvent::AssistantDelta { turn, text: "Hel".into() }),
            sev(5, AgentEvent::AssistantDelta { turn, text: "lo".into() }),
            sev(6, AgentEvent::AssistantMessage { turn, text: "Hello.".into() }),
            sev(7, AgentEvent::ToolCallPending {
                turn,
                call: call("c1"),
                effect: ToolEffect::ReadOnly,
                via: "native".into(),
            }),
            sev(8, AgentEvent::ApprovalRequested {
                id: ApprovalId(1),
                call: call("c1"),
                effect: ToolEffect::ReadOnly,
                reason: "mutating outside cwd".into(),
            }),
        ];
        for ev in events {
            app.handle_event(ev);
        }

        assert_eq!(app.snapshot.model, "qwen2.5-coder");
        assert!(app.snapshot.turn_active);
        assert!(matches!(
            app.snapshot.pending,
            Some(PendingInteraction::Approval { id: ApprovalId(1), .. })
        ));
        assert!(
            matches!(&app.snapshot.transcript[..], [
                TranscriptCell::User { text },
                TranscriptCell::Assistant { text: a, done: true },
                TranscriptCell::ToolCall { done: false, .. },
            ] if text == "hi" && a == "Hello.")
        );

        // Resolve the approval, run the tool, finish the turn.
        let rest = vec![
            sev(9, AgentEvent::ApprovalResolved {
                id: ApprovalId(1),
                decision: ApprovalDecision::Approve,
            }),
            sev(10, AgentEvent::ToolCallStarted { call_id: "c1".into() }),
            sev(11, AgentEvent::ToolCallProgress { call_id: "c1".into(), chunk: "1 fn ".into() }),
            sev(12, AgentEvent::ToolCallFinished {
                call_id: "c1".into(),
                output: "1 fn main() {}".into(),
                is_error: false,
                truncated: false,
                duration_ms: 3,
            }),
            sev(13, AgentEvent::Usage {
                turn,
                usage: TokenUsage { prompt_tokens: 10, completion_tokens: 5 },
                estimated: true,
            }),
            sev(14, AgentEvent::TurnFinished { turn, reason: TurnEndReason::Completed }),
        ];
        for ev in rest {
            app.handle_event(ev);
        }

        assert!(app.snapshot.pending.is_none());
        assert!(!app.snapshot.turn_active);
        assert!(app.usage_estimated, "estimated flag must latch from Usage events");
        assert_eq!(app.snapshot.usage_total.total(), 15);
        assert!(matches!(
            app.snapshot.transcript.last(),
            Some(TranscriptCell::ToolCall { done: true, is_error: false, .. })
        ));
        assert_eq!(app.snapshot.seq, 14);
        assert!(!app.needs_resync);
    }

    #[test]
    fn streaming_deltas_accumulate_in_one_cell() {
        let mut app = app();
        let turn = TurnId(1);
        app.handle_event(sev(1, AgentEvent::AssistantDelta { turn, text: "a".into() }));
        app.handle_event(sev(2, AgentEvent::AssistantDelta { turn, text: "b".into() }));
        assert!(matches!(
            &app.snapshot.transcript[..],
            [TranscriptCell::Assistant { text, done: false }] if text == "ab"
        ));
    }

    #[test]
    fn seq_gap_sets_needs_resync_and_skips_event() {
        let mut app = app();
        app.handle_event(sev(1, AgentEvent::Notice { text: "one".into() }));
        assert!(!app.needs_resync);
        // seq 2 lost.
        app.handle_event(sev(3, AgentEvent::Notice { text: "three".into() }));
        assert!(app.needs_resync);
        assert_eq!(app.snapshot.seq, 1, "gapped event must not be folded");
        assert_eq!(app.snapshot.transcript.len(), 1);
    }

    #[test]
    fn stale_events_are_dropped_silently() {
        let mut app = app();
        let mut snap = SessionSnapshot::default();
        snap.apply(5, &AgentEvent::Notice { text: "from snapshot".into() });
        app.apply_snapshot(snap);

        // Overlap from subscribing before snapshotting: not a gap.
        app.handle_event(sev(4, AgentEvent::Notice { text: "old".into() }));
        assert!(!app.needs_resync);
        assert_eq!(app.snapshot.transcript.len(), 1);

        app.handle_event(sev(6, AgentEvent::Notice { text: "new".into() }));
        assert_eq!(app.snapshot.transcript.len(), 2);
    }

    #[test]
    fn resync_replaces_state_and_resumes() {
        let mut app = app();
        app.handle_event(sev(1, AgentEvent::Notice { text: "one".into() }));
        app.handle_event(sev(5, AgentEvent::Notice { text: "five".into() }));
        assert!(app.needs_resync);

        // What the event loop does: fetch a fresh snapshot and replace.
        let mut snap = SessionSnapshot::default();
        for s in 1..=5 {
            snap.apply(s, &AgentEvent::Notice { text: format!("n{s}") });
        }
        app.apply_snapshot(snap);
        assert!(!app.needs_resync);
        assert_eq!(app.snapshot.seq, 5);
        assert_eq!(app.snapshot.transcript.len(), 5);

        // Stream resumes seamlessly at seq 6.
        app.handle_event(sev(6, AgentEvent::Notice { text: "six".into() }));
        assert!(!app.needs_resync);
        assert_eq!(app.snapshot.transcript.len(), 6);
    }

    #[test]
    fn pending_cleared_drops_modal_buffers() {
        let mut app = app();
        app.handle_event(sev(1, AgentEvent::ApprovalRequested {
            id: ApprovalId(1),
            call: call("c1"),
            effect: ToolEffect::Execute,
            reason: "execute".into(),
        }));
        app.deny_input = Some("half-typed".into());
        // Resolved elsewhere (e.g. cancel): buffers must not leak into the
        // next modal.
        app.handle_event(sev(2, AgentEvent::ApprovalResolved {
            id: ApprovalId(1),
            decision: ApprovalDecision::Deny,
        }));
        assert!(app.deny_input.is_none());
    }

    #[test]
    fn session_resumed_closes_picker_and_resets_scroll() {
        let mut app = app();
        app.picker = Some(SessionPicker { sessions: Vec::new(), selected: 0 });
        app.scroll_up = 10;
        app.handle_event(sev(1, AgentEvent::SessionResumed {
            id: "20260609-120000-abcd".into(),
            transcript: vec![TranscriptCell::User { text: "restored".into() }],
            usage_total: TokenUsage::default(),
        }));
        assert!(app.picker.is_none(), "a resume from anywhere closes the picker");
        assert_eq!(app.scroll_up, 0);
        assert!(matches!(
            &app.snapshot.transcript[0],
            TranscriptCell::User { text } if text == "restored"
        ));
    }

    #[test]
    fn next_mode_cycles_and_wraps() {
        let mut app = AppState::new(
            SessionSnapshot::default(),
            TuiOptions { modes: vec!["build".into(), "plan".into()], ..Default::default() },
        );
        app.snapshot.mode = "build".into();
        assert_eq!(app.next_mode().as_deref(), Some("plan"));
        app.snapshot.mode = "plan".into();
        assert_eq!(app.next_mode().as_deref(), Some("build"));
        // Single mode: nothing to cycle to.
        app.modes = vec!["build".into()];
        app.snapshot.mode = "build".into();
        assert_eq!(app.next_mode(), None);
    }

    #[test]
    fn history_navigation_round_trips_draft() {
        let mut app = app();
        app.history = vec!["first".into(), "second".into()];
        app.editor.set_text("draft");

        app.history_prev();
        assert_eq!(app.editor.text(), "second");
        app.history_prev();
        assert_eq!(app.editor.text(), "first");
        app.history_prev(); // clamped at oldest
        assert_eq!(app.editor.text(), "first");

        app.history_next();
        assert_eq!(app.editor.text(), "second");
        app.history_next(); // past newest -> restore draft
        assert_eq!(app.editor.text(), "draft");
        assert_eq!(app.history_pos, None);
    }
}
