//! Remove lanes (e2e/harmony/lanes/remove-lanes.e2e.ts): the "removing a remote lane" describe: an exported, unmerged
//! lane isn't removed from the remote without `--force`; with it the remote lane is gone; removing it again is an
//! error (lane not found).
//! Already covered by lanes.rs `remove_local_lanes` (the "switching to a new lane and snapping" describe: the current
//! lane, main, an unmerged lane without --force are refused; --force, the full id, and a merged lane are removed).
//! Note: lanes.rs `lane_remove_remote_deletes_the_remote_lane` pins bitx's own behavior (no --force needed; removing
//! again reports and exits 0), which legacy contradicts; the legacy expectations are asserted here.
//! Assertions are on state: `lane list --remote --json`, exit codes.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;

/// removing a remote lane: lane dev with comp1..comp3 snapped and exported
fn exported_lane() -> Helper {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    populate(&h, 3, "");
    h.bit("snap -m s1");
    h.bit("export");
    h
}

/// … › as an intermediate step, make sure the lane is on the remote
#[test]
fn the_lane_is_on_the_remote() {
    let h = exported_lane();
    assert_eq!(remote_lanes(&h).len(), 1, "{:?}", remote_lanes(&h));
}

/// … › should not remove without --force flag as the lane is not merged
#[test]
fn removing_an_unmerged_remote_lane_without_force_is_refused() {
    let h = exported_lane();
    let out = h.fails(&format!("lane remove {R}/dev --remote --silent"));
    assert!(
        out.contains("unable to remove dev lane, it is not fully merged"),
        "{out}"
    );
    assert_eq!(remote_lanes(&h).len(), 1);
}

/// … › remove with --force flag › should remove successfully; the remote should not have the lane anymore
#[test]
fn removing_a_remote_lane_with_force() {
    let h = exported_lane();
    h.bit(&format!("lane remove {R}/dev --force --remote --silent"));
    assert!(remote_lanes(&h).is_empty(), "{:?}", remote_lanes(&h));
}

/// … › remove with --force flag › removing again after the lane was removed › should indicate that the lane was not
/// found
#[test]
fn removing_a_removed_remote_lane_is_lane_not_found() {
    let h = exported_lane();
    h.bit(&format!("lane remove {R}/dev --force --remote --silent"));
    let out = h.fails(&format!("lane remove {R}/dev --remote --silent --force"));
    assert!(
        out.contains(&format!("lane \"{R}/dev\" was not found in scope \"{R}\"")),
        "{out}"
    );
}
