//! A room as named groups of fields: what machines of one fleet share.
//!
//! The fields of a group win or lose together when two machines edit the
//! room at the same time, so a group holds what only makes sense together
//! (the walls belong to the size). Values from another machine pass the
//! same limits as a saved config before they touch anything.

use crate::config::{Described, LearnedOffset, Presence, RoomActivity, RoomConfig};
use crate::physics::{Boundary, Construction, Insulation, RoomGeometry, Surroundings};
use crate::weather::WeatherConfig;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const NAME: &str = "name";
pub const SHAPE: &str = "shape";
pub const TARGET: &str = "target";
pub const WATTAGES: &str = "wattages";
pub const PEOPLE: &str = "people";
pub const CAT: &str = "cat";
pub const AIRING: &str = "airing";
pub const HEATER: &str = "heater";
pub const LEARNED: &str = "learned";

/// What goes on where a machine is, not what the room is like.
pub const SWITCHES: [&str; 4] = [PEOPLE, CAT, AIRING, HEATER];

#[derive(Serialize, Deserialize)]
struct Shape {
    geometry: RoomGeometry,
    insulation: Insulation,
    construction: Construction,
    boundaries: Vec<Boundary>,
    surroundings: Surroundings,
    base_c: f64,
}

#[derive(Serialize, Deserialize)]
struct Wattages {
    person_w: f64,
    cat_w: f64,
    space_heater_w: f64,
}

#[derive(Serialize, Deserialize)]
struct Learned {
    offset_c: f64,
    corrections: u32,
    /// The description it was learned against; older versions don't say.
    #[serde(default)]
    against: Option<Described>,
}

/// The whole room as (group, value).
pub fn of(room: &RoomConfig, activity: RoomActivity) -> Vec<(&'static str, Value)> {
    // Every field by name: a new one doesn't compile until someone decides
    // which group it belongs to, or that it stays on this machine.
    let RoomConfig {
        name,
        away: _, // belongs to the machine
        geometry,
        insulation,
        construction,
        base_c,
        target_c,
        boundaries,
        surroundings,
        space_heater_w,
        person_w,
        cat_w,
        presence: _, // the saved copy of `activity`
        learned: LearnedOffset { offset_c, weight: _, corrections, against },
    } = room;
    let RoomActivity { airing, space_heater, people, cat } = activity;
    vec![
        (NAME, json!(name)),
        (
            SHAPE,
            json!(Shape {
                geometry: *geometry,
                insulation: *insulation,
                construction: *construction,
                boundaries: boundaries.clone(),
                surroundings: *surroundings,
                base_c: *base_c,
            }),
        ),
        (TARGET, json!(target_c)),
        (WATTAGES, json!(Wattages { person_w: *person_w, cat_w: *cat_w, space_heater_w: *space_heater_w })),
        (PEOPLE, json!(people)),
        (CAT, json!(cat)),
        (AIRING, json!(airing)),
        (HEATER, json!(space_heater)),
        (
            LEARNED,
            json!(Learned {
                offset_c: *offset_c,
                corrections: *corrections,
                against: against.or(Some(room.described()))
            }),
        ),
    ]
}

/// Only the groups an edit changed. Sending the others too would undo what
/// another machine is changing right now.
pub fn changed(before: (&RoomConfig, RoomActivity), after: (&RoomConfig, RoomActivity)) -> Vec<(&'static str, Value)> {
    // What it was learned against alone is no edit: sent, it would undo a
    // correction made elsewhere. Started over, there is nothing to undo.
    let value = |room: &RoomConfig| (room.learned.offset_c, room.learned.corrections);
    let learned = value(before.0) != value(after.0) || after.0.learned.started_over_since(&before.0.learned);
    let old = of(before.0, before.1);
    of(after.0, after.1)
        .into_iter()
        .zip(old)
        .filter(|(new, old)| if new.0 == LEARNED { learned } else { new.1 != old.1 })
        .map(|(new, _)| new)
        .collect()
}

/// Whether what was learned elsewhere holds for the room as described here.
pub fn learned_fits(value: &Value, room: &RoomConfig) -> bool {
    Learned::deserialize(value).is_ok_and(|l| l.against.is_none_or(|a| !a.differs(&room.described())))
}

/// Take one group into the room. On an error nothing has changed.
/// `Ok(false)`: a group of a newer version, to be left alone.
pub fn apply(group: &str, value: &Value, room: &mut RoomConfig, activity: &mut RoomActivity) -> Result<bool, String> {
    fn read<T: serde::de::DeserializeOwned>(group: &str, v: &Value) -> Result<T, String> {
        T::deserialize(v).map_err(|e| format!("{group}: {e}"))
    }
    let (mut r, mut a) = (room.clone(), *activity);
    match group {
        NAME => r.name = read(group, value)?,
        SHAPE => {
            let Shape { geometry, insulation, construction, boundaries, surroundings, base_c } = read(group, value)?;
            r = RoomConfig { geometry, insulation, construction, boundaries, surroundings, base_c, ..r };
        }
        TARGET => r.target_c = read(group, value)?,
        WATTAGES => {
            let Wattages { person_w, cat_w, space_heater_w } = read(group, value)?;
            r = RoomConfig { person_w, cat_w, space_heater_w, ..r };
        }
        PEOPLE => a.people = read(group, value)?,
        CAT => a.cat = read(group, value)?,
        AIRING => a.airing = read(group, value)?,
        HEATER => a.space_heater = read(group, value)?,
        LEARNED => {
            let Learned { offset_c, corrections, against } = read(group, value)?;
            let now = r.described();
            let against = against.unwrap_or(now);
            // Described anew on one machine while another one learned: that
            // says nothing about the room as it is described now.
            let (offset_c, corrections, against) =
                if against.differs(&now) { (0.0, 0, now) } else { (offset_c, corrections, against) };
            let same = (offset_c, corrections) == (r.learned.offset_c, r.learned.corrections);
            // Otherwise learned from a correction just now, wherever it was typed.
            let weight = if same { r.learned.weight } else { 0.0 };
            r.learned = LearnedOffset { offset_c, weight, corrections, against: Some(against) };
        }
        _ => return Ok(false),
    }
    r.presence = Presence { people: a.people, cat: a.cat };
    r.validate()?;
    r.presence.validate()?;
    r.learned.validate()?;
    (*room, *activity) = (r, a);
    Ok(true)
}

/// Where the weather is read for, shared by the whole fleet. Rounded, and
/// without the name the user gave the place.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Location {
    pub on: bool,
    pub latitude: f64,
    pub longitude: f64,
}

impl Location {
    pub fn of(w: &WeatherConfig) -> Self {
        let round = |v: f64| (v * 10.0).round() / 10.0;
        Self { on: w.enabled, latitude: round(w.latitude), longitude: round(w.longitude) }
    }

    /// Take a location from another machine. The place's name stays as long
    /// as the place does. On an error nothing has changed.
    pub fn apply(value: &Value, weather: &mut WeatherConfig) -> Result<(), String> {
        let new = Self::deserialize(value).map_err(|e| format!("location: {e}"))?;
        let mut w = weather.clone();
        w.enabled = new.on;
        let old = Self::of(weather);
        if (old.latitude, old.longitude) != (new.latitude, new.longitude) {
            (w.latitude, w.longitude) = (new.latitude, new.longitude);
            w.label.clear();
        }
        // Checked as if it were on: a bad place must not wait for the switch.
        WeatherConfig { enabled: true, ..w.clone() }.validate()?;
        *weather = w;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::physics::{BoundaryKind, Face, Side};

    /// Differs from the default in every field.
    fn office() -> (RoomConfig, RoomActivity) {
        let wall = Boundary {
            name: "Outer wall".into(),
            kind: BoundaryKind::Outdoor,
            area_m2: 9.5,
            u_value: 0.7,
            face: Some(Face::Wall),
            side: Some(Side::Back),
            auto_area: true,
            behind_c: Some(4.5),
            opening: false,
        };
        let room = RoomConfig {
            name: "Office".into(),
            away: true,
            geometry: RoomGeometry { width_m: 4.0, length_m: 6.1, height_m: 2.5 },
            insulation: Insulation::Poor,
            construction: Construction::Heavy,
            base_c: 17.5,
            target_c: 21.0,
            boundaries: vec![wall],
            surroundings: Surroundings { outdoor_c: 1.0, unheated_c: 9.0, heated_c: 20.5, air_changes_per_h: 0.8 },
            space_heater_w: 1500.0,
            person_w: 80.0,
            cat_w: 10.0,
            presence: Presence { people: 3, cat: true },
            learned: LearnedOffset { offset_c: 1.25, weight: 0.4, corrections: 6, ..Default::default() },
        };
        (room, RoomActivity { airing: true, space_heater: true, people: 3, cat: true })
    }

    #[test]
    fn a_room_arrives_whole_except_for_what_belongs_to_the_machine() {
        let (room, activity) = office();
        let (mut r, mut a) = (RoomConfig::default(), RoomActivity::default());
        for (group, value) in of(&room, activity) {
            // Through text, as on a real link.
            let value: Value = serde_json::from_str(&value.to_string()).unwrap();
            assert_eq!(apply(group, &value, &mut r, &mut a), Ok(true), "{group}");
        }
        let learned = LearnedOffset { weight: 0.0, against: Some(room.described()), ..room.learned };
        let expected = RoomConfig { away: false, learned, ..room.clone() };
        assert_eq!(json!(r), json!(expected));
        assert_eq!(a, activity);
        assert!(changed((&r, a), (&room, activity)).is_empty(), "nothing left to send back");
    }

    #[test]
    fn every_group_is_one_edit_and_nothing_else_goes_along() {
        let base = (RoomConfig::default(), RoomActivity::default());
        let (full, activity) = office();
        // What was learned goes with a description: with the same one here.
        let learned = RoomConfig { learned: full.learned, ..base.0.clone() };
        let learned = of(&learned, base.1).into_iter().filter(|(g, _)| *g == LEARNED);
        for (group, value) in of(&full, activity).into_iter().filter(|(g, _)| *g != LEARNED).chain(learned) {
            let (mut r, mut a) = base.clone();
            apply(group, &value, &mut r, &mut a).unwrap();
            let sent = changed((&base.0, base.1), (&r, a));
            assert_eq!(sent, [(group, value)]);
        }
        let away = RoomConfig { away: true, ..base.0.clone() };
        assert!(changed((&base.0, base.1), (&away, base.1)).is_empty());
    }

    #[test]
    fn nonsense_changes_nothing() {
        let (room, activity) = office();
        let shape = |edit: fn(&mut Value)| {
            let mut v = of(&room, activity).remove(1).1;
            edit(&mut v);
            v
        };
        for (group, value) in [
            (NAME, json!("x".repeat(41))),
            (NAME, json!("two\nlines")),
            (NAME, json!(5)),
            (SHAPE, json!({})),
            (SHAPE, shape(|v| v["geometry"]["width_m"] = json!(1e6))),
            (SHAPE, shape(|v| v["boundaries"][0]["u_value"] = json!(-1))),
            (SHAPE, shape(|v| v["insulation"] = json!("magic"))),
            (SHAPE, shape(|v| v["base_c"] = json!(null))),
            (TARGET, json!(90)),
            (TARGET, json!("warm")),
            (WATTAGES, json!({"person_w": 70, "cat_w": 1e9, "space_heater_w": 2000})),
            (PEOPLE, json!(21)),
            (PEOPLE, json!(-1)),
            (CAT, json!("yes")),
            (LEARNED, json!({"offset_c": 11, "corrections": 1})),
            (LEARNED, json!({"offset_c": 1, "corrections": -1})),
        ] {
            let (mut r, mut a) = (room.clone(), activity);
            assert!(apply(group, &value, &mut r, &mut a).is_err(), "{group} {value}");
            assert_eq!((json!(r), a), (json!(room), activity), "{group} {value}");
        }
    }

    #[test]
    fn newer_versions_may_add_groups_and_fields() {
        let (mut r, mut a) = office();
        let before = json!(r);
        assert_eq!(apply("lamps", &json!(4), &mut r, &mut a), Ok(false));
        let mut shape = of(&r, a).remove(1).1;
        shape["ceiling_fan"] = json!(true);
        assert_eq!(apply(SHAPE, &shape, &mut r, &mut a), Ok(true));
        assert_eq!(json!(r), before);
    }

    #[test]
    fn a_correction_learned_elsewhere_restarts_the_weight_once() {
        let (mut r, mut a) = office();
        let same = json!({"offset_c": 1.25, "corrections": 6});
        apply(LEARNED, &same, &mut r, &mut a).unwrap();
        assert_eq!(r.learned.weight, 0.4, "reading it again at the next start changes nothing");
        apply(LEARNED, &json!({"offset_c": 2.0, "corrections": 7}), &mut r, &mut a).unwrap();
        assert_eq!((r.learned.offset_c, r.learned.weight, r.learned.corrections), (2.0, 0.0, 7));
    }

    #[test]
    fn what_was_learned_against_another_description_is_not_taken() {
        let (room, activity) = office();
        let learned = of(&room, activity).pop().unwrap().1;
        let taken_with_base = |base_c: f64| {
            let (mut r, mut a) = (RoomConfig { base_c, learned: Default::default(), ..room.clone() }, activity);
            apply(LEARNED, &learned, &mut r, &mut a).unwrap();
            r.learned.offset_c
        };

        assert_eq!(taken_with_base(room.base_c), 1.25);
        assert_eq!(taken_with_base(room.base_c + 0.2), 1.25, "hardly another room");
        assert_eq!(taken_with_base(room.base_c + 4.0), 0.0, "two machines edited it apart");
    }

    #[test]
    fn a_location_is_shared_rounded_and_without_its_name() {
        let w = WeatherConfig { enabled: true, label: "My street".into(), latitude: 12.3456, longitude: -65.4321 };
        let v = json!(Location::of(&w));
        assert_eq!(v, json!({"on": true, "latitude": 12.3, "longitude": -65.4}));
        // The same place keeps its name and its own precision.
        let mut own = w.clone();
        Location::apply(&v, &mut own).unwrap();
        assert_eq!(own, w);
        let mut other = WeatherConfig { label: "Elsewhere".into(), ..Default::default() };
        Location::apply(&v, &mut other).unwrap();
        let expected = WeatherConfig { enabled: true, label: String::new(), latitude: 12.3, longitude: -65.4 };
        assert_eq!(other, expected);
        for bad in [json!({"on": false, "latitude": 95, "longitude": 0}), json!({"on": true}), json!(null)] {
            assert!(Location::apply(&bad, &mut other).is_err(), "{bad}");
            assert_eq!(other, expected);
        }
    }
}
