//! Worktrees' scope layout: the one part of child worktrees (`bitx worktree`, `bitx-cap-worktree`) the lower layers
//! need to resolve a workspace's scope. A child's local scope is split in two - its own state dir, and the objects and
//! shared pointers of its parent's scope. Everything else (the refusals, the commit guard, the base snapshot, diff,
//! apply, the merge) lives in the capability crate; this module calls nothing else in bit-core.
//!
//! - A **child** is a plain folder holding a [`MARKER`] file (`.bitx-worktree`, JSON) that names its state dir,
//!   `<shared>/worktrees/<name>/`. `workspace::scope_path_for` resolves the folder's scope to that state dir (an
//!   existing `.bit` still wins).
//! - The state dir holds a [`COMMONDIR`] file (git's convention) naming the shared scope. [`shared_scope`] follows it:
//!   objects, `index.json`, `refs/`, `scope.json`, the journal and the scope write lock resolve there
//!   (`repo::Repository::shared`); everything else (staged files, caches, the workspace lock) stays in the state dir.
//! - A child never moves a head: `repo::Transaction::commit` calls the guard the capability registers
//!   (`repo::set_child_commit_guard`) for a commit through a state dir, and refuses it when none is registered.
//!
//! A marker is honored with or without `BITX_WORKTREES`: only a flagged `bitx worktree add` writes one, and a child
//! resolved as a plain workspace would get a fresh, empty `.bit` of its own.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// A child folder's pointer to its state dir.
pub const MARKER: &str = ".bitx-worktree";
/// A state dir's pointer to the shared scope (as git's `worktrees/<name>/commondir`).
pub const COMMONDIR: &str = "commondir";
/// The directory of the children's state dirs, in the shared scope.
pub const STATE_DIRS: &str = "worktrees";
/// The lane additions an import in a child would have made to its parent's Lane object: `<state dir>/lane-adds.json`,
/// `[{"id": "scope/name", "head": "<hash>"}]`, the latest head per component.
pub const LANE_ADDS: &str = "lane-adds.json";

/// A child folder's [`MARKER`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Marker {
    /// always "child" in v1
    pub mode: String,
    /// the worktree's name, unique among its parent's children
    pub name: String,
    /// its state dir (absolute)
    pub state_dir: PathBuf,
    /// the parent workspace's root (absolute)
    pub parent: PathBuf,
}

impl Marker {
    /// The marker in `root`, if any. Err: a marker that can't be read or parsed (never silently a plain workspace).
    pub fn read(root: &Path) -> Result<Option<Marker>> {
        let path = root.join(MARKER);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let m: Marker = serde_json::from_str(&text).with_context(|| format!("{} is not a worktree marker", path.display()))?;
        Ok(Some(m))
    }

    pub fn write(&self, root: &Path) -> Result<()> {
        let path = root.join(MARKER);
        std::fs::write(&path, format!("{}\n", serde_json::to_string_pretty(self)?)).with_context(|| format!("writing {}", path.display()))
    }
}

/// The state dir a workspace root's [`MARKER`] names (None: no marker, or one that can't be read).
pub fn marked_state_dir(root: &Path) -> Option<PathBuf> {
    Marker::read(root).ok().flatten().map(|m| m.state_dir)
}

/// Whether `root` is a child worktree's folder.
pub fn is_child(root: &Path) -> bool {
    root.join(MARKER).is_file()
}

/// The scope a local scope dir shares its objects and pointers with: what its [`COMMONDIR`] names (absolute, or
/// relative to the dir), else the dir itself. Cached per dir.
pub fn shared_scope(scope: &Path) -> PathBuf {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(s) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(scope) {
        return s.clone();
    }
    let shared = match std::fs::read_to_string(scope.join(COMMONDIR)) {
        Ok(t) if !t.trim().is_empty() => {
            let p = PathBuf::from(t.trim());
            if p.is_absolute() {
                p
            } else {
                scope.join(p)
            }
        }
        _ => scope.to_path_buf(),
    };
    cache.lock().unwrap_or_else(|e| e.into_inner()).insert(scope.to_path_buf(), shared.clone());
    shared
}

/// Whether a scope dir is a child's state dir (it shares another scope).
pub fn is_state_dir(scope: &Path) -> bool {
    scope.join(COMMONDIR).is_file()
}

/// Make `state_dir` a child's state dir sharing `shared`.
pub fn init_state_dir(state_dir: &Path, shared: &Path) -> Result<()> {
    std::fs::create_dir_all(state_dir).with_context(|| format!("creating {}", state_dir.display()))?;
    std::fs::write(state_dir.join(COMMONDIR), format!("{}\n", shared.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp dir, removed when dropped.
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("bitx-worktree-{}-{}", std::process::id(), uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(&p).unwrap();
            Self(std::fs::canonicalize(&p).unwrap())
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_state_dir_resolves_to_the_scope_its_commondir_names() {
        let dir = Scratch::new();
        let shared = dir.path().join("shared");
        std::fs::create_dir_all(shared.join("objects")).unwrap();
        let state = shared.join(STATE_DIRS).join("b1");
        init_state_dir(&state, &shared).unwrap();
        assert_eq!(shared_scope(&state), shared);
        assert!(is_state_dir(&state));
        assert_eq!(shared_scope(&shared), shared);
        assert!(!is_state_dir(&shared));
        // relative: against the state dir
        let rel = dir.path().join("rel");
        std::fs::create_dir_all(&rel).unwrap();
        std::fs::write(rel.join(COMMONDIR), "../shared\n").unwrap();
        assert_eq!(shared_scope(&rel), rel.join("../shared"));
    }

    /// A parent workspace (plain folder, `.bit` scope) and a child folder whose marker names a state dir sharing it.
    fn parent_and_child(s: &Scratch) -> (PathBuf, PathBuf, PathBuf) {
        let parent = s.path().join("parent");
        let shared = parent.join(".bit");
        std::fs::create_dir_all(shared.join("objects")).unwrap();
        std::fs::write(shared.join("scope.json"), "{\"name\":\"local\"}").unwrap();
        std::fs::write(shared.join("index.json"), "{\"components\":[],\"lanes\":[]}\n").unwrap();
        std::fs::write(parent.join("workspace.jsonc"), "{}").unwrap();
        std::fs::write(parent.join(crate::workspace::BITMAP), "/* */\n{}\n").unwrap();
        let child = s.path().join("child");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(child.join("workspace.jsonc"), "{}").unwrap();
        std::fs::write(child.join(crate::workspace::BITMAP), "/* */\n{}\n").unwrap();
        let state = shared.join(STATE_DIRS).join("b1");
        init_state_dir(&state, &shared).unwrap();
        Marker { mode: "child".into(), name: "b1".into(), state_dir: state.clone(), parent: parent.clone() }.write(&child).unwrap();
        (parent, child, state)
    }

    #[test]
    fn a_child_resolves_its_scope_to_its_state_dir_and_shares_the_parents_objects_and_pointers() {
        let s = Scratch::new();
        let (parent, child, state) = parent_and_child(&s);
        let ws = crate::workspace::Workspace::find(&child).unwrap();
        assert_eq!(ws.scope_path, state);
        assert_eq!(ws.shared_scope(), parent.join(".bit"));
        assert!(ws.has_scope());
        // no scope of its own was made
        assert!(!child.join(".bit").exists());
        let repo = crate::repo::Repository::open(&ws.scope_path).unwrap();
        assert_eq!(repo.objects_dir(), parent.join(".bit/objects"));
        assert_eq!(repo.index_path(), parent.join(".bit/index.json"));
        assert_eq!(repo.remote_ref_path("org.s", "main"), parent.join(".bit/refs/remotes/org.s/main"));
        // an object written in the child is in the parent's store
        let o = crate::object::RawObject::new(crate::object::ObjectType::Source, crate::hash::sha1_hex(b"x"), b"x".to_vec());
        repo.write(&o).unwrap();
        assert!(parent.join(".bit/objects").join(&o.hash[..2]).join(&o.hash[2..]).is_file());
        // the scope write lock is the parent's
        drop(crate::scope_write::lock(&ws.scope_path).unwrap());
        assert!(parent.join(".bit").join(crate::scope_write::LOCK_FILE).is_file());
        assert!(!state.join(crate::scope_write::LOCK_FILE).exists());
        // the parent resolves as before
        assert_eq!(crate::workspace::Workspace::find(&parent).unwrap().scope_path, parent.join(".bit"));
    }

    #[test]
    fn a_child_whose_state_is_gone_isnt_rebuilt_as_a_scope_of_its_own() {
        let s = Scratch::new();
        let (_, child, state) = parent_and_child(&s);
        std::fs::remove_dir_all(&state).unwrap();
        let e = crate::workspace::Workspace::find(&child).err().expect("a child without its state fails");
        assert!(format!("{e:#}").contains("is a child worktree of"), "{e:#}");
        assert!(!state.exists() && !child.join(".bit").exists());
    }

    #[test]
    fn a_childs_commit_without_a_registered_guard_is_refused() {
        // (no capability registered one in bit-core's own tests: fail closed)
        let s = Scratch::new();
        let (_, child, _) = parent_and_child(&s);
        let ws = crate::workspace::Workspace::find(&child).unwrap();
        let repo = crate::repo::Repository::open(&ws.scope_path).unwrap();
        let mut t = crate::repo::Transaction::new();
        t.file(ws.scope_path.join("x.json"), "{}\n");
        let e = t.commit(&repo).err().expect("refused without a guard");
        assert!(format!("{e:#}").contains("child worktree"), "{e:#}");
    }

    #[test]
    fn a_marker_round_trips_and_a_broken_one_is_an_error() {
        let dir = Scratch::new();
        assert!(Marker::read(dir.path()).unwrap().is_none());
        let m = Marker { mode: "child".into(), name: "b1".into(), state_dir: dir.path().join("s"), parent: dir.path().join("p") };
        m.write(dir.path()).unwrap();
        assert_eq!(Marker::read(dir.path()).unwrap(), Some(m));
        std::fs::write(dir.path().join(MARKER), "nope").unwrap();
        assert!(Marker::read(dir.path()).is_err());
    }
}
