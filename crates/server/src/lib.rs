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
//! | `PATCH /api/workload/mining` | local + token | change only the parts named |
//! | `GET /api/workload/mining/status` | – | profitability per profile, active profile, last switch |
//! | `GET /api/workload/science/status` | – | Folding@home client, units, resources |
//! | `GET /api/hue` | local + token | Hue bridge: paired, rooms, last reading, error |
//! | `PATCH /api/hue` | local + token | `{room_id?, enabled?}` |
//! | `DELETE /api/hue` | local + token | forget the bridge, stop polling |
//! | `POST /api/hue/discover` | local + token | bridges found over mDNS |
//! | `POST /api/hue/pair` | local + token | `{address}`: a private IPv4 address |
//! | `GET /api/mqtt` | local + token | MQTT broker: address, user, connection; never the password |
//! | `PUT /api/mqtt` | local + token | `{enabled, host, port, user?, password?}`: this machine or a private IPv4 address |
//! | `DELETE /api/mqtt` | local + token | forget the broker, take the device out of Home Assistant |
//! | `GET /metrics` | – | Prometheus text format |
//! | `GET /*` | – | dashboard (static files) |
//!
//! Every route passes the Host/Origin guard.
//!
//! What other machines see follows one rule (docs/privacy.md): hide only
//! what is sensitive or can be abused — the API token, the Folding@home
//! passkey, mining wallets and pool passwords, miner and script paths and
//! arguments, and who is in the room (people, the cat). Everything else may be
//! seen. What that means for each kind of answer is written once, in
//! `caller.rs`: a route answers through its `Caller` (`caller.json(..)`,
//! `caller.sees(..)`), and `lan_peers_see_nothing_private_anywhere` walks
//! every route.

mod api {
    pub(crate) mod fleet;
    pub(crate) mod hue;
    pub(crate) mod mqtt;
    pub(crate) mod records;
    pub(crate) mod settings;
    pub(crate) mod work;
}
pub mod app;
mod caller;
#[cfg(feature = "embed-ui")]
mod embedded;
pub mod engine;
pub mod fleet;
pub mod fleet_join;
pub mod fleet_link;
pub mod hue;
pub mod join;
pub mod lan;
pub mod link;
mod log;
pub mod mqtt;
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

use api::{fleet::*, hue::*, mqtt::*, records::*, settings::*, work::*};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use caller::{Caller, OnlyHere, Token};
use engine::{remember, ActivityHandle, LatestSnapshot, RoomObservation};
use hashheater_core::config::{Config, Presence, RoomDescription};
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
    /// The Philips Hue bridge's polling (owned by the engine).
    pub hue: hue::HueLink,
    /// Encrypted links to the fleet (`None` for simulated instances, which
    /// share the real install's id).
    pub link: Option<Arc<fleet_link::Hub>>,
    /// Requests to join, as a member (one open at a time).
    pub join_desk: Arc<fleet_join::Desk>,
    /// This machine asking to join.
    pub joining: Arc<fleet_join::JoinDesk>,
    /// The shared room (with a fleet hub).
    pub sync: Option<Arc<room_sync::RoomSync>>,
    /// The MQTT broker and the connection to it (`None` for simulated instances).
    pub mqtt: Option<mqtt::Mqtt>,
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
        .route("/api/rooms", get(rooms_list).post(rooms_add))
        .route("/api/rooms/move", post(rooms_move))
        .route("/api/rooms/main", post(rooms_main))
        .route("/api/rooms/{room}", axum::routing::delete(rooms_delete))
        .route("/api/rooms/machines/{machine}", axum::routing::delete(machine_forget))
        .route("/api/fleet/password", get(get_fleet_password).post(set_fleet_password).delete(forget_fleet_password))
        .route("/api/workload", get(workload_status).post(set_workload))
        .route("/api/workload/mining", get(get_mining).put(put_mining).patch(patch_mining))
        .route("/api/providers/{id}/start", post(start_provider))
        .route("/api/workload/mining/status", get(mining_status))
        .route("/api/workload/science/status", get(science_status))
        .route("/api/history", get(history))
        .route("/api/events", get(events))
        .route("/api/sessions", get(sessions))
        .route("/api/sessions/totals", get(session_totals))
        .route("/api/weather", get(weather_status))
        .route("/api/hue", get(hue_status).patch(hue_change).delete(hue_forget))
        .route("/api/hue/discover", post(hue_discover))
        .route("/api/hue/pair", post(hue_pair))
        .route("/api/mqtt", get(get_mqtt).put(put_mqtt).delete(forget_mqtt))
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

async fn snapshot(State(st): State<AppState>, caller: Caller) -> Response {
    match st.latest.borrow().clone() {
        Some(s) => caller.json(s.as_ref().clone()),
        None => no_data(),
    }
}

async fn ws(
    State(st): State<AppState>,
    caller: Caller,
    door: Option<Extension<lan::Door>>,
    upgrade: WebSocketUpgrade,
) -> Response {
    upgrade.on_upgrade(move |socket| async move {
        let stream = stream_snapshots(socket, st.latest, caller);
        match door {
            Some(Extension(door)) => tokio::select! { _ = stream => {}, _ = door.closed() => {} },
            None => stream.await,
        }
    })
}

async fn stream_snapshots(mut socket: WebSocket, mut latest: LatestSnapshot, caller: Caller) {
    loop {
        let snap = latest.borrow_and_update().clone();
        if let Some(s) = snap {
            let Ok(json) = serde_json::to_string(&caller.sees(s.as_ref().clone())) else { break };
            if socket.send(Message::Text(json.into())).await.is_err() {
                break;
            }
        }
        if latest.changed().await.is_err() {
            break;
        }
    }
}

/// Why a change of settings didn't go through.
fn refused(e: ChangeError) -> Response {
    let status = match e {
        ChangeError::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
        ChangeError::NotSaved(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };

    (status, e.to_string()).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caller::private_event;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use hashheater_core::config::HueConfig;
    use hashheater_core::sensors::{Availability, DeviceKind, DeviceSample, SensorHub};
    use hashheater_core::snapshot::Snapshot;
    use hashheater_core::workload::{Mode, Workload, WorkloadKind, WorkloadManager};
    use http_body_util::BodyExt;
    use serde_json::json;
    use tower::ServiceExt;

    /// A snapshot of simulated hardware.
    fn simulated(
        devices: Vec<DeviceSample>,
        hub: &SensorHub,
        activity: hashheater_core::config::RoomActivity,
    ) -> Snapshot {
        Snapshot::build(0.0, true, devices, hub.statuses(), &Config::default(), 20.0, activity, &[], 0.0)
    }

    fn state_with_snapshot() -> AppState {
        let mut hub = SensorHub::simulated();
        let devices = hub.poll();
        let snap = simulated(devices, &hub, Default::default());
        let (tx, rx) = tokio::sync::watch::channel(Some(Arc::new(snap)));
        std::mem::forget(tx); // keep the channel open for the test
        let guard = Arc::new(Guard::new(vec![], "x".repeat(48)));
        let settings = Settings::default();
        AppState {
            latest: rx,
            activity: ActivityHandle::new(settings.clone()),
            settings,
            store: None,
            guard: guard.clone(),
            observation: RoomObservation::default(),
            workload: hashheater_core::workload::WorkloadManager::new(
                Box::new(hashheater_core::workload::SimHeatLoad::new(Default::default())),
                &Default::default(),
            )
            .shared(),
            mining: Default::default(),
            science: None,
            weather: Default::default(),
            hue: crate::hue::tests::stand_in_link(&Default::default(), |_| {
                Err(hashheater_core::smart::hue::PairError::PressTheButton)
            }),
            link: None,
            join_desk: Default::default(),
            joining: Default::default(),
            sync: None,
            mqtt: Some(Default::default()),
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
    async fn leaving_the_network_ends_what_others_still_watch() {
        use futures_util::StreamExt;
        let within = std::time::Duration::from_secs(5);
        let state = state_with_snapshot();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let close = state.fleet.listen(addr, router(state.clone(), UiSource::None)).unwrap();
        let (mut watching, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/ws")).await.unwrap();
        assert!(tokio::time::timeout(within, watching.next()).await.unwrap().unwrap().unwrap().is_text());

        close.send(true).unwrap();

        let next = tokio::time::timeout(within, watching.next()).await.expect("the stream goes on");
        assert!(!matches!(next, Some(Ok(m)) if m.is_text()));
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

    /// Every route of [`router`] with its methods, read from its source, so
    /// that a new one can't be forgotten here.
    fn routes() -> Vec<(&'static str, String)> {
        let source = include_str!("lib.rs").split("#[cfg(test)]").next().unwrap();
        assert_eq!(
            source.matches(".route(").count(),
            source.matches(".route(\"").count(),
            "a route written another way"
        );
        let mut routes = Vec::new();
        for route in source.split(".route(\"").skip(1) {
            let (path, handlers) = route.lines().next().unwrap().split_once('"').unwrap();
            let path = match path {
                "/api/history" => "/api/history?series=heat_w".into(),
                "/api/sessions/totals" => "/api/sessions/totals?mode=mining".into(),
                _ => path.replace("{name}", "machine").replace(['{', '}'], ""),
            };
            for method in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
                if handlers.contains(&format!("{}(", method.to_lowercase())) {
                    routes.push((method, path.clone()));
                }
            }
        }

        routes
    }

    fn from(address: &str, mut r: HttpRequest<Body>) -> HttpRequest<Body> {
        let address = format!("{address}:50000").parse::<std::net::SocketAddr>().unwrap();
        r.extensions_mut().insert(axum::extract::ConnectInfo(address));

        r
    }

    #[tokio::test]
    async fn whatever_changes_something_or_tells_a_secret_needs_the_token() {
        let app = router(state_with_snapshot(), UiSource::None);
        let secret = ["/api/fleet/password", "/api/hue", "/api/mqtt"];
        let guarded = |(method, path): &(&str, String)| *method != "GET" || secret.contains(&path.as_str());
        let guarded: Vec<_> = routes().into_iter().filter(guarded).collect();
        assert!(guarded.len() > 20, "the routes were found: {}", guarded.len());
        assert_eq!(guarded.iter().filter(|(method, _)| *method == "GET").count(), secret.len());
        for (method, path) in guarded {
            let request = HttpRequest::builder().method(method).uri(&path).header("host", "localhost");
            let request = from("127.0.0.1", request.body(Body::empty()).unwrap());
            assert_eq!(call(app.clone(), request).await.0, StatusCode::UNAUTHORIZED, "{method} {path}");
        }
    }

    /// Work that never starts, and says so with a path in it.
    struct NeverStarts;

    impl Workload for NeverStarts {
        fn kind(&self) -> WorkloadKind {
            WorkloadKind::CpuHeat
        }
        fn label(&self) -> String {
            "never".into()
        }
        fn availability(&self) -> Availability {
            Availability::Available
        }
        fn heats(&self) -> &'static [DeviceKind] {
            &[DeviceKind::Cpu]
        }
        fn start(&mut self, _: f64, _: std::time::Instant, _: std::time::Instant) -> anyhow::Result<()> {
            anyhow::bail!("no such file: /home/someone/miner")
        }
        fn set_intensity(&mut self, _: f64) {}
        fn renew(&mut self, _: std::time::Instant, _: std::time::Instant) {}
        fn stop(&mut self) {}
        fn running(&self) -> bool {
            false
        }
        fn effective(&self) -> f64 {
            0.0
        }
    }

    /// What no other machine may ever be shown, as [`private_state`] plants it.
    const PRIVATE: [&str; 20] = [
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
        "someone",
        // Philips Hue: the bridge, its thermometer.
        "hue:",
        "Hue sensor",
        "sensor-marker",
        "19.8765",
        "192.168.77.77",
        "001788fffe0b1d9e",
        "hue-key-marker",
        "hue-room-marker",
        "5c5c5c5c",
    ];

    /// A machine full of private things, its scratch folder and its fleet password.
    fn private_state() -> (AppState, PathBuf, String) {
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
            c.room.learned =
                hashheater_core::config::LearnedOffset { offset_c: 4.6271, corrections: 7, ..Default::default() };
            c.weather = hashheater_core::weather::WeatherConfig {
                enabled: true,
                label: "Secret-Town".into(),
                latitude: 12.3456,
                longitude: 65.4321,
            };
            // A paired Hue bridge, and its thermometer chosen for the room.
            c.smart.hue = HueConfig {
                enabled: true,
                address: Some("192.168.77.77".into()),
                bridge_id: "001788fffe0b1d9e".into(),
                key: Some("hue-key-marker".into()),
                room_id: Some("hue-room-marker".into()),
                ..Default::default()
            };
            c.smart.hue.set_pin([0x5c; 32]);
            c.room_sensor.sensor_id = Some("hue:sensor-marker".into());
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
        let mut work = WorkloadManager::new(Box::new(NeverStarts), &Default::default());
        work.set(Some(Mode::Heat), None, 0.0).unwrap();
        work.tick(&devices, None, &Default::default(), std::time::Instant::now(), 0.0);
        assert!(work.status().stopped.unwrap().reason.contains("someone"), "the marker is in the status");
        state.workload = work.shared();
        let activity = hashheater_core::config::RoomActivity { people: 3, cat: true, ..Default::default() };
        // The Hue thermometer chosen for the room.
        let mut devices = devices;
        devices.push(hue_thermometer("hue:sensor-marker", 19.8765));
        let config = state.settings.get();
        let snap = Snapshot::build(0.0, true, devices, hub.statuses(), &config, 20.0, activity, &[], 0.0);
        assert_eq!(snap.room.activity.people, 3, "the marker is in the snapshot");
        assert!(snap.room.sensor_estimate.is_some(), "the Hue temperature is in the snapshot");
        let (tx, rx) = tokio::sync::watch::channel(Some(Arc::new(snap)));
        std::mem::forget(tx);
        state.latest = rx;
        let dir = std::env::temp_dir().join(format!("hh-lan-peer-{}", rand::random::<u32>()));
        let hub = fleet_link::Hub::new("me".into(), "machine".into(), dir.join("fleet-password"));
        let password = link::Password::generate();
        hub.use_password(&password).unwrap();
        state.link = Some(hub);

        (state, dir, password.display())
    }

    #[tokio::test]
    async fn lan_peers_see_nothing_private_anywhere() {
        let (state, dir, password) = private_state();
        let app = router(state, UiSource::None);
        let routes = routes();
        assert!(routes.len() > 30 && routes.contains(&("GET", "/api/snapshot".into())), "{routes:?}");
        for (method, route) in &routes {
            let (status, body) = call(app.clone(), from("192.168.1.30", with_token(method, route, json!({})))).await;
            if ["/api/room/activity", "/api/workload", "/api/config"].contains(&route.as_str()) {
                assert_eq!(status, StatusCode::OK, "{method} {route}: {body}");
            }
            let flat = body.replace(' ', "");
            for bad in PRIVATE.into_iter().chain([password.as_str()]) {
                assert!(!flat.contains(bad), "{method} {route} shows {bad} to the LAN: {body}");
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn why_work_stopped_is_told_to_other_machines_without_the_program_output() {
        use hashheater_core::storage::{Event, Level};
        let printed = "cannot open /home/someone/miner/config.json";
        let ev = |kind: &str, message: String| Event {
            id: 0,
            ts: 0,
            level: Level::Info,
            kind: kind.into(),
            message,
            data: Some(serde_json::json!({ "reason": printed })),
            delivered: false,
        };
        let log = vec![
            ev("workload.mining.restart", format!("GPU miner didn't start ({printed}); next try in 60 s")),
            ev("workload.failed", format!("Miner failed to start: {printed}")),
            Event { data: None, ..ev("workload.start", "CPU heat load started at 30 %".into()) },
        ];
        let mut snapshot = state_with_snapshot().latest.borrow().clone().unwrap().as_ref().clone();
        let stopped = |reason: &str| hashheater_core::workload::StopInfo { ts: 0.0, reason: reason.into() };
        snapshot.workload.stopped = Some(stopped(&format!("failed to start: {printed}")));
        let mut off = snapshot.clone();
        off.workload.stopped = Some(stopped("turned off"));

        let here =
            serde_json::to_string(&(Caller::Here.sees(log.clone()), Caller::Here.sees(snapshot.clone()))).unwrap();
        let (their_log, their_snapshot) = (Caller::Elsewhere.sees(log), Caller::Elsewhere.sees(snapshot));
        let elsewhere = serde_json::to_string(&(&their_log, &their_snapshot)).unwrap();

        assert!(here.matches("someone").count() >= 5, "this machine sees it all");
        assert!(!elsewhere.contains("someone"), "{elsewhere}");
        assert_eq!(their_log.len(), 3, "that it happened may be seen");
        assert_eq!(their_log[2].message, "CPU heat load started at 30 %");
        assert_eq!(their_snapshot.workload.stopped.map(|s| s.reason), Some("failed to start".to_string()));
        assert_eq!(Caller::Elsewhere.sees(off).workload.stopped.map(|s| s.reason), Some("turned off".to_string()));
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
        let log = vec![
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
        let log = Caller::Elsewhere.sees(log);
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
    async fn what_the_room_model_went_by_is_not_in_the_history_for_the_lan() {
        use axum::extract::ConnectInfo;
        let mut state = state_with_snapshot();
        let mut store = Store::open_in_memory().unwrap();
        store.record(60, &[("room/base_c", 21.6271), ("room/other_heat_w", 21.6), ("room_c", 20.5)]).unwrap();
        state.store = Some(Arc::new(Mutex::new(store)));
        let app = router(state, UiSource::None);
        let ask = |series: &str, from: &str| {
            let uri = format!("/api/history?series={series}");
            let mut r = HttpRequest::get(uri).header("host", "localhost").body(Body::empty()).unwrap();
            r.extensions_mut().insert(ConnectInfo::<std::net::SocketAddr>(from.parse().unwrap()));
            call(app.clone(), r)
        };
        for series in ["room/base_c", "room%2Fbase_c", "room/other_heat_w"] {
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

    #[tokio::test]
    async fn who_is_in_the_room_is_set_only_on_that_machine() {
        let state = state_with_snapshot();
        state.activity.update(|a| a.people = 2);
        let app = router(state.clone(), UiSource::None);
        let set =
            |address: &str, body| call(app.clone(), from(address, with_token("POST", "/api/room/activity", body)));
        let now = || state.activity.get();

        for body in [json!({ "people": 1, "airing": true }), json!({ "cat": true })] {
            assert_eq!(set("192.168.1.30", body).await.0, StatusCode::FORBIDDEN);
        }
        assert_eq!((now().people, now().cat, now().airing), (2, false, false), "nothing of a refused change");

        assert_eq!(set("192.168.1.30", json!({ "airing": true })).await.0, StatusCode::OK);
        assert_eq!((now().people, now().airing), (2, true));
        assert_eq!(set("127.0.0.1", json!({ "people": 1 })).await.0, StatusCode::OK);
        assert_eq!(now().people, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_changes_at_once_both_count() {
        let state = state_with_snapshot();
        let app = router(state.clone(), UiSource::None);

        for round in 0..2000u32 {
            let people = (round % 3 + 1) as u8;
            let target = 20.0 + f64::from(round % 10);
            let room = with_token("PATCH", "/api/room", serde_json::json!({ "target_c": target }));
            let who = from("127.0.0.1", with_token("POST", "/api/room/activity", json!({ "people": people })));

            let (room, who) = tokio::join!(tokio::spawn(call(app.clone(), room)), tokio::spawn(call(app.clone(), who)));

            assert_eq!((room.unwrap().0, who.unwrap().0), (StatusCode::OK, StatusCode::OK));
            let saved = state.settings.read(|c| (c.room.target_c, c.room.presence.people));
            assert_eq!(saved, (target, people), "round {round}");
        }
    }

    #[tokio::test]
    async fn another_machine_cannot_change_what_the_room_learned() {
        use axum::extract::ConnectInfo;
        let state = state_with_snapshot();
        let app = router(state.clone(), UiSource::None);
        let change = serde_json::json!({ "learned": { "offset_c": 2.0, "corrections": 3 }, "base_c": 26.0 });
        let mut patch = with_token("PATCH", "/api/room", change);
        patch.extensions_mut().insert(ConnectInfo::<std::net::SocketAddr>("192.168.1.30:50000".parse().unwrap()));

        let (status, _) = call(app, patch).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(state.settings.read(|c| (c.room.base_c, c.room.learned)), (26.0, Default::default()));
    }

    #[tokio::test]
    async fn patch_config_changes_only_what_it_names() {
        let state = state_with_snapshot();
        state
            .settings
            .set(|c| (c.fleet.enabled, c.workload.intensity_pct, c.room.name) = (true, 40.0, "Office".into()))
            .unwrap();
        let app = router(state.clone(), UiSource::None);
        let patch =
            |body: serde_json::Value| call(app.clone(), from("127.0.0.1", with_token("PATCH", "/api/config", body)));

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
    async fn choosing_a_mining_profile_leaves_the_profiles_alone() {
        use axum::extract::ConnectInfo;
        use hashheater_core::workload::miner::{MinerKind, MinerProfile, Switching};
        let state = state_with_snapshot();
        let profile = |id: &str| MinerProfile {
            id: id.into(),
            miner: MinerKind::SrbMiner,
            wallet: "WALLETADDR123".into(),
            ..Default::default()
        };
        state.settings.set(|c| c.workload.mining.profiles = vec![profile("p1"), profile("p2")]).unwrap();
        let app = router(state.clone(), UiSource::None);
        let patch = |from: &str| {
            let choice = serde_json::json!({ "switching": "manual", "selected": "p2" });
            let mut r = with_token("PATCH", "/api/workload/mining", choice);
            r.extensions_mut().insert(ConnectInfo::<std::net::SocketAddr>(from.parse().unwrap()));
            call(app.clone(), r)
        };

        assert_eq!(patch("192.168.1.30:50000").await.0, StatusCode::FORBIDDEN);
        assert_eq!(state.settings.read(|c| c.workload.mining.selected.clone()), None);
        let (status, body) = patch("127.0.0.1:50000").await;

        assert_eq!(status, StatusCode::OK, "{body}");
        let mining = state.settings.read(|c| c.workload.mining.clone());
        assert_eq!((mining.switching, mining.selected.as_deref()), (Switching::Manual, Some("p2")));
        assert_eq!(mining.profiles, [profile("p1"), profile("p2")]);
    }

    #[tokio::test]
    async fn another_machine_is_told_what_it_may_not_change() {
        use axum::extract::ConnectInfo;
        let state = state_with_snapshot();
        let app = router(state.clone(), UiSource::None);
        let before = state.settings.get();
        let patch = |body: serde_json::Value| {
            let mut r = with_token("PATCH", "/api/config", body);
            r.extensions_mut().insert(ConnectInfo::<std::net::SocketAddr>("192.168.1.30:50000".parse().unwrap()));
            call(app.clone(), r)
        };

        for private in [
            serde_json::json!({ "weather": { "enabled": true, "latitude": 1.0, "longitude": 2.0 } }),
            serde_json::json!({ "workload": { "folding": { "user": "someone" } } }),
            serde_json::json!({ "room": { "presence": { "people": 3 } }, "electricity": { "currency": "EUR" } }),
        ] {
            assert_eq!(patch(private.clone()).await.0, StatusCode::FORBIDDEN, "{private}");
        }
        assert_eq!(state.settings.get(), before);

        assert_eq!(patch(serde_json::json!({ "room": { "target_c": 21.5 } })).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn who_is_in_the_room_is_not_a_setting() {
        let state = state_with_snapshot();
        state.activity.update(|a| a.people = 2);
        let app = router(state.clone(), UiSource::None);
        let mut page = state.settings.get();
        page.room.presence.people = 5;
        let others = json!({ "presence": { "people": 5 } });

        for (method, uri, body) in [
            ("PUT", "/api/config", serde_json::to_value(&page).unwrap()),
            ("PATCH", "/api/config", json!({ "room": others })),
            ("PATCH", "/api/room", others),
        ] {
            assert_eq!(call(app.clone(), from("127.0.0.1", with_token(method, uri, body))).await.0, StatusCode::OK);
            let saved = state.settings.read(|c| c.room.presence.people);
            assert_eq!((saved, state.activity.get().people), (2, 2), "{method} {uri}: saved as it is now");
        }
    }

    fn hue_thermometer(id: &str, temp_c: f64) -> hashheater_core::sensors::DeviceSample {
        let mut d = hashheater_core::sensors::DeviceSample::new(id, DeviceKind::Board, "Hue sensor");
        d.temp_c = Some(hashheater_core::sensors::Reading::measured(temp_c));

        d
    }

    fn paired_hue(c: &mut Config) {
        c.smart.hue = HueConfig {
            enabled: true,
            address: Some("192.168.50.20".into()),
            bridge_id: "001788fffe00aa01".into(),
            key: Some("made-up-application-key-0001".into()),
            room_id: Some("room-made-up-1".into()),
            ..Default::default()
        };
        c.smart.hue.set_pin([7; 32]);
    }

    #[tokio::test]
    async fn the_hue_bridge_is_not_a_setting() {
        let state = state_with_snapshot();
        state.settings.set(paired_hue).unwrap();
        let before = state.settings.read(|c| c.smart.clone());
        let app = router(state.clone(), UiSource::None);
        let mut page = state.settings.get();
        page.smart = Default::default();
        let theirs = json!({ "hue": { "enabled": false, "address": "192.168.50.99", "key": "another-key" } });

        for (from_where, method, body) in [
            ("127.0.0.1", "PUT", serde_json::to_value(&page).unwrap()),
            ("127.0.0.1", "PATCH", json!({ "smart": theirs })),
            ("192.168.1.30", "PUT", serde_json::to_value(&page).unwrap()),
        ] {
            let (status, body) = call(app.clone(), from(from_where, with_token(method, "/api/config", body))).await;
            assert_eq!(status, StatusCode::OK, "{method} from {from_where}: {body}");
            assert_eq!(state.settings.read(|c| c.smart.clone()), before, "{method} from {from_where}: kept as it is");
        }
        let (status, _) =
            call(app, from("192.168.1.30", with_token("PATCH", "/api/config", json!({ "smart": theirs })))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "said out loud to another machine");
    }

    #[tokio::test]
    async fn the_room_sensor_is_chosen_only_on_its_own_machine() {
        // Answered alike whatever is chosen: else it told that a Hue bridge is paired.
        for chosen in [None, Some("hue:sensor-made-up"), Some("lpc/0/temperature/1")] {
            let state = state_with_snapshot();
            state.settings.set(|c| c.room_sensor.sensor_id = chosen.map(Into::into)).unwrap();
            let app = router(state.clone(), UiSource::None);
            let theirs = json!({ "room_sensor": { "sensor_id": "lpc/0/temperature/2" } });

            let (put, _) =
                call(app.clone(), from("192.168.1.30", with_token("PUT", "/api/config", theirs.clone()))).await;
            let (patch, _) = call(app, from("192.168.1.30", with_token("PATCH", "/api/config", theirs))).await;

            assert_eq!((put, patch), (StatusCode::OK, StatusCode::FORBIDDEN), "{chosen:?}");
            assert_eq!(state.settings.read(|c| c.room_sensor.sensor_id.clone()).as_deref(), chosen);
        }
    }

    #[tokio::test]
    async fn the_history_of_a_hue_thermometer_is_this_machines_alone() {
        let app = router(state_with_snapshot(), UiSource::None);
        let ask =
            |who| call(app.clone(), from(who, with_token("GET", "/api/history?series=hue:sensor-made-up", json!({}))));

        assert_eq!(ask("192.168.1.30").await.0, StatusCode::FORBIDDEN);
        assert_ne!(ask("127.0.0.1").await.0, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn the_hue_key_and_certificate_are_in_no_answer_about_the_config() {
        let state = state_with_snapshot();
        state.settings.set(paired_hue).unwrap();
        let app = router(state.clone(), UiSource::None);
        let page = serde_json::to_value(state.settings.get()).unwrap();
        let mut no_token = with_token("GET", "/api/config", json!({}));
        no_token.headers_mut().remove("authorization");

        for (what, request) in [
            ("GET without the token", no_token),
            ("GET with the token", with_token("GET", "/api/config", json!({}))),
            ("PUT", with_token("PUT", "/api/config", page)),
            ("PATCH", with_token("PATCH", "/api/config", json!({ "room": { "target_c": 21.5 } }))),
        ] {
            let (status, body) = call(app.clone(), from("127.0.0.1", request)).await;
            assert_eq!(status, StatusCode::OK, "{what}: {body}");
            assert!(!body.contains("made-up-application-key") && !body.contains("0707070707"), "{what}: {body}");
        }
        assert!(state.settings.read(|c| c.smart.hue.paired()), "kept all the same");
    }

    #[tokio::test]
    async fn another_machine_leaves_the_hue_thermometer_chosen() {
        let state = state_with_snapshot();
        state.settings.set(|c| c.room_sensor.sensor_id = Some("hue:sensor-made-up".into())).unwrap();
        let app = router(state.clone(), UiSource::None);
        let (_, seen) = call(app.clone(), from("192.168.1.30", with_token("GET", "/api/config", json!({})))).await;
        let mut theirs: Config = serde_json::from_str(&seen).unwrap();
        theirs.room.target_c = 21.5;

        let (status, body) =
            call(app, from("192.168.1.30", with_token("PUT", "/api/config", serde_json::to_value(&theirs).unwrap())))
                .await;

        assert_eq!(status, StatusCode::OK, "{body}");
        let now = state.settings.read(|c| (c.room.target_c, c.room_sensor.sensor_id.clone()));
        assert_eq!(now, (21.5, Some("hue:sensor-made-up".into())));
    }

    const HUE_ROUTES: [(&str, &str); 5] = [
        ("GET", "/api/hue"),
        ("PATCH", "/api/hue"),
        ("DELETE", "/api/hue"),
        ("POST", "/api/hue/discover"),
        ("POST", "/api/hue/pair"),
    ];

    #[tokio::test]
    async fn hue_is_this_machines_alone_and_every_request_needs_the_token() {
        let state = state_with_snapshot();
        state.settings.set(paired_hue).unwrap();
        let app = router(state.clone(), UiSource::None);
        let listed = routes();

        for (method, uri) in HUE_ROUTES {
            assert!(listed.contains(&(method, uri.to_string())), "{method} {uri} is a route");
            let (status, _) = call(app.clone(), from("192.168.1.30", with_token(method, uri, json!({})))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri} from another machine");
            let mut no_token = with_token(method, uri, json!({}));
            no_token.headers_mut().remove("authorization");
            let (status, _) = call(app.clone(), from("127.0.0.1", no_token)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri} without the token");
        }
        let (status, body) = call(app, from("127.0.0.1", with_token("GET", "/api/hue", json!({})))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let shown: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!((shown["paired"].clone(), shown["address"].clone()), (json!(true), json!("192.168.50.20")));
        assert!(!body.contains("made-up-application-key") && !body.contains("0707"), "no secrets: {body}");
    }

    #[tokio::test]
    async fn pairing_asks_only_a_private_ipv4_address() {
        use hashheater_core::smart::hue::{Key, PairError};
        let mut state = state_with_snapshot();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let answer = Arc::new(Mutex::new(Err(PairError::PressTheButton)));
        let (seen, said) = (asked.clone(), answer.clone());
        let bridge = crate::hue::tests::StandIn::default();
        state.hue = crate::hue::tests::stand_in_link(&bridge, move |address| {
            seen.lock().unwrap().push(address.to_string());
            said.lock().unwrap().clone()
        });
        let app = router(state.clone(), UiSource::None);
        let pair = |address: &str| {
            call(app.clone(), from("127.0.0.1", with_token("POST", "/api/hue/pair", json!({ "address": address }))))
        };

        for refused in ["8.8.8.8", "bridge.local", "philips-hue", "127.0.0.1", "fe80::1", "192.168.50.300", ""] {
            let (status, body) = pair(refused).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}: {body}");
        }
        assert_eq!(asked.lock().unwrap().len(), 0, "nothing was sent anywhere");

        for (why, says) in [
            (PairError::PressTheButton, "press the link button on the bridge, then pair again"),
            (PairError::TooOld, "this Hue bridge is too old (no API v2); update its firmware"),
            (PairError::NotABridge, "that address doesn't answer like a Hue bridge"),
        ] {
            *answer.lock().unwrap() = Err(why);
            let (status, body) = pair("192.168.50.20").await;
            assert_eq!((status, body.as_str()), (StatusCode::CONFLICT, says));
        }
        assert!(!state.settings.read(|c| c.smart.hue.paired()));

        let key = Key::new("made-up-application-key-0002");
        *answer.lock().unwrap() = Ok(crate::hue::Paired { key, pin: [9; 32], bridge_id: "001788fffe00bb02".into() });
        let (status, body) = pair(" 192.168.50.21 ").await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("made-up-application-key"), "{body}");
        let hue = state.settings.read(|c| c.smart.hue.clone());
        assert_eq!(
            (hue.address.as_deref(), hue.key.as_deref()),
            (Some("192.168.50.21"), Some("made-up-application-key-0002"))
        );
        assert_eq!((hue.pin(), hue.bridge_id.as_str(), hue.enabled), (Some([9; 32]), "001788fffe00bb02", true));
        assert!(
            crate::hue::tests::until(|| bridge.maps.load(std::sync::atomic::Ordering::SeqCst) == 1),
            "polling, rooms first"
        );
        assert_eq!(asked.lock().unwrap().last().map(String::as_str), Some("192.168.50.21"));
    }

    #[tokio::test]
    async fn a_bridge_id_that_makes_no_sense_does_not_undo_a_pairing() {
        use hashheater_core::smart::hue::Key;
        let mut state = state_with_snapshot();
        state.hue = crate::hue::tests::stand_in_link(&Default::default(), |_| {
            let key = Key::new("made-up-application-key-0004");
            Ok(crate::hue::Paired { key, pin: [9; 32], bridge_id: "not an id, with spaces".into() })
        });
        let app = router(state.clone(), UiSource::None);

        let request = with_token("POST", "/api/hue/pair", json!({ "address": "192.168.50.22" }));
        let (status, body) = call(app, from("127.0.0.1", request)).await;

        assert_eq!(status, StatusCode::OK, "{body}");
        let hue = state.settings.read(|c| c.smart.hue.clone());
        assert_eq!((hue.paired(), hue.bridge_id.as_str()), (true, ""), "kept, without the id");
    }

    #[tokio::test]
    async fn the_hue_room_and_the_switch_change_through_its_route() {
        let state = state_with_snapshot();
        state.settings.set(paired_hue).unwrap();
        assert!(state.hue.start(&state.settings));
        let app = router(state.clone(), UiSource::None);
        let patch = |body| call(app.clone(), from("127.0.0.1", with_token("PATCH", "/api/hue", body)));

        assert_eq!(patch(json!({ "room_id": "room-2" })).await.0, StatusCode::OK);
        assert_eq!(state.settings.read(|c| c.smart.hue.room_id.clone()), Some("room-2".into()));
        assert_eq!(patch(json!({ "room_id": "not a room id" })).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(state.settings.read(|c| c.smart.hue.room_id.clone()), Some("room-2".into()));

        assert_eq!(patch(json!({ "enabled": false })).await.0, StatusCode::OK);
        assert!(crate::hue::tests::until(|| !state.hue.is_running()), "off: not asked any more");
        assert_eq!(patch(json!({ "enabled": true })).await.0, StatusCode::OK);
        assert!(state.hue.is_running());
    }

    #[tokio::test]
    async fn forgetting_the_bridge_stops_polling() {
        let state = state_with_snapshot();
        state.settings.set(paired_hue).unwrap();
        assert!(state.hue.start(&state.settings));
        let app = router(state.clone(), UiSource::None);

        let (status, body) = call(app, from("127.0.0.1", with_token("DELETE", "/api/hue", json!({})))).await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(state.settings.read(|c| c.smart.hue.clone()), HueConfig::default());
        assert!(crate::hue::tests::until(|| !state.hue.is_running()));
        assert!(state.hue.polled().seen.is_none());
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

    fn mqtt_call(method: &str, address: &str, body: serde_json::Value) -> HttpRequest<Body> {
        from(address, with_token(method, "/api/mqtt", body))
    }

    #[tokio::test]
    async fn the_broker_is_set_shown_and_forgotten_on_this_machine_only() {
        let state = state_with_snapshot();
        let mqtt = state.mqtt.clone().unwrap();
        let app = router(state, UiSource::None);
        let broker =
            json!({ "enabled": false, "host": "192.168.1.5", "port": 1883, "user": "heater", "password": "pw-marker" });

        for method in ["GET", "PUT", "DELETE"] {
            let (status, body) = call(app.clone(), mqtt_call(method, "192.168.1.30", broker.clone())).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method}: {body}");
        }
        assert_eq!(mqtt.setup(), None, "nothing was set from elsewhere");

        let (status, set) = call(app.clone(), mqtt_call("PUT", "127.0.0.1", broker)).await;
        let (_, shown) = call(app.clone(), mqtt_call("GET", "127.0.0.1", json!({}))).await;

        assert_eq!(status, StatusCode::OK, "{set}");
        assert_eq!(set, shown);
        let shown: serde_json::Value = serde_json::from_str(&shown).unwrap();
        let expected = json!({
            "enabled": false, "host": "192.168.1.5", "port": 1883, "user": "heater", "password_set": true,
            "link": "off", "error": null, "left_behind": false,
        });
        assert_eq!(shown, expected, "where and who, never the password");
        for method in ["GET", "PUT", "DELETE"] {
            let (status, body) = call(app.clone(), mqtt_call(method, "192.168.1.30", json!({}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method}");
            assert!(!body.contains("192.168.1.5") && !body.contains("heater"), "{method}: {body}");
        }

        let (status, forgotten) = call(app, mqtt_call("DELETE", "127.0.0.1", json!({}))).await;

        assert_eq!(status, StatusCode::OK);
        assert!(forgotten.contains(r#""host":null"#) && forgotten.contains(r#""password_set":false"#), "{forgotten}");
        assert_eq!(mqtt.setup(), None);
    }

    #[tokio::test]
    async fn a_saved_broker_password_stays_with_the_broker_and_user_it_was_typed_for() {
        let state = state_with_snapshot();
        let mqtt = state.mqtt.clone().unwrap();
        let app = router(state, UiSource::None);
        let broker = |host: &str, user: &str| json!({ "enabled": true, "host": host, "port": 1, "user": user });
        let mut typed = broker("127.0.0.1", "heater");
        typed["password"] = "pw-marker".into();
        let password = || mqtt.setup().unwrap().password;

        call(app.clone(), mqtt_call("PUT", "127.0.0.1", typed.clone())).await;
        let mut off = broker("127.0.0.1", "heater");
        off["enabled"] = false.into();
        call(app.clone(), mqtt_call("PUT", "127.0.0.1", off)).await;
        assert_eq!(
            (password().as_str(), mqtt.setup().unwrap().enabled),
            ("pw-marker", false),
            "turning it off keeps it"
        );

        for (host, user) in [("192.168.1.9", "heater"), ("127.0.0.1", "somebody-else")] {
            call(app.clone(), mqtt_call("PUT", "127.0.0.1", typed.clone())).await;
            let (status, _) = call(app.clone(), mqtt_call("PUT", "127.0.0.1", broker(host, user))).await;
            assert_eq!((status, password().as_str()), (StatusCode::OK, ""), "{host} as {user} must not get it");
        }
    }

    #[tokio::test]
    async fn an_emptied_broker_password_is_gone() {
        let state = state_with_snapshot();
        let mqtt = state.mqtt.clone().unwrap();
        let app = router(state, UiSource::None);
        let broker = |password: &str| json!({ "enabled": false, "host": "127.0.0.1", "port": 1, "user": "heater", "password": password });

        call(app.clone(), mqtt_call("PUT", "127.0.0.1", broker("pw-marker"))).await;
        let (status, shown) = call(app, mqtt_call("PUT", "127.0.0.1", broker(""))).await;

        assert_eq!(status, StatusCode::OK);
        assert!(shown.contains(r#""password_set":false"#), "{shown}");
        assert_eq!(mqtt.setup().unwrap().password, "");
    }

    #[tokio::test]
    async fn forgetting_a_broker_that_is_gone_says_the_machine_is_still_in_home_assistant() {
        let state = state_with_snapshot();
        let mqtt = state.mqtt.clone().unwrap();
        let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (_stop, asked) = tokio::sync::watch::channel(false);
        let names = mqtt::payload::Names { id: "0a1b2c3d".into(), machine: "test-pc".into() };
        tokio::spawn(mqtt::publish::run(
            mqtt.clone(),
            names,
            state.latest.clone(),
            std::time::Duration::from_secs(30),
            asked,
        ));
        let app = router(state, UiSource::None);
        let broker = json!({ "enabled": true, "host": "127.0.0.1", "port": nobody });
        let (_, set) = call(app.clone(), mqtt_call("PUT", "127.0.0.1", broker)).await;
        assert!(set.contains(r#""left_behind":false"#), "{set}");
        while mqtt.status().link != mqtt::Link::Failed(mqtt::Why::Unreachable) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }

        let (status, forgotten) = call(app, mqtt_call("DELETE", "127.0.0.1", json!({}))).await;

        assert_eq!(status, StatusCode::OK);
        assert!(forgotten.contains(r#""left_behind":true"#) && forgotten.contains(r#""host":null"#), "{forgotten}");
    }

    #[tokio::test]
    async fn a_broker_away_from_home_is_refused() {
        let state = state_with_snapshot();
        let mqtt = state.mqtt.clone().unwrap();
        let app = router(state, UiSource::None);

        for host in ["8.8.8.8", "broker.example.org", "100.64.0.1", ""] {
            let broker = json!({ "enabled": true, "host": host, "port": 1883 });
            let (status, why) = call(app.clone(), mqtt_call("PUT", "127.0.0.1", broker)).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{host}: {why}");
            assert!(why.contains("home network") || why.contains("IPv4"), "{why}");
        }
        assert_eq!(mqtt.setup(), None);
    }

    #[tokio::test]
    async fn a_simulated_run_has_no_broker() {
        let state = AppState { mqtt: None, ..state_with_snapshot() };
        let app = router(state, UiSource::None);

        for method in ["GET", "PUT", "DELETE"] {
            let broker = json!({ "enabled": true, "host": "127.0.0.1", "port": 1883 });
            assert_eq!(
                call(app.clone(), mqtt_call(method, "127.0.0.1", broker.clone())).await.0,
                StatusCode::NOT_FOUND
            );
            let (status, why) = call(app.clone(), mqtt_call(method, "192.168.1.30", broker)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method}: another machine isn't told that it is simulated");
            assert!(!why.contains("simulated"), "{why}");
        }
    }

    #[tokio::test]
    async fn a_broker_hears_nothing_private() {
        use mqtt::publish::tests::Broker;
        let (state, dir, password) = private_state();
        let mut snapshot = state.latest.borrow().clone().unwrap().as_ref().clone();
        snapshot.workload = state.workload.lock().unwrap().status();
        let here = serde_json::to_string(&snapshot).unwrap();
        for planted in ["\"people\":3", "\"cat\":true", "someone", "hue:sensor-marker", "19.8765"] {
            assert!(here.contains(planted), "{planted} is in what the publisher reads");
        }
        let (_snapshot, latest) = tokio::sync::watch::channel(Some(Arc::new(snapshot)));
        let broker = Broker::start().await;
        let mqtt = state.mqtt.clone().unwrap();
        mqtt.set(Some(broker.setup())).unwrap();
        let names = mqtt::payload::Names { id: "0a1b2c3d".into(), machine: "test-pc".into() };
        let (_stop, asked) = tokio::sync::watch::channel(false);
        tokio::spawn(mqtt::publish::run(mqtt, names, latest, std::time::Duration::from_millis(20), asked));

        broker.until("a state", |p| p.iter().any(|(topic, ..)| topic.ends_with("/state"))).await;

        let published = broker.published();
        assert!(published.iter().any(|(_, payload, _)| payload.contains("failed to start")), "why it stopped is told");
        for (topic, payload, _) in &published {
            let flat = format!("{topic} {payload}").replace(' ', "");
            for bad in
                PRIVATE.into_iter().chain([password.as_str(), "broker-pw-marker", "127.0.0.1", "people", "cat\""])
            {
                assert!(!flat.contains(bad), "{topic} tells the broker {bad}: {payload}");
            }
        }
        // Nor do this machine's own answers say the password, or another machine's anything at all.
        let app = router(state, UiSource::None);
        let (_, shown) = call(app.clone(), mqtt_call("GET", "127.0.0.1", json!({}))).await;
        assert!(shown.contains("\"user\":\"heater\"") && !shown.contains("broker-pw-marker"), "{shown}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
