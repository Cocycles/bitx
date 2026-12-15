//! `bit import` with no ids (e2e/commands/import-all.e2e.ts): a workspace whose .bitmap lists exported (or only
//! tagged) components, without their objects. export_import.rs names this suite in its header but has no case of it.
//!
//! Translation notes: `importAllComponents(true)` is `bit import --merge`; `importAllComponents()` is `bit import`.
//! "should display a successful message" / "not unable to import" are asserted as the command succeeding and the
//! component's local change kept; "show them as modified" through `status --json`.

use crate::common;

use common::*;

const R: &str = "remote-scope";

const FOO_V2: &str = "module.exports = function foo() { return 'got foo v2'; };";

/// bar/foo tagged (and exported when `export`); then a fresh workspace with the same .bitmap.
fn bitmap_only(export: bool) -> (Helper, Helper) {
    let a = Helper::with_remote(R);
    a.bar_foo();
    a.bit("tag");
    if export {
        a.bit("export bar/foo");
    }
    let bitmap = a.read(".bitmap");
    let b = a.another_workspace("ws2", R);
    b.write(".bitmap", &bitmap);
    (a, b)
}

/// `with components in bit.map when they are modified locally`.
fn modified_locally() -> (Helper, Helper) {
    let (a, b) = bitmap_only(true);
    b.bit("checkout reset --all");
    b.write("bar/foo.js", FOO_V2);
    (a, b)
}

#[test]
fn import_merge_with_no_ids_suggests_checkout_reset() {
    let (_a, b) = bitmap_only(true);
    let out = b.fails("import --merge");
    assert!(out.contains("checkout reset"), "{out}");
}

#[test]
fn import_of_modified_components_does_not_warn() {
    let (_a, b) = modified_locally();
    let out = b.bit("import");
    assert!(!out.contains("unable to import"), "{out}");
    assert_eq!(b.read("bar/foo.js"), FOO_V2);
}

#[test]
fn import_of_modified_components_succeeds() {
    let (_a, b) = modified_locally();
    b.bit("import");
    assert_eq!(b.bitmap()["bar/foo"]["version"], "0.0.1");
    assert_eq!(b.read("bar/foo.js"), FOO_V2);
}

#[test]
fn import_override_with_no_ids_suggests_checkout_reset() {
    let (_a, b) = modified_locally();
    let out = b.fails("import --override");
    assert!(out.contains("checkout reset"), "{out}");
}

#[test]
fn import_merge_manual_succeeds() {
    let (_a, b) = modified_locally();
    b.bit(&format!("import {R}/bar/foo --merge=manual"));
}

#[test]
fn import_merge_manual_leaves_them_modified() {
    let (_a, b) = modified_locally();
    b.bit(&format!("import {R}/bar/foo --merge=manual"));
    let s = b.status();
    assert!(
        s["modifiedComponents"].to_string().contains("bar/foo"),
        "{s}"
    );
}

#[test]
fn import_merge_manual_after_a_local_tag_succeeds() {
    let (_a, b) = modified_locally();
    b.bit("tag");
    b.bit(&format!("import {R}/bar/foo --merge=manual"));
}

/// .bitmap behind the remote head (pulled from git before the remote's latest tag): the Version the workspace is
/// on comes too, not only the head's (legacy imports the .bitmap ids with their versions)
#[test]
fn import_fetches_the_bitmap_version_when_behind_the_remote_head() {
    let a = Helper::with_remote(R);
    a.bar_foo();
    a.bit("tag");
    a.bit("export bar/foo");
    let bitmap = a.read(".bitmap");
    let foo_v1 = a.read("bar/foo.js");
    a.write("bar/foo.js", FOO_V2);
    a.bit("tag");
    a.bit("export bar/foo");
    let b = a.another_workspace("ws2", R);
    b.write(".bitmap", &bitmap);
    b.write("bar/foo.js", &foo_v1);
    b.bit("import");
    let s = b.status();
    assert!(
        s["importPendingComponents"]
            .as_array()
            .is_some_and(|a| a.is_empty()),
        "{s}"
    );
}

/// Legacy's case passes when the import doesn't throw, or throws "nothing to import".
#[test]
fn import_does_not_try_an_unexported_component() {
    let (_a, b) = bitmap_only(false);
    let r = b.run("import --merge");
    assert!(r.ok || r.out.contains("nothing to import"), "{}", r.out);
}
