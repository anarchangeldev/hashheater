//! Fleet: find other HashHeaters on the local network (mDNS) and show
//! them together. Off by default; turned on with `--lan` or from the
//! dashboard (see [`crate::lan`]).
//!
//! Each member advertises `_hashheater._tcp.local.` and browses for the
//! others. A poller reads every member's public `/api/snapshot` (read-only,
//! no token) every few seconds.

use mdns_sd::{IfKind, ServiceDaemon, ServiceEvent, ServiceInfo};
use serde::Serialize;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SERVICE: &str = "_hashheater._tcp.local.";
const POLL_EVERY: Duration = Duration::from_secs(2);
/// How long one question may take: a weak Wi-Fi needs a second or two.
const POLL_TIMEOUT: Duration = Duration::from_secs(4);
/// A machine counts as online this long after its last answer, so that a
/// lost answer or two doesn't make it look gone.
const ONLINE_FOR: Duration = Duration::from_secs(15);
/// Members not seen for this long are dropped.
const FORGET_AFTER: Duration = Duration::from_secs(120);
/// More announcements than this are not a home: the rest are ignored, so
/// nobody on the network can fill the memory or crowd out the real machines.
const MAX_PEERS: usize = 32;
/// A machine may be asked at each of its addresses, so not at many.
const MAX_ADDRS: usize = 8;

#[derive(Debug, Clone, Serialize)]
pub struct Member {
    /// mDNS instance name — the machine's host name.
    pub name: String,
    pub address: String,
    pub port: u16,
    pub version: Option<String>,
    pub online: bool,
    /// Unix seconds of the last good snapshot.
    pub last_seen: Option<f64>,
    pub error: Option<String>,
    /// The member's last snapshot, as JSON (members may run other versions).
    pub snapshot: Option<serde_json::Value>,
    /// Its stable random id, when its version announces one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

#[derive(Default)]
struct Peer {
    addrs: Vec<IpAddr>,
    port: u16,
    version: Option<String>,
    last_good: Option<Instant>,
    last_seen_unix: Option<f64>,
    error: Option<String>,
    snapshot: Option<serde_json::Value>,
    discovered: Option<Instant>,
    /// The machine's stable id (from its mDNS record).
    id: Option<String>,
    /// Another port and id announced under its name while it was answering.
    moved: Option<(u16, Option<String>)>,
}

impl Peer {
    fn online(&self) -> bool {
        self.last_good.is_some_and(|t| t.elapsed() < ONLINE_FOR)
    }

    /// What an announcement under its name says. Anybody can announce any
    /// name, so a machine that answers stays where it is until it doesn't.
    fn announced(&mut self, addrs: impl Iterator<Item = IpAddr>, port: u16, version: Option<&str>, id: Option<&str>) {
        // Address records can arrive in several events; keep them all.
        merge_addrs(&mut self.addrs, addrs);
        self.discovered = Some(Instant::now());
        let id =
            id.filter(|i| i.len() <= 64 && i.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).map(str::to_owned);
        if self.online() {
            self.moved = Some((port, id));
            return;
        }

        (self.port, self.id) = (port, id);
        self.version = version.map(str::to_owned);
    }

    /// No answer in a whole round.
    fn gave_up(&mut self) {
        self.error = Some("not answering".into());
        if self.online() {
            return;
        }
        if let Some((port, id)) = self.moved.take() {
            (self.port, self.id) = (port, id);
        }
    }

    /// It sent `snap` from `ip`.
    fn answered(&mut self, ip: IpAddr, snap: serde_json::Value) {
        // The live snapshot knows the version better than an
        // announcement that may be from before an update.
        if let Some(v) = snap.get("version").and_then(|v| v.as_str()) {
            self.version = Some(v.to_owned());
        }
        // Asked there first from now on: an address it had before may still be listed.
        self.addrs.retain(|known| *known != ip);
        self.addrs.insert(0, ip);
        self.snapshot = Some(snap);
        self.last_good = Some(Instant::now());
        self.last_seen_unix = Some(unix_now());
        self.error = None;
    }
}

/// Shared view of the other members (this machine is added by the API).
#[derive(Clone, Default)]
pub struct Fleet {
    peers: Arc<RwLock<HashMap<String, Peer>>>,
}

impl Member {
    /// Where to reach it, `address:port` (fleet machines have IPv4 addresses only).
    pub fn host_port(&self) -> String {
        format!("{}:{}", self.address, self.port)
    }
}

impl Fleet {
    pub fn members(&self) -> Vec<Member> {
        let Ok(peers) = self.peers.read() else { return Vec::new() };
        let mut out: Vec<Member> = peers
            .iter()
            .map(|(name, p)| Member {
                name: name.clone(),
                address: p.addrs.first().map(|a| a.to_string()).unwrap_or_default(),
                port: p.port,
                version: p.version.clone(),
                online: p.online(),
                last_seen: p.last_seen_unix,
                error: p.error.clone(),
                snapshot: p.snapshot.clone(),
                id: p.id.clone(),
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Is any other machine answering right now?
    pub fn has_online_peer(&self) -> bool {
        self.members().iter().any(|m| m.online)
    }

    /// Read another machine's room description (`GET /api/room` there).
    /// Pull only: nothing is ever written to the other machine.
    pub fn fetch_room(&self, name: &str) -> anyhow::Result<hashheater_core::config::RoomDescription> {
        let (ip, port) = {
            let peers = self.peers.read().map_err(|_| anyhow::anyhow!("fleet unavailable"))?;
            let p = peers.get(name).ok_or_else(|| anyhow::anyhow!("no machine called {name} in the fleet"))?;
            (*p.addrs.first().ok_or_else(|| anyhow::anyhow!("{name} has no address yet"))?, p.port)
        };
        let host = std::net::SocketAddr::new(ip, port);
        let agent = lan_agent(Duration::from_secs(4));
        let body = agent
            .get(format!("http://{host}/api/room"))
            .call()?
            .body_mut()
            .with_config()
            .limit(1024 * 1024)
            .read_to_string()?;
        let room: hashheater_core::config::RoomDescription = serde_json::from_str(&body)?;
        room.validate().map_err(|e| anyhow::anyhow!("{name}'s room isn't valid here: {e}"))?;
        Ok(room)
    }

    /// Drop a member from the list now (it comes back if it announces itself again).
    pub fn forget(&self, name: &str) -> bool {
        self.peers.write().map(|mut m| m.remove(name).is_some()).unwrap_or(false)
    }
}

/// A running fleet membership. Dropping or calling [`Running::stop`]
/// withdraws the mDNS record and ends the background threads.
pub struct Running {
    pub fleet: Fleet,
    daemon: ServiceDaemon,
    fullname: String,
    stop: Arc<AtomicBool>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Ok(rx) = self.daemon.unregister(&self.fullname) {
            // Wait briefly so the "goodbye" packet goes out before shutdown.
            let _ = rx.recv_timeout(Duration::from_millis(500));
        }
        let _ = self.daemon.shutdown();
    }
}

/// Friendly machine name, e.g. "Office-PC". Never an IP address: on macOS
/// `gethostname` can return the current IP when no HostName is set, so the
/// Mac's own names (ComputerName, LocalHostName) are asked first.
pub fn host_name() -> String {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        os_names()
            .into_iter()
            .chain([gethostname::gethostname().to_string_lossy().into_owned()])
            .map(|n| clean_name(&n))
            .find(|n| !n.is_empty() && !looks_like_address(n))
            .unwrap_or_else(|| "HashHeater".to_string())
    })
    .clone()
}

#[cfg(target_os = "macos")]
fn os_names() -> Vec<String> {
    ["ComputerName", "LocalHostName"]
        .iter()
        .filter_map(|key| {
            let out = std::process::Command::new("/usr/sbin/scutil").args(["--get", key]).output().ok()?;
            out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        })
        .collect()
}

#[cfg(not(target_os = "macos"))]
fn os_names() -> Vec<String> {
    Vec::new()
}

/// As it can be announced: mDNS breaks on a name over 63 bytes (accented
/// letters take two) and on two dots in a row.
fn clean_name(raw: &str) -> String {
    let t = raw.trim().trim_end_matches('.');
    let name = t.strip_suffix(".local").unwrap_or(t);
    let name = name.split('.').filter(|part| !part.is_empty()).collect::<Vec<_>>().join(".");

    name[..name.floor_char_boundary(63)].trim().trim_end_matches('.').to_string()
}

/// "10.0.1.5", "10-0-1-5", "fe80::1", "192.168.1.20.in-addr…" — not a name.
fn looks_like_address(name: &str) -> bool {
    name.parse::<IpAddr>().is_ok()
        || name.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | ':'))
        || name.contains("in-addr")
}

/// An address a fleet machine can have: private IPv4, the only kind this
/// app listens on (see `lan`). Anything else in an announcement is somebody
/// pointing this machine's requests somewhere they shouldn't go.
pub(crate) fn usable(ip: &IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v4) if v4.is_private())
}

/// This machine's own announcement coming back: its name with its id (or
/// with none). Another machine that happens to have the same name is not.
fn is_own(instance: &str, id: Option<&str>, me: &str, own_id: &str) -> bool {
    instance == me && id.is_none_or(|id| id == own_id)
}

/// Whether one more machine fits. A full list gives up the oldest entry
/// that never answered, so the ones that did are never crowded out.
fn make_room(peers: &mut HashMap<String, Peer>) -> bool {
    if peers.len() < MAX_PEERS {
        return true;
    }
    let silent = peers.iter().filter(|(_, p)| p.last_good.is_none()).min_by_key(|(_, p)| p.discovered);
    let Some(oldest) = silent.map(|(name, _)| name.clone()) else { return false };
    peers.remove(&oldest);

    true
}

/// Add new addresses to the known ones. The first is where the machine
/// answers; of the others, the newest are kept.
fn merge_addrs(known: &mut Vec<IpAddr>, new: impl IntoIterator<Item = IpAddr>) {
    for ip in new.into_iter().filter(usable) {
        if !known.contains(&ip) {
            if known.len() == MAX_ADDRS {
                known.remove(1);
            }
            known.push(ip);
        }
    }
}

fn unix_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Advertise this machine and start discovering and polling the others.
///
/// `service_id` is a stable random id for this install. The mDNS *host* name
/// is `hashheater-<id>.local.` — never the computer's own `<name>.local.`,
/// which belongs to the OS (claiming it made macOS rename the computer).
/// mDNS runs only on `addrs` (the home-network addresses we listen on), never
/// on VPN or other interfaces.
pub fn start(port: u16, name: String, service_id: &str, addrs: &[Ipv4Addr]) -> anyhow::Result<Running> {
    anyhow::ensure!(!addrs.is_empty(), "no home network address");
    let fleet = Fleet::default();

    let daemon = ServiceDaemon::new()?;
    daemon.disable_interface(IfKind::All)?;
    for a in addrs {
        daemon.enable_interface(IfKind::Addr(IpAddr::V4(*a)))?;
    }
    let host = format!("hashheater-{service_id}.local.");
    // The id is random per install, never derived from the machine.
    let props = [("version", hashheater_core::VERSION), ("id", service_id)];
    let ips: Vec<IpAddr> = addrs.iter().map(|a| IpAddr::V4(*a)).collect();
    let info = ServiceInfo::new(SERVICE, &name, &host, &ips[..], port, &props[..])?;
    let fullname = info.get_fullname().to_string();
    daemon.register(info)?;
    let stop = Arc::new(AtomicBool::new(false));

    let events = daemon.browse(SERVICE)?;
    let peers = fleet.peers.clone();
    let (me, own_id) = (name.clone(), service_id.to_string());
    // Ends when the daemon shuts down (the channel closes).
    std::thread::Builder::new().name("hashheater-fleet-mdns".into()).spawn(move || {
        while let Ok(ev) = events.recv() {
            if let ServiceEvent::ServiceResolved(info) = ev {
                let instance = info.get_fullname().trim_end_matches(SERVICE).trim_end_matches('.').to_string();
                if is_own(&instance, info.get_property_val_str("id"), &me, &own_id) {
                    continue;
                }
                if let Ok(mut map) = peers.write() {
                    if !map.contains_key(&instance) && !make_room(&mut map) {
                        continue;
                    }
                    map.entry(instance).or_default().announced(
                        info.get_addresses().iter().copied(),
                        info.get_port(),
                        info.get_property_val_str("version"),
                        info.get_property_val_str("id"),
                    );
                }
            }
        }
    })?;

    let peers = fleet.peers.clone();
    let stop_poll = stop.clone();
    std::thread::Builder::new().name("hashheater-fleet-poll".into()).spawn(move || poll_loop(peers, stop_poll))?;
    Ok(Running { fleet, daemon, fullname, stop })
}

/// For talking to other machines on the network. No redirects: a member must
/// not choose where this machine sends requests.
fn lan_agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(timeout)).max_redirects(0).build().into()
}

fn poll_agent() -> ureq::Agent {
    lan_agent(POLL_TIMEOUT)
}

fn poll_loop(peers: Arc<RwLock<HashMap<String, Peer>>>, stop: Arc<AtomicBool>) {
    let agent = poll_agent();
    loop {
        std::thread::sleep(POLL_EVERY);
        if stop.load(Ordering::Relaxed) {
            return;
        }
        ask_all(&peers, &agent);
        // Forget machines that are long gone.
        if let Ok(mut map) = peers.write() {
            map.retain(|_, p| {
                let seen = p.last_good.or(p.discovered);
                seen.is_some_and(|t| t.elapsed() < FORGET_AFTER)
            });
        }
    }
}

/// One round: ask every machine for its snapshot, all at once. Each answer
/// counts when it comes: a machine that doesn't answer must not make the
/// others look gone.
fn ask_all(peers: &RwLock<HashMap<String, Peer>>, agent: &ureq::Agent) {
    let targets: Vec<(String, Vec<IpAddr>, u16)> = match peers.read() {
        Ok(map) => map.iter().map(|(n, p)| (n.clone(), p.addrs.clone(), p.port)).collect(),
        Err(_) => return,
    };
    std::thread::scope(|s| {
        for (name, addrs, port) in &targets {
            s.spawn(move || {
                let answer = ask(agent, addrs, *port);
                let Ok(mut map) = peers.write() else { return };
                let Some(p) = map.get_mut(name) else { return };
                match answer {
                    Some((ip, snap)) => p.answered(ip, snap),
                    None => p.gave_up(),
                }
            });
        }
    });
}

/// Ask one machine: where it answered last, then everywhere else at once, so
/// that many addresses take no longer than two.
fn ask(agent: &ureq::Agent, addrs: &[IpAddr], port: u16) -> Option<(IpAddr, serde_json::Value)> {
    let at = |ip: IpAddr| Some((ip, fetch(agent, ip, port).ok()?));
    let (first, others) = addrs.split_first()?;

    at(*first).or_else(|| {
        std::thread::scope(|s| {
            let asked: Vec<_> = others.iter().map(|ip| s.spawn(move || at(*ip))).collect();

            asked.into_iter().filter_map(|a| a.join().ok().flatten()).next()
        })
    })
}

fn fetch(agent: &ureq::Agent, ip: IpAddr, port: u16) -> anyhow::Result<serde_json::Value> {
    let host = std::net::SocketAddr::new(ip, port);
    let body = agent
        .get(format!("http://{host}/api/snapshot"))
        .call()?
        .body_mut()
        .with_config()
        .limit(1024 * 1024)
        .read_to_string()?;
    Ok(serde_json::from_str(&body)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_always_fits_into_an_announcement() {
        let long = clean_name(&"Počítač v ložnici ".repeat(6));

        assert!(long.starts_with("Počítač v ložnici Počítač") && long.len() <= 63, "{long}: {} bytes", long.len());
        assert_eq!(clean_name("Mac 2.0.local"), "Mac 2.0");
        assert_eq!(clean_name(&format!("{}.b", "a".repeat(62))), "a".repeat(62), "cut at a dot");
        assert_eq!(clean_name("Eva... notebook"), "Eva. notebook", "an empty part would end the name");
    }

    #[test]
    fn a_machine_is_reached_where_it_answers() {
        let ip = |last| IpAddr::V4(Ipv4Addr::new(192, 168, 1, last));
        let fleet = Fleet::default();
        let mut laptop = Peer { addrs: vec![ip(10), ip(20)], port: 7878, ..Default::default() };

        laptop.answered(ip(20), serde_json::json!({ "version": "9.9.9" }));
        fleet.peers.write().unwrap().insert("Laptop".into(), laptop);

        let laptop = fleet.members().remove(0);
        assert_eq!(laptop.host_port(), "192.168.1.20:7878", "not the address it had before");
        assert!(laptop.online && laptop.version.as_deref() == Some("9.9.9"));
    }

    #[test]
    fn a_machine_has_only_a_few_addresses() {
        let ip = |last| IpAddr::V4(Ipv4Addr::new(192, 168, 1, last));
        let mut known = vec![ip(1)];

        merge_addrs(&mut known, (2..100).map(ip));

        assert_eq!(known.len(), MAX_ADDRS);
        assert_eq!((known[0], known[MAX_ADDRS - 1]), (ip(1), ip(99)), "where it answers, and the newest");
    }

    #[test]
    fn names_are_never_addresses() {
        for bad in ["10.0.3.17", "10-0-3-17", "fe80::1", "192.168.1.20", "1.0.168.192.in-addr.arpa"] {
            assert!(looks_like_address(bad), "{bad}");
        }
        for good in ["Office-PC", "MacBook-Pro", "Gaming-PC", "pc-2"] {
            assert!(!looks_like_address(good), "{good}");
        }
        assert_eq!(clean_name("MacBook-Pro.local."), "MacBook-Pro");
    }

    #[test]
    fn a_full_list_makes_room_only_by_dropping_who_never_answered() {
        let now = Instant::now();
        let peer = |answered: bool, age_s: u64| Peer {
            last_good: answered.then_some(now),
            discovered: now.checked_sub(Duration::from_secs(age_s)),
            ..Default::default()
        };
        let mut silent: HashMap<String, Peer> =
            (0..MAX_PEERS).map(|i| (format!("s{i}"), peer(false, i as u64))).collect();
        let mut answering: HashMap<String, Peer> = (0..MAX_PEERS).map(|i| (format!("a{i}"), peer(true, 60))).collect();

        assert!(make_room(&mut silent));
        assert!(!make_room(&mut answering));

        assert_eq!(silent.len(), MAX_PEERS - 1);
        assert!(!silent.contains_key(&format!("s{}", MAX_PEERS - 1)), "the oldest silent one went");
        assert_eq!(answering.len(), MAX_PEERS);
    }

    #[test]
    fn another_machine_with_the_same_name_is_not_this_one() {
        assert!(is_own("desk", Some("11111111"), "desk", "11111111"));
        assert!(is_own("desk", None, "desk", "11111111"));
        assert!(!is_own("desk", Some("22222222"), "desk", "11111111"));
        assert!(!is_own("laptop", Some("11111111"), "desk", "11111111"));
    }

    #[test]
    fn only_home_network_addresses_are_kept() {
        let mut known = vec!["fe80::1".parse().unwrap()];
        known.retain(usable);
        merge_addrs(&mut known, ["fe80::abcd".parse().unwrap(), "2001:db8::5".parse().unwrap()]);
        merge_addrs(&mut known, ["127.0.0.1".parse().unwrap(), "192.168.1.20".parse().unwrap()]);
        merge_addrs(&mut known, ["192.168.1.20".parse().unwrap(), "10.0.0.7".parse().unwrap()]);
        // An announcement can't point this machine at the internet.
        merge_addrs(&mut known, ["203.0.113.9".parse().unwrap(), "100.101.102.103".parse().unwrap()]);
        let expected: Vec<IpAddr> = vec!["192.168.1.20".parse().unwrap(), "10.0.0.7".parse().unwrap()];
        assert_eq!(known, expected);
    }

    /// Answers every request on a loopback port with `response`.
    fn answer_with(response: String) -> u16 {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                let _ = s.read(&mut [0u8; 2048]);
                let _ = s.write_all(response.as_bytes());
            }
        });
        port
    }

    fn json(body: &str) -> String {
        let length = body.len();
        format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}")
    }

    #[test]
    fn one_silent_machine_holds_nobody_up() {
        let here = IpAddr::V4(Ipv4Addr::LOCALHOST);
        // Takes the question and never answers, at as many addresses as fit.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let silent_port = silent.local_addr().unwrap().port();
        let fleet = Fleet::default();
        fleet.peers.write().unwrap().extend([
            ("silent".into(), Peer { addrs: vec![here; MAX_ADDRS], port: silent_port, ..Default::default() }),
            ("well".into(), Peer { addrs: vec![here], port: answer_with(json("{}")), ..Default::default() }),
        ]);
        let wait = Duration::from_millis(500);
        let peers = fleet.peers.clone();
        let began = Instant::now();

        let round = std::thread::spawn(move || ask_all(&peers, &lan_agent(wait)));
        while !fleet.has_online_peer() {
            assert!(began.elapsed() < wait * 20, "never came online");
            std::thread::sleep(Duration::from_millis(5));
        }
        let (online_after, waiting) = (began.elapsed(), !round.is_finished());
        round.join().unwrap();

        assert!(waiting, "online only when the silent one was given up, after {online_after:?}");
        assert!(began.elapsed() < wait * 4, "the round took {:?}", began.elapsed());
        let silent = &fleet.peers.read().unwrap()["silent"];
        assert_eq!((silent.last_good, silent.error.as_deref()), (None, Some("not answering")));
    }

    #[test]
    fn an_announcement_does_not_move_a_machine_that_answers() {
        let ip = |last| IpAddr::V4(Ipv4Addr::new(192, 168, 1, last));
        let mut desk = Peer::default();
        desk.announced([ip(10)].into_iter(), 7878, Some("1.0.0"), Some("desk"));
        desk.answered(ip(10), serde_json::json!({}));
        let is = |p: &Peer| (p.addrs[0], p.port, p.id.clone());

        desk.announced([ip(66)].into_iter(), 6666, Some("6.6.6"), Some("other"));
        assert_eq!(is(&desk), (ip(10), 7878, Some("desk".into())));
        assert_eq!(desk.version.as_deref(), Some("1.0.0"));

        // It stopped answering: it may really have started again elsewhere.
        desk.last_good = Instant::now().checked_sub(ONLINE_FOR);
        desk.gave_up();
        assert_eq!((desk.port, desk.id.as_deref()), (6666, Some("other")));
        assert!(desk.addrs.contains(&ip(66)) && desk.addrs.contains(&ip(10)));
    }

    #[test]
    fn a_member_cannot_send_the_poller_somewhere_else() {
        // "Somewhere else" could be this machine's own API, which tells
        // localhost more than it tells the network.
        let secret = r#"{"people":3}"#;
        let own = answer_with(format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{secret}",
            secret.len()
        ));
        let here: IpAddr = "127.0.0.1".parse().unwrap();
        assert_eq!(fetch(&poll_agent(), here, own).unwrap()["people"], 3, "the setup works");
        let member = answer_with(format!(
            "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:{own}/api/config\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
        ));
        let got = fetch(&poll_agent(), here, member);
        assert!(got.is_err(), "followed the redirect: {got:?}");
    }
}
