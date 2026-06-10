//! Session plumbing: the event sink (seq stamping + snapshot folding), the
//! shared interaction state, the router task, and the public `AgentHandle`.
//!
//! Concurrency model — two tasks, one shared map:
//! - the ROUTER owns the command receiver and stays responsive mid-turn
//!   (approvals/answers resolve oneshots; `Cancel` fires the turn token;
//!   user messages forward to the runner and queue until the turn ends);
//! - the RUNNER (agent/run.rs) executes turns.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::protocol::{
    AgentCommand, AgentEvent, AgentId, ApprovalDecision, SessionEvent, SessionSnapshot,
    TurnEndReason,
};
use crate::types::TokenUsage;

/// Capacity of the event broadcast ring. Consumers that fall behind get
/// `RecvError::Lagged` and recover via `snapshot()`.
pub const EVENT_CAPACITY: usize = 2048;
pub const COMMAND_CAPACITY: usize = 64;

/// A resolved-by-the-human reply slot.
pub(crate) enum PendingReply {
    Approval(oneshot::Sender<ApprovalDecision>),
    Answer(oneshot::Sender<String>),
}

/// State shared between router, runner, sinks and handles.
pub(crate) struct Shared {
    /// The snapshot is THE event-fold state; `EventSink::emit` stamps `seq`
    /// and folds under this lock, so snapshot+events can never diverge.
    pub snap: Mutex<SessionSnapshot>,
    pub pending: Mutex<HashMap<u64, PendingReply>>,
    next_interaction: AtomicU64,
    /// Cancellation token of the currently running turn (if any).
    pub turn_cancel: Mutex<Option<CancellationToken>>,
}

impl Shared {
    pub fn new() -> Self {
        Self {
            snap: Mutex::new(SessionSnapshot::default()),
            pending: Mutex::new(HashMap::new()),
            next_interaction: AtomicU64::new(1),
            turn_cancel: Mutex::new(None),
        }
    }

    pub fn next_interaction_id(&self) -> u64 {
        self.next_interaction.fetch_add(1, Ordering::Relaxed)
    }

    /// Resolve a pending interaction. Returns the reply slot if it existed.
    pub fn take_pending(&self, id: u64) -> Option<PendingReply> {
        self.pending.lock().expect("pending lock").remove(&id)
    }

    pub fn cancel_turn(&self) {
        if let Some(token) = self.turn_cancel.lock().expect("turn_cancel lock").as_ref() {
            token.cancel();
        }
    }
}

/// Where events go. Cloneable; subagent sinks wrap events via [`nested`].
///
/// `emit` stamps a session-monotonic `seq` and folds the event into the
/// snapshot under one lock — the broadcast and the snapshot can never
/// disagree.
///
/// [`nested`]: EventSink::nested
#[derive(Clone)]
pub struct EventSink {
    shared: Arc<Shared>,
    tx: broadcast::Sender<SessionEvent>,
    /// Agent ids to wrap emitted events in, outermost first.
    wrap: Vec<AgentId>,
}

impl EventSink {
    pub(crate) fn new(shared: Arc<Shared>, tx: broadcast::Sender<SessionEvent>) -> Self {
        Self { shared, tx, wrap: Vec::new() }
    }

    pub fn emit(&self, event: AgentEvent) {
        let mut ev = event;
        for agent in self.wrap.iter().rev() {
            ev = AgentEvent::SubagentEvent { agent: agent.clone(), event: Box::new(ev) };
        }
        let seq = {
            let mut snap = self.shared.snap.lock().expect("snap lock");
            let seq = snap.seq + 1;
            snap.apply(seq, &ev);
            seq
        };
        // No receivers is fine (headless runs before anyone subscribes).
        let _ = self.tx.send(SessionEvent { seq, event: ev });
    }

    /// A sink whose events are wrapped as `SubagentEvent { agent, .. }`.
    /// Nesting composes: a nested-nested sink double-wraps.
    pub fn nested(&self, agent: AgentId) -> EventSink {
        let mut wrap = self.wrap.clone();
        wrap.push(agent);
        EventSink { shared: self.shared.clone(), tx: self.tx.clone(), wrap }
    }

    pub fn current_seq(&self) -> u64 {
        self.shared.snap.lock().expect("snap lock").seq
    }
}

/// Messages the router forwards to the runner.
#[derive(Debug)]
pub(crate) enum RunnerMsg {
    User(String),
    SetMode(String),
    NewSession,
    Compact,
    ResumeSession(String),
    Shutdown,
}

/// The router task: keeps the session responsive while a turn runs.
pub(crate) async fn router_task(
    mut commands: mpsc::Receiver<AgentCommand>,
    shared: Arc<Shared>,
    sink: EventSink,
    runner_tx: mpsc::UnboundedSender<RunnerMsg>,
    session_cancel: CancellationToken,
) {
    loop {
        let cmd = tokio::select! {
            biased;
            _ = session_cancel.cancelled() => break,
            cmd = commands.recv() => cmd,
        };
        let Some(cmd) = cmd else {
            // All handles dropped: drain into shutdown.
            let _ = runner_tx.send(RunnerMsg::Shutdown);
            break;
        };
        match cmd {
            AgentCommand::UserMessage { text } => {
                if runner_tx.send(RunnerMsg::User(text)).is_err() {
                    sink.emit(AgentEvent::Error {
                        message: "agent loop is no longer running".to_string(),
                        recoverable: false,
                    });
                    break;
                }
            }
            AgentCommand::Approve { id, decision } => match shared.take_pending(id.0) {
                Some(PendingReply::Approval(tx)) => {
                    sink.emit(AgentEvent::ApprovalResolved { id, decision: decision.clone() });
                    let _ = tx.send(decision);
                }
                Some(other) => {
                    // Put it back; wrong command type for this id.
                    shared.pending.lock().expect("pending lock").insert(id.0, other);
                    sink.emit(AgentEvent::Notice {
                        text: format!("interaction {} expects an answer, not an approval", id.0),
                    });
                }
                None => sink.emit(AgentEvent::Notice {
                    text: format!("no pending approval with id {}", id.0),
                }),
            },
            AgentCommand::Answer { id, text } => match shared.take_pending(id.0) {
                Some(PendingReply::Answer(tx)) => {
                    sink.emit(AgentEvent::Answered { id, text: text.clone() });
                    let _ = tx.send(text);
                }
                Some(other) => {
                    shared.pending.lock().expect("pending lock").insert(id.0, other);
                    sink.emit(AgentEvent::Notice {
                        text: format!("interaction {} expects an approval, not an answer", id.0),
                    });
                }
                None => sink.emit(AgentEvent::Notice {
                    text: format!("no pending question with id {}", id.0),
                }),
            },
            AgentCommand::Cancel => shared.cancel_turn(),
            AgentCommand::SetMode { mode } => {
                if runner_tx.send(RunnerMsg::SetMode(mode)).is_err() {
                    break;
                }
            }
            AgentCommand::NewSession => {
                if runner_tx.send(RunnerMsg::NewSession).is_err() {
                    break;
                }
            }
            AgentCommand::Compact => {
                if runner_tx.send(RunnerMsg::Compact).is_err() {
                    break;
                }
            }
            AgentCommand::ResumeSession { id } => {
                if runner_tx.send(RunnerMsg::ResumeSession(id)).is_err() {
                    break;
                }
            }
            AgentCommand::Shutdown => {
                shared.cancel_turn();
                let _ = runner_tx.send(RunnerMsg::Shutdown);
                session_cancel.cancel();
                break;
            }
        }
    }
}

/// Outcome of one headless turn (see [`AgentHandle::run_to_completion`]).
#[derive(Debug, Clone)]
pub struct TurnOutcome {
    pub final_text: String,
    pub usage: TokenUsage,
    pub reason: TurnEndReason,
}

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("the agent session has ended")]
    Closed,
}

/// Handle to a running agent session. Cheap to clone; this is the entire
/// surface a frontend needs (events out, commands in, snapshot for resync).
#[derive(Clone)]
pub struct AgentHandle {
    pub commands: mpsc::Sender<AgentCommand>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) events_tx: broadcast::Sender<SessionEvent>,
    pub(crate) tasks: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl AgentHandle {
    pub fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.events_tx.subscribe()
    }

    /// Consistent point-in-time state. After `RecvError::Lagged`, rebuild
    /// from this and resume at `snapshot.seq`.
    pub async fn snapshot(&self) -> SessionSnapshot {
        self.shared.snap.lock().expect("snap lock").clone()
    }

    /// Drive one turn headlessly: send `text`, await `TurnFinished`.
    /// Intended for exclusive handles (subagents, `--prompt` mode, evals);
    /// concurrent interactive use would interleave turns.
    pub async fn run_to_completion(
        &self,
        text: String,
        cancel: CancellationToken,
    ) -> Result<TurnOutcome, AgentError> {
        let mut rx = self.subscribe();
        self.commands
            .send(AgentCommand::UserMessage { text })
            .await
            .map_err(|_| AgentError::Closed)?;

        let mut final_text = String::new();
        let mut usage = TokenUsage::default();
        let mut lagged = false;
        let mut cancel_sent = false;
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled(), if !cancel_sent => {
                    cancel_sent = true;
                    if self.commands.send(AgentCommand::Cancel).await.is_err() {
                        return Err(AgentError::Closed);
                    }
                }
                ev = rx.recv() => match ev {
                    Ok(SessionEvent { event, .. }) => match event {
                        AgentEvent::AssistantMessage { text, .. } => final_text = text,
                        AgentEvent::Usage { usage: u, .. } => usage.add(u),
                        AgentEvent::TurnFinished { reason, .. } => {
                            if lagged && final_text.is_empty() {
                                // Recover the final text from the snapshot.
                                let snap = self.snapshot().await;
                                for cell in snap.transcript.iter().rev() {
                                    if let crate::protocol::TranscriptCell::Assistant { text, .. } = cell {
                                        final_text = text.clone();
                                        break;
                                    }
                                }
                            }
                            return Ok(TurnOutcome { final_text, usage, reason });
                        }
                        _ => {}
                    },
                    Err(broadcast::error::RecvError::Lagged(_)) => lagged = true,
                    Err(broadcast::error::RecvError::Closed) => return Err(AgentError::Closed),
                },
            }
        }
    }

    /// Graceful shutdown: stop tasks, then await them.
    pub async fn shutdown(self) -> Result<(), AgentError> {
        let _ = self.commands.send(AgentCommand::Shutdown).await;
        let tasks: Vec<_> = std::mem::take(&mut *self.tasks.lock().expect("tasks lock"));
        for t in tasks {
            let _ = t.await;
        }
        Ok(())
    }
}
