//! Merge lanes - main lane operations (e2e/harmony/lanes/merge-lanes-main.e2e.ts): merging main into a lane (main
//! unsnapped, with tags, with nothing snapped on the lane, a component locally deleted on the lane), a lane whose
//! workspace has lane and main components (with and without `--exclude-non-lane-comps`: which components and files
//! move, which objects are fetched), a lane into an empty main, a dependency unset on main merged into the lane, `bit
//! merge` on main after the remote advanced by several snaps, a package dependency added on main, a types package of
//! an imported package added by main's workspace policy.
//! lanes.rs `merging_main_into_a_lane` covers a plain merge of an advanced main into a lane (merge snap, export).
//! Assertions are on state: `lane show --json`, `.bitmap`, files, `cat-object`/`cat-component`, `list --json`,
//! `log --json`, `status --json`, exit codes. Cases hitting a bitx gap are kept with `#[ignore = "bitx …"]`.
//!
//! Translation notes: `mergeLaneWithoutBuild('main')` runs `bit lane merge <remote>/main` (the helper prefixes the
//! remote to any name without a slash); kept as is. Assertions that only check an error string is *absent* from a
//! successful merge's output are asserted as the merge succeeding (legacy's `runCmd` throws on a non-zero exit) plus
//! the string's absence. `catObject(hash)` throwing is `cat-object <hash>` failing. `addFakeNpmPackage` writes
//! `node_modules/<name>/{index.js,package.json}`. The is-positive case installs from the npm registry.
//! `importComponent('comp1 --objects')` runs `import <remote>/comp1 --objects`: bitx refuses a workspace component's
//! bare name ("comp1" has no scope; use the full id), legacy resolves it from `.bitmap`.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;
use std::path::PathBuf;

fn dr_ext(v: &Value) -> Value {
    v["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["name"] == "teambit.dependencies/dependency-resolver")
        .cloned()
        .unwrap_or_else(|| panic!("no dependency-resolver extension: {v}"))
}

/// merging main into local lane › should not throw an error that main lane doesn't exist
#[test]
fn merging_main_into_a_new_local_lane() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    populate(&h, 1, "");
    h.bit("snap -m s1");
    let out = sw(&h, &format!("lane merge {R}/main -x"));
    assert!(
        !out.contains("unable to switch to \"main\", the lane was not found"),
        "{out}"
    );
}

/// merge main into a lane when it is locally deleted on the lane › should show a descriptive error explaining why it
/// cannot be merged
#[test]
fn merging_main_into_a_lane_where_the_component_is_locally_deleted_is_refused() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    populate(&h, 1, "");
    h.bit("snap -m s1");
    h.bit("export");
    sw(&h, "switch main -x");
    sw(&h, &format!("lane merge {R}/dev -x"));
    h.bit("tag");
    h.bit("export");
    sw(&h, "switch dev -x");
    h.bit("delete comp1 --silent --lane");
    let out = h.fails(&format!("lane merge {R}/main -x"));
    assert!(out.contains("component is locally deleted"), "{out}");
}

/// merging main into local lane when main has tagged versions › should not throw (getDivergeData: unable to find
/// Version 0.0.1)
#[test]
fn merging_main_with_tags_into_a_lane() {
    let h = exported_main(1);
    h.bit("lane create dev");
    populate(&h, 1, "version2");
    h.bit("snap -m s1");
    let out = sw(&h, &format!("lane merge {R}/main -x"));
    assert!(
        !out.contains("getDivergeData: unable to find Version 0.0.1 of comp1"),
        "{out}"
    );
}

// ------------------------------------------------------------------------------------------------------------------
// merging main when on lane and some workspace components belong to the lane, some belong to main

struct Mixed {
    h: Helper,
    lane_ws: PathBuf,
    head_comp1_on_lane: String,
    comp1_tag2: String,
    comp1_tag3: String,
    comp1_head: String,
    comp2_tag2: String,
    comp2_tag3: String,
}

fn mixed() -> Mixed {
    let h = exported_main(2);
    h.bit("lane create dev");
    h.bit("snap comp1 --unmodified -m s1");
    h.bit("export");
    let head_comp1_on_lane = head_of_lane(&h, "dev", "comp1");
    let lane_ws = snapshot(&h, "lane");
    sw(&h, "switch main -x");
    populate(&h, 2, "version2");
    h.bit("tag");
    let comp1_tag2 = head(&h, "comp1");
    let comp2_tag2 = head(&h, "comp2");
    h.bit("tag --unmodified");
    let comp1_tag3 = head(&h, "comp1");
    let comp2_tag3 = head(&h, "comp2");
    h.bit("tag --unmodified");
    let comp1_head = head(&h, "comp1");
    h.bit("export");
    Mixed {
        h,
        lane_ws,
        head_comp1_on_lane,
        comp1_tag2,
        comp1_tag3,
        comp1_head,
        comp2_tag2,
        comp2_tag3,
    }
}

fn mixed_merged(flags: &str) -> Mixed {
    let m = mixed();
    restore(&m.h, &m.lane_ws);
    sw(&m.h, &format!("lane merge {R}/main {flags} -x"));
    m
}

/// … › with --exclude-non-lane-comps flag › should not add non-lane components into the lane
#[test]
fn exclude_non_lane_comps_keeps_the_lane_components() {
    let m = mixed_merged("--exclude-non-lane-comps");
    assert_eq!(len(&m.h.json("lane show dev")["components"]), 1);
}

/// … › with --exclude-non-lane-comps flag › should update comp1 on the lane because it is part of the lane
#[test]
fn exclude_non_lane_comps_updates_the_lane_component() {
    let m = mixed_merged("--exclude-non-lane-comps");
    assert_ne!(head_of_lane(&m.h, "dev", "comp1"), m.head_comp1_on_lane);
}

/// … › with --exclude-non-lane-comps flag › should not update non-lane components in the .bitmap
#[test]
fn exclude_non_lane_comps_leaves_non_lane_components_in_bitmap() {
    let m = mixed_merged("--exclude-non-lane-comps");
    assert_eq!(m.h.bitmap()["comp2"]["version"], "0.0.1");
}

/// … › with --exclude-non-lane-comps flag › should update the component files only for lane components
#[test]
fn exclude_non_lane_comps_updates_only_lane_component_files() {
    let m = mixed_merged("--exclude-non-lane-comps");
    assert!(m.h.read("comp1/index.js").contains("version2"));
    assert!(!m.h.read("comp2/index.js").contains("version2"));
}

/// … › without --exclude-non-lane-comps flag › should not add non-lane components into the lane
#[test]
fn without_exclude_non_lane_components_stay_off_the_lane() {
    let m = mixed_merged("");
    let lane = m.h.json("lane show dev");
    assert_eq!(len(&lane["components"]), 1, "{lane}");
}

/// … › without --exclude-non-lane-comps flag › should update comp1 on the lane because it is part of the lane
#[test]
fn without_exclude_the_lane_component_is_updated() {
    let m = mixed_merged("");
    assert_ne!(head_of_lane(&m.h, "dev", "comp1"), m.head_comp1_on_lane);
}

/// … › without --exclude-non-lane-comps flag › should update non-lane components in the .bitmap to the head of main
#[test]
fn without_exclude_non_lane_components_move_to_main_head_in_bitmap() {
    let m = mixed_merged("");
    assert_eq!(
        m.h.bitmap()["comp2"]["version"],
        "0.0.4",
        "{}",
        m.h.bitmap()
    );
}

/// … › without --exclude-non-lane-comps flag › should update the component files in the filesystem for all of them
#[test]
fn without_exclude_all_component_files_are_updated() {
    let m = mixed_merged("");
    assert!(
        m.h.read("comp1/index.js").contains("version2"),
        "{}",
        m.h.read("comp1/index.js")
    );
    assert!(
        m.h.read("comp2/index.js").contains("version2"),
        "{}",
        m.h.read("comp2/index.js")
    );
}

/// … › without --exclude-non-lane-comps flag › should import the head of main
#[test]
fn without_exclude_the_head_of_main_is_imported() {
    let m = mixed_merged("");
    assert!(has_object(&m.h, &m.comp1_head));
}

/// … › without --exclude-non-lane-comps flag › should not import the main-history gap between the common-snap and the
/// head of main
#[test]
fn without_exclude_the_main_history_gap_is_not_imported() {
    let m = mixed_merged("");
    assert!(
        !has_object(&m.h, &m.comp1_tag2),
        "0.0.2 of comp1 was fetched"
    );
    assert!(
        !has_object(&m.h, &m.comp1_tag3),
        "0.0.3 of comp1 was fetched"
    );
}

/// … › without --exclude-non-lane-comps flag › should not import the history of workspace components that are not on
/// the lane
#[test]
fn without_exclude_non_lane_history_is_not_imported() {
    let m = mixed_merged("");
    assert!(
        !has_object(&m.h, &m.comp2_tag2),
        "0.0.2 of comp2 was fetched"
    );
    assert!(
        !has_object(&m.h, &m.comp2_tag3),
        "0.0.3 of comp2 was fetched"
    );
}

/// … › without --exclude-non-lane-comps flag › should export the lane successfully after the merge
#[test]
fn without_exclude_the_lane_exports_after_the_merge() {
    let m = mixed_merged("");
    m.h.bit("export");
}

// ------------------------------------------------------------------------------------------------------------------

/// merging main lane with no snapped components › should not throw an error about missing objects
#[test]
fn merging_main_into_a_lane_with_nothing_snapped() {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bit("lane create dev");
    let out = sw(&h, &format!("lane merge {R}/main -x"));
    assert!(
        !out.contains("is on the lane but its objects were not found"),
        "{out}"
    );
}

fn lane_into_empty_main() -> (Helper, String) {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bit("lane create dev");
    h.bit("snap -m s1");
    sw(&h, "switch main");
    let out = sw(&h, &format!("lane merge {R}/dev -x"));
    (h, out)
}

/// merging a lane into main when main is empty › should not throw an error that head is empty
#[test]
fn merging_a_lane_into_an_empty_main_succeeds() {
    let (h, _) = lane_into_empty_main();
    assert_eq!(status_len(&h, "stagedComponents"), 1, "{}", h.status());
}

/// merging a lane into main when main is empty › the component should be available on main
#[test]
fn merging_a_lane_into_an_empty_main_makes_the_component_available() {
    let (h, _) = lane_into_empty_main();
    assert_eq!(len(&h.json("list")), 1, "{}", h.json("list"));
}

// ------------------------------------------------------------------------------------------------------------------
// merge main to lane when they are diverged with dependencies update (auto) after deleted deps-set

fn deps_unset_merged() -> (Helper, Value) {
    let h = Helper::with_remote(R);
    populate(&h, 2, "");
    h.bit("deps set comp1 lodash@^4.17.21");
    add_fake_npm_package(&h, "lodash", "4.17.21");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap comp1 --unmodified -m s1");
    h.bit("export");
    sw(&h, "switch main -x");
    h.bit("deps unset comp1 lodash");
    h.bit("tag --unmodified -m \"second tag on main\"");
    h.bit("export");
    sw(&h, "switch dev -x");
    sw(
        &h,
        &format!("lane merge {R}/main -x --ignore-config-changes"),
    );
    let head = head_of_lane(&h, &format!("{R}/dev"), "comp1");
    let obj = cat(&h, &format!("comp1@{head}"));
    (h, obj)
}

/// … › should remove the dependency that was unset in main from the config.policy
#[test]
fn deps_unset_on_main_leaves_the_lane_policy() {
    let (_h, obj) = deps_unset_merged();
    let dr = dr_ext(&obj);
    assert!(dr["config"]["policy"].get("dependencies").is_none(), "{dr}");
}

/// … › should update the dependencies according to main
#[test]
fn deps_unset_merge_updates_the_dependencies_to_main() {
    let (_h, obj) = deps_unset_merged();
    assert_eq!(obj["dependencies"][0]["id"]["name"], "comp2", "{obj}");
    assert_eq!(obj["dependencies"][0]["id"]["version"], "0.0.2", "{obj}");
    assert_eq!(obj["flattenedDependencies"][0]["version"], "0.0.2", "{obj}");
    let dr = dr_ext(&obj);
    let comp2 = dr["data"]["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"].as_str().unwrap_or_default().contains("comp2"))
        .cloned()
        .unwrap_or_else(|| panic!("{dr}"));
    assert_eq!(comp2["version"], "0.0.2", "{comp2}");
}

/// … › should keep other DependencyResolver data fields, such as packageName
#[test]
fn deps_unset_merge_keeps_the_package_name() {
    let (_h, obj) = deps_unset_merged();
    assert_eq!(
        dr_ext(&obj)["data"]["packageName"],
        format!("@{R}/comp1"),
        "{obj}"
    );
}

// ------------------------------------------------------------------------------------------------------------------
// bit merge on main when the remote main has advanced by multiple snaps (diverged)

struct Diverged {
    h: Helper,
    gap_snap: String,
    remote_head: String,
}

fn diverged() -> Diverged {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bit("snap -m s1");
    h.bit("export");
    let before = snapshot(&h, "before-diverge");
    h.bit("snap --unmodified -m s2");
    let gap_snap = head(&h, "comp1");
    h.bit("snap --unmodified -m s3");
    let remote_head = head(&h, "comp1");
    h.bit("export");
    restore(&h, &before);
    h.bit("snap --unmodified -m local");
    h.bit(&format!("import {R}/comp1 --objects"));
    h.bit("merge comp1 --auto-merge-resolve theirs");
    Diverged {
        h,
        gap_snap,
        remote_head,
    }
}

/// … › should generate a snap-merge snap with two parents, the local and the remote
#[test]
fn bit_merge_creates_a_merge_snap_with_two_parents() {
    let d = diverged();
    let last = cat(&d.h, "comp1@latest");
    let p = parents(&last);
    assert_eq!(p.len(), 2, "{last}");
    assert!(p.contains(&d.remote_head), "{last}");
}

/// … › should not import the gap between the common-snap and the remote head
#[test]
fn bit_merge_does_not_import_the_gap_snap() {
    let d = diverged();
    assert!(!has_object(&d.h, &d.gap_snap));
}

/// … › should export the merge-snap successfully
#[test]
fn bit_merge_snap_exports() {
    let d = diverged();
    d.h.bit("export");
}

/// … › bit log should show the full history including the gap snap
#[test]
fn bit_merge_log_shows_the_full_history() {
    let d = diverged();
    let hashes: Vec<String> = log(&d.h, "comp1")
        .iter()
        .map(|e| e["hash"].as_str().unwrap().to_string())
        .collect();
    assert!(hashes.contains(&d.gap_snap), "{hashes:?}");
    assert!(hashes.contains(&d.remote_head), "{hashes:?}");
}

// ------------------------------------------------------------------------------------------------------------------
// merging main into a lane when main added a new package dependency

fn new_package_on_main() -> (Helper, String) {
    let filler: Vec<String> = (0..10).map(|i| format!("// filler line {i}")).collect();
    let base = format!("{}\nmodule.exports = () => 'comp1';\n", filler.join("\n"));
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.write("comp1/index.js", &base);
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.js", &format!("{base}// lane-only change\n"));
    h.bit("snap -m s1");
    h.bit("export");
    h.bit("install");
    assert!(!h.read("pnpm-lock.yaml").contains("is-positive"));
    assert!(!h.path("node_modules/is-positive").exists());
    let lane_ws = snapshot(&h, "lane");
    sw(&h, "switch main -x");
    h.bit("install is-positive@3.1.0");
    h.write(
        "comp1/index.js",
        &format!("const isPositive = require('is-positive');\n{base}"),
    );
    h.bit("tag");
    h.bit("export");
    restore(&h, &lane_ws);
    let out = sw(&h, &format!("lane merge {R}/main"));
    (h, out)
}

/// … › should install the dependency added on main and complete the auto-snap
#[test]
#[ignore = "needs: the npm registry (installs is-positive)"]
fn new_package_on_main_is_installed_and_the_merge_snapped() {
    let (h, out) = new_package_on_main();
    assert!(!out.contains("snap error"), "{out}");
    assert!(!out.contains("missing packages"), "{out}");
    assert_eq!(
        status_len(&h, "stagedComponents"),
        1,
        "the merge snap: {}",
        h.status()
    );
}

/// … › should have the new dependency in node_modules
#[test]
#[ignore = "needs: the npm registry (installs is-positive)"]
fn new_package_on_main_is_in_node_modules() {
    let (h, _) = new_package_on_main();
    assert!(h.path("node_modules/is-positive").is_dir());
}

/// merging main into a lane when main added a types package of an imported package › should keep the types package in
/// the merge snap
#[test]
fn types_package_added_on_main_is_kept_in_the_merge_snap() {
    let h = Helper::with_remote(R);
    add_fake_npm_package(&h, "foo", "1.0.0");
    h.write(
        "comp1/index.ts",
        "import foo from 'foo';\nexport default foo;\n",
    );
    h.bit("add comp1");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap --unmodified -m s1");
    let lane_ws = snapshot(&h, "lane");
    sw(&h, "switch main -x");
    add_policy(&h, json!({"dependencies": {"@types/foo": "1.0.0"}}));
    h.bit("tag --unmodified");
    h.bit("export");
    restore(&h, &lane_ws);
    sw(&h, &format!("lane merge {R}/main -x"));
    let head = head_of_lane(&h, "dev", "comp1");
    let v = cat(&h, &format!("comp1@{head}"));
    assert_eq!(v["devPackageDependencies"]["@types/foo"], "1.0.0", "{v}");
}
