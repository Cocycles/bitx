//! Multi-term component patterns across commands: `lane merge <lane> "<pattern>"` with comma-separated lists, `!`
//! exclusions and `{a,b}` braces merges exactly the matching components; a pattern matching nothing is legacy's
//! NoIdMatchPattern error, not "nothing to merge"; `remove` / `reset` refuse a pattern of only exclusions (it would
//! match every component). Assertions are on state: main's heads (`cat-component`), `.bitmap`, exit codes.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;

struct Fixture {
    h: Helper,
    /// comp1..comp4's heads on lane dev
    on_lane: Vec<String>,
}

/// comp1..comp4, independent of each other: tagged and exported on main; lane dev changes all four, snaps, exports;
/// back on main.
fn fixture() -> Fixture {
    let h = Helper::with_remote(R);
    for i in 1..=4 {
        h.write(&format!("comp{i}/index.js"), &format!("module.exports = () => 'comp{i}';"));
        h.bit(&format!("add comp{i}"));
    }
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    for i in 1..=4 {
        h.write(&format!("comp{i}/index.js"), &format!("module.exports = () => 'comp{i} on dev';"));
    }
    h.bit("snap -m s1");
    let on_lane = (1..=4).map(|i| head_of_lane(&h, "dev", &format!("comp{i}"))).collect();
    h.bit("export");
    sw(&h, "switch main");
    Fixture { h, on_lane }
}

/// The components (by number) whose main head is now the lane's.
fn merged(f: &Fixture) -> Vec<usize> {
    (1..=4).filter(|i| head(&f.h, &format!("{R}/comp{i}")) == f.on_lane[i - 1]).collect()
}

#[test]
fn lane_merge_of_a_list_merges_exactly_its_components() {
    let f = fixture();
    let out = sw(&f.h, &format!("lane merge {R}/dev \"{R}/comp1, {R}/comp2\" -x"));
    assert!(!out.contains("nothing to merge"), "{out}");
    assert_eq!(merged(&f), [1, 2], "{out}");
}

#[test]
fn lane_merge_of_everything_but_an_exclusion() {
    let f = fixture();
    let out = sw(&f.h, &format!("lane merge {R}/dev \"**, !{R}/comp3\" -x"));
    assert_eq!(merged(&f), [1, 2, 4], "{out}");
}

#[test]
fn lane_merge_of_a_brace_pattern() {
    let f = fixture();
    let out = sw(&f.h, &format!("lane merge {R}/dev \"{R}/comp{{1,3}}\" -x"));
    assert_eq!(merged(&f), [1, 3], "{out}");
}

#[test]
fn lane_merge_of_a_pattern_matching_nothing_is_an_error() {
    let f = fixture();
    let out = f.h.fails(&format!("lane merge {R}/dev \"{R}/nope*, {R}/other\" -x"));
    assert!(out.contains(&format!("unable to find any component matching the \"{R}/nope*, {R}/other\" pattern")), "{out}");
    assert!(!out.contains("nothing to merge"), "{out}");
    assert!(merged(&f).is_empty(), "{out}");
}

/// comp1..comp3, new (tracked, never snapped).
fn tracked() -> Helper {
    let h = Helper::with_remote(R);
    for i in 1..=3 {
        h.write(&format!("comp{i}/index.js"), &format!("module.exports = () => 'comp{i}';"));
        h.bit(&format!("add comp{i}"));
    }
    h
}

#[test]
fn remove_of_only_exclusions_is_refused() {
    let h = tracked();
    let out = h.fails("remove \"!comp1\" --silent");
    assert!(out.contains("a pattern of only exclusions would match every component; add what to include, e.g. '**, !comp1'"), "{out}");
    let mut left = bitmap_components(&h);
    left.sort();
    assert_eq!(left, ["comp1", "comp2", "comp3"]);
    // with what to include, the exclusion applies
    h.bit("remove \"**, !comp1\" --silent");
    assert_eq!(bitmap_components(&h), ["comp1"]);
}

#[test]
fn reset_of_only_exclusions_is_refused() {
    let h = tracked();
    h.bit("snap -m s1");
    let out = h.fails("reset \"!comp1, !comp2\"");
    assert!(out.contains("a pattern of only exclusions would match every component; add what to include, e.g. '**, !comp1, !comp2'"), "{out}");
    h.bit("reset \"**, !comp1\"");
    let st = h.status();
    let staged: Vec<String> = st["stagedComponents"].as_array().into_iter().flatten().map(|c| c["id"].as_str().or(c.as_str()).unwrap_or_default().to_string()).collect();
    assert_eq!(staged.len(), 1, "only comp1 keeps its snap: {st}");
    assert!(staged[0].contains("comp1"), "{st}");
}

#[test]
fn pattern_with_braces_and_exclusions() {
    let h = tracked();
    let v = h.json(&format!("pattern \"{R}/comp{{1,2,3}}, !{R}/comp2\""));
    let mut ids: Vec<String> = v.as_array().unwrap().iter().map(|e| e.as_str().unwrap().split('@').next().unwrap().to_string()).collect();
    ids.sort();
    assert_eq!(ids, [format!("{R}/comp1"), format!("{R}/comp3")]);
}
