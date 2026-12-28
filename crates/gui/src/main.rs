//! HashHeater desktop app: a native window around the same dashboard the
//! browser shows. The app runs the engine and local server itself, unless a
//! HashHeater server is already running, in which case it just connects.

// No console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use hashheater_server::{app, UiSource};
use tauri::{WebviewUrl, WebviewWindowBuilder};

const PORT: u16 = 7878;

struct Backend {
    url: String,
    /// API token, handed to the dashboard so settings can be saved.
    token: String,
}

/// Start the backend (or find a running one).
fn start_backend() -> anyhow::Result<Backend> {
    if app::already_running(PORT) {
        // Same user, same token file as the running server.
        return Ok(Backend { url: format!("http://localhost:{PORT}/"), token: app::token()? });
    }
    let sim = std::env::args().any(|a| a == "--sim");
    let built = app::build(app::Options {
        sim,
        allow_hosts: vec![],
        ui: UiSource::detect(None, &[]),
        history: true,
        lan_port: None,
    })?;

    // Bind now so we know the port before the window opens. If 7878 is taken
    // by something else, fall back to any free port.
    let listener =
        std::net::TcpListener::bind(("127.0.0.1", PORT)).or_else(|_| std::net::TcpListener::bind(("127.0.0.1", 0)))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();

    let router = built.router;
    std::thread::Builder::new().name("hashheater-server".into()).spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
            if let Err(e) = axum::serve(listener, router).await {
                eprintln!("server stopped: {e}");
            }
        });
    })?;
    Ok(Backend { url: format!("http://localhost:{port}/"), token: built.token })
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

    tauri::Builder::default()
        .setup(move |app| {
            WebviewWindowBuilder::new(app, "main", WebviewUrl::External(backend.url.parse()?))
                .title("HashHeater")
                .inner_size(1180.0, 820.0)
                .min_inner_size(420.0, 520.0)
                .initialization_script(&init)
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running HashHeater");
}
