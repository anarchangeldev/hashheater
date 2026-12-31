//! HashHeater local server: JSON API, live WebSocket, Prometheus metrics and
//! the web dashboard — all from one port.
//!
//! | Route | Auth | |
//! |---|---|---|
//! | `GET /api/snapshot` | – | latest snapshot |
//! | `GET /api/ws` | – | snapshot every second |
//! | `GET /api/config` | – | current config |
//! | `PUT /api/config` | token | replace config |
//! | `PATCH /api/config` | token | change only the fields named |
//! | `GET /api/history?series=heat_w&from=&to=` | – | stored points |
//! | `GET /api/events?limit=` | – | event log |
//! | `GET /api/workload` | – | workload + guard status |
//! | `POST /api/workload` | token | `{mode?, intensity_pct?}` (remembered in config) |
//! | `GET /api/workload/mining` | – | miner setup (wallet hidden from other machines) |
//! | `PUT /api/workload/mining` | local + token | replace the miner setup |
//! | `GET /api/workload/mining/status` | – | profitability per profile, active profile, last switch |
//! | `GET /api/workload/science/status` | – | Folding@home client, units, resources |
//! | `GET /metrics` | – | Prometheus text format |
//! | `GET /*` | – | dashboard (static files) |
//!
//! Every route passes the Host/Origin guard.
//!
//! What other machines see follows one rule (docs/privacy.md): hide only
//! what is sensitive or can be abused — the API token, the Folding@home
//! passkey, mining wallets and pool passwords, miner and script paths and
//! arguments, and who is in the room (people, the cat). Everything else may be
//! seen. A new route that returns any of those must redact them for peers
//! that are not this machine; `lan_peers_see_nothing_private_anywhere`
//! walks every GET route.

pub mod app;
#[cfg(feature = "embed-ui")]
mod embedded;
pub mod engine;
pub mod fleet;
pub mod fleet_join;
pub mod fleet_link;
pub mod join;
pub mod lan;
pub mod link;
pub mod room_sync;
pub mod security;

/// Where the dashboard files come from.
#[derive(Debug, Clone)]
pub enum UiSource {
    /// A folder on disk, e.g. `ui/dist` during development.
    Dir(PathBuf),
    /// Baked into the binary (`embed-ui` feature).
    #[cfg(feature = "embed-ui")]
    Embedded,
    None,
}

impl UiSource {
    /// Embedded if compiled in, otherwise the first folder that has an `index.html`.
    pub fn detect(explicit: Option<PathBuf>, candidates: &[PathBuf]) -> Self {
        if let Some(d) = explicit {
            return UiSource::Dir(d);
        }
        #[cfg(feature = "embed-ui")]
        {
            let _ = candidates;
            UiSource::Embedded
        }
        #[cfg(not(feature = "embed-ui"))]
        {
            candidates.iter().find(|d| d.join("index.html").is_file()).cloned().map_or(UiSource::None, UiSource::Dir)
        }
    }

    pub fn describe(&self) -> String {
        match self {
            UiSource::Dir(d) => d.display().to_string(),
            #[cfg(feature = "embed-ui")]
            UiSource::Embedded => "built in".into(),
            UiSource::None => "not found — build it with `npm --prefix ui run build`".into(),
        }
    }
}

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use engine::{remember, ActivityHandle, LatestSnapshot, RoomObservation};
use hashheater_core::config::{Config, RoomDescription};
use hashheater_core::settings::{ChangeError, Settings};
use hashheater_core::storage::Store;
use security::Guard;
use serde::Deserialize;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct AppState {
    pub latest: LatestSnapshot,
    pub settings: Settings,
    /// Read connection to the history database (the engine has its own writer).
    pub store: Option<Arc<Mutex<Store>>>,
    pub guard: Arc<Guard>,
    pub observation: RoomObservation,
    pub activity: ActivityHandle,
    /// Fleet on/off and the other members.
    pub fleet: Arc<lan::FleetControl>,
    /// Heat load and component guard (owned by the engine).
    pub workload: hashheater_core::workload::SharedWorkload,
    /// Mining profiles' profitability and the switcher (wallets not included).
    pub mining: hashheater_core::workload::miner::MiningHandle,
    /// Folding@home client details (`None` with simulated hardware).
    pub science: Option<hashheater_core::workload::folding::FoldingHandle>,
    /// Outdoor temperature from the weather.
    pub weather: hashheater_core::weather::WeatherHandle,
    /// Encrypted links to the fleet (`None` for simulated instances, which
    /// share the real install's id).
    pub link: Option<Arc<fleet_link::Hub>>,
    /// Requests to join, as a member (one open at a time).
    pub join_desk: Arc<fleet_join::Desk>,
    /// This machine asking to join.
    pub joining: Arc<fleet_join::JoinDesk>,
    /// The shared room (with a fleet hub).
    pub sync: Option<Arc<room_sync::RoomSync>>,
}

pub fn router(state: AppState, ui: UiSource) -> Router {
    let api = Router::new()
        .route("/api/snapshot", get(snapshot))
        .route("/api/ws", get(ws))
        .route("/api/config", get(get_config).put(put_config).patch(patch_config))
        .route("/api/room", get(room_description).patch(patch_room))
        .route("/api/fleet/room/{name}", get(fleet_room))
        .route("/api/room/observe", post(observe_room))
        .route("/api/room/activity", post(set_activity))
        .route("/api/fleet", get(fleet_view).put(set_fleet))
        .route("/api/fleet/members/{name}", axum::routing::delete(forget_member))
        .route("/api/fleet/link", get(fleet_link_ws))
        .route("/api/fleet/links", get(fleet_links))
        .route("/api/fleet/join", get(fleet_join_ws))
        .route("/api/fleet/requests", get(join_requests).post(decide_join))
        .route("/api/fleet/joining", get(joining_state).post(start_joining))
        .route("/api/fleet/joining/confirm", post(confirm_joining))
        .route("/api/rooms", get(rooms_list))
        .route("/api/rooms/move", post(rooms_move))
        .route("/api/rooms/main", post(rooms_main))
        .route("/api/fleet/password", get(get_fleet_password).post(set_fleet_password).delete(forget_fleet_password))
        .route("/api/workload", get(workload_status).post(set_workload))
        .route("/api/workload/mining", get(get_mining).put(put_mining))
        .route("/api/providers/{id}/start", post(start_provider))
        .route("/api/workload/mining/status", get(mining_status))
        .route("/api/workload/science/status", get(science_status))
        .route("/api/history", get(history))
        .route("/api/events", get(events))
        .route("/api/sessions", get(sessions))
        .route("/api/weather", get(weather_status))
        .route("/metrics", get(metrics));

    let app = match ui {
        #[cfg(feature = "embed-ui")]
        UiSource::Embedded => api.fallback(embedded::serve),
        UiSource::Dir(dir) => {
            let index = dir.join("index.html");
            api.fallback_service(
                tower_http::services::ServeDir::new(dir).fallback(tower_http::services::ServeFile::new(index)),
            )
        }
        UiSource::None => {
            api.fallback(|| async { (StatusCode::NOT_FOUND, "dashboard not built — run `npm run build` in ui/") })
        }
    };

    app.layer(middleware::from_fn_with_state(state.clone(), guard_layer)).with_state(state)
}

async fn guard_layer(State(st): State<AppState>, req: Request, next: Next) -> Response {
    if let Err(e) = st.guard.check_origin(req.headers()) {
        return e.into_response();
    }
    next.run(req).await
}

fn no_data() -> Response {
    (StatusCode::SERVICE_UNAVAILABLE, "no data yet").into_response()
}

async fn snapshot(State(st): State<AppState>, peer: Peer) -> Response {
    match st.latest.borrow().clone() {
        Some(s) if is_local(&peer) => Json(s.as_ref().clone()).into_response(),
        Some(s) => Json(s.redacted_for_network()).into_response(),
        None => no_data(),
    }
}

async fn ws(State(st): State<AppState>, peer: Peer, upgrade: WebSocketUpgrade) -> Response {
    let local = is_local(&peer);
    upgrade.on_upgrade(move |socket| stream_snapshots(socket, st.latest, local))
}

async fn stream_snapshots(mut socket: WebSocket, mut latest: LatestSnapshot, local: bool) {
    loop {
        let snap = latest.borrow_and_update().clone();
        if let Some(s) = snap {
            let json = if local {
                serde_json::to_string(s.as_ref())
            } else {
                serde_json::to_string(&s.redacted_for_network())
            };
            let Ok(json) = json else { break };
            if socket.send(Message::Text(json.into())).await.is_err() {
                break;
            }
        }
        if latest.changed().await.is_err() {
            break;
        }
    }
}

async fn get_config(State(st): State<AppState>, peer: Peer) -> Response {
    Json(config_for(&st.settings.get(), &peer)).into_response()
}

/// Secrets stay on this machine: the Folding@home passkey, the miner's
/// wallet, pool password and binary path, and who is in the room.
fn config_for(c: &Config, peer: &Peer) -> serde_json::Value {
    if is_local(peer) {
        return full_config_json(c);
    }
    let mut c = c.clone();
    c.workload.mining = c.workload.mining.redacted();
    c.room.presence = Default::default();
    c.room.learned = Default::default();
    // Where this machine is.
    c.weather = Default::default();
    // Approved networks name the home router's MAC, which can locate a home.
    c.fleet.networks.clear();
    let mut v = full_config_json(&c);
    // The passkey is a credential; user and team may be seen.
    v["workload"]["folding"]["passkey"] = serde_json::json!("");
    v
}

/// The config file leaves out heat values that equal the detected defaults;
/// the API always returns every value, so UIs can show them.
fn full_config_json(c: &Config) -> serde_json::Value {
    let mut v = serde_json::to_value(c).unwrap_or_default();
    v["heat"] = serde_json::json!({
        "rest_of_system_w": c.heat.rest_of_system_w,
        "psu_efficiency": c.heat.psu_efficiency,
        "case_airflow_cfm": c.heat.case_airflow_cfm,
    });
    v
}

/// Why a change of settings didn't go through.
fn refused(e: ChangeError) -> Response {
    let status = match e {
        ChangeError::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
        ChangeError::NotSaved(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };

    (status, e.to_string()).into_response()
}

/// What a saved settings page may change: `new`, with everything that has
/// a route of its own or is learned kept from `current`.
fn page_settings(current: &Config, mut new: Config, local: bool) -> Config {
    // The fleet setting only changes through /api/fleet (local + token).
    new.fleet = current.fleet.clone();
    // The heat load intensity is set through /api/workload.
    new.workload.intensity_pct = current.workload.intensity_pct;
    new.workload.last_mode = current.workload.last_mode;
    // Mining (wallet, miner binary) changes only through /api/workload/mining.
    new.workload.mining = current.workload.mining.clone();
    // Other machines don't see who folds, who is home or where this
    // machine is, so they can't change it.
    if !local {
        new.workload.folding = current.workload.folding.clone();
        new.room.presence = current.room.presence;
        new.weather = current.weather.clone();
    }
    // What the room learned changes only by learning (reset: PATCH
    // /api/room), unless the room is now described differently enough
    // that it was learned against something else.
    new.room.learned =
        if current.room.description_changed(&new.room) { Default::default() } else { current.room.learned };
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
fn save_page(st: &AppState, peer: &Peer, page: impl FnOnce(&Config) -> Result<Config, String>) -> Response {
    let saved = st.settings.change(|c| {
        let new = page_settings(c, page(c)?, is_local(peer));
        let described = c.room.description_changed(&new.room);
        *c = new;

        Ok((c.clone(), described))
    });

    match saved {
        Ok((new, described)) => {
            if described {
                log_described(st);
            }

            Json(config_for(&new, peer)).into_response()
        }
        Err(e) => refused(e),
    }
}

async fn put_config(State(st): State<AppState>, peer: Peer, headers: HeaderMap, Json(new): Json<Config>) -> Response {
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }

    save_page(&st, &peer, |_| Ok(new))
}

/// `change` laid over `onto`: objects field by field, anything else whole.
fn merge_json(onto: &mut serde_json::Value, change: serde_json::Value) {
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
async fn patch_config(
    State(st): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    Json(change): Json<serde_json::Map<String, serde_json::Value>>,
) -> Response {
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }

    save_page(&st, &peer, |current| {
        let mut json = serde_json::to_value(current).map_err(|e| e.to_string())?;
        merge_json(&mut json, change.into());

        serde_json::from_value(json).map_err(|e| e.to_string())
    })
}

/// Change only the room fields named in the body, e.g.
/// `{"target_c": 22.5}` or `{"name": "Office", "away": false}`; everything
/// else stays as it is now. Who is in the room and what it learned change
/// only from this machine.
async fn patch_room(
    State(st): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    Json(change): Json<serde_json::Map<String, serde_json::Value>>,
) -> Response {
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }

    let local = is_local(&peer);
    let saved = st.settings.change(|c| {
        let mut room = serde_json::to_value(&c.room).map_err(|e| e.to_string())?;
        // Left out of the file while false, a field all the same.
        room["away"] = c.room.away.into();
        let mut sets_learned = false;
        for (k, v) in change {
            let private = k == "presence" || k == "learned";
            if private && !local {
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
fn log_described(st: &AppState) {
    let Some(store) = &st.store else { return };
    let ts =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    if let Ok(mut s) = store.lock() {
        let _ = s.log_event(
            ts,
            hashheater_core::storage::Level::Info,
            hashheater_core::room::learning::DESCRIBED,
            "Room description changed",
            None,
        );
    }
}

#[derive(Deserialize)]
struct Observation {
    temp_c: f64,
}

async fn observe_room(State(st): State<AppState>, headers: HeaderMap, Json(o): Json<Observation>) -> Response {
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    if !(o.temp_c.is_finite() && (-30.0..=50.0).contains(&o.temp_c)) {
        return (StatusCode::UNPROCESSABLE_ENTITY, "temperature must be between -30 and 50 °C").into_response();
    }
    st.observation.set(o.temp_c);
    StatusCode::NO_CONTENT.into_response()
}

/// Requests from this machine itself (loopback). Fleet on/off can only be
/// changed locally, so another device on the LAN can't flip it.
type Peer = Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>;
fn is_local(peer: &Peer) -> bool {
    peer.as_ref().is_some_and(|axum::Extension(axum::extract::ConnectInfo(a))| a.ip().is_loopback())
}

#[derive(serde::Serialize)]
struct FleetView {
    enabled: bool,
    #[serde(flatten)]
    status: lan::Status,
    /// Whether this request may turn the fleet on/off (it comes from this machine).
    can_change: bool,
    members: Vec<fleet::Member>,
    /// Sum over online members, this machine included.
    total_heat_w: f64,
    online: usize,
}

async fn fleet_view(State(st): State<AppState>, peer: Peer) -> Response {
    let status = st.fleet.status();
    let me = st.latest.borrow().clone();
    let mut members = vec![fleet::Member {
        name: status.name.clone(),
        address: "this machine".into(),
        port: 0,
        version: Some(hashheater_core::VERSION.into()),
        online: me.is_some(),
        last_seen: me.as_ref().map(|s| s.ts),
        error: None,
        snapshot: me.as_ref().and_then(|s| {
            if is_local(&peer) {
                serde_json::to_value(s.as_ref()).ok()
            } else {
                serde_json::to_value(s.redacted_for_network()).ok()
            }
        }),
        id: Some(st.fleet.service_id().to_string()),
    }];
    if let Some(f) = st.fleet.fleet() {
        // Other machines' snapshots are for this machine only: a LAN caller
        // can ask those machines itself (and must not get them relayed).
        members.extend(f.members().into_iter().map(|mut m| {
            if !is_local(&peer) {
                m.snapshot = None;
            }
            m
        }));
    }
    let heat = |m: &fleet::Member| {
        m.snapshot.as_ref().and_then(|s| s.pointer("/heat/heat_w/value")).and_then(|v| v.as_f64()).unwrap_or(0.0)
    };
    let online: Vec<&fleet::Member> = members.iter().filter(|m| m.online).collect();
    let total_heat_w = online.iter().map(|m| heat(m)).sum();
    let online = online.len();
    let enabled = status.enabled;
    // Which networks are approved (subnet + router MAC) is this machine's business.
    let mut status = status;
    if !is_local(&peer) {
        status.approved_networks.clear();
        status.pending_networks.clear();
        status.candidates.clear();
        status.listening.clear();
    }
    Json(FleetView { enabled, status, can_change: is_local(&peer), members, total_heat_w, online }).into_response()
}

#[derive(Deserialize)]
struct FleetSwitch {
    enabled: bool,
    /// Networks the user left ticked in the consent dialog. Missing when
    /// turning on = every home network here (the dialog showed them all).
    approve: Option<Vec<String>>,
}

async fn set_fleet(
    State(st): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    Json(sw): Json<FleetSwitch>,
) -> Response {
    if !is_local(&peer) {
        return (StatusCode::FORBIDDEN, "the fleet can only be turned on or off on this machine").into_response();
    }
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    let control = st.fleet.clone();
    let approve = match sw.approve {
        Some(list) => lan::Approve::Only(list),
        None if sw.enabled => lan::Approve::AllHere,
        None => lan::Approve::Nothing,
    };
    let result = tokio::task::spawn_blocking(move || control.set_enabled(sw.enabled, approve)).await;
    match result {
        Ok(status) => {
            remember(&st.settings, "the fleet choice and its networks", |c| {
                c.fleet.enabled = sw.enabled;
                c.fleet.networks = status.approved_networks.clone();
            });
            Json(status).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// This machine's room description, without who is in it. Readable by the
/// fleet, so machines in the same room can copy it.
async fn room_description(State(st): State<AppState>) -> Response {
    Json(st.settings.read(|c| RoomDescription::of(&c.room))).into_response()
}

/// Another fleet machine's room description, fetched by this machine (for
/// this machine's own UI only; it never relays for the network).
async fn fleet_room(
    State(st): State<AppState>,
    peer: Peer,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> Response {
    if !is_local(&peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(f) = st.fleet.fleet() else {
        return (StatusCode::NOT_FOUND, "the fleet is off").into_response();
    };
    match tokio::task::spawn_blocking(move || f.fetch_room(&name)).await {
        Ok(Ok(room)) => Json(room).into_response(),
        Ok(Err(e)) => (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Another fleet machine opens its encrypted link here (the fleet password
/// is the only key; without one this machine takes no links).
async fn fleet_link_ws(State(st): State<AppState>, upgrade: WebSocketUpgrade) -> Response {
    match st.link {
        Some(hub) if hub.has_password() => upgrade
            .max_message_size(fleet_link::MAX_WS)
            .max_frame_size(fleet_link::MAX_WS)
            .on_upgrade(move |socket| fleet_link::accept(hub, socket)),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A machine that isn't in the fleet asks to join through this one.
async fn fleet_join_ws(State(st): State<AppState>, upgrade: WebSocketUpgrade) -> Response {
    match st.link {
        Some(hub) if hub.has_password() => upgrade
            .max_message_size(fleet_link::MAX_WS)
            .max_frame_size(fleet_link::MAX_WS)
            .on_upgrade(move |socket| fleet_join::serve(hub, st.join_desk, socket)),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The fleet's rooms (this machine only; needs a fleet password).
async fn rooms_list(State(st): State<AppState>, peer: Peer) -> Response {
    if !is_local(&peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match st.sync.as_ref().filter(|s| s.active()) {
        Some(s) => Json(s.catalogue()).into_response(),
        None => Json(room_sync::Catalogue::default()).into_response(),
    }
}

#[derive(Deserialize)]
struct RoomRef {
    room: String,
    machine: Option<String>,
}

/// Move this machine into another fleet room ("same room").
async fn rooms_move(State(st): State<AppState>, peer: Peer, headers: HeaderMap, Json(b): Json<RoomRef>) -> Response {
    if !is_local(&peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    match st.sync.as_ref().filter(|s| s.active()) {
        Some(s) if s.join_room(&b.room) => StatusCode::NO_CONTENT.into_response(),
        Some(_) => (StatusCode::NOT_FOUND, "no such room").into_response(),
        None => (StatusCode::NOT_FOUND, "not in a fleet").into_response(),
    }
}

/// Choose a room's main machine.
async fn rooms_main(State(st): State<AppState>, peer: Peer, headers: HeaderMap, Json(b): Json<RoomRef>) -> Response {
    if !is_local(&peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    let Some(machine) = b.machine else { return (StatusCode::UNPROCESSABLE_ENTITY, "which machine").into_response() };
    match st.sync.as_ref().filter(|s| s.active()) {
        Some(s) if s.set_main(&b.room, &machine) => StatusCode::NO_CONTENT.into_response(),
        Some(_) => (StatusCode::NOT_FOUND, "that machine isn't in that room").into_response(),
        None => (StatusCode::NOT_FOUND, "not in a fleet").into_response(),
    }
}

/// A request to join waiting here, with its digits (this machine only).
async fn join_requests(State(st): State<AppState>, peer: Peer) -> Response {
    if !is_local(&peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    Json(st.join_desk.view()).into_response()
}

#[derive(Deserialize)]
struct JoinDecision {
    decision: String,
    /// The digits the person compared (the request showing them is decided).
    digits: String,
}

/// Approve, reject or block the waiting request: only here, with the token.
async fn decide_join(
    State(st): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    Json(d): Json<JoinDecision>,
) -> Response {
    if !is_local(&peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    let d_digits = d.digits.clone();
    let d = match d.decision.as_str() {
        "approve" => fleet_join::Decision::Approve,
        "reject" => fleet_join::Decision::Reject,
        "block" => fleet_join::Decision::Block,
        _ => return (StatusCode::UNPROCESSABLE_ENTITY, "approve, reject or block").into_response(),
    };
    if st.join_desk.decide(d, &d_digits) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (StatusCode::NOT_FOUND, "no request is waiting").into_response()
    }
}

async fn joining_state(State(st): State<AppState>, peer: Peer) -> Response {
    if !is_local(&peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    Json(st.joining.state()).into_response()
}

#[derive(Deserialize)]
struct StartJoining {
    /// The fleet member to ask (its name in the fleet list).
    member: String,
}

/// Ask a fleet member to let this machine in.
async fn start_joining(
    State(st): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    Json(b): Json<StartJoining>,
) -> Response {
    if !is_local(&peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    let Some(hub) = st.link.clone() else { return StatusCode::NOT_FOUND.into_response() };
    // Joining replaces the password: a machine already in a fleet leaves it first.
    if hub.has_password() {
        return (StatusCode::CONFLICT, "this machine is in a fleet already; leave it first").into_response();
    }
    if st.joining.busy() {
        return (StatusCode::CONFLICT, "already asking").into_response();
    }
    let Some(m) = st.fleet.fleet().and_then(|f| f.members().into_iter().find(|m| m.name == b.member && m.online))
    else {
        return (StatusCode::NOT_FOUND, "that machine isn't online in the fleet").into_response();
    };
    let addr = if m.address.contains(':') {
        format!("[{}]:{}", m.address, m.port)
    } else {
        format!("{}:{}", m.address, m.port)
    };
    tokio::spawn(fleet_join::ask(hub, st.joining.clone(), m.name, addr));
    StatusCode::ACCEPTED.into_response()
}

#[derive(Deserialize)]
struct ConfirmJoining {
    same: bool,
}

/// The person says whether both screens show the same digits.
async fn confirm_joining(
    State(st): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    Json(c): Json<ConfirmJoining>,
) -> Response {
    if !is_local(&peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    if st.joining.confirm(c.same) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (StatusCode::NOT_FOUND, "nothing to confirm").into_response()
    }
}

/// Which machines this one is linked to right now (this machine only).
async fn fleet_links(State(st): State<AppState>, peer: Peer) -> Response {
    if !is_local(&peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(hub) = st.link else { return Json(serde_json::json!({ "available": false })).into_response() };
    Json(serde_json::json!({ "available": true, "password": hub.has_password(), "id": hub.id(), "links": hub.links() }))
        .into_response()
}

/// The fleet password, to show here and type into another machine.
async fn get_fleet_password(State(st): State<AppState>, peer: Peer, headers: HeaderMap) -> Response {
    if !is_local(&peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    let Some(hub) = st.link else { return StatusCode::NOT_FOUND.into_response() };
    Json(serde_json::json!({ "password": hub.password().map(|p| p.display()) })).into_response()
}

#[derive(Deserialize)]
struct SetFleetPassword {
    /// Start a new fleet with a generated password.
    #[serde(default)]
    create: bool,
    /// Join a fleet with its password.
    password: Option<String>,
}

async fn set_fleet_password(
    State(st): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    Json(b): Json<SetFleetPassword>,
) -> Response {
    if !is_local(&peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    let Some(hub) = st.link else { return StatusCode::NOT_FOUND.into_response() };
    // The rooms, people and history of one fleet must not follow into another.
    if hub.has_password() {
        return (StatusCode::CONFLICT, "this machine is in a fleet already; leave it first").into_response();
    }
    let p = match (b.create, b.password) {
        (true, None) => link::Password::generate(),
        (false, Some(s)) => match link::Password::parse(&s) {
            Ok(p) => p,
            Err(e) => return (StatusCode::UNPROCESSABLE_ENTITY, e.to_string()).into_response(),
        },
        _ => return (StatusCode::UNPROCESSABLE_ENTITY, "either create or password").into_response(),
    };
    // Stretching the key takes a moment: not on the async threads.
    let shown = p.display();
    match tokio::task::spawn_blocking(move || hub.use_password(&p)).await {
        Ok(Ok(())) => Json(serde_json::json!({ "password": shown })).into_response(),
        Ok(Err(e)) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn forget_fleet_password(State(st): State<AppState>, peer: Peer, headers: HeaderMap) -> Response {
    if !is_local(&peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    let Some(hub) = st.link else { return StatusCode::NOT_FOUND.into_response() };
    match hub.forget_password() {
        Ok(()) => {
            // The old fleet's rooms, people and history don't go along.
            if let Some(s) = &st.sync {
                s.forget();
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn forget_member(
    State(st): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> Response {
    if !is_local(&peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    match st.fleet.fleet() {
        Some(f) if f.forget(&name) => StatusCode::NO_CONTENT.into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize)]
struct ActivityChange {
    airing: Option<bool>,
    space_heater: Option<bool>,
    people: Option<u8>,
    cat: Option<bool>,
}

/// "I'm airing the room" / "the space heater is on" — changes the model
/// right away and is logged for calibration.
async fn set_activity(State(st): State<AppState>, headers: HeaderMap, Json(c): Json<ActivityChange>) -> Response {
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    if c.people.is_some_and(|p| p > 20) {
        return (StatusCode::UNPROCESSABLE_ENTITY, "at most 20 people").into_response();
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
    if c.people.is_some() || c.cat.is_some() {
        remember(&st.settings, "who is in the room", |c| {
            c.room.presence = hashheater_core::config::Presence { people: now.people, cat: now.cat };
        });
    }
    Json(now).into_response()
}

async fn science_status(State(st): State<AppState>) -> Response {
    let d = st.science.as_ref().map(|h| h.details()).unwrap_or_else(|| {
        hashheater_core::workload::folding::FoldingDetails {
            web_control: hashheater_core::workload::folding::WEB_CONTROL,
            ..Default::default()
        }
    });
    Json(d).into_response()
}

async fn mining_status(State(st): State<AppState>, peer: Peer) -> Response {
    let Ok(mut m) = st.mining.lock().map(|m| m.clone()) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if !is_local(&peer) {
        // What you play and your pool balance stay on this machine.
        m.redact_for_network();
    }
    Json(m).into_response()
}

async fn get_mining(State(st): State<AppState>, peer: Peer) -> Response {
    let m = st.settings.read(|c| c.workload.mining.clone());
    Json(if is_local(&peer) { m } else { m.redacted() }).into_response()
}

/// Miner, binary, pool, wallet. Only from this machine: the wallet decides
/// where the money goes, and the binary is a program HashHeater will run.
/// Start a sensor helper program on this machine (LibreHardwareMonitor).
/// Only from this machine, with the token; Windows asks for admin rights.
async fn start_provider(
    State(st): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    if !is_local(&peer) {
        return (StatusCode::FORBIDDEN, "sensor programs can only be started on this machine").into_response();
    }
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    match id.as_str() {
        #[cfg(windows)]
        "lhm" => {
            let Some(path) = hashheater_core::sensors::lhm::find_installed() else {
                return (StatusCode::NOT_FOUND, "LibreHardwareMonitor is not installed").into_response();
            };
            match tokio::task::spawn_blocking(move || hashheater_core::sensors::lhm::launch(&path)).await {
                Ok(Ok(())) => {
                    tracing::info!("started LibreHardwareMonitor");
                    StatusCode::ACCEPTED.into_response()
                }
                Ok(Err(e)) => (StatusCode::CONFLICT, e.to_string()).into_response(),
                Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
        }
        "fah" => {
            let Some(path) = hashheater_core::workload::folding::find_installed() else {
                return (StatusCode::NOT_FOUND, "Folding@home is not installed").into_response();
            };
            match tokio::task::spawn_blocking(move || hashheater_core::workload::folding::launch(&path)).await {
                Ok(Ok(())) => {
                    tracing::info!("started the Folding@home client");
                    StatusCode::ACCEPTED.into_response()
                }
                Ok(Err(e)) => (StatusCode::CONFLICT, e.to_string()).into_response(),
                Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
        }
        _ => (StatusCode::NOT_FOUND, "this program can't be started from here").into_response(),
    }
}

async fn put_mining(
    State(st): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    Json(mut new): Json<hashheater_core::workload::miner::MiningConfig>,
) -> Response {
    if !is_local(&peer) {
        return (StatusCode::FORBIDDEN, "mining can only be set up on this machine").into_response();
    }
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    if let Err(msg) = new.validate() {
        return (StatusCode::UNPROCESSABLE_ENTITY, msg).into_response();
    }

    let saved = st.settings.change(|c| {
        new.keep_secrets_from(&c.workload.mining);
        c.workload.mining = new;

        Ok(c.workload.mining.clone())
    });

    saved.map_or_else(refused, |mining| Json(mining).into_response())
}

#[derive(Deserialize)]
struct WorkloadChange {
    mode: Option<hashheater_core::workload::Mode>,
    #[serde(alias = "intensity")]
    intensity_pct: Option<f64>,
}

async fn workload_status(State(st): State<AppState>) -> Response {
    match st.workload.lock() {
        Ok(w) => Json(w.status()).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Heat mode on/off and intensity. Turning off is immediate; turning on
/// starts within a second, after a fresh guard check. The intensity is
/// remembered; the mode is not (after a restart heating is off).
async fn set_workload(State(st): State<AppState>, headers: HeaderMap, Json(c): Json<WorkloadChange>) -> Response {
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    let status = match st.workload.lock() {
        Ok(mut w) => match w.set(c.mode, c.intensity_pct, ts) {
            Ok(()) => w.status(),
            Err(msg) => return (StatusCode::UNPROCESSABLE_ENTITY, msg).into_response(),
        },
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    // The mode is only used with "resume on start".
    remember(&st.settings, "the heat load's intensity and mode", |c| {
        c.workload.intensity_pct = status.intensity_pct;
        c.workload.last_mode = status.mode;
    });
    Json(status).into_response()
}

#[derive(Deserialize)]
struct HistoryQuery {
    series: String,
    from: Option<i64>,
    to: Option<i64>,
}

async fn history(State(st): State<AppState>, peer: Peer, Query(q): Query<HistoryQuery>) -> Response {
    if !is_local(&peer) && q.series == "room/base_c" {
        // Includes what corrections taught (the heat of people nobody
        // entered), which snapshots leave out for the network.
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(store) = st.store else { return (StatusCode::NOT_FOUND, "history disabled").into_response() };
    let to = q.to.unwrap_or(i64::MAX);
    let from = q.from.unwrap_or(0);
    let result = tokio::task::spawn_blocking(move || {
        store.lock().map_err(|_| anyhow::anyhow!("lock"))?.series(&q.series, from, to)
    })
    .await;
    match result {
        Ok(Ok(points)) => Json(points).into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The weather as this machine sees it (where it's for stays local).
async fn weather_status(State(st): State<AppState>, peer: Peer) -> Response {
    if !is_local(&peer) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let now =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let Ok(w) = st.weather.lock().map(|w| w.clone()) else { return StatusCode::INTERNAL_SERVER_ERROR.into_response() };
    let cfg = st.settings.read(|c| c.weather.clone());
    Json(serde_json::json!({
        "enabled": cfg.enabled,
        "label": cfg.label,
        "outdoor_c": w.outdoor_c(now),
        "fetched_at": w.fetched_at,
        "error": w.error,
        "sent": cfg.enabled.then(|| cfg.url()),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct SessionsQuery {
    limit: Option<usize>,
}

/// Past and current work sessions (mining, folding, heat), newest first.
async fn sessions(State(st): State<AppState>, Query(q): Query<SessionsQuery>) -> Response {
    let Some(store) = st.store else { return (StatusCode::NOT_FOUND, "history disabled").into_response() };
    let limit = q.limit.unwrap_or(500).min(5000);
    let result =
        tokio::task::spawn_blocking(move || store.lock().map_err(|_| anyhow::anyhow!("lock"))?.sessions(limit)).await;
    match result {
        Ok(Ok(s)) => Json(s).into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct EventsQuery {
    limit: Option<usize>,
}

/// Events other machines must not see: who is in the room.
fn private_event(kind: &str) -> bool {
    kind == "room.people" || kind.starts_with("room.cat")
}

/// The event log as other machines may see it (see docs/privacy.md).
fn redact_events_for_network(ev: &mut Vec<hashheater_core::storage::Event>) {
    ev.retain(|e| !private_event(&e.kind));
    for e in ev.iter_mut() {
        // Which game runs is this machine's business.
        if e.kind == "workload.mining.pause" {
            e.message = "Mining paused: a game is running".into();
            e.data = None;
        }
        // The other room events carry who is home too.
        if let Some(d) = e.data.as_mut().and_then(|d| d.as_object_mut()) {
            d.remove("people");
            d.remove("cat");
        }
    }
}

async fn events(State(st): State<AppState>, peer: Peer, Query(q): Query<EventsQuery>) -> Response {
    let local = is_local(&peer);
    let Some(store) = st.store else { return Json(Vec::<()>::new()).into_response() };
    let limit = q.limit.unwrap_or(100).min(1000);
    let result =
        tokio::task::spawn_blocking(move || store.lock().map_err(|_| anyhow::anyhow!("lock"))?.recent_events(limit))
            .await;
    match result {
        Ok(Ok(mut ev)) => {
            if !local {
                redact_events_for_network(&mut ev);
            }
            Json(ev).into_response()
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn prom_label(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', " ")
}

async fn metrics(State(st): State<AppState>) -> Response {
    let Some(s) = st.latest.borrow().clone() else { return no_data() };
    // Never who is home, for anyone: the forecast without people and the cat.
    let s = s.redacted_for_network();
    let mut out = String::new();
    let mut gauge = |name: &str, help: &str, rows: Vec<(String, f64)>| {
        let _ = writeln!(out, "# HELP hashheater_{name} {help}\n# TYPE hashheater_{name} gauge");
        for (labels, v) in rows {
            let _ = writeln!(out, "hashheater_{name}{labels} {v}");
        }
    };
    gauge("heat_watts", "Heat delivered to the room (= wall power).", vec![(String::new(), s.heat.heat_w.value)]);
    gauge("room_celsius", "Room temperature (measured or modelled).", vec![(String::new(), s.room.current_c)]);
    gauge("room_target_celsius", "Target room temperature.", vec![(String::new(), s.room.target_c)]);
    gauge(
        "room_equilibrium_celsius",
        "Temperature the room settles at with current heat.",
        vec![(String::new(), s.forecast.equilibrium_c)],
    );
    if let Some(dk) = s.heat.exhaust_delta_k {
        gauge("exhaust_delta_kelvin", "Exhaust air above room temperature.", vec![(String::new(), dk)]);
    }
    let dev = |f: &dyn Fn(&hashheater_core::sensors::DeviceSample) -> Option<f64>| {
        s.devices
            .iter()
            .filter_map(|d| {
                f(d).map(|v| (format!("{{device=\"{}\",name=\"{}\"}}", prom_label(&d.id), prom_label(&d.name)), v))
            })
            .collect::<Vec<_>>()
    };
    gauge("device_power_watts", "Device power draw.", dev(&|d| d.power_w.map(|r| r.value)));
    gauge("device_temperature_celsius", "Device temperature.", dev(&|d| d.temp_c.map(|r| r.value)));
    gauge("device_load_percent", "Device utilisation.", dev(&|d| d.load_pct));
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], out).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use hashheater_core::sensors::SensorHub;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn state_with_snapshot() -> AppState {
        let mut hub = SensorHub::simulated();
        let devices = hub.poll();
        let snap = hashheater_core::snapshot::Snapshot::build(
            0.0,
            true,
            devices,
            hub.statuses(),
            &Config::default(),
            20.0,
            Default::default(),
            &[],
        );
        let (tx, rx) = tokio::sync::watch::channel(Some(Arc::new(snap)));
        std::mem::forget(tx); // keep the channel open for the test
        let guard = Arc::new(Guard::new(vec![], "x".repeat(48)));
        AppState {
            latest: rx,
            settings: Settings::default(),
            store: None,
            guard: guard.clone(),
            observation: RoomObservation::default(),
            activity: ActivityHandle::default(),
            workload: hashheater_core::workload::WorkloadManager::new(
                Box::new(hashheater_core::workload::SimHeatLoad::new(Default::default())),
                &Default::default(),
            )
            .shared(),
            mining: Default::default(),
            science: None,
            weather: Default::default(),
            link: None,
            join_desk: Default::default(),
            joining: Default::default(),
            sync: None,
            fleet: Arc::new(lan::FleetControl::new(
                7878,
                "test".into(),
                "00000000".into(),
                guard.clone(),
                tokio::runtime::Handle::current(),
            )),
        }
    }

    #[tokio::test]
    async fn saving_settings_never_changes_the_fleet_choice() {
        let state = state_with_snapshot();
        state.settings.set(|c| c.fleet.enabled = true).unwrap();
        state.settings.set(|c| c.fleet.networks = vec!["192.168.1.0/24".into()]).unwrap();
        let app = router(state.clone(), UiSource::None);
        // A client that sends fleet off (or leaves it out) must not change it.
        let mut cfg = Config::default();
        cfg.room.target_c = 21.0;
        cfg.fleet.enabled = false;
        let req = HttpRequest::put("/api/config")
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", "x".repeat(48)))
            .body(Body::from(serde_json::to_string(&cfg).unwrap()))
            .unwrap();
        assert_eq!(call(app, req).await.0, StatusCode::OK);
        let saved = state.settings.get();
        assert_eq!(saved.room.target_c, 21.0);
        assert!(saved.fleet.enabled);
        assert_eq!(saved.fleet.networks, vec!["192.168.1.0/24".to_string()]);
    }

    #[tokio::test]
    async fn folding_passkey_stays_on_this_machine() {
        use axum::extract::ConnectInfo;
        let key = "0123456789abcdef0123456789abcdef";
        let state = state_with_snapshot();
        state.settings.set(|c| c.workload.folding.passkey = key.into()).unwrap();
        state.settings.set(|c| c.workload.folding.user = "folder-me".into()).unwrap();
        state.settings.set(|c| c.workload.folding.team = Some(5)).unwrap();
        state.settings.set(|c| c.room.presence.people = 2).unwrap();
        state.settings.set(|c| c.room.presence.cat = true).unwrap();
        let app = router(state.clone(), UiSource::None);
        let with_peer = |mut r: HttpRequest<Body>, from: &str| {
            r.extensions_mut().insert(ConnectInfo::<std::net::SocketAddr>(from.parse().unwrap()));
            r
        };
        let get = |from: &str| {
            with_peer(HttpRequest::get("/api/config").header("host", "localhost").body(Body::empty()).unwrap(), from)
        };
        let (_, body) = call(app.clone(), get("192.168.1.30:50000")).await;
        assert!(!body.contains(key), "LAN peers never see the passkey");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["room"]["presence"], serde_json::json!({"people": 0, "cat": false}), "nor who is home");
        assert!(body.contains("folder-me") && v["workload"]["folding"]["team"] == 5, "who folds may be seen");
        let (_, body) = call(app.clone(), get("127.0.0.1:50000")).await;
        assert!(body.contains(key), "this machine does");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["room"]["presence"]["people"], 2);
        // A LAN peer saves settings back with who folds blanked: it is kept.
        let mut cfg = state.settings.get();
        cfg.workload.folding.passkey.clear();
        cfg.room.presence = Default::default();
        cfg.workload.folding.user = "someone".into();
        let put = HttpRequest::put("/api/config")
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", "x".repeat(48)))
            .body(Body::from(serde_json::to_string(&cfg).unwrap()))
            .unwrap();
        let (st, body) = call(app, with_peer(put, "192.168.1.30:50000")).await;
        assert_eq!(st, StatusCode::OK);
        assert!(!body.contains(key));
        let saved = state.settings.read(|c| c.workload.folding.clone());
        assert_eq!((saved.user.as_str(), saved.team, saved.passkey.as_str()), ("folder-me", Some(5), key));
        let p = state.settings.read(|c| c.room.presence);
        assert_eq!((p.people, p.cat), (2, true), "a LAN save doesn't clear who is home");
    }

    #[tokio::test]
    async fn starting_a_provider_is_local_and_token_only() {
        use axum::extract::ConnectInfo;
        let app = router(state_with_snapshot(), UiSource::None);
        let req = |from: &str, token: bool| {
            let mut b = HttpRequest::post("/api/providers/nope/start").header("host", "localhost");
            if token {
                b = b.header("authorization", format!("Bearer {}", "x".repeat(48)));
            }
            let mut r = b.body(Body::empty()).unwrap();
            r.extensions_mut().insert(ConnectInfo::<std::net::SocketAddr>(from.parse().unwrap()));
            r
        };
        assert_eq!(call(app.clone(), req("192.168.1.30:50000", true)).await.0, StatusCode::FORBIDDEN);
        assert_ne!(call(app.clone(), req("127.0.0.1:50000", false)).await.0, StatusCode::NOT_FOUND);
        assert_eq!(call(app, req("127.0.0.1:50000", true)).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn fleet_switch_only_from_this_machine() {
        use axum::extract::ConnectInfo;
        let app = router(state_with_snapshot(), UiSource::None);
        let req = |from: &str| {
            let mut r = HttpRequest::put("/api/fleet")
                .header("host", "localhost")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {}", "x".repeat(48)))
                .body(Body::from(r#"{"enabled":false}"#))
                .unwrap();
            r.extensions_mut().insert(ConnectInfo::<std::net::SocketAddr>(from.parse().unwrap()));
            r
        };
        assert_eq!(call(app.clone(), req("192.168.1.30:50000")).await.0, StatusCode::FORBIDDEN);
        assert_eq!(call(app.clone(), req("127.0.0.1:50000")).await.0, StatusCode::OK);
        let (st, body) =
            call(app, HttpRequest::get("/api/fleet").header("host", "localhost").body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK);
        assert!(body.contains("\"enabled\":false") && body.contains("\"can_change\":false"));
    }

    #[tokio::test]
    async fn mining_wallet_stays_on_this_machine() {
        use axum::extract::ConnectInfo;
        use hashheater_core::workload::miner::{MinerKind, MinerProfile, REDACTED};
        let state = state_with_snapshot();
        state
            .settings
            .set(|c| {
                c.workload.mining.profiles = vec![MinerProfile {
                    id: "p1".into(),
                    miner: MinerKind::SrbMiner,
                    wallet: "WALLETADDR123".into(),
                    binary: Some("miner-binary".into()),
                    ..Default::default()
                }]
            })
            .unwrap();
        let app = router(state.clone(), UiSource::None);
        let from = |mut r: HttpRequest<Body>, peer: &str| {
            r.extensions_mut().insert(ConnectInfo::<std::net::SocketAddr>(peer.parse().unwrap()));
            r
        };
        let get = |path: &str, peer: &str| {
            from(HttpRequest::get(path).header("host", "localhost").body(Body::empty()).unwrap(), peer)
        };
        const LAN: &str = "192.168.1.30:50000";
        const HERE: &str = "127.0.0.1:50000";
        for path in ["/api/config", "/api/workload/mining"] {
            let (_, body) = call(app.clone(), get(path, LAN)).await;
            assert!(!body.contains("WALLETADDR123") && !body.contains("miner-binary") && body.contains(REDACTED));
            let (_, body) = call(app.clone(), get(path, HERE)).await;
            assert!(body.contains("WALLETADDR123"), "{body}");
        }
        let put = |path: &str, body: String, peer: &str| {
            from(
                HttpRequest::put(path)
                    .header("host", "localhost")
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {}", "x".repeat(48)))
                    .body(Body::from(body))
                    .unwrap(),
                peer,
            )
        };
        // Saving other settings never changes mining, not even locally.
        let mut cfg = state.settings.get();
        cfg.workload.mining.profiles[0].wallet = "ATTACKER".into();
        let (st, _) = call(app.clone(), put("/api/config", serde_json::to_string(&cfg).unwrap(), HERE)).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(state.settings.get().workload.mining.profiles[0].wallet, "WALLETADDR123");
        // The mining endpoint: refused from the LAN; locally a redacted copy
        // sent back keeps the real wallet.
        let mut m = cfg.workload.mining.redacted();
        m.profiles[0].worker = "rig2".into();
        let body = serde_json::to_string(&m).unwrap();
        assert_eq!(call(app.clone(), put("/api/workload/mining", body.clone(), LAN)).await.0, StatusCode::FORBIDDEN);
        assert_eq!(call(app.clone(), put("/api/workload/mining", body, HERE)).await.0, StatusCode::OK);
        let saved = state.settings.read(|c| c.workload.mining.profiles[0].clone());
        assert_eq!((saved.wallet.as_str(), saved.worker.as_str()), ("WALLETADDR123", "rig2"));
        assert_eq!(saved.binary.as_deref(), Some(std::path::Path::new("miner-binary")));
        m.profiles[0].worker = "bad name".into();
        let body = serde_json::to_string(&m).unwrap();
        assert_eq!(call(app, put("/api/workload/mining", body, HERE)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn room_observation_needs_token_and_sane_value() {
        let state = state_with_snapshot();
        let app = router(state.clone(), UiSource::None);
        let req = |auth: bool, t: f64| {
            let mut b = HttpRequest::post("/api/room/observe")
                .header("host", "localhost")
                .header("content-type", "application/json");
            if auth {
                b = b.header("authorization", format!("Bearer {}", "x".repeat(48)));
            }
            b.body(Body::from(format!("{{\"temp_c\":{t}}}"))).unwrap()
        };
        assert_eq!(call(app.clone(), req(false, 21.0)).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(call(app.clone(), req(true, 99.0)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(call(app, req(true, 21.3)).await.0, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn workload_switch_needs_token_and_valid_input() {
        let state = state_with_snapshot();
        let app = router(state.clone(), UiSource::None);
        let req = |auth: bool, body: &str| {
            let mut b = HttpRequest::post("/api/workload")
                .header("host", "localhost")
                .header("content-type", "application/json");
            if auth {
                b = b.header("authorization", format!("Bearer {}", "x".repeat(48)));
            }
            b.body(Body::from(body.to_string())).unwrap()
        };
        assert_eq!(call(app.clone(), req(false, r#"{"mode":"heat"}"#)).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(call(app.clone(), req(true, r#"{"intensity":150}"#)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(call(app.clone(), req(true, r#"{"mode":"mining"}"#)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        let (st, body) = call(app.clone(), req(true, r#"{"mode":"heat","intensity":15}"#)).await;
        assert_eq!(st, StatusCode::OK);
        assert!(body.contains("\"mode\":\"heat\"") && body.contains("\"intensity_pct\":15"), "{body}");
        assert_eq!(state.settings.read(|c| c.workload.intensity_pct), 15.0, "intensity remembered");
        let (_, body) =
            call(app, HttpRequest::get("/api/workload").header("host", "localhost").body(Body::empty()).unwrap()).await;
        assert!(body.contains("\"guard\""));
    }

    async fn call(app: Router, req: HttpRequest<Body>) -> (StatusCode, String) {
        let res = app.oneshot(req).await.unwrap();
        let status = res.status();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    /// Every GET route, as a LAN peer: nothing private in any of them.
    #[tokio::test]
    async fn lan_peers_see_nothing_private_anywhere() {
        use axum::extract::ConnectInfo;
        let mut state = state_with_snapshot();
        let private = |c: &mut Config| {
            c.workload.folding.user = "folder-me".into();
            c.workload.folding.passkey = "0123456789abcdef0123456789abcdef".into();
            c.workload.folding.team = Some(424242);
            c.room.presence.people = 3;
            c.room.presence.cat = true;
            c.workload.mining.gaming.programs = vec!["secret-game.exe".into()];
            c.workload.mining.gaming.ignore = vec!["hidden-launcher.exe".into()];
            c.fleet.networks = vec!["10.9.8.0/24 via de:ad:be:ef:00:01".into()];
            c.room.learned = hashheater_core::config::LearnedOffset { offset_c: 4.6271, weight: 0.5, corrections: 7 };
            c.weather = hashheater_core::weather::WeatherConfig {
                enabled: true,
                label: "Secret-Town".into(),
                latitude: 12.3456,
                longitude: 65.4321,
            };
        };
        state.settings.set(private).unwrap();
        {
            let mut m = state.mining.lock().unwrap();
            m.paused = Some(hashheater_core::workload::miner::GamePaused {
                game: Some("secret-game.exe".into()),
                resume_in_s: None,
            });
        }
        let mut hub = SensorHub::simulated();
        let devices = hub.poll();
        let activity = hashheater_core::config::RoomActivity { people: 3, cat: true, ..Default::default() };
        let snap = hashheater_core::snapshot::Snapshot::build(
            0.0,
            true,
            devices,
            hub.statuses(),
            &Config::default(),
            20.0,
            activity,
            &[],
        );
        assert_eq!(snap.room.activity.people, 3, "the marker is in the snapshot");
        let (tx, rx) = tokio::sync::watch::channel(Some(Arc::new(snap)));
        std::mem::forget(tx);
        state.latest = rx;
        let app = router(state, UiSource::None);
        let routes = [
            "/api/snapshot",
            "/api/config",
            "/api/room",
            "/api/fleet",
            "/api/workload",
            "/api/workload/mining",
            "/api/workload/mining/status",
            "/api/workload/science/status",
            "/api/history?series=heat_w",
            "/api/events",
            "/api/weather",
            "/api/sessions",
            "/metrics",
        ];
        for route in routes {
            let mut r = HttpRequest::get(route).header("host", "localhost").body(Body::empty()).unwrap();
            r.extensions_mut().insert(ConnectInfo::<std::net::SocketAddr>("192.168.1.30:50000".parse().unwrap()));
            let (_, body) = call(app.clone(), r).await;
            let flat = body.replace(' ', "");
            for bad in [
                "0123456789abcdef",
                "\"people\":3",
                "\"cat\":true",
                "secret-game",
                "hidden-launcher",
                "de:ad:be:ef",
                "4.6271",
                "Secret-Town",
                "12.3456",
                "65.4321",
            ] {
                assert!(!flat.contains(bad), "{route} shows {bad} to the LAN: {body}");
            }
        }
    }

    #[test]
    fn events_lose_games_and_presence_for_the_lan() {
        use hashheater_core::storage::{Event, Level};
        let ev = |kind: &str, message: &str, data: Option<serde_json::Value>| Event {
            id: 0,
            ts: 0,
            level: Level::Info,
            kind: kind.into(),
            message: message.into(),
            data,
            delivered: false,
        };
        let mut log = vec![
            ev(
                "workload.mining.pause",
                "Mining paused: secret-game.exe is running",
                Some(serde_json::json!({"game": "secret-game.exe"})),
            ),
            ev("room.people", "People in the room changed", Some(serde_json::json!({"people": 3}))),
            ev("room.cat.on", "Cat counted", None),
            ev(
                "room.airing.start",
                "Airing started",
                Some(serde_json::json!({"people": 3, "cat": true, "room_c": 21.0})),
            ),
        ];
        redact_events_for_network(&mut log);
        let text = serde_json::to_string(&log).unwrap();
        assert!(!text.contains("secret-game") && !text.contains("\"people\"") && !text.contains("\"cat\""), "{text}");
        assert_eq!(log.len(), 2, "presence events are dropped");
        assert_eq!(log[0].message, "Mining paused: a game is running");
        assert_eq!(log[1].data.as_ref().unwrap()["room_c"], 21.0, "the rest stays");
    }

    #[test]
    fn presence_events_stay_home() {
        assert!(private_event("room.people"));
        assert!(private_event("room.cat.on") && private_event("room.cat.off"));
        assert!(!private_event("room.airing.start"));
    }

    #[tokio::test]
    async fn the_learned_base_temperature_is_not_in_the_history_for_the_lan() {
        use axum::extract::ConnectInfo;
        let mut state = state_with_snapshot();
        let mut store = Store::open_in_memory().unwrap();
        store.record(60, &[("room/base_c", 21.6271), ("room_c", 20.5)]).unwrap();
        state.store = Some(Arc::new(Mutex::new(store)));
        let app = router(state, UiSource::None);
        let ask = |series: &str, from: &str| {
            let uri = format!("/api/history?series={series}");
            let mut r = HttpRequest::get(uri).header("host", "localhost").body(Body::empty()).unwrap();
            r.extensions_mut().insert(ConnectInfo::<std::net::SocketAddr>(from.parse().unwrap()));
            call(app.clone(), r)
        };
        for series in ["room/base_c", "room%2Fbase_c"] {
            let (st, body) = ask(series, "192.168.1.30:50000").await;
            assert_eq!((st, body.contains("21.6")), (StatusCode::FORBIDDEN, false), "{series}");
            assert!(ask(series, "127.0.0.1:50000").await.1.contains("21.6"), "this machine sees it");
        }
        assert!(ask("room_c", "192.168.1.30:50000").await.1.contains("20.5"));
    }

    #[tokio::test]
    async fn patch_room_changes_only_what_it_names() {
        let state = state_with_snapshot();
        let token = state.guard.token().to_string();
        state.settings.set(|c| c.room.presence.people = 2).unwrap();
        let app = router(state.clone(), UiSource::None);
        let patch = |body: &str| {
            HttpRequest::builder()
                .method("PATCH")
                .uri("/api/room")
                .header("host", "localhost")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body.to_string()))
                .unwrap()
        };
        let (st, _) = call(app.clone(), patch(r#"{"target_c": 21.5, "name": "Office"}"#)).await;
        assert_eq!(st, StatusCode::OK);
        let c = state.settings.get();
        assert_eq!((c.room.target_c, c.room.name.as_str(), c.room.presence.people), (21.5, "Office", 2));
        assert_eq!(call(app.clone(), patch(r#"{"nope": 1}"#)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(call(app, patch(r#"{"target_c": 99}"#)).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    }

    fn with_token(method: &str, uri: &str, body: serde_json::Value) -> HttpRequest<Body> {
        HttpRequest::builder()
            .method(method)
            .uri(uri)
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {}", "x".repeat(48)))
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_changes_at_once_both_count() {
        let state = state_with_snapshot();
        let app = router(state.clone(), UiSource::None);

        for round in 0..2000u32 {
            let people = (round % 3 + 1) as u8;
            let target = 20.0 + f64::from(round % 10);
            let room = with_token("PATCH", "/api/room", serde_json::json!({ "target_c": target }));
            let who = with_token("POST", "/api/room/activity", serde_json::json!({ "people": people }));

            let (room, who) = tokio::join!(tokio::spawn(call(app.clone(), room)), tokio::spawn(call(app.clone(), who)));

            assert_eq!((room.unwrap().0, who.unwrap().0), (StatusCode::OK, StatusCode::OK));
            let saved = state.settings.read(|c| (c.room.target_c, c.room.presence.people));
            assert_eq!(saved, (target, people), "round {round}");
        }
    }

    #[tokio::test]
    async fn another_machine_cannot_keep_what_the_room_learned_across_a_new_description() {
        use axum::extract::ConnectInfo;
        let state = state_with_snapshot();
        let learned = hashheater_core::config::LearnedOffset { offset_c: 2.0, weight: 0.5, corrections: 3 };
        state.settings.set(|c| c.room.learned = learned).unwrap();
        let app = router(state.clone(), UiSource::None);
        // Naming "learned" must not switch the reset off for a caller who may not set it.
        let mut patch = with_token("PATCH", "/api/room", serde_json::json!({ "learned": learned, "base_c": 26.0 }));
        patch.extensions_mut().insert(ConnectInfo::<std::net::SocketAddr>("192.168.1.30:50000".parse().unwrap()));

        let (status, _) = call(app, patch).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(state.settings.read(|c| c.room.learned), Default::default());
    }

    #[tokio::test]
    async fn a_refused_description_is_not_logged_as_changed() {
        let mut state = state_with_snapshot();
        let db = std::env::temp_dir().join(format!("hh-refused-{}.db", rand::random::<u32>()));
        state.store = Some(Arc::new(Mutex::new(Store::open(&db).unwrap())));
        let app = router(state.clone(), UiSource::None);
        let described = || {
            let store = state.store.as_ref().unwrap().lock().unwrap();
            store.events_of(hashheater_core::room::learning::DESCRIBED, 0).unwrap().len()
        };
        // A different description (base 26 °C), refused for the currency.
        let mut refused = Config::default();
        refused.room.base_c = 26.0;
        refused.electricity.currency = "€".into();

        let put = with_token("PUT", "/api/config", serde_json::to_value(&refused).unwrap());
        assert_eq!(call(app.clone(), put).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(described(), 0);
        let patch = with_token("PATCH", "/api/room", serde_json::json!({ "base_c": 26.0, "target_c": 99 }));
        assert_eq!(call(app.clone(), patch).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(described(), 0);

        let accepted = with_token("PATCH", "/api/room", serde_json::json!({ "base_c": 26.0 }));
        assert_eq!(call(app, accepted).await.0, StatusCode::OK);
        assert_eq!(described(), 1);
        let _ = std::fs::remove_file(db);
    }

    #[tokio::test]
    async fn patch_config_changes_only_what_it_names() {
        let state = state_with_snapshot();
        state
            .settings
            .set(|c| (c.fleet.enabled, c.workload.intensity_pct, c.room.name) = (true, 40.0, "Office".into()))
            .unwrap();
        let app = router(state.clone(), UiSource::None);
        let patch = |body: serde_json::Value| call(app.clone(), with_token("PATCH", "/api/config", body));

        let change = serde_json::json!({
            "room": { "target_c": 21.5, "geometry": { "width_m": 4.0 } },
            "electricity": { "currency": "EUR" },
            "room_sensor": { "sensor_id": null },
            // Not a page's to change.
            "fleet": { "enabled": false },
            "workload": { "intensity_pct": 90.0 },
        });
        let (status, body) = patch(change).await;

        assert_eq!(status, StatusCode::OK, "{body}");
        let c = state.settings.get();
        assert_eq!((c.room.target_c, c.room.geometry.width_m, c.electricity.currency.as_str()), (21.5, 4.0, "EUR"));
        assert_eq!((c.room.name.as_str(), c.room.geometry.length_m, c.electricity.price_per_kwh), ("Office", 5.0, 5.5));
        assert_eq!((c.fleet.enabled, c.workload.intensity_pct), (true, 40.0));
        assert_eq!(patch(serde_json::json!({ "room": { "target_c": 99 } })).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(patch(serde_json::json!({ "room": "a string" })).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(state.settings.get(), c);
    }

    #[tokio::test]
    async fn a_machine_in_a_fleet_takes_no_other_password() {
        use axum::extract::ConnectInfo;
        let mut state = state_with_snapshot();
        let dir = std::env::temp_dir().join(format!("hh-second-fleet-{}", rand::random::<u32>()));
        let hub = fleet_link::Hub::new("me".into(), "machine".into(), dir.join("fleet-password"));
        let first = link::Password::generate();
        hub.use_password(&first).unwrap();
        state.link = Some(hub.clone());
        let app = router(state, UiSource::None);
        let ask = |body: serde_json::Value| {
            let mut r = with_token("POST", "/api/fleet/password", body);
            r.extensions_mut().insert(ConnectInfo::<std::net::SocketAddr>("127.0.0.1:50000".parse().unwrap()));
            call(app.clone(), r)
        };

        let other = link::Password::generate().display();
        assert_eq!(ask(serde_json::json!({ "password": other })).await.0, StatusCode::CONFLICT);
        assert_eq!(ask(serde_json::json!({ "create": true })).await.0, StatusCode::CONFLICT);

        assert_eq!(hub.password().map(|p| p.display()), Some(first.display()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_room_patch_can_say_the_machine_is_away() {
        let state = state_with_snapshot();
        let app = router(state.clone(), UiSource::None);

        let (status, body) = call(app, with_token("PATCH", "/api/room", serde_json::json!({ "away": true }))).await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(state.settings.read(|c| c.room.away));
    }

    #[tokio::test]
    async fn foreign_pages_get_nothing_even_from_this_machine() {
        let app = router(state_with_snapshot(), UiSource::None);
        for origin in ["null", "http://203.0.113.5", "https://evil.example", "http://localhost:5173"] {
            for (method, path) in
                [("GET", "/api/ws"), ("GET", "/api/snapshot"), ("PUT", "/api/config"), ("POST", "/api/room/observe")]
            {
                let r = HttpRequest::builder()
                    .method(method)
                    .uri(path)
                    .header("host", "localhost:7878")
                    .header("origin", origin)
                    .header("connection", "upgrade")
                    .header("upgrade", "websocket")
                    .header("sec-websocket-version", "13")
                    .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
                    .body(Body::empty())
                    .unwrap();
                let (st, _) = call(app.clone(), r).await;
                assert_eq!(st, StatusCode::FORBIDDEN, "{method} {path} from {origin}");
            }
        }
    }

    #[tokio::test]
    async fn snapshot_and_metrics() {
        let app = router(state_with_snapshot(), UiSource::None);
        let (st, body) = call(
            app.clone(),
            HttpRequest::get("/api/snapshot").header("host", "localhost").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(body.contains("\"heat\""));
        let (st, body) =
            call(app, HttpRequest::get("/metrics").header("host", "localhost").body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK);
        assert!(body.contains("hashheater_heat_watts"));
        assert!(body.contains("device=\"sim:gpu\""));
    }

    #[tokio::test]
    async fn foreign_host_is_refused() {
        let app = router(state_with_snapshot(), UiSource::None);
        let (st, _) =
            call(app, HttpRequest::get("/api/snapshot").header("host", "evil.example").body(Body::empty()).unwrap())
                .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn config_update_needs_token() {
        let state = state_with_snapshot();
        let app = router(state.clone(), UiSource::None);
        let mut cfg = Config::default();
        cfg.room.target_c = 21.0;
        let body = serde_json::to_string(&cfg).unwrap();
        let req = |auth: Option<&str>| {
            let mut b =
                HttpRequest::put("/api/config").header("host", "localhost").header("content-type", "application/json");
            if let Some(a) = auth {
                b = b.header("authorization", a);
            }
            b.body(Body::from(body.clone())).unwrap()
        };
        let (st, _) = call(app.clone(), req(None)).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        let (st, _) = call(app, req(Some(&format!("Bearer {}", "x".repeat(48))))).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(state.settings.read(|c| c.room.target_c), 21.0);
    }
}
