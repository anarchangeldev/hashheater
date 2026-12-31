//! Pause mining while a game runs, so games get the whole graphics card.
//!
//! A background thread looks at the running programs every few seconds
//! (names and paths only, never their windows or input) and reports the
//! first one that looks like a game: anything started from a game library
//! folder (Steam, Epic, GOG, Xbox, EA, Ubisoft, Riot) or
//! named in the user's own list. Nothing is changed on the system: HashHeater
//! only stops its own miner, and starts it again once the game has been
//! closed for a while.

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// Saved settings (`workload.mining.gaming`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GamePause {
    /// Pause mining while a game runs (on by default).
    pub enabled: bool,
    /// Also look in the usual game library folders.
    pub detect_libraries: bool,
    /// Program names that count as games too, e.g. `cs2.exe`, `blender`.
    pub programs: Vec<String>,
    /// Program names that never count (a launcher that lives in a games folder).
    pub ignore: Vec<String>,
    /// Start mining again this long after the last game closed, s.
    pub resume_after_s: f64,
}

impl Default for GamePause {
    fn default() -> Self {
        Self { enabled: true, detect_libraries: true, programs: Vec::new(), ignore: Vec::new(), resume_after_s: 60.0 }
    }
}

impl GamePause {
    pub fn validate(&self) -> Result<(), String> {
        for list in [&self.programs, &self.ignore] {
            if list.len() > 64 || list.iter().any(|p| p.is_empty() || p.len() > 120 || p.chars().any(char::is_control))
            {
                return Err("game lists: at most 64 program names of up to 120 characters".into());
            }
        }
        if !(self.resume_after_s.is_finite() && (0.0..=3600.0).contains(&self.resume_after_s)) {
            return Err("resume after a game must be 0–3600 s".into());
        }
        Ok(())
    }

    /// How long to wait after the last game closed: `resume_after_s` kept
    /// within 0–3600 s (the default, 60 s, if it is not a number).
    pub fn resume_after(&self) -> Duration {
        let s = self.resume_after_s;
        Duration::from_secs_f64(if s.is_nan() { Self::default().resume_after_s } else { s.clamp(0.0, 3600.0) })
    }
}

/// Folders game libraries install into (lower case, `/` separators).
const LIBRARIES: [&str; 8] = [
    "/steamapps/common/",
    "/epic games/",
    "/gog galaxy/games/",
    "/gog games/",
    "/xboxgames/",
    "/ea games/",
    "/ubisoft game launcher/games/",
    "/riot games/",
];

/// Programs that live in those folders but are not games: launchers, helpers,
/// anti-cheat services, and Steam tools that run all day.
const NOT_GAMES: [&str; 31] = [
    "epicgameslauncher",
    "epicwebhelper",
    "epiconlineservices",
    "eosoverlayrenderer",
    "unrealcefsubprocess",
    "crashreportclient",
    "riotclientservices",
    "riotclientux",
    "riotclientuxrender",
    "riotclientcrashhandler",
    "vgc",
    "vgtray",
    "battle.net",
    "agent",
    "blizzard update agent",
    "uplay",
    "upc",
    "easteamproxy",
    "unitycrashhandler32",
    "unitycrashhandler64",
    "crashpad_handler",
    // Wallpaper Engine
    "wallpaper32",
    "wallpaper64",
    "wallpaperservice32",
    "webwallpaper32",
    "webwallpaper64",
    // Recording, sound and desktop tools
    "obs64",
    "obs",
    "soundpad",
    "losslessscaling",
    "displayfusion",
];

fn stem(name: &str) -> String {
    let n = name.trim().to_ascii_lowercase();
    n.strip_suffix(".exe").map(str::to_string).unwrap_or(n)
}

/// Is this program a game by these rules? Returns its name if so.
pub fn is_game(name: &str, exe: Option<&Path>, cfg: &GamePause) -> Option<String> {
    let s = stem(name);
    if s.is_empty() || cfg.ignore.iter().any(|i| stem(i) == s) {
        return None;
    }
    if cfg.programs.iter().any(|p| stem(p) == s) {
        return Some(name.to_string());
    }
    if !cfg.detect_libraries || NOT_GAMES.contains(&s.as_str()) {
        return None;
    }
    let path = exe?.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    // Riot's and Blizzard's launchers and Epic's own folder are not games.
    if path.contains("/riot client/") || path.contains("/epic games/launcher/") {
        return None;
    }
    LIBRARIES.iter().any(|l| path.contains(l)).then(|| name.to_string())
}

/// A process's program name: the exe's file name when known (Linux cuts
/// the kernel's process name to 15 characters), else the process name.
fn process_name(p: &sysinfo::Process) -> String {
    p.exe()
        .and_then(|e| e.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.name().to_string_lossy().into_owned())
}

/// Refresh the process list in `sys` and return the first game running.
fn scan(sys: &mut System, cfg: &GamePause) -> Option<String> {
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet),
    );
    sys.processes().values().find_map(|p| is_game(&process_name(p), p.exe(), cfg))
}

/// One scan right now (for the start of Mining: no miner during a game).
pub fn scan_once(cfg: &GamePause) -> Option<String> {
    if !cfg.enabled {
        return None;
    }
    scan(&mut System::new(), cfg)
}

#[derive(Default)]
struct WatchState {
    cfg: Option<GamePause>,
    game: Option<String>,
    running: bool,
    /// The watcher has looked at least once since it started.
    scanned: bool,
}

/// Background watcher. `want` hands it the settings (never blocks).
pub struct GameWatch {
    state: Arc<Mutex<WatchState>>,
    alive: Arc<AtomicBool>,
}

const SCAN_EVERY: Duration = Duration::from_secs(4);

impl GameWatch {
    pub fn new() -> Self {
        Self { state: Arc::default(), alive: Arc::new(AtomicBool::new(true)) }
    }

    /// Watch with these settings; `None` (or disabled) stops watching.
    pub fn want(&self, cfg: Option<&GamePause>) {
        let cfg = cfg.filter(|c| c.enabled).cloned();
        let spawn = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if cfg.is_none() {
                s.game = None;
                s.scanned = false;
            }
            s.cfg = cfg;
            let spawn = s.cfg.is_some() && !s.running;
            if spawn {
                s.running = true;
            }
            spawn
        };
        if spawn {
            let (state, alive) = (Arc::clone(&self.state), Arc::clone(&self.alive));
            let started = std::thread::Builder::new().name("game-watch".into()).spawn(move || watch_loop(state, alive));
            // Not started: not running, so the next call tries again.
            if started.is_err() {
                self.state.lock().unwrap_or_else(|e| e.into_inner()).running = false;
            }
        }
    }

    /// The watcher has a result (it looked at least once since it started).
    pub fn scanned(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).scanned
    }

    /// The game running right now, if any.
    pub fn game(&self) -> Option<String> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).game.clone()
    }

    #[cfg(test)]
    fn set_game(&self, g: Option<&str>) {
        self.state.lock().unwrap().game = g.map(str::to_string);
    }
}

impl Default for GameWatch {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for GameWatch {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
    }
}

fn watch_loop(state: Arc<Mutex<WatchState>>, alive: Arc<AtomicBool>) {
    let mut sys = System::new();
    let mut last: Option<Instant> = None;
    loop {
        let cfg = {
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            match (&s.cfg, alive.load(Ordering::Relaxed)) {
                (Some(c), true) => c.clone(),
                _ => {
                    s.running = false;
                    s.game = None;
                    s.scanned = false;
                    return;
                }
            }
        };
        if last.is_none_or(|t| t.elapsed() >= SCAN_EVERY) {
            last = Some(Instant::now());
            let game = scan(&mut sys, &cfg);
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            s.game = game;
            s.scanned = true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Pause / resume decisions with the resume delay.
#[derive(Debug, Default)]
pub struct PauseGate {
    paused_for: Option<String>,
    /// When the last game was seen closing.
    clear_since: Option<Instant>,
}

/// What changed, for the event log.
#[derive(Debug, PartialEq)]
pub enum GateChange {
    Paused(String),
    Resumed,
}

impl PauseGate {
    /// The game mining paused for.
    pub fn game(&self) -> Option<&str> {
        self.paused_for.as_deref()
    }

    /// Feed the current game (or none); returns a change if there is one.
    pub fn update(&mut self, game: Option<String>, resume_after: Duration, now: Instant) -> Option<GateChange> {
        match (game, &self.paused_for) {
            (Some(g), None) => {
                self.paused_for = Some(g.clone());
                self.clear_since = None;
                Some(GateChange::Paused(g))
            }
            (Some(g), Some(_)) => {
                self.paused_for = Some(g);
                self.clear_since = None;
                None
            }
            (None, Some(_)) => {
                let since = *self.clear_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= resume_after {
                    self.paused_for = None;
                    self.clear_since = None;
                    Some(GateChange::Resumed)
                } else {
                    None
                }
            }
            (None, None) => None,
        }
    }

    pub fn paused(&self) -> bool {
        self.paused_for.is_some()
    }

    /// Seconds until mining resumes (the game is closed, the delay runs).
    pub fn resume_in(&self, resume_after: Duration, now: Instant) -> Option<f64> {
        let since = self.clear_since?;
        Some(resume_after.saturating_sub(now.saturating_duration_since(since)).as_secs_f64())
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn scan_once_finds_a_running_program() {
        let me = std::env::current_exe().unwrap();
        let name = me.file_name().unwrap().to_string_lossy().to_string();
        let cfg = GamePause { programs: vec![name.clone()], detect_libraries: false, ..Default::default() };
        assert_eq!(scan_once(&cfg).as_deref(), Some(name.as_str()));
    }

    use super::*;
    use std::path::PathBuf;

    fn exe(p: &str) -> Option<PathBuf> {
        Some(PathBuf::from(p))
    }

    #[test]
    fn steam_tools_that_run_all_day_are_not_games() {
        let common = r"D:\SteamLibrary\steamapps\common";
        let game = |dir: &str, name: &str, cfg: &GamePause| {
            is_game(name, exe(&format!(r"{common}\{dir}\{name}")).as_deref(), cfg)
        };
        let c = GamePause::default();
        for (dir, name) in [
            ("wallpaper_engine", "wallpaper64.exe"),
            (r"wallpaper_engine\bin", "webwallpaper32.exe"),
            (r"OBS Studio\bin\64bit", "obs64.exe"),
            ("Some Game", "UnityCrashHandler64.exe"),
        ] {
            assert_eq!(game(dir, name, &c), None, "{name}");
        }
        assert!(game("Some Game", "SomeGame.exe", &c).is_some());
        // Whoever wants the card for it can still say so.
        let mine = GamePause { programs: vec!["obs64".into()], ..c };
        assert!(game(r"OBS Studio\bin\64bit", "obs64.exe", &mine).is_some());
    }

    #[test]
    fn finds_games_in_libraries_and_the_users_list() {
        let c = GamePause::default();
        let g = |name: &str, path: &str| is_game(name, exe(path).as_deref(), &c);
        assert!(g(
            "cs2.exe",
            r"D:\SteamLibrary\steamapps\common\Counter-Strike Global Offensive\game\bin\win64\cs2.exe"
        )
        .is_some());
        assert!(
            g("Witcher3.exe", r"C:\Program Files (x86)\GOG Galaxy\Games\The Witcher 3\bin\x64\witcher3.exe").is_some()
        );
        assert!(g(
            "FortniteClient-Win64-Shipping.exe",
            r"C:\Program Files\Epic Games\Fortnite\FortniteGame\Binaries\Win64\x.exe"
        )
        .is_some());
        assert!(
            g("VALORANT-Win64-Shipping.exe", r"C:\Riot Games\VALORANT\live\ShooterGame\Binaries\Win64\x.exe").is_some()
        );
        // Launchers, helpers and ordinary programs are not games.
        assert!(g("EpicGamesLauncher.exe", r"C:\Program Files (x86)\Epic Games\Launcher\Portal\Binaries\Win64\x.exe")
            .is_none());
        assert!(g("RiotClientServices.exe", r"C:\Riot Games\Riot Client\RiotClientServices.exe").is_none());
        assert!(
            g("steamwebhelper.exe", r"C:\Program Files (x86)\Steam\bin\cef\cef.win7x64\steamwebhelper.exe").is_none()
        );
        assert!(g("SRBMiner-MULTI.exe", r"C:\Miners\SRBMiner-Multi-4-0-0\SRBMiner-MULTI.exe").is_none());
        assert!(g("chrome.exe", r"C:\Program Files\Google\Chrome\Application\chrome.exe").is_none());
        // The user's lists.
        let c = GamePause { programs: vec!["Blender.exe".into()], ignore: vec!["cs2".into()], ..Default::default() };
        assert!(is_game("blender.exe", exe(r"C:\Program Files\Blender\blender.exe").as_deref(), &c).is_some());
        assert!(is_game("cs2.exe", exe(r"D:\steamapps\common\cs2\cs2.exe").as_deref(), &c).is_none());
        let off = GamePause { detect_libraries: false, ..Default::default() };
        assert!(is_game("cs2.exe", exe(r"D:\steamapps\common\cs2\cs2.exe").as_deref(), &off).is_none());
    }

    #[test]
    fn gate_pauses_at_once_and_resumes_after_the_delay() {
        let mut g = PauseGate::default();
        let t0 = Instant::now();
        let d = Duration::from_secs(60);
        assert_eq!(g.update(None, d, t0), None);
        assert_eq!(g.update(Some("cs2.exe".into()), d, t0), Some(GateChange::Paused("cs2.exe".into())));
        assert!(g.paused());
        assert_eq!(g.update(Some("cs2.exe".into()), d, t0 + Duration::from_secs(5)), None);
        // Closed: waits a minute; a game coming back cancels the countdown.
        assert_eq!(g.update(None, d, t0 + Duration::from_secs(10)), None);
        assert!((g.resume_in(d, t0 + Duration::from_secs(40)).unwrap() - 30.0).abs() < 1e-6);
        assert_eq!(g.update(Some("x".into()), d, t0 + Duration::from_secs(50)), None);
        assert_eq!(g.update(None, d, t0 + Duration::from_secs(60)), None);
        assert_eq!(g.update(None, d, t0 + Duration::from_secs(121)), Some(GateChange::Resumed));
        assert!(!g.paused());
    }

    #[test]
    fn resume_delay_stays_in_range() {
        let after = |s: f64| GamePause { resume_after_s: s, ..Default::default() }.resume_after();
        assert_eq!(after(90.0), Duration::from_secs(90));
        assert_eq!(after(-5.0), Duration::ZERO);
        assert_eq!(after(1e9), Duration::from_secs(3600));
        assert_eq!(after(f64::INFINITY), Duration::from_secs(3600));
        assert_eq!(after(f64::NAN), Duration::from_secs(60), "no panic");
    }

    #[test]
    fn watcher_runs_and_stops() {
        let w = GameWatch::new();
        w.want(Some(&GamePause::default()));
        std::thread::sleep(Duration::from_millis(300));
        assert!(w.state.lock().unwrap().running);
        w.set_game(Some("x"));
        w.want(None);
        assert_eq!(w.game(), None);
        // It stops after its current scan, which can be slow on a busy machine.
        let deadline = Instant::now() + Duration::from_secs(10);
        while w.state.lock().unwrap().running && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!w.state.lock().unwrap().running);
        assert!(GamePause::default().validate().is_ok());
    }
}
