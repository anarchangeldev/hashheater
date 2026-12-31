//! What the machines of one fleet share, and how it stays the same everywhere.
//!
//! Pure logic: no sockets, clock, files or randomness. The caller passes the
//! time in, delivers messages between members (in order, over an
//! authenticated link) and saves [`Saved`].
//!
//! Three parts:
//! 1. **Groups**: a map of small JSON values ("room/<id>/shape"), each with a
//!    [`Stamp`]. The latest stamp wins, so all copies end up equal without a
//!    leader. Groups this version doesn't know are kept and passed on.
//! 2. **Log**: what happened (airing, corrections, …). Every machine appends
//!    to its own numbered log; merging is a union, so nothing can conflict.
//!    Everyone gets everything and filters by room on their own.
//! 3. **Whose temperature counts**: every machine runs its own model. The
//!    others follow the *source*: a machine that has a trustworthy estimate,
//!    knows the newest correction, and comes first in the user's order.
//!
//! Workload, mining, wallets, keys and the guard never go through here.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

/// Room temperatures that are taken from another machine.
const TEMPS_C: std::ops::RangeInclusive<f64> = -30.0..=60.0;

/// No message for this long: the machine is gone.
pub const SILENT_MS: i64 = 20_000;
/// How long after a start or sleep the own estimate gives way to that of a
/// machine that kept running.
const GUESS_MS: i64 = 3_600_000;
/// Heat of a machine that went silent still counts for this long.
pub const HEAT_HOLD_MS: i64 = 60_000;
/// A longer pause between ticks means this machine was asleep.
pub const SLEEP_GAP_MS: i64 = 15_000;
/// How long log entries are kept.
pub const LOG_KEEP_MS: i64 = 90 * 86_400_000;

/// Entries per message. With `MAX_DATA` this keeps a message under 1 MB.
const BATCH: usize = 100;
const MAX_DATA: usize = 8 * 1024;
/// Groups per message, in bytes of their text (one more value may follow).
const GROUPS_BYTES: usize = 512 * 1024;
const MAX_KEY: usize = 200;
const MAX_VALUE: usize = 64 * 1024;
const MAX_GROUPS: usize = 5_000;
const MAX_LOGS: usize = 1_000;
/// 2100-01-01. A later stamp is garbage, not a clock that is a bit off.
const MAX_MS: i64 = 4_102_444_800_000;

/// When something was changed, and on which machine (breaks ties).
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Stamp {
    pub ms: i64,
    pub by: String,
}

impl Stamp {
    fn valid(&self) -> bool {
        (0..=MAX_MS).contains(&self.ms) && !self.by.is_empty() && self.by.len() <= 64
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub at: Stamp,
    pub value: Value,
}

pub type Groups = BTreeMap<String, Group>;

/// One thing that happened.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Position in its log, from 1.
    pub n: u64,
    pub ms: i64,
    /// Machine it happened on.
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub data: Value,
}

/// Everything the sender has of one log after `after`, up to `upto`.
/// Numbers missing in between were dropped for their age.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Batch {
    pub log: String,
    pub after: u64,
    pub upto: u64,
    pub entries: Vec<Entry>,
}

/// Sent every ~2 s to every connected member.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Beat {
    pub heat_w: f64,
    pub temp_c: f64,
    /// Newest correction this temperature already includes.
    pub correction: Stamp,
    /// False right after a start or sleep: the estimate is a guess.
    pub settled: bool,
    /// Settled only for want of another machine, not long after a start or
    /// sleep: one that kept running knows better. Older versions don't say.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guess: bool,
    /// The room this temperature is of. Older versions don't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Msg {
    /// Ends the greeting on a new link, both ways: the (last) groups, and
    /// a request for missing entries.
    Sync {
        groups: Groups,
        have: BTreeMap<String, u64>,
    },
    /// A request for missing entries only.
    Have {
        have: BTreeMap<String, u64>,
    },
    Groups {
        groups: Groups,
    },
    Log {
        batch: Batch,
    },
    Beat(Beat),
    /// Going away on purpose. `updating` is always false: older versions
    /// don't read the message without it.
    Bye {
        updating: bool,
    },
}

impl Msg {
    /// `None` for messages of a newer version, which are skipped.
    pub fn parse(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }
}

/// `utc_ms` orders edits; `mono_ms` measures silence and must keep counting
/// (or jump) while the machine sleeps.
#[derive(Debug, Clone, Copy)]
pub struct Now {
    pub mono_ms: i64,
    pub utc_ms: i64,
}

/// Which machine leads a room.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Roles {
    pub main: Option<String>,
    /// Who fills in, in this order. Machines not listed come after.
    pub stand_ins: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Machine {
    pub name: String,
    pub room: Option<String>,
    pub away: bool,
    pub joined_ms: i64,
}

/// Version of [`Saved`].
pub const SAVED_VERSION: u32 = 1;

/// What survives a restart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub version: u32,
    pub groups: Groups,
    pub logs: BTreeMap<String, Vec<Entry>>,
    /// Highest number seen per log; stays when old entries are dropped.
    pub have: BTreeMap<String, u64>,
    pub room: RoomState,
}

/// What this machine alone remembers about rooms. Not shared.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoomState {
    /// Newest correction the own estimate includes.
    pub correction: Stamp,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            version: SAVED_VERSION,
            groups: Groups::new(),
            logs: BTreeMap::new(),
            have: BTreeMap::new(),
            room: RoomState::default(),
        }
    }
}

impl Saved {
    /// Refuses the file of a newer version instead of losing part of it.
    pub fn parse(text: &str) -> Result<Self, String> {
        let s: Self = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if s.version > SAVED_VERSION {
            return Err(format!("saved by a newer version (format {})", s.version));
        }
        Ok(s)
    }
}

/// What changed since [`Replica::take_changes`] was last called, by an edit
/// here or by a message.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Changes {
    /// Keys of the groups that changed.
    pub groups: BTreeSet<String>,
    pub entries: Vec<Entry>,
    /// Anything in [`Saved`] changed.
    pub save: bool,
}

/// Messages to send: (member, message).
pub type Out = Vec<(String, Msg)>;

#[derive(Debug, Default)]
struct Peer {
    beat: Option<(Beat, i64)>,
    /// Still linked and not said goodbye.
    here: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tick {
    pub out: Out,
    /// Machine whose temperature counts (maybe this one).
    pub source: String,
    /// Set the own model to this temperature (another machine leads).
    pub adopt_c: Option<f64>,
    /// Heat of the other machines in this room, W.
    pub others_w: f64,
    /// Machines of this room without data, for "No data from X".
    pub silent: Vec<String>,
}

pub struct Replica {
    me: String,
    /// Random per database: a restored or cloned one must not reuse numbers.
    log_id: String,
    s: Saved,
    peers: BTreeMap<String, Peer>,
    settled: bool,
    guess: bool,
    awake_since: i64,
    last_tick: i64,
    /// An edit of this machine's record that came back in its own name, but
    /// wasn't made here, was undone: from before a backup was restored.
    undone: bool,
    /// See [`Replica::same_profile`].
    same_profile: bool,
    changes: Changes,
}

pub fn room_key(room: &str, group: &str) -> String {
    format!("room/{room}/{group}")
}

fn machine_key(id: &str) -> String {
    format!("machine/{id}")
}

/// "room/<id>/<group>" → (id, group)
fn split_room(key: &str) -> Option<(&str, &str)> {
    key.strip_prefix("room/")?.split_once('/')
}

impl Replica {
    pub fn new(me: &str, log_id: &str, saved: Saved, now: Now) -> Self {
        Self {
            me: me.into(),
            log_id: log_id.into(),
            s: saved,
            peers: BTreeMap::new(),
            settled: false,
            guess: true,
            awake_since: now.mono_ms,
            last_tick: now.mono_ms,
            undone: false,
            same_profile: false,
            changes: Changes::default(),
        }
    }

    /// Ask after every call, then apply, store and save what it says.
    pub fn take_changes(&mut self) -> Changes {
        std::mem::take(&mut self.changes)
    }

    pub fn saved(&self) -> &Saved {
        &self.s
    }

    // ------------------------------------------------------------ groups

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.s.groups.get(key).map(|g| &g.value)
    }

    /// An edit made on this machine, always the newest. Ignored when it is
    /// larger than the others would accept.
    pub fn set(&mut self, key: &str, value: Value, now: Now) -> Out {
        if self.get(key) == Some(&value) || !self.fits(key, &value) {
            return Vec::new();
        }
        let after = self.s.groups.get(key).map_or(0, |g| g.at.ms + 1);
        let group = Group { at: Stamp { ms: now.utc_ms.max(after), by: self.me.clone() }, value };
        self.s.groups.insert(key.into(), group.clone());
        self.group_changed(key);
        self.to_all(Msg::Groups { groups: [(key.to_string(), group)].into() }, None)
    }

    fn fits(&self, key: &str, value: &Value) -> bool {
        key.len() <= MAX_KEY
            && value.to_string().len() <= MAX_VALUE
            && (self.s.groups.contains_key(key) || self.s.groups.len() < MAX_GROUPS)
    }

    fn group_changed(&mut self, key: &str) {
        self.changes.groups.insert(key.into());
        self.changes.save = true;
    }

    /// Merge groups from another machine; returns what was news.
    fn merge(&mut self, groups: Groups) -> Groups {
        let mut news = Groups::new();
        for (key, g) in groups {
            let old = self.s.groups.get(&key);
            if !g.at.valid() || !self.fits(&key, &g.value) || old.is_some_and(|o| o.at >= g.at) {
                continue;
            }
            self.s.groups.insert(key.clone(), g.clone());
            self.group_changed(&key);
            news.insert(key, g);
        }
        news
    }

    // ------------------------------------------------------------ rooms and machines

    /// All rooms of the fleet: (id, name). A deleted one with a machine in it
    /// is there again: the machine was off, or moved in meanwhile.
    pub fn rooms(&self) -> Vec<(String, String)> {
        let mut last: BTreeMap<&str, (&Stamp, Option<&Stamp>)> = BTreeMap::new();
        for (key, g) in &self.s.groups {
            let Some((id, group)) = split_room(key) else { continue };
            let e = last.entry(id).or_insert((&g.at, None));
            if group == "deleted" {
                e.1 = Some(&g.at);
            } else if g.at > *e.0 || e.1 == Some(e.0) {
                e.0 = &g.at;
            }
        }
        let used: BTreeSet<String> = self.machines().into_iter().filter_map(|(_, m)| m.room).collect();
        last.into_iter()
            .filter(|(id, (edited, deleted))| deleted.is_none_or(|d| d < *edited) || used.contains(*id))
            .filter_map(|(id, _)| Some((id.to_string(), self.get(&room_key(id, "name"))?.as_str()?.to_string())))
            .collect()
    }

    /// Fails while a machine is in the room. A later edit brings it back.
    pub fn delete_room(&mut self, room: &str, now: Now) -> Result<Out, String> {
        if let Some((_, m)) = self.machines().into_iter().find(|(_, m)| m.room.as_deref() == Some(room)) {
            return Err(format!("{} is in this room", m.name));
        }
        let newest = self.s.groups.iter().filter(|(k, _)| split_room(k).is_some_and(|(id, _)| id == room));
        let after = newest.map(|(_, g)| g.at.ms + 1).max().unwrap_or(0);
        // The time itself is the value, so deleting again is a new edit.
        let ms = now.utc_ms.max(after);
        Ok(self.set(&room_key(room, "deleted"), json!(ms), Now { utc_ms: ms, ..now }))
    }

    /// "Same room?": this machine leaves its own description for the one the
    /// fleet has. The old room goes unless another machine is still in it.
    pub fn merge_room(&mut self, from: &str, into: &str, now: Now) -> Out {
        if from == into || !self.rooms().iter().any(|(id, _)| id == into) {
            return Vec::new();
        }
        let me = self.machine(&self.me);
        let mut out = self.set_me(&me.name, Some(into), me.away, now);
        out.extend(self.delete_room(from, now).unwrap_or_default());
        out
    }

    pub fn machines(&self) -> Vec<(String, Machine)> {
        self.s
            .groups
            .iter()
            .filter_map(|(k, g)| {
                let id = k.strip_prefix("machine/")?;
                let m = serde_json::from_value::<Option<Machine>>(g.value.clone()).ok()??;
                Some((id.to_string(), m))
            })
            .collect()
    }

    fn machine(&self, id: &str) -> Machine {
        self.get(&machine_key(id)).and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default()
    }

    /// This machine's name, room and away switch.
    pub fn set_me(&mut self, name: &str, room: Option<&str>, away: bool, now: Now) -> Out {
        let old = self.machine(&self.me);
        if old.room.as_deref() != room || old.away != away {
            self.moved(now);
        }
        let joined_ms = if old.joined_ms > 0 { old.joined_ms } else { now.utc_ms };
        let m = Machine { name: name.into(), room: room.map(Into::into), away, joined_ms };
        self.set(&machine_key(&self.me.clone()), json!(m), now)
    }

    /// Another room's temperature means nothing here.
    fn moved(&mut self, now: Now) {
        self.start_over(now);
        self.s.room.correction = Stamp::default();
        self.changes.save = true;
    }

    /// Another running machine uses this one's profile (a copied folder): both
    /// write the same record, and here the other one's edits of it stand.
    pub fn same_profile(&self) -> bool {
        self.same_profile
    }

    /// This machine is in the fleet no more: off the list everywhere.
    pub fn leave(&mut self, now: Now) -> Out {
        let mut out = self.set(&machine_key(&self.me.clone()), Value::Null, now);
        out.extend(self.goodbye());
        out
    }

    /// Take a machine off the list. If it still runs, it puts itself back.
    pub fn forget_machine(&mut self, id: &str, now: Now) -> Out {
        if id == self.me {
            return Vec::new();
        }
        self.peers.remove(id);
        self.set(&machine_key(id), Value::Null, now)
    }

    pub fn roles(&self, room: &str) -> Roles {
        self.get(&room_key(room, "roles")).and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default()
    }

    /// Machines of a room (not the away ones), in the order they lead.
    pub fn order(&self, room: &str) -> Vec<String> {
        let roles = self.roles(room);
        let mut v: Vec<_> =
            self.machines().into_iter().filter(|(_, m)| !m.away && m.room.as_deref() == Some(room)).collect();
        v.sort_by_key(|(id, m)| {
            let place = if roles.main.as_ref() == Some(id) {
                0
            } else {
                roles.stand_ins.iter().position(|s| s == id).map_or(usize::MAX, |p| p + 1)
            };
            (place, m.joined_ms, id.clone())
        });
        v.into_iter().map(|(id, _)| id).collect()
    }

    // ------------------------------------------------------------ log

    /// Something happened on this machine. Ignored when `data` is larger than
    /// the others would accept.
    pub fn log(&mut self, kind: &str, room: Option<&str>, data: Value, now: Now) -> Out {
        if data.to_string().len() > MAX_DATA {
            return Vec::new();
        }
        let have = self.s.have.get(&self.log_id).copied().unwrap_or(0);
        let Some(n) = have.checked_add(1) else { return Vec::new() };
        let e = Entry { n, ms: now.utc_ms, by: self.me.clone(), room: room.map(Into::into), kind: kind.into(), data };
        self.s.have.insert(self.log_id.clone(), n);
        self.s.logs.entry(self.log_id.clone()).or_default().push(e.clone());
        self.changes.entries.push(e.clone());
        self.changes.save = true;
        self.to_all(
            Msg::Log { batch: Batch { log: self.log_id.clone(), after: n - 1, upto: n, entries: vec![e] } },
            None,
        )
    }

    /// All entries of all machines, oldest first.
    pub fn history(&self) -> Vec<&Entry> {
        let mut v: Vec<_> = self.s.logs.values().flatten().collect();
        v.sort_by_key(|e| (e.ms, &e.by, e.n));
        v
    }

    fn missing_for(&self, theirs: &BTreeMap<String, u64>) -> Vec<Msg> {
        let mut out = Vec::new();
        for (log, &have) in &self.s.have {
            let mut after = theirs.get(log).copied().unwrap_or(0);
            if have <= after {
                continue;
            }
            let new: Vec<_> = self.s.logs.get(log).into_iter().flatten().filter(|e| e.n > after).cloned().collect();
            let mut chunks = new.chunks(BATCH).peekable();
            if chunks.peek().is_none() {
                out.push(Msg::Log { batch: Batch { log: log.clone(), after, upto: have, entries: Vec::new() } });
            }
            while let Some(c) = chunks.next() {
                let upto = if chunks.peek().is_some() { c[c.len() - 1].n } else { have };
                out.push(Msg::Log { batch: Batch { log: log.clone(), after, upto, entries: c.to_vec() } });
                after = upto;
            }
        }
        out
    }

    // ------------------------------------------------------------ links

    /// A link to `peer` is up.
    pub fn connected(&mut self, peer: &str) -> Out {
        if peer == self.me {
            return Vec::new();
        }
        self.peers.entry(peer.into()).or_default().here = true;
        self.greeting().into_iter().map(|m| (peer.into(), m)).collect()
    }

    pub fn disconnected(&mut self, peer: &str) {
        if let Some(p) = self.peers.get_mut(peer) {
            p.here = false;
        }
    }

    pub fn goodbye(&self) -> Out {
        self.to_all(Msg::Bye { updating: false }, None)
    }

    /// All groups in messages of a bounded size; the last one also asks for
    /// missing entries.
    fn greeting(&self) -> Vec<Msg> {
        let (mut out, mut groups, mut bytes) = (Vec::new(), Groups::new(), 0);
        for (key, g) in &self.s.groups {
            if bytes >= GROUPS_BYTES {
                out.push(Msg::Groups { groups: std::mem::take(&mut groups) });
                bytes = 0;
            }
            bytes += key.len() + g.value.to_string().len() + 150; // stamp and punctuation
            groups.insert(key.clone(), g.clone());
        }
        out.push(Msg::Sync { groups, have: self.s.have.clone() });
        out
    }

    fn entries_for(&self, peer: &str, theirs: &BTreeMap<String, u64>) -> Out {
        self.missing_for(theirs).into_iter().map(|m| (peer.to_string(), m)).collect()
    }

    fn to_all(&self, msg: Msg, except: Option<&str>) -> Out {
        self.peers
            .iter()
            .filter(|(id, p)| p.here && Some(id.as_str()) != except)
            .map(|(id, _)| (id.clone(), msg.clone()))
            .collect()
    }

    pub fn receive(&mut self, from: &str, msg: Msg, now: Now) -> Out {
        if !self.peers.get(from).is_some_and(|p| p.here) {
            return Vec::new();
        }
        match msg {
            Msg::Sync { groups, have } => {
                let mut out = self.take_groups(from, groups, now);
                out.extend(self.entries_for(from, &have));
                out
            }
            Msg::Have { have } => self.entries_for(from, &have),
            Msg::Groups { groups } => self.take_groups(from, groups, now),
            Msg::Log { batch } => self.take_batch(from, batch),
            Msg::Beat(b) => {
                let ok = (0.0..=20_000.0).contains(&b.heat_w) && TEMPS_C.contains(&b.temp_c);
                if ok && (b.correction == Stamp::default() || b.correction.valid()) {
                    self.peers.entry(from.into()).or_default().beat = Some((b, now.mono_ms));
                }
                Vec::new()
            }
            Msg::Bye { .. } => {
                if let Some(p) = self.peers.get_mut(from) {
                    *p = Peer::default();
                }
                Vec::new()
            }
        }
    }

    fn take_groups(&mut self, from: &str, groups: Groups, now: Now) -> Out {
        let mine = machine_key(&self.me);
        let before = self.get(&mine).cloned();
        let was = self.machine(&self.me);
        let news = self.merge(groups);
        let mut out = Vec::new();
        if !news.is_empty() {
            out = self.to_all(Msg::Groups { groups: news.clone() }, Some(from));
        }
        // Only this machine knows where it is: undo others' edits of it.
        if let (Some(g), Some(v)) = (news.get(&mine).filter(|g| Some(&g.value) != before.as_ref()), &before) {
            let in_my_name = g.at.by == self.me && !g.value.is_null();
            // Again, after one was undone: not the past, but a machine that
            // runs with the same profile and undoes too. One has to stop.
            self.same_profile |= in_my_name && self.undone;
            self.undone |= in_my_name;
            if !(in_my_name && self.same_profile) {
                out.extend(self.set(&mine, v.clone(), now));
            } else if self.machine(&self.me).room != was.room {
                self.moved(now);
            }
        }
        out
    }

    fn take_batch(&mut self, from: &str, mut b: Batch) -> Out {
        let have = self.s.have.get(&b.log).copied().unwrap_or(0);
        if b.log.is_empty() || b.log.len() > 64 || (have == 0 && self.s.have.len() >= MAX_LOGS) || b.upto <= have {
            return Vec::new();
        }
        if b.after > have {
            // Something is missing in between: ask again from what we have.
            return vec![(from.into(), Msg::Have { have: self.s.have.clone() })];
        }
        b.entries.retain(|e| {
            e.n > have
                && e.n <= b.upto
                && (0..=MAX_MS).contains(&e.ms)
                && e.by.len() <= 64
                && e.kind.len() <= 64
                && e.room.as_ref().is_none_or(|r| r.len() <= 64)
                && e.data.to_string().len() <= MAX_DATA
        });
        b.entries.sort_by_key(|e| e.n);
        b.entries.dedup_by_key(|e| e.n);
        b.after = have;
        self.s.have.insert(b.log.clone(), b.upto);
        self.s.logs.entry(b.log.clone()).or_default().extend(b.entries.iter().cloned());
        self.changes.entries.extend(b.entries.iter().cloned());
        self.changes.save = true;
        self.to_all(Msg::Log { batch: b }, Some(from))
    }

    // ------------------------------------------------------------ temperature

    /// The user typed the real temperature here; the own model was set to it.
    pub fn corrected(&mut self, now: Now) {
        let newest = self.peers.values().filter_map(|p| p.beat.as_ref()).map(|(b, _)| b.correction.ms);
        let after = newest.chain([self.s.room.correction.ms]).max().unwrap_or(0) + 1;
        self.s.room.correction = Stamp { ms: now.utc_ms.max(after), by: self.me.clone() };
        self.changes.save = true;
        self.settled = true;
        self.guess = false;
    }

    /// The own estimate is old or of another room: ask the others first.
    fn start_over(&mut self, now: Now) {
        self.settled = false;
        self.guess = true;
        self.awake_since = now.mono_ms;
    }

    /// The last beat of another machine, if it is there now.
    fn heard(&self, id: &str, now: Now) -> Option<&Beat> {
        let (beat, at) = self.peers.get(id).filter(|p| p.here)?.beat.as_ref()?;

        (now.mono_ms - at <= SILENT_MS).then_some(beat)
    }

    /// The machine whose temperature counts in `room`, as seen from here.
    pub fn source(&self, room: &str, now: Now) -> Option<String> {
        let order = self.order(room);
        let ranked = order.iter().enumerate().filter_map(|(place, id)| {
            let (settled, guess, correction) = if *id == self.me {
                (self.settled, self.guess, &self.s.room.correction)
            } else {
                // Just moved in, it may have spoken last of the room it was in.
                let here = |b: &&Beat| b.room.as_deref().is_none_or(|r| r == room);
                self.heard(id, now).filter(here).map(|b| (b.settled, b.guess, &b.correction))?
            };
            // Newest correction first, then who kept running, then the user's order.
            settled.then_some(((correction, !guess, Reverse(place)), id))
        });
        // With nobody to go by, the own estimate is the best there is.
        ranked.max().map(|(_, id)| id).or_else(|| order.iter().find(|id| **id == self.me)).cloned()
    }

    /// Call every ~2 s with the own model's temperature and heat.
    pub fn tick(&mut self, temp_c: f64, heat_w: f64, now: Now) -> Tick {
        if now.mono_ms - self.last_tick > SLEEP_GAP_MS {
            self.start_over(now);
        }
        self.last_tick = now.mono_ms;
        let me = self.machine(&self.me);
        let room = me.room.filter(|_| !me.away);
        let order = room.as_deref().map(|r| self.order(r)).unwrap_or_default();

        let mut others_w = 0.0;
        let mut silent = Vec::new();
        for id in order.iter().filter(|id| **id != self.me) {
            if let Some((b, at)) = self.peers.get(id).and_then(|p| p.beat.as_ref()) {
                others_w += if now.mono_ms - at <= HEAT_HOLD_MS { b.heat_w } else { 0.0 };
            }
            if self.heard(id, now).is_none() {
                silent.push(id.clone());
            }
        }

        let source = room.as_ref().and_then(|r| self.source(r, now)).unwrap_or_else(|| self.me.clone());
        let followed = self.heard(&source, now).cloned(); // none when it's this machine
        let adopt_c = followed.as_ref().map(|b| b.temp_c);
        let awake_ms = now.mono_ms - self.awake_since;
        if let Some(b) = followed {
            self.changes.save |= self.s.room.correction != b.correction;
            self.s.room.correction = b.correction;
            self.settled = true;
            self.guess = b.guess;
        } else {
            // Nobody to learn from: the own estimate is the best there is.
            self.settled |= awake_ms >= SILENT_MS;
            self.guess &= awake_ms < GUESS_MS;
        }

        self.drop_old(now);
        let beat = Beat {
            heat_w,
            // The others drop a beat out of range, and this machine's heat with it.
            temp_c: adopt_c.unwrap_or(temp_c).clamp(*TEMPS_C.start(), *TEMPS_C.end()),
            correction: self.s.room.correction.clone(),
            // Away, it says nothing about the room it will come back to.
            settled: self.settled && room.is_some(),
            guess: self.guess,
            room,
        };
        Tick { out: self.to_all(Msg::Beat(beat), None), source, adopt_c, others_w, silent }
    }

    fn drop_old(&mut self, now: Now) {
        let limit = now.utc_ms - LOG_KEEP_MS;
        for l in self.s.logs.values_mut() {
            if l.first().is_some_and(|e| e.ms < limit) {
                l.retain(|e| e.ms >= limit);
                self.changes.save = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    const T0: i64 = 1_800_000_000_000;

    #[test]
    fn a_very_hot_estimate_still_brings_its_heat() {
        let now = Now { mono_ms: T0, utc_ms: T0 };
        let mut hot = Replica::new("hot", "log", Saved::default(), now);
        hot.set_me("Hot", Some("r"), false, now);
        hot.connected("other");

        let sent = hot.tick(62.9, 750.0, now).out;

        let beat = sent.iter().find_map(|(_, m)| if let Msg::Beat(b) = m { Some(b) } else { None }).unwrap();
        assert_eq!((beat.temp_c, beat.heat_w), (60.0, 750.0), "the others drop a beat out of range whole");
    }

    /// Small deterministic generator, so a failing seed can be replayed.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self, n: u64) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) % n
        }
    }

    struct Node {
        f: Replica,
        id: String,
        temp: f64,
        heat: f64,
        clock_off: i64,
        up: bool,
        last: Option<Tick>,
    }

    /// Machines with links that can be cut. Cutting a link loses what is on it.
    struct Net {
        nodes: Vec<Node>,
        links: BTreeSet<(usize, usize)>,
        wire: BTreeMap<(usize, usize), VecDeque<Msg>>,
        t: i64,
    }

    impl Net {
        fn new(n: usize) -> Self {
            let mut net = Net { nodes: vec![], links: BTreeSet::new(), wire: BTreeMap::new(), t: 0 };
            for i in 0..n {
                let id = format!("m{i}");
                let now = Now { mono_ms: 0, utc_ms: T0 + i as i64 };
                let mut f = Replica::new(&id, &format!("log-{id}"), Saved::default(), now);
                f.set_me(&format!("Machine {i}"), Some("r1"), false, now);
                if i == 0 {
                    f.set(&room_key("r1", "name"), json!("Office"), now);
                    f.set(&room_key("r1", "roles"), json!(Roles { main: Some("m0".into()), stand_ins: vec![] }), now);
                }
                net.nodes.push(Node { f, id, temp: 18.0 + i as f64, heat: 100.0, clock_off: 0, up: true, last: None });
            }
            net
        }
        fn now(&self, i: usize) -> Now {
            Now { mono_ms: self.t, utc_ms: T0 + 1000 + self.t + self.nodes[i].clock_off }
        }
        fn send(&mut self, from: usize, out: Out) {
            for (to, msg) in out {
                let j = self.nodes.iter().position(|n| n.id == to).unwrap();
                if self.links.contains(&(from.min(j), from.max(j))) {
                    // Through text, as on a real link.
                    let text = serde_json::to_string(&msg).unwrap();
                    assert!(text.len() < 1_000_000, "a message of {} bytes", text.len());
                    let msg = Msg::parse(&text).expect("round trip");
                    self.wire.entry((from, j)).or_default().push_back(msg);
                }
            }
        }
        fn link(&mut self, a: usize, b: usize) {
            let (a, b) = (a.min(b), a.max(b));
            if a != b && self.nodes[a].up && self.nodes[b].up && self.links.insert((a, b)) {
                for (x, y) in [(a, b), (b, a)] {
                    let id = self.nodes[y].id.clone();
                    let out = self.nodes[x].f.connected(&id);
                    self.send(x, out);
                }
            }
        }
        fn cut(&mut self, a: usize, b: usize) {
            let (a, b) = (a.min(b), a.max(b));
            if self.links.remove(&(a, b)) {
                for (x, y) in [(a, b), (b, a)] {
                    self.wire.remove(&(x, y));
                    let id = self.nodes[y].id.clone();
                    self.nodes[x].f.disconnected(&id);
                }
            }
        }
        fn link_all(&mut self) {
            for a in 0..self.nodes.len() {
                for b in a + 1..self.nodes.len() {
                    self.link(a, b);
                }
            }
        }
        fn deliver(&mut self) {
            for _ in 0..100_000 {
                let Some(k) = self.wire.iter().find(|(_, q)| !q.is_empty()).map(|(k, _)| *k) else { return };
                let msg = self.wire.get_mut(&k).unwrap().pop_front().unwrap();
                let (from, now) = (self.nodes[k.0].id.clone(), self.now(k.1));
                let out = self.nodes[k.1].f.receive(&from, msg, now);
                self.send(k.1, out);
            }
            panic!("messages never stop");
        }
        fn step(&mut self, ms: i64) {
            self.t += ms;
            for i in 0..self.nodes.len() {
                if self.nodes[i].up {
                    let now = self.now(i);
                    let n = &mut self.nodes[i];
                    let tick = n.f.tick(n.temp, n.heat, now);
                    n.temp = tick.adopt_c.unwrap_or(n.temp);
                    n.last = Some(tick.clone());
                    self.send(i, tick.out);
                }
            }
            self.deliver();
        }
        fn run(&mut self, seconds: i64) {
            for _ in 0..seconds / 2 {
                self.step(2000);
            }
        }
        fn act<R>(&mut self, i: usize, f: impl FnOnce(&mut Replica, Now) -> (Out, R)) -> R {
            let now = self.now(i);
            let (out, r) = f(&mut self.nodes[i].f, now);
            self.send(i, out);
            r
        }
        fn set(&mut self, i: usize, key: &str, v: Value) {
            self.act(i, |f, now| (f.set(key, v, now), ()));
        }
        fn log(&mut self, i: usize, kind: &str) {
            self.act(i, |f, now| (f.log(kind, Some("r1"), Value::Null, now), ()));
        }
        fn correct(&mut self, i: usize, c: f64) {
            self.nodes[i].temp = c;
            self.act(i, |f, now| (Vec::new(), f.corrected(now)));
        }
        fn stop(&mut self, i: usize) {
            for j in 0..self.nodes.len() {
                self.cut(i, j);
            }
            self.nodes[i].up = false;
        }
        fn start(&mut self, i: usize, saved: Saved, log: &str, temp: f64) {
            let now = self.now(i);
            let n = &mut self.nodes[i];
            n.f = Replica::new(&n.id, log, saved, now);
            n.temp = temp;
            n.up = true;
        }
        fn source(&self, i: usize) -> &str {
            &self.nodes[i].last.as_ref().unwrap().source
        }
        fn assert_same(&self) {
            let a = &self.nodes[0].f.s;
            for n in &self.nodes[1..] {
                assert_eq!(a.groups, n.f.s.groups, "groups of {}", n.id);
                assert_eq!(a.have, n.f.s.have, "log marks of {}", n.id);
                assert_eq!(a.logs, n.f.s.logs, "logs of {}", n.id);
            }
        }
    }

    fn joined(n: usize) -> Net {
        let mut net = Net::new(n);
        net.link_all();
        net.run(60);
        net
    }

    #[test]
    fn a_machine_that_moves_in_leaves_its_old_rooms_temperature_behind() {
        let mut net = joined(3);
        net.act(2, |f, now| (f.set_me("Machine 2", Some("r2"), false, now), ()));
        net.run(20);
        net.correct(0, 25.0);
        net.run(4);
        net.correct(2, 12.0); // the newest correction, but of another room
        net.run(4);

        net.act(2, |f, now| (f.set_me("Machine 2", Some("r1"), false, now), ()));
        net.deliver(); // they know it is here before it says how warm it is here
        net.run(20);

        assert_eq!([0, 1, 2].map(|i| net.nodes[i].temp), [25.0; 3]);
    }

    #[test]
    fn a_machine_that_comes_home_leaves_the_temperature_from_outside_behind() {
        let mut net = joined(3);
        net.act(0, |f, now| (f.set_me("Machine 0", Some("r1"), true, now), ()));
        net.run(GUESS_MS / 1000 + 60);
        let at_home = net.nodes[1].temp;
        net.nodes[0].temp = 5.0;
        net.run(4);

        net.act(0, |f, now| (f.set_me("Machine 0", Some("r1"), false, now), ()));
        net.deliver();
        net.step(2000);

        assert_eq!([0, 1, 2].map(|i| net.nodes[i].temp), [at_home; 3], "not even for a moment");
    }

    #[test]
    fn everyone_shows_the_main_machines_temperature() {
        let net = joined(3);
        for i in 0..3 {
            assert_eq!(net.source(i), "m0");
            assert_eq!(net.nodes[i].temp, net.nodes[0].temp);
            assert_eq!(net.nodes[i].last.as_ref().unwrap().others_w, 200.0);
        }
        net.assert_same();
    }

    #[test]
    fn stand_ins_follow_the_chosen_order() {
        let mut net = joined(3);
        net.set(1, &room_key("r1", "roles"), json!({"main": "m0", "stand_ins": ["m2", "m1"]}));
        net.run(4);
        net.stop(0);
        net.run(SILENT_MS / 1000 + 2);
        assert_eq!((net.source(1), net.source(2)), ("m2", "m2"));
        assert_eq!(net.nodes[1].last.as_ref().unwrap().silent, ["m0"]);
    }

    #[test]
    fn heat_of_a_silent_machine_fades_out() {
        let mut net = joined(2);
        net.stop(1);
        net.run(30);
        assert_eq!(net.nodes[0].last.as_ref().unwrap().others_w, 100.0);
        net.run(40);
        assert_eq!(net.nodes[0].last.as_ref().unwrap().others_w, 0.0);
    }

    #[test]
    fn a_goodbye_ends_heat_at_once() {
        let mut net = joined(2);
        let out = net.nodes[1].f.goodbye();
        net.send(1, out);
        net.nodes[1].up = false;
        net.run(4);
        assert_eq!(net.source(0), "m0");
        assert_eq!(net.nodes[0].last.as_ref().unwrap().others_w, 0.0);
    }

    #[test]
    fn a_restarted_main_learns_the_temperature_before_it_leads() {
        let mut net = joined(2);
        let saved = net.nodes[0].f.s.clone();
        net.stop(0);
        net.run(3600);
        net.nodes[1].temp = 23.5;
        net.start(0, saved, "log-m0", 5.0);
        net.link_all();
        net.run(60);
        assert_eq!(net.source(1), "m0");
        assert_eq!((net.nodes[0].temp, net.nodes[1].temp), (23.5, 23.5));
    }

    #[test]
    fn the_machine_named_is_the_one_followed() {
        let mut net = joined(2);
        let saved = net.nodes[0].f.s.clone();
        net.stop(0);
        net.run(3600);
        net.start(0, saved, "log-m0", 5.0);
        net.link_all();
        net.run(2);

        assert_eq!(net.source(1), "m1", "the main one asks first");
        assert_eq!(net.nodes[1].f.source("r1", net.now(1)).as_deref(), Some("m1"));
    }

    #[test]
    fn a_main_that_slept_learns_too() {
        let mut net = joined(2);
        net.cut(0, 1);
        net.nodes[0].up = false; // frozen, not restarted
        net.run(8 * 3600);
        net.nodes[1].temp = 17.0;
        net.nodes[0].up = true;
        net.link_all();
        net.run(60);
        assert_eq!((net.nodes[0].temp, net.source(1)), (17.0, "m0"));
    }

    #[test]
    fn a_main_that_connects_late_after_a_night_still_learns() {
        let mut net = joined(2);
        net.stop(0);
        net.run(8 * 3600);
        net.nodes[1].temp = 24.0; // what the room is after a night of heating
        let saved = net.nodes[0].f.s.clone();
        net.start(0, saved, "log-m0", 15.0);
        net.run(120); // on its own meanwhile: no network yet

        net.link(0, 1);
        net.run(10);

        assert_eq!((net.nodes[0].temp, net.nodes[1].temp), (24.0, 24.0), "not what it only worked out");
        assert_eq!(net.source(1), "m0", "and it leads again");
    }

    #[test]
    fn a_main_that_ran_all_along_keeps_its_temperature() {
        let mut net = joined(2);
        net.cut(0, 1);
        net.nodes[0].temp = 21.0;
        net.nodes[1].temp = 25.0;
        net.run(600);
        assert_eq!((net.source(0), net.source(1)), ("m0", "m1"));
        net.link_all();
        net.run(10);
        assert_eq!((net.nodes[0].temp, net.nodes[1].temp), (21.0, 21.0));
    }

    #[test]
    fn a_correction_anywhere_reaches_everyone_and_the_main_leads_again() {
        let mut net = joined(3);
        net.correct(2, 26.5);
        net.run(10);
        for i in 0..3 {
            assert_eq!((net.nodes[i].temp, net.source(i)), (26.5, "m0"));
        }
    }

    #[test]
    fn a_correction_made_while_apart_wins_with_its_current_temperature() {
        let mut net = joined(2);
        net.cut(0, 1);
        net.correct(1, 24.0);
        net.run(600);
        net.nodes[1].temp = 23.2; // cooled since
        net.link_all();
        net.run(10);
        assert_eq!((net.nodes[0].temp, net.source(1)), (23.2, "m0"));
    }

    #[test]
    fn the_later_correction_wins_even_from_a_slow_clock() {
        let mut net = joined(2);
        net.nodes[0].clock_off = 3_600_000;
        net.correct(0, 20.0);
        net.run(10);
        net.correct(1, 22.0); // its clock is an hour behind
        net.run(10);
        assert_eq!((net.nodes[0].temp, net.nodes[1].temp), (22.0, 22.0));
    }

    #[test]
    fn an_edit_beats_what_its_author_saw_whatever_the_clocks_say() {
        let mut net = joined(2);
        net.nodes[0].clock_off = 10 * 365 * 86_400_000;
        net.set(0, "room/r1/target", json!(25));
        net.run(4);
        net.set(1, "room/r1/target", json!(22));
        net.run(4);
        assert_eq!(net.nodes[0].f.get("room/r1/target"), Some(&json!(22)));
        net.assert_same();
    }

    #[test]
    fn edits_of_different_groups_during_a_split_both_survive() {
        let mut net = joined(2);
        net.cut(0, 1);
        net.set(0, "room/r1/target", json!(24));
        net.set(1, "room/r1/people", json!(3));
        net.log(0, "airing");
        net.log(1, "cat");
        net.run(60);
        net.link_all();
        net.run(4);
        net.assert_same();
        let f = &net.nodes[0].f;
        assert_eq!((f.get("room/r1/target"), f.get("room/r1/people")), (Some(&json!(24)), Some(&json!(3))));
        assert_eq!(f.history().len(), 2);
    }

    #[test]
    fn a_machine_back_in_a_deleted_room_brings_the_room_back() {
        let mut net = joined(3);
        net.act(2, |f, now| (f.set_me("m2", Some("r9"), false, now), ()));
        net.set(2, "room/r9/name", json!("Cellar"));
        net.run(4);
        net.stop(2);
        net.act(0, |f, now| (f.forget_machine("m2", now), ()));
        net.act(0, |f, now| (f.delete_room("r9", now).unwrap(), ()));
        net.run(4);
        let there = |net: &Net| net.nodes[0].f.rooms().iter().any(|(id, _)| id == "r9");
        assert!(!there(&net));

        net.act(0, |f, now| (f.set(&machine_key("m2"), json!({ "name": "m2", "room": "r9" }), now), ()));
        assert!(there(&net), "a machine in a room that is on no list");
    }

    #[test]
    fn messages_travel_through_a_third_machine() {
        let mut net = Net::new(3);
        net.link(0, 1);
        net.link(1, 2);
        net.run(10);
        net.set(0, "room/r1/cat", json!(true));
        net.log(2, "airing");
        net.run(4);
        net.assert_same();
    }

    #[test]
    fn a_new_machine_sees_the_catalogue_and_deleted_rooms_stay_deleted() {
        let mut net = joined(3);
        net.stop(2);
        for (id, name) in [("r2", "Bedroom"), ("r3", "Old room")] {
            net.set(0, &room_key(id, "name"), json!(name));
        }
        net.run(4);
        assert!(net.act(1, |f, now| match f.delete_room("r1", now) {
            Ok(o) => (o, false),
            Err(_) => (vec![], true),
        }));
        net.act(1, |f, now| (f.delete_room("r3", now).unwrap(), ()));
        net.run(4);
        // An old copy that still has the room comes back.
        let mut old = net.nodes[0].f.s.clone();
        old.groups.remove("room/r3/deleted");
        net.start(2, old, "log-new", 20.0);
        net.link_all();
        net.run(4);
        let names = |i: usize| net.nodes[i].f.rooms().into_iter().map(|r| r.1).collect::<Vec<_>>();
        assert_eq!(names(2), ["Office", "Bedroom"]);
        assert_eq!(names(0), names(2));
        net.set(2, "room/r3/name", json!("Old room again"));
        net.run(4);
        assert_eq!(net.nodes[0].f.rooms().len(), 3);
    }

    #[test]
    fn an_away_machine_neither_heats_nor_leads() {
        let mut net = joined(2);
        net.act(0, |f, now| (f.set_me("Machine 0", Some("r1"), true, now), ()));
        net.nodes[0].temp = 30.0;
        net.run(10);
        assert_eq!(net.source(1), "m1");
        assert_eq!(net.nodes[1].last.as_ref().unwrap().others_w, 0.0);
        let t = net.nodes[1].temp;
        net.act(0, |f, now| (f.set_me("Machine 0", Some("r1"), false, now), ()));
        net.run(60);
        assert_eq!((net.nodes[0].temp, net.source(1)), (t, "m0"));
    }

    #[test]
    fn a_correction_made_in_another_room_stays_there() {
        let mut net = joined(2);
        net.act(1, |f, now| (f.set_me("Machine 1", Some("r2"), false, now), ()));
        net.correct(1, 12.0);
        net.run(30);
        assert_eq!(net.source(1), "m1");
        let t = net.nodes[0].temp;
        assert_ne!(t, 12.0);
        // It moves back while apart, long enough to trust its own estimate.
        net.cut(0, 1);
        net.act(1, |f, now| (f.set_me("Machine 1", Some("r1"), false, now), ()));
        net.run(60);
        net.link_all();
        net.run(10);
        assert_eq!((net.nodes[0].temp, net.nodes[1].temp), (t, t));
    }

    #[test]
    fn a_machine_forgotten_by_mistake_puts_itself_back() {
        let mut net = joined(2);
        net.act(0, |f, now| (f.set("machine/m1", Value::Null, now), ()));
        net.run(4);
        assert_eq!(net.nodes[0].f.machines().len(), 2);
        net.assert_same();
    }

    #[test]
    fn two_machines_with_one_profile_do_not_undo_each_other_for_ever() {
        let mut net = joined(2);
        // A copy of machine 1 runs too, in another room. The two have one id,
        // so the others hold a link to one of them at a time.
        let now = net.now(1);
        let mut copy = Replica::new("m1", "log-copy", net.nodes[1].f.s.clone(), now);
        copy.set_me("Copy", Some("r2"), false, now);
        let mut seen = Vec::new();
        for _ in 0..10 {
            net.cut(0, 1);
            std::mem::swap(&mut net.nodes[1].f, &mut copy);
            net.link(0, 1);
            net.run(4);
            seen.push(net.nodes[0].f.s.groups["machine/m1"].clone());
        }

        assert_eq!(seen[4..], vec![seen[4].clone(); 6], "it still changes with every link");
        assert!(net.nodes[1].f.same_profile() || copy.same_profile(), "one of them knows");
    }

    #[test]
    fn a_restored_backup_stays_in_its_room() {
        let mut net = joined(3);
        let backup = net.nodes[0].f.s.clone();
        net.act(0, |f, now| (f.set_me("Machine 0", Some("r2"), false, now), ()));
        net.run(4);
        net.stop(0);
        net.start(0, backup, "log-fresh", 20.0);
        net.link_all();
        net.run(4);

        // Both others still held the record from after the backup.
        assert_eq!(net.nodes[1].f.machine("m0").room.as_deref(), Some("r1"));
        assert!(!net.nodes[0].f.same_profile(), "its own past is no other machine");
        net.assert_same();
    }

    #[test]
    fn a_restored_backup_gets_current_and_new_entries_do_not_clash() {
        let mut net = joined(2);
        net.log(0, "one");
        net.run(4);
        let backup = net.nodes[0].f.s.clone();
        net.log(0, "two");
        net.set(0, "room/r1/target", json!(19));
        net.run(4);
        net.stop(0);
        net.start(0, backup, "log-fresh", 20.0);
        net.log(0, "three");
        net.link_all();
        net.run(4);
        net.assert_same();
        let kinds: Vec<_> = net.nodes[0].f.history().into_iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, ["one", "two", "three"]);
        assert_eq!(net.nodes[0].f.get("room/r1/target"), Some(&json!(19)));
    }

    #[test]
    fn old_entries_go_and_do_not_come_back() {
        let mut net = joined(2);
        for _ in 0..1200 {
            net.log(0, "old");
        }
        net.run(4);
        assert_eq!(net.nodes[1].f.history().len(), 1200);
        net.nodes[1].clock_off = LOG_KEEP_MS + 86_400_000; // sees them as too old
        net.run(4);
        assert_eq!(net.nodes[1].f.history().len(), 0);
        net.cut(0, 1);
        net.link(0, 1);
        net.run(4);
        assert_eq!(net.nodes[1].f.history().len(), 0);
    }

    #[test]
    fn a_long_log_arrives_whole() {
        let mut net = Net::new(2);
        for _ in 0..1201 {
            net.log(0, "x");
        }
        net.link_all();
        net.run(4);
        assert_eq!(net.nodes[1].f.history().len(), 1201);
    }

    #[test]
    fn a_gap_is_asked_for_again() {
        let mut net = joined(2);
        net.log(0, "lost");
        net.wire.clear();
        net.log(0, "arrives");
        net.run(4);
        assert_eq!(net.nodes[1].f.history().len(), 2);
    }

    #[test]
    fn nonsense_is_refused() {
        let mut net = joined(2);
        let now = net.now(0);
        let f = &mut net.nodes[0].f;
        let before = f.s.clone();
        let g = |ms, by: &str, value| Group { at: Stamp { ms, by: by.into() }, value };
        let groups: Groups = [
            ("a".to_string(), g(MAX_MS + 1, "m1", json!(1))),
            ("b".to_string(), g(-1, "m1", json!(1))),
            ("c".to_string(), g(1, "", json!(1))),
            ("d".to_string(), g(1, "m1", json!("x".repeat(MAX_VALUE + 1)))),
            ("e".repeat(MAX_KEY + 1), g(1, "m1", json!(1))),
        ]
        .into();
        f.receive("m1", Msg::Groups { groups: groups.clone() }, now);
        f.receive("stranger", Msg::Groups { groups: [("z".into(), g(1, "q", json!(1)))].into() }, now);
        assert_eq!(f.s, before);
        for (heat_w, temp_c) in [(f64::NAN, 20.0), (-5.0, 20.0), (1e9, 20.0), (100.0, f64::INFINITY), (100.0, 900.0)] {
            let b = Beat { heat_w, temp_c, correction: Stamp::default(), settled: true, guess: false, room: None };
            f.receive("m1", Msg::Beat(b), now);
        }
        assert_eq!(f.tick(20.0, 0.0, now).others_w, 100.0);
        assert_eq!(Msg::parse(r#"{"type":"from_the_future","x":1}"#), None);
    }

    #[test]
    fn a_full_log_takes_no_more() {
        let now = Now { mono_ms: 0, utc_ms: T0 };
        let saved = Saved { have: [("log".to_string(), u64::MAX)].into(), ..Default::default() };
        let mut f = Replica::new("m0", "log", saved.clone(), now);

        f.log("airing", None, Value::Null, now);

        assert_eq!(f.s, saved);
    }

    #[test]
    fn entries_lost_here_come_back_from_the_others() {
        let mut net = joined(2);
        let old = net.nodes[0].f.s.clone();
        net.log(0, "one");
        net.log(0, "two");
        net.run(4);
        net.stop(0);
        net.start(0, old, "log-m0", 20.0);
        net.link_all();
        net.run(4);
        net.log(0, "three");
        net.run(4);
        net.assert_same();
        assert_eq!(net.nodes[1].f.history().len(), 3);
    }

    #[test]
    fn a_count_that_fell_behind_catches_up_over_entries_too_old_to_keep() {
        let mut net = joined(2);
        let now = net.now(0);
        let f = &mut net.nodes[0].f;
        let mut hear = |upto, entries| {
            let batch = Batch { log: "log-m0".into(), after: 0, upto, entries };
            f.receive("m1", Msg::Log { batch }, now);
            f.log("airing", None, Value::Null, now);
            f.s.have["log-m0"]
        };
        let kept = Entry { n: 5, ms: now.utc_ms, by: "m0".into(), room: None, kind: "x".into(), data: Value::Null };

        assert_eq!(hear(5, vec![kept]), 6, "1 to 4 were dropped for their age");
        assert_eq!(hear(9, vec![]), 10, "all of them were");
    }

    #[test]
    fn unknown_groups_are_kept_and_passed_on() {
        let mut net = Net::new(3);
        net.link(0, 1);
        net.run(4);
        net.set(0, "future/thing", json!({"a": [1, 2]}));
        net.run(4);
        net.stop(0);
        net.link(1, 2);
        net.run(4);
        assert_eq!(net.nodes[2].f.get("future/thing"), Some(&json!({"a": [1, 2]})));
    }

    #[test]
    fn a_machine_that_leaves_is_off_every_list_until_it_joins_again() {
        let mut net = joined(3);
        net.act(2, |f, now| (f.leave(now), ()));
        net.run(4);
        net.stop(2);
        assert_eq!((net.nodes[0].f.machines().len(), net.nodes[1].f.machines().len()), (2, 2));

        net.start(2, Saved::default(), "log-again", 20.0);
        net.link_all();
        net.run(4);
        net.act(2, |f, now| (f.set_me("m2", Some("r1"), false, now), ()));
        net.run(4);
        for n in &net.nodes {
            assert_eq!(n.f.machines().len(), 3, "{}", n.id);
        }
    }

    #[test]
    fn a_machine_off_for_good_leaves_every_copy_but_returns_if_it_runs() {
        let mut net = joined(3);
        net.stop(2);
        net.act(0, |f, now| (f.forget_machine("m2", now), ()));
        net.run(4);
        assert_eq!((net.nodes[0].f.machines().len(), net.nodes[1].f.machines().len()), (2, 2));
        let saved = net.nodes[2].f.s.clone();
        net.start(2, saved, "log-m2", 20.0);
        net.link_all();
        net.run(4);
        for n in &net.nodes {
            assert_eq!(n.f.machines().len(), 3, "{}", n.id);
        }
    }

    #[test]
    fn a_joining_machine_can_say_it_is_the_same_room() {
        let mut net = Net::new(2);
        net.set(0, "room/r1/shape", json!({"w": 4}));
        net.act(1, |f, now| (f.set_me("Machine 1", Some("own"), false, now), ()));
        net.set(1, "room/own/name", json!("office"));
        net.set(1, "room/own/shape", json!({"w": 3}));
        net.act(1, |f, now| (f.merge_room("own", "nowhere", now), ()));
        net.link_all();
        net.run(4);
        assert_eq!(net.nodes[0].f.rooms().len(), 2);
        net.act(1, |f, now| (f.merge_room("own", "r1", now), ()));
        net.run(30);
        net.assert_same();
        assert_eq!(net.nodes[0].f.rooms(), [("r1".to_string(), "Office".to_string())]);
        assert_eq!((net.nodes[1].temp, net.source(1)), (net.nodes[0].temp, "m0"));
    }

    #[test]
    fn a_large_catalogue_arrives_in_small_messages() {
        let mut net = Net::new(2);
        for i in 0..40 {
            net.set(0, &format!("room/x{i}/shape"), json!("x".repeat(60_000)));
        }
        let now = net.now(0);
        for _ in 0..150 {
            net.nodes[0].f.log("big", None, json!("y".repeat(8_000)), now);
        }
        net.link_all(); // `send` checks the size of every message
        net.run(4);
        net.assert_same();
    }

    #[test]
    fn what_others_would_refuse_is_not_kept_here_either() {
        let mut net = joined(2);
        net.nodes[0].f.take_changes();
        net.set(0, "room/r1/shape", json!("x".repeat(MAX_VALUE)));
        net.act(0, |f, now| (f.log("big", None, json!("x".repeat(MAX_DATA)), now), ()));
        assert_eq!(net.nodes[0].f.take_changes(), Changes::default());
        net.run(4);
        net.assert_same();
    }

    #[test]
    fn changes_are_reported_once_here_and_there() {
        let mut net = joined(2);
        for n in &mut net.nodes {
            n.f.take_changes();
        }
        net.run(20);
        assert_eq!(net.nodes[0].f.take_changes(), Changes::default(), "nothing to save while nothing happens");
        assert_eq!(net.nodes[1].f.take_changes(), Changes::default());
        net.set(0, "room/r1/target", json!(22));
        net.log(0, "airing");
        net.deliver();
        for n in &mut net.nodes {
            let c = n.f.take_changes();
            assert_eq!(c.groups.iter().collect::<Vec<_>>(), ["room/r1/target"], "{}", n.id);
            assert_eq!(c.entries.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), ["airing"], "{}", n.id);
            assert!(c.save);
            assert_eq!(n.f.take_changes(), Changes::default());
        }
        net.correct(1, 24.0);
        net.run(4);
        for n in &mut net.nodes {
            assert!(n.f.take_changes().save, "the correction is kept by {}", n.id);
        }
    }

    /// Machines of different versions talk to each other and read each
    /// other's files: these texts may gain fields but never change.
    #[test]
    fn the_saved_and_message_forms_stay_as_they_are() {
        let at = Stamp { ms: 5, by: "m1".into() };
        let groups: Groups = [("room/r1/target".to_string(), Group { at: at.clone(), value: json!(22) })].into();
        let entry = Entry {
            n: 1,
            ms: 5,
            by: "m1".into(),
            room: Some("r1".into()),
            kind: "airing".into(),
            data: json!({"on": true}),
        };
        let bare = Entry { n: 2, ms: 6, by: "m1".into(), room: None, kind: "x".into(), data: Value::Null };
        let have: BTreeMap<String, u64> = [("l1".to_string(), 2)].into();
        const G: &str = r#"{"room/r1/target":{"at":{"ms":5,"by":"m1"},"value":22}}"#;
        const E: &str = r#"[{"n":1,"ms":5,"by":"m1","room":"r1","kind":"airing","data":{"on":true}},{"n":2,"ms":6,"by":"m1","kind":"x"}]"#;
        let entries = vec![entry, bare];
        let batch = Batch { log: "l1".into(), after: 0, upto: 2, entries: entries.clone() };
        let beat =
            Beat { heat_w: 100.0, temp_c: 21.5, correction: at.clone(), settled: true, guess: false, room: None };
        let with_room = Beat { room: Some("r1".into()), ..beat.clone() };
        for (msg, text) in [
            (
                Msg::Sync { groups: groups.clone(), have: have.clone() },
                format!(r#"{{"type":"sync","groups":{G},"have":{{"l1":2}}}}"#),
            ),
            (Msg::Have { have: have.clone() }, r#"{"type":"have","have":{"l1":2}}"#.into()),
            (Msg::Groups { groups: groups.clone() }, format!(r#"{{"type":"groups","groups":{G}}}"#)),
            (
                Msg::Log { batch },
                format!(r#"{{"type":"log","batch":{{"log":"l1","after":0,"upto":2,"entries":{E}}}}}"#),
            ),
            (
                Msg::Beat(beat),
                r#"{"type":"beat","heat_w":100.0,"temp_c":21.5,"correction":{"ms":5,"by":"m1"},"settled":true}"#.into(),
            ),
            (
                Msg::Beat(with_room),
                r#"{"type":"beat","heat_w":100.0,"temp_c":21.5,"correction":{"ms":5,"by":"m1"},"settled":true,"room":"r1"}"#.into(),
            ),
            (Msg::Bye { updating: true }, r#"{"type":"bye","updating":true}"#.into()),
        ] {
            assert_eq!(serde_json::to_string(&msg).unwrap(), text);
            // What a later version adds is passed over.
            let later = text.replacen('{', r#"{"later":{"x":1},"#, 1);
            assert_eq!(Msg::parse(&later).as_ref(), Some(&msg));
            assert_eq!(Msg::parse(&text), Some(msg));
        }
        let saved = Saved {
            version: 1,
            groups,
            logs: [("l1".to_string(), entries)].into(),
            have,
            room: RoomState { correction: at },
        };
        let text = format!(
            r#"{{"version":1,"groups":{G},"logs":{{"l1":{E}}},"have":{{"l1":2}},"room":{{"correction":{{"ms":5,"by":"m1"}}}}}}"#
        );
        assert_eq!(serde_json::to_string(&saved).unwrap(), text);
        assert_eq!(Saved::parse(&text), Ok(saved.clone()));
        // A file from a version that kept replaced shapes still reads.
        let older = text.replace(r#""room":{"#, r#""room":{"previous":{"r1":{"w":3}},"#);
        assert_eq!(Saved::parse(&older), Ok(saved));
        assert_eq!(Saved::parse("{}"), Ok(Saved::default()));
        assert!(Saved::parse(r#"{"version":2}"#).is_err());
        assert!(Saved::parse("broken").is_err());
    }

    /// Machines wander between two rooms and outside, with links that break
    /// and wrong clocks. Whatever is typed in the office is 10 to 20 °C, so
    /// anything else on the machine that stays there came from elsewhere.
    #[test]
    fn no_temperature_ever_follows_a_machine_into_another_room() {
        for seed in 0..300 {
            let mut r = Rng(seed);
            let n = 2 + r.next(3) as usize;
            let mut net = joined(n);
            for node in &mut net.nodes {
                node.clock_off = r.next(7_200_000) as i64 - 3_600_000;
            }
            net.correct(0, 15.0);
            net.run(4);
            let mut place = vec![0; n]; // office, attic, outside
            for step in 0..120 {
                let (a, b) = (r.next(n as u64) as usize, r.next(n as u64) as usize);
                match r.next(6) {
                    0 | 1 if a > 0 => {
                        place[a] = r.next(3) as usize;
                        let (room, away) = (["r1", "attic", "r1"][place[a]], place[a] == 2);
                        net.act(a, |f, now| (f.set_me(&format!("Machine {a}"), Some(room), away, now), ()));
                    }
                    2 if place[a] == 2 => net.nodes[a].temp = 5.0,
                    2 | 3 if place[a] < 2 => net.correct(a, [10.0, 30.0][place[a]] + r.next(100) as f64 / 10.0),
                    4 => net.cut(a, b),
                    _ => net.link(a, b),
                }
                if r.next(2) == 0 {
                    net.deliver();
                }
                net.step(500 + r.next(8000) as i64);

                let office = net.nodes[0].temp;
                assert!((10.0..20.0).contains(&office), "seed {seed}, step {step}: {office} °C, {place:?}");
            }
            net.link_all();
            net.run(60);
            for i in (0..n).filter(|i| place[*i] == 0) {
                assert_eq!(net.nodes[i].temp, net.nodes[0].temp, "seed {seed}, machine {i}");
            }
        }
    }

    /// Random edits, splits, restarts and wrong clocks; once everything is
    /// connected again, all copies must be equal and one machine must lead.
    #[test]
    fn chaos_always_heals() {
        for seed in 0..300 {
            let mut r = Rng(seed);
            let n = 2 + r.next(4) as usize;
            let mut net = Net::new(n);
            for node in &mut net.nodes {
                node.clock_off = r.next(7_200_000) as i64 - 3_600_000;
            }
            net.link_all();
            let mut logged = 0;
            for step in 0..120 {
                let (a, b) = (r.next(n as u64) as usize, r.next(n as u64) as usize);
                match r.next(9) {
                    0 | 1 if net.nodes[a].up => {
                        let key = ["shape", "target", "people", "cat"][r.next(4) as usize];
                        net.set(a, &room_key("r1", key), json!(step));
                    }
                    2 if net.nodes[a].up => {
                        net.log(a, "event");
                        logged += 1;
                    }
                    3 if net.nodes[a].up => net.correct(a, 15.0 + r.next(100) as f64 / 10.0),
                    4 => net.cut(a, b),
                    5 => net.link(a, b),
                    6 if net.nodes[a].up => net.stop(a),
                    7 if !net.nodes[a].up => {
                        let saved = net.nodes[a].f.s.clone();
                        net.start(a, saved, &format!("log-m{a}"), 10.0);
                    }
                    _ => {}
                }
                net.step(500 + r.next(8000) as i64);
            }
            for i in 0..n {
                if !net.nodes[i].up {
                    let saved = net.nodes[i].f.s.clone();
                    net.start(i, saved, &format!("log-m{i}"), 10.0);
                }
            }
            net.link_all();
            net.run(10);
            net.assert_same();
            net.run(50);
            assert_eq!(net.nodes[0].f.history().len(), logged, "seed {seed}");
            for i in 0..n {
                assert_eq!(net.source(i), "m0", "seed {seed}, machine {i}");
                assert_eq!(net.nodes[i].temp, net.nodes[0].temp, "seed {seed}, machine {i}");
            }
        }
    }
}
