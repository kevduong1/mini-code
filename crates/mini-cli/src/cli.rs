//! Command-line interface.

use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "mini-code",
    about = "A coding agent harness tuned for small models",
    version
)]
pub struct Cli {
    /// Named profile from config (default: config's default_profile).
    #[arg(long)]
    pub profile: Option<String>,

    /// Model name (overrides the profile).
    #[arg(long, short = 'm')]
    pub model: Option<String>,

    /// OpenAI-compatible endpoint base URL, e.g. http://localhost:11434/v1.
    #[arg(long)]
    pub base_url: Option<String>,

    /// Env var NAME holding the API key (overrides the profile).
    #[arg(long)]
    pub api_key_env: Option<String>,

    /// Initial mode (build | plan | plan_toolgated | a registered custom).
    #[arg(long)]
    pub mode: Option<String>,

    /// Subagent strategy (one_shot | supervised).
    #[arg(long)]
    pub strategy: Option<String>,

    /// Auto-approve every tool call (permissions policy "auto").
    #[arg(long)]
    pub yolo: bool,

    /// Headless one-shot: run this prompt, print the final answer, exit.
    #[arg(long, short = 'p')]
    pub prompt: Option<String>,

    /// Resume a saved session: bare = the latest for this project, or a
    /// session id (a unique prefix works).
    #[arg(long, value_name = "ID", num_args = 0..=1)]
    pub resume: Option<Option<String>>,

    /// Extra config file (highest-precedence file layer).
    #[arg(long)]
    pub config: Option<std::path::PathBuf>,

    /// Skip the fff-search index (find/grep degrade to walkdir).
    #[arg(long)]
    pub no_index: bool,
}
