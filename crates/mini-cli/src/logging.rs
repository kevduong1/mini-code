//! File-based tracing — the TUI owns the terminal, so logs never touch it.

use std::path::PathBuf;

use anyhow::Context;
use tracing_subscriber::EnvFilter;

/// Initialize tracing to `<cache>/logs/mini-code.log`. Filter via
/// MINI_CODE_LOG (fallback RUST_LOG, default "info"). Returns the log path.
pub fn init(cache_dir: Option<PathBuf>) -> anyhow::Result<Option<PathBuf>> {
    let Some(cache) = cache_dir else {
        // No home dir (odd container) — run silent rather than fail.
        return Ok(None);
    };
    let dir = cache.join("logs");
    std::fs::create_dir_all(&dir).context("creating log dir")?;
    let path = dir.join("mini-code.log");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .context("opening log file")?;

    let filter = EnvFilter::try_from_env("MINI_CODE_LOG")
        .or_else(|_| EnvFilter::try_from_default_env())
        .unwrap_or_else(|_| EnvFilter::new("info"));

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(file)
        .with_ansi(false)
        .init();
    Ok(Some(path))
}
