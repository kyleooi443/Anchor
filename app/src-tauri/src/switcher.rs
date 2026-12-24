use crate::matching::{app_of, certain, compare_tabs, find_chrome, find_window, Match};
use crate::model::{Group, Item, Saved};
use crate::platform::{Browser, ChromeWindow, Platform, Window, WindowId};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
const CHROME_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 20 });
/// Their tabs are not saved, so closing one of their windows would lose them.
const OTHER_BROWSERS: [&str; 12] = ["Safari", "Firefox", "firefox", "Microsoft Edge", "msedge", "Arc",
    "Brave Browser", "brave", "Opera", "opera", "Vivaldi", "vivaldi"];

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Handle { App(WindowId), Chrome(i64) }

/// Which groups are open, and which windows each one uses. A window is only ever closed on this
/// evidence, or because it surely shows a saved item.
#[derive(Default)]
pub struct Session {
    /// By group id. Items are stored rather than positions, so edits do not shift them.
    open: HashMap<String, Vec<(Item, Handle)>>,
    /// Items of groups that were open when the app last ran, still to be found on screen.
    restored: HashMap<String, Vec<Item>>,
}

impl Session {
    pub fn restore(ids: &[String], groups: &[Group]) -> Session {
        let mut s = Session::default();
        for g in groups.iter().filter(|g| ids.contains(&g.id)) {
            s.open.insert(g.id.clone(), vec![]);
            s.restored.insert(g.id.clone(), g.items.iter().map(|i| i.item.clone()).collect());
        }
        s
    }

    pub fn open_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.open.keys().cloned().collect();
        ids.sort();
        ids
    }

    pub fn is_open(&self, group: &str) -> bool { self.open.contains_key(group) }

    /// The open groups that use this window.
    pub fn owners(&self, handle: Handle) -> Vec<&str> {
        self.open.iter().filter(|(_, v)| v.iter().any(|(_, h)| *h == handle)).map(|(id, _)| id.as_str()).collect()
    }

    pub fn own(&mut self, group: &str, item: &Item, handle: Handle) {
        let owned = self.open.entry(group.into()).or_default();
        owned.retain(|(i, _)| i != item);
        owned.push((item.clone(), handle));
    }

    /// Follows an edit: windows of items no longer saved stop belonging to the group.
    pub fn keep_only(&mut self, group: &Group) {
        if let Some(owned) = self.open.get_mut(&group.id) {
            owned.retain(|(item, _)| group.items.iter().any(|s| &s.item == item));
        }
        self.restored.remove(&group.id);
    }

    pub fn forget(&mut self, group: &str) {
        self.open.remove(group);
        self.restored.remove(group);
    }

    pub fn known(&self, group: &str, item: &Item) -> Option<Handle> {
        self.open.get(group)?.iter().find(|(i, _)| i == item).map(|(_, h)| *h)
    }

    /// Used for another saved item, by this group or any other.
    fn taken(&self, handle: Handle, item: &Item) -> bool {
        self.open.values().flatten().any(|(i, h)| *h == handle && i != item)
    }

    /// Looks once for the windows of groups that were open when the app last ran.
    fn settle(&mut self, screen: &Screen) {
        let mut ids: Vec<String> = self.restored.keys().cloned().collect();
        ids.sort();
        for id in ids {
            let items = self.restored.remove(&id).unwrap_or_default();
            let mut waiting = Vec::new();
            for item in items {
                if screen.unknown(&item).is_some() {
                    waiting.push(item);
                } else if let Match::One(Found { handle, sure: true, .. }) = resolve(&item, &id, self, screen) {
                    self.own(&id, &item, handle);
                }
            }
            if !waiting.is_empty() {
                self.restored.insert(id, waiting);
            } else if self.open.get(&id).is_some_and(Vec::is_empty) {
                self.open.remove(&id);
            }
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct Failure { pub item: usize, pub reason: String }

#[derive(Clone, Debug, PartialEq)]
pub enum CloseDecision {
    Ask,
    KeepExtra,
    /// Close, losing exactly these tabs. Others that appeared since are asked about again.
    CloseAnyway(Vec<String>),
}

#[derive(Debug, PartialEq)]
pub enum CloseOutcome { Closed, NeedsDecision { extra_tabs: Vec<String> }, Failed(Vec<Failure>) }

#[derive(Debug, PartialEq)]
pub enum Status { Open, Partly, Closed, Unknown }

struct Screen { apps: Vec<Window>, chrome: Result<Vec<ChromeWindow>, String>, stuck: Vec<String> }

impl Screen {
    fn read(p: &dyn Platform, b: &dyn Browser) -> Result<Screen, String> {
        let apps = p.windows()?;
        Ok(Screen { apps, chrome: b.windows(), stuck: p.unresponsive() })
    }

    /// Reads only what these items need. Groups still to be found again need everything.
    fn read_for(items: &[&Item], s: &Session, p: &dyn Platform, b: &dyn Browser) -> Result<Screen, String> {
        if !s.restored.is_empty() {
            return Screen::read(p, b);
        }
        let apps = p.windows_for(items)?;
        let chrome = if items.iter().any(|i| matches!(i, Item::Chrome { .. })) { b.windows() } else { Ok(vec![]) };
        Ok(Screen { apps, chrome, stuck: p.unresponsive() })
    }

    /// Why this item's windows cannot be seen right now.
    fn unknown(&self, item: &Item) -> Option<String> {
        match (item, &self.chrome) {
            (Item::Chrome { .. }, Err(e)) => Some(format!("Chrome cannot be read: {e}")),
            (Item::Chrome { .. }, Ok(_)) => None,
            _ => self.stuck.iter().any(|a| a == app_of(item)).then(|| format!("{} is not responding", app_of(item))),
        }
    }

    fn has(&self, handle: Handle) -> bool {
        match handle {
            Handle::App(id) => self.apps.iter().any(|w| w.id == id),
            Handle::Chrome(id) => self.chrome.as_ref().is_ok_and(|c| c.iter().any(|w| w.id == id)),
        }
    }

    fn tabs(&self, handle: Handle) -> &[String] {
        let Handle::Chrome(id) = handle else { return &[] };
        self.chrome.iter().flatten().find(|w| w.id == id).map_or(&[], |w| &w.tabs)
    }
}

struct Found { handle: Handle, remembered: bool, sure: bool }

/// The window showing this item: the one remembered if it still exists, else a match nobody else uses.
fn resolve(item: &Item, group: &str, s: &Session, screen: &Screen) -> Match<Found> {
    if let Some(handle) = s.known(group, item).filter(|h| screen.has(*h)) {
        return Match::One(Found { handle, remembered: true, sure: true });
    }
    if let Item::Chrome { tabs } = item {
        let free: Vec<ChromeWindow> = screen.chrome.iter().flatten()
            .filter(|w| !s.taken(Handle::Chrome(w.id), item)).cloned().collect();
        return find_chrome(tabs, &free)
            .map(|id| Found { handle: Handle::Chrome(id), remembered: false, sure: true });
    }
    let free: Vec<Window> = screen.apps.iter()
        .filter(|w| !s.taken(Handle::App(w.id), item)).cloned().collect();
    find_window(item, &free).map(|id| Found {
        handle: Handle::App(id),
        remembered: false,
        sure: free.iter().any(|w| w.id == id && certain(item, w)),
    })
}

/// The Chrome window a saved item currently uses.
pub fn chrome_window(item: &Item, group: &str, s: &Session, windows: &[ChromeWindow]) -> Option<i64> {
    let screen = Screen { apps: vec![], chrome: Ok(windows.to_vec()), stuck: vec![] };
    match resolve(item, group, s, &screen) {
        Match::One(Found { handle: Handle::Chrome(id), .. }) => Some(id),
        _ => None,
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

/// Starts Chrome if it is not running: on Windows its extension can only answer then.
fn read_screen_for(item: &Item, s: &Session, p: &dyn Platform, b: &dyn Browser) -> Result<Screen, String> {
    let mut screen = Screen::read_for(&[item], s, p, b)?;
    let chrome = matches!(item, Item::Chrome { .. });
    if chrome && screen.chrome.is_err() && !screen.apps.iter().any(|w| w.app == "Google Chrome") {
        // If it cannot start, the message about Chrome below says enough.
        let _ = p.open(&Item::App { app: "Google Chrome".into() });
        let start = Instant::now();
        while screen.chrome.is_err() && start.elapsed() < CHROME_TIMEOUT {
            std::thread::sleep(Duration::from_millis(500));
            screen = Screen::read_for(&[item], s, p, b)?;
        }
    }
    match screen.unknown(item) {
        Some(reason) => Err(reason),
        None => Ok(screen),
    }
}

enum Opened {
    /// With a remark if the item did not open quite as saved.
    Done(Option<String>),
    /// Asked to open. Holds the windows that were there already.
    Waiting(HashSet<WindowId>),
}

fn open_item(saved: &Saved, group: &str, s: &mut Session, p: &dyn Platform, b: &dyn Browser) -> Result<Opened, String> {
    let item = &saved.item;
    if let Some(path) = missing_path(item) {
        return Err(format!("not found: {}", path.display()));
    }
    let screen = read_screen_for(item, s, p, b)?;
    s.settle(&screen);
    let mut remark = None;
    let handle = match resolve(item, group, s, &screen) {
        // Only the folder's name is known here: opening the folder shows whether this is its window.
        Match::One(Found { sure: false, .. }) if matches!(item, Item::VsCode { .. }) => return launch(item, &screen, p),
        Match::One(found) => {
            if let (Item::Chrome { tabs }, false) = (item, found.remembered) {
                let missing = compare_tabs(tabs, screen.tabs(found.handle)).missing;
                if !missing.is_empty() {
                    remark = Some(format!("a window with most of these tabs was already open; it lacks {}", missing.join(", ")));
                }
            }
            found.handle
        }
        // Already running with several windows; none of them is clearly ours.
        Match::Ambiguous if matches!(item, Item::App { .. }) => return Ok(Opened::Done(None)),
        Match::Ambiguous => return Err("several windows match; left as they are".into()),
        Match::Missing => match item {
            Item::Chrome { tabs } => {
                // Chrome places its own window.
                let id = b.open(tabs, saved.frame)?;
                s.own(group, item, Handle::Chrome(id));
                return Ok(Opened::Done(None));
            }
            _ => return launch(item, &screen, p),
        },
    };
    use_window(saved, group, handle, s, p)?;
    Ok(Opened::Done(remark))
}

fn launch(item: &Item, screen: &Screen, p: &dyn Platform) -> Result<Opened, String> {
    let before = screen.apps.iter().map(|w| w.id).collect();
    p.open(item)?;
    Ok(Opened::Waiting(before))
}

fn use_window(saved: &Saved, group: &str, handle: Handle, s: &mut Session, p: &dyn Platform) -> Result<(), String> {
    s.own(group, &saved.item, handle);
    match (handle, saved.frame) {
        (Handle::App(id), Some(frame)) => p.place(id, frame),
        _ => Ok(()),
    }
}

fn finish(saved: &Saved, group: &str, before: &HashSet<WindowId>, s: &mut Session, p: &dyn Platform) -> Result<(), String> {
    let handle = Handle::App(p.wait_for(&saved.item, before, OPEN_TIMEOUT)?);
    if s.taken(handle, &saved.item) {
        return Err("it opened in a window that belongs to something else".into());
    }
    use_window(saved, group, handle, s, p)
}

pub fn open_group(g: &Group, all: &[Group], s: &mut Session, p: &dyn Platform, b: &dyn Browser) -> Vec<Failure> {
    let mut failures = Vec::new();
    let mut waiting: Vec<(usize, HashSet<WindowId>)> = Vec::new();
    for (index, saved) in g.items.iter().enumerate() {
        // Apps start together. New windows of one app could be mixed up, so those take turns.
        // Windows finds a document by its title, which any new window might share.
        let mixed_up = |other: &Item| app_of(other) == app_of(&saved.item)
            || [other, &saved.item].iter().any(|i| matches!(i, Item::Document { .. }));
        while let Some(at) = waiting.iter().position(|(i, _)| mixed_up(&g.items[*i].item)) {
            let (first, before) = waiting.remove(at);
            if let Err(reason) = finish(&g.items[first], &g.id, &before, s, p) {
                failures.push(Failure { item: first, reason });
            }
        }
        match open_item(saved, &g.id, s, p, b) {
            Ok(Opened::Done(None)) => {}
            Ok(Opened::Waiting(before)) => waiting.push((index, before)),
            Ok(Opened::Done(Some(reason))) | Err(reason) => failures.push(Failure { item: index, reason }),
        }
    }
    for (index, before) in waiting {
        if let Err(reason) = finish(&g.items[index], &g.id, &before, s, p) {
            failures.push(Failure { item: index, reason });
        }
    }
    failures.sort_by_key(|f| f.item);
    // After opening, so windows this group shares with the others are kept.
    if g.close_others {
        for other in all.iter().filter(|o| o.id != g.id) {
            if !s.is_open(&other.id) {
                continue;
            }
            let why = match close(other, s, p, b, CloseDecision::Ask, true) {
                CloseOutcome::Closed => continue,
                CloseOutcome::NeedsDecision { .. } => "it has new tabs; close it to choose what to do with them".to_string(),
                CloseOutcome::Failed(f) => f.into_iter().map(|f| f.reason).collect::<Vec<_>>().join("; "),
            };
            failures.push(Failure { item: 0, reason: format!("{} stays open: {why}", other.name) });
        }
    }
    failures
}

pub fn close_group(g: &Group, s: &mut Session, p: &dyn Platform, b: &dyn Browser, d: CloseDecision) -> CloseOutcome {
    close(g, s, p, b, d, false)
}

/// `remembered_only`: the user did not name this group, so windows that merely match are left alone.
fn close(g: &Group, s: &mut Session, p: &dyn Platform, b: &dyn Browser, d: CloseDecision, remembered_only: bool) -> CloseOutcome {
    let items: Vec<&Item> = g.items.iter().map(|saved| &saved.item).collect();
    let screen = match Screen::read_for(&items, s, p, b) {
        Ok(screen) => screen,
        Err(reason) => return CloseOutcome::Failed(vec![Failure { item: 0, reason }]),
    };
    s.settle(&screen);
    let mut failures = Vec::new();
    let mut targets = Vec::new();
    let mut extra_tabs = Vec::new();
    for (index, Saved { item, .. }) in g.items.iter().enumerate() {
        let mut fail = |reason: String| failures.push(Failure { item: index, reason });
        if let Some(reason) = screen.unknown(item) {
            fail(reason);
            continue;
        }
        let found = match resolve(item, &g.id, s, &screen) {
            Match::One(found) if found.remembered || !remembered_only => found,
            Match::Ambiguous if !remembered_only => {
                fail("several windows match; not closed".into());
                continue;
            }
            _ => continue,
        };
        if s.owners(found.handle).iter().any(|id| *id != g.id) {
            continue;
        }
        if !found.sure {
            fail("this window may not be the group's; close it yourself".into());
            continue;
        }
        if let Item::Chrome { tabs } = item {
            let extra = compare_tabs(tabs, screen.tabs(found.handle)).extra;
            if !extra.is_empty() && d == CloseDecision::KeepExtra {
                continue;
            }
            extra_tabs.extend(extra);
        }
        if let Some(window) = screen.apps.iter().find(|w| Handle::App(w.id) == found.handle) {
            if OTHER_BROWSERS.contains(&window.app.as_str()) {
                fail("only Chrome tabs are saved, so this browser's window is not closed".into());
                continue;
            }
            if window.tabs > 1 {
                fail("window has other tabs; not closed".into());
                continue;
            }
        }
        targets.push((index, found.handle));
    }
    let agreed: &[String] = if let CloseDecision::CloseAnyway(tabs) = &d { tabs } else { &[] };
    if d != CloseDecision::KeepExtra && extra_tabs.iter().any(|t| !agreed.contains(t)) {
        return CloseOutcome::NeedsDecision { extra_tabs };
    }
    let mut apps: Vec<String> = Vec::new();
    for (index, handle) in targets {
        let result = match handle {
            Handle::App(id) => p.close(id),
            Handle::Chrome(id) => b.close(id),
        };
        if let Err(reason) = result {
            // Cancelled or stuck: stop here, so the user can look before anything else closes.
            failures.push(Failure { item: index, reason });
            break;
        }
        // Chrome is never asked to quit: its extension has to stay reachable.
        apps.extend(screen.apps.iter().filter(|w| Handle::App(w.id) == handle).map(|w| w.app.clone()));
    }
    apps.dedup();
    for app in &apps {
        p.quit_if_no_windows(app);
    }
    if failures.is_empty() {
        s.open.remove(&g.id);
        CloseOutcome::Closed
    } else {
        CloseOutcome::Failed(failures)
    }
}

/// Reads the screen once for all groups, because this runs every few seconds.
pub fn statuses(groups: &[Group], s: &mut Session, p: &dyn Platform, b: &dyn Browser) -> Vec<Status> {
    let Ok(screen) = Screen::read(p, b) else { return groups.iter().map(|_| Status::Unknown).collect() };
    s.settle(&screen);
    groups.iter().map(|g| {
        let present = g.items.iter()
            .filter(|saved| matches!(resolve(&saved.item, &g.id, s, &screen), Match::One(f) if f.sure))
            .count();
        match present {
            0 => Status::Closed,
            n if n == g.items.len() => Status::Open,
            _ => Status::Partly,
        }
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Rect;
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    struct Fake {
        windows: RefCell<Vec<Window>>,
        chrome: RefCell<Vec<ChromeWindow>>,
        next: Cell<u64>,
        opened: Cell<usize>,
        quit: RefCell<Vec<String>>,
        browser_down: Cell<bool>,
        stuck: RefCell<Vec<String>>,
        refuses: RefCell<Option<String>>,
        /// What was opened and waited for, in order.
        log: RefCell<Vec<String>>,
        chrome_reads: Cell<usize>,
    }

    impl Fake {
        fn id(&self) -> u64 { self.next.set(self.next.get() + 1); 100 + self.next.get() }
        fn add(&self, app: &str, title: &str, document: Option<String>) -> WindowId {
            let id = WindowId(self.id());
            self.windows.borrow_mut().push(Window { id, app: app.into(), title: title.into(),
                document, frame: Rect::default(), tabs: 1 });
            id
        }
        fn add_chrome(&self, tabs: &[&str]) -> i64 {
            Browser::open(self, &tabs.iter().map(|t| t.to_string()).collect::<Vec<_>>(), None).unwrap()
        }
        fn has(&self, app: &str) -> bool { self.windows.borrow().iter().any(|w| w.app == app) }
    }

    impl Platform for Fake {
        fn windows(&self) -> Result<Vec<Window>, String> { Ok(self.windows.borrow().clone()) }
        // Sees no more than it has to, as on the Mac.
        fn windows_for(&self, items: &[&Item]) -> Result<Vec<Window>, String> {
            let apps = crate::matching::apps_of(items);
            Ok(Platform::windows(self)?.into_iter().filter(|w| apps.as_ref().is_none_or(|a| a.contains(&w.app.as_str()))).collect())
        }
        fn open(&self, item: &Item) -> Result<(), String> {
            self.log.borrow_mut().push(format!("open {}", app_of(item)));
            if item == &(Item::App { app: "Google Chrome".into() }) { return Ok(()); }
            self.opened.set(self.opened.get() + 1);
            match item {
                Item::App { app } => { self.add(app, "", None); }
                Item::VsCode { folder } => {
                    let file = format!("file://{}/x.rs", folder.display());
                    let name = folder.file_name().unwrap().to_str().unwrap();
                    self.add("Code", &format!("x.rs — {name}"), Some(file));
                }
                Item::Document { app, path } => { self.add(app, "", Some(format!("file://{}", path.display()))); }
                _ => return Err("not faked".into()),
            }
            Ok(())
        }
        fn wait_for(&self, item: &Item, before: &HashSet<WindowId>, _: Duration) -> Result<WindowId, String> {
            self.log.borrow_mut().push(format!("wait {}", app_of(item)));
            crate::matching::find_opened(item, &self.windows.borrow(), before, true).ok_or_else(|| "none".into())
        }
        fn place(&self, _: WindowId, _: Rect) -> Result<(), String> { Ok(()) }
        fn close(&self, id: WindowId) -> Result<(), String> {
            let refused = self.refuses.borrow().clone();
            if self.windows.borrow().iter().any(|w| w.id == id && Some(&w.app) == refused.as_ref()) {
                return Err("still open".into());
            }
            self.windows.borrow_mut().retain(|w| w.id != id);
            Ok(())
        }
        fn quit_if_no_windows(&self, app: &str) { self.quit.borrow_mut().push(app.into()); }
        fn unresponsive(&self) -> Vec<String> { self.stuck.borrow().clone() }
    }

    impl Browser for Fake {
        fn windows(&self) -> Result<Vec<ChromeWindow>, String> {
            self.chrome_reads.set(self.chrome_reads.get() + 1);
            if self.browser_down.get() { return Err("not connected".into()); }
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
    fn tabs(t: &[&str]) -> Item { Item::Chrome { tabs: t.iter().map(|t| t.to_string()).collect() } }
    fn folder(name: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("wg-sw-{}", std::process::id())).join(name);
        std::fs::create_dir_all(&p).unwrap();
        p
    }
    fn open(g: &Group, s: &mut Session, f: &Fake) -> Vec<Failure> { open_group(g, std::slice::from_ref(g), s, f, f) }
    fn close(g: &Group, s: &mut Session, f: &Fake, d: CloseDecision) -> CloseOutcome { close_group(g, s, f, f, d) }
    fn status(g: &Group, s: &mut Session, p: &Fake, b: &Fake) -> Status {
        statuses(std::slice::from_ref(g), s, p, b).remove(0)
    }
    fn restarted(s: &Session, groups: &[Group]) -> Session { Session::restore(&s.open_ids(), groups) }

    #[test]
    fn open_twice_opens_once() {
        let (f, mut s) = (Fake::default(), Session::default());
        let g = group("g", vec![app("Notes"), tabs(&["a"])]);
        open(&g, &mut s, &f);
        open(&g, &mut s, &f);
        assert_eq!(f.opened.get(), 2);
        assert_eq!(status(&g, &mut s, &f, &f), Status::Open);
    }

    #[test]
    fn different_apps_start_together_but_windows_of_one_app_take_turns() {
        let (f, mut s) = (Fake::default(), Session::default());
        let code = |name| Item::VsCode { folder: folder(name) };
        let g = group("g", vec![code("one"), app("Notes"), code("two")]);
        assert_eq!(open(&g, &mut s, &f), vec![]);
        assert_eq!(*f.log.borrow(), ["open Code", "open Notes", "wait Code", "open Code", "wait Notes", "wait Code"]);
        assert_eq!(status(&g, &mut s, &f, &f), Status::Open);
    }

    #[test]
    fn a_document_is_opened_alone() {
        let (f, mut s) = (Fake::default(), Session::default());
        let document = Item::Document { app: "Preview".into(), path: folder("a.pdf") };
        let g = group("g", vec![app("Notes"), app("Mail"), document, app("Maps")]);
        assert_eq!(open(&g, &mut s, &f), vec![]);
        assert_eq!(*f.log.borrow(), ["open Notes", "open Mail", "wait Notes", "wait Mail",
            "open Preview", "wait Preview", "open Maps", "wait Maps"]);
    }

    #[test]
    fn chrome_is_not_read_for_a_group_without_it() {
        let (f, mut s) = (Fake::default(), Session::default());
        let g = group("g", vec![app("Notes"), app("Maps")]);
        open(&g, &mut s, &f);
        assert_eq!(close(&g, &mut s, &f, CloseDecision::Ask), CloseOutcome::Closed);
        assert_eq!(f.chrome_reads.get(), 0);
    }

    #[test]
    fn missing_path_fails_that_item_only() {
        let (f, mut s) = (Fake::default(), Session::default());
        let g = group("g", vec![Item::VsCode { folder: "/no/such/folder".into() }, app("Notes")]);
        let failures = open(&g, &mut s, &f);
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].item, 0);
        assert_eq!(f.opened.get(), 1);
        assert_eq!(status(&g, &mut s, &f, &f), Status::Partly);
    }

    #[test]
    fn browser_down_still_opens_apps() {
        let f = Fake::default();
        f.browser_down.set(true);
        let failures = open(&group("g", vec![tabs(&["a"]), app("Notes")]), &mut Session::default(), &f);
        assert!(failures.len() == 1 && failures[0].reason.contains("Chrome cannot be read"));
        assert!(f.has("Notes"));
    }

    #[test]
    fn shared_window_stays_open_even_after_a_restart() {
        let (f, mut s) = (Fake::default(), Session::default());
        let shared = Item::VsCode { folder: folder("shared") };
        let (a, b) = (group("a", vec![shared.clone()]), group("b", vec![shared]));
        open(&a, &mut s, &f);
        open(&b, &mut s, &f);
        assert_eq!(f.opened.get(), 1);
        let mut s = restarted(&s, &[a.clone(), b.clone()]);
        assert_eq!(close(&a, &mut s, &f, CloseDecision::Ask), CloseOutcome::Closed);
        assert!(f.has("Code"));
        assert_eq!(close(&b, &mut s, &f, CloseDecision::Ask), CloseOutcome::Closed);
        assert!(!f.has("Code"));
    }

    #[test]
    fn another_folder_of_the_same_name_is_neither_adopted_nor_closed() {
        let (f, mut s) = (Fake::default(), Session::default());
        let (mine, other) = (folder("a/app"), folder("b/app"));
        let theirs = format!("file://{}/x.rs", other.display());
        f.add("Code", "x.rs — app", Some(theirs.clone()));
        let g = group("g", vec![Item::VsCode { folder: mine }]);
        assert_eq!(close(&g, &mut s, &f, CloseDecision::Ask), CloseOutcome::Closed);
        assert_eq!(f.windows.borrow().len(), 1);
        open(&g, &mut s, &f);
        assert_eq!(f.windows.borrow().len(), 2);
        close(&g, &mut s, &f, CloseDecision::Ask);
        assert_eq!(f.windows.borrow()[0].document, Some(theirs));
    }

    #[test]
    fn a_window_known_only_by_name_is_not_closed() {
        for (item, title) in [(app("Notes"), ""), (Item::VsCode { folder: folder("a/app") }, "Welcome — app")] {
            let f = Fake::default();
            f.add(app_of(&item), title, None);
            let out = close(&group("g", vec![item]), &mut Session::default(), &f, CloseDecision::Ask);
            assert!(matches!(out, CloseOutcome::Failed(_)));
            assert_eq!(f.windows.borrow().len(), 1);
        }
    }

    #[test]
    fn two_windows_with_a_common_tab_stay_apart() {
        let (f, mut s) = (Fake::default(), Session::default());
        let g = group("g", vec![tabs(&["mail", "x", "y"]), tabs(&["mail", "x", "z"])]);
        assert_eq!(open(&g, &mut s, &f), vec![]);
        assert_eq!(f.chrome.borrow().len(), 2);
    }

    #[test]
    fn a_small_group_gets_its_own_window_and_leaves_the_big_one_alone() {
        let (f, mut s) = (Fake::default(), Session::default());
        let big = f.add_chrome(&["mail", "b", "c", "d"]);
        let g = group("g", vec![tabs(&["mail"])]);
        assert_eq!(status(&g, &mut s, &f, &f), Status::Closed);
        assert_eq!(open(&g, &mut s, &f), vec![]);
        assert_eq!(f.chrome.borrow().len(), 2);
        assert_eq!(status(&g, &mut s, &f, &f), Status::Open);
        // Tabs added to the group's own window do not make it lose that window.
        f.chrome.borrow_mut()[1].tabs.extend(["x".into(), "y".into()]);
        assert_eq!(status(&g, &mut s, &f, &f), Status::Open);
        let added = CloseDecision::CloseAnyway(vec!["x".into(), "y".into()]);
        assert_eq!(close(&g, &mut s, &f, added), CloseOutcome::Closed);
        assert_eq!(f.chrome.borrow().iter().map(|w| w.id).collect::<Vec<_>>(), [big]);
    }

    #[test]
    fn a_partly_matching_window_is_reported() {
        let f = Fake::default();
        f.add_chrome(&["a", "b"]);
        let failures = open(&group("g", vec![tabs(&["a", "b", "c"])]), &mut Session::default(), &f);
        assert!(failures.len() == 1 && failures[0].reason.contains("lacks c"));
    }

    #[test]
    fn extra_tab_needs_decision() {
        let (f, mut s) = (Fake::default(), Session::default());
        let g = group("g", vec![app("Notes"), tabs(&["a"])]);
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
    fn closing_anyway_covers_only_the_tabs_that_were_shown() {
        let (f, mut s) = (Fake::default(), Session::default());
        let g = group("g", vec![tabs(&["a"])]);
        open(&g, &mut s, &f);
        f.chrome.borrow_mut()[0].tabs.extend(["seen".into(), "later".into()]);
        let out = close(&g, &mut s, &f, CloseDecision::CloseAnyway(vec!["seen".into()]));
        assert!(matches!(out, CloseOutcome::NeedsDecision { .. }));
        assert_eq!(f.chrome.borrow().len(), 1);
        close(&g, &mut s, &f, CloseDecision::CloseAnyway(vec!["seen".into(), "later".into()]));
        assert!(f.chrome.borrow().is_empty());
    }

    #[test]
    fn windows_with_unsaved_tabs_are_not_closed() {
        let (f, mut s) = (Fake::default(), Session::default());
        let g = group("g", vec![app("Notes"), app("Safari")]);
        open(&g, &mut s, &f);
        f.windows.borrow_mut()[0].tabs = 2;
        let CloseOutcome::Failed(failures) = close(&g, &mut s, &f, CloseDecision::Ask) else { panic!() };
        assert_eq!(failures.len(), 2);
        assert!(f.has("Notes") && f.has("Safari"));
    }

    #[test]
    fn ambiguous_window_is_never_closed() {
        let f = Fake::default();
        f.add("Notes", "", None);
        f.add("Notes", "", None);
        let out = close(&group("g", vec![app("Notes")]), &mut Session::default(), &f, CloseDecision::Ask);
        assert!(matches!(out, CloseOutcome::Failed(_)));
        assert_eq!(f.windows.borrow().len(), 2);
    }

    #[test]
    fn a_refused_close_stops_the_rest() {
        let (f, mut s) = (Fake::default(), Session::default());
        let g = group("g", vec![app("Notes"), app("Maps")]);
        open(&g, &mut s, &f);
        *f.refuses.borrow_mut() = Some("Notes".into());
        assert!(matches!(close(&g, &mut s, &f, CloseDecision::Ask), CloseOutcome::Failed(_)));
        assert!(f.has("Maps"));
        *f.refuses.borrow_mut() = None;
        assert_eq!(close(&g, &mut s, &f, CloseDecision::Ask), CloseOutcome::Closed);
        assert!(!f.has("Maps"));
    }

    #[test]
    fn an_app_that_does_not_answer_is_not_opened_again_or_called_closed() {
        let f = Fake::default();
        f.stuck.borrow_mut().push("Notes".into());
        let g = group("g", vec![app("Notes")]);
        assert!(open(&g, &mut Session::default(), &f)[0].reason.contains("not responding"));
        assert_eq!(f.opened.get(), 0);
        assert!(matches!(close(&g, &mut Session::default(), &f, CloseDecision::Ask), CloseOutcome::Failed(_)));
    }

    #[test]
    fn close_others_closes_only_other_groups() {
        let (f, mut s) = (Fake::default(), Session::default());
        f.add("Mine", "", None);
        let a = group("a", vec![app("Notes")]);
        let extra = group("e", vec![tabs(&["a"])]);
        let never_opened = group("n", vec![app("Mine")]);
        let mut b = group("b", vec![app("Maps")]);
        b.close_others = true;
        open(&a, &mut s, &f);
        open(&extra, &mut s, &f);
        f.chrome.borrow_mut()[0].tabs.push("new".into());
        let failures = open_group(&b, &[a, extra, never_opened, b.clone()], &mut s, &f, &f);
        assert!(!f.has("Notes"));
        assert!(f.has("Mine") && f.has("Maps"));
        assert_eq!(f.chrome.borrow().len(), 1);
        assert!(failures.len() == 1 && failures[0].reason.contains("e stays open"));
    }

    #[test]
    fn close_others_works_after_a_restart_and_spares_personal_windows() {
        let (f, mut s) = (Fake::default(), Session::default());
        let a = group("a", vec![tabs(&["a"])]);
        let closed = group("c", vec![tabs(&["mine"])]);
        let mut b = group("b", vec![app("Maps")]);
        b.close_others = true;
        open(&a, &mut s, &f);
        f.add_chrome(&["mine"]); // like a closed group's, but opened by the user
        let all = [a, closed, b.clone()];
        // Chrome connects a little after the app starts.
        let mut s = restarted(&s, &all);
        f.browser_down.set(true);
        status(&b, &mut s, &f, &f);
        f.browser_down.set(false);
        assert_eq!(open_group(&b, &all, &mut s, &f, &f), vec![]);
        assert_eq!(f.chrome.borrow().iter().map(|w| w.tabs[0].clone()).collect::<Vec<_>>(), ["mine"]);
    }

    #[test]
    fn app_without_windows_is_asked_to_quit_but_never_chrome() {
        let (f, mut s) = (Fake::default(), Session::default());
        let g = group("g", vec![app("Notes"), tabs(&["a"])]);
        open(&g, &mut s, &f);
        close(&g, &mut s, &f, CloseDecision::Ask);
        assert_eq!(*f.quit.borrow(), vec!["Notes".to_string()]);
    }
}
