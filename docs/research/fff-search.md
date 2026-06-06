# fff-search Ground-Truth Integration Report

Crate: `fff-search` (lives at `crates/fff-core` in https://github.com/dmtrKovalenko/fff; imported by the project's own MCP server as `fff = { package = "fff-search" }`). All signatures below were pulled from docs.rs v0.9.1 and cross-verified against repo source (`crates/fff-core/src/*.rs`, `crates/fff-mcp/src/*.rs`). The repo's own `crates/fff-mcp` is the canonical "AI agent harness" consumer and is the best reference implementation.

---

## 1. Version, Cargo.toml, features, MSRV, license

- **Latest stable: `0.9.1`** (published 2026-06-04). `max_version` on crates.io is a nightly (`0.9.2-nightly.f56c38b`); default/stable is `0.9.1`. 177 versions total — release cadence is fast, **pin exactly**.
- **Cargo.toml line:**
  ```toml
  [dependencies]
  fff-search = "=0.9.1"
  ```
  (Companion crates `fff-grep` and `fff-query-parser` are pulled in transitively at the same version; `AiGrepConfig`, `QueryParser`, etc. are re-exported from the `fff_search` crate root, so you do NOT need to depend on `fff-query-parser` directly — the MCP server does only as a workspace convenience.)
- **Feature flags (docs.rs features page, 0.9.1): "4 feature flags, 0 of them enabled by default"**
  | Feature | Effect |
  |---|---|
  | `ffi` | C FFI exports (not needed for Rust use) |
  | `mimalloc` | adds `mimalloc ^0.1` |
  | `mimalloc-collect` | "Call mi_collect(true) after large allocator churn (bigram build)" (`libmimalloc-sys`) |
  | `zlob` | "Use zlob (Zig-compiled C globbing library) for glob matching", fallback is `globset` (default). Adds a C build dependency — skip it for a harness unless glob perf matters. |
- **MSRV:** not stated anywhere. `edition = "2024"`, so **Rust ≥ 1.85** is required in practice.
- **License:** MIT.
- Key deps: `heed` 0.22 (LMDB), `notify` 9.0.0-rc.3 + `notify-debouncer-full` (watcher), `rayon`, `neo_frizbee` (fuzzy scoring), `ignore` 0.4 (gitignore walking), `git2` 0.20 (git status), `globset`/`regex`.
- Crate root docs: "filesystem indexing with real-time watching, fuzzy matching powered by frizbee, frecency scoring backed by LMDB, and multi-mode grep search."

---

## 2. Initialization for an agent use case

### Types involved
- `SharedFilePicker` — `#[derive(Clone, Default)] pub struct SharedFilePicker(Arc<SharedPickerInner>)` where inner holds `parking_lot::RwLock<Option<FilePicker>>`. "Thread-safe shared handle to the FilePicker instance."
- `SharedFrecency` / `SharedQueryTracker` — `Arc<std::sync::RwLock<Option<FrecencyTracker/QueryTracker>>>` + `enabled: bool`. Both have `Default::default()` and `pub fn noop() -> Self` ("Creates a disabled instance that silently ignores all writes").
- `FilePicker` — not thread-safe itself; always accessed through `SharedFilePicker`.

### Entry point (verbatim)
```rust
/// Create a picker, place it into the shared handle, and spawn background
/// indexing + file-system watcher. This is the default entry point.
pub fn new_with_shared_state(
    shared_picker: SharedFilePicker,
    shared_frecency: SharedFrecency,
    options: FilePickerOptions,
) -> Result<(), Error>
```
There is also `pub fn new(options: FilePickerOptions) -> Result<Self, Error>` — "use this only if you know what you are doing. This won't spawn the backgraound watcher and won't walk the file tree" (you'd then call `collect_files()` / `spawn_background_watcher()` manually).

### FilePickerOptions (struct + Default, verbatim from source)
```rust
pub struct FilePickerOptions {
    pub base_path: String,
    pub enable_mmap_cache: bool,        // "Pre-populate mmap caches for top-frecency files after the initial scan."
    pub enable_content_indexing: bool,  // "Build content index after the initial scan for faster content-aware filtering."
    pub mode: FFFMode,                  // "Mode of the picker impact the way file watcher events are handled and the scoring logic"
    pub cache_budget: Option<ContentCacheBudget>, // None => auto-computed from repo size after initial scan
    pub watch: bool,                    // "When `false`, `new_with_shared_state` skips the background file watcher."
    pub follow_symlinks: bool,
    pub enable_fs_root_scanning: bool,  // indexing `/` — off by default
    pub enable_home_dir_scanning: bool, // indexing $HOME — off by default
}

impl Default for FilePickerOptions {
    fn default() -> Self {
        Self {
            base_path: ".".into(),
            enable_mmap_cache: false,
            enable_content_indexing: false,
            mode: FFFMode::default(),   // = Neovim!
            cache_budget: None,
            watch: true,                // watcher IS on by default
            follow_symlinks: false,
            enable_fs_root_scanning: false,
            enable_home_dir_scanning: false,
        }
    }
}
```

### FFFMode (verbatim)
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FFFMode {
    #[default]
    Neovim,
    Ai,
}
```
`FFFMode::Ai` changes watcher-event handling and the scoring logic for agent consumption (the official MCP server sets `mode: FFFMode::Ai`). **Default is `Neovim` — you must set `Ai` explicitly.**

### LMDB databases — where they live
- `FrecencyTracker::open(db_path: impl AsRef<Path>) -> Result<Self>` — opens an **LMDB environment directory** at the given path. The path is entirely caller-chosen; **yes, a temp/cache dir works** (the MCP server takes it from a `--frecency-db` CLI flag and does `std::fs::create_dir_all(parent)` first; there is no built-in default location). `db_path(&self) -> &Path` returns the env dir.
- `QueryTracker::open(db_path: impl AsRef<Path>) -> Result<Self, Error>` — same pattern, separate directory.
- Both `::new(path, _use_unsafe_no_lock: bool)` constructors are **deprecated since 0.7.0** — use `open`.
- **Frecency/history are fully optional**: leave `SharedFrecency::default()` uninitialized (or use `SharedFrecency::noop()`), and pass `None` for the query tracker in searches. The MCP server only inits frecency when the flag is given.
- `SharedFrecency::destroy(&self) -> Result<Option<PathBuf>, Error>` — "Drop the in-memory tracker and delete the on-disk database directory."

### Waiting for the initial scan
Two equivalent options:
```rust
// 1. Built-in (blocks, polls signals every 10ms):
shared_picker.wait_for_scan(Duration::from_secs(10));        // fs walk done
shared_picker.wait_for_indexing_complete(Duration::from_secs(30)); // walk + post-scan (mmap warmup / bigram) done
shared_picker.wait_for_watcher(Duration::from_secs(5));      // watcher ready

// 2. Manual poll (what fff-mcp does, lock-free check):
loop {
    let scanning = shared_picker.read().ok()
        .and_then(|g| g.as_ref().map(|p| p.is_scan_active()))
        .unwrap_or(true);
    if !scanning { break; }
    std::thread::sleep(Duration::from_millis(50));
}
```
Note: you can search before the scan finishes — you'll just get partial results over whatever is indexed so far.

### Complete init (adapted directly from `crates/fff-mcp/src/main.rs`)
```rust
use fff_search::{FilePicker, FilePickerOptions, FFFMode, SharedFilePicker, SharedFrecency};
use fff_search::frecency::FrecencyTracker;

let shared_picker = SharedFilePicker::default();
let shared_frecency = SharedFrecency::default();

// optional, LMDB dir anywhere you like (cache/temp ok):
let db_dir = dirs_cache().join("myagent/fff/frecency");
std::fs::create_dir_all(&db_dir)?;
if let Ok(tracker) = FrecencyTracker::open(&db_dir) {
    let _ = shared_frecency.init(tracker);
}

FilePicker::new_with_shared_state(
    shared_picker.clone(),
    shared_frecency.clone(),
    FilePickerOptions {
        base_path: repo_root_string,        // MCP resolves git root via git2::Repository::discover first
        enable_mmap_cache: true,
        enable_content_indexing: true,
        watch: true,
        mode: FFFMode::Ai,
        cache_budget: None,                 // auto from repo size
        follow_symlinks: false,
        ..Default::default()
    },
)?;
// spawns background scan thread + notify watcher; returns immediately
```
Shutdown: `picker.stop_background_monitor()` ("Non-blocking") under a write lock; `picker.cancel()` "prevent[s] any substantial background threads from acquiring the locks".

---

## 3. Fuzzy file search

### Signatures (verbatim)
```rust
// QueryParser
pub fn new(config: C) -> QueryParser<C> where C: ParserConfig
pub fn parse<'a>(&self, query: &'a str) -> FFFQuery<'a>
// QueryParser<FileSearchConfig> implements Default — QueryParser::default() is the file-search parser.

// FilePicker
pub fn fuzzy_search<'q>(
    &self,
    query: &'q FFFQuery<'q>,
    query_tracker: Option<&QueryTracker>,
    options: FuzzySearchOptions<'q>,
) -> SearchResult<'_>

pub fn glob<'p>(&'p self, pattern: &'p str, options: FuzzySearchOptions<'p>) -> SearchResult<'p>
// "Bypasses the regular query parser entirely."
// Also: fuzzy_search_directories(...) -> DirSearchResult, fuzzy_search_mixed(...) -> MixedSearchResult
```

### FuzzySearchOptions (Clone, Copy, Debug, Default)
```rust
pub struct FuzzySearchOptions<'a> {
    pub max_threads: usize,                  // 0 = auto (MCP passes 0)
    pub current_file: Option<&'a str>,       // penalize the currently-open file
    pub project_path: Option<&'a Path>,
    pub combo_boost_score_multiplier: i32,   // MCP uses 100
    pub min_combo_count: u32,                // MCP uses 3
    pub pagination: PaginationArgs,          // { pub offset: usize, pub limit: usize }
}
```

### Result shape
```rust
pub struct SearchResult<'a> {
    pub items: Vec<&'a FileItem>,   // borrowed from the picker — copy out before dropping the lock
    pub scores: Vec<Score>,         // parallel to items
    pub total_matched: usize,
    pub total_files: usize,
    pub location: Option<Location>, // parsed "file:12:4" suffix if query had one
}
```
- `Score` fields: `total: i32`, `base_score`, `filename_bonus`, `special_filename_bonus`, `frecency_boost`, `git_status_boost`, `distance_penalty`, `current_file_penalty`, `combo_match_boost`, `path_alignment_bonus` (all `i32`), `exact_match: bool`, `match_type: &'static str`.
- `FileItem` public fields: `size: u64`, `modified: u64`, `access_frecency_score: i16`, `modification_frecency_score: i16`, **`git_status: Option<Status>`** (git2 status — yes, git status is on the result item). Paths are arena-stored: **`&FilePicker` implements `FFFStringStorage`, so pass the picker itself as the arena**:
  ```rust
  let rel: String  = item.relative_path(picker);                 // MCP does exactly this
  let abs: PathBuf = item.absolute_path(picker, picker.base_path());
  let name: String = item.file_name(picker);
  ```

### Working call (mirrors `fff-mcp/src/server.rs`)
```rust
use fff_search::{QueryParser, FuzzySearchOptions};
use fff_search::types::PaginationArgs;

let guard = shared_picker.read().map_err(|e| anyhow!("picker lock: {e}"))?;
let picker = guard.as_ref().ok_or_else(|| anyhow!("picker not initialized"))?;

let parser = QueryParser::default();          // QueryParser<FileSearchConfig>
let q = parser.parse("incognito profile");    // typo-tolerant, supports *.rs, !test, /src/, file:12:4 ...
let res = picker.fuzzy_search(&q, None, FuzzySearchOptions {
    max_threads: 0,
    current_file: None,
    project_path: Some(picker.base_path()),
    combo_boost_score_multiplier: 100,
    min_combo_count: 3,
    pagination: PaginationArgs { offset: 0, limit: 20 },
});
for (item, score) in res.items.iter().zip(&res.scores) {
    println!("{}  total={} git={:?}", item.relative_path(picker), score.total, item.git_status);
}
```
Query syntax handled by the parser (per `ParserConfig` docs): path segments `/src/`, git status `status:modified` (file search only), location suffix `file:12:4`, glob constraints, extension shortcut `*.rs`, exclusions `!test`, type filter `type:rust`.

---

## 4. Grep API

### Module
`fff_search::grep` — "Live grep search with regex, plain-text, and fuzzy matching modes. Supports constraint filtering (file extensions, path segments, globs) and parallel execution via rayon." It re-exports a vendored grep-searcher-style toolkit (`Searcher`, `SearcherBuilder`, `Sink`, `SinkMatch`, `Matcher`, `Match`, `LineStep`, `lines` submodule) from the `fff-grep` crate, plus helpers `has_regex_metacharacters()`, `is_definition_line()`, `is_import_line()`, `parse_grep_query()`, and `MAX_FFFILE_SIZE`.

### Entry points (verbatim)
```rust
pub fn grep(&self, query: &FFFQuery<'_>, options: &GrepSearchOptions) -> GrepResult<'_>
pub fn multi_grep(&self, patterns: &[&str], constraints: &[Constraint<'_>], options: &GrepSearchOptions) -> GrepResult<'_>
```

### The three modes (`GrepMode`, Default = PlainText)
- `PlainText` — "the query is treated as literal text… SIMD-accelerated `memchr::memmem`."
- `Regex` — "`grep-matcher` / `regex::bytes::Regex` engine. **Invalid regex patterns will return zero results (not an error)**" — but see `GrepResult::regex_fallback_error`: on compile failure the search falls back to literal matching and that field carries the error message.
- `Fuzzy` — "fuzzy needle matched against each line using neo_frizbee's Smith-Waterman scoring."

### GrepSearchOptions (all fields)
```rust
pub struct GrepSearchOptions {
    pub max_file_size: u64,            // MCP: 10 * 1024 * 1024
    pub max_matches_per_file: usize,
    pub smart_case: bool,
    pub file_offset: usize,            // file-based pagination; 0 first page, then GrepResult::next_file_offset
    pub page_limit: usize,             // "Maximum number of matches to collect before stopping."
    pub mode: GrepMode,
    pub time_budget_ms: u64,           // partial results after budget; 0 = no limit
    pub before_context: usize,         // 0 = disabled
    pub after_context: usize,
    pub classify_definitions: bool,    // "~2% overhead on large repos"
    pub trim_whitespace: bool,         // "Useful for AI/MCP consumers"; default false
    pub abort_signal: Option<Arc<AtomicBool>>, // set true to stop early with partial results
}
```

### AiGrepConfig vs GrepConfig (ParserConfig presets for the grep query parser)
- `pub struct AiGrepConfig;` — "Configuration for AI-mode grep — extends `GrepConfig` behavior with automatic file-path constraint detection." Bare filenames (`schema.rs`) and path-prefixed names (`libswscale/input.c`) inside the query auto-become FilePath constraints with fallback. **It has no fields** — it's a zero-sized marker; "fields" are the `ParserConfig` trait methods (path segments on, git status off, location off, glob/extension/exclude/type-filter on, lone path demoted to text).
- `pub struct GrepConfig;` — same but without filename auto-detection; glob detection narrowed to patterns containing `/` or `{…}` ("characters like `?` and `[` are common in source code and must remain literal search text").

### Result shape
```rust
pub struct GrepResult<'a> {
    pub matches: Vec<GrepMatch>,
    pub files: Vec<&'a FileItem>,        // "Deduplicated file references for the returned matches."
    pub total_files_searched: usize,
    pub total_files: usize,
    pub filtered_file_count: usize,
    pub files_with_matches: usize,
    pub next_file_offset: usize,         // 0 = no more pages
    pub regex_fallback_error: Option<String>,
}

pub struct GrepMatch {
    pub file_index: usize,                          // index into GrepResult.files
    pub line_number: u64,                           // 1-based
    pub col: usize,                                 // 0-based byte column
    pub byte_offset: u64,                           // line start offset in file (seekable preview)
    pub line_content: String,                       // truncated to MAX_LINE_DISPLAY_LEN
    pub match_byte_offsets: SmallVec<[(u32, u32); 4]>, // (start,end) highlight spans within line_content
    pub fuzzy_score: Option<u16>,                   // Fuzzy mode only
    pub is_definition: bool,
    pub context_before: Vec<String>,
    pub context_after: Vec<String>,
}
```
So: **file = `result.files[m.file_index].relative_path(picker)`, line number = `m.line_number`, line text = `m.line_content`, context = `context_before`/`context_after`** — everything a grep tool needs.

### Working call (mirrors `fff-mcp` exactly)
```rust
use fff_search::{QueryParser, AiGrepConfig};
use fff_search::grep::{GrepMode, GrepSearchOptions};

let guard = shared_picker.read()?;
let picker = guard.as_ref().ok_or(...)?;

let parsed = QueryParser::new(AiGrepConfig).parse("GetOffTheRecordProfile *.cc !test");
let opts = GrepSearchOptions {
    max_file_size: 10 * 1024 * 1024,
    max_matches_per_file: 10,
    smart_case: true,
    file_offset: 0,
    page_limit: 50,
    mode: GrepMode::PlainText,    // or Regex / Fuzzy
    time_budget_ms: 0,
    before_context: 0,
    after_context: 0,
    classify_definitions: true,
    trim_whitespace: true,
    abort_signal: None,
};
let result = picker.grep(&parsed, &opts);
for m in &result.matches {
    let file = result.files[m.file_index];
    println!("{}:{}: {}", file.relative_path(picker), m.line_number, m.line_content);
}
// next page: opts.file_offset = result.next_file_offset (stop when 0)
```
Helper for mode selection: `has_regex_metacharacters(query)` — MCP uses it to pick PlainText vs Regex.

---

## 5. Threading model / tokio

- `FilePicker` is `Send + Sync` (`!RefUnwindSafe`, `!UnwindSafe`). `SharedFilePicker` is `Clone` (Arc) — **yes, safe to hold in a tokio app**; the official MCP server is a `#[tokio::main]` binary holding it.
- Locking: `SharedFilePicker` wraps **`parking_lot::RwLock<Option<FilePicker>>`**; `read()`/`write()` return `Result<RwLockReadGuard<Option<FilePicker>>, Error>`. `SharedFrecency`/`SharedQueryTracker` use `std::sync::RwLock` and map poisoning to `Error::AcquireFrecencyLock` instead of panicking.
- **Every search call is synchronous and CPU-bound** (rayon-parallel internally). `wait_for_*` block with 10ms polling. In tokio, run lock-acquire + search + result-materialization inside `tokio::task::spawn_blocking` (the MCP server itself calls them inline in rmcp handlers and uses `spawn_blocking` only for the scan-wait — workable for a stdio server, but for a harness `spawn_blocking` is the right pattern since a grep over a cold large repo can take a while and parking_lot guards must not be held across `.await`; they are not `Send` in the way you'd want anyway).
- **Results borrow the picker** (`SearchResult<'a>`/`GrepResult<'a>` hold `Vec<&'a FileItem>`, and path resolution needs `&FilePicker` as the arena). Convert to owned (`relative_path(picker)` → `String`, clone `GrepMatch`es) **before** the guard drops — i.e., inside the same `spawn_blocking` closure.
- Background work: `new_with_shared_state` spawns the scan and the `notify` watcher on its own std threads; they take the write lock in slices to apply updates. `is_scan_active()` is a "Quick way to check if scan is going without acquiring a lock"; `watcher_signal()` returns `Arc<AtomicBool>` for lock-free polling.
- Cancellation: per-search `abort_signal: Option<Arc<AtomicBool>>` + `time_budget_ms` (grep); `picker.cancel()` globally.

```rust
// tokio pattern
let picker = shared_picker.clone();
let hits: Vec<(String, u64, String)> = tokio::task::spawn_blocking(move || {
    let guard = picker.read().expect("picker lock");
    let p = guard.as_ref().expect("initialized");
    let q = QueryParser::new(AiGrepConfig).parse(&query);
    let r = p.grep(&q, &opts);
    r.matches.iter()
        .map(|m| (r.files[m.file_index].relative_path(p), m.line_number, m.line_content.clone()))
        .collect()
}).await?;
```

---

## 6. Sharp edges

1. **Default mode is `Neovim`, not `Ai`** — `FFFMode::default()` = `Neovim`. Set `mode: FFFMode::Ai` explicitly or you get editor-tuned scoring/watcher behavior.
2. **README is stale**: front-page README says `fff-search = "0.6"`; actual latest is 0.9.1 with 177 published versions and frequent nightlies. Pin `=0.9.1`. Doc coverage is only ~41%, so source (`crates/fff-core`) is the real reference; the MCP crate (`crates/fff-mcp`) is the reference consumer.
3. **Borrowed results + arena paths**: forgetting to materialize `&FileItem` paths before dropping the read guard won't compile, but the bigger trap is trying to stash `SearchResult`/`GrepResult` across an `.await`.
4. **Gitignore handling** (from `scan` source): `ignore` crate walker with `.git_ignore(true).git_exclude(true).git_global(true).ignore(true)` and `.hidden(!is_git_repo)` — i.e., in a git repo hidden dotfiles ARE indexed (minus gitignored ones); in a non-git dir hidden files are skipped. `/` and `$HOME` scanning are refused by default (`enable_fs_root_scanning` / `enable_home_dir_scanning`, and `Error::FilesystemRoot(PathBuf)` exists).
5. **Watcher overflow capacity**: post-scan dynamic additions are capped (`MAX_OVERFLOW_FILES: usize = 1024` — "Capacity reserved for files the watcher discovers after the initial scan"). `add_new_file`/`handle_create_or_modify` returning `None` means "capacity of index is exhausted and a new rescan needs to be triggered" → call `shared_picker.trigger_full_rescan_async(&shared_frecency)`. Mass file creation (e.g., `npm install`) can hit this.
6. **Size caps**: grep reads at most `max_file_size` per file (`MAX_FFFILE_SIZE = 10 MiB` default); content/bigram indexing caps at `MAX_INDEXABLE_FILE_SIZE = 2 MiB`; `line_content` is truncated to an internal `MAX_LINE_DISPLAY_LEN`. Binary files are filtered out (NUL-sniff on first 16 KB block).
7. **Memory on large repos**: `enable_mmap_cache` + `enable_content_indexing` warm mmaps and build a bigram index; persistent content cache budget caps at `MAX_CACHED_CONTENT_BYTES = 512 MiB` (auto-computed from repo size unless you pass `cache_budget: Some(ContentCacheBudget::new_for_repo(n))`). On Windows mmap is unused (`MmapSlot` is `()` there), so behavior/perf differs; `dunce` is used for Windows paths. Consider the `mimalloc`/`mimalloc-collect` features for allocator churn on huge repos (off by default; MCP binary uses MiMalloc globally).
8. **Regex failures are silent-ish**: invalid regex → fallback to literal matching, zero-or-literal results, error only surfaced via `GrepResult::regex_fallback_error: Option<String>` — surface that to the model/user.
9. **Grep query string is parsed**: `picker.grep` takes an `FFFQuery`, so tokens like `*.rs`, `!test`, `/src/`, bare filenames (AiGrepConfig) are stripped into constraints rather than searched literally; backslash-escape tokens to force literal text (`FFFQuery::grep_text()` documents this). If you want zero query-DSL magic, use `multi_grep(&[pattern], &[], &opts)` with explicit constraints.
10. **LMDB**: frecency/history DBs are LMDB env directories (`heed` 0.22) — any writable dir incl. temp/cache works; create parent dirs first; `SharedFrecency::destroy()` deletes the dir safely under the write lock; stale-reader cleanup is handled (`DbClearStaleReaders` error variant exists). Don't share one env dir across concurrent unrelated processes pointed at different repos — use one dir per harness (keys are per project path).
11. **Edition 2024** — toolchains older than 1.85 won't build it; also note `notify` is a 9.0 RC.
12. Background threads + `Drop`: `FilePicker` has a `Drop` impl and `Error::ThreadPanic` exists; on shutdown call `stop_background_monitor()` (the MCP does this on ctrl-c and after serving) to avoid watcher threads outliving you.

### Minor signature notes
- `FilePicker::get_files(&self) -> &[FileItem]` is path-sorted, not relevance-sorted; `live_file_count()` is O(1).
- Frecency write API: `FrecencyTracker::track_access(&self, path: &Path) -> Result<()>` and `FilePicker::update_single_file_frecency(&mut self, file_path, &FrecencyTracker)`; query-history: `QueryTracker::track_query_completion(&mut self, query, project_path, file_path)`. Call these when the agent actually opens a file picked from results to make frecency ranking improve over time (current fff-mcp itself doesn't call them yet — `SharedFrecency` field is `#[allow(dead_code)]`).
- `SharedFilePicker::refresh_git_status(&self, &SharedFrecency) -> Result<usize, Error>` — refresh git statuses on demand (e.g., after the agent commits).