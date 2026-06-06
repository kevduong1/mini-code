//! Integration tests for the fff-search facade (`SearchIndex`) over a real
//! fixture tree. The initial scan is asynchronous, so tests poll until the
//! planted files surface (generous 15s ceiling; a 10-file tree scans in
//! milliseconds in practice).

use std::path::Path;
use std::time::{Duration, Instant};

use mini_tools::search::{FileHit, GrepMode, SearchIndex};

const SCAN_TIMEOUT: Duration = Duration::from_secs(15);

/// ~10 files including nested dirs and a .gitignore'd dir. There is no git
/// repo here, so gitignore semantics are NOT asserted — the ignored dir just
/// exercises the scanner against dotfiles and extra entries.
fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/util")).unwrap();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::create_dir_all(root.join("ignored_dir")).unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {\n    alpha_token_needle();\n}\n")
        .unwrap();
    std::fs::write(root.join("src/lib.rs"), "pub mod util;\n").unwrap();
    std::fs::write(root.join("src/util/mod.rs"), "pub mod helpers;\n").unwrap();
    std::fs::write(
        root.join("src/util/helpers.rs"),
        "// alpha_token_needle lives here\npub fn helper() {}\n",
    )
    .unwrap();
    std::fs::write(root.join("docs/guide.md"), "# Guide\nAlpha Token docs\n").unwrap();
    std::fs::write(root.join("README.md"), "readme\n").unwrap();
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"fixture\"\n").unwrap();
    std::fs::write(root.join(".gitignore"), "ignored_dir/\n").unwrap();
    std::fs::write(root.join("ignored_dir/secret.txt"), "shh\n").unwrap();
    dir
}

/// Poll fuzzy(query) until a hit whose path ends with `expect_suffix`
/// appears (the initial scan races the first search by design).
async fn wait_for_file(idx: &SearchIndex, query: &str, expect_suffix: &str) -> Vec<FileHit> {
    let deadline = Instant::now() + SCAN_TIMEOUT;
    loop {
        let hits = match idx.fuzzy(query.to_string(), 20).await {
            Ok(hits) => hits,
            // start() populates the picker slot synchronously, but tolerate
            // NotReady during polling anyway.
            Err(mini_tools::search::SearchError::NotReady) => Vec::new(),
            Err(e) => panic!("fuzzy failed: {e}"),
        };
        if hits.iter().any(|h| h.path.ends_with(expect_suffix)) {
            return hits;
        }
        assert!(
            Instant::now() < deadline,
            "scan did not surface {expect_suffix} within {SCAN_TIMEOUT:?}; last hits: {hits:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Poll grep until the planted needle shows up in `expect_path_suffix`.
async fn wait_for_grep(
    idx: &SearchIndex,
    pattern: &str,
    mode: GrepMode,
) -> (Vec<mini_tools::search::GrepHit>, Option<String>) {
    let deadline = Instant::now() + SCAN_TIMEOUT;
    loop {
        let (hits, err) = idx.grep(pattern.to_string(), mode, 30).await.expect("grep");
        if !hits.is_empty() {
            return (hits, err);
        }
        assert!(
            Instant::now() < deadline,
            "grep {mode:?} '{pattern}' found nothing within {SCAN_TIMEOUT:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn search_index_lifecycle() {
    let dir = fixture();
    let frecency_root = tempfile::tempdir().expect("frecency dir");
    let frecency_dir = frecency_root.path().join("frecency");

    let idx = SearchIndex::start(dir.path(), Some(&frecency_dir)).expect("start");

    // Fuzzy file search finds the planted file once the scan surfaces it.
    let hits = wait_for_file(&idx, "main", "main.rs").await;
    assert!(
        hits.iter().any(|h| h.path == "src/main.rs"),
        "expected relative path src/main.rs in {hits:?}"
    );
    // Nested files are reachable too.
    wait_for_file(&idx, "helpers", "src/util/helpers.rs").await;

    // grep, all three modes, finds the planted content with line numbers.
    for mode in [GrepMode::Plain, GrepMode::Regex, GrepMode::Fuzzy] {
        let (hits, err) = wait_for_grep(&idx, "alpha_token_needle", mode).await;
        assert!(err.is_none(), "unexpected regex fallback in {mode:?}: {err:?}");
        let helper_hit = hits
            .iter()
            .find(|h| h.path.ends_with("helpers.rs"))
            .unwrap_or_else(|| panic!("{mode:?}: no helpers.rs hit in {hits:?}"));
        assert_eq!(helper_hit.line, 1);
        assert!(helper_hit.text.contains("alpha_token_needle"), "{helper_hit:?}");
    }

    // A real regex pattern works in Regex mode.
    let (hits, err) = idx
        .grep(r"alpha_\w+_needle".to_string(), GrepMode::Regex, 30)
        .await
        .expect("regex grep");
    assert!(err.is_none(), "{err:?}");
    assert!(hits.iter().any(|h| h.path.ends_with("main.rs")), "{hits:?}");

    // An invalid regex surfaces the fallback error string instead of
    // failing silently.
    let (_hits, err) = idx
        .grep("([unclosed".to_string(), GrepMode::Regex, 30)
        .await
        .expect("invalid regex grep");
    assert!(err.is_some(), "regex_fallback_error should be set for an invalid pattern");

    // refresh / refresh_git / shutdown must not panic.
    idx.refresh();
    idx.refresh_git();
    idx.shutdown();
}

#[tokio::test]
async fn second_index_in_another_root_works() {
    // No global-state collision: a second picker over a different tree,
    // without frecency, search-able independently (and concurrently with
    // the lifecycle test above).
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("nested")).unwrap();
    std::fs::write(dir.path().join("nested/planted_beta.txt"), "beta_token_needle\n").unwrap();
    std::fs::write(dir.path().join("other.txt"), "nothing\n").unwrap();

    let idx = SearchIndex::start(dir.path(), None).expect("second start");
    let hits = wait_for_file(&idx, "planted_beta", "planted_beta.txt").await;
    assert!(hits.iter().any(|h| h.path == "nested/planted_beta.txt"), "{hits:?}");

    let (hits, err) = wait_for_grep(&idx, "beta_token_needle", GrepMode::Plain).await;
    assert!(err.is_none());
    assert!(hits.iter().any(|h| h.path.ends_with("planted_beta.txt")), "{hits:?}");
    idx.shutdown();
}

#[test]
fn start_on_missing_root_fails_cleanly() {
    // fff init forced to fail: a nonexistent base path must produce
    // SearchError::Init (never a panic) so the tools can degrade.
    let missing = Path::new("/nonexistent/mini-code-wp6-test-path");
    match SearchIndex::start(missing, None) {
        Ok(_) => panic!("start on a missing root must fail"),
        Err(err) => {
            assert!(matches!(err, mini_tools::search::SearchError::Init(_)), "{err:?}")
        }
    }
}
