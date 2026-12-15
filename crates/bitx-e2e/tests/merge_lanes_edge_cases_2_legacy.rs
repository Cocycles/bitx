//! Lane merge edge cases, part 2 (e2e/harmony/lanes/merge-lanes-edge-cases-2.e2e.ts): a naming conflict introduced
//! by a merge, history connected only through squash data, case-only file renames, a snap of an existing tag in
//! `.bitmap`, a file added on both sides, a component that was a package before, `lane merge-move`, `--no-snap` vs
//! `--no-auto-snap`, and `--detach-head`. Assertions are on state (`cat-component`, `cat-lane`, `cat-object`,
//! `status --json`, `show --json`, `.bitmap`, workspace.jsonc, files, exit codes). Cases whose scenario hits a bitx
//! bug or a missing command/flag are kept with `#[ignore = "bitx bug: …"]` / `#[ignore = "bitx missing: …"]`.
//!
//! Translation notes: `mergeLane(…)` appends `--build`, incidental in every case here ("should not throw"), so it is
//! dropped (bitx builds on Ripple after export). `mergeLaneWithoutBuild('x')` passes `<remote>/x`. `importLane(l)` is
//! `lane import <remote>/l`. `reInitWorkspace()` + `addRemoteScope()` is a second workspace of the case.
//! `populateComponents(n, rewire, str)` is `populate_str` (requires by package name, like a rewired workspace).
//! `getCompDepsIdsFromData('comp1')[0]` reads the comp2 entry (bitx lists env packages in the same array, so index 0
//! isn't the component dependency). File existence on a case-insensitive FS (macOS) is checked by the exact directory
//! entry name, so a case-only rename is really asserted.
//!
//! Skipped:
//! - multiple files, some are not changes › expect to have all files as unchanged, not updated (switch, and merge the
//!   lane): console wording only (2 cases).
//! - merge with --build --loose › should succeed despite test failures / should indicate that the test failed: runs the
//!   jest pipeline in capsules and asserts console text (2 cases).

use crate::common;

use common::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const R: &str = "remote-scope";
const DEP_RESOLVER: &str = "teambit.dependencies/dependency-resolver";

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

/// The lane entry of component `name` in `catLane(lane)`.
fn lane_comp(h: &Helper, lane: &str, name: &str) -> Value {
    let l = cat_lane(h, lane);
    l["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"]["name"] == name)
        .cloned()
        .unwrap_or_else(|| panic!("{name} not in lane {lane}: {l}"))
}

/// `getHeadOfLane(lane, name)`.
fn head_of_lane(h: &Helper, lane: &str, name: &str) -> String {
    lane_comp(h, lane, name)["head"]
        .as_str()
        .unwrap()
        .to_string()
}

/// `catObject(hash, true)`.
fn cat_object(h: &Helper, hash: &str) -> Value {
    let out = h.bit(&format!("cat-object {hash}"));
    serde_json::from_str(&out[out.find('{').unwrap()..])
        .unwrap_or_else(|e| panic!("cat-object {hash}: {e}\n{out}"))
}

fn len(v: &Value) -> usize {
    v.as_array().map_or(0, |a| a.len())
}

/// `populateComponents(n, true, str)` over already-tracked components: new contents (comp1 requires comp2 … by package
/// name), each carrying `str`.
fn populate_str(h: &Helper, n: usize, s: &str) {
    for i in 1..=n {
        let body = if i == n {
            format!("module.exports = () => 'comp{i}{s}';")
        } else {
            let next = i + 1;
            format!("const comp{next} = require('@{R}/comp{next}');\nmodule.exports = () => 'comp{i}{s} and ' + comp{next}();")
        };
        h.write(&format!("comp{i}/index.js"), &body);
    }
    h.bit("link");
}

/// `expectFileToExist(relative)`, by the exact directory entry name (macOS's FS is case-insensitive).
fn exists_exact(h: &Helper, relative: &str) -> bool {
    let p = h.path(relative);
    let name = p.file_name().unwrap().to_string_lossy().to_string();
    fs::read_dir(p.parent().unwrap())
        .map(|d| d.flatten().any(|e| e.file_name().to_string_lossy() == name))
        .unwrap_or(false)
}

/// Ids in a `status --json` section.
fn section(h: &Helper, key: &str) -> Vec<String> {
    let s = h.status();
    s[key]
        .as_array()
        .unwrap_or_else(|| panic!("status has no {key}: {s}"))
        .iter()
        .map(|e| {
            e.as_str()
                .map(str::to_string)
                .unwrap_or_else(|| e["id"].as_str().unwrap_or_default().to_string())
        })
        .collect()
}

/// `showAspectConfig(id, dependency-resolver).data.dependencies`.
fn deps_data(h: &Helper, id: &str) -> Vec<Value> {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|s| s["title"] == "configuration")
        .and_then(|s| s["json"].as_array().cloned())
        .into_iter()
        .flatten()
        .find(|c| c["id"] == DEP_RESOLVER)
        .unwrap_or_else(|| panic!("no {DEP_RESOLVER} config in show {id}: {show}"))["data"]
        ["dependencies"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// workspace.jsonc without its comments.
fn strip_jsonc(s: &str) -> String {
    let (mut out, mut chars) = (String::new(), s.chars().peekable());
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

fn workspace_jsonc(h: &Helper) -> Value {
    serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap()
}

/// `workspaceJsonc.addPolicyToDependencyResolver(policy)`: a shallow assign into the policy.
fn add_policy(h: &Helper, policy: Value) {
    let mut v = workspace_jsonc(h);
    if !v[DEP_RESOLVER].is_object() {
        v[DEP_RESOLVER] = json!({});
    }
    if !v[DEP_RESOLVER]["policy"].is_object() {
        v[DEP_RESOLVER]["policy"] = json!({});
    }
    for (k, val) in policy.as_object().unwrap() {
        v[DEP_RESOLVER]["policy"][k] = val.clone();
    }
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `npm.addFakeNpmPackage(name, version)`: a package in node_modules, not installed.
fn fake_package(h: &Helper, name: &str, version: &str) {
    h.write(&format!("node_modules/{name}/index.js"), "");
    h.write(
        &format!("node_modules/{name}/package.json"),
        &serde_json::to_string_pretty(&json!({"name": name, "version": version})).unwrap(),
    );
}

// ---------------------------------------------------------------- naming conflict introduced during the merge

/// merge lanes - edge cases (part 2) › naming conflict introduced during the merge › should merge without error by
/// prefix "_1" to the dir-name
#[test]
fn naming_conflict_introduced_during_the_merge() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create lane-a");
    h.bit("snap");
    sw(&h, "export");
    h.bit("lane create lane-b");
    h.write("comp1-foo/index.ts", "");
    h.bit("add comp1-foo --id comp1/foo");
    h.bit("snap");
    sw(&h, "export");

    let w = h.another_workspace("ws2", R);
    sw(&w, &format!("lane import {R}/lane-a"));
    sw(&w, &format!("lane merge {R}/lane-b -x"));
    assert!(
        w.path(&format!("{R}/comp1_1")).is_dir(),
        "{}",
        w.read(".bitmap")
    );
}

// ---------------------------------------------------------------- squash to main, then main to a lane forked from it

/// merge lanes - edge cases (part 2) › merge lane-a to main with squashing then from main to lane-b which forked from
/// lane-a › bit-lane-merge should not throw
#[test]
fn squash_lane_to_main_then_main_to_a_lane_forked_from_it() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create lane-a");
    h.bit("snap");
    sw(&h, "export");
    h.bit("lane create lane-b");
    h.bit("snap --unmodified");
    sw(&h, "export");
    sw(&h, "switch lane-a -x");
    h.bit("snap --unmodified");
    sw(&h, "export");
    sw(&h, "switch main -x");
    sw(&h, &format!("lane merge {R}/lane-a -x"));
    h.bit("tag");
    sw(&h, "export");
    sw(&h, "switch lane-b -x");
    sw(&h, &format!("lane merge {R}/main -x --no-auto-snap"));
}

// ---------------------------------------------------------------- renaming files from uppercase to lowercase

fn upper_to_lower() -> (Helper, PathBuf) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create lane-a");
    h.write("comp1/Foo.js", "");
    h.bit("snap");
    sw(&h, "export");
    h.bit("lane create lane-b");
    h.remove("comp1/Foo.js");
    h.write("comp1/foo.js", "");
    h.bit("snap");
    sw(&h, "export");
    let after_export = snapshot(&h, "after-export");
    (h, after_export)
}

/// merge lanes - edge cases (part 2) › renaming files from uppercase to lowercase › merging › should get the rename
/// from the other lane
#[test]
fn upper_to_lower_rename_merging() {
    let (h, _) = upper_to_lower();
    let w = h.another_workspace("ws2", R);
    sw(&w, &format!("lane import {R}/lane-a -x"));
    sw(&w, &format!("lane merge {R}/lane-b -x"));
    assert!(
        exists_exact(&w, &format!("{R}/comp1/foo.js")),
        "{:?}",
        fs::read_dir(w.path(&format!("{R}/comp1")))
            .map(|d| d.flatten().map(|e| e.file_name()).collect::<Vec<_>>())
    );
}

/// merge lanes - edge cases (part 2) › renaming files from uppercase to lowercase › switching › should remove the file
/// from the current lane and write the file according to the switch-to lane
#[test]
fn upper_to_lower_rename_switching() {
    let (h, after_export) = upper_to_lower();
    restore(&h, &after_export);
    sw(&h, "switch lane-a -x");
    assert!(
        exists_exact(&h, "comp1/Foo.js"),
        "{:?}",
        fs::read_dir(h.path("comp1"))
            .map(|d| d.flatten().map(|e| e.file_name()).collect::<Vec<_>>())
    );
}

// ---------------------------------------------------------------- main ahead: a snap of an existing tag in .bitmap

fn main_ahead_snap_of_a_tag() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag");
    sw(&h, "export");
    h.bit("lane create lane-a");
    h.bit("snap --unmodified");
    sw(&h, "export");
    sw(&h, "switch main -x");
    sw(&h, &format!("lane merge {R}/lane-a -x"));
    h.bit("tag --unmodified");
    sw(&h, "export");
    sw(&h, "switch lane-a -x");
    sw(&h, &format!("lane merge {R}/main -x"));
    h
}

/// merge lanes - edge cases (part 2) › merging from main when main is ahead so then a snap of an existing tag is in
/// .bitmap › bit status should not show the component as modified; the dependency should use the tag not the snap
#[test]
fn main_ahead_snap_of_a_tag_status_and_deps() {
    let h = main_ahead_snap_of_a_tag();
    assert_eq!(section(&h, "modifiedComponents").len(), 0, "{}", h.status());
    let deps = deps_data(&h, "comp1");
    let comp2 = deps
        .iter()
        .find(|d| {
            d["id"]
                .as_str()
                .is_some_and(|i| i.starts_with(&format!("{R}/comp2")))
        })
        .unwrap_or_else(|| panic!("{deps:?}"));
    assert_eq!(comp2["id"], format!("{R}/comp2@0.0.2").as_str(), "{deps:?}");
}

/// merge lanes - edge cases (part 2) › merging from main when main is ahead so then a snap of an existing tag is in
/// .bitmap › snapping the dependent › should save the dependency with tag, not snap
#[test]
fn main_ahead_snap_of_a_tag_snapping_the_dependent() {
    let h = main_ahead_snap_of_a_tag();
    h.bit("snap comp1");
    let comp1 = cat(&h, &format!("{R}/comp1@latest"));
    assert_eq!(
        comp1["dependencies"][0]["id"]["version"], "0.0.2",
        "{comp1}"
    );
    assert_eq!(
        comp1["flattenedDependencies"][0]["version"], "0.0.2",
        "{comp1}"
    );
    let dr = comp1["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == DEP_RESOLVER)
        .unwrap_or_else(|| panic!("{comp1}"));
    let dep = dr["data"]["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"].as_str().is_some_and(|i| i.contains("comp2")))
        .unwrap_or_else(|| panic!("{dr}"));
    assert_eq!(dep["version"], "0.0.2", "{dep}");
}

// ---------------------------------------------------------------- a file exists in local and others but not in base

/// merge lanes - edge cases (part 2) › when a file exists in local and others but not in base › should write the file
/// with the conflicts
#[test]
fn file_in_local_and_other_but_not_in_base() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    sw(&h, "export");
    let main_ws = snapshot(&h, "main");
    h.bit("lane create dev");
    h.write("comp1/foo.js", "on-lane");
    h.bit("snap");
    sw(&h, "export");
    restore(&h, &main_ws);
    h.write("comp1/foo.js", "on-main");
    h.bit("tag");
    sw(&h, "export");
    sw(
        &h,
        &format!("lane merge {R}/dev -x --no-squash --auto-merge-resolve=manual"),
    );
    let foo = h.read("comp1/foo.js");
    assert!(foo.contains("<<<<<<<"), "{foo}");
}

// ---------------------------------------------------------------- component newly introduced, a package before

/// merge lanes - edge cases (part 2) › merging lane with a component newly introduced where it was a package before ›
/// should remove the package from workspace.jsonc
#[test]
fn merged_component_was_a_package_before() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create lane-a");
    h.bit("snap");
    sw(&h, "export");
    let lane_a_ws = snapshot(&h, "lane-a");
    sw(&h, "switch main");
    sw(&h, &format!("lane merge {R}/lane-a -x"));
    sw(&h, "export");
    h.populate_in(R, 2);
    h.bit("tag");
    sw(&h, "export");
    h.bit("lane create lane-b");
    h.bit("snap --unmodified");
    sw(&h, "export");
    let comp2_pkg = format!("@{R}/comp2");
    restore(&h, &lane_a_ws);
    fake_package(&h, &comp2_pkg, "0.0.1");
    add_policy(
        &h,
        json!({ "dependencies": { comp2_pkg.clone(): "0.0.1" } }),
    );

    sw(&h, &format!("lane merge {R}/lane-b -x"));
    let policy = workspace_jsonc(&h)[DEP_RESOLVER]["policy"].clone();
    assert!(policy["dependencies"].get(&comp2_pkg).is_none(), "{policy}");
}

// ---------------------------------------------------------------- bit lane merge-move

/// merge lanes - edge cases (part 2) › bit lane merge-move command › should create a new lane; the new lane should
/// have the new local snaps created on the original lane; the new lane should have the same components as the
/// original lane; the filesystem should stay the same; the original lane should be reverted to the before-merge state
#[test]
fn lane_merge_move() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("tag");
    sw(&h, "export");
    h.bit("lane create dev");
    populate_str(&h, 3, "on-lane");
    h.bit("snap");
    sw(&h, "export");
    sw(&h, "switch main -x");
    populate_str(&h, 3, "on-main");
    h.bit("tag");
    sw(&h, "export");
    sw(&h, "switch dev -x");
    sw(&h, &format!("lane merge {R}/main -x --manual"));
    populate_str(&h, 3, "fixed-conflicts");
    let old_snap_comp1 = head_of_lane(&h, "dev", "comp1");
    let snap_comp2 = head_of_lane(&h, "dev", "comp2");
    h.bit("snap comp1");
    let new_snap_comp1 = head_of_lane(&h, "dev", "comp1");
    h.bit("lane merge-move new-lane");

    assert_eq!(h.json("lane list")["currentLane"], "new-lane");
    let lane = cat_lane(&h, "new-lane");
    assert_eq!(len(&lane["components"]), 3, "{lane}");
    assert_eq!(
        lane_comp(&h, "new-lane", "comp1")["head"],
        new_snap_comp1.as_str()
    );
    assert_eq!(
        lane_comp(&h, "new-lane", "comp2")["head"],
        snap_comp2.as_str()
    );
    assert!(h.read("comp1/index.js").contains("fixed-conflicts"));
    assert!(h.read("comp2/index.js").contains("fixed-conflicts"));
    assert_eq!(
        lane_comp(&h, "dev", "comp1")["head"],
        old_snap_comp1.as_str()
    );
}

// ---------------------------------------------------------------- --no-snap vs --no-auto-snap

struct NoSnap {
    h: Helper,
    before_merge: PathBuf,
    snap_lane_a: String,
    snap_lane_b: String,
}

fn no_snap_vs_no_auto_snap() -> NoSnap {
    let h = Helper::with_remote(R);
    h.bit("lane create lane-a");
    h.populate_in(R, 1);
    h.bit("snap");
    let snap_lane_a = head_of_lane(&h, "lane-a", "comp1");
    sw(&h, "export");
    h.bit("lane create lane-b");
    populate_str(&h, 1, "from-lane-b");
    h.bit("snap");
    let snap_lane_b = head_of_lane(&h, "lane-b", "comp1");
    sw(&h, "export");
    sw(&h, "switch lane-a -x");
    let before_merge = snapshot(&h, "before-merge");
    NoSnap {
        h,
        before_merge,
        snap_lane_a,
        snap_lane_b,
    }
}

/// merge lanes - edge cases (part 2) › --no-snap vs --no-auto-snap › with --no-auto-snap › should update current lane
/// according to the merged one; should not leave the components as modified
#[test]
fn merge_with_no_auto_snap() {
    let s = no_snap_vs_no_auto_snap();
    let h = &s.h;
    sw(h, &format!("lane merge {R}/lane-b --no-auto-snap -x"));
    assert_eq!(head_of_lane(h, "lane-a", "comp1"), s.snap_lane_b);
    assert_eq!(section(h, "modifiedComponents").len(), 0, "{}", h.status());
}

fn merged_with_no_snap() -> NoSnap {
    let s = no_snap_vs_no_auto_snap();
    restore(&s.h, &s.before_merge);
    sw(&s.h, &format!("lane merge {R}/lane-b --no-snap -x"));
    s
}

/// merge lanes - edge cases (part 2) › --no-snap vs --no-auto-snap › with --no-snap › should not update current lane
/// according to the merged one; should leave the components as modified
#[test]
fn merge_with_no_snap() {
    let s = merged_with_no_snap();
    let h = &s.h;
    let snap = head_of_lane(h, "lane-a", "comp1");
    assert_ne!(snap, s.snap_lane_b);
    assert_eq!(snap, s.snap_lane_a);
    assert_eq!(section(h, "modifiedComponents").len(), 1, "{}", h.status());
}

/// merge lanes - edge cases (part 2) › --no-snap vs --no-auto-snap › with --no-snap › after snapping › should save two
/// parents, from the current lane and from the merged lane
#[test]
fn merge_with_no_snap_then_snap() {
    let s = merged_with_no_snap();
    let h = &s.h;
    h.bit("snap");
    let v = cat(h, "comp1@latest");
    assert_eq!(len(&v["parents"]), 2, "{v}");
    assert_eq!(v["parents"][0], s.snap_lane_a.as_str(), "{v}");
    assert_eq!(v["parents"][1], s.snap_lane_b.as_str(), "{v}");
}

// ---------------------------------------------------------------- --no-snap when there is no base-snap

/// merge lanes - edge cases (part 2) › merging from lane with --no-snap when there is no base-snap › should not throw
/// an error
#[test]
fn merge_no_snap_without_a_base_snap() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    sw(&h, "export");
    h.bit("lane create dev");
    sw(&h, &format!("lane merge {R}/main --no-snap -x"));
}

// ---------------------------------------------------------------- merge with --detach-head

struct Detached {
    h: Helper,
    common_snap: String,
    head_on_main: String,
    first_snap_on_lane: String,
    head_on_lane: String,
}

fn detach_head() -> Detached {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag --ver 1.0.0");
    let common_snap = head(&h, "comp1");
    h.bit("tag --unmodified --ver 2.0.0");
    sw(&h, "export");
    let head_on_main = head(&h, "comp1");
    h.bit("checkout 1.0.0 ** -x");
    h.bit("lane create dev");
    h.bit("snap --unmodified");
    let first_snap_on_lane = head_of_lane(&h, "dev", "comp1");
    h.bit("snap --unmodified");
    let head_on_lane = head_of_lane(&h, "dev", "comp1");
    sw(&h, "export");
    sw(&h, "switch main -x");
    sw(&h, &format!("lane merge {R}/dev --detach-head -x"));
    Detached {
        h,
        common_snap,
        head_on_main,
        first_snap_on_lane,
        head_on_lane,
    }
}

/// merge lanes - edge cases (part 2) › merge with --detach-head › should not change the head
#[test]
fn detach_head_keeps_the_head() {
    let d = detach_head();
    let head = head(&d.h, "comp1");
    assert_eq!(head, d.head_on_main);
    assert_ne!(head, d.head_on_lane);
}

/// merge lanes - edge cases (part 2) › merge with --detach-head › should save the detached head
#[test]
fn detach_head_saves_the_detached_head() {
    let d = detach_head();
    let comp = cat(&d.h, "comp1");
    assert_eq!(
        comp["detachedHeads"]["current"],
        d.head_on_lane.as_str(),
        "{comp}"
    );
}

/// merge lanes - edge cases (part 2) › merge with --detach-head › should continue the history from the common snap,
/// not from the head
#[test]
fn detach_head_continues_from_the_common_snap() {
    let d = detach_head();
    let v = cat_object(&d.h, &d.head_on_lane);
    assert_eq!(len(&v["parents"]), 1, "{v}");
    assert_eq!(v["parents"][0], d.common_snap.as_str(), "{v}");
    assert_ne!(v["parents"][0], d.head_on_main.as_str(), "{v}");
}

/// merge lanes - edge cases (part 2) › merge with --detach-head › should squash successfully
#[test]
fn detach_head_squashes() {
    let d = detach_head();
    let v = cat_object(&d.h, &d.head_on_lane);
    assert_eq!(
        v["squashed"]["previousParents"][0],
        d.first_snap_on_lane.as_str(),
        "{v}"
    );
}
