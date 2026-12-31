//! Component guard: stop heating when a part gets too hot, resume only once
//! it has cooled well below the limit. Also fails cold when temperatures are
//! missing or stale.

use crate::sensors::{DeviceKind, DeviceSample};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Temperatures (°C) at which workloads stop. Firmware throttling stays on
/// regardless: this guard stops well before it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GuardLimits {
    pub gpu_stop_c: f64,
    /// AMD Tctl / Intel package.
    pub cpu_stop_c: f64,
    /// SSDs and hard drives.
    pub drive_stop_c: f64,
    /// Resume only when the part is this much below its stop temperature.
    pub rearm_drop_c: f64,
    /// Sensor data older than this (or a gap this long between readings)
    /// stops the workload.
    pub stale_after_s: f64,
}

impl Default for GuardLimits {
    fn default() -> Self {
        Self { gpu_stop_c: 83.0, cpu_stop_c: 90.0, drive_stop_c: 70.0, rearm_drop_c: 10.0, stale_after_s: 5.0 }
    }
}

impl GuardLimits {
    pub fn validate(&self) -> Result<(), String> {
        for (name, v, lo, hi) in [
            ("GPU stop temperature", self.gpu_stop_c, 40.0, 90.0),
            ("CPU stop temperature", self.cpu_stop_c, 40.0, 95.0),
            ("drive stop temperature", self.drive_stop_c, 35.0, 75.0),
            ("re-arm drop", self.rearm_drop_c, 3.0, 30.0),
            ("stale data limit", self.stale_after_s, 2.0, 60.0),
        ] {
            if !(v.is_finite() && (lo..=hi).contains(&v)) {
                return Err(format!("{name} must be between {lo} and {hi}"));
            }
        }
        Ok(())
    }

    /// Stop temperature for a kind of device; `None` = not guarded (board sensors).
    pub fn stop_c(&self, kind: DeviceKind) -> Option<f64> {
        match kind {
            DeviceKind::Gpu => Some(self.gpu_stop_c),
            DeviceKind::Cpu => Some(self.cpu_stop_c),
            DeviceKind::Storage => Some(self.drive_stop_c),
            DeviceKind::Board | DeviceKind::Computer => None,
        }
    }
}

/// What the guard says right now. Serialized into the snapshot.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum GuardState {
    /// All guarded temperatures are fine.
    Ok,
    /// A part reached its stop temperature; waits for `rearm_c`.
    Tripped { device: String, name: String, temp_c: f64, stop_c: f64, rearm_c: f64 },
    /// No fresh data: fail cold.
    Stale { age_s: f64 },
    /// A temperature the workload depends on is missing: fail cold.
    MissingSensor { what: String },
}

impl GuardState {
    pub fn is_ok(&self) -> bool {
        matches!(self, GuardState::Ok)
    }

    /// One line for event logs and the UI.
    pub fn describe(&self) -> String {
        match self {
            GuardState::Ok => "all temperatures fine".into(),
            GuardState::Tripped { name, temp_c, stop_c, rearm_c, .. } => {
                format!("{name} at {temp_c:.0} °C (limit {stop_c:.0} °C) — resumes below {rearm_c:.0} °C")
            }
            GuardState::Stale { age_s } => format!("no fresh sensor data for {age_s:.0} s"),
            GuardState::MissingSensor { what } => what.clone(),
        }
    }
}

/// Short code for a missing temperature, e.g. `no_cpu_temp`.
pub fn missing_code(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Cpu => "no_cpu_temp",
        DeviceKind::Gpu => "no_gpu_temp",
        DeviceKind::Storage => "no_drive_temp",
        DeviceKind::Board | DeviceKind::Computer => "no_board_temp",
    }
}

/// Why a workload can't run without this kind's temperature, and what to do.
pub fn missing_message(kind: DeviceKind) -> String {
    match kind {
        DeviceKind::Cpu => {
            if cfg!(windows) {
                "CPU temperature not available — start LibreHardwareMonitor with its web server on \
                 (Options → Remote Web Server, port 8085). The heat load stays off for safety."
                    .into()
            } else if cfg!(target_os = "macos") {
                "CPU temperature not available on this Mac — the heat load stays off for safety.".into()
            } else {
                "CPU temperature not available — load the k10temp (AMD) or coretemp (Intel) kernel module. \
                 The heat load stays off for safety."
                    .into()
            }
        }
        DeviceKind::Gpu => "GPU temperature not available — the heat load stays off for safety.".into(),
        DeviceKind::Storage => "Drive temperature not available — the heat load stays off for safety.".into(),
        DeviceKind::Board | DeviceKind::Computer => {
            "Board temperature not available — the heat load stays off for safety.".into()
        }
    }
}

/// The first kind a workload heats that the guard can't watch: no device
/// of it reports a temperature, or the kind has no stop temperature (the
/// guard could never trip for it). Work that heats such a kind may not run.
pub fn missing_kind(limits: &GuardLimits, devices: &[DeviceSample], required: &[DeviceKind]) -> Option<DeviceKind> {
    let has_temp = |kind| devices.iter().any(|d| d.kind == kind && d.temp_c.is_some_and(|t| t.value.is_finite()));

    required.iter().copied().find(|kind| limits.stop_c(*kind).is_none() || !has_temp(*kind))
}

#[derive(Debug, Clone)]
struct Trip {
    device: String,
    name: String,
    kind: DeviceKind,
    stop_c: f64,
    /// The last temperature seen.
    last_c: f64,
}

/// How long a guarded temperature may be missing before it counts as gone,
/// not failed. One of a part that is still there and heated never does.
const FORGET_MISSING_AFTER: Duration = Duration::from_secs(120);

#[derive(Debug, Default)]
pub struct ComponentGuard {
    trips: Vec<Trip>,
    /// Devices whose temperature we have seen: id → (name, kind, missing since).
    /// A device it no longer knows is gone, also for a trip.
    seen: HashMap<String, (String, DeviceKind, Option<Instant>)>,
}

impl ComponentGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Check fresh readings. `age` = how old the data is (gap since the last
    /// reading). `required` = device kinds the active workload heats: one of
    /// each must report a temperature.
    pub fn check(
        &mut self,
        limits: &GuardLimits,
        devices: &[DeviceSample],
        age: Duration,
        required: &[DeviceKind],
        now: Instant,
    ) -> GuardState {
        if age.as_secs_f64() > limits.stale_after_s {
            return GuardState::Stale { age_s: age.as_secs_f64() };
        }

        // Hottest guarded device relative to its limit.
        let guarded: Vec<(&DeviceSample, f64, f64)> = devices
            .iter()
            .filter_map(|d| Some((d, d.temp_c?.value, limits.stop_c(d.kind)?)))
            .filter(|(_, t, _)| t.is_finite())
            .collect();

        // Remember what we've seen so a vanishing sensor fails cold.
        for (d, _, _) in &guarded {
            self.seen.insert(d.id.clone(), (d.name.clone(), d.kind, None));
        }
        let mut missing = None;
        let trips = &self.trips;
        self.seen.retain(|id, (name, kind, since)| {
            if guarded.iter().any(|(d, _, _)| &d.id == id) {
                return true;
            }
            let still_here = devices.iter().find(|d| &d.id == id);
            // Gone, nothing heats its kind and it isn't hot: nothing to wait for
            // (a sleeping AMD card leaves the list).
            if still_here.is_none() && !required.contains(kind) && !trips.iter().any(|t| &t.device == id) {
                return false;
            }
            let heated = still_here.is_some_and(|d| required.contains(&d.kind));
            let since = *since.get_or_insert(now);
            if !heated && now.duration_since(since) >= FORGET_MISSING_AFTER {
                return still_here.is_some(); // stop waiting, but know it when it gets heated
            }
            missing.get_or_insert_with(|| format!("{name}: temperature reading lost — paused until it's back"));
            true
        });

        // A part that got too hot stays tripped until it has cooled below the
        // re-arm point itself, whatever the others do.
        for (d, t, stop) in &guarded {
            if t >= stop && !self.trips.iter().any(|trip| trip.device == d.id) {
                let (device, name) = (d.id.clone(), d.name.clone());
                self.trips.push(Trip { device, name, kind: d.kind, stop_c: *stop, last_c: *t });
            }
        }
        // A hot part that is gone for good (unplugged) is let go.
        self.trips.retain(|trip| self.seen.contains_key(&trip.device));
        self.trips.retain_mut(|trip| {
            // Limits may have been changed meanwhile: use the current ones.
            trip.stop_c = limits.stop_c(trip.kind).unwrap_or(trip.stop_c);
            let current = guarded.iter().find(|(d, _, _)| d.id == trip.device).map(|(_, t, _)| *t);
            trip.last_c = current.unwrap_or(trip.last_c);

            current.is_none_or(|t| t > trip.stop_c - limits.rearm_drop_c)
        });
        let over = |trip: &Trip| trip.last_c - trip.stop_c;
        if let Some(worst) = self.trips.iter().max_by(|a, b| over(a).total_cmp(&over(b))) {
            return GuardState::Tripped {
                device: worst.device.clone(),
                name: worst.name.clone(),
                temp_c: worst.last_c,
                stop_c: worst.stop_c,
                rearm_c: worst.stop_c - limits.rearm_drop_c,
            };
        }

        if let Some(kind) = missing_kind(limits, devices, required) {
            return GuardState::MissingSensor { what: missing_message(kind) };
        }
        if let Some(what) = missing {
            return GuardState::MissingSensor { what };
        }
        GuardState::Ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sensors::Reading;

    fn dev(id: &str, kind: DeviceKind, t: Option<f64>) -> DeviceSample {
        let mut d = DeviceSample::new(id, kind, id.to_uppercase());
        d.temp_c = t.map(Reading::measured);
        d
    }
    const FRESH: Duration = Duration::from_secs(1);
    const CPU: &[DeviceKind] = &[DeviceKind::Cpu];

    fn check(g: &mut ComponentGuard, devices: &[DeviceSample]) -> GuardState {
        g.check(&GuardLimits::default(), devices, FRESH, CPU, Instant::now())
    }

    #[test]
    fn a_kind_the_guard_cannot_trip_for_counts_as_missing() {
        let d = [dev("cpu", DeviceKind::Cpu, Some(50.0)), dev("board", DeviceKind::Board, Some(30.0))];
        let board: &[DeviceKind] = &[DeviceKind::Board];
        let verdict = ComponentGuard::new().check(&GuardLimits::default(), &d, FRESH, board, Instant::now());
        assert!(matches!(verdict, GuardState::MissingSensor { .. }), "{verdict:?}");
    }

    #[test]
    fn ok_below_limits() {
        let mut g = ComponentGuard::new();
        let d = [dev("cpu", DeviceKind::Cpu, Some(70.0)), dev("gpu", DeviceKind::Gpu, Some(60.0))];
        assert_eq!(check(&mut g, &d), GuardState::Ok);
    }

    #[test]
    fn trips_at_limit_and_rearms_ten_below() {
        let mut g = ComponentGuard::new();
        let at = |gpu: f64| [dev("cpu", DeviceKind::Cpu, Some(60.0)), dev("gpu", DeviceKind::Gpu, Some(gpu))];
        assert!(check(&mut g, &at(82.9)).is_ok());
        let s = check(&mut g, &at(83.0));
        assert!(matches!(s, GuardState::Tripped { ref device, stop_c, rearm_c, .. }
            if device == "gpu" && stop_c == 83.0 && rearm_c == 73.0));
        // Cooling but not enough: still tripped.
        assert!(matches!(check(&mut g, &at(78.0)), GuardState::Tripped { temp_c, .. } if temp_c == 78.0));
        assert!(matches!(check(&mut g, &at(73.1)), GuardState::Tripped { .. }));
        // At the re-arm point: fine again.
        assert!(check(&mut g, &at(73.0)).is_ok());
        assert!(check(&mut g, &at(80.0)).is_ok(), "no trip between re-arm and limit");
    }

    #[test]
    fn each_kind_has_its_limit() {
        for (kind, t) in [(DeviceKind::Cpu, 90.0), (DeviceKind::Storage, 70.0)] {
            let mut g = ComponentGuard::new();
            let d = [dev("cpu", DeviceKind::Cpu, Some(50.0)), dev("x", kind, Some(t))];
            assert!(matches!(check(&mut g, &d), GuardState::Tripped { .. }), "{kind:?}");
        }
        // Board sensors are not guarded.
        let mut g = ComponentGuard::new();
        let d = [dev("cpu", DeviceKind::Cpu, Some(50.0)), dev("board", DeviceKind::Board, Some(120.0))];
        assert!(check(&mut g, &d).is_ok());
    }

    #[test]
    fn stays_tripped_while_another_part_is_hot() {
        let mut g = ComponentGuard::new();
        let d = [dev("cpu", DeviceKind::Cpu, Some(91.0)), dev("gpu", DeviceKind::Gpu, Some(50.0))];
        assert!(matches!(check(&mut g, &d), GuardState::Tripped { ref device, .. } if device == "cpu"));
        let d = [dev("cpu", DeviceKind::Cpu, Some(70.0)), dev("gpu", DeviceKind::Gpu, Some(85.0))];
        assert!(matches!(check(&mut g, &d), GuardState::Tripped { .. }));
        let d = [dev("cpu", DeviceKind::Cpu, Some(70.0)), dev("gpu", DeviceKind::Gpu, Some(60.0))];
        assert!(check(&mut g, &d).is_ok());
    }

    #[test]
    fn tripped_part_vanishing_keeps_it_tripped() {
        let mut g = ComponentGuard::new();
        let d = [dev("cpu", DeviceKind::Cpu, Some(60.0)), dev("gpu", DeviceKind::Gpu, Some(90.0))];
        assert!(!check(&mut g, &d).is_ok());
        let d = [dev("cpu", DeviceKind::Cpu, Some(60.0))];
        assert!(matches!(check(&mut g, &d), GuardState::Tripped { .. }));
    }

    #[test]
    fn tripped_part_unplugged_releases_after_two_minutes() {
        let (mut g, limits, t0) = (ComponentGuard::new(), GuardLimits::default(), Instant::now());
        let both = [dev("cpu", DeviceKind::Cpu, Some(60.0)), dev("gpu", DeviceKind::Gpu, Some(90.0))];
        let cpu_only = [dev("cpu", DeviceKind::Cpu, Some(60.0))];
        assert!(!g.check(&limits, &both, FRESH, CPU, t0).is_ok());
        let soon = t0 + FORGET_MISSING_AFTER / 2;
        assert!(matches!(g.check(&limits, &cpu_only, FRESH, CPU, soon), GuardState::Tripped { .. }));
        let later = soon + FORGET_MISSING_AFTER;
        assert!(g.check(&limits, &cpu_only, FRESH, CPU, later).is_ok(), "unplugged for good");
    }

    #[test]
    fn tripped_part_without_a_reading_stays_tripped() {
        let (mut g, limits, t0) = (ComponentGuard::new(), GuardLimits::default(), Instant::now());
        let hot = [dev("cpu", DeviceKind::Cpu, Some(60.0)), dev("gpu", DeviceKind::Gpu, Some(90.0))];
        let blind = [dev("cpu", DeviceKind::Cpu, Some(60.0)), dev("gpu", DeviceKind::Gpu, None)];
        assert!(!g.check(&limits, &hot, FRESH, CPU, t0).is_ok());
        let later = t0 + FORGET_MISSING_AFTER * 3;
        assert!(matches!(g.check(&limits, &blind, FRESH, CPU, later), GuardState::Tripped { .. }), "still plugged in");
    }

    #[test]
    fn a_part_nothing_heats_that_leaves_the_list_is_let_go_at_once() {
        // A sleeping AMD card drops out of the list: work on the CPU goes on.
        let (mut g, limits, t0) = (ComponentGuard::new(), GuardLimits::default(), Instant::now());
        let both = [dev("cpu", DeviceKind::Cpu, Some(50.0)), dev("gpu", DeviceKind::Gpu, Some(40.0))];
        let cpu_only = [dev("cpu", DeviceKind::Cpu, Some(50.0))];
        assert!(g.check(&limits, &both, FRESH, CPU, t0).is_ok());
        assert!(g.check(&limits, &cpu_only, FRESH, CPU, t0 + Duration::from_secs(1)).is_ok());
        // One the work heats is still waited for.
        const GPU: &[DeviceKind] = &[DeviceKind::Gpu];
        assert!(g.check(&limits, &both, FRESH, GPU, t0 + Duration::from_secs(2)).is_ok());
        assert!(!g.check(&limits, &cpu_only, FRESH, GPU, t0 + Duration::from_secs(3)).is_ok());
    }

    #[test]
    fn stale_data_fails_cold() {
        let mut g = ComponentGuard::new();
        let d = [dev("cpu", DeviceKind::Cpu, Some(50.0))];
        let s = g.check(&GuardLimits::default(), &d, Duration::from_secs(6), CPU, Instant::now());
        assert!(matches!(s, GuardState::Stale { .. }));
    }

    #[test]
    fn required_temperature_missing_fails_cold() {
        let mut g = ComponentGuard::new();
        let d = [dev("cpu", DeviceKind::Cpu, None), dev("gpu", DeviceKind::Gpu, Some(50.0))];
        assert!(matches!(check(&mut g, &d), GuardState::MissingSensor { .. }));
        // Nothing required (e.g. workload off): fine.
        assert!(g.check(&GuardLimits::default(), &d, FRESH, &[], Instant::now()).is_ok());
    }

    #[test]
    fn lost_sensor_fails_cold_until_back_or_gone_for_good() {
        let mut g = ComponentGuard::new();
        let limits = GuardLimits::default();
        let t0 = Instant::now();
        let both = [dev("cpu", DeviceKind::Cpu, Some(50.0)), dev("storage:1", DeviceKind::Storage, Some(40.0))];
        // Still listed, but its reading is gone.
        let cpu_only = [dev("cpu", DeviceKind::Cpu, Some(50.0)), dev("storage:1", DeviceKind::Storage, None)];
        assert!(g.check(&limits, &both, FRESH, CPU, t0).is_ok());
        assert!(matches!(g.check(&limits, &cpu_only, FRESH, CPU, t0), GuardState::MissingSensor { .. }));
        assert!(g.check(&limits, &both, FRESH, CPU, t0 + Duration::from_secs(5)).is_ok(), "back");
        assert!(!g.check(&limits, &cpu_only, FRESH, CPU, t0 + Duration::from_secs(10)).is_ok());
        let later = t0 + Duration::from_secs(10) + FORGET_MISSING_AFTER;
        assert!(g.check(&limits, &cpu_only, FRESH, CPU, later).is_ok(), "given up on");
    }

    #[test]
    fn a_heated_part_that_is_still_there_is_never_given_up() {
        let (mut g, limits, t0) = (ComponentGuard::new(), GuardLimits::default(), Instant::now());
        const GPU: &[DeviceKind] = &[DeviceKind::Gpu];
        let cards =
            |second: Option<f64>| [dev("gpu:0", DeviceKind::Gpu, Some(60.0)), dev("gpu:1", DeviceKind::Gpu, second)];
        assert!(g.check(&limits, &cards(Some(60.0)), FRESH, GPU, t0).is_ok());
        assert!(!g.check(&limits, &cards(None), FRESH, GPU, t0).is_ok());

        let later = t0 + FORGET_MISSING_AFTER * 2;

        assert!(!g.check(&limits, &cards(None), FRESH, GPU, later).is_ok(), "it would heat unwatched");
        assert!(g.check(&limits, &cards(None), FRESH, &[], later).is_ok(), "nothing heats it");
        assert!(!g.check(&limits, &cards(None), FRESH, GPU, later).is_ok(), "not forgotten meanwhile");
        assert!(g.check(&limits, &cards(None)[..1], FRESH, GPU, later).is_ok(), "taken out for good");
    }

    #[test]
    fn every_hot_part_has_to_cool_down() {
        let mut g = ComponentGuard::new();
        let at = |cpu, drive| [dev("cpu", DeviceKind::Cpu, Some(cpu)), dev("ssd", DeviceKind::Storage, Some(drive))];
        assert!(!check(&mut g, &at(95.0, 71.0)).is_ok());

        assert!(matches!(check(&mut g, &at(75.0, 69.9)), GuardState::Tripped { ref device, .. } if device == "ssd"));

        assert!(check(&mut g, &at(75.0, 60.0)).is_ok());
    }

    #[test]
    fn raised_limit_applies_to_an_active_trip() {
        let mut g = ComponentGuard::new();
        let low = GuardLimits { gpu_stop_c: 40.0, ..Default::default() };
        let d = [dev("cpu", DeviceKind::Cpu, Some(50.0)), dev("gpu", DeviceKind::Gpu, Some(41.0))];
        assert!(!g.check(&low, &d, FRESH, CPU, Instant::now()).is_ok());
        assert!(g.check(&GuardLimits::default(), &d, FRESH, CPU, Instant::now()).is_ok());
    }

    #[test]
    fn limits_validate() {
        GuardLimits::default().validate().unwrap();
        assert!(GuardLimits { gpu_stop_c: 100.0, ..Default::default() }.validate().is_err());
        assert!(GuardLimits { rearm_drop_c: 0.0, ..Default::default() }.validate().is_err());
    }
}
