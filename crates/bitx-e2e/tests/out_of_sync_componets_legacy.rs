//! Components not synced between the scope and the consumer (e2e/flows/out-of-sync-componets.e2e.ts): `.bitmap` put
//! back to an older state than the local scope (new while the scope has it staged, no components while the scope has
//! them staged, an exported version the local scope lacks).
//!
//! Already covered by status_deps.rs (section "e2e/flows/out-of-sync-componets.e2e.ts"): new component + staged scope
//! (bit tag, bit status, bit export with id), tagged + exported scope (bit tag, bit status), no components + exported
//! scope (bit add), exported components + empty scope (bit tag, bit status), tagged with a version missing from the
//! scope (bit tag, bit status). This file ports the rest.
//!
//! Translation notes: "exported components (1)" is checked on the remote's listing (`bit list <remote> --json`) and on
//! `stagedVersions`; "bit did not update the workspace as the component files are not tracked" is checked as `.bitmap`
//! left without the component. `helper.bitMap.delete() + init --force` writes back the empty `.bitmap` `init` wrote (bitx's `init --bitmap` in an
//! existing workspace doesn't write a missing `.bitmap`).
//! `reInitRemoteScope` deletes the remote's directory and creates the bare scope again. `ComponentsPendingImport` is
//! asserted as the command failing and naming the pending `id@version`. `removeComponentFromRemote` (legacy `bit delete
//! --hard`) in "when the remote component does not exist or does not have this missing version" is replaced by a
//! re-created (empty) remote: the "does not exist" half of that scenario.

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};

const R: &str = "remote-scope";

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for e in fs::read_dir(src).unwrap().flatten() {
        let p = e.path();
        let t = dst.join(e.file_name());
        let ft = e.file_type().unwrap();
        if ft.is_symlink() {
            symlink(fs::read_link(&p).unwrap(), &t).unwrap();
        } else if ft.is_dir() {
            copy_dir(&p, &t);
        } else {
            fs::copy(&p, &t).unwrap();
        }
    }
}

/// `cloneWorkspace`.
fn clone_ws(h: &Helper, name: &str) -> PathBuf {
    let dst = h.root.join(format!("clone-{name}"));
    let _ = fs::remove_dir_all(&dst);
    copy_dir(&h.ws, &dst);
    dst
}

/// `getClonedWorkspace`.
fn restore_ws(h: &Helper, from: &Path) {
    fs::remove_dir_all(&h.ws).unwrap();
    copy_dir(from, &h.ws);
}

/// `reInitRemoteScope`.
fn reinit_remote(h: &Helper) {
    let _ = fs::remove_dir_all(h.root.join(R));
    h.remote(R);
}

/// `listRemoteScopeParsed`: the ids on the remote.
fn remote_ids(h: &Helper) -> Vec<String> {
    h.json(&format!("list {R}"))
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect()
}

fn bar_foo_tagged() -> Helper {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag");
    h
}

fn assert_clean(h: &Helper) {
    let s = h.status();
    for key in [
        "newComponents",
        "modifiedComponents",
        "stagedComponents",
        "componentsWithIssues",
        "invalidComponents",
        "outdatedComponents",
        "pendingUpdatesFromMain",
    ] {
        assert!(s[key].as_array().is_none_or(|a| a.is_empty()), "{key}: {s}");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// consumer with a new component and scope with the same component as staged

fn new_in_bitmap_staged_in_scope() -> (Helper, PathBuf) {
    let h = Helper::with_remote(R);
    h.bar_foo();
    let bitmap = h.read(".bitmap");
    h.bit("tag");
    h.write(".bitmap", &bitmap);
    let oos = clone_ws(&h, "oos");
    (h, oos)
}

/// … › bit export all › should export the component successfully
#[test]
fn new_in_bitmap_staged_in_scope_export_all() {
    let (h, oos) = new_in_bitmap_staged_in_scope();
    restore_ws(&h, &oos);
    reinit_remote(&h);
    h.bit("export");
    assert_eq!(remote_ids(&h), vec![format!("{R}/bar/foo")]);
}

// ---------------------------------------------------------------------------------------------------------------
// consumer with no components and scope with staged components

fn no_components_staged_in_scope() -> (Helper, PathBuf) {
    let h = Helper::with_remote(R);
    let empty = h.read(".bitmap");
    h.bar_foo();
    h.bit("tag");
    // `bitMap.delete() + init --force`: an empty .bitmap, as init writes it
    h.write(".bitmap", &empty);
    let oos = clone_ws(&h, "oos");
    (h, oos)
}

/// … › bit show › should not throw because "bit show" supports showing components from the scope
#[test]
fn no_components_staged_in_scope_show_does_not_throw() {
    let (h, oos) = no_components_staged_in_scope();
    restore_ws(&h, &oos);
    h.bit("show bar/foo");
}

/// … › bit export all › should export the component successfully
#[test]
fn no_components_staged_in_scope_export_all_exports() {
    let (h, _oos) = no_components_staged_in_scope();
    h.bit("export");
    let ids = remote_ids(&h);
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert!(ids[0].contains("bar/foo"), "{ids:?}");
}

/// … › bit export all › should tell the user that no local changes have been made because the components are not
/// tracked (the workspace isn't updated: `.bitmap` still has no bar/foo)
#[test]
fn no_components_staged_in_scope_export_all_leaves_the_workspace() {
    let (h, _oos) = no_components_staged_in_scope();
    h.bit("export");
    let bm = h.bitmap();
    assert!(
        bm.get("bar/foo").is_none() && bm.get(format!("{R}/bar/foo")).is_none(),
        "{bm}"
    );
}

/// … › bit export id › should throw an error saying the component does not exist (MissingBitMapComponent)
#[test]
fn no_components_staged_in_scope_export_id_fails() {
    let (h, oos) = no_components_staged_in_scope();
    restore_ws(&h, &oos);
    reinit_remote(&h);
    h.fails("export bar/foo");
    assert!(remote_ids(&h).is_empty());
}

// ---------------------------------------------------------------------------------------------------------------
// consumer has exported component with a version that not exist in the scope › when the remote component has this
// missing version

fn exported_version_missing_locally() -> Helper {
    let h = bar_foo_tagged();
    h.bit("export");
    let after_v1 = clone_ws(&h, "after-v1");
    h.bit("tag --unmodified --ver 2.0.0");
    h.bit("export");
    let bitmap = h.read(".bitmap");
    restore_ws(&h, &after_v1);
    h.write(".bitmap", &bitmap);
    h
}

/// … › bit status › suggests importing the components. Legacy 2.2.164 lists them as pending import with a warning
/// and exits 0 (`--strict` / `--fail-on-error` decide the exit code), where older versions threw
/// ComponentsPendingImport.
#[test]
fn exported_version_missing_locally_status_suggests_import() {
    let h = exported_version_missing_locally();
    let out = h.bit("status");
    assert!(
        out.contains("bar/foo") && out.contains("2.0.0") && out.contains("bitx import"),
        "{out}"
    );
}

/// … › bit show › should throw an error suggesting to import the components
#[test]
fn exported_version_missing_locally_show_fails() {
    let h = exported_version_missing_locally();
    let out = h.fails("show bar/foo");
    assert!(out.contains(&format!("{R}/bar/foo@2.0.0")), "{out}");
}

/// … › bit tag › should throw an error suggesting to import the components
#[test]
fn exported_version_missing_locally_tag_fails() {
    let h = exported_version_missing_locally();
    let out = h.fails("tag --unmodified");
    assert!(out.contains(&format!("{R}/bar/foo@2.0.0")), "{out}");
}

// ---------------------------------------------------------------------------------------------------------------
// … › when the remote component does not exist or does not have this missing version

fn exported_version_missing_everywhere() -> (Helper, PathBuf) {
    let h = exported_version_missing_locally();
    reinit_remote(&h);
    let oos = clone_ws(&h, "oos");
    (h, oos)
}

/// … › bit status › should sync .bitmap according to the latest version of the scope
#[test]
fn exported_version_missing_everywhere_status_syncs_the_bitmap() {
    let (h, _oos) = exported_version_missing_everywhere();
    h.status();
    assert_clean(&h);
    let bm = h.bitmap();
    assert_eq!(bm["bar/foo"]["version"], "0.0.1", "{bm}");
    assert_eq!(bm["bar/foo"]["scope"], R, "{bm}");
}

/// … › bit tag › should tag the component to the next version of what the scope has
#[test]
fn exported_version_missing_everywhere_tag_goes_to_the_next_version() {
    let (h, oos) = exported_version_missing_everywhere();
    restore_ws(&h, &oos);
    h.bit("tag bar/foo --unmodified --patch");
    assert_eq!(h.listed(&format!("{R}/bar/foo"))["localVersion"], "0.0.2");
    assert_eq!(h.bitmap()["bar/foo"]["version"], "0.0.2");
}
