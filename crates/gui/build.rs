fn main() {
    // Declare the app's own commands so capabilities can allow them for the
    // dashboard window (it loads from our local server, a "remote" URL to Tauri).
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(&[
        "start_core",
        "check_update",
        "install_update",
        "open_in_browser",
        "open_data_folder",
        "autostart",
        "set_autostart",
    ])))
    .expect("tauri build script failed");
}
