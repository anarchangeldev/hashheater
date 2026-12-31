//! Wiring: config + history + token + engine + router, shared by
//! `hashheater serve` and the desktop GUI.

use crate::engine::Engine;
use crate::{security, AppState, UiSource};
use axum::Router;
use hashheater_core::config;
use hashheater_core::sensors::SensorHub;
use hashheater_core::settings::Settings;
use hashheater_core::storage::Store;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub struct Options {
    pub sim: bool,
    /// Extra host names accepted besides localhost (for LAN access).
    pub allow_hosts: Vec<String>,
    pub ui: UiSource,
    pub history: bool,
    /// Port the local server listens on (LAN listeners use the same one).
    pub port: u16,
    /// `--lan`: turn the fleet on now, whatever the saved setting says.
    pub lan: bool,
    /// Runtime that serves the LAN listeners when the fleet is turned on.
    pub handle: tokio::runtime::Handle,
    /// Config and data under this folder (`config/`, `data/`) instead of the
    /// user's. Several instances in one process (tests) each get their own.
    pub home: Option<PathBuf>,
    /// Addresses (`host:port`) to keep fleet links to besides the ones mDNS
    /// finds.
    pub dial: Vec<String>,
}

pub struct Built {
    pub router: Router,
    pub db_path: Option<PathBuf>,
    pub token_path: PathBuf,
    pub token: String,
    pub running: Running,
    /// The shared room, when this instance can link to a fleet.
    pub sync: Option<Arc<crate::room_sync::RoomSync>>,
    /// The fleet links of this instance.
    pub link: Option<Arc<crate::fleet_link::Hub>>,
}

/// What runs in an instance. Keep it for as long as the instance is wanted
/// and `stop` it at the end: that is what ends heating, mining and folding.
pub struct Running {
    pub fleet: Arc<crate::lan::FleetControl>,
    engine: crate::engine::EngineThread,
    sync: Option<Arc<crate::room_sync::RoomSync>>,
    mqtt: Option<crate::mqtt::publish::Thread>,
}

impl Running {
    /// The engine ended without anybody stopping it.
    pub fn broke(&self) -> bool {
        self.engine.is_finished()
    }

    /// First what heats, then the fleet. Takes a second or two.
    pub fn stop(self) {
        self.engine.stop();
        // The broker hears "offline" once nothing heats any more.
        self.mqtt.into_iter().for_each(crate::mqtt::publish::Thread::stop);
        if self.sync.is_some_and(|s| s.goodbye()) {
            std::thread::sleep(crate::room_sync::TO_GO_OUT);
        }
        self.fleet.close();
    }
}

/// Load config, open history, start the engine thread and build the router.
pub fn build(opts: Options) -> anyhow::Result<Built> {
    let (config_dir, data_dir) = match &opts.home {
        Some(h) => (Some(h.join("config")), Some(h.join("data"))),
        None => (config::config_dir(), config::data_dir()),
    };
    // One log per process, so not for instances with a home of their own.
    if let (None, Some(dir)) = (&opts.home, &data_dir) {
        crate::log::start(&dir.join(if opts.sim { "hashheater-sim.log" } else { "hashheater.log" }));
        tracing::info!("HashHeater {} starts", env!("CARGO_PKG_VERSION"));
    }
    let (settings, reset) = Settings::load(config_dir.as_ref().map(|d| d.join("config.json")))?;
    if !reset.is_empty() {
        tracing::warn!("config.json made no sense in: {}. Those are back at their defaults; the file as it was is kept as config.unrepaired.json", reset.join(", "));
    }
    let saved_fleet = settings.read(|c| c.fleet.clone());

    // Simulated runs get their own database so fake data never mixes with real history.
    let db_path = if opts.history {
        data_dir.as_ref().map(|d| d.join(if opts.sim { "hashheater-sim.db" } else { "hashheater.db" }))
    } else {
        None
    };
    let writer = db_path.as_deref().map(Store::open).transpose()?;
    let reader = db_path.as_deref().map(Store::open).transpose()?.map(|s| Arc::new(Mutex::new(s)));

    let token_path =
        config_dir.as_ref().map(|d| d.join("api-token")).ok_or_else(|| anyhow::anyhow!("no config directory"))?;
    let token = security::load_or_create_token(&token_path)?;
    let host = crate::fleet::host_name();
    let guard = Arc::new(security::Guard::new(opts.allow_hosts, token.clone()).with_host_name(&host));
    // Simulated instances get their own name so they can run next to a real one.
    let fleet_name = if opts.sim { format!("{}-sim", &host[..host.floor_char_boundary(59)]) } else { host };
    let fleet = Arc::new(crate::lan::FleetControl::new(
        opts.port,
        fleet_name,
        fleet_id(&token_path.with_file_name("fleet-id"))?,
        guard.clone(),
        opts.handle.clone(),
    ));

    let hub = if opts.sim { SensorHub::simulated() } else { SensorHub::with_default_providers() };
    let (engine, latest) = Engine::new(hub, opts.sim, settings.clone(), writer);
    let members = fleet.clone();
    let engine = engine.with_members(Box::new(move || members.fleet().map(|f| f.members()).unwrap_or_default()));
    let observation = engine.observation();
    let activity = engine.activity();
    let workload = engine.workload();
    let mining = engine.mining();
    let weather = engine.weather();
    let hue = engine.hue();
    // Simulated instances share this install's id: they never link, unless
    // they have a home of their own (and so their own id).
    let link = (!opts.sim || opts.home.is_some()).then(|| {
        let path = token_path.with_file_name("fleet-password");
        let hub = crate::fleet_link::Hub::new(fleet.service_id().to_string(), crate::fleet::host_name(), path);
        let f = fleet.clone();
        let extra = opts.dial.clone();
        crate::fleet_link::spawn_dialer(
            hub.clone(),
            move || f.fleet().map(|x| x.members()).unwrap_or_default(),
            extra,
            opts.handle.clone(),
        );
        hub
    });
    let science = engine.science();
    // The shared room rides on the fleet links.
    let sync = match (&link, data_dir.clone()) {
        (Some(hub), Some(dir)) => {
            Some(crate::room_sync::RoomSync::new(hub.clone(), dir, fleet.service_id(), crate::fleet::host_name()))
        }
        _ => None,
    };
    let engine = match &sync {
        Some(s) => engine.with_sync(s.clone()),
        None => engine,
    };
    let engine = engine.spawn();
    // Simulated numbers are nobody's home: they go to no broker.
    let mqtt = (!opts.sim).then(|| crate::mqtt::Mqtt::load(Some(token_path.with_file_name("mqtt-broker"))));
    let names = crate::mqtt::payload::Names { id: fleet.service_id().to_string(), machine: crate::fleet::host_name() };
    // Without its thread nothing is told; everything else works as ever.
    let telling = mqtt.clone().and_then(|m| {
        let thread = crate::mqtt::publish::spawn(m, names, latest.clone());

        thread.inspect_err(|e| tracing::warn!("MQTT is not available: its thread didn't start: {e}")).ok()
    });

    let state = AppState {
        latest,
        settings,
        store: reader,
        guard,
        observation,
        activity,
        fleet: fleet.clone(),
        workload,
        mining,
        science,
        weather,
        hue,
        link: link.clone(),
        join_desk: Default::default(),
        joining: Default::default(),
        sync: sync.clone(),
        mqtt,
    };
    let router = crate::router(state, opts.ui);
    fleet.set_router(router.clone());
    fleet.restore(saved_fleet.enabled, saved_fleet.networks);
    if opts.lan {
        // `--lan` is explicit consent for the networks we're on now (this run only).
        fleet.set_enabled(true, crate::lan::Approve::AllHere);
    }
    Ok(Built {
        router,
        db_path,
        token_path,
        token,
        running: Running { fleet, engine, sync: sync.clone(), mqtt: telling },
        sync,
        link,
    })
}

/// Stable random id for this install's mDNS host name (`hashheater-<id>.local`).
fn fleet_id(path: &std::path::Path) -> anyhow::Result<String> {
    if let Ok(id) = std::fs::read_to_string(path) {
        let id = id.trim();
        if id.len() == 8 && id.chars().all(|c| c.is_ascii_hexdigit()) {
            return Ok(id.to_string());
        }
    }
    let id = security::generate_token()[..8].to_string();
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(path, &id)?;
    Ok(id)
}

/// The API token of this user (created on first use).
pub fn token() -> anyhow::Result<String> {
    let path = config::default_token_path().ok_or_else(|| anyhow::anyhow!("no config directory"))?;
    security::load_or_create_token(&path)
}

/// Is this install in a fleet (its rooms are shared)? Reads only whether the
/// password file is there.
pub fn in_fleet() -> bool {
    config::default_token_path().is_some_and(|p| p.with_file_name("fleet-password").exists())
}

/// Is a HashHeater already answering on this port? (Plain HTTP, no client crate.)
pub fn already_running(port: u16) -> bool {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_millis(800)));
    let req = format!("GET /api/snapshot HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n");
    if s.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 512];
    let n = s.read(&mut buf).unwrap_or(0);
    let head = String::from_utf8_lossy(&buf[..n]);
    // 200 with data, or 503 "no data yet" while the engine warms up.
    (head.starts_with("HTTP/1.1 200") && head.contains("application/json")) || head.contains("no data yet")
}
