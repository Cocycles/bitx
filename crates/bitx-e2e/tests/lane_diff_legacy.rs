//! `bit lane diff` (e2e/harmony/lanes/lane-diff.e2e.ts): the current lane against main with no args, with `main`, with
//! `main dev`, on the remote scope after export, and a lane against another non-default lane; the redundant Id field
//! isn't diffed. Assertions are on the diffed lines (code) and which side each lane is on.
//! Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! lanes.rs's `lane_diff_against_main` checks only which components a lane diff lists; this file ports legacy's cases.
//!
//! Translation notes: legacy's unified-diff file headers `--- foo.js (main)` / `+++ foo.js (dev)` are bitx's
//! `<id> main <hash> → dev <hash>` component header and `~ foo.js` file line: asserted as the file name, the two lanes
//! in from → to order, and the exact `-`/`+` code lines. `diffLane(args, true)` (on the scope) runs `bit lane diff`
//! inside the bare remote scope directory.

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

const FOO_V2: &str = "module.exports = function foo() { return 'got foo v2'; }";
const FOO_V3: &str = "module.exports = function foo() { return 'got foo v3'; }";

/// `expect(diff)` to show foo.js going from `from` (with `old`) to `to` (with `new`).
fn expect_diff(diff: &str, from: &str, to: &str, old: &str, new: &str) {
    assert!(diff.contains("foo.js"), "{diff}");
    let header = diff
        .lines()
        .find(|l| l.contains("bar/foo") && l.contains('→'))
        .unwrap_or_else(|| panic!("no bar/foo header: {diff}"));
    let (left, right) = header.split_once('→').unwrap();
    assert!(
        left.split_whitespace().any(|w| w == from),
        "{from} isn't the from side: {header}"
    );
    assert!(
        right.split_whitespace().any(|w| w == to),
        "{to} isn't the to side: {header}"
    );
    assert!(
        diff.lines().any(|l| l.trim() == format!("-{old}")),
        "-{old}: {diff}"
    );
    assert!(
        diff.lines().any(|l| l.trim() == format!("+{new}")),
        "+{new}: {diff}"
    );
}

fn expect_main_to_dev(diff: &str) {
    expect_diff(diff, "main", "dev", FOO_FIXTURE, FOO_V2);
}

/// diffing the current lane against main: bar/foo snapped and exported on main; lane dev snaps foo v2.
fn dev_against_main() -> Helper {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("snap");
    h.bit("export");
    h.bit("lane create dev");
    h.write("bar/foo.js", FOO_V2);
    h.bit("snap");
    h
}

/// bit lane diff operations › diffing the current lane against main › with no args › should show the diff correctly
#[test]
fn no_args_shows_the_diff() {
    let h = dev_against_main();
    expect_main_to_dev(&h.bit("lane diff"));
}

/// bit lane diff operations › diffing the current lane against main › with no args › should not show the id field as
/// it is redundant
#[test]
fn no_args_does_not_diff_the_id_field() {
    let h = dev_against_main();
    let diff = h.bit("lane diff");
    assert!(
        !diff.contains("--- Id") && !diff.contains("+++ Id"),
        "{diff}"
    );
}

/// bit lane diff operations › diffing the current lane against main › with {toLane} being the default lane › should
/// show the diff correctly
#[test]
fn to_lane_main_shows_the_diff() {
    let h = dev_against_main();
    expect_main_to_dev(&h.bit("lane diff main"));
}

/// bit lane diff operations › diffing the current lane against main › with {fromLane} {toLane} › should show the diff
/// correctly
#[test]
fn from_lane_to_lane_shows_the_diff() {
    let h = dev_against_main();
    expect_main_to_dev(&h.bit("lane diff main dev"));
}

/// bit lane diff operations › diffing the current lane against main › on the scope, after exporting the lane › should
/// show the diff correctly
#[test]
fn on_the_scope_after_export_shows_the_diff() {
    let h = dev_against_main();
    h.bit("export");
    let out = Command::new(bin())
        .current_dir(h.root.join(R))
        .args(["lane", "diff", "dev"])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .output()
        .unwrap();
    let diff = strip_ansi(&format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ));
    assert!(out.status.success(), "{diff}");
    expect_main_to_dev(&diff);
}

/// bit lane diff {toLane - non default} on the workspace: dev snaps foo v2; stage, created from main, snaps foo v3;
/// `lane diff dev` on stage.
fn stage_against_dev() -> String {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("snap");
    h.bit("export");
    h.bit("lane create dev");
    h.write("bar/foo.js", FOO_V2);
    h.bit("snap");
    sw(&h, "switch main -x");
    h.bit("lane create stage");
    h.write("bar/foo.js", FOO_V3);
    h.bit("snap");
    h.bit("lane diff dev")
}

/// bit lane diff operations › bit lane diff {toLane - non default} on the workspace › should show the diff correctly
#[test]
fn non_default_to_lane_shows_the_diff() {
    let diff = stage_against_dev();
    expect_diff(&diff, "dev", "stage", FOO_V2, FOO_V3);
}

/// bit lane diff operations › bit lane diff {toLane - non default} on the workspace › should not show the id field as
/// it is redundant
#[test]
fn non_default_to_lane_does_not_diff_the_id_field() {
    let diff = stage_against_dev();
    assert!(
        !diff.contains("--- Id") && !diff.contains("+++ Id"),
        "{diff}"
    );
}
