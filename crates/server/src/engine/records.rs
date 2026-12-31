//! What the engine writes down: events and the history of measurements.

use super::*;

impl Engine {
    /// Airing / space heater changes go to the event log, so calibration can
    /// leave those periods out (or model them).
    pub(super) fn log_activity(&mut self, ts: i64, before: RoomActivity, now: RoomActivity, room_c: f64) {
        let Some(store) = self.store.as_mut() else { return };
        let mut changes = Vec::new();
        if before.airing != now.airing {
            changes.push(if now.airing {
                ("room.airing.start", "Airing started")
            } else {
                ("room.airing.stop", "Airing stopped")
            });
        }
        if before.people != now.people {
            changes.push(("room.people", "People in the room changed"));
        }
        if before.cat != now.cat {
            changes.push(if now.cat {
                ("room.cat.on", "Cat counted (easter egg)")
            } else {
                ("room.cat.off", "Cat no longer counted")
            });
        }
        if before.space_heater != now.space_heater {
            changes.push(if now.space_heater {
                ("room.heater.on", "Space heater on")
            } else {
                ("room.heater.off", "Space heater off")
            });
        }
        // Local event log only; never served to other machines.
        let data = serde_json::json!({
            "room_c": room_c, "airing": now.airing, "space_heater": now.space_heater,
            "people": now.people, "cat": now.cat,
        });
        for (kind, msg) in changes {
            if let Err(e) = store.log_event(ts, Level::Info, kind, msg, Some(&data)) {
                tracing::warn!("logging activity failed: {e}");
            }
        }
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
        let data = serde_json::json!({ "estimated_c": estimated, "observed_c": observed, "from": from });
        let msg = match from {
            Some(m) => format!("Room set to {observed:.1} °C, corrected on {m} (model said {estimated:.1} °C)"),
            None => format!("Room set to {observed:.1} °C (model said {estimated:.1} °C)"),
        };
        if let Err(e) = store.log_event(ts, Level::Info, "room.observed", &msg, Some(&data)) {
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
