pub mod chrome;
pub mod commands;
pub mod job;
pub mod matching;
pub mod model;
pub mod platform;
pub mod switcher;
mod tray;

use base64::prelude::*;
use commands::{Core, GroupView, Row};
use job::{Job, Turn};
use model::{Group, Item};
use platform::{Browser, Platform};
use serde::Serialize;
use std::sync::Mutex;
use switcher::{Handle, Screen};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::UpdaterExt;

#[cfg(target_os = "macos")]
use platform::mac::{app_icon, bundle_name, pick, Chrome, Mac as Native};
#[cfg(target_os = "windows")]
use platform::windows::{app_icon, choose as pick, picked_app, Win as Native};

/// The extension connection, or why it could not be started.
#[cfg(target_os = "windows")]
struct Chrome(Result<chrome::ChromeBridge, String>);

#[cfg(target_os = "windows")]
impl Default for Chrome {
    fn default() -> Self {
        Chrome(chrome::register_host().map_err(|e| format!("could not register with the browser: {e}"))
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
    /// Only a job holds this for long, so begin a job or check for one before locking it.
    core: Mutex<Core>,
    turn: Turn,
    /// Shown while a job runs.
    last: Mutex<Listing>,
    platform: Native,
    chrome: Chrome,
}

#[derive(Serialize, Clone, Default)]
struct Listing {
    groups: Vec<GroupView>,
    error: Option<String>,
    setup: Vec<Step>,
    /// What is being opened or closed now.
    working: Option<String>,
}

/// Something the user must still allow or install.
#[derive(Serialize, Clone)]
struct Step {
    title: &'static str,
    detail: String,
    /// The page `open_settings` can open for this step.
    settings: Option<&'static str>,
}

#[cfg(target_os = "macos")]
fn setup_steps(browser_error: Option<String>) -> Vec<Step> {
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
    if let Some(e) = browser_error {
        steps.push(Step { title: "Allow Anchor to Use Your Browser",
            detail: format!("Your tabs cannot be saved yet: {e}."), settings: Some("automation") });
    }
    steps
}

#[cfg(target_os = "windows")]
fn setup_steps(browser_error: Option<String>) -> Vec<Step> {
    let Some(e) = browser_error else { return vec![] };
    // The installer puts the extension next to the app. A copy run from source uses the one in the repository.
    let folder = std::env::current_exe().ok()
        .and_then(|exe| Some(exe.parent()?.join("extension")))
        .filter(|folder| folder.is_dir())
        .unwrap_or_else(|| concat!(env!("CARGO_MANIFEST_DIR"), r"\..\..\extension").into());
    vec![Step {
        title: "Connect Your Browser",
        detail: format!("Anchor can save tabs from Google Chrome. In it, open chrome://extensions, turn on Developer mode, choose Load unpacked and pick {}. \
            It connects within 30 seconds ({e}).", folder.display()),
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
fn change<T>(handle: &AppHandle, work: impl FnOnce(&mut Core, &App, &Job) -> Result<T, String>) -> Result<T, String> {
    let app = handle.state::<App>();
    let teller = handle.clone();
    let running = app.turn.begin(Job::new(move |step| { let _ = teller.emit("working", step); }))?;
    let result = work(&mut app.core.lock().unwrap(), &app, &running.job);
    drop(running);
    // Reading the screen can take seconds, and the answer is known already.
    let handle = handle.clone();
    std::thread::spawn(move || tray::refresh(&handle));
    result
}

/// The groups as they are now, or as they were if a job is changing them.
fn look(app: &App) -> Listing {
    let read = || {
        let screen = Screen::read(&app.platform, &app.chrome);
        let browser_error = match &screen {
            Ok(screen) => screen.browser_error().cloned(),
            Err(_) => app.chrome.windows().err(),
        };
        (screen, setup_steps(browser_error))
    };
    let fresh = app.turn.look(&app.core, read, |core, (screen, setup)| {
        let listing = Listing { groups: core.view(screen), error: core.store.as_ref().err().cloned(), setup: setup.clone(), working: None };
        *app.last.lock().unwrap() = listing.clone();
        listing
    });
    fresh.unwrap_or_else(|step| Listing { working: Some(step), ..app.last.lock().unwrap().clone() })
}

#[tauri::command]
async fn list_groups(handle: AppHandle) -> Result<Listing, String> { blocking(handle, |_, app| look(app)).await }

/// Stops the running job after the window it is at.
#[tauri::command]
async fn cancel(handle: AppHandle) -> Result<(), String> { blocking(handle, |_, app| app.turn.cancel()).await }

/// The names Anchor itself can have in a list of apps.
fn own_names(handle: &AppHandle) -> Vec<String> {
    let exe = std::env::current_exe().ok().and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()));
    exe.into_iter().chain([handle.package_info().name.clone(), "Anchor".into()]).collect()
}

#[derive(Serialize)]
struct Snapshot {
    rows: Vec<Row>,
    /// Why the browser's tabs are missing from the rows.
    chrome_error: Option<String>,
}

#[tauri::command]
async fn snapshot(handle: AppHandle) -> Result<Snapshot, String> {
    blocking(handle, |handle, app| {
        let windows = app.platform.windows()?.windows;
        let (tabs, chrome_error) = match app.chrome.windows() {
            Ok(tabs) => (tabs, None),
            Err(e) => (vec![], Some(e)),
        };
        let _running = app.turn.begin(Job::default())?;
        Ok(Snapshot { rows: app.core.lock().unwrap().snapshot(&windows, &tabs, &own_names(handle)), chrome_error })
    }).await?
}

/// Gives the id of the saved group.
#[tauri::command]
async fn save_group(handle: AppHandle, group: Group, windows: Vec<Option<Handle>>) -> Result<String, String> {
    blocking(handle, |handle, _| change(handle, |core, _, _| core.save(group, windows))).await?
}

#[tauri::command]
async fn delete_group(handle: AppHandle, id: String) -> Result<(), String> {
    blocking(handle, move |handle, _| change(handle, |core, _, _| core.delete(&id))).await?
}

/// `item` opens only that one of the group's items.
#[tauri::command]
async fn open_group(handle: AppHandle, id: String, item: Option<Item>) -> Result<(), String> {
    blocking(handle, move |handle, _| change(handle, |core, app, job| core.open(&id, item.as_ref(), &app.platform, &app.chrome, job))).await?
}

#[tauri::command]
async fn close_group(handle: AppHandle, id: String, item: Option<Item>, decision: String) -> Result<(), String> {
    blocking(handle, move |handle, _| {
        change(handle, |core, app, job| core.close(&id, item.as_ref(), &decision, &app.platform, &app.chrome, job))
    }).await?
}

enum Pick { File, Folder, App }

#[tauri::command]
async fn pick_folder(handle: AppHandle) -> Result<Option<String>, String> {
    blocking(handle, |handle, _| pick(handle, Pick::Folder)).await?
}

/// The item for a document the user picked. None if cancelled.
#[tauri::command]
async fn pick_document(handle: AppHandle) -> Result<Option<Item>, String> {
    blocking(handle, |handle, _| {
        let Some(path) = pick(handle, Pick::File)? else { return Ok(None) };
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
    blocking(handle, |handle, _| {
        let Some(path) = pick(handle, Pick::App)? else { return Ok(None) };
        #[cfg(target_os = "macos")]
        let name = bundle_name(&path).ok_or("this app could not be read")?;
        #[cfg(target_os = "windows")]
        let name = picked_app(&path)?;
        // Closing the group would quit Anchor in the middle of it.
        if own_names(handle).contains(&name) { return Err("Anchor cannot be part of a group".into()); }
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

/// The version of a newer release. None if this is the newest.
#[tauri::command]
async fn check_update(handle: AppHandle) -> Result<Option<String>, String> {
    let update = handle.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())?;
    Ok(update.map(|update| update.version))
}

/// On Windows, installs the newest release and restarts Anchor. On a Mac, opens the download page:
/// without a paid Apple signature, macOS may ask for its permissions again after an update.
#[tauri::command]
async fn install_update(handle: AppHandle) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let _ = handle;
        tauri_plugin_opener::open_url("https://github.com/kyleooi443/Anchor/releases/latest", None::<&str>)
            .map_err(|e| e.to_string())
    }
    #[cfg(target_os = "windows")]
    {
        let update = handle.updater().map_err(|e| e.to_string())?.check().await.map_err(|e| e.to_string())?;
        let Some(update) = update else { return Ok(()) };
        // Ends this program once the installer has started.
        update.download_and_install(|_, _| {}, || {}).await
            .map_err(|e| format!("The update could not be installed: {e}"))
    }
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
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![list_groups, cancel, snapshot, save_group, delete_group, open_group, close_group, pick_folder, pick_document, pick_app, open_settings, item_icon, check_update, install_update])
        .setup(|app| {
            let dir = chrome::data_dir();
            app.manage(App {
                core: Mutex::new(Core::new(dir.join("groups.json"))),
                turn: Turn::default(),
                last: Mutex::default(),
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
