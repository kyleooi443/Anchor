use crate::model::Item;
use crate::platform::{ChromeWindow, Window, WindowId};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Match<T> { One(T), Missing, Ambiguous }

fn only<T>(mut found: impl Iterator<Item = T>) -> Match<T> {
    match (found.next(), found.next()) {
        (None, _) => Match::Missing,
        (Some(one), None) => Match::One(one),
        _ => Match::Ambiguous,
    }
}

// "file:///u/a%20b/" -> "/u/a b/"
pub fn file_path(url: &str) -> Option<String> {
    let encoded = url.strip_prefix("file://")?.as_bytes();
    let mut out = Vec::with_capacity(encoded.len());
    let mut i = 0;
    while i < encoded.len() {
        let hex = (encoded[i] == b'%')
            .then(|| encoded.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match hex {
            Some(byte) => { out.push(byte); i += 3; }
            None => { out.push(encoded[i]); i += 1; }
        }
    }
    String::from_utf8(out).ok()
}

pub fn find_window(item: &Item, windows: &[Window]) -> Match<WindowId> {
    let shows = |w: &Window, path: &Path| {
        w.document.as_deref().and_then(file_path).is_some_and(|d| Path::new(&d) == path)
    };
    only(windows.iter().filter(|w| match item {
        Item::Chrome { .. } => false,
        Item::VsCode { folder } => {
            let Some(name) = folder.file_name().and_then(|n| n.to_str()) else { return false };
            w.app == "Code" && w.title.split(" — ").flat_map(|p| p.split(" - ")).any(|p| p == name)
        }
        Item::Document { path, .. } => shows(w, path),
        Item::Terminal { folder } => w.app == "Terminal" && shows(w, folder),
        Item::FileManager { folder } => w.app == "Finder" && shows(w, folder),
        Item::App { app } => &w.app == app,
    })
    .map(|w| w.id))
}

pub fn find_chrome(tabs: &[String], windows: &[ChromeWindow]) -> Match<i64> {
    let scored: Vec<(usize, i64)> = windows.iter()
        .filter(|w| !w.incognito)
        .map(|w| (tabs.iter().filter(|t| w.tabs.contains(t)).count(), w.id))
        .filter(|(shared, _)| *shared > 0 && shared * 2 >= tabs.len())
        .collect();
    let best = scored.iter().map(|(shared, _)| *shared).max();
    only(scored.iter().filter(|(shared, _)| Some(*shared) == best).map(|(_, id)| *id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Item, Rect};
    use crate::platform::{ChromeWindow, Window, WindowId};

    fn window(id: u64, app: &str, title: &str, document: Option<&str>) -> Window {
        Window { id: WindowId(id), app: app.into(), title: title.into(),
                 document: document.map(Into::into), frame: Rect::default(), tabs: 1 }
    }
    fn chrome(id: i64, tabs: &[&str], incognito: bool) -> ChromeWindow {
        ChromeWindow { id, tabs: strings(tabs), frame: Rect::default(), incognito }
    }
    fn strings(v: &[&str]) -> Vec<String> { v.iter().map(|s| s.to_string()).collect() }

    #[test]
    fn same_folder_name_in_two_windows_is_ambiguous() {
        let w = [window(1, "Code", "a.rs — app", None), window(2, "Code", "b.rs — app", None)];
        let item = Item::VsCode { folder: "/u/a/app".into() };
        assert_eq!(find_window(&item, &w), Match::Ambiguous);
    }

    #[test]
    fn vscode_matches_windows_style_title() {
        let w = [window(1, "Code", "main.rs - app - Visual Studio Code", None)];
        let item = Item::VsCode { folder: "/u/a/app".into() };
        assert_eq!(find_window(&item, &w), Match::One(WindowId(1)));
    }

    #[test]
    fn encoded_document_path_matches() {
        let w = [window(1, "Preview", "x", Some("file:///u/CC101%20CIS.pdf"))];
        let item = Item::Document { app: "Preview".into(), path: "/u/CC101 CIS.pdf".into() };
        assert_eq!(find_window(&item, &w), Match::One(WindowId(1)));
    }

    #[test]
    fn folder_with_trailing_slash_matches_terminal() {
        let w = [window(1, "Terminal", "x", Some("file:///u/code/"))];
        let item = Item::Terminal { folder: "/u/code".into() };
        assert_eq!(find_window(&item, &w), Match::One(WindowId(1)));
    }

    #[test]
    fn chrome_half_of_tabs_matches() {
        let w = [chrome(7, &["a", "z"], false)];
        assert_eq!(find_chrome(&strings(&["a", "b"]), &w), Match::One(7));
    }

    #[test]
    fn chrome_under_half_is_missing() {
        let w = [chrome(7, &["a"], false)];
        assert_eq!(find_chrome(&strings(&["a", "b", "c"]), &w), Match::Missing);
    }

    #[test]
    fn chrome_tie_is_ambiguous() {
        let w = [chrome(1, &["a"], false), chrome(2, &["a"], false)];
        assert_eq!(find_chrome(&strings(&["a"]), &w), Match::Ambiguous);
    }

    #[test]
    fn chrome_incognito_ignored() {
        let w = [chrome(1, &["a"], true)];
        assert_eq!(find_chrome(&strings(&["a"]), &w), Match::Missing);
    }
}
