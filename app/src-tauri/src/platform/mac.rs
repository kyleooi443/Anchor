use super::{Browser, ChromeWindow, Platform, Window, WindowId, SETTLE};
use crate::matching::find_opened;
use crate::model::{Item, Rect};
use accessibility_sys::*;
use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_graphics::geometry::{CGPoint, CGSize};
use core_graphics::window::{copy_window_info, kCGNullWindowID, kCGWindowListExcludeDesktopElements, kCGWindowListOptionAll};
use objc2_foundation::NSString;
use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};
use std::collections::HashSet;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// `ask` makes macOS show its own request, which also adds this app to the list in System Settings.
pub fn has_permission(ask: bool) -> bool {
    let options = CFDictionary::from_CFType_pairs(&[(
        unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) },
        CFBoolean::from(ask),
    )]);
    unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) }
}

/// The program and arguments that open an item.
fn command(item: &Item) -> Result<(String, Vec<String>), String> {
    let text = |p: &std::path::Path| p.to_string_lossy().into_owned();
    Ok(match item {
        Item::VsCode { folder } => (vscode_cli(), vec!["-n".into(), text(folder)]),
        Item::App { app } => ("open".into(), vec!["-a".into(), app.clone()]),
        Item::Document { app, path } => ("open".into(), vec!["-a".into(), app.clone(), text(path)]),
        Item::Terminal { folder } => ("open".into(), vec!["-a".into(), "Terminal".into(), text(folder)]),
        Item::FileManager { folder } => ("open".into(), vec![text(folder)]),
        Item::Chrome { .. } => return Err("Chrome tabs are opened by Chrome".into()),
    })
}

// Finder windows may not report AXDocument, so ask Finder. A constant script: no user text goes in it.
const FINDER_WINDOWS: &str = r#"with timeout of 5 seconds
tell application "Finder"
set out to ""
repeat with w in Finder windows
try
set b to bounds of w
set out to out & (name of w) & (character id 31) & (item 1 of b) & (character id 31) & (item 2 of b) & (character id 31) & (URL of (target of w)) & (character id 30)
end try
end repeat
return out
end tell
end timeout"#;

/// Empty if Automation is refused or times out: the window then has no folder and is never matched.
fn finder_windows() -> String {
    std::process::Command::new("/usr/bin/osascript").args(["-e", FINDER_WINDOWS]).output()
        .ok().filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// The folder URL of the window with this title, told apart by position. None if unsure.
fn finder_folder(listing: &str, title: &str, x: i32, y: i32) -> Option<String> {
    let named: Vec<(bool, &str)> = listing.split('\u{1e}')
        .filter_map(|record| {
            let mut field = record.trim_start_matches('\n').split('\u{1f}');
            let (name, left, top, url) = (field.next()?, field.next()?, field.next()?, field.next()?);
            (name == title).then(|| (left.parse() == Ok(x) && top.parse() == Ok(y), url))
        })
        .collect();
    let there = named.iter().any(|(there, _)| *there);
    let mut urls = named.iter().filter(|(at, _)| *at == there).map(|(_, url)| *url);
    let first = urls.next()?;
    urls.all(|url| url == first).then(|| first.to_string())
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

/// None if the app does not answer, which is not the same as having no windows.
fn app_windows(pid: i32) -> Option<Vec<CFType>> {
    let mut value = std::ptr::null();
    let status = unsafe {
        let element = AXUIElementCreateApplication(pid);
        let app = CFType::wrap_under_create_rule(element as _);
        AXUIElementSetMessagingTimeout(element, 2.0);
        AXUIElementCopyAttributeValue(app.as_CFTypeRef() as AXUIElementRef,
            CFString::new("AXWindows").as_concrete_TypeRef(), &mut value)
    };
    if status == kAXErrorCannotComplete { return None; }
    if status != kAXErrorSuccess || value.is_null() { return Some(Vec::new()); }
    let value = unsafe { CFType::wrap_under_create_rule(value) };
    let list = value.downcast::<CFArray>()?;
    Some(list.iter().map(|item| unsafe { CFType::wrap_under_get_rule(*item) })
        .filter(|w| text(w, "AXSubrole").as_deref() == Some("AXStandardWindow"))
        .collect())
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
pub struct Mac {
    seen: Mutex<Vec<(i32, Element)>>,
    stuck: Mutex<Vec<String>>,
    finder: Mutex<(FinderKey, String)>,
}

/// Title and position of each Finder window. Finder is asked for its folders only when this changes,
/// because the list of windows is read every few seconds.
type FinderKey = Vec<(String, i32, i32)>;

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

    fn add_folders(&self, windows: &mut [Window]) {
        let key: FinderKey = windows.iter().map(|w| (w.title.clone(), w.frame.x, w.frame.y)).collect();
        let mut finder = self.finder.lock().unwrap();
        if finder.0 != key {
            *finder = (key, finder_windows());
        }
        for w in windows.iter_mut().filter(|w| w.document.is_none()) {
            w.document = finder_folder(&finder.1, &w.title, w.frame.x, w.frame.y);
        }
    }
}

impl Platform for Mac {
    fn windows(&self) -> Result<Vec<Window>, String> {
        if !has_permission(false) {
            return Err("allow this app under Privacy & Security > Device Control and Data Access".into());
        }
        let mut out = Vec::new();
        let mut stuck = Vec::new();
        for (app, pid, _) in regular_apps() {
            let Some(windows) = app_windows(pid) else {
                stuck.push(app);
                continue;
            };
            let first = out.len();
            for window in windows {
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
            if app == "Finder" && out[first..].iter().any(|w: &Window| w.document.is_none()) {
                self.add_folders(&mut out[first..]);
            }
        }
        *self.stuck.lock().unwrap() = stuck;
        Ok(out)
    }

    fn unresponsive(&self) -> Vec<String> { self.stuck.lock().unwrap().clone() }

    fn open(&self, item: &Item) -> Result<(), String> {
        let (program, args) = command(item)?;
        let status = std::process::Command::new(&program).args(&args).status()
            .map_err(|e| format!("{program}: {e}"))?;
        status.success().then_some(()).ok_or_else(|| format!("could not open with {program}"))
    }

    fn wait_for(&self, item: &Item, before: &HashSet<WindowId>, timeout: Duration) -> Result<WindowId, String> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if let Some(id) = find_opened(item, &self.windows()?, before, start.elapsed() > SETTLE) {
                return Ok(id);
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
        // No answer is not proof that it closed.
        while app_windows(pid).is_none_or(|open| open.contains(&window)) {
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
            if name == app && app_windows(pid).is_some_and(|w| w.is_empty()) && !has_hidden_windows(pid) {
                running.terminate(); // a request: the app can still ask to save or refuse
            }
        }
    }
}

/// Chrome through its own AppleScript support, so nobody has to install an extension.
/// shortcut: one Chrome profile set, and web apps count as windows; needs an extension to tell them apart.
#[derive(Default)]
pub struct Chrome;

const CHROME: &str = "com.google.Chrome";

// Constant scripts: addresses come from web pages, so they are only ever passed as arguments.
const CHROME_LIST: &str = r#"on run
if application id "com.google.Chrome" is not running then return ""
set sep to character id 31
set AppleScript's text item delimiters to sep
with timeout of 5 seconds
tell application id "com.google.Chrome"
set out to ""
repeat with w in windows
set b to bounds of w
set out to out & (id of w) & sep & (mode of w) & sep & (item 1 of b) & sep & (item 2 of b) & sep & (item 3 of b) & sep & (item 4 of b) & sep & ((URL of tabs of w) as text) & (character id 30)
end repeat
return out
end tell
end timeout
end run"#;

const CHROME_OPEN: &str = r#"on run argv
with timeout of 15 seconds
tell application id "com.google.Chrome"
set w to make new window
set URL of active tab of w to item 5 of argv
repeat with i from 6 to count of argv
tell w to make new tab with properties {URL:item i of argv}
end repeat
set active tab index of w to 1
if item 1 of argv is not "" then
try
set bounds of w to {(item 1 of argv) as integer, (item 2 of argv) as integer, (item 3 of argv) as integer, (item 4 of argv) as integer}
end try
end if
return (id of w) as text
end tell
end timeout
end run"#;

const CHROME_CLOSE: &str = r#"on run argv
with timeout of 5 seconds
tell application id "com.google.Chrome"
repeat with w in windows
if ((id of w) as text) is (item 1 of argv) then
close w
return
end if
end repeat
end tell
end timeout
end run"#;

fn chrome_script(script: &str, args: &[String]) -> Result<String, String> {
    let out = std::process::Command::new("/usr/bin/osascript").args(["-e", script, "--"]).args(args).output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim_end_matches('\n').to_string());
    }
    Err(chrome_error(&String::from_utf8_lossy(&out.stderr)))
}

fn chrome_error(message: &str) -> String {
    if message.contains("-1743") {
        "allow Anchor to control Google Chrome in Privacy & Security > Automation".into()
    } else if message.contains("-1712") {
        "Chrome did not answer in time".into()
    } else {
        message.trim().to_string()
    }
}

fn chrome_windows(listing: &str) -> Vec<ChromeWindow> {
    listing.split('\u{1e}').filter_map(|record| {
        let mut field = record.split('\u{1f}');
        let id = field.next()?.trim().parse().ok()?;
        let incognito = field.next()? != "normal";
        let mut side = || field.next()?.parse::<i32>().ok();
        let (x, y, right, bottom) = (side()?, side()?, side()?, side()?);
        // A page can give itself a huge address.
        let tabs = field.map(|url| url.chars().take(32 * 1024).collect()).collect();
        Some(ChromeWindow { id, tabs, frame: Rect { x, y, w: right - x, h: bottom - y }, incognito })
    }).collect()
}

impl Browser for Chrome {
    fn windows(&self) -> Result<Vec<ChromeWindow>, String> {
        let installed = NSWorkspace::sharedWorkspace()
            .URLForApplicationWithBundleIdentifier(&NSString::from_str(CHROME)).is_some();
        if !installed { return Ok(vec![]); }
        Ok(chrome_windows(&chrome_script(CHROME_LIST, &[])?))
    }

    fn open(&self, tabs: &[String], frame: Option<Rect>) -> Result<i64, String> {
        let mut args = match frame {
            Some(f) => [f.x, f.y, f.x + f.w, f.y + f.h].map(|n| n.to_string()).to_vec(),
            None => vec![String::new(); 4],
        };
        args.extend(tabs.iter().cloned());
        chrome_script(CHROME_OPEN, &args)?.parse().map_err(|_| "Chrome did not return a window".into())
    }

    fn close(&self, id: i64) -> Result<(), String> {
        chrome_script(CHROME_CLOSE, &[id.to_string()])?;
        let start = Instant::now();
        while self.windows()?.iter().any(|w| w.id == id) {
            if start.elapsed() > Duration::from_secs(10) {
                return Err("still open; a page may be asking whether to leave".into());
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        Ok(())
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

    #[test]
    fn document_opens_in_its_app_with_the_path_as_one_argument() {
        let item = Item::Document { app: "Preview".into(), path: "/u/a b \"c\".pdf".into() };
        let (program, args) = command(&item).unwrap();
        assert_eq!(program, "open");
        assert_eq!(args, ["-a", "Preview", "/u/a b \"c\".pdf"]);
    }

    #[test]
    fn terminal_opens_the_folder_and_runs_nothing() {
        let (program, args) = command(&Item::Terminal { folder: "/u/code".into() }).unwrap();
        assert_eq!(program, "open");
        assert_eq!(args, ["-a", "Terminal", "/u/code"]);
    }

    #[test]
    fn file_manager_opens_the_folder() {
        let (program, args) = command(&Item::FileManager { folder: "/u/code".into() }).unwrap();
        assert_eq!(program, "open");
        assert_eq!(args, ["/u/code"]);
    }

    #[test]
    fn finder_folder_is_found_by_title_then_position_and_never_guessed() {
        let row = |x: i32, url: &str| format!("app\u{1f}{x}\u{1f}40\u{1f}{url}\u{1e}");
        let listing = row(10, "file:///a/app/") + &row(500, "file:///b/app/");
        assert_eq!(finder_folder(&listing, "app", 500, 40).as_deref(), Some("file:///b/app/"));
        assert_eq!(finder_folder(&listing, "app", 9, 9), None);
        assert_eq!(finder_folder(&listing, "other", 10, 40), None);
        assert_eq!(finder_folder(&row(10, "file:///a/app/"), "app", 9, 9).as_deref(), Some("file:///a/app/"));
    }

    #[test]
    fn chrome_listing_becomes_windows() {
        let row = |fields: &[&str]| fields.join("\u{1f}") + "\u{1e}";
        let listing = row(&["7", "normal", "-100", "30", "700", "630", "https://a.test/", "https://b.test/?x=1,2"])
            + &row(&["8", "incognito", "0", "0", "10", "10", "https://c.test/"]);
        let windows = chrome_windows(&listing);
        assert_eq!(windows.len(), 2);
        assert_eq!((windows[0].id, windows[0].incognito, windows[1].incognito), (7, false, true));
        assert_eq!(windows[0].tabs, ["https://a.test/", "https://b.test/?x=1,2"]);
        assert_eq!(windows[0].frame, Rect { x: -100, y: 30, w: 800, h: 600 });
        assert!(chrome_windows("").is_empty());
    }

    #[test]
    fn a_refused_chrome_says_where_to_allow_it() {
        assert!(chrome_error("execution error: Not authorized to send Apple events to Google Chrome. (-1743)").contains("Automation"));
    }

    #[test]
    fn script_arguments_are_data_even_when_they_look_like_options() {
        let echo = "on run argv\nreturn (item 1 of argv) & \"|\" & (item 2 of argv)\nend run";
        assert_eq!(chrome_script(echo, &["-100".into(), "\" & quit".into()]).unwrap(), "-100|\" & quit");
    }
}
