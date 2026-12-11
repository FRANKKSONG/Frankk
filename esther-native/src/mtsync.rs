//! One to-do list everywhere: Esther's tasks and the Money Tracker's to-dos are kept in step, and Esther's lists are
//! their categories. The Money Tracker mirrors its to-dos to the "Todos" tab of a Google Sheet; a small Google Apps
//! Script web app (the "Esther bridge") hands that tab to Esther, takes Esther's changes back, and puts every to-do
//! with a day on the "Frankk To-dos" Google calendar.
//!
//! It is off until `%APPDATA%\Esther\money-tracker.json` holds the bridge's address and key:
//! `{"url": "https://script.google.com/macros/s/…/exec", "key": "…"}`. The key stays in that file, and goes to the
//! bridge in the request body (never on a command line).
//!
//! Every minute, on a thread of its own: read the tracker's to-dos; send what changed here since the last time (a
//! tick, a new name, day or list, a task added or deleted); then bring the tracker's side in. A task's list goes by
//! the list's name: moving a task to another list moves it everywhere (it is never a delete), and a list the tracker
//! names that Esther doesn't have yet is made. Subtasks stay Esther's own. It writes the tasks file the way the
//! Electron app does, so the cards take it in as a change made elsewhere and merge it.
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Where a to-do from the tracker goes when it names no list.
const DEFAULT_LIST: &str = "General";
/// Colours for lists made here: the ones Esther picks from, first unused first.
const PIGMENTS: [&str; 12] =
    ["#c8553a", "#4c6fb8", "#3f9a80", "#d4a03c", "#b44a6e", "#8a4f8f", "#5a93c4", "#6aa452", "#dd7a45", "#b98a3e", "#8c6a4a", "#7f8a96"];

#[derive(Clone, Debug, PartialEq)]
pub struct Todo {
    pub id: String,
    pub title: String,
    pub date: String,
    pub done: bool,
    /// The list's name (the category).
    pub list: String,
}

fn dir() -> PathBuf {
    crate::data::data_path().parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."))
}

/// Where the bridge is, if it has been set up.
fn config() -> Option<(String, String)> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(dir().join("money-tracker.json")).ok()?).ok()?;
    let url = v.get("url")?.as_str()?.trim().to_string();
    let key = v.get("key")?.as_str()?.trim().to_string();
    (url.starts_with("https://script.google.com/") && !key.is_empty()).then_some((url, key))
}

fn quiet(program: &str) -> std::process::Command {
    #[allow(unused_mut)]
    let mut c = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

/// One request to the bridge. Apps Script answers a POST with a redirect to the answer, which curl follows as a GET.
fn post(url: &str, body: &Value) -> Result<Vec<Todo>, String> {
    use std::io::Write;
    let mut child = quiet(if cfg!(windows) { "curl.exe" } else { "curl" })
        .args(["-sSL", "--max-time", "30", "-H", "Content-Type: application/json", "--data-binary", "@-", url])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("no curl: {e}"))?;
    child.stdin.take().ok_or("no stdin")?.write_all(body.to_string().as_bytes()).map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().chars().take(120).collect::<String>();
        return Err(if err.is_empty() { "no connection".into() } else { err });
    }
    parse_answer(&out.stdout)
}

pub fn parse_answer(bytes: &[u8]) -> Result<Vec<Todo>, String> {
    let v: Value = serde_json::from_slice(bytes).map_err(|_| "the bridge didn't answer with its list (check its address)".to_string())?;
    if v.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(v.get("error").and_then(Value::as_str).unwrap_or("the bridge said no").chars().take(120).collect());
    }
    let s = |t: &Value, k: &str| t.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    Ok(v.get("todos")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|t| {
                    let id = s(t, "id");
                    (!id.is_empty()).then(|| Todo {
                        id,
                        title: s(t, "title").chars().take(200).collect(),
                        date: Some(s(t, "date")).filter(|d| is_day(d)).unwrap_or_default(),
                        done: t.get("done").and_then(Value::as_bool).unwrap_or(false),
                        list: s(t, "list").chars().take(60).collect(),
                    })
                })
                .collect()
        })
        .unwrap_or_default())
}

fn is_day(d: &str) -> bool {
    let b = d.as_bytes();
    b.len() == 10 && b[4] == b'-' && b[7] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

fn now_iso() -> String {
    time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).unwrap_or_default()
}

fn list_name(tasks: &Value, list_id: &str) -> String {
    lists(tasks)
        .find(|l| l.get("id").and_then(Value::as_str) == Some(list_id))
        .and_then(|l| l.get("name").and_then(Value::as_str))
        .unwrap_or("")
        .to_string()
}

fn lists(tasks: &Value) -> impl Iterator<Item = &Value> {
    tasks.get("lists").and_then(Value::as_array).into_iter().flatten()
}

/// Every task in the file, as this program compares them.
pub fn local_todos(tasks: &Value) -> Vec<Todo> {
    let mut ids = HashSet::new();
    tasks
        .get("tasks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let id = t.get("id")?.as_str()?.to_string();
            if !ids.insert(id.clone()) {
                return None; // a second copy of a task: the first one is the task
            }
            Some(Todo {
                id,
                title: t.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
                date: t.get("date").and_then(Value::as_str).unwrap_or("").to_string(),
                done: t.get("done").and_then(Value::as_bool).unwrap_or(false),
                list: list_name(tasks, t.get("listId").and_then(Value::as_str).unwrap_or("")),
            })
        })
        .collect()
}

/// What the last sync saw, by id: the base for telling a change made here from one made in the tracker.
fn load_seen(path: &Path) -> BTreeMap<String, Todo> {
    let v: Value = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let s = |t: &Value, k: &str| t.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    v.get("seen")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(id, t)| {
                    let td = Todo { id: id.clone(), title: s(t, "title"), date: s(t, "date"), done: t.get("done").and_then(Value::as_bool).unwrap_or(false), list: s(t, "list") };
                    (id.clone(), td)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn save_seen(path: &Path, seen: &BTreeMap<String, Todo>, last: &str) {
    let m: Map<String, Value> = seen.values().map(|t| (t.id.clone(), json!({"title": t.title, "date": t.date, "done": t.done, "list": t.list}))).collect();
    let _ = std::fs::write(path, serde_json::to_string_pretty(&json!({"last": last, "seen": m})).unwrap_or_default());
}

/// What to send the bridge: the changes made here since the last sync (anything new to the sync counts as one,
/// unless the tracker already has it the same).
pub fn local_changes(tasks: &Value, seen: &BTreeMap<String, Todo>, remote: &[Todo]) -> Vec<Value> {
    let local = local_todos(tasks);
    let rem: BTreeMap<&str, &Todo> = remote.iter().map(|t| (t.id.as_str(), t)).collect();
    let mut out = vec![];
    for t in &local {
        let changed = match seen.get(&t.id) {
            Some(s) => s != t,
            None => rem.get(t.id.as_str()).map_or(true, |r| *r != t),
        };
        if changed {
            out.push(json!({"id": t.id, "title": t.title, "date": t.date, "done": t.done, "list": t.list}));
        }
    }
    let here: HashSet<&str> = local.iter().map(|t| t.id.as_str()).collect();
    for id in seen.keys() {
        if !here.contains(id.as_str()) && rem.contains_key(id.as_str()) {
            out.push(json!({"id": id, "gone": true}));
        }
    }
    out
}

/// The id of the list called `name` (any case), made if there's none. An empty name is the default list.
fn list_id_for(tasks: &mut Value, name: &str) -> String {
    let want = if name.trim().is_empty() { DEFAULT_LIST } else { name.trim() };
    if let Some(id) = lists(tasks).find(|l| l.get("name").and_then(Value::as_str).is_some_and(|n| n.trim().eq_ignore_ascii_case(want))).and_then(|l| l.get("id").and_then(Value::as_str)) {
        return id.to_string();
    }
    if name.trim().is_empty() {
        if let Some(id) = lists(tasks).next().and_then(|l| l.get("id").and_then(Value::as_str)) {
            return id.to_string();
        }
    }
    let used: HashSet<String> = lists(tasks).filter_map(|l| l.get("color").and_then(Value::as_str).map(str::to_string)).collect();
    let n = lists(tasks).count();
    let color = PIGMENTS.iter().find(|c| !used.contains(**c)).copied().unwrap_or(PIGMENTS[n % PIGMENTS.len()]);
    let id = crate::data::new_id("l");
    if let Some(l) = tasks.get_mut("lists").and_then(Value::as_array_mut) {
        l.push(json!({"id": id, "name": want, "color": color}));
    }
    id
}

/// Bring the tracker's list into the tasks file (`pushed`: ids whose change from here was just sent, which win).
/// Returns whether anything changed.
pub fn apply_remote(tasks: &mut Value, seen: &BTreeMap<String, Todo>, remote: &[Todo], pushed: &HashSet<String>) -> bool {
    if !tasks.get("tasks").is_some_and(Value::is_array) {
        return false;
    }
    let mut changed = false;
    let rem: BTreeMap<&str, &Todo> = remote.iter().map(|t| (t.id.as_str(), t)).collect();
    // Gone from the tracker (deleted, or cleared after a week): gone here too, unless it was just changed here.
    {
        let arr = tasks["tasks"].as_array_mut().unwrap();
        let before = arr.len();
        let mut ids = HashSet::new();
        arr.retain(|t| {
            let Some(id) = t.get("id").and_then(Value::as_str) else { return true };
            // A second copy of a task (an older version of this sync could make them) goes.
            ids.insert(id.to_string()) && (rem.contains_key(id) || !seen.contains_key(id) || pushed.contains(id))
        });
        changed |= arr.len() != before;
    }
    // Lists first (they may need making), then the tasks.
    let mut list_of: BTreeMap<String, String> = BTreeMap::new();
    for r in remote {
        if !pushed.contains(&r.id) && !list_of.contains_key(&r.list) {
            let before = lists(tasks).count();
            let id = list_id_for(tasks, &r.list);
            changed |= lists(tasks).count() != before;
            list_of.insert(r.list.clone(), id);
        }
    }
    let names: BTreeMap<String, String> =
        lists(tasks).filter_map(|l| Some((l.get("id")?.as_str()?.to_string(), l.get("name")?.as_str()?.trim().to_lowercase()))).collect();
    let arr = tasks["tasks"].as_array_mut().unwrap();
    let mut have: HashSet<String> = HashSet::new();
    for t in arr.iter_mut() {
        let Some(id) = t.get("id").and_then(Value::as_str).map(str::to_string) else { continue };
        have.insert(id.clone());
        if pushed.contains(&id) {
            continue;
        }
        let Some(r) = rem.get(id.as_str()) else { continue };
        let Some(o) = t.as_object_mut() else { continue };
        if o.get("title").and_then(Value::as_str) != Some(&r.title) && !r.title.is_empty() {
            o.insert("title".into(), json!(r.title));
            changed = true;
        }
        if o.get("date").and_then(Value::as_str).unwrap_or("") != r.date {
            if r.date.is_empty() {
                o.remove("date");
            } else {
                o.insert("date".into(), json!(r.date));
            }
            changed = true;
        }
        if o.get("done").and_then(Value::as_bool).unwrap_or(false) != r.done {
            o.insert("done".into(), json!(r.done));
            if r.done {
                o.insert("doneAt".into(), json!(now_iso()));
            } else {
                o.remove("doneAt");
            }
            changed = true;
        }
        // Another list only when the names differ (two lists may share a name; leave it where it is then).
        let cur = o.get("listId").and_then(Value::as_str).and_then(|l| names.get(l)).cloned().unwrap_or_default();
        let want = if r.list.trim().is_empty() { cur.clone() } else { r.list.trim().to_lowercase() };
        if cur != want {
            if let Some(lid) = list_of.get(&r.list) {
                o.insert("listId".into(), json!(lid));
                changed = true;
            }
        }
    }
    for r in remote {
        if have.contains(&r.id) || pushed.contains(&r.id) {
            continue;
        }
        let Some(lid) = list_of.get(&r.list) else { continue };
        let mut t = json!({"id": r.id, "listId": lid, "title": r.title, "done": r.done, "subtasks": []});
        if !r.date.is_empty() {
            t["date"] = json!(r.date);
        }
        if r.done {
            t["doneAt"] = json!(now_iso());
        }
        arr.push(t);
        changed = true;
    }
    changed
}

/// Write the tasks file whole: to a temporary file first, then swapped in, so a reader never sees half of it.
fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("json.mt-tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// One sync. `Ok` says what happened, for the log.
pub fn sync_once() -> Result<String, String> {
    let Some((url, key)) = config() else { return Ok("off".into()) };
    let path = crate::data::data_path();
    let state = dir().join("money-tracker-state.json");
    let seen = load_seen(&state);
    let mut remote = post(&url, &json!({"key": key, "action": "todos"}))?;
    for _ in 0..3 {
        // The tasks file must exist (Esther makes it): this never starts one.
        let text = std::fs::read_to_string(&path).map_err(|_| "no tasks file yet".to_string())?;
        let mut tasks: Value = serde_json::from_str(&text).map_err(|_| "the tasks file isn't readable".to_string())?;
        let sends = local_changes(&tasks, &seen, &remote);
        let pushed: HashSet<String> = sends.iter().filter_map(|s| s.get("id").and_then(Value::as_str).map(str::to_string)).collect();
        if !sends.is_empty() {
            remote = post(&url, &json!({"key": key, "action": "set", "items": sends}))?;
        }
        let changed = apply_remote(&mut tasks, &seen, &remote, &pushed);
        if changed {
            // If the cards saved meanwhile, start again from what they wrote.
            if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
                continue;
            }
            write_atomic(&path, &serde_json::to_string_pretty(&tasks).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        }
        let now: BTreeMap<String, Todo> = local_todos(&tasks).into_iter().map(|t| (t.id.clone(), t)).collect();
        let last = format!("ok {} · {} to-dos, {} sent", now_iso(), now.len(), pushed.len());
        save_seen(&state, &now, &last);
        return Ok(last);
    }
    Err("the tasks file kept changing".into())
}

/// Start syncing every minute, on a thread of its own. `log` hears what happened when it isn't routine.
pub fn start(log: fn(&str)) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(5));
        let mut last_err = String::new();
        loop {
            match sync_once() {
                Ok(s) => {
                    if !last_err.is_empty() {
                        log(&format!("money tracker: back ({s})"));
                    }
                    last_err.clear();
                }
                Err(e) => {
                    if e != last_err {
                        log(&format!("money tracker: {e}"));
                    }
                    last_err = e;
                }
            }
            std::thread::sleep(Duration::from_secs(60));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn td(id: &str, title: &str, date: &str, done: bool, list: &str) -> Todo {
        Todo { id: id.into(), title: title.into(), date: date.into(), done, list: list.into() }
    }
    fn file(tasks: Value) -> Value {
        json!({"version": 1, "lists": [
            {"id": "l-general", "name": "General", "color": "#c8553a"},
            {"id": "l-home", "name": "Home", "color": "#3f9a80"}
        ], "tasks": tasks})
    }
    fn task(id: &str, list: &str, title: &str) -> Value {
        json!({"id": id, "listId": list, "title": title, "done": false, "subtasks": []})
    }
    fn seen_of(t: &[Todo]) -> BTreeMap<String, Todo> {
        t.iter().map(|t| (t.id.clone(), t.clone())).collect()
    }

    #[test]
    fn the_trackers_todos_land_in_their_lists() {
        let mut f = file(json!([task("t1", "l-general", "Mine")]));
        let remote = vec![td("t1", "Mine", "", false, "General"), td("a", "Pay Win", "2026-12-12", false, "Money"), td("b", "Ask Mom", "", true, "home"), td("c", "No list", "", false, "")];
        let seen = seen_of(&remote[..1]);
        assert!(local_changes(&f, &seen, &remote).is_empty());
        assert!(apply_remote(&mut f, &seen, &remote, &HashSet::new()));
        let l = f["lists"].as_array().unwrap();
        assert_eq!(l.len(), 3, "Money is made, home is Home");
        let money = l[2]["id"].as_str().unwrap();
        let t = f["tasks"].as_array().unwrap();
        assert_eq!(t[1]["listId"], money);
        assert_eq!(t[1]["date"], "2026-12-12");
        assert_eq!(t[2]["listId"], "l-home");
        assert_eq!(t[2]["done"], true);
        assert_eq!(t[3]["listId"], "l-general");
        // and again changes nothing
        let seen = seen_of(&local_todos(&f));
        assert!(local_changes(&f, &seen, &remote).is_empty());
        assert!(!apply_remote(&mut f, &seen, &remote, &HashSet::new()));
    }

    #[test]
    fn moving_a_task_to_another_list_is_sent_not_deleted() {
        let before = vec![td("a", "Ask Mom", "", false, "General")];
        let f = file(json!([task("a", "l-home", "Ask Mom")]));
        let s = local_changes(&f, &seen_of(&before), &before);
        assert_eq!(s, vec![json!({"id": "a", "title": "Ask Mom", "date": "", "done": false, "list": "Home"})]);
    }

    #[test]
    fn every_esther_task_is_sent_the_first_time() {
        let f = file(json!([task("x", "l-home", "Jing Mix")]));
        let s = local_changes(&f, &BTreeMap::new(), &[]);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0]["list"], "Home");
        // unless the tracker already has it the same
        assert!(local_changes(&f, &BTreeMap::new(), &[td("x", "Jing Mix", "", false, "Home")]).is_empty());
    }

    #[test]
    fn a_delete_here_is_sent_and_a_delete_there_comes_in() {
        let seen = seen_of(&[td("a", "A", "", false, "General"), td("b", "B", "", false, "Home")]);
        let f = file(json!([task("b", "l-home", "B")]));
        let remote = vec![td("a", "A", "", false, "General"), td("b", "B", "", false, "Home")];
        assert_eq!(local_changes(&f, &seen, &remote), vec![json!({"id": "a", "gone": true})]);
        let mut f = file(json!([task("a", "l-general", "A"), task("b", "l-home", "B")]));
        assert!(apply_remote(&mut f, &seen, &remote[1..], &HashSet::new()));
        assert_eq!(f["tasks"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn the_trackers_move_comes_in() {
        let seen = seen_of(&[td("a", "A", "", false, "General")]);
        let mut f = file(json!([task("a", "l-general", "A")]));
        assert!(apply_remote(&mut f, &seen, &[td("a", "A", "2026-12-20", true, "Home")], &HashSet::new()));
        let t = &f["tasks"][0];
        assert_eq!(t["listId"], "l-home");
        assert_eq!(t["date"], "2026-12-20");
        assert_eq!(t["done"], true);
    }

    #[test]
    fn a_second_copy_of_a_task_goes() {
        let mut f = file(json!([task("a", "l-home", "A"), task("a", "l-general", "A")]));
        let remote = vec![td("a", "A", "", false, "Home")];
        let seen = seen_of(&remote);
        assert_eq!(local_todos(&f), remote);
        assert!(local_changes(&f, &seen, &remote).is_empty());
        assert!(apply_remote(&mut f, &seen, &remote, &HashSet::new()));
        assert_eq!(f["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(f["tasks"][0]["listId"], "l-home");
    }

    #[test]
    fn reads_the_bridges_answer() {
        let a = br#"{"ok":true,"todos":[{"id":"td1","title":"Pay","date":"2026-12-12","done":false,"list":"Money"},{"id":"x","title":"Bad day","date":"12/12/2026","done":true},{"id":"","title":"no id"}]}"#;
        let t = parse_answer(a).unwrap();
        assert_eq!(t, vec![td("td1", "Pay", "2026-12-12", false, "Money"), td("x", "Bad day", "", true, "")]);
        assert_eq!(parse_answer(br#"{"ok":false,"error":"wrong key"}"#).unwrap_err(), "wrong key");
        assert!(parse_answer(b"<html>sign in</html>").is_err());
    }
}
