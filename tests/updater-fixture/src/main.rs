#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    if let Err(error) = wizard_gui::run_updater_fixture(tauri::generate_context!()) {
        eprintln!("native updater fixture failed: {error:#}");
        std::process::exit(1);
    }
}
