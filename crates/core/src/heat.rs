//! Turn per-device samples into "how much am I heating".

use crate::physics::{self, RoomModel, CFM_TO_M3S};
use crate::sensors::{DeviceKind, DeviceSample, Quality, Reading};
use serde::Serialize;

/// Assumptions used where nothing is measured. All user-overridable.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct HeatAssumptions {
    // Values equal to the detected default are not written to the config
    // file, so better defaults in later versions still reach the user.
    /// Motherboard, RAM, drives, fans, RGB… (DC side), W.
    #[serde(skip_serializing_if = "is_default_rest")]
    pub rest_of_system_w: f64,
    /// PSU efficiency at typical load (0–1). Losses are heat too.
    #[serde(skip_serializing_if = "is_default_psu")]
    pub psu_efficiency: f64,
    /// Total case airflow, CFM.
    #[serde(skip_serializing_if = "is_default_airflow")]
    pub case_airflow_cfm: f64,
}

fn is_default_rest(v: &f64) -> bool {
    (*v - HeatAssumptions::default().rest_of_system_w).abs() < 1e-9
}
fn is_default_psu(v: &f64) -> bool {
    (*v - HeatAssumptions::default().psu_efficiency).abs() < 1e-9
}
fn is_default_airflow(v: &f64) -> bool {
    (*v - HeatAssumptions::default().case_airflow_cfm).abs() < 1e-9
}

/// What kind of machine this is, for sensible defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormFactor {
    Desktop,
    Laptop,
    AppleSilicon,
}

impl FormFactor {
    pub fn detect() -> Self {
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            return FormFactor::AppleSilicon;
        }
        if has_battery() {
            FormFactor::Laptop
        } else {
            FormFactor::Desktop
        }
    }
}

#[cfg(target_os = "linux")]
fn has_battery() -> bool {
    std::fs::read_dir("/sys/class/power_supply")
        .map(|d| d.flatten().any(|e| e.file_name().to_string_lossy().starts_with("BAT")))
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn has_battery() -> bool {
    // Intel Macs: every MacBook has a battery, iMac/Mac mini/Mac Pro don't.
    std::process::Command::new("pmset")
        .args(["-g", "batt"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("InternalBattery"))
        .unwrap_or(false)
}

#[cfg(windows)]
fn has_battery() -> bool {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    const NO_BATTERY: u8 = 128;
    const UNKNOWN: u8 = 255;
    // SAFETY: plain data that the call fills in.
    let mut status: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    let known = unsafe { GetSystemPowerStatus(&mut status) } != 0;

    known && status.BatteryFlag != UNKNOWN && status.BatteryFlag & NO_BATTERY == 0
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn has_battery() -> bool {
    false
}

impl HeatAssumptions {
    pub fn for_form_factor(f: FormFactor) -> Self {
        match f {
            FormFactor::Desktop => Self { rest_of_system_w: 40.0, psu_efficiency: 0.90, case_airflow_cfm: 100.0 },
            FormFactor::Laptop => Self { rest_of_system_w: 15.0, psu_efficiency: 0.88, case_airflow_cfm: 25.0 },
            // SoC power already includes memory; the rest is display-less board + SSD.
            FormFactor::AppleSilicon => Self { rest_of_system_w: 8.0, psu_efficiency: 0.90, case_airflow_cfm: 20.0 },
        }
    }
}

impl Default for HeatAssumptions {
    fn default() -> Self {
        static DETECTED: std::sync::OnceLock<FormFactor> = std::sync::OnceLock::new();
        Self::for_form_factor(*DETECTED.get_or_init(FormFactor::detect))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct HeatSummary {
    /// Sum of CPU + GPU power, or the whole computer where that is measured (`rest_w` is 0 then).
    pub components_w: Reading,
    pub rest_w: Reading,
    pub psu_loss_w: Reading,
    /// = wall power = heat delivered to the room.
    pub heat_w: Reading,
    /// Exhaust air temperature above room temperature, K.
    pub exhaust_delta_k: Option<f64>,
    /// Airflow the exhaust estimate assumes, CFM.
    pub airflow_cfm: f64,
}

fn worst(a: Quality, b: Quality) -> Quality {
    if a == Quality::Estimated || b == Quality::Estimated {
        Quality::Estimated
    } else {
        Quality::Measured
    }
}

fn parts(samples: &[DeviceSample]) -> Reading {
    samples.iter().filter_map(|s| s.power_w).fold(Reading::measured(0.0), |sum, p| Reading {
        value: sum.value + p.value,
        quality: worst(sum.quality, p.quality),
    })
}

pub fn summarize(samples: &[DeviceSample], a: &HeatAssumptions) -> HeatSummary {
    let whole = samples.iter().find(|s| s.kind == DeviceKind::Computer).and_then(|s| s.power_w);
    let (components, rest) = match whole {
        Some(all) => (all, Reading::measured(0.0)),
        None => (parts(samples), Reading::estimated(a.rest_of_system_w)),
    };
    let dc = components.value + rest.value;
    let eff = a.psu_efficiency.clamp(0.5, 1.0);
    let wall = dc / eff;
    // At least the power supply's loss is always a guess for now; a smart plug
    // provider will later replace `heat_w` with a measured value.
    let heat_q = Quality::Estimated;
    HeatSummary {
        components_w: components,
        rest_w: rest,
        psu_loss_w: Reading::estimated(wall - dc),
        heat_w: Reading { value: wall, quality: heat_q },
        exhaust_delta_k: physics::exhaust_delta_t(wall, a.case_airflow_cfm * CFM_TO_M3S),
        airflow_cfm: a.case_airflow_cfm,
    }
}

/// Room-level forecast for the UI.
#[derive(Debug, Clone, Serialize)]
pub struct RoomForecast {
    pub equilibrium_c: f64,
    pub time_constant_h: f64,
    /// `None` = never reaches target at this power.
    pub time_to_target_s: Option<f64>,
}

pub fn forecast(model: &RoomModel, current_c: f64, base_c: f64, heat_w: f64, target_c: f64) -> RoomForecast {
    RoomForecast {
        equilibrium_c: model.equilibrium_c(base_c, heat_w),
        time_constant_h: model.time_constant_s() / 3600.0,
        time_to_target_s: model.time_to_reach(current_c, base_c, heat_w, target_c),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_not_frozen_into_the_config_file() {
        let json = serde_json::to_value(HeatAssumptions::default()).unwrap();
        assert_eq!(json, serde_json::json!({}));
        let mut custom = HeatAssumptions::default();
        custom.rest_of_system_w += 5.0;
        let json = serde_json::to_value(custom).unwrap();
        assert!(json.get("rest_of_system_w").is_some() && json.get("psu_efficiency").is_none());
    }

    #[test]
    fn my_pc_at_full_load() {
        let mut gpu = DeviceSample::new("nvidia:0", DeviceKind::Gpu, "RTX 5070");
        gpu.power_w = Some(Reading::measured(250.0));
        let mut cpu = DeviceSample::new("cpu", DeviceKind::Cpu, "5700X");
        cpu.power_w = Some(Reading::estimated(88.0));
        let s = summarize(&[gpu, cpu], &HeatAssumptions::for_form_factor(FormFactor::Desktop));
        assert_eq!(s.components_w.quality, Quality::Estimated);
        assert!((s.heat_w.value - 420.0).abs() < 1.0, "{}", s.heat_w.value);
    }

    #[test]
    fn a_measured_computer_beats_adding_up_its_parts() {
        let mut cpu = DeviceSample::new("cpu", DeviceKind::Cpu, "Apple M1 Max");
        cpu.power_w = Some(Reading::estimated(10.0));
        let mut mac = DeviceSample::new("computer", DeviceKind::Computer, "Whole Mac");
        mac.power_w = Some(Reading::measured(45.0));
        let s = summarize(&[cpu, mac], &HeatAssumptions::for_form_factor(FormFactor::AppleSilicon));
        assert_eq!((s.components_w, s.rest_w.value), (Reading::measured(45.0), 0.0));
        assert!((s.heat_w.value - 50.0).abs() < 1e-9, "{}", s.heat_w.value);
    }
}
