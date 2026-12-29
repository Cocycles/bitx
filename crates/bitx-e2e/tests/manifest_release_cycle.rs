//! A manifest-mode workspace (no .bitmap) across releases, as CI runs it:
//! - a tagged package is clean afterwards: status shows nothing modified and the next tag tags nothing, whether its
//!   package name is the one Bit derives from its id (left out of the Version) or one of its own (kept);
//! - a package deleted from the repo after its export is soft-removed, like legacy `bit delete`: status says so, the
//!   next tag records the removal and export marks it deleted in its scope. Only on git's positive evidence: a package
//!   moved or renamed (even with a new id or package name), one a sparse checkout or a submodule not checked out
//!   leaves out, files removed without git, and a copy without git aren't deleted - bit.lock keeps them;
//! - a package deleted on a lane and then restored is recovered by the next snap (legacy `bit recover`), so the lane
//!   doesn't carry the deletion to main.

use crate::common;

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
    h.write("package.json", &pretty(&json!({ "name": "root", "private": true, "workspaces": ["packages/*", "libs/*", "vendor/kit/packages/*"] })));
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

/// a package whose dependency moved on (only its dependency's version differs from its last tag): the default status
/// shows it changed, as legacy's status and `--classic` do - the next tag releases it
#[test]
fn a_dependency_only_change_shows_in_the_default_status() {
    let h = kitchen();
    h.bit("tag -m first");
    h.write("packages/dough/index.js", "export const knead = (n) => n * 3;\n");
    let out = h.bit(&format!("tag {R}/dough --skip-auto-tag -m dough"));
    assert!(out.contains("dough") && !out.contains("oven"), "{out}");
    let st = h.json("status");
    assert_eq!(st["dependencyUpdateComponents"], json!([format!("{R}/oven")]), "{st}");
    let oven = st["units"].as_array().and_then(|a| a.iter().find(|u| u["id"] == format!("{R}/oven")).cloned()).unwrap_or_else(|| panic!("{st}"));
    assert_eq!(oven["dependenciesChanged"], true, "{oven}");
    let out = common::strip_ansi(&h.bit("status"));
    let line = out.lines().find(|l| l.trim_start().starts_with(&format!("{R}/oven "))).unwrap_or_else(|| panic!("{out}"));
    assert!(line.contains("◌ dependencies") && line.contains("dough"), "{out}");
    assert!(out.contains("1 unit changed"), "{out}");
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

fn removed_at(h: &Helper, id: &str) -> Value {
    let show = h.json(&format!("show {id}"));
    show.as_array().into_iter().flatten().find(|s| s["title"] == "removed").map(|s| s["json"]["removed"].clone()).unwrap_or_else(|| panic!("no removed in show {id}: {show}"))
}

/// `delete --range` in a bit.lock workspace: the deletion of the older version is pending (not taken for `bitx
/// recover`'s marker and cleared), the next tag records it, and only that version reads deleted.
#[test]
fn a_range_deletion_is_recorded_by_the_next_tag() {
    let h = kitchen();
    h.bit("tag -m first");
    let first = lock_components(&h)["packages/sauce"]["version"].as_str().unwrap().to_string();
    h.write("packages/sauce/index.js", "export const ladle = 4;\n");
    h.bit("tag -m second");
    h.bit("export");
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "released"]);
    h.bit(&format!("delete {R}/sauce --silent --range {first}"));
    assert!(h.path("packages/sauce/index.js").exists(), "a range deletion keeps the files");
    assert_eq!(modified(&h), vec![format!("{R}/sauce")]);
    assert!(!h.json("status")["units"].to_string().contains("\"restored\":true"), "not a recovery");
    let out = h.bit("tag -m range");
    assert!(out.contains("sauce") && !out.contains("dough"), "{out}");
    h.bit("export");
    assert_eq!(removed_at(&h, &format!("{R}/sauce@{first}")), true);
    assert_eq!(removed_at(&h, &format!("{R}/sauce")), false);
    assert!(h.bit("tag -m again").contains("nothing to tag"));
}

/// `recover` undoes a pending `delete --range` in a bit.lock workspace: its marker goes, nothing is left to tag.
#[test]
fn recover_undoes_a_pending_range_deletion() {
    let h = kitchen();
    h.bit("tag -m first");
    let first = lock_components(&h)["packages/sauce"]["version"].as_str().unwrap().to_string();
    h.write("packages/sauce/index.js", "export const ladle = 4;\n");
    h.bit("tag -m second");
    h.bit("export");
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "released"]);
    h.bit(&format!("delete {R}/sauce --silent --range {first}"));
    assert_eq!(modified(&h), vec![format!("{R}/sauce")]);
    let out = h.bit(&format!("recover {R}/sauce"));
    assert!(!out.contains("wasn't deleted"), "{out}");
    assert!(lock_components(&h)["packages/sauce"].get("config").is_none_or(|c| c.get("teambit.component/remove").is_none()), "{}", h.read("bit.lock"));
    assert_eq!(modified(&h), Vec::<String>::new());
}

/// `bitx delete` of a package tagged here, not exported yet: its deletion is snapped (as in a .bitmap workspace), not
/// dropped with its directory - unlike a never-exported package git alone shows gone.
#[test]
fn a_delete_of_a_package_tagged_but_not_exported_is_recorded() {
    let h = kitchen();
    h.bit("tag -m first");
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "tagged"]);
    h.bit(&format!("delete {R}/sauce --silent"));
    assert!(!h.path("packages/sauce").exists());
    assert_eq!(soft_removed(&h), vec![format!("{R}/sauce")]);
    let out = h.bit("tag -m removal");
    assert!(out.contains("sauce") && out.contains("(deleted)"), "{out}");
    assert!(lock_components(&h).get("packages/sauce").is_none(), "{}", h.read("bit.lock"));
    h.bit("export");
    assert!(!remote_list(&h).contains(&format!("{R}/sauce")), "{:?}", remote_list(&h));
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

fn released() -> Helper {
    let h = kitchen();
    h.bit("tag -m first");
    h.bit("export");
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "released"]);
    h
}

fn unit_at(h: &Helper, path: &str) -> Option<String> {
    h.json("status")["units"].as_array()?.iter().find(|u| u["path"] == path).and_then(|u| u["id"].as_str().map(String::from))
}

fn lock_id(h: &Helper, path: &str) -> Option<String> {
    lock_components(h)[path]["id"].as_str().map(String::from)
}

#[test]
fn a_package_in_a_submodule_not_checked_out_is_not_deleted() {
    let h = kitchen();
    let kit = h.root.join("kit-src");
    std::fs::create_dir_all(kit.join("packages/pepper")).unwrap();
    std::fs::write(kit.join("packages/pepper/package.json"), pretty(&json!({ "name": "@acme/pepper", "version": "0.1.0", "main": "index.js" }))).unwrap();
    std::fs::write(kit.join("packages/pepper/index.js"), "export const grind = 1;\n").unwrap();
    let g = |dir: &std::path::Path, args: &[&str]| {
        let o = std::process::Command::new("git").args(args).current_dir(dir).env("GIT_AUTHOR_NAME", "d").env("GIT_AUTHOR_EMAIL", "d@e").env("GIT_COMMITTER_NAME", "d").env("GIT_COMMITTER_EMAIL", "d@e").output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    };
    g(&kit, &["init", "-q", "-b", "main"]);
    g(&kit, &["add", "-A"]);
    g(&kit, &["commit", "-qm", "kit"]);
    g(&h.ws, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", kit.to_str().unwrap(), "vendor/kit"]);
    g(&h.ws, &["commit", "-qm", "kit added"]);
    h.bit("tag -m first");
    h.bit("export");
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "released"]);
    assert_eq!(lock_id(&h, "vendor/kit/packages/pepper").as_deref(), Some("acme/pepper"), "{}", h.read("bit.lock"));
    // a checkout without its submodules (actions/checkout's default)
    h.git(&["submodule", "deinit", "-f", "vendor/kit"]);
    assert!(!h.path("vendor/kit/packages/pepper").exists());
    assert_eq!(soft_removed(&h), Vec::<String>::new());
    let status = h.bit("status");
    assert!(status.contains("not on disk") && status.contains("acme/pepper"), "{status}");
    let out = h.run("tag -m nothing").out;
    assert!(!out.contains("pepper"), "{out}");
    // bit.lock keeps it, through a command that writes it
    h.bit("tag -m change --unmodified");
    assert_eq!(lock_id(&h, "vendor/kit/packages/pepper").as_deref(), Some("acme/pepper"), "{}", h.read("bit.lock"));
}

/// renamed in its package.json earlier (bit.lock keeps the id), later moved: the same component at its new path
#[test]
fn a_package_renamed_earlier_then_moved_keeps_its_id_and_is_not_deleted() {
    let h = released();
    h.write("packages/sauce/package.json", &pretty(&json!({ "name": "@acme/tomato-sauce", "version": "0.0.2", "main": "index.js" })));
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "renamed"]);
    assert_eq!(lock_id(&h, "packages/sauce").as_deref(), Some("acme/sauce"));
    std::fs::create_dir_all(h.path("libs")).unwrap();
    h.git(&["mv", "packages/sauce", "libs/sauce"]);
    h.git(&["commit", "-qm", "moved"]);
    assert_eq!(soft_removed(&h), Vec::<String>::new());
    assert_eq!(unit_at(&h, "libs/sauce"), Some(format!("{R}/sauce")));
    let out = h.bit("tag -m moved --unmodified");
    assert!(!out.contains("deleted") && out.contains("◆ acme/sauce"), "{out}");
    assert_eq!(lock_id(&h, "libs/sauce").as_deref(), Some("acme/sauce"), "{}", h.read("bit.lock"));
    assert!(lock_components(&h).get("packages/sauce").is_none(), "{}", h.read("bit.lock"));
}

/// moved and renamed in one commit (git sees the rename): the same component, not a deletion
#[test]
fn a_package_moved_and_renamed_in_one_commit_is_not_deleted() {
    let h = released();
    std::fs::create_dir_all(h.path("libs")).unwrap();
    h.git(&["mv", "packages/sauce", "libs/tomato"]);
    h.write("libs/tomato/package.json", &pretty(&json!({ "name": "@acme/tomato", "version": "0.0.2", "main": "index.js" })));
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "moved and renamed"]);
    assert_eq!(soft_removed(&h), Vec::<String>::new());
    assert_eq!(unit_at(&h, "libs/tomato"), Some(format!("{R}/sauce")));
    h.bit("tag -m renamed --unmodified");
    assert_eq!(lock_id(&h, "libs/tomato").as_deref(), Some("acme/sauce"), "{}", h.read("bit.lock"));
    assert!(lock_components(&h).get("packages/sauce").is_none(), "{}", h.read("bit.lock"));
    h.bit("export");
    assert!(remote_list(&h).contains(&format!("{R}/sauce")), "{:?}", remote_list(&h));
}

/// a copy of the workspace without git (a container build's context with part of the packages): nothing deleted
#[test]
fn without_git_a_missing_package_is_not_deleted() {
    let h = released();
    std::fs::remove_dir_all(h.path(".git")).unwrap();
    h.remove("packages/sauce");
    assert_eq!(soft_removed(&h), Vec::<String>::new());
    // bit.lock keeps it, through a command that writes it
    h.bit("tag -m change --unmodified");
    assert_eq!(lock_id(&h, "packages/sauce").as_deref(), Some("acme/sauce"), "{}", h.read("bit.lock"));
}

/// files removed without git (still in its index): not a deletion git vouches for - said, kept
#[test]
fn files_removed_without_git_are_not_a_deletion() {
    let h = released();
    h.remove("packages/sauce");
    assert_eq!(soft_removed(&h), Vec::<String>::new());
    let status = h.bit("status");
    assert!(status.contains("not on disk") && status.contains("acme/sauce"), "{status}");
    // once git removes them too, it is
    h.git(&["rm", "-rq", "--cached", "packages/sauce"]);
    assert_eq!(soft_removed(&h), vec![format!("{R}/sauce")]);
}

/// `bitx delete` removes the files and records the deletion, leaving git's index alone: deleted before any staging,
/// not "kept, not removed"
#[test]
fn a_package_bitx_delete_removed_is_deleted_before_git_stages_it() {
    let h = released();
    h.bit(&format!("delete {R}/sauce -s"));
    assert!(!h.path("packages/sauce").exists());
    assert_eq!(soft_removed(&h), vec![format!("{R}/sauce")]);
    let status = common::strip_ansi(&h.bit("status"));
    assert!(status.contains("✖ deleted") && !status.contains("not on disk") && !status.contains("kept, not removed"), "{status}");
    // and the next tag records it
    let out = h.bit("tag -m removal");
    assert!(out.contains("sauce") && !out.contains("dough"), "{out}");
}

/// deleted on a lane, then restored: the next snap recovers it (legacy `bit recover`)
#[test]
fn a_package_deleted_on_a_lane_then_restored_is_recovered_by_the_next_snap() {
    let h = released();
    h.git(&["checkout", "-q", "-b", "wip"]);
    h.git(&["rm", "-rq", "packages/sauce"]);
    h.git(&["commit", "-qm", "sauce: removed"]);
    h.bit("lane create wip");
    let out = h.bit("snap -m removal");
    assert!(out.contains("sauce"), "{out}");
    h.git(&["revert", "--no-edit", "HEAD"]);
    assert!(h.path("packages/sauce/index.js").exists());
    let units = h.json("status")["units"].clone();
    let sauce = units.as_array().and_then(|a| a.iter().find(|u| u["id"] == format!("{R}/sauce")).cloned()).unwrap_or_else(|| panic!("{units}"));
    assert_eq!(sauce["restored"], true, "{sauce}");
    assert!(h.bit("status").contains("restored"), "restored shown");
    let out = h.bit("snap -m restore");
    assert!(out.contains("sauce"), "{out}");
    let units = h.json("status")["units"].clone();
    let sauce = units.as_array().and_then(|a| a.iter().find(|u| u["id"] == format!("{R}/sauce")).cloned()).unwrap();
    assert_eq!(sauce["restored"], false, "{sauce}");
    assert_eq!(modified(&h), Vec::<String>::new());
    assert!(!h.read("bit.lock").contains("\"removed\""), "{}", h.read("bit.lock"));
}

/// a pull request deleting a package and then restoring it: the second `ci pr` recovers it on the lane, and the merge
/// leaves it live
#[test]
fn ci_a_package_deleted_and_restored_in_one_pull_request_stays_live() {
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
    h.git(&["checkout", "-q", "-b", "flip"]);
    h.git(&["rm", "-rq", "packages/sauce"]);
    h.git(&["commit", "-qm", "sauce: removed"]);
    let out = h.bit("ci pr");
    assert!(out.contains("(deleted)"), "{out}");
    h.git(&["checkout", "-q", "flip"]);
    h.git(&["revert", "--no-edit", "HEAD"]);
    let out = h.bit("ci pr");
    assert!(out.contains("snapped 1 component") && out.contains("acme/sauce") && !out.contains("(deleted)"), "{out}");
    // the lane's head of the package is no deletion
    let lane = h.json(&format!("lane show {R}/flip --remote"));
    let head = lane["components"].as_array().into_iter().flatten().find(|c| c["id"].as_str().is_some_and(|i| i.contains("sauce"))).and_then(|c| c["head"].as_str().map(String::from)).unwrap_or_else(|| panic!("{lane}"));
    let b = h.another_workspace("lane-check", R);
    b.bit(&format!("import {R}/sauce@{head} -x"));
    let st = b.json("status");
    assert_eq!(st["remotelySoftRemoved"].as_array().map(|a| a.len()).unwrap_or(0), 0, "the lane's head is a deletion: {st}");
    h.git(&["checkout", "-q", "main"]);
    h.git(&["merge", "-q", "--no-ff", "flip", "-m", "Merge branch 'flip'"]);
    let out = h.bit("ci merge");
    assert!(!out.contains("(deleted)"), "{out}");
    assert!(remote_list(&h).contains(&format!("{R}/sauce")), "{:?}", remote_list(&h));
    let c = h.another_workspace("ws2", R);
    c.bit(&format!("import {R}/sauce -x"));
    let st = c.json("status");
    assert_eq!(st["remotelySoftRemoved"].as_array().map(|a| a.len()).unwrap_or(0), 0, "{st}");
}

/// `git rm -r` leaves what git ignores (the node_modules a package manager or a CI cache keeps): still a deletion,
/// and the tag records it
#[test]
fn a_package_removed_with_its_node_modules_left_behind_is_deleted() {
    let h = released();
    h.git(&["rm", "-rq", "packages/sauce"]);
    h.write("packages/sauce/node_modules/left/index.js", "module.exports = 1;\n");
    h.git(&["commit", "-qm", "sauce: removed"]);
    assert_eq!(soft_removed(&h), vec![format!("{R}/sauce")]);
    let out = h.bit("tag -m removal");
    assert!(out.contains("sauce") && out.contains("(deleted)"), "{out}");
    h.bit("export");
    assert!(!remote_list(&h).contains(&format!("{R}/sauce")), "{:?}", remote_list(&h));
}

/// a leftover directory (only ignored files) never recovers a package a lane deletes
#[test]
fn a_leftover_directory_does_not_recover_a_deleted_package() {
    let h = released();
    h.git(&["checkout", "-q", "-b", "wip"]);
    h.git(&["rm", "-rq", "packages/sauce"]);
    h.git(&["commit", "-qm", "sauce: removed"]);
    h.bit("lane create wip");
    h.bit("snap -m removal");
    h.write("packages/sauce/node_modules/left/index.js", "module.exports = 1;\n");
    let units = h.json("status")["units"].clone();
    let restored = units.as_array().into_iter().flatten().any(|u| u["id"] == format!("{R}/sauce") && u["restored"] == true);
    assert!(!restored, "{units}");
    let out = h.run("snap -m nothing").out;
    assert!(!out.contains("◆ acme/sauce"), "{out}");
}

/// a package taken out of git (`git rm -r --cached`) whose files are ignored now, generated by a build: its directory
/// holds more than node_modules, even before the build writes its manifest - not a deletion
#[test]
fn a_package_turned_generated_is_not_deleted() {
    let h = released();
    h.git(&["rm", "-rq", "--cached", "packages/sauce"]);
    h.write(".gitignore", "node_modules\n.bit/\npackages/sauce/*\n");
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "sauce: generated at build now"]);
    h.remove("packages/sauce/package.json");
    assert!(h.path("packages/sauce/index.js").exists());
    assert_eq!(soft_removed(&h), Vec::<String>::new());
}

/// a package added back after its deletion was tagged and exported: the next tag recovers it (legacy `bit recover`),
/// its scope lists it again - it isn't left deleted with its files back
#[test]
fn a_package_added_back_after_its_deletion_was_released_is_recovered() {
    let h = released();
    h.git(&["rm", "-rq", "packages/sauce"]);
    h.git(&["commit", "-qm", "sauce: removed"]);
    h.bit("tag -m removal");
    h.bit("export");
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "removal released"]);
    assert!(!remote_list(&h).contains(&format!("{R}/sauce")));
    assert!(lock_components(&h).get("packages/sauce").is_none(), "{}", h.read("bit.lock"));
    // added back, as it was
    h.write("packages/sauce/package.json", &pretty(&json!({ "name": "@acme/sauce", "version": "0.0.1", "main": "index.js" })));
    h.write("packages/sauce/index.js", "export const ladle = 3;\n");
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "sauce: back"]);
    let out = h.bit("tag -m back");
    assert!(out.contains("sauce") && !out.contains("(deleted)"), "{out}");
    h.bit("export");
    assert!(remote_list(&h).contains(&format!("{R}/sauce")), "{:?}", remote_list(&h));
    let again = h.bit("tag -m again");
    assert!(again.contains("nothing to tag"), "{again}");
}
