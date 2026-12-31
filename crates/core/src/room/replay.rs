//! The room's past run through the model again: the same computation for
//! what a machine stored and for the made-up rooms of `tests/room_sim.rs`,
//! so a change of the model is judged by both.

use super::learning::{Learning, AIRING_OFF, AIRING_ON, CORRECTED, HEATER_OFF, HEATER_ON};
use crate::config::{LearnedOffset, RoomActivity, RoomConfig};
use crate::storage::{Event, Store};

/// A point's heat counts until the next one, but no longer than this: the
/// oldest history is hourly, and a longer gap means the machine was off.
const POINT_LASTS_S: i64 = 3600;

/// A stretch of time in which nothing changed.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Moment {
    pub seconds: f64,
    /// All heat in the room: this machine, the others, people…
    pub heat_w: f64,
    /// `None`: not known, the last one known (or the setting) goes on.
    pub outdoor_c: Option<f64>,
    pub airing: bool,
    pub space_heater: bool,
    /// The real temperature somebody typed in at the end of it.
    pub typed_c: Option<f64>,
}

/// The end of a [`Moment`], before what was typed is taken over.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shown {
    pub room_c: f64,
    pub learned: LearnedOffset,
}

/// What the app would have shown in `room`, starting at `start_c`.
pub fn replay(room: &RoomConfig, start_c: f64, past: &[Moment], learning: bool) -> Vec<Shown> {
    let mut room = room.clone();
    let mut room_c = start_c;
    let mut airing = false;
    let mut state = Learning { weight: room.learned.weight, ..Default::default() };
    let thermal = |room: &RoomConfig, airing| room.thermal(RoomActivity { airing, ..Default::default() });
    let mut now = thermal(&room, airing);
    past.iter()
        .map(|m| {
            let outdoor_c = m.outdoor_c.unwrap_or(room.surroundings.outdoor_c);
            if (outdoor_c, m.airing) != (room.surroundings.outdoor_c, airing) {
                (room.surroundings.outdoor_c, airing) = (outdoor_c, m.airing);
                now = thermal(&room, airing);
            }
            room_c = now.after(room_c, m.heat_w, m.seconds);
            let activity = RoomActivity { airing, space_heater: m.space_heater, ..Default::default() };
            state.passed(m.seconds, &now.model, activity);
            let shown = Shown { room_c, learned: state.with(room.learned) };
            if let Some(typed_c) = m.typed_c {
                if learning {
                    room.learned = state.corrected(room.learned, typed_c - room_c);
                    now = thermal(&room, airing);
                }
                room_c = typed_c;
            }

            shown
        })
        .collect()
}

/// The room's stored history since `from`.
pub struct Past {
    pub start_c: f64,
    pub moments: Vec<Moment>,
    /// The corrections in it, oldest first.
    pub typed: Vec<Event>,
}

impl Past {
    /// `None` when nothing is stored.
    pub fn stored(store: &Store, from: i64) -> anyhow::Result<Option<Self>> {
        let Some(start) = store.series("room_c", from, i64::MAX)?.first().copied() else { return Ok(None) };
        let mut events = Vec::new();
        for kind in [CORRECTED, AIRING_ON, AIRING_OFF, HEATER_ON, HEATER_OFF] {
            events.extend(store.events_of(kind, start.ts)?);
        }
        let heat = store.series("heat_w", start.ts, i64::MAX)?;
        let others = store.series("room/other_heat_w", start.ts, i64::MAX)?;
        let outdoor = store.series("room/outdoor_c", start.ts, i64::MAX)?;

        // Everything that changes something, in order; a moment lies between two.
        let mut news: Vec<(i64, News)> = Vec::new();
        for p in &heat {
            news.push((p.ts, News::Heat(p.value)));
            news.push((p.ts + POINT_LASTS_S, News::Silence(p.ts)));
        }
        news.extend(others.iter().map(|p| (p.ts, News::Others(p.value))));
        news.extend(outdoor.iter().map(|p| (p.ts, News::Outdoor(p.value))));
        news.extend(events.into_iter().map(|e| (e.ts, News::Event(e))));
        news.sort_by_key(|n| n.0);

        let (mut at, mut heard) = (start.ts, start.ts);
        let (mut own_w, mut others_w) = (0.0, 0.0);
        let mut now = Moment::default();
        let mut past = Self { start_c: start.value, moments: Vec::new(), typed: Vec::new() };
        for (ts, news) in news {
            let typed_c = match &news {
                News::Event(e) if e.kind == CORRECTED => e.data.as_ref().and_then(|d| d["observed_c"].as_f64()),
                _ => None,
            };
            if ts > at || typed_c.is_some() {
                let seconds = (ts - at) as f64;
                past.moments.push(Moment { seconds, heat_w: own_w + others_w, typed_c, ..now });
                at = ts;
            }
            match news {
                News::Heat(w) => (own_w, heard) = (w, ts),
                News::Silence(since) if since == heard => (own_w, others_w) = (0.0, 0.0),
                News::Silence(_) => {}
                News::Others(w) => others_w = w,
                News::Outdoor(c) => now.outdoor_c = Some(c),
                News::Event(e) => match e.kind.as_str() {
                    AIRING_ON => now.airing = true,
                    AIRING_OFF => now.airing = false,
                    HEATER_ON => now.space_heater = true,
                    HEATER_OFF => now.space_heater = false,
                    _ if typed_c.is_some() => past.typed.push(e),
                    _ => {}
                },
            }
        }

        Ok(Some(past))
    }

    /// The corrections as if today's model had been running then, having
    /// learned nothing yet.
    pub fn estimated_again(mut self, room: &RoomConfig) -> Vec<Event> {
        let room = RoomConfig { learned: Default::default(), ..room.clone() };
        let shown = replay(&room, self.start_c, &self.moments, true);
        let estimates = self.moments.iter().zip(shown).filter(|(m, _)| m.typed_c.is_some()).map(|(_, s)| s.room_c);
        for (event, estimated_c) in self.typed.iter_mut().zip(estimates) {
            if let Some(data) = &mut event.data {
                data["estimated_c"] = estimated_c.into();
                data["from"] = serde_json::Value::Null; // estimated here now, wherever it was typed
            }
        }

        self.typed
    }
}

enum News {
    Heat(f64),
    /// No newer point than the one of this time came.
    Silence(i64),
    Others(f64),
    Outdoor(f64),
    Event(Event),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Level;
    use serde_json::json;

    const HOUR: i64 = 3600;
    const DAYS: i64 = 20;

    /// Twenty days at 200 W and 0 °C outside, with `typed` at the end.
    fn stored(until: i64, extra: &[(&str, f64)], typed: f64) -> Store {
        let mut s = Store::open_in_memory().unwrap();
        for h in 0..until {
            let mut values = vec![("room_c", 20.0), ("heat_w", 200.0)];
            values.extend_from_slice(extra);
            s.record(h * HOUR, &values).unwrap();
        }
        let data = json!({ "estimated_c": 1.0, "observed_c": typed });
        s.log_event(DAYS * 24 * HOUR, Level::Info, CORRECTED, "", Some(&data)).unwrap();

        s
    }

    fn estimate(store: &Store, room: &RoomConfig) -> f64 {
        let typed = Past::stored(store, 0).unwrap().unwrap().estimated_again(room);
        assert_eq!(typed.len(), 1);

        typed[0].data.as_ref().unwrap()["estimated_c"].as_f64().unwrap()
    }

    #[test]
    fn a_long_steady_time_ends_where_the_model_says() {
        let room = RoomConfig::default();
        let settles = |heat_w: f64| {
            let t = room.thermal(RoomActivity::default());
            t.model.equilibrium_c(t.base_c, heat_w)
        };
        let near = |a: f64, b: f64| assert!((a - b).abs() < 0.01, "{a} {b}");

        near(estimate(&stored(DAYS * 24, &[], 25.0), &room), settles(200.0));
        near(estimate(&stored(DAYS * 24, &[("room/other_heat_w", 100.0)], 25.0), &room), settles(300.0));
        near(estimate(&stored(DAYS * 12, &[], 25.0), &room), settles(0.0)); // off for the second half
    }

    #[test]
    fn a_correction_teaches_and_the_next_estimate_is_nearer() {
        let mut s = stored(DAYS * 24, &[], 25.0);
        let again = |s: &Store| Past::stored(s, 0).unwrap().unwrap().estimated_again(&RoomConfig::default());
        let first = again(&s)[0].data.as_ref().unwrap()["estimated_c"].as_f64().unwrap();
        for h in DAYS * 24..2 * DAYS * 24 {
            s.record(h * HOUR, &[("heat_w", 200.0)]).unwrap();
        }
        let data = json!({ "estimated_c": 1.0, "observed_c": 25.0 });
        s.log_event(2 * DAYS * 24 * HOUR, Level::Info, CORRECTED, "", Some(&data)).unwrap();

        let second = again(&s)[1].data.as_ref().unwrap()["estimated_c"].as_f64().unwrap();

        assert!((second - 25.0).abs() < (first - 25.0).abs() / 2.0, "{first} {second}");
    }

    #[test]
    fn nothing_stored_is_no_past() {
        assert!(Past::stored(&Store::open_in_memory().unwrap(), 0).unwrap().is_none());
    }
}
