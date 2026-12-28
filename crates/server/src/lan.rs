//! Turning the fleet on and off while running.
//!
//! The main listener is always `127.0.0.1` only. With the fleet on, HashHeater
//! also listens on this machine's *home network* addresses (same port) and
//! advertises itself over mDNS on exactly those interfaces.
//!
//! Privacy rules:
//! - Only private (RFC 1918) IPv4 addresses on **physical** adapters, as the
//!   OS reports them (macOS hardware ports, Linux `/sys/class/net/*/device`,
//!   Windows `Get-NetAdapter -Physical`). VPNs (even ones that look like
//!   Ethernet, e.g. macOS `feth`), tunnels and VM adapters are never used.
//!   If the physical adapters can't be determined, nothing is shared.
//! - The user sees the adapters and networks before agreeing and can untick
//!   any of them.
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
        "utun", "tun", "tap", "ppp", "wg", "ipsec", "gif", "stf", "awdl", "llw", "veth", "virbr", "docker", "br-",
        "zt", "feth", "bridge", "anpi", "ap1",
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

/// Names of the physical network adapters, from the OS. `None` if unknown —
/// then nothing is shared (fail closed). Cached briefly; asking the OS can
/// mean running a small system tool.
pub fn physical_interfaces() -> Option<Vec<String>> {
    use std::time::Instant;
    static CACHE: Mutex<Option<(Instant, Option<Vec<String>>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().ok()?;
    if let Some((at, v)) = cache.as_ref() {
        if at.elapsed() < Duration::from_secs(30) {
            return v.clone();
        }
    }
    let v = detect_physical();
    *cache = Some((Instant::now(), v.clone()));
    v
}

#[cfg(target_os = "macos")]
fn detect_physical() -> Option<Vec<String>> {
    let out = std::process::Command::new("/usr/sbin/networksetup").arg("-listallhardwareports").output().ok()?;
    out.status.success().then(|| parse_hardware_ports(&String::from_utf8_lossy(&out.stdout)))
}

/// Devices of Wi-Fi / Ethernet hardware ports from `networksetup
/// -listallhardwareports` ("Hardware Port: Wi-Fi\nDevice: en0\n…"). Only real
/// hardware is listed there; VPN interfaces like `feth`/`utun` are not.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_hardware_ports(text: &str) -> Vec<String> {
    let mut devices = Vec::new();
    let mut port = String::new();
    for line in text.lines() {
        if let Some(p) = line.strip_prefix("Hardware Port: ") {
            port = p.trim().to_ascii_lowercase();
        } else if let Some(d) = line.strip_prefix("Device: ") {
            let wanted = (port.contains("wi-fi")
                || port.contains("airport")
                || port.contains("ethernet")
                || port.contains("lan"))
                && !port.contains("bridge");
            if wanted {
                devices.push(d.trim().to_string());
            }
        }
    }
    devices
}

#[cfg(target_os = "linux")]
fn detect_physical() -> Option<Vec<String>> {
    // Physical NICs have a `device` link to their hardware; tun, wg, veth,
    // bridges and docker interfaces don't.
    let dir = std::fs::read_dir("/sys/class/net").ok()?;
    Some(
        dir.flatten()
            .filter(|e| e.path().join("device").exists())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect(),
    )
}

#[cfg(windows)]
fn detect_physical() -> Option<Vec<String>> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; \
                  Get-NetAdapter -Physical | Select-Object -ExpandProperty Name";
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn detect_physical() -> Option<Vec<String>> {
    None
}

/// This machine's home-network addresses right now: private IPv4 on
/// physical adapters only.
pub fn home_addrs() -> Vec<HomeAddr> {
    let Some(physical) = physical_interfaces() else { return Vec::new() };
    let Ok(ifs) = if_addrs::get_if_addrs() else { return Vec::new() };
    let mut out: Vec<HomeAddr> = ifs
        .into_iter()
        .filter(|i| !i.is_loopback() && !is_virtual_or_tunnel(&i.name) && physical.contains(&i.name))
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
    /// Home-network adapters found right now (shown before the user agrees).
    pub candidates: Vec<Candidate>,
    pub name: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub interface: String,
    pub ip: String,
    pub network: String,
    pub approved: bool,
}

/// Which networks to approve when turning the fleet on.
#[derive(Debug, Clone)]
pub enum Approve {
    /// Don't change the approved list.
    Nothing,
    /// Every home network this machine is on (e.g. `--lan`).
    AllHere,
    /// Exactly these (the ones the user left ticked).
    Only(Vec<String>),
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
                candidates: vec![],
                name: self.name.clone(),
                error: Some("internal error".into()),
            };
        };
        let mut listening: Vec<String> = i.listeners.keys().map(|a| a.to_string()).collect();
        listening.sort();
        let candidates = home_addrs()
            .into_iter()
            .map(|a| Candidate {
                approved: i.approved.contains(&a.network),
                interface: a.interface,
                ip: a.ip.to_string(),
                network: a.network,
            })
            .collect();
        Status {
            enabled: i.wanted,
            active: !i.listeners.is_empty(),
            listening,
            pending_networks: i.pending.clone(),
            approved_networks: i.approved.clone(),
            candidates,
            name: self.name.clone(),
            error: i.error.clone(),
        }
    }

    /// Turn the fleet on/off and optionally approve networks (only ones that
    /// are actually available here). Returns the new status; the caller saves
    /// `enabled` and `approved_networks`.
    pub fn set_enabled(&self, on: bool, approve: Approve) -> Status {
        let here: Vec<String> = home_addrs().into_iter().map(|a| a.network).collect();
        if let Ok(mut i) = self.inner.lock() {
            i.wanted = on;
            if on {
                let add: Vec<String> = match &approve {
                    Approve::Nothing => vec![],
                    Approve::AllHere => here.clone(),
                    Approve::Only(list) => list.iter().filter(|n| here.contains(n)).cloned().collect(),
                };
                if let Approve::Only(_) = approve {
                    // Networks here that the user unticked lose their approval.
                    i.approved.retain(|n| !here.contains(n));
                }
                for n in add {
                    if !i.approved.contains(&n) {
                        i.approved.push(n);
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
            "feth20",
            "bridge0",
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
    fn macos_hardware_ports() {
        let text = "\nHardware Port: Ethernet Adapter (en4)\nDevice: en4\nEthernet Address: 00:00:00:00:00:01\n\n\
Hardware Port: Wi-Fi\nDevice: en0\nEthernet Address: 00:00:00:00:00:02\n\n\
Hardware Port: Thunderbolt Bridge\nDevice: bridge0\nEthernet Address: N/A\n\n\
Hardware Port: Thunderbolt 1\nDevice: en1\nEthernet Address: 00:00:00:00:00:03\n\n\
Hardware Port: USB 10/100/1000 LAN\nDevice: en7\nEthernet Address: 00:00:00:00:00:04\n\nVLAN Configurations\n===================\n";
        assert_eq!(parse_hardware_ports(text), vec!["en4", "en0", "en7"]);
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
