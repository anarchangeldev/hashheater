//! AMD GPUs on Linux via the amdgpu driver's sysfs/hwmon files.
//! No root needed for reading.

use super::{Availability, DeviceKind, DeviceSample, Reading, SensorProvider};
use std::fs;
use std::path::{Path, PathBuf};

pub struct AmdGpuSysfsProvider;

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

/// Graphics inside the processor: only those have a northbridge voltage.
fn is_in_the_cpu(hwmon: &Path) -> bool {
    fs::read_to_string(hwmon.join("in1_label")).is_ok_and(|l| l.trim() == "vddnb")
}

/// The amdgpu hwmon directory (there can be several hwmon entries).
fn find_hwmon(device: &Path) -> Option<PathBuf> {
    fs::read_dir(device.join("hwmon"))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| fs::read_to_string(p.join("name")).map(|n| n.trim() == "amdgpu").unwrap_or(false))
}

fn is_asleep(device: &Path) -> bool {
    fs::read_to_string(device.join("power/runtime_status")).is_ok_and(|s| s.trim() == "suspended")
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

impl Card {
    /// The card and, when it is a part of the processor, the processor: the
    /// driver then tells what the whole chip draws.
    fn sample(&self) -> (DeviceSample, Option<DeviceSample>) {
        let mut gpu =
            DeviceSample::new(format!("amdgpu:{}", self.name), DeviceKind::Gpu, format!("AMD GPU ({})", self.name));
        gpu.load_pct = read_num(&self.device.join("gpu_busy_percent"));
        let Some(h) = &self.hwmon else { return (gpu, None) };

        // Hottest of edge / junction / memory — junction is the one that throttles.
        gpu.temp_c = max_temp_c(h).map(Reading::measured);
        if let (Some(pwm), Some(max)) = (read_num(&h.join("pwm1")), read_num(&h.join("pwm1_max"))) {
            if max > 0.0 {
                gpu.fan_pct = Some(pwm / max * 100.0);
            }
        }
        // Newer kernels expose power1_average, some only power1_input (µW).
        let uw = read_num(&h.join("power1_average")).or_else(|| read_num(&h.join("power1_input")));
        let power_w = uw.map(|uw| Reading::measured(uw / 1e6));
        if is_in_the_cpu(h) {
            // Merged into the CPU provider's device, in place of its estimate.
            let cpu = DeviceSample { power_w, ..DeviceSample::new("cpu", DeviceKind::Cpu, "CPU") };

            return (gpu, Some(cpu));
        }
        gpu.power_w = power_w;
        gpu.power_limit_w = read_num(&h.join("power1_cap")).map(|uw| uw / 1e6);

        (gpu, None)
    }
}

impl SensorProvider for AmdGpuSysfsProvider {
    fn id(&self) -> &'static str {
        "amdgpu"
    }
    fn label(&self) -> &'static str {
        "AMD GPU (amdgpu sysfs)"
    }

    fn probe(&mut self) -> Availability {
        if find_cards().is_empty() {
            Availability::unavailable("no AMD GPU found", None)
        } else {
            Availability::Available
        }
    }

    fn sample(&mut self) -> anyhow::Result<Vec<DeviceSample>> {
        let mut out = Vec::new();
        // Looked up every time: cards come, go and get another hwmon number.
        for c in &find_cards() {
            let (s, whole_chip) = c.sample();
            // A card that sleeps may not say how warm it is. It isn't heating,
            // so that mustn't stop another card.
            if s.temp_c.is_none() && is_asleep(&c.device) {
                continue;
            }
            out.push(s);
            out.extend(whole_chip);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(tag: &str, files: &[(&str, &str)]) -> (Card, PathBuf) {
        let hwmon = std::env::temp_dir().join(format!("hh-amdgpu-{tag}-{}", std::process::id()));
        fs::create_dir_all(&hwmon).unwrap();
        for (name, value) in files {
            fs::write(hwmon.join(name), format!("{value}\n")).unwrap();
        }
        (Card { name: "card0".into(), device: hwmon.clone(), hwmon: Some(hwmon.clone()) }, hwmon)
    }

    #[test]
    fn graphics_inside_the_processor_are_not_counted_twice() {
        let common = [("power1_average", "42000000"), ("temp1_input", "55000"), ("in0_label", "vddgfx")];

        let (own, dir) = card("own", &common);
        let (gpu, cpu) = own.sample();
        assert_eq!(gpu.power_w, Some(Reading::measured(42.0)));
        assert!(cpu.is_none(), "a card of its own says nothing about the processor");
        fs::remove_dir_all(dir).unwrap();

        let (inside, dir) = card("inside", &[&common[..], &[("in1_label", "vddnb")]].concat());
        let (gpu, cpu) = inside.sample();
        assert_eq!((gpu.power_w, gpu.temp_c), (None, Some(Reading::measured(55.0))));
        assert_eq!(cpu.map(|c| (c.id, c.power_w)), Some(("cpu".into(), Some(Reading::measured(42.0)))));
        fs::remove_dir_all(dir).unwrap();
    }
}
