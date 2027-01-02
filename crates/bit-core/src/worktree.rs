//! Worktrees' scope layer (`bitx worktree`, behind `BITX_WORKTREES=1`): a workspace folder whose local scope is split
//! in two - its own state dir, and the objects and shared pointers of another workspace's scope.
//!
//! - A **child** (subagent mode) is a plain folder holding a [`MARKER`] file (`.bitx-worktree`, JSON) that names its
//!   state dir, `<shared>/worktrees/<name>/`. [`crate::workspace::scope_path_for`] resolves the folder's scope to that
//!   state dir (an existing `.bit` still wins).
//! - The state dir holds a [`COMMONDIR`] file (git's convention) naming the shared scope. [`shared_scope`] follows it:
//!   objects, `index.json`, `refs/`, `scope.json`, the journal and the scope write lock resolve there
//!   ([`crate::repo::Repository::shared`]); everything else (staged files, caches, the workspace lock) stays in the
//!   state dir.
//! - A child never moves a head: the CLI and the API refuse the commands that would ([`refused_command`],
//!   [`refused_method`]), and [`guard_commit`] refuses a transaction that would, whatever command it comes from.
//!
//! A marker is honored with or without the flag: only a flagged `bitx worktree add` writes one, and a child resolved
//! as a plain workspace would get a fresh, empty `.bit` of its own.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// A child folder's pointer to its state dir.
pub const MARKER: &str = ".bitx-worktree";
/// A state dir's pointer to the shared scope (as git's `worktrees/<name>/commondir`).
pub const COMMONDIR: &str = "commondir";
/// The directory of the children's state dirs, in the shared scope.
pub const STATE_DIRS: &str = "worktrees";

/// `BITX_WORKTREES=1`: the `bitx worktree` command and the `workspace.worktree.*` API are on.
pub fn enabled() -> bool {
    std::env::var("BITX_WORKTREES").is_ok_and(|v| !v.is_empty() && v != "0")
}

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

/// The lane additions an import in a child would have made to its parent's Lane object: `<state dir>/lane-adds.json`,
/// `[{"id": "scope/name", "head": "<hash>"}]`, the latest head per component.
pub const LANE_ADDS: &str = "lane-adds.json";

/// Record `adds` in a child's state dir (see [`LANE_ADDS`]).
pub fn record_lane_adds(state_dir: &Path, adds: &[(crate::models::ComponentId, String)]) -> Result<()> {
    let path = state_dir.join(LANE_ADDS);
    let mut all: Vec<serde_json::Value> = crate::repo::read_json_opt(&path)?.and_then(|v| v.as_array().cloned()).unwrap_or_default();
    for (id, head) in adds {
        let id = id.to_string();
        all.retain(|e| e["id"].as_str() != Some(id.as_str()));
        all.push(serde_json::json!({ "id": id, "head": head }));
    }
    std::fs::write(&path, format!("{}\n", serde_json::to_string_pretty(&all)?))?;
    Ok(())
}

/// What a child refuses, and why: the error's stable reason and the parent to run it in.
#[derive(Debug, Clone)]
pub struct ChildRefusal {
    pub what: String,
    pub parent: PathBuf,
}

impl std::fmt::Display for ChildRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // (the parent to run it in is the error's hint and details)
        write!(f, "\"{}\" isn't available in a child worktree: only its parent moves lane and component heads", self.what)
    }
}

impl std::error::Error for ChildRefusal {}

/// The stable reason code of a child's refusal.
pub const CHILD_WORKTREE: &str = "child-worktree";

/// A CLI command a child refuses (`args`: the arguments after the program name, global flags removed). The refused
/// column of the design's table: what moves lane or component heads, or only makes sense when shipping, plus nested
/// worktree commands. Everything else - editing, create/add/fork, compile/test/lint, install, import, status - is
/// allowed.
pub fn refused_command(args: &[String]) -> Option<String> {
    let words: Vec<&str> = args.iter().map(String::as_str).filter(|a| !a.starts_with('-')).collect();
    let first = *words.first()?;
    let second = words.get(1).copied().unwrap_or("");
    let refused = match first {
        "snap" | "tag" | "export" | "sign" | "ci" | "_merge-lane" | "update-dependents" | "switch" | "reset" | "merge" | "untag" => true,
        // checkout moves the workspace to other versions (`checkout head`, `checkout <version>`, `checkout reset`)
        "checkout" => true,
        // a child's scope is its parent's: `init` would make it a scope of its own
        "init" => true,
        "lane" => matches!(second, "create" | "switch" | "merge" | "remove" | "import" | "rename" | "alias" | "checkout" | "merge-abort" | "change-scope" | "add-readme" | "remove-readme"),
        "worktree" => matches!(second, "add" | "apply" | "diff"),
        _ => false,
    };
    refused.then(|| if first == "lane" || first == "worktree" || first == "ci" { format!("{first} {second}").trim().to_string() } else { first.to_string() })
}

/// An API method (`units.snap`) a child refuses: see [`refused_command`].
pub fn refused_method(method: &str) -> bool {
    matches!(
        method,
        "units.snap" | "units.tag" | "units.export" | "units.checkout" | "units.reset" | "units.merge" | "sign.run" | "workspace.worktree.add" | "workspace.worktree.apply" | "workspace.worktree.diff"
    ) || ["lanes.", "ci.", "cr.", "ripple."].iter().any(|p| method.starts_with(p))
}

/// The refusal for `root` when it's a child and `refused` says the command is refused there.
pub fn refusal(root: &Path, what: Option<String>) -> Option<ChildRefusal> {
    let what = what?;
    let m = Marker::read(root).ok().flatten()?;
    Some(ChildRefusal { what, parent: m.parent })
}

/// The scope-level guard (defense in depth): a transaction committed through a child's state dir (`repo.path` isn't
/// the shared scope) may not stage a Lane or LaneHistory object, a Component whose heads differ from what is on disk
/// (`head`, `detachedHeads`, `state.versions.*.local`), or `staged-snaps`. `replace`: the replaced objects, as
/// (kind, hash, the object's JSON). `files`: the file targets.
pub fn guard_commit(repo: &crate::repo::Repository, replace: &[(crate::object::ObjectType, String, serde_json::Value)], files: &[PathBuf]) -> Result<()> {
    if repo.path == repo.shared {
        return Ok(());
    }
    use crate::object::ObjectType as T;
    for (kind, hash, new) in replace {
        match kind {
            T::Lane | T::LaneHistory => bail!("{CHILD_WORKTREE}: a child worktree can't write a {} object (only its parent moves the lane)", kind.as_str()),
            T::Component => {
                let old = repo.load_json(hash).ok().flatten().map(|(_, v)| v).unwrap_or(serde_json::Value::Null);
                let heads = |v: &serde_json::Value| {
                    let locals: Vec<(String, serde_json::Value)> = v["state"]["versions"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .map(|(k, s)| (k.clone(), s["local"].clone()))
                        .filter(|(_, l)| !l.is_null() && *l != serde_json::Value::Bool(false))
                        .collect();
                    (v["head"].clone(), v["detachedHeads"].clone(), locals)
                };
                let (oh, od, ol) = heads(&old);
                let (nh, nd, nl) = heads(new);
                // a fetch may bring the remote's head for a component never seen here (no old object) or one whose head
                // only the remote moved: import's merge. Locally-made state (detachedHeads, local versions) never moves.
                // (a head moved onto a version made here, not fetched, is a snap as well)
                let local_head = oh != nh && nl.iter().any(|(v, _)| Some(v.as_str()) == nh.as_str());
                if od != nd || ol != nl || local_head {
                    bail!("{CHILD_WORKTREE}: a child worktree can't change component {}/{}'s local heads (only its parent snaps)", new["scope"].as_str().unwrap_or_default(), new["name"].as_str().unwrap_or_default());
                }
            }
            _ => {}
        }
    }
    for f in files {
        if f.file_name().is_some_and(|n| n == "staged-snaps") {
            bail!("{CHILD_WORKTREE}: a child worktree can't stage snaps (only its parent snaps)");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp dir, removed when dropped.
    pub(crate) struct Scratch(pub PathBuf);
    impl Scratch {
        pub fn new() -> Self {
            let p = std::env::temp_dir().join(format!("bitx-worktree-{}-{}", std::process::id(), uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(&p).unwrap();
            Self(std::fs::canonicalize(&p).unwrap())
        }
        pub fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn a_child_refuses_what_moves_heads_and_allows_a_builders_work() {
        for refused in ["snap -m x", "tag --all", "export", "sign", "ci verify", "_merge-lane a b", "update-dependents", "lane create x", "lane switch x", "lane merge main", "lane remove x", "lane import x", "lane rename y", "lane alias x y", "switch main", "checkout head", "checkout reset", "reset --all", "merge x", "worktree add b --from-current", "worktree apply b", "worktree diff b"] {
            assert!(refused_command(&args(refused)).is_some(), "{refused}");
        }
        for allowed in ["create react ui/x", "add ui/x", "fork a b", "rename a b", "move a b", "remove a", "delete a", "compile", "build", "test", "lint", "format", "check-types", "start", "run app", "watch", "install zod", "deps set a zod@1", "env set a b", "import org.s/x", "status", "show x", "log x", "schema x", "lane show", "lane list", "lane", "worktree list", "worktree remove x"] {
            assert!(refused_command(&args(allowed)).is_none(), "{allowed}");
        }
        assert_eq!(refused_command(&args("lane create x")).as_deref(), Some("lane create"));
        assert_eq!(refused_command(&args("--json snap")).as_deref(), Some("snap"));
    }

    #[test]
    fn a_child_refuses_the_api_methods_that_move_heads() {
        for m in ["units.snap", "units.tag", "units.export", "units.checkout", "units.reset", "units.merge", "sign.run", "lanes.create", "lanes.switch", "ci.verify", "workspace.worktree.apply"] {
            assert!(refused_method(m), "{m}");
        }
        for m in ["units.import", "units.remove", "units.rename", "units.fork", "deps.install", "deps.set", "env.set", "lint.fix", "format.run", "workspace.worktree.list", "workspace.worktree.remove"] {
            assert!(!refused_method(m), "{m}");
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
    fn a_transaction_in_a_child_cant_move_heads_or_write_the_lane() {
        use crate::object::{ObjectType, RawObject};
        let s = Scratch::new();
        let (parent, child, _) = parent_and_child(&s);
        let ws = crate::workspace::Workspace::find(&child).unwrap();
        let repo = crate::repo::Repository::open(&ws.scope_path).unwrap();
        let comp = |v: serde_json::Value| RawObject::json_unchecked(ObjectType::Component, "c".repeat(40), &v).unwrap();
        let fetched = serde_json::json!({ "scope": "org.s", "name": "a", "versions": { "0.0.1": "a".repeat(40) }, "head": "a".repeat(40) });
        // a fetch (a Component this scope didn't have, nothing local): allowed
        let mut t = crate::repo::Transaction::new();
        t.replace_object(comp(fetched.clone()));
        t.commit(&repo).unwrap();
        // a snap (a local version): refused, nothing written
        let mut snapped = fetched.clone();
        snapped["head"] = serde_json::json!("b".repeat(40));
        snapped["state"] = serde_json::json!({ "versions": { "b".repeat(40): { "local": true } } });
        let before = std::fs::read(repo.object_path(&"c".repeat(40))).unwrap();
        let mut t = crate::repo::Transaction::new();
        t.replace_object(comp(snapped));
        let e = t.commit(&repo).err().expect("a child's snap is refused");
        assert!(format!("{e:#}").contains(CHILD_WORKTREE), "{e:#}");
        assert_eq!(std::fs::read(repo.object_path(&"c".repeat(40))).unwrap(), before);
        // a Lane object, staged-snaps: refused
        let mut t = crate::repo::Transaction::new();
        t.replace_object(RawObject::json_unchecked(ObjectType::Lane, "d".repeat(40), &serde_json::json!({ "name": "l", "scope": "org.s", "components": [] })).unwrap());
        assert!(t.commit(&repo).is_err());
        let mut t = crate::repo::Transaction::new();
        t.file(ws.scope_path.join("staged-snaps"), "x\n");
        assert!(t.commit(&repo).is_err());
        // the same snap in the parent: allowed (the guard is a child's only)
        let prepo = crate::repo::Repository::open(parent.join(".bit")).unwrap();
        let mut t = crate::repo::Transaction::new();
        t.file(parent.join(".bit/staged-snaps"), "x\n");
        t.commit(&prepo).unwrap();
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
