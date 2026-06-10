//! ratatui frontend for mini-code.
//!
//! HARD RULE (Cargo-enforced): this crate depends ONLY on mini-core (plus
//! ratatui/crossterm/ratatui-textarea). It renders `SessionEvent`s and sends
//! `AgentCommand`s — never touches Tool, Provider, or anything else. That
//! edge is the permanent proof a future embedding frontend can replace it.
//!
//! How it hangs together:
//! - [`app::AppState`] owns a `SessionSnapshot` and folds live events with
//!   `SessionSnapshot::apply` — the SAME reducer the core uses, so renders
//!   can never drift from `handle.snapshot()`.
//! - [`run`] enables raw mode + the alternate screen (with a panic hook
//!   that restores the terminal FIRST), then `tokio::select!`s over
//!   `handle.subscribe()` and crossterm's `EventStream`, redrawing every
//!   iteration. `RecvError::Lagged` or a seq gap triggers the resync
//!   contract: `handle.snapshot().await` replaces the render state.
//! - [`input::handle_key`] maps keys to `Option<AgentCommand>` (Enter
//!   submits, y/a/n/m drive the approval modal, Esc cancels the turn,
//!   double Ctrl+C quits, Shift+Tab cycles modes, PgUp/PgDn scroll).
//! - [`view`] draws the transcript, input bar, status line, and the
//!   pending-interaction modal from `AppState` alone (no retained widget
//!   state), so everything is testable against a `TestBackend`.

pub mod app;
pub mod input;
pub mod view;

use std::time::Duration;

use crossterm::event::{Event, EventStream, KeyEventKind};
use futures::StreamExt as _;
use mini_core::AgentHandle;
use tokio::sync::broadcast::error::RecvError;

use crate::app::AppState;

#[derive(Debug, Clone, Default)]
pub struct TuiOptions {
    /// Mode names to cycle through with Shift+Tab (from the registry).
    pub modes: Vec<String>,
    /// Session store directory for the /resume picker. None = persistence
    /// off (bare /resume flashes a hint instead).
    pub sessions_dir: Option<std::path::PathBuf>,
}

#[derive(Debug, thiserror::Error)]
pub enum TuiError {
    #[error("terminal error: {0}")]
    Terminal(String),
    #[error("agent session ended unexpectedly")]
    SessionClosed,
}

/// Spinner cadence; also bounds how stale the quit-confirm hint can get.
const TICK: Duration = Duration::from_millis(120);

/// Run the TUI until the user quits. Restores the terminal on all paths
/// (return, error, panic).
pub async fn run(handle: AgentHandle, opts: TuiOptions) -> Result<(), TuiError> {
    // Subscribe BEFORE snapshotting so no event can fall in between; events
    // already covered by the snapshot are dropped by their seq.
    let mut events = handle.subscribe();
    let snapshot = handle.snapshot().await;
    let mut app = AppState::new(snapshot, opts);

    // try_init: raw mode + alternate screen + a panic hook that restores the
    // terminal before the panic message prints. The guard restores on every
    // exit path of this function (including `?`).
    let mut terminal = ratatui::try_init().map_err(|e| TuiError::Terminal(e.to_string()))?;
    let _guard = TerminalGuard;

    let mut keys = EventStream::new();
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        terminal
            .draw(|frame| view::draw(frame, &mut app))
            .map_err(|e| TuiError::Terminal(e.to_string()))?;
        if app.should_quit {
            return Ok(());
        }

        tokio::select! {
            ev = events.recv() => match ev {
                Ok(ev) => app.handle_event(ev),
                Err(RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "event stream lagged; resyncing from snapshot");
                    app.needs_resync = true;
                }
                Err(RecvError::Closed) => return Err(TuiError::SessionClosed),
            },
            term = keys.next() => match term {
                // Ignore key releases (Windows / kitty protocol send them).
                Some(Ok(Event::Key(key))) if key.kind != KeyEventKind::Release => {
                    if let Some(cmd) = input::handle_key(&mut app, key)
                        && handle.commands.send(cmd).await.is_err()
                    {
                        return Err(TuiError::SessionClosed);
                    }
                }
                Some(Ok(_)) => {} // resize redraws on the next loop anyway
                Some(Err(e)) => return Err(TuiError::Terminal(e.to_string())),
                None => return Err(TuiError::Terminal("terminal input closed".to_string())),
            },
            _ = tick.tick() => app.on_tick(),
        }

        // Resync contract: a gap or lag invalidated local state; replace it
        // with a fresh snapshot and resume folding at snapshot.seq + 1.
        if app.needs_resync {
            let snap = handle.snapshot().await;
            tracing::debug!(seq = snap.seq, "resynced from snapshot");
            app.apply_snapshot(snap);
        }
    }
}

/// Restores the terminal when `run` unwinds or returns. `ratatui::restore`
/// is idempotent and logs (rather than panics) on failure.
struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        ratatui::restore();
    }
}
