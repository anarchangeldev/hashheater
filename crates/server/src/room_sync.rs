//! The shared room, through the fleet's encrypted links: what ties the sync
//! core (`hashheater_sync::Replica`) to the links and to this machine's room.
//!
//! The engine calls [`RoomSync::step`] every tick with this machine's room
//! and switches. Edits made here go out as the groups they changed; groups
//! from other machines come in through `room::groups::apply`. Every ~2 s
//! the replica says whose temperature counts and how much heat the others
//! add. Only while this machine has a fleet password.

use crate::fleet_link::Hub;
use hashheater_core::config::{RoomActivity, RoomConfig};
use hashheater_core::room::groups::{self, Location};
use hashheater_core::room::learning::CORRECTED;
use hashheater_core::room::report::correction_data;
use hashheater_core::weather::WeatherConfig;
use hashheater_sync::{room_key, Msg, Now, Out, Replica, Saved, Tick};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// The fleet's rooms, for the Rooms list.
#[derive(Debug, Default, serde::Serialize)]
pub struct Catalogue {
    pub rooms: Vec<CatalogueRoom>,
    /// Machines linked right now.
    pub linked: Vec<String>,
}

#[derive(Debug, serde::Serialize)]
pub struct CatalogueRoom {
    pub id: String,
    pub name: String,
    /// This machine is in it.
    pub mine: bool,
    pub machines: Vec<CatalogueMachine>,
}

#[derive(Debug, serde::Serialize)]
pub struct CatalogueMachine {
    pub id: String,
    pub name: String,
    pub away: bool,
    /// Chosen as the room's main machine.
    pub main: bool,
    /// Its temperature counts right now.
    pub leads: bool,
    pub you: bool,
}

/// What one engine tick got from the fleet.
#[derive(Debug, Default)]
pub struct Step {
    /// Groups from other machines changed the room or the switches.
    pub applied: bool,
    /// Those groups, (group, value), for applying to the live room.
    pub incoming: Vec<(String, serde_json::Value)>,
    /// This machine's room is new in the fleet: hand over its history so far
    /// with [`RoomSync::bring_history`].
    pub new_room: bool,
    /// New history entries for this room arrived (recompute learning).
    pub room_entries: bool,
    pub tick: Option<Tick>,
}

/// A moment for the last messages to go out before the links end.
pub(crate) const TO_GO_OUT: std::time::Duration = std::time::Duration::from_millis(200);

/// Where the fleet reads the weather for.
const WEATHER_KEY: &str = "weather";

/// The time that only goes forward: by as much as the wall clock did since
/// the last look (over sleep too), and not at all when the clock was set
/// back. Clamping to the wall clock instead would stand still for as long
/// as the clock was set back by.
fn mono_after(mono: i64, last_utc: i64, utc: i64) -> i64 {
    mono + (utc - last_utc).max(0)
}

struct Inner {
    r: Replica,
    last_mono: i64,
    last_utc: i64,
    /// The room and switches as last published or applied.
    synced: Option<(RoomConfig, RoomActivity)>,
    /// Groups to take in on the next step besides the changes (after moving rooms).
    pending: std::collections::BTreeSet<String>,
    /// The weather place as last published or taken, and the fleet's value
    /// looked at last (one that can't be used is not tried again).
    weather: Option<(Location, Option<serde_json::Value>)>,
    /// Said goodbye for good: nothing goes out any more.
    left: bool,
    /// Told that another machine uses this one's profile.
    warned: bool,
}

pub struct RoomSync {
    inner: Mutex<Inner>,
    hub: Arc<Hub>,
    path: PathBuf,
    log_id_path: PathBuf,
    name: String,
}

/// A new id for this machine's part of the history, written down. A
/// replica that starts empty numbers its entries from one again, so it
/// must not reuse the id the others have already counted.
fn new_log_id(path: &std::path::Path) -> String {
    let id = format!("{:016x}", rand::random::<u64>());
    if let Err(e) = hashheater_core::config::write_private(path, id.as_bytes()) {
        tracing::warn!("fleet sync log id not saved: {e}");
    }

    id
}

fn new_room_id() -> String {
    format!("{:016x}", rand::random::<u64>())
}

/// The room machine `id` is in, once it has one in the fleet.
fn room_of(r: &Replica, id: &str) -> Option<String> {
    r.machines().into_iter().find(|(machine, _)| machine == id).and_then(|(_, m)| m.room)
}

/// All group keys of the room `me` is in.
fn my_room_keys(r: &Replica, me: &str) -> std::collections::BTreeSet<String> {
    let Some(room) = room_of(r, me) else {
        return Default::default();
    };
    let prefix = format!("room/{room}/");
    r.saved().groups.keys().filter(|k| k.starts_with(&prefix)).cloned().collect()
}

fn utc_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

impl RoomSync {
    /// Load the replica from `dir` (`fleet-sync.json`, plus a random log id
    /// per database). A file from a newer version is kept aside, not lost.
    pub fn new(hub: Arc<Hub>, dir: PathBuf, me: &str, name: String) -> Arc<Self> {
        let path = dir.join("fleet-sync.json");
        let log_id_path = dir.join("fleet-sync-log-id");
        let saved = std::fs::read_to_string(&path).ok().and_then(|text| match Saved::parse(&text) {
            Ok(saved) => Some(saved),
            Err(e) => {
                tracing::warn!("fleet sync file not read ({e}); kept as fleet-sync.unread.json");
                let _ = std::fs::rename(&path, dir.join("fleet-sync.unread.json"));
                None
            }
        });
        let known_id = || std::fs::read_to_string(&log_id_path).ok().map(|s| s.trim().to_string());
        let log_id = saved
            .as_ref()
            .and_then(|_| known_id())
            .filter(|id| id.len() == 16)
            .unwrap_or_else(|| new_log_id(&log_id_path));
        let now = utc_ms();
        let r = Replica::new(me, &log_id, saved.unwrap_or_default(), Now { mono_ms: now, utc_ms: now });
        // After a restart the fleet's groups are the truth for this room.
        let pending = my_room_keys(&r, me);
        let this = Arc::new(Self {
            inner: Mutex::new(Inner {
                r,
                last_mono: now,
                last_utc: now,
                synced: None,
                pending,
                weather: None,
                left: false,
                warned: false,
            }),
            hub: hub.clone(),
            path,
            log_id_path,
            name,
        });
        // Weak: this one keeps the hub, so the hub must not keep it.
        let me = Arc::downgrade(&this);
        hub.set_on_message(Arc::new(move |from, bytes| {
            if let Some(me) = me.upgrade() {
                me.receive(from, bytes);
            }
        }));
        let me = Arc::downgrade(&this);
        hub.set_on_link(Arc::new(move |id| {
            if let Some(me) = me.upgrade() {
                me.link(id);
            }
        }));
        this
    }

    /// The fleet sync runs while this machine has a fleet password.
    pub fn active(&self) -> bool {
        self.hub.has_password()
    }

    fn now(i: &mut Inner) -> Now {
        let utc = utc_ms();
        i.last_mono = mono_after(i.last_mono, i.last_utc, utc);
        i.last_utc = utc;

        Now { mono_ms: i.last_mono, utc_ms: utc }
    }

    fn send(&self, out: Out) {
        for (peer, msg) in out {
            if let Ok(b) = serde_json::to_vec(&msg) {
                self.hub.send(&peer, b);
            }
        }
    }

    fn save(&self, i: &Inner) {
        let Ok(text) = serde_json::to_string(i.r.saved()) else { return };
        // Who is in the room and its history: for this user only.
        if let Err(e) = hashheater_core::config::write_private(&self.path, text.as_bytes()) {
            tracing::warn!("saving the fleet sync failed: {e}");
        }
    }

    /// The end of every change made here: written down first, so that nothing
    /// the others were told is forgotten and its number given out again.
    fn finish(&self, i: std::sync::MutexGuard<'_, Inner>, out: Out) {
        self.save(&i);
        drop(i);
        self.send(out);
    }

    /// This instance ends: the others stop counting its heat at once. True
    /// when there was somebody to tell.
    pub fn goodbye(&self) -> bool {
        let Ok(i) = self.inner.lock() else { return false };
        let out = i.r.goodbye();
        drop(i);
        let told = !out.is_empty();
        self.send(out);

        told
    }

    fn receive(&self, from: &str, bytes: &[u8]) {
        let Some(msg) = std::str::from_utf8(bytes).ok().and_then(Msg::parse) else { return };
        let out = match self.inner.lock() {
            Ok(mut i) => {
                let now = Self::now(&mut i);
                i.r.receive(from, msg, now)
            }
            Err(_) => return,
        };
        self.send(out);
    }

    /// A link to `id` came up, went or was replaced. Told of two of these, it
    /// can be in the wrong order, so what counts is whether there is a link now.
    fn link(&self, id: &str) {
        let out = match self.inner.lock() {
            Ok(mut i) => {
                i.r.disconnected(id);
                if self.hub.is_linked(id) {
                    i.r.connected(id)
                } else {
                    Vec::new()
                }
            }
            Err(_) => return,
        };
        self.send(out);
    }

    /// The room this machine is in, once it has one in the fleet.
    pub fn my_room(&self) -> Option<String> {
        let i = self.inner.lock().ok()?;
        room_of(&i.r, self.hub.id())
    }

    /// One engine tick: publish what changed here, take in what came from
    /// the others, and every ~2 s (`beat`) say whose temperature counts.
    pub fn step(&self, room: &mut RoomConfig, act: &mut RoomActivity, temp_c: f64, heat_w: f64, beat: bool) -> Step {
        let mut step = Step::default();
        let Ok(mut i) = self.inner.lock() else { return step };
        if i.left {
            return step; // it would put this machine back on the list
        }
        let now = Self::now(&mut i);
        let me = self.hub.id().to_string();
        let mut out = Vec::new();
        // This machine in the fleet: a room of its own the first time.
        let mine = i.r.machines().into_iter().find(|(id, _)| *id == me).map(|(_, m)| m);
        let room_id = match mine.as_ref().and_then(|m| m.room.clone()) {
            Some(id) => {
                let changed = mine.as_ref().is_some_and(|m| m.name != self.name || m.away != room.away);
                if changed && !i.r.same_profile() {
                    out.extend(i.r.set_me(&self.name, Some(&id), room.away, now));
                }
                id
            }
            None => {
                let id = new_room_id();
                out.extend(i.r.set_me(&self.name, Some(&id), room.away, now));
                // Airing and the heater of a machine that is away aren't this room's.
                let there = if room.away { RoomActivity { airing: false, space_heater: false, ..*act } } else { *act };
                for (g, v) in groups::of(room, there) {
                    out.extend(i.r.set(&room_key(&id, g), v, now));
                }
                i.synced = Some((room.clone(), *act));
                step.new_room = true;
                id
            }
        };
        // Edits made here since the last step: only the groups they touched.
        let mut came_back = false;
        if let Some((r0, a0)) = i.synced.take() {
            came_back = r0.away && !room.away;
            let away = room.away;
            for (g, v) in groups::changed((&r0, a0), (room, *act)) {
                if away && groups::SWITCHES.contains(&g) {
                    continue; // somewhere else, not in this room
                }
                if g == groups::SHAPE {
                    // Looked at again below: does what was learned still fit?
                    i.pending.insert(room_key(&room_id, g));
                }
                out.extend(i.r.set(&room_key(&room_id, g), v, now));
            }
        }
        // Back home: what goes on there counts again.
        if came_back {
            i.pending.extend(groups::SWITCHES.map(|g| room_key(&room_id, g)));
        }
        // What the others changed (and a whole room after moving into it).
        let changes = i.r.take_changes();
        if i.r.same_profile() && changes.groups.contains(&format!("machine/{me}")) {
            if !std::mem::replace(&mut i.warned, true) {
                tracing::warn!("fleet: another machine uses this one's profile (a copied HashHeater folder?)");
            }
            let room = my_room_keys(&i.r, &me); // the other one may have moved both
            i.pending.extend(room);
        }
        let prefix = format!("room/{room_id}/");
        let pending = std::mem::take(&mut i.pending);
        // Edits made here come back in the changes too: those are not news.
        let theirs = changes.groups.iter().filter(|k| i.r.saved().groups.get(*k).is_some_and(|g| g.at.by != me));
        let keys: std::collections::BTreeSet<String> = pending.iter().chain(theirs).cloned().collect();
        step.room_entries = changes.entries.iter().any(|e| e.room.as_deref() == Some(room_id.as_str()));
        let mut incoming: Vec<&str> = keys.iter().filter_map(|key| key.strip_prefix(&prefix)).collect();
        // Last, and again after a new description: what was learned holds for one only.
        let described = incoming.contains(&groups::SHAPE);
        if described || incoming.contains(&groups::LEARNED) {
            incoming.retain(|g| *g != groups::LEARNED);
            incoming.push(groups::LEARNED);
        }
        for g in incoming {
            if room.away && groups::SWITCHES.contains(&g) {
                continue;
            }
            let Some(v) = i.r.get(&room_key(&room_id, g)).cloned() else { continue };
            if g == groups::LEARNED && !described && room.learned.corrections > 0 && !groups::learned_fits(&v, room) {
                // From before this description: what was learned since stays,
                // and the others get it back.
                let own = groups::of(room, *act).into_iter().find(|(g, _)| *g == groups::LEARNED);
                out.extend(own.into_iter().flat_map(|(g, v)| i.r.set(&room_key(&room_id, g), v, now)));
                continue;
            }
            match groups::apply(g, &v, room, act) {
                Ok(true) => {
                    step.applied = true;
                    step.incoming.push((g.to_string(), v));
                }
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!("fleet: room group {g} not taken: {e}");
                    // An edit made elsewhere is undone for all, or this machine would stay
                    // different without a word. Not in a room just moved into (what is here
                    // is of another one), nor with a value the others couldn't take either.
                    let own = groups::of(room, *act).into_iter().find(|(own, _)| *own == g).map(|(_, v)| v);
                    let good = own.filter(|v| groups::apply(g, v, &mut room.clone(), &mut act.clone()).is_ok());
                    let key = room_key(&room_id, g);
                    if let Some(v) = good.filter(|_| !pending.contains(&key)) {
                        out.extend(i.r.set(&key, v, now));
                    }
                }
            }
        }
        i.synced = Some((room.clone(), *act));
        if beat {
            let t = i.r.tick(temp_c, heat_w, now);
            out.extend(t.out.clone());
            step.tick = Some(t);
        }
        if changes.save || i.r.take_changes().save {
            self.finish(i, out);
        } else {
            drop(i);
            self.send(out);
        }
        step
    }

    /// The history of this machine's room, (unix seconds, kind), for
    /// learning from corrections typed anywhere in the room.
    pub fn room_events(&self) -> Vec<(f64, String)> {
        let Ok(i) = self.inner.lock() else { return Vec::new() };
        let me = self.hub.id().to_string();
        let Some(room) = room_of(&i.r, &me) else {
            return Vec::new();
        };
        i.r.history()
            .into_iter()
            .filter(|e| e.room.as_deref() == Some(room.as_str()))
            .map(|e| (e.ms as f64 / 1000.0, e.kind.clone()))
            .collect()
    }

    /// This machine leaves the fleet: the others take it off their lists.
    /// Then [`RoomSync::forget`].
    pub fn leave(&self) {
        let Ok(mut i) = self.inner.lock() else { return };
        let now = Self::now(&mut i);
        let out = i.r.leave(now);
        i.left = true;
        drop(i);
        if !out.is_empty() {
            self.send(out);
            std::thread::sleep(TO_GO_OUT);
        }
    }

    /// Leaving the fleet: its rooms, people and history stay behind (the
    /// file is set aside), so another fleet doesn't get them.
    pub fn forget(&self) {
        let Ok(mut i) = self.inner.lock() else { return };
        // Set aside; if that fails, gone, but never loaded into the next fleet.
        if std::fs::rename(&self.path, self.path.with_extension("left.json")).is_err() {
            let _ = std::fs::remove_file(&self.path);
        }
        let now = Self::now(&mut i);
        i.r = Replica::new(self.hub.id(), &new_log_id(&self.log_id_path), Saved::default(), now);
        i.synced = None;
        i.pending.clear();
        i.weather = None;
        i.left = false;
    }

    /// The weather place, one for the whole fleet: publish an edit made
    /// here, or return the settings with the fleet's place taken in. On the
    /// first look the fleet's place wins over the one here.
    pub fn weather(&self, here: &WeatherConfig) -> Option<WeatherConfig> {
        let mut i = self.inner.lock().ok()?;
        let place = Location::of(here);
        let edited = match &i.weather {
            Some((last, _)) => *last != place,
            None => here.enabled && i.r.get(WEATHER_KEY).is_none(),
        };
        if edited {
            let value = serde_json::to_value(place).ok()?;
            let now = Self::now(&mut i);
            let out = i.r.set(WEATHER_KEY, value.clone(), now);
            i.weather = Some((place, Some(value)));
            self.finish(i, out);
            return None;
        }
        let fleet = i.r.get(WEATHER_KEY).cloned();
        if i.weather.as_ref().is_some_and(|(_, seen)| *seen == fleet) {
            return None;
        }
        let mut new = here.clone();
        if let Some(v) = &fleet {
            if let Err(e) = Location::apply(v, &mut new) {
                tracing::warn!("fleet: weather place not taken: {e}");
            }
        }
        i.weather = Some((Location::of(&new), fleet));

        (new != *here).then_some(new)
    }

    /// The fleet's rooms with who is in them and who leads, for the Rooms
    /// list.
    pub fn catalogue(&self) -> Catalogue {
        let Ok(mut i) = self.inner.lock() else { return Catalogue::default() };
        let now = Self::now(&mut i);
        let me = self.hub.id().to_string();
        let machines = i.r.machines();
        let mine = machines.iter().find(|(id, _)| *id == me).and_then(|(_, m)| m.room.clone());
        let rooms =
            i.r.rooms()
                .into_iter()
                .map(|(id, name)| {
                    let source = i.r.source(&id, now);
                    let roles = i.r.roles(&id);
                    let in_room = machines
                        .iter()
                        .filter(|(_, m)| m.room.as_deref() == Some(id.as_str()))
                        .map(|(mid, m)| CatalogueMachine {
                            id: mid.clone(),
                            name: m.name.clone(),
                            away: m.away,
                            main: roles.main.as_deref() == Some(mid.as_str()),
                            leads: source.as_ref() == Some(mid),
                            you: *mid == me,
                        })
                        .collect();
                    CatalogueRoom { mine: mine.as_deref() == Some(id.as_str()), id, name, machines: in_room }
                })
                .collect();
        Catalogue { rooms, linked: self.hub.links().into_iter().map(|l| l.id).collect() }
    }

    /// Make `machine` the main machine of `room` (whose temperature counts
    /// when it's there).
    pub fn set_main(&self, room: &str, machine: &str) -> bool {
        let Ok(mut i) = self.inner.lock() else { return false };
        if !i.r.machines().iter().any(|(id, m)| id == machine && m.room.as_deref() == Some(room)) {
            return false;
        }
        let now = Self::now(&mut i);
        let mut roles = i.r.roles(room);
        roles.main = Some(machine.to_string());
        roles.stand_ins.retain(|s| s != machine);
        let Ok(v) = serde_json::to_value(&roles) else { return false };
        let out = i.r.set(&room_key(room, "roles"), v, now);
        self.finish(i, out);
        true
    }

    /// Take a machine that won't come back off the fleet's lists. Not one
    /// that is linked: it would put itself back at once.
    pub fn forget_machine(&self, machine: &str) -> Result<(), String> {
        if machine == self.hub.id() || self.hub.is_linked(machine) {
            return Err("this machine is running; leave the fleet on it".into());
        }

        self.edit(|r, now| {
            let known = r.machines().iter().any(|(id, _)| id == machine);
            known.then(|| r.forget_machine(machine, now)).ok_or_else(|| "no such machine".into())
        })
    }

    /// Delete a room no machine is in.
    pub fn delete_room(&self, room: &str) -> Result<(), String> {
        self.edit(|r, now| {
            let known = r.rooms().iter().any(|(id, _)| id == room);
            if known {
                r.delete_room(room, now)
            } else {
                Err("no such room".into())
            }
        })
    }

    /// Change the replica, write it down and tell the others.
    fn edit(&self, change: impl FnOnce(&mut Replica, Now) -> Result<Out, String>) -> Result<(), String> {
        let mut i = self.inner.lock().map_err(|_| "internal error")?;
        let now = Self::now(&mut i);
        let out = change(&mut i.r, now)?;
        self.finish(i, out);

        Ok(())
    }

    /// All rooms of the fleet: (id, name).
    pub fn rooms(&self) -> Vec<(String, String)> {
        self.inner.lock().map(|i| i.r.rooms()).unwrap_or_default()
    }

    /// "Same room?": move this machine into `into`. The next step takes
    /// in that room.
    pub fn join_room(&self, into: &str) -> bool {
        let Ok(mut i) = self.inner.lock() else { return false };
        let now = Self::now(&mut i);
        let me = self.hub.id().to_string();
        let Some(from) = room_of(&i.r, &me) else {
            return false;
        };
        let out = i.r.merge_room(&from, into, now);
        let moved = room_of(&i.r, &me).as_deref() == Some(into);
        self.moved_into(i, into, out);
        moved
    }

    /// Move this machine into a new room: described like the one it was in,
    /// until somebody describes it, with nobody there. The old one stays.
    pub fn add_room(&self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("a new room needs a name".into());
        }
        let mut i = self.inner.lock().map_err(|_| "internal error")?;
        if i.r.rooms().iter().any(|(_, known)| known.trim().to_lowercase() == name.to_lowercase()) {
            return Err(format!("there is a room called {name} already"));
        }
        let Some((like, _)) = &i.synced else { return Err("not ready yet, try again in a few seconds".into()) };
        let room = RoomConfig { name: name.into(), learned: Default::default(), ..like.clone() };
        room.validate()?;
        let id = new_room_id();
        let now = Self::now(&mut i);
        let mut out = Vec::new();
        for (g, v) in groups::of(&room, RoomActivity::default()) {
            out.extend(i.r.set(&room_key(&id, g), v, now));
        }
        out.extend(i.r.set_me(&self.name, Some(&id), room.away, now));
        self.moved_into(i, &id, out);

        Ok(())
    }

    /// Takes the new room's groups in whole on the next step.
    fn moved_into(&self, mut i: std::sync::MutexGuard<'_, Inner>, room: &str, out: Out) {
        let prefix = format!("room/{room}/");
        let keys: Vec<String> = i.r.saved().groups.keys().filter(|k| k.starts_with(&prefix)).cloned().collect();
        i.pending.extend(keys);
        self.finish(i, out);
    }

    /// A 📍 correction was typed here (the own model was set to it).
    pub fn corrected(&self, estimated_c: f64, observed_c: f64) {
        let Ok(mut i) = self.inner.lock() else { return };
        let now = Self::now(&mut i);
        i.r.corrected(now);
        let room = room_of(&i.r, self.hub.id());
        let data = correction_data(estimated_c, observed_c, None);
        let out = i.r.log(CORRECTED, room.as_deref(), data, now);
        self.finish(i, out);
    }

    /// What happened in this room before the fleet, (unix seconds, kind,
    /// data), with the times it really happened. Without it the room would
    /// look never corrected and the next correction would teach too much.
    pub fn bring_history(&self, events: impl IntoIterator<Item = (i64, String, serde_json::Value)>) {
        let Some(room) = self.my_room() else { return };
        let Ok(mut i) = self.inner.lock() else { return };
        let now = Self::now(&mut i);
        let mut out = Vec::new();
        for (ts, kind, data) in events {
            let at = Now { utc_ms: ts.saturating_mul(1000).clamp(0, now.utc_ms), ..now };
            out.extend(i.r.log(&kind, Some(&room), data, at));
        }
        self.finish(i, out);
    }

    /// Something happened in the room here (airing, the heater…), for the
    /// shared history.
    pub fn log(&self, kind: &str) {
        let Ok(mut i) = self.inner.lock() else { return };
        let now = Self::now(&mut i);
        let room = room_of(&i.r, self.hub.id());
        let out = i.r.log(kind, room.as_deref(), serde_json::Value::Null, now);
        self.finish(i, out);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::fleet_link::tests::new_hub;
    pub(crate) use crate::fleet_link::tests::{serve, until};
    use crate::link::Password;

    pub(crate) fn hub(id: &str, p: &Password) -> (Arc<Hub>, PathBuf) {
        let (h, dir) = new_hub(id);
        h.use_password(p).unwrap();
        (h, dir)
    }

    #[test]
    fn the_clock_set_back_does_not_stop_time() {
        let hour = 3_600_000;
        let start = 10 * hour;

        let set_back = mono_after(start, start, start - hour);
        let a_second_later = mono_after(set_back, start - hour, start - hour + 1000);
        let after_sleep = mono_after(a_second_later, start - hour + 1000, start + 8 * hour);

        assert_eq!(set_back, start, "never back");
        assert_eq!(a_second_later, start + 1000, "and on from there at once");
        assert_eq!(after_sleep - a_second_later, 9 * hour - 1000, "sleep counts in full");
    }

    /// The id this machine's history entries are numbered under.
    fn log_id(sync: &RoomSync) -> String {
        sync.log("room.airing.start");
        sync.inner.lock().unwrap().r.saved().logs.keys().next().unwrap().clone()
    }

    #[test]
    fn leaving_a_fleet_starts_a_new_log_for_good() {
        let (h, dir) = hub("leaver", &Password::generate());
        let load = || RoomSync::new(h.clone(), dir.clone(), "leaver", "machine".into());
        let sync = load();
        let before = log_id(&sync);
        sync.inner.lock().map(|i| sync.save(&i)).unwrap();
        assert_eq!(log_id(&load()), before, "the same log after a restart");

        sync.forget();
        let after = log_id(&sync);

        assert_ne!(after, before);
        sync.inner.lock().map(|i| sync.save(&i)).unwrap();
        assert_eq!(log_id(&load()), after, "and still the new one after a restart");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn the_saved_rooms_are_for_this_user_only() {
        use std::os::unix::fs::PermissionsExt;
        let (h, dir) = hub("private", &Password::generate());
        let sync = RoomSync::new(h, dir.clone(), "private", "machine".into());

        sync.inner.lock().map(|i| sync.save(&i)).unwrap();

        let mode = std::fs::metadata(dir.join("fleet-sync.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn two_machines_share_one_room() {
        let p = Password::generate();
        let ((ha, da), (hb, db)) = (hub("a", &p), hub("b", &p));
        let (sa, sb) = (RoomSync::new(ha.clone(), da, "a", "A".into()), RoomSync::new(hb.clone(), db, "b", "B".into()));
        let addr = serve(hb.clone()).await;
        tokio::spawn(crate::fleet_link::dial(ha.clone(), addr));
        assert!(until(|| ha.is_linked("b") && hb.is_linked("a")).await);
        let (mut ra, mut aa) = (RoomConfig { name: "Pokoj".into(), ..Default::default() }, RoomActivity::default());
        let (mut rb, mut ab) = (RoomConfig { name: "Mac room".into(), ..Default::default() }, RoomActivity::default());
        sa.step(&mut ra, &mut aa, 20.0, 100.0, true);
        sb.step(&mut rb, &mut ab, 20.0, 10.0, true);
        // B sees A's room and moves into it: it takes A's description.
        assert!(until(|| sb.rooms().len() == 2).await, "{:?}", sb.rooms());
        let pokoj = sb.rooms().into_iter().find(|(_, n)| n == "Pokoj").unwrap().0;
        assert!(sb.join_room(&pokoj));
        sb.step(&mut rb, &mut ab, 20.0, 10.0, true);
        assert_eq!(rb.name, "Pokoj");
        // A changes the target and opens the window: B follows.
        ra.target_c = 22.5;
        aa.airing = true;
        sa.step(&mut ra, &mut aa, 20.0, 100.0, true);
        assert!(
            until(|| {
                sb.step(&mut rb, &mut ab, 20.0, 10.0, false);
                rb.target_c == 22.5 && ab.airing
            })
            .await
        );
        // And B's heat counts on A.
        assert!(
            until(|| {
                sb.step(&mut rb, &mut ab, 20.0, 10.0, true);
                sa.step(&mut ra, &mut aa, 20.0, 100.0, true).tick.is_some_and(|t| t.others_w == 10.0)
            })
            .await
        );
    }

    #[tokio::test]
    async fn a_late_goodbye_of_a_replaced_link_does_not_cut_the_new_one() {
        let p = Password::generate();
        let ((ha, da), (hb, db)) = (hub("a", &p), hub("b", &p));
        let (sa, sb) = (RoomSync::new(ha.clone(), da, "a", "A".into()), RoomSync::new(hb.clone(), db, "b", "B".into()));
        let addr = serve(hb.clone()).await;
        tokio::spawn(crate::fleet_link::dial(ha.clone(), addr));
        assert!(until(|| ha.is_linked("b") && hb.is_linked("a")).await);
        let (mut ra, mut aa) = (RoomConfig { name: "Office".into(), ..Default::default() }, RoomActivity::default());
        let (mut rb, mut ab) = (RoomConfig::default(), RoomActivity::default());
        sa.step(&mut ra, &mut aa, 20.0, 100.0, true);
        sb.step(&mut rb, &mut ab, 20.0, 10.0, true);
        assert!(until(|| sb.rooms().len() == 2).await);

        // The old link's "down" arrives after the new link's "up".
        ha.link_event("b");
        ra.name = "Study".into();
        sa.step(&mut ra, &mut aa, 20.0, 100.0, true);

        assert!(until(|| sb.rooms().iter().any(|(_, name)| name == "Study")).await, "{:?}", sb.rooms());
    }

    #[tokio::test]
    async fn closing_the_links_ends_them_and_keeps_the_password() {
        let p = Password::generate();
        let ((ha, _), (hb, _)) = (hub("a", &p), hub("b", &p));
        let addr = serve(hb.clone()).await;
        tokio::spawn(crate::fleet_link::dial(ha.clone(), addr));
        assert!(until(|| ha.is_linked("b") && hb.is_linked("a")).await);

        ha.close_links();

        assert!(until(|| !ha.is_linked("b") && !hb.is_linked("a")).await);
        assert!(ha.has_password());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn leaving_takes_this_machine_off_the_others_lists() {
        let p = Password::generate();
        let ((ha, da), (hb, db)) = (hub("a", &p), hub("b", &p));
        let (sa, sb) = (RoomSync::new(ha.clone(), da, "a", "A".into()), RoomSync::new(hb.clone(), db, "b", "B".into()));
        let addr = serve(hb.clone()).await;
        tokio::spawn(crate::fleet_link::dial(ha.clone(), addr));
        assert!(until(|| ha.is_linked("b") && hb.is_linked("a")).await);
        let (mut room, mut act) = (RoomConfig { name: "Pokoj".into(), ..Default::default() }, RoomActivity::default());
        sa.step(&mut room, &mut act, 20.0, 0.0, true);
        sb.step(&mut room, &mut act, 20.0, 0.0, true);
        let on_a = || sa.catalogue().rooms.iter().map(|r| r.machines.len()).sum::<usize>();
        assert!(until(|| on_a() == 2).await);
        assert!(sa.forget_machine("b").is_err() && sa.forget_machine("a").is_err(), "both run");

        hb.forget_password(|| {
            sb.leave();
            sb.step(&mut room, &mut act, 20.0, 0.0, true);
        })
        .unwrap();
        sb.forget();

        assert!(until(|| on_a() == 1).await, "{:?}", sa.catalogue());
        let empty = sa.catalogue().rooms.into_iter().find(|r| r.machines.is_empty()).unwrap().id;
        assert!(sa.delete_room(&sa.my_room().unwrap()).is_err(), "this machine is in it");
        sa.delete_room(&empty).unwrap();
        assert_eq!(sa.rooms().len(), 1);
        assert!(sa.delete_room(&empty).is_err() && sa.forget_machine("b").is_err(), "gone already");
    }

    #[test]
    fn a_machine_that_is_off_can_be_taken_off_the_list() {
        let (s, ..) = alone();
        s.step(&mut RoomConfig::default(), &mut RoomActivity::default(), 20.0, 0.0, true);
        s.edit(|r, now| Ok(r.set("machine/old", serde_json::json!({ "name": "Old", "room": room_of(r, "a") }), now)))
            .unwrap();
        assert_eq!(s.catalogue().rooms[0].machines.len(), 2);

        s.forget_machine("old").unwrap();

        assert_eq!(s.catalogue().rooms[0].machines.len(), 1);
    }

    /// One machine on its own, with a fleet password.
    fn alone() -> (Arc<RoomSync>, Arc<Hub>, PathBuf) {
        let (h, dir) = hub("a", &Password::generate());
        (RoomSync::new(h.clone(), dir.clone(), "a", "A".into()), h, dir)
    }

    #[test]
    fn an_edit_made_here_is_not_reported_as_taken_in() {
        let (s, ..) = alone();
        let (mut room, mut act) = (RoomConfig::default(), RoomActivity::default());
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        act.airing = true;
        room.target_c = 21.0;
        assert!(!s.step(&mut room, &mut act, 20.0, 0.0, false).applied);
    }

    #[test]
    fn after_a_restart_the_room_is_what_the_fleet_has() {
        let (s, h, dir) = alone();
        let (mut room, mut act) = (RoomConfig::default(), RoomActivity::default());
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        act.airing = true;
        room.target_c = 21.0;
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        // Restarted before the config was saved; airing isn't saved at all.
        let s = RoomSync::new(h, dir, "a", "A".into());
        let (mut room, mut act) = (RoomConfig::default(), RoomActivity::default());
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        assert_eq!((room.target_c, act.airing), (21.0, true), "the others still see these");
    }

    /// Set groups of this machine's room as another machine did meanwhile.
    pub(crate) fn others_set(s: &RoomSync, set: &[(&str, serde_json::Value)]) {
        let id = s.my_room().unwrap();
        let mut i = s.inner.lock().unwrap();
        let now = RoomSync::now(&mut i);
        for (g, v) in set {
            i.r.set(&room_key(&id, g), v.clone(), now);
            i.pending.insert(room_key(&id, g));
        }
    }

    /// Another machine makes its changes and greets this one.
    fn another_machine(s: &RoomSync, change: impl FnOnce(&mut Replica, Now)) {
        let mut i = s.inner.lock().unwrap();
        let now = RoomSync::now(&mut i);
        let mut other = Replica::new("other", "other-log", Saved::default(), now);
        change(&mut other, Now { utc_ms: now.utc_ms + 1000, ..now });
        i.r.connected("other");
        let greeting = other.connected("this");
        for (_, msg) in greeting.into_iter().chain(other.tick(24.0, 0.0, now).out) {
            i.r.receive("other", msg, now);
        }
    }

    /// The fleet's weather place is one no machine takes: each keeps its own.
    pub(crate) fn nobody_takes_the_weather(s: &RoomSync) {
        let mut i = s.inner.lock().unwrap();
        let now = RoomSync::now(&mut i);
        i.r.set(WEATHER_KEY, serde_json::Value::Null, now);
    }

    #[test]
    fn the_rooms_list_names_the_machine_that_is_followed() {
        let (s, ..) = alone();
        let (mut room, mut act) = (RoomConfig::default(), RoomActivity::default());
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        let id = s.my_room().unwrap();
        another_machine(&s, |other, now| {
            other.set_me("Other", Some(&id), false, now);
            other.corrected(now);
        });

        let leads = || {
            let machines = s.catalogue().rooms.remove(0).machines.into_iter();
            machines.filter(|m| m.leads).map(|m| m.name).collect::<Vec<_>>()
        };

        assert_eq!(leads(), ["Other"], "corrected last, though it joined last");
        assert_eq!(s.step(&mut room, &mut act, 20.0, 0.0, true).tick.unwrap().adopt_c, Some(24.0));
        assert_eq!(leads(), ["A"], "taken over by the first in the order");
    }

    /// The weather was switched on on a machine in `room`.
    pub(crate) fn others_turn_the_weather_on(s: &RoomSync, room: &str) {
        let on = serde_json::to_value(Location { on: true, latitude: 12.3, longitude: 45.6 }).unwrap();
        another_machine(s, |other, now| {
            other.set_me("Other", Some(room), false, now);
            other.set(WEATHER_KEY, on, now);
        });
    }

    #[test]
    fn the_switches_at_home_are_not_those_of_a_machine_that_is_away() {
        let (s, ..) = alone();
        let (mut room, mut act) = (RoomConfig::default(), RoomActivity::default());
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        let airing_at_home = || {
            let key = room_key(&s.my_room().unwrap(), groups::AIRING);
            s.inner.lock().unwrap().r.get(&key).cloned()
        };

        room.away = true;
        act.airing = true; // a window at work
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        assert_eq!(airing_at_home(), Some(false.into()));
        others_set(&s, &[(groups::HEATER, true.into()), (groups::TARGET, 23.0.into())]);
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        assert_eq!((act.space_heater, room.target_c), (false, 23.0), "the room's description still comes in");

        room.away = false;
        s.step(&mut room, &mut act, 20.0, 0.0, true);

        assert_eq!((act.airing, act.space_heater), (false, true), "back home: what goes on there");
        assert_eq!(airing_at_home(), Some(false.into()));
    }

    #[test]
    fn a_first_room_made_while_away_has_no_window_open_at_home() {
        let (s, ..) = alone();
        let mut room = RoomConfig { away: true, ..Default::default() };
        let mut act = RoomActivity { airing: true, space_heater: true, people: 2, cat: false };
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        assert!(act.airing, "still open where the machine is");

        room.away = false;
        s.step(&mut room, &mut act, 20.0, 0.0, true);

        assert_eq!(act, RoomActivity { airing: false, space_heater: false, people: 2, cat: false });
    }

    #[test]
    fn what_fits_the_description_is_not_lost_to_what_was_learned_before_it() {
        let (s, ..) = alone();
        let learned =
            |offset_c| hashheater_core::config::LearnedOffset { offset_c, corrections: 2, ..Default::default() };
        let (mut room, mut act) = (RoomConfig { learned: learned(1.5), ..Default::default() }, RoomActivity::default());
        s.step(&mut room, &mut act, 20.0, 0.0, true);

        // Corrected later on a machine that hadn't heard of this description.
        let old = RoomConfig { base_c: room.base_c - 4.0, learned: learned(-3.0), ..room.clone() };
        let learned_there = groups::of(&old, act).pop().unwrap();
        others_set(&s, &[learned_there]);
        s.step(&mut room, &mut act, 20.0, 0.0, true);

        assert_eq!(room.learned.offset_c, 1.5);
        let key = room_key(&s.my_room().unwrap(), groups::LEARNED);
        let shared = s.inner.lock().unwrap().r.get(&key).cloned().unwrap();
        assert_eq!(shared["offset_c"], 1.5, "and the others get it back");
    }

    /// A machine that runs with a copy of `s`'s profile put itself in `room`.
    fn a_copy_moves(s: &RoomSync, room: &str) {
        let mut i = s.inner.lock().unwrap();
        let now = RoomSync::now(&mut i);
        let mut copy = Replica::new("a", "log-copy", i.r.saved().clone(), now);
        copy.set(&room_key(room, groups::TARGET), 17.5.into(), now);
        copy.set_me("Copy", Some(room), false, now);
        i.r.connected("other");
        i.r.receive("other", Msg::Groups { groups: copy.saved().groups.clone() }, now);
    }

    #[test]
    fn a_machine_with_the_same_profile_is_not_undone_for_ever() {
        let (s, ..) = alone();
        let (mut room, mut act) = (RoomConfig::default(), RoomActivity::default());
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        let own = s.my_room();
        let named = || s.catalogue().rooms.into_iter().flat_map(|r| r.machines).map(|m| m.name).collect::<Vec<_>>();

        a_copy_moves(&s, "r-copy");
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        assert_eq!((s.my_room(), named()), (own, vec!["A".to_string()]), "it may be a restored backup: undone");

        a_copy_moves(&s, "r-copy");
        s.step(&mut room, &mut act, 20.0, 0.0, true);

        let record = s.inner.lock().unwrap().r.machines().remove(0).1;
        assert_eq!((record.name.as_str(), record.room.as_deref()), ("Copy", Some("r-copy")), "the other one's stands");
        assert_eq!(room.target_c, 17.5, "and its room is taken in whole");
    }

    #[test]
    fn a_new_description_comes_with_what_was_learned_against_it() {
        let (s, ..) = alone();
        let (mut room, mut act) = (RoomConfig::default(), RoomActivity::default());
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        let learned = hashheater_core::config::LearnedOffset { offset_c: 1.5, corrections: 2, ..Default::default() };
        let warmer = RoomConfig { base_c: room.base_c + 4.0, learned, ..room.clone() };
        let of_warmer: Vec<_> = groups::of(&warmer, act);

        others_set(&s, &of_warmer);
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        assert_eq!((room.base_c, room.learned.offset_c, room.learned.corrections), (warmer.base_c, 1.5, 2));

        // Described anew once more; what was learned doesn't fit it any more.
        let shape = groups::of(&RoomConfig { base_c: 12.0, ..room.clone() }, act);
        others_set(&s, &shape.into_iter().filter(|(g, _)| *g == groups::SHAPE).collect::<Vec<_>>());
        s.step(&mut room, &mut act, 20.0, 0.0, true);

        assert_eq!((room.base_c, room.learned.offset_c), (12.0, 0.0));
    }

    #[test]
    fn small_changes_add_up_over_a_restart() {
        let (s, h, dir) = alone();
        let learned = hashheater_core::config::LearnedOffset { offset_c: 1.5, corrections: 2, ..Default::default() };
        let (mut room, mut act) = (RoomConfig { learned, ..Default::default() }, RoomActivity::default());
        s.step(&mut room, &mut act, 20.0, 0.0, true);

        room.base_c += 0.4;
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        assert_eq!(room.learned.offset_c, 1.5, "still nearly the same room");
        let s = RoomSync::new(h, dir, "a", "A".into());
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        room.base_c += 0.4;
        s.step(&mut room, &mut act, 20.0, 0.0, true);

        assert_eq!(room.learned.offset_c, 0.0, "learned against another room by now");
    }

    #[test]
    fn a_closed_program_lets_go_of_its_room() {
        let (s, h, _) = alone();
        let watch = Arc::downgrade(&s);

        drop((s, h));

        assert!(watch.upgrade().is_none());
    }

    #[test]
    fn a_new_room_takes_only_a_name_every_machine_can_keep() {
        let (s, ..) = alone();
        s.step(&mut RoomConfig::default(), &mut RoomActivity::default(), 20.0, 0.0, true);
        let before = s.inner.lock().unwrap().r.saved().groups.clone();

        for name in ["", "  ", "At\ttic", &"x".repeat(41)] {
            assert!(s.add_room(name).is_err(), "{name:?}");
        }
        assert_eq!(s.inner.lock().unwrap().r.saved().groups, before, "nothing is written");
        assert!(s.add_room(&"x".repeat(40)).is_ok());
    }

    #[test]
    fn a_name_from_elsewhere_that_is_too_long_holds_nothing_up() {
        let (s, ..) = alone();
        let mut room = RoomConfig { name: "Office".into(), ..Default::default() };
        let mut act = RoomActivity::default();
        s.step(&mut room, &mut act, 20.0, 0.0, true);

        others_set(&s, &[(groups::NAME, "x".repeat(60).into()), (groups::TARGET, 24.0.into())]);
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        assert_eq!((room.name.as_str(), room.target_c), ("Office", 24.0));

        room.name = "Den".into();
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        assert_eq!(s.rooms()[0].1, "Den", "a new name here replaces it for all");
    }

    #[test]
    fn a_value_not_taken_here_is_not_left_with_the_others() {
        let (s, ..) = alone();
        let (mut room, mut act) = (RoomConfig::default(), RoomActivity::default());
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        let key = room_key(&s.my_room().unwrap(), groups::TARGET);

        another_machine(&s, |other, now| {
            other.set(&key, 900.0.into(), now);
        });
        s.step(&mut room, &mut act, 20.0, 0.0, true);

        assert_eq!(s.inner.lock().unwrap().r.get(&key), Some(&room.target_c.into()));
    }

    #[test]
    fn a_machine_with_a_bad_value_of_its_own_undoes_nothing() {
        let (s, ..) = alone();
        let (mut room, mut act) = (RoomConfig::default(), RoomActivity { people: 200, ..Default::default() });
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        let key = room_key(&s.my_room().unwrap(), groups::TARGET);

        another_machine(&s, |other, now| {
            other.set(&key, 24.0.into(), now);
        });
        s.step(&mut room, &mut act, 20.0, 0.0, true);

        assert_eq!(s.inner.lock().unwrap().r.get(&key), Some(&24.0.into()));
    }

    #[test]
    fn a_room_moved_into_keeps_what_this_machine_cannot_take() {
        let (s, ..) = alone();
        let (mut room, mut act) = (RoomConfig::default(), RoomActivity::default());
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        let long = "x".repeat(60);
        another_machine(&s, |other, now| {
            other.set(&room_key("other", groups::NAME), long.clone().into(), now);
        });
        s.step(&mut room, &mut act, 20.0, 0.0, true);

        assert!(s.join_room("other"));
        s.step(&mut room, &mut act, 20.0, 0.0, true);

        assert_eq!(s.rooms(), [("other".to_string(), long)], "not named after the room it came from");
    }

    #[test]
    fn a_new_room_brings_its_history_with_the_real_times() {
        let (s, h, dir) = alone();
        let (mut room, mut act) = (RoomConfig::default(), RoomActivity::default());
        assert!(s.step(&mut room, &mut act, 20.0, 0.0, true).new_room);
        let hour_ago = utc_ms() / 1000 - 3600;
        s.bring_history([(hour_ago, "room.observed".to_string(), serde_json::Value::Null)]);
        assert!(!s.step(&mut room, &mut act, 20.0, 0.0, true).new_room, "only once");
        let expected = vec![(hour_ago as f64, "room.observed".to_string())];
        assert_eq!(s.room_events(), expected);
        assert_eq!(RoomSync::new(h, dir, "a", "A".into()).room_events(), expected, "after a restart");
    }

    #[test]
    fn what_happened_is_written_down_before_the_others_hear_of_it() {
        let (s, h, dir) = alone();
        s.step(&mut RoomConfig::default(), &mut RoomActivity::default(), 20.0, 0.0, true);

        s.log("room.airing.start");

        // Ended right after. Its number given out twice, the others would drop the next entry.
        let again = RoomSync::new(h, dir, "a", "A".into());
        assert_eq!(again.room_events().len(), 1);
    }

    #[test]
    fn moving_rooms_works_while_the_others_are_off() {
        let (s, ..) = alone();
        let (mut room, mut act) = (RoomConfig::default(), RoomActivity::default());
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        {
            let mut i = s.inner.lock().unwrap();
            let now = RoomSync::now(&mut i);
            for (g, v) in groups::of(&RoomConfig { name: "Other".into(), ..Default::default() }, act) {
                i.r.set(&room_key("other", g), v, now);
            }
        }
        assert!(s.join_room("other"));
        assert_eq!(s.my_room().as_deref(), Some("other"));
    }

    #[test]
    fn the_catalogue_shows_rooms_and_the_main_machine() {
        let (s, ..) = alone();
        let (mut room, mut act) = (RoomConfig { name: "Pokoj".into(), ..Default::default() }, RoomActivity::default());
        s.step(&mut room, &mut act, 20.0, 0.0, true);
        let c = s.catalogue();
        assert_eq!(c.rooms.len(), 1);
        let r = &c.rooms[0];
        assert!(r.mine && r.name == "Pokoj");
        assert!(r.machines[0].you && r.machines[0].leads && !r.machines[0].main);
        assert!(s.set_main(&r.id, "a"));
        assert!(s.catalogue().rooms[0].machines[0].main);
        assert!(!s.set_main(&r.id, "nobody"));
    }
}
