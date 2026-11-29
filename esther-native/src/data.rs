//! Esther's lists and tasks, in the same shape as the Electron app's (`src/data/model.ts`), kept in a JSON file
//! that both apps read and write: `%APPDATA%\Esther\tasks.json` on Windows.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct List {
    pub id: String,
    pub name: String,
    pub color: String,
    /// Anything else the Esther app keeps here: kept as it is (this program never drops what it doesn't know).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Subtask {
    pub id: String,
    pub text: String,
    pub done: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    pub list_id: String,
    pub title: String,
    pub done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default)]
    pub subtasks: Vec<Subtask>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Data {
    pub version: u32,
    pub lists: Vec<List>,
    pub tasks: Vec<Task>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Data {
    /// What a first start looks like: two lists, nothing to do yet.
    pub fn starter() -> Data {
        Data {
            version: 1,
            lists: vec![
                List { id: "general".into(), name: "General".into(), color: "#c8553a".into(), extra: Map::new() },
                List { id: "home".into(), name: "Home".into(), color: "#3f9a80".into(), extra: Map::new() },
            ],
            tasks: vec![],
            extra: Map::new(),
        }
    }
}

/// Where the shared file lives. `ESTHER_DATA` overrides it (the tests use that).
pub fn data_path() -> PathBuf {
    if let Ok(p) = std::env::var("ESTHER_DATA") {
        return PathBuf::from(p);
    }
    let base = std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::var("HOME").map(|h| PathBuf::from(h).join(".config")).unwrap_or_else(|_| PathBuf::from(".")));
    base.join("Esther").join("tasks.json")
}

/// The file, plus what it last held when this program read or wrote it (so our own saves aren't mistaken for
/// changes from the Electron app, and changes made there meanwhile are merged in rather than written over).
pub struct Store {
    pub path: PathBuf,
    pub data: Data,
    /// False until the file exists. The Esther app writes it; this card never creates it, so a fresh start here
    /// can't overwrite your tasks there.
    pub shared: bool,
    last_text: String,
    /// `last_text`, read: what both apps last agreed on (the base of a merge).
    base: Value,
    last_mtime: Option<SystemTime>,
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

impl Store {
    pub fn open(path: PathBuf) -> Store {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let data = serde_json::from_str::<Data>(&text).ok().filter(|d| !d.lists.is_empty());
        let base = serde_json::from_str(&text).unwrap_or(Value::Null);
        Store { last_mtime: mtime(&path), path, shared: data.is_some(), data: data.unwrap_or_else(Data::starter), last_text: text, base }
    }

    /// The file as it is now, if it holds Esther's tasks.
    fn read_file(&self) -> Option<(String, Value)> {
        let text = std::fs::read_to_string(&self.path).ok()?;
        let v: Value = serde_json::from_str(&text).ok()?;
        v.get("lists").and_then(Value::as_array).filter(|l| !l.is_empty())?;
        Some((text, v))
    }

    /// Ours, with whatever else changed the file (since this program last read or wrote it) merged in: see `merge`.
    fn merged_with(&self, theirs: &Value) -> Option<Data> {
        let ours = serde_json::to_value(&self.data).ok()?;
        serde_json::from_value(merge(&self.base, &ours, theirs)).ok()
    }

    /// Write the file (to a temporary file first, then swap it in, so a reader never sees half of it). If the Esther
    /// app changed it since this program last read it, its changes are merged in first, never written over.
    pub fn save(&mut self) {
        if !self.shared {
            return;
        }
        if let Some((text, theirs)) = self.read_file() {
            if text != self.last_text {
                if let Some(d) = self.merged_with(&theirs) {
                    self.data = d;
                }
            }
        }
        let text = serde_json::to_string_pretty(&self.data).unwrap_or_default();
        if text == self.last_text {
            return;
        }
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.path.with_extension("json.tmp");
        if std::fs::write(&tmp, &text).is_ok() && std::fs::rename(&tmp, &self.path).is_ok() {
            self.base = serde_json::from_str(&text).unwrap_or(Value::Null);
            self.last_text = text;
            self.last_mtime = mtime(&self.path);
        }
    }

    /// Has the Electron app (or anyone) changed the file? Then take its changes (merged with any of ours it doesn't
    /// have yet, which are then saved). Returns true if it did.
    pub fn reload_if_changed(&mut self) -> bool {
        let m = mtime(&self.path);
        if m == self.last_mtime {
            return false;
        }
        self.last_mtime = m;
        let Some((text, theirs)) = self.read_file() else { return false };
        if text == self.last_text {
            return false;
        }
        let Ok(file) = serde_json::from_value::<Data>(theirs.clone()) else { return false };
        let ours = if self.shared { self.merged_with(&theirs) } else { None };
        self.last_text = text;
        self.base = theirs;
        self.shared = true;
        match ours {
            Some(d) if d != file => {
                self.data = d;
                self.save();
            }
            _ => self.data = file,
        }
        true
    }
}

/// A three-way merge of Esther's tasks: `base` is what both apps last agreed on, `ours` this program's version,
/// `theirs` the file's. What only one side changed is taken from that side; lists, tasks and subtasks are matched by
/// their ids, so a task added in one app and another ticked in the other are both kept, field by field. Where both
/// changed the same thing, ours wins; and where one side deleted something the other changed, it is kept (nothing
/// is lost in a merge).
pub fn merge(base: &Value, ours: &Value, theirs: &Value) -> Value {
    merge_opt(Some(base), Some(ours), Some(theirs)).unwrap_or(Value::Null)
}

fn merge_opt(base: Option<&Value>, ours: Option<&Value>, theirs: Option<&Value>) -> Option<Value> {
    if ours == theirs {
        return ours.cloned();
    }
    if ours == base {
        return theirs.cloned();
    }
    if theirs == base {
        return ours.cloned();
    }
    match (ours, theirs) {
        // (Deleted on one side, changed on the other: kept.)
        (None, t) => t.cloned(),
        (o, None) => o.cloned(),
        (Some(Value::Object(o)), Some(Value::Object(t))) => {
            let b = base.and_then(Value::as_object);
            let mut out = Map::new();
            for k in o.keys().chain(t.keys().filter(|k| !o.contains_key(*k))) {
                if let Some(v) = merge_opt(b.and_then(|b| b.get(k)), o.get(k), t.get(k)) {
                    out.insert(k.clone(), v);
                }
            }
            Some(Value::Object(out))
        }
        (Some(Value::Array(o)), Some(Value::Array(t))) if has_ids(o) && has_ids(t) => {
            let b = base.and_then(Value::as_array).filter(|b| has_ids(b)).cloned().unwrap_or_default();
            Some(Value::Array(merge_by_id(&b, o, t)))
        }
        (o, _) => o.cloned(),
    }
}

fn id_of(v: &Value) -> Option<&str> {
    v.get("id").and_then(Value::as_str)
}
fn has_ids(a: &[Value]) -> bool {
    a.iter().all(|v| id_of(v).is_some())
}

/// Merge two versions of a list of things with ids (lists, tasks, subtasks), in order.
fn merge_by_id(base: &[Value], ours: &[Value], theirs: &[Value]) -> Vec<Value> {
    let find = |a: &[Value], id: &str| a.iter().find(|v| id_of(v) == Some(id)).cloned();
    let ids = |a: &[Value]| a.iter().filter_map(id_of).map(String::from).collect::<Vec<_>>();
    // The order: theirs if only they reordered, else ours; then anything only the other side has, after what came
    // before it there.
    let (first, second) = if ids(ours) == ids(base) { (theirs, ours) } else { (ours, theirs) };
    let mut order = ids(first);
    for (i, id) in ids(second).iter().enumerate() {
        if order.contains(id) {
            continue;
        }
        let after = (0..i).rev().filter_map(|j| id_of(&second[j])).find_map(|p| order.iter().position(|x| x == p));
        order.insert(after.map(|p| p + 1).unwrap_or(0), id.clone());
    }
    order
        .iter()
        .filter_map(|id| merge_opt(find(base, id).as_ref(), find(ours, id).as_ref(), find(theirs, id).as_ref()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn task(id: &str, title: &str, done: bool) -> Value {
        json!({ "id": id, "listId": "l", "title": title, "done": done, "subtasks": [] })
    }
    fn data(tasks: Vec<Value>) -> Value {
        json!({ "version": 1, "lists": [{ "id": "l", "name": "General", "color": "#c8553a" }], "tasks": tasks })
    }

    #[test]
    fn keeps_what_it_does_not_know() {
        let text = r##"{"version":1,"theme":"gilded","lists":[{"id":"l","name":"G","color":"#fff","icon":"star"}],
            "tasks":[{"id":"t","listId":"l","title":"A","done":false,"subtasks":[{"id":"s","text":"x","done":false,"note":"keep"}],"notes":"mine","tags":["a"]}]}"##;
        let d: Data = serde_json::from_str(text).unwrap();
        let back = serde_json::to_value(&d).unwrap();
        assert_eq!(back, serde_json::from_str::<Value>(text).unwrap());
    }

    #[test]
    fn both_apps_changing_different_tasks_keeps_both() {
        let base = data(vec![task("a", "A", false), task("b", "B", false)]);
        let ours = data(vec![task("a", "A", true), task("b", "B", false)]); // ticked here
        let theirs = data(vec![task("n", "New", false), task("a", "A", false), task("b", "B (renamed)", false)]); // added and renamed there
        let m = merge(&base, &ours, &theirs);
        assert_eq!(m, data(vec![task("n", "New", false), task("a", "A", true), task("b", "B (renamed)", false)]));
    }

    #[test]
    fn the_same_task_merges_field_by_field() {
        let base = data(vec![task("a", "A", false)]);
        let ours = data(vec![task("a", "A", true)]);
        let mut t = task("a", "A renamed", false);
        t["date"] = json!("2026-12-01");
        let theirs = data(vec![t]);
        let mut want = task("a", "A renamed", true);
        want["date"] = json!("2026-12-01");
        assert_eq!(merge(&base, &ours, &theirs), data(vec![want]));
    }

    #[test]
    fn a_delete_goes_through_but_never_loses_a_change() {
        let base = data(vec![task("a", "A", false), task("b", "B", false)]);
        // Deleted here; there, a left alone and b changed.
        let ours = data(vec![]);
        let theirs = data(vec![task("a", "A", false), task("b", "B changed", false)]);
        assert_eq!(merge(&base, &ours, &theirs), data(vec![task("b", "B changed", false)]));
    }

    #[test]
    fn a_task_added_on_each_side_keeps_both_in_place() {
        let base = data(vec![task("a", "A", false), task("b", "B", false)]);
        let ours = data(vec![task("a", "A", false), task("x", "X", false), task("b", "B", false)]);
        let theirs = data(vec![task("a", "A", false), task("b", "B", false), task("y", "Y", false)]);
        let ids: Vec<String> = merge(&base, &ours, &theirs)["tasks"].as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap().to_string()).collect();
        assert_eq!(ids, ["a", "x", "b", "y"]);
    }

    #[test]
    fn saving_merges_in_what_the_other_app_wrote_meanwhile() {
        let dir = std::env::temp_dir().join(format!("esther-merge-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tasks.json");
        std::fs::write(&path, data(vec![task("a", "A", false)]).to_string()).unwrap();
        let mut store = Store::open(path.clone());
        // The Esther app adds a task (with a field this program doesn't know)...
        let mut n = task("n", "From Esther", false);
        n["notes"] = json!("keep me");
        std::fs::write(&path, data(vec![n, task("a", "A", false)]).to_string()).unwrap();
        // ...and in the same moment this program ticks "A" and saves, before it has noticed.
        store.data.tasks[0].done = true;
        store.save();
        let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let tasks = file["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 2, "{file}");
        assert_eq!(tasks[0]["notes"], "keep me");
        assert_eq!(tasks[1]["done"], true);
        assert_eq!(store.data.tasks.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A new id like the Electron app's: a prefix, the time in base 36, and a little randomness.
pub fn new_id(prefix: &str) -> String {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    let n = now.as_millis() as u64;
    let r = (now.subsec_nanos() as u64).wrapping_mul(2654435761) % 46656;
    format!("{prefix}-{}{}", base36(n), base36(r))
}

fn base36(mut n: u64) -> String {
    const D: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".into();
    }
    let mut s = Vec::new();
    while n > 0 {
        s.push(D[(n % 36) as usize]);
        n /= 36;
    }
    s.reverse();
    String::from_utf8(s).unwrap()
}
