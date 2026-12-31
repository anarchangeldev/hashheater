//! Outdoor temperature from Open-Meteo (open-meteo.com), off until the user
//! picks a place. Only rounded coordinates are sent (0.1°, about 10 km);
//! the place's name stays on this machine. Data: Open-Meteo.com (CC BY 4.0).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where to read the weather for. Local only: never shown to other machines.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WeatherConfig {
    pub enabled: bool,
    /// What the user called the place, e.g. a city. Shown only here.
    pub label: String,
    pub latitude: f64,
    pub longitude: f64,
}

/// Rounding of what is sent, degrees.
pub const ROUND_DEG: f64 = 0.1;
/// A reading older than this is not used; the configured value is.
pub const MAX_AGE_S: f64 = 48.0 * 3600.0;

impl WeatherConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.label.chars().count() > 80 || self.label.chars().any(char::is_control) {
            return Err("the place name can be at most 80 characters".into());
        }
        if self.enabled
            && !(self.latitude.is_finite()
                && self.longitude.is_finite()
                && (-90.0..=90.0).contains(&self.latitude)
                && (-180.0..=180.0).contains(&self.longitude))
        {
            return Err("latitude must be −90…90 and longitude −180…180".into());
        }
        Ok(())
    }

    /// The forecast URL with rounded coordinates: hourly temperature, two
    /// past days (to cover a machine that slept), UTC times.
    pub fn url(&self) -> String {
        let r = |v: f64| (v / ROUND_DEG).round() * ROUND_DEG;
        format!(
            "https://api.open-meteo.com/v1/forecast?latitude={:.1}&longitude={:.1}&hourly=temperature_2m&past_days=2&forecast_days=2&timezone=UTC",
            r(self.latitude),
            r(self.longitude)
        )
    }
}

/// Hourly outdoor temperatures, UTC.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Hourly {
    /// (unix seconds of the hour, °C)
    pub points: Vec<(i64, f64)>,
}

impl Hourly {
    /// The temperature at `ts`, interpolated between hours; `None` outside
    /// the data.
    pub fn at(&self, ts: f64) -> Option<f64> {
        let p = &self.points;
        let i = p.iter().position(|&(t, _)| t as f64 > ts)?;
        if i == 0 {
            return None;
        }
        let (t0, v0) = p[i - 1];
        let (t1, v1) = p[i];
        let f = (ts - t0 as f64) / (t1 - t0) as f64;
        Some(v0 + (v1 - v0) * f)
    }

    /// The newest hour with data.
    pub fn last_ts(&self) -> Option<i64> {
        self.points.last().map(|p| p.0)
    }
}

/// Parse Open-Meteo's `hourly.time` ("2026-12-31T05:00", UTC) and
/// `hourly.temperature_2m`. Missing hours (null) are skipped; values are
/// range-checked.
pub fn parse(v: &Value) -> Result<Hourly, String> {
    let times = v["hourly"]["time"].as_array().ok_or("no hourly times")?;
    let temps = v["hourly"]["temperature_2m"].as_array().ok_or("no hourly temperatures")?;
    let mut points = Vec::new();
    for (t, c) in times.iter().zip(temps) {
        let (Some(t), Some(c)) = (t.as_str(), c.as_f64()) else { continue };
        if !(-90.0..=60.0).contains(&c) {
            continue;
        }
        if let Some(ts) = parse_utc_hour(t) {
            points.push((ts, c));
        }
    }
    points.sort_by_key(|p| p.0);
    if points.is_empty() {
        return Err("no temperatures in the answer".into());
    }
    Ok(Hourly { points })
}

/// "YYYY-MM-DDTHH:MM" (UTC) → unix seconds.
fn parse_utc_hour(s: &str) -> Option<i64> {
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let mut t = time.split(':').map(|x| x.parse::<i64>().ok());
    let (h, min) = (t.next()??, t.next().flatten().unwrap_or(0));
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) || !(0..24).contains(&h) {
        return None;
    }
    Some(days_from_civil(y, m, day) * 86400 + h * 3600 + min * 60)
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// What the weather fetcher knows, shared with the engine and the API.
#[derive(Debug, Clone, Default, Serialize)]
pub struct WeatherState {
    #[serde(skip)]
    pub hourly: Hourly,
    /// The place the data is for (to notice a changed place).
    #[serde(skip)]
    pub for_url: String,
    /// Unix seconds of the last good fetch.
    pub fetched_at: Option<f64>,
    pub error: Option<String>,
}

impl WeatherState {
    /// The outdoor temperature now: interpolated, or the newest hour if the
    /// data ends earlier but not more than [`MAX_AGE_S`] ago.
    pub fn outdoor_c(&self, now: f64) -> Option<f64> {
        self.hourly.at(now).or_else(|| {
            let (t, v) = *self.hourly.points.last()?;
            (now - t as f64 <= MAX_AGE_S && now >= t as f64).then_some(v)
        })
    }
}

pub type WeatherHandle = std::sync::Arc<std::sync::Mutex<WeatherState>>;

/// Fetch once an hour (at a random minute) while turned on; again at once
/// when the place changes. Runs until the process ends.
pub fn spawn_fetcher(config: impl Fn() -> WeatherConfig + Send + 'static, state: WeatherHandle) {
    let _ = std::thread::Builder::new().name("hashheater-weather".into()).spawn(move || {
        let offset = rand_minute() * 60.0;
        loop {
            let cfg = config();
            let now = unix_now();
            if cfg.enabled {
                let url = cfg.url();
                let (due, changed) = match state.lock() {
                    Ok(s) => {
                        let changed = s.for_url != url;
                        let hour_now = ((now - offset) / 3600.0).floor();
                        let hour_then = s.fetched_at.map(|t| ((t - offset) / 3600.0).floor());
                        let failed_recently = s.error.is_some() && s.fetched_at.is_none_or(|t| now - t > 600.0);
                        (changed || hour_then != Some(hour_now) || failed_recently, changed)
                    }
                    Err(_) => (false, false),
                };
                if due {
                    let result = crate::workload::profit::https_get_json(&url).and_then(|v| parse(&v));
                    if let Ok(mut s) = state.lock() {
                        match result {
                            Ok(h) => {
                                s.hourly = h;
                                s.for_url = url;
                                s.fetched_at = Some(unix_now());
                                s.error = None;
                            }
                            Err(e) => {
                                if changed {
                                    s.hourly = Hourly::default();
                                }
                                s.error = Some(e);
                            }
                        }
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    });
}

fn unix_now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// A minute 0–59 that differs between machines, so they don't all ask at :00.
fn rand_minute() -> f64 {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    (n % 60) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinates_are_rounded_and_nothing_else_is_sent() {
        let w = WeatherConfig { enabled: true, label: "Somewhere secret".into(), latitude: 48.8566, longitude: 2.3522 };
        let u = w.url();
        assert!(u.contains("latitude=48.9&longitude=2.4"), "{u}");
        assert!(!u.contains("Somewhere") && !u.contains("48.85"), "{u}");
    }

    #[test]
    fn parses_hours_and_interpolates() {
        let v = serde_json::json!({ "hourly": {
            "time": ["2026-12-31T00:00", "2026-12-31T01:00", "2026-12-31T02:00", "2026-12-31T03:00"],
            "temperature_2m": [2.0, 4.0, null, 99.0]
        }});
        let h = parse(&v).unwrap();
        assert_eq!(h.points.len(), 2, "null and impossible values are skipped");
        let t0 = days_from_civil(2026, 12, 31) * 86400;
        assert_eq!(h.points[0].0, t0);
        assert_eq!(h.at(t0 as f64 + 1800.0), Some(3.0));
        assert_eq!(h.at(t0 as f64 - 1.0), None);
        assert_eq!(h.at(t0 as f64 + 7200.0), None, "past the data");
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11017);
    }

    #[test]
    fn bad_answers_and_places_are_refused() {
        assert!(parse(&serde_json::json!({ "error": true })).is_err());
        let bad = WeatherConfig { enabled: true, latitude: 123.0, ..Default::default() };
        assert!(bad.validate().is_err());
        assert!(WeatherConfig::default().validate().is_ok(), "off needs no place");
    }
}
