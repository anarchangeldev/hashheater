//! CPU load (everywhere) and package power.
//!
//! Power comes from RAPL/powercap on Linux when readable; otherwise it is
//! estimated from load and a TDP guess. Windows/macOS measured power will
//! come from separate providers (LibreHardwareMonitor / powermetrics).

use super::{Availability, DeviceKind, DeviceSample, Reading, SensorProvider};
use sysinfo::{CpuRefreshKind, RefreshKind, System};

pub struct CpuProvider {
    sys: Option<System>,
    tdp_w: f64,
    #[cfg(target_os = "linux")]
    rapl: Option<rapl::Rapl>,
}

impl Default for CpuProvider {
    fn default() -> Self {
        Self {
            sys: None,
            tdp_w: 65.0,
            #[cfg(target_os = "linux")]
            rapl: None,
        }
    }
}

/// Rough package power from utilisation: idle floor + load share of PPT.
/// AMD's PPT is ~1.35 × TDP; Intel PL2 is higher but short-lived.
pub fn estimate_power(tdp_w: f64, load_pct: f64) -> f64 {
    let idle = tdp_w * 0.25;
    let max = tdp_w * 1.35;
    idle + (max - idle) * (load_pct / 100.0).clamp(0.0, 1.0)
}

/// Guess TDP from the CPU model name. Good enough until measured.
pub fn guess_tdp(brand: &str) -> f64 {
    let b = brand.to_lowercase();
    // Order matters: more specific first.
    const TABLE: &[(&str, f64)] = &[
        ("5700x3d", 105.0),
        ("5800x3d", 105.0),
        ("5700x", 65.0),
        ("5600x", 65.0),
        ("5800x", 105.0),
        ("5900x", 105.0),
        ("5950x", 105.0),
        ("7800x3d", 120.0),
        ("7950x", 170.0),
        ("9950x", 170.0),
        ("i9", 125.0),
        ("i7", 125.0),
        ("i5", 65.0),
        ("apple", 30.0),
    ];
    TABLE.iter().find(|(k, _)| b.contains(k)).map_or(65.0, |(_, w)| *w)
}

impl SensorProvider for CpuProvider {
    fn id(&self) -> &'static str {
        "cpu"
    }
    fn label(&self) -> &'static str {
        "CPU (load + power)"
    }

    fn probe(&mut self) -> Availability {
        let mut sys = System::new_with_specifics(RefreshKind::nothing().with_cpu(CpuRefreshKind::everything()));
        sys.refresh_cpu_all();
        if let Some(cpu) = sys.cpus().first() {
            self.tdp_w = guess_tdp(cpu.brand());
        }
        self.sys = Some(sys);
        #[cfg(target_os = "linux")]
        {
            self.rapl = rapl::Rapl::open();
        }
        Availability::Available
    }

    fn sample(&mut self) -> anyhow::Result<Vec<DeviceSample>> {
        let sys = self.sys.as_mut().ok_or_else(|| anyhow::anyhow!("not probed"))?;
        sys.refresh_cpu_all();
        let load = sys.global_cpu_usage() as f64;
        let name = sys.cpus().first().map(|c| c.brand().trim().to_owned()).unwrap_or_else(|| "CPU".into());

        let mut s = DeviceSample::new("cpu", DeviceKind::Cpu, name);
        s.load_pct = Some(load);

        #[cfg(target_os = "linux")]
        let measured = self.rapl.as_mut().and_then(|r| r.power_w());
        #[cfg(not(target_os = "linux"))]
        let measured: Option<f64> = None;

        s.power_w = Some(match measured {
            Some(w) => Reading::measured(w),
            None => Reading::estimated(estimate_power(self.tdp_w, load)),
        });
        Ok(vec![s])
    }
}

#[cfg(target_os = "linux")]
mod rapl {
    use std::time::Instant;

    /// Package energy counter from powercap (works for Intel and for AMD
    /// Zen on recent kernels). Usually root-only since 2020.
    pub struct Rapl {
        path: std::path::PathBuf,
        max_uj: u64,
        last: Option<(u64, Instant)>,
    }

    impl Rapl {
        pub fn open() -> Option<Self> {
            let base = std::path::Path::new("/sys/class/powercap/intel-rapl:0");
            let path = base.join("energy_uj");
            std::fs::read_to_string(&path).ok()?;
            let max_uj = std::fs::read_to_string(base.join("max_energy_range_uj"))
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(u64::MAX);
            Some(Self { path, max_uj, last: None })
        }

        pub fn power_w(&mut self) -> Option<f64> {
            let uj: u64 = std::fs::read_to_string(&self.path).ok()?.trim().parse().ok()?;
            let now = Instant::now();
            let prev = self.last.replace((uj, now))?;
            let dt = (now - prev.1).as_secs_f64();
            if dt <= 0.0 {
                return None;
            }
            let delta = if uj >= prev.0 { uj - prev.0 } else { self.max_uj - prev.0 + uj };
            Some(delta as f64 / 1e6 / dt)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tdp_guess() {
        assert_eq!(guess_tdp("AMD Ryzen 7 5700X 8-Core Processor"), 65.0);
        assert_eq!(guess_tdp("AMD Ryzen 7 5700X3D 8-Core Processor"), 105.0);
    }

    #[test]
    fn power_estimate_bounds() {
        assert!((estimate_power(65.0, 0.0) - 16.25).abs() < 1e-9);
        assert!((estimate_power(65.0, 100.0) - 87.75).abs() < 1e-9);
    }
}
