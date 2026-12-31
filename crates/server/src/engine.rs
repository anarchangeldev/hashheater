//! The engine: polls sensors every second, keeps the room estimate moving,
//! records history and publishes snapshots.
//!
//! Runs on its own OS thread — sensor libraries are blocking.

use crate::room_sync::RoomSync;
use hashheater_core::config::{Config, LearnedOffset, RoomActivity, RoomConfig};
use hashheater_core::room::learning::{Learning, DESCRIBED};
use hashheater_core::sensors::SensorHub;
use hashheater_core::settings::Settings;
use hashheater_core::snapshot::{RoomPeer, Snapshot};
use hashheater_core::storage::{Level, Store};
use hashheater_core::workload::claim::Claim;
use hashheater_core::workload::folding::{FoldingAtHome, FoldingHandle};
use hashheater_core::workload::miner::{MiningContext, MiningHandle, MiningWorkload};
use hashheater_core::workload::{Mode, SharedWorkload, WorkloadManager};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

mod records;
mod room_peers;
mod sessions;

use room_peers::*;
pub use room_peers::{room_peers, same_room_name};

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
    /// The right to heat with this computer, for as long as the engine lives.
    _claim: Option<Claim>,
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
    /// The room as described when learning last started over; `None` until
    /// the first step.
    described: Option<RoomConfig>,
    /// Whether the weather was on, and the outdoor temperature it was
    /// calculated with.
    outdoor_used: Option<(bool, f64)>,
    /// When learning started over while this engine ran, unix seconds.
    restarted_ts: Option<f64>,
    /// The fleet room this machine is in, to notice a move.
    fleet_room: Option<String>,
}

/// This machine's part in a fleet's shared room, for one step.
struct InFleet {
    sync: Arc<RoomSync>,
    /// Another machine's temperature leads: follow it.
    adopt_c: Option<f64>,
}

/// What the loop carries from one step to the next.
struct Carried {
    /// The room estimate; `None` until the first step.
    room_c: Option<f64>,
    last_unix: f64,
    started: Instant,
    last_activity: RoomActivity,
    last_tick: Instant,
    /// `None` until done for the first time.
    last_record: Option<Instant>,
    last_downsample: Option<Instant>,
}

/// Reads the fleet's current members.
pub type MembersFn = Box<dyn Fn() -> Vec<crate::fleet::Member> + Send>;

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

fn new_correction_id() -> String {
    format!("{:016x}", rand::random::<u64>())
}

impl Engine {
    pub fn new(hub: SensorHub, demo: bool, settings: Settings, store: Option<Store>) -> (Self, LatestSnapshot) {
        let (tx, rx) = watch::channel(None);
        let mut workload_cfg = settings.read(|c| c.workload.clone());
        let simulated = hub.sim_load().is_some();
        let claim = if simulated { None } else { Claim::take() };
        let heats = simulated || claim.is_some();
        // Restarted by an update: carry on with what ran before (guard still checks first).
        if !demo && heats && hashheater_core::config::take_update_restart() {
            workload_cfg.on_start = hashheater_core::workload::OnStart::Resume;
        }
        let mining_cfg = settings.clone();
        let miner = MiningWorkload::new(Box::new(move || mining_cfg.read(mining_context)));
        let mining = miner.handle();
        let mut science = None;
        let manager = if heats {
            let mut manager =
                WorkloadManager::for_hub(&hub, &workload_cfg).with_workload(Mode::Mining, Box::new(miner));
            if !simulated {
                let fah = FoldingAtHome::new();
                science = Some(fah.handle());
                manager = manager.with_workload(Mode::Science, Box::new(fah));
            }
            manager
        } else {
            WorkloadManager::idle_beside_another(&workload_cfg)
        };
        let workload = manager.shared();
        let weather = hashheater_core::weather::WeatherHandle::default();
        if !demo {
            let cfg = settings.clone();
            hashheater_core::weather::spawn_fetcher(move || cfg.read(|c| c.weather.clone()), &weather);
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
                _claim: claim,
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
                described: None,
                outdoor_used: None,
                restarted_ts: None,
                fleet_room: None,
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

    /// Start the engine thread. It runs for as long as the answer is kept.
    pub fn spawn(self) -> EngineThread {
        let (quit, asked) = mpsc::channel();
        let workload = self.workload();
        let run = move || self.run(&asked);
        let thread = std::thread::Builder::new().name("hashheater-engine".into()).spawn(run).expect("spawn engine");

        EngineThread { quit, thread, workload }
    }

    fn run(mut self, quit: &mpsc::Receiver<()>) {
        let mut carried = self.begin(Instant::now(), unix_now());

        while quit.recv_timeout(TICK) == Err(mpsc::RecvTimeoutError::Timeout) {
            self.step(&mut carried, Instant::now(), unix_now());
        }

        if let Ok(mut w) = self.workload.lock() {
            w.shutdown(unix_now());
        }
        self.save_session(Instant::now());
        self.log_workload_events();
    }

    /// Where the loop starts from: the stored room estimate and learning.
    fn begin(&mut self, now: Instant, ts: f64) -> Carried {
        let room_c = self.resume_room_estimate();
        self.resume_learning(ts);
        // First CPU reading needs a baseline.
        self.hub.poll();

        Carried {
            room_c,
            last_unix: ts,
            // Corrections made before this start are not taken over.
            started: now,
            last_activity: self.activity.get(),
            last_tick: now,
            last_record: None,
            last_downsample: None,
        }
    }

    /// One tick: read the sensors, move the room on by the time since the
    /// last one, and publish a snapshot. `now` and `ts` (unix seconds) are
    /// passed in, so a test can run hours in no time.
    fn step(&mut self, carried: &mut Carried, now: Instant, ts: f64) {
        // A tick is about a second; anything longer was sleep (counted
        // from the wall clock, without this machine's heat).
        let dt = (now - carried.last_tick).as_secs_f64().min(10.0);
        carried.last_tick = now;
        let slept = (ts - carried.last_unix) - dt;
        carried.last_unix = ts;

        let devices = self.hub.poll();
        let providers = self.hub.statuses();
        let mut config = self.settings.get();
        let mut activity = self.activity.get();
        let fleet = self.share_room(carried, &mut config, &mut activity, now, ts);
        self.notice_description(&mut config, fleet.as_ref(), ts);
        // The weather is this machine's reading, not part of the shared
        // description: into the room only now.
        let outdoor = self.outdoor_c(&config, ts);
        self.work_in_a_switched_weather(&mut config, outdoor);
        if let Some(c) = outdoor {
            config.room.surroundings.outdoor_c = c;
        }

        let mut thermal = config.room.thermal(activity);
        let members = self.members.as_ref().map(|f| f()).unwrap_or_default();
        let peers = if fleet.is_some() { Vec::new() } else { room_peers(&members, &config.room, self.demo) };
        let others_w = if fleet.is_some() { self.sync_others_w } else { peers.iter().map(|p| p.heat_w).sum() };
        // Before the others' heat is counted: whether they went on all night
        // isn't known here, and one that did tells the temperature itself.
        let estimated = self.room_after_sleep(carried.room_c.unwrap_or(thermal.base_c), &thermal, slept);
        thermal.add("fleet", others_w);
        let pc_heat = hashheater_core::heat::summarize(&devices, &config.heat).heat_w;
        self.last_heat_w = pc_heat.value;

        let learned = self.learning_now(&config, &thermal, activity, dt + slept.max(0.0));
        let typed =
            self.observation.take().map(|temp_c| Correction { id: new_correction_id(), origin: None, temp_c, at: now });
        let correction =
            typed.or_else(|| self.correction_nearby(fleet.is_some(), &members, &config, now, carried.started));
        let room_c = match (correction, fleet.as_ref().and_then(|f| f.adopt_c)) {
            // Somewhere else: that says nothing about the room at home.
            (Some(c), _) if config.room.away => {
                self.uncertain_after_h = None;
                c.temp_c
            }
            (Some(c), _) => self.correct(c, estimated, learned, &devices, fleet.as_ref(), now, ts),
            // Another machine of this room leads: follow its temperature
            // (nothing to learn from it here).
            (None, Some(leading)) if leading.is_finite() => {
                self.uncertain_after_h = None;
                leading
            }
            _ => {
                let heat_w = pc_heat.value + thermal.extra_heat_w;
                thermal.model.temperature_after(estimated, thermal.base_c, heat_w, dt)
            }
        };
        carried.room_c = Some(room_c);

        let at_home = fleet.as_ref().filter(|_| !config.room.away);
        self.note_switches(carried, activity, room_c, at_home, ts);
        let workload = self.tick_workload(&devices, pc_heat, &config, dt, now, ts);
        let mut snap = Snapshot::build(ts, self.demo, devices, providers, &config, room_c, activity, &peers, others_w);
        if let Some(w) = workload {
            snap.workload = w;
        }
        if outdoor.is_some() {
            snap.room.outdoor_source = "weather";
        }
        snap.room.uncertain_after_h = self.uncertain_after_h;
        snap.room.doubt_c = Some(self.doubt_c(learned, outdoor.is_some()));
        snap.room.ask_correction = self.wants_correction(learned.weight, ts);
        snap.room.correction = self.shared_correction(now);

        self.keep_records(carried, &snap, now, ts);
        let _ = self.tx.send(Some(Arc::new(snap)));
    }

    /// The shared room: send edits made here, take in the others', and
    /// every two seconds hear whose temperature leads. `None` without a
    /// fleet password.
    fn share_room(
        &mut self,
        carried: &mut Carried,
        config: &mut Config,
        activity: &mut RoomActivity,
        now: Instant,
        ts: f64,
    ) -> Option<InFleet> {
        let sync = self.sync.clone().filter(|s| s.active())?;
        let beat = self.sync_beat.is_none_or(|t| now - t >= Duration::from_secs(2));
        let (mut room, mut act) = (config.room.clone(), *activity);
        let estimate = carried.room_c.unwrap_or(config.room.base_c);
        let step = sync.step(&mut room, &mut act, estimate, self.last_heat_w, beat);
        if step.applied {
            // Only the groups that came in, onto the live room and
            // switches: an edit made here meanwhile stays.
            let before = *activity;
            let mut described = false;
            remember(&self.settings, "the shared room", |live| {
                *activity = self.activity.update_live(|a| {
                    for (g, v) in &step.incoming {
                        let _ = hashheater_core::room::groups::apply(g, v, &mut live.room, a);
                    }
                });
                described = live.room.description_changed(&config.room);
                config.room = live.room.clone();
            });
            if described {
                // Known now, so it isn't taken for a change made here.
                self.described = Some(config.room.clone());
                self.log_described(ts as i64);
                self.restart_learning(ts);
            }
            // Switches flipped elsewhere are logged there, not here.
            if *activity != before {
                carried.last_activity = *activity;
            }
        }
        let room_id = sync.my_room();
        if !step.new_room && self.fleet_room.is_some() && self.fleet_room != room_id {
            // The estimate comes from the room it was in before.
            self.restart_learning(ts);
        }
        self.fleet_room = room_id;
        if let Some((new, same_room)) = sync.weather(&config.weather) {
            remember(&self.settings, "the fleet's weather place", |c| {
                // Unless it was edited here this very moment.
                if c.weather == config.weather {
                    c.weather = new;
                }
                config.weather = c.weather.clone();
            });
            // Worked into what this room learned where it was switched.
            if let Some((weather_on, _)) = self.outdoor_used.as_mut().filter(|_| same_room) {
                *weather_on = config.weather.enabled;
            }
        }
        if step.new_room {
            sync.bring_history(self.room_history());
        }
        if step.applied || step.room_entries || self.sync_learning_pending {
            self.learn_from_shared_history(&sync, config, *activity, ts);
        }
        let adopt_c = step.tick.and_then(|t| {
            self.sync_beat = Some(now);
            self.sync_others_w = t.others_w;

            t.adopt_c
        });

        Some(InFleet { sync, adopt_c })
    }

    /// The room is described differently here: what was learned before doesn't
    /// apply, and the estimate first has to go where the new description says.
    /// Small changes add up.
    fn notice_description(&mut self, config: &mut Config, fleet: Option<&InFleet>, ts: f64) {
        let Some(room) = &mut self.described else {
            self.described = Some(config.room.clone());
            return;
        };
        let learned_before = std::mem::replace(&mut room.learned, config.room.learned);
        if !room.description_changed(&config.room) {
            return;
        }

        // The settings page starts it over itself; other ways to edit don't.
        if config.room.learned.corrections > 0 && learned_before == config.room.learned {
            config.room.learned = Default::default();
            remember(&self.settings, "what the room learned", |c| c.room.learned = Default::default());
            self.log_described(ts as i64);
        }
        self.described = Some(config.room.clone());
        self.restart_learning(ts);
        if let Some(fleet) = fleet {
            fleet.sync.log(DESCRIBED);
        }
    }

    fn restart_learning(&mut self, ts: f64) {
        self.restarted_ts = Some(ts);
        self.learn_weight = Some(0.0);
        self.disturbed = false;
        self.last_correction_ts = None;
    }

    /// How much the next correction may teach, from the room's shared
    /// history (corrections typed on any machine).
    fn learn_from_shared_history(&mut self, sync: &RoomSync, config: &Config, activity: RoomActivity, ts: f64) {
        self.sync_learning_pending = false;
        let events = sync.room_events();
        let since = self.store.as_ref().and_then(|s| s.first_ts("room_c").ok().flatten()).map(|t| t as f64);
        let model = config.room.thermal(activity).model;
        let learning = Learning::of(
            events.iter().map(|(t, k)| (*t, k.as_str())).chain(self.restarted_ts.map(|t| (t, DESCRIBED))),
            since,
            ts,
            &model,
        );
        self.take_learning(learning);
    }

    /// The weather was switched on or off, so another outdoor temperature
    /// counts. Corrections said where the room settles, whichever of the two
    /// was used: what was learned takes up the difference.
    fn work_in_a_switched_weather(&mut self, config: &mut Config, outdoor: Option<f64>) {
        let weather_on = config.weather.enabled;
        // Switched on, but not here yet: later.
        let Some(outdoor_c) = outdoor.or((!weather_on).then_some(config.room.surroundings.outdoor_c)) else { return };
        let before = self.outdoor_used.replace((weather_on, outdoor_c));
        let Some((_, before_c)) = before.filter(|(was_on, _)| *was_on != weather_on) else { return };
        if config.room.learned.corrections == 0 {
            return;
        }

        let settles_at = |outdoor_c: f64| {
            let mut room = config.room.clone();
            room.surroundings.outdoor_c = outdoor_c;

            room.described().base_c
        };
        let max = LearnedOffset::MAX_C;
        let offset_c = config.room.learned.offset_c - (settles_at(outdoor_c) - settles_at(before_c));
        config.room.learned.offset_c = offset_c.clamp(-max, max);
        let learned = config.room.learned;
        remember(&self.settings, "what the room learned", |c| c.room.learned = learned);
    }

    /// Outdoors from the weather, when it's on and fresh (else the setting).
    fn outdoor_c(&self, config: &Config, ts: f64) -> Option<f64> {
        if !config.weather.enabled {
            return None;
        }

        self.weather.lock().ok()?.outdoor_c(ts)
    }

    /// The machine slept (a Mac's monotonic clock stops then): the room
    /// cooled meanwhile with no heat from here.
    fn room_after_sleep(&mut self, room_c: f64, thermal: &hashheater_core::config::Thermal, slept: f64) -> f64 {
        if slept <= 30.0 {
            return room_c;
        }
        if slept > 6.0 * 3600.0 {
            self.uncertain_after_h = Some(self.uncertain_after_h.unwrap_or(0.0) + slept / 3600.0);
        }
        // The last correction got older too, also for the machines that ask.
        self.correction = self.correction.take().and_then(|c| {
            let at = c.at.checked_sub(Duration::from_secs_f64(slept))?;

            Some(Correction { at, ..c })
        });

        thermal.model.temperature_after(room_c, thermal.base_c, thermal.extra_heat_w, slept)
    }

    /// What corrections teach, as of now: time gives the base temperature
    /// its say, and airing or the heater means the next one teaches nothing.
    fn learning_now(
        &mut self,
        config: &Config,
        thermal: &hashheater_core::config::Thermal,
        activity: RoomActivity,
        passed_s: f64,
    ) -> hashheater_core::config::LearnedOffset {
        let mut learned = config.room.learned;
        learned.weight = self.learn_weight.unwrap_or(learned.weight);
        learned.advance(passed_s, &thermal.model);
        self.learn_weight = Some(learned.weight);
        if activity.airing || activity.space_heater {
            self.disturbed = true;
        }

        learned
    }

    /// A correction given on another machine in this room, read from its
    /// snapshot. Not in a fleet with a password (the shared room carries
    /// them), and at most one a minute.
    fn correction_nearby(
        &self,
        in_fleet: bool,
        members: &[crate::fleet::Member],
        config: &Config,
        now: Instant,
        started: Instant,
    ) -> Option<Correction> {
        if in_fleet || self.last_remote.is_some_and(|t| now - t < REMOTE_CORRECTION_EVERY) {
            return None;
        }

        remote_correction(members, &config.room, self.demo, now, started, self.correction.as_ref())
    }

    /// The room was measured, here or on another machine in it: the estimate
    /// becomes that temperature, and the room and its sensor learn from how
    /// far off they were. The one place a correction is applied.
    #[allow(clippy::too_many_arguments)] // what one correction touches; a struct would only rename them
    fn correct(
        &mut self,
        correction: Correction,
        estimated: f64,
        learned: hashheater_core::config::LearnedOffset,
        devices: &[hashheater_core::sensors::DeviceSample],
        fleet: Option<&InFleet>,
        now: Instant,
        ts: f64,
    ) -> f64 {
        let observed = correction.temp_c;
        // Keep the error: calibration will learn from these later.
        self.log_observation(ts as i64, estimated, observed, correction.origin.as_deref());
        self.learn_from_correction(learned, observed - estimated, ts);
        self.calibrate_room_sensor(devices, observed);
        match (&correction.origin, fleet) {
            // Typed here: the fleet's other machines hear of it.
            (None, Some(fleet)) => fleet.sync.corrected(estimated, observed),
            (None, None) => {}
            // Taken from another machine: not another one for a while.
            (Some(_), _) => self.last_remote = Some(now),
        }
        self.correction = Some(correction);

        observed
    }

    /// Switches flipped here since the last step go to the event log and to
    /// the fleet's history.
    fn note_switches(
        &mut self,
        carried: &mut Carried,
        activity: RoomActivity,
        room_c: f64,
        fleet: Option<&InFleet>,
        ts: f64,
    ) {
        if activity == carried.last_activity {
            return;
        }
        self.log_activity(ts as i64, carried.last_activity, activity, room_c);
        if let Some(fleet) = fleet {
            for kind in activity_kinds(carried.last_activity, activity) {
                fleet.sync.log(kind);
            }
        }
        carried.last_activity = activity;
    }

    /// Let the workload manager see the fresh readings, and book what ran.
    fn tick_workload(
        &mut self,
        devices: &[hashheater_core::sensors::DeviceSample],
        pc_heat: hashheater_core::sensors::Reading,
        config: &Config,
        dt: f64,
        now: Instant,
        ts: f64,
    ) -> Option<hashheater_core::workload::WorkloadStatus> {
        let status = self.workload.lock().ok().map(|mut w| {
            w.tick(devices, Some(pc_heat), &config.workload, now, ts);

            w.status()
        });
        self.log_workload_events();
        if let Some(w) = &status {
            self.track_session(w, dt, ts as i64, now);
        }

        status
    }

    /// How far off the temperature may be now, after this step's correction.
    fn doubt_c(&self, learned: hashheater_core::config::LearnedOffset, weather: bool) -> f64 {
        let weight = self.learn_weight.unwrap_or(learned.weight);

        hashheater_core::config::LearnedOffset { weight, ..learned }.doubt_c(self.last_correction_ts.is_some(), weather)
    }

    /// Ask quietly when a correction would teach something: the base has
    /// had its say and none for 3 days, or after a long gap.
    fn wants_correction(&self, learned_weight: f64, ts: f64) -> bool {
        let quiet_for = self.last_correction_ts.map(|t| ts - t).unwrap_or(f64::INFINITY);

        self.uncertain_after_h.is_some() || (learned_weight > 0.8 && quiet_for > 3.0 * 86_400.0)
    }

    /// The last correction, for the room's other machines to take.
    fn shared_correction(&self, now: Instant) -> Option<hashheater_core::snapshot::SharedCorrection> {
        let c = self.correction.as_ref().filter(|c| now - c.at < CORRECTION_MAX_AGE)?;

        Some(hashheater_core::snapshot::SharedCorrection {
            id: c.id.clone(),
            origin: c.origin.clone(),
            temp_c: c.temp_c,
            age_s: (now - c.at).as_secs_f64(),
        })
    }

    /// History every five seconds, thinned out every hour.
    fn keep_records(&mut self, carried: &mut Carried, snap: &Snapshot, now: Instant, ts: f64) {
        let due = |last: Option<Instant>, every| last.is_none_or(|t| now - t >= every);
        if due(carried.last_record, RECORD_EVERY) {
            carried.last_record = Some(now);
            self.record(ts as i64, snap);
        }
        if due(carried.last_downsample, DOWNSAMPLE_EVERY) {
            carried.last_downsample = Some(now);
            if let Some(store) = self.store.as_mut() {
                if let Err(e) = store.downsample(ts as i64) {
                    tracing::warn!("downsample failed: {e}");
                }
            }
        }
    }

    /// Pick up learning where it was: the time since the last correction
    /// counts (a restart in between must not make the next one teach
    /// nothing), and airing or the space heater since then still counts as
    /// a disturbance. With no correction ever, count from the app's first
    /// start: a first correction right after installing mostly says how warm
    /// the room already was, not how the description is off.
    fn resume_learning(&mut self, now: f64) {
        let events = self.store.as_ref().and_then(|s| s.recent_events(5000).ok()).unwrap_or_default();
        let since = self.store.as_ref().and_then(|s| s.first_ts("room_c").ok().flatten()).map(|t| t as f64);
        let model = self.settings.read(|c| c.room.thermal(RoomActivity::default()).model);
        let events = events.iter().map(|e| (e.ts as f64, e.kind.as_str()));
        self.take_learning(Learning::of(events, since, now, &model));
    }

    fn take_learning(&mut self, learning: Learning) {
        self.learn_weight = Some(learning.weight);
        self.disturbed = learning.disturbed;
        self.last_correction_ts = learning.last_correction;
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
        let now = unix_now();
        let last = store.latest("room_c", now as i64).ok()??;
        let gap = (now - last.ts as f64).max(0.0);
        if gap > 6.0 * 3600.0 {
            self.uncertain_after_h = Some(gap / 3600.0);
        }
        if gap > 7.0 * 86_400.0 {
            return None; // too old to mean anything
        }
        let (th, weather_on) = self.settings.read(|c| (c.room.thermal(RoomActivity::default()), c.weather.enabled));
        // The weather isn't there yet right after a start: what the room was
        // cooling to when last seen is nearer than the outdoor setting.
        let seen = store.latest("room/base_c", now as i64).ok().flatten().filter(|_| weather_on);
        let base_c = seen.map_or(th.base_c, |p| p.value);

        Some(th.model.temperature_after(last.value, base_c, 0.0, gap))
    }

    /// A correction teaches the room how far off its description is.
    fn learn_from_correction(&mut self, mut learned: hashheater_core::config::LearnedOffset, error_c: f64, ts: f64) {
        self.uncertain_after_h = None;
        self.last_correction_ts = Some(ts);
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
}

/// How long a stop waits for a step that is still reading its sensors.
const STOP_WITHIN: Duration = Duration::from_secs(5);

/// The running engine. Dropping it asks the engine to stop as well, but
/// doesn't wait for it.
pub struct EngineThread {
    quit: mpsc::Sender<()>,
    thread: std::thread::JoinHandle<()>,
    workload: SharedWorkload,
}

impl EngineThread {
    /// Before anybody asked it to stop, only an engine that broke is finished.
    pub fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }

    /// Stop the engine and whatever heats, and wait until that is done:
    /// Folding@home is a program of its own and goes on unless it is told.
    pub fn stop(self) {
        let _ = self.quit.send(());
        let patience = Instant::now() + STOP_WITHIN;
        while !self.thread.is_finished() && Instant::now() < patience {
            std::thread::sleep(Duration::from_millis(20));
        }

        // One that hangs can't be told anything: what heats ends with its lease.
        if self.thread.is_finished() && self.thread.join().is_err() {
            let mut work = self.workload.lock().unwrap_or_else(|broken| broken.into_inner());
            work.shutdown(unix_now());
        }
    }
}

impl Drop for Engine {
    /// Stopped or broken: the last snapshot must not go on looking live, here
    /// or on the other machines. (The load stops by itself: its lease runs out.)
    fn drop(&mut self) {
        let _ = self.tx.send(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_engine_that_broke_leaves_no_numbers_behind() {
        let (engine, latest) = Engine::new(SensorHub::simulated(), true, Settings::default(), None);
        let ticks = std::sync::atomic::AtomicU32::new(0);
        let engine = engine.with_members(Box::new(move || {
            let before = ticks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            assert!(before < 1, "broken on purpose");
            Vec::new()
        }));

        let engine = engine.spawn();
        while !engine.is_finished() {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(latest.borrow().is_none(), "the last numbers would look live for ever");
    }

    #[test]
    fn stopping_an_engine_stops_the_load_also_when_it_broke() {
        for breaks in [false, true] {
            let settings = Settings::default();
            let (engine, _latest) = Engine::new(SensorHub::simulated(), true, settings.clone(), None);
            let workload = engine.workload();
            let running = workload.clone();
            let engine = engine.with_members(Box::new(move || {
                let on = running.lock().is_ok_and(|w| w.status().running);
                assert!(!(breaks && on), "broken on purpose");
                Vec::new()
            }));
            set_workload(&workload, &settings, Some(Mode::Heat), Some(50.0)).unwrap();
            let engine = engine.spawn();
            let patience = Instant::now() + Duration::from_secs(20);
            while !workload.lock().unwrap().status().running && Instant::now() < patience {
                std::thread::sleep(Duration::from_millis(20));
            }
            while breaks && !engine.is_finished() && Instant::now() < patience {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(engine.is_finished(), breaks);

            engine.stop();

            let stopped = workload.lock().unwrap().status().stopped.map(|s| s.reason);
            assert_eq!(stopped.as_deref(), Some("HashHeater is closing"), "breaks: {breaks}");
        }
    }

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

    /// An engine on simulated hardware, stepped by hand, a second a step.
    struct Stepped {
        engine: Engine,
        latest: LatestSnapshot,
        carried: Carried,
        now: Instant,
        ts: f64,
    }

    impl Stepped {
        fn new(settings: Settings, setup: impl FnOnce(Engine) -> Engine) -> Self {
            let store = Store::open_in_memory().unwrap();
            let (engine, latest) =
                Engine::new(hashheater_core::sensors::SensorHub::simulated(), true, settings, Some(store));
            let mut engine = setup(engine);
            let (now, ts) = (Instant::now(), 1_000_000.0);
            let carried = engine.begin(now, ts);

            Self { engine, latest, carried, now, ts }
        }

        fn step(&mut self) -> Arc<Snapshot> {
            self.now += TICK;
            self.ts += 1.0;
            self.engine.step(&mut self.carried, self.now, self.ts);

            self.latest.borrow().clone().expect("a step publishes a snapshot")
        }

        /// Kinds in the event log, oldest first.
        fn events(&self) -> Vec<String> {
            let mut events = self.engine.store.as_ref().unwrap().recent_events(100).unwrap();
            events.reverse();

            events.into_iter().map(|e| e.kind).collect()
        }
    }

    fn in_office() -> Settings {
        let settings = Settings::default();
        settings.set(|c| c.room.name = "Office".into()).unwrap();

        settings
    }

    #[test]
    fn a_step_with_the_load_off_publishes_the_room_moving_by_the_pc_alone() {
        let mut run = Stepped::new(Settings::default(), |e| e);

        let first = run.step();
        let later = (0..60).map(|_| run.step()).last().unwrap();

        assert_eq!((first.ts, later.ts), (1_000_001.0, 1_000_061.0));
        assert_eq!((later.workload.state, later.workload.running), (hashheater_core::workload::RunState::Off, false));
        assert!(first.heat.heat_w.value > 0.0, "an idle PC heats too");
        assert!(later.room.current_c > first.room.current_c && later.room.current_c < 20.5, "{}", later.room.current_c);
        assert_eq!(later.room.correction, None);
        assert_eq!(run.events(), Vec::<String>::new());
    }

    #[test]
    fn a_new_description_has_to_have_its_say_before_a_correction_teaches() {
        let settings = Settings::default();
        let mut run = Stepped::new(settings.clone(), |e| e);
        run.step();
        run.engine.learn_weight = Some(1.0); // running for days

        settings.set(|c| c.room.base_c -= 4.0).unwrap();
        run.step();
        run.engine.observation().set(15.0);
        run.step();

        let offset_c = settings.read(|c| c.room.learned.offset_c);
        assert!(offset_c.abs() < 0.05, "the old estimate's error says nothing about it: {offset_c}");
    }

    #[test]
    fn small_changes_add_up_to_a_new_description() {
        let settings = Settings::default();
        let learned = hashheater_core::config::LearnedOffset { offset_c: 2.0, weight: 0.0, corrections: 3 };
        settings.set(|c| c.room.learned = learned).unwrap();
        let mut run = Stepped::new(settings.clone(), |e| e);
        run.step();

        for _ in 0..4 {
            settings.set(|c| c.room.base_c += 0.4).unwrap();
            run.step();
        }

        assert_eq!(settings.read(|c| c.room.learned.offset_c), 0.0, "learned against another room by now");
        assert!(run.events().contains(&"room.described".to_string()));
    }

    /// A room that learned 2 °C, in a fleet, after `change` and a few steps.
    fn learned_after(change: impl Fn(&Settings, &RoomSync, &mut dyn FnMut())) -> (f64, Vec<String>) {
        use crate::room_sync::tests::hub;
        let settings = in_office();
        let learned = hashheater_core::config::LearnedOffset { offset_c: 2.0, weight: 0.0, corrections: 3 };
        settings.set(|c| c.room.learned = learned).unwrap();
        let (hub, dir) = hub("weather", &crate::link::Password::generate());
        let sync = RoomSync::new(hub, dir.clone(), "weather", "machine".into());
        let mut run = Stepped::new(settings.clone(), |e| e.with_sync(sync.clone()));
        run.step();

        change(&settings, &sync, &mut || drop(run.step()));
        for _ in 0..3 {
            run.step();
        }

        let _ = std::fs::remove_dir_all(dir);
        (settings.read(|c| c.room.learned.offset_c), run.events())
    }

    /// Switch the weather on with `switch`, while it is 11 °C outside and the
    /// setting says 3: where the room settles before and after, what it had
    /// learned after, and the events.
    fn weather_switched_on(corrections: u32, switch: impl Fn(&Settings, &RoomSync)) -> (f64, f64, f64, Vec<String>) {
        use crate::room_sync::tests::hub;
        use hashheater_core::physics::{Boundary, BoundaryKind};
        let wall = |kind| Boundary { kind, area_m2: 30.0, u_value: 1.0, ..Default::default() };
        let settings = in_office();
        settings
            .set(|c| {
                c.room.boundaries = vec![wall(BoundaryKind::Outdoor), wall(BoundaryKind::Heated)];
                c.room.surroundings.outdoor_c = 3.0;
                c.room.learned.offset_c = if corrections > 0 { 2.0 } else { 0.0 };
                c.room.learned.corrections = corrections;
            })
            .unwrap();
        let (hub, dir) = hub("weather", &crate::link::Password::generate());
        let sync = RoomSync::new(hub, dir.clone(), "weather", "machine".into());
        let mut run = Stepped::new(settings.clone(), |e| e.with_sync(sync.clone()));
        run.engine.learn_weight = Some(1.0);
        let before = run.step().room.base_c;

        switch(&settings, &sync);
        run.step();
        assert!(settings.read(|c| c.weather.enabled));
        assert_eq!(run.step().room.base_c, before, "the weather isn't here yet");
        run.engine.weather().lock().unwrap().hourly.points = vec![(run.ts as i64, 11.0)];
        run.step();
        let after = run.step().room.base_c;

        let _ = std::fs::remove_dir_all(dir);
        (before, after, settings.read(|c| c.room.learned.offset_c), run.events())
    }

    fn turn_the_weather_on(settings: &Settings, _: &RoomSync) {
        settings.set(|c| c.weather.enabled = true).unwrap();
    }

    #[test]
    fn switching_the_weather_on_keeps_what_the_room_learned() {
        let (before, after, offset_c, events) = weather_switched_on(3, turn_the_weather_on);

        assert!((before - after).abs() < 0.01, "it settles where corrections said: {before} -> {after}");
        assert!(offset_c < 1.0, "a part of what it learned was the outdoor temperature: {offset_c}");
        assert!(!events.contains(&"room.described".to_string()));
    }

    #[test]
    fn the_weather_counts_at_once_in_a_room_that_learned_nothing() {
        let (before, after, offset_c, _) = weather_switched_on(0, turn_the_weather_on);

        assert!(after - before > 2.0, "{before} -> {after}");
        assert_eq!(offset_c, 0.0);
    }

    #[test]
    fn the_weather_switched_on_elsewhere_is_worked_in_once_per_room() {
        use crate::room_sync::tests::others_turn_the_weather_on;

        let (.., here, _) =
            weather_switched_on(3, |_, sync| others_turn_the_weather_on(sync, &sync.my_room().unwrap()));
        assert_eq!(here, 2.0, "the machine it was switched on at does it for this room");

        let (.., offset_c, _) = weather_switched_on(3, |_, sync| others_turn_the_weather_on(sync, "kitchen"));
        assert!(offset_c < 1.0, "nobody there does it for this room: {offset_c}");
    }

    #[test]
    fn small_changes_add_up_whatever_else_comes_in_between() {
        use crate::room_sync::tests::others_set;
        let (offset_c, _) = learned_after(|settings, sync, step| {
            for target_c in [22.0, 23.0] {
                settings.set(|c| c.room.base_c += 0.4).unwrap();
                step();
                others_set(sync, &[("target", target_c.into())]);
                step();
            }
        });

        assert_eq!(offset_c, 0.0, "as on every other machine in the room");
    }

    #[test]
    fn a_correction_while_away_says_nothing_about_the_room_at_home() {
        let settings = in_office();
        settings.set(|c| c.room.away = true).unwrap();
        let mut run = Stepped::new(settings.clone(), |e| e);
        run.step();
        run.engine.learn_weight = Some(1.0);
        run.engine.uncertain_after_h = Some(9.0);

        run.engine.observation().set(26.0);
        let snap = run.step();

        assert_eq!((snap.room.current_c, snap.room.uncertain_after_h), (26.0, None));
        assert_eq!(settings.read(|c| c.room.learned.corrections), 0);
        assert_eq!((snap.room.correction.clone(), run.events()), (None, Vec::new()));
    }

    #[test]
    fn a_night_asleep_is_not_warmed_by_what_the_others_did_before() {
        use crate::room_sync::tests::hub;
        let after_a_night = |others_w: f64| {
            let (hub, dir) = hub("sleeper", &crate::link::Password::generate());
            let sync = RoomSync::new(hub, dir.clone(), "sleeper", "machine".into());
            let mut run = Stepped::new(in_office(), |e| e.with_sync(sync));
            run.step();
            run.engine.sync_others_w = others_w; // heard just before falling asleep
            run.ts += 8.0 * 3600.0;
            let _ = std::fs::remove_dir_all(dir);

            run.step().room.current_c
        };

        let warmer_c = after_a_night(750.0) - after_a_night(0.0);

        assert!(warmer_c < 0.1, "{warmer_c} °C from heat nobody knows went on");
    }

    #[test]
    fn a_correction_gets_older_while_the_machine_sleeps() {
        let mut run = Stepped::new(in_office(), |e| e);
        run.engine.observation().set(22.0);
        assert!(run.step().room.correction.is_some());

        run.ts += 8.0 * 3600.0; // the monotonic clock stood still

        assert_eq!(run.step().room.correction, None, "eight hours old, not a second");
    }

    #[test]
    fn a_restart_cools_towards_what_the_room_cooled_to_before() {
        let settings = Settings::default();
        settings.set(|c| c.weather.enabled = true).unwrap();
        let mut store = Store::open_in_memory().unwrap();
        let ago = unix_now() as i64 - 6 * 86_400;
        store.record(ago, &[("room_c", 20.0), ("room/base_c", 12.0)]).unwrap();
        // Dated in the future by a clock that was wrong once.
        store.record(unix_now() as i64 + 86_400, &[("room_c", 35.0)]).unwrap();
        let mut e = Engine::new(SensorHub::simulated(), true, settings, Some(store)).0;

        let room_c = e.resume_room_estimate().unwrap();

        assert!((room_c - 12.0).abs() < 0.5, "the weather's base, not the setting's: {room_c}");
    }

    #[test]
    fn a_step_with_the_load_on_starts_it_after_the_guard_check() {
        let settings = Settings::default();
        let mut run = Stepped::new(settings.clone(), |e| e);
        run.step();

        set_workload(&run.engine.workload(), &settings, Some(Mode::Heat), Some(50.0)).unwrap();
        let on = run.step();
        let idle_w = on.heat.heat_w.value;
        let warm = (0..30).map(|_| run.step()).last().unwrap();

        assert_eq!((on.workload.state, on.workload.running), (hashheater_core::workload::RunState::Running, true));
        assert!(warm.heat.heat_w.value > idle_w, "{} W after {idle_w} W", warm.heat.heat_w.value);
        assert_eq!(run.events(), ["workload.intensity", "workload.mode", "workload.start"]);
        assert_eq!(settings.read(|c| (c.workload.intensity_pct, c.workload.last_mode)), (50.0, Mode::Heat));
    }

    #[test]
    fn a_step_after_airing_starts_says_so_and_stops_learning_from_it() {
        let mut run = Stepped::new(Settings::default(), |e| e);
        run.step();

        run.engine.activity().update(|a| a.airing = true);
        let airing = run.step();
        run.step();

        assert!(airing.room.activity.airing);
        assert!(run.engine.disturbed);
        assert_eq!(run.events(), ["room.airing.start"], "logged once, not every step");
    }

    #[test]
    fn a_correction_typed_here_sets_the_room_and_is_offered_to_the_others() {
        let mut run = Stepped::new(Settings::default(), |e| e);
        run.step();

        run.engine.observation().set(21.3);
        let corrected = run.step();
        let after = run.step();

        let shared = corrected.room.correction.clone().expect("offered to the room's other machines");
        assert_eq!((corrected.room.current_c, shared.temp_c, shared.origin), (21.3, 21.3, None));
        assert!((after.room.current_c - 21.3).abs() < 0.01, "goes on from there: {}", after.room.current_c);
        assert_eq!(after.room.correction.as_ref().map(|c| &c.id), Some(&shared.id), "the same one until the next");
        assert_eq!(run.engine.last_correction_ts, Some(corrected.ts));
        assert_eq!(run.events(), ["room.observed"]);
    }

    #[test]
    fn the_doubt_shrinks_with_a_correction_and_grows_again() {
        let mut run = Stepped::new(Settings::default(), |e| e);
        let before = run.step().room.doubt_c.unwrap();

        // So early that nothing is learned from it: the temperature is known all the same.
        run.engine.observation().set(21.3);
        let corrected = run.step().room.doubt_c.unwrap();
        let hour_later = (0..3600).map(|_| run.step()).last().unwrap().room.doubt_c.unwrap();

        assert_eq!((before, corrected), (3.4, 0.5));
        assert!(corrected < hour_later && hour_later < before, "{hour_later}");
    }

    #[test]
    fn a_correction_on_another_machine_in_the_room_is_taken_once() {
        let members = Arc::new(Mutex::new(Vec::new()));
        let seen = members.clone();
        let mut run = Stepped::new(in_office(), |e| e.with_members(Box::new(move || seen.lock().unwrap().clone())));
        (0..10).for_each(|_| drop(run.step()));

        // Corrected there two seconds ago (one from before this start would not count).
        let correction = serde_json::json!({ "id": "c1", "temp_c": 22.4, "age_s": 2.0 });
        let theirs = serde_json::json!({ "name": "office", "correction": correction });
        members.lock().unwrap().push(member("other", true, snap(theirs, 30.0, true)));
        let taken = run.step();
        let after = run.step();

        let shared = taken.room.correction.clone().unwrap();
        assert_eq!((taken.room.current_c, shared.id.as_str(), shared.origin.as_deref()), (22.4, "c1", Some("other")));
        assert!((after.room.current_c - 22.4).abs() < 0.01, "not taken again: {}", after.room.current_c);
        assert_eq!(run.events(), ["room.observed"]);
    }

    #[tokio::test]
    async fn a_shared_room_brings_its_changes_and_its_leading_temperature() {
        use crate::link::Password;
        use crate::room_sync::tests::{hub, serve, until};
        use crate::room_sync::RoomSync;
        let password = Password::generate();
        let ((ha, da), (hb, db)) = (hub("lead", &password), hub("here", &password));
        let lead = RoomSync::new(ha.clone(), da, "lead", "Lead".into());
        let here = RoomSync::new(hb.clone(), db, "here", "Here".into());
        let addr = serve(ha.clone()).await;
        tokio::spawn(crate::fleet_link::dial(hb.clone(), addr));
        assert!(until(|| ha.is_linked("here") && hb.is_linked("lead")).await);
        let settings = Settings::default();
        let mut run = Stepped::new(settings.clone(), |e| e.with_sync(here.clone()));
        let (mut room, mut switches) =
            (RoomConfig { name: "Office".into(), ..Default::default() }, RoomActivity::default());
        let lead_step = |room: &mut RoomConfig, switches: &mut RoomActivity| {
            lead.step(room, switches, 24.5, 100.0, true);
        };
        // Corrected, so its temperature is one to go by from the start.
        lead_step(&mut room, &mut switches);
        lead.corrected(24.4, 24.5);
        run.step();
        assert!(until(|| here.rooms().len() == 2).await);
        let office = here.rooms().into_iter().find(|(_, name)| name == "Office").unwrap().0;
        assert!(here.join_room(&office) && lead.set_main(&office, "lead"));

        // The lead changes the target and opens the window.
        room.target_c = 22.5;
        switches.airing = true;
        let mut followed = None;
        for _ in 0..200 {
            lead_step(&mut room, &mut switches);
            tokio::time::sleep(Duration::from_millis(25)).await;
            let snap = run.step();
            if snap.room.current_c == 24.5 && snap.room.activity.airing && snap.room.target_c == 22.5 {
                followed = Some(snap);
                break;
            }
        }

        let followed = followed.expect("the room and the lead's temperature arrive");
        assert_eq!(followed.room.name, "Office");
        assert_eq!(settings.read(|c| (c.room.name.clone(), c.room.target_c)), ("Office".to_string(), 22.5));
        assert_eq!(followed.room.correction, None, "following is not a correction");
        assert!(!run.events().contains(&"room.airing.start".to_string()), "flipped there, logged there");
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

    /// Right after Windows starts there is no "an hour ago".
    #[test]
    fn it_starts_with_the_computer() {
        let mut boot = Instant::now();
        for bit in (0..64).rev() {
            boot = boot.checked_sub(Duration::from_secs(1 << bit)).unwrap_or(boot);
        }
        let store = Store::open_in_memory().unwrap();
        let mut e = Engine::new(SensorHub::simulated(), true, Settings::default(), Some(store)).0;
        let mut carried = e.begin(boot, 1000.0);
        e.step(&mut carried, boot, 1000.0);
        assert!(e.store.as_ref().unwrap().latest("room_c", 2000).unwrap().is_some(), "recorded from the first step");
    }

    #[test]
    fn another_currency_starts_another_session() {
        use hashheater_core::workload::{RunState, WorkloadStatus};
        let store = Store::open_in_memory().unwrap();
        let mut e = Engine::new(SensorHub::simulated(), true, Settings::default(), Some(store)).0;
        let mining = WorkloadStatus { mode: Mode::Mining, state: RunState::Running, ..Default::default() };
        for (ts, currency) in [(1000, "CZK"), (1001, "CZK"), (1002, "EUR"), (1003, "EUR")] {
            e.mining.lock().unwrap().currency = currency.into();
            e.track_session(&mining, 1.0, ts, Instant::now());
        }
        let sessions = e.store.as_ref().unwrap().sessions(None, 10).unwrap();
        let currencies: Vec<_> = sessions.iter().map(|s| (s.start, s.currency.as_deref())).collect();
        assert_eq!(currencies, [(1002, Some("EUR")), (1000, Some("CZK"))]);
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
