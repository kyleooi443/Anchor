use crate::model::Rect;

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

#[derive(Clone, Debug)]
pub struct ChromeWindow { pub id: i64, pub tabs: Vec<String>, pub frame: Rect, pub incognito: bool }
