//! What is said to the broker: the state of this machine as one JSON
//! message, and one Home Assistant discovery message per value in it
//! (https://www.home-assistant.io/integrations/mqtt/#mqtt-discovery).
//!
//! Both are made from the snapshot as another machine would get it, and
//! copy from it by name: a new field of the snapshot is not sent until it
//! is named here.

use crate::caller::Caller;
use hashheater_core::snapshot::Snapshot;
use hashheater_core::workload::Mode;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Home Assistant says "online" here when it starts.
pub const HA_STATUS: &str = "homeassistant/status";
/// A value Home Assistant didn't hear again within this many seconds is
/// shown as unknown.
const EXPIRES_S: u64 = 60;
/// More device temperatures than this are not told.
const MOST_DEVICES: usize = 16;

/// The snapshot as the broker may have it: what any other machine sees.
pub fn for_broker(snapshot: &Snapshot) -> Snapshot {
    Caller::Elsewhere.sees(snapshot.clone())
}

/// How this machine is called at the broker.
#[derive(Debug, Clone)]
pub struct Names {
    /// The install's random id.
    pub id: String,
    /// The machine's name, as other machines see it already.
    pub machine: String,
}

impl Names {
    fn device(&self) -> String {
        format!("hashheater_{}", self.id)
    }

    pub fn availability(&self) -> String {
        format!("hashheater/{}/availability", self.id)
    }

    pub fn state(&self) -> String {
        format!("hashheater/{}/state", self.id)
    }
}

/// The state message.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct State {
    room_c: f64,
    doubt_c: Option<f64>,
    target_c: f64,
    heat_w: f64,
    added_w: Option<f64>,
    pub mode: Mode,
    pub running: bool,
    intensity_pct: f64,
    pub guard_ok: bool,
    guard: String,
    stopped: Option<String>,
    /// Temperature by device, °C.
    devices: BTreeMap<String, f64>,
}

fn tenths(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// A device id as a key Home Assistant takes: letters, digits and `_`.
fn key(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect()
}

/// (key, name, °C) of the devices that have a temperature.
fn temperatures(s: &Snapshot) -> impl Iterator<Item = (String, &str, f64)> {
    s.devices.iter().filter_map(|d| Some((key(&d.id), d.name.as_str(), d.temp_c?.value))).take(MOST_DEVICES)
}

/// The devices Home Assistant is told about, key → name.
pub type Devices = BTreeMap<String, String>;

/// Add the devices of `s` that have a temperature now to `seen`. None is
/// ever taken out: a reading missing once must not take a device out of
/// Home Assistant and put it back.
pub fn notice(seen: &mut Devices, s: &Snapshot) {
    for (key, name, _) in temperatures(s) {
        if seen.len() < MOST_DEVICES {
            seen.entry(key).or_insert_with(|| name.to_string());
        }
    }
}

impl State {
    /// From a snapshot that went through [`for_broker`].
    pub fn of(s: &Snapshot) -> Self {
        let w = &s.workload;

        Self {
            room_c: tenths(s.room.current_c),
            doubt_c: s.room.doubt_c.map(tenths),
            target_c: tenths(s.room.target_c),
            heat_w: s.heat.heat_w.value.round(),
            added_w: w.added_w.map(|r| r.value.round()),
            mode: w.mode,
            running: w.running,
            intensity_pct: w.intensity_pct.round(),
            guard_ok: w.guard.is_ok(),
            guard: w.guard.describe(),
            stopped: w.stopped.as_ref().map(|s| s.reason.clone()),
            devices: temperatures(s).map(|(key, _, c)| (key, tenths(c))).collect(),
        }
    }
}

/// The discovery messages, (topic, payload): retained, one per value, all
/// of one device. An empty payload on the same topic takes the value out
/// of Home Assistant again.
pub fn discovery(names: &Names, devices: &Devices) -> Vec<(String, Value)> {
    let device = names.device();
    let temperature =
        json!({ "device_class": "temperature", "unit_of_measurement": "°C", "state_class": "measurement" });
    let power = json!({ "device_class": "power", "unit_of_measurement": "W", "state_class": "measurement" });
    let diagnostic = json!({ "entity_category": "diagnostic" });
    let on_off = |field: &str, on: bool| {
        let (yes, no) = if on { ("ON", "OFF") } else { ("OFF", "ON") };

        format!("{{{{ '{yes}' if value_json.{field} else '{no}' }}}}")
    };
    let value = |field: &str| format!("{{{{ value_json.{field} }}}}");
    let modes = [Mode::Off, Mode::Heat, Mode::Science, Mode::Mining];
    let mut entities = vec![
        ("sensor", "room_c".to_string(), "Room temperature".to_string(), value("room_c"), temperature.clone()),
        ("sensor", "target_c".into(), "Target temperature".into(), value("target_c"), temperature.clone()),
        // A difference, not a temperature: a device class would convert it like one.
        (
            "sensor",
            "doubt_c".into(),
            "Room temperature doubt".into(),
            value("doubt_c"),
            json!({ "unit_of_measurement": "°C", "entity_category": "diagnostic" }),
        ),
        ("sensor", "heat_w".into(), "Heat".into(), value("heat_w"), power.clone()),
        ("sensor", "added_w".into(), "Heat added by the load".into(), value("added_w"), power),
        (
            "sensor",
            "intensity_pct".into(),
            "Intensity".into(),
            value("intensity_pct"),
            json!({ "unit_of_measurement": "%" }),
        ),
        ("sensor", "mode".into(), "Mode".into(), value("mode"), json!({ "device_class": "enum", "options": modes })),
        (
            "binary_sensor",
            "running".into(),
            "Heating".into(),
            on_off("running", true),
            json!({ "device_class": "running" }),
        ),
        (
            "binary_sensor",
            "guard_ok".into(),
            "Guard".into(),
            on_off("guard_ok", false),
            json!({ "device_class": "problem" }),
        ),
        ("sensor", "guard".into(), "Guard state".into(), value("guard"), diagnostic.clone()),
        ("sensor", "stopped".into(), "Last stop".into(), value("stopped"), diagnostic),
    ];
    for (key, name) in devices {
        let mut class = temperature.clone();
        class["entity_category"] = "diagnostic".into();
        entities.push((
            "sensor",
            format!("temp_{key}"),
            format!("{name} temperature"),
            value(&format!("devices.{key}")),
            class,
        ));
    }

    entities
        .into_iter()
        .map(|(component, object, name, template, class)| {
            let mut payload = json!({
                "name": name,
                "unique_id": format!("{device}_{object}"),
                "state_topic": names.state(),
                "value_template": template,
                "availability_topic": names.availability(),
                "expire_after": EXPIRES_S,
                "device": {
                    "identifiers": [device],
                    "name": format!("HashHeater {}", names.machine),
                    "manufacturer": "HashHeater",
                    "sw_version": hashheater_core::VERSION,
                },
                "origin": {
                    "name": "HashHeater",
                    "sw_version": hashheater_core::VERSION,
                    "support_url": env!("CARGO_PKG_REPOSITORY"),
                },
            });
            if let (Some(payload), Value::Object(class)) = (payload.as_object_mut(), class) {
                payload.extend(class);
            }

            (format!("homeassistant/{component}/{device}/{object}/config"), payload)
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use hashheater_core::config::{Config, RoomActivity};
    use hashheater_core::sensors::SensorHub;

    pub(crate) fn names() -> Names {
        Names { id: "0a1b2c3d".into(), machine: "test-pc".into() }
    }

    /// The discovery of a machine that saw only `s`.
    pub(crate) fn discovered(s: &Snapshot) -> Vec<(String, Value)> {
        let mut seen = Devices::new();
        notice(&mut seen, s);

        discovery(&names(), &seen)
    }

    /// A snapshot of simulated hardware with people and a cat in the room.
    pub(crate) fn snapshot() -> Snapshot {
        let mut hub = SensorHub::simulated();
        let devices = hub.poll();
        let activity = RoomActivity { people: 3, cat: true, ..Default::default() };

        Snapshot::build(0.0, true, devices, hub.statuses(), &Config::default(), 20.26, activity, &[], 0.0)
    }

    #[test]
    fn the_state_says_what_the_snapshot_says() {
        let mut snap = snapshot();
        snap.room.doubt_c = Some(0.84);
        snap.workload.mode = Mode::Heat;
        snap.workload.running = true;
        snap.workload.intensity_pct = 40.0;

        let state = serde_json::to_value(State::of(&for_broker(&snap))).unwrap();

        assert_eq!(state["room_c"], 20.3);
        assert_eq!(state["doubt_c"], 0.8);
        assert_eq!(state["target_c"], snap.room.target_c);
        assert_eq!(state["heat_w"], snap.heat.heat_w.value.round());
        assert_eq!(
            (&state["mode"], &state["running"], &state["intensity_pct"]),
            (&json!("heat"), &json!(true), &json!(40.0))
        );
        assert_eq!((&state["guard_ok"], &state["guard"]), (&json!(true), &json!("all temperatures fine")));
        let with_temperature = snap.devices.iter().filter(|d| d.temp_c.is_some()).count();
        assert!(with_temperature > 0 && state["devices"].as_object().unwrap().len() == with_temperature, "{state}");
    }

    #[test]
    fn who_is_in_the_room_is_not_in_the_state() {
        let state = serde_json::to_string(&State::of(&for_broker(&snapshot()))).unwrap();

        assert!(!state.contains("people") && !state.contains("cat"), "{state}");
    }

    #[test]
    fn every_value_home_assistant_is_told_about_is_in_the_state() {
        let snap = for_broker(&snapshot());
        let state = serde_json::to_value(State::of(&snap)).unwrap();
        let told = discovered(&snap);

        assert!(told.len() > 11, "the device temperatures are there too");
        for (topic, payload) in &told {
            let template = payload["value_template"].as_str().unwrap();
            let field = template.split("value_json.").nth(1).unwrap().split(' ').next().unwrap();
            let pointer = format!("/{}", field.replace('.', "/"));
            assert!(state.pointer(&pointer).is_some(), "{topic} reads {field}, which the state doesn't have");
            assert_eq!(payload["state_topic"], "hashheater/0a1b2c3d/state");
            assert_eq!(payload["availability_topic"], "hashheater/0a1b2c3d/availability");
            assert_eq!(payload["expire_after"], 60);
            assert_eq!(payload["device"]["identifiers"], json!(["hashheater_0a1b2c3d"]));
        }
    }

    #[test]
    fn topics_and_ids_are_made_of_the_install_id_and_nothing_else() {
        let told = discovered(&for_broker(&snapshot()));
        let mut ids: Vec<_> = told.iter().map(|(_, p)| p["unique_id"].as_str().unwrap()).collect();

        for (topic, payload) in &told {
            let parts: Vec<_> = topic.split('/').collect();
            assert_eq!((parts[0], parts[2], parts[4]), ("homeassistant", "hashheater_0a1b2c3d", "config"), "{topic}");
            assert!(["sensor", "binary_sensor"].contains(&parts[1]), "{topic}");
            assert!(parts[3].chars().all(|c| c.is_ascii_alphanumeric() || c == '_'), "{topic}");
            assert_eq!(payload["unique_id"], format!("hashheater_0a1b2c3d_{}", parts[3]));
        }
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), told.len(), "every id once");
    }

    #[test]
    fn a_device_without_a_reading_for_once_stays_discovered() {
        let mut snap = for_broker(&snapshot());
        let mut seen = Devices::new();
        notice(&mut seen, &snap);
        let before = discovery(&names(), &seen);
        snap.devices.iter_mut().for_each(|d| d.temp_c = None);

        notice(&mut seen, &snap);

        assert_eq!(discovery(&names(), &seen), before);
        assert!(serde_json::to_value(State::of(&snap)).unwrap()["devices"].as_object().unwrap().is_empty());
    }

    #[test]
    fn the_classes_are_ones_home_assistant_knows() {
        let told = discovered(&for_broker(&snapshot()));
        let of = |object: &str| &told.iter().find(|(t, _)| t.ends_with(&format!("/{object}/config"))).unwrap().1;

        assert_eq!(
            (&of("room_c")["device_class"], &of("room_c")["unit_of_measurement"]),
            (&json!("temperature"), &json!("°C"))
        );
        assert_eq!(
            (&of("heat_w")["device_class"], &of("heat_w")["unit_of_measurement"]),
            (&json!("power"), &json!("W"))
        );
        assert_eq!(of("doubt_c")["device_class"], Value::Null, "a difference is not converted like a temperature");
        assert_eq!(of("mode")["options"], json!(["off", "heat", "science", "mining"]));
        assert_eq!(of("running")["value_template"], "{{ 'ON' if value_json.running else 'OFF' }}");
        assert_eq!(of("guard_ok")["value_template"], "{{ 'OFF' if value_json.guard_ok else 'ON' }}", "a problem is on");
        assert_eq!(of("guard")["entity_category"], "diagnostic");
    }
}
