//! macOS: CPU and GPU temperatures and what the whole Mac draws, from the
//! SMC; no admin rights needed.
//!
//! Apple Silicon has a sensor on every core, `Tp…` (performance), `Te…`
//! (efficiency) and `Tg…` (GPU). Which ones exist differs per chip, so the
//! SMC is asked for its key list once. The hottest core is reported,
//! because that is what the guard has to watch. Intel Macs have a few fixed keys.

use super::{Availability, DeviceKind, DeviceSample, Reading, SensorProvider};
use anyhow::{bail, ensure};

/// Anything outside is a sensor that is switched off or not a temperature.
const PLAUSIBLE_C: std::ops::RangeInclusive<f64> = 10.0..=125.0;

/// What the whole Mac draws, after its power supply; charging the battery isn't in it.
const SYSTEM_POWER: &str = "PSTR";
const PLAUSIBLE_W: std::ops::RangeInclusive<f64> = 0.1..=2000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Cpu,
    Gpu,
}

/// Which part a sensor key belongs to; `None` = not a die temperature.
fn part_of(key: &str, apple_silicon: bool) -> Option<Part> {
    if apple_silicon {
        return match key.get(..2)? {
            "Tp" | "Te" => Some(Part::Cpu),
            "Tg" => Some(Part::Gpu),
            _ => None,
        };
    }
    match key {
        // Die, proximity-corrected die, package.
        "TC0D" | "TC0E" | "TC0F" | "TCAD" => Some(Part::Cpu),
        "TG0D" | "TGDD" => Some(Part::Gpu),
        _ => None,
    }
}

/// `flt ` is a little-endian float (Apple Silicon), `sp78` a big-endian fixed point (Intel).
fn decode(kind: &[u8; 4], bytes: &[u8]) -> Option<f64> {
    match (kind, bytes) {
        (b"flt ", &[a, b, c, d]) => Some(f64::from(f32::from_le_bytes([a, b, c, d]))),
        (b"sp78", &[hi, lo]) => Some(f64::from(i16::from_be_bytes([hi, lo])) / 256.0),
        _ => None,
    }
}

fn value(smc: &smc::Smc, key: &smc::Key) -> Option<f64> {
    decode(&key.kind, &smc.read(key)?[..key.size])
}

/// The hottest plausible reading.
fn hottest(values: impl Iterator<Item = f64>) -> Option<f64> {
    values.filter(|v| PLAUSIBLE_C.contains(v)).max_by(f64::total_cmp)
}

struct Sensor {
    key: smc::Key,
    part: Part,
}

#[derive(Default)]
pub struct MacProvider {
    apple_silicon: bool,
    open: Option<(smc::Smc, Vec<Sensor>)>,
    system_power: Option<smc::Key>,
}

impl MacProvider {
    fn hottest(&self, part: Part) -> Option<f64> {
        let (smc, sensors) = self.open.as_ref()?;
        hottest(sensors.iter().filter(|s| s.part == part).filter_map(|s| value(smc, &s.key)))
    }

    fn system_w(&self) -> Option<f64> {
        let (smc, _) = self.open.as_ref()?;
        value(smc, self.system_power.as_ref()?).filter(|w| PLAUSIBLE_W.contains(w))
    }
}

impl SensorProvider for MacProvider {
    fn id(&self) -> &'static str {
        "smc"
    }
    fn label(&self) -> &'static str {
        "Mac temperatures and power (SMC)"
    }

    fn probe(&mut self) -> Availability {
        self.open = None;
        let Some(smc) = smc::Smc::open() else {
            return Availability::unavailable("the SMC did not answer", None);
        };
        // An Intel build may run under Rosetta, so the keys decide, not the build target.
        let keys = smc.keys();
        let apple_silicon = keys.iter().any(|k| k.starts_with("Tp") || k.starts_with("Te"));
        let sensors: Vec<Sensor> = keys
            .iter()
            .filter_map(|name| {
                let part = part_of(name, apple_silicon)?;
                Some(Sensor { key: smc.key(name)?, part })
            })
            .collect();
        self.apple_silicon = apple_silicon;
        self.system_power = smc.key(SYSTEM_POWER);
        self.open = Some((smc, sensors));

        if self.hottest(Part::Cpu).is_none() {
            self.open = None;
            return Availability::unavailable("no known CPU temperature sensor on this Mac", None);
        }
        Availability::Available
    }

    fn sample(&mut self) -> anyhow::Result<Vec<DeviceSample>> {
        ensure!(self.open.is_some(), "not probed");
        let Some(cpu_c) = self.hottest(Part::Cpu) else { bail!("no CPU temperature") };

        // Merged into the CPU provider's device, which has the name and load.
        let mut cpu = DeviceSample::new("cpu", DeviceKind::Cpu, "CPU");
        cpu.temp_c = Some(Reading::measured(cpu_c));
        let mut devices = vec![cpu];

        // Its power is part of the chip's, so it stays unknown here.
        if let Some(gpu_c) = self.hottest(Part::Gpu) {
            let (id, name) = if self.apple_silicon { ("gpu:apple", "Apple GPU") } else { ("gpu:mac", "GPU") };
            let mut gpu = DeviceSample::new(id, DeviceKind::Gpu, name);
            gpu.temp_c = Some(Reading::measured(gpu_c));
            devices.push(gpu);
        }
        if let Some(w) = self.system_w() {
            let mut mac = DeviceSample::new("computer", DeviceKind::Computer, "Whole Mac");
            mac.power_w = Some(Reading::measured(w));
            devices.push(mac);
        }
        Ok(devices)
    }
}

/// The few calls of the AppleSMC user client that are needed to read keys. Read-only.
mod smc {
    use std::ffi::{c_char, c_void};

    const HANDLE_YPC_EVENT: u32 = 2;
    const READ_BYTES: u8 = 5;
    const KEY_AT_INDEX: u8 = 8;
    const KEY_INFO: u8 = 9;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Version {
        bytes: [u8; 4],
        release: u16,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct PowerLimit {
        version: u16,
        length: u16,
        limits: [u32; 3],
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct KeyInfo {
        size: u32,
        kind: u32,
        attributes: u8,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Param {
        key: u32,
        version: Version,
        power_limit: PowerLimit,
        info: KeyInfo,
        result: u8,
        status: u8,
        command: u8,
        index: u32,
        bytes: [u8; 32],
    }

    // The kernel rejects any other size.
    const _: () = assert!(size_of::<Param>() == 80);

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOServiceMatching(name: *const c_char) -> *mut c_void;
        /// Consumes `matching`.
        fn IOServiceGetMatchingService(main_port: u32, matching: *mut c_void) -> u32;
        fn IOServiceOpen(service: u32, task: u32, kind: u32, connection: *mut u32) -> i32;
        fn IOServiceClose(connection: u32) -> i32;
        fn IOObjectRelease(object: u32) -> i32;
        fn IOConnectCallStructMethod(
            connection: u32,
            selector: u32,
            input: *const c_void,
            input_size: usize,
            output: *mut c_void,
            output_size: *mut usize,
        ) -> i32;
    }

    extern "C" {
        static mach_task_self_: u32;
    }

    pub struct Key {
        code: u32,
        pub kind: [u8; 4],
        pub size: usize,
    }

    pub struct Smc {
        connection: u32,
    }

    impl Smc {
        pub fn open() -> Option<Self> {
            let mut connection = 0;
            // SAFETY: plain IOKit calls; the name is NUL-terminated and the service is released once.
            let opened = unsafe {
                let service = IOServiceGetMatchingService(0, IOServiceMatching(c"AppleSMC".as_ptr()));
                if service == 0 {
                    return None;
                }
                let result = IOServiceOpen(service, mach_task_self_, 0, &mut connection);
                IOObjectRelease(service);
                result
            };
            (opened == 0).then_some(Self { connection })
        }

        fn call(&self, input: Param) -> Option<Param> {
            let mut output = Param::default();
            let mut size = size_of::<Param>();
            // SAFETY: both pointers are valid `Param`s of the size passed along.
            let result = unsafe {
                IOConnectCallStructMethod(
                    self.connection,
                    HANDLE_YPC_EVENT,
                    (&raw const input).cast(),
                    size_of::<Param>(),
                    (&raw mut output).cast(),
                    &mut size,
                )
            };
            (result == 0 && output.result == 0).then_some(output)
        }

        /// Names of all keys the SMC has (a few thousand).
        pub fn keys(&self) -> Vec<String> {
            let count = self
                .key("#KEY")
                .and_then(|k| self.read(&k))
                .map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
            (0..count)
                .filter_map(|index| self.call(Param { command: KEY_AT_INDEX, index, ..Param::default() }))
                .filter_map(|p| String::from_utf8(p.key.to_be_bytes().to_vec()).ok())
                .collect()
        }

        pub fn key(&self, name: &str) -> Option<Key> {
            let code = u32::from_be_bytes(name.as_bytes().try_into().ok()?);
            let info = self.call(Param { key: code, command: KEY_INFO, ..Param::default() })?.info;
            let size = info.size as usize;
            (size <= 32).then_some(Key { code, kind: info.kind.to_be_bytes(), size })
        }

        pub fn read(&self, key: &Key) -> Option<[u8; 32]> {
            let info = KeyInfo { size: key.size as u32, ..KeyInfo::default() };
            Some(self.call(Param { key: key.code, info, command: READ_BYTES, ..Param::default() })?.bytes)
        }
    }

    impl Drop for Smc {
        fn drop(&mut self) {
            // SAFETY: opened in `open`, closed only here.
            unsafe { IOServiceClose(self.connection) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_by_part() {
        assert_eq!(part_of("Tp0Q", true), Some(Part::Cpu));
        assert_eq!(part_of("Te02", true), Some(Part::Cpu));
        assert_eq!(part_of("Tg0D", true), Some(Part::Gpu));
        for other in ["TPMP", "TaLP", "TB0T", "Ts0P", "F0Ac", "#KEY"] {
            assert_eq!(part_of(other, true), None, "{other}");
        }
        assert_eq!(part_of("TC0D", false), Some(Part::Cpu));
        assert_eq!(part_of("TG0D", false), Some(Part::Gpu));
        assert_eq!(part_of("TC0D", true), None);
    }

    #[test]
    fn decodes_both_formats() {
        assert_eq!(decode(b"flt ", &60.5f32.to_le_bytes()), Some(60.5));
        assert_eq!(decode(b"sp78", &[0x3c, 0x80]), Some(60.5));
        assert_eq!(decode(b"ui32", &[0, 0, 0, 1]), None);
        assert_eq!(decode(b"flt ", &[0, 0]), None);
    }

    #[test]
    fn hottest_ignores_nonsense() {
        assert_eq!(hottest([41.0, 57.5, 0.0, -4.0, 300.0, f64::NAN].into_iter()), Some(57.5));
        assert_eq!(hottest([0.0, f64::INFINITY].into_iter()), None);
    }

    /// CI machines are virtual and have no sensors, so finding none is fine; a wrong value is not.
    #[test]
    fn real_mac() {
        let mut mac = MacProvider::default();
        if !mac.probe().is_available() {
            return;
        }
        let devices = mac.sample().unwrap();
        println!("{devices:?}");
        assert_eq!((devices[0].id.as_str(), devices[0].kind), ("cpu", DeviceKind::Cpu));
        assert!(devices.iter().filter_map(|d| d.temp_c).all(|t| PLAUSIBLE_C.contains(&t.value)));
        assert!(devices.iter().filter_map(|d| d.power_w).all(|p| PLAUSIBLE_W.contains(&p.value)));
    }
}
