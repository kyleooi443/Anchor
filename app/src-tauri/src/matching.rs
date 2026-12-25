use crate::model::Item;
use crate::platform::{ChromeWindow, Window, WindowId};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Match<T> { One(T), Missing, Ambiguous }

impl<T> Match<T> {
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Match<U> {
        match self {
            Match::One(one) => Match::One(f(one)),
            Match::Missing => Match::Missing,
            Match::Ambiguous => Match::Ambiguous,
        }
    }
}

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

/// The name of the app that shows this item, as `Window::app` gives it.
pub fn app_of(item: &Item) -> &str {
    match item {
        Item::Chrome { .. } => "Google Chrome",
        Item::VsCode { .. } => "Code",
        Item::Terminal { .. } => "Terminal",
        Item::FileManager { .. } => "Finder",
        Item::Document { app, .. } | Item::App { app } => app,
    }
}

/// The folder or file an item shows. Empty if none was chosen.
pub fn folder_of(item: &Item) -> Option<&Path> {
    match item {
        Item::VsCode { folder } | Item::Terminal { folder } | Item::FileManager { folder } => Some(folder),
        Item::Document { path, .. } => Some(path),
        Item::Chrome { .. } | Item::App { .. } => None,
    }
}

/// What the user calls this item.
pub fn label(item: &Item) -> String {
    match item {
        Item::Chrome { .. } => "Browser tabs".into(),
        Item::App { app } => match app.as_str() {
            "Code" => "Visual Studio Code".into(),
            "Finder" if cfg!(windows) => "File Explorer".into(),
            _ => app.clone(),
        },
        other => folder_of(other).and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
    }
}

/// Whether the window's title names the folder this item was saved with.
pub fn titled(item: &Item, title: &str) -> bool {
    folder_of(item).and_then(Path::file_name).and_then(|n| n.to_str()).is_some_and(|name| title_names(title, name))
}

/// The apps whose windows can show these items. None if any app's could.
pub fn apps_of<'a>(items: &[&'a Item]) -> Option<Vec<&'a str>> {
    items.iter().map(|item| (!matches!(item, Item::Document { .. })).then(|| app_of(item))).collect()
}

// Titles look like "file — folder" (Mac) or "file - folder - Visual Studio Code"; the folder may contain " - ".
fn title_names(title: &str, name: &str) -> bool {
    title.match_indices(name).any(|(at, _)| {
        let (before, after) = (&title[..at], &title[at + name.len()..]);
        (before.is_empty() || before.ends_with(" — ") || before.ends_with(" - "))
            && (after.is_empty() || after.starts_with(" — ") || after.starts_with(" - "))
    })
}

/// The folder VS Code has open: the nearest parent of the document that the title names.
pub fn guess_folder(document: Option<&str>, title: &str) -> Option<PathBuf> {
    let file = PathBuf::from(file_path(document?)?);
    file.ancestors().skip(1)
        .find(|dir| dir.file_name().and_then(|n| n.to_str()).is_some_and(|n| title_names(title, n)))
        .map(Path::to_path_buf)
}

fn shows(window: &Window, path: &Path) -> bool {
    window.document.as_deref().and_then(file_path).is_some_and(|d| Path::new(&d) == path)
}

pub fn find_window(item: &Item, windows: &[Window]) -> Match<WindowId> {
    only(windows.iter().filter(|w| match item {
        Item::Chrome { .. } => false,
        Item::VsCode { folder } => w.app == "Code"
            && folder.file_name().and_then(|n| n.to_str()).is_some_and(|name| title_names(&w.title, name))
            // An open file under another folder of the same name rules this window out.
            && (certain(item, w) || guess_folder(w.document.as_deref(), &w.title).is_none()),
        Item::Document { path, .. } => shows(w, path),
        Item::Terminal { folder } => w.app == "Terminal" && shows(w, folder),
        Item::FileManager { folder } => w.app == "Finder" && shows(w, folder),
        Item::App { app } => &w.app == app,
    })
    .map(|w| w.id))
}

/// Whether a matching window is surely this item. Otherwise it may be the user's own: an app or a
/// terminal says nothing about who opened it, and a VS Code title gives only the folder's name.
pub fn certain(item: &Item, window: &Window) -> bool {
    match item {
        Item::VsCode { folder } => window.document.as_deref().and_then(file_path)
            .is_some_and(|file| Path::new(&file).starts_with(folder)),
        Item::Document { .. } | Item::FileManager { .. } | Item::Chrome { .. } => true,
        Item::Terminal { .. } | Item::App { .. } => false,
    }
}

/// The window that opening `item` produced. `before` holds the windows that were there already.
/// `settled` means enough time has passed that no new window means an old one was brought forward.
pub fn find_opened(item: &Item, windows: &[Window], before: &HashSet<WindowId>, settled: bool) -> Option<WindowId> {
    let fresh: Vec<Window> = windows.iter().filter(|w| !before.contains(&w.id)).cloned().collect();
    if let Match::One(id) = find_window(item, &fresh) {
        return Some(id);
    }
    if !settled {
        return None;
    }
    // A shell or a custom title can hide the folder; the one new window is still what was launched.
    if let Match::One(window) = only(fresh.iter().filter(|w| w.app == app_of(item))) {
        return Some(window.id);
    }
    match (find_window(item, windows), item) {
        (Match::One(id), _) => Some(id),
        (Match::Ambiguous, Item::App { app }) => windows.iter().find(|w| &w.app == app).map(|w| w.id),
        _ => None,
    }
}

// The part after '#' changes while using a page.
fn page(url: &str) -> &str { url.split('#').next().unwrap_or(url) }

fn site(url: &str) -> &str {
    match url.find("://") {
        Some(at) => url[at + 3..].find(['/', '?', '#']).map_or(url, |end| &url[..at + 3 + end]),
        None => url,
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct TabDiff { pub missing: Vec<String>, pub extra: Vec<String> }

/// Compares saved tabs with a window's. A tab that moved within its site is still that tab.
pub fn compare_tabs(saved: &[String], open: &[String]) -> TabDiff {
    let mut diff = TabDiff { missing: saved.to_vec(), extra: open.to_vec() };
    for same in [page as fn(&str) -> &str, site] {
        diff.extra.retain(|tab| match diff.missing.iter().position(|m| same(m) == same(tab)) {
            Some(at) => { diff.missing.remove(at); false }
            None => true,
        });
    }
    diff
}

/// The window with the most of the saved tabs; it must have more than half of them. They must also be
/// more than half of its own: a window with mostly other tabs is the user's, not the group's.
pub fn find_chrome(tabs: &[String], windows: &[ChromeWindow]) -> Match<i64> {
    let scored: Vec<(usize, i64)> = windows.iter()
        .filter(|w| !w.incognito)
        .filter(|w| w.tabs.iter().filter(|o| tabs.iter().any(|t| page(o) == page(t))).count() * 2 > w.tabs.len())
        .map(|w| (tabs.iter().filter(|t| w.tabs.iter().any(|o| page(o) == page(t))).count(), w.id))
        .filter(|(shared, _)| shared * 2 > tabs.len())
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
    fn a_document_may_be_open_in_any_app() {
        let (notes, finder) = (Item::App { app: "Notes".into() }, Item::FileManager { folder: "/u".into() });
        assert_eq!(apps_of(&[&notes, &finder]), Some(vec!["Notes", "Finder"]));
        let document = Item::Document { app: "Preview".into(), path: "/u/a.pdf".into() };
        assert_eq!(apps_of(&[&notes, &document]), None);
    }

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
    fn chrome_needs_more_than_half_of_the_tabs() {
        let w = [chrome(7, &["a", "b#x", "z"], false)];
        assert_eq!(find_chrome(&strings(&["a", "b#y", "c"]), &w), Match::One(7));
        // One shared page, such as mail, does not make two windows the same.
        assert_eq!(find_chrome(&strings(&["a", "y"]), &w), Match::Missing);
    }

    #[test]
    fn a_file_under_another_folder_of_the_same_name_is_no_match() {
        let w = [window(1, "Code", "x.rs — app", Some("file:///u/b/app/x.rs"))];
        assert_eq!(find_window(&Item::VsCode { folder: "/u/a/app".into() }, &w), Match::Missing);
        assert_eq!(find_window(&Item::VsCode { folder: "/u/b/app".into() }, &w), Match::One(WindowId(1)));
    }

    #[test]
    fn folder_names_may_contain_the_separator() {
        let w = [window(1, "Code", "x.rs — my - app", None)];
        assert_eq!(find_window(&Item::VsCode { folder: "/u/my - app".into() }, &w), Match::One(WindowId(1)));
        assert_eq!(find_window(&Item::VsCode { folder: "/u/my".into() }, &[window(1, "Code", "mythical", None)]), Match::Missing);
    }

    #[test]
    fn folder_is_the_parent_named_in_the_title() {
        assert_eq!(guess_folder(Some("file:///u/my%20app/src/main.rs"), "main.rs — my app"), Some("/u/my app".into()));
        assert_eq!(guess_folder(Some("file:///u/app/x/app/a.rs"), "a.rs - app - Visual Studio Code"), Some("/u/app/x/app".into()));
        assert_eq!(guess_folder(None, "a — app"), None);
        assert_eq!(guess_folder(Some("file:///u/app/a.rs"), "Welcome"), None);
        assert_eq!(guess_folder(Some("file:///u/x/notes"), "notes"), None); // the file's own name
    }

    #[test]
    fn an_opened_window_is_a_new_one_before_an_old_one() {
        let item = Item::VsCode { folder: "/u/a/app".into() };
        let old = window(1, "Code", "app", None);
        let before = HashSet::from([WindowId(1)]);
        // The old window could be another folder of the same name, so wait first.
        assert_eq!(find_opened(&item, std::slice::from_ref(&old), &before, false), None);
        assert_eq!(find_opened(&item, std::slice::from_ref(&old), &before, true), Some(WindowId(1)));
        let both = [old, window(2, "Code", "app", None)];
        assert_eq!(find_opened(&item, &both, &before, false), Some(WindowId(2)));
    }

    #[test]
    fn a_launched_terminal_that_changed_folder_is_still_found() {
        let w = [window(2, "Terminal", "zsh", Some("file:///elsewhere/"))];
        let item = Item::Terminal { folder: "/u/a".into() };
        assert_eq!(find_opened(&item, &w, &HashSet::new(), false), None);
        assert_eq!(find_opened(&item, &w, &HashSet::new(), true), Some(WindowId(2)));
    }

    #[test]
    fn moving_within_a_site_is_not_a_new_tab() {
        let diff = compare_tabs(&strings(&["https://m.com/u#inbox", "https://d.com/1"]),
            &strings(&["https://m.com/u#sent", "https://d.com/2", "https://new.com/"]));
        assert_eq!(diff, TabDiff { missing: vec![], extra: strings(&["https://new.com/"]) });
        // A second tab of the same site is new.
        assert_eq!(compare_tabs(&strings(&["https://d.com/1"]), &strings(&["https://d.com/2", "https://d.com/1"])).extra,
            strings(&["https://d.com/2"]));
        assert_eq!(compare_tabs(&strings(&["a", "b"]), &strings(&["a"])).missing, strings(&["b"]));
    }

    #[test]
    fn chrome_under_half_is_missing() {
        let w = [chrome(7, &["a"], false)];
        assert_eq!(find_chrome(&strings(&["a", "b", "c"]), &w), Match::Missing);
    }

    #[test]
    fn a_window_with_mostly_other_tabs_is_missing() {
        let big = chrome(7, &["mail", "b", "c", "d"], false);
        assert_eq!(find_chrome(&strings(&["mail"]), std::slice::from_ref(&big)), Match::Missing);
        assert_eq!(find_chrome(&strings(&["mail"]), &[big, chrome(8, &["mail"], false)]), Match::One(8));
        // Half is not more than half, and one page saved twice still counts once in the window.
        assert_eq!(find_chrome(&strings(&["a"]), &[chrome(7, &["a", "b"], false)]), Match::Missing);
        assert_eq!(find_chrome(&strings(&["a", "a"]), &[chrome(7, &["a", "b", "c"], false)]), Match::Missing);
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
