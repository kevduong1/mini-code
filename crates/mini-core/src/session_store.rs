//! Session persistence: one self-contained `{id}.json` per session under a
//! caller-supplied directory (the CLI uses
//! `~/.mini-code/project/{encoded-cwd}/sessions/`).
//!
//! Plain functions over std::fs (anti-indirection ledger) — no trait, no
//! index file. `list()` parses every session file; an index would be a
//! second writer that can go stale under multi-instance use, and a picker
//! over a few dozen files parses in milliseconds.
//!
//! Each file stores BOTH halves of a session: the model-facing transcript
//! (`Vec<Message>`, NOT derivable from events — compaction rewrites it
//! silently) and the render-facing [`SessionSnapshot`]. The store only
//! returns errors; callers (the runner) turn them into corrective `Notice`s
//! — a persistence failure must never brick a session.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::protocol::SessionSnapshot;
use crate::types::{Message, TokenUsage};

/// Bump when the on-disk shape changes incompatibly. Files with a newer
/// version load as [`StoreError::Version`] (and are skipped by `list`).
pub const FORMAT_VERSION: u32 = 1;

/// Listing/picker metadata, embedded in every session file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: String,
    pub created_unix: u64,
    pub updated_unix: u64,
    pub cwd: String,
    pub model: String,
    pub mode: String,
    /// First user message, truncated (picker preview).
    pub preview: String,
    /// Model-facing message count.
    pub message_count: usize,
    pub usage_total: TokenUsage,
}

/// The whole on-disk session: metadata + both transcript halves.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedSession {
    pub version: u32,
    pub meta: SessionMeta,
    /// Model-facing transcript (what the provider sees next turn).
    pub messages: Vec<Message>,
    /// Render state; on resume `seq`/`pending`/`turn_active` are ignored.
    pub snapshot: SessionSnapshot,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("no saved session matching '{0}'")]
    NotFound(String),
    #[error("'{prefix}' is ambiguous: {}", matches.join(", "))]
    Ambiguous { prefix: String, matches: Vec<String> },
    #[error("session was saved by a newer mini-code (format version {0})")]
    Version(u32),
    #[error("session file is corrupt: {0}")]
    Corrupt(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Maximum preview length stored in [`SessionMeta::preview`].
pub const PREVIEW_CHARS: usize = 80;

/// Truncate a first-user-message into a single-line preview.
pub fn preview_of(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    let mut out: String = line.chars().take(PREVIEW_CHARS).collect();
    if line.chars().count() > PREVIEW_CHARS {
        out.push('…');
    }
    out
}

/// Encode a project cwd into one directory-name-safe component:
/// every char outside `[A-Za-z0-9_.-]` becomes `-`
/// (`/Users/kevin/repos/mini-code` -> `-Users-kevin-repos-mini-code`).
pub fn encode_cwd(cwd: &Path) -> String {
    cwd.display()
        .to_string()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') { c } else { '-' })
        .collect()
}

/// Process-wide salt so ids generated in one process never repeat even
/// within the same second.
static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Generate a sortable session id: `YYYYMMDD-HHMMSS-xxxx` (UTC) with a
/// 4-hex-char suffix hashed from (pid, nanos, counter). The existence check
/// against `dir` is belt-and-braces for cross-process collisions.
pub fn generate_id(dir: &Path) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let stamp = format_unix_compact(now.as_secs());
    loop {
        let mut hasher = DefaultHasher::new();
        std::process::id().hash(&mut hasher);
        now.subsec_nanos().hash(&mut hasher);
        ID_COUNTER.fetch_add(1, Ordering::Relaxed).hash(&mut hasher);
        let id = format!("{stamp}-{:04x}", hasher.finish() & 0xffff);
        if !dir.join(format!("{id}.json")).exists() {
            return id;
        }
    }
}

/// Write atomically-ish: temp file + rename, so readers never see partial
/// JSON. Last-writer-wins per session file is accepted.
pub fn save(dir: &Path, session: &SavedSession) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let json = serde_json::to_string(session).map_err(std::io::Error::other)?;
    let tmp = dir.join(format!("{}.json.tmp", session.meta.id));
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, dir.join(format!("{}.json", session.meta.id)))
}

/// Probed first so a future format yields a friendly error, not serde noise.
#[derive(Deserialize)]
struct Probe {
    version: u32,
    meta: SessionMeta,
}

fn probe(path: &Path) -> Result<Probe, StoreError> {
    let bytes = std::fs::read(path)?;
    let p: Probe =
        serde_json::from_slice(&bytes).map_err(|e| StoreError::Corrupt(e.to_string()))?;
    if p.version > FORMAT_VERSION {
        return Err(StoreError::Version(p.version));
    }
    Ok(p)
}

/// Load one session by EXACT id (use [`resolve`] for prefixes).
pub fn load(dir: &Path, id: &str) -> Result<SavedSession, StoreError> {
    let path = dir.join(format!("{id}.json"));
    if !path.exists() {
        return Err(StoreError::NotFound(id.to_string()));
    }
    probe(&path)?; // version gate with a friendly message
    let bytes = std::fs::read(&path)?;
    serde_json::from_slice(&bytes).map_err(|e| StoreError::Corrupt(e.to_string()))
}

/// All sessions in `dir`, newest `updated_unix` first (tie-break id desc).
/// Corrupt or newer-version files are skipped with a warning; a missing
/// directory is just an empty list.
pub fn list(dir: &Path) -> Vec<SessionMeta> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut metas: Vec<SessionMeta> = entries
        .filter_map(|e| {
            let path = e.ok()?.path();
            if path.extension().and_then(|x| x.to_str()) != Some("json") {
                return None; // skips `.json.tmp` mid-rename files too
            }
            match probe(&path) {
                Ok(p) => Some(p.meta),
                Err(err) => {
                    tracing::warn!(path = %path.display(), %err, "skipping unreadable session file");
                    None
                }
            }
        })
        .collect();
    metas.sort_by(|a, b| {
        b.updated_unix.cmp(&a.updated_unix).then_with(|| b.id.cmp(&a.id))
    });
    metas
}

/// Most recently updated session, if any.
pub fn latest(dir: &Path) -> Option<SessionMeta> {
    list(dir).into_iter().next()
}

/// Resolve an id or unique id-prefix to a full id (exact match wins).
pub fn resolve(dir: &Path, prefix: &str) -> Result<String, StoreError> {
    if dir.join(format!("{prefix}.json")).exists() {
        return Ok(prefix.to_string());
    }
    let matches: Vec<String> = list(dir)
        .into_iter()
        .filter(|m| m.id.starts_with(prefix))
        .map(|m| m.id)
        .collect();
    match matches.len() {
        0 => Err(StoreError::NotFound(prefix.to_string())),
        1 => Ok(matches.into_iter().next().expect("len checked")),
        _ => Err(StoreError::Ambiguous { prefix: prefix.to_string(), matches }),
    }
}

/// `YYYY-MM-DD HH:MM` (UTC) — for the TUI picker.
pub fn format_unix(secs: u64) -> String {
    let (y, mo, d, h, mi, _) = civil_from_unix(secs);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}")
}

/// `YYYYMMDD-HHMMSS` (UTC) — the id stamp.
fn format_unix_compact(secs: u64) -> String {
    let (y, mo, d, h, mi, s) = civil_from_unix(secs);
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

/// Unix seconds -> UTC civil date-time, via the standard days-from-civil
/// inverse (Howard Hinnant's algorithm); no chrono dependency.
fn civil_from_unix(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (h, mi, s) = ((rem / 3600) as u32, ((rem % 3600) / 60) as u32, (rem % 60) as u32);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097); // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d, h, mi, s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::TranscriptCell;
    use std::path::PathBuf;

    fn meta(id: &str, updated: u64) -> SessionMeta {
        SessionMeta {
            id: id.to_string(),
            created_unix: updated,
            updated_unix: updated,
            cwd: "/tmp/proj".into(),
            model: "test-model".into(),
            mode: "build".into(),
            preview: "hello".into(),
            message_count: 2,
            usage_total: TokenUsage { prompt_tokens: 10, completion_tokens: 5 },
        }
    }

    fn session(id: &str, updated: u64) -> SavedSession {
        let mut snapshot = SessionSnapshot::default();
        snapshot.transcript.push(TranscriptCell::User { text: "hello".into() });
        SavedSession {
            version: FORMAT_VERSION,
            meta: meta(id, updated),
            messages: vec![
                Message::User { content: "hello".into() },
                Message::Assistant { content: "hi".into(), tool_calls: Vec::new() },
            ],
            snapshot,
        }
    }

    #[test]
    fn encode_cwd_replaces_separators_and_specials() {
        assert_eq!(
            encode_cwd(Path::new("/Users/kevin/repos/mini-code")),
            "-Users-kevin-repos-mini-code"
        );
        assert_eq!(encode_cwd(Path::new("/tmp/my project (v2)")), "-tmp-my-project--v2-");
        // Windows-style drive + backslashes also flatten.
        assert_eq!(encode_cwd(Path::new(r"C:\code\app")), "C--code-app");
        // The kept set survives untouched.
        assert_eq!(encode_cwd(Path::new("/a/b_c.d-e")), "-a-b_c.d-e");
    }

    #[test]
    fn generate_id_has_expected_shape_and_never_collides() {
        let dir = tempfile::tempdir().unwrap();
        let a = generate_id(dir.path());
        let b = generate_id(dir.path());
        assert_ne!(a, b);
        // YYYYMMDD-HHMMSS-xxxx
        assert_eq!(a.len(), 20, "{a}");
        let parts: Vec<&str> = a.split('-').collect();
        assert_eq!(parts.len(), 3, "{a}");
        assert_eq!(parts[0].len(), 8);
        assert_eq!(parts[1].len(), 6);
        assert_eq!(parts[2].len(), 4);
        assert!(parts[0].chars().all(|c| c.is_ascii_digit()));
        assert!(parts[2].chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn save_load_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let s = session("20260609-120000-abcd", 100);
        save(dir.path(), &s).unwrap();
        let loaded = load(dir.path(), "20260609-120000-abcd").unwrap();
        assert_eq!(loaded.version, FORMAT_VERSION);
        assert_eq!(loaded.meta.preview, "hello");
        assert_eq!(loaded.messages.len(), 2);
        assert_eq!(loaded.snapshot.transcript.len(), 1);
        // No temp file left behind.
        assert!(!dir.path().join("20260609-120000-abcd.json.tmp").exists());
    }

    #[test]
    fn list_sorts_newest_first_and_skips_junk() {
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), &session("20260608-090000-aaaa", 50)).unwrap();
        save(dir.path(), &session("20260609-090000-bbbb", 200)).unwrap();
        std::fs::write(dir.path().join("garbage.json"), "{not json").unwrap();
        std::fs::write(dir.path().join("mid-write.json.tmp"), "{}").unwrap();
        let mut newer = session("20260610-090000-cccc", 300);
        newer.version = FORMAT_VERSION + 1;
        save(dir.path(), &newer).unwrap();

        let metas = list(dir.path());
        let ids: Vec<&str> = metas.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["20260609-090000-bbbb", "20260608-090000-aaaa"]);
        assert_eq!(latest(dir.path()).unwrap().id, "20260609-090000-bbbb");
    }

    #[test]
    fn list_of_missing_dir_is_empty() {
        assert!(list(&PathBuf::from("/nonexistent/mini-code-test")).is_empty());
        assert!(latest(&PathBuf::from("/nonexistent/mini-code-test")).is_none());
    }

    #[test]
    fn load_newer_version_is_friendly() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = session("20260609-120000-eeee", 100);
        s.version = FORMAT_VERSION + 1;
        save(dir.path(), &s).unwrap();
        match load(dir.path(), "20260609-120000-eeee") {
            Err(StoreError::Version(v)) => assert_eq!(v, FORMAT_VERSION + 1),
            other => panic!("expected Version error, got {other:?}"),
        }
    }

    #[test]
    fn resolve_exact_prefix_ambiguous_missing() {
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), &session("20260609-120000-aaaa", 100)).unwrap();
        save(dir.path(), &session("20260609-130000-bbbb", 200)).unwrap();

        assert_eq!(resolve(dir.path(), "20260609-120000-aaaa").unwrap(), "20260609-120000-aaaa");
        assert_eq!(resolve(dir.path(), "20260609-13").unwrap(), "20260609-130000-bbbb");
        match resolve(dir.path(), "20260609") {
            Err(StoreError::Ambiguous { matches, .. }) => assert_eq!(matches.len(), 2),
            other => panic!("expected Ambiguous, got {other:?}"),
        }
        assert!(matches!(resolve(dir.path(), "zzz"), Err(StoreError::NotFound(_))));
    }

    #[test]
    fn civil_date_conversion_matches_known_epochs() {
        assert_eq!(civil_from_unix(0), (1970, 1, 1, 0, 0, 0));
        // 2000-02-29 12:34:56 UTC (leap day) = 951827696.
        assert_eq!(civil_from_unix(951_827_696), (2000, 2, 29, 12, 34, 56));
        // 2026-06-09 00:00:00 UTC = 1780963200.
        assert_eq!(civil_from_unix(1_780_963_200), (2026, 6, 9, 0, 0, 0));
        assert_eq!(format_unix(1_780_963_200), "2026-06-09 00:00");
    }

    #[test]
    fn preview_truncates_to_first_line() {
        assert_eq!(preview_of("fix the bug\nin detail"), "fix the bug");
        let long = "x".repeat(120);
        let p = preview_of(&long);
        assert_eq!(p.chars().count(), PREVIEW_CHARS + 1);
        assert!(p.ends_with('…'));
    }
}
