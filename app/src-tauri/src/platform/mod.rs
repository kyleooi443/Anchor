use crate::model::{Item, Rect};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
    fn open(&self, item: &Item) -> Result<(), String>;
    fn wait_for(&self, item: &Item, timeout: Duration) -> Result<WindowId, String>;
    fn place(&self, id: WindowId, frame: Rect) -> Result<(), String>;
    /// Polite close. Err if the window is still open after 10 s.
    fn close(&self, id: WindowId) -> Result<(), String>;
    fn quit_if_no_windows(&self, app: &str);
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
