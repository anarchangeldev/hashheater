//! The Philips Hue bridge: find it, pair, choose its room, forget it. This
//! machine's alone, and the token on every request: even reading says
//! which lamps are lit.

use crate::*;
use hashheater_core::smart::hue::PairError;
use std::net::{IpAddr, Ipv4Addr};

/// What the Hue card shows. Never the key or the certificate.
fn status(st: &AppState) -> serde_json::Value {
    let cfg = st.settings.read(|c| c.smart.hue.clone());
    let polled = st.hue.polled();
    let now = std::time::Instant::now();
    let seen = polled.seen.as_ref().filter(|_| polled.fresh(now).is_some()).map(|(seen, at)| {
        serde_json::json!({
            "lit": seen.lit,
            "temperature_c": seen.temperatures.first().map(|(_, c)| c),
            "temperatures": seen.temperatures,
            "age_s": now.saturating_duration_since(*at).as_secs_f64(),
        })
    });
    let rooms: Vec<_> = polled.rooms.iter().map(|(id, name)| serde_json::json!({ "id": id, "name": name })).collect();

    serde_json::json!({
        "paired": cfg.paired(),
        "enabled": cfg.enabled,
        "polling": st.hue.is_running(),
        "address": cfg.address,
        "bridge_id": cfg.bridge_id,
        "room_id": cfg.room_id,
        "rooms": rooms,
        "seen": seen,
        "error": polled.error,
    })
}

pub(crate) async fn hue_status(State(st): State<AppState>, _: OnlyHere, _: Token) -> Response {
    Json(status(&st)).into_response()
}

/// Bridges on the home network, found over mDNS (never Philips' cloud).
pub(crate) async fn hue_discover(_: OnlyHere, _: Token) -> Response {
    let found = tokio::task::spawn_blocking(|| crate::hue::discover(std::time::Duration::from_secs(4))).await;
    match found {
        Ok(Ok(bridges)) => Json(bridges).into_response(),
        Ok(Err(why)) => (StatusCode::BAD_GATEWAY, format!("looking for a bridge failed: {why}")).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// A bridge's address as typed: a private IPv4 address, by the same rule
/// as fleet machines. A host name is no address.
fn bridge_address(typed: &str) -> Option<Ipv4Addr> {
    match typed.trim().parse::<IpAddr>().ok().filter(crate::fleet::usable)? {
        IpAddr::V4(v4) => Some(v4),
        IpAddr::V6(_) => None,
    }
}

/// A missing address is refused like a wrong one, after the token.
#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct PairRequest {
    address: String,
}

/// Pair with the bridge at a private address (its button pressed just
/// before), keep the key and its certificate, and start polling.
pub(crate) async fn hue_pair(
    State(st): State<AppState>,
    _: OnlyHere,
    _: Token,
    Json(r): Json<PairRequest>,
) -> Response {
    let Some(address) = bridge_address(&r.address) else {
        let why = "the bridge's address on the home network, like 192.168.1.20 (a private IPv4 address)";
        return (StatusCode::UNPROCESSABLE_ENTITY, why).into_response();
    };

    let link = st.hue.clone();
    let paired = tokio::task::spawn_blocking(move || link.pair(address, &crate::fleet::host_name())).await;
    let paired = match paired {
        Ok(Ok(paired)) => paired,
        Ok(Err(e @ (PairError::PressTheButton | PairError::TooOld | PairError::NotABridge))) => {
            return (StatusCode::CONFLICT, e.to_string()).into_response();
        }
        Ok(Err(e)) => return (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let saved = st.settings.change(|c| {
        let hue = &mut c.smart.hue;
        hue.forget();
        hue.enabled = true;
        hue.address = Some(address.to_string());
        hue.bridge_id = paired.bridge_id;
        hue.key = Some(paired.key.expose().to_string());
        hue.set_pin(paired.pin);
        // An id the bridge says that the config can't keep must not undo a
        // pairing the bridge already accepted.
        if hue.validate().is_err() {
            hue.bridge_id.clear();
        }

        Ok(())
    });
    if let Err(e) = saved {
        return refused(e);
    }
    st.hue.start(&st.settings);

    Json(status(&st)).into_response()
}

#[derive(Deserialize)]
pub(crate) struct HueChange {
    room_id: Option<String>,
    enabled: Option<bool>,
}

/// Choose the Hue room, or switch Hue on and off.
pub(crate) async fn hue_change(
    State(st): State<AppState>,
    _: OnlyHere,
    _: Token,
    Json(change): Json<HueChange>,
) -> Response {
    let saved = st.settings.change(|c| {
        let hue = &mut c.smart.hue;
        if let Some(room) = &change.room_id {
            hue.room_id = Some(room.trim().to_string()).filter(|r| !r.is_empty());
        }
        if let Some(on) = change.enabled {
            hue.enabled = on;
        }

        Ok(())
    });
    if let Err(e) = saved {
        return refused(e);
    }
    match change.enabled {
        Some(true) => {
            st.hue.start(&st.settings);
        }
        Some(false) => st.hue.stop(),
        None => {}
    }
    if change.room_id.is_some() {
        st.hue.again();
    }

    Json(status(&st)).into_response()
}

/// Forget the bridge: its key, certificate and room. Polling stops.
pub(crate) async fn hue_forget(State(st): State<AppState>, _: OnlyHere, _: Token) -> Response {
    if let Err(e) = st.settings.change(|c| {
        c.smart.hue.forget();
        Ok(())
    }) {
        return refused(e);
    }
    st.hue.stop();

    Json(status(&st)).into_response()
}
