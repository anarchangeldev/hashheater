//! NVIDIA GPUs via NVML (ships with the driver on Windows and Linux).

use super::{Availability, DeviceKind, DeviceSample, Reading, SensorProvider};
use nvml_wrapper::enum_wrappers::device::TemperatureSensor;
use nvml_wrapper::Nvml;

#[derive(Default)]
pub struct NvmlProvider {
    nvml: Option<Nvml>,
}

impl SensorProvider for NvmlProvider {
    fn id(&self) -> &'static str {
        "nvml"
    }
    fn label(&self) -> &'static str {
        "NVIDIA GPU (NVML)"
    }

    fn probe(&mut self) -> Availability {
        match Nvml::init() {
            Ok(nvml) => match nvml.device_count() {
                Ok(0) => Availability::unavailable("no NVIDIA GPU found", None),
                Ok(_) => {
                    self.nvml = Some(nvml);
                    Availability::Available
                }
                Err(e) => Availability::unavailable(format!("NVML error: {e}"), None),
            },
            Err(_) => Availability::unavailable(
                "NVML library not found",
                Some("Install the NVIDIA driver (only relevant if you have an NVIDIA GPU)"),
            ),
        }
    }

    fn sample(&mut self) -> anyhow::Result<Vec<DeviceSample>> {
        let nvml = self.nvml.as_ref().ok_or_else(|| anyhow::anyhow!("not probed"))?;
        let mut out = Vec::new();
        for i in 0..nvml.device_count()? {
            let dev = nvml.device_by_index(i)?;
            let name = dev.name().unwrap_or_else(|_| format!("NVIDIA GPU {i}"));
            let mut s = DeviceSample::new(format!("nvidia:{i}"), DeviceKind::Gpu, name);
            s.power_w = dev.power_usage().ok().map(|mw| Reading::measured(mw as f64 / 1000.0));
            s.temp_c = dev.temperature(TemperatureSensor::Gpu).ok().map(|t| Reading::measured(t as f64));
            s.load_pct = dev.utilization_rates().ok().map(|u| u.gpu as f64);
            s.fan_pct = dev.fan_speed(0).ok().map(|f| f as f64);
            s.power_limit_w = dev.enforced_power_limit().ok().map(|mw| mw as f64 / 1000.0);
            out.push(s);
        }
        Ok(out)
    }
}
