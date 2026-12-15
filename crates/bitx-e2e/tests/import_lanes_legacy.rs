//! Importing lanes (e2e/harmony/lanes/import-lanes.e2e.ts): `bit fetch <remote>/dev --lanes` brings a lane's objects
//! without touching the workspace; `bit switch <remote>/dev` (with and without `--alias`) writes the lane's
//! components, which then run.
//! Assertions are on state: `.bitmap`, files, `cat-component`, `status --json`, `lane list --json`, the app's output.
//! Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Already covered in lanes.rs (`importing_lane_and_checking_out_by_switch_and_with_alias`,
//! `current_lane_after_switch_with_alias`): importing the lane and checking out by bit switch › .bitmap should save
//! the remote lane; bit lane should show the component in the checked out lane; bit status should show clean state;
//! .bitmap should save the component as belong to the lane; .bitmap should set the onLanesOnly for forward
//! compatibility; should save the lane object with the same hash as the original lane; switching to main › should
//! remove the lane key from the .bitmap; should switch successfully; should set the isAvailableOnCurrentLane to false;
//! and with a different local lane-name › bit lane should show the component in the checked out lane; bit lane should
//! show the checked out lane as the active one; .bitmap should save the remote lane.
//! lanes.rs's `fetching_lane_objects_without_writing_to_workspace` runs `lane fetch`; this file ports the fetching
//! describe with legacy's own `bit fetch … --lanes`.
//!
//! Translation notes: `fetchRemoteLane('dev')` is `bit fetch remote-scope/dev --lanes`; `fetchAllLanes()` is
//! `bit fetch --lanes`; `listLocalScopeParsed()` (`bit list --local-scope`, which bitx doesn't have) is read through
//! `cat-component` of each component; "bit status should show a clean state" is checked on `status --json`'s
//! sections; `listLanes()` printing "current lane - <remote>/dev" is `lane list --json`'s `currentLane`. Switches pass
//! `-x` (no install), followed by `bit link` and `bit compile` where the app has to run the components (legacy's switch
//! installs and links). legacy's `app.js` is written as `app.cjs`: bitx's workspace package.json declares `"type": "module"`.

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

/// `fixtures.appPrintComp1(remote)`.
fn app_print_comp1() -> String {
    format!("const comp1 = require('@{R}/comp1');\nconsole.log(comp1())")
}

fn run_app(h: &Helper) -> String {
    h.write("app.cjs", &app_print_comp1());
    let out = Command::new("node")
        .arg("app.cjs")
        .current_dir(&h.ws)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "node app.cjs: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// importing lanes: 3 components snapped on dev and exported; returns the workspace and the app's output.
fn exported_lane() -> (Helper, String) {
    let h = Helper::with_remote(R);
    let app_output = populate(&h, 3, "");
    h.bit("lane create dev");
    h.bit("snap");
    h.bit("export");
    (h, app_output)
}

/// fetching lanes objects: a fresh workspace runs `bit fetch remote-scope/dev --lanes`.
fn fetched(h: &Helper) -> Helper {
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("fetch {R}/dev --lanes"));
    b
}

/// import lanes › importing lanes › fetching lanes objects › should not write the components to the filesystem
#[test]
fn fetch_does_not_write_the_components() {
    let (h, _) = exported_lane();
    let b = fetched(&h);
    assert!(!b.path("components/bar/foo").exists());
    for i in 1..=3 {
        assert!(!b.path(&format!("{R}/comp{i}")).exists() && !b.path(&format!("comp{i}")).exists());
    }
}

/// import lanes › importing lanes › fetching lanes objects › bitmap should be empty
#[test]
fn fetch_leaves_the_bitmap_empty() {
    let (h, _) = exported_lane();
    let b = fetched(&h);
    let bm = b.bitmap();
    let comps: Vec<&String> = bm
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, v)| !k.starts_with('_') && !k.starts_with('$') && v.is_object())
        .map(|(k, _)| k)
        .collect();
    assert!(comps.is_empty(), "{bm}");
}

/// import lanes › importing lanes › fetching lanes objects › should import components objects on that lane
#[test]
fn fetch_imports_the_lane_component_objects() {
    let (h, _) = exported_lane();
    let b = fetched(&h);
    for i in 1..=3 {
        let head = head_of_lane(&h, "dev", &format!("comp{i}"));
        let c = cat(&b, &format!("{R}/comp{i}"));
        assert_eq!(c["name"], format!("comp{i}"), "{c}");
        b.bit(&format!("cat-object {head}"));
    }
}

/// import lanes › importing lanes › fetching lanes objects › bit status should show a clean state
#[test]
fn fetch_leaves_status_clean() {
    let (h, _) = exported_lane();
    let b = fetched(&h);
    let s = b.status();
    for (k, v) in s.as_object().unwrap() {
        if v.is_array() && !k.contains("arning") {
            assert_eq!(len(v), 0, "{k}: {s}");
        }
    }
}

/// import lanes › importing lanes › fetching lanes objects › bit fetch with no args should not throw errors
#[test]
fn fetch_lanes_with_no_args_does_not_throw() {
    let (h, _) = exported_lane();
    let b = fetched(&h);
    b.bit("fetch --lanes");
}

/// import lanes › importing lanes › importing the lane and checking out by bit switch › should write the components to
/// the filesystem
#[test]
fn switch_writes_the_components_and_they_run() {
    let (h, app_output) = exported_lane();
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("switch {R}/dev -x"));
    b.bit("link");
    b.bit("compile");
    assert_eq!(run_app(&b), app_output);
}

/// import lanes › importing lanes › importing the lane and checking out by bit switch › bit lane should show the
/// checked out lane as the active one
#[test]
fn switch_makes_the_remote_lane_current() {
    let (h, _) = exported_lane();
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("switch {R}/dev -x"));
    let lanes = b.json("lane list");
    assert!(
        lanes["currentLane"] == "dev" || lanes["currentLane"] == format!("{R}/dev"),
        "{lanes}"
    );
    let cur = b.json("lane current");
    assert_eq!(cur["name"], "dev", "{cur}");
    assert_eq!(cur["scope"], R, "{cur}");
}

/// import lanes › importing lanes › importing the lane and checking out with a different local lane-name › should
/// write the components to the filesystem
#[test]
fn switch_with_alias_writes_the_components_and_they_run() {
    let (h, app_output) = exported_lane();
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("switch {R}/dev --alias my-new-lane -x"));
    b.bit("link");
    b.bit("compile");
    assert_eq!(run_app(&b), app_output);
}
