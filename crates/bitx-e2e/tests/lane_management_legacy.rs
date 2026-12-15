//! Lane management (e2e/harmony/lanes/lane-management.e2e.ts): renaming an exported lane that was created with an
//! alias (`lane create dev --alias d`): renamed locally, the current lane, `.bitmap`, and on the remote only by the
//! next export.
//! Already covered elsewhere: "a new lane with a snapped component" (lane list --details, change-scope validation and
//! its refusal once exported) by lanes.rs `change_scope_on_new_and_exported_lanes`; the rename of a lane without an
//! alias by lanes.rs `rename_exported_lane`.
//! Assertions are on state: `lane list --json`, `lane list --remote --json`, `.bitmap`.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;

/// rename an exported lane that has an alias: lane dev (alias d), comp1 snapped and exported, renamed to new-lane
fn renamed() -> Helper {
    let h = Helper::with_remote(R);
    h.bit("lane create dev --alias d");
    populate(&h, 1, "");
    h.bit("snap -m s1");
    h.bit("export");
    h.bit("lane rename new-lane");
    h
}

/// … › should rename the lane locally
#[test]
fn renames_the_lane_locally() {
    let h = renamed();
    let names = lane_names(&h, "");
    assert!(names.contains(&"new-lane".to_string()), "{names:?}");
    assert!(!names.iter().any(|n| n.contains("dev")), "{names:?}");
}

/// … › should change the current lane
#[test]
fn changes_the_current_lane() {
    let h = renamed();
    assert_eq!(current_lane(&h), "new-lane");
}

/// … › bit status should not throw
#[test]
fn status_does_not_throw() {
    let h = renamed();
    h.bit("status");
}

/// … › should update .bitmap with the new name
#[test]
fn bitmap_has_the_new_name() {
    let h = renamed();
    assert_eq!(
        h.bitmap()["_bit_lane"]["id"]["name"],
        "new-lane",
        "{}",
        h.bitmap()
    );
}

/// … › should not change the remote lane name before export
#[test]
fn remote_name_unchanged_before_export() {
    let h = renamed();
    assert_eq!(remote_lanes(&h), vec!["dev"]);
}

/// … › should change the remote lane name after export
#[test]
fn remote_name_changes_after_export() {
    let h = renamed();
    h.bit("export");
    assert_eq!(remote_lanes(&h), vec!["new-lane"]);
}
