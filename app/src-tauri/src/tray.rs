//! The menu bar / tray menu. Nothing here runs window work on the UI thread.
use crate::{change, look, show, App};
use std::sync::Mutex;
use std::time::Duration;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager};

const ID: &str = "main";

/// One group as the menu shows it.
#[derive(PartialEq, Clone)]
struct Line { id: String, title: String, failed: bool }

#[derive(Default)]
struct Shown(Mutex<Vec<Line>>);

pub fn start(handle: &AppHandle) -> tauri::Result<()> {
    handle.manage(Shown::default());
    let mut tray = TrayIconBuilder::with_id(ID)
        .menu(&menu(handle, &[])?)
        .tooltip("Anchor")
        .on_menu_event(|handle, event| clicked(handle, event.id().as_ref()));
    if cfg!(target_os = "macos") {
        // A template image: macOS colours it to suit the menu bar.
        tray = tray.icon_templated(tauri::include_image!("icons/tray.png"));
    } else if let Some(icon) = handle.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(handle)?;
    // Windows can be opened or closed by hand, so the statuses are checked again now and then.
    let handle = handle.clone();
    std::thread::spawn(move || loop {
        let listing = look(&handle.state::<App>());
        // While a group is opening or closing this is an old view; that job refreshes the menu itself.
        if listing.working.is_none() { apply(&handle, lines(&listing.groups)); }
        std::thread::sleep(Duration::from_secs(15));
    });
    Ok(())
}

/// Reads the screen for the menu and the window.
pub fn refresh(handle: &AppHandle) {
    let listing = look(&handle.state::<App>());
    let lines = lines(&listing.groups);
    let _ = handle.emit("changed", listing);
    apply(handle, lines);
}

fn lines(groups: &[crate::commands::GroupView]) -> Vec<Line> {
    groups.iter().map(|g| Line {
        id: g.group.id.clone(),
        title: format!("{} — {}", g.group.name, g.status),
        failed: g.problem.is_some(),
    }).collect()
}

// Never called with the Core lock held: menu calls wait for the UI thread.
fn apply(handle: &AppHandle, lines: Vec<Line>) {
    {
        let shown = handle.state::<Shown>();
        let mut shown = shown.0.lock().unwrap();
        // Replacing an unchanged menu could close it while the user reads it.
        if *shown == lines { return; }
        *shown = lines.clone();
    }
    if let (Some(tray), Ok(menu)) = (handle.tray_by_id(ID), menu(handle, &lines)) {
        let _ = tray.set_menu(Some(menu));
    }
}

fn menu(handle: &AppHandle, lines: &[Line]) -> tauri::Result<Menu<tauri::Wry>> {
    let item = |id: String, text: &str| MenuItem::with_id(handle, id, text, true, None::<&str>);
    let menu = Menu::new(handle)?;
    for line in lines {
        let sub = Submenu::new(handle, &line.title, true)?;
        sub.append(&item(format!("open:{}", line.id), "Open")?)?;
        sub.append(&item(format!("close:{}", line.id), "Close")?)?;
        if line.failed {
            sub.append(&item(format!("retry:{}", line.id), "Retry")?)?;
            sub.append(&item(format!("failed:{}", line.id), "Show What Failed")?)?;
        }
        menu.append(&sub)?;
    }
    if !lines.is_empty() {
        menu.append(&PredefinedMenuItem::separator(handle)?)?;
    }
    menu.append(&item("save".into(), "Save Current Windows…")?)?;
    menu.append(&item("show".into(), "Edit Groups…")?)?;
    menu.append(&PredefinedMenuItem::separator(handle)?)?;
    menu.append(&item("quit".into(), "Quit Anchor")?)?;
    Ok(menu)
}

/// Shows the window with this group, whose page says what failed.
fn show_group(handle: &AppHandle, group: &str) {
    show(handle);
    let _ = handle.emit("select", group);
}

fn clicked(handle: &AppHandle, id: &str) {
    match id {
        "quit" => handle.exit(0),
        "show" => show(handle),
        "save" => {
            show(handle);
            let _ = handle.emit("save-screen", ());
        }
        _ => {
            let Some((action, group)) = id.split_once(':') else { return };
            if action == "failed" { return show_group(handle, group); }
            let (action, group, handle) = (action.to_string(), group.to_string(), handle.clone());
            tauri::async_runtime::spawn_blocking(move || {
                let mut needs_attention = false;
                let result = change(&handle, |core, app, job| {
                    // Retry repeats whatever failed.
                    let failed = core.problem(&group).filter(|_| action == "retry");
                    let item = failed.and_then(|p| p.item.clone());
                    let close = action == "close" || failed.is_some_and(|p| p.action == "close");
                    let result = if close {
                        core.close(&group, item.as_ref(), "ask", &app.platform, &app.chrome, job)
                    } else {
                        core.open(&group, item.as_ref(), &app.platform, &app.chrome, job)
                    };
                    needs_attention = core.problem(&group).is_some();
                    result
                });
                if needs_attention || result.is_err() {
                    show_group(&handle, &group);
                }
            });
        }
    }
}
