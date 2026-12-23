//! Command logic without Tauri, so it can be tested with fakes.
use crate::matching::{file_path, find_chrome, Match};
use crate::model::{Group, Item, Saved, Store};
use crate::platform::{Browser, ChromeWindow, Platform, Window};
use crate::switcher::{close_group, open_group, status, CloseDecision, CloseOutcome, Failure, Session, Status};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The folder VS Code has open: the nearest parent of the document that the title names.
pub fn guess_folder(document: Option<&str>, title: &str) -> Option<PathBuf> {
    let file = PathBuf::from(file_path(document?)?);
    let named: Vec<&str> = title.split(" — ").flat_map(|p| p.split(" - ")).collect();
    file.ancestors().skip(1)
        .find(|dir| dir.file_name().and_then(|n| n.to_str()).is_some_and(|n| named.contains(&n)))
        .map(Path::to_path_buf)
}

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

/// What is on screen now, as items with their frames. `own` is this app's names.
pub fn build_snapshot(apps: &[Window], chrome: &[ChromeWindow], own: &[String]) -> Vec<Saved> {
    let tabs = chrome.iter().filter(|w| !w.incognito)
        .map(|w| Saved { item: Item::Chrome { tabs: w.tabs.clone() }, frame: Some(w.frame) });
    // Chrome's windows come from the extension, not from the window list.
    let others = apps.iter()
        .filter(|w| !own.contains(&w.app) && !["google chrome", "chrome"].contains(&w.app.to_lowercase().as_str()))
        .map(|w| Saved { item: item_for(w), frame: Some(w.frame) });
    let mut out: Vec<Saved> = Vec::new();
    for saved in tabs.chain(others) {
        // Two unknown folders are two different windows.
        let unknown = folder_of(&saved.item).is_some_and(|f| f.as_os_str().is_empty());
        if unknown || !out.iter().any(|s| s.item == saved.item) {
            out.push(saved);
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
pub struct GroupView { pub group: Group, pub status: &'static str, pub problem: Option<Report> }

pub struct Core {
    pub store: Result<Store, String>,
    file: PathBuf,
    session: Session,
    problems: HashMap<String, Report>,
}

impl Core {
    pub fn new(file: PathBuf) -> Core {
        Core { store: Store::load(&file), file, session: Session::default(), problems: HashMap::new() }
    }

    fn group(&self, id: &str) -> Result<Group, String> {
        self.store.as_ref()?.groups.iter().find(|g| g.id == id).cloned().ok_or_else(|| "no such group".into())
    }

    /// Adds a group (empty id) or replaces one; the old version is kept.
    pub fn save_group(&mut self, mut group: Group) -> Result<(), String> {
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
        if group.id.is_empty() {
            let mut n = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
            while store.groups.iter().any(|g| g.id == n.to_string()) {
                n += 1;
            }
            group.id = n.to_string();
        }
        // Change a copy, so a failed write leaves memory and disk the same.
        let mut next = Store { groups: store.groups.clone(), previous: store.previous.clone() };
        next.upsert(group);
        next.save(&self.file)?;
        self.store = Ok(next);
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
        Ok(())
    }

    /// `how` is "ask", "keep", "close" or "update".
    pub fn close(&mut self, id: &str, how: &str, p: &dyn Platform, b: &dyn Browser) -> Result<(), String> {
        let mut group = self.group(id)?;
        let decision = match how {
            "keep" => CloseDecision::KeepExtra,
            "close" => CloseDecision::CloseAnyway,
            "ask" => CloseDecision::Ask,
            "update" => {
                let windows = b.windows()?;
                for saved in &mut group.items {
                    let Item::Chrome { tabs } = &mut saved.item else { continue };
                    if let Match::One(found) = find_chrome(tabs, &windows) {
                        if let Some(w) = windows.iter().find(|w| w.id == found) {
                            *tabs = w.tabs.clone();
                        }
                    }
                }
                self.save_group(group.clone())?;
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
        Ok(())
    }

    pub fn view(&self, p: &dyn Platform, b: &dyn Browser) -> Vec<GroupView> {
        let Ok(store) = &self.store else { return vec![] };
        store.groups.iter().map(|g| GroupView {
            group: g.clone(),
            status: match status(g, &self.session, p, b) {
                Status::Open => "open",
                Status::Partly => "partly open",
                Status::Closed => "closed",
            },
            problem: self.problems.get(&g.id).cloned(),
        }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Rect;
    use crate::platform::WindowId;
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
        fn wait_for(&self, _: &Item, _: Duration) -> Result<WindowId, String> { Err("nope".into()) }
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
    fn folder_is_the_parent_named_in_the_title() {
        let found = guess_folder(Some("file:///u/my%20app/src/main.rs"), "main.rs — my app");
        assert_eq!(found, Some("/u/my app".into()));
        let nearest = guess_folder(Some("file:///u/app/x/app/a.rs"), "a.rs - app - Visual Studio Code");
        assert_eq!(nearest, Some("/u/app/x/app".into()));
    }

    #[test]
    fn folder_is_unknown_without_a_match() {
        assert_eq!(guess_folder(None, "a — app"), None);
        assert_eq!(guess_folder(Some("file:///u/app/a.rs"), "Welcome"), None);
        // The file's own name is not a folder.
        assert_eq!(guess_folder(Some("file:///u/x/notes"), "notes"), None);
    }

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
            window("app", "Workspace Groups", None),
        ];
        let out = build_snapshot(&apps, &[chrome(1, &["u"], false), chrome(2, &["secret"], true)], &["app".into()]);
        let items: Vec<Item> = out.iter().map(|s| s.item.clone()).collect();
        assert_eq!(items, vec![
            tabs(&["u"]),
            Item::VsCode { folder: dir.join("proj") },
            Item::Document { app: "Preview".into(), path: dir.join("proj/a.pdf") },
            Item::Terminal { folder: dir.join("proj") },
            Item::FileManager { folder: dir.join("proj") },
            Item::App { app: "Notes".into() },
        ]);
        assert_eq!(out[1].frame, Some(Rect { x: 1, y: 2, w: 3, h: 4 }));
    }

    #[test]
    fn snapshot_leaves_an_unknown_code_folder_empty() {
        let out = build_snapshot(&[window("Code", "Welcome", None)], &[], &[]);
        assert_eq!(out[0].item, Item::VsCode { folder: PathBuf::new() });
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
    fn update_never_closes_a_window_it_could_not_save() {
        let (mut core, fake, id) = opened("lost.json");
        fake.0.borrow_mut()[0].tabs = vec!["x".into(), "y".into()]; // no saved tab left to recognise it by
        core.close(&id, "update", &fake, &fake).unwrap();
        assert_eq!(fake.0.borrow().len(), 1);
        assert_eq!(core.view(&fake, &fake)[0].problem.as_ref().unwrap().extra_tabs, ["x", "y"]);
    }
}
