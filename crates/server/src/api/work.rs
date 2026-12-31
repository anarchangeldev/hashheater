//! Heat load, mining, Folding@home and sensor helper programs.

use crate::*;

pub(crate) async fn science_status(State(st): State<AppState>) -> Response {
    let d = st.science.as_ref().map(|h| h.details()).unwrap_or_else(|| {
        hashheater_core::workload::folding::FoldingDetails {
            web_control: hashheater_core::workload::folding::WEB_CONTROL,
            ..Default::default()
        }
    });
    Json(d).into_response()
}

pub(crate) async fn mining_status(State(st): State<AppState>, peer: Peer) -> Response {
    let Ok(mut m) = st.mining.lock().map(|m| m.clone()) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if !is_local(&peer) {
        // What you play and your pool balance stay on this machine.
        m.redact_for_network();
    }
    Json(m).into_response()
}

pub(crate) async fn get_mining(State(st): State<AppState>, peer: Peer) -> Response {
    let m = st.settings.read(|c| c.workload.mining.clone());
    Json(if is_local(&peer) { m } else { m.redacted() }).into_response()
}

/// Miner, binary, pool, wallet. Only from this machine: the wallet decides
/// where the money goes, and the binary is a program HashHeater will run.
/// Start a sensor helper program on this machine (LibreHardwareMonitor).
/// Only from this machine, with the token; Windows asks for admin rights.
pub(crate) async fn start_provider(
    State(st): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    if !is_local(&peer) {
        return (StatusCode::FORBIDDEN, "sensor programs can only be started on this machine").into_response();
    }
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    match id.as_str() {
        #[cfg(windows)]
        "lhm" => {
            let Some(path) = hashheater_core::sensors::lhm::find_installed() else {
                return (StatusCode::NOT_FOUND, "LibreHardwareMonitor is not installed").into_response();
            };
            match tokio::task::spawn_blocking(move || hashheater_core::sensors::lhm::launch(&path)).await {
                Ok(Ok(())) => {
                    tracing::info!("started LibreHardwareMonitor");
                    StatusCode::ACCEPTED.into_response()
                }
                Ok(Err(e)) => (StatusCode::CONFLICT, e.to_string()).into_response(),
                Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
        }
        "fah" => {
            let Some(path) = hashheater_core::workload::folding::find_installed() else {
                return (StatusCode::NOT_FOUND, "Folding@home is not installed").into_response();
            };
            match tokio::task::spawn_blocking(move || hashheater_core::workload::folding::launch(&path)).await {
                Ok(Ok(())) => {
                    tracing::info!("started the Folding@home client");
                    StatusCode::ACCEPTED.into_response()
                }
                Ok(Err(e)) => (StatusCode::CONFLICT, e.to_string()).into_response(),
                Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
        }
        _ => (StatusCode::NOT_FOUND, "this program can't be started from here").into_response(),
    }
}

pub(crate) async fn put_mining(
    State(st): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    Json(mut new): Json<hashheater_core::workload::miner::MiningConfig>,
) -> Response {
    if !is_local(&peer) {
        return (StatusCode::FORBIDDEN, "mining can only be set up on this machine").into_response();
    }
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    if let Err(msg) = new.validate() {
        return (StatusCode::UNPROCESSABLE_ENTITY, msg).into_response();
    }

    let saved = st.settings.change(|c| {
        new.keep_secrets_from(&c.workload.mining);
        c.workload.mining = new;

        Ok(c.workload.mining.clone())
    });

    saved.map_or_else(refused, |mining| Json(mining).into_response())
}

#[derive(Deserialize)]
pub(crate) struct WorkloadChange {
    mode: Option<hashheater_core::workload::Mode>,
    #[serde(alias = "intensity")]
    intensity_pct: Option<f64>,
}

pub(crate) async fn workload_status(State(st): State<AppState>) -> Response {
    match st.workload.lock() {
        Ok(w) => Json(w.status()).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Heat mode on/off and intensity. Turning off is immediate; turning on
/// starts within a second, after a fresh guard check. The intensity is
/// remembered; the mode is not (after a restart heating is off).
pub(crate) async fn set_workload(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(c): Json<WorkloadChange>,
) -> Response {
    if let Err(e) = st.guard.check_token(&headers) {
        return e.into_response();
    }
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    let status = match st.workload.lock() {
        Ok(mut w) => match w.set(c.mode, c.intensity_pct, ts) {
            Ok(()) => w.status(),
            Err(msg) => return (StatusCode::UNPROCESSABLE_ENTITY, msg).into_response(),
        },
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    // The mode is only used with "resume on start".
    remember(&st.settings, "the heat load's intensity and mode", |c| {
        c.workload.intensity_pct = status.intensity_pct;
        c.workload.last_mode = status.mode;
    });
    Json(status).into_response()
}
