//! Workloads: what actually turns electricity into heat.
//!
//! The engine owns one [`WorkloadManager`]. Every tick it hands the manager
//! fresh sensor readings; the manager runs the [component guard](guard),
//! starts/stops the workload for the chosen [`Mode`] and renews the
//! workload's lease (a dead man's switch: no renewal → the workload idles).
//! Every state change becomes a [`WorkloadEvent`] for the event log.

pub mod cpu_load;
pub mod guard;
pub mod supervise;

use crate::sensors::sim::SimLoad;
use crate::sensors::{Availability, DeviceKind, DeviceSample, Reading, SensorHub};
use crate::storage::Level;
use guard::{ComponentGuard, GuardLimits, GuardState};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// What the PC should be doing with its spare power.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Off,
    /// Built-in heat load (no external software).
    Heat,
    /// Folding@home / BOINC — later.
    Science,
    /// Miners — later.
    Mining,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Heat => "heat",
            Mode::Science => "science",
            Mode::Mining => "mining",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadKind {
    CpuHeat,
    SimHeat,
}

/// What happens to the mode when HashHeater starts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnStart {
    /// Always start with heating off (default).
    #[default]
    Off,
    /// Go back to the mode of the last run (still after a guard check).
    Resume,
}

/// Saved workload settings (part of the config file).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkloadConfig {
    /// Intensity the heat load uses, 0–100 %.
    pub intensity_pct: f64,
    /// CPU heat load threads; `None` = one per logical core.
    pub cpu_threads: Option<usize>,
    pub guard: GuardLimits,
    pub on_start: OnStart,
    /// Mode at the end of the last run (used by `OnStart::Resume`).
    pub last_mode: Mode,
}

impl Default for WorkloadConfig {
    fn default() -> Self {
        Self {
            intensity_pct: 30.0,
            cpu_threads: None,
            guard: GuardLimits::default(),
            on_start: OnStart::Off,
            last_mode: Mode::Off,
        }
    }
}

impl WorkloadConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(self.intensity_pct.is_finite() && (0.0..=100.0).contains(&self.intensity_pct)) {
            return Err("workload intensity must be between 0 and 100 %".into());
        }
        if self.cpu_threads.is_some_and(|n| !(1..=1024).contains(&n)) {
            return Err("CPU heat load threads must be between 1 and 1024".into());
        }
        self.guard.validate()
    }
}

/// Something that produces heat and can be started, throttled and stopped.
pub trait Workload: Send {
    fn kind(&self) -> WorkloadKind;
    fn label(&self) -> String;
    fn availability(&self) -> Availability;
    /// Device kinds this workload heats: the guard insists on their temperatures.
    fn heats(&self) -> &'static [DeviceKind];
    /// Start at `intensity` (0..=1). Runs only until `lease` unless renewed.
    fn start(&mut self, intensity: f64, lease: Instant) -> anyhow::Result<()>;
    fn set_intensity(&mut self, intensity: f64);
    /// Keep running until `until`.
    fn renew(&mut self, until: Instant);
    /// Stop now (no ramp down).
    fn stop(&mut self);
    /// Started and holding a valid lease.
    fn running(&self) -> bool;
    /// Started at all (even if the lease ran out).
    fn started(&self) -> bool {
        self.running()
    }
    /// Intensity actually applied right now (after ramping), 0..=1.
    fn effective(&self) -> f64;
    fn threads(&self) -> Option<usize> {
        None
    }
    /// Rough extra power at `intensity`, W, from what we know of the hardware.
    fn power_hint_w(&self, devices: &[DeviceSample], intensity: f64) -> Option<f64> {
        let _ = (devices, intensity);
        None
    }
}

/// `--sim`: heat mode moves the simulated hardware's load instead of the real CPU.
pub struct SimHeatLoad {
    load: SimLoad,
    started: bool,
    intensity: f64,
}

impl SimHeatLoad {
    pub fn new(load: SimLoad) -> Self {
        load.set(0.0); // simulated machine idles until heat mode is on
        Self { load, started: false, intensity: 0.0 }
    }
}

impl Workload for SimHeatLoad {
    fn kind(&self) -> WorkloadKind {
        WorkloadKind::SimHeat
    }
    fn label(&self) -> String {
        "Simulated heat load (--sim)".into()
    }
    fn availability(&self) -> Availability {
        Availability::Available
    }
    fn heats(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Cpu, DeviceKind::Gpu]
    }
    fn start(&mut self, intensity: f64, _lease: Instant) -> anyhow::Result<()> {
        self.started = true;
        self.set_intensity(intensity);
        Ok(())
    }
    fn set_intensity(&mut self, intensity: f64) {
        self.intensity = intensity.clamp(0.0, 1.0);
        if self.started {
            self.load.set(self.intensity * 100.0);
        }
    }
    fn renew(&mut self, _until: Instant) {}
    fn stop(&mut self) {
        self.started = false;
        self.load.set(0.0);
    }
    fn running(&self) -> bool {
        self.started
    }
    fn effective(&self) -> f64 {
        if self.started {
            self.intensity
        } else {
            0.0
        }
    }
    fn power_hint_w(&self, _devices: &[DeviceSample], intensity: f64) -> Option<f64> {
        Some((235.0 + 72.0) * intensity)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// Mode is off.
    #[default]
    Off,
    /// Heating.
    Running,
    /// Mode is on but the guard holds it (too hot, stale or missing data).
    Paused,
    /// The workload failed to start.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StopInfo {
    /// Unix seconds.
    pub ts: f64,
    pub reason: String,
}

/// Why the heat load can't run on this machine right now (shown even while off).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Blocked {
    /// e.g. `no_cpu_temp`.
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModeInfo {
    pub mode: Mode,
    pub availability: Availability,
}

/// Workload part of the snapshot. Mirrors `ui/src/lib/types.ts`.
#[derive(Debug, Clone, Serialize)]
pub struct WorkloadStatus {
    pub mode: Mode,
    pub state: RunState,
    /// Doing work right now.
    pub running: bool,
    /// Requested intensity, 0–100 %.
    pub intensity_pct: f64,
    /// Applied intensity after ramping, 0–100 %.
    pub effective_pct: f64,
    pub workload: Option<String>,
    pub threads: Option<usize>,
    pub guard: GuardState,
    pub limits: GuardLimits,
    /// Extra heat since the workload started (heat now − heat before).
    pub added_w: Option<Reading>,
    /// What the workload should add at 100 %, W (scales linearly).
    pub hint_max_w: Option<f64>,
    /// Unix seconds when it started heating.
    pub since: Option<f64>,
    /// The last time it stopped and why.
    pub stopped: Option<StopInfo>,
    /// Set when the heat load can't start here (e.g. no CPU temperature).
    pub blocked: Option<Blocked>,
    pub modes: Vec<ModeInfo>,
}

impl Default for WorkloadStatus {
    fn default() -> Self {
        Self {
            mode: Mode::Off,
            state: RunState::Off,
            running: false,
            intensity_pct: 0.0,
            effective_pct: 0.0,
            workload: None,
            threads: None,
            guard: GuardState::Ok,
            limits: GuardLimits::default(),
            added_w: None,
            hint_max_w: None,
            since: None,
            stopped: None,
            blocked: None,
            modes: Vec::new(),
        }
    }
}

/// A state change for the event log.
#[derive(Debug, Clone)]
pub struct WorkloadEvent {
    pub level: Level,
    pub kind: &'static str,
    pub message: String,
    pub data: serde_json::Value,
}

pub type SharedWorkload = Arc<Mutex<WorkloadManager>>;

/// Baseline heat follows idle power with this time constant, s.
const BASELINE_TAU_S: f64 = 30.0;

pub struct WorkloadManager {
    heat: Box<dyn Workload>,
    mode: Mode,
    intensity: f64,
    limits: GuardLimits,
    guard: ComponentGuard,
    guard_state: GuardState,
    state: RunState,
    last_tick: Option<Instant>,
    since: Option<f64>,
    stopped: Option<StopInfo>,
    baseline_w: Option<f64>,
    added_w: Option<Reading>,
    hint_max_w: Option<f64>,
    blocked: Option<Blocked>,
    events: Vec<WorkloadEvent>,
}

impl WorkloadManager {
    pub fn new(heat: Box<dyn Workload>, cfg: &WorkloadConfig) -> Self {
        let mut m = Self {
            heat,
            mode: Mode::Off,
            intensity: (cfg.intensity_pct / 100.0).clamp(0.0, 1.0),
            limits: cfg.guard,
            guard: ComponentGuard::new(),
            guard_state: GuardState::Ok,
            state: RunState::Off,
            last_tick: None,
            since: None,
            stopped: None,
            baseline_w: None,
            added_w: None,
            hint_max_w: None,
            blocked: None,
            events: Vec::new(),
        };
        if cfg.on_start == OnStart::Resume && cfg.last_mode != Mode::Off {
            let mode = cfg.last_mode;
            if m.mode_availability(mode).is_available() {
                m.mode = mode;
                m.event(
                    Level::Info,
                    "workload.resume",
                    format!("Resuming {} mode from the last run (after a guard check)", mode.label()),
                );
            }
        }
        m
    }

    /// The right heat load for this hub: simulated for `--sim`, else the CPU.
    pub fn for_hub(hub: &SensorHub, cfg: &WorkloadConfig) -> Self {
        let heat: Box<dyn Workload> = match hub.sim_load() {
            Some(load) => Box::new(SimHeatLoad::new(load)),
            None => Box::new(cpu_load::CpuHeatLoad::new(cfg.cpu_threads)),
        };
        Self::new(heat, cfg)
    }

    pub fn shared(self) -> SharedWorkload {
        Arc::new(Mutex::new(self))
    }

    fn mode_availability(&self, mode: Mode) -> Availability {
        match mode {
            Mode::Off => Availability::Available,
            Mode::Heat => self.heat.availability(),
            Mode::Science => {
                Availability::unavailable("not built yet", Some("Folding@home and BOINC come in a later version"))
            }
            Mode::Mining => Availability::unavailable("not built yet", Some("Miners come in a later version")),
        }
    }

    fn event(&mut self, level: Level, kind: &'static str, message: String) {
        let data = serde_json::json!({
            "mode": self.mode,
            "intensity_pct": self.intensity * 100.0,
            "guard": self.guard_state,
        });
        self.events.push(WorkloadEvent { level, kind, message, data });
    }

    /// Change the mode and/or intensity (0–100 %). Turning off stops at
    /// once; turning on starts on the next tick, after a fresh guard check.
    pub fn set(&mut self, mode: Option<Mode>, intensity_pct: Option<f64>, ts: f64) -> Result<(), String> {
        if let Some(p) = intensity_pct {
            if !(p.is_finite() && (0.0..=100.0).contains(&p)) {
                return Err("intensity must be between 0 and 100 %".into());
            }
        }
        if let Some(m) = mode {
            if let Availability::Unavailable { reason, .. } = self.mode_availability(m) {
                return Err(format!("{} mode is not available: {reason}", m.label()));
            }
            if let (Mode::Heat, Some(b)) = (m, &self.blocked) {
                return Err(b.message.clone());
            }
        }
        if let Some(p) = intensity_pct {
            let new = p / 100.0;
            if (new - self.intensity).abs() > 1e-9 {
                self.intensity = new;
                if self.heat.started() {
                    self.heat.set_intensity(new);
                }
                self.event(Level::Info, "workload.intensity", format!("Intensity set to {p:.0} %"));
            }
        }
        if let Some(m) = mode.filter(|m| *m != self.mode) {
            let before = self.mode;
            self.mode = m;
            self.event(Level::Info, "workload.mode", format!("Mode {} → {}", before.label(), m.label()));
            if m == Mode::Off {
                self.stop_heat(ts, "turned off".into());
                self.state = RunState::Off;
            }
        }
        Ok(())
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    fn stop_heat(&mut self, ts: f64, reason: String) {
        if self.heat.started() {
            self.heat.stop();
            self.since = None;
            self.event(Level::Info, "workload.stop", format!("Heat load stopped: {reason}"));
            self.stopped = Some(StopInfo { ts, reason });
        }
    }

    /// Fresh readings from the engine (about once a second).
    pub fn tick(
        &mut self,
        devices: &[DeviceSample],
        heat_w: Option<Reading>,
        cfg: &WorkloadConfig,
        now: Instant,
        ts: f64,
    ) {
        self.limits = cfg.guard;
        // Can the heat load run here at all? Known even while off, so UIs can say so.
        self.blocked = self
            .heat
            .heats()
            .iter()
            .find(|k| !devices.iter().any(|d| d.kind == **k && d.temp_c.is_some_and(|t| t.value.is_finite())))
            .map(|k| Blocked { code: guard::missing_code(*k), message: guard::missing_message(*k) });
        let age = self.last_tick.map(|t| now.saturating_duration_since(t)).unwrap_or_default();
        let dt = age.as_secs_f64().max(0.0);
        self.last_tick = Some(now);
        let required: &[DeviceKind] = if self.mode == Mode::Off { &[] } else { self.heat.heats() };
        let verdict = self.guard.check(&self.limits, devices, age, required, now);
        if verdict != self.guard_state {
            let same_kind = std::mem::discriminant(&verdict) == std::mem::discriminant(&self.guard_state);
            let was_ok = self.guard_state.is_ok();
            self.guard_state = verdict.clone();
            // Temperature updates within the same trip are not new events.
            if !same_kind || !matches!(verdict, GuardState::Tripped { .. }) {
                if verdict.is_ok() {
                    if !was_ok && self.mode != Mode::Off {
                        self.event(Level::Info, "workload.guard.rearm", "Guard re-armed: temperatures fine".into());
                    }
                } else if self.mode != Mode::Off || matches!(verdict, GuardState::Tripped { .. }) {
                    let kind = match verdict {
                        GuardState::Tripped { .. } => "workload.guard.trip",
                        GuardState::Stale { .. } => "workload.guard.stale",
                        _ => "workload.guard.missing",
                    };
                    self.event(Level::Warning, kind, format!("Guard: {}", verdict.describe()));
                }
            }
        }

        let lease = now + std::time::Duration::from_secs_f64(self.limits.stale_after_s);
        let want = self.mode == Mode::Heat && self.guard_state.is_ok();
        if want {
            if self.heat.started() {
                self.heat.set_intensity(self.intensity);
                self.heat.renew(lease);
                self.state = RunState::Running;
            } else if self.state != RunState::Failed {
                match self.heat.start(self.intensity, lease) {
                    Ok(()) => {
                        self.state = RunState::Running;
                        self.since = Some(ts);
                        let label = self.heat.label();
                        self.event(
                            Level::Info,
                            "workload.start",
                            format!("{label} started at {:.0} %", self.intensity * 100.0),
                        );
                    }
                    Err(e) => {
                        self.state = RunState::Failed;
                        self.event(Level::Critical, "workload.failed", format!("Heat load failed to start: {e}"));
                        self.stopped = Some(StopInfo { ts, reason: format!("failed to start: {e}") });
                    }
                }
            }
        } else {
            if self.heat.started() {
                let reason = self.guard_state.describe();
                self.stop_heat(ts, reason);
            }
            self.state = match self.mode {
                Mode::Off => RunState::Off,
                _ if self.state == RunState::Failed => RunState::Failed,
                _ => RunState::Paused,
            };
        }

        // Added heat = heat now − heat while idle.
        match (heat_w, self.heat.started()) {
            (Some(h), false) => {
                let a = if self.baseline_w.is_none() { 1.0 } else { (dt / BASELINE_TAU_S).clamp(0.0, 1.0) };
                self.baseline_w = Some(self.baseline_w.map_or(h.value, |b| b + a * (h.value - b)));
                self.added_w = None;
            }
            (Some(h), true) => {
                self.added_w = self.baseline_w.map(|b| Reading { value: (h.value - b).max(0.0), quality: h.quality });
            }
            (None, _) => self.added_w = None,
        }
        self.hint_max_w = self.heat.power_hint_w(devices, 1.0);
    }

    pub fn take_events(&mut self) -> Vec<WorkloadEvent> {
        std::mem::take(&mut self.events)
    }

    /// Stop everything now (app shutting down).
    pub fn shutdown(&mut self, ts: f64) {
        self.stop_heat(ts, "HashHeater is closing".into());
    }

    pub fn status(&self) -> WorkloadStatus {
        WorkloadStatus {
            mode: self.mode,
            state: self.state,
            running: self.heat.running(),
            intensity_pct: self.intensity * 100.0,
            effective_pct: self.heat.effective() * 100.0,
            workload: (self.mode == Mode::Heat).then(|| self.heat.label()),
            threads: self.heat.threads(),
            guard: self.guard_state.clone(),
            limits: self.limits,
            added_w: self.added_w,
            hint_max_w: self.hint_max_w,
            since: self.since,
            stopped: self.stopped.clone(),
            blocked: self.blocked.clone(),
            modes: [Mode::Off, Mode::Heat, Mode::Science, Mode::Mining]
                .into_iter()
                .map(|m| ModeInfo { mode: m, availability: self.mode_availability(m) })
                .collect(),
        }
    }
}

impl Drop for WorkloadManager {
    fn drop(&mut self) {
        self.heat.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sensors::cpu;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// Counts calls instead of heating.
    #[derive(Clone, Default)]
    struct Probe {
        starts: Arc<AtomicUsize>,
        stops: Arc<AtomicUsize>,
        on: Arc<std::sync::atomic::AtomicBool>,
    }
    struct Fake(Probe, f64);
    impl Workload for Fake {
        fn kind(&self) -> WorkloadKind {
            WorkloadKind::CpuHeat
        }
        fn label(&self) -> String {
            "fake".into()
        }
        fn availability(&self) -> Availability {
            Availability::Available
        }
        fn heats(&self) -> &'static [DeviceKind] {
            &[DeviceKind::Cpu]
        }
        fn start(&mut self, i: f64, _: Instant) -> anyhow::Result<()> {
            self.0.starts.fetch_add(1, Ordering::SeqCst);
            self.0.on.store(true, Ordering::SeqCst);
            self.1 = i;
            Ok(())
        }
        fn set_intensity(&mut self, i: f64) {
            self.1 = i;
        }
        fn renew(&mut self, _: Instant) {}
        fn stop(&mut self) {
            if self.0.on.swap(false, Ordering::SeqCst) {
                self.0.stops.fetch_add(1, Ordering::SeqCst);
            }
        }
        fn running(&self) -> bool {
            self.0.on.load(Ordering::SeqCst)
        }
        fn effective(&self) -> f64 {
            self.1
        }
    }

    fn cpu(t: f64) -> Vec<DeviceSample> {
        let mut d = DeviceSample::new("cpu", DeviceKind::Cpu, "AMD Ryzen 7 5700X 8-Core Processor");
        d.temp_c = Some(Reading::measured(t));
        vec![d]
    }

    fn setup() -> (WorkloadManager, Probe, Instant) {
        let p = Probe::default();
        let m = WorkloadManager::new(Box::new(Fake(p.clone(), 0.0)), &WorkloadConfig::default());
        (m, p, Instant::now())
    }

    fn tick(m: &mut WorkloadManager, t: f64, at: Instant, heat: f64) {
        m.tick(&cpu(t), Some(Reading::measured(heat)), &WorkloadConfig::default(), at, 0.0);
    }

    #[test]
    fn off_by_default_and_never_starts_alone() {
        let (mut m, p, t0) = setup();
        for i in 0..5 {
            tick(&mut m, 50.0, t0 + Duration::from_secs(i), 100.0);
        }
        assert_eq!(p.starts.load(Ordering::SeqCst), 0);
        assert_eq!(m.status().state, RunState::Off);
    }

    #[test]
    fn heat_mode_starts_on_tick_and_off_stops_at_once() {
        let (mut m, p, t0) = setup();
        m.set(Some(Mode::Heat), Some(20.0), 0.0).unwrap();
        assert_eq!(p.starts.load(Ordering::SeqCst), 0, "waits for a guard check");
        tick(&mut m, 50.0, t0, 100.0);
        assert_eq!(p.starts.load(Ordering::SeqCst), 1);
        let s = m.status();
        assert!(s.running && s.state == RunState::Running && (s.effective_pct - 20.0).abs() < 1e-9);
        m.set(Some(Mode::Off), None, 1.0).unwrap();
        assert_eq!(p.stops.load(Ordering::SeqCst), 1, "stops without waiting for a tick");
        assert_eq!(m.status().stopped.unwrap().reason, "turned off");
        let kinds: Vec<_> = m.take_events().iter().map(|e| e.kind).collect();
        assert_eq!(kinds, ["workload.intensity", "workload.mode", "workload.start", "workload.mode", "workload.stop"]);
    }

    #[test]
    fn guard_trip_pauses_and_rearm_resumes() {
        let (mut m, p, t0) = setup();
        m.set(Some(Mode::Heat), None, 0.0).unwrap();
        tick(&mut m, 60.0, t0, 100.0);
        tick(&mut m, 90.0, t0 + Duration::from_secs(1), 180.0);
        let s = m.status();
        assert_eq!(s.state, RunState::Paused);
        assert!(!s.running);
        assert!(s.stopped.unwrap().reason.contains("limit 90"));
        tick(&mut m, 85.0, t0 + Duration::from_secs(2), 100.0);
        assert_eq!(m.status().state, RunState::Paused, "not cool enough yet");
        tick(&mut m, 79.0, t0 + Duration::from_secs(3), 100.0);
        assert_eq!(m.status().state, RunState::Running);
        assert_eq!(p.starts.load(Ordering::SeqCst), 2);
        let kinds: Vec<_> = m.take_events().iter().map(|e| e.kind).collect();
        assert!(kinds.contains(&"workload.guard.trip") && kinds.contains(&"workload.guard.rearm"));
        assert_eq!(kinds.iter().filter(|k| **k == "workload.guard.trip").count(), 1, "one event per trip");
    }

    #[test]
    fn stale_ticks_and_missing_temperature_fail_cold() {
        let (mut m, p, t0) = setup();
        m.set(Some(Mode::Heat), None, 0.0).unwrap();
        tick(&mut m, 50.0, t0, 100.0);
        tick(&mut m, 50.0, t0 + Duration::from_secs(10), 100.0); // engine hung for 10 s
        assert_eq!(m.status().state, RunState::Paused);
        assert!(matches!(m.status().guard, GuardState::Stale { .. }));
        tick(&mut m, 50.0, t0 + Duration::from_secs(11), 100.0);
        assert_eq!(m.status().state, RunState::Running);
        // CPU temperature gone.
        let mut d = cpu(50.0);
        d[0].temp_c = None;
        m.tick(&d, None, &WorkloadConfig::default(), t0 + Duration::from_secs(12), 0.0);
        assert_eq!(m.status().state, RunState::Paused);
        assert_eq!(p.stops.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn added_watts_against_idle_baseline() {
        let (mut m, _, t0) = setup();
        tick(&mut m, 50.0, t0, 100.0);
        m.set(Some(Mode::Heat), None, 0.0).unwrap();
        tick(&mut m, 50.0, t0 + Duration::from_secs(1), 100.0);
        tick(&mut m, 50.0, t0 + Duration::from_secs(2), 160.0);
        assert!((m.status().added_w.unwrap().value - 60.0).abs() < 1e-9);
        assert!(m.status().hint_max_w.is_none(), "fake gives no hint");
    }

    #[test]
    fn off_after_restart_unless_resume_is_chosen() {
        let p = Probe::default();
        let cfg = WorkloadConfig { last_mode: Mode::Heat, ..Default::default() };
        assert_eq!(WorkloadManager::new(Box::new(Fake(p.clone(), 0.0)), &cfg).mode(), Mode::Off);
        let cfg = WorkloadConfig { on_start: OnStart::Resume, ..cfg };
        let mut m = WorkloadManager::new(Box::new(Fake(p.clone(), 0.0)), &cfg);
        assert_eq!(m.mode(), Mode::Heat);
        assert_eq!(p.starts.load(Ordering::SeqCst), 0, "starts only after a guard check");
        tick(&mut m, 95.0, Instant::now(), 100.0);
        assert_eq!(p.starts.load(Ordering::SeqCst), 0, "too hot: stays off");
        assert_eq!(m.status().state, RunState::Paused);
    }

    #[test]
    fn no_cpu_temperature_blocks_heat_mode_with_a_reason() {
        let (mut m, p, t0) = setup();
        let mut d = cpu(50.0);
        d[0].temp_c = None;
        m.tick(&d, None, &WorkloadConfig::default(), t0, 0.0);
        let b = m.status().blocked.expect("blocked while off");
        assert_eq!(b.code, "no_cpu_temp");
        assert!(b.message.contains("CPU temperature not available"));
        assert_eq!(m.set(Some(Mode::Heat), None, 0.0), Err(b.message));
        assert_eq!(m.mode(), Mode::Off);
        // Temperature back: allowed again.
        tick(&mut m, 50.0, t0 + Duration::from_secs(1), 100.0);
        assert!(m.status().blocked.is_none());
        m.set(Some(Mode::Heat), None, 0.0).unwrap();
        tick(&mut m, 50.0, t0 + Duration::from_secs(2), 100.0);
        assert_eq!(p.starts.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn rejects_bad_input_and_unbuilt_modes() {
        let (mut m, _, _) = setup();
        assert!(m.set(None, Some(120.0), 0.0).is_err());
        assert!(m.set(Some(Mode::Mining), None, 0.0).is_err());
        assert_eq!(m.mode(), Mode::Off);
    }

    #[test]
    fn cpu_hint_from_tdp_table() {
        let w = cpu_load::CpuHeatLoad::new(Some(1));
        let h = w.power_hint_w(&cpu(40.0), 0.5).unwrap();
        assert!((h - (cpu::estimate_power(65.0, 50.0) - cpu::estimate_power(65.0, 0.0))).abs() < 1e-9);
    }
}
