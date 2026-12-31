//! Science mode: Folding@home through its own client (fah-client v8).
//!
//! HashHeater does not fold itself. The user installs the official client
//! (<https://foldingathome.org/start-folding/>); it runs as its own service
//! and listens on `ws://127.0.0.1:7396/api/websocket` (no auth, loopback
//! only, and no `Origin` header from a native client). HashHeater only tells
//! it to fold or pause and reads what it reports.
//!
//! Wire format (fah-client-bastet 8.3+, checked against 8.5.6):
//! - on connect the client sends its whole state: `{info, config, groups, units}`;
//! - then updates as arrays `[path…, key, value]` (`null` deletes, a list
//!   index equal to the length appends, `-2` extends a list), and the bare
//!   string `"ping"` every 15 s of silence;
//! - commands: `{"cmd":"state","state":"fold"|"pause","time":<ISO UTC>}`,
//!   `{"cmd":"config","config":{...},"time":…}`. The client drops a command
//!   whose `time` is not later (1 s resolution) than the last one of the same
//!   kind, so every command gets a strictly later second.
//!
//! Safety:
//! - A background thread owns the connection, so [`Workload::poll`] never
//!   blocks the engine tick.
//! - Dead man's switch: folding runs only while the engine renews the lease.
//!   If it runs out (engine hung), the thread pauses the client itself.
//! - The client keeps folding when its controller disconnects, so a crash of
//!   HashHeater can't pause it. A marker file says "HashHeater started this";
//!   while it exists, the next HashHeater pauses the client as soon as it
//!   connects. A clean stop pauses at once and removes the marker.
//! - HashHeater only ever pauses folding that is its own: what it started, and
//!   folding already running when Science is turned on (that becomes its own,
//!   so turning Science off pauses it). With Science off, folding the user
//!   runs is left alone, also when the machine is hot.

use super::{WorkStat, Workload, WorkloadKind};
use crate::sensors::{Availability, DeviceKind};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Where fah-client listens by default.
pub const DEFAULT_ADDR: &str = "127.0.0.1:7396";
/// Official download page.
pub const DOWNLOAD_URL: &str = "https://foldingathome.org/start-folding/";
/// Older clients have another config model (no resource groups).
const MIN_VERSION: (u32, u32) = (8, 3);

/// Where the official client is installed (Windows), if it is.
pub fn find_installed() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let base = std::env::var_os("ProgramFiles")?;
    let exe = PathBuf::from(base).join("FAHClient").join("FAHClient.exe");
    exe.is_file().then_some(exe)
}

/// The client keeps its settings and work units in the folder it runs in.
/// The installer may record one (`DataDirectory`); otherwise this fixed
/// per-user folder, so every start uses the same data.
pub fn data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    if let Some(d) = installer_data_dir() {
        return Some(d);
    }
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("FAHClient"))
}

#[cfg(windows)]
fn installer_data_dir() -> Option<PathBuf> {
    let out = std::process::Command::new("reg")
        .args(["query", r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\FAHClient", "/v", "DataDirectory"])
        .output()
        .ok()?;
    parse_reg_value(&String::from_utf8_lossy(&out.stdout)).map(PathBuf::from)
}

/// The value of a `reg query … /v Name` answer, if it is not empty.
#[cfg(any(windows, test))]
fn parse_reg_value(text: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (_, v) = l.split_once("REG_SZ")?;
        let v = v.trim();
        (!v.is_empty()).then(|| v.to_string())
    })
}

/// Start the client in the background like its Start-menu shortcut does,
/// without opening the web page, in its fixed data folder. It is not a child
/// of HashHeater: it keeps running (paused) when HashHeater closes.
pub fn launch(exe: &std::path::Path) -> anyhow::Result<()> {
    let dir = exe.parent().ok_or_else(|| anyhow::anyhow!("bad client path"))?;
    let data = data_dir().ok_or_else(|| anyhow::anyhow!("no folder for the client's data"))?;
    std::fs::create_dir_all(&data)?;
    let hide = dir.join("HideConsole.exe");
    let mut cmd = if hide.is_file() {
        let mut c = std::process::Command::new(hide);
        c.arg(exe);
        c
    } else {
        std::process::Command::new(exe)
    };
    cmd.current_dir(&data)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    cmd.spawn()?;
    Ok(())
}

/// The HashHeater team on Folding@home: everyone heating with HashHeater
/// adds up there unless they pick another team.
pub const HASHHEATER_TEAM: u32 = 1068802;

/// When Science is turned on, a client in no team joins the HashHeater team,
/// unless the user picked a team in HashHeater (0 = stay in none). A client
/// in another team is left alone, so nobody's points are taken.
fn auto_join_team(settings: &FoldingConfig, client_team: Option<u64>) -> bool {
    settings.team.is_none() && client_team == Some(0)
}

/// Folding@home identity, saved in the config file.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FoldingConfig {
    /// Folding@home user name; empty = leave the client's as it is.
    pub user: String,
    /// Team number; `None` = the HashHeater team, `Some(0)` = no team.
    pub team: Option<u32>,
    /// Passkey (32 hex characters) — a secret: never logged, never sent to
    /// other machines; empty = leave the client's as it is.
    pub passkey: String,
    /// Write user, team and passkey into the client.
    pub set_on_client: bool,
    /// What folds while Science is on.
    pub devices: FoldDevices,
}

/// Which parts of the machine fold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FoldDevices {
    /// As set in the Folding@home web control; if nothing is set there
    /// (no CPU threads, no GPU), everything that can fold.
    #[default]
    Client,
    /// Everything the client can use: the CPU and every supported GPU.
    Auto,
    Gpu,
    Cpu,
}

/// The client config that makes the default group fold on `devices`, or
/// `None` if it already does (or `devices` leaves it to the client). Other
/// groups are the user's own: listed unchanged (`{}`), because the client
/// deletes named groups missing from `config.groups`. The client merges
/// these keys into each group's config, so its other settings stay.
fn resource_config(state: &Value, devices: FoldDevices) -> Option<Value> {
    // Nothing set = no group folds on anything (a user folding only in a
    // named group must not get the default group switched on too).
    let unset = |state: &Value| {
        state["groups"].as_object().is_none_or(|gs| {
            gs.values().all(|g| {
                let c = &g["config"];
                c["cpus"].as_u64().unwrap_or(0) == 0
                    && !c["gpus"]
                        .as_object()
                        .is_some_and(|m| m.values().any(|v| v["enabled"].as_bool().unwrap_or(false)))
            })
        })
    };
    let (want_cpu, want_gpu) = match devices {
        FoldDevices::Client if !unset(state) => return None,
        FoldDevices::Client | FoldDevices::Auto => (true, true),
        FoldDevices::Gpu => (false, true),
        FoldDevices::Cpu => (true, false),
    };
    let groups = state["groups"].as_object()?;
    let info = &state["info"];
    let total = info["cpus"].as_u64().unwrap_or(1).max(1);
    let supported: Vec<&str> = info["gpus"]
        .as_object()
        .map(|m| {
            m.iter().filter(|(_, g)| g["supported"].as_bool().unwrap_or(false)).map(|(id, _)| id.as_str()).collect()
        })
        .unwrap_or_default();
    // GPU only on a machine without one would fold nothing: leave it.
    if want_gpu && !want_cpu && supported.is_empty() {
        return None;
    }
    let mut out = serde_json::Map::new();
    let mut changed = false;
    for (name, g) in groups {
        if !name.is_empty() {
            out.insert(name.clone(), json!({}));
            continue;
        }
        let cfg = &g["config"];
        let cpus_now = cfg["cpus"].as_u64().unwrap_or(0);
        // Keep the user's thread count; when turning the CPU on, all but one.
        let cpus = match (want_cpu, cpus_now) {
            (false, _) => 0,
            (true, 0) => total.saturating_sub(1).max(1),
            (true, n) => n,
        };
        let mut gpus = cfg["gpus"].as_object().cloned().unwrap_or_default();
        for id in &supported {
            let entry = gpus.entry(id.to_string()).or_insert_with(|| json!({}));
            if let Some(e) = entry.as_object_mut() {
                e.insert("enabled".into(), json!(want_gpu));
            }
        }
        let gpus = Value::Object(gpus);
        let gpus_now = if cfg["gpus"].is_object() { cfg["gpus"].clone() } else { json!({}) };
        changed |= cpus != cpus_now || gpus != gpus_now;
        out.insert(name.clone(), json!({ "cpus": cpus, "gpus": gpus }));
    }
    changed.then(|| json!({ "groups": out }))
}

impl std::fmt::Debug for FoldingConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FoldingConfig")
            .field("user", &self.user)
            .field("team", &self.team)
            .field("passkey", &if self.passkey.is_empty() { "" } else { "<redacted>" })
            .field("set_on_client", &self.set_on_client)
            .field("devices", &self.devices)
            .finish()
    }
}

impl FoldingConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.user.chars().count() > 100 || self.user.chars().any(char::is_control) {
            return Err("Folding@home user name: at most 100 characters, no control characters".into());
        }
        if self.team.is_some_and(|t| t > i32::MAX as u32) {
            return Err("Folding@home team number is too large".into());
        }
        if !self.passkey.is_empty()
            && !(self.passkey.len() == 32 && self.passkey.chars().all(|c| c.is_ascii_hexdigit()))
        {
            return Err("Folding@home passkey must be 32 hexadecimal characters".into());
        }
        Ok(())
    }

    /// The team points go to: the chosen one, else HashHeater's.
    pub fn effective_team(&self) -> u32 {
        self.team.unwrap_or(HASHHEATER_TEAM)
    }

    /// The `config` part of a config command (the team is always set).
    fn client_config(&self) -> Value {
        let mut c = serde_json::Map::new();
        if !self.user.trim().is_empty() {
            c.insert("user".into(), json!(self.user.trim()));
        }
        c.insert("team".into(), json!(self.effective_team()));
        if !self.passkey.is_empty() {
            c.insert("passkey".into(), json!(self.passkey.to_ascii_lowercase()));
        }
        Value::Object(c)
    }
}

// ---------------------------------------------------------------- state ----

/// Apply one message from the client to the mirrored state.
fn apply_message(state: &mut Value, msg: Value) {
    match msg {
        Value::Object(_) => *state = msg, // full state
        Value::Array(update) => apply_update(state, update),
        _ => {} // "ping"
    }
}

/// `[path…, key, value]`, like the official web control's applier.
fn apply_update(state: &mut Value, mut update: Vec<Value>) {
    if update.len() < 2 {
        return;
    }
    let value = update.pop().unwrap_or(Value::Null);
    let key = update.pop().unwrap_or(Value::Null);
    let mut obj = state;
    for (i, step) in update.iter().enumerate() {
        let next_is_index = update.get(i + 1).unwrap_or(&key).is_i64();
        let fresh = || if next_is_index { Value::Array(Vec::new()) } else { Value::Object(Default::default()) };
        obj = match (obj, step) {
            (Value::Object(m), Value::String(k)) => m.entry(k.clone()).or_insert_with(fresh),
            (Value::Array(a), Value::Number(n)) => match n.as_u64().and_then(|i| a.get_mut(i as usize)) {
                Some(v) => v,
                None => return,
            },
            (o @ Value::Null, Value::String(k)) => {
                *o = Value::Object(Default::default());
                o.as_object_mut().map(|m| m.entry(k.clone()).or_insert_with(fresh)).expect("just made")
            }
            _ => return,
        };
    }
    match (obj, key) {
        (Value::Array(a), Value::Number(n)) => match n.as_i64() {
            Some(-2) => {
                if let Value::Array(more) = value {
                    a.extend(more);
                }
            }
            Some(-1) => a.push(value),
            Some(i) if i >= 0 => {
                let i = i as usize;
                if value.is_null() {
                    if i < a.len() {
                        a.remove(i);
                    }
                } else if i < a.len() {
                    a[i] = value;
                } else if i == a.len() {
                    a.push(value);
                }
            }
            _ => {}
        },
        (Value::Object(m), Value::String(k)) => {
            if value.is_null() {
                m.remove(&k);
            } else {
                m.insert(k, value);
            }
        }
        (o @ Value::Null, Value::String(k)) if !value.is_null() => {
            let mut m = serde_json::Map::new();
            m.insert(k, value);
            *o = Value::Object(m);
        }
        _ => {}
    }
}

/// What the client uses for folding, or will once Science is on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Resources {
    pub cpus: bool,
    pub gpus: bool,
}

/// The parts of the client's state HashHeater cares about.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClientView {
    pub resources: Resources,
    /// Progress of the main running unit, 0..1.
    pub progress: Option<f64>,
    /// Its remaining time, s.
    pub eta_s: Option<f64>,
    /// Every running unit (GPU ones first).
    pub units: Vec<UnitView>,
    /// Everything the Science page shows: version, folding, points per day,
    /// units done, the client's user and team (not the passkey).
    pub details: FoldingDetails,
}

/// The Folding@home web control (it talks to the client on this machine).
pub const WEB_CONTROL: &str = "https://app.foldingathome.org/";

/// What the Science page shows about the client (`GET /api/workload/science/status`).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct FoldingDetails {
    pub connected: bool,
    pub version: String,
    /// Some group is set to fold.
    pub folding: bool,
    /// CPU threads the client folds on / the machine has.
    pub cpus: u64,
    pub cpus_total: u64,
    pub gpus: Vec<FoldingGpu>,
    /// Every unit the client holds, running ones first.
    pub units: Vec<UnitDetail>,
    pub ppd: f64,
    pub units_done: Option<usize>,
    /// Points of the credited units in the client's log.
    pub points_done: Option<f64>,
    pub user: String,
    pub team: Option<u64>,
    pub passkey_set: bool,
    pub web_control: &'static str,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct FoldingGpu {
    pub id: String,
    pub description: String,
    pub supported: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct UnitDetail {
    pub number: Option<u64>,
    pub project: Option<u64>,
    /// `run/clone/gen`, e.g. `3/41/17`.
    pub prcg: Option<String>,
    pub gpu: bool,
    pub cpus: u64,
    /// The client's state: RUN, DOWNLOAD, UPLOAD, …
    pub state: String,
    pub pause_reason: Option<String>,
    pub progress: Option<f64>,
    pub eta_s: Option<f64>,
    pub ppd: f64,
    /// Base points for the unit.
    pub credit: Option<f64>,
    /// Seconds the unit ran in its earlier runs: the client adds a run when
    /// its core stops (it stays the same while the core runs).
    pub run_time_s: Option<f64>,
    /// When the core last started on it (ISO 8601, UTC), if running.
    pub start_time: Option<String>,
    /// Seconds from assignment until the unit expires / earns no bonus.
    pub deadline_s: Option<f64>,
    pub timeout_s: Option<f64>,
}

/// One running work unit.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UnitView {
    /// Folds on a graphics card (else on the CPU).
    pub gpu: bool,
    pub ppd: f64,
    pub progress: Option<f64>,
    pub eta_s: Option<f64>,
}

fn parse_version(v: &str) -> Option<(u32, u32)> {
    let mut it = v.split('.');
    Some((it.next()?.trim().parse().ok()?, it.next()?.trim().parse().ok()?))
}

/// `"1d 3h"`, `"2h 15m"`, `"5m 30s"`, `"45s"` → seconds.
fn parse_eta(s: &str) -> Option<f64> {
    let mut total = 0.0;
    let mut any = false;
    for tok in s.split_whitespace() {
        let (num, unit) = tok.split_at(tok.find(|c: char| c.is_ascii_alphabetic())?);
        let n: f64 = num.parse().ok()?;
        total += n * match unit {
            "d" => 86_400.0,
            "h" => 3600.0,
            "m" => 60.0,
            "s" => 1.0,
            _ => return None,
        };
        any = true;
    }
    any.then_some(total)
}

/// What the client's groups are set to fold on.
fn resources(groups: &[&Value], info: &Value) -> Resources {
    let supported = |id: &str| info["gpus"][id]["supported"].as_bool().unwrap_or(false);
    let gpus = |g: &Value| {
        g["gpus"]
            .as_object()
            .is_some_and(|m| m.iter().any(|(id, v)| v["enabled"].as_bool().unwrap_or(false) && supported(id)))
    };

    Resources { cpus: groups.iter().any(|g| g["cpus"].as_u64().unwrap_or(0) > 0), gpus: groups.iter().any(|g| gpus(g)) }
}

/// What folds once `change` (from [`resource_config`]) is made: Science makes
/// it when it is turned on. While the client folds, also what it uses now.
fn planned_resources(state: &Value, view: &ClientView, change: Option<&Value>) -> Resources {
    let Some(change) = change.and_then(|c| c["groups"].as_object()) else { return view.resources };
    let config = |(name, new): (&String, &Value)| {
        let mut c = state["groups"][name]["config"].clone();
        for (k, v) in new.as_object().into_iter().flatten() {
            c[k] = v.clone();
        }
        c
    };
    let groups: Vec<Value> = change.iter().map(config).collect();
    let planned = resources(&groups.iter().collect::<Vec<_>>(), &state["info"]);

    Resources {
        cpus: planned.cpus || view.details.folding && view.resources.cpus,
        gpus: planned.gpus || view.details.folding && view.resources.gpus,
    }
}

/// Each group's config; before 8.3 settings lived in the top-level config.
fn group_configs(state: &Value) -> Vec<&Value> {
    let groups: Vec<&Value> =
        state["groups"].as_object().map(|g| g.values().map(|g| &g["config"]).collect()).unwrap_or_default();
    if groups.is_empty() {
        vec![&state["config"]]
    } else {
        groups
    }
}

/// A unit that folds right now (running and not paused).
fn is_running(u: &Value) -> bool {
    u["state"] == "RUN" && u.get("pause_reason").is_none_or(Value::is_null)
}

fn on_gpu(u: &Value) -> bool {
    u["gpus"].as_array().is_some_and(|g| !g.is_empty())
}

fn unit_view(u: &Value) -> UnitView {
    UnitView {
        gpu: on_gpu(u),
        ppd: u["ppd"].as_f64().unwrap_or(0.0),
        progress: u["wu_progress"].as_f64(),
        eta_s: u["eta"].as_str().and_then(parse_eta),
    }
}

fn unit_detail(u: &Value) -> UnitDetail {
    let a = &u["assignment"];
    let wu = &u["wu"];
    let prcg = match (wu["run"].as_u64(), wu["clone"].as_u64(), wu["gen"].as_u64()) {
        (Some(r), Some(c), Some(g)) => Some(format!("{r}/{c}/{g}")),
        _ => None,
    };
    UnitDetail {
        number: u["number"].as_u64(),
        project: a["project"].as_u64(),
        prcg,
        gpu: on_gpu(u),
        cpus: u["cpus"].as_u64().unwrap_or(0),
        state: u["state"].as_str().unwrap_or_default().to_string(),
        pause_reason: u["pause_reason"].as_str().map(str::to_string),
        progress: u["wu_progress"].as_f64(),
        eta_s: u["eta"].as_str().and_then(parse_eta),
        ppd: u["ppd"].as_f64().unwrap_or(0.0),
        credit: a["credit"].as_f64(),
        run_time_s: u["run_time"].as_f64(),
        start_time: u["start_time"].as_str().map(str::to_string),
        deadline_s: a["deadline"].as_f64(),
        timeout_s: a["timeout"].as_f64(),
    }
}

/// Units and points credited in the client's log (`None` before it is sent).
fn credited(state: &Value) -> (Option<usize>, Option<f64>) {
    let credited: Option<Vec<&Value>> =
        state["wus"].as_array().map(|w| w.iter().filter(|u| u["result"] == "credited").collect());
    let units_done = credited.as_ref().map(Vec::len);
    let points_done = credited
        .as_ref()
        .map(|c| c.iter().filter_map(|u| u["credit"].as_f64().or_else(|| u["assignment"]["credit"].as_f64())).sum());
    (units_done, points_done)
}

/// The machine's GPUs, and whether some group folds on each.
fn gpu_details(info: &Value, groups: &[&Value]) -> Vec<FoldingGpu> {
    let gpu_cfg = |id: &str| groups.iter().any(|g| g["gpus"][id]["enabled"].as_bool().unwrap_or(false));
    info["gpus"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(id, g)| FoldingGpu {
                    id: id.clone(),
                    description: g["description"].as_str().unwrap_or(id).to_string(),
                    supported: g["supported"].as_bool().unwrap_or(false),
                    enabled: gpu_cfg(id),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn summarize(state: &Value) -> ClientView {
    let info = &state["info"];
    let groups = group_configs(state);
    let folding = groups.iter().any(|g| !g["paused"].as_bool().unwrap_or(true));
    let units = state["units"].as_array().map(Vec::as_slice).unwrap_or_default();
    let running: Vec<&Value> = units.iter().filter(|u| is_running(u)).collect();
    let ppd = running.iter().filter_map(|u| u["ppd"].as_f64()).sum();
    let main =
        running.iter().max_by(|a, b| a["ppd"].as_f64().unwrap_or(0.0).total_cmp(&b["ppd"].as_f64().unwrap_or(0.0)));
    let mut unit_views: Vec<UnitView> = running.iter().map(|u| unit_view(u)).collect();
    unit_views.sort_by(|a, b| b.gpu.cmp(&a.gpu).then(b.ppd.total_cmp(&a.ppd)));
    let (units_done, points_done) = credited(state);
    let mut all: Vec<UnitDetail> = units.iter().map(unit_detail).collect();
    all.sort_by_key(|u| (u.state != "RUN", !u.gpu));
    let details = FoldingDetails {
        connected: true,
        version: info["version"].as_str().unwrap_or_default().to_string(),
        folding,
        cpus: groups.iter().filter_map(|g| g["cpus"].as_u64()).sum(),
        cpus_total: info["cpus"].as_u64().unwrap_or(0),
        gpus: gpu_details(info, &groups),
        units: all,
        ppd,
        units_done,
        points_done,
        user: state["config"]["user"].as_str().unwrap_or_default().to_string(),
        team: state["config"]["team"].as_u64(),
        passkey_set: state["config"]["passkey"].as_str().is_some_and(|p| !p.is_empty()),
        web_control: WEB_CONTROL,
    };
    ClientView {
        resources: resources(&groups, info),
        progress: main.and_then(|u| u["wu_progress"].as_f64()),
        eta_s: main.and_then(|u| u["eta"].as_str()).and_then(parse_eta),
        units: unit_views,
        details,
    }
}

// ------------------------------------------------------------- commands ----

/// Unix seconds → `2026-12-29T12:00:00.000Z`.
fn iso_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

fn unix_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Gives every command of a kind a strictly later second than the last one.
#[derive(Default)]
struct Clock {
    state: u64,
    config: u64,
}

impl Clock {
    fn next(last: &mut u64) -> String {
        let t = unix_secs().max(*last + 1);
        *last = t;
        iso_utc(t)
    }
    fn state_cmd(&mut self, state: &str) -> Value {
        json!({"cmd": "state", "state": state, "time": Self::next(&mut self.state)})
    }
    fn config_cmd(&mut self, config: Value) -> Value {
        json!({"cmd": "config", "config": config, "time": Self::next(&mut self.config)})
    }
}

// --------------------------------------------------------------- worker ----

#[derive(Default)]
struct Inner {
    // Set by the workload.
    started: bool,
    lease: Option<Instant>,
    settings: FoldingConfig,
    exit: bool,
    // Set by the worker.
    connected: bool,
    view: ClientView,
    /// HashHeater set the client folding and hasn't seen it pause yet.
    owned: bool,
    /// Pause commands sent (for `stop` to wait on).
    pauses_sent: u64,
}

struct Shared {
    inner: Mutex<Inner>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// What the worker should send now.
#[derive(Debug, PartialEq)]
enum Action {
    Fold,
    Pause,
    /// Folding stopped as wanted: forget we own it.
    Release,
    Nothing,
}

/// Pure decision: should the client fold or pause?
fn decide(started: bool, leased: bool, owned: bool, folding: bool) -> Action {
    if started && leased {
        // Folding the user started before Science was on becomes ours too, so
        // a guard trip, a stop or a hung engine pause it like any of our work.
        if folding && owned {
            Action::Nothing
        } else {
            Action::Fold
        }
    } else if owned {
        if folding {
            Action::Pause
        } else {
            Action::Release
        }
    } else {
        Action::Nothing
    }
}

type Socket = tungstenite::WebSocket<TcpStream>;

const READ_TIMEOUT: Duration = Duration::from_millis(200);
const RETRY: Duration = Duration::from_secs(2);
/// The client pings every 15 s; this much silence means it is gone.
const SILENCE: Duration = Duration::from_secs(40);
/// Re-send fold/pause if the client didn't follow (someone else paused it).
const RESEND: Duration = Duration::from_secs(10);

fn connect(addr: SocketAddr) -> Result<Socket, String> {
    let stream = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).map_err(|e| e.to_string())?;
    stream.set_write_timeout(Some(Duration::from_secs(2))).map_err(|e| e.to_string())?;
    stream.set_nodelay(true).ok();
    let url = format!("ws://{addr}/api/websocket");
    let (ws, _) = tungstenite::client(url.as_str(), stream).map_err(|e| e.to_string())?;
    ws.get_ref().set_read_timeout(Some(READ_TIMEOUT)).map_err(|e| e.to_string())?;
    Ok(ws)
}

fn send(ws: &mut Socket, v: &Value) -> Result<(), String> {
    ws.send(tungstenite::Message::Text(v.to_string().into())).map_err(|e| e.to_string())
}

fn set_marker(path: &Option<PathBuf>, owned: bool) {
    let Some(p) = path else { return };
    if owned {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(p, b"HashHeater set Folding@home folding; pause it if HashHeater is not running it\n");
    } else {
        let _ = std::fs::remove_file(p);
    }
}

fn worker(shared: Arc<Shared>, addr: SocketAddr, marker: Option<PathBuf>) {
    let mut clock = Clock::default();
    loop {
        if shared.lock().exit {
            return;
        }
        let mut ws = match connect(addr) {
            Ok(ws) => ws,
            Err(_) => {
                let mut g = shared.lock();
                g.connected = false;
                let _ = shared.wake.wait_timeout(g, RETRY);
                continue;
            }
        };
        // A lost connection is retried below; the reason is not shown anywhere.
        let _ = session(&shared, &mut ws, &mut clock, &marker);
        let _ = ws.close(None);
        let _ = ws.flush();
        let mut g = shared.lock();
        g.connected = false;
        if g.exit {
            return;
        }
        let _ = shared.wake.wait_timeout(g, RETRY);
    }
}

/// One connection: mirror the state, follow the lease. Returns on error or exit.
fn session(shared: &Shared, ws: &mut Socket, clock: &mut Clock, marker: &Option<PathBuf>) -> Result<(), String> {
    let mut state = Value::Null;
    let mut last_msg = Instant::now();
    let mut last_fold: Option<Instant> = None;
    let mut last_pause: Option<Instant> = None;
    let mut applied: Option<FoldingConfig> = None;
    let mut team_joined = false;
    let mut last_resources: Option<(Value, Instant)> = None;
    send(ws, &json!({"cmd": "wus", "enable": true}))?;
    loop {
        match ws.read() {
            Ok(tungstenite::Message::Text(t)) => {
                last_msg = Instant::now();
                if let Ok(v) = serde_json::from_str::<Value>(&t) {
                    apply_message(&mut state, v);
                }
            }
            Ok(tungstenite::Message::Close(_)) => return Err("Folding@home client closed the connection".into()),
            Ok(_) => last_msg = Instant::now(),
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(e.to_string()),
        }
        if last_msg.elapsed() > SILENCE {
            return Err("Folding@home client went silent".into());
        }
        let have_state = state.get("info").is_some();
        let mut view = if have_state { summarize(&state) } else { ClientView::default() };
        let mut g = shared.lock();
        g.connected = have_state;
        if !have_state {
            continue;
        }
        let now = Instant::now();
        let leased = g.lease.is_some_and(|l| now < l);
        let action = if g.exit {
            decide(false, false, g.owned, view.details.folding)
        } else {
            decide(g.started, leased, g.owned, view.details.folding)
        };
        // Told to fold but not confirmed yet: it may be about to.
        let action = if action == Action::Release && last_fold.is_some() { Action::Pause } else { action };
        let due = |last: Option<Instant>| last.is_none_or(|t| now.duration_since(t) >= RESEND);
        let settings = g.settings.clone();
        let exiting = g.exit;
        let client_team = view.details.team;
        let science_on = g.started;
        let change = resource_config(&state, g.settings.devices);
        view.resources = planned_resources(&state, &view, change.as_ref());
        g.view = view;
        match action {
            Action::Fold if due(last_fold) => {
                if !g.owned {
                    g.owned = true;
                    set_marker(marker, true);
                }
                drop(g);
                last_fold = Some(now);
                last_pause = None;
                send(ws, &clock.state_cmd("fold"))?;
            }
            Action::Pause if due(last_pause) => {
                drop(g);
                last_pause = Some(now);
                last_fold = None;
                send(ws, &clock.state_cmd("pause"))?;
                shared.lock().pauses_sent += 1;
                shared.wake.notify_all();
            }
            Action::Release => {
                g.owned = false;
                set_marker(marker, false);
                drop(g);
                shared.wake.notify_all();
                if exiting {
                    return Ok(());
                }
            }
            Action::Nothing if exiting => return Ok(()),
            _ => drop(g),
        }
        // Identity: once per change and connection.
        if settings.set_on_client && applied.as_ref() != Some(&settings) {
            send(ws, &clock.config_cmd(settings.client_config()))?;
            applied = Some(settings);
        } else if science_on && auto_join_team(&settings, client_team) && !team_joined {
            send(ws, &clock.config_cmd(json!({ "team": HASHHEATER_TEAM })))?;
            team_joined = true;
        }
        // CPU / GPU choice: while Science is on, at most every RESEND.
        if let Some(r) = change.filter(|_| science_on && !exiting) {
            let again = last_resources.as_ref().is_none_or(|(v, t)| *v != r || now.duration_since(*t) >= RESEND);
            if again {
                send(ws, &clock.config_cmd(r.clone()))?;
                last_resources = Some((r, now));
            }
        }
    }
}

// ------------------------------------------------------------- workload ----

/// Folding@home through the user's own fah-client.
pub struct FoldingAtHome {
    shared: Arc<Shared>,
    handle: Option<JoinHandle<()>>,
    /// Copies from the worker, refreshed in `poll`.
    connected: bool,
    view: ClientView,
}

/// Reads the client's details for the API, from any thread.
#[derive(Clone)]
pub struct FoldingHandle(Arc<Shared>);

impl FoldingHandle {
    pub fn details(&self) -> FoldingDetails {
        let g = self.0.lock();
        if g.connected {
            g.view.details.clone()
        } else {
            FoldingDetails { web_control: WEB_CONTROL, ..Default::default() }
        }
    }
}

impl FoldingAtHome {
    pub fn handle(&self) -> FoldingHandle {
        FoldingHandle(Arc::clone(&self.shared))
    }

    /// Talks to the client on this machine; remembers what it started in
    /// HashHeater's data folder.
    pub fn new() -> Self {
        let marker = crate::config::data_dir().map(|d| d.join("folding-started"));
        Self::with(DEFAULT_ADDR.parse().expect("valid address"), marker)
    }

    /// `marker`: file that survives a crash of HashHeater (`None` = none).
    pub fn with(addr: SocketAddr, marker: Option<PathBuf>) -> Self {
        // Started by a HashHeater that didn't stop cleanly: pause it on connect.
        let owned = marker.as_ref().is_some_and(|p| p.exists());
        let shared =
            Arc::new(Shared { inner: Mutex::new(Inner { owned, ..Default::default() }), wake: Condvar::new() });
        let s = shared.clone();
        let handle =
            std::thread::Builder::new().name("hashheater-folding".into()).spawn(move || worker(s, addr, marker)).ok();
        Self { shared, handle, connected: false, view: ClientView::default() }
    }

    fn refresh(&mut self) {
        let g = self.shared.lock();
        self.connected = g.connected;
        self.view = g.view.clone();
    }

    /// Wait (bounded) until the worker has paused what HashHeater started.
    fn wait_paused(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut g = self.shared.lock();
        let sent = g.pauses_sent;
        while g.connected && g.owned && g.pauses_sent == sent {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            g = self.shared.wake.wait_timeout(g, left).map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0);
        }
    }
}

impl Default for FoldingAtHome {
    fn default() -> Self {
        Self::new()
    }
}

impl Workload for FoldingAtHome {
    fn kind(&self) -> WorkloadKind {
        WorkloadKind::FoldingAtHome
    }

    fn label(&self) -> String {
        if self.view.details.version.is_empty() {
            "Folding@home".into()
        } else {
            format!("Folding@home {}", self.view.details.version)
        }
    }

    fn availability(&self) -> Availability {
        if !self.connected {
            return Availability::Unavailable {
                reason: "Folding@home client not running".into(),
                hint: Some(format!(
                    "Install the official Folding@home client from {DOWNLOAD_URL} and start it; \
                     HashHeater finds it on {DEFAULT_ADDR} by itself."
                )),
            };
        }
        match parse_version(&self.view.details.version) {
            Some(v) if v >= MIN_VERSION => {}
            _ => {
                return Availability::Unavailable {
                    reason: format!("Folding@home client {} is too old", self.view.details.version),
                    hint: Some(format!("Update it to version 8.3 or newer from {DOWNLOAD_URL}")),
                }
            }
        }
        if !self.view.resources.cpus && !self.view.resources.gpus {
            return Availability::unavailable(
                "Folding@home has no CPU or GPU enabled",
                Some("Enable CPUs or a GPU in the Folding@home client's settings"),
            );
        }
        Availability::Available
    }

    fn heats(&self) -> &'static [DeviceKind] {
        match self.view.resources {
            Resources { cpus: true, gpus: true } => &[DeviceKind::Cpu, DeviceKind::Gpu],
            Resources { cpus: false, gpus: true } => &[DeviceKind::Gpu],
            Resources { cpus: true, gpus: false } => &[DeviceKind::Cpu],
            // Unknown: insist on both.
            Resources { cpus: false, gpus: false } => &[DeviceKind::Cpu, DeviceKind::Gpu],
        }
    }

    fn start(&mut self, _intensity: f64, lease: Instant) -> anyhow::Result<()> {
        self.refresh();
        if !self.connected {
            anyhow::bail!("the Folding@home client is not running");
        }
        let mut g = self.shared.lock();
        g.started = true;
        g.lease = Some(lease);
        drop(g);
        self.shared.wake.notify_all();
        Ok(())
    }

    fn set_intensity(&mut self, _intensity: f64) {}

    fn renew(&mut self, until: Instant) {
        self.shared.lock().lease = Some(until);
    }

    fn stop(&mut self) {
        let mut g = self.shared.lock();
        let was = g.started;
        g.started = false;
        g.lease = None;
        drop(g);
        if was {
            self.shared.wake.notify_all();
            // The worker reads every 200 ms; a pause goes out well within this.
            self.wait_paused(Duration::from_secs(1));
        }
    }

    fn running(&self) -> bool {
        let g = self.shared.lock();
        g.started && g.connected && g.lease.is_some_and(|l| Instant::now() < l)
    }

    fn started(&self) -> bool {
        self.shared.lock().started
    }

    fn effective(&self) -> f64 {
        if self.running() && self.view.details.folding {
            1.0
        } else {
            0.0
        }
    }

    fn configure(&mut self, cfg: &super::WorkloadConfig) {
        let mut g = self.shared.lock();
        if g.settings != cfg.folding {
            g.settings = cfg.folding.clone();
        }
    }

    fn poll(&mut self) {
        self.refresh();
    }

    fn stats(&self) -> Vec<WorkStat> {
        if !self.connected {
            return Vec::new();
        }
        let stat = |id: &str, label: &str, value: f64, unit: &str| WorkStat {
            id: id.into(),
            label: label.into(),
            value,
            unit: unit.into(),
        };
        let mut out = vec![stat("ppd", "Points per day", self.view.details.ppd, "PPD")];
        if let Some(n) = self.view.details.units_done {
            out.push(stat("units_done", "Work units done", n as f64, "WU"));
        }
        if self.view.units.len() <= 1 {
            if let Some(p) = self.view.progress {
                out.push(stat("progress", "Current unit", p * 100.0, "%"));
            }
            if let Some(e) = self.view.eta_s {
                out.push(stat("eta", "Unit ETA", e / 60.0, "min"));
            }
            return out;
        }
        // Several units (CPU and GPU fold side by side): one pair each.
        let mut seen = [0usize; 2];
        for u in &self.view.units {
            let (dev, label) = if u.gpu { ("gpu", "GPU") } else { ("cpu", "CPU") };
            let n = &mut seen[usize::from(u.gpu)];
            *n += 1;
            let (id, name) = if *n == 1 {
                (dev.to_string(), label.to_string())
            } else {
                (format!("{dev}{n}"), format!("{label} {n}"))
            };
            if let Some(p) = u.progress {
                out.push(stat(&format!("progress_{id}"), &format!("{name} unit"), p * 100.0, "%"));
            }
            if let Some(e) = u.eta_s {
                out.push(stat(&format!("eta_{id}"), &format!("{name} ETA"), e / 60.0, "min"));
            }
        }
        out
    }

    fn adjustable(&self) -> bool {
        false
    }
    fn identity(&self) -> Option<super::ClientIdentity> {
        self.connected.then(|| super::ClientIdentity {
            user: self.view.details.user.clone(),
            team: self.view.details.team,
            passkey_set: self.view.details.passkey_set,
        })
    }
    fn action(&self) -> Option<crate::sensors::ProviderAction> {
        if self.connected {
            return None;
        }
        Some(match find_installed() {
            Some(_) => crate::sensors::ProviderAction::Start {
                label: "Start Folding@home".into(),
                note: Some("Starts the client paused in the background; HashHeater folds only in Science mode.".into()),
            },
            None => crate::sensors::ProviderAction::Install {
                label: "Download Folding@home".into(),
                url: DOWNLOAD_URL.into(),
            },
        })
    }
}

impl Drop for FoldingAtHome {
    fn drop(&mut self) {
        self.stop();
        self.shared.lock().exit = true;
        self.shared.wake.notify_all();
        if let Some(h) = self.handle.take() {
            // Exits after pausing what it started, or at once when offline.
            let deadline = Instant::now() + Duration::from_secs(2);
            while !h.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if h.is_finished() {
                let _ = h.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_the_hashheater_team_only_from_no_team() {
        let default = FoldingConfig::default();
        assert!(auto_join_team(&default, Some(0)), "no team yet: join HashHeater");
        assert!(!auto_join_team(&default, Some(4321)), "another team: leave it");
        assert!(!auto_join_team(&default, Some(HASHHEATER_TEAM as u64)), "already in");
        assert!(!auto_join_team(&default, None), "unknown: don't touch");
        let none = FoldingConfig { team: Some(0), ..Default::default() };
        assert!(!auto_join_team(&none, Some(0)), "the user chose no team");
    }

    #[test]
    fn reads_the_installer_data_folder() {
        let set = "\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\FAHClient\r\n    DataDirectory    REG_SZ    C:\\ProgramData\\FAHClient\r\n";
        assert_eq!(parse_reg_value(set).as_deref(), Some("C:\\ProgramData\\FAHClient"));
        let empty = "\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\FAHClient\r\n    DataDirectory    REG_SZ    \r\n";
        assert_eq!(parse_reg_value(empty), None);
    }
    use std::net::TcpListener;
    use std::sync::mpsc;

    const INITIAL: &str = r#"{"info":{"version":"8.5.6","os":"win32","cpu":"AMD64","cpus":16,
      "gpus":{"gpu:01:00:00":{"vendor":4318,"device":11904,"type":"nvidia","supported":true,
        "description":"GeForce RTX","cuda":{"platform":0,"device":0,"compute":"12.0","driver":"12.8"}}},
      "id":"test-id","account":""},
     "config":{"user":"Anonymous","team":0,"passkey":"","cause":"any"},
     "groups":{"":{"config":{"on_idle":false,"on_battery":true,"keep_awake":true,"paused":false,
       "finish":false,"beta":false,"cuda":true,"hip":true,"key":0,"cpus":15,
       "gpus":{"gpu:01:00:00":{"enabled":true}}}}},
     "units":[
      {"number":12,"group":"","cpus":1,"gpus":["gpu:01:00:00"],"state":"RUN","paused":false,
       "id":"unit-a","run_time":3600,"assignment":{"project":18201,"credit":250000,"deadline":172800},
       "wu":{"run":3,"clone":41,"gen":17},"wu_progress":0.412,"eta":"1h 25m","ppd":4123456},
      {"number":13,"group":"","cpus":14,"gpus":[],"state":"RUN","paused":false,
       "id":"unit-b","run_time":1200,"wu_progress":0.15,"eta":"3h 10m","ppd":250000}]}"#;

    fn initial() -> Value {
        serde_json::from_str(INITIAL).unwrap()
    }

    #[test]
    fn folds_on_the_chosen_devices() {
        let s = initial(); // 15 CPU threads and the GPU folding
        assert_eq!(resource_config(&s, FoldDevices::Auto), None, "already folding on both");
        assert_eq!(resource_config(&s, FoldDevices::Client), None, "the client's own choice");
        let mut nothing = s.clone();
        nothing["groups"][""]["config"]["cpus"] = json!(0);
        nothing["groups"][""]["config"]["gpus"]["gpu:01:00:00"]["enabled"] = json!(false);
        let c = resource_config(&nothing, FoldDevices::Client).unwrap();
        assert_eq!(
            (c["groups"][""]["cpus"].clone(), c["groups"][""]["gpus"]["gpu:01:00:00"]["enabled"].clone()),
            (json!(15), json!(true)),
            "nothing set: everything"
        );
        let mut named = nothing.clone();
        named["groups"]["night"] = json!({"config": {"cpus": 8, "gpus": {}}});
        assert_eq!(resource_config(&named, FoldDevices::Client), None, "folding in a named group counts as set");
        let gpu = resource_config(&s, FoldDevices::Gpu).unwrap();
        assert_eq!(gpu["groups"][""]["cpus"], 0);
        assert_eq!(gpu["groups"][""]["gpus"]["gpu:01:00:00"]["enabled"], true);
        let cpu = resource_config(&s, FoldDevices::Cpu).unwrap();
        assert_eq!(cpu["groups"][""]["cpus"], 15, "keeps the user's thread count");
        assert_eq!(cpu["groups"][""]["gpus"]["gpu:01:00:00"]["enabled"], false);
        // Back from GPU-only: the CPU gets all threads but one.
        let mut off = s.clone();
        off["groups"][""]["config"]["cpus"] = json!(0);
        assert_eq!(resource_config(&off, FoldDevices::Auto).unwrap()["groups"][""]["cpus"], 15);
        // Named groups are listed but left alone (the client deletes missing ones).
        let mut two = off.clone();
        two["groups"]["night"] = json!({"config": {"cpus": 0, "gpus": {}}});
        let c = resource_config(&two, FoldDevices::Auto).unwrap();
        assert_eq!(c["groups"]["night"], json!({}));
        assert_eq!(c["groups"][""]["cpus"], 15);
        // No GPU: a missing "gpus" key counts as none, so nothing is resent.
        let mut cpu_only = s.clone();
        cpu_only["info"]["gpus"] = json!({});
        cpu_only["groups"][""]["config"].as_object_mut().unwrap().remove("gpus");
        assert_eq!(resource_config(&cpu_only, FoldDevices::Auto), None);
        assert_eq!(resource_config(&cpu_only, FoldDevices::Gpu), None, "GPU only without a GPU: leave it");
    }

    #[test]
    fn sees_every_running_unit() {
        let v = summarize(&initial());
        let got: Vec<(bool, Option<f64>)> = v.units.iter().map(|u| (u.gpu, u.progress)).collect();
        assert_eq!(got, [(true, Some(0.412)), (false, Some(0.15))], "GPU first, then the CPU unit");
        assert_eq!(v.units[1].eta_s, Some(190.0 * 60.0));
        let d = &v.details;
        assert_eq!((d.cpus, d.cpus_total, d.gpus.len()), (15, 16, 1));
        assert!(d.gpus[0].enabled && d.gpus[0].supported);
        assert_eq!(d.units[0].project, Some(18201));
        assert_eq!(d.units[0].prcg.as_deref(), Some("3/41/17"));
        assert!(d.units[0].gpu && !d.units[1].gpu);
    }

    fn apply(state: &mut Value, line: &str) {
        apply_message(state, serde_json::from_str(line).unwrap());
    }

    #[test]
    fn summarizes_the_initial_state() {
        let v = summarize(&initial());
        assert_eq!(v.details.version, "8.5.6");
        assert!(v.details.folding);
        assert_eq!(v.resources, Resources { cpus: true, gpus: true });
        assert_eq!(v.details.ppd, 4_373_456.0);
        assert_eq!(v.units.len(), 2);
        assert_eq!(v.progress, Some(0.412), "the unit with the most points");
        assert_eq!(v.eta_s, Some(85.0 * 60.0));
        assert_eq!(v.details.units_done, None, "no log yet");
        assert_eq!((v.details.user.as_str(), v.details.team), ("Anonymous", Some(0)));
    }

    #[test]
    fn follows_updates_like_the_web_control() {
        let mut s = initial();
        for line in [
            r#"["units",0,"wu_progress",0.413]"#,
            r#"["units",0,"eta","1h 24m"]"#,
            r#"["units",0,"ppd",4130002]"#,
            r#""ping""#,
            r#"["units",1,"pause_reason","Paused"]"#,
        ] {
            apply(&mut s, line);
        }
        let v = summarize(&s);
        assert_eq!(v.progress, Some(0.413));
        assert_eq!(v.eta_s, Some(84.0 * 60.0));
        assert_eq!(v.details.ppd, 4_130_002.0, "a paused unit's points don't count");
        assert_eq!(v.units.len(), 1);

        apply(&mut s, r#"["groups","","config","paused",true]"#);
        assert!(!summarize(&s).details.folding);

        // A unit finishes, is removed, and a new one is appended.
        for line in [
            r#"["units",0,"result","credited"]"#,
            r#"["units",0,"state","DONE"]"#,
            r#"["units",0,null]"#,
            r#"["units",1,{"number":14,"group":"","cpus":0,"gpus":["gpu:01:00:00"],"state":"ASSIGN","id":"unit-c"}]"#,
        ] {
            apply(&mut s, line);
        }
        let units = s["units"].as_array().unwrap();
        assert_eq!(units.len(), 2);
        assert_eq!(units[0]["id"], "unit-b");
        assert_eq!(units[1]["id"], "unit-c");

        // Completed-unit log: whole list, then extended.
        apply(&mut s, r#"["wus",[{"number":10,"result":"credited"},{"number":11,"result":"failed"}]]"#);
        apply(&mut s, r#"["wus",-2,[{"number":12,"result":"credited","state":"DONE"}]]"#);
        assert_eq!(summarize(&s).details.units_done, Some(2));

        // Clearing a dict, deleting a key, a brand-new path.
        apply(&mut s, r#"["groups","","config","gpus",{}]"#);
        assert_eq!(summarize(&s).resources, Resources { cpus: true, gpus: false });
        apply(&mut s, r#"["info","account",null]"#);
        assert!(s["info"].get("account").is_none());
        apply(&mut s, r#"["groups","gpu-only","config","cpus",0]"#);
        assert_eq!(s["groups"]["gpu-only"]["config"]["cpus"], 0);
        // A full state replaces everything.
        apply(&mut s, INITIAL);
        assert_eq!(summarize(&s), summarize(&initial()));
    }

    #[test]
    fn ignores_malformed_updates() {
        let mut s = initial();
        let before = s.clone();
        for line in [r#"[]"#, r#"["units"]"#, r#"["units",9,"ppd",1]"#, r#"["units","x","ppd",1]"#, r#"42"#] {
            apply(&mut s, line);
        }
        assert_eq!(s, before);
    }

    #[test]
    fn heats_what_the_client_uses() {
        let mut s = initial();
        let mut w = FoldingAtHome::with("127.0.0.1:9".parse().unwrap(), None);
        w.view = summarize(&s);
        assert_eq!(w.heats(), &[DeviceKind::Cpu, DeviceKind::Gpu]);
        apply(&mut s, r#"["groups","","config","cpus",0]"#);
        w.view = summarize(&s);
        assert_eq!(w.heats(), &[DeviceKind::Gpu]);
        apply(&mut s, r#"["groups","","config","cpus",4]"#);
        apply(&mut s, r#"["groups","","config","gpus",{}]"#);
        w.view = summarize(&s);
        assert_eq!(w.heats(), &[DeviceKind::Cpu]);
        // An unsupported GPU doesn't count.
        apply(&mut s, r#"["groups","","config","gpus",{"gpu:02:00:00":{"enabled":true}}]"#);
        w.view = summarize(&s);
        assert_eq!(w.heats(), &[DeviceKind::Cpu]);
    }

    #[test]
    fn parses_etas_versions_and_times() {
        assert_eq!(parse_eta("1d 3h"), Some(97_200.0));
        assert_eq!(parse_eta("5m 30s"), Some(330.0));
        assert_eq!(parse_eta("45s"), Some(45.0));
        assert_eq!(parse_eta(""), None);
        assert_eq!(parse_eta("unknown"), None);
        assert_eq!(parse_version("8.5.6"), Some((8, 5)));
        assert!(parse_version("8.2.1").unwrap() < MIN_VERSION);
        assert_eq!(parse_version("x"), None);
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_utc(1_798_545_600), "2026-12-29T12:00:00.000Z");
        assert_eq!(iso_utc(951_782_400), "2000-02-29T00:00:00.000Z");
        let mut c = Clock::default();
        let a = c.state_cmd("fold");
        let b = c.state_cmd("pause");
        assert!(b["time"].as_str() > a["time"].as_str(), "same second twice would be dropped by the client");
    }

    #[test]
    fn decides_fold_and_pause() {
        assert_eq!(decide(true, true, false, false), Action::Fold);
        assert_eq!(decide(true, true, true, true), Action::Nothing);
        // Folding already when Science starts: it becomes ours.
        assert_eq!(decide(true, true, false, true), Action::Fold);
        // Lease ran out: pause what we started.
        assert_eq!(decide(true, false, true, true), Action::Pause);
        assert_eq!(decide(false, false, true, true), Action::Pause);
        assert_eq!(decide(false, false, true, false), Action::Release);
        // The user's own folding is left alone.
        assert_eq!(decide(false, false, false, true), Action::Nothing);
    }

    #[test]
    fn passkey_is_validated_and_never_printed() {
        let c = FoldingConfig {
            user: "someone".into(),
            team: Some(1234),
            passkey: "0123456789ABCDEF0123456789abcdef".into(),
            set_on_client: true,
            devices: FoldDevices::Client,
        };
        c.validate().unwrap();
        let dbg = format!("{c:?}");
        assert!(!dbg.contains("0123456789") && dbg.contains("<redacted>"));
        assert_eq!(
            c.client_config(),
            json!({"user": "someone", "team": 1234, "passkey": "0123456789abcdef0123456789abcdef"})
        );
        assert!(FoldingConfig { passkey: "short".into(), ..Default::default() }.validate().is_err());
        assert!(FoldingConfig { user: "a\nb".into(), ..Default::default() }.validate().is_err());
        // No team chosen: the HashHeater team; 0 means no team at all.
        assert_eq!(FoldingConfig::default().client_config(), json!({"team": HASHHEATER_TEAM}));
        let none = FoldingConfig { team: Some(0), ..Default::default() };
        assert_eq!(none.client_config(), json!({"team": 0}));
    }

    #[test]
    fn unavailable_without_a_client() {
        let mut w = FoldingAtHome::with("127.0.0.1:9".parse().unwrap(), None);
        w.poll();
        let Availability::Unavailable { hint, .. } = w.availability() else { panic!("no client here") };
        assert!(hint.unwrap().contains(DOWNLOAD_URL));
        assert!(w.start(1.0, Instant::now() + Duration::from_secs(5)).is_err());
        assert!(w.stats().is_empty());
        assert!(!w.adjustable());
    }

    /// A fake fah-client: sends the state, applies fold/pause, reports commands.
    fn fake_client(paused: bool) -> (SocketAddr, mpsc::Receiver<Value>) {
        let mut state = initial();
        state["groups"][""]["config"]["paused"] = json!(paused);

        fake_client_in(state)
    }

    fn fake_client_in(state: Value) -> (SocketAddr, mpsc::Receiver<Value>) {
        fake_client_that(Told::Obeys, state)
    }

    /// What the fake client does when told to fold or pause.
    #[derive(Clone, Copy, PartialEq)]
    enum Told {
        Obeys,
        SaysNothing,
        HangsUp,
    }

    fn fake_client_that(told: Told, state: Value) -> (SocketAddr, mpsc::Receiver<Value>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let (tx, state) = (tx.clone(), state.clone());
                std::thread::spawn(move || {
                    let mut ws = tungstenite::accept(stream).unwrap();
                    ws.send(tungstenite::Message::Text(state.to_string().into())).unwrap();
                    while let Ok(msg) = ws.read() {
                        let Ok(t) = msg.to_text() else { continue };
                        let Ok(cmd) = serde_json::from_str::<Value>(t) else { continue };
                        if cmd["cmd"] == "state" && told == Told::HangsUp {
                            return;
                        }
                        if cmd["cmd"] == "state" && told == Told::Obeys {
                            let p = cmd["state"] == "pause";
                            let upd = json!(["groups", "", "config", "paused", p]);
                            let _ = ws.send(tungstenite::Message::Text(upd.to_string().into()));
                        }
                        if tx.send(cmd).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (addr, rx)
    }

    fn next_state_cmd(rx: &mpsc::Receiver<Value>) -> Option<String> {
        while let Ok(c) = rx.recv_timeout(Duration::from_secs(3)) {
            if c["cmd"] == "state" {
                return c["state"].as_str().map(str::to_owned);
            }
        }
        None
    }

    fn wait_connected(w: &mut FoldingAtHome) {
        for _ in 0..250 {
            w.poll();
            if w.availability().is_available() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("never connected");
    }

    #[test]
    fn folds_on_start_and_pauses_on_stop() {
        let (addr, rx) = fake_client(true);
        let mut w = FoldingAtHome::with(addr, None);
        wait_connected(&mut w);
        assert!(!w.started());
        assert_eq!(w.stats()[0].id, "ppd");
        w.start(1.0, Instant::now() + Duration::from_secs(30)).unwrap();
        assert_eq!(next_state_cmd(&rx).as_deref(), Some("fold"));
        w.stop();
        assert_eq!(next_state_cmd(&rx).as_deref(), Some("pause"));
    }

    #[test]
    fn stopping_before_the_client_confirms_pauses_it() {
        let mut paused = initial();
        paused["groups"][""]["config"]["paused"] = json!(true);
        let (addr, rx) = fake_client_that(Told::SaysNothing, paused);
        let mut w = FoldingAtHome::with(addr, None);
        wait_connected(&mut w);
        w.start(1.0, Instant::now() + Duration::from_secs(30)).unwrap();
        assert_eq!(next_state_cmd(&rx).as_deref(), Some("fold"));

        w.stop();

        assert_eq!(next_state_cmd(&rx).as_deref(), Some("pause"), "it may be about to fold");
    }

    #[test]
    fn a_client_that_is_gone_folds_nothing() {
        let mut paused = initial();
        paused["groups"][""]["config"]["paused"] = json!(true);
        let (addr, _rx) = fake_client_that(Told::HangsUp, paused);
        let mut w = FoldingAtHome::with(addr, None);
        wait_connected(&mut w);

        w.start(1.0, Instant::now() + Duration::from_secs(30)).unwrap();
        // It hangs up on fold; connecting again takes 2 s.
        let deadline = Instant::now() + Duration::from_secs(5);
        while w.running() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }

        assert!(w.started() && !w.running(), "on, but waiting for the client");
    }

    /// A client just installed folds on nothing yet: Science sets that up, so
    /// it must be possible to turn it on.
    #[test]
    fn a_client_with_nothing_set_can_be_turned_on() {
        let mut fresh = initial();
        fresh["groups"][""]["config"] = json!({ "paused": true, "cpus": 0, "gpus": {} });
        let (addr, rx) = fake_client_in(fresh);
        let mut w = FoldingAtHome::with(addr, None);
        wait_connected(&mut w);
        assert_eq!(w.heats(), &[DeviceKind::Cpu, DeviceKind::Gpu], "what it will heat");
        w.start(1.0, Instant::now() + Duration::from_secs(30)).unwrap();
        let config = rx.iter().find(|c| c["cmd"] == "config" && !c["config"]["groups"].is_null()).unwrap();
        assert_eq!(config["config"]["groups"][""]["cpus"], 15);
    }

    #[test]
    fn needs_only_the_temperature_of_what_will_fold() {
        let mut s = initial();
        let choice = |s: &Value, d: FoldDevices| planned_resources(s, &summarize(s), resource_config(s, d).as_ref());
        s["groups"][""]["config"]["paused"] = json!(true);
        assert_eq!(choice(&s, FoldDevices::Cpu), Resources { cpus: true, gpus: false });
        assert_eq!(choice(&s, FoldDevices::Gpu), Resources { cpus: false, gpus: true });
        // Folding already: both, until the client has switched over.
        s["groups"][""]["config"]["paused"] = json!(false);
        assert_eq!(choice(&s, FoldDevices::Cpu), Resources { cpus: true, gpus: true });
        // The client's own choice stays what it is.
        s["groups"][""]["config"]["cpus"] = json!(0);
        assert_eq!(choice(&s, FoldDevices::Client), Resources { cpus: false, gpus: true });
    }

    #[test]
    fn lease_running_out_pauses_folding() {
        let (addr, rx) = fake_client(true);
        let mut w = FoldingAtHome::with(addr, None);
        wait_connected(&mut w);
        // Long enough for fold to go out first on a busy machine, short
        // enough for the pause to come within next_state_cmd's 3 s.
        w.start(1.0, Instant::now() + Duration::from_millis(1500)).unwrap();
        assert_eq!(next_state_cmd(&rx).as_deref(), Some("fold"));
        // No renewal (engine hung): the worker pauses on its own.
        assert_eq!(next_state_cmd(&rx).as_deref(), Some("pause"));
        assert!(!w.running());
    }

    #[test]
    fn folding_already_running_is_ours_once_science_is_on() {
        // A guard trip, Science turned off and the app closing all stop it.
        let (addr, rx) = fake_client(false); // the user started it
        let mut w = FoldingAtHome::with(addr, None);
        wait_connected(&mut w);
        w.start(1.0, Instant::now() + Duration::from_secs(30)).unwrap();
        assert_eq!(next_state_cmd(&rx).as_deref(), Some("fold"), "taken over");

        w.stop();

        assert_eq!(next_state_cmd(&rx).as_deref(), Some("pause"));
    }

    /// Through the manager: Science on takes over folding the user started,
    /// and a guard trip pauses it.
    #[test]
    fn manager_takes_over_running_folding_and_pauses_it_on_a_guard_trip() {
        use crate::sensors::{DeviceSample, Reading};
        use crate::workload::{Mode, NotBuilt, WorkloadConfig, WorkloadManager};
        let (addr, rx) = fake_client(false); // the user started it
        let mut w = FoldingAtHome::with(addr, None);
        wait_connected(&mut w);
        let cfg = WorkloadConfig::default();
        let mut m = WorkloadManager::new(Box::new(NotBuilt::new("none", "none")), &cfg)
            .with_workload(Mode::Science, Box::new(w));
        let devices = |cpu_c: f64, gpu_c: f64| {
            let mut cpu = DeviceSample::new("cpu", DeviceKind::Cpu, "CPU");
            cpu.temp_c = Some(Reading::measured(cpu_c));
            let mut gpu = DeviceSample::new("nvidia:0", DeviceKind::Gpu, "GPU");
            gpu.temp_c = Some(Reading::measured(gpu_c));
            vec![cpu, gpu]
        };
        let t0 = Instant::now();
        m.tick(&devices(50.0, 50.0), None, &cfg, t0, 0.0);
        m.set(Some(Mode::Science), None, 0.0).unwrap();
        m.tick(&devices(50.0, 50.0), None, &cfg, t0 + Duration::from_secs(1), 1.0);
        assert_eq!(next_state_cmd(&rx).as_deref(), Some("fold"), "taken over");

        m.tick(&devices(50.0, 95.0), None, &cfg, t0 + Duration::from_secs(2), 2.0);

        assert_eq!(next_state_cmd(&rx).as_deref(), Some("pause"), "guard trip");
        assert!(m.take_events().iter().any(|e| e.kind == "workload.guard.trip"));
    }

    #[test]
    fn folding_already_running_pauses_when_the_lease_runs_out() {
        let (addr, rx) = fake_client(false);
        let mut w = FoldingAtHome::with(addr, None);
        wait_connected(&mut w);
        // Long enough for fold to go out first on a busy machine, short
        // enough for the pause to come within next_state_cmd's 3 s.
        w.start(1.0, Instant::now() + Duration::from_millis(1500)).unwrap();
        assert_eq!(next_state_cmd(&rx).as_deref(), Some("fold"));

        assert_eq!(next_state_cmd(&rx).as_deref(), Some("pause"), "engine hung");
    }

    #[test]
    fn leaves_the_users_own_folding_alone() {
        let (addr, rx) = fake_client(false); // already folding, not by us
        let mut w = FoldingAtHome::with(addr, None);
        wait_connected(&mut w);
        w.stop();
        drop(w);
        assert_eq!(next_state_cmd(&rx), None);
    }

    #[test]
    fn pauses_after_a_crash_and_sets_identity() {
        let dir = std::env::temp_dir().join(format!("hh-fah-test-{}", std::process::id()));
        let marker = dir.join("folding-started");
        set_marker(&Some(marker.clone()), true); // left behind by a crashed run
        let (addr, rx) = fake_client(false);
        let mut w = FoldingAtHome::with(addr, Some(marker.clone()));
        let cfg = super::super::WorkloadConfig {
            folding: FoldingConfig { user: "someone".into(), team: Some(1), set_on_client: true, ..Default::default() },
            ..Default::default()
        };
        w.configure(&cfg);
        let mut seen = Vec::new();
        while let Ok(c) = rx.recv_timeout(Duration::from_secs(3)) {
            seen.push(c);
            if seen.iter().any(|c| c["cmd"] == "state") && seen.iter().any(|c| c["cmd"] == "config") {
                break;
            }
        }
        assert!(seen.iter().any(|c| c["cmd"] == "state" && c["state"] == "pause"));
        let config = seen.iter().find(|c| c["cmd"] == "config").expect("identity sent");
        assert_eq!(config["config"], json!({"user": "someone", "team": 1}));
        for _ in 0..100 {
            if !marker.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!marker.exists(), "paused: marker gone");
        drop(w);
        let _ = std::fs::remove_dir_all(dir);
    }
}
