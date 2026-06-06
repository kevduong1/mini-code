//! The system prompt. Deliberately tiny — small models degrade with long
//! prompts — and templated with plain `{var}` substitution only.

/// The entire default system prompt. ~70 tokens.
pub const DEFAULT_SYSTEM_PROMPT: &str = "\
You are mini-code, a coding agent working in {cwd} ({os}).
Use the available tools to inspect and change files. Call ONE tool at a time and wait for its result.
Read a file before editing it. Never invent file contents or paths.
When the task is complete, reply with a short summary and no tool calls.
Be concise.
{mode_fragment}";

#[derive(Debug, Clone)]
pub struct PromptTemplate {
    template: String,
}

impl Default for PromptTemplate {
    fn default() -> Self {
        Self { template: DEFAULT_SYSTEM_PROMPT.to_string() }
    }
}

impl PromptTemplate {
    pub fn new(template: impl Into<String>) -> Self {
        Self { template: template.into() }
    }

    pub fn template(&self) -> &str {
        &self.template
    }

    /// Replace each `{key}` with its value; unknown placeholders are left
    /// untouched. Collapses the blank line a substituted-empty `{var}` on its
    /// own line would leave behind.
    pub fn render(&self, vars: &[(&str, &str)]) -> String {
        let mut out = self.template.clone();
        for (key, value) in vars {
            out = out.replace(&format!("{{{key}}}"), value);
        }
        // Tidy: trim trailing whitespace/newlines left by empty fragments.
        while out.ends_with(['\n', ' ', '\t']) {
            out.pop();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_vars_and_trims() {
        let p = PromptTemplate::new("hi {name} in {cwd}\n{mode_fragment}");
        let out = p.render(&[("name", "kevin"), ("cwd", "/tmp"), ("mode_fragment", "")]);
        assert_eq!(out, "hi kevin in /tmp");
    }

    #[test]
    fn unknown_placeholders_survive() {
        let p = PromptTemplate::new("a {unknown} b");
        assert_eq!(p.render(&[]), "a {unknown} b");
    }

    #[test]
    fn default_prompt_is_short() {
        // Guardrail: the default prompt must stay tiny for small models.
        assert!(DEFAULT_SYSTEM_PROMPT.len() < 600, "system prompt crept up");
    }
}
