use crate::model::{Item, Rect};
use std::collections::HashSet;
use std::time::Duration;

/// After this long without a new window, opening an item has only brought an old one forward.
pub const SETTLE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct WindowId(pub u64);

#[derive(Clone, Debug)]
pub struct Window {
    pub id: WindowId,
    pub app: String,
    pub title: String,
    pub document: Option<String>,
    pub frame: Rect,
    pub tabs: u32,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct ChromeWindow { pub id: i64, pub tabs: Vec<String>, pub frame: Rect, pub incognito: bool }

pub trait Platform {
    fn windows(&self) -> Result<Vec<Window>, String>;
    /// At least the windows that can show these items. Asking fewer apps is faster: a busy one answers late.
    fn windows_for(&self, _items: &[&Item]) -> Result<Vec<Window>, String> { self.windows() }
    fn open(&self, item: &Item) -> Result<(), String>;
    /// Waits for the window that `open` produced. `before` holds the windows that were there already.
    fn wait_for(&self, item: &Item, before: &HashSet<WindowId>, timeout: Duration) -> Result<WindowId, String>;
    fn place(&self, id: WindowId, frame: Rect) -> Result<(), String>;
    /// Polite close. Err if the window is still open after 10 s.
    fn close(&self, id: WindowId) -> Result<(), String>;
    fn quit_if_no_windows(&self, app: &str);
    /// Apps that did not answer during the last `windows` or `windows_for` call, so their windows are unknown.
    fn unresponsive(&self) -> Vec<String> { Vec::new() }
}

pub trait Browser {
    fn windows(&self) -> Result<Vec<ChromeWindow>, String>;
    fn open(&self, tabs: &[String], frame: Option<Rect>) -> Result<i64, String>;
    fn close(&self, id: i64) -> Result<(), String>;
}

#[cfg(target_os = "macos")]
pub mod mac;

// Also built for tests so the pure parts are checked on Mac.
#[cfg(any(windows, test))]
pub mod windows;
