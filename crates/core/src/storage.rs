//! Durable storage: one SQLite file in the OS data directory.
//!
//! - `metrics`: time series, downsampled as they age so the file stays small
//! - `events`: every notification, delivered or not — shown on the dashboard
//!   and re-sendable later

use rusqlite::{params, Connection, OptionalExtension};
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
";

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

/// Default database location, e.g. `%APPDATA%\HashHeater\data\hashheater.db`.
pub fn default_db_path() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "HashHeater").map(|d| d.data_dir().join("hashheater.db"))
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

    /// The most recent point of a series, at any resolution.
    pub fn latest(&self, series: &str) -> anyhow::Result<Option<Point>> {
        Ok(self
            .conn
            .query_row(
                "SELECT ts, value FROM metrics WHERE series = ?1 ORDER BY ts DESC LIMIT 1",
                params![series],
                |r| Ok(Point { ts: r.get(0)?, value: r.get(1)? }),
            )
            .optional()?)
    }

    /// Integrate a power series (W) into energy (kWh) over `[from, to]`.
    pub fn energy_kwh(&self, series: &str, from: i64, to: i64) -> anyhow::Result<f64> {
        let pts = self.series(series, from, to)?;
        let joules: f64 = pts
            .windows(2)
            .map(|w| {
                // Cap gaps so a night with the app closed doesn't count as heating.
                let dt = (w[1].ts - w[0].ts).clamp(0, 2 * HOUR) as f64;
                (w[0].value + w[1].value) / 2.0 * dt
            })
            .sum();
        Ok(joules / 3.6e6)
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

    pub fn mark_delivered(&mut self, id: i64) -> anyhow::Result<()> {
        self.conn.execute("UPDATE events SET delivered = 1 WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn event(&self, id: i64) -> anyhow::Result<Option<Event>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, ts, level, kind, message, data, delivered FROM events WHERE id = ?1",
                params![id],
                row_to_event,
            )
            .optional()?)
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
    fn latest_point() {
        let mut s = Store::open_in_memory().unwrap();
        assert!(s.latest("room_c").unwrap().is_none());
        s.record(10, &[("room_c", 20.5)]).unwrap();
        s.record(20, &[("room_c", 21.0)]).unwrap();
        assert_eq!(s.latest("room_c").unwrap(), Some(Point { ts: 20, value: 21.0 }));
    }

    #[test]
    fn energy_of_constant_400w_for_an_hour() {
        let mut s = Store::open_in_memory().unwrap();
        for t in (0..=3600).step_by(10) {
            s.record(t, &[("heat_w", 400.0)]).unwrap();
        }
        let kwh = s.energy_kwh("heat_w", 0, 3600).unwrap();
        assert!((kwh - 0.4).abs() < 1e-9, "{kwh}");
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
    fn events_are_kept_until_delivered() {
        let mut s = Store::open_in_memory().unwrap();
        let data = serde_json::json!({ "room_c": 22.1 });
        let id = s.log_event(5, Level::Info, "room.target_reached", "Room is at 22 °C", Some(&data)).unwrap();
        let e = s.event(id).unwrap().unwrap();
        assert!(!e.delivered);
        assert_eq!(e.data.unwrap()["room_c"], 22.1);
        s.mark_delivered(id).unwrap();
        assert!(s.recent_events(10).unwrap()[0].delivered);
    }
}
