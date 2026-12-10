//! `bit revert` (legacy e2e/harmony/revert.e2e.ts): replacing a component's files with another version's while
//! keeping its version in `.bitmap` - to a tag, on a modified component, and from a lane to main. Assertions are on
//! the files and `.bitmap`.
//!
//! Translation notes:
//! - `helper.command.revert(pattern, to, '-x')`: `bit revert <pattern> <to> -x`; legacy's `'"**"'` is the
//!   pattern `**` (the harness's argument split drops the quotes as a shell would).
//! - `cloneWorkspace` / `getClonedWorkspace`: a fresh fixture per case.

use crate::common;
use common::*;

const R: &str = "revert-remote";

/// `populateComponents(count, _, additional)`: comp1 → … compN by package name.
fn populate_with(h: &Helper, count: usize, additional: &str) {
    for i in 1..=count {
        let body = if i == count {
            format!("module.exports = () => 'comp{i}{additional}';")
        } else {
            let next = i + 1;
            format!("const comp{next} = require('@{R}/comp{next}');\nmodule.exports = () => 'comp{i}{additional} and ' + comp{next}();")
        };
        h.write(&format!("comp{i}/index.js"), &body);
    }
    if !h.bitmap().as_object().unwrap().contains_key("comp1") {
        for i in 1..=count {
            h.bit(&format!("add comp{i}"));
        }
    }
}

/// basic revert: comp1 tagged 0.0.1 and 0.0.2 (`version2`).
fn two_tags() -> Helper {
    let h = Helper::with_remote(R);
    populate_with(&h, 1, "");
    h.bit("tag");
    populate_with(&h, 1, "version2");
    h.bit("tag");
    h
}

/// basic revert › should change the code to the specified version
#[test]
fn revert_changes_the_code() {
    let h = two_tags();
    h.bit("revert comp1 0.0.1 -x");
    assert!(!h.read("comp1/index.js").contains("version2"));
}

/// basic revert › should keep the version in .bitmap intact
#[test]
fn revert_keeps_the_bitmap_version() {
    let h = two_tags();
    h.bit("revert comp1 0.0.1 -x");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2");
}

/// basic revert › when the component is modified › should still change the code to the specified version
#[test]
fn revert_a_modified_component() {
    let h = two_tags();
    populate_with(&h, 1, "version3");
    h.bit("revert comp1 0.0.1 -x");
    let content = h.read("comp1/index.js");
    assert!(!content.contains("version2"), "{content}");
    assert!(!content.contains("version3"), "{content}");
}

/// revert from lane to main: comp1, comp2 tagged and exported on main, snapped (`version2`) and exported on lane-a,
/// then `revert "**" main`.
fn lane_reverted_to_main() -> Helper {
    let h = Helper::with_remote(R);
    populate_with(&h, 2, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create lane-a");
    populate_with(&h, 2, "version2");
    h.bit("snap");
    h.bit("export");
    h.bit("revert \"**\" main");
    h
}

/// revert from lane to main › should change the code according to main
#[test]
fn revert_lane_to_main_changes_the_code() {
    let h = lane_reverted_to_main();
    assert!(!h.read("comp1/index.js").contains("version2"));
    assert!(!h.read("comp2/index.js").contains("version2"));
}

/// revert from lane to main › should keep the versions intact
#[test]
fn revert_lane_to_main_keeps_the_versions() {
    let h = lane_reverted_to_main();
    let bm = h.bitmap();
    assert_ne!(bm["comp1"]["version"], "0.0.1");
    assert_ne!(bm["comp2"]["version"], "0.0.1");
}
