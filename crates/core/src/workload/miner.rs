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
//! and [`MinerProfile::redacted`] hides them from other machines. The miner's
//! own output (which may echo the wallet) is kept in memory with the secrets
//! masked, only to explain why a miner quit.

use super::profit::{self, Estimate, PriceFeed, Quotes, Revenue, ScriptFeed, ScriptInput, Switcher};
use super::supervise::SupervisedChild;
use super::{WorkStat, Workload, WorkloadEvent, WorkloadKind};
use crate::sensors::{Availability, DeviceKind};
use crate::storage::Level;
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
    /// Any miner: the user gives the executable and the whole command line.
    Custom,
}

/// What a custom miner heats.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CustomHeats {
    #[default]
    Gpu,
    Cpu,
    Both,
}

impl CustomHeats {
    fn devices(self) -> &'static [DeviceKind] {
        match self {
            CustomHeats::Gpu => &[DeviceKind::Gpu],
            CustomHeats::Cpu => &[DeviceKind::Cpu],
            CustomHeats::Both => &[DeviceKind::Gpu, DeviceKind::Cpu],
        }
    }
}

/// What HashHeater knows about a supported miner.
#[derive(Debug, Clone, Copy)]
pub struct Preset {
    pub kind: MinerKind,
    pub name: &'static str,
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
        api_port: 44_101,
        api_path: "/",
        heats: &[DeviceKind::Gpu],
        default_algorithm: "pearlhash",
    },
    // Pearl with a 1 % dev fee; closed source.
    Preset {
        kind: MinerKind::OneZeroMiner,
        name: "OneZeroMiner",
        api_port: 44_102,
        api_path: "/",
        heats: &[DeviceKind::Gpu],
        default_algorithm: "pearlhash",
    },
    // No Pearl; Octopus (Conflux) etc.; closed source.
    Preset {
        kind: MinerKind::LolMiner,
        name: "lolMiner",
        api_port: 44_103,
        api_path: "/",
        heats: &[DeviceKind::Gpu],
        default_algorithm: "",
    },
    // Monero on the CPU; open source (GPL).
    Preset {
        kind: MinerKind::Xmrig,
        name: "XMRig",
        api_port: 44_104,
        api_path: "/1/summary",
        heats: &[DeviceKind::Cpu],
        default_algorithm: "rx/0",
    },
];

pub fn preset(kind: MinerKind) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.kind == kind)
}

/// One way to mine: a miner, an algorithm, a pool and where the money goes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MinerProfile {
    /// Stable id, e.g. `nicehash-kawpow` (letters, digits, `-`, `_`).
    pub id: String,
    /// Shown in the UI, e.g. "Pearl on HeroMiners".
    pub name: String,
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
    /// Extra arguments passed to the miner as they are. For a custom
    /// miner, its whole command line, with `{pool}`, `{wallet}`, `{worker}`,
    /// `{password}`, `{algorithm}` and `{api_port}` filled in.
    pub extra_args: Vec<String>,
    /// Custom miner: what it heats.
    pub custom_heats: CustomHeats,
    /// Custom miner: read its API as this supported miner's (`None` = no
    /// API; HashHeater then shows power and heat from the sensors only).
    pub api_like: MinerKind,
    /// Where its earnings estimate comes from (for automatic switching).
    pub revenue: Revenue,
    /// Expected hashrate, H/s (until HashHeater has measured it).
    pub hashrate_hs: Option<f64>,
    /// Expected power draw, W (until the miner reports it).
    pub power_w: Option<f64>,
}

impl MinerProfile {
    pub fn configured(&self) -> bool {
        self.miner != MinerKind::None && self.binary.as_ref().is_some_and(|b| !b.as_os_str().is_empty())
    }

    /// The copy other machines may see: no wallet, no password, no binary path.
    pub fn redacted(&self) -> MinerProfile {
        let hide = |s: &str| if s.is_empty() { String::new() } else { REDACTED.to_string() };
        MinerProfile {
            wallet: hide(&self.wallet),
            password: hide(&self.password),
            binary: self.binary.as_ref().map(|_| PathBuf::from(REDACTED)),
            extra_args: self.extra_args.iter().map(|_| REDACTED.to_string()).collect(),
            revenue: match &self.revenue {
                Revenue::Script { args, .. } => Revenue::Script {
                    command: PathBuf::from(REDACTED),
                    args: args.iter().map(|_| REDACTED.to_string()).collect(),
                },
                r => r.clone(),
            },
            ..self.clone()
        }
    }

    /// A saved copy where secrets still read [`REDACTED`] keeps the real ones.
    pub fn keep_secrets_from(&mut self, current: &MinerProfile) {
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
        if let Revenue::Script { command, args } = &mut self.revenue {
            let hidden = command.as_path() == std::path::Path::new(REDACTED) || args.iter().any(|a| a == REDACTED);
            if hidden {
                match &current.revenue {
                    Revenue::Script { .. } => self.revenue = current.revenue.clone(),
                    _ => self.revenue = Revenue::None,
                }
            }
        }
    }

    pub fn api_port(&self) -> u16 {
        self.api_port.or_else(|| preset(self.api_kind()).map(|p| p.api_port)).unwrap_or(0)
    }

    /// Whose API the miner speaks (`None` = none HashHeater can read).
    pub fn api_kind(&self) -> MinerKind {
        match self.miner {
            MinerKind::Custom if self.api_like == MinerKind::Custom => MinerKind::None,
            MinerKind::Custom => self.api_like,
            k => k,
        }
    }

    pub fn heats(&self) -> &'static [DeviceKind] {
        match self.miner {
            MinerKind::Custom => self.custom_heats.devices(),
            k => preset(k).map_or(&[DeviceKind::Gpu], |p| p.heats),
        }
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
        if self.id.is_empty()
            || self.id.len() > 40
            || !self.id.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
        {
            return Err("profile id must be 1–40 letters, digits, - or _".into());
        }
        if self.name.len() > 80 {
            return Err("profile name can be at most 80 characters".into());
        }
        for (name, v, max) in [("hashrate", self.hashrate_hs, 1e21), ("power", self.power_w, 5000.0)] {
            if v.is_some_and(|v| !(v.is_finite() && v > 0.0 && v <= max)) {
                return Err(format!("{name} must be positive"));
            }
        }
        self.revenue.validate()?;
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
        if self.miner == MinerKind::Custom {
            // The command line is the user's: it may carry pool and wallet itself.
            return self
                .extra_args
                .is_empty()
                .then_some(("no command line set", "Enter the miner's arguments in Mining setup"));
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
    /// The login sent to the pool. Kryptex and unMineable read the worker
    /// only from the login (`krx….worker`, `BTC:addr.worker#ref`) and ignore
    /// a separate worker flag, so it is added there unless the login already
    /// names one.
    pub fn login(&self) -> String {
        let host = self.pool.to_ascii_lowercase();
        let in_login = host.contains("kryptex.network") || host.contains("unmineable.com");
        let w = &self.wallet;
        if !in_login || w.is_empty() || w.contains('.') || w == REDACTED {
            return w.clone();
        }
        let worker = self.worker_or_default();
        match w.split_once('#') {
            Some((addr, referral)) => format!("{addr}.{worker}#{referral}"),
            None => format!("{w}.{worker}"),
        }
    }

    pub fn args(&self) -> Vec<String> {
        let algo = self.algorithm_or_default().to_string();
        let pool = self.pool.clone();
        let wallet = self.login();
        let worker = self.worker_or_default().to_string();
        let pass = if self.password.is_empty() { "x".to_string() } else { self.password.clone() };
        let port = self.api_port().to_string();
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let mut a = match self.miner {
            MinerKind::None => Vec::new(),
            MinerKind::Custom => {
                let fill = |t: &str| {
                    t.replace("{pool}", &pool)
                        .replace("{wallet}", &wallet)
                        .replace("{worker}", &worker)
                        .replace("{password}", &pass)
                        .replace("{algorithm}", &algo)
                        .replace("{api_port}", &port)
                };
                return self.extra_args.iter().map(|t| fill(t)).collect();
            }
            MinerKind::LolMiner => {
                let user = if wallet.contains('.') { wallet.clone() } else { format!("{wallet}.{worker}") };
                let mut a = s(&["--algo", &algo, "--pool", &pool, "--user", &user]);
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
    /// The wallet and the pool password, and anything long in the extra
    /// arguments that isn't a flag: a wallet may be typed there too, and the
    /// miner's last output line travels on (events, other machines).
    fn secrets(&self) -> Vec<String> {
        let typed = self.extra_args.iter().filter(|a| !a.contains('{')).flat_map(|a| typed_values(a));

        [&self.wallet, &self.password].into_iter().filter(|s| s.len() >= 3).cloned().chain(typed).collect()
    }
}

/// The long values in one extra argument, without the flag they belong to:
/// `ADDRESS`, `--wallet=ADDRESS`, `-uADDRESS`, `ADDRESS.worker`, `ADDRESS:x`.
fn typed_values(arg: &str) -> impl Iterator<Item = String> + '_ {
    let value = match (arg.split_once('='), arg.strip_prefix("--"), arg.strip_prefix('-')) {
        (Some((_, value)), ..) => value,
        (None, Some(_long_flag), _) => "",
        (None, None, Some(short_flag)) => short_flag.get(1..).unwrap_or(""),
        (None, None, None) => arg,
    };

    value.split(['.', ':', ',', '@', '/']).filter(|part| part.len() >= 8).map(str::to_owned)
}

/// How the profile to run is chosen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Switching {
    /// Always the selected profile.
    #[default]
    Manual,
    /// The most profitable ready profile, with hysteresis.
    Auto,
}

/// Rules for automatic switching.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoSwitch {
    /// Least time between two switches, minutes.
    pub min_minutes: f64,
    /// Switch only if the other profile earns at least this much more, %.
    pub min_gain_pct: f64,
    /// Rank by profit after electricity (true) or by revenue alone — when
    /// the heat is wanted anyway, the electricity is paid either way.
    pub subtract_power: bool,
}

impl Default for AutoSwitch {
    fn default() -> Self {
        Self { min_minutes: 30.0, min_gain_pct: 7.0, subtract_power: true }
    }
}

/// Fetching profitability from the internet (off by default).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PriceFeedConfig {
    /// Allow HashHeater to ask NiceHash / zpool / CoinGecko
    /// for current prices. Nothing about this machine is sent.
    pub enabled: bool,
    /// How often, minutes.
    pub refresh_min: f64,
    /// Also read the Kryptex account's workers and balance (sends the
    /// account id — which the pool knows anyway — to pool.kryptex.com).
    pub account_stats: bool,
}

impl Default for PriceFeedConfig {
    fn default() -> Self {
        Self { enabled: false, refresh_min: 10.0, account_stats: false }
    }
}

/// Saved mining settings (`workload.mining` in the config file).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "MiningConfigFile")]
pub struct MiningConfig {
    pub profiles: Vec<MinerProfile>,
    pub switching: Switching,
    /// Profile id for manual switching (`None` = the first ready one).
    pub selected: Option<String>,
    pub auto: AutoSwitch,
    pub prices: PriceFeedConfig,
    /// A second miner on the processor next to the graphics card's.
    pub cpu_lane: CpuLane,
    /// Pause while a game runs.
    pub gaming: super::gaming::GamePause,
}

/// Mining on the CPU and the GPU at once: CPU-only profiles run in their
/// own lane, everything else in the main one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CpuLane {
    pub enabled: bool,
    pub switching: Switching,
    /// Profile id for manual switching (`None` = the first ready one).
    pub selected: Option<String>,
}

/// Which of the two miners a view of the settings is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    Main,
    Cpu,
}

impl MiningConfig {
    /// The settings one lane sees: its profiles and its choice.
    pub fn lane(&self, lane: Lane) -> MiningConfig {
        let cpu_only = |p: &MinerProfile| p.heats() == [DeviceKind::Cpu];
        let mut c = self.clone();
        match (lane, self.cpu_lane.enabled) {
            (Lane::Main, false) => {}
            (Lane::Main, true) => c.profiles.retain(|p| !cpu_only(p)),
            (Lane::Cpu, false) => c.profiles.clear(),
            (Lane::Cpu, true) => {
                c.profiles.retain(cpu_only);
                c.switching = self.cpu_lane.switching;
                c.selected = self.cpu_lane.selected.clone();
            }
        }
        c
    }
}

/// What the file may hold: the current layout, or the single miner of
/// HashHeater 0.3 (`workload.mining.miner`, `.pool`, …), moved into a profile.
#[derive(Deserialize, Default)]
#[serde(default)]
struct MiningConfigFile {
    profiles: Vec<MinerProfile>,
    switching: Switching,
    selected: Option<String>,
    auto: AutoSwitch,
    prices: PriceFeedConfig,
    cpu_lane: CpuLane,
    gaming: super::gaming::GamePause,
    #[serde(flatten)]
    legacy: MinerProfile,
}

impl From<MiningConfigFile> for MiningConfig {
    fn from(f: MiningConfigFile) -> Self {
        let mut profiles = f.profiles;
        if profiles.is_empty() && f.legacy.miner != MinerKind::None {
            let mut p = f.legacy;
            p.id = "miner-1".into();
            profiles.push(p);
        }
        MiningConfig {
            profiles,
            switching: f.switching,
            selected: f.selected,
            auto: f.auto,
            prices: f.prices,
            cpu_lane: f.cpu_lane,
            gaming: f.gaming,
        }
    }
}

impl MiningConfig {
    pub fn profile(&self, id: &str) -> Option<&MinerProfile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    /// The copy other machines may see.
    pub fn redacted(&self) -> MiningConfig {
        let hide = |v: &[String]| v.iter().map(|_| REDACTED.to_string()).collect();
        let gaming = super::gaming::GamePause {
            programs: hide(&self.gaming.programs),
            ignore: hide(&self.gaming.ignore),
            ..self.gaming.clone()
        };
        MiningConfig { profiles: self.profiles.iter().map(MinerProfile::redacted).collect(), gaming, ..self.clone() }
    }

    /// Profiles sent back with [`REDACTED`] secrets keep the real ones (by id).
    pub fn keep_secrets_from(&mut self, current: &MiningConfig) {
        // Game lists sent back hidden keep the real ones.
        if self.gaming.programs.iter().any(|g| g == REDACTED) {
            self.gaming.programs = current.gaming.programs.clone();
        }
        if self.gaming.ignore.iter().any(|g| g == REDACTED) {
            self.gaming.ignore = current.gaming.ignore.clone();
        }
        for p in &mut self.profiles {
            match current.profile(&p.id) {
                Some(c) => p.keep_secrets_from(c),
                None => {
                    // A new profile can't inherit secrets: drop placeholders.
                    p.keep_secrets_from(&MinerProfile::default());
                }
            }
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.profiles.len() > 16 {
            return Err("at most 16 mining profiles".into());
        }
        for (i, p) in self.profiles.iter().enumerate() {
            p.validate().map_err(|e| format!("{}: {e}", if p.name.is_empty() { &p.id } else { &p.name }))?;
            if self.profiles[..i].iter().any(|q| q.id == p.id) {
                return Err(format!("two mining profiles have the id {}", p.id));
            }
        }
        let a = &self.auto;
        if !(a.min_minutes.is_finite() && (1.0..=1440.0).contains(&a.min_minutes)) {
            return Err("time between switches must be 1–1440 minutes".into());
        }
        if !(a.min_gain_pct.is_finite() && (0.0..=100.0).contains(&a.min_gain_pct)) {
            return Err("switch gain must be 0–100 %".into());
        }
        self.gaming.validate()?;
        if !(self.prices.refresh_min.is_finite() && (2.0..=1440.0).contains(&self.prices.refresh_min)) {
            return Err("price refresh must be 2–1440 minutes".into());
        }
        Ok(())
    }
}

/// Everything the miner workload reads on each poll.
#[derive(Debug, Clone, Default)]
pub struct MiningContext {
    pub mining: MiningConfig,
    /// Electricity price per kWh, in `currency`.
    pub price_per_kwh: f64,
    /// ISO 4217, e.g. CZK.
    pub currency: String,
}

/// How each profile does right now, for the UI (`GET /api/workload/mining/status`).
#[derive(Debug, Clone, Default, Serialize)]
pub struct MiningState {
    pub switching: Switching,
    /// The profile HashHeater runs (or would run when Mining is on).
    pub active: Option<String>,
    /// The profile whose miner is running now.
    pub running: Option<String>,
    pub profiles: Vec<ProfileState>,
    pub last_switch: Option<SwitchInfo>,
    pub prices: PriceStatus,
    pub currency: String,
    /// The processor's miner, when the CPU lane is on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_lane: Option<Box<MiningState>>,
    /// Mining waits because a game runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paused: Option<GamePaused>,
    /// A miner quit and is started again (why, and when).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart: Option<RestartInfo>,
}

impl MiningState {
    /// The copy other machines may see: no game name, no pool account.
    pub fn redact_for_network(&mut self) {
        if let Some(p) = &mut self.paused {
            p.game = None;
        }
        for p in &mut self.profiles {
            p.account = None;
        }
        if let Some(c) = &mut self.cpu_lane {
            c.redact_for_network();
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct GamePaused {
    /// The game's program name (hidden from other machines).
    pub game: Option<String>,
    /// Seconds until mining resumes, once the game is closed.
    pub resume_in_s: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestartInfo {
    pub reason: String,
    /// Seconds until the next try.
    pub in_s: f64,
    /// Tries since it last ran fine.
    pub attempt: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileState {
    pub id: String,
    pub name: String,
    /// Ready to start; otherwise why not.
    pub ready: bool,
    pub reason: Option<String>,
    pub estimate: Estimate,
    /// The pool account's workers and balance (Kryptex, when asked for).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<profit::KryptexAccount>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SwitchInfo {
    /// Unix seconds.
    pub ts: f64,
    pub from: Option<String>,
    pub to: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PriceStatus {
    pub enabled: bool,
    /// Seconds since the last successful fetch.
    pub age_s: Option<f64>,
    /// 1 BTC in `currency`.
    pub btc_price: Option<f64>,
    pub error: Option<String>,
}

pub type MiningHandle = Arc<Mutex<MiningState>>;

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
        MinerKind::None | MinerKind::Custom => MinerStats::default(),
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
    /// Why the miner ended on its own (exit code + last output line).
    exited: Option<String>,
    tail: VecDeque<String>,
}

fn lock(s: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

pub type MiningSource = Box<dyn Fn() -> MiningContext + Send>;

/// Measured hashrate / power of a profile while it ran (this session).
#[derive(Debug, Clone, Copy, Default)]
struct Measured {
    hashrate_hs: Option<f64>,
    power_w: Option<f64>,
}

/// Miner output after start that still counts as warming up (hashrate ramps).
const WARMUP: Duration = Duration::from_secs(60);

/// Mining mode: runs the profile chosen by hand or by profitability.
pub struct MinerWorkload {
    source: MiningSource,
    ctx: MiningContext,
    /// The profile to run (empty default when there is none).
    cfg: MinerProfile,
    /// The profile the running miner was started with.
    running_cfg: Option<MinerProfile>,
    started_at: Option<Instant>,
    binary_ok: Vec<(PathBuf, bool, Instant)>,
    /// Binaries seen in place this session (one that vanishes was most
    /// likely quarantined by an antivirus).
    seen: Vec<PathBuf>,
    measured: Vec<(String, Measured)>,
    switcher: Switcher,
    feed: PriceFeed,
    scripts: ScriptFeed,
    state: MiningHandle,
    shared: Arc<Mutex<Shared>>,
    events: Vec<WorkloadEvent>,
}

impl MinerWorkload {
    /// `source` gives the current settings (read on every poll, so changes
    /// apply without a restart of HashHeater).
    pub fn new(source: MiningSource) -> Self {
        let ctx = source();
        let mut w = Self {
            source,
            ctx,
            cfg: MinerProfile::default(),
            running_cfg: None,
            started_at: None,
            binary_ok: Vec::new(),
            seen: Vec::new(),
            measured: Vec::new(),
            switcher: Switcher::default(),
            feed: PriceFeed::new(),
            scripts: ScriptFeed::default(),
            state: MiningHandle::default(),
            shared: Arc::default(),
            events: Vec::new(),
        };
        w.choose(Instant::now(), 0.0);
        w
    }

    /// Live profitability and switching state, for the API.
    pub fn handle(&self) -> MiningHandle {
        Arc::clone(&self.state)
    }

    fn binary_ok(&mut self, path: &std::path::Path, now: Instant) -> bool {
        // Look again every few seconds: the user may unzip the miner while
        // HashHeater runs.
        self.binary_ok.retain(|(_, _, at)| now.saturating_duration_since(*at) < Duration::from_secs(5));
        if let Some((_, ok, _)) = self.binary_ok.iter().find(|(p, _, _)| p == path) {
            return *ok;
        }
        let ok = path.is_file();
        if ok && !self.seen.iter().any(|p| p == path) {
            self.seen.push(path.to_path_buf());
        }
        self.binary_ok.push((path.to_path_buf(), ok, now));
        ok
    }

    /// Why a profile can't start, if it can't.
    fn not_ready(&mut self, p: &MinerProfile, now: Instant) -> Option<String> {
        if let Some((reason, _)) = p.missing() {
            return Some(reason.into());
        }
        let bin = p.binary.clone().unwrap_or_default();
        if self.binary_ok(&bin, now) {
            None
        } else if self.seen.contains(&bin) {
            Some(BINARY_GONE.into())
        } else {
            Some("miner binary not found".into())
        }
    }

    fn measured(&self, id: &str) -> Measured {
        self.measured.iter().find(|(i, _)| i == id).map(|(_, m)| *m).unwrap_or_default()
    }

    /// Learn the running profile's real hashrate and power (slow average).
    fn learn(&mut self, now: Instant) {
        let Some(id) = self.running_cfg.as_ref().map(|p| p.id.clone()) else { return };
        if self.started_at.is_none_or(|t| now.saturating_duration_since(t) < WARMUP) {
            return;
        }
        let st = match &lock(&self.shared).stats {
            Some((at, st)) if at.elapsed() < STATS_FRESH => st.clone(),
            _ => return,
        };
        let i = match self.measured.iter().position(|(i, _)| *i == id) {
            Some(i) => i,
            None => {
                self.measured.push((id, Measured::default()));
                self.measured.len() - 1
            }
        };
        let m = &mut self.measured[i].1;
        let ewma = |old: Option<f64>, new: Option<f64>| match (old, new.filter(|v| *v > 0.0)) {
            (Some(o), Some(n)) => Some(o + 0.05 * (n - o)),
            (None, n) => n,
            (o, None) => o,
        };
        m.hashrate_hs = ewma(m.hashrate_hs, st.hashrate_hs);
        m.power_w = ewma(m.power_w, st.power_w);
    }

    /// Pick the profile to run and publish the state for the UI.
    fn choose(&mut self, now: Instant, ts: f64) {
        let mining = self.ctx.mining.clone();
        let quotes = if mining.prices.enabled {
            self.feed.want(&mining, &self.ctx.currency, mining.prices.refresh_min);
            self.feed.quotes()
        } else {
            self.feed.want(&MiningConfig::default(), &self.ctx.currency, mining.prices.refresh_min);
            Quotes::default()
        };
        let mut states = Vec::new();
        for p in &mining.profiles {
            let reason = self.not_ready(p, now);
            let m = self.measured(&p.id);
            let (revenue, script_error) = match &p.revenue {
                Revenue::Script { command, args } => {
                    let input = ScriptInput {
                        hashrate_hs: m.hashrate_hs.or(p.hashrate_hs),
                        power_w: m.power_w.or(p.power_w),
                        currency: self.ctx.currency.clone(),
                        algorithm: p.algorithm_or_default().to_string(),
                    };
                    let refresh = Duration::from_secs_f64(mining.prices.refresh_min.max(2.0) * 60.0);
                    let (v, err) = self.scripts.get(command, args, input, refresh);
                    (v.map(|per_day| Revenue::Fixed { per_day }).unwrap_or_else(|| p.revenue.clone()), err)
                }
                r => (r.clone(), None),
            };
            let mut estimate = profit::estimate(
                &revenue,
                m.hashrate_hs.or(p.hashrate_hs),
                m.hashrate_hs.is_some(),
                m.power_w.or(p.power_w),
                &quotes,
                self.ctx.price_per_kwh,
            );
            if matches!(p.revenue, Revenue::Script { .. }) {
                estimate.source = "script";
                if let Some(e) = script_error {
                    estimate.note = Some(e);
                }
            }
            let account = match (&p.revenue, profit::kryptex_account(&p.wallet)) {
                (Revenue::Kryptex { coin, .. }, Some(id)) => {
                    quotes.accounts.iter().find(|(c, a, _)| c == coin && *a == id).map(|(_, _, acc)| acc.clone())
                }
                _ => None,
            };
            states.push(ProfileState {
                id: p.id.clone(),
                name: if p.name.is_empty() { p.id.clone() } else { p.name.clone() },
                ready: reason.is_none(),
                reason,
                estimate,
                account,
            });
        }
        let previous = self.switcher.current().map(str::to_string);
        let pick = match mining.switching {
            Switching::Manual => {
                let sel = mining.selected.as_deref();
                let id = sel
                    .filter(|id| states.iter().any(|s| s.id == *id))
                    .map(str::to_string)
                    .or_else(|| states.iter().find(|s| s.ready).map(|s| s.id.clone()))
                    // None ready: still show the first one's problem.
                    .or_else(|| states.first().map(|s| s.id.clone()));
                self.switcher.set(id.clone(), now);
                id.map(|id| (id, "chosen by hand".to_string()))
            }
            Switching::Auto => {
                let scored: Vec<(String, Option<f64>)> = states
                    .iter()
                    .filter(|s| s.ready)
                    .map(|s| (s.id.clone(), s.estimate.score(mining.auto.subtract_power)))
                    .collect();
                self.switcher.decide(&scored, &mining.auto, now)
            }
        };
        let active = pick.as_ref().map(|(id, _)| id.clone());
        if let Some((to, reason)) = &pick {
            if previous.as_deref() != Some(to.as_str()) {
                let name = |id: &str| states.iter().find(|s| s.id == id).map_or(id.to_string(), |s| s.name.clone());
                let message = match &previous {
                    Some(from) => format!("Mining profile {} → {}: {reason}", name(from), name(to)),
                    None => format!("Mining profile {}: {reason}", name(to)),
                };
                // Only log changes once something ran before (not the first pick).
                if previous.is_some() {
                    self.events.push(WorkloadEvent {
                        level: Level::Info,
                        kind: "workload.mining.switch",
                        message,
                        data: serde_json::json!({ "from": previous, "to": to, "reason": reason }),
                    });
                }
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.last_switch =
                    Some(SwitchInfo { ts, from: previous.clone(), to: to.clone(), reason: reason.clone() });
            }
        }
        self.cfg = active.as_deref().and_then(|id| mining.profile(id)).cloned().unwrap_or_default();
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.switching = mining.switching;
        st.active = active;
        st.running = self.running_cfg.as_ref().map(|p| p.id.clone());
        st.profiles = states;
        st.currency = self.ctx.currency.clone();
        st.prices = PriceStatus {
            enabled: mining.prices.enabled,
            age_s: quotes.fetched.map(|t| now.saturating_duration_since(t).as_secs_f64()),
            btc_price: quotes.btc_price,
            error: quotes.error.clone(),
        };
    }

    fn name(&self) -> &'static str {
        match self.cfg.miner {
            MinerKind::Custom => "custom miner",
            k => preset(k).map_or("Miner", |p| p.name),
        }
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
            s.exited = None;
        }
        self.spawn_readers(&mut child);
        {
            let mut s = lock(&self.shared);
            s.lease = Some(lease);
            s.child = Some(child);
        }
        self.running_cfg = Some(self.cfg.clone());
        self.started_at = Some(Instant::now());
        // No watchdog, no miner: nothing else would end it when the lease runs out.
        if let Err(e) = self.spawn_watchdog(port, path, kind) {
            self.stop();
            anyhow::bail!("could not watch the miner: {e}");
        }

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
    fn spawn_watchdog(&self, port: u16, path: &'static str, kind: MinerKind) -> std::io::Result<()> {
        let shared = Arc::clone(&self.shared);
        let watchdog = std::thread::Builder::new().name("miner-watchdog".into()).spawn(move || {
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
                    if now < next_api || path.is_empty() || port == 0 {
                        continue;
                    }
                }
                next_api = Instant::now() + API_EVERY;
                // Outside the lock: may take up to the timeout.
                // No answer: the last numbers stay until they are too old.
                if let Ok(v) = http_get_json(port, path, API_TIMEOUT) {
                    lock(&shared).stats = Some((Instant::now(), parse_stats(kind, &v)));
                }
            }
        });

        watchdog.map(|_| ())
    }
}

impl Workload for MinerWorkload {
    fn kind(&self) -> WorkloadKind {
        // Unconfigured: shows as an empty mode, like the old placeholder.
        if self.ctx.mining.profiles.iter().any(MinerProfile::configured) {
            WorkloadKind::Miner
        } else {
            WorkloadKind::NotBuilt
        }
    }

    fn label(&self) -> String {
        if self.cfg.configured() {
            match self.cfg.name.as_str() {
                "" => format!("{} ({})", self.name(), self.cfg.algorithm_or_default()),
                name => format!("{name} · {}", self.name()),
            }
        } else {
            "not set up".into()
        }
    }

    fn availability(&self) -> Availability {
        if self.ctx.mining.profiles.is_empty() {
            return Availability::unavailable("no miner set up", Some("Add a mining profile in Mining setup"));
        }
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(p) = st.active.as_ref().and_then(|id| st.profiles.iter().find(|p| p.id == *id)) else {
            return Availability::unavailable(
                "no mining profile is ready",
                Some("Finish a profile in Mining setup: miner path, pool and wallet"),
            );
        };
        match &p.reason {
            None => Availability::Available,
            Some(r) if r == BINARY_GONE => Availability::unavailable(
                format!("{}: {r}", p.name),
                Some(
                    "Antivirus programs often quarantine miners (Windows Security → Protection history). \
                     Restore it and exclude only the miner's folder, or download it again from the official page.",
                ),
            ),
            Some(r) if r.contains("binary") => Availability::unavailable(
                format!("{}: {r}", p.name),
                Some("Check the path in Mining setup (HashHeater never downloads miners)"),
            ),
            Some(r) => Availability::unavailable(format!("{}: {r}", p.name), Some("Finish it in Mining setup")),
        }
    }

    fn heats(&self) -> &'static [DeviceKind] {
        self.cfg.heats()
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
        if self.cfg.miner == MinerKind::None {
            anyhow::bail!("unknown miner");
        }
        let binary = self.cfg.binary.clone().unwrap_or_default();
        if !binary.is_file() {
            anyhow::bail!("miner binary not found");
        }
        let mut cmd = Command::new(&binary);
        cmd.args(self.cfg.args());
        if let Some(dir) = binary.parent() {
            cmd.current_dir(dir);
        }
        let kind = self.cfg.api_kind();
        let (port, path) = (self.cfg.api_port(), preset(kind).map_or("", |p| p.api_path));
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
        self.started_at = None;
        if let Ok(mut st) = self.state.lock() {
            st.running = None;
        }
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
        self.ctx = (self.source)();
        let now = Instant::now();
        let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        self.learn(now);
        self.choose(now, ts);
        // Another profile chosen, or its settings changed under the running
        // miner: stop it; the manager starts the chosen one on its next tick.
        if self.started() && self.running_cfg.as_ref().is_some_and(|c| *c != self.cfg) {
            self.stop();
        }
    }

    fn take_events(&mut self) -> Vec<WorkloadEvent> {
        std::mem::take(&mut self.events)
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

/// A miner binary that was there and then wasn't.
const BINARY_GONE: &str = "miner binary disappeared — an antivirus may have quarantined it";

/// Mining mode: the main miner and, when the CPU lane is on, a second one
/// on the processor. Each lane picks its own profile.
pub struct MiningWorkload {
    source: MiningSource,
    ctx: Arc<Mutex<MiningContext>>,
    main: MinerWorkload,
    cpu: MinerWorkload,
    lease: Option<Instant>,
    /// A lane that failed to start is tried again only after this.
    retry_at: [Option<Instant>; 2],
    /// Mining mode wants the miners running (set by `start`, cleared by
    /// `stop`). While it is set, a miner that quits is started again.
    on: bool,
    /// Failed tries per lane since it last ran fine, and why the last one failed.
    attempts: [u32; 2],
    last_error: [Option<String>; 2],
    /// When each lane's miner last started.
    started_at: [Option<Instant>; 2],
    was_started: [bool; 2],
    games: super::gaming::GameWatch,
    gate: super::gaming::PauseGate,
    events: Vec<WorkloadEvent>,
}

/// How long a lane that failed to start waits before the next try.
const LANE_RETRY: Duration = Duration::from_secs(60);
/// Longest wait between tries of a miner that keeps quitting.
const LANE_RETRY_MAX: Duration = Duration::from_secs(600);
/// A miner that ran this long counts as fine again (tries reset).
const RAN_FINE: Duration = Duration::from_secs(600);

/// Wait before try `attempt` (1, 2, …): 30 s, 1, 2, 4, 8, 10 min.
///
/// A miner that quit by itself uses up two tries per restart today (the
/// quit, then the retry that reports why it quit), so it comes back later
/// than this list says: after about 1.5, 6 and 18 minutes.
fn backoff(attempt: u32) -> Duration {
    let s = 30u64.saturating_mul(1u64 << attempt.saturating_sub(1).min(5));
    Duration::from_secs(s).min(LANE_RETRY_MAX)
}

impl MiningWorkload {
    pub fn new(source: MiningSource) -> Self {
        let ctx = Arc::new(Mutex::new(source()));
        let lane = |l: Lane| {
            let c = Arc::clone(&ctx);
            MinerWorkload::new(Box::new(move || {
                let c = c.lock().unwrap_or_else(|e| e.into_inner());
                MiningContext { mining: c.mining.lane(l), ..c.clone() }
            }))
        };
        let (main, cpu) = (lane(Lane::Main), lane(Lane::Cpu));
        Self {
            source,
            ctx,
            main,
            cpu,
            lease: None,
            retry_at: [None; 2],
            on: false,
            attempts: [0; 2],
            last_error: [None, None],
            started_at: [None; 2],
            was_started: [false; 2],
            games: super::gaming::GameWatch::new(),
            gate: super::gaming::PauseGate::default(),
            events: Vec::new(),
        }
    }

    /// Live profitability and switching state (the CPU lane inside), for the API.
    pub fn handle(&self) -> MiningHandle {
        self.main.handle()
    }

    #[cfg(test)]
    fn ctx_override(&mut self, mining: MiningConfig) {
        let base = (self.source)();
        self.source = Box::new(move || MiningContext { mining: mining.clone(), ..base.clone() });
    }

    fn lanes(&self) -> [&MinerWorkload; 2] {
        [&self.main, &self.cpu]
    }

    fn ready(w: &MinerWorkload) -> bool {
        w.availability() == Availability::Available
    }

    fn start_lane(&mut self, i: usize, lease: Instant) -> anyhow::Result<()> {
        let w = if i == 0 { &mut self.main } else { &mut self.cpu };
        let r = w.start(1.0, lease);
        let now = Instant::now();
        match &r {
            Ok(()) => {
                self.retry_at[i] = None;
                self.started_at[i] = Some(now);
                self.was_started[i] = true;
            }
            Err(e) => {
                self.attempts[i] = self.attempts[i].saturating_add(1);
                self.last_error[i] = Some(e.to_string());
                let wait = if self.on { backoff(self.attempts[i]) } else { LANE_RETRY };
                self.retry_at[i] = Some(now + wait);
            }
        }
        r
    }

    fn lane_name(i: usize) -> &'static str {
        if i == 0 {
            "Miner"
        } else {
            "CPU miner"
        }
    }

    fn event(&mut self, kind: &'static str, message: String) {
        self.events.push(WorkloadEvent {
            level: crate::storage::Level::Info,
            kind,
            message,
            data: serde_json::Value::Null,
        });
    }

    /// Restart lanes that quit, pause for games; called from `poll`.
    fn supervise(&mut self, now: Instant) {
        let gaming = self.ctx.lock().map(|c| c.mining.gaming.clone()).unwrap_or_default();
        // Look at running programs only while Mining is on.
        self.games.want(if self.on { Some(&gaming) } else { None });
        let resume_after = Duration::from_secs_f64(gaming.resume_after_s.clamp(0.0, 3600.0));
        let game = if gaming.enabled { self.games.game() } else { None };
        // Until the watcher has looked once, "no game" means "don't know yet".
        let known = !gaming.enabled || !self.on || self.games.scanned();
        let change = if known { self.gate.update(game, resume_after, now) } else { None };
        match change {
            Some(super::gaming::GateChange::Paused(g)) => {
                let was = self.started();
                self.main.stop();
                self.cpu.stop();
                self.was_started = [false; 2];
                if self.on || was {
                    self.event("workload.mining.pause", format!("Mining paused: {g} is running"));
                }
            }
            Some(super::gaming::GateChange::Resumed) if self.on => {
                self.event("workload.mining.resume", "Mining resumes: the game was closed".into());
            }
            _ => {}
        }
        // A miner that quit by itself.
        for i in 0..2 {
            let (started, running) = (self.lanes()[i].started(), self.lanes()[i].running());
            if self.was_started[i] && !started {
                self.was_started[i] = false;
                if self.on && !self.gate.paused() {
                    self.attempts[i] = self.attempts[i].saturating_add(1);
                    let wait = backoff(self.attempts[i]);
                    self.retry_at[i] = Some(now + wait);
                    self.event(
                        "workload.mining.restart",
                        format!("{} stopped by itself; starting it again in {} s", Self::lane_name(i), wait.as_secs()),
                    );
                }
            }
            if self.started_at[i].is_some_and(|t| now.saturating_duration_since(t) >= RAN_FINE) && running {
                self.attempts[i] = 0;
                self.last_error[i] = None;
            }
        }
        if !self.on || self.gate.paused() {
            return;
        }
        let Some(lease) = self.lease.filter(|l| now < *l) else { return };
        for i in 0..2 {
            let w = self.lanes()[i];
            if !w.started() && Self::ready(w) && self.retry_at[i].is_none_or(|t| now >= t) {
                let first = self.attempts[i] == 0;
                if let Err(e) = self.start_lane(i, lease) {
                    if !first || self.attempts[i] > 1 {
                        let wait = self.retry_at[i].map_or(0, |t| t.saturating_duration_since(now).as_secs());
                        self.event(
                            "workload.mining.restart",
                            format!("{} didn't start ({e}); next try in {wait} s", Self::lane_name(i)),
                        );
                    }
                }
            }
        }
    }
}

impl Workload for MiningWorkload {
    fn kind(&self) -> WorkloadKind {
        if self.lanes().iter().any(|w| w.kind() == WorkloadKind::Miner) {
            WorkloadKind::Miner
        } else {
            WorkloadKind::NotBuilt
        }
    }

    fn label(&self) -> String {
        let ready: Vec<String> = self.lanes().iter().filter(|w| Self::ready(w)).map(|w| w.label()).collect();
        if ready.is_empty() {
            self.main.label()
        } else {
            ready.join(" + ")
        }
    }

    fn availability(&self) -> Availability {
        if self.lanes().iter().any(|w| Self::ready(w)) {
            Availability::Available
        } else {
            self.main.availability()
        }
    }

    fn heats(&self) -> &'static [DeviceKind] {
        let (g, c) = (Self::ready(&self.main), Self::ready(&self.cpu));
        match (g, c) {
            (true, true) if self.main.heats() == [DeviceKind::Gpu] => &[DeviceKind::Gpu, DeviceKind::Cpu],
            (false, true) => self.cpu.heats(),
            _ => self.main.heats(),
        }
    }

    fn start(&mut self, _intensity: f64, lease: Instant) -> anyhow::Result<()> {
        self.lease = Some(lease);
        // The watcher only runs while Mining is on: look once now, so no
        // miner starts during a game.
        if !self.gate.paused() {
            let gaming = self.ctx.lock().map(|c| c.mining.gaming.clone()).unwrap_or_default();
            if let Some(g) = super::gaming::scan_once(&gaming) {
                let resume_after = Duration::from_secs_f64(gaming.resume_after_s.clamp(0.0, 3600.0));
                if let Some(super::gaming::GateChange::Paused(g)) =
                    self.gate.update(Some(g), resume_after, Instant::now())
                {
                    self.event("workload.mining.pause", format!("Mining paused: {g} is running"));
                }
            }
        }
        if self.gate.paused() {
            // A game runs: Mining is on, the miners wait.
            self.on = true;
            return Ok(());
        }
        let mut first_err = None;
        let mut any = false;
        for i in 0..2 {
            if !Self::ready(self.lanes()[i]) {
                continue;
            }
            match self.start_lane(i, lease) {
                Ok(()) => any = true,
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
        let r = match (any, first_err) {
            (true, _) => Ok(()),
            (false, Some(e)) => Err(e),
            (false, None) => self.main.start(1.0, lease),
        };
        if r.is_ok() {
            self.on = true;
            self.was_started = [self.main.started(), self.cpu.started()];
        }
        r
    }

    fn set_intensity(&mut self, _intensity: f64) {}

    fn renew(&mut self, until: Instant) {
        self.lease = Some(until);
        self.main.renew(until);
        self.cpu.renew(until);
    }

    fn stop(&mut self) {
        self.lease = None;
        self.on = false;
        self.retry_at = [None; 2];
        self.attempts = [0; 2];
        self.last_error = [None, None];
        self.was_started = [false; 2];
        self.main.stop();
        self.cpu.stop();
    }

    fn running(&self) -> bool {
        self.lanes().iter().any(|w| w.running())
    }

    fn started(&self) -> bool {
        // On, but waiting for a game to close or for a restart: still
        // started, so the manager keeps the mode and renews the lease.
        self.on || self.lanes().iter().any(|w| w.started())
    }

    fn effective(&self) -> f64 {
        if self.running() {
            1.0
        } else {
            0.0
        }
    }

    fn poll(&mut self) {
        *self.ctx.lock().unwrap_or_else(|e| e.into_inner()) = (self.source)();
        self.main.poll();
        self.cpu.poll();
        // Mining is on: start a lane that became ready, whose profile
        // changed, or whose miner quit (with growing waits); pause for games.
        self.supervise(Instant::now());
        let cpu_on = self.ctx.lock().map(|c| c.mining.cpu_lane.enabled).unwrap_or(false);
        let cpu_state = cpu_on.then(|| Box::new(self.cpu.handle().lock().unwrap_or_else(|e| e.into_inner()).clone()));
        let now = Instant::now();
        let resume_after = self.ctx.lock().map(|c| c.mining.gaming.resume_after_s).unwrap_or(60.0);
        let paused = (self.on && self.gate.paused()).then(|| GamePaused {
            game: self.games.game().or_else(|| self.gate.game().map(str::to_string)),
            resume_in_s: self.gate.resume_in(Duration::from_secs_f64(resume_after.clamp(0.0, 3600.0)), now),
        });
        let restart = (0..2).find_map(|i| {
            let at = self.retry_at[i]?;
            (self.on && !self.lanes()[i].started()).then(|| RestartInfo {
                reason: self.last_error[i].clone().unwrap_or_else(|| "stopped by itself".into()),
                in_s: at.saturating_duration_since(now).as_secs_f64(),
                attempt: self.attempts[i],
            })
        });
        let mut st = self.main.handle().lock().unwrap_or_else(|e| e.into_inner()).clone();
        st.cpu_lane = cpu_state;
        st.paused = paused;
        st.restart = restart;
        *self.main.handle().lock().unwrap_or_else(|e| e.into_inner()) = st;
    }

    fn take_events(&mut self) -> Vec<WorkloadEvent> {
        let mut e = std::mem::take(&mut self.events);
        e.extend(self.main.take_events());
        e.extend(self.cpu.take_events());
        e
    }

    fn stats(&self) -> Vec<WorkStat> {
        let mut out = self.main.stats();
        out.extend(self.cpu.stats().into_iter().map(|s| WorkStat {
            id: format!("cpu_{}", s.id),
            label: format!("CPU {}", s.label.to_lowercase()),
            ..s
        }));
        out
    }

    fn adjustable(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/miners").join(name);
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
    }

    fn cfg(miner: MinerKind) -> MinerProfile {
        MinerProfile {
            miner,
            binary: Some(PathBuf::from("miner.exe")),
            algorithm: "ALGO".into(),
            pool: "stratum+tcp://pool.example:1234".into(),
            wallet: "WALLETADDR123".into(),
            worker: "rig1".into(),
            password: String::new(),
            api_port: Some(4000),
            id: "p1".into(),
            ..Default::default()
        }
    }

    /// A workload that sees just this profile, selected.
    fn single(p: MinerProfile) -> MinerWorkload {
        let ctx = MiningContext {
            mining: MiningConfig { selected: Some(p.id.clone()), profiles: vec![p], ..Default::default() },
            price_per_kwh: 5.5,
            currency: "CZK".into(),
        };
        MinerWorkload::new(Box::new(move || ctx.clone()))
    }

    #[test]
    fn a_wallet_typed_into_the_extra_arguments_is_masked_too() {
        let p = MinerProfile {
            wallet: "WALLETADDR123".into(),
            extra_args: ["--user", "OTHERWALLET456", "--wallet=EQUALSWALLET789", "-uSHORTWALLET012", "--threads", "4"]
                .map(String::from)
                .to_vec(),
            ..Default::default()
        };
        let glued = MinerProfile { extra_args: vec!["--user=GLUEDWALLET345.rig1:hunter22".into()], ..p.clone() };

        let line = mask("login failed for OTHERWALLET456 (WALLETADDR123), --threads 4", &p.secrets());
        let flags = mask("EQUALSWALLET789 SHORTWALLET012 --wallet -u --threads", &p.secrets());
        let worker = mask("GLUEDWALLET345.rig1 with hunter22", &glued.secrets());

        assert_eq!(line, format!("login failed for {REDACTED} ({REDACTED}), --threads 4"));
        assert_eq!(flags, format!("{REDACTED} {REDACTED} --wallet -u --threads"));
        assert_eq!(worker, format!("{REDACTED}.rig1 with {REDACTED}"));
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
        assert!(MinerProfile::default().validate().is_err(), "needs an id");
        assert!(MiningConfig::default().validate().is_ok());
        let two =
            MiningConfig { profiles: vec![cfg(MinerKind::Xmrig), cfg(MinerKind::SrbMiner)], ..Default::default() };
        assert!(two.validate().unwrap_err().contains("two mining profiles"));
    }

    #[test]
    fn unconfigured_is_unavailable_and_looks_like_a_placeholder() {
        let w = MinerWorkload::new(Box::new(MiningContext::default));
        assert_eq!(w.kind(), WorkloadKind::NotBuilt);
        assert!(!w.availability().is_available());
        let mut c = cfg(MinerKind::SrbMiner);
        c.wallet.clear();
        let w = single(c);
        assert_eq!(w.kind(), WorkloadKind::Miner);
        assert!(
            matches!(w.availability(), Availability::Unavailable { reason, .. } if reason.ends_with("no wallet set"))
        );
    }

    #[test]
    fn missing_binary_is_reported_after_poll() {
        let c = MinerProfile { binary: Some(PathBuf::from("/definitely/not/here/miner")), ..cfg(MinerKind::SrbMiner) };
        let mut w = single(c);
        w.poll();
        assert!(matches!(w.availability(), Availability::Unavailable { reason, .. } if reason.contains("not found")));
        assert!(w.start(1.0, Instant::now() + Duration::from_secs(5)).is_err());
        assert!(!w.started());
    }

    #[test]
    fn earnings_script_path_stays_on_this_machine() {
        let script = Revenue::Script { command: PathBuf::from("C:/me/earn.ps1"), args: vec!["--coin".into()] };
        let p = MinerProfile { revenue: script.clone(), ..cfg(MinerKind::SrbMiner) };
        let mut seen = p.redacted();
        assert!(!format!("{seen:?}").contains("earn.ps1"));
        seen.keep_secrets_from(&p);
        assert_eq!(seen.revenue, script);
        let mut forged = p.redacted();
        forged.keep_secrets_from(&cfg(MinerKind::SrbMiner));
        assert_eq!(forged.revenue, Revenue::None, "a placeholder never becomes a command");
    }

    #[test]
    fn mining_status_hides_games_and_accounts_for_the_network() {
        let account = || profit::KryptexAccount {
            workers: vec![],
            unpaid: Some(1.5),
            paid: None,
            reward_week: None,
            reward_month: None,
        };
        let profile = || ProfileState {
            id: "k".into(),
            name: "Kryptex".into(),
            ready: true,
            reason: None,
            estimate: Default::default(),
            account: Some(account()),
        };
        let cpu = MiningState { profiles: vec![profile()], ..Default::default() };
        let mut st = MiningState {
            profiles: vec![profile()],
            paused: Some(GamePaused { game: Some("secret-game.exe".into()), resume_in_s: None }),
            cpu_lane: Some(Box::new(cpu)),
            ..Default::default()
        };
        st.redact_for_network();
        let text = serde_json::to_string(&st).unwrap();
        assert!(!text.contains("secret-game") && !text.contains("unpaid"), "{text}");
        assert!(st.paused.is_some(), "that mining waits may be seen");
    }

    #[test]
    fn the_cpu_lane_takes_the_cpu_only_profiles() {
        let gpu = MinerProfile { id: "gpu".into(), ..cfg(MinerKind::SrbMiner) };
        let cpu = MinerProfile { id: "cpu".into(), ..cfg(MinerKind::Xmrig) };
        let both = MinerProfile { id: "both".into(), custom_heats: CustomHeats::Both, ..cfg(MinerKind::Custom) };
        let mut m = MiningConfig {
            profiles: vec![gpu, cpu, both],
            selected: Some("gpu".into()),
            cpu_lane: CpuLane { enabled: false, switching: Switching::Auto, selected: Some("cpu".into()) },
            ..Default::default()
        };
        let ids = |c: &MiningConfig| c.profiles.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&m.lane(Lane::Main)), ["gpu", "cpu", "both"], "lane off: one miner, as before");
        assert!(m.lane(Lane::Cpu).profiles.is_empty());
        m.cpu_lane.enabled = true;
        assert_eq!(ids(&m.lane(Lane::Main)), ["gpu", "both"]);
        let c = m.lane(Lane::Cpu);
        assert_eq!(ids(&c), ["cpu"]);
        assert_eq!((c.switching, c.selected.as_deref()), (Switching::Auto, Some("cpu")));
    }

    #[test]
    fn custom_miner_fills_its_command_line() {
        let p = MinerProfile {
            extra_args: vec!["-o".into(), "{pool}".into(), "-u".into(), "{wallet}.{worker}".into(), "--fixed".into()],
            custom_heats: CustomHeats::Both,
            ..cfg(MinerKind::Custom)
        };
        assert_eq!(p.args(), ["-o", "stratum+tcp://pool.example:1234", "-u", "WALLETADDR123.rig1", "--fixed"]);
        assert_eq!(p.missing(), None, "pool and wallet may live in the command line");
        assert_eq!(p.heats(), &[DeviceKind::Gpu, DeviceKind::Cpu]);
        assert_eq!(p.api_kind(), MinerKind::None, "no API unless the user names one");
        let like = MinerProfile { api_like: MinerKind::Xmrig, api_port: None, ..p.clone() };
        assert_eq!((like.api_kind(), like.api_port()), (MinerKind::Xmrig, 44_104));
        let empty = MinerProfile { extra_args: vec![], ..p };
        assert_eq!(empty.missing().map(|m| m.0), Some("no command line set"));
    }

    #[test]
    fn heats_follow_the_miner() {
        assert_eq!(single(cfg(MinerKind::Xmrig)).heats(), &[DeviceKind::Cpu]);
        assert_eq!(single(cfg(MinerKind::LolMiner)).heats(), &[DeviceKind::Gpu]);
    }

    #[test]
    fn old_single_miner_config_becomes_a_profile() {
        let old = r#"{"miner":"srb_miner","binary":"m.exe","algorithm":"pearlhash","pool":"p:1","wallet":"W","worker":"rig"}"#;
        let c: MiningConfig = serde_json::from_str(old).unwrap();
        assert_eq!(c.profiles.len(), 1);
        assert_eq!((c.profiles[0].id.as_str(), c.profiles[0].wallet.as_str()), ("miner-1", "W"));
        c.validate().unwrap();
        // New layout round-trips; empty means no profiles.
        let back: MiningConfig = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
        assert!(serde_json::from_str::<MiningConfig>("{}").unwrap().profiles.is_empty());
    }

    #[test]
    fn redacted_profiles_keep_secrets_by_id() {
        let mut a = cfg(MinerKind::SrbMiner);
        a.password = "pw1".into();
        let real = MiningConfig { profiles: vec![a], ..Default::default() };
        let mut sent = real.redacted();
        assert!(!serde_json::to_string(&sent).unwrap().contains("WALLETADDR123"));
        // A new profile that copies the placeholder doesn't get anyone's wallet.
        let mut b = sent.profiles[0].clone();
        b.id = "p2".into();
        sent.profiles.push(b);
        sent.keep_secrets_from(&real);
        assert_eq!(sent.profiles[0], real.profiles[0]);
        assert!(sent.profiles[1].wallet.is_empty() && sent.profiles[1].binary.is_none());
    }

    /// Two ready profiles (the binary just has to exist).
    fn two_profiles(a_per_day: f64, b_per_day: f64, switching: Switching) -> MiningContext {
        let exe = std::env::current_exe().unwrap();
        let p = |id: &str, per_day: f64| MinerProfile {
            id: id.into(),
            name: id.to_uppercase(),
            binary: Some(exe.clone()),
            revenue: Revenue::Fixed { per_day },
            power_w: Some(100.0),
            ..cfg(MinerKind::SrbMiner)
        };
        MiningContext {
            mining: MiningConfig {
                profiles: vec![p("a", a_per_day), p("b", b_per_day)],
                switching,
                selected: Some("a".into()),
                ..Default::default()
            },
            price_per_kwh: 5.5,
            currency: "CZK".into(),
        }
    }

    #[test]
    fn auto_picks_the_most_profitable_and_manual_overrides() {
        let ctx = Arc::new(Mutex::new(two_profiles(20.0, 30.0, Switching::Auto)));
        let src = Arc::clone(&ctx);
        let mut w = MinerWorkload::new(Box::new(move || src.lock().unwrap().clone()));
        w.poll();
        let st = w.handle().lock().unwrap().clone();
        assert_eq!(st.active.as_deref(), Some("b"));
        let b = st.profiles.iter().find(|p| p.id == "b").unwrap();
        assert!((b.estimate.profit_day.unwrap() - (30.0 - 13.2)).abs() < 1e-9);
        assert!(w.label().starts_with('B'));
        assert!(w.take_events().is_empty(), "first pick is not a switch");
        // a becomes much better, but the 30 minutes haven't passed.
        ctx.lock().unwrap().mining.profiles[0].revenue = Revenue::Fixed { per_day: 60.0 };
        w.poll();
        assert_eq!(w.handle().lock().unwrap().active.as_deref(), Some("b"));
        // Manual override: a at once, with a logged switch.
        ctx.lock().unwrap().mining.switching = Switching::Manual;
        w.poll();
        assert_eq!(w.handle().lock().unwrap().active.as_deref(), Some("a"));
        let ev = w.take_events();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].kind, "workload.mining.switch");
        assert!(!ev[0].message.contains("WALLETADDR123") && !ev[0].data.to_string().contains("WALLETADDR123"));
    }

    #[test]
    fn kryptex_and_unmineable_get_the_worker_in_the_login() {
        let mut p = cfg(MinerKind::SrbMiner);
        p.pool = "stratum+tcp://prl-eu.kryptex.network:7048".into();
        p.wallet = "krxABC123".into();
        p.worker = "pc".into();
        assert_eq!(p.login(), "krxABC123.pc");
        let a = p.args();
        let i = a.iter().position(|x| x == "--wallet").unwrap();
        assert_eq!(a[i + 1], "krxABC123.pc");
        // Already named in the login: left alone.
        p.wallet = "krxABC123.rig".into();
        assert_eq!(p.login(), "krxABC123.rig");
        p.pool = "stratum+tcp://pearlpow.unmineable.com:3333".into();
        p.wallet = "BTC:bc1qxyz#abcd-1234".into();
        assert_eq!(p.login(), "BTC:bc1qxyz.pc#abcd-1234");
        // Other pools: the worker goes in its own flag.
        p.pool = "stratum+tcp://de.pearl.herominers.com:1200".into();
        p.wallet = "prl1abc".into();
        assert_eq!(p.login(), "prl1abc");
        // lolMiner doesn't add a second worker.
        let mut l = cfg(MinerKind::LolMiner);
        l.pool = "prl.kryptex.network:7048".into();
        l.wallet = "krxABC123".into();
        l.worker = "pc".into();
        assert!(l.args().contains(&"krxABC123.pc".to_string()));
    }

    /// A custom "miner" that is a shell command, as one mining workload.
    fn shell_mining(script: &str, gaming: super::super::gaming::GamePause) -> MiningWorkload {
        #[cfg(windows)]
        let (bin, args) = (
            PathBuf::from(std::env::var("SystemRoot").unwrap_or("C:\\Windows".into())).join("System32\\cmd.exe"),
            vec!["/C".to_string(), script.to_string()],
        );
        #[cfg(unix)]
        let (bin, args) = (PathBuf::from("/bin/sh"), vec!["-c".to_string(), script.to_string()]);
        let p = MinerProfile {
            id: "sh".into(),
            miner: MinerKind::Custom,
            binary: Some(bin),
            extra_args: args,
            ..Default::default()
        };
        let ctx = MiningContext {
            mining: MiningConfig { selected: Some("sh".into()), profiles: vec![p], gaming, ..Default::default() },
            price_per_kwh: 5.5,
            currency: "CZK".into(),
        };
        MiningWorkload::new(Box::new(move || ctx.clone()))
    }

    fn no_games() -> super::super::gaming::GamePause {
        super::super::gaming::GamePause { enabled: false, ..Default::default() }
    }

    #[test]
    fn a_miner_that_quits_is_started_again_not_failed() {
        let mut w = shell_mining("exit 3", no_games());
        w.poll();
        let lease = Instant::now() + Duration::from_secs(60);
        w.start(1.0, lease).unwrap();
        let t = Instant::now();
        while w.lanes()[0].started() {
            assert!(t.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(50));
        }
        w.renew(Instant::now() + Duration::from_secs(60));
        w.poll();
        assert!(w.started(), "mining stays on");
        assert!(!w.running());
        let ev = w.take_events();
        assert!(ev.iter().any(|e| e.kind == "workload.mining.restart"), "{ev:?}");
        let st = w.handle().lock().unwrap().clone();
        let r = st.restart.expect("restart shown");
        assert_eq!(r.attempt, 1);
        assert!((25.0..=30.0).contains(&r.in_s), "{}", r.in_s);
        // Off clears it all.
        w.stop();
        assert!(!w.started());
        w.poll();
        assert!(w.handle().lock().unwrap().restart.is_none());
    }

    #[test]
    fn backoff_grows_and_caps() {
        let s: Vec<u64> = (1..=8).map(|a| backoff(a).as_secs()).collect();
        assert_eq!(s, [30, 60, 120, 240, 480, 600, 600, 600]);
    }

    #[test]
    fn a_game_pauses_mining_and_it_resumes_after() {
        // "The game" is this very test program, found like any other.
        let me = std::env::current_exe().unwrap();
        let name = me.file_name().unwrap().to_string_lossy().to_string();
        let gaming = super::super::gaming::GamePause {
            programs: vec![name.clone()],
            detect_libraries: false,
            resume_after_s: 0.0,
            ..Default::default()
        };
        #[cfg(windows)]
        let long = "ping -n 30 127.0.0.1 >NUL";
        #[cfg(unix)]
        let long = "sleep 30";
        let mut w = shell_mining(long, gaming.clone());
        w.poll();
        // The game already runs: Mining turns on, but no miner starts.
        w.start(1.0, Instant::now() + Duration::from_secs(60)).unwrap();
        assert!(!w.lanes()[0].started(), "no miner during a game");
        w.renew(Instant::now() + Duration::from_secs(60));
        w.poll();
        assert!(w.started() && !w.running(), "on, waiting for the game");
        let st = w.handle().lock().unwrap().clone();
        assert_eq!(st.paused.unwrap().game.as_deref(), Some(name.as_str()));
        assert!(w.take_events().iter().any(|e| e.kind == "workload.mining.pause"));
        // While paused, (re)starting mining starts no miner.
        w.start(1.0, Instant::now() + Duration::from_secs(60)).unwrap();
        assert!(!w.lanes()[0].started());
        // The "game" leaves the list: mining resumes by itself.
        let base = w.ctx.lock().unwrap().mining.clone();
        w.ctx_override(MiningConfig { gaming: super::super::gaming::GamePause { programs: vec![], ..gaming }, ..base });
        let t = Instant::now();
        while !w.lanes()[0].started() {
            assert!(t.elapsed() < Duration::from_secs(10), "not resumed");
            std::thread::sleep(Duration::from_millis(100));
            w.renew(Instant::now() + Duration::from_secs(60));
            w.poll();
        }
        assert!(w.take_events().iter().any(|e| e.kind == "workload.mining.resume"));
        w.stop();
    }

    #[test]
    fn a_vanished_binary_points_at_the_antivirus() {
        let dir = std::env::temp_dir().join(format!("hh-vanish-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("miner.exe");
        std::fs::write(&bin, b"x").unwrap();
        let mut w = single(MinerProfile { binary: Some(bin.clone()), ..cfg(MinerKind::SrbMiner) });
        w.poll();
        assert!(w.availability().is_available());
        std::fs::remove_file(&bin).unwrap();
        w.binary_ok.clear();
        w.poll();
        match w.availability() {
            Availability::Unavailable { reason, hint } => {
                assert!(reason.contains("quarantined"), "{reason}");
                assert!(hint.unwrap().contains("Protection history"));
            }
            a => panic!("{a:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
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
        let mut w = single(cfg(MinerKind::Xmrig));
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
        let mut w = single(cfg(MinerKind::Xmrig));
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
        let mut w = single(cfg(MinerKind::Xmrig));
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
