//! AMD GPUs on Linux via the amdgpu driver's sysfs/hwmon files.
//! No root needed for reading.

use super::{Availability, DeviceKind, DeviceSample, Reading, SensorProvider};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct AmdGpuSysfsProvider {
    cards: Vec<Card>,
}

struct Card {
    name: String,
    device: PathBuf,
    hwmon: Option<PathBuf>,
}

fn read_num(path: &Path) -> Option<f64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn max_temp_c(hwmon: &Path) -> Option<f64> {
    fs::read_dir(hwmon)
        .ok()?
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with("temp") && n.ends_with("_input")
        })
        .filter_map(|e| read_num(&e.path()))
        .map(|milli| milli / 1000.0)
        .reduce(f64::max)
}

/// The amdgpu hwmon directory (there can be several hwmon entries).
fn find_hwmon(device: &Path) -> Option<PathBuf> {
    fs::read_dir(device.join("hwmon"))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| fs::read_to_string(p.join("name")).map(|n| n.trim() == "amdgpu").unwrap_or(false))
}

fn find_cards() -> Vec<Card> {
    let Ok(entries) = fs::read_dir("/sys/class/drm") else { return Vec::new() };
    let mut cards = Vec::new();
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        // card0, card1 … but not card0-DP-1
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let device = e.path().join("device");
        let is_amd = fs::read_to_string(device.join("vendor")).map(|v| v.trim() == "0x1002").unwrap_or(false);
        if !is_amd {
            continue;
        }
        let hwmon = find_hwmon(&device);
        cards.push(Card { name, device, hwmon });
    }
    cards.sort_by(|a, b| a.name.cmp(&b.name));
    cards
}

impl SensorProvider for AmdGpuSysfsProvider {
    fn id(&self) -> &'static str {
        "amdgpu"
    }
    fn label(&self) -> &'static str {
        "AMD GPU (amdgpu sysfs)"
    }

    fn probe(&mut self) -> Availability {
        self.cards = find_cards();
        if self.cards.is_empty() {
            Availability::unavailable("no AMD GPU found", None)
        } else {
            Availability::Available
        }
    }

    fn sample(&mut self) -> anyhow::Result<Vec<DeviceSample>> {
        let mut out = Vec::new();
        for c in &self.cards {
            let mut s =
                DeviceSample::new(format!("amdgpu:{}", c.name), DeviceKind::Gpu, format!("AMD GPU ({})", c.name));
            s.load_pct = read_num(&c.device.join("gpu_busy_percent"));
            if let Some(h) = &c.hwmon {
                // Newer kernels expose power1_average, some only power1_input (µW).
                let p = read_num(&h.join("power1_average")).or_else(|| read_num(&h.join("power1_input")));
                s.power_w = p.map(|uw| Reading::measured(uw / 1e6));
                // Hottest of edge / junction / memory — junction is the one that throttles.
                s.temp_c = max_temp_c(h).map(Reading::measured);
                s.power_limit_w = read_num(&h.join("power1_cap")).map(|uw| uw / 1e6);
                if let (Some(pwm), Some(max)) = (read_num(&h.join("pwm1")), read_num(&h.join("pwm1_max"))) {
                    if max > 0.0 {
                        s.fan_pct = Some(pwm / max * 100.0);
                    }
                }
            }
            out.push(s);
        }
        Ok(out)
    }
}
