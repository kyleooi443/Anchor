use crate::matching::{find_chrome, find_window, Match};
use crate::model::{Group, Item, Saved};
use crate::platform::{Browser, ChromeWindow, Platform, Window, WindowId};
use std::collections::HashMap;
use std::time::Duration;

const OPEN_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Handle { App(WindowId), Chrome(i64) }

/// Which windows each open group uses. Keyed by group id; items are stored so edits don't shift them.
#[derive(Default)]
pub struct Session(HashMap<String, Vec<(Item, Handle)>>);

#[derive(Debug, PartialEq)]
pub struct Failure { pub item: usize, pub reason: String }

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CloseDecision { Ask, KeepExtra, CloseAnyway }

#[derive(Debug, PartialEq)]
pub enum CloseOutcome { Closed, NeedsDecision { extra_tabs: Vec<String> }, Failed(Vec<Failure>) }

#[derive(Debug, PartialEq)]
pub enum Status { Open, Partly, Closed }

struct Screen { apps: Vec<Window>, chrome: Result<Vec<ChromeWindow>, String> }

fn screen(p: &dyn Platform, b: &dyn Browser) -> Result<Screen, String> {
    Ok(Screen { apps: p.windows()?, chrome: b.windows() })
}

/// The window showing this item: the one remembered if it still exists, else a match.
fn resolve(item: &Item, group: &str, s: &Session, screen: &Screen) -> Match<Handle> {
    let known = s.0.get(group).and_then(|v| v.iter().find(|(i, _)| i == item)).map(|(_, h)| *h);
    let alive = |h: &Handle| match h {
        Handle::App(id) => screen.apps.iter().any(|w| w.id == *id),
        Handle::Chrome(id) => screen.chrome.as_ref().is_ok_and(|c| c.iter().any(|w| w.id == *id)),
    };
    if let Some(h) = known.filter(|h| alive(h)) {
        return Match::One(h);
    }
    match (item, &screen.chrome) {
        (Item::Chrome { tabs }, Ok(chrome)) => match find_chrome(tabs, chrome) {
            Match::One(id) => Match::One(Handle::Chrome(id)),
            Match::Missing => Match::Missing,
            Match::Ambiguous => Match::Ambiguous,
        },
        (Item::Chrome { .. }, Err(_)) => Match::Missing,
        _ => match find_window(item, &screen.apps) {
            Match::One(id) => Match::One(Handle::App(id)),
            Match::Missing => Match::Missing,
            Match::Ambiguous => Match::Ambiguous,
        },
    }
}

fn missing_path(item: &Item) -> Option<&std::path::Path> {
    let path = match item {
        Item::VsCode { folder } | Item::Terminal { folder } | Item::FileManager { folder } => folder,
        Item::Document { path, .. } => path,
        Item::Chrome { .. } | Item::App { .. } => return None,
    };
    (!path.exists()).then_some(path.as_path())
}

/// Ok(None): already there but not ours to remember.
fn open_item(saved: &Saved, group: &str, s: &Session, p: &dyn Platform, b: &dyn Browser) -> Result<Option<Handle>, String> {
    if let Some(path) = missing_path(&saved.item) {
        return Err(format!("not found: {}", path.display()));
    }
    let screen = screen(p, b)?;
    if let (Item::Chrome { .. }, Err(e)) = (&saved.item, &screen.chrome) {
        return Err(format!("Chrome extension not reachable: {e}"));
    }
    let handle = match resolve(&saved.item, group, s, &screen) {
        Match::One(handle) => handle,
        Match::Ambiguous if matches!(saved.item, Item::App { .. }) => return Ok(None),
        Match::Ambiguous => return Err("several windows match; left as they are".into()),
        Match::Missing => match &saved.item {
            // Chrome places its own window.
            Item::Chrome { tabs } => return b.open(tabs, saved.frame).map(|id| Some(Handle::Chrome(id))),
            item => {
                p.open(item)?;
                Handle::App(p.wait_for(item, OPEN_TIMEOUT)?)
            }
        },
    };
    if let (Handle::App(id), Some(frame)) = (handle, saved.frame) {
        p.place(id, frame)?;
    }
    Ok(Some(handle))
}

pub fn open_group(g: &Group, all: &[Group], s: &mut Session, p: &dyn Platform, b: &dyn Browser) -> Vec<Failure> {
    let mut failures = Vec::new();
    for (index, saved) in g.items.iter().enumerate() {
        match open_item(saved, &g.id, s, p, b) {
            Ok(Some(handle)) => {
                let owned = s.0.entry(g.id.clone()).or_default();
                owned.retain(|(item, _)| item != &saved.item);
                owned.push((saved.item.clone(), handle));
            }
            Ok(None) => {}
            Err(reason) => failures.push(Failure { item: index, reason }),
        }
    }
    // After opening, so windows this group shares with the others are kept.
    if g.close_others {
        for other in all.iter().filter(|o| o.id != g.id) {
            if !s.0.contains_key(&other.id) {
                continue;
            }
            let why = match close_group(other, s, p, b, CloseDecision::Ask) {
                CloseOutcome::Closed => continue,
                CloseOutcome::NeedsDecision { .. } => "it has new tabs".to_string(),
                CloseOutcome::Failed(f) => f.into_iter().map(|f| f.reason).collect::<Vec<_>>().join("; "),
            };
            failures.push(Failure { item: 0, reason: format!("{} stays open: {why}", other.name) });
        }
    }
    failures
}

pub fn close_group(g: &Group, s: &mut Session, p: &dyn Platform, b: &dyn Browser, d: CloseDecision) -> CloseOutcome {
    let screen = match screen(p, b) {
        Ok(screen) => screen,
        Err(reason) => return CloseOutcome::Failed(vec![Failure { item: 0, reason }]),
    };
    let mut failures = Vec::new();
    let mut targets = Vec::new();
    let mut extra_tabs = Vec::new();
    for (index, saved) in g.items.iter().enumerate() {
        let fail = |reason: String| Failure { item: index, reason };
        if let (Item::Chrome { .. }, Err(e)) = (&saved.item, &screen.chrome) {
            failures.push(fail(format!("Chrome extension not reachable: {e}")));
            continue;
        }
        let handle = match resolve(&saved.item, &g.id, s, &screen) {
            Match::One(handle) => handle,
            Match::Missing => continue,
            Match::Ambiguous => {
                failures.push(fail("several windows match; not closed".into()));
                continue;
            }
        };
        let shared = s.0.iter().any(|(id, owned)| id != &g.id && owned.iter().any(|(_, h)| *h == handle));
        if shared {
            continue;
        }
        match (&saved.item, handle) {
            (Item::Chrome { tabs }, Handle::Chrome(id)) => {
                let extra: Vec<String> = screen.chrome.iter().flatten().filter(|w| w.id == id)
                    .flat_map(|w| w.tabs.iter().filter(|t| !tabs.contains(t)).cloned()).collect();
                if !extra.is_empty() && d == CloseDecision::KeepExtra {
                    continue;
                }
                extra_tabs.extend(extra);
            }
            (_, Handle::App(id)) => {
                if screen.apps.iter().any(|w| w.id == id && w.tabs > 1) {
                    failures.push(fail("window has other tabs; not closed".into()));
                    continue;
                }
            }
            _ => {}
        }
        targets.push((index, handle));
    }
    if d == CloseDecision::Ask && !extra_tabs.is_empty() {
        return CloseOutcome::NeedsDecision { extra_tabs };
    }
    let mut apps: Vec<String> = Vec::new();
    for (index, handle) in targets {
        let (result, app) = match handle {
            Handle::App(id) => (p.close(id), screen.apps.iter().find(|w| w.id == id).map(|w| w.app.clone())),
            Handle::Chrome(id) => (b.close(id), Some("Google Chrome".to_string())),
        };
        match result {
            Ok(()) => apps.extend(app.filter(|a| !apps.contains(a))),
            Err(reason) => failures.push(Failure { item: index, reason }),
        }
    }
    for app in &apps {
        p.quit_if_no_windows(app);
    }
    if failures.is_empty() {
        s.0.remove(&g.id);
        CloseOutcome::Closed
    } else {
        CloseOutcome::Failed(failures)
    }
}

pub fn status(g: &Group, s: &Session, p: &dyn Platform, b: &dyn Browser) -> Status {
    let Ok(screen) = screen(p, b) else { return Status::Closed };
    let present = g.items.iter()
        .filter(|saved| resolve(&saved.item, &g.id, s, &screen) != Match::Missing)
        .count();
    match present {
        0 => Status::Closed,
        n if n == g.items.len() => Status::Open,
        _ => Status::Partly,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Group, Item, Rect, Saved};
    use crate::platform::{Browser, ChromeWindow, Platform, Window, WindowId};
    use std::cell::{Cell, RefCell};
    use std::time::Duration;

    #[derive(Default)]
    struct Fake {
        windows: RefCell<Vec<Window>>,
        chrome: RefCell<Vec<ChromeWindow>>,
        next: Cell<u64>,
        opened: Cell<usize>,
        quit: RefCell<Vec<String>>,
        browser_down: bool,
    }

    impl Fake {
        fn id(&self) -> u64 { self.next.set(self.next.get() + 1); 100 + self.next.get() }
        fn add(&self, app: &str, tabs: u32) -> WindowId {
            let id = WindowId(self.id());
            self.windows.borrow_mut().push(Window { id, app: app.into(), title: String::new(),
                document: None, frame: Rect::default(), tabs });
            id
        }
        fn has(&self, app: &str) -> bool { self.windows.borrow().iter().any(|w| w.app == app) }
    }

    impl Platform for Fake {
        fn windows(&self) -> Result<Vec<Window>, String> { Ok(self.windows.borrow().clone()) }
        fn open(&self, item: &Item) -> Result<(), String> {
            self.opened.set(self.opened.get() + 1);
            match item {
                Item::App { app } => { self.add(app, 1); }
                Item::VsCode { folder } => {
                    let id = self.add("Code", 1);
                    let name = folder.file_name().unwrap().to_str().unwrap().to_string();
                    self.windows.borrow_mut().iter_mut().find(|w| w.id == id).unwrap().title = name;
                }
                _ => return Err("not faked".into()),
            }
            Ok(())
        }
        fn wait_for(&self, _: &Item, _: Duration) -> Result<WindowId, String> {
            Ok(self.windows.borrow().last().unwrap().id)
        }
        fn place(&self, _: WindowId, _: Rect) -> Result<(), String> { Ok(()) }
        fn close(&self, id: WindowId) -> Result<(), String> {
            self.windows.borrow_mut().retain(|w| w.id != id);
            Ok(())
        }
        fn quit_if_no_windows(&self, app: &str) { self.quit.borrow_mut().push(app.into()); }
    }

    impl Browser for Fake {
        fn windows(&self) -> Result<Vec<ChromeWindow>, String> {
            if self.browser_down { return Err("not connected".into()); }
            Ok(self.chrome.borrow().clone())
        }
        fn open(&self, tabs: &[String], _: Option<Rect>) -> Result<i64, String> {
            self.opened.set(self.opened.get() + 1);
            let id = self.id() as i64;
            self.chrome.borrow_mut().push(ChromeWindow { id, tabs: tabs.to_vec(), frame: Rect::default(), incognito: false });
            Ok(id)
        }
        fn close(&self, id: i64) -> Result<(), String> {
            self.chrome.borrow_mut().retain(|w| w.id != id);
            Ok(())
        }
    }

    fn group(id: &str, items: Vec<Item>) -> Group {
        Group { id: id.into(), name: id.into(), close_others: false,
                items: items.into_iter().map(|item| Saved { item, frame: None }).collect() }
    }
    fn app(name: &str) -> Item { Item::App { app: name.into() } }
    fn chrome() -> Item { Item::Chrome { tabs: vec!["a".into()] } }
    fn open(g: &Group, s: &mut Session, f: &Fake) -> Vec<Failure> { open_group(g, std::slice::from_ref(g), s, f, f) }
    fn close(g: &Group, s: &mut Session, f: &Fake, d: CloseDecision) -> CloseOutcome { close_group(g, s, f, f, d) }

    #[test]
    fn open_twice_opens_once() {
        let (f, mut s) = (Fake::default(), Session::default());
        let g = group("g", vec![app("Notes"), chrome()]);
        open(&g, &mut s, &f);
        open(&g, &mut s, &f);
        assert_eq!(f.opened.get(), 2);
        assert_eq!(status(&g, &s, &f, &f), Status::Open);
    }

    #[test]
    fn missing_path_fails_that_item_only() {
        let (f, mut s) = (Fake::default(), Session::default());
        let g = group("g", vec![Item::VsCode { folder: "/no/such/folder".into() }, app("Notes")]);
        let failures = open(&g, &mut s, &f);
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].item, 0);
        assert_eq!(f.opened.get(), 1);
        assert_eq!(status(&g, &s, &f, &f), Status::Partly);
    }

    #[test]
    fn browser_down_still_opens_apps() {
        let f = Fake { browser_down: true, ..Default::default() };
        let failures = open(&group("g", vec![chrome(), app("Notes")]), &mut Session::default(), &f);
        assert!(failures.len() == 1 && failures[0].reason.contains("extension"));
        assert!(f.has("Notes"));
    }

    #[test]
    fn shared_window_stays_open() {
        let (f, mut s) = (Fake::default(), Session::default());
        let (a, b) = (group("a", vec![app("Notes")]), group("b", vec![app("Notes")]));
        open(&a, &mut s, &f);
        open(&b, &mut s, &f);
        assert_eq!(close(&a, &mut s, &f, CloseDecision::Ask), CloseOutcome::Closed);
        assert!(f.has("Notes"));
    }

    #[test]
    fn extra_tab_needs_decision() {
        let (f, mut s) = (Fake::default(), Session::default());
        let g = group("g", vec![app("Notes"), chrome()]);
        open(&g, &mut s, &f);
        f.chrome.borrow_mut()[0].tabs.push("new".into());
        assert_eq!(close(&g, &mut s, &f, CloseDecision::Ask),
                   CloseOutcome::NeedsDecision { extra_tabs: vec!["new".into()] });
        assert!(f.has("Notes"));
        assert_eq!(close(&g, &mut s, &f, CloseDecision::KeepExtra), CloseOutcome::Closed);
        assert_eq!(f.chrome.borrow().len(), 1);
        assert!(!f.has("Notes"));
    }

    #[test]
    fn multi_tab_app_window_is_not_closed() {
        let f = Fake::default();
        f.add("Notes", 2);
        let out = close(&group("g", vec![app("Notes")]), &mut Session::default(), &f, CloseDecision::CloseAnyway);
        assert!(matches!(out, CloseOutcome::Failed(_)));
        assert!(f.has("Notes"));
    }

    #[test]
    fn ambiguous_window_is_never_closed() {
        let f = Fake::default();
        f.add("Notes", 1);
        f.add("Notes", 1);
        let out = close(&group("g", vec![app("Notes")]), &mut Session::default(), &f, CloseDecision::CloseAnyway);
        assert!(matches!(out, CloseOutcome::Failed(_)));
        assert_eq!(f.windows.borrow().len(), 2);
    }

    #[test]
    fn close_others_closes_only_other_groups() {
        let (f, mut s) = (Fake::default(), Session::default());
        f.add("Mine", 1);
        let a = group("a", vec![app("Notes")]);
        let extra = group("e", vec![chrome()]);
        let mut b = group("b", vec![app("Maps")]);
        b.close_others = true;
        open(&a, &mut s, &f);
        open(&extra, &mut s, &f);
        f.chrome.borrow_mut()[0].tabs.push("new".into());
        let failures = open_group(&b, &[a, extra, b.clone()], &mut s, &f, &f);
        assert!(!f.has("Notes"));
        assert!(f.has("Mine") && f.has("Maps"));
        assert_eq!(f.chrome.borrow().len(), 1);
        assert!(failures.len() == 1 && failures[0].reason.contains("e stays open"));
    }

    #[test]
    fn app_without_windows_is_asked_to_quit() {
        let (f, mut s) = (Fake::default(), Session::default());
        let g = group("g", vec![app("Notes")]);
        open(&g, &mut s, &f);
        close(&g, &mut s, &f, CloseDecision::Ask);
        assert_eq!(*f.quit.borrow(), vec!["Notes".to_string()]);
    }
}
