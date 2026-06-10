//! mini-code: a coding agent harness tuned for small models.

use anyhow::Context;
use clap::Parser;
use mini_cli::{cli, config_load, logging, wiring};
use mini_core::{AgentCommand, TurnEndReason, session_store};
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

    if cli.resume.is_some() && cli.prompt.is_some() {
        anyhow::bail!("--resume requires interactive mode (drop --prompt)");
    }
    // Headless one-shots don't persist (they would litter single-turn
    // sessions, mirroring the yolo-for---prompt precedent below).
    let sessions_dir = if cli.prompt.is_some() {
        None
    } else {
        config_load::sessions_dir(&std::env::current_dir()?)
    };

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
        sessions_dir: sessions_dir.clone(),
    };
    let session = wiring::build_session(&cfg, profile, opts)?;

    // --resume: resolve before entering the alternate screen so a bad id is
    // a friendly CLI error, then let the runner restore the session (the TUI
    // folds the SessionResumed event whether it lands before or after its
    // initial snapshot).
    if let Some(resume) = &cli.resume {
        let dir = sessions_dir
            .as_ref()
            .context("cannot resolve the session store (HOME unset)")?;
        let id = match resume {
            Some(prefix) => session_store::resolve(dir, prefix)
                .with_context(|| format!("--resume {prefix}"))?,
            None => session_store::latest(dir)
                .map(|m| m.id)
                .context("no saved sessions for this project")?,
        };
        session.handle.commands.send(AgentCommand::ResumeSession { id }).await?;
    }

    let result = match &cli.prompt {
        Some(prompt) => headless(&session, prompt.clone()).await,
        None => mini_tui::run(session.handle.clone(), mini_tui::TuiOptions {
            modes: session.modes.clone(),
            sessions_dir: session.sessions_dir.clone(),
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
