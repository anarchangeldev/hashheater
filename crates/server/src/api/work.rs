//! Heat load, mining, Folding@home and sensor helper programs.

use crate::*;
use hashheater_core::workload::miner::MiningConfig;

pub(crate) async fn science_status(State(st): State<AppState>) -> Response {
    let d = st.science.as_ref().map(|h| h.details()).unwrap_or_else(|| {
        hashheater_core::workload::folding::FoldingDetails {
            web_control: hashheater_core::workload::folding::WEB_CONTROL,
            ..Default::default()
        }
    });
    Json(d).into_response()
}

pub(crate) async fn mining_status(State(st): State<AppState>, caller: Caller) -> Response {
    let Ok(mut m) = st.mining.lock().map(|m| m.clone()) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if !caller.is_here() {
        // What you play and your pool balance stay on this machine.
        m.redact_for_network();
    }
    Json(m).into_response()
}

pub(crate) async fn get_mining(State(st): State<AppState>, caller: Caller) -> Response {
    let m = st.settings.read(|c| c.workload.mining.clone());
    Json(if caller.is_here() { m } else { m.redacted() }).into_response()
}

/// Miner, binary, pool, wallet. Only from this machine: the wallet decides
/// where the money goes, and the binary is a program HashHeater will run.
/// Start a sensor helper program on this machine (LibreHardwareMonitor).
/// Only from this machine, with the token; Windows asks for admin rights.
pub(crate) async fn start_provider(
    State(st): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    if !caller.is_here() {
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

/// Save the miner setup `setup` makes from the current one. Only from
/// this machine: the wallet decides where the money goes, and the binary
/// is a program HashHeater will run.
fn save_mining(
    st: &AppState,
    caller: Caller,
    headers: &HeaderMap,
    setup: impl FnOnce(&MiningConfig) -> Result<MiningConfig, String>,
) -> Response {
    if !caller.is_here() {
        return (StatusCode::FORBIDDEN, "mining can only be set up on this machine").into_response();
    }
    if let Err(e) = st.guard.check_token(headers) {
        return e.into_response();
    }

    let saved = st.settings.change(|c| {
        let mut new = setup(&c.workload.mining)?;
        new.validate()?;
        new.keep_secrets_from(&c.workload.mining);
        c.workload.mining = new;

        Ok(c.workload.mining.clone())
    });

    saved.map_or_else(refused, |mining| Json(mining).into_response())
}

pub(crate) async fn put_mining(
    State(st): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    Json(new): Json<MiningConfig>,
) -> Response {
    save_mining(&st, caller, &headers, |_| Ok(new))
}

/// Change only the parts of the miner setup named in the body, e.g.
/// `{"switching": "manual", "selected": "profile-2"}`. The profiles are
/// one value.
pub(crate) async fn patch_mining(
    State(st): State<AppState>,
    caller: Caller,
    headers: HeaderMap,
    Json(change): Json<serde_json::Map<String, serde_json::Value>>,
) -> Response {
    save_mining(&st, caller, &headers, |current| {
        let mut json = serde_json::to_value(current).map_err(|e| e.to_string())?;
        merge_json(&mut json, change.into());

        serde_json::from_value(json).map_err(|e| e.to_string())
    })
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

    match engine::set_workload(&st.workload, &st.settings, c.mode, c.intensity_pct) {
        Ok(status) => Json(status).into_response(),
        Err(why) => (StatusCode::UNPROCESSABLE_ENTITY, why).into_response(),
    }
}
