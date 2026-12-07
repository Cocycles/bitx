//! A manifest-mode workspace (no .bitmap) across releases, as CI runs it:
//! - a tagged package is clean afterwards: status shows nothing modified and the next tag tags nothing, whether its
//!   package name is the one Bit derives from its id (left out of the Version) or one of its own (kept);
//! - a package deleted from the repo after its export is soft-removed, like legacy `bit delete`: status says so, the
//!   next tag records the removal and export marks it deleted in its scope. A package moved to another directory, or
//!   one a sparse checkout leaves out, isn't deleted.

mod common;

use common::Helper;
use serde_json::{json, Value};

const R: &str = "acme";

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap() + "\n"
}

/// `dough` named `@acme/dough` (the name Bit derives for `acme/dough`), `oven` named `oven` (its own name) depending
/// on it, and `sauce` named `@acme/sauce`; in git, with the remote `acme` as the default scope
fn kitchen() -> Helper {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    h.write("package.json", &pretty(&json!({ "name": "root", "private": true, "workspaces": ["packages/*", "libs/*"] })));
    h.write(".gitignore", "node_modules\n.bit/\n");
    h.write("packages/dough/package.json", &pretty(&json!({ "name": "@acme/dough", "version": "1.0.0", "main": "index.js" })));
    h.write("packages/dough/index.js", "export const knead = (n) => n * 2;\n");
    h.write("packages/oven/package.json", &pretty(&json!({ "name": "oven", "version": "2.0.0", "main": "index.js", "dependencies": { "@acme/dough": "workspace:*" } })));
    h.write("packages/oven/index.js", "import { knead } from '@acme/dough';\nexport const bake = (n) => knead(n) + 1;\n");
    h.write("packages/sauce/package.json", &pretty(&json!({ "name": "@acme/sauce", "version": "0.0.1", "main": "index.js" })));
    h.write("packages/sauce/index.js", "export const ladle = 3;\n");
    h.git(&["init", "-q"]);
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "init"]);
    h
}

fn modified(h: &Helper) -> Vec<String> {
    h.json("status").get("modifiedComponents").and_then(|m| m.as_array()).into_iter().flatten().filter_map(|c| c.as_str().map(String::from)).collect()
}

fn soft_removed(h: &Helper) -> Vec<String> {
    h.json("status").get("locallySoftRemoved").and_then(|m| m.as_array()).into_iter().flatten().filter_map(|c| c.as_str().map(String::from)).collect()
}

fn lock_components(h: &Helper) -> Value {
    let lock = h.read("bit.lock");
    let v: Value = serde_json::from_str(&lock[lock.find('{').unwrap()..]).unwrap();
    v["components"].clone()
}

fn remote_list(h: &Helper) -> Vec<String> {
    h.json(&format!("list {R}")).as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap().to_string()).collect()
}

#[test]
fn a_tagged_package_is_clean_after_its_tag_and_the_next_tag_tags_nothing() {
    let h = kitchen();
    let out = h.bit("tag -m first");
    assert!(out.contains("tagged"), "{out}");
    // the derived name is left out of the Version, the package's own one is kept: both compare equal to the workspace
    assert_eq!(modified(&h), Vec::<String>::new(), "after the tag");
    let dough = h.bit("debug-component acme/dough");
    assert!(dough.contains("differences:\n\n") || !dough.contains("config: ~"), "{dough}");
    let again = h.bit("tag -m again");
    assert!(again.contains("nothing to tag"), "{again}");
    // and after the export, as a CI merge run leaves it
    h.bit("export");
    assert_eq!(modified(&h), Vec::<String>::new(), "after the export");
    let again = h.bit("tag -m again");
    assert!(again.contains("nothing to tag"), "{again}");
    // a real change still tags, and only what changed (and its dependent)
    h.write("packages/dough/index.js", "export const knead = (n) => n * 3;\n");
    assert_eq!(modified(&h), vec![format!("{R}/dough")]);
    let out = h.bit("tag -m change --patch");
    assert!(out.contains("dough") && out.contains("oven"), "{out}");
    assert!(!out.contains("sauce"), "{out}");
    assert_eq!(modified(&h), Vec::<String>::new(), "after the second tag");
}

#[test]
fn a_package_deleted_after_its_export_is_soft_removed_and_export_marks_it_deleted() {
    let h = kitchen();
    h.bit("tag -m first");
    h.bit("export");
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "released"]);
    assert!(remote_list(&h).contains(&format!("{R}/sauce")));
    // deleted in a commit (a pull request deleting the package)
    h.git(&["rm", "-rq", "packages/sauce"]);
    h.git(&["commit", "-qm", "sauce: removed"]);
    assert_eq!(soft_removed(&h), vec![format!("{R}/sauce")]);
    assert_eq!(modified(&h), Vec::<String>::new());
    let status = h.bit("status");
    assert!(status.contains("deleted"), "{status}");
    // a command that writes bit.lock keeps the entry until the removal is recorded
    h.bit("install");
    assert_eq!(lock_components(&h)["packages/sauce"]["version"], "0.0.2", "{}", h.read("bit.lock"));
    let units = h.json("status")["units"].clone();
    let sauce = units.as_array().and_then(|a| a.iter().find(|u| u["id"] == format!("{R}/sauce")).cloned()).unwrap_or_else(|| panic!("{units}"));
    assert_eq!(sauce["deleted"], true, "{sauce}");
    assert_eq!(sauce["version"], "0.0.2", "{sauce}");
    // impact names it: its dependents lose it
    let impact = h.json("impact --offline");
    assert!(impact["seeds"].as_array().unwrap().iter().any(|s| s == &json!(format!("{R}/sauce"))), "{impact}");
    // the tag records the removal (only that: the others are unchanged), and export marks it deleted
    let out = h.bit("tag -m removal");
    assert!(out.contains("sauce"), "{out}");
    assert!(!out.contains("dough") && !out.contains("oven"), "{out}");
    assert!(lock_components(&h).get("packages/sauce").is_none(), "{}", h.read("bit.lock"));
    h.bit("export");
    assert!(!remote_list(&h).contains(&format!("{R}/sauce")), "{:?}", remote_list(&h));
    assert!(remote_list(&h).contains(&format!("{R}/dough")));
    assert_eq!(soft_removed(&h), Vec::<String>::new());
    let again = h.bit("tag -m again");
    assert!(again.contains("nothing to tag"), "{again}");
    // another workspace importing it sees it deleted
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/sauce -x"));
    let st = b.json("status");
    assert_eq!(st["remotelySoftRemoved"].as_array().map(|a| a.len()), Some(1), "{st}");
}

#[test]
fn a_package_moved_to_another_directory_is_not_deleted() {
    let h = kitchen();
    h.bit("tag -m first");
    h.bit("export");
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "released"]);
    std::fs::create_dir_all(h.path("libs")).unwrap();
    h.git(&["mv", "packages/sauce", "libs/sauce"]);
    h.git(&["commit", "-qm", "sauce: moved"]);
    assert_eq!(soft_removed(&h), Vec::<String>::new());
    let status = h.bit("status");
    assert!(status.contains("sauce") && !status.contains("deleted"), "{status}");
    let out = h.run("tag -m moved").out;
    assert!(!out.contains("deleted"), "{out}");
    h.bit("export");
    assert!(remote_list(&h).contains(&format!("{R}/sauce")), "{:?}", remote_list(&h));
}

#[test]
fn a_package_a_sparse_checkout_leaves_out_or_never_exported_is_not_deleted() {
    let h = kitchen();
    h.bit("tag -m first");
    h.bit("export");
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "released"]);
    // a sparse checkout without the sauce: git keeps its files, marked skip-worktree
    h.git(&["sparse-checkout", "set", "--no-cone", "/*", "!/packages/sauce/"]);
    assert!(!h.path("packages/sauce").exists());
    assert_eq!(soft_removed(&h), Vec::<String>::new());
    let out = h.run("tag -m sparse").out;
    assert!(!out.contains("sauce"), "{out}");
    h.git(&["sparse-checkout", "disable"]);
    assert!(h.path("packages/sauce").exists());
    // a package never exported, deleted: nothing to remove from a scope, it's dropped
    h.write("packages/salt/package.json", &pretty(&json!({ "name": "@acme/salt", "version": "0.1.0", "main": "index.js" })));
    h.write("packages/salt/index.js", "export const pinch = 1;\n");
    h.bit("tag -m salt");
    h.remove("packages/salt");
    assert_eq!(soft_removed(&h), Vec::<String>::new());
}

/// The CI flow on a bare `origin`: a pull request deleting a package snaps the removal on its lane, the merge tags it
/// on main and exports it (the package marked deleted in its scope), and commits bit.lock without it. The merge
/// re-tags nothing else, and a second merge run has nothing to tag.
#[test]
fn ci_records_a_deleted_package_on_the_lane_and_on_main_and_tags_nothing_else() {
    let h = kitchen();
    h.bit("tag -m first");
    h.bit("export");
    let origin = h.root.join("origin.git");
    std::process::Command::new("git").args(["init", "-q", "--bare", "-b", "main"]).arg(&origin).output().unwrap();
    h.git(&["checkout", "-q", "-B", "main"]);
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "released"]);
    h.git(&["remote", "add", "origin", origin.to_str().unwrap()]);
    h.git(&["push", "-q", "-u", "origin", "main"]);
    h.git(&["remote", "set-head", "origin", "main"]);

    h.git(&["checkout", "-q", "-b", "remove-sauce"]);
    h.git(&["rm", "-rq", "packages/sauce"]);
    h.git(&["commit", "-qm", "sauce: removed"]);
    let out = h.bit("ci pr");
    assert!(out.contains("snapped 1 component") && out.contains("(deleted)"), "{out}");
    assert!(!out.contains("◆ acme/dough"), "{out}");
    // back on main: the package stays deleted, bit.lock as the branch has it
    assert!(!h.path("packages/sauce").exists());
    let dirty = String::from_utf8(std::process::Command::new("git").args(["status", "--porcelain"]).current_dir(&h.ws).output().unwrap().stdout).unwrap();
    assert!(dirty.trim().is_empty(), "{dirty}");

    h.git(&["checkout", "-q", "main"]);
    h.git(&["merge", "-q", "--no-ff", "remove-sauce", "-m", "Merge branch 'remove-sauce'"]);
    let out = h.bit("ci merge");
    assert!(out.contains("tagged 1 component") && out.contains("(deleted)"), "{out}");
    assert!(!remote_list(&h).contains(&format!("{R}/sauce")), "{:?}", remote_list(&h));
    assert!(lock_components(&h).get("packages/sauce").is_none(), "{}", h.read("bit.lock"));
    let committed = String::from_utf8(std::process::Command::new("git").args(["show", "origin/main:bit.lock"]).current_dir(&h.ws).output().unwrap().stdout).unwrap();
    assert!(!committed.contains("packages/sauce"), "{committed}");

    let out = h.bit("ci merge");
    assert!(out.contains("no components to tag"), "{out}");
}
