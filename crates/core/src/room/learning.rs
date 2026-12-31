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
    /// How much of the next error the base temperature could have caused: 0
    /// right after a correction, towards 1 after a few time constants. Two
    /// corrections in a row barely change what was learned.
    pub weight: f64,
    /// Airing or the space heater since the last correction or new description.
    pub disturbed: bool,
    /// Unix seconds; `None` too when the room was described anew since.
    pub last_correction: Option<f64>,
}

impl Learning {
    const GAIN: f64 = 0.7;
    const SOFT: f64 = 0.15;
    const STEP_MAX_C: f64 = 6.0;

    /// Time passes: the base temperature gets its say, and airing or the
    /// space heater means the next correction teaches nothing.
    pub fn passed(&mut self, seconds: f64, model: &RoomModel, activity: RoomActivity) {
        if model.heat_capacity_j_per_k > 0.0 && seconds > 0.0 {
            let k = (-seconds * model.loss_w_per_k / model.heat_capacity_j_per_k).exp();
            self.weight = (1.0 - (1.0 - self.weight) * k).clamp(0.0, 1.0);
        }
        self.disturbed |= activity.airing || activity.space_heater;
    }

    /// A correction, `error_c` = entered − model: what is known from now on.
    pub fn corrected(&mut self, learned: LearnedOffset, error_c: f64) -> LearnedOffset {
        let w = std::mem::take(&mut self.weight);
        if std::mem::take(&mut self.disturbed) || !error_c.is_finite() || w <= 0.05 {
            return learned;
        }

        let step = (error_c * w / (w * w + Self::SOFT)).clamp(-Self::STEP_MAX_C, Self::STEP_MAX_C);
        let offset_c = (learned.offset_c + Self::GAIN * step).clamp(-LearnedOffset::MAX_C, LearnedOffset::MAX_C);

        LearnedOffset { offset_c, corrections: learned.corrections + 1, ..learned }
    }

    /// How far off the estimate may be, K: nine times out of ten the room is
    /// within this. Half a degree right after a correction (nobody reads a
    /// thermometer better), more as the base temperature gets its say again:
    /// up to what is left once corrections taught something, or up to what a
    /// bare description is worth. The numbers come from the made-up rooms in
    /// `tests/room_sim.rs`, which also check that this is neither too narrow
    /// nor uselessly wide.
    /// `corrected`: somebody ever said how warm it is. `weather`: the outdoor
    /// temperature is followed, not guessed.
    pub fn doubt_c(&self, learned: LearnedOffset, corrected: bool, weather: bool) -> f64 {
        const JUST_CORRECTED: f64 = 0.5;
        const DESCRIBED_ONLY: f64 = 3.4;
        let later = match (learned.corrections, weather) {
            (0, _) => DESCRIBED_ONLY,
            (_, true) => 1.7,
            (_, false) => 1.9,
        };

        if corrected {
            JUST_CORRECTED + (later - JUST_CORRECTED) * self.weight
        } else {
            DESCRIBED_ONLY
        }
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
        let last_correction = start.filter(|&i| v[i].1 == CORRECTED).map(|i| v[i].0);
        let mut learning = Self { disturbed, last_correction, ..Default::default() };
        if let Some(from) = start.map(|i| v[i].0).or(running_since) {
            learning.passed(now - from, model, RoomActivity::default());
        }

        learning
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: f64 = 86_400.0;
    const NOW: f64 = 1.0e9;

    /// Time constant about 5.6 h.
    const ROOM: RoomModel = RoomModel { heat_capacity_j_per_k: 2.0e6, loss_w_per_k: 100.0 };
    const CALM: RoomActivity = RoomActivity { airing: false, space_heater: false, people: 0, cat: false };

    fn of(events: &[(f64, &str)], running_since: Option<f64>) -> Learning {
        Learning::of(events.iter().copied(), running_since, NOW, &ROOM)
    }

    /// After `days` without a correction.
    fn after(days: f64) -> Learning {
        let mut l = Learning::default();
        l.passed(days * DAY, &ROOM, CALM);

        l
    }

    #[test]
    fn learning_from_corrections() {
        let nothing = LearnedOffset::default();
        assert_eq!(after(2.0).corrected(nothing, 0.0).offset_c, 0.0, "no error, no change");

        // A minute apart: the second barely moves it.
        let mut l = after(2.0);
        let first = l.corrected(nothing, 2.0);
        assert!(first.offset_c > 1.0, "{first:?}");
        l.passed(60.0, &ROOM, CALM);
        let second = l.corrected(first, 2.0);
        assert!((second.offset_c - first.offset_c).abs() < 0.05, "{second:?}");

        // Airing since the last correction: nothing learned, weight reset.
        let mut l = after(1.0);
        l.passed(1.0, &ROOM, RoomActivity { airing: true, ..CALM });
        assert_eq!(l.corrected(nothing, 3.0), nothing);
        assert_eq!((l.weight, l.disturbed), (0.0, false));

        let nearly_all = LearnedOffset { offset_c: 9.5, corrections: 9, ..Default::default() };
        assert_eq!(after(9.0).corrected(nearly_all, 50.0).offset_c, LearnedOffset::MAX_C);
    }

    #[test]
    fn a_wrong_base_is_learned_in_a_few_corrections() {
        // The room really settles 2.5 °C warmer than described. Each
        // correction every 2 days sees the remaining error (steady state).
        let truth = 2.5;
        let mut learned = LearnedOffset::default();
        for _ in 0..4 {
            learned = after(2.0).corrected(learned, truth - learned.offset_c);
        }
        assert!((learned.offset_c - truth).abs() < 0.3, "{learned:?}");
        assert_eq!(learned.corrections, 4);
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
