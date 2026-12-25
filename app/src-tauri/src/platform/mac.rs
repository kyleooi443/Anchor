use crate::Pick;
use super::{Browser, ChromeWindow, Platform, Seen, Window, WindowId};
use crate::matching::apps_of;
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
use block2::RcBlock;
use objc2::{AnyThread, MainThreadMarker};
use objc2_foundation::{NSArray, NSBundle, NSDictionary, NSPoint, NSRect, NSSize, NSString, NSURL};
use objc2_app_kit::{NSApplicationActivationPolicy, NSBitmapImageFileType, NSBitmapImageRep, NSDeviceRGBColorSpace,
    NSGraphicsContext, NSModalResponseOK, NSOpenPanel, NSRunningApplication, NSWindow, NSWorkspace};
use std::sync::{mpsc, Mutex};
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
        Item::App { app } => ("open".into(), vec!["-a".into(), to_open(app)]),
        Item::Document { app, path } => ("open".into(), vec!["-a".into(), to_open(app), text(path)]),
        Item::Terminal { folder } => ("open".into(), vec!["-a".into(), "Terminal".into(), text(folder)]),
        Item::FileManager { folder } => ("open".into(), vec![text(folder)]),
        Item::Chrome { .. } => return Err("Chrome tabs are opened by Chrome".into()),
    })
}

// Finder windows may not report AXDocument, so ask Finder. A constant script: no user text goes in it.
const FINDER_WINDOWS: &str = r#"with timeout of 5 seconds
tell application "Finder"
set out to ""
repeat with i from 1 to (count of Finder windows)
try
set w to Finder window i
set b to bounds of w
set out to out & (name of w) & (character id 31) & (item 1 of b) & (character id 31) & (item 2 of b) & (character id 31) & (URL of (target of w)) & (character id 30)
end try
end repeat
return out
end tell
end timeout"#;

/// Empty if Automation is refused or times out: the window then has no folder and is never matched.
fn finder_windows() -> String {
    osascript(&["-e", FINDER_WINDOWS], ANSWER).unwrap_or_default()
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

/// The name an app has while it runs, read from its bundle.
pub fn bundle_name(path: &str) -> Option<String> {
    let bundle = NSBundle::bundleWithPath(&NSString::from_str(path))?;
    ["CFBundleDisplayName", "CFBundleName"].iter()
        .find_map(|key| {
            let name = bundle.objectForInfoDictionaryKey(&NSString::from_str(key))?.downcast::<NSString>().ok()?;
            Some(name.to_string()).filter(|n| !n.is_empty())
        })
        .or_else(|| Some(std::path::Path::new(path).file_stem()?.to_string_lossy().into_owned()))
}

/// The system's own folder, file or app picker. None if cancelled. Call it off the main thread.
/// It belongs to our window: a picker run by another program leaves the keyboard with the form behind it.
pub(crate) fn pick(handle: &tauri::AppHandle, what: Pick) -> Result<Option<String>, String> {
    use tauri::Manager;
    let window = handle.get_webview_window("main").ok_or("the window is gone")?;
    let (send, picked) = mpsc::channel();
    let folder = matches!(what, Pick::Folder);
    handle.run_on_main_thread(move || {
        let (Some(main), Ok(parent)) = (MainThreadMarker::new(), window.ns_window()) else { return };
        // Tauri keeps this window for as long as the app runs.
        let Some(parent) = (unsafe { parent.cast::<NSWindow>().as_ref() }) else { return };
        let panel = NSOpenPanel::openPanel(main);
        panel.setCanChooseDirectories(folder);
        panel.setCanChooseFiles(!folder);
        if matches!(what, Pick::App) {
            #[allow(deprecated)] // its successor needs one more dependency
            panel.setAllowedFileTypes(Some(&NSArray::from_retained_slice(&[NSString::from_str("com.apple.application-bundle")])));
            panel.setDirectoryURL(Some(&NSURL::fileURLWithPath(&NSString::from_str("/Applications"))));
        }
        let answer = panel.clone();
        panel.beginSheetModalForWindow_completionHandler(parent, &RcBlock::new(move |response| {
            let path = (response == NSModalResponseOK).then(|| answer.URL()?.path()).flatten();
            let _ = send.send(path.map(|path| path.to_string()));
        }));
    }).map_err(|e| e.to_string())?;
    let path: Option<String> = picked.recv().map_err(|_| "the picker could not be shown")?;
    // Go to Folder lets a file through.
    if folder && path.as_ref().is_some_and(|path| !std::path::Path::new(path).is_dir()) { return Err("choose a folder, not a file".into()); }
    Ok(path)
}

/// A picked document, with the app that opens its kind.
pub fn document(path: &str) -> Result<Item, String> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    let app = NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&url)
        .and_then(|app| bundle_name(&app.path()?.to_string()))
        .ok_or("no app on this Mac opens this kind of document")?;
    Ok(document_in(app, path))
}

fn document_in(app: String, path: &str) -> Item {
    if app == "Google Chrome" {
        // Opened as a document it would join a window the user already has, and closing the group would close that one.
        let url = NSURL::fileURLWithPath(&NSString::from_str(path)).absoluteString();
        return Item::Chrome { tabs: url.iter().map(|url| url.to_string()).collect() };
    }
    Item::Document { app, path: path.into() }
}

/// What `open -a` needs to find this app: its name, or its bundle if the file has another name.
fn to_open(app: &str) -> String {
    if by_name(app).is_some() { app.into() } else { installed(app).unwrap_or_else(|| app.into()) }
}

/// Finds an installed app as `open -a` does.
fn by_name(name: &str) -> Option<objc2::rc::Retained<NSString>> {
    if name.contains('/') { return None; } // it would be taken as a path
    #[allow(deprecated)] // the replacement wants a bundle id, and groups save names
    NSWorkspace::sharedWorkspace().fullPathForApplication(&NSString::from_str(name))
}

/// The bundle of an app that `by_name` misses because its file has another name, such as VoiceMemos.app.
fn installed(name: &str) -> Option<String> {
    let mine = format!("{}/Applications", std::env::var("HOME").unwrap_or_default());
    ["/Applications", "/Applications/Utilities", "/System/Applications", "/System/Applications/Utilities", &mine].iter()
        .filter_map(|folder| std::fs::read_dir(folder).ok()).flatten().flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "app"))
        .map(|path| path.to_string_lossy().into_owned())
        .find(|path| bundle_name(path).as_deref() == Some(name))
}

/// The bundle of a running app, or of an installed one.
fn app_path(app: &str) -> Option<objc2::rc::Retained<NSString>> {
    // VS Code calls itself Code only while it runs.
    let name = if app == "Code" { "Visual Studio Code" } else { app };
    regular_apps().into_iter().find(|(running, ..)| running == app)
        .and_then(|(_, _, running)| running.bundleURL()?.path())
        .or_else(|| by_name(name))
        .or_else(|| installed(name).map(|path| NSString::from_str(&path)))
}

/// The app's icon as a PNG.
pub fn app_icon(app: &str) -> Option<Vec<u8>> {
    const SIDE: isize = 64;
    objc2::rc::autoreleasepool(|_| {
        let icon = NSWorkspace::sharedWorkspace().iconForFile(&*app_path(app)?);
        let bitmap = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(), std::ptr::null_mut(), SIDE, SIDE, 8, 4, true, false, NSDeviceRGBColorSpace, 0, 0)
        }?;
        let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap)?;
        // The current context belongs to this thread, so this is safe off the main one.
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(&context));
        icon.drawInRect(NSRect::new(NSPoint::ZERO, NSSize::new(SIDE as f64, SIDE as f64)));
        NSGraphicsContext::restoreGraphicsState_class();
        let png = unsafe { bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) };
        Some(png?.to_vec())
    })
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
        // An empty answer is a refusal or a timeout, not a fact worth keeping.
        if finder.0 != key || finder.1.is_empty() {
            *finder = (key, finder_windows());
        }
        for w in windows.iter_mut().filter(|w| w.document.is_none()) {
            w.document = finder_folder(&finder.1, &w.title, w.frame.x, w.frame.y);
        }
    }

    /// Reads the windows of these apps, or of all of them.
    fn read(&self, apps: Option<Vec<&str>>) -> Result<Seen, String> {
        if !has_permission(false) {
            return Err("allow this app under Privacy & Security > Device Control and Data Access".into());
        }
        // For every question to every app: one that freezes halfway would take 6 s for each of them.
        unsafe {
            let all = CFType::wrap_under_create_rule(AXUIElementCreateSystemWide() as _);
            AXUIElementSetMessagingTimeout(all.as_CFTypeRef() as AXUIElementRef, 2.0);
        }
        let mut out = Vec::new();
        let mut stuck = Vec::new();
        let regular = regular_apps();
        // Finder always runs, so only its windows say anything.
        let running = regular.iter().map(|(app, ..)| app.clone()).filter(|app| app != "Finder").collect();
        for (app, pid, _) in regular {
            if apps.as_ref().is_some_and(|wanted| !wanted.contains(&app.as_str())) { continue; }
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
        Ok(Seen { windows: out, stuck, running, ..Seen::default() })
    }
}

impl Platform for Mac {
    fn windows(&self) -> Result<Seen, String> { self.read(None) }

    fn windows_for(&self, items: &[&Item]) -> Result<Seen, String> { self.read(apps_of(items)) }

    fn open(&self, item: &Item) -> Result<(), String> {
        let (program, args) = command(item)?;
        let mut child = std::process::Command::new(&program).args(&args).spawn().map_err(|e| format!("{program}: {e}"))?;
        let status = finish(&mut child, ANSWER)?;
        status.success().then_some(()).ok_or_else(|| format!("could not open with {program}"))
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
        let (_, window) = self.element(id)?;
        let button = attribute(&window, "AXCloseButton").ok_or("window has no close button")?;
        unsafe {
            AXUIElementPerformAction(button.as_CFTypeRef() as AXUIElementRef,
                CFString::new("AXPress").as_concrete_TypeRef());
        }
        Ok(())
    }

    fn is_open(&self, id: WindowId) -> bool {
        self.element(id).is_ok_and(|(pid, window)| app_windows(pid).is_none_or(|open| open.contains(&window)))
    }

    fn quit_if_no_windows(&self, app: &str) -> bool {
        if app == "Finder" { return false; }
        let mut asked = false;
        for (name, pid, running) in regular_apps() {
            if name == app && app_windows(pid).is_some_and(|w| w.is_empty()) && !has_hidden_windows(pid) {
                asked |= running.terminate(); // a request: the app can still ask to save or refuse
            }
        }
        asked
    }
}

/// Chrome through its own scripting support, so nobody has to install an extension.
/// shortcut: web apps count as windows; needs an extension to tell them apart.
#[derive(Default)]
pub struct Chrome;

const CHROME: &str = "com.google.Chrome";

// Constant scripts: addresses come from web pages, so they are only ever passed as arguments.
// The first argument is the process id, because several copies of Chrome can be running.
const CHROME_LIST: &str = r#"function run([pid]) {
  const app = Application(Number(pid));
  return JSON.stringify(app.windows().map((w) => {
    const b = w.bounds();
    return { id: Number(w.id()), incognito: w.mode() !== "normal", tabs: w.tabs.url(),
      frame: { x: b.x, y: b.y, w: b.width, h: b.height } };
  }));
}"#;

const CHROME_OPEN: &str = r#"function run([pid, frame, first, ...rest]) {
  const app = Application(Number(pid));
  const w = app.Window().make();
  w.activeTab.url = first;
  for (const url of rest) w.tabs.push(app.Tab({ url }));
  w.activeTabIndex = 1;
  const f = JSON.parse(frame);
  if (f) try { w.bounds = { x: f.x, y: f.y, width: f.w, height: f.h }; } catch (e) {}
  return String(w.id());
}"#;

const CHROME_CLOSE: &str = r#"function run([pid, id]) {
  const w = Application(Number(pid)).windows().find((w) => String(w.id()) === id);
  if (w) w.close();
}"#;

/// The user's own Chrome. Tools that drive Chrome start extra copies themselves,
/// while macOS (process 1) starts the one opened from the Dock.
fn own_chrome(running: &[(i32, i32)]) -> Option<i32> {
    running.iter().find(|(_, parent)| *parent == 1).map(|(pid, _)| *pid)
}

fn chrome_pid() -> Option<i32> {
    let running: Vec<(i32, i32)> = NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(CHROME))
        .iter().filter_map(|app| {
            let pid = app.processIdentifier();
            let out = std::process::Command::new("/bin/ps").args(["-o", "ppid=", "-p", &pid.to_string()]).output().ok()?;
            Some((pid, String::from_utf8_lossy(&out.stdout).trim().parse().ok()?))
        }).collect();
    own_chrome(&running)
}

/// Waits for a program, and stops it if it takes longer: one waiting for an answer would hold Anchor too.
fn finish(child: &mut std::process::Child, limit: Duration) -> Result<std::process::ExitStatus, String> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? { return Ok(status); }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err("no answer in time".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// What the script prints.
fn osascript(args: &[&str], limit: Duration) -> Result<String, String> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = std::process::Command::new("/usr/bin/osascript").args(args)
        .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    // Read while it runs: a full pipe would stop it.
    let (mut out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let out = std::thread::spawn(move || { let mut s = Vec::new(); let _ = out.read_to_end(&mut s); s });
    let err = std::thread::spawn(move || { let mut s = Vec::new(); let _ = err.read_to_end(&mut s); s });
    let status = finish(&mut child, limit)?;
    // osascript ends even an empty answer with a line break.
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).trim_end_matches('\n').to_string();
    if status.success() { Ok(text(out.join().unwrap_or_default())) }
    else { Err(text(err.join().unwrap_or_default())) }
}

fn chrome_script(script: &str, args: &[String], limit: Duration) -> Result<String, String> {
    let mut all = vec!["-l", "JavaScript", "-e", script, "--"];
    all.extend(args.iter().map(String::as_str));
    osascript(&all, limit).map_err(|e| chrome_error(&e))
}

fn chrome_error(message: &str) -> String {
    if message.contains("-1743") {
        "allow Anchor to control your browser, Google Chrome, in Privacy & Security > Automation".into()
    } else {
        message.trim().to_string()
    }
}

fn chrome_windows(listing: &str) -> Result<Vec<ChromeWindow>, String> {
    let mut windows: Vec<ChromeWindow> = serde_json::from_str(listing).map_err(|e| format!("unexpected answer: {e}"))?;
    for tab in windows.iter_mut().flat_map(|w| &mut w.tabs) {
        // A page can give itself a huge address.
        if tab.len() > 32 * 1024 { *tab = tab.chars().take(32 * 1024).collect(); }
    }
    Ok(windows)
}

const ANSWER: Duration = Duration::from_secs(10);

impl Browser for Chrome {
    fn windows(&self) -> Result<Vec<ChromeWindow>, String> {
        let Some(pid) = chrome_pid() else { return Ok(vec![]) };
        chrome_windows(&chrome_script(CHROME_LIST, &[pid.to_string()], ANSWER)?)
    }

    fn open(&self, tabs: &[String], frame: Option<Rect>) -> Result<i64, String> {
        if chrome_pid().is_none() {
            // A new copy: a tool's Chrome may be running, and that one is not the user's.
            let started = std::process::Command::new("open").args(["-n", "-b", CHROME]).spawn()
                .map_err(|e| e.to_string()).and_then(|mut child| finish(&mut child, ANSWER));
            if !started.is_ok_and(|s| s.success()) { return Err("Google Chrome could not be started".into()); }
        }
        let start = Instant::now();
        let pid = loop {
            if let Some(pid) = chrome_pid() { break pid; }
            if start.elapsed() > ANSWER { return Err("Google Chrome did not start".into()); }
            std::thread::sleep(Duration::from_millis(300));
        };
        let mut args = vec![pid.to_string(), serde_json::json!(frame).to_string()];
        args.extend(tabs.iter().cloned());
        chrome_script(CHROME_OPEN, &args, Duration::from_secs(20))?.parse()
            .map_err(|_| "the browser did not return a window".into())
    }

    fn close(&self, id: i64) -> Result<(), String> {
        let Some(pid) = chrome_pid() else { return Ok(()) };
        chrome_script(CHROME_CLOSE, &[pid.to_string(), id.to_string()], ANSWER)?;
        let start = Instant::now();
        while self.windows()?.iter().any(|w| w.id == id) {
            if start.elapsed() > Duration::from_secs(10) {
                return Err("still open. A page may be asking whether to leave.".into());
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
    fn a_document_opens_in_an_app_whose_file_has_another_name() {
        let (_, args) = command(&Item::Document { app: "Voice Memos".into(), path: "/u/a.m4a".into() }).unwrap();
        assert_eq!(args, ["-a", "/System/Applications/VoiceMemos.app", "/u/a.m4a"]);
    }

    #[test]
    fn a_picked_document_gets_the_app_that_opens_its_kind() {
        let pick = |name: &str| {
            let path = std::env::temp_dir().join(format!("anchor-{}-{name}", std::process::id()));
            std::fs::write(&path, "x").unwrap();
            let item = document(path.to_str().unwrap());
            std::fs::remove_file(&path).unwrap();
            (item, path)
        };
        let (item, path) = pick("a b.txt");
        let Ok(Item::Document { app, path: picked }) = item else { panic!("{item:?}") };
        assert_eq!(picked, path);
        assert!(!app.is_empty() && app != "Preview", "{app}");
        assert!(pick("x.nosuchkind").0.is_err());
    }

    #[test]
    fn a_document_that_chrome_opens_becomes_a_tab_of_its_own_window() {
        assert_eq!(document_in("Google Chrome".into(), "/u/a b.html"), Item::Chrome { tabs: vec!["file:///u/a%20b.html".into()] });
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
    fn a_chrome_started_by_a_tool_is_not_the_users() {
        assert_eq!(own_chrome(&[(80119, 67971), (79080, 1)]), Some(79080));
        assert_eq!(own_chrome(&[(80119, 67971)]), None);
    }

    #[test]
    fn chrome_listing_becomes_windows() {
        let listing = r#"[{"id":7,"incognito":false,"tabs":["https://a.test/"],"frame":{"x":-100,"y":30,"w":800,"h":600}}]"#;
        let windows = chrome_windows(listing).unwrap();
        assert_eq!((windows[0].id, windows[0].incognito), (7, false));
        assert_eq!(windows[0].tabs, ["https://a.test/"]);
        assert_eq!(windows[0].frame, Rect { x: -100, y: 30, w: 800, h: 600 });
        assert!(chrome_windows("").is_err()); // never read as "no windows"
    }

    #[test]
    fn a_refused_chrome_says_where_to_allow_it() {
        assert!(chrome_error("execution error: Error: Not authorized to send Apple events to Google Chrome. (-1743)").contains("Automation"));
    }

    #[test]
    fn script_arguments_are_data_even_when_they_look_like_options() {
        let echo = "function run([a, b]) { return a + '|' + b; }";
        assert_eq!(chrome_script(echo, &["-100".into(), "' + quit".into()], ANSWER).unwrap(), "-100|' + quit");
    }

    #[test]
    fn a_script_that_hangs_is_stopped() {
        let hang = "function run() { delay(30); }";
        assert!(chrome_script(hang, &[], Duration::from_millis(300)).unwrap_err().contains("in time"));
    }

    #[test]
    fn a_picked_app_is_named_as_it_is_while_it_runs() {
        for (app, _, running) in regular_apps() {
            let Some(path) = running.bundleURL().and_then(|url| url.path()) else { continue };
            assert_eq!(bundle_name(&path.to_string()), Some(app));
        }
        assert_eq!(bundle_name("/etc/hosts"), None);
    }

    #[test]
    fn an_app_whose_file_has_another_name_is_found() {
        assert_eq!(installed("Voice Memos").as_deref(), Some("/System/Applications/VoiceMemos.app"));
        assert_eq!(installed("No Such App"), None);
        assert_eq!(installed("../../etc"), None);
    }

    #[test]
    fn an_app_has_a_real_icon_and_an_unknown_name_has_none() {
        for app in ["Finder", "Terminal"] {
            let bytes = app_icon(app).unwrap();
            let mut image = png::Decoder::new(std::io::Cursor::new(bytes)).read_info().unwrap();
            let mut pixels = vec![0; image.output_buffer_size().unwrap()];
            image.next_frame(&mut pixels).unwrap();
            assert_eq!((image.info().width, image.info().height), (64, 64));
            assert!(pixels.iter().any(|b| *b != pixels[0]), "{app} is blank");
        }
        for name in ["", "No Such App", "/etc/hosts", "/etc", "../../etc"] {
            assert!(app_icon(name).is_none(), "{name}");
        }
    }
}
