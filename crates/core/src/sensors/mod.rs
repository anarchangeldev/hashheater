//! Sensor providers: "use whatever is there".
//!
//! Each provider probes for its data source and reports whether it is
//! available. Unavailable providers are re-probed periodically, so data
//! starts showing up as soon as e.g. a driver is installed or the app is
//! restarted with more privileges.

use serde::Serialize;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
pub mod amdgpu_linux;
pub mod cpu;
pub mod hwmon_linux;
#[cfg(windows)]
pub mod lhm;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(feature = "nvidia")]
pub mod nvidia;
pub mod sim;

/// Whether a value came from a real sensor or was estimated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Quality {
    Measured,
    Estimated,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Reading {
    pub value: f64,
    pub quality: Quality,
}

impl Reading {
    pub fn measured(value: f64) -> Self {
        Self { value, quality: Quality::Measured }
    }
    pub fn estimated(value: f64) -> Self {
        Self { value, quality: Quality::Estimated }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Cpu,
    Gpu,
    /// Motherboard sensors (Super I/O): board temperatures, fans.
    Board,
    /// SSDs and hard drives.
    Storage,
    /// The whole machine: a sensor that measures everything it draws.
    Computer,
}

/// Any other sensor value of a device, for detail views.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SensorValue {
    pub id: String,
    pub label: String,
    /// "temperature", "fan", "power", "control", "load"…
    pub kind: String,
    pub value: f64,
    pub unit: String,
}

/// One snapshot of one device.
#[derive(Debug, Clone, Serialize)]
pub struct DeviceSample {
    /// Stable id, e.g. `nvidia:0`, `amdgpu:card1`, `cpu`.
    pub id: String,
    pub kind: DeviceKind,
    pub name: String,
    pub power_w: Option<Reading>,
    pub temp_c: Option<Reading>,
    pub load_pct: Option<f64>,
    pub fan_pct: Option<f64>,
    pub power_limit_w: Option<f64>,
    /// Further sensors (board temperatures, fan speeds…).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sensors: Vec<SensorValue>,
}

impl DeviceSample {
    pub fn new(id: impl Into<String>, kind: DeviceKind, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind,
            name: name.into(),
            power_w: None,
            temp_c: None,
            load_pct: None,
            fan_pct: None,
            power_limit_w: None,
            sensors: Vec::new(),
        }
    }

    /// Fill gaps in `self` from `other` (same device from another source).
    /// Measured values win over estimates.
    pub fn merge(&mut self, other: DeviceSample) {
        fn pick(a: &mut Option<Reading>, b: Option<Reading>) {
            match (a.as_ref(), b) {
                (None, Some(b)) => *a = Some(b),
                (Some(x), Some(b)) if x.quality == Quality::Estimated && b.quality == Quality::Measured => *a = Some(b),
                _ => {}
            }
        }
        pick(&mut self.power_w, other.power_w);
        pick(&mut self.temp_c, other.temp_c);
        self.load_pct = self.load_pct.or(other.load_pct);
        self.fan_pct = self.fan_pct.or(other.fan_pct);
        self.power_limit_w = self.power_limit_w.or(other.power_limit_w);
        for sv in other.sensors {
            if !self.sensors.iter().any(|x| x.id == sv.id) {
                self.sensors.push(sv);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Availability {
    Available,
    Unavailable {
        reason: String,
        /// What the user can do to enable it.
        hint: Option<String>,
    },
}

impl Availability {
    pub fn unavailable(reason: impl Into<String>, hint: Option<&str>) -> Self {
        Availability::Unavailable { reason: reason.into(), hint: hint.map(str::to_owned) }
    }
    pub fn is_available(&self) -> bool {
        matches!(self, Availability::Available)
    }
}

pub trait SensorProvider: Send {
    /// Short machine name, e.g. `nvml`.
    fn id(&self) -> &'static str;
    /// Human-friendly name, e.g. `NVIDIA (NVML)`.
    fn label(&self) -> &'static str;
    /// Try to (re)connect to the data source.
    fn probe(&mut self) -> Availability;
    /// Read current values. Only called while available.
    fn sample(&mut self) -> anyhow::Result<Vec<DeviceSample>>;
    /// What the UI can offer while unavailable (start it, install it).
    fn action(&self) -> Option<ProviderAction> {
        None
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderStatus {
    pub id: &'static str,
    pub label: &'static str,
    pub availability: Availability,
    /// What the UI can offer while the provider is unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<ProviderAction>,
}

/// A fix the UI can offer for an unavailable provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderAction {
    /// Installed but not running: `POST /api/providers/{id}/start` starts it.
    Start { label: String, note: Option<String> },
    /// Not installed: link to the official download.
    Install { label: String, url: String },
}

struct Slot {
    provider: Box<dyn SensorProvider>,
    availability: Availability,
    last_probe: Option<Instant>,
}

/// Holds all providers and keeps re-probing the missing ones.
pub struct SensorHub {
    slots: Vec<Slot>,
    reprobe_every: Duration,
    /// Load of the simulated hardware (simulated hubs only).
    sim_load: Option<sim::SimLoad>,
}

impl SensorHub {
    pub fn new(providers: Vec<Box<dyn SensorProvider>>) -> Self {
        Self {
            slots: providers
                .into_iter()
                .map(|provider| Slot {
                    provider,
                    availability: Availability::unavailable("not probed yet", None),
                    last_probe: None,
                })
                .collect(),
            reprobe_every: Duration::from_secs(30),
            sim_load: None,
        }
    }

    /// All providers compiled in for this platform.
    // Which pushes exist depends on the platform, so `vec![]` doesn't fit.
    #[allow(clippy::vec_init_then_push)]
    pub fn with_default_providers() -> Self {
        let mut providers: Vec<Box<dyn SensorProvider>> = Vec::new();
        #[cfg(feature = "nvidia")]
        providers.push(Box::new(nvidia::NvmlProvider::default()));
        providers.push(Box::new(cpu::CpuProvider::default()));
        // After the CPU provider, so its measured power replaces the estimate.
        #[cfg(windows)]
        providers.push(Box::new(lhm::LhmProvider::default()));
        #[cfg(target_os = "linux")]
        providers.push(Box::new(amdgpu_linux::AmdGpuSysfsProvider));
        #[cfg(target_os = "linux")]
        providers.push(Box::new(hwmon_linux::HwmonCpuProvider::default()));
        #[cfg(target_os = "macos")]
        providers.push(Box::new(macos::MacProvider::default()));
        Self::new(providers)
    }

    /// Fake hardware only — for development, CI and screenshots.
    pub fn simulated() -> Self {
        let load = sim::SimLoad::default();
        let mut provider = sim::SimProvider::default();
        provider.driven_by = Some(load.clone());
        Self { sim_load: Some(load), ..Self::new(vec![Box::new(provider)]) }
    }

    /// The simulated hardware's load handle; `None` on real hardware.
    pub fn sim_load(&self) -> Option<sim::SimLoad> {
        self.sim_load.clone()
    }

    pub fn statuses(&self) -> Vec<ProviderStatus> {
        self.slots
            .iter()
            .map(|s| ProviderStatus {
                id: s.provider.id(),
                label: s.provider.label(),
                availability: s.availability.clone(),
                action: (!s.availability.is_available()).then(|| s.provider.action()).flatten(),
            })
            .collect()
    }

    /// Re-probe what is due, then sample everything available.
    pub fn poll(&mut self) -> Vec<DeviceSample> {
        let now = Instant::now();
        let mut out: Vec<DeviceSample> = Vec::new();
        for slot in &mut self.slots {
            let due = slot.last_probe.is_none_or(|t| now - t >= self.reprobe_every);
            if !slot.availability.is_available() && due {
                slot.availability = slot.provider.probe();
                slot.last_probe = Some(now);
            }
            if slot.availability.is_available() {
                match slot.provider.sample() {
                    Ok(samples) => {
                        // The same device can come from several sources
                        // (e.g. CPU load from sysinfo, CPU power from LHM).
                        for s in samples {
                            match out.iter_mut().find(|o| o.id == s.id) {
                                Some(existing) => existing.merge(s),
                                None => out.push(s),
                            }
                        }
                    }
                    Err(e) => {
                        slot.availability = Availability::unavailable(format!("stopped responding: {e}"), None);
                    }
                }
            }
        }
        drop_guesses(&mut out);
        out
    }
}

/// Next to a measured draw of the whole computer, a part's estimated one says nothing.
fn drop_guesses(devices: &mut [DeviceSample]) {
    if devices.iter().any(|d| d.kind == DeviceKind::Computer && d.power_w.is_some()) {
        for d in devices {
            d.power_w = d.power_w.filter(|p| p.quality == Quality::Measured);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    /// A source that can stop answering; counts how often it is probed.
    #[derive(Clone, Default)]
    struct Flaky {
        broken: Arc<AtomicBool>,
        probes: Arc<AtomicUsize>,
    }

    impl SensorProvider for Flaky {
        fn id(&self) -> &'static str {
            "flaky"
        }
        fn label(&self) -> &'static str {
            "Flaky"
        }
        fn probe(&mut self) -> Availability {
            self.probes.fetch_add(1, Ordering::SeqCst);
            Availability::Available
        }
        fn sample(&mut self) -> anyhow::Result<Vec<DeviceSample>> {
            anyhow::ensure!(!self.broken.load(Ordering::SeqCst), "gone");
            Ok(vec![DeviceSample::new("cpu", DeviceKind::Cpu, "CPU")])
        }
    }

    #[test]
    fn a_provider_that_stops_answering_is_unavailable_until_it_is_probed_again() {
        let flaky = Flaky::default();
        let mut hub = SensorHub::new(vec![Box::new(flaky.clone())]);
        let available = |hub: &SensorHub| hub.statuses()[0].availability.is_available();
        assert_eq!(hub.poll().len(), 1);
        assert_eq!(flaky.probes.load(Ordering::SeqCst), 1);

        flaky.broken.store(true, Ordering::SeqCst);
        assert!(hub.poll().is_empty());
        let reason = Availability::unavailable("stopped responding: gone", None);
        assert_eq!(hub.statuses()[0].availability, reason);

        // It answers again, but it was probed a moment ago: not yet asked.
        flaky.broken.store(false, Ordering::SeqCst);
        assert!(hub.poll().is_empty());
        assert_eq!(flaky.probes.load(Ordering::SeqCst), 1, "waits for the next probe");
        assert!(!available(&hub));

        hub.reprobe_every = Duration::ZERO;
        assert_eq!(hub.poll().len(), 1, "probed and read in the same poll");
        assert_eq!(flaky.probes.load(Ordering::SeqCst), 2);
        assert!(available(&hub));
    }

    #[test]
    fn a_measured_computer_leaves_no_guessed_parts() {
        let part = |id: &str, kind, power| DeviceSample { power_w: Some(power), ..DeviceSample::new(id, kind, id) };
        let parts = [
            part("cpu", DeviceKind::Cpu, Reading::estimated(10.0)),
            part("gpu", DeviceKind::Gpu, Reading::measured(5.0)),
        ];
        let powers = |devices: &[DeviceSample]| devices.iter().map(|d| d.power_w.map(|p| p.value)).collect::<Vec<_>>();

        let mut alone = parts.to_vec();
        drop_guesses(&mut alone);
        assert_eq!(powers(&alone), [Some(10.0), Some(5.0)]);

        let mut with_whole = parts.to_vec();
        with_whole.push(part("computer", DeviceKind::Computer, Reading::measured(20.0)));
        drop_guesses(&mut with_whole);
        assert_eq!(powers(&with_whole), [None, Some(5.0), Some(20.0)]);
    }
}
