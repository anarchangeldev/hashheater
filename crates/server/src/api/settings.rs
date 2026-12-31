//! Settings, the room and what goes on in it.

use crate::*;

pub(crate) async fn get_config(State(st): State<AppState>, caller: Caller) -> Response {
    Json(config_for(&st.settings.get(), caller)).into_response()
}

/// The settings as `caller` may see them.
pub(crate) fn config_for(c: &Config, caller: Caller) -> serde_json::Value {
    full_config_json(&caller.sees(c.clone()))
}

/// The config file leaves out heat values that equal the detected defaults;
/// the API always returns every value, so UIs can show them.
pub(crate) fn full_config_json(c: &Config) -> serde_json::Value {
    let mut v = serde_json::to_value(c).unwrap_or_default();
    v["heat"] = serde_json::json!({
        "rest_of_system_w": c.heat.rest_of_system_w,
        "psu_efficiency": c.heat.psu_efficiency,
        "case_airflow_cfm": c.heat.case_airflow_cfm,
    });
    v
}

/// What the room learned was learned against `current` and says nothing about
/// `new`: another description, or another outdoor temperature (the weather's
/// instead of the setting).
fn described_anew(current: &Config, new: &Config) -> bool {
    current.room.description_changed(&new.room) || current.weather.enabled != new.weather.enabled
}

/// What a saved settings page may change: `new`, with everything that has
/// a route of its own or is learned kept from `current`.
pub(crate) fn page_settings(current: &Config, mut new: Config, local: bool) -> Config {
    // The fleet setting only changes through /api/fleet (local + token).
    new.fleet = current.fleet.clone();
    // The heat load intensity is set through /api/workload.
    new.workload.intensity_pct = current.workload.intensity_pct;
    new.workload.last_mode = current.workload.last_mode;
    // Mining (wallet, miner binary) changes only through /api/workload/mining.
    new.workload.mining = current.workload.mining.clone();
    // Who is in the room changes through /api/room/activity.
    new.room.presence = current.room.presence;
    // Other machines don't see who folds or where this machine is, so they
    // can't change it.
    if !local {
        new.workload.folding = current.workload.folding.clone();
        new.weather = current.weather.clone();
    }
    // What the room learned changes only by learning (reset: PATCH
    // /api/room), unless the room is now described differently enough
    // that it was learned against something else.
    new.room.learned = if described_anew(current, &new) { Default::default() } else { current.room.learned };
    // Choosing a room sensor is a setting; its learned offset is not.
    if new.room_sensor.sensor_id == current.room_sensor.sensor_id {
        new.room_sensor = current.room_sensor.clone();
    } else {
        new.room_sensor.offset_c = 0.0;
        new.room_sensor.calibrations = 0;
    }

    new
}

/// Save what a settings page sent: `page` makes the settings it means from
/// the current ones.
pub(crate) fn save_page(
    st: &AppState,
    caller: Caller,
    page: impl FnOnce(&Config) -> Result<Config, String>,
) -> Response {
    let saved = st.settings.change(|c| {
        let new = page_settings(c, page(c)?, caller.is_here());
        let described = described_anew(c, &new);
        *c = new;

        Ok((c.clone(), described))
    });

    match saved {
        Ok((new, described)) => {
            if described {
                log_described(st);
            }

            Json(config_for(&new, caller)).into_response()
        }
        Err(e) => refused(e),
    }
}

pub(crate) async fn put_config(
    State(st): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    Json(new): Json<Config>,
) -> Response {
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }

    save_page(&st, caller, |_| Ok(new))
}

/// `change` laid over `onto`: objects field by field, anything else whole.
pub(crate) fn merge_json(onto: &mut serde_json::Value, change: serde_json::Value) {
    match (onto, change) {
        (serde_json::Value::Object(onto), serde_json::Value::Object(change)) => {
            for (k, v) in change {
                merge_json(onto.entry(k).or_insert(serde_json::Value::Null), v);
            }
        }
        (onto, change) => *onto = change,
    }
}

/// Change only the settings named in the body, e.g.
/// `{"room": {"target_c": 22.5}, "electricity": {"currency": "EUR"}}`;
/// everything else stays as it is now. A list (the walls) is one value.
pub(crate) async fn patch_config(
    State(st): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    Json(change): Json<serde_json::Map<String, serde_json::Value>>,
) -> Response {
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }

    // Said out loud, where a whole saved page would quietly keep them.
    let private = ["/weather", "/workload/folding", "/room/presence"];
    let change = serde_json::Value::from(change);
    if !caller.is_here() && private.iter().any(|path| change.pointer(path).is_some()) {
        let why = "the weather place, who folds and who is in the room can only be changed on that machine";
        return (StatusCode::FORBIDDEN, why).into_response();
    }

    save_page(&st, caller, |current| {
        let mut json = serde_json::to_value(current).map_err(|e| e.to_string())?;
        merge_json(&mut json, change);

        serde_json::from_value(json).map_err(|e| e.to_string())
    })
}

/// Change only the room fields named in the body, e.g.
/// `{"target_c": 22.5}` or `{"name": "Office", "away": false}`; everything
/// else stays as it is now. What it learned changes only from this machine,
/// who is in the room only through /api/room/activity.
pub(crate) async fn patch_room(
    State(st): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    Json(change): Json<serde_json::Map<String, serde_json::Value>>,
) -> Response {
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }

    let local = caller.is_here();
    let saved = st.settings.change(|c| {
        let mut room = serde_json::to_value(&c.room).map_err(|e| e.to_string())?;
        // Left out of the file while false, a field all the same.
        room["away"] = c.room.away.into();
        let mut sets_learned = false;
        for (k, v) in change {
            if k == "presence" || (k == "learned" && !local) {
                continue;
            }
            if room.get(&k).is_none() {
                return Err(format!("unknown room field: {k}"));
            }
            sets_learned |= k == "learned";
            room[k] = v;
        }
        let new: hashheater_core::config::RoomConfig =
            serde_json::from_value(room).map_err(|e| format!("room: {e}"))?;
        // Learned against the old description: start over after a real change.
        let described = !sets_learned && c.room.description_changed(&new);
        c.room = new;
        if described {
            c.room.learned = Default::default();
        }

        Ok((RoomDescription::of(&c.room), described))
    });

    match saved {
        Ok((room, described)) => {
            if described {
                log_described(&st);
            }

            Json(room).into_response()
        }
        Err(e) => refused(e),
    }
}

/// The room is described differently now: corrections from before don't
/// say anything about today's model (model-report starts after this).
pub(crate) fn log_described(st: &AppState) {
    let Some(store) = &st.store else { return };
    let ts =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    if let Ok(mut s) = store.lock() {
        let _ = s.log_described(ts);
    }
}

#[derive(Deserialize)]
pub(crate) struct Observation {
    temp_c: f64,
}

pub(crate) async fn observe_room(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(o): Json<Observation>,
) -> Response {
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    if !(o.temp_c.is_finite() && (-30.0..=50.0).contains(&o.temp_c)) {
        return (StatusCode::UNPROCESSABLE_ENTITY, "temperature must be between -30 and 50 °C").into_response();
    }
    st.observation.set(o.temp_c);
    StatusCode::NO_CONTENT.into_response()
}

/// This machine's room description, without who is in it. Readable by the
/// fleet, so machines in the same room can copy it.
pub(crate) async fn room_description(State(st): State<AppState>) -> Response {
    Json(st.settings.read(|c| RoomDescription::of(&c.room))).into_response()
}

#[derive(Deserialize)]
pub(crate) struct ActivityChange {
    airing: Option<bool>,
    space_heater: Option<bool>,
    people: Option<u8>,
    cat: Option<bool>,
}

/// "I'm airing the room" / "the space heater is on" — changes the model
/// right away and is logged for calibration. Who is in the room is set only
/// from this machine.
pub(crate) async fn set_activity(
    State(st): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    Json(c): Json<ActivityChange>,
) -> Response {
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    if !caller.is_here() && (c.people.is_some() || c.cat.is_some()) {
        return (StatusCode::FORBIDDEN, "who is in the room can only be changed on that machine").into_response();
    }
    if let Err(why) = (Presence { people: c.people.unwrap_or(0), cat: false }).validate() {
        return (StatusCode::UNPROCESSABLE_ENTITY, why).into_response();
    }
    let now = st.activity.update(|a| {
        if let Some(v) = c.airing {
            a.airing = v;
        }
        if let Some(v) = c.space_heater {
            a.space_heater = v;
        }
        if let Some(v) = c.people {
            a.people = v;
        }
        if let Some(v) = c.cat {
            a.cat = v;
        }
    });

    caller.json(now)
}
