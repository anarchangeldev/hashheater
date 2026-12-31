//! Heat load, mining, Folding@home and sensor helper programs.

use crate::*;
use hashheater_core::workload::folding;
use hashheater_core::workload::miner::MiningConfig;
use std::path::{Path, PathBuf};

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
    let Ok(m) = st.mining.lock().map(|m| m.clone()) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    caller.json(m)
}

pub(crate) async fn get_mining(State(st): State<AppState>, caller: Caller) -> Response {
    caller.json(st.settings.read(|c| c.workload.mining.clone()))
}

/// Start a sensor helper program on this machine (LibreHardwareMonitor).
/// Only from this machine, with the token; Windows asks for admin rights.
pub(crate) async fn start_provider(
    _: OnlyHere,
    _: Token,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    match id.as_str() {
        #[cfg(windows)]
        "lhm" => {
            use hashheater_core::sensors::lhm;
            start("LibreHardwareMonitor", lhm::find_installed(), lhm::launch).await
        }
        "fah" => start("Folding@home", folding::find_installed(), folding::launch).await,
        _ => (StatusCode::NOT_FOUND, "this program can't be started from here").into_response(),
    }
}

async fn start(name: &str, found: Option<PathBuf>, launch: fn(&Path) -> anyhow::Result<()>) -> Response {
    let Some(path) = found else { return (StatusCode::NOT_FOUND, format!("{name} is not installed")).into_response() };
    match tokio::task::spawn_blocking(move || launch(&path)).await {
        Ok(Ok(())) => {
            tracing::info!("started {name}");
            StatusCode::ACCEPTED.into_response()
        }
        Ok(Err(e)) => (StatusCode::CONFLICT, e.to_string()).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Save the miner setup `setup` makes from the current one. Only for a
/// caller on this machine: the wallet decides where the money goes, and the binary
/// is a program HashHeater will run.
fn save_mining(
    st: &AppState,
    _: OnlyHere,
    setup: impl FnOnce(&MiningConfig) -> Result<MiningConfig, String>,
) -> Response {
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
    here: OnlyHere,
    _: Token,
    Json(new): Json<MiningConfig>,
) -> Response {
    save_mining(&st, here, |_| Ok(new))
}

/// Change only the parts of the miner setup named in the body, e.g.
/// `{"switching": "manual", "selected": "profile-2"}`. The profiles are
/// one value.
pub(crate) async fn patch_mining(
    State(st): State<AppState>,
    here: OnlyHere,
    _: Token,
    Json(change): Json<serde_json::Map<String, serde_json::Value>>,
) -> Response {
    save_mining(&st, here, |current| patched(current, change.into()))
}

#[derive(Deserialize)]
pub(crate) struct WorkloadChange {
    mode: Option<hashheater_core::workload::Mode>,
    #[serde(alias = "intensity")]
    intensity_pct: Option<f64>,
}

pub(crate) async fn workload_status(State(st): State<AppState>, caller: Caller) -> Response {
    match st.workload.lock() {
        Ok(w) => caller.json(w.status()),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Heat mode on/off and intensity. Turning off is immediate; turning on
/// starts within a second, after a fresh guard check. The intensity is
/// remembered; the mode is not (after a restart heating is off).
pub(crate) async fn set_workload(
    State(st): State<AppState>,
    caller: Caller,
    _: Token,
    Json(c): Json<WorkloadChange>,
) -> Response {
    match engine::set_workload(&st.workload, &st.settings, c.mode, c.intensity_pct) {
        Ok(status) => caller.json(status),
        Err(why) => (StatusCode::UNPROCESSABLE_ENTITY, why).into_response(),
    }
}
