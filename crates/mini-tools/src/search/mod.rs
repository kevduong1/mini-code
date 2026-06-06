//! The fff-search facade — the ONLY module in the workspace that touches
//! fff-search (pre-1.0, fast churn: keep the blast radius here).
//!
//! Invariants (verified against fff-search 0.9.1 source; see
//! docs/research/fff-search.md):
//! - `FilePicker::new_with_shared_state` with `FFFMode::Ai` (the crate
//!   default is `Neovim` editor tuning — must be set explicitly), watcher on,
//!   content indexing + mmap cache on.
//! - the frecency LMDB dir is caller-chosen (cache dir);
//!   `SharedFrecency::noop()` when disabled. A failing tracker open degrades
//!   to no-frecency rather than failing `start()`.
//! - all fff calls are sync + CPU-bound (rayon) and results BORROW the picker
//!   arena: every call runs in `tokio::task::spawn_blocking` and owned
//!   Strings are materialized INSIDE the closure, before the guard drops.
//! - `regex_fallback_error` is surfaced to the model (invalid regex silently
//!   falls back to literal matching otherwise).
//! - `refresh()` -> `trigger_full_rescan_async` (watcher-overflow recovery —
//!   the watcher caps post-scan additions at 1024 files, so `npm install`
//!   can exhaust it); `shutdown()` -> `stop_background_monitor()` on exit.
//! - if `start()` fails, the tools degrade to walkdir+regex (fallback.rs) —
//!   the tools never disappear.

pub mod fallback;
pub mod find_files;
pub mod grep;

use std::path::Path;

use fff_search::frecency::FrecencyTracker;
use fff_search::grep::{GrepMode as FffGrepMode, GrepSearchOptions};
use fff_search::types::PaginationArgs;
use fff_search::{
    AiGrepConfig, FFFMode, FilePicker, FilePickerOptions, FuzzySearchOptions, QueryParser,
    SharedFilePicker, SharedFrecency,
};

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
    /// Friendly git status ("modified", "new", ...) when the file differs
    /// from HEAD; `None` for clean files or outside a git repo.
    pub git_status: Option<String>,
}

#[derive(Debug, Clone)]
pub struct GrepHit {
    pub path: String,
    /// 1-based line number.
    pub line: u64,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrepMode {
    Plain,
    Regex,
    Fuzzy,
}

impl GrepMode {
    fn to_fff(self) -> FffGrepMode {
        match self {
            GrepMode::Plain => FffGrepMode::PlainText,
            GrepMode::Regex => FffGrepMode::Regex,
            GrepMode::Fuzzy => FffGrepMode::Fuzzy,
        }
    }
}

/// True when `pattern` contains regex metacharacters — fff's own heuristic,
/// re-exported so the grep tool can auto-pick Regex vs Plain without
/// touching fff directly.
pub fn has_regex_metacharacters(pattern: &str) -> bool {
    fff_search::grep::has_regex_metacharacters(pattern)
}

/// In-memory index over the workspace, fff-search-backed. The handles are
/// cheap Arc clones internally; share the index between tools via `Arc`.
pub struct SearchIndex {
    picker: SharedFilePicker,
    frecency: SharedFrecency,
}

impl SearchIndex {
    /// Spawn background scan + watcher; returns immediately (searches work
    /// mid-scan over partial results). `frecency_dir`: LMDB dir, or None to
    /// disable frecency. Never panics on init failure — every error becomes
    /// `SearchError`, and the caller degrades to the walkdir fallback.
    pub fn start(root: &Path, frecency_dir: Option<&Path>) -> Result<Self, SearchError> {
        let picker = SharedFilePicker::default();
        let frecency = match frecency_dir {
            Some(dir) => {
                // LMDB needs the env dir to exist before open.
                std::fs::create_dir_all(dir)?;
                let f = SharedFrecency::default();
                match FrecencyTracker::open(dir) {
                    Ok(t) => {
                        let _ = f.init(t);
                    }
                    // Frecency is a ranking nicety, never worth losing search.
                    Err(e) => tracing::warn!("frecency db open failed, ranking without it: {e}"),
                }
                f
            }
            None => SharedFrecency::noop(),
        };
        FilePicker::new_with_shared_state(
            picker.clone(),
            frecency.clone(),
            FilePickerOptions {
                base_path: root.to_string_lossy().into_owned(),
                // Default is Neovim (editor-tuned watcher/scoring) — must opt
                // into agent mode explicitly.
                mode: FFFMode::Ai,
                enable_content_indexing: true,
                enable_mmap_cache: true,
                watch: true,
                cache_budget: None, // auto-computed from repo size
                ..Default::default()
            },
        )
        .map_err(|e| SearchError::Init(e.to_string()))?;
        Ok(Self { picker, frecency })
    }

    /// Fuzzy file-name search. Results are owned copies, materialized inside
    /// the blocking closure while the read guard is alive.
    pub async fn fuzzy(&self, query: String, limit: usize) -> Result<Vec<FileHit>, SearchError> {
        let picker = self.picker.clone();
        tokio::task::spawn_blocking(move || {
            let guard = picker.read().map_err(|e| SearchError::Lock(e.to_string()))?;
            let p = guard.as_ref().ok_or(SearchError::NotReady)?;
            let parsed = QueryParser::default().parse(&query); // file-search parser
            let res = p.fuzzy_search(
                &parsed,
                None,
                FuzzySearchOptions {
                    max_threads: 0, // auto
                    current_file: None,
                    project_path: Some(p.base_path()),
                    // The fff-mcp reference consumer's scoring knobs.
                    combo_boost_score_multiplier: 100,
                    min_combo_count: 3,
                    pagination: PaginationArgs { offset: 0, limit },
                },
            );
            Ok(res
                .items
                .iter()
                .zip(&res.scores)
                .map(|(it, sc)| FileHit {
                    path: it.relative_path(p),
                    score: sc.total,
                    git_status: it.git_status.map(|s| {
                        // Friendly labels for the statuses agents care about;
                        // git2's Debug covers exotic combinations.
                        if s.is_conflicted() {
                            "conflicted".to_string()
                        } else if s.is_wt_new() || s.is_index_new() {
                            "new".to_string()
                        } else if s.is_wt_deleted() || s.is_index_deleted() {
                            "deleted".to_string()
                        } else if s.is_wt_renamed() || s.is_index_renamed() {
                            "renamed".to_string()
                        } else if s.is_wt_modified() || s.is_index_modified() {
                            "modified".to_string()
                        } else {
                            format!("{s:?}")
                        }
                    }),
                })
                .collect())
        })
        .await?
    }

    /// Content search. Returns hits plus the regex-fallback error, if any:
    /// fff silently falls back to literal matching on an invalid regex, and
    /// only this field tells the model its pattern was broken.
    pub async fn grep(
        &self,
        query: String,
        mode: GrepMode,
        limit: usize,
    ) -> Result<(Vec<GrepHit>, Option<String>), SearchError> {
        let picker = self.picker.clone();
        tokio::task::spawn_blocking(move || {
            let guard = picker.read().map_err(|e| SearchError::Lock(e.to_string()))?;
            let p = guard.as_ref().ok_or(SearchError::NotReady)?;
            // AiGrepConfig: bare filenames in the query auto-become path
            // constraints (with literal-text fallback).
            let parsed = QueryParser::new(AiGrepConfig).parse(&query);
            let r = p.grep(
                &parsed,
                &GrepSearchOptions {
                    max_file_size: 10 * 1024 * 1024,
                    max_matches_per_file: 10,
                    smart_case: true,
                    file_offset: 0,
                    page_limit: limit,
                    mode: mode.to_fff(),
                    // Partial results beat a stalled turn on pathological
                    // queries over large repos.
                    time_budget_ms: 2_000,
                    before_context: 0,
                    after_context: 0,
                    classify_definitions: true,
                    trim_whitespace: true, // "Useful for AI/MCP consumers"
                    abort_signal: None,
                },
            );
            let hits = r
                .matches
                .iter()
                .map(|m| GrepHit {
                    path: r.files[m.file_index].relative_path(p),
                    line: m.line_number,
                    text: m.line_content.clone(),
                })
                .collect();
            Ok((hits, r.regex_fallback_error.clone()))
        })
        .await?
    }

    /// Best-effort full rescan (watcher-overflow recovery after e.g.
    /// `npm install`).
    pub fn refresh(&self) {
        if let Err(e) = self.picker.trigger_full_rescan_async(&self.frecency) {
            tracing::warn!("search index rescan failed: {e}");
        }
    }

    /// Best-effort git-status refresh (e.g. after the agent commits).
    pub fn refresh_git(&self) {
        if let Err(e) = self.picker.refresh_git_status(&self.frecency) {
            tracing::warn!("git status refresh failed: {e}");
        }
    }

    /// Stop background threads (non-blocking). Call on exit so the watcher
    /// doesn't outlive the process teardown.
    pub fn shutdown(&self) {
        if let Ok(mut g) = self.picker.write()
            && let Some(p) = g.as_mut()
        {
            p.stop_background_monitor();
        }
    }
}
