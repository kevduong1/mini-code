//! The default mode: every tool available, no gating, no transitions.

use crate::mode::Mode;

pub struct BuildMode;

impl Mode for BuildMode {
    fn name(&self) -> &str {
        "build"
    }
}
