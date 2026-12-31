//! Work sessions (mining, folding, heat): what ran, for how long, and what
//! it used and earned.

use super::*;
use hashheater_core::storage::WorkSession;

/// A stopped session that starts again within this long (an update, a
/// guard pause) continues instead of starting a new one.
const SESSION_RESUME_S: i64 = 5 * 60;
const SESSION_SAVE_EVERY: Duration = Duration::from_secs(30);

impl Engine {
    /// Add this tick to the running work session: time, extra energy at the
    /// price of now and, for mining, the estimated earnings.
    pub(super) fn track_session(
        &mut self,
        w: &hashheater_core::workload::WorkloadStatus,
        electricity: &ElectricityConfig,
        dt: f64,
        ts: i64,
        now: Instant,
    ) {
        use hashheater_core::workload::RunState;
        let running = w.state == RunState::Running && w.mode != Mode::Off;
        let (label, estimate) = if w.mode == Mode::Mining {
            let m = self.mining.lock().ok();
            let p = m.as_ref().and_then(|m| {
                let id = m.running.clone().or_else(|| m.active.clone())?;
                m.profiles.iter().find(|p| p.id == id).cloned()
            });
            // Just after a change of the currency the estimate is still in the old one.
            let ours = m.as_ref().is_some_and(|m| m.currency == electricity.currency);
            (p.as_ref().map(|p| p.name.clone()), p.map(|p| p.estimate).filter(|_| ours))
        } else {
            (None, None)
        };
        let currency = Some(electricity.currency.clone());
        let label = label.or_else(|| w.workload.clone()).unwrap_or_else(|| w.mode.label().to_string());
        let mode = w.mode.label();
        // The same work, paid in the same money.
        let same = |s: &WorkSession| s.mode == mode && s.label == label && s.currency == currency;
        // Finish the session when work stops or changes.
        if self.session.as_ref().is_some_and(|s| !running || !same(s)) {
            self.save_session(now);
            self.session = None;
        }
        if !running {
            return;
        }
        if self.session.is_none() {
            let resumed = self
                .store
                .as_ref()
                .and_then(|st| st.sessions(None, 1).ok())
                .and_then(|mut v| v.pop())
                .filter(|s| same(s) && s.last >= ts - SESSION_RESUME_S);
            self.session = Some(resumed.unwrap_or_else(|| WorkSession {
                id: None,
                mode: mode.to_string(),
                label: label.clone(),
                start: ts,
                last: ts,
                seconds: 0.0,
                energy_kwh: 0.0,
                revenue: None,
                cost: None,
                btc: None,
                currency: currency.clone(),
            }));
        }
        let Some(s) = self.session.as_mut() else { return };
        let dt = dt.clamp(0.0, 10.0);
        s.last = ts;
        s.seconds += dt;
        if let Some(a) = w.added_w {
            let kwh = a.value.max(0.0) * dt / 3.6e6;
            s.energy_kwh += kwh;
            s.cost = Some(s.cost.unwrap_or(0.0) + kwh * electricity.price_per_kwh);
        }
        if let Some(e) = estimate {
            let day = dt / 86_400.0;
            let add = |acc: &mut Option<f64>, per_day: Option<f64>| {
                if let Some(v) = per_day.filter(|v| v.is_finite()) {
                    *acc = Some(acc.unwrap_or(0.0) + v * day);
                }
            };
            add(&mut s.revenue, e.revenue_day);
            add(&mut s.btc, e.revenue_btc_day);
        }
        if self.session_saved.is_none_or(|t| now - t >= SESSION_SAVE_EVERY) || s.id.is_none() {
            self.save_session(now);
        }
    }

    pub(super) fn save_session(&mut self, now: Instant) {
        let (Some(store), Some(s)) = (self.store.as_mut(), self.session.as_mut()) else { return };
        match store.save_session(s) {
            Ok(id) => s.id = Some(id),
            Err(e) => tracing::warn!("saving the work session failed: {e}"),
        }
        self.session_saved = Some(now);
    }
}
