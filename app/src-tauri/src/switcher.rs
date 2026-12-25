use crate::job::Job;
use crate::matching::{app_of, certain, compare_tabs, find_chrome, find_window, label, Match};
use crate::model::{Group, Item, Saved};
use crate::platform::{Browser, ChromeWindow, Platform, Window, WindowId, SETTLE};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

const OPEN_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 20 });
const CHROME_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 20 });
const CLOSE_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 10 });
/// Their tabs are not saved, so closing one of their windows would lose them.
const BROWSERS: [&str; 13] = ["Google Chrome", "Safari", "Firefox", "firefox", "Microsoft Edge", "msedge", "Arc",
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

    /// The saved item that this window shows, if an open group uses it.
    pub fn item_of(&self, handle: Handle) -> Option<&Item> {
        self.open.values().flatten().find(|(_, h)| *h == handle).map(|(item, _)| item)
    }

    /// These items were closed. A group with nothing left is no longer open.
    fn release(&mut self, group: &Group) {
        let gone = |item: &Item| group.items.iter().any(|s| &s.item == item);
        if let Some(waiting) = self.restored.get_mut(&group.id) {
            waiting.retain(|item| !gone(item));
        }
        if let Some(owned) = self.open.get_mut(&group.id) {
            owned.retain(|(item, _)| !gone(item));
            if owned.is_empty() { self.forget(&group.id); }
        }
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

/// One item, whoever opened its window.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Running {
    Yes,
    No,
    /// It runs without a window, and Anchor cannot quit it.
    Background,
    Unknown,
}

#[derive(Clone, Copy, PartialEq)]
enum Asked {
    Group,
    /// The user pointed at this very item, so it need not be a window that the group opened.
    Item,
    /// The user did not name this group, so windows that merely match are left alone.
    OtherGroup,
}

pub struct Screen { apps: Vec<Window>, chrome: Result<Vec<ChromeWindow>, String>, stuck: Vec<String>, running: Vec<String>, background: Vec<String> }

impl Screen {
    pub fn read(p: &dyn Platform, b: &dyn Browser) -> Result<Screen, String> {
        let seen = p.windows()?;
        Ok(Screen { apps: seen.windows, chrome: b.windows(), stuck: seen.stuck, running: seen.running, background: seen.background })
    }

    pub fn browser_error(&self) -> Option<&String> { self.chrome.as_ref().err() }

    /// Reads only what these items need. Groups still to be found again need everything.
    fn read_for(items: &[&Item], s: &Session, p: &dyn Platform, b: &dyn Browser) -> Result<Screen, String> {
        if !s.restored.is_empty() {
            return Screen::read(p, b);
        }
        let seen = p.windows_for(items)?;
        let chrome = if items.iter().any(|i| matches!(i, Item::Chrome { .. })) { b.windows() } else { Ok(vec![]) };
        Ok(Screen { apps: seen.windows, chrome, stuck: seen.stuck, running: seen.running, background: seen.background })
    }

    /// Why this item's windows cannot be seen right now.
    fn unknown(&self, item: &Item) -> Option<String> {
        match (item, &self.chrome) {
            (Item::Chrome { .. }, Err(e)) => Some(format!("the browser cannot be read: {e}")),
            (Item::Chrome { .. }, Ok(_)) => None,
            _ => self.stuck.iter().any(|a| a == app_of(item)).then(|| format!("{} is not responding", app_of(item))),
        }
    }

    /// Whether a plain app runs. Its windows may be used by other items, hidden or on another desktop.
    fn running(&self, item: &Item) -> bool {
        matches!(item, Item::App { app } if self.running.contains(app) || self.apps.iter().any(|w| &w.app == app))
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
    let screen = Screen { apps: vec![], chrome: Ok(windows.to_vec()), stuck: vec![], running: vec![], background: vec![] };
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
fn read_screen_for(item: &Item, s: &Session, p: &dyn Platform, b: &dyn Browser, job: &Job) -> Result<Screen, String> {
    let mut screen = Screen::read_for(&[item], s, p, b)?;
    let chrome = matches!(item, Item::Chrome { .. });
    if chrome && screen.chrome.is_err() && !screen.apps.iter().any(|w| w.app == "Google Chrome") {
        // If it cannot start, the message about the browser below says enough.
        let _ = p.open(&Item::App { app: "Google Chrome".into() });
        let start = Instant::now();
        while screen.chrome.is_err() && start.elapsed() < CHROME_TIMEOUT && !job.cancelled() {
            job.pause(Duration::from_millis(500));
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
    Waiting(Waiting),
}

/// Asked to open.
struct Waiting { since: Instant, before: HashSet<WindowId> }

fn open_item(saved: &Saved, group: &str, s: &mut Session, p: &dyn Platform, b: &dyn Browser, job: &Job) -> Result<Opened, String> {
    let item = &saved.item;
    if let Some(path) = missing_path(item) {
        return Err(format!("not found: {}", path.display()));
    }
    let screen = read_screen_for(item, s, p, b, job)?;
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
        Match::Ambiguous => return Err("several windows match, so Anchor left them as they are".into()),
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
    Ok(Opened::Waiting(Waiting { since: Instant::now(), before }))
}

fn use_window(saved: &Saved, group: &str, handle: Handle, s: &mut Session, p: &dyn Platform) -> Result<(), String> {
    s.own(group, &saved.item, handle);
    match (handle, saved.frame) {
        (Handle::App(id), Some(frame)) => p.place(id, frame),
        _ => Ok(()),
    }
}

fn finish(saved: &Saved, group: &str, waiting: &Waiting, s: &mut Session, p: &dyn Platform, job: &Job) -> Result<(), String> {
    job.say(&format!("Opening {}…", label(&saved.item)));
    let handle = loop {
        // Counted from the launch: apps that start together also share the wait.
        let waited = waiting.since.elapsed();
        if let Some(id) = p.find_opened(&saved.item, &waiting.before, waited > SETTLE)? { break Handle::App(id); }
        if job.cancelled() { return Ok(()); }
        if waited >= OPEN_TIMEOUT {
            return Err("no new window opened. If it’s already open, you’re all set.".into());
        }
        job.pause(Duration::from_millis(300));
    };
    if s.taken(handle, &saved.item) {
        return Err("opened in a window that belongs to another item".into());
    }
    use_window(saved, group, handle, s, p)
}

pub fn open_group(g: &Group, all: &[Group], s: &mut Session, p: &dyn Platform, b: &dyn Browser, job: &Job) -> Vec<Failure> {
    let mut failures = Vec::new();
    let mut waiting: Vec<(usize, Waiting)> = Vec::new();
    for (index, saved) in g.items.iter().enumerate() {
        // Apps start together. New windows of one app could be mixed up, so those take turns.
        // Windows finds a document by its title, which any new window might share.
        let mixed_up = |other: &Item| app_of(other) == app_of(&saved.item)
            || [other, &saved.item].iter().any(|i| matches!(i, Item::Document { .. }));
        while let Some(at) = waiting.iter().position(|(i, _)| mixed_up(&g.items[*i].item)) {
            let (first, asked) = waiting.remove(at);
            if let Err(reason) = finish(&g.items[first], &g.id, &asked, s, p, job) {
                failures.push(Failure { item: first, reason });
            }
        }
        if job.cancelled() { break; }
        job.say(&format!("Opening {}…", label(&saved.item)));
        match open_item(saved, &g.id, s, p, b, job) {
            Ok(Opened::Done(None)) => {}
            Ok(Opened::Waiting(asked)) => waiting.push((index, asked)),
            Ok(Opened::Done(Some(reason))) | Err(reason) => failures.push(Failure { item: index, reason }),
        }
    }
    for (index, asked) in waiting {
        if let Err(reason) = finish(&g.items[index], &g.id, &asked, s, p, job) {
            failures.push(Failure { item: index, reason });
        }
    }
    failures.sort_by_key(|f| f.item);
    // After opening, so windows this group shares with the others are kept.
    if g.close_others && !job.cancelled() {
        for other in all.iter().filter(|o| o.id != g.id) {
            if !s.is_open(&other.id) {
                continue;
            }
            let why = match close(other, s, p, b, CloseDecision::Ask, Asked::OtherGroup, job) {
                CloseOutcome::Closed => continue,
                CloseOutcome::NeedsDecision { .. } => "it has new tabs; close it to choose what to do with them".to_string(),
                CloseOutcome::Failed(f) => f.into_iter().map(|f| f.reason).collect::<Vec<_>>().join("; "),
            };
            failures.push(Failure { item: 0, reason: format!("{} stays open: {why}", other.name) });
        }
    }
    failures
}

/// `one`: `g` holds only the item the user pointed at.
pub fn close_group(g: &Group, one: bool, s: &mut Session, p: &dyn Platform, b: &dyn Browser, d: CloseDecision, job: &Job) -> CloseOutcome {
    close(g, s, p, b, d, if one { Asked::Item } else { Asked::Group }, job)
}

fn close(g: &Group, s: &mut Session, p: &dyn Platform, b: &dyn Browser, d: CloseDecision, asked: Asked, job: &Job) -> CloseOutcome {
    job.say(&format!("Closing {}…", if asked == Asked::Item { label(&g.items[0].item) } else { g.name.clone() }));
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
            Match::One(found) if found.remembered || asked != Asked::OtherGroup => found,
            Match::Ambiguous if asked == Asked::Item && matches!(item, Item::App { app } if !BROWSERS.contains(&app.as_str())) => {
                // The user pointed at the app itself, so all its windows, except those other items use.
                targets.extend(screen.apps.iter()
                    .filter(|w| w.app == app_of(item) && !s.taken(Handle::App(w.id), item))
                    .map(|w| (index, Handle::App(w.id))));
                continue;
            }
            Match::Missing if asked == Asked::Item && screen.running(item) => {
                if screen.apps.iter().any(|w| w.app == app_of(item)) {
                    fail("another saved item uses its window; close that one".into());
                } else if !p.quit_if_no_windows(app_of(item)) {
                    fail("its windows are on another desktop or in full screen; close it there".into());
                }
                continue;
            }
            Match::Ambiguous if asked != Asked::OtherGroup => {
                fail("several windows match, so Anchor closed none of them".into());
                continue;
            }
            _ => continue,
        };
        if s.owners(found.handle).iter().any(|id| *id != g.id) {
            if asked == Asked::Item { fail("another open group uses this window, so it stays open".into()); }
            continue;
        }
        if !found.sure && asked != Asked::Item {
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
        let pointed_at_app = asked == Asked::Item && matches!(item, Item::App { .. });
        if let Some(window) = screen.apps.iter().find(|w| Handle::App(w.id) == found.handle).filter(|_| !pointed_at_app) {
            if BROWSERS.contains(&window.app.as_str()) {
                fail("its tabs are not saved in this group, so the browser is not closed".into());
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
        // What is still open keeps belonging to the group.
        if job.cancelled() { return CloseOutcome::Failed(failures); }
        job.say(&format!("Closing {}…", label(&g.items[index].item)));
        let result = match handle {
            Handle::App(id) => close_window(id, p, job),
            Handle::Chrome(id) => b.close(id).map(|_| true),
        };
        match result {
            Ok(true) => {}
            Ok(false) => return CloseOutcome::Failed(failures),
            Err(reason) => {
                // Refused or stuck: stop here, so the user can look before anything else closes.
                failures.push(Failure { item: index, reason });
                break;
            }
        }
        // Chrome is never asked to quit: its extension has to stay reachable.
        apps.extend(screen.apps.iter().filter(|w| Handle::App(w.id) == handle).map(|w| w.app.clone()));
    }
    apps.dedup();
    for app in &apps {
        p.quit_if_no_windows(app);
    }
    if failures.is_empty() {
        s.release(g);
        CloseOutcome::Closed
    } else {
        CloseOutcome::Failed(failures)
    }
}

/// Err if the window is still open after a while, false if the user cancelled the wait.
fn close_window(id: WindowId, p: &dyn Platform, job: &Job) -> Result<bool, String> {
    p.close(id)?;
    let start = Instant::now();
    while p.is_open(id) {
        if job.cancelled() { return Ok(false); }
        if start.elapsed() >= CLOSE_TIMEOUT { return Err("still open. It may be asking you to save.".into()); }
        job.pause(Duration::from_millis(200));
    }
    Ok(true)
}

/// The status of each group and of each of its items.
pub fn statuses(groups: &[Group], s: &mut Session, screen: &Result<Screen, String>) -> Vec<(Status, Vec<Running>)> {
    let Ok(screen) = screen else {
        return groups.iter().map(|g| (Status::Unknown, vec![Running::Unknown; g.items.len()])).collect();
    };
    s.settle(screen);
    groups.iter().map(|g| {
        let present = g.items.iter()
            .filter(|saved| matches!(resolve(&saved.item, &g.id, s, screen), Match::One(f) if f.sure))
            .count();
        let status = match present {
            0 => Status::Closed,
            n if n == g.items.len() => Status::Open,
            _ => Status::Partly,
        };
        let items = g.items.iter().map(|Saved { item, .. }| {
            if screen.unknown(item).is_some() { Running::Unknown }
            else if screen.running(item) || !matches!(resolve(item, &g.id, s, screen), Match::Missing) { Running::Yes }
            else if matches!(item, Item::App { app } if screen.background.iter().any(|b| b.eq_ignore_ascii_case(app))) { Running::Background }
            else { Running::No }
        }).collect();
        (status, items)
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::Turn;
    use crate::model::Rect;
    use crate::platform::Seen;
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
        running: RefCell<Vec<String>>,
        background: RefCell<Vec<String>>,
        /// Its windows are on another desktop.
        hidden: Cell<bool>,
        /// Runs once a window was asked to close.
        asked: RefCell<Option<Box<dyn Fn()>>>,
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
        fn windows(&self) -> Result<Seen, String> {
            Ok(Seen { windows: self.windows.borrow().clone(), stuck: self.stuck.borrow().clone(), running: self.running.borrow().clone(), background: self.background.borrow().clone() })
        }
        // Sees no more than it has to, as on the Mac.
        fn windows_for(&self, items: &[&Item]) -> Result<Seen, String> {
            let apps = crate::matching::apps_of(items);
            let mut seen = Platform::windows(self)?;
            seen.windows.retain(|w| apps.as_ref().is_none_or(|a| a.contains(&w.app.as_str())));
            Ok(seen)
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
        fn find_opened(&self, item: &Item, before: &HashSet<WindowId>, _: bool) -> Result<Option<WindowId>, String> {
            self.log.borrow_mut().push(format!("wait {}", app_of(item)));
            Ok(crate::matching::find_opened(item, &self.windows.borrow(), before, true))
        }
        fn place(&self, _: WindowId, _: Rect) -> Result<(), String> { Ok(()) }
        fn close(&self, id: WindowId) -> Result<(), String> {
            let refused = self.refuses.borrow().clone();
            self.windows.borrow_mut().retain(|w| w.id != id || Some(&w.app) == refused.as_ref());
            if let Some(asked) = &*self.asked.borrow() { asked(); }
            Ok(())
        }
        fn is_open(&self, id: WindowId) -> bool { self.windows.borrow().iter().any(|w| w.id == id) }
        fn quit_if_no_windows(&self, app: &str) -> bool { self.quit.borrow_mut().push(app.into()); !self.hidden.get() }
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
    fn open(g: &Group, s: &mut Session, f: &Fake) -> Vec<Failure> { open_group(g, std::slice::from_ref(g), s, f, f, &Job::default()) }
    fn close(g: &Group, s: &mut Session, f: &Fake, d: CloseDecision) -> CloseOutcome { close_group(g, false, s, f, f, d, &Job::default()) }
    fn close_item(item: Item, s: &mut Session, f: &Fake) -> CloseOutcome {
        close_group(&group("g", vec![item]), true, s, f, f, CloseDecision::Ask, &Job::default())
    }
    fn running(g: &Group, s: &mut Session, f: &Fake) -> Vec<Running> {
        statuses(std::slice::from_ref(g), s, &Screen::read(f, f)).remove(0).1
    }
    fn status(g: &Group, s: &mut Session, p: &Fake, b: &Fake) -> Status {
        statuses(std::slice::from_ref(g), s, &Screen::read(p, b)).remove(0).0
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
        assert!(failures.len() == 1 && failures[0].reason.contains("the browser cannot be read"));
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
        let failures = open_group(&b, &[a, extra, never_opened, b.clone()], &mut s, &f, &f, &Job::default());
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
        assert_eq!(open_group(&b, &all, &mut s, &f, &f, &Job::default()), vec![]);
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

    #[test]
    fn each_item_says_whether_it_runs_whoever_opened_it() {
        let (f, mut s) = (Fake::default(), Session::default());
        f.add("Notes", "", None);
        f.add("Notes", "", None);
        f.running.borrow_mut().push("Music".into()); // no window here
        f.stuck.borrow_mut().push("Mail".into());
        let g = group("g", vec![app("Notes"), app("Music"), app("Mail"), app("Maps"), tabs(&["a"])]);
        assert_eq!(running(&g, &mut s, &f), [Running::Yes, Running::Yes, Running::Unknown, Running::No, Running::No]);
        f.browser_down.set(true);
        assert_eq!(running(&g, &mut s, &f)[4], Running::Unknown);
    }

    #[test]
    fn one_item_closes_alone_and_the_rest_stays_the_groups() {
        let (f, mut s) = (Fake::default(), Session::default());
        let g = group("g", vec![app("Notes"), app("Maps")]);
        open(&g, &mut s, &f);
        assert_eq!(close_item(app("Notes"), &mut s, &f), CloseOutcome::Closed);
        assert!(!f.has("Notes") && f.has("Maps"));
        assert_eq!(status(&g, &mut s, &f, &f), Status::Partly);
        assert_eq!(close_item(app("Maps"), &mut s, &f), CloseOutcome::Closed);
        assert!(!s.is_open("g"));
    }

    #[test]
    fn an_app_the_user_points_at_closes_even_if_anchor_did_not_open_it() {
        let (f, mut s) = (Fake::default(), Session::default());
        for _ in 0..2 { f.add("Notes", "", None); }
        assert_eq!(close_item(app("Notes"), &mut s, &f), CloseOutcome::Closed);
        assert!(!f.has("Notes"));
        // Several browser windows would lose many tabs at once.
        for _ in 0..2 { f.add("Safari", "", None); }
        assert!(matches!(close_item(app("Safari"), &mut s, &f), CloseOutcome::Failed(_)));
        f.windows.borrow_mut().pop();
        assert_eq!(close_item(app("Safari"), &mut s, &f), CloseOutcome::Closed);
    }

    #[test]
    fn closing_one_item_leaves_another_groups_window_and_says_so() {
        let (f, mut s) = (Fake::default(), Session::default());
        open(&group("other", vec![app("Notes")]), &mut s, &f);
        let mut mine = Session::default();
        std::mem::swap(&mut mine, &mut s);
        assert!(matches!(close_item(app("Notes"), &mut mine, &f), CloseOutcome::Failed(_)));
        assert!(f.has("Notes"));
    }

    #[test]
    fn an_app_without_windows_here_is_asked_to_quit() {
        let (f, mut s) = (Fake::default(), Session::default());
        f.running.borrow_mut().push("Music".into());
        assert_eq!(close_item(app("Music"), &mut s, &f), CloseOutcome::Closed);
        assert_eq!(*f.quit.borrow(), ["Music"]);
        f.hidden.set(true);
        let CloseOutcome::Failed(failures) = close_item(app("Music"), &mut s, &f) else { panic!() };
        assert!(failures[0].reason.contains("another desktop"));
    }

    #[test]
    fn a_group_never_closes_a_browser_saved_without_its_tabs() {
        let (f, mut s) = (Fake::default(), Session::default());
        let g = group("g", vec![app("Safari")]);
        open(&g, &mut s, &f);
        f.add("Google Chrome", "", None);
        let chrome = group("c", vec![app("Google Chrome")]);
        s.own("c", &chrome.items[0].item, Handle::App(f.windows.borrow()[1].id));
        for g in [g, chrome] {
            assert!(matches!(close(&g, &mut s, &f, CloseDecision::Ask), CloseOutcome::Failed(_)));
        }
        assert_eq!(f.windows.borrow().len(), 2);
    }

    #[test]
    fn a_cancelled_job_opens_and_closes_nothing_more() {
        let (f, mut s) = (Fake::default(), Session::default());
        let g = group("g", vec![app("Notes"), app("Maps")]);
        open(&g, &mut s, &f);
        let turn = Turn::default();
        let stopped = turn.begin(Job::default()).ok().unwrap();
        turn.cancel();
        let out = close_group(&g, false, &mut s, &f, &f, CloseDecision::Ask, &stopped.job);
        assert_eq!(out, CloseOutcome::Failed(vec![]));
        assert_eq!(status(&g, &mut s, &f, &f), Status::Open);
        let more = group("m", vec![app("Mail")]);
        assert_eq!(open_group(&more, std::slice::from_ref(&more), &mut s, &f, &f, &stopped.job), vec![]);
        assert!(!f.has("Mail"));
    }

    #[test]
    fn an_app_that_never_shows_a_window_is_given_up_on() {
        let (f, mut s) = (Fake::default(), Session::default());
        // Opening Chrome as an app shows nothing in this fake.
        let failures = open(&group("g", vec![app("Google Chrome"), app("Notes")]), &mut s, &f);
        assert!(failures.len() == 1 && failures[0].reason.contains("no new window"));
        assert!(f.has("Notes"));
    }

    /// Thousands of random clicks on a computer that keeps misbehaving.
    #[test]
    fn mashing_buttons_never_breaks_the_groups_or_loses_unsaved_tabs() {
        use crate::commands::Core;
        for seed in 1..=60u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut roll = move |sides: usize| {
                state ^= state << 13; state ^= state >> 7; state ^= state << 17;
                (state % sides as u64) as usize
            };
            let file = std::env::temp_dir().join(format!("wg-mash-{}-{seed}.json", std::process::id()));
            let _ = std::fs::remove_file(&file);
            let _ = std::fs::remove_file(file.with_extension("open.json"));
            let (f, mut core) = (Fake::default(), Core::new(file.clone()));
            let any = |roll: &mut dyn FnMut(usize) -> usize| match roll(8) {
                0 => app("Notes"), 1 => app("Maps"), 2 => app("Safari"), 3 => app("Google Chrome"),
                4 => tabs(&["a", "b"]), 5 => tabs(&[]),
                6 => Item::VsCode { folder: folder("mash") },
                _ => Item::VsCode { folder: Default::default() },
            };
            for step in 0..150 {
                let ids: Vec<String> = core.store.as_ref().unwrap().groups.iter().map(|g| g.id.clone()).collect();
                let id = if ids.is_empty() { "none".to_string() } else { ids[roll(ids.len())].clone() };
                let item = [None, Some(any(&mut roll))][roll(2)].clone();
                let (turn, cancel) = (Turn::default(), roll(8) == 0);
                let running = turn.begin(Job::default()).ok().unwrap();
                if cancel { turn.cancel(); }
                let precious = |f: &Fake| f.chrome.borrow().iter().flat_map(|w| w.tabs.clone()).filter(|t| t.starts_with("new")).count();
                let before = precious(&f);
                match roll(16) {
                    0 | 1 if ids.len() < 4 => {
                        let items = (0..1 + roll(5)).map(|_| any(&mut roll)).collect();
                        let mut g = group("", items);
                        g.name = "x".into();
                        g.close_others = roll(2) == 0;
                        // Handles from nowhere: a window that closed while the user was saving.
                        let picked = (0..roll(7)).map(|_| [None, Some(Handle::App(WindowId(100 + roll(40) as u64)))][roll(2)]).collect();
                        core.save(g, picked).unwrap();
                    }
                    2 if roll(3) == 0 => { let _ = core.delete(&id); }
                    3 => { f.add(["Notes", "Maps", "Safari", "Code"][roll(4)], "", None); }
                    4 => { let n = f.windows.borrow().len(); if n > 0 { f.windows.borrow_mut().remove(roll(n)); } }
                    5 => { let mut c = f.chrome.borrow_mut(); let n = c.len(); if n > 0 { c[roll(n)].tabs.push(format!("new{step}")); } }
                    6 => f.browser_down.set(roll(2) == 0),
                    7 => *f.stuck.borrow_mut() = if roll(2) == 0 { vec!["Notes".into()] } else { vec![] },
                    8 => *f.refuses.borrow_mut() = (roll(2) == 0).then(|| "Maps".into()),
                    9 => { f.hidden.set(roll(2) == 0); *f.running.borrow_mut() = if roll(2) == 0 { vec!["Notes".into()] } else { vec![] }; }
                    10 => core = Core::new(file.clone()), // quit and opened again
                    11 | 12 => { let _ = core.open(&id, item.as_ref(), &f, &f, &running.job); }
                    _ => {
                        let how = ["ask", "keep", "nonsense"][roll(3)];
                        let _ = core.close(&id, item.as_ref(), how, &f, &f, &running.job);
                        assert_eq!(precious(&f), before, "seed {seed} step {step}: closed a tab nobody saved");
                    }
                }
                let screen = Screen::read(&f, &f);
                for view in core.view(&screen) {
                    assert_eq!(view.items.len(), view.group.items.len());
                    assert_eq!(view.windows.len(), view.group.items.len());
                    assert!(!view.group.items.is_empty());
                    for (at, a) in view.group.items.iter().enumerate() {
                        assert!(view.group.items[..at].iter().all(|b| a.item != b.item), "seed {seed}: the same item twice");
                    }
                }
            }
            assert!(crate::model::Store::load(&file).is_ok());
            let _ = std::fs::remove_file(&file);
            let _ = std::fs::remove_file(file.with_extension("open.json"));
        }
    }

    #[test]
    fn cancel_does_not_wait_for_an_app_that_asks_to_save() {
        let (f, mut s, turn) = (Fake::default(), Session::default(), std::rc::Rc::new(Turn::default()));
        f.add("Maps", "", None);
        *f.refuses.borrow_mut() = Some("Maps".into());
        let g = group("g", vec![app("Maps")]);
        let running = turn.begin(Job::default()).ok().unwrap();
        // Out of time without Cancel: the user hears why.
        assert!(matches!(close_group(&g, true, &mut s, &f, &f, CloseDecision::Ask, &running.job),
            CloseOutcome::Failed(why) if why.len() == 1));
        let button = turn.clone();
        *f.asked.borrow_mut() = Some(Box::new(move || button.cancel()));
        assert_eq!(close_group(&g, true, &mut s, &f, &f, CloseDecision::Ask, &running.job), CloseOutcome::Failed(vec![]));
        assert!(f.has("Maps"));
    }

    #[test]
    fn an_app_in_the_tray_runs_but_can_only_be_opened() {
        let (f, mut s) = (Fake::default(), Session::default());
        *f.background.borrow_mut() = vec!["slack".into()];
        let groups = [group("g", vec![app("Slack"), app("Notes")])];
        let items = |f: &Fake, s: &mut Session| statuses(&groups, s, &Screen::read(f, f)).remove(0).1;
        assert_eq!(items(&f, &mut s), [Running::Background, Running::No]);
        f.add("Slack", "", None);
        assert_eq!(items(&f, &mut s), [Running::Yes, Running::No]);
    }
}
