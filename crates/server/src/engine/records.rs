//! What the engine writes down: events and the history of measurements.

use super::*;
use hashheater_core::room::learning::{AIRING_OFF, AIRING_ON, CORRECTED, HEATER_OFF, HEATER_ON};
use hashheater_core::room::report::correction_data;

impl Engine {
    /// What was switched goes to the event log, so calibration can leave
    /// those periods out (or model them). Answers with the kinds.
    pub(super) fn log_activity(
        &mut self,
        ts: i64,
        before: RoomActivity,
        now: RoomActivity,
        room_c: f64,
    ) -> Vec<&'static str> {
        let switched = |was: bool, is: bool, on, off| (was != is).then_some(if is { on } else { off });
        let changes = [
            switched(before.airing, now.airing, (AIRING_ON, "Airing started"), (AIRING_OFF, "Airing stopped")),
            (before.people != now.people).then_some(("room.people", "People in the room changed")),
            switched(
                before.cat,
                now.cat,
                ("room.cat.on", "Cat counted (easter egg)"),
                ("room.cat.off", "Cat no longer counted"),
            ),
            switched(
                before.space_heater,
                now.space_heater,
                (HEATER_ON, "Space heater on"),
                (HEATER_OFF, "Space heater off"),
            ),
        ];
        // Local event log only; never served to other machines.
        let data = serde_json::json!({
            "room_c": room_c, "airing": now.airing, "space_heater": now.space_heater,
            "people": now.people, "cat": now.cat,
        });
        let changes = changes.into_iter().flatten();
        if let Some(store) = self.store.as_mut() {
            for (kind, msg) in changes.clone() {
                if let Err(e) = store.log_event(ts, Level::Info, kind, msg, Some(&data)) {
                    tracing::warn!("logging activity failed: {e}");
                }
            }
        }

        changes.map(|(kind, _)| kind).collect()
    }

    /// Every workload start, stop, guard trip and mode change goes to the event log.
    pub(super) fn log_workload_events(&mut self) {
        let events = match self.workload.lock() {
            Ok(mut w) => w.take_events(),
            Err(_) => return,
        };
        let ts = unix_now() as i64;
        for e in events {
            tracing::info!("{}: {}", e.kind, e.message);
            if let Some(store) = self.store.as_mut() {
                if let Err(err) = store.log_event(ts, e.level, e.kind, &e.message, Some(&e.data)) {
                    tracing::warn!("logging workload event failed: {err}");
                }
            }
        }
    }

    pub(super) fn log_observation(&mut self, ts: i64, estimated: f64, observed: f64, from: Option<&str>) {
        let Some(store) = self.store.as_mut() else { return };
        let data = correction_data(estimated, observed, from);
        let msg = match from {
            Some(m) => format!("Room set to {observed:.1} °C, corrected on {m} (model said {estimated:.1} °C)"),
            None => format!("Room set to {observed:.1} °C (model said {estimated:.1} °C)"),
        };
        if let Err(e) = store.log_event(ts, Level::Info, CORRECTED, &msg, Some(&data)) {
            tracing::warn!("logging observation failed: {e}");
        }
    }

    /// The room is described differently now, changed on another machine or
    /// by moving into another room.
    pub(super) fn log_described(&mut self, ts: i64) {
        let Some(store) = self.store.as_mut() else { return };
        if let Err(e) = store.log_described(ts) {
            tracing::warn!("logging the new description failed: {e}");
        }
    }

    pub(super) fn record(&mut self, ts: i64, snap: &Snapshot, thermal: &Thermal) {
        let Some(store) = self.store.as_mut() else { return };
        let mut values: Vec<(String, f64)> =
            vec![("heat_w".into(), snap.heat.heat_w.value), ("room_c".into(), snap.room.current_c)];
        for d in &snap.devices {
            if let Some(p) = d.power_w {
                values.push((format!("{}/power_w", d.id), p.value));
            }
            if let Some(t) = d.temp_c {
                values.push((format!("{}/temp_c", d.id), t.value));
            }
            if let Some(l) = d.load_pct {
                values.push((format!("{}/load_pct", d.id), l));
            }
            if let Some(f) = d.fan_pct {
                values.push((format!("{}/fan_pct", d.id), f));
            }
            // Board and drive extras (temperatures and fans), not every voltage.
            for sv in d.sensors.iter().filter(|sv| matches!(sv.kind.as_str(), "temperature" | "fan")) {
                values.push((format!("{}/{}", d.id, sv.id), sv.value));
            }
        }
        // What the workload did: heat added, applied intensity and its own
        // figures (points per day, hashrate…), also for modes not running now.
        let w = &snap.workload;
        values.push(("workload/effective_pct".into(), w.effective_pct));
        if let Some(a) = w.added_w {
            values.push(("workload/added_w".into(), a.value));
        }
        for m in &w.modes {
            for st in &m.stats {
                values.push((format!("workload/{}/{}", m.mode.label(), st.id), st.plain_value()));
            }
        }
        // What the room model went by, to run it again over the past.
        values.push(("room/base_c".into(), snap.room.base_c));
        values.push(("room/learned_c".into(), snap.room.learned.map_or(0.0, |l| l.offset_c)));
        values.push(("room/loss_w_per_k".into(), thermal.model.loss_w_per_k));
        values.push(("room/capacity_j_per_k".into(), thermal.model.heat_capacity_j_per_k));
        values.push(("room/outdoor_c".into(), snap.room.outdoor_c));
        values.push(("room/other_heat_w".into(), snap.room.other_heat_w));
        let refs: Vec<(&str, f64)> = values.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        if let Err(e) = store.record(ts, &refs) {
            tracing::warn!("recording metrics failed: {e}");
        }
    }
}
