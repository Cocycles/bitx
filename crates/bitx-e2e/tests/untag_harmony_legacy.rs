//! Untag on Harmony (legacy e2e/harmony/untag-harmony.e2e.ts): `bit reset --all` when an old version's object is
//! missing from the scope, and resetting several local tags (with and without an exported version below them).
//! Assertions are on state: `status --json`, `.bitmap`, exit codes.
//!
//! Translation notes:
//! - `resetAll()` is `bit reset --all`; `tagAllWithoutBuild` / `tagIncludeUnmodifiedWithoutBuild` are `tag` /
//!   `tag --unmodified` (bitx never builds locally).
//! - `getHashPathOfObject(hash)` + `fs.deleteObject`: removes `.bit/objects/<2>/<38>`.
//! - `expectStatusToBeClean(exclude)`: every legacy `status --json` section empty, except the excluded ones.

use crate::common;
use common::*;

const R: &str = "untag-remote";

fn populate_with(h: &Helper, additional: &str) {
    h.write(
        "comp1/index.js",
        &format!("module.exports = () => 'comp1{additional}';"),
    );
    if !h.bitmap().as_object().unwrap().contains_key("comp1") {
        h.bit("add comp1");
    }
}

fn head(h: &Helper, id: &str) -> String {
    h.json(&format!("cat-component {id}"))["head"]
        .as_str()
        .unwrap()
        .to_string()
}

/// `expectStatusToBeClean(exclude)`.
fn assert_status_clean(h: &Helper, exclude: &[&str]) {
    let s = h.status();
    for k in [
        "newComponents",
        "modifiedComponents",
        "stagedComponents",
        "unavailableOnMain",
        "componentsWithIssues",
        "importPendingComponents",
        "autoTagPendingComponents",
        "invalidComponents",
        "locallySoftRemoved",
        "remotelySoftRemoved",
        "outdatedComponents",
        "mergePendingComponents",
        "componentsDuringMergeState",
        "softTaggedComponents",
        "snappedComponents",
        "localOnly",
        "pendingUpdatesFromMain",
        "updatesFromForked",
        "pendingUpdateDependents",
    ] {
        if exclude.contains(&k) {
            continue;
        }
        assert!(
            s[k].as_array().map_or(true, Vec::is_empty),
            "status.{k} should be empty: {s}"
        );
    }
}

/// when an old version is missing from the scope › should untag successfully with no errors
#[test]
fn reset_when_an_old_version_object_is_missing() {
    let h = Helper::with_remote(R);
    populate_with(&h, "");
    h.bit("tag");
    let v1_head = head(&h, "comp1");
    populate_with(&h, "v2");
    h.bit("tag");
    h.bit("export");
    populate_with(&h, "v3");
    h.bit("tag");
    h.remove(&format!(".bit/objects/{}/{}", &v1_head[..2], &v1_head[2..]));
    h.bit("reset --all");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2");
}

/// untagging multiple versions › should show the component as new only, not as staged nor snapped
#[test]
fn reset_two_local_tags_leaves_a_new_component() {
    let h = Helper::with_remote(R);
    populate_with(&h, "");
    h.bit("tag --unmodified");
    h.bit("tag --unmodified");
    h.bit("reset --all");
    assert_status_clean(&h, &["newComponents"]);
    assert!(h.status()["newComponents"].to_string().contains("comp1"));
}

fn reset_above_exported() -> Helper {
    let h = Helper::with_remote(R);
    populate_with(&h, "");
    h.bit("tag --unmodified");
    h.bit("export");
    h.bit("tag --unmodified");
    h.bit("tag --unmodified");
    h.bit("reset --all");
    h
}

/// untagging multiple versions when the new head is exported › bit status should be clean
#[test]
fn reset_to_the_exported_version_is_clean() {
    let h = reset_above_exported();
    assert_status_clean(&h, &[]);
}

/// untagging multiple versions when the new head is exported › bitmap should show a version, not a hash
#[test]
fn reset_to_the_exported_version_shows_it_in_bitmap() {
    let h = reset_above_exported();
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.1");
}
