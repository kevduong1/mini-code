//! mini-code: a coding agent harness tuned for small models.

use clap::Parser;
use mini_cli::{cli, config_load, logging, wiring};
use mini_core::TurnEndReason;
use tokio_util::sync::CancellationToken;

fn main() -> anyhow::Result<()> {
    let cli = cli::Cli::parse();
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(run(cli))
}

async fn run(cli: cli::Cli) -> anyhow::Result<()> {
    let cache = config_load::cache_dir();
    let log_path = logging::init(cache.clone())?;
    if let Some(p) = &log_path {
        tracing::info!("mini-code starting; logging to {}", p.display());
    }

    let cfg = config_load::load(&cli)?;
    let profile = config_load::resolve_profile(&cfg, &cli)?;
    tracing::info!(model = %profile.model, base_url = %profile.base_url, "profile resolved");

    let opts = wiring::WiringOptions {
        initial_mode: cli
            .mode
            .clone()
            .or_else(|| cfg.mode.clone())
            .unwrap_or_else(|| "build".to_string()),
        strategy: cli
            .strategy
            .clone()
            .or_else(|| cfg.subagent_strategy.clone())
            .unwrap_or_else(|| "one_shot".to_string()),
        // Headless runs cannot answer approval prompts — auto-approve there.
        yolo: cli.yolo || cli.prompt.is_some(),
        no_index: cli.no_index,
        cache_dir: cache,
        cwd: None,
    };
    let session = wiring::build_session(&cfg, profile, opts)?;

    let result = match &cli.prompt {
        Some(prompt) => headless(&session, prompt.clone()).await,
        None => mini_tui::run(session.handle.clone(), mini_tui::TuiOptions {
            modes: session.modes.clone(),
        })
        .await
        .map_err(Into::into),
    };

    // Orderly teardown on every path: stop the agent FIRST so no in-flight
    // tool can run a search against an index whose background threads we are
    // about to stop, THEN shut the search index down.
    let _ = session.handle.shutdown().await;
    if let Some(search) = &session.search {
        search.shutdown();
    }
    result
}

/// One-shot mode: run a single turn, print the final answer to stdout,
/// exit 0 on success / 1 otherwise. This is also the embeddability smoke
/// test — it drives the agent purely through the public handle.
async fn headless(session: &wiring::Session, prompt: String) -> anyhow::Result<()> {
    let cancel = CancellationToken::new();
    let ctrl_c = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            ctrl_c.cancel();
        }
    });

    let outcome = session.handle.run_to_completion(prompt, cancel).await?;
    println!("{}", outcome.final_text);
    tracing::info!(
        prompt_tokens = outcome.usage.prompt_tokens,
        completion_tokens = outcome.usage.completion_tokens,
        reason = ?outcome.reason,
        "headless turn finished"
    );
    match outcome.reason {
        TurnEndReason::Completed => Ok(()),
        other => {
            anyhow::bail!("turn ended with {other:?}");
        }
    }
}
