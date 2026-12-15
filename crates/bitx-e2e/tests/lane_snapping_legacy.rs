//! Lane snapping and tagging (e2e/harmony/lanes/lane-snapping.e2e.ts): the `it` cases lanes.rs doesn't cover:
//! `bit log --parents` on a lane, the auto-snapped dependent's dependencies and flattenedDependencies, and `bit reset
//! <id>` of a lane snap by name.
//! Already covered by lanes.rs (`// lane-snapping.e2e.ts` section): status after a snap on main then on a lane, log
//! showing both snaps, tag blocked on a lane, auto-snap (comp1's dependencies/flattenedDependencies, status staged),
//! reset on a lane (status new, lane show, list N/A, switch to main, reset --head), checkout to a previous snap.
//! "should report the component as reset" and "should auto snap the dependencies" assert on output wording only; the
//! state they stand for is asserted in lanes.rs.
//! Assertions are on state: `cat-component`, `status --json`, exit codes; `log --parents` on its "Parent(s):" line.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;

const FOO_V2: &str = "module.exports = function foo() { return 'got foo v2'; };";

/// create a snap on main then on a new lane › bit log --parents should show the parents
#[test]
fn log_parents_shows_the_parent_on_main() {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("snap -m s1");
    h.bit("export");
    h.bit("lane create dev");
    h.write("bar/foo.js", FOO_V2);
    h.bit("snap -m s2");
    let main_snap = head(&h, "bar/foo");
    let log = h.bit("log bar/foo --parents");
    assert!(
        log.contains(&format!("Parent(s): {}", &main_snap[..9])),
        "{log}"
    );
}

/// auto-snap when on a lane › should update the dependencies and the flattenedDependencies of the dependent with the
/// new versions
#[test]
fn auto_snap_updates_the_dependent_dependencies_and_flattened_dependencies() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    populate(&h, 3, "");
    h.bit("snap -m s1");
    h.write("comp3/index.js", "module.exports = () => 'comp3 v2';");
    h.bit("snap comp3 -m s2");
    let comp3 = head_of_lane(&h, "dev", "comp3");
    let comp2 = head_of_lane(&h, "dev", "comp2");
    let v = cat(&h, &format!("comp2@{comp2}"));
    assert_eq!(v["dependencies"][0]["id"]["name"], "comp3", "{v}");
    assert_eq!(v["dependencies"][0]["id"]["version"], comp3.as_str(), "{v}");
    let flat = v["flattenedDependencies"]
        .as_array()
        .unwrap_or_else(|| panic!("{v}"));
    assert!(
        flat.contains(&json!({"name": "comp3", "scope": R, "version": comp3})),
        "{v}"
    );
}

/// auto-snap when on a lane › … the dependent of the dependent: comp1's flattenedDependencies has comp2 and comp3 at
/// their new snaps (lanes.rs asserts comp3 only)
#[test]
fn auto_snap_updates_the_flattened_dependencies_of_the_dependent_of_the_dependent() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    populate(&h, 3, "");
    h.bit("snap -m s1");
    h.write("comp3/index.js", "module.exports = () => 'comp3 v2';");
    h.bit("snap comp3 -m s2");
    let comp3 = head_of_lane(&h, "dev", "comp3");
    let comp2 = head_of_lane(&h, "dev", "comp2");
    let comp1 = head_of_lane(&h, "dev", "comp1");
    let v = cat(&h, &format!("comp1@{comp1}"));
    assert_eq!(v["dependencies"][0]["id"]["name"], "comp2", "{v}");
    assert_eq!(v["dependencies"][0]["id"]["version"], comp2.as_str(), "{v}");
    let flat = v["flattenedDependencies"]
        .as_array()
        .unwrap_or_else(|| panic!("{v}"));
    assert!(
        flat.contains(&json!({"name": "comp3", "scope": R, "version": comp3})),
        "{v}"
    );
    assert!(
        flat.contains(&json!({"name": "comp2", "scope": R, "version": comp2})),
        "{v}"
    );
}

/// snapping and un-tagging on a lane › un-snap by specifying the component name › should not throw an error
#[test]
fn reset_a_lane_snap_by_component_name() {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bit("lane create dev");
    h.bit("snap -m s1");
    h.bit("reset comp1");
    assert_eq!(status_len(&h, "newComponents"), 1, "{}", h.status());
}
