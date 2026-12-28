//! Turning the fleet on and off while running.
//!
//! The main listener is always `127.0.0.1` only. With the fleet on, HashHeater
//! also listens on this machine's *home network* addresses (same port) and
//! advertises itself over mDNS on exactly those interfaces.
//!
//! Privacy rules:
//! - Only private (RFC 1918) IPv4 addresses on ordinary interfaces. VPN,
//!   tunnel, point-to-point and virtual-machine adapters are never used, so a
//!   work laptop on a company VPN doesn't share its room data there.
//! - Consent is per network: the user approves the network(s) they are on
//!   when turning the fleet on. On any other network the fleet stays paused
//!   and the dashboard asks again.
//! - Addresses are re-checked every few seconds, so joining another network
//!   or getting a new address closes old listeners and opens approved ones.

use crate::fleet::{self, Fleet, Running};
use crate::security::Guard;
use axum::Router;
use serde::Serialize;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::watch;

const RECHECK_EVERY: Duration = Duration::from_secs(10);

/// One usable home-network address and the network it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeAddr {
    pub ip: Ipv4Addr,
    /// e.g. "192.168.1.0/24"
    pub network: String,
    pub interface: String,
}

/// Interface names that are tunnels, VPNs or virtual machines/containers.
fn is_virtual_or_tunnel(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    const PREFIXES: &[&str] = &[
        "utun", "tun", "tap", "ppp", "wg", "ipsec", "gif", "stf", "awdl", "llw", "veth", "virbr", "docker", "br-", "zt",
    ];
    const CONTAINS: &[&str] = &[
        "vpn",
        "wireguard",
        "tailscale",
        "zerotier",
        "nordlynx",
        "openvpn",
        "wintun",
        "tap-windows",
        "forti",
        "anyconnect",
        "cisco",
        "globalprotect",
        "pangp",
        "juniper",
        "pulse",
        "hamachi",
        "vethernet",
        "hyper-v",
        "virtualbox",
        "vmware",
        "vbox",
        "wsl",
        "loopback",
        "bluetooth",
    ];
    PREFIXES.iter().any(|p| n.starts_with(p)) || CONTAINS.iter().any(|c| n.contains(c))
}

fn is_private(ip: &Ipv4Addr) -> bool {
    ip.is_private() && !ip.is_link_local() && !ip.is_loopback()
}

fn network_of(ip: Ipv4Addr, mask: Ipv4Addr) -> String {
    let prefix = u32::from(mask).count_ones();
    let net = Ipv4Addr::from(u32::from(ip) & u32::from(mask));
    format!("{net}/{prefix}")
}

/// This machine's home-network addresses right now.
pub fn home_addrs() -> Vec<HomeAddr> {
    let Ok(ifs) = if_addrs::get_if_addrs() else { return Vec::new() };
    let mut out: Vec<HomeAddr> = ifs
        .into_iter()
        .filter(|i| !i.is_loopback() && !is_virtual_or_tunnel(&i.name))
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(v4) if is_private(&v4.ip) => {
                Some(HomeAddr { ip: v4.ip, network: network_of(v4.ip, v4.netmask), interface: i.name })
            }
            _ => None,
        })
        .collect();
    out.sort_by_key(|a| a.ip);
    out.dedup_by_key(|a| a.ip);
    out
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    /// The user wants the fleet on.
    pub enabled: bool,
    /// Actually visible on the network right now.
    pub active: bool,
    /// Addresses this machine answers on.
    pub listening: Vec<String>,
    /// Home networks we're on that the user hasn't approved yet.
    pub pending_networks: Vec<String>,
    /// Networks the user has approved.
    pub approved_networks: Vec<String>,
    pub name: String,
    pub error: Option<String>,
}

#[derive(Default)]
struct Inner {
    wanted: bool,
    approved: Vec<String>,
    listeners: HashMap<SocketAddr, watch::Sender<bool>>,
    running: Option<Running>,
    running_addrs: Vec<Ipv4Addr>,
    pending: Vec<String>,
    error: Option<String>,
}

pub struct FleetControl {
    port: u16,
    name: String,
    service_id: String,
    guard: Arc<Guard>,
    handle: tokio::runtime::Handle,
    router: OnceLock<Router>,
    inner: Mutex<Inner>,
}

impl FleetControl {
    pub fn new(port: u16, name: String, service_id: String, guard: Arc<Guard>, handle: tokio::runtime::Handle) -> Self {
        Self { port, name, service_id, guard, handle, router: OnceLock::new(), inner: Mutex::default() }
    }

    /// The router LAN listeners serve (set once, after it is built).
    pub fn set_router(&self, router: Router) {
        let _ = self.router.set(router);
    }

    /// Restore the saved state at start. `approved` are the networks the user
    /// agreed to earlier.
    pub fn restore(self: &Arc<Self>, wanted: bool, approved: Vec<String>) {
        if let Ok(mut i) = self.inner.lock() {
            i.wanted = wanted;
            i.approved = approved;
        }
        self.reconcile();
        // Follow network changes for as long as the process runs.
        let me = Arc::downgrade(self);
        let _ = std::thread::Builder::new().name("hashheater-fleet-watch".into()).spawn(move || loop {
            std::thread::sleep(RECHECK_EVERY);
            match me.upgrade() {
                Some(c) => c.reconcile(),
                None => return,
            }
        });
    }

    pub fn fleet(&self) -> Option<Fleet> {
        self.inner.lock().ok()?.running.as_ref().map(|r| r.fleet.clone())
    }

    pub fn status(&self) -> Status {
        let Ok(i) = self.inner.lock() else {
            return Status {
                enabled: false,
                active: false,
                listening: vec![],
                pending_networks: vec![],
                approved_networks: vec![],
                name: self.name.clone(),
                error: Some("internal error".into()),
            };
        };
        let mut listening: Vec<String> = i.listeners.keys().map(|a| a.to_string()).collect();
        listening.sort();
        Status {
            enabled: i.wanted,
            active: !i.listeners.is_empty(),
            listening,
            pending_networks: i.pending.clone(),
            approved_networks: i.approved.clone(),
            name: self.name.clone(),
            error: i.error.clone(),
        }
    }

    /// Turn the fleet on/off. With `approve_here`, the home networks this
    /// machine is on right now are added to the approved list (the user just
    /// agreed to share on them). Returns the new status; the caller saves
    /// `enabled` and `approved_networks`.
    pub fn set_enabled(&self, on: bool, approve_here: bool) -> Status {
        if let Ok(mut i) = self.inner.lock() {
            i.wanted = on;
            if on && approve_here {
                for a in home_addrs() {
                    if !i.approved.contains(&a.network) {
                        i.approved.push(a.network);
                    }
                }
            }
        }
        self.reconcile();
        self.status()
    }

    /// Make listeners and the mDNS record match: wanted × approved networks.
    pub fn reconcile(&self) {
        let Ok(mut i) = self.inner.lock() else { return };
        let here = if i.wanted { home_addrs() } else { Vec::new() };
        let (ok, pending): (Vec<HomeAddr>, Vec<HomeAddr>) =
            here.into_iter().partition(|a| i.approved.contains(&a.network));
        let mut pending: Vec<String> = pending.into_iter().map(|a| a.network).collect();
        pending.sort();
        pending.dedup();
        i.pending = pending;

        let want: Vec<SocketAddr> = ok.iter().map(|a| SocketAddr::new(IpAddr::V4(a.ip), self.port)).collect();

        // Close listeners that are no longer wanted.
        let gone: Vec<SocketAddr> = i.listeners.keys().filter(|a| !want.contains(a)).copied().collect();
        for addr in gone {
            if let Some(tx) = i.listeners.remove(&addr) {
                let _ = tx.send(true);
            }
        }
        // Open new ones.
        let mut errors = Vec::new();
        if let Some(router) = self.router.get() {
            for addr in want.iter().filter(|a| !i.listeners.contains_key(a)).copied().collect::<Vec<_>>() {
                match self.listen(addr, router.clone()) {
                    Ok(tx) => {
                        i.listeners.insert(addr, tx);
                    }
                    Err(e) => errors.push(format!("{addr}: {e}")),
                }
            }
        }

        // mDNS on exactly the addresses we listen on; restart when they change.
        let mut addrs: Vec<Ipv4Addr> = i
            .listeners
            .keys()
            .filter_map(|a| match a.ip() {
                IpAddr::V4(v4) => Some(v4),
                IpAddr::V6(_) => None,
            })
            .collect();
        addrs.sort();
        if addrs != i.running_addrs {
            i.running = None; // drop = withdraw the old record
            i.running_addrs = addrs.clone();
            if !addrs.is_empty() {
                match fleet::start(self.port, self.name.clone(), &self.service_id, &addrs) {
                    Ok(r) => i.running = Some(r),
                    Err(e) => errors.push(format!("discovery: {e}")),
                }
            }
        }

        self.guard.set_lan(!i.listeners.is_empty());
        i.error = (!errors.is_empty()).then(|| errors.join("; "));
    }

    fn listen(&self, addr: SocketAddr, router: Router) -> anyhow::Result<watch::Sender<bool>> {
        let std_listener = std::net::TcpListener::bind(addr)?;
        std_listener.set_nonblocking(true)?;
        let (tx, mut rx) = watch::channel(false);
        self.handle.spawn(async move {
            let Ok(listener) = tokio::net::TcpListener::from_std(std_listener) else { return };
            let app = router.into_make_service_with_connect_info::<SocketAddr>();
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = rx.changed().await;
                })
                .await;
        });
        Ok(tx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vpn_and_virtual_adapters_are_never_used() {
        for n in [
            "utun3",
            "tun0",
            "tap0",
            "ppp0",
            "wg0",
            "ipsec0",
            "Tailscale",
            "WireGuard Tunnel",
            "NordLynx",
            "Cisco AnyConnect Secure Mobility Client Virtual Miniport Adapter",
            "PANGP Virtual Ethernet Adapter",
            "vEthernet (WSL)",
            "VirtualBox Host-Only Network",
            "VMware Network Adapter VMnet8",
            "docker0",
            "zt7nnig26",
        ] {
            assert!(is_virtual_or_tunnel(n), "{n} should be excluded");
        }
        for n in ["en0", "Wi-Fi", "Ethernet", "eth0", "wlan0", "enp3s0", "wlp2s0"] {
            assert!(!is_virtual_or_tunnel(n), "{n} should be allowed");
        }
    }

    /// `cargo test -p hashheater-server show_interfaces -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn show_interfaces() {
        for i in if_addrs::get_if_addrs().unwrap() {
            println!("{:<50} {:<18} excluded={}", i.name, i.ip().to_string(), is_virtual_or_tunnel(&i.name));
        }
        println!("home: {:?}", home_addrs());
    }

    #[test]
    fn only_private_addresses() {
        assert!(is_private(&"192.168.1.20".parse().unwrap()));
        assert!(is_private(&"10.0.0.5".parse().unwrap()));
        assert!(is_private(&"192.168.50.7".parse().unwrap()));
        assert!(!is_private(&"100.101.102.103".parse().unwrap())); // CGNAT (Tailscale etc.)
        assert!(!is_private(&"169.254.1.1".parse().unwrap()));
        assert!(!is_private(&"8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn network_names() {
        assert_eq!(network_of("192.168.1.20".parse().unwrap(), "255.255.255.0".parse().unwrap()), "192.168.1.0/24");
        assert_eq!(network_of("192.168.50.7".parse().unwrap(), "255.255.255.240".parse().unwrap()), "192.168.50.0/28");
    }
}
