//! The fff-search facade — the ONLY module in the workspace that touches
//! fff-search (pre-1.0, fast churn: keep the blast radius here). (WP6)
//!
//! See docs/ARCHITECTURE.md §6a for the exact verified API usage and
//! docs/research/fff-search.md for ground truth. Key rules:
//! - `FilePicker::new_with_shared_state` with `FFFMode::Ai` (default is
//!   Neovim — MUST set), `base_path` is a String, watcher on.
//! - frecency LMDB dir is caller-chosen (cache dir); `SharedFrecency::noop()`
//!   when disabled.
//! - all fff calls are sync + CPU-bound and results BORROW the picker arena:
//!   `tokio::task::spawn_blocking`, materialize owned Strings INSIDE the
//!   closure before the guard drops.
//! - surface `regex_fallback_error` to the model (invalid regex is silent
//!   otherwise).
//! - `refresh()` -> `trigger_full_rescan_async` (watcher overflow recovery);
//!   `shutdown()` -> `stop_background_monitor()` on exit.
//! - if `start()` fails, tools degrade to walkdir+regex (fallback.rs) — the
//!   tools never disappear.

pub mod fallback;
pub mod find_files;
pub mod grep;

use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("search index lock poisoned: {0}")]
    Lock(String),
    #[error("search index not ready yet")]
    NotReady,
    #[error("{0}")]
    Init(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("background task failed: {0}")]
    Join(#[from] tokio::task::JoinError),
}

#[derive(Debug, Clone)]
pub struct FileHit {
    pub path: String,
    pub score: i32,
    pub git_status: Option<String>,
}

#[derive(Debug, Clone)]
pub struct GrepHit {
    pub path: String,
    pub line: u64,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrepMode {
    Plain,
    Regex,
    Fuzzy,
}

/// In-memory index over the workspace, fff-search-backed.
pub struct SearchIndex {
    // WP6: SharedFilePicker + SharedFrecency.
}

impl SearchIndex {
    /// Spawn background scan + watcher; returns immediately (searches work
    /// mid-scan over partial results). `frecency_dir`: LMDB dir, or None to
    /// disable frecency.
    pub fn start(root: &Path, frecency_dir: Option<&Path>) -> Result<Self, SearchError> {
        let _ = (root, frecency_dir);
        unimplemented!("WP6: fff-search facade")
    }

    pub async fn fuzzy(&self, query: String, limit: usize) -> Result<Vec<FileHit>, SearchError> {
        let _ = (query, limit);
        unimplemented!("WP6: fff-search facade")
    }

    /// Returns hits plus the regex-fallback error, if any (surfaced to the
    /// model as a notice in the tool output).
    pub async fn grep(
        &self,
        query: String,
        mode: GrepMode,
        limit: usize,
    ) -> Result<(Vec<GrepHit>, Option<String>), SearchError> {
        let _ = (query, mode, limit);
        unimplemented!("WP6: fff-search facade")
    }

    /// Best-effort full rescan (watcher-overflow recovery after e.g.
    /// `npm install`).
    pub fn refresh(&self) {
        unimplemented!("WP6: fff-search facade")
    }

    /// Stop background threads. Call on exit.
    pub fn shutdown(&self) {
        unimplemented!("WP6: fff-search facade")
    }
}
