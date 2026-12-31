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
use axum::{Extension, Router};
use serde::Serialize;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::watch;

/// The LAN listener a request came through. Closing it ends the requests, but
/// not the WebSockets opened through it: those have to watch it.
#[derive(Clone)]
pub(crate) struct Door(watch::Receiver<bool>);

impl Door {
    pub(crate) async fn closed(mut self) {
        let _ = self.0.wait_for(|closed| *closed).await;
    }
}

const RECHECK_EVERY: Duration = Duration::from_secs(10);

/// One usable home-network address and the network it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeAddr {
    pub ip: Ipv4Addr,
    /// Identifies the network for consent: subnet + the router's MAC, e.g.
    /// "192.168.1.0/24 via 3c:84:6a:00:00:01". Subnets alone repeat
    /// everywhere (every iPhone hotspot is 172.20.10.0/28).
    pub network: String,
    pub subnet: String,
    /// MAC address of the default gateway on this interface, if any.
    pub router: Option<String>,
    pub interface: String,
}

fn network_key(subnet: &str, router: Option<&str>) -> String {
    match router {
        Some(mac) => format!("{subnet} via {mac}"),
        None => format!("{subnet} (no router)"),
    }
}

/// A network we couldn't identify by its router: the subnet alone matches
/// every network like it (all iPhone hotspots), so an approval of it is only
/// good while we stay on it, and is never saved.
pub fn is_unidentified(network: &str) -> bool {
    network.ends_with("(no router)")
}

/// "AA-BB-CC-DD-EE-FF" / "aa:bb:cc:dd:ee:ff" / "a:b:c:d:e:f" → "aa:bb:cc:dd:ee:ff".
fn normalize_mac(raw: &str) -> Option<String> {
    let parts: Vec<&str> = raw.trim().split([':', '-']).collect();
    if parts.len() != 6 {
        return None;
    }
    let mut out = Vec::with_capacity(6);
    for p in parts {
        let v = u8::from_str_radix(p, 16).ok()?;
        out.push(format!("{v:02x}"));
    }
    let mac = out.join(":");
    // Incomplete ARP entries show up as all zeros or broadcast.
    (mac != "00:00:00:00:00:00" && mac != "ff:ff:ff:ff:ff:ff").then_some(mac)
}

/// What the OS said last, when, and about what. Asking can mean running a
/// system tool. By the wall clock: the other one stands still in sleep, and
/// a laptop can wake up somewhere else.
type Answer<K, T> = Mutex<Option<(SystemTime, K, T)>>;

const ANSWER_LASTS: Duration = Duration::from_secs(30);
/// Before asking again about something that disappeared.
const ASK_AGAIN_AFTER: Duration = Duration::from_millis(500);

/// The cached answer about `what`, or a new one. An answer in which
/// something `is_lost` is asked for once more: a tool that failed for a
/// moment would take this machine out of the fleet. The second answer
/// counts, whatever it is.
fn ask_os<K: PartialEq, T: Clone>(
    last: &Answer<K, T>,
    what: K,
    ask: impl Fn() -> T,
    is_lost: impl Fn(&T, &T) -> bool,
) -> Option<T> {
    let mut last = last.lock().ok()?;
    let fresh = |at: &SystemTime| at.elapsed().is_ok_and(|age| age < ANSWER_LASTS);
    if let Some((_, _, known)) = last.as_ref().filter(|(at, about, _)| *about == what && fresh(at)) {
        return Some(known.clone());
    }

    let mut now = ask();
    if last.as_ref().is_some_and(|(_, _, before)| is_lost(before, &now)) {
        std::thread::sleep(ASK_AGAIN_AFTER);
        now = ask();
    }
    *last = Some((SystemTime::now(), what, now.clone()));

    Some(now)
}

/// Interface name → MAC of its default gateway, for a machine that has the
/// addresses `here`: with others it is on another network.
fn gateway_macs(here: Vec<(String, IpAddr)>) -> HashMap<String, String> {
    static LAST: Answer<Vec<(String, IpAddr)>, HashMap<String, String>> = Mutex::new(None);
    ask_os(&LAST, here, detect_gateways, |before, now| before.keys().any(|k| !now.contains_key(k))).unwrap_or_default()
}

#[cfg(windows)]
fn detect_gateways() -> HashMap<String, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; \
        Get-NetRoute -AddressFamily IPv4 -DestinationPrefix 0.0.0.0/0 -ErrorAction SilentlyContinue | \
        Where-Object NextHop -ne '0.0.0.0' | ForEach-Object { \
          $n = Get-NetNeighbor -IPAddress $_.NextHop -InterfaceIndex $_.InterfaceIndex -ErrorAction SilentlyContinue | Select-Object -First 1; \
          if ($n) { \"$($_.InterfaceAlias)`t$($n.LinkLayerAddress)\" } }";
    let Ok(out) = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return HashMap::new();
    };
    parse_tab_pairs(&String::from_utf8_lossy(&out.stdout))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn parse_tab_pairs(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|l| {
            let (iface, mac) = l.split_once('\t')?;
            Some((iface.trim().to_string(), normalize_mac(mac)?))
        })
        .collect()
}

/// macOS hides the ARP table from `arp` started by most apps, so ask the
/// System Configuration store first: each IPv4 service lists its interface,
/// router and the router's resolved MAC. `arp` stays as a fallback.
#[cfg(target_os = "macos")]
fn detect_gateways() -> HashMap<String, String> {
    let mut out = scutil_gateways();
    for dev in physical_interfaces().unwrap_or_default() {
        if out.contains_key(&dev) {
            continue;
        }
        let Ok(r) = std::process::Command::new("/usr/sbin/ipconfig").args(["getoption", &dev, "router"]).output()
        else {
            continue;
        };
        let gw = String::from_utf8_lossy(&r.stdout).trim().to_string();
        if gw.parse::<Ipv4Addr>().is_err() {
            continue;
        }
        if let Ok(a) = std::process::Command::new("/usr/sbin/arp").args(["-n", &gw]).output() {
            if let Some(mac) = parse_arp_line(&String::from_utf8_lossy(&a.stdout)) {
                out.insert(dev, mac);
            }
        }
    }
    out
}

#[cfg(target_os = "macos")]
fn scutil_gateways() -> HashMap<String, String> {
    fn scutil(input: &str) -> Option<String> {
        use std::io::Write;
        let mut child = std::process::Command::new("/usr/sbin/scutil")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        child.stdin.take()?.write_all(input.as_bytes()).ok()?;
        let out = child.wait_with_output().ok()?;
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    }
    let Some(list) = scutil("list State:/Network/Service/.*/IPv4\n") else { return HashMap::new() };
    let keys = parse_scutil_keys(&list);
    if keys.is_empty() {
        return HashMap::new();
    }
    let script: String = keys.iter().map(|k| format!("show {k}\n")).collect();
    let Some(dump) = scutil(&script) else { return HashMap::new() };
    parse_scutil_services(&dump)
}

/// "  subKey [0] = State:/Network/Service/ABC/IPv4" → keys.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_scutil_keys(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| l.split_once(" = ").map(|(_, k)| k.trim().to_string()))
        .filter(|k| k.starts_with("State:/Network/Service/") && k.ends_with("/IPv4"))
        .collect()
}

/// Dictionaries printed by `show` → interface → router MAC, only where the
/// MAC was resolved for the router itself.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_scutil_services(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    // Only an unindented "}" ends a service: routes inside it are dictionaries too.
    for dict in text.split("\n}") {
        let get = |name: &str| {
            dict.lines().find_map(|l| {
                // Two spaces = a direct member, not one of a nested dictionary.
                let (k, v) = l.strip_prefix("  ")?.split_once(" : ")?;
                (k == name).then(|| v.trim().to_string())
            })
        };
        let (Some(iface), Some(router), Some(ip), Some(mac)) =
            (get("InterfaceName"), get("Router"), get("ARPResolvedIPAddress"), get("ARPResolvedHardwareAddress"))
        else {
            continue;
        };
        if router != ip {
            continue;
        }
        if let Some(mac) = normalize_mac(&mac) {
            out.insert(iface, mac);
        }
    }
    out
}

/// "? (192.168.1.1) at 3c:84:6a:0:0:1 on en0 ifscope [ethernet]" → MAC.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_arp_line(text: &str) -> Option<String> {
    let after = text.split(" at ").nth(1)?;
    normalize_mac(after.split_whitespace().next()?)
}

#[cfg(target_os = "linux")]
fn detect_gateways() -> HashMap<String, String> {
    let route = std::fs::read_to_string("/proc/net/route").unwrap_or_default();
    let arp = std::fs::read_to_string("/proc/net/arp").unwrap_or_default();
    parse_linux_gateways(&route, &arp)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_linux_gateways(route: &str, arp: &str) -> HashMap<String, String> {
    // /proc/net/route: Iface Destination Gateway … (hex, little-endian)
    let mut gw_by_iface = HashMap::new();
    for l in route.lines().skip(1) {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() > 2 && f[1] == "00000000" {
            if let Ok(g) = u32::from_str_radix(f[2], 16) {
                gw_by_iface.insert(f[0].to_string(), Ipv4Addr::from(g.swap_bytes()));
            }
        }
    }
    // /proc/net/arp: IP HWtype Flags HWaddress Mask Device
    let mut out = HashMap::new();
    for l in arp.lines().skip(1) {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() >= 6 {
            if let (Ok(ip), Some(mac)) = (f[0].parse::<Ipv4Addr>(), normalize_mac(f[3])) {
                if gw_by_iface.get(f[5]) == Some(&ip) {
                    out.insert(f[5].to_string(), mac);
                }
            }
        }
    }
    out
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn detect_gateways() -> HashMap<String, String> {
    HashMap::new()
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
/// then nothing is shared (fail closed).
pub fn physical_interfaces() -> Option<Vec<String>> {
    static LAST: Answer<(), Option<Vec<String>>> = Mutex::new(None);
    ask_os(&LAST, (), detect_physical, |before, now| before.is_some() && now.is_none())?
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
    // IPv4 only: the IPv6 ones change by themselves.
    let addrs = ifs.iter().filter(|i| i.ip().is_ipv4()).map(|i| (i.name.clone(), i.ip()));
    let gateways = gateway_macs(addrs.collect());
    let mut out: Vec<HomeAddr> = ifs
        .into_iter()
        .filter(|i| !i.is_loopback() && !is_virtual_or_tunnel(&i.name) && physical.contains(&i.name))
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(v4) if is_private(&v4.ip) => {
                let subnet = network_of(v4.ip, v4.netmask);
                let router = gateways.get(&i.name).cloned();
                Some(HomeAddr {
                    ip: v4.ip,
                    network: network_key(&subnet, router.as_deref()),
                    subnet,
                    router,
                    interface: i.name,
                })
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
    /// Consent key: subnet + router MAC.
    pub network: String,
    pub subnet: String,
    pub router: Option<String>,
    pub approved: bool,
    /// No router identified: approval lasts only until the network changes.
    pub temporary: bool,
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
    /// Discovery self-healing: since when nobody else answers, and how long
    /// to wait before restarting mDNS (grows, so a lone machine isn't
    /// restarting it all the time).
    lonely_since: Option<Instant>,
    restart_after: Duration,
}

/// First wait before restarting a discovery that found nobody.
const REDISCOVER_FIRST: Duration = Duration::from_secs(15);
const REDISCOVER_MAX: Duration = Duration::from_secs(15 * 60);

/// Next wait after a restart: doubled, capped.
fn next_backoff(d: Duration) -> Duration {
    (d * 2).min(REDISCOVER_MAX)
}

pub struct FleetControl {
    port: u16,
    name: String,
    service_id: String,
    guard: Arc<Guard>,
    handle: tokio::runtime::Handle,
    router: Mutex<Option<Router>>,
    inner: Mutex<Inner>,
}

impl FleetControl {
    pub fn new(port: u16, name: String, service_id: String, guard: Arc<Guard>, handle: tokio::runtime::Handle) -> Self {
        Self { port, name, service_id, guard, handle, router: Mutex::default(), inner: Mutex::default() }
    }

    /// This install's stable random id.
    pub fn service_id(&self) -> &str {
        &self.service_id
    }

    /// The router LAN listeners serve (set after it is built).
    pub fn set_router(&self, router: Router) {
        if let Ok(mut r) = self.router.lock() {
            *r = Some(router);
        }
    }

    /// This instance ends: leave the network (not saved as the user's
    /// choice). Without the router, which holds this again, all of it is freed.
    pub fn close(&self) {
        self.set_enabled(false, Approve::Nothing);
        if let Ok(mut r) = self.router.lock() {
            *r = None;
        }
    }

    /// Restore the saved state at start. `approved` are the networks the user
    /// agreed to earlier.
    pub fn restore(self: &Arc<Self>, wanted: bool, approved: Vec<String>) {
        if let Ok(mut i) = self.inner.lock() {
            i.wanted = wanted;
            // Old "(no router)" approvals no longer count (they matched any
            // network with the same subnet).
            // Subnet-only keys from before 0.2.1 never match anything either.
            i.approved = approved.into_iter().filter(|n| n.contains(" via ")).collect();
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
        // Asked before the lock: it can run system tools for a moment, and
        // the dialer and the handlers wait on the same lock.
        let here = home_addrs();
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
        let candidates = here
            .into_iter()
            .map(|a| Candidate {
                approved: i.approved.contains(&a.network),
                temporary: is_unidentified(&a.network),
                interface: a.interface,
                ip: a.ip.to_string(),
                network: a.network,
                subnet: a.subnet,
                router: a.router,
            })
            .collect();
        Status {
            enabled: i.wanted,
            active: !i.listeners.is_empty(),
            listening,
            pending_networks: i.pending.clone(),
            // What gets saved: never an unidentified network.
            approved_networks: i.approved.iter().filter(|n| !is_unidentified(n)).cloned().collect(),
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
        let wanted = self.inner.lock().is_ok_and(|i| i.wanted);
        // Asked before the lock, as in `status`.
        let here = if wanted { home_addrs() } else { Vec::new() };
        let Ok(mut i) = self.inner.lock() else { return };
        if i.wanted && !wanted {
            return; // turned on just now, and whoever did that comes here next
        }
        let here = if i.wanted { here } else { Vec::new() };
        // An approval of an unidentified network lasts only while we're on it.
        let nets: Vec<String> = here.iter().map(|a| a.network.clone()).collect();
        i.approved.retain(|n| !is_unidentified(n) || nets.contains(n));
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
        let router = self.router.lock().ok().and_then(|r| r.clone());
        if let Some(router) = router {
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
        // A discovery that has seen nobody for a while gets restarted: once
        // seen on macOS, a daemon started right after a restart heard nothing.
        let mut restart = false;
        match i.running.as_ref().map(|r| r.fleet.has_online_peer()) {
            Some(true) => {
                i.lonely_since = None;
                i.restart_after = REDISCOVER_FIRST;
            }
            Some(false) => {
                let since = *i.lonely_since.get_or_insert_with(Instant::now);
                let wait = i.restart_after.max(REDISCOVER_FIRST);
                if since.elapsed() >= wait {
                    restart = true;
                    i.lonely_since = Some(Instant::now());
                    i.restart_after = next_backoff(wait);
                    tracing::info!("fleet: nobody found, restarting discovery (next try in {:?})", i.restart_after);
                }
            }
            None => i.lonely_since = None,
        }
        if addrs != i.running_addrs || restart {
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

    pub(crate) fn listen(&self, addr: SocketAddr, router: Router) -> anyhow::Result<watch::Sender<bool>> {
        let std_listener = std::net::TcpListener::bind(addr)?;
        std_listener.set_nonblocking(true)?;
        let (tx, mut rx) = watch::channel(false);
        self.handle.spawn(async move {
            let Ok(listener) = tokio::net::TcpListener::from_std(std_listener) else { return };
            let app = router.layer(Extension(Door(rx.clone()))).into_make_service_with_connect_info::<SocketAddr>();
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
    fn a_router_that_disappears_is_asked_for_twice() {
        let answers = |list: &'static [Option<u8>]| {
            let asked = std::cell::Cell::new(0);
            let long_ago = SystemTime::now() - ANSWER_LASTS;
            let got = ask_os(
                &Mutex::new(Some((long_ago, (), Some(1)))),
                (),
                || list[asked.replace(asked.get() + 1)],
                |before, now| before.is_some() && now.is_none(),
            );
            (got.unwrap(), asked.get())
        };

        assert_eq!(answers(&[None, Some(1)]), (Some(1), 2), "the tool failed for a moment");
        assert_eq!(answers(&[None, None]), (None, 2), "really gone: nothing is shared");
        assert_eq!(answers(&[Some(2)]), (Some(2), 1), "another network counts at once");
    }

    #[test]
    fn a_fresh_answer_is_not_asked_for_again() {
        let last = Mutex::new(Some((SystemTime::now(), "home", 1)));
        assert_eq!(ask_os(&last, "home", || unreachable!(), |_, _| true), Some(1));
    }

    #[test]
    fn another_address_or_a_changed_clock_is_a_reason_to_ask() {
        let home = |at| Mutex::new(Some((at, "home", 1)));
        let now = SystemTime::now();

        assert_eq!(ask_os(&home(now), "café", || 2, |_, _| false), Some(2), "it could be another router");
        assert_eq!(ask_os(&home(now + ANSWER_LASTS), "home", || 2, |_, _| false), Some(2), "the clock was set back");
    }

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
    fn same_subnet_different_router_is_a_different_network() {
        let home = network_key("172.20.10.0/28", Some("aa:bb:cc:00:00:01"));
        let other = network_key("172.20.10.0/28", Some("aa:bb:cc:00:00:02"));
        assert_ne!(home, other);
        assert_eq!(network_key("10.0.0.0/24", None), "10.0.0.0/24 (no router)");
        assert!(is_unidentified(&network_key("10.0.0.0/24", None)));
        assert!(!is_unidentified(&home));
    }

    #[test]
    fn gateway_parsing() {
        assert_eq!(normalize_mac("3C-84-6A-0A-0B-0C").as_deref(), Some("3c:84:6a:0a:0b:0c"));
        assert_eq!(normalize_mac("3c:84:6a:a:b:c").as_deref(), Some("3c:84:6a:0a:0b:0c"));
        assert_eq!(normalize_mac("00-00-00-00-00-00"), None);
        assert_eq!(normalize_mac("garbage"), None);
        let win = parse_tab_pairs("Wi-Fi\t3C-84-6A-0A-0B-0C\r\nEthernet\t00-11-22-33-44-55\r\n");
        assert_eq!(win.get("Wi-Fi").map(String::as_str), Some("3c:84:6a:0a:0b:0c"));
        assert_eq!(
            parse_arp_line("? (192.168.1.1) at 3c:84:6a:a:b:c on en0 ifscope [ethernet]").as_deref(),
            Some("3c:84:6a:0a:0b:0c")
        );
        let route = "Iface\tDestination\tGateway\tFlags\nwlp2s0\t00000000\t0101A8C0\t0003\n";
        let arp = "IP address       HW type     Flags       HW address            Mask     Device\n\
                   192.168.1.1      0x1         0x2         3c:84:6a:0a:0b:0c     *        wlp2s0\n";
        assert_eq!(parse_linux_gateways(route, arp).get("wlp2s0").map(String::as_str), Some("3c:84:6a:0a:0b:0c"));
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

    #[test]
    fn parses_scutil() {
        let list = "subKey [0] = State:/Network/Service/AAA/IPv4\n  subKey [1] = State:/Network/Service/BBB/IPv4\n  subKey [2] = State:/Network/Global/IPv4\n";
        assert_eq!(parse_scutil_keys(list).len(), 2);
        let dump = "<dictionary> {\n  ARPResolvedHardwareAddress : 3c:84:6a:0:0:1\n  ARPResolvedIPAddress : 192.168.1.1\n  AdditionalRoutes : <array> {\n    0 : <dictionary> {\n      DestinationAddress : 169.254.0.0\n      SubnetMask : 255.255.0.0\n    }\n  }\n  Addresses : <array> {\n    0 : 192.168.1.20\n  }\n  InterfaceName : en0\n  Router : 192.168.1.1\n}\n<dictionary> {\n  ARPResolvedHardwareAddress : aa:bb:cc:dd:ee:ff\n  ARPResolvedIPAddress : 10.0.0.9\n  InterfaceName : en1\n  Router : 10.0.0.1\n}\n<dictionary> {\n  InterfaceName : utun4\n}\n";
        let m = parse_scutil_services(dump);
        assert_eq!(m.get("en0").map(String::as_str), Some("3c:84:6a:00:00:01"));
        assert!(!m.contains_key("en1"), "MAC resolved for another IP than the router");
        assert_eq!(m.len(), 1);
    }

    #[test]
    fn rediscovery_backs_off() {
        let mut d = REDISCOVER_FIRST;
        let mut waits = vec![];
        for _ in 0..8 {
            waits.push(d.as_secs());
            d = next_backoff(d);
        }
        assert_eq!(&waits[..5], &[15, 30, 60, 120, 240]);
        assert!(waits.iter().all(|&w| w <= REDISCOVER_MAX.as_secs()));
        assert_eq!(*waits.last().unwrap(), REDISCOVER_MAX.as_secs());
    }
}
