//! One miner process: started, watched, read and stopped.

use super::*;

/// Mask every secret in a line of miner output.
pub(super) fn mask(line: &str, secrets: &[String]) -> String {
    let mut s: String = strip_ansi(line);
    for secret in secrets {
        s = s.replace(secret.as_str(), REDACTED);
    }
    s
}

pub(super) fn strip_ansi(s: &str) -> String {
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

/// Read what a miner prints into the tail, secrets masked, until it ends.
/// Lines end at \n or \r (miners redraw progress lines with \r) and are
/// kept up to [`LINE_MAX`] bytes, so a miner that never ends a line can't
/// grow the buffer.
pub(super) fn read_output(mut r: impl Read, shared: &Mutex<Shared>, secrets: &[String]) {
    let longest_secret = secrets.iter().map(String::len).max().unwrap_or(0);
    // A secret that starts within the kept part is masked whole before the cut.
    let keep = LINE_MAX + longest_secret;
    let mut line = Vec::with_capacity(256);
    let mut dropped = false;
    let mut chunk = [0u8; 8 << 10];
    let push = |line: &mut Vec<u8>, dropped: &mut bool| {
        let mut text = mask(&String::from_utf8_lossy(line), secrets);
        line.clear();
        // Bytes were dropped: the kept ones may end in part of a secret,
        // which masking can't see. Its end goes, wherever it is now.
        if std::mem::take(dropped) {
            let kept = text.len().saturating_sub(longest_secret);
            truncate_at(&mut text, kept);
        }
        truncate_at(&mut text, LINE_MAX);
        if text.is_empty() {
            return;
        }
        let mut s = lock(shared);
        if s.tail.len() >= TAIL_LINES {
            s.tail.pop_front();
        }
        s.tail.push_back(text);
    };
    loop {
        let n = match r.read(&mut chunk) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        for &b in &chunk[..n] {
            if b == b'\n' || b == b'\r' {
                push(&mut line, &mut dropped);
            } else if line.len() < keep {
                line.push(b);
            } else {
                dropped = true;
            }
        }
    }
    push(&mut line, &mut dropped);
}

/// Cut `text` to at most `max` bytes, on a character boundary.
fn truncate_at(text: &mut String, max: usize) {
    if text.len() > max {
        let mut cut = max;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
}

pub(super) const TAIL_LINES: usize = 40;
/// The longest line kept of what a miner prints, bytes (its start is kept).
pub(super) const LINE_MAX: usize = 4096;
pub(super) const API_EVERY: Duration = Duration::from_secs(2);
pub(super) const API_TIMEOUT: Duration = Duration::from_millis(800);
/// Stats older than this are not shown.
pub(super) const STATS_FRESH: Duration = Duration::from_secs(15);

/// State shared with the watchdog thread.
#[derive(Default)]
pub(super) struct Shared {
    child: Option<SupervisedChild>,
    lease: Option<Instant>,
    stats: Option<(Instant, MinerStats)>,
    /// Why the miner ended on its own (exit code + last output line).
    pub(super) exited: Option<String>,
    pub(super) tail: VecDeque<String>,
    /// Counts the miners started; a watchdog ends when it is no longer its own.
    launched: u64,
}

pub(super) fn lock(s: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

pub type MiningSource = Box<dyn Fn() -> MiningContext + Send>;

/// Measured hashrate / power of a profile while it ran (this session).
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Measured {
    pub(super) hashrate_hs: Option<f64>,
    pub(super) power_w: Option<f64>,
}

/// Miner output after start that still counts as warming up (hashrate ramps).
pub(super) const WARMUP: Duration = Duration::from_secs(60);

/// Why a profile can't start. One answer for both `start` and
/// `availability`, so they can't disagree.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum NotReady {
    /// Something to fill in in Mining setup.
    Setup(&'static str),
    BinaryNotFound,
    /// It was there this session: most likely quarantined by an antivirus.
    BinaryGone,
}

impl NotReady {
    fn reason(&self) -> &'static str {
        match self {
            NotReady::Setup(r) => r,
            NotReady::BinaryNotFound => "miner binary not found",
            NotReady::BinaryGone => BINARY_GONE,
        }
    }

    fn hint(&self) -> &'static str {
        match self {
            NotReady::Setup(_) => "Finish it in Mining setup",
            NotReady::BinaryNotFound => "Check the path in Mining setup (HashHeater never downloads miners)",
            NotReady::BinaryGone => {
                "Antivirus programs often quarantine miners (Windows Security → Protection history). \
                 Restore it and exclude only the miner's folder, or download it again from the official page."
            }
        }
    }
}

impl std::fmt::Display for NotReady {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason())
    }
}

/// Mining mode: runs the profile chosen by hand or by profitability.
pub struct MinerWorkload {
    source: MiningSource,
    pub(super) ctx: MiningContext,
    /// The profile to run (empty default when there is none).
    cfg: MinerProfile,
    /// Why `cfg` can't start, as of the last poll.
    cfg_not_ready: Option<NotReady>,
    /// The profile the running miner was started with.
    running_cfg: Option<MinerProfile>,
    started_at: Option<Instant>,
    pub(super) binary_ok: Vec<(PathBuf, bool, Instant)>,
    /// Binaries seen in place this session (one that vanishes was most
    /// likely quarantined by an antivirus).
    seen: Vec<PathBuf>,
    /// What each profile really did, with the setup it was measured on.
    pub(super) measured: Vec<(MinerProfile, Measured)>,
    switcher: Switcher,
    feed: PriceFeed,
    scripts: ScriptFeed,
    state: MiningHandle,
    pub(super) shared: Arc<Mutex<Shared>>,
    /// Held by this and by every live watchdog thread.
    pub(super) watchdogs: Arc<()>,
    events: Vec<WorkloadEvent>,
}

impl MinerWorkload {
    /// The profile this lane runs or would run.
    pub(super) fn chosen(&self) -> &MinerProfile {
        &self.cfg
    }

    /// Why the miner ended by itself, told once. `None` when it runs, never
    /// ran, or was stopped from here.
    /// What was kept of that miner (its profile, start, last numbers) goes too.
    pub(super) fn take_exit(&mut self) -> Option<String> {
        let why = lock(&self.shared).exited.take();
        if why.is_some() {
            // Ended means no child: stop() only clears what is left of it.
            self.stop();
        }
        why
    }

    /// `source` gives the current settings (read on every poll, so changes
    /// apply without a restart of HashHeater).
    pub fn new(source: MiningSource) -> Self {
        let ctx = source();
        let mut w = Self {
            source,
            ctx,
            cfg: MinerProfile::default(),
            cfg_not_ready: None,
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
            watchdogs: Arc::default(),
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
    fn not_ready(&mut self, p: &MinerProfile, now: Instant) -> Option<NotReady> {
        if let Some((reason, _)) = p.missing() {
            return Some(NotReady::Setup(reason));
        }
        let bin = p.binary.clone().unwrap_or_default();
        if self.binary_ok(&bin, now) {
            None
        } else if self.seen.contains(&bin) {
            Some(NotReady::BinaryGone)
        } else {
            Some(NotReady::BinaryNotFound)
        }
    }

    fn measured(&self, profile: &MinerProfile) -> Measured {
        self.measured.iter().find(|(p, _)| p.mines_like(profile)).map(|(_, m)| *m).unwrap_or_default()
    }

    /// Learn the running profile's real hashrate and power (slow average).
    fn learn(&mut self, now: Instant) {
        let Some(profile) = self.running_cfg.clone() else { return };
        if self.started_at.is_none_or(|t| now.saturating_duration_since(t) < WARMUP) {
            return;
        }
        let st = match &lock(&self.shared).stats {
            Some((at, st)) if at.elapsed() < STATS_FRESH => st.clone(),
            _ => return,
        };
        let mut m = self.measured(&profile);
        let ewma = |old: Option<f64>, new: Option<f64>| match (old, new.filter(|v| *v > 0.0)) {
            (Some(o), Some(n)) => Some(o + 0.05 * (n - o)),
            (None, n) => n,
            (o, None) => o,
        };
        m.hashrate_hs = ewma(m.hashrate_hs, st.hashrate_hs);
        m.power_w = ewma(m.power_w, st.power_w);
        self.measured.retain(|(p, _)| p.id != profile.id);
        self.measured.push((profile, m));
    }

    /// Pick the profile to run and publish the state for the UI.
    fn choose(&mut self, now: Instant, ts: f64) {
        let mining = self.ctx.mining.clone();
        let quotes = self.quotes(&mining);
        let (states, not_ready) = self.profile_states(&mining, &quotes, now);
        let previous = self.switcher.current().map(str::to_string);
        let pick = self.pick(&mining, &states, now);
        let active = pick.as_ref().map(|(id, _)| id.clone());
        self.note_switch(previous, pick, &states, ts);
        self.cfg = active.as_deref().and_then(|id| mining.profile(id)).cloned().unwrap_or_default();
        self.cfg_not_ready = not_ready.into_iter().find(|(id, _)| active.as_ref() == Some(id)).and_then(|(_, r)| r);
        self.publish(&mining, active, states, &quotes, now);
    }

    /// Ask for prices when allowed, and what is known of them.
    fn quotes(&mut self, mining: &MiningConfig) -> Quotes {
        if mining.prices.enabled {
            self.feed.want(mining, &self.ctx.currency, mining.prices.refresh_min);
            self.feed.quotes()
        } else {
            self.feed.want(&MiningConfig::default(), &self.ctx.currency, mining.prices.refresh_min);
            Quotes::default()
        }
    }

    /// How each profile does: ready or why not, and what it would earn.
    fn profile_states(
        &mut self,
        mining: &MiningConfig,
        quotes: &Quotes,
        now: Instant,
    ) -> (Vec<ProfileState>, Vec<(String, Option<NotReady>)>) {
        let mut states = Vec::new();
        let mut not_ready = Vec::new();
        for p in &mining.profiles {
            let reason = self.not_ready(p, now);
            not_ready.push((p.id.clone(), reason.clone()));
            let m = self.measured(p);
            let (revenue, script_error) = match &p.revenue {
                Revenue::Script { command, args } => {
                    let input = ScriptInput {
                        hashrate_hs: m.hashrate_hs.or(p.hashrate_hs),
                        power_w: m.power_w.or(p.power_w),
                        currency: self.ctx.currency.clone(),
                        algorithm: p.algorithm_or_default().to_string(),
                    };
                    let (v, err) = self.scripts.get(command, args, input, mining.prices.refresh());
                    (v.map(|per_day| Revenue::Fixed { per_day }).unwrap_or_else(|| p.revenue.clone()), err)
                }
                r => (r.clone(), None),
            };
            let mut estimate = profit::estimate(
                &revenue,
                m.hashrate_hs.or(p.hashrate_hs),
                m.hashrate_hs.is_some(),
                m.power_w.or(p.power_w),
                quotes,
                self.ctx.price_per_kwh,
            );
            if matches!(p.revenue, Revenue::Script { .. }) {
                estimate.source = "script";
                if let Some(e) = script_error {
                    estimate.note = Some(e);
                }
            }
            let account = match (&p.revenue, profit::kryptex_account(&p.wallet)) {
                (Revenue::Kryptex { coin, .. }, Some(id)) => quotes.account(coin, &id),
                _ => None,
            };
            states.push(ProfileState {
                id: p.id.clone(),
                name: if p.name.is_empty() { p.id.clone() } else { p.name.clone() },
                ready: reason.is_none(),
                reason: reason.map(|r| r.reason().to_string()),
                estimate,
                account,
            });
        }
        (states, not_ready)
    }

    /// The profile to run, and why: the one chosen by hand, or the best paid.
    fn pick(&mut self, mining: &MiningConfig, states: &[ProfileState], now: Instant) -> Option<(String, String)> {
        match mining.switching {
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
        }
    }

    /// Tell of a switch to another profile (the event and the last switch).
    fn note_switch(
        &mut self,
        previous: Option<String>,
        pick: Option<(String, String)>,
        states: &[ProfileState],
        ts: f64,
    ) {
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
    }

    /// The state the UI reads.
    fn publish(
        &mut self,
        mining: &MiningConfig,
        active: Option<String>,
        states: Vec<ProfileState>,
        quotes: &Quotes,
        now: Instant,
    ) {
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

    pub(super) fn launch(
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
        let launched = {
            let mut s = lock(&self.shared);
            s.lease = Some(lease);
            s.child = Some(child);
            s.launched += 1;

            s.launched
        };
        self.running_cfg = Some(self.cfg.clone());
        self.started_at = Some(Instant::now());
        // No watchdog, no miner: nothing else would end it when the lease runs out.
        if let Err(e) = self.spawn_watchdog(port, path, kind, launched) {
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
            let _ = std::thread::Builder::new()
                .name("miner-output".into())
                .spawn(move || read_output(r, &shared, &secrets));
        }
    }

    /// Watchdog: kills the miner when the lease runs out (even if the engine
    /// hangs), notices when it quits, and reads its API.
    fn spawn_watchdog(&self, port: u16, path: &'static str, kind: MinerKind, launched: u64) -> std::io::Result<()> {
        let shared = Arc::clone(&self.shared);
        let alive = Arc::clone(&self.watchdogs);
        let watchdog = std::thread::Builder::new().name("miner-watchdog".into()).spawn(move || {
            let _alive = alive;
            let mut next_api = Instant::now() + Duration::from_secs(3);
            loop {
                std::thread::sleep(Duration::from_millis(250));
                {
                    let mut guard = lock(&shared);
                    let s = &mut *guard;
                    let now = Instant::now();
                    // Another miner was started meanwhile: it has its own watchdog.
                    if s.launched != launched {
                        return;
                    }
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
                    let mut s = lock(&shared);
                    // Stopped or started again while it answered: not this miner's numbers.
                    if s.launched == launched && s.child.is_some() {
                        s.stats = Some((Instant::now(), parse_stats(kind, &v)));
                    }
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
        match &self.cfg_not_ready {
            None => Availability::Available,
            Some(r) => Availability::unavailable(format!("{}: {r}", p.name), Some(r.hint())),
        }
    }

    fn heats(&self) -> &'static [DeviceKind] {
        self.cfg.heats()
    }

    fn start(&mut self, _intensity: f64, lease: Instant) -> anyhow::Result<()> {
        let binary = self.cfg.binary.clone().unwrap_or_default();
        // Look at the binary afresh, not as it was at the last poll.
        self.binary_ok.retain(|(p, _, _)| *p != binary);
        let cfg = self.cfg.clone();
        if let Some(r) = self.not_ready(&cfg, Instant::now()) {
            anyhow::bail!("{r}");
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
        // Another profile chosen, or what the running miner was started
        // with changed: stop it, and it is started again at once. A new name
        // or expected hashrate is no reason to.
        match &self.running_cfg {
            Some(running) if self.started() && !running.starts_like(&self.cfg) => self.stop(),
            Some(_) if self.started() => self.running_cfg = Some(self.cfg.clone()),
            _ => {}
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
