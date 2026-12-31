//! The engine: polls sensors every second, keeps the room estimate moving,
//! records history and publishes snapshots.
//!
//! Runs on its own OS thread — sensor libraries are blocking.

use hashheater_core::config::{Config, RoomActivity};
use hashheater_core::sensors::SensorHub;
use hashheater_core::settings::Settings;
use hashheater_core::snapshot::{RoomPeer, Snapshot};
use hashheater_core::storage::{Level, Store};
use hashheater_core::workload::folding::{FoldingAtHome, FoldingHandle};
use hashheater_core::workload::miner::{MiningContext, MiningHandle, MiningWorkload};
use hashheater_core::workload::{Mode, SharedWorkload, WorkloadManager};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

pub type LatestSnapshot = watch::Receiver<Option<Arc<Snapshot>>>;

/// "It's actually 21.3 °C in here": a one-off correction of the room
/// estimate. The engine takes it on its next tick.
#[derive(Clone, Default)]
pub struct RoomObservation(Arc<Mutex<Option<f64>>>);

/// What's going on in the room: airing, the space heater, who is in it.
/// The one place the switches are flipped, for the API, the terminal UI and
/// the fleet. Who is in the room is remembered across restarts; airing and
/// the heater are not.
#[derive(Clone, Default)]
pub struct ActivityHandle {
    live: Arc<Mutex<RoomActivity>>,
    settings: Settings,
}

impl ActivityHandle {
    pub fn new(settings: Settings) -> Self {
        let here = settings.read(|c| c.room.presence);
        let live = RoomActivity { people: here.people, cat: here.cat, ..Default::default() };

        Self { live: Arc::new(Mutex::new(live)), settings }
    }

    pub fn get(&self) -> RoomActivity {
        *self.live.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn update(&self, flip: impl FnOnce(&mut RoomActivity)) -> RoomActivity {
        let now = self.update_live(flip);
        // Read again inside the save: of two changes at once, the later one is the one written.
        remember(&self.settings, "who is in the room", |c| {
            let live = self.get();
            c.room.presence = hashheater_core::config::Presence { people: live.people, cat: live.cat };
        });

        now
    }

    /// Without remembering who is in the room: for a change that is being
    /// saved already (the settings can't be changed from inside a change).
    fn update_live(&self, flip: impl FnOnce(&mut RoomActivity)) -> RoomActivity {
        let mut live = self.live.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        flip(&mut live);

        *live
    }
}

/// Choose the heat mode and intensity, and remember them (the mode only
/// counts with "resume on start"). The one way in, for the API and the
/// terminal UI.
pub fn set_workload(
    workload: &SharedWorkload,
    settings: &Settings,
    mode: Option<Mode>,
    intensity_pct: Option<f64>,
) -> Result<hashheater_core::workload::WorkloadStatus, String> {
    // Saved while still held, so two choices at once are written in the order they were made.
    let mut w = workload.lock().map_err(|_| "the heat load is not available".to_string())?;
    w.set(mode, intensity_pct, unix_now())?;
    let status = w.status();
    remember(settings, "the heat load's intensity and mode", |c| {
        c.workload.intensity_pct = status.intensity_pct;
        c.workload.last_mode = status.mode;
    });

    Ok(status)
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
fn mining_context(c: &Config) -> MiningContext {
    MiningContext {
        mining: c.workload.mining.clone(),
        price_per_kwh: c.electricity.price_per_kwh,
        currency: c.electricity.currency.clone(),
    }
}

/// Keep something for the next start. What it records is in effect
/// already, so a failure is only logged.
pub(crate) fn remember(settings: &Settings, what: &str, edit: impl FnOnce(&mut Config)) {
    if let Err(e) = settings.set(edit) {
        tracing::warn!("{what} not remembered: {e}");
    }
}

fn unix_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub struct Engine {
    hub: SensorHub,
    demo: bool,
    settings: Settings,
    store: Option<Store>,
    tx: watch::Sender<Option<Arc<Snapshot>>>,
    observation: RoomObservation,
    activity: ActivityHandle,
    workload: SharedWorkload,
    mining: MiningHandle,
    science: Option<FoldingHandle>,
    /// The fleet's other machines right now (empty while the fleet is off).
    members: Option<MembersFn>,
    /// The last 📍 correction, shared with the room's other machines.
    correction: Option<Correction>,
    last_remote: Option<Instant>,
    /// The work session running now (mining, folding, heat), saved now and then.
    session: Option<hashheater_core::storage::WorkSession>,
    session_saved: Option<Instant>,
    /// Outdoor temperature from the weather, when turned on.
    weather: hashheater_core::weather::WeatherHandle,
    /// The shared room, when this machine is in a fleet with a password.
    sync: Option<std::sync::Arc<crate::room_sync::RoomSync>>,
    /// The fleet's heat in this room and when the last beat was, from the sync.
    sync_others_w: f64,
    sync_beat: Option<Instant>,
    last_heat_w: f64,
    /// Recompute learning from the shared history at the first sync step.
    sync_learning_pending: bool,
    /// How much the base temperature could explain the next correction's
    /// error (see `LearnedOffset`); kept here, saved with each correction.
    learn_weight: Option<f64>,
    /// Airing or the space heater since the last correction: don't learn from it.
    disturbed: bool,
    /// Hours HashHeater was off or asleep since the last correction (the
    /// estimate is a guess until the next one).
    uncertain_after_h: Option<f64>,
    /// Unix seconds of the last correction (from the event log at start).
    last_correction_ts: Option<f64>,
}

/// A stopped session that starts again within this long (an update, a
/// guard pause) continues instead of starting a new one.
const SESSION_RESUME_S: i64 = 5 * 60;
const SESSION_SAVE_EVERY: Duration = Duration::from_secs(30);

/// Reads the fleet's current members.
pub type MembersFn = Box<dyn Fn() -> Vec<crate::fleet::Member> + Send>;

/// The most heat one other machine may claim, W (its figure comes over the
/// network, so it is capped).
const MAX_PEER_HEAT_W: f64 = 5000.0;

/// The shared-history kinds for switches flipped here.
fn activity_kinds(before: RoomActivity, now: RoomActivity) -> Vec<&'static str> {
    let mut v = Vec::new();
    if before.airing != now.airing {
        v.push(if now.airing { "room.airing.start" } else { "room.airing.stop" });
    }
    if before.space_heater != now.space_heater {
        v.push(if now.space_heater { "room.heater.on" } else { "room.heater.off" });
    }
    v
}

/// Room names match ignoring case (any language) and surrounding spaces.
pub fn same_room_name(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    !a.is_empty() && a.to_lowercase() == b.to_lowercase()
}

/// Snapshots of the other machines in the same room: online, the same room
/// name, not away, both real or both simulated. Nobody while this machine
/// is away or its room has no name.
fn same_room<'a>(
    members: &'a [crate::fleet::Member],
    room: &hashheater_core::config::RoomConfig,
    demo: bool,
) -> Vec<(&'a crate::fleet::Member, &'a serde_json::Value)> {
    if room.away || room.name.trim().is_empty() {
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
            if !same_room_name(r.get("name")?.as_str()?, &room.name) {
                return None;
            }
            if s.get("demo").and_then(|v| v.as_bool()).unwrap_or(false) != demo {
                return None;
            }
            Some((m, s))
        })
        .collect()
}

/// Heat of the other machines in the same room (see [`same_room`]).
pub fn room_peers(
    members: &[crate::fleet::Member],
    room: &hashheater_core::config::RoomConfig,
    demo: bool,
) -> Vec<RoomPeer> {
    same_room(members, room, demo)
        .into_iter()
        .filter_map(|(m, s)| {
            let w = s.get("heat")?.get("heat_w")?.get("value")?.as_f64()?;
            (w.is_finite() && w >= 0.0).then(|| RoomPeer { name: m.name.clone(), heat_w: w.min(MAX_PEER_HEAT_W) })
        })
        .collect()
}

/// Corrections older than this are not taken over (a machine that comes
/// online later must not learn today's sensor against an old temperature).
const CORRECTION_MAX_AGE: Duration = Duration::from_secs(20 * 60);
/// At most one correction from another machine per this long.
const REMOTE_CORRECTION_EVERY: Duration = Duration::from_secs(60);

/// A correction, here or taken over from another machine in the room.
#[derive(Debug, Clone)]
struct Correction {
    id: String,
    origin: Option<String>,
    temp_c: f64,
    at: Instant,
}

/// A correction another machine in the same room publishes: valid, recent,
/// newer than `since` and not the one we already have. The newest wins.
fn remote_correction(
    members: &[crate::fleet::Member],
    room: &hashheater_core::config::RoomConfig,
    demo: bool,
    now: Instant,
    since: Instant,
    have: Option<&Correction>,
) -> Option<Correction> {
    same_room(members, room, demo)
        .into_iter()
        .filter_map(|(m, s)| {
            let c = s.get("room")?.get("correction")?;
            let id = c.get("id")?.as_str()?;
            let temp = c.get("temp_c")?.as_f64()?;
            let age = c.get("age_s")?.as_f64()?;
            if id.is_empty() || id.len() > 64 || !temp.is_finite() || !(-30.0..=50.0).contains(&temp) {
                return None;
            }
            if !age.is_finite() || age < 0.0 || age > CORRECTION_MAX_AGE.as_secs_f64() {
                return None;
            }
            let at = now.checked_sub(Duration::from_secs_f64(age))?;
            if at < since || have.is_some_and(|h| h.id == id || at <= h.at + Duration::from_secs(1)) {
                return None;
            }
            let origin = c.get("origin").and_then(|o| o.as_str()).filter(|o| o.len() <= 100).unwrap_or(&m.name);
            Some(Correction { id: id.to_string(), origin: Some(origin.to_string()), temp_c: temp, at })
        })
        .max_by_key(|c| c.at)
}

fn new_correction_id() -> String {
    format!("{:016x}", rand::random::<u64>())
}

impl Engine {
    pub fn new(hub: SensorHub, demo: bool, settings: Settings, store: Option<Store>) -> (Self, LatestSnapshot) {
        let (tx, rx) = watch::channel(None);
        let mut workload_cfg = settings.read(|c| c.workload.clone());
        // Restarted by an update: carry on with what ran before (guard still checks first).
        if !demo && hashheater_core::config::take_update_restart() {
            workload_cfg.on_start = hashheater_core::workload::OnStart::Resume;
        }
        let mining_cfg = settings.clone();
        let miner = MiningWorkload::new(Box::new(move || mining_cfg.read(mining_context)));
        let mining = miner.handle();
        let mut manager = WorkloadManager::for_hub(&hub, &workload_cfg).with_workload(Mode::Mining, Box::new(miner));
        let mut science = None;
        if hub.sim_load().is_none() {
            let fah = FoldingAtHome::new();
            science = Some(fah.handle());
            manager = manager.with_workload(Mode::Science, Box::new(fah));
        }
        let workload = manager.shared();
        let weather = hashheater_core::weather::WeatherHandle::default();
        if !demo {
            let cfg = settings.clone();
            hashheater_core::weather::spawn_fetcher(move || cfg.read(|c| c.weather.clone()), weather.clone());
        }
        (
            Self {
                hub,
                demo,
                activity: ActivityHandle::new(settings.clone()),
                settings,
                store,
                tx,
                observation: RoomObservation::default(),
                workload,
                mining,
                science,
                members: None,
                correction: None,
                last_remote: None,
                session: None,
                session_saved: None,
                learn_weight: None,
                disturbed: false,
                uncertain_after_h: None,
                last_correction_ts: None,
                weather,
                sync: None,
                sync_others_w: 0.0,
                sync_beat: None,
                last_heat_w: 0.0,
                sync_learning_pending: true,
            },
            rx,
        )
    }

    /// Share the room with the fleet through the encrypted links.
    pub fn with_sync(mut self, sync: std::sync::Arc<crate::room_sync::RoomSync>) -> Self {
        self.sync = Some(sync);
        self
    }

    /// Where to read the fleet's members, so machines in the same room count
    /// each other's heat.
    pub fn with_members(mut self, members: MembersFn) -> Self {
        self.members = Some(members);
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

    /// What the weather fetcher knows.
    pub fn weather(&self) -> hashheater_core::weather::WeatherHandle {
        self.weather.clone()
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
        self.resume_learning(unix_now());
        let mut last_unix = unix_now();
        // Corrections made before this start are not taken over.
        let started = Instant::now();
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
                self.save_session(Instant::now());
                self.log_workload_events();
                return;
            }
            let now = Instant::now();
            // A tick is about a second; anything longer was sleep (counted
            // below from the wall clock, without this machine's heat).
            let dt = (now - last_tick).as_secs_f64().min(10.0);
            last_tick = now;

            let devices = self.hub.poll();
            let providers = self.hub.statuses();
            let mut config = self.settings.get();
            // Outdoors: the weather when it's on and fresh, else the setting.
            let outdoor = if config.weather.enabled {
                self.weather.lock().ok().and_then(|w| w.outdoor_c(unix_now()))
            } else {
                None
            };
            // (Put into the room after the sync step: the weather is this
            // machine's reading, not part of the shared description.)

            // No room thermometer yet: advance the model's own estimate.
            let mut activity = self.activity.get();
            // The shared room: send edits made here, take in the others'.
            let sync = self.sync.clone().filter(|s| s.active());
            let mut adopt_c = None;
            if let Some(sync) = &sync {
                let beat = self.sync_beat.is_none_or(|t| now - t >= Duration::from_secs(2));
                let (mut room, mut act) = (config.room.clone(), activity);
                let step = sync.step(&mut room, &mut act, room_c.unwrap_or(config.room.base_c), self.last_heat_w, beat);
                if step.applied {
                    // Only the groups that came in, onto the live room and
                    // switches: an edit made here meanwhile stays.
                    let before = activity;
                    remember(&self.settings, "the shared room", |live| {
                        activity = self.activity.update_live(|a| {
                            for (g, v) in &step.incoming {
                                let _ = hashheater_core::room::groups::apply(g, v, &mut live.room, a);
                            }
                        });
                        config.room = live.room.clone();
                    });
                    // Switches flipped elsewhere are logged there, not here.
                    if activity != before {
                        last_activity = activity;
                    }
                }
                if let Some(new) = sync.weather(&config.weather) {
                    remember(&self.settings, "the fleet's weather place", |c| {
                        // Unless it was edited here this very moment.
                        if c.weather == config.weather {
                            c.weather = new;
                        }
                    });
                }
                if step.new_room {
                    sync.bring_history(self.room_history());
                }
                if step.applied || step.room_entries || self.sync_learning_pending {
                    // How much the next correction may teach, from the room's
                    // shared history (corrections typed on any machine).
                    self.sync_learning_pending = false;
                    let events = sync.room_events();
                    let since = self.store.as_ref().and_then(|s| s.first_ts("room_c").ok().flatten()).map(|t| t as f64);
                    let model = config.room.thermal(activity).model;
                    let l = hashheater_core::room::learning::Learning::of(
                        events.iter().map(|(t, k)| (*t, k.as_str())),
                        since,
                        unix_now(),
                        &model,
                    );
                    self.learn_weight = Some(l.weight);
                    self.disturbed = l.disturbed;
                    self.last_correction_ts = l.last_correction;
                }
                if let Some(t) = step.tick {
                    self.sync_beat = Some(now);
                    self.sync_others_w = t.others_w;
                    adopt_c = t.adopt_c;
                }
            }
            if let Some(c) = outdoor {
                config.room.surroundings.outdoor_c = c;
            }
            let mut thermal = config.room.thermal(activity);
            let members = self.members.as_ref().map(|f| f()).unwrap_or_default();
            let peers = if sync.is_some() { Vec::new() } else { room_peers(&members, &config.room, self.demo) };
            if sync.is_some() {
                thermal.add("fleet", self.sync_others_w);
            } else {
                thermal.add("fleet", peers.iter().map(|p| p.heat_w).sum());
            }
            let pc_heat = hashheater_core::heat::summarize(&devices, &config.heat).heat_w;
            let heat_w = pc_heat.value + thermal.extra_heat_w;
            self.last_heat_w = pc_heat.value;
            let base = thermal.base_c;
            let mut current = room_c.unwrap_or(base);
            let ts = unix_now();
            // The machine slept (a Mac's monotonic clock stops then): the room
            // cooled meanwhile with no heat from here.
            let slept = (ts - last_unix) - dt;
            last_unix = ts;
            if slept > 30.0 {
                current = thermal.model.temperature_after(current, base, thermal.extra_heat_w, slept);
                if slept > 6.0 * 3600.0 {
                    self.uncertain_after_h = Some(self.uncertain_after_h.unwrap_or(0.0) + slept / 3600.0);
                }
            }
            // What corrections teach: time gives the base temperature its say.
            let mut learned = config.room.learned;
            learned.weight = self.learn_weight.unwrap_or(learned.weight);
            learned.advance(dt + slept.max(0.0), &thermal.model);
            self.learn_weight = Some(learned.weight);
            if activity.airing || activity.space_heater {
                self.disturbed = true;
            }
            let remote = if sync.is_some() || self.last_remote.is_some_and(|t| now - t < REMOTE_CORRECTION_EVERY) {
                None
            } else {
                remote_correction(&members, &config.room, self.demo, now, started, self.correction.as_ref())
            };
            let next = match self.observation.take() {
                Some(observed) => {
                    // Keep the error: calibration will learn from these later.
                    self.log_observation(ts as i64, current, observed, None);
                    self.learn_from_correction(learned, observed - current);
                    if let Some(sync) = &sync {
                        sync.corrected(current, observed);
                    }
                    self.calibrate_room_sensor(&devices, observed);
                    self.correction =
                        Some(Correction { id: new_correction_id(), origin: None, temp_c: observed, at: now });
                    observed
                }
                None => match remote {
                    // Another machine in this room was corrected: the room is the same.
                    Some(c) => {
                        let observed = c.temp_c;
                        self.log_observation(ts as i64, current, observed, c.origin.as_deref());
                        self.learn_from_correction(learned, observed - current);
                        self.calibrate_room_sensor(&devices, observed);
                        self.last_remote = Some(now);
                        self.correction = Some(c);
                        observed
                    }
                    None => match adopt_c {
                        // Another machine of this room leads: follow its
                        // temperature (nothing to learn from it here).
                        Some(c) if c.is_finite() => {
                            self.uncertain_after_h = None;
                            c
                        }
                        _ => thermal.model.temperature_after(current, base, heat_w, dt),
                    },
                },
            };
            room_c = Some(next);

            if activity != last_activity {
                self.log_activity(ts as i64, last_activity, activity, next);
                if let Some(sync) = &sync {
                    for kind in activity_kinds(last_activity, activity) {
                        sync.log(kind);
                    }
                }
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
            if let Some(w) = &workload {
                self.track_session(w, dt, ts as i64, now);
            }
            let mut snap = Snapshot::build(ts, self.demo, devices, providers, &config, next, activity, &peers);
            if let Some(w) = workload {
                snap.workload = w;
            }
            if outdoor.is_some() {
                snap.room.outdoor_source = "weather";
            }
            snap.room.uncertain_after_h = self.uncertain_after_h;
            // Ask quietly when a correction would teach something: the base
            // has had its say and none for 3 days, or after a long gap.
            let quiet_for = self.last_correction_ts.map(|t| ts - t).unwrap_or(f64::INFINITY);
            snap.room.ask_correction =
                self.uncertain_after_h.is_some() || (learned.weight > 0.8 && quiet_for > 3.0 * 86_400.0);
            snap.room.correction = self.correction.as_ref().filter(|c| now - c.at < CORRECTION_MAX_AGE).map(|c| {
                hashheater_core::snapshot::SharedCorrection {
                    id: c.id.clone(),
                    origin: c.origin.clone(),
                    temp_c: c.temp_c,
                    age_s: (now - c.at).as_secs_f64(),
                }
            });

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

    /// Add this tick to the running work session: time, extra energy and,
    /// for mining, the estimated earnings and electricity.
    fn track_session(&mut self, w: &hashheater_core::workload::WorkloadStatus, dt: f64, ts: i64, now: Instant) {
        use hashheater_core::workload::RunState;
        let running = w.state == RunState::Running && w.mode != Mode::Off;
        let (label, estimate, currency) = if w.mode == Mode::Mining {
            let m = self.mining.lock().ok();
            let p = m.as_ref().and_then(|m| {
                let id = m.running.clone().or_else(|| m.active.clone())?;
                m.profiles.iter().find(|p| p.id == id).cloned()
            });
            let cur = m.as_ref().map(|m| m.currency.clone());
            (p.as_ref().map(|p| p.name.clone()), p.map(|p| p.estimate), cur)
        } else {
            (None, None, None)
        };
        let label = label.or_else(|| w.workload.clone()).unwrap_or_else(|| w.mode.label().to_string());
        let mode = w.mode.label();
        // Finish the session when work stops or changes.
        if self.session.as_ref().is_some_and(|s| !running || s.mode != mode || s.label != label) {
            self.save_session(now);
            self.session = None;
        }
        if !running {
            return;
        }
        if self.session.is_none() {
            let resumed = self
                .store
                .as_ref()
                .and_then(|st| st.sessions(1).ok())
                .and_then(|mut v| v.pop())
                .filter(|s| s.mode == mode && s.label == label && s.last >= ts - SESSION_RESUME_S);
            self.session = Some(resumed.unwrap_or_else(|| hashheater_core::storage::WorkSession {
                id: None,
                mode: mode.to_string(),
                label: label.clone(),
                start: ts,
                last: ts,
                seconds: 0.0,
                energy_kwh: 0.0,
                revenue: None,
                cost: None,
                btc: None,
                currency: None,
            }));
        }
        let Some(s) = self.session.as_mut() else { return };
        let dt = dt.clamp(0.0, 10.0);
        s.last = ts;
        s.seconds += dt;
        if let Some(a) = w.added_w {
            s.energy_kwh += a.value.max(0.0) * dt / 3.6e6;
        }
        if let Some(e) = estimate {
            let day = dt / 86_400.0;
            let add = |acc: &mut Option<f64>, per_day: Option<f64>| {
                if let Some(v) = per_day.filter(|v| v.is_finite()) {
                    *acc = Some(acc.unwrap_or(0.0) + v * day);
                }
            };
            add(&mut s.revenue, e.revenue_day);
            add(&mut s.cost, e.power_cost_day);
            add(&mut s.btc, e.revenue_btc_day);
            if s.currency.is_none() {
                s.currency = currency;
            }
        }
        if self.session_saved.is_none_or(|t| now - t >= SESSION_SAVE_EVERY) || s.id.is_none() {
            self.save_session(now);
        }
    }

    fn save_session(&mut self, now: Instant) {
        let (Some(store), Some(s)) = (self.store.as_mut(), self.session.as_mut()) else { return };
        match store.save_session(s) {
            Ok(id) => s.id = Some(id),
            Err(e) => tracing::warn!("saving the work session failed: {e}"),
        }
        self.session_saved = Some(now);
    }

    /// Pick up learning where it was: the time since the last correction
    /// counts (a restart in between must not make the next one teach
    /// nothing), and airing or the space heater since then still counts as
    /// a disturbance. With no correction ever, count from the app's first
    /// start: a first correction right after installing mostly says how warm
    /// the room already was, not how the description is off.
    fn resume_learning(&mut self, now: f64) {
        let events = self.store.as_ref().and_then(|s| s.recent_events(5000).ok()).unwrap_or_default();
        let last = events.iter().position(|e| e.kind == "room.observed");
        self.last_correction_ts = last.map(|i| events[i].ts as f64);
        // Newest first: everything before the last correction is newer than it.
        let since = &events[..last.unwrap_or(events.len())];
        self.disturbed = since.iter().any(|e| e.kind == "room.airing.start" || e.kind == "room.heater.on");
        let cfg = self.settings.get();
        let mut l = cfg.room.learned;
        let model = cfg.room.thermal(RoomActivity::default()).model;
        match self.last_correction_ts {
            Some(t) => l.advance((now - t).max(0.0), &model),
            None => {
                l.weight = 0.0;
                let first = self.store.as_ref().and_then(|s| s.first_ts("room_c").ok().flatten());
                if let Some(t) = first {
                    l.advance((now - t as f64).max(0.0), &model);
                }
            }
        }
        self.learn_weight = Some(l.weight);
    }

    /// Corrections, airing and the heater from before this machine had a
    /// fleet, oldest first.
    fn room_history(&self) -> Vec<(i64, String, serde_json::Value)> {
        use hashheater_core::room::learning::{CORRECTED, HISTORY};
        let Some(store) = &self.store else { return Vec::new() };
        let from = unix_now() as i64 - hashheater_sync::LOG_KEEP_MS / 1000;
        let mut v: Vec<_> = HISTORY
            .iter()
            .flat_map(|kind| store.events_of(kind, from).unwrap_or_default())
            // The switches' data holds people and the cat: that stays here.
            .map(|e| (e.ts, e.data.filter(|_| e.kind == CORRECTED).unwrap_or_default(), e.kind))
            .map(|(ts, data, kind)| (ts, kind, data))
            .collect();
        v.sort_by_key(|e| e.0);
        v
    }

    /// Continue from the last stored room estimate instead of starting over.
    /// While the app was closed the PC was (as far as we know) not heating,
    /// so the room cooled towards its base temperature in the meantime.
    fn resume_room_estimate(&mut self) -> Option<f64> {
        let store = self.store.as_ref()?;
        let last = store.latest("room_c").ok()??;
        let gap = (unix_now() - last.ts as f64).max(0.0);
        if gap > 6.0 * 3600.0 {
            self.uncertain_after_h = Some(gap / 3600.0);
        }
        if gap > 7.0 * 86_400.0 {
            return None; // too old to mean anything
        }
        let th = self.settings.read(|c| c.room.thermal(RoomActivity::default()));
        Some(th.model.temperature_after(last.value, th.base_c, 0.0, gap))
    }

    /// A correction teaches the room how far off its description is.
    fn learn_from_correction(&mut self, mut learned: hashheater_core::config::LearnedOffset, error_c: f64) {
        self.uncertain_after_h = None;
        self.last_correction_ts = Some(unix_now());
        learned.learn(error_c, self.disturbed);
        self.disturbed = false;
        self.learn_weight = Some(learned.weight);
        remember(&self.settings, "what the room learned", |c| c.room.learned = learned);
    }

    /// A correction also teaches the room sensor (if one is chosen) its offset.
    fn calibrate_room_sensor(&mut self, devices: &[hashheater_core::sensors::DeviceSample], observed: f64) {
        remember(&self.settings, "room sensor calibration", |c| {
            let Some(id) = c.room_sensor.sensor_id.clone() else { return };
            let Some((_, sensor_c)) = hashheater_core::snapshot::find_temperature(devices, &id) else { return };
            c.room_sensor.calibrate(sensor_c, observed);
        });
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

    fn log_observation(&mut self, ts: i64, estimated: f64, observed: f64, from: Option<&str>) {
        let Some(store) = self.store.as_mut() else { return };
        let data = serde_json::json!({ "estimated_c": estimated, "observed_c": observed, "from": from });
        let msg = match from {
            Some(m) => format!("Room set to {observed:.1} °C, corrected on {m} (model said {estimated:.1} °C)"),
            None => format!("Room set to {observed:.1} °C (model said {estimated:.1} °C)"),
        };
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
            id: None,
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

    #[test]
    fn a_correction_on_one_machine_counts_for_the_room() {
        let room = RoomConfig { name: "Obývák".into(), ..Default::default() };
        let corr = |id: &str, t: f64, age: f64| serde_json::json!({ "name": "OBÝVÁK", "correction": { "id": id, "temp_c": t, "age_s": age } });
        let start = Instant::now();
        std::thread::sleep(Duration::from_millis(50));
        let now = start + Duration::from_secs(600);
        let members = vec![
            member("mac", true, snap(corr("a", 21.5, 120.0), 20.0, false)),
            member("laptop", true, snap(corr("b", 22.0, 30.0), 20.0, false)),
            member("bad", true, snap(corr("c", f64::NAN, 1.0), 20.0, false)),
            member("crazy", true, snap(corr("d", 90.0, 1.0), 20.0, false)),
        ];
        // The newest valid one wins, and it says where it came from.
        let c = remote_correction(&members, &room, false, now, start, None).unwrap();
        assert_eq!((c.id.as_str(), c.temp_c, c.origin.as_deref()), ("b", 22.0, Some("laptop")));
        // Already applied (or passed back to us): nothing new.
        let again = remote_correction(&members, &room, false, now, start, Some(&c));
        assert!(again.is_none(), "{again:?}");
        // Made before this machine started, or too old: ignored.
        assert!(remote_correction(&members, &room, false, now, now - Duration::from_secs(10), None).is_none());
        let old = vec![member("mac", true, snap(corr("e", 21.0, 3600.0), 20.0, false))];
        assert!(remote_correction(&old, &room, false, now + Duration::from_secs(7200), start, None).is_none());
    }

    #[test]
    fn learning_survives_a_restart() {
        use hashheater_core::storage::{Level, Store};
        let cfg = Settings::default();
        let now = 1_000_000.0;
        let engine = |store: Option<Store>| {
            Engine::new(hashheater_core::sensors::SensorHub::simulated(), true, cfg.clone(), store).0
        };
        // A correction 3 days ago, nothing since.
        let mut store = Store::open_in_memory().unwrap();
        store.log_event((now - 3.0 * 86400.0) as i64, Level::Info, "room.observed", "Room set", None).unwrap();
        let mut e = engine(Some(store));
        e.resume_learning(now);
        assert!(e.learn_weight.unwrap() > 0.99, "{:?}", e.learn_weight);
        assert!(!e.disturbed);
        // Airing after that correction still counts after a restart.
        let mut store = Store::open_in_memory().unwrap();
        store.log_event((now - 3.0 * 86400.0) as i64, Level::Info, "room.observed", "Room set", None).unwrap();
        store.log_event((now - 86400.0) as i64, Level::Info, "room.airing.start", "Airing started", None).unwrap();
        let mut e = engine(Some(store));
        e.resume_learning(now);
        assert!(e.disturbed);
        // Never corrected, fresh install: the first correction mostly sets
        // the temperature, it doesn't teach.
        let mut e = engine(None);
        e.resume_learning(now);
        assert_eq!(e.learn_weight, Some(0.0));
        // Never corrected, but running for days: it has had its say.
        let mut store = Store::open_in_memory().unwrap();
        store.record((now - 3.0 * 86400.0) as i64, &[("room_c", 20.0)]).unwrap();
        let mut e = engine(Some(store));
        e.resume_learning(now);
        assert!(e.learn_weight.unwrap() > 0.99);
    }

    #[test]
    fn the_history_for_the_fleet_has_no_people_or_cat() {
        let cfg = Settings::default();
        let store = Store::open_in_memory().unwrap();
        let mut e = Engine::new(hashheater_core::sensors::SensorHub::simulated(), true, cfg, Some(store)).0;
        let now = unix_now() as i64;
        let on = RoomActivity { airing: true, people: 2, cat: true, ..Default::default() };
        e.log_activity(now - 60, RoomActivity::default(), on, 20.0);
        e.log_observation(now - 30, 20.0, 21.0, None);
        let h = e.room_history();
        assert_eq!(h.iter().map(|x| x.1.as_str()).collect::<Vec<_>>(), ["room.airing.start", "room.observed"]);
        assert!(h[0].2.is_null());
        assert_eq!(h[1].2["observed_c"], 21.0);
    }
}
