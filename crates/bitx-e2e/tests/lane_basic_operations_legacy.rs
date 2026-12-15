//! Lane basics (e2e/harmony/lanes/lane-basic-operations.e2e.ts): the uncovered `it`s: `bit lane current` prints `main`
//! on main and the full lane id on a lane; a lane created from an exported lane is fully clean in `status`.
//! Assertions are on the printed lane id and `status --json`.
//!
//! Already covered in lanes.rs: creating a new lane without any component › bit lane should show the active lane;
//! should set the remote-scope to the default-scope …; changing the tracking data › bit lane show should show the
//! changed values (`create_lane_without_component_and_lane_current`); main => lane => main => lane
//! (`main_to_lane_switch_and_on_lanes_only`); lane-a => lane-b › … lane-c › forkedFrom should be of lane-a
//! (`a_lane_from_a_new_lane_is_forked_from_the_exported_one`); switching back to lane-a › bitmap should show the lane as
//! exported (`lane_a_to_lane_b_to_lane_c`); creating components on lanes … › should add "onLanesOnly" prop
//! (`a_new_component_snapped_on_a_lane_is_on_lanes_only`); creating a new lane to a different scope than main
//! (`main_to_lane_switch_and_on_lanes_only`); bit lane current › --json on main and on a lane
//! (`create_lane_without_component_and_lane_current`).
//! Skipped: changing the tracking data › should output the changes (legacy's console wording only; the change itself
//! is asserted in lanes.rs).
//!
//! Translation notes: `expectStatusToBeClean()` is every `status --json` section empty except componentsWithIssues
//! (and bitx's warnings-only sections).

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

/// bit lane basic operations › bit lane current › when on main › should print "main"
#[test]
fn lane_current_on_main_prints_main() {
    let h = Helper::new();
    assert_eq!(h.bit("lane current").trim(), "main");
}

/// bit lane basic operations › bit lane current › when on a lane › should print the full lane id
#[test]
fn lane_current_on_a_lane_prints_the_full_lane_id() {
    let h = Helper::new();
    h.bit("lane create dev");
    let out = h.bit("lane current");
    assert!(out.trim().contains("/dev"), "{out}");
}

/// bit lane basic operations › lane-a => lane-b › bit status should be clean
#[test]
fn lane_b_from_exported_lane_a_status_is_clean() {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create lane-a");
    populate(&h, 2, "v2");
    h.bit("snap");
    h.bit("export");
    h.bit("lane create lane-b");
    let s = h.status();
    for (k, v) in s.as_object().unwrap() {
        if v.is_array() && k != "componentsWithIssues" && !k.to_lowercase().contains("warning") {
            assert_eq!(len(v), 0, "{k}: {s}");
        }
    }
}
