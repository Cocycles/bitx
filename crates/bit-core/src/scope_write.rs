//! Concurrent writers to one scope. A command reads `index.json`, `.bitmap`, `staged-snaps`, `staged-config/*` and
//! the mutable objects (Component, Lane, LaneHistory, VersionHistory) early and writes them back whole when its
//! [`crate::repo::Transaction`] commits, so another bitx command committing in between (parallel agents in one
//! workspace) would have its changes overwritten. A commit therefore takes the scope's write lock
//! (`<scope>/.bitx-scope.lock`, flock/LockFileEx: released by the OS with its process, so a holder that died leaves
//! no stale lock), re-reads each of those targets under it, and when another process changed one since this process
//! first read it, merges three ways: what this process first saw (its base, recorded here as files are read), what
//! it means to write, and what's on disk now. Maps and keyed lists are unioned (keys added on either side kept, keys
//! removed on one side gone), a field changed on both sides keeps this command's value, except a `head` - there the
//! descendant wins, and two heads that diverged are refused. Readers take no lock: every write is a rename.
//!
//! The other read-modify-writes of those pointers outside a transaction (an import's merge of fetched Components,
//! VersionHistories and Lanes; its index.json, refs/remotes and scope.json updates; `.bitmap` written directly) take
//! the same lock.
//!
//! This is below the workspace's one-writer lock (`<scope>/bitx-write.lock`, taken by writing CLI commands and API
//! calls for their whole run: capabilities `units`). That one serializes whole commands in one workspace; this one
//! guards the scope itself, for the writers the workspace lock doesn't cover: processes a lock holder starts (hooks,
//! scripts, builds: `BITX_WRITE_LOCK_HELD`), commands that don't take it, and - with worktrees - several workspaces
//! sharing one scope, each with its own workspace lock.
//!
//! `BITX_NO_SCOPE_MERGE=1` turns it off (the whole files as the command built them, as before).

/// The scope write lock's file, in the scope.
pub const LOCK_FILE: &str = ".bitx-scope.lock";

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

/// The scopes [`snapshot`] has read since the last [`begin`] of each.
fn seen() -> &'static Mutex<std::collections::HashSet<PathBuf>> {
    static SEEN: OnceLock<Mutex<std::collections::HashSet<PathBuf>>> = OnceLock::new();
    SEEN.get_or_init(Default::default)
}

/// A new command (or API call) starts writing in the workspace whose scope is `scope` and `.bitmap` is `bitmap`: the
/// bases this process recorded for them so far are dropped and the scope's pointer files snapshotted again.
///
/// The bases are process-wide and keep the earliest read, which is right within one command (what it builds comes
/// from that read or a later one). A process serving several commands (`bitx start`'s `/api/v1`, MCP) would
/// otherwise merge a later command's writes against what an earlier one read: a `reset` back to a state equal to
/// that stale base would read as "nothing changed here" and keep another process' newer snap on disk, reporting
/// success. Called by the workspace's write lock when a write starts (capabilities `units`).
pub fn begin(scope: &Path, bitmap: &Path) {
    if !enabled() {
        return;
    }
    let s = fs::canonicalize(scope).unwrap_or_else(|_| scope.to_path_buf());
    // (a child worktree's shared pointers are in the scope it shares: crate::worktree)
    let shared = crate::worktree::shared_scope(scope);
    let sh = fs::canonicalize(&shared).unwrap_or_else(|_| shared.clone());
    let b = key(bitmap);
    bases().lock().unwrap().retain(|k, _| !k.starts_with(&s) && !k.starts_with(scope) && !k.starts_with(&sh) && !k.starts_with(&shared) && *k != b);
    {
        let mut seen = seen().lock().unwrap();
        seen.remove(scope);
        seen.remove(&s);
    }
    snapshot(scope);
}

/// The scope's pointer files as they are when this process first opens it (see [`note`]): `index.json`,
/// `staged-snaps`, `scope.json`, `refs/remotes/**`, `staged-config/**`. Once per scope (until its next [`begin`]).
pub fn snapshot(scope: &Path) {
    if !enabled() || !seen().lock().unwrap().insert(scope.to_path_buf()) {
        return;
    }
    // (a child worktree's shared pointers are in the scope it shares; its staged files are its own)
    let shared = crate::worktree::shared_scope(scope);
    for p in [shared.join("index.json"), scope.join("staged-snaps"), shared.join("scope.json")] {
        if let Ok(b) = fs::read(&p) {
            note(&p, &b);
        }
    }
    let remotes = shared.join("refs").join("remotes");
    let mut dirs = vec![scope.join("staged-config"), remotes.clone()];
    while let Some(d) = dirs.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "json") || (p.starts_with(&remotes) && !is_temp_name(&p)) {
                if let Ok(b) = fs::read(&p) {
                    note(&p, &b);
                }
            }
        }
    }
}

/// A temp file a write left beside its target (`.name.<pid>.<n>`, `name.<pid>.<uuid>.tmp`): not a pointer.
fn is_temp_name(p: &Path) -> bool {
    p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with('.') || n.ends_with(".tmp"))
}

/// How a transaction's file target is merged with what another process wrote meanwhile.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FileKind {
    /// `index.json`, `scope.json`, `staged-config/*.json`
    Json,
    /// `refs/remotes/<scope>/<lane>`: JSON whose `head`s are what a remote said ([`Ctx::remote`])
    RemoteRef,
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
    let shared = crate::worktree::shared_scope(scope);
    if (parent == scope || parent == shared) && (name == "index.json" || name == "scope.json") {
        return Some(FileKind::Json);
    }
    if (path.starts_with(scope.join("refs").join("remotes")) || path.starts_with(shared.join("refs").join("remotes"))) && !is_temp_name(path) {
        return Some(FileKind::RemoteRef);
    }
    if parent == scope && name == "staged-snaps" {
        return Some(FileKind::Lines);
    }
    if path.starts_with(scope.join("staged-config")) && name.ends_with(".json") {
        return Some(FileKind::Json);
    }
    None
}

/// What a write becomes once it's reconciled with what's on disk ([`reconcile`]).
#[derive(Debug, PartialEq)]
pub enum Reconciled {
    /// `mine` as it is
    Mine,
    /// these bytes instead (what's there, or the merge)
    Write(Vec<u8>),
    /// nothing: another process deleted the file, and once that's taken into account nothing of this process' is
    /// left to write (it stays deleted)
    Deleted,
}

impl Reconciled {
    /// The bytes to write for `mine`, None when it stays deleted.
    pub fn bytes<'a>(&'a self, mine: &'a [u8]) -> Option<&'a [u8]> {
        match self {
            Reconciled::Mine => Some(mine),
            Reconciled::Write(b) => Some(b),
            Reconciled::Deleted => None,
        }
    }
}

/// What to write at `path` for `mine`: `mine` itself when nothing changed there since this process' base (or it has
/// none), else the three-way merge with what's there now. `merge` gets (base, mine, theirs).
///
/// A file another process deleted since the base is a deletion on their side: it stays deleted when this process
/// didn't change it, else what this process added to the base is kept - `merge` gets an empty `theirs`, which the
/// file mergers read as "nothing left there" - and a result with nothing in it stays deleted too.
///
/// `absent_unless_noted`: no base means the file wasn't there when this process first looked (one of the files
/// [`snapshot`] reads): an empty base, so what another process created meanwhile is merged in.
pub fn reconcile(path: &Path, mine: &[u8], absent_unless_noted: bool, merge: impl FnOnce(&[u8], &[u8], &[u8]) -> Result<Vec<u8>>) -> Result<Reconciled> {
    if !enabled() {
        return Ok(Reconciled::Mine);
    }
    let base = match base(path) {
        Some(b) => b,
        None if absent_unless_noted => Vec::new(),
        None => return Ok(Reconciled::Mine),
    };
    reconcile_against(path, mine, base, merge)
}

/// [`reconcile`] against a base the caller knows exactly - the bytes `mine` was built from (a `.bitmap` as
/// [`crate::workspace::bitmap::BitMap::load`] read it) - instead of this process' recorded one.
pub fn reconcile_against(path: &Path, mine: &[u8], base: Vec<u8>, merge: impl FnOnce(&[u8], &[u8], &[u8]) -> Result<Vec<u8>>) -> Result<Reconciled> {
    if !enabled() {
        return Ok(Reconciled::Mine);
    }
    let theirs = match fs::read(path) {
        Ok(b) => b,
        // (deleted by another process since the base - or never there, when the base is empty too)
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if base.is_empty() {
                return Ok(Reconciled::Mine);
            }
            if base == mine {
                return Ok(Reconciled::Deleted);
            }
            let kept = merge(&base, mine, b"")?;
            return Ok(if is_empty_content(&kept) { Reconciled::Deleted } else { Reconciled::Write(kept) });
        }
        Err(_) => return Ok(Reconciled::Mine),
    };
    if theirs == base || theirs == mine {
        return Ok(Reconciled::Mine);
    }
    if base == mine {
        // (this command didn't change it: what's there stays)
        return Ok(Reconciled::Write(theirs));
    }
    merge(&base, mine, &theirs).map(Reconciled::Write)
}

/// A merge result with nothing in it: blank, or an empty JSON list or map.
fn is_empty_content(b: &[u8]) -> bool {
    let t = String::from_utf8_lossy(b);
    let t = t.trim();
    t.is_empty() || t == "[]" || t == "{}"
}

/// A scope file of `kind` merged three ways ([`reconcile`]'s `merge`). `is_ancestor` for a remote ref's heads.
pub fn merge_file(kind: FileKind, what: &str, base: &[u8], mine: &[u8], theirs: &[u8], is_ancestor: &dyn Fn(&str, &str) -> bool) -> Result<Vec<u8>> {
    match kind {
        FileKind::Json => merge_json_file(base, mine, theirs, &Ctx::plain(what)),
        FileKind::RemoteRef => merge_json_file(base, mine, theirs, &Ctx::remote(what, is_ancestor)),
        FileKind::Bitmap => merge_bitmap(base, mine, theirs),
        FileKind::Lines => Ok(merge_lines(base, mine, theirs)),
    }
}

/// `index.json` / `staged-config` / a remote ref merged, written in `mine`'s layout (its indent and trailing
/// newline). An empty `theirs`: the file is gone there - an empty list or map of `mine`'s kind.
pub fn merge_json_file(base: &[u8], mine: &[u8], theirs: &[u8], cx: &Ctx) -> Result<Vec<u8>> {
    let parse = |b: &[u8]| serde_json::from_slice::<Value>(b).ok();
    let Some(mv) = parse(mine) else { return Ok(mine.to_vec()) };
    let tv = match theirs.is_empty() {
        true => match mv {
            Value::Array(_) => Value::Array(Vec::new()),
            _ => Value::Object(Map::new()),
        },
        false => match parse(theirs) {
            Some(v) => v,
            None => return Ok(mine.to_vec()),
        },
    };
    // (an empty base: the file wasn't there)
    let bv = match base.is_empty() {
        true => None,
        false => match parse(base) {
            Some(v) => Some(v),
            None => return Ok(mine.to_vec()),
        },
    };
    let merged = merge(bv.as_ref(), &mv, &tv, cx)?;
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
    let merged = merge(Some(&bv), &mv, &tv, &Ctx::plain(".bitmap"))?;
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
    heads: Heads,
}

/// What a `head` field both sides changed means.
#[derive(Clone, Copy, PartialEq)]
enum Heads {
    /// a local head (a Component's, a Lane's component's): the descendant wins, diverged heads are refused
    Local,
    /// what a remote said (refs/remotes): the descendant when the history is known here, else the other process'
    /// (a fetch that wrote it meanwhile is fresher than what this process read or pushed before)
    Remote,
    /// a field like any other
    Plain,
}

impl<'a> Ctx<'a> {
    /// `is_ancestor(a, b)`: whether version `a` is in `b`'s history.
    pub fn new(what: &str, is_ancestor: &'a dyn Fn(&str, &str) -> bool) -> Self {
        Ctx { what: what.to_string(), is_ancestor, heads: Heads::Local }
    }

    /// A file's merge: no field is a head.
    pub fn plain(what: &str) -> Self {
        Ctx { what: what.to_string(), is_ancestor: &|_, _| false, heads: Heads::Plain }
    }

    /// A remote ref's merge (refs/remotes/<scope>/<lane>): see [`Heads::Remote`].
    pub fn remote(what: &str, is_ancestor: &'a dyn Fn(&str, &str) -> bool) -> Self {
        Ctx { what: what.to_string(), is_ancestor, heads: Heads::Remote }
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
        (Value::String(m), Value::String(t)) if field == "head" && cx.heads == Heads::Remote => {
            if (cx.is_ancestor)(t, m) {
                mine.clone()
            } else {
                theirs.clone()
            }
        }
        (Value::String(m), Value::String(t)) if field == "head" && cx.heads == Heads::Local => {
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

/// An item's key in a keyed list: its `id` (`scope/name`, without a version), else its `hash` (VersionHistory), else
/// its `localLane` (scope.json's lane tracking).
fn item_key(v: &Value) -> Option<String> {
    let o = v.as_object()?;
    match o.get("id") {
        Some(Value::Object(id)) => Some(format!("{}/{}", id.get("scope").and_then(Value::as_str).unwrap_or(""), id.get("name")?.as_str()?)),
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => None,
        None => match o.get("hash") {
            Some(h) => h.as_str().map(String::from),
            None => o.get("localLane")?.as_str().map(|l| format!("lane:{l}")),
        },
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

/// The scope's write lock, held while a transaction re-reads, merges and swaps its pointers in, and around every
/// other read-modify-write of a shared pointer (an import's Component, VersionHistory and Lane objects, index.json,
/// refs/remotes, scope.json, a `.bitmap` written outside a transaction).
///
/// Re-entrant on one thread: a thread holding it takes it again for free (an import's write of index.json inside
/// one that already holds it), so a nested writer can't deadlock on its own process' flock. Another thread of the
/// same process waits for it as another process does.
pub struct WriteLock {
    scope: PathBuf,
}

/// The flock a thread of this process holds on a scope, and how many times that thread took it.
struct Held {
    _file: fs::File,
    owner: std::thread::ThreadId,
    depth: usize,
}

fn held() -> &'static (Mutex<HashMap<PathBuf, Held>>, std::sync::Condvar) {
    static H: OnceLock<(Mutex<HashMap<PathBuf, Held>>, std::sync::Condvar)> = OnceLock::new();
    H.get_or_init(Default::default)
}

impl Drop for WriteLock {
    fn drop(&mut self) {
        let (map, freed) = held();
        let mut map = map.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = map.get_mut(&self.scope) {
            h.depth -= 1;
            if h.depth == 0 {
                // (dropping the file lets the flock go)
                map.remove(&self.scope);
                freed.notify_all();
            }
        }
    }
}

/// How long a commit waits for another one: `BITX_SCOPE_LOCK_TIMEOUT` seconds, 300 by default (a commit takes
/// milliseconds; a big import's seconds).
fn timeout() -> Duration {
    Duration::from_secs(std::env::var("BITX_SCOPE_LOCK_TIMEOUT").ok().and_then(|v| v.parse().ok()).unwrap_or(300))
}

/// Take the write lock of the scope at `scope`, waiting for another process (or another thread of this one) holding
/// it. None when the lock file can't be opened (a read-only scope: the write goes on unguarded, as before), in
/// read-only mode, and with `BITX_NO_SCOPE_MERGE=1`.
///
/// Never hold it across work that waits on other threads taking it (a rayon loop whose items write pointers): they
/// would wait for the holder, which waits for them.
pub fn lock(scope: &Path) -> Result<Option<WriteLock>> {
    // (read-only mode writes nothing into the scope, not even a lock file)
    if !enabled() || crate::read_only::on() {
        return Ok(None);
    }
    // (one lock for every workspace sharing the scope: a child worktree's is its parent's - crate::worktree)
    let scope = &crate::worktree::shared_scope(scope);
    let k = fs::canonicalize(scope).unwrap_or_else(|_| scope.to_path_buf());
    let me = std::thread::current().id();
    let (map, freed) = held();
    let started = std::time::Instant::now();
    {
        let mut m = map.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match m.get_mut(&k) {
                Some(h) if h.owner == me => {
                    h.depth += 1;
                    return Ok(Some(WriteLock { scope: k }));
                }
                Some(_) => {
                    let left = timeout().saturating_sub(started.elapsed());
                    if left.is_zero() {
                        bail!("another thread of this bitx command held the scope's write lock ({}) for over {}s", scope.join(LOCK_FILE).display(), timeout().as_secs());
                    }
                    m = freed.wait_timeout(m, left).unwrap_or_else(|e| e.into_inner()).0;
                }
                None => break,
            }
        }
    }
    // (two threads of this process that both found it free: their flocks, on two files, take turns)
    let Some(file) = lock_within(scope, timeout().saturating_sub(started.elapsed()))? else { return Ok(None) };
    map.lock().unwrap_or_else(|e| e.into_inner()).insert(k.clone(), Held { _file: file, owner: me, depth: 1 });
    Ok(Some(WriteLock { scope: k }))
}

/// `f` under the scope's write lock ([`lock`]).
pub fn with_lock<T>(scope: &Path, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let _writing = lock(scope)?;
    f()
}

/// The flock itself (not re-entrant): the open lock file, held until it's dropped.
fn lock_within(scope: &Path, limit: Duration) -> Result<Option<fs::File>> {
    let path = scope.join(LOCK_FILE);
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
    Ok(Some(f))
}

/// `staged-snaps` emptied (an export sent every snap staged when it read it): under the write lock, the lines another
/// bitx command staged since then stay; the file goes when none did.
pub fn clear_staged_snaps(scope: &Path) -> Result<()> {
    let path = scope.join("staged-snaps");
    let _writing = lock(scope)?;
    let left = match reconcile(&path, b"", true, |b, m, t| Ok(merge_lines(b, m, t)))? {
        Reconciled::Write(b) => b,
        Reconciled::Mine | Reconciled::Deleted => Vec::new(),
    };
    if left.iter().all(u8::is_ascii_whitespace) {
        let _ = fs::remove_file(&path);
        set(&path, None);
    } else {
        crate::platform::write_replacing(&path, &left)?;
        set(&path, Some(&left));
    }
    Ok(())
}

/// A pointer file written outside a transaction, under the write lock (the caller holds it): merged with what
/// another process wrote there since, as a commit does ([`reconcile`]), then renamed into place. `.bitmap` and the
/// scope's pointer files ([`file_kind`]); anything else is written as given.
///
/// `read`: the bytes `mine` was built from, when the caller has them (a [`crate::workspace::bitmap::BitMap`]'s
/// `loaded_from`) - the exact base, whatever this process read before (an earlier call of a long-running process, one
/// classified as a read that still syncs `.bitmap`) or since. Without it, this process' recorded base.
pub fn write_pointer_file(scope: &Path, path: &Path, mine: &[u8], read: Option<&[u8]>) -> Result<()> {
    let merged = match file_kind(scope, path) {
        Some(kind) => {
            let what = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            // (no Version history here: a remote ref's head both changed is the other process')
            let merge = |b: &[u8], m: &[u8], t: &[u8]| merge_file(kind, &what, b, m, t, &|_, _| false);
            match read {
                Some(base) => reconcile_against(path, mine, base.to_vec(), merge)?,
                None => reconcile(path, mine, kind != FileKind::Bitmap, merge)?,
            }
        }
        None => Reconciled::Mine,
    };
    let Some(bytes) = merged.bytes(mine) else {
        set(path, None);
        return Ok(());
    };
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    crate::platform::write_replacing(path, bytes)?;
    set(path, Some(bytes));
    Ok(())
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
        let out = String::from_utf8(merge_json_file(base, mine, theirs, &Ctx::plain("index.json")).unwrap()).unwrap();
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
        assert_eq!(reconcile(&p, b"h1\nh2", false, |b, m, t| Ok(merge_lines(b, m, t))).unwrap(), Reconciled::Mine, "unchanged since read: mine as is");
        fs::write(&p, "h1\nh3").unwrap();
        assert_eq!(reconcile(&p, b"h1\nh2", false, |b, m, t| Ok(merge_lines(b, m, t))).unwrap(), Reconciled::Write(b"h1\nh2\nh3".to_vec()));
        set(&p, Some(b"h1\nh2\nh3"));
        fs::write(&p, "h1\nh2\nh3").unwrap();
        assert_eq!(reconcile(&p, b"h1\nh2\nh3\nh4", false, |b, m, t| Ok(merge_lines(b, m, t))).unwrap(), Reconciled::Mine, "the base moves with this process' writes");
        // a file that wasn't there when this process looked, created by another one meanwhile
        let q = d.join("created");
        fs::write(&q, "t1").unwrap();
        assert_eq!(reconcile(&q, b"m1", false, |b, m, t| Ok(merge_lines(b, m, t))).unwrap(), Reconciled::Mine);
        assert_eq!(reconcile(&q, b"m1", true, |b, m, t| Ok(merge_lines(b, m, t))).unwrap(), Reconciled::Write(b"m1\nt1".to_vec()));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_file_another_process_deleted_stays_deleted_but_for_what_this_one_added() {
        let d = std::env::temp_dir().join(format!("bitx-scope-deleted-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        // staged-snaps: an export cleared h1 while a snap that had read it staged h2
        let p = d.join("staged-snaps");
        note(&p, b"h1");
        let lines = |b: &[u8], m: &[u8], t: &[u8]| Ok(merge_lines(b, m, t));
        assert_eq!(reconcile(&p, b"h1\nh2", true, lines).unwrap(), Reconciled::Write(b"h2".to_vec()), "the exported h1 doesn't come back");
        assert_eq!(reconcile(&p, b"h1", true, lines).unwrap(), Reconciled::Deleted, "nothing changed here: it stays deleted");
        assert_eq!(reconcile(&p, b"", true, lines).unwrap(), Reconciled::Deleted, "removed on both sides");
        // a remote ref removed (lane remove) while this process moved one of its heads and left another as it was
        let r = d.join("main");
        let refs = |items: Value| serde_json::to_vec(&items).unwrap();
        let item = |n: &str, h: &str| json!({ "id": { "scope": "org.s", "name": n }, "head": h });
        note(&r, &refs(json!([item("a", "a1"), item("b", "b1")])));
        let out = reconcile(&r, &refs(json!([item("a", "a2"), item("b", "b1")])), false, |b, m, t| merge_file(FileKind::RemoteRef, "main", b, m, t, &|_, _| false)).unwrap();
        let Reconciled::Write(bytes) = out else { panic!("{out:?}") };
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), json!([item("a", "a2")]));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_remote_refs_head_both_changed_is_the_descendant_else_theirs() {
        let r = |h: &str| json!([{ "id": { "scope": "org.s", "name": "a" }, "head": h }]);
        // (an export pushed h2 while a fetch recorded the remote's newer h3, a descendant of h2)
        let h3_descends = |a: &str, b: &str| a == "h2" && b == "h3";
        let out = merge(Some(&r("h1")), &r("h2"), &r("h3"), &Ctx::remote("ref", &h3_descends)).unwrap();
        assert_eq!(out, r("h3"));
        let h2_descends = |a: &str, b: &str| a == "h3" && b == "h2";
        assert_eq!(merge(Some(&r("h1")), &r("h2"), &r("h3"), &Ctx::remote("ref", &h2_descends)).unwrap(), r("h2"));
        // unknown history: theirs (the fetch is fresher), never a refusal
        assert_eq!(merge(Some(&r("h1")), &r("h2"), &r("h3"), &Ctx::remote("ref", &|_, _| false)).unwrap(), r("h3"));
    }

    #[test]
    fn begin_drops_what_earlier_commands_of_this_process_read() {
        let d = std::env::temp_dir().join(format!("bitx-scope-begin-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let scope = d.join(".bit");
        fs::create_dir_all(&scope).unwrap();
        let snaps = scope.join("staged-snaps");
        let bitmap = d.join(".bitmap");
        // an earlier command of this (long-running) process read h1
        fs::write(&snaps, "h1").unwrap();
        note(&snaps, b"h1");
        note(&bitmap, b"old");
        // another process staged h2 since; this process' next command resets back to h1 only
        fs::write(&snaps, "h1\nh2").unwrap();
        let lines = |b: &[u8], m: &[u8], t: &[u8]| Ok(merge_lines(b, m, t));
        assert_eq!(reconcile(&snaps, b"h1", true, lines).unwrap(), Reconciled::Write(b"h1\nh2".to_vec()), "a stale base keeps their h2: the bug");
        begin(&scope, &bitmap);
        assert_eq!(reconcile(&snaps, b"h1", true, lines).unwrap(), Reconciled::Mine, "the new command's base is what's there now: its h1 is written");
        assert_eq!(base(&bitmap), None, ".bitmap's base is read again by the command");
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

    #[test]
    fn the_write_lock_is_reentrant_on_its_thread_and_exclusive_across_threads() {
        let d = std::env::temp_dir().join(format!("bitx-scope-reentrant-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let outer = lock(&d).unwrap().expect("taken");
        // (a nested writer on the same thread: no deadlock on its own flock)
        let inner = lock(&d).unwrap().expect("taken again");
        drop(inner);
        let (tx, rx) = std::sync::mpsc::channel();
        let dir = d.clone();
        let other = std::thread::spawn(move || {
            let _l = lock(&dir).unwrap();
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "another thread waits while this one holds it");
        drop(outer);
        rx.recv_timeout(Duration::from_secs(10)).expect("the other thread gets it once it's let go");
        other.join().unwrap();
        assert!(lock_within(&d, Duration::ZERO).unwrap().is_some(), "and the flock is gone with the last holder");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_remote_ref_head_is_a_plain_field_and_lane_tracking_merges_by_lane() {
        let r = |n: &str, h: &str| json!({ "id": { "scope": "org.s", "name": n }, "head": h });
        let out = merge(Some(&json!([r("a", "a1")])), &json!([r("a", "a2")]), &json!([r("a", "a3"), r("b", "b1")]), &Ctx::plain("refs")).unwrap();
        assert_eq!(out, json!([r("a", "a2"), r("b", "b1")]), "what a remote said isn't refused as a diverged local head");
        let t = |l: &str| json!({ "localLane": l, "remoteLane": l, "remoteScope": "org.s" });
        let base = json!({ "lanes": { "tracking": [t("x")], "new": ["x"] } });
        let mine = json!({ "lanes": { "tracking": [t("x"), t("y")], "new": ["x", "y"] } });
        let theirs = json!({ "lanes": { "tracking": [t("x"), t("z")], "new": ["x", "z"] } });
        let out = merge(Some(&base), &mine, &theirs, &Ctx::plain("scope.json")).unwrap();
        assert_eq!(out["lanes"]["tracking"], json!([t("x"), t("y"), t("z")]));
        assert_eq!(out["lanes"]["new"], json!(["x", "y", "z"]));
    }

    #[test]
    fn scope_json_and_remote_refs_are_merged_pointers() {
        let s = Path::new("/ws/.bit");
        assert_eq!(file_kind(s, &s.join("scope.json")), Some(FileKind::Json));
        assert_eq!(file_kind(s, &s.join("refs/remotes/org.s/main")), Some(FileKind::RemoteRef));
        assert_eq!(file_kind(s, &s.join("refs/remotes/org.s/.main.123.4")), None);
        assert_eq!(file_kind(s, &s.join("last-export.json")), None);
    }

    #[test]
    fn clearing_staged_snaps_keeps_what_another_command_staged_meanwhile() {
        let d = std::env::temp_dir().join(format!("bitx-scope-clear-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let p = d.join("staged-snaps");
        fs::write(&p, "h1\nh2").unwrap();
        note(&p, b"h1\nh2");
        // (another command staged h3 after this one read the file)
        fs::write(&p, "h1\nh2\nh3").unwrap();
        clear_staged_snaps(&d).unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "h3");
        clear_staged_snaps(&d).unwrap();
        assert!(!p.exists(), "nothing left: the file goes");
        let _ = fs::remove_dir_all(&d);
    }
}
