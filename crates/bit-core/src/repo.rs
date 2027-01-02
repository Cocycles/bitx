//! The local scope: `<scope>/objects/xx/yyyy...` loose objects plus index.json and refs.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;

use crate::hash::is_hash;
use crate::object::{ObjectType, RawObject};

pub struct Repository {
    /// The local scope dir: per-workspace state (staged files, caches, locks).
    pub path: PathBuf,
    /// Where the objects and the shared pointers (`index.json`, `refs/`, `scope.json`, the journal, the scope write
    /// lock) are: `path` itself, except in a child worktree's state dir (crate::worktree::shared_scope).
    pub shared: PathBuf,
}

static WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// An object's path in read-only mode's temporary store (crate::read_only); None when the mode is off.
fn overlay_path(hash: &str) -> Option<PathBuf> {
    crate::read_only::objects().map(|o| o.join(&hash[..2]).join(&hash[2..]))
}

impl Repository {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let shared = crate::worktree::shared_scope(&path);
        if !shared.join("objects").is_dir() && !shared.join("scope.json").is_file() {
            if shared != path {
                bail!("{} is not a bit scope (no objects dir or scope.json): the scope this worktree shares ({}) is gone", shared.display(), path.display());
            }
            bail!("{} is not a bit scope (no objects dir or scope.json)", path.display());
        }
        let repo = Self { path, shared };
        repo.recover()?;
        // (what a commit's merge starts from: crate::scope_write)
        crate::scope_write::snapshot(&repo.path);
        Ok(repo)
    }

    /// A repository at `path` as is (no recovery, no snapshot): tests and tools building a scope.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        Self { shared: crate::worktree::shared_scope(&path), path }
    }

    pub fn objects_dir(&self) -> PathBuf {
        self.shared.join("objects")
    }

    pub fn object_path(&self, hash: &str) -> PathBuf {
        self.objects_dir().join(&hash[..2]).join(&hash[2..])
    }

    pub fn has(&self, hash: &str) -> bool {
        self.object_path(hash).is_file() || overlay_path(hash).is_some_and(|p| p.is_file())
    }

    pub fn read_compressed(&self, hash: &str) -> Result<Option<Vec<u8>>> {
        // read-only mode: what was fetched meanwhile is in its temporary store
        for path in std::iter::once(self.object_path(hash)).chain(overlay_path(hash)) {
            match fs::read(&path) {
                Ok(b) => return Ok(Some(b)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e).with_context(|| format!("reading object {hash}")),
            }
        }
        Ok(None)
    }

    pub fn load(&self, hash: &str) -> Result<Option<RawObject>> {
        let Some(compressed) = self.read_compressed(hash)? else { return Ok(None) };
        let obj = RawObject::decompress(&compressed).with_context(|| format!("object {hash}"))?;
        crate::scope_write::note_object(&self.object_path(hash), obj.kind, &compressed);
        Ok(Some(obj))
    }

    pub fn load_required(&self, hash: &str) -> Result<RawObject> {
        self.load(hash)?.ok_or_else(|| anyhow!("object {hash} is missing from the local scope"))
    }

    pub fn load_json(&self, hash: &str) -> Result<Option<(ObjectType, Value)>> {
        Ok(match self.load(hash)? {
            Some(o) => Some((o.kind, o.json_value()?)),
            None => None,
        })
    }

    /// Atomic write: temp file in the same dir, then rename. Existing objects are left untouched.
    pub fn write(&self, obj: &RawObject) -> Result<()> {
        if self.has(&obj.hash) {
            return Ok(());
        }
        self.write_compressed(&obj.hash, &obj.compress()?)
    }

    pub fn write_compressed(&self, hash: &str, compressed: &[u8]) -> Result<()> {
        // read-only mode: into the temporary store, never the scope
        if let Some(path) = overlay_path(hash) {
            fs::create_dir_all(path.parent().unwrap())?;
            let tmp = path.with_extension(format!("{}.{}", std::process::id(), WRITE_COUNTER.fetch_add(1, Ordering::Relaxed)));
            fs::write(&tmp, compressed)?;
            fs::rename(&tmp, &path)?;
            return Ok(());
        }
        let path = self.object_path(hash);
        let dir = path.parent().unwrap();
        // objects/ and its fan-out dir, never the scope itself: a write that outlives its scope (background work
        // in a workspace just removed) fails instead of bringing the directory back
        for d in [dir.parent().unwrap(), dir] {
            match fs::create_dir(d) {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e).with_context(|| format!("writing object {hash} into {}", self.path.display())),
                _ => {}
            }
        }
        let n = WRITE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".{}.{}.{}", &hash[2..], std::process::id(), n));
        {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(compressed)?;
        }
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// All object hashes on disk (40-hex names only, like Bit).
    pub fn list_hashes(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let dir = self.objects_dir();
        if !dir.is_dir() {
            return Ok(out);
        }
        for prefix in fs::read_dir(&dir)? {
            let prefix = prefix?;
            let p = prefix.file_name().to_string_lossy().to_string();
            if p.len() != 2 || !prefix.file_type()?.is_dir() {
                continue;
            }
            for entry in fs::read_dir(prefix.path())? {
                let name = entry?.file_name().to_string_lossy().to_string();
                let hash = format!("{p}{name}");
                if is_hash(&hash) {
                    out.push(hash);
                }
            }
        }
        Ok(out)
    }

    /// Resolve a full or short (3..39 chars) hash. Errors when ambiguous.
    pub fn resolve_hash(&self, short: &str) -> Result<Option<String>> {
        let short = short.to_ascii_lowercase();
        if is_hash(&short) {
            return Ok(self.has(&short).then_some(short));
        }
        if short.len() < 3 || !short.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(None);
        }
        let dir = self.objects_dir().join(&short[..2]);
        let rest = &short[2..];
        let mut found = Vec::new();
        if let Ok(entries) = fs::read_dir(&dir) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with(rest) && is_hash(&format!("{}{}", &short[..2], name)) {
                    found.push(format!("{}{}", &short[..2], name));
                }
            }
        }
        match found.len() {
            0 => Ok(None),
            1 => Ok(found.pop()),
            n => bail!("hash prefix '{short}' is ambiguous ({n} objects match)"),
        }
    }

    pub fn scope_json(&self) -> Result<Option<Value>> {
        read_json_opt(&self.shared.join("scope.json"))
    }

    /// The shared scope's `index.json`.
    pub fn index_path(&self) -> PathBuf {
        self.shared.join("index.json")
    }

    /// The shared scope's `scope.json`.
    pub fn scope_json_path(&self) -> PathBuf {
        self.shared.join("scope.json")
    }

    /// The shared scope's `refs/remotes/<scope>/<lane>`.
    pub fn remote_ref_path(&self, remote_scope: &str, lane: &str) -> PathBuf {
        self.remote_refs_dir().join(remote_scope).join(lane)
    }

    /// The shared scope's `refs/remotes`.
    pub fn remote_refs_dir(&self) -> PathBuf {
        self.shared.join("refs").join("remotes")
    }

    pub fn read_index(&self) -> Result<ScopeIndex> {
        let v = read_json_opt(&self.index_path())?;
        ScopeIndex::from_value(v.unwrap_or(Value::Null))
    }

    /// `refs/remotes/<scope>/<lane>`: `[{"id":{"scope","name"},"head"}]`
    pub fn remote_lane_heads(&self, remote_scope: &str, lane: &str) -> Result<Vec<RemoteHead>> {
        let v = read_json_opt(&self.remote_ref_path(remote_scope, lane))?;
        let mut out = Vec::new();
        if let Some(Value::Array(items)) = v {
            for item in items {
                let scope = item["id"]["scope"].as_str().unwrap_or_default().to_string();
                let name = item["id"]["name"].as_str().unwrap_or_default().to_string();
                let head = item["head"].as_str().unwrap_or_default().to_string();
                out.push(RemoteHead { scope, name, head });
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone)]
pub struct RemoteHead {
    pub scope: String,
    pub name: String,
    pub head: String,
}

#[derive(Debug, Clone, Default)]
pub struct ScopeIndex {
    pub components: Vec<IndexItem>,
    pub lanes: Vec<IndexItem>,
}

#[derive(Debug, Clone)]
pub struct IndexItem {
    pub scope: Option<String>,
    pub name: String,
    pub hash: String,
    pub is_symlink: bool,
}

impl IndexItem {
    pub fn id(&self) -> String {
        match &self.scope {
            Some(s) if !s.is_empty() => format!("{s}/{}", self.name),
            _ => self.name.clone(),
        }
    }
}

impl ScopeIndex {
    fn from_value(v: Value) -> Result<Self> {
        let parse = |items: &Value| -> Vec<IndexItem> {
            items
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|i| IndexItem {
                            scope: i["id"]["scope"].as_str().map(String::from),
                            name: i["id"]["name"].as_str().unwrap_or_default().to_string(),
                            hash: i["hash"].as_str().unwrap_or_default().to_string(),
                            is_symlink: i["isSymlink"].as_bool().unwrap_or(false),
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        Ok(match &v {
            // legacy: a bare array of component items
            Value::Array(_) => ScopeIndex { components: parse(&v), lanes: vec![] },
            Value::Object(_) => ScopeIndex { components: parse(&v["components"]), lanes: parse(&v["lanes"]) },
            _ => ScopeIndex::default(),
        })
    }

    pub fn find_component(&self, id: &str) -> Option<&IndexItem> {
        self.components.iter().find(|c| !c.is_symlink && (c.id() == id || c.name == id))
    }
}

pub fn read_json_opt(path: &Path) -> Result<Option<Value>> {
    match fs::read(path) {
        Ok(b) => Ok(Some(serde_json::from_slice(&b).with_context(|| format!("parsing {}", path.display()))?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// An all-or-nothing change to the scope and workspace: immutable objects are written first (harmless
/// if left behind), then every pointer file (`.bitmap`, `index.json`, `scope.json`, refs, mutable objects)
/// is staged next to its target and swapped in by renames recorded in a journal. A crash mid-way is
/// completed by `recover` on the next run.
#[derive(Default)]
pub struct Transaction {
    objects: Vec<RawObject>,
    /// objects that replace an existing one (Component, VersionHistory, Lane)
    replace: Vec<RawObject>,
    files: Vec<(PathBuf, Vec<u8>)>,
    /// objects deleted once the transaction is committed (a reset component's Component)
    remove: Vec<String>,
    /// files the caller staged itself (a temp name next to the target, with its mode), renamed into place
    staged_files: Vec<(PathBuf, PathBuf)>,
    /// files deleted once the transaction is committed (a worktree apply's deletes)
    remove_files: Vec<PathBuf>,
}

const JOURNAL: &str = "journal.json";

/// The check of a commit made through a child worktree's state dir (`repo.path != repo.shared`): the replaced objects
/// as (kind, hash, JSON), and the file targets. Err refuses the commit.
pub type ChildCommitGuard = fn(&Repository, &[(ObjectType, String, Value)], &[PathBuf]) -> Result<()>;

static CHILD_COMMIT_GUARD: std::sync::OnceLock<ChildCommitGuard> = std::sync::OnceLock::new();

/// Register the child-worktree commit guard (`bitx-cap-worktree` does, at start; the first registration stays).
pub fn set_child_commit_guard(guard: ChildCommitGuard) {
    let _ = CHILD_COMMIT_GUARD.set(guard);
}

/// A test hook (`BITX_TEST_CRASH_IN_COMMIT=<n>`): a commit exits (86) after its journal is written and `n` of its
/// swaps are done, as a process killed there - the next bitx on the scope rolls the commit forward.
fn crash_in_commit() -> Option<usize> {
    std::env::var("BITX_TEST_CRASH_IN_COMMIT").ok()?.parse().ok()
}

impl Transaction {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn object(&mut self, o: RawObject) -> &mut Self {
        self.objects.push(o);
        self
    }
    pub fn replace_object(&mut self, o: RawObject) -> &mut Self {
        self.replace.push(o);
        self
    }
    pub fn file(&mut self, path: impl Into<PathBuf>, content: impl Into<Vec<u8>>) -> &mut Self {
        self.files.push((path.into(), content.into()));
        self
    }
    /// The objects this transaction replaces (Component, VersionHistory, Lane, a rewritten Version)
    pub fn replacing(&self) -> impl Iterator<Item = &RawObject> {
        self.replace.iter()
    }
    pub fn remove_object(&mut self, hash: impl Into<String>) -> &mut Self {
        self.remove.push(hash.into());
        self
    }
    /// A file the caller already wrote at `staged` (same directory as `target`, so the rename is atomic) that
    /// replaces `target` at the commit point. Not merged: the caller checked what it replaces.
    pub fn staged_file(&mut self, staged: impl Into<PathBuf>, target: impl Into<PathBuf>) -> &mut Self {
        self.staged_files.push((staged.into(), target.into()));
        self
    }
    /// A file deleted at the commit point (journaled with the renames).
    pub fn remove_file(&mut self, path: impl Into<PathBuf>) -> &mut Self {
        self.remove_files.push(path.into());
        self
    }

    pub fn commit(self, repo: &Repository) -> Result<()> {
        // a scope removed meanwhile (background work in a workspace just deleted) isn't brought back
        if !repo.path.is_dir() {
            bail!("the scope at {} is gone", repo.path.display());
        }
        // a child worktree never moves a head, whatever command got here: the guard the worktree capability
        // registers; none registered, a child's commit is refused (fail closed)
        if repo.path != repo.shared {
            let Some(guard) = CHILD_COMMIT_GUARD.get() else {
                bail!("{} is a child worktree's state, and no worktree guard is registered to check its commit", repo.path.display());
            };
            let replaced: Vec<(ObjectType, String, Value)> = self.replace.iter().map(|o| (o.kind, o.hash.clone(), o.json_value().unwrap_or(Value::Null))).collect();
            let files: Vec<PathBuf> = self.files.iter().map(|(p, _)| p.clone()).collect();
            guard(repo, &replaced, &files)?;
        }
        // 1. immutable objects (compressed in parallel: a snap of big components writes MBs of graphs)
        {
            use rayon::prelude::*;
            self.objects.par_iter().try_for_each(|o| repo.write(o))?;
        }
        // (the same object or file replaced twice in one transaction: the last one wins - staging both under one
        // temp name would leave the second rename without its file)
        let mut staged = std::collections::HashSet::new();
        let mut objects: Vec<(PathBuf, &RawObject, Vec<u8>)> = Vec::new();
        for o in self.replace.iter().rev() {
            let target = repo.object_path(&o.hash);
            if staged.insert(target.clone()) {
                objects.push((target, o, o.compress()?));
            }
        }
        let mut files: Vec<(PathBuf, &[u8])> = Vec::new();
        for (path, bytes) in self.files.iter().rev() {
            if staged.insert(path.clone()) {
                files.push((path.clone(), bytes));
            }
        }
        // 2. under the scope's write lock, each pointer this process read earlier merged with what another process
        // wrote there since (crate::scope_write), then staged next to its target
        crate::scope_write::test_barrier();
        let _writing = crate::scope_write::lock(&repo.path)?;
        use crate::scope_write::Reconciled;
        let mut pointers: Vec<(PathBuf, std::borrow::Cow<[u8]>)> = Vec::new();
        // (what this process wrote, the base of its next commit)
        let mut written: Vec<usize> = Vec::new();
        // (pointers another process deleted meanwhile that stay deleted: nothing staged, no base left)
        let mut gone: Vec<PathBuf> = Vec::new();
        for (target, o, mine) in objects {
            match crate::scope_write::reconcile(&target, &mine, false, |base, _, theirs| merge_object(repo, o, base, theirs, &mine))? {
                Reconciled::Deleted => gone.push(target),
                r => {
                    written.push(pointers.len());
                    let bytes = match r {
                        Reconciled::Write(b) => b,
                        _ => mine,
                    };
                    pointers.push((target, std::borrow::Cow::Owned(bytes)));
                }
            }
        }
        let ancestor = |a: &str, b: &str| is_ancestor(repo, a, b);
        for (path, mine) in files {
            let merged = match crate::scope_write::file_kind(&repo.path, &path) {
                Some(kind) => {
                    let what = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    // (`.bitmap`'s base is recorded when it's read; the scope's files' when the scope is opened)
                    let snapshotted = kind != crate::scope_write::FileKind::Bitmap;
                    let r = crate::scope_write::reconcile(&path, mine, snapshotted, |b, m, t| crate::scope_write::merge_file(kind, &what, b, m, t, &ancestor))?;
                    if r != Reconciled::Deleted {
                        written.push(pointers.len());
                    }
                    r
                }
                None => Reconciled::Mine,
            };
            match merged {
                Reconciled::Deleted => gone.push(path),
                Reconciled::Write(b) => pointers.push((path, std::borrow::Cow::Owned(b))),
                Reconciled::Mine => pointers.push((path, std::borrow::Cow::Borrowed(mine))),
            }
        }
        let tag = format!("{}.{}", std::process::id(), uuid::Uuid::new_v4().simple());
        let mut renames: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut stage = |target: PathBuf, bytes: &[u8]| -> Result<()> {
            if let Some(dir) = target.parent() {
                fs::create_dir_all(dir)?;
            }
            let tmp = target.with_file_name(format!(
                ".{}.txn-{tag}",
                target.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
            ));
            fs::write(&tmp, bytes)?;
            renames.push((tmp, target));
            Ok(())
        };
        for (target, bytes) in &pointers {
            stage(target.clone(), bytes)?;
        }
        renames.extend(self.staged_files.iter().cloned());
        // 3. the commit point: the journal lists the swaps; then apply and drop it (in the shared scope: its entries
        // are absolute paths, and the next bitx on that scope finishes them)
        let journal = repo.shared.join(JOURNAL);
        let removes: Vec<PathBuf> = self.remove.iter().map(|h| repo.object_path(h)).chain(self.remove_files.iter().cloned()).collect();
        let entries: Vec<Value> = renames
            .iter()
            .map(|(a, b)| serde_json::json!({ "from": a.to_string_lossy(), "to": b.to_string_lossy() }))
            .chain(removes.iter().map(|p| serde_json::json!({ "remove": p.to_string_lossy() })))
            .collect();
        // held until the journal is gone: another process opening the scope meanwhile doesn't "recover" it
        let _committing = repo.journal_lock(true);
        // (written whole, then renamed into place: a journal is complete or absent - one that can't be parsed is
        // corrupt, not a commit interrupted before its commit point)
        let partial = journal.with_extension(format!("tmp-{}", std::process::id()));
        fs::write(&partial, serde_json::to_vec(&entries)?)?;
        fs::rename(&partial, &journal)?;
        let crash_after = crash_in_commit();
        for (i, (from, to)) in renames.iter().enumerate() {
            if crash_after == Some(i) {
                // (the test hook: killed mid-commit, journal written, some swaps done)
                std::process::exit(86);
            }
            fs::rename(from, to)?;
        }
        for p in &removes {
            let _ = fs::remove_file(p);
            crate::scope_write::set(p, None);
        }
        fs::remove_file(&journal)?;
        for i in written {
            crate::scope_write::set(&pointers[i].0, Some(&pointers[i].1));
        }
        for p in &gone {
            crate::scope_write::set(p, None);
        }
        Ok(())
    }
}

/// A replaced object (`o`, compressed `mine`) merged with what another process wrote at its path since this process
/// read it (`base`): see crate::scope_write. Heads that both moved: the descendant (walking the Versions' parents).
fn merge_object(repo: &Repository, o: &RawObject, base: &[u8], theirs: &[u8], mine: &[u8]) -> Result<Vec<u8>> {
    let parse = |c: &[u8]| RawObject::decompress(c).ok().and_then(|r| r.json_value().ok());
    let (Some(b), Some(t), Ok(m)) = (parse(base), parse(theirs), o.json_value()) else { return Ok(mine.to_vec()) };
    let what = match o.kind {
        ObjectType::Component | ObjectType::Lane => {
            let (scope, name) = (m["scope"].as_str().unwrap_or_default(), m["name"].as_str().unwrap_or_default());
            format!("{} {}", if o.kind == ObjectType::Lane { "lane" } else { "component" }, if scope.is_empty() { name.to_string() } else { format!("{scope}/{name}") })
        }
        k => format!("{} {}", k.as_str(), o.hash),
    };
    let ancestor = |a: &str, b: &str| is_ancestor(repo, a, b);
    let merged = crate::scope_write::merge(Some(&b), &m, &t, &crate::scope_write::Ctx::new(&what, &ancestor))?;
    let merged = if o.kind == ObjectType::Component { crate::snap::component_order(merged) } else { merged };
    RawObject::json_unchecked(o.kind, o.hash.clone(), &merged)?.compress()
}

/// Whether Version `a` is in `b`'s history, as far as this scope has it (walking the Versions' parents).
fn is_ancestor(repo: &Repository, a: &str, b: &str) -> bool {
    let mut seen = std::collections::HashSet::new();
    let mut queue = vec![b.to_string()];
    while let Some(h) = queue.pop() {
        if h == a {
            return true;
        }
        if !seen.insert(h.clone()) || seen.len() > 100_000 {
            continue;
        }
        if let Ok(Some((ObjectType::Version, v))) = repo.load_json(&h) {
            queue.extend(v["parents"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(String::from)));
        }
    }
    false
}

impl Repository {
    /// Write a mutable object (Component, Lane, LaneHistory, VersionHistory) outside a transaction - the caller holds
    /// the scope's write lock and built `compressed` from what it read under it - and make it this process' base for
    /// that object (crate::scope_write): a later commit of this process merges against what it wrote, not against
    /// an older read, which would read its own write as another process' and undo a change made since.
    pub fn write_pointer_object(&self, hash: &str, compressed: &[u8]) -> Result<()> {
        self.write_compressed(hash, compressed)?;
        crate::scope_write::set(&self.object_path(hash), Some(compressed));
        Ok(())
    }

    /// A scope pointer file (index.json, refs/remotes, scope.json) written outside a transaction, under the scope's
    /// write lock, from what was read under it: renamed into place, and this process' base for it (as
    /// [`Repository::write_pointer_object`]).
    pub fn write_pointer_file(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        crate::platform::write_replacing(path, bytes)?;
        crate::scope_write::set(path, Some(bytes));
        Ok(())
    }
}

impl Repository {
    /// Finish a transaction interrupted after its commit point.
    pub fn recover(&self) -> Result<bool> {
        let journal = self.shared.join(JOURNAL);
        if !journal.exists() {
            return Ok(false);
        }
        // a live commit (another process) holds the lock: its journal isn't an interrupted one
        let Some(_lock) = self.journal_lock(false) else { return Ok(false) };
        // (written whole before its commit point - see `commit` - so one that can't be read or parsed isn't a commit
        // that never started: deleting it would leave the interrupted commit half done, never rolled forward)
        let bytes = fs::read(&journal).map_err(|e| anyhow::anyhow!("{} (an interrupted commit's journal) couldn't be read: {e}", journal.display()))?;
        let entries: Vec<Value> = serde_json::from_slice(&bytes).map_err(|e| {
            anyhow::anyhow!("{} (an interrupted commit's journal) is corrupt ({e}): the commit can't be finished. restore the scope from a backup or a fresh clone, or remove the file to keep the scope as it is", journal.display())
        })?;
        for e in entries {
            if let Some(p) = e["remove"].as_str() {
                let _ = fs::remove_file(p);
                continue;
            }
            let (Some(from), Some(to)) = (e["from"].as_str(), e["to"].as_str()) else { continue };
            if Path::new(from).exists() {
                fs::rename(from, to)?;
            }
        }
        fs::remove_file(&journal)?;
        Ok(true)
    }

    /// An exclusive lock for a commit's journal phase, released with the process: on the scope directory itself
    /// (Unix `flock`); on Windows, which can't open a directory as a file, on `<scope>/.bitx-journal.lock`
    /// (`LockFileEx`). `wait: false`: None when another process holds it. None as well when it can't be opened.
    fn journal_lock(&self, wait: bool) -> Option<fs::File> {
        // (the shared scope's: the journal is there)
        #[cfg(unix)]
        let f = fs::File::open(&self.shared).ok()?;
        #[cfg(not(unix))]
        let f = fs::OpenOptions::new().create(true).truncate(false).write(true).open(self.shared.join(".bitx-journal.lock")).ok()?;
        if wait {
            // (a wait logged; on Unix the lock is the directory, which names no holder)
            #[cfg(unix)]
            let path = self.shared.clone();
            #[cfg(not(unix))]
            let path = self.shared.join(".bitx-journal.lock");
            crate::diag::lock::flock(&f, &path, "the scope's journal lock", None, || {}).ok()?;
        } else {
            f.try_lock().ok()?;
        }
        Some(f)
    }
}
