//! `bit lane merge-abort` (e2e/harmony/lanes/abort-merge-lane.e2e.ts): aborting a clean lane-to-lane merge puts
//! `.bitmap`, the lane object and the files back; aborting a merge that introduced components deletes their
//! directories. Assertions are on state: `.bitmap`, `cat-lane`, files.
//! Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! lanes.rs (`merge_abort_after_a_clean_merge`, `merge_abort_after_merging_into_main`) covers merge-abort for a lane
//! merged into a new lane forked from main, and into main; this file ports legacy's own scenarios (lane-b forked from
//! lane-a, merged back into lane-a; a merge bringing a new component into an imported lane).
//!
//! Translation notes: `mergeLaneWithoutBuild('x')` runs `lane merge remote-scope/x -x`; `mergeAbortLane('-x')` runs
//! `lane merge-abort --silent` (bitx's merge-abort installs nothing). `populateComponents(1, undefined, 'version2')`
//! rewrites comp1 alone (no require). `reInitWorkspace` + `addRemoteScope` is a second workspace of the case.

#![allow(dead_code, unused_imports)]

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";

/// Wait for bitx's detached background work (`refresh-heads`, `__complete-fetch`) so the next step doesn't race it.
fn settle() {
    settle_all();
}

/// `bit <line>` (a switch, merge or import), then `settle`.
fn sw(h: &Helper, line: &str) -> String {
    let out = h.bit(line);
    settle();
    out
}

fn copy_dir(src: &Path, dst: &Path) {
    let _ = fs::remove_dir_all(dst);
    let ok = Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(src)
        .arg(dst)
        .status()
        .unwrap()
        .success();
    assert!(ok, "cp -a {}", src.display());
}

/// A copy of the workspace (`cloneWorkspace`), restorable with `restore`.
fn snapshot(h: &Helper, name: &str) -> PathBuf {
    settle();
    let dst = h.root.join(format!("snapshot-{name}"));
    copy_dir(&h.ws, &dst);
    dst
}

/// Put back a workspace copy taken by `snapshot` (`getClonedWorkspace`).
fn restore(h: &Helper, snap: &Path) {
    settle();
    fs::remove_dir_all(&h.ws).unwrap();
    copy_dir(snap, &h.ws);
}

fn len(v: &Value) -> usize {
    v.as_array().map(|a| a.len()).unwrap_or(0)
}

/// `catLane(lane)`.
fn cat_lane(h: &Helper, lane: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-lane {lane}"))).unwrap()
}

/// `getHeadOfLane(lane, name)`: the local lane object's head of the component `name`.
fn head_of_lane(h: &Helper, lane: &str, name: &str) -> String {
    let l = cat_lane(h, lane);
    l["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"]["name"] == name)
        .unwrap_or_else(|| panic!("{name} not on lane {lane}: {l}"))["head"]
        .as_str()
        .unwrap()
        .to_string()
}

/// `catComponent(id)`.
fn cat(h: &Helper, id: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-component {id}"))).unwrap()
}

/// `getHead(id)`: the component's head in the local scope.
fn head(h: &Helper, id: &str) -> String {
    let c = cat(h, id);
    c["head"]
        .as_str()
        .unwrap_or_else(|| panic!("{id} has no head: {c}"))
        .to_string()
}

/// `populateComponents(count, _, suffix)`: comp1 requires comp2 … requires compN (by package name, as legacy's
/// fixture after link-and-rewire), each returning `comp<i><suffix>`; components already tracked are only rewritten.
/// Returns the app output (`comp1<suffix> and comp2<suffix> …`).
fn populate(h: &Helper, count: usize, suffix: &str) -> String {
    for i in 1..=count {
        let body = if i == count {
            format!("module.exports = () => 'comp{i}{suffix}';")
        } else {
            let next = i + 1;
            format!("const comp{next} = require('@{R}/comp{next}');\n\nmodule.exports = () => `comp{i}{suffix} and ${{comp{next}()}}`;")
        };
        h.write(&format!("comp{i}/index.js"), &body);
    }
    let tracked = h.bitmap();
    for i in 1..=count {
        if tracked.get(format!("comp{i}")).is_none() {
            h.bit(&format!("add comp{i}"));
        }
    }
    h.bit("link");
    (1..=count)
        .map(|i| format!("comp{i}{suffix}"))
        .collect::<Vec<_>>()
        .join(" and ")
}

// ------------------------------------------------------------------------------------------------------------------
// when the lane was merged successfully without conflicts or diverged

struct Clean {
    h: Helper,
    before: Value,
    after: Value,
}

fn clean_merge_aborted() -> Clean {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("lane create lane-a");
    h.bit("snap");
    h.bit("export");
    h.bit("lane create lane-b");
    populate(&h, 1, "version2");
    h.bit("snap comp1");
    h.bit("export");
    sw(&h, "switch lane-a -x");
    let before = h.bitmap();
    sw(&h, &format!("lane merge {R}/lane-b -x"));
    let after = h.bitmap();
    h.bit("lane merge-abort --silent");
    Clean { h, before, after }
}

/// bit lane merge-abort command › when the lane was merged successfully without conflicts or diverged › should revert
/// the .bitmap to the state before the merge
#[test]
fn clean_merge_abort_reverts_the_bitmap() {
    let c = clean_merge_aborted();
    let bm = c.h.bitmap();
    assert_eq!(bm["comp1"]["version"], c.before["comp1"]["version"], "{bm}");
    assert_ne!(bm["comp1"]["version"], c.after["comp1"]["version"], "{bm}");
}

/// bit lane merge-abort command › when the lane was merged successfully without conflicts or diverged › should revert
/// the lane object to the state before the merge
#[test]
fn clean_merge_abort_reverts_the_lane_object() {
    let c = clean_merge_aborted();
    let head = head_of_lane(&c.h, "lane-a", "comp1");
    assert_eq!(head, c.before["comp1"]["version"].as_str().unwrap());
    assert_ne!(head, c.after["comp1"]["version"].as_str().unwrap());
}

/// bit lane merge-abort command › when the lane was merged successfully without conflicts or diverged › should reset
/// the source code to pre-merge
#[test]
fn clean_merge_abort_resets_the_source_code() {
    let c = clean_merge_aborted();
    assert!(
        !c.h.read("comp1/index.js").contains("version2"),
        "{}",
        c.h.read("comp1/index.js")
    );
}

// ------------------------------------------------------------------------------------------------------------------
// when the merged lane introduced new components

/// bit lane merge-abort command › when the merged lane introduced new components › should delete the newly introduced
/// component root-dirs
#[test]
fn abort_deletes_the_newly_introduced_component_dirs() {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bit("lane create lane-a");
    h.bit("snap");
    h.bit("export");
    h.bit("lane create lane-b");
    populate(&h, 2, "v2");
    h.bit("snap");
    h.bit("export");

    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("lane import {R}/lane-a -x"));
    sw(&b, &format!("lane merge {R}/lane-b -x"));
    assert!(b.path(&format!("{R}/comp2")).is_dir(), "{}", b.bitmap());
    b.bit("lane merge-abort --silent");
    assert!(!b.path(&format!("{R}/comp2")).exists(), "{}", b.bitmap());
}
