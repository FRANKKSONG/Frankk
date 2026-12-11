//! Money Tracker to-dos on Esther: the Money Tracker keeps a simple to-do list and mirrors it to the "Todos" tab of a
//! Google Sheet; a small Google Apps Script web app (the "Esther bridge") hands that tab to Esther and takes Esther's
//! ticks back. This keeps those to-dos in a list of their own, "Money Tracker", in the shared tasks file.
//!
//! It is off until `%APPDATA%\Esther\money-tracker.json` holds the bridge's address and key:
//! `{"url": "https://script.google.com/macros/s/…/exec", "key": "…"}`. The key stays in that file, and goes to the
//! bridge in the request body (never on a command line).
//!
//! Every minute, on a thread of its own: read the tracker's to-dos; send what changed here since the last time (a
//! tick, a new name or day, a to-do added to or deleted from the list); then bring the tracker's side in. It writes
//! the tasks file the way the Electron app does, so the cards take it in as a change made elsewhere and merge it.
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const LIST_ID: &str = "money-tracker";
const LIST_NAME: &str = "Money Tracker";
const LIST_COLOR: &str = "#dd7a45";

#[derive(Clone, Debug, PartialEq)]
pub struct Todo {
    pub id: String,
    pub title: String,
    pub date: String,
    pub done: bool,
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
    Ok(v.get("todos")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|t| {
                    let id = t.get("id")?.as_str()?.trim().to_string();
                    (!id.is_empty()).then(|| Todo {
                        id,
                        title: t.get("title").and_then(Value::as_str).unwrap_or("").chars().take(200).collect(),
                        date: t.get("date").and_then(Value::as_str).filter(|d| is_day(d)).unwrap_or("").to_string(),
                        done: t.get("done").and_then(Value::as_bool).unwrap_or(false),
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

/// A task of the Money Tracker list, as this program compares it.
fn todo_of(t: &Value) -> Option<Todo> {
    Some(Todo {
        id: t.get("id")?.as_str()?.to_string(),
        title: t.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
        date: t.get("date").and_then(Value::as_str).unwrap_or("").to_string(),
        done: t.get("done").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn now_iso() -> String {
    time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).unwrap_or_default()
}

/// What the last sync saw, by id: the base for telling a change made here from one made in the tracker.
fn load_seen(path: &Path) -> BTreeMap<String, Todo> {
    let v: Value = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    v.get("seen")
        .and_then(Value::as_object)
        .map(|m| m.iter().filter_map(|(id, t)| todo_of(&json!({"id": id, "title": t.get("title"), "date": t.get("date"), "done": t.get("done")}))).map(|t| (t.id.clone(), t)).collect())
        .unwrap_or_default()
}

fn save_seen(path: &Path, seen: &BTreeMap<String, Todo>, last: &str) {
    let m: Map<String, Value> = seen.values().map(|t| (t.id.clone(), json!({"title": t.title, "date": t.date, "done": t.done}))).collect();
    let _ = std::fs::write(path, serde_json::to_string_pretty(&json!({"last": last, "seen": m})).unwrap_or_default());
}

/// What to send the bridge: the changes made here since the last sync.
pub fn local_changes(tasks: &Value, seen: &BTreeMap<String, Todo>, remote: &[Todo]) -> Vec<Value> {
    let local: Vec<Todo> = mine(tasks).filter_map(todo_of).collect();
    let rem: HashSet<&str> = remote.iter().map(|t| t.id.as_str()).collect();
    let mut out = vec![];
    for t in &local {
        let changed = match seen.get(&t.id) {
            Some(s) => s != t,
            None => !rem.contains(t.id.as_str()),
        };
        if changed {
            out.push(json!({"id": t.id, "title": t.title, "date": t.date, "done": t.done}));
        }
    }
    let here: HashSet<&str> = local.iter().map(|t| t.id.as_str()).collect();
    for id in seen.keys() {
        if !here.contains(id.as_str()) && rem.contains(id.as_str()) {
            out.push(json!({"id": id, "gone": true}));
        }
    }
    out
}

fn mine(tasks: &Value) -> impl Iterator<Item = &Value> {
    tasks.get("tasks").and_then(Value::as_array).into_iter().flatten().filter(|t| t.get("listId").and_then(Value::as_str) == Some(LIST_ID))
}

/// Bring the tracker's list into the tasks file (`pushed`: ids whose change from here was just sent, which win).
/// Returns whether anything changed.
pub fn apply_remote(tasks: &mut Value, seen: &BTreeMap<String, Todo>, remote: &[Todo], pushed: &HashSet<String>) -> bool {
    let mut changed = false;
    let Some(obj) = tasks.as_object_mut() else { return false };
    let lists = obj.entry("lists").or_insert_with(|| json!([]));
    if let Some(l) = lists.as_array_mut() {
        if !l.iter().any(|x| x.get("id").and_then(Value::as_str) == Some(LIST_ID)) && !remote.is_empty() {
            l.push(json!({"id": LIST_ID, "name": LIST_NAME, "color": LIST_COLOR}));
            changed = true;
        }
    }
    let Some(arr) = obj.get_mut("tasks").and_then(Value::as_array_mut) else { return changed };
    let rem: BTreeMap<&str, &Todo> = remote.iter().map(|t| (t.id.as_str(), t)).collect();
    // Gone from the tracker (deleted, or cleared after a week): gone here too, unless it was just changed here.
    let before = arr.len();
    arr.retain(|t| {
        let Some(id) = (t.get("listId").and_then(Value::as_str) == Some(LIST_ID)).then(|| t.get("id").and_then(Value::as_str)).flatten() else { return true };
        rem.contains_key(id) || !seen.contains_key(id) || pushed.contains(id)
    });
    changed |= arr.len() != before;
    let mut have: HashSet<String> = HashSet::new();
    for t in arr.iter_mut() {
        if t.get("listId").and_then(Value::as_str) != Some(LIST_ID) {
            continue;
        }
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
        let d = o.get("date").and_then(Value::as_str).unwrap_or("");
        if d != r.date {
            if r.date.is_empty() { o.remove("date"); } else { o.insert("date".into(), json!(r.date)); }
            changed = true;
        }
        if o.get("done").and_then(Value::as_bool).unwrap_or(false) != r.done {
            o.insert("done".into(), json!(r.done));
            if r.done { o.insert("doneAt".into(), json!(now_iso())); } else { o.remove("doneAt"); }
            changed = true;
        }
    }
    for r in remote {
        if have.contains(&r.id) {
            continue;
        }
        let mut t = json!({"id": r.id, "listId": LIST_ID, "title": r.title, "done": r.done, "subtasks": []});
        if !r.date.is_empty() { t["date"] = json!(r.date); }
        if r.done { t["doneAt"] = json!(now_iso()); }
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
        let now: BTreeMap<String, Todo> = mine(&tasks).filter_map(todo_of).map(|t| (t.id.clone(), t)).collect();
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

    fn td(id: &str, title: &str, date: &str, done: bool) -> Todo {
        Todo { id: id.into(), title: title.into(), date: date.into(), done }
    }
    fn file(tasks: Value) -> Value {
        json!({"version": 1, "lists": [{"id": "l-general", "name": "General", "color": "#c8553a"}], "tasks": tasks})
    }

    #[test]
    fn first_sync_adds_the_list_and_the_todos() {
        let mut f = file(json!([{"id": "t1", "listId": "l-general", "title": "Mine", "done": false, "subtasks": []}]));
        let remote = vec![td("td1", "Pay Win", "2026-12-12", false), td("td2", "No day", "", true)];
        assert!(apply_remote(&mut f, &BTreeMap::new(), &remote, &HashSet::new()));
        assert_eq!(f["lists"].as_array().unwrap().len(), 2);
        let t = f["tasks"].as_array().unwrap();
        assert_eq!(t.len(), 3);
        assert_eq!(t[1]["date"], "2026-12-12");
        assert!(t[2].get("date").is_none());
        assert_eq!(t[2]["done"], true);
        assert!(t[2].get("doneAt").is_some());
        // a second time changes nothing
        let seen: BTreeMap<String, Todo> = remote.iter().map(|t| (t.id.clone(), t.clone())).collect();
        assert!(!apply_remote(&mut f, &seen, &remote, &HashSet::new()));
    }

    #[test]
    fn a_tick_here_is_sent_and_wins() {
        let seen: BTreeMap<String, Todo> = [("td1".to_string(), td("td1", "Pay Win", "", false))].into();
        let f = file(json!([{"id": "td1", "listId": LIST_ID, "title": "Pay Win", "done": true, "subtasks": []}]));
        let remote = vec![td("td1", "Pay Win", "", false)];
        let s = local_changes(&f, &seen, &remote);
        assert_eq!(s, vec![json!({"id": "td1", "title": "Pay Win", "date": "", "done": true})]);
    }

    #[test]
    fn added_and_deleted_here_are_sent() {
        let seen: BTreeMap<String, Todo> = [("td1".to_string(), td("td1", "Old", "", false))].into();
        let f = file(json!([{"id": "t-new", "listId": LIST_ID, "title": "New", "done": false, "subtasks": []}]));
        let remote = vec![td("td1", "Old", "", false)];
        let s = local_changes(&f, &seen, &remote);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0]["id"], "t-new");
        assert_eq!(s[1], json!({"id": "td1", "gone": true}));
    }

    #[test]
    fn the_trackers_changes_come_in_and_its_deletes_go() {
        let seen: BTreeMap<String, Todo> = [("a".to_string(), td("a", "A", "", false)), ("b".to_string(), td("b", "B", "", false))].into();
        let mut f = file(json!([
            {"id": "a", "listId": LIST_ID, "title": "A", "done": false, "subtasks": []},
            {"id": "b", "listId": LIST_ID, "title": "B", "done": false, "subtasks": []}
        ]));
        let remote = vec![td("a", "A renamed", "2026-12-20", true)];
        assert!(local_changes(&f, &seen, &remote).is_empty());
        assert!(apply_remote(&mut f, &seen, &remote, &HashSet::new()));
        let t = f["tasks"].as_array().unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0]["title"], "A renamed");
        assert_eq!(t[0]["date"], "2026-12-20");
        assert_eq!(t[0]["done"], true);
    }

    #[test]
    fn reads_the_bridges_answer() {
        let a = br#"{"ok":true,"todos":[{"id":"td1","title":"Pay","date":"2026-12-12","done":false},{"id":"x","title":"Bad day","date":"12/12/2026","done":true},{"id":"","title":"no id"}]}"#;
        let t = parse_answer(a).unwrap();
        assert_eq!(t, vec![td("td1", "Pay", "2026-12-12", false), td("x", "Bad day", "", true)]);
        assert_eq!(parse_answer(br#"{"ok":false,"error":"wrong key"}"#).unwrap_err(), "wrong key");
        assert!(parse_answer(b"<html>sign in</html>").is_err());
    }
}
