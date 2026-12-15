//! The current lane has a component removed, merging a lane that has it with a different history
//! (e2e/harmony/lanes/unrelated-and-removed.e2e.ts): lane-a and lane-b each created comp1 (unrelated histories);
//! lane-b soft-deleted it; merging lane-a into lane-b with `--resolve-unrelated` defaults to "theirs" (the current side
//! is removed): lane-a's files, the parents from lane-a and lane-b's head recorded as `unrelated`.
//! (The mirror image without the removal is in merge_lanes_unrelated_legacy.rs.)
//! Assertions are on state: files, `cat-component comp1@latest`.
//!
//! Translation notes: `softRemoveOnLane('comp1')` is `delete comp1 --silent --lane`. `populateComponents(1, false,
//! 'lane-a')` writes comp1 as `comp1lane-a`. `reInitWorkspace()` is a new workspace of the case. The merged file is
//! read at `<remote>/comp1/index.js` (the default directory of a component the workspace doesn't have).

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;

struct Fixture {
    /// the first workspace: it owns the case directory
    _a: Helper,
    h: Helper,
    head_on_lane_a: String,
    head_on_lane_b: String,
}

fn fixture() -> Fixture {
    let a = Helper::with_remote(R);
    a.bit("lane create lane-a");
    populate_with(&a, R, 1, "lane-a", false);
    a.bit("snap -m s1");
    a.bit("export");
    let head_on_lane_a = head_of_lane(&a, "lane-a", "comp1");

    let h = fresh(&a, "ws2");
    h.bit("lane create lane-b");
    populate_with(&h, R, 1, "lane-b", false);
    h.bit("snap -m s1");
    h.bit("export");
    h.bit("delete comp1 --silent --lane");
    h.bit("snap -m s2");
    h.bit("export");
    let head_on_lane_b = head_of_lane(&h, "lane-b", "comp1");
    sw(&h, &format!("lane merge {R}/lane-a --resolve-unrelated -x"));
    Fixture {
        _a: a,
        h,
        head_on_lane_a,
        head_on_lane_b,
    }
}

/// should get the file content according to their
#[test]
fn the_files_are_theirs() {
    let f = fixture();
    let content = f.h.read(&format!("{R}/comp1/index.js"));
    assert!(content.contains("lane-a"), "{content}");
    assert!(!content.contains("lane-b"), "{content}");
}

/// should populate the unrelated property from the current head and the parents from the other lane
#[test]
fn unrelated_is_the_current_head_and_parents_are_the_other_lane() {
    let f = fixture();
    let v = cat(&f.h, "comp1@latest");
    assert_eq!(v["unrelated"]["head"], f.head_on_lane_b.as_str(), "{v}");
    assert_eq!(v["unrelated"]["laneId"]["name"], "lane-b", "{v}");
    assert_eq!(v["parents"][0], f.head_on_lane_a.as_str(), "{v}");
}
