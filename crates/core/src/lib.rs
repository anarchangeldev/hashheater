//! HashHeater core: sensors, heat physics and the room model.
//!
//! UIs (GUI, web, TUI) never compute anything themselves — they only show
//! what the core produces.

pub mod config;
pub mod heat;
pub mod physics;
pub mod sensors;
pub mod snapshot;
pub mod storage;
