//! What each mining profile earns right now, and when to switch between them.
//!
//! Prices come only from public APIs and only when the user turns the price
//! feed on (`workload.mining.prices.enabled`). The feed runs on its own
//! thread with long intervals and a cache, never on the engine tick, and
//! sends nothing about this machine: plain GETs of public price lists.

use super::miner::{AutoSwitch, MiningConfig};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Where a profile's earnings estimate comes from.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum Revenue {
    /// No estimate: the profile only runs when chosen by hand (or when
    /// nothing else has one).
    #[default]
    None,
    /// NiceHash buys the hashpower and pays BTC.
    #[serde(rename = "nicehash")]
    NiceHash { algorithm: String },
    /// zpool auto-exchanges to BTC.
    Zpool { algorithm: String },
    /// A Kryptex PPS+ pool (e.g. `prl`): the pool's network hashrate, block
    /// time and reward, its fee, and the coin's CoinGecko price. Kryptex
    /// can convert the coin to BTC; the value is the same either way.
    Kryptex {
        /// Kryptex's ticker, e.g. `prl`.
        coin: String,
        /// CoinGecko id, e.g. `pearl-2`.
        price_id: String,
        /// The miner's own dev fee, % (SRBMiner: 2 on pearlhash).
        #[serde(default)]
        miner_fee_pct: f64,
    },
    /// Entered by hand, e.g. from hashrate.no: the profile's revenue per
    /// day in the electricity currency.
    Fixed { per_day: f64 },
    /// A program of the user's that prints the revenue per day in the
    /// electricity currency (first number on stdout). It gets
    /// `HASHHEATER_HASHRATE_HS`, `HASHHEATER_POWER_W`, `HASHHEATER_CURRENCY`
    /// and `HASHHEATER_ALGORITHM` in its environment. Set up only on this
    /// machine; other devices see the path hidden.
    Script {
        command: std::path::PathBuf,
        #[serde(default)]
        args: Vec<String>,
    },
}

impl Revenue {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Revenue::None => Ok(()),
            Revenue::NiceHash { algorithm } | Revenue::Zpool { algorithm } => {
                if algorithm.is_empty()
                    || algorithm.len() > 40
                    || !algorithm.chars().all(|c| c.is_ascii_alphanumeric() || "-_/".contains(c))
                {
                    Err("revenue algorithm must be a name like kawpow".into())
                } else {
                    Ok(())
                }
            }
            Revenue::Kryptex { coin, price_id, miner_fee_pct } => {
                let ok = |s: &str, max: usize| {
                    !s.is_empty()
                        && s.len() <= max
                        && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                };
                if !ok(coin, 12) {
                    Err("Kryptex coin must be a ticker like prl".into())
                } else if !ok(price_id, 64) {
                    Err("CoinGecko id must look like pearl-2".into())
                } else if !(miner_fee_pct.is_finite() && (0.0..=20.0).contains(miner_fee_pct)) {
                    Err("miner dev fee must be 0–20 %".into())
                } else {
                    Ok(())
                }
            }
            Revenue::Fixed { per_day } => {
                if per_day.is_finite() && (0.0..=1e7).contains(per_day) {
                    Ok(())
                } else {
                    Err("fixed revenue must be 0 or more per day".into())
                }
            }
            Revenue::Script { command, args } => {
                if command.as_os_str().is_empty() || command.as_os_str().len() > 1000 {
                    Err("enter the earnings script's path".into())
                } else if args.len() > 16 || args.iter().any(|a| a.len() > 300 || a.chars().any(char::is_control)) {
                    Err("too many or too long earnings script arguments".into())
                } else {
                    Ok(())
                }
            }
        }
    }

    fn pool(&self) -> Option<(Pool, &str)> {
        match self {
            Revenue::NiceHash { algorithm } => Some((Pool::NiceHash, algorithm)),
            Revenue::Zpool { algorithm } => Some((Pool::Zpool, algorithm)),
            _ => None,
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Revenue::None => "none",
            Revenue::NiceHash { .. } => "nicehash",
            Revenue::Zpool { .. } => "zpool",
            Revenue::Kryptex { .. } => "kryptex",
            Revenue::Fixed { .. } => "fixed",
            Revenue::Script { .. } => "script",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pool {
    NiceHash,
    Zpool,
}

/// Algorithm names compare without case and separators (`KAWPOW` = `kawpow`).
fn norm(a: &str) -> String {
    a.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect()
}

/// The latest prices, cached.
#[derive(Debug, Clone, Default)]
pub struct Quotes {
    /// When the last fetch succeeded (at least partly).
    pub fetched: Option<Instant>,
    /// 1 BTC in the electricity currency.
    pub btc_price: Option<f64>,
    /// BTC per (H/s) per day, by pool and normalised algorithm name.
    pub rates: Vec<(Pool, String, f64)>,
    /// Kryptex pools by coin ticker.
    pub kryptex: Vec<(String, KryptexPool)>,
    /// Coin prices in the electricity currency, by CoinGecko id.
    pub coin_prices: Vec<(String, f64)>,
    /// Kryptex accounts' workers and balances by (coin, account), when asked
    /// for. Two requests: one can fail without the other.
    workers: Vec<(String, String, Vec<KryptexWorker>)>,
    payouts: Vec<(String, String, KryptexPayouts)>,
    pub error: Option<String>,
    /// When each source (see [`source`]) last answered.
    arrived: BTreeMap<String, Instant>,
}

/// Names of the sources: each fails, and runs out, on its own.
mod source {
    use super::{KryptexPayouts, KryptexPool, KryptexWorker, Pool};

    pub const BTC: &str = "btc";

    pub fn rate(r: &(Pool, String, f64)) -> String {
        format!("{:?}", r.0)
    }
    pub fn pool(p: &(String, KryptexPool)) -> String {
        format!("pool/{}", p.0)
    }
    pub fn coin(c: &(String, f64)) -> String {
        format!("coin/{}", c.0)
    }
    pub fn workers(a: &(String, String, Vec<KryptexWorker>)) -> String {
        format!("workers/{}/{}", a.0, a.1)
    }
    pub fn payouts(a: &(String, String, KryptexPayouts)) -> String {
        format!("payouts/{}/{}", a.0, a.1)
    }
}

impl Quotes {
    /// Everything in here has just arrived.
    fn arrived_at(mut self, now: Instant) -> Quotes {
        let mut names: Vec<String> = self.rates.iter().map(source::rate).collect();
        names.extend(self.kryptex.iter().map(source::pool));
        names.extend(self.coin_prices.iter().map(source::coin));
        names.extend(self.workers.iter().map(source::workers));
        names.extend(self.payouts.iter().map(source::payouts));
        names.extend(self.btc_price.map(|_| source::BTC.to_string()));
        self.arrived = names.into_iter().map(|name| (name, now)).collect();

        self
    }

    /// These, with what is missing taken from the last ones: one failed
    /// request must not make a profile look worthless. What a source said
    /// goes after three missed refreshes.
    fn or_last(mut self, mut last: Quotes, now: Instant, wanted: &Wanted) -> Quotes {
        let fresh = |t: &Instant| now.saturating_duration_since(*t) <= wanted.refresh * 3;
        last.arrived.retain(|_, t| fresh(t));
        let known = &last.arrived;
        let asked = |coin: &str, account: &str| wanted.accounts.iter().any(|w| w.0 == coin && w.1 == account);
        last.workers.retain(|(coin, account, _)| asked(coin, account));
        last.payouts.retain(|(coin, account, _)| asked(coin, account));

        fill(&mut self.rates, last.rates, known, source::rate);
        fill(&mut self.kryptex, last.kryptex, known, source::pool);
        fill(&mut self.coin_prices, last.coin_prices, known, source::coin);
        fill(&mut self.workers, last.workers, known, source::workers);
        fill(&mut self.payouts, last.payouts, known, source::payouts);
        self.btc_price = self.btc_price.or(last.btc_price.filter(|_| known.contains_key(source::BTC)));
        self.fetched = self.fetched.or(last.fetched.filter(fresh));
        last.arrived.append(&mut self.arrived);
        self.arrived = last.arrived;

        self
    }

    /// What is known about a Kryptex account.
    pub fn account(&self, coin: &str, account: &str) -> Option<KryptexAccount> {
        let workers = self.workers.iter().find(|(c, a, _)| c == coin && a == account).map(|w| w.2.clone());
        let payouts = self.payouts.iter().find(|(c, a, _)| c == coin && a == account).map(|p| p.2.clone());
        if workers.is_none() && payouts.is_none() {
            return None;
        }

        Some(KryptexAccount { workers: workers.unwrap_or_default(), payouts: payouts.unwrap_or_default() })
    }

    pub fn rate(&self, pool: Pool, algorithm: &str) -> Option<f64> {
        let a = norm(algorithm);
        self.rates.iter().find(|(p, n, _)| *p == pool && *n == a).map(|(_, _, r)| *r)
    }
}

/// Add what the `known` sources said last where `now` has nothing from them.
fn fill<T>(now: &mut Vec<T>, last: Vec<T>, known: &BTreeMap<String, Instant>, source: impl Fn(&T) -> String) {
    let has: Vec<String> = now.iter().map(&source).collect();
    now.extend(last.into_iter().filter(|l| {
        let s = source(l);
        known.contains_key(&s) && !has.contains(&s)
    }));
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())).filter(|x| x.is_finite())
}

/// NiceHash `public/simplemultialgo/info`: per algorithm `paying`, where
/// BTC/day = paying × H/s × 1e-8. Checked against NiceHash's own calculator:
/// its RTX 5070 entry (`paying` 3e-6 BTC/day) equals AUTOLYKOS's `paying`
/// × its 170 MH/s × 1e-8 (fixture `nicehash-device-rtx5070.json`).
pub fn parse_nicehash(info: &Value) -> Vec<(String, f64)> {
    info["miningAlgorithms"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| Some((norm(a["algorithm"].as_str()?), num(&a["paying"])? * 1e-8)))
        .filter(|(_, r)| *r >= 0.0)
        .collect()
}

/// zpool (yiimp) `api/status`: per algorithm
/// `estimate_current` / `estimate_last24h` in BTC per day for
/// `mbtc_mh_factor` MH/s, already net of the pool fee (yiimp's
/// ApiController; `actual_last24h` is in mBTC).
/// BTC/(H/s)/day = estimate / (factor · 1e6). Cross-checked:
/// zpool's KAWPOW and SHA256 figures match NiceHash's within ~30 %.
pub fn parse_yiimp(status: &Value, use_24h: bool) -> Vec<(String, f64)> {
    status
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, a)| {
            let est = if use_24h {
                num(&a["estimate_last24h"]).or_else(|| num(&a["estimate_current"]))
            } else {
                num(&a["estimate_current"])
            }?;
            let factor = num(&a["mbtc_mh_factor"]).filter(|f| *f > 0.0)?;
            let name = a["name"].as_str().unwrap_or(key);
            Some((norm(name), est / (factor * 1e6)))
        })
        .filter(|(_, r)| *r >= 0.0)
        .collect()
}

/// CoinGecko `simple/price?ids=bitcoin&vs_currencies=czk` → `{"bitcoin":{"czk":…}}`.
pub fn parse_coingecko(v: &Value, currency: &str) -> Option<f64> {
    parse_coingecko_id(v, "bitcoin", currency)
}

/// The price of any CoinGecko id from a `simple/price` answer.
pub fn parse_coingecko_id(v: &Value, id: &str, currency: &str) -> Option<f64> {
    num(&v[id][currency.to_ascii_lowercase()]).filter(|p| *p > 0.0)
}

/// What a Kryptex pool says about its coin (`/{coin}/api/v1/pool/info`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct KryptexPool {
    /// The coin's whole network, H/s.
    pub net_hashrate: f64,
    /// Seconds per block.
    pub block_time: f64,
    /// Coins per block.
    pub block_reward: f64,
    /// PPS+ fee, 0–1.
    pub fee: f64,
}

pub fn parse_kryptex_pool(v: &Value) -> Option<KryptexPool> {
    let p = KryptexPool {
        net_hashrate: num(&v["net_hashrate"]).filter(|x| *x > 0.0)?,
        block_time: num(&v["block_time"]).filter(|x| *x > 0.0)?,
        block_reward: num(&v["block_reward"]).filter(|x| *x > 0.0)?,
        fee: num(&v["fee"]).unwrap_or(0.0).clamp(0.0, 0.5),
    };
    Some(p)
}

impl KryptexPool {
    /// Coins per day for `hashrate_hs`: your share of the network × blocks
    /// per day × reward, less the pool fee and the miner's dev fee. Matches
    /// what PPS+ pays on average.
    pub fn coins_per_day(&self, hashrate_hs: f64, miner_fee: f64) -> f64 {
        hashrate_hs * (1.0 - miner_fee) / self.net_hashrate * 86_400.0 / self.block_time
            * self.block_reward
            * (1.0 - self.fee)
    }
}

/// A Kryptex account id from a login (`krx….worker` → `krx…`), only if it
/// looks like one — nothing else is ever sent to Kryptex's account API.
pub fn kryptex_account(login: &str) -> Option<String> {
    let a = login.split('.').next()?.trim().to_ascii_lowercase();
    (a.len() > 3 && a.len() <= 40 && a.starts_with("krx") && a.chars().all(|c| c.is_ascii_alphanumeric())).then_some(a)
}

/// One worker of a Kryptex account (`/{coin}/api/v3/miner/workers/{account}`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KryptexWorker {
    pub worker: String,
    pub online: bool,
    /// Pool-side hashrate over 30 min / 24 h, H/s.
    pub hashrate_30m: Option<f64>,
    pub hashrate_24h: Option<f64>,
    pub valid: u64,
    pub stale: u64,
    pub invalid: u64,
    /// Unix seconds.
    pub last_share: Option<f64>,
}

/// What Kryptex says about the account.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct KryptexAccount {
    pub workers: Vec<KryptexWorker>,
    #[serde(flatten)]
    pub payouts: KryptexPayouts,
}

/// Amounts in the coin.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct KryptexPayouts {
    pub unpaid: Option<f64>,
    pub paid: Option<f64>,
    pub reward_week: Option<f64>,
    pub reward_month: Option<f64>,
}

pub fn parse_kryptex_workers(v: &Value) -> Vec<KryptexWorker> {
    let u = |x: &Value| x.as_u64().or_else(|| num(x).map(|f| f.max(0.0) as u64)).unwrap_or(0);
    v["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| {
            Some(KryptexWorker {
                worker: w["worker"].as_str()?.chars().take(64).collect(),
                online: w["status"].as_str() == Some("online"),
                hashrate_30m: num(&w["avg_hashrate_30m"]),
                hashrate_24h: num(&w["avg_hashrate_24h"]),
                valid: u(&w["valid"]),
                stale: u(&w["stale"]),
                invalid: u(&w["invalid"]),
                last_share: num(&w["last_share"]).map(|ms| ms / 1000.0),
            })
        })
        .collect()
}

pub fn parse_kryptex_payouts(v: &Value) -> KryptexPayouts {
    KryptexPayouts {
        unpaid: num(&v["unpaid"]),
        paid: num(&v["paid"]),
        reward_week: num(&v["reward"]["week"]),
        reward_month: num(&v["reward"]["month"]),
    }
}

pub fn kryptex_workers_url(coin: &str, account: &str) -> String {
    format!("https://pool.kryptex.com/{coin}/api/v3/miner/workers/{account}")
}

pub fn kryptex_payouts_url(coin: &str, account: &str) -> String {
    format!("https://pool.kryptex.com/{coin}/api/v1/miner/payouts/{account}/stats")
}

pub fn kryptex_pool_url(coin: &str) -> String {
    format!("https://pool.kryptex.com/{coin}/api/v1/pool/info")
}

/// What a profile earns per day, in BTC and in the electricity currency.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Estimate {
    /// `nicehash`, `zpool`, `kryptex`, `fixed`, `script` or `none`.
    pub source: &'static str,
    pub hashrate_hs: Option<f64>,
    /// The hashrate was measured from the running miner (else as entered).
    pub hashrate_measured: bool,
    pub power_w: Option<f64>,
    pub revenue_btc_day: Option<f64>,
    /// Coins mined per day (Kryptex pools), before any conversion.
    pub coins_day: Option<f64>,
    pub revenue_day: Option<f64>,
    pub power_cost_day: Option<f64>,
    pub profit_day: Option<f64>,
    /// Why some figure is missing.
    pub note: Option<String>,
}

impl Estimate {
    /// What automatic switching ranks by: profit, or revenue when
    /// electricity is not counted (the heat is wanted anyway).
    pub fn score(&self, subtract_power: bool) -> Option<f64> {
        if subtract_power {
            self.profit_day
        } else {
            self.revenue_day
        }
    }
}

pub fn estimate(
    revenue: &Revenue,
    hashrate_hs: Option<f64>,
    measured: bool,
    power_w: Option<f64>,
    quotes: &Quotes,
    price_per_kwh: f64,
) -> Estimate {
    let mut e =
        Estimate { source: revenue.label(), hashrate_hs, hashrate_measured: measured, power_w, ..Default::default() };
    e.power_cost_day = power_w.map(|w| w / 1000.0 * 24.0 * price_per_kwh);
    match revenue {
        Revenue::None => e.note = Some("no earnings source".into()),
        Revenue::Fixed { per_day } => {
            e.revenue_day = Some(*per_day);
            e.revenue_btc_day = quotes.btc_price.map(|p| per_day / p);
        }
        Revenue::Kryptex { coin, price_id, miner_fee_pct } => {
            let pool = quotes.kryptex.iter().find(|(c, _)| c == coin).map(|(_, p)| *p);
            let price = quotes.coin_prices.iter().find(|(id, _)| id == price_id).map(|(_, p)| *p);
            match (pool, hashrate_hs) {
                (None, _) => e.note = Some("no figures from the Kryptex pool yet".into()),
                (Some(_), None) => e.note = Some("enter the expected hashrate".into()),
                (Some(pool), Some(h)) => {
                    let coins = pool.coins_per_day(h, miner_fee_pct / 100.0);
                    e.coins_day = Some(coins);
                    match price {
                        Some(p) => {
                            e.revenue_day = Some(coins * p);
                            e.revenue_btc_day = quotes.btc_price.map(|b| coins * p / b);
                        }
                        None => e.note = Some(format!("no {price_id} price yet")),
                    }
                }
            }
        }
        // The workload turns the script's answer into `Fixed` first.
        Revenue::Script { .. } => e.note = Some("waiting for the earnings script".into()),
        r => {
            let (pool, algo) = r.pool().expect("pool revenue");
            match (quotes.rate(pool, algo), hashrate_hs) {
                (None, _) if !quotes.rates.iter().any(|(p, _, _)| *p == pool) => {
                    e.note = Some("no prices from the pool yet".into())
                }
                (None, _) => e.note = Some(format!("{algo} not in the pool's price list")),
                (Some(_), None) => e.note = Some("enter the expected hashrate".into()),
                (Some(rate), Some(h)) => {
                    let btc = rate * h;
                    e.revenue_btc_day = Some(btc);
                    e.revenue_day = quotes.btc_price.map(|p| btc * p);
                    if quotes.btc_price.is_none() {
                        e.note = Some("no BTC price yet".into());
                    }
                }
            }
        }
    }
    e.profit_day = match (e.revenue_day, e.power_cost_day) {
        (Some(r), Some(c)) => Some(r - c),
        (Some(_), None) => {
            e.note.get_or_insert_with(|| "enter the expected power to count electricity".into());
            None
        }
        _ => None,
    };
    e
}

/// Automatic switching with hysteresis.
#[derive(Debug, Default)]
pub struct Switcher {
    current: Option<String>,
    since: Option<Instant>,
}

impl Switcher {
    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }

    /// Manual choice (resets the clock when it changes).
    pub fn set(&mut self, id: Option<String>, now: Instant) {
        if id != self.current {
            self.current = id;
            self.since = Some(now);
        }
    }

    /// `ready`: the profiles that can start, in the user's order, with their
    /// score (`None` = no estimate). Returns the profile to run and why.
    pub fn decide(
        &mut self,
        ready: &[(String, Option<f64>)],
        rules: &AutoSwitch,
        now: Instant,
    ) -> Option<(String, String)> {
        let best =
            ready.iter().filter_map(|(id, s)| s.map(|s| (id, s))).fold(None::<(&String, f64)>, |b, (id, s)| match b {
                Some((_, bs)) if bs >= s => b,
                _ => Some((id, s)),
            });
        let cur = self.current.as_ref().and_then(|c| ready.iter().find(|(id, _)| id == c));
        let (to, reason) = match (cur, best) {
            (None, Some((id, _))) => (id.clone(), "most profitable ready profile".to_string()),
            (None, None) => match ready.first() {
                Some((id, _)) => (id.clone(), "first ready profile (no earnings data)".to_string()),
                None => {
                    self.set(None, now);
                    return None;
                }
            },
            (Some((id, _)), None) => (id.clone(), "no earnings data".to_string()),
            (Some((id, None)), Some((b, _))) if b != id => (b.clone(), "current profile has no estimate".to_string()),
            (Some((id, cur_score)), Some((b, bs))) => {
                let cur_score = cur_score.unwrap_or(f64::NEG_INFINITY);
                let waited = self.since.is_none_or(|t| {
                    now.saturating_duration_since(t) >= Duration::from_secs_f64(rules.min_minutes * 60.0)
                });
                let gain = bs - cur_score;
                let needed = cur_score.abs() * rules.min_gain_pct / 100.0;
                if b != id && waited && gain > 0.0 && gain >= needed {
                    let pct = if cur_score.abs() > 1e-12 { gain / cur_score.abs() * 100.0 } else { 100.0 };
                    (b.clone(), format!("earns {pct:.0} % more"))
                } else {
                    (id.clone(), "still the best choice within the switching rules".to_string())
                }
            }
        };
        self.set(Some(to.clone()), now);
        Some((to, reason))
    }
}

/// Public endpoints (GET, no key, nothing about this machine is sent).
pub const NICEHASH_INFO_URL: &str = "https://api2.nicehash.com/main/api/v2/public/simplemultialgo/info";
pub const ZPOOL_URL: &str = "https://www.zpool.ca/api/status";

/// One CoinGecko call for BTC and every coin the profiles need.
pub fn coingecko_prices_url(ids: &[String], currency: &str) -> String {
    let mut all = vec!["bitcoin".to_string()];
    all.extend(ids.iter().filter(|i| *i != "bitcoin").cloned());
    format!(
        "https://api.coingecko.com/api/v3/simple/price?ids={}&vs_currencies={}",
        all.join(","),
        currency.to_ascii_lowercase()
    )
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Wanted {
    nicehash: bool,
    zpool: bool,
    /// Kryptex coin tickers and CoinGecko ids.
    kryptex: Vec<String>,
    coin_ids: Vec<String>,
    /// (coin, account) pairs whose stats to read (only when the user asked).
    accounts: Vec<(String, String)>,
    currency: String,
    refresh: Duration,
}

impl Wanted {
    fn any(&self) -> bool {
        self.nicehash || self.zpool || !self.kryptex.is_empty()
    }
}

pub type Fetch = Arc<dyn Fn(&str) -> Result<Value, String> + Send + Sync>;

#[derive(Default)]
struct FeedState {
    wanted: Wanted,
    quotes: Quotes,
    running: bool,
}

/// Background fetcher of [`Quotes`].
pub struct PriceFeed {
    state: Arc<Mutex<FeedState>>,
    alive: Arc<AtomicBool>,
    fetch: Fetch,
}

/// After a failed fetch, try again after this long (or the refresh, if shorter).
const RETRY: Duration = Duration::from_secs(120);

impl PriceFeed {
    pub fn new() -> Self {
        Self::with_fetcher(Arc::new(https_get_json))
    }

    pub fn with_fetcher(fetch: Fetch) -> Self {
        Self { state: Arc::default(), alive: Arc::new(AtomicBool::new(true)), fetch }
    }

    /// Say which prices the profiles need (never blocks). An empty config
    /// stops fetching.
    /// `refresh` comes from [`super::miner::PriceFeedConfig::refresh`].
    pub fn want(&self, cfg: &MiningConfig, currency: &str, refresh: Duration) {
        let mut w = Wanted { currency: currency.to_string(), refresh, ..Default::default() };
        for p in &cfg.profiles {
            match p.revenue.pool() {
                Some((Pool::NiceHash, _)) => w.nicehash = true,
                Some((Pool::Zpool, _)) => w.zpool = true,
                None => {}
            }
            if let Revenue::Kryptex { coin, price_id, .. } = &p.revenue {
                if !w.kryptex.contains(coin) {
                    w.kryptex.push(coin.clone());
                }
                if !w.coin_ids.contains(price_id) {
                    w.coin_ids.push(price_id.clone());
                }
                if cfg.prices.account_stats {
                    if let Some(a) = kryptex_account(&p.wallet) {
                        let pair = (coin.clone(), a);
                        if !w.accounts.contains(&pair) {
                            w.accounts.push(pair);
                        }
                    }
                }
            }
        }
        let spawn = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.wanted.currency != w.currency {
                s.quotes = Quotes::default();
            }
            s.wanted = w;
            let spawn = s.wanted.any() && !s.running;
            if spawn {
                s.running = true;
            }
            spawn
        };
        if spawn {
            let (state, alive, fetch) = (Arc::clone(&self.state), Arc::clone(&self.alive), Arc::clone(&self.fetch));
            let started =
                std::thread::Builder::new().name("mining-prices".into()).spawn(move || feed_loop(state, alive, fetch));
            // Not started: not running, so the next call tries again.
            if started.is_err() {
                self.state.lock().unwrap_or_else(|e| e.into_inner()).running = false;
            }
        }
    }

    pub fn quotes(&self) -> Quotes {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).quotes.clone()
    }
}

impl Default for PriceFeed {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PriceFeed {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
    }
}

fn feed_loop(state: Arc<Mutex<FeedState>>, alive: Arc<AtomicBool>, fetch: Fetch) {
    let mut last: Option<(Instant, Wanted, bool)> = None; // when, for what, ok
    loop {
        let wanted = {
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            if !alive.load(Ordering::Relaxed) || !s.wanted.any() {
                s.running = false;
                return;
            }
            s.wanted.clone()
        };
        let due = match &last {
            None => true,
            Some((at, w, ok)) => {
                let wait = if *ok { wanted.refresh } else { wanted.refresh.min(RETRY) };
                *w != wanted || at.elapsed() >= wait
            }
        };
        if due {
            let q = fetch_quotes(&wanted, fetch.as_ref());
            let ok = q.error.is_none();
            let now = Instant::now();
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            // Asked in a currency nobody wants any more: ask again.
            if s.wanted.currency == wanted.currency {
                s.quotes = q.arrived_at(now).or_last(std::mem::take(&mut s.quotes), now, &wanted);
            }
            last = Some((Instant::now(), wanted, ok));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn fetch_quotes(w: &Wanted, fetch: &(dyn Fn(&str) -> Result<Value, String> + Send + Sync)) -> Quotes {
    let mut q = Quotes::default();
    let mut errors = Vec::new();
    // Problems found after a successful fetch (`ok` holds `errors`).
    let mut more = Vec::new();
    let mut any = false;
    let mut ok = |what: &str, r: Result<Value, String>| match r {
        Ok(v) => Some(v),
        Err(e) => {
            errors.push(format!("{what}: {e}"));
            None
        }
    };
    if w.nicehash {
        if let Some(info) = ok("NiceHash", fetch(NICEHASH_INFO_URL)) {
            let r = parse_nicehash(&info);
            any |= !r.is_empty();
            q.rates.extend(r.into_iter().map(|(a, r)| (Pool::NiceHash, a, r)));
        }
    }
    if w.zpool {
        if let Some(v) = ok("zpool", fetch(ZPOOL_URL)) {
            let r = parse_yiimp(&v, true);
            any |= !r.is_empty();
            q.rates.extend(r.into_iter().map(|(a, r)| (Pool::Zpool, a, r)));
        }
    }
    for (coin, account) in &w.accounts {
        if let Some(v) = ok("Kryptex account", fetch(&kryptex_workers_url(coin, account))) {
            q.workers.push((coin.clone(), account.clone(), parse_kryptex_workers(&v)));
        }
        if let Some(v) = ok("Kryptex payouts", fetch(&kryptex_payouts_url(coin, account))) {
            q.payouts.push((coin.clone(), account.clone(), parse_kryptex_payouts(&v)));
        }
    }
    for coin in &w.kryptex {
        if let Some(v) = ok("Kryptex", fetch(&kryptex_pool_url(coin))) {
            match parse_kryptex_pool(&v) {
                Some(p) => {
                    any = true;
                    q.kryptex.push((coin.clone(), p));
                }
                None => more.push(format!("Kryptex: no {coin} pool figures")),
            }
        }
    }
    if let Some(v) = ok("prices", fetch(&coingecko_prices_url(&w.coin_ids, &w.currency))) {
        q.btc_price = parse_coingecko(&v, &w.currency);
        if q.btc_price.is_none() {
            more.push(format!("BTC price: no {} rate", w.currency));
        }
        for id in &w.coin_ids {
            match parse_coingecko_id(&v, id, &w.currency) {
                Some(p) => q.coin_prices.push((id.clone(), p)),
                None => more.push(format!("no {id} price")),
            }
        }
    }
    if any || q.btc_price.is_some() {
        q.fetched = Some(Instant::now());
    }
    errors.extend(more);
    if !errors.is_empty() {
        q.error = Some(errors.join("; "));
    }
    q
}

/// HTTPS GET of a public JSON endpoint (30 s timeout — NiceHash sometimes
/// takes that long; this runs on the feed thread — 4 MB cap).
pub fn https_get_json(url: &str) -> Result<Value, String> {
    use std::sync::OnceLock;
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    let agent = AGENT.get_or_init(|| {
        // ring: pure Rust + asm, no C toolchain. Post-quantum key exchange
        // (why it's deprecated) doesn't matter for reading public prices.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(Arc::new(provider))
            .build();
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .tls_config(tls)
            .user_agent("HashHeater")
            .build()
            .into()
    });
    let mut res = agent.get(url).call().map_err(|e| e.to_string())?;
    let body = res.body_mut().with_config().limit(4 << 20).read_to_string().map_err(|e| e.to_string())?;
    serde_json::from_str(&body).map_err(|e| format!("not JSON: {e}"))
}

/// How long an earnings script may run.
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(20);

/// The latest answer of one earnings script.
#[derive(Debug, Clone, Default)]
struct ScriptAnswer {
    per_day: Option<f64>,
    error: Option<String>,
    at: Option<Instant>,
    /// Last run that printed a number.
    ok_at: Option<Instant>,
    running: bool,
}

/// Runs earnings scripts on their own threads and caches what they print.
#[derive(Default)]
pub struct ScriptFeed {
    answers: Arc<Mutex<Vec<(String, ScriptAnswer)>>>,
}

/// What the script gets to compute with.
#[derive(Debug, Clone, Default)]
pub struct ScriptInput {
    pub hashrate_hs: Option<f64>,
    pub power_w: Option<f64>,
    pub currency: String,
    pub algorithm: String,
}

/// First number in a script's output (`31.8`, `31,8 CZK`, `{"per_day": 31.8}`).
pub fn parse_script_output(out: &str) -> Option<f64> {
    let mut cur = String::new();
    let mut chars = out.chars().peekable();
    while let Some(c) = chars.next() {
        let digit = c.is_ascii_digit();
        let sep = (c == '.' || c == ',') && !cur.is_empty() && chars.peek().is_some_and(char::is_ascii_digit);
        if digit || sep || (c == '-' && cur.is_empty() && chars.peek().is_some_and(char::is_ascii_digit)) {
            cur.push(if c == ',' { '.' } else { c });
        } else if !cur.is_empty() {
            break;
        }
    }
    cur.parse::<f64>().ok().filter(|v| v.is_finite() && (0.0..=1e7).contains(v))
}

impl ScriptFeed {
    /// The latest answer for this script; starts a run when it's older than
    /// `refresh`. Returns (per day, error).
    pub fn get(
        &self,
        command: &std::path::Path,
        args: &[String],
        input: ScriptInput,
        refresh: Duration,
    ) -> (Option<f64>, Option<String>) {
        let key = format!("{}\u{0}{}", command.display(), args.join("\u{0}"));
        let mut answers = self.answers.lock().unwrap_or_else(|e| e.into_inner());
        let i = match answers.iter().position(|(k, _)| *k == key) {
            Some(i) => i,
            None => {
                answers.push((key.clone(), ScriptAnswer::default()));
                answers.len() - 1
            }
        };
        let a = &mut answers[i].1;
        let stale = a.at.is_none_or(|t| t.elapsed() >= refresh);
        if stale && !a.running {
            a.running = true;
            let store = Arc::clone(&self.answers);
            let (command, args) = (command.to_path_buf(), args.to_vec());
            let started = std::thread::Builder::new().name("earnings-script".into()).spawn(move || {
                let r = run_script(&command, &args, &input);
                let mut answers = store.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((_, a)) = answers.iter_mut().find(|(k, _)| *k == key) {
                    a.running = false;
                    a.at = Some(Instant::now());
                    match r {
                        Ok(v) => (a.per_day, a.error, a.ok_at) = (Some(v), None, Some(Instant::now())),
                        Err(e) => a.error = Some(e),
                    }
                }
            });
            // Not started: not running, so the next call tries again.
            a.running = started.is_ok();
        }
        // A script that keeps failing must not leave an old figure in
        // charge of switching forever: three missed refreshes and it's gone.
        let expired = a.error.is_some() && a.ok_at.is_none_or(|t| t.elapsed() > refresh * 3);
        (if expired { None } else { a.per_day }, a.error.clone())
    }
}

fn run_script(command: &std::path::Path, args: &[String], input: &ScriptInput) -> Result<f64, String> {
    use std::io::Read;
    let mut cmd = std::process::Command::new(command);
    cmd.args(args)
        .env("HASHHEATER_HASHRATE_HS", input.hashrate_hs.map(|v| v.to_string()).unwrap_or_default())
        .env("HASHHEATER_POWER_W", input.power_w.map(|v| v.to_string()).unwrap_or_default())
        .env("HASHHEATER_CURRENCY", &input.currency)
        .env("HASHHEATER_ALGORITHM", &input.algorithm)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    if let Some(dir) = command.parent().filter(|d| !d.as_os_str().is_empty()) {
        cmd.current_dir(dir);
    }
    let mut child = super::supervise::SupervisedChild::spawn(&mut cmd).map_err(|e| format!("earnings script: {e}"))?;
    let (out, _) = child.take_output();
    // Read on a thread so a chatty script can't block on a full pipe.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut o) = out {
            let _ = o.by_ref().take(64 * 1024).read_to_string(&mut s);
        }
        let _ = tx.send(s);
    });
    let deadline = Instant::now() + SCRIPT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                child.kill();
                return Err("earnings script took longer than 20 s".into());
            }
        }
    };
    // A child the script left behind may hold stdout open: don't wait for
    // it past the deadline (the reader thread ends when the pipe closes).
    let wait = deadline.saturating_duration_since(Instant::now()).max(Duration::from_secs(1));
    let text = rx.recv_timeout(wait).unwrap_or_default();
    if !status.success() {
        return Err(format!("earnings script failed ({status})"));
    }
    parse_script_output(&text).ok_or_else(|| "earnings script printed no number".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_first_number_a_script_prints() {
        assert_eq!(parse_script_output("31.8\n"), Some(31.8));
        assert_eq!(parse_script_output("Earns 31,8 CZK a day"), Some(31.8));
        assert_eq!(parse_script_output("{\"per_day\": 12}"), Some(12.0));
        assert_eq!(parse_script_output("v1.2: 4.5"), Some(1.2), "first number, as documented");
        assert_eq!(parse_script_output("nothing"), None);
        assert_eq!(parse_script_output("-3"), None, "no negative earnings");
    }

    #[test]
    fn runs_an_earnings_script() {
        let (cmd, args): (&str, Vec<String>) = if cfg!(windows) {
            ("cmd", vec!["/c".into(), "echo %HASHHEATER_POWER_W%".into()])
        } else {
            ("sh", vec!["-c".into(), "echo $HASHHEATER_POWER_W".into()])
        };
        let feed = ScriptFeed::default();
        let input = ScriptInput { power_w: Some(129.0), ..Default::default() };
        let path = std::path::Path::new(cmd);
        assert_eq!(feed.get(path, &args, input.clone(), Duration::from_secs(600)), (None, None));
        let deadline = Instant::now() + Duration::from_secs(15);
        let got = loop {
            let r = feed.get(path, &args, input.clone(), Duration::from_secs(600));
            if r != (None, None) || Instant::now() > deadline {
                break r;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        assert_eq!(got, (Some(129.0), None));
    }

    fn fixture(name: &str) -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/prices").join(name);
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
    }

    fn rules() -> AutoSwitch {
        AutoSwitch { min_minutes: 30.0, min_gain_pct: 7.0, subtract_power: true }
    }

    fn ready(v: &[(&str, Option<f64>)]) -> Vec<(String, Option<f64>)> {
        v.iter().map(|(id, s)| (id.to_string(), *s)).collect()
    }

    #[test]
    fn switcher_has_hysteresis() {
        let t0 = Instant::now();
        let mut s = Switcher::default();
        let at = |m: u64| t0 + Duration::from_secs(m * 60);
        assert_eq!(s.decide(&ready(&[("a", Some(10.0)), ("b", Some(12.0))]), &rules(), at(0)).unwrap().0, "b");
        // a is now 20 % better, but only 10 minutes passed.
        assert_eq!(s.decide(&ready(&[("a", Some(14.4)), ("b", Some(12.0))]), &rules(), at(10)).unwrap().0, "b");
        // 31 minutes, but only 5 % better.
        assert_eq!(s.decide(&ready(&[("a", Some(12.6)), ("b", Some(12.0))]), &rules(), at(31)).unwrap().0, "b");
        // 31 minutes and 20 % better: switch.
        let (to, why) = s.decide(&ready(&[("a", Some(14.4)), ("b", Some(12.0))]), &rules(), at(31)).unwrap();
        assert_eq!((to.as_str(), why.as_str()), ("a", "earns 20 % more"));
        // Current profile no longer ready: switch at once.
        assert_eq!(s.decide(&ready(&[("b", Some(1.0))]), &rules(), at(32)).unwrap().0, "b");
        // Nothing ready.
        assert_eq!(s.decide(&[], &rules(), at(33)), None);
        assert_eq!(s.current(), None);
    }

    #[test]
    fn switcher_without_data_keeps_order() {
        let mut s = Switcher::default();
        let now = Instant::now();
        assert_eq!(s.decide(&ready(&[("a", None), ("b", None)]), &rules(), now).unwrap().0, "a");
        // Estimates arrive: b has one, a doesn't → switch at once.
        assert_eq!(s.decide(&ready(&[("a", None), ("b", Some(3.0))]), &rules(), now).unwrap().0, "b");
    }

    #[test]
    fn negative_profit_switches_to_the_less_bad() {
        let t0 = Instant::now();
        let mut s = Switcher::default();
        s.set(Some("a".into()), t0);
        let later = t0 + Duration::from_secs(3600);
        assert_eq!(s.decide(&ready(&[("a", Some(-10.0)), ("b", Some(-2.0))]), &rules(), later).unwrap().0, "b");
    }

    #[test]
    fn estimates_in_btc_and_currency() {
        let q = Quotes {
            fetched: Some(Instant::now()),
            btc_price: Some(2_000_000.0),
            rates: vec![(Pool::NiceHash, "kawpow".into(), 1e-13)],
            ..Default::default()
        };
        let r = Revenue::NiceHash { algorithm: "KAWPOW".into() };
        let e = estimate(&r, Some(30e6), false, Some(200.0), &q, 5.5);
        assert!((e.revenue_btc_day.unwrap() - 3e-6).abs() < 1e-15);
        assert!((e.revenue_day.unwrap() - 6.0).abs() < 1e-9);
        assert!((e.power_cost_day.unwrap() - 26.4).abs() < 1e-9);
        assert!((e.profit_day.unwrap() + 20.4).abs() < 1e-9);
        assert_eq!(e.score(false), e.revenue_day);
        // Missing pieces are explained, not guessed.
        assert_eq!(
            estimate(&r, None, false, Some(200.0), &q, 5.5).note.as_deref(),
            Some("enter the expected hashrate")
        );
        let e = estimate(&r, Some(30e6), false, None, &q, 5.5);
        assert!(e.profit_day.is_none() && e.revenue_day.is_some());
        let e = estimate(&Revenue::NiceHash { algorithm: "x".into() }, Some(1.0), false, None, &q, 5.5);
        assert!(e.note.unwrap().contains("not in the pool's price list"));
        let e = estimate(&Revenue::Zpool { algorithm: "kawpow".into() }, Some(1.0), false, None, &q, 5.5);
        assert_eq!(e.note.as_deref(), Some("no prices from the pool yet"));
        let e = estimate(&Revenue::Fixed { per_day: 29.0 }, None, false, Some(129.0), &q, 5.5);
        assert!((e.profit_day.unwrap() - (29.0 - 0.129 * 24.0 * 5.5)).abs() < 1e-9);
    }

    fn rate(r: &[(String, f64)], algo: &str) -> f64 {
        r.iter().find(|(a, _)| a == algo).unwrap().1
    }

    #[test]
    fn nicehash_matches_its_own_calculator() {
        let r = parse_nicehash(&fixture("nicehash-simplemultialgo.json"));
        let dev = &fixture("nicehash-device-rtx5070.json")["devices"][0];
        let speeds: Value = serde_json::from_str(dev["speeds"].as_str().unwrap()).unwrap();
        let ours = rate(&r, "autolykos") * speeds["AUTOLYKOS"].as_f64().unwrap();
        let theirs = dev["paying"].as_f64().unwrap();
        assert!((ours / theirs - 1.0).abs() < 0.05, "{ours} vs {theirs}");
    }

    #[test]
    fn zpool_agrees_with_nicehash_roughly() {
        let z = parse_yiimp(&fixture("zpool-status.json"), false);
        let n = parse_nicehash(&fixture("nicehash-simplemultialgo.json"));
        for algo in ["kawpow", "sha256", "scrypt"] {
            let ratio = rate(&z, algo) / rate(&n, algo);
            assert!((0.5..2.0).contains(&ratio), "{algo}: zpool/nicehash = {ratio}");
        }
    }

    #[test]
    fn kryptex_pearl_estimate() {
        let pool = parse_kryptex_pool(&fixture("kryptex-prl-pool-info.json")).unwrap();
        assert_eq!(pool.fee, 0.03);
        let cg = fixture("coingecko-pearl-btc.json");
        let q = Quotes {
            fetched: Some(Instant::now()),
            btc_price: parse_coingecko(&cg, "CZK"),
            kryptex: vec![("prl".into(), pool)],
            coin_prices: vec![("pearl-2".into(), parse_coingecko_id(&cg, "pearl-2", "CZK").unwrap())],
            ..Default::default()
        };
        let r = Revenue::Kryptex { coin: "prl".into(), price_id: "pearl-2".into(), miner_fee_pct: 2.0 };
        // The RTX 5070 measured 135.5 TH/s at ~206 W.
        let e = estimate(&r, Some(135.5e12), true, Some(206.0), &q, 5.5);
        let by_hand = 135.5e12 * 0.98 / pool.net_hashrate * 86_400.0 / pool.block_time * pool.block_reward * 0.97;
        assert!((e.coins_day.unwrap() - by_hand).abs() < 1e-9);
        let czk = e.revenue_day.unwrap();
        assert!((30.0..45.0).contains(&czk), "{czk} CZK/day");
        assert!(e.revenue_btc_day.unwrap() > 0.0);
        assert!((e.profit_day.unwrap() - (czk - 0.206 * 24.0 * 5.5)).abs() < 1e-9);
        // No price yet: coins, but no money figure.
        let q2 = Quotes { coin_prices: vec![], ..q.clone() };
        let e = estimate(&r, Some(135.5e12), true, Some(206.0), &q2, 5.5);
        assert!(e.coins_day.is_some() && e.revenue_day.is_none() && e.note.unwrap().contains("pearl-2"));
        assert!(r.validate().is_ok());
        assert!(Revenue::Kryptex { coin: "PRL!".into(), price_id: "x".into(), miner_fee_pct: 0.0 }.validate().is_err());
    }

    #[test]
    fn kryptex_account_stats() {
        assert_eq!(kryptex_account("krxAbC123.pc").as_deref(), Some("krxabc123"));
        assert_eq!(kryptex_account("bc1qxyz"), None, "only Kryptex ids go to Kryptex");
        assert_eq!(kryptex_account("krx/../x"), None);
        let w = parse_kryptex_workers(&fixture("kryptex-prl-workers.json"));
        assert_eq!(w.len(), 2);
        assert!(w[0].online && w[0].worker == "pc" && w[0].valid == 23);
        assert!(w[0].hashrate_30m.unwrap() > 1e13 && w[0].last_share.unwrap() > 1.7e9);
        assert!(!w[1].online);
        let a = parse_kryptex_payouts(&fixture("kryptex-prl-payouts-stats.json"));
        assert_eq!((a.unpaid, a.reward_week), (Some(0.0), Some(0.0)));
    }

    #[test]
    fn one_coingecko_call_for_all_coins() {
        let u = coingecko_prices_url(&["pearl-2".into(), "bitcoin".into()], "CZK");
        assert_eq!(u, "https://api.coingecko.com/api/v3/simple/price?ids=bitcoin,pearl-2&vs_currencies=czk");
    }

    #[test]
    fn parses_coingecko() {
        assert!(parse_coingecko(&fixture("coingecko-btc.json"), "CZK").unwrap() > 0.0);
        assert_eq!(parse_coingecko(&fixture("coingecko-btc.json"), "XYZ"), None);
    }

    fn fake_fetch(calls: Arc<Mutex<Vec<String>>>) -> Fetch {
        Arc::new(move |url: &str| {
            calls.lock().unwrap().push(url.to_string());
            let name = if url == NICEHASH_INFO_URL {
                "nicehash-simplemultialgo.json"
            } else if url == ZPOOL_URL {
                "zpool-status.json"
            } else if url == kryptex_pool_url("prl") {
                "kryptex-prl-pool-info.json"
            } else if url.contains("coingecko") && url.contains("pearl-2") {
                "coingecko-pearl-btc.json"
            } else if url.contains("coingecko") {
                "coingecko-btc.json"
            } else {
                return Err("unexpected".into());
            };
            Ok(fixture(name))
        })
    }

    fn cfg_with(revenue: Revenue) -> MiningConfig {
        let p = super::super::miner::MinerProfile { id: "p".into(), revenue, ..Default::default() };
        MiningConfig { profiles: vec![p], ..Default::default() }
    }

    /// Ask the feed again with a slightly changed refresh and wait for its answer.
    fn fetched_again(feed: &PriceFeed, cfg: &MiningConfig, currency: &str, refresh_min: f64) -> Quotes {
        let before = feed.quotes().error;
        feed.want(cfg, currency, Duration::from_secs_f64(refresh_min * 60.0));
        let t = Instant::now();
        while feed.quotes().error == before {
            assert!(t.elapsed() < Duration::from_secs(5), "no new answer");
            std::thread::sleep(Duration::from_millis(20));
        }
        feed.quotes()
    }

    #[test]
    fn one_source_failing_once_keeps_its_last_prices() {
        let down = Arc::new(Mutex::new(""));
        let (is_down, all) = (Arc::clone(&down), fake_fetch(Arc::default()));
        let feed = PriceFeed::with_fetcher(Arc::new(move |url: &str| {
            let down = *is_down.lock().unwrap();
            if !down.is_empty() && url.contains(down) {
                return Err(format!("{down} timeout"));
            }
            all(url)
        }));
        let earns = |revenue: Revenue| super::super::miner::MinerProfile { revenue, ..Default::default() };
        let cfg = MiningConfig {
            profiles: vec![
                earns(Revenue::NiceHash { algorithm: "kawpow".into() }),
                earns(Revenue::Zpool { algorithm: "kawpow".into() }),
            ],
            ..Default::default()
        };
        feed.want(&cfg, "CZK", Duration::from_secs(600));
        let t = Instant::now();
        while feed.quotes().fetched.is_none() {
            assert!(t.elapsed() < Duration::from_secs(5), "no prices");
            std::thread::sleep(Duration::from_millis(20));
        }
        let first = feed.quotes();
        assert!(first.error.is_none() && first.rate(Pool::NiceHash, "kawpow").is_some(), "{:?}", first.error);

        *down.lock().unwrap() = "nicehash";
        let q = fetched_again(&feed, &cfg, "CZK", 11.0);
        assert_eq!(q.rate(Pool::NiceHash, "kawpow"), first.rate(Pool::NiceHash, "kawpow"));
        assert!(q.error.is_some_and(|e| e.contains("nicehash timeout")), "and says so");

        *down.lock().unwrap() = "coingecko";
        assert_eq!(fetched_again(&feed, &cfg, "CZK", 12.0).btc_price, first.btc_price);

        // The last price in another currency is no price at all.
        *down.lock().unwrap() = "coingecko.com";
        assert_eq!(fetched_again(&feed, &cfg, "EUR", 12.0).btc_price, None);
    }

    #[test]
    fn prices_of_a_source_that_stays_down_run_out() {
        let start = Instant::now();
        let after = |min: u64| start + Duration::from_secs(min * 60);
        let zpool = || Quotes { rates: vec![(Pool::Zpool, "kawpow".into(), 1.0)], ..Default::default() };
        let btc = || Quotes { btc_price: Some(3e6), ..Default::default() };
        let wanted = Wanted { refresh: Duration::from_secs(600), ..Default::default() };
        let old = Quotes { btc_price: Some(2e6), ..zpool() }.arrived_at(start);

        // Only the BTC price comes from now on.
        let q = (1..=3).fold(old, |last, n| btc().arrived_at(after(n * 10)).or_last(last, after(n * 10), &wanted));
        assert_eq!((q.btc_price, q.rate(Pool::Zpool, "kawpow")), (Some(3e6), Some(1.0)));
        let q = btc().arrived_at(after(40)).or_last(q, after(40), &wanted);
        assert!(q.rates.is_empty());

        // A source that never answers doesn't take that away from the others.
        let q = Quotes::default().arrived_at(after(50)).or_last(q, after(50), &wanted);
        assert_eq!(q.btc_price, Some(3e6));
    }

    #[test]
    fn account_figures_stay_over_a_failed_refresh_while_they_are_wanted() {
        let now = Instant::now();
        let at = |minutes: u64| now + Duration::from_secs(minutes * 60);
        let prl = |unpaid| ("prl".into(), "me".into(), KryptexPayouts { unpaid: Some(unpaid), ..Default::default() });
        let old = Quotes { payouts: vec![prl(1.5)], ..Default::default() }.arrived_at(now);
        let refresh = Duration::from_secs(600);
        let asked = Wanted { refresh, accounts: vec![("prl".into(), "me".into())], ..Default::default() };

        let unpaid = |q: &Quotes| q.account("prl", "me").and_then(|a| a.payouts.unpaid);
        assert_eq!(unpaid(&Quotes::default().or_last(old.clone(), now, &asked)), Some(1.5));
        // Only the workers answer from now on.
        let workers = || Quotes { workers: vec![("prl".into(), "me".into(), vec![])], ..Default::default() };
        let q = workers().arrived_at(at(10)).or_last(old.clone(), at(10), &asked);
        assert_eq!(unpaid(&q), Some(1.5), "the balance doesn't blink");
        let q = workers().arrived_at(at(40)).or_last(q, at(40), &asked);
        assert_eq!(q.account("prl", "me"), Some(KryptexAccount::default()), "but an old one goes");
        let turned_off = Wanted { refresh, ..Default::default() };
        assert_eq!(Quotes::default().or_last(old, now, &turned_off).account("prl", "me"), None);
    }

    #[test]
    fn feed_fetches_kryptex_and_the_coin_price() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let feed = PriceFeed::with_fetcher(fake_fetch(calls.clone()));
        let r = Revenue::Kryptex { coin: "prl".into(), price_id: "pearl-2".into(), miner_fee_pct: 2.0 };
        feed.want(&cfg_with(r), "CZK", Duration::from_secs(600));
        let t = Instant::now();
        while feed.quotes().coin_prices.is_empty() {
            assert!(t.elapsed() < Duration::from_secs(5), "{:?}", feed.quotes().error);
            std::thread::sleep(Duration::from_millis(20));
        }
        let q = feed.quotes();
        assert_eq!(q.kryptex.len(), 1);
        assert!(q.btc_price.is_some() && q.error.is_none(), "{:?}", q.error);
        let c = calls.lock().unwrap().clone();
        assert_eq!(c.len(), 2, "{c:?}");
        feed.want(&MiningConfig::default(), "CZK", Duration::from_secs(600));
    }

    #[test]
    fn feed_fetches_only_what_profiles_need_and_caches() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let feed = PriceFeed::with_fetcher(fake_fetch(calls.clone()));
        // Nothing needs prices: no thread, no request.
        feed.want(&cfg_with(Revenue::Fixed { per_day: 1.0 }), "CZK", Duration::from_secs(600));
        std::thread::sleep(Duration::from_millis(300));
        assert!(calls.lock().unwrap().is_empty());
        feed.want(&cfg_with(Revenue::Zpool { algorithm: "kawpow".into() }), "CZK", Duration::from_secs(600));
        let t = Instant::now();
        while feed.quotes().fetched.is_none() {
            assert!(t.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(1200));
        let c = calls.lock().unwrap().clone();
        assert_eq!(c.len(), 2, "one round, cached since: {c:?}");
        assert!(c.iter().any(|u| u == ZPOOL_URL) && c.iter().all(|u| !u.contains("nicehash")));
        assert!(feed.quotes().btc_price.is_some());
        // Turned off: the thread ends.
        feed.want(&MiningConfig::default(), "CZK", Duration::from_secs(600));
        std::thread::sleep(Duration::from_millis(800));
        assert!(!feed.state.lock().unwrap().running);
    }
}
