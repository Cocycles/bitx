//! `bit eject` (e2e/harmony/eject-harmony.e2e.ts): replacing exported workspace components by their packages - the
//! default eject and `--keep-files`. Assertions are on state: `.bitmap`, the workspace files, `status --json`, the
//! local scope's model objects (`cat-component`), exit codes.
//!
//! Translation notes:
//! - Legacy's whole describe runs against its private Verdaccio registry (`NpmCiRegistry`): the tag publishes the
//!   components' packages there and eject installs `@<owner>/<scope>.comp1` from it. Here the remote is a bare
//!   `file://` scope and nothing is published, so installing the package can't succeed (bitx then refuses the eject
//!   with nothing changed, as legacy's rollback-first ejector does). The cases about what eject does to the workspace
//!   (files, `.bitmap`, status, scope objects) are ported with `eject -x` (`--skip-dependency-installation`, legacy's
//!   flag too: it skips only the install step - see `ComponentsEjector.installPackages`).
//! - "should indicate that the eject was successful" (console message `successEjectMessage`) is the eject's exit code
//!   plus the component gone from `.bitmap`.
//! - `cloneWorkspace`/`getClonedWorkspace` (to eject again with `--keep-files`): each case builds its own setup.
//!
//! Skipped (need the package installed from Verdaccio):
//! - eject with the default options › should save the component in workspace.jsonc (the install adds the policy).
//! - eject with the default options › should have the component files as a package (in node_modules).

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

/// `setWorkspaceWithRemoteScope` + `populateComponents(3)` + `tagAllComponents` + `export`.
fn exported_three() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("tag");
    h.bit("export");
    h
}

/// Every non-empty section of `status --json` that `expectStatusToBeClean` checks, and the issues.
fn assert_clean(status: &Value) {
    for key in [
        "newComponents",
        "modifiedComponents",
        "stagedComponents",
        "importPendingComponents",
        "autoTagPendingComponents",
        "invalidComponents",
        "outdatedComponents",
        "mergePendingComponents",
        "locallySoftRemoved",
        "remotelySoftRemoved",
        "componentsDuringMergeState",
        "softTaggedComponents",
        "snappedComponents",
        "componentsWithIssues",
    ] {
        assert!(
            status[key].as_array().map_or(true, Vec::is_empty),
            "{key} not empty: {status}"
        );
    }
}

/// eject command on Harmony › eject components with dependencies after export › eject with the default options ›
/// should indicate that the eject was successful.
#[test]
fn default_eject_succeeds() {
    let h = exported_three();
    let r = h.run("eject comp1 -x");
    assert!(r.ok, "eject failed:\n{}", r.out);
    assert!(
        h.bitmap().get("comp1").is_none(),
        "comp1 still in .bitmap: {}",
        h.bitmap()
    );
}

/// … › eject with the default options › should delete the original component files from the file-system.
#[test]
fn default_eject_deletes_the_component_files() {
    let h = exported_three();
    h.bit("eject comp1 -x");
    assert!(!h.path("comp1").exists(), "comp1 dir still exists");
    assert!(h.path("comp2/index.js").is_file() && h.path("comp3/index.js").is_file());
}

/// … › eject with the default options › should delete the component from bit.map.
#[test]
fn default_eject_removes_the_component_from_the_bitmap() {
    let h = exported_three();
    h.bit("eject comp1 -x");
    let bitmap = h.bitmap();
    assert!(
        bitmap.get("comp1").is_none(),
        "comp1 still in .bitmap: {bitmap}"
    );
    assert!(
        bitmap.get("comp2").is_some() && bitmap.get("comp3").is_some(),
        "{bitmap}"
    );
}

/// … › eject with the default options › bit status should show a clean state.
#[test]
fn default_eject_leaves_a_clean_status() {
    let h = exported_three();
    h.bit("eject comp1 -x");
    assert_clean(&h.status());
}

/// … › eject with the default options › should not delete the objects from the scope.
#[test]
fn default_eject_keeps_the_scope_objects() {
    let h = exported_three();
    h.bit("eject comp1 -x");
    let comp = h.json(&format!("cat-component {R}/comp1"));
    assert!(
        comp["versions"]["0.0.1"].is_string(),
        "comp1's model lost its version: {comp}"
    );
}

/// … › eject with --keep-files flag › should keep the original component files from the file-system intact.
#[test]
fn eject_keep_files_keeps_the_component_files() {
    let h = exported_three();
    let before = h.read("comp1/index.js");
    h.bit("eject comp1 --keep-files -x");
    assert!(h.path("comp1").is_dir(), "comp1 dir removed");
    assert_eq!(h.read("comp1/index.js"), before);
    assert!(
        h.bitmap().get("comp1").is_none(),
        "comp1 still in .bitmap: {}",
        h.bitmap()
    );
}
