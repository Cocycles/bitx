//! `bitx worktree` in subagent mode (`BITX_WORKTREES=1`): a parent workspace makes child worktrees
//! (`add --from-current`), builders work in them, and the parent applies their edits back as unsnapped edits.
//!
//! The cases assert on state: the children's and the parent's files, `.bitmap`, the scope's objects, the JSON of each
//! command and its exit code. Each prints its `timings` JSON (recorded per CI run), and asserts a generous bound.

use bitx_e2e_support::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const FLAG: (&str, &str) = ("BITX_WORKTREES", "1");
const R: &str = "org.wt";

/// `bit <line>` in `dir` (the parent, a child), with worktrees on.
fn run_in(h: &Helper, dir: &Path, line: &str) -> (bool, i32, String, String) {
    let mut c = h.command_with(line, &[FLAG]);
    c.current_dir(dir);
    let out = output_within(c, line, command_timeout());
    (out.status.success(), out.status.code().unwrap_or(-1), strip_ansi(&String::from_utf8_lossy(&out.stdout)), strip_ansi(&String::from_utf8_lossy(&out.stderr)))
}

/// `bit <line>` in `dir`, which must succeed: stdout and stderr.
fn ok_in(h: &Helper, dir: &Path, line: &str) -> String {
    let (ok, _, out, err) = run_in(h, dir, line);
    assert!(ok, "bit {line} (in {}) failed:\n{out}{err}", dir.display());
    format!("{out}{err}")
}

/// `bit <line>` in `dir`, its stdout parsed as JSON, and its exit code.
fn json_in(h: &Helper, dir: &Path, line: &str) -> (i32, Value) {
    let (_, code, out, err) = run_in(h, dir, line);
    let start = out.find(['[', '{']).unwrap_or_else(|| panic!("bit {line}: no JSON\n{out}{err}"));
    (code, serde_json::from_str(&out[start..]).unwrap_or_else(|e| panic!("bit {line}: {e}\n{out}{err}")))
}

/// `worktree add <name> --from-current --json` in the parent: the child's folder and the JSON (timings printed).
fn add_child(h: &Helper, name: &str) -> (PathBuf, Value) {
    let (code, v) = json_in(h, &h.ws, &format!("worktree add {name} --from-current --json"));
    assert_eq!(code, 0, "{v:#}");
    println!("worktree add {name} timings: {}", v["timings"]);
    assert!(v["timings"]["totalMs"].as_u64().unwrap() < 30_000, "add took over 30 s: {}", v["timings"]);
    (PathBuf::from(v["worktree"]["path"].as_str().unwrap()), v)
}

/// Every file under `dir` (relative path → bytes), skipping what isn't a workspace's own: the scope, git, packages,
/// the child's marker.
fn tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if [".bit", ".git", "node_modules", ".bitx-worktree"].contains(&name.as_str()) {
                continue;
            }
            let ft = e.file_type().unwrap();
            if ft.is_dir() {
                dirs.push(p);
            } else if ft.is_file() {
                out.insert(p.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/"), std::fs::read(&p).unwrap());
            }
        }
    }
    out
}

/// The scope's objects (path → bytes): to prove a command wrote none, or which.
fn objects(scope: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    for d in std::fs::read_dir(scope.join("objects")).into_iter().flatten().flatten() {
        for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
            out.insert(format!("{}/{}", d.file_name().to_string_lossy(), f.file_name().to_string_lossy()), std::fs::read(f.path()).unwrap());
        }
    }
    out
}

/// A parent with comp1 snapped, then edited (an unsnapped edit), comp2 new (never snapped), and an untracked notes file.
fn parent_with_edits() -> Helper {
    let h = Helper::new();
    h.write("comp1/index.js", "module.exports = () => 'comp1';\n");
    h.bit("add comp1");
    h.bit("snap -m first");
    h.write("comp1/index.js", "module.exports = () => 'comp1 edited';\n");
    h.write("comp2/index.js", "module.exports = () => 'comp2';\n");
    h.bit("add comp2");
    h.write("notes.md", "# untracked notes\n");
    h
}

fn assert_child_is_the_parents_working_state(h: &Helper, child: &Path) {
    let (p, c) = (tree(&h.ws), tree(child));
    assert_eq!(p.keys().collect::<Vec<_>>(), c.keys().collect::<Vec<_>>());
    for (k, v) in &p {
        assert_eq!(v, &c[k], "{k} differs");
    }
    assert!(c.contains_key("notes.md") && String::from_utf8_lossy(&c["comp1/index.js"]).contains("edited"));
    // the scope is the parent's: no scope of the child's own, no git
    assert!(!child.join(".bit").exists() && !child.join(".git").exists());
    assert!(child.join(".bitx-worktree").is_file());
}

/// A child of a plain folder is the parent's working state - unsnapped edits, new components and untracked files
/// included - with the parent's scope: no objects copied (only the base's file contents are new in the store).
#[test]
fn a_child_is_the_parents_working_state_and_shares_its_scope() {
    let h = parent_with_edits();
    let before = objects(&h.ws.join(".bit"));
    let (child, v) = add_child(&h, "b1");
    assert_eq!(child, std::fs::canonicalize(h.root.join("ws-b1")).unwrap(), "the default path is ../<workspace>-<name>");
    assert_eq!(v["worktree"]["mode"], "child");
    assert_eq!(v["parent"]["lane"], Value::Null);
    assert_child_is_the_parents_working_state(&h, &child);
    // the store grew by the base's contents only: the files that weren't snapped (no Version, Component or Lane)
    let after = objects(&h.ws.join(".bit"));
    let new: Vec<&String> = after.keys().filter(|k| !before.contains_key(*k)).collect();
    assert!(new.len() <= tree(&h.ws).len(), "{new:?}");
    assert!(before.iter().all(|(k, b)| after.get(k) == Some(b)), "an existing object changed");
    // the child works as a workspace: status reads the shared scope (comp1 modified, comp2 new)
    let st = ok_in(&h, &child, "status");
    assert!(st.contains("comp1") && st.contains("comp2"), "{st}");
    let (_, list) = json_in(&h, &h.ws, "worktree list --json");
    assert_eq!(list[0]["name"], "b1");
    assert_eq!(list[0]["state"], "clean");
    // in the child: its parent's children, itself marked
    let (_, list) = json_in(&h, &child, "worktree list --json");
    assert_eq!(list[0]["current"], true);
    // names are unique, paths must be free and outside the workspace
    let (code, v) = json_in(&h, &h.ws, "worktree add b1 --from-current --json");
    assert_eq!((code, v["error"]["reason"].as_str()), (1, Some("worktree-exists")), "{v:#}");
    let (code, v) = json_in(&h, &h.ws, "worktree add b2 --from-current --path inside --json");
    assert_eq!((code, v["error"]["reason"].as_str()), (2, Some("path-inside-parent")), "{v:#}");
    let (code, v) = json_in(&h, &h.ws, "worktree add B! --from-current --json");
    assert_eq!((code, v["error"]["reason"].as_str()), (2, Some("invalid-name")), "{v:#}");
    // --path: absolute, anywhere
    let elsewhere = h.root.join("elsewhere").join("b3");
    let (code, v) = json_in(&h, &h.ws, &format!("worktree add b3 --from-current --path {} --json", elsewhere.display()));
    assert_eq!(code, 0, "{v:#}");
    assert!(elsewhere.join(".bitx-worktree").is_file());
}

/// The same in a git repository: the child is a plain folder (no `.git`), and the parent's git sees nothing new.
#[test]
fn a_child_of_a_git_workspace_is_a_plain_folder() {
    let h = parent_with_edits();
    h.git(&["init", "-q"]);
    // (git before bit: the scope in .git/bit, as `bit init` makes it in a repository)
    std::fs::rename(h.ws.join(".bit"), h.ws.join(".git/bit")).unwrap();
    h.write(".gitignore", "node_modules\n");
    h.git(&["add", "-A"]);
    h.git(&["commit", "-q", "-m", "init"]);
    h.write("comp1/index.js", "module.exports = () => 'comp1 uncommitted';\n");
    let status = || {
        let o = std::process::Command::new("git").args(["status", "--porcelain"]).current_dir(&h.ws).output().unwrap();
        String::from_utf8_lossy(&o.stdout).to_string()
    };
    let before = status();
    let (child, _) = add_child(&h, "b1");
    assert_eq!(status(), before, "the parent's git status changed");
    assert!(!child.join(".git").exists());
    assert!(tree(&child)["comp1/index.js"].ends_with(b"uncommitted';\n"));
}

/// A builder's work in a child: create, compile, test, install.
#[test]
fn a_builder_creates_compiles_tests_and_installs_in_a_child() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = () => 'comp1';\n");
    h.write("comp1/index.spec.js", "it('works', () => { expect(require('./index')()).toBe('comp1'); });\n");
    h.bit("add comp1");
    let parent_bitmap = h.read(".bitmap");
    let (child, _) = add_child(&h, "b1");
    ok_in(&h, &child, "create react button");
    assert!(std::fs::read_to_string(child.join(".bitmap")).unwrap().contains("\"button\""));
    ok_in(&h, &child, "compile");
    ok_in(&h, &child, "test comp1");
    ok_in(&h, &child, "install is-positive@3.1.0");
    assert!(std::fs::read_to_string(child.join("workspace.jsonc")).unwrap().contains("is-positive"));
    // the parent is untouched
    assert_eq!(h.read(".bitmap"), parent_bitmap);
    assert!(!h.read("workspace.jsonc").contains("is-positive"));
}

/// What would move a head is refused in a child, before any work: exit 1, `child-worktree`, nothing written to the
/// scope; the lane and the components' heads are the parent's.
#[test]
fn a_child_refuses_snap_tag_export_and_lane_changes() {
    let h = Helper::new();
    h.write("comp1/index.js", "module.exports = () => 'comp1';\n");
    h.bit("add comp1");
    h.bit("lane create dev");
    h.bit("snap -m first");
    let (child, v) = add_child(&h, "b1");
    assert_eq!(v["parent"]["lane"], "my-scope/dev");
    std::fs::write(child.join("comp1/index.js"), "module.exports = () => 'changed';\n").unwrap();
    let scope = h.ws.join(".bit");
    let before = objects(&scope);
    for line in ["snap -m x", "tag comp1", "export", "lane create other", "lane switch main", "lane merge main", "lane remove dev", "switch main", "checkout head", "reset --all", "worktree add b2 --from-current", "worktree apply b1", "worktree diff b1"] {
        let (code, v) = json_in(&h, &child, &format!("{line} --json"));
        assert_eq!(code, 1, "{line}: {v:#}");
        assert_eq!(v["error"]["reason"], "child-worktree", "{line}: {v:#}");
        assert_eq!(v["error"]["code"], "precondition_failed", "{line}: {v:#}");
        assert_eq!(std::fs::canonicalize(v["error"]["parent"].as_str().unwrap()).unwrap(), std::fs::canonicalize(&h.ws).unwrap());
    }
    assert!(objects(&scope) == before, "a refused command wrote objects");
    // without --json: the message and where to run it
    let (ok, _, _, err) = run_in(&h, &child, "snap -m x");
    assert!(!ok && err.contains("isn't available in a child worktree") && err.contains("run it in the parent"), "{err}");
}

/// An import in a child brings the component into the child (its files, its `.bitmap` entry) without adding it to
/// the parent's Lane object: the addition is recorded in the child's state for apply.
#[test]
fn an_import_in_a_child_leaves_the_parents_lane_alone() {
    let a = Helper::with_remote(R);
    a.write("lib1/index.js", "module.exports = () => 'lib1';\n");
    a.bit("add lib1");
    a.bit("tag");
    a.bit("export");
    let h = a.another_workspace("ws2", R);
    h.write("comp1/index.js", "module.exports = () => 'comp1';\n");
    h.bit("add comp1");
    h.bit("lane create dev");
    h.bit("snap -m first");
    let lane_before = h.bit("lane show dev --json");
    let bitmap_before = h.read(".bitmap");
    let (child, _) = add_child(&h, "b1");
    // (--save-in-lane: what adds an imported component to the workspace's Lane object)
    ok_in(&h, &child, &format!("import {R}/lib1 --save-in-lane"));
    assert!(tree(&child).keys().any(|k| k.ends_with("lib1/index.js")), "{:?}", tree(&child).keys().collect::<Vec<_>>());
    let cb = std::fs::read_to_string(child.join(".bitmap")).unwrap();
    assert!(cb.contains("lib1"), "{cb}");
    // the parent: its lane and .bitmap as they were
    assert_eq!(h.bit("lane show dev --json"), lane_before);
    assert_eq!(h.read(".bitmap"), bitmap_before);
    let adds: Value = serde_json::from_str(&std::fs::read_to_string(h.ws.join(".bit/worktrees/b1/lane-adds.json")).unwrap()).unwrap();
    assert_eq!(adds[0]["id"], format!("{R}/lib1"), "{adds:#}");
}

/// remove refuses a child with changes that weren't applied (`unapplied-changes`) unless --force; prune removes the
/// children whose folder is gone and keeps the rest, saying why.
#[test]
fn remove_and_prune_keep_unapplied_work() {
    let h = Helper::new();
    h.write("comp1/index.js", "module.exports = () => 'comp1';\n");
    h.bit("add comp1");
    let (b1, _) = add_child(&h, "b1");
    let (b2, _) = add_child(&h, "b2");
    let (b3, _) = add_child(&h, "b3");
    std::fs::write(b1.join("comp1/index.js"), "changed\n").unwrap();
    let (code, v) = json_in(&h, &h.ws, "worktree remove b1 --json");
    assert_eq!((code, v["error"]["reason"].as_str()), (1, Some("unapplied-changes")), "{v:#}");
    assert!(b1.is_dir());
    // a clean one: no --force needed
    let (code, v) = json_in(&h, &h.ws, "worktree remove b2 --json");
    assert_eq!(code, 0, "{v:#}");
    assert!(!b2.exists() && !h.ws.join(".bit/worktrees/b2").exists());
    // by path, with --force
    let (code, _) = json_in(&h, &h.ws, &format!("worktree remove {} --force --json", b1.display()));
    assert_eq!(code, 0);
    assert!(!b1.exists());
    // prune: a folder deleted by hand goes; a clean one stays (a builder may be working in it)
    std::fs::remove_dir_all(&b3).unwrap();
    let (_, b4v) = add_child(&h, "b4");
    let (code, v) = json_in(&h, &h.ws, "worktree prune --json");
    assert_eq!(code, 0, "{v:#}");
    assert_eq!(v["removed"][0]["name"], "b3", "{v:#}");
    assert_eq!(v["kept"][0]["name"], "b4", "{v:#}");
    assert!(PathBuf::from(b4v["worktree"]["path"].as_str().unwrap()).is_dir());
}
