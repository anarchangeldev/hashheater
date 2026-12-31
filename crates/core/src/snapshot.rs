//! The one message every UI renders. Mirrors `ui/src/lib/types.ts`.

use crate::config::{Config, HeatSource, Hints, RoomActivity};
use crate::heat::{self, HeatSummary, RoomForecast};
use crate::sensors::{DeviceSample, ProviderStatus};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct RoomState {
    /// The room's name; empty when it isn't named.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// This machine isn't in a heated room right now.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub away: bool,
    /// Other machines of the fleet in the same room, whose heat is counted.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<RoomPeer>,
    /// The estimate is a guess: HashHeater was off or asleep this many
    /// hours since the last correction.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uncertain_after_h: Option<f64>,
    /// How far off `current_c` may be, K (nine times out of ten within it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doubt_c: Option<f64>,
    /// A 📍 correction now would teach the model something.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ask_correction: bool,
    /// Outdoor temperature the model uses now, °C.
    pub outdoor_c: f64,
    /// Where it comes from: "weather" or "setting".
    pub outdoor_source: &'static str,
    /// What 📍 corrections taught (this machine only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub learned: Option<crate::config::LearnedOffset>,
    /// The last 📍 correction, recent ones only, so other machines in the
    /// same room can take it over (filled in by the engine).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub correction: Option<SharedCorrection>,
    pub width_m: f64,
    pub length_m: f64,
    pub height_m: f64,
    pub current_c: f64,
    pub target_c: f64,
    /// Where the room settles without internal heat (computed from the
    /// boundaries when they are described).
    pub base_c: f64,
    /// Whether the forecast uses described boundaries (true) or the simple preset.
    pub detailed: bool,
    pub activity: RoomActivity,
    /// Heat from other sources right now (space heater, people, cat), W.
    pub other_heat_w: f64,
    /// What `other_heat_w` is made of.
    pub heat_sources: Vec<HeatSource>,
    /// Room temperature estimated from a built-in sensor, if one is set up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sensor_estimate: Option<SensorEstimate>,
}

/// A room temperature correction, shared with the room's other machines.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SharedCorrection {
    /// Stays the same when other machines pass it on, so it's applied once.
    pub id: String,
    /// The machine it was made on; `None` = this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    pub temp_c: f64,
    /// Seconds since it was made (clocks of machines may differ).
    pub age_s: f64,
}

/// Another machine heating the same room.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RoomPeer {
    pub name: String,
    pub heat_w: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SensorEstimate {
    pub sensor_id: String,
    pub label: String,
    /// Raw sensor reading, °C.
    pub sensor_c: f64,
    /// Estimated room temperature; `None` until calibrated once.
    pub room_c: Option<f64>,
    pub calibrations: u32,
}

/// Find a temperature sensor by id among the devices (extra sensors first,
/// then a device's main temperature for ids like "storage:1").
pub fn find_temperature(devices: &[DeviceSample], id: &str) -> Option<(String, f64)> {
    for d in devices {
        if let Some(s) = d.sensors.iter().find(|s| s.id == id && s.kind == "temperature") {
            return Some((format!("{} · {}", s.label, d.name), s.value));
        }
        if d.id == id {
            if let Some(t) = d.temp_c {
                return Some((d.name.clone(), t.value));
            }
        }
    }
    None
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
    /// Heat load / miners and the component guard (set by the engine).
    pub workload: crate::workload::WorkloadStatus,
    /// The forecast without people and the cat, for the network: the real
    /// one would let anyone work out their heat, i.e. who is home.
    #[serde(skip)]
    pub network_forecast: Option<RoomForecast>,
    /// `room.base_c` without the learned offset, for the network.
    #[serde(skip)]
    pub network_base_c: f64,
}

impl Snapshot {
    /// The copy served to other machines (fleet peers on the LAN): who is
    /// in the room stays on this machine.
    pub fn redacted_for_network(&self) -> Snapshot {
        let mut s = self.clone();
        // Rule (docs/privacy.md): hide only what is sensitive or can be
        // abused. Who is in the room (people, the cat) shows when nobody is
        // home; who folds and everything else may be seen.
        s.room.activity.people = 0;
        s.room.activity.cat = false;
        s.room.heat_sources.retain(|h| h.source != "people" && h.source != "cat");
        s.room.other_heat_w = s.room.heat_sources.iter().map(|h| h.watts).sum();
        if let Some(f) = s.network_forecast.take() {
            s.forecast = f;
        }
        s.room.base_c = s.network_base_c;
        s.room.learned = None;
        s.workload.redact_for_network();
        s
    }

    /// `room_c` is the current room temperature: measured if a thermometer
    /// is available, otherwise the model's own estimate. `others_w` is the heat
    /// of the room's other machines; `peers` lists those found without a fleet.
    #[allow(clippy::too_many_arguments)] // one place builds it; a struct would only rename them
    pub fn build(
        ts: f64,
        demo: bool,
        devices: Vec<DeviceSample>,
        providers: Vec<ProviderStatus>,
        config: &Config,
        room_c: f64,
        activity: RoomActivity,
        peers: &[RoomPeer],
        others_w: f64,
    ) -> Self {
        Self::build_here(ts, demo, devices, providers, config, room_c, activity, peers, others_w, Hints::default())
    }

    /// [`Snapshot::build`] with what the smart home hints on this machine.
    #[allow(clippy::too_many_arguments)]
    pub fn build_here(
        ts: f64,
        demo: bool,
        devices: Vec<DeviceSample>,
        providers: Vec<ProviderStatus>,
        config: &Config,
        room_c: f64,
        activity: RoomActivity,
        peers: &[RoomPeer],
        others_w: f64,
        hints: Hints,
    ) -> Self {
        let heat = heat::summarize(&devices, &config.heat);
        let r = &config.room;
        let mut th = r.thermal_here(activity, hints);
        th.add("fleet", others_w);
        let rs = &config.room_sensor;
        let sensor_estimate = rs.sensor_id.as_ref().and_then(|id| {
            find_temperature(&devices, id).map(|(label, sensor_c)| SensorEstimate {
                sensor_id: id.clone(),
                label,
                sensor_c,
                room_c: rs.estimate(sensor_c),
                calibrations: rs.calibrations,
            })
        });
        let forecast = heat::forecast(&th.model, room_c, th.base_c, heat.heat_w.value + th.extra_heat_w, r.target_c);
        // The same without people, the cat, the learned offset and what the
        // smart home hints, for other machines.
        let public = {
            let mut th = r.thermal_described(RoomActivity { people: 0, cat: false, ..activity });
            th.add("fleet", others_w);
            th
        };
        let private = activity.people > 0 || activity.cat || r.learned.offset_c != 0.0 || !hints.none();
        let network_forecast = private.then(|| {
            heat::forecast(&public.model, room_c, public.base_c, heat.heat_w.value + public.extra_heat_w, r.target_c)
        });
        let network_base_c = public.base_c;
        Self {
            ts,
            demo,
            version: crate::VERSION,
            devices,
            providers,
            heat,
            room: RoomState {
                name: r.name.trim().to_string(),
                away: r.away,
                peers: peers.to_vec(),
                correction: None,
                uncertain_after_h: None,
                doubt_c: None,
                ask_correction: false,
                outdoor_c: r.surroundings.outdoor_c,
                outdoor_source: "setting",
                learned: (r.learned.corrections > 0).then_some(r.learned),
                width_m: r.geometry.width_m,
                length_m: r.geometry.length_m,
                height_m: r.geometry.height_m,
                current_c: room_c,
                target_c: r.target_c,
                base_c: th.base_c,
                detailed: r.uses_boundaries(),
                activity,
                other_heat_w: th.extra_heat_w,
                heat_sources: th.sources.clone(),
                sensor_estimate,
            },
            forecast,
            network_forecast,
            network_base_c,
            workload: Default::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presence_is_redacted_for_the_network() {
        use crate::config::{Config, RoomActivity};
        let cfg = Config::default();
        let act = RoomActivity { people: 2, cat: true, space_heater: true, ..Default::default() };
        let s = Snapshot::build(0.0, false, vec![], vec![], &cfg, 20.0, act, &[], 0.0);
        assert!(s.room.other_heat_w > 2000.0);
        let r = s.redacted_for_network();
        assert_eq!(r.room.activity.people, 0);
        assert!(!r.room.activity.cat);
        assert_eq!(r.room.heat_sources.len(), 1, "only the space heater stays");
        assert!((r.room.other_heat_w - 2000.0).abs() < 1e-9, "no people or cat in the sum");
    }

    #[test]
    fn the_network_forecast_does_not_reveal_who_is_home() {
        use crate::config::{Config, RoomActivity};
        let cfg = Config::default();
        let lan = |people: u8, cat: bool| {
            let act = RoomActivity { people, cat, space_heater: true, ..Default::default() };
            let s = Snapshot::build(0.0, false, vec![], vec![], &cfg, 20.0, act, &[], 0.0);
            serde_json::to_value(s.redacted_for_network().forecast).unwrap()
        };
        let empty = lan(0, false);
        for (p, c) in [(1, false), (3, false), (0, true), (2, true)] {
            assert_eq!(lan(p, c), empty, "{p} people, cat {c}");
        }
        // Here, the real forecast still counts them.
        let act = RoomActivity { people: 3, ..Default::default() };
        let s = Snapshot::build(0.0, false, vec![], vec![], &cfg, 20.0, act, &[], 0.0);
        let none = Snapshot::build(0.0, false, vec![], vec![], &cfg, 20.0, RoomActivity::default(), &[], 0.0);
        assert!(s.forecast.equilibrium_c > none.forecast.equilibrium_c);
    }

    #[test]
    fn lamps_and_the_hint_count_here_and_not_in_the_forecast_for_others() {
        use crate::config::{Config, Hints, RoomActivity};
        let cfg = Config::default();
        let act = RoomActivity { space_heater: true, ..Default::default() };
        let plain = Snapshot::build(0.0, false, vec![], vec![], &cfg, 20.0, act, &[], 0.0);
        let hints = Hints { lights_w: 18.0, somebody: true };

        let hinted = Snapshot::build_here(0.0, false, vec![], vec![], &cfg, 20.0, act, &[], 0.0, hints);

        let sources: Vec<_> = hinted.room.heat_sources.iter().map(|h| (h.source, h.watts)).collect();
        assert_eq!(sources, [("space_heater", 2000.0), ("people", 70.0), ("lights", 18.0)]);
        assert_eq!(hinted.room.other_heat_w, 2088.0);
        assert!(hinted.forecast.equilibrium_c > plain.forecast.equilibrium_c);
        assert_eq!(hinted.room.activity, act, "the hint is not who was entered");
        let theirs = serde_json::to_value(hinted.redacted_for_network().forecast).unwrap();
        assert_eq!(theirs, serde_json::to_value(plain.forecast).unwrap());
    }

    #[test]
    fn a_lamp_hints_one_person_and_no_more() {
        use crate::config::{Hints, RoomActivity};
        let hint = Hints { lights_w: 0.0, somebody: true };

        assert_eq!(hint.activity(RoomActivity::default()).people, 1);
        assert_eq!(hint.activity(RoomActivity { people: 3, ..Default::default() }).people, 3);
        assert_eq!(Hints::default().activity(RoomActivity::default()).people, 0);
    }

    #[test]
    fn folding_identity_is_shown_to_the_network() {
        use crate::config::{Config, RoomActivity};
        use crate::workload::{ClientIdentity, Mode, ModeInfo};
        let mut s =
            Snapshot::build(0.0, false, vec![], vec![], &Config::default(), 20.0, RoomActivity::default(), &[], 0.0);
        s.workload.modes.push(ModeInfo {
            mode: Mode::Science,
            availability: crate::sensors::Availability::Available,
            workload: Some("Folding@home".into()),
            blocked: None,
            stats: vec![],
            action: None,
            client: Some(ClientIdentity { user: "someone".into(), team: Some(1), passkey_set: true }),
        });
        assert!(s.workload.modes[0].client.is_some());
        assert!(s.redacted_for_network().workload.modes.iter().all(|m| m.client.is_some()), "who folds may be seen");
    }
}
