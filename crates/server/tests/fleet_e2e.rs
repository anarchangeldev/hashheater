//! Several whole instances (engine, API, links, database) in one fleet on
//! this machine, each with its own folder. Simulated sensors, real sockets.

use hashheater_server::{app, room_sync::RoomSync, UiSource};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Machine {
    name: &'static str,
    addr: SocketAddr,
    token: String,
    home: PathBuf,
    sync: Arc<RoomSync>,
}

impl Machine {
    async fn start(name: &'static str, dial: &[&Machine]) -> Self {
        let home = std::env::temp_dir().join(format!("hh-e2e-{name}-{:08x}", rand::random::<u32>()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let built = app::build(app::Options {
            sim: true,
            allow_hosts: Vec::new(),
            ui: UiSource::None,
            history: true,
            port: addr.port(),
            lan: false,
            handle: tokio::runtime::Handle::current(),
            home: Some(home.clone()),
            dial: dial.iter().map(|m| m.addr.to_string()).collect(),
        })
        .unwrap();
        let service = built.router.into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
        let m = Self { name, addr, token: built.token, home, sync: built.sync.unwrap() };
        m.until("its first snapshot", |m| m.try_get("/api/snapshot").is_some()).await;
        m
    }

    fn try_get(&self, path: &str) -> Option<Value> {
        ureq::get(format!("http://{}{path}", self.addr)).call().ok()?.body_mut().read_json().ok()
    }

    fn get(&self, path: &str) -> Value {
        self.try_get(path).unwrap_or_else(|| panic!("{}: GET {path}", self.name))
    }

    fn post(&self, path: &str, body: Value) {
        let auth = format!("Bearer {}", self.token);
        ureq::post(format!("http://{}{path}", self.addr))
            .header("authorization", auth)
            .send_json(body)
            .unwrap_or_else(|e| panic!("{}: POST {path}: {e}", self.name));
    }

    fn patch_room(&self, body: Value) {
        let auth = format!("Bearer {}", self.token);
        ureq::patch(format!("http://{}/api/room", self.addr))
            .header("authorization", auth)
            .send_json(body)
            .unwrap_or_else(|e| panic!("{}: PATCH room: {e}", self.name));
    }

    fn password(&self) -> String {
        let auth = format!("Bearer {}", self.token);
        let mut r =
            ureq::get(format!("http://{}/api/fleet/password", self.addr)).header("authorization", auth).call().unwrap();
        let v: Value = r.body_mut().read_json().unwrap();
        v["password"].as_str().unwrap().to_string()
    }

    fn id(&self) -> String {
        self.get("/api/fleet/links")["id"].as_str().unwrap().to_string()
    }

    fn room(&self) -> Value {
        self.get("/api/snapshot")["room"].clone()
    }

    fn temp(&self) -> f64 {
        self.room()["current_c"].as_f64().unwrap()
    }

    fn corrections(&self) -> usize {
        self.sync.room_events().iter().filter(|e| e.1 == "room.observed").count()
    }

    async fn until(&self, what: &str, f: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(30);
        while !f(self) {
            assert!(Instant::now() < end, "{}: waited too long for {what}; room: {}", self.name, self.room());
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

/// B and C only have a link to A, so between them everything goes through A.
#[tokio::test(flavor = "multi_thread")]
async fn three_machines_share_one_room() {
    let a = Machine::start("a", &[]).await;
    let (b, c) = (Machine::start("b", &[&a]).await, Machine::start("c", &[&a]).await);
    a.patch_room(json!({ "name": "Office", "target_c": 21.5 }));
    b.patch_room(json!({ "name": "B's own", "target_c": 19.0 }));
    c.patch_room(json!({ "name": "C's own", "target_c": 18.0 }));
    // Corrected before there was a fleet.
    a.post("/api/room/observe", json!({ "temp_c": 17.0 }));
    a.until("its own correction in the history", |a| a.get("/api/events").to_string().contains("room.observed")).await;

    a.post("/api/fleet/password", json!({ "create": true }));
    let password = a.password();
    for m in [&b, &c] {
        m.post("/api/fleet/password", json!({ "password": password }));
    }
    // Every machine sees the rooms of all; nobody is moved without asking.
    for m in [&a, &b, &c] {
        m.until("all rooms", |m| m.sync.rooms().len() == 3).await;
    }
    assert_eq!(b.room()["name"], "B's own");
    let office = a.sync.my_room().unwrap();
    for m in [&b, &c] {
        m.post("/api/rooms/move", json!({ "room": office }));
    }

    // The room's description, estimate and past arrive.
    for m in [&b, &c] {
        m.until("the office", |m| m.room()["name"] == "Office" && m.room()["target_c"] == 21.5).await;
        m.until("the office's temperature", |m| (m.temp() - a.temp()).abs() < 0.3).await;
        m.until("the correction from before", |m| m.corrections() == 1).await;
    }

    // One room is left, and everyone agrees who leads it: first whoever
    // came first, then the one chosen (on a machine that isn't it).
    for (leader, chosen) in [(&a, false), (&b, true)] {
        if chosen {
            c.post("/api/rooms/main", json!({ "room": office, "machine": leader.id() }));
        }
        for m in [&a, &b, &c] {
            m.until("the leader", |m| {
                let v = m.get("/api/rooms");
                let rooms = v["rooms"].as_array().unwrap();
                let is = |x: &Value| x["leads"] == true && x["id"] == leader.id() && x["main"] == chosen;
                rooms.len() == 1
                    && rooms[0]["machines"].as_array().unwrap().len() == 3
                    && rooms[0]["machines"].as_array().unwrap().iter().any(is)
            })
            .await;
        }
    }

    // An edit and a switch on C reach B through A, and leave the rest alone.
    c.patch_room(json!({ "target_c": 23.0 }));
    c.post("/api/room/activity", json!({ "airing": true, "people": 2 }));
    for m in [&a, &b] {
        m.until("C's edit", |m| m.room()["target_c"] == 23.0 && m.room()["activity"]["airing"] == true).await;
        m.until("the people", |m| m.room()["activity"]["people"] == 2).await;
        assert_eq!(m.room()["name"], "Office");
    }
    b.post("/api/room/activity", json!({ "airing": false }));
    for m in [&a, &c] {
        m.until("B closing the window", |m| m.room()["activity"]["airing"] == false).await;
    }

    // A temperature typed on C counts everywhere and is one event, not three.
    c.post("/api/room/observe", json!({ "temp_c": 24.0 }));
    for m in [&a, &b, &c] {
        m.until("C's correction", |m| (m.temp() - 24.0).abs() < 0.3 && m.corrections() == 2).await;
    }
    let learned = |m: &Machine| m.room()["learned"]["offset_c"].clone();
    for m in [&a, &b] {
        m.until("what the correction taught", |m| learned(m) == learned(&c)).await;
    }
}

/// The LAN sees nothing of the fleet's inside without the password.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_password_gets_nothing() {
    let a = Machine::start("wa", &[]).await;
    let b = Machine::start("wb", &[&a]).await;
    a.patch_room(json!({ "name": "Office" }));
    for m in [&a, &b] {
        m.post("/api/fleet/password", json!({ "create": true }));
    }
    // Longer than one round of dialing.
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert_eq!((a.sync.rooms().len(), b.sync.rooms().len()), (1, 1));
}
