//! ratatui frontend for mini-code. (WP8)
//!
//! HARD RULE (Cargo-enforced): this crate depends ONLY on mini-core. It
//! renders `SessionEvent`s and sends `AgentCommand`s — never touches Tool,
//! Provider, or anything else. That edge is the permanent proof a future
//! embedding frontend can replace it.
//!
//! Contract (docs/ARCHITECTURE.md §9):
//! - `run(handle, opts)`: alternate screen + raw mode (restore on exit AND
//!   panic — a panic hook that disables raw mode before printing);
//!   `tokio::select!` over `handle.subscribe()` and crossterm's
//!   `EventStream`; redraw per iteration.
//! - AppState wraps `SessionSnapshot` and folds events with
//!   `SessionSnapshot::apply` — the SAME reducer the core uses. On
//!   `RecvError::Lagged`: `handle.snapshot()` and resume (this exercises
//!   the resync contract from day one).
//! - Views: chat scrollback over `snapshot.transcript` cells (streaming
//!   assistant cell appends in place; dim/collapsible Reasoning cells;
//!   tool cells as `⚒ name(args-preview)` + status icon + output preview,
//!   expandable; Plan cells boxed; nested Subagent cells indented by
//!   depth with live status).
//! - Approval modal when `snapshot.pending` is an Approval: y approve /
//!   a approve-for-session / n deny / m deny-with-message (opens input);
//!   Question pending renders options as a selectable list, or free text.
//! - Input: multiline editor at the bottom (Enter submits, Shift+Enter or
//!   Alt+Enter newline), PgUp/PgDn scrollback, Esc cancels the running
//!   turn, Ctrl+C twice quits, Shift+Tab cycles modes via `SetMode`.
//! - Status bar: model · mode · tokens ↑in ↓out (~ when estimated) ·
//!   spinner while turn_active.

use mini_core::AgentHandle;

#[derive(Debug, Clone, Default)]
pub struct TuiOptions {
    /// Mode names to cycle through with Shift+Tab (from the registry).
    pub modes: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum TuiError {
    #[error("terminal error: {0}")]
    Terminal(String),
    #[error("agent session ended unexpectedly")]
    SessionClosed,
}

/// Run the TUI until the user quits. Restores the terminal on all paths.
pub async fn run(handle: AgentHandle, opts: TuiOptions) -> Result<(), TuiError> {
    let _ = (handle, opts);
    unimplemented!("WP8: TUI")
}
