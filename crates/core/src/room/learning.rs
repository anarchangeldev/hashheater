//! How much the next correction may teach, read from what happened in the
//! room. The same for one machine after a restart and for a machine that
//! gets corrections typed on another one: whoever has the same events
//! learns the same.

use crate::config::{LearnedOffset, RoomActivity};
use crate::physics::RoomModel;

pub const CORRECTED: &str = "room.observed";
/// The room was described differently enough that learning started over.
pub const DESCRIBED: &str = "room.described";
pub const AIRING_ON: &str = "room.airing.start";
pub const AIRING_OFF: &str = "room.airing.stop";
pub const HEATER_ON: &str = "room.heater.on";
pub const HEATER_OFF: &str = "room.heater.off";

/// What a machine tells the fleet about its room's past when it joins.
pub const HISTORY: [&str; 6] = [CORRECTED, DESCRIBED, AIRING_ON, AIRING_OFF, HEATER_ON, HEATER_OFF];

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Learning {
    /// See [`LearnedOffset`]: 0 right after a correction, towards 1 later.
    pub weight: f64,
    /// Airing or the space heater since the last correction or new description.
    pub disturbed: bool,
    /// Unix seconds; `None` too when the room was described anew since.
    pub last_correction: Option<f64>,
}

impl Learning {
    /// Time passes: the base temperature gets its say, and airing or the
    /// space heater means the next correction teaches nothing.
    pub fn passed(&mut self, seconds: f64, model: &RoomModel, activity: RoomActivity) {
        let mut l = self.with(LearnedOffset::default());
        l.advance(seconds, model);
        self.weight = l.weight;
        self.disturbed |= activity.airing || activity.space_heater;
    }

    /// A correction, `error_c` = entered − model: what is known from now on.
    pub fn corrected(&mut self, learned: LearnedOffset, error_c: f64) -> LearnedOffset {
        let mut learned = self.with(learned);
        learned.learn(error_c, self.disturbed);
        (self.weight, self.disturbed) = (learned.weight, false);

        learned
    }

    /// What was learned, with how much it is worth by now.
    pub fn with(&self, learned: LearnedOffset) -> LearnedOffset {
        LearnedOffset { weight: self.weight, ..learned }
    }

    /// From all events of the room, (unix seconds, kind), in any order.
    /// `running_since`: when the estimate began, for a room that was never
    /// corrected.
    pub fn of<'a>(
        events: impl IntoIterator<Item = (f64, &'a str)>,
        running_since: Option<f64>,
        now: f64,
        model: &RoomModel,
    ) -> Self {
        // A machine whose clock was ahead may have dated events in the future.
        let mut v: Vec<_> = events.into_iter().map(|(ts, kind)| (ts.min(now), kind)).collect();
        v.sort_by(|a, b| a.0.total_cmp(&b.0));
        // Both start learning over: after a new description the estimate first
        // has to go where that one says.
        let start = v.iter().rposition(|e| [CORRECTED, DESCRIBED].contains(&e.1));
        let since = &v[start.map_or(0, |i| i + 1)..];
        // An "off" without an "on" means it was on over the correction.
        let disturbed = since.iter().any(|e| [AIRING_ON, AIRING_OFF, HEATER_ON, HEATER_OFF].contains(&e.1));
        let mut l = LearnedOffset::default();
        if let Some(from) = start.map(|i| v[i].0).or(running_since) {
            l.advance(now - from, model);
        }
        Self { weight: l.weight, disturbed, last_correction: start.filter(|&i| v[i].1 == CORRECTED).map(|i| v[i].0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: f64 = 86_400.0;
    const NOW: f64 = 1.0e9;

    fn of(events: &[(f64, &str)], running_since: Option<f64>) -> Learning {
        // Time constant about 5.6 h.
        let model = RoomModel { heat_capacity_j_per_k: 2.0e6, loss_w_per_k: 100.0 };
        Learning::of(events.iter().copied(), running_since, NOW, &model)
    }

    #[test]
    fn time_since_the_newest_correction_counts() {
        let l = of(&[(NOW - 20_000.0, CORRECTED), (NOW - 9.0 * DAY, CORRECTED), (NOW, "room.people")], Some(0.0));
        assert!((l.weight - 0.632).abs() < 0.001, "one time constant: {}", l.weight);
        assert_eq!((l.disturbed, l.last_correction), (false, Some(NOW - 20_000.0)));
        assert_eq!(of(&[(NOW + 5000.0, CORRECTED)], None).weight, 0.0, "a clock that was ahead");
    }

    #[test]
    fn a_room_never_corrected_counts_from_its_first_estimate() {
        assert_eq!(of(&[], None).weight, 0.0);
        assert_eq!(of(&[], Some(NOW)).weight, 0.0);
        assert!(of(&[], Some(NOW - 3.0 * DAY)).weight > 0.99);
    }

    #[test]
    fn a_new_description_starts_over() {
        let events = [(NOW - 9.0 * DAY, CORRECTED), (NOW - 2.0 * DAY, AIRING_ON), (NOW - 60.0, DESCRIBED)];

        let l = of(&events, Some(0.0));

        assert!(l.weight < 0.01, "today's description had no say yet: {}", l.weight);
        assert_eq!((l.disturbed, l.last_correction), (false, None));
    }

    #[test]
    fn airing_and_the_heater_disturb_until_the_next_correction() {
        for (on, off) in [(AIRING_ON, AIRING_OFF), (HEATER_ON, HEATER_OFF)] {
            let c = (NOW - 100.0, CORRECTED);
            assert!(of(&[c, (NOW - 50.0, on)], None).disturbed, "{on} after it");
            assert!(of(&[(NOW - 150.0, on), c, (NOW - 50.0, off)], None).disturbed, "{on} went on over it");
            assert!(!of(&[(NOW - 150.0, on), (NOW - 120.0, off), c], None).disturbed, "{on} was over");
            assert!(of(&[(NOW - 50.0, on)], None).disturbed, "never corrected");
        }
    }
}
