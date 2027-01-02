//! Children: `add --from-current`, `list`, `remove`, `prune`.

use crate::base::{self, Base, LaneRef, ParentRef, WorktreeInfo};
use crate::files::{self, Files, Rules, StatCache};
use anyhow::{Context, Result};
use bit_core::repo::Repository;
use bit_core::workspace::Workspace;
use bit_core::worktree::{Marker, STATE_DIRS};
use harmony::Error;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// An error with its stable reason (`details.reason`), as Hope switches on it.
pub fn err(code: harmony::Code, reason: &str, message: impl Into<String>) -> Error {
    Error::new(code, message).details(json!({ "reason": reason }))
}

/// The error's reason, if it has one.
pub fn reason_of(e: &anyhow::Error) -> Option<String> {
    e.chain().find_map(|c| c.downcast_ref::<Error>()).and_then(|h| h.details.as_ref()?.get("reason")?.as_str().map(String::from))
}

/// A worktree name: `[a-z0-9][a-z0-9-_]*`.
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// The workspace at `cwd`, and the parent's root and shared scope (its own when it isn't a child).
pub struct Here {
    pub ws: Workspace,
    pub parent_root: PathBuf,
    pub shared: PathBuf,
    pub is_child: bool,
}

pub fn context(cwd: &Path) -> Result<Here> {
    let ws = Workspace::find(cwd).map_err(|e| err(harmony::Code::NotFound, "not-a-workspace", format!("{e:#}")))?;
    let shared = ws.shared_scope();
    let (parent_root, is_child) = match Marker::read(&ws.root)? {
        Some(m) if !ws.root.join(".bit").is_dir() => (m.parent, true),
        _ => (ws.root.clone(), false),
    };
    Ok(Here { ws, parent_root, shared, is_child })
}

/// `<shared>/worktrees/<name>`
pub fn state_dir(shared: &Path, name: &str) -> PathBuf {
    shared.join(STATE_DIRS).join(name)
}

#[derive(Deserialize, JsonSchema, Default, Clone)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct AddInput {
    /// the worktree's name: `[a-z0-9][a-z0-9-_]*`, unique among this workspace's children
    pub name: String,
    /// make a child of the current workspace (subagent mode; the only mode so far)
    pub from_current: bool,
    /// where (default `../<workspace>-<name>`); absolute, or relative to the workspace's directory
    pub path: Option<PathBuf>,
}

#[derive(Serialize, JsonSchema, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeRef {
    pub name: String,
    pub path: PathBuf,
    pub base: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

#[derive(Serialize, JsonSchema, Debug, Clone)]
pub struct ParentInfo {
    pub path: PathBuf,
    /// `scope/name`; null: main
    pub lane: Option<String>,
}

#[derive(Serialize, JsonSchema, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct AddTimings {
    pub copy_ms: u64,
    pub link_ms: u64,
    pub snapshot_ms: u64,
    pub total_ms: u64,
}

#[derive(Serialize, JsonSchema, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AddReport {
    pub ok: bool,
    pub worktree: WorktreeRef,
    pub parent: ParentInfo,
    /// tracked files
    pub files: usize,
    /// files whose content wasn't in the store yet (the parent's unsnapped edits, roughly)
    pub unsnapped_edits: usize,
    pub timings: AddTimings,
}

fn ms(d: Duration) -> u64 {
    d.as_millis() as u64
}

/// `worktree add <name> --from-current`: a child of the workspace at `cwd` (see the crate docs). The caller holds
/// the parent's workspace write lock.
pub fn add(cwd: &Path, input: &AddInput) -> Result<AddReport> {
    let started = Instant::now();
    use harmony::Code::*;
    if !input.from_current {
        return Err(err(InvalidInput, "lane-worktrees-unsupported", "only child worktrees are available so far: pass --from-current").into());
    }
    if !valid_name(&input.name) {
        return Err(err(InvalidInput, "invalid-name", format!("\"{}\" isn't a worktree name: lowercase letters, digits, - and _, starting with a letter or digit", input.name)).into());
    }
    let cx = context(cwd)?;
    if cx.is_child {
        return Err(err(PreconditionFailed, "nested-child", format!("this is a child worktree: run worktree add in its parent {}", cx.parent_root.display())).into());
    }
    let ws = &cx.ws;
    if ws.is_manifest_mode() {
        return Err(err(PreconditionFailed, "manifest-mode-unsupported", "child worktrees need a .bitmap workspace (manifest mode's bit.lock isn't merged yet)").into());
    }
    let repo = Repository::open(&ws.scope_path)?;
    let state = state_dir(&cx.shared, &input.name);
    if state.exists() {
        return Err(err(Conflict, "worktree-exists", format!("a worktree named {} exists already (bitx worktree list)", input.name)).into());
    }
    let root = &ws.root;
    let path = match &input.path {
        Some(p) if p.is_absolute() => p.clone(),
        Some(p) => root.join(p),
        None => {
            let ws_name = root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "workspace".into());
            root.parent().unwrap_or(root).join(format!("{ws_name}-{}", input.name))
        }
    };
    let path = normalize(&path);
    if path.starts_with(root) {
        return Err(err(InvalidInput, "path-inside-parent", format!("{} is inside the workspace: a child goes next to it (the default), or anywhere outside it", path.display())).into());
    }
    if fs::read_dir(&path).is_ok_and(|mut d| d.next().is_some()) || path.is_file() {
        return Err(err(Conflict, "path-exists", format!("{} exists and isn't empty", path.display())).into());
    }
    // 1. the parent's working state, copied: sources and node_modules cloned copy-on-write (never hard-linked)
    let t = Instant::now();
    fs::create_dir_all(&path).with_context(|| format!("creating {}", path.display()))?;
    let path = fs::canonicalize(&path)?;
    let copied = (|| -> Result<(Duration, Duration)> {
        let (files_to_copy, links, nms) = plan_copy(root)?;
        use rayon::prelude::*;
        files_to_copy.par_iter().try_for_each(|rel| files::clone_file(&root.join(rel), &path.join(rel)))?;
        for (rel, target) in &links {
            files::make_link(target, &path.join(rel))?;
        }
        let copy_took = t.elapsed();
        let tl = Instant::now();
        nms.par_iter().try_for_each(|rel| -> Result<()> {
            files::link_tree(&root.join(rel), &path.join(rel))?;
            files::rebase_links(&path.join(rel), root, &path)?;
            Ok(())
        })?;
        Ok((copy_took, tl.elapsed()))
    })();
    let (copy_took, link_took) = match copied {
        Ok(d) => d,
        Err(e) => {
            let _ = fs::remove_dir_all(&path);
            return Err(e);
        }
    };
    // 2. the base: the child's tracked files as copied (what the parent had at the copy), their contents in the store
    let ts = Instant::now();
    let made = (|| -> Result<(Base, usize)> {
        bit_core::worktree::init_state_dir(&state, &cx.shared)?;
        let (bitmap, ws_config) = base::parsed_config(&path);
        let rules = Rules::from_bitmaps([&bitmap]);
        let mut cache = StatCache::load(&state.join(base::STAT_CACHE));
        let files = files::tracked(&path, &rules, &mut cache)?;
        cache.save()?;
        let new = base::store_contents(&repo, &path, &files)?;
        let b = Base {
            schema: 1,
            id: String::new(),
            created_at: base::now(),
            parent: ParentRef { root: root.clone(), state_dir: ws.scope_path.clone() },
            lane: LaneRef::of(&bitmap),
            heads: base::heads_of(&bitmap),
            bitmap,
            workspace_config: ws_config,
            files,
            excluded: files::excluded_rules(),
            applied: Vec::new(),
        }
        .with_id()?;
        b.save(&state.join(base::BASE_FILE))?;
        let info = WorktreeInfo { name: input.name.clone(), path: path.clone(), parent: root.clone(), created_at: b.created_at.clone(), mode: "child".into() };
        fs::write(state.join(base::WORKTREE_FILE), serde_json::to_vec_pretty(&info)?)?;
        Marker { mode: "child".into(), name: input.name.clone(), state_dir: state.clone(), parent: root.clone() }.write(&path)?;
        Ok((b, new))
    })();
    let (b, new) = match made {
        Ok(m) => m,
        Err(e) => {
            let _ = fs::remove_dir_all(&path);
            let _ = fs::remove_dir_all(&state);
            return Err(e);
        }
    };
    Ok(AddReport {
        ok: true,
        worktree: WorktreeRef { name: input.name.clone(), path, base: b.id.clone(), mode: Some("child".into()) },
        parent: ParentInfo { path: root.clone(), lane: LaneRef::display(&b.lane) },
        files: b.files.len(),
        unsnapped_edits: new,
        timings: AddTimings {
            copy_ms: ms(copy_took),
            link_ms: ms(link_took),
            snapshot_ms: ms(ts.elapsed()),
            total_ms: ms(started.elapsed()),
        },
    })
}

/// A path with `.` and `..` resolved lexically (it may not exist yet).
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    // (the nearest existing ancestor canonicalized: /tmp and /private/tmp agree with the workspace's root)
    let mut existing = out.clone();
    let mut rest = Vec::new();
    while !existing.exists() {
        match (existing.file_name().map(|n| n.to_os_string()), existing.parent()) {
            (Some(n), Some(p)) => {
                rest.push(n);
                existing = p.to_path_buf();
            }
            _ => return out,
        }
    }
    let mut c = fs::canonicalize(&existing).unwrap_or(existing);
    for n in rest.into_iter().rev() {
        c.push(n);
    }
    c
}

/// What `add` copies from the parent: its files (relative paths), its links (path, target) and its `node_modules`
/// dirs. Everything but the scope, git, the caches and coverage: tracked files, and the build output and ignored
/// files a builder's tools expect to find (dist, `.env`).
fn plan_copy(root: &Path) -> Result<(Vec<String>, Vec<(String, String)>, Vec<String>)> {
    let (mut out_files, mut links, mut nms) = (Vec::new(), Vec::new(), Vec::new());
    let mut dirs = vec![String::new()];
    while let Some(rel) = dirs.pop() {
        let dir = if rel.is_empty() { root.to_path_buf() } else { root.join(&rel) };
        for e in fs::read_dir(&dir).with_context(|| format!("listing {}", dir.display()))? {
            let e = e?;
            let name = e.file_name().to_string_lossy().to_string();
            let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            let ft = e.file_type()?;
            if rel.is_empty() && (name == ".bit" || name == ".git" || name == bit_core::worktree::MARKER) {
                continue;
            }
            if ft.is_dir() && (name == ".cache" || name == "coverage" || name == ".git") {
                continue;
            }
            if ft.is_symlink() {
                links.push((r, fs::read_link(e.path())?.to_string_lossy().to_string()));
            } else if ft.is_dir() && name == "node_modules" {
                nms.push(r);
            } else if ft.is_dir() {
                dirs.push(r);
            } else {
                out_files.push(r);
            }
        }
    }
    Ok((out_files, links, nms))
}

#[derive(Serialize, JsonSchema, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ListEntry {
    pub name: String,
    pub path: PathBuf,
    /// "child"
    pub mode: String,
    pub parent: PathBuf,
    pub lane: Option<String>,
    pub base: String,
    /// clean | changed | applied | missing
    pub state: String,
    pub applied_at: Option<String>,
    /// this is the workspace the command ran in
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub current: bool,
}

/// A child, as its state dir has it.
pub struct Child {
    pub name: String,
    pub state: PathBuf,
    pub info: WorktreeInfo,
    pub base: Base,
}

impl Child {
    pub fn load(state: &Path) -> Result<Child> {
        let info: WorktreeInfo = serde_json::from_slice(&fs::read(state.join(base::WORKTREE_FILE))?)?;
        let base = Base::load(&state.join(base::BASE_FILE))?;
        Ok(Child { name: info.name.clone(), state: state.to_path_buf(), info, base })
    }

    /// Whether its folder is there (with its marker naming this state dir).
    pub fn present(&self) -> bool {
        Marker::read(&self.info.path).ok().flatten().is_some_and(|m| same(&m.state_dir, &self.state))
    }

    /// The base the next apply merges against: the child as it was at the last apply, else the base snapshot.
    pub fn merge_base(&self) -> Result<Base> {
        let p = self.state.join(base::APPLIED_FILE);
        if p.is_file() {
            return Base::load(&p);
        }
        Ok(self.base.clone())
    }

    /// The child's tracked files now (its stat cache in its state dir).
    pub fn files_now(&self) -> Result<Files> {
        let (bitmap, _) = base::parsed_config(&self.info.path);
        let rules = Rules::from_bitmaps([&bitmap, &self.base.bitmap]);
        let mut cache = StatCache::load(&self.state.join(base::STAT_CACHE));
        let f = files::tracked(&self.info.path, &rules, &mut cache)?;
        cache.save()?;
        Ok(f)
    }

    /// clean | changed | applied | missing
    pub fn state_now(&self) -> Result<String> {
        if !self.present() {
            return Ok("missing".into());
        }
        let h = files::files_hash(&self.files_now()?);
        if self.base.applied.last().is_some_and(|a| a.child_state == h) {
            return Ok("applied".into());
        }
        if h == files::files_hash(&self.base.files) {
            return Ok("clean".into());
        }
        Ok("changed".into())
    }
}

fn same(a: &Path, b: &Path) -> bool {
    a == b || fs::canonicalize(a).ok().zip(fs::canonicalize(b).ok()).is_some_and(|(x, y)| x == y)
}

/// The children of the shared scope.
pub fn children(shared: &Path) -> Result<Vec<Child>> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(shared.join(STATE_DIRS)) else { return Ok(out) };
    for e in rd.flatten() {
        if e.path().join(base::WORKTREE_FILE).is_file() {
            if let Ok(c) = Child::load(&e.path()) {
                out.push(c);
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// `worktree list`: the children of this workspace (in a child: its parent's, itself among them).
pub fn list(cwd: &Path) -> Result<Vec<ListEntry>> {
    let cx = context(cwd)?;
    let mut out = Vec::new();
    for c in children(&cx.shared)? {
        let state = c.state_now()?;
        out.push(ListEntry {
            name: c.name.clone(),
            path: c.info.path.clone(),
            mode: c.info.mode.clone(),
            parent: c.info.parent.clone(),
            lane: LaneRef::display(&c.base.lane),
            base: c.base.id.clone(),
            state,
            applied_at: c.base.applied.last().map(|a| a.at.clone()),
            current: cx.is_child && same(&c.info.path, &cx.ws.root),
        });
    }
    Ok(out)
}

/// The child `target` names (its name, or its folder's path) among the shared scope's.
pub fn find(cx: &Here, target: &str) -> Result<Child> {
    let all = children(&cx.shared)?;
    let as_path = normalize(&if Path::new(target).is_absolute() { PathBuf::from(target) } else { cx.ws.caller_dir().unwrap_or_else(|| cx.ws.root.clone()).join(target) });
    all.into_iter()
        .find(|c| c.name == target || same(&c.info.path, &as_path))
        .ok_or_else(|| err(harmony::Code::NotFound, "worktree-not-found", format!("no worktree {target} here (bitx worktree list)")).into())
}

/// The child's workspace write lock (`<state>/bitx-write.lock`), so no bitx command is writing in it: waited for up
/// to `wait`, then `child-busy`.
pub fn lock_child(c: &Child, wait: Duration) -> Result<fs::File> {
    let path = c.state.join("bitx-write.lock");
    let f = fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path)?;
    let got = bit_core::diag::lock::flock(&f, &path, "the child worktree's write lock", Some(wait), || {})?;
    if !got {
        return Err(err(harmony::Code::PreconditionFailed, "child-busy", format!("a bitx command is writing in {} (held over {} s): try again when it's done", c.info.path.display(), wait.as_secs())).into());
    }
    Ok(f)
}

#[derive(Deserialize, JsonSchema, Default, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct RemoveInput {
    /// the worktree's name or path
    pub target: String,
    /// remove it even with changes that weren't applied
    pub force: bool,
}

#[derive(Serialize, JsonSchema, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RemoveReport {
    pub ok: bool,
    pub removed: Vec<RemovedEntry>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<KeptEntry>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
}

#[derive(Serialize, JsonSchema, Debug, Clone)]
pub struct RemovedEntry {
    pub name: String,
    pub path: PathBuf,
    pub state: String,
}

#[derive(Serialize, JsonSchema, Debug, Clone)]
pub struct KeptEntry {
    pub name: String,
    pub path: PathBuf,
    pub state: String,
    pub why: String,
}

/// Delete a child's folder and its state.
fn delete(c: &Child) -> Result<()> {
    if c.present() {
        fs::remove_dir_all(&c.info.path).with_context(|| format!("removing {}", c.info.path.display()))?;
    }
    fs::remove_dir_all(&c.state).with_context(|| format!("removing {}", c.state.display()))?;
    Ok(())
}

/// `worktree remove`: refused with unapplied changes unless `force` (`unapplied-changes`).
pub fn remove(cwd: &Path, input: &RemoveInput) -> Result<RemoveReport> {
    let cx = context(cwd)?;
    let c = find(&cx, &input.target)?;
    let state = c.state_now()?;
    if !input.force && state == "changed" {
        return Err(err(harmony::Code::PreconditionFailed, "unapplied-changes", format!("{} has changes that weren't applied: apply them (bitx worktree apply {}) or pass --force", c.name, c.name))
            .hint("bitx worktree diff shows them")
            .into());
    }
    let _child = if c.present() { Some(lock_child(&c, Duration::from_secs(30))?) } else { None };
    delete(&c)?;
    Ok(RemoveReport { ok: true, removed: vec![RemovedEntry { name: c.name.clone(), path: c.info.path.clone(), state }], kept: Vec::new(), dry_run: false })
}

#[derive(Deserialize, JsonSchema, Default, Clone)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct PruneInput {
    /// say what would be removed, remove nothing
    pub dry_run: bool,
}

/// `worktree prune`: removes children that are applied and unchanged since, or whose folder is gone; keeps the rest
/// and says why.
pub fn prune(cwd: &Path, input: &PruneInput) -> Result<RemoveReport> {
    let cx = context(cwd)?;
    let (mut removed, mut kept) = (Vec::new(), Vec::new());
    for c in children(&cx.shared)? {
        let state = c.state_now()?;
        let why = match state.as_str() {
            "applied" | "missing" => None,
            "clean" => Some("nothing applied yet (a builder may still be working in it): bitx worktree remove it when it's done"),
            _ => Some("it has changes that weren't applied"),
        };
        match why {
            Some(w) => kept.push(KeptEntry { name: c.name.clone(), path: c.info.path.clone(), state, why: w.into() }),
            None => {
                if !input.dry_run {
                    let _child = if c.present() { Some(lock_child(&c, Duration::from_secs(30))?) } else { None };
                    delete(&c)?;
                }
                removed.push(RemovedEntry { name: c.name.clone(), path: c.info.path.clone(), state });
            }
        }
    }
    Ok(RemoveReport { ok: true, removed, kept, dry_run: input.dry_run })
}

/// `value` as JSON (for the CLI).
pub fn to_json<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for ok in ["b1", "builder-1", "a_b", "0x"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", "-a", "_a", "A", "a/b", "a b", "a.b"] {
            assert!(!valid_name(bad), "{bad}");
        }
    }
}
