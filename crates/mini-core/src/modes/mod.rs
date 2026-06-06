//! Built-in modes. `BuildMode` is the all-defaults workhorse; the two plan
//! modes are deliberately different implementations of the same experiment
//! (living proof the `Mode` abstraction carries plan-mode research).

mod build;
mod plan_classic;
mod plan_toolgated;

pub use build::BuildMode;
pub use plan_classic::ClassicPlanMode;
pub use plan_toolgated::ToolGatedPlanMode;
