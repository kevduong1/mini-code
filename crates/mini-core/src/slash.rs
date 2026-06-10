//! Slash commands: shared input parsing for frontends. The TUI is the first
//! caller; any embedding frontend gets identical behavior by routing user
//! input through [`parse`] before sending it to the agent.
//!
//! Plain functions and a const table (anti-indirection ledger). The protocol
//! stays serde-only — this module just maps text to [`AgentCommand`]s.
//!
//! Parse rules:
//! - input must start with `/` after trimming; anything else is [`Text`];
//! - the first whitespace-delimited token is the command name;
//! - a first token containing a second `/` (e.g. `/usr/bin/ls`) is treated
//!   as a path, not a command → [`Text`];
//! - unknown commands become a frontend-local error ([`Local`]) so a typo
//!   never pollutes the model's context.
//!
//! [`Text`]: SlashOutcome::Text
//! [`Local`]: SlashOutcome::Local

use crate::protocol::AgentCommand;

/// One entry in the command table (drives parsing, /help, and TUI hints).
pub struct SlashSpec {
    pub name: &'static str,
    pub usage: &'static str,
    pub describe: &'static str,
}

pub const COMMANDS: &[SlashSpec] = &[
    SlashSpec { name: "new", usage: "/new", describe: "clear the session and start fresh" },
    SlashSpec { name: "compact", usage: "/compact", describe: "summarize older context" },
    SlashSpec { name: "resume", usage: "/resume [id]", describe: "resume a saved session (no id: pick)" },
    SlashSpec { name: "help", usage: "/help", describe: "list commands" },
    SlashSpec { name: "quit", usage: "/quit", describe: "exit" },
];

/// What a submitted input line means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashOutcome {
    /// Not a command: send as a normal `UserMessage`.
    Text,
    /// A structured command for the agent.
    Command(AgentCommand),
    /// Frontend-local output (/help, usage errors); nothing reaches the agent.
    Local(String),
    /// Bare `/resume`: the frontend should let the user pick a saved session
    /// (the TUI opens a picker over `session_store::list`); a frontend
    /// without one may answer with a usage hint.
    PickSession,
    /// The frontend should exit its session (/quit).
    Quit,
}

/// Classify one submitted input line.
pub fn parse(input: &str) -> SlashOutcome {
    let trimmed = input.trim();
    let Some(rest) = trimmed.strip_prefix('/') else {
        return SlashOutcome::Text;
    };
    let token = rest.split_whitespace().next().unwrap_or("");
    // "/usr/bin/ls" or a bare "/" is a path or plain text, not a command.
    if token.is_empty() || token.contains('/') {
        return SlashOutcome::Text;
    }
    match token {
        "new" => SlashOutcome::Command(AgentCommand::NewSession),
        "compact" => SlashOutcome::Command(AgentCommand::Compact),
        "resume" => match rest.split_whitespace().nth(1) {
            Some(id) => SlashOutcome::Command(AgentCommand::ResumeSession { id: id.to_string() }),
            None => SlashOutcome::PickSession,
        },
        "help" => SlashOutcome::Local(help_text()),
        "quit" => SlashOutcome::Quit,
        other => SlashOutcome::Local(format!("unknown command '/{other}' — try /help")),
    }
}

/// Commands whose name starts with `prefix` (for a TUI hint line).
/// `prefix` is the part after the `/`; empty matches everything.
pub fn matching(prefix: &str) -> Vec<&'static SlashSpec> {
    COMMANDS.iter().filter(|c| c.name.starts_with(prefix)).collect()
}

/// Human-readable command list, built from [`COMMANDS`].
pub fn help_text() -> String {
    let mut out = String::from("commands:");
    for c in COMMANDS {
        out.push_str(&format!("\n  {:<10} {}", c.usage, c.describe));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_passes_through() {
        assert_eq!(parse("fix the bug"), SlashOutcome::Text);
        assert_eq!(parse(""), SlashOutcome::Text);
        assert_eq!(parse("  hello /new"), SlashOutcome::Text);
    }

    #[test]
    fn paths_are_not_commands() {
        assert_eq!(parse("/usr/bin/ls"), SlashOutcome::Text);
        assert_eq!(parse("/src/main.rs is broken"), SlashOutcome::Text);
        assert_eq!(parse("/"), SlashOutcome::Text);
    }

    #[test]
    fn known_commands_map_to_agent_commands() {
        assert_eq!(parse("/new"), SlashOutcome::Command(AgentCommand::NewSession));
        assert_eq!(parse("/compact"), SlashOutcome::Command(AgentCommand::Compact));
        // Leading/trailing whitespace is tolerated.
        assert_eq!(parse("  /new  "), SlashOutcome::Command(AgentCommand::NewSession));
    }

    #[test]
    fn quit_is_frontend_local() {
        assert_eq!(parse("/quit"), SlashOutcome::Quit);
    }

    #[test]
    fn resume_with_id_is_a_command_and_bare_resume_picks() {
        assert_eq!(
            parse("/resume 20260609-120000-abcd"),
            SlashOutcome::Command(AgentCommand::ResumeSession {
                id: "20260609-120000-abcd".to_string()
            })
        );
        assert_eq!(parse("/resume"), SlashOutcome::PickSession);
        assert_eq!(parse("  /resume  "), SlashOutcome::PickSession);
    }

    #[test]
    fn help_lists_every_command() {
        let SlashOutcome::Local(help) = parse("/help") else {
            panic!("expected Local");
        };
        for c in COMMANDS {
            assert!(help.contains(c.usage), "missing {} in {help}", c.usage);
        }
    }

    #[test]
    fn unknown_command_is_local_error() {
        let SlashOutcome::Local(msg) = parse("/typo") else {
            panic!("expected Local");
        };
        assert!(msg.contains("'/typo'"), "{msg}");
        assert!(msg.contains("/help"), "{msg}");
    }

    #[test]
    fn trailing_arguments_are_ignored_for_argless_commands() {
        // Argless commands tolerate (and ignore) trailing words.
        assert_eq!(parse("/new please"), SlashOutcome::Command(AgentCommand::NewSession));
    }

    #[test]
    fn matching_filters_by_prefix() {
        let hits = matching("c");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "compact");
        assert_eq!(matching("").len(), COMMANDS.len());
        assert!(matching("zzz").is_empty());
    }
}
