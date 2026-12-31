//! The miner setup: kinds, presets, profiles and how they are saved.

use super::*;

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

    /// The copy other machines may see: no wallet (also not one
    /// typed into the pool address), no password, no binary path.
    pub fn redacted(&self) -> MinerProfile {
        let hide = |s: &str| if s.is_empty() { String::new() } else { REDACTED.to_string() };
        MinerProfile {
            wallet: hide(&self.wallet),
            password: hide(&self.password),
            pool: public_pool(&self.pool),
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
        if self.pool.contains(REDACTED) {
            self.pool = current.pool.clone();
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

    /// Whether `other` would start the same process as this profile.
    pub(super) fn starts_like(&self, other: &Self) -> bool {
        let started_with = |p: &Self| (p.id.clone(), p.miner, p.binary.clone(), p.args(), p.api_port(), p.api_kind());

        started_with(self) == started_with(other)
    }

    /// Whether what was measured on `other` holds for this profile too.
    pub(super) fn mines_like(&self, other: &Self) -> bool {
        let speed_from = |p: &Self| (p.id.clone(), p.miner, p.algorithm_or_default().to_string(), p.extra_args.clone());

        speed_from(self) == speed_from(other)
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
        if self.name.chars().count() > 80 {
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
    pub(super) fn missing(&self) -> Option<(&'static str, &'static str)> {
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

    pub(super) fn algorithm_or_default(&self) -> &str {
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

    /// The miner's command line (contains the wallet: never log it).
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
    /// arguments that isn't a flag or in the pool address besides the host: a
    /// wallet may be typed there too, and the miner's last output line travels
    /// on (events, other machines).
    pub(super) fn secrets(&self) -> Vec<String> {
        let typed = self.extra_args.iter().filter(|a| !a.contains('{')).flat_map(|a| typed_values(a));
        let (_, login, _, path) = pool_parts(&self.pool);
        let in_pool = [login, path].into_iter().flat_map(typed_values);

        [&self.wallet, &self.password]
            .into_iter()
            .filter(|s| s.len() >= 3)
            .cloned()
            .chain(typed)
            .chain(in_pool)
            .collect()
    }
}

/// A pool address as (scheme, login, host and port, path); what isn't there is empty.
fn pool_parts(pool: &str) -> (&str, &str, &str, &str) {
    let (scheme, rest) = pool.split_once("://").unwrap_or(("", pool));
    let (login, rest) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (host, path) = rest.split_once(['/', '?', '#']).unwrap_or((rest, ""));

    (scheme, login, host, path)
}

/// The address without a login or a path, where some pools want the wallet.
fn public_pool(pool: &str) -> String {
    let (scheme, login, host, path) = pool_parts(pool);
    let scheme = if scheme.is_empty() { String::new() } else { format!("{scheme}://") };
    let login = if login.is_empty() { String::new() } else { format!("{REDACTED}@") };
    let path = if path.is_empty() { String::new() } else { format!("/{REDACTED}") };

    format!("{scheme}{login}{host}{path}")
}

/// The long values in one extra argument, without the flag they belong to:
/// `ADDRESS`, `--wallet=ADDRESS`, `-uADDRESS`, `ADDRESS.worker`, `ADDRESS:x`.
pub(super) fn typed_values(arg: &str) -> impl Iterator<Item = String> + '_ {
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

impl PriceFeedConfig {
    /// The minutes `refresh_min` may be set to.
    pub const REFRESH_MIN: std::ops::RangeInclusive<f64> = 2.0..=1440.0;

    /// How often to fetch, kept within [`Self::REFRESH_MIN`].
    pub fn refresh(&self) -> Duration {
        let (lo, hi) = (*Self::REFRESH_MIN.start(), *Self::REFRESH_MIN.end());
        let min = if self.refresh_min.is_finite() { self.refresh_min.clamp(lo, hi) } else { lo };
        Duration::from_secs_f64(min * 60.0)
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
    pub gaming: crate::workload::gaming::GamePause,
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
pub(super) struct MiningConfigFile {
    profiles: Vec<MinerProfile>,
    switching: Switching,
    selected: Option<String>,
    auto: AutoSwitch,
    prices: PriceFeedConfig,
    cpu_lane: CpuLane,
    gaming: crate::workload::gaming::GamePause,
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
        let gaming = crate::workload::gaming::GamePause {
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
        if !(self.prices.refresh_min.is_finite() && PriceFeedConfig::REFRESH_MIN.contains(&self.prices.refresh_min)) {
            return Err("price refresh must be 2–1440 minutes".into());
        }
        Ok(())
    }
}
