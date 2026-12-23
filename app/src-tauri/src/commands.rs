//! Command logic without Tauri, so it can be tested with fakes.
use crate::matching::{file_path, guess_folder};
use crate::model::{Group, Item, Rect, Saved, Store};
use crate::platform::{Browser, ChromeWindow, Platform, Window, WindowId};
use crate::switcher::{chrome_window, close_group, open_group, statuses, CloseDecision, CloseOutcome, Failure, Handle, Session, Status};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

// An empty folder means the user has to choose it before saving.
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

fn folder_of(item: &Item) -> Option<&Path> {
    match item {
        Item::VsCode { folder } | Item::Terminal { folder } | Item::FileManager { folder } => Some(folder),
        Item::Document { path, .. } => Some(path),
        Item::Chrome { .. } | Item::App { .. } => None,
    }
}

fn label(item: &Item) -> String {
    match item {
        Item::Chrome { .. } => "Chrome tabs".into(),
        Item::App { app } => app.clone(),
        other => folder_of(other).and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
    }
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Report { pub action: String, pub messages: Vec<String>, pub extra_tabs: Vec<String> }

#[derive(Serialize, Debug)]
pub struct GroupView {
    pub group: Group,
    pub status: &'static str,
    pub problem: Option<Report>,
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

fn open_file(groups: &Path) -> PathBuf { groups.with_extension("open.json") }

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
        for row in &mut rows {
            row.used_by = self.session.owners(row.window).into_iter().map(String::from).collect();
        }
        rows
    }

    /// Saves from the save screen. `windows` are the windows behind the items, where known:
    /// the user picked exactly those, so they become the group's.
    pub fn save(&mut self, group: Group, windows: Vec<Option<Handle>>) -> Result<(), String> {
        let id = self.save_group(group)?;
        let group = self.group(&id)?;
        self.session.keep_only(&group);
        for (saved, window) in group.items.iter().zip(windows) {
            if let Some(window) = window {
                self.session.own(&id, &saved.item, window);
            }
        }
        self.remember_open();
        Ok(())
    }

    fn group(&self, id: &str) -> Result<Group, String> {
        self.store.as_ref()?.groups.iter().find(|g| g.id == id).cloned().ok_or_else(|| "no such group".into())
    }

    /// Adds a group (empty id) or replaces one; the old version is kept.
    fn save_group(&mut self, mut group: Group) -> Result<String, String> {
        let store = self.store.as_ref().map_err(|e| format!("saving is disabled: {e}"))?;
        if group.name.trim().is_empty() {
            return Err("give the group a name".into());
        }
        if group.items.is_empty() {
            return Err("tick at least one item".into());
        }
        if group.items.iter().any(|s| folder_of(&s.item).is_some_and(|f| f.as_os_str().is_empty())) {
            return Err("choose a folder for each ticked item, or untick it".into());
        }
        if group.items.iter().any(|s| matches!(&s.item, Item::Chrome { tabs } if tabs.is_empty())) {
            return Err("add a tab to each ticked Chrome window, or untick it".into());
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

    fn report(&mut self, id: &str, action: &str, group: &Group, failures: Vec<Failure>, extra_tabs: Vec<String>) {
        let messages: Vec<String> = failures.into_iter().map(|f| match group.items.get(f.item) {
            // A "close the other groups" failure is not about one of this group's items.
            Some(saved) if !f.reason.contains(" stays open: ") => format!("{}: {}", label(&saved.item), f.reason),
            _ => f.reason,
        }).collect();
        if messages.is_empty() && extra_tabs.is_empty() {
            self.problems.remove(id);
        } else {
            self.problems.insert(id.into(), Report { action: action.into(), messages, extra_tabs });
        }
    }

    pub fn open(&mut self, id: &str, p: &dyn Platform, b: &dyn Browser) -> Result<(), String> {
        let group = self.group(id)?;
        let all = self.store.as_ref()?.groups.clone();
        let failures = open_group(&group, &all, &mut self.session, p, b);
        self.report(id, "open", &group, failures, vec![]);
        self.remember_open();
        Ok(())
    }

    /// `how` is "ask", "keep", "close" or "update".
    pub fn close(&mut self, id: &str, how: &str, p: &dyn Platform, b: &dyn Browser) -> Result<(), String> {
        let mut group = self.group(id)?;
        let decision = match how {
            "keep" => CloseDecision::KeepExtra,
            // Only the tabs the user was shown.
            "close" => CloseDecision::CloseAnyway(
                self.problems.get(id).map(|p| p.extra_tabs.clone()).unwrap_or_default()),
            "ask" => CloseDecision::Ask,
            "update" => {
                let windows = b.windows()?;
                let mut used = Vec::new();
                for saved in &mut group.items {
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
        let (failures, extra) = match close_group(&group, &mut self.session, p, b, decision) {
            CloseOutcome::Closed => (vec![], vec![]),
            CloseOutcome::NeedsDecision { extra_tabs } => (vec![], extra_tabs),
            CloseOutcome::Failed(failures) => (failures, vec![]),
        };
        self.report(id, "close", &group, failures, extra);
        self.remember_open();
        Ok(())
    }

    pub fn view(&mut self, p: &dyn Platform, b: &dyn Browser) -> Vec<GroupView> {
        let groups = self.store.as_ref().map(|s| s.groups.clone()).unwrap_or_default();
        let statuses = statuses(&groups, &mut self.session, p, b);
        groups.into_iter().zip(statuses).map(|(g, status)| GroupView {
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
    use std::cell::RefCell;
    use std::time::Duration;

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
        fn windows(&self) -> Result<Vec<Window>, String> { Ok(vec![]) }
        fn open(&self, _: &Item) -> Result<(), String> { Err("nope".into()) }
        fn wait_for(&self, _: &Item, _: &std::collections::HashSet<WindowId>, _: Duration) -> Result<WindowId, String> { Err("nope".into()) }
        fn place(&self, _: WindowId, _: Rect) -> Result<(), String> { Ok(()) }
        fn close(&self, _: WindowId) -> Result<(), String> { Ok(()) }
        fn quit_if_no_windows(&self, _: &str) {}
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
        assert!(core.save_group(group("A", vec![Item::VsCode { folder: PathBuf::new() }])).is_err());
        assert!(core.save_group(group("A", vec![tabs(&["a"]), tabs(&[])])).is_err());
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
        core.open(&id, &fake, &fake).unwrap();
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
        core.open(&other, &fake, &fake).unwrap(); // fails, so it has a problem to keep
        let mut edited = core.group(&id).unwrap();
        edited.name = "A2".into();
        core.save_group(edited).unwrap(); // leaves an older version
        core.delete(&id).unwrap();
        let view = core.view(&fake, &fake);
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
        let view = core.view(&fake, &fake);
        assert_eq!((view.len(), view[0].status), (1, "open"));
        assert_eq!(core.snapshot(&[], &fake.0.borrow(), &[])[0].used_by, [id]);
    }

    #[test]
    fn a_group_keeps_its_open_window_when_its_tabs_are_edited() {
        let (mut core, fake, _) = opened("edit-tabs.json");
        let shown = core.view(&fake, &fake).remove(0);
        assert_eq!(shown.windows, [Some(Handle::Chrome(9))]);
        let mut edited = shown.group;
        edited.items[0].item = tabs(&["a", "b", "c"]);
        core.save(edited, shown.windows).unwrap();
        assert_eq!(core.view(&fake, &fake)[0].status, "open");
    }

    #[test]
    fn open_failures_are_reported_until_a_retry_works() {
        let (mut core, fake) = (Core::new(temp("retry.json")), Fake::default());
        core.save_group(group("A", vec![Item::App { app: "Notes".into() }])).unwrap();
        let id = core.store.as_ref().unwrap().groups[0].id.clone();
        core.open(&id, &fake, &fake).unwrap();
        let problem = core.view(&fake, &fake)[0].problem.clone().unwrap();
        assert_eq!((problem.action.as_str(), problem.messages), ("open", vec!["Notes: nope".to_string()]));
        assert_eq!(core.view(&fake, &fake)[0].status, "closed");
    }

    #[test]
    fn keep_open_leaves_the_window_with_new_tabs() {
        let (mut core, fake, id) = opened("keep.json");
        fake.0.borrow_mut()[0].tabs.push("new".into());
        core.close(&id, "ask", &fake, &fake).unwrap();
        assert_eq!(core.view(&fake, &fake)[0].problem.as_ref().unwrap().extra_tabs, ["new"]);
        core.close(&id, "keep", &fake, &fake).unwrap();
        assert_eq!(fake.0.borrow().len(), 1);
        assert!(core.view(&fake, &fake)[0].problem.is_none());
    }

    #[test]
    fn update_saves_the_new_tabs_then_closes() {
        let (mut core, fake, id) = opened("update.json");
        fake.0.borrow_mut()[0].tabs.push("new".into());
        core.close(&id, "update", &fake, &fake).unwrap();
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
        core.close(&id, "ask", &fake, &fake).unwrap();
        core.close(&id, "update", &fake, &fake).unwrap();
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
        core.view(&fake, &fake);
        assert_eq!(core.snapshot(&[], &fake.0.borrow(), &[])[0].used_by, [id]);
    }
}
