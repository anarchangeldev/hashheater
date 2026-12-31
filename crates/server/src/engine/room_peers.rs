//! The other machines in the same room, as the fleet's snapshots show them:
//! their heat, and a correction one of them was given.

use super::*;

/// The most heat one other machine may claim, W (its figure comes over the
/// network, so it is capped).
pub(super) const MAX_PEER_HEAT_W: f64 = 5000.0;

/// Room names match ignoring case (any language) and surrounding spaces.
pub fn same_room_name(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    !a.is_empty() && a.to_lowercase() == b.to_lowercase()
}

/// Snapshots of the other machines in the same room: online, the same room
/// name, not away, both real or both simulated. Nobody while this machine
/// is away or its room has no name.
pub(super) fn same_room<'a>(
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
pub(super) const CORRECTION_MAX_AGE: Duration = Duration::from_secs(20 * 60);
/// At most one correction from another machine per this long.
pub(super) const REMOTE_CORRECTION_EVERY: Duration = Duration::from_secs(60);

/// A correction, here or taken over from another machine in the room.
#[derive(Debug, Clone)]
pub(super) struct Correction {
    pub(super) id: String,
    pub(super) origin: Option<String>,
    pub(super) temp_c: f64,
    pub(super) at: Instant,
}

/// A correction another machine in the same room publishes: valid, recent,
/// newer than `since` and not the one we already have. The newest wins.
pub(super) fn remote_correction(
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
