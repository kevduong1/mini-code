//! Configuration types. Serde structs only — file/env/flag layering lives in
//! `mini-cli` (figment), so embedding frontends can construct these directly.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::agent::context::ContextPolicy;
use crate::prompt::PromptTemplate;
use crate::protocol::AgentId;
use crate::tool::OutputLimits;

/// One named model endpoint + its quirk knobs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelProfile {
    /// e.g. "http://localhost:11434/v1"
    pub base_url: String,
    pub model: String,
    /// Literal API key (prefer `api_key_env`).
    #[serde(default)]
    pub api_key: Option<String>,
    /// Name of the env var holding the key.
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    /// Pessimistic default — drives the context policy.
    #[serde(default = "d_context_window")]
    pub context_window: u32,
    /// false => omit `tools` from the payload; the system prompt lists tools
    /// and the text extractors carry the load.
    #[serde(default = "d_true")]
    pub native_tools: bool,
    /// Extractor chain order for this model.
    #[serde(default = "d_extractors")]
    pub extractors: Vec<String>,
    /// Send `stream_options: {"include_usage": true}` (safe everywhere;
    /// escape hatch for odd servers).
    #[serde(default = "d_true")]
    pub send_stream_options: bool,
    #[serde(default = "d_max_tool_turns")]
    pub max_tool_turns: u32,
    /// Identical (name, args) executions allowed per turn before the loop
    /// guard skips the call with a corrective nudge.
    #[serde(default = "d_loop_guard_limit")]
    pub loop_guard_limit: u32,
}

impl ModelProfile {
    /// Resolve the API key: literal wins, then `api_key_env`.
    pub fn resolve_api_key(&self) -> Option<String> {
        if let Some(k) = &self.api_key {
            return Some(k.clone());
        }
        if let Some(var) = &self.api_key_env {
            return std::env::var(var).ok();
        }
        None
    }
}

fn d_context_window() -> u32 {
    8192
}
fn d_true() -> bool {
    true
}
fn d_extractors() -> Vec<String> {
    vec!["native".into(), "xml_tag".into(), "json_block".into()]
}
fn d_max_tool_turns() -> u32 {
    24
}
fn d_loop_guard_limit() -> u32 {
    2
}

/// Fully resolved per-agent configuration (what the builder consumes).
#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub profile: ModelProfile,
    pub system_prompt: PromptTemplate,
    pub max_tool_turns: u32,
    pub context: ContextPolicy,
    pub cwd: PathBuf,
    /// Name of the mode the agent starts in.
    pub initial_mode: String,
    pub limits: OutputLimits,
    pub agent_id: AgentId,
    /// Subagent nesting depth (0 = main agent).
    pub depth: u8,
    pub max_subagent_depth: u8,
    /// Where to persist sessions (see `session_store`). None = persistence
    /// off (tests, embeds); subagents never persist regardless (depth > 0).
    pub sessions_dir: Option<PathBuf>,
}

impl AgentConfig {
    pub fn new(profile: ModelProfile, cwd: PathBuf) -> Self {
        let max_tool_turns = profile.max_tool_turns;
        Self {
            profile,
            system_prompt: PromptTemplate::default(),
            max_tool_turns,
            context: ContextPolicy::default(),
            cwd,
            initial_mode: "build".to_string(),
            limits: OutputLimits::default(),
            agent_id: AgentId::main(),
            depth: 0,
            max_subagent_depth: 2,
            sessions_dir: None,
        }
    }
}

// ---------------------------------------------------------------------------
// App-level config (what config.toml deserializes into; used by mini-cli and
// by embedding frontends that want the same file format).
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Config {
    pub default_profile: Option<String>,
    #[serde(default)]
    pub profiles: HashMap<String, ModelProfile>,
    #[serde(default)]
    pub permissions: PermissionConfig,
    /// Initial mode name (default "build").
    pub mode: Option<String>,
    /// Subagent strategy name (default "one_shot").
    pub subagent_strategy: Option<String>,
    #[serde(default)]
    pub prompt: PromptConfig,
    #[serde(default)]
    pub tools: ToolsConfig,
    /// Context-window management (elision + compaction thresholds).
    #[serde(default)]
    pub context: ContextPolicy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionConfig {
    /// "auto" | "ask" | "allowlist"
    #[serde(default = "d_policy")]
    pub policy: String,
    /// Allowlist rules like "bash(git status*)", "edit_file(src/**)".
    #[serde(default)]
    pub allow: Vec<String>,
}

impl Default for PermissionConfig {
    fn default() -> Self {
        Self { policy: d_policy(), allow: Vec::new() }
    }
}

fn d_policy() -> String {
    "ask".to_string()
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct PromptConfig {
    /// Inline template (overrides the default prompt).
    pub template: Option<String>,
    /// Or a path to a template file (inline wins).
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolsConfig {
    #[serde(default = "d_max_output_bytes")]
    pub max_output_bytes: usize,
    #[serde(default = "d_max_output_lines")]
    pub max_output_lines: usize,
    #[serde(default = "d_bash_timeout_secs")]
    pub bash_timeout_secs: u64,
    #[serde(default = "d_max_subagent_depth")]
    pub max_subagent_depth: u8,
}

impl Default for ToolsConfig {
    fn default() -> Self {
        Self {
            max_output_bytes: d_max_output_bytes(),
            max_output_lines: d_max_output_lines(),
            bash_timeout_secs: d_bash_timeout_secs(),
            max_subagent_depth: d_max_subagent_depth(),
        }
    }
}

fn d_max_output_bytes() -> usize {
    16 * 1024
}
fn d_max_output_lines() -> usize {
    400
}
fn d_bash_timeout_secs() -> u64 {
    120
}
fn d_max_subagent_depth() -> u8 {
    2
}
