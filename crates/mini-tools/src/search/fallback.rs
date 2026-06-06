//! Degradation path when fff-search is unavailable: walkdir + the regex
//! crate, gitignore-unaware but always available — the find/grep tools never
//! disappear.
//!
//! - `find(root, query, limit)`: case-insensitive substring match over
//!   relative paths, skipping `.git`, `node_modules`, `target`; returns
//!   relative paths.
//! - `grep(root, pattern, limit)`: regex match per line (smart-case: an
//!   all-lowercase pattern searches case-insensitively, like fff) over files
//!   <1MB, same skips, binary-sniff (NUL in first 8KB -> skip); returns
//!   (path, 1-based line_no, trimmed line) tuples.
//! - Both run in `spawn_blocking` and respect a 2s soft time budget —
//!   partial results beat a stalled turn.

use std::path::Path;
use std::time::{Duration, Instant};

use walkdir::WalkDir;

/// Directories that are never useful to a coding agent and dominate walk time.
const SKIP_DIRS: &[&str] = &[".git", "node_modules", "target"];
const TIME_BUDGET: Duration = Duration::from_secs(2);
const MAX_GREP_FILE_SIZE: u64 = 1024 * 1024;
const MAX_LINE_CHARS: usize = 500;

fn keep_entry(entry: &walkdir::DirEntry) -> bool {
    !(entry.file_type().is_dir()
        && entry.file_name().to_str().is_some_and(|n| SKIP_DIRS.contains(&n)))
}

/// Case-insensitive substring match of `query` against relative paths under
/// `root`. Returns at most `limit` relative paths, in walk order.
pub async fn find(root: &Path, query: &str, limit: usize) -> Vec<String> {
    let root = root.to_path_buf();
    let needle = query.to_lowercase();
    let task = tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        let mut hits = Vec::new();
        for entry in WalkDir::new(&root).into_iter().filter_entry(keep_entry).flatten() {
            if hits.len() >= limit || started.elapsed() > TIME_BUDGET {
                break;
            }
            if !entry.file_type().is_file() {
                continue;
            }
            let Ok(rel) = entry.path().strip_prefix(&root) else { continue };
            let rel = rel.to_string_lossy();
            if rel.to_lowercase().contains(&needle) {
                hits.push(rel.into_owned());
            }
        }
        hits
    });
    match task.await {
        Ok(hits) => hits,
        Err(e) => {
            tracing::warn!("fallback find task failed: {e}");
            Vec::new()
        }
    }
}

/// Per-line regex search under `root`. Returns at most `limit`
/// `(relative_path, line_number, line)` tuples. The caller is responsible
/// for escaping literal patterns and pre-validating regex syntax (an invalid
/// pattern here yields no results, not an error).
pub async fn grep(root: &Path, pattern: &str, limit: usize) -> Vec<(String, u64, String)> {
    let root = root.to_path_buf();
    let pattern = pattern.to_string();
    let task = tokio::task::spawn_blocking(move || {
        // Smart case, like fff: all-lowercase patterns match insensitively.
        let case_insensitive = !pattern.chars().any(|c| c.is_uppercase());
        let re = match regex::RegexBuilder::new(&pattern)
            .case_insensitive(case_insensitive)
            .build()
        {
            Ok(re) => re,
            Err(e) => {
                // The grep tool validates regex-mode patterns up front;
                // reaching this means an escaping bug — degrade, don't panic.
                tracing::warn!("fallback grep: invalid pattern: {e}");
                return Vec::new();
            }
        };
        let started = Instant::now();
        let mut hits = Vec::new();
        'files: for entry in WalkDir::new(&root).into_iter().filter_entry(keep_entry).flatten() {
            if started.elapsed() > TIME_BUDGET {
                break;
            }
            if !entry.file_type().is_file() {
                continue;
            }
            if entry.metadata().map(|m| m.len() > MAX_GREP_FILE_SIZE).unwrap_or(true) {
                continue;
            }
            let Ok(bytes) = std::fs::read(entry.path()) else { continue };
            if bytes.iter().take(8192).any(|&b| b == 0) {
                continue; // binary sniff
            }
            let Ok(rel) = entry.path().strip_prefix(&root) else { continue };
            let rel = rel.to_string_lossy().into_owned();
            let text = String::from_utf8_lossy(&bytes);
            for (i, line) in text.lines().enumerate() {
                if re.is_match(line) {
                    hits.push((rel.clone(), i as u64 + 1, clip(line.trim())));
                    if hits.len() >= limit {
                        break 'files;
                    }
                }
            }
        }
        hits
    });
    match task.await {
        Ok(hits) => hits,
        Err(e) => {
            tracing::warn!("fallback grep task failed: {e}");
            Vec::new()
        }
    }
}

/// Clip a line to `MAX_LINE_CHARS` bytes without splitting a UTF-8 codepoint.
fn clip(line: &str) -> String {
    if line.len() <= MAX_LINE_CHARS {
        return line.to_string();
    }
    let mut end = MAX_LINE_CHARS;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &line[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        std::fs::create_dir_all(root.join("src/util")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {\n    alpha_token_needle();\n}\n")
            .unwrap();
        std::fs::write(
            root.join("src/util/helpers.rs"),
            "// alpha_token_needle lives here\npub fn helper() {}\n",
        )
        .unwrap();
        std::fs::write(root.join("README.md"), "# Readme\nAlpha Token docs\n").unwrap();
        std::fs::write(root.join("node_modules/pkg/index.js"), "alpha_token_needle js\n")
            .unwrap();
        std::fs::write(root.join("blob.bin"), b"alpha_token_needle\x00binary").unwrap();
        dir
    }

    #[tokio::test]
    async fn find_matches_substring_case_insensitive() {
        let dir = fixture();
        let hits = find(dir.path(), "MAIN", 20).await;
        assert!(hits.iter().any(|p| p == "src/main.rs"), "{hits:?}");
    }

    #[tokio::test]
    async fn find_skips_excluded_dirs() {
        let dir = fixture();
        let hits = find(dir.path(), "index.js", 20).await;
        assert!(hits.is_empty(), "{hits:?}");
    }

    #[tokio::test]
    async fn find_respects_limit() {
        let dir = fixture();
        let hits = find(dir.path(), ".rs", 1).await;
        assert_eq!(hits.len(), 1, "{hits:?}");
    }

    #[tokio::test]
    async fn grep_finds_line_with_number() {
        let dir = fixture();
        let hits = grep(dir.path(), "alpha_token_needle", 30).await;
        let main_hit = hits
            .iter()
            .find(|(p, _, _)| p == "src/main.rs")
            .expect("main.rs hit");
        assert_eq!(main_hit.1, 2);
        assert!(main_hit.2.contains("alpha_token_needle"));
        // helpers.rs matched too, node_modules and the binary file did not.
        assert!(hits.iter().any(|(p, _, _)| p == "src/util/helpers.rs"));
        assert!(!hits.iter().any(|(p, _, _)| p.starts_with("node_modules")));
        assert!(!hits.iter().any(|(p, _, _)| p == "blob.bin"));
    }

    #[tokio::test]
    async fn grep_is_smart_case() {
        let dir = fixture();
        // All-lowercase pattern matches "Alpha Token" insensitively...
        let hits = grep(dir.path(), "alpha token", 30).await;
        assert!(hits.iter().any(|(p, _, _)| p == "README.md"), "{hits:?}");
        // ...while an uppercase pattern is case-sensitive.
        let hits = grep(dir.path(), "ALPHA TOKEN", 30).await;
        assert!(hits.is_empty(), "{hits:?}");
    }

    #[tokio::test]
    async fn grep_invalid_pattern_returns_empty() {
        let dir = fixture();
        let hits = grep(dir.path(), "([unclosed", 30).await;
        assert!(hits.is_empty());
    }

    #[test]
    fn clip_respects_char_boundaries() {
        let long = "é".repeat(MAX_LINE_CHARS); // 2 bytes per char
        let clipped = clip(&long);
        assert!(clipped.ends_with('…'));
        assert!(clipped.len() <= MAX_LINE_CHARS + '…'.len_utf8());
    }
}
