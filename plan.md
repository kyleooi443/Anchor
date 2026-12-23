# Workspace Groups Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A menu bar / tray app that saves groups of windows and opens or closes each with one tap, on Mac and Windows.

**Architecture:** Tauri 2 app. Pure Rust logic (groups, matching, switching) talks to the OS through a `Platform` trait and to Chrome through a `Browser` trait, so logic is tested with fakes. A Manifest V3 extension reaches the app through native messaging.

**Tech Stack:** Rust, Tauri 2, plain HTML/JS for screens, `serde`, `serde_json`, `interprocess` (local socket / named pipe), `accessibility-sys` + `core-foundation` (Mac), `windows` crate (Windows).

**Spec:** `design.md` (same folder). `probe.swift` shows the detection already proven on one Mac.

## Global Constraints

- "Nothing is force quit."
- "Groups change only on Update or edit. The previous version is kept."
- "Groups are a local file. Nothing leaves the computer."
- "Other groups stay open unless 'close the other groups' is on. It never closes windows that belong to no group."
- "If unsure, do not close."
- One Chrome profile, no incognito, tab groups or pins. One desktop; no full screen.
- Pass mark on each system: 19 of 20 switches between three groups, correct windows and tabs, no duplicates, no manual fixing.

## Review Focus

1. A saved folder or file was moved or deleted: the group opens the rest and lists that item as failed.
2. Chrome is closed or the extension is missing: other items open, and Chrome items fail with a message saying why.
3. Two project folders share a name (`~/a/app`, `~/b/app`): the match is ambiguous and nothing is closed.
4. The groups file is corrupt: the app keeps it, reports it, and does not overwrite it.
5. The user taps a group twice quickly: no duplicate windows.

## Files (all under `workspace-probe/`)

```
app/src-tauri/src/model.rs          groups and the groups file
app/src-tauri/src/matching.rs       which open window is which
app/src-tauri/src/switcher.rs       open, close, status
app/src-tauri/src/chrome.rs         bridge and native-host relay
app/src-tauri/src/platform/{mod,mac,windows}.rs
app/src-tauri/src/main.rs           tray, commands, relay mode
app/src/{index.html,main.js}        screens
extension/{manifest.json,worker.js}
```

## Before starting

Node 26 and npm are installed. Rust is not. The user installs it (from https://rustup.rs) before Task 1; confirm with `cargo --version`.

---

### Task 1: Project and groups file

**Files:** Create `app/` with `npm create tauri-app@latest` (vanilla JS, no framework), `model.rs`; `git init` in `workspace-probe/`.

**Produces:**
```rust
pub enum Item { Chrome{tabs: Vec<String>}, VsCode{folder: PathBuf}, Document{app: String, path: PathBuf},
                Terminal{folder: PathBuf}, FileManager{folder: PathBuf}, App{app: String} }
pub struct Rect { pub x: i32, pub y: i32, pub w: i32, pub h: i32 }
pub struct Saved { pub item: Item, pub frame: Option<Rect> }
pub struct Group { pub id: String, pub name: String, pub close_others: bool, pub items: Vec<Saved> }
pub struct Store { pub groups: Vec<Group>, pub previous: HashMap<String, Group> }
impl Store {
    pub fn load(path: &Path) -> Result<Store, String>;       // missing file = empty store
    pub fn save(&self, path: &Path) -> Result<(), String>;   // write temp file, then rename
    pub fn upsert(&mut self, group: Group);                  // old version goes to `previous`
}
```

- [ ] Write the tests:
```rust
#[test] fn upsert_keeps_previous_version() {
    let mut s = Store::default();
    s.upsert(group("g1", "Old")); s.upsert(group("g1", "New"));
    assert_eq!(s.groups.len(), 1);
    assert_eq!(s.groups[0].name, "New");
    assert_eq!(s.previous["g1"].name, "Old");
}
#[test] fn corrupt_file_is_an_error_and_is_left_alone() {
    let p = temp_file("not json");
    assert!(Store::load(&p).is_err());
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "not json");
}
```
- [ ] Run `cargo test` in `app/src-tauri`; expect FAIL (types missing).
- [ ] Implement; run again; expect PASS.
- [ ] Commit: `feat: groups model and store`

### Task 2: Window matching

**Files:** Create `matching.rs`, `platform/mod.rs` (types only).

**Produces:**
```rust
pub struct WindowId(pub u64);
pub struct Window { pub id: WindowId, pub app: String, pub title: String,
                    pub document: Option<String>, pub frame: Rect, pub tabs: u32 }
pub struct ChromeWindow { pub id: i64, pub tabs: Vec<String>, pub frame: Rect, pub incognito: bool }
pub enum Match<T> { One(T), Missing, Ambiguous }
pub fn find_window(item: &Item, windows: &[Window]) -> Match<WindowId>;
pub fn find_chrome(tabs: &[String], windows: &[ChromeWindow]) -> Match<i64>;
```
Rules: documents match on the decoded `file://` path. VS Code matches the folder name in the title (split on `—` or ` - `). Chrome needs at least half of the saved tabs and a single best window; incognito is ignored.

- [ ] Write tests `same_folder_name_in_two_windows_is_ambiguous`, `encoded_document_path_matches` (`CC101%20CIS.pdf` matches `CC101 CIS.pdf`), `chrome_half_of_tabs_matches`, `chrome_tie_is_ambiguous`, `chrome_incognito_ignored`, each asserting the `Match` variant.
- [ ] Run `cargo test matching`; expect FAIL.
- [ ] Implement; expect PASS.
- [ ] Commit: `feat: window matching`

### Task 3: Open, close and status

**Files:** Create `switcher.rs`; extend `platform/mod.rs`.

**Produces:**
```rust
pub trait Platform {
    fn windows(&self) -> Result<Vec<Window>, String>;
    fn open(&self, item: &Item) -> Result<(), String>;
    fn wait_for(&self, item: &Item, timeout: Duration) -> Result<WindowId, String>;
    fn place(&self, id: WindowId, frame: Rect) -> Result<(), String>;
    fn close(&self, id: WindowId) -> Result<(), String>;   // polite; Err if still open after 10 s
    fn quit_if_no_windows(&self, app: &str);
}
pub trait Browser {
    fn windows(&self) -> Result<Vec<ChromeWindow>, String>;
    fn open(&self, tabs: &[String], frame: Option<Rect>) -> Result<i64, String>;
    fn close(&self, id: i64) -> Result<(), String>;
}
pub struct Session;  // group id -> owned WindowId / chrome id
pub struct Failure { pub item: usize, pub reason: String }
pub enum CloseDecision { Ask, KeepExtra, CloseAnyway }
pub enum CloseOutcome { Closed, NeedsDecision{extra_tabs: Vec<String>}, Failed(Vec<Failure>) }
pub enum Status { Open, Partly, Closed }
pub fn open_group(g: &Group, all: &[Group], s: &mut Session, p: &dyn Platform, b: &dyn Browser) -> Vec<Failure>;
pub fn close_group(g: &Group, s: &mut Session, p: &dyn Platform, b: &dyn Browser, d: CloseDecision) -> CloseOutcome;
pub fn status(g: &Group, s: &Session, p: &dyn Platform, b: &dyn Browser) -> Status;
```
The app holds `Session` in one `Mutex`, so switches run one at a time.

- [ ] Write fakes, then these tests:
  - `open_twice_opens_once`: fake open count equals item count after two calls.
  - `missing_path_fails_that_item_only`: one `Failure`, other items opened.
  - `browser_down_still_opens_apps`: failure reason contains `extension`.
  - `shared_window_stays_open`: a window owned by two open groups is not closed.
  - `extra_tab_needs_decision`: `Ask` returns `NeedsDecision`, nothing closed; `KeepExtra` leaves that Chrome window.
  - `multi_tab_app_window_is_not_closed`: `tabs == 2` yields `Failed`.
  - `ambiguous_window_is_never_closed`.
  - `close_others_closes_only_other_groups`: unowned windows stay; an extra-tab group stays open and is reported.
  - `app_without_windows_is_asked_to_quit`: `quit_if_no_windows` is called after the last close.
- [ ] Run `cargo test switcher`; expect FAIL.
- [ ] Implement; expect PASS.
- [ ] Commit: `feat: open and close groups`

### Task 4: Chrome extension and bridge

**Files:** Create `extension/manifest.json`, `extension/worker.js`, `chrome.rs`; modify `main.rs`.

**Consumes:** `Browser`, `ChromeWindow`.

**Produces:** `pub struct ChromeBridge; impl Browser for ChromeBridge`; `pub fn run_relay()`; `pub fn register_host() -> Result<(), String>`.

- Protocol: request `{"id":n,"cmd":"list"|"open"|"close",...}`, reply `{"id":n,"ok":bool,"data":...}`. Framing: 4-byte native-endian length, then JSON.
- Host name `org.workspacegroups.host`. Permissions: `tabs`, `nativeMessaging`. A `key` field fixes the extension ID, used in `allowed_origins`.
- `main.rs` enters relay mode when an argument starts with `chrome-extension://`; the relay pipes stdin/stdout to the app's local socket (Mac: mode 0600 in the app data folder; Windows: named pipe limited to the current user).
- `register_host` writes the host file on Mac to `~/Library/Application Support/Google/Chrome/NativeMessagingHosts/`, on Windows to the key `HKCU\Software\Google\Chrome\NativeMessagingHosts\org.workspacegroups.host`.

- [ ] Test `frame_round_trips`: decoding an encoded `{"id":1}` returns it; a length over 1 MB is an error. Run; expect FAIL.
- [ ] Implement framing, relay, bridge and `worker.js` (`chrome.windows.getAll({populate:true})`, `create`, `remove`; reconnect on disconnect). Run `cargo test chrome`; expect PASS.
- [ ] Manual: load `extension/` unpacked, run `npm run tauri dev`, list windows. Expect every tab of three Chrome windows.
- [ ] Commit: `feat: chrome bridge`

### Task 5: Mac windows and VS Code

**Files:** Create `platform/mac.rs`.

**Produces:** `pub struct Mac; impl Platform for Mac`; `pub fn has_permission() -> bool`.

- Windows come from the Accessibility API, as in `probe.swift`; empty `AXDocument` is `None`. `WindowId` indexes a table of held elements.
- VS Code opens with `<app bundle>/Contents/Resources/app/bin/code -n <folder>`.
- Close presses the window's close button. Quit uses a normal terminate request.

- [ ] Implement the trait for `VsCode` and `App`.
- [ ] Manual on macOS 27.2 and, when available, 27.3: open, place, close three project folders. Expect the right frames, no duplicates, and an unsaved file prompting to save. Record which permission setting was needed.
- [ ] Commit: `feat: mac windows and VS Code`

### Task 6: Tray, save screen and first pass mark

**Files:** Modify `main.rs`, `app/src/index.html`, `app/src/main.js`.

**Produces:** Tauri commands `list_groups`, `snapshot() -> Vec<Saved>`, `save_group(group: Group)`, `open_group(id)`, `close_group(id, decision)`.

- Menu bar/tray lists each group with its status, Retry for failures, and Close.
- Save screen: everything ticked, every Chrome tab listed, VS Code folder shown with a "Change" picker (default: walk up from the document path to the directory named in the title).
- Edit screen: rename, remove items, toggle "close the other groups", "Update from current windows".
- Missing permission or extension shows the step to fix it. A corrupt groups file is reported and saving is disabled.

- [ ] Implement commands and screens.
- [ ] Manual: save three groups (three VS Code projects, three Chrome windows); switch 20 times. **Stop here if fewer than 19 pass** and report what failed.
- [ ] Commit: `feat: tray and save screen`

### Task 7: Preview, Terminal, Finder

**Files:** Modify `platform/mac.rs`.

- Preview: `open -a Preview <path>`. Terminal: `open -a Terminal <folder>`, no commands run. Finder: `open <folder>`; read its folder through Automation and set `NSAppleEventsUsageDescription`.

- [ ] Implement `Document`, `Terminal`, `FileManager`.
- [ ] Manual: each saves, reopens once, closes; a two-tab Terminal window is reported, not closed.
- [ ] Commit: `feat: documents, terminal, finder`

### Task 8: Windows

**Files:** Create `platform/windows.rs`; modify `chrome.rs`.

**Produces:** `pub struct Win; impl Platform for Win`.

- Windows: `EnumWindows`; place: `SetWindowPos`; close: `WM_CLOSE`, never terminate the process.
- A window on another desktop (`IsWindowOnCurrentVirtualDesktop`) is reported.
- VS Code: `Code.cmd -n <folder>`. Terminal: `wt -w <name> -d <folder>`, folder set by the user. Explorer: `explorer <folder>`. Documents: default viewer, picked by the user.

- [ ] Implement, behind `#[cfg(windows)]`.
- [ ] `cargo test` on the user's Windows PC; expect PASS.
- [ ] Manual by the user: the three-group pass mark. Paste failures back.
- [ ] Commit: `feat: windows support`
