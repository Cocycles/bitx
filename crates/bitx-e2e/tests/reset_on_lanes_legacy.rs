//! `bit reset` when on a lane (e2e/harmony/lanes/bit-reset-on-lanes.e2e.ts): resetting on main after merging a lane
//! keeps the lane's head object; reset on a lane forked from main or from another exported lane works and stages only
//! the lane's own snaps; reset on a new lane that merged another lane (no remote head to go back to) refuses; reset
//! after merging a lane whose intermediate snaps aren't local works; resetting a component just introduced to the lane
//! removes it from the lane. Assertions are on state: `cat-object`, `cat-lane`, `lane show --json`, `status --json`,
//! exit codes. Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Translation notes: `populateComponents(n, false)` is `populate_in(<remote>, n)` (bitx links rather than rewires;
//! comp1 has no dependencies when n is 1); `populateComponents(1, false, 'v2')` rewrites comp1 to return `'comp1v2'`.
//! `mergeLaneWithoutBuild('dev')` passes `<remote>/dev`; `resetAll()` is `reset --silent`; `reset('comp1')` is
//! `reset comp1`; "should not throw" / "should throw" are checked as the exit code.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

/// Wait for bitx's detached background work (`refresh-heads`, `__complete-fetch`), matched by sub-command only.
fn settle() {
    settle_all();
}

/// `bit <line>`, then `settle`.
fn sw(h: &Helper, line: &str) -> String {
    let out = h.bit(line);
    settle();
    out
}

/// `getHeadOfLane(lane, comp)`: the head of `comp` in the local lane object.
fn head_of_lane(h: &Helper, lane: &str, comp: &str) -> String {
    let l = h.json(&format!("cat-lane {lane}"));
    l["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"]["name"] == comp)
        .and_then(|c| c["head"].as_str())
        .unwrap_or_else(|| panic!("{comp} not on lane {lane}: {l}"))
        .to_string()
}

/// `populateComponents(1, false, suffix)`: comp1 returning `'comp1<suffix>'`.
fn populate1(h: &Helper, suffix: &str) {
    h.write(
        "comp1/index.js",
        &format!("module.exports = () => 'comp1{suffix}';"),
    );
    if h.bitmap().get("comp1").is_none() {
        h.bit("add comp1");
    }
}

/// `status.stagedComponents[0].versions.length`.
fn staged_versions(h: &Helper) -> usize {
    let s = h.status();
    s["stagedComponents"][0]["versions"]
        .as_array()
        .map(|a| a.len())
        .unwrap_or_else(|| panic!("no staged component: {s}"))
}

// ---------------------------------------------------------------- snapping on a lane, switching to main, merging, reset

fn lane_merged_into_main_then_reset() -> (Helper, String) {
    let h = Helper::with_remote(R);
    populate1(&h, "");
    h.bit("snap");
    sw(&h, "export");
    h.bit("snap --unmodified");
    sw(&h, "export");
    sw(&h, "lane create dev");
    populate1(&h, "v2");
    h.bit("snap");
    let head_on_lane = head_of_lane(&h, "dev", "comp1");
    sw(&h, "switch main");
    sw(&h, &format!("lane merge {R}/dev"));
    h.bit("reset --silent");
    (h, head_on_lane)
}

/// bit reset when on lane › snapping on a lane, switching to main, snapping and running "bit reset" › should not
/// delete the head of the lane
#[test]
fn reset_on_main_after_lane_merge_keeps_lane_head() {
    let (h, head_on_lane) = lane_merged_into_main_then_reset();
    h.bit(&format!("cat-object {head_on_lane}"));
}

/// bit reset when on lane › snapping on a lane, switching to main, snapping and running "bit reset" › bit status
/// should not throw after switching to the lane
#[test]
fn reset_on_main_after_lane_merge_status_on_lane_works() {
    let (h, _) = lane_merged_into_main_then_reset();
    sw(&h, "switch dev");
    h.bit("status");
}

// ---------------------------------------------------------------- reset on lane after export from main

/// bit reset when on lane › reset on lane after export from main › bit reset should not throw
#[test]
fn reset_on_lane_forked_from_exported_main() {
    let h = Helper::with_remote(R);
    populate1(&h, "");
    h.bit("tag");
    sw(&h, "export");
    sw(&h, "lane create dev");
    h.bit("snap --unmodified");
    h.bit("reset --silent");
}

// ---------------------------------------------------------------- reset on lane after fork from another exported lane

fn forked_from_exported_lane() -> Helper {
    let h = Helper::with_remote(R);
    populate1(&h, "");
    sw(&h, "lane create dev");
    h.bit("snap");
    sw(&h, "export");
    sw(&h, "lane create dev2");
    h.bit("snap --unmodified");
    h
}

/// bit reset when on lane › reset on lane after fork from another exported lane › bit status should show only one
/// version as staged, not two
#[test]
fn fork_from_exported_lane_stages_one_version() {
    let h = forked_from_exported_lane();
    assert_eq!(staged_versions(&h), 1, "{}", h.status());
}

/// bit reset when on lane › reset on lane after fork from another exported lane › bit reset should not throw
#[test]
fn fork_from_exported_lane_reset_works() {
    let h = forked_from_exported_lane();
    h.bit("reset --silent");
}

// ---------------------------------------------------------------- reset on a new lane after merging from another lane

fn new_lane_merged_from_another() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    populate1(&h, "");
    sw(&h, "lane create dev");
    h.bit("snap");
    sw(&h, "export");
    let w = h.another_workspace("ws2", R);
    sw(&w, "lane create dev2");
    sw(&w, &format!("lane merge {R}/dev"));
    w.bit("snap --unmodified");
    (h, w)
}

/// bit reset when on lane › reset on a new lane after merging from another lane › bit status should show not only
/// one version as staged, but two
#[test]
fn new_lane_merged_from_another_stages_two_versions() {
    let (_h, w) = new_lane_merged_from_another();
    assert_eq!(staged_versions(&w), 2, "{}", w.status());
}

/// bit reset when on lane › reset on a new lane after merging from another lane › bit reset should throw a
/// descriptive error suggesting either removing the component or the lane
#[test]
fn new_lane_merged_from_another_reset_refuses() {
    let (_h, w) = new_lane_merged_from_another();
    w.fails("reset --silent");
}

// ---------------------------------------------------------------- reset after merge where the other lane has snaps not local

/// bit reset when on lane › reset after merge where it snapped multiple snaps on the other lane › bit reset should
/// not throw (previously VersionNotFound: the version objects snapped on the other lane aren't local)
#[test]
fn reset_after_merge_of_lane_with_snaps_not_local() {
    let h = Helper::with_remote(R);
    populate1(&h, "");
    sw(&h, "lane create dev");
    h.bit("snap");
    sw(&h, "export");
    sw(&h, "lane create dev2");
    h.bit("snap --unmodified");
    sw(&h, "export");
    sw(&h, "switch dev -x");
    // intended: the workspace that merges won't have these snaps, only the latest
    h.bit("snap --unmodified");
    h.bit("snap --unmodified");
    h.bit("snap --unmodified");
    sw(&h, "export");
    let w = h.another_workspace("ws2", R);
    sw(&w, &format!("lane import {R}/dev2 -x"));
    sw(&w, &format!("lane merge {R}/dev -x"));
    w.bit("reset --silent");
}

// ---------------------------------------------------------------- reset a component that was just introduced to the lane

/// bit reset when on lane › reset a component that was just introduced to the lane › should remove the component
/// from the lane
#[test]
fn reset_component_new_to_lane_removes_it_from_lane() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag");
    sw(&h, "export");
    sw(&h, "lane create dev");
    h.bit("snap --unmodified");
    h.bit("reset comp1");
    let lane = h.json("lane show dev");
    let comps = lane["components"]
        .as_array()
        .unwrap_or_else(|| panic!("{lane}"));
    assert_eq!(comps.len(), 1, "{lane}");
    let id = comps[0]["id"].as_str().unwrap_or_else(|| panic!("{lane}"));
    assert!(id.contains("comp2"), "{lane}");
    assert!(!id.contains("comp1"), "{lane}");
}
