//! The MQTT broker: set, shown and forgotten on this machine only, with the
//! token. Other machines don't learn whether there is one.

use crate::mqtt::{Link, Mqtt, Setup};
use crate::*;

/// What this machine's own pages show: where the broker is and who logs
/// in, never the password.
fn view(mqtt: &Mqtt) -> Response {
    let (setup, status) = (mqtt.setup(), mqtt.status());
    let (link, error) = match status.link {
        Link::Off => ("off", None),
        Link::Connecting => ("connecting", None),
        Link::Connected => ("connected", None),
        Link::Failed(why) => ("failed", Some(why.sentence())),
    };

    Json(serde_json::json!({
        "enabled": setup.as_ref().is_some_and(|s| s.enabled),
        "host": setup.as_ref().map(|s| s.host),
        "port": setup.as_ref().map(|s| s.port),
        "user": setup.as_ref().map(|s| s.user.as_str()),
        "password_set": setup.as_ref().is_some_and(|s| !s.password.is_empty()),
        "link": link,
        "error": error,
        // Still in Home Assistant, though turned off or forgotten here.
        "left_behind": status.left_behind,
    }))
    .into_response()
}

/// The answer to a change, once the old broker was told to forget this
/// machine or turned out not to be reachable: the answer says which.
async fn settled(mqtt: &Mqtt, change: u64) -> Response {
    mqtt.settled(change).await;

    view(mqtt)
}

/// Simulated runs talk to no broker.
fn not_here() -> Response {
    (StatusCode::NOT_FOUND, "MQTT is not available in a simulated run").into_response()
}

pub(crate) async fn get_mqtt(State(st): State<AppState>, _: OnlyHere, _: Token) -> Response {
    st.mqtt.as_ref().map_or_else(not_here, view)
}

#[derive(Deserialize)]
pub(crate) struct MqttChange {
    enabled: bool,
    host: String,
    port: u16,
    #[serde(default)]
    user: String,
    /// Left out: the saved one, as long as broker and user stay the same.
    /// Empty: none, also when one was saved.
    password: Option<String>,
}

pub(crate) async fn put_mqtt(State(st): State<AppState>, _: OnlyHere, _: Token, Json(c): Json<MqttChange>) -> Response {
    let Some(mqtt) = &st.mqtt else { return not_here() };
    let refuse = |why: String| (StatusCode::UNPROCESSABLE_ENTITY, why).into_response();
    let Ok(host) = c.host.trim().parse() else {
        return refuse("the broker's address has to be an IPv4 address, like 192.168.1.5".into());
    };
    // A saved password never goes to another broker or user than it was typed for.
    let same = |old: &Setup| (old.host, old.port, &old.user) == (host, c.port, &c.user);
    let saved = mqtt.setup().filter(same).map(|old| old.password);
    let password = c.password.or(saved).unwrap_or_default();

    match mqtt.set(Some(Setup { enabled: c.enabled, host, port: c.port, user: c.user, password })) {
        Ok(change) => settled(mqtt, change).await,
        Err(why) => refuse(why),
    }
}

pub(crate) async fn forget_mqtt(State(st): State<AppState>, _: OnlyHere, _: Token) -> Response {
    let Some(mqtt) = &st.mqtt else { return not_here() };

    match mqtt.set(None) {
        Ok(change) => settled(mqtt, change).await,
        Err(why) => (StatusCode::INTERNAL_SERVER_ERROR, why).into_response(),
    }
}
