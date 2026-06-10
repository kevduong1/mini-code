//! Config layering: defaults -> global file -> project file -> --config file
//! -> MINI_CODE_* env -> CLI flags. Produces a resolved `(Config,
//! ModelProfile)` pair.

use anyhow::{Context, bail};
use figment::Figment;
use figment::providers::{Env, Format, Serialized, Toml};
use mini_core::config::{Config, ModelProfile};

use crate::cli::Cli;

pub const DEFAULT_BASE_URL: &str = "http://localhost:11434/v1";

/// Global config path: ~/.config/mini-code/config.toml (platform-adjusted).
pub fn global_config_path() -> Option<std::path::PathBuf> {
    directories::ProjectDirs::from("", "", "mini-code")
        .map(|d| d.config_dir().join("config.toml"))
}

/// Cache dir for the frecency LMDB + logs.
pub fn cache_dir() -> Option<std::path::PathBuf> {
    directories::ProjectDirs::from("", "", "mini-code").map(|d| d.cache_dir().to_path_buf())
}

/// `~/.mini-code` — the session store root (a deliberate dotdir, NOT the
/// `directories` config/cache paths, so saved sessions are easy to find).
pub fn mini_code_home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(|h| std::path::PathBuf::from(h).join(".mini-code"))
}

/// `~/.mini-code/project/{encoded-cwd}/sessions` for one project dir.
pub fn sessions_dir(cwd: &std::path::Path) -> Option<std::path::PathBuf> {
    mini_code_home()
        .map(|h| h.join("project").join(mini_core::session_store::encode_cwd(cwd)).join("sessions"))
}

pub fn load(cli: &Cli) -> anyhow::Result<Config> {
    let mut fig = Figment::from(Serialized::defaults(Config::default()));
    if let Some(global) = global_config_path() {
        fig = fig.merge(Toml::file(global));
    }
    fig = fig.merge(Toml::file(".mini-code.toml"));
    if let Some(extra) = &cli.config {
        if !extra.exists() {
            bail!("config file {} does not exist", extra.display());
        }
        fig = fig.merge(Toml::file(extra));
    }
    fig = fig.merge(Env::prefixed("MINI_CODE_").split("__"));
    fig.extract().context("invalid configuration")
}

/// Pick + override the model profile from config and flags.
pub fn resolve_profile(cfg: &Config, cli: &Cli) -> anyhow::Result<ModelProfile> {
    let named = match (&cli.profile, &cfg.default_profile) {
        (Some(name), _) => Some(
            cfg.profiles
                .get(name)
                .cloned()
                .with_context(|| format!(
                    "profile '{name}' not found; configured profiles: {}",
                    profile_names(cfg)
                ))?,
        ),
        (None, Some(name)) => Some(cfg.profiles.get(name).cloned().with_context(|| {
            format!(
                "default_profile '{name}' not found; configured profiles: {}",
                profile_names(cfg)
            )
        })?),
        (None, None) => {
            // Single configured profile? Use it. Otherwise fall through to
            // flag-built (or error below).
            if cfg.profiles.len() == 1 {
                cfg.profiles.values().next().cloned()
            } else {
                None
            }
        }
    };

    let mut profile = match (named, &cli.model) {
        (Some(p), _) => p,
        (None, Some(model)) => {
            // Ad-hoc profile from flags alone.
            serde_json::from_value(serde_json::json!({
                "base_url": cli.base_url.clone().unwrap_or_else(|| DEFAULT_BASE_URL.to_string()),
                "model": model,
            }))
            .expect("ad-hoc profile")
        }
        (None, None) => bail!(
            "no model configured. Either pass --model (and --base-url), or add a profile to {}:\n\n\
             [profiles.local]\n\
             base_url = \"{}\"\n\
             model = \"qwen2.5-coder:7b\"\n\n\
             default_profile = \"local\"",
            global_config_path()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "~/.config/mini-code/config.toml".into()),
            DEFAULT_BASE_URL,
        ),
    };

    // Flag overrides win over the named profile.
    if let Some(model) = &cli.model {
        profile.model = model.clone();
    }
    if let Some(base_url) = &cli.base_url {
        profile.base_url = base_url.clone();
    }
    if let Some(env) = &cli.api_key_env {
        profile.api_key_env = Some(env.clone());
    }
    Ok(profile)
}

fn profile_names(cfg: &Config) -> String {
    if cfg.profiles.is_empty() {
        "(none)".to_string()
    } else {
        let mut names: Vec<_> = cfg.profiles.keys().cloned().collect();
        names.sort();
        names.join(", ")
    }
}
