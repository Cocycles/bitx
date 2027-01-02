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
    // applied: the new component and the policy, and - the dependencies changed - the parent's install, by default
    let v = apply_ok(&h, "b1", "");
    assert!(v["installRequired"] == true && v["installed"] == true, "{v:#}");
    assert!(v["components"].as_array().unwrap().iter().any(|c| c["id"].as_str().unwrap().ends_with("button") && c["change"] == "new"), "{v:#}");
    assert!(v["workspace"]["dependencies"].as_array().unwrap().iter().any(|d| d["package"] == "is-positive"), "{v:#}");
    assert!(h.read(".bitmap").contains("\"button\"") && h.read("workspace.jsonc").contains("is-positive"));
    assert!(h.ws.join("node_modules/is-positive").exists());
}

/// Every entry under `dir/node_modules` (relative path → a file's bytes or a link's target), links not followed: the
/// packages' files are in `.pnpm`, walked as real directories.
fn node_modules(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let root = dir.join("node_modules");
    let mut out = BTreeMap::new();
    let mut dirs = vec![root.clone()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            let rel = p.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
            let ft = e.file_type().unwrap();
            if ft.is_symlink() {
                out.insert(rel, std::fs::read_link(&p).unwrap().to_string_lossy().as_bytes().to_vec());
            } else if ft.is_dir() {
                dirs.push(p);
            } else {
                out.insert(rel, std::fs::read(&p).unwrap());
            }
        }
    }
    out
}

/// A child's `node_modules` is its own copy-on-write copy, never hard links to the parent's files: writing a file in
/// place in the child (a postinstall, patch-package, an install editing a package.json) leaves the parent's (and the
/// store's) copy byte-identical, and an install with changed dependencies in the child touches neither the parent's
/// `node_modules` nor its lockfile or workspace.jsonc.
#[test]
fn a_childs_node_modules_writes_never_reach_the_parent() {
    let h = Helper::new();
    h.write("comp1/index.js", "module.exports = () => 'comp1';\n");
    h.bit("add comp1");
    h.bit("install is-positive@3.1.0");
    let nm_before = node_modules(&h.ws);
    let ws_before = tree(&h.ws);
    let pkg = h.ws.join("node_modules/is-positive/package.json");
    let pkg_before = std::fs::read(&pkg).unwrap();
    assert!(nm_before.keys().any(|k| k.ends_with("is-positive/package.json")), "{:?}", nm_before.keys().collect::<Vec<_>>());
    let (child, _) = add_child(&h, "b1");
    // the child's package resolves into the child, a file of its own (no inode shared with the parent's)
    let child_pkg = std::fs::canonicalize(child.join("node_modules/is-positive/package.json")).unwrap();
    assert!(child_pkg.starts_with(&child), "{} resolves outside the child", child_pkg.display());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (p, c) = (std::fs::metadata(std::fs::canonicalize(&pkg).unwrap()).unwrap(), std::fs::metadata(&child_pkg).unwrap());
        assert!(p.ino() != c.ino() || p.dev() != c.dev(), "the child's package.json is a hard link to the parent's");
    }
    // written in place, as a postinstall or patch-package would
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(&child_pkg).unwrap();
        f.write_all(b"\n/* patched in the child */\n").unwrap();
    }
    assert!(std::fs::read_to_string(&child_pkg).unwrap().contains("patched in the child"));
    assert_eq!(std::fs::read(&pkg).unwrap(), pkg_before, "the child's in-place write reached the parent's package.json");
    // an install with changed dependencies in the child
    ok_in(&h, &child, "install is-negative@2.1.0");
    assert!(child.join("node_modules/is-negative").exists());
    assert!(node_modules(&h.ws) == nm_before, "the child's install changed the parent's node_modules");
    assert!(tree(&h.ws) == ws_before, "the child's install changed the parent's files (lockfile, workspace.jsonc, .bitmap)");
    assert!(!h.ws.join("node_modules/is-negative").exists());
}

/// `worktree apply <name> --json` in the parent, which must succeed: its JSON (timings printed, under 15 s).
fn apply_ok(h: &Helper, name: &str, flags: &str) -> Value {
    let (code, v) = json_in(h, &h.ws, &format!("worktree apply {name} --json {flags}"));
    assert_eq!(code, 0, "{v:#}");
    assert_eq!(v["ok"], true, "{v:#}");
    println!("worktree apply {name} {flags} timings: {}", v["timings"]);
    // (the install it runs is an install's time, not apply's)
    let own = v["timings"]["totalMs"].as_u64().unwrap() - v["timings"]["installMs"].as_u64().unwrap();
    assert!(own < 15_000, "apply took over 15 s besides its install: {}", v["timings"]);
    v
}

/// A report without what differs between a dry run and the apply it predicts (its mode, its timings, the install).
fn plan_of(v: &Value) -> Value {
    let mut v = v.clone();
    for k in ["dryRun", "timings", "installed", "installError"] {
        v.as_object_mut().unwrap().remove(k);
    }
    v
}

/// A component's files (`dir/index.js`) and its `.bitmap` entry, written in `dir` (the parent or a child).
fn add_component(h: &Helper, dir: &Path, name: &str) {
    std::fs::create_dir_all(dir.join(name)).unwrap();
    std::fs::write(dir.join(name).join("index.js"), format!("module.exports = () => '{name}';\n")).unwrap();
    ok_in(h, dir, &format!("add {name}"));
}

/// Two builders each make a component and edit a different file; both apply, neither conflicts, and the parent has
/// all of it as unsnapped edits (snappable). The dry run predicts the apply exactly and writes nothing; a second
/// apply is a no-op; an applied child is removed without --force; a later edit in a child applies incrementally.
#[test]
fn two_builders_make_different_components_and_both_apply() {
    let h = parent_with_edits();
    h.write("comp1/util.js", "exports.a = 1;\n");
    let (b1, _) = add_child(&h, "b1");
    let (b2, _) = add_child(&h, "b2");
    add_component(&h, &b1, "comp3");
    std::fs::write(b1.join("comp1/index.js"), "module.exports = () => 'comp1 by b1';\n").unwrap();
    add_component(&h, &b2, "comp4");
    std::fs::write(b2.join("comp2/index.js"), "module.exports = () => 'comp2 by b2';\n").unwrap();
    // meanwhile the parent keeps working (a file neither child touched)
    h.write("notes.md", "# notes, edited in the parent\n");

    // diff and the dry run: the plan, nothing written
    let before = tree(&h.ws);
    let (code, diff) = json_in(&h, &h.ws, "worktree diff b1 --patch --json");
    assert_eq!(code, 0, "{diff:#}");
    assert!(diff.get("dryRun").is_none(), "{diff:#}");
    let patch = diff["components"].as_array().unwrap().iter().flat_map(|c| c["files"].as_array().unwrap()).find(|f| f["path"] == "comp1/index.js").unwrap()["patch"].as_str().unwrap().to_string();
    assert!(patch.contains("+module.exports = () => 'comp1 by b1';"), "{patch}");
    let (code, dry) = json_in(&h, &h.ws, "worktree apply b1 --dry-run --json");
    assert_eq!(code, 0, "{dry:#}");
    assert_eq!(dry["dryRun"], true);
    assert_eq!(tree(&h.ws), before, "a dry run wrote");

    let v1 = apply_ok(&h, "b1", "--no-install");
    assert_eq!(v1["dryRun"], false);
    assert_eq!(plan_of(&dry), plan_of(&v1), "the dry run didn't predict the apply");
    assert_eq!(v1["summary"]["conflicts"], 0);
    let v2 = apply_ok(&h, "b2", "--no-install");
    assert_eq!(v2["summary"]["conflicts"], 0, "{v2:#}");

    let p = tree(&h.ws);
    let text = |k: &str| String::from_utf8_lossy(&p[k]).to_string();
    assert!(text("comp1/index.js").contains("by b1") && text("comp2/index.js").contains("by b2"));
    assert!(p.contains_key("comp3/index.js") && p.contains_key("comp4/index.js"));
    assert!(text("notes.md").contains("edited in the parent"), "the parent's own edit was lost");
    let bitmap = text(".bitmap");
    for c in ["comp1", "comp2", "comp3", "comp4"] {
        assert!(bitmap.contains(&format!("\"{c}\"")), "{c} missing from the merged .bitmap:\n{bitmap}");
    }
    // the merged workspace is a workspace: status reads it, and the parent snaps it
    let st = h.bit("status");
    assert!(st.contains("comp3") && st.contains("comp4"), "{st}");
    h.bit("snap -m merged");

    // applied again: nothing to do, nothing written
    let before = tree(&h.ws);
    let again = apply_ok(&h, "b1", "");
    assert_eq!(again["alreadyApplied"], true, "{again:#}");
    assert_eq!(again["summary"]["files"], 0, "{again:#}");
    assert_eq!(tree(&h.ws), before);

    // a later edit in b2 applies on top of what it applied before: only the new change
    std::fs::write(b2.join("comp4/index.js"), "module.exports = () => 'comp4 v2';\n").unwrap();
    let v = apply_ok(&h, "b2", "--no-install");
    assert_eq!(v["summary"]["files"], 1, "{v:#}");
    assert!(h.read("comp4/index.js").contains("v2"));

    // applied, unchanged since: removed without --force
    let (code, v) = json_in(&h, &h.ws, "worktree remove b1 --json");
    assert_eq!(code, 0, "{v:#}");
    assert!(!b1.exists());
    let (_, list) = json_in(&h, &h.ws, "worktree list --json");
    assert_eq!(list[0]["state"], "applied", "{list:#}");
}

/// Two builders edit the same lines of a file: the first applies, the second is an `apply-conflict` (exit 1) with
/// the file named, and the parent byte-identical to before it - the dry run says the same.
#[test]
fn two_builders_editing_the_same_file_conflict() {
    let h = parent_with_edits();
    let (b1, _) = add_child(&h, "b1");
    let (b2, _) = add_child(&h, "b2");
    std::fs::write(b1.join("comp1/index.js"), "module.exports = () => 'b1';\n").unwrap();
    std::fs::write(b2.join("comp1/index.js"), "module.exports = () => 'b2';\n").unwrap();
    add_component(&h, &b2, "comp3");
    apply_ok(&h, "b1", "--no-install");
    let before = tree(&h.ws);
    let scope_before = objects(&h.ws.join(".bit"));
    for flags in ["--dry-run", ""] {
        let (code, v) = json_in(&h, &h.ws, &format!("worktree apply b2 --json {flags}"));
        assert_eq!(code, 1, "{flags}: {v:#}");
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"]["code"], "conflict", "{v:#}");
        assert_eq!(v["error"]["reason"], "apply-conflict", "{v:#}");
        let c = &v["conflicts"][0];
        assert_eq!(c["path"], "comp1/index.js", "{v:#}");
        assert_eq!(c["reason"], "both-modified", "{v:#}");
        assert_eq!(v["summary"]["conflicts"], 1, "{v:#}");
        assert_eq!(tree(&h.ws), before, "{flags}: a conflicting apply wrote");
    }
    assert!(objects(&h.ws.join(".bit")) == scope_before);
    // the text form: the file and "nothing written"
    let (ok, code, out, _) = run_in(&h, &h.ws, "worktree apply b2");
    assert!(!ok && code == 1 && out.contains("comp1/index.js") && out.contains("nothing written"), "{out}");
    // resolved in the child (taking b1's line): it applies
    std::fs::write(b2.join("comp1/index.js"), "module.exports = () => 'b1';\n").unwrap();
    let v = apply_ok(&h, "b2", "--no-install");
    assert!(v["components"].as_array().unwrap().iter().any(|c| c["id"].as_str().unwrap().ends_with("comp3")), "{v:#}");
    assert!(h.ws.join("comp3/index.js").is_file());
}

/// Deletes and renames in a child land in the parent: a file deleted, a file renamed (reported as a rename), an
/// untracked file deleted, a directory emptied; build output in the child is never applied.
#[test]
fn deletes_and_renames_apply() {
    let h = parent_with_edits();
    h.write("comp1/util.js", "exports.util = 'a util with enough content to be recognized';\n");
    h.write("comp1/old.js", "exports.old = true;\n");
    h.write("docs/guide/intro.md", "# intro\n");
    let (b1, _) = add_child(&h, "b1");
    std::fs::rename(b1.join("comp1/util.js"), b1.join("comp1/helpers.js")).unwrap();
    std::fs::remove_file(b1.join("comp1/old.js")).unwrap();
    std::fs::remove_file(b1.join("notes.md")).unwrap();
    std::fs::remove_dir_all(b1.join("docs")).unwrap();
    // build output: never a change
    std::fs::create_dir_all(b1.join("comp1/dist")).unwrap();
    std::fs::write(b1.join("comp1/dist/index.js"), "compiled\n").unwrap();
    std::fs::create_dir_all(b1.join("dist")).unwrap();
    std::fs::write(b1.join("dist/bundle.js"), "bundled\n").unwrap();
    let v = apply_ok(&h, "b1", "--no-install");
    let files: Vec<Value> = v["components"].as_array().unwrap().iter().flat_map(|c| c["files"].as_array().unwrap().clone()).chain(v["workspace"]["files"].as_array().unwrap().clone()).collect();
    let change_of = |p: &str| files.iter().find(|f| f["path"] == p).map(|f| f["change"].as_str().unwrap().to_string());
    assert_eq!(change_of("comp1/util.js").as_deref(), Some("renamed"), "{v:#}");
    assert_eq!(files.iter().find(|f| f["path"] == "comp1/util.js").unwrap()["to"], "comp1/helpers.js");
    assert_eq!(change_of("comp1/old.js").as_deref(), Some("deleted"), "{v:#}");
    assert_eq!(change_of("notes.md").as_deref(), Some("deleted"), "{v:#}");
    assert!(files.iter().all(|f| !f["path"].as_str().unwrap().contains("dist/")), "build output applied: {v:#}");
    let p = tree(&h.ws);
    assert!(p.contains_key("comp1/helpers.js") && !p.contains_key("comp1/util.js") && !p.contains_key("comp1/old.js") && !p.contains_key("notes.md"));
    assert!(!h.ws.join("docs").exists(), "an emptied directory was left");
    assert!(!h.ws.join("dist").exists() && !h.ws.join("comp1/dist").exists());
}

/// Dependencies merge per package: each side's additions kept; the same package at different versions is a
/// `dependency-conflict`. With --no-install the report says install is required and nothing ran.
#[test]
fn dependencies_merge_per_package() {
    let h = Helper::new();
    h.write("comp1/index.js", "module.exports = () => 'comp1';\n");
    h.bit("add comp1");
    let policy = "\"dependencies\": {}";
    let set = |dir: &Path, deps: &str| {
        let p = dir.join("workspace.jsonc");
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains(policy), "{text}");
        std::fs::write(&p, text.replace(policy, &format!("\"dependencies\": {{ {deps} }}"))).unwrap();
    };
    let (b1, _) = add_child(&h, "b1");
    let (b2, _) = add_child(&h, "b2");
    set(&b1, "\"is-positive\": \"3.1.0\"");
    set(&b2, "\"is-positive\": \"2.0.0\"");
    set(&h.ws, "\"is-negative\": \"2.1.0\"");
    let v = apply_ok(&h, "b1", "--no-install");
    assert!(v["installRequired"] == true && v["installed"] == false, "{v:#}");
    let d = &v["workspace"]["dependencies"][0];
    assert!(d["package"] == "is-positive" && d["change"] == "added" && d["to"] == "3.1.0", "{v:#}");
    let ws = h.read("workspace.jsonc");
    assert!(ws.contains("\"is-positive\": \"3.1.0\"") && ws.contains("\"is-negative\": \"2.1.0\""), "{ws}");
    assert!(ws.contains("Configure which dependencies are allowed"), "the comments were lost:\n{ws}");
    let (code, v) = json_in(&h, &h.ws, "worktree apply b2 --no-install --json");
    assert_eq!((code, v["error"]["reason"].as_str()), (1, Some("apply-conflict")), "{v:#}");
    assert!(v["conflicts"].as_array().unwrap().iter().any(|c| c["reason"] == "dependency-conflict" && c["package"] == "is-positive"), "{v:#}");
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
        assert_eq!(std::fs::canonicalize(v["error"]["details"]["parent"].as_str().unwrap()).unwrap(), std::fs::canonicalize(&h.ws).unwrap());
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

/// `bit <line>` in `dir` with extra environment: (exit code, stdout+stderr).
fn run_env(h: &Helper, dir: &Path, line: &str, env: &[(&str, &str)]) -> (i32, String) {
    let mut all = vec![FLAG];
    all.extend_from_slice(env);
    let mut c = h.command_with(line, &all);
    c.current_dir(dir);
    let out = output_within(c, line, command_timeout());
    (out.status.code().unwrap_or(-1), strip_ansi(&format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))))
}

/// Every file change of a report (components' and the workspace's).
fn file_changes(v: &Value) -> Vec<Value> {
    v["components"].as_array().unwrap().iter().flat_map(|c| c["files"].as_array().unwrap().clone()).chain(v["workspace"]["files"].as_array().unwrap().clone()).collect()
}

/// The whole cycle as a subagent orchestrator runs it: a parent on a lane with unsnapped edits; builders A, B and C
/// made from it; A and B working at the same time (edits, a new component, a delete, a rename, an install, compile
/// and test) while the parent runs status and test; both diffed, dry-run and applied with no conflict, the parent
/// holding exactly their union; C, who edited A's lines, refused with the parent untouched; A re-applied as a no-op;
/// A and B removed without --force and the rest pruned; then the parent checks, snaps and exports the lane to a bare
/// scope, and a fresh workspace imports exactly the merged files.
#[test]
fn the_full_subagent_cycle() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "const name = 'comp1';\nmodule.exports = () => name;\n");
    h.write("comp1/index.spec.js", "it('is a function', () => { expect(typeof require('./index')).toBe('function'); });\n");
    h.write("comp2/index.js", "module.exports = () => 'comp2';\n");
    h.write("comp2/util.js", "exports.util = 'a helper of comp2, long enough to be matched as a rename';\n");
    h.write("comp2/old.js", "exports.old = true;\n");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("lane create dev");
    h.bit("snap -m first");
    // unsnapped edits in both components
    h.write("comp1/index.js", "const name = 'comp1';\nmodule.exports = () => name;\n// parent edit\n");
    h.write("comp2/index.js", "module.exports = () => 'comp2 (parent edit)';\n");
    let (a, _) = add_child(&h, "a");
    let (b, _) = add_child(&h, "b");
    let (c, _) = add_child(&h, "c");

    // A and B at once, the parent reading and testing meanwhile
    std::thread::scope(|s| {
        let builder_a = s.spawn(|| {
            std::fs::write(a.join("comp1/index.js"), "const name = 'comp1 by A';\nmodule.exports = () => name;\n// parent edit\n").unwrap();
            add_component(&h, &a, "comp3");
            ok_in(&h, &a, "compile");
            ok_in(&h, &a, "test comp1");
        });
        let builder_b = s.spawn(|| {
            std::fs::write(b.join("comp2/index.js"), "module.exports = () => 'comp2 (parent edit) by B';\n").unwrap();
            std::fs::remove_file(b.join("comp2/old.js")).unwrap();
            std::fs::rename(b.join("comp2/util.js"), b.join("comp2/helpers.js")).unwrap();
            ok_in(&h, &b, "install is-positive@3.1.0");
            ok_in(&h, &b, "compile");
            ok_in(&h, &b, "test comp1");
        });
        let parent = s.spawn(|| {
            ok_in(&h, &h.ws, "status");
            ok_in(&h, &h.ws, "test comp1");
            ok_in(&h, &h.ws, "status");
        });
        std::fs::write(c.join("comp1/index.js"), "const name = 'comp1 by C';\nmodule.exports = () => name;\n// parent edit\n").unwrap();
        for t in [builder_a, builder_b, parent] {
            t.join().unwrap();
        }
    });

    // the diffs: the shapes an orchestrator reads
    let (code, da) = json_in(&h, &h.ws, "worktree diff a --json");
    assert_eq!(code, 0, "{da:#}");
    assert!(da["ok"] == true && da["alreadyApplied"] == false && da.get("dryRun").is_none(), "{da:#}");
    assert_eq!(da["parent"]["lane"], format!("{R}/dev"));
    let comps: BTreeMap<String, String> = da["components"].as_array().unwrap().iter().map(|c| (c["id"].as_str().unwrap().to_string(), c["change"].as_str().unwrap().to_string())).collect();
    assert_eq!(comps.get(&format!("{R}/comp1")).map(String::as_str), Some("modified"), "{da:#}");
    assert_eq!(comps.get(&format!("{R}/comp3")).map(String::as_str), Some("new"), "{da:#}");
    assert!(da["summary"]["files"].as_u64().unwrap() >= 2 && da["summary"]["conflicts"] == 0, "{da:#}");
    let (code, db) = json_in(&h, &h.ws, "worktree diff b --json");
    assert_eq!(code, 0, "{db:#}");
    let fb = file_changes(&db);
    let change = |f: &[Value], p: &str| f.iter().find(|x| x["path"] == p).map(|x| x["change"].as_str().unwrap().to_string());
    assert_eq!(change(&fb, "comp2/index.js").as_deref(), Some("modified"), "{db:#}");
    assert_eq!(change(&fb, "comp2/old.js").as_deref(), Some("deleted"), "{db:#}");
    assert_eq!(change(&fb, "comp2/util.js").as_deref(), Some("renamed"), "{db:#}");
    assert!(db["workspace"]["dependencies"].as_array().unwrap().iter().any(|d| d["package"] == "is-positive"), "{db:#}");
    assert_eq!(db["installRequired"], true);

    // dry run, then apply: A, then B (B's apply installs)
    let parent_before = tree(&h.ws);
    for (name, flags) in [("a", "--no-install"), ("b", "")] {
        let (code, dry) = json_in(&h, &h.ws, &format!("worktree apply {name} --dry-run --json"));
        assert_eq!(code, 0, "{dry:#}");
        let applied = apply_ok(&h, name, flags);
        assert_eq!(plan_of(&dry), plan_of(&applied), "{name}: the dry run didn't predict the apply");
    }
    // exactly the union
    let p = tree(&h.ws);
    let s = |k: &str| String::from_utf8_lossy(&p[k]).to_string();
    assert_eq!(s("comp1/index.js"), std::fs::read_to_string(a.join("comp1/index.js")).unwrap());
    assert_eq!(s("comp2/index.js"), std::fs::read_to_string(b.join("comp2/index.js")).unwrap());
    assert_eq!(s("comp3/index.js"), std::fs::read_to_string(a.join("comp3/index.js")).unwrap());
    assert_eq!(p["comp2/helpers.js"], parent_before["comp2/util.js"]);
    assert!(!p.contains_key("comp2/util.js") && !p.contains_key("comp2/old.js"));
    let changed: Vec<&String> = p.keys().chain(parent_before.keys()).filter(|k| p.get(*k) != parent_before.get(*k)).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    let expected = ["comp1/index.js", "comp2/index.js", "comp2/old.js", "comp2/util.js", "comp2/helpers.js", "comp3/index.js", ".bitmap", "workspace.jsonc"];
    for k in &changed {
        assert!(expected.contains(&k.as_str()) || k.as_str() == "bit.lock" || k.starts_with("pnpm-lock"), "{k} changed and neither builder changed it");
    }
    assert!(s(".bitmap").contains("\"comp3\"") && s(".bitmap").contains("\"comp1\"") && s(".bitmap").contains("\"comp2\""));
    assert!(s("workspace.jsonc").contains("\"is-positive\""), "the dependency wasn't merged");
    assert!(h.ws.join("node_modules/is-positive").exists(), "B's apply didn't install");
    if let Some(lock) = p.get("bit.lock") {
        assert!(String::from_utf8_lossy(lock).contains("is-positive"), "bit.lock misses the merged dependency");
    }

    // C edited A's line: refused, nothing written
    let before = tree(&h.ws);
    let (code, v) = json_in(&h, &h.ws, "worktree apply c --json");
    assert_eq!((code, v["error"]["reason"].as_str()), (1, Some("apply-conflict")), "{v:#}");
    assert_eq!(v["conflicts"][0]["path"], "comp1/index.js", "{v:#}");
    assert_eq!(tree(&h.ws), before);
    // A again: nothing to do
    assert_eq!(apply_ok(&h, "a", "")["alreadyApplied"], true);
    // A and B applied: removed without --force; prune keeps C (unapplied work)
    for name in ["a", "b"] {
        let (code, v) = json_in(&h, &h.ws, &format!("worktree remove {name} --json"));
        assert_eq!(code, 0, "{name}: {v:#}");
    }
    let (_, v) = json_in(&h, &h.ws, "worktree prune --json");
    assert_eq!(v["kept"][0]["name"], "c", "{v:#}");
    assert!(!a.exists() && !b.exists() && c.exists());

    // the parent: status, check-types, test, snap, export
    let st = h.bit("status");
    assert!(st.contains("comp3"), "{st}");
    ok_in(&h, &h.ws, "check-types");
    ok_in(&h, &h.ws, "test");
    h.bit("snap -m merged");
    h.bit("export");
    // a fresh workspace imports the lane: exactly the merged files
    let fresh = h.another_workspace("fresh", R);
    fresh.bit(&format!("lane import {R}/dev -x"));
    // (imported components land under their scope's folder: matched by their path inside the component)
    let got = tree(&fresh.ws);
    let find = |k: &str| got.iter().find(|(p, _)| p.ends_with(k)).map(|(_, b)| String::from_utf8_lossy(b).to_string());
    for k in ["comp1/index.js", "comp2/index.js", "comp3/index.js"] {
        assert_eq!(find(k).unwrap_or_else(|| panic!("{k} not in the fresh workspace: {:?}", got.keys().collect::<Vec<_>>())), s(k), "{k}");
    }
    assert!(find("comp2/helpers.js").is_some() && find("comp2/util.js").is_none() && find("comp2/old.js").is_none(), "{:?}", got.keys().collect::<Vec<_>>());
}

/// An apply killed mid-commit (its journal written, some files swapped): the next bitx on the workspace rolls it
/// forward, so the parent is fully applied - never half - and the apply run again records it as applied.
#[test]
fn an_apply_killed_mid_commit_ends_fully_applied() {
    for crash_after in ["0", "2"] {
        let h = parent_with_edits();
        let (b1, _) = add_child(&h, "b1");
        std::fs::write(b1.join("comp1/index.js"), "module.exports = () => 'b1';\n").unwrap();
        std::fs::write(b1.join("comp2/index.js"), "module.exports = () => 'b1 too';\n").unwrap();
        std::fs::remove_file(b1.join("notes.md")).unwrap();
        add_component(&h, &b1, "comp3");
        let before = tree(&h.ws);
        let (code, out) = run_env(&h, &h.ws, "worktree apply b1 --no-install --json", &[("BITX_TEST_CRASH_IN_COMMIT", crash_after)]);
        assert_eq!(code, 86, "{crash_after}: not killed mid-commit:\n{out}");
        assert!(h.ws.join(".bit/journal.json").is_file(), "no journal left by the killed apply");
        let mid = tree(&h.ws);
        assert!(mid != tree(&b1) || crash_after == "0", "nothing was half-done");
        // the next command (the same apply again) finishes it
        let v = apply_ok(&h, "b1", "--no-install");
        assert!(!h.ws.join(".bit/journal.json").exists());
        let (p, c) = (tree(&h.ws), tree(&b1));
        assert_eq!(p.keys().collect::<Vec<_>>(), c.keys().collect::<Vec<_>>(), "{crash_after}: {v:#}");
        for (k, bytes) in &p {
            assert_eq!(bytes, &c[k], "{crash_after}: {k} differs from the child's");
        }
        assert!(p != before);
        assert!(p.keys().all(|k| !k.contains(".bitx-wt-") && !k.contains(".txn-")), "staged temps left: {:?}", p.keys().collect::<Vec<_>>());
        let (_, list) = json_in(&h, &h.ws, "worktree list --json");
        assert_eq!(list[0]["state"], "applied", "{crash_after}: {list:#}");
        let (code, v) = json_in(&h, &h.ws, "worktree remove b1 --json");
        assert_eq!(code, 0, "{v:#}");
    }
}
