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

/// What one look at the screen found.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    pub windows: Vec<Window>,
    /// Apps that did not answer, so their windows are unknown.
    pub stuck: Vec<String>,
    /// Apps that run, with or without a window here. Empty where only windows can tell.
    pub running: Vec<String>,
    /// Apps that run and may have no window, such as those in the Windows tray. Anchor can show them, not quit them.
    pub background: Vec<String>,
}

pub trait Platform {
    fn windows(&self) -> Result<Seen, String>;
    /// At least the windows that can show these items. Asking fewer apps is faster: a busy one answers late.
    fn windows_for(&self, _items: &[&Item]) -> Result<Seen, String> { self.windows() }
    fn open(&self, item: &Item) -> Result<(), String>;
    /// Looks once for the window that `open` produced. `before` holds the windows that were there already.
    /// `settled` means it has had enough time to appear as a new window.
    fn find_opened(&self, item: &Item, before: &HashSet<WindowId>, settled: bool) -> Result<Option<WindowId>, String> {
        Ok(crate::matching::find_opened(item, &self.windows_for(&[item])?.windows, before, settled))
    }
    fn place(&self, id: WindowId, frame: Rect) -> Result<(), String>;
    /// Asks politely and does not wait: the app may ask the user to save first.
    fn close(&self, id: WindowId) -> Result<(), String>;
    /// Also true if its app does not answer: that is no proof that it closed.
    fn is_open(&self, id: WindowId) -> bool;
    /// True if the app was asked to quit.
    fn quit_if_no_windows(&self, app: &str) -> bool;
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
