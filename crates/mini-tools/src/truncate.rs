//! Shared output shaping. (WP5)
//!
//! Contract:
//! - `shape(text, limits, bias) -> (String, bool /*truncated*/)`
//! - enforce BOTH `limits.max_bytes` and `limits.max_lines`;
//! - `Bias::Head`: keep the head, then `\n… [truncated: N more lines]`;
//! - `Bias::Tail` (bash): keep the FIRST ~10 lines AND the tail, with
//!   `\n… [truncated: N lines elided] …\n` between — errors live at the
//!   end, context at the start;
//! - never split a UTF-8 codepoint; clip individual lines at 2000 chars.

use mini_core::tool::OutputLimits;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bias {
    Head,
    Tail,
}

pub fn shape(text: &str, limits: &OutputLimits, bias: Bias) -> (String, bool) {
    let _ = (text, limits, bias);
    unimplemented!("WP5: output shaping")
}
