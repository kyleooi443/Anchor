//! Command logic without Tauri, so it can be tested with fakes.
use crate::job::Job;
use crate::matching::{app_of, file_path, folder_of, guess_folder, label, titled};
use crate::model::{Group, Item, Rect, Saved, Store};
use crate::platform::{Browser, ChromeWindow, Platform, Window, WindowId};
use crate::switcher::{chrome_window, close_group, open_group, statuses, CloseDecision, CloseOutcome, Failure, Handle, Running, Screen, Session, Status};
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

// An empty folder is unknown. The user can choose it, or save just the app.
fn item_for(window: &Window) -> Item {
    let path = window.document.as_deref().and_then(file_path).map(PathBuf::from);
    let folder = path.clone().filter(|p| p.is_dir());
    let app = window.app.clone();
    match app.to_lowercase().as_str() {
        "code" => Item::VsCode { folder: guess_folder(window.document.as_deref(), &window.title).unwrap_or_default() },
        "terminal" | "windowsterminal" if folder.is_some() || cfg!(windows) =>
            Item::Terminal { folder: folder.unwrap_or_default() },
        "finder" | "explorer" if folder.is_some() || cfg!(windows) =>
            Item::FileManager { folder: folder.unwrap_or_default() },
        _ => match path.filter(|p| p.is_file()) {
            Some(path) => Item::Document { app, path },
            None => Item::App { app },
        },
    }
}

/// The item for an app that may have no window yet, so its tabs or folder are still to be chosen.
pub fn item_for_app(app: String) -> Item {
    if app == "Google Chrome" { return Item::Chrome { tabs: vec![] }; }
    item_for(&Window { id: WindowId(0), app, title: String::new(), document: None, frame: Rect::default(), tabs: 1 })
}

/// One window on the save screen.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Row {
    pub saved: Saved,
    pub window: Handle,
    pub title: String,
    /// Ids of the open groups that use this window.
    pub used_by: Vec<String>,
}

/// What is on screen now. `own` is this app's names.
pub fn build_snapshot(apps: &[Window], chrome: &[ChromeWindow], own: &[String]) -> Vec<Row> {
    let row = |item, frame, window, title: &str| Row { saved: Saved { item, frame: Some(frame) }, window, title: title.into(), used_by: vec![] };
    let tabs = chrome.iter().filter(|w| !w.incognito)
        .map(|w| row(Item::Chrome { tabs: w.tabs.clone() }, w.frame, Handle::Chrome(w.id), ""));
    // Chrome's windows come from the extension, not from the window list.
    let others = apps.iter()
        .filter(|w| !own.contains(&w.app) && !["google chrome", "chrome"].contains(&w.app.to_lowercase().as_str()))
        .map(|w| row(item_for(w), w.frame, Handle::App(w.id), &w.title));
    let mut out: Vec<Row> = Vec::new();
    for new in tabs.chain(others) {
        // Two unknown folders are two different windows.
        let unknown = folder_of(&new.saved.item).is_some_and(|f| f.as_os_str().is_empty());
        if unknown || !out.iter().any(|r| r.saved.item == new.saved.item) {
            out.push(new);
        }
    }
    out
}

/// The item as the user left it: without a folder or tabs it is just the app.
fn without_blanks(item: Item) -> Item {
    let blank = match &item {
        Item::Chrome { tabs } => tabs.is_empty(),
        Item::VsCode { folder } | Item::Terminal { folder } | Item::FileManager { folder } => folder.as_os_str().is_empty(),
        Item::Document { .. } | Item::App { .. } => false,
    };
    if blank { Item::App { app: app_of(&item).into() } } else { item }
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub action: String,
    /// The item it is about, if not the whole group.
    pub item: Option<Item>,
    pub messages: Vec<String>,
    pub extra_tabs: Vec<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct GroupView {
    pub group: Group,
    pub status: &'static str,
    pub problem: Option<Report>,
    /// Whether each item runs.
    pub items: Vec<Running>,
    /// The Chrome window each item uses, so it stays the group's when its tabs are edited.
    pub windows: Vec<Option<Handle>>,
}

pub struct Core {
    pub store: Result<Store, String>,
    file: PathBuf,
    session: Session,
    open: Vec<String>,
    problems: HashMap<String, Report>,
}

fn open_file(groups: &std::path::Path) -> PathBuf { groups.with_extension("open.json") }

/// Asked by item, not by number: the window may still show the group as it was before an edit.
fn place(group: &Group, item: &Item) -> Result<usize, String> {
    group.items.iter().position(|s| &s.item == item).ok_or_else(|| "this group has changed; try again".into())
}

/// The group with only this item, if one is given.
fn only(mut group: Group, item: Option<&Item>) -> Result<Group, String> {
    if let Some(item) = item {
        let at = place(&group, item)?;
        group.items = vec![group.items.swap_remove(at)];
        group.close_others = false;
    }
    Ok(group)
}

impl Core {
    pub fn new(file: PathBuf) -> Core {
        let store = Store::load(&file);
        // Which groups were open when the app last ran. Without it they only look closed.
        let open: Vec<String> = std::fs::read_to_string(open_file(&file)).ok()
            .and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let session = store.as_ref().map(|s| Session::restore(&open, &s.groups)).unwrap_or_default();
        Core { store, file, session, open, problems: HashMap::new() }
    }

    fn remember_open(&mut self) {
        let open = self.session.open_ids();
        if open != self.open {
            // Losing this only means the groups look closed after a restart.
            let _ = serde_json::to_string(&open).map(|t| std::fs::write(open_file(&self.file), t));
            self.open = open;
        }
    }

    pub fn snapshot(&self, apps: &[Window], chrome: &[ChromeWindow], own: &[String]) -> Vec<Row> {
        let mut rows = build_snapshot(apps, chrome, own);
        let saved: Vec<&Item> = self.store.iter().flat_map(|s| &s.groups).flat_map(|g| &g.items).map(|s| &s.item)
            .filter(|item| folder_of(item).is_some()).collect();
        for row in &mut rows {
            // Windows does not say which folder a window shows, so use the one it was saved with.
            let item = &row.saved.item;
            let same_app = |known: &&Item| app_of(known) == app_of(item) && folder_of(known).is_some();
            if folder_of(item).is_none_or(|f| f.as_os_str().is_empty()) {
                let mut named = saved.iter().copied().filter(same_app).filter(|known| titled(known, &row.title));
                let known = self.session.item_of(row.window).filter(same_app).or_else(|| {
                    // Two saved folders of this name: the user has to say which.
                    named.next().filter(|first| named.all(|other| other == *first))
                });
                if let Some(known) = known { row.saved.item = known.clone(); }
            }
            row.used_by = self.session.owners(row.window).into_iter().map(String::from).collect();
        }
        rows
    }

    /// Saves from the save screen. `windows` are the windows behind the items, where known:
    /// the user picked exactly those, so they become the group's. Gives its id.
    pub fn save(&mut self, mut group: Group, mut windows: Vec<Option<Handle>>) -> Result<String, String> {
        windows.resize(group.items.len(), None);
        let mut kept: Vec<(Saved, Option<Handle>)> = Vec::new();
        for (saved, window) in group.items.into_iter().zip(windows) {
            let saved = Saved { item: without_blanks(saved.item), ..saved };
            if !kept.iter().any(|(other, _)| other.item == saved.item) { kept.push((saved, window)); }
        }
        let windows: Vec<Option<Handle>>;
        (group.items, windows) = kept.into_iter().unzip();
        let id = self.save_group(group)?;
        let group = self.group(&id)?;
        self.session.keep_only(&group);
        self.problems.remove(&id); // it was about the group before this edit
        for (saved, window) in group.items.iter().zip(windows) {
            if let Some(window) = window {
                self.session.own(&id, &saved.item, window);
            }
        }
        self.remember_open();
        Ok(id)
    }

    fn group(&self, id: &str) -> Result<Group, String> {
        self.store.as_ref()?.groups.iter().find(|g| g.id == id).cloned().ok_or_else(|| "no such group".into())
    }

    /// Adds a group (empty id) or replaces one; the old version is kept.
    fn save_group(&mut self, mut group: Group) -> Result<String, String> {
        let store = self.store.as_ref().map_err(|e| format!("saving is disabled: {e}"))?;
        // Characters that are invisible or turn the text around: the menu would show a blank or scrambled name.
        // The two joiners stay, because emoji and some languages need them.
        let joiner = |c: char| matches!(c, '\u{200c}' | '\u{200d}');
        group.name.retain(|c| joiner(c) || !(c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')));
        group.name = group.name.trim().into();
        if group.name.chars().all(|c| joiner(c) || c.is_whitespace()) {
            return Err("Give the group a name.".into());
        }
        if group.items.is_empty() {
            return Err("Tick at least one window.".into());
        }
        if group.id.is_empty() {
            let mut n = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
            while store.groups.iter().any(|g| g.id == n.to_string()) {
                n += 1;
            }
            group.id = n.to_string();
        }
        let id = group.id.clone();
        self.write(|store| store.upsert(group))?;
        Ok(id)
    }

    fn write(&mut self, edit: impl FnOnce(&mut Store)) -> Result<(), String> {
        let store = self.store.as_ref()?;
        // Change a copy, so a failed write leaves memory and disk the same.
        let mut next = Store { groups: store.groups.clone(), previous: store.previous.clone() };
        edit(&mut next);
        next.save(&self.file)?;
        self.store = Ok(next);
        Ok(())
    }

    /// Its open windows stay open.
    pub fn delete(&mut self, id: &str) -> Result<(), String> {
        self.group(id)?;
        self.write(|store| {
            store.groups.retain(|g| g.id != id);
            store.previous.remove(id);
        })?;
        self.session.forget(id);
        self.problems.remove(id);
        self.remember_open();
        Ok(())
    }

    /// `group` holds only the item, if it is about one.
    fn report(&mut self, id: &str, action: &str, item: Option<Item>, group: &Group, failures: Vec<Failure>, extra_tabs: Vec<String>) {
        let messages: Vec<String> = failures.into_iter().map(|f| match group.items.get(f.item) {
            // A "close the other groups" failure is not about one of this group's items.
            Some(saved) if !f.reason.contains(" stays open: ") => format!("{}: {}", label(&saved.item), f.reason),
            _ => f.reason,
        }).collect();
        if messages.is_empty() && extra_tabs.is_empty() {
            self.problems.remove(id);
        } else {
            self.problems.insert(id.into(), Report { action: action.into(), item, messages, extra_tabs });
        }
    }

    pub fn problem(&self, id: &str) -> Option<&Report> { self.problems.get(id) }

    /// `item` opens only that one.
    pub fn open(&mut self, id: &str, item: Option<&Item>, p: &dyn Platform, b: &dyn Browser, job: &Job) -> Result<(), String> {
        let group = only(self.group(id)?, item)?;
        let all = self.store.as_ref()?.groups.clone();
        let failures = open_group(&group, &all, &mut self.session, p, b, job);
        self.report(id, "open", item.cloned(), &group, failures, vec![]);
        self.remember_open();
        Ok(())
    }

    /// `item` closes only that one. `how` is "ask", "keep", "close" or "update".
    pub fn close(&mut self, id: &str, item: Option<&Item>, how: &str, p: &dyn Platform, b: &dyn Browser, job: &Job) -> Result<(), String> {
        let mut group = self.group(id)?;
        // "update" changes the item, so follow it by its place.
        let at = item.map(|item| place(&group, item)).transpose()?;
        let decision = match how {
            "keep" => CloseDecision::KeepExtra,
            // Only the tabs the user was shown.
            "close" => CloseDecision::CloseAnyway(
                self.problems.get(id).map(|p| p.extra_tabs.clone()).unwrap_or_default()),
            "ask" => CloseDecision::Ask,
            "update" => {
                let windows = b.windows()?;
                let mut used = Vec::new();
                for (index, saved) in group.items.iter_mut().enumerate() {
                    if at.is_some_and(|at| at != index) { continue; }
                    let Some(found) = chrome_window(&saved.item, id, &self.session, &windows) else { continue };
                    if let Some(w) = windows.iter().find(|w| w.id == found) {
                        saved.item = Item::Chrome { tabs: w.tabs.clone() };
                        used.push((saved.item.clone(), Handle::Chrome(found)));
                    }
                }
                self.save_group(group.clone())?;
                for (item, window) in used {
                    self.session.own(id, &item, window);
                }
                self.session.keep_only(&group);
                // Ask again: a window whose tabs were not saved is then still not closed.
                CloseDecision::Ask
            }
            other => return Err(format!("unknown choice: {other}")),
        };
        let item = at.map(|at| group.items[at].item.clone());
        let group = only(group, item.as_ref())?;
        let (failures, extra) = match close_group(&group, item.is_some(), &mut self.session, p, b, decision, job) {
            CloseOutcome::Closed => (vec![], vec![]),
            CloseOutcome::NeedsDecision { extra_tabs } => (vec![], extra_tabs),
            CloseOutcome::Failed(failures) => (failures, vec![]),
        };
        self.report(id, "close", item, &group, failures, extra);
        self.remember_open();
        Ok(())
    }

    pub fn view(&mut self, screen: &Result<Screen, String>) -> Vec<GroupView> {
        let groups = self.store.as_ref().map(|s| s.groups.clone()).unwrap_or_default();
        let statuses = statuses(&groups, &mut self.session, screen);
        groups.into_iter().zip(statuses).map(|(g, (status, items))| GroupView {
            items,
            status: match status {
                Status::Open => "open",
                Status::Partly => "partly open",
                Status::Closed => "closed",
                Status::Unknown => "unknown",
            },
            problem: self.problems.get(&g.id).cloned(),
            windows: g.items.iter()
                .map(|s| self.session.known(&g.id, &s.item).filter(|h| matches!(h, Handle::Chrome(_)))).collect(),
            group: g,
        }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Seen;
    use std::cell::RefCell;

    fn temp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("wg-cmd-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        let _ = std::fs::remove_file(&p);
        p
    }
    fn window(app: &str, title: &str, document: Option<String>) -> Window {
        Window { id: WindowId(1), app: app.into(), title: title.into(), document,
                 frame: Rect { x: 1, y: 2, w: 3, h: 4 }, tabs: 1 }
    }
    fn chrome(id: i64, tabs: &[&str], incognito: bool) -> ChromeWindow {
        ChromeWindow { id, tabs: tabs.iter().map(|t| t.to_string()).collect(), frame: Rect::default(), incognito }
    }

    #[derive(Default)]
    struct Fake(RefCell<Vec<ChromeWindow>>);
    impl Platform for Fake {
        fn windows(&self) -> Result<Seen, String> { Ok(Seen::default()) }
        fn open(&self, _: &Item) -> Result<(), String> { Err("nope".into()) }
        fn place(&self, _: WindowId, _: Rect) -> Result<(), String> { Ok(()) }
        fn close(&self, _: WindowId) -> Result<(), String> { Ok(()) }
        fn is_open(&self, _: WindowId) -> bool { false }
        fn quit_if_no_windows(&self, _: &str) -> bool { false }
    }
    impl Browser for Fake {
        fn windows(&self) -> Result<Vec<ChromeWindow>, String> { Ok(self.0.borrow().clone()) }
        fn open(&self, tabs: &[String], _: Option<Rect>) -> Result<i64, String> {
            self.0.borrow_mut().push(ChromeWindow { id: 9, tabs: tabs.to_vec(), frame: Rect::default(), incognito: false });
            Ok(9)
        }
        fn close(&self, id: i64) -> Result<(), String> { self.0.borrow_mut().retain(|w| w.id != id); Ok(()) }
    }

    fn group(name: &str, items: Vec<Item>) -> Group {
        Group { id: String::new(), name: name.into(), close_others: false,
                items: items.into_iter().map(|item| Saved { item, frame: None }).collect() }
    }
    fn tabs(t: &[&str]) -> Item { Item::Chrome { tabs: t.iter().map(|s| s.to_string()).collect() } }

    #[test]
    fn snapshot_classifies_windows_and_keeps_frames() {
        let dir = temp("snap");
        std::fs::create_dir_all(dir.join("proj")).unwrap();
        std::fs::write(dir.join("proj/a.pdf"), "").unwrap();
        let url = |p: &str| Some(format!("file://{}", dir.join(p).display()));
        let apps = [
            window("Code", "a.pdf — proj", url("proj/a.pdf")),
            window("Preview", "a.pdf", url("proj/a.pdf")),
            window("Terminal", "zsh", url("proj")),
            window("Finder", "proj", url("proj")),
            window("Notes", "n", None),
            window("Notes", "m", None),
            window("Google Chrome", "c", None),
            window("app", "Anchor", None),
        ];
        let out = build_snapshot(&apps, &[chrome(1, &["u"], false), chrome(2, &["secret"], true)], &["app".into()]);
        let items: Vec<Item> = out.iter().map(|r| r.saved.item.clone()).collect();
        assert_eq!(items, vec![
            tabs(&["u"]),
            Item::VsCode { folder: dir.join("proj") },
            Item::Document { app: "Preview".into(), path: dir.join("proj/a.pdf") },
            Item::Terminal { folder: dir.join("proj") },
            Item::FileManager { folder: dir.join("proj") },
            Item::App { app: "Notes".into() },
        ]);
        assert_eq!(out[1].saved.frame, Some(Rect { x: 1, y: 2, w: 3, h: 4 }));
    }

    #[test]
    fn snapshot_leaves_an_unknown_code_folder_empty() {
        let out = build_snapshot(&[window("Code", "Welcome", None)], &[], &[]);
        assert_eq!(out[0].saved.item, Item::VsCode { folder: PathBuf::new() });
    }

    #[test]
    fn new_groups_get_unique_ids_and_are_written() {
        let file = temp("ids.json");
        let mut core = Core::new(file.clone());
        core.save_group(group("A", vec![tabs(&["a"])])).unwrap();
        core.save_group(group("B", vec![tabs(&["b"])])).unwrap();
        let saved = Store::load(&file).unwrap().groups;
        assert_eq!(saved.len(), 2);
        assert!(!saved[0].id.is_empty() && saved[0].id != saved[1].id);
    }

    #[test]
    fn unfinished_groups_are_refused() {
        let mut core = Core::new(temp("bad.json"));
        assert!(core.save_group(group(" ", vec![tabs(&["a"])])).is_err());
        assert!(core.save_group(group("A", vec![])).is_err());
    }

    #[test]
    fn a_name_has_to_be_visible() {
        let mut core = Core::new(temp("names.json"));
        for name in ["\u{202e}\u{0}", "\u{200b} \u{200d}", "\n\t"] {
            assert!(core.save_group(group(name, vec![tabs(&["a"])])).is_err(), "{name:?}");
        }
        core.save_group(group(" De\u{202e}sign\n👩‍💻 ", vec![tabs(&["a"])])).unwrap();
        assert_eq!(core.store.as_ref().unwrap().groups[0].name, "Design👩‍💻");
    }

    #[test]
    fn a_folder_or_tab_is_optional_and_leaves_just_the_app() {
        let mut core = Core::new(temp("just-apps.json"));
        let code = || Item::VsCode { folder: PathBuf::new() };
        let picked = [1, 2, 3, 4].map(|id| Some(Handle::App(WindowId(id)))).to_vec();
        core.save(group("A", vec![code(), code(), Item::Terminal { folder: PathBuf::new() }, tabs(&[])]), picked).unwrap();
        let saved = core.store.as_ref().unwrap().groups[0].clone();
        let app = |name: &str| Item::App { app: name.into() };
        // One app is one item, however many of its windows were ticked.
        assert_eq!(saved.items.iter().map(|s| s.item.clone()).collect::<Vec<_>>(), [app("Code"), app("Terminal"), app("Google Chrome")]);
        // Each item still belongs with the window it was picked from.
        assert_eq!(core.session.known(&saved.id, &app("Terminal")), Some(Handle::App(WindowId(3))));
    }

    #[test]
    fn a_window_keeps_the_folder_it_was_saved_with() {
        // As on Windows, where a window does not say which folder it shows.
        let mut core = Core::new(temp("folders.json"));
        let folder = |name: &str| PathBuf::from("/u").join(name);
        core.save(group("A", vec![Item::Terminal { folder: folder("api") }]), vec![Some(Handle::App(WindowId(1)))]).unwrap();
        core.save(group("B", vec![Item::VsCode { folder: folder("web") }]), vec![None]).unwrap();
        let mut windows = [window("Terminal", "zsh", None), window("Code", "a.js - web - Visual Studio Code", None),
            window("Code", "b.js - other - Visual Studio Code", None)];
        for (id, window) in (1..).zip(&mut windows) { window.id = WindowId(id); }
        let items: Vec<Item> = core.snapshot(&windows, &[], &[]).into_iter().map(|r| r.saved.item)
            // Off Windows a terminal without a folder is a plain app.
            .map(|item| if item == (Item::App { app: "Terminal".into() }) { panic!("folder lost") } else { item }).collect();
        assert_eq!(items, [Item::Terminal { folder: folder("api") }, Item::VsCode { folder: folder("web") },
            Item::VsCode { folder: PathBuf::new() }]);
    }

    #[test]
    fn corrupt_file_disables_saving_and_is_left_alone() {
        let file = temp("corrupt.json");
        std::fs::write(&file, "not json").unwrap();
        let mut core = Core::new(file.clone());
        assert!(core.store.is_err());
        assert!(core.save_group(group("A", vec![tabs(&["a"])])).is_err());
        assert_eq!(std::fs::read_to_string(file).unwrap(), "not json");
    }

    fn opened(name: &str) -> (Core, Fake, String) {
        let (mut core, fake) = (Core::new(temp(name)), Fake::default());
        core.save_group(group("A", vec![tabs(&["a"])])).unwrap();
        let id = core.store.as_ref().unwrap().groups[0].id.clone();
        core.open(&id, None, &fake, &fake, &Job::default()).unwrap();
        (core, fake, id)
    }

    #[test]
    fn a_picked_app_becomes_the_item_its_windows_would_be() {
        assert_eq!(item_for_app("Google Chrome".into()), tabs(&[]));
        assert_eq!(item_for_app("Code".into()), Item::VsCode { folder: PathBuf::new() });
        assert_eq!(item_for_app("Notes".into()), Item::App { app: "Notes".into() });
    }

    #[test]
    fn deleting_a_group_leaves_its_windows_and_the_other_groups() {
        let (mut core, fake, id) = opened("delete.json");
        core.save_group(group("B", vec![Item::App { app: "Notes".into() }])).unwrap();
        let other = core.store.as_ref().unwrap().groups[1].id.clone();
        core.open(&other, None, &fake, &fake, &Job::default()).unwrap(); // fails, so it has a problem to keep
        let mut edited = core.group(&id).unwrap();
        edited.name = "A2".into();
        core.save_group(edited).unwrap(); // leaves an older version
        core.delete(&id).unwrap();
        let view = core.view(&Screen::read(&fake, &fake));
        assert_eq!(view.iter().map(|g| g.group.id.clone()).collect::<Vec<_>>(), [other.clone()]);
        assert!(view[0].problem.is_some());
        assert_eq!(fake.0.borrow().len(), 1);
        assert!(core.snapshot(&[], &fake.0.borrow(), &[])[0].used_by.is_empty());
        assert!(core.delete(&id).is_err());
        let saved = Store::load(&core.file).unwrap();
        assert_eq!((saved.groups.len(), saved.groups[0].id.clone(), saved.previous.len()), (1, other, 0));
        assert_eq!(std::fs::read_to_string(open_file(&core.file)).unwrap(), "[]");
    }

    #[test]
    fn a_failed_save_keeps_the_deleted_group() {
        let (mut core, fake, id) = opened("delete-fails.json");
        core.file = temp("no-such-folder").join("groups.json");
        assert!(core.delete(&id).is_err());
        let view = core.view(&Screen::read(&fake, &fake));
        assert_eq!((view.len(), view[0].status), (1, "open"));
        assert_eq!(core.snapshot(&[], &fake.0.borrow(), &[])[0].used_by, [id]);
    }

    #[test]
    fn a_group_keeps_its_open_window_when_its_tabs_are_edited() {
        let (mut core, fake, _) = opened("edit-tabs.json");
        let shown = core.view(&Screen::read(&fake, &fake)).remove(0);
        assert_eq!(shown.windows, [Some(Handle::Chrome(9))]);
        let mut edited = shown.group;
        edited.items[0].item = tabs(&["a", "b", "c"]);
        core.save(edited, shown.windows).unwrap();
        assert_eq!(core.view(&Screen::read(&fake, &fake))[0].status, "open");
    }

    #[test]
    fn open_failures_are_reported_until_a_retry_works() {
        let (mut core, fake) = (Core::new(temp("retry.json")), Fake::default());
        core.save_group(group("A", vec![Item::App { app: "Notes".into() }])).unwrap();
        let id = core.store.as_ref().unwrap().groups[0].id.clone();
        core.open(&id, None, &fake, &fake, &Job::default()).unwrap();
        let problem = core.view(&Screen::read(&fake, &fake))[0].problem.clone().unwrap();
        assert_eq!((problem.action.as_str(), problem.messages), ("open", vec!["Notes: nope".to_string()]));
        assert_eq!(core.view(&Screen::read(&fake, &fake))[0].status, "closed");
    }

    #[test]
    fn keep_open_leaves_the_window_with_new_tabs() {
        let (mut core, fake, id) = opened("keep.json");
        fake.0.borrow_mut()[0].tabs.push("new".into());
        core.close(&id, None, "ask", &fake, &fake, &Job::default()).unwrap();
        assert_eq!(core.view(&Screen::read(&fake, &fake))[0].problem.as_ref().unwrap().extra_tabs, ["new"]);
        core.close(&id, None, "keep", &fake, &fake, &Job::default()).unwrap();
        assert_eq!(fake.0.borrow().len(), 1);
        assert!(core.view(&Screen::read(&fake, &fake))[0].problem.is_none());
    }

    #[test]
    fn update_saves_the_new_tabs_then_closes() {
        let (mut core, fake, id) = opened("update.json");
        fake.0.borrow_mut()[0].tabs.push("new".into());
        core.close(&id, None, "update", &fake, &fake, &Job::default()).unwrap();
        let store = core.store.as_ref().unwrap();
        assert_eq!(store.groups[0].items[0].item, tabs(&["a", "new"]));
        assert_eq!(store.previous[&id].items[0].item, tabs(&["a"]));
        assert!(fake.0.borrow().is_empty());
    }

    #[test]
    fn update_follows_the_groups_own_window_not_a_similar_one() {
        let (mut core, fake, id) = opened("lost.json");
        fake.0.borrow_mut()[0].tabs = vec!["x".into()]; // the group's window moved on
        fake.0.borrow_mut().push(chrome(50, &["a"], false)); // a personal window now looks like the group
        core.close(&id, None, "ask", &fake, &fake, &Job::default()).unwrap();
        core.close(&id, None, "update", &fake, &fake, &Job::default()).unwrap();
        assert_eq!(core.store.as_ref().unwrap().groups[0].items[0].item, tabs(&["x"]));
        assert_eq!(fake.0.borrow().iter().map(|w| w.id).collect::<Vec<_>>(), [50]);
    }

    #[test]
    fn saving_makes_the_picked_windows_the_groups() {
        let (file, fake) = (temp("own.json"), Fake::default());
        let mut core = Core::new(file.clone());
        fake.0.borrow_mut().extend([chrome(1, &["a"], false), chrome(2, &["b"], false)]);
        core.save(group("A", vec![tabs(&["a"])]), vec![Some(Handle::Chrome(1))]).unwrap();
        let id = core.store.as_ref().unwrap().groups[0].id.clone();
        let rows = core.snapshot(&[], &fake.0.borrow(), &[]);
        assert_eq!((rows[0].used_by.clone(), rows[1].used_by.len()), (vec![id.clone()], 0));
        // The group is still known to be open after the app restarts.
        let mut core = Core::new(file);
        core.view(&Screen::read(&fake, &fake));
        assert_eq!(core.snapshot(&[], &fake.0.borrow(), &[])[0].used_by, [id]);
    }

    #[test]
    fn one_item_opens_and_closes_and_its_problem_is_its_own() {
        let (mut core, fake) = (Core::new(temp("one.json")), Fake::default());
        let notes = Item::App { app: "Notes".into() };
        core.save_group(group("A", vec![Item::App { app: "Notes".into() }, tabs(&["a"]), tabs(&["b"])])).unwrap();
        let id = core.store.as_ref().unwrap().groups[0].id.clone();
        core.open(&id, Some(&tabs(&["a"])), &fake, &fake, &Job::default()).unwrap();
        let view = core.view(&Screen::read(&fake, &fake)).remove(0);
        assert_eq!((view.status, view.items, view.problem), ("partly open", vec![Running::No, Running::Yes, Running::No], None));
        core.open(&id, Some(&notes), &fake, &fake, &Job::default()).unwrap();
        let problem = core.problem(&id).unwrap();
        assert_eq!((problem.item.clone(), problem.messages.clone()), (Some(notes.clone()), vec!["Notes: nope".to_string()]));
        // New tabs are saved for the closed item only.
        fake.0.borrow_mut()[0].tabs.push("new".into());
        core.close(&id, Some(&tabs(&["a"])), "ask", &fake, &fake, &Job::default()).unwrap();
        assert_eq!(core.problem(&id).unwrap().extra_tabs, ["new"]);
        core.close(&id, Some(&tabs(&["a"])), "update", &fake, &fake, &Job::default()).unwrap();
        assert!(fake.0.borrow().is_empty() && core.problem(&id).is_none());
        let items = &core.store.as_ref().unwrap().groups[0].items;
        assert_eq!((items.len(), &items[1].item, &items[2].item), (3, &tabs(&["a", "new"]), &tabs(&["b"])));
        assert!(core.open(&id, Some(&tabs(&["gone"])), &fake, &fake, &Job::default()).is_err());
    }

    #[test]
    fn editing_a_group_clears_its_old_problem() {
        let (mut core, fake) = (Core::new(temp("edited.json")), Fake::default());
        let id = core.save(group("A", vec![Item::App { app: "Notes".into() }]), vec![]).unwrap();
        core.open(&id, None, &fake, &fake, &Job::default()).unwrap();
        assert!(core.problem(&id).is_some());
        let edited = Group { id: id.clone(), ..group("A", vec![tabs(&["a"])]) };
        core.save(edited, vec![]).unwrap();
        assert!(core.problem(&id).is_none());
    }
}
