//! LibreHardwareMonitor (Windows): board, CPU power/temperature, AMD/Intel
//! GPUs and drives, read from LHM's built-in web server on this machine.
//!
//! LHM runs separately (as administrator, with the PawnIO driver) and serves
//! `http://127.0.0.1:8085/data.json`. HashHeater only reads it, so
//! HashHeater itself never needs admin rights or a kernel driver.

use super::{Availability, DeviceKind, DeviceSample, ProviderAction, Reading, SensorProvider, SensorValue};
use serde::Deserialize;
use std::path::PathBuf;
use std::time::Duration;

/// Official download page.
pub const DOWNLOAD_URL: &str = "https://github.com/LibreHardwareMonitor/LibreHardwareMonitor/releases";

/// Where LibreHardwareMonitor.exe is installed, if anywhere we know.
/// `HASHHEATER_LHM_EXE` overrides the search.
pub fn find_installed() -> Option<PathBuf> {
    let exe = "LibreHardwareMonitor.exe";
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("HASHHEATER_LHM_EXE").filter(|p| !p.is_empty()) {
        candidates.push(PathBuf::from(p));
    }
    for (var, sub) in [
        ("LOCALAPPDATA", "Programs\\LibreHardwareMonitor"),
        ("ProgramFiles", "LibreHardwareMonitor"),
        ("ProgramFiles(x86)", "LibreHardwareMonitor"),
    ] {
        if let Some(base) = std::env::var_os(var) {
            candidates.push(PathBuf::from(base).join(sub).join(exe));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Start LibreHardwareMonitor. It asks for admin rights itself, so Windows
/// shows its UAC prompt; this waits until the user answers.
pub fn launch(path: &std::path::Path) -> anyhow::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWMINNOACTIVE;
    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let file = wide(path.as_os_str());
    let dir = wide(path.parent().map(|p| p.as_os_str()).unwrap_or_default());
    let verb = wide(std::ffi::OsStr::new("open"));
    // SAFETY: all strings are NUL-terminated and outlive the call.
    let r = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            dir.as_ptr(),
            SW_SHOWMINNOACTIVE,
        )
    } as isize;
    if r > 32 {
        Ok(())
    } else if r == 5 {
        anyhow::bail!("not started: the administrator prompt was declined")
    } else {
        anyhow::bail!("not started (ShellExecute error {r})")
    }
}

const URL: &str = "http://127.0.0.1:8085/data.json";

/// `HASHHEATER_LHM_URL` overrides where LHM is read from (development and tests).
fn url() -> String {
    std::env::var("HASHHEATER_LHM_URL").ok().filter(|u| !u.is_empty()).unwrap_or_else(|| URL.to_string())
}

pub struct LhmProvider {
    agent: ureq::Agent,
}

impl Default for LhmProvider {
    fn default() -> Self {
        let agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_millis(800))).build().into();
        Self { agent }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Node {
    #[serde(default)]
    text: String,
    #[serde(default)]
    value: String,
    #[serde(default)]
    sensor_id: Option<String>,
    #[serde(default, rename = "Type")]
    kind: Option<String>,
    #[serde(default)]
    hardware_id: Option<String>,
    #[serde(default)]
    children: Vec<Node>,
}

/// "47.3 W" / "1 234 RPM" / "25,0 °C" → 47.3 / 1234 / 25.0
fn number(v: &str) -> Option<f64> {
    let s: String = v.chars().take_while(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | ' ')).collect();
    let s = s.replace(' ', "").replace(',', ".");
    s.parse().ok()
}

fn unit(v: &str) -> String {
    v.trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | ' ')).trim().to_string()
}

struct Flat<'a> {
    hardware_name: &'a str,
    id: &'a str,
    kind: &'a str,
    label: &'a str,
    value: f64,
    unit: String,
}

fn flatten<'a>(n: &'a Node, hw_name: &'a str, out: &mut Vec<Flat<'a>>) {
    let hw_name = if n.hardware_id.is_some() { n.text.as_str() } else { hw_name };
    if let (Some(id), Some(kind)) = (&n.sensor_id, &n.kind) {
        if let Some(value) = number(&n.value) {
            out.push(Flat { hardware_name: hw_name, id, kind, label: &n.text, value, unit: unit(&n.value) });
        }
    }
    for c in &n.children {
        flatten(c, hw_name, out);
    }
}

/// "/amdcpu/0/power/0" → ("amdcpu", "0")
fn hw_of(sensor_id: &str) -> (&str, &str) {
    let mut p = sensor_id.trim_start_matches('/').split('/');
    (p.next().unwrap_or(""), p.next().unwrap_or("0"))
}

fn slot(out: &mut Vec<DeviceSample>, id: String, kind: DeviceKind, name: &str) -> usize {
    match out.iter().position(|d| d.id == id) {
        Some(i) => i,
        None => {
            out.push(DeviceSample::new(id, kind, name.trim()));
            out.len() - 1
        }
    }
}

fn find_hardware<'a>(n: &'a Node, id: &str) -> Option<&'a str> {
    if n.hardware_id.as_deref() == Some(id) {
        return Some(&n.text);
    }
    n.children.iter().find_map(|c| find_hardware(c, id))
}

/// Turn LHM's tree into our devices.
fn devices(root: &Node) -> Vec<DeviceSample> {
    let mut flat = Vec::new();
    flatten(root, "", &mut flat);
    let mut out: Vec<DeviceSample> = Vec::new();
    let mut extras: Vec<(usize, SensorValue)> = Vec::new();
    for f in &flat {
        let (family, index) = hw_of(f.id);
        let extra = SensorValue {
            id: f.id.to_string(),
            label: f.label.to_string(),
            kind: f.kind.to_ascii_lowercase(),
            value: f.value,
            unit: f.unit.clone(),
        };
        match family {
            "amdcpu" | "intelcpu" => {
                // Our CPU provider uses the id "cpu"; LHM adds measured values.
                let i = slot(
                    &mut out,
                    if index == "0" { "cpu".into() } else { format!("cpu:{index}") },
                    DeviceKind::Cpu,
                    f.hardware_name,
                );
                let label = f.label.to_ascii_lowercase();
                if f.kind == "Power" && label.contains("package") {
                    out[i].power_w = Some(Reading::measured(f.value));
                }
                if f.kind == "Temperature"
                    && (label.contains("tctl") || label.contains("package") || label == "core (tctl/tdie)")
                {
                    out[i].temp_c = Some(Reading::measured(f.value));
                }
                extras.push((i, extra));
            }
            "gpu-amd" | "gpu-intel" => {
                let prefix = if family == "gpu-amd" { "amdgpu" } else { "intelgpu" };
                let i = slot(&mut out, format!("{prefix}:{index}"), DeviceKind::Gpu, f.hardware_name);
                let label = f.label.to_ascii_lowercase();
                if f.kind == "Power" && (label.contains("package") || label.contains("total") || label == "gpu core") {
                    out[i].power_w = Some(Reading::measured(f.value));
                }
                if f.kind == "Temperature" {
                    let hottest = out[i].temp_c.map_or(f.value, |t| t.value.max(f.value));
                    out[i].temp_c = Some(Reading::measured(hottest));
                }
                if f.kind == "Load" && label == "gpu core" {
                    out[i].load_pct = Some(f.value);
                }
                extras.push((i, extra));
            }
            "lpc" | "motherboard" => {
                if matches!(f.kind, "Temperature" | "Fan" | "Control" | "Voltage") {
                    let i = slot(&mut out, "board".into(), DeviceKind::Board, "Motherboard");
                    extras.push((i, extra));
                }
            }
            "nvme" | "hdd" | "ssd" | "ata" if f.kind == "Temperature" => {
                // Numbered per kind (/nvme/0 and /hdd/0); NVMe drives keep the
                // plain number they always had.
                let id = if family == "nvme" { format!("storage:{index}") } else { format!("storage:{family}{index}") };
                let i = slot(&mut out, id, DeviceKind::Storage, f.hardware_name);
                let label = f.label.to_ascii_lowercase();
                if !label.contains("warning") && !label.contains("critical") {
                    if out[i].temp_c.is_none() || label.contains("composite") {
                        out[i].temp_c = Some(Reading::measured(f.value));
                    }
                    extras.push((i, extra));
                }
            }
            // NVIDIA comes from NVML; RAM, network and batteries aren't heat sources we model.
            _ => {}
        }
    }
    for (i, sv) in extras {
        out[i].sensors.push(sv);
    }
    // The motherboard node's own name (its sensors sit under the Super I/O chip).
    if let Some(name) = find_hardware(root, "/motherboard") {
        if let Some(d) = out.iter_mut().find(|d| d.id == "board") {
            d.name = name.trim().to_string();
        }
    }
    out
}

impl LhmProvider {
    fn fetch(&self) -> anyhow::Result<Node> {
        let body = self.agent.get(url()).call()?.body_mut().read_to_string()?;
        Ok(serde_json::from_str(&body)?)
    }
}

impl SensorProvider for LhmProvider {
    fn id(&self) -> &'static str {
        "lhm"
    }
    fn label(&self) -> &'static str {
        "LibreHardwareMonitor (board, CPU power, drives)"
    }

    fn probe(&mut self) -> Availability {
        match self.fetch() {
            Ok(_) => Availability::Available,
            Err(_) => Availability::unavailable(
                "LibreHardwareMonitor isn't running",
                Some(
                    "Install LibreHardwareMonitor, run it as administrator and turn on \
                     Options → Remote Web Server (port 8085) for real CPU power, board \
                     and drive temperatures",
                ),
            ),
        }
    }

    fn sample(&mut self) -> anyhow::Result<Vec<DeviceSample>> {
        Ok(devices(&self.fetch()?))
    }

    fn action(&self) -> Option<ProviderAction> {
        Some(match find_installed() {
            Some(_) => ProviderAction::Start {
                label: "Start LibreHardwareMonitor".into(),
                note: Some(
                    "Windows asks for administrator permission. To have it start by itself, \
                     turn on Options → Run On Windows Startup in LibreHardwareMonitor."
                        .into(),
                ),
            },
            None => ProviderAction::Install { label: "Download LibreHardwareMonitor".into(), url: DOWNLOAD_URL.into() },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"id":0,"Text":"Sensor","Value":"Value","Children":[{"id":1,"Text":"MY-PC","Value":"","Children":[
      {"id":2,"Text":"Some Board","HardwareId":"/motherboard","Value":"","Children":[
        {"id":3,"Text":"Nuvoton NCT6798D","HardwareId":"/lpc/nct6798d/0","Value":"","Children":[
          {"id":4,"Text":"Temperatures","Value":"","Children":[
            {"id":5,"Text":"Temperature #6","Value":"25.0 °C","SensorId":"/lpc/nct6798d/0/temperature/6","Type":"Temperature","Children":[]}]},
          {"id":6,"Text":"Fans","Value":"","Children":[
            {"id":7,"Text":"Fan #2","Value":"862 RPM","SensorId":"/lpc/nct6798d/0/fan/1","Type":"Fan","Children":[]}]}]}]},
      {"id":8,"Text":"AMD Ryzen 7 5700X","HardwareId":"/amdcpu/0","Value":"","Children":[
        {"id":9,"Text":"Powers","Value":"","Children":[
          {"id":10,"Text":"Package","Value":"47,3 W","SensorId":"/amdcpu/0/power/0","Type":"Power","Children":[]}]},
        {"id":11,"Text":"Temperatures","Value":"","Children":[
          {"id":12,"Text":"Core (Tctl/Tdie)","Value":"42.6 °C","SensorId":"/amdcpu/0/temperature/2","Type":"Temperature","Children":[]}]}]},
      {"id":13,"Text":"NVIDIA GeForce","HardwareId":"/gpu-nvidia/0","Value":"","Children":[
        {"id":14,"Text":"GPU Package","Value":"33.1 W","SensorId":"/gpu-nvidia/0/power/0","Type":"Power","Children":[]}]},
      {"id":15,"Text":"Samsung SSD","HardwareId":"/nvme/1","Value":"","Children":[
        {"id":16,"Text":"Composite Temperature","Value":"47.0 °C","SensorId":"/nvme/1/temperature/0","Type":"Temperature","Children":[]},
        {"id":17,"Text":"Warning Temperature","Value":"84.0 °C","SensorId":"/nvme/1/temperature/10","Type":"Temperature","Children":[]}]}
    ]}]}"#;

    #[test]
    fn parses_lhm_tree() {
        let root: Node = serde_json::from_str(SAMPLE).unwrap();
        let d = devices(&root);
        let cpu = d.iter().find(|x| x.id == "cpu").unwrap();
        assert_eq!(cpu.power_w, Some(Reading::measured(47.3)));
        assert_eq!(cpu.temp_c, Some(Reading::measured(42.6)));
        let board = d.iter().find(|x| x.id == "board").unwrap();
        assert_eq!(board.name, "Some Board");
        assert!(board.sensors.iter().any(|s| s.label == "Temperature #6" && s.value == 25.0 && s.unit == "°C"));
        assert!(board.sensors.iter().any(|s| s.kind == "fan" && s.value == 862.0));
        let ssd = d.iter().find(|x| x.id == "storage:1").unwrap();
        assert_eq!(ssd.temp_c, Some(Reading::measured(47.0)));
        assert_eq!(ssd.sensors.len(), 1, "warning/critical thresholds are not readings");
        assert!(!d.iter().any(|x| x.id.contains("nvidia")), "NVIDIA comes from NVML");
    }

    #[test]
    fn an_nvme_and_a_sata_drive_with_the_same_number_are_two_drives() {
        // LibreHardwareMonitor numbers drives per kind: /nvme/0 and /hdd/0.
        let tree = r#"{"id":0,"Text":"Sensor","Value":"","Children":[{"id":1,"Text":"PC","Value":"","Children":[
          {"id":2,"Text":"Fast SSD","HardwareId":"/nvme/0","Value":"","Children":[
            {"id":3,"Text":"Composite Temperature","Value":"40.0 °C","SensorId":"/nvme/0/temperature/0","Type":"Temperature","Children":[]}]},
          {"id":4,"Text":"Old Disk","HardwareId":"/hdd/0","Value":"","Children":[
            {"id":5,"Text":"Temperature","Value":"30.0 °C","SensorId":"/hdd/0/temperature/0","Type":"Temperature","Children":[]}]}
        ]}]}"#;
        let d = devices(&serde_json::from_str(tree).unwrap());
        let drives: Vec<_> = d.iter().filter(|x| x.kind == DeviceKind::Storage).collect();
        assert_eq!(drives.len(), 2, "{d:?}");
        let nvme = drives.iter().find(|x| x.name == "Fast SSD").unwrap();
        assert_eq!(nvme.id, "storage:0", "an NVMe drive keeps the id it had");
        assert_eq!(nvme.temp_c, Some(Reading::measured(40.0)));
        let hdd = drives.iter().find(|x| x.name == "Old Disk").unwrap();
        assert_ne!(hdd.id, nvme.id);
        assert_eq!(hdd.temp_c, Some(Reading::measured(30.0)));
    }

    #[test]
    fn numbers() {
        assert_eq!(number("1 234 RPM"), Some(1234.0));
        assert_eq!(number("25,5 °C"), Some(25.5));
        assert_eq!(unit("47.3 W"), "W");
        assert_eq!(number(""), None);
    }
}
