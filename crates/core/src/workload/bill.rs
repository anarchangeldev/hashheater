//! The heat bill: what the work's heat cost, what came back for it, and what
//! the same heat would have cost from a plain electric heater.
//!
//! Every kWh the work draws ends up as heat in the room, the same as with a
//! plain heater. So the heat itself costs the same either way; what differs is
//! what came back (mining revenue; folding earns points, not money).

use serde::Serialize;

use crate::storage::WorkSession;

/// One line of the bill: a session or a day.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Line {
    /// Seconds the work ran.
    pub seconds: f64,
    /// Electricity the work added, and so the heat it gave the room.
    pub kwh: f64,
    /// What that electricity cost.
    pub cost: f64,
    /// What came back, in the electricity's currency.
    pub revenue: f64,
    /// Revenue in another currency than the electricity's: not counted.
    pub revenue_elsewhere: bool,
}

impl Line {
    /// What the heat cost after what came back.
    pub fn net(&self) -> f64 {
        self.cost - self.revenue
    }

    /// The same heat from a plain electric heater.
    pub fn plain_heater(&self) -> f64 {
        self.cost
    }

    fn add(&mut self, s: &WorkSession, share: f64, price: f64, currency: &str) {
        self.seconds += s.seconds * share;
        self.kwh += s.energy_kwh * share;
        self.cost += s.energy_kwh * share * price;
        match (s.revenue, s.currency.as_deref()) {
            (Some(r), Some(c)) if !c.eq_ignore_ascii_case(currency) && r != 0.0 => self.revenue_elsewhere = true,
            (Some(r), _) => self.revenue += r * share,
            (None, _) => {}
        }
    }
}

/// One session's line, at today's electricity price.
pub fn session(s: &WorkSession, price_per_kwh: f64, currency: &str) -> Line {
    let mut l = Line::default();
    l.add(s, 1.0, price_per_kwh, currency);
    l
}

/// One local day of the bill.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Day {
    /// Local midnight the day starts at (Unix seconds).
    pub start: i64,
    #[serde(flatten)]
    pub line: Line,
}

const DAY: i64 = 86_400;

/// Local midnight at or before `ts`; `offset_s` = local time − UTC.
fn midnight(ts: i64, offset_s: i64) -> i64 {
    (ts + offset_s).div_euclid(DAY) * DAY - offset_s
}

/// Sessions added up per local day, newest day first. A session that runs past
/// midnight is split by the time it ran in each day.
pub fn days(sessions: &[WorkSession], price_per_kwh: f64, currency: &str, offset_s: i64) -> Vec<Day> {
    let mut out: Vec<Day> = Vec::new();
    for s in sessions {
        let (start, end) = (s.start, s.last.max(s.start));
        let span = (end - start) as f64;
        let mut from = midnight(start, offset_s);
        while from <= end {
            let to = from + DAY;
            let share = if span > 0.0 { (end.min(to) - start.max(from)) as f64 / span } else { 1.0 };
            if share > 0.0 || span == 0.0 {
                let i = match out.iter().position(|d| d.start == from) {
                    Some(i) => i,
                    None => {
                        out.push(Day { start: from, line: Line::default() });
                        out.len() - 1
                    }
                };
                out[i].line.add(s, share, price_per_kwh, currency);
            }
            if span == 0.0 {
                break;
            }
            from = to;
        }
    }
    out.sort_by_key(|d| std::cmp::Reverse(d.start));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(start: i64, last: i64, kwh: f64, revenue: Option<f64>, currency: Option<&str>) -> WorkSession {
        WorkSession {
            id: None,
            mode: "mining".into(),
            label: "x".into(),
            start,
            last,
            seconds: (last - start) as f64,
            energy_kwh: kwh,
            revenue,
            cost: None,
            btc: None,
            currency: currency.map(str::to_string),
        }
    }

    const T0: i64 = 1_798_675_200; // 2026-12-31 00:00 UTC

    #[test]
    fn heat_costs_the_same_as_from_a_plain_heater_minus_what_came_back() {
        let l = session(&s(T0, T0 + 3600, 0.2, Some(0.4), Some("CZK")), 5.0, "CZK");
        assert!((l.kwh - 0.2).abs() < 1e-12 && (l.cost - 1.0).abs() < 1e-12);
        assert!((l.plain_heater() - 1.0).abs() < 1e-12);
        assert!((l.net() - 0.6).abs() < 1e-12);
        let folding = session(&s(T0, T0 + 3600, 0.2, None, None), 5.0, "CZK");
        assert_eq!(folding.revenue, 0.0);
        assert!((folding.net() - folding.plain_heater()).abs() < 1e-12);
    }

    #[test]
    fn revenue_in_another_currency_is_not_mixed_in() {
        let l = session(&s(T0, T0 + 60, 0.1, Some(2.0), Some("EUR")), 5.0, "CZK");
        assert_eq!(l.revenue, 0.0);
        assert!(l.revenue_elsewhere);
        assert!(!session(&s(T0, T0 + 60, 0.1, Some(2.0), Some("czk")), 5.0, "CZK").revenue_elsewhere);
    }

    #[test]
    fn a_session_over_midnight_is_split_by_time() {
        // 22:00 → 04:00 local in UTC+1: 2 h on the first day, 4 h on the next.
        let offset = 3600;
        let start = T0 + DAY + 22 * 3600 - offset; // 2027-01-01 22:00 local
        let d = days(&[s(start, start + 6 * 3600, 6.0, None, None)], 5.0, "CZK", offset);
        assert_eq!(d.len(), 2);
        assert!(d[0].start > d[1].start, "newest first");
        assert!((d[1].line.kwh - 2.0).abs() < 1e-9 && (d[0].line.kwh - 4.0).abs() < 1e-9, "{d:?}");
        assert_eq!((d[0].start + offset) % DAY, 0, "local midnight");
        let sum: f64 = d.iter().map(|x| x.line.seconds).sum();
        assert!((sum - 6.0 * 3600.0).abs() < 1e-6);
    }

    #[test]
    fn sessions_of_one_day_add_up_and_empty_ones_count() {
        let d = days(
            &[s(T0 + 3600, T0 + 7200, 0.5, Some(1.0), Some("CZK")), s(T0 + 9000, T0 + 9000, 0.0, None, None)],
            4.0,
            "CZK",
            0,
        );
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].start, T0);
        assert!((d[0].line.cost - 2.0).abs() < 1e-12 && (d[0].line.net() - 1.0).abs() < 1e-12);
    }

    #[test]
    fn midnight_works_before_1970_and_west_of_utc() {
        assert_eq!(midnight(T0 + 5, -5 * 3600), T0 - DAY + 5 * 3600);
        assert_eq!(midnight(-1, 0), -DAY);
    }
}
