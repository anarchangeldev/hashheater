//! Built-in CPU heat load: N worker threads doing pointless floating-point
//! maths, duty-cycled to the requested intensity.
//!
//! - Threads run at the lowest priority, so anything else you do wins.
//! - Intensity ramps (no sudden jumps), stopping is immediate.
//! - **Dead man's switch**: workers only run while their lease is renewed.
//!   The engine renews it every tick; if the engine stalls, the threads go
//!   idle on their own within seconds. They also die with the process.

use super::{Workload, WorkloadKind};
use crate::sensors::{cpu, Availability, DeviceKind, DeviceSample};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// One busy/idle cycle. Short enough that temperatures and power see a
/// smooth average, long enough that switching costs nothing.
const PERIOD: Duration = Duration::from_millis(50);
/// Fastest intensity change, fraction per second (0 → 100 % in 5 s).
const RAMP_PER_S: f64 = 0.2;

struct Shared {
    stop: AtomicBool,
    /// Target duty, f64 bits (0..=1).
    target: AtomicU64,
    /// Ramped duty all workers use, f64 bits.
    duty: AtomicU64,
    /// Workers idle after this many ms since `base`.
    lease_ms: AtomicU64,
    base: Instant,
}

impl Shared {
    fn get(a: &AtomicU64) -> f64 {
        f64::from_bits(a.load(Ordering::Relaxed))
    }
    fn set(a: &AtomicU64, v: f64) {
        a.store(v.to_bits(), Ordering::Relaxed);
    }
    fn leased(&self) -> bool {
        (self.base.elapsed().as_millis() as u64) < self.lease_ms.load(Ordering::Relaxed)
    }
}

pub struct CpuHeatLoad {
    threads: usize,
    shared: Option<Arc<Shared>>,
    handles: Vec<JoinHandle<()>>,
}

impl CpuHeatLoad {
    /// `threads`: how many workers; `None` = one per logical core.
    pub fn new(threads: Option<usize>) -> Self {
        let max = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        Self { threads: threads.unwrap_or(max).clamp(1, max), shared: None, handles: Vec::new() }
    }

    /// The duty cycle the workers use right now (after ramping), 0..=1.
    pub fn duty(&self) -> f64 {
        self.shared.as_ref().map_or(0.0, |s| Shared::get(&s.duty))
    }
}

impl Workload for CpuHeatLoad {
    fn kind(&self) -> WorkloadKind {
        WorkloadKind::CpuHeat
    }
    fn label(&self) -> String {
        format!("Built-in CPU heat load ({} threads)", self.threads)
    }
    fn availability(&self) -> Availability {
        Availability::Available
    }
    fn heats(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Cpu]
    }

    fn start(&mut self, intensity: f64, lease: Instant, now: Instant) -> anyhow::Result<()> {
        if self.shared.is_some() {
            self.set_intensity(intensity);
            self.renew(lease, now);
            return Ok(());
        }
        let base = Instant::now();
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            target: AtomicU64::new(intensity.clamp(0.0, 1.0).to_bits()),
            duty: AtomicU64::new(0f64.to_bits()),
            lease_ms: AtomicU64::new(lease.saturating_duration_since(base).as_millis() as u64),
            base,
        });
        // Kept from the first thread on, so `stop` reaches whatever started.
        self.shared = Some(shared.clone());
        for i in 0..self.threads {
            let s = shared.clone();
            let n = self.threads;
            let started =
                std::thread::Builder::new().name(format!("hashheater-heat-{i}")).spawn(move || worker(&s, i, n));
            match started {
                Ok(h) => self.handles.push(h),
                Err(e) => {
                    self.stop();
                    return Err(e.into());
                }
            }
        }

        Ok(())
    }

    fn set_intensity(&mut self, intensity: f64) {
        if let Some(s) = &self.shared {
            Shared::set(&s.target, intensity.clamp(0.0, 1.0));
        }
    }

    fn renew(&mut self, until: Instant, _now: Instant) {
        if let Some(s) = &self.shared {
            s.lease_ms.store(until.saturating_duration_since(s.base).as_millis() as u64, Ordering::Relaxed);
        }
    }

    fn stop(&mut self) {
        if let Some(s) = self.shared.take() {
            s.stop.store(true, Ordering::Relaxed);
            for h in self.handles.drain(..) {
                let _ = h.join();
            }
        }
    }

    fn running(&self) -> bool {
        self.shared.as_ref().is_some_and(|s| s.leased())
    }

    fn effective(&self) -> f64 {
        self.duty()
    }

    fn started(&self) -> bool {
        self.shared.is_some()
    }

    fn threads(&self) -> Option<usize> {
        Some(self.threads)
    }

    fn power_hint_w(&self, devices: &[DeviceSample], intensity: f64) -> Option<f64> {
        let name = devices.iter().find(|d| d.kind == DeviceKind::Cpu)?.name.as_str();
        let tdp = cpu::guess_tdp(name);
        Some(cpu::estimate_power(tdp, intensity * 100.0) - cpu::estimate_power(tdp, 0.0))
    }
}

impl Drop for CpuHeatLoad {
    fn drop(&mut self) {
        self.stop();
    }
}

fn worker(s: &Shared, index: usize, n: usize) {
    lowest_priority();
    // Spread the busy phases so the total load is smooth, not a square wave.
    let offset = PERIOD.mul_f64(index as f64 / n as f64);
    std::thread::sleep(offset);
    let mut x = [1.0f64, 1.1, 1.2, 1.3, 1.4, 1.5, 1.6, 1.7];
    let mut cycle_start = Instant::now();
    while !s.stop.load(Ordering::Relaxed) {
        if !s.leased() {
            // Nobody renewed the lease: the engine stopped or hung. Idle.
            Shared::set(&s.duty, 0.0);
            std::thread::sleep(PERIOD);
            cycle_start = Instant::now();
            continue;
        }
        if index == 0 {
            // Worker 0 ramps the shared duty towards the target.
            let target = Shared::get(&s.target);
            let duty = Shared::get(&s.duty);
            let step = RAMP_PER_S * PERIOD.as_secs_f64();
            Shared::set(&s.duty, duty + (target - duty).clamp(-step, step));
        }
        let duty = Shared::get(&s.duty);
        let busy_until = cycle_start + PERIOD.mul_f64(duty);
        while Instant::now() < busy_until {
            for _ in 0..512 {
                for v in &mut x {
                    *v = v.mul_add(1.000_000_1, 1e-9);
                }
            }
            std::hint::black_box(&mut x);
            if x[0] > 1e300 {
                x = [1.0; 8];
            }
        }
        let next = cycle_start + PERIOD;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        }
        cycle_start = next.max(now - PERIOD);
    }
}

/// Run below everything else: the heat load only uses what nobody wants.
fn lowest_priority() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_IDLE};
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE);
    }
    #[cfg(target_os = "linux")]
    unsafe {
        // Per-thread on Linux: nice 19 for this thread only.
        libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, 19);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_ramps_and_stops() {
        let mut w = CpuHeatLoad::new(Some(1));
        let lease = Instant::now() + Duration::from_secs(5);
        w.start(0.1, lease, Instant::now()).unwrap();
        assert!(w.running());
        std::thread::sleep(Duration::from_millis(300));
        let d = w.duty();
        assert!(d > 0.0 && d <= 0.1 + 1e-9, "ramping up, never above target: {d}");
        w.stop();
        assert!(!w.running());
        assert_eq!(w.handles.len(), 0);
    }

    #[test]
    fn expired_lease_idles_the_workers() {
        let mut w = CpuHeatLoad::new(Some(1));
        w.start(0.1, Instant::now() + Duration::from_millis(100), Instant::now()).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        assert!(!w.running(), "lease expired");
        assert_eq!(w.duty(), 0.0);
        w.renew(Instant::now() + Duration::from_secs(5), Instant::now());
        assert!(w.running());
        w.stop();
    }
}
