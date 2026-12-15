//! `bit recover` (e2e/harmony/recover.e2e.ts): bringing back a soft-deleted component, before and after the deletion
//! is snapped, from another workspace, on lanes, across lane merges and by pattern. Assertions are on state: `.bitmap`
//! (config `teambit.component/remove`), `status`/`list`/`show` JSON, exit codes. Cases whose scenario hits a bitx bug
//! are kept with `#[ignore = "bitx bug: …"]`.
//!
//! Translation notes: `helper.command.link()` after `recover` (a legacy workaround for wrong node_modules links) is
//! kept as `bit link`; `recover "'**'"` (shell-quoted) is `recover **`; console-wording assertions are replaced by the
//! state they describe (e.g. "successfully recovered comp1, comp2, comp3" → all three back in `.bitmap`, unremoved).
//!
//! Already covered elsewhere: recover on a lane › recover before snapping › bit status should not show a section of
//! removed components (remove_rename.rs `delete_lane_then_recover`; kept here too as part of its setup's group).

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

/// `bit switch …` / `bit lane import …` / `bit lane merge …`, then `settle`.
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

/// `bit list --json` ids.
fn ids(h: &Helper) -> Vec<String> {
    h.json("list")
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect()
}

/// Ids in a `status --json` section (entries are ids or `{id}` objects; versions stripped).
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
        .map(|id| id.split('@').next().unwrap().to_string())
        .collect()
}

/// `statusComponentIsModified`.
fn is_modified(h: &Helper, id: &str) -> bool {
    section(h, "modifiedComponents").iter().any(|i| i == id)
}

/// `getAllIssuesFromStatus`: every issue type in `status --json`.
fn all_issues(h: &Helper) -> Vec<String> {
    let s = h.status();
    s["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .map(|i| i["type"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// `.bitmap` has `name`, and it is not marked removed.
fn in_bitmap_unremoved(h: &Helper, name: &str) -> bool {
    let bm = h.bitmap();
    let Some(entry) = bm.get(name) else {
        return false;
    };
    entry["config"]["teambit.component/remove"]
        .get("removed")
        .is_none_or(|v| v == false)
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

/// `setWorkspaceWithRemoteScope` + `populateComponents(n)` + `tag` + `export`.
fn exported_main(n: usize) -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, n);
    h.bit("tag");
    h.bit("export");
    h
}

/// `setWorkspaceWithRemoteScope` + `lane create` + `populateComponents(2)` + `snap` + `export`.
fn exported_lane(lane: &str) -> Helper {
    let h = Helper::with_remote(R);
    h.bit(&format!("lane create {lane}"));
    h.populate_in(R, 2);
    h.bit("snap");
    h.bit("export");
    settle();
    h
}

// ------------------------------------------------------------------------------------------------------------------
// recover before snapping / after snapping / from another workspace (main)

/// bit recover command › recover before snapping › bit status should not show a section of removed components; bit
/// status should not show the dependent component with an issue because the dependency is now back to the workspace;
/// bit list should show the removed component
#[test]
fn recover_before_snapping() {
    let h = exported_main(2);
    h.bit("delete comp2 --silent");
    h.bit("recover comp2");
    h.bit("link");
    assert!(
        section(&h, "locallySoftRemoved").is_empty(),
        "{}",
        h.status()
    );
    let issues = all_issues(&h);
    assert!(
        !issues
            .iter()
            .any(|i| i == "MissingPackagesDependenciesOnFs"),
        "{issues:?}"
    );
    assert_eq!(ids(&h).len(), 2, "{:?}", ids(&h));
    assert!(h.path("comp2/index.js").exists());
}

/// bit recover command › recover after snapping › should put it back in .bitmap file; bit status should not show the
/// component as remotelySoftRemoved; bit list should show the component; bit status should show the component as
/// modified because the RemoveAspect has changed
#[test]
fn recover_after_snapping() {
    let h = exported_main(2);
    h.bit("delete comp2 --silent");
    h.write("comp1/index.js", "");
    h.bit("tag");
    h.bit(&format!("recover {R}/comp2"));
    assert!(in_bitmap_unremoved(&h, "comp2"), "{}", h.bitmap());
    assert!(
        section(&h, "remotelySoftRemoved").is_empty(),
        "{}",
        h.status()
    );
    assert_eq!(ids(&h).len(), 2, "{:?}", ids(&h));
    assert!(is_modified(&h, &format!("{R}/comp2")), "{}", h.status());
}

/// bit recover command › export the soft-remove component, start a new workspace and recover from there › should
/// import the component; bit status should show the component as modified because the RemoveAspect has changed
#[test]
fn recover_in_a_new_workspace_after_the_deletion_is_exported() {
    let a = exported_main(2);
    a.bit("delete comp2 --silent");
    a.write("comp1/index.js", "");
    a.bit("tag");
    a.bit("export");
    let b = a.another_workspace("ws2", R);
    b.bit(&format!("recover {R}/comp2"));
    assert_eq!(ids(&b).len(), 1, "{:?}", ids(&b));
    assert!(in_bitmap_unremoved(&b, "comp2"), "{}", b.bitmap());
    assert!(is_modified(&b, &format!("{R}/comp2")), "{}", b.status());
}

/// import soft-removed component: comp2 deleted, tagged and exported; a new workspace imports it.
fn imported_soft_removed() -> (Helper, Helper) {
    let a = exported_main(2);
    a.bit("delete comp2 --silent");
    a.write("comp1/index.js", "");
    a.bit("tag");
    a.bit("export");
    let b = a.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp2 -x"));
    (a, b)
}

/// bit recover command › import soft-removed component › bit status should show the component as soft-removed; bit
/// status should not show the component as modified
#[test]
fn import_a_soft_removed_component() {
    let (_a, b) = imported_soft_removed();
    let id = format!("{R}/comp2");
    assert_eq!(
        section(&b, "remotelySoftRemoved"),
        vec![id.clone()],
        "{}",
        b.status()
    );
    assert!(!is_modified(&b, &id), "{}", b.status());
}

/// bit recover command › import soft-removed component › recover the component › should make the component modified;
/// bit status should not show the component as soft-removed anymore
#[test]
fn import_a_soft_removed_component_then_recover_it() {
    let (_a, b) = imported_soft_removed();
    let id = format!("{R}/comp2");
    b.bit("recover comp2");
    assert!(is_modified(&b, &id), "{}", b.status());
    assert!(
        section(&b, "remotelySoftRemoved").is_empty(),
        "{}",
        b.status()
    );
}

// ------------------------------------------------------------------------------------------------------------------
// recover on a lane

/// recover on a lane › recover before snapping › bit status should not show a section of removed components; bit
/// status should not show the dependent component with an issue …; bit list should show the removed component
#[test]
fn recover_on_a_lane_before_snapping() {
    let h = exported_lane("dev");
    h.bit("delete comp2 --silent --lane");
    h.bit("recover comp2");
    h.bit("link");
    assert!(
        section(&h, "locallySoftRemoved").is_empty(),
        "{}",
        h.status()
    );
    let issues = all_issues(&h);
    assert!(
        !issues
            .iter()
            .any(|i| i == "MissingPackagesDependenciesOnFs"),
        "{issues:?}"
    );
    assert_eq!(ids(&h).len(), 2, "{:?}", ids(&h));
}

/// recover on a lane › recover after snapping › should put it back in .bitmap file; bit status should not show the
/// component as remotelySoftRemoved; bit list should show the component; bit status should show the component as
/// modified because the RemoveAspect has changed
#[test]
fn recover_on_a_lane_after_snapping() {
    let h = exported_lane("dev");
    h.bit("delete comp2 --silent --lane");
    h.write("comp1/index.js", "");
    h.bit("snap");
    h.bit(&format!("recover {R}/comp2"));
    assert!(in_bitmap_unremoved(&h, "comp2"), "{}", h.bitmap());
    assert!(
        section(&h, "remotelySoftRemoved").is_empty(),
        "{}",
        h.status()
    );
    assert_eq!(ids(&h).len(), 2, "{:?}", ids(&h));
    assert!(is_modified(&h, &format!("{R}/comp2")), "{}", h.status());
}

/// recover on a lane › export the soft-remove component, start a new workspace and recover from there › should
/// import the component; bit status should show the component as modified because the RemoveAspect has changed
#[test]
fn recover_on_a_lane_in_a_new_workspace() {
    let a = exported_lane("dev");
    a.bit("delete comp2 --silent --lane");
    a.write("comp1/index.js", "");
    a.bit("snap");
    a.bit("export");
    settle();
    let b = a.another_workspace("ws2", R);
    sw(&b, &format!("lane import {R}/dev -x"));
    b.bit(&format!("recover {R}/comp2"));
    assert_eq!(ids(&b).len(), 2, "{:?}", ids(&b));
    assert!(in_bitmap_unremoved(&b, "comp2"), "{}", b.bitmap());
    assert!(is_modified(&b, &format!("{R}/comp2")), "{}", b.status());
}

// ------------------------------------------------------------------------------------------------------------------
// remove after recovering; lanes

/// bit recover command › remove after recovering › bit show should show the component as removed
#[test]
fn remove_after_recovering() {
    let h = exported_main(2);
    h.bit("delete comp2 --silent");
    h.write("comp1/index.js", "");
    h.bit("tag");
    h.bit(&format!("recover {R}/comp2"));
    h.bit("tag");
    h.bit("export");
    h.bit("delete comp2 --silent");
    let cfg = remove_aspect(&h, "comp2");
    assert_eq!(cfg["config"]["removed"], true, "{cfg}");
}

/// bit recover command › remove in one lane, recover in other lane, then merged to the first lane › should bring
/// back the previously removed component
#[test]
fn remove_in_one_lane_recover_in_another_then_merge_back() {
    let h = exported_lane("lane-a");
    h.bit("lane create lane-b");
    h.bit("snap --unmodified");
    h.bit("export");
    settle();

    sw(&h, "switch lane-a -x");
    h.bit("delete comp1 --silent --lane");
    h.bit("snap");
    h.bit("export");
    settle();

    sw(&h, "switch lane-b -x");
    sw(&h, &format!("lane merge {R}/lane-a -x"));
    h.bit(&format!("recover {R}/comp1"));
    h.bit("snap");
    h.bit("export");
    settle();
    sw(&h, "switch lane-a -x");
    sw(&h, &format!("lane merge {R}/lane-b"));
    assert_eq!(ids(&h).len(), 2, "{:?}", ids(&h));
    assert!(in_bitmap_unremoved(&h, "comp1"), "{}", h.bitmap());
}

/// bit recover command › remove in one lane, recover in an empty lane › should show a descriptive error
/// (legacy: throws "unable to find the component"; here: it fails and changes nothing).
#[test]
fn recover_in_a_lane_that_lacks_the_component_fails() {
    let h = exported_lane("lane-a");
    h.bit("delete comp1 --silent --lane");
    h.bit("snap");
    h.bit("export");
    settle();
    h.bit("lane create lane-b");
    let before = h.read(".bitmap");
    let out = h.fails(&format!("recover {R}/comp1"));
    assert!(
        !out.contains("0.0.0"),
        "not the legacy bug's version-not-found error: {out}"
    );
    assert_eq!(h.read(".bitmap"), before);
}

/// bit recover command › recover diverged component before snapping › should not throw
#[test]
fn recover_a_diverged_component_before_snapping() {
    let h = exported_main(1);
    let before_diverge = snapshot(&h, "before-diverge");
    h.bit("snap --unmodified");
    h.bit("export");
    restore(&h, &before_diverge);
    h.bit("snap --unmodified");
    h.bit("import");
    settle();
    h.bit("delete comp1 --silent");
    h.bit("recover comp1");
    assert_eq!(ids(&h).len(), 1, "{:?}", ids(&h));
}

// ------------------------------------------------------------------------------------------------------------------
// recover multiple components using pattern

/// recover multiple components using pattern › recover multiple components before snapping › should recover all
/// three components; bit status should not show removed components; bit list should show all components
#[test]
fn recover_by_pattern_before_snapping() {
    let h = exported_main(3);
    for c in ["comp1", "comp2", "comp3"] {
        h.bit(&format!("delete {c} --silent"));
    }
    h.bit("recover **");
    for c in ["comp1", "comp2", "comp3"] {
        assert!(in_bitmap_unremoved(&h, c), "{c}: {}", h.bitmap());
    }
    assert!(
        section(&h, "locallySoftRemoved").is_empty(),
        "{}",
        h.status()
    );
    assert_eq!(ids(&h).len(), 3, "{:?}", ids(&h));
}

/// recover multiple components using pattern › recover multiple components after snapping › should recover both
/// components; bit status should not show the components as remotelySoftRemoved
#[test]
fn recover_by_pattern_after_snapping() {
    let h = exported_main(3);
    h.bit("delete comp1 --silent");
    h.bit("delete comp2 --silent");
    h.write("comp3/index.js", "");
    h.bit("tag");
    h.bit(&format!("recover {R}/*"));
    assert_eq!(ids(&h).len(), 3, "{:?}", ids(&h));
    assert!(in_bitmap_unremoved(&h, "comp1"), "{}", h.bitmap());
    assert!(in_bitmap_unremoved(&h, "comp2"), "{}", h.bitmap());
    assert!(
        section(&h, "remotelySoftRemoved").is_empty(),
        "{}",
        h.status()
    );
}

/// recover multiple components using pattern › recover with pattern when no components match › should throw an
/// error when no soft-deleted components match
#[test]
fn recover_by_pattern_with_no_match_fails() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    let before = h.read(".bitmap");
    h.fails("recover nonexistent*");
    assert_eq!(h.read(".bitmap"), before);
}
