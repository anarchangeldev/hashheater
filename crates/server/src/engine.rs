//! The engine: polls sensors every second, keeps the room estimate moving,
//! records history and publishes snapshots.
//!
//! Runs on its own OS thread — sensor libraries are blocking.

use hashheater_core::config::{Config, RoomActivity};
use hashheater_core::sensors::SensorHub;
use hashheater_core::snapshot::{RoomPeer, Snapshot};
use hashheater_core::storage::{Level, Store};
use hashheater_core::workload::folding::{FoldingAtHome, FoldingHandle};
use hashheater_core::workload::miner::{MiningContext, MiningHandle, MiningWorkload};
use hashheater_core::workload::{Mode, SharedWorkload, WorkloadManager};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

pub type SharedConfig = Arc<RwLock<Config>>;
pub type LatestSnapshot = watch::Receiver<Option<Arc<Snapshot>>>;

/// "It's actually 21.3 °C in here": a one-off correction of the room
/// estimate. The engine takes it on its next tick.
#[derive(Clone, Default)]
pub struct RoomObservation(Arc<Mutex<Option<f64>>>);

/// What's going on in the room (airing, space heater), shared with the API.
#[derive(Clone, Default)]
pub struct ActivityHandle(Arc<Mutex<RoomActivity>>);

impl ActivityHandle {
    pub fn get(&self) -> RoomActivity {
        self.0.lock().map(|a| *a).unwrap_or_default()
    }
    pub fn update(&self, f: impl FnOnce(&mut RoomActivity)) -> RoomActivity {
        match self.0.lock() {
            Ok(mut a) => {
                f(&mut a);
                *a
            }
            Err(_) => RoomActivity::default(),
        }
    }
}

impl RoomObservation {
    pub fn set(&self, temp_c: f64) {
        if let Ok(mut o) = self.0.lock() {
            *o = Some(temp_c);
        }
    }
    fn take(&self) -> Option<f64> {
        self.0.lock().ok()?.take()
    }
}

const TICK: Duration = Duration::from_secs(1);
const RECORD_EVERY: Duration = Duration::from_secs(5);
const DOWNSAMPLE_EVERY: Duration = Duration::from_secs(3600);

/// Mining settings and electricity price as they are now (changes apply
/// without a restart).
fn mining_context(c: &SharedConfig) -> MiningContext {
    c.read()
        .map(|c| MiningContext {
            mining: c.workload.mining.clone(),
            price_per_kwh: c.electricity.price_per_kwh,
            currency: c.electricity.currency.clone(),
        })
        .unwrap_or_default()
}

fn unix_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub struct Engine {
    hub: SensorHub,
    demo: bool,
    config: SharedConfig,
    store: Option<Store>,
    tx: watch::Sender<Option<Arc<Snapshot>>>,
    observation: RoomObservation,
    activity: ActivityHandle,
    config_path: Option<std::path::PathBuf>,
    workload: SharedWorkload,
    mining: MiningHandle,
    science: Option<FoldingHandle>,
    /// The fleet's other machines right now (empty while the fleet is off).
    members: Option<MembersFn>,
}

/// Reads the fleet's current members.
pub type MembersFn = Box<dyn Fn() -> Vec<crate::fleet::Member> + Send>;

/// The most heat one other machine may claim, W (its figure comes over the
/// network, so it is capped).
const MAX_PEER_HEAT_W: f64 = 5000.0;

/// Other machines in the same room: online, the same room name (case and
/// spaces aside), not away, both real or both simulated. Nobody counts
/// while this machine is away or its room has no name.
pub fn room_peers(
    members: &[crate::fleet::Member],
    room: &hashheater_core::config::RoomConfig,
    demo: bool,
) -> Vec<RoomPeer> {
    let name = room.name.trim();
    if room.away || name.is_empty() {
        return Vec::new();
    }
    members
        .iter()
        .filter(|m| m.online)
        .filter_map(|m| {
            let s = m.snapshot.as_ref()?;
            let r = s.get("room")?;
            if r.get("away").and_then(|v| v.as_bool()) == Some(true) {
                return None;
            }
            if !r.get("name")?.as_str()?.trim().eq_ignore_ascii_case(name) {
                return None;
            }
            if s.get("demo").and_then(|v| v.as_bool()).unwrap_or(false) != demo {
                return None;
            }
            let w = s.get("heat")?.get("heat_w")?.get("value")?.as_f64()?;
            (w.is_finite() && w >= 0.0).then(|| RoomPeer { name: m.name.clone(), heat_w: w.min(MAX_PEER_HEAT_W) })
        })
        .collect()
}

impl Engine {
    pub fn new(hub: SensorHub, demo: bool, config: SharedConfig, store: Option<Store>) -> (Self, LatestSnapshot) {
        let (tx, rx) = watch::channel(None);
        let mut workload_cfg = config.read().map(|c| c.workload.clone()).unwrap_or_default();
        // Restarted by an update: carry on with what ran before (guard still checks first).
        if !demo && hashheater_core::config::take_update_restart() {
            workload_cfg.on_start = hashheater_core::workload::OnStart::Resume;
        }
        let mining_cfg = config.clone();
        let miner = MiningWorkload::new(Box::new(move || mining_context(&mining_cfg)));
        let mining = miner.handle();
        let mut manager = WorkloadManager::for_hub(&hub, &workload_cfg).with_workload(Mode::Mining, Box::new(miner));
        let mut science = None;
        if hub.sim_load().is_none() {
            let fah = FoldingAtHome::new();
            science = Some(fah.handle());
            manager = manager.with_workload(Mode::Science, Box::new(fah));
        }
        let workload = manager.shared();
        (
            Self {
                hub,
                demo,
                config,
                store,
                tx,
                observation: RoomObservation::default(),
                activity: ActivityHandle::default(),
                config_path: None,
                workload,
                mining,
                science,
                members: None,
            },
            rx,
        )
    }

    /// Where to save learned values (room sensor calibration).
    /// Where to read the fleet's members, so machines in the same room count
    /// each other's heat.
    pub fn with_members(mut self, members: MembersFn) -> Self {
        self.members = Some(members);
        self
    }

    pub fn with_config_path(mut self, path: Option<std::path::PathBuf>) -> Self {
        self.config_path = path;
        self
    }

    /// Handle for airing / space heater on and off.
    pub fn activity(&self) -> ActivityHandle {
        self.activity.clone()
    }

    /// The workload manager (heat load, guard). The engine ticks it; the
    /// API changes its mode.
    pub fn workload(&self) -> SharedWorkload {
        self.workload.clone()
    }

    /// Mining profitability and switching state, for the API.
    pub fn mining(&self) -> MiningHandle {
        self.mining.clone()
    }

    /// Folding@home client details, for the API.
    pub fn science(&self) -> Option<FoldingHandle> {
        self.science.clone()
    }

    /// Handle for sending room temperature corrections to this engine.
    pub fn observation(&self) -> RoomObservation {
        self.observation.clone()
    }

    /// Start the engine thread. It stops when every receiver is dropped.
    pub fn spawn(self) -> std::thread::JoinHandle<()> {
        std::thread::Builder::new().name("hashheater-engine".into()).spawn(move || self.run()).expect("spawn engine")
    }

    fn run(mut self) {
        let mut room_c = self.resume_room_estimate();
        let mut last_activity = self.activity.get();
        let mut last_tick = Instant::now();
        let mut last_record = Instant::now() - RECORD_EVERY;
        let mut last_downsample = Instant::now() - DOWNSAMPLE_EVERY;
        // First CPU reading needs a baseline.
        self.hub.poll();

        loop {
            std::thread::sleep(TICK);
            if self.tx.is_closed() {
                if let Ok(mut w) = self.workload.lock() {
                    w.shutdown(unix_now());
                }
                self.log_workload_events();
                return;
            }
            let now = Instant::now();
            let dt = (now - last_tick).as_secs_f64();
            last_tick = now;

            let devices = self.hub.poll();
            let providers = self.hub.statuses();
            let config = self.config.read().map(|c| c.clone()).unwrap_or_default();

            // No room thermometer yet: advance the model's own estimate.
            let activity = self.activity.get();
            let mut thermal = config.room.thermal(activity);
            let peers = match &self.members {
                Some(f) => room_peers(&f(), &config.room, self.demo),
                None => Vec::new(),
            };
            thermal.add("fleet", peers.iter().map(|p| p.heat_w).sum());
            let pc_heat = hashheater_core::heat::summarize(&devices, &config.heat).heat_w;
            let heat_w = pc_heat.value + thermal.extra_heat_w;
            let base = thermal.base_c;
            let current = room_c.unwrap_or(base);
            let ts = unix_now();
            let next = match self.observation.take() {
                Some(observed) => {
                    // Keep the error: calibration will learn from these later.
                    self.log_observation(ts as i64, current, observed);
                    self.calibrate_room_sensor(&devices, observed);
                    observed
                }
                None => thermal.model.temperature_after(current, base, heat_w, dt),
            };
            room_c = Some(next);

            if activity != last_activity {
                self.log_activity(ts as i64, last_activity, activity, next);
                last_activity = activity;
            }
            let workload = match self.workload.lock() {
                Ok(mut w) => {
                    w.tick(&devices, Some(pc_heat), &config.workload, now, ts);
                    Some(w.status())
                }
                Err(_) => None,
            };
            self.log_workload_events();
            let mut snap = Snapshot::build(ts, self.demo, devices, providers, &config, next, activity, &peers);
            if let Some(w) = workload {
                snap.workload = w;
            }

            if now - last_record >= RECORD_EVERY {
                last_record = now;
                self.record(ts as i64, &snap);
            }
            if now - last_downsample >= DOWNSAMPLE_EVERY {
                last_downsample = now;
                if let Some(store) = self.store.as_mut() {
                    if let Err(e) = store.downsample(ts as i64) {
                        tracing::warn!("downsample failed: {e}");
                    }
                }
            }

            let _ = self.tx.send(Some(Arc::new(snap)));
        }
    }

    /// Continue from the last stored room estimate instead of starting over.
    /// While the app was closed the PC was (as far as we know) not heating,
    /// so the room cooled towards its base temperature in the meantime.
    fn resume_room_estimate(&self) -> Option<f64> {
        let store = self.store.as_ref()?;
        let last = store.latest("room_c").ok()??;
        let gap = (unix_now() - last.ts as f64).max(0.0);
        if gap > 7.0 * 86_400.0 {
            return None; // too old to mean anything
        }
        let config = self.config.read().ok()?.clone();
        let th = config.room.thermal(RoomActivity::default());
        Some(th.model.temperature_after(last.value, th.base_c, 0.0, gap))
    }

    /// A correction also teaches the room sensor (if one is chosen) its offset.
    fn calibrate_room_sensor(&mut self, devices: &[hashheater_core::sensors::DeviceSample], observed: f64) {
        let Ok(mut cfg) = self.config.write() else { return };
        let Some(id) = cfg.room_sensor.sensor_id.clone() else { return };
        let Some((_, sensor_c)) = hashheater_core::snapshot::find_temperature(devices, &id) else { return };
        cfg.room_sensor.calibrate(sensor_c, observed);
        if let Some(p) = &self.config_path {
            if let Err(e) = cfg.save(p) {
                tracing::warn!("saving room sensor calibration failed: {e}");
            }
        }
    }

    /// Airing / space heater changes go to the event log, so calibration can
    /// leave those periods out (or model them).
    fn log_activity(&mut self, ts: i64, before: RoomActivity, now: RoomActivity, room_c: f64) {
        let Some(store) = self.store.as_mut() else { return };
        let mut changes = Vec::new();
        if before.airing != now.airing {
            changes.push(if now.airing {
                ("room.airing.start", "Airing started")
            } else {
                ("room.airing.stop", "Airing stopped")
            });
        }
        if before.people != now.people {
            changes.push(("room.people", "People in the room changed"));
        }
        if before.cat != now.cat {
            changes.push(if now.cat {
                ("room.cat.on", "Cat counted (easter egg)")
            } else {
                ("room.cat.off", "Cat no longer counted")
            });
        }
        if before.space_heater != now.space_heater {
            changes.push(if now.space_heater {
                ("room.heater.on", "Space heater on")
            } else {
                ("room.heater.off", "Space heater off")
            });
        }
        // Local event log only; never served to other machines.
        let data = serde_json::json!({
            "room_c": room_c, "airing": now.airing, "space_heater": now.space_heater,
            "people": now.people, "cat": now.cat,
        });
        for (kind, msg) in changes {
            if let Err(e) = store.log_event(ts, Level::Info, kind, msg, Some(&data)) {
                tracing::warn!("logging activity failed: {e}");
            }
        }
    }

    /// Every workload start, stop, guard trip and mode change goes to the event log.
    fn log_workload_events(&mut self) {
        let events = match self.workload.lock() {
            Ok(mut w) => w.take_events(),
            Err(_) => return,
        };
        let ts = unix_now() as i64;
        for e in events {
            tracing::info!("{}: {}", e.kind, e.message);
            if let Some(store) = self.store.as_mut() {
                if let Err(err) = store.log_event(ts, e.level, e.kind, &e.message, Some(&e.data)) {
                    tracing::warn!("logging workload event failed: {err}");
                }
            }
        }
    }

    fn log_observation(&mut self, ts: i64, estimated: f64, observed: f64) {
        let Some(store) = self.store.as_mut() else { return };
        let data = serde_json::json!({ "estimated_c": estimated, "observed_c": observed });
        let msg = format!("Room set to {observed:.1} °C (model said {estimated:.1} °C)");
        if let Err(e) = store.log_event(ts, Level::Info, "room.observed", &msg, Some(&data)) {
            tracing::warn!("logging observation failed: {e}");
        }
    }

    fn record(&mut self, ts: i64, snap: &Snapshot) {
        let Some(store) = self.store.as_mut() else { return };
        let mut values: Vec<(String, f64)> =
            vec![("heat_w".into(), snap.heat.heat_w.value), ("room_c".into(), snap.room.current_c)];
        for d in &snap.devices {
            if let Some(p) = d.power_w {
                values.push((format!("{}/power_w", d.id), p.value));
            }
            if let Some(t) = d.temp_c {
                values.push((format!("{}/temp_c", d.id), t.value));
            }
            if let Some(l) = d.load_pct {
                values.push((format!("{}/load_pct", d.id), l));
            }
            if let Some(f) = d.fan_pct {
                values.push((format!("{}/fan_pct", d.id), f));
            }
            // Board and drive extras (temperatures and fans), not every voltage.
            for sv in d.sensors.iter().filter(|sv| matches!(sv.kind.as_str(), "temperature" | "fan")) {
                values.push((format!("{}/{}", d.id, sv.id), sv.value));
            }
        }
        // What the workload did: heat added, applied intensity and its own
        // figures (points per day, hashrate…), also for modes not running now.
        let w = &snap.workload;
        values.push(("workload/effective_pct".into(), w.effective_pct));
        if let Some(a) = w.added_w {
            values.push(("workload/added_w".into(), a.value));
        }
        for m in &w.modes {
            for st in &m.stats {
                values.push((format!("workload/{}/{}", m.mode.label(), st.id), st.value));
            }
        }
        values.push(("room/base_c".into(), snap.room.base_c));
        let refs: Vec<(&str, f64)> = values.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        if let Err(e) = store.record(ts, &refs) {
            tracing::warn!("recording metrics failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::Member;
    use hashheater_core::config::RoomConfig;

    fn member(name: &str, online: bool, snap: serde_json::Value) -> Member {
        Member {
            name: name.into(),
            address: String::new(),
            port: 0,
            version: None,
            online,
            last_seen: None,
            error: None,
            snapshot: Some(snap),
        }
    }
    fn snap(room: serde_json::Value, heat: f64, demo: bool) -> serde_json::Value {
        serde_json::json!({ "demo": demo, "room": room, "heat": { "heat_w": { "value": heat } } })
    }

    #[test]
    fn machines_in_the_same_room_count_each_other() {
        let room = RoomConfig { name: "Office".into(), ..Default::default() };
        let members = vec![
            member("mac", true, snap(serde_json::json!({ "name": " office " }), 30.0, false)),
            member("laptop", true, snap(serde_json::json!({ "name": "Office", "away": true }), 50.0, false)),
            member("other", true, snap(serde_json::json!({ "name": "Kitchen" }), 80.0, false)),
            member("off", false, snap(serde_json::json!({ "name": "Office" }), 90.0, false)),
            member("sim", true, snap(serde_json::json!({ "name": "Office" }), 70.0, true)),
            member("liar", true, snap(serde_json::json!({ "name": "Office" }), 1e9, false)),
        ];
        let p = room_peers(&members, &room, false);
        assert_eq!(
            p,
            vec![
                RoomPeer { name: "mac".into(), heat_w: 30.0 },
                RoomPeer { name: "liar".into(), heat_w: MAX_PEER_HEAT_W }
            ]
        );
        // Away or unnamed: nobody counts.
        assert!(room_peers(&members, &RoomConfig { away: true, ..room.clone() }, false).is_empty());
        assert!(room_peers(&members, &RoomConfig::default(), false).is_empty());
    }
}
