//! Lanes, stash, checkout and switch (e2e/harmony/lanes/*.e2e.ts, e2e/harmony/stash.e2e.ts, as ported in
//! teambit/bit#10813 `native/cli/tests/e2e/harmony/lanes/*`): create, switch, snap on a lane, export a lane to a
//! scope-directory remote, import/switch it in another workspace, merge it to main, remove and rename lanes, stash.
//! Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.

use crate::common;

use common::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const R: &str = "remote-scope";
const FOO_V2: &str = "module.exports = function foo() { return 'got foo v2'; };";
const FOO_V3: &str = "module.exports = function foo() { return 'got foo v3'; };";

/// Wait for bitx's detached background work (`refresh-heads` after an offline-first switch, `__complete-fetch` after
/// a lean `lane import`) to finish, so the next step doesn't race it (see the `background_refresh_*` case: that race
/// is itself a bitx bug, kept out of the other cases).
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

/// A copy of the workspace (`clone_workspace`), restorable with `restore`.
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

/// `bit lane show <lane> --json`: the head of the component named `name`.
fn head_of_lane(h: &Helper, lane: &str, name: &str) -> String {
    let lane_obj = h.json(&format!("lane show {lane}"));
    lane_obj["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"].as_str().is_some_and(|id| id == name || id.ends_with(&format!("/{name}"))) || c["id"]["name"] == name)
        .unwrap_or_else(|| panic!("{name} not on lane {lane}: {lane_obj}"))["head"]
        .as_str()
        .unwrap()
        .to_string()
}

/// The lanes of `bit lane list --json` by name.
fn lane_names(h: &Helper, extra: &str) -> Vec<String> {
    let v = h.json(&format!("lane list {extra}"));
    v["lanes"].as_array().into_iter().flatten().filter_map(|l| l["name"].as_str().map(String::from)).collect()
}

fn current_lane(h: &Helper) -> Value {
    h.json("lane current")
}

/// The components tracked in `.bitmap` (keys not starting with `_` or `$`).
fn bitmap_components(h: &Helper) -> Vec<String> {
    h.bitmap().as_object().unwrap().iter().filter(|(k, v)| !k.starts_with('_') && !k.starts_with('$') && v.is_object()).map(|(k, _)| k.clone()).collect()
}

/// The remote scope directory's index.json.
fn remote_index(h: &Helper, scope: &str) -> Value {
    let p = h.root.join(scope).join("index.json");
    fs::read_to_string(&p).map(|s| serde_json::from_str(&s).unwrap()).unwrap_or(Value::Null)
}

fn remote_lane_names(h: &Helper, scope: &str) -> Vec<String> {
    remote_index(h, scope)["lanes"].as_array().into_iter().flatten().filter_map(|l| l["id"]["name"].as_str().map(String::from)).collect()
}

/// The workspace-relative directory of a tracked component (its `.bitmap` rootDir).
fn root_dir(h: &Helper, key: &str) -> String {
    h.bitmap()[key]["rootDir"].as_str().unwrap_or_else(|| panic!("{key} has no rootDir: {}", h.bitmap())).to_string()
}

/// Rewrite comp1..compN with a suffix (populateComponents(n, rewire, suffix)), keeping their dependency chain.
fn modify_comps(h: &Helper, scope: &str, count: usize, suffix: &str) {
    for i in 1..=count {
        let body = if i == count {
            format!("module.exports = () => 'comp{i}{suffix}';")
        } else {
            let next = i + 1;
            format!("const comp{next} = require('@{scope}/comp{next}');\nmodule.exports = () => 'comp{i}{suffix} and ' + comp{next}();")
        };
        let dir = h.bitmap()[format!("comp{i}")]["rootDir"].as_str().map(String::from).unwrap_or(format!("comp{i}"));
        h.write(&format!("{dir}/index.js"), &body);
    }
}

fn status_len(h: &Helper, key: &str) -> usize {
    len(&h.status()[key])
}

/// The status sections that must be empty for a clean workspace.
fn assert_clean(h: &Helper) {
    let s = h.status();
    for key in ["newComponents", "modifiedComponents", "stagedComponents", "outdatedComponents", "mergePendingComponents"] {
        assert_eq!(len(&s[key]), 0, "{key}: {s}");
    }
}

/// `setWorkspaceWithRemoteScope` + `populateComponents(n)` + `tag` + `export` on main.
fn exported_main(n: usize) -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, n);
    h.bit("tag");
    h.bit("export");
    h
}

// ------------------------------------------------------------------------------------------------------------------
// lane-basic-operations.e2e.ts

/// bit lane basic operations › creating a lane without components; lane current; lane change-scope
#[test]
fn create_lane_without_component_and_lane_current() {
    let h = Helper::new();
    let main = current_lane(&h);
    assert_eq!(main["isDefault"], true, "{main}");
    assert_eq!(main["name"], "main", "{main}");
    h.bit("lane create dev");
    let lanes = h.json("lane list");
    assert_eq!(lanes["currentLane"], "dev", "{lanes}");
    assert!(lane_names(&h, "").contains(&"dev".to_string()));
    let show = h.json("lane show dev");
    assert_eq!(show["id"]["scope"], "my-scope", "{show}");
    let cur = current_lane(&h);
    assert_eq!(cur["isDefault"], false, "{cur}");
    assert_eq!(cur["name"], "dev", "{cur}");
    assert!(cur["scope"].is_string(), "{cur}");
    h.bit("lane change-scope my-remote");
    let show = h.json("lane show dev");
    assert_eq!(show["id"]["scope"], "my-remote", "{show}");
}

/// bit lane basic operations › main => lane => main => lane; creating components on lanes that do not exist on main;
/// creating a new lane to a different scope than main
#[test]
fn main_to_lane_switch_and_on_lanes_only() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create dev");
    h.bit("snap -m s1");
    sw(&h, "switch main -x");
    assert_eq!(current_lane(&h)["name"], "main");
    assert_eq!(h.bitmap()["comp1"]["isAvailableOnCurrentLane"], false, "{}", h.bitmap());
    sw(&h, "switch dev -x");
    assert_eq!(current_lane(&h)["name"], "dev");
    assert!(h.path("comp1/index.js").is_file());

    let b = h.another_workspace("ws2", R);
    b.write("comp1/index.js", "module.exports = () => 'comp1';");
    b.bit("add comp1");
    b.bit("lane create dev --scope some-scope");
    assert_eq!(current_lane(&b)["scope"], "some-scope");
}

/// bit lane basic operations › creating components on lanes, that do not exist on main: `.bitmap` marks them
/// `onLanesOnly`
#[test]
fn a_new_component_snapped_on_a_lane_is_on_lanes_only() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create dev");
    h.bit("snap -m s1");
    assert_eq!(h.bitmap()["comp1"]["onLanesOnly"], true, "{}", h.bitmap());
}

/// bit lane basic operations › lane-a => lane-b => lane-c: a lane created from a lane is forked from it
#[test]
fn lane_a_to_lane_b_to_lane_c() {
    let h = exported_main(2);
    h.bit("lane create lane-a");
    modify_comps(&h, R, 2, " v2");
    h.bit("snap -m s1");
    h.bit("export");
    h.bit("lane create lane-b");
    let s = h.status();
    assert_eq!(len(&s["stagedComponents"]), 0, "{s}");
    assert_eq!(len(&s["modifiedComponents"]), 0, "{s}");
    // lane-b starts with lane-a's heads
    assert_eq!(head_of_lane(&h, "lane-b", "comp1"), head_of_lane(&h, "lane-a", "comp1"));
    sw(&h, "switch lane-a -x");
    assert_eq!(h.bitmap()["_bit_lane"]["exported"], true, "{}", h.bitmap());
}

/// bit lane basic operations › lane-a => lane-b => lane-c: lane-c, created from the new (unexported) lane-b, is forked
/// from what lane-b was forked from (lane-a)
#[test]
fn a_lane_from_a_new_lane_is_forked_from_the_exported_one() {
    let h = exported_main(2);
    h.bit("lane create lane-a");
    modify_comps(&h, R, 2, " v2");
    h.bit("snap -m s1");
    h.bit("export");
    h.bit("lane create lane-b");
    h.bit("lane create lane-c");
    let lanes = h.json("lane list");
    let c = lanes["lanes"].as_array().unwrap().iter().find(|l| l["name"] == "lane-c").cloned().unwrap();
    let mut hash = c["hash"].as_str().unwrap_or_default().to_string();
    if hash.is_empty() {
        hash = h.json("lane show lane-c")["hash"].as_str().unwrap_or_default().to_string();
    }
    let obj: Value = serde_json::from_str(&h.bit(&format!("cat-object {hash}"))).unwrap();
    assert_eq!(obj["forkedFrom"]["name"], "lane-a", "{obj}");
}

// ------------------------------------------------------------------------------------------------------------------
// lane-export.e2e.ts

/// bit lane export operations › exporting the lane, then importing the component on main elsewhere
#[test]
fn exporting_the_lane_and_importing_component() {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("snap -m s1");
    h.bit("export");
    h.bit("lane create dev");
    h.write("bar/foo.js", FOO_V2);
    h.bit("snap -m s2");
    h.bit("export");
    assert_clean(&h);
    let bm = h.bitmap();
    assert_eq!(bm["_bit_lane"]["id"]["name"], "dev", "{bm}");
    assert_eq!(bm["_bit_lane"]["id"]["scope"], R, "{bm}");
    assert_eq!(bm["_bit_lane"]["exported"], true, "{bm}");
    assert_eq!(remote_lane_names(&h, R), vec!["dev"]);
    // the remote lane points at the lane's head
    let lane_head = head_of_lane(&h, "dev", "bar/foo");
    let idx = remote_index(&h, R);
    assert!(idx["lanes"][0]["hash"].is_string(), "{idx}");
    let lane_obj: Value = serde_json::from_str(&h.bit(&format!("cat-object {}", idx["lanes"][0]["hash"].as_str().unwrap()))).unwrap();
    assert_eq!(lane_obj["components"][0]["head"], lane_head.as_str(), "{lane_obj}");

    // a workspace on main imports the component: main's version, not a lane-only one
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/bar/foo -x"));
    let key = bitmap_components(&b).pop().unwrap();
    assert!(b.bitmap()[&key].get("onLanesOnly").is_none() || b.bitmap()[&key]["onLanesOnly"] == false, "{}", b.bitmap());
    let dir = root_dir(&b, &key);
    assert_eq!(b.read(&format!("{dir}/foo.js")), FOO_FIXTURE);
}

/// bit lane export operations › exporting the lane: `lane list --remote <scope>` lists it (a scope-directory remote)
#[test]
fn lane_list_remote_on_a_scope_directory_remote() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create dev");
    h.bit("snap -m s1");
    h.bit("export");
    let remote = h.json(&format!("lane list --remote {R}"));
    let names: Vec<&str> = remote["lanes"].as_array().into_iter().flatten().filter_map(|l| l["name"].as_str()).collect();
    assert_eq!(names, vec!["dev"], "{remote}");
    let show = h.json(&format!("lane show {R}/dev --remote"));
    assert_eq!(len(&show["components"]), 1, "{show}");
}

/// bit lane remove --remote: the lane leaves the remote's index; a lane it doesn't have is reported, not an error
#[test]
fn lane_remove_remote_deletes_the_remote_lane() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create dev");
    h.bit("snap -m s1");
    h.bit("export");
    assert_eq!(remote_lane_names(&h, R), vec!["dev"]);
    // not merged into main: refused without --force (legacy Lanes.removeLanes)
    let refused = h.fails(&format!("lane remove {R}/dev --remote --silent"));
    assert!(refused.contains("not fully merged"), "{refused}");
    let out = h.bit(&format!("lane remove {R}/dev --remote --silent --force"));
    assert!(out.contains("deleted"), "{out}");
    assert!(remote_lane_names(&h, R).is_empty(), "{}", remote_index(&h, R));
    let again = h.fails(&format!("lane remove {R}/dev --remote --silent --force"));
    assert!(again.contains("was not found"), "{again}");
    // a bare name isn't enough for a remote lane
    h.fails("lane remove dev --remote --silent");
}

/// bit lane export operations › exporting a lane to a different scope than the component scope
#[test]
fn export_lane_to_a_different_scope() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("snap -m s1");
    h.bit("export");
    h.remote("other-scope");
    h.bit("lane create dev");
    h.bit("lane change-scope other-scope");
    h.write("comp1/comp1.spec.js", "");
    h.bit("snap -m s2");
    h.bit("export");
    assert_eq!(remote_lane_names(&h, "other-scope"), vec!["dev"]);
    assert!(remote_lane_names(&h, R).is_empty(), "{}", remote_index(&h, R));
    assert_eq!(current_lane(&h)["scope"], "other-scope");
    assert_clean(&h);
    // the main version is still importable from the component's scope
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 -x"));
    assert_eq!(bitmap_components(&b).len(), 1);
    // and the lane from the lane's scope
    let c = h.another_workspace("ws3", R);
    sw(&c, "switch other-scope/dev -x");
    let dir = root_dir(&c, "comp1");
    assert!(c.path(&format!("{dir}/comp1.spec.js")).is_file(), "{}", c.bitmap());
}

/// bit lane export operations › tag on main, export, create lane and snap: the lane's snaps are staged
#[test]
fn snap_on_a_lane_is_staged_until_exported() {
    let h = exported_main(2);
    h.bit("lane create dev");
    modify_comps(&h, R, 2, " v2");
    h.bit("snap -m s1");
    assert_eq!(status_len(&h, "stagedComponents"), 2);
    assert_eq!(h.listed(&format!("{R}/comp1"))["stagedVersions"], 1);
    h.bit("export");
    assert_eq!(status_len(&h, "stagedComponents"), 0);
}

/// bit lane export operations › export on main then on a lane; deleting the local scope after exporting a lane
#[test]
fn deleting_the_local_scope_after_exporting_a_lane() {
    let h = exported_main(1);
    h.bit("lane create dev");
    h.bar_foo();
    h.bit("snap -m s1");
    h.bit("export");
    recreate_local_scope(&h);
    // nothing in the local scope: import the lane back
    sw(&h, &format!("lane import {R}/dev -x"));
    // legacy runs `bit import` (no ids: every .bitmap component); bitx's import needs ids
    h.bit(&format!("import {R}/comp1 --objects"));
    let s = h.status();
    assert_eq!(len(&s["importPendingComponents"]), 0, "{s}");
    assert_eq!(len(&s["modifiedComponents"]), 0, "{s}");
}

/// Delete the local scope (`.bit`) and create an empty one with the same remotes. bitx's `init` refuses in an existing
/// workspace (see `init_recreates_a_deleted_local_scope`), so workspace.jsonc and .bitmap are put aside meanwhile.
fn recreate_local_scope(h: &Helper) {
    let scope_json = h.read(".bit/scope.json");
    let bitmap = h.read(".bitmap");
    let wsjsonc = h.read("workspace.jsonc");
    h.remove(".bit");
    h.remove(".bitmap");
    h.remove("workspace.jsonc");
    h.bit(&format!("init --bitmap --default-scope {R}"));
    h.write(".bit/scope.json", &scope_json);
    h.write(".bitmap", &bitmap);
    h.write("workspace.jsonc", &wsjsonc);
}

/// bit lane export operations › export on main then on a lane, delete the local scope, `bit init`: it recreates the
/// scope in the existing workspace
#[test]
fn init_recreates_a_deleted_local_scope() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create dev");
    h.bit("snap -m s1");
    h.bit("export");
    let scope_json = h.read(".bit/scope.json");
    h.remove(".bit");
    h.bit("init");
    assert!(h.path(".bit/objects").is_dir() || h.path(".bit").is_dir());
    h.write(".bit/scope.json", &scope_json);
    h.bit("lane current");
}

/// bit lane export operations › export multiple snaps on lane when the remote has it already
#[test]
fn export_multiple_snaps_on_a_lane() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create dev");
    h.bit("snap -m s1");
    h.bit("export");
    h.write("comp1/index.js", "module.exports = () => 's2';");
    h.bit("snap -m s2");
    h.write("comp1/index.js", "module.exports = () => 's3';");
    h.bit("snap -m s3");
    h.bit("export");
    assert_clean(&h);
    let head = head_of_lane(&h, "dev", "comp1");
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("switch {R}/dev -x"));
    assert_eq!(b.bitmap()["comp1"]["version"], head.as_str(), "{}", b.bitmap());
    let dir = root_dir(&b, "comp1");
    assert!(b.read(&format!("{dir}/index.js")).contains("s3"));
}

/// bit lane export operations › export interrupted, reset, snap then import: the local lane is merge-pending
#[test]
fn export_interrupted_reset_snap_then_import() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create dev");
    h.bit("snap -m s1");
    h.bit("export");
    h.write("comp1/index.js", "module.exports = () => 's2';");
    h.bit("snap -m s2");
    let before = snapshot(&h, "before-export");
    h.bit("export");
    let remote_head = head_of_lane(&h, "dev", "comp1");
    restore(&h, &before);
    h.bit("reset --all");
    h.write("comp1/index.js", "module.exports = () => 's2-alt';");
    h.bit("snap -m s2-alt");
    h.bit("lane fetch");
    let s = h.status();
    assert_eq!(len(&s["mergePendingComponents"]), 1, "{s}");
    h.fails("export");
    h.bit("reset --all");
    h.bit("checkout reset");
    h.bit("checkout head -x");
    assert_eq!(h.bitmap()["comp1"]["version"], remote_head.as_str(), "{}", h.bitmap());
    assert!(h.read("comp1/index.js").contains("'s2'"), "{}", h.read("comp1/index.js"));
    h.write("comp1/index.js", "module.exports = () => 's3';");
    h.bit("snap -m s3");
    h.bit("export");
    assert_clean(&h);
}

// ------------------------------------------------------------------------------------------------------------------
// switch-lanes.e2e.ts

/// bit lane command › switch to a remote lane, diff, snap; switch with --alias; switch to a local lane
#[test]
fn switch_to_remote_lane_diff_snap_alias_and_local_lane() {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("snap -m s1");
    h.bit("export");
    h.bit("lane create dev");
    h.write("bar/foo.js", FOO_V2);
    h.bit("snap -m s2");
    h.bit("export");

    let b = h.another_workspace("ws2", R);
    let before_switch = snapshot(&b, "ws2-before-switch");
    sw(&b, &format!("switch {R}/dev -x"));
    let key = bitmap_components(&b).pop().expect("a component after switching");
    let foo = format!("{}/foo.js", root_dir(&b, &key));
    assert_eq!(b.read(&foo), FOO_V2);
    assert_eq!(b.bitmap()["_bit_lane"]["id"]["name"], "dev");
    assert_eq!(len(&b.json("lane show dev")["components"]), 1);
    assert_clean(&b);
    assert_eq!(b.json("lane list")["currentLane"], "dev");
    b.write(&foo, FOO_V3);
    let diff = b.bit("diff");
    assert!(diff.contains("got foo v2") && diff.contains("got foo v3"), "{diff}");
    b.bit("snap -m s3");
    assert_eq!(status_len(&b, "stagedComponents"), 1);

    restore(&b, &before_switch);
    sw(&b, &format!("switch {R}/dev --alias my-new-lane -x"));
    assert_eq!(len(&b.json("lane show my-new-lane")["components"]), 1);
    assert_eq!(b.bitmap()["_bit_lane"]["id"]["name"], "dev", "the remote name stays: {}", b.bitmap());
    b.bit("lane create int");
    sw(&b, "switch main -x");
    sw(&b, "switch int -x");
    assert_eq!(current_lane(&b)["name"], "int");
}

/// bit lane command › switching lanes with deleted files: a file added on the lane is gone on main
#[test]
fn switch_lanes_with_deleted_files() {
    let h = exported_main(1);
    h.bit("lane create migration");
    h.write("comp1/comp1.spec.js", "");
    h.bit("snap -m s1");
    sw(&h, "switch main -x");
    assert!(!h.path("comp1/comp1.spec.js").exists());
    sw(&h, "switch migration -x");
    assert!(h.path("comp1/comp1.spec.js").exists());
}

/// bit lane command › switching lanes and importing in a new scope from remote scope: import on a lane gets main's
/// version of a component the lane doesn't have
#[test]
fn import_on_a_lane_of_a_component_only_on_main() {
    let h = Helper::with_remote(R);
    let main_ws = snapshot(&h, "main");
    h.bit("lane create dev");
    let lane_ws = snapshot(&h, "lane");
    sw(&h, "switch main -x");
    h.populate_in(R, 2);
    h.bit("tag");
    h.bit("export");
    sw(&h, "switch dev -x");
    h.write("comp1/comp.model.js", "");
    h.write("comp2/comp.model.js", "");
    h.bit("snap -m s1");
    h.bit("export");

    restore(&h, &main_ws);
    h.bit(&format!("import {R}/* -x"));
    let list = h.json("list");
    assert_eq!(len(&list), 2, "{list}");
    assert!(list.as_array().unwrap().iter().all(|c| c["currentVersion"] == "0.0.1"), "{list}");

    restore(&h, &lane_ws);
    h.bit(&format!("import {R}/comp2 -x"));
    let list = h.json("list");
    assert_eq!(len(&list), 1, "{list}");
    assert_ne!(list[0]["currentVersion"], "0.0.1", "the lane's version of comp2: {list}");
}

/// bit lane command › switch with --force-ours: the workspace files stay as they are
#[test]
fn switch_force_ours_keeps_the_files() {
    let h = exported_main(1);
    h.bit("lane create dev");
    h.write("comp1/index.js", "module.exports = () => 'comp1 v2';");
    h.bit("snap -m s1");
    h.bit("export");
    sw(&h, "switch main -x --force-ours");
    assert_eq!(current_lane(&h)["name"], "main");
    assert!(h.read("comp1/index.js").contains("v2"), "--force-ours keeps the files: {}", h.read("comp1/index.js"));
}

/// bit lane command › switch to main after importing a lane
#[test]
fn switch_to_main_after_importing_a_lane() {
    let h = exported_main(1);
    h.bit("lane create dev");
    modify_comps(&h, R, 1, " v2");
    h.bit("snap -m s1");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 -x"));
    sw(&b, &format!("switch {R}/dev -x"));
    sw(&b, "switch main -x");
    let key = bitmap_components(&b).pop().unwrap();
    assert_eq!(b.bitmap()[&key]["version"], "0.0.1", "{}", b.bitmap());
    let e = b.listed(&format!("{R}/comp1"));
    assert_eq!(e["localVersion"], "0.0.1", "{e}");
    assert_eq!(e["currentVersion"], "0.0.1", "{e}");
}

/// bit lane command › switch to main after merging the lane somewhere else: checkout head brings the component to main
#[test]
fn switch_to_main_after_merge_elsewhere_then_checkout_head() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create dev");
    h.bit("snap -m s1");
    h.bit("export");
    let orig = snapshot(&h, "orig");
    sw(&h, "switch main -x");
    h.bit("lane merge dev -x");
    h.bit("export");
    restore(&h, &orig);
    sw(&h, "switch main -x");
    assert_eq!(h.bitmap()["comp1"]["isAvailableOnCurrentLane"], false, "comp1 is not on main yet here: {}", h.bitmap());
    assert_eq!(status_len(&h, "unavailableOnMain"), 1);
    h.bit("checkout head -x");
    assert_ne!(h.bitmap()["comp1"]["isAvailableOnCurrentLane"], false, "checkout head brings in main's comp1: {}", h.bitmap());
    assert_eq!(status_len(&h, "unavailableOnMain"), 0);
}

/// bit lane command › a component unavailable on the current lane isn't a workspace component (legacy's
/// bitmap.getAllIdsAvailableOnLane): status doesn't list it when its dependency changes, snap doesn't take it along
#[test]
fn status_on_a_lane_skips_components_unavailable_on_it() {
    let h = exported_main(1);
    h.bit("lane create dev");
    h.write("comp2/index.js", &format!("const comp1 = require('@{R}/comp1');\nmodule.exports = () => 'comp2 and ' + comp1();"));
    h.bit("add comp2");
    h.bit("snap -m s1");
    h.bit("export");
    sw(&h, "switch main -x");
    h.bit("lane create dev2");
    assert_eq!(h.bitmap()["comp2"]["isAvailableOnCurrentLane"], false, "comp2 is on dev only: {}", h.bitmap());
    let comp2_version = h.bitmap()["comp2"]["version"].clone();
    h.write("comp1/index.js", "module.exports = () => 'comp1 v2';");
    let s = h.status();
    assert_eq!(s["modifiedComponents"], serde_json::json!([format!("{R}/comp1")]), "{s}");
    for key in ["newComponents", "autoTagPendingComponents", "dependencyUpdateComponents", "unavailableOnMain", "componentsWithIssues"] {
        assert_eq!(len(&s[key]), 0, "{key}: {s}");
    }
    h.bit("snap -m s2");
    assert_eq!(h.bitmap()["comp2"]["version"], comp2_version, "comp2 isn't snapped along: {}", h.bitmap());
    assert_eq!(h.bitmap()["comp2"]["isAvailableOnCurrentLane"], false, "{}", h.bitmap());
    assert_eq!(status_len(&h, "modifiedComponents"), 0, "{}", h.status());
}

/// bitx-only (offline-first switch): the lane was merged into main on the remote and tagged there, main here is still
/// the version the lane started from. Switching to main from the lane, with a local change on the lane's line, goes to
/// main's head on the remote (the stale local head would revert the lane and conflict with the change), like legacy
#[test]
fn switch_to_main_fetches_when_the_local_main_is_behind_the_lane() {
    let h = exported_main(1);
    h.bit("lane create dev");
    h.write("comp1/index.js", "module.exports = () => 'dev';\n");
    h.bit("snap -m s1");
    h.bit("export");
    let on_lane = snapshot(&h, "on-lane");
    sw(&h, "switch main -x");
    h.bit("lane merge dev -x");
    h.bit("tag --unmodified");
    h.bit("export");
    restore(&h, &on_lane);
    h.write("comp1/index.js", "module.exports = () => 'dev, changed';\n");
    sw(&h, "switch main -x");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2", "{}", h.bitmap());
    assert_eq!(h.read("comp1/index.js"), "module.exports = () => 'dev, changed';\n");
}

/// bit lane command › switch from main to a lane when main has staged components: refused
#[test]
fn switch_from_main_with_staged_components_is_refused() {
    let h = exported_main(1);
    h.bit("lane create dev");
    h.write("comp1/index.js", "module.exports = () => 'dev';");
    h.bit("snap -m s1");
    h.bit("export");
    sw(&h, "switch main -x");
    h.write("comp1/index.js", "module.exports = () => 'v2';");
    h.bit("tag");
    h.fails("switch dev -x");
    assert_eq!(current_lane(&h)["name"], "main");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2");
}

/// bit lane command › switch to main / to a lane when it has updates on the remote (bitx: `--fetch`; by default
/// bitx switches to the local state and checks the remote in the background)
#[test]
fn switch_fetch_gets_remote_updates_on_main_and_lane() {
    let h = exported_main(1);
    h.remote("lane-scope");
    h.bit("lane create dev --scope lane-scope");
    h.write("comp1/index.js", "module.exports = () => 's1';");
    h.bit("snap -m s1");
    let first_snap = head_of_lane(&h, "dev", "comp1");
    h.bit("export");
    let before_main = snapshot(&h, "before-main");
    sw(&h, "switch main -x");
    h.write("comp1/index.js", "module.exports = () => 'v2';");
    h.bit("tag");
    h.bit("export");
    restore(&h, &before_main);
    sw(&h, "switch main -x --skip-fetch");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.1");
    restore(&h, &before_main);
    sw(&h, "switch main -x --fetch");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2", "{}", h.bitmap());

    let before_lane = snapshot(&h, "before-lane");
    sw(&h, "switch dev -x");
    h.write("comp1/index.js", "module.exports = () => 's2';");
    h.bit("snap -m s2");
    let head = head_of_lane(&h, "dev", "comp1");
    h.bit("export");
    restore(&h, &before_lane);
    sw(&h, "switch dev -x --skip-fetch");
    assert_eq!(h.bitmap()["comp1"]["version"], first_snap.as_str());
    restore(&h, &before_lane);
    sw(&h, "switch dev -x --fetch");
    assert_eq!(h.bitmap()["comp1"]["version"], head.as_str(), "{}", h.bitmap());
}

/// bit lane command › switch to main when only one component was snapped on a lane; switch with --force-ours;
/// switching lanes while a component file has uncommitted local changes; --skip-fetch to a lane not in the scope
#[test]
fn switch_partial_lane_force_ours_and_uncommitted_changes() {
    let h = exported_main(2);
    h.bit("lane create dev");
    h.write("comp1/index.js", "module.exports = () => 'comp1 v2';");
    h.bit("snap comp1 -m s1");
    h.bit("export");
    sw(&h, "switch main -x");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.1");
    assert_eq!(h.bitmap()["comp2"]["version"], "0.0.1");
    assert!(!h.read("comp1/index.js").contains("v2"));
    sw(&h, "switch dev -x");
    assert_eq!(current_lane(&h)["name"], "dev");
    assert!(h.read("comp1/index.js").contains("v2"));

    let b = exported_main(1);
    b.bit("lane create dev");
    b.write("comp1/index.js", "module.exports = () => 'dev';");
    b.bit("snap -m s1");
    b.bit("export");
    b.bit("lane create lane-b");
    b.write("comp1/index.js", "module.exports = () => 'lane-b content';");
    b.bit("snap comp1 -m s-b");
    b.bit("export");
    sw(&b, "switch dev -x");
    let marker = "// uncommitted local edit on dev";
    b.write("comp1/index.js", marker);
    b.fails("switch lane-b -x");
    assert_eq!(b.read("comp1/index.js"), marker);
    assert_eq!(current_lane(&b)["name"], "dev");

    let c = b.another_workspace("ws2", R);
    c.fails(&format!("switch {R}/dev -x --skip-fetch"));
    assert_eq!(current_lane(&c)["name"], "main");
}

// ------------------------------------------------------------------------------------------------------------------
// import-lanes.e2e.ts, merge-lanes-remote.e2e.ts

/// import lanes › fetching lanes objects without writing to the workspace (bitx: `lane fetch`)
#[test]
fn fetching_lane_objects_without_writing_to_workspace() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("lane create dev");
    h.bit("snap -m s1");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("lane fetch {R}/dev"));
    assert!(bitmap_components(&b).is_empty(), "{}", b.bitmap());
    assert!(b.bitmap().get("_bit_lane").is_none());
    assert_eq!(current_lane(&b)["name"], "main");
    assert_clean(&b);
    // the lane's component objects are in the local scope now
    let head = head_of_lane(&h, "dev", "comp1");
    b.bit(&format!("cat-object {head}"));
}

/// import lanes › importing the lane and checking out by bit switch; with a different local lane-name
#[test]
fn importing_lane_and_checking_out_by_switch_and_with_alias() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("lane create dev");
    h.bit("snap -m s1");
    h.bit("export");
    let lane_hash = h.json("lane show dev")["hash"].as_str().unwrap().to_string();
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("switch {R}/dev -x"));
    let bm = b.bitmap();
    assert_eq!(bm["_bit_lane"]["id"]["name"], "dev", "{bm}");
    assert_eq!(bm["_bit_lane"]["id"]["scope"], R, "{bm}");
    assert_eq!(bm["_bit_lane"]["exported"], true, "{bm}");
    assert_eq!(bm["comp1"]["onLanesOnly"], true, "{bm}");
    assert_eq!(bm["comp2"]["onLanesOnly"], true, "{bm}");
    assert_ne!(bm["comp1"]["isAvailableOnCurrentLane"], false, "{bm}");
    assert_eq!(len(&b.json("lane show dev")["components"]), 3);
    let s = b.status();
    assert_eq!(len(&s["stagedComponents"]), 0, "{s}");
    assert_eq!(len(&s["modifiedComponents"]), 0, "{s}");
    assert_eq!(b.json("lane show dev")["hash"], lane_hash.as_str());
    sw(&b, "switch main -x");
    let bm = b.bitmap();
    assert!(bm.get("_bit_lane").is_none(), "{bm}");
    assert_eq!(current_lane(&b)["name"], "main");
    assert_eq!(bm["comp1"]["isAvailableOnCurrentLane"], false, "{bm}");
    assert_eq!(bm["comp2"]["isAvailableOnCurrentLane"], false, "{bm}");

    let c = h.another_workspace("ws3", R);
    sw(&c, &format!("switch {R}/dev --alias my-new-lane -x"));
    assert_eq!(len(&c.json("lane show my-new-lane")["components"]), 3);
    let bm = c.bitmap();
    assert_eq!(bm["_bit_lane"]["id"]["name"], "dev", "{bm}");
    assert_eq!(bm["_bit_lane"]["exported"], true, "{bm}");
}

/// import lanes › importing the lane and checking out with a different local lane-name: the current lane is the alias
#[test]
fn current_lane_after_switch_with_alias() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create dev");
    h.bit("snap -m s1");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("switch {R}/dev --alias my-new-lane -x"));
    assert_eq!(b.json("lane list")["currentLane"], "my-new-lane");
}

/// bit lane import (the `lane import` command): imports and switches
#[test]
fn lane_import_switches_to_the_remote_lane() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("lane create dev");
    h.bit("snap -m s1");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("lane import {R}/dev -x"));
    assert_eq!(current_lane(&b)["name"], "dev");
    assert_eq!(bitmap_components(&b).len(), 2);
    assert_eq!(b.bitmap()["comp1"]["version"], head_of_lane(&h, "dev", "comp1").as_str());
    assert_clean(&b);
}

fn exported_dev_lane_with_3() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("lane create dev");
    h.bit("snap -m s1");
    h.bit("export");
    h
}

/// merge lanes - remote lane operations › merging remote lane into main (in a fresh workspace), then exporting
#[test]
fn merging_remote_lane_into_main_and_exporting() {
    let h = exported_dev_lane_with_3();
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("lane merge {R}/dev -x"));
    assert_eq!(bitmap_components(&b).len(), 3, "{}", b.bitmap());
    assert_eq!(status_len(&b, "stagedComponents"), 3);
    let lanes = b.json("lane list");
    let main = lanes["lanes"].as_array().unwrap().iter().find(|l| l["name"] == "main").cloned().unwrap();
    assert_eq!(len(&main["components"]), 3, "{lanes}");
    b.bit("export");
    assert_eq!(status_len(&b, "stagedComponents"), 0);
    // main on the remote now has comp1 at the merged head
    let head = b.listed(&format!("{R}/comp1"))["localVersion"].as_str().unwrap().to_string();
    let c = h.another_workspace("ws3", R);
    c.bit(&format!("import {R}/comp1 -x"));
    assert_eq!(c.listed(&format!("{R}/comp1"))["currentVersion"], head.as_str());
}

/// merge lanes - remote lane operations › merging remote lane into main when components are not in workspace using
/// --workspace flag
#[test]
fn merging_remote_lane_into_main_with_workspace_flag_skips_non_workspace_components() {
    let h = exported_dev_lane_with_3();
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("lane merge {R}/dev --workspace -x"));
    assert!(bitmap_components(&b).is_empty(), "{}", b.bitmap());
    assert_clean(&b);
    let lanes = b.json("lane list");
    let main = lanes["lanes"].as_array().unwrap().iter().find(|l| l["name"] == "main").cloned().unwrap();
    assert_eq!(len(&main["components"]), 0, "{lanes}");
}

/// merge lanes - remote lane operations › importing a remote lane which is ahead of the local lane; creating a lane
/// with the same name as an existing remote lane
#[test]
fn importing_remote_lane_ahead_of_local_lane_and_same_name_lane() {
    let h = exported_dev_lane_with_3();
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("switch {R}/dev -x"));
    modify_comps(&h, R, 3, " v2");
    h.bit("snap -m s2");
    h.bit("export");
    b.bit(&format!("lane fetch {R}/dev"));
    assert_eq!(status_len(&b, "outdatedComponents"), 3, "{}", b.status());
    b.bit("checkout head -x");
    let dir = root_dir(&b, "comp1");
    assert!(b.read(&format!("{dir}/index.js")).contains("comp1 v2"));
    assert_clean(&b);
    assert_eq!(len(&b.json("lane show dev")["components"]), 3);
    assert!(!lane_names(&b, "--merged").contains(&"dev".to_string()));
    assert!(lane_names(&b, "--not-merged").contains(&"dev".to_string()));
}

/// merge lanes - remote lane operations › creating a new lane with the same name as an existing remote lane: its
/// export is refused (legacy: "unable to merge"), the remote lane stays
#[test]
fn exporting_a_new_lane_named_like_a_remote_lane_is_refused() {
    let h = exported_dev_lane_with_3();
    let c = h.another_workspace("ws3", R);
    c.bit("lane create dev");
    c.bar_foo();
    c.bit("snap -m s1");
    let r = c.run("export");
    let idx = remote_index(&h, R);
    assert_eq!(len(&idx["lanes"]), 1, "one lane per id on the remote: {idx}");
    assert_eq!(idx["lanes"][0]["hash"], h.json("lane show dev")["hash"], "the remote lane is untouched: {idx}");
    assert!(!r.ok, "{}", r.out);
}

// ------------------------------------------------------------------------------------------------------------------
// lane-snapping.e2e.ts

/// bit lane snapping and tagging › snap on main then on a new lane; tag is blocked on a lane
#[test]
fn snap_on_main_then_on_new_lane_and_tag_blocked_on_lane() {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("snap -m s1");
    h.bit("export");
    let main_snap = h.listed(&format!("{R}/bar/foo"))["currentVersion"].as_str().unwrap().to_string();
    h.bit("lane create dev");
    h.write("bar/foo.js", FOO_V2);
    h.bit("snap -m s2");
    let s = h.status();
    assert_eq!(len(&s["stagedComponents"]), 1, "{s}");
    for key in ["importPendingComponents", "invalidComponents", "modifiedComponents", "newComponents", "outdatedComponents"] {
        assert_eq!(len(&s[key]), 0, "{key}: {s}");
    }
    let dev_snap = head_of_lane(&h, "dev", "bar/foo");
    let obj: Value = serde_json::from_str(&h.bit(&format!("cat-object {dev_snap}"))).unwrap();
    assert_eq!(obj["parents"][0], main_snap.as_str(), "{obj}");
    h.write("bar/foo.js", FOO_V3);
    h.fails("tag bar/foo");
    assert_eq!(head_of_lane(&h, "dev", "bar/foo"), dev_snap);
}

/// bit lane snapping and tagging › snap on main then on a new lane: `bit log` shows both snaps
#[test]
fn log_on_a_lane_shows_the_lane_snaps() {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("snap -m s1");
    h.bit("export");
    let main_snap = h.listed(&format!("{R}/bar/foo"))["currentVersion"].as_str().unwrap().to_string();
    h.bit("lane create dev");
    h.write("bar/foo.js", FOO_V2);
    h.bit("snap -m s2");
    let dev_snap = head_of_lane(&h, "dev", "bar/foo");
    let log = h.bit("log bar/foo");
    assert!(log.contains(&main_snap[..9]), "{log}");
    assert!(log.contains(&dev_snap[..9]), "{log}");
}

/// bit lane snapping and tagging › auto-snap when on a lane
#[test]
fn auto_snap_when_on_a_lane() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    h.populate_in(R, 3);
    h.bit("snap -m s1");
    h.write("comp3/index.js", "module.exports = () => 'comp3 v2';");
    assert_eq!(status_len(&h, "autoTagPendingComponents"), 2, "{}", h.status());
    h.bit("snap comp3 -m s2");
    let comp3 = head_of_lane(&h, "dev", "comp3");
    let comp2 = head_of_lane(&h, "dev", "comp2");
    let comp1 = head_of_lane(&h, "dev", "comp1");
    let v2: Value = serde_json::from_str(&h.bit(&format!("cat-object {comp2}"))).unwrap();
    assert_eq!(v2["dependencies"][0]["id"]["name"], "comp3", "{v2}");
    assert_eq!(v2["dependencies"][0]["id"]["version"], comp3.as_str(), "{v2}");
    let v1: Value = serde_json::from_str(&h.bit(&format!("cat-object {comp1}"))).unwrap();
    assert_eq!(v1["dependencies"][0]["id"]["version"], comp2.as_str(), "{v1}");
    let flat = v1["flattenedDependencies"].as_array().unwrap();
    assert!(flat.iter().any(|d| d["name"] == "comp3" && d["version"] == comp3.as_str()), "{v1}");
    let s = h.status();
    assert_eq!(len(&s["modifiedComponents"]), 0, "{s}");
    assert_eq!(len(&s["stagedComponents"]), 3, "{s}");
}

/// bit lane snapping and tagging › snapping and un-tagging (reset) on a lane
#[test]
fn reset_on_a_lane() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create dev");
    h.bit("snap -m s1");
    let after_first = snapshot(&h, "after-first");
    h.bit("reset --all");
    assert_eq!(status_len(&h, "newComponents"), 1, "{}", h.status());
    assert_eq!(len(&h.json("lane show dev")["components"]), 0);
    assert_eq!(h.listed(&format!("{R}/comp1"))["currentVersion"], "N/A");
    sw(&h, "switch main -x");
    assert_eq!(status_len(&h, "newComponents"), 1);

    restore(&h, &after_first);
    h.write("comp1/index.js", "module.exports = () => 's2';");
    h.bit("snap comp1 -m s2");
    h.bit("reset comp1 --head");
    let s = h.status();
    assert_eq!(len(&s["newComponents"]), 0, "{s}");
    assert_eq!(len(&s["stagedComponents"]), 1, "{s}");
}

/// bit lane snapping and tagging › bit checkout to a previous snap on a lane
#[test]
fn checkout_a_previous_snap_on_a_lane() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("lane create dev");
    h.bit("snap -m s1");
    let first = head_of_lane(&h, "dev", "comp1");
    h.write("comp1/index.js", "module.exports = () => 'comp1 v2';");
    h.bit("snap comp1 -m s2");
    let second = head_of_lane(&h, "dev", "comp1");
    h.bit(&format!("checkout {first} comp1 -x"));
    assert_eq!(status_len(&h, "modifiedComponents"), 0);
    assert!(!h.read("comp1/index.js").contains("v2"));
    assert_eq!(h.listed(&format!("{R}/comp1"))["currentVersion"], first.as_str());
    assert_eq!(h.bitmap()["comp1"]["version"], first.as_str());
    assert_eq!(head_of_lane(&h, "dev", "comp1"), second, "the lane head stays");
}

/// bit lane snapping and tagging › bit checkout to a previous snap: `list --json` localVersion on a lane is the lane's
/// head (here: the component is also on main; and after checking out an older snap)
#[test]
fn list_local_version_on_a_lane_is_the_lane_head() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("snap -m s1");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.js", "module.exports = () => 'comp1 v2';");
    h.bit("snap -m s2");
    let head = head_of_lane(&h, "dev", "comp1");
    let e = h.listed(&format!("{R}/comp1"));
    assert_eq!(e["currentVersion"], head.as_str(), "{e}");
    assert_eq!(e["localVersion"], head.as_str(), "{e}");
    let first = head;
    h.write("comp1/index.js", "module.exports = () => 'comp1 v3';");
    h.bit("snap -m s3");
    let second = head_of_lane(&h, "dev", "comp1");
    h.bit(&format!("checkout {first} comp1 -x"));
    let e = h.listed(&format!("{R}/comp1"));
    assert_eq!(e["currentVersion"], first.as_str(), "{e}");
    assert_eq!(e["localVersion"], second.as_str(), "{e}");
}

// ------------------------------------------------------------------------------------------------------------------
// lane-merge.e2e.ts

fn exported_lane_switched_to_main() -> Helper {
    let h = exported_main(2);
    h.bit("lane create dev");
    modify_comps(&h, R, 2, " v2");
    h.bit("snap -m s1");
    h.bit("export");
    sw(&h, "switch main -x");
    h
}

/// bit lane merge operations › export the lane, then switch back to main › switch to dev and back; merging the dev
/// lane when the lane is ahead (no diverge)
#[test]
fn switch_between_main_and_dev_and_merge_ahead_lane() {
    let h = exported_lane_switched_to_main();
    assert_clean(&h);
    let after_switching = snapshot(&h, "after-switching");
    sw(&h, "switch dev -x");
    let head = head_of_lane(&h, "dev", "comp1");
    assert_eq!(h.bitmap()["comp1"]["version"], head.as_str());
    assert!(h.read("comp1/index.js").contains("v2"));
    sw(&h, "switch main -x");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.1");
    assert!(!h.read("comp1/index.js").contains("v2"));
    assert_clean(&h);

    restore(&h, &after_switching);
    h.bit("lane merge dev -x");
    assert!(lane_names(&h, "--merged").contains(&"dev".to_string()), "{}", h.bit("lane list --merged"));
    assert_eq!(status_len(&h, "stagedComponents"), 2);
    assert!(h.read("comp1/index.js").contains("v2"));
    assert_eq!(status_len(&h, "outdatedComponents"), 0);
    h.write("comp1/index.js", &format!("{}\n// v3", h.read("comp1/index.js")));
    h.bit("tag");
    h.bit("export");
    assert_clean(&h);
}

/// bit lane merge operations › merging the dev lane when the lane has diverged from main
#[test]
fn merge_dev_lane_when_diverged_from_main() {
    let h = exported_lane_switched_to_main();
    modify_comps(&h, R, 2, " v3");
    h.bit("snap -m s2");
    h.bit("lane merge dev --auto-merge-resolve ours --no-squash -x");
    assert!(lane_names(&h, "--merged").contains(&"dev".to_string()));
    assert_eq!(status_len(&h, "stagedComponents"), 2);
    assert!(h.read("comp1/index.js").contains("v3"), "ours: {}", h.read("comp1/index.js"));
    // the merge snap has both heads as parents
    let head = h.listed(&format!("{R}/comp1"))["currentVersion"].as_str().unwrap().to_string();
    let obj: Value = serde_json::from_str(&h.bit(&format!("cat-object {head}"))).unwrap();
    assert_eq!(len(&obj["parents"]), 2, "{obj}");
    h.bit("export");
    assert_clean(&h);
}

/// bit lane merge operations › branching out when a component is checked out to an older version: switching back
/// to main takes main's head
#[test]
fn branching_out_from_an_older_version() {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag");
    h.write("bar/foo.js", FOO_V2);
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/bar/foo@0.0.1 -x"));
    b.bit("lane create dev");
    let key = bitmap_components(&b).pop().unwrap();
    let dir = root_dir(&b, &key);
    b.write(&format!("{dir}/foo.js"), FOO_V3);
    b.bit("snap -m s1");
    sw(&b, "switch main -x");
    assert_eq!(b.bitmap()[&key]["version"], "0.0.2", "{}", b.bitmap());
    assert_clean(&b);
}

/// bit lane merge operations › head on the lane is not in the filesystem (local scope deleted after export, then
/// status runs)
#[test]
fn status_after_deleting_the_scope_on_a_lane() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    h.populate_in(R, 1);
    h.bit("snap -m s1");
    h.bit("export");
    h.write("comp1/index.js", "module.exports = () => 's2';");
    h.bit("snap -m s2");
    recreate_local_scope(&h);
    h.bit("status");
}

// ------------------------------------------------------------------------------------------------------------------
// abort-merge-lane.e2e.ts

/// bit lane merge-abort command › when the lane was merged successfully without conflicts: .bitmap, lane and files
/// back to before the merge
#[test]
fn merge_abort_after_a_clean_merge() {
    let h = exported_main(2);
    h.bit("lane create dev");
    modify_comps(&h, R, 2, " v2");
    h.bit("snap -m s1");
    h.bit("export");
    sw(&h, "switch main -x");
    h.bit("lane create dev2");
    let bitmap_before = h.bitmap();
    let file_before = h.read("comp1/index.js");
    let lane_before = h.json("lane show dev2")["components"].clone();
    h.bit("lane merge dev -x");
    assert!(h.read("comp1/index.js").contains("v2"));
    h.bit("lane merge-abort");
    assert_eq!(h.bitmap(), bitmap_before);
    assert_eq!(h.read("comp1/index.js"), file_before);
    assert_eq!(h.json("lane show dev2")["components"], lane_before);
}

/// bit lane merge-abort command › when a lane was merged into main: main's head back, nothing staged
#[test]
fn merge_abort_after_merging_into_main() {
    let h = exported_lane_switched_to_main();
    h.bit("lane merge dev -x");
    assert_eq!(status_len(&h, "stagedComponents"), 2);
    h.bit("lane merge-abort");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.1");
    assert_eq!(h.listed(&format!("{R}/comp1"))["localVersion"], "0.0.1");
    assert_clean(&h);
}

/// merge-abort after a merge into main that squashed the lane's head: the head's Version is back as it was (no
/// `squashed`, its parents and `modified` log as before), so merging again squashes the lane's real history.
#[test]
fn merge_abort_puts_back_the_version_a_squash_rewrote() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const answer: number = 1;\n");
    h.bit("add comp1");
    h.bit("snap --skip-build -m first");
    h.bit("export");
    let main_head = h.bitmap()["comp1"]["version"].as_str().unwrap().to_string();
    h.bit("lane create dev");
    for i in 0..2 {
        h.write("comp1/index.ts", &format!("export const answer: number = {};\n", i + 2));
        h.bit(&format!("snap --skip-build -m lane-{i}"));
    }
    h.bit("export");
    let lane_head = h.bitmap()["comp1"]["version"].as_str().unwrap().to_string();
    let id = format!("{R}/comp1@{lane_head}");
    let before = h.json(&format!("cat-component {id}"));
    let lane_parent = before["parents"].clone();
    assert!(before["squashed"].is_null(), "{before}");
    sw(&h, "switch main -x");
    h.bit(&format!("lane merge {R}/dev -x"));
    let squashed = h.json(&format!("cat-component {id}"));
    assert_eq!(squashed["parents"], json!([main_head]), "the merge didn't squash: {squashed}");
    assert!(squashed["squashed"].is_object(), "{squashed}");
    h.bit("lane merge-abort --silent");
    assert_eq!(h.json(&format!("cat-component {id}")), before, "merge-abort left the squash in the Version");
    assert_eq!(h.bitmap()["comp1"]["version"], main_head.as_str());
    // merged again: the squash records the lane's own parent, not the first squash's
    h.bit(&format!("lane merge {R}/dev -x"));
    let again = h.json(&format!("cat-component {id}"));
    assert_eq!(again["squashed"]["previousParents"], lane_parent, "{again}");
    assert_eq!(again["modified"].as_array().map(|m| m.len()), Some(1), "{again}");
}

/// A local scope object's file (`.bit/objects/<2>/<38>`).
fn object_file(h: &Helper, hash: &str) -> PathBuf {
    h.ws.join(".bit").join("objects").join(&hash[..2]).join(&hash[2..])
}

/// merge-abort when the component's VersionHistory wasn't in the local scope before the merge (the squash creates
/// it, with the squashed parents): the abort deletes it again, rather than leaving the squash recorded there.
#[test]
fn merge_abort_deletes_a_version_history_the_merge_created() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const answer: number = 1;\n");
    h.bit("add comp1");
    h.bit("snap --skip-build -m first");
    h.bit("export");
    h.bit("lane create dev");
    for i in 0..2 {
        h.write("comp1/index.ts", &format!("export const answer: number = {};\n", i + 2));
        h.bit(&format!("snap --skip-build -m lane-{i}"));
    }
    h.bit("export");
    let lane_head = h.bitmap()["comp1"]["version"].as_str().unwrap().to_string();
    sw(&h, "switch main -x");
    let vh = sha1_smol::Sha1::from(format!("{R}/comp1:VersionHistory")).digest().to_string();
    let file = object_file(&h, &vh);
    if file.exists() {
        fs::remove_file(&file).unwrap();
    }
    h.bit(&format!("lane merge {R}/dev -x --skip-fetch"));
    let squashed = h.json(&format!("cat-component {R}/comp1@{lane_head}"));
    assert!(squashed["squashed"].is_object(), "{squashed}");
    assert!(file.exists(), "the merge didn't create the VersionHistory");
    h.bit("lane merge-abort --silent");
    assert!(!file.exists(), "merge-abort left the VersionHistory the merge created");
    assert!(h.json(&format!("cat-component {R}/comp1@{lane_head}"))["squashed"].is_null());
}

/// merge-abort after a lane merged into another lane: the lane's LaneHistory loses the merge's "merge from" entry
/// (legacy leaves it).
#[test]
fn merge_abort_puts_back_the_lane_history() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const answer: number = 1;\n");
    h.bit("add comp1");
    h.bit("snap --skip-build -m first");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.ts", "export const answer: number = 2;\n");
    h.bit("snap --skip-build -m lane");
    h.bit("export");
    sw(&h, "switch main -x");
    h.bit("lane create dev2");
    let before = h.json("lane history");
    h.bit(&format!("lane merge {R}/dev -x"));
    let merged = h.json("lane history");
    assert_ne!(merged, before, "the merge recorded no history entry: {merged}");
    h.bit("lane merge-abort --silent");
    assert_eq!(h.json("lane history"), before, "merge-abort left the merge's LaneHistory entry");
}

// ------------------------------------------------------------------------------------------------------------------
// remove-lanes.e2e.ts, rename-lane.e2e.ts, lane-management.e2e.ts

/// remove lanes › removing local lanes: the current lane, main, an unmerged lane (without --force) are refused
#[test]
fn remove_local_lanes() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("snap -m s1");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.js", "module.exports = () => 'comp1 v2';");
    h.bit("snap comp1 -m s2");
    assert_eq!(len(&h.json("lane show dev")["components"]), 1);
    h.fails("lane remove dev -s");
    h.fails("lane remove main -s");
    sw(&h, "switch main -x");
    let before = snapshot(&h, "before-remove");
    h.fails("lane remove dev -s");
    assert!(lane_names(&h, "").contains(&"dev".to_string()));
    h.bit("lane remove dev --force --silent");
    assert!(!lane_names(&h, "").contains(&"dev".to_string()));
    restore(&h, &before);
    h.bit(&format!("lane remove {R}/dev --force --silent"));
    assert!(!lane_names(&h, "").contains(&"dev".to_string()));
    restore(&h, &before);
    h.bit("lane merge dev -m merged -x");
    h.bit("lane remove dev --silent");
    assert!(!lane_names(&h, "").contains(&"dev".to_string()));
    assert!(remote_lane_names(&h, R).is_empty(), "the lane was never exported");
}

/// remove lanes › removing an exported lane locally keeps it on the remote; it can be switched to again
#[test]
fn remove_an_exported_lane_locally() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    h.populate_in(R, 1);
    h.bit("snap -m s1");
    h.bit("export");
    sw(&h, "switch main -x");
    h.bit("lane remove dev --force --silent");
    assert!(!lane_names(&h, "").contains(&"dev".to_string()));
    assert_eq!(remote_lane_names(&h, R), vec!["dev"]);
    sw(&h, &format!("switch {R}/dev -x"));
    assert_eq!(current_lane(&h)["name"], "dev");
}

/// rename lane › renaming a local lane, switching to main and back: it stays not-exported
#[test]
fn rename_local_lane_switch_to_main_and_back() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    h.bit("lane rename new-dev");
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
    h.bit("snap -m s1");
    sw(&h, "switch main -x");
    sw(&h, "switch new-dev -x");
    assert_eq!(current_lane(&h)["name"], "new-dev");
    let bm = h.bitmap();
    assert_eq!(bm["_bit_lane"]["exported"], false, "{bm}");
    assert_eq!(bm["_bit_lane"]["id"]["name"], "new-dev", "{bm}");
    assert!(h.path("comp1/index.js").is_file());
}

/// bit lane management › rename an exported lane: renamed locally, on the remote by the next export
#[test]
fn rename_exported_lane() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    h.populate_in(R, 1);
    h.bit("snap -m s1");
    h.bit("export");
    h.bit("lane rename new-lane");
    let names = lane_names(&h, "");
    assert!(names.contains(&"new-lane".to_string()) && !names.contains(&"dev".to_string()), "{names:?}");
    assert_eq!(h.json("lane list")["currentLane"], "new-lane");
    h.bit("status");
    assert_eq!(h.bitmap()["_bit_lane"]["id"]["name"], "new-lane");
    assert_eq!(remote_lane_names(&h, R), vec!["dev"]);
    h.bit("export");
    assert_eq!(remote_lane_names(&h, R), vec!["new-lane"], "{}", remote_index(&h, R));
}

/// bit lane management › a new lane with a snapped component: change-scope validates the name; refused once exported
#[test]
fn change_scope_on_new_and_exported_lanes() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
    h.bit("snap -m s1");
    let details = h.bit("lane list --details");
    assert!(details.contains("comp1"), "{details}");
    h.fails("lane change-scope invalid.scope.name");
    assert_eq!(current_lane(&h)["scope"], R);
    h.bit("export");
    h.fails("lane change-scope new-scope");
    assert_eq!(current_lane(&h)["scope"], R);
}

// ------------------------------------------------------------------------------------------------------------------
// lane-from-lane.e2e.ts

/// bit lane command › main => lane-a => lane-b: branching and switching between them
#[test]
fn main_to_lane_a_to_lane_b_branching_and_switching() {
    let h = exported_main(1);
    h.bit("lane create lane-a");
    h.write("comp1/index.js", "module.exports = () => 'lane-a';");
    h.bit("snap -m a");
    let a_head = head_of_lane(&h, "lane-a", "comp1");
    h.bit("lane create lane-b");
    assert_eq!(head_of_lane(&h, "lane-b", "comp1"), a_head);
    h.write("comp1/index.js", "module.exports = () => 'lane-b';");
    h.bit("snap -m b");
    let b_head = head_of_lane(&h, "lane-b", "comp1");
    sw(&h, "switch lane-a -x");
    assert_eq!(h.bitmap()["comp1"]["version"], a_head.as_str());
    assert!(h.read("comp1/index.js").contains("lane-a"));
    sw(&h, "switch main -x");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.1");
    sw(&h, "switch lane-b -x");
    assert_eq!(h.bitmap()["comp1"]["version"], b_head.as_str());
    assert!(h.read("comp1/index.js").contains("lane-b"));
    assert_eq!(status_len(&h, "modifiedComponents"), 0);
    let obj: Value = serde_json::from_str(&h.bit(&format!("cat-object {b_head}"))).unwrap();
    assert_eq!(obj["parents"][0], a_head.as_str(), "{obj}");
}

// ------------------------------------------------------------------------------------------------------------------
// diverged-from-remote-lane.e2e.ts

/// diverged from remote lane › snap first then fetch: merge-pending; reset works
#[test]
fn local_lane_diverged_from_the_remote_snap_then_fetch() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
    h.bit("snap -m s1");
    h.bit("export");
    let before = snapshot(&h, "before-diverge");
    h.write("comp1/index.js", "module.exports = () => 'remote';");
    h.bit("snap -m remote");
    h.bit("export");
    restore(&h, &before);
    h.write("comp1/index.js", "module.exports = () => 'local';");
    h.bit("snap -m local");
    h.bit("lane fetch");
    assert_eq!(status_len(&h, "mergePendingComponents"), 1, "{}", h.status());
    h.bit("reset comp1");
}

/// diverged from remote lane › fetch first then snap: the snap's parent is the local snap; merge-pending
#[test]
fn local_lane_diverged_from_the_remote_fetch_then_snap() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
    h.bit("snap -m s1");
    h.bit("export");
    let before = snapshot(&h, "before-diverge");
    h.write("comp1/index.js", "module.exports = () => 'remote';");
    h.bit("snap -m remote");
    h.bit("export");
    restore(&h, &before);
    let local_snap = head_of_lane(&h, "dev", "comp1");
    h.bit("lane fetch");
    h.write("comp1/index.js", "module.exports = () => 'local';");
    h.bit("snap -m local");
    let head = head_of_lane(&h, "dev", "comp1");
    let obj: Value = serde_json::from_str(&h.bit(&format!("cat-object {head}"))).unwrap();
    assert_eq!(obj["parents"][0], local_snap.as_str(), "{obj}");
    assert_eq!(status_len(&h, "mergePendingComponents"), 1, "{}", h.status());
}

/// bit merge on a lane diverged from its remote: the merge snap resolves it and exports
#[test]
fn merge_a_lane_diverged_from_its_remote() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    h.write("comp1/index.js", "module.exports = () => 'comp1';\n");
    h.bit("add comp1");
    h.bit("snap -m s1");
    h.bit("export");
    let before = snapshot(&h, "before-diverge");
    h.write("comp1/other.js", "module.exports = 'remote';\n");
    h.bit("snap -m remote");
    h.bit("export");
    restore(&h, &before);
    h.write("comp1/local.js", "module.exports = 'local';\n");
    h.bit("snap -m local");
    h.bit("lane fetch");
    assert_eq!(status_len(&h, "mergePendingComponents"), 1);
    h.bit("merge comp1");
    assert!(h.path("comp1/other.js").is_file() && h.path("comp1/local.js").is_file());
    assert_eq!(status_len(&h, "mergePendingComponents"), 0, "{}", h.status());
    h.bit("export");
    assert_clean(&h);
}

// ------------------------------------------------------------------------------------------------------------------
// bit-checkout-on-lanes.e2e.ts, bit-import-on-lanes.e2e.ts

/// bit checkout command when on a lane › checkout head on main when some components are not available on main:
/// they become available without an import first
#[test]
fn checkout_head_on_main_makes_merged_lane_components_available() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.bar_foo();
    h.bit("snap -m s1");
    h.bit("export");
    sw(&h, "switch main -x");
    assert_eq!(h.bitmap()["bar/foo"]["isAvailableOnCurrentLane"], false, "{}", h.bitmap());
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("lane merge {R}/dev -x"));
    b.bit("export");
    h.bit("checkout head -x");
    assert_ne!(h.bitmap()["bar/foo"]["isAvailableOnCurrentLane"], false, "{}", h.bitmap());
    assert_eq!(len(&h.json("list")), 2, "{}", h.json("list"));
}

/// bit checkout command when on a lane › list on main: a lane-only component (unavailable on main) isn't listed
#[test]
fn list_on_main_excludes_lane_only_components() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.bar_foo();
    h.bit("snap -m s1");
    h.bit("export");
    sw(&h, "switch main -x");
    let list = h.json("list");
    assert_eq!(len(&list), 1, "{list}");
}

/// bit lane command › importing a component when checked out to a lane: it joins the lane on the next snap
#[test]
fn importing_a_main_component_when_checked_out_to_a_lane() {
    let h = exported_main(1);
    let b = h.another_workspace("ws2", R);
    b.bit("lane create dev");
    b.bit(&format!("import {R}/comp1 -x"));
    let key = bitmap_components(&b).pop().unwrap();
    assert_eq!(b.bitmap()[&key]["version"], "0.0.1");
    assert_eq!(len(&b.json("lane show dev")["components"]), 0, "not on the lane until snapped");
    let dir = root_dir(&b, &key);
    b.write(&format!("{dir}/index.js"), "module.exports = () => 'on dev';");
    b.bit("snap -m s1");
    assert_eq!(len(&b.json("lane show dev")["components"]), 1);
    b.bit("export");
    assert_eq!(remote_lane_names(&h, R), vec!["dev"]);
}

// ------------------------------------------------------------------------------------------------------------------
// stash.e2e.ts

fn stash_workspace() -> Helper {
    let h = Helper::new();
    h.write("comp1/index.js", "console.log('base');\n\n");
    h.bit("add comp1");
    h.bit("tag");
    h
}

/// bit stash › save and load restore sources without advancing heads
#[test]
fn stash_save_and_load() {
    let h = stash_workspace();
    h.write("comp1/index.js", "console.log('stashed');\n");
    assert_eq!(status_len(&h, "modifiedComponents"), 1);
    h.bit("stash save");
    assert_eq!(h.read("comp1/index.js"), "console.log('base');\n\n");
    assert_eq!(status_len(&h, "modifiedComponents"), 0);
    assert_eq!(h.listed("my-scope/comp1")["localVersion"], "0.0.1");
    assert!(h.bit("stash list").to_lowercase().contains("stash"));
    h.bit("stash load");
    assert_eq!(h.read("comp1/index.js"), "console.log('stashed');\n");
    assert_eq!(status_len(&h, "modifiedComponents"), 1);
    h.fails("stash load");
}

/// bit stash › load --auto-merge-resolve manual writes conflict markers when the file changed since
#[test]
fn stash_load_manual_conflict() {
    let h = stash_workspace();
    h.write("comp1/index.js", "console.log('from-stash');\n");
    h.bit("stash save");
    h.write("comp1/index.js", "console.log('local');\n");
    h.bit("stash load --auto-merge-resolve manual");
    let s = h.read("comp1/index.js");
    assert!(s.contains("<<<<<<<") && s.contains(">>>>>>>"), "{s}");
    assert!(s.contains("from-stash") && s.contains("local"), "{s}");
}

/// bit stash › independent local edits merge using the saved parent; also after a new tag
#[test]
fn stash_load_merges_with_local_edits() {
    for tag in [false, true] {
        let h = stash_workspace();
        h.write("comp1/index.js", "console.log('base');\n\n\nconsole.log('from-stash');\n\n");
        h.bit("stash save");
        h.write("comp1/index.js", "console.log('local');\n\n");
        if tag {
            h.bit("tag comp1");
        }
        h.bit("stash load");
        let s = h.read("comp1/index.js");
        assert!(s.contains("from-stash") && s.contains("local") && !s.contains("base"), "tag={tag}: {s}");
    }
}

/// bit stash on a lane: save resets to the lane's head; load brings the change back on the lane
#[test]
fn stash_on_a_lane() {
    let h = exported_main(1);
    h.bit("lane create dev");
    h.write("comp1/index.js", "module.exports = () => 'dev';");
    h.bit("snap -m s1");
    h.write("comp1/index.js", "module.exports = () => 'dev wip';");
    h.bit("stash save -m wip");
    assert_eq!(h.read("comp1/index.js"), "module.exports = () => 'dev';");
    assert_eq!(status_len(&h, "modifiedComponents"), 0);
    h.bit("stash load");
    assert_eq!(h.read("comp1/index.js"), "module.exports = () => 'dev wip';");
    assert_eq!(current_lane(&h)["name"], "dev");
}

/// bit stash save -p: only the matching components
#[test]
fn stash_save_with_a_pattern() {
    let h = Helper::new();
    h.write("comp1/index.js", "module.exports = 1;");
    h.write("comp2/index.js", "module.exports = 2;");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("tag");
    h.write("comp1/index.js", "module.exports = 11;");
    h.write("comp2/index.js", "module.exports = 22;");
    h.bit("stash save -p comp1");
    assert_eq!(h.read("comp1/index.js"), "module.exports = 1;");
    assert_eq!(h.read("comp2/index.js"), "module.exports = 22;");
    h.bit("stash load");
    assert_eq!(h.read("comp1/index.js"), "module.exports = 11;");
}

// ------------------------------------------------------------------------------------------------------------------
// checkout (e2e/commands/checkout.e2e.ts, harmony/checkout-harmony.e2e.ts)

/// checkout reset drops local changes; checkout to an older version and back to head; latest
#[test]
fn checkout_versions_and_reset() {
    let h = Helper::new();
    h.bar_foo();
    h.bit("tag");
    h.write("bar/foo.js", FOO_V2);
    h.bit("tag");
    h.write("bar/foo.js", FOO_V3);
    h.bit("checkout reset bar/foo");
    assert_eq!(h.read("bar/foo.js"), FOO_V2);
    h.bit("checkout 0.0.1 bar/foo -x");
    assert_eq!(h.read("bar/foo.js"), FOO_FIXTURE);
    assert_eq!(h.bitmap()["bar/foo"]["version"], "0.0.1");
    assert_eq!(status_len(&h, "modifiedComponents"), 0);
    h.bit("checkout latest -x");
    assert_eq!(h.bitmap()["bar/foo"]["version"], "0.0.2");
    assert_eq!(h.read("bar/foo.js"), FOO_V2);
    h.bit("checkout head~1 bar/foo -x");
    assert_eq!(h.bitmap()["bar/foo"]["version"], "0.0.1");
}

/// checkout to an older version with local changes merges them (no conflict on separate lines)
#[test]
fn checkout_merges_local_changes() {
    let h = Helper::new();
    h.write("comp1/index.js", "a\nb\nc\n");
    h.bit("add comp1");
    h.bit("tag");
    h.write("comp1/index.js", "a\nb2\nc\n");
    h.bit("tag");
    h.write("comp1/index.js", "a\nb2\nc\nd\n");
    h.bit("checkout 0.0.1 comp1 -x");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.1");
    let s = h.read("comp1/index.js");
    assert!(s.contains('d') || s.contains("<<<<<<<"), "{s}");
}

// ------------------------------------------------------------------------------------------------------------------
// bitx-only: the background `refresh-heads` an offline-first switch starts

/// A switch (without --fetch/--skip-fetch) starts `bitx refresh-heads` detached; it reads and rewrites the local
/// scope's index.json (read-modify-write, not atomic, no lock). A snap right after the switch can lose its update
/// (the component shows modified again, or "missing from the local scope"). Legacy has no background work.
#[test]
fn background_refresh_after_switch_does_not_lose_a_snap() {
    let h = exported_main(2);
    h.bit("lane create dev");
    modify_comps(&h, R, 2, " dev");
    h.bit("snap -m s1");
    h.bit("export");
    for n in 0..15 {
        h.bit("switch main -x"); // no settle: the next snap runs while refresh-heads may still be writing
        modify_comps(&h, R, 2, &format!(" main{n}"));
        let snapped = h.run("snap -m s");
        settle();
        let s = h.status();
        assert!(snapped.ok && len(&s["stagedComponents"]) == 2 && len(&s["modifiedComponents"]) == 0, "round {n}: {}\n{s}", snapped.out);
        h.bit("reset --all");
        h.bit("checkout reset");
        sw(&h, "switch dev -x --skip-fetch");
    }
}

// ------------------------------------------------------------------------------------------------------------------
// merge-lanes-main.e2e.ts, merge-lanes.e2e.ts (lane to lane), lane-history.e2e.ts

/// merge lanes › merging main into a lane when main has advanced: the lane gets main's changes as merge snaps
#[test]
fn merging_main_into_a_lane() {
    let h = exported_main(1);
    h.bit("lane create dev");
    h.write("comp1/dev.js", "module.exports = 'dev';\n");
    h.bit("snap -m dev");
    h.bit("export");
    sw(&h, "switch main -x");
    h.write("comp1/main.js", "module.exports = 'main';\n");
    h.bit("tag");
    h.bit("export");
    sw(&h, "switch dev -x");
    assert!(!h.path("comp1/main.js").exists());
    h.bit("lane merge main -x");
    assert!(h.path("comp1/main.js").is_file() && h.path("comp1/dev.js").is_file());
    assert_eq!(current_lane(&h)["name"], "dev");
    assert_eq!(status_len(&h, "stagedComponents"), 1);
    let head = head_of_lane(&h, "dev", "comp1");
    let obj: Value = serde_json::from_str(&h.bit(&format!("cat-object {head}"))).unwrap();
    assert_eq!(len(&obj["parents"]), 2, "a merge snap: {obj}");
    h.bit("export");
    assert_clean(&h);
}

/// merge lanes › merging a lane into another lane (both exported): the target lane gets the other's snaps
#[test]
fn merging_a_lane_into_another_lane() {
    let h = exported_main(2);
    h.bit("lane create lane-a");
    h.write("comp1/a.js", "module.exports = 'a';\n");
    h.bit("snap -m a");
    h.bit("export");
    let a_head = head_of_lane(&h, "lane-a", "comp1");
    sw(&h, "switch main -x");
    h.bit("lane create lane-b");
    h.bar_foo();
    h.bit("snap -m b");
    h.bit("export");
    h.bit("lane merge lane-a -x");
    assert!(h.path("comp1/a.js").is_file() && h.path("bar/foo.js").is_file());
    let lane = h.json("lane show lane-b");
    assert_eq!(len(&lane["components"]), 2, "{lane}");
    assert_eq!(head_of_lane(&h, "lane-b", "comp1"), a_head, "lane-a's comp1 snap, fast-forwarded (no squash between lanes)");
    h.bit("export");
    assert_clean(&h);
    // another workspace sees lane-b with both
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("switch {R}/lane-b -x"));
    let d1 = root_dir(&b, "comp1");
    let d2 = root_dir(&b, "bar/foo");
    assert!(b.path(&format!("{d1}/a.js")).is_file() && b.path(&format!("{d2}/foo.js")).is_file(), "{}", b.bitmap());
}

/// lane history › every snap records a history entry; lane checkout <entry> moves the versions back
#[test]
fn lane_history_and_checkout_to_an_entry() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    h.populate_in(R, 1);
    h.bit("snap -m s1");
    let first = head_of_lane(&h, "dev", "comp1");
    h.write("comp1/index.js", "module.exports = () => 's2';");
    h.bit("snap -m s2");
    let history = h.json("lane history");
    let entries = history.as_array().unwrap();
    assert!(entries.len() >= 2, "{history}");
    let entry = entries.iter().find(|e| e["components"].as_array().into_iter().flatten().any(|c| c.as_str().is_some_and(|c| c.ends_with(&first)))).unwrap_or_else(|| panic!("{history}"));
    h.bit(&format!("lane checkout {} -x", entry["id"].as_str().unwrap()));
    assert_eq!(h.bitmap()["comp1"]["version"], first.as_str(), "{}", h.bitmap());
    assert!(!h.read("comp1/index.js").contains("s2"));
}

/// lane history › lane revert <entry>: the files go back to the entry's, the versions stay
#[test]
fn lane_revert_to_a_history_entry() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    h.populate_in(R, 1);
    h.bit("snap -m s1");
    h.bit("export");
    let first = head_of_lane(&h, "dev", "comp1");
    h.write("comp1/index.js", "module.exports = () => 's2';");
    h.bit("snap -m s2");
    let second = head_of_lane(&h, "dev", "comp1");
    let history = h.json("lane history");
    let entry = history.as_array().unwrap().iter().find(|e| e["components"].as_array().into_iter().flatten().any(|c| c.as_str().is_some_and(|c| c.ends_with(&first)))).cloned().unwrap_or_else(|| panic!("{history}"));
    h.bit(&format!("lane revert {}", entry["id"].as_str().unwrap()));
    assert!(!h.read("comp1/index.js").contains("s2"), "{}", h.read("comp1/index.js"));
    assert_eq!(h.bitmap()["comp1"]["version"], second.as_str());
    assert_eq!(status_len(&h, "modifiedComponents"), 1);
}

/// lane diff › the lane's changes against main, per component
#[test]
fn lane_diff_against_main() {
    let h = exported_main(2);
    h.bit("lane create dev");
    h.write("comp1/index.js", "module.exports = () => 'changed on dev';");
    h.bit("snap -m s1");
    let diff = h.bit("lane diff");
    assert!(diff.contains("comp1"), "{diff}");
    assert!(!diff.lines().any(|l| l.trim_start().starts_with("remote-scope/comp2")), "comp2 is unchanged: {diff}");
}

/// A component a cold scope only fetched with a lane (`checkout head` on a lane `.bitmap` from git): once git brings
/// main's `.bitmap` back, its main tag is the remote's, not staged
#[test]
fn lane_only_fetch_does_not_read_main_tags_as_staged() {
    let h = exported_main(1);
    let main_bitmap = h.bitmap();
    let main_source = h.read("comp1/index.js");
    h.bit("lane create dev");
    h.write("comp1/index.js", "module.exports = () => 'on dev';");
    h.bit("snap -m s1");
    h.bit("export");
    let other = h.another_workspace("fresh", R);
    std::fs::copy(h.ws.join(".bitmap"), other.ws.join(".bitmap")).unwrap();
    other.write("comp1/index.js", "module.exports = () => 'on dev';");
    other.bit("checkout head -x");
    std::fs::write(other.ws.join(".bitmap"), serde_json::to_string_pretty(&main_bitmap).unwrap()).unwrap();
    other.write("comp1/index.js", &main_source);
    assert_eq!(status_len(&other, "stagedComponents"), 0, "{}", other.bit("status"));
}

/// `lane import` of a lane the scope already has, run from main: the local lane keeps a snap made on it that wasn't
/// exported (legacy mergeLane on import: the local Lane's heads stay, the remote's go to refs/remotes) - the
/// remote's Lane object doesn't replace it.
#[test]
fn lane_import_of_a_local_lane_keeps_its_unexported_snaps() {
    let h = exported_main(1);
    sw(&h, "lane create dev");
    modify_comps(&h, R, 1, "v2");
    h.bit("snap -m exported");
    h.bit("export");
    modify_comps(&h, R, 1, "v3");
    h.bit("snap -m local");
    let local_head = head_of_lane(&h, "dev", "comp1");
    sw(&h, "switch main -x");
    sw(&h, &format!("lane import {R}/dev -x"));
    assert_eq!(head_of_lane(&h, "dev", "comp1"), local_head, "the unexported snap is still the lane's head");
}

/// `lane import` of the current lane keeps a snap made on it that wasn't exported (the lane is synced with the
/// remote, its components checked out at the heads).
#[test]
fn lane_import_of_the_current_lane_keeps_its_unexported_snaps() {
    let h = exported_main(1);
    sw(&h, "lane create dev");
    modify_comps(&h, R, 1, "v2");
    h.bit("snap -m exported");
    h.bit("export");
    modify_comps(&h, R, 1, "v3");
    h.bit("snap -m local");
    let local_head = head_of_lane(&h, "dev", "comp1");
    sw(&h, &format!("lane import {R}/dev -x"));
    assert_eq!(head_of_lane(&h, "dev", "comp1"), local_head, "the unexported snap is still the lane's head");
}
