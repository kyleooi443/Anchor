use super::{Platform, Window, WindowId};
use crate::matching::{find_window, Match};
use crate::model::{Item, Rect};
use accessibility_sys::*;
use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_graphics::geometry::{CGPoint, CGSize};
use core_graphics::window::{copy_window_info, kCGNullWindowID, kCGWindowListExcludeDesktopElements, kCGWindowListOptionAll};
use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub fn has_permission() -> bool {
    unsafe { AXIsProcessTrusted() }
}

/// The program and arguments that open an item.
fn command(item: &Item) -> Result<(String, Vec<String>), String> {
    let text = |p: &std::path::Path| p.to_string_lossy().into_owned();
    Ok(match item {
        Item::VsCode { folder } => (vscode_cli(), vec!["-n".into(), text(folder)]),
        Item::App { app } => ("open".into(), vec!["-a".into(), app.clone()]),
        _ => return Err("this kind of item is not supported yet".into()),
    })
}

fn vscode_cli() -> String {
    let cli = "Applications/Visual Studio Code.app/Contents/Resources/app/bin/code";
    let home = std::env::var("HOME").unwrap_or_default();
    let mine = format!("{home}/{cli}");
    if std::path::Path::new(&mine).exists() { mine } else { format!("/{cli}") }
}

fn attribute(element: &CFType, name: &str) -> Option<CFType> {
    let name = CFString::new(name);
    let mut value = std::ptr::null();
    let status = unsafe {
        AXUIElementCopyAttributeValue(element.as_CFTypeRef() as AXUIElementRef, name.as_concrete_TypeRef(), &mut value)
    };
    (status == kAXErrorSuccess && !value.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(value) })
}

fn text(element: &CFType, name: &str) -> Option<String> {
    Some(attribute(element, name)?.downcast::<CFString>()?.to_string()).filter(|s| !s.is_empty())
}

fn children(element: &CFType, name: &str) -> Vec<CFType> {
    let Some(value) = attribute(element, name) else { return Vec::new() };
    let Some(array) = value.downcast::<CFArray>() else { return Vec::new() };
    array.iter().map(|item| unsafe { CFType::wrap_under_get_rule(*item) }).collect()
}

fn point_or_size<T: Default>(element: &CFType, name: &str, kind: AXValueType) -> T {
    let mut out = T::default();
    if let Some(value) = attribute(element, name) {
        unsafe { AXValueGetValue(value.as_CFTypeRef() as AXValueRef, kind, &mut out as *mut T as *mut _) };
    }
    out
}

#[derive(Default)]
struct Point(f64, f64);

// Native tab bars show up as a tab group of radio buttons.
fn tab_count(window: &CFType) -> u32 {
    children(window, "AXChildren").iter()
        .find(|c| text(c, "AXRole").as_deref() == Some("AXTabGroup"))
        .map(|group| children(group, "AXChildren").iter()
            .filter(|c| text(c, "AXRole").as_deref() == Some("AXRadioButton")).count() as u32)
        .unwrap_or(1)
        .max(1)
}

fn regular_apps() -> Vec<(String, i32, objc2::rc::Retained<NSRunningApplication>)> {
    NSWorkspace::sharedWorkspace().runningApplications().iter()
        .filter(|a| a.activationPolicy() == NSApplicationActivationPolicy::Regular)
        .filter_map(|a| Some((a.localizedName()?.to_string(), a.processIdentifier(), a.clone())))
        .collect()
}

fn app_windows(pid: i32) -> Vec<CFType> {
    let app = unsafe {
        let element = AXUIElementCreateApplication(pid);
        AXUIElementSetMessagingTimeout(element, 2.0);
        CFType::wrap_under_create_rule(element as _)
    };
    children(&app, "AXWindows").into_iter()
        .filter(|w| text(w, "AXSubrole").as_deref() == Some("AXStandardWindow"))
        .collect()
}

/// True if the window server knows a real window of this process, on any desktop.
fn has_hidden_windows(pid: i32) -> bool {
    let options = kCGWindowListOptionAll | kCGWindowListExcludeDesktopElements;
    let Some(list) = copy_window_info(options, kCGNullWindowID) else { return true };
    list.iter().any(|item| {
        let info: CFDictionary<CFString, CFType> = unsafe { TCFType::wrap_under_get_rule(*item as _) };
        let number = |key: &str| info.find(CFString::new(key)).and_then(|v| v.downcast::<CFNumber>()?.to_i64());
        let Some(bounds) = info.find(CFString::new("kCGWindowBounds")) else { return false };
        let bounds: CFDictionary<CFString, CFType> = unsafe { TCFType::wrap_under_get_rule(bounds.as_CFTypeRef() as _) };
        let side = |key: &str| bounds.find(CFString::new(key)).and_then(|v| v.downcast::<CFNumber>()?.to_f64()).unwrap_or(0.0);
        number("kCGWindowOwnerPID") == Some(pid as i64) && number("kCGWindowLayer") == Some(0)
            && side("Width") >= 200.0 && side("Height") >= 200.0
    })
}

struct Element(CFType);
// Accessibility elements are only ids for another process's windows; the Mutex serialises use.
unsafe impl Send for Element {}

/// A WindowId is an index into the elements seen so far.
#[derive(Default)]
pub struct Mac { seen: Mutex<Vec<(i32, Element)>> }

impl Mac {
    fn id(&self, pid: i32, element: &CFType) -> WindowId {
        let mut seen = self.seen.lock().unwrap();
        let index = seen.iter().position(|(_, e)| e.0 == *element).unwrap_or_else(|| {
            seen.push((pid, Element(element.clone())));
            seen.len() - 1
        });
        WindowId(index as u64)
    }

    fn element(&self, id: WindowId) -> Result<(i32, CFType), String> {
        self.seen.lock().unwrap().get(id.0 as usize)
            .map(|(pid, e)| (*pid, e.0.clone()))
            .ok_or_else(|| "window is gone".into())
    }
}

impl Platform for Mac {
    fn windows(&self) -> Result<Vec<Window>, String> {
        if !has_permission() {
            return Err("allow this app under Privacy & Security > Device Control and Data Access".into());
        }
        let mut out = Vec::new();
        for (app, pid, _) in regular_apps() {
            for window in app_windows(pid) {
                let at: Point = point_or_size(&window, "AXPosition", kAXValueTypeCGPoint);
                let size: Point = point_or_size(&window, "AXSize", kAXValueTypeCGSize);
                out.push(Window {
                    id: self.id(pid, &window),
                    app: app.clone(),
                    title: text(&window, "AXTitle").unwrap_or_default(),
                    document: text(&window, "AXDocument"),
                    frame: Rect { x: at.0 as i32, y: at.1 as i32, w: size.0 as i32, h: size.1 as i32 },
                    tabs: tab_count(&window),
                });
            }
        }
        Ok(out)
    }

    fn open(&self, item: &Item) -> Result<(), String> {
        let (program, args) = command(item)?;
        let status = std::process::Command::new(&program).args(&args).status()
            .map_err(|e| format!("{program}: {e}"))?;
        status.success().then_some(()).ok_or_else(|| format!("could not open with {program}"))
    }

    fn wait_for(&self, item: &Item, timeout: Duration) -> Result<WindowId, String> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            let windows = self.windows()?;
            match (find_window(item, &windows), item) {
                (Match::One(id), _) => return Ok(id),
                (Match::Ambiguous, Item::App { app }) => {
                    if let Some(w) = windows.iter().find(|w| &w.app == app) { return Ok(w.id); }
                }
                _ => {}
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        Err("its window did not appear".into())
    }

    fn place(&self, id: WindowId, frame: Rect) -> Result<(), String> {
        let (_, window) = self.element(id)?;
        let point = CGPoint::new(frame.x as f64, frame.y as f64);
        let size = CGSize::new(frame.w as f64, frame.h as f64);
        for (name, kind, value) in [
            ("AXPosition", kAXValueTypeCGPoint, &point as *const _ as *const std::ffi::c_void),
            ("AXSize", kAXValueTypeCGSize, &size as *const _ as *const std::ffi::c_void),
        ] {
            let status = unsafe {
                let value = CFType::wrap_under_create_rule(AXValueCreate(kind, value) as _);
                AXUIElementSetAttributeValue(window.as_CFTypeRef() as AXUIElementRef,
                    CFString::new(name).as_concrete_TypeRef(), value.as_CFTypeRef())
            };
            if status != kAXErrorSuccess { return Err("the app would not move its window".into()); }
        }
        Ok(())
    }

    fn close(&self, id: WindowId) -> Result<(), String> {
        let (pid, window) = self.element(id)?;
        let button = attribute(&window, "AXCloseButton").ok_or("window has no close button")?;
        unsafe {
            AXUIElementPerformAction(button.as_CFTypeRef() as AXUIElementRef,
                CFString::new("AXPress").as_concrete_TypeRef());
        }
        let start = Instant::now();
        while app_windows(pid).contains(&window) {
            if start.elapsed() > Duration::from_secs(10) {
                return Err("still open; it may be asking you to save".into());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }

    fn quit_if_no_windows(&self, app: &str) {
        if app == "Finder" { return; }
        for (name, pid, running) in regular_apps() {
            if name == app && app_windows(pid).is_empty() && !has_hidden_windows(pid) {
                running.terminate(); // a request: the app can still ask to save or refuse
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Item;

    #[test]
    fn vscode_opens_a_new_window_with_the_bundled_cli() {
        let (program, args) = command(&Item::VsCode { folder: "/u/app".into() }).unwrap();
        assert!(program.ends_with("Contents/Resources/app/bin/code"));
        assert_eq!(args, ["-n", "/u/app"]);
    }

    #[test]
    fn plain_app_opens_by_name() {
        let (program, args) = command(&Item::App { app: "Notes".into() }).unwrap();
        assert_eq!((program.as_str(), args), ("open", vec!["-a".to_string(), "Notes".to_string()]));
    }
}
