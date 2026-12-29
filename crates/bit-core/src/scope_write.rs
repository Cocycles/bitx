//! Concurrent writers to one scope. A command reads `index.json`, `.bitmap`, `staged-snaps`, `staged-config/*` and
//! the mutable objects (Component, Lane, LaneHistory, VersionHistory) early and writes them back whole when its
//! [`crate::repo::Transaction`] commits, so another bitx command committing in between (parallel agents in one
//! workspace) would have its changes overwritten. A commit therefore takes the scope's write lock
//! (`<scope>/.bitx-write.lock`, flock/LockFileEx: released by the OS with its process, so a holder that died leaves
//! no stale lock), re-reads each of those targets under it, and when another process changed one since this process
//! first read it, merges three ways: what this process first saw (its base, recorded here as files are read), what
//! it means to write, and what's on disk now. Maps and keyed lists are unioned (keys added on either side kept, keys
//! removed on one side gone), a field changed on both sides keeps this command's value, except a `head` - there the
//! descendant wins, and two heads that diverged are refused. Readers take no lock: every write is a rename.
//!
//! `BITX_NO_SCOPE_MERGE=1` turns it off (the whole files as the command built them, as before).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{bail, Result};
use serde_json::{Map, Value};

use crate::object::ObjectType;

/// What this process first read of each target (the base of a merge): raw file bytes (compressed, for an object).
fn bases() -> &'static Mutex<HashMap<PathBuf, Vec<u8>>> {
    static B: OnceLock<Mutex<HashMap<PathBuf, Vec<u8>>>> = OnceLock::new();
    B.get_or_init(Default::default)
}

/// A path as a base is keyed: its directory canonicalized (cached), so `.bit/x` and `/private/var/.../.bit/x` agree.
fn key(p: &Path) -> PathBuf {
    static DIRS: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();
    let (Some(dir), Some(name)) = (p.parent(), p.file_name()) else { return p.to_path_buf() };
    let mut dirs = DIRS.get_or_init(Default::default).lock().unwrap();
    if let Some(c) = dirs.get(dir) {
        return c.join(name);
    }
    let Ok(c) = fs::canonicalize(dir) else { return p.to_path_buf() };
    dirs.insert(dir.to_path_buf(), c.clone());
    c.join(name)
}

pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("BITX_NO_SCOPE_MERGE").map_or(true, |v| v.is_empty() || v == "0"))
}

/// `path` was read with `bytes`: its base, unless an earlier read recorded one (the earliest read is the safe base -
/// what was built from a later one already holds what changed since, which the merge sees on both sides).
pub fn note(path: &Path, bytes: &[u8]) {
    if !enabled() {
        return;
    }
    let k = key(path);
    bases().lock().unwrap().entry(k).or_insert_with(|| bytes.to_vec());
}

/// An object read (`compressed`, as on disk): noted when it's one a transaction replaces in place.
pub fn note_object(path: &Path, kind: ObjectType, compressed: &[u8]) {
    if is_mutable(kind) {
        note(path, compressed);
    }
}

pub fn is_mutable(kind: ObjectType) -> bool {
    matches!(kind, ObjectType::Component | ObjectType::Lane | ObjectType::LaneHistory | ObjectType::VersionHistory)
}

fn base(path: &Path) -> Option<Vec<u8>> {
    bases().lock().unwrap().get(&key(path)).cloned()
}

/// This process wrote `bytes` to `path` (or removed it: None): the next commit's base.
pub fn set(path: &Path, bytes: Option<&[u8]>) {
    if !enabled() {
        return;
    }
    let k = key(path);
    let mut b = bases().lock().unwrap();
    match bytes {
        Some(v) => {
            b.insert(k, v.to_vec());
        }
        None => {
            b.remove(&k);
        }
    }
}

/// The scope's pointer files as they are when this process first opens it (see [`note`]): `index.json`,
/// `staged-snaps`, `staged-config/**`. Once per scope.
pub fn snapshot(scope: &Path) {
    static SEEN: OnceLock<Mutex<std::collections::HashSet<PathBuf>>> = OnceLock::new();
    if !enabled() || !SEEN.get_or_init(Default::default).lock().unwrap().insert(scope.to_path_buf()) {
        return;
    }
    for name in ["index.json", "staged-snaps"] {
        let p = scope.join(name);
        if let Ok(b) = fs::read(&p) {
            note(&p, &b);
        }
    }
    let mut dirs = vec![scope.join("staged-config")];
    while let Some(d) = dirs.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "json") {
                if let Ok(b) = fs::read(&p) {
                    note(&p, &b);
                }
            }
        }
    }
}

/// How a transaction's file target is merged with what another process wrote meanwhile.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FileKind {
    /// `index.json`, `staged-config/*.json`
    Json,
    /// `.bitmap` (a stamp comment, then JSON)
    Bitmap,
    /// `staged-snaps`: a hash per line
    Lines,
}

pub fn file_kind(scope: &Path, path: &Path) -> Option<FileKind> {
    let name = path.file_name()?.to_str()?;
    let parent = path.parent()?;
    if name == crate::workspace::BITMAP {
        return Some(FileKind::Bitmap);
    }
    if parent == scope && name == "index.json" {
        return Some(FileKind::Json);
    }
    if parent == scope && name == "staged-snaps" {
        return Some(FileKind::Lines);
    }
    if path.starts_with(scope.join("staged-config")) && name.ends_with(".json") {
        return Some(FileKind::Json);
    }
    None
}

/// What to write at `path` for `mine`: `mine` itself when nothing changed there since this process' base (or it has
/// none, or the file is gone), else the three-way merge with what's there now. `merge` gets (base, mine, theirs).
/// `absent_unless_noted`: no base means the file wasn't there when this process first looked (one of the files
/// [`snapshot`] reads): an empty base, so what another process created meanwhile is merged in.
pub fn reconcile(path: &Path, mine: &[u8], absent_unless_noted: bool, merge: impl FnOnce(&[u8], &[u8], &[u8]) -> Result<Vec<u8>>) -> Result<Option<Vec<u8>>> {
    if !enabled() {
        return Ok(None);
    }
    let base = match base(path) {
        Some(b) => b,
        None if absent_unless_noted => Vec::new(),
        None => return Ok(None),
    };
    let theirs = match fs::read(path) {
        Ok(b) => b,
        Err(_) => return Ok(None),
    };
    if theirs == base || theirs == mine {
        return Ok(None);
    }
    if base == mine {
        // (this command didn't change it: what's there stays)
        return Ok(Some(theirs));
    }
    merge(&base, mine, &theirs).map(Some)
}

/// `index.json` / `staged-config` merged, written in `mine`'s layout (its indent and trailing newline).
pub fn merge_json_file(base: &[u8], mine: &[u8], theirs: &[u8], what: &str) -> Result<Vec<u8>> {
    let parse = |b: &[u8]| serde_json::from_slice::<Value>(b).ok();
    let (Some(mv), Some(tv)) = (parse(mine), parse(theirs)) else { return Ok(mine.to_vec()) };
    // (an empty base: the file wasn't there)
    let bv = match base.is_empty() {
        true => None,
        false => match parse(base) {
            Some(v) => Some(v),
            None => return Ok(mine.to_vec()),
        },
    };
    let merged = merge(bv.as_ref(), &mv, &tv, &Ctx::new(what, &|_, _| false))?;
    let text = String::from_utf8_lossy(mine);
    let indent = text.lines().nth(1).map(|l| l.len() - l.trim_start().len()).filter(|n| *n > 0);
    let mut out = match indent {
        Some(n) => crate::json::stringify_indent(&merged, n)?,
        None => String::from_utf8(crate::json::stringify(&merged)?)?,
    };
    if text.ends_with('\n') {
        out.push('\n');
    }
    Ok(out.into_bytes())
}

pub fn merge_bitmap(base: &[u8], mine: &[u8], theirs: &[u8]) -> Result<Vec<u8>> {
    let parse = |b: &[u8]| std::str::from_utf8(b).ok().and_then(|s| crate::workspace::jsonc::parse(s).ok());
    let (Some(bv), Some(mv), Some(tv)) = (parse(base), parse(mine), parse(theirs)) else { return Ok(mine.to_vec()) };
    let merged = merge(Some(&bv), &mv, &tv, &Ctx::new(".bitmap", &|_, _| false))?;
    Ok(crate::workspace::bitmap::BitMap::parse(&serde_json::to_string(&merged)?)?.to_string()?.into_bytes())
}

pub fn merge_lines(base: &[u8], mine: &[u8], theirs: &[u8]) -> Vec<u8> {
    let lines = |b: &[u8]| String::from_utf8_lossy(b).lines().filter(|l| !l.is_empty()).map(|l| Value::String(l.to_string())).collect::<Vec<_>>();
    let merged = merge_set(&lines(base), &lines(mine), &lines(theirs));
    merged.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join("\n").into_bytes()
}

/// A merge's context: what's merged (for an error) and whether one hash is an ancestor of another (heads).
pub struct Ctx<'a> {
    what: String,
    is_ancestor: &'a dyn Fn(&str, &str) -> bool,
}

impl<'a> Ctx<'a> {
    /// `is_ancestor(a, b)`: whether version `a` is in `b`'s history.
    pub fn new(what: &str, is_ancestor: &'a dyn Fn(&str, &str) -> bool) -> Self {
        Ctx { what: what.to_string(), is_ancestor }
    }
}

/// The three-way merge of a JSON value: `base` what both sides started from (None: neither had it).
pub fn merge(base: Option<&Value>, mine: &Value, theirs: &Value, cx: &Ctx) -> Result<Value> {
    merge_field(base, mine, theirs, "", cx)
}

fn merge_field(base: Option<&Value>, mine: &Value, theirs: &Value, field: &str, cx: &Ctx) -> Result<Value> {
    if mine == theirs || base == Some(theirs) {
        return Ok(mine.clone());
    }
    if base == Some(mine) {
        return Ok(theirs.clone());
    }
    Ok(match (mine, theirs) {
        (Value::Object(m), Value::Object(t)) => Value::Object(merge_maps(base.and_then(Value::as_object), m, t, cx)?),
        (Value::Array(m), Value::Array(t)) => {
            let empty = Vec::new();
            let b = base.and_then(Value::as_array).unwrap_or(&empty);
            if let Some(v) = merge_keyed(b, m, t, cx)? {
                Value::Array(v)
            } else if [b, m, t].iter().all(|a| a.iter().all(|v| v.is_string() || v.is_number())) {
                Value::Array(merge_set(b, m, t))
            } else {
                mine.clone()
            }
        }
        (Value::String(m), Value::String(t)) if field == "head" => {
            if (cx.is_ancestor)(m, t) {
                theirs.clone()
            } else if (cx.is_ancestor)(t, m) {
                mine.clone()
            } else {
                let from = base.and_then(Value::as_str).map(|b| format!(", both from {b}")).unwrap_or_default();
                bail!(
                    "{}: another bitx command moved its head to {t} meanwhile, and this command's head {m} doesn't descend from it{from}. Nothing was written: run the command again",
                    cx.what
                )
            }
        }
        // (a field both changed: this command's)
        _ => mine.clone(),
    })
}

fn merge_maps(base: Option<&Map<String, Value>>, m: &Map<String, Value>, t: &Map<String, Value>, cx: &Ctx) -> Result<Map<String, Value>> {
    let b = |k: &str| base.and_then(|b| b.get(k));
    let mut out = Map::new();
    for (k, mv) in m {
        match t.get(k) {
            Some(tv) => {
                out.insert(k.clone(), merge_field(b(k), mv, tv, k, cx)?);
            }
            // removed there, unchanged here: gone
            None if b(k) == Some(mv) => {}
            None => {
                out.insert(k.clone(), mv.clone());
            }
        }
    }
    for (k, tv) in t {
        // (one this command removed stays removed)
        if !m.contains_key(k) && b(k).is_none() {
            out.insert(k.clone(), tv.clone());
        }
    }
    Ok(out)
}

/// A list of strings as a set: this side's order, an item removed on either side gone, the other side's additions
/// appended.
fn merge_set(b: &[Value], m: &[Value], t: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = m.iter().filter(|v| !(b.contains(v) && !t.contains(v))).cloned().collect();
    for v in t {
        if !m.contains(v) && !b.contains(v) && !out.contains(v) {
            out.push(v.clone());
        }
    }
    out
}

/// An item's key in a keyed list: its `id` (`scope/name`, without a version), else its `hash` (VersionHistory).
fn item_key(v: &Value) -> Option<String> {
    let o = v.as_object()?;
    match o.get("id") {
        Some(Value::Object(id)) => Some(format!("{}/{}", id.get("scope").and_then(Value::as_str).unwrap_or(""), id.get("name")?.as_str()?)),
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => None,
        None => o.get("hash")?.as_str().map(String::from),
    }
}

/// A list of `{id: ...}` / `{hash: ...}` items merged by key (None: not such a list, or a key repeats).
fn merge_keyed(b: &[Value], m: &[Value], t: &[Value], cx: &Ctx) -> Result<Option<Vec<Value>>> {
    let keyed = |a: &[Value]| -> Option<Vec<(String, Value)>> {
        let v: Vec<(String, Value)> = a.iter().map(|i| item_key(i).map(|k| (k, i.clone()))).collect::<Option<_>>()?;
        let unique: std::collections::HashSet<&String> = v.iter().map(|(k, _)| k).collect();
        (unique.len() == v.len()).then_some(v)
    };
    if m.is_empty() && t.is_empty() {
        return Ok(None);
    }
    let (Some(bk), Some(mk), Some(tk)) = (keyed(b), keyed(m), keyed(t)) else { return Ok(None) };
    let find = |a: &[(String, Value)], k: &str| a.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone());
    let mut out = Vec::new();
    for (k, mv) in &mk {
        let bv = find(&bk, k);
        match find(&tk, k) {
            Some(tv) => out.push(merge_field(bv.as_ref(), mv, &tv, "", cx)?),
            None if bv.as_ref() == Some(mv) => {}
            None => out.push(mv.clone()),
        }
    }
    for (k, tv) in &tk {
        if find(&mk, k).is_none() && find(&bk, k).is_none() {
            out.push(tv.clone());
        }
    }
    Ok(Some(out))
}

/// The scope's write lock, held while a transaction re-reads, merges and swaps its pointers in.
pub struct WriteLock {
    _file: fs::File,
}

/// How long a commit waits for another one: `BITX_SCOPE_LOCK_TIMEOUT` seconds, 300 by default (a commit takes
/// milliseconds; a big import's seconds).
fn timeout() -> Duration {
    Duration::from_secs(std::env::var("BITX_SCOPE_LOCK_TIMEOUT").ok().and_then(|v| v.parse().ok()).unwrap_or(300))
}

/// Take the write lock of the scope at `scope`, waiting for another process holding it. None when the lock file
/// can't be opened (a read-only scope: the commit goes on unguarded, as before).
pub fn lock(scope: &Path) -> Result<Option<WriteLock>> {
    // (read-only mode writes nothing into the scope, not even a lock file)
    if !enabled() || crate::read_only::on() {
        return Ok(None);
    }
    lock_within(scope, timeout())
}

fn lock_within(scope: &Path, limit: Duration) -> Result<Option<WriteLock>> {
    let path = scope.join(".bitx-write.lock");
    let Ok(f) = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(&path) else { return Ok(None) };
    let got = crate::diag::lock::flock(&f, &path, "the scope's write lock", Some(limit), || {})?;
    if !got {
        let who = crate::diag::lock::holder(&path).map(|p| format!(" (pid {p})")).unwrap_or_default();
        bail!(
            "another bitx command is writing to this workspace's scope{who}: gave up waiting after {}s for {}. Run the command again once it's done (BITX_SCOPE_LOCK_TIMEOUT sets the wait, in seconds)",
            limit.as_secs(),
            path.display()
        );
    }
    Ok(Some(WriteLock { _file: f }))
}

/// A test hook (`BITX_TEST_COMMIT_BARRIER=<dir>:<n>`): a commit first waits until `n` processes reached theirs, so
/// e2e tests can line concurrent writers up between their reads and their commits.
pub fn test_barrier() {
    let Ok(spec) = std::env::var("BITX_TEST_COMMIT_BARRIER") else { return };
    let Some((dir, n)) = spec.rsplit_once(':') else { return };
    let (dir, n) = (PathBuf::from(dir), n.parse::<usize>().unwrap_or(1));
    let _ = fs::create_dir_all(&dir);
    let _ = fs::write(dir.join(std::process::id().to_string()), b"");
    let started = std::time::Instant::now();
    while fs::read_dir(&dir).map(|r| r.count()).unwrap_or(n) < n && started.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn m(b: Value, mine: Value, theirs: Value) -> Result<Value> {
        merge(Some(&b), &mine, &theirs, &Ctx::new("x", &|_, _| false))
    }

    #[test]
    fn a_component_keeps_both_sides_versions() {
        let base = json!({ "name": "a", "versions": { "0.0.1": "h1" }, "state": { "versions": {} }, "head": "h1" });
        // this command tagged 0.0.2; another one imported a remote-only 1.0.0 that isn't the head
        let mine = json!({ "name": "a", "versions": { "0.0.1": "h1", "0.0.2": "h2" }, "state": { "versions": { "0.0.2": { "local": true } } }, "head": "h2" });
        let theirs = json!({ "name": "a", "versions": { "0.0.1": "h1", "1.0.0": "h9" }, "state": { "versions": {} }, "head": "h1" });
        let out = m(base, mine, theirs).unwrap();
        assert_eq!(out["versions"], json!({ "0.0.1": "h1", "0.0.2": "h2", "1.0.0": "h9" }));
        assert_eq!(out["state"]["versions"], json!({ "0.0.2": { "local": true } }));
        assert_eq!(out["head"], "h2");
    }

    #[test]
    fn a_removal_on_one_side_stays_removed() {
        let base = json!({ "versions": { "0.0.1": "h1", "0.0.2": "h2" } });
        let mine = json!({ "versions": { "0.0.1": "h1" } });
        let theirs = json!({ "versions": { "0.0.1": "h1", "0.0.2": "h2", "0.0.3": "h3" } });
        assert_eq!(m(base, mine, theirs).unwrap(), json!({ "versions": { "0.0.1": "h1", "0.0.3": "h3" } }));
    }

    #[test]
    fn diverged_heads_are_refused_and_a_descendant_wins() {
        let base = json!({ "head": "h1" });
        let err = m(base.clone(), json!({ "head": "h2" }), json!({ "head": "h3" })).unwrap_err().to_string();
        assert!(err.contains("another bitx command moved its head to h3") && err.contains("both from h1"), "{err}");
        let anc = |a: &str, b: &str| a == "h2" && b == "h3";
        let out = merge(Some(&base), &json!({ "head": "h2" }), &json!({ "head": "h3" }), &Ctx::new("x", &anc)).unwrap();
        assert_eq!(out["head"], "h3");
    }

    #[test]
    fn the_index_unions_entries_added_on_both_sides() {
        let item = |n: &str| json!({ "id": { "scope": "", "name": n }, "isSymlink": false, "hash": format!("{n}h") });
        let base = json!({ "components": [item("a")], "lanes": [] });
        let mine = json!({ "components": [item("a"), item("b")], "lanes": [] });
        let theirs = json!({ "components": [item("a"), item("c")], "lanes": [] });
        assert_eq!(m(base.clone(), mine, theirs).unwrap()["components"], json!([item("a"), item("b"), item("c")]));
        // a removal here, an addition there
        let out = m(base, json!({ "components": [], "lanes": [] }), json!({ "components": [item("a"), item("c")], "lanes": [] })).unwrap();
        assert_eq!(out["components"], json!([item("c")]));
    }

    #[test]
    fn a_lane_merges_its_components_by_id() {
        let c = |n: &str, h: &str| json!({ "id": { "scope": "org.s", "name": n }, "head": h });
        let base = json!({ "components": [c("a", "a1"), c("b", "b1")] });
        let mine = json!({ "components": [c("a", "a2"), c("b", "b1")] });
        let theirs = json!({ "components": [c("a", "a1"), c("b", "b2"), c("n", "n1")] });
        assert_eq!(m(base, mine, theirs).unwrap()["components"], json!([c("a", "a2"), c("b", "b2"), c("n", "n1")]));
    }

    #[test]
    fn staged_snaps_union_lines() {
        assert_eq!(merge_lines(b"h1", b"h1\nh2", b"h1\nh3"), b"h1\nh2\nh3".to_vec());
        assert_eq!(merge_lines(b"h1\nh2", b"", b"h1\nh2\nh3"), b"h3".to_vec());
    }

    #[test]
    fn json_files_keep_their_layout() {
        let base = b"{\n  \"components\": []\n}\n";
        let mine = b"{\n  \"components\": [\n    {\n      \"id\": \"a\"\n    }\n  ]\n}\n";
        let theirs = b"{\n  \"components\": [\n    {\n      \"id\": \"b\"\n    }\n  ]\n}\n";
        let out = String::from_utf8(merge_json_file(base, mine, theirs, "index.json").unwrap()).unwrap();
        assert_eq!(out, "{\n  \"components\": [\n    {\n      \"id\": \"a\"\n    },\n    {\n      \"id\": \"b\"\n    }\n  ]\n}\n");
    }

    #[test]
    fn bitmap_entries_of_both_sides_are_kept() {
        let bm = |entries: Value| crate::workspace::bitmap::BitMap::parse(&entries.to_string()).unwrap().to_string().unwrap().into_bytes();
        let base = bm(json!({ "a": { "scope": "s", "version": "0.0.1" }, "b": { "scope": "s", "version": "0.0.1" }, "$schema-version": "17.0.0" }));
        let mine = bm(json!({ "a": { "scope": "s", "version": "0.0.2" }, "b": { "scope": "s", "version": "0.0.1" }, "$schema-version": "17.0.0" }));
        let theirs = bm(json!({ "a": { "scope": "s", "version": "0.0.1" }, "b": { "scope": "s", "version": "0.0.2" }, "$schema-version": "17.0.0" }));
        let out = merge_bitmap(&base, &mine, &theirs).unwrap();
        let v = crate::workspace::jsonc::parse(std::str::from_utf8(&out).unwrap()).unwrap();
        assert_eq!((v["a"]["version"].as_str(), v["b"]["version"].as_str()), (Some("0.0.2"), Some("0.0.2")));
        assert!(out.starts_with(&mine[..mine.iter().position(|c| *c == b'{').unwrap()]), "the stamp is kept");
    }

    #[test]
    fn reconcile_writes_mine_when_nothing_changed_and_merges_when_it_did() {
        let d = std::env::temp_dir().join(format!("bitx-scope-write-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let p = d.join("staged-snaps");
        fs::write(&p, "h1").unwrap();
        note(&p, b"h1");
        assert_eq!(reconcile(&p, b"h1\nh2", false, |b, m, t| Ok(merge_lines(b, m, t))).unwrap(), None, "unchanged since read: mine as is");
        fs::write(&p, "h1\nh3").unwrap();
        assert_eq!(reconcile(&p, b"h1\nh2", false, |b, m, t| Ok(merge_lines(b, m, t))).unwrap(), Some(b"h1\nh2\nh3".to_vec()));
        set(&p, Some(b"h1\nh2\nh3"));
        fs::write(&p, "h1\nh2\nh3").unwrap();
        assert_eq!(reconcile(&p, b"h1\nh2\nh3\nh4", false, |b, m, t| Ok(merge_lines(b, m, t))).unwrap(), None, "the base moves with this process' writes");
        // a file that wasn't there when this process looked, created by another one meanwhile
        let q = d.join("created");
        fs::write(&q, "t1").unwrap();
        assert_eq!(reconcile(&q, b"m1", false, |b, m, t| Ok(merge_lines(b, m, t))).unwrap(), None);
        assert_eq!(reconcile(&q, b"m1", true, |b, m, t| Ok(merge_lines(b, m, t))).unwrap(), Some(b"m1\nt1".to_vec()));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn the_write_lock_is_exclusive_and_times_out_naming_the_holder() {
        let d = std::env::temp_dir().join(format!("bitx-scope-lock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let held = lock_within(&d, Duration::ZERO).unwrap().expect("taken");
        let err = lock_within(&d, Duration::ZERO).err().expect("held by the first one").to_string();
        assert!(err.contains("another bitx command is writing to this workspace's scope"), "{err}");
        // (Windows locks the file's bytes: the holder's pid can't be read while it's held)
        if cfg!(unix) {
            assert!(err.contains(&format!("(pid {})", std::process::id())), "{err}");
        }
        drop(held);
        assert!(lock_within(&d, Duration::ZERO).unwrap().is_some(), "taken once let go");
        let _ = fs::remove_dir_all(&d);
    }
}
