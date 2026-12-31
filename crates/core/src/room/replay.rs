//! The room's past run through the model again: the same computation for
//! what a machine stored and for the made-up rooms of `tests/room_sim.rs`,
//! so a change of the model is judged by both.

use crate::config::{LearnedOffset, RoomActivity, RoomConfig};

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
    let (mut airing, mut disturbed) = (false, false);
    let thermal = |room: &RoomConfig, airing| room.thermal(RoomActivity { airing, ..Default::default() });
    let mut now = thermal(&room, airing);
    past.iter()
        .map(|m| {
            let outdoor_c = m.outdoor_c.unwrap_or(room.surroundings.outdoor_c);
            if (outdoor_c, m.airing) != (room.surroundings.outdoor_c, airing) {
                (room.surroundings.outdoor_c, airing) = (outdoor_c, m.airing);
                now = thermal(&room, airing);
            }
            room_c = now.model.temperature_after(room_c, now.base_c, m.heat_w, m.seconds);
            room.learned.advance(m.seconds, &now.model);
            disturbed |= m.airing || m.space_heater;
            let shown = Shown { room_c, learned: room.learned };
            if let Some(typed_c) = m.typed_c {
                if learning {
                    room.learned.learn(typed_c - room_c, disturbed);
                    now = thermal(&room, airing);
                }
                disturbed = false;
                room_c = typed_c;
            }

            shown
        })
        .collect()
}
