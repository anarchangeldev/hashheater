//! The fleet: on/off, rooms, links, passwords and joining.

use crate::*;

#[derive(serde::Serialize)]
pub(crate) struct FleetView {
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

pub(crate) async fn fleet_view(State(st): State<AppState>, caller: Caller) -> Response {
    // It may ask the system about the networks: not on the async threads.
    let control = st.fleet.clone();
    let Ok(status) = tokio::task::spawn_blocking(move || control.status()).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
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
            if caller.is_here() {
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
            if !caller.is_here() {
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
    if !caller.is_here() {
        status.approved_networks.clear();
        status.pending_networks.clear();
        status.candidates.clear();
        status.listening.clear();
    }
    Json(FleetView { enabled, status, can_change: caller.is_here(), members, total_heat_w, online }).into_response()
}

#[derive(Deserialize)]
pub(crate) struct FleetSwitch {
    enabled: bool,
    /// Networks the user left ticked in the consent dialog. Missing when
    /// turning on = every home network here (the dialog showed them all).
    approve: Option<Vec<String>>,
}

pub(crate) async fn set_fleet(
    State(st): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    Json(sw): Json<FleetSwitch>,
) -> Response {
    if !caller.is_here() {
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
            // Off means off: nothing more is shared over links made while on.
            if let Some(hub) = st.link.as_ref().filter(|_| !sw.enabled) {
                hub.close_links();
            }
            remember(&st.settings, "the fleet choice and its networks", |c| {
                c.fleet.enabled = sw.enabled;
                c.fleet.networks = status.approved_networks.clone();
            });
            Json(status).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Another fleet machine's room description, fetched by this machine (for
/// this machine's own UI only; it never relays for the network).
pub(crate) async fn fleet_room(
    State(st): State<AppState>,
    caller: Caller,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> Response {
    if !caller.is_here() {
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
pub(crate) async fn fleet_link_ws(State(st): State<AppState>, upgrade: WebSocketUpgrade) -> Response {
    match st.link {
        Some(hub) if hub.has_password() => upgrade
            .max_message_size(fleet_link::MAX_WS)
            .max_frame_size(fleet_link::MAX_WS)
            .on_upgrade(move |socket| fleet_link::accept(hub, socket)),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A machine that isn't in the fleet asks to join through this one.
pub(crate) async fn fleet_join_ws(State(st): State<AppState>, upgrade: WebSocketUpgrade) -> Response {
    match st.link {
        Some(hub) if hub.has_password() => upgrade
            .max_message_size(fleet_link::MAX_WS)
            .max_frame_size(fleet_link::MAX_WS)
            .on_upgrade(move |socket| fleet_join::serve(hub, st.join_desk, socket)),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The fleet's rooms (this machine only; needs a fleet password).
pub(crate) async fn rooms_list(State(st): State<AppState>, caller: Caller) -> Response {
    if !caller.is_here() {
        return StatusCode::FORBIDDEN.into_response();
    }
    match st.sync.as_ref().filter(|s| s.active()) {
        Some(s) => Json(s.catalogue()).into_response(),
        None => Json(room_sync::Catalogue::default()).into_response(),
    }
}

#[derive(Deserialize)]
pub(crate) struct RoomRef {
    room: String,
    machine: Option<String>,
}

/// Move this machine into another fleet room ("same room").
pub(crate) async fn rooms_move(
    State(st): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    Json(b): Json<RoomRef>,
) -> Response {
    if !caller.is_here() {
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
pub(crate) async fn rooms_main(
    State(st): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    Json(b): Json<RoomRef>,
) -> Response {
    if !caller.is_here() {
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
pub(crate) async fn join_requests(State(st): State<AppState>, caller: Caller) -> Response {
    if !caller.is_here() {
        return StatusCode::FORBIDDEN.into_response();
    }
    Json(st.join_desk.view()).into_response()
}

#[derive(Deserialize)]
pub(crate) struct JoinDecision {
    decision: String,
    /// The digits the person compared (the request showing them is decided).
    digits: String,
}

/// Approve, reject or block the waiting request: only here, with the token.
pub(crate) async fn decide_join(
    State(st): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    Json(d): Json<JoinDecision>,
) -> Response {
    if !caller.is_here() {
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

pub(crate) async fn joining_state(State(st): State<AppState>, caller: Caller) -> Response {
    if !caller.is_here() {
        return StatusCode::FORBIDDEN.into_response();
    }
    Json(st.joining.state()).into_response()
}

#[derive(Deserialize)]
pub(crate) struct StartJoining {
    /// The fleet member to ask (its name in the fleet list).
    member: String,
}

/// Ask a fleet member to let this machine in.
pub(crate) async fn start_joining(
    State(st): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    Json(b): Json<StartJoining>,
) -> Response {
    if !caller.is_here() {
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
pub(crate) struct ConfirmJoining {
    same: bool,
}

/// The person says whether both screens show the same digits.
pub(crate) async fn confirm_joining(
    State(st): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    Json(c): Json<ConfirmJoining>,
) -> Response {
    if !caller.is_here() {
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
pub(crate) async fn fleet_links(State(st): State<AppState>, caller: Caller) -> Response {
    if !caller.is_here() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(hub) = st.link else { return Json(serde_json::json!({ "available": false })).into_response() };
    Json(serde_json::json!({ "available": true, "password": hub.has_password(), "id": hub.id(), "links": hub.links() }))
        .into_response()
}

/// The fleet password, to show here and type into another machine.
pub(crate) async fn get_fleet_password(State(st): State<AppState>, caller: Caller, headers: HeaderMap) -> Response {
    if !caller.is_here() {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    let Some(hub) = st.link else { return StatusCode::NOT_FOUND.into_response() };
    Json(serde_json::json!({ "password": hub.password().map(|p| p.display()) })).into_response()
}

#[derive(Deserialize)]
pub(crate) struct SetFleetPassword {
    /// Start a new fleet with a generated password.
    #[serde(default)]
    create: bool,
    /// Join a fleet with its password.
    password: Option<String>,
}

pub(crate) async fn set_fleet_password(
    State(st): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    Json(b): Json<SetFleetPassword>,
) -> Response {
    if !caller.is_here() {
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

pub(crate) async fn forget_fleet_password(State(st): State<AppState>, caller: Caller, headers: HeaderMap) -> Response {
    if !caller.is_here() {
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

pub(crate) async fn forget_member(
    State(st): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> Response {
    if !caller.is_here() {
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
