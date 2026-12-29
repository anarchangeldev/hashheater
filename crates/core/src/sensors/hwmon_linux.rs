//! CPU temperature on Linux via hwmon (k10temp, zenpower, coretemp…).
//! No root needed for reading. The device id is `cpu`, so the values merge
//! into the CPU device of the generic CPU provider.
//!
//! The parsing is plain file reading, so it is compiled (and tested) on every
//! platform; the provider is only registered on Linux.

use super::{Availability, DeviceKind, DeviceSample, Reading, SensorProvider, SensorValue};
use std::fs;
use std::path::{Path, PathBuf};

/// hwmon drivers that report the CPU package, best first.
const CPU_DRIVERS: &[&str] = &["k10temp", "zenpower", "coretemp", "cpu_thermal", "soc_thermal"];

/// Labels that mean "the whole CPU", best first.
const PACKAGE_LABELS: &[&str] = &["Tctl", "Tdie", "Package id 0", "CPU Temperature"];

pub struct HwmonCpuProvider {
    root: PathBuf,
    chip: Option<PathBuf>,
}

impl Default for HwmonCpuProvider {
    fn default() -> Self {
        Self::with_root("/sys/class/hwmon")
    }
}

impl HwmonCpuProvider {
    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into(), chip: None }
    }
}

fn read_trim(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

/// The best CPU hwmon chip under `root`.
fn find_cpu_chip(root: &Path) -> Option<PathBuf> {
    let mut chips: Vec<(usize, PathBuf)> = fs::read_dir(root)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let name = read_trim(&p.join("name"))?;
            let rank = CPU_DRIVERS.iter().position(|d| *d == name)?;
            Some((rank, p))
        })
        .collect();
    chips.sort();
    chips.into_iter().next().map(|(_, p)| p)
}

struct Temp {
    label: String,
    celsius: f64,
}

fn read_temps(chip: &Path) -> Vec<Temp> {
    let Ok(entries) = fs::read_dir(chip) else { return Vec::new() };
    let mut out: Vec<(String, Temp)> = entries
        .flatten()
        .filter_map(|e| {
            let file = e.file_name().to_string_lossy().into_owned();
            let stem = file.strip_prefix("temp")?.strip_suffix("_input")?.to_string();
            let milli: f64 = read_trim(&e.path())?.parse().ok()?;
            let label = read_trim(&chip.join(format!("temp{stem}_label"))).unwrap_or_else(|| format!("temp{stem}"));
            Some((stem, Temp { label, celsius: milli / 1000.0 }))
        })
        .collect();
    out.sort_by_key(|(stem, _)| stem.parse::<u32>().unwrap_or(u32::MAX));
    out.into_iter().map(|(_, t)| t).collect()
}

/// The package temperature: a known label, else the hottest sensor.
fn package_temp(temps: &[Temp]) -> Option<f64> {
    PACKAGE_LABELS
        .iter()
        .find_map(|l| temps.iter().find(|t| t.label == *l))
        .map(|t| t.celsius)
        .or_else(|| temps.iter().map(|t| t.celsius).reduce(f64::max))
}

impl SensorProvider for HwmonCpuProvider {
    fn id(&self) -> &'static str {
        "hwmon"
    }
    fn label(&self) -> &'static str {
        "CPU temperature (Linux hwmon)"
    }

    fn probe(&mut self) -> Availability {
        self.chip = find_cpu_chip(&self.root);
        match &self.chip {
            Some(c) if !read_temps(c).is_empty() => Availability::Available,
            _ => Availability::unavailable(
                "no CPU temperature sensor in /sys/class/hwmon",
                Some("load the k10temp (AMD) or coretemp (Intel) kernel module"),
            ),
        }
    }

    fn sample(&mut self) -> anyhow::Result<Vec<DeviceSample>> {
        let Some(chip) = &self.chip else { return Ok(Vec::new()) };
        let temps = read_temps(chip);
        let Some(pkg) = package_temp(&temps) else {
            anyhow::bail!("CPU temperature sensor disappeared");
        };
        let mut s = DeviceSample::new("cpu", DeviceKind::Cpu, "CPU");
        s.temp_c = Some(Reading::measured(pkg));
        s.sensors = temps
            .iter()
            .enumerate()
            .map(|(i, t)| SensorValue {
                id: format!("hwmon/cpu/temperature/{i}"),
                label: t.label.clone(),
                kind: "temperature".into(),
                value: t.celsius,
                unit: "°C".into(),
            })
            .collect();
        Ok(vec![s])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("hh-hwmon-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn chip(root: &Path, dir: &str, name: &str, temps: &[(u32, &str, i64)]) {
        let p = root.join(dir);
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("name"), format!("{name}\n")).unwrap();
        for (i, label, milli) in temps {
            fs::write(p.join(format!("temp{i}_input")), format!("{milli}\n")).unwrap();
            if !label.is_empty() {
                fs::write(p.join(format!("temp{i}_label")), format!("{label}\n")).unwrap();
            }
        }
    }

    #[test]
    fn picks_k10temp_tctl_over_other_chips() {
        let root = fake_root("amd");
        chip(&root, "hwmon0", "nvme", &[(1, "Composite", 41_850)]);
        chip(&root, "hwmon1", "amdgpu", &[(1, "edge", 50_000)]);
        chip(&root, "hwmon2", "k10temp", &[(1, "Tctl", 62_375), (3, "Tccd1", 58_000)]);
        let mut p = HwmonCpuProvider::with_root(&root);
        assert!(p.probe().is_available());
        let s = p.sample().unwrap();
        assert_eq!(s[0].id, "cpu");
        assert_eq!(s[0].temp_c, Some(Reading::measured(62.375)));
        assert_eq!(s[0].sensors.len(), 2);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn coretemp_package_or_hottest_core() {
        let root = fake_root("intel");
        chip(&root, "hwmon3", "coretemp", &[(1, "Package id 0", 55_000), (2, "Core 0", 57_000)]);
        let mut p = HwmonCpuProvider::with_root(&root);
        assert!(p.probe().is_available());
        assert_eq!(p.sample().unwrap()[0].temp_c, Some(Reading::measured(55.0)));

        let root2 = fake_root("arm");
        chip(&root2, "hwmon0", "cpu_thermal", &[(1, "", 48_000), (2, "", 51_500)]);
        let mut p = HwmonCpuProvider::with_root(&root2);
        assert!(p.probe().is_available());
        assert_eq!(p.sample().unwrap()[0].temp_c, Some(Reading::measured(51.5)));
        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&root2).ok();
    }

    #[test]
    fn no_cpu_chip_is_unavailable() {
        let root = fake_root("none");
        chip(&root, "hwmon0", "nvme", &[(1, "Composite", 41_850)]);
        let mut p = HwmonCpuProvider::with_root(&root);
        assert!(!p.probe().is_available());
        fs::remove_dir_all(&root).ok();
    }
}
