//! User configuration, stored as JSON in the OS config directory.

use crate::heat::HeatAssumptions;
use crate::physics::{self, Boundary, Construction, Insulation, RoomGeometry, RoomModel, Surroundings};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoomConfig {
    /// What the room is called ("Office"). Shown to the fleet, which groups
    /// machines in the same room together, and machines in the same room
    /// count each other's heat. Empty = not named.
    pub name: String,
    /// This machine isn't in a heated room right now (a laptop at work):
    /// its heat counts for no room and it counts no one else's.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub away: bool,
    pub geometry: RoomGeometry,
    pub insulation: Insulation,
    pub construction: Construction,
    /// Room temperature without the PC running, °C. Used only while no
    /// boundaries are described; otherwise computed from them.
    pub base_c: f64,
    pub target_c: f64,
    /// Walls, windows, floor, ceiling and what's behind them. Empty = the
    /// simple insulation preset + `base_c`.
    pub boundaries: Vec<Boundary>,
    pub surroundings: Surroundings,
    /// Power of a portable heater in the room, W (used while it's on).
    pub space_heater_w: f64,
    /// Heat per person that warms the air (sensible heat), W. ~70 W for a
    /// person sitting at rest (of ~115 W total; the rest leaves as moisture).
    pub person_w: f64,
    /// Heat from a cat, W. Small, but honest.
    pub cat_w: f64,
    /// Who's in the room, remembered across restarts. Local only.
    pub presence: Presence,
    /// What 📍 corrections taught about this room. Local only: it also
    /// carries the heat of people nobody entered.
    pub learned: LearnedOffset,
}

/// How much warmer (or colder) the room really settles than its
/// description says, learned from 📍 corrections (see
/// [`crate::room::learning`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LearnedOffset {
    /// Added to the base temperature, K.
    pub offset_c: f64,
    /// Corrections it learned from.
    pub corrections: u32,
    /// The description it holds for; `None` until it is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub against: Option<Described>,
}

impl LearnedOffset {
    /// Learning started over for another description since `before`.
    pub fn started_over_since(&self, before: &Self) -> bool {
        before.against.zip(self.against).is_some_and(|(before, now)| before.differs(&now))
    }

    pub const MAX_C: f64 = 10.0;

    pub fn validate(&self) -> Result<(), String> {
        check_ranges(&[("the learned offset", self.offset_c, -Self::MAX_C, Self::MAX_C)])
    }
}

/// What the room is like: everything its described temperature comes from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Shape {
    pub geometry: RoomGeometry,
    pub insulation: Insulation,
    pub construction: Construction,
    pub boundaries: Vec<Boundary>,
    pub surroundings: Surroundings,
    /// Used while too little of the room is described.
    pub base_c: f64,
}

impl Shape {
    pub fn of(r: &RoomConfig) -> Self {
        Self {
            geometry: r.geometry,
            insulation: r.insulation,
            construction: r.construction,
            boundaries: r.boundaries.clone(),
            surroundings: r.surroundings,
            base_c: r.base_c,
        }
    }

    pub fn given_to(self, room: RoomConfig) -> RoomConfig {
        let Self { geometry, insulation, construction, boundaries, surroundings, base_c } = self;

        RoomConfig { geometry, insulation, construction, boundaries, surroundings, base_c, ..room }
    }
}

/// What describes a room, without who is in it: what machines in the same
/// room can copy from each other.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomDescription {
    pub name: String,
    #[serde(flatten)]
    pub shape: Shape,
}

impl RoomDescription {
    pub fn of(r: &RoomConfig) -> Self {
        Self { name: r.name.clone(), shape: Shape::of(r) }
    }

    /// Checked like a saved config (it may come from another machine).
    pub fn validate(&self) -> Result<(), String> {
        let Self { name, shape } = self.clone();

        shape.given_to(RoomConfig { name, ..Default::default() }).validate()
    }
}

/// People and pets in the room — sensitive, so local only: never in
/// /metrics, never shared with other machines.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Presence {
    pub people: u8,
    pub cat: bool,
}

impl Presence {
    /// As many as the switch in the app allows.
    pub const MAX_PEOPLE: u8 = 20;

    pub fn validate(&self) -> Result<(), String> {
        if self.people > Self::MAX_PEOPLE {
            return Err(format!("at most {} people", Self::MAX_PEOPLE));
        }

        Ok(())
    }
}

impl Default for RoomConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            away: false,
            geometry: RoomGeometry { width_m: 3.5, length_m: 5.0, height_m: 3.0 },
            insulation: Insulation::Average,
            construction: Construction::Medium,
            base_c: 20.0,
            target_c: 23.0,
            boundaries: Vec::new(),
            surroundings: Surroundings::default(),
            space_heater_w: 2000.0,
            person_w: 70.0,
            cat_w: 12.0,
            presence: Presence::default(),
            learned: LearnedOffset::default(),
        }
    }
}

/// Things going on in the room right now that the model must know about.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoomActivity {
    /// A window is wide open.
    pub airing: bool,
    /// The portable heater is running.
    pub space_heater: bool,
    /// People in the room.
    pub people: u8,
    /// The cat is in the room (easter egg — but it really counts).
    pub cat: bool,
}

/// What the smart home tells this machine's room model right now. Never
/// shared: the model built for others goes without it, as it goes without
/// who was entered.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Hints {
    /// Heat of the lamps lit in the room, W.
    pub lights_w: f64,
    /// A lamp is lit: somebody is probably in the room.
    pub somebody: bool,
}

impl Hints {
    /// The activity the model steps with here: at least one person while
    /// a lamp hints somebody is in. Who was entered stays as it is.
    pub fn activity(self, typed: RoomActivity) -> RoomActivity {
        RoomActivity { people: typed.people.max(u8::from(self.somebody)), ..typed }
    }

    /// Nothing hinted.
    pub fn none(&self) -> bool {
        self.lights_w <= 0.0 && !self.somebody
    }
}

/// One extra heat source currently counted by the model.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HeatSource {
    /// "space_heater", "people", "cat", "fleet" (other machines in the
    /// room), "lights" (lamps lit, from a Hue bridge)
    pub source: &'static str,
    pub watts: f64,
}

/// The room model for the current moment.
#[derive(Debug, Clone)]
pub struct Thermal {
    pub model: RoomModel,
    /// Where the room settles without any internal heat, °C.
    pub base_c: f64,
    /// Heat from other sources (space heater, people, cat), W.
    pub extra_heat_w: f64,
    /// What `extra_heat_w` is made of, for an honest breakdown in the UI.
    pub sources: Vec<HeatSource>,
}

impl Thermal {
    /// The room `seconds` later, with `heat_w` on top of the other sources.
    pub fn after(&self, room_c: f64, heat_w: f64, seconds: f64) -> f64 {
        self.model.temperature_after(room_c, self.base_c, heat_w + self.extra_heat_w, seconds)
    }

    /// Count one more heat source (e.g. other machines in the room).
    pub fn add(&mut self, source: &'static str, watts: f64) {
        if watts > 0.0 && watts.is_finite() {
            self.extra_heat_w += watts;
            self.sources.push(HeatSource { source, watts });
        }
    }
}

/// What a room's description comes down to.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Described {
    pub base_c: f64,
    pub loss_w_per_k: f64,
    /// The outdoor temperature is the weather's, not the setting's. Older
    /// versions don't say, and the room alone doesn't know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weather: Option<bool>,
}

impl Described {
    /// Different enough that what was learned with one says nothing about the
    /// other: the base moves by over 0.5 °C, the heat loss by over 10 %, or
    /// the outdoor temperature comes from somewhere else.
    pub fn differs(&self, other: &Self) -> bool {
        let loss = self.loss_w_per_k.max(1e-6);
        let weather = self.weather.zip(other.weather).is_some_and(|(a, b)| a != b);

        weather
            || (self.base_c - other.base_c).abs() > 0.5
            || ((self.loss_w_per_k - other.loss_w_per_k) / loss).abs() > 0.1
    }
}

impl RoomConfig {
    pub fn validate(&self) -> Result<(), String> {
        let g = &self.geometry;
        check_ranges(&[
            ("room width", g.width_m, 0.5, 100.0),
            ("room length", g.length_m, 0.5, 100.0),
            ("room height", g.height_m, 1.5, 20.0),
            ("base temperature", self.base_c, -40.0, 40.0),
            ("target temperature", self.target_c, 0.0, 40.0),
            ("outdoor temperature", self.surroundings.outdoor_c, -50.0, 50.0),
            ("unheated space temperature", self.surroundings.unheated_c, -50.0, 50.0),
            ("neighbour temperature", self.surroundings.heated_c, -10.0, 40.0),
            ("air changes", self.surroundings.air_changes_per_h, 0.0, 20.0),
            ("space heater power", self.space_heater_w, 0.0, 10_000.0),
            ("heat per person", self.person_w, 0.0, 300.0),
            ("cat heat", self.cat_w, 0.0, 100.0),
        ])?;
        let n = &self.name;
        if n.chars().count() > 40 || n.chars().any(char::is_control) {
            return Err("the room name can be at most 40 characters, without control characters".into());
        }
        if self.boundaries.len() > 50 {
            return Err("at most 50 boundaries".into());
        }
        for b in &self.boundaries {
            if !(b.area_m2.is_finite() && (0.0..=500.0).contains(&b.area_m2)) {
                return Err(format!("{}: area must be between 0 and 500 m²", b.name));
            }
            if !(b.u_value.is_finite() && (0.0..=10.0).contains(&b.u_value)) {
                return Err(format!("{}: U-value must be between 0 and 10 W/(m²·K)", b.name));
            }
            if b.name.chars().count() > 60 {
                return Err("boundary names can be at most 60 characters".into());
            }
            if let Some(t) = b.behind_c {
                if !(t.is_finite() && (-50.0..=60.0).contains(&t)) {
                    return Err(format!("{}: the temperature behind it must be between -50 and 60 °C", b.name));
                }
            }
        }
        Ok(())
    }

    /// Whether the described surfaces drive the model (enough of the room's
    /// box is described) rather than the simple insulation preset.
    pub fn uses_boundaries(&self) -> bool {
        !self.boundaries.is_empty()
            && physics::described_share(self.geometry, &self.boundaries) >= physics::MIN_DESCRIBED_SHARE
    }

    /// The room model for now, including what corrections taught it.
    pub fn thermal(&self, activity: RoomActivity) -> Thermal {
        let mut t = self.thermal_described(activity);
        t.base_c += self.learned.offset_c.clamp(-LearnedOffset::MAX_C, LearnedOffset::MAX_C);
        t
    }

    /// The room model this machine steps with: [`RoomConfig::thermal`]
    /// with what the smart home hints (somebody in, the lamps' heat).
    pub fn thermal_here(&self, activity: RoomActivity, hints: Hints) -> Thermal {
        let mut t = self.thermal(hints.activity(activity));
        t.add(crate::smart::hue::LIGHTS, hints.lights_w);

        t
    }

    /// What the description comes down to, for telling two of them apart.
    pub fn described(&self) -> Described {
        let thermal = self.thermal_described(RoomActivity::default());

        Described { base_c: thermal.base_c, loss_w_per_k: thermal.model.loss_w_per_k, weather: None }
    }

    /// The room model from the description alone (what other machines may
    /// see: the learned offset also carries unentered people's heat).
    pub fn thermal_described(&self, activity: RoomActivity) -> Thermal {
        let simple = RoomModel::estimate(self.geometry, self.insulation, self.construction);
        let airing_ach = if activity.airing { physics::AIRING_AIR_CHANGES_PER_H } else { 0.0 };
        let mut sources = Vec::new();
        if activity.space_heater && self.space_heater_w > 0.0 {
            sources.push(HeatSource { source: "space_heater", watts: self.space_heater_w });
        }
        if activity.people > 0 && self.person_w > 0.0 {
            sources.push(HeatSource { source: "people", watts: activity.people as f64 * self.person_w });
        }
        if activity.cat && self.cat_w > 0.0 {
            sources.push(HeatSource { source: "cat", watts: self.cat_w });
        }
        let extra_heat_w = sources.iter().map(|s| s.watts).sum();
        if !self.uses_boundaries() {
            // Simple model: airing adds outside-air loss on top of the preset.
            let vent = physics::AIR_W_PER_M3H_K * self.geometry.volume_m3() * airing_ach;
            let ua = simple.loss_w_per_k + vent;
            let base = (simple.loss_w_per_k * self.base_c + vent * self.surroundings.outdoor_c) / ua;
            return Thermal { model: RoomModel { loss_w_per_k: ua, ..simple }, base_c: base, extra_heat_w, sources };
        }
        let (ua, base) = physics::boundary_losses(self.geometry, &self.boundaries, &self.surroundings, airing_ach);
        let ua = ua.max(1.0);
        Thermal {
            model: RoomModel { heat_capacity_j_per_k: simple.heat_capacity_j_per_k, loss_w_per_k: ua },
            base_c: base,
            extra_heat_w,
            sources,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ElectricityConfig {
    pub price_per_kwh: f64,
    /// ISO 4217, e.g. CZK, EUR, USD.
    pub currency: String,
}

impl Default for ElectricityConfig {
    fn default() -> Self {
        Self { price_per_kwh: 5.5, currency: "CZK".into() }
    }
}

/// A built-in sensor used to estimate the room temperature, calibrated by
/// the user's corrections. Always shown as an estimate; never overrides a
/// manual correction.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RoomSensorConfig {
    /// e.g. "/lpc/nct6798d/0/temperature/6"; `None` = off.
    pub sensor_id: Option<String>,
    /// Sensor reads this much above the room, °C (learned).
    pub offset_c: f64,
    /// How many corrections the offset is based on.
    pub calibrations: u32,
}

impl RoomSensorConfig {
    /// Learn from "it's actually `room_c` while the sensor reads `sensor_c`".
    pub fn calibrate(&mut self, sensor_c: f64, room_c: f64) {
        let offset = sensor_c - room_c;
        self.offset_c = if self.calibrations == 0 { offset } else { 0.7 * self.offset_c + 0.3 * offset };
        self.calibrations = self.calibrations.saturating_add(1);
    }
    pub fn estimate(&self, sensor_c: f64) -> Option<f64> {
        (self.calibrations > 0).then_some(sensor_c - self.offset_c)
    }
}

/// Smart-home devices that tell the room model something.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SmartConfig {
    pub hue: HueConfig,
}

/// A Philips Hue bridge (see [`crate::smart::hue`]). This machine's alone:
/// cleared whole for other machines, and changed only through `/api/hue`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HueConfig {
    /// Poll the bridge (once it is paired).
    pub enabled: bool,
    /// The bridge's private IPv4 address (never one outside the home network).
    pub address: Option<String>,
    /// The id the bridge gave itself, e.g. `001788fffe123456`.
    pub bridge_id: String,
    /// The application key the bridge handed out at pairing. A secret.
    pub key: Option<String>,
    /// SHA-256 of the bridge's certificate, hex, pinned at pairing. A secret.
    pub cert_sha256: Option<String>,
    /// The Hue room whose lamps and thermometer count.
    pub room_id: Option<String>,
    /// Watts of one lamp at full brightness.
    pub lamp_w: f64,
}

impl Default for HueConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            address: None,
            bridge_id: String::new(),
            key: None,
            cert_sha256: None,
            room_id: None,
            lamp_w: crate::smart::hue::DEFAULT_LAMP_W,
        }
    }
}

impl std::fmt::Debug for HueConfig {
    /// The key and the certificate's hash show as `<redacted>`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redacted = |v: &Option<String>| v.as_ref().map(|_| "<redacted>");
        f.debug_struct("HueConfig")
            .field("enabled", &self.enabled)
            .field("address", &self.address)
            .field("bridge_id", &self.bridge_id)
            .field("key", &redacted(&self.key))
            .field("cert_sha256", &redacted(&self.cert_sha256))
            .field("room_id", &self.room_id)
            .field("lamp_w", &self.lamp_w)
            .finish()
    }
}

impl HueConfig {
    pub const MAX_LAMP_W: f64 = 100.0;

    pub fn validate(&self) -> Result<(), String> {
        check_ranges(&[("lamp power", self.lamp_w, 0.0, Self::MAX_LAMP_W)])?;
        let plain = |s: &str, max: usize| s.len() <= max && s.chars().all(|c| c.is_ascii_graphic());
        if !self.address.as_deref().is_none_or(|a| a.parse::<std::net::Ipv4Addr>().is_ok_and(|a| a.is_private())) {
            return Err("the Hue bridge address must be a private IPv4 address".into());
        }
        if !plain(&self.bridge_id, 32) || !self.room_id.as_deref().is_none_or(|r| plain(r, 64)) {
            return Err("the Hue bridge or room id makes no sense".into());
        }
        if !self.key.as_deref().is_none_or(|k| plain(k, 128)) {
            return Err("the Hue key makes no sense".into());
        }
        if self.cert_sha256.is_some() && self.pin().is_none() {
            return Err("the Hue bridge's certificate hash makes no sense".into());
        }

        Ok(())
    }

    /// Paired: an address, a key and a pinned certificate.
    pub fn paired(&self) -> bool {
        self.address.is_some() && self.key.is_some() && self.pin().is_some()
    }

    /// The pinned certificate hash.
    pub fn pin(&self) -> Option<[u8; 32]> {
        let hex = self.cert_sha256.as_deref()?;
        if hex.len() != 64 || !hex.is_ascii() {
            return None;
        }
        let mut pin = [0u8; 32];
        for (i, b) in pin.iter_mut().enumerate() {
            *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
        }

        Some(pin)
    }

    pub fn set_pin(&mut self, pin: [u8; 32]) {
        self.cert_sha256 = Some(pin.iter().map(|b| format!("{b:02x}")).collect());
    }

    /// Pairing, room and the reading forgotten; the lamp power stays.
    pub fn forget(&mut self) {
        *self = Self { lamp_w: self.lamp_w, ..Self::default() };
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetConfig {
    /// Join the home fleet on start (turned on from the dashboard).
    pub enabled: bool,
    /// Networks the user agreed to share on, e.g. "192.168.1.0/24". On any
    /// other network the fleet stays paused until approved.
    pub networks: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub room: RoomConfig,
    pub heat: HeatAssumptions,
    pub electricity: ElectricityConfig,
    pub fleet: FleetConfig,
    pub room_sensor: RoomSensorConfig,
    /// Heat load intensity and the component guard's limits.
    pub workload: crate::workload::WorkloadConfig,
    /// Outdoor temperature from the weather (off until a place is set).
    pub weather: crate::weather::WeatherConfig,
    /// Smart-home devices (a Philips Hue bridge). This machine's alone.
    pub smart: SmartConfig,
}

/// (what it is, value, lowest, highest)
fn check_ranges(values: &[(&str, f64, f64, f64)]) -> Result<(), String> {
    for &(name, v, lo, hi) in values {
        if !(v.is_finite() && (lo..=hi).contains(&v)) {
            return Err(format!("{name} must be between {lo} and {hi}"));
        }
    }
    Ok(())
}

/// One part of the config: what it is called, its check, and the way back
/// to its default. Checking and repairing both go through this list.
type Part = (&'static str, fn(&Config) -> Result<(), String>, fn(&mut Config));

const PARTS: [Part; 11] = [
    ("guard limits", |c| c.workload.guard.validate(), |c| c.workload.guard = Default::default()),
    ("Folding@home", |c| c.workload.folding.validate(), |c| c.workload.folding = Default::default()),
    ("mining", |c| c.workload.mining.validate(), |c| c.workload.mining = Default::default()),
    // What is left of the workload once its parts above are fine.
    (
        "heat load",
        |c| c.workload.validate(),
        |c| {
            let default = crate::workload::WorkloadConfig::default();
            (c.workload.intensity_pct, c.workload.cpu_threads) = (default.intensity_pct, default.cpu_threads);
        },
    ),
    ("weather", |c| c.weather.validate(), |c| c.weather = Default::default()),
    ("Philips Hue", |c| c.smart.hue.validate(), |c| c.smart.hue = Default::default()),
    ("what the room learned", |c| c.room.learned.validate(), |c| c.room.learned = Default::default()),
    ("who is in the room", |c| c.room.presence.validate(), |c| c.room.presence = Default::default()),
    ("room", |c| c.room.validate(), |c| c.room = Default::default()),
    ("this PC", Config::validate_heat, |c| c.heat = Default::default()),
    ("electricity", Config::validate_electricity, |c| c.electricity = Default::default()),
];

impl Config {
    /// What learning goes by.
    pub fn described(&self) -> Described {
        Described { weather: Some(self.weather.enabled), ..self.room.described() }
    }

    /// Basic sanity limits so a typo can't break the physics.
    pub fn validate(&self) -> Result<(), String> {
        PARTS.iter().try_for_each(|(_, check, _)| check(self))
    }

    fn validate_heat(&self) -> Result<(), String> {
        check_ranges(&[
            ("PSU efficiency", self.heat.psu_efficiency, 0.5, 1.0),
            ("case airflow", self.heat.case_airflow_cfm, 1.0, 2000.0),
            ("rest of system", self.heat.rest_of_system_w, 0.0, 1000.0),
        ])
    }

    fn validate_electricity(&self) -> Result<(), String> {
        check_ranges(&[("electricity price", self.electricity.price_per_kwh, 0.0, 10_000.0)])?;
        let c = &self.electricity.currency;
        if c.len() != 3 || !c.chars().all(|ch| ch.is_ascii_alphabetic()) {
            return Err("currency must be a 3-letter code like EUR".into());
        }

        Ok(())
    }

    /// Put every part that fails its check back to its default, and say
    /// which. What runs is then always valid: the file can't switch the
    /// guard off, and one typo doesn't block every later change.
    pub fn repair(&mut self) -> Vec<&'static str> {
        let mut reset = Vec::new();
        for (name, check, to_default) in PARTS {
            if check(self).is_err() {
                to_default(self);
                reset.push(name);
            }
        }

        reset
    }

    pub fn load(path: &Path) -> anyhow::Result<Self> {
        Ok(Self::load_repaired(path)?.0)
    }

    /// The config from `path` (the defaults when there is no file), with
    /// the parts that had to be reset. The file as it was is then kept
    /// next to it as `config.unrepaired.json`.
    pub fn load_repaired(path: &Path) -> anyhow::Result<(Self, Vec<&'static str>)> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
            Err(e) => return Err(e.into()),
        };
        let mut config: Self =
            serde_json::from_str(&text).with_context(|| format!("{} can't be read", path.display()))?;
        let reset = config.repair();
        if !reset.is_empty() {
            // Only a copy to look at: without one HashHeater starts all the same.
            let _ = write_private(&path.with_extension("unrepaired.json"), text.as_bytes());
        }

        Ok((config, reset))
    }

    /// The file holds a wallet, the Folding@home passkey and who is home.
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        Ok(write_private(path, &serde_json::to_vec_pretty(self)?)?)
    }
}

/// Write a file only this user may read (a secret, or who is at home):
/// whole or not at all, and never readable by others on the way.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    // A leftover from a crash could have other permissions: start fresh.
    let _ = std::fs::remove_file(&tmp);
    let mut new = std::fs::OpenOptions::new();
    new.write(true).create_new(true);
    // On Windows the per-user config folder is private to the user.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut new, 0o600);
    let mut file = new.open(&tmp)?;
    std::io::Write::write_all(&mut file, bytes)?;
    file.sync_all()?;

    std::fs::rename(&tmp, path)
}

fn dirs() -> Option<directories::ProjectDirs> {
    directories::ProjectDirs::from("", "", "HashHeater")
}

/// `HASHHEATER_HOME=<dir>` keeps config, token and history in that folder
/// instead of the user's real data — for development, tests and demos.
pub fn home_override() -> Option<PathBuf> {
    std::env::var_os("HASHHEATER_HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
}

pub fn config_dir() -> Option<PathBuf> {
    home_override().map(|h| h.join("config")).or_else(|| dirs().map(|d| d.config_dir().to_path_buf()))
}

pub fn data_dir() -> Option<PathBuf> {
    home_override().map(|h| h.join("data")).or_else(|| dirs().map(|d| d.data_dir().to_path_buf()))
}

/// File an update leaves behind so the restarted HashHeater goes back to
/// the mode it was in (once, after the usual guard check).
fn update_marker() -> Option<PathBuf> {
    data_dir().map(|d| d.join("resume-after-update"))
}

/// Call right before installing an update.
pub fn mark_update_restart() {
    if let Some(p) = update_marker() {
        let now = crate::unix_now() as u64;
        let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
        let _ = std::fs::write(p, now.to_string());
    }
}

/// True (once) if an update restarted HashHeater in the last 15 minutes.
pub fn take_update_restart() -> bool {
    let restarted = restarted_by_update();
    if let Some(p) = update_marker() {
        let _ = std::fs::remove_file(p);
    }

    restarted
}

/// The same, only looked at: the next one asking gets the same answer.
pub fn restarted_by_update() -> bool {
    let Some(text) = update_marker().and_then(|p| std::fs::read_to_string(p).ok()) else { return false };
    let now = crate::unix_now() as u64;
    text.trim().parse::<u64>().is_ok_and(|t| t <= now && now - t < 15 * 60)
}

pub fn default_config_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("config.json"))
}

pub fn default_token_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("api-token"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_is_no_config_is_named() {
        let path = std::env::temp_dir().join(format!("hashheater-no-config-{}.json", std::process::id()));
        std::fs::write(&path, "{ \"room\": ").unwrap();

        let why = format!("{:#}", Config::load(&path).unwrap_err());
        std::fs::remove_file(&path).unwrap();

        assert!(why.starts_with(&format!("{} can't be read: ", path.display())), "{why}");
    }

    #[test]
    fn only_a_real_change_of_the_description_resets_learning() {
        let r = RoomConfig::default();
        let named = RoomConfig { name: "Office".into(), target_c: 25.0, ..r.clone() };
        assert!(!r.described().differs(&named.described()), "name and target aren't the description");
        let tiny =
            RoomConfig { geometry: RoomGeometry { width_m: r.geometry.width_m + 0.05, ..r.geometry }, ..r.clone() };
        assert!(!r.described().differs(&tiny.described()));
        let bigger =
            RoomConfig { geometry: RoomGeometry { width_m: r.geometry.width_m * 2.0, ..r.geometry }, ..r.clone() };
        assert!(r.described().differs(&bigger.described()));
        let warmer = RoomConfig { base_c: r.base_c + 2.0, ..r.clone() };
        assert!(r.described().differs(&warmer.described()));
    }

    #[test]
    fn a_door_alone_keeps_the_simple_model() {
        use crate::physics::{BoundaryKind, Face, Side};
        let mut r = RoomConfig {
            boundaries: vec![Boundary {
                name: "door".into(),
                kind: BoundaryKind::Heated,
                area_m2: 1.8,
                u_value: 2.0,
                face: Some(Face::Wall),
                side: Some(Side::Front),
                opening: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(!r.uses_boundaries());
        let simple = RoomConfig::default().thermal(RoomActivity::default());
        let t = r.thermal(RoomActivity::default());
        assert!((t.model.loss_w_per_k - simple.model.loss_w_per_k).abs() < 1e-9);
        // The whole box described: now the surfaces count.
        for (face, side) in [
            (Face::Wall, Some(Side::Front)),
            (Face::Wall, Some(Side::Back)),
            (Face::Wall, Some(Side::Left)),
            (Face::Wall, Some(Side::Right)),
            (Face::Floor, None),
            (Face::Ceiling, None),
        ] {
            r.boundaries.push(Boundary {
                name: "side".into(),
                face: Some(face),
                side,
                auto_area: true,
                ..Default::default()
            });
        }
        assert!(r.uses_boundaries());
    }

    #[test]
    fn defaults_are_valid_and_roundtrip() {
        let c = Config::default();
        c.validate().unwrap();
        let json = serde_json::to_string(&c).unwrap();
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back.room.geometry, c.room.geometry);
    }

    #[cfg(unix)]
    #[test]
    fn the_saved_file_is_for_this_user_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("hh-config-private-{}", std::process::id()));
        let path = dir.join("config.json");

        Config::default().save(&path).unwrap();
        Config::default().save(&path).unwrap();

        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(Config::load(&path).unwrap(), Config::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn guard_limits_from_a_file_that_make_no_sense_are_not_used() {
        let dir = std::env::temp_dir().join(format!("hh-config-guard-{}", std::process::id()));
        let path = dir.join("config.json");
        std::fs::create_dir_all(&dir).unwrap();
        let load = |guard: &str| {
            std::fs::write(&path, format!(r#"{{"room":{{"target_c":21.5}},"workload":{{"guard":{guard}}}}}"#)).unwrap();
            Config::load(&path).unwrap()
        };

        let off = load(r#"{"cpu_stop_c": 150}"#);
        let crash = load(r#"{"stale_after_s": -1}"#);
        let fine = load(r#"{"cpu_stop_c": 80}"#);

        assert_eq!(off.workload.guard, Default::default());
        assert_eq!(off.room.target_c, 21.5, "the rest of the file still counts");
        assert_eq!(crash.workload.guard, Default::default());
        assert_eq!(fine.workload.guard.cpu_stop_c, 80.0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_the_part_that_is_wrong_is_reset_and_the_file_is_kept() {
        let dir = std::env::temp_dir().join(format!("hh-config-repair-{}", std::process::id()));
        let path = dir.join("config.json");
        std::fs::create_dir_all(&dir).unwrap();
        let file = r#"{"room":{"name":"Office","target_c":99},
            "workload":{"intensity_pct":500,"guard":{"cpu_stop_c":80},"folding":{"user":"me"}},
            "electricity":{"currency":"EUR"}}"#;
        std::fs::write(&path, file).unwrap();

        let (config, reset) = Config::load_repaired(&path).unwrap();

        assert_eq!(reset, ["heat load", "room"]);
        assert_eq!(config.validate(), Ok(()));
        assert_eq!((config.room.clone(), config.workload.intensity_pct), (RoomConfig::default(), 30.0));
        assert_eq!((config.workload.guard.cpu_stop_c, config.workload.folding.user.as_str()), (80.0, "me"));
        assert_eq!(config.electricity.currency, "EUR");
        assert_eq!(std::fs::read_to_string(dir.join("config.unrepaired.json")).unwrap(), file);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn too_many_people_in_the_file_cost_nothing_but_themselves() {
        let mut c: Config = serde_json::from_str(r#"{"room":{"name":"Office","presence":{"people":200}}}"#).unwrap();
        assert!(c.validate().is_err());

        assert_eq!(c.repair(), ["who is in the room"]);

        assert_eq!((c.room.name.as_str(), c.room.presence.people), ("Office", 0));
        c.room.presence.people = Presence::MAX_PEOPLE;
        assert_eq!(c.validate(), Ok(()));
    }

    fn paired_hue() -> HueConfig {
        let mut hue = HueConfig {
            enabled: true,
            address: Some("192.168.50.20".into()),
            bridge_id: "001788fffe00aa01".into(),
            key: Some("made-up-application-key-0001".into()),
            room_id: Some("room-made-up-1".into()),
            ..Default::default()
        };
        hue.set_pin([0xab; 32]);

        hue
    }

    #[test]
    fn the_hue_key_and_certificate_never_show_in_debug() {
        let shown = format!("{:?}", Config { smart: SmartConfig { hue: paired_hue() }, ..Default::default() });

        assert!(!shown.contains("made-up-application-key") && !shown.contains("abab"), "{shown}");
        assert!(shown.contains("192.168.50.20"), "the rest shows: {shown}");
    }

    #[test]
    fn the_pinned_certificate_is_kept_as_hex() {
        let hue = paired_hue();

        assert_eq!(hue.cert_sha256.as_deref(), Some("ab".repeat(32).as_str()));
        assert_eq!((hue.pin(), hue.paired()), (Some([0xab; 32]), true));
        assert!(!HueConfig { cert_sha256: Some("zz".repeat(32)), ..paired_hue() }.paired());
    }

    #[test]
    fn a_nonsense_hue_part_costs_only_the_hue_part() {
        for broken in [
            HueConfig { lamp_w: 500.0, ..paired_hue() },
            HueConfig { lamp_w: -1.0, ..paired_hue() },
            HueConfig { cert_sha256: Some("not hex".into()), ..paired_hue() },
            HueConfig { address: Some("bridge.example".into()), ..paired_hue() },
            HueConfig { address: Some("8.8.8.8".into()), ..paired_hue() },
        ] {
            let mut c = Config { smart: SmartConfig { hue: broken.clone() }, ..Default::default() };
            c.room.name = "Office".into();
            assert!(c.validate().is_err(), "{broken:?}");

            assert_eq!(c.repair(), ["Philips Hue"]);

            assert_eq!((c.room.name.as_str(), c.smart.hue.clone()), ("Office", HueConfig::default()));
        }
        let mut fine = Config { smart: SmartConfig { hue: paired_hue() }, ..Default::default() };
        assert_eq!(fine.repair(), Vec::<&str>::new());
    }

    #[test]
    fn forgetting_the_bridge_keeps_only_the_lamp_power() {
        let mut hue = HueConfig { lamp_w: 6.5, ..paired_hue() };

        hue.forget();

        assert_eq!(hue, HueConfig { lamp_w: 6.5, ..Default::default() });
    }

    #[test]
    fn partial_json_fills_defaults() {
        let c: Config = serde_json::from_str(r#"{"room":{"target_c":21.5}}"#).unwrap();
        assert_eq!(c.room.target_c, 21.5);
        assert_eq!(c.room.base_c, 20.0);
    }

    #[test]
    fn people_and_cat_add_heat() {
        let r = RoomConfig::default();
        let none = r.thermal(RoomActivity::default());
        assert_eq!(none.extra_heat_w, 0.0);
        let th = r.thermal(RoomActivity { people: 2, cat: true, ..Default::default() });
        assert!((th.extra_heat_w - (2.0 * 70.0 + 12.0)).abs() < 1e-9);
        assert_eq!(th.sources.len(), 2);
    }

    #[test]
    fn room_sensor_calibration() {
        let mut r = RoomSensorConfig { sensor_id: Some("x".into()), ..Default::default() };
        assert_eq!(r.estimate(25.0), None, "not calibrated yet");
        r.calibrate(25.0, 20.5);
        assert!((r.estimate(25.0).unwrap() - 20.5).abs() < 1e-9);
        r.calibrate(25.5, 21.0); // same offset → unchanged
        assert!((r.offset_c - 4.5).abs() < 1e-9);
        r.calibrate(25.0, 21.5); // offset 3.5 → moves 30 % towards it
        assert!((r.offset_c - 4.2).abs() < 1e-9);
        assert_eq!(r.calibrations, 3);
    }

    #[test]
    fn a_nonsense_learned_offset_costs_only_what_was_learned() {
        let mut c = Config::default();
        c.room.name = "Office".into();
        c.room.learned = LearnedOffset { offset_c: 1e9, corrections: 3, ..Default::default() };
        assert!(c.validate().unwrap_err().contains("learned offset"));

        c.repair();
        assert_eq!((c.room.name.as_str(), c.room.learned), ("Office", LearnedOffset::default()));
    }

    #[test]
    fn a_name_is_measured_in_letters_not_bytes() {
        let mut c = Config::default();
        c.room.boundaries = vec![Boundary { name: "ž".repeat(60), ..Default::default() }];
        assert_eq!(c.room.validate(), Ok(()));

        c.room.boundaries[0].name.push('ž');
        assert!(c.room.validate().is_err());
    }

    #[test]
    fn rejects_nonsense() {
        let mut c = Config::default();
        c.room.geometry.height_m = 0.0;
        assert!(c.validate().is_err());
        let mut c = Config::default();
        c.electricity.currency = "€".into();
        assert!(c.validate().is_err());
    }
}
