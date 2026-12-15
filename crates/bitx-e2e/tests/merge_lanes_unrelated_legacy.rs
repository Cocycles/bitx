//! Merging lanes with unrelated components (e2e/harmony/lanes/merge-lanes-unrelated.e2e.ts): a component created on a
//! lane and, separately, on main (or on two lanes) under the same id has no snap in common with the other side. The
//! status reports it (`NoCommonSnap`), `lane merge` refuses it unless `--resolve-unrelated [ours|theirs]`, which
//! snaps a merge whose parent is the other side's head and whose `unrelated` records the abandoned head. Also: a
//! forked lane merged from another scope, and merges when the local lane soft-removed a component.
//! Assertions are on state: `status --json`, `cat-component`, `lane show --json`, `log --json`, `list --json`,
//! `.bitmap`, files, exit codes. Cases whose scenario hits a bitx bug or a missing flag are kept with
//! `#[ignore = "bitx bug: …"]` / `#[ignore = "bitx missing: …"]`.
//!
//! Skipped (only console wording): multiple scopes … › bit lane merge with --resolve-unrelated › should merge
//! successfully ("successfully merged" in the output; the merge itself is asserted by the cases next to it).
//!
//! Translation notes: `getNewBareScope()` is a second bare scope of the case (`origin`); the bare scopes are each
//! other's remote (`connect_bare`). `createLane()` before `addDefaultScope(origin)` makes the lane's scope the
//! remote's. `reInitWorkspace()` + `addRemoteScope(...)` is a new workspace of the case. `cloneRemoteScope` /
//! `getClonedRemoteScope` copy the remote scope directory. "should throw <message>" is asserted as a failing exit code.
//! Lane merges pass `-x` (no dependency installation). `expectStatusToBeClean(sections)`: every status section other
//! than `sections` (and `componentsWithIssues`) is empty, and `sections` aren't.

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";
const ORIGIN: &str = "origin-scope";

/// Wait for bitx's detached background work (`refresh-heads`, `__complete-fetch`) so a snapshot doesn't race it.
fn settle() {
    settle_all();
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

/// A copy of the remote scope directory (`cloneRemoteScope`).
fn snapshot_remote(h: &Helper, name: &str) -> PathBuf {
    settle();
    let dst = h.root.join(format!("remote-snapshot-{name}"));
    copy_dir(&h.root.join(R), &dst);
    dst
}

/// Put back a remote copy taken by `snapshot_remote` (`getClonedRemoteScope`).
fn restore_remote(h: &Helper, snap: &Path) {
    settle();
    let dir = h.root.join(R);
    fs::remove_dir_all(&dir).unwrap();
    copy_dir(snap, &dir);
}

/// `bit switch …`, then `settle`.
fn sw(h: &Helper, line: &str) {
    h.bit(&format!("switch {line}"));
    settle();
}

fn len(v: &Value) -> usize {
    v.as_array().map(|a| a.len()).unwrap_or(0)
}

/// Add `name` → `dir` to the remotes of the bare scope `scope_dir` (`addRemoteScope(dir, scopePath)`).
fn connect_bare(scope_dir: &Path, name: &str, dir: &Path) {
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

/// `populateComponents(count, rewire, suffix)`: comp1 requires comp2 … requires compN, by relative path, or (rewired,
/// as legacy's `link` leaves it) by package name. Components already tracked are only rewritten.
fn populate_with(h: &Helper, count: usize, suffix: &str, rewire: bool) {
    for i in 1..=count {
        let body = if i == count {
            format!("module.exports = () => 'comp{i}{suffix}';")
        } else {
            let next = i + 1;
            let path = if rewire {
                format!("@{R}/comp{next}")
            } else {
                format!("../comp{next}")
            };
            format!("const comp{next} = require('{path}');\n\nmodule.exports = () => `comp{i}{suffix} and ${{comp{next}()}}`;")
        };
        h.write(&format!("comp{i}/index.js"), &body);
    }
    let tracked = h.bitmap();
    for i in 1..=count {
        if tracked.get(format!("comp{i}")).is_none() {
            h.bit(&format!("add comp{i}"));
        }
    }
    if rewire {
        h.bit("link");
    }
}

/// `populateComponents(count, false, suffix)`.
fn populate(h: &Helper, count: usize, suffix: &str) {
    populate_with(h, count, suffix, false);
}

/// `getHead(id)`: the component's head in the local scope (`cat-component`).
fn head(h: &Helper, id: &str) -> String {
    let c = cat(h, id);
    c["head"]
        .as_str()
        .unwrap_or_else(|| panic!("{id} has no head: {c}"))
        .to_string()
}

/// `getHeadOfLane(lane, name)`: the local lane's head of the component `name`.
fn head_of_lane(h: &Helper, lane: &str, name: &str) -> String {
    let show = h.json(&format!("lane show {lane}"));
    show["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| {
            c["id"]
                .as_str()
                .is_some_and(|id| id.split('@').next().unwrap().ends_with(&format!("/{name}")))
                || c["id"]["name"] == name
        })
        .unwrap_or_else(|| panic!("{name} not on lane {lane}: {show}"))["head"]
        .as_str()
        .unwrap()
        .to_string()
}

/// `catComponent(id)` / `catComponent(id@version)`.
fn cat(h: &Helper, id: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-component {id}"))).unwrap()
}

fn parents(v: &Value) -> Vec<String> {
    v["parents"]
        .as_array()
        .unwrap_or_else(|| panic!("no parents: {v}"))
        .iter()
        .map(|p| p.as_str().unwrap().to_string())
        .collect()
}

/// `logParsed(id).map(hash)`.
fn log_hashes(h: &Helper, id: &str) -> Vec<String> {
    h.json(&format!("log {id}"))
        .as_array()
        .unwrap_or_else(|| panic!("log {id}"))
        .iter()
        .map(|e| e["hash"].as_str().unwrap().to_string())
        .collect()
}

/// `expectStatusToBeClean(sections)`: the `sections` are not empty, every other one is (`componentsWithIssues` aside).
fn assert_clean_except(h: &Helper, sections: &[&str]) {
    let s = h.status();
    for (k, v) in s.as_object().unwrap() {
        if k == "componentsWithIssues" {
            continue;
        }
        let Some(a) = v.as_array() else { continue };
        if sections.contains(&k.as_str()) {
            assert!(!a.is_empty(), "status {k} should not be empty: {s}");
        } else {
            assert!(a.is_empty(), "status {k} is not empty: {s}");
        }
    }
    for k in sections {
        assert!(s.get(*k).is_some(), "status has no {k}: {s}");
    }
}

/// The lane head's Version object of comp1 on lane dev.
fn lane_head_version(h: &Helper) -> Value {
    let head = head_of_lane(h, "dev", "comp1");
    cat(h, &format!("comp1@{head}"))
}

// ------------------------------------------------------------------------------------------------------------------
// multiple scopes when a component in the origin is different than on the lane

struct Unrelated {
    h: Helper,
    origin_path: PathBuf,
    after_lane_export: PathBuf,
    remote_after_export: PathBuf,
    main_head: String,
    lane_scope_head: String,
}

/// Lane dev (on the remote) gets comp1 (`on-lane`, default scope origin), snapped and exported; a new workspace creates
/// comp1 on origin (`on-origin`), tags and exports it; back to the lane workspace, `bit import`.
fn unrelated() -> Unrelated {
    let h = Helper::with_remote(R);
    let origin_path = h.remote(ORIGIN);
    let remote_path = h.root.join(R);
    connect_bare(&remote_path, ORIGIN, &origin_path);
    connect_bare(&origin_path, R, &remote_path);
    h.bit("lane create dev");
    set_default_scope(&h, ORIGIN);
    populate(&h, 1, "on-lane");
    h.bit("snap");
    let lane_scope_head = head_of_lane(&h, "dev", "comp1");
    h.bit("export");
    let after_lane_export = snapshot(&h, "after-lane-export");
    let remote_after_export = snapshot_remote(&h, "after-export");

    let w = h.another_workspace("ws2", ORIGIN);
    populate(&w, 1, "on-origin");
    w.bit("tag");
    let main_head = head(&w, "comp1");
    w.bit("export");

    restore(&h, &after_lane_export);
    h.bit("import -x");
    Unrelated {
        h,
        origin_path,
        after_lane_export,
        remote_after_export,
        main_head,
        lane_scope_head,
    }
}

/// `unrelated`, with the remote and the lane workspace put back as after the lane's export, then `bit import`.
fn back_to_after_lane_export(u: &Unrelated) {
    restore_remote(&u.h, &u.remote_after_export);
    restore(&u.h, &u.after_lane_export);
}

/// multiple scopes … › bit status should have the component as pendingUpdatesFromMain with an noCommonSnap error
#[test]
fn unrelated_status_shows_pending_updates_from_main_with_no_common_snap() {
    let u = unrelated();
    let s = u.h.json("status --lanes");
    let pending = &s["pendingUpdatesFromMain"];
    assert_eq!(len(pending), 1, "{s}");
    let err = &pending[0]["divergeData"]["err"];
    let name = err["name"].as_str().or(err.as_str()).unwrap_or_default();
    assert_eq!(name, "NoCommonSnap", "{s}");
}

/// multiple scopes … › bit lane merge without --resolve-unrelated flag › should throw
#[test]
fn unrelated_lane_merge_without_resolve_unrelated_fails() {
    let u = unrelated();
    let before = u.h.bitmap();
    u.h.fails(&format!("lane merge {R}/main -x"));
    assert_eq!(
        u.h.bitmap(),
        before,
        "a refused merge leaves .bitmap as it was"
    );
}

/// `unrelated`, then `lane merge main --resolve-unrelated`.
fn resolved_unrelated() -> Unrelated {
    let u = unrelated();
    u.h.bit(&format!("lane merge {R}/main --resolve-unrelated -x"));
    u
}

/// multiple scopes … › bit lane merge with --resolve-unrelated › bit status should show the component as staged and
/// not everywhere else; should not change the file content because the default merge-strategy is "ours"
#[test]
fn resolve_unrelated_stages_and_keeps_ours() {
    let u = resolved_unrelated();
    assert_clean_except(&u.h, &["stagedComponents"]);
    let file = u.h.read("comp1/index.js");
    assert!(file.contains("on-lane"), "{file}");
    assert!(!file.contains("on-origin"), "{file}");
}

/// multiple scopes … › bit lane merge with --resolve-unrelated › head on lane should point to the main head to
/// preserve the history of the origin; version object should hold a reference for the abandoned component
#[test]
fn resolve_unrelated_parent_is_main_head_and_unrelated_is_the_lane_head() {
    let u = resolved_unrelated();
    let v = lane_head_version(&u.h);
    assert_eq!(parents(&v)[0], u.main_head, "{v}");
    assert_eq!(v["unrelated"]["head"], u.lane_scope_head.as_str(), "{v}");
}

/// multiple scopes … › bit lane merge with --resolve-unrelated › should export the component successfully
#[test]
fn resolve_unrelated_then_export() {
    let u = resolved_unrelated();
    u.h.bit("export");
}

/// `unrelated`, back to after the lane's export, `bit import`, `lane merge main --resolve-unrelated --no-auto-snap`.
fn resolved_unrelated_no_auto_snap() -> Unrelated {
    let u = unrelated();
    back_to_after_lane_export(&u);
    u.h.bit("import -x");
    u.h.bit(&format!(
        "lane merge {R}/main --resolve-unrelated --no-auto-snap -x"
    ));
    u
}

/// multiple scopes … › bit lane merge with --resolve-unrelated and --no-auto-snap › bit status should show the
/// component as during-merge and staged and not everywhere else; bit import should not throw
#[test]
fn resolve_unrelated_no_auto_snap_status_and_import() {
    let u = resolved_unrelated_no_auto_snap();
    assert_clean_except(&u.h, &["componentsDuringMergeState", "stagedComponents"]);
    u.h.bit("import -x");
}

/// multiple scopes … › bit lane merge with --resolve-unrelated and --no-auto-snap › snapping the component › head on
/// lane should point to the main head to preserve the history of the origin; version object should hold a reference
/// for the abandoned component; should export the component successfully
#[test]
fn resolve_unrelated_no_auto_snap_then_snap_and_export() {
    let u = resolved_unrelated_no_auto_snap();
    u.h.bit("import -x");
    u.h.bit("snap");
    let v = lane_head_version(&u.h);
    assert_eq!(parents(&v)[0], u.main_head, "{v}");
    assert_eq!(v["unrelated"]["head"], u.lane_scope_head.as_str(), "{v}");
    u.h.bit("export");
}

/// multiple scopes … › bit lane merge with --resolve-unrelated and "theirs" merge-strategy › should take the file
/// content from the other side, as asked by the "theirs" strategy
#[test]
fn resolve_unrelated_theirs_takes_their_file() {
    let u = unrelated();
    back_to_after_lane_export(&u);
    u.h.bit("import -x");
    u.h.bit(&format!(
        "lane merge {R}/main --resolve-unrelated theirs --no-auto-snap -x"
    ));
    let file = u.h.read("comp1/index.js");
    assert!(file.contains("on-origin"), "{file}");
    assert!(!file.contains("on-lane"), "{file}");
}

/// The "another lane that was not resolved yet" scenario: dev2 forked from dev (on the remote) and exported; dev
/// resolves main's unrelated comp1 and exports (snapshot `beforeMergingSecondLane`), then merges dev2.
/// (case, laneHeadAfterMerge, beforeMergingSecondLane)
fn another_lane_not_resolved() -> (Unrelated, String, PathBuf) {
    let u = unrelated();
    back_to_after_lane_export(&u);
    u.h.bit(&format!("lane create dev2 --scope {R}"));
    u.h.bit("snap --unmodified");
    u.h.bit("export");
    sw(&u.h, "dev -x");
    u.h.bit("import -x");
    u.h.bit(&format!("lane merge {R}/main --resolve-unrelated -x"));
    let lane_head_after_merge = head_of_lane(&u.h, "dev", "comp1");
    u.h.bit("export");
    let before_second = snapshot(&u.h, "before-merging-second-lane");
    u.h.bit(&format!("lane merge {R}/dev2 --resolve-unrelated -x"));
    (u, lane_head_after_merge, before_second)
}

/// multiple scopes … › bit lane merge of another lane that was not resolved yet › should keep the local history and
/// not the dev2 history because the current history has been already resolved; bit status should not show components
/// as pendingUpdatesFromMain
#[test]
fn merging_another_unresolved_lane_keeps_the_resolved_history() {
    let (u, lane_head_after_merge, _) = another_lane_not_resolved();
    let hashes = log_hashes(&u.h, "comp1");
    assert!(hashes.contains(&u.main_head), "{hashes:?}");
    assert!(hashes.contains(&lane_head_after_merge), "{hashes:?}");
    assert_eq!(len(&u.h.status()["pendingUpdatesFromMain"]), 0);
}

/// multiple scopes … › bit lane merge of another lane that was not resolved yet › when main got another tag meanwhile ›
/// should be able to merge with no errors
#[test]
fn merging_another_unresolved_lane_after_main_got_another_tag() {
    let (u, _, before_second) = another_lane_not_resolved();
    let w = u.h.another_workspace("ws3", R);
    w.connect(ORIGIN, &u.origin_path);
    w.bit(&format!("import {ORIGIN}/comp1 -x"));
    w.bit("tag --unmodified");
    w.bit("export");
    restore(&u.h, &before_second);
    u.h.bit("import -x");
    u.h.bit(&format!("lane merge {R}/dev2 --resolve-unrelated -x"));
}

/// multiple scopes … › switching to main and checking out to head › should make the component available and checkout
/// to main version
#[test]
fn unrelated_switch_to_main_and_checkout_head() {
    let u = unrelated();
    back_to_after_lane_export(&u);
    sw(&u.h, "main -x");
    u.h.bit("checkout head comp1 -x");
    let list = u.h.json("list");
    assert_eq!(len(&list), 1, "{list}");
    let c = &list[0];
    assert!(
        c["localVersion"]
            .as_str()
            .is_some_and(|v| v.starts_with("0.0")),
        "{c}"
    );
    assert!(
        c["currentVersion"]
            .as_str()
            .is_some_and(|v| v.starts_with("0.0")),
        "{c}"
    );
}

/// multiple scopes … › bit lane merge after soft-removed the unrelated component › should not throw
#[test]
fn unrelated_lane_merge_after_soft_removing_the_component() {
    let u = unrelated();
    back_to_after_lane_export(&u);
    u.h.bit("import -x");
    u.h.bit("delete comp1 --silent --lane");
    u.h.bit("snap");
    u.h.bit("export");
    u.h.bit(&format!("lane merge {R}/main -x"));
}

/// multiple scopes … › when the resolved unrelated is not a direct parent › bit status should not throw
/// (dev: snapA → export → snapB → snapC → merge-snap; main: snapMain)
#[test]
fn resolved_unrelated_that_is_not_a_direct_parent() {
    let u = unrelated();
    back_to_after_lane_export(&u);
    u.h.bit("import -x");
    u.h.bit("snap --unmodified");
    u.h.bit("snap --unmodified");
    u.h.bit(&format!("lane merge {R}/main --resolve-unrelated -x"));
    u.h.bit("status");
}

// ------------------------------------------------------------------------------------------------------------------
// multiple scopes when a component in the origin is different than on the lane and the lane is forked

/// multiple scopes when a component in the origin is different than on the lane and the lane is forked › should not
/// throw during bit-import because it tries to import comp1 from the original scope instead of the lane scope
#[test]
fn forked_lane_merge_then_import() {
    let h = Helper::with_remote(R);
    let origin_path = h.remote(ORIGIN);
    let remote_path = h.root.join(R);
    connect_bare(&remote_path, ORIGIN, &origin_path);
    connect_bare(&origin_path, R, &remote_path);
    h.bit("lane create lane-a");
    set_default_scope(&h, ORIGIN);
    populate(&h, 1, "on-lane");
    h.bit("snap");
    h.bit("export");

    let w = h.another_workspace("ws2", R);
    w.bit("lane create lane-b");
    w.bar_foo();
    w.bit("snap");
    w.bit("export");
    w.bit(&format!("lane merge {R}/lane-a -x"));
    w.bit("import -x");
}

// ------------------------------------------------------------------------------------------------------------------
// merge unrelated between two lanes with --resolve-unrelated

struct TwoLanes {
    h: Helper,
    head_on_lane_a: String,
    head_on_lane_b: String,
}

/// comp1 created on lane-a (`lane-a`) and, in another workspace, on lane-b (`lane-b`); both snapped and exported. `h`
/// is the lane-b workspace.
fn two_unrelated_lanes() -> TwoLanes {
    let a = Helper::with_remote(R);
    a.bit("lane create lane-a");
    populate(&a, 1, "lane-a");
    a.bit("snap");
    a.bit("export");
    let head_on_lane_a = head_of_lane(&a, "lane-a", "comp1");

    // `reInitWorkspace()`: the lane-b workspace takes the case's main workspace directory
    fs::remove_dir_all(&a.ws).unwrap();
    fs::create_dir_all(&a.ws).unwrap();
    a.bit(&format!("init --bitmap --default-scope {R}"));
    a.disable_missing_manually_configured_packages_issue();
    a.remote(R);
    a.bit("lane create lane-b");
    populate(&a, 1, "lane-b");
    a.bit("snap");
    a.bit("export");
    let head_on_lane_b = head_of_lane(&a, "lane-b", "comp1");
    TwoLanes {
        h: a,
        head_on_lane_a,
        head_on_lane_b,
    }
}

/// merge unrelated between two lanes with --resolve-unrelated › without specifying strategy, which defaults to "ours" ›
/// should resolve by default by ours; should populate the unrelated property correctly on the Version object; should
/// populate the parents according to the current lane
#[test]
fn two_lanes_resolve_unrelated_ours() {
    let t = two_unrelated_lanes();
    t.h.bit(&format!("lane merge {R}/lane-a --resolve-unrelated -x"));
    let file = t.h.read("comp1/index.js");
    assert!(file.contains("lane-b"), "{file}");
    assert!(!file.contains("lane-a"), "{file}");
    let v = cat(&t.h, "comp1@latest");
    assert_eq!(v["unrelated"]["head"], t.head_on_lane_a.as_str(), "{v}");
    assert_eq!(v["unrelated"]["laneId"]["name"], "lane-a", "{v}");
    assert_eq!(parents(&v)[0], t.head_on_lane_b, "{v}");
}

/// merge unrelated between two lanes with --resolve-unrelated › with strategy theirs › should get the file content
/// according to their; should populate the unrelated property correctly on the Version object; should populate the
/// parents according to the other lane
#[test]
fn two_lanes_resolve_unrelated_theirs() {
    let t = two_unrelated_lanes();
    t.h.bit(&format!(
        "lane merge {R}/lane-a --resolve-unrelated=theirs -x"
    ));
    let file = t.h.read("comp1/index.js");
    assert!(file.contains("lane-a"), "{file}");
    assert!(!file.contains("lane-b"), "{file}");
    let v = cat(&t.h, "comp1@latest");
    assert_eq!(v["unrelated"]["head"], t.head_on_lane_b.as_str(), "{v}");
    assert_eq!(v["unrelated"]["laneId"]["name"], "lane-b", "{v}");
    assert_eq!(parents(&v)[0], t.head_on_lane_a, "{v}");
}

// ------------------------------------------------------------------------------------------------------------------
// merge lanes when local-lane has soft-removed components

/// 2 components snapped and exported on dev; dev2 snaps `dev2_snap`, exports; back on dev, comp2 deleted from the lane,
/// comp1 emptied, snapped, exported; then `lane merge dev2`.
fn soft_removed_then_merge(dev2_snap: &str) -> Helper {
    let h = Helper::with_remote(R);
    populate_with(&h, 2, "", true);
    h.bit("lane create dev");
    h.bit("snap");
    h.bit("export");
    h.bit("lane create dev2");
    h.bit(dev2_snap);
    h.bit("export");
    sw(&h, "dev -x");
    h.bit("delete comp2 --silent --lane");
    h.write("comp1/index.js", "");
    h.bit("snap");
    h.bit("export");
    h.bit(&format!("lane merge {R}/dev2 -x"));
    h
}

/// merge lanes when local-lane has soft-removed components and the other lane is behind › should not bring the
/// removed components
#[test]
fn soft_removed_and_the_other_lane_is_behind() {
    let h = soft_removed_then_merge("snap comp1 --unmodified");
    assert!(h.bitmap().get("comp2").is_none(), "{}", h.bitmap());
}

/// merge lanes when local-lane has soft-removed components and the other lane is diverge › bit log should not show
/// duplications
#[test]
fn soft_removed_and_the_other_lane_is_diverged_log_has_no_duplicates() {
    let h = soft_removed_then_merge("snap --unmodified");
    let hashes = log_hashes(&h, "comp2");
    let mut uniq = hashes.clone();
    uniq.sort();
    uniq.dedup();
    assert_eq!(hashes.len(), uniq.len(), "{hashes:?}");
}
