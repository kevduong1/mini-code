//! Built-in subagent strategies — two deliberately different designs as
//! living proof the `SubagentStrategy` abstraction carries experimentation.

mod one_shot;
mod supervised;

pub use one_shot::OneShotSubagent;
pub use supervised::SupervisedSubagent;
