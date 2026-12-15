//! Exporting lanes (e2e/harmony/lanes/lane-export.e2e.ts): the exported lane's components reach the remote; a main
//! component imported while on the lane isn't marked lanes-only; a re-cloned project snaps and exports again; staged
//! versions on a lane are exactly the lane's snaps; a re-created local scope on a lane isn't import-pending after
//! `bit import`; export copes with versions whose dependencies were deleted, with a one-object cache, and with an
//! interrupted export followed by reset/snap/import (merge-pending, refused, then fixed); re-exporting specific lane
//! components with `--all-versions` (ids on a lane: refused without it, must be lane components, staged snaps of
//! other lane components refuse it).
//! Assertions are on state: the remote scope's index, `.bitmap`, `status --json`, `cat-lane`, exit codes.
//! Cases whose scenario hits a bitx bug are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Already covered in lanes.rs: exporting the lane › bit status should show a clean state; should change .bitmap to
//! have the remote lane (`exporting_the_lane_and_importing_component`); bit lane --remote should show the exported lane
//! (`lane_list_remote_on_a_scope_directory_remote`); exporting a lane to a different scope than the component scope ›
//! bit import in a new workspace should not throw an error (`export_lane_to_a_different_scope`); export multiple snaps
//! on lane when the remote has it already › bit export should not throw ParentNotFound (`export_multiple_snaps_on_a_lane`).
//! lanes.rs's `deleting_the_local_scope_after_exporting_a_lane` and `export_interrupted_reset_snap_then_import` run
//! `import <id> --objects` / `lane fetch` where legacy runs `bit import`; this file ports them as legacy runs them.
//!
//! Translation notes: `listRemoteScopeParsed()` (`bit list <remote>`) is the remote scope directory's index.json
//! components; `status('--verbose')` showing "versions: <hash>" is `status --json`'s `stagedComponents[].versions`;
//! `status()` not mentioning "import-pending" is `status --json`'s `importPendingComponents` being empty;
//! `snapAllComponents()` (with `--build`) is `snap` (bitx builds on Ripple after export, not on snap);
//! `mimicGitCloneLocalProjectHarmony()` removes `.bit` and every node_modules, then `bit init` + reconnecting the
//! remote recreate the scope (legacy recreates it implicitly); `scopeJson.write` after `init` puts the saved
//! scope.json back; `removeComponentFromRemote(id, '--force')` is `delete <id> --silent --hard --force`;
//! `removeComponent(id, '--force')` is `remove <id> --silent --force`; `resetAll()` is `reset --all`.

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

fn remote_index(h: &Helper) -> Value {
    serde_json::from_str(&fs::read_to_string(h.root.join(R).join("index.json")).unwrap()).unwrap()
}

/// `.bit` removed, `bit init`, the remote reconnected.
fn recreate_local_scope(h: &Helper) {
    h.remove(".bit");
    h.bit("init");
    h.connect(R, &h.root.join(R));
}

/// `catObject(hash, false, remotePath)` doesn't throw: the object is in the remote scope directory.
fn remote_has_object(h: &Helper, hash: &str) -> bool {
    h.run(&format!(
        "cat-object {hash} --scope {}",
        h.root.join(R).display()
    ))
    .ok
}

/// re-exporting specific lane components with --all-versions: lane dev with comp1 and comp2 (independent of each
/// other) snapped and exported, then both heads' Version objects deleted from the remote (lost there).
fn lane_versions_lost_on_the_remote() -> (Helper, String, String) {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    for i in 1..=2 {
        h.write(
            &format!("comp{i}/index.js"),
            &format!("module.exports = () => 'comp{i}';"),
        );
        h.bit(&format!("add comp{i}"));
    }
    h.bit("snap");
    sw(&h, "export");
    let comp1_head = head_of_lane(&h, "dev", "comp1");
    let comp2_head = head_of_lane(&h, "dev", "comp2");
    for hash in [&comp1_head, &comp2_head] {
        assert!(remote_has_object(&h, hash), "{hash} reached the remote");
        fs::remove_file(
            h.root
                .join(R)
                .join("objects")
                .join(&hash[..2])
                .join(&hash[2..]),
        )
        .unwrap();
    }
    (h, comp1_head, comp2_head)
}

/// bit lane export operations › re-exporting specific lane components with --all-versions › should throw when ids
/// are used without --all or --all-versions (legacy: "please omit the ids"; bitx: "run bitx export without component
/// names")
#[test]
fn lane_export_ids_without_all_versions_errors() {
    let (h, _, _) = lane_versions_lost_on_the_remote();
    let out = h.fails("export comp1");
    assert!(
        out.contains("please omit the ids") || out.contains("without component names"),
        "{out}"
    );
}

/// … › should throw when the id is not part of the lane
#[test]
fn lane_export_all_versions_id_not_on_the_lane_errors() {
    let (h, _, _) = lane_versions_lost_on_the_remote();
    let out = h.fails(&format!("export {R}/non-exist --all-versions"));
    assert!(out.contains("is not part of the current lane"), "{out}");
}

/// … › should throw when a pattern matches no lane component
#[test]
fn lane_export_all_versions_pattern_matching_nothing_errors() {
    let (h, _, _) = lane_versions_lost_on_the_remote();
    let out = h.fails("export \"**/non-exist*\" --all-versions");
    assert!(
        out.contains("does not match any component of the current lane"),
        "{out}"
    );
}

/// … › exporting one component with --all-versions › should re-send the Version object of the given component only
#[test]
fn lane_export_all_versions_of_one_component_resends_it_only() {
    let (h, comp1_head, comp2_head) = lane_versions_lost_on_the_remote();
    sw(&h, "export comp1 --all-versions");
    assert!(remote_has_object(&h, &comp1_head), "comp1's head re-sent");
    assert!(
        !remote_has_object(&h, &comp2_head),
        "comp2's head not re-sent"
    );
}

/// … › exporting one component with --all-versions › should throw when another lane component has a staged snap
#[test]
fn lane_export_all_versions_of_one_component_with_another_staged_errors() {
    let (h, _, _) = lane_versions_lost_on_the_remote();
    sw(&h, "export comp1 --all-versions");
    h.bit("snap comp2 --unmodified");
    let out = h.fails("export comp1 --all-versions");
    assert!(out.contains("have staged snaps"), "{out}");
}

/// exporting the lane: bar/foo snapped and exported on main; lane dev snaps foo v2 and is exported.
fn exported_lane() -> Helper {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("snap");
    h.bit("export");
    h.bit("lane create dev");
    h.write("bar/foo.js", FOO_V2);
    h.bit("snap");
    let out = h.bit("export");
    assert!(!out.contains("nothing to export"), "{out}");
    h
}

/// bit lane export operations › exporting the lane › should export components on that lane
#[test]
fn exporting_the_lane_exports_its_components() {
    let h = exported_lane();
    let idx = remote_index(&h);
    assert_eq!(len(&idx["components"]), 1, "{idx}");
    assert_eq!(idx["components"][0]["id"]["name"], "bar/foo", "{idx}");
}

/// bit lane export operations › exporting the lane › importing the component › should not set the onLaneOnly to true
/// as it exists also on main
#[test]
fn importing_the_component_on_the_lane_does_not_set_on_lanes_only() {
    let h = exported_lane();
    h.bit(&format!("import {R}/bar/foo -x"));
    let bm = h.bitmap();
    assert!(bm["bar/foo"].get("onLanesOnly").is_none(), "{bm}");
}

/// bit lane export operations › snap on lane, export, clear project, snap and export › should export with no errors
/// about missing artifact files from the first snap
#[test]
fn re_cloned_project_snaps_and_exports() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    populate(&h, 1, "");
    h.bit("snap");
    let out = h.bit("export");
    assert!(!out.contains("nothing to export"), "{out}");
    // mimicGitCloneLocalProjectHarmony
    let _ = fs::remove_dir_all(h.path("node_modules"));
    recreate_local_scope(&h);
    sw(&h, "import");
    populate(&h, 1, " v2");
    h.bit("snap");
    h.bit("export");
}

/// bit lane export operations › tag on main, export, create lane and snap › bit status should show the correct staged
/// versions
#[test]
fn staged_versions_are_the_lane_snaps() {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    populate(&h, 2, "v2");
    h.bit("snap");
    let hash = head_of_lane(&h, "dev", "comp1");
    let s = h.status();
    let staged = s["stagedComponents"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"] == format!("{R}/comp1"))
        .cloned()
        .unwrap_or_else(|| panic!("{s}"));
    assert_eq!(staged["versions"], json!([hash]), "{s}");
}

/// bit lane export operations › export on main then on a lane › bit status should not complain about outdated objects
#[test]
fn recreated_scope_on_a_lane_is_not_import_pending_after_import() {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.bar_foo();
    h.bit("snap");
    h.bit("export");
    // cloning the project and copying scope.json to be checked out to the lane
    let scope_json = h.read(".bit/scope.json");
    h.remove(".bit");
    h.bit("init");
    h.write(".bit/scope.json", &scope_json);
    sw(&h, "import");
    let s = h.status();
    assert_eq!(len(&s["importPendingComponents"]), 0, "{s}");
}

/// bit lane export operations › export when previous versions have deleted dependencies › should not throw
/// ComponentNotFound on export
#[test]
#[ignore = "bitx missing: `delete --hard` (delete a component from the remote)"]
fn export_when_previous_versions_have_deleted_dependencies() {
    let h = Helper::with_remote(R);
    populate(&h, 3, "");
    h.bit("tag");
    h.bit("export");
    h.bit(&format!("delete {R}/comp3 --silent --hard --force"));
    h.bit("remove comp3 --silent --force");
    h.write("comp2/index.js", "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap -u");
    h.bit("export");
}

/// bit lane export operations › export on lane with tiny cache › should not throw
#[test]
fn export_on_a_lane_with_a_tiny_cache() {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bit("lane create dev");
    h.bit("snap");
    h.bit("snap -u");
    h.bit("config set cache.max.objects 1");
    h.bit("export");
    h.bit("config del cache.max.objects");
}

/// export interrupted, reset, snap then import: dev snapped and exported; a second snap exported from a copy; the
/// copy is restored, reset, snapped again, then `bit import`.
fn interrupted_export() -> Helper {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bit("lane create dev");
    h.bit("snap");
    h.bit("export");
    h.bit("snap -u");
    let before_export = snapshot(&h, "before-export");
    h.bit("export");
    restore(&h, &before_export);
    h.bit("reset --all");
    h.bit("snap -u");
    sw(&h, "import");
    h
}

/// bit lane export operations › export interrupted, reset, snap then import › bit status should show the components as
/// merge-pending
#[test]
fn interrupted_export_then_import_is_merge_pending() {
    let h = interrupted_export();
    let s = h.status();
    assert_eq!(len(&s["mergePendingComponents"]), 1, "{s}");
}

/// bit lane export operations › export interrupted, reset, snap then import › bit export should fail
#[test]
fn interrupted_export_then_import_export_fails() {
    let h = interrupted_export();
    h.fails("export");
}

/// bit lane export operations › export interrupted, reset, snap then import › reset, checkout-head and re-snap should
/// fix it and make it possible to export
#[test]
fn interrupted_export_reset_checkout_head_resnap_exports() {
    let h = interrupted_export();
    h.bit("reset --all");
    h.bit("checkout head -x");
    h.bit("snap -u");
    h.bit("export");
}
