//! Forking lanes (e2e/harmony/lanes/lane-forking.e2e.ts): a lane forked into another scope (with
//! `--fork-lane-new-scope`) exports and its id is importable; when the original lane moves on and is merged into main,
//! the fork still has status and exports; a lane whose staged snaps the remote already has from another lane exports.
//! Assertions are exit codes (legacy's cases are all "should not throw").
//! Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Translation notes: `getNewBareScope()` + `addRemoteScope(...)` is a second bare scope of the case connected to the
//! workspace, the two bare scopes knowing each other through their scope.json `remotes`; `import(x)` is `bit import x`;
//! `snapComponentWithoutBuild('comp1', '--unmodified')` is `snap comp1 -u`; `fetchAllLanes()` is `bit fetch --lanes`;
//! `mergeLaneWithoutBuild('lane-a')` is `lane merge remote-scope/lane-a` (`-x` added where legacy passes none: bitx's
//! merge installs nothing either way, the flag only skips the install step).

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

const OTHER: &str = "another-remote";

/// Write `name` → `remote_dir` into the bare scope `scope_dir`'s scope.json remotes.
fn wire(scope_dir: &Path, name: &str, remote_dir: &Path) {
    let p = scope_dir.join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][name] = Value::String(format!("file://{}", remote_dir.display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

/// setWorkspaceWithRemoteScope + another bare scope, all three knowing each other.
fn two_scopes() -> Helper {
    let h = Helper::with_remote(R);
    let other = h.remote(OTHER);
    let remote = h.root.join(R);
    wire(&remote, OTHER, &other);
    wire(&other, R, &remote);
    h
}

/// bit lane forking › multiple scopes - fork the lane and export to another scope › should be able to import the
/// forked lane with no errors
#[test]
fn forked_lane_in_another_scope_is_importable() {
    let h = two_scopes();
    populate(&h, 2, "");
    h.bit("lane create lane-a");
    h.bit("snap");
    h.bit("export");
    h.bit(&format!(
        "lane create lane-b --scope {OTHER} --fork-lane-new-scope"
    ));
    h.bit("snap comp1 -u");
    h.bit("export --fork-lane-new-scope");
    h.bit(&format!("import {OTHER}/lane-b"));
}

/// multiple scopes - fork the lane, then original lane progresses and squashed to main: lane-a (2 snaps) exported;
/// lane-b forked into the other scope (copied aside); lane-a snaps 3 more, exported, merged into main, exported; back on
/// lane-b's copy, `bit import`.
fn fork_after_original_squashed_to_main() -> Helper {
    let h = two_scopes();
    populate(&h, 2, "");
    h.bit("lane create lane-a");
    h.bit("snap");
    h.bit("snap -u");
    h.bit("export");
    h.bit(&format!(
        "lane create lane-b --scope {OTHER} --fork-lane-new-scope"
    ));
    let lane_b = snapshot(&h, "lane-b");
    sw(&h, "switch lane-a -x");
    h.bit("snap -u");
    h.bit("snap -u");
    h.bit("snap -u");
    h.bit("export");
    sw(&h, "switch main -x");
    sw(&h, &format!("lane merge {R}/lane-a -x"));
    h.bit("export");
    restore(&h, &lane_b);
    sw(&h, "import");
    h
}

/// bit lane forking › multiple scopes - fork the lane, then original lane progresses and squashed to main › should not
/// throw NoCommonSnap on bit status
#[test]
fn fork_after_original_squashed_to_main_status_works() {
    let h = fork_after_original_squashed_to_main();
    h.bit("status");
}

/// bit lane forking › multiple scopes - fork the lane, then original lane progresses and squashed to main › should be
/// able to export with no error
#[test]
fn fork_after_original_squashed_to_main_exports() {
    let h = fork_after_original_squashed_to_main();
    h.bit("export --fork-lane-new-scope --all");
}

/// bit lane forking › exporting a component on a lane when the staged snaps exist already on the remote (from another
/// lane) › bit export should not throw
#[test]
fn export_when_staged_snaps_exist_on_the_remote_from_another_lane() {
    let h = Helper::with_remote(R);
    h.bit("lane create lane-a");
    populate(&h, 1, "");
    h.bit("snap"); // snapA
    h.bit("export");
    h.bit("lane create lane-b");
    h.bit("export");
    let lane_a_first_snap = snapshot(&h, "lane-a-first-snap");
    sw(&h, "switch lane-a -x");
    h.bit("snap -u"); // snapX1
    h.bit("snap -u"); // snapX2
    h.bit("export");

    restore(&h, &lane_a_first_snap);
    sw(&h, &format!("lane merge {R}/lane-a -x"));
    sw(&h, "import");
    sw(&h, "fetch --lanes");
    h.bit("export");
}
