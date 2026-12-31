//! HashHeater core: sensors, heat physics and the room model.
//!
//! UIs (GUI, web, TUI) never compute anything themselves — they only show
//! what the core produces.

/// Version with the git commit it was built from, e.g. `0.1.0 (d5fde46)`.
pub const VERSION: &str = env!("HASHHEATER_VERSION");

pub mod config;
pub mod fleet_sync;
pub mod heat;
pub mod physics;
pub mod sensors;
pub mod snapshot;
pub mod storage;
pub mod weather;
pub mod workload;
