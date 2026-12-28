//! HashHeater desktop app: a native window around the same dashboard the
//! browser shows. The app runs the engine and local server itself, unless a
//! HashHeater server is already running, in which case it just connects.

// No console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use hashheater_server::{app, UiSource};
use tauri::{WebviewUrl, WebviewWindowBuilder};

const PORT: u16 = 7878;

/// Start the backend (or find a running one) and return the dashboard URL.
fn start_backend() -> anyhow::Result<String> {
    if app::already_running(PORT) {
        return Ok(format!("http://localhost:{PORT}/"));
    }
    let sim = std::env::args().any(|a| a == "--sim");
    let built = app::build(app::Options { sim, allow_hosts: vec![], ui: UiSource::detect(None, &[]), history: true })?;

    // Bind now so we know the port before the window opens. If 7878 is taken
    // by something else, fall back to any free port.
    let listener =
        std::net::TcpListener::bind(("127.0.0.1", PORT)).or_else(|_| std::net::TcpListener::bind(("127.0.0.1", 0)))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();

    std::thread::Builder::new().name("hashheater-server".into()).spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
            if let Err(e) = axum::serve(listener, built.router).await {
                eprintln!("server stopped: {e}");
            }
        });
    })?;
    Ok(format!("http://localhost:{port}/"))
}

fn main() {
    let url = match start_backend() {
        Ok(u) => u,
        Err(e) => {
            eprintln!("HashHeater could not start: {e}");
            std::process::exit(1);
        }
    };

    tauri::Builder::default()
        .setup(move |app| {
            WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url.parse()?))
                .title("HashHeater")
                .inner_size(1180.0, 820.0)
                .min_inner_size(420.0, 520.0)
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running HashHeater");
}
