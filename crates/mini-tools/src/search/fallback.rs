//! Degradation path when fff-search fails to initialize: walkdir + the
//! regex crate, gitignore-unaware but always available. (WP6)
//!
//! - `find(root, query, limit)`: case-insensitive substring match over
//!   relative paths, skipping `.git`, `node_modules`, `target`; returns
//!   relative paths.
//! - `grep(root, pattern, limit)`: regex match per line over files <1MB,
//!   same skips, binary-sniff (NUL in first 8KB -> skip); returns
//!   (path, line_no, line) tuples.
//! - Both run in `spawn_blocking` and respect a 2s soft time budget.

use std::path::Path;

pub async fn find(root: &Path, query: &str, limit: usize) -> Vec<String> {
    let _ = (root, query, limit);
    unimplemented!("WP6: fallback find")
}

pub async fn grep(root: &Path, pattern: &str, limit: usize) -> Vec<(String, u64, String)> {
    let _ = (root, pattern, limit);
    unimplemented!("WP6: fallback grep")
}
