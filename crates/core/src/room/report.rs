//! How far off the estimate really was: read from the corrections people
//! typed in, the only moments the real temperature is known.

use super::learning::{CORRECTED, DESCRIBED};
use crate::storage::Event;

/// Right after a correction the estimate can't be wrong yet, so one typed
/// this soon after another says nothing about the model.
const TOO_SOON_S: i64 = 3 * 3600;

/// Whether somebody can have read `temp_c` off a thermometer in a room.
pub fn check_typed(temp_c: f64) -> Result<(), String> {
    if !(-30.0..=50.0).contains(&temp_c) {
        return Err("the temperature must be between -30 and 50 °C".into());
    }

    Ok(())
}

/// What is logged with a correction. `from`: the machine it was typed on,
/// if not this one.
pub fn correction_data(estimated_c: f64, typed_c: f64, from: Option<&str>) -> serde_json::Value {
    serde_json::json!({ "estimated_c": estimated_c, "observed_c": typed_c, "from": from })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Correction {
    pub ts: i64,
    pub estimated_c: f64,
    pub typed_c: f64,
}

impl Correction {
    /// Above zero: the room was warmer than the estimate.
    pub fn error_c(&self) -> f64 {
        self.typed_c - self.estimated_c
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    /// Oldest first.
    pub corrections: Vec<Correction>,
    /// Left out because another one came shortly before.
    pub too_soon: usize,
    /// Half of the corrections were off by less.
    pub typical_c: f64,
    pub worst_c: f64,
    /// The mean error with its sign: far from zero means always too cold or
    /// always too warm, which learning should remove.
    pub lean_c: f64,
}

impl Report {
    /// One or two corrections are a coincidence, not an error of the model.
    pub const ENOUGH: usize = 3;

    pub fn says_something(&self) -> bool {
        self.corrections.len() >= Self::ENOUGH
    }

    /// From logged events in any order; `None` without a usable correction
    /// since `from`, or since the room was last described anew: errors made
    /// with another description say nothing about this one. Corrections
    /// typed on another machine are in its own report.
    pub fn of(events: &[Event], from: i64) -> Option<Self> {
        let described = events.iter().filter(|e| e.kind == DESCRIBED).map(|e| e.ts).max();
        let from = described.map_or(from, |d| d.max(from));
        let mut v: Vec<_> = events.iter().filter(|e| e.kind == CORRECTED).collect();
        v.sort_by_key(|e| (e.ts, e.id));
        let mut corrections = Vec::new();
        let mut too_soon = 0;
        let mut before: Option<i64> = None;
        for e in v {
            let soon = before.is_some_and(|b| e.ts - b < TOO_SOON_S);
            before = Some(e.ts);
            let Some(d) = &e.data else { continue };
            let (Some(estimated_c), Some(typed_c)) = (d["estimated_c"].as_f64(), d["observed_c"].as_f64()) else {
                continue;
            };
            if e.ts < from || !d["from"].is_null() {
                continue;
            }
            if soon {
                too_soon += 1;
            } else {
                corrections.push(Correction { ts: e.ts, estimated_c, typed_c });
            }
        }
        let mut off: Vec<f64> = corrections.iter().map(|c| c.error_c().abs()).collect();
        off.sort_by(f64::total_cmp);
        let worst_c = *off.last()?;
        let typical_c = (off[(off.len() - 1) / 2] + off[off.len() / 2]) / 2.0;
        let lean_c = corrections.iter().map(Correction::error_c).sum::<f64>() / off.len() as f64;
        Some(Self { corrections, too_soon, typical_c, worst_c, lean_c })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{Level, Store};
    use serde_json::json;

    const HOUR: i64 = 3600;

    fn events(list: &[(i64, f64, f64, Option<&str>)]) -> Vec<Event> {
        let mut s = Store::open_in_memory().unwrap();
        for &(ts, estimated, typed, from) in list {
            let data = json!({ "estimated_c": estimated, "observed_c": typed, "from": from });
            s.log_event(ts, Level::Info, CORRECTED, "", Some(&data)).unwrap();
            s.log_event(ts, Level::Info, "room.people", "", None).unwrap();
        }
        s.events_of(CORRECTED, 0).unwrap()
    }

    #[test]
    fn typical_worst_and_lean() {
        let r = Report::of(
            &events(&[
                (10 * HOUR, 20.0, 21.0, None),
                (20 * HOUR, 22.0, 21.5, None),
                (30 * HOUR, 20.0, 23.0, None),
                (40 * HOUR, 20.0, 22.0, None),
            ]),
            0,
        )
        .unwrap();
        assert_eq!((r.typical_c, r.worst_c, r.lean_c), (1.5, 3.0, 1.375));
        assert_eq!(r.corrections.len(), 4);
    }

    #[test]
    fn two_corrections_say_nothing_about_the_model() {
        let typed = [(10 * HOUR, 20.0, 21.0, None), (20 * HOUR, 20.0, 21.0, None), (30 * HOUR, 20.0, 21.0, None)];

        assert!(!Report::of(&events(&typed[..2]), 0).unwrap().says_something());
        assert!(Report::of(&events(&typed), 0).unwrap().says_something());
    }

    #[test]
    fn errors_of_an_older_description_do_not_count() {
        let mut e = events(&[(10 * HOUR, 12.0, 21.0, None), (30 * HOUR, 20.0, 21.0, None)]);
        let mut s = Store::open_in_memory().unwrap();
        for ts in [5 * HOUR, 20 * HOUR] {
            s.log_event(ts, Level::Info, DESCRIBED, "", None).unwrap();
        }
        e.extend(s.events_of(DESCRIBED, 0).unwrap());
        assert_eq!(Report::of(&e, 0).unwrap().worst_c, 1.0);
        assert_eq!(Report::of(&e, 25 * HOUR).unwrap().worst_c, 1.0);
        assert_eq!(Report::of(&e, 31 * HOUR), None);
    }

    #[test]
    fn only_corrections_that_say_something_count() {
        let e = events(&[
            (HOUR, 10.0, 20.0, None), // before the period
            (50 * HOUR, 20.0, 21.0, None),
            (51 * HOUR, 21.0, 21.0, None), // an hour later
            (80 * HOUR, 20.0, 25.0, Some("other-pc")),
            (81 * HOUR, 25.0, 25.5, None), // the other machine just set it
            (90 * HOUR, 21.0, 19.0, None),
        ]);
        let r = Report::of(&e, 24 * HOUR).unwrap();
        assert_eq!(r.corrections.iter().map(|c| c.ts / HOUR).collect::<Vec<_>>(), [50, 90]);
        assert_eq!((r.too_soon, r.worst_c), (2, 2.0));
        assert_eq!(Report::of(&e, 100 * HOUR), None);
        assert_eq!(Report::of(&[], 0), None);
    }
}
