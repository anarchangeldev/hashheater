//! HashHeater core: sensors, heat physics and the room model.
//!
//! UIs (GUI, web, TUI) never compute anything themselves — they only show
//! what the core produces.

/// Version with the git commit it was built from, e.g. `0.1.0 (d5fde46)`.
pub const VERSION: &str = env!("HASHHEATER_VERSION");

/// Where the app or `serve` answers unless told otherwise.
pub const DEFAULT_PORT: u16 = 7878;

/// The wall clock, in seconds since 1970.
pub fn unix_now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

pub mod config;
pub mod heat;
pub mod physics;
pub mod room;
pub mod sensors;
pub mod settings;
pub mod smart;
pub mod snapshot;
pub mod storage;
pub mod weather;
pub mod workload;
