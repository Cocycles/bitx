//! `bit move` (e2e/commands/move.e2e.ts): moving a component directory moves the files and updates `.bitmap`'s
//! `rootDir`; a destination starting with the source dir's name works; an imported component moved keeps unmodified;
//! a directory already moved by hand is recorded by `bit move`.
//!
//! Translation notes: "should not recognize the component as modified" is asserted on `status --json`
//! (`modifiedComponents` empty); `moved component` output is asserted as a successful exit plus the new `rootDir`.

use crate::common;

use common::*;
use std::path::Path;

const R: &str = "remote-scope";

/// The workspace files (not node_modules, .bit, .bitmap, workspace config), relative.
fn component_files(ws: &Path) -> Vec<String> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            let rel = p
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if p.is_dir() {
                if !matches!(rel.as_str(), "node_modules" | ".bit" | ".git") {
                    walk(base, &p, out);
                }
            } else if !matches!(
                rel.as_str(),
                ".bitmap"
                    | "workspace.jsonc"
                    | "package.json"
                    | "bit.lock"
                    | "tsconfig.json"
                    | ".gitignore"
                    | "AGENTS.md"
                    | ".mcp.json"
            ) {
                out.push(rel);
            }
        }
    }
    let mut out = Vec::new();
    walk(ws, ws, &mut out);
    out.sort();
    out
}

fn move_a_directory() -> Helper {
    let h = Helper::new();
    for f in ["foo1.js", "foo2.js", "foo1.spec.js"] {
        h.write(&format!("bar/{f}"), "");
    }
    h.bit("add bar -i bar/foo -m bar/foo1.js");
    h.bit("move bar utils");
    h
}

/// move a directory › should move physically the directory
#[test]
fn moving_a_directory_moves_the_files() {
    let h = move_a_directory();
    let files = component_files(&h.ws);
    assert_eq!(files.len(), 3, "{files:?}");
    assert!(files.iter().all(|f| f.starts_with("utils")), "{files:?}");
}

/// move a directory › should update the rootDir of bit.map
#[test]
fn moving_a_directory_updates_the_root_dir() {
    let h = move_a_directory();
    assert_eq!(h.bitmap()["bar/foo"]["rootDir"], "utils");
}

/// when the destination starts with the source dir › should not throw an error saying the path is not a directory
#[test]
fn a_destination_starting_with_the_source_name() {
    let h = Helper::new();
    h.bar_foo();
    h.bit("move bar bar2");
    assert_eq!(h.bitmap()["bar/foo"]["rootDir"], "bar2");
    assert!(h.path("bar2/foo.js").is_file());
}

/// The exporting workspace (owns the case directory) and the importing one.
fn moved_after_import() -> (Helper, Helper) {
    let a = Helper::with_remote(R);
    a.bar_foo();
    a.bit("tag");
    a.bit("export");
    let b = a.another_workspace("ws2", R);
    b.bit(&format!("import {R}/bar/foo --path components/bar"));
    b.bit("move components/bar components/utils");
    (a, b)
}

/// move root directory after import › should move physically the directory
#[test]
fn moving_an_imported_component_moves_its_files() {
    let (_a, h) = moved_after_import();
    let files = component_files(&h.ws);
    assert!(!files.is_empty());
    assert!(
        files.iter().all(|f| f.starts_with("components/utils")),
        "{files:?}"
    );
}

/// move root directory after import › should not recognize the component as modified
#[test]
fn a_moved_imported_component_is_not_modified() {
    let (_a, h) = moved_after_import();
    let s = h.status();
    assert_eq!(s["modifiedComponents"], json!([]), "{s}");
}

/// move directory manually then run bit move › should be able to run bit move with no error
#[test]
fn bit_move_after_moving_the_directory_by_hand() {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag");
    std::fs::rename(h.path("bar"), h.path("baz")).unwrap();
    h.bit("move bar baz");
    assert_eq!(h.bitmap()["bar/foo"]["rootDir"], "baz");
}
