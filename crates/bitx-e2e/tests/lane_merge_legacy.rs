//! Lane merge operations (e2e/harmony/lanes/lane-merge.e2e.ts): the `it` cases lanes.rs doesn't cover: after merging
//! an ahead lane into main, `bit import` keeps the merged (staged) data; tagging the merged components with
//! `--unmodified` then exporting, after an ahead merge and after a diverged merge.
//! Already covered by lanes.rs (`// lane-merge.e2e.ts` section): status clean after switching to main, switching to
//! dev and back (.bitmap versions), the lane listed as merged, staged counts after both merges
//! (`switch_between_main_and_dev_and_merge_ahead_lane`, `merge_dev_lane_when_diverged_from_main`), branching out from
//! an older version (`branching_out_from_an_older_version`) and status after the local scope is deleted
//! (`status_after_deleting_the_scope_on_a_lane`).
//! Assertions are on state: `status --json`, exit codes.
//!
//! Translation notes: `mergeLaneWithoutBuild('dev')` is `lane merge <remote>/dev`, with `-x` (no install).

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;
use std::path::PathBuf;

struct Fixture {
    h: Helper,
    after_switching_local: PathBuf,
    after_switching_remote: PathBuf,
}

/// export the lane, then switch back to main: comp1, comp2 tagged and exported; lane dev rewrites them (v2), snaps,
/// exports; switched back to main
fn exported_lane_switched_to_main() -> Fixture {
    let h = exported_main(2);
    h.bit("lane create dev");
    populate(&h, 2, "v2");
    h.bit("snap -m s1");
    h.bit("export");
    sw(&h, "switch main");
    let after_switching_local = snapshot(&h, "local");
    let after_switching_remote = snapshot_remote(&h, R, "remote");
    Fixture { h, after_switching_local, after_switching_remote }
}

fn merged_ahead() -> Helper {
    let f = exported_lane_switched_to_main();
    restore(&f.h, &f.after_switching_local);
    sw(&f.h, &format!("lane merge {R}/dev -x"));
    f.h
}

/// … › merging the dev lane when the lane is ahead (no diverge) › bit import should not reset the component to the
/// remote-state but should keep the merged data
#[test]
fn import_after_merging_an_ahead_lane_keeps_the_merged_data() {
    let h = merged_ahead();
    h.bit("import");
    let s = h.status();
    assert_eq!(len(&s["outdatedComponents"]), 0, "{s}");
    assert_eq!(len(&s["stagedComponents"]), 2, "{s}");
}

/// … › merging the dev lane when the lane is ahead (no diverge) › tagging the components › should be able to export
/// with no errors
#[test]
fn tag_unmodified_after_merging_an_ahead_lane_then_export() {
    let h = merged_ahead();
    h.bit("tag --unmodified");
    h.bit("export");
}

/// … › merging the dev lane when the lane has diverged from main › tagging the components › should be able to export
/// with no errors
#[test]
fn tag_unmodified_after_merging_a_diverged_lane_then_export() {
    let f = exported_lane_switched_to_main();
    let h = &f.h;
    restore(h, &f.after_switching_local);
    restore_remote(h, R, &f.after_switching_remote);
    populate(h, 2, "v3");
    h.bit("snap -m s2");
    sw(h, &format!("lane merge {R}/dev --auto-merge-resolve ours --no-squash -x"));
    assert!(lane_names(h, "--merged").contains(&"dev".to_string()));
    assert_eq!(status_len(h, "stagedComponents"), 2);
    h.bit("tag --unmodified");
    h.bit("export");
}

/// (bitx) merging main into a lane that main moved past fast-forwards the lane's components to main's versions: each
/// comes with its dependency graph (the Version's flattenedEdgesRef object), not only the Version and its files.
/// Without it Bit's runtime (`bitx run`) took the version for an incomplete one and imported it from its scope again,
/// failing with "the remote scope was not found" where its runtime had no token for that scope.
#[test]
fn merging_main_into_a_lane_behind_it_brings_each_versions_dependency_graph() {
    let h = exported_main(2);
    h.bit("lane create dev");
    populate(&h, 2, "v2");
    h.bit("snap -m s1");
    h.bit("export");
    // main moves past the lane: another workspace merges the lane into main (no squash: main's tag follows the lane's
    // snap) and tags it
    let m = fresh(&h, "main-ws");
    m.bit(&format!("import {R}/comp1 {R}/comp2 -x"));
    sw(&m, &format!("lane merge {R}/dev --no-squash -x"));
    m.bit("tag --unmodified");
    m.bit("export");

    sw(&h, "lane merge main -x");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2", "{}", h.bitmap());
    let hash = cat(&h, &format!("{R}/comp1"))["versions"]["0.0.2"].as_str().expect("comp1@0.0.2 in the local scope").to_string();
    let version: Value = serde_json::from_str(&h.bit(&format!("cat-object {hash}"))).unwrap();
    let edges = version["flattenedEdgesRef"].as_str().unwrap_or_else(|| panic!("comp1@0.0.2 has no flattenedEdgesRef: {version}"));
    assert!(has_object(&h, edges), "comp1@0.0.2's flattened edges ({edges}) aren't in the local scope after the merge");
}
