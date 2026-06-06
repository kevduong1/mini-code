//! Built-in permission policies.

mod allowlist;
mod ask_mutations;
mod auto;

pub use allowlist::AllowlistPolicy;
pub use ask_mutations::AskForMutations;
pub use auto::AutoApprove;
