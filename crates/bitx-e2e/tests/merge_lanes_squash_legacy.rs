//! Merge lanes - squash (e2e/harmony/lanes/merge-lanes-squash.e2e.ts): merging a lane into main squashes its snaps
//! (default into main): ahead by 1 snap there's nothing to squash (no `squashed` prop); ahead by 3 snaps only the last
//! snap stays, its parent main's head; a lane with 3 snaps merged in a fresh workspace: `bit import` works, one staged
//! version, export, and the remote's VersionHistory records the squash.
//! (The diverged variants are in merge_lanes_squash_diverge_legacy.rs, from merge-lanes-squash-diverge.e2e.ts.)
//! Assertions are on state: `cat-component`, `log --json`, `status --json`, exit codes, the remote's VersionHistory.
//!
//! Translation notes: `mergeLaneWithoutBuild('dev')` is `lane merge <remote>/dev`, with `-x`. `catVersionHistory(id,
//! remotePath)` is `bit cat-version-history <id> --json` run in the remote scope directory.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;
use std::process::Command;

struct Fixture {
    h: Helper,
    head_on_main: String,
    after_first_snap: std::path::PathBuf,
}

/// merge with squash: comp1 tagged and exported; lane dev with one `--unmodified` snap
fn fixture() -> Fixture {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bit("tag");
    let head_on_main = head(&h, "comp1");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap --unmodified -m s1");
    let after_first_snap = snapshot(&h, "after-first-snap");
    Fixture {
        h,
        head_on_main,
        after_first_snap,
    }
}

/// … › when the lane is ahead by only 1 snap, so there is nothing to squash › should not add the squashed prop into
/// the version object
#[test]
fn ahead_by_one_snap_is_not_squashed() {
    let f = fixture();
    let h = &f.h;
    let head_on_lane = head_of_lane(h, "dev", "comp1");
    sw(h, "switch main");
    sw(h, &format!("lane merge {R}/dev -x"));
    let v = cat(h, &format!("comp1@{head_on_lane}"));
    assert!(v.get("squashed").is_none(), "{v}");
    assert_eq!(len(&v["modified"]), 0, "{v}");
}

/// … › when the lane is ahead by 3 snaps › should squash the snaps and leave only the last one
#[test]
fn ahead_by_three_snaps_squashes_to_the_last_one() {
    let f = fixture();
    let h = &f.h;
    restore(h, &f.after_first_snap);
    h.bit("snap --unmodified -m s2");
    h.bit("snap --unmodified -m s3");
    let head_on_lane = head_of_lane(h, "dev", "comp1");
    sw(h, "switch main");
    sw(h, &format!("lane merge {R}/dev -x"));
    let log = log(h, "comp1");
    assert_eq!(log.len(), 2, "{log:?}");
    assert_eq!(log[0]["hash"], f.head_on_main.as_str(), "{log:?}");
    assert_eq!(log[1]["hash"], head_on_lane.as_str(), "{log:?}");
    assert_eq!(log[1]["parents"][0], f.head_on_main.as_str(), "{log:?}");
}

/// merge with squash after exporting and importing the lane to a new workspace: lane dev with comp1..comp3 snapped 3
/// times and exported; a fresh workspace merges it into main
fn merged_in_a_fresh_workspace() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    populate(&h, 3, "");
    h.bit("snap -m s1");
    h.bit("snap --unmodified -m s2");
    h.bit("snap --unmodified -m s3");
    h.bit("export");
    let b = fresh(&h, "ws2");
    sw(
        &b,
        &format!("lane merge {R}/dev --skip-dependency-installation"),
    );
    (h, b)
}

/// … › should be able to run bit-import
#[test]
fn import_after_a_squash_merge_in_a_fresh_workspace() {
    let (_h, b) = merged_in_a_fresh_workspace();
    b.bit("import");
}

/// … › should show only one snap as staged
#[test]
fn a_squash_merge_stages_one_snap() {
    let (_h, b) = merged_in_a_fresh_workspace();
    let s = b.status();
    assert_eq!(len(&s["stagedComponents"][0]["versions"]), 1, "{s}");
}

/// … › exporting › should export with no errors
#[test]
fn a_squash_merge_exports() {
    let (_h, b) = merged_in_a_fresh_workspace();
    b.bit("export");
}

/// … › exporting › should update the VersionHistory on the remote with the new squash data
#[test]
fn a_squash_merge_updates_the_remote_version_history() {
    let (h, b) = merged_in_a_fresh_workspace();
    b.bit("export");
    let out = Command::new(bin())
        .current_dir(h.root.join(R))
        .args(["cat-version-history", &format!("{R}/comp1"), "--json"])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "cat-version-history: {text}");
    let vh: Value = serde_json::from_str(&text[text.find('{').unwrap_or(0)..])
        .unwrap_or_else(|e| panic!("{e}: {text}"));
    let head = head(&b, &format!("{R}/comp1"));
    let v = vh["versions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["hash"] == head.as_str())
        .cloned()
        .unwrap_or_else(|| panic!("{head} not in {vh}"));
    assert_eq!(len(&v["parents"]), 0, "{v}");
    assert_eq!(len(&v["squashed"]), 1, "{v}");
}
