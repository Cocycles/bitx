//! Rename lanes (e2e/harmony/lanes/rename-lane.e2e.ts): a local lane renamed, a component snapped, switched to main
//! and back: `bit import` doesn't throw (a previous bug left the old name in scope.json's new lanes, so bit assumed the
//! lane was exported).
//! Already covered by lanes.rs `rename_local_lane_switch_to_main_and_back` ("should not show the lane as if it was
//! exported": `.bitmap` `_bit_lane.exported` false).
//! Assertions: exit codes.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;

/// rename local lane, switch to main and then switch back to the lane › bit import should not throw
#[test]
fn import_after_renaming_a_local_lane_and_switching_back() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    h.bit("lane rename new-dev");
    populate_with(&h, R, 1, "", false);
    h.bit("snap -m s1");
    sw(&h, "switch main");
    sw(&h, "switch new-dev");
    h.bit("import");
    assert_eq!(h.bitmap()["_bit_lane"]["exported"], false, "{}", h.bitmap());
}
