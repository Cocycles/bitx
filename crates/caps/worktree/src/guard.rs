//! What a child worktree refuses, enforced three times: the CLI ([`refused_command`], before any work), the API's
//! write guard ([`refused_method`], `bitx-capabilities`' workspace write lock), and the scope ([`guard_commit`], a
//! transaction committed through a child's state dir, whatever command it comes from). The last is a hook bit-core's
//! `Transaction::commit` calls: [`install_hooks`] registers it (the CLI and the app do at start; a child's commit with
//! no guard registered is refused, never let through).

use anyhow::{bail, Result};
use bit_core::object::ObjectType;
use bit_core::repo::Repository;
use bit_core::worktree::Marker;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// `BITX_WORKTREES=1`: the `bitx worktree` command and the `workspace.worktree.*` API are on.
pub fn enabled() -> bool {
    std::env::var("BITX_WORKTREES").is_ok_and(|v| !v.is_empty() && v != "0")
}

/// The stable reason code of a child's refusal.
pub const CHILD_WORKTREE: &str = "child-worktree";

/// What a child refuses, and why: the command and the parent to run it in.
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

/// The refusal of `what` in `root`, when `root` is a child (None: not a child, or nothing refused).
pub fn refusal(root: &Path, what: Option<String>) -> Option<ChildRefusal> {
    let what = what?;
    let m = Marker::read(root).ok().flatten()?;
    Some(ChildRefusal { what, parent: m.parent })
}

/// Register [`guard_commit`] as bit-core's commit guard for child worktrees (idempotent).
pub fn install_hooks() {
    bit_core::repo::set_child_commit_guard(guard_commit);
}

/// The scope-level guard: a transaction committed through a child's state dir (`repo.path` isn't the shared scope)
/// may not stage a Lane or LaneHistory object, a Component whose local heads change (`detachedHeads`,
/// `state.versions.*.local`, a head moved onto a version made here), or `staged-snaps`. `replace`: the replaced
/// objects, as (kind, hash, the object's JSON). `files`: the file targets.
pub fn guard_commit(repo: &Repository, replace: &[(ObjectType, String, Value)], files: &[PathBuf]) -> Result<()> {
    if repo.path == repo.shared {
        return Ok(());
    }
    use ObjectType as T;
    for (kind, hash, new) in replace {
        match kind {
            T::Lane | T::LaneHistory => bail!("{CHILD_WORKTREE}: a child worktree can't write a {} object (only its parent moves the lane)", kind.as_str()),
            T::Component => {
                let old = repo.load_json(hash).ok().flatten().map(|(_, v)| v).unwrap_or(Value::Null);
                let heads = |v: &Value| {
                    let locals: Vec<(String, Value)> = v["state"]["versions"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .map(|(k, s)| (k.clone(), s["local"].clone()))
                        .filter(|(_, l)| !l.is_null() && *l != Value::Bool(false))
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
    use bit_core::object::RawObject;
    use bit_core::worktree::{init_state_dir, STATE_DIRS};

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

    /// A parent workspace (plain folder, `.bit` scope) and a child folder whose marker names a state dir sharing it.
    fn parent_and_child(s: &Path) -> (PathBuf, PathBuf) {
        let parent = s.join("parent");
        let shared = parent.join(".bit");
        std::fs::create_dir_all(shared.join("objects")).unwrap();
        std::fs::write(shared.join("scope.json"), "{\"name\":\"local\"}").unwrap();
        std::fs::write(shared.join("index.json"), "{\"components\":[],\"lanes\":[]}\n").unwrap();
        std::fs::write(parent.join("workspace.jsonc"), "{}").unwrap();
        std::fs::write(parent.join(bit_core::workspace::BITMAP), "/* */\n{}\n").unwrap();
        let child = s.join("child");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(child.join("workspace.jsonc"), "{}").unwrap();
        std::fs::write(child.join(bit_core::workspace::BITMAP), "/* */\n{}\n").unwrap();
        let state = shared.join(STATE_DIRS).join("b1");
        init_state_dir(&state, &shared).unwrap();
        Marker { mode: "child".into(), name: "b1".into(), state_dir: state, parent: parent.clone() }.write(&child).unwrap();
        (parent, child)
    }

    #[test]
    fn a_transaction_in_a_child_cant_move_heads_or_write_the_lane() {
        install_hooks();
        let s = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(s.path()).unwrap();
        let (parent, child) = parent_and_child(&root);
        let ws = bit_core::workspace::Workspace::find(&child).unwrap();
        let repo = Repository::open(&ws.scope_path).unwrap();
        let comp = |v: Value| RawObject::json_unchecked(ObjectType::Component, "c".repeat(40), &v).unwrap();
        let fetched = serde_json::json!({ "scope": "org.s", "name": "a", "versions": { "0.0.1": "a".repeat(40) }, "head": "a".repeat(40) });
        // a fetch (a Component this scope didn't have, nothing local): allowed
        let mut t = bit_core::repo::Transaction::new();
        t.replace_object(comp(fetched.clone()));
        t.commit(&repo).unwrap();
        // a snap (a local version): refused, nothing written
        let mut snapped = fetched.clone();
        snapped["head"] = serde_json::json!("b".repeat(40));
        snapped["state"] = serde_json::json!({ "versions": { "b".repeat(40): { "local": true } } });
        let before = std::fs::read(repo.object_path(&"c".repeat(40))).unwrap();
        let mut t = bit_core::repo::Transaction::new();
        t.replace_object(comp(snapped));
        let e = t.commit(&repo).err().expect("a child's snap is refused");
        assert!(format!("{e:#}").contains(CHILD_WORKTREE), "{e:#}");
        assert_eq!(std::fs::read(repo.object_path(&"c".repeat(40))).unwrap(), before);
        // a Lane object, staged-snaps: refused
        let mut t = bit_core::repo::Transaction::new();
        t.replace_object(RawObject::json_unchecked(ObjectType::Lane, "d".repeat(40), &serde_json::json!({ "name": "l", "scope": "org.s", "components": [] })).unwrap());
        assert!(t.commit(&repo).is_err());
        let mut t = bit_core::repo::Transaction::new();
        t.file(ws.scope_path.join("staged-snaps"), "x\n");
        assert!(t.commit(&repo).is_err());
        // the same in the parent: allowed (the guard is a child's only)
        let prepo = Repository::open(parent.join(".bit")).unwrap();
        let mut t = bit_core::repo::Transaction::new();
        t.file(parent.join(".bit/staged-snaps"), "x\n");
        t.commit(&prepo).unwrap();
    }

    #[test]
    fn a_refusal_names_the_parent() {
        let s = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(s.path()).unwrap();
        let (parent, child) = parent_and_child(&root);
        let r = refusal(&child, Some("snap".into())).unwrap();
        assert_eq!(r.parent, parent);
        assert!(r.to_string().contains("isn't available in a child worktree"));
        assert!(refusal(&parent, Some("snap".into())).is_none());
        assert!(refusal(&child, None).is_none());
    }
}
