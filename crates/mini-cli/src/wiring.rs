//! THE registration site. Every "implement the trait, register it here"
//! line from docs/ARCHITECTURE.md §7 lives in this file — to experiment
//! with a new mode/policy/strategy/extractor/tool, edit only here.

use std::sync::Arc;

use anyhow::{Context, bail};
use mini_core::agent::Agent;
use mini_core::config::{AgentConfig, Config, ModelProfile};
use mini_core::extractors;
use mini_core::mode::ModeRegistry;
use mini_core::modes::{BuildMode, ClassicPlanMode, ToolGatedPlanMode};
use mini_core::permission::PermissionPolicy;
use mini_core::policies::{AllowlistPolicy, AskForMutations, AutoApprove};
use mini_core::prompt::PromptTemplate;
use mini_core::subagent::{AgentSpawner, SubagentStrategy};
use mini_core::subagents::{OneShotSubagent, SupervisedSubagent};
use mini_core::tool::OutputLimits;
use mini_core::AgentHandle;
use mini_provider_openai::OpenAiProvider;
use mini_tools::{SearchIndex, builtin_tools};

pub struct Session {
    pub handle: AgentHandle,
    pub search: Option<Arc<SearchIndex>>,
    /// Mode names, for the TUI's Shift+Tab cycle.
    pub modes: Vec<String>,
    /// Session store directory (for the TUI's /resume picker).
    pub sessions_dir: Option<std::path::PathBuf>,
}

pub struct WiringOptions {
    pub initial_mode: String,
    pub strategy: String,
    pub yolo: bool,
    pub no_index: bool,
    pub cache_dir: Option<std::path::PathBuf>,
    /// Working directory for the agent; None = the process cwd.
    pub cwd: Option<std::path::PathBuf>,
    /// Session persistence dir; None = off (headless runs, tests).
    pub sessions_dir: Option<std::path::PathBuf>,
}

pub fn build_session(
    cfg: &Config,
    profile: ModelProfile,
    opts: WiringOptions,
) -> anyhow::Result<Session> {
    let cwd = match &opts.cwd {
        Some(c) => c.clone(),
        None => std::env::current_dir().context("getting cwd")?,
    };

    // --- provider ----------------------------------------------------------
    let provider = Arc::new(OpenAiProvider::new(profile.clone()));

    // --- extractor chain (per-profile order) -------------------------------
    let chain = extractors::by_names(&profile.extractors);
    if chain.is_empty() {
        bail!(
            "profile.extractors resolved to nothing; known: native, xml_tag, json_block (got {:?})",
            profile.extractors
        );
    }

    // --- search index (degrades to walkdir tools when unavailable) ---------
    let search = if opts.no_index {
        None
    } else {
        let frecency = opts.cache_dir.as_ref().map(|c| c.join("frecency"));
        match SearchIndex::start(&cwd, frecency.as_deref()) {
            Ok(idx) => Some(Arc::new(idx)),
            Err(e) => {
                tracing::warn!("fff-search index unavailable, using fallback search: {e}");
                None
            }
        }
    };

    // --- agent config -------------------------------------------------------
    let system_prompt = match (&cfg.prompt.template, &cfg.prompt.path) {
        (Some(inline), _) => PromptTemplate::new(inline.clone()),
        (None, Some(path)) => PromptTemplate::new(
            std::fs::read_to_string(path)
                .with_context(|| format!("reading prompt template {}", path.display()))?,
        ),
        (None, None) => PromptTemplate::default(),
    };
    let limits = OutputLimits {
        max_bytes: cfg.tools.max_output_bytes,
        max_lines: cfg.tools.max_output_lines,
        bash_timeout: std::time::Duration::from_secs(cfg.tools.bash_timeout_secs),
    };
    let mut agent_config = AgentConfig::new(profile.clone(), cwd);
    agent_config.system_prompt = system_prompt;
    agent_config.limits = limits;
    agent_config.initial_mode = opts.initial_mode.clone();
    agent_config.max_subagent_depth = cfg.tools.max_subagent_depth;
    agent_config.context = cfg.context.clone();

    // --- subagents: base tools (no spawn_agent) feed the spawner ------------
    let base_tools = builtin_tools(search.clone(), None);
    let spawner = AgentSpawner::new(
        provider.clone(),
        base_tools,
        chain.clone(),
        agent_config.clone(),
        cfg.tools.max_subagent_depth,
    );
    let strategy: Arc<dyn SubagentStrategy> = match opts.strategy.as_str() {
        "one_shot" => Arc::new(OneShotSubagent),
        "supervised" => Arc::new(SupervisedSubagent),
        other => bail!("unknown subagent strategy '{other}' (known: one_shot, supervised)"),
    };

    // Set AFTER the spawner cloned agent_config: subagent base configs never
    // see the store (the runner's depth guard is the backstop).
    agent_config.sessions_dir = opts.sessions_dir.clone();

    // --- tools ---------------------------------------------------------------
    let tools = builtin_tools(search.clone(), Some((strategy, spawner)));

    // --- modes ---------------------------------------------------------------
    let mut modes = ModeRegistry::new();
    modes.register(Arc::new(BuildMode));
    modes.register(Arc::new(ClassicPlanMode));
    modes.register(Arc::new(ToolGatedPlanMode::new()));
    let mode_names = modes.names();
    if modes.get(&opts.initial_mode).is_none() {
        bail!("unknown mode '{}' (known: {})", opts.initial_mode, mode_names.join(", "));
    }

    // --- permissions ----------------------------------------------------------
    let permissions: Arc<dyn PermissionPolicy> = if opts.yolo {
        Arc::new(AutoApprove)
    } else {
        match cfg.permissions.policy.as_str() {
            "auto" => Arc::new(AutoApprove),
            "ask" => Arc::new(AskForMutations::new()),
            "allowlist" => Arc::new(
                AllowlistPolicy::parse(&cfg.permissions.allow)
                    .map_err(|e| anyhow::anyhow!("bad permissions.allow rule: {e}"))?,
            ),
            other => bail!("unknown permissions.policy '{other}' (known: auto, ask, allowlist)"),
        }
    };

    // --- build + spawn ---------------------------------------------------------
    let agent = Agent::builder()
        .provider(provider)
        .tools(tools)
        .modes(modes)
        .permissions(permissions)
        .extractors(chain)
        .config(agent_config)
        .build()
        .context("building agent")?;

    Ok(Session {
        handle: agent.spawn(),
        search,
        modes: mode_names,
        sessions_dir: opts.sessions_dir,
    })
}
