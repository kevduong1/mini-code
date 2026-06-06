//! mini-code CLI. (WP9 — wired by the integrator after all packages land.)
//!
//! - clap flags: --profile, --model, --base-url, --api-key-env, --mode,
//!   --yolo, --prompt/-p (headless one-shot), --config, --no-index.
//! - figment layering: defaults -> ~/.config/mini-code/config.toml ->
//!   ./.mini-code.toml -> MINI_CODE_* env -> flags.
//! - wiring.rs: THE registration site (provider, tools, search index,
//!   modes, policies, strategies, extractors).
//! - tracing to a file (the TUI owns the terminal).
//! - -p: run_to_completion, print final text, exit 0/1.

fn main() {
    eprintln!("mini-code: not wired yet (WP9)");
    std::process::exit(2);
}
