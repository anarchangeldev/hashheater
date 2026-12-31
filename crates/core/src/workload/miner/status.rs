//! What mining looks like right now, for the API.

use super::*;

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
    /// The copy other machines may see: no game name, no pool account, and
    /// nothing a miner printed (its last line can name a path).
    pub fn redact_for_network(&mut self) {
        if let Some(p) = &mut self.paused {
            p.game = None;
        }
        if let Some(r) = &mut self.restart {
            r.reason = "stopped".into();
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
