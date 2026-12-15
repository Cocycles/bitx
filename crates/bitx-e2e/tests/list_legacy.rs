//! `bit list` (e2e/commands/list.e2e.ts): `--local-scope` counts only components in the local scope (a new component
//! isn't there, a tagged one is); `-o`/`--outdated` shows each component's local and remote versions.
//!
//! Translation notes: legacy's `list --local-scope --json -o` entries (`localVersion`, `remoteVersion`) are read from
//! bitx's `list --json`, whose entries always carry both (`remoteVersion: "N/A"` for a never-exported component), so
//! no flag is needed there. `--local-scope` keeps legacy's command.

use crate::common;

use common::*;

const R: &str = "remote-scope";

fn entry(list: &Value, id: &str) -> Value {
    list.as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("{id} not listed: {list}"))
}

/// when a component is created but not tagged › should display "found 0 components"
#[test]
fn local_scope_has_no_new_component() {
    let h = Helper::new();
    h.bar_foo();
    let out = h.bit("list --local-scope");
    assert!(out.contains("found 0 components"), "{out}");
}

/// when a component is created and tagged › should display "found 1 components"
#[test]
fn local_scope_has_a_tagged_component() {
    let h = Helper::new();
    h.bar_foo();
    h.bit("tag bar/foo");
    let out = h.bit("list --local-scope");
    assert!(out.contains("found 1 components"), "{out}");
}

/// with --outdated flag › when a remote component has a higher version than the local component › should show that it
/// has a later version in the remote
#[test]
fn a_later_remote_version_is_shown() {
    let a = Helper::with_remote(R);
    a.bar_foo();
    a.bit("tag bar/foo");
    a.bit("export");
    let behind = a.another_workspace("ws2", R);
    behind.bit(&format!("import {R}/bar/foo@0.0.1"));
    let ahead = a.another_workspace("ws3", R);
    ahead.bit(&format!("import {R}/bar/foo@0.0.1"));
    ahead.bit(&format!("tag {R}/bar/foo --unmodified"));
    ahead.bit("export");
    let e = entry(&behind.json("list"), &format!("{R}/bar/foo"));
    assert_eq!(e["remoteVersion"], "0.0.2", "{e}");
    assert_eq!(e["localVersion"], "0.0.1", "{e}");
}

/// with --outdated flag › when a remote component has the same version as the local component › should display the
/// same version for the local and remote
#[test]
fn the_same_remote_version_is_shown() {
    let a = Helper::with_remote(R);
    a.write("bar/baz.js", "");
    a.bit("add bar -i bar/baz");
    a.bit("tag bar/baz");
    a.bit("export");
    let b = a.another_workspace("ws2", R);
    b.bit(&format!("import {R}/bar/baz@0.0.1"));
    let e = entry(&b.json("list"), &format!("{R}/bar/baz"));
    assert_eq!(e["remoteVersion"], e["localVersion"], "{e}");
    assert_eq!(e["localVersion"], "0.0.1", "{e}");
}

/// with --outdated flag › when a component is local only (never exported) › should show that the component does not
/// have a remote version
#[test]
fn a_local_only_component_has_no_remote_version() {
    let h = Helper::new();
    h.write("bar/local.js", "");
    h.bit("add bar -i bar/local");
    h.bit("tag bar/local");
    let e = entry(&h.json("list"), "my-scope/bar/local");
    assert_eq!(e["remoteVersion"], "N/A", "{e}");
}
