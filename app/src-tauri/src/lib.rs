pub mod chrome;
pub mod commands;
pub mod matching;
pub mod model;
pub mod platform;
pub mod switcher;
mod tray;

use chrome::ChromeBridge;
use commands::{Core, GroupView, Row};
use model::{Group, Rect};
use platform::{Browser, ChromeWindow, Platform};
use serde::Serialize;
use std::sync::Mutex;
use switcher::Handle;
use tauri::{AppHandle, Emitter, Manager};

#[cfg(target_os = "macos")]
type Native = platform::mac::Mac;
#[cfg(target_os = "windows")]
type Native = platform::windows::Win;

/// The extension connection, or why it could not be started.
struct Chrome(Result<ChromeBridge, String>);

impl Chrome {
    fn bridge(&self) -> Result<&ChromeBridge, String> { self.0.as_ref().map_err(Clone::clone) }
}

impl Browser for Chrome {
    fn windows(&self) -> Result<Vec<ChromeWindow>, String> { self.bridge()?.windows() }
    fn open(&self, tabs: &[String], frame: Option<Rect>) -> Result<i64, String> { self.bridge()?.open(tabs, frame) }
    fn close(&self, id: i64) -> Result<(), String> { self.bridge()?.close(id) }
}

struct App {
    core: Mutex<Core>,
    platform: Native,
    chrome: Chrome,
    register_error: Option<String>,
}

#[derive(Serialize)]
struct Listing {
    groups: Vec<GroupView>,
    error: Option<String>,
    setup: Vec<String>,
    /// The app a picked document opens with; empty means the system default.
    document_app: &'static str,
}

fn setup_steps(app: &App) -> Vec<String> {
    let mut steps = Vec::new();
    #[cfg(target_os = "macos")]
    if !platform::mac::has_permission() {
        steps.push(format!("Allow {} to control windows in System Settings > Privacy & Security > \
            Device Control and Data Access, then reopen this app. The page is called System & App Protection \
            Override from macOS 27.3, and Accessibility before macOS 27.",
            if cfg!(debug_assertions) { "Terminal (or whichever app started this one)" } else { "Workspace Groups" }));
    }
    if let Err(e) = app.chrome.windows() {
        steps.push(format!("Chrome is not connected ({e}). Open Chrome, go to chrome://extensions, \
            turn on Developer mode, choose Load unpacked and pick {}. It can take 30 seconds to connect.",
            // The path is only true on the computer that built the app.
            if cfg!(debug_assertions) { concat!(env!("CARGO_MANIFEST_DIR"), "/../../extension") } else { "the extension folder" }));
    }
    if let Some(e) = &app.register_error {
        steps.push(format!("Could not register with Chrome: {e}"));
    }
    steps
}

/// Runs slow window work off the UI thread.
async fn blocking<T: Send + 'static>(handle: AppHandle, work: impl FnOnce(&AppHandle, &App) -> T + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || work(&handle, &handle.state::<App>()))
        .await.map_err(|e| e.to_string())
}

/// Changes the groups or their windows, then updates the tray and the screen.
fn change(handle: &AppHandle, work: impl FnOnce(&mut Core, &App) -> Result<(), String>) -> Result<(), String> {
    let app = handle.state::<App>();
    let result = work(&mut app.core.lock().unwrap(), &app);
    tray::refresh(handle);
    let _ = handle.emit("changed", ());
    result
}

#[tauri::command]
async fn list_groups(handle: AppHandle) -> Result<Listing, String> {
    blocking(handle, |_, app| {
        let setup = setup_steps(app);
        let mut core = app.core.lock().unwrap();
        Listing {
            groups: core.view(&app.platform, &app.chrome),
            error: core.store.as_ref().err().cloned(),
            setup,
            document_app: if cfg!(target_os = "macos") { "Preview" } else { "" },
        }
    }).await
}

#[derive(Serialize)]
struct Snapshot {
    rows: Vec<Row>,
    /// Why Chrome's tabs are missing from the rows.
    chrome_error: Option<String>,
}

#[tauri::command]
async fn snapshot(handle: AppHandle) -> Result<Snapshot, String> {
    blocking(handle, |handle, app| {
        let windows = app.platform.windows()?;
        let mut own = vec![handle.package_info().name.clone()];
        own.extend(std::env::current_exe().ok()
            .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned())));
        let (tabs, chrome_error) = match app.chrome.windows() {
            Ok(tabs) => (tabs, None),
            Err(e) => (vec![], Some(e)),
        };
        Ok(Snapshot { rows: app.core.lock().unwrap().snapshot(&windows, &tabs, &own), chrome_error })
    }).await?
}

#[tauri::command]
async fn save_group(handle: AppHandle, group: Group, windows: Vec<Option<Handle>>) -> Result<(), String> {
    blocking(handle, |handle, _| change(handle, |core, _| core.save(group, windows))).await?
}

#[tauri::command]
async fn open_group(handle: AppHandle, id: String) -> Result<(), String> {
    blocking(handle, move |handle, _| change(handle, |core, app| core.open(&id, &app.platform, &app.chrome))).await?
}

#[tauri::command]
async fn close_group(handle: AppHandle, id: String, decision: String) -> Result<(), String> {
    blocking(handle, move |handle, _| {
        change(handle, |core, app| core.close(&id, &decision, &app.platform, &app.chrome))
    }).await?
}

/// The system's own folder or file picker. None if cancelled.
fn pick(file: bool) -> Result<Option<String>, String> {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("osascript");
        let what = if file { "file" } else { "folder" };
        command.args(["-e", &format!("POSIX path of (choose {what})")]);
        command
    };
    #[cfg(target_os = "windows")]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let (dialog, property) = if file { ("OpenFileDialog", "FileName") } else { ("FolderBrowserDialog", "SelectedPath") };
        let script = format!("Add-Type -AssemblyName System.Windows.Forms; \
            [Console]::OutputEncoding = [Text.Encoding]::UTF8; $d = New-Object System.Windows.Forms.{dialog}; \
            if ($d.ShowDialog() -eq 'OK') {{ $d.{property} }}");
        let mut command = std::process::Command::new("powershell");
        command.args(["-NoProfile", "-STA", "-Command", &script]).creation_flags(0x0800_0000); // no console window
        command
    };
    let out = command.output().map_err(|e| e.to_string())?;
    let path = String::from_utf8_lossy(&out.stdout).trim_end_matches(['\r', '\n']).to_string();
    // macOS adds a slash to folders.
    let path = if path.len() > 1 && path.ends_with('/') { path[..path.len() - 1].to_string() } else { path };
    Ok((out.status.success() && !path.is_empty()).then_some(path))
}

#[tauri::command]
async fn pick_path(handle: AppHandle, file: bool) -> Result<Option<String>, String> {
    blocking(handle, move |_, _| pick(file)).await?
}

fn show(handle: &AppHandle) {
    if let Some(window) = handle.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // Two copies would fight over Chrome and the groups file.
        .plugin(tauri_plugin_single_instance::init(|handle, _, _| show(handle)))
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![list_groups, snapshot, save_group, open_group, close_group, pick_path])
        .setup(|app| {
            let dir = chrome::data_dir();
            app.manage(App {
                core: Mutex::new(Core::new(dir.join("groups.json"))),
                platform: Native::default(),
                chrome: Chrome(ChromeBridge::listen(&chrome::default_endpoint())),
                register_error: chrome::register_host().err(),
            });
            tray::start(app.handle())?;
            Ok(())
        })
        // Closing the window leaves the app in the tray; Quit is in the tray menu.
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|_handle, _event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = _event {
                show(_handle);
            }
        });
}
