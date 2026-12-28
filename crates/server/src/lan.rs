//! Turning the fleet on and off while running.
//!
//! The main listener is always `127.0.0.1` only. Turning the fleet on adds
//! listeners on this machine's LAN addresses (same port) and advertises it
//! over mDNS; turning it off closes those listeners and withdraws the
//! record. The firewall prompt (if any) therefore appears only when the user
//! actually turns the fleet on.

use crate::fleet::{self, Fleet, Running};
use crate::security::Guard;
use axum::Router;
use serde::Serialize;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::watch;

pub struct FleetControl {
    port: u16,
    name: String,
    service_id: String,
    guard: Arc<Guard>,
    handle: tokio::runtime::Handle,
    router: OnceLock<Router>,
    active: Mutex<Option<Active>>,
    last_error: Mutex<Option<String>>,
}

struct Active {
    running: Running,
    shutdown: watch::Sender<bool>,
    listening: Vec<SocketAddr>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub enabled: bool,
    /// LAN addresses this machine answers on while enabled.
    pub listening: Vec<String>,
    pub name: String,
    pub error: Option<String>,
}

/// This machine's LAN IPv4 addresses (no loopback, no link-local).
fn lan_ipv4() -> Vec<IpAddr> {
    if_addrs::get_if_addrs()
        .map(|ifs| {
            ifs.into_iter()
                .filter(|i| !i.is_loopback())
                .map(|i| i.ip())
                .filter(|ip| matches!(ip, IpAddr::V4(v4) if !v4.is_link_local() && !v4.is_unspecified()))
                .collect()
        })
        .unwrap_or_default()
}

impl FleetControl {
    pub fn new(port: u16, name: String, service_id: String, guard: Arc<Guard>, handle: tokio::runtime::Handle) -> Self {
        Self {
            port,
            name,
            service_id,
            guard,
            handle,
            router: OnceLock::new(),
            active: Mutex::new(None),
            last_error: Mutex::new(None),
        }
    }

    /// The router LAN listeners serve (set once, after it is built).
    pub fn set_router(&self, router: Router) {
        let _ = self.router.set(router);
    }

    pub fn fleet(&self) -> Option<Fleet> {
        self.active.lock().ok()?.as_ref().map(|a| a.running.fleet.clone())
    }

    pub fn status(&self) -> Status {
        let active = self.active.lock().ok();
        let listening = active
            .as_ref()
            .and_then(|a| a.as_ref())
            .map(|a| a.listening.iter().map(|s| s.to_string()).collect())
            .unwrap_or_default();
        Status {
            enabled: active.as_ref().is_some_and(|a| a.is_some()),
            listening,
            name: self.name.clone(),
            error: self.last_error.lock().ok().and_then(|e| e.clone()),
        }
    }

    pub fn set_enabled(&self, on: bool) -> anyhow::Result<Status> {
        let result = if on {
            self.enable()
        } else {
            self.disable();
            Ok(())
        };
        if let Ok(mut e) = self.last_error.lock() {
            *e = result.as_ref().err().map(|e| e.to_string());
        }
        result.map(|_| self.status())
    }

    fn enable(&self) -> anyhow::Result<()> {
        let mut active = self.active.lock().map_err(|_| anyhow::anyhow!("lock"))?;
        if active.is_some() {
            return Ok(());
        }
        let router = self.router.get().cloned().ok_or_else(|| anyhow::anyhow!("server not ready"))?;
        let ips = lan_ipv4();
        anyhow::ensure!(!ips.is_empty(), "no network connection found");

        let (tx, rx) = watch::channel(false);
        let mut listening = Vec::new();
        let mut last_err = None;
        for ip in ips {
            let addr = SocketAddr::new(ip, self.port);
            let std_listener = match std::net::TcpListener::bind(addr) {
                Ok(l) => l,
                Err(e) => {
                    last_err = Some(format!("{addr}: {e}"));
                    continue;
                }
            };
            std_listener.set_nonblocking(true)?;
            let (router, mut rx) = (router.clone(), rx.clone());
            self.handle.spawn(async move {
                let Ok(listener) = tokio::net::TcpListener::from_std(std_listener) else { return };
                let app = router.into_make_service_with_connect_info::<SocketAddr>();
                let _ = axum::serve(listener, app)
                    .with_graceful_shutdown(async move {
                        let _ = rx.changed().await;
                    })
                    .await;
            });
            listening.push(addr);
        }
        if listening.is_empty() {
            anyhow::bail!("could not listen on the network: {}", last_err.unwrap_or_default());
        }

        self.guard.set_lan(true);
        let running = match fleet::start(self.port, self.name.clone(), &self.service_id) {
            Ok(r) => r,
            Err(e) => {
                let _ = tx.send(true);
                self.guard.set_lan(false);
                return Err(e);
            }
        };
        *active = Some(Active { running, shutdown: tx, listening });
        Ok(())
    }

    fn disable(&self) {
        let taken = self.active.lock().ok().and_then(|mut a| a.take());
        if let Some(a) = taken {
            let _ = a.shutdown.send(true);
            a.running.stop();
        }
        self.guard.set_lan(false);
    }
}
