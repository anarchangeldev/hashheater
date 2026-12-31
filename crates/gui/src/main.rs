//! HashHeater desktop app: a native window around the same dashboard the
//! browser shows.
//!
//! - Runs the engine and local server itself, or attaches to an already
//!   running `hashheater serve`. If that server goes away, the app starts its
//!   own within a few seconds — it never sits on demo data.
//! - Starts with the computer when the user said yes: hidden, in the tray.
//! - Updates: checks GitHub Releases on start; the dashboard shows an
//!   "update available" banner and Settings → About has "Check for updates".
//!   Packages are verified against the public key in tauri.conf.json before
//!   they are installed.

// No console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::Context;
use hashheater_server::{app, UiSource};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};

/// Bring the window back (from the tray, the Dock or a second start).
fn show_main(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::UpdaterExt;

/// The usual port, or `HASHHEATER_PORT` (development: run a second app next to the real one).
fn port() -> u16 {
    std::env::var("HASHHEATER_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(hashheater_core::DEFAULT_PORT)
}

/// Given when the computer starts the app: no window, only the tray.
const IN_BACKGROUND: &str = "--background";

/// A test copy, running next to the real one.
fn is_dev() -> bool {
    std::env::var_os("HASHHEATER_HOME").is_some() || std::env::var_os("HASHHEATER_PORT").is_some()
}

/// A backend this app started itself.
struct Owned {
    running: app::Running,
    started: Instant,
    runtime: tokio::runtime::Runtime,
}

impl Owned {
    /// On a thread of its own: a runtime can't be ended from another one's
    /// thread, and an update asks from there.
    fn stop(self) {
        let stopping = std::thread::spawn(move || {
            self.running.stop();
            self.runtime.shutdown_timeout(Duration::from_secs(2));
        });
        let _ = stopping.join();
    }
}

fn listen(runtime: &tokio::runtime::Runtime, port: u16) -> anyhow::Result<tokio::net::TcpListener> {
    runtime
        .block_on(tokio::net::TcpListener::bind(("127.0.0.1", port)))
        .with_context(|| format!("port {port} can't be used, another program may have it"))
}

/// An engine that breaks right after every start isn't started over and over.
const RESTART_AFTER: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Core {
    owned: Mutex<Option<Owned>>,
    /// The app is on its way out: nothing starts any more.
    closing: AtomicBool,
}

impl Core {
    /// Make sure a HashHeater answers on our port: ours, or someone else's.
    fn ensure(&self) -> anyhow::Result<()> {
        let mut owned = self.owned.lock().map_err(|_| anyhow::anyhow!("lock"))?;
        if self.closing.load(Ordering::Relaxed) {
            return Ok(());
        }
        if let Some(broken) = owned.take_if(|o| o.running.broke() && o.started.elapsed() > RESTART_AFTER) {
            broken.stop();
        }
        if owned.is_some() || app::already_running(port()) {
            return Ok(());
        }
        let sim = std::env::args().any(|a| a == "--sim");
        let runtime = tokio::runtime::Runtime::new()?;
        let listener = listen(&runtime, port())?;
        let built = app::build(app::Options {
            sim,
            allow_hosts: vec![],
            ui: UiSource::detect(None, &[]),
            history: true,
            port: port(),
            lan: false,
            handle: runtime.handle().clone(),
            home: None,
            dial: Vec::new(),
        })?;
        let router = built.router;
        runtime.spawn(async move {
            let app = router.into_make_service_with_connect_info::<std::net::SocketAddr>();
            if let Err(e) = axum::serve(listener, app).await {
                tracing::error!("server stopped: {e}");
            }
        });
        *owned = Some(Owned { running: built.running, started: Instant::now(), runtime });
        Ok(())
    }

    fn shutdown(&self) {
        self.closing.store(true, Ordering::Relaxed);
        let mut owned = self.owned.lock().unwrap_or_else(|broken| broken.into_inner());
        if let Some(owned) = owned.take() {
            owned.stop();
        }
    }
}

// ---- commands the dashboard can call (only inside this app's window) ----

#[tauri::command]
fn start_core(core: tauri::State<'_, Arc<Core>>) -> Result<(), String> {
    core.ensure().map_err(|e| e.to_string())
}

/// Open one of *our own* pages (dashboard, /metrics, JSON endpoints) in the
/// default browser. Anything else is refused.
#[tauri::command]
fn open_in_browser(app: tauri::AppHandle, path: String) -> Result<(), String> {
    if !path.starts_with('/') || path.contains("://") || path.contains('\\') {
        return Err("only paths on this HashHeater are allowed".into());
    }
    let url = format!("http://localhost:{}{path}", port());
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

/// Show HashHeater's data folder (config, history) in the file manager.
#[tauri::command]
fn open_data_folder(app: tauri::AppHandle) -> Result<(), String> {
    let dir = hashheater_core::config::data_dir().ok_or("no data folder")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    app.opener().open_path(dir.to_string_lossy(), None::<&str>).map_err(|e| e.to_string())
}

/// `tauri.conf.json`, the capabilities and the icons (the macro may be used once only).
fn context<R: tauri::Runtime>() -> tauri::Context<R> {
    tauri::generate_context!()
}

/// Window title that tells test and simulated instances apart from the real one.
fn window_title() -> String {
    let sim = std::env::args().any(|a| a == "--sim");
    match (is_dev(), sim) {
        (true, true) => format!("HashHeater — dev, simulated (port {})", port()),
        (true, false) => format!("HashHeater — dev (port {})", port()),
        (false, true) => "HashHeater — simulated".into(),
        (false, false) => "HashHeater".into(),
    }
}

/// Whether the computer starts HashHeater when the user logs in.
#[tauri::command]
fn autostart(app: tauri::AppHandle) -> Result<bool, String> {
    if is_dev() {
        return Err("a test copy doesn't start with the computer".into());
    }

    app.autolaunch().is_enabled().map_err(|e| e.to_string())
}

/// A Mac runs a downloaded app that nobody moved yet from a made-up path,
/// and one in a disk image is gone with the image: neither is there at the
/// next login.
fn is_passing_place(exe: &std::path::Path) -> bool {
    cfg!(target_os = "macos") && (exe.starts_with("/Volumes") || exe.iter().any(|part| part == "AppTranslocation"))
}

/// Turn that on or off; answers what it is now.
#[tauri::command]
fn set_autostart(app: tauri::AppHandle, on: bool) -> Result<bool, String> {
    if autostart(app.clone())? != on {
        if on && std::env::current_exe().is_ok_and(|exe| is_passing_place(&exe)) {
            return Err("move HashHeater to the Applications folder and open it from there first".into());
        }

        let login = app.autolaunch();
        if on { login.enable() } else { login.disable() }.map_err(|e| e.to_string())?;
    }

    autostart(app)
}

#[derive(Serialize)]
struct UpdateInfo {
    available: bool,
    current: String,
    version: Option<String>,
    notes: Option<String>,
}

#[tauri::command]
async fn check_update(app: tauri::AppHandle) -> Result<UpdateInfo, String> {
    let current = app.package_info().version.to_string();
    let update = app.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())?;
    Ok(match update {
        Some(u) => UpdateInfo { available: true, current, version: Some(u.version.clone()), notes: u.body.clone() },
        None => UpdateInfo { available: false, current, version: None, notes: None },
    })
}

#[tauri::command]
async fn install_update(app: tauri::AppHandle) -> Result<(), String> {
    // Windows ends the app inside `install`, past its usual way out.
    let leaving = app.clone();
    let updater = app.updater_builder().on_before_exit(move || {
        leaving.state::<Arc<Core>>().shutdown();
        leaving.cleanup_before_exit();
    });
    let updater = updater.build().map_err(|e| e.to_string())?;
    let Some(update) = updater.check().await.map_err(|e| e.to_string())? else {
        return Err("no update available".into());
    };
    // download_and_install verifies the signature against the configured
    // public key and refuses anything that doesn't match.
    let bytes = update.download(|_, _| {}, || {}).await.map_err(|e| e.to_string())?;
    // Only once the update is here and verified: the restarted app resumes
    // the mode it was in. A failed install removes the marker again.
    hashheater_core::config::mark_update_restart();
    if let Err(e) = update.install(bytes) {
        let _ = hashheater_core::config::take_update_restart();
        return Err(e.to_string());
    }
    app.restart(); // on the way out it stops the core
}

/// Started with the computer: no window. An update starts the app again
/// with the same arguments, but then somebody is looking at it.
fn starts_hidden(args: impl IntoIterator<Item = String>, after_update: bool) -> bool {
    args.into_iter().any(|a| a == IN_BACKGROUND) && !after_update
}

/// The app can't start: say why and end. Without a window (and on Windows
/// without a console) it would just not be there.
fn say_why_not(app: &tauri::AppHandle, why: &anyhow::Error) {
    let why = format!("{why:#}");
    eprintln!("HashHeater could not start: {why}");
    let ending = app.clone();
    app.dialog()
        .message(why)
        .title("HashHeater could not start")
        .kind(MessageDialogKind::Error)
        .show(move |_| ending.exit(1));
}

fn main() {
    // Before the engine starts: it uses the update's marker up.
    let hidden = starts_hidden(std::env::args(), hashheater_core::config::restarted_by_update());
    let core = Arc::new(Core::default());
    let core_for_exit = core.clone();
    let mut builder = tauri::Builder::default();
    if !is_dev() {
        // First of all plugins: starting the app again only shows its window,
        // and not even that when it was the computer that started it.
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if !starts_hidden(args, false) {
                show_main(app);
            }
        }));
    }
    builder
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::Builder::new().arg(IN_BACKGROUND).build())
        .manage(core)
        .invoke_handler(tauri::generate_handler![
            start_core,
            check_update,
            install_update,
            open_in_browser,
            open_data_folder,
            autostart,
            set_autostart
        ])
        .setup(move |app| {
            // Not before: a second start of the app has ended by now.
            let core = app.state::<Arc<Core>>().inner().clone();
            if let Err(e) = core.ensure() {
                say_why_not(app.handle(), &e);
                return Ok(());
            }
            // Same user, same token file whether we own the server or not.
            let token = app::token().unwrap_or_default();
            // The token is hex, so it is safe to put inside a JS string literal.
            let init = format!("window.__HASHHEATER_TOKEN__ = '{token}'; window.__HASHHEATER_DESKTOP__ = true;");

            // Watchdog: if the server we attached to goes away, start our own.
            {
                let core = core.clone();
                std::thread::Builder::new()
                    .name("hashheater-core-watch".into())
                    .spawn(move || loop {
                        std::thread::sleep(Duration::from_secs(3));
                        if let Err(e) = core.ensure() {
                            tracing::error!("could not start the HashHeater core: {e}");
                        }
                    })
                    .expect("spawn watchdog");
            }

            let url = format!("http://localhost:{}/", port());
            WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url.parse()?))
                .title(window_title())
                .inner_size(1180.0, 820.0)
                .min_inner_size(420.0, 520.0)
                .initialization_script(&init)
                .visible(!hidden)
                .build()?;
            // A heater keeps heating with its window closed: it lives in the
            // tray, and Quit there really stops it.
            let open = MenuItem::with_id(app, "open", "Open HashHeater", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit HashHeater (stops heating)", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &quit])?;
            let mut tray =
                TrayIconBuilder::with_id("main").tooltip("HashHeater").menu(&menu).show_menu_on_left_click(false);
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.on_menu_event(|app, e| match e.id.as_ref() {
                "open" => show_main(app),
                "quit" => app.exit(0),
                _ => {}
            })
            .on_tray_icon_event(|tray, e| {
                if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                    show_main(tray.app_handle());
                }
            })
            .build(app)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the window hides it; HashHeater keeps running in the tray.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .build(context())
        .expect("error while starting HashHeater")
        .run(move |app, event| match event {
            RunEvent::Exit => core_for_exit.shutdown(),
            // macOS: clicking the Dock icon brings the hidden window back.
            #[cfg(target_os = "macos")]
            RunEvent::Reopen { .. } => show_main(app),
            _ => {
                let _ = app;
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_os = "macos")]
    fn an_app_that_was_not_moved_yet_cannot_start_with_the_mac() {
        let inside = "HashHeater.app/Contents/MacOS/hashheater-gui";
        let passing = |dir: &str| is_passing_place(&std::path::Path::new(dir).join(inside));

        assert!(passing("/private/var/folders/ab/cd/T/AppTranslocation/0A1B/d"));
        assert!(passing("/Volumes/HashHeater"));
        assert!(!passing("/Applications"));
        assert!(!passing("/Users/me/Applications"));
    }

    #[test]
    fn a_taken_port_is_named() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let taken = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = taken.local_addr().unwrap().port();

        let why = format!("{:#}", listen(&runtime, port).unwrap_err());

        assert!(why.starts_with(&format!("port {port} can't be used, another program may have it: ")), "{why}");
    }

    #[test]
    fn only_a_start_with_the_computer_is_hidden() {
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();

        assert!(starts_hidden(args(&["hashheater-gui", "--background"]), false));
        assert!(!starts_hidden(args(&["hashheater-gui"]), false));
        assert!(!starts_hidden(args(&["hashheater-gui", "--background"]), true), "just updated: show it");
    }

    /// Every link out of the dashboard goes through the opener plugin, which
    /// does nothing without this permission. Asked with addresses it must
    /// refuse, so that the test opens no browser: "not on the list" means the
    /// command itself is allowed.
    #[test]
    fn links_may_open_in_the_browser_but_only_https() {
        let app = tauri::test::mock_builder().plugin(tauri_plugin_opener::init()).build(context()).unwrap();
        let page: tauri::Url = "http://localhost:7878".parse().unwrap();
        let window = WebviewWindowBuilder::new(&app, "main", WebviewUrl::External(page.clone())).build().unwrap();
        let refusal = |url: &str| {
            let request = tauri::webview::InvokeRequest {
                cmd: "plugin:opener|open_url".into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: page.clone(),
                body: serde_json::json!({ "url": url }).into(),
                headers: Default::default(),
                invoke_key: tauri::test::INVOKE_KEY.into(),
            };
            tauri::test::get_ipc_response(&window, request).unwrap_err().to_string()
        };

        for url in ["http://example.org/", "file:///etc/hosts", "mailto:me@example.org"] {
            assert!(refusal(url).contains("Not allowed to open url"), "{url}: {}", refusal(url));
        }
    }
}
