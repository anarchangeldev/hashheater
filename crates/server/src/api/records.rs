//! History, events, work sessions, the weather and Prometheus metrics.

use crate::*;

#[derive(Deserialize)]
pub(crate) struct HistoryQuery {
    series: String,
    from: Option<i64>,
    to: Option<i64>,
}

pub(crate) async fn history(State(st): State<AppState>, caller: Caller, Query(q): Query<HistoryQuery>) -> Response {
    if !caller.is_here() && q.series.starts_with("room/") {
        // What the model went by: the heat of people, entered or learned
        // from corrections, which snapshots leave out for the network.
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(store) = st.store else { return (StatusCode::NOT_FOUND, "history disabled").into_response() };
    let to = q.to.unwrap_or(i64::MAX);
    let from = q.from.unwrap_or(0);
    let result = tokio::task::spawn_blocking(move || {
        store.lock().map_err(|_| anyhow::anyhow!("lock"))?.series(&q.series, from, to)
    })
    .await;
    match result {
        Ok(Ok(points)) => Json(points).into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The weather as this machine sees it (where it's for stays local).
pub(crate) async fn weather_status(State(st): State<AppState>, _: OnlyHere) -> Response {
    let now =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let Ok(w) = st.weather.lock().map(|w| w.clone()) else { return StatusCode::INTERNAL_SERVER_ERROR.into_response() };
    let cfg = st.settings.read(|c| c.weather.clone());
    Json(serde_json::json!({
        "enabled": cfg.enabled,
        "label": cfg.label,
        "outdoor_c": w.outdoor_c(now),
        "fetched_at": w.fetched_at,
        "error": w.error,
        "sent": cfg.enabled.then(|| cfg.url()),
    }))
    .into_response()
}

#[derive(Deserialize)]
pub(crate) struct SessionsQuery {
    mode: Option<String>,
    limit: Option<usize>,
}

/// Past and current work sessions (mining, folding, heat), newest first.
pub(crate) async fn sessions(State(st): State<AppState>, Query(q): Query<SessionsQuery>) -> Response {
    let Some(store) = st.store else { return (StatusCode::NOT_FOUND, "history disabled").into_response() };
    let limit = q.limit.unwrap_or(500).min(5000);
    let result = tokio::task::spawn_blocking(move || {
        store.lock().map_err(|_| anyhow::anyhow!("lock"))?.sessions(q.mode.as_deref(), limit)
    })
    .await;
    match result {
        Ok(Ok(s)) => Json(s).into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
pub(crate) struct TotalsQuery {
    mode: String,
}

/// Everything ever done in one mode, per currency.
pub(crate) async fn session_totals(State(st): State<AppState>, Query(q): Query<TotalsQuery>) -> Response {
    let Some(store) = st.store else { return (StatusCode::NOT_FOUND, "history disabled").into_response() };
    let result =
        tokio::task::spawn_blocking(move || store.lock().map_err(|_| anyhow::anyhow!("lock"))?.work_totals(&q.mode))
            .await;
    match result {
        Ok(Ok(t)) => Json(t).into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
pub(crate) struct EventsQuery {
    limit: Option<usize>,
}

pub(crate) async fn events(State(st): State<AppState>, caller: Caller, Query(q): Query<EventsQuery>) -> Response {
    let Some(store) = st.store else { return Json(Vec::<()>::new()).into_response() };
    let limit = q.limit.unwrap_or(100).min(1000);
    let result =
        tokio::task::spawn_blocking(move || store.lock().map_err(|_| anyhow::anyhow!("lock"))?.recent_events(limit))
            .await;
    match result {
        Ok(Ok(events)) => caller.json(events),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

pub(crate) fn prom_label(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', " ")
}

pub(crate) async fn metrics(State(st): State<AppState>) -> Response {
    let Some(s) = st.latest.borrow().clone() else { return no_data() };
    // Never who is home, for anyone: the forecast without people and the cat.
    let s = Caller::Elsewhere.sees(s.as_ref().clone());
    let mut out = String::new();
    let mut gauge = |name: &str, help: &str, rows: Vec<(String, f64)>| {
        let _ = writeln!(out, "# HELP hashheater_{name} {help}\n# TYPE hashheater_{name} gauge");
        for (labels, v) in rows {
            let _ = writeln!(out, "hashheater_{name}{labels} {v}");
        }
    };
    gauge("heat_watts", "Heat delivered to the room (= wall power).", vec![(String::new(), s.heat.heat_w.value)]);
    gauge("room_celsius", "Room temperature (measured or modelled).", vec![(String::new(), s.room.current_c)]);
    gauge("room_target_celsius", "Target room temperature.", vec![(String::new(), s.room.target_c)]);
    gauge(
        "room_equilibrium_celsius",
        "Temperature the room settles at with current heat.",
        vec![(String::new(), s.forecast.equilibrium_c)],
    );
    if let Some(dk) = s.heat.exhaust_delta_k {
        gauge("exhaust_delta_kelvin", "Exhaust air above room temperature.", vec![(String::new(), dk)]);
    }
    let running = if s.workload.running { 1.0 } else { 0.0 };
    gauge("load_running", "1 while a heat load, mining or folding works.", vec![(String::new(), running)]);
    let dev = |f: &dyn Fn(&hashheater_core::sensors::DeviceSample) -> Option<f64>| {
        s.devices
            .iter()
            .filter_map(|d| {
                f(d).map(|v| (format!("{{device=\"{}\",name=\"{}\"}}", prom_label(&d.id), prom_label(&d.name)), v))
            })
            .collect::<Vec<_>>()
    };
    gauge("device_power_watts", "Device power draw.", dev(&|d| d.power_w.map(|r| r.value)));
    gauge("device_temperature_celsius", "Device temperature.", dev(&|d| d.temp_c.map(|r| r.value)));
    gauge("device_load_percent", "Device utilisation.", dev(&|d| d.load_pct));
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], out).into_response()
}
