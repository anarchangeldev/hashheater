//! Philips Hue bridge: pairing, and reading which lamps are on and what a
//! temperature sensor says in one chosen room.
//!
//! Not tried on a real Hue bridge. Everything here is written against the
//! published shapes of the Hue API and tested against a stand-in bridge.
//!
//! - Reading uses API v2 only (`/clip/v2/resource/<type>`, key in the
//!   `hue-application-key` header). Pairing uses the two v1 paths a v2 bridge
//!   still has: `POST /api` for a key and `GET /api/0/config` for the bridge
//!   id and firmware. A bridge without v2 is [`PairError::TooOld`]; there is
//!   no v1 fallback.
//! - Reading is polling: [`Hue::read_now`] (lamps and temperature) every
//!   round, [`Hue::read_map`] (rooms and devices) now and then. A bridge
//!   that answers 429 or 503 means "skip this round" ([`ReadError::SkipRound`]).
//! - Turning the answers into what the room model needs ([`Seen`]) is pure:
//!   JSON and the current time go in, nothing reads the clock.
//! - The bridge's HTTPS certificate is signed by Philips' private root and
//!   names no IP, so normal verification can't work. The plan is to pin it:
//!   remember its SHA-256 at pairing and afterwards accept exactly that
//!   certificate. [`Bridge::pinned`] builds the agent that does this (see
//!   `hue_tls.rs`); a different certificate is [`ReadError::BridgeChanged`].
//! - The application key is a secret: it is never logged and shows as
//!   `<redacted>` in `Debug`.
//!
//! Resting on guesses, until tried on real hardware:
//! - a temperature report's `changed` time: up to two hours old counts
//!   (see [`STALE_AFTER_S`]);
//! - anything the bridge lists as a light counts as a lamp, so a smart plug
//!   that is on hints that somebody is in, too;
//! - how soon the bridge notices that a lamp was cut off at the wall switch.

use serde_json::Value;
use std::fmt;

pub use super::hue_tls::TlsMode;

/// Firmware from which a bridge speaks API v2.
pub const MIN_V2_SWVERSION: u64 = 1_948_086_000;
/// Model id of the first, round bridge, which never got API v2.
const ROUND_BRIDGE_MODEL: &str = "BSB001";
/// Ids of the devices a Hue thermometer shows as start with this.
pub const DEVICE_PREFIX: &str = "hue:";

/// A device id that is a Hue thermometer.
pub fn is_hue_device(id: &str) -> bool {
    id.starts_with(DEVICE_PREFIX)
}

/// A temperature report older than this is not used. A guess: the API
/// calls the time `changed`, which may mean "the value last changed", so a
/// room that holds its temperature reports nothing new for a long time.
/// Two hours keeps its thermometer; nobody could confirm what it means.
pub const STALE_AFTER_S: i64 = 2 * 3600;
/// The bridge allows 19 characters for the device part of `devicetype`.
const DEVICE_NAME_MAX: usize = 19;
/// Biggest answer read from the bridge.
const BODY_LIMIT: u64 = 4 << 20;

/// The application key ("username") the bridge hands out at pairing.
#[derive(Clone, PartialEq, Eq)]
pub struct Key(String);

impl Key {
    pub fn new(key: impl Into<String>) -> Self {
        Key(key.into())
    }

    /// The key itself, for storing it or sending it to the bridge. Never log it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(<redacted>)")
    }
}

/// Why pairing didn't give a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairError {
    /// The link button on the bridge wasn't pressed in the last 30 s.
    PressTheButton,
    /// The address doesn't answer like a Hue bridge.
    NotABridge,
    /// A bridge without API v2: the round one, or firmware that is too old.
    TooOld,
    Other(String),
}

impl fmt::Display for PairError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PairError::PressTheButton => f.write_str("press the link button on the bridge, then pair again"),
            PairError::NotABridge => f.write_str("that address doesn't answer like a Hue bridge"),
            PairError::TooOld => f.write_str("this Hue bridge is too old (no API v2); update its firmware"),
            PairError::Other(e) => write!(f, "pairing failed: {e}"),
        }
    }
}

impl std::error::Error for PairError {}

/// Why a reading round gave nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// The bridge is busy (429 or 503): not a failure, just try next round.
    SkipRound,
    /// The bridge doesn't know the key any more: pair again.
    KeyRejected,
    /// The bridge's certificate isn't the one pinned at pairing: pair again.
    BridgeChanged,
    Other(String),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::SkipRound => f.write_str("the bridge is busy; skipping this round"),
            ReadError::KeyRejected => f.write_str("the bridge refused the key; pair again"),
            ReadError::BridgeChanged => f.write_str("the bridge changed, pair again"),
            ReadError::Other(e) => write!(f, "reading the bridge failed: {e}"),
        }
    }
}

impl std::error::Error for ReadError {}

/// What `GET /api/0/config` says about a bridge (no key needed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeInfo {
    pub bridge_id: String,
    pub swversion: u64,
    pub api_version: String,
}

/// Reads the bridge's public config, refusing what isn't a bridge with API v2.
pub fn parse_config(v: &Value) -> Result<BridgeInfo, PairError> {
    let bridge_id = v["bridgeid"].as_str().ok_or(PairError::NotABridge)?;
    let swversion = v["swversion"].as_str().and_then(|s| s.parse::<u64>().ok()).ok_or(PairError::NotABridge)?;
    if v["modelid"].as_str() == Some(ROUND_BRIDGE_MODEL) || swversion < MIN_V2_SWVERSION {
        return Err(PairError::TooOld);
    }
    Ok(BridgeInfo {
        bridge_id: bridge_id.to_string(),
        swversion,
        api_version: v["apiversion"].as_str().unwrap_or_default().to_string(),
    })
}

/// Reads the answer to `POST /api`: a key, or why not.
pub fn parse_pair_answer(v: &Value) -> Result<Key, PairError> {
    let first = v.as_array().and_then(|a| a.first()).ok_or(PairError::NotABridge)?;
    if let Some(key) = first["success"]["username"].as_str() {
        return Ok(Key::new(key));
    }
    match first.get("error") {
        Some(e) if e["type"].as_u64() == Some(101) => Err(PairError::PressTheButton),
        Some(e) => Err(PairError::Other(e["description"].as_str().unwrap_or("unknown error").to_string())),
        None => Err(PairError::NotABridge),
    }
}

/// The name the app registers under, as the bridge app lists it.
pub fn devicetype(machine_name: &str) -> String {
    let name: String = machine_name.trim().chars().filter(|c| !c.is_control()).take(DEVICE_NAME_MAX).collect();
    format!("hashheater#{}", if name.is_empty() { "pc" } else { &name })
}

/// Where the bridge is and how to talk to it.
#[derive(Debug)]
pub struct Bridge {
    /// `https://<ip>` in use; a plain-http stand-in in tests.
    base: String,
    agent: ureq::Agent,
}

impl Bridge {
    pub fn new(base_url: impl Into<String>, agent: ureq::Agent) -> Self {
        Bridge { base: base_url.into().trim_end_matches('/').to_string(), agent }
    }

    /// A bridge reached over HTTPS pinned to its certificate
    /// ([`TlsMode::Pin`]), or remembering it while pairing ([`TlsMode::Remember`]).
    pub fn pinned(base_url: impl Into<String>, mode: TlsMode) -> Result<Self, rustls::Error> {
        Ok(Bridge::new(base_url, super::hue_tls::agent(mode)?))
    }

    /// The bridge's id and firmware; [`PairError::TooOld`] without API v2.
    pub fn info(&self) -> Result<BridgeInfo, PairError> {
        let (status, body) =
            answer(self.agent.get(format!("{}/api/0/config", self.base)).call()).map_err(PairError::Other)?;
        if status != 200 {
            return Err(PairError::NotABridge);
        }
        parse_config(&serde_json::from_str(&body).map_err(|_| PairError::NotABridge)?)
    }

    /// `GET` of one v2 resource type, e.g. `light`.
    fn resource(&self, rtype: &str, key: &Key) -> Result<Value, ReadError> {
        let req = self
            .agent
            .get(format!("{}/clip/v2/resource/{rtype}", self.base))
            .header("hue-application-key", key.expose());
        let res = req.call();
        if matches!(&res, Err(e) if super::hue_tls::is_bridge_changed(e)) {
            return Err(ReadError::BridgeChanged);
        }
        let (status, body) = answer(res).map_err(ReadError::Other)?;
        match status {
            200..=299 => {}
            429 | 503 => return Err(ReadError::SkipRound),
            401 | 403 => return Err(ReadError::KeyRejected),
            s => return Err(ReadError::Other(format!("the bridge answered {s} for {rtype}"))),
        }
        let v: Value = serde_json::from_str(&body).map_err(|_| ReadError::Other(format!("{rtype}: not JSON")))?;
        if !v["data"].is_array() {
            let why = v["errors"][0]["description"].as_str().unwrap_or("no data");
            return Err(ReadError::Other(format!("{rtype}: {why}")));
        }
        Ok(v)
    }
}

/// Status and body of an answer, whether or not the agent treats 4xx/5xx as
/// errors. Error texts carry no headers, so never the key.
fn answer(r: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<(u16, String), String> {
    match r {
        Ok(mut res) => {
            let status = res.status().as_u16();
            let body = res.body_mut().with_config().limit(BODY_LIMIT).read_to_string().map_err(|e| e.to_string())?;
            Ok((status, body))
        }
        Err(ureq::Error::StatusCode(status)) => Ok((status, String::new())),
        Err(e) => Err(e.to_string()),
    }
}

/// Asks the bridge for a key. The link button must have been pressed in the
/// last 30 s. Checks first that the bridge has API v2.
pub fn pair(bridge: &Bridge, machine_name: &str) -> Result<Key, PairError> {
    bridge.info()?;
    let body = serde_json::json!({ "devicetype": devicetype(machine_name) });
    let (status, text) =
        answer(bridge.agent.post(format!("{}/api", bridge.base)).send_json(&body)).map_err(PairError::Other)?;
    if status != 200 {
        return Err(PairError::NotABridge);
    }
    parse_pair_answer(&serde_json::from_str(&text).map_err(|_| PairError::NotABridge)?)
}

/// Pairs with the bridge at `base_url` over HTTPS, remembering its
/// certificate: the key and the certificate's SHA-256 to pin from then on.
/// A fresh agent and slot per attempt; the slot is read only once the key
/// came back, so a failed attempt leaves nothing behind.
pub fn pair_at(base_url: &str, machine_name: &str) -> Result<(Key, [u8; 32]), PairError> {
    let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let bridge =
        Bridge::pinned(base_url, TlsMode::Remember(slot.clone())).map_err(|e| PairError::Other(e.to_string()))?;
    let key = pair(&bridge, machine_name)?;
    let pin = slot.lock().unwrap_or_else(|p| p.into_inner()).take();
    pin.map(|pin| (key, pin)).ok_or_else(|| PairError::Other("no certificate was seen".into()))
}

/// A paired bridge.
#[derive(Debug)]
pub struct Hue {
    bridge: Bridge,
    key: Key,
}

impl Hue {
    pub fn new(bridge: Bridge, key: Key) -> Self {
        Hue { bridge, key }
    }

    /// Rooms and devices: which lamp and sensor is in which room. Changes
    /// rarely, so read it now and then, not every round.
    pub fn read_map(&self) -> Result<RoomMap, ReadError> {
        let rooms = self.bridge.resource("room", &self.key)?;
        let devices = self.bridge.resource("device", &self.key)?;
        Ok(RoomMap::from_json(&rooms, &devices))
    }

    /// Lamps and temperature sensors as they are now; read every round.
    pub fn read_now(&self) -> Result<Reading, ReadError> {
        let lights = self.bridge.resource("light", &self.key)?;
        let temps = self.bridge.resource("temperature", &self.key)?;
        // Only lamps go by it: without it, all of them count.
        let links = match self.bridge.resource("zigbee_connectivity", &self.key) {
            Err(ReadError::Other(_)) => Value::Null,
            links => links?,
        };

        Ok(Reading::from_json(&lights, &temps).without_lamps_cut_off(&links))
    }
}

/// The `data` array of a v2 answer (`{"errors": [], "data": [...]}`).
fn data(v: &Value) -> &[Value] {
    v["data"].as_array().map(Vec::as_slice).unwrap_or_default()
}

fn owner(v: &Value) -> String {
    v["owner"]["rid"].as_str().unwrap_or_default().to_string()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Room {
    pub id: String,
    pub name: String,
    /// Ids of the devices in the room (lamps and sensors are owned by devices).
    pub devices: Vec<String>,
}

/// Which device is in which room.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RoomMap {
    pub rooms: Vec<Room>,
}

impl RoomMap {
    /// From the `room` and `device` answers. Room children that aren't known
    /// devices are left out.
    pub fn from_json(rooms: &Value, devices: &Value) -> RoomMap {
        let known: Vec<&str> = data(devices).iter().filter_map(|d| d["id"].as_str()).collect();
        let rooms = data(rooms)
            .iter()
            .filter_map(|r| {
                let devices = r["children"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                    .iter()
                    .filter(|c| c["rtype"] == "device")
                    .filter_map(|c| c["rid"].as_str())
                    .filter(|id| known.contains(id))
                    .map(str::to_string)
                    .collect();
                Some(Room {
                    id: r["id"].as_str()?.to_string(),
                    name: r["metadata"]["name"].as_str().unwrap_or_default().to_string(),
                    devices,
                })
            })
            .collect();
        RoomMap { rooms }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Light {
    /// Device that owns the lamp.
    pub owner: String,
    pub on: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sensor {
    /// The temperature resource's own id.
    pub id: String,
    /// Device that owns the sensor.
    pub owner: String,
    pub enabled: bool,
    pub valid: bool,
    pub celsius: Option<f64>,
    /// When the value last changed (unix seconds), if the bridge said.
    pub changed_unix: Option<i64>,
}

impl Sensor {
    /// The temperature, if the sensor is on, the value valid and not stale.
    /// A report without a time (only the deprecated field) can't be judged
    /// stale and is used.
    pub fn usable(&self, now_unix: i64) -> Option<f64> {
        let fresh = self.changed_unix.is_none_or(|t| now_unix - t <= STALE_AFTER_S);
        self.celsius.filter(|c| self.enabled && self.valid && fresh && c.is_finite())
    }
}

/// Lamps and sensors as read in one round.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Reading {
    pub lights: Vec<Light>,
    pub sensors: Vec<Sensor>,
}

impl Reading {
    /// From the `light` and `temperature` answers.
    pub fn from_json(lights: &Value, temps: &Value) -> Reading {
        let lights = data(lights)
            .iter()
            .map(|l| Light { owner: owner(l), on: l["on"]["on"].as_bool().unwrap_or(false) })
            .collect();
        let sensors = data(temps)
            .iter()
            .map(|t| {
                let report = &t["temperature"]["temperature_report"];
                Sensor {
                    id: t["id"].as_str().unwrap_or_default().to_string(),
                    owner: owner(t),
                    enabled: t["enabled"].as_bool().unwrap_or(false),
                    valid: t["temperature"]["temperature_valid"].as_bool().unwrap_or(false),
                    // temperature.temperature is deprecated in favour of the report.
                    celsius: report["temperature"].as_f64().or_else(|| t["temperature"]["temperature"].as_f64()),
                    changed_unix: report["changed"].as_str().and_then(parse_rfc3339),
                }
            })
            .collect();
        Reading { lights, sensors }
    }

    /// Without the lamps the bridge has lost touch with, by the
    /// `zigbee_connectivity` answer: a lamp cut off at the wall switch is
    /// still "on" in its own.
    fn without_lamps_cut_off(mut self, links: &Value) -> Reading {
        let lost: Vec<String> = data(links).iter().filter(|l| l["status"] != "connected").map(owner).collect();
        self.lights.retain(|l| !lost.contains(&l.owner));

        self
    }
}

/// What the bridge shows about one room.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Seen {
    /// Every room on the bridge, (id, name), to choose from.
    pub rooms: Vec<(String, String)>,
    /// How many lamps are on in the chosen room.
    pub lit: usize,
    /// Every usable thermometer in the chosen room: (its sensor's id, °C),
    /// in the order of their ids.
    pub temperatures: Vec<(String, f64)>,
}

impl Seen {
    pub fn new(map: &RoomMap, now: &Reading, room_id: &str, now_unix: i64) -> Seen {
        let rooms = map.rooms.iter().map(|r| (r.id.clone(), r.name.clone())).collect();
        let Some(room) = map.rooms.iter().find(|r| r.id == room_id) else {
            return Seen { rooms, ..Seen::default() };
        };
        let here = |owner: &String| room.devices.contains(owner);
        let lit = now.lights.iter().filter(|l| l.on && here(&l.owner)).count();
        let mut temperatures: Vec<_> = now
            .sensors
            .iter()
            .filter(|s| here(&s.owner))
            .filter_map(|s| Some((s.id.clone(), s.usable(now_unix)?)))
            .collect();
        temperatures.sort_by(|a, b| a.0.cmp(&b.0));
        Seen { rooms, lit, temperatures }
    }

    /// [`Seen::new`] straight from the four v2 answers.
    pub fn from_json(
        rooms: &Value,
        devices: &Value,
        lights: &Value,
        temps: &Value,
        room_id: &str,
        now_unix: i64,
    ) -> Seen {
        Seen::new(&RoomMap::from_json(rooms, devices), &Reading::from_json(lights, temps), room_id, now_unix)
    }

    /// A lamp on in the room hints that somebody is there.
    pub fn somebody_hint(&self) -> bool {
        self.lit > 0
    }
}

/// Unix seconds of an RFC 3339 time such as `2026-01-15T12:00:00.123Z` or
/// `2026-01-15T13:00:00+01:00`.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let num = |from: usize, len: usize| -> Option<i64> {
        let part = s.get(from..from + len)?;
        part.bytes().all(|c| c.is_ascii_digit()).then(|| part.parse().ok())?
    };
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let (y, mo, d, h, mi, sec) = (num(0, 4)?, num(5, 2)?, num(8, 2)?, num(11, 2)?, num(14, 2)?, num(17, 2)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(frac) = rest.strip_prefix('.') {
        let digits = frac.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        rest = &frac[digits..];
    }
    let offset = match rest.as_bytes() {
        [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let (oh, om) = (rest[1..3].parse::<i64>().ok()?, rest[4..6].parse::<i64>().ok()?);
            (oh * 3600 + om * 60) * if *sign == b'-' { -1 } else { 1 }
        }
        _ => return None,
    };
    Some(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + sec - offset)
}

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant's method).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// SHA-256 of a certificate (DER bytes), the value pinned at pairing. Uses
/// ring's SHA-256 as rustls exposes it (the hash of a TLS 1.3 suite), so no
/// extra crate is needed.
pub fn cert_sha256(cert_der: &[u8]) -> [u8; 32] {
    let suite = rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256.tls13().expect("a TLS 1.3 suite");
    let digest = suite.common.hash_provider.hash(cert_der);
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_ref());
    out
}

/// Whether a certificate is exactly the one pinned at pairing. A different
/// one means the bridge changed (or something stands in between): refuse it
/// and ask to pair again.
pub fn pin_matches(cert_der: &[u8], pinned_sha256: &[u8; 32]) -> bool {
    cert_sha256(cert_der).iter().zip(pinned_sha256).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// 2026-01-15T12:00:00Z
    const NOW: i64 = 1_768_478_400;

    /// A stand-in bridge on 127.0.0.1 over plain http. Answers each
    /// `"METHOD /path"` with a recorded status and body and keeps every request
    /// it got (request line, headers, body) for the test to look at.
    struct StandIn {
        base: String,
        got: Arc<Mutex<Vec<String>>>,
    }

    fn stand_in(routes: &[(&str, u16, Value)]) -> StandIn {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let routes: Vec<(String, u16, String)> =
            routes.iter().map(|(r, s, b)| (r.to_string(), *s, b.to_string())).collect();
        let got = Arc::new(Mutex::new(Vec::new()));
        let log = got.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                    head.push_str(&line);
                }
                let mut body = vec![0; len];
                let _ = reader.read_exact(&mut body);
                let request_line = head.lines().next().unwrap_or("").to_string();
                log.lock().unwrap().push(format!("{head}\n{}", String::from_utf8_lossy(&body)));
                let (status, answer) = routes
                    .iter()
                    .find(|(r, _, _)| request_line.starts_with(&format!("{r} ")))
                    .map(|(_, s, b)| (*s, b.clone()))
                    .unwrap_or((404, "not found".into()));
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
            }
        });
        StandIn { base, got }
    }

    fn agent() -> ureq::Agent {
        ureq::Agent::new_with_defaults()
    }

    fn config_v2() -> Value {
        json!({"name": "Test bridge", "bridgeid": "001788FFFE000001", "swversion": "1972004020",
               "apiversion": "1.72.0", "modelid": "BSB002"})
    }

    fn rooms() -> Value {
        json!({"errors": [], "data": [
            {"id": "room-a", "type": "room", "metadata": {"name": "Study"},
             "children": [{"rid": "dev-1", "rtype": "device"}, {"rid": "dev-2", "rtype": "device"},
                          {"rid": "dev-s", "rtype": "device"}]},
            {"id": "room-b", "type": "room", "metadata": {"name": "Kitchen"},
             "children": [{"rid": "dev-3", "rtype": "device"}, {"rid": "dev-t", "rtype": "device"}]}
        ]})
    }

    fn devices() -> Value {
        json!({"errors": [], "data": [
            {"id": "dev-1", "type": "device"}, {"id": "dev-2", "type": "device"}, {"id": "dev-3", "type": "device"},
            {"id": "dev-s", "type": "device"}, {"id": "dev-t", "type": "device"}
        ]})
    }

    fn lights() -> Value {
        json!({"errors": [], "data": [
            {"id": "l1", "type": "light", "owner": {"rid": "dev-1", "rtype": "device"},
             "on": {"on": true}, "dimming": {"brightness": 50.0}},
            {"id": "l2", "type": "light", "owner": {"rid": "dev-2", "rtype": "device"}, "on": {"on": false}},
            {"id": "l3", "type": "light", "owner": {"rid": "dev-3", "rtype": "device"}, "on": {"on": true}}
        ]})
    }

    fn temp(owner: &str, enabled: bool, valid: bool, changed: &str, c: f64) -> Value {
        json!({"id": format!("t-{owner}"), "type": "temperature", "owner": {"rid": owner, "rtype": "device"},
               "enabled": enabled,
               "temperature": {"temperature": c, "temperature_valid": valid,
                               "temperature_report": {"changed": changed, "temperature": c}}})
    }

    fn temps(list: Vec<Value>) -> Value {
        json!({"errors": [], "data": list})
    }

    fn seen(lights: &Value, temps: &Value) -> Seen {
        Seen::from_json(&rooms(), &devices(), lights, temps, "room-a", NOW)
    }

    // --- pairing ---

    #[test]
    fn pairing_without_the_button_pressed_says_press_it() {
        let s = stand_in(&[
            ("GET /api/0/config", 200, config_v2()),
            (
                "POST /api",
                200,
                json!([{"error": {"type": 101, "address": "", "description": "link button not pressed"}}]),
            ),
        ]);
        assert_eq!(pair(&Bridge::new(&s.base, agent()), "desk"), Err(PairError::PressTheButton));
    }

    #[test]
    fn pairing_success_gives_the_key_and_names_the_app() {
        let s = stand_in(&[
            ("GET /api/0/config", 200, config_v2()),
            ("POST /api", 200, json!([{"success": {"username": "made-up-key-123"}}])),
        ]);
        let key = pair(&Bridge::new(&s.base, agent()), "desk").unwrap();
        assert_eq!(key.expose(), "made-up-key-123");
        let got = s.got.lock().unwrap();
        let post = got.iter().find(|r| r.starts_with("POST /api ")).expect("a POST");
        let body: Value = serde_json::from_str(post.split("\r\n\n").last().unwrap()).unwrap();
        assert_eq!(body, json!({"devicetype": "hashheater#desk"}));
    }

    #[test]
    fn a_bridge_without_v2_is_too_old_and_is_not_asked_for_a_key() {
        let mut old = config_v2();
        old["swversion"] = json!("1941132080");
        let s =
            stand_in(&[("GET /api/0/config", 200, old), ("POST /api", 200, json!([{"success": {"username": "k"}}]))]);
        assert_eq!(pair(&Bridge::new(&s.base, agent()), "desk"), Err(PairError::TooOld));
        assert!(!s.got.lock().unwrap().iter().any(|r| r.starts_with("POST")));
    }

    #[test]
    fn the_old_round_bridge_is_too_old() {
        let v = json!({"name": "Old", "bridgeid": "001788FFFE000002", "swversion": "01041302", "apiversion": "1.16.0",
                       "modelid": "BSB001"});
        assert_eq!(parse_config(&v), Err(PairError::TooOld));
    }

    #[test]
    fn something_that_is_not_a_bridge_says_so() {
        let s = stand_in(&[("GET /other", 200, json!({}))]);
        assert_eq!(pair(&Bridge::new(&s.base, agent()), "desk"), Err(PairError::NotABridge));
        assert_eq!(parse_config(&json!({"hello": "world"})), Err(PairError::NotABridge));
    }

    #[test]
    fn bridge_info_reads_id_and_versions() {
        let info = parse_config(&config_v2()).unwrap();
        assert_eq!(info.bridge_id, "001788FFFE000001");
        assert_eq!(info.swversion, 1_972_004_020);
        assert_eq!(info.api_version, "1.72.0");
    }

    #[test]
    fn devicetype_is_short_enough_for_the_bridge() {
        assert_eq!(devicetype("desk"), "hashheater#desk");
        assert_eq!(devicetype("a-very-long-machine-name-indeed"), "hashheater#a-very-long-machine");
    }

    #[test]
    fn the_key_never_shows_in_debug() {
        let k = Key::new("secret-key-abc");
        assert!(!format!("{k:?}").contains("secret-key-abc"));
        let hue = Hue::new(Bridge::new("http://127.0.0.1:1", agent()), k);
        assert!(!format!("{hue:?}").contains("secret-key-abc"));
    }

    // --- what the bridge shows ---

    #[test]
    fn rooms_are_listed_with_names() {
        let s = seen(&lights(), &temps(vec![]));
        assert_eq!(s.rooms, vec![("room-a".into(), "Study".into()), ("room-b".into(), "Kitchen".into())]);
    }

    #[test]
    fn lamps_of_another_room_are_not_counted() {
        let s = seen(&lights(), &temps(vec![]));
        // l1 (dimmed, but on) is lit in the study; l2 is off; l3 is in the kitchen.
        assert_eq!(s.lit, 1);
        assert!(s.somebody_hint());
    }

    #[test]
    fn a_lamp_cut_off_at_the_wall_switch_is_not_lit() {
        // The bridge goes on saying that a lamp without power is on.
        let lit = |status: &str| {
            let link = json!({"id": "z1", "type": "zigbee_connectivity", "status": status,
                              "owner": {"rid": "dev-1", "rtype": "device"}});
            let s = stand_in(&[
                ("GET /clip/v2/resource/light", 200, lights()),
                ("GET /clip/v2/resource/temperature", 200, temps(vec![])),
                ("GET /clip/v2/resource/zigbee_connectivity", 200, json!({"errors": [], "data": [link]})),
            ]);
            let map = RoomMap::from_json(&rooms(), &devices());

            Seen::new(&map, &hue_at(&s).read_now().unwrap(), "room-a", NOW).lit
        };

        assert_eq!(lit("connected"), 1);
        for lost in ["connectivity_issue", "disconnected", "unidirectional_incoming"] {
            assert_eq!(lit(lost), 0, "{lost}");
        }
    }

    #[test]
    fn no_lamp_lit_is_no_hint() {
        let l = json!({"errors": [], "data": []});
        let s = seen(&l, &temps(vec![]));
        assert!(!s.somebody_hint());
    }

    #[test]
    fn a_fresh_temperature_in_the_room_is_used() {
        let t = temps(vec![
            temp("dev-t", true, true, "2026-01-15T11:50:00Z", 5.0),
            temp("dev-s", true, true, "2026-01-15T11:55:00.250Z", 21.5),
        ]);
        assert_eq!(seen(&lights(), &t).temperatures, [("t-dev-s".into(), 21.5)]);
    }

    #[test]
    fn every_thermometer_in_the_room_is_its_own_whichever_reported_last() {
        let a = temp("dev-s", true, true, "2026-01-15T11:55:00Z", 21.5);
        let b = temp("dev-2", true, true, "2026-01-15T11:58:00Z", 20.0);
        let both = [("t-dev-2".to_string(), 20.0), ("t-dev-s".to_string(), 21.5)];

        assert_eq!(seen(&lights(), &temps(vec![a.clone(), b.clone()])).temperatures, both);
        assert_eq!(seen(&lights(), &temps(vec![b, a])).temperatures, both, "the same ids, in the same order");
    }

    #[test]
    fn a_room_that_holds_its_temperature_keeps_its_thermometer_for_two_hours() {
        // A guess: `changed` may mean "the value last changed", so a steady
        // room reports nothing new for a long time.
        let t = temps(vec![temp("dev-s", true, true, "2026-01-15T10:30:00Z", 21.5)]);
        assert_eq!(seen(&lights(), &t).temperatures, [("t-dev-s".into(), 21.5)]);
    }

    #[test]
    fn the_pinned_hash_never_shows_in_debug() {
        let shown = format!("{:?}", TlsMode::Pin([0xab; 32]));
        assert!(!shown.contains("171") && !shown.to_lowercase().contains("ab, "), "{shown}");
        assert!(shown.contains("Pin"), "{shown}");
    }

    #[test]
    fn a_stale_temperature_is_no_temperature() {
        let t = temps(vec![temp("dev-s", true, true, "2026-01-15T09:59:00Z", 21.5)]);
        assert_eq!(seen(&lights(), &t).temperatures, []);
        // The same instant written with an offset is just as stale.
        let t = temps(vec![temp("dev-s", true, true, "2026-01-15T10:59:00+01:00", 21.5)]);
        assert_eq!(seen(&lights(), &t).temperatures, []);
    }

    #[test]
    fn a_disabled_or_invalid_temperature_is_no_temperature() {
        let t = temps(vec![temp("dev-s", false, true, "2026-01-15T11:59:00Z", 21.5)]);
        assert_eq!(seen(&lights(), &t).temperatures, []);
        let t = temps(vec![temp("dev-s", true, false, "2026-01-15T11:59:00Z", 21.5)]);
        assert_eq!(seen(&lights(), &t).temperatures, []);
    }

    #[test]
    fn the_deprecated_temperature_field_still_works() {
        let t = json!({"errors": [], "data": [
            {"id": "t1", "owner": {"rid": "dev-s", "rtype": "device"}, "enabled": true,
             "temperature": {"temperature": 19.25, "temperature_valid": true}}
        ]});
        assert_eq!(seen(&lights(), &t).temperatures, [("t1".into(), 19.25)]);
    }

    #[test]
    fn an_unknown_room_sees_nothing() {
        let t = temps(vec![temp("dev-s", true, true, "2026-01-15T11:59:00Z", 21.5)]);
        let s = Seen::from_json(&rooms(), &devices(), &lights(), &t, "room-gone", NOW);
        assert_eq!(s.lit, 0);
        assert_eq!(s.temperatures, []);
        assert_eq!(s.rooms.len(), 2);
    }

    #[test]
    fn rfc3339_times_are_read() {
        assert_eq!(parse_rfc3339("2026-01-15T12:00:00Z"), Some(NOW));
        assert_eq!(parse_rfc3339("2026-01-15T13:00:00.5+01:00"), Some(NOW));
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2026-01-15T07:30:00-04:30"), Some(NOW));
        assert_eq!(parse_rfc3339("2026-01-15T12:00:00.123456Z"), Some(NOW));
        assert_eq!(parse_rfc3339("yesterday"), None);
        assert_eq!(parse_rfc3339("2026-01-15T12:00:00.Z"), None);
        assert_eq!(parse_rfc3339("2026-13-15T12:00:00Z"), None);
    }

    // --- reading over HTTP ---

    fn hue_at(s: &StandIn) -> Hue {
        Hue::new(Bridge::new(&s.base, agent()), Key::new("made-up-key-123"))
    }

    #[test]
    fn reading_sends_the_key_and_sees_the_room() {
        let t = temps(vec![temp("dev-s", true, true, "2026-01-15T11:59:00Z", 21.5)]);
        let s = stand_in(&[
            ("GET /clip/v2/resource/room", 200, rooms()),
            ("GET /clip/v2/resource/device", 200, devices()),
            ("GET /clip/v2/resource/light", 200, lights()),
            ("GET /clip/v2/resource/temperature", 200, t),
        ]);
        let hue = hue_at(&s);
        let map = hue.read_map().unwrap();
        let now = hue.read_now().unwrap();
        let seen = Seen::new(&map, &now, "room-a", NOW);
        assert_eq!(seen.lit, 1);
        assert_eq!(seen.temperatures, [("t-dev-s".into(), 21.5)]);
        let got = s.got.lock().unwrap();
        assert_eq!(got.len(), 5);
        assert!(got.iter().all(|r| r.to_ascii_lowercase().contains("hue-application-key: made-up-key-123")));
    }

    #[test]
    fn too_many_requests_skips_the_round() {
        let s = stand_in(&[
            ("GET /clip/v2/resource/light", 429, json!({"errors": [{"description": "too many"}], "data": []})),
            ("GET /clip/v2/resource/temperature", 200, temps(vec![])),
        ]);
        assert_eq!(hue_at(&s).read_now().unwrap_err(), ReadError::SkipRound);
    }

    #[test]
    fn a_busy_bridge_skips_the_round() {
        let s = stand_in(&[("GET /clip/v2/resource/room", 503, json!({"errors": [], "data": []}))]);
        assert_eq!(hue_at(&s).read_map().unwrap_err(), ReadError::SkipRound);
    }

    #[test]
    fn a_refused_key_says_so() {
        let s = stand_in(&[(
            "GET /clip/v2/resource/light",
            403,
            json!({"errors": [{"description": "unauthorized user"}], "data": []}),
        )]);
        assert_eq!(hue_at(&s).read_now().unwrap_err(), ReadError::KeyRejected);
    }

    // --- certificate pin ---

    #[test]
    fn sha256_is_sha256() {
        let h = cert_sha256(b"abc");
        let hex: String = h.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn the_pinned_certificate_is_accepted() {
        let cert = b"made-up certificate bytes".to_vec();
        assert!(pin_matches(&cert, &cert_sha256(&cert)));
    }

    #[test]
    fn a_certificate_with_another_hash_is_refused() {
        let pinned = cert_sha256(b"made-up certificate bytes");
        assert!(!pin_matches(b"another certificate", &pinned));
        let mut almost = pinned;
        almost[31] ^= 1;
        assert!(!pin_matches(b"made-up certificate bytes", &almost));
    }
}
