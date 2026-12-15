//! Snap+build a dependent of an unmodified, built-but-unpublished dependency
//! (e2e/harmony/lanes/skip-publish-unpublished-dep.e2e.ts): comp1 → comp2 snapped and built on a lane with the
//! PublishComponents task skipped, exported; re-snapping only comp1 must build comp2 from source instead of installing
//! its never-published snap from the registry. The legacy suite runs only with the npm CI registry (Verdaccio); here
//! the remote is a bare `file://` scope, whose components are built on snap (bitx's local pipeline: compile and pack,
//! no publish task to skip).
//!
//! Translation notes: `snapAllComponents('--skip-tasks PublishComponents')`: `snap --skip-tasks PublishComponents`.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;

/// builds the unpublished dependency from source instead of failing to install it
#[test]
fn builds_the_unpublished_dependency_from_source() {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("lane create dev");
    h.bit("snap --skip-tasks PublishComponents -m s1");
    h.bit("export");
    h.bit("snap comp1 --unmodified -m snap-message");
    assert_eq!(
        status_len(&h, "stagedComponents"),
        1,
        "comp1 should have been snapped: {}",
        h.status()
    );
}
