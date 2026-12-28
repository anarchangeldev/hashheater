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
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderStatus {
    pub id: &'static str,
    pub label: &'static str,
    pub availability: Availability,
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
        }
    }

    /// All providers compiled in for this platform.
    // Which pushes exist depends on the platform, so `vec![]` doesn't fit.
    #[allow(clippy::vec_init_then_push)]
    pub fn with_default_providers() -> Self {
        let mut providers: Vec<Box<dyn SensorProvider>> = Vec::new();
        #[cfg(feature = "nvidia")]
        providers.push(Box::new(nvidia::NvmlProvider::default()));
        #[cfg(target_os = "linux")]
        providers.push(Box::new(amdgpu_linux::AmdGpuSysfsProvider::default()));
        providers.push(Box::new(cpu::CpuProvider::default()));
        Self::new(providers)
    }

    /// Fake hardware only — for development, CI and screenshots.
    pub fn simulated() -> Self {
        Self::new(vec![Box::new(sim::SimProvider::default())])
    }

    pub fn statuses(&self) -> Vec<ProviderStatus> {
        self.slots
            .iter()
            .map(|s| ProviderStatus {
                id: s.provider.id(),
                label: s.provider.label(),
                availability: s.availability.clone(),
            })
            .collect()
    }

    /// Re-probe what is due, then sample everything available.
    pub fn poll(&mut self) -> Vec<DeviceSample> {
        let now = Instant::now();
        let mut out = Vec::new();
        for slot in &mut self.slots {
            let due = slot.last_probe.is_none_or(|t| now - t >= self.reprobe_every);
            if !slot.availability.is_available() && due {
                slot.availability = slot.provider.probe();
                slot.last_probe = Some(now);
            }
            if slot.availability.is_available() {
                match slot.provider.sample() {
                    Ok(mut samples) => out.append(&mut samples),
                    Err(e) => {
                        slot.availability = Availability::unavailable(format!("stopped responding: {e}"), None);
                    }
                }
            }
        }
        out
    }
}
