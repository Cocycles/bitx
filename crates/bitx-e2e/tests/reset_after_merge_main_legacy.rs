//! `bit reset` after `bit lane merge main` (e2e/harmony/lanes/bit-reset-after-merge-main.e2e.ts): reset removes the
//! local merge snap (or the fast-forward) and reverts the lane head to the remote lane's, never touching files; after
//! `--no-snap` there's nothing to reset. Assertions are on state: the lane object (`cat-lane`), `cat-component`,
//! files, `status --json`, exit codes. Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Translation notes: `mergeLaneWithoutBuild('main')` passes `<remote>/main`; legacy's `-x` on `lane merge` is dropped
//! (bitx's `lane merge` doesn't install); `populateComponents(1, undefined, str)` writes comp1 returning
//! `'comp1<str>'`. "no components found to reset" is checked as a failing exit code.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const R: &str = "remote-scope";
const MAIN: &str = "remote-scope/main";

/// Wait for bitx's detached background work (refresh-heads, __complete-fetch) so a snapshot doesn't race it.
fn settle() {
    settle_all();
}

/// `bit switch …` / `bit lane merge …`, then `settle`.
fn sw(h: &Helper, line: &str) -> String {
    let out = h.bit(line);
    settle();
    out
}

/// A copy of the workspace (`cloneWorkspace`), restorable with `restore`.
fn snapshot(h: &Helper, name: &str) -> PathBuf {
    settle();
    let dst = h.root.join(format!("snapshot-{name}"));
    let _ = fs::remove_dir_all(&dst);
    let ok = Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(&h.ws)
        .arg(&dst)
        .status()
        .unwrap()
        .success();
    assert!(ok, "cp -a {}", h.ws.display());
    dst
}

/// Put back a workspace copy taken by `snapshot` (`getClonedWorkspace`).
fn restore(h: &Helper, snap: &PathBuf) {
    settle();
    fs::remove_dir_all(&h.ws).unwrap();
    let ok = Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(snap)
        .arg(&h.ws)
        .status()
        .unwrap()
        .success();
    assert!(ok, "cp -a {}", snap.display());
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

/// The `parents` of `comp@hash`.
fn parents(h: &Helper, comp: &str, hash: &str) -> usize {
    let v = h.json(&format!("cat-component {comp}@{hash}"));
    v["parents"]
        .as_array()
        .map(|a| a.len())
        .unwrap_or_else(|| panic!("no parents: {v}"))
}

fn count(h: &Helper, key: &str) -> usize {
    let s = h.status();
    s[key]
        .as_array()
        .map(|a| a.len())
        .unwrap_or_else(|| panic!("status has no {key}: {s}"))
}

/// `populateComponents(1, undefined, suffix)`.
fn populate1(h: &Helper, suffix: &str) {
    h.write(
        "comp1/index.js",
        &format!("module.exports = () => 'comp1{suffix}';"),
    );
    if h.bitmap().get("comp1").is_none() {
        h.bit("add comp1");
    }
}

/// The scenario's state after the merge: the workspace, its pre-merge lane head, its post-merge lane head, a snapshot.
struct Merged {
    h: Helper,
    before: String,
    after: String,
    snap: PathBuf,
}

// ---------------------------------------------------------------- case 1: diverged, no conflicts (auto-snap)

fn diverged() -> Merged {
    let h = Helper::with_remote(R);
    populate1(&h, "");
    h.bit("tag");
    h.bit("export");
    sw(&h, "lane create dev");
    populate1(&h, "lane-version");
    h.bit("snap");
    sw(&h, "export");
    let before = head_of_lane(&h, "dev", "comp1");
    sw(&h, "switch main -x");
    populate1(&h, "main-version");
    h.bit("tag");
    sw(&h, "export");
    sw(&h, "switch dev -x");
    sw(
        &h,
        &format!("lane merge {MAIN} --auto-merge-resolve theirs"),
    );
    let after = head_of_lane(&h, "dev", "comp1");
    let snap = snapshot(&h, "after-merge");
    Merged {
        h,
        before,
        after,
        snap,
    }
}

/// bit reset after merging main into a lane › diverged with no conflicts (auto-snap after merge) › merge should have
/// created a new snap with two parents
#[test]
fn diverged_merge_creates_a_snap_with_two_parents() {
    let m = diverged();
    assert_ne!(m.after, m.before);
    assert_eq!(parents(&m.h, "comp1", &m.after), 2);
}

/// bit reset after merging main into a lane › diverged with no conflicts (auto-snap after merge) › after running bit
/// reset › should revert the lane head to its pre-merge state; should not change the files (merged content remains on
/// disk); should show the component as modified since files do not match the reverted lane head
#[test]
fn diverged_reset_reverts_the_lane_head_keeps_files() {
    let m = diverged();
    restore(&m.h, &m.snap);
    m.h.bit("reset --silent");
    assert_eq!(head_of_lane(&m.h, "dev", "comp1"), m.before);
    assert!(
        m.h.read("comp1/index.js").contains("main-version"),
        "{}",
        m.h.read("comp1/index.js")
    );
    assert_eq!(count(&m.h, "modifiedComponents"), 1, "{}", m.h.status());
    assert_eq!(count(&m.h, "stagedComponents"), 0, "{}", m.h.status());
}

// ---------------------------------------------------------------- case 2: true fast-forward

fn fast_forward() -> Merged {
    let h = Helper::with_remote(R);
    sw(&h, "lane create dev");
    populate1(&h, "");
    h.bit("snap");
    sw(&h, "export");
    let before = head_of_lane(&h, "dev", "comp1");
    sw(&h, "switch main -x");
    sw(&h, &format!("lane merge {R}/dev"));
    h.bit("tag");
    sw(&h, "export");
    populate1(&h, "main-advanced");
    h.bit("tag");
    sw(&h, "export");
    sw(&h, "switch dev -x");
    sw(&h, &format!("lane merge {MAIN}"));
    let after = head_of_lane(&h, "dev", "comp1");
    let snap = snapshot(&h, "after-merge");
    Merged {
        h,
        before,
        after,
        snap,
    }
}

/// bit reset after merging main into a lane › true fast-forward (component born on lane, merged to main, main
/// advanced) › merge should be a fast-forward (no merge snap with 2 parents)
#[test]
fn fast_forward_merge_has_one_parent() {
    let m = fast_forward();
    assert_ne!(m.after, m.before);
    assert_eq!(parents(&m.h, "comp1", &m.after), 1);
}

/// bit reset after merging main into a lane › true fast-forward … › after running bit reset › should revert the lane
/// head to its pre-merge state; should not change the files (main content remains on disk); should show the component
/// as modified since files do not match the reverted lane head
#[test]
fn fast_forward_reset_reverts_the_lane_head_keeps_files() {
    let m = fast_forward();
    restore(&m.h, &m.snap);
    m.h.bit("reset --silent");
    assert_eq!(head_of_lane(&m.h, "dev", "comp1"), m.before);
    assert!(
        m.h.read("comp1/index.js").contains("main-advanced"),
        "{}",
        m.h.read("comp1/index.js")
    );
    assert_eq!(count(&m.h, "modifiedComponents"), 1, "{}", m.h.status());
    assert_eq!(count(&m.h, "stagedComponents"), 0, "{}", m.h.status());
}

// ---------------------------------------------------------------- case 3: --no-snap

fn no_snap() -> (Helper, String) {
    let h = Helper::with_remote(R);
    populate1(&h, "");
    h.bit("tag");
    h.bit("export");
    sw(&h, "lane create dev");
    populate1(&h, "from-lane");
    h.bit("snap");
    sw(&h, "export");
    let before = head_of_lane(&h, "dev", "comp1");
    sw(&h, "switch main -x");
    populate1(&h, "from-main");
    h.bit("tag");
    sw(&h, "export");
    sw(&h, "switch dev -x");
    sw(
        &h,
        &format!("lane merge {MAIN} --auto-merge-resolve theirs --no-snap"),
    );
    (h, before)
}

/// bit reset after merging main into a lane › with --no-snap (no snap, no head change) › lane head should not have
/// changed; files should have the merged content and show as modified
#[test]
fn no_snap_keeps_the_lane_head_files_merged() {
    let (h, before) = no_snap();
    assert_eq!(head_of_lane(&h, "dev", "comp1"), before);
    assert!(
        h.read("comp1/index.js").contains("from-main"),
        "{}",
        h.read("comp1/index.js")
    );
    assert_eq!(count(&h, "modifiedComponents"), 1, "{}", h.status());
}

/// bit reset after merging main into a lane › with --no-snap (no snap, no head change) › bit reset should throw
/// because there is nothing to reset
#[test]
fn no_snap_reset_has_nothing_to_reset() {
    let (h, before) = no_snap();
    h.fails("reset --silent");
    assert_eq!(head_of_lane(&h, "dev", "comp1"), before);
}
