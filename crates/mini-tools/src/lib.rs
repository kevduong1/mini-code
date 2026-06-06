//! Built-in tools for mini-code. (WP5/WP6)
//!
//! - fs tools: read_file, write_file, edit_file, ls (WP5)
//! - bash with live progress + process-group kill (WP5)
//! - truncate.rs: shared output shaping — head+tail with elision marker,
//!   TAIL-biased for bash (errors live at the end) (WP5)
//! - search/: the fff-search facade (the ONLY module touching fff-search)
//!   + find_files + grep tools, with a walkdir fallback (WP6)
//! - spawn_agent.rs: thin adapter over `Arc<dyn SubagentStrategy>` (WP7
//!   provides strategies; the adapter lands here)
//!
//! `builtin_tools` is the one-stop registration for the CLI and embedders.

pub mod bash;
pub mod edit_file;
pub mod ls;
pub mod read_file;
pub mod search;
pub mod spawn_agent;
pub mod truncate;
pub mod write_file;

use std::sync::Arc;

use mini_core::subagent::{AgentSpawner, SubagentStrategy};
use mini_core::tool::ToolRegistry;

pub use search::SearchIndex;
pub use spawn_agent::SpawnAgentTool;

/// All built-in tools, registration-ready.
///
/// `search`: pass the started [`SearchIndex`] (or `None` to register the
/// walkdir-fallback versions). `subagents`: strategy + spawner, or `None`
/// to omit `spawn_agent` (e.g. inside subagents themselves).
pub fn builtin_tools(
    search: Option<Arc<SearchIndex>>,
    subagents: Option<(Arc<dyn SubagentStrategy>, AgentSpawner)>,
) -> ToolRegistry {
    let mut reg = ToolRegistry::new();
    reg.register(Arc::new(read_file::ReadFileTool));
    reg.register(Arc::new(write_file::WriteFileTool));
    reg.register(Arc::new(edit_file::EditFileTool));
    // After package-manager commands, nudge the search index to rescan
    // (the fff watcher overflows at ~1024 events, e.g. during npm install).
    let bash = match &search {
        Some(idx) => {
            let idx = idx.clone();
            bash::BashTool::with_refresh(Arc::new(move || idx.refresh()))
        }
        None => bash::BashTool::default(),
    };
    reg.register(Arc::new(bash));
    reg.register(Arc::new(ls::LsTool));
    reg.register(Arc::new(search::find_files::FindFilesTool::new(search.clone())));
    reg.register(Arc::new(search::grep::GrepTool::new(search)));
    if let Some((strategy, spawner)) = subagents {
        reg.register(Arc::new(SpawnAgentTool::new(strategy, spawner)));
    }
    reg
}
