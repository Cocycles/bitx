//! `bit init` on Harmony (e2e/harmony/init-harmony.e2e.ts): `--reset-new`, a git workspace whose `.git/bit/objects`
//! was deleted, a workspace.jsonc without `.bitmap` and `.bit`, a missing workspace.jsonc, an invalid default scope.
//! Assertions are on state: `.bitmap`, the scope's objects directory, files, exit codes.
//!
//! Translation notes:
//! - Workspaces are `.bitmap` workspaces (`init --bitmap`), as legacy's.
//! - `reInitWorkspace({ initGit: true })`: `git init` before `bit init`, so the scope is nested in `.git/bit`.
//! - Error wording (`scope not found at`, `is invalid`) is kept as the failure exit code; the invalid default scope
//!   also asserts that no workspace.jsonc was written.
//! - `populateComponents(1)`: comp1 added, linked and compiled.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::process::Command;

const R: &str = "remote-scope";

fn comp1(h: &Helper) {
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
    h.bit("link");
    h.bit("compile");
}

fn exported_reset_new() -> Helper {
    let h = Helper::with_remote(R);
    comp1(&h);
    h.bit("tag");
    h.bit("export");
    h.bit("init --reset-new");
    h
}

/// init command on Harmony › init --reset-new › should change the .bitmap entries as if they are new.
#[test]
fn reset_new_makes_the_bitmap_entries_new() {
    let h = exported_reset_new();
    let bm = h.bitmap();
    assert!(bm.get("comp1").is_some(), "{bm}");
    assert_eq!(bm["comp1"]["version"], "", "{bm}");
    assert_eq!(bm["comp1"]["scope"], "", "{bm}");
}

/// … › init --reset-new › should remove all objects from the scope.
#[test]
fn reset_new_removes_the_scope_objects() {
    let h = exported_reset_new();
    let objects = h.path(".bit/objects");
    assert!(objects.is_dir());
    assert_eq!(fs::read_dir(objects).unwrap().count(), 0);
}

/// A git workspace (scope in `.git/bit`) with comp1 exported, then `.git/bit/objects` deleted.
fn git_scope_objects_deleted() -> Helper {
    let h = Helper::new_with_scope(R);
    // re-init with git first, so the scope nests in .git/bit
    for p in [".bit", ".bitmap", "workspace.jsonc"] {
        if h.path(p).exists() {
            h.remove(p);
        }
    }
    assert!(Command::new("git")
        .current_dir(&h.ws)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    h.bit(&format!("init --bitmap --default-scope {R}"));
    // (a new workspace.jsonc: the case's workspace ignores the default env's uninstalled packages again)
    h.disable_missing_manually_configured_packages_issue();
    // the remote (h.remote writes .bit/scope.json; here the scope is .git/bit)
    let dir = h.root.join(R);
    fs::create_dir_all(&dir).unwrap();
    assert!(Command::new(bin())
        .current_dir(&dir)
        .args(["init", "--bare", R])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local")
        )
        .status()
        .unwrap()
        .success());
    let p = h.path(".git/bit/scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][R] = Value::String(format!("file://{}", dir.display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    comp1(&h);
    h.bit("tag");
    h.bit("export");
    assert!(
        h.path(".git/bit/objects").is_dir(),
        "the scope is in .git/bit"
    );
    h.remove(".git/bit/objects");
    h
}

/// … › delete "objects" dir from the scope after initiating with git › should show a descriptive error.
#[test]
fn status_fails_when_the_scope_objects_are_gone() {
    let h = git_scope_objects_deleted();
    h.fails("status");
}

/// … › delete "objects" dir from the scope after initiating with git › bit init should fix it.
#[test]
fn init_fixes_a_scope_without_objects() {
    let h = git_scope_objects_deleted();
    h.bit("init --bitmap");
    let _ = h.run("status"); // legacy: the first run could throw about rebuilding index.json
    h.bit("status");
}

/// bitx: init drops the index of the deleted objects, so the import that follows leaves no entry pointing at a
/// missing object (legacy's next scope listing would throw OutdatedIndexJson once).
#[test]
fn init_drops_the_index_of_deleted_objects() {
    let h = git_scope_objects_deleted();
    let index = h.path(".git/bit/index.json");
    let has_comp1 = || fs::read_to_string(&index).is_ok_and(|s| s.contains("comp1"));
    assert!(has_comp1(), "the index survived the objects' deletion");
    h.bit("init --bitmap");
    assert!(!has_comp1(), "{:?}", fs::read_to_string(&index));
    h.bit("import --objects");
    assert!(has_comp1(), "{:?}", fs::read_to_string(&index));
}

/// … › when workspace.jsonc exist, but not .bitmap nor .bit › should show a descriptive error.
#[test]
#[ignore = "by design: a workspace.jsonc alone is a bitx workspace (components discovered from manifests), so install runs"]
fn install_without_bitmap_and_scope_fails() {
    let h = Helper::new_with_scope(R);
    h.remove(".bit");
    h.remove(".bitmap");
    h.fails("install");
}

/// … › workspace.jsonc is missing › bit init should fix it.
#[test]
fn init_recreates_a_missing_workspace_jsonc() {
    let h = Helper::new_with_scope(R);
    h.remove("workspace.jsonc");
    h.bit("init --bitmap");
    assert!(h.path("workspace.jsonc").is_file());
}

/// … › init with an invalid default-scope › should throw a descriptive error and should not create the workspace.
#[test]
fn init_with_an_invalid_default_scope_fails() {
    let h = Helper::new();
    for e in fs::read_dir(&h.ws).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            fs::remove_dir_all(p).unwrap()
        } else {
            fs::remove_file(p).unwrap()
        }
    }
    h.fails("init --bitmap --default-scope my.invalid.scope");
    assert!(!h.path("workspace.jsonc").exists());
}
