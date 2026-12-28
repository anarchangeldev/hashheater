//! The one message every UI renders. Mirrors `ui/src/lib/types.ts`.

use crate::config::Config;
use crate::heat::{self, HeatSummary, RoomForecast};
use crate::sensors::{DeviceSample, ProviderStatus};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct RoomState {
    pub width_m: f64,
    pub length_m: f64,
    pub height_m: f64,
    pub current_c: f64,
    pub target_c: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    /// Unix seconds.
    pub ts: f64,
    /// True when running on simulated hardware.
    pub demo: bool,
    /// HashHeater version incl. commit, e.g. `0.1.0 (d5fde46)`.
    pub version: &'static str,
    pub devices: Vec<DeviceSample>,
    pub providers: Vec<ProviderStatus>,
    pub heat: HeatSummary,
    pub room: RoomState,
    pub forecast: RoomForecast,
}

impl Snapshot {
    /// `room_c` is the current room temperature: measured if a thermometer
    /// is available, otherwise the model's own estimate.
    pub fn build(
        ts: f64,
        demo: bool,
        devices: Vec<DeviceSample>,
        providers: Vec<ProviderStatus>,
        config: &Config,
        room_c: f64,
    ) -> Self {
        let heat = heat::summarize(&devices, &config.heat);
        let r = &config.room;
        let forecast = heat::forecast(&r.model(), room_c, r.base_c, heat.heat_w.value, r.target_c);
        Self {
            ts,
            demo,
            version: crate::VERSION,
            devices,
            providers,
            heat,
            room: RoomState {
                width_m: r.geometry.width_m,
                length_m: r.geometry.length_m,
                height_m: r.geometry.height_m,
                current_c: room_c,
                target_c: r.target_c,
            },
            forecast,
        }
    }
}
