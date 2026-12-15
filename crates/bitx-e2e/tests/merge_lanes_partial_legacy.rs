//! Merge lanes - partial merge (e2e/harmony/lanes/merge-lanes-partial.e2e.ts): merging only comp2 of a lane (comp1 →
//! comp2 → comp3) into main is refused without `--include-deps` (comp3, its dependency, changed on the lane too); with
//! it, comp2 and comp3 are merged and comp1 isn't.
//! Assertions are on state: main's heads (`cat-component`), exit codes.
//! Cases hitting a bitx gap are kept with `#[ignore = "bitx missing: …"]`.
//!
//! Translation notes: legacy's `--pattern <p>` is bitx's positional `[PATTERN]` of `lane merge`. Merges pass `-x`.
//! The refusal's wording (legacy: 'consider adding "--include-deps" flag') is asserted as is, since it names the way
//! out.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;

struct Fixture {
    h: Helper,
    comp1_on_lane: String,
    comp2_on_lane: String,
    comp3_on_lane: String,
}

/// partial merge › from a lane to main: 3 components tagged and exported; lane dev rewrites them (version2), snaps,
/// exports; back on main
fn fixture() -> Fixture {
    let h = exported_main(3);
    h.bit("lane create dev");
    populate(&h, 3, "version2");
    h.bit("snap -m s1");
    let comp1_on_lane = head_of_lane(&h, "dev", "comp1");
    let comp2_on_lane = head_of_lane(&h, "dev", "comp2");
    let comp3_on_lane = head_of_lane(&h, "dev", "comp3");
    h.bit("export");
    sw(&h, "switch main");
    Fixture {
        h,
        comp1_on_lane,
        comp2_on_lane,
        comp3_on_lane,
    }
}

/// … › without --include-deps › should throw an error asking to enter --include-deps flag
#[test]
fn partial_merge_without_include_deps_is_refused() {
    let f = fixture();
    let out = f.h.fails(&format!("lane merge {R}/dev {R}/comp2 -x"));
    assert!(
        out.contains("consider adding \"--include-deps\" flag"),
        "{out}"
    );
    assert_ne!(
        head(&f.h, &format!("{R}/comp2")),
        f.comp2_on_lane,
        "nothing merged"
    );
}

fn merged_with_include_deps() -> Fixture {
    let f = fixture();
    sw(
        &f.h,
        &format!("lane merge {R}/dev {R}/comp2 --include-deps -x"),
    );
    f
}

/// … › with --include-deps › should not merge components that were not part of the patterns nor part of the pattern
/// dependencies
#[test]
fn include_deps_does_not_merge_the_dependent() {
    let f = merged_with_include_deps();
    assert_ne!(head(&f.h, &format!("{R}/comp1")), f.comp1_on_lane);
}

/// … › with --include-deps › should merge components that merge the pattern
#[test]
fn include_deps_merges_the_pattern() {
    let f = merged_with_include_deps();
    assert_eq!(head(&f.h, &format!("{R}/comp2")), f.comp2_on_lane);
}

/// … › with --include-deps › should merge components that are dependencies of the given pattern
#[test]
fn include_deps_merges_the_pattern_dependencies() {
    let f = merged_with_include_deps();
    assert_eq!(head(&f.h, &format!("{R}/comp3")), f.comp3_on_lane);
}
