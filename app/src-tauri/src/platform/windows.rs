//! Windows. The pure parts compile everywhere so they can be tested on Mac.
use super::{Window, WindowId};
use crate::matching::find_opened;
use crate::model::Item;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Duration;

/// Runs `work` on a thread of its own. None if it is not done in time.
/// shortcut: a call that never returns keeps its thread; count them if Explorer stays frozen for hours.
fn within<T: Send + 'static>(limit: Duration, work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (send, done) = std::sync::mpsc::channel();
    std::thread::spawn(move || send.send(work()));
    done.recv_timeout(limit).ok()
}

#[derive(Debug, PartialEq)]
enum Launch { Run(String, Vec<String>), Shell(&'static str, String) }

// Split by hand: Path does not treat '\' as a separator on Mac.
fn app_name(exe: &str) -> String {
    let file = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    match stem.to_ascii_lowercase().as_str() {
        "code" => "Code",
        "windowsterminal" => "Terminal",
        "explorer" => "Finder",
        "chrome" => "Google Chrome",
        _ => stem,
    }.into()
}

/// `code` is Code.exe, `known` maps app names to the exe paths seen so far.
fn command(item: &Item, code: Option<&str>, known: &HashMap<String, String>) -> Result<Launch, String> {
    let text = |p: &std::path::Path| p.to_string_lossy().into_owned();
    Ok(match item {
        // Code.exe, not Code.cmd: a batch file would send the folder through cmd.exe.
        Item::VsCode { folder } => Launch::Run(
            code.ok_or("VS Code was not found")?.into(), vec!["-n".into(), text(folder)]),
        Item::Terminal { folder } => {
            let name: String = folder.file_name().unwrap_or_default().to_string_lossy()
                .chars().filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_').collect();
            let mut hash = DefaultHasher::new();
            folder.hash(&mut hash);
            // wt splits its arguments at ';' and runs what follows as a command.
            Launch::Run("wt".into(), vec!["-w".into(), format!("wg-{name}-{:x}", hash.finish()),
                "-d".into(), text(folder).replace(';', r"\;")])
        }
        // ShellExecute takes the path whole: explorer.exe would split it at commas.
        Item::FileManager { folder } => Launch::Shell("explore", text(folder)),
        Item::Document { path, .. } => Launch::Shell("open", text(path)),
        Item::App { app } => Launch::Shell("open", match app.as_str() {
            "Google Chrome" => "chrome.exe".into(),
            "Terminal" => "wt.exe".into(),
            "Finder" => "explorer.exe".into(),
            "Code" => code.ok_or("VS Code was not found")?.into(),
            other => match known.get(other) {
                Some(exe) => exe.clone(),
                // A Store app's name is its window title, which a web page or file can choose.
                None if other.contains(['\\', '/', ':']) => return Err(format!("{other} cannot be reopened")),
                None => format!("{other}.exe"),
            },
        }),
        Item::Chrome { .. } => return Err("the browser opens its tabs through the extension".into()),
    })
}

/// The window that opening `item` produced. `before` holds the ids that existed before it.
/// Windows does not tell which file or folder a window shows, so this goes by newness and title.
/// A folder or document that opened as a tab of an older window gives None: that window is the user's.
fn pick(item: &Item, windows: &[Window], before: &HashSet<WindowId>, settled: bool) -> Option<WindowId> {
    fn one<'a>(mut found: impl Iterator<Item = &'a Window>) -> Option<WindowId> {
        let first = found.next()?;
        found.next().is_none().then_some(first.id)
    }
    let fresh = || windows.iter().filter(|w| !before.contains(&w.id));
    match item {
        Item::Chrome { .. } => None,
        Item::VsCode { .. } => find_opened(item, windows, before, settled),
        Item::Terminal { .. } => one(fresh().filter(|w| w.app == "Terminal")),
        Item::FileManager { .. } => one(fresh().filter(|w| w.app == "Finder")),
        Item::Document { path, .. } => {
            let stem = path.file_stem()?.to_string_lossy().into_owned();
            one(fresh().filter(|w| w.title.contains(&stem)))
        }
        Item::App { app } => one(fresh().filter(|w| &w.app == app))
            .or_else(|| windows.iter().find(|w| &w.app == app).map(|w| w.id)),
    }
}

/// GDI's blue-first pixels as a PNG.
/// shortcut: None for an icon without an alpha channel, whose alpha is all 0; read its mask if such apps matter.
fn encode(mut pixels: Vec<u8>, width: u32, height: u32) -> Option<Vec<u8>> {
    if pixels.chunks_exact(4).all(|p| p[3] == 0) { return None; }
    for p in pixels.chunks_exact_mut(4) { p.swap(0, 2); }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().ok()?.write_image_data(&pixels).ok()?;
    Some(out)
}

#[cfg(windows)]
pub(crate) use win32::choose;
#[cfg(windows)]
pub use win32::{app_icon, picked_app, Win};

#[cfg(windows)]
mod win32 {
    use super::*;
    use crate::model::Rect;
    use crate::platform::{Platform, Seen};
    use crate::Pick;
    use std::path::{Path, PathBuf};
    use tauri::Manager;
    use windows::core::{w, BOOL, HSTRING, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HWND, LPARAM, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED};
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, IShellItem, IVirtualDesktopManager, SHCreateItemFromParsingName,
        SHDefExtractIconW, ShellExecuteW, VirtualDesktopManager, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};
    use windows::Win32::UI::WindowsAndMessaging::*;

    #[derive(Default)]
    pub struct Win;

    /// Runs `work` on a thread of its own, set up as the shell and its dialogs need it. Such a thread must not
    /// be kept: while it handles no messages, it can hold up other programs that send one to every window.
    /// None if it is not done in time.
    fn on_shell_thread<T: Send + 'static>(limit: Option<Duration>, work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (send, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            let _ = send.send(work());
        });
        match limit {
            Some(limit) => done.recv_timeout(limit).ok(),
            None => done.recv().ok(),
        }
    }

    fn hwnd(id: WindowId) -> HWND { HWND(id.0 as usize as *mut _) }

    /// True when Windows cannot say.
    fn on_current_desktop(window: HWND) -> bool {
        unsafe {
            // Already initialised on this thread is fine.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance::<_, IVirtualDesktopManager>(&VirtualDesktopManager, None, CLSCTX_ALL)
                .and_then(|m| m.IsWindowOnCurrentVirtualDesktop(window))
                .map_or(true, |on| on.as_bool())
        }
    }

    unsafe extern "system" fn collect(window: HWND, out: LPARAM) -> BOOL {
        unsafe { (*(out.0 as *mut Vec<HWND>)).push(window) };
        true.into()
    }

    fn exe_path(pid: u32) -> Option<String> {
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buffer = [0u16; 1024];
            let mut length = buffer.len() as u32;
            let found = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut length);
            let _ = CloseHandle(process);
            found.ok()?;
            Some(String::from_utf16_lossy(&buffer[..length as usize]))
        }
    }

    /// A taskbar-style window, as (app, exe, title).
    fn describe(window: HWND) -> Option<(String, String, String)> {
        unsafe {
            if !IsWindowVisible(window).as_bool()
                || GetWindow(window, GW_OWNER).is_ok_and(|o| !o.is_invalid())
                || GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
                return None;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(window, Some(&mut pid));
            // Before the title: Windows asks Anchor's own window for it, and waits while that is busy.
            if pid == std::process::id() { return None; }
            let mut buffer = [0u16; 512];
            let length = GetWindowTextW(window, &mut buffer) as usize;
            if length == 0 { return None; }
            let title = String::from_utf16_lossy(&buffer[..length]);
            // Cloaked here but on this desktop: a suspended ghost. On another desktop: keep it.
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(window, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4);
            if cloaked != 0 && on_current_desktop(window) { return None; }
            let exe = exe_path(pid)?;
            let mut app = app_name(&exe);
            if app == "Finder" {
                // explorer.exe also owns the desktop and taskbar.
                let length = GetClassNameW(window, &mut buffer) as usize;
                if String::from_utf16_lossy(&buffer[..length]) != "CabinetWClass" { return None; }
            }
            // Store apps all run inside one host process; the title is their only name.
            if app == "ApplicationFrameHost" { app = title.clone(); }
            Some((app, exe, title))
        }
    }

    /// Explorer has one child window per tab. Other apps' tabs cannot be counted without UI Automation.
    fn tab_count(app: &str, window: HWND) -> u32 {
        if app != "Finder" { return 1; }
        let (mut count, mut last) = (0, None);
        while let Ok(tab) = unsafe { FindWindowExW(Some(window), last, w!("ShellTabWindowClass"), PCWSTR::null()) } {
            if tab.is_invalid() { break; }
            count += 1;
            last = Some(tab);
        }
        count.max(1)
    }

    fn frame(window: HWND) -> Rect {
        let mut r = RECT::default();
        unsafe {
            if IsIconic(window).as_bool() {
                let mut placement = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                if GetWindowPlacement(window, &mut placement).is_ok() { r = placement.rcNormalPosition; }
            } else {
                let _ = GetWindowRect(window, &mut r);
            }
        }
        Rect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top }
    }

    // Exe paths are kept on disk so a saved app can be opened after it has quit.
    fn known_file() -> PathBuf { crate::chrome::data_dir().join("apps.json") }

    /// The list is read and written from several threads. A half-written one would read as empty.
    static KNOWN: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn known() -> HashMap<String, String> {
        let _turn = KNOWN.lock().unwrap();
        load_known()
    }

    fn load_known() -> HashMap<String, String> {
        std::fs::read_to_string(known_file()).ok()
            .and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    fn remember(new: HashMap<String, String>) -> Result<(), String> {
        let _turn = KNOWN.lock().unwrap();
        let mut known = load_known();
        known.extend(new);
        let text = serde_json::to_string(&known).map_err(|e| e.to_string())?;
        std::fs::write(known_file(), text).map_err(|e| e.to_string())
    }

    /// The name of an exe the user picked. Its path is kept, so it can be opened before it was ever seen running.
    pub fn picked_app(exe: &str) -> Result<String, String> {
        if !exe.to_ascii_lowercase().ends_with(".exe") {
            return Err("choose an app: a file whose name ends in .exe".into());
        }
        let app = app_name(exe);
        remember(HashMap::from([(app.clone(), exe.into())]))?;
        Ok(app)
    }

    /// The system's own folder, file or app picker. None if cancelled.
    pub(crate) fn choose(handle: &tauri::AppHandle, what: Pick) -> Result<Option<String>, String> {
        // Without an owner the dialog can open behind Anchor, which then seems to load forever.
        let owner = handle.get_webview_window("main").and_then(|w| w.hwnd().ok()).map(|h| h.0 as usize);
        on_shell_thread(None, move || show_dialog(owner.map(|h| HWND(h as *mut _)), what))
            .ok_or("the file window closed unexpectedly")?.map_err(|e| format!("the file window could not be shown: {e}"))
    }

    fn show_dialog(owner: Option<HWND>, what: Pick) -> windows::core::Result<Option<String>> {
        unsafe {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL)?;
            let mut options = dialog.GetOptions()? | FOS_FORCEFILESYSTEM;
            match what {
                Pick::File => {}
                Pick::Folder => options |= FOS_PICKFOLDERS,
                Pick::App => {
                    dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("Apps"), pszSpec: w!("*.exe") }])?;
                    // Only where the dialog starts, so a failure does not matter.
                    if let Some(folder) = std::env::var_os("ProgramFiles")
                        && let Ok(folder) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(folder.as_os_str()), None) {
                        let _ = dialog.SetFolder(&folder);
                    }
                }
            }
            dialog.SetOptions(options)?;
            if let Err(e) = dialog.Show(owner) {
                return if e.code() == ERROR_CANCELLED.to_hresult() { Ok(None) } else { Err(e) };
            }
            let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = String::from_utf16_lossy(name.as_wide());
            CoTaskMemFree(Some(name.0 as *const _));
            Ok(Some(path))
        }
    }

    fn vscode_exe(known: &HashMap<String, String>) -> Option<String> {
        [("LOCALAPPDATA", r"Programs\Microsoft VS Code\Code.exe"), ("ProgramFiles", r"Microsoft VS Code\Code.exe")]
            .iter()
            .filter_map(|(var, rest)| Some(Path::new(&std::env::var_os(var)?).join(rest).to_string_lossy().into_owned()))
            .chain(known.get("Code").cloned())
            .find(|p| Path::new(p).is_file())
    }

    /// The app's icon as a PNG. The name never becomes a path: it can be a title that a web page chose.
    pub fn app_icon(app: &str) -> Option<Vec<u8>> {
        let seen = known();
        let exe = if app == "Code" { vscode_exe(&seen)? } else { seen.get(app)?.clone() };
        unsafe {
            let mut icon = HICON::default();
            let _ = SHDefExtractIconW(&HSTRING::from(exe), 0, 0, Some(&mut icon), None, 64);
            if icon.is_invalid() { return None; }
            let mut parts = ICONINFO::default();
            let found = GetIconInfo(icon, &mut parts);
            let _ = DestroyIcon(icon);
            found.ok()?;
            let png = bitmap_png(parts.hbmColor);
            // GetIconInfo made copies; a black and white icon has no colour one, which is fine to delete.
            let _ = DeleteObject(parts.hbmColor.into());
            let _ = DeleteObject(parts.hbmMask.into());
            png
        }
    }

    fn bitmap_png(bitmap: HBITMAP) -> Option<Vec<u8>> {
        unsafe {
            let mut size = BITMAP::default();
            if GetObjectW(bitmap.into(), size_of::<BITMAP>() as i32, Some(&mut size as *mut _ as *mut _)) == 0 { return None; }
            let (width, height) = (size.bmWidth as u32, size.bmHeight as u32);
            let mut info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: size.bmWidth,
                biHeight: -size.bmHeight, // negative: top row first
                biPlanes: 1, biBitCount: 32, ..Default::default()
            }, ..Default::default() };
            let mut pixels = vec![0u8; (width * height * 4) as usize];
            let screen = GetDC(None);
            let rows = GetDIBits(screen, bitmap, 0, height, Some(pixels.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
            ReleaseDC(None, screen);
            if rows as u32 == height { encode(pixels, width, height) } else { None }
        }
    }

    /// The apps that run, with or without a window.
    fn processes() -> Vec<String> {
        let mut out = Vec::new();
        unsafe {
            let Ok(list) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
            let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = Process32FirstW(list, &mut entry);
            while more.is_ok() {
                let length = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
                out.push(app_name(&String::from_utf16_lossy(&entry.szExeFile[..length])));
                more = Process32NextW(list, &mut entry);
            }
            let _ = CloseHandle(list);
        }
        out.retain(|app| app != "Finder"); // it is also the desktop, which always runs
        out
    }

    /// The exe paths of known apps that are still there: some move when they update.
    fn installed() -> HashMap<String, String> {
        let mut known = known();
        known.retain(|_, exe| Path::new(exe).is_file());
        known
    }

    fn read() -> Result<Seen, String> {
        let mut handles: Vec<HWND> = Vec::new();
        unsafe { EnumWindows(Some(collect), LPARAM(&mut handles as *mut _ as isize)) }
            .map_err(|e| e.to_string())?;
        let seen = known();
        let mut new = HashMap::new();
        let mut out = Vec::new();
        for handle in handles {
            let Some((app, exe, title)) = describe(handle) else { continue };
            if app_name(&exe) != "ApplicationFrameHost" && seen.get(&app) != Some(&exe) {
                new.insert(app.clone(), exe);
            }
            let tabs = tab_count(&app, handle);
            out.push(Window { id: WindowId(handle.0 as usize as u64), app, title,
                document: None, frame: frame(handle), tabs });
        }
        if !new.is_empty() {
            // Losing this only costs reopening an app by name.
            let _ = remember(new);
        }
        Ok(Seen { windows: out, background: processes(), ..Seen::default() })
    }

    impl Platform for Win {
        /// Explorer is asked which desktop a window is on, and it can freeze.
        fn windows(&self) -> Result<Seen, String> {
            within(Duration::from_secs(10), read).unwrap_or_else(|| Err("Windows did not answer in time".into()))
        }

        fn open(&self, item: &Item) -> Result<(), String> {
            let seen = installed();
            let launch = command(item, vscode_exe(&seen).as_deref(), &seen)?;
            on_shell_thread(Some(Duration::from_secs(20)), move || match launch {
                Launch::Run(program, args) => std::process::Command::new(&program).args(&args)
                    // Set when started from a VS Code terminal; Code.exe would then act as plain Node.
                    .env_remove("ELECTRON_RUN_AS_NODE")
                    .spawn().map(|_| ()).map_err(|e| format!("{program}: {e}")),
                Launch::Shell(verb, target) => {
                    let result = unsafe {
                        ShellExecuteW(None, &HSTRING::from(verb), &HSTRING::from(target.as_str()),
                            PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL)
                    };
                    // ShellExecute reports success as a value above 32.
                    (result.0 as usize > 32).then_some(()).ok_or_else(|| format!("could not open {target}"))
                }
            }).unwrap_or_else(|| Err("Windows has not opened it yet; it may be asking for your permission".into()))
        }

        fn find_opened(&self, item: &Item, before: &HashSet<WindowId>, settled: bool) -> Result<Option<WindowId>, String> {
            Ok(pick(item, &self.windows()?.windows, before, settled))
        }

        fn place(&self, id: WindowId, to: Rect) -> Result<(), String> {
            let window = hwnd(id);
            if !within(Duration::from_secs(5), move || on_current_desktop(hwnd(id))).unwrap_or(true) {
                return Err("its window is on another desktop; not moved".into());
            }
            unsafe {
                if IsIconic(window).as_bool() || IsZoomed(window).as_bool() {
                    let _ = ShowWindowAsync(window, SW_RESTORE);
                }
                // Asked, not waited for: an app that does not respond would hold Anchor for as long as it hangs.
                SetWindowPos(window, None, to.x, to.y, to.w, to.h, SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS)
            }.map_err(|_| "the app would not move its window".into())
        }

        fn close(&self, id: WindowId) -> Result<(), String> {
            let window = hwnd(id);
            if unsafe { IsHungAppWindow(window) }.as_bool() { return Err("the app is not responding".into()); }
            unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) }
                .map_err(|e| format!("could not close the window: {e}"))
        }

        /// Hidden counts as closed: some apps go to the tray.
        fn is_open(&self, id: WindowId) -> bool {
            unsafe { IsWindow(Some(hwnd(id))).as_bool() && IsWindowVisible(hwnd(id)).as_bool() }
        }

        // Windows apps exit with their last window. Those that stay in the tray are left
        // running: the only way past that would be to force them.
        fn quit_if_no_windows(&self, _app: &str) -> bool { false }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Rect;

    fn known() -> HashMap<String, String> { HashMap::from([("Slack".into(), r"C:\s\slack.exe".into())]) }
    fn run(program: &str, args: &[&str]) -> Launch {
        Launch::Run(program.into(), args.iter().map(|a| a.to_string()).collect())
    }
    fn window(id: u64, app: &str, title: &str) -> Window {
        Window { id: WindowId(id), app: app.into(), title: title.into(), document: None, frame: Rect::default(), tabs: 1 }
    }
    fn before(ids: &[u64]) -> HashSet<WindowId> { ids.iter().map(|i| WindowId(*i)).collect() }

    #[test]
    fn a_call_that_never_returns_is_given_up() {
        let limit = std::time::Duration::from_millis(50);
        assert_eq!(within(limit, || 7), Some(7));
        assert_eq!(within(limit, || loop { std::thread::park(); }), None::<u8>);
    }

    #[test]
    fn exe_names_become_the_names_matching_expects() {
        for (exe, name) in [(r"C:\x\Code.exe", "Code"), (r"C:\x\WindowsTerminal.exe", "Terminal"),
            (r"C:\Windows\explorer.exe", "Finder"), (r"C:\x\chrome.exe", "Google Chrome"),
            (r"C:\x\Notepad.EXE", "Notepad")] {
            assert_eq!(app_name(exe), name);
        }
    }

    #[test]
    fn vscode_runs_the_exe_never_the_batch_file() {
        let item = Item::VsCode { folder: r"C:\a & calc".into() };
        assert_eq!(command(&item, Some(r"C:\v\Code.exe"), &known()), Ok(run(r"C:\v\Code.exe", &["-n", r"C:\a & calc"])));
        assert!(command(&item, None, &known()).is_err());
    }

    #[test]
    fn terminal_escapes_the_wt_command_separator() {
        let item = Item::Terminal { folder: "/u/a;calc".into() };
        let Ok(Launch::Run(program, args)) = command(&item, None, &known()) else { panic!() };
        assert_eq!(program, "wt");
        assert!(args[0] == "-w" && args[1].starts_with("wg-acalc-"));
        assert_eq!(args[2..], ["-d", r"/u/a\;calc"]);
    }

    #[test]
    fn folders_documents_and_apps_open_without_a_command_line() {
        let k = known();
        let shell = |item: Item| command(&item, None, &k).unwrap();
        assert_eq!(shell(Item::FileManager { folder: "/u/a,b".into() }), Launch::Shell("explore", "/u/a,b".into()));
        assert_eq!(shell(Item::Document { app: "x".into(), path: "/u/a.pdf".into() }), Launch::Shell("open", "/u/a.pdf".into()));
        assert_eq!(shell(Item::App { app: "Slack".into() }), Launch::Shell("open", r"C:\s\slack.exe".into()));
        assert_eq!(shell(Item::App { app: "Google Chrome".into() }), Launch::Shell("open", "chrome.exe".into()));
        assert_eq!(shell(Item::App { app: "mspaint".into() }), Launch::Shell("open", "mspaint.exe".into()));
    }

    #[test]
    fn terminal_is_the_one_new_window() {
        let item = Item::Terminal { folder: "/u/a".into() };
        let w = [window(1, "Terminal", "old"), window(2, "Terminal", "pwsh"), window(3, "Code", "new")];
        assert_eq!(pick(&item, &w, &before(&[1]), false), Some(WindowId(2)));
        assert_eq!(pick(&item, &w, &before(&[1, 2]), false), None);
        assert_eq!(pick(&item, &w, &before(&[]), false), None);
    }

    #[test]
    fn folders_and_documents_never_take_a_window_that_was_already_there() {
        let folder = Item::FileManager { folder: "/u/docs".into() };
        let document = Item::Document { app: "x".into(), path: "/u/notes.pdf".into() };
        let w = [window(1, "Finder", "docs - File Explorer"), window(2, "msedge", "notes.pdf - Edge"), window(3, "Toast", "New")];
        assert_eq!(pick(&folder, &w, &before(&[2, 3]), true), Some(WindowId(1)));
        assert_eq!(pick(&folder, &w, &before(&[1, 2, 3]), true), None);
        assert_eq!(pick(&document, &w, &before(&[1]), true), Some(WindowId(2)));
        assert_eq!(pick(&document, &w, &before(&[1, 2]), true), None);
    }

    #[test]
    fn a_title_is_never_used_as_an_address() {
        for name in [r"\\host\share\x", "https://x.test/a", r"C:\x"] {
            assert!(command(&Item::App { app: name.into() }, None, &known()).is_err());
        }
    }

    #[test]
    fn vscode_waits_for_the_folder_name_in_the_title() {
        let item = Item::VsCode { folder: "/u/app".into() };
        let w = [window(1, "Code", "Visual Studio Code")];
        assert_eq!(pick(&item, &w, &before(&[]), false), None);
        let w = [window(1, "Code", "app - Visual Studio Code")];
        assert_eq!(pick(&item, &w, &before(&[]), false), Some(WindowId(1)));
    }

    #[test]
    fn plain_app_takes_the_new_window_or_any_of_its_own() {
        let item = Item::App { app: "Slack".into() };
        let w = [window(1, "Slack", "a"), window(2, "Slack", "b")];
        assert_eq!(pick(&item, &w, &before(&[1]), false), Some(WindowId(2)));
        assert_eq!(pick(&item, &w, &before(&[1, 2]), false), Some(WindowId(1)));
    }

    #[test]
    fn an_icon_is_encoded_red_first_and_never_invisible() {
        let bytes = encode(vec![1, 2, 3, 255, 4, 5, 6, 0], 2, 1).unwrap();
        let mut image = png::Decoder::new(std::io::Cursor::new(bytes)).read_info().unwrap();
        let mut pixels = vec![0; image.output_buffer_size().unwrap()];
        image.next_frame(&mut pixels).unwrap();
        assert_eq!((image.info().width, image.info().height), (2, 1));
        assert_eq!(pixels, [3, 2, 1, 255, 6, 5, 4, 0]);
        assert_eq!(encode(vec![1, 2, 3, 0], 1, 1), None);
    }

    /// Real windows, so only on Windows: opened and closed over and over, with a frozen one in the way.
    #[cfg(windows)]
    #[test]
    fn real_windows_open_and_close_while_another_is_frozen() {
        use crate::platform::Platform;
        use ::windows::core::w;
        use ::windows::Win32::UI::WindowsAndMessaging::*;
        let (send, frozen) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let window = unsafe {
                CreateWindowExW(Default::default(), w!("STATIC"), w!("Frozen"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 0, 0, 300, 200, None, None, None, None)
            }.unwrap();
            send.send(WindowId(window.0 as usize as u64)).unwrap();
            loop { std::thread::park(); } // never handles a message
        });
        let frozen = frozen.recv().unwrap();
        let (win, item) = (Win, Item::App { app: "notepad".into() });
        for round in 0..5 {
            let start = std::time::Instant::now();
            win.place(frozen, Rect { x: 10, y: 10, w: 400, h: 300 }).unwrap();
            assert!(start.elapsed() < Duration::from_secs(5), "round {round}: waited for the frozen window");
            let before = win.windows().unwrap().windows.iter().map(|w| w.id).collect();
            win.open(&item).unwrap();
            let id = loop {
                if let Some(id) = win.find_opened(&item, &before, false).unwrap() { break id; }
                assert!(start.elapsed() < Duration::from_secs(30), "round {round}: no window");
                std::thread::sleep(Duration::from_millis(100));
            };
            assert!(win.windows().unwrap().background.iter().any(|app| app.eq_ignore_ascii_case("notepad")));
            win.close(id).unwrap();
            while win.is_open(id) {
                assert!(start.elapsed() < Duration::from_secs(30), "round {round}: did not close");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}
