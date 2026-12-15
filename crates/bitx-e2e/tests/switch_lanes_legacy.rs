//! Switching lanes (e2e/harmony/lanes/switch-lanes.e2e.ts): the `it` cases lanes.rs doesn't cover: the diff on a
//! switched-to remote lane isn't against main; `status --verbose` shows the staged snap; an aliased lane is found by its
//! remote name; importing comp1 on a lane; a switch fetches the target's remote updates by default (main, a lane, main
//! when the lane is in another scope); the deprecated `--head`; the skipped-components report and `bit details`; the
//! refusals' messages (`--skip-fetch` to a lane not in the scope, uncommitted changes); a dependency that's a component
//! on one lane and a package on another (npm CI registry).
//! Already covered by lanes.rs (`// switch-lanes.e2e.ts` section): `switch_to_remote_lane_diff_snap_alias_and_local_lane`
//! (files, `.bitmap` lane, lane show, status, current lane, diff v2→v3, staged after snap, alias, local lane),
//! `switch_lanes_with_deleted_files`, `import_on_a_lane_of_a_component_only_on_main` (main import, comp2 on a lane),
//! `switch_to_main_after_importing_a_lane`, `switch_to_main_after_merge_elsewhere_then_checkout_head`,
//! `switch_from_main_with_staged_components_is_refused`, `switch_fetch_gets_remote_updates_on_main_and_lane`
//! (`--skip-fetch` cases, and the fetch with bitx's `--fetch`), `switch_force_ours_keeps_the_files`,
//! `switch_partial_lane_force_ours_and_uncommitted_changes` (state of the partial switch and of the refused one).
//! "should not save the local lane in bitmap" compares `_bit_lane` with a bare lane id, which never matches; not ported.
//! Assertions are on state (`.bitmap`, `list --json`, `lane show --json`, `lane list --json`) and, for refusals, the
//! way out their message names.
//!
//! Translation notes: `switchRemoteLane('dev')` is `switch <remote>/dev` (`--get-all` is legacy's default fetch of every
//! component). Legacy's switch fetches the target first; bitx switches to the local state unless `--fetch`, or that
//! state looks stale (a component would go back to an older version, or a merge conflicts) - so main that moved on the
//! remote is fetched, a lane that moved isn't (the default-fetch cases keep legacy's command, without `--fetch`). The uncommitted-changes refusal: legacy says
//! "automatic merge has failed", bitx "automatic merge failed"; asserted as "automatic merge" + the
//! `--auto-merge-resolve` way out. The npm-CI-registry case would reach registry.npmjs.org; don't run it.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;

const FOO_V2: &str = "module.exports = function foo() { return 'got foo v2'; };";
const FOO_V3: &str = "module.exports = function foo() { return 'got foo v3'; };";

/// importing the lane objects and switching to that lane: bar/foo snapped on main, then v2 on lane dev, exported; a
/// fresh workspace (returned with the first, which owns the case) before the switch
fn exported_dev_with_bar_foo() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("snap -m s1");
    h.bit("export");
    h.bit("lane create dev");
    h.write("bar/foo.js", FOO_V2);
    h.bit("snap -m s2");
    h.bit("export");
    let b = fresh(&h, "ws2");
    (h, b)
}

/// … › changing the component and running bit diff › should not show the diff between the filesystem and main
#[test]
fn diff_on_a_switched_lane_is_not_against_main() {
    let (_h, b) = exported_dev_with_bar_foo();
    sw(&b, &format!("switch {R}/dev"));
    let foo = format!("{}/foo.js", root_dir(&b, &bitmap_components(&b)[0]));
    b.write(&foo, FOO_V3);
    let diff = b.bit("diff");
    assert!(
        diff.contains("-module.exports = function foo() { return 'got foo v2'; }"),
        "{diff}"
    );
    assert!(
        diff.contains("+module.exports = function foo() { return 'got foo v3'; }"),
        "{diff}"
    );
    assert!(
        !diff.contains("-module.exports = function foo() { return 'got foo'; }"),
        "{diff}"
    );
}

/// … › snapping the component (so, it's an imported lane with local snaps) › bit status --verbose should show the
/// staged hash
#[test]
fn status_verbose_shows_the_staged_snap() {
    let (_h, b) = exported_dev_with_bar_foo();
    sw(&b, &format!("switch {R}/dev"));
    let foo = format!("{}/foo.js", root_dir(&b, &bitmap_components(&b)[0]));
    b.write(&foo, FOO_V3);
    b.bit("snap -m s3");
    let local_snap = head_of_lane(&b, "dev", "bar/foo");
    let out = b.bit("status --verbose");
    assert!(out.contains(&local_snap), "{local_snap} not in:\n{out}");
}

/// … › switching with a different lane name › should be able to retrieve the lane using the remote-name
#[test]
fn an_aliased_lane_is_found_by_its_remote_name() {
    let (_h, b) = exported_dev_with_bar_foo();
    sw(&b, &format!("switch {R}/dev --alias my-new-lane"));
    assert_eq!(len(&b.json("lane show my-new-lane")["components"]), 1);
    assert_eq!(len(&b.json("lane show dev")["components"]), 1);
}

/// switching lanes and importing in a new scope from remote scope › should only import comp1 from the lane when on a
/// lane
#[test]
fn importing_comp1_on_a_lane_gets_the_lane_version() {
    let h = Helper::with_remote(R);
    h.bit("lane create dev");
    let lane_ws = snapshot(&h, "lane");
    sw(&h, "switch main");
    populate(&h, 1, "");
    h.write("comp2/index.js", "");
    h.bit("add comp2");
    h.bit("tag");
    h.bit("export");
    sw(&h, "switch dev");
    h.write("comp1/comp.model.js", "");
    h.write("comp2/comp.model.js", "");
    h.bit("snap -m s1");
    h.bit("export");

    restore(&h, &lane_ws);
    h.bit(&format!("import {R}/comp1"));
    let list = h.json("list");
    assert_eq!(len(&list), 1, "{list}");
    assert!(list[0]["id"].as_str().unwrap().contains("comp1"), "{list}");
    assert!(
        !list[0]["currentVersion"]
            .as_str()
            .unwrap()
            .contains("0.0.1"),
        "{list}"
    );
}

/// switch to main when main has updates on the remote: comp1 0.0.1 on main, a snap on lane dev, exported; main
/// advanced to 0.0.2 elsewhere; back on the lane
fn main_updated_on_remote() -> Helper {
    let h = exported_main(1);
    h.bit("lane create dev");
    h.bit("snap --unmodified -m s1");
    h.bit("export");
    let before_updating_main = snapshot(&h, "before-updating-main");
    sw(&h, "switch main -x");
    h.bit("tag --unmodified");
    h.bit("export");
    restore(&h, &before_updating_main);
    h
}

/// switch to main when main has updates on the remote › by default, it should fetch and switch to the head of main
#[test]
fn switch_to_main_fetches_its_remote_updates_by_default() {
    let h = main_updated_on_remote();
    sw(&h, "switch main -x");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2", "{}", h.bitmap());
}

/// Hope's instruction after a lane is merged (hope-dev.ts): "suggest switching back with `bit switch main --head`" -
/// main at its remote head.
#[test]
fn switch_main_head_as_hope_runs_it() {
    let h = main_updated_on_remote();
    sw(&h, "switch main --head -x");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2", "{}", h.bitmap());
    assert_eq!(current_lane(&h), "main");
}

/// switch to main when main has updates on the remote and the lane is on another scope › should fetch and switch to
/// the head of main
#[test]
fn switch_to_main_fetches_by_default_when_the_lane_is_in_another_scope() {
    let h = exported_main(1);
    let lane_dir = h.remote("lane-scope");
    let r_dir = h.root.join(R);
    connect_bare(&lane_dir, R, &r_dir);
    connect_bare(&r_dir, "lane-scope", &lane_dir);
    h.bit("lane create dev --scope lane-scope");
    h.bit("snap --unmodified -m s1");
    h.bit("export");
    let before_updating_main = snapshot(&h, "before-updating-main");
    sw(&h, "switch main -x");
    h.bit("tag --unmodified");
    h.bit("export");
    restore(&h, &before_updating_main);
    sw(&h, "switch main -x");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2", "{}", h.bitmap());
}

/// switch to a lane when it has updates on the remote › by default, it should fetch and switch to the head of the lane
#[test]
#[ignore = "bitx differs: switch is offline-first - the local lane head is switched to as it is (fetched only when a component would go back to an older version or a merge conflicts; --fetch fetches)"]
fn switch_to_a_lane_fetches_its_remote_updates_by_default() {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bit("lane create dev");
    h.bit("snap -m s1");
    let first_snap = head_of_lane(&h, "dev", "comp1");
    h.bit("export");
    sw(&h, "switch main -x");
    sw(&h, &format!("lane merge {R}/dev -x"));
    h.bit("export");
    let before_updating_lane = snapshot(&h, "before-updating-lane");
    sw(&h, "switch dev -x");
    h.bit("snap --unmodified -m s2");
    let head_snap = head_of_lane(&h, "dev", "comp1");
    h.bit("export");
    restore(&h, &before_updating_lane);
    sw(&h, "switch dev -x");
    assert_eq!(
        h.bitmap()["comp1"]["version"],
        head_snap.as_str(),
        "{}",
        h.bitmap()
    );
    assert_ne!(h.bitmap()["comp1"]["version"], first_snap.as_str());
}

/// switch with --skip-fetch when the lane is not in the local scope › should throw a clear error directing the user to
/// drop --skip-fetch
#[test]
fn skip_fetch_to_a_lane_not_in_the_scope_names_the_flag() {
    let h = Helper::with_remote(R);
    populate(&h, 1, "");
    h.bit("lane create dev");
    h.bit("snap -m s1");
    h.bit("export");
    let b = fresh(&h, "ws2");
    let out = b.fails(&format!("switch {R}/dev -x --skip-fetch"));
    assert!(out.contains("--skip-fetch"), "{out}");
}

/// switch with deprecated --head flag › should still switch successfully (no-op)
#[test]
fn switch_with_the_deprecated_head_flag() {
    let h = exported_main(1);
    h.bit("lane create dev");
    h.bit("snap --unmodified -m s1");
    h.bit("export");
    sw(&h, "switch main -x");
    sw(&h, "switch dev -x --head");
    assert_eq!(current_lane(&h), "dev");
}

fn only_comp1_on_lane() -> (Helper, String) {
    let h = exported_main(2);
    h.bit("lane create dev");
    h.bit("snap comp1 --unmodified -m s1");
    h.bit("export");
    let out = sw(&h, "switch main -x");
    (h, out)
}

/// switch to main when only one component was snapped on a lane › should switch the component on the lane only
#[test]
#[ignore = "bitx missing: the switch's skipped-components report (\"1 skipped component(s)\", see bit details)"]
fn switch_reports_the_skipped_components() {
    let (_h, out) = only_comp1_on_lane();
    assert!(out.contains("switched 1 components"), "{out}");
    assert!(out.contains("1 skipped component(s)"), "{out}");
    assert!(out.contains("bit details"), "{out}");
}

/// switch to main when only one component was snapped on a lane › bit details should show the full list of skipped
/// components
#[test]
#[ignore = "bitx missing: bit details"]
fn bit_details_lists_the_skipped_components() {
    let (h, _) = only_comp1_on_lane();
    let details = h.bit("details");
    assert!(details.contains("switch skipped"), "{details}");
    assert!(details.contains("comp2"), "{details}");
}

/// switching lanes while a component file has uncommitted local changes › should block the switch with an
/// automatic-merge-failed error
#[test]
fn switch_with_uncommitted_changes_names_auto_merge_resolve() {
    let h = Helper::with_remote(R);
    h.bit("lane create lane-a");
    populate_with(&h, R, 1, "lane-a-content", false);
    h.bit("snap -m s1");
    h.bit("export");
    h.bit("lane create lane-b");
    populate_with(&h, R, 1, "lane-b-content", false);
    h.bit("snap -m s2");
    h.bit("export");
    sw(&h, "switch lane-a -x");
    let marker = "// uncommitted local edit on lane-a";
    h.write("comp1/index.js", marker);
    let out = h.fails("switch lane-b -x");
    assert!(out.contains("automatic merge"), "{out}");
    assert!(out.contains("--auto-merge-resolve"), "{out}");
    assert_eq!(h.read("comp1/index.js"), marker);
    assert_eq!(current_lane(&h), "lane-a");
}

/// lane-b has dep as a component, switch to lane-a where the dep is a pkg › should use the dep from main and not from
/// the previous lane
#[test]
fn the_dependency_comes_from_main_not_the_previous_lane() {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag");
    h.bit("export");
    let b = fresh(&h, "ws2");
    b.bit("lane create lane-a");
    b.write("comp1/comp1.js", &format!("import '@{R}/bar.foo';"));
    b.bit("add comp1");
    b.bit(&format!("install @{R}/bar.foo"));
    b.bit("snap -m s1");
    b.bit("export");
    b.bit("lane create lane-b");
    b.bit(&format!("import {R}/bar/foo"));
    b.bit("snap --unmodified -m s2");
    b.bit("export");
    sw(&b, "switch lane-a -x");
    b.write(
        "comp1/comp1.js",
        &format!("{}\n// change", b.read("comp1/comp1.js")),
    );
    b.bit("snap -m s3");
    let v = cat(&b, "comp1@latest");
    assert_eq!(v["dependencies"][0]["id"]["version"], "0.0.1", "{v}");
}
