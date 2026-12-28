//! Simulated hardware for development, CI and screenshots.
//!
//! A fake GPU and CPU follow a target load with first-order lag, and their
//! temperatures rise with power. Deterministic given the same time steps.

use super::{Availability, DeviceKind, DeviceSample, Reading, SensorProvider};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

/// The simulated hardware's load, shared with the simulated workload so
/// `--sim` heats (on paper) when heat mode is on. Starts at 100 % (demo).
#[derive(Clone, Debug)]
pub struct SimLoad(Arc<AtomicU64>);

impl Default for SimLoad {
    fn default() -> Self {
        Self(Arc::new(AtomicU64::new(100f64.to_bits())))
    }
}

impl SimLoad {
    pub fn get(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Relaxed))
    }
    /// 0–100 %.
    pub fn set(&self, pct: f64) {
        self.0.store(pct.clamp(0.0, 100.0).to_bits(), Ordering::Relaxed);
    }
}

pub struct SimProvider {
    start: Instant,
    gpu_power: f64,
    cpu_power: f64,
    gpu_temp: f64,
    cpu_temp: f64,
    last: Option<Instant>,
    /// 0–100, what the simulated "workload" asks for.
    pub target_load_pct: f64,
    /// When set, `target_load_pct` follows it.
    pub driven_by: Option<SimLoad>,
}

impl Default for SimProvider {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            gpu_power: 15.0,
            cpu_power: 16.0,
            gpu_temp: 35.0,
            cpu_temp: 38.0,
            last: None,
            target_load_pct: 100.0,
            driven_by: None,
        }
    }
}

const GPU_IDLE_W: f64 = 15.0;
const GPU_MAX_W: f64 = 250.0;
const CPU_IDLE_W: f64 = 16.0;
const CPU_MAX_W: f64 = 88.0;

/// Move `x` towards `target` with time constant `tau_s`.
fn approach(x: f64, target: f64, dt: f64, tau_s: f64) -> f64 {
    target + (x - target) * (-dt / tau_s).exp()
}

impl SimProvider {
    /// Advance the simulation by `dt` seconds.
    pub fn step(&mut self, dt: f64) {
        let l = (self.target_load_pct / 100.0).clamp(0.0, 1.0);
        // A little wobble so charts look alive.
        let t = self.start.elapsed().as_secs_f64();
        let wobble = 1.0 + 0.03 * (t / 7.0).sin();
        self.gpu_power = approach(self.gpu_power, (GPU_IDLE_W + (GPU_MAX_W - GPU_IDLE_W) * l) * wobble, dt, 3.0);
        self.cpu_power = approach(self.cpu_power, CPU_IDLE_W + (CPU_MAX_W - CPU_IDLE_W) * l, dt, 2.0);
        self.gpu_temp = approach(self.gpu_temp, 30.0 + self.gpu_power * 0.17, dt, 60.0);
        self.cpu_temp = approach(self.cpu_temp, 32.0 + self.cpu_power * 0.45, dt, 30.0);
    }
}

impl SensorProvider for SimProvider {
    fn id(&self) -> &'static str {
        "sim"
    }
    fn label(&self) -> &'static str {
        "Simulated hardware"
    }
    fn probe(&mut self) -> Availability {
        Availability::Available
    }

    fn sample(&mut self) -> anyhow::Result<Vec<DeviceSample>> {
        let now = Instant::now();
        let dt = self.last.map_or(1.0, |l| (now - l).as_secs_f64());
        self.last = Some(now);
        if let Some(l) = &self.driven_by {
            self.target_load_pct = l.get();
        }
        self.step(dt);
        let l = self.target_load_pct;

        let mut gpu = DeviceSample::new("sim:gpu", DeviceKind::Gpu, "Simulated GPU");
        gpu.power_w = Some(Reading::measured(self.gpu_power));
        gpu.temp_c = Some(Reading::measured(self.gpu_temp));
        gpu.load_pct = Some(l);
        gpu.fan_pct = Some((30.0 + (self.gpu_temp - 40.0) * 1.5).clamp(30.0, 100.0));
        gpu.power_limit_w = Some(GPU_MAX_W);

        let mut cpu = DeviceSample::new("sim:cpu", DeviceKind::Cpu, "Simulated CPU");
        cpu.power_w = Some(Reading::measured(self.cpu_power));
        // `HASHHEATER_SIM_NO_CPU_TEMP=1`: a machine without a CPU temperature (e.g. a Mac).
        if std::env::var_os("HASHHEATER_SIM_NO_CPU_TEMP").is_none() {
            cpu.temp_c = Some(Reading::measured(self.cpu_temp));
        }
        cpu.load_pct = Some(l);
        Ok(vec![gpu, cpu])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ramps_up_to_full_load() {
        let mut s = SimProvider::default();
        for _ in 0..600 {
            s.step(1.0);
        }
        assert!((s.gpu_power - GPU_MAX_W).abs() < GPU_MAX_W * 0.05);
        assert!(s.gpu_temp > 60.0 && s.gpu_temp < 80.0, "{}", s.gpu_temp);
    }

    #[test]
    fn cools_down_at_idle() {
        let mut s = SimProvider { target_load_pct: 0.0, ..Default::default() };
        for _ in 0..600 {
            s.step(1.0);
        }
        assert!(s.gpu_power < 20.0);
    }
}
