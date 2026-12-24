pub mod chrome;
pub mod commands;
pub mod matching;
pub mod model;
pub mod platform;
pub mod switcher;
mod tray;

use base64::prelude::*;
use commands::{Core, GroupView, Row};
use model::{Group, Item};
use platform::{Browser, Platform};
use serde::Serialize;
use std::sync::Mutex;
use switcher::Handle;
use tauri::{AppHandle, Emitter, Manager};

#[cfg(target_os = "macos")]
use platform::mac::{app_icon, bundle_name, Chrome, Mac as Native};
#[cfg(target_os = "windows")]
use platform::windows::{app_icon, picked_app, Win as Native};

/// The extension connection, or why it could not be started.
#[cfg(target_os = "windows")]
struct Chrome(Result<chrome::ChromeBridge, String>);

#[cfg(target_os = "windows")]
impl Default for Chrome {
    fn default() -> Self {
        Chrome(chrome::register_host().map_err(|e| format!("could not register with Chrome: {e}"))
            .and_then(|_| chrome::ChromeBridge::listen(&chrome::default_endpoint())))
    }
}

#[cfg(target_os = "windows")]
impl Chrome {
    fn bridge(&self) -> Result<&chrome::ChromeBridge, String> { self.0.as_ref().map_err(Clone::clone) }
}

#[cfg(target_os = "windows")]
impl Browser for Chrome {
    fn windows(&self) -> Result<Vec<platform::ChromeWindow>, String> { self.bridge()?.windows() }
    fn open(&self, tabs: &[String], frame: Option<model::Rect>) -> Result<i64, String> { self.bridge()?.open(tabs, frame) }
    fn close(&self, id: i64) -> Result<(), String> { self.bridge()?.close(id) }
}

struct App {
    core: Mutex<Core>,
    platform: Native,
    chrome: Chrome,
}

#[derive(Serialize)]
struct Listing {
    groups: Vec<GroupView>,
    error: Option<String>,
    setup: Vec<Step>,
}

/// Something the user must still allow or install.
#[derive(Serialize)]
struct Step {
    title: &'static str,
    detail: String,
    /// The page `open_settings` can open for this step.
    settings: Option<&'static str>,
}

#[cfg(target_os = "macos")]
fn setup_steps(app: &App) -> Vec<Step> {
    let mut steps = Vec::new();
    if !platform::mac::has_permission(false) {
        // Run outside its bundle, macOS asks on behalf of the program that started it.
        let bundled = std::env::current_exe().is_ok_and(|p| p.to_string_lossy().contains(".app/Contents/"));
        let name = if bundled { "Anchor" } else { "the app you started Anchor from, such as Terminal," };
        steps.push(Step {
            title: "Allow Anchor to Arrange Windows",
            detail: format!("Turn on {name} in Device Control and Data Access. \
                If this message stays, quit and reopen Anchor."),
            settings: Some("windows"),
        });
    }
    if let Err(e) = app.chrome.windows() {
        steps.push(Step { title: "Allow Anchor to Use Google Chrome",
            detail: format!("Your tabs cannot be saved yet: {e}."), settings: Some("automation") });
    }
    steps
}

#[cfg(target_os = "windows")]
fn setup_steps(app: &App) -> Vec<Step> {
    let Err(e) = app.chrome.windows() else { return vec![] };
    vec![Step {
        title: "Connect Google Chrome",
        detail: format!("Open chrome://extensions, turn on Developer mode, choose Load unpacked and pick {}. \
            It connects within 30 seconds ({e}).",
            // The path is only true on the computer that built the app.
            if cfg!(debug_assertions) { concat!(env!("CARGO_MANIFEST_DIR"), "/../../extension") } else { "the extension folder" }),
        settings: None,
    }]
}

#[tauri::command]
async fn open_settings(page: String) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let anchor = if page == "automation" { "Privacy_Automation" } else {
            platform::mac::has_permission(true);
            "Privacy_Accessibility"
        };
        std::process::Command::new("open")
            .arg(format!("x-apple.systempreferences:com.apple.preference.security?{anchor}"))
            .status().map_err(|e| e.to_string())?;
    }
    let _ = page;
    Ok(())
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
async fn delete_group(handle: AppHandle, id: String) -> Result<(), String> {
    blocking(handle, move |handle, _| change(handle, |core, _| core.delete(&id))).await?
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

enum Pick { File, Folder, App }

/// The system's own folder, file or app picker. None if cancelled.
fn pick(what: Pick) -> Result<Option<String>, String> {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("osascript");
        let what = match what { Pick::File => "file", Pick::Folder => "folder", 
            // `choose application` lists only the apps that support scripting.
            Pick::App => "file of type \"com.apple.application-bundle\" default location (path to applications folder)" };
        command.args(["-e", &format!("POSIX path of (choose {what})")]);
        command
    };
    #[cfg(target_os = "windows")]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let (dialog, property, options) = match what {
            Pick::File => ("OpenFileDialog", "FileName", ""),
            Pick::Folder => ("FolderBrowserDialog", "SelectedPath", ""),
            Pick::App => ("OpenFileDialog", "FileName", "$d.Filter = 'Apps|*.exe'; $d.InitialDirectory = $env:ProgramFiles;"),
        };
        let script = format!("Add-Type -AssemblyName System.Windows.Forms; \
            [Console]::OutputEncoding = [Text.Encoding]::UTF8; $d = New-Object System.Windows.Forms.{dialog}; {options} \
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
async fn pick_folder(handle: AppHandle) -> Result<Option<String>, String> {
    blocking(handle, |_, _| pick(Pick::Folder)).await?
}

/// The item for a document the user picked. None if cancelled.
#[tauri::command]
async fn pick_document(handle: AppHandle) -> Result<Option<Item>, String> {
    blocking(handle, |_, _| {
        let Some(path) = pick(Pick::File)? else { return Ok(None) };
        #[cfg(target_os = "macos")]
        let item = platform::mac::document(&path)?;
        // No app: Windows opens it with the default one.
        #[cfg(target_os = "windows")]
        let item = Item::Document { app: String::new(), path: path.into() };
        Ok(Some(item))
    }).await?
}

/// The item for an installed app the user picked. None if cancelled.
#[tauri::command]
async fn pick_app(handle: AppHandle) -> Result<Option<Item>, String> {
    blocking(handle, |_, _| {
        let Some(path) = pick(Pick::App)? else { return Ok(None) };
        #[cfg(target_os = "macos")]
        let name = bundle_name(&path).ok_or("this app could not be read")?;
        #[cfg(target_os = "windows")]
        let name = picked_app(&path)?;
        Ok(Some(commands::item_for_app(name)))
    }).await?
}

/// The icon of the app that shows this item, as an address for an image. None if it cannot be found.
#[tauri::command]
async fn item_icon(handle: AppHandle, item: Item) -> Result<Option<String>, String> {
    blocking(handle, move |_, _| {
        app_icon(matching::app_of(&item)).map(|png| format!("data:image/png;base64,{}", BASE64_STANDARD.encode(png)))
    }).await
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
        .invoke_handler(tauri::generate_handler![list_groups, snapshot, save_group, delete_group, open_group, close_group, pick_folder, pick_document, pick_app, open_settings, item_icon])
        .setup(|app| {
            let dir = chrome::data_dir();
            app.manage(App {
                core: Mutex::new(Core::new(dir.join("groups.json"))),
                platform: Native::default(),
                chrome: Chrome::default(),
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
