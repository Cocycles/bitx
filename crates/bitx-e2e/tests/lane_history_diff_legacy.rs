//! `bit lane history-diff` and history after reset (e2e/harmony/lanes/lane-history-diff.e2e.ts): `bit reset` removes
//! the lane-history entry of the reset snap (a fresh workspace sees "snap A" and "snap C", not "snap B"), and
//! history-diff with no args and with the latest id diffs against the predecessor; with the first id it refuses.
//! Assertions are on `lane history --json`, the diffed component ids and exit codes.
//! Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Translation notes: `snapAllComponentsWithoutBuild('-m "snap A"')` is `snap -m "snap A"`; `resetAll()` is
//! `reset --all`; `switchRemoteLane('dev')` is `switch remote-scope/dev -x`; `laneHistoryParsed()` is
//! `lane history --json`. The expected throw of history-diff on the first entry is a failing exit code with legacy's
//! "is the first entry and has no predecessor".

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

/// bit reset removes the lane-history entry of the reset snap: snap A → export → snap B → reset → snap C → export; a
/// fresh workspace switches to the lane. Returns it and its `lane history --json` entries.
fn history_after_reset() -> (Helper, Helper, Vec<Value>) {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("lane create dev");
    h.bit("snap -m \"snap A\"");
    h.bit("export");
    populate(&h, 2, "v2");
    h.bit("snap -m \"snap B\"");
    h.bit("reset --all");
    populate(&h, 2, "v3");
    h.bit("snap -m \"snap C\"");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("switch {R}/dev -x"));
    let entries = b
        .json("lane history")
        .as_array()
        .cloned()
        .unwrap_or_default();
    (h, b, entries)
}

/// lane history-diff › bit reset removes the lane-history entry of the reset snap › should not have a lane-history
/// entry for the reset snap
#[test]
fn reset_snap_has_no_history_entry() {
    let (_h, _b, entries) = history_after_reset();
    let messages: Vec<&str> = entries
        .iter()
        .map(|e| e["message"].as_str().unwrap_or(""))
        .collect();
    assert!(
        messages.iter().any(|m| m.contains("snap A")),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|m| m.contains("snap C")),
        "{messages:?}"
    );
    assert!(
        !messages.iter().any(|m| m.contains("snap B")),
        "{messages:?}"
    );
}

/// lane history-diff › bit reset removes the lane-history entry of the reset snap › no args: should diff latest against
/// its predecessor without errors
#[test]
fn history_diff_with_no_args() {
    let (_h, b, _) = history_after_reset();
    let out = b.bit("lane history-diff");
    assert!(out.contains("comp1") && out.contains("comp2"), "{out}");
    assert!(!out.contains("Diff failed"), "{out}");
}

/// lane history-diff › bit reset removes the lane-history entry of the reset snap › with one arg (latest id): should
/// diff against predecessor without errors
#[test]
fn history_diff_with_the_latest_id() {
    let (_h, b, entries) = history_after_reset();
    let latest = entries.last().unwrap()["id"].as_str().unwrap().to_string();
    let out = b.bit(&format!("lane history-diff {latest}"));
    assert!(out.contains("comp1") && out.contains("comp2"), "{out}");
    assert!(!out.contains("Diff failed"), "{out}");
}

/// lane history-diff › bit reset removes the lane-history entry of the reset snap › with one arg (first id): should
/// throw since it has no predecessor
#[test]
fn history_diff_with_the_first_id_refuses() {
    let (_h, b, entries) = history_after_reset();
    let first = entries[0]["id"].as_str().unwrap().to_string();
    let out = b.fails(&format!("lane history-diff {first}"));
    assert!(
        out.contains("is the first entry and has no predecessor"),
        "{out}"
    );
}
