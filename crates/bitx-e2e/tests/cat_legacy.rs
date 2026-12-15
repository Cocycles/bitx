//! `bit cat` (e2e/commands/cat.e2e.ts): a component's stored source files (with `--- <file> ---` headers), one file
//! raw (`--file`), its config (`--config`), both (`--all`), JSON, and historical versions.
//!
//! (bitx's `cat-component`/`cat-object` are the debug model printers, not legacy's `bit cat`.)

use crate::common;

use common::*;

const V1: &str = "module.exports = function foo() { return 'v1'; };\n";
const V2: &str = "module.exports = function foo() { return 'v2'; };\n";

/// basic usage: bar/foo tagged with the v1 body.
fn basic() -> Helper {
    let h = Helper::new();
    h.write("bar/foo.js", V1);
    h.bit("add bar -i bar/foo");
    h.bit("tag");
    h
}

/// versioned component: 0.0.1 with v1, 0.0.2 with v2.
fn versioned() -> Helper {
    let h = Helper::new();
    h.write("bar/foo.js", V1);
    h.bit("add bar -i bar/foo");
    h.bit("tag --ver 0.0.1");
    h.write("bar/foo.js", V2);
    h.bit("tag --ver 0.0.2");
    h
}

/// basic usage › should show all source files with headers
#[test]
fn shows_all_source_files_with_headers() {
    let out = basic().bit("cat bar/foo");
    assert!(out.contains("--- foo.js ---"), "{out}");
    assert!(out.contains("return 'v1'"), "{out}");
}

/// basic usage › should show a specific file with --file (raw, no header)
#[test]
fn file_shows_one_file_raw() {
    let out = basic().bit("cat bar/foo --file foo.js");
    assert!(!out.contains("---"), "{out}");
    assert!(out.contains("return 'v1'"), "{out}");
}

/// basic usage › should error when --file references a non-existent file
#[test]
fn file_of_a_missing_file_fails() {
    let h = basic();
    // legacy throws; bitx must fail for the missing file, not for a missing command
    let out = h.fails("cat bar/foo --file nonexistent.js");
    assert!(!out.contains("doesn't have"), "{out}");
}

/// basic usage › should show config with --config
#[test]
fn config_shows_no_files() {
    let out = basic().bit("cat bar/foo --config");
    assert!(!out.contains("--- foo.js ---"), "{out}");
}

/// basic usage › should show both files and config with --all
#[test]
fn all_shows_the_files() {
    let out = basic().bit("cat bar/foo --all");
    assert!(out.contains("--- foo.js ---"), "{out}");
}

/// basic usage › should output valid JSON with --json
#[test]
fn json_has_id_version_and_files() {
    let j = basic().json("cat bar/foo");
    assert!(j.get("id").is_some() && j.get("version").is_some(), "{j}");
    let files = j["files"]
        .as_array()
        .unwrap_or_else(|| panic!("files array: {j}"));
    assert_eq!(files[0]["path"], "foo.js", "{j}");
    assert!(files[0].get("content").is_some(), "{j}");
}

/// versioned component › should show files at a specific historical version
#[test]
fn shows_a_historical_version() {
    let out = versioned().bit("cat bar/foo@0.0.1");
    assert!(out.contains("return 'v1'"), "{out}");
    assert!(!out.contains("return 'v2'"), "{out}");
}

/// versioned component › should show the latest version when no version is specified
#[test]
fn shows_the_latest_version_by_default() {
    let out = versioned().bit("cat bar/foo");
    assert!(out.contains("return 'v2'"), "{out}");
}

/// `cat-object --scope <dir>` reads that scope only: in a workspace whose local scope is gone it doesn't rebuild it
/// (it doesn't load the workspace, as legacy's debug commands don't); a command that loads the workspace does.
#[test]
fn cat_object_of_another_scope_leaves_the_workspace_alone() {
    let h = Helper::with_remote("remote-scope");
    h.write("bar/foo.js", V1);
    h.bit("add bar -i bar/foo");
    h.bit("tag");
    h.bit("export");
    let head = h.json("cat-component remote-scope/bar/foo")["head"]
        .as_str()
        .unwrap()
        .to_string();
    std::fs::remove_dir_all(h.ws.join(".bit")).unwrap();
    let remote = h.root.join("remote-scope");
    let out = h.bit(&format!("cat-object {head} --scope {}", remote.display()));
    assert!(out.contains("bar/foo") || out.contains("foo.js"), "{out}");
    assert!(
        !h.ws.join(".bit").exists(),
        "the workspace's local scope was rebuilt by a command reading another scope"
    );
    h.bit("status");
    assert!(
        h.ws.join(".bit").join("scope.json").is_file(),
        "a command loading the workspace rebuilds its scope"
    );
}
