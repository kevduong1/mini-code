//! The frontend contract: serde-only types, no logic except the snapshot
//! reducer. Additive-only — JSON shapes are frozen by snapshot tests.

pub mod command;
pub mod event;
pub mod ids;
pub mod snapshot;

pub use command::{AgentCommand, ApprovalDecision};
pub use event::{AgentEvent, SessionEvent, TurnEndReason};
pub use ids::{AgentId, ApprovalId, TurnId};
pub use snapshot::{PendingInteraction, SessionSnapshot, TranscriptCell};
