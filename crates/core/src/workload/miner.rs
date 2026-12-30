//! External miners as the Mining-mode workload.
//!
//! HashHeater never downloads a miner. The user installs one from its
//! official release page and points HashHeater at the binary; HashHeater
//! starts it as a [`SupervisedChild`] (it dies with HashHeater), reads its
//! local JSON API for stats and stops it when the mode goes off, the guard
//! trips or the lease runs out.
//!
//! The wallet and pool password are private: they are only ever passed to
//! the miner's command line. They are never logged, never part of an event,
//! and [`MiningConfig::redacted`] hides them from other machines. The miner's
//! own output (which may echo the wallet) is kept in memory with the secrets
//! masked, only to explain why a miner quit.

use super::supervise::SupervisedChild;
use super::{WorkStat, Workload, WorkloadKind};
use crate::sensors::{Availability, DeviceKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::VecDeque;
use std::io::{BufRead, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Shown instead of a secret to anyone but this machine.
pub const REDACTED: &str = "(hidden)";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MinerKind {
    /// No miner set up: Mining mode stays unavailable.
    #[default]
    None,
    SrbMiner,
    OneZeroMiner,
    LolMiner,
    Xmrig,
}

/// What HashHeater knows about a supported miner.
#[derive(Debug, Clone, Copy)]
pub struct Preset {
    pub kind: MinerKind,
    pub name: &'static str,
    /// Official release page (the UI links here; HashHeater never downloads).
    pub releases: &'static str,
    /// Default local API port.
    pub api_port: u16,
    pub api_path: &'static str,
    pub heats: &'static [DeviceKind],
    /// Algorithm used when the config leaves it empty.
    pub default_algorithm: &'static str,
}

pub const PRESETS: [Preset; 4] = [
    // Pearl (pearlhash) on Blackwell; closed source, 2 % dev fee on pearlhash.
    Preset {
        kind: MinerKind::SrbMiner,
        name: "SRBMiner-MULTI",
        releases: "https://github.com/doktor83/SRBMiner-Multi/releases",
        api_port: 44_101,
        api_path: "/",
        heats: &[DeviceKind::Gpu],
        default_algorithm: "pearlhash",
    },
    // Pearl with a 1 % dev fee; closed source.
    Preset {
        kind: MinerKind::OneZeroMiner,
        name: "OneZeroMiner",
        releases: "https://github.com/OneZeroMiner/onezerominer/releases",
        api_port: 44_102,
        api_path: "/",
        heats: &[DeviceKind::Gpu],
        default_algorithm: "pearlhash",
    },
    // No Pearl; Octopus (Conflux) etc.; closed source.
    Preset {
        kind: MinerKind::LolMiner,
        name: "lolMiner",
        releases: "https://github.com/Lolliedieb/lolMiner-releases/releases",
        api_port: 44_103,
        api_path: "/",
        heats: &[DeviceKind::Gpu],
        default_algorithm: "",
    },
    // Monero on the CPU; open source (GPL).
    Preset {
        kind: MinerKind::Xmrig,
        name: "XMRig",
        releases: "https://github.com/xmrig/xmrig/releases",
        api_port: 44_104,
        api_path: "/1/summary",
        heats: &[DeviceKind::Cpu],
        default_algorithm: "rx/0",
    },
];

pub fn preset(kind: MinerKind) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.kind == kind)
}

/// Saved mining settings (`workload.mining` in the config file).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MiningConfig {
    pub miner: MinerKind,
    /// Full path to the miner's executable, installed by the user.
    pub binary: Option<PathBuf>,
    /// Miner-specific algorithm name, e.g. `KAWPOW`, `rx/0`.
    pub algorithm: String,
    /// Stratum URL, e.g. `stratum+tcp://pool.example:4444`.
    pub pool: String,
    /// Wallet address or pool account. Private.
    pub wallet: String,
    /// Worker name shown at the pool.
    pub worker: String,
    /// Pool password (often `x`). Private.
    pub password: String,
    /// Local API port; `None` = the preset's.
    pub api_port: Option<u16>,
    /// Extra arguments passed to the miner as they are.
    pub extra_args: Vec<String>,
}

impl MiningConfig {
    pub fn configured(&self) -> bool {
        self.miner != MinerKind::None && self.binary.as_ref().is_some_and(|b| !b.as_os_str().is_empty())
    }

    /// The copy other machines may see: no wallet, no password, no binary path.
    pub fn redacted(&self) -> MiningConfig {
        let hide = |s: &str| if s.is_empty() { String::new() } else { REDACTED.to_string() };
        MiningConfig {
            wallet: hide(&self.wallet),
            password: hide(&self.password),
            binary: self.binary.as_ref().map(|_| PathBuf::from(REDACTED)),
            extra_args: self.extra_args.iter().map(|_| REDACTED.to_string()).collect(),
            ..self.clone()
        }
    }

    /// A saved copy where secrets still read [`REDACTED`] keeps the real ones.
    pub fn keep_secrets_from(&mut self, current: &MiningConfig) {
        if self.wallet == REDACTED {
            self.wallet = current.wallet.clone();
        }
        if self.password == REDACTED {
            self.password = current.password.clone();
        }
        if self.binary.as_deref() == Some(std::path::Path::new(REDACTED)) {
            self.binary = current.binary.clone();
        }
        if self.extra_args.iter().any(|a| a == REDACTED) {
            self.extra_args = current.extra_args.clone();
        }
    }

    pub fn api_port(&self) -> u16 {
        self.api_port.or_else(|| preset(self.miner).map(|p| p.api_port)).unwrap_or(0)
    }

    pub fn validate(&self) -> Result<(), String> {
        let fields = [
            ("algorithm", &self.algorithm, 64),
            ("pool", &self.pool, 300),
            ("wallet", &self.wallet, 300),
            ("worker", &self.worker, 64),
            ("pool password", &self.password, 300),
        ];
        for (name, v, max) in fields {
            if v.len() > max {
                return Err(format!("mining {name} can be at most {max} characters"));
            }
            if v.chars().any(|c| c.is_control() || c.is_whitespace()) {
                return Err(format!("mining {name} must not contain spaces"));
            }
        }
        if !self.worker.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) {
            return Err("worker name may only use letters, digits, - and _".into());
        }
        if self.api_port == Some(0) {
            return Err("miner API port must be between 1 and 65535".into());
        }
        if self.extra_args.len() > 32 || self.extra_args.iter().any(|a| a.len() > 300) {
            return Err("too many or too long extra miner arguments".into());
        }
        if self.binary.as_ref().is_some_and(|b| b.as_os_str().len() > 1000) {
            return Err("miner path is too long".into());
        }
        Ok(())
    }

    /// Ready to start: what's missing, as the UI should say it.
    fn missing(&self) -> Option<(&'static str, &'static str)> {
        if !self.configured() {
            return Some(("no miner set up", "Choose a miner and its binary in Mining setup"));
        }
        if self.pool.is_empty() {
            return Some(("no pool set", "Enter the pool URL in Mining setup"));
        }
        if self.wallet.is_empty() {
            return Some(("no wallet set", "Enter your wallet or pool account in Mining setup"));
        }
        if self.algorithm_or_default().is_empty() {
            return Some(("no algorithm set", "Enter the algorithm in Mining setup"));
        }
        None
    }

    fn algorithm_or_default(&self) -> &str {
        match (self.algorithm.is_empty(), preset(self.miner)) {
            (true, Some(p)) => p.default_algorithm,
            _ => &self.algorithm,
        }
    }

    fn worker_or_default(&self) -> &str {
        if self.worker.is_empty() {
            "hashheater"
        } else {
            &self.worker
        }
    }

    /// The miner's command line (contains the wallet: never log it).
    pub fn args(&self) -> Vec<String> {
        let algo = self.algorithm_or_default().to_string();
        let pool = self.pool.clone();
        let wallet = self.wallet.clone();
        let worker = self.worker_or_default().to_string();
        let pass = if self.password.is_empty() { "x".to_string() } else { self.password.clone() };
        let port = self.api_port().to_string();
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let mut a = match self.miner {
            MinerKind::None => Vec::new(),
            MinerKind::LolMiner => {
                let mut a = s(&["--algo", &algo, "--pool", &pool, "--user", &format!("{wallet}.{worker}")]);
                if !self.password.is_empty() {
                    a.extend(s(&["--pass", &pass]));
                }
                a.extend(s(&["--apihost", "127.0.0.1", "--apiport", &port]));
                a
            }
            MinerKind::OneZeroMiner => s(&[
                "-a",
                &algo,
                "-o",
                &pool,
                "-w",
                &wallet,
                "--worker",
                &worker,
                "--api-host",
                "127.0.0.1",
                "--api-port",
                &port,
            ]),
            MinerKind::SrbMiner => s(&[
                "--disable-cpu",
                "--algorithm",
                &algo,
                "--pool",
                &pool,
                "--wallet",
                &wallet,
                "--worker",
                &worker,
                "--password",
                &pass,
                "--api-enable",
                "--api-port",
                &port,
            ]),
            MinerKind::Xmrig => s(&[
                "--algo",
                &algo,
                "--url",
                &pool,
                "--user",
                &wallet,
                "--pass",
                &pass,
                "--rig-id",
                &worker,
                "--http-enabled",
                "--http-host",
                "127.0.0.1",
                "--http-port",
                &port,
                "--no-color",
            ]),
        };
        a.extend(self.extra_args.iter().cloned());
        a
    }

    /// Strings that must never show up in anything HashHeater keeps or shows.
    fn secrets(&self) -> Vec<String> {
        [&self.wallet, &self.password].into_iter().filter(|s| s.len() >= 3).cloned().collect()
    }
}

/// What a miner's API says, normalised.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MinerStats {
    /// Hashes per second.
    pub hashrate_hs: Option<f64>,
    pub accepted: Option<u64>,
    pub rejected: Option<u64>,
    /// GPU board power as the miner reports it, W (sum over GPUs).
    pub power_w: Option<f64>,
    pub uptime_s: Option<f64>,
}

fn f(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())).filter(|x| x.is_finite())
}

fn u(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| f(v).filter(|x| *x >= 0.0).map(|x| x as u64))
}

/// `"Mh/s"` → 1e6 etc.
fn unit_scale(unit: &str) -> f64 {
    match unit.trim().chars().next().map(|c| c.to_ascii_lowercase()) {
        Some('k') => 1e3,
        Some('m') => 1e6,
        Some('g') => 1e9,
        Some('t') => 1e12,
        Some('p') => 1e15,
        _ => 1.0,
    }
}

fn sum<I: IntoIterator<Item = Option<f64>>>(it: I) -> Option<f64> {
    it.into_iter().flatten().fold(None, |acc, x| Some(acc.unwrap_or(0.0) + x))
}

/// Parse a miner's API answer.
pub fn parse_stats(kind: MinerKind, v: &Value) -> MinerStats {
    match kind {
        MinerKind::None => MinerStats::default(),
        MinerKind::LolMiner => {
            // GET / → {"Session":{"Uptime"},"Workers":[{"Power"}],"Algorithms":[{"Total_Performance",
            // "Performance_Unit","Performance_Factor","Total_Accepted","Total_Rejected"}]}
            let algo = &v["Algorithms"][0];
            let factor = f(&algo["Performance_Factor"])
                .unwrap_or_else(|| unit_scale(algo["Performance_Unit"].as_str().unwrap_or("")));
            MinerStats {
                hashrate_hs: f(&algo["Total_Performance"]).map(|h| h * factor),
                accepted: u(&algo["Total_Accepted"]),
                rejected: u(&algo["Total_Rejected"]),
                power_w: v["Workers"].as_array().and_then(|w| sum(w.iter().map(|w| f(&w["Power"])))),
                uptime_s: f(&v["Session"]["Uptime"]),
            }
        }
        MinerKind::OneZeroMiner => {
            // GET / → {"uptime_seconds","algos":[{"name","total_hashrate","pool_hashrate",
            // "total_accepted_shares","total_rejected_shares"}],"devices":[{"power"}]}
            // Only `algos[].pool_hashrate` is documented; the rest is read leniently.
            let algo = &v["algos"][0];
            let pick = |keys: &[&str]| keys.iter().find_map(|k| f(&algo[*k]));
            MinerStats {
                hashrate_hs: pick(&["total_hashrate", "hashrate", "pool_hashrate"]),
                accepted: ["total_accepted_shares", "accepted_shares", "accepted"].iter().find_map(|k| u(&algo[*k])),
                rejected: ["total_rejected_shares", "rejected_shares", "rejected"].iter().find_map(|k| u(&algo[*k])),
                power_w: v["devices"].as_array().and_then(|d| sum(d.iter().map(|d| f(&d["power"])))),
                uptime_s: f(&v["uptime_seconds"]).or_else(|| f(&v["uptime"])),
            }
        }
        MinerKind::SrbMiner => {
            // GET / → {"mining_time","gpu_devices":[..],"algorithms":[{"name","hashrate":{"now"|"gpu":{"total"}},
            // "shares":{"accepted","rejected"}}]} (field names as HiveOS's SRBMiner parser reads them)
            let algo = &v["algorithms"][0];
            let h = &algo["hashrate"];
            MinerStats {
                hashrate_hs: f(&h["now"]).or_else(|| f(&h["gpu"]["total"])).or_else(|| f(&h["total"])),
                accepted: u(&algo["shares"]["accepted"]),
                rejected: u(&algo["shares"]["rejected"]),
                power_w: v["gpu_devices"]
                    .as_array()
                    .and_then(|d| sum(d.iter().map(|d| f(&d["asic_power"]).or_else(|| f(&d["power"]))))),
                uptime_s: f(&v["mining_time"]).or_else(|| f(&v["miner_uptime"])),
            }
        }
        MinerKind::Xmrig => {
            // GET /1/summary → {"uptime","hashrate":{"total":[10s,60s,15m]},
            // "results":{"shares_good","shares_total"}}
            let total = &v["hashrate"]["total"];
            let good = u(&v["results"]["shares_good"]);
            MinerStats {
                hashrate_hs: f(&total[0]).or_else(|| f(&total[1])),
                accepted: good,
                rejected: u(&v["results"]["shares_total"]).zip(good).map(|(t, g)| t.saturating_sub(g)),
                power_w: None,
                uptime_s: f(&v["uptime"]),
            }
        }
    }
}

/// 12_345_678 H/s → (12.35, "MH/s").
pub fn scale_hashrate(hs: f64) -> (f64, &'static str) {
    const UNITS: [(f64, &str); 5] = [(1e15, "PH/s"), (1e12, "TH/s"), (1e9, "GH/s"), (1e6, "MH/s"), (1e3, "kH/s")];
    UNITS.iter().find(|(s, _)| hs >= *s).map_or((hs, "H/s"), |(s, n)| (hs / s, n))
}

impl MinerStats {
    pub fn work_stats(&self) -> Vec<WorkStat> {
        let stat = |id: &str, label: &str, value: f64, unit: &str| WorkStat {
            id: id.into(),
            label: label.into(),
            value,
            unit: unit.into(),
        };
        let mut out = Vec::new();
        if let Some(h) = self.hashrate_hs {
            let (v, unit) = scale_hashrate(h);
            out.push(stat("hashrate", "Hashrate", v, unit));
        }
        if let Some(a) = self.accepted {
            out.push(stat("accepted", "Accepted shares", a as f64, ""));
        }
        if let Some(r) = self.rejected {
            out.push(stat("rejected", "Rejected shares", r as f64, ""));
        }
        if let Some(p) = self.power_w {
            out.push(stat("miner_power", "Power (miner)", p, "W"));
        }
        if let (Some(h), Some(p)) = (self.hashrate_hs, self.power_w.filter(|p| *p > 1.0)) {
            let (v, unit) = scale_hashrate(h / p);
            out.push(stat("efficiency", "Efficiency", v, &format!("{}/W", unit.trim_end_matches("/s"))));
        }
        out
    }
}

/// `GET http://127.0.0.1:<port><path>` with short timeouts. Local only.
pub fn http_get_json(port: u16, path: &str, timeout: Duration) -> Result<Value, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("API not reachable: {e}"))?;
    s.set_read_timeout(Some(timeout)).and_then(|_| s.set_write_timeout(Some(timeout))).map_err(|e| e.to_string())?;
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    s.take(4 << 20).read_to_end(&mut raw).map_err(|e| format!("API read failed: {e}"))?;
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("API answer has no HTTP header")?;
    let head = String::from_utf8_lossy(&raw[..split]).to_ascii_lowercase();
    let body = &raw[split + 4..];
    let status = head.split_whitespace().nth(1).unwrap_or("");
    if status != "200" {
        return Err(format!("API answered HTTP {status}"));
    }
    let body = if head.contains("transfer-encoding: chunked") { dechunk(body)? } else { body.to_vec() };
    serde_json::from_slice(&body).map_err(|e| format!("API answer is not JSON: {e}"))
}

fn dechunk(mut b: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let line_end = b.windows(2).position(|w| w == b"\r\n").ok_or("bad chunked body")?;
        let size_str = String::from_utf8_lossy(&b[..line_end]);
        let size =
            usize::from_str_radix(size_str.split(';').next().unwrap_or("").trim(), 16).map_err(|_| "bad chunk size")?;
        b = &b[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if b.len() < size {
            return Err("truncated chunked body".into());
        }
        out.extend_from_slice(&b[..size]);
        b = b.get(size + 2..).unwrap_or(&[]);
    }
}

/// Mask every secret in a line of miner output.
fn mask(line: &str, secrets: &[String]) -> String {
    let mut s: String = strip_ansi(line);
    for secret in secrets {
        s = s.replace(secret.as_str(), REDACTED);
    }
    s
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // ESC [ ... final byte in @..~
            if chars.next() == Some('[') {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
        } else if !c.is_control() || c == '\t' {
            out.push(c);
        }
    }
    out.trim_end().to_string()
}

const TAIL_LINES: usize = 40;
const API_EVERY: Duration = Duration::from_secs(2);
const API_TIMEOUT: Duration = Duration::from_millis(800);
/// Stats older than this are not shown.
const STATS_FRESH: Duration = Duration::from_secs(15);

/// State shared with the watchdog thread.
#[derive(Default)]
struct Shared {
    child: Option<SupervisedChild>,
    lease: Option<Instant>,
    stats: Option<(Instant, MinerStats)>,
    api_error: Option<String>,
    /// Why the miner ended on its own (exit code + last output line).
    exited: Option<String>,
    tail: VecDeque<String>,
}

fn lock(s: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

pub type MiningConfigSource = Box<dyn Fn() -> MiningConfig + Send>;

/// Mining mode: runs the user's miner.
pub struct MinerWorkload {
    source: MiningConfigSource,
    cfg: MiningConfig,
    /// The config the running miner was started with.
    running_cfg: Option<MiningConfig>,
    binary_ok: Option<(PathBuf, bool)>,
    binary_checked: Option<Instant>,
    shared: Arc<Mutex<Shared>>,
}

impl MinerWorkload {
    /// `source` gives the current mining settings (read on every poll, so
    /// changes apply without a restart of HashHeater).
    pub fn new(source: MiningConfigSource) -> Self {
        let cfg = source();
        Self { source, cfg, running_cfg: None, binary_ok: None, binary_checked: None, shared: Arc::default() }
    }

    fn name(&self) -> &'static str {
        preset(self.cfg.miner).map_or("Miner", |p| p.name)
    }

    /// The last lines the miner printed, secrets masked (for diagnosis).
    pub fn output_tail(&self) -> Vec<String> {
        lock(&self.shared).tail.iter().cloned().collect()
    }

    fn launch(
        &mut self,
        mut cmd: Command,
        lease: Instant,
        port: u16,
        path: &'static str,
        kind: MinerKind,
    ) -> anyhow::Result<()> {
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        // The io error never contains the arguments (and so not the wallet).
        let mut child = SupervisedChild::spawn(&mut cmd).map_err(|e| anyhow::anyhow!("could not start miner: {e}"))?;
        {
            let mut s = lock(&self.shared);
            s.tail.clear();
            s.stats = None;
            s.api_error = None;
            s.exited = None;
        }
        self.spawn_readers(&mut child);
        {
            let mut s = lock(&self.shared);
            s.lease = Some(lease);
            s.child = Some(child);
        }
        self.running_cfg = Some(self.cfg.clone());
        self.spawn_watchdog(port, path, kind);
        Ok(())
    }

    fn spawn_readers(&self, child: &mut SupervisedChild) {
        let (out, err) = child.take_output();
        let secrets = self.cfg.secrets();
        let readers: [Option<Box<dyn Read + Send>>; 2] =
            [out.map(|o| Box::new(o) as Box<dyn Read + Send>), err.map(|e| Box::new(e) as Box<dyn Read + Send>)];
        for r in readers.into_iter().flatten() {
            let shared = Arc::clone(&self.shared);
            let secrets = secrets.clone();
            let _ = std::thread::Builder::new().name("miner-output".into()).spawn(move || {
                let mut r = std::io::BufReader::new(r);
                let mut buf = Vec::new();
                // Miners redraw lines with \r; split on both.
                loop {
                    buf.clear();
                    match r.read_until(b'\n', &mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {}
                    }
                    let text = String::from_utf8_lossy(&buf);
                    for part in text.split('\r') {
                        let line = mask(part, &secrets);
                        if line.is_empty() {
                            continue;
                        }
                        let mut s = lock(&shared);
                        if s.tail.len() >= TAIL_LINES {
                            s.tail.pop_front();
                        }
                        s.tail.push_back(line);
                    }
                }
            });
        }
    }

    /// Watchdog: kills the miner when the lease runs out (even if the engine
    /// hangs), notices when it quits, and reads its API.
    fn spawn_watchdog(&self, port: u16, path: &'static str, kind: MinerKind) {
        let shared = Arc::clone(&self.shared);
        let _ = std::thread::Builder::new().name("miner-watchdog".into()).spawn(move || {
            let mut next_api = Instant::now() + Duration::from_secs(3);
            loop {
                std::thread::sleep(Duration::from_millis(250));
                {
                    let mut guard = lock(&shared);
                    let s = &mut *guard;
                    let now = Instant::now();
                    let Some(child) = s.child.as_mut() else { return };
                    if s.lease.is_none_or(|l| now >= l) {
                        child.kill();
                        s.child = None;
                        s.exited = Some("lease ran out (HashHeater stopped renewing it)".into());
                        return;
                    }
                    if let Ok(Some(status)) = child.try_wait() {
                        let last = s.tail.back().cloned().unwrap_or_default();
                        s.child = None;
                        s.exited = Some(if last.is_empty() {
                            format!("miner quit ({status})")
                        } else {
                            format!("miner quit ({status}): {last}")
                        });
                        return;
                    }
                    if now < next_api {
                        continue;
                    }
                }
                next_api = Instant::now() + API_EVERY;
                // Outside the lock: may take up to the timeout.
                let r = http_get_json(port, path, API_TIMEOUT);
                let mut s = lock(&shared);
                match r {
                    Ok(v) => {
                        s.stats = Some((Instant::now(), parse_stats(kind, &v)));
                        s.api_error = None;
                    }
                    Err(e) => s.api_error = Some(e),
                }
            }
        });
    }
}

impl Workload for MinerWorkload {
    fn kind(&self) -> WorkloadKind {
        // Unconfigured: shows as an empty mode, like the old placeholder.
        if self.cfg.configured() {
            WorkloadKind::Miner
        } else {
            WorkloadKind::NotBuilt
        }
    }

    fn label(&self) -> String {
        if self.cfg.configured() {
            format!("{} ({})", self.name(), self.cfg.algorithm_or_default())
        } else {
            "not set up".into()
        }
    }

    fn availability(&self) -> Availability {
        if let Some((reason, hint)) = self.cfg.missing() {
            return Availability::unavailable(reason, Some(hint));
        }
        if self.binary_ok.as_ref().is_some_and(|(_, ok)| !ok) {
            return Availability::unavailable(
                "miner binary not found",
                Some("Check the path in Mining setup (HashHeater never downloads miners)"),
            );
        }
        Availability::Available
    }

    fn heats(&self) -> &'static [DeviceKind] {
        preset(self.cfg.miner).map_or(&[DeviceKind::Gpu], |p| p.heats)
    }

    fn start(&mut self, _intensity: f64, lease: Instant) -> anyhow::Result<()> {
        if let Some(why) = lock(&self.shared).exited.take() {
            // It quit by itself last time: don't loop restarting a broken
            // setup. The manager shows this; changing mode tries again.
            if !why.starts_with("lease") {
                anyhow::bail!("{why}");
            }
        }
        if let Some((reason, _)) = self.cfg.missing() {
            anyhow::bail!("{reason}");
        }
        let preset = preset(self.cfg.miner).ok_or_else(|| anyhow::anyhow!("unknown miner"))?;
        let binary = self.cfg.binary.clone().unwrap_or_default();
        if !binary.is_file() {
            anyhow::bail!("miner binary not found");
        }
        let mut cmd = Command::new(&binary);
        cmd.args(self.cfg.args());
        if let Some(dir) = binary.parent() {
            cmd.current_dir(dir);
        }
        let (port, path, kind) = (self.cfg.api_port(), preset.api_path, self.cfg.miner);
        self.launch(cmd, lease, port, path, kind)
    }

    fn set_intensity(&mut self, _intensity: f64) {}

    fn renew(&mut self, until: Instant) {
        let mut s = lock(&self.shared);
        if s.child.is_some() {
            s.lease = Some(until);
        }
    }

    fn stop(&mut self) {
        let child = {
            let mut s = lock(&self.shared);
            s.lease = None;
            s.stats = None;
            s.child.take()
        };
        if let Some(mut c) = child {
            c.kill();
        }
        self.running_cfg = None;
    }

    fn running(&self) -> bool {
        let s = lock(&self.shared);
        s.child.is_some() && s.lease.is_some_and(|l| Instant::now() < l)
    }

    fn started(&self) -> bool {
        lock(&self.shared).child.is_some()
    }

    fn effective(&self) -> f64 {
        if self.running() {
            1.0
        } else {
            0.0
        }
    }

    fn poll(&mut self) {
        self.cfg = (self.source)();
        let binary = self.cfg.binary.clone().unwrap_or_default();
        // Look again when the path changes, and every few seconds (the user
        // may unzip the miner while HashHeater runs).
        let due = self.binary_checked.is_none_or(|t| t.elapsed() >= Duration::from_secs(5));
        if due || self.binary_ok.as_ref().is_none_or(|(p, _)| *p != binary) {
            let ok = binary.is_file();
            self.binary_ok = Some((binary, ok));
            self.binary_checked = Some(Instant::now());
        }
        // Settings changed under a running miner: stop it; the manager
        // starts it again with the new settings on its next tick.
        if self.running_cfg.as_ref().is_some_and(|c| *c != self.cfg) && self.started() {
            self.stop();
        }
    }

    fn stats(&self) -> Vec<WorkStat> {
        let s = lock(&self.shared);
        match &s.stats {
            Some((at, st)) if at.elapsed() < STATS_FRESH => st.work_stats(),
            _ => Vec::new(),
        }
    }

    fn adjustable(&self) -> bool {
        // Miners take power limits / intensity only at start; restarting
        // one to follow a slider would cost shares. On/off only.
        false
    }
}

impl Drop for MinerWorkload {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/miners").join(name);
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
    }

    fn cfg(miner: MinerKind) -> MiningConfig {
        MiningConfig {
            miner,
            binary: Some(PathBuf::from("miner.exe")),
            algorithm: "ALGO".into(),
            pool: "stratum+tcp://pool.example:1234".into(),
            wallet: "WALLETADDR123".into(),
            worker: "rig1".into(),
            password: String::new(),
            api_port: Some(4000),
            extra_args: vec![],
        }
    }

    #[test]
    fn redaction_hides_secrets_and_round_trips() {
        let mut c = cfg(MinerKind::SrbMiner);
        c.password = "secretpass".into();
        let r = c.redacted();
        let json = serde_json::to_string(&r).unwrap();
        assert!(!json.contains("WALLETADDR123") && !json.contains("secretpass") && !json.contains("miner.exe"));
        assert_eq!(r.pool, c.pool);
        let mut back = r.clone();
        back.keep_secrets_from(&c);
        assert_eq!(back, c);
    }

    #[test]
    fn output_lines_are_masked() {
        let secrets = cfg(MinerKind::LolMiner).secrets();
        let l = mask("\u{1b}[32mLogin as WALLETADDR123.rig1\u{1b}[0m", &secrets);
        assert_eq!(l, format!("Login as {REDACTED}.rig1"));
    }

    #[test]
    fn validation() {
        let mut c = cfg(MinerKind::Xmrig);
        c.validate().unwrap();
        c.worker = "my rig".into();
        assert!(c.validate().is_err());
        let mut c = cfg(MinerKind::Xmrig);
        c.wallet = "a b".into();
        assert!(c.validate().is_err());
        assert!(MiningConfig::default().validate().is_ok());
    }

    #[test]
    fn unconfigured_is_unavailable_and_looks_like_a_placeholder() {
        let w = MinerWorkload::new(Box::new(MiningConfig::default));
        assert_eq!(w.kind(), WorkloadKind::NotBuilt);
        assert!(!w.availability().is_available());
        let mut c = cfg(MinerKind::SrbMiner);
        c.wallet.clear();
        let w = MinerWorkload::new(Box::new(move || c.clone()));
        assert_eq!(w.kind(), WorkloadKind::Miner);
        assert!(matches!(w.availability(), Availability::Unavailable { reason, .. } if reason == "no wallet set"));
    }

    #[test]
    fn missing_binary_is_reported_after_poll() {
        let c = MiningConfig { binary: Some(PathBuf::from("/definitely/not/here/miner")), ..cfg(MinerKind::SrbMiner) };
        let mut w = MinerWorkload::new(Box::new(move || c.clone()));
        w.poll();
        assert!(matches!(w.availability(), Availability::Unavailable { reason, .. } if reason.contains("not found")));
        assert!(w.start(1.0, Instant::now() + Duration::from_secs(5)).is_err());
        assert!(!w.started());
    }

    #[test]
    fn heats_follow_the_miner() {
        assert_eq!(MinerWorkload::new(Box::new(|| cfg(MinerKind::Xmrig))).heats(), &[DeviceKind::Cpu]);
        assert_eq!(MinerWorkload::new(Box::new(|| cfg(MinerKind::LolMiner))).heats(), &[DeviceKind::Gpu]);
    }

    #[test]
    fn hashrate_scaling() {
        assert_eq!(scale_hashrate(950.0), (950.0, "H/s"));
        let (v, u) = scale_hashrate(31_400_000.0);
        assert!((v - 31.4).abs() < 1e-9 && u == "MH/s");
    }

    #[test]
    fn http_get_reads_plain_and_chunked_answers() {
        use std::net::TcpListener;
        for (body, chunked) in [(r#"{"a":1}"#, false), (r#"{"a":2}"#, true)] {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let t = std::thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).unwrap();
                let resp = if chunked {
                    format!(
                        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
                        body.len()
                    )
                } else {
                    format!("HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{body}")
                };
                s.write_all(resp.as_bytes()).unwrap();
            });
            let v = http_get_json(port, "/", Duration::from_secs(2)).unwrap();
            t.join().unwrap();
            assert_eq!(v["a"], if chunked { 2 } else { 1 });
        }
        // Nothing listening: an error, quickly.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        assert!(http_get_json(port, "/", Duration::from_millis(300)).is_err());
    }

    #[test]
    fn parses_xmrig_summary() {
        let s = parse_stats(MinerKind::Xmrig, &fixture("xmrig-summary.json"));
        assert!(s.hashrate_hs.is_some());
        assert!(s.accepted.is_some() && s.rejected.is_some());
        assert_eq!(s.power_w, None);
    }

    #[test]
    fn parses_lolminer() {
        let s = parse_stats(MinerKind::LolMiner, &fixture("lolminer.json"));
        assert!(s.hashrate_hs.unwrap() > 0.0);
        assert!(s.accepted.is_some());
    }

    #[test]
    fn parses_onezerominer() {
        let s = parse_stats(MinerKind::OneZeroMiner, &fixture("onezerominer.json"));
        assert!(s.hashrate_hs.unwrap() > 0.0);
        assert!(s.accepted.is_some());
    }

    #[test]
    fn parses_srbminer() {
        let s = parse_stats(MinerKind::SrbMiner, &fixture("srbminer.json"));
        assert!(s.hashrate_hs.unwrap() > 0.0);
        assert!(s.accepted.is_some());
    }

    #[test]
    fn garbage_gives_empty_stats() {
        for p in PRESETS {
            assert_eq!(parse_stats(p.kind, &serde_json::json!({"x": [1, 2]})), MinerStats::default());
        }
    }

    fn long_running() -> Command {
        #[cfg(windows)]
        {
            let mut c = Command::new("ping");
            c.args(["-n", "30", "127.0.0.1"]);
            c
        }
        #[cfg(unix)]
        {
            let mut c = Command::new("sleep");
            c.arg("30");
            c
        }
    }

    /// A real child under the watchdog: a lease that isn't renewed kills it
    /// even if nobody polls (the engine hung).
    #[test]
    fn lease_expiry_kills_the_miner() {
        let mut w = MinerWorkload::new(Box::new(|| cfg(MinerKind::Xmrig)));
        // Generous times: this runs next to the CPU heat-load tests, which
        // keep every core busy, so sleeps can overshoot by a lot.
        w.launch(long_running(), Instant::now() + Duration::from_millis(2000), 1, "/", MinerKind::Xmrig).unwrap();
        assert!(w.running());
        std::thread::sleep(Duration::from_millis(300));
        w.renew(Instant::now() + Duration::from_millis(2500));
        std::thread::sleep(Duration::from_millis(300));
        let why = {
            let s = lock(&w.shared);
            format!("{:?} / tail {:?}", s.exited, s.tail)
        };
        assert!(w.running(), "renewed: {why}");
        std::thread::sleep(Duration::from_millis(3500));
        assert!(!w.running() && !w.started(), "watchdog killed it");
        // A lease kill is not a crash: the next start may go ahead.
        assert!(lock(&w.shared).exited.as_deref().is_some_and(|e| e.starts_with("lease")));
    }

    #[test]
    fn stop_kills_at_once_and_quit_is_reported() {
        let mut w = MinerWorkload::new(Box::new(|| cfg(MinerKind::Xmrig)));
        w.launch(long_running(), Instant::now() + Duration::from_secs(30), 1, "/", MinerKind::Xmrig).unwrap();
        let t = Instant::now();
        w.stop();
        assert!(!w.started() && t.elapsed() < Duration::from_secs(5));
        // A miner that quits by itself: start() reports why once.
        #[cfg(windows)]
        let quick = {
            let mut c = Command::new("cmd");
            c.args(["/C", "echo bad wallet WALLETADDR123 && exit 3"]);
            c
        };
        #[cfg(unix)]
        let quick = {
            let mut c = Command::new("sh");
            c.args(["-c", "echo bad wallet WALLETADDR123; exit 3"]);
            c
        };
        w.launch(quick, Instant::now() + Duration::from_secs(30), 1, "/", MinerKind::Xmrig).unwrap();
        let t = Instant::now();
        while w.started() {
            assert!(t.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(200));
        assert!(w.output_tail().iter().all(|l| !l.contains("WALLETADDR123")), "{:?}", w.output_tail());
        let err = w.start(1.0, Instant::now() + Duration::from_secs(5)).unwrap_err().to_string();
        assert!(err.contains("miner quit") && !err.contains("WALLETADDR123"), "{err}");
    }

    /// The watchdog reads the miner's API and stats() shows it.
    #[test]
    fn stats_come_from_the_api() {
        use std::net::TcpListener;
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let body = serde_json::to_string(&fixture("xmrig-summary.json")).unwrap();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { return };
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let _ =
                    s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes());
            }
        });
        let mut w = MinerWorkload::new(Box::new(|| cfg(MinerKind::Xmrig)));
        w.launch(long_running(), Instant::now() + Duration::from_secs(30), port, "/1/summary", MinerKind::Xmrig)
            .unwrap();
        let t = Instant::now();
        while w.stats().is_empty() {
            assert!(t.elapsed() < Duration::from_secs(8), "no stats");
            std::thread::sleep(Duration::from_millis(100));
        }
        let st = w.stats();
        assert_eq!(st[0].id, "hashrate");
        w.stop();
        assert!(w.stats().is_empty());
    }
}
