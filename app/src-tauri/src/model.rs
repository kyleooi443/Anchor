use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind")]
pub enum Item {
    Chrome { tabs: Vec<String> },
    VsCode { folder: PathBuf },
    Document { app: String, path: PathBuf },
    Terminal { folder: PathBuf },
    FileManager { folder: PathBuf },
    App { app: String },
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default)]
pub struct Rect { pub x: i32, pub y: i32, pub w: i32, pub h: i32 }

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Saved { pub item: Item, pub frame: Option<Rect> }

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Group { pub id: String, pub name: String, pub close_others: bool, pub items: Vec<Saved> }

#[derive(Serialize, Deserialize, Default, Debug)]
pub struct Store { pub groups: Vec<Group>, pub previous: HashMap<String, Group> }

impl Store {
    pub fn load(path: &Path) -> Result<Store, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Store::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let temp = path.with_extension("tmp");
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&temp, text)
            .and_then(|_| std::fs::rename(&temp, path))
            .map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn upsert(&mut self, group: Group) {
        match self.groups.iter_mut().find(|g| g.id == group.id) {
            Some(existing) => {
                let old = std::mem::replace(existing, group);
                self.previous.insert(old.id.clone(), old);
            }
            None => self.groups.push(group),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(id: &str, name: &str) -> Group {
        Group { id: id.into(), name: name.into(), close_others: false, items: vec![] }
    }

    fn temp_file(name: &str, content: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("wg-{}-{name}", std::process::id()));
        std::fs::write(&p, content).unwrap();
        p
    }

    #[test]
    fn upsert_keeps_previous_version() {
        let mut s = Store::default();
        s.upsert(group("g1", "Old"));
        s.upsert(group("g1", "New"));
        assert_eq!(s.groups.len(), 1);
        assert_eq!(s.groups[0].name, "New");
        assert_eq!(s.previous["g1"].name, "Old");
    }

    #[test]
    fn corrupt_file_is_an_error_and_is_left_alone() {
        let p = temp_file("corrupt.json", "not json");
        assert!(Store::load(&p).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "not json");
    }

    #[test]
    fn missing_file_is_empty_and_save_round_trips() {
        let p = temp_file("round.json", "");
        std::fs::remove_file(&p).unwrap();
        let mut s = Store::load(&p).unwrap();
        assert!(s.groups.is_empty());
        s.upsert(group("g1", "Design"));
        s.save(&p).unwrap();
        assert_eq!(Store::load(&p).unwrap().groups[0].name, "Design");
    }
}
