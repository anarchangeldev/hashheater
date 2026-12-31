//! The Philips Hue bridge, asked on a thread of its own (like the weather):
//! which lamps are lit in the chosen room and what its thermometer says.
//!
//! Nothing is asked until a bridge is paired and Hue is on. Lamps and
//! temperatures every 30 s; rooms and devices every 5 minutes and right
//! after pairing. A busy bridge keeps the last reading, which still gets
//! older; the engine goes by a reading only while it is fresh. A changed
//! certificate or a refused key stops polling until the bridge is paired again.

use hashheater_core::config::{Hints, HueConfig};
use hashheater_core::sensors::{DeviceKind, DeviceSample};
use hashheater_core::settings::Settings;
use hashheater_core::smart::hue::{self, Bridge, Hue, Key, PairError, ReadError, Reading, RoomMap, Seen, TlsMode};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Lamps and temperatures are asked this often, s.
pub const READ_EVERY_S: f64 = 30.0;
/// Rooms and devices are asked this often, s.
pub const MAP_EVERY_S: f64 = 300.0;
/// A reading older than this counts for nothing, s.
pub const FRESH_FOR_S: f64 = 120.0;

/// What is asked of a bridge.
pub trait Reads {
    fn read_map(&self) -> Result<RoomMap, ReadError>;
    fn read_now(&self) -> Result<Reading, ReadError>;
}

impl Reads for Hue {
    fn read_map(&self) -> Result<RoomMap, ReadError> {
        Hue::read_map(self)
    }

    fn read_now(&self) -> Result<Reading, ReadError> {
        Hue::read_now(self)
    }
}

/// What the polling found, for the engine and the routes.
#[derive(Debug, Clone, Default)]
pub struct Polled {
    /// The latest reading and when it was read, unix seconds.
    pub seen: Option<(Seen, f64)>,
    /// The bridge's rooms, (id, name), to choose from.
    pub rooms: Vec<(String, String)>,
    /// Why the last round gave nothing (cleared by the next good one).
    pub error: Option<String>,
    /// Polling stopped until the bridge is paired again.
    pub halted: bool,
}

impl Polled {
    /// The latest reading, if it is fresh at `now`.
    pub fn fresh(&self, now: f64) -> Option<&Seen> {
        self.seen.as_ref().filter(|(_, at)| (now - at).abs() <= FRESH_FOR_S).map(|(seen, _)| seen)
    }
}

/// When to ask what; owned by the polling thread.
#[derive(Debug, Default)]
pub struct Poller {
    map: Option<RoomMap>,
    next_map: f64,
    next_read: f64,
}

impl Poller {
    /// Ask what is due at `now` (unix seconds) for the Hue room `room_id`,
    /// and tell `out`. The bridge is asked without `out` held. `false`
    /// once polling has to stop.
    pub fn round(&mut self, bridge: &dyn Reads, room_id: &str, now: f64, out: &Published) -> bool {
        if now >= self.next_map {
            // Soon again if it fails.
            self.next_map = now + READ_EVERY_S;
            match bridge.read_map() {
                Ok(map) => {
                    self.next_map = now + MAP_EVERY_S;
                    let rooms = map.rooms.iter().map(|r| (r.id.clone(), r.name.clone())).collect();
                    out.tell(|p| p.rooms = rooms);
                    self.map = Some(map);
                }
                Err(e) => {
                    if !failed(e, out) {
                        return false;
                    }
                }
            }
        }
        let Some(map) = &self.map else { return true };
        if now < self.next_read {
            return true;
        }
        self.next_read = now + READ_EVERY_S;
        match bridge.read_now() {
            Ok(reading) => {
                let seen = Seen::new(map, &reading, room_id, now as i64);
                out.tell(|p| (p.seen, p.error) = (Some((seen, now)), None));

                true
            }
            Err(e) => failed(e, out),
        }
    }

    /// Ask again at the next round.
    pub fn again(&mut self) {
        self.next_read = 0.0;
    }
}

/// Tell why a round gave nothing; `false` when polling has to stop. A busy
/// bridge is no failure: the last reading stays, and gets older.
fn failed(e: ReadError, out: &Published) -> bool {
    match e {
        ReadError::SkipRound => true,
        // Asking again can't help: only pairing again does.
        ReadError::BridgeChanged | ReadError::KeyRejected => {
            out.tell(|p| (p.error, p.halted) = (Some(e.to_string()), true));

            false
        }
        ReadError::Other(_) => {
            out.tell(|p| p.error = Some(e.to_string()));

            true
        }
    }
}

/// Where the thread publishes, and whether it was told to stop meanwhile.
pub struct Published {
    polled: Arc<Mutex<Polled>>,
    stop: Arc<AtomicBool>,
}

impl Published {
    /// Change what is published, unless polling was stopped meanwhile.
    fn tell(&self, change: impl FnOnce(&mut Polled)) {
        let mut polled = self.polled.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.stop.load(Ordering::SeqCst) {
            change(&mut polled);
        }
    }
}

/// A bridge to ask, made from the config.
pub type Connect = Arc<dyn Fn(&HueConfig) -> Option<Box<dyn Reads + Send>> + Send + Sync>;

/// The bridge at the paired address, over HTTPS pinned to its certificate.
fn connect_pinned(cfg: &HueConfig) -> Option<Box<dyn Reads + Send>> {
    let (address, key, pin) = (cfg.address.as_ref()?, cfg.key.as_ref()?, cfg.pin()?);
    let bridge = Bridge::pinned(format!("https://{address}"), TlsMode::Pin(pin)).ok()?;

    Some(Box::new(Hue::new(bridge, Key::new(key.clone()))))
}

/// What pairing gives: the key, the certificate to pin and the bridge's id.
#[derive(Debug, Clone, PartialEq)]
pub struct Paired {
    pub key: Key,
    pub pin: [u8; 32],
    pub bridge_id: String,
}

/// Pairs with the bridge at a private address, under a machine name.
pub type Pair = Arc<dyn Fn(Ipv4Addr, &str) -> Result<Paired, PairError> + Send + Sync>;

/// Pairs over HTTPS, remembering the certificate; then asks the bridge,
/// pinned to it, for its id.
fn pair_pinned(address: Ipv4Addr, machine_name: &str) -> Result<Paired, PairError> {
    let url = format!("https://{address}");
    let (key, pin) = hue::pair_at(&url, machine_name)?;
    let info = Bridge::pinned(url, TlsMode::Pin(pin)).ok().and_then(|b| b.info().ok());

    Ok(Paired { key, pin, bridge_id: info.map(|i| i.bridge_id).unwrap_or_default() })
}

/// The mDNS service Hue bridges announce.
pub const SERVICE: &str = "_hue._tcp.local.";

/// A bridge announced on the home network.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Found {
    pub address: Ipv4Addr,
    pub bridge_id: String,
}

/// A bridge from an announcement: at a private IPv4 address only, by the
/// same rule as fleet machines.
pub fn found(addresses: impl IntoIterator<Item = IpAddr>, bridge_id: Option<&str>) -> Option<Found> {
    let address = addresses.into_iter().find_map(|ip| match ip {
        IpAddr::V4(v4) if crate::fleet::usable(&ip) => Some(v4),
        _ => None,
    })?;

    Some(Found { address, bridge_id: bridge_id.unwrap_or_default().to_string() })
}

/// Bridges announcing themselves on the local network over mDNS within
/// `wait`. Never Philips' cloud discovery.
pub fn discover(wait: Duration) -> Result<Vec<Found>, String> {
    use mdns_sd::{ServiceDaemon, ServiceEvent};
    let daemon = ServiceDaemon::new().map_err(|e| e.to_string())?;
    let events = daemon.browse(SERVICE).map_err(|e| e.to_string())?;
    let until = std::time::Instant::now() + wait;
    let mut bridges: Vec<Found> = Vec::new();
    while let Some(left) = until.checked_duration_since(std::time::Instant::now()) {
        match events.recv_timeout(left) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                let bridge = found(info.get_addresses().iter().copied(), info.get_property_val_str("bridgeid"));
                if let Some(b) = bridge.filter(|b| !bridges.contains(b)) {
                    bridges.push(b);
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    let _ = daemon.shutdown();

    Ok(bridges)
}

struct Running {
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

/// The polling thread and what it found. Cloned handles share both.
#[derive(Clone)]
pub struct HueLink {
    polled: Arc<Mutex<Polled>>,
    running: Arc<Mutex<Option<Running>>>,
    /// Ask at the next round, whenever the last time was.
    again: Arc<AtomicBool>,
    connect: Connect,
    pair: Pair,
}

impl Default for HueLink {
    fn default() -> Self {
        Self::with_connect(Arc::new(connect_pinned))
    }
}

impl HueLink {
    /// One that reaches bridges through `connect` (a stand-in in tests).
    pub fn with_connect(connect: Connect) -> Self {
        let pair = Arc::new(pair_pinned);
        Self { polled: Default::default(), running: Default::default(), again: Default::default(), connect, pair }
    }

    /// One that pairs through `pair` (a stand-in in tests).
    pub fn with_pair(self, pair: Pair) -> Self {
        Self { pair, ..self }
    }

    /// Pair with the bridge at `address` (blocking: the bridge is asked).
    pub fn pair(&self, address: Ipv4Addr, machine_name: &str) -> Result<Paired, PairError> {
        (self.pair)(address, machine_name)
    }

    /// What polling found so far.
    pub fn polled(&self) -> Polled {
        self.polled.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The latest reading, if it is fresh at `now`.
    pub fn fresh(&self, now: f64) -> Option<Seen> {
        self.polled.lock().unwrap_or_else(PoisonError::into_inner).fresh(now).cloned()
    }

    /// Whether the thread is polling.
    pub fn is_running(&self) -> bool {
        self.running.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|r| !r.thread.is_finished())
    }

    /// (Re)start polling with the settings as they are, from scratch. Only
    /// a paired bridge with Hue on is asked; `false` otherwise.
    pub fn start(&self, settings: &Settings) -> bool {
        self.stop();
        let cfg = settings.read(|c| c.smart.hue.clone());
        if !(cfg.enabled && cfg.paired()) {
            return false;
        }
        let Some(bridge) = (self.connect)(&cfg) else {
            self.polled.lock().unwrap_or_else(PoisonError::into_inner).error =
                Some("the bridge can't be reached this way; pair again".into());
            return false;
        };
        let stop = Arc::new(AtomicBool::new(false));
        let out = Published { polled: self.polled.clone(), stop: stop.clone() };
        let (settings, again) = (settings.clone(), self.again.clone());
        let poll = move || {
            let mut poller = Poller::default();
            while !out.stop.load(Ordering::SeqCst) {
                let cfg = settings.read(|c| c.smart.hue.clone());
                if !(cfg.enabled && cfg.paired()) {
                    break;
                }
                if again.swap(false, Ordering::SeqCst) {
                    poller.again();
                }
                if !poller.round(bridge.as_ref(), cfg.room_id.as_deref().unwrap_or_default(), unix_now(), &out) {
                    break;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        };
        match std::thread::Builder::new().name("hashheater-hue".into()).spawn(poll) {
            Ok(thread) => {
                *self.running.lock().unwrap_or_else(PoisonError::into_inner) = Some(Running { stop, thread });
                true
            }
            Err(e) => {
                tracing::warn!("Hue polling not started: {e}");
                false
            }
        }
    }

    /// Stop polling and forget what it found.
    pub fn stop(&self) {
        let running = self.running.lock().unwrap_or_else(PoisonError::into_inner).take();
        let mut polled = self.polled.lock().unwrap_or_else(PoisonError::into_inner);
        // Under the lock the thread publishes with: nothing it read comes after.
        if let Some(r) = running {
            r.stop.store(true, Ordering::SeqCst);
        }
        *polled = Polled::default();
    }

    /// As if the thread had just read `seen` at `at`.
    #[cfg(test)]
    pub(crate) fn publish(&self, seen: Seen, at: f64) {
        self.polled.lock().unwrap().seen = Some((seen, at));
    }

    /// Ask again at once (another room was chosen).
    pub fn again(&self) {
        self.again.store(true, Ordering::SeqCst);
    }
}

/// The Hue thermometer as a device of the room's, so it can be chosen as
/// the room sensor and calibrated like the others. It borrows the Board
/// kind, which has no guard limit and no power: it never stops a load and
/// adds nothing to this computer's heat.
pub fn thermometer(seen: &Seen) -> Option<DeviceSample> {
    let (id, temp_c) = (seen.sensor_id.as_ref()?, seen.temperature_c?);
    let mut d = DeviceSample::new(format!("{}{id}", hue::DEVICE_PREFIX), DeviceKind::Board, "Hue sensor");
    d.temp_c = Some(hashheater_core::sensors::Reading::measured(temp_c));

    Some(d)
}

/// What the lamps lit tell the room model: their heat, and that somebody
/// is probably in.
pub fn hints(seen: &Seen, cfg: &HueConfig) -> Hints {
    Hints { lights_w: seen.heat_w(cfg.lamp_w), somebody: seen.somebody_hint() }
}

pub(crate) fn unix_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use hashheater_core::smart::hue::{Light, Room, Sensor};
    use std::sync::atomic::AtomicU32;

    /// A bridge that answers from a script and counts what it was asked.
    #[derive(Clone, Default)]
    pub(crate) struct StandIn {
        pub maps: Arc<AtomicU32>,
        pub reads: Arc<AtomicU32>,
        /// What the next reads answer instead of the room (once each).
        pub fail: Arc<Mutex<Vec<ReadError>>>,
    }

    pub(crate) const ROOM: &str = "room-made-up-1";

    impl Reads for StandIn {
        fn read_map(&self) -> Result<RoomMap, ReadError> {
            self.maps.fetch_add(1, Ordering::SeqCst);
            let room = |id: &str, name: &str, devices: &[&str]| Room {
                id: id.into(),
                name: name.into(),
                devices: devices.iter().map(|d| d.to_string()).collect(),
            };
            Ok(RoomMap {
                rooms: vec![room(ROOM, "Office", &["dev-lamp", "dev-sensor"]), room("room-2", "Kitchen", &[])],
            })
        }

        fn read_now(&self) -> Result<Reading, ReadError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            if let Some(e) = self.fail.lock().unwrap().pop() {
                return Err(e);
            }
            Ok(Reading {
                lights: vec![Light { owner: "dev-lamp".into(), on: true, brightness: 50.0 }],
                sensors: vec![Sensor {
                    id: "temp-made-up-1".into(),
                    owner: "dev-sensor".into(),
                    enabled: true,
                    valid: true,
                    celsius: Some(21.5),
                    changed_unix: None,
                }],
            })
        }
    }

    fn published() -> Published {
        Published { polled: Default::default(), stop: Default::default() }
    }

    fn polled(out: &Published) -> Polled {
        out.polled.lock().unwrap().clone()
    }

    #[test]
    fn lamps_every_half_minute_rooms_every_five() {
        let (bridge, out, mut poller) = (StandIn::default(), published(), Poller::default());

        for t in 0..600 {
            assert!(poller.round(&bridge, ROOM, 1_000_000.0 + t as f64, &out));
        }

        assert_eq!((bridge.reads.load(Ordering::SeqCst), bridge.maps.load(Ordering::SeqCst)), (20, 2));
        let p = polled(&out);
        let (seen, at) = p.seen.clone().unwrap();
        assert_eq!((seen.lit.len(), seen.temperature_c, at), (1, Some(21.5), 1_000_570.0));
        assert_eq!(p.rooms.iter().map(|(_, name)| name.as_str()).collect::<Vec<_>>(), ["Office", "Kitchen"]);
    }

    #[test]
    fn a_busy_bridge_keeps_the_last_reading_which_still_gets_older() {
        let (bridge, out, mut poller) = (StandIn::default(), published(), Poller::default());
        poller.round(&bridge, ROOM, 1000.0, &out);
        bridge.fail.lock().unwrap().extend(std::iter::repeat_n(ReadError::SkipRound, 4));

        for t in 1001..=1121 {
            poller.round(&bridge, ROOM, t as f64, &out);
        }

        let p = polled(&out);
        assert_eq!((p.seen.as_ref().map(|(_, at)| *at), p.error.clone()), (Some(1000.0), None));
        assert!(p.fresh(1120.0).is_some());
        assert!(p.fresh(1121.0).is_none(), "older than two minutes: gone, not frozen");
    }

    #[test]
    fn a_changed_bridge_stops_polling_until_paired_again() {
        let (bridge, out, mut poller) = (StandIn::default(), published(), Poller::default());
        poller.round(&bridge, ROOM, 1000.0, &out);
        bridge.fail.lock().unwrap().push(ReadError::BridgeChanged);

        assert!(!poller.round(&bridge, ROOM, 1030.0, &out));

        let p = polled(&out);
        assert_eq!((p.error.as_deref(), p.halted), (Some("the bridge changed, pair again"), true));
    }

    #[test]
    fn a_refused_key_stops_polling_until_paired_again() {
        let (bridge, out, mut poller) = (StandIn::default(), published(), Poller::default());
        bridge.fail.lock().unwrap().push(ReadError::KeyRejected);

        assert!(!poller.round(&bridge, ROOM, 1000.0, &out), "not asked every 30 s for ever");

        let p = polled(&out);
        assert!(p.error.as_deref().is_some_and(|e| e.ends_with("pair again")), "{:?}", p.error);
        assert!(p.halted);
    }

    #[test]
    fn another_failure_is_told_and_polling_goes_on() {
        let (bridge, out, mut poller) = (StandIn::default(), published(), Poller::default());
        bridge.fail.lock().unwrap().push(ReadError::Other("made-up hiccup".into()));

        assert!(poller.round(&bridge, ROOM, 1000.0, &out));
        assert!(polled(&out).error.unwrap().contains("made-up hiccup"));
        poller.round(&bridge, ROOM, 1030.0, &out);

        assert_eq!(polled(&out).error, None, "a good round clears it");
    }

    #[test]
    fn a_refused_key_ends_the_thread_and_says_so() {
        let (asked, bridge, settings) = (Arc::new(AtomicU32::new(0)), StandIn::default(), Settings::default());
        settings.set(paired).unwrap();
        bridge.fail.lock().unwrap().push(ReadError::KeyRejected);
        let link = counting(&asked, &bridge);

        assert!(link.start(&settings));

        assert!(until(|| !link.is_running()), "polling stops");
        assert!(link.polled().error.unwrap().ends_with("pair again"));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(bridge.reads.load(Ordering::SeqCst), 1, "asked once, not again");
    }

    fn counting(asked: &Arc<AtomicU32>, bridge: &StandIn) -> HueLink {
        let (asked, bridge) = (asked.clone(), bridge.clone());
        HueLink::with_connect(Arc::new(move |_: &HueConfig| {
            asked.fetch_add(1, Ordering::SeqCst);
            Some(Box::new(bridge.clone()) as Box<dyn Reads + Send>)
        }))
    }

    pub(crate) fn paired(c: &mut hashheater_core::config::Config) {
        c.smart.hue = HueConfig {
            enabled: true,
            address: Some("192.168.50.20".into()),
            bridge_id: "001788fffe00aa01".into(),
            key: Some("made-up-application-key-0001".into()),
            room_id: Some(ROOM.into()),
            ..Default::default()
        };
        c.smart.hue.set_pin([7; 32]);
    }

    /// A link to a stand-in bridge, that pairs as `pair` says: nothing
    /// leaves this machine.
    pub(crate) fn stand_in_link(
        bridge: &StandIn,
        pair: impl Fn(Ipv4Addr) -> Result<Paired, PairError> + Send + Sync + 'static,
    ) -> HueLink {
        let bridge = bridge.clone();
        HueLink::with_connect(Arc::new(move |_: &HueConfig| Some(Box::new(bridge.clone()) as Box<dyn Reads + Send>)))
            .with_pair(Arc::new(move |address, _: &str| pair(address)))
    }

    #[test]
    fn only_bridges_at_private_ipv4_addresses_are_found() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let at = |list: &[&str]| found(list.iter().map(|s| ip(s)), Some("001788fffe00aa01")).map(|f| f.address);

        assert_eq!(at(&["fe80::1", "192.168.50.20"]), Some("192.168.50.20".parse().unwrap()));
        assert_eq!(at(&["8.8.8.8"]), None, "a public address");
        assert_eq!(at(&["127.0.0.1", "::1"]), None);
        assert_eq!(at(&[]), None);
    }

    pub(crate) fn until(what: impl Fn() -> bool) -> bool {
        let patience = std::time::Instant::now() + Duration::from_secs(5);
        while !what() && std::time::Instant::now() < patience {
            std::thread::sleep(Duration::from_millis(10));
        }
        what()
    }

    #[test]
    fn nothing_is_asked_until_a_bridge_is_paired_and_hue_is_on() {
        let (asked, bridge, settings) = (Arc::new(AtomicU32::new(0)), StandIn::default(), Settings::default());
        let link = counting(&asked, &bridge);

        assert!(!link.start(&settings), "not paired");
        settings.set(paired).unwrap();
        settings.set(|c| c.smart.hue.enabled = false).unwrap();
        assert!(!link.start(&settings), "paired, but off");
        assert_eq!(asked.load(Ordering::SeqCst), 0);
        assert!(!link.is_running());

        settings.set(|c| c.smart.hue.enabled = true).unwrap();
        assert!(link.start(&settings));

        assert!(until(|| bridge.reads.load(Ordering::SeqCst) == 1), "asked right away");
        assert_eq!(bridge.maps.load(Ordering::SeqCst), 1, "the rooms too, right after pairing");
        assert!(link.is_running() && link.fresh(unix_now()).is_some());
    }

    #[test]
    fn stopping_ends_the_thread_and_forgets_the_reading() {
        let (asked, bridge, settings) = (Arc::new(AtomicU32::new(0)), StandIn::default(), Settings::default());
        settings.set(paired).unwrap();
        let link = counting(&asked, &bridge);
        assert!(link.start(&settings));
        assert!(until(|| link.fresh(unix_now()).is_some()));

        link.stop();

        assert!(until(|| !link.is_running()), "the thread ends");
        assert!(link.fresh(unix_now()).is_none() && link.polled().rooms.is_empty());
    }

    #[test]
    fn a_changed_bridge_ends_the_thread_and_says_so() {
        let (asked, bridge, settings) = (Arc::new(AtomicU32::new(0)), StandIn::default(), Settings::default());
        settings.set(paired).unwrap();
        bridge.fail.lock().unwrap().push(ReadError::BridgeChanged);
        let link = counting(&asked, &bridge);

        assert!(link.start(&settings));

        assert!(until(|| !link.is_running()), "polling stops");
        assert_eq!(link.polled().error.as_deref(), Some("the bridge changed, pair again"));
    }
}
