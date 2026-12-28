//! HashHeater desktop app: a native window around the same dashboard the
//! browser shows. The app runs the engine and local server itself, unless a
//! HashHeater server is already running, in which case it just connects.
//! The fleet is turned on and off from the dashboard (Fleet tab).

// No console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use hashheater_server::{app, UiSource};
use std::sync::Arc;
use tauri::{RunEvent, WebviewUrl, WebviewWindowBuilder};

const PORT: u16 = 7878;

struct Backend {
    url: String,
    /// API token, handed to the dashboard so settings can be saved.
    token: String,
    /// `None` when we attached to an already running server.
    fleet: Option<Arc<hashheater_server::lan::FleetControl>>,
    _runtime: Option<tokio::runtime::Runtime>,
}

/// Start the backend (or find a running one).
fn start_backend() -> anyhow::Result<Backend> {
    if app::already_running(PORT) {
        // Same user, same token file as the running server.
        return Ok(Backend {
            url: format!("http://localhost:{PORT}/"),
            token: app::token()?,
            fleet: None,
            _runtime: None,
        });
    }
    let sim = std::env::args().any(|a| a == "--sim");
    let runtime = tokio::runtime::Runtime::new()?;

    // Localhost only. If 7878 is taken by something else, use any free port.
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind(("127.0.0.1", PORT)))
        .or_else(|_| runtime.block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0))))?;
    let port = listener.local_addr()?.port();

    let built = app::build(app::Options {
        sim,
        allow_hosts: vec![],
        ui: UiSource::detect(None, &[]),
        history: true,
        port,
        lan: false,
        handle: runtime.handle().clone(),
    })?;
    let router = built.router;
    runtime.spawn(async move {
        let app = router.into_make_service_with_connect_info::<std::net::SocketAddr>();
        if let Err(e) = axum::serve(listener, app).await {
            eprintln!("server stopped: {e}");
        }
    });
    Ok(Backend {
        url: format!("http://localhost:{port}/"),
        token: built.token,
        fleet: Some(built.fleet),
        _runtime: Some(runtime),
    })
}

fn main() {
    let backend = match start_backend() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("HashHeater could not start: {e}");
            std::process::exit(1);
        }
    };
    // The token is hex, so it is safe to put inside a JS string literal.
    let init = format!("window.__HASHHEATER_TOKEN__ = '{}';", backend.token);
    let url = backend.url.clone();
    let fleet = backend.fleet.clone();

    tauri::Builder::default()
        .setup(move |app| {
            WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url.parse()?))
                .title("HashHeater")
                .inner_size(1180.0, 820.0)
                .min_inner_size(420.0, 520.0)
                .initialization_script(&init)
                .build()?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while starting HashHeater")
        .run(move |_, event| {
            if let RunEvent::Exit = event {
                // Withdraw from the fleet cleanly (mDNS goodbye) before quitting.
                if let Some(f) = &fleet {
                    f.set_enabled(false, hashheater_server::lan::Approve::Nothing);
                }
            }
        });
    drop(backend);
}
