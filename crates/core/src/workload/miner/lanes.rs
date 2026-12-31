//! Mining as a workload: the GPU and CPU lanes, restarts and the pause for games.

use super::*;
use crate::workload::gaming::{scan_once, GamePause, GameWatch, GateChange, PauseGate};

/// A miner binary that was there and then wasn't.
pub(super) const BINARY_GONE: &str = "miner binary disappeared — an antivirus may have quarantined it";

/// Mining mode: the main miner and, when the CPU lane is on, a second one
/// on the processor. Each lane picks its own profile.
pub struct MiningWorkload {
    source: MiningSource,
    pub(super) ctx: Arc<Mutex<MiningContext>>,
    pub(super) main: MinerWorkload,
    cpu: MinerWorkload,
    lease: Option<Instant>,
    /// A lane that failed to start is tried again only after this.
    pub(super) retry_at: [Option<Instant>; 2],
    /// Mining mode wants the miners running (set by `start`, cleared by
    /// `stop`). While it is set, a miner that quits is started again.
    on: bool,
    /// Failed tries per lane since it last ran fine, and why the last one failed.
    pub(super) attempts: [u32; 2],
    last_error: [Option<String>; 2],
    /// The setup the tries above failed with: another one starts afresh.
    failed: [Option<MinerProfile>; 2],
    /// When each lane's miner last started.
    started_at: [Option<Instant>; 2],
    was_started: [bool; 2],
    games: GameWatch,
    gate: PauseGate,
    events: Vec<WorkloadEvent>,
}

/// Longest wait between tries of a miner that keeps quitting.
pub(super) const LANE_RETRY_MAX: Duration = Duration::from_secs(600);
/// A miner that ran this long counts as fine again (tries reset).
pub(super) const RAN_FINE: Duration = Duration::from_secs(600);

/// Wait before try `attempt` (1, 2, …): 30 s, 1, 2, 4, 8, 10 min.
pub(super) fn backoff(attempt: u32) -> Duration {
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
            failed: [None, None],
            started_at: [None; 2],
            was_started: [false; 2],
            games: GameWatch::new(),
            gate: PauseGate::default(),
            events: Vec::new(),
        }
    }

    /// Live profitability and switching state (the CPU lane inside), for the API.
    pub fn handle(&self) -> MiningHandle {
        self.main.handle()
    }

    #[cfg(test)]
    pub(super) fn ctx_override(&mut self, mining: MiningConfig) {
        let base = (self.source)();
        self.source = Box::new(move || MiningContext { mining: mining.clone(), ..base.clone() });
    }

    pub(super) fn lanes(&self) -> [&MinerWorkload; 2] {
        [&self.main, &self.cpu]
    }

    fn ready(w: &MinerWorkload) -> bool {
        w.availability() == Availability::Available
    }

    /// Runs or could: a miner goes on heating when its binary is gone.
    fn in_use(w: &MinerWorkload) -> bool {
        w.started() || Self::ready(w)
    }

    fn lane_mut(&mut self, i: usize) -> &mut MinerWorkload {
        if i == 0 {
            &mut self.main
        } else {
            &mut self.cpu
        }
    }

    /// The lane's failed tries no longer count (it ran fine, another setup
    /// was chosen, or Mining was turned off).
    fn forget_tries(&mut self, i: usize) {
        self.retry_at[i] = None;
        self.attempts[i] = 0;
        self.last_error[i] = None;
        self.failed[i] = None;
    }

    /// The lane didn't start or quit by itself: count the try and set the
    /// next one. Returns how long that waits.
    fn failed_try(&mut self, i: usize, why: String, now: Instant) -> Duration {
        self.attempts[i] = self.attempts[i].saturating_add(1);
        self.last_error[i] = Some(why);
        self.failed[i] = Some(self.lanes()[i].chosen().clone());
        let wait = backoff(self.attempts[i]);
        self.retry_at[i] = Some(now + wait);
        wait
    }

    fn start_lane(&mut self, i: usize, lease: Instant, now: Instant) -> anyhow::Result<()> {
        let r = self.lane_mut(i).start(1.0, lease, now);
        match &r {
            Ok(()) => {
                self.retry_at[i] = None;
                self.started_at[i] = Some(now);
                self.was_started[i] = true;
            }
            Err(e) => {
                self.failed_try(i, e.to_string(), now);
            }
        }
        r
    }

    /// The saved settings of the pause for games.
    fn gaming(&self) -> GamePause {
        self.ctx.lock().map(|c| c.mining.gaming.clone()).unwrap_or_default()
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

    /// Notice lanes that quit, pause for games, and start lanes that are due.
    /// The only place lanes start: `may_start` is set only after the guard
    /// said yes this tick (from `start` and `renew`), never from `poll`.
    pub(super) fn supervise(&mut self, now: Instant, may_start: bool) {
        self.pause_for_games(now);
        // A corrected or another setup doesn't wait out the old one's retry.
        for i in 0..2 {
            if self.failed[i].as_ref().is_some_and(|failed| !failed.starts_like(self.lanes()[i].chosen())) {
                self.forget_tries(i);
            }
        }
        (0..2).for_each(|i| self.note_quit(i, now));
        if !may_start || !self.on || self.gate.paused() {
            return;
        }
        // The lease is checked against real time too: it exists to run out when
        // the manager hangs, and a tick that arrives late mustn't start a miner
        // on readings older than the limit.
        let Some(lease) = self.lease.filter(|l| now < *l && Instant::now() < *l) else { return };
        for i in 0..2 {
            let w = self.lanes()[i];
            if !w.started() && Self::ready(w) && self.retry_at[i].is_none_or(|t| now >= t) {
                // Every failed try is told, the first one too.
                if let Err(e) = self.start_lane(i, lease, now) {
                    let wait = self.retry_at[i].map_or(0, |t| t.saturating_duration_since(now).as_secs());
                    self.event(
                        "workload.mining.restart",
                        format!("{} didn't start ({e}); next try in {wait} s", Self::lane_name(i)),
                    );
                }
            }
        }
    }

    /// Follow the game watcher: a game that starts stops both lanes.
    fn pause_for_games(&mut self, now: Instant) {
        let gaming = self.gaming();
        // Look at running programs only while Mining is on.
        self.games.want(if self.on { Some(&gaming) } else { None });
        let resume_after = gaming.resume_after();
        let game = if gaming.enabled { self.games.game() } else { None };
        // Until the watcher has looked once, "no game" means "don't know yet".
        let known = !gaming.enabled || !self.on || self.games.scanned();
        let change = if known { self.gate.update(game, resume_after, now) } else { None };
        match change {
            Some(GateChange::Paused(g)) => {
                let was = self.started();
                self.main.stop();
                self.cpu.stop();
                self.was_started = [false; 2];
                if self.on || was {
                    self.event("workload.mining.pause", format!("Mining paused: {g} is running"));
                }
            }
            Some(GateChange::Resumed) if self.on => {
                self.event("workload.mining.resume", "Mining resumes: the game was closed".into());
            }
            _ => {}
        }
    }

    /// A miner that quit by itself is a failed try; one that has run long
    /// enough is fine again.
    fn note_quit(&mut self, i: usize, now: Instant) {
        let (started, running) = (self.lanes()[i].started(), self.lanes()[i].running());
        if self.was_started[i] && !started {
            self.was_started[i] = false;
            // Only a miner that ended by itself is a failed try. One stopped
            // here for another profile is started again by `supervise`, at once.
            let ended = self.lane_mut(i).take_exit();
            if let Some(why) = ended.filter(|_| self.on && !self.gate.paused()) {
                let wait = self.failed_try(i, why, now);
                self.event(
                    "workload.mining.restart",
                    format!("{} stopped by itself; starting it again in {} s", Self::lane_name(i), wait.as_secs()),
                );
            }
        }
        if self.started_at[i].is_some_and(|t| now.saturating_duration_since(t) >= RAN_FINE) && running {
            self.forget_tries(i);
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
        let used: Vec<String> = self.lanes().iter().filter(|w| Self::in_use(w)).map(|w| w.label()).collect();
        if used.is_empty() {
            self.main.label()
        } else {
            used.join(" + ")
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
        let (g, c) = (Self::in_use(&self.main), Self::in_use(&self.cpu));
        match (g, c) {
            (true, true) if self.main.heats() == [DeviceKind::Gpu] => &[DeviceKind::Gpu, DeviceKind::Cpu],
            (false, true) => self.cpu.heats(),
            _ => self.main.heats(),
        }
    }

    fn start(&mut self, _intensity: f64, lease: Instant, now: Instant) -> anyhow::Result<()> {
        self.lease = Some(lease);
        // The watcher only runs while Mining is on: look once now, so no
        // miner starts during a game.
        if !self.gate.paused() {
            let gaming = self.gaming();
            if let Some(g) = scan_once(&gaming) {
                if let Some(GateChange::Paused(g)) = self.gate.update(Some(g), gaming.resume_after(), now) {
                    self.event("workload.mining.pause", format!("Mining paused: {g} is running"));
                }
            }
        }
        // Nothing could run here: say why (a game running is no reason).
        if !self.gate.paused() && !self.lanes().iter().any(|w| Self::ready(w)) {
            match self.main.availability() {
                Availability::Unavailable { reason, .. } => anyhow::bail!("{reason}"),
                _ => anyhow::bail!("no miner is ready"),
            }
        }
        // On: the lanes start in `supervise`, each when its try is due.
        self.on = true;
        self.supervise(now, true);
        Ok(())
    }

    fn set_intensity(&mut self, _intensity: f64) {}

    fn renew(&mut self, until: Instant, now: Instant) {
        self.lease = Some(until);
        self.main.renew(until, now);
        self.cpu.renew(until, now);
        // Called after the guard said yes: lanes that are due may start now.
        self.supervise(now, true);
    }

    fn stop(&mut self) {
        self.lease = None;
        self.on = false;
        (0..2).for_each(|i| self.forget_tries(i));
        self.was_started = [false; 2];
        self.main.stop();
        self.cpu.stop();
    }

    fn running(&self) -> bool {
        self.lanes().iter().any(|w| w.running())
    }

    fn try_now(&mut self) {
        // Mining chosen again: no lane waits out its backoff.
        (0..2).for_each(|i| self.forget_tries(i));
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

    fn poll(&mut self, now: Instant) {
        *self.ctx.lock().unwrap_or_else(|e| e.into_inner()) = (self.source)();
        self.main.poll(now);
        self.cpu.poll(now);
        // Mining is on: start a lane that became ready, whose profile
        // changed, or whose miner quit (with growing waits); pause for games.
        self.supervise(now, false);
        let cpu_on = self.ctx.lock().map(|c| c.mining.cpu_lane.enabled).unwrap_or(false);
        let cpu_state = cpu_on.then(|| Box::new(self.cpu.handle().lock().unwrap_or_else(|e| e.into_inner()).clone()));
        let resume_after = self.gaming().resume_after();
        let paused = (self.on && self.gate.paused()).then(|| GamePaused {
            game: self.games.game().or_else(|| self.gate.game().map(str::to_string)),
            resume_in_s: self.gate.resume_in(resume_after, now),
        });
        let restart = (0..2).find_map(|i| {
            let at = self.retry_at[i]?;
            (self.on && !self.lanes()[i].started()).then(|| RestartInfo {
                reason: self.last_error[i].clone().unwrap_or_else(|| "stopped by itself".into()),
                in_s: at.saturating_duration_since(now).as_secs_f64(),
                attempt: self.attempts[i],
            })
        });
        let handle = self.main.handle();
        let mut st = handle.lock().unwrap_or_else(|e| e.into_inner());
        st.cpu_lane = cpu_state;
        st.paused = paused;
        st.restart = restart;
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
