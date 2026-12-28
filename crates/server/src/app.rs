//! Wiring: config + history + token + engine + router, shared by
//! `hashheater serve` and the desktop GUI.

use crate::engine::Engine;
use crate::{security, AppState, UiSource};
use axum::Router;
use hashheater_core::config::{self, Config};
use hashheater_core::sensors::SensorHub;
use hashheater_core::storage::{self, Store};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

pub struct Options {
    pub sim: bool,
    /// Extra host names accepted besides localhost (for LAN access).
    pub allow_hosts: Vec<String>,
    pub ui: UiSource,
    pub history: bool,
    /// `Some(port)` with `--lan`: join the fleet (mDNS) and accept LAN hosts.
    pub lan_port: Option<u16>,
}

pub struct Built {
    pub router: Router,
    pub db_path: Option<PathBuf>,
    pub token_path: PathBuf,
    pub token: String,
}

/// Load config, open history, start the engine thread and build the router.
pub fn build(opts: Options) -> anyhow::Result<Built> {
    let config_path = config::default_config_path();
    let cfg = match &config_path {
        Some(p) => Config::load(p)?,
        None => Config::default(),
    };
    let shared = Arc::new(RwLock::new(cfg));

    // Simulated runs get their own database so fake data never mixes with real history.
    let db_path = if opts.history {
        storage::default_db_path().map(|p| if opts.sim { p.with_file_name("hashheater-sim.db") } else { p })
    } else {
        None
    };
    let writer = db_path.as_deref().map(Store::open).transpose()?;
    let reader = db_path.as_deref().map(Store::open).transpose()?.map(|s| Arc::new(Mutex::new(s)));

    let token_path = config::default_token_path().ok_or_else(|| anyhow::anyhow!("no config directory"))?;
    let token = security::load_or_create_token(&token_path)?;
    let mut guard = security::Guard::new(opts.allow_hosts, token.clone());
    let fleet = match opts.lan_port {
        Some(port) => {
            guard = guard.for_lan(&crate::fleet::host_name());
            // Simulated instances get their own name so they can run next to a real one.
            let name = crate::fleet::host_name() + if opts.sim { "-sim" } else { "" };
            match fleet_id().and_then(|id| crate::fleet::start(port, name, &id)) {
                Ok(f) => Some(f),
                Err(e) => {
                    eprintln!("   ⚠ fleet discovery unavailable: {e}");
                    None
                }
            }
        }
        None => None,
    };
    let guard = Arc::new(guard);

    let hub = if opts.sim { SensorHub::simulated() } else { SensorHub::with_default_providers() };
    let (engine, latest) = Engine::new(hub, opts.sim, shared.clone(), writer);
    let observation = engine.observation();
    engine.spawn();

    let state = AppState { latest, config: shared, config_path, store: reader, guard, observation, fleet };
    Ok(Built { router: crate::router(state, opts.ui), db_path, token_path, token })
}

/// Stable random id for this install's mDNS host name (`hashheater-<id>.local`).
fn fleet_id() -> anyhow::Result<String> {
    let path =
        config::default_token_path().ok_or_else(|| anyhow::anyhow!("no config directory"))?.with_file_name("fleet-id");
    if let Ok(id) = std::fs::read_to_string(&path) {
        let id = id.trim();
        if id.len() == 8 && id.chars().all(|c| c.is_ascii_hexdigit()) {
            return Ok(id.to_string());
        }
    }
    let id = security::generate_token()[..8].to_string();
    std::fs::write(&path, &id)?;
    Ok(id)
}

/// The API token of this user (created on first use).
pub fn token() -> anyhow::Result<String> {
    let path = config::default_token_path().ok_or_else(|| anyhow::anyhow!("no config directory"))?;
    security::load_or_create_token(&path)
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
