//! Durable storage: one SQLite file in the OS data directory.
//!
//! - `metrics`: time series, downsampled as they age so the file stays small
//! - `events`: every notification, delivered or not — shown on the dashboard
//!   and re-sendable later

use crate::room::learning::HISTORY;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Resolution buckets, in seconds.
pub const RAW: i64 = 0;
pub const MINUTE: i64 = 60;
pub const HOUR: i64 = 3600;

/// Keep raw samples this long, then minute averages, then hour averages forever.
pub const KEEP_RAW_S: i64 = 24 * 3600;
pub const KEEP_MINUTE_S: i64 = 30 * 24 * 3600;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS metrics (
    ts         INTEGER NOT NULL,   -- unix seconds (bucket start for aggregates)
    series     TEXT    NOT NULL,   -- e.g. 'heat_w', 'nvidia:0/temp_c'
    value      REAL    NOT NULL,
    resolution INTEGER NOT NULL,   -- 0 raw, 60 minute, 3600 hour
    PRIMARY KEY (series, resolution, ts)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS events (
    id         INTEGER PRIMARY KEY,
    ts         INTEGER NOT NULL,
    level      TEXT    NOT NULL,   -- info | warning | critical
    kind       TEXT    NOT NULL,   -- e.g. 'room.target_reached', 'gpu.overheat'
    message    TEXT    NOT NULL,
    data       TEXT,               -- JSON
    delivered  INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS events_ts ON events (ts);

CREATE TABLE IF NOT EXISTS work_sessions (
    id         INTEGER PRIMARY KEY,
    mode       TEXT    NOT NULL,   -- heat | science | mining
    label      TEXT    NOT NULL,   -- profile or workload, e.g. 'Pearl → BTC (Kryptex)'
    start      INTEGER NOT NULL,   -- unix seconds
    last       INTEGER NOT NULL,   -- unix seconds of the last update
    seconds    REAL    NOT NULL,   -- time it really ran
    energy_kwh REAL    NOT NULL,   -- extra energy the workload drew
    revenue    REAL,               -- estimated earnings in `currency` (mining)
    cost       REAL,               -- electricity of the added heat in `currency`; NULL: not known
    btc        REAL,               -- estimated earnings in BTC (mining)
    currency   TEXT
);
CREATE INDEX IF NOT EXISTS work_sessions_start ON work_sessions (start);
";

/// One stretch of work (mining, folding, heat load), kept up to date while it runs.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkSession {
    /// `None` until first saved.
    pub id: Option<i64>,
    pub mode: String,
    pub label: String,
    pub start: i64,
    pub last: i64,
    pub seconds: f64,
    pub energy_kwh: f64,
    pub revenue: Option<f64>,
    pub cost: Option<f64>,
    pub btc: Option<f64>,
    pub currency: Option<String>,
}

/// All sessions of one mode added up, per currency: crowns and euros don't mix.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkTotals {
    pub currency: Option<String>,
    pub sessions: i64,
    pub seconds: f64,
    pub energy_kwh: f64,
    pub revenue: f64,
    /// `None` when no session has one: not known is not free.
    pub cost: Option<f64>,
    pub btc: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Info,
    Warning,
    Critical,
}

impl Level {
    fn as_str(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Warning => "warning",
            Level::Critical => "critical",
        }
    }
    fn parse(s: &str) -> Self {
        match s {
            "warning" => Level::Warning,
            "critical" => Level::Critical,
            _ => Level::Info,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Event {
    pub id: i64,
    pub ts: i64,
    pub level: Level,
    pub kind: String,
    pub message: String,
    pub data: Option<serde_json::Value>,
    pub delivered: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Point {
    pub ts: i64,
    pub value: f64,
}

/// Default database location, e.g. `%APPDATA%\HashHeater\data\hashheater.db`
/// (or under `HASHHEATER_HOME`).
pub fn default_db_path() -> Option<PathBuf> {
    crate::config::data_dir().map(|d| d.join("hashheater.db"))
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Self::init(Connection::open(path)?)
    }

    /// Only for reading, also while the app is running. Creates nothing.
    pub fn open_read_only(path: &Path) -> anyhow::Result<Self> {
        Ok(Self { conn: Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)? })
    }

    pub fn open_in_memory() -> anyhow::Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> anyhow::Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn })
    }

    /// Record raw samples taken at `ts`.
    pub fn record(&mut self, ts: i64, values: &[(&str, f64)]) -> anyhow::Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT OR REPLACE INTO metrics (ts, series, value, resolution) VALUES (?1, ?2, ?3, 0)",
            )?;
            for (series, value) in values {
                if value.is_finite() {
                    st.execute(params![ts, series, value])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Aggregate old data into coarser buckets and drop the fine data.
    /// Safe to call often; only whole buckets older than the cutoff move.
    pub fn downsample(&mut self, now: i64) -> anyhow::Result<()> {
        self.roll_up(RAW, MINUTE, now - KEEP_RAW_S)?;
        self.roll_up(MINUTE, HOUR, now - KEEP_MINUTE_S)?;
        Ok(())
    }

    fn roll_up(&mut self, from: i64, to: i64, cutoff: i64) -> anyhow::Result<()> {
        let cutoff = cutoff - cutoff.rem_euclid(to); // whole buckets only
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO metrics (ts, series, value, resolution)
             SELECT ts - (ts % ?2), series, AVG(value), ?2
             FROM metrics WHERE resolution = ?1 AND ts < ?3
             GROUP BY series, ts - (ts % ?2)",
            params![from, to, cutoff],
        )?;
        tx.execute("DELETE FROM metrics WHERE resolution = ?1 AND ts < ?2", params![from, cutoff])?;
        tx.commit()?;
        Ok(())
    }

    /// All points of a series in `[from, to]`, finest resolution available, oldest first.
    pub fn series(&self, series: &str, from: i64, to: i64) -> anyhow::Result<Vec<Point>> {
        let mut st = self
            .conn
            .prepare_cached("SELECT ts, value FROM metrics WHERE series = ?1 AND ts BETWEEN ?2 AND ?3 ORDER BY ts")?;
        let rows = st.query_map(params![series, from, to], |r| Ok(Point { ts: r.get(0)?, value: r.get(1)? }))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Unix seconds of the oldest point of a series, at any resolution.
    pub fn first_ts(&self, series: &str) -> anyhow::Result<Option<i64>> {
        Ok(self.conn.query_row("SELECT MIN(ts) FROM metrics WHERE series = ?1", params![series], |r| r.get(0))?)
    }

    /// The most recent point of a series up to `until`, at any resolution. A
    /// clock that was ahead once leaves points in the future behind.
    pub fn latest(&self, series: &str, until: i64) -> anyhow::Result<Option<Point>> {
        Ok(self
            .conn
            .query_row(
                "SELECT ts, value FROM metrics WHERE series = ?1 AND ts <= ?2 ORDER BY ts DESC LIMIT 1",
                params![series, until],
                |r| Ok(Point { ts: r.get(0)?, value: r.get(1)? }),
            )
            .optional()?)
    }

    pub fn log_event(
        &mut self,
        ts: i64,
        level: Level,
        kind: &str,
        message: &str,
        data: Option<&serde_json::Value>,
    ) -> anyhow::Result<i64> {
        self.conn.execute(
            "INSERT INTO events (ts, level, kind, message, data) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![ts, level.as_str(), kind, message, data.map(|d| d.to_string())],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// The room is described differently now: corrections from before say
    /// nothing about today's model.
    pub fn log_described(&mut self, ts: i64) -> anyhow::Result<i64> {
        self.log_event(ts, Level::Info, crate::room::learning::DESCRIBED, "Room description changed", None)
    }

    /// Save a work session (insert the first time, then update); returns its id.
    pub fn save_session(&mut self, s: &WorkSession) -> anyhow::Result<i64> {
        match s.id {
            Some(id) => {
                self.conn.execute(
                    "UPDATE work_sessions SET last = ?2, seconds = ?3, energy_kwh = ?4, revenue = ?5, cost = ?6, btc = ?7, currency = ?8 WHERE id = ?1",
                    params![id, s.last, s.seconds, s.energy_kwh, s.revenue, s.cost, s.btc, s.currency],
                )?;
                Ok(id)
            }
            None => {
                self.conn.execute(
                    "INSERT INTO work_sessions (mode, label, start, last, seconds, energy_kwh, revenue, cost, btc, currency)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![s.mode, s.label, s.start, s.last, s.seconds, s.energy_kwh, s.revenue, s.cost, s.btc, s.currency],
                )?;
                Ok(self.conn.last_insert_rowid())
            }
        }
    }

    /// The newest work sessions first, of one mode or of all.
    pub fn sessions(&self, mode: Option<&str>, limit: usize) -> anyhow::Result<Vec<WorkSession>> {
        let mut st = self.conn.prepare_cached(
            "SELECT id, mode, label, start, last, seconds, energy_kwh, revenue, cost, btc, currency
             FROM work_sessions WHERE ?1 IS NULL OR mode = ?1 ORDER BY start DESC, id DESC LIMIT ?2",
        )?;
        let rows = st.query_map(params![mode, limit as i64], |r| {
            Ok(WorkSession {
                id: Some(r.get(0)?),
                mode: r.get(1)?,
                label: r.get(2)?,
                start: r.get(3)?,
                last: r.get(4)?,
                seconds: r.get(5)?,
                energy_kwh: r.get(6)?,
                revenue: r.get(7)?,
                cost: r.get(8)?,
                btc: r.get(9)?,
                currency: r.get(10)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Everything ever done in a mode, the currency used last first.
    pub fn work_totals(&self, mode: &str) -> anyhow::Result<Vec<WorkTotals>> {
        let mut st = self.conn.prepare_cached(
            "SELECT currency, COUNT(*), TOTAL(seconds), TOTAL(energy_kwh), TOTAL(revenue), SUM(cost), TOTAL(btc)
             FROM work_sessions WHERE mode = ?1 GROUP BY currency ORDER BY MAX(start) DESC",
        )?;
        let rows = st.query_map(params![mode], |r| {
            Ok(WorkTotals {
                currency: r.get(0)?,
                sessions: r.get(1)?,
                seconds: r.get(2)?,
                energy_kwh: r.get(3)?,
                revenue: r.get(4)?,
                cost: r.get(5)?,
                btc: r.get(6)?,
            })
        })?;

        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// All events of one kind since `from`, oldest first.
    pub fn events_of(&self, kind: &str, from: i64) -> anyhow::Result<Vec<Event>> {
        let mut st = self.conn.prepare_cached(
            "SELECT id, ts, level, kind, message, data, delivered FROM events
             WHERE kind = ?1 AND ts >= ?2 ORDER BY ts, id",
        )?;
        let rows = st.query_map(params![kind, from], row_to_event)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// What learning goes by since `from`, oldest first.
    pub fn room_history(&self, from: i64) -> anyhow::Result<Vec<Event>> {
        let kinds = HISTORY.map(|kind| format!("'{kind}'")).join(", ");
        let mut st = self.conn.prepare(&format!(
            "SELECT id, ts, level, kind, message, data, delivered FROM events
             WHERE kind IN ({kinds}) AND ts >= ?1 ORDER BY ts, id"
        ))?;
        let rows = st.query_map(params![from], row_to_event)?;

        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Newest first.
    pub fn recent_events(&self, limit: usize) -> anyhow::Result<Vec<Event>> {
        let mut st = self.conn.prepare_cached(
            "SELECT id, ts, level, kind, message, data, delivered FROM events ORDER BY ts DESC, id DESC LIMIT ?1",
        )?;
        let rows = st.query_map(params![limit as i64], row_to_event)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

fn row_to_event(r: &rusqlite::Row) -> rusqlite::Result<Event> {
    let level: String = r.get(2)?;
    let data: Option<String> = r.get(5)?;
    Ok(Event {
        id: r.get(0)?,
        ts: r.get(1)?,
        level: Level::parse(&level),
        kind: r.get(3)?,
        message: r.get(4)?,
        data: data.and_then(|d| serde_json::from_str(&d).ok()),
        delivered: r.get::<_, i64>(6)? != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_and_read() {
        let mut s = Store::open_in_memory().unwrap();
        s.record(100, &[("heat_w", 400.0), ("bad", f64::NAN)]).unwrap();
        s.record(101, &[("heat_w", 410.0)]).unwrap();
        let p = s.series("heat_w", 0, 200).unwrap();
        assert_eq!(p.len(), 2);
        assert!(s.series("bad", 0, 200).unwrap().is_empty());
    }

    #[test]
    fn reading_only_changes_nothing() {
        let dir = std::env::temp_dir().join(format!("hh-ro-{}", std::process::id()));
        let path = dir.join("x.db");
        assert!(Store::open_read_only(&path).is_err());
        assert!(!dir.exists(), "nothing created");
        let mut w = Store::open(&path).unwrap();
        w.log_event(5, Level::Info, "a", "", None).unwrap();
        w.log_event(6, Level::Info, "b", "", None).unwrap();
        // While the app still has it open.
        let mut r = Store::open_read_only(&path).unwrap();
        assert_eq!(r.events_of("a", 5).unwrap().len(), 1);
        assert!(r.events_of("a", 6).unwrap().is_empty());
        assert!(r.log_event(7, Level::Info, "a", "", None).is_err());
        drop((r, w));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn latest_point() {
        let mut s = Store::open_in_memory().unwrap();
        assert!(s.latest("room_c", 100).unwrap().is_none());
        s.record(10, &[("room_c", 20.5)]).unwrap();
        s.record(20, &[("room_c", 21.0)]).unwrap();
        assert_eq!(s.latest("room_c", 100).unwrap(), Some(Point { ts: 20, value: 21.0 }));
        assert_eq!(s.latest("room_c", 19).unwrap().map(|p| p.ts), Some(10));
    }

    #[test]
    fn downsampling_keeps_the_average() {
        let mut s = Store::open_in_memory().unwrap();
        // Two days of 10-second samples alternating 300/500 W.
        for (i, t) in (0..2 * 86_400).step_by(10).enumerate() {
            s.record(t, &[("heat_w", if i % 2 == 0 { 300.0 } else { 500.0 })]).unwrap();
        }
        let now = 2 * 86_400;
        s.downsample(now).unwrap();
        let old = s.series("heat_w", 0, 3599).unwrap();
        assert_eq!(old.len(), 60, "first hour is now one point per minute");
        assert!(old.iter().all(|p| (p.value - 400.0).abs() < 1e-9));
        let recent = s.series("heat_w", now - 60, now).unwrap();
        assert!(recent.len() > 1, "last day stays raw");
    }

    #[test]
    fn work_sessions_save_and_update() {
        let mut st = Store::open_in_memory().unwrap();
        let mut s = WorkSession {
            id: None,
            mode: "mining".into(),
            label: "Pearl".into(),
            start: 100,
            last: 100,
            seconds: 0.0,
            energy_kwh: 0.0,
            revenue: None,
            cost: None,
            btc: None,
            currency: Some("CZK".into()),
        };
        s.id = Some(st.save_session(&s).unwrap());
        s.last = 160;
        s.seconds = 60.0;
        s.revenue = Some(0.03);
        st.save_session(&s).unwrap();
        let mut other = s.clone();
        other.id = None;
        other.start = 500;
        st.save_session(&other).unwrap();
        let all = st.sessions(None, 10).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].start, 500, "newest first");
        assert_eq!((all[1].last, all[1].seconds, all[1].revenue), (160, 60.0, Some(0.03)));
    }

    #[test]
    fn work_totals_cover_every_session_of_a_mode() {
        let mut st = Store::open_in_memory().unwrap();
        let mut save = |mode: &str, start: i64, currency: Option<&str>| {
            let s = WorkSession {
                id: None,
                mode: mode.into(),
                label: "x".into(),
                start,
                last: start + 60,
                seconds: 60.0,
                energy_kwh: 0.5,
                revenue: currency.map(|_| 2.0),
                cost: (start == 2).then_some(5.0),
                btc: None,
                currency: currency.map(Into::into),
            };
            st.save_session(&s).unwrap();
        };
        save("mining", 1, Some("EUR"));
        (2..12).for_each(|t| save("mining", t, Some("CZK")));
        save("heat", 20, None);

        let mining = st.work_totals("mining").unwrap();
        let of: Vec<_> = mining.iter().map(|t| (t.currency.as_deref(), t.sessions, t.revenue, t.cost)).collect();
        assert_eq!(of, [(Some("CZK"), 10, 20.0, Some(5.0)), (Some("EUR"), 1, 2.0, None)]);
        assert_eq!(st.work_totals("heat").unwrap()[0].seconds, 60.0);
        assert!(st.work_totals("science").unwrap().is_empty());
        assert_eq!(st.sessions(Some("heat"), 5).unwrap().len(), 1, "not crowded out by newer mining");
    }
}
