//! Components out of sync between the local scope and `.bitmap` (e2e/harmony/out-of-sync-components-harmony.e2e.ts):
//! a `.bitmap` that says "new" for a component the scope has as exported, a `.bitmap` with versions the (re-created)
//! scope doesn't have, a lane whose local scope was wiped. Assertions are on state: `.bitmap`, `status`/`show`/
//! `cat-component` JSON, exit codes. Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Translation notes: `mimicGitCloneLocalProjectHarmony` (remove `.bit` and every `node_modules`, then `bit init`) and
//! `fs.deletePath('.bit') + init` are done the same way; `addRemoteScope` reconnects the remote. `bit tag … --patch`
//! printing "0.0.2" is checked as the version the component gets; `bit show` not printing "0.0.1" is checked on
//! `show --json`.
//!
//! Skipped: consumer with a tagged component and scope with no components › bit build › should build the component
//! successfully (legacy builds in capsules).

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const R: &str = "remote-scope";

/// Wait for bitx's detached background work (refresh-heads, __complete-fetch) so a snapshot doesn't race it.
fn settle() {
    settle_all();
}

/// A copy of the workspace (`cloneWorkspace`), restorable with `restore`.
fn snapshot(h: &Helper, name: &str) -> PathBuf {
    settle();
    let dst = h.root.join(format!("snapshot-{name}"));
    let _ = fs::remove_dir_all(&dst);
    let ok = Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(&h.ws)
        .arg(&dst)
        .status()
        .unwrap()
        .success();
    assert!(ok, "cp -a {}", h.ws.display());
    dst
}

/// Put back a workspace copy taken by `snapshot` (`getClonedWorkspace`).
fn restore(h: &Helper, snap: &PathBuf) {
    settle();
    fs::remove_dir_all(&h.ws).unwrap();
    let ok = Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(snap)
        .arg(&h.ws)
        .status()
        .unwrap()
        .success();
    assert!(ok, "cp -a {}", snap.display());
}

/// Every `node_modules` directory under `dir`.
fn remove_node_modules(dir: &std::path::Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() && !p.is_symlink() {
            if e.file_name() == "node_modules" {
                fs::remove_dir_all(&p).unwrap();
            } else {
                remove_node_modules(&p);
            }
        }
    }
}

/// `fs.deletePath('.bit')` + `init`.
fn wipe_scope_and_init(h: &Helper) {
    settle();
    h.remove(".bit");
    h.bit("init");
}

/// `expectStatusToBeClean()`: every `status --json` section empty, except componentsWithIssues and the lane ids.
fn assert_status_clean(h: &Helper) {
    let s = h.status();
    for (k, v) in s.as_object().unwrap() {
        if ["componentsWithIssues", "currentLaneId", "forkedLaneId"].contains(&k.as_str()) {
            continue;
        }
        if let Some(a) = v.as_array() {
            assert!(a.is_empty(), "status.{k} should be empty: {s}");
        }
    }
}

// ---------------------------------------------------------------- new in .bitmap, exported in the scope

/// bar/foo tagged and exported; the scope is re-created (git clone) and imported; then the pre-tag `.bitmap` (bar/foo
/// as new) is written back.
fn new_in_bitmap_exported_in_scope() -> (Helper, PathBuf) {
    let h = Helper::with_remote(R);
    h.bar_foo();
    let bitmap = h.read(".bitmap");
    h.bit("tag");
    h.bit("export");
    settle();
    h.remove(".bit");
    remove_node_modules(&h.ws);
    h.bit("init");
    h.remote(R);
    h.bit("import");
    h.write(".bitmap", &bitmap);
    let snap = snapshot(&h, "out-of-sync");
    (h, snap)
}

/// components that are not synced between the scope and the consumer › consumer with a new component and scope with
/// the same component as exported with defaultScope configured › bit tag › should tag the component to the next
/// version of what the scope has
#[test]
fn new_in_bitmap_tag_goes_to_the_next_version() {
    let (h, _) = new_in_bitmap_exported_in_scope();
    h.bit("tag bar/foo --unmodified --patch");
    assert_eq!(h.bitmap()["bar/foo"]["version"], "0.0.2", "{}", h.bitmap());
    let c = h.json("cat-component bar/foo");
    assert!(
        c["versions"].get("0.0.2").is_some() && c["versions"].get("0.0.1").is_some(),
        "{c}"
    );
}

/// components that are not synced between the scope and the consumer › consumer with a new component and scope with
/// the same component as exported with defaultScope configured › bit status › should sync .bitmap according to the
/// scope
#[test]
fn new_in_bitmap_status_syncs_the_bitmap() {
    let (h, snap) = new_in_bitmap_exported_in_scope();
    restore(&h, &snap);
    h.bit("status");
    assert_status_clean(&h);
    let b = h.bitmap();
    assert_eq!(b["bar/foo"]["version"], "0.0.1", "{b}");
    assert_eq!(b["bar/foo"]["scope"], R, "{b}");
}

// ---------------------------------------------------------------- tagged in .bitmap, the scope is empty

/// bar/foo tagged (never exported); `.bit` deleted and re-initialized.
fn tagged_in_bitmap_empty_scope() -> Helper {
    let h = Helper::new_with_scope(R);
    h.bar_foo();
    h.bit("tag");
    wipe_scope_and_init(&h);
    h
}

/// components that are not synced between the scope and the consumer › consumer with a tagged component and scope
/// with no components › bit status › should show the component as new
#[test]
fn tagged_in_bitmap_status_shows_new() {
    let h = tagged_in_bitmap_empty_scope();
    let new = h.status()["newComponents"].clone();
    assert!(
        new.as_array()
            .unwrap()
            .iter()
            .any(|i| i.as_str().is_some_and(|s| s.ends_with("bar/foo"))),
        "{new}"
    );
    let b = h.bitmap();
    assert!(b.get("bar/foo").is_some(), "{b}");
    assert!(b.get("bar/foo@0.0.1").is_none(), "{b}");
}

/// components that are not synced between the scope and the consumer › consumer with a tagged component and scope
/// with no components › bit show › should not show the component with the version
#[test]
fn tagged_in_bitmap_show_has_no_version() {
    let h = tagged_in_bitmap_empty_scope();
    let show = h.json("show bar/foo");
    assert!(!show.to_string().contains("0.0.1"), "{show}");
}

// ---------------------------------------------------------------- tagged and exported in .bitmap, the scope is empty

/// comp1 tagged (0.0.1) and exported, tagged again (0.0.2, local); `.bit` deleted, re-initialized, remote added.
fn exported_in_bitmap_empty_scope() -> Helper {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
    h.bit("tag");
    h.bit("export");
    h.bit("tag --unmodified");
    wipe_scope_and_init(&h);
    h.remote(R);
    h
}

/// components that are not synced between the scope and the consumer › consumer with a tagged exported component and
/// scope with no components › bit import should not throw
#[test]
fn exported_in_bitmap_import_does_not_throw() {
    let h = exported_in_bitmap_empty_scope();
    h.bit("import");
}

/// components that are not synced between the scope and the consumer › consumer with a tagged exported component and
/// scope with no components › bit import followed by bit status should sync .bitmap
#[test]
fn exported_in_bitmap_import_then_status_syncs_the_bitmap() {
    let h = exported_in_bitmap_empty_scope();
    h.bit("import");
    h.bit("status");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.1", "{}", h.bitmap());
}

// ---------------------------------------------------------------- new lane got deleted

/// components that are not synced between the scope and the consumer › new lane got deleted › should recrate the lane
#[test]
fn deleted_new_lane_is_recreated() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
    h.bit("lane create dev");
    h.bit("snap");
    wipe_scope_and_init(&h);
    h.remote(R);
    h.bit("lane show dev");
}
