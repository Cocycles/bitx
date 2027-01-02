//! `bit remove` / `bit delete` on lanes (e2e/harmony/lanes/bit-remove-on-lanes.e2e.ts): removing and soft-deleting
//! components on a lane, then merging, importing, forking, checking out and exporting it. Assertions are on state:
//! `.bitmap`, `list`/`status`/`show`/`lane show` JSON, files, lane objects (local and on the scope-directory remote).
//! Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Skipped (they only check legacy's console wording; the behavior next to them is asserted by the other cases):
//! - soft remove on lane › merge a lane with removed component to main › should explain why it was not merged
//! - soft remove on lane when a forked lane is merging this lane › merge the original lane › should indicate that
//!   the component was removed; › abort the lane-merge › should indicate that a component has been added
//! - … (diverged) … › when merging with auto-snap › should indicate that the component was removed;
//!   › when merging with --no-auto-snap › snapping the components › should indicate that components were removed
//! - … a forked lane does not have this comp … › should show why the component was not merged
//! - … another user of the same lane is checking out head › should indicate that the component was removed
//! - delete on a lane, re-import the deleted component, then merge from main › import output should warn that the
//!   component is deleted; › import output should suggest running bit recover; › lane merge main › should mention that
//!   the removed component was skipped; › should suggest running bit recover

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const R: &str = "remote-scope";

/// Wait for bitx's detached background work (`refresh-heads`, `__complete-fetch`) to finish (see lanes.rs).
fn settle() {
    settle_all();
}

/// `bit switch …` / `bit lane import …`, then `settle`.
fn sw(h: &Helper, line: &str) -> String {
    let out = h.bit(line);
    settle();
    out
}

fn len(v: &Value) -> usize {
    v.as_array().map(|a| a.len()).unwrap_or(0)
}

/// A copy of the workspace (`cloneWorkspace`), restorable with `restore`.
fn snapshot(h: &Helper, name: &str) -> PathBuf {
    settle();
    let dst = h.root.join(format!("snapshot-{name}"));
    let _ = fs::remove_dir_all(&dst);
    let ok = Command::new(posix_tool("cp")).arg("-a").arg(&h.ws).arg(&dst).status().unwrap().success();
    assert!(ok, "cp -a {}", h.ws.display());
    dst
}

/// Put back a workspace copy taken by `snapshot` (`getClonedWorkspace`).
fn restore(h: &Helper, snap: &PathBuf) {
    settle();
    fs::remove_dir_all(&h.ws).unwrap();
    let ok = Command::new(posix_tool("cp")).arg("-a").arg(snap).arg(&h.ws).status().unwrap().success();
    assert!(ok, "cp -a {}", snap.display());
}

/// Rewrite comp1..compN with a suffix (`populateComponents(n, rewire, suffix)`), keeping their dependency chain.
fn modify_comps(h: &Helper, count: usize, suffix: &str) {
    for i in 1..=count {
        let body = if i == count {
            format!("module.exports = () => 'comp{i}{suffix}';")
        } else {
            let next = i + 1;
            format!("const comp{next} = require('@{R}/comp{next}');\nmodule.exports = () => 'comp{i}{suffix} and ' + comp{next}();")
        };
        h.write(&format!("comp{i}/index.js"), &body);
    }
}

/// `bit list --json` ids.
fn ids(h: &Helper) -> Vec<String> {
    h.json("list").as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap().to_string()).collect()
}

/// Ids in a `status --json` section (entries are ids or `{id}` objects; versions stripped).
fn section(h: &Helper, key: &str) -> Vec<String> {
    let s = h.status();
    s[key]
        .as_array()
        .unwrap_or_else(|| panic!("status has no {key}: {s}"))
        .iter()
        .map(|e| e.as_str().map(str::to_string).unwrap_or_else(|| e["id"].as_str().unwrap_or_default().to_string()))
        .map(|id| id.split('@').next().unwrap().to_string())
        .collect()
}

/// `expectStatusToBeClean`: every status section empty, except `componentsWithIssues` (and the lane id).
fn assert_clean(h: &Helper) {
    let s = h.status();
    for (k, v) in s.as_object().unwrap() {
        if k == "componentsWithIssues" {
            continue;
        }
        if let Some(a) = v.as_array() {
            assert!(a.is_empty(), "status {k} is not empty: {s}");
        }
    }
}

/// `catLane`: the lane object itself (not `lane show`, which may filter): the local lane's hash, then `cat-object`.
fn cat_lane(h: &Helper, lane: &str) -> Value {
    let show = h.json(&format!("lane show {lane}"));
    let hash = show["hash"].as_str().unwrap_or_else(|| panic!("lane show {lane}: no hash: {show}"));
    serde_json::from_str(&h.bit(&format!("cat-object {hash}"))).unwrap()
}

/// The component names on a lane object (`components[].id.name`, or a string id's name).
fn lane_comp_names(lane: &Value) -> Vec<String> {
    lane["components"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| match &c["id"] {
            Value::String(s) => s.split('@').next().unwrap().trim_start_matches(&format!("{R}/")).to_string(),
            id => id["name"].as_str().unwrap_or_default().to_string(),
        })
        .collect()
}

/// The lane `name` as stored in the remote scope directory (its index.json → cat-object).
fn remote_lane(h: &Helper, name: &str) -> Value {
    let dir = h.root.join(R);
    let idx: Value = serde_json::from_str(&fs::read_to_string(dir.join("index.json")).unwrap()).unwrap();
    let hash = idx["lanes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|l| l["id"]["name"] == name)
        .unwrap_or_else(|| panic!("no lane {name} on the remote: {idx}"))["hash"]
        .as_str()
        .unwrap()
        .to_string();
    serde_json::from_str(&h.bit(&format!("cat-object {hash} --scope {}", dir.display()))).unwrap()
}

/// `showAspectConfig(id, teambit.component/remove)`: the remove aspect's entry in `show --json`'s configuration.
fn remove_aspect(h: &Helper, id: &str) -> Value {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|s| s["title"] == "configuration")
        .and_then(|s| s["json"].as_array().cloned())
        .into_iter()
        .flatten()
        .find(|c| c["id"] == "teambit.component/remove")
        .unwrap_or_else(|| panic!("no teambit.component/remove config in show {id}: {show}"))
}

/// `snap [ids] --unmodified` (bitx missing: `snap --unmodified`): each component's main file gets a trailing comment,
/// so the snap has something to record. `names` empty: every tracked component.
fn snap_unmodified(h: &Helper, names: &[&str]) {
    let bm = h.bitmap();
    let all: Vec<String> = bm.as_object().unwrap().iter().filter(|(k, v)| !k.starts_with('_') && !k.starts_with('$') && v.is_object()).map(|(k, _)| k.clone()).collect();
    let targets: Vec<String> = if names.is_empty() { all } else { names.iter().map(|n| n.to_string()).collect() };
    for name in &targets {
        let dir = bm[name]["rootDir"].as_str().unwrap_or_else(|| panic!("{name} rootDir: {bm}")).to_string();
        let main = bm[name]["mainFile"].as_str().unwrap_or("index.js").to_string();
        let file = format!("{dir}/{main}");
        let body = h.read(&file);
        h.write(&file, &format!("{body}\n// snapped again\n"));
    }
    h.bit(&format!("snap {}", names.join(" ")));
}

fn has_comp(h: &Helper, name: &str) -> bool {
    ids(h).iter().any(|i| i.contains(name))
}

/// The remote lane `name` as a classic Bit client leaves it: every entry whose head records the component's deletion
/// marked `isDeleted` (legacy Lane.addComponent's `isDeleted: version.isRemoved()`, on every snap). The Lane object is
/// rewritten in place (its hash is its id's).
fn mark_deletions_as_classic(h: &Helper, name: &str) {
    use std::io::Write;
    let dir = h.root.join(R);
    let idx: Value = serde_json::from_str(&fs::read_to_string(dir.join("index.json")).unwrap()).unwrap();
    let hash = idx["lanes"].as_array().into_iter().flatten().find(|l| l["id"]["name"] == name).unwrap_or_else(|| panic!("no lane {name} on the remote: {idx}"))["hash"].as_str().unwrap().to_string();
    let scope = dir.display().to_string();
    let mut lane: Value = serde_json::from_str(&h.bit(&format!("cat-object {hash} --scope {scope} --raw"))).unwrap();
    let mut marked = 0;
    for c in lane["components"].as_array_mut().unwrap() {
        let head = c["head"].as_str().unwrap().to_string();
        let v: Value = serde_json::from_str(&h.bit(&format!("cat-object {head} --scope {scope} --raw"))).unwrap();
        let removed = v["extensions"].as_array().into_iter().flatten().any(|e| (e["name"] == "teambit.component/remove" || e["extensionId"]["name"] == "component/remove") && e["config"]["removed"] == true);
        if removed {
            c["isDeleted"] = Value::Bool(true);
            marked += 1;
        }
    }
    assert!(marked > 0, "no deleted component on {name}: {lane}");
    let body = serde_json::to_string(&lane).unwrap();
    let mut plain = format!("Lane {hash} {}\0", body.encode_utf16().count()).into_bytes();
    plain.extend_from_slice(body.as_bytes());
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(&plain).unwrap();
    fs::write(dir.join("objects").join(&hash[..2]).join(&hash[2..]), z.finish().unwrap()).unwrap();
    assert_eq!(remote_lane(h, name)["components"].as_array().unwrap().iter().filter(|c| c["isDeleted"] == true).count(), marked);
}

// ------------------------------------------------------------------------------------------------------------------
// remove components when on a lane

/// bit lane command › remove components when on a lane: `setWorkspaceWithRemoteScope`, 3 components snapped and
/// exported on main, then changed and snapped on lane dev.
fn three_snapped_on_dev() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("snap");
    h.bit("export");
    h.bit("lane create dev");
    modify_comps(&h, 3, " v2");
    h.bit("snap");
    h
}

/// remove components when on a lane › as an intermediate step, make sure the snapped components are part of the lane
#[test]
fn snapped_components_are_part_of_the_lane() {
    let h = three_snapped_on_dev();
    assert_eq!(len(&h.json("lane show dev")["components"]), 3);
}

/// remove components when on a lane › removing a component that has no dependents › should remove the component
/// from .bitmap; should delete the files from the filesystem
#[test]
fn removing_a_component_with_no_dependents_on_a_lane() {
    let h = three_snapped_on_dev();
    h.bit("remove comp1 --silent");
    assert!(h.bitmap().get("comp1").is_none(), "{}", h.bitmap());
    assert!(!h.path("comp1").exists());
}

// ------------------------------------------------------------------------------------------------------------------
// soft remove on lane

/// soft remove on lane: 2 components snapped and exported on lane dev, then comp2 deleted from the lane and comp1
/// changed, snapped and exported.
fn soft_removed_on_dev() -> Helper {
    soft_removed_on_dev_as(false)
}

/// `soft_removed_on_dev`, the removal written as a classic Bit client writes it (`classic`): its entry `isDeleted`.
fn soft_removed_on_dev_as(classic: bool) -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("lane create dev");
    h.bit("snap");
    h.bit("export");
    h.bit("delete comp2 --silent --lane");
    h.write("comp1/index.js", "");
    h.bit("snap");
    h.bit("export");
    if classic {
        mark_deletions_as_classic(&h, "dev");
    }
    h
}

/// soft remove on lane › bit status should be clean
#[test]
fn soft_remove_on_lane_status_is_clean() {
    let h = soft_removed_on_dev();
    assert_clean(&h);
}

/// soft remove on lane › merge a lane with removed component to main › should not merge the removed component
#[test]
fn merging_a_lane_with_a_soft_removed_component_to_main() {
    let h = soft_removed_on_dev();
    sw(&h, "switch main");
    h.bit(&format!("lane merge {R}/dev"));
    let list = ids(&h);
    assert_eq!(list.len(), 1, "{list:?}");
    assert!(!list[0].contains("comp2"), "{list:?}");
}

/// soft remove on lane › importing the lane to a new workspace › should not bring the removed components
#[test]
fn importing_a_lane_skips_its_soft_removed_components() {
    let h = soft_removed_on_dev();
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("lane import {R}/dev"));
    let list = ids(&b);
    assert_eq!(list.len(), 1, "{list:?}");
    assert!(!list[0].contains("comp2"), "{list:?}");
}

/// soft remove on lane › forking the lane and exporting › should not export the soft-removed
#[test]
fn forking_a_lane_does_not_export_its_soft_removed_components() {
    let h = soft_removed_on_dev();
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("lane import {R}/dev"));
    b.bit("lane create dev2");
    snap_unmodified(&b, &[]);
    b.bit("export");
    let names = lane_comp_names(&remote_lane(&h, "dev2"));
    assert!(names.contains(&"comp1".to_string()), "{names:?}");
    assert!(!names.contains(&"comp2".to_string()), "{names:?}");
}

// ------------------------------------------------------------------------------------------------------------------
// remove a new component on a lane

/// remove a new component on a lane › should remove from the lane object as well; bit export should not throw
#[test]
fn removing_a_new_component_on_a_lane_removes_it_from_the_lane() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("lane create dev");
    h.bit("snap");
    h.bit("remove comp1 --silent");
    let lane = h.json("lane show dev");
    assert_eq!(len(&lane["components"]), 1, "{lane}");
    assert!(!lane["components"][0]["id"].to_string().contains("comp1"), "{lane}");
    h.bit("export");
}

// ------------------------------------------------------------------------------------------------------------------
// delete main component when on a lane

fn main_comps_with_comp1_on_dev() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    snap_unmodified(&h, &["comp1"]);
    h.bit("export");
    h
}

/// delete main component when on a lane › should throw an error suggesting to switch to main or using --update-main
#[test]
fn deleting_a_main_only_component_on_a_lane_is_refused() {
    let h = main_comps_with_comp1_on_dev();
    h.fails("delete comp2 --silent --lane");
    assert!(h.bitmap().get("comp2").is_some());
}

/// delete main component when on a lane › using --update-main flag › should remove the component from the workspace
#[test]
fn deleting_a_main_only_component_on_a_lane_with_update_main() {
    let h = main_comps_with_comp1_on_dev();
    h.bit("delete comp2 --silent --lane --update-main");
    let list = ids(&h);
    assert_eq!(list.len(), 1, "{list:?}");
    assert!(!list[0].contains("comp2"), "{list:?}");
}

// ------------------------------------------------------------------------------------------------------------------
// soft remove on lane when a forked lane is merging this lane

/// lane-a (comp1, comp2) exported; lane-b forked from it with bar/foo, exported. Then on lane-a comp2 is deleted and
/// comp1 changed, snapped and exported. The workspace is back on lane-b (before that removal).
fn forked_lane_b_and_removal_on_lane_a(diverge: bool) -> Helper {
    forked_lane_b_and_removal_on_lane_a_as(diverge, false)
}

/// `forked_lane_b_and_removal_on_lane_a`, lane-a's removal written as a classic Bit client writes it (`classic`): its
/// entry `isDeleted`.
fn forked_lane_b_and_removal_on_lane_a_as(diverge: bool, classic: bool) -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("lane create lane-a");
    h.bit("snap");
    h.bit("export");
    h.bit("lane create lane-b");
    h.bar_foo();
    h.bit("snap");
    h.bit("export");
    let before = snapshot(&h, "lane-b");
    sw(&h, "switch lane-a -x");
    h.bit("delete comp2 --silent --lane");
    h.write("comp1/index.js", "");
    h.bit("snap");
    h.bit("export");
    if classic {
        mark_deletions_as_classic(&h, "lane-a");
    }
    restore(&h, &before);
    if diverge {
        snap_unmodified(&h, &["comp2"]);
        h.bit("lane fetch --all");
    }
    h
}

/// The state after merging lane-a, whose comp2 is soft-removed, into lane-b: comp2 leaves the workspace, stays on the
/// lane (marked removed) and is staged.
fn assert_comp2_removed_by_the_merge(h: &Helper) {
    assert!(!has_comp(h, "comp2"), "{:?}", ids(h));
    assert!(h.bitmap().get("comp2").is_none(), "{}", h.bitmap());
    assert!(!h.path("comp2").exists(), "comp2's files are deleted");
    let names = lane_comp_names(&cat_lane(h, "lane-b"));
    assert!(names.contains(&"comp2".to_string()), "comp2 stays on lane-b: {names:?}");
    assert_eq!(remove_aspect(h, &format!("{R}/comp2"))["config"]["removed"], true);
    assert!(section(h, "stagedComponents").contains(&format!("{R}/comp2")), "{}", h.status());
}

/// soft remove on lane when a forked lane is merging this lane › bit status --lanes should show updates from lane-a
#[test]
fn status_lanes_shows_updates_from_the_forked_lane() {
    let h = forked_lane_b_and_removal_on_lane_a(false);
    let s = h.json("status --lanes");
    assert_eq!(len(&s["updatesFromForked"]), 2, "{s}");
}

/// soft remove on lane when a forked lane is merging this lane › merge the original lane › should remove the
/// soft-removed component from .bitmap; should remove the component files from the filesystem; should leave the
/// component on the lane and update it according to lane-a…; bit show should show the component as removed; bit
/// status should show the component as staged
#[test]
fn merging_the_forked_from_lane_removes_its_soft_removed_component() {
    let h = forked_lane_b_and_removal_on_lane_a(false);
    h.bit("lane fetch --all");
    h.bit(&format!("lane merge {R}/lane-a -x"));
    assert_comp2_removed_by_the_merge(&h);
}

/// soft remove on lane when a forked lane is merging this lane › merge the original lane › abort the lane-merge ›
/// should add the previously removed component
#[test]
fn merge_abort_brings_back_the_soft_removed_component() {
    let h = forked_lane_b_and_removal_on_lane_a(false);
    h.bit("lane fetch --all");
    h.bit(&format!("lane merge {R}/lane-a -x"));
    assert!(!h.path("comp2").exists());
    h.bit("lane merge-abort");
    assert!(h.path("comp2").is_dir());
    assert!(h.bitmap().get("comp2").is_some(), "{}", h.bitmap());
}

// ------------------------------------------------------------------------------------------------------------------
// soft remove on lane when a forked lane changed it (diverged) and is now merging this lane

/// … (diverged) … › when merging with auto-snap › should remove the soft-removed component from .bitmap; …files…;
/// should leave the component on the lane…; bit show should show the component as removed; bit status staged
#[test]
fn merging_a_soft_removal_into_a_diverged_component() {
    let h = forked_lane_b_and_removal_on_lane_a(true);
    h.bit(&format!("lane merge {R}/lane-a -x"));
    assert_comp2_removed_by_the_merge(&h);
}

/// … (diverged) … › when merging with --no-auto-snap › bit status should not show the component as soft-removed from
/// remote; should not remove the component from the filesystem
#[test]
fn merging_a_soft_removal_into_a_diverged_component_without_snapping() {
    let h = forked_lane_b_and_removal_on_lane_a(true);
    h.bit(&format!("lane merge {R}/lane-a -x --no-snap"));
    assert_eq!(len(&h.status()["remotelySoftRemoved"]), 0, "{}", h.status());
    assert!(h.path("comp2").is_dir());
}

/// … (diverged) … › when merging with --no-auto-snap › snapping the components › should remove the soft-removed
/// component from .bitmap; …files…; should leave the component on the lane…; bit show removed; bit status staged
#[test]
fn snapping_after_merging_a_soft_removal_without_snapping() {
    let h = forked_lane_b_and_removal_on_lane_a(true);
    h.bit(&format!("lane merge {R}/lane-a -x --no-snap"));
    h.bit("snap");
    assert_comp2_removed_by_the_merge(&h);
}

// ------------------------------------------------------------------------------------------------------------------
// soft remove on lane when a forked lane does not have this comp and is merging this lane

/// … a forked lane does not have this comp … › should not bring the marked-removed component to the workspace;
/// should not bring the marked-removed component to the lane
#[test]
fn merging_a_lane_does_not_bring_a_component_soft_removed_there() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create lane-a");
    h.bit("snap");
    h.bit("export");
    h.bit("lane create lane-b");
    snap_unmodified(&h, &[]);
    h.bit("export");
    let lane_b = snapshot(&h, "lane-b");
    sw(&h, "switch lane-a -x");
    h.bar_foo();
    h.bit("snap");
    h.bit("export");
    h.bit("delete bar/foo --silent --lane");
    h.bit("snap");
    h.bit("export");
    restore(&h, &lane_b);
    h.bit(&format!("lane merge {R}/lane-a -x"));
    assert!(!has_comp(&h, "bar"), "{:?}", ids(&h));
    let names = lane_comp_names(&cat_lane(&h, "lane-b"));
    assert!(!names.contains(&"bar/foo".to_string()), "{names:?}");
}

// ------------------------------------------------------------------------------------------------------------------
// soft remove on lane when another user of the same lane is checking out head

/// … another user of the same lane is checking out head › should remove the soft-removed component from .bitmap;
/// should remove the component files from the filesystem
#[test]
fn checkout_head_removes_a_component_soft_removed_on_the_lane() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("lane create dev");
    h.bit("snap");
    h.bit("export");
    let before = snapshot(&h, "before-remove");
    h.bit("delete comp2 --silent --lane");
    h.write("comp1/index.js", "");
    h.bit("snap");
    h.bit("export");
    restore(&h, &before);
    // legacy `bit import` (no ids: fetch the workspace components' objects); bitx: `lane fetch`
    h.bit("lane fetch");
    h.bit("checkout head -x");
    assert!(!has_comp(&h, "comp2"), "{:?}", ids(&h));
    assert!(h.bitmap().get("comp2").is_none(), "{}", h.bitmap());
    assert!(!h.path("comp2").exists());
}

// ------------------------------------------------------------------------------------------------------------------
// exporting a lane after snapping and then removing a component

/// exporting a lane after snapping and then removing a component › should be able to import the lane with no errors
#[test]
fn a_lane_exported_after_removing_a_snapped_component_imports() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    h.populate_in(R, 2);
    h.bit("snap");
    h.bit("export");
    snap_unmodified(&h, &[]);
    h.bit("remove comp1 --silent");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("lane import {R}/dev"));
}

// ------------------------------------------------------------------------------------------------------------------
// soft remove on lane-a, then re-creating the component on lane-b

/// soft remove on lane-a, then re-creating the component on lane-b › the forked lane should not include the
/// soft-removed components
#[test]
fn a_lane_forked_after_a_soft_removal_does_not_include_it() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("lane create lane-a");
    h.bit("snap");
    h.bit("export");
    h.bit("delete comp1 --silent --lane");
    h.bit("snap");
    h.bit("export");
    h.bit("lane create lane-b");
    let lane = cat_lane(&h, "lane-b");
    assert_eq!(len(&lane["components"]), 1, "{lane}");
}

// ------------------------------------------------------------------------------------------------------------------
// remove on lane with --update-main then merge to main

fn removed_with_update_main_merged_to_main() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("delete comp1 --silent --lane --update-main");
    h.bit("snap");
    h.bit("export");
    sw(&h, "switch main -x");
    h.bit(&format!("lane merge {R}/dev -x"));
    h
}

/// remove on lane with --update-main then merge to main › should be marked as removed on main; bit status should show
/// the component as staged; bitmap should not have the component
#[test]
fn update_main_removal_merged_to_main() {
    let h = removed_with_update_main_merged_to_main();
    assert_eq!(remove_aspect(&h, &format!("{R}/comp1"))["config"]["removed"], true);
    assert_eq!(len(&h.status()["stagedComponents"]), 1, "{}", h.status());
    assert!(h.bitmap().get("comp1").is_none(), "{}", h.bitmap());
}

/// remove on lane with --update-main then merge to main › export and import the component to a new workspace › should
/// show the component as removed
#[test]
fn update_main_removal_merged_to_main_exported_and_imported() {
    let h = removed_with_update_main_merged_to_main();
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 -x"));
    assert_eq!(remove_aspect(&b, &format!("{R}/comp1"))["config"]["removed"], true);
}

// ------------------------------------------------------------------------------------------------------------------
// remove on lane with --update-main then merge to another lane

/// remove on lane with --update-main then merge to another lane › should bring the removed component into the other
/// lane; should be marked with removed on main
#[test]
fn update_main_removal_merged_to_another_lane() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag");
    h.bit("export");
    h.bit("lane create lane-a");
    snap_unmodified(&h, &[]);
    h.bit("delete comp1 --silent --lane --update-main");
    h.bit("snap");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit("lane create lane-b");
    b.bit(&format!("lane merge {R}/lane-a -x"));
    let names = lane_comp_names(&cat_lane(&b, "lane-b"));
    assert!(names.contains(&"comp1".to_string()), "{names:?}");
    assert_eq!(remove_aspect(&b, &format!("{R}/comp1"))["config"]["removeOnMain"], true);
}

// ------------------------------------------------------------------------------------------------------------------
// delete on a lane then merging the deleted component from main

/// 2 components tagged and exported on main; on lane dev snapped, exported, comp1 deleted (`--update-main` or not),
/// snapped, exported; main tags both again and exports. Then (`merge`) back on the lane: `lane merge main`.
fn deleted_on_lane_main_ahead(delete_flags: &str) -> (Helper, PathBuf) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag");
    h.bit("export");
    let on_main = snapshot(&h, "on-main");
    h.bit("lane create dev");
    snap_unmodified(&h, &[]);
    h.bit("export");
    h.bit(&format!("delete comp1 --silent --lane {delete_flags}"));
    h.bit("snap");
    h.bit("export");
    let on_lane = snapshot(&h, "on-lane");
    restore(&h, &on_main);
    (h, on_lane)
}

/// delete on a lane then merging the deleted component from main › should not merge the deleted component although
/// main is ahead
#[test]
fn merging_main_skips_a_component_deleted_on_the_lane() {
    let (h, on_lane) = deleted_on_lane_main_ahead("");
    h.bit("tag --unmodified");
    h.bit("export");
    restore(&h, &on_lane);
    h.bit("lane merge main -x");
    let staged = section(&h, "stagedComponents");
    assert_eq!(staged, vec![format!("{R}/comp2")], "{}", h.status());
}

/// delete on a lane with --update-main then merging the deleted component from main when main is ahead › should merge
/// the deleted component because it was deleted with --update-main; should keep the component marked as removed;
/// should keep the component marked with removeOnMain
#[test]
fn merging_main_into_a_component_deleted_with_update_main() {
    let (h, on_lane) = deleted_on_lane_main_ahead("--update-main");
    h.bit("tag --unmodified");
    h.bit("export");
    restore(&h, &on_lane);
    h.bit("lane merge main -x");
    assert_eq!(len(&h.status()["stagedComponents"]), 2, "{}", h.status());
    let cfg = remove_aspect(&h, &format!("{R}/comp1"))["config"].clone();
    assert_eq!(cfg["removed"], true, "{cfg}");
    assert_eq!(cfg["removeOnMain"], true, "{cfg}");
}

// ------------------------------------------------------------------------------------------------------------------
// delete on a lane, re-import the deleted component, then merge from main

/// delete on a lane, re-import the deleted component, then merge from main › lane merge main: the deleted component
/// is skipped (not merged); › after recovering and re-merging › should successfully merge the component from main
#[test]
fn recovering_a_deleted_component_then_merging_main() {
    let (h, on_lane) = deleted_on_lane_main_ahead("");
    // main advances comp1 (populateComponents(1, undefined, ' v3'))
    h.write("comp1/index.js", "module.exports = () => 'comp1 v3';");
    h.bit("tag");
    h.bit("export");
    restore(&h, &on_lane);
    h.bit(&format!("import {R}/comp1 -x"));
    h.bit("lane merge main -x");
    let comp1_has_v3 = |h: &Helper| {
        let dir = h.bitmap()["comp1"]["rootDir"].as_str().map(String::from);
        dir.and_then(|d| fs::read_to_string(h.path(&format!("{d}/index.js"))).ok()).is_some_and(|s| s.contains("v3"))
    };
    assert!(!comp1_has_v3(&h), "the deleted comp1 is not merged from main");
    assert!(!section(&h, "stagedComponents").contains(&format!("{R}/comp1")), "{}", h.status());

    h.bit(&format!("recover {R}/comp1"));
    h.bit("lane merge main -x --ignore-config-changes");
    assert!(comp1_has_v3(&h), "comp1 merged from main after recover: {}", h.bitmap());
}

// ------------------------------------------------------------------------------------------------------------------
// the same, on lanes a classic Bit client wrote: its deletion snaps mark their lane entries `isDeleted` (legacy
// Lane.addComponent). The entry is part of the lane (Lane.toComponentIds keeps it): its head records the deletion,
// which checkout, import, fork and merge apply as they do for a lane bitx wrote.

/// soft remove on lane, written by classic › merge the lane to main › the removed component isn't merged
#[test]
fn classic_lane_merged_to_main_leaves_out_its_soft_removed_component() {
    let h = soft_removed_on_dev_as(true);
    sw(&h, "switch main");
    h.bit(&format!("lane merge {R}/dev"));
    let list = ids(&h);
    assert_eq!(list.len(), 1, "{list:?}");
    assert!(!list[0].contains("comp2"), "{list:?}");
}

/// soft remove on lane, written by classic › importing the lane to a new workspace › the removed component isn't
/// brought, and the lane's other component is
#[test]
fn classic_lane_import_skips_its_soft_removed_component() {
    let h = soft_removed_on_dev_as(true);
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("lane import {R}/dev"));
    let list = ids(&b);
    assert_eq!(list.len(), 1, "{list:?}");
    assert!(!list[0].contains("comp2"), "{list:?}");
    assert!(b.status()["stagedComponents"].as_array().unwrap().is_empty(), "{}", b.status());
}

/// soft remove on lane, written by classic › forking the lane and exporting › the removed component isn't exported
#[test]
fn classic_lane_fork_does_not_export_its_soft_removed_component() {
    let h = soft_removed_on_dev_as(true);
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("lane import {R}/dev"));
    b.bit("lane create dev2");
    snap_unmodified(&b, &[]);
    b.bit("export");
    let names = lane_comp_names(&remote_lane(&h, "dev2"));
    assert!(names.contains(&"comp1".to_string()), "{names:?}");
    assert!(!names.contains(&"comp2".to_string()), "{names:?}");
}

/// soft remove on lane, written by classic, while another user of the lane has the component › checkout head removes
/// it from the workspace, and the user's status and export are clean
#[test]
fn classic_lane_checkout_head_removes_its_soft_removed_component() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("lane create dev");
    h.bit("snap");
    h.bit("export");
    let before = snapshot(&h, "before-remove");
    h.bit("delete comp2 --silent --lane");
    h.write("comp1/index.js", "");
    h.bit("snap");
    h.bit("export");
    mark_deletions_as_classic(&h, "dev");
    restore(&h, &before);
    h.bit("lane fetch");
    h.bit("checkout head -x");
    assert!(!has_comp(&h, "comp2"), "{:?}", ids(&h));
    assert!(h.bitmap().get("comp2").is_none(), "{}", h.bitmap());
    assert!(!h.path("comp2").exists());
    assert_clean(&h);
    h.bit("export");
}

/// soft remove on lane-a, written by classic, while lane-b forked from it › merging lane-a removes the component
#[test]
fn classic_lane_merging_the_forked_from_lane_removes_its_soft_removed_component() {
    let h = forked_lane_b_and_removal_on_lane_a_as(false, true);
    h.bit("lane fetch --all");
    h.bit(&format!("lane merge {R}/lane-a -x"));
    assert_comp2_removed_by_the_merge(&h);
}

/// … written by classic › merge the original lane › abort the lane-merge › the removed component is back
#[test]
fn classic_lane_merge_abort_brings_back_the_soft_removed_component() {
    let h = forked_lane_b_and_removal_on_lane_a_as(false, true);
    h.bit("lane fetch --all");
    h.bit(&format!("lane merge {R}/lane-a -x"));
    assert!(!h.path("comp2").exists());
    h.bit("lane merge-abort");
    assert!(h.path("comp2").is_dir());
    assert!(h.bitmap().get("comp2").is_some(), "{}", h.bitmap());
}

/// … written by classic, lane-b changed the component since (diverged) › merging lane-a removes it (auto-snap)
#[test]
fn classic_lane_soft_removal_merged_into_a_diverged_component() {
    let h = forked_lane_b_and_removal_on_lane_a_as(true, true);
    h.bit(&format!("lane merge {R}/lane-a -x"));
    assert_comp2_removed_by_the_merge(&h);
}

/// … written by classic, diverged › merging lane-a with --no-snap, then snapping, removes it
#[test]
fn classic_lane_soft_removal_merged_without_snapping_then_snapped() {
    let h = forked_lane_b_and_removal_on_lane_a_as(true, true);
    h.bit(&format!("lane merge {R}/lane-a -x --no-snap"));
    h.bit("snap");
    assert_comp2_removed_by_the_merge(&h);
}

/// remove on lane with --update-main, written by classic, then merged to another lane › the component comes in,
/// marked removed on main
#[test]
fn classic_lane_update_main_removal_merged_to_another_lane() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag");
    h.bit("export");
    h.bit("lane create lane-a");
    snap_unmodified(&h, &[]);
    h.bit("delete comp1 --silent --lane --update-main");
    h.bit("snap");
    h.bit("export");
    mark_deletions_as_classic(&h, "lane-a");
    let b = h.another_workspace("ws2", R);
    b.bit("lane create lane-b");
    b.bit(&format!("lane merge {R}/lane-a -x"));
    let names = lane_comp_names(&cat_lane(&b, "lane-b"));
    assert!(names.contains(&"comp1".to_string()), "{names:?}");
    assert_eq!(remove_aspect(&b, &format!("{R}/comp1"))["config"]["removeOnMain"], true);
}

/// soft remove on lane, written by classic › another user imports the lane, changes comp1, snaps and exports it › the
/// remote keeps comp2's entry deleted (same head, isDeleted)
#[test]
fn classic_lane_import_snap_export_keeps_the_deleted_entry() {
    let h = soft_removed_on_dev_as(true);
    let before = remote_lane(&h, "dev");
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("lane import {R}/dev"));
    b.write(&format!("{R}/comp1/index.js"), "module.exports = 'q1';\n");
    b.bit("snap -m q1");
    let st = b.status();
    eprintln!("Q1 status: staged={}", st["stagedComponents"]);
    let out = b.bit("export");
    eprintln!("Q1 export: {out}");
    let after = remote_lane(&h, "dev");
    let c2 = |l: &Value| l["components"].as_array().unwrap().iter().find(|c| c["id"]["name"] == "comp2").cloned();
    eprintln!("Q1 comp2 before {:?} after {:?}", c2(&before), c2(&after));
    assert_eq!(c2(&before), c2(&after));
}

/// soft remove on lane, written by classic › `clone <scope> --lane <lane>` › the deleted comp2 isn't brought into the
/// workspace
#[test]
fn classic_lane_clone_scope_with_lane_skips_the_soft_removed_component() {
    let h = soft_removed_on_dev_as(true);
    let (ok, out) = {
        let o = Command::new(bin()).current_dir(&h.root).args(["remote", "add", &format!("file://{}", h.root.join(R).display()), "-g"])
            .env("HOME", h.root.join("home")).env("CI", "1").output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let dir = h.root.join("cloned");
        let o = Command::new(bin()).current_dir(&h.root).args(["clone", R, dir.to_str().unwrap(), "--lane", &format!("{R}/dev"), "-x"])
            .env("HOME", h.root.join("home")).env("CI", "1").env("BITX_RUNTIME", "lazy").stdin(std::process::Stdio::null()).output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    };
    eprintln!("Q2 clone: ok={ok} {out}");
    let bm = fs::read_to_string(h.root.join("cloned").join(".bitmap")).unwrap_or_default();
    eprintln!("Q2 bitmap: {bm}");
    assert!(!bm.contains("\"comp2\""), "Q2: deleted comp2 cloned into the workspace");
}

/// soft remove on lane, written by classic › `lane import`, `switch main`, `switch` back (the lane is local) › comp2
/// stays out, and `checkout head` keeps it out with nothing staged
#[test]
fn classic_lane_switch_back_keeps_the_soft_removed_component_out() {
    let h = soft_removed_on_dev_as(true);
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("lane import {R}/dev"));
    sw(&b, "switch main");
    sw(&b, &format!("switch {R}/dev"));
    let list = ids(&b);
    eprintln!("Q3 ids {list:?}");
    assert!(!list.iter().any(|i| i.contains("comp2")), "{list:?}");
    b.bit("lane fetch");
    b.bit("checkout head -x");
    assert!(!ids(&b).iter().any(|i| i.contains("comp2")));
    assert!(b.status()["stagedComponents"].as_array().unwrap().is_empty(), "{}", b.status());
}

/// soft remove on lane, written by classic, the remote not serving comp2's deletion snap (an object it lost, or
/// doesn't send) › `lane import` still works: comp2 (deleted) is left out, comp1 imported
#[test]
fn classic_lane_import_tolerates_an_unserved_deleted_head() {
    let h = soft_removed_on_dev_as(true);
    let lane = remote_lane(&h, "dev");
    let entry = lane["components"].as_array().unwrap().iter().find(|c| c["id"]["name"] == "comp2").cloned().unwrap();
    assert_eq!(entry["isDeleted"], true, "{lane}");
    let head = entry["head"].as_str().unwrap().to_string();
    let obj = h.root.join(R).join("objects").join(&head[..2]).join(&head[2..]);
    assert!(obj.is_file(), "{}", obj.display());
    fs::remove_file(&obj).unwrap();
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("lane import {R}/dev"));
    let list = ids(&b);
    assert!(list.iter().any(|i| i.contains("comp1")) && !list.iter().any(|i| i.contains("comp2")), "{list:?}");
}
