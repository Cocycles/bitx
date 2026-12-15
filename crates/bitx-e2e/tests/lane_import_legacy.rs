//! Importing on lanes (e2e/harmony/lanes/lane-import.e2e.ts): `bit import` behind/ahead/diverged from a remote lane,
//! components that are on a lane and on main, re-creating a deleted local scope, importing snaps that belong to other
//! lanes, new components on a lane brought by `checkout head`, and `bit lane import` for the current/another lane.
//! Assertions are on state: `.bitmap`, `list`/`status`/`lane list` JSON, files, lane objects (local and on the
//! scope-directory remote). Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Skipped (they only check legacy's console wording; the behavior next to them is asserted by the other cases):
//! - "bit lane import" current-lane behavior › when on a different lane with an uncommitted edit … › should print a
//!   hint instructing the user to run "bit switch" to actually switch
//! - … › when on the same lane being imported › running "bit lane import" for the current lane › should make it clear
//!   the user is already on the lane and the workspace was not updated; › should prominently tell the user to run
//!   "bit checkout head" to update the workspace

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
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
fn restore(h: &Helper, snap: &PathBuf) {
    settle();
    fs::remove_dir_all(&h.ws).unwrap();
    copy_dir(snap, &h.ws);
}

/// A copy of the remote scope directory (`cloneRemoteScope`).
fn snapshot_remote(h: &Helper, name: &str) -> PathBuf {
    settle();
    let dst = h.root.join(format!("remote-snapshot-{name}"));
    copy_dir(&h.root.join(R), &dst);
    dst
}

/// Put back a remote copy taken by `snapshot_remote` (`getClonedRemoteScope`).
fn restore_remote(h: &Helper, snap: &PathBuf) {
    settle();
    let dir = h.root.join(R);
    fs::remove_dir_all(&dir).unwrap();
    copy_dir(snap, &dir);
}

/// The head of the component `name` in a lane object (`components[].id.name`).
fn head_in(lane: &Value, name: &str) -> String {
    lane["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| {
            c["id"]["name"] == name
                || c["id"]
                    .as_str()
                    .is_some_and(|id| id.split('@').next().unwrap().ends_with(&format!("/{name}")))
        })
        .unwrap_or_else(|| panic!("{name} not on the lane: {lane}"))["head"]
        .as_str()
        .unwrap()
        .to_string()
}

/// `getHeadOfLane(lane, name)`: the local lane object (`lane show`'s hash, then `cat-object`).
fn head_of_lane(h: &Helper, lane: &str, name: &str) -> String {
    let show = h.json(&format!("lane show {lane}"));
    let hash = show["hash"]
        .as_str()
        .unwrap_or_else(|| panic!("lane show {lane}: no hash: {show}"));
    let obj: Value = serde_json::from_str(&h.bit(&format!("cat-object {hash}"))).unwrap();
    head_in(&obj, name)
}

/// `getHeadOfLane(lane, name, remotePath)`: the lane as stored in the remote scope directory.
fn remote_head_of_lane(h: &Helper, lane: &str, name: &str) -> String {
    let dir = h.root.join(R);
    let idx: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("index.json")).unwrap()).unwrap();
    let hash = idx["lanes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|l| l["id"]["name"] == lane)
        .unwrap_or_else(|| panic!("no lane {lane} on the remote: {idx}"))["hash"]
        .as_str()
        .unwrap()
        .to_string();
    let obj: Value =
        serde_json::from_str(&h.bit(&format!("cat-object {hash} --scope {}", dir.display())))
            .unwrap();
    head_in(&obj, name)
}

/// `expectCurrentLaneToBe`: `lane list --json`'s currentLane.
fn current_lane(h: &Helper) -> String {
    let v = h.json("lane list");
    v["currentLane"]
        .as_str()
        .unwrap_or_else(|| panic!("no currentLane: {v}"))
        .to_string()
}

fn lane_names(h: &Helper) -> Vec<String> {
    let v = h.json("lane list");
    v["lanes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l["name"].as_str().map(String::from))
        .collect()
}

fn ids(h: &Helper) -> Vec<String> {
    h.json("list")
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect()
}

/// The workspace-relative directory of a tracked component (its `.bitmap` rootDir).
fn root_dir(h: &Helper, key: &str) -> String {
    h.bitmap()[key]["rootDir"]
        .as_str()
        .unwrap_or_else(|| panic!("{key} has no rootDir: {}", h.bitmap()))
        .to_string()
}

/// `populateComponents(1, _, suffix)` over an existing comp1: rewrite its index.js with `suffix`.
fn rewrite_comp1(h: &Helper, suffix: &str) {
    let dir = h.bitmap()["comp1"]["rootDir"]
        .as_str()
        .map(String::from)
        .unwrap_or("comp1".into());
    h.write(
        &format!("{dir}/index.js"),
        &format!("module.exports = () => 'comp1{suffix}';"),
    );
}

/// `expectStatusToBeClean`: every status section empty, except `componentsWithIssues`.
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

/// Delete the local scope (`.bit`) and `bit init` again; the remotes are connected back (`addRemoteScope`).
fn recreate_local_scope(h: &Helper) {
    let scope_json = h.read(".bit/scope.json");
    h.remove(".bit");
    h.bit("init");
    h.write(".bit/scope.json", &scope_json);
}

// ------------------------------------------------------------------------------------------------------------------
// import with dependencies as packages

/// bit lane import operations › import with dependencies as packages › switching to a new lane › should not show all
/// components are staged (legacy runs it against an npm CI registry; here comp2/comp3 are simply not installed)
#[test]
fn new_lane_after_importing_with_dependencies_as_packages_is_clean() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 -x"));
    b.bit("lane create dev");
    assert_clean(&b);
}

// ------------------------------------------------------------------------------------------------------------------
// update components from remote lane

struct Updates {
    h: Helper,
    after_first_export: PathBuf,
    before_second_export: PathBuf,
    remote_before_second_export: PathBuf,
    remote_after_second_export: PathBuf,
}

fn updates_from_remote_lane() -> Updates {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create dev");
    h.bit("snap");
    h.bit("export");
    let after_first_export = snapshot(&h, "after-first-export");
    rewrite_comp1(&h, "v2");
    h.bit("snap");
    let before_second_export = snapshot(&h, "before-second-export");
    let remote_before_second_export = snapshot_remote(&h, "before-second-export");
    h.bit("export");
    let remote_after_second_export = snapshot_remote(&h, "after-second-export");
    Updates {
        h,
        after_first_export,
        before_second_export,
        remote_before_second_export,
        remote_after_second_export,
    }
}

/// update components from remote lane › running "bit import" when the local is behind › bit import should not only
/// bring the components but also merge the lane object; bit status should show the components as pending-updates;
/// bit checkout head --all should update them all to the head version
#[test]
fn import_when_the_local_lane_is_behind() {
    let u = updates_from_remote_lane();
    let h = &u.h;
    restore(h, &u.after_first_export);
    h.bit("import");
    settle();
    assert_eq!(
        head_of_lane(h, "dev", "comp1"),
        remote_head_of_lane(h, "dev", "comp1")
    );
    let s = h.status();
    assert_eq!(len(&s["outdatedComponents"]), 1, "{s}");
    h.bit("checkout head --all -x");
    assert_clean(h);
}

/// update components from remote lane › running "bit import" when the remote is behind › bit import should not
/// change the heads with the older snaps; bit status should still show the components as staged
#[test]
fn import_when_the_remote_lane_is_behind() {
    let u = updates_from_remote_lane();
    let h = &u.h;
    restore(h, &u.before_second_export);
    restore_remote(h, &u.remote_before_second_export);
    h.bit("import");
    settle();
    assert_ne!(
        head_of_lane(h, "dev", "comp1"),
        remote_head_of_lane(h, "dev", "comp1")
    );
    let s = h.status();
    assert_eq!(len(&s["stagedComponents"]), 1, "{s}");
}

/// update components from remote lane › running "bit import" when the remote and the local have diverged › bit
/// import should not change the heads with the older snaps; bit status should show the components as pending-merge;
/// bit merge with no args should merge them (with conflicts, --manual)
#[test]
fn import_when_the_local_and_remote_lanes_diverged() {
    let u = updates_from_remote_lane();
    let h = &u.h;
    restore(h, &u.after_first_export);
    // the remote without the second snap, otherwise the auto-import brings it
    restore_remote(h, &u.remote_before_second_export);
    rewrite_comp1(h, "v3");
    h.bit("snap");
    restore_remote(h, &u.remote_after_second_export);
    h.bit("import");
    settle();
    let local = head_of_lane(h, "dev", "comp1");
    assert_ne!(local, remote_head_of_lane(h, "dev", "comp1"));
    let s = h.status();
    assert_eq!(len(&s["mergePendingComponents"]), 1, "{s}");
    h.bit("merge --manual");
    let file = h.read(&format!("{}/index.js", root_dir(h, "comp1")));
    assert!(
        file.contains("<<<<<<<") && file.contains(">>>>>>>"),
        "conflict markers expected: {file}"
    );
    let s = h.status();
    assert_eq!(len(&s["mergePendingComponents"]), 0, "{s}");
}

// ------------------------------------------------------------------------------------------------------------------
// some components are on a lane some are not

fn some_on_a_lane_some_not() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("tag comp3");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    (h, b)
}

/// some components are on a lane some are not › bit list should not show components from the lanes
#[test]
fn list_remote_does_not_show_lane_components() {
    let (_h, b) = some_on_a_lane_some_not();
    let list = b.json(&format!("list {R}"));
    assert_eq!(len(&list), 1, "{list}");
}

/// some components are on a lane some are not › bit import should not throw
#[test]
fn import_all_of_a_scope_with_lane_only_components() {
    let (_h, b) = some_on_a_lane_some_not();
    b.bit(&format!("import {R}/* -x"));
    assert!(b.bitmap()["comp3"].is_object(), "{}", b.bitmap());
}

// ------------------------------------------------------------------------------------------------------------------
// deleting the local scope after exporting a lane

/// deleting the local scope after exporting a lane › should re-create scope.json with checkout to the lane specified
/// in the .bitmap file; bit import should not throw an error
#[test]
fn deleting_the_local_scope_after_exporting_a_lane() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    h.populate_in(R, 1);
    h.bit("snap");
    h.bit("export");
    recreate_local_scope(&h);
    assert_eq!(current_lane(&h), "dev");
    h.bit("import");
}

// ------------------------------------------------------------------------------------------------------------------
// importing snaps of other lanes

/// import from one lane to another directly › should block the import
#[test]
fn import_a_snap_of_another_lane_directly_is_blocked() {
    let h = Helper::with_remote(R);
    h.bit("lane create lane-a");
    h.populate_in(R, 1);
    h.bit("snap");
    h.bit("export");
    h.bit("lane create lane-b");
    rewrite_comp1(&h, "from-lane-b");
    h.bit("snap");
    h.bit("export");
    let head_on_lane_b = head_of_lane(&h, "lane-b", "comp1");
    sw(&h, "switch lane-a -x");
    rewrite_comp1(&h, "from-lane-a");
    h.bit("snap");
    h.bit("export");
    let head_on_lane_a = head_of_lane(&h, "lane-a", "comp1");
    h.fails(&format!("import {R}/comp1@{head_on_lane_b}"));
    assert_eq!(
        h.bitmap()["comp1"]["version"],
        head_on_lane_a.as_str(),
        "{}",
        h.bitmap()
    );
    assert_eq!(current_lane(&h), "lane-a");
}

/// importing a lane-a snap from a workspace that is not on lane-a › when on main › should block the import; › when on
/// another lane that does not have the component › should block the import
#[test]
fn import_a_lane_a_snap_from_main_or_another_lane_is_blocked() {
    let h = Helper::with_remote(R);
    h.bit("lane create lane-a");
    h.populate_in(R, 1);
    h.bit("snap");
    let head_on_lane_a = head_of_lane(&h, "lane-a", "comp1");
    h.bit("export");

    let main = h.another_workspace("ws-main", R);
    main.fails(&format!("import {R}/comp1@{head_on_lane_a}"));
    assert!(main.bitmap().get("comp1").is_none(), "{}", main.bitmap());

    let b = h.another_workspace("ws-lane-b", R);
    b.bit("lane create lane-b");
    b.fails(&format!("import {R}/comp1@{head_on_lane_a}"));
    assert!(b.bitmap().get("comp1").is_none(), "{}", b.bitmap());
}

/// lane-a (exported, then snapped once more locally, unexported) and lane-b (merged lane-a, exported) in `b`.
struct OtherLaneSnap {
    _h: Helper,
    b: Helper,
    head_on_lane_a: String,
    head_on_lane_b: String,
}

fn current_lane_has_the_component() -> OtherLaneSnap {
    let h = Helper::with_remote(R);
    h.bit("lane create lane-a");
    h.populate_in(R, 1);
    h.bit("snap");
    h.bit("export");
    let b = h.another_workspace("ws-lane-b", R);
    b.bit("lane create lane-b");
    b.bit(&format!("lane merge {R}/lane-a"));
    b.bit("export");
    let head_on_lane_b = head_of_lane(&b, "lane-b", "comp1");
    h.bit("snap --unmodified");
    let head_on_lane_a = head_of_lane(&h, "lane-a", "comp1");
    assert_ne!(head_on_lane_a, head_on_lane_b);
    OtherLaneSnap {
        _h: h,
        b,
        head_on_lane_a,
        head_on_lane_b,
    }
}

/// import from one lane to another directly when current lane does have the component › should not bring that snap
/// (legacy: the import succeeds and reports the snap as missing; previously it quietly imported the current lane's
/// version instead)
#[test]
fn import_a_snap_of_another_lane_when_the_current_lane_has_the_component_reports_missing() {
    let x = current_lane_has_the_component();
    let b = &x.b;
    let r = b.run(&format!("import {R}/comp1@{} --override", x.head_on_lane_a));
    assert!(r.ok, "{}", r.out);
    assert!(
        !b.run(&format!("cat-object {}", x.head_on_lane_a)).ok,
        "the lane-a snap must not be brought"
    );
}

/// import from one lane to another directly when current lane does have the component › should not not change
/// .bitmap
#[test]
fn import_a_snap_of_another_lane_when_the_current_lane_has_the_component_keeps_bitmap() {
    let x = current_lane_has_the_component();
    let b = &x.b;
    let _ = b.run(&format!("import {R}/comp1@{} --override", x.head_on_lane_a));
    assert!(
        !b.run(&format!("cat-object {}", x.head_on_lane_a)).ok,
        "the lane-a snap must not be brought"
    );
    assert_eq!(
        b.bitmap()["comp1"]["version"],
        x.head_on_lane_b.as_str(),
        "{}",
        b.bitmap()
    );
}

// ------------------------------------------------------------------------------------------------------------------
// checking out to a different version from main

/// checking out to a different version from main › bit import should bring the version in the bitmap; bit status
/// should not throw ComponentsPendingImport (legacy `init --reset-scope` is done here by re-creating `.bit`)
#[test]
fn import_after_reset_scope_brings_the_checked_out_main_version() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("tag --unmodified");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit("lane create dev");
    b.bar_foo();
    b.bit("snap");
    b.bit(&format!("import {R}/comp1@0.0.1 --save-in-lane -x"));
    b.bit("export");
    b.bit("checkout 0.0.2 comp1 -x");
    recreate_local_scope(&b);
    b.bit("import");
    b.bit(&format!("cat-component {R}/comp1@0.0.2"));
    let s = b.status();
    assert_eq!(len(&s["importPendingComponents"]), 0, "{s}");
}

// ------------------------------------------------------------------------------------------------------------------
// create comp on a lane then same on main

/// create comp on a lane then same on main › bit status should not throw
#[test]
fn status_with_a_new_component_named_like_a_fetched_lane_component() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    h.populate_in(R, 1);
    h.bit("snap");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.populate_in(R, 1);
    // legacy `bit fetch <lane> --lanes`; bitx: `lane fetch`
    b.bit(&format!("lane fetch {R}/dev"));
    let s = b.status();
    assert_eq!(len(&s["newComponents"]), 1, "{s}");
}

// ------------------------------------------------------------------------------------------------------------------
// lane import with env using "+" version for component peer dependency (snaps)

/// lane import with env using "+" version for component peer dependency (snaps) › should resolve "+" version and not
/// pass it directly to pnpm
#[test]
fn lane_import_with_a_plus_peer_version_in_the_env() {
    let h = Helper::with_remote(R);
    h.write(
        "comp1/index.js",
        "module.exports = function() { return \"comp1\"; };",
    );
    h.bit("add comp1");
    h.write(
        "empty-env/empty-env.bit-env.ts",
        "export class EmptyEnv {}\nexport default new EmptyEnv();\n",
    );
    h.write(
        "empty-env/index.ts",
        "export { EmptyEnv } from './empty-env.bit-env';",
    );
    h.bit("add empty-env");
    h.bit("env set empty-env teambit.envs/env");
    h.write(
        "empty-env/env.jsonc",
        &format!("{{\n  \"policy\": {{\n    \"peers\": [\n      {{\n        \"name\": \"@{R}/comp1\",\n        \"version\": \"+\",\n        \"supportedRange\": \"^0.0.1\"\n      }}\n    ]\n  }}\n}}\n"),
    );
    h.write(
        "comp2/index.js",
        "module.exports = function() { return \"comp2\"; };",
    );
    h.bit("add comp2");
    h.bit("env set comp2 empty-env");
    h.bit("lane create dev");
    h.bit("snap");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    let out = sw(&b, &format!("lane import {R}/dev --pattern {R}/comp2"));
    assert!(
        !out.contains("isn't supported by any available resolver"),
        "{out}"
    );
    assert!(!out.contains("@+"), "{out}");
    assert!(b.bitmap()["comp2"].is_object(), "{}", b.bitmap());
}

// ------------------------------------------------------------------------------------------------------------------
// getting new components from the lane

struct NewOnLane {
    h: Helper,
    b: Helper,
    second_workspace: PathBuf,
}

/// The lane has comp1; `b` imported it; then `h` adds comp2 (comp1 requires it) on the lane and exports.
fn new_components_on_the_lane() -> NewOnLane {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    h.populate_in(R, 1);
    h.bit("snap");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("lane import {R}/dev -x"));
    let second_workspace = snapshot(&b, "second");
    h.write(
        "comp1/index.js",
        &format!(
            "const comp2 = require('@{R}/comp2');\nmodule.exports = () => 'comp1 and ' + comp2();"
        ),
    );
    h.write("comp2/index.js", "module.exports = () => 'comp2';");
    h.bit("add comp2");
    h.bit("link");
    h.bit("snap");
    h.bit("export");
    NewOnLane {
        h,
        b,
        second_workspace,
    }
}

/// getting new components from the lane › bit checkout with --workspace-only flag should not add the component …;
/// bit checkout without --workspace-only flag should add the new components
#[test]
fn checkout_head_brings_new_lane_components_unless_workspace_only() {
    let n = new_components_on_the_lane();
    let b = &n.b;
    b.bit("checkout head -x --workspace-only");
    assert_eq!(len(&b.json("list")), 1, "{}", b.json("list"));
    b.bit("checkout head -x");
    assert_eq!(len(&b.json("list")), 2, "{}", b.json("list"));
}

/// getting new components from the lane › when the new component is soft-removed › bit checkout with
/// --workspace-only flag, should not suggest omitting it; bit checkout head should not add it
#[test]
fn checkout_head_does_not_bring_a_soft_removed_new_lane_component() {
    let n = new_components_on_the_lane();
    let (h, b) = (&n.h, &n.b);
    h.bit("delete comp2 --silent --lane");
    h.write("comp1/index.js", "");
    h.bit("snap");
    h.bit("export");
    restore(b, &n.second_workspace);
    b.bit("import");
    settle();
    let out = b.bit("checkout head -x");
    assert!(!out.contains("comp2"), "comp2 must not be mentioned: {out}");
    assert_eq!(ids(b).len(), 1, "{:?}", ids(b));
    assert!(b.bitmap().get("comp2").is_none(), "{}", b.bitmap());
}

// ------------------------------------------------------------------------------------------------------------------
// "bit lane import" current-lane behavior

/// The remote lane `lane-a` with comp1.
fn remote_lane_a() -> Helper {
    let h = Helper::with_remote(R);
    h.bit("lane create lane-a");
    h.populate_in(R, 1);
    h.bit("snap");
    h.bit("export");
    h
}

/// "bit lane import" current-lane behavior › when on the default lane (main) › should switch to the imported lane
#[test]
fn lane_import_from_main_switches_to_the_lane() {
    let h = remote_lane_a();
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("lane import {R}/lane-a -x"));
    assert_eq!(current_lane(&b), "lane-a");
}

/// "bit lane import" current-lane behavior › when on a different lane with an uncommitted edit to a tracked component
/// › should not switch lanes; should preserve the uncommitted edit to the tracked component; should keep the lane-b
/// component in the workspace; should make the imported lane appear in "bit lane list"
#[test]
fn lane_import_from_another_lane_does_not_switch() {
    let h = remote_lane_a();
    let b = h.another_workspace("ws2", R);
    b.bit("lane create lane-b");
    b.write(
        "comp-on-b/index.js",
        "module.exports = () => 'comp-on-b initial';",
    );
    b.bit("add comp-on-b");
    b.bit("snap");
    let local_edit = "// uncommitted local edit on lane-b";
    b.write("comp-on-b/index.js", local_edit);
    sw(&b, &format!("lane import {R}/lane-a -x"));
    assert_eq!(current_lane(&b), "lane-b");
    assert_eq!(b.read("comp-on-b/index.js"), local_edit);
    assert!(
        ids(&b).iter().any(|id| id.contains("comp-on-b")),
        "{:?}",
        ids(&b)
    );
    assert!(
        lane_names(&b).contains(&"lane-a".to_string()),
        "{:?}",
        lane_names(&b)
    );
}

/// "bit lane import" current-lane behavior › when on the same lane being imported › running "bit lane import" for the
/// current lane › should keep the same current lane; should preserve uncommitted local file changes; should fetch the
/// latest lane head from the remote
#[test]
fn lane_import_of_the_current_lane_fetches_and_keeps_local_changes() {
    let h = remote_lane_a();
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("lane import {R}/lane-a -x"));
    let local_file = format!("{}/local.ts", root_dir(&b, "comp1"));
    let content = "// uncommitted local change";
    b.write(&local_file, content);

    let c = h.another_workspace("ws3", R);
    sw(&c, &format!("lane import {R}/lane-a -x"));
    c.bit("snap --unmodified");
    c.bit("export");
    let new_remote_head = remote_head_of_lane(&c, "lane-a", "comp1");

    sw(&b, &format!("lane import {R}/lane-a -x"));
    assert_eq!(current_lane(&b), "lane-a");
    assert_eq!(b.read(&local_file), content);
    assert_eq!(head_of_lane(&b, "lane-a", "comp1"), new_remote_head);
}
