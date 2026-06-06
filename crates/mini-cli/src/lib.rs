//! mini-cli as a library: config loading + the stock wiring. The binary is
//! a thin shell over this; integration tests and embedders that want the
//! default registration set use it directly.

pub mod cli;
pub mod config_load;
pub mod logging;
pub mod wiring;
