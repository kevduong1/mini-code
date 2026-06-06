//! The Tool abstraction and registry.
//!
//! Small-model discipline: one-sentence descriptions, flat schemas
//! (string/integer/boolean only, ≤4 params), compact truncated outputs.
//! The registry coerces argument types against the schema before dispatch
//! ("42" -> 42), and turns every failure into corrective tool-result text
//! the model can react to.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::agent::handle::EventSink;
use crate::types::ToolCall;

/// What the model sees. `parameters` is a JSON Schema object — keep it flat.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    /// ONE sentence. These land in model context on every request.
    pub description: String,
    pub parameters: serde_json::Value,
}

/// Coarse effect classification used by modes and permission policies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolEffect {
    ReadOnly,
    Mutating,
    Execute,
}

/// Per-call execution context handed to tools.
#[derive(Clone)]
pub struct ToolCtx {
    pub cwd: PathBuf,
    pub call_id: String,
    pub cancel: CancellationToken,
    /// Emit `ToolCallProgress` for live output (e.g. bash tail).
    pub events: EventSink,
    /// Subagent nesting depth of the calling agent (0 = main).
    pub depth: u8,
    pub limits: OutputLimits,
}

#[derive(Debug, Clone, Copy)]
pub struct OutputLimits {
    pub max_bytes: usize,
    pub max_lines: usize,
    pub bash_timeout: Duration,
}

impl Default for OutputLimits {
    fn default() -> Self {
        Self {
            max_bytes: 16 * 1024,
            max_lines: 400,
            bash_timeout: Duration::from_secs(120),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
    pub truncated: bool,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self { content: content.into(), is_error: false, truncated: false }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self { content: content.into(), is_error: true, truncated: false }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("timed out after {0:?}")]
    Timeout(Duration),
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Other(String),
}

#[async_trait::async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;

    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }

    /// Execute with already-validated/coerced args. Prefer returning
    /// `ToolOutput { is_error: true, .. }` with a corrective message over
    /// `Err` — `Err` is for infrastructure failures.
    async fn run(&self, args: serde_json::Value, ctx: &ToolCtx) -> Result<ToolOutput, ToolError>;
}

/// Insertion-ordered tool registry (order = order advertised to the model).
#[derive(Default, Clone)]
pub struct ToolRegistry {
    tools: IndexMap<String, Arc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) -> &mut Self {
        self.tools.insert(tool.spec().name, tool);
        self
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.values().map(|t| t.spec()).collect()
    }

    pub fn names(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// Keep only the named tools (silently skips unknown names).
    pub fn subset(&self, names: &[&str]) -> ToolRegistry {
        let mut out = ToolRegistry::new();
        for name in names {
            if let Some(t) = self.tools.get(*name) {
                out.tools.insert((*name).to_string(), t.clone());
            }
        }
        out
    }

    pub fn filter(&self, f: impl Fn(&dyn Tool) -> bool) -> ToolRegistry {
        let mut out = ToolRegistry::new();
        for (name, t) in &self.tools {
            if f(t.as_ref()) {
                out.tools.insert(name.clone(), t.clone());
            }
        }
        out
    }

    /// Validate + coerce args against the tool's schema, then run it.
    /// Every failure mode returns a corrective `ToolOutput` — never panics,
    /// never loses the turn.
    pub async fn dispatch(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolOutput {
        let Some(tool) = self.get(&call.name) else {
            return ToolOutput::error(format!(
                "Unknown tool '{}'. Available tools: {}",
                call.name,
                self.names().join(", ")
            ));
        };
        let spec = tool.spec();
        let mut args = call.arguments.clone();
        if let Err(msg) = coerce_args(&mut args, &spec.parameters) {
            return ToolOutput::error(format!(
                "Invalid arguments for {}: {}. Schema: {}",
                call.name, msg, spec.parameters
            ));
        }
        match tool.run(args, ctx).await {
            Ok(out) => out,
            Err(e) => ToolOutput::error(format!("{} failed: {e}", call.name)),
        }
    }
}

/// Coerce `args` in place against a flat JSON Schema: parse stringified
/// numbers/bools, stringify scalar values for string params, check required
/// fields. Returns a model-readable message on failure.
pub fn coerce_args(args: &mut serde_json::Value, schema: &serde_json::Value) -> Result<(), String> {
    use serde_json::Value;

    if args.is_null() {
        *args = Value::Object(serde_json::Map::new());
    }
    let Value::Object(map) = args else {
        return Err(format!("expected a JSON object, got {args}"));
    };

    let props = schema.get("properties").and_then(|p| p.as_object());
    if let Some(props) = props {
        for (key, prop) in props {
            let Some(val) = map.get_mut(key) else { continue };
            let ty = prop.get("type").and_then(|t| t.as_str()).unwrap_or("string");
            match (ty, &*val) {
                ("integer", Value::String(s)) => {
                    let s = s.trim();
                    match s.parse::<i64>() {
                        Ok(n) => *val = Value::from(n),
                        Err(_) => return Err(format!("'{key}' must be an integer, got \"{s}\"")),
                    }
                }
                ("integer", Value::Number(n)) if !n.is_i64() && !n.is_u64() => {
                    // Float like 5.0 from a sloppy model: truncate.
                    match n.as_f64() {
                        Some(f) if f.fract() == 0.0 => *val = Value::from(f as i64),
                        _ => return Err(format!("'{key}' must be an integer, got {n}")),
                    }
                }
                ("number", Value::String(s)) => {
                    let s = s.trim();
                    match s.parse::<f64>() {
                        Ok(n) => *val = serde_json::json!(n),
                        Err(_) => return Err(format!("'{key}' must be a number, got \"{s}\"")),
                    }
                }
                ("boolean", Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
                    "true" | "yes" | "1" => *val = Value::Bool(true),
                    "false" | "no" | "0" => *val = Value::Bool(false),
                    other => return Err(format!("'{key}' must be a boolean, got \"{other}\"")),
                },
                ("string", Value::Number(n)) => *val = Value::String(n.to_string()),
                ("string", Value::Bool(b)) => *val = Value::String(b.to_string()),
                _ => {}
            }
        }
    }

    if let Some(required) = schema.get("required").and_then(|r| r.as_array()) {
        for req in required {
            if let Some(name) = req.as_str()
                && !map.contains_key(name)
            {
                return Err(format!("missing required parameter '{name}'"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "offset": {"type": "integer"},
                "all": {"type": "boolean"}
            },
            "required": ["path"]
        })
    }

    #[test]
    fn coerces_stringified_scalars() {
        let mut args = json!({"path": "a.rs", "offset": "42", "all": "true"});
        coerce_args(&mut args, &schema()).unwrap();
        assert_eq!(args, json!({"path": "a.rs", "offset": 42, "all": true}));
    }

    #[test]
    fn coerces_float_integer_and_numeric_string_param() {
        let mut args = json!({"path": 5, "offset": 7.0});
        coerce_args(&mut args, &schema()).unwrap();
        assert_eq!(args, json!({"path": "5", "offset": 7}));
    }

    #[test]
    fn missing_required_is_reported() {
        let mut args = json!({"offset": 1});
        let err = coerce_args(&mut args, &schema()).unwrap_err();
        assert!(err.contains("'path'"), "{err}");
    }

    #[test]
    fn null_args_become_empty_object() {
        let mut args = serde_json::Value::Null;
        let err = coerce_args(&mut args, &schema()).unwrap_err();
        assert!(err.contains("'path'"));
    }
}
