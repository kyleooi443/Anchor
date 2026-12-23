// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // Chrome starts us with its extension address to relay messages.
    if std::env::args().any(|a| a.starts_with("chrome-extension://")) {
        return app_lib::chrome::run_relay();
    }
    app_lib::run()
}
