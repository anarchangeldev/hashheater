//! Workloads: what actually turns electricity into heat.
//!
//! The engine owns one [`WorkloadManager`]. Every tick it hands the manager
//! fresh sensor readings; the manager runs the [component guard](guard),
//! starts/stops the workload for the chosen [`Mode`] and renews the
//! workload's lease (a dead man's switch: no renewal → the workload idles).
//! Every state change becomes a [`WorkloadEvent`] for the event log.

pub mod claim;
pub mod cpu_load;
pub mod folding;
pub mod gaming;
pub mod guard;
pub mod miner;
pub mod profit;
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
    FoldingAtHome,
    Miner,
    /// A mode with nothing behind it yet.
    NotBuilt,
}

/// Who a science client credits its points to, as the client reports it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ClientIdentity {
    pub user: String,
    pub team: Option<u64>,
    /// Whether the client has a passkey (never the passkey itself).
    pub passkey_set: bool,
}

/// One figure of what the work achieved (hashrate, points per day…).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkStat {
    /// Stable id, e.g. `hashrate`, `ppd`.
    pub id: String,
    pub label: String,
    pub value: f64,
    pub unit: String,
}

impl WorkStat {
    pub fn new(id: &str, label: &str, value: f64, unit: &str) -> Self {
        Self { id: id.into(), label: label.into(), value, unit: unit.into() }
    }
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
    /// Science mode: Folding@home identity.
    pub folding: folding::FoldingConfig,
    /// Mining mode: which miner, pool and wallet (wallet is private).
    pub mining: miner::MiningConfig,
}

impl Default for WorkloadConfig {
    fn default() -> Self {
        Self {
            intensity_pct: 30.0,
            cpu_threads: None,
            guard: GuardLimits::default(),
            on_start: OnStart::Off,
            last_mode: Mode::Off,
            folding: folding::FoldingConfig::default(),
            mining: miner::MiningConfig::default(),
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
        self.folding.validate()?;
        self.mining.validate()?;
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
    /// `now` is the manager's tick time: retries, backoff and waits go by it.
    /// The lease itself is always checked against real time, because it
    /// exists to run out when the manager hangs.
    fn start(&mut self, intensity: f64, lease: Instant, now: Instant) -> anyhow::Result<()>;
    fn set_intensity(&mut self, intensity: f64);
    /// Keep running until `until` (`now` is the manager's tick time).
    fn renew(&mut self, until: Instant, now: Instant);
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
    /// Refresh availability and stats. Called every tick, also while off,
    /// so external clients (Folding@home, miners) show up once installed.
    /// Must not block for long: a second at most. `now` is the manager's tick time.
    fn poll(&mut self, now: Instant) {
        let _ = now;
    }
    /// The saved settings, handed over every tick before `poll`.
    fn configure(&mut self, cfg: &WorkloadConfig) {
        let _ = cfg;
    }
    /// What the work achieved right now, for the UI.
    fn stats(&self) -> Vec<WorkStat> {
        Vec::new()
    }
    /// Whether intensity does anything (some clients are on/off only).
    fn adjustable(&self) -> bool {
        true
    }
    /// A fix the UI can offer while unavailable (start the client…).
    fn action(&self) -> Option<crate::sensors::ProviderAction> {
        None
    }
    /// Who the client credits its work to (science clients).
    fn identity(&self) -> Option<ClientIdentity> {
        None
    }
    /// The person chose this mode again: what waits for a retry tries now.
    fn try_now(&mut self) {}
    /// Things the workload decided by itself (e.g. a miner switching
    /// profiles), for the event log. Drained after every poll.
    fn take_events(&mut self) -> Vec<WorkloadEvent> {
        Vec::new()
    }
}

/// Placeholder for a mode whose workload isn't built in (yet).
pub struct NotBuilt {
    reason: &'static str,
    hint: &'static str,
}

impl NotBuilt {
    pub fn new(reason: &'static str, hint: &'static str) -> Self {
        Self { reason, hint }
    }
}

impl Workload for NotBuilt {
    fn kind(&self) -> WorkloadKind {
        WorkloadKind::NotBuilt
    }
    fn label(&self) -> String {
        "not available".into()
    }
    fn availability(&self) -> Availability {
        Availability::unavailable(self.reason, Some(self.hint))
    }
    fn heats(&self) -> &'static [DeviceKind] {
        &[]
    }
    fn start(&mut self, _: f64, _: Instant, _: Instant) -> anyhow::Result<()> {
        anyhow::bail!("{}", self.reason)
    }
    fn set_intensity(&mut self, _: f64) {}
    fn renew(&mut self, _: Instant, _: Instant) {}
    fn stop(&mut self) {}
    fn running(&self) -> bool {
        false
    }
    fn effective(&self) -> f64 {
        0.0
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
    fn start(&mut self, intensity: f64, _lease: Instant, _now: Instant) -> anyhow::Result<()> {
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
    fn renew(&mut self, _until: Instant, _now: Instant) {}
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
    /// Mode is on and allowed, but nothing heats right now (the miner waits
    /// for a game to close or for its restart).
    Waiting,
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
    /// The workload behind this mode, e.g. "Folding@home".
    pub workload: Option<String>,
    /// A temperature this mode's workload needs is missing.
    pub blocked: Option<Blocked>,
    /// What this mode's workload reports, also while another mode runs
    /// (e.g. Folding@home points while off).
    pub stats: Vec<WorkStat>,
    /// What the UI can offer while unavailable (start or install the client).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<crate::sensors::ProviderAction>,
    /// Who the client credits its points to (this machine only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<ClientIdentity>,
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
    /// Per mode: see [`ModeInfo::blocked`].
    pub blocked: Option<Blocked>,
    pub modes: Vec<ModeInfo>,
    /// What the running workload achieves (hashrate, points…).
    pub stats: Vec<WorkStat>,
    /// Whether the intensity slider does anything for the current mode.
    pub adjustable: bool,
}

impl WorkloadStatus {
    /// For another machine: why a program didn't start can quote what it printed.
    pub fn redact_for_network(&mut self) {
        if let Some(stopped) = self.stopped.as_mut().filter(|s| s.reason.starts_with(FAILED_TO_START)) {
            stopped.reason = FAILED_TO_START.into();
        }
    }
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
            stats: Vec::new(),
            adjustable: true,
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

/// How the reason of a failed start begins; what follows may quote the
/// program, so other machines get only this much.
pub const FAILED_TO_START: &str = "failed to start";

const MODES: [Mode; 3] = [Mode::Heat, Mode::Science, Mode::Mining];

/// How long until a start that failed is tried again.
const RETRY_START_AFTER: std::time::Duration = std::time::Duration::from_secs(30);

/// How long after the first tick the last run's mode may still be resumed.
const RESUME_WITHIN: std::time::Duration = std::time::Duration::from_secs(120);

pub struct WorkloadManager {
    /// One workload per mode, in [`MODES`] order.
    slots: Vec<(Mode, Box<dyn Workload>)>,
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
    blocked: Vec<(Mode, Blocked)>,
    /// `OnStart::Resume` for a mode whose workload is added later.
    pending_resume: Option<Mode>,
    /// When a resume that still can't happen is given up.
    resume_until: Option<Instant>,
    /// The last start failed; when to try again.
    retry_at: Option<Instant>,
    events: Vec<WorkloadEvent>,
}

impl WorkloadManager {
    pub fn new(heat: Box<dyn Workload>, cfg: &WorkloadConfig) -> Self {
        let mut m = Self {
            slots: vec![
                (Mode::Heat, heat),
                (
                    Mode::Science,
                    Box::new(NotBuilt::new("not available here", "Science needs Folding@home on this machine")),
                ),
                (Mode::Mining, Box::new(NotBuilt::new("not available here", "Mining isn't available on this machine"))),
            ],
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
            blocked: Vec::new(),
            pending_resume: None,
            resume_until: None,
            retry_at: None,
            events: Vec::new(),
        };
        if cfg.on_start == OnStart::Resume && cfg.last_mode != Mode::Off {
            m.pending_resume = Some(cfg.last_mode);
            m.try_resume();
        }
        m
    }

    /// For a HashHeater next to one that heats already: no mode can be used.
    pub fn idle_beside_another(cfg: &WorkloadConfig) -> Self {
        let nothing = || {
            Box::new(NotBuilt::new(
                "another HashHeater on this computer does the heating",
                "Another HashHeater on this computer does the heating. Close it, then start this one again.",
            ))
        };

        Self::new(nothing(), cfg).with_workload(Mode::Science, nothing()).with_workload(Mode::Mining, nothing())
    }

    /// Put `workload` behind `mode` (Science, Mining; Heat replaces the heat load).
    pub fn with_workload(mut self, mode: Mode, workload: Box<dyn Workload>) -> Self {
        if let Some(slot) = self.slots.iter_mut().find(|(m, _)| *m == mode) {
            slot.1.stop();
            slot.1 = workload;
        }
        self.try_resume();
        self
    }

    fn try_resume(&mut self) {
        let Some(mode) = self.pending_resume else { return };
        if self.mode_availability(mode).is_available() {
            self.pending_resume = None;
            self.mode = mode;
            self.event(
                Level::Info,
                "workload.resume",
                format!("Resuming {} mode from the last run (after a guard check)", mode.label()),
            );
        }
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

    fn slot(&self, mode: Mode) -> Option<&dyn Workload> {
        self.slots.iter().find(|(m, _)| *m == mode).map(|(_, w)| w.as_ref())
    }

    fn slot_mut(&mut self, mode: Mode) -> Option<&mut Box<dyn Workload>> {
        self.slots.iter_mut().find(|(m, _)| *m == mode).map(|(_, w)| w)
    }

    /// The workload of the current mode.
    fn current(&self) -> Option<&dyn Workload> {
        self.slot(self.mode)
    }

    fn mode_availability(&self, mode: Mode) -> Availability {
        match mode {
            Mode::Off => Availability::Available,
            m => self.slot(m).map_or_else(|| Availability::unavailable("unknown mode", None), |w| w.availability()),
        }
    }

    fn blocked_for(&self, mode: Mode) -> Option<&Blocked> {
        self.blocked.iter().find(|(m, _)| *m == mode).map(|(_, b)| b)
    }

    fn any_started(&self) -> bool {
        self.slots.iter().any(|(_, w)| w.started())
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
            if let Some(b) = self.blocked_for(m) {
                return Err(b.message.clone());
            }
        }
        if let Some(p) = intensity_pct {
            let new = p / 100.0;
            if (new - self.intensity).abs() > 1e-9 {
                self.intensity = new;
                let mode = self.mode;
                if let Some(w) = self.slot_mut(mode).filter(|w| w.started()) {
                    w.set_intensity(new);
                }
                self.event(Level::Info, "workload.intensity", format!("Intensity set to {p:.0} %"));
            }
        }
        // Whatever the person chose now counts, not the last run's mode, and
        // choosing a mode that failed tries it again at once.
        if mode.is_some() {
            self.pending_resume = None;
            self.retry_at = None;
        }
        if let Some(m) = mode.filter(|m| *m == self.mode && *m != Mode::Off) {
            if let Some(w) = self.slot_mut(m) {
                w.try_now();
            }
        }
        if let Some(m) = mode.filter(|m| *m != self.mode) {
            let before = self.mode;
            self.mode = m;
            self.event(Level::Info, "workload.mode", format!("Mode {} → {}", before.label(), m.label()));
            let reason = if m == Mode::Off { "turned off".to_string() } else { format!("switched to {}", m.label()) };
            self.stop_all(ts, reason);
            self.state = if m == Mode::Off { RunState::Off } else { RunState::Paused };
        }
        Ok(())
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Stop the started workloads of every mode but `keep`. Returns their labels.
    fn stop_started(&mut self, keep: Mode) -> Vec<String> {
        let mut stopped = Vec::new();
        for (_, w) in self.slots.iter_mut().filter(|(m, w)| *m != keep && w.started()) {
            w.stop();
            stopped.push(w.label());
        }
        stopped
    }

    /// Stop every started workload.
    fn stop_all(&mut self, ts: f64, reason: String) {
        let stopped = self.stop_started(Mode::Off);
        if !stopped.is_empty() {
            self.since = None;
            for label in stopped {
                self.event(Level::Info, "workload.stop", format!("{label} stopped: {reason}"));
            }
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
        self.poll_all(cfg, now);
        self.resume_or_give_up(now);
        self.update_blocked(devices);
        let dt = self.check_guard(devices, now);
        self.stop_strays();
        if !self.start_or_renew(heat_w, now, ts) {
            return;
        }
        self.track_heat(devices, heat_w, dt);
    }

    /// Hand every workload the settings and let it look around.
    fn poll_all(&mut self, cfg: &WorkloadConfig, now: Instant) {
        for (_, w) in self.slots.iter_mut() {
            w.configure(cfg);
            w.poll(now);
            self.events.extend(w.take_events());
        }
    }

    fn resume_or_give_up(&mut self, now: Instant) {
        self.try_resume();
        // Resuming is for the start: work must not begin by itself hours
        // later, when what was missing turns up.
        if self.pending_resume.is_some() && now > *self.resume_until.get_or_insert(now + RESUME_WITHIN) {
            self.pending_resume = None;
        }
    }

    /// Can each mode run here at all? Known even while off, so UIs can say so.
    fn update_blocked(&mut self, devices: &[DeviceSample]) {
        self.blocked = self
            .slots
            .iter()
            .filter_map(|(m, w)| {
                let k = guard::missing_kind(&self.limits, devices, w.heats())?;
                Some((*m, Blocked { code: guard::missing_code(k), message: guard::missing_message(k) }))
            })
            .collect();
    }

    /// Run the guard and tell of its changes. Returns the seconds since the last tick.
    fn check_guard(&mut self, devices: &[DeviceSample], now: Instant) -> f64 {
        let age = self.last_tick.map(|t| now.saturating_duration_since(t)).unwrap_or_default();
        let dt = age.as_secs_f64().max(0.0);
        self.last_tick = Some(now);
        let required: &[DeviceKind] = match self.current() {
            Some(w) if self.mode != Mode::Off => w.heats(),
            _ => &[],
        };
        let verdict = self.guard.check(&self.limits, devices, age, required, now);
        if verdict != self.guard_state {
            let same_kind = std::mem::discriminant(&verdict) == std::mem::discriminant(&self.guard_state);
            let was_ok = self.guard_state.is_ok();
            self.guard_state = verdict.clone();
            // Nothing to pause while off, and temperature updates within the
            // same trip are not new events.
            if self.mode != Mode::Off && !(same_kind && matches!(verdict, GuardState::Tripped { .. })) {
                if verdict.is_ok() {
                    if !was_ok {
                        self.event(Level::Info, "workload.guard.rearm", "Guard re-armed: temperatures fine".into());
                    }
                } else {
                    let kind = match verdict {
                        GuardState::Tripped { .. } => "workload.guard.trip",
                        GuardState::Stale { .. } => "workload.guard.stale",
                        _ => "workload.guard.missing",
                    };
                    self.event(Level::Warning, kind, format!("Guard: {}", verdict.describe()));
                }
            }
        }
        dt
    }

    /// The work runs: since when, and the event.
    fn started(&mut self, label: &str, ts: f64) {
        self.since = Some(ts);
        let pct = self.intensity * 100.0;
        self.event(Level::Info, "workload.start", format!("{label} started at {pct:.0} %"));
    }

    /// Only the current mode's workload may run.
    fn stop_strays(&mut self) {
        for label in self.stop_started(self.mode) {
            self.event(Level::Warning, "workload.stop", format!("{label} stopped: not the current mode"));
        }
    }

    /// Start, renew or stop the current mode's workload as the guard
    /// allows. False when the mode has no workload (the tick ends there).
    fn start_or_renew(&mut self, heat_w: Option<Reading>, now: Instant, ts: f64) -> bool {
        let mode = self.mode;
        let lease = now + std::time::Duration::from_secs_f64(self.limits.stale_after_s);
        let want = mode != Mode::Off && self.guard_state.is_ok();
        let intensity = self.intensity;
        // What the work adds is told against the idle machine: look at that first.
        let idle_known = self.baseline_w.is_some() || heat_w.is_none();
        if want {
            let may_start = idle_known && self.retry_at.is_none_or(|at| now >= at);
            let Some(w) = self.slot_mut(mode) else { return false };
            if w.started() {
                w.set_intensity(intensity);
                w.renew(lease, now);
                let running = w.running();
                let label = w.label();
                self.state = if running { RunState::Running } else { RunState::Waiting };
                // On but waiting until now (a miner's next try): it starts heating.
                if running && self.since.is_none() {
                    self.started(&label, ts);
                }
            } else if may_start {
                let label = w.label();
                match w.start(intensity, lease, now) {
                    Ok(()) => {
                        let running = w.running();
                        self.state = if running { RunState::Running } else { RunState::Waiting };
                        self.retry_at = None;
                        // Only work that runs has started; on but waiting is told by the workload.
                        if running {
                            self.started(&label, ts);
                        }
                    }
                    Err(e) => {
                        self.state = RunState::Failed;
                        if self.retry_at.replace(now + RETRY_START_AFTER).is_none() {
                            self.event(Level::Critical, "workload.failed", format!("{label} failed to start: {e}"));
                        }
                        self.stopped = Some(StopInfo { ts, reason: format!("{FAILED_TO_START}: {e}") });
                    }
                }
            }
        } else {
            if self.any_started() {
                let reason = self.guard_state.describe();
                self.stop_all(ts, reason);
            }
            self.state = match self.mode {
                Mode::Off => RunState::Off,
                _ if self.state == RunState::Failed => RunState::Failed,
                _ => RunState::Paused,
            };
        }
        true
    }

    /// Added heat = heat now − heat while idle. While the work waits, any
    /// extra heat is someone else's (a game's): neither ours nor idle.
    fn track_heat(&mut self, devices: &[DeviceSample], heat_w: Option<Reading>, dt: f64) {
        let running = self.slots.iter().any(|(_, w)| w.running());
        match (heat_w, self.any_started()) {
            (Some(h), false) => {
                let a = if self.baseline_w.is_none() { 1.0 } else { (dt / BASELINE_TAU_S).clamp(0.0, 1.0) };
                self.baseline_w = Some(self.baseline_w.map_or(h.value, |b| b + a * (h.value - b)));
                self.added_w = None;
            }
            (Some(h), true) => {
                self.added_w = self
                    .baseline_w
                    .filter(|_| running)
                    .map(|b| Reading { value: (h.value - b).max(0.0), quality: h.quality });
            }
            (None, _) => self.added_w = None,
        }
        let shown = if self.mode == Mode::Off { Mode::Heat } else { self.mode };
        self.hint_max_w = self.slot(shown).and_then(|w| w.power_hint_w(devices, 1.0));
    }

    pub fn take_events(&mut self) -> Vec<WorkloadEvent> {
        std::mem::take(&mut self.events)
    }

    /// Stop everything now (app shutting down).
    pub fn shutdown(&mut self, ts: f64) {
        self.stop_all(ts, "HashHeater is closing".into());
    }

    pub fn status(&self) -> WorkloadStatus {
        let cur = self.current().filter(|_| self.mode != Mode::Off);
        let shown = cur.or_else(|| self.slot(Mode::Heat));
        WorkloadStatus {
            mode: self.mode,
            state: self.state,
            running: cur.is_some_and(|w| w.running()),
            intensity_pct: self.intensity * 100.0,
            effective_pct: cur.map_or(0.0, |w| w.effective()) * 100.0,
            workload: cur.map(|w| w.label()),
            threads: shown.and_then(|w| w.threads()),
            guard: self.guard_state.clone(),
            limits: self.limits,
            added_w: self.added_w,
            hint_max_w: self.hint_max_w,
            since: self.since,
            stopped: self.stopped.clone(),
            blocked: self.blocked_for(Mode::Heat).cloned(),
            modes: std::iter::once(Mode::Off)
                .chain(MODES)
                .map(|m| {
                    let (w, availability) = (self.slot(m), self.mode_availability(m));
                    ModeInfo {
                        mode: m,
                        workload: w.filter(|w| w.kind() != WorkloadKind::NotBuilt).map(|w| w.label()),
                        blocked: self.blocked_for(m).cloned(),
                        stats: w.map(|w| w.stats()).unwrap_or_default(),
                        action: w.filter(|_| !availability.is_available()).and_then(|w| w.action()),
                        client: w.and_then(|w| w.identity()),
                        availability,
                    }
                })
                .collect(),
            stats: cur.map(|w| w.stats()).unwrap_or_default(),
            adjustable: shown.is_none_or(|w| w.adjustable()),
        }
    }
}

impl Drop for WorkloadManager {
    fn drop(&mut self) {
        for (_, w) in self.slots.iter_mut() {
            w.stop();
        }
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
        /// Started, but nothing heats (a miner waiting for a game to close).
        idle: Arc<std::sync::atomic::AtomicBool>,
        /// Can't be started (a client that is restarting).
        broken: Arc<std::sync::atomic::AtomicBool>,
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
        fn start(&mut self, i: f64, _: Instant, _: Instant) -> anyhow::Result<()> {
            self.0.starts.fetch_add(1, Ordering::SeqCst);
            anyhow::ensure!(!self.0.broken.load(Ordering::SeqCst), "not there");
            self.0.on.store(true, Ordering::SeqCst);
            self.1 = i;
            Ok(())
        }
        fn set_intensity(&mut self, i: f64) {
            self.1 = i;
        }
        fn renew(&mut self, _: Instant, _: Instant) {}
        fn stop(&mut self) {
            if self.0.on.swap(false, Ordering::SeqCst) {
                self.0.stops.fetch_add(1, Ordering::SeqCst);
            }
        }
        fn running(&self) -> bool {
            self.started() && !self.0.idle.load(Ordering::SeqCst)
        }
        fn started(&self) -> bool {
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

    /// A manager that has seen the idle machine once, like any that runs.
    fn setup() -> (WorkloadManager, Probe, Instant) {
        let p = Probe::default();
        let mut m = WorkloadManager::new(Box::new(Fake(p.clone(), 0.0)), &WorkloadConfig::default());
        let t0 = Instant::now();
        tick(&mut m, 50.0, t0, 100.0);

        (m, p, t0)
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
    fn a_hot_machine_with_nothing_turned_on_is_not_an_event() {
        let (mut m, p, t0) = setup();
        for (s, temp_c) in [(0, 60.0), (1, 95.0), (2, 70.0), (3, 95.0)] {
            tick(&mut m, temp_c, t0 + Duration::from_secs(s), 100.0);
        }
        assert!(m.take_events().is_empty(), "nothing was paused");
        assert!(!m.status().guard.is_ok(), "still said on the page");

        m.set(Some(Mode::Heat), None, 4.0).unwrap();
        tick(&mut m, 95.0, t0 + Duration::from_secs(4), 100.0);
        assert_eq!(p.starts.load(Ordering::SeqCst), 0, "and nothing starts on it");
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
    fn work_resumed_at_the_start_knows_what_it_adds() {
        let cfg = WorkloadConfig { on_start: OnStart::Resume, last_mode: Mode::Heat, ..Default::default() };
        let mut m = WorkloadManager::new(Box::new(Fake(Probe::default(), 0.0)), &cfg);
        let t0 = Instant::now();
        for (s, heat) in [(0, 80.0), (1, 80.0), (2, 140.0)] {
            tick(&mut m, 50.0, t0 + Duration::from_secs(s), heat);
        }
        assert_eq!(m.status().state, RunState::Running);
        assert_eq!(m.status().added_w.expect("the idle machine was seen").value, 60.0);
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

    /// A GPU-only workload (like a miner) around the CPU fake.
    struct GpuFake(Fake);
    impl Workload for GpuFake {
        fn kind(&self) -> WorkloadKind {
            WorkloadKind::Miner
        }
        fn label(&self) -> String {
            "gpu fake".into()
        }
        fn availability(&self) -> Availability {
            Availability::Available
        }
        fn heats(&self) -> &'static [DeviceKind] {
            &[DeviceKind::Gpu]
        }
        fn start(&mut self, i: f64, l: Instant, now: Instant) -> anyhow::Result<()> {
            self.0.start(i, l, now)
        }
        fn set_intensity(&mut self, i: f64) {
            self.0.set_intensity(i)
        }
        fn renew(&mut self, l: Instant, now: Instant) {
            self.0.renew(l, now)
        }
        fn stop(&mut self) {
            self.0.stop()
        }
        fn running(&self) -> bool {
            self.0.running()
        }
        fn effective(&self) -> f64 {
            self.0.effective()
        }
        fn stats(&self) -> Vec<WorkStat> {
            vec![WorkStat { id: "hashrate".into(), label: "Hashrate".into(), value: 42.0, unit: "MH/s".into() }]
        }
        fn adjustable(&self) -> bool {
            false
        }
    }

    fn gpu_box(t: f64) -> Vec<DeviceSample> {
        let mut d = cpu(50.0);
        d[0].temp_c = None; // like a Mac before the SMC provider
        let mut g = DeviceSample::new("gpu:0", DeviceKind::Gpu, "GPU");
        g.temp_c = Some(Reading::measured(t));
        d.push(g);
        d
    }

    #[test]
    fn gpu_workload_runs_without_a_cpu_temperature() {
        // Not `setup`: this machine never had one.
        let (heat, gp, t0) = (Probe::default(), Probe::default(), Instant::now());
        let m = WorkloadManager::new(Box::new(Fake(heat.clone(), 0.0)), &WorkloadConfig::default());
        let mut m = m.with_workload(Mode::Mining, Box::new(GpuFake(Fake(gp.clone(), 0.0))));
        let cfg = WorkloadConfig::default();
        m.tick(&gpu_box(60.0), None, &cfg, t0, 0.0);
        let st = m.status();
        assert_eq!(st.blocked.as_ref().map(|b| b.code), Some("no_cpu_temp"));
        let mining = st.modes.iter().find(|x| x.mode == Mode::Mining).unwrap();
        assert!(mining.blocked.is_none());
        assert_eq!(mining.workload.as_deref(), Some("gpu fake"));
        assert!(m.set(Some(Mode::Heat), None, 0.0).is_err());
        m.set(Some(Mode::Mining), None, 0.0).unwrap();
        m.tick(&gpu_box(60.0), None, &cfg, t0 + Duration::from_secs(1), 1.0);
        assert_eq!(gp.starts.load(Ordering::SeqCst), 1);
        assert_eq!(heat.starts.load(Ordering::SeqCst), 0);
        let st = m.status();
        assert!(st.running && !st.adjustable);
        assert_eq!(st.stats[0].value, 42.0);
        // GPU too hot: the guard stops it.
        m.tick(&gpu_box(95.0), None, &cfg, t0 + Duration::from_secs(2), 2.0);
        assert_eq!(gp.stops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn switching_modes_stops_the_previous_workload() {
        let (m, heat, t0) = setup();
        let gp = Probe::default();
        let mut m = m.with_workload(Mode::Mining, Box::new(GpuFake(Fake(gp.clone(), 0.0))));
        let cfg = WorkloadConfig::default();
        let mut d = cpu(50.0);
        d.extend(gpu_box(55.0).into_iter().skip(1));
        m.set(Some(Mode::Heat), None, 0.0).unwrap();
        m.tick(&d, None, &cfg, t0, 0.0);
        assert!(heat.on.load(Ordering::SeqCst));
        m.set(Some(Mode::Mining), None, 1.0).unwrap();
        assert!(!heat.on.load(Ordering::SeqCst), "heat stopped at once");
        m.tick(&d, None, &cfg, t0 + Duration::from_secs(1), 1.0);
        assert!(gp.on.load(Ordering::SeqCst));
        m.set(Some(Mode::Off), None, 2.0).unwrap();
        assert!(!gp.on.load(Ordering::SeqCst));
    }

    #[test]
    fn resume_waits_for_a_workload_added_later() {
        let cfg = WorkloadConfig { on_start: OnStart::Resume, last_mode: Mode::Mining, ..Default::default() };
        let p = Probe::default();
        let m = WorkloadManager::new(Box::new(Fake(p.clone(), 0.0)), &cfg);
        assert_eq!(m.mode(), Mode::Off);
        let m = m.with_workload(Mode::Mining, Box::new(GpuFake(Fake(Probe::default(), 0.0))));
        assert_eq!(m.mode(), Mode::Mining);
    }

    #[test]
    fn a_resume_that_cannot_happen_at_the_start_is_given_up() {
        let cfg = WorkloadConfig { on_start: OnStart::Resume, last_mode: Mode::Mining, ..Default::default() };
        let mut m = WorkloadManager::new(Box::new(Fake(Probe::default(), 0.0)), &cfg);
        let t0 = Instant::now();
        tick(&mut m, 50.0, t0, 100.0);
        assert_eq!(m.pending_resume, Some(Mode::Mining), "still waiting for the miner at the start");

        tick(&mut m, 50.0, t0 + RESUME_WITHIN + Duration::from_secs(1), 100.0);

        assert_eq!(m.pending_resume, None, "mining must not start by itself hours later");
    }

    #[test]
    fn choosing_off_while_off_cancels_the_resume() {
        let cfg = WorkloadConfig { on_start: OnStart::Resume, last_mode: Mode::Mining, ..Default::default() };
        let mut m = WorkloadManager::new(Box::new(Fake(Probe::default(), 0.0)), &cfg);

        m.set(Some(Mode::Off), None, 0.0).unwrap();

        assert_eq!(m.pending_resume, None);
    }

    #[test]
    fn started_but_idle_is_waiting_not_running() {
        let (mut m, p, t0) = setup();
        m.set(Some(Mode::Heat), None, 0.0).unwrap();
        tick(&mut m, 50.0, t0, 100.0);
        assert_eq!(m.status().state, RunState::Running);

        p.idle.store(true, Ordering::SeqCst);
        tick(&mut m, 50.0, t0 + Duration::from_secs(1), 100.0);

        assert_eq!((m.status().state, m.status().running), (RunState::Waiting, false));
        p.idle.store(false, Ordering::SeqCst);
        tick(&mut m, 50.0, t0 + Duration::from_secs(2), 100.0);
        assert_eq!(m.status().state, RunState::Running);
    }

    #[test]
    fn a_failed_start_is_tried_again() {
        let (mut m, p, t0) = setup();
        p.broken.store(true, Ordering::SeqCst);
        m.set(Some(Mode::Heat), None, 0.0).unwrap();
        for s in 0..3 {
            tick(&mut m, 50.0, t0 + Duration::from_secs(s), 100.0);
        }
        assert_eq!((m.status().state, p.starts.load(Ordering::SeqCst)), (RunState::Failed, 1), "not every second");

        p.broken.store(false, Ordering::SeqCst);
        for s in 3..=RETRY_START_AFTER.as_secs() {
            tick(&mut m, 50.0, t0 + Duration::from_secs(s), 100.0);
        }

        assert_eq!(m.status().state, RunState::Running);
    }

    #[test]
    fn one_event_for_a_start_that_keeps_failing() {
        let (mut m, p, t0) = setup();
        p.broken.store(true, Ordering::SeqCst);
        m.set(Some(Mode::Heat), None, 0.0).unwrap();

        for s in 0..=2 * RETRY_START_AFTER.as_secs() {
            tick(&mut m, 50.0, t0 + Duration::from_secs(s), 100.0);
        }

        assert_eq!(p.starts.load(Ordering::SeqCst), 3);
        assert_eq!(m.take_events().iter().filter(|e| e.kind == "workload.failed").count(), 1);
    }

    #[test]
    fn choosing_the_failed_mode_again_tries_at_once() {
        let (mut m, p, t0) = setup();
        p.broken.store(true, Ordering::SeqCst);
        m.set(Some(Mode::Heat), None, 0.0).unwrap();
        tick(&mut m, 50.0, t0, 100.0);
        p.broken.store(false, Ordering::SeqCst);

        m.set(Some(Mode::Heat), None, 0.0).unwrap();
        tick(&mut m, 50.0, t0 + Duration::from_secs(1), 100.0);

        assert_eq!(m.status().state, RunState::Running);
    }

    #[test]
    fn choosing_mining_again_tries_its_miners_at_once() {
        let dir = std::env::temp_dir().join(format!("hh-manager-try-again-{}", std::process::id()));
        let (m, _, t0) = setup();
        let mut m = m.with_workload(Mode::Mining, Box::new(mining_that_cannot_start(&dir)));
        m.set(Some(Mode::Mining), None, 0.0).unwrap();
        tick(&mut m, 50.0, t0, 100.0);
        tick(&mut m, 50.0, t0 + Duration::from_secs(1), 100.0);
        let tries =
            |m: &mut WorkloadManager| m.take_events().iter().filter(|e| e.message.contains("didn't start")).count();
        assert_eq!(tries(&mut m), 1);

        m.set(Some(Mode::Mining), None, 2.0).unwrap();
        tick(&mut m, 50.0, t0 + Duration::from_secs(2), 100.0);
        tick(&mut m, 50.0, t0 + Duration::from_secs(3), 100.0);

        assert_eq!(tries(&mut m), 1, "tried again at once, not after the lane's wait");
        m.set(Some(Mode::Off), None, 4.0).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_games_heat_is_not_ours_while_waiting() {
        let (mut m, p, t0) = setup();
        m.set(Some(Mode::Heat), None, 0.0).unwrap();
        tick(&mut m, 50.0, t0, 100.0);
        p.idle.store(true, Ordering::SeqCst);
        tick(&mut m, 50.0, t0 + Duration::from_secs(1), 300.0);
        assert_eq!(m.status().added_w, None);

        p.idle.store(false, Ordering::SeqCst);
        tick(&mut m, 50.0, t0 + Duration::from_secs(2), 160.0);

        assert_eq!(m.status().added_w.expect("runs again").value, 60.0, "against the idle machine, not the game");
    }

    #[test]
    fn beside_another_hashheater_nothing_can_be_turned_on() {
        let cfg = WorkloadConfig { on_start: OnStart::Resume, last_mode: Mode::Heat, ..Default::default() };
        let mut m = WorkloadManager::idle_beside_another(&cfg);

        tick(&mut m, 50.0, Instant::now(), 100.0);

        assert_eq!(m.mode(), Mode::Off, "nor resumed");
        for mode in MODES {
            assert!(m.set(Some(mode), None, 0.0).unwrap_err().contains("another HashHeater"), "{mode:?}");
        }
    }

    /// Mining whose only miner can't start: a file that is there but is no program.
    fn mining_that_cannot_start(dir: &std::path::Path) -> miner::MiningWorkload {
        std::fs::create_dir_all(dir).unwrap();
        let bin = dir.join("miner.txt");
        std::fs::write(&bin, "not a program").unwrap();
        let p = miner::MinerProfile {
            id: "sh".into(),
            miner: miner::MinerKind::Custom,
            binary: Some(bin),
            extra_args: vec!["--run".into()],
            custom_heats: miner::CustomHeats::Cpu,
            ..Default::default()
        };
        let ctx = miner::MiningContext {
            mining: miner::MiningConfig {
                selected: Some("sh".into()),
                profiles: vec![p],
                gaming: gaming::GamePause { enabled: false, ..Default::default() },
                ..Default::default()
            },
            price_per_kwh: 5.5,
            currency: "CZK".into(),
        };
        miner::MiningWorkload::new(Box::new(move || ctx.clone()))
    }

    #[test]
    fn mining_that_cannot_start_is_not_running_and_retries_on_the_lanes_backoff() {
        let dir = std::env::temp_dir().join(format!("hh-manager-not-a-miner-{}", std::process::id()));
        let mining = mining_that_cannot_start(&dir);
        let handle = mining.handle();
        let (m, _, t0) = setup();
        let mut m = m.with_workload(Mode::Mining, Box::new(mining));
        m.set(Some(Mode::Mining), None, 0.0).unwrap();

        let attempt = || handle.lock().unwrap().restart.as_ref().map(|r| r.attempt);
        for s in 0..=60 {
            tick(&mut m, 50.0, t0 + Duration::from_secs(s), 100.0);
            let st = m.status();
            assert!(st.state != RunState::Running && !st.running, "{s} s: {:?}", st.state);
            assert_eq!(m.retry_at, None, "{s} s: only the lane plans its next try");
            // What a tick tried is shown from the next tick's poll.
            match s {
                1..=30 => assert_eq!(attempt(), Some(1), "{s} s: the first try, and the lane waits 30 s"),
                31.. => assert_eq!(attempt(), Some(2), "{s} s: the second try at 30 s, on the manager's clock"),
                _ => {}
            }
        }

        let restart = handle.lock().unwrap().restart.clone().expect("the failed try is shown");
        assert!(restart.reason.contains("could not start miner"), "why it failed is told here: {}", restart.reason);
        // The lanes go by the manager's clock: tries at 0 and 30 s, and the
        // third waits 60 s, until 90 s.
        assert_eq!(restart.attempt, 2, "the manager adds no tries of its own");
        assert_eq!(restart.in_s, 30.0);
        m.set(Some(Mode::Off), None, 61.0).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_lanes_retry_falls_due_on_the_managers_clock() {
        let dir = std::env::temp_dir().join(format!("hh-manager-retry-clock-{}", std::process::id()));
        let (m, _, t0) = setup();
        let mut m = m.with_workload(Mode::Mining, Box::new(mining_that_cannot_start(&dir)));
        m.set(Some(Mode::Mining), None, 0.0).unwrap();
        // A workload's events reach the manager at its next tick, so each
        // count is of the tries made one tick (one second) earlier.
        let tries = |m: &mut WorkloadManager, s: u64| {
            tick(m, 50.0, t0 + Duration::from_secs(s), 100.0);
            m.take_events().iter().filter(|e| e.message.contains("didn't start")).count()
        };

        assert_eq!(tries(&mut m, 0), 0);
        assert_eq!(tries(&mut m, 1), 1, "the first try at once");
        let waiting: usize = (2..=30).map(|s| tries(&mut m, s)).sum();
        assert_eq!(waiting, 0, "nothing more through 29 s: the lane waits 30 s");
        assert_eq!(tries(&mut m, 31), 1, "the second try at 30 s, on the manager's clock");
        m.set(Some(Mode::Off), None, 31.0).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_first_failed_try_is_told_and_nothing_is_said_to_have_started() {
        let dir = std::env::temp_dir().join(format!("hh-manager-first-try-{}", std::process::id()));
        let (m, _, t0) = setup();
        let mut m = m.with_workload(Mode::Mining, Box::new(mining_that_cannot_start(&dir)));
        m.set(Some(Mode::Mining), None, 0.0).unwrap();

        tick(&mut m, 50.0, t0, 100.0);
        tick(&mut m, 50.0, t0 + Duration::from_secs(1), 100.0);

        let events = m.take_events();
        let kinds: Vec<_> = events.iter().map(|e| e.kind).collect();
        assert!(!kinds.contains(&"workload.start"), "nothing runs: {kinds:?}");
        let told = events.iter().find(|e| e.kind == "workload.mining.restart").expect("the first try is told");
        assert!(told.message.contains("didn't start"), "{}", told.message);
        assert!(m.status().since.is_none(), "not heating since anything");
        m.set(Some(Mode::Off), None, 2.0).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Mining with one stand-in miner on the CPU that runs until stopped.
    fn mining_that_runs() -> miner::MiningWorkload {
        #[cfg(windows)]
        let (bin, args) = (
            std::path::PathBuf::from(std::env::var("SystemRoot").unwrap_or("C:\\Windows".into()))
                .join("System32\\cmd.exe"),
            vec!["/C".to_string(), "ping -n 30 127.0.0.1 >NUL".to_string()],
        );
        #[cfg(unix)]
        let (bin, args) = (std::path::PathBuf::from("/bin/sh"), vec!["-c".to_string(), "sleep 30".to_string()]);
        let p = miner::MinerProfile {
            id: "sh".into(),
            miner: miner::MinerKind::Custom,
            binary: Some(bin),
            extra_args: args,
            custom_heats: miner::CustomHeats::Cpu,
            ..Default::default()
        };
        let ctx = miner::MiningContext {
            mining: miner::MiningConfig {
                selected: Some("sh".into()),
                profiles: vec![p],
                gaming: gaming::GamePause { enabled: false, ..Default::default() },
                ..Default::default()
            },
            price_per_kwh: 5.5,
            currency: "CZK".into(),
        };
        miner::MiningWorkload::new(Box::new(move || ctx.clone()))
    }

    #[test]
    fn a_guard_trip_stops_what_runs_and_mining_starts_nothing_until_it_rearms() {
        // A plain workload.
        let (mut m, p, t0) = setup();
        m.set(Some(Mode::Heat), None, 0.0).unwrap();
        tick(&mut m, 60.0, t0, 100.0);
        assert!(p.on.load(Ordering::SeqCst));
        tick(&mut m, 95.0, t0 + Duration::from_secs(1), 100.0);
        assert!(!p.on.load(Ordering::SeqCst), "stopped by the trip");
        assert_eq!(p.stops.load(Ordering::SeqCst), 1);

        // Mining, with a real (stand-in) miner.
        let (m, _, t0) = setup();
        let mining = mining_that_runs();
        let handle = mining.handle();
        let mut m = m.with_workload(Mode::Mining, Box::new(mining));
        m.set(Some(Mode::Mining), None, 0.0).unwrap();
        tick(&mut m, 60.0, t0, 100.0);
        assert!(m.status().running, "the stand-in miner runs");
        tick(&mut m, 60.0, t0 + Duration::from_millis(500), 100.0);
        assert_eq!(handle.lock().unwrap().running.as_deref(), Some("sh"), "shown from the next poll");

        tick(&mut m, 95.0, t0 + Duration::from_secs(1), 100.0);
        assert!(!m.any_started(), "the miner is stopped and Mining is no longer on");
        // Still hot: polling every tick starts nothing.
        for s in 2..5 {
            tick(&mut m, 85.0, t0 + Duration::from_secs(s), 100.0);
            assert!(!m.any_started() && !m.status().running, "{s} s");
            assert_eq!(handle.lock().unwrap().running, None);
        }
        assert_eq!(m.status().state, RunState::Paused);

        // Cool again: it starts.
        tick(&mut m, 70.0, t0 + Duration::from_secs(5), 100.0);
        assert!(m.status().running);
        m.set(Some(Mode::Off), None, 6.0).unwrap();
        assert!(!m.any_started());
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
