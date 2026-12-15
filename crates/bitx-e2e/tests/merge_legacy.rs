//! Merge functionality (e2e/functionalities/merge.e2e.ts): re-exporting/importing a version another workspace already
//! exported (a merge conflict on export and on import), and `bit import --merge[=manual|theirs|ours]` of a modified
//! component (conflicts, strategies, a merge without conflicts, a dependency's local changes kept).
//!
//! Already covered by `status_deps.rs::re_exporting_an_existing_version_fails` (the export fails, the staged version
//! is kept). This file ports every `it`, with the error's content for the export case.
//!
//! Translation notes:
//! - `MergeConflictOnRemote(ids and versions)` / `MergeConflict(id, versions)` are asserted on what the error names
//!   (the conflicting ids) and on the state left behind, not on its wording.
//! - `cloneWorkspace` / `getClonedWorkspace` copy and restore the workspace directory.
//! - `fixtures.isType`, `isTypeV2`, `isTypeV3` are legacy's fixture strings. `populateComponents(2)` is the harness's
//!   `populate_in` (package-name requires).
//! - `statusComponentIsModified` and "modified components" in `bit status` are `status --json`'s `modifiedComponents`.

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";
const IS_TYPE: &str = "module.exports = function isType() { return 'got is-type'; };";
const IS_TYPE_V2: &str = "module.exports = function isType() { return 'got is-type v2'; };";
const IS_TYPE_V3: &str = "module.exports = function isType() { return 'got is-type v3'; };";

fn copy_dir(src: &Path, dst: &Path) {
    let _ = fs::remove_dir_all(dst);
    assert!(Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(src)
        .arg(dst)
        .status()
        .unwrap()
        .success());
}

fn clone_ws(h: &Helper, name: &str) -> PathBuf {
    let dst = h.root.join(format!("clone-{name}"));
    copy_dir(&h.ws, &dst);
    dst
}

fn restore_ws(h: &Helper, from: &Path) {
    fs::remove_dir_all(&h.ws).unwrap();
    copy_dir(from, &h.ws);
}

fn is_modified(h: &Helper, id: &str) -> bool {
    let st = h.status();
    st["modifiedComponents"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| {
            let s = c
                .as_str()
                .map(str::to_string)
                .or_else(|| c["id"].as_str().map(str::to_string))
                .unwrap_or_default();
            s == id || s.starts_with(&format!("{id}@"))
        })
}

fn bitmap_version(h: &Helper, key: &str) -> String {
    h.bitmap()[key]["version"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

// ------------------------------------------------------------------------------------------------------------------
// re-exporting/importing an existing version

/// (before): bar/foo and bar2/foo2 exported at 0.0.1; a second workspace imports both, exports 0.0.2 of both, then
/// goes back to its copy from before that export and tags a different 0.0.2 of both.
fn diverged_0_0_2() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag bar/foo");
    h.write("bar2/foo2.js", "");
    h.bit("add bar2 -i bar2/foo2");
    h.bit("tag bar2/foo2");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/bar/foo -x"));
    b.bit(&format!("import {R}/bar2/foo2 -x"));
    let with_v1 = clone_ws(&b, "v1");
    b.bit("tag bar/foo --unmodified");
    b.bit("tag bar2/foo2 --unmodified");
    b.bit("export");
    restore_ws(&b, &with_v1);
    b.bit("tag bar/foo --unmodified");
    b.bit("tag bar2/foo2 --unmodified");
    (h, b)
}

/// re-exporting/importing an existing version › should throw MergeConflictOnRemote error when exporting the component
#[test]
fn exporting_an_existing_version_is_a_merge_conflict_on_remote() {
    let (_h, b) = diverged_0_0_2();
    let out = b.fails("export");
    assert!(out.contains(&format!("{R}/bar/foo")), "{out}");
    assert!(out.contains(&format!("{R}/bar2/foo2")), "{out}");
    assert_eq!(b.listed(&format!("{R}/bar/foo"))["stagedVersions"], 1);
    assert_eq!(b.listed(&format!("{R}/bar2/foo2"))["stagedVersions"], 1);
}

/// re-exporting/importing an existing version › should throw MergeConflict error when importing the component
#[test]
fn importing_an_existing_version_is_a_merge_conflict() {
    let (_h, b) = diverged_0_0_2();
    let out = b.fails(&format!("import {R}/bar/foo -x"));
    assert!(out.contains(&format!("{R}/bar/foo")), "{out}");
    assert!(
        !out.contains("unhandled rejection") && !out.contains("panicked"),
        "{out}"
    );
    assert_eq!(bitmap_version(&b, "bar/foo"), "0.0.2");
    assert_eq!(
        b.listed(&format!("{R}/bar/foo"))["stagedVersions"],
        1,
        "the local 0.0.2 is kept"
    );
}

// ------------------------------------------------------------------------------------------------------------------
// importing a component with --merge flag

/// (before): comp1 -> comp2 (comp2 with is-type.js) tagged 0.0.1, is-type.js changed and tagged 0.0.2, exported; a
/// fresh workspace (also returned: `beforeImport`) imports comp2@0.0.1 into components/comp2.
fn merge_flag() -> (Helper, Helper, PathBuf) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.write("comp2/is-type.js", IS_TYPE);
    h.bit("tag");
    h.write("comp2/is-type.js", IS_TYPE_V2);
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    let before_import = clone_ws(&b, "before-import");
    b.bit(&format!(
        "import {R}/comp2@0.0.1 --path components/comp2 -x"
    ));
    (h, b, before_import)
}

/// importing a component with --merge flag › using invalid value for merge flag › should throw an error
#[test]
fn an_invalid_merge_strategy_fails() {
    let (_h, b, _) = merge_flag();
    let out = b.fails("import comp2 --merge=invalid");
    assert!(
        out.contains("merge")
            && out.contains("theirs")
            && out.contains("ours")
            && out.contains("manual"),
        "{out}"
    );
}

/// modifying the component so it will get conflict upon importing (before): components/comp2/is-type.js = v3.
fn conflicting() -> (Helper, Helper, PathBuf) {
    let (h, b, before_import) = merge_flag();
    b.write("components/comp2/is-type.js", IS_TYPE_V3);
    (h, b, before_import)
}

/// `import comp2 --merge=<strategy>` from the conflicting state: the output and is-type.js.
fn import_merge(b: &Helper, strategy: &str) -> (String, String) {
    let out = b.bit(&format!("import {R}/comp2 --merge={strategy} -x"));
    (out, b.read("components/comp2/is-type.js"))
}

/// importing a component with --merge flag › modifying the component so it will get conflict upon importing › merge
/// with strategy=manual › should indicate that there were files with conflicts
#[test]
fn manual_merge_reports_conflicts() {
    let (_h, b, _) = conflicting();
    let (out, _) = import_merge(&b, "manual");
    assert!(out.contains("conflicts"), "{out}");
}

/// importing a component with --merge flag › modifying the component so it will get conflict upon importing › merge
/// with strategy=manual › should rewrite the file with the conflicts segments labeled according to the versions
#[test]
fn manual_merge_writes_labeled_conflict_markers() {
    let (_h, b, _) = conflicting();
    let (_, file) = import_merge(&b, "manual");
    assert!(file.contains("<<<<<<< 0.0.1 modified"), "{file}");
    assert!(file.contains("======="), "{file}");
    assert!(file.contains(">>>>>>> 0.0.2"), "{file}");
}

/// importing a component with --merge flag › modifying the component so it will get conflict upon importing › merge
/// with strategy=manual › should show the component as modified and update bitmap with the imported version
#[test]
fn manual_merge_is_modified_at_the_imported_version() {
    let (_h, b, _) = conflicting();
    import_merge(&b, "manual");
    assert!(is_modified(&b, &format!("{R}/comp2")));
    assert_eq!(bitmap_version(&b, "comp2"), "0.0.2");
}

/// importing a component with --merge flag › modifying the component so it will get conflict upon importing › merge
/// with strategy=theirs › should not indicate that there were files with conflicts
#[test]
fn theirs_merge_reports_no_conflicts() {
    let (_h, b, _) = conflicting();
    let (out, _) = import_merge(&b, "theirs");
    assert!(!out.contains("conflicts"), "{out}");
}

/// importing a component with --merge flag › modifying the component so it will get conflict upon importing › merge
/// with strategy=theirs › should rewrite the file according to the imported version
#[test]
fn theirs_merge_writes_the_imported_version() {
    let (_h, b, _) = conflicting();
    let (_, file) = import_merge(&b, "theirs");
    assert!(file.contains(IS_TYPE_V2), "{file}");
}

/// importing a component with --merge flag › modifying the component so it will get conflict upon importing › merge
/// with strategy=theirs › should not show the component as modified and update bitmap with the imported version
#[test]
fn theirs_merge_is_not_modified_at_the_imported_version() {
    let (_h, b, _) = conflicting();
    import_merge(&b, "theirs");
    assert!(!is_modified(&b, &format!("{R}/comp2")));
    assert_eq!(bitmap_version(&b, "comp2"), "0.0.2");
}

/// importing a component with --merge flag › modifying the component so it will get conflict upon importing › merge
/// with strategy=ours › should not indicate that there were files with conflicts
#[test]
fn ours_merge_reports_no_conflicts() {
    let (_h, b, _) = conflicting();
    let (out, _) = import_merge(&b, "ours");
    assert!(!out.contains("conflicts"), "{out}");
}

/// importing a component with --merge flag › modifying the component so it will get conflict upon importing › merge
/// with strategy=ours › should leave the modified file intact
#[test]
fn ours_merge_keeps_the_modified_file() {
    let (_h, b, _) = conflicting();
    let (_, file) = import_merge(&b, "ours");
    assert!(file.contains(IS_TYPE_V3), "{file}");
}

/// importing a component with --merge flag › modifying the component so it will get conflict upon importing › merge
/// with strategy=ours › should show the component as modified
#[test]
fn ours_merge_is_modified() {
    let (_h, b, _) = conflicting();
    import_merge(&b, "ours");
    assert!(is_modified(&b, &format!("{R}/comp2")));
}

/// importing a component with --merge flag › modifying the component so it will get conflict upon importing › merge
/// with strategy=ours › should update bitmap with the imported version
#[test]
fn ours_merge_updates_the_bitmap_version() {
    let (_h, b, _) = conflicting();
    import_merge(&b, "ours");
    assert_eq!(bitmap_version(&b, "comp2"), "0.0.2");
}

/// modifying the component to be the same as the imported component (before): mocha runs it after the conflict
/// describes, so the workspace is where `--merge=ours` left it; is-type.js is then written as v2 and `import comp2
/// --merge=manual` runs.
fn same_as_imported() -> (Helper, Helper, String, String) {
    let (h, b, _) = conflicting();
    import_merge(&b, "ours");
    b.write("components/comp2/is-type.js", IS_TYPE_V2);
    let (out, file) = import_merge(&b, "manual");
    (h, b, out, file)
}

/// importing a component with --merge flag › modifying the component to be the same as the imported component ›
/// merge with strategy=manual › should not indicate that there were files with conflicts
#[test]
fn same_content_merge_reports_no_conflicts() {
    let (_h, _b, out, _) = same_as_imported();
    assert!(!out.contains("conflicts"), "{out}");
}

/// importing a component with --merge flag › modifying the component to be the same as the imported component ›
/// merge with strategy=manual › should rewrite the file according to both the imported version and modified version
#[test]
fn same_content_merge_writes_the_shared_content() {
    let (_h, _b, _, file) = same_as_imported();
    assert!(file.contains(IS_TYPE_V2), "{file}");
}

/// importing a component with --merge flag › modifying the component to be the same as the imported component ›
/// merge with strategy=manual › should not show the component as modified
#[test]
fn same_content_merge_is_not_modified() {
    let (_h, b, _, _) = same_as_imported();
    assert!(!is_modified(&b, &format!("{R}/comp2")));
}

/// importing a component with --merge flag › modifying the dependency then import --merge of the dependent › should
/// not remove the dependency changes
#[test]
fn import_merge_of_a_dependent_keeps_the_dependency_changes() {
    let (_h, b, before_import) = merge_flag();
    restore_ws(&b, &before_import);
    b.bit(&format!("import {R}/comp2 --path components/comp2 -x"));
    b.bit(&format!("import {R}/comp1 --path components/comp1 -x"));
    b.write("components/comp2/is-type.js", IS_TYPE_V3);
    assert!(is_modified(&b, &format!("{R}/comp2")));
    b.bit(&format!("import {R}/comp1 --merge -x"));
    assert_eq!(b.read("components/comp2/is-type.js"), IS_TYPE_V3);
    assert!(is_modified(&b, &format!("{R}/comp2")));
}
