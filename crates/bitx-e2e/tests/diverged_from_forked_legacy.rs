//! A lane diverged from the lane it was forked from (e2e/harmony/lanes/diverged-from-forked.e2e.ts): lane-b, forked
//! from lane-a, and lane-a both moved on; `status --lanes` reports lane-a's update as from-forked, and merging lane-a
//! into lane-b creates a merge snap with lane-b's head as first parent and lane-a's as second (no squash data), and
//! writes the file added on lane-a. Assertions are on state: `status --lanes --json`, `cat-component`, files.
//! Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Translation notes: `populateComponents(1, false)` is comp1 alone; `snapAllComponentsWithoutBuild('--unmodified')`
//! is `snap -u`; switches pass `-x`; `mergeLaneWithoutBuild('lane-a')` is `lane merge remote-scope/lane-a -x`.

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

struct Forked {
    h: Helper,
    head_on_lane_a: String,
    head_on_lane_b: String,
}

/// lane-a (comp1) exported; lane-b forked from it, snapped, exported; lane-a adds comp1/new-file.ts, snaps, exports;
/// back on lane-b.
fn diverged() -> Forked {
    let h = Helper::with_remote(R);
    h.bit("lane create lane-a");
    populate(&h, 1, "");
    h.bit("snap");
    h.bit("export");
    h.bit("lane create lane-b");
    h.bit("snap -u");
    h.bit("export");
    sw(&h, "switch lane-a -x");
    h.write("comp1/new-file.ts", "");
    h.bit("snap");
    let head_on_lane_a = head_of_lane(&h, "lane-a", "comp1");
    h.bit("export");
    sw(&h, "switch lane-b -x");
    let head_on_lane_b = head_of_lane(&h, "lane-b", "comp1");
    Forked {
        h,
        head_on_lane_a,
        head_on_lane_b,
    }
}

/// lane-b was forked from lane-a and they are now diverged › bit status should have the diverged component in the
/// updatesFromForked section
#[test]
fn status_lists_the_diverged_component_in_updates_from_forked() {
    let f = diverged();
    let s = f.h.json("status --lanes");
    assert_eq!(len(&s["updatesFromForked"]), 1, "{s}");
}

/// lane-b was forked from lane-a and they are now diverged › the file added on lane-a should not be on the filesystem
/// while on lane-b
#[test]
fn file_added_on_lane_a_is_absent_on_lane_b() {
    let f = diverged();
    assert!(!f.h.path("comp1/new-file.ts").exists());
}

/// lane-b was forked from lane-a and they are now diverged › merging lane-a into lane-b › should keep both parents
/// (current lane first, merged lane second) and record no squash data
#[test]
fn merge_keeps_both_parents_current_lane_first() {
    let f = diverged();
    sw(&f.h, &format!("lane merge {R}/lane-a -x"));
    let new_head = head_of_lane(&f.h, "lane-b", "comp1");
    let c = cat(&f.h, &format!("{R}/comp1@{new_head}"));
    let parents = c["parents"].as_array().unwrap_or_else(|| panic!("{c}"));
    assert_eq!(parents.len(), 2, "{c}");
    assert_eq!(parents[0], f.head_on_lane_b.as_str(), "{c}");
    assert_eq!(parents[1], f.head_on_lane_a.as_str(), "{c}");
    assert!(c.get("squashed").is_none(), "{c}");
}

/// lane-b was forked from lane-a and they are now diverged › merging lane-a into lane-b › should write the file that
/// was newly added on lane-a
#[test]
fn merge_writes_the_file_added_on_lane_a() {
    let f = diverged();
    sw(&f.h, &format!("lane merge {R}/lane-a -x"));
    assert!(f.h.path("comp1/new-file.ts").is_file());
}
