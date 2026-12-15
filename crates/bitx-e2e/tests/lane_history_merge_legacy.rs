//! Lane history with merges (e2e/harmony/lanes/lane-history-merge.e2e.ts): a fast-forward `lane merge` (no merge snap)
//! still records a history entry, whose message says "merge" and names the source lane by its full id.
//! Assertions are on `lane history --json`.
//! Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Translation notes: `laneHistoryParsed()` is `lane history --json`; `mergeLaneWithoutBuild('lane-b', '-x')` is
//! `lane merge remote-scope/lane-b -x`; switches pass `-x`.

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

/// merging a lane when the target lane is behind: lane-a snapped and exported (history recorded); lane-b forked from
/// it snaps v2 and is exported; lane-a merges lane-b (fast-forward). Returns the history before and after the merge.
fn fast_forward_merge() -> (Vec<Value>, Vec<Value>) {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("lane create lane-a");
    h.bit("snap -m \"initial snap on lane-a\"");
    h.bit("export");
    let before = h
        .json("lane history")
        .as_array()
        .cloned()
        .unwrap_or_default();
    h.bit("lane create lane-b");
    populate(&h, 2, "v2");
    h.bit("snap -m \"changes on lane-b\"");
    h.bit("export");
    sw(&h, "switch lane-a -x");
    sw(&h, &format!("lane merge {R}/lane-b -x"));
    let after = h
        .json("lane history")
        .as_array()
        .cloned()
        .unwrap_or_default();
    (before, after)
}

fn merge_entry(history: &[Value]) -> Option<&Value> {
    history
        .iter()
        .find(|e| e["message"].as_str().is_some_and(|m| m.contains("merge")))
}

/// lane history with merge operations › merging a lane when the target lane is behind (fast-forward merge, no snap) ›
/// should have added a history entry for the merge operation
#[test]
fn fast_forward_merge_adds_a_history_entry() {
    let (before, after) = fast_forward_merge();
    assert!(
        after.len() > before.len(),
        "before: {before:?}\nafter: {after:?}"
    );
}

/// lane history with merge operations › merging a lane when the target lane is behind (fast-forward merge, no snap) ›
/// should have a history entry with "merge" message
#[test]
fn fast_forward_merge_entry_says_merge() {
    let (_, after) = fast_forward_merge();
    assert!(merge_entry(&after).is_some(), "{after:?}");
}

/// lane history with merge operations › merging a lane when the target lane is behind (fast-forward merge, no snap) ›
/// should include the full source lane identifier in the merge history message
#[test]
fn fast_forward_merge_entry_names_the_full_source_lane_id() {
    let (_, after) = fast_forward_merge();
    let entry = merge_entry(&after).unwrap_or_else(|| panic!("{after:?}"));
    assert!(
        entry["message"]
            .as_str()
            .unwrap()
            .contains(&format!("{R}/lane-b")),
        "{entry}"
    );
}
