//! Lane merge edge cases (e2e/harmony/lanes/merge-lanes-edge-cases.e2e.ts): merging diverged lanes into main (with
//! `--tag`, squashed or not), a file deleted on one side and modified on the other, squash data kept across
//! re-imports, merges whose history isn't local, a merge that introduces a component to a lane, forked lanes from
//! another scope, and `--squash` between lanes. Assertions are on state (`cat-component`, `cat-lane`, `.bitmap`,
//! `status --json`, files, exit codes). Cases whose scenario hits a bitx bug or a missing flag are kept with
//! `#[ignore = "bitx bug: …"]` / `#[ignore = "bitx missing: …"]`.
//!
//! Translation notes: `mergeLane(…)` (as opposed to `mergeLaneWithoutBuild`) appends `--build`; where the build is
//! incidental to the case ("should not throw") it is dropped (bitx builds on Ripple after export). Where it is the
//! point of the case ("auto-snap during merge when the snap is failing") the case is kept, ignored as missing.
//! `mergeLaneWithoutBuild('dev')` passes `<remote>/dev`. `reInitWorkspace()` + `addRemoteScope()` is a second
//! workspace of the case connected to the remote. `catLane(lane, remotePath)` (reading the lane in the bare remote
//! scope) is read as `lane show <remote>/<lane> --remote --json`.
//!
//! Skipped (console wording only): when a file was deleted on the other lane but exist current and on the base ›
//! (fast-forward / diverged) › should indicate that this file was removed in the output (2 cases; the file removal
//! itself is asserted).

use crate::common;

use common::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const R: &str = "remote-scope";

// ---------------------------------------------------------------- helpers

/// Wait for bitx's detached background work (refresh-heads, __complete-fetch) so a snapshot doesn't race it.
fn settle() {
    settle_all();
}

/// `bit switch …` / `bit lane merge …` / `bit export`, then `settle`.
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

/// `catComponent(id)`: the ModelComponent, or with `@version` the Version object.
fn cat(h: &Helper, id: &str) -> Value {
    h.json(&format!("cat-component {id}"))
}

/// `getHead(id)`.
fn head(h: &Helper, id: &str) -> String {
    cat(h, id)["head"]
        .as_str()
        .unwrap_or_else(|| panic!("no head for {id}"))
        .to_string()
}

/// `catLane(lane)`.
fn cat_lane(h: &Helper, lane: &str) -> Value {
    let out = h.bit(&format!("cat-lane {lane}"));
    serde_json::from_str(&out[out.find('{').unwrap()..])
        .unwrap_or_else(|e| panic!("cat-lane {lane}: {e}\n{out}"))
}

/// `getHeadOfLane(lane, name)`.
fn head_of_lane(h: &Helper, lane: &str, name: &str) -> String {
    let l = cat_lane(h, lane);
    l["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"]["name"] == name)
        .and_then(|c| c["head"].as_str())
        .unwrap_or_else(|| panic!("{name} not in lane {lane}: {l}"))
        .to_string()
}

fn len(v: &Value) -> usize {
    v.as_array().map_or(0, |a| a.len())
}

/// `setWorkspaceWithRemoteScope` + `populateComponents(n)` + `tag` + `export`.
fn exported_main(n: usize) -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, n);
    h.bit("tag");
    sw(&h, "export");
    h
}

// ---------------------------------------------------------------- merge a diverged lane into main with --tag

/// merge lanes - edge cases › merge a diverged lane into main with --tag › should merge-tag instead of merge-snap;
/// expect head to have two parents
#[test]
fn merge_diverged_lane_into_main_with_tag() {
    let h = exported_main(1);
    h.bit("lane create dev");
    h.bit("snap --unmodified");
    sw(&h, "switch main");
    h.bit("tag --unmodified");
    sw(&h, &format!("lane merge {R}/dev --no-squash --tag"));
    let cmp = cat(&h, "comp1");
    assert!(cmp["versions"].get("0.0.3").is_some(), "{cmp}");
    assert_eq!(cmp["versions"]["0.0.3"], cmp["head"], "{cmp}");
    let head_ver = cat(&h, "comp1@latest");
    assert_eq!(len(&head_ver["parents"]), 2, "{head_ver}");
}

// ---------------------------------------------------------------- auto-snap during merge when the snap is failing

/// merge lanes - edge cases › auto-snap during merge when the snap is failing › should not change the .bitmap with
/// the failed-snap version
#[test]
#[ignore = "bitx missing: lane merge --build"]
fn auto_snap_during_merge_when_the_snap_is_failing() {
    let h = exported_main(1);
    h.bit("lane create dev");
    h.bit("snap --unmodified");
    sw(&h, "switch main");
    h.bit("tag --unmodified");
    // this will fail the build
    h.bit("deps set comp1 non-exist-pkg@123.123.123");
    sw(
        &h,
        &format!("lane merge {R}/dev --no-squash --ignore-config-changes --build"),
    );
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2");
}

// ---------------------------------------------------------------- merge to an empty lane whose .bitmap has the component

/// merge lanes - edge cases › merge lane with comp-1 to an empty lane with .bitmap has the component › should merge
#[test]
fn merge_lane_into_an_empty_lane_whose_bitmap_has_the_component() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create dev");
    h.bit("snap");
    sw(&h, "export");
    sw(&h, "switch main");
    h.bit("lane create dev2");
    sw(&h, &format!("lane merge {R}/dev"));
    assert_eq!(len(&h.json("list")), 1, "{}", h.json("list"));
}

// ---------------------------------------------------------------- head is a tag on main, unchanged on the lane

/// merge lanes - edge cases › merge from main when a component head is a tag on main and was not changed on lane ›
/// bit status should not throw
#[test]
fn merge_from_main_when_head_is_a_tag_unchanged_on_lane() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    h.populate_in(R, 3);
    h.bit("snap");
    sw(&h, "export");
    sw(&h, "switch main -x");
    sw(&h, &format!("lane merge {R}/dev -x"));
    h.bit("tag");
    sw(&h, "export");
    sw(&h, "switch dev -x");
    sw(&h, &format!("lane merge {R}/main -x"));
    h.bit("status");
}

// ---------------------------------------------------------------- file in base, deleted on lane, modified on main

const CONFLICTED: &str = "comp1/foo.js";

fn deleted_on_lane_modified_on_main() -> (Helper, PathBuf) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.write(CONFLICTED, "");
    h.bit("tag");
    sw(&h, "export");
    h.bit("lane create dev");
    h.remove(CONFLICTED);
    h.bit("snap");
    sw(&h, "export");
    sw(&h, "switch main -x");
    h.write(CONFLICTED, "console.log(\"hello\")");
    h.bit("tag");
    sw(&h, "export");
    let before = snapshot(&h, "before-merge");
    (h, before)
}

/// merge lanes - edge cases › conflict when the same file exist in base, deleted on the lane and modified on main ›
/// when the lane is merged to main, so currently on the FS the file exits › should not remove the file
#[test]
fn deleted_on_lane_modified_on_main_merge_lane_to_main() {
    let (h, _) = deleted_on_lane_modified_on_main();
    sw(
        &h,
        &format!("lane merge {R}/dev --no-squash --no-auto-snap -x"),
    );
    assert!(h.path(CONFLICTED).is_file());
}

/// merge lanes - edge cases › conflict when the same file exist in base, deleted on the lane and modified on main ›
/// when main is merged to the lane, so currently on the FS the file is removed › should add the file
#[test]
fn deleted_on_lane_modified_on_main_merge_main_to_lane() {
    let (h, before) = deleted_on_lane_modified_on_main();
    restore(&h, &before);
    sw(&h, "switch dev -x");
    sw(&h, &format!("lane merge {R}/main --no-auto-snap -x"));
    assert!(h.path(CONFLICTED).is_file());
}

// ---------------------------------------------------------------- squashed Version re-imported

fn squashed_then_reimported() -> (Helper, Helper) {
    let h = exported_main(3);
    h.bit("lane create dev");
    for _ in 0..3 {
        h.bit(&format!("snap \"{R}/comp1, {R}/comp2\" --unmodified"));
    }
    sw(&h, "export");
    let w = h.another_workspace("ws2", R);
    sw(&w, &format!("lane merge {R}/dev -x"));
    let head = head(&w, &format!("{R}/comp1"));
    // because comp3 is missing, this re-fetches comp1 with all its dependencies, which could override the version objects
    w.bit(&format!("import {R}/comp1@{head} --objects --fetch-deps"));
    (h, w)
}

/// merge lanes - edge cases › merging from a lane to main when it changed Version object with squashed property and
/// then re-imported it › should not override the squashed property
#[test]
fn squashed_version_survives_reimport() {
    let (_h, w) = squashed_then_reimported();
    let comp = cat(&w, &format!("{R}/comp1@latest"));
    assert!(comp.get("squashed").is_some(), "{comp}");
    assert_eq!(len(&comp["modified"]), 1, "{comp}");
}

/// merge lanes - edge cases › merging from a lane to main when it changed Version object with squashed property and
/// then re-imported it › bit export should not throw
#[test]
fn squashed_version_reimported_then_export() {
    let (_h, w) = squashed_then_reimported();
    w.bit("export");
}

// ---------------------------------------------------------------- long history which does not exist locally

fn long_history_not_local() -> (Helper, Helper, PathBuf) {
    let h = exported_main(3);
    h.bit("lane create dev");
    for _ in 0..3 {
        h.bit("snap --unmodified");
    }
    sw(&h, "export");
    let w = h.another_workspace("ws2", R);
    w.bit(&format!("import {R}/comp3"));
    let before = snapshot(&w, "before-merge");
    (h, w, before)
}

/// merge lanes - edge cases › merging from a lane to main when it has a long history which does not exist locally ›
/// merging one component › should not throw
#[test]
fn long_history_not_local_merge_one_component() {
    let (_h, w, _) = long_history_not_local();
    sw(&w, &format!("lane merge {R}/dev {R}/comp3 --no-squash -x"));
}

/// merge lanes - edge cases › merging from a lane to main when it has a long history which does not exist locally ›
/// merging the entire lane › bit export should not throw
#[test]
fn long_history_not_local_merge_entire_lane_then_export() {
    let (_h, w, before) = long_history_not_local();
    restore(&w, &before);
    sw(&w, &format!("lane merge {R}/dev --no-squash -x"));
    w.bit("export");
}

// ---------------------------------------------------------------- merge introduces a new component to a lane

/// merge lanes - edge cases › merge introduces a new component to a lane › should update the remote lane with the
/// newly merged component
#[test]
fn merge_introduces_a_new_component_to_a_lane() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create lane-a");
    h.bit("snap");
    sw(&h, "export");
    h.bit("lane create lane-b");
    h.populate_in(R, 2);
    h.bit("snap");
    sw(&h, "export");
    sw(&h, "switch lane-a -x");
    sw(&h, &format!("lane merge {R}/lane-b -x"));
    sw(&h, "export");
    let lane = h.json(&format!("lane show {R}/lane-a --remote"));
    let comps = if lane["components"].is_array() {
        lane["components"].clone()
    } else {
        lane[0]["components"].clone()
    };
    assert_eq!(len(&comps), 2, "{lane}");
}

// ---------------------------------------------------------------- forked-new-lane from another scope

/// Add `name` → `dir` to the remotes of the bare scope `scope_dir` (`addRemoteScope(dir, scopePath)`).
fn connect_bare(scope_dir: &PathBuf, name: &str, dir: &PathBuf) {
    let p = scope_dir.join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][name] = Value::String(format!("file://{}", dir.display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

/// `workspaceJsonc.addDefaultScope(scope)`.
fn set_default_scope(h: &Helper, scope: &str) {
    let text = h.read("workspace.jsonc");
    let i = text
        .find("\"defaultScope\"")
        .expect("defaultScope in workspace.jsonc");
    let start = i + text[i..].find(':').unwrap() + 1;
    let q1 = start + text[start..].find('"').unwrap();
    let q2 = q1 + 1 + text[q1 + 1..].find('"').unwrap();
    h.write(
        "workspace.jsonc",
        &format!("{}\"{scope}\"{}", &text[..q1], &text[q2 + 1..]),
    );
}

/// merge lanes - edge cases › merge from main when on a forked-new-lane from another scope › should not throw
/// ComponentNotFound on export
#[test]
fn merge_from_main_on_a_forked_new_lane_from_another_scope() {
    const ANOTHER: &str = "another-remote";
    let h = Helper::with_remote(R);
    let remote_path = h.root.join(R);
    let another_path = h.remote(ANOTHER);
    connect_bare(&another_path, R, &remote_path);
    connect_bare(&remote_path, ANOTHER, &another_path);

    h.populate_in(R, 1);
    h.bit("tag");
    sw(&h, "export");
    let main_ws = snapshot(&h, "main");

    set_default_scope(&h, ANOTHER);
    h.bit("lane create lane-a");
    h.bit("snap --unmodified");
    sw(&h, "export");
    h.bit("lane create lane-b");
    let lane_b_ws = snapshot(&h, "lane-b");

    restore(&h, &main_ws);
    sw(&h, &format!("lane merge {ANOTHER}/lane-a -x"));
    h.bit("snap --unmodified");
    h.bit("snap --unmodified");
    h.bit("tag --unmodified");
    sw(&h, "export");

    restore(&h, &lane_b_ws);
    h.bit("snap --unmodified");
    sw(&h, &format!("lane merge main {R}/comp1 -x"));
    h.bit("export");
}

// ---------------------------------------------------------------- out-of-date component from another lane

/// merge lanes - edge cases › merge an out-of-date component from another lane › should not show the component as
/// pending-merge
#[test]
fn merge_an_out_of_date_component_from_another_lane() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    sw(&h, "export");
    let main_ws = snapshot(&h, "main");
    h.bit("lane create lane-a");
    h.bit("snap --unmodified");
    sw(&h, "export");
    restore(&h, &main_ws);
    h.bit("tag --unmodified");
    h.bit("tag --unmodified");
    sw(&h, "export");
    let w = h.another_workspace("ws2", R);
    w.bit("lane create lane-b");
    sw(&w, &format!("lane merge {R}/lane-a -x"));
    w.bit(&format!("import {R}/comp1 --all-history --objects"));
    assert_eq!(
        len(&w.status()["mergePendingComponents"]),
        0,
        "{}",
        w.status()
    );
}

// ---------------------------------------------------------------- --squash from one lane to another

/// merge lanes - edge cases › merge from one lane to another with --squash › bit log should not include previous
/// versions from lane-b; Version object should include the squash data
#[test]
fn merge_lane_to_lane_with_squash() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create lane-a");
    h.bit("snap");
    sw(&h, "export");
    h.bit("lane create lane-b");
    h.bit("snap --unmodified"); // should not be part of the history
    h.bit("snap --unmodified");
    let previous_snap_lane_b = head_of_lane(&h, "lane-b", "comp1");
    h.bit("snap --unmodified");
    let head_lane_b = head_of_lane(&h, "lane-b", "comp1");
    sw(&h, "export");
    sw(&h, "switch lane-a -x");
    sw(&h, &format!("lane merge {R}/lane-b --squash -x"));

    let log = h.bit("log comp1");
    assert!(!log.contains(&previous_snap_lane_b), "{log}");
    assert!(!log.contains(&previous_snap_lane_b[..9]), "{log}");

    let v = cat(&h, &format!("{R}/comp1@{head_lane_b}"));
    assert!(v.get("squashed").is_some(), "{v}");
    assert_eq!(v["squashed"]["laneId"]["name"], "lane-b", "{v}");
    assert_eq!(len(&v["squashed"]["previousParents"]), 1, "{v}");
    assert_eq!(
        v["squashed"]["previousParents"][0],
        previous_snap_lane_b.as_str(),
        "{v}"
    );
}

// ---------------------------------------------------------------- --squash lane to lane when it has history in main

/// merge lanes - edge cases › merge from one lane to another with --squash when it has history in main › bit status
/// should not throw; Version object should have the main head as the parent and hold the squash data
#[test]
fn merge_lane_to_lane_with_squash_with_history_in_main() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    let main_head = head(&h, "comp1");
    sw(&h, "export");
    h.bit("lane create lane-a");
    h.bit("snap --unmodified"); // should not be part of the history
    let previous_snap_lane_a = head_of_lane(&h, "lane-a", "comp1");
    h.bit("snap --unmodified");
    sw(&h, "export");

    let w = h.another_workspace("ws2", R);
    w.bit("lane create lane-b");
    sw(&w, &format!("lane merge {R}/lane-a --squash -x"));
    let head_lane_b = head_of_lane(&w, "lane-b", "comp1");

    w.bit("status");
    let v = cat(&w, &format!("{R}/comp1@{head_lane_b}"));
    assert_eq!(len(&v["parents"]), 1, "{v}");
    assert_eq!(v["parents"][0], main_head.as_str(), "{v}");
    assert_eq!(v["squashed"]["laneId"]["name"], "lane-a", "{v}");
    assert_eq!(len(&v["squashed"]["previousParents"]), 1, "{v}");
    assert_eq!(
        v["squashed"]["previousParents"][0],
        previous_snap_lane_a.as_str(),
        "{v}"
    );
}

// ---------------------------------------------------------------- file deleted on the other lane, exists current + base

fn deleted_on_other_lane() -> (Helper, PathBuf) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.write("comp1/foo.js", "");
    h.bit("tag");
    sw(&h, "export");
    h.bit("lane create lane-a");
    h.remove("comp1/foo.js");
    h.bit("snap");
    sw(&h, "export");
    sw(&h, "switch main -x");
    let before = snapshot(&h, "before-merge");
    (h, before)
}

/// merge lanes - edge cases › when a file was deleted on the other lane but exist current and on the base › when main
/// is still at the base (fast-forward) › should remove this file from the filesystem
#[test]
fn deleted_on_other_lane_fast_forward() {
    let (h, _) = deleted_on_other_lane();
    sw(&h, &format!("lane merge {R}/lane-a -x --no-auto-snap"));
    assert!(!h.path("comp1/foo.js").exists());
}

/// merge lanes - edge cases › when a file was deleted on the other lane but exist current and on the base › when both
/// lanes are diverged › should remove this file from the filesystem
#[test]
fn deleted_on_other_lane_diverged() {
    let (h, before) = deleted_on_other_lane();
    restore(&h, &before);
    h.bit("tag --unmodified");
    sw(&h, "export");
    sw(
        &h,
        &format!("lane merge {R}/lane-a -x --no-auto-snap --no-squash"),
    );
    assert!(!h.path("comp1/foo.js").exists());
}
