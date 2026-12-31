//! Several whole instances (engine, API, links, database) in one fleet on
//! this machine, each with its own folder. Simulated sensors, real sockets.

use hashheater_server::fleet_join::{ask, JoinDesk, JoinState};
use hashheater_server::{app, fleet_link::Hub, room_sync::RoomSync, UiSource};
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
    hub: Arc<Hub>,
    running: Option<app::Running>,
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
        let m = Self {
            name,
            addr,
            token: built.token,
            home,
            sync: built.sync.unwrap(),
            hub: built.link.unwrap(),
            running: Some(built.running),
        };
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

    /// Sets the weather place the way the settings page does. (Simulated
    /// machines never ask the weather service.)
    fn put_weather(&self, weather: Value) {
        let mut config = self.get("/api/config");
        config["weather"] = weather;
        ureq::put(format!("http://{}/api/config", self.addr))
            .header("authorization", format!("Bearer {}", self.token))
            .send_json(config)
            .unwrap_or_else(|e| panic!("{}: PUT config: {e}", self.name));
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

    a.put_weather(json!({ "enabled": true, "label": "Home", "latitude": 10.0, "longitude": 20.0 }));
    a.post("/api/fleet/password", json!({ "create": true }));
    let password = a.password();
    // A is in the fleet before the others: it leads until somebody chooses.
    a.until("a room in the fleet", |a| a.sync.my_room().is_some()).await;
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
                // Without a link to B, C has its temperature from A.
                let heard = chosen && m.name == "c";
                let is = |x: &Value| x["leads"] != heard && x["id"] == leader.id() && x["main"] == chosen;
                rooms.len() == 1
                    && rooms[0]["machines"].as_array().unwrap().len() == 3
                    && rooms[0]["machines"].as_array().unwrap().iter().any(is)
            })
            .await;
        }
    }

    // One weather place for the fleet, without the name it has on A.
    let weather = |m: &Machine| m.get("/api/config")["weather"].clone();
    for m in [&b, &c] {
        let there = json!({ "enabled": true, "label": "", "latitude": 10.0, "longitude": 20.0 });
        m.until("A's weather place", |m| weather(m) == there).await;
    }
    c.put_weather(json!({ "enabled": false, "label": "", "latitude": 10.0, "longitude": 20.0 }));
    for m in [&a, &b] {
        m.until("the weather off", |m| weather(m)["enabled"] == false).await;
    }
    assert_eq!(weather(&a)["label"], "Home");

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

    // C goes into a new room: nobody is there, and the office doesn't notice.
    c.post("/api/rooms", json!({ "name": " Attic " }));
    c.until("the attic", |c| c.room()["name"] == "Attic" && c.room()["activity"]["people"] == 0).await;
    assert_eq!(c.room()["target_c"], 23.0, "described like the office");
    c.patch_room(json!({ "target_c": 16.0 }));
    c.post("/api/room/observe", json!({ "temp_c": 12.0 }));
    c.until("the attic's temperature", |c| (c.temp() - 12.0).abs() < 0.3).await;
    for m in [&a, &b] {
        m.until("both rooms", |m| m.sync.rooms().len() == 2).await;
        assert!(m.room()["name"] == "Office" && m.room()["target_c"] == 23.0, "{}", m.room());
        assert!(m.room()["activity"]["people"] == 2 && m.temp() > 23.0, "{}", m.room());
    }
    assert!(c.sync.add_room("office").unwrap_err().contains("already"));
    assert!(c.sync.add_room("  ").is_err());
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

/// Asks `member` to let `m` in, answers for the person at both screens and
/// returns how it ended. (Without mDNS, so not through /api/fleet/joining.)
async fn join(m: &Machine, member: &Machine, decision: &str) -> JoinState {
    let desk = Arc::new(JoinDesk::default());
    let asking = tokio::spawn(ask(m.hub.clone(), desk.clone(), member.name.into(), member.addr.to_string()));
    let waiting = || member.get("/api/fleet/requests")["request"]["digits"].as_str().map(str::to_string);
    member.until("the request", |_| waiting().is_some()).await;
    let theirs = waiting().unwrap();
    m.until("the digits", |_| matches!(desk.state(), JoinState::Compare { .. })).await;
    let JoinState::Compare { digits, .. } = desk.state() else { unreachable!() };
    assert_eq!(digits, theirs, "both screens show the same");
    assert!(!m.hub.has_password(), "nothing is handed over before the approval");
    assert!(desk.confirm(true));
    member.post("/api/fleet/requests", json!({ "decision": decision, "digits": theirs }));
    asking.await.unwrap();
    desk.state()
}

/// Asks where nobody can say yes and returns the reason shown to the person.
async fn refused(m: &Machine, addr: &str) -> String {
    let desk = Arc::new(JoinDesk::default());
    ask(m.hub.clone(), desk.clone(), "PC".into(), addr.into()).await;
    match desk.state() {
        JoinState::Failed { error, .. } => error,
        s => panic!("{s:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_machine_joins_with_six_digits_and_moves_in() {
    let a = Machine::start("ja", &[]).await;
    let (mut b, c) = (Machine::start("jb", &[&a]).await, Machine::start("jc", &[&a]).await);
    a.patch_room(json!({ "name": "Office", "target_c": 21.5, "base_c": 17.0 }));
    b.patch_room(json!({ "name": "Office", "target_c": 19.0 }));
    let why = refused(&b, &a.addr.to_string()).await;
    assert!(why.contains("isn't in a fleet yet"), "{why}");
    a.post("/api/fleet/password", json!({ "create": true }));

    let end = join(&b, &a, "approve").await;
    assert!(matches!(end, JoinState::Joined { .. }), "{end:?}");
    assert!(b.password() == a.password(), "the fleet's password");
    b.until("both rooms", |b| b.sync.rooms().len() == 2).await;
    b.post("/api/rooms/move", json!({ "room": a.sync.my_room().unwrap() }));
    for m in [&a, &b] {
        m.until("one room with both", |m| {
            let v = m.get("/api/rooms");
            v["rooms"].as_array().unwrap().len() == 1 && v["rooms"][0]["machines"].as_array().unwrap().len() == 2
        })
        .await;
    }
    b.until("the office's target", |b| b.room()["target_c"] == 21.5).await;
    // Another room than B's was: errors from before say nothing about it.
    let described = |m: &Machine| m.get("/api/events").to_string().matches("room.described").count();
    b.until("the new description in the log", |b| described(b) == 1).await;

    // At most one attempt per 10 s, so the next one waits.
    let why = refused(&c, &a.addr.to_string()).await;
    assert!(why.contains("try again"), "{why}");
    tokio::time::sleep(Duration::from_secs(10)).await;
    let end = join(&c, &a, "reject").await;
    assert!(matches!(end, JoinState::Failed { .. }), "{end:?}");
    assert!(!c.hub.has_password());

    let leads = |a: &Machine, m: &str| {
        let v = a.get("/api/rooms");
        let machines = v["rooms"][0]["machines"].as_array().unwrap();
        machines.iter().filter(|x| x["leads"] == true).map(|x| x["id"].as_str().unwrap()).eq([m])
    };
    a.post("/api/rooms/main", json!({ "room": a.sync.my_room().unwrap(), "machine": b.id() }));
    a.until("B leads", |a| leads(a, &b.id())).await;

    // B is closed: its heat is gone at once, not when A stops waiting for it.
    let others_w = |a: &Machine| a.room()["other_heat_w"].as_f64().unwrap();
    a.until("B's heat", |a| others_w(a) > 1.0).await;
    let running = b.running.take().unwrap();
    tokio::task::spawn_blocking(|| running.stop()).await.unwrap();
    let closed = Instant::now();
    a.until("no heat from B", |a| others_w(a) == 0.0).await;
    a.until("A leads instead of B", |a| leads(a, &a.id())).await;
    assert!(closed.elapsed() < Duration::from_secs(10));
}

#[test]
fn nothing_of_an_instance_that_stopped_goes_on() {
    let home = std::env::temp_dir().join(format!("hh-e2e-stop-{:08x}", rand::random::<u32>()));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let built = app::build(app::Options {
        sim: true,
        allow_hosts: Vec::new(),
        ui: UiSource::None,
        history: true,
        port: 0,
        lan: false,
        handle: runtime.handle().clone(),
        home: Some(home.clone()),
        dial: Vec::new(),
    })
    .unwrap();
    let fleet = Arc::downgrade(&built.running.fleet);
    let room = Arc::downgrade(built.sync.as_ref().unwrap());
    let links = Arc::downgrade(built.link.as_ref().unwrap());
    let app::Built { router, running, sync, link, .. } = built;
    assert!(!running.broke());

    running.stop();
    drop((router, sync, link));
    runtime.shutdown_timeout(Duration::from_secs(2));

    assert!(fleet.upgrade().is_none(), "the fleet, and with it the API and the work it holds");
    assert!(room.upgrade().is_none(), "the shared room");
    assert!(links.upgrade().is_none(), "the fleet links");
    let _ = std::fs::remove_dir_all(home);
}
